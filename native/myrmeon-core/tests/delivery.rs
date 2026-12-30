use myrmeon_core::delivery::{Delivery, DeliveryBook, Exposure, Outcome};
use myrmeon_core::ids::AssetId;
use myrmeon_core::valuation::Quote;
use myrmeon_core::{Cash, Digest, Json, Price, StrategyId};

const TRADE: i64 = 1_772_809_200_000_000_000;
const DUE: i64 = 1_773_147_600_000_000_000;
const SELL: i64 = 1_773_151_200_000_000_000;
const FINAL: i64 = 1_773_234_000_000_000_000;
const RESUME: i64 = 1_773_154_800_000_000_000;

fn asset(s: &str) -> AssetId {
    AssetId::new(s).unwrap()
}
fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn owner(s: &str) -> StrategyId {
    StrategyId::new(s).unwrap()
}
fn text(s: &str) -> Json {
    Json::str(s)
}
fn config(mode: &str) -> Json {
    Json::parse(include_str!("fixtures/delivery.json"))
        .unwrap()
        .set("mode", text(mode))
        .set(
            "calendar",
            Json::parse(include_str!("fixtures/trading-calendar.json")).unwrap(),
        )
}
fn open(c: &Json) -> DeliveryBook {
    DeliveryBook::open(c, Digest::of_json(c)).unwrap()
}
fn cold(c: &Json, b: &DeliveryBook) -> DeliveryBook {
    let h = b.history();
    let encoded = Json::parse(&h.canonical_string()).unwrap();
    DeliveryBook::restore(c, Digest::of_json(c), &encoded, Digest::of_json(&h)).unwrap()
}
fn order(listing: &str, id: &str, who: &str, side: &str, qty: &str, price: &str, ns: i64) -> Json {
    Json::object()
        .set("venue", text("local-17"))
        .set("wallet", text("w-31"))
        .set("listing", text(listing))
        .set("trade", text(id))
        .set("strategy", text(who))
        .set("side", text(side))
        .set("qty", text(qty))
        .set("price", text(price))
        .set("traded_ns", Json::int(ns))
        .set("depth_ns", Json::int(ns))
        .set("visible_ns", Json::int(ns))
}
fn accept(b: &mut DeliveryBook, j: &Json) -> Delivery {
    let Outcome::Accepted(d) = b.execute(j).unwrap() else {
        panic!("unexpected duplicate")
    };
    b.ledger().check_invariants().unwrap();
    assert!(!b.ledger().has_settlement_due());
    d
}
fn refuse(b: &mut DeliveryBook, j: &Json) {
    let before = b.history();
    assert!(b.execute(j).is_err(), "{j:?}");
    assert_eq!(b.history(), before);
}
fn view(b: &DeliveryBook, s: &str, a: &str) -> Exposure {
    b.exposure(&owner(s), &asset(a)).unwrap()
}
fn mark(base: &str, rate: &str, ns: i64) -> Quote {
    Quote {
        base: asset(base),
        quote: asset("USD"),
        rate: Price::parse(rate).unwrap(),
        source: "test-book".into(),
        observed_ns: ns,
        available_ns: ns,
        max_age_ns: 10,
    }
}
fn first() -> Json {
    order("i-17", "one", "alpha", "BUY", "2", "100", TRADE)
}
fn second() -> Json {
    order("i-42", "one", "beta", "BUY", "1", "120", TRADE)
}

#[test]
fn competing_whole_shares_and_fifo_cross_two_value_dates() {
    let mut paths = vec![];
    for mode in ["PAPER", "BACKTEST"] {
        let c = config(mode);
        let mut b = open(&c);
        let a = accept(&mut b, &first());
        let etf = accept(&mut b, &second());
        assert_ne!(a.id, etf.id);
        assert_eq!((a.value_ns, etf.value_ns), (DUE, DUE));
        assert_eq!(
            view(&b, "alpha", "USD"),
            Exposure {
                free: cash("49.8"),
                reserved: cash("200.2"),
                receivable: Cash::ZERO,
                payable: cash("200.2"),
                economic: cash("49.8")
            }
        );
        assert_eq!(view(&b, "alpha", "AAPL").economic, cash("2"));
        assert_eq!(view(&b, "alpha", "AAPL").free, Cash::ZERO);
        assert_eq!(view(&b, "beta", "SPY").receivable, cash("1"));
        assert_eq!(view(&b, "beta", "USD").free, cash("29.88"));
        refuse(
            &mut b,
            &order("i-17", "two", "alpha", "SELL", "1", "105", TRADE),
        );
        refuse(
            &mut b,
            &order("i-42", "two", "alpha", "BUY", "1", "50", TRADE),
        );
        refuse(
            &mut b,
            &order("i-17", "two", "beta", "BUY", "1", "30", TRADE),
        );
        let before = b
            .value(
                &asset("USD"),
                &[mark("AAPL", "100", TRADE), mark("SPY", "120", TRADE)],
            )
            .unwrap();
        assert_eq!(before.portfolio.total(), Some(cash("399.68")));
        assert_eq!(before.by_account.len(), 1);
        let mut b = cold(&c, &b);
        assert!(b.advance(DUE - 1).unwrap().is_empty());
        assert_eq!(view(&b, "alpha", "AAPL").free, Cash::ZERO);
        let mut b = cold(&c, &b);
        refuse(
            &mut b,
            &order("i-17", "two", "alpha", "SELL", "1", "105", SELL),
        );
        assert_eq!(b.advance(DUE).unwrap(), [a.id, etf.id]);
        assert!(b.advance(DUE).unwrap().is_empty());
        assert_eq!(b.execute(&first()).unwrap(), Outcome::Duplicate);
        assert_eq!(view(&b, "alpha", "AAPL").free, cash("2"));
        assert_eq!(view(&b, "beta", "SPY").free, cash("1"));
        let after = b
            .value(
                &asset("USD"),
                &[mark("AAPL", "100", DUE), mark("SPY", "120", DUE)],
            )
            .unwrap();
        assert_eq!(before.portfolio, after.portfolio);
        refuse(
            &mut b,
            &order("i-17", "two", "beta", "SELL", "1", "105", SELL),
        );
        let sale = order("i-17", "two", "alpha", "SELL", "1", "105", SELL);
        let d = accept(&mut b, &sale);
        assert_eq!(d.value_ns, FINAL);
        assert_eq!(view(&b, "alpha", "USD").receivable, cash("104.895"));
        assert_eq!(view(&b, "alpha", "USD").free, cash("49.8"));
        assert_eq!(view(&b, "alpha", "AAPL").economic, cash("1"));
        refuse(
            &mut b,
            &order("i-42", "three", "alpha", "BUY", "1", "80", SELL),
        );
        refuse(
            &mut b,
            &order("i-17", "three", "alpha", "SELL", "2", "105", SELL),
        );
        let mut b = cold(&c, &b);
        assert_eq!(b.advance(FINAL).unwrap(), [d.id]);
        assert_eq!(b.execute(&sale).unwrap(), Outcome::Duplicate);
        let mut b = cold(&c, &b);
        assert_eq!(b.advance(FINAL).unwrap().len(), 0);
        let posting = b.sale(d.id).unwrap();
        assert_eq!(
            posting
                .realized_pnl
                .checked_sub(posting.realized_entry_fee)
                .unwrap(),
            cash("4.795")
        );
        let booked = b.ledger().strategy(&owner("alpha")).unwrap();
        assert_eq!(booked.fees_paid, cash("0.305"));
        assert_eq!(booked.realized_pnl, cash("4.895"));
        assert_eq!(booked.lots.len(), 1);
        assert_eq!(booked.lots[0].cost, cash("100"));
        assert_eq!(booked.lots[0].open_entry_fee().unwrap(), cash("0.1"));
        assert_eq!(booked.lots[0].at_ns, TRADE);
        assert_eq!(view(&b, "alpha", "USD").free, cash("154.695"));
        assert_eq!(b.pending().count(), 0);
        assert!(!b.ledger().has_settlement_due());
        let total = b
            .value(
                &asset("USD"),
                &[mark("AAPL", "105", FINAL), mark("SPY", "120", FINAL)],
            )
            .unwrap();
        assert_eq!(total.portfolio.total(), Some(cash("409.575")));
        paths.push((before, after, total, a.id));
    }
    assert_ne!(paths[0].3, paths[1].3);
    assert_eq!(paths[0].0, paths[1].0);
    assert_eq!(paths[0].1, paths[1].1);
    assert_eq!(paths[0].2, paths[1].2);
}

fn fx(mode: &str, delay: i64, sell: bool) -> Json {
    let mut term = config(mode).get("listings").unwrap().as_array().unwrap()[0].clone();
    term = term
        .set("listing", text("fx-17"))
        .set("model", text("cash-fx/1"))
        .set("base", text("EUR"))
        .set("days", Json::int(delay))
        .set("tick", text("0.00000001"))
        .set("step", text("0.00000001"));
    let grant = Json::object()
        .set("asset", text(if sell { "EUR" } else { "USD" }))
        .set("amount", text("10"));
    config(mode)
        .set("listings", Json::array(vec![term]))
        .set("funds", Json::array(vec![grant.clone()]))
        .set(
            "allocations",
            Json::array(vec![grant.set("strategy", text("alpha"))]),
        )
}

#[test]
fn eur_usd_prefunding_rounds_once_and_prices_pending_assets_without_making_them_spendable() {
    for sell in [false, true] {
        let mut outcomes = vec![];
        for mode in ["PAPER", "BACKTEST"] {
            for delay in [0, 1] {
                let c = fx(mode, delay, sell);
                let mut b = open(&c);
                let (sold, bought, side, opposite, paid, received) = if sell {
                    ("EUR", "USD", "SELL", "BUY", "1.00000001", "1.09890000")
                } else {
                    ("USD", "EUR", "BUY", "SELL", "1.10110003", "1.00000001")
                };
                let fact = order("fx-17", "f", "alpha", side, "1.00000001", "1.1", TRADE);
                refuse(&mut b, &fact.clone().set("side", text(opposite)));
                refuse(&mut b, &fact.clone().set("qty", text("11")));
                let d = accept(&mut b, &fact);
                assert_eq!((d.payable, d.receivable), (cash(paid), cash(received)));
                assert_eq!(d.quote_fee, cash("0.00110001"));
                assert_eq!(
                    view(&b, "alpha", sold).free,
                    cash("10").checked_sub(d.payable).unwrap()
                );
                assert_eq!(view(&b, "alpha", bought).economic, d.receivable);
                let report = b.value(&asset("USD"), &[]).unwrap();
                assert_eq!(report.portfolio.omitted, 1);
                assert_eq!(report.portfolio.total(), None);
                assert!(report.portfolio.native.contains_key(&asset("EUR")));
                let stale = b
                    .value(&asset("USD"), &[mark("EUR", "1.1", TRADE - 11)])
                    .unwrap();
                assert_eq!(stale.portfolio.total(), None);
                let r = b
                    .value(&asset("USD"), &[mark("EUR", "1.1", TRADE)])
                    .unwrap();
                assert_eq!(
                    r.portfolio.total(),
                    Some(cash(if sell { "10.99889998" } else { "9.99889998" }))
                );
                let mut b = cold(&c, &b);
                if delay == 1 {
                    assert_eq!(view(&b, "alpha", bought).free, Cash::ZERO);
                    refuse(
                        &mut b,
                        &order("fx-17", "next", "alpha", opposite, "0.1", "1.1", TRADE),
                    );
                    assert_eq!(b.advance(DUE).unwrap(), [d.id]);
                } else {
                    assert_eq!(d.value_ns, TRADE);
                    assert_eq!(b.pending().count(), 0);
                }
                assert_eq!(view(&b, "alpha", bought).free, d.receivable);
                assert_eq!(view(&b, "alpha", sold).reserved, Cash::ZERO);
                let mut b = cold(&c, &b);
                assert_eq!(b.execute(&fact).unwrap(), Outcome::Duplicate);
                let s = b.ledger().strategy(&owner("alpha")).unwrap();
                assert!(s.lots.is_empty());
                assert_eq!(s.fees_paid, d.quote_fee);
                outcomes.push(b.ledger().to_state_json());
            }
        }
        assert!(outcomes.windows(2).all(|p| p[0] == p[1]));
    }
}

#[test]
fn same_time_fifo_uses_original_admission_order_after_reconstruction() {
    let c = config("PAPER");
    let mut b = open(&c);
    let first = accept(
        &mut b,
        &order("i-17", "z", "alpha", "BUY", "1", "100", TRADE),
    );
    let second = accept(
        &mut b,
        &order("i-17", "a", "alpha", "BUY", "1", "101", TRADE),
    );
    let mut b = cold(&c, &b);
    assert_eq!(b.advance(DUE).unwrap(), [first.id, second.id]);
    let sale = accept(
        &mut b,
        &order("i-17", "s", "alpha", "SELL", "1", "110", SELL),
    );
    assert!(b.sale(sale.id).is_none());
    let mut b = cold(&c, &b);
    b.advance(FINAL).unwrap();
    let effects = b.sale(sale.id).unwrap();
    assert_eq!(effects.cost_basis, cash("100"));
    assert_eq!(effects.realized_entry_fee, cash("0.1"));
    assert_eq!(effects.realized_pnl, cash("9.89"));
    let lots = &b.ledger().strategy(&owner("alpha")).unwrap().lots;
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].fill_ref, Some(second.id));
    assert_eq!(lots[0].cost, cash("101"));
}

#[test]
fn refusals_do_not_advance_time_spend_money_or_consume_identity() {
    let c = config("PAPER");
    let mut b = open(&c);
    assert!(b.value(&asset("USD"), &[]).is_err());
    for bad in [
        first().set("wallet", text("w-32")),
        first().set("venue", text("local-16")),
        first().set("listing", text("AAPL")),
        first().set("strategy", text("nobody")),
        first().set("qty", text("0.25")),
        first().set("price", text("99.001")),
        first().set("price", text("125")), // principal alone would fit
        first().set("depth_ns", Json::int(TRADE - 1001)),
        first().set("visible_ns", Json::int(TRADE + 1)),
        first().set("visible_ns", Json::int(TRADE - 1)),
        first().set("extra", Json::Bool(true)),
        order(
            "i-17",
            "one",
            "alpha",
            "BUY",
            "2",
            "100",
            1_772_820_000_000_000_000,
        ),
        order("i-17", "one", "alpha", "BUY", "2", "100", RESUME - 1),
        order("i-17", "one", "alpha", "BUY", "2", "100", RESUME)
            .set("depth_ns", Json::int(RESUME - 1)),
        order(
            "i-17",
            "one",
            "alpha",
            "BUY",
            "2",
            "100",
            FINAL + 7_200_000_000_000,
        ),
    ] {
        refuse(&mut b, &bad);
    }
    accept(&mut b, &first());
    refuse(&mut b, &first().set("price", text("99")));
    refuse(&mut b, &first().set("strategy", text("beta")));
    let h = b.history();
    assert!(b.advance(TRADE - 1).is_err());
    assert_eq!(b.execute(&first()).unwrap(), Outcome::Duplicate);
    assert_eq!(b.history(), h);
    let mut b = cold(&c, &b);
    assert_eq!(b.advance(RESUME).unwrap().len(), 1);
    accept(
        &mut b,
        &order("i-17", "two", "alpha", "SELL", "1", "107", RESUME),
    );
}

fn listing(c: &Json) -> Json {
    c.get("listings").unwrap().as_array().unwrap()[0].clone()
}
fn unsupported(doc: Json) {
    assert!(DeliveryBook::open(&doc, Digest::of_json(&doc)).is_err());
}

#[path = "covered_matching/turnover.rs"]
mod turnover;

#[test]
fn volume_tier_uses_only_accepted_executions_of_the_original_listing() {
    let c = turnover::tiered(&config("PAPER"));
    let mut state = open(&c);
    let buy = order("i-17", "one", "alpha", "BUY", "1", "50", TRADE);
    assert_eq!(accept(&mut state, &buy).quote_fee, cash("0.05"));
    assert_eq!(state.execute(&buy).unwrap(), Outcome::Duplicate);
    refuse(&mut state, &buy.clone().set("price", text("51")));
    refuse(&mut state, &order("i-17", "large", "alpha", "BUY", "9", "50", TRADE));
    let mut state = cold(&c, &state);

    let sibling = order("i-17", "two", "beta", "BUY", "1", "50", TRADE);
    let other = order("i-42", "one", "beta", "BUY", "1", "50", TRADE);
    assert_eq!(accept(&mut state, &other).quote_fee, cash("0.05"));
    assert_eq!(accept(&mut state, &sibling).quote_fee, cash("0.01"));
    state.advance(DUE).unwrap();
    let mut state = cold(&c, &state);
    let exit = order("i-17", "three", "alpha", "SELL", "1", "50", SELL);
    assert_eq!(accept(&mut state, &exit).quote_fee, cash("0.005"));
    let history = state.history();
    let totals = history.get("fee_turnover").unwrap().get("listings").unwrap();
    assert_eq!(totals.str_field("i-17").unwrap(), "150");
    assert_eq!(totals.str_field("i-42").unwrap(), "50");
    let mut missing = history.clone();
    if let Json::Object(fields) = &mut missing {
        fields.remove("fee_turnover");
    }
    for changed in [missing, history.clone().set("facts", Json::array(vec![]))] {
        assert!(DeliveryBook::restore(&c, Digest::of_json(&c), &changed, Digest::of_json(&changed)).is_err());
    }
    for invalid in [text("external-wallet"), Json::int(500)] {
        let changed = listing(&c).set("tier_basis", invalid);
        unsupported(c.clone().set("listings", Json::array(vec![changed])));
    }
}

#[test]
fn no_fallback_no_invented_tier_no_duplicated_wallet() {
    let c = config("PAPER");
    unsupported(config("LIVE"));
    unsupported(config("LIVE_CONTROLLED"));
    let a = listing(&c);
    let fee = a.get("fee").unwrap();
    let low = fee.get("tiers").unwrap().as_array().unwrap()[0].clone();
    let high = low
        .clone()
        .set("volume", text("100"))
        .set("fixed", text("5"));
    let multi = fee.clone().set("tiers", Json::array(vec![low, high]));
    for bad in [
        a.clone().set("model", text("cash-spot/1")),
        a.clone().set("days", Json::int(0)),
        a.clone().set("base", text("USD")),
        a.clone().set("step", text("0.01")),
        a.clone().set("fee", multi),
        a.clone().set("fee", fee.clone().set("asset", text("EUR"))),
        a.clone().set("revision", Json::int(0)),
    ] {
        unsupported(c.clone().set("listings", Json::array(vec![bad])));
    }
    unsupported(c.clone().set(
        "listings",
        Json::array(vec![a.clone(), a.clone().set("listing", text("alias"))]),
    ));
    let fund = c.get("funds").unwrap().as_array().unwrap()[0].clone();
    unsupported(
        c.clone()
            .set("funds", Json::array(vec![fund.clone(), fund.clone()])),
    );
    for amount in ["399", "401"] {
        unsupported(c.clone().set(
            "funds",
            Json::array(vec![fund.clone().set("amount", text(amount))]),
        ));
    }
    let new_contract = c.clone().set(
        "listings",
        Json::array(vec![a.set("available_ns", Json::int(TRADE + 1))]),
    );
    refuse(&mut open(&new_contract), &first());
}

#[test]
fn history_requires_original_pins_and_verifies_both_derived_legs() {
    let c = config("PAPER");
    let mut b = open(&c);
    let d = accept(&mut b, &first());
    let h = b.history();
    let pin = Digest::of_json(&c);
    let original = Digest::of_json(&h);
    let due = h.get("pending").unwrap().as_array().unwrap()[0].clone();
    let one = h.get("facts").unwrap().as_array().unwrap()[0].clone();
    let wrong = config("BACKTEST");
    assert!(DeliveryBook::restore(&wrong, pin, &h, original).is_err());
    assert!(DeliveryBook::restore(&wrong, Digest::of_json(&wrong), &h, original).is_err());
    for corrupt in [
        h.clone().set("ledger", Json::object()),
        h.clone().set("as_of_ns", Json::int(DUE)),
        h.clone().set("pending", Json::array(vec![])),
        h.clone().set(
            "pending",
            Json::array(vec![due.clone().set("value_ns", Json::int(DUE - 1))]),
        ),
        h.clone()
            .set("pending", Json::array(vec![due.set("payable", text("0"))])),
        h.clone().set("facts", Json::array(vec![one.clone(), one])),
        h.clone().set("facts", Json::array(vec![])),
        h.clone().set("sales", Json::array(vec![text(&d.id.hex())])),
    ] {
        assert!(DeliveryBook::restore(&c, pin, &corrupt, original).is_err());
        assert!(DeliveryBook::restore(&c, pin, &corrupt, Digest::of_json(&corrupt)).is_err());
    }
    b.advance(DUE).unwrap();
    assert!(DeliveryBook::restore(&c, pin, &h, Digest::of_json(&b.history())).is_err());
}

#[test]
fn wallet_ceiling_includes_held_and_incoming_cash_in_every_strategy() {
    let max = Cash::from_raw(i128::MAX).to_canonical();
    for separate in [false, true] {
        let c = config("PAPER");
        let fx = listing(&fx("PAPER", 0, true));
        let usd = Json::object()
            .set("asset", text("USD"))
            .set("amount", text(&max));
        let eur = Json::object()
            .set("asset", text("EUR"))
            .set("amount", text("2"));
        let who = if separate { "beta" } else { "alpha" };
        let c = c
            .clone()
            .set("listings", Json::array(vec![listing(&c), fx]))
            .set("funds", Json::array(vec![usd.clone(), eur.clone()]))
            .set(
                "allocations",
                Json::array(vec![
                    usd.set("strategy", text("alpha")),
                    eur.set("strategy", text(who)),
                ]),
            );
        let mut b = open(&c);
        let sale = order("fx-17", "f", "alpha", "SELL", "1", "1", TRADE).set("strategy", text(who));
        refuse(&mut b, &sale);
        accept(&mut b, &first());
        refuse(&mut b, &sale);
        assert_eq!(b.ledger().total(&asset("USD")).unwrap(), cash(&max));
    }
    let c = fx("PAPER", 1, true);
    let usd = Json::object().set("asset", text("USD")).set(
        "amount",
        text(&Cash::from_raw(i128::MAX - 150_000_000).to_canonical()),
    );
    let eur = Json::object()
        .set("asset", text("EUR"))
        .set("amount", text("3"));
    let c = c
        .set("funds", Json::array(vec![usd.clone(), eur.clone()]))
        .set(
            "allocations",
            Json::array(vec![
                usd.set("strategy", text("beta")),
                eur.set("strategy", text("alpha")),
            ]),
        );
    let mut b = open(&c);
    let sale = order("fx-17", "f", "alpha", "SELL", "1", "1", TRADE);
    accept(&mut b, &sale);
    refuse(&mut b, &sale.set("trade", text("f2")));
    b.advance(DUE).unwrap();
}

#[test]
fn repeated_epoch_zero_is_idempotent_and_last_slot_is_reserved_for_delivery() {
    let c = config("PAPER");
    let cal = c
        .get("calendar")
        .unwrap()
        .clone()
        .set("known_ns", Json::int(0))
        .set("halts", Json::array(vec![]))
        .set(
            "offsets",
            Json::parse(r#"[{"from_ns":0,"until_ns":86400000000000,"minutes":0}]"#).unwrap(),
        )
        .set(
            "days",
            Json::parse(r#"[{"date":"1970-01-01","kind":"continuous","delivery":null}]"#).unwrap(),
        );
    let mut epoch = open(&c.clone().set("calendar", cal));
    epoch.advance(0).unwrap();
    let h = epoch.history();
    epoch.advance(0).unwrap();
    assert_eq!(h, epoch.history());
    let mut b = open(&c);
    for t in TRADE - 4094..TRADE {
        b.advance(t).unwrap();
    }
    let d = accept(&mut b, &first());
    assert!(b.advance(DUE - 1).is_err());
    refuse(&mut b, &second());
    assert_eq!(b.advance(DUE).unwrap(), [d.id]);
    let mut b = cold(&c, &b);
    assert!(b.advance(DUE).unwrap().is_empty());
    assert_eq!(b.execute(&first()).unwrap(), Outcome::Duplicate);
}

// The parent retains the canonical prefix and independent expected digest.
// Each child receives that prefix only. It can emit a proposed successor,
// but the parent cuts it off before acknowledgement.
fn combined(mode: &str) -> Json {
    let c = config(mode);
    let mut rows = c.get("listings").unwrap().as_array().unwrap().clone();
    rows.push(listing(&fx(mode, 1, false)));
    c.set("listings", Json::array(rows))
}

fn run_cut(b: &mut DeliveryBook, stage: i64) {
    match stage {
        0 => {
            accept(b, &first());
            accept(b, &second());
            accept(
                b,
                &order("fx-17", "one", "alpha", "BUY", "10", "1.1", TRADE),
            );
            assert_eq!(b.pending().count(), 3);
            assert_eq!(view(b, "alpha", "USD").free, cash("38.789"));
        }
        1 => {
            assert!(b.advance(DUE - 1).unwrap().is_empty());
        }
        2 => {
            assert_eq!(b.advance(DUE).unwrap().len(), 3);
            assert_eq!(view(b, "alpha", "EUR").free, cash("10"));
            assert_eq!(view(b, "alpha", "AAPL").free, cash("2"));
            assert_eq!(view(b, "beta", "SPY").free, cash("1"));
        }
        3 => {
            accept(b, &order("i-17", "exit", "alpha", "SELL", "1", "105", SELL));
            accept(
                b,
                &order("fx-17", "exit", "alpha", "SELL", "10", "1.2", SELL),
            );
            assert_eq!(view(b, "alpha", "USD").free, cash("38.789"));
            assert_eq!(view(b, "alpha", "USD").receivable, cash("116.883"));
        }
        4 => {
            assert_eq!(b.advance(FINAL).unwrap().len(), 2);
        }
        5 => {
            let before = b.history();
            assert!(b.advance(FINAL).unwrap().is_empty());
            assert_eq!(b.execute(&first()).unwrap(), Outcome::Duplicate);
            assert_eq!(
                b.execute(&order("fx-17", "exit", "alpha", "SELL", "10", "1.2", SELL))
                    .unwrap(),
                Outcome::Duplicate
            );
            assert_eq!(b.history(), before);
            assert_eq!(view(b, "alpha", "USD").free, cash("155.672"));
            assert_eq!(b.pending().count(), 0);
            let report = b
                .value(
                    &asset("USD"),
                    &[mark("AAPL", "105", FINAL), mark("SPY", "120", FINAL)],
                )
                .unwrap();
            assert_eq!(report.portfolio.total(), Some(cash("410.552")));
        }
        _ => panic!("invalid test stage"),
    }
}

#[test]
fn independent_parent_preserves_the_accepted_cut_across_writer_kills() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;
    const CHILD: &str = "MYRMEON_CORE_DELIVERY_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw).unwrap();
        let req = Json::parse(&raw).unwrap();
        let c = combined(req.str_field("mode").unwrap());
        let pin = Digest::parse_hex(req.str_field("contract").unwrap()).unwrap();
        let expected = Digest::parse_hex(req.str_field("expected").unwrap()).unwrap();
        let mut b = DeliveryBook::restore(&c, pin, req.get("prior").unwrap(), expected).unwrap();
        run_cut(&mut b, req.int_field("stage").unwrap());
        println!("\nPROPOSE {}", b.history().canonical_string());
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(30));
        panic!("parent did not interrupt child");
    }
    for mode in ["PAPER", "BACKTEST"] {
        let c = combined(mode);
        let mut reference = open(&c);
        let mut prefix = reference.history();
        let mut kills = 0;
        for stage in 0..=5 {
            let req = Json::object()
                .set("mode", text(mode))
                .set("stage", Json::int(stage))
                .set("contract", text(&Digest::of_json(&c).hex()))
                .set(
                    "expected",
                    text(&Digest::of_json(&reference.history()).hex()),
                )
                .set("prior", prefix.clone());
            run_cut(&mut reference, stage);
            // Discard one proposed discharge before installation, then repeat
            // from the last accepted cut with the same pending legs intact.
            for attempt in 0..=usize::from(stage == 2) {
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "independent_parent_preserves_the_accepted_cut_across_writer_kills",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env(CHILD, "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let out = child.stdout.take().unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                let reader = std::thread::spawn(move || {
                    for line in BufReader::new(out).lines() {
                        let line = line.unwrap();
                        if let Some(raw) = line.strip_prefix("PROPOSE ") {
                            let _ = tx.send(raw.to_owned());
                            break;
                        }
                    }
                });
                let input = child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(&req.canonical_bytes());
                let output = rx.recv_timeout(Duration::from_secs(15));
                let killed = child.kill();
                let status = child.wait().unwrap();
                reader.join().unwrap();
                input.unwrap();
                killed.unwrap();
                assert!(!status.success());
                kills += 1;
                let h = Json::parse(&output.unwrap()).unwrap();
                assert_eq!(h, reference.history());
                if stage == 2 && attempt == 0 {
                    assert_eq!(prefix.get("pending").unwrap().as_array().unwrap().len(), 3);
                } else {
                    prefix = h;
                }
            }
        }
        assert_eq!(kills, 7);
        eprintln!("DELIVERY mode={mode} kills={kills} orders=5 deliveries=5 pending=0 mark_usd=410.552 history={}",Digest::of_json(&prefix).hex());
    }
}
