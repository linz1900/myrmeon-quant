use super::*;
use crate::gateway::{
    GatewayEvent, GatewayWriter, GatewayWriterConfig, WriterBarrier, WriterBarrierPoint,
};
use myrmeon_core::event::{ApprovedOrderRef, TransportKind};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::{Digest, LogicalOrderId, Mode, RiskDomainId, StrategyId};
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::PrivateKeyDer;
use rustls::{ServerConfig, ServerConnection};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

#[test]
fn spot_fee_ceiling_combines_role_side_special_and_tax() {
    let fees = Json::parse(r#"{
        "symbol":"BTCUSDT",
        "standardCommission":{"maker":"0.0009","taker":"0.0006","buyer":"0","seller":"0.0001"},
        "specialCommission":{"maker":"0.0001","taker":"0","buyer":"0","seller":"0"},
        "taxCommission":{"maker":"0","taker":"0","buyer":"0","seller":"0.00000001"}
    }"#).unwrap();
    let read = |expected: &str, rates: Json| {
        account::verified_fee_bps(Product::Spot, expected, "BTCUSDT", |spec| {
            assert_eq!(spec.method, Method::GET);
            match spec.path {
                "/api/v3/account" => Json::parse(r#"{"accountType":"SPOT","uid":123}"#),
                "/api/v3/account/commission" => {
                    assert_eq!(expected, "123");
                    assert_eq!(spec.fields, vec![("symbol", "BTCUSDT".to_owned())]);
                    Ok(rates.clone())
                }
                _ => unreachable!(),
            }
        })
    };
    assert_eq!(read("123", fees.clone()).unwrap(), 12);
    assert!(read("999", fees.clone()).is_err());
    assert!(read("123", fees.clone().set("symbol", Json::str("ETHUSDT"))).is_err());
    assert!(read("123", fees.set("specialCommission", Json::Null)).is_err());
}

#[test]
fn usdm_fee_ceiling_covers_taker_and_optional_rpi() {
    let read = |rates: Json| {
        account::verified_fee_bps(Product::Perpetual, "u", "BTCUSDT", |spec| {
            assert_eq!(spec.method, Method::GET);
            match spec.path {
                "/fapi/v3/balance" => Json::parse(r#"[{"asset":"USDT","accountAlias":"u","balance":"0","availableBalance":"0","crossWalletBalance":"0","crossUnPnl":"0"}]"#),
                "/fapi/v1/positionSide/dual" => Ok(Json::object().set("dualSidePosition", Json::Bool(false))),
                "/fapi/v1/multiAssetsMargin" => Ok(Json::object().set("multiAssetsMargin", Json::Bool(false))),
                "/fapi/v1/commissionRate" => {
                    assert_eq!(spec.fields, vec![("symbol", "BTCUSDT".to_owned())]);
                    Ok(rates.clone())
                }
                _ => unreachable!(),
            }
        })
    };
    let fees = Json::parse(r#"{"symbol":"BTCUSDT","makerCommissionRate":"0.0002","takerCommissionRate":"0.0005"}"#).unwrap();
    assert_eq!(read(fees.clone()).unwrap(), 5);
    assert_eq!(read(fees.clone().set("makerCommissionRate", Json::str("-0.0001"))).unwrap(), 5);
    assert!(read(fees.clone().set("takerCommissionRate", Json::str("-0.0001"))).is_err());
    assert_eq!(read(fees.clone().set("rpiCommissionRate", Json::str("0.00051"))).unwrap(), 6);
    assert!(read(fees.set("takerCommissionRate", Json::str("missing"))).is_err());
}

fn scope(product: Product) -> Scope {
    Scope { extra:Default::default(),
        live: false,
        perp_hedge_mode: false,
        product,
        venue: VenueId::new("binance").unwrap(),
        account: AccountId::new("local-account").unwrap(),
        instruments: [InstrumentId::new("BTCUSDT").unwrap()]
            .into_iter()
            .collect(),
        quote: AssetId::new("USDT").unwrap(),
        timeline: TimelineId::new("fixture").unwrap(),
    }
}

fn approved(product: Product) -> ApprovedOrderRef {
    ApprovedOrderRef {
        buy_budget: None,
        mode: Mode::LiveControlled,
        domain: RiskDomainId::new("local-risk").unwrap(),
        logical_order_id: LogicalOrderId(Digest::of(b"approved-order")),
        client_order_id: ClientOrderId::new("fixture", 1).unwrap(),
        logical_payload_digest: Digest::of(b"approved-payload"),
        economic_revision: 1,
        deadline_mono_ns: i64::MAX,
        auth_generation: 1,
        risk_contract_version: "1".into(),
        strategy_instance: StrategyId::new("fixture").unwrap(),
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product,
        side: Side::Buy,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse("1").unwrap(),
        reserved_cash: Cash::parse("100").unwrap(),
        reserved_qty: Qty::ZERO,
        reserved_fee: Cash::ZERO,
        perp_options: PerpOrderOptions::default(),
        native_order: None,
        perp_estimate: None,
        close_authority_ref: None,
    }
}

#[test]
fn official_spot_and_usdm_hmac_vectors() {
    // Published examples only. Neither vector is ever sent to a network.
    assert_eq!(sign(b"NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j",
        b"symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559"),
        "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71");
    assert_eq!(sign(b"2b5eb11e18796d12d88f13dc27dbbd02c2cc51ff7059765ed9821957d82bb4d9",
        b"symbol=BTCUSDT&side=BUY&type=LIMIT&quantity=1&price=9000&timeInForce=GTC&recvWindow=5000&timestamp=1591702613943"),
        "3c661234138461fcc7a7d8746c6558c9842d4e10870d2ecbedf7777cad694af9");
}

#[test]
fn cancellation_codec_requires_correlated_terminal_reply_for_both_products() {
    let symbol = InstrumentId::new("BTCUSDT").unwrap();
    let client = ClientOrderId::from_encoded("local:17").unwrap();
    for (product, path, client_key) in [
        (Product::Spot, "/api/v3/order", "origClientOrderId"),
        (Product::Perpetual, "/fapi/v1/order", "clientOrderId"),
    ] {
        let spec = RequestSpec::cancel(product, &symbol, &client).unwrap();
        assert_eq!(spec.path, path);
        assert_eq!(spec.method, Method::DELETE);
        let signed = spec.signed_query(b"fixture", 123, 5000);
        assert!(signed.starts_with("symbol=BTCUSDT&origClientOrderId=local%3A17&"));
        assert_eq!(
            signed.contains("newClientOrderId="),
            product == Product::Spot
        );
        let body = Json::object()
            .set("symbol", Json::str("BTCUSDT"))
            .set("clientOrderId", Json::str(spot_cancel_id(&client)))
            .set(client_key, Json::str("local:17"))
            .set("orderId", Json::int(52))
            .set("status", Json::str("CANCELED"))
            .set("executedQty", Json::str("0.02"));
        assert_eq!(
            cancellation_response(product, 200, &body, &symbol, &client),
            CancelResponse::Canceled {
                native_order_id: 52,
                cumulative: Qty::parse("0.02").unwrap()
            }
        );
        assert_eq!(
            cancellation_response(product, 503, &body, &symbol, &client),
            CancelResponse::Unknown
        );
        assert_eq!(
            cancellation_response(
                product,
                200,
                &body.clone().set(client_key, Json::str("other")),
                &symbol,
                &client
            ),
            CancelResponse::Unknown
        );
        assert_eq!(
            cancellation_response(
                product,
                200,
                &body.set("status", Json::str("PENDING_CANCEL")),
                &symbol,
                &client
            ),
            CancelResponse::Pending {
                native_order_id: 52,
                cumulative: Qty::parse("0.02").unwrap()
            }
        );
    }
}

#[test]
fn perp_reduce_only_is_encoded_and_strict_close_and_cross_scope_are_refused() {
    let mut reference = approved(Product::Perpetual);
    reference.perp_options = PerpOrderOptions::reduce_only();
    let scope = scope(Product::Perpetual);
    let frame = protocol::approved_venue_order(&reference, "attempt");
    let order = NativeOrder::parse(&frame, &scope).unwrap();
    let request = RequestSpec::place(scope.product, &order).unwrap().signed_query(b"fixture", 5, 5000);
    assert!(request.contains("positionSide=BOTH&reduceOnly=true&newOrderRespType=RESULT"));
    reference.perp_options = PerpOrderOptions::close_only();
    assert!(NativeOrder::parse(
        &protocol::approved_venue_order(&reference, "attempt"),
        &scope
    )
    .is_err());
    assert!(NativeOrder::parse(&frame.clone().set("product", Json::str("SPOT")), &scope).is_err());
    assert!(NativeOrder::parse(&frame.set("instrument", Json::str("ETHUSDT")), &scope).is_err());
    for addr in ["93.184.216.34:443", "api.binance.com:443", "[::]:8080"] {
        assert!(NativeConfig::parse(
            &Json::object()
                .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
                .set("addr", Json::str(addr))
        )
        .is_err());
    }
}

#[test]
fn rejection_provenance_filters_untrusted_details_and_keeps_unknowns_unresolved() {
    for code in [-2010, -1007, -1003, 0] {
        assert_eq!(reports::rejection_reason(Product::Spot, code, &Json::object()), None);
    }
    let reason = "Account has insufficient balance for requested action.";
    let detail = Json::object().set("msg", Json::str(reason));
    assert_eq!(reports::rejection_reason(Product::Spot, -2010, &detail), Some("INSUFFICIENT_BALANCE"));
    assert_eq!(reports::rejection_reason(Product::Perpetual, -2010, &detail), None);
    for message in ["Duplicate order sent.", &format!("{reason} ")] {
        let row = Json::object().set("msg", Json::str(message));
        assert_eq!(reports::rejection_reason(Product::Spot, -2010, &row), None);
    }
    let scope = scope(Product::Spot);
    let row = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"0","status":"REJECTED","transactTime":2000,"msg":"private"}"#).unwrap();
    for (code, expected) in [
        (Json::Null, "binance:reject:NONE:ORDER_REJECTED"),
        (Json::str("private"), "binance:reject:NONE:ORDER_REJECTED"),
        (Json::int(-2019), "binance:reject:-2019:INSUFFICIENT_MARGIN"),
        (Json::int(-2010), "binance:reject:-2010:ORDER_REJECTED"),
    ] {
        let order = NativeOrder::parse(&protocol::approved_venue_order(&approved(Product::Spot), "a"), &scope).unwrap();
        let mut facts = Vec::new();
        Tracker::new(order).order_response(&scope, &row.clone().set("code", code), &mut facts).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].kind, Kind::Rejected);
        assert_eq!(facts[0].provenance, expected);
    }
}

#[test]
fn aggregate_is_never_an_individual_fill_and_duplicate_trade_ids_keep_fees_once() {
    let scope = scope(Product::Spot);
    let order = NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"),
        &scope,
    )
    .unwrap();
    let mut tracker = Tracker::new(order);
    let row = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100.0000000000","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"0.4","status":"EXPIRED","transactTime":2000}"#).unwrap();
    let mut facts = Vec::new();
    tracker.order_response(&scope, &row, &mut facts).unwrap();
    assert_eq!(
        facts.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Expired]
    );
    assert_eq!(facts.last().unwrap().qty, Qty::parse("0.4").unwrap());
    assert!(!tracker.complete());
    let trade = Json::parse(r#"{"id":15,"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":2000,"price":"99","qty":"0.4","commission":"0.00001","commissionAsset":"BNB"}"#).unwrap();
    assert!(tracker
        .trade_page(
            &scope,
            &Json::array(vec![trade.clone().set("orderId", Json::int(30))]),
            &mut facts
        )
        .is_err());
    assert!(tracker
        .trade_page(
            &scope,
            &Json::array(vec![trade.clone().set("qty", Json::str("0.400000001"))]),
            &mut facts
        )
        .is_err());
    tracker
        .trade_page(
            &scope,
            &Json::array(vec![trade.clone(), trade.clone()]),
            &mut facts,
        )
        .unwrap();
    assert_eq!(facts.len(), 3);
    assert!(tracker.complete());
    assert_eq!(facts[2].fee_asset.as_str(), "BNB");
    assert_eq!(facts[2].native_trade_id.as_deref(), Some("15"));
    assert!(tracker
        .trade_page(
            &scope,
            &Json::array(vec![trade.set("commission", Json::str("0.1"))]),
            &mut facts
        )
        .is_err());
}

#[test]
fn spot_full_keeps_order_time_and_enriches_once_from_my_trades() {
    let mut scope = scope(Product::Spot);
    scope.live = true;
    let mut tracker = Tracker::new(NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"), &scope,
    ).unwrap());
    let order = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","transactTime":2000,"fills":[{"tradeId":15,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]}"#).unwrap();
    let page = Json::parse(r#"[{"id":15,"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"quoteQty":"98.99999999","time":1997,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]"#).unwrap();
    let mut reports = Vec::new();
    tracker.order_response(&scope, &order, &mut reports).unwrap();
    assert!(!tracker.complete());
    assert_eq!(reports[1].time.ticks_ns, 2_000_000_000);
    assert_eq!(reports[1].provenance, "binance:spot-full:order-transact-time");
    tracker.trade_page(&scope, &page, &mut reports).unwrap();
    tracker.trade_page(&scope, &page, &mut reports).unwrap();
    assert!(tracker.complete());
    assert_eq!(reports.len(), 3);
    assert_eq!(reports[1].gross_quote, None);
    assert_eq!(reports[2].gross_quote, Some(Cash::parse("98.99999999").unwrap()));
    assert_eq!(tracker.accounted, Qty::parse("1").unwrap());
    assert_eq!(reports[1].native_trade_id, reports[2].native_trade_id);
    assert_eq!(reports[2].time.ticks_ns, 1_997_000_000);
    assert_eq!(reports[2].provenance, "binance:myTrades:trade-time");
}

#[test]
fn recovery_terminal_witness_keeps_the_validated_fill_and_terminal_identity() {
    let scope = scope(Product::Spot);
    let order = NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"),
        &scope,
    )
    .unwrap();
    let mut tracker = Tracker::new(order);
    let row = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","transactTime":2000,"fills":[{"tradeId":15,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]}"#).unwrap();
    let page = Json::parse(r#"[{"id":15,"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":1997,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]"#).unwrap();
    let mut reports = Vec::new();
    tracker.order_query_response(&scope, &row, &mut reports).unwrap();
    tracker.trade_page(&scope, &page, &mut reports).unwrap();
    assert!(tracker.complete());
    let witness = tracker.terminal_witness(&scope, &reports).unwrap().unwrap();
    assert_eq!(witness.cumulative_qty, Qty::parse("1").unwrap());
    assert_eq!(witness.product, Product::Spot);
    assert_eq!(witness.report.kind, Kind::Filled);
    assert_eq!(witness.report.native_trade_id.as_deref(), Some("15"));
    assert_eq!(witness.report.client_order_id, "fixture-1");
    assert_eq!(witness.report.venue_order_id, "29");
}

#[test]
fn recovery_terminal_witness_requires_terminal_state() {
    let scope = scope(Product::Spot);
    let order = NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"),
        &scope,
    )
    .unwrap();
    let mut tracker = Tracker::new(order);
    let row = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"0","status":"NEW","transactTime":2000}"#).unwrap();
    let mut reports = Vec::new();
    tracker.order_query_response(&scope, &row, &mut reports).unwrap();
    assert!(tracker.terminal_witness(&scope, &reports).unwrap().is_none());
}

#[test]
fn recovery_terminal_witness_of_a_partial_expiry_conserves_cumulative_quantity() {
    let scope = scope(Product::Spot);
    let order = NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"),
        &scope,
    )
    .unwrap();
    let mut tracker = Tracker::new(order);
    let row = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"0.4","status":"EXPIRED","transactTime":2000}"#).unwrap();
    let trade = Json::parse(r#"{"id":15,"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":2001,"price":"99","qty":"0.4","commission":"0.01","commissionAsset":"USDT"}"#).unwrap();
    let mut reports = Vec::new();
    tracker.order_response(&scope, &row, &mut reports).unwrap();
    tracker.trade_page(&scope, &Json::array(vec![trade]), &mut reports).unwrap();
    assert!(tracker.complete());
    let witness = tracker.terminal_witness(&scope, &reports).unwrap().unwrap();
    assert_eq!(witness.cumulative_qty, Qty::parse("0.4").unwrap());
    assert_eq!(witness.report.kind, Kind::Expired);
    assert_eq!(witness.report.qty, witness.cumulative_qty);
    assert!(witness.report.native_trade_id.is_none());
}

#[test]
fn recovery_terminal_witness_accepts_a_fully_filled_spot_order_list() {
    let scope = scope(Product::Spot);
    let order = NativeOrder::parse(
        &protocol::approved_venue_order(&approved(Product::Spot), "a"),
        &scope,
    )
    .unwrap();
    let mut tracker = Tracker::new(order);
    tracker.terminal = true;
    tracker.cumulative = Qty::parse("1").unwrap();
    tracker.accounted = tracker.cumulative;
    let mut report = tracker.report(&scope, Kind::Filled, 2000, "binance:order-list");
    report.qty = Qty::parse("1").unwrap();
    report.native_trade_id = Some("15".into());
    let witness = tracker.terminal_witness(&scope, &[report]).unwrap().unwrap();
    assert_eq!(witness.cumulative_qty, tracker.cumulative);
    assert_eq!(witness.report.kind, Kind::Filled);
}

#[test]
fn recovery_order_evidence_rebuilds_trade_and_terminal_from_signed_get_pages() {
    let scope = scope(Product::Spot);
    let core_native = myrmeon_core::native_order::NativeOrder {
        order_type: "LIMIT".into(),
        time_in_force: Some("IOC".into()),
        ..Default::default()
    };
    let order_row = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","transactTime":2000,"fills":[{"tradeId":15,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]}"#.to_string();
    let trade_row = r#"[{"id":15,"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":1997,"price":"99","qty":"1","commission":"0.01","commissionAsset":"BNB"}]"#.to_string();
    let trades = recovered_spot_trades(scope, core_native, order_row, trade_row, "100", "1");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].client_order_id, "fixture-1");
    assert_eq!(trades[0].venue_order_id, "29");
    assert_eq!(trades[0].native_trade_id, "15");
    assert_eq!(trades[0].side, Side::Buy);
    assert_eq!(trades[0].qty, Qty::parse("1").unwrap());
    assert_eq!(trades[0].price, Price::parse("99").unwrap());
    assert_eq!(trades[0].fee, Cash::parse("0.01").unwrap());
    assert_eq!(trades[0].fee_asset.as_ref().map(AssetId::as_str), Some("BNB"));
    assert_eq!(trades[0].at_ns, 1_997_000_000);
}

#[test]
fn recovery_order_evidence_preserves_numeric_fill_sequence() {
    for (first, time) in [(98, 1998), (99, 1998), (99, 1997)] {
        let second = first + 1;
        let terms = myrmeon_core::native_order::NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("IOC".into()),
            ..Default::default()
        };
        let order = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"110","origQty":"2","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"2","status":"FILLED","transactTime":2000}"#;
        let page = format!(r#"[
            {{"id":{first},"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":1997,"price":"100","qty":"1","commission":"0","commissionAsset":"BTC"}},
            {{"id":{second},"orderId":29,"symbol":"BTCUSDT","isBuyer":true,"time":{time},"price":"110","qty":"1","commission":"0","commissionAsset":"BTC"}}
        ]"#);
        let trades = recovered_spot_trades(scope(Product::Spot), terms, order.into(), page, "110", "2");
        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].native_trade_id, first.to_string());
        assert_eq!(trades[1].native_trade_id, second.to_string());
        assert_eq!(trades[0].price, Price::parse("100").unwrap());
        assert_eq!(trades[1].price, Price::parse("110").unwrap());
    }
}

fn recovered_spot_trades(
    scope: Scope,
    core_native: myrmeon_core::native_order::NativeOrder,
    order_row: String,
    trade_row: String,
    limit: &str,
    qty: &str,
) -> Vec<myrmeon_core::simulation::VenueTrade> {
    let (addr, peer) = scripted_order_peer(vec![
        (
            "GET",
            "/api/v3/order",
            vec![("symbol", "BTCUSDT"), ("origClientOrderId", "fixture-1")],
            order_row,
        ),
        (
            "GET",
            "/api/v3/myTrades",
            vec![
                ("symbol", "BTCUSDT"),
                ("orderId", "29"),
                ("fromId", "0"),
                ("limit", "1000"),
            ],
            trade_row,
        ),
    ]);
    let transport = native_client_with_scope(addr, scope, Arc::new(|_| true));
    let mut order = myrmeon_core::oms::OrderEntry::install(
        LogicalOrderId(Digest::of(b"recovery-order")),
        ClientOrderId::new("fixture", 1).unwrap(),
        StrategyId::new("fixture").unwrap(),
        VenueId::new("binance").unwrap(),
        InstrumentId::new("BTCUSDT").unwrap(),
        Product::Spot,
        Side::Buy,
        Price::parse(limit).unwrap(),
        Cash::parse(qty).unwrap(),
        Cash::parse(if qty == "1" { "100" } else { "220" }).unwrap(),
        Cash::ZERO,
        1,
        i64::MAX,
        1,
    );
    order.native_order = Some(core_native);
    let (trades, terminal, activation) =
        super::recovery::recovery_order_evidence(&transport.client, &order).unwrap();
    assert!(activation.is_none());
    let witness = terminal.unwrap();
    assert_eq!(witness.cumulative_qty, Qty::parse(qty).unwrap());
    assert_eq!(witness.report.kind, Kind::Filled);
    assert_eq!(witness.report.venue_order_id, "29");
    peer.join().unwrap();
    trades
}

#[test]
fn recovery_order_evidence_reads_usdm_user_trades_without_reclassifying_them() {
    let scope = scope(Product::Perpetual);
    let core_native = myrmeon_core::native_order::NativeOrder {
        order_type: "LIMIT".into(),
        time_in_force: Some("IOC".into()),
        ..Default::default()
    };
    let order_row = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","positionSide":"BOTH","reduceOnly":false,"updateTime":2010}"#.to_string();
    let trade_row = r#"[{"symbol":"BTCUSDT","orderId":29,"id":103,"price":"99","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"side":"BUY","positionSide":"BOTH"}]"#.to_string();
    let (addr, peer) = scripted_order_peer(vec![
        (
            "GET",
            "/fapi/v1/order",
            vec![("symbol", "BTCUSDT"), ("origClientOrderId", "fixture-1")],
            order_row,
        ),
        (
            "GET",
            "/fapi/v1/userTrades",
            vec![
                ("symbol", "BTCUSDT"),
                ("orderId", "29"),
                ("fromId", "0"),
                ("limit", "1000"),
            ],
            trade_row,
        ),
    ]);
    let transport = native_client_with_scope(addr, scope, Arc::new(|_| true));
    let mut order = myrmeon_core::oms::OrderEntry::install(
        LogicalOrderId(Digest::of(b"recovery-order-perp")),
        ClientOrderId::new("fixture", 1).unwrap(),
        StrategyId::new("fixture").unwrap(),
        VenueId::new("binance").unwrap(),
        InstrumentId::new("BTCUSDT").unwrap(),
        Product::Perpetual,
        Side::Buy,
        Price::parse("100").unwrap(),
        Cash::parse("1").unwrap(),
        Cash::parse("100").unwrap(),
        Cash::ZERO,
        1,
        i64::MAX,
        1,
    );
    order.native_order = Some(core_native);
    let (trades, terminal, activation) =
        super::recovery::recovery_order_evidence(&transport.client, &order).unwrap();
    assert!(activation.is_none());
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].venue_order_id, "29");
    assert_eq!(trades[0].native_trade_id, "103");
    assert_eq!(trades[0].side, Side::Buy);
    assert_eq!(trades[0].fee_asset.as_ref().unwrap().as_str(), "USDT");
    assert_eq!(trades[0].at_ns, 2_010_000_000);
    let witness = terminal.unwrap();
    assert_eq!(witness.product, Product::Perpetual);
    assert_eq!(witness.cumulative_qty, Qty::parse("1").unwrap());
    assert_eq!(witness.report.kind, Kind::Filled);
    peer.join().unwrap();
}

fn native_client(address: SocketAddr) -> Arc<BinanceTransport> {
    native_client_with_sink(address, Product::Spot, Arc::new(|_| true))
}

fn native_client_with_sink(address: SocketAddr, product: Product, sink: Sink) -> Arc<BinanceTransport> {
    native_client_with_scope(address, scope(product), sink)
}

fn native_client_with_scope(address: SocketAddr, scope: Scope, sink: Sink) -> Arc<BinanceTransport> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
        ))
        .unwrap();
    let tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let http = Http {
        standby: Default::default(), read_slot: Default::default(), write_slot: Default::default(),
        target: wire::Target::Controlled(address),
        tls: Arc::new(tls),
        timeout: Duration::from_secs(3),
        runtime: tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .enable_time()
            .build()
            .unwrap(),
    };
    Arc::new(BinanceTransport {
        staged_symbol:Default::default(),
        primary_symbol: scope.instruments.first().unwrap().as_str().to_owned(),
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        capability: "fixture-session".into(),
        client: Arc::new(Client {
            portfolio_http: None,
            credential: None,
            http,
            scope,
            key: Zeroizing::new("local".into()),
            secret: Zeroizing::new("local-fixture".into()),
            recv_window: 5000,
            monitor_capacity: 1,
            active_monitors: AtomicUsize::new(0),
            sink,
            pause_until: Mutex::new(Instant::now()),
            stopping: AtomicBool::new(false),
        }),
    })
}

struct Barrier {
    events: mpsc::Sender<WriterBarrierPoint>,
    resume: Mutex<mpsc::Receiver<()>>,
    partial: bool,
}

#[test]
fn exhausted_reconciliation_capacity_refuses_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let transport = native_client(listener.local_addr().unwrap());
    let occupied = transport.client.reserve_monitor().unwrap();
    let message = protocol::approved_venue_order(&approved(Product::Spot), "fixture-attempt");
    let err = transport
        .send_order(&message, &mut |_| {
            panic!("capacity refused before first write")
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(occupied);
    assert!(transport.client.reserve_monitor().is_ok());
}
impl WriterBarrier for Barrier {
    fn reached(&self, point: WriterBarrierPoint, _: &ApprovedOrderRef) {
        if point == WriterBarrierPoint::BeforeFirstWrite
            || (point == WriterBarrierPoint::Sending && self.partial)
        {
            self.events.send(point).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Boundary {
    Stop,
    StopDuringPrefix,
    Deadline,
    AuthorizationExpiry,
    Prefix,
    CancelOldGrant,
    CancelPrefix,
}

fn owned_cancel(clock: &AuthorityClockHandle) -> myrmeon_core::cancel::CancelIntent {
    use myrmeon_core::core::{
        cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig,
    };
    use myrmeon_core::event::{Action, TransportFact};
    use myrmeon_core::fixed::Bps;
    use myrmeon_core::ids::{
        ChannelId, DecisionKey, DecisionSlot, LogicalRunId, ScopeId, SendAttemptId, TriggerKey,
    };
    use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
    let original = approved(Product::Spot);
    let run = LogicalRunId::new("test-run").unwrap();
    let timeline = TimelineId::new("fixture").unwrap();
    let quote = AssetId::new("USDT").unwrap();
    let funds = Cash::parse("1000").unwrap();
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "fixture",
            "local-risk",
            Mode::LiveControlled,
            "binance",
            "local-account",
            "BTCUSDT",
            Product::Spot,
            &["BTC", "USDT"],
        )
        .unwrap(),
        base: AssetId::new("BTC").unwrap(),
        quote: quote.clone(),
        fee_bps: Bps(10),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(funds),
        client_namespace: "native.fixture".into(),
        logical_run: run.clone(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&quote, funds).unwrap();
    core.allocate(&original.strategy_instance, &quote, funds)
        .unwrap();
    let make = |sequence: u32, action: Action| {
        let cut = cut_ref("binance-BTCUSDT", sequence as u64, &timeline).unwrap();
        let trigger = TriggerKey {
            mode: original.mode,
            logical_run: run.clone(),
            scope: ScopeId::new("binance-BTCUSDT").unwrap(),
            schedule_digest: Digest::of(b"fixture"),
            channel: ChannelId::new("book").unwrap(),
            canonical_occurrence_key: sequence.to_string(),
        };
        let key = DecisionKey {
            strategy_id: original.strategy_instance.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(1),
        };
        proposal_for(
            key,
            trigger,
            cut,
            original.strategy_instance.clone(),
            run.clone(),
            1,
            0,
            vec![action],
        )
    };
    let place = make(
        1,
        Action::PlaceIoc {
            venue: original.venue.clone(),
            instrument: original.instrument.clone(),
            product: original.product,
            side: original.side,
            price: original.price,
            qty: original.qty,
        },
    );
    let logical = &place.cut_ref.logical_time;
    let mono = clock.now();
    let order = core
        .admit(&place, logical, &mono, None)
        .unwrap()
        .order_refs
        .remove(0);
    let fact = TransportFact {
        writer_id: "original".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
        logical_order_id: order.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"place"),
        clock: mono.clone(),
        causal_ref: None,
    };
    core.install_transport_fact(&fact, logical, &mono).unwrap();
    let cancel = make(
        2,
        Action::Cancel {
            venue: original.venue.clone(),
            instrument: original.instrument.clone(),
            target: order.logical_order_id,
        },
    );
    core.admit_decision(&cancel, &cancel.cut_ref.logical_time, &mono, None)
        .unwrap()
        .cancel_intents
        .remove(0)
}

fn exercise_boundary(scenario: Boundary) {
    exercise_boundary_with_market_requirement(scenario, false);
}

fn exercise_boundary_with_market_requirement(scenario: Boundary, require_simulated_market: bool) {
    exercise_boundary_in_mode(scenario, require_simulated_market, Mode::LiveControlled);
}

#[test]
fn official_mode_stop_at_zero_and_partial_write() {
    exercise_boundary_in_mode(Boundary::Stop, false, Mode::Live);
    exercise_boundary_in_mode(Boundary::StopDuringPrefix, false, Mode::Live);
}

fn exercise_boundary_in_mode(scenario: Boundary, require_simulated_market: bool, mode: Mode) {
    let partial = matches!(scenario, Boundary::Prefix | Boundary::CancelPrefix | Boundary::StopDuringPrefix);
    let cancel = matches!(scenario, Boundary::CancelOldGrant | Boundary::CancelPrefix);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (ready, handshake) = mpsc::channel();
    let (prefix_seen, check_prefix) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let cert = CertificateDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost.pem"
        ))
        .unwrap();
        let key = PrivateKeyDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost-test-key.pem"
        ))
        .unwrap();
        let mut tls =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap();
        // A deliberately abandoned order need not read TLS tickets. Suppress tickets so
        // Windows closes the idle connection with FIN rather than RST for unread data.
        tls.send_tls13_tickets = 0;
        let mut tls = ServerConnection::new(Arc::new(tls)).unwrap();
        while tls.is_handshaking() || tls.wants_write() {
            tls.complete_io(&mut stream).unwrap();
        }
        ready.send(()).unwrap();
        let mut bytes = [0u8; 512];
        let n = stream.read(&mut bytes).unwrap();
        if partial {
            assert_eq!(&bytes[..n], &[23]); // first byte of a TLS ApplicationData record
            if scenario == Boundary::StopDuringPrefix {
                prefix_seen.send(()).unwrap();
                let mut tail = Vec::new();
                stream.read_to_end(&mut tail).unwrap();
                assert!(tail.is_empty(), "old TLS application write continued after STOP");
                return n;
            }
            socket2::SockRef::from(&stream)
                .set_linger(Some(Duration::ZERO))
                .unwrap();
        } else {
            assert_eq!(n, 0);
        }
        n
    });
    let (at, checkpoint) = mpsc::channel();
    let (resume, go) = mpsc::channel();
    let barrier = Arc::new(Barrier {
        events: at,
        resume: Mutex::new(go),
        partial,
    });
    let clock = AuthorityClockHandle::new("fixture");
    let mut cfg = GatewayWriterConfig::new(
        "native-test",
        mode,
        "local-account",
        address.to_string(),
    )
    .with_test_barrier(barrier)
    .with_risk_domain(RiskDomainId::new("local-risk").unwrap());
    cfg.initial_auth_generation = 1;
    cfg.require_simulated_market = require_simulated_market;
    let (facts, observed) = mpsc::channel();
    let writer = GatewayWriter::spawn(
        cfg,
        native_client(address),
        clock.clone(),
        Box::new(move |event| {
            if let GatewayEvent::Fact(f) = event {
                facts.send(f.kind).unwrap();
            }
        }),
    );
    let mut order = approved(Product::Spot);
    order.mode = mode;
    if scenario == Boundary::Deadline {
        order.deadline_mono_ns = clock.now().ticks_ns + 500_000_000;
    }
    let authorization_expiry = crate::jsonutil::now_ns() + 2_000_000_000;
    if scenario == Boundary::AuthorizationExpiry {
        order.deadline_mono_ns = clock.now().ticks_ns + 10_000_000_000;
        writer.bind_strategy_lease(&order.strategy_instance, Digest::of(b"reviewed-live-lane"), authorization_expiry);
    }
    if cancel {
        let intent = owned_cancel(&clock);
        assert_eq!(intent.target().strategy_instance, order.strategy_instance);
        assert_eq!(
            writer.submit_cancel(intent, clock.now().ticks_ns),
            crate::gateway::SubmitAttemptOutcome::PendingHandoff
        );
    } else {
        assert!(writer.submit(order.clone(), clock.now().ticks_ns));
    }
    let limit = Duration::from_secs(5);
    assert_eq!(
        checkpoint.recv_timeout(limit).unwrap(),
        WriterBarrierPoint::BeforeFirstWrite
    );
    handshake.recv_timeout(limit).unwrap();
    match scenario {
        Boundary::Stop => {
            writer.stop();
        }
        Boundary::CancelOldGrant => {
            writer.stop_strategy(&order.strategy_instance, "fixture revoke");
            assert_eq!(writer.resume_strategy(&order.strategy_instance), 1);
        }
        Boundary::Deadline => {
            let remaining = order.deadline_mono_ns.saturating_sub(clock.now().ticks_ns);
            std::thread::sleep(Duration::from_nanos(remaining.max(0) as u64 + 1_000_000));
        }
        Boundary::AuthorizationExpiry => {
            let remaining = authorization_expiry.saturating_sub(crate::jsonutil::now_ns());
            std::thread::sleep(Duration::from_nanos(remaining.max(0) as u64 + 1_000_000));
            assert!(!writer.strategy_lease_active(&order.strategy_instance));
        }
        _ => {}
    }
    resume.send(()).unwrap();
    if partial {
        assert_eq!(
            checkpoint.recv_timeout(limit).unwrap(),
            WriterBarrierPoint::Sending
        );
        assert_eq!(
            observed.recv_timeout(limit).unwrap(),
            if cancel {
                TransportKind::CancelWriterStarted
            } else {
                TransportKind::WriterStarted
            }
        );
        if scenario == Boundary::StopDuringPrefix {
            check_prefix.recv_timeout(limit).unwrap();
            writer.stop();
            resume.send(()).unwrap();
            assert_eq!(peer.join().unwrap(), 1);
        } else {
            assert_eq!(peer.join().unwrap(), 1);
            writer.stop();
            resume.send(()).unwrap();
        }
        assert_eq!(
            observed.recv_timeout(limit).unwrap(),
            if cancel {
                TransportKind::CancelPossiblySent
            } else {
                TransportKind::PossiblySent
            }
        );
        println!("P02 {scenario:?}: authenticated TLS peer observed one application ciphertext byte, zero complete requests, possibly-sent");
    } else {
        assert_eq!(
            observed.recv_timeout(limit).unwrap(),
            if cancel {
                TransportKind::CancelProvenNotSent
            } else {
                TransportKind::ProvenNotSent
            }
        );
        assert_eq!(peer.join().unwrap(), 0);
        println!("P02 {scenario:?}: authenticated TLS peer observed 0 application ciphertext bytes, only proven-not-sent");
    }
}

#[test]
fn native_stop_after_tls_before_write_is_zero_prefix() {
    exercise_boundary(Boundary::Stop);
}

#[test]
fn native_reset_after_observed_encrypted_prefix_is_possibly_sent() {
    exercise_boundary(Boundary::Prefix);
}

#[test]
fn native_stop_after_ciphertext_prefix_never_completes_old_request() {
    exercise_boundary(Boundary::StopDuringPrefix);
}

#[test]
fn native_deadline_elapses_after_tls_and_before_zero_byte_write() {
    exercise_boundary(Boundary::Deadline);
}

#[test]
fn reviewed_live_strategy_expiry_after_tls_produces_zero_order_bytes() {
    exercise_boundary_in_mode(Boundary::AuthorizationExpiry, false, Mode::Live);
}

#[test]
fn native_cancel_old_strategy_grant_cannot_write_after_stop_and_resume() {
    exercise_boundary(Boundary::CancelOldGrant);
}

#[test]
fn cancel_in_a_lane_requiring_execution_market_still_reaches_the_stop_fence() {
    exercise_boundary_with_market_requirement(Boundary::CancelOldGrant, true);
}

#[test]
fn native_cancel_reset_after_one_byte_is_possibly_sent() {
    exercise_boundary(Boundary::CancelPrefix);
}


type ExchangeDialogue = (
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str)>,
    String,
);

fn scripted_order_peer(dialogue: Vec<ExchangeDialogue>) -> (SocketAddr, std::thread::JoinHandle<()>) {
    scripted_order_peer_with_hook(dialogue, |_, _| {})
}

fn scripted_order_peer_with_hook(
    dialogue: Vec<ExchangeDialogue>, before_reply: impl Fn(&str, &str) + Send + 'static,
) -> (SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = std::thread::spawn(move || {
        let ca = CertificateDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost.pem"
        ))
        .unwrap();
        let key = PrivateKeyDer::from_pem_slice(include_bytes!(
            "../../tests/binance_fixture/localhost-test-key.pem"
        ))
        .unwrap();
        let config = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![ca], key)
                .unwrap(),
        );
        for (method, path, expected, response) in dialogue {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let tls = ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut stream = BufReader::new(rustls::StreamOwned::new(tls, socket));
            let mut line = String::new();
            let first_read = stream.read_line(&mut line);
            if method == "FENCED" {
                // A fenced child-cancel write must never put a request on the wire. The
                // client dials TLS before it consults the write gate, so the simulated
                // exchange sees a byte-free connection that must then be torn down
                // deterministically. Record exactly which teardown happened; an unknown
                // read error is never accepted as PROVEN-NOT-SENT.
                assert!(
                    line.is_empty(),
                    "FENCED {path}: forbidden request reached the simulated exchange as TLS application data: {line:?}"
                );
                let teardown = match first_read {
                    Ok(0) => "ORDERLY_CLOSE",
                    Err(error) => match error.kind() {
                        io::ErrorKind::UnexpectedEof => "EOF_WITHOUT_CLOSE_NOTIFY",
                        io::ErrorKind::ConnectionReset => "CONNECTION_RESET",
                        // Windows loopback can surface an abruptly reset peer as
                        // WSAECONNABORTED; like ConnectionReset it carries zero bytes.
                        io::ErrorKind::ConnectionAborted => "CONNECTION_ABORTED",
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => panic!(
                            "FENCED {path}: client kept the fenced connection open until the read deadline ({:?}); zero application bytes arrived but the teardown is not deterministic; full error: {error:?}",
                            error.kind()
                        ),
                        other => panic!(
                            "FENCED {path}: unhandled read error kind {other:?} (full error type: {}; full error: {error:?}); cannot accept as PROVEN-NOT-SENT",
                            std::any::type_name_of_val(&error)
                        ),
                    },
                    Ok(read) => panic!(
                        "FENCED {path}: read reported {read} bytes with an empty first line: {line:?}"
                    ),
                };
                if std::env::var_os("MYRMEON_BINANCE_TEST_TAPE").is_some() {
                    eprintln!("FENCED {path} -> {teardown}, zero application bytes");
                }
                continue;
            }
            first_read.unwrap();
            let (verb, rest) = line.split_once(' ').unwrap();
            let (uri, _) = rest.split_once(' ').unwrap();
            let (actual_path, query) = uri.split_once('?').unwrap();
            assert_eq!((verb, actual_path), (method, path));
            let (payload, signature) = query.rsplit_once("&signature=").unwrap();
            assert_eq!(signature, sign(b"local-fixture", payload.as_bytes()));
            let mut fields: BTreeMap<_, _> = payload
                .split('&')
                .map(|item| item.split_once('=').unwrap())
                .collect();
            assert!(fields.remove("timestamp").unwrap().parse::<i64>().unwrap() > 0);
            assert_eq!(fields.remove("recvWindow"), Some("5000"));
            assert_eq!(fields, BTreeMap::from_iter(expected));
            let mut key_seen = false;
            let mut header = String::new();
            loop {
                header.clear();
                assert!(stream.read_line(&mut header).unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                key_seen |= header.trim().eq_ignore_ascii_case("x-mbx-apikey: local");
            }
            assert!(key_seen);
            let status = match Json::parse(&response).ok().and_then(|body| body.int_field("code").ok()) {
                Some(-2011) => "400 Bad Request",
                Some(-1007) => "503 Service Unavailable",
                _ => "200 OK",
            };
            if std::env::var_os("MYRMEON_BINANCE_TEST_TAPE").is_some() {
                eprintln!("{method} {path}?{payload} -> {status} {response}");
            }
            before_reply(method, path);
            write!(stream.get_mut(), "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
            stream.get_mut().flush().unwrap();
        }
    });
    (addr, peer)
}

fn observe_native_execution(
    order: ApprovedOrderRef,
    peer: (SocketAddr, std::thread::JoinHandle<()>),
) -> Vec<myrmeon_core::event::VenueReport> {
    observe_native_reports(order, peer, &[Kind::Filled])
}

fn observe_native_reports(
    order: ApprovedOrderRef,
    peer: (SocketAddr, std::thread::JoinHandle<()>),
    required: &[Kind],
) -> Vec<myrmeon_core::event::VenueReport> {
    let (address, peer) = peer;
    let (sent, reports) = mpsc::channel();
    let mut scope = scope(order.product);
    scope.perp_hedge_mode = order.native_order.as_ref().and_then(|terms| terms.position_side.as_deref())
        .is_some_and(|side| matches!(side, "LONG" | "SHORT"));
    let adapter = native_client_with_scope(address, scope, Arc::new(move |event| sent.send(event).is_ok()));
    let clock = AuthorityClockHandle::new("fixture");
    let mut config = GatewayWriterConfig::new(
        "native-test",
        order.mode,
        "local-account",
        address.to_string(),
    )
    .with_risk_domain(order.domain.clone());
    config.initial_auth_generation = order.auth_generation;
    config.require_simulated_market = false;
    let writer = GatewayWriter::spawn(config, adapter, clock.clone(), Box::new(|_| {}));
    assert!(writer.submit(order, clock.now().ticks_ns));
    let mut result = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !required.iter().all(|kind| result.iter().any(|report: &myrmeon_core::event::VenueReport| report.kind == *kind)) {
        let VenueAdapterEvent::Reports(events) = reports.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap() else {
            panic!("expected native order reports");
        };
        if std::env::var_os("MYRMEON_BINANCE_TEST_TAPE").is_some() {
            for report in &events {
                eprintln!("VENUE_REPORT {}", report.to_json().canonical_string());
            }
        }
        result.extend(events);
    }
    peer.join().unwrap();
    result
}

#[test]
fn stop_loss_spot_routes_native_unpriced_sell_and_reconciles_trade() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.native_order = Some(Terms {
        order_type: "STOP_LOSS".into(),
        trigger_price: Some(Price::parse("97").unwrap()),
        ..Terms::default()
    });
    let row = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"0","stopPrice":"97","origQty":"1","side":"SELL","type":"STOP_LOSS","timeInForce":"GTC","executedQty":"0","status":"NEW","transactTime":2000}"#;
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("type", "STOP_LOSS"), ("stopPrice", "97"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], row.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "29")], row.replace("\"NEW\"", "\"FILLED\"").replace("\"executedQty\":\"0\"", "\"executedQty\":\"1\"")),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "29"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":29,"id":101,"price":"96","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(
        observed.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Filled]
    );
    assert_eq!(observed[1].price, Price::parse("96").unwrap());
    assert_eq!(observed[1].native_trade_id.as_deref(), Some("101"));
}

#[test]
fn usd_m_algo_stop_reconciles_matching_engine_id_without_changing_core_identity() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.native_order = Some(Terms {
        order_type: "STOP".into(),
        time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("99").unwrap()),
        working_type: Some("MARK_PRICE".into()),
        ..Terms::default()
    });
    let parent = r#"{"algoId":77,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP","symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","timeInForce":"GTC","quantity":"1","algoStatus":"NEW","actualOrderId":"","triggerPrice":"99","price":"100","closePosition":false,"reduceOnly":false,"workingType":"MARK_PRICE","updateTime":2000}"#;
    let peer = scripted_order_peer(vec![
        ("POST", ALGO_PATH, vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("quantity", "1"), ("type", "STOP"), ("timeInForce", "GTC"), ("triggerPrice", "99"), ("workingType", "MARK_PRICE"), ("price", "100"), ("clientAlgoId", "fixture-1"), ("algoType", "CONDITIONAL"), ("positionSide", "BOTH"), ("reduceOnly", "false"), ("newOrderRespType", "ACK")], parent.into()),
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], parent.replace("\"NEW\"", "\"TRIGGERED\"").replace("\"actualOrderId\":\"\"", "\"actualOrderId\":\"29\"")),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "29")], r#"{"symbol":"BTCUSDT","clientOrderId":"venue-generated","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","positionSide":"BOTH","reduceOnly":false,"updateTime":2010}"#.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "29"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":29,"id":103,"price":"99","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"side":"BUY","positionSide":"BOTH"}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(
        observed.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Filled]
    );
    assert!(observed
        .iter()
        .all(|event| event.venue_order_id == "algo:77"));
    assert_eq!(observed[1].native_trade_id.as_deref(), Some("103"));
}

#[test]
fn stop_loss_limit_spot_preserves_independent_trigger_price_and_resting_limit() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.price = Price::parse("96").unwrap();
    order.native_order = Some(Terms {
        order_type: "STOP_LOSS_LIMIT".into(),
        time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("97").unwrap()),
        trailing_delta: Some(50),
        ..Terms::default()
    });
    let row = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":31,"price":"96","stopPrice":"97","trailingDelta":50,"origQty":"1","side":"SELL","type":"STOP_LOSS_LIMIT","timeInForce":"GTC","executedQty":"0","status":"NEW","transactTime":2000}"#;
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("type", "STOP_LOSS_LIMIT"), ("timeInForce", "GTC"), ("stopPrice", "97"), ("trailingDelta", "50"), ("price", "96"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], row.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "31")], row.replace("\"NEW\"", "\"FILLED\"").replace("\"executedQty\":\"0\"", "\"executedQty\":\"1\"")),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "31"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":31,"id":102,"price":"96.5","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(
        observed.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Filled]
    );
    assert_eq!(observed[1].price, Price::parse("96.5").unwrap());
}

#[test]
fn usd_m_algo_cancel_targets_pending_parent_or_correlated_triggered_child() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.native_order = Some(Terms {
        order_type: "STOP".into(),
        time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("99").unwrap()),
        ..Terms::default()
    });
    let frame = protocol::approved_venue_order(&order, "attempt");
    let mut tracked = Tracker::new(NativeOrder::parse(&frame, &scope(Product::Perpetual)).unwrap());
    tracked.restore_identity("algo:77").unwrap();
    let parent = r#"{"algoId":77,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP","symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","timeInForce":"GTC","quantity":"1","algoStatus":"NEW","actualOrderId":"","triggerPrice":"99","price":"100","closePosition":false,"reduceOnly":false,"updateTime":2000}"#;
    let parent_key = vec![("clientAlgoId", "fixture-1")];
    let (addr, thread) = scripted_order_peer(vec![
        ("GET", ALGO_PATH, parent_key.clone(), parent.into()),
        ("DELETE", ALGO_PATH, parent_key.clone(), r#"{"algoId":77,"clientAlgoId":"fixture-1","code":"200","msg":"success"}"#.into()),
        ("GET", ALGO_PATH, parent_key, parent.replace("\"NEW\"", "\"TRIGGERED\"").replace("\"actualOrderId\":\"\"", "\"actualOrderId\":\"29\"")),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "29")], ACTIVE_CHILD.into()),
        ("DELETE", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "29")], r#"{"symbol":"BTCUSDT","clientOrderId":"venue-generated","orderId":29,"executedQty":"0.1","status":"CANCELED"}"#.into()),
    ]);
    let adapter = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    for _ in 0..2 {
        let mut written = 0;
        adapter
            .client
            .cancel_algo(&mut tracked, &mut |write| {
                let n = write()?;
                written += n;
                Ok(n)
            })
            .unwrap();
        assert!(written > 0);
    }
    thread.join().unwrap();
}


const ACTIVE_CHILD: &str = r#"{"symbol":"BTCUSDT","clientOrderId":"venue-generated","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"GTC","executedQty":"0.1","status":"PARTIALLY_FILLED","positionSide":"BOTH","reduceOnly":false,"updateTime":2010}"#;

#[test]
fn usd_m_cancel_race_rechecks_parent_and_active_child_before_retry() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.native_order = Some(Terms {
        order_type: "STOP".into(), time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("99").unwrap()),
        ..Terms::default()
    });
    let frame = protocol::approved_venue_order(&order, "attempt");
    let mut tracked = Tracker::new(NativeOrder::parse(&frame, &scope(Product::Perpetual)).unwrap());
    let parent = r#"{"algoId":77,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP","symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","timeInForce":"GTC","quantity":"1","algoStatus":"NEW","actualOrderId":"","triggerPrice":"99","price":"100","closePosition":false,"reduceOnly":false,"updateTime":2000}"#;
    let parent_key = vec![("clientAlgoId", "fixture-1")];
    let child_key = vec![("symbol", "BTCUSDT"), ("orderId", "29")];
    let (addr, thread) = scripted_order_peer(vec![
        ("GET", ALGO_PATH, parent_key.clone(), parent.into()),
        ("DELETE", ALGO_PATH, parent_key.clone(), r#"{"code":-2011,"msg":"Unknown order sent."}"#.into()),
        ("GET", ALGO_PATH, parent_key, parent.replace("\"NEW\"", "\"TRIGGERED\"").replace("\"actualOrderId\":\"\"", "\"actualOrderId\":\"29\"")),
        ("GET", "/fapi/v1/order", child_key.clone(), ACTIVE_CHILD.into()),
        ("DELETE", "/fapi/v1/order", child_key, r#"{"symbol":"BTCUSDT","clientOrderId":"venue-generated","orderId":29,"executedQty":"0.1","status":"CANCELED"}"#.into()),
    ]);
    let adapter = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    adapter.client.cancel_algo(&mut tracked, &mut |write| write()).unwrap();
    thread.join().unwrap();
}

#[test]
fn spot_fixed_quantity_market_buy_carries_quote_cap_and_accounts_partial_expiry() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.reserved_cash = Cash::parse("60").unwrap();
    order.native_order = Some(Terms {
        order_type: "MARKET".into(), quote_notional_limit: Some(Cash::parse("60").unwrap()),
        ..Terms::default()
    });
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("quantity", "1"), ("type", "MARKET"), ("quoteNotionalLimit", "60"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":32,"price":"0","origQty":"1","quoteNotionalLimit":"60","side":"BUY","type":"MARKET","timeInForce":"GTC","executedQty":"0.5","status":"EXPIRED","expiryReason":"INSUFFICIENT_QUOTE_NOTIONAL_LIMIT","transactTime":2000}"#.into()),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "32"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":32,"id":105,"price":"120","qty":"0.5","quoteQty":"60","commission":"0","commissionAsset":"USDT","time":2010,"isBuyer":true}]"#.into()),
    ]);
    let observed = observe_native_reports(order, peer, &[Kind::Expired, Kind::PartiallyFilled]);
    assert_eq!(observed.iter().filter(|event| event.kind == Kind::Unknown).count(), 0);
    let fill = observed.iter().find(|event| event.kind == Kind::PartiallyFilled).unwrap();
    assert_eq!(fill.qty, Qty::parse("0.5").unwrap());
    assert_eq!(fill.price, Price::parse("120").unwrap());
}


const ABOVE_CLIENT: &str = "oleab2143f69fa0f4c4510f468278a5c";
const BELOW_CLIENT: &str = "ol2744bf9d5715fdaabac77de52c184b";

fn approved_sell_oco() -> ApprovedOrderRef {
    use myrmeon_core::native_order::{NativeOrder as Terms, OcoLeg};
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.native_order = Some(Terms {
        order_type: "OCO".into(),
        above: Some(Box::new(OcoLeg {
            order_type: "LIMIT_MAKER".into(), price: Some(Price::parse("110").unwrap()),
            time_in_force: None, trigger_price: None, trailing_delta: None, iceberg_qty: None,
        })),
        below: Some(Box::new(OcoLeg {
            order_type: "STOP_LOSS_LIMIT".into(), price: Some(Price::parse("95").unwrap()),
            time_in_force: Some("GTC".into()), trigger_price: Some(Price::parse("96").unwrap()),
            trailing_delta: None, iceberg_qty: None,
        })),
        ..Terms::default()
    });
    order
}

#[test]
fn spot_oco_places_both_legs_and_settles_under_one_list_identity() {
    let list = format!(r#"{{"symbol":"BTCUSDT","orderListId":42,"listClientOrderId":"fixture-1","contingencyType":"OCO","listOrderStatus":"EXECUTING","transactionTime":2000,"orders":[{{"symbol":"BTCUSDT","orderId":33,"clientOrderId":"{ABOVE_CLIENT}"}},{{"symbol":"BTCUSDT","orderId":34,"clientOrderId":"{BELOW_CLIENT}"}}]}}"#);
    let last = format!(r#"{{"symbol":"BTCUSDT","orderId":34,"orderListId":42,"clientOrderId":"{BELOW_CLIENT}","price":"95","stopPrice":"96","origQty":"1","side":"SELL","type":"STOP_LOSS_LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","updateTime":2010}}"#);
    let peer = scripted_order_peer(vec![
        ("POST", order_list::OCO_PATH, vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("listClientOrderId", "fixture-1"), ("aboveClientOrderId", ABOVE_CLIENT), ("belowClientOrderId", BELOW_CLIENT), ("newOrderRespType", "RESULT"), ("aboveType", "LIMIT_MAKER"), ("abovePrice", "110"), ("belowType", "STOP_LOSS_LIMIT"), ("belowPrice", "95"), ("belowStopPrice", "96"), ("belowTimeInForce", "GTC")], list),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "33")], r#"{"symbol":"BTCUSDT","orderId":33,"orderListId":42,"clientOrderId":"venue-cancel-id","price":"110","origQty":"1","side":"SELL","type":"LIMIT_MAKER","timeInForce":"GTC","executedQty":"0","status":"CANCELED","updateTime":2009}"#.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "34")], last),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "34"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":34,"id":106,"price":"96","qty":"1","quoteQty":"96","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(approved_sell_oco(), peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::Filled]);
    assert!(observed.iter().all(|event| event.venue_order_id == "oco:42" && event.client_order_id == "fixture-1"));
    assert_eq!(observed[1].native_trade_id.as_deref(), Some("106"));
}

#[test]
fn spot_oco_cancels_the_list_through_the_existing_write_fence() {
    let frame = protocol::approved_venue_order(&approved_sell_oco(), "attempt");
    let mut tracked = Tracker::new(NativeOrder::parse(&frame, &scope(Product::Spot)).unwrap());
    tracked.restore_identity("oco:42").unwrap();
    let alias = "cx17069af7a7ed24a301457d8a45523e";
    let (addr, thread) = scripted_order_peer(vec![
        ("DELETE", order_list::LIST_PATH, vec![("symbol", "BTCUSDT"), ("listClientOrderId", "fixture-1"), ("orderListId", "42"), ("newClientOrderId", alias)], format!(r#"{{"symbol":"BTCUSDT","orderListId":42,"listClientOrderId":"{alias}","contingencyType":"OCO","listOrderStatus":"ALL_DONE","transactionTime":2000}}"#)),
    ]);
    let adapter = native_client(addr);
    let mut written = 0;
    adapter.client.cancel_order_list(&tracked, &mut |write| {
        let n = write()?;
        written += n;
        Ok(n)
    }).unwrap();
    assert!(written > 0);
    thread.join().unwrap();
}


#[test]
fn spot_market_buy_by_quote_amount_uses_signed_gross_and_real_base_units() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.qty = Qty::ZERO;
    order.reserved_cash = Cash::parse("60.01").unwrap();
    order.buy_budget = Some(BuyBudget { max_principal: Cash::parse("60").unwrap(), total: order.reserved_cash });
    order.native_order = Some(Terms {
        order_type: "MARKET".into(), quote_order_qty: Some(Cash::parse("60").unwrap()),
        ..Terms::default()
    });
    let good = protocol::approved_venue_order(&order, "attempt");
    assert!(NativeOrder::parse(&good, &scope(Product::Spot)).is_ok());
    assert!(NativeOrder::parse(&good.clone().set("quote_budget", Json::object().set("total", Json::str("62")).set("max_principal", Json::str("61"))), &scope(Product::Spot)).is_err());
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("type", "MARKET"), ("quoteOrderQty", "60"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":35,"price":"0","origQty":"0","origQuoteOrderQty":"60","side":"BUY","type":"MARKET","timeInForce":"GTC","executedQty":"0.75","status":"FILLED","transactTime":2000}"#.into()),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "35"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":35,"id":107,"price":"80","qty":"0.75","quoteQty":"60","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":true}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::Filled]);
    assert_eq!(observed[1].qty, Qty::parse("0.75").unwrap());
    assert_eq!(observed[1].gross_quote, Some(Cash::parse("60").unwrap()));
}


#[test]
fn spot_sor_reconciles_allocation_and_trade_with_distinct_ids() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.native_order = Some(Terms {
        order_type: "LIMIT".into(), time_in_force: Some("IOC".into()), sor: Some(true),
        ..Terms::default()
    });
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/sor/order", vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("quantity", "1"), ("price", "100"), ("timeInForce", "IOC"), ("type", "LIMIT"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":36,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","usedSor":true,"transactTime":2000,"fills":[{"tradeId":-1,"allocId":7},{"tradeId":7}]}"#.into()),
        ("GET", "/api/v3/myAllocations", vec![("symbol", "BTCUSDT"), ("orderId", "36"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","allocationType":"SOR","allocationId":7,"orderId":36,"orderListId":-1,"price":"99","qty":"0.4","quoteQty":"39.6","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":true,"isAllocator":false}]"#.into()),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "36"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":36,"id":7,"price":"100","qty":"0.6","quoteQty":"60","commission":"0.02","commissionAsset":"USDT","time":2011,"isBuyer":true}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::PartiallyFilled, Kind::Filled]);
    assert_eq!(observed[1].native_trade_id.as_deref(), Some("sor:7"));
    assert_eq!(observed[2].native_trade_id.as_deref(), Some("7"));
    assert_eq!(observed[1].qty.checked_add(observed[2].qty).unwrap(), Qty::parse("1").unwrap());
}


#[test]
fn spot_peg_sell_passes_quote_book_instructions_without_valuation_price() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.native_order = Some(Terms {
        order_type: "LIMIT".into(), time_in_force: Some("IOC".into()),
        peg_price_type: Some("MARKET_PEG".into()), peg_offset_type: Some("PRICE_LEVEL".into()),
        peg_offset_value: Some(2), ..Terms::default()
    });
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("type", "LIMIT"), ("timeInForce", "IOC"), ("pegPriceType", "MARKET_PEG"), ("pegOffsetType", "PRICE_LEVEL"), ("pegOffsetValue", "2"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":37,"price":"0","pegPriceType":"MARKET_PEG","pegOffsetType":"PRICE_LEVEL","pegOffsetValue":2,"peggedPrice":"98","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","transactTime":2000}"#.into()),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "37"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":37,"id":108,"price":"98","qty":"1","quoteQty":"98","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed[1].price, Price::parse("98").unwrap());
}

#[test]
fn usd_m_price_match_reduce_only_child_is_a_limit_with_venue_selected_price() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.side = Side::Sell;
    order.perp_options = PerpOrderOptions::reduce_only();
    order.native_order = Some(Terms {
        order_type: "STOP".into(), time_in_force: Some("GTC".into()),
        trigger_price: Some(Price::parse("99").unwrap()), price_match: Some("OPPONENT".into()),
        ..Terms::default()
    });
    let parent = r#"{"algoId":78,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP","symbol":"BTCUSDT","side":"SELL","positionSide":"BOTH","timeInForce":"GTC","quantity":"1","algoStatus":"NEW","actualOrderId":"","triggerPrice":"99","price":"0","closePosition":false,"reduceOnly":true,"priceMatch":"OPPONENT","updateTime":2000}"#;
    let peer = scripted_order_peer(vec![
        ("POST", ALGO_PATH, vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("type", "STOP"), ("timeInForce", "GTC"), ("triggerPrice", "99"), ("priceMatch", "OPPONENT"), ("clientAlgoId", "fixture-1"), ("algoType", "CONDITIONAL"), ("positionSide", "BOTH"), ("reduceOnly", "true"), ("newOrderRespType", "ACK")], parent.into()),
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], parent.replace("\"NEW\"", "\"TRIGGERED\"").replace("\"actualOrderId\":\"\"", "\"actualOrderId\":\"38\"")),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "38")], r#"{"symbol":"BTCUSDT","clientOrderId":"venue-generated","orderId":38,"price":"98","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","positionSide":"BOTH","reduceOnly":true,"updateTime":2010}"#.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "38"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":38,"id":109,"price":"98","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"side":"SELL","positionSide":"BOTH"}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed[1].price, Price::parse("98").unwrap());
    assert_eq!(observed[1].venue_order_id, "algo:78");
}


#[test]
fn spot_oto_remains_open_after_working_fill_until_pending_fill_settles() {
    use myrmeon_core::native_order::{NativeOrder as Terms, OcoLeg};
    const WORKING: &str = "ol7e03f6250f928a6e2350d869e13f71";
    const PENDING: &str = "ol8eb84840dbb0d540edf8815531aa68";
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.qty = Qty::parse("2").unwrap();
    order.native_order = Some(Terms {
        order_type: "OTO".into(), working_qty: Some(Qty::parse("1").unwrap()), pending_qty: Some(Qty::parse("1").unwrap()),
        working: Some(Box::new(OcoLeg {order_type: "LIMIT".into(), price: Some(Price::parse("105").unwrap()), time_in_force: Some("GTC".into()), trigger_price: None, trailing_delta: None, iceberg_qty: None})),
        pending: Some(Box::new(OcoLeg {order_type: "MARKET".into(), price: None, time_in_force: None, trigger_price: None, trailing_delta: None, iceberg_qty: None})),
        ..Terms::default()
    });
    let list = format!(r#"{{"symbol":"BTCUSDT","orderListId":43,"listClientOrderId":"fixture-1","contingencyType":"OTO","listOrderStatus":"EXECUTING","transactionTime":2000,"orders":[{{"symbol":"BTCUSDT","orderId":40,"clientOrderId":"{WORKING}"}},{{"symbol":"BTCUSDT","orderId":41,"clientOrderId":"{PENDING}"}}]}}"#);
    let working = format!(r#"{{"symbol":"BTCUSDT","orderId":40,"orderListId":43,"clientOrderId":"{WORKING}","price":"105","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","updateTime":2009}}"#);
    let pending = format!(r#"{{"symbol":"BTCUSDT","orderId":41,"orderListId":43,"clientOrderId":"{PENDING}","price":"0","origQty":"1","side":"SELL","type":"MARKET","timeInForce":"GTC","executedQty":"0","status":"PENDING_NEW","updateTime":2009}}"#);
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/orderList/oto", vec![("symbol", "BTCUSDT"), ("listClientOrderId", "fixture-1"), ("newOrderRespType", "RESULT"), ("workingSide", "SELL"), ("pendingSide", "SELL"), ("workingQuantity", "1"), ("pendingQuantity", "1"), ("workingType", "LIMIT"), ("workingClientOrderId", WORKING), ("workingPrice", "105"), ("workingTimeInForce", "GTC"), ("pendingType", "MARKET"), ("pendingClientOrderId", PENDING)], list),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "40")], working),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "40"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":40,"id":110,"price":"105","qty":"1","quoteQty":"105","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "41")], pending.clone()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "41")], pending.replace("\"PENDING_NEW\"", "\"FILLED\"").replace("\"executedQty\":\"0\"", "\"executedQty\":\"1\"")),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "41"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":41,"id":111,"price":"104","qty":"1","quoteQty":"104","commission":"0.01","commissionAsset":"USDT","time":2011,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::PartiallyFilled, Kind::Filled]);
    assert!(observed.iter().all(|event| event.venue_order_id == "oto:43"));
}

#[test]
fn spot_otoco_uses_native_oto_contingency_and_shared_quantity_for_pending_pair() {
    use myrmeon_core::native_order::OcoLeg;
    const WORKING: &str = "ol13d9cdc613e7f14eb0e67769f368a1";
    const ABOVE: &str = "ol2a14a01419aec69f0edb0f500fedd5";
    const BELOW: &str = "ol4a3408f192f5888c43eae9ef6fde2b";
    let mut order = approved_sell_oco();
    order.qty = Qty::parse("2").unwrap();
    let terms = order.native_order.as_mut().unwrap();
    terms.order_type = "OTOCO".into();
    terms.working_qty = Some(Qty::parse("1").unwrap());
    terms.pending_qty = Some(Qty::parse("1").unwrap());
    terms.working = Some(Box::new(OcoLeg {order_type: "LIMIT".into(), price: Some(Price::parse("105").unwrap()), time_in_force: Some("GTC".into()), trigger_price: None, trailing_delta: None, iceberg_qty: None}));
    let list = format!(r#"{{"symbol":"BTCUSDT","orderListId":44,"listClientOrderId":"fixture-1","contingencyType":"OTO","listOrderStatus":"EXECUTING","transactionTime":2000,"orders":[{{"symbol":"BTCUSDT","orderId":42,"clientOrderId":"{WORKING}"}},{{"symbol":"BTCUSDT","orderId":43,"clientOrderId":"{ABOVE}"}},{{"symbol":"BTCUSDT","orderId":44,"clientOrderId":"{BELOW}"}}]}}"#);
    let working = format!(r#"{{"symbol":"BTCUSDT","orderId":42,"orderListId":44,"clientOrderId":"{WORKING}","price":"105","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","updateTime":2009}}"#);
    let below = format!(r#"{{"symbol":"BTCUSDT","orderId":44,"orderListId":44,"clientOrderId":"{BELOW}","price":"95","stopPrice":"96","origQty":"1","side":"SELL","type":"STOP_LOSS_LIMIT","timeInForce":"GTC","executedQty":"1","status":"FILLED","updateTime":2010}}"#);
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/orderList/otoco", vec![("symbol", "BTCUSDT"), ("listClientOrderId", "fixture-1"), ("newOrderRespType", "RESULT"), ("workingSide", "SELL"), ("pendingSide", "SELL"), ("workingQuantity", "1"), ("pendingQuantity", "1"), ("workingType", "LIMIT"), ("workingClientOrderId", WORKING), ("workingPrice", "105"), ("workingTimeInForce", "GTC"), ("pendingAboveType", "LIMIT_MAKER"), ("pendingAboveClientOrderId", ABOVE), ("pendingAbovePrice", "110"), ("pendingBelowType", "STOP_LOSS_LIMIT"), ("pendingBelowClientOrderId", BELOW), ("pendingBelowPrice", "95"), ("pendingBelowStopPrice", "96"), ("pendingBelowTimeInForce", "GTC")], list),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "42")], working),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "42"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":42,"id":112,"price":"105","qty":"1","quoteQty":"105","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}]"#.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "43")], r#"{"symbol":"BTCUSDT","orderId":43,"orderListId":44,"clientOrderId":"venue-cancel-id","price":"110","origQty":"1","side":"SELL","type":"LIMIT_MAKER","timeInForce":"GTC","executedQty":"0","status":"CANCELED","updateTime":2009}"#.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", "44")], below),
        ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", "44"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":44,"id":113,"price":"96","qty":"1","quoteQty":"96","commission":"0.01","commissionAsset":"USDT","time":2011,"isBuyer":false}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::PartiallyFilled, Kind::Filled]);
    assert!(observed.iter().all(|event| event.venue_order_id == "otoco:44"));
}


#[test]
fn usd_m_hedge_close_uses_position_side_and_omits_forbidden_reduce_only_field() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.side = Side::Sell;
    order.perp_options = PerpOrderOptions::reduce_only();
    order.native_order = Some(Terms {
        order_type: "LIMIT".into(), time_in_force: Some("IOC".into()),
        position_side: Some("LONG".into()), ..Terms::default()
    });
    let frame = protocol::approved_venue_order(&order, "attempt");
    let mut hedge = scope(Product::Perpetual);
    hedge.perp_hedge_mode = true;
    assert!(NativeOrder::parse(&frame, &scope(Product::Perpetual)).is_err());
    assert!(NativeOrder::parse(&protocol::approved_venue_order(&approved(Product::Perpetual), "attempt"), &hedge).is_err());
    assert!(NativeOrder::parse(&frame, &hedge).is_ok());
    let peer = scripted_order_peer(vec![
        ("POST", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("type", "LIMIT"), ("timeInForce", "IOC"), ("price", "100"), ("quantity", "1"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "RESULT"), ("positionSide", "LONG")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":45,"price":"100","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","positionSide":"LONG","reduceOnly":false,"updateTime":2000}"#.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "45"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":45,"id":114,"price":"101","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"side":"SELL","positionSide":"LONG"}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed.iter().map(|event| event.kind).collect::<Vec<_>>(), [Kind::Accepted, Kind::Filled]);
    assert_eq!(observed[1].native_trade_id.as_deref(), Some("114"));
}

#[test]
fn usd_m_live_write_readiness_requires_signed_match_of_position_mode() {
    let (addr, thread) = scripted_order_peer(vec![
        ("GET", "/fapi/v1/positionSide/dual", vec![], r#"{"dualSidePosition":true}"#.into()),
        ("GET", "/fapi/v1/positionSide/dual", vec![], r#"{"dualSidePosition":false}"#.into()),
        ("GET", "/fapi/v1/positionSide/dual", vec![], r#"{"dualSidePosition":false}"#.into()),
        ("GET", "/fapi/v1/positionSide/dual", vec![], r#"{"dualSidePosition":true}"#.into()),
    ]);
    let mut hedge = scope(Product::Perpetual);
    hedge.perp_hedge_mode = true;
    let adapter = native_client_with_scope(addr, hedge, Arc::new(|_| true));
    assert!(adapter.client.verify_position_mode().is_ok());
    assert!(adapter.client.verify_position_mode().is_err());
    let one_way = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    assert!(one_way.client.verify_position_mode().is_ok());
    assert!(one_way.client.verify_position_mode().is_err());
    thread.join().unwrap();
}


fn approved_estimated_usdm(order_type: &str, qty: &str, price_match: Option<&str>) -> ApprovedOrderRef {
    use myrmeon_core::native_order::NativeOrder as Terms;
    use myrmeon_core::perp_execution::PerpEstimate;
    let mut order = approved(Product::Perpetual);
    order.qty = Qty::parse(qty).unwrap();
    order.perp_estimate = Some(PerpEstimate {price: order.price, cut_digest: Digest::of(b"local-visible-depth"), authority_ref: "fixture-opening-policy".into()});
    order.native_order = Some(Terms {
        order_type: order_type.into(), time_in_force: price_match.map(|_| "GTC".into()),
        price_match: price_match.map(str::to_owned), ..Terms::default()
    });
    order
}

#[test]
fn usdm_execution_market_open_settles_over_estimate_without_sending_a_price() {
    let order = approved_estimated_usdm("MARKET", "1", None);
    let mut no_estimate = order.clone();
    no_estimate.perp_estimate = None;
    assert!(NativeOrder::parse(&protocol::approved_venue_order(&no_estimate, "attempt"), &scope(Product::Perpetual)).is_err());
    let mut downgrade = order.clone();
    downgrade.native_order = None;
    assert!(NativeOrder::parse(&protocol::approved_venue_order(&downgrade, "attempt"), &scope(Product::Perpetual)).is_err());
    let peer = scripted_order_peer(vec![
        ("POST", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("quantity", "1"), ("type", "MARKET"), ("newClientOrderId", "fixture-1"), ("positionSide", "BOTH"), ("reduceOnly", "false"), ("newOrderRespType", "RESULT")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":51,"price":"0","origQty":"1","side":"BUY","type":"MARKET","timeInForce":"GTC","executedQty":"1","status":"FILLED","positionSide":"BOTH","reduceOnly":false,"updateTime":2000}"#.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "51"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":51,"id":201,"price":"123","qty":"1","commission":"0.07","commissionAsset":"USDT","time":2010,"side":"BUY","positionSide":"BOTH"}]"#.into()),
    ]);
    let observed = observe_native_execution(order, peer);
    assert_eq!(observed[0].price, Price::ZERO);
    assert_eq!(observed[1].price, Price::parse("123").unwrap());
}

#[test]
fn usdm_execution_price_match_reconciles_three_units_before_confirming_residual_price() {
    let order = approved_estimated_usdm("LIMIT", "10", Some("OPPONENT"));
    let looked_up = r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":52,"price":"110","priceMatch":"OPPONENT","origQty":"10","side":"BUY","type":"LIMIT","timeInForce":"GTC","executedQty":"3","status":"PARTIALLY_FILLED","positionSide":"BOTH","reduceOnly":false,"updateTime":2000}"#;
    let peer = scripted_order_peer(vec![
        ("POST", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("side", "BUY"), ("quantity", "10"), ("type", "LIMIT"), ("timeInForce", "GTC"), ("priceMatch", "OPPONENT"), ("newClientOrderId", "fixture-1"), ("positionSide", "BOTH"), ("reduceOnly", "false"), ("newOrderRespType", "RESULT")], looked_up.replace("\"110\"", "\"130\"")),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "52")], looked_up.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "52"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":52,"id":202,"price":"109","qty":"3","commission":"0.07","commissionAsset":"USDT","time":1999,"side":"BUY","positionSide":"BOTH"}]"#.into()),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "52")], looked_up.replace("PARTIALLY_FILLED", "CANCELED")),
    ]);
    let observed = observe_native_reports(order, peer, &[Kind::Canceled]);
    assert_eq!(observed.iter().map(|r| (r.kind, r.qty, r.price)).collect::<Vec<_>>(), [
        (Kind::Accepted, Qty::ZERO, Price::ZERO),
        (Kind::PartiallyFilled, Qty::parse("3").unwrap(), Price::parse("109").unwrap()),
        (Kind::Accepted, Qty::ZERO, Price::parse("110").unwrap()),
        (Kind::Canceled, Qty::parse("3").unwrap(), Price::parse("100").unwrap()),
    ]);
    assert!(observed.iter().all(|r| r.venue_order_id == "52"));
}

fn approved_close_usdm() -> ApprovedOrderRef {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Perpetual);
    order.side = Side::Sell;
    order.perp_options = PerpOrderOptions::close_only();
    order.close_authority_ref = Some("fixture-authorized-whole-long-side".into());
    order.native_order = Some(Terms {
        order_type: "STOP_MARKET".into(), trigger_price: Some(Price::parse("97").unwrap()),
        close_position: Some(true), ..Terms::default()
    });
    order
}

const CLOSE_PARENT: &str = r#"{"algoId":88,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP_MARKET","symbol":"BTCUSDT","side":"SELL","positionSide":"BOTH","timeInForce":"GTC","quantity":"0","algoStatus":"NEW","actualOrderId":"","triggerPrice":"97","price":"0","closePosition":true,"reduceOnly":false,"updateTime":2000}"#;
const CLOSE_CHILD: &str = r#"{"symbol":"BTCUSDT","clientOrderId":"venue-close-child","orderId":53,"price":"0","origQty":"1.4","side":"SELL","type":"MARKET","timeInForce":"GTC","executedQty":"1.1","status":"CANCELED","positionSide":"BOTH","reduceOnly":true,"updateTime":2010}"#;

fn triggered_close() -> String {
    CLOSE_PARENT.replace("NEW", "TRIGGERED").replace("\"actualOrderId\":\"\"", "\"actualOrderId\":\"53\"")
}

#[test]
fn offline_close_recovery_keeps_verified_child_quantity_separate_from_parent_and_trades() {
    let approved = approved_close_usdm();
    let mut order = myrmeon_core::oms::OrderEntry::install(
        LogicalOrderId(Digest::of(b"recovery-close")), ClientOrderId::new("fixture", 1).unwrap(),
        StrategyId::new("fixture").unwrap(), approved.venue.clone(), approved.instrument.clone(),
        Product::Perpetual, Side::Sell, approved.price, Cash::parse("1").unwrap(),
        Cash::ZERO, Cash::ZERO, 1, i64::MAX, 1,
    );
    order.native_order = approved.native_order;
    order.close_authority_ref = approved.close_authority_ref;
    order.venue_order_id = Some("algo:88".into());
    let read = |order: &myrmeon_core::oms::OrderEntry| {
        let (addr, peer) = scripted_order_peer(vec![
            ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], triggered_close()),
            ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "53")], CLOSE_CHILD.into()),
            ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "53"), ("fromId", "0"), ("limit", "1000")],
                r#"[{"symbol":"BTCUSDT","orderId":53,"id":203,"price":"96","qty":"1.1","commission":"0.07","commissionAsset":"USDT","time":2009,"side":"SELL","positionSide":"BOTH"}]"#.into()),
        ]);
        let transport = native_client_with_scope(addr, scope(Product::Perpetual), Arc::new(|_| true));
        let result = super::recovery::recovery_order_evidence(&transport.client, order);
        peer.join().unwrap();
        result
    };
    let (trades, terminal, activation) = read(&order).unwrap();
    let child = activation.unwrap();
    assert_eq!(child.venue_order_id, "algo:88");
    assert_eq!(child.qty, Qty::parse("1.4").unwrap());
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].qty, Qty::parse("1.1").unwrap());
    assert_eq!(terminal.unwrap().cumulative_qty, trades[0].qty);
    order.close_activation_qty = Some(Cash::parse("1.3").unwrap());
    assert!(read(&order).is_err());
    order.close_activation_qty = None;
    order.close_authority_ref = None;
    assert!(read(&order).is_err());
}

#[test]
fn usdm_execution_close_position_keeps_its_parent_and_waits_for_late_child_fills() {
    let peer = scripted_order_peer(vec![
        ("GET", "/fapi/v3/positionRisk", vec![("symbol", "BTCUSDT")], r#"[{"symbol":"BTCUSDT","positionSide":"BOTH","positionAmt":"1"}]"#.into()),
        ("POST", ALGO_PATH, vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("type", "STOP_MARKET"), ("triggerPrice", "97"), ("clientAlgoId", "fixture-1"), ("algoType", "CONDITIONAL"), ("positionSide", "BOTH"), ("closePosition", "true"), ("newOrderRespType", "ACK")], r#"{"code":-1007,"msg":"execution status unknown"}"#.into()),
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], triggered_close()),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "53")], CLOSE_CHILD.into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "53"), ("fromId", "0"), ("limit", "1000")], "[]".into()),
        ("GET", "/fapi/v1/userTrades", vec![("symbol", "BTCUSDT"), ("orderId", "53"), ("fromId", "0"), ("limit", "1000")], r#"[{"symbol":"BTCUSDT","orderId":53,"id":203,"price":"96","qty":"1.1","commission":"0.07","commissionAsset":"USDT","time":2009,"side":"SELL","positionSide":"BOTH"}]"#.into()),
    ]);
    let observed = observe_native_reports(approved_close_usdm(), peer, &[Kind::Canceled]);
    assert_eq!(observed.iter().map(|r| (r.kind, r.qty)).collect::<Vec<_>>(), [
        // Neither the parent identity alone nor an unverified cumulative
        // fill can clear UNKNOWN. Only the confirmed child can activate it.
        (Kind::Unknown, Qty::ZERO),
        (Kind::Accepted, Qty::parse("1.4").unwrap()), (Kind::Unknown, Qty::ZERO),
        (Kind::PartiallyFilled, Qty::parse("1.1").unwrap()),
        (Kind::Canceled, Qty::parse("1.1").unwrap()),
    ]);
    assert_eq!(observed[1].provenance, "binance:close-child");
    assert!(observed.iter().skip(1).all(|r| r.venue_order_id == "algo:88"));
}

#[test]
fn usdm_execution_close_cancel_race_targets_same_active_child_above_original_anchor() {
    let order = approved_close_usdm();
    let frame = protocol::approved_venue_order(&order, "attempt");
    let mut tracked = Tracker::new(NativeOrder::parse(&frame, &scope(Product::Perpetual)).unwrap());
    tracked.restore_identity("algo:88").unwrap();
    let (addr, thread) = scripted_order_peer(vec![
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], CLOSE_PARENT.into()),
        ("DELETE", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], r#"{"code":-2011,"msg":"Unknown order sent."}"#.into()),
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], triggered_close()),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "53")], CLOSE_CHILD.replace("CANCELED", "PARTIALLY_FILLED")),
        ("DELETE", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "53")], CLOSE_CHILD.into()),
    ]);
    let adapter = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    adapter.client.cancel_algo(&mut tracked, &mut |write| write()).unwrap();
    thread.join().unwrap();
}


#[test]
fn usdm_execution_close_rejects_mismatched_signed_anchor_before_order_write() {
    let order = approved_close_usdm();
    let mut no_authority = order.clone();
    no_authority.close_authority_ref = None;
    let frame_without_authority = protocol::approved_venue_order(&no_authority, "attempt");
    assert!(NativeOrder::parse(&frame_without_authority, &scope(Product::Perpetual)).is_err());
    let frame = protocol::approved_venue_order(&order, "attempt");
    let (addr, thread) = scripted_order_peer(vec![
        ("GET", "/fapi/v3/positionRisk", vec![("symbol", "BTCUSDT")], r#"[{"symbol":"BTCUSDT","positionSide":"BOTH","positionAmt":"-1"}]"#.into()),
    ]);
    let adapter = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    let result = adapter.send_order(&frame, &mut |_| panic!("unauthorized close write"));
    assert!(result.unwrap_err().to_string().contains("differs from the approved close anchor"));
    thread.join().unwrap();
}

#[test]
fn usdm_execution_close_race_does_not_write_child_after_fence_closes() {
    let order = approved_close_usdm();
    let frame = protocol::approved_venue_order(&order, "attempt");
    let mut tracked = Tracker::new(NativeOrder::parse(&frame, &scope(Product::Perpetual)).unwrap());
    tracked.restore_identity("algo:88").unwrap();
    let fenced = Arc::new(AtomicBool::new(false));
    let peer_fence = Arc::clone(&fenced);
    let (addr, thread) = scripted_order_peer_with_hook(vec![
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], CLOSE_PARENT.into()),
        ("DELETE", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], r#"{"code":-2011,"msg":"Unknown order sent."}"#.into()),
        ("GET", ALGO_PATH, vec![("clientAlgoId", "fixture-1")], triggered_close()),
        ("GET", "/fapi/v1/order", vec![("symbol", "BTCUSDT"), ("orderId", "53")], CLOSE_CHILD.replace("CANCELED", "PARTIALLY_FILLED")),
        ("FENCED", "/fapi/v1/order", vec![], String::new()),
    ], move |method, path| {
        if method == "GET" && path == "/fapi/v1/order" {
            peer_fence.store(true, Ordering::Release);
        }
    });
    let adapter = native_client_with_sink(addr, Product::Perpetual, Arc::new(|_| true));
    let result = adapter.client.cancel_algo(&mut tracked, &mut |write| {
        if fenced.load(Ordering::Acquire) { Err(io::ErrorKind::PermissionDenied.into()) } else { write() }
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    thread.join().unwrap();
}

#[test]
fn identified_open_order_reconfirms_once_after_each_unknown_episode() {
    let scope = scope(Product::Spot);
    let frame = protocol::approved_venue_order(&approved(Product::Spot), "attempt");
    let mut tracker = Tracker::new(NativeOrder::parse(&frame, &scope).unwrap());
    tracker.native_id = Some(41);
    let mut rows = Vec::new();
    for _ in 0..2 {
        tracker.unknown_reported = true;
        tracker.confirm_recovered_status(&scope, &mut rows);
        tracker.confirm_recovered_status(&scope, &mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, Kind::Accepted);
        assert_eq!(rows[0].venue_order_id, "41");
        assert!(!tracker.unknown_reported);
        rows.clear();
    }
    tracker.unknown_reported = true;
    tracker.cumulative = Qty::parse("0.5").unwrap();
    tracker.confirm_recovered_status(&scope, &mut rows);
    assert!(rows.is_empty() && tracker.unknown_reported);
}

#[test]
fn identity_only_reply_is_valid_for_post_but_not_status_recovery() {
    let scope = scope(Product::Spot);
    let frame = protocol::approved_venue_order(&approved(Product::Spot), "attempt");
    let mut tracker = Tracker::new(NativeOrder::parse(&frame, &scope).unwrap());
    let ack = Json::object().set("symbol", Json::str("BTCUSDT"))
        .set("clientOrderId", Json::str("fixture-1"))
        .set("orderId", Json::int(41)).set("updateTime", Json::int(2000));
    let mut reports = Vec::new();
    tracker.order_response(&scope, &ack, &mut reports).unwrap();
    assert_eq!(reports[0].kind, Kind::Accepted);
    reports.clear();
    tracker.unknown_reported = true;
    assert!(tracker.order_query_response(&scope, &ack, &mut reports).is_err());
    assert!(reports.is_empty() && tracker.unknown_reported);
}

#[test]
fn terminal_status_with_partial_trade_page_keeps_unknown_until_last_fill() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    let mut order = approved(Product::Spot);
    order.side = Side::Sell;
    order.native_order = Some(Terms {
        order_type: "STOP_LOSS".into(),
        trigger_price: Some(Price::parse("97").unwrap()),
        ..Terms::default()
    });
    let first = r#"{"symbol":"BTCUSDT","orderId":29,"id":101,"price":"96","qty":"0.4","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}"#;
    let last = first.replace("101", "102").replace("0.4", "0.6");
    let trade_query = vec![("symbol", "BTCUSDT"), ("orderId", "29"), ("fromId", "0"), ("limit", "1000")];
    let peer = scripted_order_peer(vec![
        ("POST", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "1"), ("type", "STOP_LOSS"), ("stopPrice", "97"), ("newClientOrderId", "fixture-1"), ("newOrderRespType", "FULL")], r#"{"code":-1007,"msg":"execution status unknown"}"#.into()),
        ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("origClientOrderId", "fixture-1")], r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"0","stopPrice":"97","origQty":"1","side":"SELL","type":"STOP_LOSS","timeInForce":"GTC","executedQty":"1","status":"FILLED","updateTime":2010}"#.into()),
        ("GET", "/api/v3/myTrades", trade_query.clone(), format!("[{first}]")),
        ("GET", "/api/v3/myTrades", trade_query, format!("[{first},{last}]")),
    ]);
    let reports = observe_native_execution(order, peer);
    assert_eq!(reports.iter().map(|r| (r.kind, r.native_trade_id.as_deref())).collect::<Vec<_>>(), [
        (Kind::Unknown, None), (Kind::PartiallyFilled, Some("101")),
        (Kind::Unknown, None), (Kind::Filled, Some("102")),
    ]);
    assert_eq!(reports[1].qty, Qty::parse("0.4").unwrap());
    assert_eq!(reports[3].qty, Qty::parse("0.6").unwrap());
}

#[test]
fn published_symbol_preserves_original_cancel_scope_and_product_specific_terms() {
    use myrmeon_core::native_order::NativeOrder as Terms;
    for product in [Product::Spot, Product::Perpetual] {
        let adapter = native_client_with_scope(
            "127.0.0.1:1".parse().unwrap(),
            scope(product),
            Arc::new(|_| true),
        );
        let scope = &adapter.client.scope;
        let first = approved(product);
        let mut second = approved(product);
        second.instrument = InstrumentId::new("ETHUSDT").unwrap();
        second.client_order_id = ClientOrderId::new("fixture", 2).unwrap();
        second.qty = Qty::parse("0.25").unwrap();
        second.side = Side::Sell;
        if product == Product::Perpetual {
            second.perp_options = PerpOrderOptions::reduce_only();
        } else {
            second.native_order = Some(Terms {
                order_type: "MARKET".into(),
                ..Default::default()
            });
        }
        let frame = protocol::approved_venue_order(&second, "attempt-2");
        assert!(NativeOrder::parse(&frame, scope).is_err());
        assert!(adapter.publish_symbol(&second.instrument).is_err());
        // Stand in for checked metadata. No account or market requests.
        *adapter.staged_symbol.lock().unwrap() =
            Some((second.instrument.clone(), "ETH".into(), None));
        adapter.publish_symbol(&second.instrument).unwrap();
        adapter.publish_symbol(&second.instrument).unwrap();
        assert_eq!(scope.symbols().unwrap().len(), 2);
        let order = NativeOrder::parse(&frame, scope).unwrap();
        let query = RequestSpec::place(product, &order).unwrap().signed_query(b"fixture", 5, 5000);
        assert!(query.starts_with("symbol=ETHUSDT&side=SELL&quantity=0.25&"));
        if product == Product::Spot {
            assert!(query.contains("&type=MARKET&"));
            assert!(!query.contains("&price=") && !query.contains("&reduceOnly="));
        } else {
            assert!(query.contains("&positionSide=BOTH&reduceOnly=true&"));
        }
        let original = NativeOrder::parse(&protocol::approved_venue_order(&first, "attempt-1"), scope).unwrap();
        let cancel = RequestSpec::cancel(product, &original.instrument, &original.client).unwrap();
        assert!(cancel.signed_query(b"fixture", 6, 5000).starts_with("symbol=BTCUSDT&origClientOrderId="));
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
pub(crate) fn t16_spot_peer() -> (Arc<BinanceTransport>, std::thread::JoinHandle<()>) {
    // A stale reply for the primary symbol followed by the correct retry.
    let script = ["BTCUSDT", "ETHUSDT"].into_iter().map(|symbol| {
        let response = Json::object().set("symbol", Json::str(symbol))
            .set("discount", Json::object().set("enabledForAccount", Json::Bool(false))
                .set("enabledForSymbol", Json::Bool(false)));
        ("GET", "/api/v3/account/commission", vec![("symbol", "ETHUSDT")], response.canonical_string())
    }).collect();
    let (addr, peer) = scripted_order_peer(script);
    (native_client(addr), peer)
}

#[test]
fn precision_public_levels_and_market_filters_are_exact() {
    let mut grid = crate::market_adapter::SymbolRules {
        price_tick: Some("1e-8".into()), qty_step: Some("0.00000001000".into()),
        max_qty: Some("184467440737.095516150".into()), ..Default::default()
    };
    let level = myrmeon_core::event::Level { price: Price::from_raw(1), qty: Qty::from_raw(u64::MAX) };
    grid.validate_levels(&[level], &[]).unwrap();
    grid.max_qty = Some("184467440737.09551616".into());
    assert!(grid.validate_levels(&[], &[]).unwrap_err().to_string().contains("maxQty=184467440737.09551616"));
    let row = Json::parse(r#"{"filters":[
        {"filterType":"PRICE_FILTER","minPrice":"1e-8","maxPrice":"100","tickSize":"1e-8"},
        {"filterType":"LOT_SIZE","stepSize":"1e-8","minQty":"0","maxQty":"100"},
        {"filterType":"MARKET_LOT_SIZE","stepSize":"0","minQty":"0","maxQty":"184467440737.09551616"}
    ]}"#).unwrap();
    assert!(precision::Limits::parse(&row).err().unwrap().to_string().contains("MARKET_LOT_SIZE.maxQty"));
}

#[test]
fn precision_refresh_is_symbol_local_and_preserves_existing_cancel_scope() {
    for product in [Product::Spot, Product::Perpetual] {
        let adapter = native_client_with_scope("127.0.0.1:1".parse().unwrap(), scope(product), Arc::new(|_| true));
        let scope = &adapter.client.scope;
        let btc = InstrumentId::new("BTCUSDT").unwrap();
        let eth = InstrumentId::new("ETHUSDT").unwrap();
        for (id, base) in [(&btc, "BTC"), (&eth, "ETH")] {
            scope.extra.write().unwrap().insert(id.clone(), (base.into(), Some(Arc::new(TradingRules {
                order_types: vec!["LIMIT".into()], maker_fee_supported: true, ..Default::default()
            }))));
        }
        let _busy = adapter.client.reserve_monitor().unwrap();
        let send = |id: &InstrumentId| {
            let mut order = approved(product);
            order.instrument = id.clone();
            adapter.send_order(&protocol::approved_venue_order(&order, "precision"), &mut |_| panic!("unexpected write")).unwrap_err()
        };
        let update = |tick: &str, step: &str, cap: &str| {
            let row = Json::parse(r#"{"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING",
                "filters":[{"filterType":"PRICE_FILTER","minPrice":"1e-8","maxPrice":"92233720368.54775807","tickSize":"TICK"},
                {"filterType":"LOT_SIZE","stepSize":"STEP","minQty":"0.0000000100","maxQty":"CAP"}]}"#
                .replace("TICK",tick).replace("STEP",step).replace("CAP",cap).as_str()).unwrap();
            precision::refresh(scope, &btc, &Json::object().set("symbols", Json::array(vec![row]))).unwrap();
        };
        let max = "184467440737.09551615";
        update("1e-8", "1e-8", max);
        assert_eq!(send(&btc).kind(), io::ErrorKind::WouldBlock);
        for tick in ["1e-9", "1e-10", "1e-12"] {
            update(tick, "1e-8", max);
            let error = send(&btc).to_string();
            assert!(error.contains(tick) && error.contains("tickSize") && error.contains("0.00000001"), "{error}");
            assert_eq!(send(&eth).kind(), io::ErrorKind::WouldBlock);
            assert!(scope.includes(&btc));
            assert!(RequestSpec::cancel(product, &btc, &approved(product).client_order_id).is_ok());
        }
        update("1e-8", "1e-9", max);
        assert!(send(&btc).to_string().contains("stepSize"));
        update("1e-8", "1e-8", "184467440737.09551616");
        assert!(send(&btc).to_string().contains("maxQty"));
        update("0.0000000100", "1e-8", max);
        assert_eq!(send(&btc).kind(), io::ErrorKind::WouldBlock);
        assert!(precision::Limits::parse(&Json::object()).err().unwrap().to_string().contains("tickSize=<missing>"));
    }
}

#[test]
fn t16_published_spot_orders_use_their_own_price_and_quantity_grid() {
    let adapter = native_client("127.0.0.1:1".parse().unwrap());
    let rules = |symbol: &str, tick: &str, step: &str| TradingRules {
        grid: crate::market_adapter::SymbolRules {
            symbol: symbol.into(),
            price_tick: Some(tick.into()),
            qty_step: Some(step.into()),
            ..Default::default()
        },
        order_types: vec!["LIMIT".into()],
        maker_fee_supported: true,
        ..Default::default()
    };
    let btc = InstrumentId::new("BTCUSDT").unwrap();
    let eth = InstrumentId::new("ETHUSDT").unwrap();
    adapter.client.scope.extra.write().unwrap().insert(btc.clone(),
        ("BTC".into(), Some(Arc::new(rules("BTCUSDT", "0.01", "0.01")))));
    // The controlled endpoint never loads public exchangeInfo. Supply the
    // checked result at the same staging boundary as a live symbol.
    *adapter.staged_symbol.lock().unwrap() = Some((
        eth.clone(), "ETH".into(), Some(Arc::new(rules("ETHUSDT", "0.5", "0.1"))),
    ));
    adapter.publish_symbol(&eth).unwrap();

    // Hold the only monitor. Grid-valid orders stop before the socket is opened.
    let _occupied = adapter.client.reserve_monitor().unwrap();
    let check = |id: &InstrumentId, price, qty| {
        let mut order = approved(Product::Spot);
        order.instrument = id.clone();
        order.price = Price::parse(price).unwrap();
        order.qty = Qty::parse(qty).unwrap();
        let frame = protocol::approved_venue_order(&order, "t16");
        adapter.send_order(&frame, &mut |_| panic!("unexpected write")).unwrap_err()
    };
    for (price, qty) in [("100.01", "1"), ("100", "1.01")] {
        assert_eq!(check(&btc, price, qty).kind(), io::ErrorKind::WouldBlock);
        let error = check(&eth, price, qty);
        assert!(error.to_string().contains("outside exchange grid"), "{error}");
    }
    assert_eq!(check(&eth, "100.5", "1.1").kind(), io::ErrorKind::WouldBlock);
}
