//! A placement response may release a reservation only after binding and delivery.
use super::*;
use crate::{
    gateway::{GatewayEvent, GatewayWriter, GatewayWriterConfig},
    polymarket::{
        clob::tests::{enable_test_write_reuse, peer, request_head, respond},
        signing::SignedOrder,
    },
};
use myrmeon_core::{
    event::TransportKind,
    time::{AuthorityClock, AuthorityClockHandle},
};
use std::{
    io::{Read, Write},
    net::TcpListener,
};

const SHORT: &str = "not enough balance / allowance";
const REFUSAL: &str = r#"{"error":"not enough balance / allowance"}"#;
const ORDER: B256 = B256::repeat_byte(7);

fn id(order: B256) -> Json {
    Json::str(format!("{order:#x}"))
}

fn unknown(status: u16, body: Json) {
    for reused in [false, true] {
        assert_eq!(
            placement_result(ORDER, OrderTerms::FAK, status, &body, reused),
            (K::Unknown, None),
            "{status} {body:?} reused={reused}"
        );
    }
}

#[test]
fn five_short_reasons_require_single_request_or_matching_hash() {
    for (terms, text, tag) in [
        (OrderTerms::FAK, SHORT, "BALANCE_OR_ALLOWANCE"),
        (OrderTerms::new(OrderKind::Gtd, Some(1), false).unwrap(), "invalid expiration", "INVALID_EXPIRATION"),
        (OrderTerms::new(OrderKind::Gtc, None, true).unwrap(), "invalid post-only order: order crosses book", "POST_ONLY_WOULD_CROSS"),
        (OrderTerms::new(OrderKind::Fok, None, false).unwrap(), "order couldn't be fully filled. FOK orders are fully filled or killed.", "FOK_NOT_FILLED"),
        (OrderTerms::FAK, "no orders found to match with FAK order. FAK orders are partially filled or killed if no match is found.", "FAK_NO_MATCH"),
    ] {
        for (status, row) in [
            (400, Json::object().set("error", Json::str(text))),
            (400, Json::object().set("success", Json::Bool(false)).set("error", Json::str(text))),
            (200, Json::object().set("success", Json::Bool(false)).set("errorMsg", Json::str(text))),
        ] {
            let expected = (K::Rejected, Some(format!("polymarket:reject:{status}:{tag}")));
            assert_eq!(placement_result(ORDER, terms, status, &row, false), expected);
            assert_eq!(placement_result(ORDER, terms, status, &row, true), (K::Unknown, None));
            let row = row.set("orderID", id(ORDER));
            for reused in [false, true] {
                assert_eq!(placement_result(ORDER, terms, status, &row, reused), expected);
            }
        }
    }
}

#[test]
fn aliases_and_malformed_present_fields_are_never_absence() {
    for (status, body) in [
        (400, Json::parse(REFUSAL).unwrap()),
        (
            200,
            Json::object()
                .set("success", Json::Bool(false))
                .set("errorMsg", Json::str(SHORT)),
        ),
    ] {
        assert_eq!(
            placement_result(B256::ZERO, OrderTerms::FAK, status, &body, false),
            (K::Unknown, None)
        );
        for malformed in [
            Json::Null,
            Json::int(1),
            Json::object(),
            Json::array(vec![]),
            Json::Bool(false),
            Json::str(""),
            Json::str(" "),
            Json::str("0x07"),
            Json::str(format!("{ORDER:x}")),
            Json::str(format!("{ORDER:#x} ")),
            id(B256::ZERO),
            id(B256::repeat_byte(6)),
        ] {
            unknown(status, body.clone().set("orderID", malformed));
        }
        for flag in [
            Json::Null,
            Json::int(0),
            Json::str("false"),
            Json::Bool(true),
            Json::object(),
            Json::array(vec![]),
        ] {
            unknown(status, body.clone().set("success", flag));
        }
        for key in ["id", "orderId", "order_id", "orderHash", "order", "orderIDs"] {
            let conflicting = body.clone().set(key, id(B256::repeat_byte(9)));
            unknown(status, conflicting.clone());
            unknown(status, conflicting.set("orderID", id(ORDER)));
        }
        for (key, value) in [
            ("status", Json::str("matched")),
            ("status", Json::Null),
            ("transactionsHashes", Json::array(vec![id(ORDER)])),
            ("tradeIDs", Json::array(vec![Json::str("x")])),
            ("takingAmount", Json::str("5")),
            ("makingAmount", Json::str("1")),
            ("results", Json::array(vec![body.clone()])),
            (if status == 400 { "errorMsg" } else { "error" }, Json::str(SHORT)),
        ] {
            unknown(status, body.clone().set("orderID", id(ORDER)).set(key, value));
        }
    }
}

#[test]
fn only_short_single_refusals_can_release() {
    let row = Json::parse(REFUSAL).unwrap();
    for status in [200, 201, 403, 404, 409, 429, 500, 503] {
        unknown(status, row.clone().set("orderID", id(ORDER)));
    }
    for value in [
        Json::str("not enough balance / allowance: spender={exchange}, missing approvals={ids}"),
        Json::str("not enough balance / allowance "),
        Json::str("NOT ENOUGH BALANCE / ALLOWANCE"),
        Json::object()
            .set("message", Json::str(SHORT))
            .set("spender", Json::str("{exchange}"))
            .set("missingApprovals", Json::array(vec![Json::str("{ids}")])),
        Json::array(vec![Json::str(SHORT)]),
    ] {
        unknown(400, row.clone().set("error", value.clone()));
        unknown(
            200,
            Json::object()
                .set("success", Json::Bool(false))
                .set("errorMsg", value)
                .set("orderID", id(ORDER)),
        );
    }
    let per_item = Json::object()
        .set("success", Json::Bool(false))
        .set("errorMsg", Json::str(SHORT))
        .set("orderID", id(ORDER));
    for status in [200, 400] {
        unknown(status, Json::array(vec![per_item.clone()]));
        unknown(status, Json::array(vec![row.clone(), per_item.clone()]));
        unknown(
            status,
            Json::object().set("orders", Json::array(vec![per_item.clone()])),
        );
    }
    unknown(400, per_item);
    unknown(200, Json::object().set("errorMsg", Json::str(SHORT)));
}

#[test]
fn acceptance_requires_a_consistent_success_object() {
    let success = Json::object()
        .set("success", Json::Bool(true))
        .set("orderID", id(ORDER));
    unknown(200, success.clone());
    for status in ["live", "matched", "delayed", "unmatched"] {
        let row = success
            .clone()
            .set("status", Json::str(status))
            .set("errorMsg", Json::str(""))
            .set("transactionsHashes", Json::array(vec![id(B256::repeat_byte(1))]))
            .set("tradeIDs", Json::array(vec![Json::str("t")]))
            .set("makingAmount", Json::str("5"))
            .set("takingAmount", Json::str("10"));
        for reused in [false, true] {
            assert_eq!(
                placement_result(ORDER, OrderTerms::FAK, 200, &row, reused),
                (K::Accepted, None)
            );
        }
        unknown(400, row);
    }
    let live = success.set("status", Json::str("live"));
    for (key, invalid) in [
        ("orderID", Json::Null),
        ("orderID", id(B256::ZERO)),
        ("orderID", id(B256::repeat_byte(9))),
        ("id", id(B256::repeat_byte(9))),
        ("error", Json::str(SHORT)),
        ("errorMsg", Json::str(SHORT)),
        ("status", Json::str("rejected")),
        ("success", Json::str("true")),
        ("transactionsHashes", Json::array(vec![Json::Null])),
        ("transactionsHashes", Json::object()),
        ("tradeIDs", Json::array(vec![Json::int(1)])),
        ("makingAmount", Json::array(vec![])),
    ] {
        unknown(200, live.clone().set(key, invalid));
    }
    unknown(
        200,
        Json::object()
            .set("success", Json::Bool(true))
            .set("status", Json::str("live")),
    );
}

#[test]
fn first_stage_diagnostics_are_bounded() {
    use io::ErrorKind::*;
    for (kind, reason) in [
        (TimedOut, "TIMEOUT"),
        (WouldBlock, "TIMEOUT"),
        (UnexpectedEof, "DISCONNECTED"),
        (ConnectionReset, "DISCONNECTED"),
        (ConnectionAborted, "DISCONNECTED"),
        (InvalidData, "INVALID_RESPONSE"),
        (Other, "READ_ERROR"),
    ] {
        assert_eq!(
            unresolved_reply(&Some(Err(io::Error::new(kind, "private")))),
            format!("polymarket:unresolved:{reason}")
        );
    }
    assert_eq!(
        unresolved_reply(&None),
        "polymarket:unresolved:NO_RESPONSE_HANDLE"
    );
}

fn read_post(tls: &mut impl Read) -> String {
    let head = request_head(tls);
    assert!(head.starts_with("POST /order "));
    let len = head
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().unwrap())
        })
        .unwrap();
    let mut body = vec![0; len];
    tls.read_exact(&mut body).unwrap();
    String::from_utf8(body).unwrap()
}

#[test]
fn reused_tls_refusals_must_match_the_current_post() {
    let examples = Json::parse(include_str!("../../tests/fixtures/polymarket-eoa.json")).unwrap();
    let rows = array(&examples, "examples").unwrap();
    let old = rows[0].str_field("order_hash").unwrap();
    let current = rows[1].str_field("order_hash").unwrap();
    assert_ne!(old, current);
    for (candidate, expected) in [
        (None, K::Unknown),
        (Some(old), K::Unknown),
        (Some(current), K::Rejected),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let clob = Clob::controlled(
            listener.local_addr().unwrap(),
            include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
            rows[0].str_field("maker").unwrap().into(),
            OWNER.into(),
            b"public-fixture-only".to_vec(),
            "fixture".into(),
            Duration::from_secs(3),
        )
        .unwrap();
        enable_test_write_reuse(&clob);
        let first = Json::object()
            .set("success", Json::Bool(true))
            .set("status", Json::str("live"))
            .set("orderID", Json::str(old))
            .canonical_string();
        let mut last = Json::parse(REFUSAL).unwrap();
        if let Some(hash) = candidate {
            last = last.set("orderID", Json::str(hash));
        }
        let server = thread::spawn(move || {
            let mut tls = peer(listener.accept().unwrap().0);
            let first_post = read_post(&mut tls);
            write!(tls, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{first}", first.len()).unwrap();
            tls.flush().unwrap();
            let second_post = read_post(&mut tls);
            respond(&mut tls, "400 Bad Request", &last.canonical_string());
            [first_post, second_post]
        });
        for (index, row) in rows.iter().take(2).enumerate() {
            let order = SignedOrder {
                order_hash: row.str_field("order_hash").unwrap().into(),
                body: row.str_field("body").unwrap().into(),
            };
            let reply = clob
                .submit(&order, 1700000000, &mut |write| write())
                .unwrap()
                .read_placement()
                .unwrap();
            assert_eq!(reply.reused, index == 1);
            assert_eq!(
                placement_result(
                    order.order_hash.parse().unwrap(),
                    OrderTerms::FAK,
                    reply.status,
                    &reply.body,
                    reply.reused
                )
                .0,
                if index == 0 { K::Accepted } else { expected }
            );
        }
        for (index, body) in server.join().unwrap().iter().enumerate() {
            assert_eq!(body, rows[index].str_field("body").unwrap());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Retry,
    Permanent,
    DuplicateKey,
    Zero,
    Prefix,
}

struct Dispatch {
    venue: Arc<Transport>,
    case: Case,
    bytes: AtomicUsize,
}

impl VenueTransport for Dispatch {
    fn endpoint(&self) -> String {
        self.venue.endpoint()
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> io::Result<()> {
        self.venue.send_order(message, &mut |write| {
            let n = match self.case {
                Case::Zero => first(&mut || Ok(0)),
                Case::Prefix if self.bytes.load(Ordering::SeqCst) > 0 => {
                    first(&mut || Err(io::ErrorKind::TimedOut.into()))
                }
                _ => first(write),
            }?;
            self.bytes.fetch_add(n, Ordering::SeqCst);
            Ok(n)
        })
    }
}

fn delivery(case: Case) {
    let clock = AuthorityClockHandle::new("pm4-boot");
    let market = Json::parse(
        r#"{"id":"101","version":"v2","negRisk":false,
        "positionIds":["512","513"],"outcomes":["Up","Down"]}"#,
    )
    .unwrap()
    .set("conditionId", Json::str(format!("0x{:064x}", 512)));
    let claim = market_outcomes(&market).unwrap().remove(0);
    let (_, mut core, approval, logical) = identity_tests::authorize(&clock, &claim, None, Side::Buy);
    let id = approval.logical_order_id;
    let client_id = approval.client_order_id.as_str().to_owned();
    let reserved = core.order(&id).unwrap().reserved_cash;
    assert!(!reserved.is_zero());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = std::env::temp_dir().join(format!(
        "myrmeon-pm4-{}-{}",
        std::process::id(),
        jsonutil::now_ns()
    ));
    std::fs::create_dir(&dir).unwrap();
    let mut venue = identity_tests::transport(&listener, &claim, dir.clone());
    let client = Arc::get_mut(&mut Arc::get_mut(&mut venue).unwrap().client).unwrap();
    let (reports, report_rx) = mpsc::channel();
    let (decision, answer) = mpsc::channel();
    let answer = std::sync::Mutex::new(answer);
    client.sink = Arc::new(move |event| {
        let VenueAdapterEvent::Reports(mut batch) = event else {
            panic!("unexpected follow-up")
        };
        assert_eq!(batch.len(), 1);
        reports.send(batch.pop().unwrap()).unwrap();
        answer
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
    });
    if case == Case::Retry {
        client.poll = Duration::from_millis(1);
    }
    let server = thread::spawn({
        let socket = listener.try_clone().unwrap();
        let wallet = venue.client.wallet;
        let claim = claim.clone();
        move || {
            identity_tests::allowance_read(&mut peer(socket.accept().unwrap().0), &claim, wallet, Side::Buy);
            let mut tls = peer(socket.accept().unwrap().0);
            if matches!(case, Case::Zero | Case::Prefix) {
                match tls.read(&mut [0; 1]) {
                    Ok(0) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                        ) => {}
                    // Windows can abort an incomplete TLS record locally. The
                    // dispatch counter below still requires exactly 0 or 1 byte.
                    #[cfg(windows)]
                    Err(e) if e.kind() == io::ErrorKind::ConnectionAborted
                        && e.raw_os_error() == Some(10053) => {}
                    other => panic!("unexpected application byte {other:?}"),
                }
            } else {
                let post = read_post(&mut tls);
                assert_eq!(Json::parse(&post).unwrap().str_field("orderType").unwrap(), "FAK");
                // The two escaped and literal names are the same JSON key. A
                // last-wins map would turn this into an unambiguous refusal.
                let body = if case == Case::DuplicateKey {
                    r#"{"succe\u0073s":true,"success":false,"error":"not enough balance / allowance"}"#
                } else {
                    REFUSAL
                };
                respond(&mut tls, "400 Bad Request", body);
            }
        }
    });
    let dispatch = Arc::new(Dispatch {
        venue: venue.clone(),
        case,
        bytes: AtomicUsize::new(0),
    });
    let (tx, rx) = mpsc::channel();
    let config = GatewayWriterConfig::new("pm4", Mode::LiveControlled, "pm5-synthetic", venue.endpoint());
    let mut writer = GatewayWriter::spawn(
        config,
        dispatch.clone(),
        clock.clone(),
        Box::new(move |event| {
            tx.send(event).unwrap();
        }),
    );
    assert!(writer.submit(approval, clock.now().ticks_ns));
    writer.shutdown();
    server.join().unwrap();
    let facts: Vec<_> = rx
        .try_iter()
        .map(|e| {
            let GatewayEvent::Fact(fact) = e else {
                panic!("unexpected gateway event")
            };
            core.install_transport_fact(&fact, &logical, &clock.now())
                .unwrap();
            fact.kind
        })
        .collect();
    let bytes = dispatch.bytes.load(Ordering::SeqCst);
    if case == Case::Zero {
        assert_eq!(bytes, 0);
        assert_eq!(facts, [TransportKind::ProvenNotSent]);
        assert!(core.order(&id).unwrap().reserved_cash.is_zero());
        assert_eq!((writer.send_started_count(), writer.sent_count()), (0, 0));
        assert!(venue.drain_reports().unwrap().is_empty());
    } else {
        if case == Case::Prefix {
            assert_eq!(bytes, 1);
            assert_eq!(facts, [TransportKind::WriterStarted, TransportKind::PossiblySent]);
            assert_eq!((writer.send_started_count(), writer.sent_count()), (1, 0));
        } else {
            assert!(bytes > 1);
            assert_eq!(facts, [TransportKind::WriterStarted, TransportKind::HandedOff]);
            assert_eq!((writer.send_started_count(), writer.sent_count()), (1, 1));
        }
        let first = report_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (expected, provenance) = match case {
            Case::Prefix => (K::Unknown, "polymarket:unresolved:NO_RESPONSE_HANDLE"),
            Case::DuplicateKey => (K::Unknown, "polymarket:unresolved:INVALID_RESPONSE"),
            _ => (K::Rejected, "polymarket:reject:400:BALANCE_OR_ALLOWANCE"),
        };
        assert_eq!((first.kind, first.provenance.as_str()), (expected, provenance));
        assert_eq!(first.client_order_id, client_id);
        assert_eq!(venue.client.active.load(Ordering::Acquire), 1);
        assert!(venue.client.reserve().is_err());
        assert_eq!(core.order(&id).unwrap().reserved_cash, reserved);
        let failed_at = Instant::now();
        decision.send(false).unwrap();
        if case == Case::Retry {
            let next = report_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(first, next);
            assert!(failed_at.elapsed() >= Duration::from_millis(50));
            assert_eq!(venue.client.active.load(Ordering::Acquire), 1);
            assert_eq!(core.order(&id).unwrap().reserved_cash, reserved);
            decision.send(true).unwrap();
            assert!(venue.drain_reports().unwrap().is_empty());
            core.apply_report(&next, &logical, &clock.now()).unwrap();
            let settled = core.order(&id).unwrap();
            assert_eq!(settled.state, OrderState::Rejected);
            assert!(settled.reserved_cash.is_zero());
        } else {
            assert_eq!(venue.drain_reports().unwrap(), [client_id]);
            let pending = core.order(&id).unwrap();
            assert_eq!(pending.reserved_cash, reserved);
            assert!(!pending.state.is_terminal());
        }
    }
    assert!(core.order(&id).unwrap().fills.is_empty());
    assert_eq!(venue.client.active.load(Ordering::Acquire), 0);
    assert!(report_rx.try_recv().is_err());
    listener.set_nonblocking(true).unwrap();
    assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn rejected_handoff_retries_the_same_report_once_the_sink_accepts() {
    delivery(Case::Retry);
}

#[test]
fn failed_rejection_delivery_preserves_the_shutdown_obligation() {
    delivery(Case::Permanent);
}

#[test]
fn duplicate_response_fields_cannot_become_a_valid_rejection() {
    delivery(Case::DuplicateKey);
}

#[test]
fn zero_and_one_encrypted_byte_have_distinct_dispositions() {
    delivery(Case::Zero);
    delivery(Case::Prefix);
}
