use super::*;
use crate::polymarket::{
    clob::tests::{peer, request_head, respond},
    signing::l2_signature,
};
use alloy_primitives::{keccak256, U256};
use alloy_sol_types::SolValue;
use myrmeon_core::{
    core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig},
    event::{Action, TransportFact, TransportKind},
    ids::{
        ChannelId, DecisionKey, DecisionSlot, LogicalRunId, ScopeId, SendAttemptId, StrategyId,
        TriggerKey,
    },
    multidomain::{AuthenticatedSession, MultiDomain, StrategyDomainAuthorization},
    risk::{CapitalAuthorization, RiskLimits},
    time::MonoTime,
};
use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    sync::Mutex,
    time::Instant,
};

fn market(resting: bool) -> Json {
    Json::object()
            .set("version", Json::str(if resting { "v1" } else { "v2" }))
            .set("id", Json::str("101"))
            .set("conditionId", Json::str(format!("0x{:064x}", 512)))
            .set(
                "positionIds",
                Json::array(vec![Json::str("512"), Json::str("513")]),
            )
            .set("negRisk", Json::Bool(false))
            .set("outcomes", Json::str(r#"["Yes","No"]"#))
            .set("clobTokenIds", Json::str(r#"["17","18"]"#))
}

fn claim(resting: bool) -> OutcomeAsset {
    market_outcomes(&market(resting)).unwrap().remove(0)
}

#[test]
fn tick_precision_is_local_and_recovers_without_repricing() {
    let mut rules = MarketRules::default();
    let a = claim(true).instrument;
    let b = InstrumentId::new("unaffected").unwrap();
    let tick = Price::parse("0.01").unwrap();
    let parse = |s| super::super::amounts::tick_rule("tick_size", s);
    assert!(tick_field(&Json::object(), "tick_size").unwrap_err().to_string().contains("tick_size=<missing>"));
    assert_eq!(parse("1e-8").unwrap().raw(), 1);
    for raw in ["1e-9", "1e-10", "1e-12"] {
        rules.observe(&a, 2, parse(raw));
        let error = rules.current(&a, tick).unwrap_err().to_string();
        assert!(error.contains(raw) && error.contains("tick_size") && error.contains("0.00000001"));
        assert_eq!(rules.current(&b, tick).unwrap(), tick);
    }
    rules.observe(&a, 3, parse("0.0100000000"));
    rules.observe(&a, 2, parse("1e-9"));
    assert_eq!(rules.current(&a, tick).unwrap(), tick);
    let target = |amount| OrderTarget::BuyCollateral(Cash::parse(amount).unwrap());
    let price = Price::parse("0.5").unwrap();
    rules.validate(&a, tick, target("92233720368.54"), price).unwrap();
    assert!(rules.validate(&a, tick, target("92233720368.55"), price).is_err());
}

fn text(value: impl std::fmt::LowerHex) -> Json {
    Json::str(format!("{value:#x}"))
}

fn read_request(stream: &mut impl Read) -> (String, String, Vec<u8>) {
    let head = request_head(stream);
    let path = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_owned();
    let len = header(&head, "content-length").unwrap().parse().unwrap();
    let mut body = vec![0; len];
    stream.read_exact(&mut body).unwrap();
    (head, path, body)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn serve(
    listener: TcpListener,
    handler: impl Fn(TcpStream) + Send + 'static,
) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    listener.set_nonblocking(true).unwrap();
    let (stop, stopped) = mpsc::channel();
    let join = thread::spawn(move || loop {
        match listener.accept() {
            Ok((tcp, _)) => {
                tcp.set_nonblocking(false).unwrap();
                handler(tcp);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                match stopped.recv_timeout(Duration::from_millis(2)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
            Err(e) => panic!("controlled listener: {e}"),
        }
    });
    (stop, join)
}

#[derive(Default)]
struct VenueState {
    hash: Option<B256>,
    metadata: B256,
    posts: u32,
    gets: u32,
    cancels: u32,
    matched: bool,
    finalized: bool,
    venue_time_s: u64,
}

#[test]
fn controlled_resting_order_survives_lost_ack_and_cancels_after_partial_finality() {
    controlled_order(OrderKind::Gtc, K::Unknown);
}

#[test]
fn controlled_gtd_recovers_expiration_and_partial_fill() {
    controlled_order(OrderKind::Gtd, K::Unknown);
}

#[test]
fn controlled_budget_fok_settles_full_principal() {
    controlled_order(OrderKind::Fok, K::Accepted);
}

#[test]
fn controlled_budget_fok_rejection_releases_total() {
    controlled_order(OrderKind::Fok, K::Rejected);
}

#[test]
fn controlled_budget_fak_partial_releases_remainder() {
    controlled_order(OrderKind::Fak, K::Accepted);
}

#[test]
fn controlled_budget_fok_ignores_foreign_rejection_and_owner() {
    controlled_order(OrderKind::Fok, K::Unknown);
}

#[test]
fn controlled_gtc_sell_recovers_partial_fill_and_releases_only_unsold_shares() {
    controlled_side(OrderKind::Gtc, K::Unknown, Side::Sell);
}

fn controlled_order(kind: OrderKind, initial: K) {
    controlled_side(kind, initial, Side::Buy);
}

fn controlled_side(kind: OrderKind, initial: K, side: Side) {
    controlled_fill(kind, initial, side, true);
}

#[test]
fn controlled_thirty_minute_sell_expires_after_partial_fill() {
    controlled_fill(OrderKind::Gtd, K::Unknown, Side::Sell, true);
}

#[test]
fn controlled_thirty_minute_sell_expires_without_fill() {
    controlled_fill(OrderKind::Gtd, K::Unknown, Side::Sell, false);
}

fn controlled_fill(kind: OrderKind, initial: K, side: Side, partial_fill: bool) {
    let sell = side == Side::Sell;
    let timed_sell = sell && kind == OrderKind::Gtd;
    let reject = initial == K::Rejected;
    let foreign = !kind.rests() && initial == K::Unknown;
    use myrmeon_core::oms::OrderState;
    let reviewed_at_s = now_ms().unwrap() / 1000;
    let expiration = (kind == OrderKind::Gtd).then_some((reviewed_at_s + 1800) as i64);
    let terms = OrderTerms::new(kind, expiration, kind.rests()).unwrap();
    let fok = kind == OrderKind::Fok;
    let total = Cash::parse(if fok { "2.02" } else { "5.05" }).unwrap();
    const SECRET: &[u8] = b"public-fixture-only";
    let base = claim(kind.rests());
    let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
    let wallet = Wallet::eoa(eoa_address(&key));
    let native = NativeOrder {
        order_type: kind.as_str().into(),
        expiration,
        post_only: kind.rests().then_some(true),
        ..Default::default()
    };
    let (price_str, tick_str, size_str) = if timed_sell {
        ("0.012", "0.001", "15")
    } else {
        ("0.5", "0.01", "10")
    };
    let price = Price::parse(price_str).unwrap();
    let tick = Price::parse(tick_str).unwrap();
    let qty = Qty::parse(size_str).unwrap();
    let state = Arc::new(Mutex::new(VenueState::default()));
    let tx = B256::repeat_byte(0x5a);
    let block = B256::repeat_byte(0x76);
    let clob = TcpListener::bind("127.0.0.1:0").unwrap();
    let clob_addr = clob.local_addr().unwrap();
    let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_addr = rpc.local_addr().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-pm-native-test-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));

    let account = AccountId::new("controlled-wallet").unwrap();
    let quote = AssetId::new("pUSD").unwrap();
    let strategy = StrategyId::new("claims").unwrap();
    let venue = VenueId::new("polymarket").unwrap();
    let timeline = TimelineId::new("controlled").unwrap();
    let run = LogicalRunId::new("claims-test").unwrap();
    let scope = format!("polymarket-{}", base.instrument);
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "controlled",
            "local-risk",
            Mode::LiveControlled,
            "polymarket",
            account.as_str(),
            base.instrument.as_str(),
            Product::PredictionClaim,
            &[base.instrument.as_str(), "pUSD"],
        )
        .unwrap(),
        base: AssetId::new(base.instrument.as_str()).unwrap(),
        quote: quote.clone(),
        fee_bps: Bps(100),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(Cash::parse("20").unwrap()),
        client_namespace: "controlled.claims".into(),
        logical_run: run.clone(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&quote, Cash::parse("20").unwrap())
        .unwrap();
    core.allocate(&strategy, &quote, Cash::parse("20").unwrap())
        .unwrap();
    if sell {
        let token = AssetId::new(base.instrument.as_str()).unwrap();
        let inventory = Cash::parse(size_str).unwrap();
        core.install_balance(&token, inventory).unwrap();
        core.allocate_inventory(&strategy, &token, inventory, Cash::parse("4").unwrap())
            .unwrap();
    }
    let make_proposal = |seq: u64, action: Action| {
        let cut = cut_ref(&scope, seq, &timeline).unwrap();
        let trigger = TriggerKey {
            mode: Mode::LiveControlled,
            logical_run: run.clone(),
            scope: ScopeId::new(&scope).unwrap(),
            schedule_digest: Digest::of(b"polymarket native fixture"),
            channel: ChannelId::new("book").unwrap(),
            canonical_occurrence_key: seq.to_string(),
        };
        let key = DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(1),
        };
        proposal_for(
            key,
            trigger,
            cut,
            strategy.clone(),
            run.clone(),
            1,
            0,
            vec![action],
        )
    };
    let place = make_proposal(
        1,
        Action::PlaceNative {
            venue: venue.clone(),
            instrument: base.instrument.clone(),
            product: Product::PredictionClaim,
            side,
            price,
            qty: if kind.rests() { qty } else { Qty::ZERO },
            total_pusd: (!kind.rests()).then_some(total),
            reduce_only: false,
            native_order: native.clone(),
        },
    );
    let mono = MonoTime::new("test-boot", 1_000);
    let approval = core
        .admit_at_trigger_deadline(
            &place,
            &place.cut_ref.logical_time,
            &mono,
            Some(price),
            2_000,
        )
        .unwrap()
        .order_refs
        .remove(0);
    if kind.rests() {
        let order = core.order(&approval.logical_order_id).unwrap();
        assert!(order.buy_budget.is_none());
        let expected = if sell {
            (Cash::ZERO, Cash::parse(size_str).unwrap())
        } else {
            (total, Cash::ZERO)
        };
        assert_eq!((order.reserved_cash, order.reserved_qty), expected);
    }
    let attempt = SendAttemptId::derive(approval.logical_order_id, 1, 0);
    let metadata = B256::from(*approval.logical_order_id.0.as_bytes());
    let fact = TransportFact {
        writer_id: "controlled-socket".into(),
        writer_sequence: 1,
        attempt_id: attempt,
        logical_order_id: approval.logical_order_id,
        kind: TransportKind::WriterStarted,
        wire_digest: Digest::of(b"fixture"),
        clock: mono.clone(),
        causal_ref: None,
    };
    core.install_transport_fact(&fact, &place.cut_ref.logical_time, &mono)
        .unwrap();

    let (clob_stop, clob_thread) = serve(clob, {
        let claim = base.clone();
        let key = key.clone();
        let state = state.clone();
        move |tcp| {
            let mut tls = peer(tcp);
            let (head, path, body) = read_request(&mut tls);
            let method = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let timestamp = header(&head, "poly_timestamp").unwrap().parse().unwrap();
            let target = path.split('?').next().unwrap();
            assert_eq!(header(&head, "poly_api_key"), Some(OWNER));
            assert_eq!(
                header(&head, "poly_address"),
                Some(wallet.signer.to_checksum(None).as_str())
            );
            assert_eq!(
                header(&head, "poly_signature"),
                Some(
                    l2_signature(SECRET, timestamp, method, target, &body)
                        .unwrap()
                        .as_str()
                )
            );
            let mut state = state.lock().unwrap();
            let response = match (method, target) {
                ("POST", "/order") => {
                    let order = Json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
                    assert_eq!(order.str_field("orderType"), Ok(kind.as_str()));
                    assert_eq!(
                        order.get("postOnly").and_then(Json::as_bool),
                        Some(kind.rests())
                    );
                    let wire = order.get("order").unwrap();
                    assert_eq!(wire.str_field("side"), Ok(side.as_str()));
                    assert_eq!(wire.str_field("tokenId"), Ok(claim.asset_id.as_str()));
                    assert_eq!(
                        wire.str_field("makerAmount"),
                        Ok(if timed_sell { "15000000" } else if sell { "10000000" } else if fok { "2000000" } else { "5000000" })
                    );
                    assert_eq!(
                        wire.str_field("takerAmount"),
                        Ok(if timed_sell { "180000" } else if sell { "5000000" } else if fok { "4000000" } else { "10000000" })
                    );
                    assert_eq!(
                        wire.str_field("expiration"),
                        Ok(terms.expiration_s.to_string().as_str())
                    );
                    assert_eq!(
                        wire.str_field("metadata"),
                        Ok(format!("{metadata:#x}").as_str())
                    );
                    let expected = signed_order_for_intent(
                        &claim,
                        if kind.rests() {
                            OrderTarget::Shares(side, qty)
                        } else {
                            OrderTarget::BuyCollateral(
                                Cash::parse(if fok { "2" } else { "5" }).unwrap(),
                            )
                        },
                        price,
                        tick,
                        u64::from_be_bytes(attempt.0.as_bytes()[..8].try_into().unwrap()) >> 11,
                        wire.str_field("timestamp").unwrap().parse().unwrap(),
                        OWNER,
                        &key,
                        wallet,
                        metadata,
                        terms,
                    )
                    .unwrap();
                    assert_eq!(body, expected.body.as_bytes());
                    state.hash = Some(expected.order_hash.parse().unwrap());
                    state.metadata = metadata;
                    state.posts += 1;
                    if foreign {
                        state.matched = true;
                        let reply=Json::object().set("success",Json::Bool(false)).set("orderID",text(B256::repeat_byte(0x77))).set("errorMsg",Json::str("order couldn't be fully filled. FOK orders are fully filled or killed."));
                        respond(&mut tls, "200 OK", &reply.canonical_string());
                    } else if !kind.rests() {
                        if reject {
                            respond(
                                &mut tls,
                                "400 Bad Request",
                                r#"{"error":"order couldn't be fully filled. FOK orders are fully filled or killed."}"#,
                            );
                        } else {
                            state.matched = true;
                            let reply = Json::object()
                                .set("success", Json::Bool(true))
                                .set("status", Json::str("matched"))
                                .set("orderID", text(state.hash.unwrap()))
                                .set("transactionsHashes", Json::array(vec![text(tx)]));
                            respond(&mut tls, "200 OK", &reply.canonical_string());
                        }
                    }
                    return; // Resting orders deliberately lose the placement response.
                }
                ("GET", "/data/trades") => {
                    assert!(path.contains(&format!("market={}", claim.condition)));
                    let maker = Json::object().set("order_id", text(state.hash.unwrap()));
                    let trade = Json::object()
                        .set("maker_orders", Json::array(vec![maker]))
                        .set("transaction_hash", text(tx));
                    Json::object()
                        .set(
                            "data",
                            Json::array(if foreign && state.gets == 1 {
                                vec![]
                            } else {
                                vec![trade]
                            }),
                        )
                        .set("next_cursor", Json::str("LTE="))
                }
                ("GET", target) => {
                    let hash = state.hash.unwrap();
                    assert_eq!(target, format!("/data/order/{hash:#x}"));
                    state.gets += 1;
                    Json::object()
                        .set("id", text(hash))
                        .set(
                            "owner",
                            Json::str(if foreign && state.gets == 1 {
                                "foreign"
                            } else {
                                OWNER
                            }),
                        )
                        .set("maker_address", text(wallet.funder))
                        .set("market", Json::str(&claim.condition))
                        .set("asset_id", Json::str(&claim.asset_id))
                        .set("side", Json::str(side.as_str()))
                        .set("order_type", Json::str(kind.as_str()))
                        .set("expiration", Json::str(terms.expiration_s.to_string()))
                        .set("original_size", Json::str(size_str))
                        .set("price", Json::str(price_str))
                        .set(
                            "size_matched",
                            Json::str(if state.matched { "4" } else { "0" }),
                        )
                        .set(
                            "status",
                            Json::str(if !kind.rests() {
                                "MATCHED"
                            } else if timed_sell && state.venue_time_s >= terms.expiration_s {
                                "EXPIRED"
                            } else if state.cancels == 0 {
                                "LIVE"
                            } else {
                                "CANCELED"
                            }),
                        )
                }
                ("DELETE", "/order") => {
                    let hash = state.hash.unwrap();
                    assert_eq!(body, format!(r#"{{"orderID":"{hash:#x}"}}"#).as_bytes());
                    state.cancels += 1;
                    Json::object()
                        .set("canceled", Json::array(vec![text(hash)]))
                        .set("not_canceled", Json::object())
                }
                _ => panic!("unexpected CLOB request {method} {path}"),
            };
            respond(&mut tls, "200 OK", &response.canonical_string());
        }
    });

    let (rpc_stop, rpc_thread) = serve(rpc, {
        let claim = base.clone();
        let state = state.clone();
        move |mut tcp| {
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (_, _, request) = read_request(&mut tcp);
            let request = Json::parse(std::str::from_utf8(&request).unwrap()).unwrap();
            let params = request.get("params").unwrap().as_array().unwrap();
            let state = state.lock().unwrap();
            let result = match request.str_field("method").unwrap() {
                "eth_chainId" => Json::str("0x89"),
                "eth_getBlockByNumber" => {
                    let previous = params[0].as_str() == Some("finalized") && !state.finalized;
                    Json::object()
                        .set("number", Json::str(if previous { "0x63" } else { "0x64" }))
                        .set(
                            "hash",
                            text(if previous {
                                B256::repeat_byte(0x34)
                            } else {
                                block
                            }),
                        )
                        .set("timestamp", Json::str("0x6553f100"))
                }
                "eth_getTransactionReceipt" => {
                    assert_eq!(params.as_slice(), &[text(tx)]);
                    let body = (
                        U256::from(u8::from(sell)),
                        U256::from(if kind.rests() { 17 } else { 512 }),
                        U256::from(if sell { 4_000_000 } else { 2_000_000 }),
                        U256::from(if timed_sell { 48_000 } else if sell { 2_000_000 } else { 4_000_000 }),
                        U256::from(if timed_sell { 0 } else { 10_000 }),
                        B256::ZERO,
                        state.metadata,
                    )
                        .abi_encode_params();
                    let root = Json::object()
                        .set("transactionHash", text(tx))
                        .set("blockHash", text(block))
                        .set("blockNumber", Json::str("0x64"));
                    let log = root.clone().set("address", Json::str(claim.route().unwrap().exchange))
                        .set("logIndex", Json::str("0x5")).set("removed", Json::Bool(false))
                        .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(body))))
                        .set("topics", Json::array(vec![
                            text(keccak256(b"OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)")),
                            text(state.hash.unwrap()), text(B256::right_padding_from(&wallet.funder.abi_encode())), text(B256::ZERO),
                        ]));
                    root.set("status", Json::str("0x1"))
                        .set("logs", Json::array(vec![log]))
                }
                method => panic!("unexpected RPC request {method}"),
            };
            let reply = Json::object()
                .set("jsonrpc", Json::str("2.0"))
                .set("id", request.get("id").unwrap().clone())
                .set("result", result);
            respond(&mut tcp, "200 OK", &reply.canonical_string());
        }
    });

    let (reports, observed) = mpsc::channel();
    let new_transport = || Transport {
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        addr: clob_addr.to_string(),
        capability: "loopback".into(),
        stream: Mutex::new(None),
        client: Arc::new(Client {
            rolling_claims: Default::default(),
            live: false,
            credential: None,
            clob: Clob::controlled(
                clob_addr,
                include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
                wallet.signer.to_checksum(None),
                OWNER.into(),
                SECRET.to_vec(),
                "controlled".into(),
                Duration::from_secs(5),
            )
            .unwrap(),
            rpc_url: format!("http://{rpc_addr}/"),
            rpc: ureq::Agent::new_with_defaults(),
            key: key.clone(),
            wallet,
            venue: venue.clone(),
            account: account.clone(),
            timeline: timeline.clone(),
            claims: BTreeMap::from([(base.instrument.clone(), (base.clone(), tick))]),
            claim_fees: Default::default(),
            rules: Default::default(),
            fee_bps: Bps(100),
            order_identities: dir.clone(),
            sink: Arc::new({
                let tx = reports.clone();
                move |e| tx.send(e).is_ok()
            }),
            stopping: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            capacity: 4,
            poll: Duration::from_millis(15),
            hints: None,
            rate_until: Mutex::new(None),
        }),
    };
    let mut write = |op: &mut dyn FnMut() -> io::Result<usize>| op();
    let request = protocol::approved_venue_order(&approval, &attempt.hex());
    // Durable state before any POST acknowledgement or venue report reaches
    // the Core: this is the Journal the recovery sees after such a crash.
    let pre_report_core = core.clone();
    let transport = new_transport();
    if kind == OrderKind::Gtc && side == Side::Buy {
        let change = |raw, at| crate::polymarket::feed::tick_event(market(true), raw, at);
        transport.observe_ticks(&[change("1e-9", 1)]);
        let refused = transport.send_order(&request, &mut |_| panic!("unexpected write")).unwrap_err();
        assert!(refused.to_string().contains("new_tick_size=1e-9"), "{refused}");
        transport.observe_ticks(&[change("0.010000000", 2)]);
    }
    transport.send_order(&request, &mut write).unwrap();
    let original = transport.client.clone();
    let first = receive(&observed);
    if !kind.rests() {
        let logical = &place.cut_ref.logical_time;
        assert_eq!(first.kind, initial);
        assert_eq!(
            first.venue_order_id,
            format!("{:#x}", state.lock().unwrap().hash.unwrap())
        );
        core.apply_report(&first, logical, &mono).unwrap();
        if foreign {
            match observed.recv_timeout(Duration::from_secs(8)).unwrap() {
                VenueAdapterEvent::Error { detail, .. } => {
                    assert!(detail.contains("another order or market"))
                }
                other => panic!("unexpected foreign evidence {other:?}"),
            }
            let ack = receive(&observed);
            assert_eq!(ack.kind, K::Accepted);
            assert_eq!(ack.venue_order_id, first.venue_order_id);
            core.apply_report(&ack, logical, &mono).unwrap();
        }
        if !reject {
            assert_eq!(
                core.order(&approval.logical_order_id)
                    .unwrap()
                    .reserved_cash,
                total
            );
            assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
            state.lock().unwrap().finalized = true;
            if !foreign {
                // The report channel has not delivered the fill/terminal yet:
                // simulate recovery from the durable Accepted observation only.
                let report = transport.client.recovery_evidence_report(&pre_report_core).unwrap();
                assert!(report.order_coverage_complete);
                assert!(report.issues.is_empty());
                assert_eq!(report.orders.len(), 1);
                assert_eq!(
                    report.orders[0].state,
                    crate::recovery::RecoveryOrderState::Terminal
                );
                assert!(report.orders[0].is_resolved());
                let evidence = &report.evidence;
                assert_eq!(evidence.trades.len(), 1);
                assert_eq!(
                    evidence.trades[0].native_trade_id,
                    format!("137:{tx:#x}:5")
                );
                assert_eq!(
                    evidence.trades[0].client_order_id,
                    approval.client_order_id.as_str()
                );
                assert_eq!(evidence.trades[0].qty, Qty::parse("4").unwrap());
                assert_eq!(evidence.terminals.len(), 1);
                assert_eq!(
                    evidence.terminals[0].report.kind,
                    if fok { K::FilledCumulative } else { K::Canceled }
                );
                assert_eq!(
                    evidence.terminals[0].cumulative_qty,
                    evidence.trades[0].qty
                );
                assert!(evidence.account.is_none());

                // Recovery installs the independent fills, then accepts the
                // formal CLOB terminal through its existing cumulative/identity
                // checks. In particular FilledCumulative completes a budget FOK.
                let mut recovered = pre_report_core.clone();
                let now = jsonutil::now_ns();
                let logical = LogicalTime::new(timeline.clone(), now);
                let mono = MonoTime::new("recovery-evidence-test", 1);
                let outcome = crate::recovery::reconcile_observed_trades(
                    &mut recovered,
                    &evidence.trades,
                    &timeline,
                    "recovery-evidence-test",
                    now,
                    1,
                )
                .unwrap();
                assert_eq!(outcome.installed_fills.len(), 1);
                crate::recovery::RecoveryKernel::reconcile_terminal(
                    &mut recovered,
                    &evidence.terminals[0],
                    &logical,
                    &mono,
                )
                .unwrap();
                let terminal = recovered.order(&approval.logical_order_id).unwrap();
                assert_eq!(
                    terminal.state,
                    if fok { OrderState::Filled } else { OrderState::Canceled }
                );
                assert_eq!(terminal.filled_qty, Cash::parse("4").unwrap());
                assert!(!terminal.is_open());
            }
            let fill = receive(&observed);
            assert_eq!(
                (fill.kind, fill.qty, fill.gross_quote),
                (
                    K::PartiallyFilled,
                    Qty::parse("4").unwrap(),
                    Some(Cash::parse("2").unwrap())
                )
            );
            let end = receive(&observed);
            assert_eq!(
                end.kind,
                if fok {
                    K::FilledCumulative
                } else {
                    K::Canceled
                }
            );
            assert_eq!(end.qty, fill.qty);
            for row in [&fill, &end, &fill, &end] {
                core.apply_report(row, logical, &mono).unwrap();
            }
        }
        let order = core.order(&approval.logical_order_id).unwrap();
        assert_eq!(
            order.state,
            if reject {
                OrderState::Rejected
            } else if fok {
                OrderState::Filled
            } else {
                OrderState::Canceled
            }
        );
        assert_eq!(order.fills.len(), usize::from(!reject));
        assert_eq!(order.reserved_cash, Cash::ZERO);
        assert_eq!(
            order.released,
            if reject {
                total
            } else {
                Cash::parse(if fok { "0.01" } else { "3.04" }).unwrap()
            }
        );
        assert!(observed.recv_timeout(Duration::from_millis(100)).is_err());
        drop(transport);
        clob_stop.send(()).unwrap();
        rpc_stop.send(()).unwrap();
        clob_thread.join().unwrap();
        rpc_thread.join().unwrap();
        let state = state.lock().unwrap();
        assert_eq!((state.posts, state.cancels), (1, 0));
        assert_eq!(state.gets == 0, reject);
        std::fs::remove_file(original.identity_path(metadata)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        return;
    }
    assert_eq!(first.kind, K::Unknown);
    let hash = first.venue_order_id;
    assert_eq!(
        transport
            .client
            .prepared_identity(
                metadata,
                approval.client_order_id.as_str(),
                &base.instrument
            )
            .unwrap(),
        Some(hash.parse().unwrap())
    );
    drop(transport);
    let deadline = Instant::now() + Duration::from_secs(5);
    while original.active.load(Ordering::Acquire) != 0 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    while observed.try_recv().is_ok() {}
    // The restarted observer gets the order hash from the durable binding, with no
    // acknowledgement or fills installed in the economic journal.
    let transport = new_transport();
    {
        // A finalized partial fill with a LIVE CLOB order is an explicit OPEN
        // observation, not an unknown open order.
        let mut state = state.lock().unwrap();
        state.matched = true;
        state.finalized = true;
    }
    let open_report = transport.client.recovery_evidence_report(&core).unwrap();
    assert!(open_report.order_coverage_complete);
    assert!(open_report.issues.is_empty());
    assert_eq!(open_report.orders.len(), 1);
    assert_eq!(
        open_report.orders[0].state,
        crate::recovery::RecoveryOrderState::Open
    );
    assert_eq!(
        open_report.orders[0].client_order_id,
        approval.client_order_id.as_str()
    );
    assert_eq!(open_report.orders[0].native_trade_ids, vec![format!("137:{tx:#x}:5")]);
    assert_eq!(open_report.evidence.trades.len(), 1);
    assert!(open_report.evidence.terminals.is_empty());
    assert!(open_report.evidence.account.is_none());
    {
        let mut state = state.lock().unwrap();
        state.matched = false;
        state.finalized = false;
    }
    assert!(transport.send_order(&request, &mut write).is_err());
    transport.observe_ticks(&[crate::polymarket::feed::tick_event(market(true), "1e-10", 3)]);
    transport.resume_observations(&core).unwrap();
    let ack = receive(&observed);
    assert_eq!(
        (ack.kind, ack.venue_order_id.as_str()),
        (K::Accepted, hash.as_str())
    );
    if timed_sell {
        let logical = &place.cut_ref.logical_time;
        core.apply_report(&ack, logical, &mono).unwrap();
        let order_id = &approval.logical_order_id;
        let token = AssetId::new(base.instrument.as_str()).unwrap();
        let fill = partial_fill.then(|| {
            let mut venue = state.lock().unwrap();
            venue.matched = true;
            venue.finalized = true;
            drop(venue);
            let fill = receive(&observed);
            assert_eq!(fill.kind, K::PartiallyFilled);
            assert_eq!(fill.qty, Qty::parse("4").unwrap());
            assert_eq!(fill.gross_quote, Some(Cash::parse("0.048").unwrap()));
            core.apply_report(&fill, logical, &mono).unwrap();
            fill
        });
        let remaining = Cash::parse(if partial_fill { "11" } else { "15" }).unwrap();
        state.lock().unwrap().venue_time_s = reviewed_at_s + 1799;
        assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
        assert_eq!(core.order(order_id).unwrap().reserved_qty, remaining);
        assert_eq!(core.ledger().strategy(&strategy).unwrap().assets.balance(&token).free, Cash::ZERO);
        state.lock().unwrap().venue_time_s = reviewed_at_s + 1800;
        let end = receive(&observed);
        assert_eq!(end.kind, K::Expired);
        assert_eq!(end.venue_order_id, hash);
        assert_eq!(end.qty, fill.as_ref().map_or(Qty::ZERO, |f| f.qty));
        core.apply_report(&end, logical, &mono).unwrap();
        if let Some(fill) = fill {
            core.apply_report(&fill, logical, &mono).unwrap();
        }
        core.apply_report(&end, logical, &mono).unwrap();
        let settled = core.order(order_id).unwrap();
        assert_eq!(settled.state, OrderState::Expired);
        assert_eq!(settled.fills.len(), usize::from(partial_fill));
        assert_eq!(settled.reserved_qty, Cash::ZERO);
        assert_eq!(settled.released, remaining);
        assert_eq!(core.ledger().strategy(&strategy).unwrap().assets.balance(&token).free, remaining);
        let venue = state.lock().unwrap();
        assert_eq!((venue.posts, venue.cancels), (1, 0));
        drop(venue);
        drop(transport);
        clob_stop.send(()).unwrap();
        rpc_stop.send(()).unwrap();
        clob_thread.join().unwrap();
        rpc_thread.join().unwrap();
        std::fs::remove_file(original.identity_path(metadata)).unwrap();
        std::fs::remove_dir(dir).unwrap();
        return;
    }
    state.lock().unwrap().matched = true;
    assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
    state.lock().unwrap().finalized = true;
    let fill = receive(&observed);
    assert_eq!(
        (fill.kind, fill.qty, fill.gross_quote),
        (
            K::PartiallyFilled,
            Qty::parse("4").unwrap(),
            Some(Cash::parse("2").unwrap())
        )
    );
    assert!(observed.recv_timeout(Duration::from_millis(120)).is_err());
    assert_eq!(fill.fee_asset, quote);
    assert_eq!(fill.fee, Cash::parse("0.01").unwrap());
    let cancel = make_proposal(
        2,
        Action::Cancel {
            venue,
            instrument: base.instrument.clone(),
            target: approval.logical_order_id,
        },
    );
    let mut lanes = MultiDomain::new("controlled-cancel", timeline.clone()).unwrap();
    let domain = lanes.install_core_lane(core).unwrap();
    lanes
        .install_strategy_authorization(
            &domain,
            StrategyDomainAuthorization::full(strategy.clone()),
        )
        .unwrap();
    let session = AuthenticatedSession::new(strategy, "controlled-cancel", account, 1).unwrap();
    let cancel_at = MonoTime::new("test-boot", 3_000);
    let logical = cancel.cut_ref.logical_time.clone();
    let cancel = lanes
        .admit_authenticated_prices(
            &session,
            &cancel,
            &logical,
            &cancel_at,
            &BTreeMap::new(),
            Some(4_000),
        )
        .unwrap()
        .admission
        .cancel_intents
        .remove(0);
    assert_eq!(cancel.native_order_id(), None);
    for report in [&ack, &fill] {
        lanes
            .apply_report(&domain, report, &logical, &cancel_at)
            .unwrap();
    }
    let order = || &approval.logical_order_id;
    let partial = lanes.lane(&domain).unwrap().core().order(order()).unwrap();
    assert_eq!(
        partial.state,
        myrmeon_core::oms::OrderState::PartiallyFilled
    );
    let remaining = Cash::parse(if sell { "6" } else { "3.04" }).unwrap();
    assert_eq!(
        (partial.reserved_cash, partial.reserved_qty),
        if sell { (Cash::ZERO, remaining) } else { (remaining, Cash::ZERO) }
    );
    transport.send_cancel(&cancel, &mut write).unwrap();
    let end = receive(&observed);
    assert_eq!(
        (end.kind, end.qty, end.venue_order_id.as_str()),
        (K::Canceled, fill.qty, hash.as_str())
    );
    for report in [&end, &fill, &end] {
        lanes
            .apply_report(&domain, report, &logical, &cancel_at)
            .unwrap();
    }
    let settled = lanes.lane(&domain).unwrap().core().order(order()).unwrap();
    assert_eq!(settled.state, myrmeon_core::oms::OrderState::Canceled);
    assert_eq!(
        (settled.fills.len(), settled.reserved_cash, settled.released),
        (1, Cash::ZERO, remaining)
    );
    assert_eq!(settled.reserved_qty, Cash::ZERO);
    assert!(observed.recv_timeout(Duration::from_millis(100)).is_err());
    let state = state.lock().unwrap();
    assert_eq!((state.posts, state.cancels), (1, 1));
    assert!(state.gets >= 3);
    drop(state);
    drop(transport);
    clob_stop.send(()).unwrap();
    rpc_stop.send(()).unwrap();
    clob_thread.join().unwrap();
    rpc_thread.join().unwrap();
    std::fs::remove_file(original.identity_path(metadata)).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn open_cumulative_checks_local_and_recovered_fills_without_false_positives() {
    let trade = |id: &str, qty: &str| (id.to_string(), Cash::parse(qty).unwrap());
    // Lost local fills are still rescued by the finalized venue fills.
    verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::ZERO,
        &[],
        &[trade("venue-fill", "4")],
    )
    .unwrap();
    // The same native fill known locally and recovered from the venue is counted once.
    verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("shared-fill", "4")],
        &[trade("shared-fill", "4")],
    )
    .unwrap();
    // CLOB LIVE cumulative 2 contradicts local filled 4 / local fill 4.
    assert!(verify_open_cumulative(
        Qty::parse("2").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("local-fill", "4")],
        &[trade("venue-fill", "2")],
    )
    .is_err());
    // A local-only fill is not independent proof when the venue query omits it.
    assert!(verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[trade("local-only", "4")],
        &[],
    )
    .is_err());
    // The native-id union must equal the venue cumulative quantity.
    assert!(verify_open_cumulative(
        Qty::parse("3").unwrap(),
        Cash::parse("2").unwrap(),
        &[trade("shared", "2")],
        &[trade("shared", "2"), trade("venue-extra", "2")],
    )
    .is_err());
    // Local total missing its fill detail cannot be treated as proven OPEN.
    assert!(verify_open_cumulative(
        Qty::parse("4").unwrap(),
        Cash::parse("4").unwrap(),
        &[],
        &[trade("venue-fill", "4")],
    )
    .is_err());
}

#[test]
fn recovery_failure_classification_distinguishes_conflict_from_unknown() {
    use crate::recovery::RecoveryOrderState;
    assert_eq!(
        recovery_failure_state(&invalid("CLOB cumulative disagrees with finalized fills")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("conflicting finalized fill")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("no finalized signed order for recovered liability")),
        RecoveryOrderState::Unknown
    );
    assert_eq!(
        recovery_failure_state(&invalid("OPEN CLOB cumulative disagrees with local and recovered fills")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("local fill absent from recovered CLOB trades")),
        RecoveryOrderState::Conflict
    );
    assert_eq!(
        recovery_failure_state(&invalid("recovery fill transaction is not finalized")),
        RecoveryOrderState::Unknown
    );
}

#[test]
fn terminal_reports_respect_all_or_none_and_expiration() {
    let four = Qty::parse("4").unwrap();
    assert_eq!(
        terminal_kind(OrderKind::Fak, OrderStatus::Matched, false, four),
        Ok(K::Canceled)
    );
    assert!(terminal_kind(OrderKind::Fok, OrderStatus::Matched, false, four).is_err());
    assert!(terminal_kind(OrderKind::Fok, OrderStatus::Canceled, false, four).is_err());
    assert_eq!(
        terminal_kind(OrderKind::Fok, OrderStatus::Canceled, false, Qty::ZERO),
        Ok(K::Canceled)
    );
    assert_eq!(
        terminal_kind(OrderKind::Fok, OrderStatus::Matched, true, four),
        Ok(K::FilledCumulative)
    );
    assert_eq!(
        terminal_kind(OrderKind::Gtd, OrderStatus::Expired, false, four),
        Ok(K::Expired)
    );
    assert!(terminal_kind(OrderKind::Gtc, OrderStatus::Matched, false, four).is_err());
}

fn receive(reports: &mpsc::Receiver<VenueAdapterEvent>) -> VenueReport {
    match reports.recv_timeout(Duration::from_secs(8)).unwrap() {
        VenueAdapterEvent::Reports(mut rows) => {
            assert_eq!(rows.len(), 1);
            rows.remove(0)
        }
        e => panic!("unexpected observer event {e:?}"),
    }
}

#[test]
fn finalized_fill_identity_is_independent_of_fifo_position() {
    let row = |height: &str, index: &str, id: &'static str| {
        let block = Json::object().set("height", Json::str(height));
        let log = Json::object().set("log_index", Json::str(index));
        (chain_position(&block, &log).unwrap(), id)
    };
    let rows = vec![row("100", "0", "137:aa:0"), row("99", "10", "137:ff:10"),
        row("99", "2", "137:ff:2"), row("99", "12", "137:bb:12")];
    let expected = ["137:ff:2", "137:ff:10", "137:bb:12", "137:aa:0"];
    assert_eq!(chain_order(rows.clone()).collect::<Vec<_>>(), expected);
    assert_eq!(chain_order(rows.into_iter().rev().collect()).collect::<Vec<_>>(), expected);
}
