//! Journal binding for ordinary fixed-instrument PROTECT_POSITION_IOC exits.
//! The marker cannot grant authority. Normal admission still checks every action.
use super::*;
use myrmeon_core::{
    event::ApprovedOrderRef,
    ids::{LogicalOrderId, Side},
    strategy::{
        exit_orders::{Group, GroupEvent, GroupReplay, Leg, Link},
        ExecutionScope,
    },
};
const PREFIX: &str = "protect-position/";
fn invalid() -> EconError {
    EconError::Unsupported("PROTECT_POSITION_RECONCILIATION_REQUIRED")
}

#[derive(Default)]
pub(super) struct Guards {
    queue: std::collections::VecDeque<(u64, ApprovedOrderRef, Option<MarketTicket>, Option<(u64,Digest)>, Option<gateway::PersonalFence>)>,
    pub(super) active: BTreeMap<LogicalOrderId, String>,
}

pub(super) fn validate_route(marker: &Json, p: &DecisionProposal, single: bool, series: bool)
    -> std::result::Result<(), &'static str> {
    if single { return Err("PROTECTION_REQUIRES_CONTINUOUS_CONTRACT"); }
    if series { return Err("PROTECTION_INTERVAL_BUY_ONLY"); }
    if let (Some("TAKE" | "STOP"), Some((target,pos)), [Action::PlaceIoc{instrument,side,qty,..}]) =
        (marker.as_str(), &p.position_guard, p.actions.as_slice()) {
        if target == instrument && !pos.is_zero() && pos.is_positive() == (*side == Side::Sell)
            && pos.abs().and_then(|v| v.to_qty()).is_ok_and(|amount| amount == *qty) {
            return Ok(());
        }
    }
    Err("PROTECTION_GUARD_MISMATCH")
}

fn key(owner: &StrategyId, instrument: &InstrumentId) -> String {
    format!(
        "{PREFIX}{}",
        Digest::of_json(&Json::array(vec![
            Json::str(owner.as_str()),
            Json::str(instrument.as_str())
        ]))
        .hex()
    )
}

fn reload(scope: ExecutionScope, row: &Json) -> Result<(Digest, GroupReplay)> {
    let snap = row.get("snapshot").ok_or_else(invalid)?;
    let id = Digest::parse_hex(snap.str_field("identity")?)?;
    let group = Group {
        link: match snap.str_field("link")? {
            "OUO" => Link::Ouo,
            "OCO" => Link::Oco,
            _ => return Err(invalid()),
        },
        close_side: Side::parse(snap.str_field("side")?)?,
        cap: Qty::parse(snap.str_field("cap")?)?,
    };
    let replay = GroupReplay::restore(
        id,
        scope,
        group,
        snap,
        Digest::parse_hex(row.str_field("digest")?)?,
    )?;
    Ok((id, replay))
}

fn save(
    core: &mut EconomicCore,
    k: &str,
    group: &GroupReplay,
    order: LogicalOrderId,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<u64> {
    let seq = core
        .risk_record(k)
        .map(|v| v.uint_field("sequence"))
        .transpose()?
        .unwrap_or(0);
    let snap = group.snapshot();
    let value = Json::object()
        .set("order", Json::str(order.hex()))
        .set("digest", Json::str(Digest::of_json(&snap).hex()))
        .set("snapshot", snap);
    core.change_risk(
        k,
        seq,
        "economic-core",
        "position protection",
        None,
        value,
        logical,
        mono,
    )
}

/// Never alter or synthesize the order. Verify a full reduction of the exact
/// position guard after Core admission. Use the same order ID during recovery.
#[cfg(test)]
pub(super) fn queue(
    rt: &mut Runtime,
    p: &DecisionProposal,
    order: &ApprovedOrderRef,
    marker: &Json,
    ticket: Option<MarketTicket>,
    lease: Option<(u64,Digest)>,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<()> {
    queue_worker(rt, p, order, marker, ticket, &WorkerPlacement { lease, input: None }, logical, mono)
}

pub(super) fn queue_worker(
    rt: &mut Runtime,
    p: &DecisionProposal,
    order: &ApprovedOrderRef,
    marker: &Json,
    ticket: Option<MarketTicket>,
    worker: &WorkerPlacement,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<()> {
    let leg = match marker.as_str() {
        Some("STOP") => Leg::Stop,
        Some("TAKE") => Leg::Take,
        _ => return Err(invalid()),
    };
    let Some((instrument, position)) = &p.position_guard else {
        return Err(invalid());
    };
    let side = order.side;
    let amount = position.abs()?.to_qty()?;
    if instrument != &order.instrument
        || amount != order.qty
        || position.is_positive() != (side == Side::Sell)
        || p.strategy_instance != order.strategy_instance
        || !matches!(p.actions.as_slice(), [Action::PlaceIoc { .. }])
    {
        return Err(invalid());
    }
    let k = key(&p.strategy_instance, instrument);
    let scope = ExecutionScope {
        venue: order.venue.clone(),
        instrument: instrument.clone(),
        product: order.product,
    };
    let c = rt.core();
    if c.strategy_position(&p.strategy_instance, instrument)
        .ok_or_else(invalid)?
        .0
        != *position
    {
        return Err(invalid());
    }
    let mut existing = None;
    if let Some(row) = c.risk_record(&k) {
        let v = row.get("value").ok_or_else(invalid)?;
        let (_, replay) = reload(scope.clone(), v)?;
        if replay.pending_attempt().is_some() {
            return Err(invalid());
        }
        let snap = replay.snapshot();
        let residual = Qty::parse(snap.str_field("parent")?)?
            .checked_sub(Qty::parse(snap.str_field("stop")?)?)?
            .checked_sub(Qty::parse(snap.str_field("take")?)?)?;
        if residual == amount && snap.str_field("side")? == side.as_str() {
            existing = Some(replay);
        }
    }
    let mut group = if let Some(replay) = existing {
        replay
    } else {
        let id = order.logical_order_id.0;
        let mut g = GroupReplay::new(
            id,
            scope,
            Group {
                link: match rt
                    .config
                    .execution_risk
                    .as_ref()
                    .and_then(|v| v.get("protection_link"))
                {
                    None => Link::Ouo,
                    Some(v) if v.as_str() == Some("OUO") => Link::Ouo,
                    Some(v) if v.as_str() == Some("OCO") => Link::Oco,
                    _ => return Err(invalid()),
                },
                close_side: side,
                cap: amount,
            },
        )?;
        g.apply(id, 1, GroupEvent::Parent { cumulative: amount })?;
        g
    };
    group.reserve_child(leg, amount)?;
    let seq = exit_journal::write(rt, &order.strategy_instance, |core|
        save(core, &k, &group, order.logical_order_id, logical, mono))?;
    rt.protection
        .guards
        .active
        .insert(order.logical_order_id, k);
    rt.protection
        .guards
        .queue
        .push_back((seq, order.clone(), ticket, worker.lease, worker.fence(&rt.gateway, order)));
    risk_dispatch::request(rt, seq);
    Ok(())
}

pub(super) fn restore(rt: &mut Runtime) -> Result<()> {
    for (k, v) in rt
        .core()
        .risk_states()
        .filter(|(k, _)| k.starts_with(PREFIX))
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect::<Vec<_>>()
    {
        let row = v.get("value").ok_or_else(invalid)?;
        let snap = row.get("snapshot").ok_or_else(invalid)?;
        if snap.get("pending") == Some(&Json::Null) {
            continue;
        }
        let id = LogicalOrderId(Digest::parse_hex(row.str_field("order")?)?);
        rt.protection.guards.active.insert(id, k);
    }
    let ids: Vec<_> = rt.protection.guards.active.keys().copied().collect();
    for id in ids {
        sync(rt, id)?;
    }
    Ok(())
}

pub(super) fn sync(rt: &mut Runtime, id: LogicalOrderId) -> Result<()> {
    let Some(k) = rt.protection.guards.active.get(&id) else {
        return Ok(());
    };
    let c = rt.core();
    let row = c
        .risk_record(k)
        .and_then(|r| r.get("value"))
        .ok_or_else(invalid)?;
    let o = c.order(&id).ok_or_else(invalid)?;
    if key(&o.strategy, &o.instrument) != *k || row.str_field("order")? != id.hex() {
        return Err(invalid());
    }
    let scope = ExecutionScope {
        venue: o.venue.clone(),
        instrument: o.instrument.clone(),
        product: o.product,
    };
    let (identity, mut group) = reload(scope, row)?;
    let snap = row.get("snapshot").ok_or_else(invalid)?;
    let pending = snap.get("pending").ok_or_else(invalid)?;
    if Qty::parse(pending.str_field("sent")?)? != o.qty.to_qty()?
        || o.side.as_str() != snap.str_field("side")?
    {
        return Err(invalid());
    }
    let terminal = !c.order_obligation_open(o);
    let cumulative = o.filled_qty.to_qty()?;
    if !terminal && cumulative == Qty::parse(pending.str_field("filled")?)? {
        return Ok(());
    }
    let attempt = group.pending_attempt().ok_or_else(invalid)?;
    group.apply(
        identity,
        group.cursor().checked_add(1).ok_or_else(invalid)?,
        GroupEvent::Report {
            attempt,
            cumulative,
            terminal,
        },
    )?;
    let k = k.clone();
    let owner = o.strategy.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    exit_journal::write(rt, &owner, |core| save(core, &k, &group, id, &logical, &mono))?;
    if terminal {
        rt.protection.guards.active.remove(&id);
    }
    Ok(())
}

pub(super) fn release(rt: &mut Runtime) {
    if rt.protection.guards.queue.is_empty() || super::defer_placements(rt) { return; }
    release_with(rt, capital::placement_lease)
}
pub(super) fn release_with(rt: &mut Runtime, lookup: impl Fn(&Runtime,&StrategyId,u64)->Option<Digest>) {
    while rt
        .protection
        .guards
        .queue
        .front()
        .is_some_and(|(seq, order, ..)| risk_dispatch::covers(rt, *seq)
            || rt.authority.now().ticks_ns >= order.deadline_mono_ns)
    {
        let (_, order, ticket, lease, fence) = rt.protection.guards.queue.pop_front().unwrap();
        let id = order.logical_order_id;
        let now = rt.authority.now();
        if !rt.stopped
            && lease.is_none_or(|(sid,hash)| {
                rt.worker_by_strategy.get(&order.strategy_instance) == Some(&sid)
                    && !rt.core().capital_domain_uncertain()
                    && lookup(rt, &order.strategy_instance, sid) == Some(hash)
            })
            && !rt.core().is_stopped()
            && !rt.stopped_strategies.contains(&order.strategy_instance)
            && !rt
                .core()
                .strategy_identity_conflicted(&order.strategy_instance)
            && !rt.protection.uncertain(rt)
            && !rt.gateway.is_stopped()
            && rt.core().auth_generation() == order.auth_generation
            && now.ticks_ns < order.deadline_mono_ns
            && risk_dispatch::available(rt)
            && rt
                .core()
                .order(&id)
                .is_some_and(|o| o.state == myrmeon_core::oms::OrderState::Installed)
            && rt.protection.guards.active.contains_key(&id)
            && rt
                .core()
                .strategy_position(&order.strategy_instance, &order.instrument)
                .is_some_and(|(pos, _)| {
                    pos.is_positive() == (order.side == Side::Sell)
                        && pos.abs().is_ok_and(|v| v >= Cash::from(order.qty))
                })
        {
            release_placement(rt, &order, ticket, now.ticks_ns, lease.map(|(_, hash)|hash), fence);
        } else {
            seal(rt, id, &now);
        }
        flush_core_events(rt);
    }
}
pub(super) fn seal(rt: &mut Runtime, id: LogicalOrderId, now: &MonoTime) {
    seal_for(rt, id, now, "PROTECTION_HELD_BEFORE_HANDOFF");
}

pub(super) fn seal_for(rt: &mut Runtime, id: LogicalOrderId, now: &MonoTime, reason: &'static str) {
    let time = rt.visible_time(now, None);
    let evidence = Json::object()
        .set("reason", Json::str(reason))
        .set("order", Json::str(id.hex()));
    rt.gateway.seal_order(id);
    if order_isolation::update_core(rt, |core| core.install_local_not_sent(
        &id, myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff,
        &evidence, &time, now,
    )).is_ok()
    {
        rt.observe_scoped_responsibility(id);
    } else {
        rt.gateway.stop();
        rt.stopped = true;
    }
}
