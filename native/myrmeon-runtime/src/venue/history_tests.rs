//! Exercise the same anchored records through the witness reader and SimVenue restart.
use super::*;
use myrmeon_core::ids::{AccountId, AssetId, VenueId};
use myrmeon_core::simulation::FeeSchedule;
use myrmeon_platform::durable::record_digest;

fn chain(rows: Vec<Json>) -> Vec<Record> {
    let mut prev = Digest::ZERO;
    rows.into_iter()
        .enumerate()
        .map(|(i, payload)| {
            let sequence = i as u64 + 1;
            let digest = record_digest(sequence, &prev, &payload);
            let row = Record {
                sequence,
                prev,
                digest,
                payload,
            };
            prev = digest;
            row
        })
        .collect()
}

fn trade(client: &str, order: &str, native: &str) -> Json {
    Json::object()
        .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
        .set("instrument", Json::str("BTCUSDT"))
        .set("client_order_id", Json::str(client))
        .set("venue_order_id", Json::str(order))
        .set("native_trade_id", Json::str(native))
        .set("side", Json::str("BUY"))
        .set("qty", Json::str("1"))
        .set("price", Json::str("101"))
        .set("gross_quote", Json::str("101"))
        .set("fee", Json::str("0"))
        .set("fee_asset", Json::str("USDT"))
        .set("at_ns", Json::int(42))
}

fn end(last: &Json, kind: &str, total: &str) -> Json {
    let mut report = Json::object()
        .set("schema", Json::str("myrmeon-venue-report/1"))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("acct-sim"))
        .set("kind", Json::str(kind))
        .set("provenance", Json::str("sim-venue"))
        .set(
            "time",
            Json::object()
                .set("timeline", Json::str("paper"))
                .set("ticks_ns", Json::int(42)),
        );
    for key in [
        "instrument", "client_order_id", "venue_order_id", "price", "fee", "fee_asset",
    ] {
        report = report.set(key, last.get(key).unwrap().clone());
    }
    if kind == "FILLED" {
        for key in ["native_trade_id", "qty", "gross_quote"] {
            report = report.set(key, last.get(key).unwrap().clone());
        }
    } else {
        report = report
            .set("native_trade_id", Json::Null)
            .set("qty", Json::str(total));
    }
    Json::object()
        .set("kind", Json::str("TERMINAL"))
        .set("product", Json::str("SPOT"))
        .set("cumulative_qty", Json::str(total))
        .set("report", report)
}

fn market(seq: i64) -> Json {
    let levels = |price: &str| {
        Json::array(vec![Json::object()
            .set("price", Json::str(price))
            .set("qty", Json::str("50"))])
    };
    Json::object()
        .set("kind", Json::str("MARKET"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("seq", Json::int(seq))
        .set("bids", levels("100"))
        .set("asks", levels("101"))
}

fn replay(legacy: usize, trades: Vec<Json>, suffix: Vec<(usize, Json)>) -> Result<MarketIndex> {
    let trades = chain(trades);
    let header = Json::object()
        .set("kind", Json::str("BASELINE"))
        .set("model", Json::str(LIQUIDITY_MODEL))
        .set("instrument", Json::str("BTCUSDT"))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("acct-sim"))
        .set("product", Json::str("SPOT"));
    let mut entries = vec![(legacy, header), (legacy, market(1))];
    entries.extend(suffix);
    let history = chain(
        entries
            .into_iter()
            .map(|(prefix, row)| {
                let digest = trades[..prefix].last().map_or(Digest::ZERO, |t| t.digest);
                row.set("trade_prefix", Json::int(prefix as i64))
                    .set("trade_digest", Json::str(digest.hex()))
            })
            .collect(),
    );
    let mut venue = SimVenueState::new(
        VenueId::new("sim").unwrap(),
        AccountId::new("acct-sim").unwrap(),
        InstrumentId::new("BTCUSDT").unwrap(),
        AssetId::new("BTC").unwrap(),
        AssetId::new("USDT").unwrap(),
        Cash::parse("50").unwrap(),
        Cash::parse("5000").unwrap(),
        FeeSchedule::default(),
    );
    let witness = restore(&history, &trades, None);
    let restart = restore(&history, &trades, Some(&mut venue));
    assert_eq!(
        witness.as_ref().err().map(ToString::to_string),
        restart.as_ref().err().map(ToString::to_string)
    );
    witness
}

#[test]
fn closed_order_rejects_replays_and_new_fills_even_after_the_last_anchor() {
    let buy = trade("a", "simo1", "simt1");
    let closed = end(&buy, "FILLED", "1");
    let clean = replay(0, vec![buy.clone()], vec![(1, closed.clone())]).unwrap();
    assert_eq!(clean.terminal_order, ["a"]);
    for extra in [
        buy.clone(),
        buy.clone().set("at_ns", Json::int(43)),
        trade("a", "simo1", "simt2"),
        trade("a", "simo2", "simt2"),
        trade("b", "simo1", "simt2"),
        trade("b", "simo2", "simt1"),
    ] {
        let rows = vec![buy.clone(), extra];
        let mut entries = vec![(1, closed.clone())];
        assert!(replay(0, rows.clone(), entries.clone()).is_err());
        entries.push((2, market(2)));
        assert!(replay(0, rows, entries).is_err());
    }
}

#[test]
fn canceled_or_rejected_orders_cannot_acquire_later_fills() {
    let buy = trade("a", "simo1", "simt1");
    for kind in ["CANCELED", "REJECTED"] {
        let entries = vec![(0, end(&buy, kind, "0"))];
        assert!(replay(0, vec![], entries.clone()).is_ok());
        assert!(replay(0, vec![buy.clone()], entries.clone()).is_err());
        assert!(replay(0, vec![trade("b", "simo1", "simt2")], entries).is_err());
    }
    let entries = vec![(1, end(&buy, "CANCELED", "1"))];
    assert!(replay(0, vec![buy.clone()], entries.clone()).is_ok());
    assert!(replay(0, vec![buy, trade("a", "simo1", "simt2")], entries).is_err());
}

#[test]
fn multiple_fills_and_an_unfinished_sibling_survive_restart() {
    let first = trade("a", "simo1", "simt1");
    let second = trade("a", "simo1", "simt2");
    let sibling = trade("b", "simo2", "simt3");
    let entries = vec![(2, end(&second, "FILLED", "2"))];
    let rows = vec![first, second, sibling.clone()];
    let partial = replay(0, rows.clone(), entries.clone()).unwrap();
    assert_eq!(partial.terminal_order, ["a"]);
    assert_eq!(
        partial.terminals["a"].cumulative_qty,
        Qty::parse("2").unwrap()
    );
    let mut completed = entries;
    completed.push((3, end(&sibling, "FILLED", "1")));
    let full = replay(0, rows, completed).unwrap();
    assert_eq!(full.terminal_order, ["a", "b"]);
}

#[test]
fn inconsistent_fills_fail_before_a_terminal_is_available() {
    let first = trade("a", "simo1", "simt1");
    let next = trade("a", "simo1", "simt2");
    for invalid in [
        first.clone(),
        first.clone().set("at_ns", Json::int(43)),
        next.clone().set("venue_order_id", Json::str("simo2")),
        next.clone().set("instrument", Json::str("ETHUSDT")),
        next.clone().set("side", Json::str("SELL")),
        next.clone().set("qty", Json::str("0")),
        next.set("native_trade_id", Json::str("")),
    ] {
        assert!(replay(0, vec![first.clone(), invalid], vec![]).is_err());
    }
}

#[test]
fn terminal_cannot_hide_prior_fills_or_change_quote_amount() {
    let buy = trade("a", "simo1", "simt1");
    let other = trade("a", "simo2", "simt2");
    let changed = buy.clone().set("gross_quote", Json::str("100"));
    for row in [end(&other, "CANCELED", "0"), end(&changed, "FILLED", "1")] {
        assert!(replay(0, vec![buy.clone()], vec![(1, row)]).is_err());
    }
}

#[test]
fn legacy_prefix_reserves_identities_without_replaying_market_consumption() {
    let mut legacy = trade("old", "simo1", "simt1");
    if let Json::Object(fields) = &mut legacy {
        fields.remove("liquidity_model");
    }
    let next = trade("a", "simo2", "simt2");
    let entries = vec![(2, end(&next, "FILLED", "1"))];
    let index = replay(1, vec![legacy.clone(), next], entries).unwrap();
    assert_eq!(index.legacy_trade_prefix, 1);
    for reused in [
        trade("old", "simo2", "simt2"),
        trade("a", "simo1", "simt2"),
        trade("a", "simo2", "simt1"),
    ] {
        assert!(replay(1, vec![legacy.clone(), reused], vec![]).is_err());
    }
}
