//! Real shared PAPER owner hooks for a disposable fixture. The parent reads
//! PostgreSQL with its own read-only cursor. The Service accepts no order,
//! pause, checkpoint or grant from that reader.
use super::*;
use crate::recovery::{
    overlap::{Closed, Window},
    RecoveryAnchor,
};
use myrmeon_core::event::DomainEventType as Kind;
use std::cell::RefCell;
use std::sync::OnceLock;

enum Role {
    Collect,
    Resume(Digest),
}
static ROLE: OnceLock<Role> = OnceLock::new();
static REFRESHES: AtomicU64 = AtomicU64::new(0);

// The collector and the replacement choose a fixed layout before launching
// their Workers. Never infer the layout from a received suffix or a count.
fn partial() -> bool {
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        observer::partial_selected()
    }
    #[cfg(not(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    {
        false
    }
}

// Both the confirmation and the first debit use the fee profile. Neither
// adds an extra strategy observation to the first epoch.
fn confirms_fee() -> bool {
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        observer::fee_selected()
    }
    #[cfg(not(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    {
        false
    }
}

fn interleaved() -> bool {
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        observer::interleaved_selected()
    }
    #[cfg(not(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    {
        false
    }
}

fn first_fee() -> Result<bool> {
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        observer::first_fee_profile()
    }
    #[cfg(not(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    {
        Ok(false)
    }
}

// History and the live buffer must cover every domain position. Only
// the callback splits the first order into its own three observations.
fn domain_span() -> usize {
    first_span() + if interleaved() { 2 } else { 0 }
}

fn first_span() -> usize {
    if partial() {
        3
    } else {
        2
    }
}
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[path = "paper_observer.rs"]
mod observer;
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(in crate::service) use observer::welcome;
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) use observer::{
    callback_state, check_current, fills_selected, prepare, source_observer, verified_digest,
};

struct Capture {
    registry: Digest,
    owner: StrategyId,
    pause: Json,
    after: RecoveryAnchor,
    window: Window,
    selected: bool,
}
enum State {
    Waiting,
    Open(Box<Capture>),
    Finished,
}
thread_local! {
    static CAPTURE: RefCell<State> = const { RefCell::new(State::Waiting) };
}

pub(in crate::service) fn install(name: &str) {
    if name == "shared-inflight" && Path::new("fixture-overlap").is_file() {
        assert!(ROLE.set(Role::Collect).is_ok());
        #[cfg(all(
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        ))]
        observer::start_collection();
    } else if let Some(pin) = name.strip_prefix("shared-restored-3-overlap-") {
        #[cfg(all(
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        ))]
        let pin = observer::select(pin);
        let pin = Digest::parse_hex(pin).unwrap();
        assert_ne!(pin, Digest::ZERO);
        assert!(ROLE.set(Role::Resume(pin)).is_ok());
    }
}

fn mismatch() -> EconError {
    invalid("RESUME_OVERLAP_UNVERIFIED")
}

fn verified_pause<'a>(rt: &'a Runtime, id: &StrategyId) -> Result<&'a Json> {
    let row = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.row(id.as_str()))
        .ok_or_else(mismatch)?;
    let pause = pause::intact(rt, id, row, latest_scoped_stop(rt, id).as_deref())?;
    first_fee()?;
    if row.str_field("stage")? != "PAUSED"
        || pause.str_field("schema")? != shared::BATCH
        || (object(pause, "pending_order")?
            .get("sibling_order")
            .is_some()
            != interleaved())
        || (interleaved() && (!partial() || !confirms_fee()))
        || rt.worker_by_strategy.contains_key(id)
        || rt.config.mode != Mode::Paper
        || rt.restore.epoch != 1
        || rt.journal.epoch() != 1
        || (partial()
            && (rt.config.spot_fees != myrmeon_core::event::SpotFeePolicy::Quote
                || rt.config.fee_bps.raw() != if confirms_fee() { 10 } else { 0 }))
    {
        return Err(mismatch());
    }
    Ok(pause)
}

fn head(rt: &Runtime) -> RecoveryAnchor {
    RecoveryAnchor {
        epoch: rt.journal.epoch(),
        sequence: rt.journal.durable_prefix(),
        event_id: rt.journal.durable_digest(),
    }
}
fn point(p: RecoveryAnchor) -> Json {
    Json::object()
        .set("sequence", Json::int(p.sequence as i64))
        .set("event_id", Json::str(p.event_id.hex()))
}

fn store(name: &str, value: &Json) -> Result<()> {
    let path = std::env::current_dir().map_err(|_| mismatch())?.join(name);
    if path.try_exists().map_err(|_| mismatch())? {
        return Err(mismatch());
    }
    jsonutil::save_durable(&path, value)
}

fn envelope(row: &Json) -> Result<DomainEvent> {
    let e = DomainEvent::from_json(row)?;
    if e.to_json() != *row {
        return Err(mismatch());
    }
    Ok(e)
}

fn start(rt: &Runtime, request: &Json) -> Result<Capture> {
    let owner = StrategyId::new(request.str_field("strategy_id")?)?;
    let pause = verified_pause(rt, &owner)?;
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    observer::check_original(rt, &owner, pause)?;
    let after = head(rt);
    if request.str_field("pause_seal")? != pause.str_field("seal")?
        || after.sequence != pause.uint_field::<u64>("durable_prefix")?
        || after.sequence != rt.core().seq()
        || Some(after.event_id) != rt.core().last_event_id()
        || after.event_id.hex() != pause.str_field("durable_digest")?
    {
        return Err(mismatch());
    }
    let window = Window::new(
        rt.journal.stream_id(),
        rt.risk_domain.clone(),
        LogicalRunId::new(&rt.config.logical_run)?,
        after,
    )?;
    store(
        "overlap-armed.json",
        &point(after).set("pause_seal", object(pause, "seal")?.clone()),
    )?;
    Ok(Capture {
        registry: Digest::of_json(&rt.lifecycle.as_ref().ok_or_else(mismatch)?.store),
        owner,
        pause: pause.clone(),
        after,
        window,
        selected: false,
    })
}

// This reader may close an observation window while an unpaid fee
// deliberately makes PAUSED unavailable. It cannot create a pause, grant,
// or Worker. The original seal was verified before the first delivery.
fn capture_intact(rt: &Runtime, capture: &Capture) -> Result<bool> {
    if !first_fee()? {
        return Ok(verified_pause(rt, &capture.owner)? == &capture.pause);
    }
    let owner = &capture.owner;
    let manager = rt.lifecycle.as_ref().ok_or_else(mismatch)?;
    let row = manager.row(owner.as_str()).ok_or_else(mismatch)?;
    let stop = latest_scoped_stop(rt, owner);
    Ok(matches!(pause::intact(rt, owner, row, stop.as_deref()),
            Err(EconError::InvalidInput(reason)) if reason == "SHARED_PAPER_OPEN_OBLIGATION")
        && capture.registry == Digest::of_json(&manager.store)
        && jsonutil::load(&manager.path)? == manager.store
        && row.get("pause") == Some(&capture.pause)
        && stop.as_deref() == field(&capture.pause, "stop_command_id")
        && row.int_field("expires_at_ns")? > jsonutil::now_ns()
        && rt.restore.epoch == 1
        && rt.journal.epoch() == 1
        && rt.config.mode == Mode::Paper
        && !rt.shutdown.active()
        && !rt.scoped_stops.invalid
        && rt.scoped_stops.unconfirmed.is_empty()
        && rt.stopped_strategies.contains(owner)
        && rt.gateway.is_strategy_stopped(owner)
        && rt.worker_by_strategy.is_empty()
        && rt.core().paper_quote_fee_pending(owner)
        && rt.core().settlement_blocked(owner)
        && rt.core().recovery_obligations().count() == 1
        && rt.core().external_order_obligations().len() == 0)
}

// Receive the original rows immediately before outbox admission. They stay
// candidates until the Journal confirms the exact head in this owner loop.
pub(in crate::service) fn observe(rows: &[DomainEvent]) -> Result<()> {
    if !matches!(ROLE.get(), Some(Role::Collect)) {
        return Ok(());
    }
    CAPTURE.with(|state| {
        if let State::Open(c) = &mut *state.borrow_mut() {
            for row in rows {
                c.window.observe(row)?
            }
        }
        Ok(())
    })
}

pub(in crate::service) fn poll(rt: &Runtime) -> Result<()> {
    if !matches!(ROLE.get(), Some(Role::Collect)) {
        return Ok(());
    }
    CAPTURE.with(|cell| {
        let mut state = cell.borrow_mut();
        match &mut *state {
            State::Waiting => {
                let path = Path::new("overlap-start.json");
                if path.is_file() {
                    *state = State::Open(Box::new(start(rt, &jsonutil::load(path)?)?));
                }
            }
            State::Open(c) => {
                let current = head(rt);
                let n = current
                    .sequence
                    .checked_sub(c.after.sequence)
                    .ok_or_else(mismatch)?;
                let selected = domain_span() as u64;
                if n > selected + 2 || current.epoch != c.after.epoch {
                    return Err(mismatch());
                }
                if n == selected && !c.selected {
                    c.window.select(current)?;
                    c.selected = true;
                    store(
                        "overlap-selected.json",
                        &point(current).set("pause_seal", object(&c.pause, "seal")?.clone()),
                    )?;
                }
                let path = Path::new("overlap-history.json");
                if n == selected + 2 && path.is_file() {
                    if !c.selected
                        || current.sequence != rt.core().seq()
                        || Some(current.event_id) != rt.core().last_event_id()
                        || !capture_intact(rt, c)?
                    {
                        return Err(mismatch());
                    }
                    let history = jsonutil::load(path)?;
                    if history.str_field("pause_seal")? != c.pause.str_field("seal")? {
                        return Err(mismatch());
                    }
                    let rows = jsonutil::array(&history, "events")?;
                    if rows.len() != domain_span() {
                        return Err(mismatch());
                    }
                    let rows = rows.iter().map(envelope).collect::<Result<Vec<_>>>()?;
                    let State::Open(c) = std::mem::replace(&mut *state, State::Finished) else {
                        unreachable!()
                    };
                    let closed = c.window.close(&rows, current)?;
                    let value = record(&c.pause, closed, None)?;
                    store("overlap-closed.json", &value)?;
                }
            }
            State::Finished => {}
        }
        Ok(())
    })
}

// Check the pending position in the collected window as well as on every
// re-read. The separate recovery proof regenerates the full hold and debit.
fn fee_layout(payload: &Json, pending: bool) -> bool {
    let Some(hold) = payload.get("pending_quote_fee_v1") else {
        return !pending;
    };
    pending
        && field(hold, "schema") == Some("myrmeon-paper-quote-hold/1")
        && field(hold, "asset") == Some("USDT")
        && field(hold, "reserved") == Some("0.0202")
        && payload.get("report").is_some_and(|report| {
            field(report, "fee") == Some("0")
                && field(report, "fee_asset") == Some("USDT")
                && field(report, "native_trade_id") == field(hold, "native_trade_id")
                && field(report, "venue").is_some_and(|venue| {
                    field(hold, "native_trade_id") == Some(format!("{venue}t3").as_str())
                })
        })
}

#[test]
fn shared_paper_first_fee_requires_one_unpaid_t3() {
    let report = Json::object()
        .set("venue", Json::str("sim"))
        .set("fee", Json::str("0"))
        .set("fee_asset", Json::str("USDT"))
        .set("native_trade_id", Json::str("simt3"));
    let hold = Json::object()
        .set("schema", Json::str("myrmeon-paper-quote-hold/1"))
        .set("asset", Json::str("USDT"))
        .set("reserved", Json::str("0.0202"))
        .set("native_trade_id", Json::str("simt3"));
    let old = Json::object().set("report", report.clone());
    let fill = old.clone().set("pending_quote_fee_v1", hold.clone());
    assert!(fee_layout(&old, false));
    assert!(!fee_layout(&old, true));
    assert!(fee_layout(&fill, true));
    assert!(!fee_layout(&fill, false));
    for bad in [
        fill.clone().set(
            "pending_quote_fee_v1",
            hold.clone().set("reserved", Json::str("0")),
        ),
        fill.clone()
            .set("pending_quote_fee_v1", hold.set("asset", Json::str("BTC"))),
        fill.clone()
            .set("report", report.clone().set("fee", Json::str("0.0202"))),
        fill.clone()
            .set("report", report.clone().set("venue", Json::str("other"))),
        fill.set("report", report.set("native_trade_id", Json::str("simt2"))),
    ] {
        assert!(!fee_layout(&bad, true));
    }
}

fn record(pause: &Json, closed: Closed, witness: Option<&Json>) -> Result<Json> {
    let pending = jsonutil::array(object(pause, "pending_order")?, "orders")?;
    let first = domain_span();
    let debit = first_fee()?;
    if closed.overlap != first
        || !closed
            .events
            .iter()
            .enumerate()
            .all(|(i, row)| fee_layout(&row.payload, debit && i == 3))
        || closed.events.len() != first + 2
        || pending.len() != 2
        || closed.through.epoch != closed.after.epoch
        || closed.after.epoch != 1
    {
        return Err(mismatch());
    }
    let mut pairs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let sibling = object(pause, "pending_order")?.get("sibling_order");
    let owned;
    let rows = match (interleaved(), sibling) {
        (false, None) => &closed.events,
        (true, Some(order)) if partial() && confirms_fee() => {
            let [a, fill, end, b, terminal, c, last] = closed.events.as_slice() else {
                return Err(mismatch());
            };
            let other = order.str_field("strategy")?;
            let stop = object(object(pause, "shared_lane")?, other)?;
            let order_id = order.str_field("order_ref")?;
            if Some(other) == field(pause, "strategy_id")
                || stop.str_field("stop_command_id")?.is_empty()
                || !trace_digest(stop.str_field("installation_digest")?)
                || pending
                    .iter()
                    .any(|p| field(p, "order_ref") == Some(order_id))
                || fill.event_type != Kind::FillApplied
                || fill.order_ref.ok_or_else(mismatch)?.hex() != order_id
                || !seen.insert(fill.fill_ref.ok_or_else(mismatch)?)
                || end.event_type != Kind::OrderTerminal
                || end.order_ref != fill.order_ref
                || end.payload.str_field("state")? != "FILLED"
                || end.payload.get("report") != fill.payload.get("report")
                || [fill, end].iter().any(|e| {
                    e.strategy_instance.as_ref().map(|s| s.as_str()) != Some(other)
                        || Ok(e.auth_generation) != pause.uint_field("expected_auth_generation")
                })
            {
                return Err(mismatch());
            }
            let report = object(&fill.payload, "report")?;
            if report.str_field("kind")? != "FILLED"
                || report.get("client_order_id") != order.get("client_order_id")
                || report.get("venue_order_id") != order.get("venue_order_id")
            {
                return Err(mismatch());
            }
            if let Some(proof) = witness {
                let actual = Json::object()
                    .set("order_ref", Json::str(order_id))
                    .set("fill_event", Json::str(fill.event_id.hex()))
                    .set("terminal_event", Json::str(end.event_id.hex()));
                if proof.get("sibling_execution") != Some(&actual) {
                    return Err(mismatch());
                }
            }
            owned = vec![
                a.clone(),
                b.clone(),
                terminal.clone(),
                c.clone(),
                last.clone(),
            ];
            &owned
        }
        _ => return Err(mismatch()),
    };
    let (left, right) = rows.split_at(first_span());
    for (order, rows) in pending.iter().zip([left, right]) {
        let (terminal, fills) = rows.split_last().ok_or_else(mismatch)?;
        let fill = fills.last().ok_or_else(mismatch)?;
        let order_ref = order.str_field("order_ref")?;
        let mut ids = Vec::new();
        for (i, row) in fills.iter().enumerate() {
            let expected = if i + 1 == fills.len() {
                "FILLED"
            } else {
                "PARTIALLY_FILLED"
            };
            if row.event_type != Kind::FillApplied
                || row.order_ref.ok_or_else(mismatch)?.hex() != order_ref
                || !seen.insert(row.fill_ref.ok_or_else(mismatch)?)
                || (partial() && object(&row.payload, "report")?.str_field("kind")? != expected)
            {
                return Err(mismatch());
            }
            ids.push(Json::str(row.event_id.hex()));
        }
        if terminal.event_type != Kind::OrderTerminal
            || terminal.order_ref != fill.order_ref
            || terminal.payload.str_field("state")? != "FILLED"
            || terminal.payload.get("report") != fill.payload.get("report")
            || rows.iter().any(|row| {
                row.strategy_instance.as_ref().map(|s| s.as_str()) != field(pause, "strategy_id")
                    || Ok(row.auth_generation) != pause.uint_field("expected_auth_generation")
            })
        {
            return Err(mismatch());
        }
        let execution = Json::object()
            .set("order_ref", Json::str(order_ref))
            .set("terminal_event", Json::str(terminal.event_id.hex()));
        pairs.push(if partial() {
            execution.set("fill_events", Json::array(ids))
        } else {
            execution.set("fill_event", Json::str(fill.event_id.hex()))
        });
    }
    if let Some(w) = witness {
        let schema = if debit {
            "myrmeon-paper-settlement/6"
        } else if interleaved() {
            "myrmeon-paper-settlement/5"
        } else if confirms_fee() {
            "myrmeon-paper-settlement/4"
        } else if partial() {
            "myrmeon-paper-settlement/3"
        } else {
            "myrmeon-paper-settlement/2"
        };
        if w.str_field("schema")? != schema
            || w.get("executions") != Some(&Json::array(pairs))
            || w.get("pending_order") != pause.get("pending_order")
            || w.get("durable_prefix") != pause.get("durable_prefix")
            || w.get("durable_digest") != pause.get("durable_digest")
        {
            return Err(mismatch());
        }
    }
    Ok(Json::object()
        .set(
            "schema",
            Json::str(if interleaved() {
                "myrmeon-paper-overlap/3"
            } else if partial() {
                "myrmeon-paper-overlap/2"
            } else {
                "myrmeon-paper-overlap/1"
            }),
        )
        .set("pause_seal", object(pause, "seal")?.clone())
        .set(
            "stream_id",
            object(object(pause, "book")?, "stream_id")?.clone(),
        )
        .set("after", point(closed.after))
        .set("selected", point(closed.selected))
        .set("through", point(closed.through))
        .set("overlap", Json::int(closed.overlap as i64))
        .set(
            "events",
            Json::array(closed.events.iter().map(DomainEvent::to_json).collect()),
        ))
}

// The test parent pins the whole observed envelope independently from a new
// database read. A valid copy is only an additional veto. Existing settlement,
// approval, session and first-admission controls must still all succeed.
fn validate(rt: &Runtime, pause: &Json, pin: Digest) -> Result<Json> {
    let proof = jsonutil::load(Path::new("overlap-closed.json"))?;
    if Digest::of_json(&proof) != pin
        || rt.restore.epoch != 3
        || rt.config.mode != Mode::Paper
        || pause.str_field("schema")? != shared::BATCH
    {
        return Err(mismatch());
    }
    let events = jsonutil::array(&proof, "events")?;
    let first = domain_span();
    if events.len() != first + 2 {
        return Err(mismatch());
    }
    let events = events.iter().map(envelope).collect::<Result<Vec<_>>>()?;
    let after = RecoveryAnchor {
        epoch: pause.uint_field("service_epoch")?,
        sequence: pause.uint_field("durable_prefix")?,
        event_id: Digest::parse_hex(pause.str_field("durable_digest")?)?,
    };
    let mut window = Window::new(
        rt.journal.stream_id(),
        rt.risk_domain.clone(),
        LogicalRunId::new(&rt.config.logical_run)?,
        after,
    )?;
    let anchor = |i: usize| RecoveryAnchor {
        epoch: events[i].stream_epoch,
        sequence: events[i].sequence,
        event_id: events[i].event_id,
    };
    for event in &events {
        window.observe(event)?
    }
    window.select(anchor(first - 1))?;
    let through = anchor(first + 1);
    let closed = window.close(&events[..first], through)?;
    let diagnostics = rt.restore.diagnostics.as_ref().ok_or_else(mismatch)?;
    let witness = object(diagnostics, "paper_settlement_witness")?;
    let ends = jsonutil::array(diagnostics, "verified_epoch_ends")?;
    if diagnostics.str_field("fixture_epoch_one_tail")?
        != Digest::of_json(object(&proof, "events")?).hex()
        || record(pause, closed, Some(witness))? != proof
        || !ends.iter().any(|end| {
            end.int_field("epoch") == Ok(1)
                && end.uint_field("sequence") == Ok(through.sequence)
                && end.str_field("event_id") == Ok(through.event_id.hex().as_str())
        })
    {
        return Err(mismatch());
    }
    Ok(proof)
}

pub(super) fn check(rt: &Runtime, pause: &Json) -> Result<()> {
    let version = rt
        .restore
        .diagnostics
        .as_ref()
        .and_then(|d| d.get("paper_settlement_witness"))
        .and_then(|w| field(w, "schema"));
    let debit = version == Some("myrmeon-paper-settlement/6");
    let sibling = debit || version == Some("myrmeon-paper-settlement/5");
    let confirmed = sibling || version == Some("myrmeon-paper-settlement/4");
    let multi = confirmed || version == Some("myrmeon-paper-settlement/3");
    if debit != first_fee()?
        || sibling != interleaved()
        || confirmed != confirms_fee()
        || multi != partial()
        || (multi && !matches!(ROLE.get(), Some(Role::Resume(_))))
    {
        return Err(mismatch());
    }
    if debit {
        let diagnostics = rt.restore.diagnostics.as_ref().ok_or_else(mismatch)?;
        let witness = object(diagnostics, "paper_settlement_witness")?;
        if rt.core().has_unresolved_settlement()
            || witness.str_field("settled_ledger_digest")?
                != crate::recovery::paper_settlement::ledger(rt.core())
        {
            return Err(mismatch());
        }
    }
    if let Some(Role::Resume(pin)) = ROLE.get() {
        validate(rt, pause, *pin).map_err(|_| mismatch())?;
    }
    Ok(())
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
static SNAPSHOT_ACCOUNT: OnceLock<Digest> = OnceLock::new();

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
fn snapshot_account(barrier: &Json) -> Result<Digest> {
    if barrier.str_field("type")? != "MANAGED_WORKER_CATCH_UP"
        || barrier.get("worker_input_cursor").is_some()
        || barrier.get("paused_observations").is_some()
        || !barrier.bool_field("require_verified_checkpoint")?
    {
        return Err(mismatch());
    }
    let account = object(barrier, "paused_account")?;
    crate::worker::parse_paused_account(account)?;
    Ok(Digest::of_json(account))
}

pub(super) fn sent(_barrier: &Json) -> Result<()> {
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if observer::snapshot_selected() {
        SNAPSHOT_ACCOUNT
            .set(snapshot_account(_barrier)?)
            .map_err(|_| mismatch())?;
    }
    if matches!(ROLE.get(), Some(Role::Resume(_))) && REFRESHES.fetch_add(1, Ordering::SeqCst) != 0
    {
        return Err(mismatch());
    }
    Ok(())
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[test]
fn paused_snapshot_barrier_requires_one_unnumbered_account_without_observations() {
    let account = Json::parse(r#"{"base_free":"1","position":"1","projected_position":"1","cash_free":"198.899","economic_revision":25}"#).unwrap();
    let frame = protocol::message("MANAGED_WORKER_CATCH_UP")
        .set("paused_account", account.clone())
        .set("require_verified_checkpoint", Json::Bool(true));
    assert_eq!(snapshot_account(&frame).unwrap(), Digest::of_json(&account));
    for (key, value) in [
        ("paused_observations", Json::object()),
        ("worker_input_cursor", Json::int(1)),
        ("paused_account", account.set("position", Json::str("0"))),
        ("require_verified_checkpoint", Json::Bool(false)),
        ("type", Json::str("STRATEGY_EVENT")),
    ] {
        assert!(snapshot_account(&frame.clone().set(key, value)).is_err());
    }
}

pub(super) fn confirmed(rt: &Runtime, id: &StrategyId) -> Result<()> {
    let Some(Role::Resume(pin)) = ROLE.get() else {
        return Ok(());
    };
    let manager = rt.lifecycle.as_ref().ok_or_else(mismatch)?;
    let row = manager.row(id.as_str()).ok_or_else(mismatch)?;
    let pause = object(row, "pause")?;
    check(rt, pause)?;
    let verified = object(row, "resume_verified")?;
    let path = manager
        .worker_state_root(id.as_str())
        .ok_or_else(mismatch)?
        .join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let bytes = std::fs::read(path).map_err(|_| mismatch())?;
    if Digest::of(&bytes).hex() != verified.str_field("file_digest")? {
        return Err(mismatch());
    }
    let state = crate::worker_checkpoint::decode(bytes, id.as_str())?
        .0
        .ok_or_else(mismatch)?;
    let resume = object(&state, "resume")?;
    let count = REFRESHES.load(Ordering::SeqCst);
    if count != 1
        || jsonutil::load(&manager.path)? != manager.store
        || !rt.stopped
        || !rt.gateway.is_stopped()
        || rt.send_control != "AWAITING_SEND_GRANT"
        || state.get("account") != verified.get("account")
        || state.get("checkpoint_generation") != verified.get("checkpoint_generation")
        || resume.get("owner_session") != verified.get("worker_session")
        || resume.get("input_cursor") != pause.get("input_cursor")
        || resume.get("accepted_cursor") != pause.get("accepted_cursor")
        || resume.bool_field("clean_close")?
        || verified.uint_field::<u64>("prefix")? != rt.journal.durable_prefix()
        || verified.str_field("event_id")? != rt.journal.durable_digest().hex()
    {
        return Err(mismatch());
    }
    let session = verified.uint_field::<u64>("worker_session")?;
    {
        let supervisor = durable_supervisor_for_session(rt, session).ok_or_else(mismatch)?;
        let supervisor = supervisor.lock().map_err(|_| mismatch())?;
        if supervisor.delivery.is_some()
            || supervisor.paused_account.is_none()
            || supervisor.verified_generation != state.uint_field::<u64>("checkpoint_generation")?
            || !matches!(
                supervisor.catch_up,
                Some(CatchUpCheckpoint::Reported { .. })
            )
        {
            return Err(mismatch());
        }
    }
    let report = Json::object()
        .set("closure_digest", Json::str(pin.hex()))
        .set("pause_seal", object(pause, "seal")?.clone())
        .set("verified", verified.clone())
        .set("snapshot_count", Json::int(count as i64));
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let report = observer::verify_file(&state, verified, report)?;
    #[cfg(all(
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let report = if observer::snapshot_selected() {
        let account = SNAPSHOT_ACCOUNT.get().ok_or_else(mismatch)?;
        if *account != Digest::of_json(object(&state, "account")?) {
            return Err(mismatch());
        }
        report.set("snapshot_account_digest", Json::str(account.hex()))
    } else {
        report
    };
    store("overlap-verified.json", &report)?;
    if Path::new("fixture-overlap-cut").is_file() {
        let pid = manager.children.get(id.as_str()).ok_or_else(mismatch)?.id();
        store(
            "overlap-cut.json",
            &Json::object()
                .set("worker_pid", Json::int(pid as i64))
                .set("worker_session", Json::int(session as i64))
                .set(
                    "checkpoint_generation",
                    object(&state, "checkpoint_generation")?.clone(),
                )
                .set("ack_pending", Json::Bool(true)),
        )?;
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if Path::new("fixture-overlap-continue").is_file() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        return Err(mismatch());
    }
    Ok(())
}
