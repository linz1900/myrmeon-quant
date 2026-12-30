//! Original-order rejection requires identity, terms and independently checked zero execution.
use super::*;
use myrmeon_core::{
    event::VenueReport,
    native_order::NativeOrder as Terms,
    oms::{OrderEntry, OrderState, BINANCE_VERIFIED_ALGO_REJECTION, BINANCE_VERIFIED_ZERO_REJECTION},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Spot,
    Usdm,
    Parent,
}
use Route::*;

impl Route {
    fn product(self) -> Product {
        if self == Spot {
            Product::Spot
        } else {
            Product::Perpetual
        }
    }

    fn approval(self) -> ApprovedOrderRef {
        let mut order = approved(self.product());
        if self == Parent {
            order.native_order = Some(Terms {
                order_type: "STOP".into(),
                time_in_force: Some("GTC".into()),
                working_type: Some("MARK_PRICE".into()),
                trigger_price: Some(Price::parse("99").unwrap()),
                ..Default::default()
            });
        }
        order
    }

    fn tracker(self) -> Tracker {
        let order = NativeOrder::parse(
            &protocol::approved_venue_order(&self.approval(), "a"),
            &scope(self.product()),
        )
        .unwrap();
        Tracker::new(order)
    }

    fn row(self) -> Json {
        if self == Parent {
            return Json::parse(r#"{"algoId":77,"clientAlgoId":"fixture-1","algoType":"CONDITIONAL","orderType":"STOP","symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","timeInForce":"GTC","quantity":"1","algoStatus":"REJECTED","actualOrderId":"","actualPrice":"0.0000","triggerTime":0,"triggerPrice":"99","price":"100","closePosition":false,"reduceOnly":false,"workingType":"MARK_PRICE","updateTime":2010}"#).unwrap();
        }
        let base = Json::parse(r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,"price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"IOC","executedQty":"0","status":"REJECTED","updateTime":2010}"#).unwrap();
        if self == Spot {
            base.set("orderListId", Json::int(-1))
                .set("cummulativeQuoteQty", Json::str("0"))
        } else {
            base.set("positionSide", Json::str("BOTH"))
                .set("reduceOnly", Json::Bool(false))
                .set("cumQuote", Json::str("0"))
        }
    }

    fn path(self) -> &'static str {
        if self == Parent {
            ALGO_PATH
        } else {
            order_path(self.product()).unwrap()
        }
    }

    fn post(self, row: Json) -> ExchangeDialogue {
        let mut fields = vec![
            ("symbol", "BTCUSDT"),
            ("side", "BUY"),
            ("quantity", "1"),
            ("price", "100"),
        ];
        if self == Parent {
            fields.extend([
                ("type", "STOP"),
                ("timeInForce", "GTC"),
                ("triggerPrice", "99"),
                ("workingType", "MARK_PRICE"),
                ("clientAlgoId", "fixture-1"),
                ("algoType", "CONDITIONAL"),
                ("newOrderRespType", "ACK"),
            ]);
        } else {
            fields.extend([
                ("type", "LIMIT"),
                ("timeInForce", "IOC"),
                ("newClientOrderId", "fixture-1"),
                ("newOrderRespType", if self == Spot { "FULL" } else { "RESULT" }),
            ]);
        }
        if self != Spot {
            fields.extend([("positionSide", "BOTH"), ("reduceOnly", "false")]);
        }
        ("POST", self.path(), fields, row.canonical_string())
    }

    fn get(self, by_id: bool, row: Json) -> ExchangeDialogue {
        let fields = if self == Parent {
            vec![("clientAlgoId", "fixture-1")]
        } else {
            vec![
                ("symbol", "BTCUSDT"),
                if by_id {
                    ("orderId", "29")
                } else {
                    ("origClientOrderId", "fixture-1")
                },
            ]
        };
        ("GET", self.path(), fields, row.canonical_string())
    }

    fn query(self, tracker: &mut Tracker, row: &Json, reports: &mut Vec<VenueReport>) -> Result<()> {
        let scope = scope(self.product());
        if self == Parent {
            tracker.algo_response(&scope, row, reports, true)
        } else {
            tracker.order_query_response(&scope, row, reports)
        }
    }

    fn verify(self, report: &VenueReport) {
        assert_eq!(report.kind, Kind::Rejected);
        assert_eq!(
            report.venue_order_id,
            if self == Parent { "algo:77" } else { "29" }
        );
        assert_eq!(report.client_order_id, "fixture-1");
        assert_eq!(
            report.provenance,
            if self == Parent {
                BINANCE_VERIFIED_ALGO_REJECTION
            } else {
                BINANCE_VERIFIED_ZERO_REJECTION
            }
        );
        assert_eq!(report.time.ticks_ns, 2_010_000_000);
        assert_eq!(
            (report.qty, report.price, report.fee),
            (Qty::ZERO, Price::ZERO, Cash::ZERO)
        );
        assert!(report.gross_quote.is_none() && report.native_trade_id.is_none());
    }
}

fn absent(mut row: Json, key: &str) -> Json {
    let Json::Object(ref mut fields) = row else {
        unreachable!()
    };
    assert!(fields.remove(key).is_some());
    row
}

fn three_unit_order(route: Route) -> ApprovedOrderRef {
    let mut order = route.approval();
    order.qty = Qty::parse("3").unwrap();
    order.reserved_cash = Cash::parse("300").unwrap();
    order
}

fn three_unit_tracker(route: Route) -> Tracker {
    let order = protocol::approved_venue_order(&three_unit_order(route), "a");
    Tracker::new(NativeOrder::parse(&order, &scope(route.product())).unwrap())
}

fn observed(route: Route, status: &str, qty: &str, quote: &str) -> Json {
    route.row()
        .set("orderId", Json::int(77))
        .set("origQty", Json::str("3"))
        .set("status", Json::str(status))
        .set("executedQty", Json::str(qty))
        .set(if route == Spot { "cummulativeQuoteQty" } else { "cumQuote" }, Json::str(quote))
}

fn unit_trade(id: i64) -> Json {
    Json::parse(r#"{"orderId":77,"symbol":"BTCUSDT","side":"BUY","positionSide":"BOTH","isBuyer":true,"price":"99","qty":"1","quoteQty":"99","commission":"0.01","commissionAsset":"USDT","time":2011}"#)
        .unwrap().set("id", Json::int(id))
}

fn history(route: Route, rows: Vec<Json>) -> ExchangeDialogue {
    ("GET", if route == Spot { "/api/v3/myTrades" } else { "/fapi/v1/userTrades" },
        vec![("symbol", "BTCUSDT"), ("orderId", "77"), ("fromId", "0"), ("limit", "1000")],
        Json::array(rows).canonical_string())
}

#[test]
fn signed_denial_retains_two_units_until_complete_history_on_both_monitors() {
    for route in [Spot, Usdm] {
        let mut post = route.post(observed(route, "NEW", "0", "0"));
        post.2[2] = ("quantity", "3");
        let get = |row| {
            let mut request = route.get(true, row);
            request.2[1] = ("orderId", "77");
            request
        };
        let peer = scripted_order_peer(vec![
            post,
            get(observed(route, "REJECTED", "2", "0")),
            get(observed(route, "CANCELED", "1", "99")),
            get(observed(route, "CANCELED", "2", "198")),
            history(route, vec![unit_trade(101), unit_trade(102)]),
        ]);
        let rows = observe_native_reports(three_unit_order(route), peer, &[Kind::Canceled]);
        assert_eq!(rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [Kind::Accepted, Kind::Unknown, Kind::PartiallyFilled, Kind::PartiallyFilled, Kind::Canceled]);
        assert!(rows.iter().all(|r| r.venue_order_id == "77"));
        assert_eq!(rows[2].native_trade_id.as_deref(), Some("101"));
        assert_eq!(rows[3].native_trade_id.as_deref(), Some("102"));
        assert_eq!(rows[4].qty, Qty::parse("2").unwrap());
    }
}

#[test]
fn partial_trade_before_denial_retains_native_quote_without_changing_reports() {
    for route in [Usdm, Spot] {
        let bound = |row| {
            let mut request = route.get(true, row);
            request.2[1] = ("orderId", "77");
            request
        };
        let (addr, peer) = scripted_order_peer(vec![
            route.get(false, observed(route, "PARTIALLY_FILLED", "1", "99")),
            history(route, vec![unit_trade(101)]),
            bound(observed(route, "REJECTED", "2", "198")),
            bound(observed(route, "CANCELED", "2", "198")),
            history(route, vec![unit_trade(101), unit_trade(102)]),
        ]);
        let adapter = native_client_with_sink(addr, route.product(), Arc::new(|_| panic!("unexpected report")));
        let client = &adapter.client;
        let mut tracked = three_unit_tracker(route);
        let mut rows = vec![];
        client.poll(&mut tracked, &mut rows).unwrap();
        assert_eq!(tracked.accounted, Qty::parse("1").unwrap());
        assert!(client.poll(&mut tracked, &mut rows).is_err());
        assert_eq!((tracked.cumulative, tracked.accounted), (Qty::parse("1").unwrap(), Qty::parse("1").unwrap()));
        assert!(!tracked.complete() && rows.len() == 2);
        client.poll(&mut tracked, &mut rows).unwrap();
        tracked.flush_confirmed_reports(&client.scope, &mut rows);
        assert!(tracked.complete());
        assert_eq!(rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [Kind::Accepted, Kind::PartiallyFilled, Kind::PartiallyFilled, Kind::Canceled]);
        assert_eq!(rows[1].native_trade_id.as_deref(), Some("101"));
        assert_eq!(rows[2].native_trade_id.as_deref(), Some("102"));
        assert_eq!(rows[3].qty, Qty::parse("2").unwrap());
        assert!(rows.iter().all(|r| r.gross_quote.is_none()));
        peer.join().unwrap();
    }
}

#[test]
fn denial_minima_cannot_shrink_across_rebuilds_or_be_paid_by_duplicate_trades() {
    for route in [Spot, Usdm] {
        let mut first = three_unit_tracker(route);
        let mut rows = vec![];
        for evidence in [
            observed(route, "REJECTED", "2.000000000", "0"),
            observed(route, "REJECTED", "0", "198.000000000"),
            observed(route, "REJECTED", "1", "99"),
        ] {
            assert!(route.query(&mut first, &evidence, &mut rows).is_err());
        }
        let mut transferred = three_unit_tracker(route);
        transferred.apply_rejection_constraints(first.rejection_constraints());
        let mut rebuilt = three_unit_tracker(route);
        rebuilt.retain_rejection_constraints(&transferred);
        let quote = if route == Spot { "cummulativeQuoteQty" } else { "cumQuote" };
        let scope = scope(route.product());
        for tracked in [&mut first, &mut transferred, &mut rebuilt] {
            let mut rows = vec![];
            for status in ["PARTIALLY_FILLED", "CANCELED", "EXCHANGE_CANCELED", "EXPIRED", "EXPIRED_IN_MATCH"] {
                for bad in [
                    observed(route, status, "1", "198"),
                    observed(route, status, "2", "197.99999999"),
                    absent(observed(route, status, "2", "198"), quote),
                    observed(route, status, "2", "198").set("orderId", Json::int(78)),
                ] {
                    assert!(route.query(tracked, &bad, &mut rows).is_err());
                }
            }
            assert!(tracked.trade_page(&scope, &Json::array(vec![unit_trade(101)]), &mut rows).is_err());
            assert!(rows.is_empty() && !tracked.complete() && tracked.native_id.is_none());
            assert_eq!((tracked.cumulative, tracked.accounted), (Qty::ZERO, Qty::ZERO));
            route.query(tracked, &observed(route, "CANCELED", "2", "198"), &mut rows).unwrap();
            for payment in ["198", "198.00000001"] {
                let page = Json::array(vec![unit_trade(101).set("quoteQty", Json::str(payment))]);
                assert!(tracked.trade_page(&scope, &page, &mut rows).is_err());
                assert!(!tracked.complete() && tracked.accounted.is_zero() && rows.len() == 1);
            }
            for bad in [
                absent(unit_trade(102), "quoteQty"),
                unit_trade(102).set("quoteQty", Json::str("98.99999999")),
                unit_trade(102).set("quoteQty", Json::str("99.00000001")),
                unit_trade(102).set("quoteQty", Json::str("invalid")),
            ] {
                assert!(tracked.trade_page(&scope, &Json::array(vec![unit_trade(101), bad]), &mut rows).is_err());
                tracked.flush_confirmed_reports(&scope, &mut rows);
                assert!(!tracked.complete() && tracked.accounted.is_zero());
                assert_eq!(rows.iter().map(|r| r.kind).collect::<Vec<_>>(), [Kind::Accepted]);
            }
            let duplicate = Json::array(vec![unit_trade(101), unit_trade(101)]);
            tracked.trade_page(&scope, &duplicate, &mut rows).unwrap();
            tracked.flush_confirmed_reports(&scope, &mut rows);
            assert!(!tracked.complete() && tracked.accounted == Qty::parse("1").unwrap());
            let complete = Json::array(vec![unit_trade(101), unit_trade(102)]);
            tracked.trade_page(&scope, &complete, &mut rows).unwrap();
            tracked.flush_confirmed_reports(&scope, &mut rows);
            assert!(tracked.complete());
            assert_eq!(rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
                [Kind::Accepted, Kind::PartiallyFilled, Kind::PartiallyFilled, Kind::Canceled]);
            assert!(rows.iter().all(|r| r.gross_quote.is_none()));
            assert_eq!(rows[3].qty, Qty::parse("2").unwrap());
        }
    }
}

#[test]
fn unquantifiable_denial_cannot_be_displaced_by_positive_status() {
    for route in [Spot, Usdm] {
        for (key, value) in [
            ("executedQty", Json::str("2.000000001")),
            ("executedQty", Json::str("18446744073709551616")),
            ("cumQty", Json::Null),
            ("cumulativeQuoteQty", Json::str("-1")),
            ("cumQuote", Json::str("unavailable")),
            ("cummulativeQuoteQty", Json::int(99)),
            ("avgPrice", Json::str("99")),
            ("fills", Json::array(vec![Json::object()])),
        ] {
            let mut tracker = three_unit_tracker(route);
            let bad = observed(route, "REJECTED", "0", "0").set(key, value);
            let mut rows = vec![];
            assert!(route.query(&mut tracker, &bad, &mut rows).is_err());
            let mut fresh = three_unit_tracker(route);
            fresh.retain_rejection_constraints(&tracker);
            for status in ["CANCELED", "FILLED"] {
                let later = observed(route, status, "3", "297");
                assert!(route.query(&mut fresh, &later, &mut rows).is_err(), "{route:?} {key}");
                assert!(!fresh.complete() && rows.is_empty() && fresh.native_id.is_none());
            }
        }
    }
}

#[test]
fn cold_incomplete_denial_constrains_resumed_spot_until_signed_totals_and_trades_agree() {
    let a = three_unit_order(Spot);
    let mut order = OrderEntry::install(
        a.logical_order_id, a.client_order_id, a.strategy_instance, a.venue, a.instrument,
        a.product, a.side, a.price, Cash::from(a.qty), a.reserved_cash, Cash::ZERO, 1, i64::MAX, 1,
    );
    order.state = OrderState::Unknown;
    let mut startup = StartupConstraints::default();
    let cold = absent(observed(Spot, "REJECTED", "2", "197"), "updateTime");
    let (addr, peer) = scripted_order_peer(vec![Spot.get(false, cold)]);
    let collector = native_client(addr);
    let result = recovery::collect_orders_with_constraints(
        &collector.client, [&order].into_iter(), &mut startup,
    );
    assert_eq!(result.orders[0].state, crate::recovery::RecoveryOrderState::Unknown);
    assert!(result.orders[0].venue_order_id.is_none());
    assert!(result.evidence.trades.is_empty() && result.evidence.terminals.is_empty());
    peer.join().unwrap();

    let final_row = observed(Spot, "CANCELED", "2", "198");
    let mut bound = Spot.get(true, final_row.clone());
    bound.2[1] = ("orderId", "77");
    let mut regressed = bound.clone();
    regressed.3 = observed(Spot, "CANCELED", "2", "197").canonical_string();
    let (addr, peer) = scripted_order_peer(vec![
        Spot.get(false, observed(Spot, "CANCELED", "1", "198")),
        Spot.get(false, observed(Spot, "CANCELED", "2", "196")),
        Spot.get(false, final_row),
        history(Spot, vec![unit_trade(101), unit_trade(102).set("quoteQty", Json::str("98"))]),
        regressed,
        bound,
        history(Spot, vec![unit_trade(101), unit_trade(102)]),
    ]);
    let adapter = native_client(addr);
    let client = &adapter.client;
    let mut tracker = recovery::recovery_tracker(&client.scope, &order).unwrap();
    tracker.constrain_resumed_rejection(&order);
    let mut initial = recovery::InitialSpotRead::for_order(&order, &tracker).unwrap();
    startup.apply(&client.scope, &order, &mut tracker, Some(&mut initial)).unwrap();
    for attempt in 0..4 {
        assert!(initial.poll(client, &mut tracker).is_err());
        assert!(!tracker.complete() && tracker.accounted.is_zero());
        assert_eq!(tracker.native_id, (attempt >= 2).then_some(77));
        initial.reset(&client.scope, &mut tracker).unwrap();
    }
    let rows = initial.poll(client, &mut tracker).unwrap().unwrap();
    assert!(tracker.complete());
    assert_eq!(rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [Kind::PartiallyFilled, Kind::PartiallyFilled, Kind::Canceled]);
    assert_eq!(rows[2].qty, Qty::parse("2").unwrap());
    assert_eq!(rows[2].venue_order_id, "77");
    peer.join().unwrap();
}

fn unresolved(route: Route, row: Json) {
    let mut tracker = route.tracker();
    let mut reports = Vec::new();
    assert!(
        route.query(&mut tracker, &row, &mut reports).is_err(),
        "{route:?} {row:?}"
    );
    assert!(!tracker.complete() && reports.is_empty());
}

#[test]
fn signed_first_late_and_duplicate_rejections_require_exact_original() {
    for route in [Spot, Usdm, Parent] {
        for already_bound in [false, true] {
            let mut tracker = route.tracker();
            if already_bound {
                tracker
                    .restore_identity(if route == Parent { "algo:77" } else { "29" })
                    .unwrap();
            }
            let mut reports = vec![];
            for _ in 0..2 {
                route.query(&mut tracker, &route.row(), &mut reports).unwrap();
                assert!(tracker.complete());
                assert_eq!(reports.len(), 1);
                route.verify(&reports[0]);
            }
        }
        for (key, value) in [
            ("symbol", Json::str("ETHUSDT")),
            ("side", Json::str("SELL")),
            ("price", Json::str("101")),
            ("timeInForce", Json::str("FOK")),
            ("updateTime", Json::int(0)),
            ("fills", Json::array(vec![Json::object()])),
            ("executedQty", Json::str("0.01")),
            ("cumQuote", Json::str("0.01")),
            ("cumulativeQuoteQty", Json::str("1")),
            ("id", Json::int(99)),
            ("childOrderId", Json::int(29)),
            ("orderID", Json::int(29)),
            ("code", Json::int(-2010)),
            ("origClientOrderId", Json::str("foreign")),
            (
                if route == Parent {
                    "clientAlgoId"
                } else {
                    "clientOrderId"
                },
                Json::str("foreign"),
            ),
            (if route == Parent { "algoId" } else { "orderId" }, Json::int(0)),
            (
                if route == Parent { "quantity" } else { "origQty" },
                Json::str("2"),
            ),
        ] {
            unresolved(route, route.row().set(key, value));
        }
        let mut prior = route.tracker();
        prior
            .restore_identity(if route == Parent { "algo:66" } else { "66" })
            .unwrap();
        assert!(route.query(&mut prior, &route.row(), &mut vec![]).is_err());
        let mut partial = route.tracker();
        partial.cumulative = Qty::parse("0.1").unwrap();
        assert!(route.query(&mut partial, &route.row(), &mut vec![]).is_err());
    }
    for route in [Spot, Usdm] {
        for key in [
            "executedQty",
            if route == Spot {
                "cummulativeQuoteQty"
            } else {
                "cumQuote"
            },
        ] {
            unresolved(route, absent(route.row(), key));
            for invalid in [Json::Null, Json::int(0), Json::str("1"), Json::str("-0")] {
                unresolved(route, route.row().set(key, invalid));
            }
        }
    }
    unresolved(Spot, absent(Spot.row(), "orderListId"));
    unresolved(Spot, Spot.row().set("orderListId", Json::int(8)));
    unresolved(Usdm, Usdm.row().set("reduceOnly", Json::Bool(true)));
    unresolved(Usdm, Usdm.row().set("origType", Json::str("STOP")));
    unresolved(Usdm, Usdm.row().set("avgPrice", Json::str("1")));
}

#[test]
fn empty_child_alone_never_proves_an_untriggered_parent() {
    for key in [
        "actualOrderId",
        "actualPrice",
        "triggerTime",
        "triggerPrice",
        "workingType",
        "algoId",
        "updateTime",
    ] {
        unresolved(Parent, absent(Parent.row(), key));
    }
    for (key, value) in [
        ("actualOrderId", Json::str("29")),
        ("actualOrderId", Json::Null),
        ("actualOrderId", Json::str("0")),
        ("actualPrice", Json::str("100")),
        ("triggerTime", Json::int(2000)),
        ("triggerTime", Json::str("0")),
        ("triggerPrice", Json::str("98")),
        ("orderId", Json::int(29)),
        ("status", Json::str("REJECTED")),
        ("positionSide", Json::str("LONG")),
        ("workingType", Json::str("CONTRACT_PRICE")),
        ("clientOrderId", Json::str("fixture-1")),
        ("actualOrderID", Json::str("29")),
    ] {
        unresolved(Parent, Parent.row().set(key, value));
    }
    for row in [
        Parent.row().set("algoStatus", Json::str("TRIGGERING")),
        Parent.row().set("triggerTime", Json::int(2020)),
        Parent.row().set("actualOrderId", Json::str("29")),
    ] {
        let mut tracked = Parent.tracker();
        let mut reports = vec![];
        let _ = Parent.query(&mut tracked, &row, &mut reports);
        assert!(Parent.query(&mut tracked, &Parent.row(), &mut reports).is_err());
        assert!(!tracked.complete() && reports.iter().all(|r| r.kind != Kind::Rejected));
    }
}

#[test]
fn first_post_short_reason_and_later_signed_queries_use_different_proofs() {
    for route in [Spot, Usdm, Parent] {
        let mut dialogue = vec![route.post(route.row())];
        if route == Parent {
            dialogue.push(route.get(false, route.row()));
        }
        let rows = observe_native_reports(route.approval(), scripted_order_peer(dialogue), &[Kind::Rejected]);
        if route == Parent {
            assert_eq!(rows[0].kind, Kind::Unknown);
            route.verify(&rows[1]);
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].provenance, "binance:reject:NONE:ORDER_REJECTED");
        }
        for ack in [false, true] {
            let post = if ack {
                route.row().set(
                    if route == Parent { "algoStatus" } else { "status" },
                    Json::str("NEW"),
                )
            } else {
                Json::object().set("code", Json::int(-1007))
            };
            let peer = scripted_order_peer(vec![route.post(post), route.get(ack, route.row())]);
            let rows = observe_native_reports(route.approval(), peer, &[Kind::Rejected]);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].kind, if ack { Kind::Accepted } else { Kind::Unknown });
            route.verify(&rows[1]);
        }
    }
    let incomplete = absent(absent(Spot.row(), "orderListId"), "cummulativeQuoteQty");
    let peer = scripted_order_peer(vec![Spot.post(incomplete), Spot.get(false, Spot.row())]);
    let rows = observe_native_reports(Spot.approval(), peer, &[Kind::Rejected]);
    assert_eq!(rows[0].kind, Kind::Unknown);
    Spot.verify(&rows[1]);
}

#[test]
fn duplicate_zero_or_empty_child_cannot_hide_execution_on_a_real_get() {
    for (route, extra) in [
        (Spot, r#""executedQty":"1""#),
        (Usdm, r#""cumQuote":"1""#),
        (Parent, r#""actualOrderId":"29""#),
        (Parent, r#""triggerTime":2001"#),
    ] {
        let mut get = route.get(false, route.row());
        get.3.insert_str(1, &format!("{extra},"));
        let (addr, peer) = scripted_order_peer(vec![get]);
        let adapter =
            native_client_with_sink(addr, route.product(), Arc::new(|_| panic!("unexpected report")));
        let mut tracked = route.tracker();
        let mut reports = vec![];
        assert!(adapter.client.poll(&mut tracked, &mut reports).is_err());
        assert!(!tracked.complete() && reports.is_empty());
        peer.join().unwrap();
    }
}

#[test]
fn restart_preserves_signed_reason_and_approved_identity() {
    for route in [Spot, Usdm, Parent] {
        for ack in [true, false] {
            let a = route.approval();
            let mut entry = OrderEntry::install(
                a.logical_order_id,
                a.client_order_id,
                a.strategy_instance,
                a.venue,
                a.instrument,
                a.product,
                a.side,
                a.price,
                Cash::from(a.qty),
                a.reserved_cash,
                Cash::ZERO,
                1,
                i64::MAX,
                1,
            );
            entry.native_order = a.native_order;
            let mut unstarted = entry.clone();
            unstarted.state = OrderState::Unknown;
            let mut monitor = route.tracker();
            monitor.constrain_resumed_rejection(&unstarted);
            assert!(route.query(&mut monitor, &route.row(), &mut vec![]).is_err());
            assert!(!monitor.complete());
            entry
                .install_transport(&myrmeon_core::event::TransportFact {
                    writer_id: "a7".into(),
                    writer_sequence: 1,
                    attempt_id: myrmeon_core::ids::SendAttemptId::derive(entry.id, 1, 0),
                    logical_order_id: entry.id,
                    kind: TransportKind::WriterStarted,
                    wire_digest: Digest::of(b"fixture"),
                    clock: myrmeon_core::time::MonoTime::new("fixture", 10),
                    causal_ref: None,
                })
                .unwrap();
            entry.state = if ack {
                OrderState::Acked
            } else {
                OrderState::Unknown
            };
            if ack {
                entry.venue_order_id = Some(if route == Parent { "algo:77" } else { "29" }.into());
            }
            let mut monitor = route.tracker();
            monitor.constrain_resumed_rejection(&entry);
            let mut resumed = vec![];
            route.query(&mut monitor, &route.row(), &mut resumed).unwrap();
            route.verify(&resumed[0]);
            let (addr, peer) = scripted_order_peer(vec![route.get(ack, route.row())]);
            let adapter =
                native_client_with_sink(addr, route.product(), Arc::new(|_| panic!("unexpected delivery")));
            let mut reports = vec![];
            let proof = recovery::recovery_order_evidence(&adapter.client, &entry, &mut reports).unwrap();
            assert!(proof.trades.is_empty() && proof.activation.is_none());
            let witness = proof.terminal.unwrap();
            assert_eq!(witness.cumulative_qty, Qty::ZERO);
            route.verify(&witness.report);
            assert!(entry.accepts_verified_zero_rejection(&witness.report));
            peer.join().unwrap();
        }
    }
}

#[test]
fn triggered_child_rejection_cannot_retire_the_parent_monitor() {
    let parent = Parent.row().set("algoStatus", Json::str("NEW"));
    let triggered = parent
        .clone()
        .set("algoStatus", Json::str("TRIGGERED"))
        .set("actualOrderId", Json::str("29"))
        .set("triggerTime", Json::int(2009));
    let child = Usdm
        .row()
        .set("timeInForce", Json::str("GTC"))
        .set("clientOrderId", Json::str("generated"));
    let peer = scripted_order_peer(vec![
        Parent.post(parent),
        Parent.get(false, triggered),
        Usdm.get(true, child.clone()),
        Usdm.get(true, child.set("status", Json::str("CANCELED"))),
    ]);
    let reports = observe_native_reports(Parent.approval(), peer, &[Kind::Canceled]);
    assert_eq!(
        reports.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Unknown, Kind::Canceled]
    );
    assert!(reports
        .iter()
        .all(|r| r.venue_order_id == "algo:77" && r.qty == Qty::ZERO));
}

#[test]
fn incomplete_rejection_keeps_its_candidate_across_tracker_resets() {
    for route in [Spot, Usdm, Parent] {
        let incomplete = if route == Parent {
            absent(route.row(), "triggerTime")
        } else {
            absent(
                route.row(),
                if route == Spot { "orderListId" } else { "cumQuote" },
            )
        };
        let mut first = route.tracker();
        let mut reports = vec![];
        assert!(first
            .order_response(&scope(route.product()), &incomplete, &mut reports)
            .is_err());
        assert!(reports.is_empty() && first.native_id.is_none() && first.algo_id.is_none());
        let mut next = route.tracker();
        next.retain_rejection_constraints(&first);
        let changed = route
            .row()
            .set(if route == Parent { "algoId" } else { "orderId" }, Json::int(88));
        assert!(route.query(&mut next, &changed, &mut reports).is_err());
        assert!(!next.complete() && reports.is_empty());
        route.query(&mut next, &route.row(), &mut reports).unwrap();
        route.verify(&reports[0]);

        let mut positive = route.tracker();
        let mut proof = vec![];
        assert!(route
            .query(
                &mut positive,
                &route.row().set("executedQty", Json::str("1")),
                &mut proof
            )
            .is_err());
        let mut fresh = route.tracker();
        fresh.retain_rejection_constraints(&positive);
        assert!(route.query(&mut fresh, &route.row(), &mut proof).is_err());
        assert!(!fresh.complete() && proof.is_empty());
    }
}

#[test]
fn rejected_singleton_handoff_does_not_end_the_monitor_or_resubmit() {
    let (address, peer) = scripted_order_peer(vec![
        Parent.post(Parent.row().set("algoStatus", Json::str("NEW"))),
        Parent.get(true, Parent.row()),
    ]);
    let (tx, rx) = mpsc::channel();
    let callbacks = AtomicUsize::new(0);
    let client = native_client_with_sink(
        address,
        Product::Perpetual,
        Arc::new(move |e| {
            let VenueAdapterEvent::Reports(mut reports) = e else {
                panic!("unexpected diagnostic")
            };
            assert_eq!(reports.len(), 1);
            let report = reports.pop().unwrap();
            if report.kind == Kind::Accepted {
                return true;
            }
            let accepted = callbacks.fetch_add(1, Ordering::SeqCst) > 0;
            tx.send(report).unwrap();
            accepted
        }),
    );
    client
        .send_order(
            &protocol::approved_venue_order(&Parent.approval(), "attempt"),
            &mut |call| call(),
        )
        .unwrap();
    let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    Parent.verify(&first);
    let next = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(first, next);
    assert!(client.drain_reports().unwrap().is_empty());
    assert!(rx.try_recv().is_err());
    assert_eq!(client.client.active_monitors.load(Ordering::Acquire), 0);
    peer.join().unwrap();
}

fn price_match_tracker() -> Tracker {
    let order = approved_estimated_usdm("LIMIT", "1", Some("OPPONENT"));
    Tracker::new(
        NativeOrder::parse(
            &protocol::approved_venue_order(&order, "a"),
            &scope(Product::Perpetual),
        )
        .unwrap(),
    )
}

#[test]
fn malformed_rejection_pins_identity_and_execution_before_early_returns() {
    for route in [Spot, Usdm] {
        let fresh = || {
            if route == Spot {
                route.tracker()
            } else {
                price_match_tracker()
            }
        };
        let mut original = route.row().set("orderId", Json::int(77));
        if route == Usdm {
            original = original
                .set("timeInForce", Json::str("GTC"))
                .set("priceMatch", Json::str("OPPONENT"))
                .set("price", Json::str("0"));
        }
        let quote = if route == Spot {
            "cummulativeQuoteQty"
        } else {
            "cumQuote"
        };
        for incomplete in [
            absent(original.clone(), "executedQty"),
            absent(original.clone(), "updateTime"),
            original.clone().set("origQty", Json::str("2")),
        ] {
            let mut pinned = fresh();
            assert!(pinned
                .order_response(&scope(route.product()), &incomplete, &mut vec![])
                .is_err());
            let mut transferred = fresh();
            transferred.apply_rejection_constraints(pinned.rejection_constraints());
            assert!(route
                .query(
                    &mut transferred,
                    &original.clone().set("orderId", Json::int(78)),
                    &mut vec![]
                )
                .is_err());
            let mut accepted = vec![];
            route.query(&mut transferred, &original, &mut accepted).unwrap();
            assert_eq!(accepted[0].venue_order_id, "77");

            for evidence in [
                incomplete.clone().set(quote, Json::str("100")),
                incomplete.clone().set(
                    "fills",
                    Json::array(vec![Json::object().set("qty", Json::str("1"))]),
                ),
            ] {
                let mut source = fresh();
                let mut reports = vec![];
                assert!(source
                    .order_response(&scope(route.product()), &evidence, &mut reports)
                    .is_err());
                assert!(source.native_id.is_none() && reports.is_empty());
                let mut transferred = fresh();
                transferred.apply_rejection_constraints(source.rejection_constraints());
                let mut rebuilt = fresh();
                rebuilt.retain_rejection_constraints(&transferred);
                for tracked in [&mut source, &mut transferred, &mut rebuilt] {
                    for status in [
                        "REJECTED",
                        "CANCELED",
                        "EXCHANGE_CANCELED",
                        "EXPIRED",
                        "EXPIRED_IN_MATCH",
                    ] {
                        for id in [77, 78] {
                            let zero = original
                                .clone()
                                .set("status", Json::str(status))
                                .set("orderId", Json::int(id));
                            assert!(
                                route.query(tracked, &zero, &mut reports).is_err(),
                                "{route:?} {status} {id}"
                            );
                            assert!(reports.is_empty() && !tracked.complete() && tracked.native_id.is_none());
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn empty_parent_endings_cannot_erase_trigger_or_child_evidence() {
    let active = Parent
        .row()
        .set("algoStatus", Json::str("TRIGGERED"))
        .set("actualOrderId", Json::str("99"));
    for first in [
        Parent.row().set("actualOrderId", Json::str("99")),
        Parent.row().set("algoStatus", Json::str("TRIGGERING")),
        Parent.row().set("triggerTime", Json::int(2004)),
        Parent.row().set("actualPrice", Json::str("100")),
        absent(Parent.row().set("actualOrderId", Json::str("99")), "algoStatus"),
    ] {
        let mut tracker = Parent.tracker();
        let mut reports = vec![];
        let _ = Parent.query(&mut tracker, &first, &mut reports);
        assert!(!tracker.complete() && tracker.native_id.is_none());
        let mut migrated = Parent.tracker();
        migrated.apply_rejection_constraints(tracker.rejection_constraints());
        let mut rebuilt = Parent.tracker();
        rebuilt.retain_rejection_constraints(&migrated);
        for current in [&mut tracker, &mut migrated, &mut rebuilt] {
            let mut changes = vec![];
            for status in ["REJECTED", "CANCELED", "EXPIRED", "EXPIRED_IN_MATCH"] {
                assert!(Parent
                    .query(
                        current,
                        &Parent.row().set("algoStatus", Json::str(status)),
                        &mut changes
                    )
                    .is_err());
                assert!(!current.complete() && current.native_id.is_none() && changes.is_empty());
            }
            assert!(Parent
                .query(
                    current,
                    &active.clone().set("algoId", Json::int(78)),
                    &mut changes
                )
                .is_err());
            if first.str_field("actualOrderId") == Ok("99") {
                assert!(Parent
                    .query(
                        current,
                        &active.clone().set("actualOrderId", Json::str("100")),
                        &mut changes
                    )
                    .is_err());
            }
            Parent.query(current, &active, &mut changes).unwrap();
            assert_eq!((current.algo_id, current.native_id), (Some(77), Some(99)));
            assert!(!current.complete());
        }
    }
    for (status, outcome) in [
        ("CANCELED", Kind::Canceled),
        ("EXPIRED", Kind::Expired),
        ("EXPIRED_IN_MATCH", Kind::Expired),
    ] {
        let mut clean = Parent.tracker();
        let mut reports = vec![];
        let legacy =
            absent(absent(Parent.row(), "triggerTime"), "actualPrice").set("algoStatus", Json::str(status));
        Parent.query(&mut clean, &legacy, &mut reports).unwrap();
        assert!(clean.complete());
        assert_eq!(reports.last().unwrap().kind, outcome);
    }
}

#[test]
fn denied_parent_with_child_requires_the_same_child_and_signed_history() {
    for status in ["CANCELED", "EXPIRED"] {
        let first = Parent.row().set("actualOrderId", Json::str("99"));
        let activated = first
            .clone()
            .set("algoStatus", Json::str("TRIGGERED"))
            .set("triggerTime", Json::int(2009));
        let child = Usdm
            .row()
            .set("orderId", Json::int(99))
            .set("timeInForce", Json::str("GTC"))
            .set("clientOrderId", Json::str("generated"))
            .set("status", Json::str("FILLED"))
            .set("executedQty", Json::str("1"))
            .set("cumQuote", Json::str("99"));
        let (addr,peer)=scripted_order_peer(vec![
            Parent.get(false,first),
            Parent.get(false,Parent.row().set("algoStatus",Json::str(status))),
            Parent.get(false,activated.clone().set("actualOrderId",Json::str("100"))),
            Parent.get(false,activated),
            ("GET","/fapi/v1/order",vec![("symbol","BTCUSDT"),("orderId","99")],child.canonical_string()),
            ("GET","/fapi/v1/userTrades",vec![("symbol","BTCUSDT"),("orderId","99"),("fromId","0"),("limit","1000")],
             r#"[{"symbol":"BTCUSDT","orderId":99,"id":103,"price":"99","qty":"1","commission":"0.01","commissionAsset":"USDT","time":2010,"side":"BUY","positionSide":"BOTH"}]"#.into()),
        ]);
        let adapter = native_client_with_sink(
            addr,
            Product::Perpetual,
            Arc::new(|_| panic!("unexpected delivery")),
        );
        let mut source = Parent.tracker();
        let mut reports = vec![];
        assert!(adapter.client.poll(&mut source, &mut reports).is_err());
        let mut monitored = Parent.tracker();
        monitored.apply_rejection_constraints(source.rejection_constraints());
        for _ in 0..2 {
            assert!(adapter.client.poll(&mut monitored, &mut reports).is_err());
            assert!(reports.is_empty() && !monitored.complete() && monitored.native_id.is_none());
        }
        adapter.client.poll(&mut monitored, &mut reports).unwrap();
        monitored.flush_confirmed_reports(&adapter.client.scope, &mut reports);
        assert!(monitored.complete());
        assert_eq!(monitored.native_id, Some(99));
        assert_eq!(
            reports.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [Kind::Accepted, Kind::Filled]
        );
        assert_eq!(reports[1].venue_order_id, "algo:77");
        assert_eq!(reports[1].native_trade_id.as_deref(), Some("103"));
        assert_eq!(reports[1].qty, Qty::parse("1").unwrap());
        peer.join().unwrap();
    }
}
