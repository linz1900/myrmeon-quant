//! A and B have both written. The peer reports two open bids without a
//! trustworthy mapping to the two local attempts. C owns the only ETH lot.
use super::*;
use crate::service::independent_spot;
use myrmeon_core::core::{IndependentSpotEvidence, SpotInventoryPage, SpotInventoryScan};

#[path = "isolation/history.rs"]
mod history;
#[path = "isolation/identical_bids.rs"]
mod identical_bids;
#[path = "isolation/lost_orders.rs"]
mod lost_orders;
#[path = "isolation/small_bids.rs"]
mod small_bids;
#[path = "isolation/restart_generation.rs"]
mod restart_generation;

fn cash(value: &str) -> Cash {
    Cash::parse(value).unwrap()
}

struct Books {
    sim: Sim,
    barrier: Arc<BoundaryBarrier>,
    peer: Arc<ProbeVenue>,
    rx: mpsc::Receiver<GatewayEvent>,
    seed: ApprovedOrderRef,
    bids: [ApprovedOrderRef; 2],
    purchase_ms: i64,
    bids_ms: i64,
}

impl Books {
    fn unresolved() -> Self {
        // The two ambiguous native bids could both be additional orders.
        Self::with_limits(5, cash("50.05"))
    }

    fn with_limits(max_open_orders: usize, max_flight: Cash) -> Self {
        let (mut sim, barrier, peer, rx, seed) =
            funded_books_with_limits(max_open_orders, max_flight);
        assert_eq!(
            sim.rt.core().config().limits.max_open_orders,
            max_open_orders
        );
        assert_eq!(
            sim.rt.core().config().limits.max_in_flight_notional,
            max_flight
        );
        let purchase_ms = jsonutil::now_ns() / 1_000_000;
        let a = submit(&mut sim, "A", 1, Side::Buy);
        handoff(&mut sim, &rx, &a);
        let b = submit(&mut sim, "B", 2, Side::Buy);
        handoff(&mut sim, &rx, &b);
        let bids_ms = jsonutil::now_ns() / 1_000_000;
        assert_ne!(a.client_order_id, b.client_order_id);
        for bid in [&a, &b] {
            let mut lost = accepted_venue_report(&mut sim, bid);
            lost.kind = VenueReportKind::Unknown;
            lost.venue_order_id.clear();
            report(&mut sim, lost);
        }
        let books = Self {
            sim,
            barrier,
            peer,
            rx,
            seed,
            bids: [a, b],
            purchase_ms,
            bids_ms,
        };
        books.assert_receipts(None);
        books.assert_reservations(false);
        books
    }

    fn assert_receipts(&self, sale: Option<&ApprovedOrderRef>) {
        let mut expected = vec![&self.seed, &self.bids[0], &self.bids[1]];
        expected.extend(sale);
        let ids: Vec<_> = expected.iter().map(|o| o.logical_order_id.hex()).collect();
        assert_eq!(self.peer.write_ids(), ids);
        assert_eq!(self.peer.first_bytes(), expected.len());
        assert_eq!(
            self.sim.rt.gateway.send_started_count(),
            expected.len() as u64
        );
        assert_eq!(self.peer.cancel_first_bytes(), 0);
        let recorded = self.peer.writes.lock().unwrap();
        for (message, order) in recorded.iter().zip(expected) {
            assert_eq!(
                message.str_field("client_order_id"),
                Ok(order.client_order_id.as_str())
            );
            assert_eq!(
                message.str_field("instrument"),
                Ok(order.instrument.as_str())
            );
            assert_eq!(message.str_field("side"), Ok(order.side.as_str()));
            assert_eq!(message.str_field("price"), Ok("100"));
            assert_eq!(message.str_field("qty"), Ok("0.1"));
        }
    }

    fn assert_reservations(&self, selling: bool) {
        let core = self.sim.rt.core();
        let usdt = AssetId::new("USDT").unwrap();
        let eth = AssetId::new("ETH").unwrap();
        let btc = AssetId::new("BTC").unwrap();
        assert!(core.capital_domain_uncertain());
        assert_eq!(core.ledger().total(&usdt).unwrap(), cash("9989.99"));
        assert_eq!(
            core.ledger().allocated_reserved(&usdt).unwrap(),
            cash("20.02")
        );
        let after_local = core
            .ledger()
            .total(&usdt)
            .unwrap()
            .checked_sub(core.ledger().allocated_reserved(&usdt).unwrap())
            .unwrap();
        assert_eq!(after_local, cash("9969.97"));
        // No assignment. Cover two additional anonymous 10 USDT principals
        // and their fees, with their own backing outside the local books.
        let outside = cash("20.02");
        assert!(core.ledger().available_unallocated(&usdt).unwrap() >= outside);
        assert_eq!(after_local.checked_sub(outside).unwrap(), cash("9949.95"));
        assert_eq!(core.ledger().total(&btc).unwrap(), Cash::ZERO);
        assert_eq!(core.ledger().total(&eth).unwrap(), cash("0.1"));
        // Mark the only filled position at the fixture's observed 100 USDT.
        let marked = self.seed.price.mul_qty_ceil(self.seed.qty).unwrap();
        let equity = core
            .ledger()
            .total(&usdt)
            .unwrap()
            .checked_add(marked)
            .unwrap();
        assert_eq!(equity, cash("9999.99"));
        for order in [&self.seed, &self.bids[0], &self.bids[1]] {
            let strategy = &order.strategy_instance;
            let owner = core.capital().order_owner(&order.logical_order_id).unwrap();
            let contract = core.capital().confirmed_contract(strategy).unwrap();
            assert_eq!(&owner.strategy, strategy);
            assert_eq!(owner.allocation_id, contract.allocation_id);
            assert_eq!(owner.contract_id, contract.contract_id);
            assert_eq!(owner.generation, contract.generation);
            let book = core.ledger().strategy(strategy).unwrap();
            let quote = book.assets.balance(&usdt);
            assert_eq!(quote.free, cash("19.99"));
            assert_eq!(quote.settlement_due, Cash::ZERO);
            let live = core.order(&order.logical_order_id).unwrap();
            if order == &self.seed {
                assert_eq!(live.state.as_str(), "FILLED");
                assert_eq!(quote.reserved, Cash::ZERO);
                assert_eq!(quote.free.checked_add(marked).unwrap(), cash("29.99"));
                let owned = book.assets.balance(&eth);
                assert_eq!(owned.total().unwrap(), cash("0.1"));
                assert_eq!(
                    owned.reserved,
                    if selling { cash("0.1") } else { Cash::ZERO }
                );
                let [lot] = book.lots.as_slice() else {
                    panic!("C must have one ETH purchase")
                };
                assert_eq!(lot.asset, eth);
                assert_eq!(lot.qty, cash("0.1"));
                assert_eq!(lot.cost, cash("10"));
                assert_eq!(lot.open_entry_fee().unwrap(), cash("0.01"));
                assert_eq!(book.fees_paid, cash("0.01"));
            } else {
                assert!(live.handed_off);
                assert_eq!(live.state.as_str(), "UNKNOWN");
                assert!(live.venue_order_id.is_none());
                assert!(live.fills.is_empty());
                assert_eq!(live.reserved_cash, cash("10.01"));
                assert_eq!(quote.reserved, cash("10.01"));
                assert_eq!(book.assets.total(&eth).unwrap(), Cash::ZERO);
            }
        }
    }
}

#[derive(Clone)]
struct VenueCut {
    scan: SpotInventoryScan,
    history: Vec<Json>,
    head: Digest,
    mono: MonoTime,
}

// The peer uses only wire terms and fixture times. It omits the submissions'
// local order IDs and client aliases from both anonymous native bids.
struct PeerInventory {
    wallet: Json,
    orders: Vec<Json>,
    purchase: Json,
}

impl PeerInventory {
    fn read(peer: &ProbeVenue, purchase_ms: i64, bids_ms: i64) -> Self {
        let at = jsonutil::now_ns() / 1_000_000;
        let recorded = peer.writes.lock().unwrap();
        let [seed, first, second] = recorded.as_slice() else {
            panic!("expected one settled purchase and two BTC submissions");
        };
        let bid = |wire: &Json, native| {
            let terms = wire.get(NativeOrder::FIELD).unwrap();
            Json::object()
                .set("symbol", Json::str(wire.str_field("instrument").unwrap()))
                .set("orderId", Json::int(native))
                .set("side", Json::str(wire.str_field("side").unwrap()))
                .set("price", Json::str(wire.str_field("price").unwrap()))
                .set("origQty", Json::str(wire.str_field("qty").unwrap()))
                .set("executedQty", Json::str("0"))
                .set("type", Json::str(terms.str_field("order_type").unwrap()))
                .set(
                    "timeInForce",
                    Json::str(terms.str_field("time_in_force").unwrap()),
                )
                .set("status", Json::str("NEW"))
                .set("orderListId", Json::int(-1))
                .set("updateTime", Json::int(bids_ms))
        };
        let orders = vec![bid(second, 702), bid(first, 701)];
        assert_eq!(orders[0].clone().set("orderId", Json::int(701)), orders[1]);
        let wallet = Json::parse(
            r#"{"uid":7819,"accountType":"SPOT","openOrdersComplete":true,
            "nextCursor":null,"makerCommission":10,"takerCommission":10,
            "balances":[{"asset":"USDT","free":"9969.99","locked":"20"},
                        {"asset":"BTC","free":"0","locked":"0"},
                        {"asset":"ETH","free":"0.1","locked":"0"}]}"#,
        )
        .unwrap()
        .set("openOrderCount", Json::int(orders.len() as i64))
        .set("updateTime", Json::int(at));
        let purchase = Json::object()
            .set("symbol", Json::str(seed.str_field("instrument").unwrap()))
            .set("id", Json::int(800))
            .set("orderId", Json::int(700))
            .set("price", Json::str(seed.str_field("price").unwrap()))
            .set("qty", Json::str(seed.str_field("qty").unwrap()))
            .set("quoteQty", Json::str("10"))
            .set("commission", Json::str("0.01"))
            .set("commissionAsset", Json::str("USDT"))
            .set("isBuyer", Json::Bool(seed.str_field("side") == Ok("BUY")))
            .set("time", Json::int(purchase_ms));
        Self {
            wallet,
            orders,
            purchase,
        }
    }
}

impl VenueCut {
    fn read(books: &Books) -> Self {
        let rt = &books.sim.rt;
        let mono = rt.authority.now();
        let PeerInventory {
            wallet,
            orders,
            purchase,
        } = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
        let at = wallet.int_field("updateTime").unwrap();
        let scan = SpotInventoryScan {
            account: myrmeon_core::ids::AccountId::new(&rt.config.account).unwrap(),
            venue: VenueId::new("binance").unwrap(),
            native_uid: 7819,
            after: Some(wallet.clone()),
            wallet,
            pages: vec![SpotInventoryPage {
                cursor: None,
                next_cursor: None,
                observed_ms: at,
                orders,
            }],
        };
        let history = |symbol: &str, trades| {
            Json::object()
                .set("symbol", Json::str(symbol))
                .set("fromId", Json::int(0))
                .set("limit", Json::int(1000))
                .set("observed_ms", Json::int(at))
                .set("trades", Json::array(trades))
        };
        Self {
            scan,
            history: vec![
                history("BTCUSDT", vec![]),
                history("ETHUSDT", vec![purchase]),
            ],
            head: rt.core().last_event_id().unwrap(),
            mono,
        }
    }

    fn with_wallet(mut self, wallet: Json) -> Self {
        self.scan.after = Some(wallet.clone());
        self.scan.wallet = wallet;
        self
    }

    fn changed_fee(&self) -> IndependentSpotEvidence {
        let wallet = self
            .scan
            .wallet
            .clone()
            .set("makerCommission", Json::int(100));
        self.clone().with_wallet(wallet).evidence().unwrap()
    }

    fn evidence(self) -> Result<IndependentSpotEvidence> {
        IndependentSpotEvidence::new(
            self.scan,
            self.history,
            independent_spot::fixture_binding(7819),
            self.head,
            self.mono,
        )
    }
}

fn try_admit(
    books: &mut Books,
    name: &str,
    slot: u32,
    side: Side,
    evidence: &IndependentSpotEvidence,
) -> Result<DecisionReceipt> {
    let rt = &mut books.sim.rt;
    let proposal = book_proposal(rt, name, slot, side);
    let sid = rt.worker_by_strategy[&proposal.strategy_instance];
    let generation = rt.core().auth_generation();
    let session =
        authenticated_session(&rt.config, sid, &proposal.strategy_instance, generation).unwrap();
    assert_eq!(proposal.auth_generation, generation);
    assert_eq!(
        rt.domains.route_authenticated(&session, &proposal).unwrap(),
        rt.risk_domain
    );
    independent_spot::submit(rt, sid, &proposal, Price::parse("100").unwrap(), evidence)
}

fn admit_c(books: &mut Books, evidence: &IndependentSpotEvidence) -> ApprovedOrderRef {
    let receipt = try_admit(books, "C", 6, Side::Sell, evidence).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let [sale]: [ApprovedOrderRef; 1] = receipt.order_refs.try_into().unwrap();
    assert_eq!(sale.strategy_instance.as_str(), "C");
    assert_eq!(sale.instrument.as_str(), "ETHUSDT");
    assert_eq!(sale.product, Product::Spot);
    assert_eq!(sale.side, Side::Sell);
    assert_eq!(sale.reserved_qty, Qty::parse("0.1").unwrap());
    assert_eq!(sale.reserved_cash, Cash::ZERO);
    assert_eq!(sale.reserved_fee, Cash::ZERO);
    assert_eq!(books.peer.send_calls(), 3);
    assert!(books.sim.rt.journal.durable_prefix() < books.sim.rt.core().seq());
    sale
}

fn approve_c(books: &mut Books, evidence: &IndependentSpotEvidence) -> ApprovedOrderRef {
    let sale = admit_c(books, evidence);
    settle_journal(&mut books.sim);
    let rt = &books.sim.rt;
    assert_eq!(rt.journal.durable_prefix(), rt.core().seq());
    let owner = rt
        .core()
        .capital()
        .order_owner(&sale.logical_order_id)
        .unwrap();
    assert_eq!(owner.strategy, sale.strategy_instance);
    assert_eq!(owner.contract_id, "continuous-C");
    assert_eq!(owner.generation, 1);
    books.assert_reservations(true);
    books.assert_receipts(None);
    sale
}

fn release_c(
    books: &mut Books,
    sale: &ApprovedOrderRef,
    evidence: &IndependentSpotEvidence,
) -> Result<()> {
    let rt = &mut books.sim.rt;
    let sid = rt.worker_by_strategy[&sale.strategy_instance];
    independent_spot::release(rt, sid, sale, evidence)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Boundary {
    Fresh,
    BtcFill,
    Expired,
    JournalFault,
    ConflictingFee,
}

#[test]
fn rc4_isolation_only_c_writes_under_two_ambiguous_btc_bids() {
    exercise_isolation(Boundary::Fresh);
}

#[test]
fn rc4_isolation_new_btc_fill_invalidates_the_sale_before_first_byte() {
    exercise_isolation(Boundary::BtcFill);
}

#[test]
fn rc4_isolation_proof_expires_before_first_byte_with_order_deadline_still_live() {
    exercise_isolation(Boundary::Expired);
}

#[test]
fn rc4_isolation_journal_conflict_before_first_byte_stops_the_parked_sale() {
    exercise_isolation(Boundary::JournalFault);
}

#[test]
fn rc4_isolation_conflicting_fee_before_first_byte_revokes_the_parked_sale() {
    exercise_isolation(Boundary::ConflictingFee);
}

fn exercise_isolation(boundary: Boundary) {
    let mut books = Books::unresolved();
    for (name, slot) in [("A", 3), ("B", 4)] {
        let proposal = decision(&mut books.sim, name, slot, Side::Buy);
        assert_eq!(
            proposal.disposition.code(),
            Some("CAPITAL_CONTRACT_AUTHORITY")
        );
        assert!(proposal.order_refs.is_empty());
    }
    books.assert_receipts(None);
    let cut = VenueCut::read(&books);
    let expires = cut.mono.ticks_ns + 1_000_000_000;
    let evidence = cut.clone().evidence().unwrap();
    assert_eq!(evidence.valid_until_mono_ns(), expires);
    let sale = approve_c(&mut books, &evidence);
    let barrier = books.barrier.clone();
    barrier.arm();
    let parked = Parked(&barrier);
    release_c(&mut books, &sale, &evidence).unwrap();
    assert!(barrier.wait_entered(1, TIMEOUT));
    assert_eq!(books.peer.send_calls(), 4);
    books.assert_receipts(None);
    let before = books.sim.rt.core().financial_revision();
    let parked_at = books.sim.rt.authority.now().ticks_ns;
    assert!(parked_at < expires);
    if boundary == Boundary::BtcFill {
        // This trade changes A's risk after enqueue, while B is still UNKNOWN.
        let mut fill = accepted_venue_report(&mut books.sim, &books.bids[0]);
        fill.kind = VenueReportKind::PartiallyFilled;
        fill.venue_order_id = "701".into();
        fill.native_trade_id = Some("801".into());
        fill.qty = Qty::parse("0.05").unwrap();
        fill.fee = cash("0.005");
        report(&mut books.sim, fill);
        let core = books.sim.rt.core();
        assert!(core.financial_revision() > before);
        let a = core.order(&books.bids[0].logical_order_id).unwrap();
        assert_eq!(a.state.as_str(), "PARTIALLY_FILLED");
        assert_eq!(a.reserved_cash, cash("5.005"));
    } else if boundary == Boundary::Expired {
        // Wait for the real monotonic validity interval while the recording
        // peer is parked. The 60-second order deadline must still be live.
        std::thread::sleep(Duration::from_nanos(
            (expires - parked_at) as u64 + 1_000_000,
        ));
        assert_eq!(books.sim.rt.core().financial_revision(), before);
    } else if boundary == Boundary::JournalFault {
        handle_journal_error(&mut books.sim.rt, "CONFLICT");
        assert_eq!(journal_admission_denial(&books.sim.rt, 1), Some("CONFLICT"));
        assert_eq!(books.sim.rt.core().financial_revision(), before);
    } else if boundary == Boundary::ConflictingFee {
        assert!(release_c(&mut books, &sale, &cut.changed_fee()).is_err());
        assert_eq!(books.peer.send_calls(), 4);
        assert_eq!(books.sim.rt.core().financial_revision(), before);
    }
    let now = books.sim.rt.authority.now().ticks_ns;
    assert_eq!(now >= expires, boundary == Boundary::Expired);
    assert!(now < sale.deadline_mono_ns);
    assert!(books
        .sim
        .rt
        .gateway
        .capital_lease_active(&sale.strategy_instance));
    assert!(protection::final_write_ready(&books.sim.rt, &sale, now));
    let core = books.sim.rt.core();
    assert_eq!(core.auth_generation(), sale.auth_generation);
    assert!(core.capital_domain_uncertain());
    let b = core.order(&books.bids[1].logical_order_id).unwrap();
    assert_eq!(b.state.as_str(), "UNKNOWN");
    assert_eq!(b.reserved_cash, cash("10.01"));
    assert_eq!(
        core.order(&sale.logical_order_id).unwrap().reserved_qty,
        cash("0.1")
    );
    drop(parked);

    if boundary != Boundary::Fresh {
        let facts = collect_facts(&books.rx, TIMEOUT, |f| !f.is_empty());
        assert_eq!(facts.len(), 1);
        let fact = &facts[0];
        assert_eq!(fact.logical_order_id, sale.logical_order_id);
        assert_eq!(fact.kind, TransportKind::ProvenNotSent);
        assert_eq!(
            fact.wire_digest,
            NotSentReason::RiskRestricted.wire_digest()
        );
        if boundary == Boundary::JournalFault {
            // Route the real transport decision, but a faulted Journal cannot
            // acknowledge the resulting events.
            let rt = &mut books.sim.rt;
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            rt.domains
                .route_transport_fact(fact, &logical, &mono)
                .unwrap();
            flush_core_events(rt);
            assert!(rt.journal_blocked);
            assert_eq!(rt.journal_integrity_fault, Some("CONFLICT"));
            assert!(rt.journal.durable_prefix() < rt.core().seq());
        } else {
            route_fact(&mut books.sim, fact);
        }
        books.assert_receipts(None);
        assert_eq!(books.peer.send_calls(), 4);
        let core = books.sim.rt.core();
        assert_eq!(
            core.order(&sale.logical_order_id).unwrap().reserved_qty,
            Cash::ZERO
        );
        let quote = AssetId::new("USDT").unwrap();
        let holds = if boundary == Boundary::BtcFill {
            "15.015"
        } else {
            "20.02"
        };
        assert_eq!(
            core.ledger().allocated_reserved(&quote).unwrap(),
            cash(holds)
        );
    } else {
        handoff(&mut books.sim, &books.rx, &sale);
        books.assert_receipts(Some(&sale));
        books.assert_reservations(true);
        assert!(
            books
                .sim
                .rt
                .core()
                .order(&sale.logical_order_id)
                .unwrap()
                .handed_off
        );
    }
    assert!(books.sim.rt.core().capital_domain_uncertain());
    if boundary != Boundary::JournalFault {
        assert_eq!(
            books.sim.rt.journal.durable_prefix(),
            books.sim.rt.core().seq()
        );
    }
}

#[test]
fn rc4_isolation_journal_conflict_after_durability_prevents_release() {
    let mut books = Books::unresolved();
    let proof = VenueCut::read(&books).evidence().unwrap();
    let sale = approve_c(&mut books, &proof);
    handle_journal_error(&mut books.sim.rt, "CONFLICT");
    assert_eq!(journal_admission_denial(&books.sim.rt, 1), Some("CONFLICT"));
    assert_eq!(
        books.sim.rt.journal.durable_prefix(),
        books.sim.rt.core().seq()
    );
    assert!(release_c(&mut books, &sale, &proof).is_err());
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
    books.assert_reservations(true);
}

#[test]
fn rc4_isolation_requires_the_c_reservation_to_be_durable_before_release() {
    let mut books = Books::unresolved();
    let proof = VenueCut::read(&books).evidence().unwrap();
    let sale = admit_c(&mut books, &proof);
    assert!(release_c(&mut books, &sale, &proof).is_err());
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
    settle_journal(&mut books.sim);
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
    assert!(books.sim.rt.core().capital_domain_uncertain());
    release_c(&mut books, &sale, &proof).unwrap();
    handoff(&mut books.sim, &books.rx, &sale);
    books.assert_receipts(Some(&sale));
}

#[test]
fn rc4_isolation_conflicting_fee_before_ack_prevents_reusing_the_original_proof() {
    let mut books = Books::unresolved();
    let cut = VenueCut::read(&books);
    let proof = cut.clone().evidence().unwrap();
    let sale = admit_c(&mut books, &proof);
    assert!(release_c(&mut books, &sale, &cut.changed_fee()).is_err());
    settle_journal(&mut books.sim);
    assert!(release_c(&mut books, &sale, &proof).is_err());
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
}

fn expect_denied(books: &mut Books, cut: VenueCut, name: &str, slot: u32, side: Side) {
    let result = cut
        .evidence()
        .and_then(|proof| try_admit(books, name, slot, side, &proof));
    if let Ok(receipt) = result {
        assert!(receipt.disposition.code().is_some(), "{receipt:?}");
        assert!(receipt.order_refs.is_empty());
    }
    settle_journal(&mut books.sim);
    assert_eq!(books.sim.rt.core().active_orders().count(), 2);
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
    books.assert_reservations(false);
}

#[test]
fn rc4_isolation_btc_candidates_cannot_use_the_sale_authority() {
    let mut books = Books::unresolved();
    for (name, slot) in [("A", 3), ("B", 4)] {
        let cut = VenueCut::read(&books);
        expect_denied(&mut books, cut, name, slot, Side::Buy);
    }
}

#[test]
fn rc4_isolation_four_slots_leave_no_room_for_c_if_both_native_bids_are_additional() {
    let mut books = Books::with_limits(4, cash("50.05"));
    let cut = VenueCut::read(&books);
    expect_denied(&mut books, cut, "C", 6, Side::Sell);
}

#[test]
fn rc4_isolation_four_possible_bids_and_the_sale_exceed_49_99_in_flight() {
    let mut books = Books::with_limits(5, cash("49.99"));
    let cut = VenueCut::read(&books);
    expect_denied(&mut books, cut, "C", 6, Side::Sell);
}

#[test]
fn rc4_isolation_refuses_missing_history_wrong_uid_shared_inventory_and_stale_head() {
    let mut books = Books::unresolved();
    for index in 0..2 {
        let mut cut = VenueCut::read(&books);
        cut.history.remove(index);
        expect_denied(&mut books, cut, "C", 3 + index as u32, Side::Sell);
    }

    // Preserve the account name and bracket agreement but present another UID.
    let mut wrong = VenueCut::read(&books);
    wrong.scan.native_uid = 7820;
    let wallet = wrong.scan.wallet.clone().set("uid", Json::int(7820));
    expect_denied(&mut books, wrong.with_wallet(wallet), "C", 5, Side::Sell);

    let shared = VenueCut::read(&books);
    let balances = Json::parse(
        r#"[{"asset":"USDT","free":"9969.99","locked":"20"},
            {"asset":"BTC","free":"0","locked":"0"},
            {"asset":"ETH","free":"0.04","locked":"0.06"}]"#,
    )
    .unwrap();
    let wallet = shared.scan.wallet.clone().set("balances", balances);
    expect_denied(&mut books, shared.with_wallet(wallet), "C", 6, Side::Sell);

    // A normal refusal advances the durable head without changing the funds.
    let stale = VenueCut::read(&books);
    let denied = decision(&mut books.sim, "C", 7, Side::Sell);
    assert_eq!(
        denied.disposition.code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    assert_ne!(books.sim.rt.core().last_event_id(), Some(stale.head));
    expect_denied(&mut books, stale, "C", 8, Side::Sell);

    // Both symbols are present, but the ETH page omits C's known purchase.
    let mut incomplete = VenueCut::read(&books);
    incomplete.history[1] = incomplete.history[1]
        .clone()
        .set("trades", Json::array(vec![]));
    expect_denied(&mut books, incomplete, "C", 9, Side::Sell);
}

#[test]
fn rc4_isolation_symbol_local_alias_never_proves_the_other_purchase() {
    let mut books = Books::unresolved();
    // BTC bid 701 exists. It cannot stand in for ETH purchase 700 even
    // when the account, lot, cash and fee agree with C's known fill.
    let mut wrong = VenueCut::read(&books);
    let page = &mut wrong.history[1];
    let trade = page.get("trades").unwrap().as_array().unwrap()[0].clone();
    assert_eq!(trade.int_field("orderId"), Ok(700));
    *page = page.clone().set("trades", Json::array(vec![trade.set("orderId", Json::int(701))]));
    expect_denied(&mut books, wrong, "C", 5, Side::Sell);

    // A genuine numeric collision in a different symbol is harmless.
    // Keep both external BTC holds and both local attempts unassigned.
    let mut cut = VenueCut::read(&books);
    let bid = &mut cut.scan.pages[0].orders[1];
    assert_eq!(bid.str_field("symbol"), Ok("BTCUSDT"));
    *bid = bid.clone().set("orderId", Json::int(700));
    let proof = cut.evidence().unwrap();
    let sale = approve_c(&mut books, &proof);
    release_c(&mut books, &sale, &proof).unwrap();
    handoff(&mut books.sim, &books.rx, &sale);
    books.assert_receipts(Some(&sale));
    books.assert_reservations(true);
    assert!(books.sim.rt.core().capital_domain_uncertain());
}

#[test]
fn rc4_isolation_fee_change_after_approval_blocks_release() {
    let mut books = Books::unresolved();
    let cut = VenueCut::read(&books);
    let proof = cut.clone().evidence().unwrap();
    let sale = approve_c(&mut books, &proof);
    let changed = cut.changed_fee();
    assert!(release_c(&mut books, &sale, &changed).is_err());
    assert!(release_c(&mut books, &sale, &proof).is_err());
    settle_journal(&mut books.sim);
    books.assert_receipts(None);
    assert_eq!(books.peer.send_calls(), 3);
    let core = books.sim.rt.core();
    assert!(core.capital_domain_uncertain());
    for bid in &books.bids {
        let entry = core.order(&bid.logical_order_id).unwrap();
        assert_eq!(entry.state.as_str(), "UNKNOWN");
        assert_eq!(entry.reserved_cash, cash("10.01"));
    }
}

#[test]
fn rc4_isolation_replay_restores_the_hold_without_authority_and_rejects_rehashed_changes() {
    use myrmeon_core::event::DomainEventType;

    let mut books = Books::unresolved();
    let image = books.sim.rt.core().recovery_image().unwrap();
    let opening = EconomicCore::from_recovery_image(image).unwrap();
    let proof = VenueCut::read(&books).evidence().unwrap();
    let sale = admit_c(&mut books, &proof);
    let events = books.sim.ack_events();
    settle_journal(&mut books.sim);
    let [accepted, installed] = events.as_slice() else {
        panic!("expected the C admission and its one installation");
    };
    assert_eq!(accepted.event_type, DomainEventType::DecisionAccepted);
    assert_eq!(installed.event_type, DomainEventType::OrderInstalled);
    assert_eq!(installed.order_ref, Some(sale.logical_order_id));
    let live = books.sim.rt.core();
    assert_eq!(books.sim.rt.journal.durable_prefix(), live.seq());
    let mono = books.sim.rt.authority.now();
    live.verify_independent_spot_sale(&sale, &proof, &mono)
        .unwrap();
    let mut replay = opening.clone();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), live.semantic_digest());
    assert_eq!(
        replay.order(&sale.logical_order_id).unwrap().reserved_qty,
        cash("0.1")
    );
    assert!(replay.capital_domain_uncertain());
    assert!(replay
        .verify_independent_spot_sale(&sale, &proof, &mono)
        .is_err());

    // Move the UID in both wallet observations and the scan together while
    // preserving the grant and credential revision. Reject the rehashed event
    // itself so no later chain mismatch can explain the refusal.
    let row = accepted.payload.get("independent_spot_sale").unwrap();
    let mut moved = row.clone().set("uid", Json::int(7820));
    for field in ["wallet", "after"] {
        let wallet = row.get(field).unwrap();
        assert_eq!(wallet.int_field("uid"), Ok(7819));
        moved = moved.set(field, wallet.clone().set("uid", Json::int(7820)));
    }
    let mut changed = accepted.clone();
    changed.payload = changed.payload.set("independent_spot_sale", moved);
    changed.payload_digest = Digest::of_json(&changed.payload);
    changed.event_id = changed.compute_event_id();
    let mut denied = opening.clone();
    assert!(denied.replay_event(&changed).is_err());
    assert_eq!(denied.semantic_digest(), opening.semantic_digest());

    denied.replay_event(accepted).unwrap();
    let pending = denied.semantic_digest();
    for (field, expected, forged) in [("price", "100", "99"), ("reserved_qty", "0.1", "0.09")] {
        let mut changed = installed.clone();
        assert_eq!(changed.payload.str_field(field), Ok(expected));
        changed.payload = changed.payload.set(field, Json::str(forged));
        changed.payload_digest = Digest::of_json(&changed.payload);
        changed.event_id = changed.compute_event_id();
        assert!(
            denied.replay_event(&changed).is_err(),
            "accepted altered {field}"
        );
        assert_eq!(denied.semantic_digest(), pending);
    }
    denied.replay_event(installed).unwrap();
    assert_eq!(denied.semantic_digest(), live.semantic_digest());
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
}
