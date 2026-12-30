//! R1 I06: strategy-tag STOP control-plane contract, writer barriers and honest send
//! boundary.
//!
//! The tests use the real `GatewayWriter` (no mocked writer) and the real `EconomicCore`:
//! transport facts are installed through `install_transport_fact` exactly like the Service
//! does. A verification-only barrier is injected at the real writer boundary points:
//!
//! * `CLAIM_BEFORE` �?dequeued, the one-shot claim has not run;
//! * `CLAIM_AFTER_SEND_BEFORE` �?claimed, but no irrevocable local send state exists yet;
//! * `SENDING` �?`WRITER_STARTED` emitted, the socket accepted a positive prefix and the body is pending;
//! * `HANDOFF_AFTER` �?the local write returned and its outcome fact was emitted.
//!
//! Verified here:
//! * after a STOP ACK no NEW old-strategy local send can begin (claim-before and
//!   claim-after/send-before barriers prove it locally-not-sent without wire bytes),
//! * an already-irrevocable in-flight send is not retracted (SENDING barrier), late
//!   fills/reports keep installing,
//! * other strategies on the same account keep sending while the stopped one cannot,
//! * wrong tag / old auth generation / wrong domain / missing permission / empty tag can
//!   never clear or weaken a revocation,
//! * the durable revocation record survives a restart under a new session/generation and
//!   keeps only the target strategy blocked (fail closed on a corrupt log),
//! * no network I/O happens under the shared business lock: a slow connection does not
//!   delay STOP, status reads or another strategy's control path.

use myrmeon_core::core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, Disposition, DomainEvent, TransportFact, TransportKind, VenueReport,
    VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, RiskDomainId, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};
use myrmeon_runtime::gateway::{
    self, ControlPermission, GatewayEvent, GatewayWriter, GatewayWriterConfig,
    NotSentReason, StopRejected, StrategyStopRequest, VenueTransport,
    WriterBarrier, WriterBarrierPoint, WRITER_ID_PREFIX,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const QUOTE: &str = "USDT";
const BASE: &str = "BTC";
const INSTRUMENT: &str = "BTCUSDT";
const RISK_DOMAIN: &str = "risk-gw-r1-i06";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

// ---------------------------------------------------------------------------------------
// Recording/blocking venue transport
// ---------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockVenue {
    writes: Arc<Mutex<Vec<Json>>>,
}

impl MockVenue {
    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }
}

impl VenueTransport for MockVenue {
    fn send_order(
        &self,
        message: &Json,
        first: &mut myrmeon_runtime::gateway::FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || Ok(4))?;
        self.writes.lock().unwrap().push(message.clone());
        Ok(())
    }

    fn endpoint(&self) -> String {
        "mock://r1-i06".into()
    }

    fn capability(&self) -> String {
        "venue-cap-1".into()
    }
}

#[derive(Clone, Default)]
struct BlockingVenue {
    writes: Arc<Mutex<Vec<Json>>>,
    entered: Arc<AtomicBool>,
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl BlockingVenue {
    fn wait_entered(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.entered.load(Ordering::SeqCst) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    fn release(&self) {
        let (lock, cv) = &*self.state;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    fn write_count(&self) -> usize {
        self.writes.lock().unwrap().len()
    }
}

impl VenueTransport for BlockingVenue {
    fn send_order(
        &self,
        message: &Json,
        first: &mut myrmeon_runtime::gateway::FirstWrite<'_>,
    ) -> std::io::Result<()> {
        first(&mut || Ok(4))?;
        self.writes.lock().unwrap().push(message.clone());
        self.entered.store(true, Ordering::SeqCst);
        let (lock, cv) = &*self.state;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = cv.wait(released).unwrap();
        }
        Ok(())
    }

    fn endpoint(&self) -> String {
        "mock://r1-i06-slow".into()
    }

    fn capability(&self) -> String {
        "venue-cap-1".into()
    }
}

// ---------------------------------------------------------------------------------------
// Verification barrier
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BarrierObservation {
    point: WriterBarrierPoint,
    order: String,
    facts_for_order: usize,
    venue_writes: usize,
}

struct RecordingBarrier {
    block_at: Option<WriterBarrierPoint>,
    observations: Arc<Mutex<Vec<BarrierObservation>>>,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    venue: MockVenue,
    entered: Mutex<bool>,
    released: Mutex<bool>,
    cv: Condvar,
}

impl RecordingBarrier {
    fn new(
        block_at: Option<WriterBarrierPoint>,
        sink: Arc<Mutex<Vec<GatewayEvent>>>,
        venue: MockVenue,
    ) -> Arc<RecordingBarrier> {
        Arc::new(RecordingBarrier {
            block_at,
            observations: Arc::new(Mutex::new(Vec::new())),
            sink,
            venue,
            entered: Mutex::new(false),
            released: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn wait_entered(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut entered = self.entered.lock().unwrap();
        while !*entered {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self.cv.wait_timeout(entered, deadline - now).unwrap();
            entered = guard;
        }
        true
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn points(&self) -> Vec<WriterBarrierPoint> {
        self.observations
            .lock()
            .unwrap()
            .iter()
            .map(|observation| observation.point)
            .collect()
    }
}

impl WriterBarrier for RecordingBarrier {
    fn reached(&self, point: WriterBarrierPoint, order: &ApprovedOrderRef) {
        let facts_for_order = self
            .sink
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(event, GatewayEvent::Fact(fact)
                    if fact.logical_order_id == order.logical_order_id)
            })
            .count();
        self.observations.lock().unwrap().push(BarrierObservation {
            point,
            order: order.logical_order_id.hex(),
            facts_for_order,
            venue_writes: self.venue.write_count(),
        });
        if self.block_at == Some(point) {
            *self.entered.lock().unwrap() = true;
            self.cv.notify_all();
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self.cv.wait(released).unwrap();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Harness: real EconomicCore + real GatewayWriter (possibly with a barrier)
// ---------------------------------------------------------------------------------------

struct Harness {
    core: EconomicCore,
    timeline: TimelineId,
    logical: LogicalTime,
    clock: AuthorityClockHandle,
    strategies: Vec<StrategyId>,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    venue: MockVenue,
    writer: Option<GatewayWriter>,
    next_slot: u32,
    evidence_dir: PathBuf,
}

impl Harness {
    fn new(name: &str, barrier: Option<Arc<dyn WriterBarrier>>) -> Harness {
        let timeline = TimelineId::new("tl-r1-i06").unwrap();
        let descriptor = descriptor_for(
            "dom-r1-i06",
            RISK_DOMAIN,
            Mode::Paper,
            "sim",
            "acct-r1-i06",
            INSTRUMENT,
            Product::Spot,
            &[BASE, QUOTE],
        )
        .unwrap();
        let config = EconomicCoreConfig {
            descriptor,
            base: asset(BASE),
            quote: asset(QUOTE),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: cash("100000"),
                min_order_notional: cash("1"),
                max_in_flight_notional: cash("200000"),
                max_open_orders: 128,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(cash("100000")),
            client_namespace: "r1.i06".into(),
            logical_run: LogicalRunId::new("r1-i06-run").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 60_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&asset(QUOTE), cash("100000")).unwrap();
        core.install_balance(&asset(BASE), cash("50")).unwrap();
        let mut strategies = Vec::new();
        for tag in ["strategy-a", "strategy-b"] {
            let strategy = StrategyId::new(tag).unwrap();
            core.allocate(&strategy, &asset(QUOTE), cash("30000")).unwrap();
            core.allocate_inventory(&strategy, &asset(BASE), cash("1"), cash("100"))
                .unwrap();
            strategies.push(strategy);
        }
        let clock = AuthorityClockHandle::new(format!("boot-r1-i06-{name}"));
        let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let venue = MockVenue::default();
        let config = writer_config(
            name,
            core.auth_generation(),
            &strategies,
            &venue,
            barrier,
        );
        let sink_for_writer = sink.clone();
        let writer = GatewayWriter::spawn(
            config,
            Arc::new(venue.clone()),
            clock.clone(),
            Box::new(move |event| {
                sink_for_writer.lock().unwrap().push(event);
            }),
        );
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .expect("crate dir")
                    .join("target")
            });
        let evidence_dir = target_dir
            .join("r1-i06-evidence")
            .join(format!("{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&evidence_dir).expect("evidence dir");
        Harness {
            core,
            logical: LogicalTime::new(timeline.clone(), 1_000),
            timeline,
            clock,
            strategies,
            sink,
            venue,
            writer: Some(writer),
            next_slot: 0,
            evidence_dir,
        }
    }

    fn writer(&self) -> &GatewayWriter {
        self.writer.as_ref().expect("writer")
    }

    fn admit(&mut self, strategy_index: usize, price: &str, qty: &str) -> ApprovedOrderRef {
        let slot = self.next_slot;
        self.next_slot += 1;
        let strategy = self.strategies[strategy_index].clone();
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("r1-i06-run").unwrap(),
            scope: ScopeId::new(format!("sim-{INSTRUMENT}")).unwrap(),
            schedule_digest: Digest::of(b"r1-i06-schedule"),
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
        let cut = cut_ref(&format!("sim-{INSTRUMENT}"), slot as u64 + 1, &self.timeline).unwrap();
        let proposal = proposal_for(
            decision_key,
            trigger,
            cut,
            strategy,
            LogicalRunId::new("r1-i06-run").unwrap(),
            self.core.auth_generation(),
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new(INSTRUMENT).unwrap(),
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
                &self.logical.clone(),
                &self.clock.now(),
                Some(Price::parse(price).unwrap()),
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn submit(&self, order: &ApprovedOrderRef) -> gateway::SubmitAttemptOutcome {
        self.writer()
            .submit_checked(order.clone(), self.clock.now().ticks_ns)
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

    fn facts_for(&self, order: &ApprovedOrderRef) -> Vec<TransportFact> {
        self.facts()
            .into_iter()
            .filter(|fact| fact.logical_order_id == order.logical_order_id)
            .collect()
    }

    /// Install every sunk transport fact into the real Core in writer-sequence order.
    fn pump(&mut self) -> Vec<DomainEvent> {
        for fact in self.facts() {
            let logical = self.logical.clone();
            let mono = self.clock.now();
            if let Err(error) = self.core.install_transport_fact(&fact, &logical, &mono) {
                panic!("transport fact must install: {error}");
            }
        }
        self.core.drain_events()
    }

    fn stop_request(
        &self,
        tag: &str,
        permission: ControlPermission,
        auth_generation: u64,
        risk_domain: &str,
        command_id: &str,
    ) -> StrategyStopRequest {
        StrategyStopRequest {
            command_id: command_id.to_string(),
            strategy_tag: tag.to_string(),
            authenticated_session: self.writer().logical_session().to_string(),
            auth_generation,
            writer_capability: self.writer().writer_capability().to_string(),
            target_risk_domain: RiskDomainId::new(risk_domain).unwrap(),
            permission,
            reason: "operator-stop".into(),
        }
    }

    fn default_stop_request(&self, tag: &str, command_id: &str) -> StrategyStopRequest {
        self.stop_request(
            tag,
            ControlPermission::StopStrategy,
            self.writer().auth_generation(),
            RISK_DOMAIN,
            command_id,
        )
    }

    /// Control-plane STOP + durable revocation persistence (the ACK precondition).
    fn stop_with_durable_ack(&self, request: &StrategyStopRequest) -> gateway::StrategyRevocation {
        let outcome = self
            .writer()
            .stop_strategy_control(request)
            .expect("control STOP accepted");
        let path = self.evidence_dir.join("strategy-revocations.jsonl");
        gateway::persist_revocation(&path, &outcome.revocation).expect("durable revocation");
        outcome.revocation
    }

    fn report(&self, order: &ApprovedOrderRef, kind: VenueReportKind, qty: &str) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: AccountId::new("acct-r1-i06").unwrap(),
            instrument: InstrumentId::new(INSTRUMENT).unwrap(),
            venue_order_id: format!("venue-{}", order.client_order_id.as_str()),
            client_order_id: order.client_order_id.as_str().to_string(),
            native_trade_id: match kind {
                VenueReportKind::Filled | VenueReportKind::PartiallyFilled => {
                    Some(format!("native-{}", order.client_order_id.as_str()))
                }
                _ => None,
            },
            kind,
            qty: if qty.is_empty() {
                Qty::ZERO
            } else {
                Qty::parse(qty).unwrap()
            },
            price: Price::parse("100").unwrap(),
            fee: Cash::ZERO,
            fee_asset: asset(QUOTE),
            time: self.logical.clone(),
            provenance: "venue:r1-i06".into(),
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.as_mut() {
            writer.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.evidence_dir);
    }
}

fn writer_config(
    name: &str,
    auth_generation: u64,
    strategies: &[StrategyId],
    venue: &MockVenue,
    barrier: Option<Arc<dyn WriterBarrier>>,
) -> GatewayWriterConfig {
    let mut config = GatewayWriterConfig::new(
        format!("{WRITER_ID_PREFIX}-r1-i06-{}-{name}", std::process::id()),
        Mode::Paper,
        "acct-r1-i06",
        "mock://r1-i06",
    );
    config.rate_capacity = 1000;
    config.rate_refill_per_second = 1000;
    config.initial_auth_generation = auth_generation;
    config.queue_capacity = 64;
    config.risk_domain = Some(RiskDomainId::new(RISK_DOMAIN).unwrap());
    config.authorized_strategies = strategies
        .iter()
        .map(|strategy| strategy.as_str().to_string())
        .collect();
    config.test_barrier = barrier;
    config.writer_capability = venue.capability();
    config.logical_session = format!("trading-service-ep1-{name}");
    config
}

fn write_evidence(name: &str, value: Json) {
    let candidate_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("native")
        .parent()
        .expect("candidate")
        .to_path_buf();
    let dir = candidate_root.join("evidence").join("r1-econ");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let value = value
        .set("schema", Json::str("myrmeon-r1-econ-evidence/1"))
        .set("test", Json::str(name.to_string()));
    let _ = std::fs::write(
        dir.join(format!("{name}.json")),
        value.canonical_string() + "\n",
    );
}

fn facts_json(facts: &[TransportFact]) -> Json {
    Json::array(facts.iter().map(TransportFact::to_json).collect())
}

// ---------------------------------------------------------------------------------------
// 1. Barrier points distinguish claim / WRITER_STARTED / actual local send start / handoff.
// ---------------------------------------------------------------------------------------

#[test]
fn barrier_points_distinguish_claim_writer_started_send_start_and_handoff() {
    let venue = MockVenue::default();
    let mut harness = Harness::new("barriers", None);
    // The harness spawns its own writer/venue; re-spawn it on the shared venue with the
    // recording barrier so the observations match the facts/writes asserted below.
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let barrier = RecordingBarrier::new(None, harness.sink.clone(), venue.clone());
    let config = writer_config(
        "barriers",
        harness.core.auth_generation(),
        &harness.strategies,
        &venue,
        Some(barrier.clone()),
    );
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "two outcome facts", || {
        harness.facts_for(&order).len() == 2
    });
    let points = barrier.points();
    assert_eq!(
        points,
        vec![
            WriterBarrierPoint::ClaimBefore,
            WriterBarrierPoint::ClaimAfterSendBefore,
            WriterBarrierPoint::BeforeFirstWrite,
            WriterBarrierPoint::Sending,
            WriterBarrierPoint::HandoffAfter
        ]
    );
    let observations = barrier.observations.lock().unwrap().clone();
    // ClaimBefore: no fact exists and nothing was written.
    assert_eq!(observations[0].facts_for_order, 0);
    assert_eq!(observations[0].venue_writes, 0);
    assert_eq!(observations[0].order, order.logical_order_id.hex());
    // ClaimAfterSendBefore: the claim ran, but WRITER_STARTED does not exist yet.
    assert_eq!(observations[1].facts_for_order, 0);
    assert_eq!(observations[1].venue_writes, 0);
    assert_eq!(observations[2].facts_for_order, 0);
    assert_eq!(observations[2].venue_writes, 0);
    assert_eq!(observations[3].facts_for_order, 1);
    assert_eq!(observations[3].venue_writes, 0);
    assert_eq!(observations[4].facts_for_order, 2);
    assert_eq!(observations[4].venue_writes, 1);
    let kinds: Vec<TransportKind> = harness
        .facts_for(&order)
        .iter()
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff]
    );
    assert_eq!(harness.writer().claimed_count(), 1);
    assert_eq!(harness.writer().send_started_count(), 1);
    assert_eq!(harness.writer().sent_count(), 1);
    write_evidence(
        "i06-barrier-points",
        Json::object()
            .set("points", Json::array(points.iter().map(|p| Json::str(p.as_str())).collect()))
            .set(
                "facts_before_write",
                Json::array(observations.iter().map(|o| Json::int(o.facts_for_order as i64)).collect()),
            )
            .set("writes", Json::int(venue.write_count() as i64))
            .set("facts", facts_json(&harness.facts_for(&order))),
    );
}

// ---------------------------------------------------------------------------------------
// 2. STOP ACK before the claim: no new old-strategy send can start; B continues.
// ---------------------------------------------------------------------------------------

#[test]
fn stop_ack_before_claim_blocks_new_a_send_while_b_continues() {
    let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let venue = MockVenue::default();
    let barrier = RecordingBarrier::new(Some(WriterBarrierPoint::ClaimBefore), sink.clone(), venue.clone());
    let mut harness = Harness::new("claim-before", None);
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let config = writer_config(
        "claim-before",
        harness.core.auth_generation(),
        &harness.strategies,
        &venue,
        Some(barrier.clone()),
    );
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    // Control plane STOP A + durable revocation = the ACK precondition.
    let request = harness.default_stop_request(harness.strategies[0].as_str(), "cmd-stop-a-1");
    let revocation = harness.stop_with_durable_ack(&request);
    assert_eq!(revocation.strategy_tag, harness.strategies[0].as_str());
    barrier.release();
    harness.wait_until(Duration::from_secs(5), "A proven not sent", || {
        harness.facts_for(&a_order).len() == 1
    });
    // ACK-after: the old strategy's send never began (no wire bytes).
    let a_facts = harness.facts_for(&a_order);
    assert_eq!(a_facts.len(), 1);
    assert_eq!(a_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(a_facts[0].wire_digest, NotSentReason::StopClosed.wire_digest());
    let events = harness.pump();
    assert!(events
        .iter()
        .any(|event| event.event_type == myrmeon_core::event::DomainEventType::TransportInstalled));
    assert_eq!(
        harness
            .core
            .order(&a_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    // B is a different strategy on the same account/lane and keeps trading.
    let b_order = harness.admit(1, "100", "1");
    assert_eq!(
        harness.submit(&b_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "B send", || {
        harness.facts_for(&b_order).len() == 2
    });
    let b_kinds: Vec<TransportKind> = harness
        .facts_for(&b_order)
        .iter()
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        b_kinds,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff]
    );
    harness.pump();
    assert_eq!(
        harness
            .core
            .order(&b_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "SENT"
    );
    assert_eq!(venue.write_count(), 1, "only B reached the wire");
    write_evidence(
        "i06-stop-ack-before-claim",
        Json::object()
            .set("a_facts", facts_json(&a_facts))
            .set("b_facts", facts_json(&harness.facts_for(&b_order)))
            .set("venue_writes", Json::int(venue.write_count() as i64))
            .set("revocation", revocation.to_json()),
    );
}

// ---------------------------------------------------------------------------------------
// 3. STOP between claim and actual send start: still provably not sent (no wire bytes).
// ---------------------------------------------------------------------------------------

#[test]
fn stop_between_claim_and_actual_send_start_prevents_send() {
    let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let venue = MockVenue::default();
    let barrier = RecordingBarrier::new(
        Some(WriterBarrierPoint::ClaimAfterSendBefore),
        sink.clone(),
        venue.clone(),
    );
    let mut harness = Harness::new("claim-after", None);
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let config = writer_config(
        "claim-after",
        harness.core.auth_generation(),
        &harness.strategies,
        &venue,
        Some(barrier.clone()),
    );
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    // The order is claimed but no WRITER_STARTED / wire bytes exist yet.
    assert_eq!(harness.writer().claimed_count(), 1);
    assert_eq!(harness.writer().send_started_count(), 0);
    let request = harness.default_stop_request(harness.strategies[0].as_str(), "cmd-stop-a-2");
    harness.stop_with_durable_ack(&request);
    barrier.release();
    harness.wait_until(Duration::from_secs(5), "A proven not sent", || {
        harness.facts_for(&a_order).len() == 1
    });
    let a_facts = harness.facts_for(&a_order);
    assert_eq!(a_facts.len(), 1);
    assert_eq!(a_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(venue.write_count(), 0, "actual local send never started");
    assert_eq!(harness.writer().send_started_count(), 0);
    assert!(!barrier
        .points()
        .contains(&WriterBarrierPoint::Sending));
    harness.pump();
    assert_eq!(
        harness
            .core
            .order(&a_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    write_evidence(
        "i06-stop-between-claim-and-send",
        Json::object()
            .set("facts", facts_json(&a_facts))
            .set("venue_writes", Json::int(venue.write_count() as i64))
            .set("barrier_points", Json::array(
                barrier
                    .points()
                    .iter()
                    .map(|p| Json::str(p.as_str()))
                    .collect(),
            )),
    );
}

// ---------------------------------------------------------------------------------------
// 4. In-flight actual send is never retracted by the ACK; new send is blocked; late
//    fill/report still installs exactly once.
// ---------------------------------------------------------------------------------------

#[test]
fn in_flight_send_is_not_retracted_and_new_send_is_blocked() {
    let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let venue = MockVenue::default();
    let barrier = RecordingBarrier::new(Some(WriterBarrierPoint::Sending), sink.clone(), venue.clone());
    let mut harness = Harness::new("sending", None);
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let config = writer_config(
        "sending",
        harness.core.auth_generation(),
        &harness.strategies,
        &venue,
        Some(barrier.clone()),
    );
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    // Actual local send already began (WRITER_STARTED emitted), write is in flight.
    assert_eq!(harness.writer().send_started_count(), 1);
    let request = harness.default_stop_request(harness.strategies[0].as_str(), "cmd-stop-a-3");
    harness.stop_with_durable_ack(&request);
    barrier.release();
    harness.wait_until(Duration::from_secs(5), "A handoff", || {
        harness.facts_for(&a_order).len() == 2
    });
    let a_facts = harness.facts_for(&a_order);
    let kinds: Vec<TransportKind> = a_facts.iter().map(|fact| fact.kind).collect();
    assert_eq!(
        kinds,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff],
        "an already-started send is never un-sent by STOP"
    );
    assert_eq!(venue.write_count(), 1);
    harness.pump();
    // Late verifiable fill installs exactly once on the sent order.
    let fill = harness.report(&a_order, VenueReportKind::Filled, "1");
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    // A repeated identical fill report is an exact duplicate no-op.
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    assert_eq!(
        harness
            .core
            .order(&a_order.logical_order_id)
            .unwrap()
            .filled_qty
            .to_canonical(),
        "1"
    );
    assert_eq!(
        harness
            .core
            .order(&a_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "FILLED"
    );
    // A NEW order of the stopped strategy cannot begin a send; B can.
    let new_a = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&new_a),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "new A proven not sent", || {
        harness.facts_for(&new_a).len() == 1
    });
    assert_eq!(
        harness.facts_for(&new_a)[0].kind,
        TransportKind::ProvenNotSent
    );
    let b_order = harness.admit(1, "100", "1");
    assert_eq!(
        harness.submit(&b_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "B send", || {
        harness.facts_for(&b_order).len() == 2
    });
    harness.pump();
    assert_eq!(venue.write_count(), 2, "A in-flight + B; never the new A order");
    write_evidence(
        "i06-in-flight-send",
        Json::object()
            .set("a_facts", facts_json(&a_facts))
            .set("new_a_facts", facts_json(&harness.facts_for(&new_a)))
            .set("b_facts", facts_json(&harness.facts_for(&b_order)))
            .set("venue_writes", Json::int(venue.write_count() as i64)),
    );
}

// ---------------------------------------------------------------------------------------
// 5. Handoff-after barrier: outcome facts complete; late reports install; new sends blocked.
// ---------------------------------------------------------------------------------------

#[test]
fn handoff_after_barrier_keeps_outcome_facts_and_late_reports() {
    let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let venue = MockVenue::default();
    let barrier = RecordingBarrier::new(
        Some(WriterBarrierPoint::HandoffAfter),
        sink.clone(),
        venue.clone(),
    );
    let mut harness = Harness::new("handoff-after", None);
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let config = writer_config(
        "handoff-after",
        harness.core.auth_generation(),
        &harness.strategies,
        &venue,
        Some(barrier.clone()),
    );
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    assert_eq!(harness.facts_for(&a_order).len(), 2);
    assert_eq!(venue.write_count(), 1);
    harness.pump();
    let request = harness.default_stop_request(harness.strategies[0].as_str(), "cmd-stop-a-4");
    harness.stop_with_durable_ack(&request);
    barrier.release();
    // A late partial fill after the handoff/STOP keeps installing.
    let fill = harness.report(&a_order, VenueReportKind::PartiallyFilled, "0.5");
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    let entry = harness.core.order(&a_order.logical_order_id).unwrap();
    assert_eq!(entry.filled_qty.to_canonical(), "0.5");
    assert!(entry.is_open());
    // New A order is blocked; B continues.
    let new_a = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&new_a),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "new A proven not sent", || {
        harness.facts_for(&new_a).len() == 1
    });
    assert_eq!(
        harness.facts_for(&new_a)[0].kind,
        TransportKind::ProvenNotSent
    );
    let b_order = harness.admit(1, "100", "1");
    assert_eq!(
        harness.submit(&b_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "B send", || {
        harness.facts_for(&b_order).len() == 2
    });
}

// ---------------------------------------------------------------------------------------
// 6. Wrong tag / old generation / wrong domain / missing permission never clear a STOP.
// ---------------------------------------------------------------------------------------

#[test]
fn wrong_tag_old_auth_wrong_domain_and_permission_cannot_clear_or_weaken_stop() {
    let mut harness = Harness::new("control-validation", None);
    let tag_a = harness.strategies[0].as_str().to_string();
    let tag_b = harness.strategies[1].as_str().to_string();
    let current = harness.writer().auth_generation();

    // Wrong tag: not authorized on this lane -> nothing changes.
    let wrong_tag = harness.stop_request("strategy-unknown", ControlPermission::StopStrategy, current, RISK_DOMAIN, "cmd-wrong-tag");
    assert_eq!(
        harness.writer().stop_strategy_control(&wrong_tag),
        Err(StopRejected::UnauthorizedStrategy {
            tag: "strategy-unknown".into()
        })
    );
    // Missing/incorrect permission.
    let wrong_permission = harness.stop_request(&tag_a, ControlPermission::StopLane, current, RISK_DOMAIN, "cmd-perm");
    assert!(matches!(
        harness.writer().stop_strategy_control(&wrong_permission),
        Err(StopRejected::PermissionDenied { .. })
    ));
    // Wrong target risk domain.
    let wrong_domain = harness.stop_request(&tag_a, ControlPermission::StopStrategy, current, "risk-other", "cmd-domain");
    assert!(matches!(
        harness.writer().stop_strategy_control(&wrong_domain),
        Err(StopRejected::RiskDomainMismatch { .. })
    ));
    // Old/stale authorization generation.
    let old_auth = harness.stop_request(&tag_a, ControlPermission::StopStrategy, current + 1, RISK_DOMAIN, "cmd-stale");
    assert!(matches!(
        harness.writer().stop_strategy_control(&old_auth),
        Err(StopRejected::StaleAuthGeneration { .. })
    ));
    // Foreign logical session.
    let mut foreign_session = harness.default_stop_request(&tag_a, "cmd-session");
    foreign_session.authenticated_session = "another-service-session".into();
    assert!(matches!(
        harness.writer().stop_strategy_control(&foreign_session),
        Err(StopRejected::SessionMismatch { .. })
    ));
    // Foreign writer capability.
    let mut foreign_capability = harness.default_stop_request(&tag_a, "cmd-cap");
    foreign_capability.writer_capability = "other-venue-connection".into();
    assert!(matches!(
        harness.writer().stop_strategy_control(&foreign_capability),
        Err(StopRejected::WriterCapabilityMismatch { .. })
    ));
    // Empty tag.
    let empty_tag = harness.default_stop_request("   ", "cmd-empty");
    assert_eq!(
        harness.writer().stop_strategy_control(&empty_tag),
        Err(StopRejected::EmptyStrategyTag)
    );
    // All rejected attempts changed nothing: A and B still send.
    assert!(!harness.writer().is_strategy_stopped(&harness.strategies[0]));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "A send", || {
        harness.facts_for(&a_order).len() == 2
    });
    harness.pump();

    // A real STOP A closes only A. A repeated STOP is idempotent (same scoped record).
    let request = harness.default_stop_request(&tag_a, "cmd-stop-a-5");
    let first = harness.writer().stop_strategy_control(&request).unwrap();
    let second = harness.writer().stop_strategy_control(&request).unwrap();
    assert_eq!(first.revocation.strategy_tag, second.revocation.strategy_tag);
    assert!(harness.writer().is_strategy_stopped(&harness.strategies[0]));
    assert!(!harness.writer().is_strategy_stopped(&harness.strategies[1]));
    // Attempting to clear with a wrong-target request never reopens A.
    let clear_attempt = harness.stop_request(&tag_b, ControlPermission::StopStrategy, current, "risk-other", "cmd-clear");
    assert!(harness.writer().stop_strategy_control(&clear_attempt).is_err());
    assert!(harness.writer().is_strategy_stopped(&harness.strategies[0]));
    // Wrong-tag STOP cannot stop B either.
    let wrong_b = harness.stop_request("strategy-unknown", ControlPermission::StopStrategy, current, RISK_DOMAIN, "cmd-bad");
    assert!(harness.writer().stop_strategy_control(&wrong_b).is_err());
    assert!(!harness.writer().is_strategy_stopped(&harness.strategies[1]));
    let b_order = harness.admit(1, "100", "1");
    assert_eq!(
        harness.submit(&b_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "B continues", || {
        harness.facts_for(&b_order).len() == 2
    });
    // The request/revocation JSON contract round-trips.
    let encoded = request.to_json();
    assert_eq!(StrategyStopRequest::from_json(&encoded).unwrap(), request);
    let revocation_json = first.revocation.to_json();
    assert_eq!(
        gateway::StrategyRevocation::from_json(&revocation_json).unwrap(),
        first.revocation
    );
    assert_eq!(
        gateway::StopRejected::StaleAuthGeneration { current: 2, observed: 1 }
            .to_json()
            .str_field("code")
            .unwrap(),
        "STALE_AUTH_GENERATION"
    );
    write_evidence(
        "i06-control-validation",
        Json::object()
            .set("stop_scope", harness.writer().stop_scope_json())
            .set("revocation", revocation_json),
    );
}

// ---------------------------------------------------------------------------------------
// 7. Durable revocation survives restart under a new session/generation/capability.
// ---------------------------------------------------------------------------------------

#[test]
fn durable_revocation_survives_restart_and_fails_closed_on_corruption() {
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("crate dir")
                .join("target")
        });
    let evidence_root = root.join("r1-i06-revocations").join(format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = evidence_root.join("strategy-revocations.jsonl");
    let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let venue = MockVenue::default();
    // ---- first service epoch: stop A and persist the durable revocation ----
    let config = writer_config(
        "restart-1",
        1,
        &[StrategyId::new("strategy-a").unwrap(), StrategyId::new("strategy-b").unwrap()],
        &venue,
        None,
    );
    let sink1 = sink.clone();
    let mut writer1 = GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        AuthorityClockHandle::new("boot-r1-i06-restart-1"),
        Box::new(move |event| {
            sink1.lock().unwrap().push(event);
        }),
    );
    let request = StrategyStopRequest {
        command_id: "cmd-durable-1".into(),
        strategy_tag: "strategy-a".into(),
        authenticated_session: writer1.logical_session().to_string(),
        auth_generation: writer1.auth_generation(),
        writer_capability: writer1.writer_capability().to_string(),
        target_risk_domain: RiskDomainId::new(RISK_DOMAIN).unwrap(),
        permission: ControlPermission::StopStrategy,
        reason: "durable-stop".into(),
    };
    let outcome = writer1.stop_strategy_control(&request).unwrap();
    gateway::persist_revocation(&path, &outcome.revocation).unwrap();
    writer1.shutdown();

    // ---- restart: new session, new capability, new auth generation ----
    let records = gateway::load_revocations(&path).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].strategy_tag, "strategy-a");
    let mut config = writer_config(
        "restart-2",
        2,
        &[StrategyId::new("strategy-a").unwrap(), StrategyId::new("strategy-b").unwrap()],
        &venue,
        None,
    );
    config.logical_session = "trading-service-ep2".into();
    config.writer_capability = "venue-cap-2".into();
    let sink2 = sink.clone();
    let writer2 = GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        AuthorityClockHandle::new("boot-r1-i06-restart-2"),
        Box::new(move |event| {
            sink2.lock().unwrap().push(event);
        }),
    );
    assert!(writer2.logical_session() != writer1_session(&path));
    let mut foreign=records[0].clone();
    foreign.risk_domain=myrmeon_core::ids::RiskDomainId::new("another-account").unwrap();
    foreign.strategy_tag="strategy-b".into();
    let (count,tags)=writer2.install_revocations_with_tags(&[foreign,records[0].clone()]);
    assert_eq!(count,1);
    assert_eq!(tags.into_iter().collect::<Vec<_>>(),["strategy-a"]);
    assert!(writer2.is_strategy_stopped(&StrategyId::new("strategy-a").unwrap()));
    assert!(!writer2.is_strategy_stopped(&StrategyId::new("strategy-b").unwrap()));
    // A's queued order is proved locally not sent; B's order goes out.
    let descriptor = descriptor_for(
        "dom-r1-i06",
        RISK_DOMAIN,
        Mode::Paper,
        "sim",
        "acct-r1-i06",
        INSTRUMENT,
        Product::Spot,
        &[BASE, QUOTE],
    )
    .unwrap();
    let core_config = EconomicCoreConfig {
        descriptor,
        base: asset(BASE),
        quote: asset(QUOTE),
        fee_bps: Bps(10),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(cash("100000")),
        client_namespace: "r1.i06.restart".into(),
        logical_run: LogicalRunId::new("r1-i06-run").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 60_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let clock = AuthorityClockHandle::new("boot-r1-i06-restart-2");
    let mut core = EconomicCore::new(core_config, TimelineId::new("tl-r1-i06").unwrap()).unwrap();
    core.install_balance(&asset(QUOTE), cash("10000")).unwrap();
    // The restarted writer session was re-authorized under generation 2.
    core.set_auth_generation(2);
    let strategy_a = StrategyId::new("strategy-a").unwrap();
    let strategy_b = StrategyId::new("strategy-b").unwrap();
    core.allocate(&strategy_a, &asset(QUOTE), cash("5000")).unwrap();
    core.allocate(&strategy_b, &asset(QUOTE), cash("5000")).unwrap();
    let timeline = TimelineId::new("tl-r1-i06").unwrap();
    let logical = LogicalTime::new(timeline.clone(), 1_000);
    let mut slot = 0u32;
    let mut make = |strategy: &StrategyId| {
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("r1-i06-run").unwrap(),
            scope: ScopeId::new(format!("sim-{INSTRUMENT}")).unwrap(),
            schedule_digest: Digest::of(b"restart-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        slot += 1;
        let decision_key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref(&format!("sim-{INSTRUMENT}"), slot as u64, &timeline).unwrap();
        let proposal = proposal_for(
            decision_key,
            trigger,
            cut,
            strategy.clone(),
            LogicalRunId::new("r1-i06-run").unwrap(),
            2,
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new(INSTRUMENT).unwrap(),
                product: Product::Spot,
                side: Side::Buy,
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
        );
        let receipt = core
            .admit(&proposal, &logical, &clock.now(), Some(Price::parse("100").unwrap()))
            .unwrap();
        receipt.order_refs[0].clone()
    };
    let a_order = make(&strategy_a);
    let b_order = make(&strategy_b);
    assert!(writer2.submit(a_order.clone(), clock.now().ticks_ns));
    assert!(writer2.submit(b_order.clone(), clock.now().ticks_ns));
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && sink.lock().unwrap().len() < 3 {
        std::thread::sleep(Duration::from_millis(2));
    }
    let facts: Vec<TransportFact> = sink
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            GatewayEvent::Fact(fact) => Some(fact.clone()),
            _ => None,
        })
        .collect();
    let a_facts: Vec<&TransportFact> = facts
        .iter()
        .filter(|fact| fact.logical_order_id == a_order.logical_order_id)
        .collect();
    assert_eq!(a_facts.len(), 1);
    assert_eq!(a_facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(
        facts
            .iter()
            .filter(|fact| fact.logical_order_id == b_order.logical_order_id)
            .count(),
        2
    );
    assert_eq!(venue.write_count(), 1);
    // A corrupt/missing durable control state must be surfaced, not silently ignored.
    std::fs::write(&path, b"{not json}\n").unwrap();
    assert!(gateway::load_revocations(&path).is_err());
    let missing = evidence_root.join("does-not-exist.jsonl");
    assert!(gateway::load_revocations(&missing).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&evidence_root);
}

fn writer1_session(path: &std::path::Path) -> String {
    // The first epoch's session identity is what a fresh writer would not equal; this
    // helper exists to make the restart-scope assertion explicit without capturing a
    // dropped writer.
    let _ = path;
    "trading-service-ep1-restart-1".to_string()
}

// ---------------------------------------------------------------------------------------
// 8. Slow connection / no business lock: STOP, status and submit never wait for the wire.
// ---------------------------------------------------------------------------------------

#[test]
fn slow_connection_does_not_delay_control_stop_or_status() {
    let venue = BlockingVenue::default();
    let mut harness = Harness::new("slow-connection", None);
    harness.writer.as_mut().map(|writer| writer.shutdown());
    let mut config = GatewayWriterConfig::new(
        format!("{WRITER_ID_PREFIX}-r1-i06-slow-{}", std::process::id()),
        Mode::Paper,
        "acct-r1-i06",
        "mock://r1-i06-slow",
    );
    config.rate_capacity = 1000;
    config.rate_refill_per_second = 1000;
    config.initial_auth_generation = harness.core.auth_generation();
    config.queue_capacity = 64;
    config.risk_domain = Some(RiskDomainId::new(RISK_DOMAIN).unwrap());
    config.authorized_strategies = harness
        .strategies
        .iter()
        .map(|strategy| strategy.as_str().to_string())
        .collect();
    config.logical_session = "trading-service-ep1-slow".into();
    config.writer_capability = venue.capability();
    let sink_for_writer = harness.sink.clone();
    harness.writer = Some(GatewayWriter::spawn(
        config,
        Arc::new(venue.clone()),
        harness.clock.clone(),
        Box::new(move |event| {
            sink_for_writer.lock().unwrap().push(event);
        }),
    ));
    let a_order = harness.admit(0, "100", "1");
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(venue.wait_entered(Duration::from_secs(5)), "write in flight");
    // The wire write is blocked; STOP B must not wait for it.
    let request = harness.default_stop_request(harness.strategies[1].as_str(), "cmd-stop-b-slow");
    let started = Instant::now();
    let outcome = harness
        .writer()
        .stop_strategy_control(&request)
        .expect("stop B accepted during slow write");
    let stop_elapsed = started.elapsed();
    assert!(
        stop_elapsed < Duration::from_millis(500),
        "STOP waited for the network write: {stop_elapsed:?}"
    );
    gateway::persist_revocation(&harness.evidence_dir.join("revocations.jsonl"), &outcome.revocation)
        .unwrap();
    assert_eq!(outcome.revocation.strategy_tag, harness.strategies[1].as_str());
    // Status reads / submit calls are also lock-free relative to the network write.
    let status = harness.writer().stop_scope_json();
    assert!(status.get("claimed").is_some());
    let b_order = harness.admit(1, "100", "1");
    let submit_started = Instant::now();
    assert_eq!(
        harness.submit(&b_order),
        gateway::SubmitAttemptOutcome::PendingHandoff
    );
    assert!(submit_started.elapsed() < Duration::from_millis(500));
    venue.release();
    // The in-flight A write completes; B's queued order is proved locally not sent.
    harness.wait_until(Duration::from_secs(5), "A handoff", || {
        harness.facts_for(&a_order).len() == 2
    });
    harness.wait_until(Duration::from_secs(5), "B proved not sent", || {
        harness.facts_for(&b_order).len() == 1
    });
    assert_eq!(
        harness.facts_for(&b_order)[0].kind,
        TransportKind::ProvenNotSent
    );
    assert_eq!(venue.write_count(), 1);
    write_evidence(
        "i06-slow-connection",
        Json::object()
            .set(
                "stop_elapsed_ns",
                Json::int(stop_elapsed.as_nanos().min(i64::MAX as u128) as i64),
            )
            .set("venue_writes", Json::int(venue.write_count() as i64))
            .set("status", status),
    );
}

// ---------------------------------------------------------------------------------------
// 9. I04 gateway submit outcomes: queue refusal is provably not enqueued and can be
//    sealed so no later blind retry produces wire bytes.
// ---------------------------------------------------------------------------------------

#[test]
fn refused_submit_is_provably_not_enqueued_and_sealing_blocks_retry() {
    let mut harness = Harness::new("submit-refused", None);
    let a_order = harness.admit(0, "100", "1");
    harness.writer.as_mut().unwrap().shutdown();
    match harness.submit(&a_order) {
        gateway::SubmitAttemptOutcome::NeverEnqueued(gateway::SubmitRefused::WriterClosed) => {}
        other => panic!("expected WriterClosed, got {other:?}"),
    }
    // The trusted Core installs the proof-based disposition and the Service seals the
    // identity; a later (blind) retry can never produce wire bytes.
    let receipt = harness
        .core
        .install_local_not_sent(
            &a_order.logical_order_id,
            myrmeon_core::core::LocalNotSentReason::WriterChannelClosed,
            &Json::object().set("detail", Json::str("writer closed before enqueue")),
            &harness.logical.clone(),
            &harness.clock.now(),
        )
        .unwrap();
    assert!(receipt.released.is_positive());
    assert_eq!(
        harness
            .core
            .order(&a_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    assert!(harness.writer().seal_order(a_order.logical_order_id));
    assert_eq!(
        harness.submit(&a_order),
        gateway::SubmitAttemptOutcome::Sealed
    );
    assert_eq!(harness.venue.write_count(), 0);
}

#[test]
#[ignore = "run with tools/verify_gateway_partial_stop.py and its independent peer"]
fn scoped_partial_stop_independent_peer() {
    use myrmeon_runtime::adapter::{VenueAdapter,VenueAdapterConfig};
    let directory=PathBuf::from(std::env::var_os("MYRMEON_FINANCE_GATE_DIR").unwrap());
    let address=std::env::var("MYRMEON_FINANCE_GATE_ADDR").unwrap();
    let adapter=VenueAdapter::connect(&VenueAdapterConfig::new(address,"final-audit-local-peer","boot","svc"),Box::new(|_|true)).unwrap();
    let mut h=Harness::new("final-partial-scoped-stop",None);
    h.writer.as_mut().unwrap().shutdown();
    let barrier=RecordingBarrier::new(Some(WriterBarrierPoint::Sending),h.sink.clone(),h.venue.clone());
    let mut config=writer_config("final-partial-scoped-stop",h.core.auth_generation(),&h.strategies,&h.venue,Some(barrier.clone()));
    config.writer_capability=adapter.capability();
    let sink=h.sink.clone();
    h.writer=Some(GatewayWriter::spawn(config,adapter.transport(),h.clock.clone(),Box::new(move|event|sink.lock().unwrap().push(event))));
    let a_started=h.admit(0,"100","1");
    let a_other=h.admit(0,"100","1");
    let b=h.admit(1,"100","1");
    h.submit(&a_started);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    h.wait_until(Duration::from_secs(7),"independent peer records exactly 4 header bytes before STOP",||directory.join("prefix-ready").is_file());
    h.pump();
    assert!(h.core.order(&a_started.logical_order_id).unwrap().writer_started);
    assert!(!h.core.order(&a_started.logical_order_id).unwrap().handed_off);
    let request=h.default_stop_request(h.strategies[0].as_str(),"partial-scoped-control");
    let revocation=h.stop_with_durable_ack(&request);
    let path=h.evidence_dir.join("strategy-revocations.jsonl");
    let readback=gateway::load_revocations(&path).unwrap();
    assert_eq!(readback.len(),1);
    assert_eq!(readback[0].command_id,revocation.command_id);
    assert_eq!(readback[0].strategy_tag,h.strategies[0].as_str());
    std::fs::copy(path,directory.join("revocation.jsonl")).unwrap();
    std::fs::write(directory.join("stop-ack"),b"scoped STOP durable and exact record read back").unwrap();
    // A already exposed a prefix. B must use a clean socket to the same venue instance.
    h.submit(&a_other);
    h.submit(&b);
    barrier.release();
    h.wait_until(Duration::from_secs(6),"all expected dispositions",||
        h.facts_for(&a_started).len()==2 && h.facts_for(&a_other).len()==1 && h.facts_for(&b).len()==2);
    let a_facts=h.facts_for(&a_started);
    let blocked_facts=h.facts_for(&a_other);
    let b_facts=h.facts_for(&b);
    assert_eq!(a_facts.iter().map(|f|f.kind).collect::<Vec<_>>(),[TransportKind::WriterStarted,TransportKind::PossiblySent]);
    assert_eq!(blocked_facts[0].kind,TransportKind::ProvenNotSent);
    assert_eq!(b_facts.iter().map(|f|f.kind).collect::<Vec<_>>(),[TransportKind::WriterStarted,TransportKind::HandedOff]);
    h.pump();
    assert!(h.core.order(&a_other.logical_order_id).unwrap().reserved_cash.is_zero());
    let partial = h.core.order(&a_started.logical_order_id).unwrap();
    assert_eq!(partial.state.as_str(), "UNKNOWN");
    assert!(partial.reserved_cash.is_positive() && !partial.handed_off);
    let held = partial.reserved_cash.to_string();
    // Re-offering either revoked ticket must never cause another socket attempt.
    h.submit(&a_started);
    h.submit(&a_other);
    let record=Json::object().set("partial_state", Json::str("UNKNOWN")).set("partial_reserved_cash", Json::str(held)).set("already_started",Json::str(a_started.logical_order_id.hex()))
        .set("stopped_new",Json::str(a_other.logical_order_id.hex())).set("unaffected_b",Json::str(b.logical_order_id.hex()))
        .set("started_facts",facts_json(&a_facts)).set("stopped_facts",facts_json(&blocked_facts))
        .set("b_facts",facts_json(&b_facts)).set("revocation",revocation.to_json());
    std::fs::write(directory.join("local.json"),record.canonical_string()).unwrap();
    h.writer.as_mut().unwrap().shutdown();
    drop(adapter);
    println!("case=partial_scoped_stop actual_writer_pid={} peer_received_header_before_stop=true first_fact_installed_before_ack=true durable_scope={} old_started=UNKNOWN stopped_new=PROVEN_NOT_SENT unaffected_b=HANDED_OFF",std::process::id(),readback[0].strategy_tag);
}

fn tcp_witness(
    name: &str,
    point: WriterBarrierPoint,
) -> (
    Harness,
    Arc<RecordingBarrier>,
    myrmeon_runtime::adapter::VenueAdapter,
    std::thread::JoinHandle<Vec<u8>>,
) {
    use myrmeon_platform::ipc::{read_frame, write_frame};
    use myrmeon_runtime::adapter::{VenueAdapter, VenueAdapterConfig};
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        assert_eq!(
            read_frame(&mut stream).unwrap().str_field("type").unwrap(),
            "HELLO"
        );
        write_frame(
            &mut stream,
            &Json::object().set("type", Json::str("WELCOME")),
        )
        .unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let adapter = VenueAdapter::connect(
        &VenueAdapterConfig::new(address, "local-witness", "boot", "svc"),
        Box::new(|_| true),
    )
    .unwrap();
    let mut h = Harness::new(name, None);
    h.writer.as_mut().unwrap().shutdown();
    let barrier = RecordingBarrier::new(Some(point), h.sink.clone(), h.venue.clone());
    let mut config = writer_config(
        name,
        h.core.auth_generation(),
        &h.strategies,
        &h.venue,
        Some(barrier.clone()),
    );
    config.writer_capability = adapter.capability();
    let log = h.sink.clone();
    h.writer = Some(GatewayWriter::spawn(
        config,
        adapter.transport(),
        h.clock.clone(),
        Box::new(move |event| log.lock().unwrap().push(event)),
    ));
    (h, barrier, adapter, peer)
}

/// Independent receiver captures every post-handshake byte, before order parsing or dedup.
#[test]
fn b2_scoped_stop_at_socket_boundary_preserves_other_strategy_bytes() {
    let (mut h, barrier, adapter, peer) =
        tcp_witness("b2-wire", WriterBarrierPoint::BeforeFirstWrite);
    let a = h.admit(0, "100", "1");
    let b = h.admit(1, "100", "1");
    h.submit(&a);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    let stop = h.default_stop_request(h.strategies[0].as_str(), "boundary-stop");
    h.stop_with_durable_ack(&stop);
    barrier.release();
    h.submit(&b);
    h.wait_until(Duration::from_secs(5), "B handoff", || {
        h.facts_for(&b).len() == 2
    });
    assert_eq!(
        h.facts_for(&a).iter().map(|f| f.kind).collect::<Vec<_>>(),
        vec![TransportKind::ProvenNotSent]
    );
    h.writer.as_mut().unwrap().shutdown();
    drop(adapter);
    let bytes = peer.join().unwrap();
    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(
        bytes.len(),
        4 + len,
        "independent peer saw extra or partial bytes"
    );
    let msg = Json::parse(std::str::from_utf8(&bytes[4..]).unwrap()).unwrap();
    assert_eq!(
        msg.str_field("logical_order_id").unwrap(),
        b.logical_order_id.hex()
    );
    println!(
        "B2 peer bytes={} complete_frames=1 strategy_A_bytes=0 B_order={}",
        bytes.len(),
        b.logical_order_id.hex()
    );
}

#[test]
fn b2_connection_loss_after_header_retains_unknown_reservation() {
    let (mut h, barrier, adapter, peer) = tcp_witness("b2-prefix", WriterBarrierPoint::Sending);
    let order = h.admit(0, "100", "1");
    h.submit(&order);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    drop(adapter);
    let bytes = peer.join().unwrap();
    assert_eq!(bytes.len(), 4);
    assert!(u32::from_be_bytes(bytes.try_into().unwrap()) > 0);
    barrier.release();
    h.wait_until(Duration::from_secs(5), "partial handoff", || {
        h.facts_for(&order).len() == 2
    });
    assert_eq!(
        h.facts_for(&order)
            .iter()
            .map(|f| f.kind)
            .collect::<Vec<_>>(),
        vec![TransportKind::WriterStarted, TransportKind::PossiblySent]
    );
    h.pump();
    let entry = h.core.order(&order.logical_order_id).unwrap();
    assert_eq!(entry.state.as_str(), "UNKNOWN");
    assert!(entry.reserved_cash.is_positive());
    assert!(!entry.handed_off && entry.fills.is_empty());
    h.submit(&order);
    h.writer.as_mut().unwrap().shutdown();
    assert_eq!(
        h.facts_for(&order)
            .iter()
            .filter(|f| f.kind == TransportKind::WriterStarted)
            .count(),
        1
    );
    println!("B2 independent peer prefix=4 body=0 complete_orders=0 accepted=0 core=UNKNOWN reservation=held send_attempts=1");
}

#[test]
fn reauthorizing_a_new_worker_does_not_revive_a_paused_old_send() {
    let (mut h,barrier,adapter,peer)=tcp_witness("scoped-regrant",WriterBarrierPoint::BeforeFirstWrite);
    let old=h.admit(0,"100","1");
    h.submit(&old);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    let stop=h.default_stop_request(h.strategies[0].as_str(),"replace-worker");
    h.stop_with_durable_ack(&stop);
    let target=gateway::StopTarget::strategy(&h.strategies[0]);
    h.writer().resume_with_authority(target,&h.writer().authority("new-worker-grant")).unwrap();
    let new=h.admit(0,"101","1");
    h.submit(&new);
    barrier.release();
    h.wait_until(Duration::from_secs(5),"new grant handoff",||h.facts_for(&new).len()==2);
    h.writer.as_mut().unwrap().shutdown();
    drop(adapter);
    let bytes=peer.join().unwrap();
    let n=u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    assert_eq!(bytes.len(),n+4);
    let frame=Json::parse(std::str::from_utf8(&bytes[4..]).unwrap()).unwrap();
    assert_eq!(frame.str_field("logical_order_id").unwrap(),new.logical_order_id.hex());
    assert_eq!(h.facts_for(&old).iter().map(|f|f.kind).collect::<Vec<_>>(),[TransportKind::ProvenNotSent]);
    println!("scoped regrant: old prefix=0 independent receiver saw only new logical order");
}
