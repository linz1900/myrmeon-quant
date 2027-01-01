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
    if order.mode.uses_native_venue() {
        if let Some(reason) = rt.core().installed_position_block(&order.logical_order_id) {
            return Some(reason);
        }
    }
    if order.side == Side::Sell && recovery_review::position_conflict(rt, &order.instrument) {
        return Some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED");
    }
    let missing = missing_clients(rt);
    if order.mode.uses_native_venue() && (required(rt) || !missing.is_empty()) {
        match rt.core().checked_order_scope(&missing) {
            Err(reason) => return Some(reason),
            Ok(cut) if !cut.allows_fresh_request(order.client_order_id.as_str()) =>
                return Some("RETAINED_ORDER_HOLD_UNVERIFIED"),
            _ => {}
        }
    }
    rt.core().placement_dependency(&order.strategy_instance, &order.instrument, order.side,
        order.price, order.native_order.as_ref(), &missing)
}

// Both origins bind the full reservation at durable release and on any later
// change to the open-order set. Looking up a client label alone is insufficient.
pub(super) fn installed(rt: &Runtime, order: &ApprovedOrderRef) -> bool {
    rt.core().order_by_client_id(order.client_order_id.as_str()).is_some_and(|o|
        o.id == order.logical_order_id && o.state == myrmeon_core::oms::OrderState::Installed
        && !o.writer_started && !o.handed_off && o.attempt_id.is_none() && o.venue_order_id.is_none()
        && o.strategy == order.strategy_instance && o.auth_generation == order.auth_generation
        && o.product == order.product && o.venue == order.venue && o.instrument == order.instrument
        && o.side == order.side && o.price == order.price && o.qty == Cash::from(order.qty)
        && o.native_order == order.native_order && o.buy_budget == order.buy_budget
        && o.perp_estimate == order.perp_estimate && o.close_authority_ref == order.close_authority_ref
        && o.filled_qty.is_zero() && o.fills.is_empty() && o.fees.is_zero()
        && o.reserved_cash == order.reserved_cash && o.reserved_qty == Cash::from(order.reserved_qty)
        && o.reserved_fee == order.reserved_fee && o.deadline_mono_ns == order.deadline_mono_ns
        && o.reduce_only == order.perp_options.reduce_only && o.close_only == order.perp_options.close_only)
}

// A market cut can arrive after reservation with no intervening admission.
// The exact history handoff has its own source and mark continuity checks
// in independent_spot::observe_mark. Never revoke it on an unrelated tick.
pub(super) fn observe_spot_mark(rt: &mut Runtime, cut: &MarketCut) {
    let limits = &rt.config.limits;
    if rt.config.product != Product::Spot
        || !(limits.max_position_notional.is_positive() || limits.max_account_position_notional.is_positive())
    {
        return;
    }
    // Zero explicitly denies valuation. Leaving the mark absent would let
    // Core fall back to a proposal's earlier price-band reference.
    let mark = rt.risk_time(&cut.cut_ref, rt.authority.now().ticks_ns)
        .and_then(|_| cut.last_price.or_else(|| cut.bids.first().map(|bid| bid.price)))
        .unwrap_or(Price::ZERO);
    if rt.core().spot_position_mark(&cut.instrument) != Some(mark) {
        revalue_spot(rt, &cut.instrument, mark);
    }
}

// Order intake still fences a previous exact history handoff.
pub(super) fn spot_mark(rt: &mut Runtime, symbol: &InstrumentId, mark: Price) {
    rt.gateway.invalidate_independent_spot();
    revalue_spot(rt, symbol, mark);
}

// check_position_v2 values held Spot inventory for buys on this symbol.
// Its account limit covers every owner of that symbol. Sales do not rely
// on this notional check. Loss protection has its own mark and expiry fence.
fn revalue_spot(rt: &mut Runtime, symbol: &InstrumentId, mark: Price) {
    let limits = &rt.core().config().limits;
    if (limits.max_position_notional.is_positive() || limits.max_account_position_notional.is_positive())
        && rt.core().spot_position_mark(symbol) != Some(mark)
    {
        // Review the incoming mark before installing it. A failed review is
        // retired under the first-write gate and cannot revive on a later tick.
        rt.gateway.review_placements(|order, _| order.product != Product::Spot
            || order.side != Side::Buy || &order.instrument != symbol
            || installed(rt, order)
                && rt.core().installed_spot_position_block_at(&order.logical_order_id, mark).is_none());
    }
    rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane")
        .set_spot_position_mark(symbol, mark);
}

// Only for the single writer's local order intake and known transport updates.
// A new reservation is cumulative and cannot spend an existing hold. The prior
// order can therefore write before publication. The new order cannot be queued
// until publication completes. An unclassified financial input, a report or a
// control change must fence the affected writers before installation instead.
pub(super) fn update<T>(rt: &mut Runtime, apply: impl FnOnce(&mut Runtime) -> Result<T>) -> Result<T> {
    if !rt.gateway.begin_order_update() {
        return apply(rt);
    }
    let cursor = rt.core().resource_cursor();
    let before = rt.core().seq();
    let result = apply(rt);
    // A receipt (even an accepted idle decision) may advance both Journal
    // and financial revisions with no new liability. Use actual OMS edits.
    let edited = rt.core().resource_edits(&cursor).is_none_or(|mut edits| edits.next().is_some());
    if edited {
        if result.is_err() {
            rt.gateway.invalidate_placement_proofs();
            return result;
        }
        protection::refresh_resource(rt);
        rt.gateway.publish_reviews(None, |order, source, resolved| placement_current(rt, order, source, resolved));
    } else if rt.core().seq() != before {
        // A conflicting decision can close an owner without editing the OMS.
        rt.gateway.review_placements(|order, _| !rt.core().strategy_identity_conflicted(&order.strategy_instance));
    }
    result
}

fn placement_current(rt: &Runtime, order: &ApprovedOrderRef, source: gateway::PlacementSource,
    resolved: bool) -> bool {
    // The Service owns the applied cut. A producer may register the next
    // batch at any point during review. Check for it *after* the full
    // decision so that a late registration cannot retire an unrelated order.
    let valid = match source {
        gateway::PlacementSource::Worker(sid, lease) => worker_permit(rt, order, sid, lease, resolved),
        gateway::PlacementSource::Personal { retained, ref request } => personal_permit(rt, order, retained, request),
        gateway::PlacementSource::Ordinary => ordinary_current(rt, order),
        gateway::PlacementSource::Leased(sid, lease) => ordinary_current(rt, order)
            && (!resolved && !required(rt) || worker_permit(rt, order, sid, lease, resolved)),
        gateway::PlacementSource::Exit { through, worker } =>
            operator::exit_current(rt, order, through, worker)
                && (!resolved || worker.is_some() && capital::resolved_worker(rt, order)),
    };
    if valid || !rt.shutdown.reports_pending() || rt.shutdown.rejected_input() {
        return valid;
    }
    // The writer still requires the newer count. Keep all negative economic
    // checks active during the batch, including for interleaved writer facts.
    installed(rt, order) && installed_dependency(rt, order).is_none()
        && rt.core().shared_order_evidence().is_ok()
        && protection::final_write_ready(rt, order, rt.authority.now().ticks_ns)
        && match source {
            gateway::PlacementSource::Personal { request, .. } => personal_terms_current(rt, order, &request),
            _ => true,
        }
}

// This check adds the same delivery and reservation review to an ordinary
// native placement without changing its original Worker or capital gate.
pub(super) fn ordinary_current(rt: &Runtime, order: &ApprovedOrderRef) -> bool {
    ordinary_blocker(rt, order).is_none()
}

pub(super) fn ordinary_blocker(rt: &Runtime, order: &ApprovedOrderRef) -> Option<&'static str> {
    // A direct handoff has no Service queue to return to. Prepare against
    // the applied state. The writer still requires every registered input.
    applied_dependency(rt)
        .or_else(|| (!installed(rt, order)).then_some("ORDER_BINDING_INVALIDATED"))
        .or_else(|| installed_dependency(rt, order))
        .or_else(|| (rt.stopped || rt.core().is_stopped()
            || rt.stopped_strategies.contains(&order.strategy_instance)).then_some("STOP_CLOSED"))
        .or_else(|| rt.core().strategy_identity_conflicted(&order.strategy_instance).then_some("DECISION_IDENTITY_CONFLICT"))
        .or_else(|| (order.auth_generation != rt.core().auth_generation()
            || order.auth_generation != rt.gateway.auth_generation()).then_some("STALE_AUTH_GENERATION"))
        .or_else(|| (!protection::final_write_ready(rt, order, rt.authority.now().ticks_ns)).then_some("RISK_RESTRICTED"))
}

// Only the financial FIFO can provide the input barrier. Bind the prior
// local attempt, then let Core validate the full report and its economics.
// A report kind or a matching trade label cannot establish either fact.
pub(super) fn delivery_order(rt: &Runtime, report: &VenueReport) -> Option<myrmeon_core::ids::LogicalOrderId> {
    let core = rt.core();
    if report.account != core.config().descriptor.account
        || rt.historical_read_pending || core.held_historical_input().is_some()
        || !rt.shutdown.reports_pending() || rt.shutdown.rejected_input()
    {
        return None;
    }
    let order = core.order_by_client_id(&report.client_order_id)?;
    (order.writer_started && order.attempt_id.is_some()
        && order.venue == report.venue && order.instrument == report.instrument
        && (report.venue_order_id.is_empty()
            || order.venue_order_id.as_ref().is_none_or(|id| id == &report.venue_order_id)))
        .then_some(order.id)
}

pub(super) fn publish_delivery(rt: &Runtime) {
    let through = rt.shutdown.applied_reports();
    if !rt.shutdown.delivery.intact_at(through) {
        // Preserve negative decisions even between two reports of one batch.
        // No positive review can advance while a later input is outstanding.
        rt.gateway.publish_reviews(None, |order, source, resolved| placement_current(rt, order, source, resolved));
        return;
    }
    rt.gateway.publish_reviews(Some(through), |order, source, resolved| placement_current(rt, order, source, resolved));
}

pub(super) fn update_core<T>(rt: &mut Runtime, apply: impl FnOnce(&mut EconomicCore) -> Result<T>) -> Result<T> {
    update(rt, |rt| apply(rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane")))
}

pub(super) fn writer_fact(rt: &mut Runtime, fact: &myrmeon_core::event::TransportFact,
    logical: &LogicalTime, mono: &MonoTime) -> Result<RiskDomainId> {
    use myrmeon_core::event::TransportKind::*;
    if matches!(fact.kind, PossiblySent | CancelPossiblySent)
        && rt.gateway.awaiting_attempt(fact.attempt_id) && rt.core().order(&fact.logical_order_id).is_some()
    {
        // The writer registered this attempt before releasing its gate.
        // Defer any economic review until the Service has installed the
        // entire change, including the first transition to retained holds.
        rt.gateway.invalidate_independent_spot();
        rt.gateway.review_placements(|o, _| o.logical_order_id != fact.logical_order_id);
        let result = rt.domains.route_transport_fact(fact, logical, mono);
        if result.as_ref() != Ok(&rt.risk_domain) {
            rt.gateway.invalidate_placement_proofs();
        }
        return result;
    }
    if !matches!(fact.kind, WriterStarted | HandedOff | ProvenNotSent |
        CancelWriterStarted | CancelHandedOff | CancelProvenNotSent | CancelRefused)
        || rt.core().order(&fact.logical_order_id).is_none()
    {
        rt.gateway.invalidate_placement_proofs();
        return rt.domains.route_transport_fact(fact, logical, mono);
    }
    // Close the original one-shot identity before updating its row. An
    // already-started fragment retains the ordinary per-fragment checks.
    rt.gateway.review_placements(|o, _| o.logical_order_id != fact.logical_order_id);
    let result = update(rt, |rt| rt.domains.route_transport_fact(fact, logical, mono));
    if result.is_err() {
        rt.gateway.invalidate_placement_proofs();
    }
    result
}

// An ambiguous DELETE keeps the original open order. Include it in the
// reservation check even if it is still ACKED. A competing terminal report
// has its own application barrier and may already have settled the order.
fn bounded_attempt(rt: &Runtime, fact: &TransportFact) -> bool {
    use myrmeon_core::event::TransportKind::*;
    let Some(row) = rt.core().order(&fact.logical_order_id) else { return false; };
    if !row.writer_started || row.attempt_id.is_none() || match fact.kind {
        PossiblySent => row.attempt_id != Some(fact.attempt_id),
        CancelPossiblySent => row.cancel_attempt != Some(fact.attempt_id)
            || row.cancel_transport != Some(CancelPossiblySent),
        _ => true,
    } { return false; }
    let mut missing = missing_clients(rt);
    if row.is_open() { missing.insert(row.client_order_id.as_str().to_owned()); }
    match rt.core().checked_order_scope(&missing) {
        Ok(myrmeon_core::core::OrderScope::Retained { clients, .. }) =>
            !row.is_open() || clients.contains(row.client_order_id.as_str()),
        Ok(myrmeon_core::core::OrderScope::Clear) => !row.is_open(),
        _ => false,
    }
}

pub(super) fn finish_writer(rt: &mut Runtime, fact: &TransportFact, applied: bool, replay: bool) {
    use myrmeon_core::event::TransportKind::*;
    rt.observe_scoped_responsibility(fact.logical_order_id);
    let pending = !replay && applied && matches!(fact.kind, PossiblySent | CancelPossiblySent)
        && rt.gateway.awaiting_attempt(fact.attempt_id);
    let bounded = pending && applied_dependency(rt).is_none() && bounded_attempt(rt, fact);
    let entered = bounded && fact.kind == PossiblySent && rt.economic_restore_complete
        && !rt.restore.personal_review_ready && !rt.protection.reservations_only()
        && rt.core().order(&fact.logical_order_id)
            .is_some_and(|o| o.state == myrmeon_core::oms::OrderState::Unknown);
    capital::refresh_after_report(rt, false, entered);
    flush_core_events(rt);
    if pending {
        if bounded && applied_dependency(rt).is_none() {
            rt.gateway.publish_attempt(fact.attempt_id,
                |order, source, resolved| placement_current(rt, order, source, resolved));
        } else {
            rt.gateway.invalidate_placement_proofs();
            rt.gateway.record_capital_attempt_observed(fact.attempt_id);
        }
    }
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
pub(super) fn independent_worker(rt: &Runtime, strategy: &StrategyId, resolved: bool) -> bool {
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
            myrmeon_core::core::OrderScope::Clear if resolved => rt.economic_restore_complete && !required(rt),
            myrmeon_core::core::OrderScope::Clear => resumed && rt.restore.personal_review_ready,
            held => !resolved && rt.core().managed_scope_bound(strategy, &held),
        }
        && rt.protection.worker_lease_ready(rt, strategy)
        && rt.protection.holds_verified(rt, None)
}

pub(super) fn queue(rt: &mut Runtime, sid: u64, order: &ApprovedOrderRef,
    market: Option<MarketTicket>, lease: Digest) {
    let pending = Pending {
        through: rt.core().seq(), sid, order: order.clone(), market, lease,
        fence: rt.gateway.placement_fence(order, Some((sid, lease))),
    };
    rt.capital_owner.as_mut().expect("managed placement").isolated.push_back(pending);
}

fn clean_restart(rt: &Runtime, owner: &StrategyId) -> bool {
    capital::restart::allowed(rt, owner) && rt.economic_restore_complete
        && !required(rt) && rt.protection.independent_spot_ready(rt, owner)
}

// Journal release and subsequent rechecks use the same original Worker
// session, lease and restart proof. Manual account authority never substitutes.
pub(super) fn worker_permit(rt: &Runtime, order: &ApprovedOrderRef, sid: u64, lease: Digest, resolved: bool) -> bool {
    worker_blocker(rt, order, sid, lease, resolved).is_none()
}

fn worker_blocker(rt: &Runtime, order: &ApprovedOrderRef, sid: u64, lease: Digest, resolved: bool) -> Option<&'static str> {
    let owner = &order.strategy_instance;
    let clean = clean_restart(rt, owner);
    // A pre-drain placement cannot borrow the ticket for a new approved exit.
    if rt.protection.reducing(owner) { return Some("REDUCTION_ONLY"); }
    if capital::placement_lease(rt, owner, sid) != Some(lease) { return Some("WORKER_LEASE_INVALIDATED"); }
    let covered = if resolved { capital::resolved_worker(rt, order) } else { clean || capital::independent_worker(rt, owner) };
    if !covered { return Some("WORKER_SCOPE_INVALIDATED"); }
    if let Some(reason) = installed_dependency(rt, order) { return Some(reason); }
    if !installed(rt, order) { return Some("ORDER_BINDING_INVALIDATED"); }
    if order.auth_generation != rt.core().auth_generation() || order.auth_generation != rt.gateway.auth_generation() {
        return Some("STALE_AUTH_GENERATION");
    }
    if !(rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))
        || clean && !rt.config.supports_scoped_desk() && !rt.config.fixed_margin_books())
    {
        return Some("RESERVATION_UNVERIFIED");
    }
    (!protection::final_write_ready(rt, order, rt.authority.now().ticks_ns)).then_some("RISK_RESTRICTED")
}

pub(super) fn release_confirmed(rt: &mut Runtime) {
    let prefix = rt.journal.durable_prefix();
    while let Some(pending) = rt.capital_owner.as_mut().and_then(|owner|
        owner.isolated.pop_front_if(|v| v.through <= prefix)) {
        let Pending { through, sid, order, market, lease, fence } = pending;
        let owner = &order.strategy_instance;
        let now = rt.authority.now();
        let blocker = if through > prefix { Some("AWAITING_JOURNAL") }
            else { worker_blocker(rt, &order, sid, lease, fence.resolved_hold()) };
        let permit = blocker.is_none()
            .then(|| personal_gateway::Permit::worker(rt, &order, fence.clone(), lease)).flatten();
        if let Some(permit) = permit {
            let result = rt.gateway.submit_reviewed_placement(permit, market, now.ticks_ns);
            record_placement_handoff(rt, &order, now.ticks_ns, result);
        } else {
            if super::defer_selected(rt, &order) {
                rt.capital_owner.as_mut().expect("pending owner").isolated.push_front(
                    Pending { through, sid, order, market, lease, fence });
                return;
            }
            if capital::restart::released(rt, owner) {
                rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
                    &Json::object().set("type", Json::str("CAPITAL_RESTART_PLACEMENT_HELD"))
                        .set("strategy_id", Json::str(owner.as_str()))
                        .set("lease_current", Json::Bool(capital::placement_lease(rt, owner, sid) == Some(lease)))
                        .set("scope_current", Json::Bool(clean_restart(rt, owner) || capital::independent_worker(rt, owner)))
                        .set("holds_current", Json::Bool(rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))))
                        .set("risk_current", Json::Bool(protection::final_write_ready(rt, &order, now.ticks_ns)))
                        .set("state", Json::str(format!("{:?}",rt.core().order(&order.logical_order_id).map(|o| o.state)))));
            }
            exit_guard::seal_for(rt, order.logical_order_id, &now, blocker.unwrap_or("PLACEMENT_REVIEW_INVALIDATED"));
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
    applied_dependency(rt).or_else(|| rt.shutdown.reports_pending().then_some("VENUE_REPORTS_PENDING"))
}

fn applied_dependency(rt: &Runtime) -> Option<&'static str> {
    if recovery_review::shared_conflict(rt) { return Some("RECOVERY_SHARED_CONFLICT"); }
    if rt.journal_integrity_fault.is_some() || rt.journal_invalid_batch {
        return Some("JOURNAL_INTEGRITY_FAULT");
    }
    if rt.historical_read_pending { return Some("HISTORICAL_FINANCIAL_INPUT_PENDING"); }
    if rt.shutdown.active() { return Some("STOP_EFFECTIVE"); }
    if rt.shutdown.rejected_input() {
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

fn personal_terms_current(rt: &Runtime, order: &ApprovedOrderRef, id: &str) -> bool {
    let core = rt.core();
    let owner = &order.strategy_instance;
    if core.personal_order_ref(id) != Some(order) { return false; }
    let Some(terms) = core.personal_terms(id) else { return false; };
    let Ok(reduction) = core.personal_reduction_available(owner, terms, core.order(&order.logical_order_id))
        else { return false; };
    (!order.perp_options.reduce_only || reduction)
        && rt.protection.personal_restriction(rt, owner, reduction).is_none()
}

// Valid only for the bound, already reserved personal order. Never a general
// "risk clear" bit. A report, lost coverage, STOP, expiry, grant change
// or a new obligation that invalidates this order retires its proof.
pub(super) fn personal_permit(rt: &Runtime, order: &ApprovedOrderRef, retained: bool, id: &str) -> bool {
    let isolated = retained || required(rt);
    if !installed(rt, order) || installed_dependency(rt, order).is_some()
        || rt.stopped_strategies.contains(&order.strategy_instance)
        || rt.core().strategy_identity_conflicted(&order.strategy_instance)
        || !rt.config.manual_orders_authorized() || !current(rt)
        || isolated && !rt.config.supports_scoped_desk()
        || (!rt.restore.personal_review_ready && !rt.economic_restore_complete)
        || !personal_terms_current(rt, order, id)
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
    !isolated || rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))
}
