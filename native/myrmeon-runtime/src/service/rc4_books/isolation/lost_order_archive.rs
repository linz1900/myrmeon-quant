//! Expected RV1 history from the sealed seventh cut and the lost writer's IDs.
//! Rebuild each cut independently, including cuts with no new execution.
use super::*;

pub(super) fn pins(
    baseline: &Json,
    at: i64,
    client: &str,
    later: &[(Digest, std::path::PathBuf, String)],
) -> Vec<Digest> {
    assert_eq!(baseline.int_field("through_ms"), Ok(at + 7));
    assert_eq!(later.len(), 2);
    let symbols = baseline.get("symbols").unwrap();
    let btc = symbols.get("BTCUSDT").unwrap();
    let original = btc.get("allOrders").unwrap().as_array().unwrap();
    let tape = btc.get("myTrades").unwrap().as_array().unwrap();

    // Native order, creation cut, side, original quantity, writer client ID.
    let placements = [
        (705, 10, "SELL", "0.06", client),
        (706, 13, "BUY", "0.1", later[0].2.as_str()),
        (707, 13, "SELL", "0.04", later[1].2.as_str()),
    ];
    // Native order, update cut, status, cumulative base and quote.
    let states = [
        (703, 8, "FILLED", "0.1", "9.99"),
        (705, 10, "NEW", "0", "0"),
        (705, 11, "FILLED", "0.06", "6.06"),
        (706, 13, "NEW", "0", "0"),
        (707, 13, "NEW", "0", "0"),
        (706, 14, "PARTIALLY_FILLED", "0.04", "3.98"),
        (707, 14, "PARTIALLY_FILLED", "0.02", "2.02"),
        (706, 15, "CANCELED", "0.06", "5.98"),
        (707, 15, "EXPIRED", "0.02", "2.02"),
    ];
    // Trade, order, execution cut, buyer, price, base, quote, final fee, late fee cut.
    let trades = [
        (9003, 703, 8, true, "99.9", "0.1", "9.99", "0.00999", None),
        (9004, 705, 11, false, "101", "0.06", "6.06", "0.00606", None),
        (
            9005,
            706,
            14,
            true,
            "99.5",
            "0.04",
            "3.98",
            "0.00398",
            Some(17),
        ),
        (9006, 707, 14, false, "101", "0.02", "2.02", "0.00202", None),
        (9007, 706, 15, true, "100", "0.02", "2", "0.002", None),
    ];

    (8..=18)
        .map(|cut| {
            let mut orders = original.clone();
            for (id, created, side, qty, alias) in placements {
                if created <= cut {
                    orders.push(
                        Json::object()
                            .set("symbol", Json::str("BTCUSDT"))
                            .set("orderId", Json::int(id))
                            .set("clientOrderId", Json::str(alias))
                            .set("time", Json::int(at + created))
                            .set("side", Json::str(side))
                            .set("type", Json::str("LIMIT"))
                            .set("timeInForce", Json::str("GTC"))
                            .set("orderListId", Json::int(-1))
                            .set("price", Json::str("100"))
                            .set("origQty", Json::str(qty)),
                    );
                }
            }
            for order in &mut orders {
                let id = order.int_field("orderId").unwrap();
                if let Some((_, updated, status, qty, gross)) = states
                    .iter()
                    .copied()
                    .rev()
                    .find(|&(key, time, ..)| key == id && time <= cut)
                {
                    *order = order
                        .clone()
                        .set("updateTime", Json::int(at + updated))
                        .set("status", Json::str(status))
                        .set("executedQty", Json::str(qty))
                        .set("cummulativeQuoteQty", Json::str(gross));
                }
            }

            let mut fills = tape.clone();
            for (id, order, time, buy, price, qty, gross, fee, final_cut) in trades {
                if time > cut {
                    continue;
                }
                let pending = final_cut.is_some_and(|when| cut < when);
                let mut fill = Json::object()
                    .set("symbol", Json::str("BTCUSDT"))
                    .set("id", Json::int(id))
                    .set("orderId", Json::int(order))
                    .set("time", Json::int(at + time))
                    .set("isBuyer", Json::Bool(buy))
                    .set("price", Json::str(price))
                    .set("qty", Json::str(qty))
                    .set("quoteQty", Json::str(gross))
                    .set("commissionAsset", Json::str("USDT"))
                    .set("commission", Json::str(if pending { "0" } else { fee }));
                if final_cut.is_some() {
                    fill = fill.set("commissionPending", Json::Bool(pending));
                }
                fills.push(fill);
            }
            let listing = btc
                .clone()
                .set("allOrders", Json::array(orders))
                .set("myTrades", Json::array(fills));
            let expected = baseline
                .clone()
                .set("through_ms", Json::int(at + cut))
                .set("symbols", symbols.clone().set("BTCUSDT", listing));
            Digest::of_json(&expected)
        })
        .collect()
}
