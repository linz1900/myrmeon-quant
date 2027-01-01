//! Classification only. No result authorizes a posting or changes a deadline.
use crate::capital::{CapitalGrant, CapitalState};
use crate::{EconError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantDiff {
    Unchanged,
    Extend {
        previous_expires_at_ms: u64,
        expires_at_ms: u64,
    },
    /// Requires separate review and admission, even if the new deadline is later.
    Replacement,
}

impl CapitalState {
    /// Compare parsed terms against the exact grant captured at review, including
    /// its prior deadline. Supply the owner's time and recheck at submission.
    /// Authentication, current credential and account binding, STOP, financial
    /// checks for other actions and durable acknowledgement remain caller duties.
    pub fn classify_grant_change(
        &self,
        reviewed: &CapitalGrant,
        requested: &CapitalGrant,
        now_ms: u64,
    ) -> Result<GrantDiff> {
        if now_ms > i64::MAX as u64 || requested.expires_at_ms.is_some_and(|ms| ms > i64::MAX as u64) {
            return Err(EconError::InvalidInput(
                "grant timestamp outside the journal range".into(),
            ));
        }
        if self.confirmed_grant() != Some(reviewed) || !reviewed.contains_time(now_ms) {
            return Err(EconError::Conflict {
                what: "reviewed grant changed, inactive or unconfirmed",
            });
        }
        if requested == reviewed {
            return Ok(GrantDiff::Unchanged);
        }
        if let (Some(previous_expires_at_ms), Some(expires_at_ms)) =
            (reviewed.expires_at_ms, requested.expires_at_ms)
        {
            // Use full typed equality so future policy fields also fail closed.
            let mut extended = reviewed.clone();
            extended.expires_at_ms = requested.expires_at_ms;
            if expires_at_ms > previous_expires_at_ms && requested == &extended {
                return Ok(GrantDiff::Extend { previous_expires_at_ms, expires_at_ms });
            }
        }
        Ok(GrantDiff::Replacement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capital::{CapitalAccountLiability, PendingCapital};
    use crate::{Cash, Digest, InstrumentId, Json};

    fn grant() -> CapitalGrant {
        let row = Json::parse(
            r#"{
                "grant_id":"pool", "grant_generation":3, "principal":"private-operator",
                "principal_limit":"800", "expires_at_ms":1000, "instruments":["BTCUSDT"],
                "task_limits":{"task":{"max_principal":"800","allow_additional_principal":false}},
                "principal_source":{
                    "schema":"myrmeon-desk-principal/1","book":"desk-tickets",
                    "venue":"binance","product":"SPOT","mode":"PAPER","account":"test",
                    "settlement_asset":"USDT","rule":"REVOLVING","rotation_tasks":[],
                    "strategies_by_task":{"task":["A","B"]}
                }
            }"#,
        )
        .unwrap()
        .set("credential_binding", Json::str(Digest::of(b"owner").hex()));
        CapitalGrant::read(&row).unwrap()
    }

    fn state(current: &CapitalGrant) -> CapitalState {
        CapitalState {
            grant: Some(current.clone()),
            ..CapitalState::default()
        }
    }

    #[test]
    fn unchanged_and_later_deadlines_leave_state_intact() {
        let prior = grant();
        let mut capital = state(&prior);
        assert_eq!(
            capital.classify_grant_change(&prior, &prior, 999),
            Ok(GrantDiff::Unchanged)
        );
        capital.committed_principal = Cash::parse("400").unwrap();
        let before = capital.clone();
        for delta in [1, 86_400_000] {
            let mut next = prior.clone();
            next.expires_at_ms = Some(1000 + delta);
            assert_eq!(
                capital.classify_grant_change(&prior, &next, 999),
                Ok(GrantDiff::Extend {
                    previous_expires_at_ms: 1000,
                    expires_at_ms: 1000 + delta,
                })
            );
        }
        assert_eq!(capital, before);
    }

    #[test]
    fn changed_identity_authority_or_terms_require_separate_review() {
        let prior = grant();
        let capital = state(&prior);
        let check = |change: fn(&mut CapitalGrant)| {
            let mut next = prior.clone();
            next.expires_at_ms = Some(1001);
            change(&mut next);
            assert_eq!(
                capital.classify_grant_change(&prior, &next, 900),
                Ok(GrantDiff::Replacement)
            );
        };
        check(|g| g.expires_at_ms = Some(999));
        check(|g| g.grant.generation += 1);
        check(|g| g.grant.grant_id = "other".into());
        check(|g| g.principal = "other".into());
        check(|g| g.credential_binding = Digest::of(b"other"));
        check(|g| g.revoked = true);
        check(|g| g.principal_limit = Some(Cash::parse("801").unwrap()));
        check(|g| g.account_liability = CapitalAccountLiability::FullUsdMWallet);
        check(|g| g.desk_source = None);
        check(|g| {
            g.desk_source
                .as_mut()
                .unwrap()
                .rotation_tasks
                .insert("task".into());
        });
        check(|g| {
            g.instruments.insert(InstrumentId::new("ETHUSDT").unwrap());
        });
        check(|g| {
            g.task_limits
                .insert("second".into(), g.task_limits["task"].clone());
        });
        check(|g| {
            g.task_limits
                .get_mut("task")
                .unwrap()
                .allow_additional_principal = true
        });
        check(|g| {
            g.task_limits.get_mut("task").unwrap().max_principal = Cash::parse("700").unwrap()
        });
        check(|g| {
            g.task_limits
                .get_mut("task")
                .unwrap()
                .max_cumulative_notional = Some(Cash::ZERO)
        });
        let mut finite = prior.clone();
        finite
            .task_limits
            .get_mut("task")
            .unwrap()
            .max_cumulative_notional = Some(Cash::ZERO);
        let mut off = prior.clone();
        off.expires_at_ms = Some(1001);
        assert_eq!(
            state(&finite).classify_grant_change(&finite, &off, 900),
            Ok(GrantDiff::Replacement)
        );
    }

    #[test]
    fn stale_review_cannot_rebase_onto_new_terms_or_deadline() {
        let prior = grant();
        let mut next = prior.clone();
        next.expires_at_ms = Some(1002);
        let changes: [fn(&mut CapitalGrant); 4] = [
            |g| g.expires_at_ms = Some(1001),
            |g| g.grant.generation += 1,
            |g| g.credential_binding = Digest::of(b"changed"),
            |g| g.principal_limit = Some(Cash::parse("900").unwrap()),
        ];
        for change in changes {
            let mut current = prior.clone();
            change(&mut current);
            assert!(matches!(
                state(&current).classify_grant_change(&prior, &next, 900),
                Err(EconError::Conflict { .. })
            ));
        }
    }

    #[test]
    fn timestamps_must_fit_the_journal() {
        let prior = grant();
        let capital = state(&prior);
        let mut next = prior.clone();
        next.expires_at_ms = Some(i64::MAX as u64 + 1);
        assert!(matches!(
            capital.classify_grant_change(&prior, &next, 999),
            Err(EconError::InvalidInput(_))
        ));
        assert!(matches!(
            capital.classify_grant_change(&prior, &prior, u64::MAX),
            Err(EconError::InvalidInput(_))
        ));
    }

    #[test]
    fn expiry_revocation_and_pending_grant_changes_fence_reviews() {
        let prior = grant();
        let mut next = prior.clone();
        next.expires_at_ms = Some(1001);
        let denied = |capital: &CapitalState, now| {
            for requested in [&prior, &next] {
                assert!(matches!(
                    capital.classify_grant_change(&prior, requested, now),
                    Err(EconError::Conflict { .. })
                ));
            }
        };
        denied(&CapitalState::default(), 999);
        denied(&state(&prior), 1000);
        let mut expired = state(&prior);
        expired.expired_grant_generation = prior.generation;
        denied(&expired, 999); // Clock rollback after journaled expiry.
        let mut revoked = prior.clone();
        revoked.revoked = true;
        denied(&state(&revoked), 999);
        let mut pending = state(&prior);
        pending.pending = Some(PendingCapital {
            command_id: "change".into(),
            prior_membership: None,
            all_managed: true,
            affected_strategies: Default::default(),
            credits: Default::default(),
            returned: None,
        });
        denied(&pending, 999);
    }
}
