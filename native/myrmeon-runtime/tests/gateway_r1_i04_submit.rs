//! R1 I04: real Gateway -> Core disposition for accepted-but-not-submitted orders.
//!
//! Uses the real `GatewayWriter` + real `EconomicCore`: the tests prove that every
//! accepted order that the writer refuses or drops before its write boundary receives an
//! explicit, durable disposition instead of only flipping a backpressure flag:
//!
//! * `QueueFull` / `WriterClosed` -> trusted `PROVEN_NOT_SENT` + legal reservation release
//!   + identity seal (no blind retry, no new order id, no wire bytes),
//! * queued-but-refused-by-STOP / auth-generation -> the real writer's locally-not-sent
//!   fact releases the Core exactly once (legal pending handoff keeps the same identity),
//! * a real in-flight send is never claimed as not sent; late fills/terminals still install,
//! * duplicated accepted decisions only return the original receipt and are never
//!   resubmitted to the Gateway.

use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, AmbiguousDeliveryReason, EconomicCore,
    EconomicCoreConfig, LocalNotSentReason,
};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, Disposition, DomainEvent, TransportFact,
    TransportKind, VenueReport, VenueReportKind,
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
    GatewayEvent, GatewayWriter, GatewayWriterConfig, SubmitAttemptOutcome, SubmitRefused,
    VenueTransport, WriterBarrier, WriterBarrierPoint,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const QUOTE: &str = "USDT";
const BASE: &str = "BTC";
const INSTRUMENT: &str = "BTCUSDT";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

// ---------------------------------------------------------------------------------------
// Venue transports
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
        "mock://r1-i04".into()
    }
    fn capability(&self) -> String {
        "venue-cap-i04".into()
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
        "mock://r1-i04-slow".into()
    }
    fn capability(&self) -> String {
        "venue-cap-i04".into()
    }
}

// ---------------------------------------------------------------------------------------
// Simple blocking barrier at one writer point
// ---------------------------------------------------------------------------------------

struct BlockingBarrier {
    block_at: WriterBarrierPoint,
    entered: Mutex<bool>,
    released: Mutex<bool>,
    cv: Condvar,
}

impl BlockingBarrier {
    fn new(block_at: WriterBarrierPoint) -> Arc<BlockingBarrier> {
        Arc::new(BlockingBarrier {
            block_at,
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
}

impl WriterBarrier for BlockingBarrier {
    fn reached(&self, point: WriterBarrierPoint, _order: &ApprovedOrderRef) {
        if point != self.block_at {
            return;
        }
        *self.entered.lock().unwrap() = true;
        self.cv.notify_all();
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.cv.wait(released).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------

struct Harness {
    core: EconomicCore,
    timeline: TimelineId,
    logical: LogicalTime,
    clock: AuthorityClockHandle,
    strategy: StrategyId,
    sink: Arc<Mutex<Vec<GatewayEvent>>>,
    venue: MockVenue,
    writer: Option<GatewayWriter>,
    next_slot: u32,
}

impl Harness {
    fn new(name: &str) -> Harness {
        let timeline = TimelineId::new("tl-r1-i04").unwrap();
        let descriptor = descriptor_for(
            "dom-r1-i04",
            "risk-r1-i04",
            Mode::Paper,
            "sim",
            "acct-r1-i04",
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
            client_namespace: "r1.i04".into(),
            logical_run: LogicalRunId::new("r1-i04-run").unwrap(),
            next_client_ordinal: 1,
            order_deadline_ns: 60_000_000_000,
            risk_contract_version: "risk/1".into(),
        };
        let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
        core.install_balance(&asset(QUOTE), cash("100000")).unwrap();
        core.install_balance(&asset(BASE), cash("50")).unwrap();
        let strategy = StrategyId::new("strategy-a").unwrap();
        core.allocate(&strategy, &asset(QUOTE), cash("50000")).unwrap();
        core.allocate_inventory(&strategy, &asset(BASE), cash("1"), cash("100"))
            .unwrap();
        let clock = AuthorityClockHandle::new(format!("boot-r1-i04-{name}"));
        let sink: Arc<Mutex<Vec<GatewayEvent>>> = Arc::new(Mutex::new(Vec::new()));
        Harness {
            core,
            logical: LogicalTime::new(timeline.clone(), 1_000),
            timeline,
            clock,
            strategy,
            sink,
            venue: MockVenue::default(),
            writer: None,
            next_slot: 0,
        }
    }

    fn writer_config(&self, name: &str, queue_capacity: usize) -> GatewayWriterConfig {
        let mut config = GatewayWriterConfig::new(
            format!("gw-r1-i04-{}-{name}", std::process::id()),
            Mode::Paper,
            "acct-r1-i04",
            "mock://r1-i04",
        );
        config.rate_capacity = 1000;
        config.rate_refill_per_second = 1000;
        config.initial_auth_generation = self.core.auth_generation();
        config.queue_capacity = queue_capacity;
        config.logical_session = format!("trading-service-i04-{name}");
        config.writer_capability = "venue-cap-i04".into();
        config
    }

    fn spawn(&mut self, config: GatewayWriterConfig, transport: Arc<dyn VenueTransport>) {
        self.writer.as_mut().map(|writer| writer.shutdown());
        let sink = self.sink.clone();
        self.writer = Some(GatewayWriter::spawn(
            config,
            transport,
            self.clock.clone(),
            Box::new(move |event| {
                sink.lock().unwrap().push(event);
            }),
        ));
    }

    fn writer(&self) -> &GatewayWriter {
        self.writer.as_ref().expect("writer")
    }

    fn proposal(&mut self) -> DecisionProposal {
        let slot = self.next_slot;
        self.next_slot += 1;
        let trigger = TriggerKey {
            mode: Mode::Paper,
            logical_run: LogicalRunId::new("r1-i04-run").unwrap(),
            scope: ScopeId::new(format!("sim-{INSTRUMENT}")).unwrap(),
            schedule_digest: Digest::of(b"r1-i04-schedule"),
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
        let cut = cut_ref(&format!("sim-{INSTRUMENT}"), slot as u64 + 1, &self.timeline).unwrap();
        proposal_for(
            decision_key,
            trigger,
            cut,
            self.strategy.clone(),
            LogicalRunId::new("r1-i04-run").unwrap(),
            self.core.auth_generation(),
            0,
            vec![Action::PlaceIoc {
                venue: VenueId::new("sim").unwrap(),
                instrument: InstrumentId::new(INSTRUMENT).unwrap(),
                product: Product::Spot,
                side: Side::Buy,
                price: Price::parse("100").unwrap(),
                qty: Qty::parse("1").unwrap(),
            }],
        )
    }

    fn admit(&mut self) -> ApprovedOrderRef {
        let proposal = self.proposal();
        let receipt = self
            .core
            .admit(
                &proposal,
                &self.logical.clone(),
                &self.clock.now(),
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        receipt.order_refs[0].clone()
    }

    fn submit(&self, order: &ApprovedOrderRef) -> SubmitAttemptOutcome {
        self.writer()
            .submit_checked(order.clone(), self.clock.now().ticks_ns)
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

    fn pump(&mut self) -> Vec<DomainEvent> {
        for fact in self.facts() {
            let logical = self.logical.clone();
            let mono = self.clock.now();
            self.core
                .install_transport_fact(&fact, &logical, &mono)
                .expect("transport fact installs");
        }
        self.core.drain_events()
    }

    fn report(&self, order: &ApprovedOrderRef, kind: VenueReportKind, qty: &str) -> VenueReport {
        VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: VenueId::new("sim").unwrap(),
            account: AccountId::new("acct-r1-i04").unwrap(),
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
            provenance: "venue:r1-i04".into(),
        }
    }

    fn reserved_quote(&self) -> Cash {
        self.core
            .ledger()
            .strategy(&self.strategy)
            .map(|book| book.assets.balance(&asset(QUOTE)).reserved)
            .unwrap_or(Cash::ZERO)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.as_mut() {
            writer.shutdown();
        }
    }
}

fn write_evidence(name: &str, value: Json) {
    let candidate_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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
// 1. Bounded FIFO refusal: provably never entered the send boundary -> Core release.
//    Queued orders keep their identity and are legally handed off once.
// ---------------------------------------------------------------------------------------

#[test]
fn queue_full_refusal_gets_core_disposition_and_queued_orders_keep_identity() {
    let mut harness = Harness::new("queue-full");
    let slow = BlockingVenue::default();
    harness.spawn(harness.writer_config("queue-full", 2), Arc::new(slow.clone()));
    // First order is claimed and its write blocks in flight; the queue then fills.
    let in_flight = harness.admit();
    assert_eq!(harness.submit(&in_flight), SubmitAttemptOutcome::PendingHandoff);
    assert!(slow.wait_entered(Duration::from_secs(5)));
    let queued_1 = harness.admit();
    let queued_2 = harness.admit();
    assert_eq!(harness.submit(&queued_1), SubmitAttemptOutcome::PendingHandoff);
    assert_eq!(harness.submit(&queued_2), SubmitAttemptOutcome::PendingHandoff);
    // The bounded FIFO is now full: this order never enters the send boundary.
    let refused = harness.admit();
    let reserved_before = harness.reserved_quote();
    match harness.submit(&refused) {
        SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::QueueFull) => {}
        other => panic!("expected a provable queue refusal, got {other:?}"),
    }
    let receipt = harness
        .core
        .install_local_not_sent(
            &refused.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &Json::object()
                .set("schema", Json::str("myrmeon-submit-failure/1"))
                .set("kind", Json::str("QUEUE_FULL"))
                .set("writer_id", Json::str(harness.writer().writer_id().to_string())),
            &harness.logical.clone(),
            &harness.clock.now(),
        )
        .unwrap();
    assert!(receipt.released.is_positive());
    assert!(harness.reserved_quote() < reserved_before);
    assert!(harness.writer().seal_order(refused.logical_order_id));
    assert_eq!(harness.submit(&refused), SubmitAttemptOutcome::Sealed);
    assert!(harness.facts_for(&refused).is_empty(), "sealed order never sent");
    // No backpressure-only disposition: the accepted order is terminal, not silently
    // stuck in INSTALLED.
    assert_eq!(
        harness
            .core
            .order(&refused.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    assert!(harness
        .core
        .unsubmitted_orders()
        .iter()
        .all(|view| view.order_id != refused.logical_order_id));

    // Queued orders are the legal pending handoff: same identity, exactly one write.
    slow.release();
    harness.wait_until(Duration::from_secs(5), "queued orders handed off", || {
        harness.facts_for(&queued_2).len() == 2
    });
    for order in [&in_flight, &queued_1, &queued_2] {
        let kinds: Vec<TransportKind> = harness
            .facts_for(order)
            .iter()
            .map(|fact| fact.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![TransportKind::WriterStarted, TransportKind::HandedOff],
            "the same identity is handed off exactly once"
        );
        assert_eq!(
            harness.facts_for(order)[0].logical_order_id,
            order.logical_order_id
        );
    }
    // The refused order never reached the wire; only the three enqueued ones did.
    assert_eq!(slow.write_count(), 3);
    let events = harness.pump();
    assert!(events
        .iter()
        .any(|event| event.event_type == myrmeon_core::event::DomainEventType::TransportInstalled));
    write_evidence(
        "i04-queue-full",
        Json::object()
            .set("refused_receipt", receipt.to_json())
            .set("venue_writes", Json::int(slow.write_count() as i64))
            .set("refused_facts", facts_json(&harness.facts_for(&refused))),
    );
}

// ---------------------------------------------------------------------------------------
// 2. Writer closed before handoff: proof-based release; no wire bytes; identity sealed.
// ---------------------------------------------------------------------------------------

#[test]
fn writer_closed_refusal_releases_instead_of_backpressure_only() {
    let mut harness = Harness::new("writer-closed");
    harness.spawn(harness.writer_config("writer-closed", 8), Arc::new(harness.venue.clone()));
    let first = harness.admit();
    assert_eq!(harness.submit(&first), SubmitAttemptOutcome::PendingHandoff);
    harness.wait_until(Duration::from_secs(5), "first handoff", || {
        harness.facts_for(&first).len() == 2
    });
    harness.pump();
    // The writer is gone (process failure equivalent): the next accepted order is refused
    // with a proof that it never entered the send boundary.
    harness.writer.as_mut().unwrap().shutdown();
    let refused = harness.admit();
    match harness.submit(&refused) {
        SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::WriterClosed) => {}
        other => panic!("expected WriterClosed, got {other:?}"),
    }
    harness
        .core
        .install_local_not_sent(
            &refused.logical_order_id,
            LocalNotSentReason::WriterChannelClosed,
            &Json::object().set("kind", Json::str("WRITER_CLOSED")),
            &harness.logical.clone(),
            &harness.clock.now(),
        )
        .unwrap();
    harness.writer().seal_order(refused.logical_order_id);
    assert_eq!(
        harness
            .core
            .order(&refused.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    // A later blind retry of the same identity stays sealed: no new order id, no wire.
    assert_eq!(
        harness.submit(&refused),
        SubmitAttemptOutcome::Sealed
    );
    assert_eq!(harness.venue.write_count(), 1, "only the first order was written");
    assert!(harness.facts_for(&refused).is_empty());
}

// ---------------------------------------------------------------------------------------
// 3. STOP between accept and claim: the writer's own PROVEN_NOT_SENT fact releases the
//    Core exactly once (no blind retry); already-sent orders keep their facts.
// ---------------------------------------------------------------------------------------

#[test]
fn stop_after_accept_releases_once_and_never_blind_retries() {
    let mut harness = Harness::new("stop-accept");
    let barrier = BlockingBarrier::new(WriterBarrierPoint::ClaimBefore);
    let mut config = harness.writer_config("stop-accept", 8);
    config.test_barrier = Some(barrier.clone());
    harness.spawn(config, Arc::new(harness.venue.clone()));
    let order = harness.admit();
    assert_eq!(harness.submit(&order), SubmitAttemptOutcome::PendingHandoff);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    harness.writer().stop();
    barrier.release();
    harness.wait_until(Duration::from_secs(5), "stop-closed fact", || {
        harness.facts_for(&order).len() == 1
    });
    let facts = harness.facts_for(&order);
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(harness.venue.write_count(), 0);
    harness.pump();
    assert_eq!(
        harness
            .core
            .order(&order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    assert!(harness.reserved_quote().is_zero());
    // The Service must not resubmit the same identity; if it does, the writer proves it
    // not sent without wire bytes (one-shot claim) and the Core stays released once.
    let _ = harness.submit(&order);
    std::thread::sleep(Duration::from_millis(30));
    harness.pump();
    assert_eq!(harness.venue.write_count(), 0);
    assert!(harness.reserved_quote().is_zero());
    // Recovery reopens the lane; a new decision gets a new identity and sends.
    harness.writer().resume();
    let new_order = harness.admit();
    assert_ne!(new_order.logical_order_id, order.logical_order_id);
    assert_eq!(
        harness.submit(&new_order),
        SubmitAttemptOutcome::PendingHandoff
    );
    harness.wait_until(Duration::from_secs(5), "new send", || {
        harness.facts_for(&new_order).len() == 2
    });
    assert_eq!(harness.venue.write_count(), 1);
}

// ---------------------------------------------------------------------------------------
// 4. Auth-generation change between accept and final write boundary: proven not sent and
//    released; a real in-flight send keeps its outcome facts and late reports.
// ---------------------------------------------------------------------------------------

#[test]
fn auth_change_releases_pending_order_and_in_flight_outcome_is_kept() {
    let mut harness = Harness::new("auth-change");
    let barrier = BlockingBarrier::new(WriterBarrierPoint::ClaimBefore);
    let mut config = harness.writer_config("auth-change", 8);
    config.test_barrier = Some(barrier.clone());
    harness.spawn(config, Arc::new(harness.venue.clone()));
    let order = harness.admit();
    assert_eq!(harness.submit(&order), SubmitAttemptOutcome::PendingHandoff);
    assert!(barrier.wait_entered(Duration::from_secs(5)));
    // A recovery re-authorizes the lane while the order is still queued.
    let next = harness.core.auth_generation() + 1;
    harness.core.set_auth_generation(next);
    harness.writer().set_auth_generation(next);
    barrier.release();
    harness.wait_until(Duration::from_secs(5), "stale-auth fact", || {
        harness.facts_for(&order).len() == 1
    });
    let fact = &harness.facts_for(&order)[0];
    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(
        fact.wire_digest,
        myrmeon_runtime::gateway::NotSentReason::StaleAuthGeneration.wire_digest()
    );
    harness.pump();
    assert_eq!(
        harness
            .core
            .order(&order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    assert_eq!(harness.venue.write_count(), 0);
    // A real in-flight send after re-authorization is never claimed as not sent.
    barrier.release();
    let sent = harness.admit();
    assert_eq!(harness.submit(&sent), SubmitAttemptOutcome::PendingHandoff);
    harness.wait_until(Duration::from_secs(5), "sent order", || {
        harness.facts_for(&sent).len() == 2
    });
    harness.pump();
    let kinds: Vec<TransportKind> = harness
        .facts_for(&sent)
        .iter()
        .map(|fact| fact.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![TransportKind::WriterStarted, TransportKind::HandedOff]
    );
    // Late fill and terminal cancel install exactly once on the sent order.
    let fill = harness.report(&sent, VenueReportKind::PartiallyFilled, "0.5");
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    let cancel = harness.report(&sent, VenueReportKind::Canceled, "0.5");
    harness
        .core
        .apply_report(&cancel, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    harness
        .core
        .apply_report(&cancel, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    let entry = harness.core.order(&sent.logical_order_id).unwrap();
    assert_eq!(entry.state.as_str(), "CANCELED");
    assert_eq!(entry.filled_qty.to_canonical(), "0.5");
    assert!(entry.released.is_positive());
    assert_eq!(harness.reserved_quote(), Cash::ZERO);
    // Nothing else was released or re-sent by the STOP/generation path.
    assert!(harness
        .core
        .install_local_not_sent(
            &sent.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &Json::object().set("late", Json::str("contradiction")),
            &harness.logical.clone(),
            &harness.clock.now(),
        )
        .is_err());
}

// ---------------------------------------------------------------------------------------
// 5. Duplicated accepted decision returns the original receipt and is never resubmitted.
// ---------------------------------------------------------------------------------------

#[test]
fn duplicate_decision_returns_original_receipt_and_no_second_handoff() {
    let mut harness = Harness::new("duplicate");
    harness.spawn(harness.writer_config("duplicate", 8), Arc::new(harness.venue.clone()));
    let proposal = harness.proposal();
    let first = harness
        .core
        .admit_decision(
            &proposal,
            &harness.logical.clone(),
            &harness.clock.now(),
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    assert!(first.installed && first.should_submit);
    let order = first.receipt.order_refs[0].clone();
    // Only the newly installed decision is handed to the writer.
    assert_eq!(harness.submit(&order), SubmitAttemptOutcome::PendingHandoff);
    harness.wait_until(Duration::from_secs(5), "handoff", || {
        harness.facts_for(&order).len() == 2
    });
    harness.pump();
    let second = harness
        .core
        .admit_decision(
            &proposal,
            &harness.logical.clone(),
            &harness.clock.now(),
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    assert!(second.duplicate);
    assert!(!second.should_submit);
    assert!(second.submission_refs().is_empty());
    assert_eq!(
        second.receipt.order_refs[0].logical_order_id,
        order.logical_order_id,
        "the original identity is returned, never a new order id"
    );
    // A conforming caller submits nothing; even a blind resubmit produces no second write
    // (one-shot claim) and no economic state change.
    let _ = harness.submit(&order);
    std::thread::sleep(Duration::from_millis(30));
    harness.pump();
    assert_eq!(harness.venue.write_count(), 1);
    assert_eq!(harness.core.orders().count(), 1);
    let released_before = harness.reserved_quote();
    assert!(released_before.is_positive());
    // The duplicate did not reserve funds twice nor release the live obligation.
    assert_eq!(harness.core.metrics().accepted_decisions, 1);
}

// ---------------------------------------------------------------------------------------
// 6. Ambiguous outcome holds the obligation; late fill resolves it once (no resend).
// ---------------------------------------------------------------------------------------

#[test]
fn unknown_delivery_obligation_is_held_not_released_or_resent() {
    let mut harness = Harness::new("unknown-held");
    harness.spawn(harness.writer_config("unknown-held", 8), Arc::new(harness.venue.clone()));
    let order = harness.admit();
    // The order is accepted but the writer outcome fact never arrived (e.g. crash).
    let reserved_before = harness.reserved_quote();
    let held = harness
        .core
        .hold_unknown_obligation(
            &order.logical_order_id,
            AmbiguousDeliveryReason::OutcomeFactMissing,
            &Json::object().set("detail", Json::str("fact missing")),
            &harness.logical.clone(),
            &harness.clock.now(),
        )
        .unwrap();
    assert!(held.reservation_held);
    assert_eq!(held.released, Cash::ZERO);
    assert_eq!(harness.reserved_quote(), reserved_before);
    assert_eq!(harness.venue.write_count(), 0);
    // A late fill resolves the held obligation exactly once.
    let fill = harness.report(&order, VenueReportKind::Filled, "1");
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    harness
        .core
        .apply_report(&fill, &harness.logical.clone(), &harness.clock.now())
        .unwrap();
    assert_eq!(
        harness
            .core
            .order(&order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "FILLED"
    );
    assert_eq!(harness.venue.write_count(), 0, "never blind-resent");
    write_evidence(
        "i04-unknown-held",
        Json::object()
            .set("held", held.to_json())
            .set("venue_writes", Json::int(harness.venue.write_count() as i64)),
    );
}
