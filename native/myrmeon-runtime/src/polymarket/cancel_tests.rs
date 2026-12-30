//! Loopback-only cancellation transport, recovery and writer fixtures.
use super::*;
use crate::gateway::CancelOutcome;
use crate::polymarket::{
    clob::tests::{peer, respond},
    signing::l2_signature,
};
use myrmeon_core::{
    cancel::CancelIntent,
    event::{TransportFact, TransportKind},
    ids::SendAttemptId,
    time::{AuthorityClock, AuthorityClockHandle},
};
use std::{net::TcpListener, sync::Mutex};
use tests::{header, read_request, serve};

const OK: &str = "200 OK";
const ORDER: &str = "GET /data/order/";
const HISTORY: &str = "GET /data/trades?";
const DELETE: &str = "DELETE /order";
const TX: B256 = B256::repeat_byte(0x44);
type Step = (&'static str, &'static str, String);

struct Fixture {
    venue: Arc<Transport>,
    core: EconomicCore,
    #[cfg(feature = "client-range-fixtures")]
    prefix: EconomicCore,
    #[cfg(feature = "client-range-fixtures")]
    clock: AuthorityClockHandle,
    start: TransportFact,
    logical: LogicalTime,
    intent: CancelIntent,
    t: Tracked,
    open: Json,
    clob: TcpListener,
    rpc: TcpListener,
}

impl Fixture {
    fn new(kind: OrderKind, partial: bool) -> Self {
        let clock = AuthorityClockHandle::new("cancel-pm");
        let market = Json::parse(
            r#"{"id":"101","version":"v2","negRisk":false,
            "positionIds":["512","513"],"outcomes":["Up","Down"]}"#,
        )
        .unwrap()
        .set("conditionId", Json::str(format!("0x{:064x}", 512)));
        let claim = market_outcomes(&market).unwrap().remove(0);
        let (_, mut core, approval, logical) = identity_tests::authorize(&clock, &claim, Some(kind), Side::Buy);
        let clob = TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
        let dir = std::env::temp_dir().join(format!("pm-cancel-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        let mut venue = identity_tests::transport(&clob, &claim, dir);
        let client = Arc::get_mut(&mut Arc::get_mut(&mut venue).unwrap().client).unwrap();
        client.rpc_url = format!("http://{}/", rpc.local_addr().unwrap());
        client.rpc = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(2)))
                .build(),
        );
        let id = approval.logical_order_id;
        let mono = clock.now();
        let fact = TransportFact {
            writer_id: "proof-fixture".into(),
            writer_sequence: 1,
            attempt_id: SendAttemptId::derive(id, 1, 0),
            logical_order_id: id,
            kind: TransportKind::WriterStarted,
            wire_digest: Digest::of(b"placement"),
            clock: mono.clone(),
            causal_ref: None,
        };
        core.install_transport_fact(&fact, &logical, &mono).unwrap();
        let (mut t, _) = client.tracked_order(core.order(&id).unwrap()).unwrap();
        t.order = B256::repeat_byte(0x77);
        client.save_identity(&t).unwrap();
        let ack = client.report(&t, K::Accepted, jsonutil::now_ns()).unwrap();
        core.apply_report(&ack, &logical, &mono).unwrap();
        if partial {
            let mut fill = client
                .report(&t, K::PartiallyFilled, 1_700_000_000_000_000_000)
                .unwrap();
            fill.qty = Qty::parse("4").unwrap();
            fill.gross_quote = Some(Cash::parse("2").unwrap());
            fill.price = Price::parse("0.5").unwrap();
            fill.fee = Cash::parse("0.01").unwrap();
            fill.native_trade_id = Some(format!("137:{TX:#x}:5"));
            fill.claim_position = Some(myrmeon_core::event::ClaimPosition {
                height: 100, log_index: 5, block_hash: Digest::from_bytes([0x34; 32]),
            });
            fill.provenance = "polymarket:finalized-polygon-order:header-time".into();
            core.apply_report(&fill, &logical, &mono).unwrap();
        }
        #[cfg(feature = "client-range-fixtures")]
        let prefix = core.clone();
        let rev = Digest::of_json(&core.order(&id).unwrap().to_state_json());
        let intent = core
            .operator_cancel(
                &approval.strategy_instance,
                id,
                core.auth_generation(),
                rev,
                "pm-one",
                Digest::of(b"one request"),
                mono.ticks_ns + 10_000_000_000,
                &logical,
                &mono,
            )
            .unwrap()
            .1
            .unwrap();
        let open = Json::object()
            .set("id", Json::str(format!("{:#x}", t.order)))
            .set("owner", Json::str(OWNER))
            .set("maker_address", Json::str(format!("{:#x}", client.wallet.funder)))
            .set("market", Json::str(&claim.condition))
            .set("asset_id", Json::str(&claim.asset_id))
            .set("side", Json::str("BUY"))
            .set("order_type", Json::str(kind.as_str()))
            .set("expiration", Json::str(t.terms.expiration_s.to_string()))
            .set("original_size", Json::str("10"))
            .set("price", Json::str("0.5"))
            .set("size_matched", Json::str(if partial { "4" } else { "0" }))
            .set("status", Json::str("LIVE"))
            .set(
                "associate_trades",
                Json::array(if partial { vec![Json::str("trade-1")] } else { vec![] }),
            );
        Self {
            venue,
            core,
            #[cfg(feature = "client-range-fixtures")]
            prefix,
            #[cfg(feature = "client-range-fixtures")]
            clock,
            start: fact,
            logical,
            intent,
            t,
            open,
            clob,
            rpc,
        }
    }

    fn restored(&self, outcome: TransportKind) -> EconomicCore {
        let mut core = self.core.clone();
        for (offset, kind) in [TransportKind::CancelWriterStarted, outcome].into_iter().enumerate() {
            let fact = TransportFact {
                writer_sequence: 2 + offset as u64,
                attempt_id: self.intent.attempt(),
                kind,
                wire_digest: self.intent.attempt().0,
                ..self.start.clone()
            };
            core.install_transport_fact(&fact, &self.logical, &fact.clock).unwrap();
        }
        EconomicCore::from_state_json(&core.to_state_json()).unwrap()
    }

    fn refusal(&self) -> String {
        format!(
            r#"{{"canceled":[],"not_canceled":{{"{:#x}":"not canceled"}}}}"#,
            self.t.order
        )
    }

    fn delete(&self) -> io::Result<CancelOutcome> {
        self.venue.cancel_outcome(&self.intent, &mut |op| op())
    }

    fn verify(&self) -> Option<Qty> {
        self.venue.refused_cancel_open(&self.intent)
    }

    fn ready(&self) -> Arc<cancel::Registration> {
        let guard = cancel::Registration::new(&self.venue.client, &self.t, None).unwrap();
        let qty = Qty::parse(self.open.str_field("size_matched").unwrap()).unwrap();
        publish(&guard, qty, OrderStatus::Open);
        Arc::new(guard)
    }

    fn scripted(&self, steps: Vec<Step>, race: Option<Arc<cancel::Registration>>, op: impl FnOnce()) {
        let remaining = Arc::new(Mutex::new(std::collections::VecDeque::from(steps)));
        let script = remaining.clone();
        let hash = self.t.order;
        let order_path = format!("/data/order/{hash:#x}");
        let maker = self.venue.client.wallet.funder;
        let market = self.t.claim.condition.clone();
        let (stop, server) = serve(self.clob.try_clone().unwrap(), move |tcp| {
            tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut stream = peer(tcp);
            let (head, path, body) = read_request(&mut stream);
            let method = head.split_whitespace().next().unwrap();
            let time = header(&head, "poly_timestamp").unwrap().parse().unwrap();
            let target = path.split('?').next().unwrap();
            assert_eq!(header(&head, "poly_api_key"), Some(OWNER));
            assert_eq!(
                header(&head, "poly_signature"),
                Some(
                    l2_signature(b"public-fixture-only", time, method, target, &body)
                        .unwrap()
                        .as_str()
                )
            );
            let (expected, status, reply) = script.lock().unwrap().pop_front().expect("unexpected extra command");
            assert!(head.starts_with(expected), "expected {expected}, got {method} {path}");
            match expected {
                DELETE => assert_eq!(body, format!(r#"{{"orderID":"{hash:#x}"}}"#).as_bytes()),
                ORDER => {
                    assert!(body.is_empty());
                    assert_eq!(path, order_path);
                }
                HISTORY => {
                    assert!(body.is_empty());
                    assert!(path.starts_with(&format!("/data/trades?maker_address={maker:#x}&market={market}")));
                    if let Some(guard) = &race {
                        publish(guard, Qty::ZERO, OrderStatus::Canceled);
                    }
                }
                _ => panic!(),
            }
            if !status.is_empty() {
                respond(&mut stream, status, &reply);
            }
        });
        op();
        let _ = stop.send(());
        server.join().unwrap();
        assert!(remaining.lock().unwrap().is_empty(), "expected request not made");
        // The peer configured its own listener handle. Make this handle's
        // postcondition probe nonblocking too, including on Windows.
        self.clob.set_nonblocking(true).unwrap();
        assert_eq!(self.clob.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.venue.client.identity_path(self.t.metadata));
        let _ = std::fs::remove_dir(&self.venue.client.order_identities);
    }
}

fn publish(guard: &cancel::Registration, qty: Qty, status: OrderStatus) {
    let mut bounds = RestingConstraints::default();
    bounds.observe(qty, status).unwrap();
    let mut evidence = QueryEvidence::default();
    evidence.status_terminal = status != OrderStatus::Open;
    evidence.booked_qty = qty;
    evidence.qty = Some(qty);
    guard.finish(&bounds, &evidence, true);
}

fn order(row: &Json) -> Step {
    (ORDER, OK, row.canonical_string())
}
fn page(rows: Vec<Json>, next: &str) -> Step {
    (
        HISTORY,
        OK,
        Json::object()
            .set("data", Json::array(rows))
            .set("next_cursor", Json::str(next))
            .canonical_string(),
    )
}
fn empty() -> Step {
    page(vec![], "LTE=")
}

#[test]
fn one_delete_requires_exact_fresh_unambiguous_reply() {
    let f = Fixture::new(OrderKind::Gtc, false);
    let id = format!("{:#x}", f.t.order);
    let valid = f.refusal();
    let ok = format!(r#"{{"canceled":["{id}"],"not_canceled":{{}}}}"#);
    for (status, body, result) in [
        (OK, ok, Some(CancelOutcome::HandedOff)),
        (OK, valid.clone(), Some(CancelOutcome::Refused)),
        ("400 Bad Request", valid.clone(), None),
        (OK, valid.replace(&id, &format!("{:#x}", B256::repeat_byte(3))), None),
        (OK, valid.replace("not canceled", "  "), None),
        (OK, valid.replace("\"not canceled\"", "true"), None),
        (OK, valid.replace("[]", &format!(r#"["{id}"]"#)), None),
        (OK, valid.replace("[]", "[],\"error\":true"), None),
        (OK, valid.replace("[]", "[],\"canceled\":[]"), None),
        (OK, valid.replace(&id, &format!(r#"{id}":"first","{id}"#)), None),
        (OK, valid.replace(&id, &format!(r#"other":"first","{id}"#)), None),
        (OK, r#"{"canceled":[],"not_canceled":{}}"#.to_string(), None),
        ("", String::new(), None),
    ] {
        f.scripted(vec![(DELETE, status, body)], None, || {
            assert_eq!(f.delete().ok(), result)
        });
    }
    f.scripted(vec![(DELETE, OK, valid)], None, || {
        assert!(f.venue.send_cancel(&f.intent, &mut |op| op()).is_err());
    });
}

#[test]
fn active_resting_monitor_and_fresh_zero_open_after_one_refusal() {
    let f = Fixture::new(OrderKind::Gtc, false);
    assert_eq!(f.verify(), None);
    let client = &f.venue.client;
    let (tracked, accepted) = client.tracked_order(f.intent.original_order().unwrap()).unwrap();
    f.scripted(
        vec![
            order(&f.open),
            (DELETE, OK, f.refusal()),
            order(&f.open),
            empty(),
            order(&f.open),
        ],
        None,
        || {
            Client::schedule(
                &f.venue.scheduler,
                client.reserve().unwrap(),
                tracked,
                None,
                None,
                accepted,
            );
            let until = Instant::now() + Duration::from_secs(3);
            while client.cancel_monitors.confirmed_open(&f.t, Qty::ZERO).is_err() {
                assert!(Instant::now() < until, "cold monitor never qualified");
                thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(f.delete().unwrap(), CancelOutcome::Refused);
            assert_eq!(f.verify(), Some(Qty::ZERO));
        },
    );
}

#[test]
fn incomplete_or_changed_evidence_never_reopens() {
    let f = Fixture::new(OrderKind::Gtd, false);
    let _guard = f.ready();
    let row = &f.open;
    for (key, value) in [
        ("status", "DELAYED"),
        ("owner", "other"),
        ("id", "wrong"),
        ("maker_address", "wrong"),
        ("order_type", "GTC"),
        ("market", "wrong"),
        ("asset_id", "513"),
        ("side", "SELL"),
        ("price", "0.49"),
        ("expiration", "0"),
        ("original_size", "9"),
        ("size_matched", "10"),
        ("sizeMatched", "1"),
        ("outcome", "Down"),
    ] {
        let reply = row.clone().set(key, Json::str(value));
        f.scripted(vec![order(&reply)], None, || assert_eq!(f.verify(), None, "{key}"));
    }
    let duplicate = row
        .canonical_string()
        .replace("\"status\":", "\"status\":\"CANCELED\",\"status\":");
    let unbooked = h1_tests::trade_row("trade-1", f.t.order, TX);
    for steps in [
        vec![(ORDER, OK, duplicate)],
        vec![(ORDER, "404 Not Found", "{}".into())],
        vec![order(row), (HISTORY, OK, r#"{"data":[]}"#.into())],
        vec![order(row), page(vec![], "A"), page(vec![], "A")],
        vec![order(row), page(vec![], "A"), page(vec![], "B")],
        vec![
            order(row),
            page(vec![unbooked.clone().set("transaction_hash", Json::Null)], "LTE="),
        ],
        vec![
            order(row),
            page(vec![unbooked.clone().set("maker_orders", Json::Null)], "LTE="),
        ],
        vec![order(row), page(vec![unbooked], "LTE=")],
        vec![
            order(row),
            empty(),
            order(&row.clone().set("size_matched", Json::str("1"))),
        ],
        vec![
            order(row),
            empty(),
            order(&row.clone().set("status", Json::str("CANCELED"))),
        ],
        vec![order(row), empty(), (ORDER, "", String::new())],
    ] {
        f.scripted(steps, None, || assert_eq!(f.verify(), None));
    }
    f.scripted(vec![(ORDER, "429 Too Many Requests", "{}".into())], None, || {
        assert_eq!(f.verify(), None);
        assert_eq!(f.verify(), None);
    });
    assert!(f.venue.client.rate_gate_remaining().is_some());
}

#[test]
fn terminal_or_monitor_conflict_outlives_matching_open_rows() {
    let f = Fixture::new(OrderKind::Gtc, false);
    let guard = f.ready();
    let second = f.ready();
    assert_eq!(f.verify(), None);
    drop(second);
    guard.begin(f.t.order);
    assert_eq!(f.verify(), None);
    let mut cold = RestingConstraints::default();
    cold.observe(Qty::ZERO, OrderStatus::Open).unwrap();
    cold.required.insert(TX);
    let mut evidence = QueryEvidence::default();
    evidence.qty = Some(Qty::ZERO);
    guard.finish(&cold, &evidence, true);
    assert_eq!(f.verify(), None);
    publish(&guard, Qty::parse("1").unwrap(), OrderStatus::Open);
    assert_eq!(f.verify(), None);
    publish(&guard, Qty::ZERO, OrderStatus::Open);
    f.scripted(
        vec![order(&f.open), empty(), order(&f.open)],
        Some(guard.clone()),
        || {
            assert_eq!(f.verify(), None);
        },
    );
    publish(&guard, Qty::ZERO, OrderStatus::Open);
    assert_eq!(f.verify(), None);
    drop(guard);
    let guard = f.ready();
    guard.begin(B256::repeat_byte(7));
    guard.begin(f.t.order);
    publish(&guard, Qty::ZERO, OrderStatus::Open);
    assert_eq!(f.verify(), None);
    drop(guard);
    let (_hub, watch) = h1_tests::test_hub();
    let reg = cancel::Registration::new(&f.venue.client, &f.t, Some(watch.clone())).unwrap();
    publish(&reg, Qty::ZERO, OrderStatus::Open);
    assert!(watch.clear_for_cancel_observation());
    let _ = watch.begin_query(Instant::now());
    assert_eq!(f.verify(), None);
}

fn receipt(t: &Tracked, funder: Address, block: B256, fee: u64, index: &str) -> Json {
    use alloy_primitives::{keccak256, U256};
    use alloy_sol_types::SolValue;
    let body = (
        U256::ZERO,
        U256::from(512),
        U256::from(2_000_000),
        U256::from(4_000_000),
        U256::from(fee),
        B256::ZERO,
        t.metadata,
    )
        .abi_encode_params();
    let text = |h: B256| Json::str(format!("{h:#x}"));
    let root = Json::object()
        .set("transactionHash", text(TX))
        .set("blockHash", text(block))
        .set("blockNumber", Json::str("0x64"));
    let log = root
        .clone()
        .set("address", Json::str(t.claim.route().unwrap().exchange))
        .set("logIndex", Json::str(index))
        .set("removed", Json::Bool(false))
        .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(body))))
        .set(
            "topics",
            Json::array(vec![
                text(keccak256(
                    b"OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)",
                )),
                text(t.order),
                text(B256::right_padding_from(&funder.abi_encode())),
                text(B256::ZERO),
            ]),
        );
    root.set("status", Json::str("0x1")).set("logs", Json::array(vec![log]))
}

fn matching_trade(t: &Tracked) -> Json {
    h1_tests::trade_row("trade-1", t.order, TX).set(
        "maker_orders",
        Json::array(vec![Json::object()
            .set("order_id", Json::str(format!("{:#x}", t.order)))
            .set("matched_amount", Json::str("4"))
            .set("price", Json::str("0.5"))]),
    )
}

fn with_receipt(f: &Fixture, fee: u64, index: &str, op: impl FnOnce()) {
    let block = B256::repeat_byte(0x34);
    let witness = receipt(&f.t, f.venue.client.wallet.funder, block, fee, index);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let (stop, server) = serve(f.rpc.try_clone().unwrap(), move |mut tcp| {
        let (head, _, request) = read_request(&mut tcp);
        assert!(head.starts_with("POST / "));
        let request = Json::parse(std::str::from_utf8(&request).unwrap()).unwrap();
        let method = request.str_field("method").unwrap();
        let params = array(&request, "params").unwrap();
        let result = match count.fetch_add(1, Ordering::SeqCst) {
            0 if method == "eth_chainId" && params.is_empty() => Json::str("0x89"),
            1 if method == "eth_getTransactionReceipt" && params == [Json::str(format!("{TX:#x}"))] => {
                witness.clone()
            }
            2 if method == "eth_getBlockByNumber" && params == [Json::str("finalized"), Json::Bool(false)] => {
                h1_tests::block_json(100, block)
            }
            3 if method == "eth_getBlockByNumber" && params == [Json::str("0x64"), Json::Bool(false)] => {
                h1_tests::block_json(100, block)
            }
            n => panic!("unexpected read-only RPC request {n} {method}"),
        };
        let answer = Json::object()
            .set("jsonrpc", Json::str("2.0"))
            .set("id", Json::int(1))
            .set("result", result);
        respond(&mut tcp, OK, &answer.canonical_string());
    });
    op();
    stop.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[test]
fn paged_gtd_partial_requires_exact_local_and_finalized_trade() {
    let f = Fixture::new(OrderKind::Gtd, true);
    let _guard = f.ready();
    let row = &f.open;
    let qty = Qty::parse("4").unwrap();
    let trade = matching_trade(&f.t);
    for (fee, index, expected) in [(10_000, "0x5", Some(qty)), (11_000, "0x5", None), (10_000, "0x6", None)] {
        with_receipt(&f, fee, index, || {
            let mut reads = vec![order(row), page(vec![], "next/+"), page(vec![trade.clone()], "LTE=")];
            if expected.is_some() {
                reads.push(order(row));
            }
            f.scripted(reads, None, || assert_eq!(f.verify(), expected));
        });
    }
}

#[test]
fn ambiguous_polygon_envelope_cannot_verify_partial() {
    let f = Fixture::new(OrderKind::Gtc, true);
    let _guard = f.ready();
    let trade = matching_trade(&f.t);
    for (status, reply) in [
        (OK, r#"{"jsonrpc":"2.0","id":1,"result":"0x89","error":{"code":1}}"#),
        (OK, r#"{"jsonrpc":"2.0","id":1,"result":"0x89","Result":"0x1"}"#),
        (OK, r#"{"jsonrpc":"2.0","id":1,"result":"0x1","result":"0x89"}"#),
        ("201 Created", r#"{"jsonrpc":"2.0","id":1,"result":"0x89"}"#),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (stop, server) = serve(f.rpc.try_clone().unwrap(), move |mut tcp| {
            let (_, _, request) = read_request(&mut tcp);
            assert_eq!(count.fetch_add(1, Ordering::SeqCst), 0);
            let request = Json::parse(std::str::from_utf8(&request).unwrap()).unwrap();
            assert_eq!(request.str_field("method"), Ok("eth_chainId"));
            respond(&mut tcp, status, reply);
        });
        f.scripted(vec![order(&f.open), page(vec![trade.clone()], "LTE=")], None, || {
            assert_eq!(f.verify(), None)
        });
        stop.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn cold_refusal_requires_strict_fresh_open_and_exact_attempt() {
    use crate::recovery::RecoveryOrderState;
    let f = Fixture::new(OrderKind::Gtc, false);
    let core = f.restored(TransportKind::CancelRefused);
    let read = |core: &EconomicCore| {
        f.venue
            .client
            .recovery_with_resting(core, &MarketCheck::default())
            .unwrap()
    };
    f.scripted(vec![order(&f.open), empty(), order(&f.open)], None, || {
        let (report, _) = read(&core);
        assert_eq!(
            report.refused_cancel_opens,
            BTreeMap::from([(f.t.client_id.clone(), f.intent.attempt())])
        );
    });
    let unknown = f.restored(TransportKind::CancelPossiblySent);
    f.scripted(vec![order(&f.open), empty()], None, || {
        assert!(read(&unknown).0.refused_cancel_opens.is_empty());
    });
    for row in [
        f.open.clone().set("status", Json::str("DELAYED")),
        f.open.clone().set("status", Json::str("UNMATCHED")),
        f.open.clone().set("sizeMatched", Json::str("1")),
        f.open.clone().set("status", Json::str("CANCELED")),
    ] {
        f.scripted(vec![order(&row), empty()], None, || {
            let (report, _) = read(&core);
            assert!(report.refused_cancel_opens.is_empty());
            if row.str_field("status") == Ok("CANCELED") {
                assert_eq!(report.orders[0].state, RecoveryOrderState::Terminal);
                assert_eq!(report.evidence.terminals.len(), 1);
            }
        });
    }
    f.scripted(
        vec![order(&f.open), empty(), (ORDER, "404 Not Found", "{}".into())],
        None,
        || {
            assert!(read(&core).0.refused_cancel_opens.is_empty());
        },
    );
    let terminal = f.open.clone().set("status", Json::str("CANCELED"));
    f.scripted(vec![order(&f.open), empty(), order(&terminal)], None, || {
        let (report, pending) = read(&core);
        assert!(report.refused_cancel_opens.is_empty());
        assert!(!report.orders[0].is_resolved());
        assert!(matches!(
            pending.0[&f.t.client_id].bounds.terminal,
            Some((Qty::ZERO, OrderStatus::Canceled))
        ));
    });
}

#[test]
fn cold_refusal_uses_original_receipts_and_preserves_new_fills() {
    for booked in [false, true] {
        let f = Fixture::new(OrderKind::Gtd, booked);
        let core = f.restored(TransportKind::CancelRefused);
        let open = f
            .open
            .clone()
            .set("size_matched", Json::str("4"))
            .set("associate_trades", Json::array(vec![Json::str("trade-1")]));
        let mut steps = vec![order(&open), page(vec![matching_trade(&f.t)], "LTE=")];
        if booked {
            steps.push(order(&open));
        }
        with_receipt(&f, 10_000, "0x5", || {
            f.scripted(steps, None, || {
                let report = f
                    .venue
                    .client
                    .recovery_evidence_report(&core, &MarketCheck::default())
                    .unwrap();
                assert_eq!(report.evidence.trades.len(), 1);
                assert_eq!(
                    report.refused_cancel_opens.get(&f.t.client_id).copied(),
                    booked.then(|| f.intent.attempt())
                );
            })
        });
    }
}

#[cfg(feature = "client-range-fixtures")]
#[path = "cancel_recovery_tests.rs"]
mod recovery;
