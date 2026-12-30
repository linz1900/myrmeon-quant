//! A local order owns its reservation. Its observation state is not a lane grant.
//! Admission of another request needs current resources and its own authority.
use super::*;
use myrmeon_core::event::ApprovedOrderRef;
use myrmeon_core::ids::Side;

pub(super) fn disposition_dependency(rt: &Runtime, instrument: &InstrumentId) -> Option<&'static str> {
    if recovery_review::shared_conflict(rt) {
        Some("RECOVERY_SHARED_CONFLICT")
    } else if recovery_review::position_conflict(rt, instrument) {
        Some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED")
    } else {
        None
    }
}

pub(super) fn worker_dependency(rt: &Runtime, proposal: &DecisionProposal) -> Option<&'static str> {
    let missing = missing_clients(rt);
    let owner = &proposal.strategy_instance;
    proposal.actions.iter().find_map(|a| match a {
        Action::PlaceNative { instrument, side: Side::Sell, .. }
        | Action::PlaceIoc { instrument, side: Side::Sell, .. }
            if recovery_review::position_conflict(rt, instrument) =>
            Some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED"),
        Action::PlaceNative { instrument, side, price, native_order, .. } =>
            rt.core().placement_dependency(owner, instrument, *side, *price, Some(native_order), &missing),
        Action::PlaceIoc { instrument, side, price, .. } =>
            rt.core().placement_dependency(owner, instrument, *side, *price, None, &missing),
        Action::BuyFakBudget { instrument, price, .. } =>
            rt.core().placement_dependency(owner, instrument, Side::Buy, *price, None, &missing),
        _ => None,
    })
}

pub(super) fn installed_dependency(rt: &Runtime, order: &ApprovedOrderRef) -> Option<&'static str> {
    if recovery_review::shared_conflict(rt) {
        return Some("RECOVERY_SHARED_CONFLICT");
    }
    if order.side == Side::Sell && recovery_review::position_conflict(rt, &order.instrument) {
        return Some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED");
    }
    rt.core().placement_dependency(&order.strategy_instance, &order.instrument, order.side,
        order.price, order.native_order.as_ref(), &missing_clients(rt))
}

pub(super) struct Pending {
    through: u64,
    sid: u64,
    order: ApprovedOrderRef,
    market: Option<MarketTicket>,
    lease: Digest,
    fence: gateway::PersonalFence,
}

// This is a scope check only. A Worker always needs its original lease.
// Never turn the account's manual grant into strategy authority.
pub(super) fn independent_worker(rt: &Runtime, strategy: &StrategyId) -> bool {
    let resumed = capital::restart::allowed(rt, strategy);
    // Worker restart permission is separate from a running Worker's lease.
    // An unbound Spot obligation still needs the portfolio/history protocol.
    (rt.config.supports_scoped_desk() || rt.config.fixed_margin_books())
        && rt.core().capital().confirmed_contract(strategy).is_some()
        && (rt.economic_restore_complete || resumed) && current(rt)
        // The authenticated admission will evaluate the actual intents
        // against applicable Parent groups before reserving any funds.
        && !rt.stopped_strategies.contains(strategy)
        && !rt.core().strategy_identity_conflicted(strategy)
        && match scope(rt) {
            myrmeon_core::core::OrderScope::Clear => resumed && rt.restore.personal_review_ready,
            held => rt.core().managed_scope_bound(strategy, &held),
        }
        && rt.protection.independent_spot_ready(rt, strategy)
        && rt.protection.holds_verified(rt, None)
}

pub(super) fn queue(rt: &mut Runtime, sid: u64, order: &ApprovedOrderRef,
    market: Option<MarketTicket>, lease: Digest) {
    let pending = Pending {
        through: rt.core().seq(), sid, order: order.clone(), market, lease,
        fence: rt.gateway.worker_fence(&order.strategy_instance),
    };
    rt.capital_owner.as_mut().expect("managed placement").isolated.push_back(pending);
}

pub(super) fn release_confirmed(rt: &mut Runtime) {
    let prefix = rt.journal.durable_prefix();
    while let Some(pending) = rt.capital_owner.as_mut().and_then(|owner|
        owner.isolated.pop_front_if(|v| v.through <= prefix)) {
        let Pending { through, sid, order, market, lease, fence } = pending;
        let owner = &order.strategy_instance;
        let now = rt.authority.now();
        let clean_restart = capital::restart::allowed(rt, owner)
            && rt.economic_restore_complete && !required(rt)
            && rt.protection.independent_spot_ready(rt, owner);
        let permit = (through <= prefix && capital::placement_lease(rt, owner, sid) == Some(lease)
            && (clean_restart || capital::independent_worker(rt, owner))
            && installed_dependency(rt, &order).is_none()
            && rt.core().order(&order.logical_order_id).is_some_and(|o|
                o.state == myrmeon_core::oms::OrderState::Installed && !o.writer_started
                    && o.strategy == *owner && o.client_order_id == order.client_order_id)
            && order.auth_generation == rt.core().auth_generation()
            && order.auth_generation == rt.gateway.auth_generation()
            && (rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))
                || clean_restart && !rt.config.supports_scoped_desk() && !rt.config.fixed_margin_books())
            && protection::final_write_ready(rt, &order, now.ticks_ns))
            .then(|| personal_gateway::Permit::worker(rt, &order, fence, lease)).flatten();
        if let Some(permit) = permit {
            let result = rt.gateway.submit_isolated_personal(permit, market, now.ticks_ns);
            record_placement_handoff(rt, &order, now.ticks_ns, result);
        } else {
            if capital::restart::released(rt, owner) {
                rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
                    &Json::object().set("type", Json::str("CAPITAL_RESTART_PLACEMENT_HELD"))
                        .set("strategy_id", Json::str(owner.as_str()))
                        .set("lease_current", Json::Bool(capital::placement_lease(rt, owner, sid) == Some(lease)))
                        .set("scope_current", Json::Bool(clean_restart || capital::independent_worker(rt, owner)))
                        .set("holds_current", Json::Bool(rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))))
                        .set("risk_current", Json::Bool(protection::final_write_ready(rt, &order, now.ticks_ns)))
                        .set("state", Json::str(format!("{:?}",rt.core().order(&order.logical_order_id).map(|o| o.state)))));
            }
            exit_guard::seal(rt, order.logical_order_id, &now);
        }
        flush_core_events(rt);
    }
}


pub(super) fn candidate(config: &ServiceConfig, state: &RestoreState) -> bool {
    state.epoch > 1 && !state.restore_complete && state.durable_digest.is_some()
        && matches!(state.reason.as_str(), "VENUE_RECONCILIATION_INCOMPLETE" | "RECOVERY_EVIDENCE_CHANGED")
        && state.diagnostics.as_ref().is_some_and(|d| d.bool_field("order_scoped_recheck") == Ok(true)
            && d.get("polymarket_pending_monitors").is_none())
        && config.supports_scoped_desk()
}

pub(super) fn missing_clients(rt: &Runtime) -> BTreeSet<String> {
    let mut missing = rt.restore.held_orders.clone();
    missing.extend(rt.protection.missing_clients().map(str::to_owned));
    missing
}

pub(super) fn scope(rt: &Runtime) -> myrmeon_core::core::OrderScope {
    rt.core().order_scope(&missing_clients(rt))
}

pub(super) fn retained(rt: &Runtime, id: &str) -> bool {
    rt.restore.held_orders.contains(id) || rt.protection.missing_clients().any(|c| c == id)
}

pub(super) fn required(rt: &Runtime) -> bool {
    rt.restore.personal_review_ready || rt.core().capital_domain_uncertain()
        || rt.protection.reservations_only()
}

pub(super) fn current(rt: &Runtime) -> bool {
    shared_dependency(rt).is_none()
}

pub(super) fn shared_dependency(rt: &Runtime) -> Option<&'static str> {
    if recovery_review::shared_conflict(rt) { return Some("RECOVERY_SHARED_CONFLICT"); }
    if rt.journal_integrity_fault.is_some() || rt.journal_invalid_batch {
        return Some("JOURNAL_INTEGRITY_FAULT");
    }
    if rt.historical_read_pending { return Some("HISTORICAL_FINANCIAL_INPUT_PENDING"); }
    if rt.shutdown.active() { return Some("STOP_EFFECTIVE"); }
    if rt.shutdown.rejected_input() || rt.shutdown.reports_pending() {
        return Some("VENUE_REPORTS_PENDING");
    }
    if rt.gateway_disconnected { return Some("GATEWAY_DISCONNECTED"); }
    if rt.backpressure { return Some("SERVICE_BACKPRESSURE"); }
    if !range_verified(rt) { return Some("CLIENT_RANGE_UNAVAILABLE"); }
    rt.core().shared_order_evidence().err()
}

pub(super) fn range_verified(rt: &Runtime) -> bool {
    let core = rt.core();
    // A live, sealed range already has exclusive ownership. Reuse the
    // same generation and prefix proof; never infer it from a label.
    core.client_range_head().is_none()
            || rt.restore.epoch == core.stream_epoch() && rt.journal.epoch() == core.stream_epoch()
                && core.client_range_head().is_some_and(|head| head.stream_epoch == core.stream_epoch()
                    && head.sequence <= rt.journal.durable_prefix())
                && !core.client_range_pending()
                && matches!(rt.client_session, client_session::Session::NativeConfirmed(end)
                    if core.reserved_client_upper_bound() == Some(end))
                && client_session::native::enabled(&rt.config)
                && !core.native_client_allocation_restricted()
                && core.current_native_client_slots().is_some()
}

// Valid only for the bound, already reserved personal order. Never a general
// "risk clear" bit. The gateway also invalidates this proof on any intervening
// report, ledger mutation, watch change, STOP, expiry or grant change.
pub(super) fn personal_permit(rt: &Runtime, order: &myrmeon_core::event::ApprovedOrderRef) -> bool {
    if !rt.config.supports_scoped_desk() || !current(rt) || (!rt.restore.personal_review_ready && !rt.economic_restore_complete)
        || !scope(rt)
            .allows_fresh_request(order.client_order_id.as_str())
        || rt.stopped || rt.core().is_stopped() || rt.gateway.is_stopped()
        || order.strategy_instance.as_str() != "desk-tickets"
        || order.product != rt.config.product || order.domain.as_str() != rt.config.risk_domain
        || order.auth_generation != rt.core().auth_generation()
        || order.auth_generation != rt.gateway.auth_generation()
        || !capital::personal_ready(rt) || rt.protection.uncertain(rt)
        || !protection::final_write_ready(rt, order, rt.authority.now().ticks_ns)
    {
        return false;
    }
    rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))
}
