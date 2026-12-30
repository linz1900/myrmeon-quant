//! Multi-level IOC execution is an explicit, bounded synthetic contract.
use myrmeon_core::delivery::match_session;
use myrmeon_core::ids::AssetId;
use myrmeon_core::ledger::DomainLedger;
use myrmeon_core::{Cash, Digest, Json, StrategyId};
use std::collections::BTreeSet;

#[path = "levels/reported.rs"]
mod reported;
#[path = "levels/slippage.rs"]
mod slippage;

const T: i64 = 1_772_809_200_000_000_000;
const DUE: i64 = 1_773_147_600_000_000_000;
const SALE: i64 = 1_773_151_200_000_000_000;
const FINAL: i64 = 1_773_234_000_000_000_000;

fn rows<'a>(doc: &'a Json, key: &str) -> &'a [Json] {
    doc.get(key).unwrap().as_array().unwrap()
}

fn session(mode: &str, events: Vec<Json>) -> Json {
    let account = Json::parse(include_str!("fixtures/delivery.json"))
        .unwrap()
        .set("mode", Json::str(mode))
        .set(
            "calendar",
            Json::parse(include_str!("fixtures/trading-calendar.json")).unwrap(),
        );
    Json::object()
        .set("schema", Json::str("local-covered-session/1"))
        .set("model", Json::str("levels-ioc/1"))
        .set("account", account)
        .set(
            "source",
            Json::object()
                .set("alias", Json::str("feed-7"))
                .set("scope", Json::str("local:simulation"))
                .set("generation", Json::int(1)),
        )
        .set("events", Json::array(events))
}

fn fees(doc: Json, scope: &str, fixed: &str, minimum: &str) -> Json {
    let account = doc.get("account").unwrap().clone();
    let mut terms = rows(&account, "listings").to_vec();
    let policy = terms[0].get("fee").unwrap().clone();
    let tier = rows(&policy, "tiers")[0]
        .clone()
        .set("fixed", Json::str(fixed))
        .set("minimum", Json::str(minimum));
    terms[0] = terms[0].clone().set(
        "fee",
        policy
            .set("scope", Json::str(scope))
            .set("tiers", Json::array(vec![tier])),
    );
    doc.set("account", account.set("listings", Json::array(terms)))
}

fn level(price: &str, qty: &str) -> Json {
    Json::object()
        .set("price", Json::str(price))
        .set("qty", Json::str(qty))
}

fn book(t: i64, seq: i64, bids: &[&str], asks: &[&str]) -> Json {
    let side = |prices: &[&str]| Json::array(prices.iter().map(|p| level(p, "1")).collect());
    Json::object()
        .set("type", Json::str("BOOK"))
        .set("venue", Json::str("local-17"))
        .set("listing", Json::str("i-17"))
        .set("alias", Json::str("feed-7"))
        .set("occurrence", Json::str(format!("depth-{seq}")))
        .set("generation", Json::int(1))
        .set("sequence", Json::int(seq))
        .set("occurred_ns", Json::int(t))
        .set("received_ns", Json::int(t))
        .set("visible_ns", Json::int(t))
        .set("bids", side(bids))
        .set("asks", side(asks))
}

fn buy(t: i64, id: &str, qty: &str, limit: &str) -> Json {
    Json::object()
        .set("type", Json::str("IOC"))
        .set("id", Json::str(id))
        .set("strategy", Json::str("alpha"))
        .set("listing", Json::str("i-17"))
        .set("side", Json::str("BUY"))
        .set("at_ns", Json::int(t))
        .set("delay_ns", Json::int(0))
        .set("qty", Json::str(qty))
        .set("limit", Json::str(limit))
}

fn clock(t: i64) -> Json {
    Json::object()
        .set("type", Json::str("CLOCK"))
        .set("at_ns", Json::int(t))
}

fn cut(doc: &Json, n: usize) -> Json {
    match_session(doc, Digest::of_json(doc), n, None).unwrap()
}

fn resume(doc: &Json, prior: &Json, n: usize) -> Json {
    let image = Json::parse(&prior.canonical_string()).unwrap();
    let restored = match_session(
        doc,
        Digest::of_json(doc),
        n,
        Some((&image, Digest::of_json(prior))),
    )
    .unwrap();
    assert_eq!(restored, cut(doc, n));
    restored
}

fn order<'a>(report: &'a Json, id: &str, status: &str, filled: &str) -> &'a Json {
    let row = rows(report, "orders")
        .iter()
        .find(|o| o.str_field("id").unwrap() == id)
        .unwrap();
    assert_eq!(row.str_field("status").unwrap(), status, "{id}");
    assert_eq!(row.str_field("filled").unwrap(), filled, "{id}");
    row
}

fn balance(report: &Json, owner: &str, asset: &str, free: &str, reserved: &str) {
    let ledger = DomainLedger::from_state_json(report.get("ledger").unwrap()).unwrap();
    ledger.check_invariants().unwrap();
    assert!(!ledger.has_settlement_due());
    let book = ledger.strategy(&StrategyId::new(owner).unwrap()).unwrap();
    let b = book.assets.balance(&AssetId::new(asset).unwrap());
    assert_eq!(b.free, Cash::parse(free).unwrap(), "{owner} {asset} free");
    assert_eq!(
        b.reserved,
        Cash::parse(reserved).unwrap(),
        "{owner} {asset} reserved"
    );
}

fn fee_paid(report: &Json, expected: &str) {
    let ledger = DomainLedger::from_state_json(report.get("ledger").unwrap()).unwrap();
    let alpha = ledger.strategy(&StrategyId::new("alpha").unwrap()).unwrap();
    assert_eq!(alpha.fees_paid, Cash::parse(expected).unwrap());
}

#[test]
fn three_fills_one_unfilled_unit_and_one_delivery_per_execution() {
    let delayed = buy(T, "sweep", "4", "52").set("delay_ns", Json::int(5));
    let events = vec![
        book(T, 1, &["49"], &["50", "51", "52", "53"]),
        delayed.clone(),
        delayed,
        clock(T + 5),
        buy(T + 6, "other", "1", "52").set("strategy", Json::str("beta")),
        book(T + 7, 2, &["49"], &["50", "51", "52", "53"]),
        buy(T + 7, "unchanged", "1", "52").set("strategy", Json::str("beta")),
        clock(DUE - 1),
        clock(DUE),
    ];
    // Four whole shares permit at most four fills with exact principal.
    // Twelve maker bps give 0.2496, plus three rounding atoms per FILL policy.
    // The three actual taker principals are 50, 51 and 52 at ten bps.
    for (scope, fixed, minimum, held, available, charges, payable, free, total) in [
        (
            "ORDER",
            "0.03",
            "0",
            "208.2796",
            "41.7204",
            ["0.08", "0.051", "0.052"],
            "153.183",
            "96.817",
            "0.183",
        ),
        (
            "FILL",
            "0.03",
            "0",
            "208.36960003",
            "41.63039997",
            ["0.08", "0.081", "0.082"],
            "153.243",
            "96.757",
            "0.243",
        ),
        (
            "ORDER",
            "0",
            "0.2",
            "208.2496",
            "41.7504",
            ["0.2", "0", "0"],
            "153.2",
            "96.8",
            "0.2",
        ),
        (
            "FILL",
            "0",
            "0.2",
            "209.04960003",
            "40.95039997",
            ["0.2", "0.2", "0.2"],
            "153.6",
            "96.4",
            "0.6",
        ),
    ] {
        let mut deliveries = BTreeSet::new();
        for mode in ["PAPER", "BACKTEST"] {
            let doc = fees(session(mode, events.clone()), scope, fixed, minimum);
            let held_once = cut(&doc, 3);
            assert_eq!(rows(&held_once, "orders").len(), 1);
            let queued = order(&held_once, "sweep", "QUEUED", "0");
            assert_eq!(queued.str_field("reserved").unwrap(), held);
            assert!(rows(&held_once, "fills").is_empty());
            balance(&held_once, "alpha", "USD", available, held);

            let arrival = resume(&doc, &held_once, 4);
            let partial = order(&arrival, "sweep", "PARTIAL", "3");
            assert_eq!(partial.get("execution"), Some(&Json::Null));
            let ids = rows(partial, "executions");
            let fills = rows(&arrival, "fills");
            let pending = rows(&arrival, "pending");
            assert_eq!((ids.len(), fills.len(), pending.len()), (3, 3, 3));
            let mut trades = BTreeSet::new();
            for (i, price) in ["50", "51", "52"].into_iter().enumerate() {
                let fill = &fills[i];
                assert_eq!(fill.str_field("order").unwrap(), "sweep");
                assert!(trades.insert(fill.str_field("trade").unwrap()));
                let delivery = fill.str_field("delivery").unwrap();
                assert!(deliveries.insert(delivery.to_owned()));
                assert_eq!(ids[i].as_str(), Some(delivery));
                assert_eq!(fill.str_field("price").unwrap(), price);
                assert_eq!(fill.str_field("qty").unwrap(), "1");
                assert_eq!(fill.str_field("fee").unwrap(), charges[i]);
                assert_eq!(fill.int_field("traded_ns").unwrap(), T + 5);
                assert_eq!(fill.int_field("value_ns").unwrap(), DUE);
                let obligation = &pending[i];
                assert_eq!(obligation.str_field("id").unwrap(), delivery);
                assert_eq!(obligation.str_field("pay").unwrap(), "USD");
                assert_eq!(obligation.str_field("receive").unwrap(), "AAPL");
                assert_eq!(obligation.str_field("receivable").unwrap(), "1");
                assert_eq!(obligation.str_field("quote_fee").unwrap(), charges[i]);
                assert_eq!(obligation.int_field("value_ns").unwrap(), DUE);
            }
            let before = resume(&doc, &arrival, 8);
            for name in ["other", "unchanged"] {
                order(&before, name, "ZERO", "0");
            }
            assert_eq!(rows(&before, "fills"), fills);
            assert_eq!(rows(&before, "pending"), pending);
            balance(&before, "alpha", "USD", free, payable);
            balance(&before, "alpha", "AAPL", "0", "0");
            balance(&before, "beta", "USD", "150", "0");
            fee_paid(&before, "0");

            let settled = resume(&doc, &before, 9);
            assert_eq!(settled.str_field("status").unwrap(), "COMPLETE");
            assert!(rows(&settled, "pending").is_empty());
            balance(&settled, "alpha", "USD", free, "0");
            balance(&settled, "alpha", "AAPL", "3", "0");
            balance(&settled, "beta", "AAPL", "0", "0");
            fee_paid(&settled, total);
            assert_eq!(resume(&doc, &settled, 9), settled);
        }
    }
}

#[test]
fn multi_bid_exit_posts_fifo_sale_effects_only_on_the_second_value_date() {
    let events = vec![
        book(T, 1, &["49"], &["50", "51", "52"]),
        buy(T, "entry", "3", "52"),
        clock(DUE),
        book(SALE, 2, &["57", "56", "55"], &["58"]),
        buy(SALE, "exit", "3", "55").set("side", Json::str("SELL")),
        clock(FINAL - 1),
        clock(FINAL),
    ];
    let doc = session("BACKTEST", events);
    let bought = cut(&doc, 3);
    balance(&bought, "alpha", "USD", "96.847", "0");
    balance(&bought, "alpha", "AAPL", "3", "0");
    let pending = resume(&doc, &bought, 6);
    let exit = order(&pending, "exit", "FILLED", "3");
    let ids = rows(exit, "executions");
    assert_eq!(ids.len(), 3);
    assert_eq!(rows(&pending, "pending").len(), 3);
    assert!(rows(&pending, "sales").is_empty());
    balance(&pending, "alpha", "USD", "96.847", "0");
    balance(&pending, "alpha", "AAPL", "0", "3");
    fee_paid(&pending, "0.153");

    let done = resume(&doc, &pending, 7);
    assert!(rows(&done, "pending").is_empty());
    assert_eq!(rows(&done, "sales").len(), 3);
    for (i, (net, cost, entry_fee, pnl)) in [
        ("56.943", "50", "0.05", "6.943"),
        ("55.944", "51", "0.051", "4.944"),
        ("54.945", "52", "0.052", "2.945"),
    ]
    .into_iter()
    .enumerate()
    {
        let due = &rows(&pending, "pending")[i];
        assert_eq!(due.get("id"), Some(&ids[i]));
        assert_eq!(due.str_field("receivable").unwrap(), net);
        assert_eq!(due.int_field("value_ns").unwrap(), FINAL);
        let sale = rows(&done, "sales")
            .iter()
            .find(|s| s.get("id") == Some(&ids[i]))
            .unwrap();
        assert_eq!(sale.str_field("cost_basis").unwrap(), cost);
        assert_eq!(sale.str_field("realized_entry_fee").unwrap(), entry_fee);
        assert_eq!(sale.str_field("realized_pnl").unwrap(), pnl);
    }
    balance(&done, "alpha", "AAPL", "0", "0");
    balance(&done, "alpha", "USD", "264.679", "0");
    fee_paid(&done, "0.321");
}

#[test]
fn the_eighth_level_is_executable_and_a_limit_preserves_deeper_liquidity() {
    let depth = book(
        T,
        1,
        &["19"],
        &["20", "21", "22", "23", "24", "25", "26", "27"],
    );
    let all = session(
        "PAPER",
        vec![depth.clone(), buy(T, "all", "8", "27"), clock(DUE)],
    );
    let state = cut(&all, 3);
    assert_eq!(
        rows(order(&state, "all", "FILLED", "8"), "executions").len(),
        8
    );
    balance(&state, "alpha", "USD", "61.812", "0");
    balance(&state, "alpha", "AAPL", "8", "0");

    let divided = session(
        "PAPER",
        vec![
            depth,
            buy(T, "first", "8", "26"),
            buy(T, "last", "1", "27").set("strategy", Json::str("beta")),
            clock(DUE),
        ],
    );
    let other = resume(&divided, &cut(&divided, 2), 4);
    order(&other, "first", "PARTIAL", "7");
    let last = order(&other, "last", "FILLED", "1");
    let fills = rows(&other, "fills");
    assert_eq!(fills.len(), 8);
    assert_eq!(fills[7].str_field("price").unwrap(), "27");
    assert_eq!(last.get("execution"), fills[7].get("delivery"));
    assert_eq!(
        rows(last, "executions"),
        &[fills[7].get("delivery").unwrap().clone()]
    );
    balance(&other, "beta", "USD", "122.973", "0");
}

#[test]
fn reject_invalid_deep_levels_and_conflicting_orders_without_changing_top_ioc() {
    let full = book(T, 1, &["49", "48"], &["50", "51"]);
    let single = book(T, 1, &["49"], &["50"]);
    let request = buy(T, "one", "1", "50");
    let legacy =
        session("PAPER", vec![single, request.clone()]).set("model", Json::str("top-ioc/1"));
    let state = cut(&legacy, 2);
    assert_eq!(rows(&state, "fills")[0].str_field("trade").unwrap(), "one");
    assert!(rows(&state, "fills")[0].get("order").is_none());
    assert!(rows(&state, "orders")[0].get("executions").is_none());
    let multi = session("PAPER", vec![full.clone(), request.clone()]);
    cut(&multi, 2);
    let mut invalid = vec![
        multi.clone().set("model", Json::str("top-ioc/1")),
        session(
            "PAPER",
            vec![
                full.clone(),
                request.clone(),
                request.set("limit", Json::str("51")),
            ],
        ),
    ];
    for (side, top, bad_price, bad_qty) in [
        ("asks", "50", "51.001", "51"),
        ("bids", "49", "48.001", "48"),
    ] {
        for bad in [
            level(bad_price, "1"),
            level(bad_qty, "0.5"),
            level(top, "1"),
        ] {
            let malformed = full
                .clone()
                .set(side, Json::array(vec![level(top, "1"), bad]));
            invalid.push(session("PAPER", vec![malformed]));
        }
    }
    for doc in invalid {
        assert!(match_session(
            &doc,
            Digest::of_json(&doc),
            rows(&doc, "events").len(),
            None
        )
        .is_err());
    }
}

#[test]
fn a_resealed_duplicate_trade_or_permuted_execution_list_cannot_resume() {
    let doc = session(
        "PAPER",
        vec![
            book(T, 1, &["49"], &["50", "51", "52"]),
            buy(T, "single-intent", "4", "52"),
            clock(DUE),
        ],
    );
    let prior = cut(&doc, 2);
    let mut fills = rows(&prior, "fills").to_vec();
    fills[1] = fills[1]
        .clone()
        .set("trade", fills[0].get("trade").unwrap().clone());
    let original = &rows(&prior, "orders")[0];
    let mut ids = rows(original, "executions").to_vec();
    ids.swap(0, 1);
    let changed = original.clone().set("executions", Json::array(ids));
    for forged in [
        prior.clone().set("fills", Json::array(fills)),
        prior.clone().set("orders", Json::array(vec![changed])),
        prior.clone().set(
            "pending",
            Json::array(rows(&prior, "pending")[..2].to_vec()),
        ),
    ] {
        assert!(match_session(
            &doc,
            Digest::of_json(&doc),
            3,
            Some((&forged, Digest::of_json(&forged)))
        )
        .is_err());
    }
}

#[test]
fn a_single_share_can_spend_the_exact_minimum_instead_of_eight_minima() {
    let first = buy(T, "one", "1", "50").set("delay_ns", Json::int(5));
    let doc = fees(
        session(
            "PAPER",
            vec![
                book(T, 1, &["49"], &["50", "51"]),
                first,
                clock(T + 5),
                clock(DUE),
            ],
        ),
        "FILL",
        "0",
        "0.2",
    );
    let adjust = |a: &str, b: &str| {
        let account = doc.get("account").unwrap().clone();
        let entries = rows(&account, "allocations");
        let allocations = Json::array(vec![
            entries[0].clone().set("amount", Json::str(a)),
            entries[1].clone().set("amount", Json::str(b)),
        ]);
        doc.clone()
            .set("account", account.set("allocations", allocations))
    };
    let enough = adjust("50.2", "349.8");
    let admitted = cut(&enough, 2);
    let queued = order(&admitted, "one", "QUEUED", "0");
    let fees = queued.get("fee_order").unwrap();
    assert_eq!(fees.int_field("max_fills").unwrap(), 1);
    assert_eq!(fees.str_field("notional_cap").unwrap(), "50");
    balance(&admitted, "alpha", "USD", "0", "50.2");
    let done = resume(&enough, &admitted, 4);
    balance(&done, "alpha", "USD", "0", "0");
    balance(&done, "alpha", "AAPL", "1", "0");
    fee_paid(&done, "0.2");
    let insufficient = cut(&adjust("50.19999999", "349.80000001"), 4);
    order(&insufficient, "one", "INSUFFICIENT", "0");
    assert!(rows(&insufficient, "fills").is_empty());
    balance(&insufficient, "beta", "USD", "349.80000001", "0");
}

#[test]
fn a_whole_match_must_fit_the_delivery_evidence_limit() {
    // Exercise the Core event limit with immediate FX settlement, independently
    // of the smaller byte limits on a serialized CLI report.
    let prices = [
        "0.02", "0.03", "0.04", "0.05", "0.06", "0.07", "0.08", "0.09",
    ];
    let mut events = Vec::new();
    for seq in 1..=512 {
        let asks = prices.iter().map(|p| level(p, &seq.to_string())).collect();
        events.push(book(T, seq, &["0.01"], &prices).set("asks", Json::array(asks)));
        events.push(buy(T, &format!("ioc-{seq}"), "8", "0.09"));
    }
    let original = session("PAPER", vec![]);
    let account = original.get("account").unwrap().clone();
    let fx = rows(&account, "listings")[0]
        .clone()
        .set("base", Json::str("EUR"))
        .set("model", Json::str("cash-fx/1"))
        .set("days", Json::int(0));
    let base = original.set("account", account.set("listings", Json::array(vec![fx])));
    let too_many = base.clone().set("events", Json::array(events.clone()));
    assert!(matches!(
        match_session(&too_many, Digest::of_json(&too_many), 1024, None),
        Err(myrmeon_core::EconError::Unsupported(
            "delivery evidence capacity"
        ))
    ));
    events[1023] = buy(T, "ioc-512", "7", "0.09");
    let valid = base.set("events", Json::array(events));
    let done = cut(&valid, 1024);
    assert_eq!(rows(&done, "fills").len(), 4095);
    balance(&done, "alpha", "EUR", "4095", "0");
    assert!(rows(&done, "pending").is_empty());
}
