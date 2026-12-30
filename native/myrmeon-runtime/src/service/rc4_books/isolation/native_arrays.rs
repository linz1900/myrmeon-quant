//! Ordinary-shaped arrays, with neither peer counts nor completeness flags.
use super::*;

#[derive(Clone, Copy)]
enum Variant {
    Consistent,
    ReplacedBid,
    OpenBidDrift,
    ChangedCreationTime,
    TerminalCreationTime,
    TerminalMakerFlag,
    OmittedOrder,
    OmittedTrade,
    OmittedBoth,
    OmittedOpen,
    Fee,
    ForeignTrade,
    RepeatOrder,
    RecentExtraOrder,
    RecentExtraTrade,
    RecentChangedFee,
    ConflictingSide,
    CumulativeQty(&'static str),
    TradeId(i64),
    PagedTrades(Tail),
}

#[derive(Clone, Copy, Debug)]
enum Tail {
    Complete,
    OmittedOrigin,
    ChangedFirst,
    Repeated,
    Missing,
}

// 1,001 executions on the first bid, each for 0.001 USDT plus 0.000001 fee.
// Sparse IDs distinguish the successor of the last ID from a page offset.
fn btc_trade(id: i64, time: i64) -> Json {
    Json::object()
        .set("symbol", Json::str("BTCUSDT"))
        .set("orderId", Json::int(701))
        .set("id", Json::int(id))
        .set("price", Json::str("100"))
        .set("qty", Json::str("0.00001"))
        .set("quoteQty", Json::str("0.001"))
        .set("commission", Json::str("0.000001"))
        .set("commissionAsset", Json::str("USDT"))
        .set("isBuyer", Json::Bool(true))
        .set("time", Json::int(time))
}

fn native_scan(books: &mut Books, variant: Variant) -> Result<Json> {
    pinned_scan(books, variant, None)
}

fn pinned_scan(books: &mut Books, variant: Variant, pin: Option<Digest>) -> Result<Json> {
    let listener = Arc::new(prepare_listener(books));
    // Keep the socket open until the scan returns. An unexpected read after a
    // repeated ID must fail the test, even if the client reports an I/O error.
    let remaining = Arc::clone(&listener);
    let recorded = books.peer.clone();
    let (purchase_ms, bids_ms) = (books.purchase_ms, books.bids_ms);
    let peer =
        thread::spawn(move || serve_arrays(&listener, &recorded, purchase_ms, bids_ms, variant));

    let result = match pin {
        Some(_) => independent_spot::scan_history_with_pin(&mut books.sim.rt, pin),
        None => independent_spot::scan_history(&mut books.sim.rt),
    };
    let gets = peer.join().unwrap();
    assert_eq!(
        gets,
        match variant {
            Variant::RepeatOrder => 4,
            Variant::PagedTrades(Tail::Repeated) => 5,
            Variant::RecentExtraOrder => 7,
            Variant::RecentExtraTrade => 8,
            Variant::RecentChangedFee => 10,
            Variant::PagedTrades(Tail::ChangedFirst | Tail::OmittedOrigin) => 10,
            Variant::PagedTrades(Tail::Complete | Tail::Missing) => 14,
            _ => 12,
        }
    );
    remaining.set_nonblocking(true).unwrap();
    assert_eq!(
        remaining.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    result
}

fn assert_pending(books: &mut Books, before: Digest) {
    assert!(matches!(
        books.sim.rt.capital_owner.as_ref().unwrap().history,
        independent_spot::Acquisition::Pending
    ));
    assert_eq!(books.sim.rt.core().semantic_digest(), before);
    assert_unwritten(books);
}

// Replace the capital owner, including every transient acquisition and lease.
// Keep the same Runtime, Journal, peer and account directory.
fn replace_history_owner(books: &mut Books) {
    let rt = &mut books.sim.rt;
    let binding = rt
        .core()
        .capital()
        .confirmed_grant()
        .unwrap()
        .credential_binding;
    rt.capital_owner = Some(capital::Owner::new(
        String::new(),
        mpsc::channel().0,
        true,
        None,
        Some(binding),
        None,
    ));
    capital::refresh_risk_fence(rt);
    assert!(capital::controlled_spot_binding(rt, binding));
    assert!(matches!(
        rt.capital_owner.as_ref().unwrap().history,
        independent_spot::Acquisition::Unused
    ));
}

#[test]
fn rc4_native_arrays_retain_identity_after_owner_replacement_in_both_directions() {
    for counted_first in [true, false] {
        let mut books = Books::unresolved();
        let before = books.sim.rt.core().semantic_digest();
        if counted_first {
            read_once(&mut books, Cut::Complete).unwrap();
        } else {
            native_scan(&mut books, Variant::ReplacedBid).unwrap();
        }
        let path = books
            .sim
            .rt
            .config
            .status_file
            .with_extension("spot-orders.json");
        let saved = std::fs::read(&path).unwrap();
        replace_history_owner(&mut books);
        if counted_first {
            assert!(native_scan(&mut books, Variant::ReplacedBid).is_err());
        } else {
            assert!(read_once(&mut books, Cut::Complete).is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        assert_pending(&mut books, before);
        replace_history_owner(&mut books);
        let consistent = if counted_first {
            Variant::Consistent
        } else {
            Variant::ReplacedBid
        };
        native_scan(&mut books, consistent).unwrap();
        assert_pending(&mut books, before);
    }
}

#[test]
fn rc4_native_arrays_persist_creation_time_across_counted_refresh_and_owner_loss() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    native_scan(&mut books, Variant::Consistent).unwrap();
    replace_history_owner(&mut books);
    read_once(&mut books, Cut::Complete).unwrap();
    replace_history_owner(&mut books);
    assert!(native_scan(&mut books, Variant::ChangedCreationTime).is_err());
    assert_pending(&mut books, before);
    assert!(read_once(&mut books, Cut::Complete)
        .unwrap()
        .has_history_counts());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_native_arrays_damaged_record_cannot_replace_evidence_or_restore_permission() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    let path = books
        .sim
        .rt
        .config
        .status_file
        .with_extension("spot-orders.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(read_once(&mut books, Cut::Complete).is_err());
    assert!(!path.exists());
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_pending(&mut books, before);
    replace_history_owner(&mut books);
    assert!(read_once(&mut books, Cut::Complete).is_err());
    assert!(!path.exists());
    std::fs::write(&path, &saved[..saved.len() / 2]).unwrap();
    replace_history_owner(&mut books);
    assert!(read_once(&mut books, Cut::Complete).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), &saved[..saved.len() / 2]);
    assert_pending(&mut books, before);
    std::fs::write(&path, saved).unwrap();
    native_scan(&mut books, Variant::Consistent).unwrap();
    assert_pending(&mut books, before);
}

fn writer_archives(books: &Books) -> [Digest; 3] {
    // This archive is built from the writer's recording before opening a socket.
    let PeerInventory {
        mut orders,
        purchase,
        ..
    } = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
    orders.reverse();
    let bids: Vec<_> = orders
        .into_iter()
        .map(|row| {
            row.set("time", Json::int(books.bids_ms))
                .set("cummulativeQuoteQty", Json::str("0"))
        })
        .collect();
    let filled = Json::parse(r#"{"symbol":"ETHUSDT","orderId":700,"side":"BUY","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"price":"100","origQty":"0.1","executedQty":"0.1","cummulativeQuoteQty":"10","status":"FILLED"}"#).unwrap()
        .set("time", Json::int(books.purchase_ms)).set("updateTime", Json::int(books.purchase_ms));
    let listing = |orders, trades| {
        Json::object()
            .set("allOrders", Json::array(vec![Json::array(orders)]))
            .set("myTrades", Json::array(vec![Json::array(trades)]))
    };
    let seal = |rows| {
        Digest::of_json(&Json::parse(r#"{"schema":"myrmeon-controlled-spot-archive/1","venue":"binance","account":"synthetic","uid":7819,"product":"SPOT","from_id":0}"#).unwrap()
        .set("symbols", Json::object()
            .set("BTCUSDT", listing(rows, vec![]))
            .set("ETHUSDT", listing(vec![filled.clone()], vec![purchase.clone()]))))
    };
    let mut extra = bids.clone();
    extra.insert(
        0,
        bids[0]
            .clone()
            .set("orderId", Json::int(400))
            .set("status", Json::str("CANCELED")),
    );
    let mut replaced = bids.clone();
    replaced[0] = replaced[0].clone().set("orderId", Json::int(401));
    [seal(bids), seal(extra), seal(replaced)]
}

#[test]
fn rv1_native_first_scan_detects_common_omission_before_publication() {
    for bad in [1, 2] {
        let mut books = Books::unresolved();
        let before = books.sim.rt.core().semantic_digest();
        let path = books
            .sim
            .rt
            .config
            .status_file
            .with_extension("spot-orders.json");
        let pins = writer_archives(&books);
        assert!(pinned_scan(&mut books, Variant::Consistent, Some(pins[bad])).is_err());
        let pending = std::fs::read(&path).unwrap();
        let record = jsonutil::load(&path).unwrap();
        assert_eq!(record.int_field("observed_ms"), Ok(0));
        assert_eq!(
            record.str_field("required_archive").unwrap(),
            pins[bad].hex()
        );
        assert_pending(&mut books, before);
        replace_history_owner(&mut books);
        books.sim.rt.spot_history_pin = None;
        assert!(native_scan(&mut books, Variant::Consistent).is_err());
        // A caller cannot switch to the matching (weaker) seal, even after
        // losing the transient owner. Reject before opening any socket.
        let listener = prepare_listener(&mut books);
        assert!(independent_spot::scan_history_with_pin(&mut books.sim.rt, Some(pins[0])).is_err());
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(std::fs::read(&path).unwrap(), pending);
        assert_pending(&mut books, before);
    }
}

fn paired_read(books: &mut Books, cut: Cut, variant: Variant) -> Result<IndependentSpotEvidence> {
    let listener = Arc::new(prepare_listener(books));
    let retained = listener.clone();
    let recorded = books.peer.clone();
    let (purchase, bids) = (books.purchase_ms, books.bids_ms);
    let peer = thread::spawn(move || {
        let tls = loopback_tls();
        let mut rows = None;
        for (i, (path, symbol)) in GETS.into_iter().enumerate() {
            let mut stream = verified_get(&listener, &tls, path, symbol.map(|s| (s, "0")));
            let data = rows.get_or_insert_with(|| {
                cut.responses(PeerInventory::read(&recorded, purchase, bids))
            });
            let body = data[i].canonical_string();
            use std::io::Write;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            stream.flush().unwrap();
        }
        assert_eq!(
            serve_arrays(&listener, &recorded, purchase, bids, variant),
            12
        );
    });
    let result = independent_spot::read_history(&mut books.sim.rt);
    peer.join().unwrap();
    assert_eq!(retained.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    result
}

#[test]
fn rc4_pinned_counts_require_an_exact_fresh_scan_before_a_single_independent_sale() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    let valid = writer_archives(&books)[0];
    assert!(pinned_scan(&mut books, Variant::ChangedCreationTime, Some(valid)).is_err());
    assert!(paired_read(&mut books, Cut::Complete, Variant::ChangedCreationTime).is_err());
    assert_pending(&mut books, before);
    native_scan(&mut books, Variant::Consistent).unwrap();
    let prior = books.sim.rt.spot_history_pin;
    for cut in CHANGED_TRADES {
        assert!(paired_read(&mut books, cut, Variant::Consistent).is_err());
        assert_eq!(books.sim.rt.spot_history_pin, prior);
        assert_pending(&mut books, before);
    }
    let older = paired_read(&mut books, Cut::Complete, Variant::Consistent).unwrap();
    assert!(native_scan(&mut books, Variant::ChangedCreationTime).is_err());
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &older).is_err());
    assert_pending(&mut books, before);
    let cut = paired_read(&mut books, Cut::Complete, Variant::Consistent).unwrap();
    let sale = admit_c(&mut books, &cut);
    settle_journal(&mut books.sim);
    release_c(&mut books, &sale, &cut).unwrap();
    handoff(&mut books.sim, &books.rx, &sale);
    assert_eq!(books.peer.send_calls(), 4);
    books.assert_receipts(Some(&sale));
    books.assert_reservations(true);
}

#[test]
fn rc4_native_arrays_accept_repeated_history_and_matching_counted_refresh() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    for _ in 0..2 {
        native_scan(&mut books, Variant::Consistent).unwrap();
        assert_pending(&mut books, before);
    }
    // The counted peer lists 702 before 701 and omits creation timestamps.
    let proof = read_once(&mut books, Cut::Complete).unwrap();
    assert!(proof.has_history_counts());
    assert_eq!(books.sim.rt.core().semantic_digest(), before);
    assert_unwritten(&mut books);
}

fn reject_counted_trade_change(books: &mut Books, change: Cut) {
    let rt = &books.sim.rt;
    let snapshot = rt.config.status_file.with_extension("spot-orders.json");
    let commitment = rt.config.stop_file.with_extension("spot-orders-head");
    let saved = std::fs::read(&snapshot).unwrap();
    let head = std::fs::read(&commitment).unwrap();
    let pin = Digest::of(&saved);
    assert_eq!(rt.spot_history_pin, Some(pin));
    assert_eq!(head.as_slice(), pin.hex().as_bytes());

    assert_trade_conflict(read_once(books, change), change);
    assert!(matches!(
        books.sim.rt.capital_owner.as_ref().unwrap().history,
        independent_spot::Acquisition::Pending
    ));
    assert_eq!(books.sim.rt.spot_history_pin, Some(pin));
    assert_eq!(std::fs::read(snapshot).unwrap(), saved);
    assert_eq!(std::fs::read(commitment).unwrap(), head);
}

#[test]
fn rc4_native_arrays_counted_trade_conflicts_revoke_a_fresh_cut_before_admission() {
    for change in CHANGED_TRADES {
        let mut books = Books::unresolved();
        let before = books.sim.rt.core().semantic_digest();
        native_scan(&mut books, Variant::Consistent).unwrap();
        // The first counted read must already agree with the ordinary scan.
        reject_counted_trade_change(&mut books, change);
        // A matching counted publication must retain the ordinary terminal facts.
        let retained = read_once(&mut books, Cut::Complete).unwrap();
        let rt = &books.sim.rt;
        assert!(matches!(
            &rt.capital_owner.as_ref().unwrap().history,
            independent_spot::Acquisition::Verified(current) if **current == retained
        ));
        reject_counted_trade_change(&mut books, change);
        assert_fresh(&books, &retained);
        assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
        assert_pending(&mut books, before);
    }
}

#[test]
fn rc4_native_arrays_keep_known_order_ids_across_failed_refresh() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    native_scan(&mut books, Variant::Consistent).unwrap();
    assert!(native_scan(&mut books, Variant::OmittedOpen).is_err());
    assert!(native_scan(&mut books, Variant::ReplacedBid).is_err());
    assert_pending(&mut books, before);
    native_scan(&mut books, Variant::Consistent).unwrap();
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_reject_changed_order_creation_time() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    native_scan(&mut books, Variant::Consistent).unwrap();
    // An intervening observation without "time" cannot erase a known value.
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    assert!(native_scan(&mut books, Variant::ChangedCreationTime).is_err());
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_cannot_replace_a_counted_anonymous_bid() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    assert!(native_scan(&mut books, Variant::ReplacedBid).is_err());
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_prevent_counted_refresh_from_dropping_a_known_bid() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    // 702/703 is consistent when independently observed as the first scan.
    native_scan(&mut books, Variant::ReplacedBid).unwrap();
    assert!(read_once(&mut books, Cut::Complete).is_err());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_accept_reordering_but_reject_open_bid_drift_at_equal_wallets() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    // The two unfiltered lists contain 701/702 and 702/701 respectively.
    native_scan(&mut books, Variant::Consistent).unwrap();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    let rt = &books.sim.rt;
    let snapshot = rt.config.status_file.with_extension("spot-orders.json");
    let commitment = rt.config.stop_file.with_extension("spot-orders-head");
    let saved = std::fs::read(&snapshot).unwrap();
    let head = std::fs::read(&commitment).unwrap();
    let pin = Digest::of(&saved);
    assert_eq!(rt.spot_history_pin, Some(pin));
    assert_eq!(head.as_slice(), pin.hex().as_bytes());

    // Only the second open list changes. Both history views and wallets agree.
    assert!(native_scan(&mut books, Variant::OpenBidDrift).is_err());
    assert_eq!(books.sim.rt.spot_history_pin, Some(pin));
    assert_eq!(std::fs::read(snapshot).unwrap(), saved);
    assert_eq!(std::fs::read(commitment).unwrap(), head);
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_reject_recent_disagreement_without_replacing_the_store() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    native_scan(&mut books, Variant::Consistent).unwrap();
    let path = books
        .sim
        .rt
        .config
        .status_file
        .with_extension("spot-orders.json");
    for variant in [
        Variant::RecentExtraOrder,
        Variant::RecentExtraTrade,
        Variant::RecentChangedFee,
        Variant::ConflictingSide,
    ] {
        let retained = read_once(&mut books, Cut::Complete).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let pin = books.sim.rt.spot_history_pin;
        assert!(native_scan(&mut books, variant).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        assert_eq!(books.sim.rt.spot_history_pin, pin);
        assert_fresh(&books, &retained);
        assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
        assert_pending(&mut books, before);
    }
    native_scan(&mut books, Variant::Consistent).unwrap();
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_reject_repeated_order_on_page_two_and_revoke_counted_cut() {
    let mut books = Books::unresolved();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    let before = books.sim.rt.core().semantic_digest();
    assert!(native_scan(&mut books, Variant::RepeatOrder).is_err());
    assert_eq!(books.sim.rt.core().semantic_digest(), before);
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_native_arrays_require_the_last_trade_on_page_two_without_granting_authority() {
    let mut books = Books::unresolved();
    for id in (1000..=3000).step_by(2) {
        let mut fill = accepted_venue_report(&mut books.sim, &books.bids[0]);
        fill.kind = VenueReportKind::PartiallyFilled;
        fill.venue_order_id = "701".into();
        fill.native_trade_id = Some(id.to_string());
        fill.qty = Qty::parse("0.00001").unwrap();
        fill.fee = cash("0.000001");
        report(&mut books.sim, fill);
    }
    let before = books.sim.rt.core().semantic_digest();
    for tail in [
        Tail::OmittedOrigin,
        Tail::ChangedFirst,
        Tail::Complete,
        Tail::Repeated,
        Tail::Missing,
    ] {
        let scan = native_scan(&mut books, Variant::PagedTrades(tail));
        if matches!(tail, Tail::Complete) {
            let record = scan.unwrap();
            let btc = record.get("symbols").unwrap().get("BTCUSDT").unwrap();
            let pages = btc.get("myTrades").unwrap().as_array().unwrap();
            assert_eq!(pages.len(), 2);
            let first = pages[0].as_array().unwrap();
            assert_eq!(first.len(), 1000);
            assert_eq!(first[999].int_field("id"), Ok(2998));
            assert_eq!(pages[1], Json::array(vec![btc_trade(3000, books.bids_ms)]));
        } else {
            assert!(scan.is_err(), "accepted {tail:?} trade tail");
            if matches!(tail, Tail::ChangedFirst | Tail::OmittedOrigin) {
                assert!(books.sim.rt.spot_history_pin.is_none());
            }
        }
        let rt = &books.sim.rt;
        assert!(matches!(
            rt.capital_owner.as_ref().unwrap().history,
            independent_spot::Acquisition::Pending
        ));
        assert_eq!(rt.core().semantic_digest(), before);
        assert_eq!(books.peer.send_calls(), 3);
        books.assert_receipts(None);
    }
}

#[test]
fn rc4_native_arrays_revoke_the_parked_sale() {
    // The reader cannot explain an additional in-flight local order.
    check_parked_refresh(|books| assert!(native_scan(books, Variant::Consistent).is_err()));
}

#[test]
fn rc4_native_arrays_reconcile_but_never_replace_coverage() {
    let mut books = Books::unresolved();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    let before = books.sim.rt.core().semantic_digest();
    let record = native_scan(&mut books, Variant::Consistent).unwrap();
    assert_eq!(record.int_field("uid"), Ok(7819));
    let pages = record.get("symbols").unwrap().get("ETHUSDT").unwrap();
    for key in ["allOrders", "myTrades"] {
        let [page] = pages.get(key).unwrap().as_array().unwrap().as_slice() else {
            panic!("one page")
        };
        assert_eq!(page.as_array().unwrap().len(), 1);
    }
    assert_eq!(books.sim.rt.core().semantic_digest(), before);
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_native_arrays_reject_conflicting_trade_id_before_first_pin() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    // Both responses name trade 800. An explicit alias must agree with it.
    assert!(native_scan(&mut books, Variant::TradeId(801)).is_err());
    assert!(books.sim.rt.spot_history_pin.is_none());
    assert_pending(&mut books, before);
    native_scan(&mut books, Variant::TradeId(800)).unwrap();
    assert!(books.sim.rt.spot_history_pin.is_some());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_require_matching_cumulative_qty_on_first_scan() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    // Both windows agree. No earlier terminal fingerprint can reject the row.
    assert!(books.sim.rt.spot_history_pin.is_none());
    assert!(native_scan(&mut books, Variant::CumulativeQty("0")).is_err());
    assert!(books.sim.rt.spot_history_pin.is_none());
    assert_pending(&mut books, before);
    native_scan(&mut books, Variant::CumulativeQty("0.1000")).unwrap();
    assert!(books.sim.rt.spot_history_pin.is_some());
    assert_pending(&mut books, before);
}

#[test]
fn rc4_native_arrays_reject_omissions_and_fee_conflicts_at_equal_wallets() {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    for variant in [
        Variant::OmittedOrder,
        Variant::OmittedTrade,
        Variant::OmittedBoth,
        Variant::OmittedOpen,
        Variant::Fee,
        Variant::ForeignTrade,
    ] {
        assert!(native_scan(&mut books, variant).is_err());
        assert_eq!(books.sim.rt.core().semantic_digest(), before);
        assert_unwritten(&mut books);
    }
}

fn serve_arrays(
    listener: &TcpListener,
    recorded: &ProbeVenue,
    purchase_ms: i64,
    bids_ms: i64,
    variant: Variant,
) -> usize {
    let tls = loopback_tls();
    let mut first = Some(verified_get(listener, &tls, "/api/v3/account", None));
    let PeerInventory {
        wallet,
        mut orders,
        purchase,
    } = PeerInventory::read(recorded, purchase_ms, bids_ms);
    let mut account = Json::object()
        .set("uid", Json::int(7819))
        .set("accountType", Json::str("SPOT"))
        .set("updateTime", wallet.get("updateTime").unwrap().clone())
        .set("balances", wallet.get("balances").unwrap().clone());
    orders.reverse();
    let mut bids: Vec<_> = orders
        .into_iter()
        .map(|order| {
            order
                .set("time", Json::int(bids_ms))
                .set("cummulativeQuoteQty", Json::str("0"))
        })
        .collect();
    if matches!(variant, Variant::ReplacedBid) {
        // Both indexes agree on 702/703. No terminal entry explains the
        // absence of 701 from allOrders. Preserve ascending pagination.
        bids[0] = bids[0].clone().set("orderId", Json::int(703));
        bids.swap(0, 1);
    }
    if matches!(variant, Variant::ChangedCreationTime) {
        // Still a valid interval within this scan, with the same update.
        bids[0] = bids[0].clone().set("time", Json::int(bids_ms - 1));
    }
    if matches!(variant, Variant::PagedTrades(_)) {
        bids[0] = bids[0]
            .clone()
            .set("status", Json::str("PARTIALLY_FILLED"))
            .set("executedQty", Json::str("0.01001"))
            .set("cummulativeQuoteQty", Json::str("1.001"));
        account = account.set(
            "balances",
            Json::parse(
                r#"[{"asset":"USDT","free":"9969.988999","locked":"18.999"},
                    {"asset":"BTC","free":"0.01001","locked":"0"},
                    {"asset":"ETH","free":"0.1","locked":"0"}]"#,
            )
            .unwrap(),
        );
    }
    let mut open = bids.clone();
    if matches!(variant, Variant::OmittedOpen) {
        open.pop();
    }
    let filled = Json::object()
        .set("symbol", Json::str("ETHUSDT"))
        .set("orderId", Json::int(700))
        .set("side", Json::str("BUY"))
        .set("type", Json::str("LIMIT"))
        .set("timeInForce", Json::str("GTC"))
        .set("orderListId", Json::int(-1))
        .set("price", purchase.get("price").unwrap().clone())
        .set("origQty", purchase.get("qty").unwrap().clone())
        .set("executedQty", purchase.get("qty").unwrap().clone())
        .set(
            "cummulativeQuoteQty",
            purchase.get("quoteQty").unwrap().clone(),
        )
        .set("status", Json::str("FILLED"))
        .set(
            "time",
            Json::int(purchase_ms - i64::from(matches!(variant, Variant::TerminalCreationTime))),
        )
        .set("updateTime", Json::int(purchase_ms));
    let filled = match variant {
        Variant::CumulativeQty(value) => filled.set("cumQty", Json::str(value)),
        _ => filled,
    };
    let orders = if matches!(variant, Variant::OmittedOrder | Variant::OmittedBoth) {
        vec![]
    } else {
        vec![filled]
    };
    let trades = match variant {
        Variant::TerminalMakerFlag => {
            let maker = purchase.bool_field("isMaker").unwrap_or(false);
            vec![purchase.set("isMaker", Json::Bool(!maker))]
        }
        Variant::OmittedTrade | Variant::OmittedBoth => vec![],
        Variant::ForeignTrade => vec![purchase.set("uid", Json::int(7820))],
        Variant::Fee => vec![purchase.set("commission", Json::str("0.02"))],
        Variant::ConflictingSide => vec![purchase.set("side", Json::str("SELL"))],
        Variant::TradeId(id) => vec![purchase.set("tradeId", Json::int(id))],
        _ => vec![purchase],
    };
    let gets = std::cell::Cell::new(0);
    let reply = |mut stream: StreamOwned<ServerConnection, TcpStream>, row: Json| {
        let body = row.canonical_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        stream.flush().unwrap();
        gets.set(gets.get() + 1);
    };
    let mut send = |path: &str, page: Option<(&str, &str)>, row: Json| {
        let stream = first
            .take()
            .unwrap_or_else(|| verified_get(listener, &tls, path, page));
        reply(stream, row);
    };
    let recent = |path: &str, symbol: &str, rows: Vec<Json>| {
        let (wire, route, params) = signed_get(listener, &tls, accept(listener), KEY);
        assert_eq!(route, path);
        assert_eq!(
            params,
            BTreeMap::from([
                ("symbol".into(), symbol.to_owned()),
                ("limit".into(), "1000".into())
            ])
        );
        reply(wire, Json::array(rows));
    };
    send("/api/v3/account", None, account.clone());
    send("/api/v3/openOrders", None, Json::array(open.clone()));
    let btc = Some(("BTCUSDT", "0"));
    let eth = Some(("ETHUSDT", "0"));
    if matches!(variant, Variant::RepeatOrder) {
        let canceled = bids[0].clone().set("status", Json::str("CANCELED"));
        let page: Vec<_> = (0..1000)
            .map(|i| canceled.clone().set("orderId", Json::int(1001 + 2 * i)))
            .collect();
        let repeated = page.last().unwrap().clone();
        send("/api/v3/allOrders", btc, Json::array(page));
        send(
            "/api/v3/allOrders",
            Some(("BTCUSDT", "3000")),
            Json::array(vec![repeated]),
        );
        return gets.get();
    }
    send("/api/v3/allOrders", btc, Json::array(bids.clone()));
    if let Variant::PagedTrades(tail) = variant {
        let page = (0..1000)
            .map(|i| btc_trade(1000 + 2 * i, bids_ms))
            .collect();
        send("/api/v3/myTrades", btc, Json::array(page));
        let rows = match tail {
            Tail::Complete | Tail::ChangedFirst => vec![btc_trade(3000, bids_ms)],
            Tail::Repeated => vec![btc_trade(2998, bids_ms)],
            Tail::Missing | Tail::OmittedOrigin => vec![],
        };
        send(
            "/api/v3/myTrades",
            Some(("BTCUSDT", "2999")),
            Json::array(rows),
        );
        if matches!(tail, Tail::Repeated) {
            return gets.get();
        }
    } else {
        send("/api/v3/myTrades", btc, Json::array(vec![]));
    }
    send("/api/v3/allOrders", eth, Json::array(orders.clone()));
    send("/api/v3/myTrades", eth, Json::array(trades.clone()));
    if matches!(variant, Variant::RecentExtraOrder) {
        // A canceled, unfilled order changes neither balances nor open locks.
        bids.push(
            bids[0]
                .clone()
                .set("orderId", Json::int(703))
                .set("status", Json::str("CANCELED")),
        );
        recent("/api/v3/allOrders", "BTCUSDT", bids);
        return gets.get();
    }
    recent("/api/v3/allOrders", "BTCUSDT", bids);
    if matches!(variant, Variant::RecentExtraTrade) {
        recent(
            "/api/v3/myTrades",
            "BTCUSDT",
            vec![btc_trade(3000, bids_ms)],
        );
        return gets.get();
    }
    let latest = match variant {
        Variant::PagedTrades(tail) => {
            // Retain the original missing-tail control: both reads omit 3000,
            // so the local fill and cumulative checks still have to catch it.
            let last = if matches!(tail, Tail::Missing | Tail::OmittedOrigin) {
                2998
            } else {
                3000
            };
            (last - 1998..=last)
                .step_by(2)
                .map(|id| btc_trade(id, bids_ms))
                .collect()
        }
        _ => vec![],
    };
    recent("/api/v3/myTrades", "BTCUSDT", latest);
    if let Variant::PagedTrades(tail) = variant {
        // At exactly a full page, read the origin alone. With 1,001
        // records, also include the overlap at ID 1002.
        let exact = matches!(tail, Tail::Missing | Tail::OmittedOrigin);
        let (wire, route, params) = signed_get(listener, &tls, accept(listener), KEY);
        assert_eq!(route, "/api/v3/myTrades");
        assert_eq!(
            params,
            BTreeMap::from([
                ("symbol".into(), "BTCUSDT".into()),
                ("fromId".into(), "0".into()),
                ("limit".into(), if exact { "1" } else { "2" }.into()),
            ])
        );
        let mut oldest = btc_trade(1000, bids_ms);
        if matches!(tail, Tail::ChangedFirst) {
            oldest = oldest.set("commission", Json::str("0.000002"));
        }
        let rows = match tail {
            Tail::OmittedOrigin => vec![btc_trade(998, bids_ms)],
            Tail::Missing => vec![oldest],
            _ => vec![oldest, btc_trade(1002, bids_ms)],
        };
        reply(wire, Json::array(rows));
        if matches!(tail, Tail::ChangedFirst | Tail::OmittedOrigin) {
            return gets.get();
        }
    }
    recent("/api/v3/allOrders", "ETHUSDT", orders);
    if matches!(variant, Variant::RecentChangedFee) {
        let changed = trades[0].clone().set("commission", Json::str("0.02"));
        recent("/api/v3/myTrades", "ETHUSDT", vec![changed]);
        return gets.get();
    }
    recent("/api/v3/myTrades", "ETHUSDT", trades);
    // Open orders have no defined row order. Reverse even the clean response.
    open.reverse();
    if matches!(variant, Variant::OpenBidDrift) {
        assert_eq!(open[0].int_field("orderId"), Ok(702));
        assert_eq!(open[1].int_field("orderId"), Ok(701));
        open[1] = open[1].clone().set("orderId", Json::int(703));
    }
    send("/api/v3/openOrders", None, Json::array(open));
    send("/api/v3/account", None, account);
    gets.get()
}

#[path = "cold_history.rs"]
mod cold_history;
