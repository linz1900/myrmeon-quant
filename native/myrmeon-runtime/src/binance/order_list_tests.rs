// Spot list evidence on controlled signed loopback reads.
use super::*;
use myrmeon_core::event::VenueReport;
use myrmeon_core::native_order::OcoLeg;
use myrmeon_core::oms::{OrderEntry, OrderState, RECOVERED_PARTIAL_OPEN};

const IDS: [&str; 3] = ["71", "72", "73"];

struct List {
    approved: ApprovedOrderRef,
    legs: Vec<NativeOrder>,
    body: String,
}

impl List {
    fn new(kind: &str) -> Self {
        let mut approved = approved_sell_oco();
        if kind != "OCO" {
            approved.qty = Qty::parse("2").unwrap();
            let terms = approved.native_order.as_mut().unwrap();
            terms.order_type = kind.into();
            terms.working_qty = Some(Qty::parse("1").unwrap());
            terms.pending_qty = terms.working_qty;
            terms.working = Some(Box::new(OcoLeg {
                order_type: "LIMIT".into(),
                price: Some(Price::parse("105").unwrap()),
                time_in_force: Some("GTC".into()),
                trigger_price: None,
                trailing_delta: None,
                iceberg_qty: None,
            }));
            if kind == "OTO" {
                terms.above = None;
                terms.below = None;
                terms.pending = Some(Box::new(OcoLeg {
                    order_type: "MARKET".into(),
                    price: None,
                    time_in_force: None,
                    trigger_price: None,
                    trailing_delta: None,
                    iceberg_qty: None,
                }));
            }
        }
        let legs = order_list::child_orders(&native(&approved)).unwrap();
        let rows = legs
            .iter()
            .enumerate()
            .map(|(i, leg)| {
                format!(
                    r#"{{"symbol":"BTCUSDT","orderId":{},"clientOrderId":"{}"}}"#,
                    IDS[i],
                    leg.client.as_str(),
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let contingency = if kind == "OCO" { "OCO" } else { "OTO" };
        let body = format!(
            r#"{{"symbol":"BTCUSDT","orderListId":42,"listClientOrderId":"fixture-1","contingencyType":"{contingency}","listOrderStatus":"EXECUTING","transactionTime":2000,"orders":[{rows}]}}"#
        );
        Self { approved, legs, body }
    }

    fn tracker(&self) -> Tracker {
        let mut tracked = Tracker::new(native(&self.approved));
        let mut reports = vec![];
        tracked
            .order_response(
                &scope(Product::Spot),
                &Json::parse(&self.body).unwrap(),
                &mut reports,
            )
            .unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].kind, Kind::Accepted);
        tracked
    }

    fn entry(&self) -> OrderEntry {
        let a = &self.approved;
        let mut entry = OrderEntry::install(
            a.logical_order_id.clone(),
            a.client_order_id.clone(),
            a.strategy_instance.clone(),
            a.venue.clone(),
            a.instrument.clone(),
            a.product,
            a.side,
            a.price,
            Cash::from(a.qty),
            Cash::ZERO,
            Cash::from(a.qty),
            1,
            i64::MAX,
            1,
        );
        entry.native_order = a.native_order.clone();
        entry.state = OrderState::Sent;
        let ack = self.tracker().report(
            &scope(Product::Spot),
            Kind::Accepted,
            2_000_000_000,
            "binance:order-list",
        );
        assert!(entry.apply_report(&ack).unwrap());
        entry
    }

    fn lookup(&self) -> ExchangeDialogue {
        (
            "GET",
            order_list::LIST_PATH,
            vec![("origClientOrderId", "fixture-1")],
            self.body.clone(),
        )
    }

    fn status(&self, i: usize, status: &str, qty: &str) -> ExchangeDialogue {
        let leg = &self.legs[i];
        let price = if leg.terms.priced { leg.price } else { Price::ZERO };
        let stop = leg
            .terms
            .approved
            .trigger_price
            .map(|p| format!(r#","stopPrice":"{}""#, p.to_canonical()))
            .unwrap_or_default();
        let body = format!(
            r#"{{"symbol":"BTCUSDT","orderId":{},"orderListId":42,"clientOrderId":"{}","price":"{}","origQty":"1","side":"SELL","type":"{}","timeInForce":"GTC","executedQty":"{qty}","status":"{status}","updateTime":2009{stop}}}"#,
            IDS[i],
            leg.client.as_str(),
            price.to_canonical(),
            leg.terms.approved.order_type
        );
        query(i, body)
    }
}

fn native(order: &ApprovedOrderRef) -> NativeOrder {
    NativeOrder::parse(&protocol::approved_venue_order(order, "a"), &scope(Product::Spot)).unwrap()
}

fn query(i: usize, body: String) -> ExchangeDialogue {
    (
        "GET",
        "/api/v3/order",
        vec![("symbol", "BTCUSDT"), ("orderId", IDS[i])],
        body,
    )
}

fn timeout(i: usize) -> ExchangeDialogue {
    query(i, r#"{"code":-1007}"#.into())
}

fn trade(i: usize, id: i64, qty: &str) -> String {
    let gross = Price::parse("111")
        .unwrap()
        .mul_qty_ceil(Qty::parse(qty).unwrap())
        .unwrap();
    format!(
        r#"{{"symbol":"BTCUSDT","orderId":{},"id":{id},"price":"111","qty":"{qty}","quoteQty":"{}","commission":"0.01","commissionAsset":"USDT","time":2010,"isBuyer":false}}"#,
        IDS[i],
        gross.to_canonical()
    )
}

fn trades(i: usize, rows: &[String]) -> ExchangeDialogue {
    (
        "GET",
        "/api/v3/myTrades",
        vec![
            ("symbol", "BTCUSDT"),
            ("orderId", IDS[i]),
            ("fromId", "0"),
            ("limit", "1000"),
        ],
        format!("[{}]", rows.join(",")),
    )
}

fn signed(dialogue: Vec<ExchangeDialogue>) -> (Arc<BinanceTransport>, std::thread::JoinHandle<()>) {
    let (address, peer) = scripted_order_peer(dialogue);
    let mut parser = scope(Product::Spot);
    parser.live = true; // Parse the synthetic quoteQty field on the controlled TLS peer.
    (
        native_client_with_scope(address, parser, Arc::new(|_| true)),
        peer,
    )
}

fn turn(client: &Client, tracked: &mut Tracker, reports: &mut Vec<VenueReport>) -> bool {
    let result = client.poll(tracked, reports);
    if result.is_ok() {
        tracked.confirm_recovered_status(&client.scope, reports);
    } else {
        tracked.unknown_reported = true;
    }
    tracked.flush_confirmed_reports(&client.scope, reports);
    result.is_ok()
}

#[test]
fn timeout_survives_three_successful_sibling_reads_and_pending_states() {
    let list = List::new("OCO");
    let mut tracked = list.tracker();
    let mut dialogue = vec![];
    for _ in 0..3 {
        dialogue.extend([timeout(0), list.status(1, "NEW", "0")]);
    }
    for pending in ["PENDING_NEW", "PENDING_CANCEL"] {
        dialogue.extend([list.status(0, pending, "0"), list.status(1, "NEW", "0")]);
    }
    dialogue.push(list.status(0, "NEW", "0"));
    let (adapter, peer) = signed(dialogue);
    let mut reports = vec![];
    for _ in 0..10 {
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        // A direct ACK attempt must be fenced independently of scheduling.
        tracked.confirm_recovered_status(&adapter.client.scope, &mut reports);
        assert!(reports.is_empty() && !tracked.complete());
        assert!(tracked.unknown_reported);
    }
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].kind, Kind::Accepted);
    assert_eq!(reports[0].venue_order_id, "oco:42");
    assert!(!tracked.unknown_reported);
    peer.join().unwrap();
}

#[test]
fn scheduler_holds_real_closing_trade_until_failed_sibling_settles() {
    let list = List::new("OCO");
    let peer = scripted_order_peer(vec![
        (
            "POST",
            order_list::OCO_PATH,
            vec![
                ("symbol", "BTCUSDT"),
                ("side", "SELL"),
                ("quantity", "1"),
                ("listClientOrderId", "fixture-1"),
                ("aboveClientOrderId", ABOVE_CLIENT),
                ("belowClientOrderId", BELOW_CLIENT),
                ("newOrderRespType", "RESULT"),
                ("aboveType", "LIMIT_MAKER"),
                ("abovePrice", "110"),
                ("belowType", "STOP_LOSS_LIMIT"),
                ("belowPrice", "95"),
                ("belowStopPrice", "96"),
                ("belowTimeInForce", "GTC"),
            ],
            list.body.clone(),
        ),
        timeout(0),
        list.status(1, "FILLED", "1"),
        trades(1, &[trade(1, 116, "1")]),
        list.status(0, "CANCELED", "0"),
    ]);
    let reports = observe_native_execution(list.approved, peer);
    assert_eq!(
        reports.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [Kind::Accepted, Kind::Unknown, Kind::Filled]
    );
    assert_eq!(reports[2].native_trade_id.as_deref(), Some("116"));
    assert_eq!(reports[2].venue_order_id, "oco:42");
}

#[test]
fn full_size_before_sibling_evidence_never_becomes_a_partial_or_early_terminal() {
    let list = List::new("OCO");
    let mut tracked = list.tracker();
    let mut entry = list.entry();
    let mut first = list.status(0, "FILLED", "1");
    first.3.pop();
    first.3.push_str(
        r#","fills":[{"tradeId":101,"price":"111","qty":"1","commission":"0.01","commissionAsset":"USDT"}]}"#,
    );
    let (adapter, peer) = signed(vec![
        first,
        trades(0, &[trade(0, 101, "1")]),
        timeout(1),
        list.status(1, "NEW", "0"),
        list.status(1, "CANCELED", "0"),
    ]);
    let mut reports = vec![];
    for n in 0..5 {
        assert_eq!(turn(&adapter.client, &mut tracked, &mut reports), n == 0);
        assert!(reports.is_empty() && !tracked.complete());
        assert_eq!(tracked.cumulative, Qty::parse("1").unwrap());
        assert_eq!(tracked.accounted, Qty::ZERO);
        assert!(tracked
            .terminal_witness(&adapter.client.scope, &reports)
            .unwrap()
            .is_none());
        if n == 1 {
            // Repeated list membership cannot erase a child gap or a held execution.
            let same = Json::parse(&list.body).unwrap();
            tracked
                .order_response(&adapter.client.scope, &same, &mut reports)
                .unwrap();
        }
    }
    assert!(turn(&adapter.client, &mut tracked, &mut reports) && tracked.complete());
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    let fill = &reports[0];
    assert_eq!(fill.kind, Kind::Filled);
    assert_eq!(fill.native_trade_id.as_deref(), Some("101"));
    assert_eq!(fill.qty, Qty::parse("1").unwrap());
    assert_eq!(fill.fee, Cash::parse("0.01").unwrap());
    assert_eq!(fill.fee_asset.as_str(), "USDT");
    assert_eq!(fill.price, Price::parse("111").unwrap());
    assert_eq!(fill.gross_quote, Some(Cash::parse("111").unwrap()));
    assert_eq!(fill.time.ticks_ns, 2_010_000_000);
    assert_eq!(fill.provenance, "binance:myTrades:trade-time");
    assert!(entry.apply_report(fill).unwrap());
    assert_eq!(entry.state, OrderState::Filled);
    assert_eq!(entry.filled_qty, entry.qty);
    peer.join().unwrap();
}

#[test]
fn incomplete_page_retries_by_identity_and_only_releases_the_last_increment() {
    let list = List::new("OCO");
    let mut tracked = list.tracker();
    let a = trade(0, 201, "0.4");
    let b = trade(0, 202, "0.6");
    let (adapter, peer) = signed(vec![
        list.status(0, "FILLED", "1"),
        trades(0, std::slice::from_ref(&a)),
        list.status(1, "CANCELED", "0"),
        trades(0, &[a, b]),
    ]);
    let mut reports = vec![];
    assert!(!turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].kind, Kind::PartiallyFilled);
    assert_eq!(reports[0].qty, Qty::parse("0.4").unwrap());
    assert!(!turn(&adapter.client, &mut tracked, &mut reports));
    assert!(!tracked.complete());
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert!(tracked.complete());
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].kind, Kind::Filled);
    assert_eq!(reports[1].qty, Qty::parse("0.6").unwrap());
    assert_eq!(reports[1].native_trade_id.as_deref(), Some("202"));
    peer.join().unwrap();
}

#[test]
fn interrupted_partial_rechecks_the_failed_leg_even_with_an_unchanged_total() {
    let list = List::new("OCO");
    let row = trade(0, 211, "0.4");
    let partial = list.status(0, "PARTIALLY_FILLED", "0.4");
    let open = list.status(1, "NEW", "0");
    let (adapter, peer) = signed(vec![
        partial.clone(),
        trades(0, std::slice::from_ref(&row)),
        open.clone(),
        timeout(0),
        open.clone(),
        partial.clone(),
        trades(0, &[]),
        open,
        partial,
        trades(0, &[row.clone(), row]),
    ]);
    let mut tracked = list.tracker();
    let mut entry = list.entry();
    let mut reports = vec![];
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    entry.apply_report(&reports[0]).unwrap();
    for _ in 0..4 {
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        assert_eq!(reports.len(), 1);
    }
    let unknown = tracked.report(
        &adapter.client.scope,
        Kind::Unknown,
        2_100_000_000,
        "binance:execution-unknown",
    );
    entry.apply_report(&unknown).unwrap();
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].provenance, RECOVERED_PARTIAL_OPEN);
    assert!(entry.apply_report(&reports[1]).unwrap());
    assert_eq!(entry.state, OrderState::PartiallyFilled);
    assert_eq!(entry.fills.len(), 1);
    assert_eq!(entry.fees, Cash::parse("0.01").unwrap());
    assert_eq!(entry.filled_qty, Cash::parse("0.4").unwrap());
    peer.join().unwrap();
}

#[test]
fn changed_fee_time_or_trade_after_interruption_quarantines_the_claim() {
    let list = List::new("OCO");
    let row = trade(0, 211, "0.4");
    for changed in [
        row.replace("0.01", "0.02"),
        row.replace("2010", "2012"),
        trade(0, 212, "0.4"),
    ] {
        let (adapter, peer) = signed(vec![
            list.status(0, "PARTIALLY_FILLED", "0.4"),
            trades(0, std::slice::from_ref(&row)),
            list.status(1, "CANCELED", "0"),
            timeout(0),
            list.status(0, "PARTIALLY_FILLED", "0.4"),
            trades(0, &[changed]),
        ]);
        let mut tracked = list.tracker();
        let mut reports = vec![];
        for n in 0..7 {
            assert_eq!(turn(&adapter.client, &mut tracked, &mut reports), n < 2);
        }
        assert!(tracked.unknown_reported && !tracked.complete());
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].kind, Kind::PartiallyFilled);
        peer.join().unwrap();
    }
}

#[test]
fn retry_cursor_checks_known_ids_across_a_thousand_row_boundary() {
    let list = List::new("OCO");
    let mut tracked = list.tracker();
    let leg = &mut tracked.children[0];
    let scope = scope(Product::Spot);
    let mut reports = vec![];
    let status = Json::parse(&list.status(0, "PARTIALLY_FILLED", "0.4004").3).unwrap();
    leg.order_query_response(&scope, &status, &mut reports).unwrap();
    let rows = (1..=1001).map(|id| trade(0, id, "0.0004")).collect::<Vec<_>>();
    let first = Json::parse(&trades(0, &rows[..1000]).3).unwrap();
    let last = Json::parse(&trades(0, &rows[1000..]).3).unwrap();
    for pass in 0..2 {
        assert_eq!(leg.trade_page(&scope, &first, &mut reports).unwrap(), Some(1001));
        assert!(leg.needs_trade_page());
        if pass == 1 {
            assert!(leg
                .trade_page(&scope, &Json::parse("[]").unwrap(), &mut reports)
                .is_err());
        }
        assert_eq!(leg.trade_page(&scope, &last, &mut reports).unwrap(), None);
        assert!(!leg.needs_trade_page());
        assert_eq!(reports.len(), 1001);
        if pass == 0 {
            leg.retry_list_history();
        }
    }
}

#[test]
fn working_and_pending_orders_share_exactly_one_pending_quantity() {
    for kind in ["OTO", "OTOCO"] {
        let list = List::new(kind);
        let last = list.legs.len() - 1;
        let mut steps = vec![timeout(0)];
        if kind == "OTOCO" {
            steps.push(timeout(1));
        }
        steps.extend([
            list.status(last, "FILLED", "1"),
            trades(last, &[trade(last, 301, "1")]),
            list.status(0, "FILLED", "1"),
            trades(0, &[trade(0, 302, "1")]),
        ]);
        if kind == "OTOCO" {
            steps.push(list.status(1, "CANCELED", "0"));
        }
        let (adapter, peer) = signed(steps);
        let mut tracked = list.tracker();
        let mut reports = vec![];
        for _ in 0..=last {
            assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        }
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].kind, Kind::PartiallyFilled);
        assert_eq!(reports[0].native_trade_id.as_deref(), Some("301"));
        if kind == "OTOCO" {
            assert!(!turn(&adapter.client, &mut tracked, &mut reports));
            assert!(!tracked.complete() && reports.len() == 1);
        }
        assert!(turn(&adapter.client, &mut tracked, &mut reports));
        assert!(tracked.complete());
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[1].native_trade_id.as_deref(), Some("302"));
        assert_eq!(reports[1].kind, Kind::Filled);
        assert!(reports
            .iter()
            .all(|r| r.venue_order_id == format!("{}:42", kind.to_lowercase())));
        assert_eq!(tracked.accounted, Qty::parse("2").unwrap());
        peer.join().unwrap();
    }
}

#[test]
fn pending_pair_cannot_use_working_capacity_or_reuse_a_trade_identity() {
    for (qty, second) in [("0.6", 312), ("0.5", 311)] {
        let list = List::new("OTOCO");
        let (adapter, peer) = signed(vec![
            list.status(0, "NEW", "0"),
            list.status(1, "CANCELED", qty),
            trades(1, &[trade(1, 311, qty)]),
            list.status(2, "EXPIRED", qty),
            trades(2, &[trade(2, second, qty)]),
        ]);
        let mut tracked = list.tracker();
        let mut reports = vec![];
        assert!(turn(&adapter.client, &mut tracked, &mut reports));
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        assert!(!tracked.complete());
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].kind, Kind::PartiallyFilled);
        peer.join().unwrap();
    }
}

fn booked_partial(list: &List) -> OrderEntry {
    let mut entry = list.entry();
    let scope = scope(Product::Spot);
    let tracker = list.tracker();
    let mut fill = tracker.report(
        &scope,
        Kind::PartiallyFilled,
        2_010_000_000,
        "binance:myTrades:trade-time",
    );
    fill.native_trade_id = Some("402".into());
    fill.qty = Qty::parse("0.4").unwrap();
    fill.price = Price::parse("111").unwrap();
    fill.fee = Cash::parse("0.01").unwrap();
    fill.gross_quote = Some(Cash::parse("44.4").unwrap());
    entry.apply_report(&fill).unwrap();
    entry
        .apply_report(&tracker.report(&scope, Kind::Unknown, 2_020_000_000, "binance:execution-unknown"))
        .unwrap();
    entry
}

fn restart_rows(list: &List, booked: String) -> Vec<ExchangeDialogue> {
    vec![
        list.lookup(),
        list.status(0, "CANCELED", "0.6"),
        trades(0, &[trade(0, 401, "0.6")]),
        list.status(1, "CANCELED", "0.4"),
        trades(1, &[booked]),
    ]
}

#[test]
fn restart_with_a_booked_partial_never_applies_a_new_closing_row_before_verification() {
    let list = List::new("OCO");
    let old = trade(1, 402, "0.4");
    let mut entry = booked_partial(&list);
    for changed in [
        old.replace("0.01", "0.02"),
        old.replace("2010", "2020"),
        old.replace("44.4", "44.5"),
        trade(1, 403, "0.4"),
    ] {
        let (adapter, peer) = signed(restart_rows(&list, changed));
        let mut tracked = recovery::recovery_tracker(&adapter.client.scope, &entry).unwrap();
        tracked.unknown_reported = true;
        let mut reports = vec![];
        for _ in 0..3 {
            assert!(!turn(&adapter.client, &mut tracked, &mut reports));
            assert!(reports.is_empty() && !tracked.complete());
        }
        peer.join().unwrap();
    }
    let (adapter, peer) = signed(restart_rows(&list, old));
    let mut tracked = recovery::recovery_tracker(&adapter.client.scope, &entry).unwrap();
    tracked.unknown_reported = true;
    let mut reports = vec![];
    for _ in 0..3 {
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        assert!(reports.is_empty() && !tracked.complete());
    }
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].kind, Kind::Filled);
    assert_eq!(reports[0].native_trade_id.as_deref(), Some("401"));
    assert!(entry.apply_report(&reports[0]).unwrap());
    assert_eq!(entry.state, OrderState::Filled);
    assert_eq!(entry.filled_qty, entry.qty);
    assert_eq!(entry.fees, Cash::parse("0.02").unwrap());
    assert_eq!(entry.fills.len(), 2);
    peer.join().unwrap();
}

#[test]
fn list_child_identity_conflicts_before_a_trade_and_after_a_sibling_timeout() {
    use crate::recovery::RecoveryOrderState::{Conflict, Terminal, Unknown};
    for (id, collision, reverse) in [("72", true, false), ("71", true, true), ("42", false, false)] {
        let list = List::new("OCO");
        let entry = list.entry();
        let mut other = entry.clone();
        other.client_order_id = ClientOrderId::new("fixture", 2).unwrap();
        other.id = LogicalOrderId(Digest::of(b"standalone"));
        other.native_order = None;
        other.venue_order_id = Some(id.into());
        // No list fills or trade IDs. Both signed leg IDs must still count.
        let mut parent = vec![list.lookup(), timeout(0)];
        let mut standalone = vec![
            ("GET", "/api/v3/order", vec![("symbol", "BTCUSDT"), ("orderId", id)],
                format!(r#"{{"symbol":"BTCUSDT","orderId":{id},"orderListId":-1,"clientOrderId":"fixture-2","price":"100","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","updateTime":2010}}"#)),
            ("GET", "/api/v3/myTrades", vec![("symbol", "BTCUSDT"), ("orderId", id), ("fromId", "0"), ("limit", "1000")],
                format!("[{}]", trade(0, 413, "1").replace("71", id))),
        ];
        let mut orders = [&entry, &other];
        if reverse {
            std::mem::swap(&mut parent, &mut standalone);
            orders.reverse();
        }
        parent.extend(standalone);
        let (adapter, peer) = signed(parent);
        let batch = recovery::collect_orders(&adapter.client, orders.into_iter());
        peer.join().unwrap();
        assert_eq!(batch.orders.len(), 2);
        if collision {
            assert!(batch.orders.iter().all(|r| r.state == Conflict));
            assert!(batch.evidence.trades.is_empty() && batch.evidence.terminals.is_empty());
        } else {
            // List number 42 is not matching-engine order 42.
            assert_eq!(batch.orders[0].state, Unknown);
            assert_eq!(batch.orders[1].state, Terminal);
            assert_eq!(batch.evidence.trades.len(), 1);
            assert_eq!(batch.evidence.terminals.len(), 1);
        }
    }
}

#[test]
fn cold_failure_keeps_a_competing_claim_private_until_a_fresh_complete_pass() {
    use crate::recovery::RecoveryOrderState;
    let list = List::new("OCO");
    let entry = list.entry();
    let mut other = entry.clone();
    other.client_order_id = ClientOrderId::new("fixture", 2).unwrap();
    other.id = LogicalOrderId(Digest::of(b"other-order"));
    other.native_order = None;
    other.venue_order_id = Some("81".into());
    let (adapter,peer)=signed(vec![
        list.lookup(),list.status(0,"FILLED","1"),trades(0,&[trade(0,411,"1")]),timeout(1),
        ("GET","/api/v3/order",vec![("symbol","BTCUSDT"),("orderId","81")],
            r#"{"symbol":"BTCUSDT","orderId":81,"orderListId":-1,"clientOrderId":"fixture-2","price":"100","origQty":"1","side":"SELL","type":"LIMIT","timeInForce":"IOC","executedQty":"1","status":"FILLED","updateTime":2010}"#.into()),
        ("GET","/api/v3/myTrades",vec![("symbol","BTCUSDT"),("orderId","81"),("fromId","0"),("limit","1000")],
            format!("[{}]",trade(0,411,"1").replace("71","81"))),
    ]);
    let batch = recovery::collect_orders(&adapter.client, [&entry, &other].into_iter());
    assert_eq!(batch.orders.len(), 2);
    for row in batch.orders {
        assert_eq!(row.state, RecoveryOrderState::Conflict);
        assert_eq!(row.native_trade_ids, ["411"]);
    }
    assert!(batch.evidence.trades.is_empty() && batch.evidence.terminals.is_empty());
    peer.join().unwrap();

    let (adapter, peer) = signed(vec![
        list.lookup(),
        list.status(0, "FILLED", "1"),
        trades(0, &[trade(0, 411, "1")]),
        list.status(1, "CANCELED", "0"),
    ]);
    let batch = recovery::collect_orders(&adapter.client, [&entry].into_iter());
    assert_eq!(batch.orders[0].state, RecoveryOrderState::Terminal);
    assert_eq!(batch.evidence.trades.len(), 1);
    assert_eq!(batch.evidence.trades[0].native_trade_id, "411");
    assert_eq!(batch.evidence.terminals.len(), 1);
    let witness = &batch.evidence.terminals[0];
    assert_eq!(witness.report.kind, Kind::Filled);
    assert_eq!(witness.cumulative_qty, Qty::parse("1").unwrap());
    peer.join().unwrap();
}

#[test]
fn restart_can_refine_the_booked_clock_without_advancing_quantity_twice() {
    let list = List::new("OCO");
    let mut entry = booked_partial(&list);
    entry.fills[0].trade_occurrence_ns = None;
    entry.fills[0].order_transaction_ns = Some(2_009_000_000);
    let (adapter, peer) = signed(restart_rows(&list, trade(1, 402, "0.4")));
    let mut tracked = recovery::recovery_tracker(&adapter.client.scope, &entry).unwrap();
    tracked.unknown_reported = true;
    let mut reports = vec![];
    for _ in 0..3 {
        assert!(!turn(&adapter.client, &mut tracked, &mut reports));
        assert!(reports.is_empty());
    }
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert!(tracked.complete());
    assert_eq!(tracked.accounted, Qty::parse("1").unwrap());
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].kind, Kind::PartiallyFilled);
    assert_eq!(reports[0].native_trade_id.as_deref(), Some("402"));
    assert_eq!(reports[0].time.ticks_ns, 2_010_000_000);
    assert_eq!(reports[0].gross_quote, entry.fills[0].gross_quote);
    assert_eq!(reports[1].kind, Kind::Filled);
    assert_eq!(reports[1].native_trade_id.as_deref(), Some("401"));
    peer.join().unwrap();
}

#[test]
fn partial_terminal_requires_both_reasons_and_preserves_the_booked_total() {
    for (status, kind) in [("CANCELED", Kind::Canceled), ("EXPIRED", Kind::Expired)] {
        let list = List::new("OCO");
        let mut tracked = list.tracker();
        let (adapter, peer) = signed(vec![
            list.status(0, "CANCELED", "0.4"),
            trades(0, &[trade(0, 501, "0.4")]),
            timeout(1),
            list.status(1, status, "0"),
        ]);
        let mut reports = vec![];
        for n in 0..3 {
            assert_eq!(turn(&adapter.client, &mut tracked, &mut reports), n == 0);
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0].kind, Kind::PartiallyFilled);
        }
        assert!(turn(&adapter.client, &mut tracked, &mut reports));
        assert_eq!(reports.len(), 2);
        let witness = tracked
            .terminal_witness(&adapter.client.scope, &reports)
            .unwrap()
            .unwrap();
        assert_eq!(witness.report.kind, kind);
        assert_eq!(witness.cumulative_qty, Qty::parse("0.4").unwrap());
        assert_eq!(witness.report.qty, witness.cumulative_qty);
        assert!(witness.report.native_trade_id.is_none());
        peer.join().unwrap();
    }
}

#[test]
fn prior_terminal_monitor_cannot_forward_a_partial_from_a_different_outcome() {
    let list = List::new("OCO");
    let mut entry = list.entry();
    let canceled = list.tracker().report(
        &scope(Product::Spot),
        Kind::Canceled,
        2_010_000_000,
        "binance:order-list",
    );
    entry.apply_report(&canceled).unwrap();
    let (adapter, peer) = signed(vec![
        list.lookup(),
        list.status(0, "CANCELED", "0.4"),
        trades(0, &[trade(0, 511, "0.4")]),
        list.status(1, "EXPIRED", "0"),
    ]);
    let mut tracked = recovery::recovery_tracker(&adapter.client.scope, &entry).unwrap();
    let mut reports = vec![];
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert!(!turn(&adapter.client, &mut tracked, &mut reports));
    assert!(reports.is_empty() && !tracked.complete());
    peer.join().unwrap();
}

#[test]
fn attached_acked_partial_needs_every_status_before_a_verified_partial_restore() {
    let list = List::new("OCO");
    let mut entry = booked_partial(&list);
    entry.state = OrderState::Acked;
    let (adapter, peer) = signed(vec![
        list.lookup(),
        list.status(0, "PARTIALLY_FILLED", "0.4"),
        trades(0, &[trade(0, 402, "0.4")]),
        list.status(1, "PENDING_NEW", "0"),
        list.status(0, "PARTIALLY_FILLED", "0.4"),
        list.status(1, "NEW", "0"),
    ]);
    let mut tracked = recovery::recovery_tracker(&adapter.client.scope, &entry).unwrap();
    let mut reports = vec![];
    for _ in 0..5 {
        assert!(turn(&adapter.client, &mut tracked, &mut reports));
        assert!(reports.is_empty());
    }
    assert!(turn(&adapter.client, &mut tracked, &mut reports));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].provenance, RECOVERED_PARTIAL_OPEN);
    entry.apply_report(&reports[0]).unwrap();
    assert_eq!(entry.state, OrderState::PartiallyFilled);
    assert_eq!(entry.filled_qty, Cash::parse("0.4").unwrap());
    peer.join().unwrap();
}
