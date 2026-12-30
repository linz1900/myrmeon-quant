//! Synthetic same-symbol account cuts through the ordinary Core API. The two
//! local UNKNOWNs and two unassigned venue bids are four possible liabilities.
use super::*;
use myrmeon_core::core::{EconomicCoreConfig, POSITION_RISK_VERSION};

const BTC: &str = "BTCUSDT";

fn binding() -> Digest {
    Digest::of(b"bounded native test approval")
}

fn submit_order(f: &mut Fixture, owner: &str, slot: u32, qty: &str) -> ApprovedOrderRef {
    let p = place(f, owner, BTC, slot, Side::Buy, "100", qty);
    let r = f
        .core
        .admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
        .unwrap();
    assert_eq!(r.disposition, Disposition::Accepted, "{r:?}");
    r.order_refs[0].clone()
}

fn record_transport(f: &mut Fixture, o: &ApprovedOrderRef, slot: u64) {
    let mut t = transport_start(f, o, "writer", slot * 2 - 1);
    f.core
        .install_transport_fact(&t, &f.logical, &f.mono)
        .unwrap();
    t.writer_sequence += 1;
    t.kind = TransportKind::HandedOff;
    f.core
        .install_transport_fact(&t, &f.logical, &f.mono)
        .unwrap();
}

fn status(
    f: &mut Fixture,
    o: &ApprovedOrderRef,
    id: &str,
    kind: VenueReportKind,
    cumulative: &str,
) {
    let mut report = fill_report(f, o, kind, cumulative, "0", "0", "", BTC);
    report.venue = o.venue.clone();
    report.venue_order_id = id.into();
    report.native_trade_id = None;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
}

#[test]
fn running_spot_sibling_keeps_bound_unknown_and_does_not_require_restart_opt_in() {
    for bound in [true, false] {
        let mut f = desk_mode(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(&mut f, grant_mode("1500", "1500", true, Mode::LiveControlled));
        for id in ["A", "B"] {
            committed(&mut f, allocate(&format!("draw-{id}"), id, "300", "main-task"));
            activate_symbol(&mut f, id, BTC);
        }
        let sibling = strategy("B");
        assert_eq!(f.core.stream_epoch(), 1);
        assert!(!f.core.capital().confirmed_contract(&sibling).unwrap().resume_if_running());
        let first = submit_order(&mut f, "A", 1, "1");
        record_transport(&mut f, &first, 1);
        if bound {
            status(&mut f, &first, "701", VenueReportKind::Accepted, "0");
            let missing = [first.client_order_id.as_str().to_owned()].into_iter().collect();
            let scope = f.core.order_scope(&missing);
            assert!(f.core.retained_spot_scope_bound(&sibling, &scope));
            // A bound original contract can assess a distinct request too.
            // The original request itself must still deduplicate.
            assert!(f.core.retained_spot_scope_bound(&strategy("A"), &scope));
        }
        status(&mut f, &first, "", VenueReportKind::Unknown, "0");
        let original = f.core.order(&first.logical_order_id).unwrap().clone();
        assert_eq!(original.state, OrderState::Unknown);
        assert_eq!(original.reserved_cash, cash("100.1"));
        assert_eq!(f.core.retained_spot_orders_bound(&sibling), bound);
        assert_eq!(f.core.retained_spot_orders_bound(&strategy("A")), bound);
        let repeat = place(&f, "A", BTC, 1, Side::Buy, "100", "1");
        assert_eq!(f.core.admit(&repeat, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
            .unwrap().disposition, Disposition::Duplicate);
        let proposal = place(&f, "B", BTC, 2, Side::Buy, "100", "1");
        let mark = Some(Price::parse("100").unwrap());
        let result = f.core.admit(&proposal, &f.logical, &f.mono, mark).unwrap();
        if bound {
            assert_eq!(result.disposition, Disposition::Accepted);
            assert_ne!(result.order_refs[0].client_order_id, first.client_order_id);
            assert_eq!(free(&f, "B"), cash("199.9"));
            let duplicate = f.core.admit(&proposal, &f.logical, &f.mono, mark).unwrap();
            assert_eq!(duplicate.disposition, Disposition::Duplicate);
            assert_eq!(free(&f, "B"), cash("199.9"));
        } else {
            assert_eq!(result.disposition.code(), Some("CAPITAL_CONTRACT_AUTHORITY"));
            assert_eq!(free(&f, "B"), cash("300"));
        }
        assert_eq!(f.core.order(&first.logical_order_id), Some(&original));
        assert_eq!(free(&f, "A"), cash("199.9"));
        let desk = strategy("desk-tickets");
        let prior = f.core.spendable_cash(&desk).unwrap();
        let expiry = f.core.capital().contract(&strategy("A")).unwrap().expires_at_ms;
        assert!(f.core.observe_desk_expiry(&strategy("A"), expiry, &f.logical, &f.mono).unwrap());
        assert!(!f.core.retained_spot_orders_bound(&strategy("A")));
        assert_eq!(f.core.spendable_cash(&desk).unwrap(), prior.checked_add(cash("199.9")).unwrap());
        assert_eq!(f.core.order(&first.logical_order_id), Some(&original));
        replay(&mut f, &opening);
    }
}

fn fill(f: &mut Fixture, o: &ApprovedOrderRef, kind: VenueReportKind, trade: &Json) {
    let id = trade.int_field("id").unwrap().to_string();
    let mut r = fill_report(
        f,
        o,
        kind,
        trade.str_field("qty").unwrap(),
        trade.str_field("price").unwrap(),
        trade.str_field("commission").unwrap(),
        &id,
        BTC,
    );
    r.venue = o.venue.clone();
    r.venue_order_id = trade.int_field("orderId").unwrap().to_string();
    // LIVE_CONTROLLED derives principal from price and quantity. The
    // independent native history supplies quoteQty for the cross-check.
    assert_eq!(
        r.price.mul_qty_ceil(r.qty).unwrap(),
        cash(trade.str_field("quoteQty").unwrap())
    );
    r.time.ticks_ns = trade.int_field("time").unwrap() * 1_000_000;
    f.core.apply_report(&r, &f.logical, &f.mono).unwrap();
    let seq = f.core.seq();
    f.core.apply_report(&r, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.seq(), seq, "duplicate native execution");
}

fn trade(
    id: i64,
    order: i64,
    side: Side,
    qty: &str,
    price: &str,
    gross: &str,
    commission: &str,
) -> Json {
    Json::object()
        .set("symbol", Json::str(BTC))
        .set("id", Json::int(id))
        .set("orderId", Json::int(order))
        .set("time", Json::int(id))
        .set("isBuyer", Json::Bool(side == Side::Buy))
        .set("price", Json::str(price))
        .set("qty", Json::str(qty))
        .set("quoteQty", Json::str(gross))
        .set("commission", Json::str(commission))
        .set("commissionAsset", Json::str("USDT"))
}

fn open(id: i64, price: &str) -> Json {
    Json::parse(
        r#"{"symbol":"BTCUSDT","side":"BUY","origQty":"1","executedQty":"0",
        "type":"LIMIT","timeInForce":"GTC","status":"NEW","orderListId":-1,"updateTime":40}"#,
    )
    .unwrap()
    .set("orderId", Json::int(id))
    .set("price", Json::str(price))
}

#[derive(Clone)]
struct Cut {
    orders: Vec<Json>,
    trades: Vec<Json>,
    quote: &'static str,
    quote_locked: &'static str,
    btc: &'static str,
    btc_locked: &'static str,
}

impl Default for Cut {
    fn default() -> Self {
        Self {
            orders: vec![open(11, "100"), open(12, "100")],
            trades: vec![trade(1, 701, Side::Buy, "0.1", "100", "10", "0.01")],
            quote: "14989.99",
            quote_locked: "200",
            btc: "0.1",
            btc_locked: "0",
        }
    }
}

impl Cut {
    fn proof(&self, f: &Fixture) -> IndependentSpotEvidence {
        let balance = |name, total, locked| {
            Json::object()
                .set("asset", Json::str(name))
                .set("locked", Json::str(locked))
                .set(
                    "free",
                    Json::str(
                        cash(total)
                            .checked_sub(cash(locked))
                            .unwrap()
                            .to_canonical(),
                    ),
                )
        };
        let wallet = Json::parse(
            r#"{"uid":17,"updateTime":100,"accountType":"SPOT","openOrdersComplete":true,
            "nextCursor":null,"makerCommission":10,"takerCommission":10,"historyFromId":0}"#,
        )
        .unwrap()
        .set("openOrderCount", Json::int(self.orders.len() as i64))
        .set(
            "tradeCounts",
            Json::object().set(BTC, Json::int(self.trades.len() as i64)),
        )
        .set(
            "balances",
            Json::array(vec![
                balance("USDT", self.quote, self.quote_locked),
                balance("BTC", self.btc, self.btc_locked),
            ]),
        );
        let scan = SpotInventoryScan {
            account: f.core.config().descriptor.account.clone(),
            venue: VenueId::new("binance").unwrap(),
            native_uid: 17,
            after: Some(wallet.clone()),
            wallet,
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms: 100,
                orders: self.orders.clone(),
            }],
        };
        let history = vec![
            Json::parse(r#"{"uid":17,"updateTime":100,"fromId":0,"limit":1000,"nextCursor":null}"#)
                .unwrap()
                .set("symbol", Json::str(BTC))
                .set("trades", Json::array(self.trades.clone())),
        ];
        let head = f.core.last_event_id().unwrap();
        assert!(
            IndependentSpotEvidence::new(
                scan.clone(),
                history.clone(),
                binding(),
                head,
                f.mono.clone()
            )
            .is_err()
        );
        let raw =
            IndependentSpotEvidence::new_bounded(scan, history, binding(), head, f.mono.clone())
                .unwrap();
        let lane = Digest::of(b"bounded test lane");
        let commit = raw.native_commitment(4, lane);
        raw.with_native_identity(4, lane, binding(), commit)
            .unwrap()
    }
}

struct Dispute {
    f: Fixture,
    opening: Json,
    prefix: Vec<DomainEvent>,
    bids: [ApprovedOrderRef; 2],
}

impl Dispute {
    fn new() -> Self {
        Self::configured("110.11", false, |_| {})
    }

    fn configured(
        c: &str,
        extra_symbol: bool,
        configure: impl FnOnce(&mut EconomicCoreConfig),
    ) -> Self {
        Self::with_task(c, extra_symbol, None, configure)
    }

    fn with_task(
        c: &str,
        extra_symbol: bool,
        task_cap: Option<&str>,
        configure: impl FnOnce(&mut EconomicCoreConfig),
    ) -> Self {
        let mut cfg = config(Product::Spot, BTC);
        configure(&mut cfg);
        let mut f = desk_with_config(Mode::LiveControlled, cfg);
        let mut g = grant_mode("1500", "1500", true, Mode::LiveControlled)
            .set("credential_binding", Json::str(binding().hex()));
        if let Some(limit) = task_cap {
            let task = g
                .get("task_limits")
                .unwrap()
                .get("main-task")
                .unwrap()
                .clone()
                .set("max_cumulative_notional", Json::str(limit));
            g = g.set("task_limits", Json::object().set("main-task", task));
        }
        if extra_symbol {
            f.core
                .install_spot_instrument(InstrumentId::new("ETHUSDT").unwrap(), asset("ETH"))
                .unwrap();
            g = g.set(
                "instruments",
                Json::array(vec![Json::str(BTC), Json::str("ETHUSDT")]),
            );
        }
        let opening = f.core.to_state_json();
        committed(&mut f, g);
        for (id, amount) in [("A", "300"), ("B", "300"), ("C", c)] {
            committed(
                &mut f,
                allocate(&format!("draw-{id}"), id, amount, "main-task"),
            );
            activate_symbol(&mut f, id, BTC);
        }
        let initial = submit_order(&mut f, "C", 1, "0.1");
        record_transport(&mut f, &initial, 1);
        fill(
            &mut f,
            &initial,
            VenueReportKind::Filled,
            &Cut::default().trades[0],
        );
        let prefix = tagged_range(&mut f, &opening, &["A", "B", "C"]);
        // Both bids were live before either became ambiguous.
        let bids = [
            submit_order(&mut f, "A", 2, "1"),
            submit_order(&mut f, "B", 3, "1"),
        ];
        record_transport(&mut f, &bids[0], 2);
        record_transport(&mut f, &bids[1], 3);
        for bid in &bids {
            status(&mut f, bid, "", VenueReportKind::Unknown, "0");
        }
        let case = Self {
            f,
            opening,
            prefix,
            bids,
        };
        case.frozen();
        case
    }

    fn frozen(&self) {
        assert!(self.f.core.capital_domain_uncertain());
        for o in &self.bids {
            let local = self.f.core.order(&o.logical_order_id).unwrap();
            assert_eq!(local.state, OrderState::Unknown);
            assert!(local.venue_order_id.is_none());
            assert_eq!(local.reserved_cash, cash("100.1"));
            let book = self.f.core.ledger().strategy(&o.strategy_instance).unwrap();
            assert_eq!(book.assets.balance(&asset("USDT")).reserved, cash("100.1"));
            assert!(book.lot_qty(&asset("BTC")).unwrap().is_zero());
        }
    }

    fn replay(&mut self, o: &ApprovedOrderRef, e: &IndependentSpotEvidence) {
        self.prefix.extend(self.f.core.drain_events());
        let mut restored = EconomicCore::from_state_json(&self.opening).unwrap();
        restored.replay_events(&self.prefix).unwrap();
        assert_eq!(restored.semantic_digest(), self.f.core.semantic_digest());
        assert!(
            restored
                .take_independent_spot_sale(o, e, &self.f.mono)
                .is_err()
        );
    }
}

fn propose(f: &Fixture, slot: u32, side: Side, price: &str, qty: &str) -> DecisionProposal {
    place(f, "C", BTC, slot, side, price, qty)
}

fn install(
    f: &mut Fixture,
    p: &DecisionProposal,
    e: &IndependentSpotEvidence,
) -> myrmeon_core::Result<DecisionReceipt> {
    f.core.admit_independent_spot_sale(
        p,
        &f.logical,
        &f.mono,
        Some(Price::parse("100").unwrap()),
        f.mono.ticks_ns + 1_000_000_000,
        e,
    )
}

#[track_caller]
fn approve(f: &mut Fixture, p: &DecisionProposal, e: &IndependentSpotEvidence) -> ApprovedOrderRef {
    f.core
        .check_counted_spot_sale_resources(p, e, &f.mono)
        .unwrap();
    let r = install(f, p, e).unwrap();
    assert_eq!(r.disposition, Disposition::Accepted);
    let o = r.order_refs[0].clone();
    assert!(o.client_order_id.as_str().contains("S03"));
    f.core.verify_independent_spot_sale(&o, e, &f.mono).unwrap();
    o
}

#[track_caller]
fn assert_refused(f: &mut Fixture, p: &DecisionProposal, e: &IndependentSpotEvidence) {
    let before = (
        f.core.seq(),
        f.core.financial_revision(),
        f.core.next_client_ordinal(),
    );
    assert!(install(f, p, e).is_err(), "unexpected approval {p:?}");
    assert_eq!(
        (
            f.core.seq(),
            f.core.financial_revision(),
            f.core.next_client_ordinal()
        ),
        before
    );
}

fn handoff(f: &mut Fixture, o: &ApprovedOrderRef, e: &IndependentSpotEvidence) {
    f.core.take_independent_spot_sale(o, e, &f.mono).unwrap();
    assert!(f.core.take_independent_spot_sale(o, e, &f.mono).is_err());
    record_transport(f, o, 4);
}

#[test]
fn independent_portfolio_only_complete_symbol_scope_and_noncrossing_orders() {
    let mut missing = Dispute::configured("110.11", true, |_| {});
    let f = &mut missing.f;
    let e = Cut::default().proof(f);
    let sale = propose(f, 4, Side::Sell, "105", "0.04");
    assert_refused(f, &sale, &e);
    missing.frozen();

    let mut d = Dispute::configured("110.11", false, |cfg| {
        cfg.limits.price_band_bps = Some(myrmeon_core::Bps(500));
    });
    let f = &mut d.f;
    let sale = propose(f, 4, Side::Sell, "105", "0.04");
    let e = Cut::default().proof(f);
    let outside_band = propose(f, 4, Side::Sell, "105.01", "0.04");
    assert_refused(f, &outside_band, &e);
    for limit in ["99.99", "100"] {
        let crossing = propose(f, 4, Side::Sell, limit, "0.04");
        assert_refused(f, &crossing, &e);
    }
    f.core
        .check_counted_spot_sale_resources(&sale, &e, &f.mono)
        .unwrap();

    for manual in [false, true] {
        for (limit, locked, allowed) in [
            ("104.99", "304.99", true),
            ("105", "305", false),
            ("106", "306", false),
        ] {
            let mut other = Cut::default();
            other.orders.push(if manual {
                open(13, limit).set("clientOrderId", Json::str("manual-ticket"))
            } else {
                open(13, limit)
            });
            other.quote_locked = locked;
            let proof = other.proof(f);
            assert_eq!(
                f.core
                    .check_counted_spot_sale_resources(&sale, &proof, &f.mono)
                    .is_ok(),
                allowed
            );
            if !allowed {
                assert_refused(f, &sale, &proof);
            }
        }
    }
    // Exactly 5,000 unallocated USDT. A third bid can exhaust the
    // separate fee coverage even while the desk still has free money.
    for (qty, locked, allowed) in [("47.95", "4995", true), ("48", "5000", false)] {
        let mut other = Cut::default();
        other
            .orders
            .push(open(13, "100").set("origQty", Json::str(qty)));
        other.quote_locked = locked;
        let proof = other.proof(f);
        assert_eq!(
            f.core
                .check_counted_spot_sale_resources(&sale, &proof, &f.mono)
                .is_ok(),
            allowed
        );
        if !allowed {
            assert_refused(f, &sale, &proof);
        }
    }
    let mut unnamed_ask = Cut::default();
    unnamed_ask.orders.push(
        open(13, "106")
            .set("side", Json::str("SELL"))
            .set("origQty", Json::str("0.01")),
    );
    unnamed_ask.btc_locked = "0.01";
    let ask = unnamed_ask.proof(f);
    assert_refused(f, &sale, &ask);
    // One possible native order cannot cover two local unknowns.
    let mut missing_bid = Cut::default();
    missing_bid.orders.pop();
    missing_bid.quote_locked = "100";
    let short = missing_bid.proof(f);
    assert_refused(f, &sale, &short);
    let mut alias = Cut::default();
    alias.orders[0] = open(11, "100").set(
        "origClientOrderId",
        Json::str(d.bids[0].client_order_id.as_str()),
    );
    let conflict = alias.proof(f);
    assert_refused(f, &sale, &conflict);
    let mut unproved = Cut::default();
    unproved.trades.clear();
    let missing_trade = unproved.proof(f);
    assert_refused(f, &sale, &missing_trade);
    let mut missing_terms = Cut::default();
    missing_terms.orders[0] = open(11, "100").set("type", Json::str("MARKET"));
    let unbounded = missing_terms.proof(f);
    assert_refused(f, &sale, &unbounded);
    let mut bad = sale.clone();
    let Action::PlaceNative { native_order, .. } = &mut bad.actions[0] else {
        unreachable!()
    };
    native_order.time_in_force = Some("FOK".into());
    assert_refused(f, &bad, &e);
    let o = approve(f, &sale, &e);
    assert_eq!(Cash::from(o.reserved_qty), cash("0.04"));
    handoff(f, &o, &e);
    d.frozen();
}

#[test]
fn independent_portfolio_ack_partial_sale_reserved_once_and_terminal_replay() {
    let mut d = Dispute::new();
    let f = &mut d.f;
    let mut cut = Cut::default();
    let e = cut.proof(f);
    let sale = propose(f, 4, Side::Sell, "105", "0.04");
    let o = approve(f, &sale, &e);
    handoff(f, &o, &e);
    status(f, &o, "704", VenueReportKind::Accepted, "0");
    let fits = propose(f, 5, Side::Sell, "105", "0.06");
    let over = propose(f, 5, Side::Sell, "105", "0.0601");
    let missing = cut.proof(f);
    assert_refused(f, &fits, &missing);
    let ask = open(704, "105")
        .set("side", Json::str("SELL"))
        .set("origQty", Json::str("0.04"))
        .set("clientOrderId", Json::str(o.client_order_id.as_str()));
    cut.orders.push(ask.clone());
    cut.btc_locked = "0.04";
    let ack = cut.proof(f);
    f.core
        .check_counted_spot_sale_resources(&fits, &ack, &f.mono)
        .unwrap();
    assert_refused(f, &over, &ack);
    let crossing = propose(f, 5, Side::Buy, "105", "0.1");
    assert_refused(f, &crossing, &ack);
    let bid = propose(f, 5, Side::Buy, "104.99", "0.1");
    f.core
        .check_counted_spot_sale_resources(&bid, &ack, &f.mono)
        .unwrap();

    let first = trade(4, 704, Side::Sell, "0.01", "105", "1.05", "0.00105");
    fill(f, &o, VenueReportKind::PartiallyFilled, &first);
    cut.trades.push(first);
    cut.btc = "0.09";
    cut.btc_locked = "0.03";
    cut.quote = "14991.03895";
    let mismatched = cut.proof(f);
    assert_refused(f, &fits, &mismatched);
    cut.orders[2] = ask
        .set("status", Json::str("PARTIALLY_FILLED"))
        .set("executedQty", Json::str("0.01"));
    let partial = cut.proof(f);
    let book = f.core.ledger().strategy(&strategy("C")).unwrap();
    assert_eq!(book.lot_qty(&asset("BTC")).unwrap(), cash("0.09"));
    assert_eq!(book.assets.balance(&asset("BTC")).reserved, cash("0.03"));
    assert_eq!(book.assets.balance(&asset("BTC")).free, cash("0.06"));
    assert_eq!(book.fees_paid, cash("0.01105"));
    assert_refused(f, &over, &partial);
    // An independent branch may reserve the entire residual, never the open sale too.
    let prior = f.core.clone();
    let second = approve(f, &fits, &partial);
    f.core
        .take_independent_spot_sale(&second, &partial, &f.mono)
        .unwrap();
    assert_eq!(
        f.core.ledger().allocated_reserved(&asset("BTC")).unwrap(),
        cash("0.09")
    );
    f.core = prior;

    let last = trade(5, 704, Side::Sell, "0.03", "105", "3.15", "0.00315");
    fill(f, &o, VenueReportKind::Filled, &last);
    cut.trades.push(last);
    cut.orders.pop();
    cut.btc = "0.06";
    cut.btc_locked = "0";
    cut.quote = "14994.1858";
    let final_cut = cut.proof(f);
    f.core
        .check_counted_spot_sale_resources(&fits, &final_cut, &f.mono)
        .unwrap();
    let c = f.core.ledger().strategy(&strategy("C")).unwrap();
    assert_eq!(c.lot_qty(&asset("BTC")).unwrap(), cash("0.06"));
    assert_eq!(c.assets.balance(&asset("USDT")).free, cash("104.2958"));
    assert_eq!(c.fees_paid, cash("0.0142"));
    assert_eq!(c.lifetime_sold, cash("4.2"));
    assert!(c.assets.balance(&asset("BTC")).reserved.is_zero());
    d.frozen();
    d.replay(&o, &e);
}

#[test]
fn independent_portfolio_installed_sibling_serializes_last_inventory_and_crossing() {
    let mut d = Dispute::new();
    let f = &mut d.f;
    let e = Cut::default().proof(f);
    let a = propose(f, 4, Side::Sell, "105", "0.06");
    let b = propose(f, 5, Side::Sell, "105", "0.06");
    f.core
        .check_counted_spot_sale_resources(&b, &e, &f.mono)
        .unwrap();
    let first = approve(f, &a, &e);
    assert_refused(f, &b, &e);
    let current = Cut::default().proof(f);
    assert_refused(f, &b, &current);
    let crosses = propose(f, 5, Side::Buy, "105", "0.1");
    assert_refused(f, &crosses, &current);
    let fits = propose(f, 5, Side::Sell, "105", "0.04");
    let next = approve(f, &fits, &current);
    assert_eq!(
        f.core.ledger().allocated_reserved(&asset("BTC")).unwrap(),
        cash("0.1")
    );
    let mut previous = f.core.clone();
    assert!(
        previous
            .take_independent_spot_sale(&first, &e, &f.mono)
            .is_err()
    );
    f.core
        .take_independent_spot_sale(&next, &current, &f.mono)
        .unwrap();
    d.frozen();
}

fn account(cfg: &mut EconomicCoreConfig, cap: &str) {
    cfg.risk_contract_version = POSITION_RISK_VERSION.into();
    cfg.limits.max_account_position_notional = cash(cap);
}

#[test]
fn independent_portfolio_limit_buy_fees_and_simultaneous_fill_limits() {
    // Original lot 10, two UNKNOWNs 200, two possible extra bids 200, C's new buy 100.
    // One-order limits alone would accept every row here.
    for mut d in [
        Dispute::configured("110.01", false, |_| {}),
        Dispute::with_task("110.11", false, Some("509.99"), |_| {}),
        Dispute::configured("110.11", false, |c| account(c, "509.99")),
        Dispute::configured("110.11", false, |c| c.limits.max_open_orders = 4),
        Dispute::configured("110.11", false, |c| {
            c.limits.max_in_flight_notional = cash("499.99")
        }),
        Dispute::configured("110.11", false, |c| {
            c.capital.max_cumulative_notional = Some(cash("509.99"))
        }),
        Dispute::configured("110.11", false, |c| {
            c.risk_contract_version = POSITION_RISK_VERSION.into();
            c.limits.max_position_notional = cash("109.99");
        }),
    ] {
        let f = &mut d.f;
        let e = Cut::default().proof(f);
        let bid = propose(f, 4, Side::Buy, "100", "1");
        assert_refused(f, &bid, &e);
        d.frozen();
    }
    let mut d = Dispute::with_task("110.11", false, Some("510"), |c| {
        account(c, "510");
        c.limits.max_position_notional = cash("110");
        c.limits.max_open_orders = 5;
        c.limits.max_in_flight_notional = cash("500");
        c.capital.max_cumulative_notional = Some(cash("510"));
    });
    let f = &mut d.f;
    let e = Cut::default().proof(f);
    let bid = propose(f, 4, Side::Buy, "100", "1");
    let o = approve(f, &bid, &e);
    assert_eq!(o.reserved_cash, cash("100.1"));
    assert!(free(f, "C").is_zero());
    handoff(f, &o, &e);
    d.frozen();
    d.replay(&o, &e);
}

#[test]
fn independent_portfolio_ioc_buy_partial_holds_until_terminal() {
    for native in [false, true] {
        let mut d = Dispute::new();
        let f = &mut d.f;
        let mut cut = Cut::default();
        let e = cut.proof(f);
        let mut p = propose(f, 4, Side::Buy, "100", "1");
        let Action::PlaceNative {
            venue,
            instrument,
            product,
            side,
            price,
            qty,
            mut native_order,
            ..
        } = p.actions[0].clone()
        else {
            unreachable!()
        };
        p.actions[0] = if native {
            native_order.time_in_force = Some("IOC".into());
            Action::PlaceNative {
                venue,
                instrument,
                product,
                side,
                price,
                qty,
                native_order,
                total_pusd: None,
                reduce_only: false,
            }
        } else {
            Action::PlaceIoc {
                venue,
                instrument,
                product,
                side,
                price,
                qty,
            }
        };
        let o = approve(f, &p, &e);
        assert_eq!(o.reserved_cash, cash("100.1"));
        handoff(f, &o, &e);
        let first = trade(4, 704, Side::Buy, "0.4", "100", "40", "0.04");
        fill(f, &o, VenueReportKind::PartiallyFilled, &first);
        let partial = f.core.order(&o.logical_order_id).unwrap();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.reserved_cash, cash("60.06"));
        assert!(free(f, "C").is_zero());
        status(f, &o, "704", VenueReportKind::Expired, "0.4");
        let terminal = f.core.order(&o.logical_order_id).unwrap();
        assert_eq!(terminal.state, OrderState::Expired);
        assert!(terminal.reserved_cash.is_zero());
        assert_eq!(free(f, "C"), cash("60.06"));
        let c = f.core.ledger().strategy(&strategy("C")).unwrap();
        assert_eq!(c.lot_qty(&asset("BTC")).unwrap(), cash("0.5"));
        assert_eq!(c.fees_paid, cash("0.05"));
        cut.trades.push(first);
        cut.btc = "0.5";
        cut.quote = "14949.95";
        let fresh = cut.proof(f);
        let bid = propose(f, 5, Side::Buy, "100", "0.6");
        f.core
            .check_counted_spot_sale_resources(&bid, &fresh, &f.mono)
            .unwrap();
        let over = propose(f, 5, Side::Buy, "100", "0.6001");
        assert_refused(f, &over, &fresh);
        d.frozen();
        d.replay(&o, &e);
    }
}

#[test]
fn independent_portfolio_recheck_after_valuation_change_and_replay() {
    let mut d = Dispute::configured("110.11", false, |cfg| account(cfg, "510.5"));
    let f = &mut d.f;
    let btc = InstrumentId::new(BTC).unwrap();
    f.core
        .set_spot_position_mark(&btc, Price::parse("105").unwrap());
    let e = Cut::default().proof(f);
    let p = propose(f, 4, Side::Buy, "100", "1");
    let o = approve(f, &p, &e);
    // The lower valuation still fits. The durable approval binds the original mark.
    for mark in ["104.99", "106"] {
        let mut changed = f.core.clone();
        changed.set_spot_position_mark(&btc, Price::parse(mark).unwrap());
        assert!(changed.take_independent_spot_sale(&o, &e, &f.mono).is_err());
    }
    f.core.take_independent_spot_sale(&o, &e, &f.mono).unwrap();
    d.frozen();
    d.replay(&o, &e);

    let (installed, accepted) = d.prefix.split_last().unwrap();
    assert_eq!(installed.event_type, DomainEventType::OrderInstalled);
    assert_eq!(
        accepted.last().unwrap().event_type,
        DomainEventType::DecisionAccepted
    );
    let mut replay = EconomicCore::from_state_json(&d.opening).unwrap();
    replay.replay_events(accepted).unwrap();
    assert_eq!(replay.pending_installations(), 1);
    // Preserve a valid envelope while removing the already approved fee.
    let mut short = installed.clone();
    short.payload = short.payload.set("reserved_cash", Json::str("100"));
    short.payload_digest = Digest::of_json(&short.payload);
    short.event_id = short.compute_event_id();
    assert!(replay.replay_event(&short).is_err());
    assert!(replay.replay_event(installed).unwrap().is_applied());
    let digest = replay.semantic_digest();
    assert_eq!(
        replay.replay_event(installed).unwrap().disposition,
        myrmeon_core::ReplayDisposition::Duplicate
    );
    let mut twice = installed.clone();
    twice.sequence += 1;
    twice.event_id = twice.compute_event_id();
    assert!(replay.replay_event(&twice).is_err());
    assert_eq!(replay.semantic_digest(), digest);
}

#[test]
fn independent_portfolio_prewrite_stop_revocation_and_late_disputed_fill() {
    let mut d = Dispute::new();
    let f = &mut d.f;
    let e = Cut::default().proof(f);
    let p = propose(f, 4, Side::Sell, "105", "0.04");
    let o = approve(f, &p, &e);
    let mut stale = f.mono.clone();
    stale.ticks_ns = e.valid_until_mono_ns();
    let mut expired = f.core.clone();
    assert!(expired.take_independent_spot_sale(&o, &e, &stale).is_err());
    let mut next_epoch = f.core.clone();
    next_epoch.set_stream_epoch(next_epoch.stream_epoch() + 1);
    assert!(
        next_epoch
            .take_independent_spot_sale(&o, &e, &f.mono)
            .is_err()
    );
    let mut stopped = f.core.clone();
    stopped
        .stop("controlled pre-write stop", &f.logical, &f.mono)
        .unwrap();
    assert!(stopped.take_independent_spot_sale(&o, &e, &f.mono).is_err());
    let prior = f.core.clone();
    committed(f, command("withdraw", "REVOKE"));
    assert!(f.core.take_independent_spot_sale(&o, &e, &f.mono).is_err());
    d.frozen();
    let f = &mut d.f;
    f.core = prior;
    let late = trade(8, 708, Side::Buy, "1", "100", "100", "0.1");
    fill(f, &d.bids[0], VenueReportKind::Filled, &late);
    assert!(f.core.take_independent_spot_sale(&o, &e, &f.mono).is_err());
    let a = f.core.ledger().strategy(&strategy("A")).unwrap();
    assert_eq!(a.lot_qty(&asset("BTC")).unwrap(), cash("1"));
    assert_eq!(a.fees_paid, cash("0.1"));
    assert_eq!(free(f, "A"), cash("199.9"));
    let b = f.core.order(&d.bids[1].logical_order_id).unwrap();
    assert_eq!(b.state, OrderState::Unknown);
    assert_eq!(b.reserved_cash, cash("100.1"));
    let c = f.core.order(&o.logical_order_id).unwrap();
    assert!(!c.writer_started && !c.handed_off);
    assert_eq!(c.reserved_qty, cash("0.04"));
    d.replay(&o, &e);
}

#[test]
fn independent_portfolio_gateway_zero_prefix_keeps_other_holds_and_needs_fresh_cut() {
    let mut d = Dispute::new();
    let f = &mut d.f;
    let e = Cut::default().proof(f);
    let p = propose(f, 4, Side::Sell, "105", "0.04");
    let o = approve(f, &p, &e);
    f.core.take_independent_spot_sale(&o, &e, &f.mono).unwrap();

    // The ordinary writer emitted six facts for the three setup orders.
    // Sequence seven proves zero bytes, with no WriterStarted or HandedOff.
    let mut fact = transport_start(f, &o, "writer", 7);
    fact.attempt_id =
        myrmeon_core::ids::SendAttemptId::derive(o.logical_order_id, o.auth_generation, 0);
    fact.kind = TransportKind::ProvenNotSent;
    fact.wire_digest = Digest::of(b"transport-zero-prefix");
    let mut wrong_attempt = fact.clone();
    wrong_attempt.attempt_id =
        myrmeon_core::ids::SendAttemptId::derive(o.logical_order_id, o.auth_generation, 1);
    let before = f.core.seq();
    assert!(
        f.core
            .install_transport_fact(&wrong_attempt, &f.logical, &f.mono)
            .is_err()
    );
    assert_eq!(f.core.seq(), before);
    assert_eq!(
        f.core.order(&o.logical_order_id).unwrap().reserved_qty,
        cash("0.04")
    );
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    let after = f.core.seq();
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    assert_eq!(f.core.seq(), after);
    let local = f.core.order(&o.logical_order_id).unwrap();
    assert_eq!(local.state, OrderState::ProvenNotSent);
    assert!(!local.writer_started && !local.handed_off && local.venue_order_id.is_none());
    assert!(local.reserved_qty.is_zero());
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("C"))
            .unwrap()
            .assets
            .balance(&asset("BTC"))
            .free,
        cash("0.1")
    );
    d.frozen();

    let f = &mut d.f;
    assert!(
        f.core
            .independent_history_orders()
            .unwrap()
            .iter()
            .any(|r| r.id == o.logical_order_id && r.state == OrderState::ProvenNotSent)
    );
    let fresh_proposal = propose(f, 5, Side::Sell, "105", "0.04");
    assert_refused(f, &fresh_proposal, &e);
    let mut conflict = Cut::default();
    conflict.orders[0] =
        open(11, "100").set("clientOrderId", Json::str(o.client_order_id.as_str()));
    let alias = conflict.proof(f);
    assert_refused(f, &fresh_proposal, &alias);
    d.prefix.extend(f.core.drain_events());
    let mut compact =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    // The image alone has the writer digest, without the fact-to-order link.
    assert!(compact.independent_history_orders().is_err());
    let fresh = Cut::default().proof(f);
    let replacement = approve(f, &fresh_proposal, &fresh);
    assert_ne!(replacement.logical_order_id, o.logical_order_id);
    assert_ne!(replacement.client_order_id, o.client_order_id);
    f.core
        .take_independent_spot_sale(&replacement, &fresh, &f.mono)
        .unwrap();
    let tail = f.core.drain_events();
    assert_eq!(tail.len(), 2);
    let mut inconsistent = tail[0].clone();
    assert_eq!(inconsistent.event_type, DomainEventType::DecisionAccepted);
    let field = "independent_spot_sale";
    let row = inconsistent.payload.get(field).unwrap().clone();
    assert_eq!(
        row.get("unsent_facts"),
        Some(&Json::array(vec![fact.to_json()]))
    );
    fact.wire_digest = Digest::of(b"another refusal");
    inconsistent.payload = inconsistent.payload.set(
        field,
        row.set("unsent_facts", Json::array(vec![fact.to_json()])),
    );
    inconsistent.payload_digest = Digest::of_json(&inconsistent.payload);
    inconsistent.event_id = inconsistent.compute_event_id();
    assert!(compact.replay_event(&inconsistent).is_err());
    assert!(compact.independent_history_orders().is_err());
    compact.replay_events(&tail).unwrap();
    compact.independent_history_orders().unwrap();
    assert_eq!(compact.semantic_digest(), f.core.semantic_digest());
    assert!(
        compact
            .take_independent_spot_sale(&replacement, &fresh, &f.mono)
            .is_err()
    );
    d.prefix.extend(tail);
    d.frozen();
    d.replay(&replacement, &fresh);
}

#[test]
fn independent_portfolio_partial_gtc_buy_holds_price_improvement_until_terminal() {
    let mut d = Dispute::new();
    let f = &mut d.f;
    let mut cut = Cut::default();
    let e = cut.proof(f);
    let p = propose(f, 4, Side::Buy, "100", "1");
    let o = approve(f, &p, &e);
    handoff(f, &o, &e);
    let first = trade(4, 704, Side::Buy, "0.4", "99", "39.6", "0.0396");
    fill(f, &o, VenueReportKind::PartiallyFilled, &first);
    cut.trades.push(first);
    cut.btc = "0.5";
    cut.quote = "14950.3504";
    cut.quote_locked = "260";
    cut.orders.push(
        open(704, "100")
            .set("clientOrderId", Json::str(o.client_order_id.as_str()))
            .set("status", Json::str("PARTIALLY_FILLED"))
            .set("executedQty", Json::str("0.4")),
    );
    let updated = cut.proof(f);
    let local = f.core.order(&o.logical_order_id).unwrap();
    assert_eq!(local.reserved_cash, cash("60.4604"));
    assert!(free(f, "C").is_zero());
    let too_much = propose(f, 5, Side::Sell, "105", "0.51");
    assert_refused(f, &too_much, &updated);
    let sale = propose(f, 5, Side::Sell, "105", "0.5");
    let next = approve(f, &sale, &updated);
    f.core
        .take_independent_spot_sale(&next, &updated, &f.mono)
        .unwrap();
    d.frozen();
    d.replay(&next, &updated);
}
