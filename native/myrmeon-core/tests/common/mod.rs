//! Shared fixtures for the V2.1 economic-kernel integration tests.
//!
//! These tests use only the public `myrmeon_core` API, exactly like the runtime/recovery
//! workstreams do, so they double as the integration contract for the durable replay API.

#![allow(dead_code)]

use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig,
};
use myrmeon_core::event::{
    Action, ApprovedOrderRef, DecisionProposal, TransportFact, TransportKind, VenueReport,
    VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, ScopeId, SendAttemptId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, LogicalTime, MonoTime, TimelineId};

pub struct Fixture {
    pub core: EconomicCore,
    pub strategy: StrategyId,
    pub timeline: TimelineId,
    pub logical: LogicalTime,
    pub mono: MonoTime,
}

pub fn strategy(name: &str) -> StrategyId {
    StrategyId::new(name).unwrap()
}

pub fn asset(name: &str) -> AssetId {
    AssetId::new(name).unwrap()
}

pub fn config(product: Product, instrument: &str) -> EconomicCoreConfig {
    let descriptor = descriptor_for(
        "dom-sim",
        "risk-sim",
        Mode::Paper,
        "sim",
        "acct-sim",
        instrument,
        product,
        &["BTC", "USDT"],
    )
    .unwrap();
    EconomicCoreConfig {
        descriptor,
        base: AssetId::new("BTC").unwrap(),
        quote: AssetId::new("USDT").unwrap(),
        fee_bps: Bps(10),
        limits: RiskLimits {
            max_order_notional: Cash::parse("100000").unwrap(),
            min_order_notional: Cash::parse("1").unwrap(),
            max_in_flight_notional: Cash::parse("200000").unwrap(),
            max_open_orders: 16,
            max_position_notional: Cash::ZERO,
            max_account_position_notional: Cash::ZERO,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
        },
        capital: CapitalAuthorization::fixed(Cash::parse("100000").unwrap()),
        client_namespace: "acct.run".into(),
        logical_run: LogicalRunId::new("run-1").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    }
}

fn build(mut core: EconomicCore, timeline: TimelineId) -> Fixture {
    core.install_balance(&asset("USDT"), Cash::parse("10000").unwrap())
        .unwrap();
    core.install_balance(&asset("BTC"), Cash::parse("2").unwrap())
        .unwrap();
    let clock = AuthorityClockHandle::new("boot-integration");
    Fixture {
        core,
        strategy: strategy("s1"),
        logical: LogicalTime::new(timeline.clone(), 1_000),
        mono: clock.now(),
        timeline,
    }
}

pub fn spot_core() -> Fixture {
    let timeline = TimelineId::new("tl-integration").unwrap();
    let core = EconomicCore::new(config(Product::Spot, "BTCUSDT"), timeline.clone()).unwrap();
    build(core, timeline)
}

pub fn perp_core() -> Fixture {
    let timeline = TimelineId::new("tl-integration").unwrap();
    let mut core = EconomicCore::new(
        config(Product::Perpetual, "BTCUSDT-PERP"),
        timeline.clone(),
    )
    .unwrap();
    core.set_perp_margin_params(
        myrmeon_core::perp::PerpMarginParams::new(Bps(1_000), Bps(500)).unwrap(),
    )
    .unwrap();
    build(core, timeline)
}

pub fn make_proposal(
    fixture: &Fixture,
    strategy: &StrategyId,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
    product: Product,
    instrument: &str,
) -> DecisionProposal {
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: LogicalRunId::new("run-1").unwrap(),
        scope: ScopeId::new(format!("sim-{instrument}")).unwrap(),
        schedule_digest: Digest::of(b"schedule"),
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
    let cut = cut_ref(&format!("sim-{instrument}"), slot as u64 + 1, &fixture.timeline).unwrap();
    proposal_for(
        decision_key,
        trigger,
        cut,
        strategy.clone(),
        LogicalRunId::new("run-1").unwrap(),
        1,
        0,
        vec![Action::PlaceIoc {
            venue: VenueId::new("sim").unwrap(),
            instrument: InstrumentId::new(instrument).unwrap(),
            product,
            side,
            price: Price::parse(price).unwrap(),
            qty: Qty::parse(qty).unwrap(),
        }],
    )
}

pub fn transport_start(
    fixture: &Fixture,
    order_ref: &ApprovedOrderRef,
    writer_id: &str,
    writer_sequence: u64,
) -> TransportFact {
    TransportFact {
        writer_id: writer_id.into(),
        writer_sequence,
        attempt_id: SendAttemptId::derive(order_ref.logical_order_id, 1, 0),
        logical_order_id: order_ref.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"wire"),
        clock: fixture.mono.clone(),
        causal_ref: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn fill_report(
    fixture: &Fixture,
    order_ref: &ApprovedOrderRef,
    kind: VenueReportKind,
    qty: &str,
    price: &str,
    fee: &str,
    native_trade_id: &str,
    instrument: &str,
) -> VenueReport {
    VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: VenueId::new("sim").unwrap(),
        account: AccountId::new("acct-sim").unwrap(),
        instrument: InstrumentId::new(instrument).unwrap(),
        venue_order_id: format!("v-{}", order_ref.client_order_id.as_str()),
        client_order_id: order_ref.client_order_id.as_str().to_string(),
        native_trade_id: Some(native_trade_id.to_string()),
        kind,
        qty: Qty::parse(qty).unwrap(),
        price: Price::parse(price).unwrap(),
        fee: Cash::parse(fee).unwrap(),
        fee_asset: AssetId::new("USDT").unwrap(),
        time: fixture.logical.clone(),
        provenance: "sim".into(),
    }
}

pub fn run_report(
    fixture: &mut Fixture,
    order_ref: &ApprovedOrderRef,
    kind: VenueReportKind,
    qty: &str,
    price: &str,
    fee: &str,
    native_trade_id: &str,
    instrument: &str,
    writer_id: &str,
    writer_sequence: u64,
) {
    let start = transport_start(fixture, order_ref, writer_id, writer_sequence);
    fixture
        .core
        .install_transport_fact(&start, &fixture.logical.clone(), &fixture.mono.clone())
        .unwrap();
    let report = fill_report(
        fixture,
        order_ref,
        kind,
        qty,
        price,
        fee,
        native_trade_id,
        instrument,
    );
    fixture
        .core
        .apply_report(&report, &fixture.logical.clone(), &fixture.mono.clone())
        .unwrap();
}

/// Recompute the digest after one deliberate corruption so the decoder must
/// check the economic evidence, even if the outer checksum is valid.
pub fn assert_snapshot_field_rejected(
    core: &EconomicCore,
    path: &[&str],
    key: &str,
    replacement: Option<myrmeon_core::Json>,
) {
    use myrmeon_core::Json;
    let mut body = core.semantic_snapshot();
    let mut field = &mut body;
    for part in path {
        field = match field {
            Json::Object(map) => map.get_mut(*part).unwrap(),
            Json::Array(rows) => &mut rows[part.parse::<usize>().unwrap()],
            _ => panic!("invalid fixture path {path:?}"),
        };
    }
    let Json::Object(fields) = field else { panic!("expected a row at {path:?}") };
    let previous = fields.remove(key);
    assert_ne!(previous, replacement, "unchanged fixture field {key}");
    if let Some(value) = replacement {
        fields.insert(key.to_owned(), value);
    }
    let digest = Digest::of_json(&body);
    let malformed = body.set("digest", Json::str(digest.hex()));
    assert!(EconomicCore::from_state_json(&malformed).is_err(), "accepted {path:?}.{key}");
}
