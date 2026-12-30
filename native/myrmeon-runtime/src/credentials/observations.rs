//! Private, per-account snapshots of the last exchange read.
//!
//! These files hold only what a venue actually returned. They are not the economic
//! journal, do not drive sends and never replace a credential binding.
use crate::credentials::storage;
use myrmeon_core::json::Json;
use std::collections::BTreeMap;
use std::path::Path;
use zeroize::Zeroizing;

const SCHEMA: &str = "myrmeon-account-observations/1";
const FILE: &str = "observations.sec";

pub(super) fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos() as i64)
        .unwrap_or(0)
}

fn error(message: &str) -> myrmeon_core::error::EconError {
    myrmeon_core::error::EconError::InvalidInput(message.into())
}

fn read_document(path: &Path) -> myrmeon_core::error::Result<Json> {
    match storage::read(&path.join(FILE)) {
        Ok(bytes) => {
            let doc = Json::parse(std::str::from_utf8(&bytes).map_err(|_| error("INVALID_ACCOUNT_OBSERVATIONS"))?)?;
            if doc.str_field("schema") != Ok(SCHEMA) {
                return Err(error("INVALID_ACCOUNT_OBSERVATIONS"));
            }
            Ok(doc)
        }
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("accounts", Json::object())),
        Err(_) => Err(error("ACCOUNT_OBSERVATIONS_UNREADABLE")),
    }
}

fn write_document(path: &Path, doc: &Json) -> myrmeon_core::error::Result<()> {
    storage::private_directory(path, true).map_err(|_| error("UNSAFE_CREDENTIAL_DIRECTORY"))?;
    storage::replace(&path.join(FILE), Zeroizing::new(doc.canonical_bytes()))
        .map_err(|_| error("ACCOUNT_OBSERVATION_COMMIT_UNCONFIRMED"))
}

fn accounts(doc: &Json) -> BTreeMap<String, Json> {
    doc.get("accounts").and_then(Json::as_object).cloned().unwrap_or_default()
}

fn segments(record: &Json) -> BTreeMap<String, Json> {
    record.get("segments").and_then(Json::as_object).cloned().unwrap_or_default()
}

/// One segment is one venue answer: balances, positions, margin or collateral.
/// A failed attempt keeps the previous value and records the failure beside it.
pub fn record(
    path: &Path,
    account: &str,
    identity: &Json,
    revision: i64,
    comparison: &str,
    readings: Option<&Json>,
    failure: Option<&str>,
) -> myrmeon_core::error::Result<Json> {
    let doc = read_document(path)?;
    let mut rows = accounts(&doc);
    let previous = rows.get(account).cloned().unwrap_or_else(Json::object);
    // Carry evidence across refreshes only within the same credential revision.
    // Older records may contain unverified rows from before identity gating.
    let same_revision = previous.int_field("credential_revision") == Ok(revision);
    let verified_at = same_revision.then(|| {
        previous.get("last_matched_at_ns").or_else(|| {
            (previous.str_field("identity_comparison") == Ok("MATCH"))
                .then(|| previous.get("last_attempt_at_ns")).flatten()
        })
    }).flatten().cloned();
    let mut parts = if verified_at.is_some() { segments(&previous) } else { BTreeMap::new() };
    let attempted = now_ns();
    let failure = failure.or(match comparison {
        "MATCH" => None,
        "MISMATCH" => Some("ACCOUNT_IDENTITY_MISMATCH"),
        "UNOBSERVED" if readings.and_then(|v| v.get("wallet_authority"))
            .is_some_and(|v| v.str_field("reason") == Ok("POLYMARKET_SIGNER_KEY_MISMATCH")) =>
            Some("POLYMARKET_SIGNER_KEY_MISMATCH"),
        "UNOBSERVED" if readings.and_then(|v| v.get("network")).is_some_and(|net|
            net.str_field("status") == Ok("UNAVAILABLE") &&
            matches!(net.str_field("reason"), Ok("CLOB_TLS_NOT_ESTABLISHED" | "VENUE_TLS_NOT_ESTABLISHED"))
        ) => Some("ACCOUNT_NETWORK_UNAVAILABLE"),
        "UNOBSERVED" => match readings.and_then(|v| v.get("private_authentication"))
            .and_then(|v| v.str_field("reason").ok()) {
            Some(reason @ ("BINANCE_ACCESS_DENIED_2015" | "CLOB_AUTH_REJECTED" | "CLOB_AUTH_ACCESS_DENIED" | "CLOB_AUTH_RATE_LIMITED"
                | "CLOB_AUTH_RESPONSE_UNAVAILABLE" | "CLOB_SIGNER_KEY_NOT_LISTED"
                | "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED")) => Some(reason),
            _ if readings.and_then(|v| v.get("wallet_authority")).is_some_and(|v|
                v.str_field("reason") == Ok("POLYMARKET_WALLET_AUTHORITY_UNVERIFIED")) =>
                Some("POLYMARKET_WALLET_AUTHORITY_UNVERIFIED"),
            _ => Some("ACCOUNT_IDENTITY_UNOBSERVED"),
        },
        _ => Some("ACCOUNT_IDENTITY_UNOBSERVED"),
    });
    let readings = readings.filter(|_| failure.is_none());
    let mut segment_errors: Vec<String> = Vec::new();
    if let Some(readings) = readings {
        let sections = readings.as_object().cloned().unwrap_or_default();
        for (name, value) in sections {
            // The venue reports each section independently: an UNAVAILABLE section
            // must not be stored as an observed value (and must not erase the last
            // successful one).
            let venue_status = value.get("status").and_then(Json::as_str);
            if venue_status == Some("OBSERVED") || venue_status.is_none() {
                parts.insert(name, Json::object()
                    .set("status", Json::str("OBSERVED"))
                    .set("value", value)
                    .set("observed_at_ns", Json::int(attempted))
                    .set("attempted_at_ns", Json::int(attempted)));
            } else {
                let reason = value.get("reason").and_then(Json::as_str).unwrap_or("UNAVAILABLE");
                // SPOT reports "positions" as an explanation, not a failure.
                if name != "positions" || reason != "SPOT_ASSET_HOLDINGS_REPORTED_AS_BALANCES" {
                    segment_errors.push(format!("{name}: {reason}"));
                }
                let previous = parts.get(&name).cloned().unwrap_or_else(Json::object);
                let mut next = Json::object()
                    .set("attempted_at_ns", Json::int(attempted))
                    .set("error", Json::str(reason))
                    .set("status", Json::str(if previous.get("value").is_some() { "STALE" } else { "FAILED" }));
                if let Some(value) = previous.get("value") {
                    next = next.set("value", value.clone());
                }
                if let Some(at) = previous.get("observed_at_ns") {
                    next = next.set("observed_at_ns", at.clone());
                }
                // A partial page remains useful evidence, but cannot replace
                // the last complete snapshot or inherit its timestamp.
                if name == "positions" && venue_status == Some("PARTIAL") {
                    next = next.set("partial_value", value.clone())
                        .set("partial_at_ns", Json::int(attempted));
                } else if let (Some(partial), Some(at)) = (previous.get("partial_value"), previous.get("partial_at_ns")) {
                    next = next.set("partial_value", partial.clone()).set("partial_at_ns", at.clone());
                }
                parts.insert(name, next);
            }
        }
        if parts.is_empty() {
            parts.insert("snapshot".into(), Json::object()
                .set("status", Json::str("OBSERVED"))
                .set("value", readings.clone())
                .set("observed_at_ns", Json::int(attempted))
                .set("attempted_at_ns", Json::int(attempted)));
        }
    }
    if let Some(reason) = failure {
        let mut updated: BTreeMap<String, Json> = BTreeMap::new();
        for (name, part) in parts {
            let kept = part.get("value").cloned();
            let mut next = Json::object()
                .set("attempted_at_ns", Json::int(attempted))
                .set("error", Json::str(reason))
                .set("status", Json::str(if kept.is_some() { "STALE" } else { "FAILED" }));
            if let Some(value) = kept {
                next = next.set("value", value);
                if let Some(at) = part.get("observed_at_ns") {
                    next = next.set("observed_at_ns", at.clone());
                }
            }
            if let (Some(value), Some(at)) = (part.get("partial_value"), part.get("partial_at_ns")) {
                next = next.set("partial_value", value.clone()).set("partial_at_ns", at.clone());
            }
            updated.insert(name, next);
        }
        parts = updated;
    }
    let mut record = Json::object()
        .set("identity", identity.clone())
        .set("credential_revision", Json::int(revision))
        .set("identity_comparison", Json::str(comparison))
        .set("last_attempt_at_ns", Json::int(attempted))
        .set("segments", Json::Object(parts));
    if readings.is_some() {
        record = record.set("last_matched_at_ns", Json::int(attempted));
    } else if let Some(at) = verified_at {
        record = record.set("last_matched_at_ns", at);
    }
    if let Some(reason) = failure {
        record = record.set("last_error", Json::str(reason));
    } else if readings.and_then(|v| v.get("private_authentication"))
        .is_some_and(|v| v.str_field("reason") == Ok("BINANCE_ACCESS_DENIED_2015")) {
        // A USD-M balance can authenticate while another signed read is denied.
        record = record.set("last_error", Json::str("BINANCE_ACCESS_DENIED_2015"));
    } else if let Some(first) = segment_errors.first() {
        record = record.set("last_error", Json::str(first.clone()));
    }
    rows.insert(account.into(), record);
    let next = Json::object().set("schema", Json::str(SCHEMA))
        .set("accounts", Json::Object(rows));
    write_document(path, &next)?;
    Ok(next)
}

/// Read-only projection shared by the workbench, MCP and CLI.
pub fn view(path: &Path, account: Option<&str>) -> myrmeon_core::error::Result<Json> {
    let doc = read_document(path)?;
    match account {
        Some(id) => Ok(Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("account", accounts(&doc).get(id).cloned().unwrap_or(Json::Null))),
        None => Ok(doc),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("obs-{}-{}", std::process::id(), now_ns()));
        // The production credential store correctly refuses an existing directory
        // readable by other Unix users. Construct a private fixture explicitly,
        // rather than relying on the test runner's umask being 0077.
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).unwrap();
        path
    }

    fn identity() -> Json { Json::object().set("data", Json::str("acct-1")) }

    #[test]
    fn success_then_failure_keeps_last_success_value() {
        let dir = temp();
        let readings = Json::object()
            .set("balance", Json::object().set("free", Json::str("100")))
            .set("positions", Json::array(vec![]));
        record(&dir, "primary", &identity(), 3, "MATCH", Some(&readings), None).unwrap();
        let failed = record(&dir, "primary", &identity(), 3, "MATCH", None, Some("NETWORK_TIMEOUT")).unwrap();
        let account = accounts(&failed).get("primary").cloned().unwrap();
        let balance = segments(&account).get("balance").cloned().unwrap();
        assert_eq!(balance.str_field("status").unwrap(), "STALE");
        assert_eq!(balance.str_field("error").unwrap(), "NETWORK_TIMEOUT");
        assert_eq!(balance.get("value").unwrap().str_field("free").unwrap(), "100");
        assert!(balance.get("observed_at_ns").is_some());
        assert_eq!(account.str_field("last_error").unwrap(), "NETWORK_TIMEOUT");
    }

    #[test]
    fn failure_without_a_previous_value_is_reported_not_invented() {
        let dir = temp();
        let failed = record(&dir, "primary", &identity(), 1, "UNOBSERVED", None, Some("UNAVAILABLE")).unwrap();
        let account = accounts(&failed).get("primary").cloned().unwrap();
        assert_eq!(account.str_field("last_error").unwrap(), "UNAVAILABLE");
        assert!(segments(&account).is_empty());
    }

    #[test]
    fn partial_success_updates_only_the_segments_present() {
        let dir = temp();
        record(&dir, "primary", &identity(), 2, "MATCH",
               Some(&Json::object().set("balance", Json::str("1")).set("positions", Json::array(vec![]))), None).unwrap();
        record(&dir, "primary", &identity(), 2, "MATCH",
               Some(&Json::object().set("balance", Json::str("2"))), None).unwrap();
        let doc = view(&dir, Some("primary")).unwrap();
        let account = doc.get("account").cloned().unwrap();
        let parts = segments(&account);
        assert_eq!(parts.get("balance").unwrap().get("value").unwrap().as_str(), Some("2"));
        assert!(parts.get("positions").is_some(), "untouched segment keeps its previous observation");
    }

    #[test]
    fn partial_positions_do_not_replace_the_last_complete_read_or_hide_real_zero() {
        let dir = temp();
        let complete = Json::object().set("positions", Json::object().set("status", Json::str("OBSERVED"))
            .set("coverage", Json::str("COMPLETE_OPEN_POSITIONS")).set("data", Json::array(vec![])));
        let partial = Json::object().set("positions", Json::object().set("status", Json::str("PARTIAL"))
            .set("reason", Json::str("MISSING_PAGE")).set("data", Json::array(vec![Json::object()])));
        let first = record(&dir, "a", &identity(), 1, "MATCH", Some(&complete), None).unwrap();
        let next = record(&dir, "a", &identity(), 1, "MATCH", Some(&partial), None).unwrap();
        let row = &accounts(&next)["a"];
        let parts = segments(row);
        let position = &parts["positions"];
        assert_eq!(position.str_field("status"), Ok("STALE"));
        assert_eq!(position.get("value"), complete.get("positions"));
        assert_eq!(position.get("partial_value"), partial.get("positions"));
        assert_eq!(position.get("partial_at_ns"), row.get("last_attempt_at_ns"));
        assert_eq!(position.get("observed_at_ns"), accounts(&first)["a"].get("last_attempt_at_ns"));
        let unavailable = Json::object().set("positions", Json::object().set("status", Json::str("UNAVAILABLE")));
        let failed = record(&dir, "a", &identity(), 1, "MATCH", Some(&unavailable), None).unwrap();
        let saved = segments(&accounts(&failed)["a"]);
        for key in ["partial_value", "partial_at_ns", "value", "observed_at_ns"] {
            assert_eq!(saved["positions"].get(key), position.get(key));
        }
        let fresh = record(&dir, "a", &identity(), 1, "MATCH", Some(&complete), None).unwrap();
        let parts = segments(&accounts(&fresh)["a"]);
        assert_eq!(parts["positions"].str_field("status"), Ok("OBSERVED"));
        assert!(parts["positions"].get("partial_value").is_none());
    }

    #[test]
    fn mismatched_refresh_cannot_replace_or_relabel_a_verified_balance() {
        let dir = temp();
        let valid = Json::object().set("balance", Json::str("12"));
        let wrong = Json::object().set("balance", Json::str("999"));
        let first = record(&dir, "a", &identity(), 1, "MATCH", Some(&valid), None).unwrap();
        let failed = record(&dir, "a", &identity(), 1, "MISMATCH", Some(&wrong), None).unwrap();
        let row = &accounts(&failed)["a"];
        assert_eq!(row.str_field("last_error"), Ok("ACCOUNT_IDENTITY_MISMATCH"));
        assert_eq!(row.get("last_matched_at_ns"), accounts(&first)["a"].get("last_attempt_at_ns"));
        assert_eq!(segments(row)["balance"].str_field("status"), Ok("STALE"));
        assert_eq!(segments(row)["balance"].str_field("value"), Ok("12"));
        let rotated = record(&dir, "a", &identity(), 2, "MISMATCH", Some(&wrong), None).unwrap();
        assert!(segments(&accounts(&rotated)["a"]).is_empty());
        assert!(accounts(&rotated)["a"].get("last_matched_at_ns").is_none());
    }

    #[test]
    fn unverified_private_read_persists_only_known_reasons() {
        let dir = temp();
        for reason in ["BINANCE_ACCESS_DENIED_2015", "CLOB_AUTH_REJECTED", "CLOB_AUTH_ACCESS_DENIED", "CLOB_AUTH_RATE_LIMITED",
                       "CLOB_SIGNER_KEY_NOT_LISTED", "CLOB_AUTH_RESPONSE_UNAVAILABLE", "unknown"] {
            let part = Json::object().set("reason", Json::str(reason));
            let snapshot = Json::object().set("private_authentication", part).set("balance", Json::str("999"));
            let doc = record(&dir, "a", &identity(), 1, "UNOBSERVED", Some(&snapshot), None).unwrap();
            let row = &accounts(&doc)["a"];
            let expected = if reason == "unknown" { "ACCOUNT_IDENTITY_UNOBSERVED" } else { reason };
            assert_eq!(row.str_field("last_error"), Ok(expected));
            assert!(segments(row).is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tls_failure_does_not_publish_unverified_balances_or_mask_mismatches() {
        let dir = temp();
        for reason in ["CLOB_TLS_NOT_ESTABLISHED", "VENUE_TLS_NOT_ESTABLISHED"] {
            let network = Json::object().set("status", Json::str("UNAVAILABLE")).set("reason", Json::str(reason));
            let snapshot = Json::object().set("network", network).set("balance", Json::str("999"));
            for (comparison, code) in [("UNOBSERVED", "ACCOUNT_NETWORK_UNAVAILABLE"), ("MISMATCH", "ACCOUNT_IDENTITY_MISMATCH")] {
                let doc = record(&dir, "a", &identity(), 1, comparison, Some(&snapshot), None).unwrap();
                let row = &accounts(&doc)["a"];
                assert_eq!(row.str_field("last_error"), Ok(code));
                assert!(segments(row).is_empty());
            }
        }
    }

    #[test]
    fn identity_mismatch_is_recorded_without_touching_other_accounts() {
        let dir = temp();
        record(&dir, "a", &identity(), 1, "MATCH", Some(&Json::object().set("balance", Json::str("1"))), None).unwrap();
        record(&dir, "b", &Json::object().set("data", Json::str("other")), 1, "MISMATCH",
               Some(&Json::object().set("balance", Json::str("9"))), None).unwrap();
        let doc = view(&dir, None).unwrap();
        let rows = accounts(&doc);
        let a = rows.get("a").cloned().unwrap();
        let b = rows.get("b").cloned().unwrap();
        assert_eq!(a.str_field("identity_comparison").unwrap(), "MATCH");
        assert_eq!(b.str_field("identity_comparison").unwrap(), "MISMATCH");
        assert_eq!(segments(&a).get("balance").unwrap().get("value").unwrap().as_str(), Some("1"));
    }
}
