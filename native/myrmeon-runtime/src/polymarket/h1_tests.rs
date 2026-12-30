//! H1 (private user-stream wakeup) + R1.3a watch-coverage tests.
//!
//! The fixture is a real TLS CLOB peer, a real JSON-RPC peer and the real
//! per-order `Client::schedule` / `reconcile` state machine. Hints are fed as
//! raw user-channel JSON through the production decoder into the production
//! `HintHub`; only the WebSocket socket itself is omitted here (it is covered
//! by the loopback test in `private_stream.rs`).
use super::*;
use crate::account_watch::{FillIdentity, WatchInput};
use crate::polymarket::{
    clob::tests::{peer, request_head, respond},
    private_stream::{decode_frame, H1Config},
    wake::{HintHub, OrderBinding, QueryEvidence, QueryOutcome},
};
use alloy_primitives::{keccak256, U256};
use alloy_sol_types::SolValue;
use myrmeon_core::{
    event::VenueReportKind as K,
    fixed::{Cash, Price, Qty},
    ids::Side,
    json::Json,
};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SECRET: &[u8] = b"public-fixture-only";
const POLL_MS: u64 = 100;

fn claim() -> OutcomeAsset {
    market_outcomes(
        &Json::object()
            .set("version", Json::str("v1"))
            .set("id", Json::str("101"))
            .set("conditionId", Json::str(format!("0x{:064x}", 512)))
            .set("negRisk", Json::Bool(false))
            .set("outcomes", Json::str(r#"["Yes","No"]"#))
            .set("clobTokenIds", Json::str(r#"["17","18"]"#)),
    )
    .unwrap()
    .remove(0)
}

fn now_ms() -> i64 {
    i64::try_from(jsonutil::now_ns() / 1_000_000).unwrap_or(i64::MAX)
}

fn wait_until(mut check: impl FnMut() -> bool, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn hex_block(number: u64) -> String {
    format!("0x{number:x}")
}

fn parse_hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("0x")?, 16).ok()
}

#[derive(Clone)]
struct ReceiptSpec {
    tx: B256,
    block_number: u64,
    block_hash: B256,
    log_index: u64,
    shares: u128,
    quote: u128,
    fee: u128,
}

#[derive(Clone)]
struct TradePage {
    /// `next_cursor` value this page answers; `None` is the first page.
    after: Option<String>,
    rows: Vec<Json>,
    next: String,
}

struct PeerState {
    order_hash: B256,
    metadata: B256,
    claim: OutcomeAsset,
    wallet: Wallet,
    order_qty: String,
    order_status: String,
    pages: Vec<TradePage>,
    receipts: Vec<ReceiptSpec>,
    finalized_number: u64,
    finalized_hash: B256,
    order_requests: u32,
    missing_primary: bool,
    filtered_requests: u32,
    log_requests: u32,
    log_error: Option<i64>,
    log_mixed: bool,
    changed_wallet_page: Option<u32>,
    changed_balance_after_reads: Option<u32>,
    trade_requests: u32,
    trades_unavailable: bool,
    trade_gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    trade_request_times: Vec<Instant>,
    receipt_requests: Vec<B256>,
    /// Rows returned by `/data/wallet-open-orders` (own + any fixture orders).
    open_orders: Vec<Json>,
    /// Optional multi-page wallet response; empty keeps the single-page default.
    wallet_pages: Vec<TradePage>,
    wallet_requests: u32,
    /// 1-based wallet request number which answers 429 + Retry-After instead.
    wallet_rate_limit_page: Option<u32>,
    /// Receipt-height block lookup which answers JSON null (unavailable witness).
    fail_receipt_block: Option<u64>,
    rate_limit_orders: u32,
    retry_after_s: u64,
    /// Number of `/data/order` answers that report a stale cumulative 0.
    stale_order_reads: u32,
    /// Artificial `/data/order` latency so a hint can land while that query is
    /// already in flight (the old-query-arrival ordering).
    order_delay_ms: u64,
    /// When false, `eth_getTransactionReceipt` answers null (not yet visible).
    receipt_visible: bool,
}

pub(super) fn trade_row(trade_id: &str, order_hash: B256, tx: B256) -> Json {
    let qty = match trade_id {
        "trade-1" => "4",
        "trade-2" => "6",
        _ => panic!("unknown fixture trade"),
    };
    Json::object()
        .set("id", Json::str(trade_id))
        .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
        .set(
            "maker_orders",
            Json::array(vec![Json::object()
                .set("order_id", Json::str(format!("{order_hash:#x}")))
                .set("matched_amount", Json::str(qty))]),
        )
        .set("transaction_hash", Json::str(format!("{tx:#x}")))
        .set("size", Json::str(qty))
        .set("price", Json::str("0.5"))
}

fn trade_frame_for(
    claim: &OutcomeAsset,
    wallet: &Wallet,
    order_hash: B256,
    trade_id: &str,
    matched: &str,
    status: &str,
    tx: Option<B256>,
    ts: i64,
) -> String {
    let leg = Json::object()
        .set("order_id", Json::str(format!("{order_hash:#x}")))
        .set("owner", Json::str(OWNER))
        .set("maker_address", Json::str(format!("{:#x}", wallet.funder)))
        .set("matched_amount", Json::str(matched))
        .set("price", Json::str("0.5"))
        .set("fee_rate_bps", Json::str("0"))
        .set("asset_id", Json::str(&claim.asset_id))
        .set("outcome", Json::str("Yes"))
        .set("outcome_index", Json::int(0))
        .set("side", Json::str("BUY"));
    Json::object()
        .set("event_type", Json::str("trade"))
        .set("type", Json::str("TRADE"))
        .set("id", Json::str(trade_id))
        .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
        .set("market", Json::str(&claim.condition))
        .set("asset_id", Json::str(&claim.asset_id))
        .set("side", Json::str("SELL"))
        .set("size", Json::str(matched))
        .set("price", Json::str("0.5"))
        .set("status", Json::str(status))
        .set(
            "transaction_hash",
            match tx {
                Some(tx) => Json::str(format!("{tx:#x}")),
                None => Json::str(""),
            },
        )
        .set("maker_orders", Json::array(vec![leg]))
        .set("timestamp", Json::str(ts.to_string()))
        .canonical_string()
}

pub(super) fn block_json(number: u64, hash: B256) -> Json {
    Json::object()
        .set("number", Json::str(hex_block(number)))
        .set("hash", Json::str(format!("{hash:#x}")))
        .set("timestamp", Json::str("0x6553f100"))
}

fn receipt_json(spec: &ReceiptSpec, state: &PeerState) -> Json {
    let token = U256::from_str_radix(&state.claim.asset_id, 10).expect("test token id");
    let body = (
        U256::from(0u8),
        token,
        U256::from(spec.quote),
        U256::from(spec.shares),
        U256::from(spec.fee),
        B256::ZERO,
        state.metadata,
    )
        .abi_encode_params();
    let log = Json::object()
        .set("transactionHash", Json::str(format!("{:#x}", spec.tx)))
        .set("blockHash", Json::str(format!("{:#x}", spec.block_hash)))
        .set("blockNumber", Json::str(hex_block(spec.block_number)))
        .set("address", Json::str(state.claim.route().unwrap().exchange))
        .set("logIndex", Json::str(format!("0x{:x}", spec.log_index)))
        .set("removed", Json::Bool(false))
        .set("data", Json::str(format!("0x{}", alloy_primitives::hex::encode(body))))
        .set(
            "topics",
            Json::array(vec![
                Json::str(format!(
                    "{:#x}",
                    keccak256(
                        b"OrderFilled(bytes32,address,address,uint8,uint256,uint256,uint256,uint256,bytes32,bytes32)"
                    )
                )),
                Json::str(format!("{:#x}", state.order_hash)),
                Json::str(format!(
                    "{:#x}",
                    B256::right_padding_from(&state.wallet.funder.abi_encode())
                )),
                Json::str(format!("{:#x}", B256::ZERO)),
            ]),
        );
    Json::object()
        .set("transactionHash", Json::str(format!("{:#x}", spec.tx)))
        .set("blockHash", Json::str(format!("{:#x}", spec.block_hash)))
        .set("blockNumber", Json::str(hex_block(spec.block_number)))
        .set("status", Json::str("0x1"))
        .set("logs", Json::array(vec![log]))
}

fn order_row(state: &PeerState) -> Json {
    Json::object()
        .set("id", Json::str(format!("{:#x}", state.order_hash)))
        .set("owner", Json::str(OWNER))
        .set("maker_address", Json::str(format!("{:#x}", state.wallet.funder)))
        .set("market", Json::str(&state.claim.condition))
        .set("asset_id", Json::str(&state.claim.asset_id))
        .set("side", Json::str("BUY"))
        .set("order_type", Json::str("GTC"))
        .set("expiration", Json::str("0"))
        .set("original_size", Json::str("10"))
        .set("price", Json::str("0.5"))
        .set("size_matched", Json::str(&state.order_qty))
        .set("status", Json::str(&state.order_status))
}

fn decode_query_param(query: &str, name: &str) -> Option<String> {
    let raw = query
        .split('&')
        .find_map(|part| part.strip_prefix(&format!("{name}=")))?;
    let mut out = String::new();
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&raw[index + 1..index + 3], 16) {
                out.push(char::from(value));
                index += 3;
                continue;
            }
        }
        out.push(char::from(bytes[index]));
        index += 1;
    }
    Some(out)
}

fn decode_query_cursor(query: &str) -> Option<String> {
    decode_query_param(query, "next_cursor")
}

fn handle_clob(tcp: TcpStream, state: &Arc<Mutex<PeerState>>) {
    let mut tls = peer(tcp);
    let head = request_head(&mut tls);
    let path = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_owned();
    let (route, query) = path.split_once('?').unwrap_or((path.as_str(), ""));
    let mut state = state.lock().unwrap();
    match route {
        "/data/trades" => {
            state.trade_requests += 1;
            state.trade_request_times.push(Instant::now());
            if state.trades_unavailable {
                drop(state);
                respond(&mut tls, "503 Service Unavailable", r#"{"error":"history unavailable"}"#);
                return;
            }
            let cursor = decode_query_cursor(query);
            let page = state
                .pages
                .iter()
                .find(|page| page.after == cursor)
                .unwrap_or_else(|| panic!("unexpected trades cursor {cursor:?}"));
            let mut rows = page.rows.clone();
            if state.changed_wallet_page == Some(state.trade_requests) {
                rows.push(Json::parse(&trade_frame_for(
                    &state.claim, &state.wallet, state.order_hash, "trade-1", "4",
                    "CONFIRMED", Some(state.receipts[0].tx), 10,
                )).unwrap());
            }
            let body = Json::object()
                .set("limit", Json::int(100))
                .set("count", Json::int(rows.len() as i64))
                .set("data", Json::array(rows))
                .set("next_cursor", Json::str(&page.next));
            let gate = state.trade_gate.take();
            drop(state);
            if let Some((arrived, release)) = gate {
                arrived.send(()).unwrap();
                let _ = release.recv_timeout(Duration::from_secs(5));
            }
            respond(&mut tls, "200 OK", &body.canonical_string());
        }
        "/balance-allowance" => {
            let body = Json::object().set(
                "balance",
                Json::str(if query.contains("token_id=") { "0" }
                    else if state.changed_balance_after_reads == Some(state.trade_requests) { "20000001" }
                    else { "20000000" }),
            );
            drop(state);
            respond(&mut tls, "200 OK", &body.canonical_string());
        }
        "/data/wallet-open-orders" => {
            state.wallet_requests += 1;
            if state.wallet_rate_limit_page == Some(state.wallet_requests) {
                let body = r#"{"error":"rate limited"}"#;
                let retry = state.retry_after_s;
                drop(state);
                write!(
                    tls,
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: {retry}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                tls.flush().unwrap();
                return;
            }
            let cursor = decode_query_param(query, "cursor");
            let (rows, next) = if state.wallet_pages.is_empty() {
                (state.open_orders.clone(), "LTE=".to_owned())
            } else {
                let page = state
                    .wallet_pages
                    .iter()
                    .find(|page| page.after == cursor)
                    .unwrap_or_else(|| panic!("unexpected wallet cursor {cursor:?}"));
                (page.rows.clone(), page.next.clone())
            };
            let body = Json::object()
                .set("data", Json::array(rows))
                .set("next_cursor", Json::str(next));
            drop(state);
            respond(&mut tls, "200 OK", &body.canonical_string());
        }
        "/data/orders" => {
            assert_eq!(query, format!("id={:#x}", state.order_hash));
            state.filtered_requests += 1;
            let body = Json::object()
                .set("count", Json::int(state.open_orders.len() as i64))
                .set("limit", Json::int(100))
                .set("data", Json::array(state.open_orders.clone()))
                .set("next_cursor", Json::str("LTE="));
            drop(state);
            respond(&mut tls, "200 OK", &body.canonical_string());
        }
        route if route.starts_with("/data/order/") => {
            state.order_requests += 1;
            if state.missing_primary {
                drop(state);
                respond(&mut tls, "200 OK", "null");
                return;
            }
            if state.rate_limit_orders > 0 {
                state.rate_limit_orders -= 1;
                let body = r#"{"error":"rate limited"}"#;
                write!(
                    tls,
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    state.retry_after_s,
                    body.len(),
                    body
                )
                .unwrap();
                tls.flush().unwrap();
                return;
            }
            let mut body = order_row(&state);
            if state.stale_order_reads > 0 {
                state.stale_order_reads -= 1;
                body = body.set("size_matched", Json::str("0"));
            }
            let delay_ms = state.order_delay_ms;
            drop(state);
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            respond(&mut tls, "200 OK", &body.canonical_string());
        }
        other => panic!("unexpected CLOB route {other}"),
    }
}

fn handle_rpc(mut tcp: TcpStream, state: &Arc<Mutex<PeerState>>) {
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let head = request_head(&mut tcp);
    let len = head
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        tcp.read_exact(&mut body).unwrap();
    }
    let request = Json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
    let method = request.str_field("method").unwrap();
    let params = request
        .get("params")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    let mut state = state.lock().unwrap();
    let result = match method {
        "eth_chainId" => Json::str("0x89"),
        "eth_getLogs" => {
            state.log_requests += 1;
            if let Some(code) = state.log_error {
                let mut error = Json::object().set("jsonrpc", Json::str("2.0")).set("id", Json::int(1))
                    .set("error", Json::object().set("code", Json::int(code)).set("message", Json::str("method unavailable")));
                if state.log_mixed {
                    error = error.set("result", Json::array(vec![]));
                }
                drop(state);
                respond(&mut tcp, "200 OK", &error.canonical_string());
                return;
            }
            assert_eq!(params[0].str_field("toBlock").unwrap(), hex_block(state.finalized_number));
            Json::array(vec![])
        }
        "eth_getBlockByNumber" => {
            let tag = params.first().and_then(Json::as_str).unwrap_or("");
            if tag == "finalized" {
                block_json(state.finalized_number, state.finalized_hash)
            } else if let Some(number) = parse_hex(tag) {
                if state.fail_receipt_block == Some(number) {
                    Json::Null
                } else if number == state.finalized_number {
                    block_json(state.finalized_number, state.finalized_hash)
                } else {
                    state
                        .receipts
                        .iter()
                        .find(|receipt| receipt.block_number == number)
                        .map(|receipt| block_json(receipt.block_number, receipt.block_hash))
                        .unwrap_or(Json::Null)
                }
            } else {
                Json::Null
            }
        }
        "eth_getTransactionReceipt" => {
            let tx = params
                .first()
                .and_then(Json::as_str)
                .and_then(|text| text.parse::<B256>().ok());
            if !state.receipt_visible {
                if let Some(tx) = tx {
                    state.receipt_requests.push(tx);
                }
                Json::Null
            } else {
                match tx.and_then(|tx| state.receipts.iter().find(|row| row.tx == tx).cloned()) {
                    Some(spec) => {
                        state.receipt_requests.push(spec.tx);
                        receipt_json(&spec, &state)
                    }
                    None => Json::Null,
                }
            }
        }
        "eth_call" => {
            let to = params.first().and_then(|query| query.str_field("to").ok()).unwrap_or("");
            let units: u64 = if to.eq_ignore_ascii_case(crate::polymarket::route::COLLATERAL) {
                if state.changed_balance_after_reads == Some(state.trade_requests) { 20_000_001 } else { 20_000_000 }
            } else {
                0
            };
            Json::str(format!("0x{units:064x}"))
        }
        other => panic!("unexpected RPC method {other}"),
    };
    drop(state);
    let reply = Json::object()
        .set("jsonrpc", Json::str("2.0"))
        .set("id", request.get("id").cloned().unwrap_or(Json::int(1)))
        .set("result", result);
    respond(&mut tcp, "200 OK", &reply.canonical_string());
}

fn spawn_listener(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    handler: impl Fn(TcpStream, &Arc<Mutex<PeerState>>) + Send + 'static,
    state: Arc<Mutex<PeerState>>,
) -> JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || loop {
        match listener.accept() {
            Ok((tcp, _)) => {
                tcp.set_nonblocking(false).unwrap();
                handler(tcp, &state);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => break,
        }
    })
}

struct Fixture {
    state: Arc<Mutex<PeerState>>,
    client: Arc<Client>,
    scheduler: crate::reconciliation::Scheduler,
    hub: Option<Arc<HintHub>>,
    reports: mpsc::Receiver<VenueAdapterEvent>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    status_file: Option<std::path::PathBuf>,
    dir: std::path::PathBuf,
    order_hash: B256,
    metadata: B256,
    tx1: B256,
    tx2: B256,
    claim: OutcomeAsset,
    wallet: Wallet,
}

impl Fixture {
    fn start(h1: bool) -> Self {
        Self::start_mode(h1, true)
    }

    /// Same fixture driven through the real *new order* scheduling path: the
    /// job starts in the reply pool (`restored == false`), is re-inserted into
    /// the read pool after each response/delay, and owns a reply slot.
    fn start_new_order(h1: bool) -> Self {
        Self::start_mode(h1, false)
    }

    fn start_mode(h1: bool, restored: bool) -> Self {
        Self::start_inner(h1, restored, false)
    }

    /// A duplicate trade hint for the already booked fill is injected from the
    /// sink while the terminal report is being handed over.
    fn start_with_late_terminal_trade(h1: bool, restored: bool) -> Self {
        Self::start_inner(h1, restored, true)
    }

    fn start_inner(h1: bool, restored: bool, late_terminal_trade: bool) -> Self {
        Self::with_scheduler(h1, restored, late_terminal_trade, true)
    }

    fn with_scheduler(h1: bool, restored: bool, late_terminal_trade: bool, schedule: bool) -> Self {
        let claim = claim();
        let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
        let wallet = Wallet::eoa(eoa_address(&key));
        let order_hash = B256::repeat_byte(0x77);
        let metadata = B256::repeat_byte(0x33);
        let tx1 = B256::repeat_byte(0x5a);
        let tx2 = B256::repeat_byte(0x5b);
        let state = Arc::new(Mutex::new(PeerState {
            order_hash,
            metadata,
            claim: claim.clone(),
            wallet,
            order_qty: "4".into(),
            order_status: "LIVE".into(),
            pages: vec![TradePage {
                after: None,
                rows: vec![trade_row("trade-1", order_hash, tx1)],
                next: "LTE=".into(),
            }],
            receipts: vec![
                ReceiptSpec {
                    tx: tx1,
                    block_number: 100,
                    block_hash: B256::repeat_byte(0x76),
                    log_index: 5,
                    shares: 4_000_000,
                    quote: 2_000_000,
                    fee: 10_000,
                },
                ReceiptSpec {
                    tx: tx2,
                    block_number: 101,
                    block_hash: B256::repeat_byte(0x78),
                    log_index: 7,
                    shares: 6_000_000,
                    quote: 3_000_000,
                    fee: 15_000,
                },
            ],
            finalized_number: 120,
            finalized_hash: B256::repeat_byte(0x88),
            order_requests: 0,
            missing_primary: false,
            filtered_requests: 0,
            log_requests: 0,
            log_error: None,
            log_mixed: false,
            changed_wallet_page: None,
            changed_balance_after_reads: None,
            trade_requests: 0,
            trades_unavailable: false,
            trade_gate: None,
            trade_request_times: Vec::new(),
            receipt_requests: Vec::new(),
            open_orders: Vec::new(),
            wallet_pages: Vec::new(),
            wallet_requests: 0,
            wallet_rate_limit_page: None,
            fail_receipt_block: None,
            rate_limit_orders: 0,
            retry_after_s: 1,
            stale_order_reads: 0,
            order_delay_ms: 0,
            receipt_visible: true,
        }));
        let clob = TcpListener::bind("127.0.0.1:0").unwrap();
        let clob_addr = clob.local_addr().unwrap();
        let rpc = TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc_addr = rpc.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let threads = vec![
            spawn_listener(clob, stop.clone(), handle_clob, state.clone()),
            spawn_listener(rpc, stop.clone(), handle_rpc, state.clone()),
        ];
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-h1-test-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let status_file = h1.then(|| dir.join("h1.json"));
        let hub = h1.then(|| {
            HintHub::new(
                H1Config {
                    // Never dialled in this test: hints are fed through the
                    // production decoder directly. The socket loop itself is
                    // covered by private_stream's loopback test.
                    url: "ws://127.0.0.1:9/ws/user".into(),
                    ca_der: None,
                    ping: Duration::from_secs(10),
                    pong_timeout: Duration::from_secs(5),
                    connect_timeout: Duration::from_millis(500),
                    reconnect: Duration::from_millis(200),
                    max_reconnect: Duration::from_millis(800),
                    queue: 64,
                    status_file: status_file.clone(),
                },
            )
        });
        let late_hint = late_terminal_trade.then(|| {
            trade_frame_for(
                &claim, &wallet, order_hash, "trade-1", "4", "CONFIRMED", Some(tx1), now_ms(),
            )
        });
        let (reports_tx, reports) = mpsc::channel();
        let sink_late = late_hint.clone();
        let sink_hub = hub.clone();
        let client = Arc::new(Client {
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
            venue: VenueId::new("polymarket").unwrap(),
            account: AccountId::new("h1-test-account").unwrap(),
            timeline: TimelineId::new("h1-test").unwrap(),
            claims: BTreeMap::from([(
                claim.instrument.clone(),
                (claim.clone(), Price::parse("0.01").unwrap()),
            )]),
            claim_fees: Default::default(),
            rules: Default::default(),
            rolling_claims: Default::default(),
            fee_bps: Bps(100),
            order_identities: dir.clone(),
            sink: Arc::new(move |event| {
                if let (Some(frame), Some(hub)) = (&sink_late, &sink_hub) {
                    if let VenueAdapterEvent::Reports(rows) = &event {
                        if rows.iter().any(|report| {
                            report.kind == K::Canceled && report.qty == Qty::parse("4").unwrap()
                        }) {
                            let decoded = decode_frame(frame);
                            for observation in decoded.observations {
                                hub.on_observation(observation);
                            }
                        }
                    }
                }
                reports_tx.send(event).is_ok()
            }),
            stopping: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            capacity: 8,
            poll: Duration::from_millis(POLL_MS),
            hints: hub.clone(),
            rate_until: Mutex::new(None),
            cancel_monitors: Default::default(),
        });
        let scheduler = crate::reconciliation::Scheduler::new().unwrap();
        let tracked = Tracked {
            client_id: "h1-client".into(),
            order: order_hash,
            metadata,
            claim: claim.clone(),
            side: Side::Buy,
            price: Price::parse("0.5").unwrap(),
            requested: Qty::parse("10").unwrap(),
            maker_units: 10_000_000,
            terms: OrderTerms::new(OrderKind::Gtc, None, true).unwrap(),
        };
        if schedule {
            crate::reconciliation::reserve(&client.active, client.capacity, true).unwrap();
        }
        if schedule && restored {
            Client::schedule(
                &scheduler,
                Permit(client.clone()),
                tracked,
                None,
                None,
                true,
            );
        } else if schedule {
            let reply = scheduler.response_slot().unwrap();
            Client::schedule(
                &scheduler,
                Permit(client.clone()),
                tracked,
                None,
                Some(reply),
                false,
            );
        }
        Self {
            state,
            client,
            scheduler,
            hub,
            reports,
            stop,
            threads,
            status_file,
            dir,
            order_hash,
            metadata,
            tx1,
            tx2,
            claim,
            wallet,
        }
    }

    fn set_order_qty(&self, qty: &str) {
        self.state.lock().unwrap().order_qty = qty.into();
    }
    fn add_trade_row(&self, row: Json) {
        self.state.lock().unwrap().pages[0].rows.push(row);
    }
    fn trade_requests(&self) -> u32 {
        self.state.lock().unwrap().trade_requests
    }
    fn order_requests(&self) -> u32 {
        self.state.lock().unwrap().order_requests
    }
    fn wallet_requests(&self) -> u32 {
        self.state.lock().unwrap().wallet_requests
    }
    fn receipt_requests(&self) -> Vec<B256> {
        self.state.lock().unwrap().receipt_requests.clone()
    }
    fn status(&self) -> Option<Json> {
        let path = self.status_file.as_ref()?;
        let text = std::fs::read_to_string(path).ok()?;
        Json::parse(&text).ok()
    }

    fn order_frame(&self, size_matched: &str, status: &str, ts: i64) -> String {
        Json::object()
            .set("event_type", Json::str("order"))
            .set("id", Json::str(format!("{:#x}", self.order_hash)))
            .set("owner", Json::str(OWNER))
            .set("order_owner", Json::str(OWNER))
            .set("market", Json::str(&self.claim.condition))
            .set("asset_id", Json::str(&self.claim.asset_id))
            .set("side", Json::str("BUY"))
            .set("type", Json::str("UPDATE"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str(status))
            .set("original_size", Json::str("10"))
            .set("size_matched", Json::str(size_matched))
            .set("price", Json::str("0.5"))
            .set("associate_trades", Json::Null)
            .set("outcome", Json::str("Yes"))
            .set("maker_address", Json::str(format!("{:#x}", self.wallet.funder)))
            .set("timestamp", Json::str(ts.to_string()))
            .canonical_string()
    }

    fn trade_frame(
        &self,
        trade_id: &str,
        matched: &str,
        status: &str,
        tx: Option<B256>,
        ts: i64,
    ) -> String {
        trade_frame_for(
            &self.claim,
            &self.wallet,
            self.order_hash,
            trade_id,
            matched,
            status,
            tx,
            ts,
        )
    }

    fn feed_frame(&self, frame: &str) {
        let decoded = decode_frame(frame);
        assert_eq!(decoded.ignored, 0, "frame not decoded: {frame}");
        assert_eq!(decoded.observations.len(), 1, "expected one observation: {frame}");
        if let Some(hub) = &self.hub {
            for observation in decoded.observations {
                hub.on_observation(observation);
            }
        }
    }
    fn feed_order(&self, size_matched: &str, status: &str) {
        self.feed_frame(&self.order_frame(size_matched, status, now_ms()));
    }
    fn feed_trade(&self, trade_id: &str, matched: &str, status: &str, tx: Option<B256>) {
        self.feed_frame(&self.trade_frame(trade_id, matched, status, tx, now_ms()));
    }

    fn recv_fill(&self, qty: &str, timeout: Duration) -> Option<VenueReport> {
        let want = Qty::parse(qty).unwrap();
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            match self.reports.recv_timeout(left) {
                Ok(VenueAdapterEvent::Reports(rows)) => {
                    if let Some(report) = rows
                        .into_iter()
                        .find(|report| report.kind == K::PartiallyFilled && report.qty == want)
                    {
                        return Some(report);
                    }
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn drain_fills(&self, wait: Duration) -> Vec<VenueReport> {
        let end = Instant::now() + wait;
        let mut fills = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.reports.recv_timeout(left.min(Duration::from_millis(30))) {
                Ok(VenueAdapterEvent::Reports(rows)) => {
                    fills.extend(rows.into_iter().filter(|row| row.kind == K::PartiallyFilled));
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        fills
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.client.stopping.store(true, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        thread::sleep(Duration::from_millis(15));
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ---------------------------------------------------------------------------
// Integration: hint wake actually penetrates the existing REST query gates
// ---------------------------------------------------------------------------

/// User demand #1: an early wakeup must do more than mark a scheduler wake.
/// A new fill (6 shares) that REST can already serve must be fetched *before*
/// the normal 5 s `last_scan` window and even while `/data/order` still returns
/// the old cumulative 4 (`qty > already` trade-detail gate). The control phase
/// below shows the pure REST path performs no trade query and books nothing in
/// the same interval.
#[test]
fn wake_penetrates_last_scan_scan_and_trade_detail_gates() {
    let fixture = Fixture::start(true);
    let fill4 = fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial 4-share fill must be booked by REST");
    assert_eq!(
        fill4.native_trade_id.as_deref(),
        Some(format!("137:{}:5", fixture.tx1).as_str())
    );
    // Let the normal poll settle with last_scan recent and txs non-empty.
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    let orders_before = fixture.order_requests();

    // The new fill becomes visible on /data/trades (tx2 row) while the order
    // state is still the old cumulative 4. A normal poll cannot discover it:
    // `last_scan` is recent AND `qty > already` is false.
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    thread::sleep(Duration::from_millis(650));
    assert_eq!(fixture.trade_requests(), trades_before, "pure REST must not re-scan inside the last_scan window");
    assert!(
        fixture.recv_fill("6", Duration::from_millis(80)).is_none(),
        "new fill was booked without a hint"
    );
    let orders_during_control = fixture.order_requests();
    assert!(orders_during_control > orders_before, "normal polling still reads /data/order");

    // One trade hint for own maker leg 6 wakes the existing order job.
    let hint_at = Instant::now();
    fixture.feed_trade("trade-2", "6", "MATCHED", None);
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(3))
        .expect("hint wake must force trade discovery and book the new fill early");
    let hint_to_fill = hint_at.elapsed();

    // The report is a normal finalized-receipt VenueReport (no WS economic apply).
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert_eq!(fill6.gross_quote, Some(Cash::parse("3").unwrap()));
    assert_eq!(fill6.fee, Cash::parse("0.015").unwrap());
    assert_eq!(fill6.provenance, "polymarket:finalized-polygon-order:header-time");
    assert!(fill6.venue_order_id.eq_ignore_ascii_case(&format!("{:#x}", fixture.order_hash)));

    // The trade page was really queried, and it happened despite the stale
    // cumulative value: REST order state was still 4 when the fill arrived.
    assert!(fixture.trade_requests() > trades_before, "hint did not penetrate the trade-detail query gate");
    assert_eq!(fixture.state.lock().unwrap().order_qty, "4", "fill must be fetched while /data/order is still stale");
    assert!(
        fixture.receipt_requests().contains(&fixture.tx2),
        "the discovered transaction must go through the existing finalized receipt verifier"
    );
    assert!(
        hint_to_fill < Duration::from_secs(2),
        "wake took {hint_to_fill:?}; normal last_scan would be ~5 s"
    );

    // Now let REST catch up; the hint must not cause a duplicate booking.
    fixture.set_order_qty("10");
    let extras = fixture.drain_fills(Duration::from_millis(500));
    assert!(
        extras.iter().all(|row| row.qty != Qty::parse("6").unwrap()),
        "duplicate fill after REST caught up: {extras:?}"
    );

    // Versions and pending state were really updated, not just scheduler wake.
    let status = wait_until(|| fixture.status().is_some(), Duration::from_secs(2));
    assert!(status, "h1 status file was not written");
    let status = fixture.status().unwrap();
    let orders = status.get("orders").and_then(Json::as_array).expect("status orders");
    let row = &orders[0];
    assert_eq!(row.int_field("latest_version").unwrap() >= 1, true);
    assert_eq!(row.int_field("covered_version").unwrap(), row.int_field("latest_version").unwrap());
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.int_field("uncovered_hints").unwrap(), 0);
    // Depending on whether the hint landed while the job was sleeping or
    // mid-query, it either pulled the sleeping job (wakes) or merged into the
    // in-flight query as the single follow-up (followups). Both are legitimate
    // and the actual early REST request/fill above is the real assertion.
    assert!(status.int_field("wakes").unwrap() + status.int_field("followups").unwrap() >= 1);
    assert!(status.int_field("dispatches").unwrap() >= 1);
}

/// A `CONFIRMED` private trade with a real transaction hash may flow toward the
/// existing economic path *through the existing receipt verifier*: no trade
/// row is needed, but no report is emitted without a matching finalized
/// `OrderFilled`. `/data/order` is still stale throughout.
#[test]
fn confirmed_private_tx_is_verified_by_existing_receipt_path_without_trade_row() {
    let fixture = Fixture::start(true);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    // tx2 is NOT present on /data/trades and /data/order still says 4.
    let hint_at = Instant::now();
    fixture.feed_trade("trade-2", "6", "CONFIRMED", Some(fixture.tx2));
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(3))
        .expect("confirmed tx must be receipt-verified and booked");
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert_eq!(fixture.state.lock().unwrap().order_qty, "4");
    assert!(
        fixture.receipt_requests().contains(&fixture.tx2),
        "confirmed tx was not sent through the existing finalized() verifier"
    );
    // A scan was still forced (the old last_scan gate was bypassed), but the
    // report itself came from the verified receipt, not from a trade row.
    assert!(fixture.trade_requests() > trades_before);
    assert!(hint_at.elapsed() < Duration::from_secs(2));
    let status = wait_until(
        || fixture.status().and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned())).is_some_and(|row| row.int_field("pending_fills").ok() == Some(0)
                    && row.int_field("latest_version").is_ok_and(|v| v>0 && Some(v)==row.int_field("covered_version").ok())
                    && row.str_field("booked_qty").ok() == Some("10")),
        Duration::from_secs(2),
    );
    assert!(status, "confirmed private tx did not settle its pending hint");
}

/// With H1 disabled the existing gates are unchanged: the same data becomes
/// visible only after the normal `last_scan` window, and no extra trade query is
/// issued inside it.
#[test]
fn h1_disabled_keeps_original_scan_gate_and_rest_only_flow() {
    let fixture = Fixture::start(false);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.set_order_qty("10");
    let changed_at = Instant::now();
    assert!(
        fixture.recv_fill("6", Duration::from_millis(900)).is_none(),
        "H1-off path re-scanned early"
    );
    assert_eq!(fixture.trade_requests(), trades_before, "H1-off path issued an early trade query");
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(7))
        .expect("normal periodic scan must still book the fill");
    let waited = changed_at.elapsed();
    assert!(
        waited >= Duration::from_millis(3500),
        "H1-off path booked after only {waited:?}; expected the ~5 s last_scan window"
    );
    assert!(fixture.trade_requests() > trades_before);
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    // No H1 side effects when disabled.
    assert!(fixture.status_file.is_none());
    let _ = &fixture.metadata;
}

/// Regression for the new-order scheduling path: `Client::schedule` starts the
/// job in the reply pool (`restored == false`), the reply worker re-inserts it
/// into the read pool, and the **same single wake handle** must pull that
/// sleeping job forward. A hint must produce a real early `/data/trades`
/// request and fill, not merely increment wake counters.
#[test]
fn wake_works_for_new_order_reply_then_read_pool_path() {
    let fixture = Fixture::start_new_order(true);
    fixture
        .recv_fill("4", Duration::from_secs(5))
        .expect("initial fill via the new-order path");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    thread::sleep(Duration::from_millis(650));
    assert_eq!(
        fixture.trade_requests(),
        trades_before,
        "pure REST re-scanned inside the last_scan window"
    );
    assert!(fixture.recv_fill("6", Duration::from_millis(60)).is_none());
    let hint_at = Instant::now();
    fixture.feed_trade("trade-2", "6", "MATCHED", None);
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(2))
        .expect("new-order hint wake must run the existing REST query early");
    let elapsed = hint_at.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "new-order wake did not pull the job forward ({elapsed:?})"
    );
    assert!(
        fixture.trade_requests() > trades_before,
        "no early /data/trades request after the new-order wake"
    );
    assert_eq!(
        fixture.state.lock().unwrap().order_qty,
        "4",
        "fill must be fetched while /data/order is still stale"
    );
    assert!(fixture.receipt_requests().contains(&fixture.tx2));
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    let status = wait_until(
        || {
            fixture
                .status()
                .and_then(|status| status.get("orders").and_then(Json::as_array).and_then(|rows| rows.first().cloned()))
                .is_some_and(|row| row.int_field("pending_fills").ok() == Some(0)
                    && row.int_field("latest_version").is_ok_and(|v| v>0 && Some(v)==row.int_field("covered_version").ok())
                    && row.str_field("booked_qty").ok() == Some("10"))
        },
        Duration::from_secs(2),
    );
    assert!(status, "new-order wake did not settle its pending hint state");
}

/// A 429 + Retry-After is not bypassed by a hint wake: the wake is retried, no
/// hot loop of REST calls occurs, and the fill is booked once the wait expires.
#[test]
fn hint_wake_obeys_429_retry_after_and_bounded_backoff() {
    let fixture = Fixture::start(true);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.set_order_qty("10");
    {
        let mut state = fixture.state.lock().unwrap();
        state.rate_limit_orders = 1;
        state.retry_after_s = 1;
    }
    let orders_before = fixture.order_requests();
    let trades_before = fixture.trade_requests();
    let hint_at = Instant::now();
    fixture.feed_order("10", "LIVE");
    // During the Retry-After second the lane must not hammer /data/order or
    // issue a trade query (the gate is account-scoped and checked before HTTP).
    thread::sleep(Duration::from_millis(700));
    assert!(fixture.recv_fill("6", Duration::from_millis(40)).is_none(), "fill booked during rate-limit wait");
    let orders_during = fixture.order_requests() - orders_before;
    let trades_during = fixture.trade_requests() - trades_before;
    assert!(orders_during <= 1, "hint wake bypassed 429 gate: {orders_during} order requests in 0.7 s");
    assert!(trades_during <= 1, "hint wake bypassed 429 gate: {trades_during} trade requests in 0.7 s");
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(4))
        .expect("fill must be booked after Retry-After expires");
    let waited = hint_at.elapsed();
    assert!(
        waited >= Duration::from_millis(850),
        "429 Retry-After was not respected (booked after {waited:?})"
    );
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert!(
        wait_until(
            || fixture
                .status()
                .and_then(|status| status.get("orders").and_then(Json::as_array).and_then(|rows| rows.first().cloned()))
                .is_some_and(|row| row.int_field("pending_fills").ok() == Some(0)
                    && row.int_field("latest_version").is_ok_and(|v| v>0 && Some(v)==row.int_field("covered_version").ok())
                    && row.str_field("booked_qty").ok() == Some("10")),
            Duration::from_secs(2),
        ),
        "fill booking did not settle the pending hint"
    );
    assert!(fixture.order_requests() > orders_before);
}

/// A new fill on a later `/data/trades` page is reached by the same wake: the
/// paginated scan resumes and books the fill, not only page 0.
#[test]
fn wake_resumes_paginated_trade_discovery_to_later_page() {
    let fixture = Fixture::start(true);
    {
        let mut state = fixture.state.lock().unwrap();
        // Page 0 -> cursor c1 -> page 1. Initially page 1 is empty.
        state.pages = vec![
            TradePage {
                after: None,
                rows: vec![trade_row("trade-1", fixture.order_hash, fixture.tx1)],
                next: "c1".into(),
            },
            TradePage {
                after: Some("c1".into()),
                rows: Vec::new(),
                next: "LTE=".into(),
            },
        ];
    }
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    // The new fill is only on page 1 after the cursor.
    fixture.state.lock().unwrap().pages[1].rows.push(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.set_order_qty("10");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(fixture.trade_requests(), trades_before, "normal path must not page inside window");
    fixture.feed_trade("trade-2", "6", "MATCHED", None);
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(3))
        .expect("wake must resume the paginated scan and reach the later page");
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert!(fixture.trade_requests() >= trades_before + 2, "expected both pages to be queried");
}

/// T04 (transport): a private-stream disconnect/overflow gap wakes the bound
/// order's existing job and forces a full trade scan; REST then books the new
/// fill once and clears the coverage gap. The same job stays alive (no new
/// job/POST); the private stream contributes only the gap trigger.
#[test]
fn t04_disconnect_gap_rechecks_through_same_job_and_books_once() {
    let fixture = Fixture::start(true);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    let trades_before = fixture.trade_requests();
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.set_order_qty("10");
    // Inside the normal 5 s last_scan window nothing is queried or booked yet.
    thread::sleep(Duration::from_millis(650));
    assert_eq!(fixture.trade_requests(), trades_before, "pure REST re-scanned inside the window");
    assert!(fixture.recv_fill("6", Duration::from_millis(60)).is_none());

    let hub = fixture.hub.as_ref().expect("H1 hub");
    hub.stream_metrics().gaps.fetch_add(1, Ordering::Release);
    hub.write_status(true);
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(3))
        .expect("gap must force the existing job's REST recovery");
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert_eq!(fill6.gross_quote, Some(Cash::parse("3").unwrap()));
    assert_eq!(fill6.fee, Cash::parse("0.015").unwrap());
    assert!(fixture.trade_requests() > trades_before);
    assert!(fixture.receipt_requests().contains(&fixture.tx2));
    let settled = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.int_field("latest_version").ok() == Some(1)
                        && row.int_field("covered_version").ok() == Some(1)
                        && row.get("coverage_gap").and_then(Json::as_bool) == Some(false)
                        && row.str_field("booked_qty").ok() == Some("10")
                })
        },
        Duration::from_secs(2),
    );
    assert!(settled, "gap recheck did not settle on a coherent cut: {:?}", fixture.status());
    let extras = fixture.drain_fills(Duration::from_millis(400));
    assert!(
        extras.iter().all(|row| row.qty != Qty::parse("6").unwrap()),
        "duplicate fill after gap: {extras:?}"
    );
}

/// T05 (transport): after a hint of 6, the first REST query returns an old
/// cumulative zero. It must not clear the already booked 4 or raise booked /
/// covered version, must keep the hint pending, and a single follow-up at the
/// authoritative cumulative 10 must book the new 6 only once with its fee.
#[test]
fn t05_stale_zero_order_read_keeps_pending_and_never_clears_or_increases() {
    let fixture = Fixture::start(true);
    let fill4 = fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    assert_eq!(
        fill4.native_trade_id.as_deref(),
        Some(format!("137:{}:5", fixture.tx1).as_str())
    );
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    // The next /data/order answer is the stale zero; the trade page still only
    // has the old 4-share fill, so the first hint query cannot see the new fill.
    {
        let mut state = fixture.state.lock().unwrap();
        state.order_qty = "0".into();
        state.stale_order_reads = 1;
    }
    fixture.feed_order("6", "LIVE");
    let stale_seen = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.str_field("observed_qty").ok() == Some("0")
                        && row.int_field("pending_fills").ok() == Some(1)
                        && row.int_field("followups").ok().is_some_and(|n| n >= 1)
                })
        },
        Duration::from_secs(3),
    );
    assert!(stale_seen, "stale-zero query did not complete: {:?}", fixture.status());
    let row = fixture.status().unwrap().get("orders").and_then(Json::as_array).unwrap()[0].clone();
    assert_eq!(row.str_field("booked_qty").unwrap(), "4", "stale 0 cleared an already booked fill");
    assert_eq!(row.int_field("covered_version").unwrap(), 0, "stale 0 covered the hint");
    assert_eq!(row.int_field("latest_version").unwrap(), 1);
    assert_eq!(row.str_field("hinted_cumulative").unwrap(), "6");
    assert!(
        fixture.recv_fill("6", Duration::from_millis(120)).is_none(),
        "fill booked from stale zero"
    );
    // Authoritative state catches up: cumulative 10 and the new trade row.
    fixture.set_order_qty("10");
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    let fill6 = fixture.recv_fill("6", Duration::from_secs(3)).unwrap_or_else(|| {
        panic!(
            "one follow-up must cover the hinted fill: status={:?} orders={} trades={} receipts={:?}",
            fixture.status(),
            fixture.order_requests(),
            fixture.trade_requests(),
            fixture.receipt_requests()
        )
    });
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert_eq!(fill6.fee, Cash::parse("0.015").unwrap());
    let settled = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.str_field("booked_qty").ok() == Some("10")
                        && row.int_field("pending_fills").ok() == Some(0)
                        && row.int_field("covered_version").ok() == row.int_field("latest_version").ok()
                })
        },
        Duration::from_secs(2),
    );
    assert!(settled, "follow-up did not settle: {:?}", fixture.status());
    let extras = fixture.drain_fills(Duration::from_millis(400));
    assert!(
        extras.iter().all(|row| row.qty != Qty::parse("6").unwrap()),
        "duplicate fill after follow-up: {extras:?}"
    );
}

/// T05 (transport): the hint lands while a REST query dispatched before it is
/// still in flight (its `/data/order` answer was captured old). That old query
/// must not cover the new hint; exactly one follow-up runs for the merged
/// version and books the authoritative fill once.
#[test]
fn t05_hint_during_inflight_old_query_is_not_covered_and_forces_one_followup() {
    let fixture = Fixture::start(true);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    // Make the next /data/order answer slow, then wait until that poll is
    // actually in flight (the handler has already built its old response body).
    fixture.state.lock().unwrap().order_delay_ms = 400;
    thread::sleep(Duration::from_millis(30));
    let orders_before = fixture.order_requests();
    assert!(
        wait_until(|| fixture.order_requests() > orders_before, Duration::from_secs(2)),
        "normal poll did not start"
    );
    // The new fill becomes visible and a hint arrives while that old query is
    // still waiting to return its already-captured cumulative 4.
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.set_order_qty("10");
    let trades_before = fixture.trade_requests();
    fixture.feed_order("6", "LIVE");
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(5))
        .expect("the in-flight-old-query hint must produce one follow-up and book 6");
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert!(fixture.trade_requests() > trades_before);
    let settled = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.int_field("pending_fills").ok() == Some(0)
                        && row.str_field("booked_qty").ok() == Some("10")
                        && row.int_field("covered_version").ok() == row.int_field("latest_version").ok()
                })
        },
        Duration::from_secs(3),
    );
    assert!(settled, "follow-up did not settle: {:?}", fixture.status());
    let status = fixture.status().unwrap();
    assert_eq!(status.int_field("wakes").unwrap(), 0, "in-flight hint should not wake a sleeping job");
    assert!(status.int_field("followups").unwrap() >= 1, "the old query must leave a follow-up");
    let extras = fixture.drain_fills(Duration::from_millis(400));
    assert!(
        extras.iter().all(|row| row.qty != Qty::parse("6").unwrap()),
        "duplicate fill after in-flight-hint follow-up: {extras:?}"
    );
}

/// T05/T01 (transport): a CONFIRMED trade hint whose receipt is not visible yet
/// must book nothing and keep the hint pending; only the existing finalized
/// receipt verifier may produce the single economic fill with its fee once the
/// receipt becomes visible.
#[test]
fn t05_delayed_receipt_books_nothing_until_verified_then_one_fill_with_fee() {
    let fixture = Fixture::start(true);
    fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill");
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    {
        let mut state = fixture.state.lock().unwrap();
        state.receipt_visible = false;
        state.order_qty = "10".into();
    }
    fixture.add_trade_row(trade_row("trade-2", fixture.order_hash, fixture.tx2));
    fixture.feed_trade("trade-2", "6", "CONFIRMED", Some(fixture.tx2));
    let pending_seen = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.str_field("observed_qty").ok() == Some("10")
                        && row.int_field("pending_fills").ok() == Some(1)
                        && row.str_field("booked_qty").ok() == Some("4")
                })
        },
        Duration::from_secs(3),
    );
    assert!(
        pending_seen,
        "first query did not keep the unverified hint pending: {:?}",
        fixture.status()
    );
    assert!(fixture.receipt_requests().contains(&fixture.tx2), "receipt verifier was not consulted");
    assert!(
        fixture.recv_fill("6", Duration::from_millis(250)).is_none(),
        "fill was booked without a visible finalized receipt"
    );
    // Release the receipt; the existing follow-up verifies and books one fill.
    fixture.state.lock().unwrap().receipt_visible = true;
    let fill6 = fixture
        .recv_fill("6", Duration::from_secs(4))
        .expect("receipt-visible follow-up must book the fill");
    assert_eq!(
        fill6.native_trade_id.as_deref(),
        Some(format!("137:{}:7", fixture.tx2).as_str())
    );
    assert_eq!(fill6.gross_quote, Some(Cash::parse("3").unwrap()));
    assert_eq!(fill6.fee, Cash::parse("0.015").unwrap());
    assert_eq!(fill6.provenance, "polymarket:finalized-polygon-order:header-time");
    let settled = wait_until(
        || {
            fixture
                .status()
                .and_then(|s| s.get("orders").and_then(Json::as_array).and_then(|o| o.first().cloned()))
                .is_some_and(|row| {
                    row.str_field("booked_qty").ok() == Some("10")
                        && row.int_field("pending_fills").ok() == Some(0)
                        && row.int_field("covered_version").ok() == row.int_field("latest_version").ok()
                })
        },
        Duration::from_secs(3),
    );
    assert!(settled, "delayed receipt did not settle the trade hint: {:?}", fixture.status());
    let extras = fixture.drain_fills(Duration::from_millis(400));
    assert!(
        extras.iter().all(|row| row.qty != Qty::parse("6").unwrap()),
        "duplicate fill after receipt release: {extras:?}"
    );
}

// ---------------------------------------------------------------------------
// Pure wake-layer state: versions, coalescing, stale reads, duplicates
// ---------------------------------------------------------------------------

pub(super) fn test_hub() -> (Arc<HintHub>, Arc<crate::polymarket::wake::OrderWatch>) {
    let hub = HintHub::new(
        H1Config {
            url: "ws://127.0.0.1:9/ws/user".into(),
            ca_der: None,
            ping: Duration::from_secs(10),
            pong_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_millis(500),
            reconnect: Duration::from_millis(200),
            max_reconnect: Duration::from_millis(800),
            queue: 64,
            status_file: None,
        },
    );
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    let watch = hub.register(OrderBinding {
        order_id: Some(format!("{hash:#x}")),
        client_id: "client-1".into(),
        condition: condition.clone(),
        asset_id: "17".into(),
        side: Side::Buy,
        requested: Qty::parse("10").unwrap(),
        order_kind: "GTC".into(),
        owner: OWNER.into(),
    });
    (hub, watch)
}

fn raw_order_frame(order_hash: B256, condition: &str, size_matched: &str, ts: i64) -> String {
    Json::object()
        .set("event_type", Json::str("order"))
        .set("id", Json::str(format!("{order_hash:#x}")))
        .set("owner", Json::str(OWNER))
        .set("market", Json::str(condition))
        .set("asset_id", Json::str("17"))
        .set("side", Json::str("BUY"))
        .set("type", Json::str("UPDATE"))
        .set("order_type", Json::str("GTC"))
        .set("status", Json::str("LIVE"))
        .set("original_size", Json::str("10"))
        .set("size_matched", Json::str(size_matched))
        .set("price", Json::str("0.5"))
        .set("timestamp", Json::str(ts.to_string()))
        .canonical_string()
}

fn raw_trade_frame(
    order_hash: B256,
    condition: &str,
    trade_id: &str,
    matched: &str,
    ts: i64,
) -> String {
    let leg = Json::object()
        .set("order_id", Json::str(format!("{order_hash:#x}")))
        .set("owner", Json::str(OWNER))
        .set("matched_amount", Json::str(matched))
        .set("price", Json::str("0.5"))
        .set("asset_id", Json::str("17"))
        .set("side", Json::str("BUY"));
    Json::object()
        .set("event_type", Json::str("trade"))
        .set("id", Json::str(trade_id))
        .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
        .set("market", Json::str(condition))
        .set("asset_id", Json::str("17"))
        .set("side", Json::str("SELL"))
        .set("size", Json::str(matched))
        .set("price", Json::str("0.5"))
        .set("status", Json::str("MATCHED"))
        .set("transaction_hash", Json::str(""))
        .set("maker_orders", Json::array(vec![leg]))
        .set("timestamp", Json::str(ts.to_string()))
        .canonical_string()
}

fn feed_raw(hub: &Arc<HintHub>, frame: &str) {
    let decoded = decode_frame(frame);
    assert_eq!(decoded.ignored, 0);
    assert_eq!(decoded.observations.len(), 1);
    for observation in decoded.observations {
        hub.on_observation(observation);
    }
}

fn watch_row(hub: &Arc<HintHub>) -> Json {
    hub.status_json().get("orders").and_then(Json::as_array).unwrap()[0].clone()
}

fn h1_test_config() -> H1Config {
    H1Config {
        url: "ws://127.0.0.1:9/ws/user".into(),
        ca_der: None,
        ping: Duration::from_secs(10),
        pong_timeout: Duration::from_secs(5),
        connect_timeout: Duration::from_millis(500),
        reconnect: Duration::from_millis(200),
        max_reconnect: Duration::from_millis(800),
        queue: 64,
        status_file: None,
    }
}

fn unbound_hub() -> Arc<HintHub> {
    HintHub::new(h1_test_config())
}

fn watch_row_for(hub: &Arc<HintHub>, order_hash: B256) -> Json {
    let id = format!("{order_hash:#x}");
    hub.status_json()
        .get("orders")
        .and_then(Json::as_array)
        .expect("status orders")
        .iter()
        .find(|row| row.str_field("order_id").ok() == Some(id.as_str()))
        .cloned()
        .expect("watch row for order")
}

fn order_binding(order_hash: B256, client_id: &str) -> OrderBinding {
    OrderBinding {
        order_id: Some(format!("{order_hash:#x}")),
        client_id: client_id.into(),
        condition: format!("0x{:064x}", 512),
        asset_id: "17".into(),
        side: Side::Buy,
        requested: Qty::parse("10").unwrap(),
        order_kind: "GTC".into(),
        owner: OWNER.into(),
    }
}

/// T05 second order: hint 6 -> REST returns old 0 -> pending kept, exactly one
/// follow-up; then cumulative 6 covers the hint but does not settle until the
/// existing paths actually book 6; late old cumulative cannot roll back.
#[test]
fn t05_hint_6_stale_zero_keeps_pending_then_followup_covers_then_books() {
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    feed_raw(&hub, &raw_trade_frame(hash, &condition, "trade-1", "6", 1));

    let now = Instant::now();
    let dispatch = watch.begin_query(now);
    assert_eq!(dispatch.dispatch_version, 1, "dispatch must capture the hint version");
    assert!(dispatch.force_scan, "uncovered hint must force trade discovery");
    assert!(matches!(watch_row(&hub).get("observed_qty"), Some(Json::Null)));
    // q1 returns a successful explicit zero, distinct from a missing quantity.
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: dispatch.dispatch_version,
        evidence: QueryEvidence { qty: Some(Qty::ZERO), ..QueryEvidence::default() },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1);
    assert_eq!(row.int_field("covered_version").unwrap(), 0, "stale 0 must not cover hint v1");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.int_field("followups").unwrap(), 1, "one follow-up scheduled");
    assert_eq!(row.str_field("observed_qty").unwrap(), "0");
    assert!(watch.gate(Instant::now()).is_some(), "follow-up must respect its backoff");

    // Backoff expires; the single follow-up captures v1 again.
    thread::sleep(Duration::from_millis(120));
    assert!(watch.gate(Instant::now()).is_none());
    let dispatch = watch.begin_query(Instant::now());
    assert_eq!(dispatch.dispatch_version, 1);
    assert!(dispatch.force_scan);
    // q2 returns a unique trade-to-tx mapping, but no receipt yet.
    let mut evidence = QueryEvidence::default();
    evidence.qty = Some(Qty::parse("6").unwrap());
    evidence.trade_ids.insert("trade-1".into());
    evidence.trade_txs.insert(("trade-1".into(), B256::repeat_byte(0x22)));
    evidence.trade_rows.insert("id:trade-1".into());
    evidence.scan_complete = true;
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: dispatch.dispatch_version,
        evidence,
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("covered_version").unwrap(), 1);
    assert_eq!(row.int_field("uncovered_hints").unwrap(), 0);
    assert_eq!(row.int_field("pending_fills").unwrap(), 1, "covered does not mean booked");
    assert_eq!(row.str_field("booked_qty").unwrap(), "0");

    // Existing finalized path books the fill; only then is pending cleared.
    let dispatch = watch.begin_query(Instant::now());
    assert!(!dispatch.force_scan, "covered hint must not force another early scan");
    let mut evidence = QueryEvidence::default();
    evidence.qty = Some(Qty::parse("6").unwrap());
    evidence.trade_ids.insert("trade-1".into());
    evidence.trade_rows.insert("id:trade-1".into());
    evidence.scan_complete = true;
    evidence.booked_qty = Qty::parse("6").unwrap();
    let tx = B256::repeat_byte(0x22);
    evidence.confirmed_txs.insert(tx);
    evidence.trade_txs.insert(("trade-1".to_string(), tx));
    evidence.report_txs.insert(tx, Some(Qty::parse("6").unwrap()));
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: dispatch.dispatch_version,
        evidence,
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.str_field("booked_qty").unwrap(), "6");
    assert_eq!(row.int_field("followups").unwrap(), 1, "covered result must not add follow-ups");

    // Late old cumulative frame (2 after 6) is stale: no version bump/wake.
    feed_raw(&hub, &raw_order_frame(hash, &condition, "2", 2));
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1, "late old cumulative rolled the hint back");
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
}

/// 100 identical or escalating hints that arrive while a query is in flight
/// merge into that one query + at most one follow-up; no second in-flight query
/// and no per-hint dispatch/version inflation for exact duplicates.
#[test]
fn t05_hundred_hints_in_flight_merge_into_one_followup_and_duplicates_do_not_bump() {
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    let first_dispatch = watch.begin_query(Instant::now());
    assert_eq!(first_dispatch.dispatch_version, 0);
    // A second begin while in flight must not open a parallel query.
    let parallel = watch.begin_query(Instant::now());
    assert!(parallel.already_in_flight);

    // 100 distinct trade hints (0.1 share each) while the query is in flight.
    for index in 0..100u32 {
        feed_raw(
            &hub,
            &raw_trade_frame(hash, &condition, &format!("trade-{index}"), "0.1", i64::from(index)),
        );
    }
    // 100 byte-identical duplicate frames must not advance anything further.
    let duplicate = raw_trade_frame(hash, &condition, "trade-99", "0.1", 99);
    for _ in 0..100 {
        feed_raw(&hub, &duplicate);
    }
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 100);
    assert_eq!(row.get("in_flight").and_then(Json::as_bool), Some(true));
    // The in-flight query returns only 0: it covers nothing; ONE follow-up.
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: first_dispatch.dispatch_version,
        evidence: QueryEvidence::default(),
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("covered_version").unwrap(), 0);
    assert_eq!(row.int_field("followups").unwrap(), 1);
    assert_eq!(row.int_field("dispatches").unwrap(), 1, "hints must not add dispatches");
    assert_eq!(row.get("in_flight").and_then(Json::as_bool), Some(false));
    assert_eq!(hub.status_json().int_field("duplicates").unwrap(), 100);

    thread::sleep(Duration::from_millis(120));
    let followup = watch.begin_query(Instant::now());
    assert_eq!(followup.dispatch_version, 100, "follow-up captures the merged latest version");
    assert!(followup.force_scan);
    let mut evidence = QueryEvidence::default();
    evidence.qty = Some(Qty::parse("10").unwrap());
    evidence.booked_qty = Qty::parse("10").unwrap();
    for i in 0..100u8 {
        let tx = B256::repeat_byte(i + 1);
        evidence.trade_txs.insert((format!("trade-{i}"), tx));
        evidence.confirmed_txs.insert(tx);
        evidence.report_txs.insert(tx, Some(Qty::parse("0.1").unwrap()));
    }
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: followup.dispatch_version,
        evidence,
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 100);
    assert_eq!(row.int_field("covered_version").unwrap(), 100);
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.int_field("followups").unwrap(), 1);
    let status = hub.status_json();
    assert_eq!(status.int_field("wakes").unwrap(), 0, "in-flight hints must not call wake");
}

/// T01: a hint that arrives before the order is known stays ambiguous and is
/// never claimed as own or external. Binding by the trusted OMS order id
/// replays it once, and a late Accepted/older cumulative frame cannot roll back
/// the hinted cumulative quantity.
#[test]
fn t01_unknown_hint_is_ambiguous_and_late_accepted_cannot_roll_back() {
    let hub = unbound_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    feed_raw(&hub, &raw_order_frame(hash, &condition, "6", 1));
    let status = hub.status_json();
    assert_eq!(status.int_field("ambiguous").unwrap(), 1);
    assert_eq!(status.int_field("tracked_orders").unwrap(), 0);
    assert_eq!(status.int_field("wakes").unwrap(), 0);
    assert!(status.get("orders").and_then(Json::as_array).unwrap().is_empty());

    let watch = hub.register(order_binding(hash, "client-1"));
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1, "bind must replay the waiting hint");
    assert_eq!(row.str_field("hinted_cumulative").unwrap(), "6");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.str_field("booked_qty").unwrap(), "0");

    // Late Accepted-style snapshots with a lower cumulative quantity (0, 2),
    // then the same 6 again: none may move the high-water mark or clear pending.
    feed_raw(&hub, &raw_order_frame(hash, &condition, "0", 2));
    feed_raw(&hub, &raw_order_frame(hash, &condition, "2", 3));
    feed_raw(&hub, &raw_order_frame(hash, &condition, "6", 4));
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1, "lower cumulative bumped a version");
    assert_eq!(row.str_field("hinted_cumulative").unwrap(), "6");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.str_field("booked_qty").unwrap(), "0");

    // First query returns a stale explicit zero: pending stays, nothing is
    // booked/raised, and exactly one follow-up is scheduled.
    let dispatch = watch.begin_query(Instant::now());
    assert_eq!(dispatch.dispatch_version, 1);
    assert!(dispatch.force_scan);
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: dispatch.dispatch_version,
        evidence: QueryEvidence { qty: Some(Qty::ZERO), ..QueryEvidence::default() },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("covered_version").unwrap(), 0);
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.str_field("booked_qty").unwrap(), "0");
    assert_eq!(row.int_field("followups").unwrap(), 1);

    // The follow-up returns the authoritative cumulative 6 and settles it.
    thread::sleep(Duration::from_millis(120));
    let dispatch = watch.begin_query(Instant::now());
    assert_eq!(dispatch.dispatch_version, 1);
    assert!(dispatch.force_scan);
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: dispatch.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("6").unwrap()),
            booked_qty: Qty::parse("6").unwrap(),
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.int_field("covered_version").unwrap(), 1);
    assert_eq!(row.str_field("booked_qty").unwrap(), "6");
    // A late lower cumulative after booking cannot roll anything back either.
    feed_raw(&hub, &raw_order_frame(hash, &condition, "2", 9));
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1);
    assert_eq!(row.str_field("booked_qty").unwrap(), "6");
    assert_eq!(row.str_field("hinted_cumulative").unwrap(), "6");
}

/// T02: one trade that hits two bound own maker orders advances each watch with
/// only its own leg amount; neither is collapsed into the other or into the
/// top-level trade size. Duplicate / reversed delivery does not advance a
/// version, and a CONFIRMED frame lets each watch settle against its own leg.
#[test]
fn t02_same_trade_with_two_own_maker_legs_advances_each_order_independently() {
    let (hub, first) = test_hub();
    let hash_a = B256::repeat_byte(0x77);
    let hash_b = B256::repeat_byte(0x78);
    let condition = format!("0x{:064x}", 512);
    let second = hub.register(order_binding(hash_b, "client-2"));
    let leg = |hash: B256, amount: &str| {
        Json::object()
            .set("order_id", Json::str(format!("{hash:#x}")))
            .set("owner", Json::str(OWNER))
            .set("matched_amount", Json::str(amount))
            .set("price", Json::str("0.5"))
            .set("asset_id", Json::str("17"))
            .set("side", Json::str("BUY"))
    };
    let make = |status: &str, tx: Option<B256>, legs: Vec<Json>| -> String {
        Json::object()
            .set("event_type", Json::str("trade"))
            .set("id", Json::str("dual-trade"))
            .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
            .set("market", Json::str(&condition))
            .set("asset_id", Json::str("17"))
            .set("side", Json::str("SELL"))
            .set("size", Json::str("5"))
            .set("price", Json::str("0.5"))
            .set("status", Json::str(status))
            .set(
                "transaction_hash",
                match tx {
                    Some(tx) => Json::str(format!("{tx:#x}")),
                    None => Json::str(""),
                },
            )
            .set("maker_orders", Json::array(legs))
            .set("timestamp", Json::str("1"))
            .canonical_string()
    };
    let frame = make("MATCHED", None, vec![leg(hash_a, "2"), leg(hash_b, "3")]);
    feed_raw(&hub, &frame);
    for hash in [hash_a, hash_b] {
        let row = watch_row_for(&hub, hash);
        assert_eq!(row.int_field("latest_version").unwrap(), 1);
        assert_eq!(row.int_field("pending_fills").unwrap(), 1);
        assert_eq!(
            row.int_field("mismatches").unwrap(),
            0,
            "a watch must count only its own maker leg"
        );
        assert_eq!(row.str_field("booked_qty").unwrap(), "0");
    }
    // Byte-identical retransmit: frame-level dedupe, no version bump.
    feed_raw(&hub, &frame);
    assert_eq!(hub.status_json().int_field("duplicates").unwrap(), 1);
    // Reversed leg order is a different frame but the same per-order fact.
    feed_raw(&hub, &make("MATCHED", None, vec![leg(hash_b, "3"), leg(hash_a, "2")]));
    for hash in [hash_a, hash_b] {
        assert_eq!(
            watch_row_for(&hub, hash).int_field("latest_version").unwrap(),
            1,
            "reversed duplicate advanced a watch"
        );
    }

    // A CONFIRMED frame for the same trade upgrades both demands with the same
    // transaction but distinct own-leg quantities (2 for A, 3 for B).
    let tx = B256::repeat_byte(0x5c);
    feed_raw(&hub, &make("CONFIRMED", Some(tx), vec![leg(hash_a, "2"), leg(hash_b, "3")]));
    let a = first.begin_query(Instant::now());
    let b = second.begin_query(Instant::now());
    assert_eq!(a.dispatch_version, 2);
    assert_eq!(b.dispatch_version, 2);
    assert_eq!(a.private_txs, vec![tx]);
    assert_eq!(b.private_txs, vec![tx]);
    assert!(a.force_scan && b.force_scan);
    let mut ev_a = QueryEvidence::default();
    ev_a.qty = Some(Qty::parse("2").unwrap());
    ev_a.booked_qty = Qty::parse("2").unwrap();
    ev_a.trade_ids.insert("dual-trade".into());
    ev_a.trade_txs.insert(("dual-trade".into(), tx));
    ev_a.confirmed_txs.insert(tx);
    ev_a.report_txs.insert(tx, Some(Qty::parse("2").unwrap()));
    ev_a.scan_complete = true;
    first.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: a.dispatch_version,
        evidence: ev_a,
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let mut ev_b = QueryEvidence::default();
    ev_b.qty = Some(Qty::parse("3").unwrap());
    ev_b.booked_qty = Qty::parse("3").unwrap();
    ev_b.trade_ids.insert("dual-trade".into());
    ev_b.trade_txs.insert(("dual-trade".into(), tx));
    ev_b.confirmed_txs.insert(tx);
    ev_b.report_txs.insert(tx, Some(Qty::parse("3").unwrap()));
    ev_b.scan_complete = true;
    second.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: b.dispatch_version,
        evidence: ev_b,
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row_a = watch_row_for(&hub, hash_a);
    let row_b = watch_row_for(&hub, hash_b);
    assert_eq!(row_a.int_field("pending_fills").unwrap(), 0, "A leg did not settle with its own amount");
    assert_eq!(row_a.str_field("booked_qty").unwrap(), "2");
    assert_eq!(row_b.int_field("pending_fills").unwrap(), 0, "B leg did not settle with its own amount");
    assert_eq!(row_b.str_field("booked_qty").unwrap(), "3");
    assert_eq!(hub.status_json().int_field("dispatches").unwrap(), 2);
}

/// T03: a cancellation frame (fill 6, cancel the remaining 4) that carries a
/// new fill raising the authoritative cumulative to 10 must neither clear the
/// booked 6 nor let the old terminal cut at 6 be delivered. Only the same job's
/// next coherent read at 10 delivers the terminal, exactly once.
#[test]
fn t03_cancellation_with_new_fill_never_clears_or_delivers_a_stale_terminal() {
    use crate::polymarket::wake::TerminalStep;
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    // Book the first 6 partial fill through the existing report state.
    feed_raw(&hub, &raw_order_frame(hash, &condition, "6", 1));
    let d = watch.begin_query(Instant::now());
    assert_eq!(d.dispatch_version, 1);
    assert!(d.force_scan);
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: d.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("6").unwrap()),
            booked_qty: Qty::parse("6").unwrap(),
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.str_field("booked_qty").unwrap(), "6");
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);

    // Cancel the remaining 4 while a new fill raises the authoritative
    // cumulative to 10. CANCELLATION is only a refresh request: booked stays 6.
    let cancel = Json::parse(&raw_order_frame(hash, &condition, "10", 2))
        .unwrap()
        .set("type", Json::str("CANCELLATION"))
        .set("status", Json::str("CANCELED"))
        .canonical_string();
    feed_raw(&hub, &cancel);
    let row = watch_row(&hub);
    assert_eq!(row.str_field("booked_qty").unwrap(), "6", "CANCELLATION cleared a booked fill");
    assert_eq!(row.str_field("hinted_cumulative").unwrap(), "10");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.get("terminal").and_then(Json::as_bool), Some(false));

    // An old terminal cut at 6 (the pre-new-fill quantity) cannot be delivered
    // below the uncovered cumulative hint 10.
    let d = watch.begin_query(Instant::now());
    assert_eq!(d.dispatch_version, 3);
    assert!(d.force_scan);
    assert_eq!(
        watch.terminal_step(
            d.dispatch_version,
            K::Canceled,
            Qty::parse("6").unwrap(),
            true,
            || panic!("terminal below the new cumulative fill must not be delivered")
        ),
        Ok(TerminalStep::Retry)
    );
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: d.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("6").unwrap()),
            booked_qty: Qty::parse("6").unwrap(),
            status_terminal: true,
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.get("terminal").and_then(Json::as_bool), Some(false));
    assert_eq!(row.str_field("booked_qty").unwrap(), "6", "a stale terminal cut cleared/raised booked");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    assert_eq!(row.int_field("covered_version").unwrap(), 1);

    // After the bounded backoff the same job re-reads the authoritative 10 and
    // only then delivers the terminal once.
    thread::sleep(Duration::from_millis(120));
    let d = watch.begin_query(Instant::now());
    assert_eq!(d.dispatch_version, 3);
    let mut delivered = 0u32;
    assert_eq!(
        watch.terminal_step(
            d.dispatch_version,
            K::Canceled,
            Qty::parse("10").unwrap(),
            true,
            || {
                delivered += 1;
                true
            }
        ),
        Ok(TerminalStep::Delivered)
    );
    assert_eq!(delivered, 1);
    watch.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: d.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("10").unwrap()),
            booked_qty: Qty::parse("10").unwrap(),
            status_terminal: true,
            terminal_report_emitted: true,
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row = watch_row(&hub);
    assert_eq!(row.get("terminal").and_then(Json::as_bool), Some(true));
    assert_eq!(row.str_field("booked_qty").unwrap(), "10");
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.int_field("covered_version").unwrap(), 3);
    // A repeat attempt on the same watch is inert: no second terminal.
    assert_eq!(
        watch.terminal_step(
            3,
            K::Canceled,
            Qty::parse("10").unwrap(),
            true,
            || panic!("terminal delivered twice")
        ),
        Ok(TerminalStep::Retry)
    );
}

/// T08 (wake layer): 100 distinct economic updates for order B arrive while
/// order A's query is in flight. B coalesces into one cumulative demand at its
/// latest version; A is untouched and still lands its own valid observation.
/// Each order owns exactly one query; no shared state or extra dispatch exists.
#[test]
fn t08_hundred_unrelated_updates_do_not_starve_an_independent_order() {
    let (hub, first) = test_hub();
    let hash_a = B256::repeat_byte(0x77);
    let hash_b = B256::repeat_byte(0x78);
    let condition = format!("0x{:064x}", 512);
    let second = hub.register(OrderBinding {
        order_id: Some(format!("{hash_b:#x}")),
        client_id: "client-2".into(),
        condition: condition.clone(),
        asset_id: "17".into(),
        side: Side::Buy,
        requested: Qty::parse("100").unwrap(),
        order_kind: "GTC".into(),
        owner: OWNER.into(),
    });
    feed_raw(&hub, &raw_order_frame(hash_a, &condition, "6", 1));
    let a = first.begin_query(Instant::now());
    assert_eq!(a.dispatch_version, 1);
    for q in 1..=100i64 {
        let frame = Json::parse(&raw_order_frame(hash_b, &condition, &q.to_string(), q + 1))
            .unwrap()
            .set("original_size", Json::str("100"))
            .canonical_string();
        feed_raw(&hub, &frame);
    }
    let row_b = watch_row_for(&hub, hash_b);
    assert_eq!(row_b.int_field("latest_version").unwrap(), 100);
    assert_eq!(row_b.int_field("pending_fills").unwrap(), 1, "B updates must coalesce");
    assert_eq!(row_b.int_field("covered_version").unwrap(), 0);
    assert_eq!(row_b.str_field("hinted_cumulative").unwrap(), "100");
    let row_a = watch_row_for(&hub, hash_a);
    assert_eq!(row_a.int_field("latest_version").unwrap(), 1, "unrelated updates touched A");
    assert_eq!(row_a.int_field("pending_fills").unwrap(), 1);

    // A's in-flight query still lands a valid observation for its own token and
    // settles only A; B's 100 updates remain pending for its own single query.
    first.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: a.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("6").unwrap()),
            booked_qty: Qty::parse("6").unwrap(),
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row_a = watch_row_for(&hub, hash_a);
    assert_eq!(row_a.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row_a.str_field("booked_qty").unwrap(), "6");
    assert_eq!(row_a.int_field("covered_version").unwrap(), 1);
    let row_b = watch_row_for(&hub, hash_b);
    assert_eq!(row_b.str_field("booked_qty").unwrap(), "0");
    assert_eq!(row_b.int_field("pending_fills").unwrap(), 1);

    thread::sleep(Duration::from_millis(120));
    let b = second.begin_query(Instant::now());
    assert_eq!(b.dispatch_version, 100);
    assert!(b.force_scan);
    second.finish_query(QueryOutcome {
        at: Instant::now(),
        poll: Duration::from_millis(100),
        dispatch_version: b.dispatch_version,
        evidence: QueryEvidence {
            qty: Some(Qty::parse("100").unwrap()),
            booked_qty: Qty::parse("100").unwrap(),
            scan_complete: true,
            ..QueryEvidence::default()
        },
        error: None,
        rate_wait: None,
        pages_pending: false,
    });
    let row_b = watch_row_for(&hub, hash_b);
    assert_eq!(row_b.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row_b.str_field("booked_qty").unwrap(), "100");
    assert_eq!(row_b.int_field("covered_version").unwrap(), 100);
    let status = hub.status_json();
    assert_eq!(status.int_field("tracked_orders").unwrap(), 2);
    assert_eq!(status.int_field("dispatches").unwrap(), 2, "one query per order, no extra dispatch");
    assert_eq!(status.int_field("wakes").unwrap(), 0);
}

/// T04 (wake layer): a reconnect gap invalidates the old connection's
/// ambiguous hints and frame dedupe. A watch bound after the gap starts clean
/// (the old candidate is not replayed); the identical frame on the new
/// generation is accepted once and its first query is a forced full scan.
#[test]
fn t04_reconnect_gap_discards_old_ambiguous_hints_and_accepts_clean_replay() {
    let hub = unbound_hub();
    let hash = B256::repeat_byte(0x99);
    let condition = format!("0x{:064x}", 512);
    let frame = raw_order_frame(hash, &condition, "6", 1);
    feed_raw(&hub, &frame);
    assert_eq!(hub.status_json().int_field("ambiguous").unwrap(), 1);
    hub.stream_metrics().gaps.fetch_add(1, Ordering::Release);
    hub.write_status(true);
    let watch = hub.register(order_binding(hash, "client-1"));
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 0, "old-generation hint leaked across the gap");
    assert_eq!(row.int_field("pending_fills").unwrap(), 0);
    assert_eq!(row.get("coverage_gap").and_then(Json::as_bool), Some(false));
    feed_raw(&hub, &frame);
    let row = watch_row(&hub);
    assert_eq!(
        row.int_field("latest_version").unwrap(),
        1,
        "the same frame from the new connection must be accepted"
    );
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    let d = watch.begin_query(Instant::now());
    assert_eq!(d.dispatch_version, 1);
    assert!(d.force_scan);
}

/// Unknown ids stay ambiguous in a bounded index and only bind when the trusted
/// own order identity becomes known; empty/mismatched owner never claims.
#[test]
fn unknown_hint_is_ambiguous_until_own_order_binds_then_wakes() {
    let hub = HintHub::new(
        H1Config {
            url: "ws://127.0.0.1:9/ws/user".into(),
            ca_der: None,
            ping: Duration::from_secs(10),
            pong_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_millis(500),
            reconnect: Duration::from_millis(200),
            max_reconnect: Duration::from_millis(800),
            queue: 64,
            status_file: None,
        },
    );
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    for index in 0..10 {
        let trade = raw_trade_frame(hash, &condition, &format!("trade-{index}"), "6", index);
        feed_raw(&hub, &trade);
    }
    let status = hub.status_json();
    // Each unknown trade names two unbound ids (our prospective maker order and
    // the unrelated taker); both stay in the bounded ambiguous index.
    assert_eq!(status.int_field("ambiguous").unwrap(), 20);
    assert_eq!(status.int_field("wakes").unwrap(), 0);
    // Binding the trusted own order replays the bounded candidates.
    let watch = hub.register(OrderBinding {
        order_id: Some(format!("{hash:#x}")),
        client_id: "client-1".into(),
        condition: condition.clone(),
        asset_id: "17".into(),
        side: Side::Buy,
        requested: Qty::parse("10").unwrap(),
        order_kind: "GTC".into(),
        owner: OWNER.into(),
    });
    let row = hub.status_json().get("orders").and_then(Json::as_array).unwrap()[0].clone();
    assert_eq!(row.int_field("latest_version").unwrap(), 10, "each distinct trade candidate replays");
    // A wrongly-attributed frame (different owner) is not applied.
    let mut wrong = Json::parse(&raw_trade_frame(hash, &condition, "bad-trade", "5", 99)).unwrap();
    let mut legs = wrong.get("maker_orders").unwrap().as_array().unwrap().clone();
    let mut leg = legs.remove(0);
    leg = leg.set("owner", Json::str("someone-else"));
    wrong = wrong.set("maker_orders", Json::array(vec![leg]));
    let decoded = decode_frame(&wrong.canonical_string());
    for observation in decoded.observations {
        hub.on_observation(observation);
    }
    let row = hub.status_json().get("orders").and_then(Json::as_array).unwrap()[0].clone();
    assert_eq!(row.int_field("latest_version").unwrap(), 10, "mismatched owner advanced a bound order");
    assert!(hub.status_json().int_field("mismatched").unwrap() >= 1);
    let _ = watch;
}

/// Decoder contract: raw fields kept; cumulative not treated as increment;
/// a multi-maker trade fans out per `maker_orders[].matched_amount`; malformed
/// frames are ignored without partial attribution; identical frames share a
/// fingerprint.
#[test]
fn decoder_keeps_raw_maker_legs_and_ignores_malformed_frames() {
    let order = raw_order_frame(B256::repeat_byte(0x77), "0x01", "6", 10);
    let decoded = decode_frame(&order);
    assert_eq!(decoded.ignored, 0);
    let Observation::Order(row) = &decoded.observations[0] else { panic!("order expected") };
    assert_eq!(row.size_matched, Qty::parse("6").unwrap());
    assert_eq!(row.original_size, Some(Qty::parse("10").unwrap()));
    assert_eq!(row.order_type.as_deref(), Some("GTC"));
    assert_eq!(row.event_kind.as_deref(), Some("UPDATE"));
    assert_eq!(row.status.as_deref(), Some("LIVE"));

    let hash_a = B256::repeat_byte(0x77);
    let hash_b = B256::repeat_byte(0x78);
    let trade = Json::object()
        .set("event_type", Json::str("trade"))
        .set("id", Json::str("trade-multi"))
        .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
        .set("market", Json::str("0x01"))
        .set("asset_id", Json::str("17"))
        .set("side", Json::str("SELL"))
        .set("size", Json::str("9"))
        .set("price", Json::str("0.5"))
        .set("status", Json::str("MATCHED"))
        .set("transaction_hash", Json::str(""))
        .set(
            "maker_orders",
            Json::array(vec![
                Json::object()
                    .set("order_id", Json::str(format!("{hash_a:#x}")))
                    .set("matched_amount", Json::str("6"))
                    .set("side", Json::str("BUY")),
                Json::object()
                    .set("order_id", Json::str(format!("{hash_b:#x}")))
                    .set("matched_amount", Json::str("3"))
                    .set("side", Json::str("BUY")),
            ]),
        )
        .set("timestamp", Json::str("11"))
        .canonical_string();
    let decoded = decode_frame(&trade);
    assert_eq!(decoded.ignored, 0);
    let Observation::Trade(row) = &decoded.observations[0] else { panic!("trade expected") };
    assert_eq!(row.maker_orders.len(), 2);
    assert_eq!(row.maker_orders[0].order_id, format!("{hash_a:#x}"));
    assert_eq!(row.maker_orders[0].matched_amount, Qty::parse("6").unwrap());
    assert_eq!(row.maker_orders[1].order_id, format!("{hash_b:#x}"));
    assert_eq!(row.maker_orders[1].matched_amount, Qty::parse("3").unwrap());
    assert_eq!(row.size, Some(Qty::parse("9").unwrap()));
    assert_eq!(row.transaction_hash, None);

    // Identical content -> identical fingerprint; repeating a frame cannot bump.
    let again_a = decode_frame(&trade).observations[0].fingerprint();
    assert_eq!(row.fingerprint, again_a);

    // Malformed maker leg rejects the whole trade rather than attributing a
    // partial leg list.
    let broken = Json::parse(&trade)
        .unwrap()
        .set(
            "maker_orders",
            Json::array(vec![
                Json::object().set("order_id", Json::str(format!("{hash_a:#x}"))).set("matched_amount", Json::str("6")),
                Json::object().set("order_id", Json::str(format!("{hash_b:#x}"))).set("matched_amount", Json::str("not-a-number")),
            ]),
        )
        .canonical_string();
    let decoded = decode_frame(&broken);
    assert_eq!(decoded.observations.len(), 0);
    assert_eq!(decoded.ignored, 1);
    let decoded = decode_frame("not json");
    assert_eq!(decoded.observations.len(), 0);
    assert_eq!(decoded.ignored, 1);
    let decoded = decode_frame(r#"{"event_type":"something-else"}"#);
    assert_eq!(decoded.ignored, 1);
}

/// H1 defaults off and loopback-only URL rules; official URL requires LIVE.
#[test]
fn h1_config_is_off_by_default_and_rejects_non_loopback_urls() {
    let empty = Json::object();
    assert!(H1Config::parse(&empty, true, None).unwrap().is_none());
    let disabled = Json::object().set("h1", Json::object().set("enabled", Json::Bool(false)));
    assert!(H1Config::parse(&disabled, true, None).unwrap().is_none());
    let enabled = Json::object().set(
        "h1",
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("url", Json::str("ws://127.0.0.1:9000/ws/user")),
    );
    let parsed = H1Config::parse(&enabled, false, None).unwrap().unwrap();
    assert_eq!(parsed.url, "ws://127.0.0.1:9000/ws/user");
    assert_eq!(parsed.ping, Duration::from_secs(10));
    // Non-loopback host is rejected; only the exact official URL is allowed.
    let external = Json::object().set(
        "h1",
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("url", Json::str("wss://evil.example/ws/user")),
    );
    assert!(H1Config::parse(&external, true, None).is_err());
    let official = Json::object().set(
        "h1",
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("url", Json::str(crate::polymarket::private_stream::OFFICIAL_USER_WS)),
    );
    assert!(H1Config::parse(&official, false, None).is_err(), "controlled mode must not dial the official host");
    assert!(H1Config::parse(&official, true, None).unwrap().is_some());
    // A loopback wss endpoint requires an explicit local CA.
    let wss = Json::object().set(
        "h1",
        Json::object()
            .set("enabled", Json::Bool(true))
            .set("url", Json::str("wss://localhost:9000/ws/user")),
    );
    assert!(H1Config::parse(&wss, false, None).is_err());
}

// ---------------------------------------------------------------------------
// R1.3a: Transport::watch fills the finalized balance cut + fill coverage
// ---------------------------------------------------------------------------

/// Watch must return the exact cut identity used for balances and only cover
/// Core fills whose finalized receipt matches the cut. A fill at a later block
/// than the cut, a wrong venue order, or a wrong quantity stays uncovered.
#[test]
fn watch_supplies_balance_cut_and_only_exact_finalized_fill_coverage() {
    let fixture = Fixture::start(false);
    let _ = fixture.client.clone();
    let watch = {
        // Build the same read closure the Service uses (wrapped in Arc<Transport>).
        Arc::new(Transport {
            scheduler: crate::reconciliation::Scheduler::new().unwrap(),
            client: fixture.client.clone(),
            addr: "loopback".into(),
            capability: "test".into(),
            stream: Mutex::new(None),
        })
        .watch()
    };
    // Give the running schedule a moment; the watch closure uses the same client.
    let native = format!("137:{}:5", fixture.tx1);
    let covered = FillIdentity {
        native_trade_id: native.clone(),
        venue_order_id: format!("{:#x}", fixture.order_hash),
        instrument: fixture.claim.instrument.as_str().to_owned(),
        side: Side::Buy,
        qty: Cash::parse("4").unwrap(),
        gross_quote: Some(Cash::parse("2").unwrap()),
        fee: Cash::parse("0.01").unwrap(),
        fee_asset: "pUSD".into(),
    };
    let wrong_qty = FillIdentity { qty: Cash::parse("5").unwrap(), ..covered.clone() };
    let wrong_order = FillIdentity {
        venue_order_id: format!("{:#x}", B256::repeat_byte(0x99)),
        ..covered.clone()
    };
    let cut = watch(WatchInput {
        retired: Default::default(),
        managed_pm: Default::default(),
        fills: vec![covered.clone(), wrong_qty, wrong_order],
    })
    .expect("watch with matching finalized fill must succeed");
    let balance_cut = cut.pm_cut.expect("finalized balance cut identity");
    assert_eq!(balance_cut.chain_id, 137);
    assert_eq!(balance_cut.wallet, format!("{:#x}", fixture.wallet.funder).to_ascii_lowercase());
    assert_eq!(balance_cut.block_number, 120);
    assert_eq!(balance_cut.block_hash, format!("{:#x}", B256::repeat_byte(0x88)));
    assert_eq!(balance_cut.claims.get(fixture.claim.instrument.as_str()).map(String::as_str), Some("17"));
    assert_eq!(cut.pm_claim_assets.get(fixture.claim.instrument.as_str()).map(String::as_str), Some("17"));
    // Only the exact matching fill is covered; mismatches are omitted.
    assert_eq!(cut.pm_fill_coverage.len(), 1);
    let proof = cut.pm_fill_coverage.get(&native).unwrap();
    assert_eq!(proof.tx_hash, format!("{:#x}", fixture.tx1));
    assert_eq!(proof.log_index, 5);
    assert_eq!(proof.block_number, 100);
    assert_eq!(proof.block_hash, format!("{:#x}", B256::repeat_byte(0x76)));
    assert_eq!(proof.order_hash, format!("{:#x}", fixture.order_hash));
    assert_eq!(proof.shares, Cash::parse("4").unwrap());
    assert_eq!(proof.gross_quote, Cash::parse("2").unwrap());
    assert_eq!(proof.fee, Cash::parse("0.01").unwrap());
    assert_eq!(proof.side, Side::Buy);
    assert_eq!(proof.fee_asset, "pUSD");
    drop(fixture);
}

fn recovery_fixture() -> (Fixture, Transport, OrderEntry) {
    use myrmeon_core::ids::{ClientOrderId, LogicalOrderId, StrategyId};
    let fixture = Fixture::with_scheduler(false, true, false, false);
    {
        let mut state = fixture.state.lock().unwrap();
        state.pages[0].rows.clear();
        state.order_qty = "0".into();
        state.missing_primary = true;
    }
    let transport = Transport {
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        client: fixture.client.clone(),
        addr: "loopback".into(),
        capability: "test".into(),
        stream: Mutex::new(None),
    };
    let mut entry = OrderEntry::install(
        LogicalOrderId(Digest::from_bytes([0x33; 32])),
        ClientOrderId::new("desk", 1).unwrap(),
        StrategyId::new("desk-tickets").unwrap(),
        fixture.client.venue.clone(), fixture.claim.instrument.clone(),
        Product::PredictionClaim, Side::Buy, Price::parse("0.5").unwrap(),
        Cash::parse("10").unwrap(), Cash::parse("5").unwrap(), Cash::ZERO, 0, 1, 1,
    );
    entry.native_order = Some(NativeOrder {
        order_type: "GTC".into(),
        post_only: Some(true),
        ..Default::default()
    });
    entry.writer_started = true;
    entry.state = OrderState::Acked;
    entry.venue_order_id = Some(format!("{:#x}", fixture.order_hash));
    (fixture, transport, entry)
}

#[test]
fn recovery_lookup_missing_primary_still_reads_trades_and_checks_owner() {
    let (fixture, transport, entry) = recovery_fixture();
    let check = || transport.verify_restored_orders(std::slice::from_ref(&entry));
    assert!(check().err().unwrap().to_string().contains("ORDER_LOOKUP_NOT_FOUND"));
    let row = {
        let state = fixture.state.lock().unwrap();
        assert_eq!((state.order_requests, state.filtered_requests, state.trade_requests), (1, 1, 1));
        order_row(&state)
    };
    fixture.state.lock().unwrap().open_orders = vec![row.clone()];
    assert_eq!(check().unwrap().len(), 1);
    fixture.state.lock().unwrap().open_orders = vec![row.set("owner", Json::str("wrong"))];
    assert!(check().is_err());
    assert_eq!(entry.reserved_cash, Cash::parse("5").unwrap());
    assert!(fixture.reports.try_recv().is_err());
}

#[cfg(not(feature = "controlled-claim-custody"))]
#[test]
fn recovery_lookup_reserved_uses_independent_inventory_without_order_get() {
    let (fixture, transport, mut entry) = recovery_fixture();
    let held = BTreeSet::from([entry.client_order_id.as_str().to_owned()]);
    let check = |entry: &OrderEntry| transport.verify_reserved_wallet(
        std::slice::from_ref(entry), recovery_history::Book::default(), &held,
    );
    let history = check(&entry).unwrap();
    assert_eq!(history.str_field("scope"), Ok("REGISTERED_CONDITIONS"));
    let row = {
        let state = fixture.state.lock().unwrap();
        assert_eq!((state.order_requests, state.filtered_requests), (0, 0));
        assert_eq!((state.wallet_requests, state.trade_requests, state.log_requests), (1, 1, 2));
        order_row(&state)
    };
    fixture.state.lock().unwrap().open_orders = vec![row.clone()];
    check(&entry).unwrap();
    for (key, value) in [("owner", "wrong"), ("price", "0.51"), ("size_matched", "1"), ("expiration", "1")] {
        fixture.state.lock().unwrap().open_orders = vec![row.clone().set(key, Json::str(value))];
        assert!(check(&entry).is_err());
        let bounded = transport.review_current(std::slice::from_ref(&entry), &held);
        assert_eq!(bounded.is_ok(), key == "size_matched", "{key}");
        assert_eq!(entry.reserved_cash, Cash::parse("5").unwrap());
    }
    fixture.state.lock().unwrap().open_orders = vec![row];
    entry.venue_order_id = None;
    assert!(check(&entry).is_err());
    transport.save_recovery_candidate_for_test(&entry, [0x77; 32]).unwrap();
    check(&entry).unwrap();
    entry.venue_order_id = Some(format!("{:#x}", B256::repeat_byte(0x66)));
    assert!(check(&entry).is_err());
    assert_eq!(entry.reserved_cash, Cash::parse("5").unwrap());
    assert_eq!(fixture.state.lock().unwrap().order_requests, 0);
    assert!(fixture.reports.try_recv().is_err());
}

#[cfg(not(feature = "controlled-claim-custody"))]
#[test]
fn recovery_lookup_reserved_unavailable_index_requires_independent_complete_reads() {
    let (fixture, transport, entry) = recovery_fixture();
    let held = BTreeSet::from([entry.client_order_id.as_str().to_owned()]);
    let check = |scope: &BTreeSet<String>| transport.review_wallet(
        std::slice::from_ref(&entry), recovery_history::Book::default(), scope,
    ).map_err(|issue| issue.code);
    fixture.state.lock().unwrap().log_error = Some(-32601);
    let proof = check(&held).unwrap();
    assert_eq!(proof.str_field("status"), Ok("RESERVED_REVIEW_ONLY"));
    assert_eq!(proof.get("chain_check").unwrap().str_field("status"), Ok("LOG_METHOD_UNAVAILABLE"));
    {
        let mut peer = fixture.state.lock().unwrap();
        assert_eq!((peer.wallet_requests, peer.trade_requests, peer.log_requests), (2, 3, 1));
        assert_eq!(peer.order_requests, 0);
        peer.changed_wallet_page = Some(peer.trade_requests + 3);
    }
    assert_eq!(check(&held), Err("WALLET_EXECUTION_CONFLICT"));
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.changed_balance_after_reads = Some(peer.trade_requests + 3);
    }
    assert_eq!(check(&held), Err("FUNDING_INVENTORY_UNVERIFIED"));
    fixture.state.lock().unwrap().log_mixed = true;
    assert_eq!(check(&held), Err("WALLET_LOGS_UNVERIFIED"));
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.log_mixed = false;
        peer.log_error = Some(-32603);
    }
    assert_eq!(check(&held), Err("WALLET_LOGS_UNVERIFIED"));
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.log_error = Some(-32601);
        let row = order_row(&peer);
        peer.open_orders = vec![row];
    }
    assert_eq!(check(&BTreeSet::new()), Err("WALLET_LOGS_UNVERIFIED"));
    fixture.state.lock().unwrap().open_orders.clear();
    fixture.state.lock().unwrap().pages[0].next = "REPEATED".into();
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.pages.push(TradePage { after: Some("REPEATED".into()), rows: Vec::new(), next: "REPEATED".into() });
    }
    assert_eq!(check(&held), Err("TRADE_PAGES_INCOMPLETE"));
    assert_eq!(entry.reserved_cash, Cash::parse("5").unwrap());
    assert!(fixture.reports.try_recv().is_err());
}

#[cfg(not(feature = "controlled-claim-custody"))]
#[test]
fn recovery_lookup_reserved_rechecks_booked_fill_without_releasing_or_hiding_late_fills() {
    let (fixture, transport, mut entry) = recovery_fixture();
    let held = BTreeSet::from([entry.client_order_id.as_str().to_owned()]);
    let tx = fixture.tx1;
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.log_error = Some(-32601);
        let trade = trade_frame_for(&peer.claim, &peer.wallet, peer.order_hash, "trade-1", "4",
            "CONFIRMED", Some(tx), 10);
        peer.pages[0].rows.push(Json::parse(&trade).unwrap());
    }
    let check = |entry: &OrderEntry| {
        let book = recovery_history::Book::from_orders(std::iter::once(entry)).unwrap();
        transport.review_wallet(std::slice::from_ref(entry), book, &held).map_err(|issue| issue.code)
    };
    assert_eq!(check(&entry), Err("WALLET_EXECUTION_CONFLICT"));
    entry.state = OrderState::PartiallyFilled;
    entry.filled_qty = Cash::parse("4").unwrap();
    entry.fees = Cash::parse("0.01").unwrap();
    entry.reserved_cash = Cash::parse("3").unwrap();
    entry.fills.push(myrmeon_core::oms::FillRecord {
        claim_position: Some(ClaimPosition { height: 100, log_index: 5, block_hash: Digest::from_bytes([0x76; 32]) }),
        gross_quote: Some(Cash::parse("2").unwrap()),
        native_trade_id: format!("137:{tx:#x}:5"),
        fill_digest: Digest::from_bytes([0xaa; 32]),
        qty: entry.filled_qty,
        price: entry.price,
        fee: entry.fees,
        fee_asset: AssetId::new("pUSD").unwrap(),
        at_ns: 10,
        order_transaction_ns: None,
        trade_occurrence_ns: None,
        venue_order_id: entry.venue_order_id.clone().unwrap(),
        source_report_digest: Digest::from_bytes([0xbb; 32]),
    });
    assert_eq!(check(&entry).unwrap().int_field("fill_count"), Ok(1));
    entry.fills[0].claim_position = None;
    entry.fills[0].gross_quote = None;
    let legacy = check(&entry).unwrap();
    assert_eq!(legacy.int_field("legacy_missing_position"), Ok(1));
    assert_eq!(legacy.int_field("legacy_missing_gross"), Ok(1));
    assert_eq!(entry.fills[0].claim_position, None);
    assert_eq!(entry.fills[0].gross_quote, None);
    fixture.state.lock().unwrap().receipts[0].fee += 1;
    assert_eq!(check(&entry), Err("HISTORY_AMOUNT_CONFLICT"));
    fixture.state.lock().unwrap().pages[0].rows.clear();
    assert_eq!(check(&entry), Err("HISTORY_RECEIPT_MISSING"));
    assert_eq!(entry.reserved_cash, Cash::parse("3").unwrap());
    assert_eq!(fixture.state.lock().unwrap().order_requests, 0);
    assert!(fixture.reports.try_recv().is_err());
}

#[cfg(not(feature = "controlled-claim-custody"))]
#[test]
fn recovery_lookup_reserved_three_completed_fills_and_distinct_unknown() {
    use myrmeon_core::ids::{ClientOrderId, LogicalOrderId};
    let (fixture, transport, mut completed) = recovery_fixture();
    let mut unknown = completed.clone();
    unknown.id = LogicalOrderId(Digest::from_bytes([0x45; 32]));
    unknown.client_order_id = ClientOrderId::new("desk", 2).unwrap();
    unknown.venue_order_id = Some(format!("{:#x}", B256::repeat_byte(0x66)));
    unknown.state = OrderState::Unknown;
    let held = BTreeSet::from([unknown.client_order_id.as_str().to_owned()]);
    completed.state = OrderState::Filled;
    completed.filled_qty = completed.qty;
    completed.terminal_cumulative_qty = Some(completed.qty);
    completed.reserved_cash = Cash::ZERO;
    completed.fees = Cash::parse("0.025").unwrap();
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.log_error = Some(-32601);
        peer.receipts.clear();
        for (i, size) in [4u128, 3, 3].into_iter().enumerate() {
            let tx = B256::repeat_byte(0x5a + i as u8);
            let block = 100 + i as u64;
            let byte = 0x70 + i as u8;
            let trade = trade_frame_for(&peer.claim, &peer.wallet, peer.order_hash, &format!("trade-{i}"),
                &size.to_string(), "CONFIRMED", Some(tx), 10);
            peer.pages[0].rows.push(Json::parse(&trade).unwrap());
            peer.receipts.push(ReceiptSpec {
                tx, block_number: block, block_hash: B256::repeat_byte(byte), log_index: 5,
                shares: size * 1_000_000, quote: size * 500_000, fee: size * 2_500,
            });
            completed.fills.push(myrmeon_core::oms::FillRecord {
                claim_position: (i == 2).then_some(ClaimPosition {
                    height: block, log_index: 5, block_hash: Digest::from_bytes([byte; 32]),
                }),
                gross_quote: (i != 0).then_some(Cash::from_raw(size as i128 * 50_000_000)),
                native_trade_id: format!("137:{tx:#x}:5"),
                fill_digest: Digest::from_bytes([byte; 32]),
                qty: Cash::parse(&size.to_string()).unwrap(),
                price: completed.price,
                fee: Cash::from_raw(size as i128 * 250_000),
                fee_asset: AssetId::new("pUSD").unwrap(),
                at_ns: 10,
                order_transaction_ns: None,
                trade_occurrence_ns: None,
                venue_order_id: completed.venue_order_id.clone().unwrap(),
                source_report_digest: Digest::from_bytes([byte + 1; 32]),
            });
        }
    }
    let original = completed.fills.clone();
    let review = |history: &OrderEntry| {
        let book = recovery_history::Book::from_orders([history, &unknown].into_iter())?;
        transport.review_wallet(std::slice::from_ref(&unknown), book, &held)
    };
    let mut acknowledged = unknown.clone();
    acknowledged.id = LogicalOrderId(Digest::from_bytes([0x46; 32]));
    acknowledged.client_order_id = ClientOrderId::new("desk", 3).unwrap();
    acknowledged.venue_order_id = Some(format!("{:#x}", B256::repeat_byte(0x67)));
    acknowledged.state = OrderState::Acked;
    // Only the current wallet index is available after the original lookup.
    // Neither the live sibling nor the three completed fills require history.
    transport.review_current(&[unknown.clone(), acknowledged, completed.clone()], &held).unwrap();
    assert_eq!(fixture.state.lock().unwrap().order_requests, 0);
    let current = || transport.review_current(std::slice::from_ref(&unknown), &held);
    let before = current().unwrap();
    assert_eq!(before.str_field("status"), Ok("CURRENT_INVENTORY_ONLY"));
    assert_eq!(fixture.state.lock().unwrap().trade_requests, 0);
    assert!(fixture.receipt_requests().is_empty());
    // A wallet fill unrelated to the retained order remains a negative
    // fact even if both indexes later omit it. Only exact association of
    // all three original fills plus matching receipts can retire it.
    let audit = |history: Option<&OrderEntry>, required: &BTreeSet<Digest>| {
        let book = recovery_history::Book::from_orders(history.into_iter().chain([&unknown])).unwrap();
        transport.audit_history(book, std::slice::from_ref(&unknown), required)
    };
    let outside = audit(None, &BTreeSet::new()).unwrap_err();
    assert_eq!(outside.code, "EXTERNAL_WALLET_FILL_UNRESOLVED");
    assert_eq!(outside.external.len(), 3);
    let rows = std::mem::take(&mut fixture.state.lock().unwrap().pages[0].rows);
    assert_eq!(audit(None, &outside.external).unwrap_err().code, "HISTORY_RECEIPT_MISSING");
    fixture.state.lock().unwrap().pages[0].rows = rows;
    assert!(audit(Some(&completed), &outside.external).is_ok());
    let proof = review(&completed).unwrap();
    assert_eq!(proof.int_field("fill_count"), Ok(3));
    assert_eq!(proof.int_field("legacy_missing_position"), Ok(2));
    assert_eq!(proof.int_field("legacy_missing_gross"), Ok(1));
    assert_eq!(proof.str_field("status"), Ok("RESERVED_REVIEW_ONLY"));
    assert_eq!(completed.fills, original);
    let mut bad = completed.clone();
    bad.fills[1].fee_asset = AssetId::new("USD").unwrap();
    let issue = review(&bad).unwrap_err().project(Json::object());
    assert_eq!(issue.str_field("stage"), Ok("LOCAL_HISTORY"));
    assert_eq!(issue.str_field("field"), Ok("fee_asset"));
    assert_eq!(issue.str_field("local_ref"), Ok("order-1/fill-2"));
    assert_eq!(issue.bool_field("retryable"), Ok(false));
    assert!(!issue.canonical_string().contains("0x"));
    bad = completed.clone();
    bad.fills[1].native_trade_id = original[0].native_trade_id.clone();
    assert_eq!(review(&bad).unwrap_err().code, "HISTORY_ID_COLLISION");
    bad = completed.clone();
    bad.fills[1].price = Price::parse("0.51").unwrap();
    assert_eq!(review(&bad).unwrap_err().code, "HISTORY_PRICE_MISMATCH");
    bad = completed.clone();
    bad.fills[1].venue_order_id = unknown.venue_order_id.clone().unwrap();
    assert_eq!(review(&bad).unwrap_err().code, "HISTORY_IDENTITY_CONFLICT");
    fixture.state.lock().unwrap().receipt_visible = false;
    assert!(review(&completed).is_err());
    assert_eq!(current().unwrap(), before);
    fixture.state.lock().unwrap().receipt_visible = true;
    fixture.state.lock().unwrap().receipts[0].quote += 1;
    let issue = review(&completed).unwrap_err().project(Json::object());
    assert_eq!(issue.str_field("stage"), Ok("CHAIN_RECEIPTS"));
    assert_eq!(issue.str_field("field"), Ok("gross_quote"));
    assert_eq!(issue.str_field("local_ref"), Ok("order-1/fill-1"));
    assert_eq!(unknown.state, OrderState::Unknown);
    assert_eq!(unknown.reserved_cash, Cash::parse("5").unwrap());
    assert_eq!(fixture.state.lock().unwrap().order_requests, 0);
    assert!(fixture.reports.try_recv().is_err());
}

#[test]
fn recovery_lookup_closed_market_blocks_only_its_new_placement() {
    let (fixture, transport, _) = recovery_fixture();
    let market = Json::object()
        .set("version", Json::str("v1"))
        .set("id", Json::str("101"))
        .set("conditionId", Json::str(format!("0x{:064x}", 512)))
        .set("negRisk", Json::Bool(false))
        .set("outcomes", Json::str(r#"["Yes","No"]"#))
        .set("clobTokenIds", Json::str(r#"["17","18"]"#))
        .set("acceptingOrders", Json::Bool(true))
        .set("closed", Json::Bool(false));
    Transport::require_active_market(&fixture.claim, &market).unwrap();
    let closed = market.set("closed", Json::Bool(true));
    assert!(Transport::require_active_market(&fixture.claim, &closed).is_err());
    transport.verify_funding_inventory().unwrap();
    assert_eq!(fixture.state.lock().unwrap().order_requests, 0);
}

fn watch_reader(fixture: &Fixture) -> crate::account_watch::Read {
    let transport = Arc::new(Transport {
        scheduler: crate::reconciliation::Scheduler::new().unwrap(),
        client: fixture.client.clone(),
        addr: "loopback".into(),
        capability: "test".into(),
        stream: Mutex::new(None),
    });
    let read = transport.watch();
    Box::new(move |input| {
        let _lifetime = &transport;
        read(input)
    })
}

/// R1.3b/T06: the wallet open-order row and `/data/order` both report stale
/// cumulative 0 while the trade list + finalized receipt prove an own fill of
/// 6. A disagreement cannot attest a cumulative quantity. Once both CLOB
/// rows catch up, exactly the same receipt must make the six usable.
#[test]
fn watch_signals_authoritative_own_fill_while_wallet_and_order_rows_are_stale_zero() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let wallet_row = Json::object()
        .set("id", Json::str(format!("{:#x}", fixture.order_hash)))
        .set("owner", Json::str(OWNER))
        .set("maker_address", Json::str(format!("{:#x}", fixture.wallet.funder)))
        .set("market", Json::str(&fixture.claim.condition))
        .set("asset_id", Json::str(&fixture.claim.asset_id))
        .set("side", Json::str("BUY"))
        .set("order_type", Json::str("GTC"))
        .set("expiration", Json::str("0"))
        .set("original_size", Json::str("10"))
        .set("price", Json::str("0.5"))
        .set("size_matched", Json::str("0"))
        .set("status", Json::str("LIVE"));
    {
        let mut state = fixture.state.lock().unwrap();
        state.open_orders = vec![wallet_row];
        // Both REST views are stale: wallet row above says 0 and /data/order
        // says 0, but the trade list + finalized receipt prove 6 shares.
        state.order_qty = "0".into();
        state.pages = vec![TradePage {
            after: None,
            rows: vec![trade_row("trade-2", fixture.order_hash, fixture.tx2)],
            next: "LTE=".into(),
        }];
    }
    let watch = watch_reader(&fixture);
    let key = (
        fixture.claim.instrument.as_str().to_owned(),
        format!("{:#x}", fixture.order_hash),
    );
    let input = || WatchInput {
        managed_pm: std::collections::BTreeSet::from([key.clone()]),
        ..Default::default()
    };
    let cut = watch(input())
        .expect("watch with stale wallet/order rows but finalized trade evidence");
    assert!(cut.pm_orders_observed);
    assert_eq!(
        cut.pm_filled.get(&key),
        Some(&Some(Cash::ZERO)),
        "wallet row itself is the stale zero this test exercises"
    );
    assert_eq!(cut.pm_own_verified.get(&key), Some(&None));
    assert!(!cut.pm_consistent(&key));
    assert!(wait_until(|| {
        let observed = watch(input()).unwrap();
        observed.pm_pending_execution.contains(&key) && !observed.pm_consistent(&key)
            && observed.pm_full_hold.contains(&key)
    }, Duration::from_secs(3)));
    {
        let mut state = fixture.state.lock().unwrap();
        state.order_qty = "6".into();
        let current = order_row(&state);
        state.open_orders = vec![current];
    }
    assert!(wait_until(|| {
        let fresh = watch(input()).unwrap();
        fresh.pm_own_verified.get(&key) == Some(&Some(Cash::parse("6").unwrap())) && fresh.pm_consistent(&key)
    }, Duration::from_secs(3)));
    drop(fixture);
}


#[test]
fn watch_signals_first_detail_ahead_survives_503_and_missing_read_without_credit() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let key = (fixture.claim.instrument.as_str().to_owned(), format!("{:#x}", fixture.order_hash));
    let input = || WatchInput { managed_pm: BTreeSet::from([key.clone()]), ..Default::default() };
    let watch = watch_reader(&fixture);
    let four = Cash::parse("4").unwrap();
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.open_orders = vec![order_row(&peer).set("size_matched", Json::str("0"))];
        peer.trades_unavailable = true;
    }
    let retained = || {
        let cut = watch(input()).unwrap();
        cut.pm_filled.get(&key) == Some(&Some(Cash::ZERO))
            && cut.pm_prior_detail_qty.get(&key) == Some(&four)
            && cut.pm_pending_execution.contains(&key)
            && cut.pm_own_verified.get(&key) == Some(&None)
            && cut.pm_full_hold.contains(&key) && !cut.pm_consistent(&key)
    };
    assert!(wait_until(|| retained() && fixture.trade_requests() > 0, Duration::from_secs(3)));
    let before = {
        let mut peer = fixture.state.lock().unwrap();
        peer.missing_primary = true;
        peer.order_requests
    };
    assert!(wait_until(|| retained() && fixture.order_requests() >= before + 2, Duration::from_secs(3)));
    assert!(retained());
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.missing_primary = false;
        peer.trades_unavailable = false;
        peer.open_orders = vec![order_row(&peer)];
    }
    assert!(wait_until(|| {
        let cut = watch(input()).unwrap();
        cut.pm_own_verified.get(&key) == Some(&Some(four)) && cut.pm_consistent(&key)
            && !cut.pm_pending_execution.contains(&key)
    }, Duration::from_secs(3)));
}

#[test]
fn watch_signals_prior_detail_survives_balance_change_without_credit() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let key = (fixture.claim.instrument.as_str().to_owned(), format!("{:#x}", fixture.order_hash));
    let input = || WatchInput { managed_pm: BTreeSet::from([key.clone()]), ..Default::default() };
    let watch = watch_reader(&fixture);
    {
        let mut peer = fixture.state.lock().unwrap();
        peer.open_orders = vec![order_row(&peer).set("size_matched", Json::str("0"))];
    }
    let four = Cash::parse("4").unwrap();
    assert!(wait_until(|| watch(input()).unwrap().pm_own_verified.get(&key)
        == Some(&Some(four)), Duration::from_secs(3)));
    let before = {
        let mut peer = fixture.state.lock().unwrap();
        peer.finalized_number += 1;
        peer.finalized_hash = B256::repeat_byte(0x97);
        peer.missing_primary = true;
        peer.order_requests
    };
    assert!(wait_until(|| {
        let _ = watch(input()).unwrap();
        fixture.order_requests() >= before + 2
    }, Duration::from_secs(3)));
    let cut = watch(input()).unwrap();
    assert_eq!(cut.pm_prior_detail_qty.get(&key), Some(&four));
    assert_eq!(cut.pm_own_verified.get(&key), Some(&None));
    assert!(cut.pm_full_hold.contains(&key));
    assert!(!cut.pm_consistent(&key));
}

#[test]
fn watch_signals_full_hold_before_blocked_history_and_vetoes_only_related_rows() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let key = (fixture.claim.instrument.as_str().to_owned(), format!("{:#x}", fixture.order_hash));
    let (arrived, blocked) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    {
        let mut state = fixture.state.lock().unwrap();
        state.order_qty = "0".into();
        state.open_orders = vec![order_row(&state)];
        state.trade_gate = Some((arrived, gate));
        state.pages[0].next = "again".into();
        state.pages.push(TradePage { after: Some("again".into()), rows: vec![], next: "again".into() });
    }
    let input = WatchInput { managed_pm: BTreeSet::from([key.clone()]), ..Default::default() };
    let first = input.clone();
    let watch = watch_reader(&fixture);
    let (send, receive) = mpsc::channel();
    let worker = thread::spawn(move || {
        let cut = watch(first).unwrap();
        send.send((watch, cut)).unwrap();
    });
    blocked.recv_timeout(Duration::from_secs(3)).unwrap();
    let (watch, cut) = receive.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(cut.pm_full_hold.contains(&key));
    assert_eq!(cut.pm_own_verified.get(&key), Some(&None));
    assert!(!cut.pm_consistent(&key));
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(wait_until(|| {
        let observed = watch(input.clone()).unwrap();
        observed.pm_pending_execution.contains(&key) && !observed.pm_consistent(&key)
            && observed.pm_full_hold.contains(&key)
    }, Duration::from_secs(3)));
    let mut state = fixture.state.lock().unwrap();
    state.open_orders = vec![order_row(&state).set("owner", Json::str("different"))];
    drop(state);
    assert!(!watch(input).unwrap().pm_full_hold.contains(&key));
}

/// The detail endpoint would verify this identity under the same wallet
/// credential. Only the OMS can upgrade it to a candidate for own reads.
#[test]
fn r2_watch_same_credential_is_not_an_oms_binding() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let key = (
        fixture.claim.instrument.as_str().to_owned(),
        format!("{:#x}", fixture.order_hash),
    );
    let watch = watch_reader(&fixture);
    {
        let mut state = fixture.state.lock().unwrap();
        let row = order_row(&state);
        state.open_orders = vec![row];
    }
    for input in [
        WatchInput::default(),
        WatchInput {
            managed_pm: std::collections::BTreeSet::from([
                ("wrong-instrument".into(), key.1.clone()),
                (key.0.clone(), format!("{:#x}", B256::repeat_byte(0x11))),
            ]),
            ..Default::default()
        },
    ] {
        let cut = watch(input).unwrap();
        assert!(cut.pm_orders_observed);
        assert!(cut.orders.contains(&key), "the wallet row still consumes capacity");
        assert!(cut.pm_rows.contains_key(&key));
        assert!(!cut.pm_own_verified.contains_key(&key));
        assert!(!cut.pm_consistent(&key));
    }
    // Disappearance is not a pending own-detail hold for that external order.
    let row = fixture.state.lock().unwrap().open_orders.pop().unwrap();
    let absent = watch(WatchInput::default()).unwrap();
    assert!(!absent.pm_pending.contains_key(&key));
    fixture.state.lock().unwrap().open_orders.push(row);
    assert!(wait_until(|| {
        let bound = watch(WatchInput {
            managed_pm: std::collections::BTreeSet::from([key.clone()]),
            ..Default::default()
        }).unwrap();
        bound.pm_own_verified.get(&key) == Some(&Some(Cash::parse("4").unwrap())) && bound.pm_consistent(&key)
    }, Duration::from_secs(3)));
}

/// A confirmed LIVE read may cover one omitted page, never future pages.
/// A later unknown read must regain pending until a terminal proof arrives.
#[test]
fn r2_watch_missing_live_keeps_identity_until_verified_terminal() {
    let fixture = Fixture::with_scheduler(false, true, false, false);
    let key = (
        fixture.claim.instrument.as_str().to_owned(),
        format!("{:#x}", fixture.order_hash),
    );
    let input = || WatchInput {
        managed_pm: std::collections::BTreeSet::from([key.clone()]),
        ..Default::default()
    };
    let watch = watch_reader(&fixture);
    {
        let mut state = fixture.state.lock().unwrap();
        let row = order_row(&state);
        state.open_orders = vec![row];
    }
    assert!(wait_until(|| watch(input()).unwrap().pm_consistent(&key), Duration::from_secs(3)));
    fixture.state.lock().unwrap().open_orders.clear();
    assert!(wait_until(|| {
        let live = watch(input()).unwrap();
        !live.orders.contains(&key) && !live.pm_pending.contains_key(&key)
    }, Duration::from_secs(3)));
    // Detail has regressed below both the previous proof and four shares
    // documented in the fixture receipt. Do not forget the missing row.
    fixture.set_order_qty("0");
    assert!(wait_until(|| watch(input()).unwrap().pm_pending.contains_key(&key), Duration::from_secs(3)));
    // Removing the identity from the next Core sample is not terminal evidence.
    assert!(watch(WatchInput::default()).unwrap().pm_pending.contains_key(&key));
    {
        let mut state = fixture.state.lock().unwrap();
        state.order_qty = "4".into();
        state.order_status = "CANCELED".into();
    }
    assert!(wait_until(|| !watch(WatchInput::default()).unwrap().pm_pending.contains_key(&key), Duration::from_secs(3)));
    fixture.set_order_qty("0");
    assert!(!watch(WatchInput::default()).unwrap().pm_pending.contains_key(&key),
            "a verified terminal row must leave the supplemental tracker");
}

#[test]
fn zero_and_partial_cancel_trigger_their_own_refresh() {
    for qty in ["0", "6"] {
        let (hub, _) = test_hub();
        let hash = B256::repeat_byte(0x77);
        let condition = format!("0x{:064x}", 512);
        let plain = raw_order_frame(hash, &condition, qty, 1);
        feed_raw(&hub, &plain);
        let before = watch_row(&hub).int_field("latest_version").unwrap();
        let cancel = Json::parse(&plain).unwrap().set("type", Json::str("CANCELLATION"));
        feed_raw(&hub, &cancel.canonical_string());
        assert_eq!(watch_row(&hub).int_field("latest_version").unwrap(), before + 1);
        let again = cancel.set("timestamp", Json::str("2"));
        feed_raw(&hub, &again.canonical_string());
        assert_eq!(watch_row(&hub).int_field("latest_version").unwrap(), before + 1);
    }
}

#[test]
fn complementary_maker_and_oversize_are_distinct() {
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    let plain = raw_trade_frame(hash, &condition, "A", "2", 1);
    let other = Json::parse(&plain).unwrap().set("asset_id", Json::str("18"));
    feed_raw(&hub, &other.canonical_string());
    let too_large = raw_trade_frame(hash, &condition, "B", "11", 2);
    feed_raw(&hub, &too_large);
    assert_eq!(watch_row(&hub).int_field("latest_version").unwrap(), 1);
    assert_eq!(watch_row(&hub).int_field("mismatches").unwrap(), 1);
    let d = watch.begin_query(Instant::now());
    assert!(d.force_scan && d.private_txs.is_empty());
}

/// H06: a trade with several maker legs only advances the bound own leg; a
/// top-level complementary asset may wake that bound maker (fully bound leg),
/// but a pseudo-association of matching top-level asset with a mismatched own
/// leg token is rejected.
#[test]
fn multi_maker_trade_counts_only_the_bound_leg_and_rejects_pseudo_association() {
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let other = B256::repeat_byte(0x78);
    let condition = format!("0x{:064x}", 512);
    let leg = |id: B256, amount: &str| {
        Json::object()
            .set("order_id", Json::str(format!("{id:#x}")))
            .set("owner", Json::str(OWNER))
            .set("matched_amount", Json::str(amount))
            .set("price", Json::str("0.5"))
            .set("asset_id", Json::str("17"))
            .set("side", Json::str("BUY"))
    };
    let frame = Json::object()
        .set("event_type", Json::str("trade"))
        .set("id", Json::str("multi"))
        .set("taker_order_id", Json::str(format!("0x{}", "ab".repeat(32))))
        .set("market", Json::str(&condition))
        // Top-level asset is the complementary outcome; the own leg names 17.
        .set("asset_id", Json::str("18"))
        .set("side", Json::str("SELL"))
        .set("size", Json::str("3"))
        .set("price", Json::str("0.5"))
        .set("status", Json::str("MATCHED"))
        .set("transaction_hash", Json::str(""))
        .set("maker_orders", Json::array(vec![leg(hash, "2"), leg(other, "1")]))
        .set("timestamp", Json::str("1"))
        .canonical_string();
    feed_raw(&hub, &frame);
    let row = watch_row(&hub);
    assert_eq!(row.int_field("latest_version").unwrap(), 1, "only the own leg advances");
    assert_eq!(row.int_field("pending_fills").unwrap(), 1);
    // Pseudo association: top-level token matches 17 but the own maker leg
    // names 18. The leg's asset binding must win over the top-level field.
    let pseudo = Json::parse(&frame)
        .unwrap()
        .set("id", Json::str("pseudo"))
        .set("asset_id", Json::str("17"))
        .set(
            "maker_orders",
            Json::array(vec![leg(hash, "2").set("asset_id", Json::str("18"))]),
        )
        .canonical_string();
    feed_raw(&hub, &pseudo);
    let row = watch_row(&hub);
    assert_eq!(
        row.int_field("latest_version").unwrap(),
        1,
        "pseudo-associated maker leg advanced the watch"
    );
    assert_eq!(row.int_field("mismatches").unwrap(), 1);
    assert!(watch.begin_query(Instant::now()).force_scan);
}

/// H14: with H1 off the controlled REST client must not require the API
/// secret to be valid UTF-8; only an actual H1 subscription needs text.
#[test]
fn controlled_rest_client_accepts_non_text_secret_while_h1_stays_off() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let key = SigningKey::from_slice(&[0x11; 32]).unwrap();
    let wallet = Wallet::eoa(eoa_address(&key));
    let clob = Clob::controlled(
        addr,
        include_bytes!("../../tests/binance_fixture/ca.der").to_vec(),
        wallet.signer.to_checksum(None),
        OWNER.into(),
        vec![0xff, 0xfe, 0x00],
        "controlled".into(),
        Duration::from_secs(1),
    )
    .expect("H1-off controlled client must not require a text secret");
    assert!(
        clob.user_subscription(false).is_err(),
        "an H1 subscription must still reject a non-text controlled secret"
    );
    drop(listener);
}

// ---------------------------------------------------------------------------
// W09: account-wide 429 gate checked before every wallet page
// ---------------------------------------------------------------------------

fn wallet_order_row(fixture: &Fixture, id: &str, asset_id: &str, matched: &str) -> Json {
    Json::object()
        .set("id", Json::str(id))
        .set("owner", Json::str(OWNER))
        .set("maker_address", Json::str(format!("{:#x}", fixture.wallet.funder)))
        .set("market", Json::str(&fixture.claim.condition))
        .set("asset_id", Json::str(asset_id))
        .set("side", Json::str("BUY"))
        .set("order_type", Json::str("GTC"))
        .set("expiration", Json::str("0"))
        .set("original_size", Json::str("10"))
        .set("price", Json::str("0.5"))
        .set("size_matched", Json::str(matched))
        .set("status", Json::str("LIVE"))
}

/// W09: page 1 succeeds and page 2 answers 429 with `Retry-After: 120`. The
/// whole account read must fail (no partial rows), arm the account-scoped
/// gate for the server's full deadline, and refuse an immediate retry without
/// issuing another wallet GET. A shorter/default wait cannot shorten it.
#[test]
fn wallet_pagination_checks_gate_every_page_and_honors_120s_retry_after() {
    let fixture = Fixture::start(false);
    let own = wallet_order_row(&fixture, &format!("{:#x}", fixture.order_hash), &fixture.claim.asset_id, "4");
    let other_id = format!("0x{}", "cd".repeat(32));
    let other = wallet_order_row(&fixture, &other_id, "99", "0");
    {
        let mut state = fixture.state.lock().unwrap();
        state.wallet_pages = vec![
            TradePage { after: None, rows: vec![own], next: "w1".into() },
            TradePage { after: Some("w1".into()), rows: vec![other], next: "LTE=".into() },
        ];
        // 1-based wallet GET counter: page 1 is 200, page 2 is the 429.
        state.wallet_rate_limit_page = Some(2);
        state.retry_after_s = 120;
    }
    let watch = watch_reader(&fixture);
    let input = WatchInput::default;
    assert!(
        watch(input()).is_err(),
        "a 429 on page 2 must fail the whole observation, not return page 1 rows"
    );
    assert_eq!(fixture.wallet_requests(), 2, "both pages were actually requested");
    let remaining = fixture
        .client
        .rate_gate_remaining()
        .expect("page-2 429 must arm the shared account rate gate");
    assert!(
        remaining >= Duration::from_secs(115),
        "Retry-After 120 s was not honored: {remaining:?}"
    );
    // Repeated observation / hint-driven reads must not issue another GET while
    // the server deadline is active.
    let requests_before = fixture.wallet_requests();
    assert!(watch(input()).is_err());
    assert_eq!(fixture.wallet_requests(), requests_before, "gate was bypassed during backoff");

    // A shorter Retry-After (or the no-header default) must never shorten a
    // deadline already armed for 120 s.
    fixture.client.defer_clob_reads(Some(Duration::from_secs(1)));
    fixture.client.defer_clob_reads(None);
    assert!(
        fixture.client.rate_gate_remaining().is_some_and(|left| left >= Duration::from_secs(115)),
        "a later shorter 429 shortened the server's 120 s deadline"
    );

    // Simulate the 120 s deadline expiring: the next observation reads both
    // pages completely and only then produces a snapshot with both rows.
    *fixture.client.rate_until.lock().unwrap() = None;
    fixture.state.lock().unwrap().wallet_rate_limit_page = None;
    let cut = watch(input()).expect("wallet read must recover after the Retry-After deadline");
    assert_eq!(fixture.wallet_requests(), requests_before + 2);
    assert_eq!(cut.orders.len(), 2, "both wallet pages must be included in the complete cut");
    assert!(cut.orders.iter().any(|(_, id)| id.eq_ignore_ascii_case(&format!("{:#x}", fixture.order_hash))));
    assert!(cut.orders.iter().any(|(_, id)| id.eq_ignore_ascii_case(&other_id)));

    // The legacy single-argument paginator keeps the same cursor/total checks.
    let legacy = fixture.client.clob.open_orders(u64::try_from(now_ms() / 1000).unwrap()).unwrap();
    assert_eq!(legacy.len(), 2);
}

/// W09: the per-page gate is consulted immediately before every page GET. A
/// gate which closes after page 1 must prevent page 2's HTTP request and fail
/// the read instead of returning a partial page list.
#[test]
fn wallet_page_gate_blocks_before_next_get_and_never_returns_partial_rows() {
    let fixture = Fixture::start(false);
    let own = wallet_order_row(&fixture, &format!("{:#x}", fixture.order_hash), &fixture.claim.asset_id, "4");
    let other_id = format!("0x{}", "cd".repeat(32));
    let other = wallet_order_row(&fixture, &other_id, "99", "0");
    {
        let mut state = fixture.state.lock().unwrap();
        state.wallet_pages = vec![
            TradePage { after: None, rows: vec![own], next: "w1".into() },
            TradePage { after: Some("w1".into()), rows: vec![other], next: "LTE=".into() },
        ];
    }
    let checks = std::cell::Cell::new(0u32);
    let limits = std::cell::Cell::new(0u32);
    let result = fixture.client.clob.open_orders_gated(
        u64::try_from(now_ms() / 1000).unwrap(),
        || {
            checks.set(checks.get() + 1);
            checks.get() == 1
        },
        |_| limits.set(limits.get() + 1),
    );
    assert!(result.is_err(), "gate closing on page 2 must fail the whole read");
    assert_eq!(checks.get(), 2, "gate must be checked before each page GET");
    assert_eq!(limits.get(), 0, "a blocked page is not a 429");
    assert_eq!(fixture.wallet_requests(), 1, "blocked page 2 must not issue an HTTP GET");
}

/// V08: exceeding the wallet page/row budget has an explicit reason and never
/// returns the rows collected from earlier pages as if they were complete.
#[test]
fn wallet_pagination_over_budget_is_explicit_and_not_partial() {
    let fixture = Fixture::start(false);
    let row = |index: usize| {
        wallet_order_row(
            &fixture,
            &format!("0x{index:064x}"),
            &fixture.claim.asset_id,
            "0",
        )
    };
    let nine_pages: Vec<TradePage> = (0..9)
        .map(|index| TradePage {
            after: (index > 0).then(|| format!("w{index}")),
            rows: vec![row(index)],
            next: (index < 8).then(|| format!("w{}", index + 1)).unwrap_or_else(|| "LTE=".into()),
        })
        .collect();
    fixture.state.lock().unwrap().wallet_pages = nine_pages;
    let error = fixture
        .client
        .clob
        .open_orders(u64::try_from(now_ms() / 1000).unwrap())
        .expect_err("nine pages exceed the bounded wallet read");
    assert!(
        error.to_string().contains("paging limit"),
        "over-page budget must have a clear reason: {error}"
    );
    assert_eq!(fixture.wallet_requests(), 8, "page count is bounded before returning partial rows");

    // A single page over the total-row bound is likewise refused explicitly.
    let oversized_rows: Vec<Json> = (0..2001).map(row).collect();
    fixture.state.lock().unwrap().wallet_pages = vec![TradePage {
        after: None,
        rows: oversized_rows,
        next: "LTE=".into(),
    }];
    let error = fixture
        .client
        .clob
        .open_orders(u64::try_from(now_ms() / 1000).unwrap())
        .expect_err("more than 2000 wallet rows exceed the total read budget");
    assert!(error.to_string().contains("too many open orders"), "unexpected error: {error}");
}

// ---------------------------------------------------------------------------
// H04 / V07: stream gap recheck and shared finalized-receipt reads
// ---------------------------------------------------------------------------

/// H04 adapter-side: a stream disconnect/reconnect or queue overflow records a
/// gap; every bound watch must get a new version and a forced re-scan, while
/// the gap is not turned into any economic claim by itself.
#[test]
fn stream_gap_marks_bound_orders_for_recheck() {
    let (hub, watch) = test_hub();
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    feed_raw(&hub, &raw_order_frame(hash, &condition, "4", 1));
    let before = watch_row(&hub).int_field("latest_version").unwrap();
    hub.stream_metrics().gaps.fetch_add(1, Ordering::Release);
    hub.write_status(true);
    let row = watch_row(&hub);
    assert_eq!(
        row.int_field("latest_version").unwrap(),
        before + 1,
        "gap must bump the bound watch so the next query cannot reuse an old cut"
    );
    assert_eq!(
        row.get("coverage_gap").and_then(Json::as_bool),
        Some(true),
        "gap must be visible as an uncovered hint"
    );
    let dispatch = watch.begin_query(Instant::now());
    assert!(dispatch.force_scan, "gap must force fresh trade discovery");
}

/// V07: all own-order checks in one account observation share the finalized
/// witness cache, so one transaction receipt is fetched once rather than once
/// per order/detail path. A distinct second transaction is still fetched.
#[test]
fn shared_receipt_is_read_once_within_one_observation() {
    let fixture = Fixture::start(false);
    fixture.client.stopping.store(true, Ordering::Release);
    let mut last = fixture.receipt_requests().len();
    let mut stable = 0u32;
    for _ in 0..50 {
        thread::sleep(Duration::from_millis(20));
        let now = fixture.receipt_requests().len();
        if now == last {
            stable += 1;
            if stable >= 5 {
                break;
            }
        } else {
            last = now;
            stable = 0;
        }
    }
    let before = fixture.receipt_requests().len();
    let mut cache = WitnessCache::default();
    let first = fixture.client.witness(fixture.tx1, &mut cache).unwrap();
    let second = fixture.client.witness(fixture.tx1, &mut cache).unwrap();
    assert!(first.is_some());
    assert_eq!(first, second);
    assert_eq!(
        fixture.receipt_requests().len(),
        before + 1,
        "the same transaction receipt was re-read within one observation"
    );
    assert!(fixture.client.witness(fixture.tx2, &mut cache).unwrap().is_some());
    assert_eq!(
        fixture.receipt_requests().len(),
        before + 2,
        "a distinct transaction must still be read"
    );
}

/// V07: one unreadable receipt witness makes only that fill uncovered; a
/// second, readable finalized fill at the same cut is still proven.
#[test]
fn one_unavailable_receipt_does_not_discard_other_fill_coverage() {
    let fixture = Fixture::start(false);
    fixture.state.lock().unwrap().fail_receipt_block = Some(100);
    let make = |native: String, qty: &str, gross: &str, fee: &str| FillIdentity {
        native_trade_id: native,
        venue_order_id: format!("{:#x}", fixture.order_hash),
        instrument: fixture.claim.instrument.as_str().to_owned(),
        side: Side::Buy,
        qty: Cash::parse(qty).unwrap(),
        gross_quote: Some(Cash::parse(gross).unwrap()),
        fee: Cash::parse(fee).unwrap(),
        fee_asset: "pUSD".into(),
    };
    let first = make(format!("137:{}:5", fixture.tx1), "4", "2", "0.01");
    let second = make(format!("137:{}:7", fixture.tx2), "6", "3", "0.015");
    let cut = watch_reader(&fixture)(WatchInput {
        retired: Default::default(),
        managed_pm: Default::default(),
        fills: vec![first.clone(), second.clone()],
    })
    .expect("one unreadable receipt must not fail the whole cut");
    assert!(!cut.pm_fill_coverage.contains_key(&first.native_trade_id));
    assert!(cut.pm_fill_coverage.contains_key(&second.native_trade_id));
}

/// Optional 03: a late trade hint injected from the sink while the terminal
/// report is handed over must keep the same per-order job alive for one
/// coherent recheck. The terminal is delivered once; the recheck only verifies.
#[test]
fn terminal_handoff_late_trade_hint_rechecks_same_job_and_delivers_once() {
    let fixture = Fixture::start_with_late_terminal_trade(true, true);
    let fill = fixture
        .recv_fill("4", Duration::from_secs(4))
        .expect("initial fill must be booked");
    assert_eq!(
        fill.native_trade_id.as_deref(),
        Some(format!("137:{}:5", fixture.tx1).as_str())
    );
    thread::sleep(Duration::from_millis(POLL_MS * 2));
    fixture.state.lock().unwrap().order_status = "CANCELED".into();
    fixture.feed_order("4", "CANCELED");
    let q = Qty::parse("4").unwrap();
    let mut terminal = 0usize;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && terminal == 0 {
        if let Ok(VenueAdapterEvent::Reports(rows)) =
            fixture.reports.recv_timeout(Duration::from_millis(100))
        {
            terminal += rows
                .iter()
                .filter(|report| report.kind == K::Canceled && report.qty == q)
                .count();
        }
    }
    assert_eq!(terminal, 1, "the terminal report must be delivered exactly once");
    // The sink injected a duplicate late trade hint during this delivery.
    let trades_at_handoff = fixture.trade_requests();
    let hub = fixture.hub.as_ref().expect("H1 hub");
    assert!(
        wait_until(
            || hub.status_json().int_field("tracked_orders").ok() == Some(0),
            Duration::from_secs(6)
        ),
        "the same job must finish only after the late-hint recheck"
    );
    assert!(
        fixture.trade_requests() > trades_at_handoff,
        "a fresh full trade scan must follow the terminal handoff"
    );
    // No second terminal delivery from the recheck or from a replacement job.
    let drain_until = Instant::now() + Duration::from_millis(400);
    let mut second = 0usize;
    while Instant::now() < drain_until {
        if let Ok(VenueAdapterEvent::Reports(rows)) =
            fixture.reports.recv_timeout(Duration::from_millis(50))
        {
            second += rows
                .iter()
                .filter(|report| report.kind == K::Canceled && report.qty == q)
                .count();
        }
    }
    assert_eq!(second, 0, "the recheck must not deliver a second terminal");
    assert_eq!(
        hub.status_json().int_field("unresolved_at_close").unwrap(),
        0,
        "the late hint must be settled before the watch unregisters"
    );
}

// ---------------------------------------------------------------------------
// H07: bounded account-observation hint for unattributed private activity
// ---------------------------------------------------------------------------

fn account_test_hub(account: &str) -> (Arc<HintHub>, Arc<crate::polymarket::wake::OrderWatch>) {
    let hub = HintHub::new(H1Config {
        url: "ws://127.0.0.1:9/ws/user".into(),
        ca_der: None,
        ping: Duration::from_secs(10),
        pong_timeout: Duration::from_secs(5),
        connect_timeout: Duration::from_millis(500),
        reconnect: Duration::from_millis(200),
        max_reconnect: Duration::from_millis(800),
        queue: 64,
        status_file: None,
    });
    hub.bind_account(account);
    let hash = B256::repeat_byte(0x77);
    let watch = hub.register(OrderBinding {
        order_id: Some(format!("{hash:#x}")),
        client_id: "client-1".into(),
        condition: format!("0x{:064x}", 512),
        asset_id: "17".into(),
        side: Side::Buy,
        requested: Qty::parse("10").unwrap(),
        order_kind: "GTC".into(),
        owner: OWNER.into(),
    });
    (hub, watch)
}

/// H07: an unattributed observation must not be claimed or bound, and only
/// requests one coalesced earlier account observation through the shared
/// per-account hint. A fully bound observation does not signal; a stream gap
/// also asks for a bounded account recheck.
#[test]
fn h07_unknown_activity_requests_one_coalesced_bounded_account_observation() {
    let account = format!("h07-account-{}-{}", std::process::id(), jsonutil::now_ns());
    let hint = crate::account_watch::account_hint_for(&account);
    assert!(!hint.pending());
    let (hub, watch) = account_test_hub(&account);
    let hash = B256::repeat_byte(0x77);
    let condition = format!("0x{:064x}", 512);
    // A bound observation with no unattributed target must not request a read.
    feed_raw(&hub, &raw_order_frame(hash, &condition, "4", 1));
    assert!(!hint.pending(), "a fully bound observation must not wake the account reader");
    // Unknown order activity stays ambiguous, is never claimed, and sends one
    // coalesced account hint rather than a per-event REST request.
    let unknown = B256::repeat_byte(0x99);
    for i in 0..20i64 {
        feed_raw(&hub, &raw_order_frame(unknown, &condition, "1", i + 2));
    }
    let summary = hint.summary();
    assert_eq!(summary.get("pending").and_then(Json::as_bool), Some(true));
    assert_eq!(summary.int_field("notifications").unwrap(), 20);
    assert_eq!(summary.int_field("coalesced").unwrap(), 19);
    assert!(hint.take(), "one pending batch is consumable");
    assert!(!hint.pending());
    assert!(!hint.take(), "a batch is consumed exactly once");
    assert_eq!(hub.status_json().int_field("tracked_orders").unwrap(), 1);
    assert_eq!(watch_row(&hub).int_field("latest_version").unwrap(), 1);
    // A stream coverage gap also requests a bounded account look.
    hub.stream_metrics().gaps.fetch_add(1, Ordering::Release);
    hub.write_status(true);
    assert!(hint.pending(), "stream gap must request an account recheck");
    assert!(hint.take());
    let _ = watch;
}

/// A06 adapter-side: every account cut attests the venue fee rule and its
/// version before external resting BUY rows are projected. The fixture has no
/// per-claim override, so the lane ceiling is the documented upper bound.
#[test]
fn watch_attests_fee_policy_for_external_buy_bounds() {
    let fixture = Fixture::start(false);
    let cut = watch_reader(&fixture)(WatchInput {
        retired: Default::default(),
        managed_pm: Default::default(),
        fills: Vec::new(),
    })
    .expect("watch must succeed with a fee policy");
    let policy = cut.pm_fee_policy.expect("account cut must carry the venue fee policy");
    // External resting-order holds use the venue builder/maker maximum
    // (50 bps at this rule version), NOT the lane's own order/taker fee cap
    // (`client.fee_bps`, e.g. 100/2500 bps), which must not inflate them.
    assert_eq!(policy.upper_bps.0, 50);
    assert_eq!(
        policy.version,
        "polymarket-builder-maker-max/1;bps=50",
        "fee policy must carry the exact venue rule version"
    );
    assert_ne!(policy.upper_bps.0, fixture.client.fee_bps.0);
}
