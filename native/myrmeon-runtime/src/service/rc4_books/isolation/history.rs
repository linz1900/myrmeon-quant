//! The history server receives only the recording peer's three writes. It
//! authenticates native GETs itself and never reads an economic snapshot.
use super::*;
use crate::binance::NativeConfig;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};

#[path = "native_arrays.rs"]
mod native_arrays;

const KEY: &str = "fixture-rc4-history";
const SECRET: &str = "fixture-rc4-history-secret";
const CA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/binance_fixture/ca.der");
const GETS: [(&str, Option<&str>); 6] = [
    ("/api/v3/account", None),
    ("/api/v3/openOrders", None),
    ("/api/v3/myTrades", Some("BTCUSDT")),
    ("/api/v3/myTrades", Some("ETHUSDT")),
    ("/api/v3/openOrders", None),
    ("/api/v3/account", None),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Complete,
    Continuation,
    OmittedTrade,
    Expired,
    FutureOpeningWallet,
    ShortBody,
    WrongUid,
    WrongSymbol,
    ChangedWallet,
    ReplacedOpen,
    OpenCursor,
    OpenUid,
    OpenClock,
    ChangedTradeTime,
    WrongCommission,
    DuplicateUid,
}

fn loopback_tls() -> Arc<ServerConfig> {
    let cert = CertificateDer::from_pem_slice(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/binance_fixture/localhost.pem"
    )))
    .unwrap();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/binance_fixture/localhost-test-key.pem"
    )))
    .unwrap();
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    )
}

// Even an unexpected early refusal must leave a bounded, joinable peer.
fn accept(listener: &TcpListener) -> TcpStream {
    let until = Instant::now() + TIMEOUT;
    loop {
        match listener.accept() {
            Ok((socket, addr)) => {
                assert!(addr.ip().is_loopback());
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                socket.set_write_timeout(Some(TIMEOUT)).unwrap();
                return socket;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(e) => panic!("missing signed history read: {e}"),
        }
    }
}

fn verified_get(
    listener: &TcpListener,
    tls: &Arc<ServerConfig>,
    path: &str,
    page: Option<(&str, &str)>,
) -> StreamOwned<ServerConnection, TcpStream> {
    let (wire, route, params) = signed_get(listener, tls, accept(listener), KEY);
    assert_eq!(route, path);
    let mut params: BTreeMap<_, _> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if let Some((symbol, cursor)) = page {
        assert_eq!(params.remove("symbol"), Some(symbol));
        let origin = if path == "/api/v3/allOrders" {
            "orderId"
        } else {
            "fromId"
        };
        assert_eq!(params.remove(origin), Some(cursor));
        assert_eq!(params.remove("limit"), Some("1000"));
    }
    // No additional filters or cursors are allowed.
    assert!(params.is_empty());
    wire
}

type SignedGet = (
    StreamOwned<ServerConnection, TcpStream>,
    String,
    BTreeMap<String, String>,
);

fn signed_get(
    listener: &TcpListener,
    tls: &Arc<ServerConfig>,
    socket: TcpStream,
    key: &str,
) -> SignedGet {
    let server = ServerConnection::new(tls.clone()).unwrap();
    let mut input = BufReader::new(StreamOwned::new(server, socket));
    let mut line = String::new();
    assert!(input.read_line(&mut line).unwrap() > 0);
    let uri = line
        .strip_prefix("GET ")
        .unwrap()
        .strip_suffix(" HTTP/1.1\r\n")
        .unwrap();
    let (route, query) = uri.split_once('?').unwrap();
    let (payload, signature) = query.rsplit_once("&signature=").unwrap();
    let expected = myrmeon_core::hmac_sha256(SECRET.as_bytes(), payload.as_bytes());
    assert_eq!(signature, myrmeon_core::sha256::hex(&expected));
    let mut params = BTreeMap::new();
    for field in payload.split('&') {
        let (key, value) = field.split_once('=').unwrap();
        assert!(params.insert(key, value).is_none());
    }
    let timestamp = params.remove("timestamp").unwrap().parse::<i64>().unwrap();
    assert!((0..5000).contains(&(jsonutil::now_ns() / 1_000_000 - timestamp)));
    assert_eq!(params.remove("recvWindow"), Some("5000"));
    let route = route.to_owned();
    let params = params
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        assert!(input.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        assert!(headers
            .insert(name.to_ascii_lowercase(), value.trim().to_owned())
            .is_none());
    }
    assert_eq!(headers["x-mbx-apikey"], key);
    assert_eq!(
        headers["host"],
        format!("localhost:{}", listener.local_addr().unwrap().port())
    );
    assert_eq!(headers["content-length"], "0");
    assert!(!headers.contains_key("transfer-encoding"));
    assert!(input.buffer().is_empty());
    (input.into_inner(), route, params)
}

impl Cut {
    fn responses(self, data: PeerInventory) -> [Json; GETS.len()] {
        let PeerInventory {
            wallet,
            orders,
            purchase,
        } = data;
        let wallet = if self == Self::FutureOpeningWallet {
            let future = wallet.int_field("updateTime").unwrap() + 250;
            wallet.set("updateTime", Json::int(future))
        } else {
            wallet
        };
        let at = wallet.int_field("updateTime").unwrap();
        let wallet = wallet.set("historyFromId", Json::int(0)).set(
            "tradeCounts",
            Json::object()
                .set("BTCUSDT", Json::int(0))
                .set("ETHUSDT", Json::int(1)),
        );
        let envelope = Json::object()
            .set("uid", Json::int(7819))
            .set("updateTime", Json::int(at))
            .set("nextCursor", Json::Null);
        let mut closing = orders.clone();
        closing.reverse();
        if self == Self::ReplacedOpen {
            closing[0] = closing[0].clone().set("orderId", Json::int(703));
        }
        let open = envelope
            .clone()
            .set("cursor", Json::Null)
            .set("orders", Json::array(orders));
        let mut final_open = open.clone().set("orders", Json::array(closing));
        let trades = |symbol: &str, rows| {
            envelope
                .clone()
                .set("symbol", Json::str(symbol))
                .set("fromId", Json::int(0))
                .set("limit", Json::int(1000))
                .set("trades", Json::array(rows))
        };
        let mut btc = trades("BTCUSDT", vec![]);
        let mut eth = trades("ETHUSDT", vec![purchase.clone()]);
        let mut after = wallet.clone();
        match self {
            Self::Continuation => btc = btc.set("nextCursor", Json::str("page-2")),
            Self::OmittedTrade => eth = trades("ETHUSDT", vec![]),
            Self::WrongUid => btc = btc.set("uid", Json::int(7820)),
            // Both envelopes remain internally consistent, including the global counts.
            Self::WrongSymbol => std::mem::swap(&mut btc, &mut eth),
            Self::ChangedWallet => after = after.set("makerCommission", Json::int(11)),
            Self::OpenCursor => final_open = final_open.set("nextCursor", Json::str("next")),
            Self::OpenUid => final_open = final_open.set("uid", Json::int(7820)),
            Self::OpenClock => final_open = final_open.set("updateTime", Json::int(at - 1)),
            Self::ChangedTradeTime => {
                // Keep the trade identity, counts and economics intact.
                let time = purchase.int_field("time").unwrap();
                eth = trades("ETHUSDT", vec![purchase.set("time", Json::int(time - 1))]);
            }
            Self::WrongCommission => {
                eth = trades(
                    "ETHUSDT",
                    vec![purchase.set("commission", Json::str("0.02"))],
                );
            }
            _ => {}
        }
        [wallet, open, btc, eth, final_open, after]
    }
}

fn prepare_listener(books: &mut Books) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    books.sim.rt.config.binance = peer_config(
        &books.sim.rt.config.status_file,
        listener.local_addr().unwrap(),
        KEY,
    );
    listener
}

fn peer_config(
    status: &std::path::Path,
    addr: std::net::SocketAddr,
    key: &str,
) -> Option<NativeConfig> {
    assert!(addr.ip().is_loopback());
    let file = status.with_file_name("rc4-history-fixture.json");
    let credentials = Json::object()
        .set("account_scope", Json::str("synthetic"))
        .set("account_uid", Json::int(7819))
        .set("credential_revision", Json::str("test credential revision"))
        .set("api_key", Json::str(key))
        .set("hmac_secret", Json::str(SECRET));
    std::fs::write(&file, credentials.canonical_string()).unwrap();
    NativeConfig::parse(
        &Json::object()
            .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
            .set("addr", Json::str(addr.to_string()))
            .set("ca_der", Json::str(CA))
            .set("fixture_credentials", Json::str(file.to_str().unwrap())),
    )
    .unwrap()
}

fn history_peer<const N: usize>(books: &mut Books, script: [Cut; N]) -> JoinHandle<()> {
    let listener = prepare_listener(books);
    let recorded = books.peer.clone();
    let (purchase_ms, bids_ms) = (books.purchase_ms, books.bids_ms);
    thread::spawn(move || {
        let tls = loopback_tls();
        for cut in script {
            // Sample only after the first authenticated wallet request arrives.
            let mut responses = None;
            for (index, (path, symbol)) in GETS.into_iter().enumerate() {
                let mut stream = verified_get(&listener, &tls, path, symbol.map(|s| (s, "0")));
                let rows = responses.get_or_insert_with(|| {
                    cut.responses(PeerInventory::read(&recorded, purchase_ms, bids_ms))
                });
                if cut == Cut::FutureOpeningWallet {
                    let at = rows[0].int_field("updateTime").unwrap();
                    if index == 1 {
                        // The client has already received the opening wallet.
                        assert!(jsonutil::now_ns() / 1_000_000 < at);
                    } else if index == GETS.len() - 1 {
                        // Let the cut become current before the final reply.
                        let remaining = at - jsonutil::now_ns() / 1_000_000;
                        if remaining >= 0 {
                            assert!(remaining <= 250);
                            thread::sleep(Duration::from_millis(remaining as u64 + 1));
                        }
                        assert!((0..1000).contains(&(jsonutil::now_ns() / 1_000_000 - at)));
                    }
                }
                let mut body = rows[index].canonical_string();
                let mut len = body.len();
                if index == GETS.len() - 1 {
                    match cut {
                        Cut::Expired => thread::sleep(Duration::from_millis(1050)),
                        // Send complete JSON but close one byte short of the promised length.
                        Cut::ShortBody => len += 1,
                        Cut::DuplicateUid => {
                            body.insert_str(1, "\"uid\":7820,");
                            len = body.len();
                        }
                        _ => {}
                    }
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}").unwrap();
                stream.flush().unwrap();
            }
        }
    })
}

fn read_once(books: &mut Books, cut: Cut) -> Result<IndependentSpotEvidence> {
    let peer = history_peer(books, [cut]);
    let result = independent_spot::read_history(&mut books.sim.rt);
    peer.join().unwrap();
    result
}

const CHANGED_TRADES: [Cut; 2] = [Cut::ChangedTradeTime, Cut::WrongCommission];

fn assert_trade_conflict(result: Result<IndependentSpotEvidence>, cut: Cut) {
    assert!(
        matches!(
            result,
            Err(EconError::Conflict {
                what: "SPOT_HISTORY_IDENTITY_CONFLICT"
            })
        ),
        "expected a terminal identity conflict during the {cut:?} read"
    );
}

fn assert_unwritten(books: &mut Books) {
    settle_journal(&mut books.sim);
    assert_eq!(books.sim.rt.core().active_orders().count(), 2);
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
    books.assert_reservations(false);
}

fn refuse_read(cut: Cut) {
    let mut books = Books::unresolved();
    let before = books.sim.rt.core().semantic_digest();
    assert!(read_once(&mut books, cut).is_err(), "accepted {cut:?}");
    assert_eq!(books.sim.rt.core().semantic_digest(), before);
    assert_unwritten(&mut books);
}

fn assert_fresh(books: &Books, proof: &IndependentSpotEvidence) {
    assert!(books.sim.rt.authority.now().ticks_ns < proof.valid_until_mono_ns());
    let age = jsonutil::now_ns() / 1_000_000 - proof.observed_ms();
    assert!((0..1000).contains(&age));
}

#[test]
fn rc4_isolation_signed_history_allows_c_and_replays_without_reviving_authority() {
    let mut books = Books::unresolved();
    let image = books.sim.rt.core().recovery_image().unwrap();
    let proof = read_once(&mut books, Cut::Complete).unwrap();
    assert!(proof.has_history_counts());
    assert_eq!(proof.native_uid(), 7819);
    let sale = admit_c(&mut books, &proof);
    let events = books.sim.ack_events();
    settle_journal(&mut books.sim);
    assert_eq!(
        books.sim.rt.journal.durable_prefix(),
        books.sim.rt.core().seq()
    );
    let digest = books.sim.rt.core().semantic_digest();
    let mono = books.sim.rt.authority.now();
    books
        .sim
        .rt
        .core()
        .verify_independent_spot_sale(&sale, &proof, &mono)
        .unwrap();
    release_c(&mut books, &sale, &proof).unwrap();
    handoff(&mut books.sim, &books.rx, &sale);
    assert_eq!(books.peer.send_calls(), 4);
    books.assert_receipts(Some(&sale));
    books.assert_reservations(true);

    // Inspect only what crossed the Journal wire, including both wallet counts.
    assert_eq!(events.len(), 2);
    let accepted = &events[0];
    let row = accepted.payload.get("independent_spot_sale").unwrap();
    assert_eq!(
        row.str_field("schema"),
        Ok("myrmeon-controlled-independent-spot-sale/2")
    );
    let wallet = row.get("wallet").unwrap();
    assert_eq!(row.get("after"), Some(wallet));
    assert_eq!(wallet.int_field("historyFromId"), Ok(0));
    let counts = wallet.get("tradeCounts").unwrap();
    assert_eq!(counts.int_field("BTCUSDT"), Ok(0));
    assert_eq!(counts.int_field("ETHUSDT"), Ok(1));
    let history = row.get("history").unwrap().as_array().unwrap();
    assert_eq!(history.len(), 2);
    for (page, symbol) in history.iter().zip(["BTCUSDT", "ETHUSDT"]) {
        assert_eq!(page.str_field("symbol"), Ok(symbol));
        assert_eq!(page.int_field("uid"), Ok(7819));
        assert_eq!(page.int_field("updateTime"), wallet.int_field("updateTime"));
        assert_eq!(page.get("nextCursor"), Some(&Json::Null));
        assert_eq!(
            page.get("trades").unwrap().as_array().unwrap().len() as i64,
            counts.int_field(symbol).unwrap()
        );
    }

    // Rehash both wallet counts together so bracket agreement still holds.
    let wrong = wallet
        .clone()
        .set("tradeCounts", counts.clone().set("ETHUSDT", Json::int(0)));
    let mut changed = accepted.clone();
    let moved = row.clone().set("wallet", wrong.clone()).set("after", wrong);
    changed.payload = changed.payload.set("independent_spot_sale", moved);
    changed.payload_digest = Digest::of_json(&changed.payload);
    changed.event_id = changed.compute_event_id();
    let mut replay = EconomicCore::from_recovery_image(image).unwrap();
    let before = replay.semantic_digest();
    assert!(replay.replay_event(&changed).is_err());
    assert_eq!(replay.semantic_digest(), before);
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), digest);
    assert!(replay
        .verify_independent_spot_sale(&sale, &proof, &mono)
        .is_err());
}

#[test]
fn rc4_isolation_signed_history_requires_a_terminal_trade_page() {
    refuse_read(Cut::Continuation);
}

#[test]
fn rc4_isolation_signed_history_requires_every_counted_trade() {
    refuse_read(Cut::OmittedTrade);
}

#[test]
fn rc4_isolation_signed_history_expires_during_the_wallet_bracket() {
    refuse_read(Cut::Expired);
}

#[test]
fn rc4_isolation_signed_history_rejects_a_short_http_body_even_with_valid_json() {
    refuse_read(Cut::ShortBody);
}

#[test]
fn rc4_isolation_signed_history_rejects_a_duplicate_uid_in_the_final_wallet() {
    refuse_read(Cut::DuplicateUid);
}

#[test]
fn rc4_isolation_signed_history_requires_the_expected_uid_on_an_empty_page() {
    refuse_read(Cut::WrongUid);
}

#[test]
fn rc4_isolation_signed_history_rejects_swapped_complete_symbol_pages() {
    refuse_read(Cut::WrongSymbol);
}

#[test]
fn rc4_isolation_signed_history_requires_matching_closing_inventory() {
    for cut in [
        Cut::ReplacedOpen,
        Cut::OpenCursor,
        Cut::OpenUid,
        Cut::OpenClock,
    ] {
        refuse_read(cut);
    }
}

#[test]
fn rc4_isolation_open_replacement_keeps_the_prior_files_and_revokes_admission() {
    check_refused_refresh(Cut::ReplacedOpen);
}

#[test]
fn rc4_isolation_rejects_future_opening_wallet_even_after_clock_catches_up() {
    check_refused_refresh(Cut::FutureOpeningWallet);
}

fn check_refused_refresh(cut: Cut) {
    let mut books = Books::unresolved();
    let retained = read_once(&mut books, Cut::Complete).unwrap();
    let rt = &books.sim.rt;
    let path = rt.config.status_file.with_extension("spot-orders.json");
    let commitment = rt.config.stop_file.with_extension("spot-orders-head");
    let saved = std::fs::read(&path).unwrap();
    let head = std::fs::read(&commitment).unwrap();
    let pin = rt.spot_history_pin.unwrap();
    assert!(read_once(&mut books, cut).is_err(), "accepted {cut:?}");
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(std::fs::read(&commitment).unwrap(), head);
    assert_eq!(books.sim.rt.spot_history_pin, Some(pin));
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_isolation_open_replacement_revokes_parked_sale_before_first_write() {
    check_parked_refresh(|books| assert!(read_once(books, Cut::ReplacedOpen).is_err()));
}

#[test]
fn rc4_isolation_signed_history_requires_matching_wallet_observations() {
    refuse_read(Cut::ChangedWallet);
}

#[test]
fn rc4_isolation_signed_history_complete_but_contradictory_fee_blocks_c() {
    // Without an earlier ordinary scan, the ledger must still reject the fee.
    let mut books = Books::unresolved();
    let proof = read_once(&mut books, Cut::WrongCommission).unwrap();
    assert!(proof.has_history_counts());
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &proof).is_err());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_isolation_signed_history_failed_refresh_invalidates_a_retained_cut_before_admission() {
    refuse_retained(Cut::OmittedTrade);
}

#[test]
fn rc4_isolation_signed_history_newer_complete_trade_page_supersedes_a_retained_cut() {
    refuse_retained(Cut::WrongCommission);
}

fn refuse_retained(next: Cut) {
    let mut books = Books::unresolved();
    let peer = history_peer(&mut books, [Cut::Complete, next]);
    let head = books.sim.rt.core().last_event_id();
    let retained = independent_spot::read_history(&mut books.sim.rt).unwrap();
    let refresh = independent_spot::read_history(&mut books.sim.rt);
    peer.join().unwrap();
    if next == Cut::OmittedTrade {
        assert!(refresh.is_err());
    } else {
        // The second cut is complete, but its new commission contradicts
        // the ledger. The caller must not fall back to the earlier terms.
        let current = refresh.unwrap();
        assert!(current.has_history_counts());
        assert!(current.observed_mono().ticks_ns > retained.observed_mono().ticks_ns);
    }
    assert_eq!(books.sim.rt.core().last_event_id(), head);
    assert_fresh(&books, &retained);
    assert!(try_admit(&mut books, "C", 6, Side::Sell, &retained).is_err());
    assert_unwritten(&mut books);
}

#[test]
fn rc4_isolation_signed_history_failed_refresh_revokes_the_parked_sale() {
    check_parked_refresh(|books| assert!(read_once(books, Cut::OmittedTrade).is_err()));
}

fn execution_gap(books: &mut Books) {
    use crate::service::{execution_gaps, invalidate_execution_gap};
    let rt = &mut books.sim.rt;
    let (_, mut event) = execution_gaps::tests::sample("binance");
    event.continuity.status = myrmeon_core::market::QualityStatus::Gap;
    event.continuity.reason = "missed execution quote".into();
    invalidate_execution_gap(rt, 1, &event);
    assert!(rt.execution_gaps.blocked(&event.binding.instrument));
}

#[test]
fn rc4_isolation_execution_gap_before_ack_spends_the_proof() {
    let mut books = Books::unresolved();
    let proof = read_once(&mut books, Cut::Complete).unwrap();
    let sale = admit_c(&mut books, &proof);
    execution_gap(&mut books);
    settle_journal(&mut books.sim);
    assert_fresh(&books, &proof);
    assert!(release_c(&mut books, &sale, &proof).is_err());
    assert_eq!(books.peer.send_calls(), 3);
    books.assert_receipts(None);
}

#[test]
fn rc4_isolation_execution_gap_before_first_byte_revokes_the_parked_sale() {
    check_parked_refresh(execution_gap);
}

fn check_parked_refresh(refresh: impl FnOnce(&mut Books)) {
    let mut books = Books::unresolved();
    let proof = read_once(&mut books, Cut::Complete).unwrap();
    let sale = approve_c(&mut books, &proof);
    let barrier = books.barrier.clone();
    barrier.arm();
    let parked = Parked(&barrier);
    release_c(&mut books, &sale, &proof).unwrap();
    assert!(barrier.wait_entered(1, TIMEOUT));
    assert_eq!(books.peer.send_calls(), 4);
    books.assert_receipts(None);
    let before = books.sim.rt.core().financial_revision();
    refresh(&mut books);
    assert_eq!(books.sim.rt.core().financial_revision(), before);
    let now = books.sim.rt.authority.now().ticks_ns;
    assert_fresh(&books, &proof);
    assert!(protection::final_write_ready(&books.sim.rt, &sale, now));
    drop(parked);
    let facts = collect_facts(&books.rx, TIMEOUT, |f| !f.is_empty());
    assert_eq!(facts.len(), 1);
    let fact = &facts[0];
    assert_eq!(fact.logical_order_id, sale.logical_order_id);
    assert_eq!(fact.kind, TransportKind::ProvenNotSent);
    assert_eq!(
        fact.wire_digest,
        NotSentReason::RiskRestricted.wire_digest()
    );
    route_fact(&mut books.sim, fact);
    assert_eq!(
        books.sim.rt.journal.durable_prefix(),
        books.sim.rt.core().seq()
    );
    assert_eq!(books.peer.send_calls(), 4);
    books.assert_receipts(None);
    books.assert_reservations(false);
}

#[test]
fn rc4_isolation_signed_history_storage_failure_revokes_parked_sale() {
    use crate::jsonutil::durable_fault::{during, Step};
    for (commitment, step) in [false, true]
        .into_iter()
        .flat_map(|head| [Step::Sync, Step::Rename, Step::Readback].map(|step| (head, step)))
    {
        check_parked_refresh(|books| {
            let path = books
                .sim
                .rt
                .config
                .status_file
                .with_extension("spot-orders.json");
            let head = books
                .sim
                .rt
                .config
                .stop_file
                .with_extension("spot-orders-head");
            let target = if commitment { &head } else { &path };
            let prior = books.sim.rt.spot_history_pin.unwrap();
            assert_eq!(Digest::of(&std::fs::read(&path).unwrap()), prior);
            let result = during(target, step, || read_once(books, Cut::Complete));
            assert!(result.is_err(), "{step:?}");
            assert!(matches!(
                books.sim.rt.capital_owner.as_ref().unwrap().history,
                independent_spot::Acquisition::Pending
            ));
            assert_eq!(books.sim.rt.spot_history_pin, Some(prior));
            let disk = Digest::of(&std::fs::read(&path).unwrap());
            if commitment || step == Step::Readback {
                // The snapshot rename completed without a verified pair.
                assert_ne!(disk, prior);
                assert!(read_once(books, Cut::Complete).is_err());
            } else {
                assert_eq!(disk, prior);
            }
        });
    }
}
