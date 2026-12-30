//! Synthetic top-of-book competition and covered delivery at resumable event cuts.
use myrmeon_core::delivery::match_session;
use myrmeon_core::ids::AssetId;
use myrmeon_core::ledger::DomainLedger;
use myrmeon_core::{Cash, Digest, Json, StrategyId};

#[cfg(feature = "local-covered-journal")]
#[path = "covered_matching/dated.rs"]
mod dated;

#[cfg(not(feature = "local-covered-journal"))]
#[test]
fn ordinary_reader_rejects_experimental_delivery_rows() {
    assert!(myrmeon_core::event::DomainEventType::parse("LOCAL_COVERED_TRANSITION_V1").is_err());
}

const T: i64 = 1_772_809_200_000_000_000;
const DUE: i64 = 1_773_147_600_000_000_000;
const SELL: i64 = 1_773_151_200_000_000_000;
const FINAL: i64 = 1_773_234_000_000_000_000;
const HALT: i64 = 1_773_153_000_000_000_000;
const RESUME: i64 = 1_773_154_800_000_000_000;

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
        .set("account", account)
        .set(
            "source",
            Json::object()
                .set("alias", Json::str("feed-7"))
                .set("scope", Json::str("local:simulation"))
                .set("generation", Json::int(1)),
        )
        .set("model", Json::str("top-ioc/1"))
        .set("events", Json::array(events))
}

fn level(price: &str, qty: &str) -> Json {
    Json::object()
        .set("price", Json::str(price))
        .set("qty", Json::str(qty))
}

fn book(at: i64, listing: &str, sequence: i64, size: &str) -> Json {
    Json::object()
        .set("type", Json::str("BOOK"))
        .set("venue", Json::str("local-17"))
        .set("listing", Json::str(listing))
        .set("alias", Json::str("feed-7"))
        .set("occurrence", Json::str(format!("{listing}-{sequence}")))
        .set("generation", Json::int(1))
        .set("sequence", Json::int(sequence))
        .set("occurred_ns", Json::int(at))
        .set("received_ns", Json::int(at))
        .set("visible_ns", Json::int(at))
        .set("bids", Json::array(vec![level("49", size)]))
        .set("asks", Json::array(vec![level("50", size)]))
}

fn buy(at: i64, id: &str, strategy: &str, qty: &str, delay: i64) -> Json {
    Json::object()
        .set("type", Json::str("IOC"))
        .set("at_ns", Json::int(at))
        .set("id", Json::str(id))
        .set("strategy", Json::str(strategy))
        .set("listing", Json::str("i-17"))
        .set("side", Json::str("BUY"))
        .set("qty", Json::str(qty))
        .set("limit", Json::str("50"))
        .set("delay_ns", Json::int(delay))
}

fn sell(at: i64, id: &str, qty: &str, delay: i64) -> Json {
    buy(at, id, "alpha", qty, delay)
        .set("side", Json::str("SELL"))
        .set("limit", Json::str("49"))
}

fn cancel(at: i64, id: &str) -> Json {
    Json::object()
        .set("type", Json::str("CANCEL"))
        .set("at_ns", Json::int(at))
        .set("id", Json::str(id))
        .set("strategy", Json::str("alpha"))
}

fn clock(at: i64) -> Json {
    Json::object()
        .set("type", Json::str("CLOCK"))
        .set("at_ns", Json::int(at))
}

fn rows<'a>(doc: &'a Json, key: &str) -> &'a [Json] {
    doc.get(key).unwrap().as_array().unwrap()
}

fn cut(input: &Json, through: usize) -> Json {
    let state = match_session(input, Digest::of_json(input), through, None).unwrap();
    assert_eq!(state.int_field("through").unwrap(), through as i64);
    state
}

fn order(state: &Json, id: &str, strategy: &str, status: &str, filled: &str) {
    let mut found = rows(state, "orders")
        .iter()
        .filter(|o| o.str_field("id").unwrap() == id);
    let o = found.next().unwrap_or_else(|| panic!("missing order {id}"));
    assert!(found.next().is_none(), "duplicate order {id}");
    assert_eq!(o.str_field("strategy").unwrap(), strategy);
    assert_eq!(o.str_field("status").unwrap(), status, "{id}");
    assert_eq!(o.str_field("filled").unwrap(), filled, "{id}");
}

fn balance(state: &Json, strategy: &str, asset: &str, free: &str, reserved: &str) {
    let ledger = DomainLedger::from_state_json(state.get("ledger").unwrap()).unwrap();
    ledger.check_invariants().unwrap();
    assert!(!ledger.has_settlement_due());
    let owner = ledger
        .strategy(&StrategyId::new(strategy).unwrap())
        .unwrap();
    let b = owner.assets.balance(&AssetId::new(asset).unwrap());
    assert_eq!(
        b.free,
        Cash::parse(free).unwrap(),
        "{strategy} {asset} free"
    );
    assert_eq!(
        b.reserved,
        Cash::parse(reserved).unwrap(),
        "{strategy} {asset} reserved"
    );
}

#[path = "covered_matching/turnover.rs"]
mod turnover;

#[test]
fn volume_tier_is_bound_at_admission_across_a_queued_restart() {
    let events = vec![
        book(T, "i-17", 1, "3"),
        buy(T + 1, "slow", "alpha", "1", 5),
        buy(T + 2, "first", "beta", "1", 0),
        buy(T + 3, "next", "alpha", "1", 0),
        clock(T + 6),
        clock(DUE),
    ];
    for model in ["top-ioc/1", "levels-ioc/1", "reported-ioc/1"] {
        for mode in ["PAPER", "BACKTEST"] {
            let raw = session(mode, events.clone());
            let account = turnover::tiered(raw.get("account").unwrap());
            let input = raw.set("account", account).set("model", Json::str(model));
            let pin = Digest::of_json(&input);
            let prefix = cut(&input, 3);
            order(&prefix, "slow", "alpha", "QUEUED", "0");
            balance(&prefix, "alpha", "USD", "199.95", "50.05");
            let resume = |before: &Json| {
                match_session(&input, pin, events.len(), Some((before, Digest::of_json(before))))
            };
            let final_state = resume(&prefix).unwrap();
            assert_eq!(final_state, cut(&input, events.len()));
            assert!(resume(&prefix.clone().set("fee_turnover", Json::Null)).is_err());

            // The second admission sees the sibling's execution even before
            // delivery. The slow order keeps its pre-crossing fee and hold.
            for (id, basis) in [("first", "0"), ("next", "50"), ("slow", "0")] {
                let row = rows(&final_state, "orders").iter()
                    .find(|row| row.str_field("id").unwrap() == id).unwrap();
                let tier = row.get("fee_tier").unwrap();
                assert_eq!(tier.str_field("basis").unwrap(), "local-listing-turnover/1");
                assert_eq!(tier.str_field("volume").unwrap(), basis);
                assert_eq!(tier.str_field("threshold").unwrap(), basis);
            }
            let key = if model == "reported-ioc/1" { "expected_fee" } else { "fee" };
            let charges: Vec<_> = rows(&final_state, "fills").iter()
                .map(|row| row.str_field(key).unwrap()).collect();
            assert_eq!(charges, ["0.05", "0.01", "0.05"]);
            if model == "reported-ioc/1" {
                assert_eq!(final_state.str_field("status").unwrap(), "PENDING");
                balance(&final_state, "alpha", "USD", "149.94", "0.06");
                balance(&final_state, "beta", "USD", "99.95", "0.05");
            } else {
                assert_eq!(final_state.str_field("status").unwrap(), "COMPLETE");
                balance(&final_state, "alpha", "USD", "149.94", "0");
                balance(&final_state, "beta", "USD", "99.95", "0");
            }
        }
    }
}

#[test]
fn earlier_arrival_wins_shared_depth_and_only_positive_size_delta_replenishes_it() {
    let events = vec![
        book(T, "i-17", 1, "1"),
        book(T, "i-42", 1, "3"),
        buy(T, "slow", "alpha", "2", 100).set("limit", Json::str("60")),
        buy(T + 1, "blocked", "alpha", "3", 0).set("listing", Json::str("i-42")),
        buy(T + 2, "fast", "beta", "1", 10),
        clock(T + 12),
        book(T + 20, "i-17", 2, "1"),
        buy(T + 21, "unchanged", "beta", "1", 0),
        book(T + 30, "i-17", 3, "2"),
        clock(T + 100),
        buy(T + 100, "released", "alpha", "3", 0).set("listing", Json::str("i-42")),
        clock(DUE - 1),
        clock(DUE),
    ];
    let mut results = vec![];
    for mode in ["PAPER", "BACKTEST"] {
        let input = session(mode, events.clone());
        let held = cut(&input, 4);
        order(&held, "slow", "alpha", "QUEUED", "0");
        order(&held, "blocked", "alpha", "INSUFFICIENT", "0");
        // Two units at the limit, plus the larger of maker and taker rates.
        balance(&held, "alpha", "USD", "129.856", "120.144");
        assert!(rows(&held, "pending").is_empty());

        let partial = cut(&input, 10);
        order(&partial, "fast", "beta", "FILLED", "1");
        order(&partial, "unchanged", "beta", "ZERO", "0");
        order(&partial, "slow", "alpha", "PARTIAL", "1");
        let fills = rows(&partial, "fills");
        assert_eq!(fills.len(), 2);
        for (f, id, seq, ns) in [
            (&fills[0], "fast", 1, T + 12),
            (&fills[1], "slow", 3, T + 100),
        ] {
            assert_eq!(f.str_field("trade").unwrap(), id);
            assert_eq!(f.int_field("traded_ns").unwrap(), ns);
            assert_eq!(f.int_field("source_sequence").unwrap(), seq);
            assert_eq!(f.str_field("fee").unwrap(), "0.05");
            assert_eq!(f.int_field("value_ns").unwrap(), DUE);
        }
        balance(&partial, "alpha", "USD", "199.95", "50.05");
        balance(&partial, "beta", "USD", "99.95", "50.05");

        let before = cut(&input, 12);
        order(&before, "released", "alpha", "FILLED", "3");
        balance(&before, "alpha", "USD", "49.8", "200.2");
        balance(&before, "alpha", "AAPL", "0", "0");
        assert_eq!(rows(&before, "pending").len(), 3);

        let done = cut(&input, events.len());
        assert!(rows(&done, "pending").is_empty());
        balance(&done, "alpha", "USD", "49.8", "0");
        balance(&done, "alpha", "AAPL", "1", "0");
        balance(&done, "alpha", "SPY", "3", "0");
        balance(&done, "beta", "AAPL", "1", "0");
        balance(&done, "beta", "USD", "99.95", "0");
        // Native trade identities include mode. Compare economic order fields.
        results.push(
            rows(&done, "orders")
                .iter()
                .map(|o| {
                    ["id", "strategy", "status", "filled"]
                        .map(|field| o.str_field(field).unwrap().to_owned())
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(results[0], results[1]);
}

#[test]
fn tied_arrivals_use_admission_order_before_new_input_at_the_same_instant() {
    let input = session(
        "PAPER",
        vec![
            book(T, "i-17", 1, "1"),
            buy(T, "z", "beta", "1", 10),
            buy(T + 1, "a", "alpha", "1", 9),
            // This new snapshot cannot increase the quantity available to either arrival.
            book(T + 10, "i-17", 2, "2"),
            buy(T + 10, "miss", "alpha", "1", 0).set("limit", Json::str("49")),
            buy(T + 10, "cross", "alpha", "1", 0),
        ],
    );
    let state = cut(&input, 6);
    order(&state, "z", "beta", "FILLED", "1");
    order(&state, "a", "alpha", "ZERO", "0");
    order(&state, "miss", "alpha", "ZERO", "0");
    order(&state, "cross", "alpha", "FILLED", "1");
    balance(&state, "alpha", "USD", "199.95", "50.05");
}

#[test]
fn duplicate_sell_and_cancel_preserve_inventory_across_cold_cuts_and_value_dates() {
    let queued = sell(SELL, "exit", "2", 20);
    let revoke = cancel(SELL + 10, "exit");
    let events = vec![
        book(T, "i-17", 1, "2"),
        buy(T, "entry", "alpha", "2", 0),
        sell(T, "early", "1", 0),
        clock(DUE),
        book(SELL, "i-17", 2, "2"),
        queued.clone(),
        queued,
        sell(SELL + 1, "double", "1", 0),
        revoke.clone(),
        revoke,
        sell(SELL + 11, "replacement", "1", 0),
        clock(SELL + 20),
        clock(FINAL),
    ];
    let input = session("BACKTEST", events.clone());
    let pin = Digest::of_json(&input);
    let mut state = cut(&input, 8);
    order(&state, "early", "alpha", "INSUFFICIENT", "0");
    order(&state, "double", "alpha", "INSUFFICIENT", "0");
    order(&state, "exit", "alpha", "QUEUED", "0");
    balance(&state, "alpha", "AAPL", "0", "2");
    for through in [10, 12, events.len()] {
        let checkpoint = Json::parse(&state.canonical_string()).unwrap();
        state = match_session(
            &input,
            pin,
            through,
            Some((&checkpoint, Digest::of_json(&state))),
        )
        .unwrap();
        assert_eq!(state, cut(&input, through));
        order(&state, "exit", "alpha", "CANCELLED", "0");
        match through {
            10 => balance(&state, "alpha", "AAPL", "2", "0"),
            12 => {
                order(&state, "replacement", "alpha", "FILLED", "1");
                balance(&state, "alpha", "AAPL", "1", "1");
                balance(&state, "alpha", "USD", "149.9", "0");
                assert_eq!(rows(&state, "pending").len(), 1);
            }
            _ => {
                balance(&state, "alpha", "AAPL", "1", "0");
                balance(&state, "alpha", "USD", "198.851", "0");
                assert!(rows(&state, "pending").is_empty());
            }
        }
    }
}

#[test]
fn stale_depth_and_a_halt_expire_in_flight_orders_even_if_fresh_depth_returns() {
    let events = vec![
        buy(T, "missing", "alpha", "1", 0),
        book(T, "i-17", 1, "1"),
        buy(T, "stale", "alpha", "1", 1001),
        clock(T + 1001),
        buy(T + 1001, "late", "beta", "1", 0),
        book(HALT - 1, "i-17", 2, "1"),
        buy(HALT - 1, "halted", "alpha", "1", 1),
        buy(HALT - 1, "spanning", "beta", "1", RESUME - HALT + 3),
        clock(HALT),
        book(RESUME + 1, "i-17", 3, "1"),
        clock(RESUME + 2),
        buy(RESUME + 2, "fresh", "alpha", "1", 0),
    ];
    let input = session("PAPER", events);
    let state = cut(&input, 11);
    for (id, strategy) in [
        ("missing", "alpha"),
        ("stale", "alpha"),
        ("late", "beta"),
        ("halted", "alpha"),
        ("spanning", "beta"),
    ] {
        order(&state, id, strategy, "INELIGIBLE", "0");
    }
    balance(&state, "alpha", "USD", "250", "0");
    balance(&state, "beta", "USD", "150", "0");
    order(&cut(&input, 12), "fresh", "alpha", "FILLED", "1");
}

#[test]
fn authenticating_the_snapshot_alone_does_not_prove_an_exact_prefix() {
    let events = vec![
        book(T, "i-17", 1, "1"),
        buy(T, "wait", "alpha", "1", 10),
        clock(T + 10),
    ];
    let input = session("PAPER", events.clone());
    let pin = Digest::of_json(&input);
    let prior = cut(&input, 2);
    let digest = Digest::of_json(&prior);
    assert_eq!(prior.int_field("as_of_ns").unwrap(), T);
    assert!(match_session(&input, digest, 3, None).is_err());
    assert!(match_session(&input, pin, 3, Some((&prior, pin))).is_err());
    assert!(match_session(&input, pin, 1, Some((&prior, digest))).is_err());
    assert!(match_session(&input, pin, 4, None).is_err());
    for forged in [
        prior.clone().set("through", Json::int(1)),
        prior.clone().set("orders", Json::array(vec![])),
        prior
            .clone()
            .set("ledger", cut(&input, 1).get("ledger").unwrap().clone()),
    ] {
        assert!(match_session(&input, pin, 3, Some((&forged, Digest::of_json(&forged)))).is_err());
    }
    // A changed future suffix has identical economic state at this cut.
    let mut changed = events;
    changed[2] = clock(T + 11);
    let other = session("PAPER", changed);
    cut(&other, 3);
    assert!(match_session(&other, Digest::of_json(&other), 3, Some((&prior, digest))).is_err());
}

#[test]
fn reject_order_conflicts_foreign_cancellation_and_invalid_market_evidence() {
    let first = book(T, "i-17", 1, "1");
    let queued = buy(T, "wait", "alpha", "1", 10);
    let next = book(T + 1, "i-17", 2, "1");
    for bad in [
        queued.clone().set("limit", Json::str("51")),
        queued.clone().set("strategy", Json::str("beta")),
        cancel(T + 1, "wait").set("strategy", Json::str("beta")),
        buy(T + 1, "fraction", "alpha", "0.5", 0),
        buy(T + 1, "delay", "beta", "1", -1),
        next.clone().set("venue", Json::str("other")),
        next.clone().set("alias", Json::str("other")),
        next.clone().set("generation", Json::int(2)),
        next.clone().set("occurrence", Json::str("i-17-1")),
        next.clone().set("sequence", Json::int(3)),
        next.clone().set("received_ns", Json::int(T + 2)),
        next.clone()
            .set("asks", Json::array(vec![level("50.00", "1")])),
        next.clone().set(
            "asks",
            Json::array(vec![level("50", "1"), level("51", "1")]),
        ),
        next.set("bids", Json::array(vec![level("51", "1")])),
        clock(T - 1),
    ] {
        let input = session("PAPER", vec![first.clone(), queued.clone(), bad.clone()]);
        assert!(
            match_session(&input, Digest::of_json(&input), 3, None).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn identical_price_and_quantity_can_restart_only_after_a_real_session_boundary() {
    let t = HALT - 2000;
    let s = session(
        "PAPER",
        vec![
            book(t, "i-17", 1, "1"),
            buy(t, "before", "alpha", "1", 0),
            book(t + 1500, "i-17", 2, "1"),
            buy(t + 1500, "aged", "beta", "1", 0),
            clock(HALT),
            book(RESUME, "i-17", 3, "1"),
            buy(RESUME, "after", "beta", "1", 0),
        ],
    );
    let old = cut(&s, 5);
    order(&old, "aged", "beta", "ZERO", "0");
    let restored = match_session(
        &s,
        Digest::of_json(&s),
        7,
        Some((&old, Digest::of_json(&old))),
    )
    .unwrap();
    assert_eq!(restored, cut(&s, 7));
    order(&restored, "before", "alpha", "FILLED", "1");
    order(&restored, "after", "beta", "FILLED", "1");
    assert_eq!(restored.str_field("status").unwrap(), "PENDING");
    assert_eq!(rows(&restored, "fills").len(), 2);
}

#[test]
fn delayed_price_improvement_uses_the_submission_schedule_and_only_one_hold() {
    let mut s = session(
        "BACKTEST",
        vec![
            book(T, "i-17", 1, "1"),
            buy(T, "q", "alpha", "2", 10).set("limit", Json::str("60")),
            clock(T + 10),
        ],
    );
    let c = s.get("account").unwrap().clone();
    let term = rows(&c, "listings")[0].clone();
    let fee = term
        .get("fee")
        .unwrap()
        .clone()
        .set("until_ns", Json::int(T + 5));
    s = s.set(
        "account",
        c.set("listings", Json::array(vec![term.set("fee", fee)])),
    );
    let h = cut(&s, 2);
    balance(&h, "alpha", "USD", "129.856", "120.144");
    assert_eq!(
        h.get("portfolio").unwrap().str_field("total").unwrap(),
        "400"
    );
    let state = match_session(&s, Digest::of_json(&s), 3, Some((&h, Digest::of_json(&h)))).unwrap();
    order(&state, "q", "alpha", "PARTIAL", "1");
    balance(&state, "alpha", "USD", "199.95", "50.05");
    assert_eq!(rows(&state, "fills")[0].str_field("fee").unwrap(), "0.05");
    assert_eq!(
        state.get("portfolio").unwrap().str_field("total").unwrap(),
        "398.95"
    );
}

#[test]
fn sub_atom_notional_is_not_executable_even_when_buy_cover_rounds_up() {
    let mut s = session(
        "PAPER",
        vec![
            book(T, "i-17", 1, "1")
                .set("bids", Json::array(vec![level("0.49", "1")]))
                .set("asks", Json::array(vec![level("0.5", "1")])),
            buy(T, "small", "alpha", "0.00000001", 0).set("limit", Json::str("0.5")),
            buy(T, "enough", "alpha", "0.00000002", 0).set("limit", Json::str("0.5")),
        ],
    );
    let c = s.get("account").unwrap().clone();
    let term = rows(&c, "listings")[0]
        .clone()
        .set("model", Json::str("cash-fx/1"))
        .set("base", Json::str("EUR"))
        .set("days", Json::int(0))
        .set("step", Json::str("0.00000001"));
    s = s.set("account", c.set("listings", Json::array(vec![term])));
    let state = cut(&s, 3);
    order(&state, "small", "alpha", "ZERO", "0");
    order(&state, "enough", "alpha", "FILLED", "0.00000002");
    balance(&state, "alpha", "EUR", "0.00000002", "0");
    assert_eq!(rows(&state, "fills").len(), 1);
}
