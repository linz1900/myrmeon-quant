//! R1 I04: trusted disposition for accepted-but-not-submitted orders.
//!
//! Uses the real public `EconomicCore` API (no mock kernel): a proposal is admitted and
//! installed exactly like the live path, then the accepted order is disposed of through
//! the new trusted APIs:
//!
//! * `install_local_not_sent` — proof-based `PROVEN_NOT_SENT` + legal reservation release
//!   (never after any actual-send evidence),
//! * `hold_unknown_obligation` — ambiguous delivery: obligation held, nothing released,
//!   no new order identity, no send/not-sent claim,
//! * `unsubmitted_orders` — restart classification source,
//! * duplicate accepted decisions still return the original receipt.
//!
//! Every disposition must be replayable: the emitted domain events are replayed into a
//! fresh core and must reproduce the same semantic state digest.

use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, AmbiguousDeliveryReason, EconomicCore,
    EconomicCoreConfig, LocalNotSentReason,
};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, Disposition, DomainEvent, DomainEventType,
    TransportFact, TransportKind, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, ScopeId, SendAttemptId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, TimelineId};

const QUOTE: &str = "USDT";
const BASE: &str = "BTC";
const INSTRUMENT: &str = "BTCUSDT";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

struct Fixture {
    core: EconomicCore,
    timeline: TimelineId,
    strategy: StrategyId,
    logical: LogicalTime,
    clock: AuthorityClockHandle,
    next_slot: u32,
}

fn config() -> EconomicCoreConfig {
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
    EconomicCoreConfig {
        descriptor,
        base: asset(BASE),
        quote: asset(QUOTE),
        fee_bps: Bps(10),
        limits: RiskLimits {
            max_order_notional: cash("10000"),
            min_order_notional: cash("1"),
            max_in_flight_notional: cash("20000"),
            max_open_orders: 32,
            max_position_notional: Cash::ZERO,
            max_account_position_notional: Cash::ZERO,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
        },
        capital: CapitalAuthorization::fixed(cash("10000")),
        client_namespace: "r1.i04".into(),
        logical_run: LogicalRunId::new("r1-i04-run").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    }
}

impl Fixture {
    fn new() -> Fixture {
        let timeline = TimelineId::new("tl-r1-i04").unwrap();
        let config = config();
        let mut core = EconomicCore::new(config.clone(), timeline.clone()).unwrap();
        core.install_balance(&asset(QUOTE), cash("10000")).unwrap();
        core.install_balance(&asset(BASE), cash("5")).unwrap();
        let strategy = StrategyId::new("r1-i04-strategy").unwrap();
        core.allocate(&strategy, &asset(QUOTE), cash("6000")).unwrap();
        core.allocate_inventory(&strategy, &asset(BASE), cash("1"), cash("100"))
            .unwrap();
        let clock = AuthorityClockHandle::new("boot-r1-i04");
        let logical = LogicalTime::new(timeline.clone(), 1_000);
        Fixture {
            core,
            timeline,
            strategy,
            logical,
            clock,
            next_slot: 0,
        }
    }

    fn proposal(&mut self, side: Side, price: &str, qty: &str) -> DecisionProposal {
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
        let cut = cut_ref(
            &format!("sim-{INSTRUMENT}"),
            slot as u64 + 1,
            &self.timeline,
        )
        .unwrap();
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
                side,
                price: Price::parse(price).unwrap(),
                qty: Qty::parse(qty).unwrap(),
            }],
        )
    }

    fn admit(&mut self, side: Side, price: &str, qty: &str) -> ApprovedOrderRef {
        let proposal = self.proposal(side, price, qty);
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

    fn mono(&self) -> myrmeon_core::time::MonoTime {
        self.clock.now()
    }

    fn reserved_quote(&self) -> Cash {
        self.core
            .ledger()
            .strategy(&self.strategy)
            .map(|book| book.assets.balance(&asset(QUOTE)).reserved)
            .unwrap_or(Cash::ZERO)
    }
}

fn evidence(detail: &str) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-submit-failure/1"))
        .set("detail", Json::str(detail.to_string()))
}

fn replay_matches(
    core: &EconomicCore,
    opening: &Json,
    events: &[DomainEvent],
) {
    let mut recovered = EconomicCore::from_state_json(opening).unwrap();
    let summary = recovered.replay_events(events).unwrap();
    assert_eq!(summary.applied, events.len() as u64);
    assert_eq!(
        recovered.semantic_digest(),
        core.semantic_digest(),
        "replayed disposition must reproduce the live semantic state"
    );
}

// ---------------------------------------------------------------------------------------
// 1. Proof-based PROVEN_NOT_SENT: release exactly once, replayable, never after evidence.
// ---------------------------------------------------------------------------------------

#[test]
fn submit_false_proven_not_sent_releases_and_replays() {
    let mut fixture = Fixture::new();
    let opening = fixture.core.to_state_json();
    let order = fixture.admit(Side::Buy, "100", "2");
    let reserved_before = fixture.reserved_quote();
    assert!(reserved_before.is_positive());
    assert_eq!(fixture.core.unsubmitted_orders().len(), 1);

    let receipt = fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &evidence("gateway queue full: try_send refused"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert!(!receipt.already_installed);
    assert!(receipt.released.is_positive());
    assert_eq!(receipt.order_id, order.logical_order_id);
    assert_eq!(
        receipt.wire_digest(),
        LocalNotSentReason::WriterQueueFull.wire_digest()
    );

    let entry = fixture.core.order(&order.logical_order_id).unwrap();
    assert_eq!(entry.state.as_str(), "PROVEN_NOT_SENT");
    assert!(!entry.writer_started);
    assert!(!entry.handed_off);
    assert_eq!(fixture.reserved_quote(), Cash::ZERO);
    assert!(fixture.core.unsubmitted_orders().is_empty());

    let events = fixture.core.drain_events();
    let kinds: Vec<DomainEventType> = events.iter().map(|event| event.event_type).collect();
    assert!(kinds.contains(&DomainEventType::TransportInstalled));
    assert!(kinds.contains(&DomainEventType::ReservationReleased));
    let transport = events
        .iter()
        .find(|event| event.event_type == DomainEventType::TransportInstalled)
        .expect("transport installed");
    let fact = TransportFact::from_json(&transport.payload).unwrap();
    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(fact.wire_digest, LocalNotSentReason::WriterQueueFull.wire_digest());
    assert!(fact.writer_id.ends_with(myrmeon_core::core::LOCAL_NOT_SENT_WRITER_SUFFIX));
    assert_eq!(fact.causal_ref, Some(Digest::of_json(&evidence("gateway queue full: try_send refused"))));

    // A repeat disposition is an idempotent no-op: no extra events, no extra release.
    let sequence_before = fixture.core.seq();
    let again = fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &evidence("gateway queue full: try_send refused"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert!(again.already_installed);
    assert_eq!(again.released, Cash::ZERO);
    assert_eq!(fixture.core.seq(), sequence_before);
    assert!(fixture.core.drain_events().is_empty());

    replay_matches(&fixture.core, &opening, &events);
}

#[test]
fn proven_not_sent_is_refused_after_any_actual_send_evidence() {
    // WRITER_STARTED already installed -> the order is delivered/at-risk, never "unsent".
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    let started = TransportFact {
        writer_id: "gw-i04".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(order.logical_order_id, order.auth_generation, 0),
        logical_order_id: order.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"writer-start"),
        clock: fixture.mono(),
        causal_ref: None,
    };
    fixture
        .core
        .install_transport_fact(&started, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    let error = fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::WriterChannelClosed,
            &evidence("closed"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("cannot be proven not sent"));
    assert!(fixture.reserved_quote().is_positive());
    assert_eq!(
        fixture.core.order(&order.logical_order_id).unwrap().state.as_str(),
        "SENT"
    );

    // A fill report installed first also blocks any "unsent" claim.
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    let started = TransportFact {
        writer_id: "gw-i04".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(order.logical_order_id, order.auth_generation, 0),
        logical_order_id: order.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"writer-start"),
        clock: fixture.mono(),
        causal_ref: None,
    };
    fixture
        .core
        .install_transport_fact(&started, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    fixture
        .core
        .install_transport_fact(
            &TransportFact {
                writer_id: "gw-i04".into(),
                writer_sequence: 2,
                attempt_id: started.attempt_id,
                logical_order_id: order.logical_order_id,
                kind: TransportKind::HandedOff,
                wire_digest: Digest::of(b"wire"),
                clock: fixture.mono(),
                causal_ref: None,
            },
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert!(fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &evidence("late notice"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .is_err());
    // The already-sent order is not in the restart-ambiguous set.
    assert!(fixture.core.unsubmitted_orders().is_empty());
}

// ---------------------------------------------------------------------------------------
// 2. Ambiguous delivery: obligation held (no release, no resend, no new identity),
//    then a late verifiable fill/terminal installs exactly once.
// ---------------------------------------------------------------------------------------

#[test]
fn ambiguous_delivery_holds_obligation_and_late_fill_installs_once() {
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    let reserved_before = fixture.reserved_quote();
    let revision_before = fixture.core.financial_revision();
    let order_count_before = fixture.core.orders().count();

    let held = fixture
        .core
        .hold_unknown_obligation(
            &order.logical_order_id,
            AmbiguousDeliveryReason::OutcomeFactMissing,
            &evidence("writer fact missing after crash"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert!(held.reservation_held);
    assert!(held.reservation_held);
    assert_eq!(held.released, Cash::ZERO);
    assert_eq!(held.order_id, order.logical_order_id);
    assert_eq!(held.client_order_id, order.client_order_id.as_str());
    assert!(!held.writer_started);
    assert!(!held.handed_off);
    assert_eq!(held.state.as_str(), "INSTALLED");
    // Obligation held: nothing released, no financial responsibility mutated.
    assert_eq!(fixture.reserved_quote(), reserved_before);
    assert_eq!(fixture.core.financial_revision(), revision_before);
    assert_eq!(fixture.core.orders().count(), order_count_before);
    assert!(fixture.core.unsubmitted_orders().len() == 1);

    // A late verifiable partial fill installs on the UNKNOWN-held obligation exactly once.
    let report = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-r1-i04").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: "venue-late-1".into(),
        client_order_id: order.client_order_id.as_str().to_string(),
        native_trade_id: Some("native-late-1".into()),
        kind: VenueReportKind::PartiallyFilled,
        qty: Qty::parse("0.4").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: cash("0.04"),
        fee_asset: asset(QUOTE),
        time: fixture.logical.clone(),
        provenance: "venue:late".into(),
    };
    // Same client id on the wrong real account cannot bind a venue id, install a
    // fill or consume the legal late report's dedup identity.
    let wrong = VenueReport{account:AccountId::new("foreign-account").unwrap(),..report.clone()};
    assert!(fixture.core.apply_report(&wrong,&fixture.logical.clone(),&fixture.mono()).is_err());
    assert_eq!(fixture.core.financial_revision(),revision_before);
    assert_eq!(fixture.reserved_quote(),reserved_before);
    assert!(fixture.core.order(&order.logical_order_id).unwrap().venue_order_id.is_none());
    fixture
        .core
        .apply_report(&report, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    // Duplicate native fill is an exact duplicate, never a second economic fill.
    fixture
        .core
        .apply_report(&report, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    let entry = fixture.core.order(&order.logical_order_id).unwrap();
    assert_eq!(entry.filled_qty.to_canonical(), "0.4");
    assert_eq!(entry.state.as_str(), "PARTIALLY_FILLED");
    assert!(entry.is_open());

    // Terminal cancel releases the remaining reservation exactly once.
    let cancel = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-r1-i04").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: "venue-late-1".into(),
        client_order_id: order.client_order_id.as_str().to_string(),
        native_trade_id: None,
        kind: VenueReportKind::Canceled,
        qty: Qty::parse("0.4").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        fee_asset: asset(QUOTE),
        time: fixture.logical.clone(),
        provenance: "venue:late".into(),
    };
    fixture
        .core
        .apply_report(&cancel, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    assert_eq!(fixture.reserved_quote(), Cash::ZERO);
    let released = fixture
        .core
        .order(&order.logical_order_id)
        .unwrap()
        .released;
    assert!(released.is_positive());
    // Repeating the terminal report is idempotent and does not release twice.
    let released_before_repeat = released;
    fixture
        .core
        .apply_report(&cancel, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    assert_eq!(
        fixture
            .core
            .order(&order.logical_order_id)
            .unwrap()
            .released,
        released_before_repeat
    );
}

#[test]
fn ambiguous_hold_rejects_evidenced_or_terminal_orders() {
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    // Only orders with no actual-send evidence are ambiguous.
    let started = TransportFact {
        writer_id: "gw-i04".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(order.logical_order_id, order.auth_generation, 0),
        logical_order_id: order.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"writer-start"),
        clock: fixture.mono(),
        causal_ref: None,
    };
    fixture
        .core
        .install_transport_fact(&started, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    assert!(fixture
        .core
        .hold_unknown_obligation(
            &order.logical_order_id,
            AmbiguousDeliveryReason::SubmitOutcomeUnverified,
            &evidence("bad call"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .is_err());
    // Never-sent proof cannot be installed after a WRITER_STARTED either (see above), so a
    // truly ambiguous order remains held until a verifiable report resolves it.
}

#[test]
fn ambiguous_obligation_can_later_be_resolved_by_trusted_not_sent_proof() {
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    fixture
        .core
        .hold_unknown_obligation(
            &order.logical_order_id,
            AmbiguousDeliveryReason::WriterVanishedInFlight,
            &evidence("writer died, no fact log entry"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert_eq!(fixture.core.unsubmitted_orders().len(), 1);
    // The writer fact log later proves the order was never dequeued: the trusted Core may
    // now install the legal PROVEN_NOT_SENT disposition and release once.
    let receipt = fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::WriterChannelClosed,
            &evidence("fact log: no WRITER_STARTED for this logical order"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    assert!(!receipt.already_installed);
    assert!(receipt.released.is_positive());
    assert_eq!(
        fixture.core.order(&order.logical_order_id).unwrap().state.as_str(),
        "PROVEN_NOT_SENT"
    );
    assert!(fixture.core.unsubmitted_orders().is_empty());

    // A fill claim after proven-not-sent is a contradiction and is refused (never silently
    // repurposed as an unsent or delivered state).
    let report = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-r1-i04").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: "venue-contradiction".into(),
        client_order_id: order.client_order_id.as_str().to_string(),
        native_trade_id: Some("native-contradiction".into()),
        kind: VenueReportKind::Filled,
        qty: Qty::parse("1").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: cash("0.1"),
        fee_asset: asset(QUOTE),
        time: fixture.logical.clone(),
        provenance: "venue:late".into(),
    };
    assert!(fixture
        .core
        .apply_report(&report, &fixture.logical.clone(), &fixture.mono())
        .is_err());
}

// ---------------------------------------------------------------------------------------
// 3. Snapshot/replay: disposition state survives crash/rebuild exactly.
// ---------------------------------------------------------------------------------------

#[test]
fn disposition_state_survives_snapshot_restore() {
    let mut fixture = Fixture::new();
    let held_order = fixture.admit(Side::Buy, "100", "1");
    let not_sent_order = fixture.admit(Side::Buy, "100", "1");
    fixture
        .core
        .hold_unknown_obligation(
            &held_order.logical_order_id,
            AmbiguousDeliveryReason::OutcomeFactMissing,
            &evidence("crash"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    fixture
        .core
        .install_local_not_sent(
            &not_sent_order.logical_order_id,
            LocalNotSentReason::WriterQueueFull,
            &evidence("full queue"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    let snapshot = fixture.core.to_state_json();

    let restored = EconomicCore::from_state_json(&snapshot).unwrap();
    assert_eq!(restored.semantic_digest(), fixture.core.semantic_digest());
    let ambiguous = restored.unsubmitted_orders();
    assert_eq!(ambiguous.len(), 1);
    assert_eq!(ambiguous[0].order_id, held_order.logical_order_id);
    assert_eq!(
        restored
            .order(&not_sent_order.logical_order_id)
            .unwrap()
            .state
            .as_str(),
        "PROVEN_NOT_SENT"
    );
    // The restored core can still resolve the ambiguous obligation with a late fill.
    let mut restored = restored;
    let report = VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-r1-i04").unwrap(),
        instrument: InstrumentId::new(INSTRUMENT).unwrap(),
        venue_order_id: "venue-after-restore".into(),
        client_order_id: held_order.client_order_id.as_str().to_string(),
        native_trade_id: Some("native-after-restore".into()),
        kind: VenueReportKind::Filled,
        qty: Qty::parse("1").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: cash("0.1"),
        fee_asset: asset(QUOTE),
        time: fixture.logical.clone(),
        provenance: "venue:late".into(),
    };
    restored
        .apply_report(&report, &fixture.logical.clone(), &fixture.mono())
        .unwrap();
    let entry = restored.order(&held_order.logical_order_id).unwrap();
    assert_eq!(entry.state.as_str(), "FILLED");
    assert_eq!(entry.filled_qty.to_canonical(), "1");
}

// ---------------------------------------------------------------------------------------
// 4. Duplicate accepted decisions never resubmit and never issue a new order identity.
// ---------------------------------------------------------------------------------------

#[test]
fn duplicate_decision_returns_original_receipt_without_resubmission() {
    let mut fixture = Fixture::new();
    let proposal = fixture.proposal(Side::Buy, "100", "1");
    let first = fixture
        .core
        .admit_decision(
            &proposal,
            &fixture.logical.clone(),
            &fixture.mono(),
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    assert!(first.installed);
    assert!(first.should_submit);
    assert!(!first.duplicate);
    let order_id = first.receipt.order_refs[0].logical_order_id;

    // Clear the outbox so the duplicate call cannot be mistaken for new responsibility.
    fixture.core.drain_events();
    let second = fixture
        .core
        .admit_decision(
            &proposal,
            &fixture.logical.clone(),
            &fixture.mono(),
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    assert!(second.duplicate);
    assert!(!second.installed);
    assert!(!second.should_submit);
    assert!(second.submission_refs().is_empty());
    assert_eq!(second.receipt.order_refs.len(), 1);
    assert_eq!(
        second.receipt.order_refs[0].logical_order_id,
        order_id,
        "the original order identity is returned, never a new one"
    );
    assert!(fixture.core.orders().all(|(id, _)| *id == order_id));
    assert_eq!(fixture.core.orders().count(), 1);
}

// ---------------------------------------------------------------------------------------
// 5. Evidence JSON of the dispositions is stable and self-describing.
// ---------------------------------------------------------------------------------------

#[test]
fn disposition_receipts_serialize_for_status_evidence() {
    let mut fixture = Fixture::new();
    let order = fixture.admit(Side::Buy, "100", "1");
    let receipt = fixture
        .core
        .install_local_not_sent(
            &order.logical_order_id,
            LocalNotSentReason::SealedBeforeHandoff,
            &evidence("sealed"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    let json = receipt.to_json();
    assert_eq!(json.str_field("schema").unwrap(), "myrmeon-local-not-sent/1");
    assert_eq!(
        json.str_field("reason").unwrap(),
        "SEALED_BEFORE_HANDOFF"
    );
    assert_eq!(
        json.str_field("writer_id").unwrap(),
        &myrmeon_core::core::local_not_sent_writer_id(&order.logical_order_id)
    );

    let order2 = fixture.admit(Side::Buy, "100", "1");
    let held = fixture
        .core
        .hold_unknown_obligation(
            &order2.logical_order_id,
            AmbiguousDeliveryReason::FactInstallRejected,
            &evidence("install error"),
            &fixture.logical.clone(),
            &fixture.mono(),
        )
        .unwrap();
    let held_json = held.to_json();
    assert_eq!(
        held_json.str_field("schema").unwrap(),
        myrmeon_core::core::UNKNOWN_OBLIGATION_SCHEMA
    );
    assert_eq!(held_json.str_field("disposition").unwrap(), "UNKNOWN_HELD");
    assert_eq!(held_json.str_field("delivery_outcome").unwrap(), "UNKNOWN");
    assert!(held_json.bool_field("reservation_held").unwrap());
    assert_eq!(held_json.str_field("released").unwrap(), "0");
}
