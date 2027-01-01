//! Bounded, read-only view. No venue access and no status is a recovery credential.
use super::*;
use myrmeon_core::oms::OrderState;
const LIMIT: usize = 32;
fn money(x: Cash) -> Json {
    Json::str(x.to_canonical())
}
pub(super) fn view(rt: &Runtime, owner: Option<&StrategyId>, stop: Option<bool>) -> Json {
    view_with(rt, owner, stop, &rt.protection)
}
pub(super) fn view_with(
    rt: &Runtime,
    owner: Option<&StrategyId>,
    stop: Option<bool>,
    protection: &protection::Protection,
) -> Json {
    let now = rt.authority.utc_now_ns();
    let core = rt.core();
    let durable = rt.journal.durable_prefix();
    let closed =
        rt.gateway.is_stopped() || owner.is_some_and(|s| rt.gateway.is_strategy_stopped(s));
    let mut rows = vec![];
    let (mut count, mut unknown, mut missing) = (0, 0, 0);
    for o in core
        .active_orders()
        .filter(|o| owner.is_none_or(|s| s == &o.strategy))
    {
        count += 1;
        let held = o.is_open() && order_isolation::retained(rt, o.client_order_id.as_str());
        if o.state == OrderState::Unknown || held {
            unknown += 1
        }
        if o.state.is_terminal() && !o.terminal_fills_complete() {
            missing += 1
        }
        if rows.len() < LIMIT {
            rows.push(
                Json::object()
                    .set("order_id", Json::str(o.id.hex()))
                    .set("strategy", Json::str(o.strategy.as_str()))
                    .set("instrument", Json::str(o.instrument.as_str()))
                    .set("state", Json::str(if held { "UNKNOWN" } else { o.state.as_str() }))
                    .set("reserved_cash", money(o.reserved_cash))
                    .set("reserved_qty", money(o.reserved_qty))
                    .set("reserved_fee", money(o.reserved_fee))
                    .set("installed_qty", money(o.filled_qty)),
            );
        }
    }
    let ledger = core.ledger();
    let mut positions = Vec::new();
    let mut reserves = Vec::new();
    let mut reserve_count = 0usize;
    let mut position_count = 0;
    let mut certain = true;
    let scoped = owner.and_then(|s| ledger.strategy(s));
    if owner.is_some() && scoped.is_none() {
        certain = false;
    }
    let assets = match scoped {
        Some(b) => b.assets.assets().map(|(a, _)| a.clone()).collect(),
        None if owner.is_none() => ledger.accounted_assets(),
        _ => BTreeSet::new(),
    };
    for a in assets {
        let total = match scoped {
            Some(b) => b.assets.total(&a),
            None => ledger.total(&a),
        };
        let locked = match scoped {
            Some(b) => Ok(b.assets.balance(&a).reserved),
            None => ledger.allocated_reserved(&a),
        };
        let (Ok(total), Ok(locked)) = (total, locked) else {
            certain = false;
            continue;
        };
        if !locked.is_zero() {
            reserve_count += 1;
        }
        if !locked.is_zero() && reserves.len() < LIMIT {
            reserves.push(
                Json::object()
                    .set("asset", Json::str(a.as_str()))
                    .set("amount", money(locked)),
            );
        }
        if a != core.config().quote && !total.is_zero() {
            position_count += 1;
            if positions.len() < LIMIT {
                positions.push(
                    Json::object()
                        .set("asset", Json::str(a.as_str()))
                        .set("quantity", money(total)),
                );
            }
        }
    }
    for (id, pos) in core
        .perp()
        .open_positions()
        .filter(|(id, _)| owner.is_none_or(|s| s == *id))
    {
        position_count += 1;
        if positions.len() < LIMIT {
            positions.push(
                Json::object()
                    .set("strategy", Json::str(id.as_str()))
                    .set("instrument", Json::str(pos.instrument.as_str()))
                    .set("side", Json::str(pos.position_side.as_str()))
                    .set("quantity", money(pos.qty))
                    .set("margin", money(pos.margin)),
            );
        }
    }
    let settlement = core.has_unresolved_settlement()
        || core.has_pending_prediction_redemptions()
        || core.pending_installations() != 0;
    let uncertain = !certain
        || rt.backpressure
        || rt.gateway_disconnected
        || !rt.economic_restore_complete && !owner.is_some_and(|id|
            operator::reviewed_book(rt, id) && protection.restart_matched(rt)
                && protection.holds_verified(rt, None))
        || rt.historical_read_pending
        || protection.uncertain(rt);
    let order_state = if count > 0 || owner.is_none() && core.pending_installations() > 0 {
        "PENDING"
    } else if uncertain || settlement {
        "UNKNOWN"
    } else {
        "CLEAR"
    };
    let economic = if count > 0 || position_count > 0 || !reserves.is_empty() || settlement {
        "PENDING"
    } else if uncertain || core.seq() > durable {
        "UNKNOWN"
    } else {
        "CLEAR"
    };
    let limits = &core.config().limits;
    let mut row=Json::object().set("schema",Json::str("myrmeon-responsibilities/1"))
       .set("as_of_ns",Json::int(now)).set("scope",Json::str(owner.map(|s|s.as_str()).unwrap_or("account")))
       .set("sending_stopped",Json::Bool(closed)).set("stop_durable",stop.map(Json::Bool).unwrap_or(Json::Null))
       .set("orders_state",Json::str(order_state)).set("economic_state",Json::str(economic))
       .set("order_count",Json::int(count)).set("unknown_count",Json::int(unknown)).set("terminal_missing",Json::int(missing))
       .set("orders",Json::array(rows)).set("positions",Json::array(positions)).set("position_count",Json::int(position_count))
       .set("reserve_count", if certain { Json::int(reserve_count as i64) } else { Json::Null })
       .set("reserves_complete",Json::Bool(certain && reserve_count == reserves.len()))
       .set("reserved",Json::array(reserves)).set("settlement_pending",Json::Bool(settlement))
       .set("detail_limit",Json::int(LIMIT as i64)).set("journal_durable",Json::int(durable as i64)).set("economic_sequence",Json::int(core.seq() as i64))
       .set("strategy_position_limit",money(limits.max_position_notional))
       .set("recovery",Json::str("Verify risk, reconcile obligations, confirm durable prefix and obtain valid send authority. STOP never cancels or flattens."));
    if owner.is_none() {
        row = row
            .set(
                "account_position_limit",
                money(limits.max_account_position_notional),
            )
            .set("pending_fills", Json::int(core.pending_fill_count() as i64))
            .set(
                "pending_installations",
                Json::int(core.pending_installations() as i64),
            )
            .set("risk", protection.status(rt));
    }
    row
}
