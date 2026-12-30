//! Requirement 2: independent perpetual margin/position risk domain.
//!
//! The perpetual path must never reuse the spot inventory algorithm: quote-only cash,
//! signed position, weighted entry price, explicit initial/maintenance margin,
//! reduce-only/close-only enforcement, realized/unrealized PnL and separate fee
//! accounting.

mod common;

use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::{Disposition, DomainEvent, VenueReportKind};
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use myrmeon_core::fixed::{Cash, Price};
use myrmeon_core::ids::{Product, Side};
use myrmeon_core::perp::{PerpMarginParams, PerpOrderOptions};
use myrmeon_core::state::ReplayDisposition;
use common::*;

const INSTRUMENT: &str = "BTCUSDT-PERP";

fn cash(text: &str) -> Cash {
    Cash::parse(text).unwrap()
}

fn funded_perp() -> Fixture {
    let mut fixture = perp_core();
    fixture
        .core
        .allocate(&strategy("s1"), &asset("USDT"), cash("10000"))
        .unwrap();
    fixture
}

fn breached_after_parent_stop() -> (Json, Vec<DomainEvent>, Json) {
    breach_fixture(false)
}

fn breach_fixture(late: bool) -> (Json, Vec<DomainEvent>, Json) {
    use myrmeon_core::event::DomainEventType;
    use myrmeon_core::market::{ChannelKind, Continuity, MarketPayload, NormalizedMarketEvent, SourceBinding};

    let mut f = funded_perp();
    let opening = f.core.to_state_json();
    assert_eq!(f.core.paper_margin_policy_source(), "UNVERIFIED");
    f.core.record_opening_paper_margin(&f.logical, &f.mono).unwrap();
    let proposal = make_proposal(&f, &strategy("s1"), 1, Side::Buy, "100", if late { "2" } else { "1" }, Product::Perpetual, INSTRUMENT);
    let reference = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap().order_refs.remove(0);
    let stop = f.core.stop("parent stop", &f.logical, &f.mono).unwrap();
    let kind = if late { VenueReportKind::PartiallyFilled } else { VenueReportKind::Filled };
    let report = fill_report(&f, &reference, kind, "1", "100", "0", "retained", INSTRUMENT);
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let domain = &f.core.config().descriptor;
    let mut mark = NormalizedMarketEvent {
        binding: SourceBinding { alias: "mark".into(), venue: domain.venue.clone(), product: Product::Perpetual,
            instrument: domain.instrument.clone(), channel: ChannelKind::PerpMark, schema_version: "controlled/1".into(),
            required_fields: vec!["price".into()], required_depth: 0, freshness_ns: 0, authorized_scope: "data:controlled".into() },
        kind: ChannelKind::PerpMark, schema_version: "controlled/1".into(), native_occurrence_id:"mark-1".into(),
        source_sequence:1, source_generation:1, occurred_at_ns:Some(1), received_at_ns:1, available_at_ns:1,
        logical_time:f.logical.clone(), provenance:"controlled".into(), rules_version:"1".into(),
        continuity: Continuity::complete(), payload:MarketPayload::PerpMark {price:Price::parse("94").unwrap()},
    };
    let first = f.core.enforce_paper_perp_maintenance(&mark, Some(report.report_digest()), &f.logical, &f.mono).unwrap().unwrap();
    assert!(first > stop);
    if late {
        let second = fill_report(&f, &reference, VenueReportKind::Filled, "1", "99", "0", "late", INSTRUMENT);
        f.core.apply_report(&second, &f.logical, &f.mono).unwrap();
    }
    mark.payload = MarketPayload::PerpMark {price:Price::parse("140").unwrap()};
    assert_eq!(f.core.enforce_paper_perp_maintenance(&mark, None, &f.logical, &f.mono).unwrap(), None);
    f.core.clear_stop();
    assert_eq!(f.core.stop_reason(), Some("parent stop"));
    let events = f.core.drain_events();
    assert_eq!(events[0].event_type, DomainEventType::PaperPerpMarginPolicyInstalled);
    let snapshot = f.core.to_state_json();
    (opening, events, snapshot)
}

const BREACH: &str = "paper_perp_maintenance_breach";

fn reissue(mut event: DomainEvent, payload: Json) -> DomainEvent {
    event.payload = payload;
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
    event
}

#[test]
fn paper_margin_retains_first_breach_after_parent_stop_snapshot_and_replay() {
    let (opening, events, snapshot) = breached_after_parent_stop();
    let restored = EconomicCore::from_state_json(&snapshot).unwrap();
    assert_eq!(restored.paper_maintenance_breach(), snapshot.get(BREACH));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.to_state_json(), snapshot);
    assert_eq!(replay.paper_margin_policy_source(), "OPENING_JOURNAL");
    let stop = events.last().unwrap();
    assert_eq!(replay.replay_event(stop).unwrap().disposition, ReplayDisposition::Duplicate);
    let mut later = stop.clone();
    later.sequence += 1;
    let err = replay.replay_event(&reissue(later, stop.payload.clone())).unwrap_err();
    assert!(err.to_string().contains("inconsistent Paper maintenance breach"), "{err}");
    assert_eq!(replay.to_state_json(), snapshot);
}

#[test]
fn paper_breach_recomputes_at_event_cut_and_rejects_atomic_batch_on_disagreement() {
    use myrmeon_core::market::{MarketPayload, NormalizedMarketEvent};
    let (opening, events, _) = breached_after_parent_stop();
    let (stop, prefix) = events.split_last().unwrap();
    let detail = stop.payload.get(BREACH).unwrap();
    let mark = detail.get("mark").unwrap();
    let mut decoded = NormalizedMarketEvent::from_json(mark).unwrap();
    decoded.payload = MarketPayload::PerpMark { price: Price::parse("140").unwrap() };
    let safe = decoded.to_json();
    decoded.binding.instrument = myrmeon_core::ids::InstrumentId::new("OTHER").unwrap();
    decoded.payload = MarketPayload::PerpMark { price: Price::parse("94").unwrap() };
    let mut core = EconomicCore::from_state_json(&opening).unwrap();
    let mut batch: Vec<_> = prefix.iter().collect();
    for (key, value) in [
        ("strategy", Json::str("other")),
        ("position_qty", Json::str("-1")),
        ("posted_margin", Json::str("11")),
        ("position_equity", Json::str("3")),
        ("maintenance_requirement", Json::str("4.70000001")),
        ("mark", mark.clone().set("digest", Json::str(Digest::of_json(mark).hex()))),
        ("mark", safe),
        ("mark", decoded.to_json()),
        ("checked_at_ns", Json::int(stop.logical_time.ticks_ns + 1)),
        ("report_digest", Json::str(Digest::of_json(detail).hex())),
        ("trigger", Json::str("AUTHORIZED_PERP_MARK")),
        ("margin_params", detail.get("margin_params").unwrap().clone().set("contract_multiplier", Json::int(2))),
    ] {
        let changed = reissue(stop.clone(), stop.payload.clone().set(BREACH, detail.clone().set(key, value)));
        let mut candidate = batch.clone();
        candidate.push(&changed);
        let err = core.replay_batch_atomic(&candidate).unwrap_err();
        assert!(err.to_string().contains("inconsistent Paper maintenance breach"), "{key} {err}");
        assert_eq!(core.to_state_json(), opening, "{key}");
    }
    batch.push(stop);
    core.replay_batch_atomic(&batch).unwrap();
    assert_eq!(core.stop_reason(), Some("parent stop"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    let policy = &events[0];
    let changed = reissue(policy.clone(), policy.payload.clone().set("contract_multiplier", Json::int(2)));
    let err = replay.replay_event(&changed).unwrap_err();
    assert!(err.to_string().contains("contract_multiplier"), "{err}");
    assert_eq!(replay.to_state_json(), opening);
    replay.replay_events(prefix).unwrap();
    let changed = reissue(stop.clone(), stop.payload.clone().set("reason", Json::str("other")));
    let err = replay.replay_event(&changed).unwrap_err();
    assert!(err.to_string().contains("inconsistent Paper maintenance breach"), "{err}");
    assert_eq!(replay.stop_reason(), Some("parent stop"));
    assert!(replay.paper_maintenance_breach().is_none());
}

#[test]
fn paper_breach_snapshot_keeps_original_basis_after_late_fill() {
    use myrmeon_core::ids::InstrumentId;
    let (opening, events, snapshot) = breach_fixture(true);
    let restored = EconomicCore::from_state_json(&snapshot).unwrap();
    let historical = restored.paper_maintenance_breach().unwrap();
    assert_eq!(historical.str_field("position_qty").unwrap(), "1");
    assert_eq!(historical.str_field("position_equity").unwrap(), "4");
    assert_eq!(restored.perp().signed_qty(&strategy("s1"), &InstrumentId::new(INSTRUMENT).unwrap()), cash("2"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.to_state_json(), snapshot);
}

#[test]
fn paper_breach_snapshot_requires_effective_stop_and_consistent_historical_requirement() {
    let (_, _, snapshot) = breached_after_parent_stop();
    let detail = snapshot.get(BREACH).unwrap().clone();
    for (field, value) in [
        ("stopped", Json::Bool(false)),
        ("stop_effective_event", Json::Null),
        ("stop_effective_event", Json::int(snapshot.int_field("seq").unwrap() + 1)),
        (BREACH, detail.clone().set("position_qty", Json::str("0"))),
        (BREACH, detail.clone().set("posted_margin", Json::str("-1"))),
        (BREACH, detail.clone().set("maintenance_requirement", Json::str("4.71"))),
        (BREACH, detail.clone().set("position_equity", Json::str("4.7"))),
        (BREACH, detail.clone().set("mark_price", Json::str("93"))),
        (BREACH, detail.clone().set("report_digest", Json::Null)),
    ] {
        let Json::Object(mut fields) = snapshot.clone().set(field, value) else { unreachable!() };
        fields.remove("digest");
        let body = Json::Object(fields);
        let seal = Digest::of_json(&body);
        let err = EconomicCore::from_state_json(&body.set("digest", Json::str(seal.hex()))).err().unwrap();
        assert!(err.to_string().contains("inconsistent Paper maintenance breach"), "{field} {err}");
    }
}

#[test]
fn old_perp_snapshot_never_attests_an_unrecorded_margin_policy() {
    use myrmeon_core::{core::EconomicCore, json::Json};
    let document = Json::parse(include_str!("fixtures/v1-perp-cost-journal.json")).unwrap();
    for field in ["opening", "open_snapshot", "flat_snapshot"] {
        let err = EconomicCore::from_state_json(document.get(field).unwrap()).err().unwrap();
        assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{field}: {err}");
    }
}

#[test]
fn perp_margin_position_pnl_and_fees_are_independent_of_spot() {
    let mut fixture = funded_perp();
    let s1 = strategy("s1");
    let usdt = asset("USDT");

    // Reduce-only before any position is a hard rejection, never an opening order.
    let early_reduce = make_proposal(&fixture, &s1, 0, Side::Sell, "100", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &early_reduce,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::reduce_only()],
        )
        .unwrap();
    assert!(matches!(
        receipt.disposition,
        Disposition::Rejected { ref code } if code == "PERP_ORDER_INVALID"
    ));

    // Open long 2 contracts at 100: 10% initial margin (20) + ceiled fee (0.2).
    let open = make_proposal(&fixture, &s1, 1, Side::Buy, "100", "2", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit(&open, &fixture.logical.clone(), &fixture.mono.clone(), None)
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let open_ref = receipt.order_refs[0].clone();
    assert_eq!(open_ref.reserved_cash, cash("20.2"));
    assert_eq!(open_ref.reserved_qty.raw(), 0);
    run_report(
        &mut fixture,
        &open_ref,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.2",
        "t1",
        INSTRUMENT,
        "gw-perp",
        1,
    );
    let position = fixture
        .core
        .perp()
        .position(&s1, &myrmeon_core::ids::InstrumentId::new(INSTRUMENT).unwrap())
        .unwrap()
        .clone();
    assert_eq!(position.qty, cash("2"));
    assert_eq!(position.entry_price, Price::parse("100").unwrap());
    assert_eq!(position.margin, cash("20"));
    assert_eq!(position.realized_pnl, Cash::ZERO);
    assert_eq!(position.fees_paid, cash("0.2"));
    let book = fixture.core.ledger().strategy(&s1).unwrap();
    assert_eq!(book.assets.balance(&usdt).free, cash("9979.8"));
    assert_eq!(book.assets.balance(&usdt).reserved, Cash::ZERO);
    // Unrealized PnL and equity at a caller-supplied exact mark.
    let three_digit_mark = Price::parse("120").unwrap();
    assert_eq!(position.unrealized_pnl(three_digit_mark).unwrap(), cash("40"));
    assert_eq!(position.equity(three_digit_mark).unwrap(), cash("60"));
    assert_eq!(
        fixture
            .core
            .perp()
            .unrealized_pnl(&s1, &position.instrument, three_digit_mark)
            .unwrap(),
        cash("40")
    );
    // No base-asset inventory exists in a perpetual domain.
    assert_eq!(
        fixture
            .core
            .ledger()
            .strategy(&s1)
            .unwrap()
            .assets
            .balance(&asset("BTC"))
            .free,
        Cash::ZERO
    );

    // A plain sell larger than the long would flip the position: rejected fail-closed.
    let flip = make_proposal(&fixture, &s1, 2, Side::Sell, "120", "3", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit(&flip, &fixture.logical.clone(), &fixture.mono.clone(), None)
        .unwrap();
    assert!(matches!(
        receipt.disposition,
        Disposition::Rejected { ref code } if code == "PERP_ORDER_INVALID"
    ));
    // Reduce-only on the wrong side is rejected.
    let wrong_side = make_proposal(&fixture, &s1, 3, Side::Buy, "120", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &wrong_side,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::reduce_only()],
        )
        .unwrap();
    assert!(matches!(
        receipt.disposition,
        Disposition::Rejected { ref code } if code == "PERP_ORDER_INVALID"
    ));
    // Close-only with the wrong quantity is rejected; exact close-only is accepted.
    let incomplete_close = make_proposal(&fixture, &s1, 4, Side::Sell, "120", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &incomplete_close,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::close_only()],
        )
        .unwrap();
    assert!(matches!(
        receipt.disposition,
        Disposition::Rejected { ref code } if code == "PERP_ORDER_INVALID"
    ));
    let close = make_proposal(&fixture, &s1, 5, Side::Sell, "120", "2", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &close,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::close_only()],
        )
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let close_ref = receipt.order_refs[0].clone();
    assert_eq!(close_ref.reserved_cash, cash("0.24"));
    run_report(
        &mut fixture,
        &close_ref,
        VenueReportKind::Filled,
        "2",
        "120",
        "0.24",
        "t2",
        INSTRUMENT,
        "gw-perp",
        2,
    );
    let position = fixture
        .core
        .perp()
        .position(&s1, &myrmeon_core::ids::InstrumentId::new(INSTRUMENT).unwrap())
        .unwrap()
        .clone();
    assert!(position.is_flat());
    assert_eq!(position.margin, Cash::ZERO);
    assert_eq!(position.entry_price, Price::ZERO);
    assert_eq!(position.realized_pnl, cash("40"));
    assert_eq!(position.fees_paid, cash("0.44"));
    let book = fixture.core.ledger().strategy(&s1).unwrap();
    assert_eq!(book.assets.balance(&usdt).free, cash("10039.56"));
    assert_eq!(book.assets.balance(&usdt).reserved, Cash::ZERO);
    assert_eq!(book.fees_paid, cash("0.44"));
    let mut expected = std::collections::BTreeMap::new();
    expected.insert(usdt.clone(), cash("10039.56"));
    expected.insert(asset("BTC"), cash("2"));
    fixture.core.check_integrity(&expected).unwrap();
    // Maintenance margin is a pure exact read at a mark, never a float estimate.
    assert!(PerpMarginParams::new(myrmeon_core::fixed::Bps(1_000), myrmeon_core::fixed::Bps(500)).is_ok());
}

#[test]
fn perp_maintenance_breach_is_detected_at_an_exact_mark() {
    let mut fixture = funded_perp();
    let s1 = strategy("s1");
    let open = make_proposal(&fixture, &s1, 0, Side::Buy, "100", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit(&open, &fixture.logical.clone(), &fixture.mono.clone(), None)
        .unwrap();
    let open_ref = receipt.order_refs[0].clone();
    run_report(
        &mut fixture,
        &open_ref,
        VenueReportKind::Filled,
        "1",
        "100",
        "0.1",
        "t1",
        INSTRUMENT,
        "gw-perp",
        1,
    );
    let params = fixture.core.perp_params();
    // Long 1 @ 100 with 10 margin: at 80 equity 0, maintenance 4 -> breach.
    assert!(fixture
        .core
        .perp()
        .check_all_margin(Price::parse("80").unwrap(), params)
        .is_err());
    fixture
        .core
        .perp()
        .check_all_margin(Price::parse("101").unwrap(), params)
        .unwrap();
}

#[test]
fn perp_short_position_opens_reduces_and_accounts_exactly() {
    let mut fixture = funded_perp();
    let s1 = strategy("s1");
    let usdt = asset("USDT");
    // Open short 1 contract at 100: 10% margin + ceiled fee.
    let open = make_proposal(&fixture, &s1, 0, Side::Sell, "100", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit(&open, &fixture.logical.clone(), &fixture.mono.clone(), None)
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let open_ref = receipt.order_refs[0].clone();
    assert_eq!(open_ref.reserved_cash, cash("10.1"));
    run_report(
        &mut fixture,
        &open_ref,
        VenueReportKind::Filled,
        "1",
        "100",
        "0.1",
        "ts1",
        INSTRUMENT,
        "gw-perp",
        1,
    );
    let position = fixture
        .core
        .perp()
        .position(&s1, &myrmeon_core::ids::InstrumentId::new(INSTRUMENT).unwrap())
        .unwrap()
        .clone();
    assert!(position.is_short());
    assert_eq!(position.margin, cash("10"));
    assert_eq!(position.unrealized_pnl(Price::parse("90").unwrap()).unwrap(), cash("10"));
    // Reduce the short with a buy at 90 (realize +10, release 10 margin).
    let reduce = make_proposal(&fixture, &s1, 1, Side::Buy, "90", "1", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &reduce,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::close_only()],
        )
        .unwrap();
    let reduce_ref = receipt.order_refs[0].clone();
    assert_eq!(reduce_ref.reserved_cash, cash("0.09"));
    run_report(
        &mut fixture,
        &reduce_ref,
        VenueReportKind::Filled,
        "1",
        "90",
        "0.09",
        "ts2",
        INSTRUMENT,
        "gw-perp",
        2,
    );
    assert!(fixture
        .core
        .perp()
        .position(&s1, &myrmeon_core::ids::InstrumentId::new(INSTRUMENT).unwrap())
        .unwrap()
        .is_flat());
    let book = fixture.core.ledger().strategy(&s1).unwrap();
    // 10000 - 0.1 - 0.09 + 10 realized = 10009.81.
    assert_eq!(book.assets.balance(&usdt).free, cash("10009.81"));
    assert_eq!(book.assets.balance(&usdt).reserved, Cash::ZERO);
    let mut expected = std::collections::BTreeMap::new();
    expected.insert(usdt, cash("10009.81"));
    expected.insert(asset("BTC"), cash("2"));
    fixture.core.check_integrity(&expected).unwrap();
}

#[test]
fn perp_snapshot_restore_and_event_replay_reproduce_live_state() {
    let mut fixture = funded_perp();
    let s1 = strategy("s1");
    // Snapshot point: management allocations done, no economic events yet.
    let opening = fixture.core.to_state_json();
    let restored_opening = myrmeon_core::core::EconomicCore::from_state_json(&opening).unwrap();
    assert_eq!(
        restored_opening.semantic_digest(),
        fixture.core.semantic_digest()
    );
    assert_eq!(restored_opening.perp_params(), fixture.core.perp_params());

    // Open long 2 @ 100 and close it at 120 with close-only.
    let open = make_proposal(&fixture, &s1, 0, Side::Buy, "100", "2", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit(&open, &fixture.logical.clone(), &fixture.mono.clone(), None)
        .unwrap();
    let open_ref = receipt.order_refs[0].clone();
    run_report(
        &mut fixture,
        &open_ref,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.2",
        "t1",
        INSTRUMENT,
        "gw-perp",
        1,
    );
    let close = make_proposal(&fixture, &s1, 1, Side::Sell, "120", "2", Product::Perpetual, INSTRUMENT);
    let receipt = fixture
        .core
        .admit_perp(
            &close,
            &fixture.logical.clone(),
            &fixture.mono.clone(),
            None,
            &[PerpOrderOptions::close_only()],
        )
        .unwrap();
    let close_ref = receipt.order_refs[0].clone();
    run_report(
        &mut fixture,
        &close_ref,
        VenueReportKind::Filled,
        "2",
        "120",
        "0.24",
        "t2",
        INSTRUMENT,
        "gw-perp",
        2,
    );
    let events = fixture.core.drain_events();
    assert!(events.len() >= 10);
    let live_digest = fixture.core.semantic_digest();
    let live_state = fixture.core.to_state_json();

    let mut replayed = myrmeon_core::core::EconomicCore::from_state_json(&opening).unwrap();
    let summary = replayed.replay_events(&events).unwrap();
    assert_eq!(summary.applied, events.len() as u64);
    assert_eq!(summary.duplicates, 0);
    assert_eq!(replayed.semantic_digest(), live_digest);
    assert_eq!(
        replayed.to_state_json().canonical_string(),
        live_state.canonical_string()
    );
    let live_position = fixture.core.perp().open_positions().count();
    assert_eq!(replayed.perp().open_positions().count(), live_position);
    assert_eq!(replayed.seq(), fixture.core.seq());
    assert_eq!(replayed.financial_revision(), fixture.core.financial_revision());

    // Idempotent same-content redelivery of the last event.
    let last = events.last().unwrap().clone();
    let outcome = replayed.replay_event(&last).unwrap();
    assert_eq!(outcome.disposition, ReplayDisposition::Duplicate);
    assert_eq!(replayed.semantic_digest(), live_digest);
}

#[test]
fn perp_restore_reconciles_direction_and_sub_atom_cost_after_a_reduction() {
    let mut f = funded_perp();
    let owner = strategy("s1");
    let axis = &["perp", "strategies", "0", "positions", "0"];
    let buy = make_proposal(&f, &owner, 0, Side::Buy, "100.00000003", "1.25", Product::Perpetual, INSTRUMENT);
    let open = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap().order_refs.remove(0);
    run_report(&mut f, &open, VenueReportKind::Filled, "1.25", "100.00000003", "0.125",
               "open", INSTRUMENT, "gw-perp", 1);
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();

    // Both changes leave a structurally valid position with the original absolute basis.
    assert_snapshot_field_rejected(&f.core, axis, "qty", Some(Json::str("-1.25")));
    assert_snapshot_field_rejected(&f.core, axis, "margin", Some(Json::str("13")));

    let sell = make_proposal(&f, &owner, 1, Side::Sell, "101.00000001", "0.25", Product::Perpetual, INSTRUMENT);
    let reduce = f.core.admit_perp(&sell, &f.logical, &f.mono, None, &[PerpOrderOptions::reduce_only()])
        .unwrap().order_refs.remove(0);
    run_report(&mut f, &reduce, VenueReportKind::Filled, "0.25", "101.00000001", "0.025",
               "trim", INSTRUMENT, "gw-perp", 2);
    let snapshot = f.core.to_state_json();
    f.core = EconomicCore::from_state_json(&snapshot).unwrap();
    let position = f.core.perp().position(&owner, &f.core.config().descriptor.instrument).unwrap();
    assert_eq!(position.qty, cash("1"));
    assert_eq!(position.realized_pnl, cash("0.24999999"));
    assert_eq!(position.realized_remainder_raw, 50_000_000);
    assert_snapshot_field_rejected(&f.core, axis, "realized_remainder_raw", Some(Json::str("0")));
    assert_snapshot_field_rejected(&f.core, axis, "fees_paid", Some(Json::str("0.16")));

    let duplicate = fill_report(&f, &reduce, VenueReportKind::Filled, "0.25", "101.00000001",
                                "0.025", "trim", INSTRUMENT);
    f.core.apply_report(&duplicate, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.to_state_json(), snapshot);
}

#[test]
fn f05_pending_increases_and_reductions_survive_restore() {
    use myrmeon_core::core::EconomicCore;
    use myrmeon_core::time::TimelineId;
    let mut f = funded_perp();
    let mut cfg = config(Product::Perpetual, INSTRUMENT);
    cfg.limits.max_position_notional = cash("150");
    f.core = EconomicCore::new(cfg, TimelineId::new("tl-integration").unwrap()).unwrap();
    f.core
        .install_balance(&asset("USDT"), cash("10000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("10000"))
        .unwrap();
    let make = |f: &Fixture, slot, side, qty| {
        make_proposal(
            f,
            &f.strategy,
            slot,
            side,
            "100",
            qty,
            Product::Perpetual,
            INSTRUMENT,
        )
    };
    let a = make(&f, 0, Side::Buy, "1");
    let a = f
        .core
        .admit(&a, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let b = make(&f, 1, Side::Buy, "1");
    assert!(matches!(
        f.core
            .admit(&b, &f.logical, &f.mono, None)
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    run_report(
        &mut f,
        &a,
        VenueReportKind::Filled,
        "1",
        "100",
        "0",
        "long",
        INSTRUMENT,
        "w-f05",
        1,
    );
    let r = make(&f, 2, Side::Sell, "0.6");
    let r = f
        .core
        .admit(&r, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    assert!(r.perp_options.reduce_only);
    assert_eq!(
        r,
        myrmeon_core::event::ApprovedOrderRef::from_json(&r.to_json()).unwrap()
    );
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let too_large = make(&f, 3, Side::Sell, "0.6");
    assert!(matches!(
        f.core
            .admit_perp(
                &too_large,
                &f.logical,
                &f.mono,
                None,
                &[PerpOrderOptions::reduce_only()]
            )
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    let tail = make(&f, 4, Side::Sell, "0.4");
    let tail = f
        .core
        .admit(&tail, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    run_report(
        &mut f,
        &tail,
        VenueReportKind::Filled,
        "0.4",
        "100",
        "0",
        "red-2",
        INSTRUMENT,
        "w-f05",
        2,
    );
    run_report(
        &mut f,
        &r,
        VenueReportKind::Filled,
        "0.6",
        "100",
        "0",
        "red-1",
        INSTRUMENT,
        "w-f05",
        3,
    );
    assert_eq!(
        f.core.perp().signed_qty(
            &f.strategy,
            &myrmeon_core::ids::InstrumentId::new(INSTRUMENT).unwrap()
        ),
        Cash::ZERO
    );
}
