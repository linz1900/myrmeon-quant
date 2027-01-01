//! Manual contract controls. Called after authenticated strategy-control dispatch.
//! No placement action, grant editing, or automatic retry is available here.
use super::*;
use myrmeon_core::{
    cancel::CancelIntent,
    event::{ApprovedOrderRef, TransportKind},
    ids::{LogicalOrderId, Side},
    oms::OrderEntry,
};

const SCOPE: &str = "manual-reducing";
const EXIT_COMPLETE: &str = "approved wind-down reconciled";
fn denied() -> EconError {
    EconError::Unsupported("MANUAL_CONTRACT_SCOPE_MISMATCH")
}

fn binding(config: &ServiceConfig) -> Result<(&StrategyId, &str)> {
    let id = config
        .execution_risk
        .as_ref()
        .ok_or_else(denied)?
        .str_field("manual_operator")?;
    let grant = config.sole_execution_grant().ok_or_else(denied)?;
    let native = match (config.product, config.venue_name.as_str()) {
        (Product::PredictionClaim, _) => config.polymarket.is_some() && config.binance.is_none(),
        (Product::Spot, "binance" | "binance-spot")
        | (Product::Perpetual, "binance" | "binance-usdm") => {
            config.binance.is_some()
                && config.polymarket.is_none()
                && config
                    .allocations
                    .iter()
                    .all(|(s, _, _)| s == grant.strategy_id.as_str())
                && config
                    .inventory
                    .iter()
                    .all(|(s, _, _, _)| s == grant.strategy_id.as_str())
        }
        _ => false,
    };
    if !matches!(config.mode, Mode::Live | Mode::LiveControlled)
        || config.control_token.is_empty()
        || config.control_token == config.token
        || id != grant.authorization_ref
        || !id.starts_with("operator-")
        || !native
        || config.mode == Mode::Live
            && (!config
                .live_strategy_expiries
                .contains_key(&grant.strategy_id)
                || config.live_config_digest.is_none())
    {
        return Err(denied());
    }
    Ok((&grant.strategy_id, id))
}

pub(super) fn restore(config: &ServiceConfig, core: &EconomicCore) -> Result<Option<StrategyId>> {
    if config
        .execution_risk
        .as_ref()
        .is_some_and(|v| v.get("manual_exit").is_some())
        && (!allows_exit(config) || binding(config).is_err())
    {
        return Err(denied());
    }
    let record = core.risk_record(SCOPE);
    if config.has_manual_book() {
        return if record.is_none() && config.execution_authorizations.is_empty() {
            Ok(None)
        } else {
            Err(denied())
        };
    }
    if record.is_none()
        && config
            .execution_risk
            .as_ref()
            .and_then(|v| v.get("manual_operator"))
            .is_none()
    {
        return Ok(None);
    }
    let (owner, id) = binding(config)?;
    let Some(record) = record else {
        return Ok(None);
    };
    let v = record.get("value").ok_or_else(denied)?;
    if v.str_field("contract")? != id
        || v.str_field("strategy")? != owner.as_str()
        || (config.binance.is_some() || v.get("product").is_some())
            && (v.str_field("product")? != config.product.as_str()
                || v.str_field("venue")? != config.venue_name
                || v.str_field("instrument")? != config.instrument)
        || !matches!(v.str_field("state")?, "REDUCING" | "DRAINING")
        || (v.str_field("state")? == "DRAINING" && !allows_exit(config))
    {
        return Err(denied());
    }
    Ok(Some(owner.clone()))
}

fn operator_lease(rt: &Runtime, owner: &StrategyId) -> bool {
    if rt.config.personal_books() && rt.core().capital().contract(owner).is_some() {
        let now = super::capital::contract_now_ms(rt);
        rt.core().capital().active_contract(owner, now).is_some()
            && rt.gateway.capital_lease_active(owner)
    } else {
        rt.gateway.strategy_lease_active(owner)
    }
}

// A completed order review proves the replayed liabilities, never permission
// to send. Keep the account view incomplete and inspect the selected book only.
pub(super) fn reviewed_book(rt: &Runtime, owner: &StrategyId) -> bool {
    let core = rt.core();
    rt.restore.personal_review_ready && rt.restore.epoch > 1
        && rt.restore.durable_digest.is_some()
        && rt.restore.epoch == core.stream_epoch() && rt.journal.epoch() == core.stream_epoch()
        && rt.journal.durable_prefix() >= rt.restore.correction_end
        && rt.config.personal_books() && core.capital().contract(owner).is_some()
        && order_isolation::current(rt)
        && !matches!(order_isolation::scope(rt), myrmeon_core::core::OrderScope::SharedEvidenceRequired)
}

// Only the independently reopened operator lane can manage a recovered book.
// A resumed Worker, even when authorized to trade under the startup STOP,
// cannot reopen this lane. Cancel still needs the original order approval;
// placing an exit also needs the current contract, Worker and resource proof.
fn reviewed_operator(rt: &Runtime, owner: &StrategyId) -> bool {
    if rt.send_control != "AUTHORIZED" || rt.scoped_stops.invalid
        || rt.durable_fences.contains_key(owner) || !reviewed_book(rt, owner)
    { return false; }
    bound_operator(rt, owner)
}

fn bound_operator(rt: &Runtime, owner: &StrategyId) -> bool {
    let capital = rt.core().capital();
    let Some(grant) = capital.grant() else { return false; };
    grant.principal == "private-operator" && capital.pending_receipt().is_none()
        && capital.cancellation_grant(owner).is_some()
        && super::capital::manual_cancel_owner_ready(rt, grant.credential_binding)
        && if rt.config.has_manual_book() {
            rt.config.manual_operator() == Some("private-operator")
                && rt.config.execution_authorizations.is_empty()
                && rt.config.accepts_principal_grant(grant)
        } else {
            binding(&rt.config).is_ok()
        }
}

// REDUCE_ONLY only restricts an active book. A CLOSE_AND_STOP request
// additionally consumes the existing exit rule and live execution lease.
fn control_ready(rt: &Runtime, owner: &StrategyId, id: &str) -> bool {
    let capital = rt.core().capital();
    if capital.contract(owner).is_none() {
        return rt.economic_restore_complete && binding(&rt.config) == Ok((owner, id));
    }
    cancellation_allowed(rt, owner, true) && bound_operator(rt, owner)
        && capital.active_contract(owner, capital::contract_now_ms(rt))
            .is_some_and(|contract| contract.contract_id == id)
}

fn cancel_gate(rt: &Runtime, owner: &StrategyId) -> bool {
    cancellation_allowed(rt, owner, false)
}

// An explicit, revision-bound personal cancellation has its own journaled deadline.
// Never use this authority for strategy cancellations or automatic wind-down.
pub(super) fn cancellation_allowed(rt: &Runtime, owner: &StrategyId, personal: bool) -> bool {
    (rt.economic_restore_complete || reviewed_operator(rt, owner)
        || (personal && rt.restore.personal_review_ready && rt.config.manual_orders_authorized()
            && rt.config.original_book_owner() == Ok(owner.as_str())))
        && !rt.stopped
        && !rt.core().is_stopped()
        && !rt.gateway.is_strategy_stopped(owner)
        && !rt.gateway.identity_conflicted(owner)
        && !rt.stopped_strategies.contains(owner)
        && !rt.core().strategy_identity_conflicted(owner)
        && !rt.backpressure
        && !rt.gateway_disconnected
        && matches!(rt.send_control, "AUTHORIZED" | "SCOPED_RESTART_AUTHORIZED")
        && rt.core().auth_generation() == rt.gateway.auth_generation()
        && ((personal && (rt.core().capital().contract(owner).is_none()
            || rt.core().capital().confirmed_contract(owner).is_some()
            || (rt.config.has_manual_book()
                && rt.core().capital().cancellation_grant(owner).is_some())))
            || operator_lease(rt, owner) || (rt.config.mode == Mode::LiveControlled
            && rt.core().capital().contract(owner).is_none()))
}

// A ticket has one durable execution receipt. Subscriptions use the
// independently indexed native strategy approval for the selected order.
fn approval_cursor(rt: &Runtime, order: &OrderEntry, execution: Option<&str>) -> Option<u64> {
    let core = rt.core();
    let active = core.confirmed_order_approval(&order.id);
    let Some(execution) = execution else { return active; };
    let key = core.capital().execution_consumed_by(execution)?;
    let record = core.decision(key)?;
    let receipt = &record.receipt;
    let [approved] = receipt.order_refs.as_slice() else { return None; };
    if receipt.disposition != myrmeon_core::event::Disposition::Accepted
        || receipt.decision_key != key || approved.logical_order_id != order.id
        || approved.strategy_instance != order.strategy || approved.client_order_id != order.client_order_id
        || approved.venue != order.venue || approved.instrument != order.instrument
        || approved.product != order.product || approved.auth_generation != order.auth_generation
        || approved.mode != rt.config.mode || approved.domain != rt.risk_domain
        || approved.logical_payload_digest != record.payload_digest || approved.native_order != order.native_order
        || approved.side != order.side || approved.price != order.price || Cash::from(approved.qty) != order.qty
        || order.is_open() && active != Some(receipt.accepted_cursor)
    {
        return None;
    }
    Some(receipt.accepted_cursor)
}

fn cancel_window(rt: &Runtime, owner: &StrategyId, id: &str, key: &LogicalOrderId) -> Result<i64> {
    checked_order_window(rt, owner, id, key, false)
}

fn checked_order_window(rt: &Runtime, owner: &StrategyId, id: &str, key: &LogicalOrderId,
                        status_only: bool) -> Result<i64> {
    let config = &rt.config;
    let core = rt.core();
    if !status_only && core.order(key).is_some_and(|o|
        order_isolation::retained(rt, o.client_order_id.as_str()))
    {
        return Err(denied());
    }
    // This lookup also authenticates historical STATUS and receipt replay.
    // Apply the lost-tail veto only to requests for a new dispatch.
    let capital = core.capital();
    if let Some(contract) = capital.contract(owner) {
        let order = core.order(key).ok_or_else(denied)?;
        let bound = capital.order_owner(key).ok_or_else(denied)?;
        let scope = &core.config().descriptor;
        let grant = capital.grant().ok_or_else(denied)?;
        let historical = contract.contract_id != id;
        if &bound.strategy != owner || &order.strategy != owner || bound.contract_id != id
            || scope.account.as_str() != config.account || scope.mode != config.mode
            || scope.risk_domain != rt.risk_domain || scope.risk_domain.as_str() != config.risk_domain
            || scope.venue.as_str() != config.venue_name || scope.product != config.product
            || order.venue != scope.venue || order.product != scope.product
            || order.is_open() && !matches!(order.state,
                myrmeon_core::oms::OrderState::Acked | myrmeon_core::oms::OrderState::PartiallyFilled)
            || grant.principal != "private-operator"
            || !super::capital::manual_cancel_owner_ready(rt, grant.credential_binding)
            || core.pending_capital_receipt().is_some()
        {
            return Err(denied());
        }
        let approval = if status_only && historical && config.has_manual_book()
            && bound.execution_id.is_none() && order.state.is_terminal()
        {
            core.terminal_contract_approval(key)
        } else {
            approval_cursor(rt, order, bound.execution_id.as_deref())
        }.ok_or_else(denied)?;
        capital.cancellation_owner(key, &order.instrument, approval, rt.journal.durable_prefix())
            .ok_or_else(denied)?;
        if config.has_manual_book() {
            if !config.execution_authorizations.is_empty() || !config.accepts_principal_grant(grant)
                || bound.execution_id.is_some()
            {
                return Err(denied());
            }
            return Ok(config.order_deadline_ns);
        }
        // Preserve the old, narrower authenticated single-ticket exception.
        // A non-desk subscription cannot inherit it by changing its label.
        if historical && (!config.personal_books() || bound.execution_id.is_none()
            || capital.confirmed_contract(owner).is_none() || grant.grant != bound.grant)
        {
            return Err(denied());
        }
    } else if config.has_manual_book() || capital.order_owner(key).is_some() {
        return Err(denied());
    }
    let grant = config.sole_execution_grant().ok_or_else(denied)?;
    Ok(grant.max_order_deadline_ns.min(config.order_deadline_ns))
}

fn allows_exit(c: &ServiceConfig) -> bool {
    let Some(grant) = c.sole_execution_grant() else { return false; };
    c.single_contract.is_none()
        // A single strategy input must describe the entire position it can close.
        && (c.binance.is_none() || !c.perp_hedge_mode)
        && (c.spot_instruments.is_empty() || c.personal_books()
            && c.spot_instruments.values().all(|(_, members)| members.is_empty()
                || c.product == Product::Perpetual && members.len()==1
                && !members.contains(grant.strategy_id.as_str())))
        && c.execution_risk.as_ref().is_some_and(|v| {
            v.get("manual_exit").is_some_and(|p| limits(p).is_ok())
                && v.bool_field("account_watch") == Ok(true)
        })
}

pub(super) fn book_key(core:&EconomicCore,owner:&StrategyId,base:&str)->String {
    core.contract_exit_key(owner, base)
}

fn completion_key(core: &EconomicCore, owner: &StrategyId, id: &str) -> String {
    match core.capital().contract(owner) {
        Some(c) => format!("flat-{}", Digest::of_json(&c.to_json()).hex()),
        None => format!("flat-{id}"),
    }
}

// A scoped retirement needs both the persisted revocation and the economic
// end of this exact installation. Reconstruct it from the same facts on restart.
fn durable_completion(rt: &Runtime, owner: &StrategyId, id: &str) -> bool {
    let c = rt.core();
    let Some(contract) = c.capital().contract(owner) else { return false };
    if contract.contract_id != id || rt.scoped_stops.invalid
        || !rt.stopped_strategies.contains(owner) || !rt.gateway.is_strategy_stopped(owner)
    { return false; }
    let key = completion_key(c, owner, id);
    let Some(row) = rt.scoped_stops.commands.get(&key) else { return false };
    let Some((target, command)) = row.capital_stop else { return false };
    row.reason == EXIT_COMPLETE && row.risk_domain == rt.risk_domain
        && row.strategy_tag == owner.as_str() && row.command_id == key
        && !rt.scoped_stops.unconfirmed.contains(&key)
        && target == super::capital::stop_target(rt, contract)
        && super::capital::repeated_stop(rt, row, command)
        // Several confirmed stops can name this installation before the
        // single economic end. The automatic command must still exist.
        && rt.scoped_stops.commands.values().any(|other| {
            let Some((other_target, digest)) = other.capital_stop else { return false };
            other_target == target && other.strategy_tag == owner.as_str()
                && other.risk_domain == rt.risk_domain && other.reason != "EXPLICIT_PAPER_PAUSE"
                && !rt.scoped_stops.unconfirmed.contains(&other.command_id)
                && c.capital().ended_contract(&digest).is_some_and(|(seq, ended)|
                    seq <= rt.journal.durable_prefix() && ended == contract)
                && super::capital::repeated_stop(rt, other, digest)
        })
}

fn policy<'a>(rt:&'a Runtime, owner:&StrategyId)->Option<&'a Json> {
    if let Some(c)=rt.core().capital().contract(owner) {
        return c.definition.get("manual_exit");
    }
    if !allows_exit(&rt.config) || binding(&rt.config).ok()?.0!=owner { return None; }
    rt.config.execution_risk.as_ref()?.get("manual_exit")
}

fn symbol<'a>(rt:&'a Runtime,owner:&StrategyId)->Result<&'a str> {
    match rt.core().capital().contract(owner) {
        Some(c)=>c.definition.str_field("instrument"),
        None=>Ok(&rt.config.instrument)
    }
}

pub(super) fn limits(v: &Json) -> Result<(i64, i64, i64)> {
    v.config_fields(
        "manual_exit",
        &[
            "max_attempts",
            "interval_ms",
            "timeout_ms",
            "cancel_opening",
            "handoff_protection",
        ],
    )?;
    v.config_bool("cancel_opening")?;
    v.config_bool("handoff_protection")?;
    let n = v.int_field("max_attempts")?;
    let gap = v.int_field("interval_ms")?;
    let ttl = v.int_field("timeout_ms")?;
    if !(1..=10000).contains(&n) || gap < 1 || gap > ttl || ttl > 86_400_000 {
        return Err(denied());
    }
    Ok((n, gap * 1_000_000, ttl * 1_000_000))
}

const ATTEMPTS: &str = "manual-exit-attempts";

fn check_budget(policy: &Json, start: i64, now: i64, last: i64, n: i64) -> Result<&'static str> {
    let (cap, gap, ttl) = limits(policy)?;
    Ok(if now < start || now < last {
        "CLOCK_UNCERTAIN"
    } else if now.saturating_sub(start) >= ttl {
        "TIMEOUT"
    } else if n >= cap {
        "ATTEMPT_LIMIT"
    } else if n > 0 && now.saturating_sub(last) < gap {
        "WAITING_INTERVAL"
    } else {
        "READY"
    })
}

fn progress(rt: &Runtime,owner:&StrategyId) -> Result<(&'static str, i64)> {
    let cfg = policy(rt,owner).ok_or_else(denied)?;
    let start = rt
        .core()
        .risk_record(&book_key(rt.core(),owner,SCOPE))
        .and_then(|r| r.get("value"))
        .ok_or_else(denied)?
        .int_field("started_ns")?;
    let receipt = rt.core().risk_record(&book_key(rt.core(),owner,ATTEMPTS)).and_then(|v| v.get("value"));
    let count = receipt
        .map(|r| r.int_field("count"))
        .transpose()?
        .unwrap_or(0);
    let last = receipt
        .map(|r| r.int_field("last_ns"))
        .transpose()?
        .unwrap_or(start);
    let now = rt.authority.utc_now_ns();

    let phase = if rt.stopped || rt.core().is_stopped() || rt.gateway.is_stopped() || rt.stopped_strategies.contains(owner) {
        "STOPPED"
    } else if pending_for(rt, owner)
        || !exit_requested(rt, owner)
        || !risk_dispatch::available(rt)
    {
        "WAITING_JOURNAL"
    } else if !cancel_gate(rt, owner) {
        "NO_AUTHORITY"
    } else if rt.protection.uncertain(rt) {
        "RECONCILING"
    } else if handoff(rt,owner) && rt.core().active_orders().any(|o| &o.strategy==owner && pinned(rt, o)) {
        "WAITING_PROTECTION_TERMINAL"
    } else if rt.core().active_orders().any(|order| &order.strategy == owner)
        || rt.core().pending_fill_count() > 0
        || rt.core().pending_installations() > 0
        || rt.core().has_unresolved_settlement()
    {
        "WAITING_ORDERS"
    } else if (rt.config.binance.is_some() || handoff(rt,owner)) && !rt.protection.restart_matched(rt) {
        "RECONCILING"
    } else {
        check_budget(cfg, start, now, last, count)?
    };
    Ok((phase, count))
}

#[cfg(test)]
#[test]
fn operator_wind_down_is_bounded_and_does_not_reset_on_restart() {
    let policy = Json::object()
        .set("max_attempts", Json::int(2))
        .set("interval_ms", Json::int(10))
        .set("timeout_ms", Json::int(100));
    let tick = |ms: i64, last: i64, n| {
        check_budget(&policy, 1, ms * 1_000_000 + 1, last * 1_000_000 + 1, n).unwrap()
    };
    assert_eq!(tick(0, 0, 0), "READY");
    assert_eq!(tick(9, 0, 1), "WAITING_INTERVAL");
    assert_eq!(tick(10, 0, 1), "READY");
    assert_eq!(tick(20, 10, 2), "ATTEMPT_LIMIT");
    assert_eq!(tick(100, 0, 0), "TIMEOUT");
    assert_eq!(tick(5, 10, 1), "CLOCK_UNCERTAIN");
    assert!(limits(&policy.clone().set("max_attempts", Json::int(0))).is_err());
    assert!(limits(&policy.set("interval_ms", Json::int(101))).is_err());
}

// The worker chooses the order under its grant. Verify the reduction before
// spending an attempt. Core independently reserves the quantity and checks risk.
pub(super) fn approved_exit(rt: &Runtime, p: &DecisionProposal) -> bool {
    exit_requested(rt, &p.strategy_instance) && exit_action(rt, p)
}

fn exit_action(rt: &Runtime, p: &DecisionProposal) -> bool {
    let [Action::PlaceNative {
        venue,
        instrument,
        product,
        side,
        qty,
        total_pusd,
        native_order,
        reduce_only,
        ..
    }] = p.actions.as_slice()
    else {
        return false;
    };
    if rt.config.product == Product::PredictionClaim {
        return *product == Product::PredictionClaim && *side == Side::Sell;
    }
    let core = rt.core();
    let descriptor = &core.config().descriptor;
    if *product != descriptor.product
        || venue != &descriptor.venue
        || symbol(rt,&p.strategy_instance)!=Ok(instrument.as_str())
        || total_pusd.is_some()
        || !qty.is_positive()
        || native_order.exchange_order_count() != 1
    {
        return false;
    }
    let amount = Cash::from(*qty);
    match product {
        Product::PredictionClaim => false,
        Product::Spot => {
            *side == Side::Sell
                && !reduce_only
                && core
                    .ledger()
                    .strategy(&p.strategy_instance)
                    .is_some_and(|book| core.instrument_base(instrument).is_some_and(|b|book.assets.balance(b).free >= amount))
        }
        Product::Perpetual => {
            *reduce_only
                && native_order.close_position != Some(true)
                && native_order.perp_position_side() == Ok(myrmeon_core::perp::PositionSide::Both)
                && core
                    .perp()
                    .position(&p.strategy_instance, instrument)
                    .is_some_and(|position| {
                        ((position.qty.is_positive() && *side == Side::Sell)
                            || (position.qty.is_negative() && *side == Side::Buy))
                            && position.qty.abs().is_ok_and(|held| held >= amount)
                    })
        }
    }
}

// Count attempts across restarts. Rejections spend an attempt conservatively.
// No normal order touches these records.
pub(super) fn attempt(
    rt: &mut Runtime,
    p: &DecisionProposal,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<bool> {
    let owner=&p.strategy_instance;
    let attempts=book_key(rt.core(),owner,ATTEMPTS);
    if !rt.protection.reducing(&p.strategy_instance)
        || !draining(rt,owner)
        || !p.actions.iter().any(Action::is_placement)
    {
        return Ok(true);
    }
    // record_rejection resolves known identities through Core's ordinary
    // duplicate/conflict handling before recording any new rejection.
    if rt.core().decision(&p.decision_key.as_string()).is_some()
        || rt
            .core()
            .decision_for_origin(&myrmeon_core::core::decision_origin_digest(p))
            .is_some()
    {
        return Ok(false);
    }
    if !exit_requested(rt, &p.strategy_instance) || !exit_action(rt, p) {
        return Ok(false);
    }
    let (phase, count) = progress(rt,owner)?;
    if phase != "READY" {
        return Ok(false);
    }
    let prev = rt
        .core()
        .risk_record(&attempts)
        .map(|r| r.uint_field("sequence"))
        .transpose()?
        .unwrap_or(0);
    let row = Json::object()
        .set("count", Json::int(count + 1))
        .set("last_ns", Json::int(rt.authority.utc_now_ns()))
        .set("decision", Json::str(p.decision_key.as_string()));
    exit_journal::write(rt, owner, |core| core.change_risk(
        &attempts,
        prev,
        "local-operator",
        "approved exit attempt",
        None,
        row,
        logical,
        mono,
    ))?;
    Ok(true)
}

pub(super) fn durable_reduction_only(rt: &Runtime, owner: &StrategyId) -> bool {
    rt.core().risk_record(&book_key(rt.core(), owner, SCOPE)).is_some_and(|row| {
        row.uint_field::<u64>("sequence").is_ok_and(|seq| seq > 0 && risk_dispatch::covers(rt, seq))
            && row.get("value").is_some_and(|v| v.str_field("state") == Ok("REDUCING"))
    })
}

fn draining(rt: &Runtime,owner:&StrategyId) -> bool {
    rt.core()
        .risk_record(&book_key(rt.core(),owner,SCOPE))
        .and_then(|row| row.get("value"))
        .is_some_and(|v| v.str_field("state") == Ok("DRAINING"))
}

pub(super) fn limit_deadline(
    rt: &Runtime,
    owner:&StrategyId,
    mono: &MonoTime,
    deadline: Option<i64>,
) -> Result<Option<i64>> {
    if !draining(rt,owner) {
        return Ok(deadline);
    }
    let cfg = policy(rt,owner).ok_or_else(denied)?;
    let start = rt
        .core()
        .risk_record(&book_key(rt.core(),owner,SCOPE))
        .and_then(|r| r.get("value"))
        .ok_or_else(denied)?
        .int_field("started_ns")?;
    let (_, _, ttl) = limits(cfg)?;
    let remaining = start
        .checked_add(ttl)
        .ok_or_else(denied)?
        .saturating_sub(rt.authority.utc_now_ns());
    let mut end = deadline
        .ok_or_else(denied)?
        .min(mono.ticks_ns.saturating_add(remaining));
    if rt.config.binance.is_some() || handoff(rt,owner) {
        // A later account refresh cannot extend the observation which admitted this order.
        let expiry = rt.protection.observation_expiry().ok_or_else(denied)?;
        end = end.min(expiry.saturating_sub(1));
    }
    Ok(Some(end))
}

// The strategy chooses its approved price, timing, quantity and order terms.
// Never emit an order here. Working orders retain their reservations.
pub(super) fn exit_requested(rt: &Runtime, owner: &StrategyId) -> bool {
    rt.protection.reducing(owner)
        && draining(rt,owner)
        && rt
            .core()
            .risk_record(&book_key(rt.core(),owner,SCOPE))
            .and_then(|r| r.uint_field::<u64>("sequence").ok())
            .is_some_and(|seq| risk_dispatch::covers(rt, seq))
}

fn stop(rt: &mut Runtime, id: &str, reason: &str) -> Result<Json> {
    let scope = rt.config.scope.clone();
    let cmd = ControlCommand::new(
        "private-operator",
        id,
        rt.config.mode,
        scope.clone(),
        0,
        None,
        ControlAction::Stop {
            scope: scope.clone(),
            reason: reason.into(),
        },
    )?;
    Ok(stop_sending(rt, &cmd, scope.as_str(), reason))
}

fn handoff(rt:&Runtime,owner:&StrategyId)->bool {
    policy(rt,owner).is_some_and(|p|p.bool_field("handoff_protection")==Ok(true))
}

// Pin only confirmed, still working exits at the operator's decision cut.
// A later local reduction must never be mistaken for a predecessor on restart.
fn prior_exit(rt: &Runtime, owner: &StrategyId, o: &OrderEntry) -> bool {
    use myrmeon_core::oms::OrderState;
    &o.strategy == owner
        && o.product == rt.config.product
        && symbol(rt,owner)==Ok(o.instrument.as_str())
        && matches!(o.state, OrderState::Acked | OrderState::PartiallyFilled)
        && o.cancel_attempt.is_none()
        && cancellable(o, rt.core().auth_generation())
        && o.native_order.as_ref().is_some_and(|n| match o.product {
            Product::Spot => {
                o.side == Side::Sell && (n.exchange_order_count() == 1 || n.order_type == "OCO")
            }
            Product::PredictionClaim => o.side == Side::Sell,
            Product::Perpetual => {
                o.reduce_only
                    && n.close_position != Some(true)
                    && n.perp_position_side() == Ok(myrmeon_core::perp::PositionSide::Both)
            }
        })
}

fn pinned(rt: &Runtime, o: &OrderEntry) -> bool {
    let owner=&o.strategy;
    let id = Json::str(o.id.hex());
    rt.core()
        .risk_record(&book_key(rt.core(),owner,SCOPE))
        .and_then(|r| r.get("value"))
        .and_then(|v| v.get("protection_orders"))
        .and_then(|v| v.as_array())
        .is_some_and(|ids| ids.contains(&id))
}

// Keep the original operator receipt, persistence and final dispatch gates.
fn retire_working(rt: &mut Runtime, owner: &StrategyId, contract: &str) -> Result<()> {
    let Some(policy) = policy(rt,owner) else {
        return Ok(());
    };
    let opening = policy.config_bool("cancel_opening")?.unwrap_or(false);
    let transfer = handoff(rt,owner) && !rt.protection.uncertain(rt);
    if !(opening || transfer) || !cancel_gate(rt, owner) {
        return Ok(());
    }
    let (_, _, ttl) = limits(policy)?;
    let start = rt
        .core()
        .risk_record(&book_key(rt.core(),owner,SCOPE))
        .and_then(|r| r.get("value"))
        .ok_or_else(denied)?
        .int_field("started_ns")?;
    let now = rt.authority.utc_now_ns();
    if now < start || now.saturating_sub(start) >= ttl {
        return Ok(());
    }
    let generation = rt.core().auth_generation();
    let Some(o) = rt.core().active_orders().find(|o| {
        if rt.core().cancel_tail_uncertain(&o.id)
            || order_isolation::retained(rt, o.client_order_id.as_str()) {
            return false;
        }
        let capital = rt.core().capital();
        if capital.contract(owner).is_some_and(|current| capital.order_owner(&o.id)
            .is_none_or(|bound| bound.contract_id != contract || bound.generation != current.generation))
        {
            return false;
        }
        if transfer && pinned(rt, o) && prior_exit(rt, owner, o) {
            return true;
        }
        opening
            && &o.strategy == owner
            && symbol(rt,owner)==Ok(o.instrument.as_str())
            && o.product == rt.config.product
            && o.cancel_attempt.is_none()
            && cancellable(o, generation)
            && o.native_order
                .as_ref()
                .is_some_and(|n| n.exchange_order_count() == 1 && n.close_position != Some(true))
            && match o.product {
                Product::Spot | Product::PredictionClaim => o.side == Side::Buy,
                Product::Perpetual => {
                    !o.reduce_only
                        && o.native_order
                            .as_ref()
                            .is_some_and(|n| n.order_type == "LIMIT")
                        && rt
                            .core()
                            .perp()
                            .position(owner, &o.instrument)
                            .is_some_and(|p| {
                                p.qty.is_zero()
                                    || (p.qty.is_positive() && o.side == Side::Buy)
                                    || (p.qty.is_negative() && o.side == Side::Sell)
                            })
                }
            }
    }) else {
        return Ok(());
    };
    let order = o.id;
    let revision = Digest::of_json(&o.to_state_json());
    let key = format!("drain-{}", order.hex());
    let digest = Digest::of_json(&Json::array(vec![
        Json::str(contract),
        Json::str(order.hex()),
        Json::str(revision.hex()),
    ]));
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let window = cancel_window(rt, owner, contract, &order)?
        .min(ttl - now.saturating_sub(start));
    let deadline = mono.ticks_ns.checked_add(window).ok_or_else(denied)?;
    let (seq, intent) = order_isolation::update_core(rt, |core| core.operator_cancel(
        owner, order, generation, revision, &key, digest, deadline, &logical, &mono,
    ))?;
    rt.operator_cancel = intent.map(|v| (seq, v, false));
    risk_dispatch::request(rt, seq);
    flush_core_events(rt);
    Ok(())
}

/// Read-only startup evidence. A file by itself can prevent sends, but
/// cannot prove that this contract's managed exit survived a restart.
pub(super) fn restored_exit_stop(
    config: &ServiceConfig,
    core: &EconomicCore,
    durable_prefix: u64,
) -> Option<bool> {
    let (owner, contract) = binding(config).ok()?;
    let sequence = core.stop_sequence()?;
    if !core.is_stopped()
        || core.stop_reason() != Some(EXIT_COMPLETE)
        || sequence == 0
        || sequence > durable_prefix
        || restore(config, core).ok()?.as_ref() != Some(owner)
        || core.risk_record(SCOPE)?.get("value")?.str_field("state").ok()? != "DRAINING"
    {
        return None;
    }
    let record = jsonutil::load(&config.stop_file).ok()?;
    let valid = record.str_field("schema") == Ok("myrmeon-stop-revoke/1")
        && record.str_field("type") == Ok("STOP")
        && record.str_field("scope") == Ok(config.scope.as_str())
        && record.str_field("risk_domain") == Ok(config.risk_domain.as_str())
        && record.str_field("mode") == Ok(config.mode.as_str())
        && record.str_field("writer_state") == Ok("LANE_GATE_CLOSED")
        && record.str_field("reason") == Ok(EXIT_COMPLETE)
        && record.str_field("command_id") == Ok(format!("flat-{contract}").as_str())
        && record.uint_field("auth_generation") == Ok(core.auth_generation())
        && record.uint_field("economic_stop_sequence") == Ok(sequence);
    valid.then_some(true)
}

pub(super) fn finish_if_clear(rt: &mut Runtime) {
    if rt.stopped
        || rt.core().is_stopped()
        || rt.gateway.is_stopped()
        || rt.operator_cancel.is_some()
    {
        return;
    }
    if let Ok((owner,id))=binding(&rt.config) {
        if allows_exit(&rt.config) { finish_book(rt,&owner.clone(),&id.to_owned()); }
    }
    if !rt.config.personal_books(){return;}
    let active:Vec<_>=rt.protection.reducing_books().filter_map(|owner|{
        // Historical drains keep their receipts, but an expired generation
        // must not create a new STOP when its final observation arrives.
        let c=rt.core().capital().confirmed_contract(owner)?;
        if super::capital::contract_now_ms(rt) >= c.expires_at_ms { return None; }
        if rt.stopped_strategies.contains(owner)||c.definition.get("manual_exit").is_none(){return None;}
        Some((owner.clone(),c.contract_id.clone()))
    }).collect();
    for (owner,id) in active {
        if rt.operator_cancel.is_some(){break;}
        finish_book(rt,&owner,&id);
    }
}

fn finish_book(rt:&mut Runtime,owner:&StrategyId,id:&str) {
    if pending_for(rt, owner) || !exit_requested(rt, owner)
        || rt.stopped_strategies.contains(owner)
        || rt.gateway.in_flight_count() != 0
        || rt.core().pending_fill_count() != 0
        || !risk_dispatch::available(rt)
    {
        return;
    }
    if rt.core().active_orders().any(|order| &order.strategy == owner) {
        // A plain resting buy is exposure-increasing by construction. USD-M
        // needs fresh signed inventory to distinguish opening from closing.
        if rt.config.product == Product::Perpetual && !rt.protection.restart_matched(rt) {
            return;
        }
        let (owner, id) = (owner.clone(), id.to_owned());
        if let Err(err) = retire_working(rt, &owner, &id) {
            eprintln!("wind-down cancellation blocked: {err:?}");
        }
        return;
    }
    if !rt.protection.restart_matched(rt) {
        return;
    }
    if journal_admission_blocked(rt) { return; }
    let status = responsibility::view(rt, Some(owner), None);
    if status.str_field("economic_state") == Ok("CLEAR")
        && status.str_field("orders_state") == Ok("CLEAR")
    {
        let key = completion_key(rt.core(), owner, id);
        if rt.config.personal_books() && rt.core().capital().contracts().next().is_some() {
            // Account-wide STOP is reserved for the explicit emergency command.
            let scope=rt.config.scope.clone();
            let tag=owner.as_str().to_owned();
            if let Ok(command)=ControlCommand::new("private-operator", &key, rt.config.mode,
                scope.clone(), 0, None, ControlAction::Stop {scope:scope.clone(), reason:EXIT_COMPLETE.into()}) {
                let reply=apply_strategy_stop(rt,&command,scope.as_str(),&tag,EXIT_COMPLETE);
                if reply.bool_field("durable_ack")!=Ok(true) {
                    eprintln!("Scoped wind-down not durably confirmed");
                }
            }
        } else {
            let _ = stop(rt, &key, EXIT_COMPLETE);
        }
    }
}

pub(super) fn cancellable(o: &OrderEntry, generation: u64) -> bool {
    let (Some(terms), Some(id)) = (&o.native_order, o.venue_order_id.as_deref()) else {
        return false;
    };
    if !o.is_open()
        || o.auth_generation != generation
        || id.is_empty()
        || !o.can_start_cancel_attempt()
    {
        return false;
    }
    // Match the durable identity used by the adapter. A conditional or list
    // cancellation targets its tracked parent, never a guessed child ID.
    let tif = terms.time_in_force.as_deref();
    let prefix = match (o.product, terms.order_type.as_str()) {
        (Product::PredictionClaim, "GTC" | "GTD") => return true,
        (Product::Spot, "OCO") => "oco:",
        (Product::Spot, "OTO") => "oto:",
        (Product::Spot, "OTOCO") => "otoco:",
        (Product::Spot, "LIMIT") if tif == Some("GTC") => "",
        (
            Product::Spot,
            "LIMIT_MAKER" | "STOP_LOSS" | "STOP_LOSS_LIMIT" | "TAKE_PROFIT" | "TAKE_PROFIT_LIMIT",
        ) => "",
        (Product::Perpetual, "LIMIT") if matches!(tif, Some("GTC" | "GTD" | "GTX" | "RPI")) => "",
        (
            Product::Perpetual,
            "STOP" | "STOP_MARKET" | "TAKE_PROFIT" | "TAKE_PROFIT_MARKET" | "TRAILING_STOP_MARKET",
        ) => "algo:",
        _ => return false,
    };
    id.strip_prefix(prefix).is_some_and(|digits| {
        digits
            .parse::<i64>()
            .is_ok_and(|n| n >= 0 && n.to_string() == digits)
    })
}

pub(super) fn order_view(core: &EconomicCore, o: &OrderEntry, can_cancel: bool) -> Json {
    let row = Json::object()
        .set("id", Json::str(o.id.hex()))
        .set(
            "revision",
            Json::str(Digest::of_json(&o.to_state_json()).hex()),
        )
        .set("instrument", Json::str(o.instrument.as_str()))
        .set("side", Json::str(o.side.as_str()))
        .set("reduce_only", Json::Bool(o.reduce_only))
        .set(
            "position_side",
            if o.product == Product::Perpetual {
                o.perp_position_side()
                    .map_or(Json::Null, |axis| Json::str(axis.as_str()))
            } else {
                Json::Null
            },
        )
        .set(
            "time_in_force",
            o.native_order
                .as_ref()
                .and_then(|n| n.time_in_force.as_deref())
                .map_or(Json::Null, Json::str),
        )
        .set(
            "order_type",
            o.native_order
                .as_ref()
                .map_or(Json::Null, |n| Json::str(&n.order_type)),
        )
        .set("state", Json::str(o.state.as_str()))
        .set("price", Json::str(o.price.to_canonical()))
        .set("reserved_cash", Json::str(o.reserved_cash.to_canonical()))
        .set("reserved_qty", Json::str(o.reserved_qty.to_canonical()))
        .set("reserved_fee", Json::str(o.reserved_fee.to_canonical()))
        .set("released", Json::str(o.released.to_canonical()))
        .set("fees", Json::str(o.fees.to_canonical()))
        .set("filled", Json::str(o.filled_qty.to_canonical()))
        .set(
            "quantity",
            if o.buy_budget.is_some() {
                Json::Null
            } else {
                Json::str(o.qty.to_canonical())
            },
        )
        .set(
            "cancelable",
            Json::Bool(can_cancel && !core.cancel_tail_uncertain(&o.id) && cancellable(o, core.auth_generation())),
        );
    crate::history::with_order_facts(row, core, o)
}

// Keep rendering (and cancellation checks) bounded. Totals cover the entire
// filtered iterator, including orders beyond the detail limit.
fn status_orders<'a>(
    core: &EconomicCore,
    ready: bool,
    orders: impl Iterator<Item = &'a OrderEntry>,
    mut render: impl FnMut(&OrderEntry) -> Json,
) -> (Json, Json, bool) {
    if !ready {
        return (Json::Null, Json::Null, false);
    }
    let mut rows = Vec::new();
    let mut truncated = false;
    let totals = crate::history::execution_metrics(core, orders.inspect(|order| {
        if rows.len() < 64 {
            rows.push(render(order));
        } else {
            truncated = true;
        }
    }));
    (Json::array(rows), totals, truncated)
}

#[test]
fn order_view_preserves_original_budget_after_fills_and_release() {
    use crate::history::order_metrics_tests::{fixture_core, fixture_order};
    use myrmeon_core::{event::BuyBudget, fixed::Cash, oms::OrderState};

    let core = fixture_core();
    let mut order = fixture_order(67, OrderState::PartiallyFilled);
    let quantity = order_view(&core, &order, false);
    assert_eq!(quantity.str_field("quantity"), Ok("2"));
    assert!(quantity.get("budget_asset").is_none());

    order.qty = Cash::ZERO;
    order.buy_budget = Some(BuyBudget {
        total: Cash::parse("10.123456").unwrap(),
        max_principal: Cash::parse("10").unwrap(),
    });
    order.filled_qty = Cash::parse("3").unwrap();
    order.reserved_cash = Cash::parse("8").unwrap();
    let spot = order_view(&core, &order, false);
    assert_eq!(spot.str_field("budget_asset"), Ok("USDT"));
    assert_eq!(spot.get("quote_budget").unwrap().str_field("total"), Ok("10.123456"));
    assert!(spot.get("buy_budget").is_none());

    order.product = Product::PredictionClaim;
    for state in [OrderState::PartiallyFilled, OrderState::ProvenNotSent] {
        order.state = state;
        if state == OrderState::ProvenNotSent {
            order.filled_qty = Cash::ZERO;
            order.reserved_cash = Cash::ZERO;
        }
        let row = order_view(&core, &order, false);
        assert_eq!(row.get("quantity"), Some(&Json::Null));
        assert_eq!(row.str_field("filled"), Ok(if state == OrderState::ProvenNotSent { "0" } else { "3" }));
        assert_eq!(row.str_field("budget_asset"), Ok("pUSD"));
        assert_eq!(row.get("buy_budget").unwrap().str_field("total_pusd"), Ok("10.123456"));
        assert!(row.get("quote_budget").is_none());
        let history = crate::history::with_order_facts(order.to_state_json(), &core, &order);
        assert_eq!(history.get("buy_budget"), row.get("buy_budget"));
        assert_eq!(history.get("budget_asset"), row.get("budget_asset"));
    }
}

#[test]
fn e3_status_counts_hidden_unknown_and_distinguishes_missing_from_empty() {
    use crate::history::order_metrics_tests::{fixture_core, fixture_order};
    use myrmeon_core::oms::OrderState;

    let core = fixture_core();
    let orders = (1..=64).map(|i| fixture_order(i, OrderState::Acked))
        .chain(std::iter::once(fixture_order(65, OrderState::Unknown)))
        .collect::<Vec<_>>();
    let (rows, totals, truncated) = status_orders(&core, true, orders.iter(), |order| {
        assert_eq!(order.state, OrderState::Acked, "rendered beyond detail limit");
        Json::str(order.id.hex())
    });
    assert!(truncated);
    assert_eq!(rows.as_array().unwrap().len(), 64);
    assert_eq!(totals.int_field("orders"), Ok(65));
    assert_eq!(totals.int_field("unknown_orders"), Ok(1));
    let mut selected = fixture_order(66, OrderState::Canceled);
    selected.reserved_fee = myrmeon_core::fixed::Cash::from_raw(1);
    let (rows, totals, _) = status_orders(&core, true, std::iter::once(&selected), |order| {
        order_view(&core, order, false)
    });
    let row = &rows.as_array().unwrap()[0];
    assert_eq!(row.str_field("state"), Ok("CANCELED"));
    assert_eq!(row.str_field("liability"), Ok("SETTLEMENT_PENDING"));
    assert_eq!(row.get("cancelable"), Some(&Json::Bool(false)));
    assert_eq!(totals.int_field("unresolved_orders"), Ok(1));

    let missing = status_orders(&core, false, orders.iter(), |_| unreachable!());
    assert_eq!(missing, (Json::Null, Json::Null, false));
    let (rows, totals, truncated) =
        status_orders(&core, true, std::iter::empty(), |_| unreachable!());
    assert_eq!(rows, Json::array(vec![]));
    assert_eq!(totals.int_field("orders"), Ok(0));
    assert_eq!(totals.int_field("unknown_orders"), Ok(0));
    assert!(!truncated);
}

fn view(
    rt: &Runtime,
    owner: &StrategyId,
    id: &str,
    selected: Option<LogicalOrderId>,
) -> Result<Json> {
    let c = rt.core();
    let contract = c.capital().contract(owner);
    let historical = contract.is_some_and(|current| current.contract_id != id);
    let scoped = !historical && super::capital::restart::allowed(rt, owner);
    let ready = rt.economic_restore_complete || scoped || reviewed_book(rt, owner);
    let stopped = rt.stopped && !scoped
        || c.is_stopped()
        || !scoped && rt.gateway.is_strategy_stopped(owner)
        || rt.stopped_strategies.contains(owner);
    let can_cancel =
        cancellation_allowed(rt, owner, true) && rt.operator_cancel.is_none() && risk_dispatch::available(rt);
    let seq: u64 = if historical { 0 } else {
        c.risk_record(&book_key(c,owner,SCOPE))
            .map(|v| v.uint_field("sequence")).transpose()?.unwrap_or(0)
    };
    let generation = c.auth_generation();
    let mut revision_fields = vec![
        Json::str(id),
        Json::str(owner.as_str()),
        Json::str(generation.to_string()),
        Json::str(rt.restore.epoch.to_string()),
        Json::str(seq.to_string()),
    ];
    if let Some(current) = contract {
        let grant = c.capital().grant().ok_or_else(denied)?;
        revision_fields.extend([
            Json::str(&current.contract_id), Json::str(current.generation.to_string()),
            Json::str(&grant.grant_id), Json::str(grant.generation.to_string()),
        ]);
        if historical {
            let key = selected.ok_or_else(denied)?;
            let bound = c.capital().order_owner(&key).ok_or_else(denied)?;
            revision_fields.extend([Json::str(key.hex()), bound.to_json()]);
        }
    }
    let revision = Digest::of_json(&Json::array(revision_fields));
    let single = rt
        .single_execution
        .as_ref()
        .filter(|_| rt.config.single_contract.as_ref().is_some_and(|s| &s.strategy == owner))
        .and_then(|s| s.receipt.as_ref())
        .or_else(|| c.capital().contract(owner)
            .filter(|contract| contract.contract_id == id)
            .and_then(|contract| contract.execution_id.as_deref())
            .and_then(|execution| c.capital().execution_consumed_by(execution))
            .and_then(|key| c.decision(key)).map(|record| &record.receipt))
        .and_then(|r| r.order_refs.first())
        .map(|o| o.logical_order_id)
        .filter(|key| c.order(key).is_some_and(|o| &o.strategy == owner));
    let belongs = |key: &LogicalOrderId| {
        contract.is_none_or(|current| c.capital().order_owner(key).is_some_and(|bound| {
            bound.contract_id == id && &bound.strategy == owner
                && (historical || bound.generation == current.generation && bound.execution_id == current.execution_id)
        }))
    };
    if contract.is_some() && selected.is_some_and(|key| !belongs(&key)) {
        return Err(denied());
    }
    let first = selected.or(single);
    let pinned = first.iter().filter(|key| belongs(key))
        .filter_map(|key| c.order(key)).filter(|o| &o.strategy == owner);
    let active = c.active_orders().take_while(|_| !historical)
        .filter(|o| &o.strategy == owner && Some(o.id) != first && belongs(&o.id));
    let (rows, totals, truncated) = status_orders(c, ready, pinned.chain(active), |o| {
        let row = order_view(c, o, can_cancel && cancel_window(rt, owner, id, &o.id).is_ok());
        if o.is_open() && order_isolation::retained(rt, o.client_order_id.as_str()) {
            row.set("state", Json::str("UNKNOWN"))
        } else { row }
    });
    let reducing = !historical && rt.protection.reducing(owner);
    let completed = !historical && durable_completion(rt, owner, id);
    let responsibility = responsibility::view(rt, Some(owner),
        if completed { Some(true) } else { rt.stop_durability });
    let supported = !historical && policy(rt,owner).is_some();
    let is_draining = supported && draining(rt,owner);
    let controls = !historical && !stopped && ready && control_ready(rt, owner, id);
    let can_exit = controls && supported && !is_draining && cancel_gate(rt, owner);
    let reduction_durable = reducing && seq > 0 && seq <= rt.journal.durable_prefix();
    let matched = rt.protection.restart_matched(rt);
    // A stop-file receipt alone proves neither flat inventory nor a durable
    // economic STOP. Publish only the evidence at this cut, never a sticky flag.
    let retirement_verified = is_draining
        && reduction_durable
        && ((contract.is_none() && rt.stopped && c.is_stopped() && c.stop_reason() == Some(EXIT_COMPLETE)
                && c.active_stop_command_id() == Some(completion_key(c, owner, id).as_str())
                && rt.gateway.is_stopped() && rt.stop_durability == Some(true))
            || completed)
        && matched
        && !journal_admission_blocked(rt)
        && c.seq() <= rt.journal.durable_prefix()
        && rt.operator_cancel.is_none()
        && !pending_for(rt, owner)
        && rt.gateway.in_flight_count() == 0
        && c.pending_fill_count() == 0
        && responsibility.str_field("orders_state") == Ok("CLEAR")
        && responsibility.str_field("economic_state") == Ok("CLEAR");
    let (phase, count) = if is_draining {
        progress(rt,owner)?
    } else {
        ("IDLE", 0)
    };
    Ok(Json::object()
        .set("status", Json::str("OK"))
        .set("contract", Json::str(id))
        .set("strategy", Json::str(owner.as_str()))
        .set("venue", Json::str(&rt.config.venue_name))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("instrument", Json::str(match c.capital().contract(owner) {
            Some(contract) if contract.contract_id == id => contract.definition.str_field("instrument")?,
            Some(_) => selected.filter(belongs).and_then(|key| c.order(&key))
                .filter(|order| &order.strategy == owner)
                .map(|order| order.instrument.as_str()).ok_or_else(denied)?,
            None => &rt.config.instrument,
        }))
        .set("revision", Json::str(revision.hex()))
        .set("capital_stop_generation", contract.filter(|_| !historical)
            .map_or(Json::Null, |current| Json::int(current.generation as i64)))
        .set("capital_stop_target", if historical {
            Json::Null
        } else {
            super::capital_stop_target(rt, owner).map_or(Json::Null, |target| Json::str(target.hex()))
        })
        .set(
            "observed_at_ns",
            Json::str(rt.authority.utc_now_ns().to_string()),
        )
        .set("ticket_wait", super::capital::ticket_wait(rt,owner,id).map_or(Json::Null, Json::str))
        .set("restored", Json::Bool(ready))
        .set("scoped_worker_ready", Json::Bool(scoped))
        .set("stopped", Json::Bool(stopped))
        .set("send_control", Json::str(rt.send_control))
        .set(
            "lease_active",
            Json::Bool(!historical && operator_lease(rt, owner)),
        )
        .set("reducing", Json::Bool(reducing))
        .set("draining", Json::Bool(is_draining))
        .set("account_matched", Json::Bool(matched))
        .set("retirement_verified", Json::Bool(retirement_verified))
        .set("economic_sequence", Json::str(c.seq().to_string()))
        .set("exit_phase", Json::str(phase))
        .set("attempts", Json::int(count))
        .set("exit_supported", Json::Bool(supported))
        .set("reduce_only_ready", Json::Bool(controls && !reducing))
        .set("close_and_stop_ready", Json::Bool(can_exit))
        // An observation for the private workbench. Recompute at dispatch,
        // including after an operator has inspected a different service.
        .set(
            "group_exit_ready",
            Json::Bool(
                can_exit
                    && can_cancel
                    && matched
                    && c.pending_fill_count() == 0
                    && !c.has_unresolved_settlement()
                    && !c.settlement_blocked(owner)
                    && responsibility.int_field("unknown_count") == Ok(0),
            ),
        )
        .set("handoff_protection", Json::Bool(!historical && handoff(rt,owner)))
        .set(
            "orders_state",
            responsibility
                .get("orders_state")
                .cloned()
                .unwrap_or(Json::Null),
        )
        .set(
            "economic_state",
            responsibility
                .get("economic_state")
                .cloned()
                .unwrap_or(Json::Null),
        )
        .set(
            "unknown_count",
            responsibility
                .get("unknown_count")
                .cloned()
                .unwrap_or(Json::Null),
        )
        .set(
            "stop_durable",
            responsibility
                .get("stop_durable")
                .cloned()
                .unwrap_or(Json::Null),
        )
        .set("reduction_durable", Json::Bool(reduction_durable))
        .set("orders", rows)
        .set("order_scope", Json::str(if historical { "SELECTED_ORDER" } else { "ACTIVE_AND_SELECTED" }))
        .set("execution_metrics", totals)
        .set(
            "positions",
            if ready && !historical {
                responsibility
                    .get("positions")
                    .cloned()
                    .unwrap_or(Json::Null)
            } else {
                Json::Null
            },
        )
        .set(
            "position_count",
            if ready && !historical {
                responsibility
                    .get("position_count")
                    .cloned()
                    .unwrap_or(Json::Null)
            } else {
                Json::Null
            },
        )
        .set("truncated", Json::Bool(truncated))
        .set(
            "balances",
            if ready && !historical {
                c.ledger()
                    .strategy(owner)
                    .and_then(|b| b.assets.to_state_json().get("balances").cloned())
                    .unwrap_or(Json::Null)
            } else {
                Json::Null
            },
        )
        .set(
            "unsettled",
            if ready {
                Json::Bool(c.settlement_blocked(owner) || c.has_unresolved_settlement())
            } else {
                Json::Null
            },
        )
        .set("journal_blocked", Json::Bool(journal_admission_blocked(rt)))
        .set(
            "durable_prefix",
            Json::str(rt.journal.durable_prefix().to_string()),
        ))
}

pub(super) fn dispatch(rt: &mut Runtime, msg: &Json) -> Result<Json> {
    let req = msg.get("request").ok_or_else(denied)?;
    let requested = req.str_field("contract")?;
    let original = if rt.config.has_manual_book() {
        let grant = rt.core().capital().grant().ok_or_else(denied)?;
        if !rt.config.accepts_principal_grant(grant) {
            return Err(denied());
        }
        None
    } else { Some(binding(&rt.config)?) };
    let (owner, id) = if let Some((owner, id)) = original.filter(|(_, id)| *id == requested) {
        (owner.clone(), id.to_owned())
    } else {
        if !rt.config.personal_books() || !matches!(req.str_field("operation")?, "STATUS" | "CANCEL" | "EMERGENCY_STOP" | "CLOSE_AND_STOP" | "REDUCE_ONLY") {
            return Err(denied());
        }
        let capital = rt.core().capital();
        let owner = if let Some(current) = capital.contracts().find(|c| c.contract_id == requested) {
            current.strategy.clone()
        } else {
            // A superseded contract has no unscoped management endpoint.
            if !matches!(req.str_field("operation")?, "STATUS" | "CANCEL") {
                return Err(denied());
            }
            let key = LogicalOrderId(Digest::parse_hex(req.str_field("order")?)?);
            let bound = capital.order_owner(&key).ok_or_else(denied)?;
            checked_order_window(rt, &bound.strategy, requested, &key, req.str_field("operation")? == "STATUS")?;
            bound.strategy.clone()
        };
        (owner, requested.to_owned())
    };
    if msg.str_field("principal")? != "private-operator" || req.str_field("contract")? != id {
        return Err(denied());
    }
    let op = req.str_field("operation")?;
    let selected = req
        .config_str("order")?
        .map(Digest::parse_hex)
        .transpose()?
        .map(LogicalOrderId);
    if op == "STATUS" {
        req.config_fields("operator", &["contract", "operation", "order"])?;
        return view(rt, &owner, &id, selected);
    }
    let cmd = msg.str_field("command_id")?;
    if cmd.len() != 32 || !cmd.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(denied());
    }
    let key = format!("operator-{cmd}");
    if op == "EMERGENCY_STOP" {
        req.config_fields("operator", &["contract", "operation", "revision"])?;
        // Reviewed proposals are conditional. A direct personal emergency
        // stop still works without a snapshot, including during recovery.
        if req.get("revision").is_some()
            && req.str_field("revision")? != view(rt, &owner, &id, None)?.str_field("revision")?
        {
            return Err(EconError::Unsupported("STALE_CONTRACT_REFRESH_REQUIRED"));
        }
        let ack = stop(rt, &format!("halt-{cmd}"), "manual emergency stop")?;
        return Ok(view(rt, &owner, &id, None)?.set(
            "stop_durable",
            Json::Bool(ack.bool_field("durable_ack") == Ok(true)),
        ));
    }
    let digest = Digest::of_json(req);
    if let Some(prior) = rt.core().risk_receipt(&key) {
        if prior.str_field("request")? != digest.hex() {
            return Err(EconError::Unsupported("OPERATOR_COMMAND_CONFLICT"));
        }
        return Ok(view(rt, &owner, &id, selected)?.set("replayed", Json::Bool(true)));
    }
    let current = view(rt, &owner, &id, selected)?;
    if !rt.economic_restore_complete && !reviewed_operator(rt, &owner)
        || req.str_field("revision")? != current.str_field("revision")?
    {
        return Err(EconError::Unsupported("STALE_CONTRACT_REFRESH_REQUIRED"));
    }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let seq = match op {
        "REDUCE_ONLY" | "CLOSE_AND_STOP" => {
            req.config_fields("operator", &["contract", "operation", "revision", "group_guard"])?;
            let exit = op == "CLOSE_AND_STOP";
            if req.get("group_guard").is_some()
                && (!exit
                    || req.str_field("group_guard")? != "durable_reduction"
                    || !current.bool_field("group_exit_ready")?
                    || !current.bool_field("reduction_durable")?)
            {
                return Err(EconError::Unsupported("GROUP_EXIT_REFRESH_REQUIRED"));
            }
            if !control_ready(rt, &owner, &id) {
                return Err(denied());
            }
            let record_key=book_key(rt.core(),&owner,SCOPE);
            if exit && (policy(rt,&owner).is_none() || !cancel_gate(rt, &owner)) {
                return Err(EconError::Unsupported(
                    "APPROVED_EXIT_RULE_AND_AUTHORITY_REQUIRED",
                ));
            }
            let prior = rt
                .core()
                .risk_record(&record_key)
                .map(|r| r.uint_field::<u64>("sequence"))
                .transpose()?
                .unwrap_or(0);
            if prior > 0 && (!exit || draining(rt,&owner)) {
                return Ok(current);
            }
            let mut after = Json::object()
                .set("contract", Json::str(&id))
                .set("strategy", Json::str(owner.as_str()))
                .set("venue", Json::str(&rt.config.venue_name))
                .set("product", Json::str(rt.config.product.as_str()))
                .set("instrument", Json::str(symbol(rt,&owner)?))
                .set("started_ns", Json::int(rt.authority.utc_now_ns()))
                .set(
                    "state",
                    Json::str(if exit { "DRAINING" } else { "REDUCING" }),
                );
            if let Some(contract) = rt.core().capital().contract(&owner) {
                // A pending activation cannot own a reduction. A legacy
                // REDUCING -> DRAINING transition retains its original key.
                if rt.core().capital().pending_receipt().is_some_and(|receipt|
                    receipt.effect.str_field("contract_id") == Ok(contract.contract_id.as_str()))
                {
                    return Err(EconError::Unsupported("CAPITAL_JOURNAL_REQUIRED"));
                }
                if prior == 0 || rt.core().risk_record(&record_key)
                    .and_then(|row| row.get("value")?.get("generation")).is_some()
                {
                    after = after.set("generation", Json::int(contract.generation as i64));
                }
            }
            if exit && handoff(rt,&owner) {
                let ids = rt
                    .core()
                    .active_orders()
                    .filter(|o| prior_exit(rt, &owner, o))
                    .map(|o| Json::str(o.id.hex()))
                    .collect();
                after = after.set("protection_orders", Json::array(ids));
            }
            // Keep the in-memory restriction even when persistent storage fails.
            rt.protection
                .restrict_to_reductions(&rt.gateway, owner.clone());
            exit_journal::write(rt, &owner, |core| core.change_risk(
                &record_key,
                prior,
                "local-operator",
                op,
                Some((&key, digest)),
                after,
                &logical,
                &mono,
            ))?
        }
        "CANCEL" => {
            req.config_fields(
                "operator",
                &[
                    "contract",
                    "operation",
                    "revision",
                    "order",
                    "order_revision",
                ],
            )?;
            let target = selected.ok_or_else(denied)?;
            let generation = rt.core().auth_generation();
            if rt.core().cancel_tail_uncertain(&target) {
                return Err(EconError::Unsupported("CANCEL_HISTORY_UNVERIFIED"));
            }
            if !cancellation_allowed(rt, &owner, true)
                || !risk_dispatch::available(rt)
                || rt.operator_cancel.is_some()
                || !rt
                    .core()
                    .order(&target)
                    .is_some_and(|o| &o.strategy == &owner && cancellable(o, generation))
            {
                return Err(EconError::Unsupported("CANCEL_GATE_OR_ORDER_UNAVAILABLE"));
            }
            let fingerprint = Digest::parse_hex(req.str_field("order_revision")?)?;
            let window = cancel_window(rt, &owner, &id, &target)
                .map_err(|_| EconError::Unsupported("CANCEL_GATE_OR_ORDER_UNAVAILABLE"))?;
            let deadline = mono.ticks_ns.checked_add(window).ok_or_else(denied)?;
            let (seq, intent) = order_isolation::update_core(rt, |core| core.operator_cancel(
                &owner, target, generation, fingerprint, &key, digest, deadline, &logical, &mono,
            ))?;
            rt.operator_cancel = intent.map(|v| (seq, v, true));
            seq
        }
        _ => return Err(denied()),
    };
    risk_dispatch::request(rt, seq);
    flush_core_events(rt);
    Ok(view(rt, &owner, &id, selected)?.set("submitted_sequence", Json::str(seq.to_string())))
}

pub(super) struct PendingExit {
    through: u64,
    order: ApprovedOrderRef,
    ticket: Option<MarketTicket>,
    lease: Option<(u64, Digest)>,
    fence: gateway::PersonalFence,
}

// The drain, attempt and group are immutable for this child. A later
// unrelated delivery can advance the account cursor without changing them.
// The queue and the writer share the same review until the first byte.
pub(super) fn exit_current(rt: &Runtime, order: &ApprovedOrderRef, through: u64,
    lease: Option<(u64, Digest)>) -> bool {
    let owner = &order.strategy_instance;
    let core = rt.core();
    let now = rt.authority.now().ticks_ns;
    let record = |name| core.risk_record(&book_key(core, owner, name))
        .filter(|row| row.uint_field::<u64>("sequence").is_ok_and(|seq| seq > 0 && seq <= through))
        .and_then(|row| row.get("value"));
    cancel_gate(rt, owner)
        && match lease {
            Some((sid, hash)) => capital::exit_lease_current(rt, order, sid, hash),
            None => core.capital().contract(owner).is_none(),
        }
        && exit_requested(rt, owner)
        && record(SCOPE).is_some() && record(ATTEMPTS).is_some()
        && record(exit_journal::KEY).is_some_and(|row|
            row.str_field("order").is_ok_and(|id| id == order.logical_order_id.hex())
                && row.get("snapshot").and_then(|s| s.get("pending"))
                    .is_some_and(|pending| pending.str_field("sent").ok()
                        .and_then(|qty| Qty::parse(qty).ok()) == Some(order.qty)))
        && order.auth_generation == core.auth_generation()
        && now < order.deadline_mono_ns
        && order_isolation::current(rt)
        && order_isolation::installed(rt, order)
        && order_isolation::installed_dependency(rt, order).is_none()
        && core.strategy_position(owner, &order.instrument).is_some_and(|(held, _)|
            held.is_positive() == (order.side == Side::Sell)
                && held.abs().is_ok_and(|qty| qty >= Cash::from(order.qty)))
        && !rt.protection.uncertain(rt)
        && protection::final_write_ready(rt, order, now)
}

#[cfg(test)]
pub(super) fn defer_exit(rt:&mut Runtime, order:&myrmeon_core::event::ApprovedOrderRef,
    ticket:&Option<MarketTicket>, cursor:u64)->bool {
    defer_authorized_exit(rt,order,ticket,cursor,None)
}

fn pending_for(rt: &Runtime, owner: &StrategyId) -> bool {
    rt.protection.pending_exits.iter().any(|p| &p.order.strategy_instance == owner)
}

#[cfg(test)]
pub(super) fn defer_authorized_exit(
    rt: &mut Runtime,
    order: &myrmeon_core::event::ApprovedOrderRef,
    ticket: &Option<MarketTicket>,
    cursor: u64,
    lease: Option<(u64,Digest)>,
) -> bool {
    defer_worker_exit(rt, order, ticket, cursor, &WorkerPlacement { lease, input: None })
}

pub(super) fn defer_worker_exit(
    rt: &mut Runtime,
    order: &ApprovedOrderRef,
    ticket: &Option<MarketTicket>,
    cursor: u64,
    worker: &WorkerPlacement,
) -> bool {
    let lease = worker.lease;
    if !exit_requested(rt, &order.strategy_instance) {
        return false;
    }
    // Admission checks progress for this owner before consuming an attempt.
    // Repeating the same handoff cannot replace its original proof or deadline.
    if rt.protection.pending_exits.iter().any(|p| p.order.logical_order_id == order.logical_order_id) {
        return true;
    }
    let through = rt.core().seq().max(cursor);
    let fence = rt.gateway.review_fence(order, gateway::PlacementSource::Exit { through, worker: lease })
        .with_worker_input(worker.input.clone());
    rt.protection.pending_exits.push(PendingExit {
        through, order: order.clone(), ticket: ticket.clone(), lease, fence,
    });
    risk_dispatch::request(rt, through);
    true
}

// The ordinary maintenance tick can retire an expired unhanded order
// even while Journal progress is stalled. It cannot dispatch a ready one.
pub(super) fn expire_exits(rt: &mut Runtime) {
    release_exits(rt, false);
}

fn release_exits(rt: &mut Runtime, allow_dispatch: bool) {
    // Preserve admission order among ready exits. A later deadline may expire
    // before the first owner's journal prefix arrives. Remove only the selected
    // item before flushing so that reentrant progress sees all the other holds.
    while let Some(index) = rt.protection.pending_exits.iter().position(|p|
        (allow_dispatch && risk_dispatch::covers(rt, p.through))
            || rt.authority.now().ticks_ns >= p.order.deadline_mono_ns)
    {
        let PendingExit { through, order, ticket, lease, fence } = rt.protection.pending_exits.remove(index);
        let mono = rt.authority.now();
        let permit = (allow_dispatch && risk_dispatch::covers(rt, through) && risk_dispatch::available(rt)
            && exit_current(rt, &order, through, lease))
            .then(|| personal_gateway::Permit::strategy(rt, &order, fence.clone(), lease.map(|(_, hash)| hash)))
            .flatten();
        if let Some(permit) = permit {
            let outcome = rt.gateway.submit_reviewed_placement(permit, ticket, mono.ticks_ns);
            record_placement_handoff(rt, &order, mono.ticks_ns, outcome);
        } else {
            if allow_dispatch && super::defer_selected(rt, &order) {
                rt.protection.pending_exits.insert(index, PendingExit { through, order, ticket, lease, fence });
                return;
            }
            let id = order.logical_order_id;
            let logical = rt.visible_time(&mono, None);
            let evidence = Json::object()
                .set("reason", Json::str("EXIT_INVALIDATED_BEFORE_DISPATCH"))
                .set("order", Json::str(id.hex()));
            // This transient slot is the sole handoff owner. Never release
            // reservations if Core cannot establish that nothing was sent.
            match order_isolation::update_core(rt, |core| core.install_local_not_sent(
                &id, myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff,
                &evidence, &logical, &mono,
            )) {
                Ok(_) => {
                    rt.gateway.seal_order(id);
                    rt.observe_scoped_responsibility(id);
                }
                Err(err) => rt.diagnostics.append(
                    rt.config.status_file.with_extension("install-errors.log"),
                    &protocol::error_message("EXIT_QUEUE", &err.to_string()),
                ),
            }
        }
        flush_core_events(rt);
    }
}

pub(super) fn release_ready_exits(rt: &mut Runtime) {
    release_exits(rt, true);
}

pub(super) fn release_confirmed(rt: &mut Runtime) {
    if !super::defer_placements(rt) { release_ready_exits(rt); }
    if !rt
        .operator_cancel
        .as_ref()
        .is_some_and(|(seq, intent, _)| risk_dispatch::covers(rt, *seq)
            || rt.authority.now().ticks_ns >= intent.target().deadline_mono_ns)
    {
        return;
    }
    let (_, intent, personal) = rt.operator_cancel.take().unwrap();
    let target = intent.target();
    let now = rt.authority.now().ticks_ns;
    let send = cancellation_allowed(rt, &target.strategy_instance, personal)
        && now < target.deadline_mono_ns
        && rt.core().order(&target.logical_order_id).is_some_and(|o| {
            let capital = rt.core().capital();
            let authority = match capital.order_owner(&o.id) {
                Some(bound) => (personal || capital.contract(&o.strategy).is_some_and(|current|
                    current.contract_id == bound.contract_id && current.generation == bound.generation))
                    && cancel_window(rt, &o.strategy, &bound.contract_id, &o.id).is_ok(),
                None => capital.allocation_for_strategy(&o.strategy).is_none(),
            };
            authority && o.is_open()
                && !super::order_isolation::retained(rt, o.client_order_id.as_str())
                && (!pinned(rt, o)
                    || (handoff(rt,&o.strategy)
                        && !rt.protection.uncertain(rt)
                        && matches!(
                            o.state,
                            myrmeon_core::oms::OrderState::Acked
                                | myrmeon_core::oms::OrderState::PartiallyFilled
                        )))
                && o.cancel_attempt == Some(intent.attempt())
                && o.cancel_transport.is_none()
                && o.venue_order_id.as_deref() == intent.native_order_id()
                && o.auth_generation == rt.core().auth_generation()
        });
    queue_bound_cancel(rt, &intent, now, send, personal);
    flush_core_events(rt);
}

pub(super) fn queue_cancel(rt: &mut Runtime, intent: &CancelIntent, now: i64, send: bool) {
    queue_bound_cancel(rt, intent, now, send, false);
}

fn queue_bound_cancel(rt: &mut Runtime, intent: &CancelIntent, now: i64, send: bool, personal: bool) {
    let reason = if send && !rt.core().cancel_tail_uncertain(&intent.target().logical_order_id) {
        let outcome = if personal { rt.gateway.submit_personal_cancel(intent.clone(), now) }
            else { rt.gateway.submit_cancel(intent.clone(), now) };
        if matches!(outcome, gateway::SubmitAttemptOutcome::PendingHandoff) {
            return;
        }
        outcome.as_str()
    } else {
        "CANCEL_INVALIDATED_BEFORE_DISPATCH"
    };
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let fact = TransportFact {
        writer_id: format!("cancel-queue-{}", intent.attempt().hex()),
        writer_sequence: 1,
        attempt_id: intent.attempt(),
        logical_order_id: intent.target().logical_order_id,
        kind: TransportKind::CancelProvenNotSent,
        wire_digest: Digest::of(reason.as_bytes()),
        clock: mono.clone(),
        causal_ref: None,
    };
    if let Err(err) = order_isolation::update_core(rt, |core| core.install_transport_fact(&fact, &logical, &mono)) {
        rt.diagnostics.append(
            rt.config.status_file.with_extension("install-errors.log"),
            &protocol::error_message("CANCEL_QUEUE", &err.to_string()),
        );
    }
}
