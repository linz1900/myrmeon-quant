//! The simulation seeds the first Journal epoch. All subsequent reads come
//! from run_lane in separate Service processes using the native loopback API.
use super::*;
use crate::journal::{self, prefix::replay::Pin};
use crate::recovery::DurableEpoch;
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[path = "sale_config.rs"]
mod sale_config;
#[path = "sale_peer.rs"]
mod sale_peer;
#[path = "sale_reader.rs"]
mod sale_reader;
#[path = "sale_restart.rs"]
mod sale_restart;

const TOKEN: &str = "rc4-disposable-journal";
const CHILD: &str = "MYRMEON_RC4_JOURNAL_CHILD";
const LANE: &str = "rc4-journal";
const CHILD_TEST: &str = "rc4_pg_cold_history";
const OWNER: &str = "MYRMEON_RC4_OWNER_CHILD";
const OTHER_KEY: &str = "fixture-other-key";
include!("../../rv5_paused_fills/guarded_journal.rs");
include!("../../rv5_paused_fills/journal_wire.rs");

fn obligations(core: &EconomicCore) -> Json {
    assert!(core.capital_domain_uncertain());
    assert_eq!(core.orders().count(), 3);
    let mut rows = Json::object();
    let mut strategies = BTreeSet::new();
    for (id, order) in core.orders() {
        let owner = core.capital().order_owner(id).unwrap();
        let name = owner.strategy.as_str();
        assert!(strategies.insert(name));
        let contract = core.capital().confirmed_contract(&owner.strategy).unwrap();
        assert_eq!(owner.generation, contract.generation);
        assert_eq!(owner.contract_id, contract.contract_id);
        assert_eq!(owner.allocation_id, contract.allocation_id);
        match name {
            "A" | "B" => {
                assert_eq!(order.state.as_str(), "UNKNOWN");
                assert!(
                    order.handed_off && order.venue_order_id.is_none() && order.fills.is_empty()
                );
                assert_eq!(order.reserved_cash, cash("10.01"));
            }
            "C" => {
                assert_eq!(order.state.as_str(), "FILLED");
                assert_eq!(order.venue_order_id.as_deref(), Some("700"));
                assert_eq!(order.fills.len(), 1);
            }
            _ => panic!("unexpected book"),
        }
        rows = rows.set(&id.hex(), owner.to_json());
    }
    rows
}

// The ordinary signed watch is a separate observation. It cannot supply the
// history counts, assign either anonymous bid, or refresh the counted deadline.
fn compare_account_watch(rt: &Runtime, cut: &IndependentSpotEvidence, sale: &DecisionProposal) {
    use crate::account_watch::{self, ResourceStamp, ResourceView, Snapshot};

    let core = rt.core();
    let sequence = core.evidence_sequence();
    let transport = crate::binance::BinanceTransport::new(
        &rt.config,
        rt.config.binance.as_ref().unwrap(),
        Arc::new(|_| panic!("unexpected account watch event")),
        true,
    )
    .unwrap();
    let read = transport.watch(&rt.config);
    let observed = read(account_watch::watch_input(core, BTreeSet::new())).unwrap();
    let now = rt.authority.now();
    assert!(cut.has_history_counts());
    core.check_counted_spot_sale_resources(sale, cut, &now)
        .unwrap();
    assert_eq!(sequence, core.evidence_sequence());
    assert_eq!(
        observed.orders,
        BTreeSet::from([
            ("BTCUSDT".into(), "701".into()),
            ("BTCUSDT".into(), "702".into()),
        ])
    );
    assert_eq!(observed.balances.len(), 3);
    for (asset, lock) in [("BTC", "0"), ("ETH", "0"), ("USDT", "20")] {
        assert_eq!(
            observed.balances[asset],
            core.ledger().total(&AssetId::new(asset).unwrap()).unwrap()
        );
        assert_eq!(observed.locked[asset], cash(lock));
    }
    assert!(!core.has_unresolved_settlement() && !core.has_pending_prediction_redemptions());
    let mut unknown = BTreeSet::new();
    let mut principals = Cash::ZERO;
    let mut fees = Cash::ZERO;
    for order in core.active_orders() {
        assert_eq!(order.state.as_str(), "UNKNOWN");
        assert!(order.venue_order_id.is_none());
        assert!(unknown.insert(order.strategy.as_str()));
        // The counted check required identical terms for both anonymous bids.
        // Bound their economics without assigning either ID to a local order.
        let cost = order
            .price
            .mul_qty_ceil(order.qty.to_qty().unwrap())
            .unwrap();
        principals = principals.checked_add(cost).unwrap();
        fees = fees
            .checked_add(cost.fee_ceil(core.config().fee_bps).unwrap())
            .unwrap();
    }
    assert_eq!(unknown, BTreeSet::from(["A", "B"]));
    assert_eq!(
        observed.compare(core, None),
        Err(account_watch::unavailable())
    );

    // Test-only projection. The counted comparison above reconciled C's single
    // filled purchase. Neither UNKNOWN qualifies for credit against a venue lock.
    let inputs = account_watch::resource_current(None, core).unwrap();
    let c = &sale.strategy_instance;
    let eth = AssetId::new("ETH").unwrap();
    let quote = &core.config().quote;
    let seed = core
        .orders()
        .find(|(_, order)| &order.strategy == c)
        .unwrap()
        .0;
    assert_eq!(inputs.current[seed].worst, cash("10.01"));
    let baseline = BTreeMap::from([(*seed, inputs.current[seed].worst)]);
    let generation = core.auth_generation();
    let stamp = ResourceStamp {
        epoch: rt.restore.epoch,
        generation,
        start_sequence: sequence,
        end_sequence: core.evidence_sequence(),
        observed_ns: cut.observed_mono().ticks_ns,
        observed_wall_ns: cut.observed_ms() * 1_000_000,
        valid_until_ns: cut.valid_until_mono_ns(),
    };
    let project = |mut snapshot: Snapshot| {
        snapshot.derive_spot_available().unwrap();
        ResourceView::from_observation(
            stamp,
            &snapshot,
            inputs.owner_free.clone(),
            &inputs.owned_claims,
            &baseline,
            &inputs.current,
            &BTreeMap::new(),
        )
        .unwrap()
    };
    let view = project(observed.clone());
    assert!(view.conflict.is_none() && view.shortages.is_empty());
    let summary = view.summary();
    let unreflected = summary.get("unreflected").unwrap().as_array().unwrap();
    let mut held = Cash::ZERO;
    let mut owners = BTreeSet::new();
    for row in unreflected {
        assert!(owners.insert(row.str_field("owner").unwrap()));
        assert_eq!(row.bool_field("reflected"), Ok(false));
        assert_eq!(row.str_field("asset"), Ok(quote.as_str()));
        let worst = cash(row.str_field("worst").unwrap());
        assert_eq!(worst, cash("10.01"));
        held = held.checked_add(worst).unwrap();
    }
    assert_eq!(owners, unknown);
    // The native principal is already locked. Bound the two additional
    // potential fees separately, outside ResourceView and outside the ledger.
    let wallet = &view.assets[quote];
    assert_eq!(wallet.locked, principals);
    assert_eq!(held, cash("20.02"));
    assert_eq!(fees, cash("0.02"));
    let remaining = wallet
        .available
        .checked_sub(held)
        .unwrap()
        .checked_sub(fees)
        .unwrap();
    assert_eq!(remaining, cash("9949.95"));
    assert!(
        core.ledger().available_unallocated(quote).unwrap()
            >= wallet.locked.checked_add(fees).unwrap()
    );

    let qty = cash("0.1");
    let at = now.ticks_ns;
    assert_eq!(view.ceiling_for_new(c, &eth), Some(qty));
    assert!(view.allows_new(c, &eth, qty, at, generation));
    for name in unknown {
        let owner = StrategyId::new(name).unwrap();
        assert_eq!(view.ceiling_for_new(&owner, &eth), Some(Cash::ZERO));
    }
    // A quantity ceiling alone cannot authorize a buy or any other cash flow.
    let buy = book_proposal(rt, "C", 7, Side::Buy);
    assert!(view.allows_new(c, quote, cash("10.01"), at, generation));
    assert!(core
        .check_counted_spot_sale_resources(&buy, cut, &now)
        .is_err());
    assert!(!view.allows_new(c, &eth, qty, at, generation + 1));
    assert!(!view.allows_new(c, &eth, qty, stamp.valid_until_ns, generation));

    // Counterfactual resource inputs only. These do not change the signed cut.
    let mut locked = observed.clone();
    locked.locked.insert("ETH".into(), cash("0.06"));
    assert_eq!(project(locked).ceiling_for_new(c, &eth), Some(cash("0.04")));
    let mut short = observed.clone();
    short.balances.insert("ETH".into(), cash("0.09"));
    let shortage = project(short);
    assert_eq!(shortage.shortages[&eth], cash("0.01"));
    assert!(!shortage.allows_new(c, &eth, cash("0.01"), at, generation));
    let mut missing = observed.clone();
    missing.balances.remove("ETH");
    missing.locked.remove("ETH");
    assert_eq!(
        project(missing).conflict.as_deref(),
        Some("RESOURCE_ASSET_UNOBSERVED:ETH")
    );
    // A detached Core projection exercises the actual replay prefix and the
    // signed venue observations. The Service remains stopped and never
    // receives a grant, an order or a handoff from this comparison.
    use independent_spot::recovered_watch::Projection;
    let mut next = core.clone();
    next.set_auth_generation(generation + 1);
    let mut proposed = sale.clone();
    proposed.auth_generation = generation + 1;
    let review = Digest::of(b"disposable resource comparison only");
    let proof = next
        .bind_recovered_spot_sale(cut, generation, review)
        .unwrap();
    let now = rt.authority.now();
    let mut altered = observed.clone();
    altered.orders.remove(&("BTCUSDT".into(), "702".into()));
    altered.orders.insert(("BTCUSDT".into(), "703".into()));
    assert!(Projection::before(&next, &proposed, &proof, altered, sequence, &now).is_err());
    for (asset, amount) in [("ETH", "0.01"), ("USDT", "19.99")] {
        let mut changed = observed.clone();
        changed.locked.insert(asset.into(), cash(amount));
        assert!(Projection::before(&next, &proposed, &proof, changed, sequence, &now).is_err());
    }
    assert!(Projection::before(
        &next,
        &proposed,
        &proof,
        observed.clone(),
        sequence + 1,
        &now
    )
    .is_err());
    let projection =
        Projection::before(&next, &proposed, &proof, observed, sequence, &now).unwrap();
    let logical = LogicalTime::new(rt.timeline.clone(), rt.projected_ticks(&now));
    let receipt = next
        .admit_independent_spot_sale(
            &proposed,
            &logical,
            &now,
            Some(Price::parse("100").unwrap()),
            now.ticks_ns + rt.config.order_deadline_ns,
            &proof,
        )
        .unwrap();
    let [approved] = receipt.order_refs.as_slice() else {
        panic!("expected one C sale")
    };
    projection
        .after(&next, approved, &rt.authority.now())
        .unwrap();
    assert_eq!(next.ledger().allocated_reserved(&eth).unwrap(), qty);
    assert_eq!(next.ledger().allocated_reserved(quote).unwrap(), held);
    assert_eq!(core.ledger().allocated_reserved(&eth).unwrap(), Cash::ZERO);
    let mut expired = now.clone();
    expired.ticks_ns = proof.valid_until_mono_ns();
    assert!(projection.after(&next, approved, &expired).is_err());
    assert!(projection.after(core, approved, &now).is_err());
    next.invalidate_independent_spot_sale();
    assert!(projection.after(&next, approved, &now).is_err());
    eprintln!("RC4_PROJECT previous={generation} target={} reserved_eth=0.1 preserved_usdt=20.02 detached=true", generation + 1);
    eprintln!(
        "RC4_WATCH epoch={} seq={} strict=incomplete unknown=2 local_holds={} locked={} native_fees={} remaining={} c_eth_ceiling={}",
        rt.restore.epoch, core.seq(), held.to_canonical(), principals.to_canonical(),
        fees.to_canonical(), remaining.to_canonical(), view.ceiling_for_new(c, &eth).unwrap().to_canonical()
    );
}

// Inspect signed coverage on the stopped owner without installing an acquisition.
fn counted_coverage(rt: &Runtime) {
    let core = rt.core();
    let head = rt.journal.durable_digest();
    assert_eq!(core.last_event_id(), Some(head));
    assert_eq!(rt.journal.durable_prefix(), core.seq());
    let binding = core.capital().confirmed_grant().unwrap().credential_binding;
    let read = || independent_spot::compare_recovered_counts(rt);
    {
        let cut = read().unwrap();
        assert!(cut.has_history_counts());
        assert_eq!(cut.native_uid(), 7819);
        assert_eq!(cut.credential_revision(), binding);
        let now = rt.authority.now();
        assert!(now.ticks_ns < cut.valid_until_mono_ns());
        let sale = book_proposal(rt, "C", 6, Side::Sell);
        core.check_counted_spot_sale_resources(&sale, &cut, &now)
            .unwrap();
        let mut expired = now.clone();
        expired.ticks_ns = cut.valid_until_mono_ns();
        assert!(core
            .check_counted_spot_sale_resources(&sale, &cut, &expired)
            .is_err());
        for (name, slot) in [("A", 3), ("B", 4)] {
            // Keep C's exact instrument and quantity while changing the owner.
            let mut other = book_proposal(rt, name, slot, Side::Sell);
            other.actions = sale.actions.clone();
            assert!(core
                .check_counted_spot_sale_resources(&other, &cut, &now)
                .is_err());
            for side in [Side::Buy, Side::Sell] {
                let proposal = book_proposal(rt, name, slot, side);
                assert!(core
                    .check_counted_spot_sale_resources(&proposal, &cut, &now)
                    .is_err());
            }
        }
        compare_account_watch(rt, &cut, &sale);
    }
    // Identical amounts cannot excuse a changed bid ID.
    assert!(matches!(
        read(),
        Err(EconError::Conflict {
            what: "SPOT_HISTORY_IDENTITY_CONFLICT"
        })
    ));
    // Startup already pinned the ordinary trade. Each contradiction must
    // fail during the counted read, before any admission or resource check.
    for change in CHANGED_TRADES {
        assert_trade_conflict(read(), change);
    }
    // The last wallet still counts one ETH trade, but its page is empty.
    assert!(matches!(
        read(),
        Err(EconError::Conflict {
            what: "independent Spot sale requires a complete, current, disjoint account cut"
        })
    ));
    assert_eq!(core.last_event_id(), Some(head));
    assert_eq!(rt.journal.durable_digest(), head);
    assert!(!matches!(
        rt.capital_owner.as_ref().map(|owner| &owner.history),
        Some(independent_spot::Acquisition::Verified(_))
    ));
}

fn service(lane: &Path, journal: &Json) {
    thread::spawn(|| {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    let req = jsonutil::load(&lane.join("start.json")).unwrap();
    let endpoint = |key| {
        let addr = req.str_field(key).unwrap().parse::<SocketAddr>().unwrap();
        assert!(addr.ip().is_loopback());
        addr
    };
    let sim = Sim::product_fixture(Product::Spot, false, None, false);
    let mut cfg = sim.rt.config.clone();
    drop(sim);
    cfg.limits.max_open_orders = 5;
    cfg.limits.max_in_flight_notional = cash("50.05");
    cfg.spot_instruments.insert(
        "ETHUSDT".into(),
        ("ETH".into(), BTreeSet::from(["C".into()])),
    );
    cfg.execution_risk = None;
    cfg.status_file = lane.join("status.json");
    cfg.ready_file = lane.join("ready.json");
    cfg.stop_file = lane.join("stop.json");
    cfg.boot_file = lane.join("boot.txt");
    cfg.journal_token = TOKEN.into();
    cfg.recovery = Some(Json::object().set("pg", journal.get("pg").unwrap().clone()));
    cfg.journal_addr = endpoint("journal").to_string();
    let key = if req.bool_field("changed_key").unwrap() {
        OTHER_KEY
    } else {
        KEY
    };
    cfg.binance = peer_config(&cfg.status_file, endpoint("venue"), key);
    let marker = lane.join("observed.json");
    crate::service::rv5_paused_fills::OBSERVER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |rt| {
            if marker.exists() {
                return;
            }
            if rt.spot_history_pin.is_some() {
                assert!(rt.stopped && rt.gateway.is_stopped() && !rt.economic_restore_complete);
                counted_coverage(rt);
            }
            assert!(rt.stopped && rt.gateway.is_stopped() && !rt.economic_restore_complete);
            assert_eq!(rt.gateway.attempted_count(), 0);
            assert_eq!(rt.gateway.send_started_count(), 0);
            for name in ["A", "B", "C"] {
                assert!(!rt
                    .gateway
                    .capital_lease_active(&StrategyId::new(name).unwrap()));
            }
            let obs = Json::object()
                .set("seq", Json::int(rt.core().seq() as i64))
                .set("head", Json::str(rt.journal.durable_digest().hex()))
                .set("obligations", obligations(rt.core()))
                .set("ledger", rt.core().ledger().to_state_json())
                .set("decisions", rt.core().decision_identity_state_json())
                .set("diagnostics", rt.restore.diagnostics.clone().unwrap())
                .set(
                    "pin",
                    rt.spot_history_pin
                        .map_or(Json::Null, |p| Json::str(p.hex())),
                );
            jsonutil::save_durable(&marker, &obs).unwrap();
        }));
    });
    crate::service::run_lane(cfg, Vec::new(), None, None).unwrap();
}

struct Owner(Child);
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn reply(mut wire: StreamOwned<ServerConnection, TcpStream>, row: Json) {
    let body = row.canonical_string();
    write!(wire, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    wire.flush().unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Restart {
    Substituted,
    Consistent,
    TerminalCreationTime,
    TerminalMakerFlag,
    RecentExtraOrder,
    OpenBidDrift,
    LostPair,
    ChangedKey,
}

fn restart(lane: &Path, books: &Books, epoch: i64, case: Restart) {
    let variant = match case {
        Restart::Substituted => Variant::ReplacedBid,
        Restart::TerminalCreationTime => Variant::TerminalCreationTime,
        Restart::TerminalMakerFlag => Variant::TerminalMakerFlag,
        Restart::RecentExtraOrder => Variant::RecentExtraOrder,
        Restart::OpenBidDrift => Variant::OpenBidDrift,
        _ => Variant::Consistent,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let journal = jsonutil::load(&lane.join("journal-ready.json")).unwrap();
    let changed = case == Restart::ChangedKey;
    let start = Json::object()
        .set("changed_key", Json::Bool(changed))
        .set(
            "venue",
            Json::str(listener.local_addr().unwrap().to_string()),
        )
        .set("journal", journal.get("bind").unwrap().clone());
    jsonutil::save_durable(&lane.join("start.json"), &start).unwrap();
    let marker = lane.join("observed.json");
    let ready = lane.join("ready.json");
    if epoch > 2 {
        std::fs::remove_file(&marker).unwrap();
        std::fs::remove_file(&ready).unwrap();
    }
    let record = lane.join("status.spot-orders.json");
    let prior = if changed {
        Vec::new()
    } else {
        std::fs::read(&record).unwrap()
    };
    let commitment = lane.join("stop.spot-orders-head");
    let prior_head = (case == Restart::OpenBidDrift).then(|| std::fs::read(&commitment).unwrap());
    if case == Restart::LostPair {
        std::fs::remove_file(&record).unwrap();
        std::fs::remove_file(&commitment).unwrap();
    }
    if changed {
        assert!(!record.try_exists().unwrap() && !commitment.try_exists().unwrap());
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--nocapture", "--test-threads=1", CHILD_TEST])
        .env(OWNER, "1")
        .stdin(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = Owner(command.spawn().unwrap());
    let tls = loopback_tls();
    let mut clients = BTreeSet::new();
    let expected: BTreeSet<_> = books
        .bids
        .iter()
        .map(|bid| bid.client_order_id.as_str().to_owned())
        .collect();
    let mut wallet = false;
    let mut history_gets = 0;
    let mut counted_gets = 0;
    let mut watch_gets = 0;
    let deadline = Instant::now() + Duration::from_secs(18);
    while !marker.exists() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Service exited before observation"
        );
        assert!(
            Instant::now() < deadline,
            "Service did not report its restored state"
        );
        let socket = match listener.accept() {
            Ok((s, addr)) => {
                assert!(addr.ip().is_loopback());
                s
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(3));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        socket.set_nonblocking(false).unwrap();
        set_timeouts(&socket, 5000, 5000).unwrap();
        let (wire, route, mut params) = signed_get(
            &listener,
            &tls,
            socket,
            if changed { OTHER_KEY } else { KEY },
        );
        match route.as_str() {
            "/api/v3/order" => {
                assert_eq!(params.remove("symbol").as_deref(), Some("BTCUSDT"));
                let client = params.remove("origClientOrderId").unwrap();
                assert!(expected.contains(&client) && params.is_empty());
                clients.insert(client);
                // The venue cannot bind either anonymous bid to the local client.
                reply(wire, Json::object());
            }
            "/api/v3/account" => {
                assert!(!wallet && params.is_empty());
                wallet = true;
                let data = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
                reply(wire, data.wallet.set("canTrade", Json::Bool(true)));
            }
            "/api/v3/openOrders" => {
                assert!(wallet && history_gets == 0 && params.is_empty());
                let mut data = PeerInventory::read(&books.peer, books.purchase_ms, books.bids_ms);
                if matches!(variant, Variant::ReplacedBid) {
                    data.orders[1] = data.orders[1].clone().set("orderId", Json::int(703));
                }
                reply(wire, Json::array(data.orders));
                if changed {
                    continue;
                }
                history_gets = serve_arrays(
                    &listener,
                    &books.peer,
                    books.purchase_ms,
                    books.bids_ms,
                    variant,
                );
                if case == Restart::Consistent {
                    let probes = [(Cut::Complete, false), (Cut::Complete, true)]
                        .into_iter()
                        .chain(CHANGED_TRADES.map(|cut| (cut, false)))
                        .chain([(Cut::OmittedTrade, false)]);
                    for (index, (cut, replace)) in probes.enumerate() {
                        let mut rows = None;
                        for (i, (path, symbol)) in GETS.into_iter().enumerate() {
                            assert!(Instant::now() < deadline);
                            let stream =
                                verified_get(&listener, &tls, path, symbol.map(|s| (s, "0")));
                            let responses = rows.get_or_insert_with(|| {
                                let mut data = PeerInventory::read(
                                    &books.peer,
                                    books.purchase_ms,
                                    books.bids_ms,
                                );
                                if replace {
                                    data.orders[0] =
                                        data.orders[0].clone().set("orderId", Json::int(703));
                                }
                                cut.responses(data)
                            });
                            reply(stream, responses[i].clone());
                            counted_gets += 1;
                        }
                        if index == 0 {
                            history_gets += serve_arrays(
                                &listener,
                                &books.peer,
                                books.purchase_ms,
                                books.bids_ms,
                                Variant::Consistent,
                            );
                            // Separate native watch GETs, with the same peer's
                            // balances and open identities as the counted cut.
                            let [wallet, opens, ..] = rows.unwrap();
                            let account = verified_get(&listener, &tls, "/api/v3/account", None);
                            let ordinary = Json::object()
                                .set("canTrade", Json::Bool(true))
                                .set("accountType", Json::str("SPOT"))
                                .set("updateTime", wallet.get("updateTime").unwrap().clone())
                                .set("balances", wallet.get("balances").unwrap().clone());
                            reply(account, ordinary);
                            watch_gets += 1;
                            let orders = verified_get(&listener, &tls, "/api/v3/openOrders", None);
                            reply(orders, opens.get("orders").unwrap().clone());
                            watch_gets += 1;
                        }
                    }
                }
            }
            _ => panic!("unexpected native route {route}"),
        }
    }
    let snapshot = jsonutil::load(&marker).unwrap();
    let status = jsonutil::load(&ready).unwrap();
    assert_eq!(status.int_field("pid"), Ok(child.0.id() as i64));
    assert_eq!(status.int_field("restore_epoch"), Ok(epoch));
    assert_eq!(status.str_field("status"), Ok("BLOCKED"));
    let detail = snapshot.get("diagnostics").unwrap();
    assert_eq!(
        snapshot.int_field("seq"),
        Ok(books.sim.rt.core().seq() as i64),
        "{detail:?}"
    );
    assert_eq!(
        snapshot.str_field("head").unwrap(),
        books.sim.rt.journal.durable_digest().hex()
    );
    assert_eq!(
        snapshot.get("ledger"),
        Some(&books.sim.rt.core().ledger().to_state_json())
    );
    assert_eq!(
        snapshot.get("decisions"),
        Some(&books.sim.rt.core().decision_identity_state_json())
    );
    assert_eq!(
        snapshot.get("obligations"),
        Some(&obligations(books.sim.rt.core()))
    );
    assert_eq!(detail.bool_field("account_witness_configured"), Ok(false));
    assert_eq!(
        detail
            .get("recovery_proof")
            .unwrap()
            .bool_field("account_history"),
        Ok(false)
    );
    for key in [
        "can_recheck_personal",
        "liability_recovered",
        "narrow_personal_recovery_eligible",
    ] {
        assert_eq!(detail.bool_field(key), Ok(false));
    }
    assert_eq!(
        detail
            .get("liability_recovery")
            .unwrap()
            .int_field("conflict_count"),
        Ok(2)
    );
    assert_eq!(clients, expected);
    assert!(wallet);
    assert_eq!(
        history_gets,
        match case {
            Restart::ChangedKey => 0,
            Restart::Consistent => 24,
            Restart::RecentExtraOrder => 7,
            _ => 12,
        }
    );
    assert_eq!(
        (counted_gets, watch_gets),
        if case == Restart::Consistent {
            (30, 2)
        } else {
            (0, 0)
        }
    );
    assert_eq!(
        snapshot.get("pin") == Some(&Json::Null),
        case != Restart::Consistent
    );
    let issues = detail
        .get("liability_recovery")
        .unwrap()
        .get("issues")
        .unwrap()
        .canonical_string();
    let expected_issue = match case {
        Restart::Substituted | Restart::TerminalCreationTime | Restart::TerminalMakerFlag => {
            Some("SPOT_HISTORY_ARCHIVE_CONFLICT")
        }
        Restart::Consistent => None,
        Restart::LostPair => Some("SPOT_HISTORY_STORAGE_UNVERIFIED"),
        Restart::ChangedKey | Restart::RecentExtraOrder | Restart::OpenBidDrift => {
            Some("SPOT_HISTORY_SCAN_UNVERIFIED")
        }
    };
    assert_eq!(
        issues.matches("SPOT_HISTORY_").count(),
        usize::from(expected_issue.is_some()),
        "{issues}"
    );
    if let Some(expected) = expected_issue {
        assert!(issues.contains(expected), "{issues}");
        assert_eq!(snapshot.get("pin"), Some(&Json::Null));
    }
    if case == Restart::LostPair || changed {
        assert!(!record.try_exists().unwrap() && !commitment.try_exists().unwrap());
    } else {
        let saved = std::fs::read(&record).unwrap();
        assert_eq!(saved == prior, case != Restart::Consistent);
        if let Some(head) = prior_head {
            assert_eq!(std::fs::read(&commitment).unwrap(), head);
        }
        assert_eq!(
            std::fs::read_to_string(&commitment).unwrap(),
            Digest::of(&saved).hex()
        );
        if case == Restart::Consistent {
            assert_eq!(snapshot.str_field("pin").unwrap(), Digest::of(&saved).hex());
            assert_eq!(
                jsonutil::load(&record).unwrap().int_field("epoch"),
                Ok(epoch)
            );
        }
    }
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    eprintln!(
        "RC4_OWNER pid={} epoch={epoch} history_gets={} counted_gets={} watch_gets={} case={case:?} blocked=true sends=0",
        child.0.id(),
        history_gets,
        counted_gets,
        watch_gets
    );
}

#[test]
#[ignore = "requires guarded disposable PostgreSQL, native TLS peer and Journal"]
fn rc4_pg_cold_history() {
    let (lane, pg) = disposable_lane();
    let file = lane.join("journal.json");
    let config = journal_config(&lane, pg).set("rolling_prefix", Json::Bool(true));
    run_journal_child(&file, &config);
    if std::env::var(OWNER).as_deref() == Ok("1") {
        service(&lane, &config);
        unreachable!();
    }
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&file, &config).unwrap();
    let mut books = Books::unresolved();
    let rt = &mut books.sim.rt;
    rt.config.status_file = lane.join("status.json");
    rt.config.stop_file = lane.join("stop.json");
    jsonutil::save_durable(&lane.join("status.epoch"), &rt.config.epoch_record(1)).unwrap();
    let stream = rt.journal.stream_id().to_owned();
    let epoch = DurableEpoch {
        epoch: 1,
        durable_prefix: rt.journal.durable_prefix(),
        durable_digest: rt.journal.durable_digest(),
        events: books.sim.recorded_appends.take().unwrap(),
    };
    let (_writer, mut socket) = connect(&lane);
    let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(&stream))
        .set("last_epoch", Json::int(0))
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()));
    write_frame(&mut socket, &genesis).unwrap();
    let base = Pin::from_journal(&stream, &read_frame(&mut socket).unwrap()).unwrap();
    assert_eq!(base.admitted_sequence(), 0);
    let saved = commit(&mut socket, &stream, &epoch, 0);
    // Leave no accepted inventory for the first new Service process. It
    // must still require the original archive when both GET windows agree.
    let valid = writer_archives(&books)[0];
    assert!(pinned_scan(&mut books, Variant::ChangedCreationTime, Some(valid)).is_err());
    assert_eq!(
        jsonutil::load(&lane.join("status.spot-orders.json"))
            .unwrap()
            .int_field("observed_ms"),
        Ok(0)
    );
    for (epoch, case) in [
        (2, Restart::Substituted),
        (3, Restart::Consistent),
        (4, Restart::RecentExtraOrder),
        (5, Restart::TerminalCreationTime),
        (6, Restart::TerminalMakerFlag),
        (7, Restart::Consistent),
        (8, Restart::OpenBidDrift),
        (9, Restart::LostPair),
        (10, Restart::ChangedKey),
    ] {
        restart(&lane, &books, epoch, case);
        assert_eq!(head(&mut socket, &stream), saved);
        books.assert_receipts(None);
        books.assert_reservations(false);
    }
    eprintln!(
        "LIVE_PG RC4 prefix={} restarts=9 new_writes=0",
        epoch.durable_prefix
    );
}
