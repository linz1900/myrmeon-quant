//! B04 independent acceptance vectors. Start with exactly 10,000, all on the manual desk.
use super::*;

fn opening() -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.descriptor.mode = Mode::Paper;
    cfg.descriptor.venue = VenueId::new("binance").unwrap();
    cfg.fee_bps = myrmeon_core::fixed::Bps(0);
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.strategy = strategy("desk-tickets");
    f.core
        .install_balance(&asset("USDT"), cash("10000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("10000"))
        .unwrap();
    f
}

#[test]
fn t11_late_fee_disclosure_does_not_charge_a_fill_again() {
    let mut f = opening();
    let start = f.core.to_state_json();
    committed(&mut f, desk_grant("100", "100", true));
    committed(&mut f, allocate("draw", "A", "100", "main-task"));
    committed(&mut f, desk_activation("start", "A", limits("100")));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "61", "1");
    let fee = Json::object()
        .set("id", Json::str("late-confirmation"))
        .set("kind", Json::str("TRADE_FEE"))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("-1"))
        .set("at_ns", Json::int(999))
        .set("instrument", Json::str("BTCUSDT"))
        .set("native_trade_id", Json::str("A-2"));
    let d = &f.core.config().descriptor;
    let witness = Json::object()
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
        .set(
            "balances",
            Json::array(vec![
                Json::object()
                    .set("asset", Json::str("USDT"))
                    .set("free", Json::str("10010"))
                    .set("locked", Json::str("0")),
                Json::object()
                    .set("asset", Json::str("BTC"))
                    .set("free", Json::str("0"))
                    .set("locked", Json::str("0")),
            ]),
        )
        .set("positions", Json::array(vec![]))
        .set("settlements", Json::array(vec![fee.clone()]));
    for (key, value) in [("strategy", "B"), ("venue_order_id", "wrong")] {
        let bad = witness.clone().set("settlements", Json::array(vec![
            fee.clone().set(key, Json::str(value)),
        ]));
        let conflicts = f.core.reconcile_account_witness(&bad, &f.logical, &f.mono).unwrap();
        assert!(!conflicts.is_empty(), "{key}");
        assert!(!f.core.desk_evidence_clear());
        assert_eq!(free(&f, "A"), cash("110"));
        deny_at(&mut f, give_back("held", "A", "0").set("other_cash", Json::str("10")), 600);
    }
    for _ in 0..2 {
        let conflicts = f
            .core
            .reconcile_account_witness(&witness, &f.logical, &f.mono)
            .unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert!(f.core.desk_evidence_clear());
    }
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.surplus().unwrap(), cash("10"));
    assert_eq!(f.core.capital().trading_limit(a).unwrap(), cash("110"));
    assert_eq!(free(&f, "A"), cash("110"));
    assert_eq!(
        f.core.ledger().strategy(&strategy("A")).unwrap().fees_paid,
        cash("1")
    );
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("10010")
    );
    replay(&mut f, &start);
}

fn snapshot(f: &mut Fixture, last: &str, values: [&str; 4]) {
    let [manual, managed, loss, remaining] = values;
    check_desk(f, manual, managed, loss, remaining);
    let receipt = f.core.capital().receipt(last).unwrap().clone();
    let total = f.core.ledger().total(&asset("USDT")).unwrap();
    let mut projected = Cash::ZERO;
    for a in f.core.capital().allocations() {
        let view = f
            .core
            .capital_book_view(&a.strategy, &Default::default())
            .unwrap();
        assert!(view.get("reinvest_bps").is_none());
        assert!(view.get("reinvestable_profit").is_none());
        projected = projected
            .checked_add(cash(view.str_field("managed_principal").unwrap()))
            .unwrap();
        assert_eq!(
            cash(view.str_field("free_cash").unwrap()),
            free(f, a.strategy.as_str())
        );
        assert_eq!(
            cash(view.str_field("trading_limit").unwrap()),
            f.core.capital().trading_limit(a).unwrap()
        );
        assert_eq!(
            cash(view.str_field("cash_within_book_limit").unwrap()),
            f.core.capital().trading_limit(a).unwrap()
        );
    }
    assert_eq!(projected, cash(managed));
    // The fixture has already acknowledged this prefix. The native writer
    // drains its event outbox before taking the corresponding checkpoint.
    f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(f.core.capital().receipt(last), Some(&receipt));
    assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), total);
    check_desk(f, manual, managed, loss, remaining);
}

#[test]
fn t06_six_postings_with_durable_receipts_and_exact_limits() {
    for with_loss in [false, true] {
        let mut f = opening();
        committed(&mut f, desk_grant("3000", "3000", true));
        snapshot(&mut f, "operator-grant", ["10000", "0", "0", "3000"]);
        committed(&mut f, allocate("first", "A", "3000", "main-task"));
        snapshot(&mut f, "first", ["7000", "3000", "0", "0"]);
        if !with_loss {
            committed(&mut f, give_back("full", "A", "3000"));
            snapshot(&mut f, "full", ["10000", "0", "0", "3000"]);
            committed(&mut f, allocate("rotate", "B", "3000", "main-task"));
            snapshot(&mut f, "rotate", ["7000", "3000", "0", "0"]);
            let drawn = f.core.capital().allocations().fold(Cash::ZERO, |sum, a| {
                sum.checked_add(a.principal_sources.initial)
                    .unwrap()
            });
            assert_eq!(drawn, cash("6000"));
            continue;
        }
        committed(&mut f, activate("start-a", "A", 1, None));
        spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
        spot_trade(&mut f, "A", 2, Side::Sell, "500", "0");
        exit(&mut f, give_back("part", "A", "1000"));
        snapshot(&mut f, "part", ["8000", "1500", "500", "1000"]);
        exit(&mut f, give_back("rest", "A", "1500"));
        snapshot(&mut f, "rest", ["9500", "0", "500", "2500"]);
        assert!(submit(&mut f, allocate("over", "B", "2500.00000001", "main-task")).is_err());
        committed(&mut f, allocate("rotate", "B", "2500", "main-task"));
        committed(&mut f, desk_activation("start-b", "B", limits("2000")));
        spot_trade(&mut f, "B", 3, Side::Buy, "1000", "0");
        spot_trade(&mut f, "B", 4, Side::Sell, "1500", "0");
        snapshot(&mut f, "start-b", ["7000", "2500", "500", "0"]);
        let b = f.core.capital().allocation("B").unwrap();
        assert_eq!(b.surplus().unwrap(), cash("500"));
        assert_eq!(f.core.capital().trading_limit(b).unwrap(), cash("3000"));
        assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("10000"));
        assert_eq!(admit_spot(&mut f, "B", 5, Side::Buy, "2000.01").disposition.code(), Some("RISK_LIMIT"));
    }
}

#[test]
fn t11_limit_tracks_actual_surplus_after_every_gain_and_loss() {
    let mut f = opening();
    let start = f.core.to_state_json();
    committed(&mut f, desk_grant("100", "100", true));
    committed(&mut f, allocate("draw", "A", "100", "main-task"));
    committed(&mut f, desk_activation("run", "A", limits("100")));
    for (slot, sell, net, limit) in [
        (1, "90", "40", "140"),
        (3, "90", "80", "180"),
        (5, "40", "70", "170"),
        (7, "60", "80", "180"),
        (9, "50.00000003", "80.00000003", "180.00000003"),
        (11, "50.00000001", "80.00000004", "180.00000004"),
    ] {
        spot_trade(&mut f, "A", slot, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", slot + 1, Side::Sell, sell, "0");
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(a.surplus().unwrap(), cash(net));
        assert_eq!(f.core.capital().trading_limit(a).unwrap(), cash(limit));
        assert_eq!(free(&f, "A"), cash("100").checked_add(cash(net)).unwrap());
        assert_eq!(flat_profit(&f, "A"), net);
    }
    replay(&mut f, &start);
}

#[test]
fn t22_loss_consumes_surplus_before_principal_across_replay() {
    let mut f = opening();
    let start = f.core.to_state_json();
    committed(&mut f, desk_grant("100", "100", true));
    committed(&mut f, allocate("draw", "A", "100", "main-task"));
    committed(&mut f, desk_activation("run", "A", limits("100")));
    for (slot, sell, free_cash, limit) in [(1, "60", "110", "110"), (3, "42", "102", "102")] {
        spot_trade(&mut f, "A", slot, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", slot + 1, Side::Sell, sell, "0");
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(f.core.capital().trading_limit(a).unwrap(), cash(limit));
        assert_eq!(free(&f, "A"), cash(free_cash));
    }
    replay(&mut f, &start);
    snapshot(&mut f, "run", ["9900", "100", "0", "0"]);
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.surplus().unwrap(), cash("2"));
    assert_eq!(a.revolving.as_ref().unwrap().net, cash("2"));
    assert_eq!(admit_spot(&mut f, "A", 5, Side::Buy, "100").disposition, Disposition::Accepted);
    assert_eq!(admit_spot(&mut f, "A", 6, Side::Buy, "2.01").disposition.code(),
        Some("INSUFFICIENT_FUNDS"));
    assert_eq!(admit_spot(&mut f, "A", 7, Side::Buy, "2").disposition, Disposition::Accepted);
}

#[test]
fn earned_cash_never_expands_the_account_cap_or_releases_another_books_reserve() {
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.fee_bps = myrmeon_core::fixed::Bps(0);
    cfg.capital = myrmeon_core::risk::CapitalAuthorization::fixed(cash("3000"));
    let mut f = desk_with_config(Mode::Paper, cfg);
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("3000", "3000", true));
    committed(&mut f, allocate("first", "A", "2400", "main-task"));
    committed(&mut f, allocate("other", "B", "600", "main-task"));
    committed(&mut f, desk_activation("run-a", "A", limits("3000")));
    committed(&mut f, desk_activation("run-b", "B", limits("600")));
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "2000", "0");
    assert_eq!(free(&f, "A"), cash("3400"));
    assert_eq!(admit_spot(&mut f, "B", 3, Side::Buy, "600").disposition, Disposition::Accepted);
    let mut log = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(admit_spot(&mut f, "A", 4, Side::Buy, "2400.00000001").disposition.code(),
        Some("CAPITAL_AUTHORIZATION"));
    assert_eq!(admit_spot(&mut f, "A", 5, Side::Buy, "2400").disposition, Disposition::Accepted);
    assert_eq!(free(&f, "A"), cash("1000"));
    assert_eq!(free(&f, "B"), Cash::ZERO);
    check_desk(&f, "7000", "3000", "0", "0");
    log.extend(f.core.drain_events());
    replay_history(&f, &opening, &log);
}
