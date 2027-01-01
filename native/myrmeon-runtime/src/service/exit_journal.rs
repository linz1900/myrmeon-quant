//! Journal projection of a controlled exit. Only the original admission submits.
//! No order transport, invented fills, or duplicate reservation ledger here.
use super::*;
use myrmeon_core::{
    fixed::Qty,
    ids::{LogicalOrderId, Side},
    strategy::{
        exit_orders::{Group, GroupEvent, GroupReplay, Leg, Link},
        ExecutionScope,
    },
};

pub(super) const KEY: &str = "operator-exit-group";
fn invalid() -> EconError {
    EconError::Unsupported("EXIT_GROUP_RECONCILIATION_REQUIRED")
}

fn binding(core: &EconomicCore, owner: &StrategyId) -> Result<Digest> {
    let scope = core.risk_record(&operator::book_key(core,owner,"manual-reducing")).ok_or_else(invalid)?;
    Ok(Digest::of_json(
        &Json::object()
            .set("drain", scope.clone())
            .set("owner", Json::str(owner.as_str()))
            .set(
                "account",
                Json::str(core.config().descriptor.account.as_str()),
            ),
    ))
}
fn scope(core: &EconomicCore,owner:&StrategyId) -> Result<ExecutionScope> {
    let d = &core.config().descriptor;
    Ok(ExecutionScope {
        venue: d.venue.clone(),
        instrument: match core.capital().contract(owner) {
            Some(c)=>myrmeon_core::ids::InstrumentId::new(c.definition.str_field("instrument")?)?,
            None=>d.instrument.clone()
        },
        product: d.product,
    })
}

fn value<'a>(core: &'a EconomicCore,key:&str) -> Result<Option<&'a Json>> {
    core.risk_record(key)
        .map(|r| r.get("value").ok_or_else(invalid))
        .transpose()
}

fn load(core: &EconomicCore, row: &Json, owner: &StrategyId, side: Side) -> Result<GroupReplay> {
    let snap = row.get("snapshot").ok_or_else(invalid)?;
    let group = Group {
        link: Link::Oto(Leg::Stop),
        close_side: side,
        cap: Qty::parse(snap.str_field("cap")?)?,
    };
    GroupReplay::restore(
        binding(core, owner)?,
        scope(core,owner)?,
        group,
        snap,
        Digest::parse_hex(row.str_field("digest")?)?,
    )
}

fn persist(
    key:&str,
    core: &mut EconomicCore,
    replay: &GroupReplay,
    order: LogicalOrderId,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<()> {
    let seq = core
        .risk_record(key)
        .map(|r| r.uint_field("sequence"))
        .transpose()?
        .unwrap_or(0);
    let snapshot = replay.snapshot();
    let row = Json::object()
        .set("order", Json::str(order.hex()))
        .set("digest", Json::str(Digest::of_json(&snapshot).hex()))
        .set("snapshot", snapshot);
    core.change_risk(
        key,
        seq,
        "economic-core",
        "verified exit order group",
        None,
        row,
        logical,
        mono,
    )?;
    Ok(())
}

// Drain, attempt and child projection rows are scoped by the bound owner.
// Fence that owner before the journal change. A failed write loses integrity
// and must still close every proof. These operations never edit the ledger.
fn fence(gateway: &gateway::GatewayWriter, owner: &StrategyId) {
    gateway.invalidate_independent_spot();
    gateway.review_placements(|order, _| &order.strategy_instance != owner);
}

pub(super) fn write<T>(rt: &mut Runtime, owner: &StrategyId,
    record: impl FnOnce(&mut EconomicCore) -> Result<T>) -> Result<T> {
    fence(&rt.gateway, owner);
    let core = rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane");
    record(core).inspect_err(|_| rt.gateway.invalidate_placement_proofs())
}

pub(super) struct Staged(GroupReplay);
impl Staged {
    pub(super) fn prepare(rt: &Runtime, p: &DecisionProposal) -> Result<Option<Self>> {
        if !operator::exit_requested(rt, &p.strategy_instance) {
            return Ok(None);
        }
        let [Action::PlaceNative {
            instrument,
            side,
            qty,
            ..
        }] = p.actions.as_slice()
        else {
            return Ok(None);
        };
        let c = rt.core();
        let owner = &p.strategy_instance;
        let (position, projected) = c.strategy_position(owner, instrument).ok_or_else(invalid)?;
        if projected != Some(position)
            || position.is_zero()
            || position.is_positive() != (*side == Side::Sell)
        {
            return Err(invalid());
        }
        let held = position.abs()?.to_qty()?;
        if *qty > held {
            return Err(invalid());
        }
        let id = binding(c, owner)?;
        let mut replay = if let Some(row) = value(c,&operator::book_key(c,owner,KEY))? {
            load(c, row, owner, *side)?
        } else {
            let mut replay = GroupReplay::new(
                id,
                scope(c,owner)?,
                Group {
                    link: Link::Oto(Leg::Stop),
                    close_side: *side,
                    cap: held,
                },
            )?;
            replay.apply(id, 1, GroupEvent::Parent { cumulative: held })?;
            replay
        };
        replay.reserve_child(Leg::Stop, *qty)?;
        Ok(Some(Self(replay)))
    }
    pub(super) fn commit(
        staged: Option<Self>,
        rt: &mut Runtime,
        admission: &DomainAdmission,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let Some(Self(replay)) = staged else {
            return Ok(());
        };
        if !admission.admission.should_submit {
            return Ok(());
        }
        let [order] = admission.admission.submission_refs() else {
            return Err(invalid());
        };
        let key=operator::book_key(rt.core(),&order.strategy_instance,KEY);
        write(rt, &order.strategy_instance, |core|
            persist(&key, core, &replay, order.logical_order_id, logical, mono))
    }
}

// Persist only a change in cumulative fills or a proven release. If a crash
// splits the report and projection, the recovered OMS supplies the same delta.
pub(super) fn reconcile(
    core: &mut EconomicCore,
    logical: &LogicalTime,
    mono: &MonoTime,
    before_write: impl Fn(&StrategyId),
) -> Result<()> {
    reconcile_key(core, KEY, logical, mono, &before_write)?;
    let keys: Vec<_> = core.capital().contracts().filter(|c|c.definition.get("manual_exit").is_some())
        .map(|c|operator::book_key(core,&c.strategy,KEY)).collect();
    for key in keys { reconcile_key(core, &key, logical, mono, &before_write)?; }
    Ok(())
}

fn reconcile_key(core: &mut EconomicCore, key: &str, logical: &LogicalTime,
    mono: &MonoTime, before_write: &impl Fn(&StrategyId)) -> Result<()> {
    let Some(row) = value(core,key)? else {
        return Ok(());
    };
    let snap = row.get("snapshot").ok_or_else(invalid)?;
    let Some(pending) = snap.get("pending").filter(|v| **v != Json::Null) else {
        return Ok(());
    };
    let order_id = LogicalOrderId(Digest::parse_hex(row.str_field("order")?)?);
    let order = core.order(&order_id).ok_or_else(invalid)?;
    let terminal = !core.order_obligation_open(order);
    let cumulative = order.filled_qty.to_qty()?;
    if !terminal && cumulative == Qty::parse(pending.str_field("filled")?)? {
        return Ok(());
    }
    let id = binding(core, &order.strategy)?;
    let mut replay = load(core, row, &order.strategy, order.side)?;
    let attempt = replay.pending_attempt().ok_or_else(invalid)?;
    replay.apply(
        id,
        replay.cursor().checked_add(1).ok_or_else(invalid)?,
        GroupEvent::Report {
            attempt,
            cumulative,
            terminal,
        },
    )?;
    if operator::book_key(core, &order.strategy, KEY) != key { return Err(invalid()); }
    before_write(&order.strategy);
    persist(key,core, &replay, order_id, logical, mono)
}

pub(super) fn sync(rt: &mut Runtime) -> Result<()> {
    if rt.core().risk_record(KEY).is_none() && !rt.protection.reducing_books().any(|s|rt.core().capital().contract(s).is_some()) {
        return Ok(());
    }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    // Even an idle receipt runs this check. Only fence an actual write.
    let core = rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane");
    reconcile(core, &logical, &mono, |owner| fence(&rt.gateway, owner))
        .inspect_err(|_| rt.gateway.invalidate_placement_proofs())
}
