//! V2.1 directive §16 gateway evidence: strategy-tag STOP, non-blocking writer, background
//! fact/latency logging.
//!
//! Each test drives the real `myrmeon_runtime::gateway::GatewayWriter` against a real
//! `myrmeon_core::core::EconomicCore` (orders admitted through the actual risk/economic
//! path, transport facts installed through `install_transport_fact`, venue fills applied
//! through `apply_report`). Transports are recording/blocking mocks so "no wire bytes",
//! "wire bytes after STOP", and "slow network" are directly observable.
//!
//! Evidence JSON is written under `evidence/gateway-v2/` from the candidate workspace.

use myrmeon_core::core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DomainEvent, DomainEventType, TransportFact, TransportKind,
    VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};
use myrmeon_runtime::gateway::{
    GatewayEvent, GatewayWriter, GatewayWriterConfig, StopRejected, StopTarget, VenueTransport,
    WRITER_ID_PREFIX,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------
// Venue transports
// ---------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct RecordingVenue {
    writes: Arc<Mutex<Vec<Json>>>,
    fail_next: Arc<AtomicBool>,
}

impl RecordingVenue {
    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }

    fn fail_next_write(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }
}

impl VenueTransport for RecordingVenue {
    fn send_order(
        &self,
        message: &Json,
        first: &mut myrmeon_runtime::gateway::FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || Ok(4))?;
        self.writes.lock().unwrap().push(message.clone());
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(std::io::Error::other(
                "injected transport failure after handoff",
            ));
        }
        Ok(())
    }

    fn endpoint(&self) -> String {
        "mock://venue".into()
    }
}

#[derive(Default)]
struct BlockingVenueState {
    entered: Mutex<bool>,
    release: Mutex<bool>,
    cv: Condvar,
    writes: Mutex<Vec<Json>>,
}

/// A transport whose first write blocks until the test releases it, modelling a slow/hung
/// venue network path. The Gateway writer must never hold a business lock across this call.
#[derive(Clone, Default)]
struct BlockingVenue {
    state: Arc<BlockingVenueState>,
}

impl BlockingVenue {
    fn wait_entered(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut entered = self.state.entered.lock().unwrap();
        while !*entered {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self.state.cv.wait_timeout(entered, deadline - now).unwrap();
            entered = guard;
        }
        true
    }

    fn release(&self) {
        *self.state.release.lock().unwrap() = true;
        self.state.cv.notify_all();
    }

    fn write_count(&self) -> usize {
        self.state.writes.lock().unwrap().len()
    }
}

impl VenueTransport for BlockingVenue {
    fn send_order(
        &self,
        message: &Json,
        first: &mut myrmeon_runtime::gateway::FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || Ok(4))?;
        {
            let mut entered = self.state.entered.lock().unwrap();
            *entered = true;
            self.state.cv.notify_all();
        }
        {
            let mut release = self.state.release.lock().unwrap();
            while !*release {
                release = self.state.cv.wait(release).unwrap();
            }
        }
        self.state.writes.lock().unwrap().push(message.clone());
        Ok(())
    }

    fn endpoint(&self) -> String {
        "mock://blocked-venue".into()
    }
}

#[derive(Default)]
struct SlowLogState {
    lines: Mutex<Vec<(PathBuf, String)>>,
    entered: Mutex<bool>,
    release: Mutex<bool>,
    cv: Condvar,
}

/// Background-log sink that blocks on its first record until released: it models a slow
/// disk. The order path must keep running (facts to Core, STOP, wire writes) while the
/// logger thread is stuck.
#[derive(Clone, Default)]
struct SlowLog {
    state: Arc<SlowLogState>,
}

impl SlowLog {
    fn sink(&self, path: &Path, line: &str) {
        self.state
            .lines
            .lock()
            .unwrap()
            .push((path.to_path_buf(), line.to_string()));
        {
            let mut entered = self.state.entered.lock().unwrap();
            *entered = true;
            self.state.cv.notify_all();
        }
        let mut release = self.state.release.lock().unwrap();
        while !*release {
            release = self.state.cv.wait(release).unwrap();
        }
    }

    fn wait_entered(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut entered = self.state.entered.lock().unwrap();
        while !*entered {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self.state.cv.wait_timeout(entered, deadline - now).unwrap();
            entered = guard;
        }
        true
    }

    fn release(&self) {
        *self.state.release.lock().unwrap() = true;
        self.state.cv.notify_all();
    }

    fn line_count(&self) -> usize {
        self.state.lines.lock().unwrap().len()
    }
}

// ---------------------------------------------------------------------------------------
// Harness: real Core + real Gateway writers
// ---------------------------------------------------------------------------------------

struct Harness {
    core: EconomicCore,
    timeline: TimelineId,
    logical: LogicalTime,
    clock: AuthorityClockHandle,
    /// Two real strategy tags on the same account: A = index 0, B = index 1.
    strategies: Vec<StrategyId>,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    writers: Vec<GatewayWriter>,
    writer_names: Vec<String>,
    next_slot: u32,
    evidence_dir: PathBuf,
}

impl Harness {
    fn new(name: &str) -> Harness {
        let timeline = TimelineId::new("tl-gateway-v2").unwrap();
        let descriptor = descriptor_for(
            "dom-gw-v2",
            "risk-gw-v2",
            Mode::Paper,
            "sim",
            "v2-acct",
            "BTCUSDT",
            Product::Spot,
            &["BTC", "USDT"],
        )
        .unwrap();
        let config = EconomicCoreConfig {
            descriptor,
            base: AssetId::new("BTC").unwrap(),
            quote: AssetId::new("USDT").unwrap(),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: Cash::parse("10000").unwrap(),
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: Cash::parse("50000").unwrap(),
                max_open_orders: 128,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
            client_namespace: "gw.v2".into(),
            logical_run: LogicalRunId::new("gw-v2-run").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 60_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&AssetId::new("USDT").unwrap(), Cash::parse("100000").unwrap())
            .unwrap();
        core.install_balance(&AssetId::new("BTC").unwrap(), Cash::parse("50").unwrap())
            .unwrap();
        let mut strategies = Vec::new();
        for tag in ["gw-strategy-a", "gw-strategy-b"] {
            let strategy = StrategyId::new(tag).unwrap();
            core.allocate(
                &strategy,
                &AssetId::new("USDT").unwrap(),
                Cash::parse("30000").unwrap(),
            )
            .unwrap();
            core.allocate_inventory(
                &strategy,
                &AssetId::new("BTC").unwrap(),
                Cash::parse("1").unwrap(),
                Cash::parse("100").unwrap(),
            )
            .unwrap();
            strategies.push(strategy);
        }
        let clock = AuthorityClockHandle::new(format!("boot-gateway-v2-{name}"));
        let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .expect("crate dir")
                    .join("target")
            });
        let evidence_dir = target_dir
            .join("gateway-test-tmp")
            .join(format!("v2-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&evidence_dir).expect("test artifact dir");
        Harness {
            core,
            logical: LogicalTime::new(timeline.clone(), 1000),
            timeline,
            clock,
            strategies,
            sink,
            writers: Vec::new(),
            writer_names: Vec::new(),
            next_slot: 0,
            evidence_dir,
        }
    }

    fn writer_config(&self, name: &str) -> GatewayWriterConfig {
        let mut config = GatewayWriterConfig::new(
            format!("{WRITER_ID_PREFIX}-v2-{}-{name}", std::process::id()),
            Mode::Paper,
            "v2-acct",
            "mock://venue",
        );
        config.rate_capacity = 1000;
        config.rate_refill_per_second = 1000;
        config.initial_auth_generation = self.core.auth_generation();
        config.queue_capacity = 512;
        // No file logging by default; tests that need it set the paths explicitly.
        config
    }

    fn start_with(
        &mut self,
        config: GatewayWriterConfig,
        transport: Arc<dyn VenueTransport>,
    ) -> usize {
        let name = config.writer_id.clone();
        let sink = self.sink.clone();
        let writer = GatewayWriter::spawn(
            config,
            transport,
            self.clock.clone(),
            Box::new(move |event| {
                sink.lock().unwrap().push(event);
            }),
        );
        self.writers.push(writer);
        self.writer_names.push(name);
        self.writers.len() - 1
    }

    fn start(&mut self, name: &str, transport: Arc<dyn VenueTransport>) -> usize {
        let config = self.writer_config(name);
        self.start_with(config, transport)
    }

    fn writer(&self, index: usize) -> &GatewayWriter {
        &self.writers[index]
    }

    fn submit(&self, index: usize, order: ApprovedOrderRef) -> bool {
        self.writers[index].submit(order, self.clock.now().ticks_ns)
    }

    fn admit(&mut self, strategy_index: usize, price: &str, qty: &str) -> ApprovedOrderRef {
        let slot = self.next_slot;
        self.next_slot += 1;
        let strategy = self.strategies[strategy_index].clone();
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("gw-v2-run").unwrap(),
            scope: ScopeId::new("sim-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"gw-v2-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref("sim-BTCUSDT", slot as u64 + 1, &self.timeline).unwrap();
        let proposal = proposal_for(
            decision_key,
            trigger,
            cut,
            strategy,
            LogicalRunId::new("gw-v2-run").unwrap(),
            self.core.auth_generation(),
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side: Side::Buy,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        );
        let receipt = self
            .core
            .admit(
                &proposal,
                &self.logical,
                &self.clock.now(),
                Some(Price::parse(price).unwrap()),
            )
            .unwrap();
        assert_eq!(receipt.disposition, myrmeon_core::event::Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn wait_until(&self, timeout: Duration, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("timed out waiting for {what}");
    }

    fn wait_facts(&self, count: usize) {
        self.wait_until(Duration::from_secs(10), &format!("{count} facts"), || {
            self.facts().len() >= count
        });
    }

    fn wait_writer_facts(&self, writer_id: &str, count: usize) {
        self.wait_until(
            Duration::from_secs(10),
            &format!("{count} facts from {writer_id}"),
            || self.writer_facts(writer_id).len() >= count,
        );
    }

    fn facts(&self) -> Vec<TransportFact> {
        self.sink
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                GatewayEvent::Fact(fact) => Some(fact.clone()),
                _ => None,
            })
            .collect()
    }

    fn writer_facts(&self, writer_id: &str) -> Vec<TransportFact> {
        self.facts()
            .into_iter()
            .filter(|fact| fact.writer_id == writer_id)
            .collect()
    }

    fn order(&self, order: &ApprovedOrderRef) -> &myrmeon_core::oms::OrderEntry {
        self.core.order(&order.logical_order_id).expect("order installed")
    }

    /// Install every sunk transport fact into the Core in Service-queue order.
    fn pump(&mut self) -> Vec<DomainEvent> {
        let events = self.facts();
        for fact in &events {
            let logical = self.logical.clone();
            let mono = self.clock.now();
            self.core
                .install_transport_fact(fact, &logical, &mono)
                .expect("transport fact must install");
        }
        self.core.drain_events()
    }

    fn apply_report(&mut self, report: &VenueReport) -> Vec<DomainEvent> {
        let logical = self.logical.clone();
        let mono = self.clock.now();
        self.core
            .apply_report(report, &logical, &mono)
            .expect("venue report must apply");
        self.core.drain_events()
    }

    fn report_for(&self, order: &ApprovedOrderRef, kind: VenueReportKind) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: AccountId::new("v2-acct").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            venue_order_id: format!("sim-venue-order-{}", order.client_order_id.as_str()),
            client_order_id: order.client_order_id.as_str().to_string(),
            native_trade_id: match kind {
                VenueReportKind::Filled | VenueReportKind::PartiallyFilled => {
                    Some(format!("sim-trade-{}", order.client_order_id.as_str()))
                }
                _ => None,
            },
            kind,
            qty: Qty::parse("1").unwrap(),
            price: Price::parse("100").unwrap(),
            fee: Cash::parse("0.1").unwrap(),
            fee_asset: AssetId::new("USDT").unwrap(),
            time: LogicalTime::new(self.timeline.clone(), 2000),
            provenance: "venue:test".into(),
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for writer in &mut self.writers {
            writer.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.evidence_dir);
    }
}

// ---------------------------------------------------------------------------------------
// Evidence helpers
// ---------------------------------------------------------------------------------------

fn candidate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("native dir")
        .parent()
        .expect("candidate root")
        .to_path_buf()
}

fn write_evidence(name: &str, value: Json) {
    let dir = candidate_root().join("evidence").join("gateway-v2");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let value = value
        .set("schema", Json::str("myrmeon-gateway-v2-evidence/1"))
        .set("test", Json::str(name.to_string()));
    let _ = std::fs::write(
        dir.join(format!("{name}.json")),
        value.canonical_string() + "\n",
    );
}

fn facts_json(facts: &[TransportFact]) -> Json {
    Json::array(facts.iter().map(TransportFact::to_json).collect())
}

/// One paragraph of machine-greppable evidence on stderr (captured by the evidence run).
fn evidence_line(name: &str, detail: &Json) {
    eprintln!(
        "EVIDENCE {} {}",
        name,
        detail.canonical_string()
    );
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

/// §16.1: a strategy-tag STOP closes only that real strategy tag on the shared account.
/// Already-sent requests keep their facts; the other strategy keeps trading; fills for the
/// already-sent order still install after STOP.
#[test]
fn stop_strategy_a_does_not_stop_strategy_b_on_the_same_account() {
    let mut h = Harness::new("strategy-stop");
    let venue = RecordingVenue::default();
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start("strategy-stop", transport);
    let a = h.strategies[0].clone();
    let b = h.strategies[1].clone();

    // A0 and B0 are sent before the strategy STOP.
    let a0 = h.admit(0, "100", "1");
    assert!(h.submit(0, a0.clone()));
    h.wait_facts(2);
    let b0 = h.admit(1, "100", "1");
    assert!(h.submit(0, b0.clone()));
    h.wait_facts(4);
    assert_eq!(venue.write_count(), 2, "two pre-STOP sends");

    // An A order whose write may have failed stays UNKNOWN before the STOP; it must keep
    // receiving reports/fills afterwards.
    venue.fail_next_write();
    let a_unknown = h.admit(0, "100", "1");
    assert!(h.submit(0, a_unknown.clone()));
    h.wait_facts(6);
    let unknown_facts: Vec<TransportKind> = h
        .writer_facts(h.writer(0).writer_id())
        .into_iter()
        .filter(|fact| fact.logical_order_id == a_unknown.logical_order_id)
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        unknown_facts,
        vec![TransportKind::WriterStarted, TransportKind::PossiblySent]
    );
    assert_eq!(venue.write_count(), 3);

    // Strategy-tag STOP: only A.
    let record = h.writer(0).stop_strategy(&a, "strategy A operator stop");
    assert_eq!(record.target, StopTarget::strategy(&a));
    assert_eq!(record.logical_session, h.writer(0).logical_session());
    assert_eq!(record.auth_generation, h.writer(0).auth_generation());
    assert_eq!(record.writer_capability, h.writer(0).writer_capability());
    assert_eq!(
        record.writer_capability,
        format!("{}#default", "mock://venue"),
        "the writer capability is the transport capability"
    );
    assert!(h.writer(0).is_strategy_stopped(&a));
    assert!(!h.writer(0).is_strategy_stopped(&b), "B must keep trading");
    assert!(
        !h.writer(0).is_stopped(),
        "a per-strategy STOP is not a lane-wide stopped bool"
    );

    // B keeps trading on the same account/lane.
    let b1 = h.admit(1, "100", "1");
    assert!(h.submit(0, b1.clone()));
    h.wait_facts(8);
    assert_eq!(venue.write_count(), 4, "B1 was written after STOP A");
    let b1_facts: Vec<TransportKind> = h
        .writer_facts(h.writer(0).writer_id())
        .into_iter()
        .filter(|fact| fact.logical_order_id == b1.logical_order_id)
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        b1_facts,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff]
    );

    // A's next order is proven locally-not-sent: no wire bytes.
    let a1 = h.admit(0, "100", "1");
    assert!(h.submit(0, a1.clone()));
    h.wait_facts(9);
    let last = h.facts().last().cloned().expect("fact");
    assert_eq!(last.logical_order_id, a1.logical_order_id);
    assert_eq!(last.kind, TransportKind::ProvenNotSent);
    assert_eq!(last.wire_digest, Digest::of(b"stop-closed"));
    assert_eq!(venue.write_count(), 4, "STOP A must not write A1");

    // Everything installs into the real Core: sent orders SENT/UNKNOWN, A1 not sent.
    let events = h.pump();
    assert_eq!(h.order(&a0).state.as_str(), "SENT");
    assert_eq!(h.order(&b1).state.as_str(), "SENT");
    assert_eq!(h.order(&a_unknown).state.as_str(), "UNKNOWN");
    assert_eq!(h.order(&a1).state.as_str(), "PROVEN_NOT_SENT");
    assert!(h.order(&a0).writer_started && h.order(&a0).handed_off);
    assert!(events
        .iter()
        .any(|event| event.event_type == DomainEventType::ReservationReleased));

    // Already-sent requests remain: fills for the pre-STOP orders still install after
    // STOP A, including the UNKNOWN order (UNKNOWN/fills continue).
    let fill = h.report_for(&a0, VenueReportKind::Filled);
    let fill_events = h.apply_report(&fill);
    assert_eq!(h.order(&a0).state.as_str(), "FILLED");
    assert!(h.order(&a0).writer_started && h.order(&a0).handed_off);
    assert!(fill_events
        .iter()
        .any(|event| event.event_type == DomainEventType::FillApplied));
    let unknown_fill = h.report_for(&a_unknown, VenueReportKind::Filled);
    h.apply_report(&unknown_fill);
    assert_eq!(
        h.order(&a_unknown).state.as_str(),
        "FILLED",
        "an UNKNOWN order keeps receiving fills after the strategy STOP"
    );
    // And B's fill too.
    let b_fill = h.report_for(&b0, VenueReportKind::Filled);
    h.apply_report(&b_fill);
    assert_eq!(h.order(&b0).state.as_str(), "FILLED");

    let evidence = Json::object()
        .set("strategy_a", Json::str(a.as_str()))
        .set("strategy_b", Json::str(b.as_str()))
        .set("writes", Json::int(venue.write_count() as i64))
        .set("stop_record", record.to_json())
        .set("a0_state", Json::str(h.order(&a0).state.as_str().to_string()))
        .set(
            "a_unknown_state",
            Json::str(h.order(&a_unknown).state.as_str().to_string()),
        )
        .set("a1_state", Json::str(h.order(&a1).state.as_str().to_string()))
        .set("b1_state", Json::str(h.order(&b1).state.as_str().to_string()))
        .set("lane_stopped", Json::Bool(h.writer(0).is_stopped()))
        .set(
            "a_stopped",
            Json::Bool(h.writer(0).is_strategy_stopped(&a)),
        )
        .set(
            "b_stopped",
            Json::Bool(h.writer(0).is_strategy_stopped(&b)),
        )
        .set("facts", facts_json(&h.writer_facts(h.writer(0).writer_id())))
        .set(
            "not_sent_counts",
            Json::array(
                h.writer(0)
                    .not_sent_counts()
                    .into_iter()
                    .map(|(reason, count)| {
                        Json::object()
                            .set("reason", Json::str(reason))
                            .set("count", Json::int(count as i64))
                    })
                    .collect(),
            ),
        );
    evidence_line("stop_strategy_a_does_not_stop_strategy_b", &evidence);
    write_evidence("strategy-stop", evidence);
}

/// §16.1: STOP authority is scoped by writer capability, logical session and auth
/// generation. A stale/foreign command is rejected without touching the gate; the same
/// authority resumes the lane; a generation bump makes the old authority stale.
#[test]
fn stop_authority_is_scoped_by_capability_session_and_generation() {
    let mut h = Harness::new("authority");
    let venue = RecordingVenue::default();
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start("authority", transport);
    let a = h.strategies[0].clone();

    let good = h.writer(0).authority("cmd-good");
    let mut stale_capability = good.clone();
    stale_capability.writer_capability = "tcp://127.0.0.1:1|old-session".into();
    let rejected_capability = h.writer(0).stop_with_authority(
        StopTarget::Lane,
        &stale_capability,
        "forged capability",
    );
    assert!(matches!(
        rejected_capability,
        Err(StopRejected::WriterCapabilityMismatch { .. })
    ));
    assert!(!h.writer(0).is_stopped(), "rejected STOP mutates nothing");

    let mut wrong_session = good.clone();
    wrong_session.logical_session = "some-other-service-session".into();
    assert!(matches!(
        h.writer(0).stop_with_authority(StopTarget::Lane, &wrong_session, "wrong session"),
        Err(StopRejected::SessionMismatch { .. })
    ));
    assert!(!h.writer(0).is_stopped());

    let mut stale_generation = good.clone();
    stale_generation.auth_generation = good.auth_generation.wrapping_sub(1);
    assert!(matches!(
        h.writer(0).stop_with_authority(StopTarget::Lane, &stale_generation, "stale"),
        Err(StopRejected::StaleAuthGeneration { .. })
    ));
    assert!(!h.writer(0).is_stopped());

    assert!(matches!(
        h.writer(0).stop_with_authority(
            StopTarget::strategy_tag(""),
            &good,
            "empty strategy tag"
        ),
        Err(StopRejected::EmptyStrategyTag)
    ));
    assert!(!h.writer(0).is_stopped());

    // The genuine live authority stops exactly strategy A.
    let record = h
        .writer(0)
        .stop_with_authority(StopTarget::strategy(&a), &good, "operator stop A")
        .expect("live authority accepted");
    assert_eq!(record.target, StopTarget::strategy(&a));
    assert!(h.writer(0).is_strategy_stopped(&a));
    assert!(!h.writer(0).is_stopped());

    // Reopening one strategy leaves a lane-wide stop in force.
    assert_eq!(h.writer(0).resume_strategy(&a), 1);
    assert!(!h.writer(0).is_strategy_stopped(&a));
    h.writer(0).stop();
    assert!(h.writer(0).is_stopped());
    assert!(h.writer(0).is_strategy_stopped(&a), "lane stop blocks A");
    // A stale-generation resume is rejected too.
    let stale_resume = h.writer(0).authority("cmd-resume");
    h.writer(0).set_auth_generation(stale_resume.auth_generation + 1);
    assert!(matches!(
        h.writer(0).resume_with_authority(StopTarget::Lane, &stale_resume),
        Err(StopRejected::StaleAuthGeneration { .. })
    ));
    assert!(h.writer(0).is_stopped(), "rejected resume mutates nothing");
    // New generation authority reopens the lane.
    let fresh = h.writer(0).authority("cmd-resume-2");
    h.writer(0)
        .resume_with_authority(StopTarget::Lane, &fresh)
        .expect("fresh authority resumes");
    assert!(!h.writer(0).is_stopped());

    let evidence = Json::object()
        .set("rejected_capability", rejected_capability.unwrap_err().to_json())
        .set("rejected_session", Json::str("SESSION_MISMATCH"))
        .set("rejected_generation", Json::str("STALE_AUTH_GENERATION"))
        .set("rejected_empty_strategy", Json::str("EMPTY_STRATEGY_TAG"))
        .set("stop_record", record.to_json())
        .set("resumed_lane", Json::Bool(!h.writer(0).is_stopped()))
        .set("good_authority", good.to_json())
        .set("writer_capability", Json::str(h.writer(0).writer_capability().to_string()))
        .set("logical_session", Json::str(h.writer(0).logical_session().to_string()));
    evidence_line("stop_authority_is_scoped", &evidence);
    write_evidence("authority", evidence);
}

/// §16.2: a blocked venue write must not delay STOP, must not block another writer lane,
/// and an attempt already claimed before STOP keeps its post-write outcome facts.
#[test]
fn slow_network_does_not_delay_stop_or_another_lane() {
    let mut h = Harness::new("slow-network");
    let blocked = BlockingVenue::default();
    let fast = RecordingVenue::default();
    let blocked_transport: Arc<dyn VenueTransport> = Arc::new(blocked.clone());
    let fast_transport: Arc<dyn VenueTransport> = Arc::new(fast.clone());
    h.start("lane-a", blocked_transport);
    h.start("lane-b", fast_transport);
    let writer_a = h.writer(0).writer_id().to_string();
    let writer_b = h.writer(1).writer_id().to_string();

    // Lane A claims an order and enters the blocking network write.
    let a0 = h.admit(0, "100", "1");
    assert!(h.submit(0, a0.clone()));
    assert!(
        blocked.wait_entered(Duration::from_secs(5)),
        "lane A never entered the blocking write"
    );
    assert_eq!(h.writer(0).in_flight_count(), 1);

    // STOP (lane-wide and strategy-tag) returns while the write is still blocked.
    let strategy_stop_started = Instant::now();
    h.writer(0).stop_strategy(&h.strategies[1], "stop B while A's network is slow");
    let strategy_stop_ns = strategy_stop_started.elapsed().as_nanos() as i64;
    let lane_stop_started = Instant::now();
    h.writer(0).stop();
    let stop_latency_ns = lane_stop_started.elapsed().as_nanos() as i64;
    assert_eq!(blocked.write_count(), 0, "the write is still blocked");
    assert!(
        stop_latency_ns < 250_000_000,
        "STOP took {stop_latency_ns} ns while the network write was blocked"
    );
    assert!(h.writer(0).is_stopped());
    assert_eq!(
        h.writer(0).in_flight_count(),
        1,
        "STOP does not wait for the in-flight write"
    );

    // Another lane keeps writing while lane A's network is blocked.
    let lane_b_started = Instant::now();
    let b0 = h.admit(1, "100", "1");
    assert!(h.submit(1, b0.clone()));
    h.wait_writer_facts(&writer_b, 2);
    let lane_b_elapsed_ns = lane_b_started.elapsed().as_nanos() as i64;
    assert_eq!(fast.write_count(), 1, "other lane wrote during the slow write");
    assert!(
        blocked.write_count() == 0,
        "lane A write remains blocked while lane B completed"
    );

    // A post-STOP order for lane A is queued behind the blocked write, then proved
    // locally-not-sent once the writer dequeues it.
    let a1 = h.admit(0, "100", "1");
    assert!(h.submit(0, a1.clone()));
    blocked.release();
    h.wait_writer_facts(&writer_a, 3);
    h.wait_until(Duration::from_secs(5), "in-flight drain", || {
        h.writer(0).in_flight_count() == 0
    });
    let a_facts = h.writer_facts(&writer_a);
    assert_eq!(
        a_facts.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![
            TransportKind::WriterStarted,
            TransportKind::HandedOff,
            TransportKind::ProvenNotSent,
        ],
        "the already-claimed write keeps its outcome facts; the post-STOP order is not sent"
    );
    assert_eq!(a_facts[2].wire_digest, Digest::of(b"stop-closed"));
    assert_eq!(blocked.write_count(), 1, "no new wire bytes after STOP ack");

    let evidence = Json::object()
        .set("stop_latency_ns", Json::int(stop_latency_ns))
        .set("strategy_stop_latency_ns", Json::int(strategy_stop_ns))
        .set("lane_b_elapsed_ns", Json::int(lane_b_elapsed_ns))
        .set("lane_a_writes", Json::int(blocked.write_count() as i64))
        .set("lane_b_writes", Json::int(fast.write_count() as i64))
        .set(
            "in_flight_at_stop",
            Json::int(1),
        )
        .set("lane_a_facts", facts_json(&a_facts))
        .set("lane_b_facts", facts_json(&h.writer_facts(&writer_b)))
        .set(
            "description",
            Json::str(
                "STOP and the independent lane completed while lane A's wire write was blocked",
            ),
        );
    evidence_line("slow_network_does_not_delay_stop", &evidence);
    write_evidence("slow-network", evidence);
}

/// §16.3: synchronous fact/latency file writes are gone from the order path. A stuck
/// background logger leaves facts flowing to the Core and STOP fast; the backlog is
/// observable and every queued record is flushed on release/shutdown.
#[test]
fn slow_background_logger_never_blocks_the_order_path_or_stop() {
    let mut h = Harness::new("slow-logger");
    let venue = RecordingVenue::default();
    let slow = SlowLog::default();
    let sink_log = slow.clone();
    let mut config = h.writer_config("slow-logger");
    config.fact_log_path = Some(h.evidence_dir.join("slow-facts.jsonl"));
    config.latency_path = Some(h.evidence_dir.join("slow-latency.jsonl"));
    config.log_writer = Some(Arc::new(move |path: &Path, line: &str| {
        sink_log.sink(path, line);
    }));
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start_with(config, transport);
    let writer_id = h.writer(0).writer_id().to_string();

    let first = h.admit(0, "100", "1");
    assert!(h.submit(0, first.clone()));
    h.wait_writer_facts(&writer_id, 2);
    assert_eq!(venue.write_count(), 1);
    assert!(
        slow.wait_entered(Duration::from_secs(5)),
        "logger thread never received the first record"
    );
    h.wait_until(Duration::from_secs(5), "observable log backlog", || {
        h.writer(0).log_backlog() >= 1
    });
    let backlog_while_stuck = h.writer(0).log_backlog();

    // STOP still returns promptly while the logger thread is blocked on "disk".
    let started = Instant::now();
    h.writer(0).stop();
    let stop_latency_ns = started.elapsed().as_nanos() as i64;
    assert!(h.writer(0).is_stopped());
    assert!(
        stop_latency_ns < 250_000_000,
        "STOP waited on the background logger: {stop_latency_ns} ns"
    );

    // A post-STOP order is dequeued and proved locally-not-sent without the logger.
    let second = h.admit(0, "100", "1");
    assert!(h.submit(0, second.clone()));
    h.wait_until(Duration::from_secs(5), "stop-closed fact", || {
        h.writer_facts(&writer_id).len() >= 3
    });
    let kinds: Vec<TransportKind> = h
        .writer_facts(&writer_id)
        .iter()
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            TransportKind::WriterStarted,
            TransportKind::HandedOff,
            TransportKind::ProvenNotSent,
        ]
    );

    let submitted_while_stuck = h.writer(0).log_submitted();
    assert!(
        submitted_while_stuck >= 3,
        "facts and latency samples were queued while the logger was stuck"
    );

    // Release the logger: the observable backlog drains with no loss.
    slow.release();
    h.wait_until(Duration::from_secs(10), "log backlog drained", || {
        h.writer(0).log_backlog() == 0
    });
    assert_eq!(h.writer(0).log_failures(), 0, "no log write failed");
    assert_eq!(
        h.writer(0).log_written(),
        h.writer(0).log_submitted(),
        "every queued log record was written"
    );
    assert_eq!(
        slow.line_count() as u64,
        h.writer(0).log_written(),
        "the slow sink received every record exactly once"
    );

    let evidence = Json::object()
        .set("backlog_while_logger_stuck", Json::int(backlog_while_stuck as i64))
        .set("submitted_while_logger_stuck", Json::int(submitted_while_stuck as i64))
        .set("stop_latency_ns", Json::int(stop_latency_ns))
        .set("final_backlog", Json::int(h.writer(0).log_backlog() as i64))
        .set("submitted", Json::int(h.writer(0).log_submitted() as i64))
        .set("written", Json::int(h.writer(0).log_written() as i64))
        .set("failures", Json::int(h.writer(0).log_failures() as i64))
        .set("slow_sink_lines", Json::int(slow.line_count() as i64));
    evidence_line("slow_background_logger_never_blocks", &evidence);
    write_evidence("slow-logger", evidence);
}

/// §16.3: under load the order path stays fast and ordered, and the independent log path
/// loses nothing: every fact/latency line is eventually written.
#[test]
fn async_logging_under_load_keeps_fact_order_and_loses_nothing() {
    let orders = 40;
    let mut h = Harness::new("logging-load");
    let venue = RecordingVenue::default();
    let fact_log = h.evidence_dir.join("load-facts.jsonl");
    let latency_log = h.evidence_dir.join("load-latency.jsonl");
    let mut config = h.writer_config("logging-load");
    config.fact_log_path = Some(fact_log.clone());
    config.latency_path = Some(latency_log.clone());
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start_with(config, transport);
    let writer_id = h.writer(0).writer_id().to_string();

    let burst_started = Instant::now();
    for _ in 0..orders {
        let order = h.admit(0, "100", "1");
        assert!(h.submit(0, order), "queue backpressure in burst");
    }
    h.wait_writer_facts(&writer_id, orders * 2);
    let facts_delivered_ns = burst_started.elapsed().as_nanos() as i64;
    assert_eq!(venue.write_count(), orders);

    // The background logger eventually writes every record (2 facts + 1 latency / order).
    let expected_records = (orders * 3) as u64;
    h.wait_until(Duration::from_secs(20), "log queue drained", || {
        h.writer(0).log_backlog() == 0 && h.writer(0).log_written() == expected_records
    });
    assert_eq!(h.writer(0).log_failures(), 0);
    assert_eq!(h.writer(0).log_not_queued(), 0);

    let fact_lines = std::fs::read_to_string(&fact_log).expect("fact log");
    let fact_lines: Vec<&str> = fact_lines.lines().collect();
    assert_eq!(fact_lines.len(), orders * 2);
    let mut sequences = Vec::new();
    for line in &fact_lines {
        let value = Json::parse(line).expect("canonical fact line");
        assert_eq!(
            value.get("schema").and_then(Json::as_str),
            Some("myrmeon-gateway-fact-log/1")
        );
        sequences.push(
            value
                .get("fact")
                .and_then(|fact| fact.int_field("writer_sequence").ok())
                .unwrap_or(0),
        );
    }
    assert_eq!(
        sequences,
        (1..=orders * 2).map(|seq| seq as i64).collect::<Vec<_>>(),
        "facts must be logged in writer-sequence order"
    );
    let latency_lines = std::fs::read_to_string(&latency_log).expect("latency log");
    assert_eq!(latency_lines.lines().count(), orders);

    // The facts install into the real Core in the delivered order.
    let events = h.pump();
    let installed = events
        .iter()
        .filter(|event| event.event_type == DomainEventType::TransportInstalled)
        .count();
    assert_eq!(installed, orders * 2);
    assert_eq!(h.writer(0).sent_count(), orders as u64);

    let evidence = Json::object()
        .set("orders", Json::int(orders as i64))
        .set("facts_delivered_ns", Json::int(facts_delivered_ns))
        .set("fact_log_lines", Json::int(fact_lines.len() as i64))
        .set("latency_log_lines", Json::int(orders as i64))
        .set("log_submitted", Json::int(h.writer(0).log_submitted() as i64))
        .set("log_written", Json::int(h.writer(0).log_written() as i64))
        .set("log_failures", Json::int(h.writer(0).log_failures() as i64))
        .set("transport_installed", Json::int(installed as i64))
        .set("fact_sequences", Json::array(sequences.iter().map(|s| Json::int(*s)).collect()));
    evidence_line("async_logging_under_load", &evidence);
    write_evidence("logging-under-load", evidence);
}

/// §16.3: an unwritable log path is observable (`log_failures`) and never loses a Core
/// fact: the order path and the write outcome are unaffected.
#[test]
fn log_write_failure_is_observable_and_never_loses_a_fact() {
    let mut h = Harness::new("log-failure");
    let venue = RecordingVenue::default();
    // A regular file where the log directory should be: every append attempt fails.
    let blocked = h.evidence_dir.join("blocked-log-dir");
    std::fs::write(&blocked, b"not a directory").expect("blocker file");
    let mut config = h.writer_config("log-failure");
    config.fact_log_path = Some(blocked.join("facts.jsonl"));
    config.latency_path = Some(blocked.join("latency.jsonl"));
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start_with(config, transport);
    let writer_id = h.writer(0).writer_id().to_string();

    let order = h.admit(0, "100", "1");
    assert!(h.submit(0, order.clone()));
    h.wait_writer_facts(&writer_id, 2);
    assert_eq!(venue.write_count(), 1);
    h.wait_until(Duration::from_secs(10), "observable log failures", || {
        h.writer(0).log_failures() >= 2 && h.writer(0).log_backlog() == 0
    });
    assert_eq!(h.writer(0).log_not_queued(), 0, "records were queued, not dropped");
    let events = h.pump();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == DomainEventType::TransportInstalled)
            .count(),
        2
    );
    assert_eq!(h.order(&order).state.as_str(), "SENT");

    let evidence = Json::object()
        .set("log_submitted", Json::int(h.writer(0).log_submitted() as i64))
        .set("log_failures", Json::int(h.writer(0).log_failures() as i64))
        .set("log_written", Json::int(h.writer(0).log_written() as i64))
        .set("log_not_queued", Json::int(h.writer(0).log_not_queued() as i64))
        .set("log_backlog", Json::int(h.writer(0).log_backlog() as i64))
        .set("core_facts", Json::int(2))
        .set(
            "description",
            Json::str("unwritable log path is observable; Core facts and the wire write are unaffected"),
        );
    evidence_line("log_write_failure_observable", &evidence);
    write_evidence("log-failure", evidence);
}

/// §16.4 preserved behaviour under the new writer: one-shot duplicate claim (one write),
/// deadline PROVEN_NOT_SENT, POSSIBLY_SENT on post-handoff failure, and a rejected venue
/// report keeps the send facts.
#[test]
fn preserved_one_shot_deadline_possibly_sent_and_rejected_keeps_facts() {
    let mut h = Harness::new("preserved");
    let venue = RecordingVenue::default();
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start("preserved", transport);
    let writer_id = h.writer(0).writer_id().to_string();

    // Duplicate one-shot claim: the same logical order is submitted twice, one write.
    let dup = h.admit(0, "100", "1");
    assert!(h.submit(0, dup.clone()));
    assert!(h.submit(0, dup.clone()));
    h.wait_writer_facts(&writer_id, 2);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(venue.write_count(), 1, "one-shot claim violated");
    assert_eq!(h.writer(0).claimed_count(), 1);

    // Deadline expiry at the final write boundary.
    let mut expired = h.admit(0, "100", "1");
    expired.deadline_mono_ns = h.clock.now().ticks_ns - 1;
    assert!(h.submit(0, expired.clone()));
    h.wait_writer_facts(&writer_id, 3);
    let deadline_fact = h
        .writer_facts(&writer_id)
        .into_iter()
        .find(|fact| fact.logical_order_id == expired.logical_order_id)
        .expect("deadline fact");
    assert_eq!(deadline_fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(deadline_fact.wire_digest, Digest::of(b"deadline"));
    assert_eq!(venue.write_count(), 1, "expired order never reaches the wire");

    // Post-handoff transport failure is POSSIBLY_SENT, never PROVEN_NOT_SENT.
    venue.fail_next_write();
    let possibly = h.admit(0, "100", "1");
    assert!(h.submit(0, possibly.clone()));
    h.wait_writer_facts(&writer_id, 5);
    let possibly_facts: Vec<TransportFact> = h
        .writer_facts(&writer_id)
        .into_iter()
        .filter(|fact| fact.logical_order_id == possibly.logical_order_id)
        .collect();
    assert_eq!(
        possibly_facts.iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![TransportKind::WriterStarted, TransportKind::PossiblySent]
    );
    assert_eq!(venue.write_count(), 2);

    // An exchange rejection after a real send keeps both transport facts in the Core.
    let rejected = h.admit(0, "100", "1");
    assert!(h.submit(0, rejected.clone()));
    h.wait_writer_facts(&writer_id, 7);
    let rejection = h.report_for(&rejected, VenueReportKind::Rejected);
    // Install the send facts first, exactly as the Service queue does, then the report.
    h.pump();
    let report_events = h.apply_report(&rejection);
    let entry = h.order(&rejected);
    assert!(entry.writer_started && entry.handed_off);
    assert_eq!(entry.state.as_str(), "REJECTED");
    assert!(report_events
        .iter()
        .any(|event| event.event_type == DomainEventType::OrderTerminal));

    let evidence = Json::object()
        .set("writes", Json::int(venue.write_count() as i64))
        .set("claimed", Json::int(h.writer(0).claimed_count() as i64))
        .set("duplicate_facts", Json::int(2))
        .set(
            "deadline_digest",
            Json::str(Digest::of(b"deadline").hex()),
        )
        .set("possibly_sent_facts", facts_json(&possibly_facts))
        .set(
            "rejected_keeps_facts",
            Json::Bool(entry.writer_started && entry.handed_off),
        )
        .set(
            "rejected_state",
            Json::str(h.order(&rejected).state.as_str().to_string()),
        );
    evidence_line("preserved_one_shot_deadline_possibly_sent", &evidence);
    write_evidence("preserved", evidence);
}

/// §16.4: old auth generation cannot start new sends; recovery bumps the generation, then
/// a strategy resume lets a new-generation order trade again.
#[test]
fn old_generation_cannot_send_and_resume_reopens_only_after_bump() {
    let mut h = Harness::new("generation");
    let venue = RecordingVenue::default();
    let transport: Arc<dyn VenueTransport> = Arc::new(venue.clone());
    h.start("generation", transport);
    let a = h.strategies[0].clone();
    let writer_id = h.writer(0).writer_id().to_string();

    // 1. An order approved under the old generation is fenced at the final write boundary
    // after a recovery bump: no wire bytes, PROVEN_NOT_SENT / auth-generation.
    let old = h.admit(0, "100", "1");
    let recorded_generation = h.writer(0).auth_generation();
    h.writer(0).set_auth_generation(recorded_generation + 1);
    assert!(h.submit(0, old.clone()));
    h.wait_writer_facts(&writer_id, 1);
    let old_fact = h.writer_facts(&writer_id)[0].clone();
    assert_eq!(old_fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(
        old_fact.wire_digest,
        Digest::of(b"auth-generation"),
        "old generation is fenced: an old application send task cannot send"
    );
    assert_eq!(venue.write_count(), 0);

    // 2. STOP strategy A at the new generation: a new-generation order is stopped until
    // the approved recovery path resumes the lane.
    h.writer(0).stop_strategy(&a, "operator stop");
    let mut fresh = h.admit(0, "100", "1");
    fresh.auth_generation = recorded_generation + 1;
    assert!(h.submit(0, fresh.clone()));
    h.wait_writer_facts(&writer_id, 2);
    assert_eq!(
        h.writer_facts(&writer_id)[1].wire_digest,
        Digest::of(b"stop-closed")
    );
    assert_eq!(venue.write_count(), 0);

    // 3. Approved recovery: publish the generation, then reopen the lane with the live
    // authority. A new-generation order trades again.
    let authority = h.writer(0).authority("recovery-cmd");
    h.writer(0)
        .resume_with_authority(StopTarget::Lane, &authority)
        .expect("lane authority");
    assert!(h.writer(0).is_strategy_stopped(&a));
    h.writer(0)
        .resume_with_authority(StopTarget::strategy(&a), &authority)
        .expect("specific strategy grant");
    let mut current = h.admit(0, "100", "1");
    current.auth_generation = recorded_generation + 1;
    assert!(h.submit(0, current.clone()));
    h.wait_writer_facts(&writer_id, 4);
    let current_facts: Vec<TransportKind> = h
        .writer_facts(&writer_id)
        .into_iter()
        .filter(|fact| fact.logical_order_id == current.logical_order_id)
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        current_facts,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff],
        "new-generation order trades after the approved resume"
    );
    assert_eq!(venue.write_count(), 1);

    let evidence = Json::object()
        .set("recorded_generation", Json::int(recorded_generation as i64))
        .set("writes", Json::int(venue.write_count() as i64))
        .set(
            "facts",
            facts_json(&h.writer_facts(&writer_id)),
        )
        .set("reopened", Json::Bool(!h.writer(0).is_stopped()));
    evidence_line("old_generation_cannot_send", &evidence);
    write_evidence("generation", evidence);
}
