//! The local controls vary reports on two known BTC bids. The inventory
//! controls keep a venue-only BTC bid and vary the evidence for C's ETH.

use super::*;
use myrmeon_core::strategy::StrategyManifest;

#[path = "rc4_books/c_worker.rs"]
mod c_worker;

#[cfg(feature = "client-range-fixtures")]
#[path = "rc4_books/isolation.rs"]
mod isolation;

const TIMEOUT: Duration = Duration::from_secs(5);

// Simulate a connected worker without launching a process or opening a socket.
// The ordinary service dispatcher checks the ready message and opens the lease.
fn ready_worker(rt: &mut Runtime, name: &str, symbol: &str) {
    let owner = StrategyId::new(name).unwrap();
    capital::stage_rc4_worker(rt, &owner);
    let contract = rt
        .core()
        .capital()
        .confirmed_contract(&owner)
        .unwrap()
        .clone();
    let generation = rt.core().auth_generation();
    let sid = rt.next_session;
    rt.next_session += 1;
    let writer = SessionWriter {
        shared: Arc::new(SharedOutbox {
            restart_input: Default::default(),
            outbox: Default::default(),
            cv: Default::default(),
            metrics: Default::default(),
            worker_history: Default::default(),
            durable_suffix: Default::default(),
            finished: Mutex::new(true),
            finished_cv: Default::default(),
            #[cfg(windows)]
            cancel: None,
        }),
        socket: None,
        transport_closed: false,
        handle: None,
        ordered_worker_inputs: false,
        final_input_sent: Default::default(),
    };
    let session = Session {
        reader_closed: Default::default(),
        #[cfg(feature = "interval")]
        managed_reader: false,
        id: sid,
        role: PeerRole::Worker,
        writer,
        strategy: Some(owner.clone()),
        installed_auth_generation: Some(generation),
        manifest_digest: Some(contract.manifest_digest),
        strategy_version: Some("1.0.0".into()),
        program_digest: Some(contract.program_digest),
        execution_instrument: Some(InstrumentId::new(symbol).unwrap()),
        capital_capability: None,
        durable_accepted_cursor: None,
        managed_adoption: false,
        clean_restore_only: false,
        declared_window_ns: None,
        buy_budget_authorized: false,
        economic_inputs: false,
        callback_events: false,
        economic_mark: Default::default(),
        native_rules: vec![],
        ioc_authorized: false,
        ready_generation: None,
        subscriptions: vec![],
        subscription_aliases: Default::default(),
        subscription_channels: Default::default(),
    };
    assert!(rt.sessions.insert(sid, session).is_none());
    assert!(rt.worker_by_strategy.insert(owner.clone(), sid).is_none());
    assert_eq!(capital::placement_lease(rt, &owner, sid), None);
    let ready = protocol::message("MANAGED_WORKER_READY")
        .set("manifest_digest", Json::str(contract.manifest_digest.hex()))
        .set("generation", Json::int(generation as i64))
        .set("outcome", Json::str("APPROVED_REINITIALIZATION"));
    assert!(handle_session_message(rt, sid, &ready));
    assert!(capital::placement_lease(rt, &owner, sid).is_some());
    assert!(rt.gateway.capital_lease_active(&owner));
}

fn activate_books(sim: &mut Sim) {
    let binding = Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-controlled-spot-revision/1"))
            .set("account", Json::str(&sim.rt.config.account))
            .set("native_uid", Json::int(7819))
            .set("revision", Json::str("test credential revision")),
    );
    sim.rt.capital_owner = Some(capital::Owner::new(
        String::new(),
        mpsc::channel().0,
        true,
        None,
        Some(binding),
        None,
    ));
    sim.rt.config.spot_instruments.insert(
        "ETHUSDT".into(),
        ("ETH".into(), BTreeSet::from(["C".into()])),
    );
    sim.rt.config.market_sources.push(c_worker::market_source());
    sim.rt
        .core_mut()
        .install_spot_instrument(
            InstrumentId::new("ETHUSDT").unwrap(),
            AssetId::new("ETH").unwrap(),
        )
        .unwrap();
    let grant = cmd("AUTHORIZE")
        .set("principal", Json::str("private-operator"))
        .set("credential_binding", Json::str(binding.hex()))
        .set(
            "instruments",
            Json::array(vec![Json::str("BTCUSDT"), Json::str("ETHUSDT")]),
        )
        .set(
            "expires_at_ms",
            Json::int(jsonutil::now_ns() / 1_000_000 + 60000),
        )
        .set("principal_limit", Json::str("100"))
        .set(
            "task_limits",
            Json::object().set(
                "desktop",
                Json::object()
                    .set("max_principal", Json::str("100"))
                    .set("allow_additional_principal", Json::Bool(true)),
            ),
        );
    propose(&mut sim.rt, grant);
    sim.ack();
    for (name, symbol) in [("A", "BTCUSDT"), ("B", "BTCUSDT"), ("C", "ETHUSDT")] {
        let allocation = desk_allocation("30")
            .set("command_id", Json::str(format!("fund-{name}")))
            .set("strategy_id", Json::str(name))
            .set("allocation_id", Json::str(name));
        propose(&mut sim.rt, allocation);
        sim.ack();
        let activation = desk_activation(name, &format!("continuous-{name}"))
            .set("command_id", Json::str(format!("activate-{name}")));
        let mut contract = activation.get("contract").unwrap().clone();
        let mut definition = Json::object().set("instrument", Json::str(symbol));
        let manifest = if name == "C" {
            let (manifest, program) = c_worker::strategy(sim.rt.config.order_deadline_ns);
            contract = contract.set("program_digest", Json::str(program.digest().hex()));
            definition = definition.set("program", program.to_json());
            manifest
        } else {
            StrategyManifest::with_defaults(name).unwrap()
        };
        let definition = definition.set("manifest", manifest.to_json());
        let contract = contract
            .set("manifest_digest", Json::str(manifest.digest().hex()))
            .set(
                "config_digest",
                Json::str(Digest::of_json(&definition).hex()),
            )
            .set("definition", definition);
        propose(&mut sim.rt, activation.set("contract", contract));
        sim.ack();
        ready_worker(&mut sim.rt, name, symbol);
    }
}

fn book_proposal(rt: &Runtime, name: &str, slot: u32, side: Side) -> DecisionProposal {
    book_proposal_at(rt, name, slot, side, "100", "0.1")
}

fn book_proposal_at(
    rt: &Runtime,
    name: &str,
    slot: u32,
    side: Side,
    limit: &str,
    quantity: &str,
) -> DecisionProposal {
    let owner = StrategyId::new(name).unwrap();
    let symbol = rt
        .core()
        .capital()
        .confirmed_contract(&owner)
        .unwrap()
        .definition
        .str_field("instrument")
        .unwrap();
    let mut config = rt.config.clone();
    config.instrument = symbol.into();
    config.allocations[0].0 = name.into();
    let mut p = proposal_for_lane(&config, slot, limit, quantity);
    p.trigger_key.mode = config.mode;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    p.decision_key.strategy_version = "1.0.0".into();
    let price = Price::parse(limit).unwrap();
    p.actions = vec![Action::PlaceNative {
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new(symbol).unwrap(),
        product: Product::Spot,
        side,
        price,
        qty: Qty::parse(quantity).unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    p
}

fn decision(sim: &mut Sim, name: &str, slot: u32, side: Side) -> DecisionReceipt {
    decision_at(sim, name, slot, side, "100", "0.1")
}

fn decision_at(
    sim: &mut Sim,
    name: &str,
    slot: u32,
    side: Side,
    limit: &str,
    quantity: &str,
) -> DecisionReceipt {
    let rt = &mut sim.rt;
    let p = book_proposal_at(rt, name, slot, side, limit, quantity);
    let price = Price::parse(limit).unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt
        .core_mut()
        .admit_at_trigger_deadline(&p, &logical, &mono, Some(price), deadline)
        .unwrap();
    flush_core_events(rt);
    settle_journal(sim);
    receipt
}

fn submit(sim: &mut Sim, name: &str, slot: u32, side: Side) -> ApprovedOrderRef {
    submit_at(sim, name, slot, side, "100", "0.1")
}

fn submit_at(
    sim: &mut Sim,
    name: &str,
    slot: u32,
    side: Side,
    limit: &str,
    quantity: &str,
) -> ApprovedOrderRef {
    let owner = StrategyId::new(name).unwrap();
    let sid = sim.rt.worker_by_strategy[&owner];
    let lease = capital::placement_lease(&sim.rt, &owner, sid).unwrap();
    let receipt = decision_at(sim, name, slot, side, limit, quantity);
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let order = receipt.order_refs[0].clone();
    assert_eq!(order.strategy_instance, owner);
    let now = sim.rt.authority.now().ticks_ns;
    assert!(protection::final_write_ready(&sim.rt, &order, now));
    submit_placement_with_capital(&mut sim.rt, &order, None, now, Some(lease));
    order
}

fn handoff(sim: &mut Sim, rx: &mpsc::Receiver<GatewayEvent>, order: &ApprovedOrderRef) {
    let facts = collect_facts(rx, TIMEOUT, |f| f.len() == 2);
    assert_eq!(facts[0].kind, TransportKind::WriterStarted);
    assert_eq!(facts[1].kind, TransportKind::HandedOff);
    for fact in facts {
        assert_eq!(fact.logical_order_id, order.logical_order_id);
        route_fact(sim, &fact);
    }
}

fn report(sim: &mut Sim, report: VenueReport) {
    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    rt.apply_venue_report(&rt.risk_domain.clone(), &report, &logical, &mono)
        .unwrap();
    capital::refresh_risk_fence(rt);
    flush_core_events(rt);
    settle_journal(sim);
}

#[test]
fn clean_restore_only_cannot_report_execution_readiness() {
    let (mut sim, _barrier, peer, _rx, _) = funded_books();
    let rt = &mut sim.rt;
    let generation = rt.core().auth_generation();
    for (name, inspection) in [("A", true), ("B", false)] {
        let sid = rt.worker_by_strategy[&StrategyId::new(name).unwrap()];
        let session = rt.sessions.get_mut(&sid).unwrap();
        session.clean_restore_only = inspection;
        let manifest = session.manifest_digest.unwrap();
        for outcome in ["EQUIVALENT_RESTORE", "APPROVED_REINITIALIZATION"] {
            let frame = protocol::message("WORKER_RECOVERY_READY")
                .set("manifest_digest", Json::str(manifest.hex()))
                .set("auth_generation", Json::int(generation as i64))
                .set("outcome", Json::str(outcome));
            assert!(handle_session_message(rt, sid, &frame));
            assert_eq!(rt.sessions[&sid].ready_generation, (!inspection).then_some(generation));
        }
    }
    assert_eq!(peer.first_bytes(), 1);
}

#[test]
fn clean_restore_only_keeps_fills_in_the_journal_and_out_of_the_callback_queue() {
    let (mut sim, _barrier, peer, rx, _) = funded_books();
    let a = submit(&mut sim, "A", 1, Side::Buy);
    handoff(&mut sim, &rx, &a);
    let b = submit(&mut sim, "B", 2, Side::Buy);
    handoff(&mut sim, &rx, &b);
    for (order, venue, trade, read_only) in [(&a, "701", "801", true), (&b, "702", "802", false)] {
        let mut fill = accepted_venue_report(&mut sim, order);
        fill.venue_order_id = venue.into();
        report(&mut sim, fill.clone());
        let sid = sim.rt.worker_by_strategy[&order.strategy_instance];
        let session = sim.rt.sessions.get_mut(&sid).unwrap();
        session.callback_events = true;
        session.clean_restore_only = read_only;
        let shared = session.writer.shared.clone();
        let queued = || shared.outbox.lock().unwrap().market.len();
        let before = queued();
        let durable = sim.rt.journal.durable_prefix();
        fill.kind = VenueReportKind::Filled;
        fill.native_trade_id = Some(trade.into());
        fill.qty = order.qty;
        fill.fee = Cash::parse("0.01").unwrap();
        report(&mut sim, fill);
        assert_eq!(
            sim.rt
                .core()
                .order(&order.logical_order_id)
                .unwrap()
                .filled_qty,
            Cash::from(order.qty)
        );
        assert!(sim.rt.journal.durable_prefix() > durable);
        assert_eq!(sim.rt.journal.durable_prefix(), sim.rt.core().seq());
        if read_only {
            assert_eq!(queued(), before);
        } else {
            let outbox = shared.outbox.lock().unwrap();
            let fills = outbox
                .market
                .iter()
                .skip(before)
                .filter(|frame| {
                    let msg = Json::parse(std::str::from_utf8(&frame.bytes).unwrap()).unwrap();
                    assert_eq!(msg.str_field("type"), Ok("STRATEGY_EVENT"));
                    let event = msg.get("event").unwrap();
                    assert_eq!(
                        event.str_field("order_id").unwrap(),
                        order.logical_order_id.hex()
                    );
                    event.str_field("kind") == Ok("FILL_APPLIED")
                })
                .count();
            assert_eq!(fills, 1);
        }
    }
    assert_eq!(peer.first_bytes(), 3);
}

#[test]
fn rc4_books_clean_btc_bindings_allow_eth_sale() {
    exercise(false);
}

#[test]
fn rc4_books_unknown_btc_bids_fence_queued_eth_sale() {
    exercise(true);
}

// Account for the synthetic 0.1 ETH purchase and its 0.01 USDT fee.
fn account_cut(sim: &mut Sim) {
    let mut cut = Snapshot::default();
    for (asset, total) in [("BTC", "0"), ("ETH", "0.1"), ("USDT", "9989.99")] {
        cut.balance(asset, Cash::parse(total).unwrap(), Cash::ZERO)
            .unwrap();
    }
    sim.rt.config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str(CONTRACT))
            .set("account_watch", Json::Bool(true)),
    );
    protection::init(&mut sim.rt, Some(Box::new(move |_| Ok(cut.clone())))).unwrap();
    tick_until(sim, "matched three-book account", |s| {
        watch_state(s).as_deref() == Some("MATCHED")
    });
}

// Keep a failed assertion from stranding the gateway worker at the barrier.
struct Parked<'a>(&'a BoundaryBarrier);
impl Drop for Parked<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

type FundedBooks = (
    Sim,
    Arc<BoundaryBarrier>,
    Arc<ProbeVenue>,
    mpsc::Receiver<GatewayEvent>,
    ApprovedOrderRef,
);

fn funded_books() -> FundedBooks {
    // Keep the original three-slot fixture and service_config flight limit.
    funded_books_with_limits(3, Cash::parse("200000").unwrap())
}

fn funded_books_with_limits(max_open_orders: usize, max_flight: Cash) -> FundedBooks {
    funded_books_with_minimum(max_open_orders, max_flight, None)
}

fn funded_books_with_minimum(
    max_open_orders: usize,
    max_flight: Cash,
    minimum: Option<Cash>,
) -> FundedBooks {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    if let Some(minimum) = minimum {
        sim.rt.config.limits.min_order_notional = minimum;
    }
    #[cfg(feature = "client-range-fixtures")]
    {
        sim.recorded_appends = Some(Vec::new());
    }
    // Install both account limits before the first economic event.
    sim.rt.config.limits.max_open_orders = max_open_orders;
    sim.rt.config.limits.max_in_flight_notional = max_flight;
    let opening = prepare_core(&sim.rt.config, &sim.rt.timeline);
    *sim.rt.core_mut() = opening;
    let barrier = BoundaryBarrier::armed();
    barrier.release();
    let peer = Arc::new(ProbeVenue::default());
    let rx = install_probe_gateway(&mut sim, barrier.clone(), peer.clone(), 1);
    activate_books(&mut sim);

    let seed = submit(&mut sim, "C", 0, Side::Buy);
    handoff(&mut sim, &rx, &seed);
    fill_seed(&mut sim, &seed);
    account_cut(&mut sim);
    (sim, barrier, peer, rx, seed)
}

fn fill_seed(sim: &mut Sim, seed: &ApprovedOrderRef) {
    let mut fill = accepted_venue_report(sim, seed);
    fill.venue_order_id = "700".into();
    report(sim, fill.clone());
    fill.kind = VenueReportKind::Filled;
    fill.native_trade_id = Some("800".into());
    fill.qty = seed.qty;
    fill.fee = Cash::parse("0.01").unwrap();
    report(sim, fill);
}

fn exercise(unknown: bool) {
    let (mut sim, barrier, peer, rx, seed) = funded_books();
    let a = submit(&mut sim, "A", 1, Side::Buy);
    handoff(&mut sim, &rx, &a);
    let b = submit(&mut sim, "B", 2, Side::Buy);
    handoff(&mut sim, &rx, &b);
    assert_eq!(a.instrument.as_str(), "BTCUSDT");
    assert_eq!(
        (&a.instrument, a.price, a.qty),
        (&b.instrument, b.price, b.qty)
    );
    assert_ne!(a.client_order_id, b.client_order_id);
    let before = vec![
        seed.logical_order_id.hex(),
        a.logical_order_id.hex(),
        b.logical_order_id.hex(),
    ];
    assert_eq!(peer.write_ids(), before);
    assert_eq!(peer.first_bytes(), 3);

    barrier.arm();
    let parked = Parked(&barrier);
    let c = submit(&mut sim, "C", 3, Side::Sell);
    assert_eq!(c.instrument.as_str(), "ETHUSDT");
    let held = Cash::parse("0.1").unwrap();
    assert_eq!(
        sim.rt
            .core()
            .order(&c.logical_order_id)
            .unwrap()
            .reserved_qty,
        held
    );
    assert!(barrier.wait_entered(1, TIMEOUT));
    assert_eq!(peer.send_calls(), 4);
    assert_eq!(peer.first_bytes(), 3);
    assert!(!sim.rt.core().capital_domain_uncertain());

    // Change only the execution evidence while C is inside the transport.
    for (order, native) in [(&a, "701"), (&b, "702")] {
        let mut row = accepted_venue_report(&mut sim, order);
        if unknown {
            row.kind = VenueReportKind::Unknown;
            row.venue_order_id.clear();
        } else {
            row.venue_order_id = native.into();
        }
        report(&mut sim, row);
    }
    assert_eq!(sim.rt.core().capital_domain_uncertain(), unknown);
    for order in [&a, &b, &c] {
        let id = &order.strategy_instance;
        assert!(sim.rt.gateway.capital_lease_active(id));
        assert_eq!(
            capital::placement_lease(&sim.rt, id, sim.rt.worker_by_strategy[id]).is_none(),
            unknown
        );
    }
    assert_eq!(sim.rt.core().auth_generation(), c.auth_generation);
    assert!(protection::final_write_ready(
        &sim.rt,
        &c,
        sim.rt.authority.now().ticks_ns
    ));
    drop(parked);

    if unknown {
        let facts = collect_facts(&rx, TIMEOUT, |f| !f.is_empty());
        assert_eq!(facts[0].logical_order_id, c.logical_order_id);
        assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
        assert_eq!(
            facts[0].wire_digest,
            NotSentReason::RiskRestricted.wire_digest()
        );
        route_fact(&mut sim, &facts[0]);
        assert_eq!(peer.first_bytes(), 3);
        assert_eq!(peer.write_ids(), before);
        assert_eq!(sim.rt.gateway.send_started_count(), 3);
        assert_eq!(
            sim.rt
                .core()
                .order(&c.logical_order_id)
                .unwrap()
                .reserved_qty,
            Cash::ZERO
        );
        // Direct Core probes independently verify the second line of defence.
        for (name, slot, side) in [
            ("A", 4, Side::Buy),
            ("B", 5, Side::Buy),
            ("C", 6, Side::Sell),
        ] {
            let rejected = decision(&mut sim, name, slot, side);
            assert_eq!(
                rejected.disposition.code(),
                Some("CAPITAL_CONTRACT_AUTHORITY")
            );
            assert!(rejected.order_refs.is_empty());
        }
    } else {
        handoff(&mut sim, &rx, &c);
        let mut expected = before;
        expected.push(c.logical_order_id.hex());
        assert_eq!(peer.first_bytes(), 4);
        assert_eq!(peer.write_ids(), expected);
        let sale = sim.rt.core().order(&c.logical_order_id).unwrap();
        assert!(sale.handed_off);
        assert_eq!(sale.reserved_qty, held);
    }
    for order in [&a, &b] {
        let live = sim.rt.core().order(&order.logical_order_id).unwrap();
        assert_eq!(
            live.state.as_str(),
            if unknown { "UNKNOWN" } else { "ACKED" }
        );
        assert_eq!(live.reserved_cash, Cash::parse("10.01").unwrap());
    }
}

// The controlled reverse reader requires an earlier confirmed client range.
// Advance the in-memory Core and mock Journal together, retaining the parked
// writer solely to test its final check. This does not simulate a restart.
#[cfg(feature = "client-range-fixtures")]
fn prepare_inventory_epoch(sim: &mut Sim) {
    use myrmeon_core::core::{ClientIdFormat, ClientRangeRequest};

    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let request = ClientRangeRequest {
        opening_digest: Digest::of(b"RC4 controlled opening"),
        recovery_anchor: Digest::of(b"RC4 synthetic prior bound"),
        session_id: Digest::of(b"RC4 mock journal session"),
        writer_epoch: rt.core().stream_epoch(),
        stream_id: rt.journal.stream_id().to_owned(),
        predecessor: Digest::ZERO,
        durable_prefix: rt.journal.durable_prefix(),
        durable_digest: rt.journal.durable_digest(),
        verified_upper_bound: Some(41),
        start: 41,
        end_exclusive: 50,
        format: ClientIdFormat::Decimal,
        slots: vec![],
    };
    let range = rt
        .core_mut()
        .reserve_client_range(request, &logical, &mono)
        .unwrap();
    flush_core_events(rt);
    let events = sim.ack_events();
    assert_eq!(events, [range]);
    let rt = &mut sim.rt;
    rt.core_mut().confirm_client_range(&events[0]).unwrap();
    let epoch = rt.core().stream_epoch() + 1;
    let mut journal = JournalOutbox::new(rt.journal.stream_id(), epoch);
    journal
        .resume_from_durable(rt.journal.durable_prefix(), rt.journal.durable_digest())
        .unwrap();
    journal
        .session_started(&protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)))
        .unwrap();
    rt.journal = journal;
    rt.core_mut().set_stream_epoch(epoch);
    capital::refresh_risk_fence(rt);
}

#[cfg(feature = "client-range-fixtures")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum EthEvidence {
    BtcOnly,
    OutsideSale,
    UnexplainedLock,
}

#[cfg(feature = "client-range-fixtures")]
fn observe_external_books(sim: &mut Sim, at: i64, updated: i64, eth: EthEvidence, rate: i64) {
    observe_with_local_bids(sim, at, updated, eth, rate, Cash::ZERO);
}

#[cfg(feature = "client-range-fixtures")]
fn observe_with_local_bids(
    sim: &mut Sim, at: i64, updated: i64, eth: EthEvidence, rate: i64, bids: Cash,
) {
    use myrmeon_core::core::{SpotInventoryPage, SpotInventoryScan};

    // The ETH fill spent 10 plus its 0.01 fee. Of the remaining 9989.99
    // USDT, 10 is already locked by the venue. The fee is additional.
    let (free, locked) = match eth {
        EthEvidence::BtcOnly => ("0.1", "0"),
        EthEvidence::OutsideSale | EthEvidence::UnexplainedLock => ("0.04", "0.06"),
    };
    let bid = Json::parse(
        r#"{"symbol":"BTCUSDT","orderId":9001,"clientOrderId":"outside-9001",
        "price":"100","origQty":"0.1","executedQty":"0","status":"NEW",
        "orderListId":-1,"type":"LIMIT","timeInForce":"GTC","side":"BUY"}"#,
    )
    .unwrap()
    .set("updateTime", Json::int(updated));
    let mut orders = vec![bid];
    if eth == EthEvidence::OutsideSale {
        let sale = Json::parse(
            r#"{"symbol":"ETHUSDT","orderId":9002,"clientOrderId":"outside-9002",
            "price":"100","origQty":"0.06","executedQty":"0","status":"NEW",
            "orderListId":-1,"type":"LIMIT","timeInForce":"GTC","side":"SELL"}"#,
        )
        .unwrap()
        .set("updateTime", Json::int(updated));
        orders.push(sale);
    }
    let balance = |asset: &str, free: &str, locked: &str| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(free))
            .set("locked", Json::str(locked))
    };
    let wallet = Json::parse(
        r#"{"uid":7819,"accountType":"SPOT","openOrdersComplete":true,
        "nextCursor":null,"takerCommission":10}"#,
    )
    .unwrap()
    .set("updateTime", Json::int(at))
    .set("openOrderCount", Json::int(orders.len() as i64))
    .set("makerCommission", Json::int(rate))
    .set(
        "balances",
        Json::array(vec![
            balance("USDT", "9979.99", "10"),
            balance("BTC", "0", "0"),
            balance("ETH", free, locked),
        ]),
    );
    let rt = &mut sim.rt;
    let scope = &rt.core().config().descriptor;
    let scan = SpotInventoryScan {
        account: scope.account.clone(),
        venue: scope.venue.clone(),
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
    let mut replay = rt.core().clone();
    let ledger = rt.core().ledger().to_state_json();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    assert!(rt
        .core_mut()
        .observe_spot_inventory(&scan, &logical, &mono)
        .unwrap());
    capital::refresh_risk_fence(rt);
    flush_core_events(rt);
    let events = sim.ack_events();
    settle_journal(sim);
    let core = sim.rt.core();
    assert_eq!(sim.rt.journal.durable_prefix(), core.seq());
    assert_eq!(events.len(), 1);
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), core.semantic_digest());
    assert_eq!(replay.spot_inventory(), core.spot_inventory());
    assert_eq!(core.ledger().to_state_json(), ledger);
    assert!(core.order_by_client_id("outside-9001").is_none());
    assert_eq!(
        core.external_order_obligations().len(),
        scan.pages[0].orders.len()
    );
    let external = |alias: &str| {
        core.external_order_obligations()
            .find(|row| row.str_field("current_client_id") == Ok(alias))
            .unwrap()
    };
    let (fee, required) = match rate {
        10 => ("0.01", "10.01"),
        100 => ("0.1", "10.1"),
        _ => unreachable!(),
    };
    let fact = external("outside-9001");
    assert_eq!(fact.str_field("attribution"), Ok("EXTERNAL"));
    assert_eq!(fact.str_field("execution_state"), Ok("OPEN"));
    assert_eq!(fact.str_field("current_client_id"), Ok("outside-9001"));
    assert_eq!(fact.str_field("cumulative_qty"), Ok("0"));
    assert_eq!(fact.int_field("fee_upper_bps"), Ok(rate));
    assert_eq!(fact.str_field("fee_hold"), Ok(fee));
    assert_eq!(fact.str_field("required_hold"), Ok(required));
    let key = fact.get("native_key").unwrap();
    assert_eq!(key.str_field("instrument"), Ok("BTCUSDT"));
    assert_eq!(key.str_field("native_id"), Ok("9001"));
    if eth == EthEvidence::OutsideSale {
        assert!(core.order_by_client_id("outside-9002").is_none());
        let sale = external("outside-9002");
        assert_eq!(sale.str_field("attribution"), Ok("EXTERNAL"));
        assert_eq!(sale.str_field("execution_state"), Ok("OPEN"));
        assert_eq!(sale.str_field("side"), Ok("SELL"));
        assert_eq!(sale.str_field("asset"), Ok("ETH"));
        assert_eq!(sale.int_field("fee_upper_bps"), Ok(rate));
        // Quote fees on a sale are withheld from proceeds. No extra ETH is due.
        assert_eq!(sale.str_field("fee_hold"), Ok("0"));
        assert_eq!(sale.str_field("required_hold"), Ok("0.06"));
        let key = sale.get("native_key").unwrap();
        assert_eq!(key.str_field("instrument"), Ok("ETHUSDT"));
        assert_eq!(key.str_field("native_id"), Ok("9002"));
    }
    let view = core.spot_inventory().unwrap();
    assert_eq!(view.bool_field("open_orders_complete"), Ok(true));
    assert_eq!(view.bool_field("history_proven"), Ok(false));
    let quote = view.get("resources").unwrap().get("USDT").unwrap();
    let with_bids = |s: &str| Cash::parse(s).unwrap().checked_add(bids).unwrap().to_canonical();
    assert_eq!(quote.str_field("local_reserved").unwrap(), bids.to_canonical());
    assert_eq!(quote.str_field("lock_overlap"), Ok("10"));
    assert_eq!(quote.str_field("external_fee"), Ok(fee));
    assert_eq!(quote.str_field("additional_hold").unwrap(), with_bids(fee));
    assert_eq!(quote.str_field("effective_hold").unwrap(), with_bids(required));
    let base = view.get("resources").unwrap().get("ETH").unwrap();
    let principal = if eth == EthEvidence::OutsideSale { "0.06" } else { "0" };
    assert_eq!(base.str_field("total"), Ok("0.1"));
    assert_eq!(base.str_field("venue_free"), Ok(free));
    assert_eq!(base.str_field("venue_locked"), Ok(locked));
    assert_eq!(base.str_field("external_principal"), Ok(principal));
    assert_eq!(base.str_field("external_fee"), Ok("0"));
    assert_eq!(base.str_field("lock_overlap"), Ok(principal));
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn rc4_books_external_btc_bid_fences_queued_eth_sale_and_bounded_refresh() {
    exercise_external(EthEvidence::BtcOnly);
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn rc4_books_external_eth_sale_counts_the_matched_lock_once() {
    exercise_external(EthEvidence::OutsideSale);
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn rc4_books_external_unexplained_eth_lock_withholds_estimates() {
    exercise_external(EthEvidence::UnexplainedLock);
}

#[cfg(feature = "client-range-fixtures")]
fn exercise_external(evidence: EthEvidence) {
    let (mut sim, barrier, peer, rx, seed) = funded_books();
    barrier.arm();
    let parked = Parked(&barrier);
    let sale = submit(&mut sim, "C", 1, Side::Sell);
    assert!(barrier.wait_entered(1, TIMEOUT));
    assert_eq!(peer.send_calls(), 2);
    assert_eq!(peer.write_ids(), [seed.logical_order_id.hex()]);
    prepare_inventory_epoch(&mut sim);
    let id = &sale.strategy_instance;
    let sid = sim.rt.worker_by_strategy[id];
    assert!(!sim.rt.core().capital_domain_uncertain());
    assert!(capital::placement_lease(&sim.rt, id, sid).is_some());

    let at = jsonutil::now_ns() / 1_000_000;
    observe_external_books(&mut sim, at, at, evidence, 10);
    // The queued sale itself has no native ID. The first cut therefore
    // cannot certify a bounded account, even with complete venue pages.
    let view = sim.rt.core().spot_inventory().unwrap();
    assert_eq!(view.bool_field("bounded"), Ok(false));
    let eth = view.get("resources").unwrap().get("ETH").unwrap();
    assert_eq!(eth.str_field("local_reserved"), Ok("0.1"));
    assert_eq!(eth.str_field("additional_hold"), Ok("0.1"));
    assert_eq!(eth.get("usable"), Some(&Json::Null));
    let (held, reasons) = match evidence {
        EthEvidence::BtcOnly => ("0.1", vec!["UNBOUND_LOCAL_ORDER"]),
        EthEvidence::OutsideSale => ("0.16", vec!["ASSET_DEFICIT", "UNBOUND_LOCAL_ORDER"]),
        EthEvidence::UnexplainedLock => (
            "0.16",
            vec!["ASSET_DEFICIT", "UNBOUND_LOCAL_ORDER", "UNMATCHED_LOCK"],
        ),
    };
    assert_eq!(eth.str_field("effective_hold"), Ok(held));
    assert_eq!(
        view.get("restrictions"),
        Some(&Json::array(reasons.into_iter().map(Json::str).collect()))
    );
    assert!(sim.rt.core().capital_domain_uncertain());
    assert_eq!(sim.rt.core().auth_generation(), sale.auth_generation);
    assert!(sim.rt.gateway.capital_lease_active(id));
    assert!(capital::placement_lease(&sim.rt, id, sid).is_none());
    assert!(protection::final_write_ready(
        &sim.rt,
        &sale,
        sim.rt.authority.now().ticks_ns
    ));
    drop(parked);
    let facts = collect_facts(&rx, TIMEOUT, |f| !f.is_empty());
    assert_eq!(facts[0].logical_order_id, sale.logical_order_id);
    assert_eq!(facts[0].kind, TransportKind::ProvenNotSent);
    assert_eq!(
        facts[0].wire_digest,
        NotSentReason::RiskRestricted.wire_digest()
    );
    route_fact(&mut sim, &facts[0]);
    assert_eq!(peer.first_bytes(), 1);
    assert_eq!(peer.write_ids(), [seed.logical_order_id.hex()]);
    assert_eq!(sim.rt.core().active_orders().count(), 0);

    assert_eq!(
        sim.rt.core().order(&sale.logical_order_id).unwrap().reserved_qty,
        Cash::ZERO
    );
    // The refused ticket releases C's local reservation. Repeat with the
    // same external native identities and a more expensive BTC fee.
    for (stamp, rate, quote_usable) in [(at + 1, 10, "9979.98"), (at + 2, 100, "9979.89")] {
        observe_external_books(&mut sim, stamp, at, evidence, rate);
        let core = sim.rt.core();
        let view = core.spot_inventory().unwrap();
        let resources = view.get("resources").unwrap();
        let eth = resources.get("ETH").unwrap();
        let quote = resources.get("USDT").unwrap();
        assert_eq!(eth.str_field("local_reserved"), Ok("0"));
        assert_eq!(eth.str_field("additional_hold"), Ok("0"));
        let held = if evidence == EthEvidence::BtcOnly { "0" } else { "0.06" };
        assert_eq!(eth.str_field("effective_hold"), Ok(held));
        if evidence == EthEvidence::UnexplainedLock {
            assert_eq!(view.bool_field("bounded"), Ok(false));
            assert_eq!(
                view.get("restrictions"),
                Some(&Json::array(vec![Json::str("UNMATCHED_LOCK")]))
            );
            assert_eq!(eth.get("usable"), Some(&Json::Null));
            assert_eq!(quote.get("usable"), Some(&Json::Null));
        } else {
            let usable = if evidence == EthEvidence::BtcOnly { "0.1" } else { "0.04" };
            assert_eq!(view.bool_field("bounded"), Ok(true));
            assert_eq!(eth.str_field("usable"), Ok(usable));
            assert_eq!(quote.str_field("usable"), Ok(quote_usable));
        }
        let c = core.ledger().strategy(id).unwrap();
        let owned = c.assets.balance(&AssetId::new("ETH").unwrap());
        assert_eq!(owned.free, Cash::parse("0.1").unwrap());
        assert_eq!(owned.reserved, Cash::ZERO);
        assert!(core.capital_domain_uncertain());
        assert!(capital::placement_lease(&sim.rt, id, sid).is_none());
    }
    for (name, slot, side) in [
        ("A", 2, Side::Buy),
        ("B", 3, Side::Buy),
        ("C", 4, Side::Sell),
    ] {
        let owner = StrategyId::new(name).unwrap();
        let sid = sim.rt.worker_by_strategy[&owner];
        assert!(capital::placement_lease(&sim.rt, &owner, sid).is_none());
        let receipt = decision(&mut sim, name, slot, side);
        assert_eq!(
            receipt.disposition.code(),
            Some("CAPITAL_CONTRACT_AUTHORITY")
        );
        assert!(receipt.order_refs.is_empty());
    }
    assert_eq!(peer.send_calls(), 2);
    assert_eq!(peer.first_bytes(), 1);
    assert_eq!(peer.write_ids(), [seed.logical_order_id.hex()]);
    assert_eq!(peer.cancel_first_bytes(), 0);
}

// A is inside its first transport callback. B joins the same BTC queue while
// A is parked. No native ID exists for either order at the external cut.
#[cfg(feature = "client-range-fixtures")]
#[test]
fn rc4_competing_spot_books_recheck_the_same_wallet_before_first_write() {
    for outside in [false, true] {
        let (mut sim, barrier, peer, rx, seed) = funded_books();
        barrier.arm();
        let parked = Parked(&barrier);
        let a = submit(&mut sim, "A", 1, Side::Buy);
        assert!(barrier.wait_entered(1, TIMEOUT));
        let b = submit(&mut sim, "B", 2, Side::Buy);
        assert_ne!(a.logical_order_id, b.logical_order_id);
        assert_ne!(a.strategy_instance, b.strategy_instance);
        assert_eq!(sim.rt.core().active_orders().count(), 2);
        assert_eq!(sim.rt.journal.durable_prefix(), sim.rt.core().seq());
        let held = Cash::parse("10.01").unwrap();
        for order in [&a, &b] {
            assert_eq!(
                sim.rt
                    .core()
                    .order(&order.logical_order_id)
                    .unwrap()
                    .reserved_cash,
                held
            );
        }
        assert_eq!(peer.write_ids(), [seed.logical_order_id.hex()]);
        assert!(!sim.rt.core().capital_domain_uncertain());
        if outside {
            prepare_inventory_epoch(&mut sim);
            let at = jsonutil::now_ns() / 1_000_000;
            observe_with_local_bids(
                &mut sim,
                at,
                at,
                EthEvidence::BtcOnly,
                10,
                Cash::parse("20.02").unwrap(),
            );
            let view = sim.rt.core().spot_inventory().unwrap();
            assert_eq!(view.bool_field("bounded"), Ok(false));
            assert_eq!(
                view.get("restrictions"),
                Some(&Json::array(vec![Json::str("UNBOUND_LOCAL_ORDER")]))
            );
            assert!(sim.rt.core().capital_domain_uncertain());
        }
        for order in [&a, &b] {
            assert_eq!(sim.rt.core().auth_generation(), order.auth_generation);
            assert!(sim
                .rt
                .gateway
                .capital_lease_active(&order.strategy_instance));
        }
        drop(parked);
        let facts = collect_facts(&rx, TIMEOUT, |f| f.len() == if outside { 2 } else { 4 });
        for order in [&a, &b] {
            let id = order.logical_order_id;
            if outside {
                assert_eq!(count_kind(&facts, id, TransportKind::ProvenNotSent), 1);
                let fact = facts.iter().find(|f| f.logical_order_id == id).unwrap();
                assert_eq!(
                    fact.wire_digest,
                    NotSentReason::RiskRestricted.wire_digest()
                );
            } else {
                assert_eq!(count_kind(&facts, id, TransportKind::WriterStarted), 1);
                assert_eq!(count_kind(&facts, id, TransportKind::HandedOff), 1);
            }
        }
        for fact in &facts {
            route_fact(&mut sim, fact);
        }
        let mut expected = vec![seed.logical_order_id.hex()];
        for order in [&a, &b] {
            let live = sim.rt.core().order(&order.logical_order_id).unwrap();
            assert_eq!(live.reserved_cash, if outside { Cash::ZERO } else { held });
            assert_eq!(live.handed_off, !outside);
            if !outside {
                expected.push(order.logical_order_id.hex());
            }
        }
        assert_eq!(peer.first_bytes(), expected.len());
        assert_eq!(peer.write_ids(), expected);
        assert_eq!(
            sim.rt.core().external_order_obligations().len(),
            usize::from(outside)
        );
        assert_eq!(sim.rt.journal.durable_prefix(), sim.rt.core().seq());
        println!(
            "Spot outside={outside} new writes={} facts={}",
            peer.first_bytes() - 1,
            facts_json(&facts).canonical_string()
        );
    }
}
