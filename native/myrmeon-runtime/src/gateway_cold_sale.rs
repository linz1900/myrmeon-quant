//! Restricted transition out of synthetic startup. No public resume request
//! or production writer can attach a recovery scope. The ordinary lane stays
//! closed for the remaining lifetime of this disposable writer.
use super::*;
use crate::account_watch::Fence;
use std::sync::atomic::AtomicBool;

pub(super) struct Scope {
    order: ApprovedOrderRef,
    sessions: [Arc<AtomicBool>; 2],
    fresh_until: std::time::Instant,
    pub(super) fence: Fence,
    pub(super) files: crate::service::ConsentFiles,
}

impl Scope {
    pub(super) fn permits(
        &self,
        order: &ApprovedOrderRef,
        grant: EnqueueGrant,
        cancel: bool,
    ) -> bool {
        !cancel
            && grant.independent.is_some()
            && self.order == *order
            && !self.sessions.iter().any(|s| s.load(Ordering::Acquire))
    }

    pub(super) fn current(&self, now: &MonoTime) -> bool {
        now.ticks_ns < self.order.deadline_mono_ns
            && self.fresh_until > std::time::Instant::now()
            && !self.fence.order(&self.order, now.ticks_ns)
    }
}

impl GatewayWriter {
    pub(crate) fn spot_revision(&self) -> u64 {
        self.lock_gate().independent_epoch
    }

    pub(crate) fn restricted_only(&self) -> bool {
        self.lock_gate().recovered_sale.is_some()
    }

    pub(crate) fn submit_recovered_spot(
        &self,
        permit: crate::service::RecoveredPermit,
    ) -> Option<SubmitAttemptOutcome> {
        let (
            order,
            lease,
            observed_ms,
            expires_mono_ns,
            revision,
            resources,
            sessions,
            fresh_until,
            files,
        ) = permit.into_parts();
        let grant = {
            let mut gate = self.lock_gate();
            let lane = self.lane();
            let now = self.clock.now();
            if self.account != "synthetic"
                || order.mode != Mode::LiveControlled
                || order.strategy_instance.as_str() != "C"
                || order.instrument.as_str() != "ETHUSDT"
                || order.auth_generation != self.auth_generation()
                || self.risk_domain.as_ref() != Some(&order.domain)
                || gate.sealed.contains(&order.logical_order_id)
                || gate.begun.contains(&order.logical_order_id)
                || gate.recovered_sale.is_some()
                || gate.independent_epoch != revision
                || !gate.capital_risk_blocked
                || !gate.capital_unobserved_attempts.is_empty()
                || gate.lane_grant != 0
                || !gate.strategy_grants.is_empty()
                || !matches!(gate.stops.as_slice(),[r] if r.target==StopTarget::Lane &&
                    r.command_id=="startup" && r.reason=="INITIAL_STOP"
                    && r.logical_session==lane.logical_session && r.writer_capability==lane.writer_capability
                    && r.auth_generation.checked_add(1)==Some(order.auth_generation))
                || gate.risk.as_ref().is_some_and(|risk| {
                    risk.loss
                        || risk.conflict
                        || risk.stale(order.auth_generation, now.ticks_ns)
                        || risk.order(&order, now.ticks_ns)
                })
                || !resources.order_allows(
                    &order.logical_order_id,
                    now.ticks_ns,
                    order.auth_generation,
                )
                || !gate
                    .capital_leases
                    .get(&order.strategy_instance)
                    .and_then(Option::as_ref)
                    .is_some_and(|l| {
                        l.approval == lease
                            && !l.expired(self.clock.contract_now_ns(), now.ticks_ns)
                    })
            {
                return None;
            }
            let scope = Scope {
                files,
                order: order.clone(),
                sessions,
                fresh_until,
                fence: Fence {
                    valid_until: Some(expires_mono_ns),
                    proof_generation: Some(order.auth_generation),
                    resources: Some(resources),
                    ..Fence::default()
                },
            };
            // No other request can see an unguarded lane between these two mutations.
            gate.recovered_sale = Some(scope);
            gate.clear_stops(&lane, &StopTarget::Lane);
            EnqueueGrant {
                independent: Some(SpotStamp {
                    epoch: revision,
                    observed_ms,
                    expires_mono_ns,
                }),
                ..gate.grant_for(&order.strategy_instance)
            }
        };
        Some(self.dispatch_order(GatewayOrder {
            personal_permit: None,
            #[cfg(feature = "interval")]
            paper_terms: None,
            cancel: None,
            market: None,
            capital_lease: Some(lease),
            grant,
            order,
            queued_mono_ns: self.clock.now().ticks_ns,
        }))
    }
}
