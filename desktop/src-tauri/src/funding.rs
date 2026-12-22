use super::{Bridge, BridgeError, spawn_bridge};
use concurrent_queue::ConcurrentQueue;
use std::sync::Arc;

// An idle process owns no account selection. Every call still resolves its
// scope and authority from disk and the native owner. Never queue a request
// behind a slow one, or replay a failed call on a replacement process.
#[derive(Clone)]
pub(super) struct FundingBridges(Arc<ConcurrentQueue<Bridge>>);

impl FundingBridges {
    pub(super) fn new() -> Self {
        // The page reads the account and latest receipt concurrently.
        Self(Arc::new(ConcurrentQueue::bounded(2)))
    }

    fn call(&self, method: &str, request: Value) -> Result<Value, BridgeError> {
        let mut bridge = match self.0.pop().ok().and_then(|mut idle| {
            matches!(idle.child.try_wait(), Ok(None)).then_some(idle)
        }) {
            Some(idle) => idle,
            _ => spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?,
        };
        let result = bridge.call(method, request);
        if result.is_ok() {
            // A full idle queue drops the extra child through Bridge::drop.
            let _ = self.0.push(bridge);
        }
        result
    }
}
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) enum Command {
    View,
    Preview,
    Confirm,
    Status,
}

fn digest(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

fn operation_id(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|id| id.strip_prefix("desk-"))
        .is_some_and(|id| digest(id, 32))
}

fn account(environment: &str, id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    match environment {
        "live" => id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')),
        "paper" => {
            id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        }
        _ => false,
    }
}

fn reference(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 256
            && !s.contains(['/', '\\'])
            && !matches!(s, "." | "..")
            && !s.chars().any(char::is_control)
    })
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

fn amount(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() <= 64
            && s.split_once('.').map_or_else(
                || digits(s),
                |(whole, fraction)| digits(whole) && digits(fraction),
            )
    })
}

fn allocation(row: &Value) -> bool {
    row.as_object().is_some_and(|fields| {
        fields.keys().all(|key| {
            matches!(
                key.as_str(),
                "allocation_id" | "strategy_id" | "amount" | "allow_additional_principal"
            )
        }) && reference(&row["allocation_id"])
            && reference(&row["strategy_id"])
            && amount(&row["amount"])
            && row
                .get("allow_additional_principal")
                .is_none_or(Value::is_boolean)
    })
}

// The adapter checks action-specific fields and permissions against current service state.
fn preview(input: &Value, environment: &str) -> bool {
    let Some(fields) = input.as_object() else {
        return false;
    };
    let Some(action) = input["action"].as_str() else {
        return false;
    };
    fields.iter().all(|(key, value)| match key.as_str() {
        "action" => match action {
            "authorize" | "renew" | "revoke" | "allocate" | "add" | "split" | "return" | "exit"
            | "risk_set" | "risk_disable" | "risk_resume" | "risk_select" => environment == "live",
            "contract_check" => true,
            "paper_recovery" | "paper_activate" | "paper_once" => environment == "paper",
            _ => false,
        },
        "allocations" => value.as_array().is_some_and(|rows| {
            action == "split" && (1..=2).contains(&rows.len()) && rows.iter().all(allocation)
        }),
        "task_limits" => value.as_object().is_some_and(|limits| {
            action == "renew" && !limits.is_empty() && limits.iter().all(|(id, limit)| {
                reference(&Value::String(id.clone())) && amount(limit)
            })
        }),
        "strategy_ids" => value
            .as_array()
            .is_some_and(|ids| (1..=128).contains(&ids.len()) && ids.iter().all(reference)),
        "allow_additional_principal" | "allow_rotation" => value.is_boolean(),
        "amount" | "max_principal" | "task_limit" => amount(value),
        "expires_at_ms" => value.as_str().is_some_and(digits),
        "allocation_id" | "strategy_id" | "task_id" | "scope" | "metric" | "value"
        | "contract_id" | "execution_id" | "approval_id" | "grant_id" | "contract_kind" => {
            reference(value)
        }
        "reason" => value.as_str().is_some_and(|text| {
            !text.is_empty() && (if matches!(action, "risk_set" | "risk_disable" | "risk_resume") { text.len() } else { text.chars().count() }) <= 512 && !text.chars().any(char::is_control)
        }),
        _ => false,
    })
}

impl Command {
    fn validate(self, request: &Value) -> Result<&'static str, BridgeError> {
        let invalid = || BridgeError::new("FUNDING_REQUEST_INVALID", "Invalid funding request");
        let fields = request.as_object().ok_or_else(invalid)?;
        let environment = request["environment"].as_str().ok_or_else(invalid)?;
        if !account(
            environment,
            request["account_id"].as_str().unwrap_or_default(),
        ) || request.to_string().len() > 65536
        {
            return Err(invalid());
        }
        match self {
            Self::View
                if fields.len() == 2
                    || (environment == "paper" && fields.len() == 3 && operation_id(&request["operation_id"])) =>
            {
                Ok("funding_view")
            }
            Self::Preview if fields.len() == 3 && preview(&request["input"], environment) => {
                Ok("funding_preview")
            }
            Self::Confirm
                if fields.len() == 4
                    && operation_id(&request["review_id"])
                    && request["digest"].as_str().is_some_and(|id| digest(id, 64)) =>
            {
                Ok("funding_confirm")
            }
            Self::Status
                if fields.len() == 2
                    || (fields.len() == 3 && operation_id(&request["operation_id"])) =>
            {
                Ok("funding_status")
            }
            _ => Err(invalid()),
        }
    }

    pub(super) async fn run(self, request: Value, pool: tauri::State<'_, FundingBridges>) -> Result<Value, BridgeError> {
        let method = self.validate(&request)?;
        let pool = pool.inner().clone();
        tauri::async_runtime::spawn_blocking(move || pool.call(method, request))
        .await
        .map_err(|_| BridgeError::new("BRIDGE_UNAVAILABLE", "Funding bridge interrupted"))?
    }
}

#[cfg(test)]
mod tests {
    use super::Command::*;
    use serde_json::json;

    #[test]
    fn split_preserves_decimal_strings_and_rejects_untrusted_fields() {
        let request = json!({"environment":"live","account_id":"fixture","input":{
        "action":"split","allocation_id":"source","allocations":[
            {"allocation_id":"a","strategy_id":"S1","amount":"9007199254740993.01"},
            {"allocation_id":"b","strategy_id":"S2","amount":"0.1","allow_additional_principal":false}
        ]}});
        assert_eq!(Preview.validate(&request).ok(), Some("funding_preview"));
        for (pointer, key, value) in [
            ("", "environment", json!("paper")),
            ("", "method", json!("manual_live.confirm")),
            ("/input", "authorization", json!("operator")),
            ("/input", "action", json!("unknown")),
            ("/input/allocations/1", "args", json!([])),
            ("/input/allocations/1", "strategy_id", json!("../lane")),
            ("/input/allocations/1", "amount", json!(0.1)),
            (
                "/input/allocations/1",
                "allow_additional_principal",
                json!("true"),
            ),
        ] {
            let mut bad = request.clone();
            bad.pointer_mut(pointer).unwrap()[key] = value;
            assert!(Preview.validate(&bad).is_err(), "{pointer}/{key}");
        }
    }

    #[test]
    fn confirm_cannot_override_review_and_status_cannot_confirm() {
        let id = format!("desk-{}", "a".repeat(32));
        let mut request = json!({"environment":"live","account_id":"fixture"});
        assert_eq!(View.validate(&request).ok(), Some("funding_view"));
        assert_eq!(Status.validate(&request).ok(), Some("funding_status"));
        request["operation_id"] = json!(id);
        assert_eq!(Status.validate(&request).ok(), Some("funding_status"));
        assert!(View.validate(&request).is_err());
        request["environment"] = json!("paper");
        assert_eq!(View.validate(&request).ok(), Some("funding_view"));
        request["operation_id"] = json!("wrong");
        assert!(View.validate(&request).is_err());
        let mut confirm = json!({"environment":"live","account_id":"fixture","review_id":id,"digest":"f".repeat(64)});
        assert_eq!(Confirm.validate(&confirm).ok(), Some("funding_confirm"));
        assert!(Status.validate(&confirm).is_err());
        confirm["amount"] = json!("1");
        assert!(Confirm.validate(&confirm).is_err());
    }

    #[test]
    fn updating_budget_and_expiry_is_live_only_and_obsolete_profit_actions_are_rejected() {
        let mut request = json!({"environment":"live","account_id":"fixture",
            "input":{"action":"renew","max_principal":"3500","expires_at_ms":"3000000000000","task_limits":{"main":"3000"}}});
        assert!(Preview.validate(&request).is_ok());
        request["environment"] = json!("paper");
        assert!(Preview.validate(&request).is_err());
        request["environment"] = json!("live");
        for action in ["settle", "profit_policy"] {
            request["input"] = json!({"action":action});
            assert!(Preview.validate(&request).is_err());
        }
        for key in ["reinvest_bps", "max_reinvest_bps", "period_ms", "other_cash"] {
            request["input"] = json!({"action":"return","allocation_id":"a","amount":"1"});
            request["input"][key] = json!("1");
            assert!(Preview.validate(&request).is_err());
        }
    }

    #[test]
    fn private_risk_reviews_use_the_native_utf8_limit_and_live_scope() {
        for action in ["risk_set", "risk_disable", "risk_resume"] {
            let mut request = json!({"environment":"live","account_id":"fixture","input":{
                "action":action,"scope":"strategy:desk-tickets","reason":"界".repeat(170) + "xy"}});
            assert!(Preview.validate(&request).is_ok());
            request["environment"] = json!("paper");
            assert!(Preview.validate(&request).is_err());
            request["environment"] = json!("live");
            request["input"]["reason"] = json!("界".repeat(171));
            assert!(Preview.validate(&request).is_err());
        }
    }

    #[test]
    fn paper_actions_are_environment_bound() {
        for action in ["paper_recovery", "paper_activate", "paper_once"] {
            let mut request = json!({"environment":"live","account_id":"fixture","input":{"action":action,"approval_id":"a"}});
            assert!(Preview.validate(&request).is_err());
            request["environment"] = json!("paper");
            assert!(Preview.validate(&request).is_ok());
            request["account_id"] = json!("../fixture");
            assert!(Preview.validate(&request).is_err());
        }
    }
}
