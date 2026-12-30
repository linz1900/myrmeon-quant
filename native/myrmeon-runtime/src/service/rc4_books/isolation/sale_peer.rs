//! The loopback peer sees only the signed requests, never a Core receipt.
use super::*;

pub(super) fn serve_fees(listener: &TcpListener, tls: &Arc<ServerConfig>) {
    for symbol in ["BTCUSDT", "ETHUSDT"] {
        let (wire, route, mut params) = signed_get(listener, tls, accept(listener), KEY);
        assert_eq!(route, "/api/v3/account/commission");
        assert_eq!(params.remove("symbol").as_deref(), Some(symbol));
        assert!(params.is_empty());
        let discount = Json::object()
            .set("enabledForAccount", Json::Bool(false))
            .set("enabledForSymbol", Json::Bool(false));
        reply(
            wire,
            Json::object()
                .set("symbol", Json::str(symbol))
                .set("discount", discount),
        );
    }
}

pub(super) fn receive_sale(listener: &TcpListener, tls: &Arc<ServerConfig>) -> String {
    let server = ServerConnection::new(tls.clone()).unwrap();
    let mut input = BufReader::new(StreamOwned::new(server, accept(listener)));
    let mut line = String::new();
    assert!(input.read_line(&mut line).unwrap() > 0);
    let query = line
        .strip_prefix("POST /api/v3/order?")
        .unwrap()
        .strip_suffix(" HTTP/1.1\r\n")
        .unwrap();
    let (payload, signature) = query.rsplit_once("&signature=").unwrap();
    let expected = myrmeon_core::hmac_sha256(SECRET.as_bytes(), payload.as_bytes());
    assert_eq!(signature, myrmeon_core::sha256::hex(&expected));
    let mut params = BTreeMap::new();
    for field in payload.split('&') {
        let (key, value) = field.split_once('=').unwrap();
        assert!(params.insert(key, value).is_none());
    }
    let timestamp = params.remove("timestamp").unwrap().parse::<i64>().unwrap();
    assert!((0..5000).contains(&(jsonutil::now_ns() / 1_000_000 - timestamp)));
    let client = params.remove("newClientOrderId").unwrap().to_owned();
    // The purchase and two ambiguous bids consumed the first three ordinals.
    assert_eq!(client, "operator.run-4");
    assert_eq!(
        params,
        BTreeMap::from([
            ("symbol", "ETHUSDT"),
            ("side", "SELL"),
            ("type", "LIMIT"),
            ("timeInForce", "GTC"),
            ("quantity", "0.1"),
            ("price", "100"),
            ("newOrderRespType", "FULL"),
            ("recvWindow", "5000"),
        ])
    );

    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        assert!(input.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        assert!(headers
            .insert(name.to_ascii_lowercase(), value.trim().to_owned())
            .is_none());
    }
    assert_eq!(headers["x-mbx-apikey"], KEY);
    assert_eq!(
        headers["host"],
        format!("localhost:{}", listener.local_addr().unwrap().port())
    );
    assert_eq!(headers["content-length"], "0");
    assert!(!headers.contains_key("transfer-encoding"));
    assert!(input.buffer().is_empty());

    let order = Json::object()
        .set("symbol", Json::str("ETHUSDT"))
        .set("orderId", Json::int(704))
        .set("orderListId", Json::int(-1))
        .set("clientOrderId", Json::str(&client))
        .set("transactTime", Json::int(jsonutil::now_ns() / 1_000_000))
        .set("side", Json::str("SELL"))
        .set("type", Json::str("LIMIT"))
        .set("timeInForce", Json::str("GTC"))
        .set("price", Json::str("100"))
        .set("origQty", Json::str("0.1"))
        .set("executedQty", Json::str("0"))
        .set("cummulativeQuoteQty", Json::str("0"))
        .set("status", Json::str("NEW"))
        .set("fills", Json::array(vec![]));
    reply(input.into_inner(), order);
    client
}
