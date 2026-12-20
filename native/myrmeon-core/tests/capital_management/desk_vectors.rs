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
fn t11_late_fee_disclosure_does_not_charge_a_settled_fill_again() {
    let mut f = opening();
    let start = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("rate", "A", 6000));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "61", "1");
    committed(&mut f, settle("first", "A"));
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
        .set("settlements", Json::array(vec![fee]));
    for _ in 0..2 {
        let conflicts = f
            .core
            .reconcile_account_witness(&witness, &f.logical, &f.mono)
            .unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
    }
    let next = committed(&mut f, settle("again", "A"));
    assert_eq!(next.effect.str_field("increment"), Ok("0"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.profit_high_water, cash("10"));
    assert_eq!(a.available_reinvestment().unwrap(), cash("6"));
    assert_eq!(a.retained_profit, cash("4"));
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
        projected = projected
            .checked_add(cash(view.str_field("managed_principal").unwrap()))
            .unwrap();
        assert_eq!(
            cash(view.str_field("free_cash").unwrap()),
            free(f, a.strategy.as_str())
        );
        assert_eq!(
            cash(view.str_field("trading_limit").unwrap()),
            a.trading_limit().unwrap()
        );
        assert_eq!(
            cash(view.str_field("cash_within_book_limit").unwrap()),
            a.trading_limit().unwrap()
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
                sum.checked_add(a.principal_sources.as_ref().unwrap().initial)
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
        committed(&mut f, activate("start-b", "B", 1, None));
        spot_trade(&mut f, "B", 3, Side::Buy, "1000", "0");
        spot_trade(&mut f, "B", 4, Side::Sell, "1500", "0");
        committed(&mut f, policy("rate", "B", 3000));
        committed(&mut f, settle("settled", "B"));
        snapshot(&mut f, "settled", ["7000", "2500", "500", "0"]);
        let b = f.core.capital().allocation("B").unwrap();
        assert_eq!(
            (b.reinvested_profit, b.retained_profit),
            (cash("150"), cash("350"))
        );
        assert_eq!(
            f.core.ledger().total(&asset("USDT")).unwrap(),
            cash("10000")
        );
        assert_ne!(
            admit_spot(&mut f, "B", 5, Side::Buy, "2650.01").disposition,
            Disposition::Accepted
        );
        assert_eq!(
            admit_spot(&mut f, "B", 6, Side::Buy, "2650").disposition,
            Disposition::Accepted
        );
    }
}

#[test]
fn t11_high_water_recovery_and_both_settlement_interleavings() {
    for timer_first in [true, false] {
        let mut f = opening();
        let start = f.core.to_state_json();
        trading(&mut f, "100");
        committed(
            &mut f,
            policy("period", "A", 3000).set("period_ms", Json::int(100)),
        );
        spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", 2, Side::Sell, "110", "0");
        committed(&mut f, settle("base", "A"));
        assert_eq!(
            f.core.capital().allocation("A").unwrap().profit_high_water,
            cash("60")
        );
        spot_trade(&mut f, "A", 3, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", 4, Side::Sell, "70", "0");
        let due = f.core.due_capital_settlement(200).unwrap();
        let manual = CapitalCommand::from_json(&settle("now", "A")).unwrap();
        let (first, second) = if timer_first {
            (&due, &manual)
        } else {
            (&manual, &due)
        };
        let CapitalSubmission::Pending(receipt) = f
            .core
            .propose_capital_command(first, 200, &f.logical, &f.mono)
            .unwrap()
        else {
            panic!()
        };
        assert!(f
            .core
            .propose_capital_command(second, 200, &f.logical, &f.mono)
            .is_err());
        ack(&mut f, &receipt);
        for (key, value) in [
            ("net_realized", "80"),
            ("increment", "20"),
            ("reinvested", "6"),
            ("retained", "14"),
        ] {
            assert_eq!(receipt.effect.str_field(key), Ok(value));
        }
        if !timer_first {
            assert!(f
                .core
                .propose_capital_command(&due, 201, &f.logical, &f.mono)
                .is_err());
        }
        assert_eq!(
            f.core
                .capital()
                .allocation("A")
                .unwrap()
                .profit_policy
                .unwrap()
                .next_due_ms,
            Some(300)
        );
        for (slot, sell, net, recovered) in [(5, "40", "70", "0"), (7, "60", "80", "10")] {
            spot_trade(&mut f, "A", slot, Side::Buy, "50", "0");
            spot_trade(&mut f, "A", slot + 1, Side::Sell, sell, "0");
            let cmd = CapitalCommand::from_json(&settle(net, "A")).unwrap();
            let CapitalSubmission::Pending(row) = f
                .core
                .propose_capital_command(&cmd, 210 + u64::from(slot), &f.logical, &f.mono)
                .unwrap()
            else {
                panic!()
            };
            ack(&mut f, &row);
            assert_eq!(row.effect.str_field("net_realized"), Ok(net));
            for key in ["increment", "reinvested", "retained"] {
                assert_eq!(row.effect.str_field(key), Ok("0"));
            }
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.profit_high_water, cash("80"));
            assert_eq!(a.reinvested_profit, cash("24"));
            assert_eq!(a.available_reinvestment().unwrap(), cash("14"));
            assert_eq!(a.retained_profit, cash("56"));
            assert_eq!(
                a.revolving.as_ref().unwrap().protected_recovery,
                cash(recovered)
            );
            assert_eq!(a.trading_limit().unwrap(), cash("114"));
        }
        replay(&mut f, &start);
    }
}

#[test]
fn t22_loss_eight_consumes_six_then_two_before_and_after_replay() {
    let mut f = opening();
    let start = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("rate", "A", 6000));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "60", "0");
    committed(&mut f, settle("first", "A"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.available_reinvestment().unwrap(), cash("6"));
    assert_eq!(a.retained_profit, cash("4"));
    spot_trade(&mut f, "A", 3, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 4, Side::Sell, "42", "0");
    replay(&mut f, &start);
    snapshot(&mut f, "first", ["9900", "98", "2", "0"]);
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.available_reinvestment().unwrap(), Cash::ZERO);
    assert_eq!(a.reinvested_profit, cash("6"));
    assert_eq!(a.retained_profit, cash("4"));
    assert_eq!(a.profit_high_water, cash("10"));
    assert_eq!(a.revolving.as_ref().unwrap().net, cash("2"));
    assert_eq!(free(&f, "A"), cash("98"));
    assert_ne!(
        admit_spot(&mut f, "A", 5, Side::Buy, "98.01").disposition,
        Disposition::Accepted
    );
    assert_eq!(
        admit_spot(&mut f, "A", 6, Side::Buy, "98").disposition,
        Disposition::Accepted
    );
}
