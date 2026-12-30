//! task-10 requirements 5-7: atomic economic installation, duplicate accepted decisions
//! that are never resubmitted/re-reserved, and stable logical identity across restart.
//!
//! The frozen R08 canonical state/event bytes are intentionally not touched: the
//! consumed-trigger identity index is additive (`decision_identity_state_json`) and the
//! semantic snapshot stays byte-identical, so `tests/crypto_compat.rs` keeps its gate.

use myrmeon_core::coordination::{classify_rejection_code, is_business_rejection_code, RejectionClass};
use myrmeon_core::core::{
    cut_ref, decision_origin_digest, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig,
};
use myrmeon_core::error::EconError;
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, Disposition, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId,
    LogicalOrderId, LogicalRunId, Mode, Product, ScopeId, SendAttemptId, Side, StrategyId,
    TriggerKey, VenueId,
};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, MonoTime, TimelineId};
use std::collections::BTreeSet;

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

fn strategy(name: &str) -> StrategyId {
    StrategyId::new(name).unwrap()
}

struct Fixture {
    core: EconomicCore,
    strategy: StrategyId,
    timeline: TimelineId,
    logical: LogicalTime,
    mono: MonoTime,
}

fn fixture_with(limits: RiskLimits, quote_allocation: &str, btc_inventory: &str) -> Fixture {
    let timeline = TimelineId::new("tl-contract").unwrap();
    let descriptor = descriptor_for(
        "dom-sim",
        "risk-sim",
        Mode::Paper,
        "sim",
        "acct-sim",
        "BTCUSDT",
        Product::Spot,
        &["BTC", "USDT"],
    )
    .unwrap();
    let config = EconomicCoreConfig {
        descriptor,
        base: asset("BTC"),
        quote: asset("USDT"),
        fee_bps: Bps(10),
        limits,
        capital: CapitalAuthorization::fixed(cash("100000")),
        client_namespace: "acct.run".into(),
        logical_run: LogicalRunId::new("run-1").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&asset("USDT"), cash("10000")).unwrap();
    core.install_balance(&asset("BTC"), cash("5")).unwrap();
    let strategy = strategy("s1");
    core.allocate(&strategy, &asset("USDT"), cash(quote_allocation))
        .unwrap();
    core.allocate_inventory(&strategy, &asset("BTC"), cash(btc_inventory), cash("100"))
        .unwrap();
    let clock = AuthorityClockHandle::new("boot-contract");
    Fixture {
        core,
        strategy,
        logical: LogicalTime::new(timeline.clone(), 1000),
        mono: clock.now(),
        timeline,
    }
}

fn default_limits() -> RiskLimits {
    RiskLimits {
        max_order_notional: cash("10000"),
        min_order_notional: cash("1"),
        max_in_flight_notional: cash("20000"),
        max_open_orders: 8,
        max_position_notional: Cash::ZERO,
        max_account_position_notional: Cash::ZERO,
        price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
    }
}

#[allow(clippy::too_many_arguments)]
fn proposal(
    fixture: &Fixture,
    occurrence: &str,
    slot: u32,
    predecessor_revision: u64,
    actions: Vec<Action>,
) -> DecisionProposal {
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: LogicalRunId::new("run-1").unwrap(),
        scope: ScopeId::new("sim-BTCUSDT").unwrap(),
        schedule_digest: Digest::of(b"schedule"),
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: occurrence.into(),
    };
    let key = DecisionKey {
        strategy_id: fixture.strategy.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision,
        decision_slot: DecisionSlot(slot),
    };
    let cut = cut_ref("sim-BTCUSDT", slot as u64 + 1, &fixture.timeline).unwrap();
    proposal_for(
        key,
        trigger,
        cut,
        fixture.strategy.clone(),
        LogicalRunId::new("run-1").unwrap(),
        1,
        predecessor_revision,
        actions,
    )
}

fn place(side: Side, price: &str, qty: &str) -> Action {
    Action::PlaceIoc {
        venue: VenueId::new("sim").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product: Product::Spot,
        side,
        price: Price::parse(price).unwrap(),
        qty: Qty::parse(qty).unwrap(),
    }
}

fn single(fixture: &Fixture, occurrence: &str, slot: u32, side: Side, price: &str, qty: &str) -> DecisionProposal {
    proposal(fixture, occurrence, slot, 0, vec![place(side, price, qty)])
}

#[derive(Default)]
struct FakeGateway {
    claimed: BTreeSet<LogicalOrderId>,
    attempts: u64,
    accepted: u64,
}

impl FakeGateway {
    /// One-shot claim per logical order id, exactly like the real Gateway writer.
    fn submit(&mut self, refs: &[ApprovedOrderRef]) -> u64 {
        let mut fresh = 0;
        for reference in refs {
            self.attempts += 1;
            if self.claimed.insert(reference.logical_order_id) {
                self.accepted += 1;
                fresh += 1;
            }
        }
        fresh
    }
}

fn fill_report(
    fixture: &Fixture,
    reference: &ApprovedOrderRef,
    kind: VenueReportKind,
    qty: &str,
    price: &str,
    fee: &str,
    trade: &str,
) -> VenueReport {
    VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-sim").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        venue_order_id: format!("v-{trade}"),
        client_order_id: reference.client_order_id.as_str().to_string(),
        native_trade_id: Some(trade.to_string()),
        kind,
        qty: Qty::parse(qty).unwrap(),
        price: Price::parse(price).unwrap(),
        fee: cash(fee),
        fee_asset: asset("USDT"),
        time: fixture.logical.clone(),
        provenance: "sim".into(),
    }
}

fn writer_start(fixture: &Fixture, reference: &ApprovedOrderRef, sequence: u64) -> myrmeon_core::event::TransportFact {
    myrmeon_core::event::TransportFact {
        writer_id: "gw-contract".into(),
        writer_sequence: sequence,
        attempt_id: SendAttemptId::derive(reference.logical_order_id, 1, 0),
        logical_order_id: reference.logical_order_id,
        kind: myrmeon_core::event::TransportKind::WriterStarted,
        wire_digest: Digest::of(b"wire"),
        clock: fixture.mono.clone(),
        causal_ref: None,
    }
}

// ---------------------------------------------------------------------------------------
// Requirement 6: duplicate accepted decision returns existing refs, never resubmits.
// ---------------------------------------------------------------------------------------

#[test]
fn duplicate_accepted_decision_is_never_resubmitted_or_re_reserved() {
    let fixture = fixture_with(default_limits(), "1000", "1");
    let mut core = fixture.core.clone();
    let decision = single(&fixture, "trade:1", 0, Side::Buy, "100", "2");
    let first = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert_eq!(first.receipt.disposition, Disposition::Accepted);
    assert!(first.installed);
    assert!(first.should_submit);
    assert_eq!(first.order_refs().len(), 1);
    let mut gateway = FakeGateway::default();
    assert_eq!(gateway.submit(first.submission_refs()), 1);
    let reserved_before = core
        .ledger()
        .strategy(&fixture.strategy)
        .unwrap()
        .assets
        .balance(&asset("USDT"))
        .reserved;
    assert_eq!(reserved_before, cash("200.2"));
    let seq_before = core.seq();
    let digest_before = core.semantic_digest();
    let events = core.drain_events();
    assert!(events
        .iter()
        .any(|event| event.event_type == myrmeon_core::event::DomainEventType::DecisionAccepted));

    // The caller retries the identical accepted decision (reconnect/ACK loss).
    let second = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(second.duplicate);
    assert!(!second.installed);
    assert!(!second.should_submit);
    assert_eq!(second.receipt.disposition, Disposition::Duplicate);
    assert!(second.submission_refs().is_empty());
    assert_eq!(
        second.receipt.order_refs
            .iter()
            .map(|reference| reference.logical_order_id)
            .collect::<Vec<_>>(),
        first
            .receipt
            .order_refs
            .iter()
            .map(|reference| reference.logical_order_id)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        second.receipt.order_refs[0].client_order_id,
        first.receipt.order_refs[0].client_order_id
    );
    // A conforming caller submits only `submission_refs`, so nothing is retried.
    assert_eq!(gateway.submit(second.submission_refs()), 0);
    assert_eq!(gateway.attempts, 1);
    assert_eq!(gateway.accepted, 1);
    // The duplicate changes no economic state and emits no event/sequence.
    assert_eq!(core.seq(), seq_before);
    assert_eq!(core.semantic_digest(), digest_before);
    assert!(core.drain_events().is_empty());
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        reserved_before
    );
    assert_eq!(core.metrics().open_orders, 1);
    assert_eq!(core.metrics().duplicate_decisions, 1);

    // A naive caller that ignores `should_submit` and replays the refs is stopped by the
    // one-shot Gateway claim: attempts grow but no second order is ever sent.
    assert_eq!(gateway.submit(&second.receipt.order_refs), 0);
    assert_eq!(gateway.attempts, 2);
    assert_eq!(gateway.accepted, 1);

    // Same key with a different payload is a conflict: no new responsibility, no resubmit.
    let mut mutated = decision.clone();
    mutated.actions = vec![place(Side::Buy, "100", "3")];
    let conflict = core
        .admit_decision(&mutated, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(matches!(
        conflict.receipt.disposition,
        Disposition::Conflict { ref code } if code == "SAME_KEY_DIFFERENT_PAYLOAD"
    ));
    assert!(!conflict.installed && !conflict.should_submit);
    assert_eq!(core.metrics().open_orders, 1);
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        reserved_before
    );
}

// ---------------------------------------------------------------------------------------
// Requirement 5: atomic economic installation, no partial reservation.
// ---------------------------------------------------------------------------------------

#[test]
fn multi_action_proposal_is_all_or_nothing_on_cumulative_funds() {
    let fixture = fixture_with(default_limits(), "1000", "1");
    let mut core = fixture.core.clone();
    let decision = proposal(
        &fixture,
        "trade:atomic-funds",
        0,
        0,
        vec![
            place(Side::Buy, "300", "2"),
            place(Side::Buy, "300", "2"),
        ],
    );
    let admission = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(matches!(
        admission.receipt.disposition,
        Disposition::Rejected { ref code } if code == "INSUFFICIENT_FUNDS"
    ));
    assert!(!admission.installed && !admission.should_submit);
    // Neither the first nor the second action reserved anything.
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .free,
        cash("1000")
    );
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        Cash::ZERO
    );
    assert_eq!(core.metrics().open_orders, 0);
    assert_eq!(core.financial_revision(), 0);
    assert!(core.orders().next().is_none());
    // The named rejection is the only event of this turn.
    let events = core.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].event_type,
        myrmeon_core::event::DomainEventType::DecisionRejected
    );
}

#[test]
fn multi_action_proposal_is_all_or_nothing_on_cumulative_risk() {
    let mut limits = default_limits();
    limits.max_order_notional = cash("10000");
    limits.max_in_flight_notional = cash("1000");
    let fixture = fixture_with(limits, "5000", "1");
    let mut core = fixture.core.clone();
    // Each action alone is under the in-flight limit, but the pair is not.
    let decision = proposal(
        &fixture,
        "trade:atomic-risk",
        0,
        0,
        vec![
            place(Side::Buy, "300", "2"),
            place(Side::Buy, "300", "2"),
        ],
    );
    let admission = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(matches!(
        admission.receipt.disposition,
        Disposition::Rejected { ref code } if code == "RISK_LIMIT"
    ));
    assert_eq!(core.metrics().open_orders, 0);
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        Cash::ZERO
    );
    assert_eq!(core.financial_revision(), 0);
}

#[test]
fn management_updates_never_clear_financial_responsibility() {
    use myrmeon_core::coordination::{BehaviorRule, GroupId, RuleKind};
    let fixture = fixture_with(default_limits(), "1000", "1");
    let mut core = fixture.core.clone();
    core.install_rules(vec![BehaviorRule {
        release_when_settled:false,
        id: "in-flight".into(),
        version: 1,
        kind: RuleKind::InFlightExclusive,
        group: GroupId::new("g-contract").unwrap(),
        scope: ScopeId::new("sim-BTCUSDT").unwrap(),
        members: [fixture.strategy.clone()].into_iter().collect(),
        assets: vec![asset("BTC")],
        opportunity: None,
    }])
    .unwrap();
    let decision = single(&fixture, "trade:mgmt", 0, Side::Buy, "100", "1");
    let admission = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(admission.installed);
    let reserved = core
        .ledger()
        .strategy(&fixture.strategy)
        .unwrap()
        .assets
        .balance(&asset("USDT"))
        .reserved;
    assert_eq!(reserved, cash("100.1"));
    // Replacing the rule set would orphan live behavior occupancy: refused, not "cleared".
    assert!(core.install_rules(Vec::new()).is_err());
    assert_eq!(core.behavior().rules().len(), 1);
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        reserved
    );
    // Management balance/allocation updates never erase existing reservations.
    core.install_balance(&asset("USDT"), cash("999999")).unwrap();
    core.allocate(&strategy("s1"), &asset("USDT"), cash("500"))
        .unwrap();
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        reserved
    );
    // Snapshot restore keeps the order, its fill accounting and the reservation exactly.
    let snapshot = core.to_state_json();
    let restored = EconomicCore::from_state_json(&snapshot).unwrap();
    assert_eq!(restored.semantic_digest(), core.semantic_digest());
    let order = restored
        .order_by_client_id(admission.receipt.order_refs[0].client_order_id.as_str())
        .unwrap();
    assert_eq!(order.reserved_cash, cash("100.1"));
    assert_eq!(
        restored
            .ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        reserved
    );
    // Only a real terminal event releases the responsibility; then the rule update is legal.
    let reference = &admission.receipt.order_refs[0];
    let start = writer_start(&fixture, reference, 1);
    core.install_transport_fact(&start, &fixture.logical, &fixture.mono)
        .unwrap();
    let cancel = fill_report(
        &fixture,
        reference,
        VenueReportKind::Canceled,
        "0",
        "100",
        "0",
        "cancel-mgmt",
    );
    core.apply_report(&cancel, &fixture.logical, &fixture.mono)
        .unwrap();
    assert_eq!(
        core.ledger()
            .strategy(&fixture.strategy)
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .reserved,
        Cash::ZERO
    );
    core.install_rules(Vec::new()).unwrap();
    assert!(core.behavior().rules().is_empty());
}

// ---------------------------------------------------------------------------------------
// Requirement 4: engineering contention is never a business rejection.
// ---------------------------------------------------------------------------------------

#[test]
fn engineering_contention_can_never_be_recorded_as_business_rejection() {
    let fixture = fixture_with(default_limits(), "1000", "1");
    let mut core = fixture.core.clone();
    let decision = single(&fixture, "trade:busy", 0, Side::Buy, "100", "1");
    for code in ["LOCK_BUSY", "LOCK_TIMEOUT", "BUSY", "QUEUE_FULL"] {
        assert_eq!(classify_rejection_code(code), RejectionClass::Engineering);
        assert!(!is_business_rejection_code(code));
        let error = core
            .record_rejection(&decision, code, "engineering only", &fixture.logical, &fixture.mono)
            .unwrap_err();
        assert!(matches!(error, EconError::InvalidInput(_)));
        assert_eq!(core.metrics().rejected_decisions, 0);
    }
    // A real business code is recorded as the decision disposition, without any install.
    let rejected = core
        .record_rejection(
            &decision,
            "BEHAVIOR_CONFLICT",
            "shared group held",
            &fixture.logical,
            &fixture.mono,
        )
        .unwrap();
    assert!(matches!(
        rejected.receipt.disposition,
        Disposition::Rejected { ref code } if code == "BEHAVIOR_CONFLICT"
    ));
    assert!(!rejected.installed);
    assert_eq!(core.metrics().open_orders, 0);
}

// ---------------------------------------------------------------------------------------
// Requirement 7: stable identity across restart and authorization generations.
// ---------------------------------------------------------------------------------------

#[test]
fn identity_is_stable_across_restart_generation_and_distinct_occurrences() {
    let fixture = fixture_with(default_limits(), "1000", "2");
    let mut core = fixture.core.clone();
    let decision = single(&fixture, "trade:id:1", 0, Side::Buy, "100", "2");
    let admission = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(admission.installed);
    let logical_order_id = admission.receipt.order_refs[0].logical_order_id;
    let client_order_id = admission.receipt.order_refs[0].client_order_id.clone();
    assert_eq!(
        decision_origin_digest(&decision),
        decision_origin_digest(&decision)
    );
    // The CoreAcceptedDecisionCursor is derived from durable receipt state and is stable.
    let cursor = core
        .accepted_decision_cursor(&decision.decision_key)
        .expect("accepted cursor");
    assert_eq!(cursor.decision_key, decision.decision_key.as_string());
    assert_eq!(
        cursor.accepted_decision_prefix,
        admission.receipt.accepted_cursor
    );
    assert_eq!(cursor.economic_revision, admission.receipt.economic_revision);
    assert_eq!(cursor.disposition, Disposition::Accepted);
    assert_eq!(cursor.intent_ids, vec![logical_order_id]);
    assert_eq!(
        myrmeon_core::core::CoreAcceptedDecisionCursor::from_json(&cursor.to_json()).unwrap(),
        cursor
    );
    // Restart: semantic snapshot restores the exact decision and the consumed-trigger
    // identity sidecar, so the identical accepted decision is a duplicate with the same refs.
    let snapshot = core.to_state_json();
    let identity = core.decision_identity_state_json();
    assert_eq!(identity.origins_count(), 1);
    let mut restored = EconomicCore::from_state_json(&snapshot).unwrap();
    assert_eq!(
        restored.accepted_decision_cursor(&decision.decision_key),
        Some(cursor.clone())
    );
    restored.restore_decision_identity_state(&identity).unwrap();
    let repeat = restored
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(repeat.duplicate && !repeat.installed && !repeat.should_submit);
    assert_eq!(
        repeat.receipt.order_refs[0].logical_order_id,
        logical_order_id
    );
    assert_eq!(repeat.receipt.order_refs[0].client_order_id, client_order_id);
    assert_eq!(restored.seq(), core.seq());
    assert_eq!(restored.metrics().open_orders, 1);

    // Re-hashing the same real trigger with a new predecessor must not derive a new order:
    // the restored sidecar maps the trigger origin to the first recorded decision.
    let rehashed = proposal(&fixture, "trade:id:1", 0, 7, vec![place(Side::Buy, "100", "2")]);
    assert_ne!(rehashed.decision_key.as_string(), decision.decision_key.as_string());
    let blocked = restored
        .admit_decision(&rehashed, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(!blocked.installed && !blocked.should_submit);
    assert_eq!(
        blocked.receipt.order_refs[0].logical_order_id,
        logical_order_id
    );
    assert_eq!(restored.metrics().open_orders, 1);
    assert!(restored.metrics().conflict_decisions >= 1);
    // A different real occurrence with identical price/quantity is distinct.
    let other_occurrence = single(&fixture, "trade:id:2", 1, Side::Buy, "100", "2");
    let accepted = restored
        .admit_decision(&other_occurrence, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(accepted.installed && accepted.should_submit);
    assert_ne!(
        accepted.receipt.order_refs[0].logical_order_id,
        logical_order_id
    );

    // An authorization generation bump is not a new action identity: the consumed trigger
    // still answers with the original disposition (no new order, no re-reserve).
    core.set_auth_generation(2);
    let stale_repeat = core
        .admit_decision(&decision, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(stale_repeat.duplicate && !stale_repeat.should_submit);
    assert_eq!(
        stale_repeat.receipt.order_refs[0].logical_order_id,
        logical_order_id
    );
    // A genuinely new decision with the old generation is rejected, never silently resent.
    let fresh = single(&fixture, "trade:id:3", 2, Side::Buy, "100", "1");
    let stale = core
        .admit_decision(&fresh, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(matches!(
        stale.receipt.disposition,
        Disposition::Rejected { ref code } if code == "STALE_AUTH_GENERATION"
    ));
    // The refused identity stays refused: a new authorization generation never re-executes
    // an old decision (no new order/reservation, same recorded disposition).
    let mut retried = fresh.clone();
    retried.auth_generation = 2;
    let retried = core
        .admit_decision(&retried, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(retried.duplicate && !retried.installed && !retried.should_submit);
    // A genuinely new real occurrence under the new generation is accepted normally.
    let mut authorized = single(&fixture, "trade:id:4", 3, Side::Buy, "100", "1");
    authorized.auth_generation = 2;
    let accepted = core
        .admit_decision(&authorized, &fixture.logical, &fixture.mono, None)
        .unwrap();
    assert!(accepted.installed);

    // The identity sidecar refuses entries that point at decisions durable state never had.
    let forged = myrmeon_core::json::Json::object()
        .set("schema", myrmeon_core::json::Json::str(myrmeon_core::core::DECISION_IDENTITY_SCHEMA))
        .set(
            "origins",
            myrmeon_core::json::Json::array(vec![myrmeon_core::json::Json::object()
                .set("origin", myrmeon_core::json::Json::str(Digest::of(b"forged").hex()))
                .set(
                    "decision_key",
                    myrmeon_core::json::Json::str(Digest::of(b"unknown-decision").hex()),
                )]),
        );
    assert!(restored.restore_decision_identity_state(&forged).is_err());
}

/// Small extension trait so the test can assert the number of guarded origins.
trait IdentityExt {
    fn origins_count(&self) -> usize;
}

impl IdentityExt for myrmeon_core::json::Json {
    fn origins_count(&self) -> usize {
        self.get("origins")
            .and_then(myrmeon_core::json::Json::as_array)
            .map(|origins| origins.len())
            .unwrap_or(0)
    }
}

#[path = "decision_contract/request_contention.rs"]
mod request_contention;
