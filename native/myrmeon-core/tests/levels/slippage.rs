//! A market impact assumption changes execution, never the displayed tape.
use super::*;

fn model(ticks: i64) -> Json {
    Json::object()
        .set("schema", Json::str("levels-ioc/2"))
        .set("slippage_ticks", Json::int(ticks))
}

#[test]
fn adverse_prices_respect_both_limits_and_deplete_only_displayed_levels() {
    let sell = |id, qty, limit| buy(SALE, id, qty, limit).set("side", Json::str("SELL"));
    let events = vec![
        book(T, 1, &["49"], &["50", "51"]),
        buy(T, "entry", "2", "51"),
        book(T + 1, 2, &["49"], &["50", "51"]),
        buy(T + 1, "duplicate", "1", "50.01"),
        buy(T + 1, "next", "1", "51.01"),
        clock(DUE),
        book(SALE, 3, &["57", "56"], &["58"]),
        sell("exit", "2", "56"),
        sell("left", "1", "55.99"),
        clock(FINAL),
    ];
    let doc = session("PAPER", events).set("model", model(1));
    let bought = cut(&doc, 6);
    order(&bought, "entry", "PARTIAL", "1");
    order(&bought, "duplicate", "ZERO", "0");
    order(&bought, "next", "FILLED", "1");
    balance(&bought, "alpha", "AAPL", "2", "0");
    balance(&bought, "alpha", "USD", "148.87898", "0");

    let done = resume(&doc, &bought, 10);
    order(&done, "exit", "PARTIAL", "1");
    order(&done, "left", "FILLED", "1");
    let fills = rows(&done, "fills");
    assert_eq!(fills.len(), 4);
    for (fill, (shown, actual)) in fills.iter().zip([
        ("50", "50.01"),
        ("51", "51.01"),
        ("57", "56.99"),
        ("56", "55.99"),
    ]) {
        assert_eq!(fill.str_field("displayed_price").unwrap(), shown);
        assert_eq!(fill.str_field("price").unwrap(), actual);
        assert_eq!(fill.int_field("slippage_ticks").unwrap(), 1);
    }
    balance(&done, "alpha", "USD", "261.746", "0");
    balance(&done, "alpha", "AAPL", "0", "0");
    fee_paid(&done, "0.214");
    let mut pnl: Vec<_> = rows(&done, "sales")
        .iter()
        .map(|s| {
            let amount = |k| Cash::parse(s.str_field(k).unwrap()).unwrap();
            amount("realized_pnl")
                .checked_sub(amount("realized_entry_fee"))
                .unwrap()
                .to_canonical()
        })
        .collect();
    pnl.sort();
    assert_eq!(pnl, ["4.873", "6.873"]);
}

#[test]
fn model_parameters_are_explicit_and_cannot_reuse_a_cheaper_prefix() {
    let input = session(
        "BACKTEST",
        vec![book(T, 1, &["49"], &["50"]), buy(T, "buy", "1", "50")],
    );
    let original = cut(&input, 2);
    let zero = input.clone().set("model", model(0));
    let unchanged = cut(&zero, 2);
    assert_eq!(original.get("ledger"), unchanged.get("ledger"));
    assert!(rows(&original, "fills")[0].get("displayed_price").is_none());
    let prior = cut(&zero, 1);
    let worse = input.clone().set("model", model(1));
    assert!(match_session(
        &worse,
        Digest::of_json(&worse),
        2,
        Some((&prior, Digest::of_json(&prior)))
    )
    .is_err());
    let missed = cut(&worse, 2);
    order(&missed, "buy", "ZERO", "0");
    balance(&missed, "alpha", "USD", "250", "0");
    assert!(rows(&missed, "pending").is_empty());
    for bad in [
        Json::str("levels-ioc/2"),
        Json::object().set("schema", Json::str("levels-ioc/2")),
        model(-1),
        model(i64::from(u32::MAX) + 1),
        model(1).set("bonus", Json::int(2)),
    ] {
        let invalid = input.clone().set("model", bad);
        assert!(match_session(&invalid, Digest::of_json(&invalid), 2, None).is_err());
    }
}
