use super::*;

fn snapshot() -> Json {
    let empty = Json::str(Digest::of_json(&Json::array(vec![])).hex());
    let symbol = Json::object()
        .set("symbol", Json::str("TSTUSD"))
        .set("orders_sha256", empty.clone())
        .set("trades_sha256", empty);
    Json::object().set(
        "controlledHistory",
        Json::object()
            .set("schema", Json::str("controlled-usdm-history/1"))
            .set("symbols", Json::array(vec![symbol])),
    )
}

#[test]
fn controlled_wallet_requires_a_stable_complete_enumeration() {
    for fault in [
        "none",
        "missing",
        "catalog",
        "after",
        "working",
        "conditional",
        "changed",
    ] {
        let mut reads = 0;
        let result = read(|req| {
            assert_eq!(req.method, Method::GET);
            reads += 1;
            Ok(match req.path {
                ACCOUNT if fault == "missing" => Json::object(),
                ACCOUNT if fault == "catalog" => {
                    let first = snapshot();
                    let manifest = field(&first, "controlledHistory")?;
                    let item = &list(field(manifest, "symbols")?)?[0];
                    Json::object().set(
                        "controlledHistory",
                        manifest
                            .clone()
                            .set("symbols", Json::array(vec![item.clone(), item.clone()])),
                    )
                }
                ACCOUNT if reads > 1 && fault == "after" => {
                    snapshot().set("changed", Json::Bool(true))
                }
                ACCOUNT => snapshot(),
                "/fapi/v1/openOrders" if fault == "working" => Json::array(vec![Json::object()]),
                "/fapi/v1/openAlgoOrders" if fault == "conditional" => {
                    Json::array(vec![Json::object()])
                }
                "/fapi/v1/userTrades" if fault == "changed" => Json::array(vec![Json::object()]),
                "/fapi/v1/allOrders"
                | "/fapi/v1/userTrades"
                | "/fapi/v1/openOrders"
                | "/fapi/v1/openAlgoOrders" => Json::array(vec![]),
                _ => panic!("unexpected route"),
            })
        });
        assert_eq!(result.is_ok(), fault == "none", "{fault}");
        if fault == "none" {
            assert_eq!(reads, 6);
        }
    }
    assert!(list(&Json::array(vec![Json::Null; LIMIT])).is_err());
}

#[test]
fn triggered_parents_must_identify_distinct_positive_children() {
    let parent = Json::parse(
        r#"{
        "algoId":88,"actualOrderId":"9241","clientAlgoId":"original","symbol":"TSTUSD",
        "algoStatus":"TRIGGERED","algoType":"CONDITIONAL","orderType":"STOP_MARKET",
        "positionSide":"BOTH","timeInForce":"GTC","closePosition":true,"reduceOnly":false,
        "quantity":"0","price":"0","triggerPrice":"0.98"
    }"#,
    )
    .unwrap();
    let page = |rows| Page {
        symbol: "TSTUSD".to_string(),
        orders: Json::array(vec![]),
        trades: Json::array(vec![]),
        algos: Some(Json::array(rows)),
    };
    let ok = page(vec![parent.clone()]);
    assert_eq!(child_links(&ok).unwrap().get(&9241), Some(&&parent));
    for (key, value) in [
        ("actualOrderId", Json::str("0")),
        ("actualOrderId", Json::str("09241")),
        ("actualOrderId", Json::str("")),
        ("symbol", Json::str("OTHER")),
        ("algoStatus", Json::str("NEW")),
        ("triggerPrice", Json::str("0")),
        ("closePosition", Json::Bool(false)),
        ("quantity", Json::str("2")),
    ] {
        assert!(
            child_links(&page(vec![parent.clone().set(key, value)])).is_err(),
            "{key}"
        );
    }
    let second = parent.clone().set("algoId", Json::int(89));
    assert!(child_links(&page(vec![parent.clone(), second])).is_err());
    let second = parent.clone().set("actualOrderId", Json::str("9242"));
    assert!(child_links(&page(vec![parent, second])).is_err());
}
