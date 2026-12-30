//! Only signed loopback reads. The order and account indexes are independent
//! inputs, so a plausible but inconsistent parent or child must not pass.
use super::*;
use crate::binance::tests::{approved_sell_oco, native_client_with_sink, scripted_order_peer};
use myrmeon_core::ids::{LogicalOrderId, StrategyId};
use myrmeon_core::native_order::NativeOrder as Terms;

const BTC: &str = "BTCUSDT";
const ABOVE: &str = "oleab2143f69fa0f4c4510f468278a5c";
const BELOW: &str = "ol2744bf9d5715fdaabac77de52c184b";

fn fixture(product: Product, native: &str, terms: Terms) -> OrderEntry {
    let mut local = OrderEntry::install(
        LogicalOrderId(Digest::of(b"ordinal-1")),
        ClientOrderId::new("fixture", 1).unwrap(),
        StrategyId::new("fixture").unwrap(), VenueId::new("binance").unwrap(),
        InstrumentId::new(BTC).unwrap(), product,
        if product == Product::Spot { Side::Sell } else { Side::Buy },
        Price::parse("100").unwrap(), Cash::parse("1").unwrap(), Cash::parse("100").unwrap(),
        Cash::ZERO, 1, i64::MAX, 1,
    );
    local.native_order = Some(terms);
    local.state = OrderState::Acked;
    local.venue_order_id = Some(native.into());
    local.writer_started = true;
    local
}

#[test]
fn rv2_indexed_spot_oco_keeps_parent_and_both_working_leg_ids() {
    let local = fixture(Product::Spot, "oco:42", approved_sell_oco().native_order.unwrap());
    let parent = format!(r#"{{"symbol":"BTCUSDT","orderListId":42,"listClientOrderId":"fixture-1",
        "contingencyType":"OCO","listOrderStatus":"EXECUTING","transactionTime":2000,
        "orders":[{{"symbol":"BTCUSDT","orderId":33,"clientOrderId":"{ABOVE}"}},
                  {{"symbol":"BTCUSDT","orderId":34,"clientOrderId":"{BELOW}"}}]}}"#);
    let first = format!(r#"{{"symbol":"BTCUSDT","orderId":33,"orderListId":42,"clientOrderId":"{ABOVE}",
        "price":"110","origQty":"1","side":"SELL","type":"LIMIT_MAKER","timeInForce":"GTC",
        "executedQty":"0","status":"NEW","time":2000,"updateTime":2009}}"#);
    let second = format!(r#"{{"symbol":"BTCUSDT","orderId":34,"orderListId":42,"clientOrderId":"{BELOW}",
        "price":"95","stopPrice":"96","origQty":"1","side":"SELL","type":"STOP_LOSS_LIMIT",
        "timeInForce":"GTC","executedQty":"0","status":"NEW","time":2000,"updateTime":2009}}"#);
    for change in [false, true] {
        let (addr, thread) = scripted_order_peer(vec![
            ("GET", "/api/v3/orderList", vec![("origClientOrderId", "fixture-1")], parent.clone()),
            ("GET", "/api/v3/order", vec![("symbol", BTC), ("orderId", "33")], first.clone()),
            ("GET", "/api/v3/order", vec![("symbol", BTC), ("orderId", "34")], second.clone()),
        ]);
        let client = native_client_with_sink(addr, Product::Spot, Arc::new(|_| true));
        let mut cut = History::default();
        for (id, body) in [(33, &first), (34, &second)] {
            let row = Json::parse(body).unwrap();
            let row = if change && id == 34 { row.set("orderListId", Json::int(45)) } else { row };
            cut.orders.insert((BTC.into(), id), row);
            cut.open.insert((BTC.into(), id));
        }
        cut.parents.insert((BTC.into(), 42), Json::parse(&parent).unwrap());
        cut.open_parents.insert((BTC.into(), 42));
        let result = cut.verify_order(&client.client, &local, &mut BTreeMap::new(), false);
        thread.join().unwrap();
        if change { assert!(result.is_err()); }
        else { assert_eq!(result.unwrap(), "oco:42"); assert!(cut.empty()); }
    }
}

#[test]
fn rv2_indexed_usdm_requires_the_signed_parent_and_distinct_child_mapping() {
    let local = fixture(Product::Perpetual, "algo:77", Terms {
        order_type: "STOP".into(), time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("99").unwrap()), working_type: Some("MARK_PRICE".into()),
        ..Default::default()
    });
    let parent = Json::parse(r#"{"algoId":77,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL",
        "orderType":"STOP","symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","timeInForce":"GTC",
        "quantity":"1","algoStatus":"TRIGGERED","actualOrderId":"29","triggerTime":2009,
        "triggerPrice":"99","price":"100","closePosition":false,"reduceOnly":false,
        "workingType":"MARK_PRICE","createTime":2000,"updateTime":2010}"#).unwrap();
    let child = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"independent-child","orderId":29,
        "price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"GTC","executedQty":"0",
        "status":"NEW","positionSide":"BOTH","reduceOnly":false,"time":2010,"updateTime":2010}"#).unwrap();
    for (linked, changed) in [("29", false), ("30", false), ("", false), ("29", true)] {
        let (addr, peer) = scripted_order_peer(vec![
            ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], parent.canonical_string()),
            ("GET", "/fapi/v1/order", vec![("symbol", BTC), ("orderId", "29")], child.canonical_string()),
        ]);
        let client = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
        let mut cut = History::default();
        cut.parents.insert((BTC.into(), 77), parent.clone().set("actualOrderId", Json::str(linked)));
        let row = if changed { child.clone().set("clientOrderId", Json::str("copied-alias")) } else { child.clone() };
        cut.orders.insert((BTC.into(), 29), row);
        cut.open.insert((BTC.into(), 29));
        let result = cut.verify_order(&client.client, &local, &mut BTreeMap::new(), false);
        peer.join().unwrap();
        if linked == "29" && !changed { assert_eq!(result.unwrap(), "algo:77"); assert!(cut.empty()); }
        else { assert!(result.is_err()); }
    }
}

#[test]
fn rv2_indexed_pages_check_sparse_cursors_overlap_and_latest_rows() {
    let rows = [1, 7, 12, 20, 42].map(|id| Json::object()
        .set("orderId", Json::int(id)).set("symbol", Json::str(BTC)));
    for change in 0..4 {
        let mut requests = 0;
        let result = pages::paged("/fapi/v1/allOrders", Some(BTC), "orderId", "orderId", 2, |spec| {
            assert_eq!(spec.method, Method::GET);
            let query = spec.fields.into_iter().collect::<BTreeMap<_,_>>();
            assert_eq!(query["symbol"], BTC);
            let limit = query["limit"].parse::<usize>().unwrap();
            let from = query.get("orderId").map(|n| n.parse::<i64>().unwrap());
            let mut selected = match from {
                None => rows[rows.len()-limit..].to_vec(),
                Some(cursor) => rows.iter().filter(|r| r.int_field("orderId").unwrap() >= cursor)
                    .take(limit).cloned().collect::<Vec<_>>(),
            };
            requests += 1;
            if change == 1 && requests == 2 { selected[0] = rows[0].clone(); }
            if change == 2 && from.is_none() { selected.pop(); }
            if change == 3 && limit == 1 { selected[0] = Json::object(); }
            Ok(Json::array(selected))
        });
        if change == 0 {
            assert_eq!(result.unwrap().len(), 3);
            assert_eq!(requests, 8);
        } else { assert!(result.is_err()); }
    }
}

#[test]
fn rv2_indexed_seed_refuses_reused_authority_or_incomplete_bindings() {
    let opening = NativeHistoryOrigin {
        uid: "1".into(), opening: Digest::of(b"origin"), symbols: [InstrumentId::new(BTC).unwrap()].into(),
        first_ms: 1, upper_exclusive: 4, pin: Digest::of(b"pinned"), prior: BTreeMap::new(),
    };
    let row = Json::parse(r#"{"symbol":"BTCUSDT","orderId":9,"clientOrderId":"a-2","tradeIds":[11,43]}"#).unwrap();
    assert_eq!(Opening::orders(std::slice::from_ref(&row), &opening).unwrap().len(), 1);
    for conflict in [
        row.clone(), row.clone().set("symbol", Json::str("ETHUSDT")),
        row.clone().set("orderId", Json::int(10)).set("clientOrderId", Json::str("a-3")),
        row.clone().set("orderId", Json::int(10)).set("tradeIds", Json::array(vec![])),
    ] {
        assert!(Opening::orders(&[row.clone(), conflict], &opening).is_err());
    }
    let fresh = NativeHistoryOrigin { upper_exclusive: 1, ..opening };
    assert!(Opening::orders(&[row], &fresh).is_err());
}
