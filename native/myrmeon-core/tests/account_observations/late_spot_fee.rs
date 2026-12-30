use super::*;
use myrmeon_core::event::SpotFeePolicy;

// Acknowledged two-BTC buy with one BTC executed. The tape identifies the
// fee amount but cannot establish which asset the venue actually charged.
fn pending_trade() -> (Fixture, Json, ObservedVenueState, Json) {
    let mut f = spot_core();
    let mut cfg = f.core.config().clone();
    cfg.descriptor.spot_fees = SpotFeePolicy::Base;
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.core.install_balance(&asset("USDT"), c("500")).unwrap();
    f.core
        .allocate(&f.strategy, &asset("USDT"), c("500"))
        .unwrap();
    let opening = f.core.to_state_json();
    let request = make_proposal(
        &f,
        &f.strategy,
        1,
        Side::Buy,
        "100",
        "2",
        Product::Spot,
        "BTCUSDT",
    );
    let order = f
        .core
        .admit(&request, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .remove(0);
    let mut ack = fill_report(
        &f,
        &order,
        VenueReportKind::Accepted,
        "0",
        "0",
        "0",
        "unused",
        "BTCUSDT",
    );
    ack.native_trade_id = None;
    f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
    let fee = settlement("fee-7", "TRADE_FEE", "-0.001")
        .set("asset", Json::str("BTC"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("native_trade_id", Json::str("7"))
        .set("strategy", Json::str(f.strategy.as_str()))
        .set("client_order_id", Json::str(&ack.client_order_id))
        .set("venue_order_id", Json::str(&ack.venue_order_id));
    let tape = ObservedVenueState {
        trades: vec![VenueTrade {
            claim_position: None,
            gross_quote: Some(c("100")),
            instrument: Some(order.instrument),
            fee_asset: None,
            client_order_id: ack.client_order_id,
            venue_order_id: ack.venue_order_id,
            native_trade_id: "7".into(),
            side: Side::Buy,
            price: Price::parse("100").unwrap(),
            qty: Qty::parse("1").unwrap(),
            fee: c("0.001"),
            at_ns: 820,
        }],
        open_client_order_ids: vec![],
    };
    let pending = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert!(!pending.can_send);
    assert_eq!(pending.unresolved_fills, ["7"]);
    assert!(pending.installed_fills.is_empty());
    assert!(f.core.has_unresolved_settlement());
    assert_eq!(f.core.metrics().fills, 0);
    assert_eq!(f.core.ledger().suspense(&asset("BTC")), c("1"));
    assert_eq!(f.core.ledger().suspense(&asset("USDT")), c("-100"));
    (f, opening, tape, fee)
}

fn first_statement(f: &Fixture, fee: Json) -> Json {
    witness(
        f,
        vec![row("BTC", "0.999", "0"), row("USDT", "300", "100")],
        vec![fee],
        vec![],
    )
}

#[test]
fn malformed_owner_rejects_the_key_in_both_page_orders() {
    for name in ["strategy", "client_order_id", "venue_order_id"] {
        let (mut f, _, _, fee) = pending_trade();
        let before = f.core.ledger().clone();
        let mut fields = fee.as_object().unwrap().clone();
        fields.remove(name);
        let omitted = Json::Object(fields);
        let invalid = omitted.clone().set(name, Json::int(42));
        for rows in [
            vec![omitted.clone(), invalid.clone()],
            vec![invalid, omitted.clone()],
        ] {
            let bad = first_statement(&f, fee.clone()).set("settlements", Json::array(rows));
            let problems = f
                .core
                .reconcile_account_witness(&bad, &f.logical, &f.mono)
                .unwrap();
            assert!(problems.iter().any(|s| s.contains("invalid fee owner")));
            assert_eq!(f.core.metrics().fills, 0);
            assert_eq!(f.core.ledger(), &before);
        }
        assert!(f
            .core
            .reconcile_account_witness(&first_statement(&f, omitted), &f.logical, &f.mono)
            .unwrap()
            .is_empty());
        assert_eq!(f.core.metrics().fills, 1);
    }
}

#[test]
fn witness_cannot_confirm_a_trade_beyond_its_cutoff() {
    let (mut f, _, _, fee) = pending_trade();
    let before = f.core.ledger().clone();
    let bad = first_statement(&f, fee.clone().set("at_ns", Json::int(819)))
        .set("cutoff_ns", Json::int(819))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(819))
                .set("complete", Json::Bool(true)),
        );
    let problems = f
        .core
        .reconcile_account_witness(&bad, &f.logical, &f.mono)
        .unwrap();
    assert!(problems
        .iter()
        .any(|s| s.contains("trade outside covered cutoff")));
    assert_eq!(f.core.ledger(), &before);
    assert_eq!(f.core.metrics().fills, 0);
    let proof = first_statement(&f, fee);
    assert!(f
        .core
        .reconcile_account_witness(&proof, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert_eq!(f.core.metrics().fills, 1);
}

#[test]
fn mismatched_evidence_leaves_the_fill_recoverable() {
    let (mut f, _, _, fee) = pending_trade();
    let before = f.core.ledger().clone();
    for (field, wrong) in [
        ("strategy", "s2"),
        ("client_order_id", "different-client"),
        ("venue_order_id", "different-order"),
        ("native_trade_id", "8"),
        ("instrument", "ETHUSDT"),
        ("amount", "-0.002"),
        ("asset", "USDT"),
    ] {
        let bad = first_statement(&f, fee.clone().set(field, Json::str(wrong)));
        let differences = f
            .core
            .reconcile_account_witness(&bad, &f.logical, &f.mono)
            .unwrap();
        assert!(
            differences.iter().any(|s| s.contains("fee-7")),
            "{field}: {differences:?}"
        );
        assert_eq!(f.core.metrics().fills, 0, "{field}");
        assert_eq!(f.core.ledger(), &before, "{field}");
        assert!(f.core.has_unresolved_settlement());
    }
    let proof = first_statement(&f, fee);
    let differences = f
        .core
        .reconcile_account_witness(&proof, &f.logical, &f.mono)
        .unwrap();
    assert!(differences.is_empty(), "{differences:?}");
    assert_eq!(f.core.metrics().fills, 1);
    assert!(!f.core.has_unresolved_settlement());
}

#[test]
fn reused_settlement_id_cannot_pay_for_another_trade() {
    let (mut f, _, mut tape, fee) = pending_trade();
    let proof = first_statement(&f, fee.clone());
    assert!(f
        .core
        .reconcile_account_witness(&proof, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    tape.trades[0].native_trade_id = "8".into();
    tape.trades[0].at_ns = 900;
    let pending = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert_eq!(pending.unresolved_fills, ["8"]);
    let before = f.core.ledger().clone();
    let reused = fee.clone().set("native_trade_id", Json::str("8"));
    let wallet = vec![row("BTC", "1.998", "0"), row("USDT", "300", "0")];
    // Only one row on this page. The collision is with a previous witness.
    let bad = witness(&f, wallet.clone(), vec![reused.clone()], vec![]);
    let differences = f
        .core
        .reconcile_account_witness(&bad, &f.logical, &f.mono)
        .unwrap();
    assert!(
        differences.iter().any(|s| s.contains("fee-7")),
        "{differences:?}"
    );
    assert_eq!(f.core.metrics().fills, 1);
    assert_eq!(f.core.ledger(), &before);
    assert!(f.core.has_unresolved_settlement());
    let second = reused.set("id", Json::str("fee-8"));
    let corrected = witness(&f, wallet, vec![fee, second], vec![]);
    let differences = f
        .core
        .reconcile_account_witness(&corrected, &f.logical, &f.mono)
        .unwrap();
    assert!(differences.is_empty(), "{differences:?}");
    assert_eq!(f.core.metrics().fills, 2);
    assert_eq!(f.core.ledger().total(&asset("BTC")).unwrap(), c("1.998"));
    assert!(!f.core.has_unresolved_settlement());
}

#[test]
fn exact_partial_fill_survives_snapshot_full_replay_and_redelivery() {
    let (mut f, opening, mut tape, fee) = pending_trade();
    let mut events = f.core.drain_events();
    let pending = f.core.to_state_json();
    f.core = EconomicCore::from_state_json(&pending).unwrap();
    let proof = first_statement(&f, fee);
    let differences = f
        .core
        .reconcile_account_witness(&proof, &f.logical, &f.mono)
        .unwrap();
    assert!(differences.is_empty(), "{differences:?}");
    assert!(!f.core.has_unresolved_settlement());
    let client = &tape.trades[0].client_order_id;
    let order = f.core.order_by_client_id(client).unwrap();
    assert_eq!(order.fills.len(), 1);
    assert_eq!(order.reserved_cash, c("100"));
    let fill = order.has_fill("7").unwrap();
    assert_eq!(fill.venue_order_id, tape.trades[0].venue_order_id);
    assert_eq!(fill.at_ns, 820);
    assert_eq!(fill.qty, c("1"));
    assert_eq!(fill.gross_quote, Some(c("100")));
    assert_eq!(fill.fee, c("0.001"));
    let btc = asset("BTC");
    let usdt = asset("USDT");
    assert_eq!(fill.fee_asset, btc);
    let book = f.core.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(book.non_quote_fees[&btc], c("0.001"));
    assert_eq!(book.fees_paid, Cash::ZERO);
    assert_eq!(book.assets.balance(&btc).free, c("0.999"));
    assert_eq!(book.lot_qty(&btc).unwrap(), c("0.999"));
    assert_eq!(book.assets.balance(&usdt).free, c("300"));
    assert_eq!(f.core.ledger().suspense(&btc), Cash::ZERO);
    assert_eq!(f.core.ledger().suspense(&usdt), Cash::ZERO);

    let tail = f.core.drain_events();
    let mut checkpoint = EconomicCore::from_state_json(&pending).unwrap();
    checkpoint.replay_events(&tail).unwrap();
    assert_eq!(checkpoint.semantic_digest(), f.core.semantic_digest());
    events.extend(tail);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == DomainEventType::FillApplied)
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.payload.str_field("disposition") == Ok("ACCOUNT_SETTLEMENT"))
            .count(),
        1
    );
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());

    // Lost acknowledgement. Deliver the statement and the original incomplete
    // tape again after restoring from the already committed state.
    let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(restored
        .reconcile_account_witness(&proof, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    let duplicate = restored.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert!(duplicate.can_send, "{duplicate:?}");
    assert!(duplicate.installed_fills.is_empty());
    assert!(restored.drain_events().is_empty());
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    tape.trades[0].fee = c("0.002");
    let conflict = restored.reconcile(&tape, &f.logical, &f.mono).unwrap();
    assert!(!conflict.can_send);
    assert_eq!(conflict.unresolved_fills, ["7"]);
    assert!(restored.has_unresolved_settlement());
    assert_eq!(restored.metrics().fills, 1);
    assert_eq!(restored.ledger(), f.core.ledger());
}
