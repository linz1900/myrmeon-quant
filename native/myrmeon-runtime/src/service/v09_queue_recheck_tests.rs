//! Round-3 V09: a *queued* order must be revalidated against the state that is
//! current at the actual writer's final pre-write fence.
//!
//! The production writer is paused at its own observable `BeforeFirstWrite`
//! barrier (after the bounded queue accepted the order and the one-shot claim
//! ran, but before the final `authority_blocker`/`Fence::order` re-check). While
//! it is paused, the Service changes the state the writer must observe:
//!
//!   (a) the Core+Gateway authorization generation advances;
//!   (b) a same-generation account observation reports a new local shortage of
//!       asset A, pushed through `protection::tick` -> `GatewayWriter::set_risk_fence`;
//!
//! The writer is then released and its own facts decide the outcome. No test
//! calls `Fence::order` to decide anything: the fence is only built by the real
//! `protection::tick`/`refresh_resource` path (or, for the witness probe, read
//! by `protection::final_write_ready`, the same function gate-consistency
//! evidence uses). The independent peer is a recording `VenueTransport`: the
//! first-byte callback is counted separately from message preparation, so
//! "zero write" means the transport never reached `first()` for that order.
//!
//! Everything here uses isolated in-memory fixtures only: no sockets, no
//! credentials and no real accounts.

#![cfg(feature = "capital-controlled-fixtures")]

#[path = "rc4_controls.rs"]
mod rc4_controls;

#[path = "rc4_books.rs"]
mod rc4_books;

use super::*;
use crate::gateway::{
    GatewayEvent, NotSentReason, SubmitAttemptOutcome, WriterBarrier, WriterBarrierPoint,
};
use myrmeon_core::event::TransportKind;
use myrmeon_core::ids::LogicalOrderId;
use std::sync::atomic::{AtomicUsize, Ordering};

const NO: &str = "NO";
const OWNER: &str = "desk-tickets";

// ---------------------------------------------------------------------------------------
// Observable writer barrier: pauses BEFORE the final pre-write revalidation.
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct BoundaryState {
    armed: bool,
    entered: usize,
    released: bool,
}

struct BoundaryBarrier {
    state: Mutex<BoundaryState>,
    cv: Condvar,
}

impl BoundaryBarrier {
    fn armed() -> Arc<BoundaryBarrier> {
        Arc::new(BoundaryBarrier {
            state: Mutex::new(BoundaryState {
                armed: true,
                entered: 0,
                released: false,
            }),
            cv: Condvar::new(),
        })
    }

    /// Prepare the next observed pause; a previous release is forgotten.
    fn arm(&self) {
        let mut state = self.state.lock().unwrap();
        state.armed = true;
        state.entered = 0;
        state.released = false;
    }

    /// Wait (bounded) until `expected` writer threads are parked at the boundary.
    fn wait_entered(&self, expected: usize, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        while state.entered < expected {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = self.cv.wait_timeout(state, remaining).unwrap();
            state = next;
        }
        true
    }

    /// Let every parked writer continue and stop intercepting later writes.
    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.armed = false;
        state.released = true;
        self.cv.notify_all();
    }

    fn entered(&self) -> usize {
        self.state.lock().unwrap().entered
    }
}

impl WriterBarrier for BoundaryBarrier {
    fn reached(&self, point: WriterBarrierPoint, _order: &ApprovedOrderRef) {
        if point != WriterBarrierPoint::BeforeFirstWrite {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if !state.armed {
            return;
        }
        state.entered += 1;
        self.cv.notify_all();
        while state.armed && !state.released {
            state = self.cv.wait(state).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------------------
// Independent recording peer. `send_order` is invoked (message prepared) before the
// final gate; only the `first` callback is the first positive wire write.
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct ProbeVenue {
    send_calls: AtomicUsize,
    first_bytes: AtomicUsize,
    writes: Mutex<Vec<Json>>,
    fail_after_prefix: AtomicUsize,
    cancel_first_bytes: AtomicUsize,
    cancels: Mutex<Vec<String>>,
}

impl ProbeVenue {
    fn send_calls(&self) -> usize {
        self.send_calls.load(Ordering::SeqCst)
    }
    fn first_bytes(&self) -> usize {
        self.first_bytes.load(Ordering::SeqCst)
    }
    fn write_ids(&self) -> Vec<String> {
        self.writes
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.str_field("logical_order_id").unwrap_or("").to_owned())
            .collect()
    }
    fn fail_next_write_after_prefix(&self) {
        self.fail_after_prefix.store(1, Ordering::SeqCst);
    }
    fn cancel_first_bytes(&self) -> usize {
        self.cancel_first_bytes.load(Ordering::SeqCst)
    }
    fn cancel_targets(&self) -> Vec<String> {
        self.cancels.lock().unwrap().clone()
    }
}

impl VenueTransport for ProbeVenue {
    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        self.send_calls.fetch_add(1, Ordering::SeqCst);
        // This closure is the only first-byte point; a denial from the writer's
        // final recheck returns before it runs.
        first(&mut || {
            self.first_bytes.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        })?;
        if self
            .fail_after_prefix
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            // The peer saw one prefix byte and then the connection failed: the
            // writer can only report PossiblySent, never ProvenNotSent.
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "v09 scripted ambiguous prefix",
            ));
        }
        self.writes.lock().unwrap().push(message.clone());
        Ok(())
    }

    fn send_cancel(
        &self,
        intent: &CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || {
            self.cancel_first_bytes.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        })?;
        self.cancels
            .lock()
            .unwrap()
            .push(intent.target().logical_order_id.hex());
        Ok(())
    }

    fn endpoint(&self) -> String {
        "probe://v09-peer".into()
    }
}

// ---------------------------------------------------------------------------------------
// Small assertions / evidence helpers
// ---------------------------------------------------------------------------------------

fn wire_reason(digest: Digest) -> Json {
    for reason in [
        NotSentReason::StopClosed,
        NotSentReason::RiskRestricted,
        NotSentReason::StaleAuthGeneration,
        NotSentReason::DeadlineExpired,
        NotSentReason::StrategyAuthorizationExpired,
        NotSentReason::RateLimited,
        NotSentReason::DecisionIdentityConflict,
        NotSentReason::DuplicateClaim,
    ] {
        if digest == reason.wire_digest() {
            return Json::str(reason.as_str());
        }
    }
    Json::Null
}

fn facts_json(facts: &[TransportFact]) -> Json {
    Json::array(
        facts
            .iter()
            .map(|fact| {
                Json::object()
                    .set("writer_sequence", Json::int(fact.writer_sequence as i64))
                    .set("order", Json::str(fact.logical_order_id.hex()))
                    .set("kind", Json::str(fact.kind.as_str()))
                    .set("wire_digest", Json::str(fact.wire_digest.hex()))
                    .set("wire_reason", wire_reason(fact.wire_digest))
            })
            .collect(),
    )
}

fn record_evidence(evidence: &Json) {
    let line = evidence.canonical_string();
    println!("V09_EVIDENCE {line}");
    if let Some(path) = std::env::var_os("MYRMEON_V09_EVIDENCE") {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("v09 evidence file");
        writeln!(file, "{line}").expect("v09 evidence write");
    }
}

fn funds_json(sim: &Sim, orders: &[(&str, LogicalOrderId)]) -> Json {
    let owner = StrategyId::new(OWNER).unwrap();
    let book = sim.rt.core().ledger().strategy(&owner).unwrap();
    let balance = |name: &str| {
        let asset = AssetId::new(name).unwrap();
        let b = book.assets.balance(&asset);
        Json::object()
            .set("free", Json::str(b.free.to_canonical()))
            .set("reserved", Json::str(b.reserved.to_canonical()))
            .set("settlement_due", Json::str(b.settlement_due.to_canonical()))
    };
    let mut rows = BTreeMap::new();
    for (label, id) in orders {
        let row = match sim.rt.core().order(id) {
            Some(order) => Json::object()
                .set("id", Json::str(id.hex()))
                .set("state", Json::str(order.state.as_str()))
                .set("reserved_cash", Json::str(order.reserved_cash.to_canonical()))
                .set("reserved_qty", Json::str(order.reserved_qty.to_canonical()))
                .set("handed_off", Json::Bool(order.handed_off))
                .set("writer_started", Json::Bool(order.writer_started))
                .set("auth_generation", Json::int(order.auth_generation as i64)),
            None => Json::Null,
        };
        rows.insert((*label).to_owned(), row);
    }
    Json::object()
        .set(
            "strategy",
            Json::object()
                .set("owner", Json::str(OWNER))
                .set("pUSD", balance("pUSD"))
                .set("CLAIM", balance(CLAIM))
                .set("NO", balance(NO)),
        )
        .set("orders", Json::Object(rows))
}

// ---------------------------------------------------------------------------------------
// Runtime fixture / observation / gateway helpers
// ---------------------------------------------------------------------------------------

/// One managed-personal, account-watch-enabled Runtime whose real EconomicCore,
/// protection watcher and GatewayWriter are all production objects. Only the
/// adapter read is scripted (via `CutRead`) and the writer barrier is the
/// explicit verification hook.
fn v09_fixture(with_no: bool) -> Sim {
    priced_fixture(with_no, true)
}

fn priced_fixture(with_no: bool, band: bool) -> Sim {
    let mut sim = Sim::fixture(
        false,
        Some((Cash::parse("6").unwrap(), Cash::parse("3").unwrap())),
        true,
    );
    let rt = &mut sim.rt;
    if !band {
        rt.config.limits.price_band_bps = None;
    }
    rt.config.allocations[0].0 = OWNER.into();
    rt.config.inventory[0].0 = OWNER.into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000))
            .set("valid_ms", Json::int(20000)),
    );
    rt.config.recovery = Some(Json::object());
    rt.config.capital_fixture = Some((Digest::of(b"v09-round3"), sim._scratch.0.clone()));
    rt.config.opening_book = rt.config.desktop_opening();
    if with_no {
        rt.config
            .spot_instruments
            .insert(NO.into(), (NO.into(), BTreeSet::new()));
        rt.config
            .balances
            .push((NO.into(), Cash::parse("5").unwrap()));
        rt.config.inventory.push((
            OWNER.into(),
            NO.into(),
            Cash::parse("5").unwrap(),
            Cash::parse("2").unwrap(),
        ));
    }
    assert!(rt.config.has_manual_book());
    assert!(rt.config.managed_personal_resource_scope());
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    if with_no {
        // The harness' `prepare_core` installs balances/allocations only; the
        // trusted Core route for the second outcome must be installed exactly
        // like `configured_core` does for `spot_instruments`.
        rt.core_mut()
            .install_spot_instrument(
                InstrumentId::new(NO).unwrap(),
                AssetId::new(NO).unwrap(),
            )
            .expect("install NO outcome route");
    }
    sim
}

/// Replace the fixture's silent writer with a real GatewayWriter using the
/// production queue/worker/final-recheck code plus the recording peer and the
/// observable boundary barrier. The writer starts at the Core's current
/// authorization generation and at an open lane gate.
fn install_probe_gateway(
    sim: &mut Sim,
    barrier: Arc<BoundaryBarrier>,
    probe: Arc<dyn VenueTransport>,
    workers: usize,
) -> mpsc::Receiver<GatewayEvent> {
    sim.rt.gateway.shutdown();
    let mut config = GatewayWriterConfig::new(
        "sim",
        sim.rt.config.mode,
        sim.rt.config.account.clone(),
        "memory",
    );
    config.send_workers = workers;
    config.initial_auth_generation = sim.rt.core().auth_generation();
    config.initial_stopped = false;
    let config = config
        .with_risk_domain(sim.rt.risk_domain.clone())
        .with_authorized_strategies(
            sim.rt
                .config
                .allocations
                .iter()
                .map(|(name, _, _)| name.clone()),
        )
        .with_test_barrier(barrier);
    let (tx, rx) = mpsc::channel();
    sim.rt.gateway = GatewayWriter::spawn(
        config,
        probe,
        sim.rt.authority.clone(),
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    rx
}

fn observation(
    claim: Cash,
    no: Cash,
    cash: Cash,
) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.pm_orders_observed = true;
    snapshot.balance("pUSD", cash, Cash::ZERO).unwrap();
    snapshot.balance(CLAIM, claim, Cash::ZERO).unwrap();
    snapshot.balance(NO, no, Cash::ZERO).unwrap();
    snapshot.pm_cut = Some(crate::account_watch::BalanceCut {
        wallet: "0x00000000000000000000000000000000000000aa".into(),
        chain_id: 137,
        block_number: 100,
        block_hash: format!("0x{:064x}", 100),
        claims: BTreeMap::from([
            (CLAIM.to_owned(), "123".into()),
            (NO.to_owned(), "456".into()),
        ]),
    });
    snapshot
}

fn status(sim: &Sim) -> Json {
    sim.rt.protection.status(&sim.rt)
}

fn watch_state(sim: &Sim) -> Option<String> {
    status(sim)
        .get("account_watch")
        .and_then(|w| w.str_field("state").ok())
        .map(str::to_owned)
}

fn resource_summary(sim: &Sim) -> Option<Json> {
    match status(sim).get("resource") {
        Some(Json::Null) | None => None,
        Some(value) => Some(value.clone()),
    }
}

fn resource_generation(sim: &Sim) -> Option<u64> {
    resource_summary(sim)
        .and_then(|r| r.int_field("generation").ok())
        .map(|g| g as u64)
}

fn shortage(sim: &Sim, asset: &str) -> Option<String> {
    resource_summary(sim)
        .and_then(|r| r.get("shortages").cloned())
        .and_then(|s| s.str_field(asset).ok().map(str::to_owned))
}

fn watch_matched(sim: &Sim) -> bool {
    watch_state(sim).as_deref() == Some("MATCHED") && resource_summary(sim).is_some()
}

/// Drive the real protection tick until the observable state satisfies `ready`.
/// This is the only polling loop in the test; the writer pause itself is a
/// condition-variable barrier, not a sleep.
fn tick_until(sim: &mut Sim, label: &str, mut ready: impl FnMut(&Sim) -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        protection::tick(&mut sim.rt);
        if ready(sim) {
            settle_journal(sim);
            return;
        }
        assert!(
            Instant::now() < until,
            "timed out waiting for {label}; status={}",
            status(sim).canonical_string()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Acknowledge any Journal append the service produced. Only one Append frame
/// is outstanding at a time for this fixture, mirroring `Sim::ack` callers.
fn settle_journal(sim: &mut Sim) {
    let mut rounds = 0;
    while sim.rt.journal.has_outstanding()
        && sim.rt.journal_awaiting_ack.is_some()
        && rounds < 32
    {
        sim.ack();
        rounds += 1;
    }
    assert!(!sim.rt.journal_blocked, "journal unexpectedly blocked in v09 fixture");
}

fn install_watch(sim: &mut Sim, snapshot: Snapshot) -> CutRead {
    let read = CutRead::new(snapshot);
    read.install(&mut sim.rt);
    tick_until(sim, "initial managed-personal observation", |s| {
        watch_matched(s) && resource_generation(s) == Some(1)
    });
    read
}

fn claim_order(
    sim: &mut Sim,
    slot: u32,
    instrument: &str,
    side: Side,
    qty: &str,
) -> ApprovedOrderRef {
    let order = manual_fixture_order(&mut sim.rt, slot, instrument, side, qty);
    flush_core_events(&mut sim.rt);
    settle_journal(sim);
    order
}

/// Feed the writer's own typed facts into the Service's real Core lane (the
/// same `route_transport_fact` + `flush_core_events` used by the event loop)
/// and acknowledge the Journal appends. No reservation is edited by hand.
fn route_fact(sim: &mut Sim, fact: &TransportFact) {
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    sim.rt
        .domains
        .route_transport_fact(fact, &logical, &mono)
        .unwrap_or_else(|error| {
            panic!(
                "route {} for {}: {error}",
                fact.kind.as_str(),
                fact.logical_order_id.hex()
            )
        });
    flush_core_events(&mut sim.rt);
    settle_journal(sim);
}

fn count_kind(facts: &[TransportFact], id: LogicalOrderId, kind: TransportKind) -> usize {
    facts
        .iter()
        .filter(|f| f.logical_order_id == id && f.kind == kind)
        .count()
}

/// Collect facts until the supplied predicate sees the expected dispositions.
fn collect_facts(
    rx: &mpsc::Receiver<GatewayEvent>,
    timeout: Duration,
    mut done: impl FnMut(&[TransportFact]) -> bool,
) -> Vec<TransportFact> {
    let until = Instant::now() + timeout;
    let mut facts: Vec<TransportFact> = Vec::new();
    while !done(&facts) {
        let remaining = until.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for gateway facts; got {}",
            facts_json(&facts).canonical_string()
        );
        match rx.recv_timeout(remaining) {
            Ok(GatewayEvent::Fact(fact)) => facts.push(fact),
            Ok(GatewayEvent::RefusedCancelOpen(_)) => panic!("unexpected cancellation proof"),
            Ok(GatewayEvent::TransportError(error)) => {
                panic!("unexpected gateway transport error: {error}")
            }
            Err(error) => panic!(
                "gateway fact wait: {error}; got {}",
                facts_json(&facts).canonical_string()
            ),
        }
    }
    facts
}

// ---------------------------------------------------------------------------------------
// V09 (a): queued order crosses an auth-generation change at the final write fence
// ---------------------------------------------------------------------------------------

#[test]
fn v09_queued_old_generation_is_fenced_and_new_generation_control_reaches_peer() {
    let mut sim = v09_fixture(false);
    let barrier = BoundaryBarrier::armed();
    let probe = Arc::new(ProbeVenue::default());
    let facts_rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
    let read = install_watch(
        &mut sim,
        observation(
            Cash::parse("6").unwrap(),
            Cash::parse("5").unwrap(),
            Cash::parse("10000").unwrap(),
        ),
    );
    assert_eq!(sim.rt.core().auth_generation(), 1);

    // Real enqueue of an order approved under generation 1.
    let old = claim_order(&mut sim, 0, CLAIM, Side::Buy, "10");
    assert_eq!(old.auth_generation, 1);
    assert!(sim.rt.gateway.submit(old.clone(), 0));
    assert!(barrier.wait_entered(1, Duration::from_secs(5)));
    assert_eq!(barrier.entered(), 1);
    assert_eq!(sim.rt.gateway.claimed_count(), 1);
    assert_eq!(sim.rt.gateway.send_started_count(), 0);
    assert_eq!(probe.first_bytes(), 0);
    assert!(probe.write_ids().is_empty());
    let claimed_at_pause = sim.rt.gateway.claimed_count();

    // Generation change while the writer is parked before its final recheck.
    let domain = sim.rt.risk_domain.clone();
    let (before, after) = {
        let core = sim.rt.domains.core_mut(&domain).unwrap();
        let before = core.auth_generation();
        let after = publish_auth_generation_bump(core, &sim.rt.gateway);
        (before, after)
    };
    assert_eq!((before, after), (1, 2));
    assert_eq!(sim.rt.core().auth_generation(), 2);
    assert_eq!(sim.rt.gateway.auth_generation(), 2);
    let generation_before_release = sim.rt.gateway.auth_generation();

    barrier.release();
    let old_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, old.logical_order_id, TransportKind::ProvenNotSent) == 1
    });
    assert_eq!(old_facts.len(), 1);
    assert_eq!(old_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(
        old_facts[0].wire_digest,
        NotSentReason::StaleAuthGeneration.wire_digest(),
        "old-generation order must be fenced by the final auth-generation recheck"
    );
    // Zero first byte / POST for the old-generation order.
    assert_eq!(probe.first_bytes(), 0);
    assert!(probe.write_ids().is_empty());
    assert_eq!(sim.rt.gateway.send_started_count(), 0);

    // Prove-not-sent releases exactly its own reserve in the real Core.
    route_fact(&mut sim, &old_facts[0]);
    let old_after = sim.rt.core().order(&old.logical_order_id).unwrap();
    assert_eq!(old_after.state.as_str(), "PROVEN_NOT_SENT");
    assert!(old_after.reserved_cash.is_zero());
    assert!(old_after.reserved_qty.is_zero());
    let free_after_release = sim.rt.core().ledger().strategy(
        &StrategyId::new(OWNER).unwrap(),
    ).unwrap().assets.balance(&AssetId::new("pUSD").unwrap()).free;

    // A new-generation order is only writable after a fresh observation binds
    // generation 2 to the managed-personal fence (fail-closed until then).
    read.publish(observation(
        Cash::parse("6").unwrap(),
        Cash::parse("5").unwrap(),
        Cash::parse("10000").unwrap(),
    ));
    protection::registered_pair(&mut sim.rt);
    tick_until(&mut sim, "generation-2 observation", |s| {
        watch_matched(s) && resource_generation(s) == Some(2)
    });
    let control = claim_order(&mut sim, 1, CLAIM, Side::Buy, "10");
    assert_eq!(control.auth_generation, 2);
    let probe_now = sim.rt.authority.now().ticks_ns;
    assert!(
        protection::final_write_ready(&sim.rt, &control, probe_now),
        "new-generation control must pass the exact final-write fence"
    );
    assert!(sim.rt.gateway.submit(control.clone(), 0));
    let control_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, control.logical_order_id, TransportKind::WriterStarted) == 1
            && count_kind(facts, control.logical_order_id, TransportKind::HandedOff) == 1
    });
    assert_eq!(control_facts.len(), 2);
    assert_eq!(probe.first_bytes(), 1, "only the new-generation control reaches the peer");
    assert_eq!(probe.write_ids(), vec![control.logical_order_id.hex()]);
    assert_eq!(probe.send_calls(), 2, "old order was prepared, only control wrote");
    assert_eq!(sim.rt.gateway.send_started_count(), 1);
    for fact in &control_facts {
        route_fact(&mut sim, fact);
    }
    let control_after = sim.rt.core().order(&control.logical_order_id).unwrap();
    assert_eq!(control_after.state.as_str(), "SENT");
    assert!(control_after.handed_off);
    assert!(control_after.reserved_cash.is_positive());
    assert_eq!(control_after.auth_generation, 2);

    record_evidence(
        &Json::object()
            .set("scenario", Json::str("v09_generation_change_queued_final_recheck"))
            .set(
                "enqueue",
                Json::object()
                    .set("order", Json::str(old.logical_order_id.hex()))
                    .set("submit_outcome", Json::str("PENDING_HANDOFF"))
                    .set("barrier_point", Json::str("BEFORE_FIRST_WRITE"))
                    .set("barrier_entered", Json::int(barrier.entered() as i64))
                    .set("claimed_at_pause", Json::int(claimed_at_pause as i64)),
            )
            .set(
                "generation_change",
                Json::object()
                    .set("before", Json::int(before as i64))
                    .set("after", Json::int(after as i64))
                    .set("core", Json::int(sim.rt.core().auth_generation() as i64))
                    .set("gateway_at_release", Json::int(generation_before_release as i64)),
            )
            .set(
                "pre_write_check",
                Json::object()
                    .set("old_final_write_ready_after_fresh_observation", Json::Bool(protection::final_write_ready(&sim.rt, &old, probe_now)))
                    .set("control_final_write_ready", Json::Bool(true))
                    .set("resource_generation", Json::int(resource_generation(&sim).unwrap_or(0) as i64)),
            )
            .set("write_facts", facts_json(&old_facts).as_array().map(|old_rows| {
                let mut rows = old_rows.clone();
                if let Some(extra) = facts_json(&control_facts).as_array() { rows.extend(extra.clone()); }
                Json::array(rows)
            }).unwrap_or(Json::Null))
            .set(
                "peer",
                Json::object()
                    .set("send_order_calls", Json::int(probe.send_calls() as i64))
                    .set("first_bytes", Json::int(probe.first_bytes() as i64))
                    .set("written_orders", Json::array(probe.write_ids().into_iter().map(Json::str).collect()))
                    .set("old_order_first_bytes", Json::int(0))
                    .set("control_first_bytes", Json::int(1)),
            )
            .set(
                "final_funds",
                funds_json(&sim, &[("old_generation", old.logical_order_id), ("new_generation_control", control.logical_order_id)])
                    .set("free_after_old_release_before_control", Json::str(free_after_release.to_canonical())),
            ),
    );
}

// ---------------------------------------------------------------------------------------
// V09 (b): same-generation new asset-A shortage at the final write fence
// ---------------------------------------------------------------------------------------

#[test]
fn v09_queued_asset_shortage_fences_dependent_order_but_independent_order_is_written() {
    let mut sim = v09_fixture(true);
    let barrier = BoundaryBarrier::armed();
    let probe = Arc::new(ProbeVenue::default());
    let facts_rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 2);
    let read = install_watch(
        &mut sim,
        observation(
            Cash::parse("6").unwrap(),
            Cash::parse("5").unwrap(),
            Cash::parse("10000").unwrap(),
        ),
    );

    // A needs the CLAIM token; B is another outcome and only needs NO + shared pUSD.
    let a = claim_order(&mut sim, 0, CLAIM, Side::Buy, "10");
    let b = claim_order(&mut sim, 1, NO, Side::Buy, "10");
    let before = sim.rt.authority.now().ticks_ns;
    assert!(
        protection::final_write_ready(&sim.rt, &a, before),
        "A must be admitted/ready before the injected observation"
    );
    assert!(
        protection::final_write_ready(&sim.rt, &b, before),
        "B must be admitted/ready before the injected observation"
    );
    let auth_generation = sim.rt.core().auth_generation();

    // Both real enqueues are parked at the final pre-write boundary.
    assert!(sim.rt.gateway.submit(a.clone(), 0));
    assert!(sim.rt.gateway.submit(b.clone(), 0));
    assert!(barrier.wait_entered(2, Duration::from_secs(5)));
    assert_eq!(barrier.entered(), 2);
    let claimed_at_pause = sim.rt.gateway.claimed_count();
    assert_eq!(claimed_at_pause, 2);
    assert_eq!(sim.rt.gateway.send_started_count(), 0);
    assert_eq!(probe.first_bytes(), 0);

    // Same-generation observation: venue now reports only 4 CLAIM vs 6 owned.
    // The same real watch -> Fence -> Gateway push path as production tick.
    read.publish(observation(
        Cash::parse("4").unwrap(),
        Cash::parse("5").unwrap(),
        Cash::parse("10000").unwrap(),
    ));
    // Do NOT use `registered_pair` (it sets valid_until=0 and would bump the
    // lane risk epoch, closing every strategy grant). Wait for the existing
    // watch schedule / admission-requested recheck, exactly like production:
    // only the per-order `Fence::order` decision may change.
    tick_until(&mut sim, "CLAIM shortage observation", |s| {
        watch_matched(s)
            && resource_generation(s) == Some(auth_generation)
            && shortage(s, CLAIM).as_deref() == Some("2")
    });
    assert_eq!(sim.rt.core().auth_generation(), auth_generation, "shortage is same-generation");
    assert_eq!(shortage(&sim, CLAIM).as_deref(), Some("2"));
    assert_eq!(shortage(&sim, "pUSD"), None);
    assert_eq!(shortage(&sim, NO), None);

    // The exact Service fence probe and the GatewayWriter both see the new state
    // before the barrier is released.
    let probe_now = sim.rt.authority.now().ticks_ns;
    assert!(
        !protection::final_write_ready(&sim.rt, &a, probe_now),
        "A-related order must be refused by the final pre-write fence"
    );
    assert!(
        protection::final_write_ready(&sim.rt, &b, probe_now),
        "independent B must remain writable under asset-local gap"
    );

    barrier.release();
    let facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, a.logical_order_id, TransportKind::ProvenNotSent) == 1
            && count_kind(facts, b.logical_order_id, TransportKind::WriterStarted) == 1
            && count_kind(facts, b.logical_order_id, TransportKind::HandedOff) == 1
    });
    assert_eq!(facts.len(), 3);
    let a_fact = facts
        .iter()
        .find(|f| f.logical_order_id == a.logical_order_id)
        .unwrap();
    assert_eq!(a_fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(
        a_fact.wire_digest,
        NotSentReason::RiskRestricted.wire_digest(),
        "localized resource gap is a risk restriction at the final fence"
    );
    // Exactly one order wrote, and it is the independent B.
    assert_eq!(probe.first_bytes(), 1);
    assert_eq!(probe.write_ids(), vec![b.logical_order_id.hex()]);
    assert_eq!(sim.rt.gateway.send_started_count(), 1);
    assert_eq!(sim.rt.gateway.sent_count(), 1);

    for fact in &facts {
        route_fact(&mut sim, fact);
    }
    let a_after = sim.rt.core().order(&a.logical_order_id).unwrap();
    assert_eq!(a_after.state.as_str(), "PROVEN_NOT_SENT");
    assert!(a_after.reserved_cash.is_zero());
    let b_after = sim.rt.core().order(&b.logical_order_id).unwrap();
    assert_eq!(b_after.state.as_str(), "SENT");
    assert!(b_after.handed_off);
    assert!(b_after.reserved_cash.is_positive());

    let evidence = Json::object()
        .set("scenario", Json::str("v09_same_generation_asset_shortage_queued_final_recheck"))
        .set(
            "enqueue",
            Json::object()
                .set("a_order", Json::str(a.logical_order_id.hex()))
                .set("b_order", Json::str(b.logical_order_id.hex()))
                .set("submit_outcomes", Json::str("PENDING_HANDOFF,PENDING_HANDOFF"))
                .set("barrier_point", Json::str("BEFORE_FIRST_WRITE"))
                .set("barrier_entered", Json::int(barrier.entered() as i64))
                .set("claimed_at_pause", Json::int(claimed_at_pause as i64)),
        )
        .set(
            "observation",
            Json::object()
                .set("auth_generation_before", Json::int(auth_generation as i64))
                .set("auth_generation_after", Json::int(sim.rt.core().auth_generation() as i64))
                .set("resource_generation", Json::int(resource_generation(&sim).unwrap_or(0) as i64))
                .set("claim_shortage", Json::str(shortage(&sim, CLAIM).unwrap_or_default()))
                .set("pusd_shortage", Json::Null)
                .set("inventory_quote", Json::str("pUSD"))
                .set("inventory_base_a", Json::str(CLAIM))
                .set("inventory_base_b", Json::str(NO)),
        )
        .set(
            "pre_write_check",
            Json::object()
                .set("a_final_write_ready", Json::Bool(protection::final_write_ready(&sim.rt, &a, probe_now)))
                .set("b_final_write_ready", Json::Bool(protection::final_write_ready(&sim.rt, &b, probe_now)))
                .set("checked_before_release", Json::Bool(true)),
        )
        .set("write_facts", facts_json(&facts))
        .set(
            "peer",
            Json::object()
                .set("first_bytes", Json::int(probe.first_bytes() as i64))
                .set("written_orders", Json::array(probe.write_ids().into_iter().map(Json::str).collect()))
                .set("a_first_bytes", Json::int(0))
                .set("b_first_bytes", Json::int(1)),
        )
        .set(
            "final_funds",
            funds_json(&sim, &[("a_dependent", a.logical_order_id), ("b_independent", b.logical_order_id)]),
        );

    // ---- shared cash invalid: independent B2 (NO + pUSD) cannot bypass ----
    barrier.arm();
    let b2 = claim_order(&mut sim, 2, NO, Side::Buy, "10");
    assert!(protection::final_write_ready(
        &sim.rt,
        &b2,
        sim.rt.authority.now().ticks_ns
    ));
    assert!(sim.rt.gateway.submit(b2.clone(), 0));
    assert!(barrier.wait_entered(1, Duration::from_secs(5)));
    let first_bytes_before_cash = probe.first_bytes();
    assert_eq!(first_bytes_before_cash, 1);

    // Same generation, same asset A gap, AND the shared quote is now short:
    // owned pUSD = 5,000 (allocation) vs observed total 4,995.
    read.publish(observation(
        Cash::parse("4").unwrap(),
        Cash::parse("5").unwrap(),
        Cash::parse("4995").unwrap(),
    ));
    // Same-generation recheck observation; again no grant epoch bump.
    tick_until(&mut sim, "shared-cash shortage observation", |s| {
        watch_matched(s)
            && resource_generation(s) == Some(auth_generation)
            && shortage(s, "pUSD").as_deref() == Some("5")
            && shortage(s, CLAIM).as_deref() == Some("2")
    });
    let cash_probe_now = sim.rt.authority.now().ticks_ns;
    assert!(
        !protection::final_write_ready(&sim.rt, &b2, cash_probe_now),
        "B2 cannot bypass the final fence when the shared quote is short"
    );
    assert_eq!(shortage(&sim, "pUSD").as_deref(), Some("5"));
    barrier.release();
    let b2_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, b2.logical_order_id, TransportKind::ProvenNotSent) == 1
    });
    assert_eq!(b2_facts.len(), 1);
    assert_eq!(b2_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(b2_facts[0].wire_digest, NotSentReason::RiskRestricted.wire_digest());
    assert_eq!(probe.first_bytes(), first_bytes_before_cash, "B2 wrote nothing");
    assert_eq!(probe.write_ids(), vec![b.logical_order_id.hex()]);
    for fact in &b2_facts {
        route_fact(&mut sim, fact);
    }
    let b2_after = sim.rt.core().order(&b2.logical_order_id).unwrap();
    assert_eq!(b2_after.state.as_str(), "PROVEN_NOT_SENT");
    assert!(b2_after.reserved_cash.is_zero());

    let evidence = evidence
        .set(
            "shared_cash_invalid",
            Json::object()
                .set("order", Json::str(b2.logical_order_id.hex()))
                .set("order_instrument", Json::str(NO))
                .set("pusd_shortage", Json::str("5"))
                .set("claim_shortage", Json::str("2"))
                .set("b2_final_write_ready", Json::Bool(false))
                .set("b2_first_bytes", Json::int(0))
                .set("facts", facts_json(&b2_facts))
                .set(
                    "final_funds",
                    funds_json(
                        &sim,
                        &[
                            ("a_dependent", a.logical_order_id),
                            ("b_independent", b.logical_order_id),
                            ("b2_shared_cash", b2.logical_order_id),
                        ],
                    ),
                ),
        );
    record_evidence(&evidence);
}

// ---------------------------------------------------------------------------------------
// V09 (c): STOP / cancel semantics and ambiguous-delivery liability stay intact
// ---------------------------------------------------------------------------------------

fn accepted_venue_report(sim: &mut Sim, order: &ApprovedOrderRef) -> VenueReport {
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    VenueReport {
        claim_position: None,
        kind: VenueReportKind::Accepted,
        venue: order.venue.clone(),
        account: myrmeon_core::ids::AccountId::new(&sim.rt.config.account).unwrap(),
        instrument: order.instrument.clone(),
        venue_order_id: "sim-gtc".into(),
        client_order_id: order.client_order_id.as_str().into(),
        native_trade_id: None,
        qty: Qty::ZERO,
        price: order.price,
        gross_quote: None,
        fee: Cash::ZERO,
        fee_asset: AssetId::new(&sim.rt.config.quote).unwrap(),
        time: logical,
        provenance: "sim".into(),
    }
}

/// A queued and then accepted order was resting at the venue. A same-generation
/// local gap must not block its cancellation; an ambiguous prefix failure must
/// keep the reservation and query state; STOP must still fence a queued order
/// at the final pre-write check with `stop-closed` and release only its reserve.
#[test]
fn v09_stop_cancel_and_ambiguous_reserve_semantics_are_preserved() {
    let mut sim = v09_fixture(true);
    let barrier = BoundaryBarrier::armed();
    barrier.release(); // setup/resting writes pass; re-armed only for the STOP phase
    let probe = Arc::new(ProbeVenue::default());
    let facts_rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
    let read = install_watch(
        &mut sim,
        observation(
            Cash::parse("6").unwrap(),
            Cash::parse("5").unwrap(),
            Cash::parse("10000").unwrap(),
        ),
    );
    let owner = StrategyId::new(OWNER).unwrap();

    // 1. A real writer send, then a real venue acceptance so the order rests.
    let b = claim_order(&mut sim, 0, CLAIM, Side::Buy, "10");
    assert!(sim.rt.gateway.submit(b.clone(), 0));
    let b_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, b.logical_order_id, TransportKind::WriterStarted) == 1
            && count_kind(facts, b.logical_order_id, TransportKind::HandedOff) == 1
    });
    for fact in &b_facts {
        route_fact(&mut sim, fact);
    }
    assert_eq!(sim.rt.core().order(&b.logical_order_id).unwrap().state.as_str(), "SENT");
    let report = accepted_venue_report(&mut sim, &b);
    let domain = sim.rt.risk_domain.clone();
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    sim.rt
        .domains
        .apply_report(&domain, &report, &logical, &mono)
        .unwrap();
    flush_core_events(&mut sim.rt);
    settle_journal(&mut sim);
    {
        let accepted = sim.rt.core().order(&b.logical_order_id).unwrap();
        assert!(accepted.is_open());
        assert_eq!(accepted.venue_order_id.as_deref(), Some("sim-gtc"));
        assert!(accepted.reserved_cash.is_positive());
    }
    let first_bytes_after_b = probe.first_bytes();

    // 2. Ambiguous write while the account/resource evidence is still healthy.
    //    One prefix byte reaches the peer, then the connection fails: the writer
    //    can only emit WRITER_STARTED + POSSIBLY_SENT.
    let e = claim_order(&mut sim, 1, CLAIM, Side::Buy, "10");
    assert!(protection::final_write_ready(
        &sim.rt,
        &e,
        sim.rt.authority.now().ticks_ns
    ));
    probe.fail_next_write_after_prefix();
    assert!(sim.rt.gateway.submit(e.clone(), 0));
    let e_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, e.logical_order_id, TransportKind::WriterStarted) == 1
            && count_kind(facts, e.logical_order_id, TransportKind::PossiblySent) == 1
    });
    assert_eq!(e_facts.len(), 2);
    assert_eq!(probe.first_bytes(), first_bytes_after_b + 1);
    assert_eq!(probe.write_ids(), vec![b.logical_order_id.hex()]);
    for fact in &e_facts {
        route_fact(&mut sim, fact);
    }
    {
        let unknown = sim.rt.core().order(&e.logical_order_id).unwrap();
        assert_eq!(unknown.state.as_str(), "UNKNOWN");
        assert!(unknown.writer_started && !unknown.handed_off);
        assert!(
            unknown.reserved_cash.is_positive(),
            "ambiguous prefix must keep the liability and query obligation"
        );
    }
    let first_bytes_before_cancel = probe.first_bytes();

    // 3. Same-generation new CLAIM shortage arrives while B rests and E is UNKNOWN.
    read.publish(observation(
        Cash::parse("4").unwrap(),
        Cash::parse("5").unwrap(),
        Cash::parse("10000").unwrap(),
    ));
    tick_until(&mut sim, "shortage for cancel phase", |s| {
        watch_matched(s) && shortage(s, CLAIM).as_deref() == Some("2")
    });
    assert_eq!(sim.rt.core().auth_generation(), 1, "shortage is same-generation");
    let short_probe_now = sim.rt.authority.now().ticks_ns;
    assert!(
        !protection::final_write_ready(&sim.rt, &b, short_probe_now),
        "the resting order's asset is now short for any new write"
    );
    assert!(
        !protection::final_write_ready(&sim.rt, &e, short_probe_now),
        "the ambiguous order's asset is now short for any new write"
    );

    // 4. The operator cancellation is bound to the exact resting order identity.
    //    It must still reach the peer even though a NEW write on the same asset
    //    would now be refused by the final fence.
    let b_state = sim.rt.core().order(&b.logical_order_id).unwrap().to_state_json();
    let fingerprint = Digest::of_json(&b_state);
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    let cancel_deadline = mono.ticks_ns + 30_000_000_000;
    let (cancel_sequence, intent) = sim
        .rt
        .core_mut()
        .operator_cancel(
            &owner,
            b.logical_order_id,
            b.auth_generation,
            fingerprint,
            "v09-cancel-command",
            Digest::of(b"v09-cancel-request"),
            cancel_deadline,
            &logical,
            &mono,
        )
        .expect("operator cancel binds resting order");
    let intent = intent.expect("new cancel intent");
    flush_core_events(&mut sim.rt);
    settle_journal(&mut sim);
    assert_eq!(
        sim.rt.gateway.submit_cancel(intent, sim.rt.authority.now().ticks_ns),
        SubmitAttemptOutcome::PendingHandoff
    );
    let cancel_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, b.logical_order_id, TransportKind::CancelWriterStarted) == 1
            && count_kind(facts, b.logical_order_id, TransportKind::CancelHandedOff) == 1
    });
    assert_eq!(probe.cancel_first_bytes(), 1);
    assert_eq!(probe.cancel_targets(), vec![b.logical_order_id.hex()]);
    assert_eq!(probe.first_bytes(), first_bytes_before_cancel);
    for fact in &cancel_facts {
        route_fact(&mut sim, fact);
    }
    {
        let after_cancel = sim.rt.core().order(&b.logical_order_id).unwrap();
        assert!(after_cancel.is_open());
        assert_eq!(
            after_cancel.cancel_transport,
            Some(TransportKind::CancelHandedOff),
            "cancel transport fact installed; original order/reserve untouched"
        );
        assert!(
            after_cancel.reserved_cash.is_positive(),
            "a DELETE transport does not release the original reservation"
        );
    }
    let first_bytes_before_stop = probe.first_bytes();
    let started_before_stop = sim.rt.gateway.send_started_count();

    // 5. STOP while an independent NO order is parked at the same final-write
    //    boundary, still under the CLAIM-only shortage. STOP must beat the
    //    per-asset risk decision with `stop-closed` and release only its reserve.
    barrier.arm();
    let f = claim_order(&mut sim, 2, NO, Side::Buy, "10");
    assert!(
        protection::final_write_ready(&sim.rt, &f, sim.rt.authority.now().ticks_ns),
        "independent NO order remains writable under the CLAIM-only gap"
    );
    assert!(sim.rt.gateway.submit(f.clone(), 0));
    assert!(barrier.wait_entered(1, Duration::from_secs(5)));
    sim.rt.gateway.stop();
    assert!(sim.rt.gateway.is_stopped());
    barrier.release();
    let f_facts = collect_facts(&facts_rx, Duration::from_secs(5), |facts| {
        count_kind(facts, f.logical_order_id, TransportKind::ProvenNotSent) == 1
    });
    assert_eq!(f_facts.len(), 1);
    assert_eq!(f_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(f_facts[0].wire_digest, NotSentReason::StopClosed.wire_digest());
    assert_eq!(
        probe.first_bytes(),
        first_bytes_before_stop,
        "STOP fences the parked order before any first byte"
    );
    assert_eq!(sim.rt.gateway.send_started_count(), started_before_stop);
    for fact in &f_facts {
        route_fact(&mut sim, fact);
    }
    {
        let stopped = sim.rt.core().order(&f.logical_order_id).unwrap();
        assert_eq!(stopped.state.as_str(), "PROVEN_NOT_SENT");
        assert!(stopped.reserved_cash.is_zero());
        assert!(!stopped.writer_started && !stopped.handed_off);
    }

    record_evidence(
        &Json::object()
            .set("scenario", Json::str("v09_stop_cancel_ambiguous_semantics"))
            .set(
                "cancel_under_shortage",
                Json::object()
                    .set("order", Json::str(b.logical_order_id.hex()))
                    .set("claim_shortage", Json::str("2"))
                    .set("resting_final_write_ready", Json::Bool(false))
                    .set("operator_cancel_sequence", Json::int(cancel_sequence as i64))
                    .set("cancel_first_bytes", Json::int(probe.cancel_first_bytes() as i64))
                    .set("cancel_targets", Json::array(probe.cancel_targets().into_iter().map(Json::str).collect()))
                    .set("cancel_facts", facts_json(&cancel_facts))
                    .set("original_reserved_after_cancel", Json::str(sim.rt.core().order(&b.logical_order_id).unwrap().reserved_cash.to_canonical())),
            )
            .set(
                "ambiguous_prefix",
                Json::object()
                    .set("order", Json::str(e.logical_order_id.hex()))
                    .set("first_bytes_for_order", Json::int(1))
                    .set("facts", facts_json(&e_facts))
                    .set("state", Json::str(sim.rt.core().order(&e.logical_order_id).unwrap().state.as_str()))
                    .set("reserved_cash", Json::str(sim.rt.core().order(&e.logical_order_id).unwrap().reserved_cash.to_canonical()))
                    .set("handed_off", Json::Bool(sim.rt.core().order(&e.logical_order_id).unwrap().handed_off)),
            )
            .set(
                "stop_at_final_boundary",
                Json::object()
                    .set("order", Json::str(f.logical_order_id.hex()))
                    .set("order_instrument", Json::str(NO))
                    .set("barrier_entered", Json::int(barrier.entered() as i64))
                    .set("gateway_stopped", Json::Bool(true))
                    .set("first_bytes_before", Json::int(first_bytes_before_stop as i64))
                    .set("first_bytes_after", Json::int(probe.first_bytes() as i64))
                    .set("facts", facts_json(&f_facts))
                    .set("reserved_cash", Json::str(sim.rt.core().order(&f.logical_order_id).unwrap().reserved_cash.to_canonical())),
            )
            .set(
                "final_funds",
                funds_json(
                    &sim,
                    &[
                        ("b_sent_then_cancelled", b.logical_order_id),
                        ("e_ambiguous_prefix", e.logical_order_id),
                        ("f_stop_fenced", f.logical_order_id),
                    ],
                ),
            ),
    );
}


#[test]
fn t08_ambiguous_personal_write_blocks_siblings_before_and_after_service_observation() {
    for observe_first in [false, true] {
        let mut sim = v09_fixture(false);
        let barrier = BoundaryBarrier::armed();
        barrier.release();
        let probe = Arc::new(ProbeVenue::default());
        let rx = install_probe_gateway(&mut sim, barrier, probe.clone(), 1);
        let a = claim_order(&mut sim, 0, CLAIM, Side::Buy, "2");
        let b = claim_order(&mut sim, 1, CLAIM, Side::Buy, "2");
        let mut fence = crate::account_watch::Fence::default();
        fence.proof_generation = Some(a.auth_generation);
        fence.valid_until = Some(i64::MAX);
        sim.rt.gateway.set_risk_fence(fence);
        probe.fail_next_write_after_prefix();
        assert_eq!(sim.rt.gateway.submit_personal_order(a.clone(), None, 0), SubmitAttemptOutcome::PendingHandoff);
        let first = collect_facts(&rx, Duration::from_secs(3), |facts|
            facts.iter().any(|f| f.kind == TransportKind::PossiblySent));
        if observe_first {
            for fact in &first {
                route_fact(&mut sim, fact);
                sim.rt.gateway.set_capital_risk_blocked(sim.rt.core().capital_domain_uncertain());
                if fact.kind == TransportKind::PossiblySent {
                    sim.rt.gateway.record_capital_attempt_observed(fact.attempt_id);
                }
            }
            assert!(sim.rt.core().capital_domain_uncertain());
        }
        assert_eq!(sim.rt.gateway.submit_personal_order(b.clone(), None, 0), SubmitAttemptOutcome::PendingHandoff);
        let second = collect_facts(&rx, Duration::from_secs(3), |facts| !facts.is_empty());
        assert_eq!(second[0].logical_order_id, b.logical_order_id);
        assert_eq!(second[0].kind, TransportKind::ProvenNotSent);
        assert_eq!(probe.first_bytes(), 1);
    }
}

#[test]
fn fixed_limit_without_reader_obeys_price_band_and_submits_once() {
    for band in [true, false] {
        let mut sim = priced_fixture(false, band);
        let barrier = BoundaryBarrier::armed();
        let probe = Arc::new(ProbeVenue::default());
        let rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
        install_watch(&mut sim, observation(
            Cash::parse("6").unwrap(), Cash::parse("5").unwrap(), Cash::parse("10000").unwrap(),
        ));
        let rt = &mut sim.rt;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let id = "t08-no-wait";
        let terms = Json::parse(r#"{
            "schema":"myrmeon-order-request/2","request_id":"t08-no-wait",
            "account_scope":"synthetic","book":"personal","origin":"PERSONAL",
            "authorization_generation":1,"policy_version":1,"wait_policy":"NO_WAIT",
            "order":{"venue":"polymarket","product":"PREDICTION_CLAIM",
            "instrument":"synthetic-outcome","side":"BUY","order_type":"GTC",
            "quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}
        }"#).unwrap().set("deadline_ns", Json::str((logical.ticks_ns + 1_000_000_000).to_string()));
        barrier.release();
        rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, None, None));
        let request = |op: &str| Json::object()
            .set("principal", Json::str("private-operator"))
            .set("request", Json::object().set("operation", Json::str(op))
                .set("request_id", Json::str(id)).set("terms", terms.clone())
                .set("review_sha256", Json::str(Digest::of_json(&terms).hex())));
        let review = personal::dispatch(rt, &request("PREVIEW")).unwrap();
        if band {
            assert_eq!(review.str_field("reason"), Ok("EXECUTION_BOOK_SOURCE_PENDING"));
            assert!(personal::dispatch(rt, &request("SUBMIT")).is_err());
            assert_eq!(probe.first_bytes(), 0);
            continue;
        }
        assert_eq!(review.str_field("verdict"), Ok("READY"), "{review:?}");
        personal::dispatch(rt, &request("SUBMIT")).unwrap();
        sim.ack();
        personal::advance(&mut sim.rt);
        sim.ack();
        personal_gateway::release_confirmed(&mut sim.rt);
        let facts = collect_facts(&rx, Duration::from_secs(3), |facts| !facts.is_empty());
        assert_eq!(facts[0].kind, TransportKind::WriterStarted);
        personal::dispatch(&mut sim.rt, &request("SUBMIT")).unwrap();
        personal::advance(&mut sim.rt);
        personal_gateway::release_confirmed(&mut sim.rt);
        assert_eq!(probe.first_bytes(), 1);
    }
}

#[test]
fn t08_no_wait_personal_handoff_rechecks_before_first_write() {
    for case in ["clear", "stop", "absent", "deadline"] {
        let mut sim = v09_fixture(false);
        let barrier = BoundaryBarrier::armed();
        let probe = Arc::new(ProbeVenue::default());
        let rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
        install_watch(&mut sim, observation(
            Cash::parse("6").unwrap(), Cash::parse("5").unwrap(), Cash::parse("10000").unwrap(),
        ));
        let rt = &mut sim.rt;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let id = "t08-no-wait";
        let terms = Json::parse(r#"{
            "schema":"myrmeon-order-request/2","request_id":"t08-no-wait",
            "account_scope":"synthetic","book":"personal","origin":"PERSONAL",
            "authorization_generation":1,"policy_version":1,"wait_policy":"NO_WAIT",
            "order":{"venue":"polymarket","product":"PREDICTION_CLAIM",
            "instrument":"synthetic-outcome","side":"BUY","order_type":"GTC",
            "quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}
        }"#).unwrap().set("deadline_ns", Json::str((logical.ticks_ns + 1_000_000_000).to_string()));
        let proof = Json::object().set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        let owner = strategy_of(&rt.config);
        rt.core_mut().submit_personal_request(&terms, &proof, &logical, &mono).unwrap();
        let order = rt.core_mut().admit_personal_request(id, &owner, 1, Price::parse("0.5").unwrap(),
            &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
        assert!(order.deadline_mono_ns <= mono.ticks_ns + 1_000_000_000);
        personal_gateway::enqueue(rt, id, order.clone(), None).unwrap();
        flush_core_events(rt);
        personal_gateway::release_confirmed(rt);
        assert_eq!(rt.gateway.attempted_count(), 0);
        sim.ack();
        assert!(barrier.wait_entered(1, Duration::from_secs(3)), "{case}");
        let denial = match case {
            "stop" => {
                sim.rt.gateway.stop();
                Some(NotSentReason::StopClosed)
            }
            "absent" => {
                sim.rt.gateway.set_risk_fence(Default::default());
                Some(NotSentReason::RiskRestricted)
            }
            "deadline" => {
                let remaining = order.deadline_mono_ns - sim.rt.authority.now().ticks_ns;
                std::thread::sleep(Duration::from_nanos(remaining.max(0) as u64));
                Some(NotSentReason::DeadlineExpired)
            }
            _ => None,
        };
        barrier.release();
        let facts = collect_facts(&rx, Duration::from_secs(3), |facts| !facts.is_empty());
        assert_eq!(facts[0].logical_order_id, order.logical_order_id);
        if let Some(reason) = denial {
            assert_eq!(facts[0].kind, TransportKind::ProvenNotSent, "{case}");
            assert_eq!(facts[0].wire_digest, reason.wire_digest(), "{case}");
            route_fact(&mut sim, &facts[0]);
            personal_gateway::release_confirmed(&mut sim.rt);
            assert_eq!(sim.rt.core().personal_request(id).unwrap().str_field("write"), Ok("PROVEN_NOT_SENT"));
            let query = Json::object().set("operation", Json::str("ACCOUNT_ACTIVITY"))
                .set("account_id", Json::str(&sim.rt.config.account)).set("request_id", Json::str("read"));
            let page = personal::dispatch(&mut sim.rt, &command(1, query)).unwrap();
            let row = &page.get("orders").unwrap().as_array().unwrap()[0];
            assert_eq!(row.str_field("id").unwrap(), order.logical_order_id.hex());
            assert_eq!(row.str_field("_request_id"), Ok(id));
            assert_eq!(row.get("failure").unwrap().str_field("category"), Ok(reason.as_str()));
            assert_eq!(probe.first_bytes(), 0);
        } else {
            assert_eq!(facts[0].kind, TransportKind::WriterStarted);
            assert_eq!(probe.first_bytes(), 1);
        }
    }
}

#[test]
fn t08_personal_first_byte_requires_current_proof_and_clear_account_even_on_sales() {
    for side in [Side::Buy, Side::Sell] {
        for case in ["clear", "unknown", "resolved", "expired", "absent"] {
            let mut sim = v09_fixture(false);
            let barrier = BoundaryBarrier::armed();
            let probe = Arc::new(ProbeVenue::default());
            let rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
            let order = claim_order(&mut sim, 0, CLAIM, side, "2");
            let mut fence = crate::account_watch::Fence::default();
            fence.proof_generation = Some(order.auth_generation);
            fence.valid_until = Some(i64::MAX);
            sim.rt.gateway.set_risk_fence(fence.clone());
            let now = sim.rt.authority.now().ticks_ns;
            assert_eq!(sim.rt.gateway.submit_personal_order(order.clone(), None, now),
                SubmitAttemptOutcome::PendingHandoff);
            assert!(barrier.wait_entered(1, Duration::from_secs(3)));
            match case {
                "unknown" => sim.rt.gateway.set_capital_risk_blocked(true),
                "resolved" => {
                    sim.rt.gateway.set_capital_risk_blocked(true);
                    sim.rt.gateway.set_capital_risk_blocked(false);
                }
                "expired" => {
                    fence.valid_until = Some(now);
                    sim.rt.gateway.set_risk_fence(fence);
                }
                "absent" => sim.rt.gateway.set_risk_fence(Default::default()),
                _ => {}
            }
            barrier.release();
            let facts = collect_facts(&rx, Duration::from_secs(3), |facts| !facts.is_empty());
            assert_eq!(facts[0].logical_order_id, order.logical_order_id);
            if case == "clear" {
                assert_eq!(facts[0].kind, TransportKind::WriterStarted);
                assert_eq!(probe.first_bytes(), 1);
            } else {
                assert_eq!(facts[0].kind, TransportKind::ProvenNotSent, "{case} {side:?}");
                assert_eq!(facts[0].wire_digest, NotSentReason::RiskRestricted.wire_digest());
                assert_eq!(probe.first_bytes(), 0, "{case} {side:?}");
            }
        }
    }
}

#[test]
fn t26_personal_usdm_wallet_scope_is_required_until_first_byte() {
    use crate::binance::CapitalWalletEvidenceError::Contradiction;
    static EXPIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    for case in ["current", "contradiction", "expiry", "renewed", "ack-expiry", "ack-contradiction",
        "reduce-long", "reduce-short"] {
        EXPIRED.store(false, Ordering::SeqCst);
        let mut sim = Sim::product_fixture(Product::Perpetual, true, None, true);
        let rt = &mut sim.rt;
        rt.config.allocations[0].0 = OWNER.into();
        rt.config.execution_authorizations.clear();
        rt.config.execution_risk = Some(Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true))
            .set("refresh_ms", Json::int(5000)).set("valid_ms", Json::int(10000)));
        rt.config.recovery = Some(Json::object());
        rt.config.capital_fixture = Some((Digest::of(b"t26"), sim._scratch.0.clone()));
        rt.config.opening_book = rt.config.desktop_opening();
        let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
        rt.domains = domains;
        rt.risk_domain = lanes.pop().unwrap();
        let barrier = BoundaryBarrier::armed();
        let probe = Arc::new(ProbeVenue::default());
        let rx = install_probe_gateway(&mut sim, barrier.clone(), probe.clone(), 1);
        let rt = &mut sim.rt;
        observe(rt, "10000", Cash::ZERO);
        await_match(rt);
        let mut deadline = capital::WalletScopeTiming::for_lane(&rt.config).deadline();
        deadline.clock = Some(|| {
            Instant::now() + Duration::from_secs(if EXPIRED.load(Ordering::SeqCst) { 600 } else { 0 })
        });
        rt.gateway.set_usdm_scope(Some(deadline));
        rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0,
            true, Some(deadline), None, None));
        assert!(capital::personal_ready(rt));
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let id = "usdm-scope";
        let request = Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"usdm-scope","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"UNTIL_DEADLINE","order":{"venue":"binance","product":"PERP","instrument":"BTCUSDT","side":"BUY","order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"1","price":"100","fee_upper_bps":1000}}"#).unwrap()
            .set("deadline_ns", Json::str((logical.ticks_ns+30_000_000_000).to_string()));
        let reducing = case.starts_with("reduce-");
        let request = if reducing {
            let (opening, closing, held) = if case == "reduce-long" { ("BUY", "SELL", "1") }
                else { ("SELL", "BUY", "-1") };
            let terms = |key: &str, side: &str, qty: &str| request.clone().set("request_id", Json::str(key))
                .set("order", request.get("order").unwrap().clone().set("side", Json::str(side)).set("quantity", Json::str(qty)));
            let entry = terms("entry", opening, "1");
            let confirm = Json::object().set("request_id", Json::str("entry"))
                .set("terms_sha256", Json::str(Digest::of_json(&entry).hex()));
            let owner = strategy_of(&rt.config);
            rt.core_mut().submit_personal_request(&entry, &confirm, &logical, &mono).unwrap();
            let open = rt.core_mut().admit_personal_request("entry", &owner, 1, Price::parse("100").unwrap(),
                &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
            assert!(!open.perp_options.reduce_only);
            binance_fill(&mut sim, &open, "open");
            observe(&mut sim.rt, "10000", Cash::parse(held).unwrap());
            await_match(&mut sim.rt);
            let req = terms(id, closing, if case == "reduce-long" { "0.5" } else { "1" });
            assert!(!sim.rt.core().personal_reduction_available(&owner, &req, None).unwrap());
            req
        } else { request };
        let rt = &mut sim.rt;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let mut replay = myrmeon_core::core::EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
        let confirmation = Json::object().set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
        rt.core_mut().submit_personal_request(&request, &confirmation, &logical, &mono).unwrap();
        let owner = strategy_of(&rt.config);
        let order = rt.core_mut().admit_personal_request(id, &owner, 1, Price::parse("100").unwrap(),
            &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
        personal_gateway::enqueue(rt, id, order.clone(), None).unwrap();
        flush_core_events(rt);
        assert_eq!(order.perp_options.reduce_only, reducing);
        if case == "ack-expiry" {
            EXPIRED.store(true, Ordering::SeqCst);
        } else if case == "ack-contradiction" {
            capital::usd_m_wallet_scope_checked(rt, deadline, Err(Contradiction("T26")));
            capital::usd_m_wallet_scope_checked(rt, deadline, Ok(()));
        }
        let events = sim.ack_events();
        if reducing {
            replay.replay_events(&events).unwrap();
            assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
            let reopened = myrmeon_core::core::EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
            assert_eq!(reopened.personal_order_ref(id), Some(&order));
            let installed = reopened.order(&order.logical_order_id).unwrap();
            assert!(reopened.personal_reduction_available(&owner, &request, Some(installed)).unwrap());
            let mut unbounded = installed.clone();
            unbounded.reduce_only = false;
            assert!(!reopened.personal_reduction_available(&owner, &request, Some(&unbounded)).unwrap());
        }
        if case.starts_with("ack-") {
            barrier.release();
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            assert_eq!(sim.rt.core().order(&order.logical_order_id).unwrap().state,
                myrmeon_core::oms::OrderState::ProvenNotSent);
            assert_eq!(probe.first_bytes(), 0);
            continue;
        }
        assert!(barrier.wait_entered(1, Duration::from_secs(3)));
        if case == "contradiction" {
            capital::usd_m_wallet_scope_checked(&mut sim.rt, deadline, Err(Contradiction("T26")));
        } else if matches!(case, "expiry" | "renewed") {
            EXPIRED.store(true, Ordering::SeqCst);
            if case == "renewed" {
                let fresh = capital::WalletScopeTiming::for_lane(&sim.rt.config).deadline();
                capital::usd_m_wallet_scope_checked(&mut sim.rt, fresh, Ok(()));
            }
        }
        barrier.release();
        if case == "renewed" { assert!(capital::personal_ready(&sim.rt)); }
        let facts = collect_facts(&rx, Duration::from_secs(3), |facts| !facts.is_empty());
        assert_eq!(facts[0].logical_order_id, order.logical_order_id);
        if case == "current" || reducing {
            assert_eq!(facts[0].kind, TransportKind::WriterStarted);
            assert_eq!(probe.first_bytes(), 1);
            if case == "reduce-short" {
                // A completely filled order has no position left to re-prove.
                binance_fill(&mut sim, &order, "close");
                let core = sim.rt.core();
                let restored = myrmeon_core::core::EconomicCore::from_state_json(&core.to_state_json()).unwrap();
                assert_eq!(restored.semantic_digest(), core.semantic_digest());
                assert_eq!(restored.personal_order_ref(id), Some(&order));
            }
        } else {
            assert_eq!(probe.first_bytes(), 0, "{case}");
            assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
            assert_eq!(facts[0].wire_digest, NotSentReason::RiskRestricted.wire_digest());
        }
    }
}
