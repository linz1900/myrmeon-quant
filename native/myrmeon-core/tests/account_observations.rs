mod common;
#[path = "account_observations/perp_lifecycle.rs"]
mod perp_lifecycle;
use myrmeon_core::core::{EconomicCore, ObservedVenueState};
use myrmeon_core::event::{DomainEvent, DomainEventType, VenueReportKind};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Digest, Product, Side};
use myrmeon_core::json::Json;
use myrmeon_core::simulation::VenueTrade;
use myrmeon_core::time::{LogicalTime, MonoTime};
use common::*;
fn c(v: &str) -> Cash {
    Cash::parse(v).unwrap()
}
fn row(asset: &str, free: &str, locked: &str) -> Json {
    Json::object()
        .set("asset", Json::str(asset))
        .set("free", Json::str(free))
        .set("locked", Json::str(locked))
}
fn witness(f: &Fixture, balances: Vec<Json>, set: Vec<Json>, pos: Vec<Json>) -> Json {
    let d = &f.core.config().descriptor;
    Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(d.risk_domain.as_str()))
        .set("venue", Json::str(d.venue.as_str()))
        .set("account", Json::str(d.account.as_str()))
        .set("product", Json::str(d.product.as_str()))
        .set("cutoff_ns", Json::int(1000))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(1000))
                .set("complete", Json::Bool(true)),
        )
        .set("balances", Json::array(balances))
        .set("settlements", Json::array(set))
        .set("positions", Json::array(pos))
}
fn settlement(id: &str, kind: &str, amount: &str) -> Json {
    Json::object()
        .set("id", Json::str(id))
        .set("kind", Json::str(kind))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str(amount))
        .set("at_ns", Json::int(999))
}
#[test]
fn external_spot_fill_moves_through_suspense_once_even_after_restart() {
    let mut f = spot_core();
    let owner = strategy("s1");
    let usdt = asset("USDT");
    let btc = asset("BTC");
    f.core.allocate(&owner, &usdt, c("500")).unwrap();
    let opening = f.core.to_state_json();
    let p = make_proposal(
        &f,
        &owner,
        1,
        Side::Buy,
        "100",
        "1",
        Product::Spot,
        "BTCUSDT",
    );
    let mut mapping = EconomicCore::from_state_json(&opening).unwrap();
    let order = mapping
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let original = VenueTrade {
        claim_position: None,
        gross_quote: None,
        instrument: Some(order.instrument.clone()),
        fee_asset: Some(usdt.clone()),
        client_order_id: order.client_order_id.as_str().into(),
        venue_order_id: "native-order".into(),
        native_trade_id: "7".into(),
        side: Side::Buy,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse("1").unwrap(),
        fee: c("0.1"),
        at_ns: 820,
    };
    let tape = ObservedVenueState {
        trades: vec![original.clone()],
        open_client_order_ids: vec![],
    };
    let unknown = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert_eq!(unknown.unattributable_trades, ["7"]);
    assert!(!unknown.can_send);
    assert_eq!(f.core.ledger().suspense(&btc), c("1"));
    assert_eq!(f.core.ledger().suspense(&usdt), c("-100.1"));
    assert_eq!(f.core.ledger().total(&btc).unwrap(), c("3"));
    assert_eq!(f.core.ledger().total(&usdt).unwrap(), c("9899.9"));
    assert_eq!(
        f.core
            .ledger()
            .strategy(&owner)
            .unwrap()
            .assets
            .balance(&usdt)
            .free,
        c("500")
    );
    let seq = f.core.seq();
    f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.seq(), seq);
    let before_claim = f.core.drain_events();
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&before_claim).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    restored = EconomicCore::from_state_json(&restored.to_state_json()).unwrap();
    assert_eq!(
        restored
            .reconcile(&ObservedVenueState::default(), &f.logical, &f.mono)
            .unwrap()
            .unattributable_trades,
        ["7"]
    );
    let mapped = restored
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    assert_eq!(mapped.logical_order_id, order.logical_order_id);
    assert_eq!(mapped.client_order_id, order.client_order_id);
    assert!(
        !restored
            .reconcile(&tape, &f.logical, &f.mono)
            .unwrap()
            .can_send
    );
    let mut ack = fill_report(
        &f,
        &mapped,
        VenueReportKind::Accepted,
        "0",
        "0",
        "0",
        "unused",
        "BTCUSDT",
    );
    ack.venue_order_id = original.venue_order_id.clone();
    ack.native_trade_id = None;
    restored.apply_report(&ack, &f.logical, &f.mono).unwrap();
    let claimed = restored
        .reconcile(&ObservedVenueState::default(), &f.logical, &f.mono)
        .unwrap();
    assert!(claimed.can_send);
    assert_eq!(claimed.installed_fills, ["7"]);
    assert_eq!(restored.metrics().fills, 1);
    assert_eq!(restored.ledger().suspense(&btc), Cash::ZERO);
    assert_eq!(restored.ledger().suspense(&usdt), Cash::ZERO);
    assert_eq!(restored.ledger().total(&btc).unwrap(), c("3"));
    assert_eq!(restored.ledger().total(&usdt).unwrap(), c("9899.9"));
    let events = restored.drain_events();
    assert!(events
        .iter()
        .any(|e| e.payload.get("suspense_claim").is_some()));
    f.core.replay_events(&events).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    let seq = restored.seq();
    restored.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert_eq!(restored.seq(), seq);
    println!("suspense +1 BTC, -100.1 USDT; attributed trades=1; total=3 BTC / 9899.9 USDT across two restarts");
}
#[test]
fn verified_wallet_funding_fee_and_transfer_preserve_ledger_on_duplicate_replay() {
    let mut f = perp_core();
    let id = strategy("s1");
    let quote = asset("USDT");
    f.core.allocate(&id, &quote, c("1000")).unwrap();
    let opening = f.core.to_state_json();
    let p = make_proposal(
        &f,
        &id,
        1,
        Side::Buy,
        "100",
        "3",
        Product::Perpetual,
        "BTCUSDT-PERP",
    );
    let order = f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let fill = fill_report(
        &f,
        &order,
        VenueReportKind::Filled,
        "3",
        "100",
        "0.1",
        "7",
        "BTCUSDT-PERP",
    );
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let funding =
        settlement("funding-1", "FUNDING", "-0.300").set("instrument", Json::str("BTCUSDT-PERP"));
    let fee = settlement("fill-fee", "TRADE_FEE", "-0.1")
        .set("instrument", Json::str("BTCUSDT-PERP"))
        .set("native_trade_id", Json::str("7"));
    let post = settlement("deposit", "TRANSFER", "24");
    let standalone = settlement("statement-fee", "ACCOUNT_FEE", "-1.6");
    let pos = Json::object()
        .set("instrument", Json::str("BTCUSDT-PERP"))
        .set("qty", Json::str("3"))
        .set("margin", Json::str("30"));
    let full = witness(
        &f,
        vec![row("BTC", "2", "0"), row("USDT", "9992", "30")],
        vec![funding, fee, post, standalone],
        vec![pos],
    );
    assert!(f
        .core
        .reconcile_account_witness(&full, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert_eq!(
        f.core
            .ledger()
            .strategy(&id)
            .unwrap()
            .assets
            .balance(&quote)
            .free,
        c("969.6")
    );
    assert_eq!(f.core.ledger().total(&quote).unwrap(), c("9992"));
    assert_eq!(f.core.perp().total_margin().unwrap(), c("30"));
    let seq = f.core.seq();
    f.core
        .reconcile_account_witness(&full, &f.logical, &f.mono)
        .unwrap();
    assert_eq!(f.core.seq(), seq);
    let partial = full.clone().set(
        "coverage",
        Json::object()
            .set("from_ns", Json::int(0))
            .set("through_ns", Json::int(999))
            .set("complete", Json::Bool(false)),
    );
    assert!(!f
        .core
        .reconcile_account_witness(&partial, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert!(f.core.has_unresolved_settlement());
    assert!(f
        .core
        .reconcile_account_witness(&full, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    let invalid = full.clone().set("account", Json::str("other-account"));
    let digest = f.core.semantic_digest();
    assert!(f
        .core
        .reconcile_account_witness(&invalid, &f.logical, &f.mono)
        .is_err());
    assert_eq!(digest, f.core.semantic_digest());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    assert!(!replay.has_unresolved_settlement());
    // The opening fill fee is deferred. Only the posted funding belongs to net
    // realized P&L. The confirming trade-fee row, deposit and account fee add zero.
    let performance = f.core.realized_performance(&id).unwrap();
    assert_eq!(performance.str_field("funding_cashflow").unwrap(), "-0.3");
    for core in [&f.core, &replay] {
        use myrmeon_core::strategy::{EconomicField, EconomicInputs};
        let symbol = &core.config().descriptor.instrument;
        let qty = core.perp().signed_qty(&id, symbol);
        let inputs = EconomicInputs::capture(core, &id, symbol, &quote, (qty, Some(qty))).unwrap();
        assert_eq!(inputs.read(EconomicField::Realized), Some(0));
        assert_eq!(inputs.read(EconomicField::SettledFunding), Some(c("-0.3").raw()));
        assert_eq!(inputs.read(EconomicField::QuoteFeesPaid), Some(c("0.1").raw()));
    }
    assert_eq!(performance.str_field("realized_fees").unwrap(), "0");
    assert_eq!(performance.str_field("fees_paid").unwrap(), "0.1");
    assert_eq!(performance.str_field("net_realized_pnl").unwrap(), "-0.3");
    let mut snapshot = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    snapshot.allocate(&strategy("later"), &quote, c("1")).unwrap();
    assert_eq!(snapshot.realized_performance(&id).unwrap(), performance);
    assert_eq!(snapshot.realized_performance(&strategy("later")).unwrap().str_field("funding_cashflow").unwrap(), "0");
    println!("settled funding=-0.300; trade fee=-0.1 once; wallet free+locked=10022 USDT; margin=30 USDT; replicated state matches");
}
#[test]
fn old_wallet_journals_require_reinitialization_before_replay() {
    for text in [
        include_str!("fixtures/v1-perp-cost-journal.json"),
        include_str!("fixtures/v1-terminal-regression.json"),
    ] {
        let archive = Json::parse(text).unwrap();
        let err = EconomicCore::from_state_json(archive.get("opening").unwrap()).err().unwrap();
        assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{err}");
        let rows = archive.get("events").unwrap().as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            let err = DomainEvent::from_json(row).unwrap_err();
            assert!(err.to_string().contains("REINITIALIZE_REQUIRED"), "{err}");
        }
    }
}

#[test]
fn perp_weighted_cost_survives_restart_without_cash_rounding_corrections() {
    let mut f = perp_core();
    let quote = asset("USDT");
    let id = strategy("s1");
    f.core.allocate(&id, &quote, c("1000")).unwrap();
    let opening = f.core.to_state_json();
    let instrument = f.core.config().descriptor.instrument.clone();
    let realized = |core: &EconomicCore| {
        use myrmeon_core::strategy::{EconomicField, EconomicInputs};
        let qty = core.perp().signed_qty(&id, &instrument);
        let view = EconomicInputs::capture(core, &id, &instrument, &quote, (qty, Some(qty))).unwrap();
        let value = view.read(EconomicField::Realized).unwrap();
        let decoded = EconomicInputs::decode(&view.json()).unwrap();
        assert_eq!(decoded.read(EconomicField::Realized), Some(value));
        Cash::from_raw(value)
    };
    let mut history = Vec::new();
    for (slot, side, qty, price) in [
        (1, Side::Buy, "1", "100"),
        (2, Side::Buy, "2", "101"),
        (3, Side::Sell, "3", "100"),
    ] {
        let proposal = make_proposal(&f, &id, slot, side, price, qty, Product::Perpetual, instrument.as_str());
        let reference = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap().order_refs.remove(0);
        let fill = fill_report(&f, &reference, VenueReportKind::Filled, qty, price, "0",
            &format!("perp-{slot}"), instrument.as_str());
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        history.extend(f.core.drain_events());
        let expected = if slot == 3 { c("-2") } else { Cash::ZERO };
        assert_eq!(realized(&f.core), expected);
        assert_eq!(
            myrmeon_core::strategy::CmpOp::Le.eval(realized(&f.core).raw(), c("-1").raw()),
            slot == 3
        );
        let mut at_cut = EconomicCore::from_state_json(&opening).unwrap();
        at_cut.replay_events(&history).unwrap();
        assert_eq!(realized(&at_cut), expected);
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(realized(&f.core), expected);
        if slot == 2 {
            assert_eq!(f.core.perp().position(&id, &instrument).unwrap().entry_notional_raw,
                Some(302 * 100_000_000i128 * 100_000_000));
            let position = ["perp", "strategies", "0", "positions", "0"];
            for (key, value) in [
                ("entry_notional_raw", None),
                ("realized_remainder_raw", None),
                ("entry_notional_raw", Some(Json::str("3000000000000000000"))),
                ("legacy_cash_adjustment", Some(Json::str("1"))),
                ("legacy_display", Some(Json::str("100"))),
            ] {
                assert_snapshot_field_rejected(&f.core, &position, key, value);
            }
        }
    }
    assert_eq!(f.core.ledger().total(&quote).unwrap(), c("9998"));
    assert_eq!(f.core.perp().position(&id, &instrument).unwrap().realized_pnl, c("-2"));
    assert!(!f.core.has_unresolved_settlement());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}
#[test]
fn decision_conflict_latches_only_its_authenticated_owner_and_replays_originals() {
    let mut f = spot_core();
    let a = strategy("a");
    let b = strategy("b");
    for id in [&a, &b] {
        f.core.allocate(id, &asset("USDT"), c("500")).unwrap();
    }
    let opening = f.core.to_state_json();
    let p = make_proposal(&f, &a, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    let orig = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    let dup = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(orig.order_refs, dup.order_refs);
    let mut changed = p.clone();
    changed.proposed_state_after_ref = Digest::of(b"different");
    f.core.admit(&changed, &f.logical, &f.mono, None).unwrap();
    assert!(f.core.strategy_identity_conflicted(&a));
    assert!(!f.core.strategy_identity_conflicted(&b));
    let a2 = make_proposal(&f, &a, 2, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    assert!(f
        .core
        .admit(&a2, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .is_empty());
    let b1 = make_proposal(&f, &b, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    assert_eq!(
        f.core
            .admit(&b1, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs
            .len(),
        1
    );
    let rows = f.core.drain_events();
    let conflict = rows
        .iter()
        .find(|e| e.event_type == DomainEventType::ConflictObserved)
        .unwrap();
    assert_eq!(
        conflict
            .payload
            .get("detail")
            .unwrap()
            .get("first_proposal"),
        Some(&p.to_json())
    );
    assert_eq!(
        conflict
            .payload
            .get("detail")
            .unwrap()
            .get("observed_proposal"),
        Some(&changed.to_json())
    );
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&rows).unwrap();
    assert!(replay.strategy_identity_conflicted(&a));
    assert!(!replay.strategy_identity_conflicted(&b));
    let key = Digest::of_json(&conflict.payload);
    assert!(replay
        .resolve_decision_conflict(
            key,
            Digest::of(b"not the original"),
            Digest::of(b"review"),
            &f.logical,
            &f.mono
        )
        .is_err());
    replay
        .resolve_decision_conflict(
            key,
            p.payload_digest(),
            Digest::of(b"verified-original"),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    f.core.replay_events(&replay.drain_events()).unwrap();
    assert!(!f.core.strategy_identity_conflicted(&a));
}
#[test]
fn native_order_transaction_and_verified_trade_time_survive_replay_without_rebooking_fee() {
    let mut f = spot_core();
    let a = strategy("s1");
    f.core.allocate(&a, &asset("USDT"), c("200")).unwrap();
    let opening = f.core.to_state_json();
    let p = make_proposal(&f, &a, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    let order = f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let mut full = fill_report(
        &f,
        &order,
        VenueReportKind::Filled,
        "1",
        "100",
        "0.1",
        "time-7",
        "BTCUSDT",
    );
    full.provenance = "binance:spot-full:order-transact-time".into();
    full.time.ticks_ns = 950;
    f.core.apply_report(&full, &f.logical, &f.mono).unwrap();
    let get = |core: &EconomicCore| core.order(&order.logical_order_id).unwrap().fills[0].clone();
    assert_eq!(get(&f.core).order_transaction_ns, Some(950));
    assert_eq!(get(&f.core).trade_occurrence_ns, None);
    let mut precise = full.clone();
    precise.time.ticks_ns = 946;
    precise.provenance = "binance:myTrades:trade-time".into();
    f.core.apply_report(&precise, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&precise, &f.logical, &f.mono).unwrap();
    let fill = get(&f.core);
    assert_eq!(fill.at_ns, 946);
    assert_eq!(fill.trade_occurrence_ns, Some(946));
    assert_eq!(fill.order_transaction_ns, Some(950));
    assert_eq!(f.core.metrics().fills, 1);
    assert_eq!(f.core.ledger().strategy(&a).unwrap().fees_paid, c("0.1"));
    let events = f.core.drain_events();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.payload.get("disposition").and_then(Json::as_str)
                == Some("FILL_TIME_EVIDENCE"))
            .count(),
        1
    );
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
}

#[test]
fn verified_timestamp_is_durable_without_advancing_the_loss_cut() {
    let mut f = spot_core();
    let a = strategy("s1");
    f.core.allocate(&a, &asset("USDT"), c("200")).unwrap();
    let opening = f.core.to_state_json();
    f.core.change_risk("loss/account", 0, "operator", "test", None, Json::object(),
        &f.logical, &f.mono).unwrap();
    let p = make_proposal(&f, &a, 1, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    let order = f.core.admit(&p, &f.logical, &f.mono, None).unwrap().order_refs[0].clone();
    let mut fill = fill_report(&f, &order, VenueReportKind::Filled, "1", "100", "0.1", "time-8", "BTCUSDT");
    fill.provenance = "binance:spot-full:order-transact-time".into();
    fill.time.ticks_ns = 950;
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let cut = f.core.pnl_cut();
    let evidence = f.core.evidence_sequence();
    assert!(cut > 0);
    fill.provenance = "binance:myTrades:trade-time".into();
    fill.time.ticks_ns = 946;
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.pnl_cut(), cut);
    assert!(f.core.evidence_sequence() > evidence);
    let rows = f.core.drain_events();
    assert_eq!(rows.iter().filter(|e| e.changes_valuation()).count(), 1);
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&rows).unwrap();
    assert_eq!(replay.pnl_cut(), cut);
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    assert_eq!(replay.order(&order.logical_order_id).unwrap().fills[0].trade_occurrence_ns, Some(946));
    assert_eq!(replay.ledger().strategy(&a).unwrap().fees_paid, c("0.1"));
}

#[test]
fn exact_cost_survives_partial_reductions_both_directions_reordering_and_arithmetic_failure() {
    use myrmeon_core::ids::InstrumentId;
    use myrmeon_core::perp::{PerpLedger, PerpMarginParams};
    let id = strategy("s1");
    let market = InstrumentId::new("BTCUSDT-PERP").unwrap();
    for opening_side in [Side::Buy, Side::Sell] {
        for order in [[("1", "100"), ("2", "101")], [("2", "101"), ("1", "100")]] {
            let mut ledger = PerpLedger::new();
            let params = PerpMarginParams::default();
            for (q, p) in order {
                ledger
                    .settle_fill(
                        &id,
                        &market,
                        params,
                        opening_side,
                        c(q),
                        Price::parse(p).unwrap(),
                        Cash::ZERO,
                        1,
                    )
                    .unwrap();
            }
            let close = if opening_side == Side::Buy {
                Side::Sell
            } else {
                Side::Buy
            };
            let first = ledger
                .settle_fill(
                    &id,
                    &market,
                    params,
                    close,
                    c("1"),
                    Price::parse("100").unwrap(),
                    Cash::ZERO,
                    2,
                )
                .unwrap();
            let saved = ledger.to_state_json();
            let mut resumed = PerpLedger::from_state_json(&saved).unwrap();
            assert!(resumed
                .settle_fill(
                    &id,
                    &market,
                    params,
                    close,
                    Cash::from_raw(i128::MAX),
                    Price::parse("100").unwrap(),
                    Cash::ZERO,
                    3
                )
                .is_err());
            assert_eq!(resumed.to_state_json(), saved);
            let second = resumed
                .settle_fill(
                    &id,
                    &market,
                    params,
                    close,
                    c("2"),
                    Price::parse("100").unwrap(),
                    Cash::ZERO,
                    4,
                )
                .unwrap();
            assert_eq!(
                first.realized_pnl.checked_add(second.realized_pnl).unwrap(),
                if opening_side == Side::Buy {
                    c("-2")
                } else {
                    c("2")
                }
            );
            assert_eq!(
                resumed.position(&id, &market).unwrap().entry_notional_raw,
                Some(0)
            );
        }
    }
}

#[test]
fn compound_orphan_trade_numbers_are_independent_across_accounts_and_symbols() {
    use myrmeon_core::ids::{AccountId, InstrumentId};
    let mut first = spot_core();
    let other_symbol = InstrumentId::new("ETHUSDT").unwrap();
    first
        .core
        .install_spot_instrument(other_symbol.clone(), asset("ETH"))
        .unwrap();
    let mut config = first.core.config().clone();
    config.descriptor.account = AccountId::new("other").unwrap();
    let mut second = EconomicCore::new(config, first.timeline.clone()).unwrap();
    second.install_balance(&asset("USDT"), c("300")).unwrap();
    let trade = VenueTrade {
        claim_position: None,
        gross_quote: None,
        instrument: Some(first.core.config().descriptor.instrument.clone()),
        fee_asset: Some(asset("USDT")),
        client_order_id: "foreign-c".into(),
        venue_order_id: "foreign-o".into(),
        native_trade_id: "27".into(),
        side: Side::Buy,
        qty: Qty::parse("1").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        at_ns: 800,
    };
    let mut other_trade = trade.clone();
    other_trade.instrument = Some(other_symbol.clone());
    other_trade.price = Price::parse("50").unwrap();
    let tape = ObservedVenueState {
        trades: vec![trade.clone(), other_trade],
        open_client_order_ids: vec![],
    };
    first
        .core
        .reconcile(&tape, &first.logical, &first.mono)
        .unwrap();
    assert_eq!(first.core.ledger().suspense(&asset("ETH")), c("1"));
    assert_eq!(first.core.ledger().suspense(&asset("BTC")), c("1"));
    assert_eq!(first.core.ledger().suspense(&asset("USDT")), c("-150"));
    let first_rows = first.core.drain_events();
    second
        .reconcile(
            &ObservedVenueState {
                trades: vec![trade],
                open_client_order_ids: vec![],
            },
            &first.logical,
            &first.mono,
        )
        .unwrap();
    assert_eq!(second.ledger().suspense(&asset("USDT")), c("-100"));
    let second_rows = second.drain_events();
    assert_ne!(first_rows[0].fill_ref, second_rows[0].fill_ref);
    assert_ne!(first_rows[0].fill_ref, first_rows[1].fill_ref);
}

#[test]
fn terminal_reserve_survives_restart_until_actual_fill_settles_once() {
    let mut f = spot_core();
    let owner = strategy("s1");
    let quote = asset("USDT");
    f.core.allocate(&owner, &quote, c("1000")).unwrap();
    let opening = f.core.to_state_json();
    let request = make_proposal(&f, &owner, 1, Side::Buy, "100", "2", Product::Spot, "BTCUSDT");
    let accepted = f.core.admit(&request, &f.logical, &f.mono, None).unwrap().order_refs.remove(0);
    let client = accepted.client_order_id.as_str();
    let mut terminal = fill_report(&f, &accepted, VenueReportKind::Expired, "1", "100",
        "0", "unused", "BTCUSDT");
    terminal.native_trade_id = None;
    f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
    let events = f.core.drain_events();
    let mut core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    let logical = LogicalTime::new(core.timeline().clone(), 2000);
    let mono = MonoTime::new("new-boot", 7);
    core.set_stream_epoch(2);
    let unresolved = core.reconcile(&ObservedVenueState::default(), &logical, &mono).unwrap();
    assert!(!unresolved.can_send);
    let order = core.order_by_client_id(client).unwrap();
    assert_eq!(order.reserved_cash, c("200.2"));
    let tape = ObservedVenueState {
        trades: vec![VenueTrade {
            claim_position: None,
            gross_quote: None,
            instrument: Some(order.instrument.clone()),
            fee_asset: Some(quote.clone()),
            venue_order_id: order.venue_order_id.clone().unwrap(),
            client_order_id: client.into(),
            native_trade_id: "late-detail".into(),
            side: Side::Buy,
            qty: Qty::parse("1").unwrap(),
            price: Price::parse("100").unwrap(),
            fee: c("0.1"),
            at_ns: 1100,
        }],
        open_client_order_ids: vec![],
    };
    let installed = core.reconcile(&tape, &logical, &mono).unwrap();
    assert!(installed.can_send);
    assert_eq!(installed.installed_fills, ["late-detail"]);
    let tail = core.drain_events();
    assert!(tail.iter().all(|event| event.payload.str_field("disposition") != Ok("TERMINAL_RESERVE_CORRECTION")));
    let mut second = EconomicCore::from_state_json(&opening).unwrap();
    second.replay_events(&events).unwrap();
    second.replay_events(&tail).unwrap();
    assert_eq!(second.semantic_digest(), core.semantic_digest());
    assert_eq!(
        second.order_by_client_id(client).unwrap().reserved_cash,
        Cash::ZERO
    );
    assert!(second.reconcile(&tape, &logical, &mono).unwrap().can_send);
    assert!(second.drain_events().is_empty());
    assert_eq!(second.ledger().total(&quote).unwrap(), c("9899.9"));
    assert_eq!(second.metrics().fills, 1);
}

#[path = "account_observations/late_spot_fee.rs"]
mod late_spot_fee;
