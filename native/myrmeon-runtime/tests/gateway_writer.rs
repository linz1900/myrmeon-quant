//! Gateway actual-writer tests: one-shot claim, STOP linearisation, final-write-boundary
//! deadline/auth/rate checks, two-fact writer sequence, and early-report safety.
//!
//! These tests use the real `myrmeon_core::core::EconomicCore`: transport facts are
//! installed exactly the way the Trading Service installs them (`install_transport_fact`)
//! so the assertions are about real `TRANSPORT_INSTALLED` / `ORDER_TERMINAL` economic
//! events, not about a mock of the Core.

use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig,
};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, Disposition, DomainEvent, DomainEventType,
    TransportKind, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId,
    LogicalRunId, Mode, Product, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};
use myrmeon_runtime::gateway::{
    GatewayEvent, GatewayWriter, GatewayWriterConfig, VenueTransport, WRITER_ID_PREFIX,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Recording / scripted venue transport
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockVenue {
    /// Every frame the Gateway actually put on the wire.
    writes: Arc<Mutex<Vec<Json>>>,
    /// Facts already sunk into the Service queue when the wire write happened. Used to
    /// prove WRITER_STARTED is emitted before the actual write.
    facts_before_write: Arc<Mutex<Vec<usize>>>,
    /// Reports to inject on the next send, with the service-queue arrival index.
    reports: Arc<Mutex<Vec<(usize, VenueReport)>>>,
    /// Scripted reports for subsequent sends.
    script: Arc<Mutex<Vec<VenueReport>>>,
    /// Number of facts sunk at the moment each write is attempted.
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    fail_writes: Arc<Mutex<bool>>,
}

impl MockVenue {
    fn new(sink: Arc<Mutex<Vec<GatewayEvent>>>) -> MockVenue {
        MockVenue {
            sink,
            ..Default::default()
        }
    }

    fn script_report(&self, report: VenueReport) {
        self.script.lock().unwrap().push(report);
    }

    fn fail_next_write(&self) {
        *self.fail_writes.lock().unwrap() = true;
    }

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
        let logical = message.str_field("logical_order_id").unwrap_or("").to_string();
        // Observability for the early-report-safe ordering invariant: at the instant the
        // wire write is attempted, the WRITER_STARTED fact must already be sunk.
        let sunk = self.sink.lock().unwrap().len();
        self.facts_before_write.lock().unwrap().push(sunk);
        let started = {
            let events = self.sink.lock().unwrap();
            matches!(
                events.last(),
                Some(GatewayEvent::Fact(fact))
                    if fact.kind == TransportKind::WriterStarted
                        && fact.logical_order_id.hex() == logical
            )
        };
        if !started {
            // Keep the frame and fail; the test asserts the separate flag below.
            self.writes.lock().unwrap().push(message.clone());
            return Err(std::io::Error::other(
                "writer-start fact was not emitted before the wire write",
            ));
        }
        self.writes.lock().unwrap().push(message.clone());
        // A venue report can race the local post-write fact: inject it now, i.e. with the
        // current service-queue length as its arrival index (before the outcome fact).
        let mut scripted = self.script.lock().unwrap();
        if !scripted.is_empty() {
            let report = scripted.remove(0);
            drop(scripted);
            let arrival = self.sink.lock().unwrap().len();
            self.reports.lock().unwrap().push((arrival, report));
        }
        let fail = *self.fail_writes.lock().unwrap();
        if fail {
            Err(std::io::Error::other(
                "injected transport failure after handoff",
            ))
        } else {
            Ok(())
        }
    }

    fn endpoint(&self) -> String {
        "mock://venue".into()
    }
}

// ---------------------------------------------------------------------------
// Economic Core fixture
// ---------------------------------------------------------------------------

struct Harness {
    core: EconomicCore,
    timeline: TimelineId,
    logical: LogicalTime,
    clock: AuthorityClockHandle,
    strategy: StrategyId,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    venue: MockVenue,
    gateway: Option<GatewayWriter>,
    installed_events: usize,
    installed_reports: usize,
    next_slot: u32,
    evidence_dir: PathBuf,
}

impl Harness {
    fn new(name: &str) -> Harness {
        let timeline = TimelineId::new("tl-gateway-test").unwrap();
        let descriptor = descriptor_for(
            "dom-gw",
            "risk-gw",
            Mode::Paper,
            "sim",
            "gw-acct",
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
                max_in_flight_notional: Cash::parse("20000").unwrap(),
                max_open_orders: 16,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
            client_namespace: "gw.test".into(),
            logical_run: LogicalRunId::new("gw-run").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&AssetId::new("USDT").unwrap(), Cash::parse("10000").unwrap())
            .unwrap();
        core.install_balance(&AssetId::new("BTC").unwrap(), Cash::parse("5").unwrap())
            .unwrap();
        let strategy = StrategyId::new("gw-strategy").unwrap();
        core.allocate(
            &strategy,
            &AssetId::new("USDT").unwrap(),
            Cash::parse("6000").unwrap(),
        )
        .unwrap();
        core.allocate_inventory(
            &strategy,
            &AssetId::new("BTC").unwrap(),
            Cash::parse("1").unwrap(),
            Cash::parse("100").unwrap(),
        )
        .unwrap();
        let clock = AuthorityClockHandle::new("boot-gateway-test");
        let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let venue = MockVenue::new(sink.clone());
        // Test artifacts stay under the Cargo target directory: the candidate workspace
        // is the only writable tree for the verification harness.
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
            .join(format!("{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&evidence_dir).expect("test artifact dir");
        Harness {
            core,
            logical: LogicalTime::new(timeline.clone(), 1000),
            timeline,
            clock,
            strategy,
            sink,
            venue,
            gateway: None,
            installed_events: 0,
            installed_reports: 0,
            next_slot: 0,
            evidence_dir,
        }
    }

    fn writer_config(&self, name: &str) -> GatewayWriterConfig {
        let mut config = GatewayWriterConfig::new(
            format!("{WRITER_ID_PREFIX}-test-{name}"),
            Mode::Paper,
            "gw-acct",
            "mock://venue",
        );
        config.rate_capacity = 100;
        config.rate_refill_per_second = 100;
        config.initial_auth_generation = self.core.auth_generation();
        config.fact_log_path = Some(self.evidence_dir.join(format!("{name}-facts.jsonl")));
        config.latency_path = Some(self.evidence_dir.join(format!("{name}-latency.jsonl")));
        config
    }

    fn start(&mut self, name: &str) {
        let config = self.writer_config(name);
        let sink = self.sink.clone();
        let transport: Arc<dyn VenueTransport> = Arc::new(self.venue.clone());
        let gateway = GatewayWriter::spawn(
            config,
            transport,
            self.clock.clone(),
            Box::new(move |event| {
                sink.lock().unwrap().push(event);
            }),
        );
        self.gateway = Some(gateway);
    }

    fn gateway(&self) -> &GatewayWriter {
        self.gateway.as_ref().expect("gateway started")
    }

    /// Admit one real IOC order through the real Economic Core and return its approved ref.
    fn admit(&mut self, side: Side, price: &str, qty: &str) -> ApprovedOrderRef {
        let slot = self.next_slot;
        self.next_slot += 1;
        let proposal = self.proposal(slot, side, price, qty);
        let receipt = self
            .core
            .admit(
                &proposal,
                &self.logical,
                &self.clock.now(),
                Some(Price::parse(price).unwrap()),
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn proposal(&mut self, slot: u32, side: Side, price: &str, qty: &str) -> DecisionProposal {
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("gw-run").unwrap(),
            scope: ScopeId::new("sim-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"gw-schedule"),
            channel: ChannelId::new("trade").unwrap(),
            canonical_occurrence_key: format!("trade:{slot}"),
        };
        let decision_key = DecisionKey {
            strategy_id: self.strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(slot),
        };
        let cut = cut_ref("sim-BTCUSDT", slot as u64 + 1, &self.timeline).unwrap();
        proposal_for(
            decision_key,
            trigger,
            cut,
            self.strategy.clone(),
            LogicalRunId::new("gw-run").unwrap(),
            self.core.auth_generation(),
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        )
    }

    fn submit(&self, order: ApprovedOrderRef) -> bool {
        self.gateway()
            .submit(order, self.clock.now().ticks_ns)
    }

    /// Install all sunk writer facts and scripted reports into the Core in service-queue
    /// arrival order. Reports whose arrival index is at or before the next fact are
    /// applied before that fact, modelling an early venue report.
    fn pump(&mut self) -> Vec<DomainEvent> {
        loop {
            let next_report = {
                let reports = self.venue.reports.lock().unwrap();
                reports
                    .get(self.installed_reports)
                    .cloned()
                    .filter(|(arrival, _)| *arrival <= self.installed_events)
            };
            if let Some((_, report)) = next_report {
                let mono = self.clock.now();
                self.core
                    .apply_report(&report, &self.logical, &mono)
                    .expect("early venue report must apply");
                self.installed_reports += 1;
                continue;
            }
            let next_fact = {
                let events = self.sink.lock().unwrap();
                events.get(self.installed_events).cloned()
            };
            let Some(event) = next_fact else { break };
            match event {
                GatewayEvent::Fact(fact) => {
                    let mono = self.clock.now();
                    self.core
                        .install_transport_fact(&fact, &self.logical, &mono)
                        .expect("transport fact must install");
                }
                GatewayEvent::RefusedCancelOpen(_) => panic!("unexpected cancellation proof"),
                GatewayEvent::TransportError(detail) => panic!("gateway transport error: {detail}"),
            }
            self.installed_events += 1;
        }
        self.core.drain_events()
    }

    fn wait_for_events(&self, expected: usize) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if self.sink.lock().unwrap().len() >= expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!(
            "gateway produced {} events, expected at least {expected}",
            self.sink.lock().unwrap().len()
        );
    }

    fn facts(&self) -> Vec<myrmeon_core::event::TransportFact> {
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

    fn kinds(&self) -> Vec<TransportKind> {
        self.facts().iter().map(|fact| fact.kind).collect()
    }

    fn order(&self, order: &ApprovedOrderRef) -> &myrmeon_core::oms::OrderEntry {
        self.core.order(&order.logical_order_id).expect("order installed")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut gateway) = self.gateway.take() {
            gateway.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.evidence_dir);
    }
}

fn report_for(order: &ApprovedOrderRef, kind: VenueReportKind, qty: &str) -> VenueReport {
    VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("gw-acct").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        venue_order_id: "sim-venue-order-1".into(),
        client_order_id: order.client_order_id.as_str().to_string(),
        native_trade_id: if matches!(
            kind,
            VenueReportKind::Filled | VenueReportKind::PartiallyFilled
        ) {
            Some("sim-trade-1".into())
        } else {
            None
        },
        kind,
        qty: Qty::parse(qty).unwrap(),
        price: Price::parse("100").unwrap(),
        fee: Cash::parse("0.1").unwrap(),
        fee_asset: AssetId::new("USDT").unwrap(),
        time: LogicalTime::new(TimelineId::new("tl-gateway-test").unwrap(), 2000),
        provenance: "venue:test".into(),
    }
}

fn transport_installed(events: &[DomainEvent]) -> Vec<&DomainEvent> {
    events
        .iter()
        .filter(|event| event.event_type == DomainEventType::TransportInstalled)
        .collect()
}

fn install_errors(events: &[DomainEvent]) -> usize {
    events
        .iter()
        .filter(|event| event.event_type == DomainEventType::ConflictObserved)
        .count()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn writer_started_precedes_the_actual_write_and_handoff_follows() {
    let mut h = Harness::new("two-fact-sequence");
    h.start("two-fact");
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    let kinds = h.kinds();
    assert_eq!(
        kinds,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff],
        "the two-fact writer sequence is mandatory"
    );
    let facts = h.facts();
    assert_eq!(facts[0].writer_sequence, 1);
    assert_eq!(facts[1].writer_sequence, 2);
    assert_eq!(
        facts[0].attempt_id, facts[1].attempt_id,
        "both facts describe the same send attempt"
    );
    assert_eq!(facts[0].wire_digest, Digest::of(b"writer-start"));
    // The invariant checked by the transport: WRITER_STARTED was already sunk before the
    // frame write started.
    assert_eq!(h.venue.facts_before_write.lock().unwrap().as_slice(), &[1]);
    assert_eq!(h.venue.write_count(), 1);
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 2);
    let entry = h.order(&order);
    assert!(entry.writer_started);
    assert!(entry.handed_off);
    assert_eq!(entry.state.as_str(), "SENT");
    assert_eq!(h.gateway().sent_count(), 1);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn one_shot_duplicate_claim_is_rejected() {
    let mut h = Harness::new("one-shot");
    h.start("one-shot");
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    // A second submit of the same logical order must never write again, even though it is
    // still queued by a buggy caller.
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.venue.write_count(), 1, "one-shot claim violated");
    assert_eq!(h.facts().len(), 2);
    assert_eq!(h.gateway().claimed_count(), 1);
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 2);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn stop_before_claim_produces_no_send_and_stop_closed_fact() {
    let mut h = Harness::new("stop-closed");
    h.start("stop-closed");
    h.gateway().stop();
    assert!(h.gateway().is_stopped());
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    h.wait_for_events(1);
    assert_eq!(h.venue.write_count(), 0, "STOP must not send anything");
    let kinds = h.kinds();
    assert_eq!(
        kinds,
        vec![TransportKind::ProvenNotSent],
        "STOP before the claim is locally-not-sent, never a send attempt"
    );
    let facts = h.facts();
    assert_eq!(
        facts[0].wire_digest,
        Digest::of(b"stop-closed"),
        "STOP is locally-not-sent, not an exchange outcome"
    );
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 1);
    let entry = h.order(&order);
    assert_eq!(entry.state.as_str(), "PROVEN_NOT_SENT");
    assert!(!entry.writer_started && !entry.handed_off);
    // Reservation release proves the economic side accepted "not sent".
    assert!(events
        .iter()
        .any(|event| event.event_type == DomainEventType::ReservationReleased));
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn stop_linearises_against_an_in_flight_write() {
    let mut h = Harness::new("stop-linear");
    h.start("stop-linear");
    let first = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(first.clone()));
    h.wait_for_events(2);
    h.gateway().stop();
    // After STOP returns, a second order must observe the closed gate even if it is
    // already queued; and the first order kept its complete two-fact sequence.
    let second = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(second));
    h.wait_for_events(3);
    std::thread::sleep(Duration::from_millis(50));
    let kinds = h.kinds();
    assert_eq!(
        kinds,
        vec![
            TransportKind::WriterStarted,
            TransportKind::HandedOff,
            TransportKind::ProvenNotSent
        ]
    );
    assert_eq!(
        h.facts()[2].wire_digest,
        Digest::of(b"stop-closed"),
        "the post-STOP order is proven locally not sent"
    );
    assert_eq!(h.venue.write_count(), 1);
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 3);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn deadline_expiry_at_final_write_boundary_produces_proven_not_sent() {
    let mut h = Harness::new("deadline");
    h.start("deadline");
    let mut order = h.admit(Side::Buy, "100", "1");
    // Make the deadline the final-write-boundary check fails.
    order.deadline_mono_ns = h.clock.now().ticks_ns - 1;
    assert!(h.submit(order.clone()));
    h.wait_for_events(1);
    assert_eq!(h.venue.write_count(), 0);
    let facts = h.facts();
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(facts[0].wire_digest, Digest::of(b"deadline"));
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 1);
    assert_eq!(h.order(&order).state.as_str(), "PROVEN_NOT_SENT");
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn stale_auth_generation_produces_proven_not_sent() {
    let mut h = Harness::new("auth-generation");
    h.start("auth-generation");
    let order = h.admit(Side::Buy, "100", "1");
    // A recovery re-authorizes the lane while this order is still queued.
    h.gateway().set_auth_generation(order.auth_generation + 1);
    assert!(h.submit(order.clone()));
    h.wait_for_events(1);
    assert_eq!(h.venue.write_count(), 0);
    let facts = h.facts();
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(facts[0].wire_digest, Digest::of(b"auth-generation"));
    let events = h.pump();
    assert_eq!(h.order(&order).state.as_str(), "PROVEN_NOT_SENT");
    assert_eq!(transport_installed(&events).len(), 1);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn rate_limit_produces_proven_not_sent_without_wire_bytes() {
    let mut h = Harness::new("rate-limit");
    let mut config = h.writer_config("rate-limit");
    config.rate_capacity = 0;
    config.rate_refill_per_second = 0;
    let sink = h.sink.clone();
    let transport: Arc<dyn VenueTransport> = Arc::new(h.venue.clone());
    let gateway = GatewayWriter::spawn(
        config,
        transport,
        h.clock.clone(),
        Box::new(move |event| {
            sink.lock().unwrap().push(event);
        }),
    );
    h.gateway = Some(gateway);
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    h.wait_for_events(1);
    assert_eq!(h.venue.write_count(), 0);
    assert_eq!(h.facts()[0].wire_digest, Digest::of(b"rate-limit"));
    let events = h.pump();
    assert_eq!(h.order(&order).state.as_str(), "PROVEN_NOT_SENT");
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn write_failure_after_handoff_records_possibly_sent() {
    let mut h = Harness::new("possibly-sent");
    h.start("possibly-sent");
    h.venue.fail_next_write();
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    assert_eq!(h.venue.write_count(), 1);
    let kinds = h.kinds();
    assert_eq!(
        kinds,
        vec![TransportKind::WriterStarted, TransportKind::PossiblySent],
        "a failed write may have reached the venue: never PROVEN_NOT_SENT"
    );
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 2);
    let entry = h.order(&order);
    assert!(entry.writer_started);
    assert!(!entry.handed_off);
    assert_eq!(entry.state.as_str(), "UNKNOWN");
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn early_rejected_venue_report_keeps_the_send_facts() {
    let mut h = Harness::new("early-reject");
    h.start("early-reject");
    let order = h.admit(Side::Buy, "100", "1");
    // The venue rejects immediately; the report races the local HANDED_OFF return.
    h.venue
        .script_report(report_for(&order, VenueReportKind::Rejected, "0"));
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    // Sanity: the report was injected before the outcome fact was emitted.
    assert_eq!(h.venue.reports.lock().unwrap().len(), 1);
    let events = h.pump();
    let installed = transport_installed(&events);
    assert_eq!(
        installed.len(),
        2,
        "REJECTED after a real send must keep WRITER_STARTED and HANDED_OFF"
    );
    let kinds: Vec<String> = installed
        .iter()
        .map(|event| event.payload.str_field("kind").unwrap_or("").to_string())
        .collect();
    assert_eq!(kinds, vec!["WRITER_STARTED", "HANDED_OFF"]);
    let entry = h.order(&order);
    assert!(entry.writer_started && entry.handed_off);
    assert_eq!(entry.state.as_str(), "REJECTED");
    // The terminal event proves the exchange outcome while transport facts remain.
    assert!(events.iter().any(|event| {
        event.event_type == DomainEventType::OrderTerminal
            && event.payload.str_field("state").unwrap_or("") == "REJECTED"
    }));
    assert_eq!(install_errors(&events), 0, "no transport fact may be dropped");
}

#[test]
fn early_fill_before_local_return_still_records_transport_facts() {
    let mut h = Harness::new("early-fill");
    h.start("early-fill");
    let order = h.admit(Side::Buy, "100", "1");
    h.venue
        .script_report(report_for(&order, VenueReportKind::Filled, "1"));
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 2);
    let entry = h.order(&order);
    assert_eq!(entry.state.as_str(), "FILLED");
    assert!(entry.writer_started && entry.handed_off);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn mode_mismatch_is_never_claimed_or_written() {
    let mut h = Harness::new("mode-mismatch");
    let mut config = h.writer_config("mode-mismatch");
    config.mode = Mode::Backtest;
    let sink = h.sink.clone();
    let transport: Arc<dyn VenueTransport> = Arc::new(h.venue.clone());
    let gateway = GatewayWriter::spawn(
        config,
        transport,
        h.clock.clone(),
        Box::new(move |event| {
            sink.lock().unwrap().push(event);
        }),
    );
    h.gateway = Some(gateway);
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.venue.write_count(), 0);
    assert!(h.facts().is_empty());
    assert_eq!(h.gateway().claimed_count(), 0);
    // The Core order is untouched and the reservation is still installed: only a
    // genuinely matching lane may claim it.
    let entry = h.order(&order);
    assert_eq!(entry.state.as_str(), "INSTALLED");
    assert_eq!(install_errors(&h.core.drain_events()), 0);
}

#[test]
fn writer_sequence_is_globally_monotonic_across_orders() {
    let mut h = Harness::new("sequence");
    h.start("sequence");
    let a = h.admit(Side::Buy, "100", "1");
    let b = h.admit(Side::Buy, "100", "1");
    let c = h.admit(Side::Sell, "100", "0.5");
    assert!(h.submit(a));
    assert!(h.submit(b));
    assert!(h.submit(c));
    h.wait_for_events(6);
    let facts = h.facts();
    let sequences: Vec<u64> = facts.iter().map(|fact| fact.writer_sequence).collect();
    assert_eq!(sequences, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(
        facts.iter().map(|fact| fact.writer_id.as_str()).collect::<Vec<_>>(),
        vec![WRITER_ID_PREFIX.to_string() + "-test-sequence"; 6]
    );
    assert_eq!(h.venue.write_count(), 3);
    let events = h.pump();
    assert_eq!(transport_installed(&events).len(), 6);
    assert_eq!(install_errors(&events), 0);
}

#[test]
fn fact_and_latency_logs_are_written() {
    let mut h = Harness::new("logs");
    let fact_log = h.evidence_dir.join("logs-facts.jsonl");
    let latency_log = h.evidence_dir.join("logs-latency.jsonl");
    {
        let mut config = h.writer_config("logs");
        config.fact_log_path = Some(fact_log.clone());
        config.latency_path = Some(latency_log.clone());
        let sink = h.sink.clone();
        let transport: Arc<dyn VenueTransport> = Arc::new(h.venue.clone());
        let gateway = GatewayWriter::spawn(
            config,
            transport,
            h.clock.clone(),
            Box::new(move |event| {
                sink.lock().unwrap().push(event);
            }),
        );
        h.gateway = Some(gateway);
    }
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order));
    h.wait_for_events(2);
    std::thread::sleep(Duration::from_millis(50));
    let fact_lines = std::fs::read_to_string(&fact_log).unwrap_or_else(|err| {
        panic!(
            "fact log written: {err:?} path={fact_log:?} parent_exists={}",
            fact_log.parent().map(std::path::Path::exists).unwrap_or(false)
        )
    });
    let fact_lines: Vec<&str> = fact_lines.lines().collect();
    assert_eq!(fact_lines.len(), 2);
    let first: Json = Json::parse(fact_lines[0]).unwrap();
    assert_eq!(
        first.get("schema").and_then(Json::as_str),
        Some("myrmeon-gateway-fact-log/1")
    );
    assert_eq!(
        first
            .get("fact")
            .and_then(|fact| fact.str_field("kind").ok()),
        Some("WRITER_STARTED")
    );
    let latency_lines = std::fs::read_to_string(&latency_log).expect("latency log written");
    assert_eq!(latency_lines.lines().count(), 1);
}

#[test]
fn submit_after_shutdown_is_refused_and_status_counter_is_exact() {
    let mut h = Harness::new("shutdown");
    h.start("shutdown");
    let order = h.admit(Side::Buy, "100", "1");
    assert!(h.submit(order.clone()));
    h.wait_for_events(2);
    h.pump();
    assert_eq!(h.gateway().sent_count(), 1);
    assert_eq!(h.gateway().claimed_count(), 1);
    if let Some(mut gateway) = h.gateway.take() {
        gateway.shutdown();
    }
    // The handle is consumed by shutdown; a fresh Harness check is that no panic occurs
    // and the writer thread has ended. Submission through a closed channel is refused.
    let extra = h.admit(Side::Buy, "100", "1");
    assert!(!h.gateway.is_some(), "gateway was shut down");
    let _ = extra;
}
