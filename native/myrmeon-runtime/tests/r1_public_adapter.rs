//! R1 I07 deterministic wire regressions for the real Binance public WS/REST adapter.
//!
//! These tests use the real production transport crates end to end over loopback:
//! * a local HTTP/1.1 fixture server (REST depth snapshot + exchangeInfo) exercised through
//!   the real `ureq` HTTPS-capable client;
//! * a local WebSocket fixture server exercised through the real `tungstenite` client;
//! * the real documented combined-stream envelope and depth `U/u/pu` sequencing rules, with
//!   real captured official REST samples (`REAL_SPOT_DEPTH`, `REAL_PERP_DEPTH`, retrieved
//!   2026-12-02, SHA-256 recorded in evidence/r1-market/docs/rest-samples.json).
//!
//! Negative/sequence cases covered: stale-delta duplicate suppression, sequence gap marking,
//! Perp `pu` bridge mismatch, forced reconnect with a fresh REST snapshot injection (source
//! generation bump, no bridge gap), native occurrence uniqueness, and exchange-filter
//! validation (tick/lot/notional from the real public exchangeInfo shapes). A local WS/HTTP
//! pair is always reported as a controlled fixture, never as live public qualification.

use myrmeon_core::json::Json;
use myrmeon_core::market::{ChannelKind, MarketDataAdapter, MarketPayload, QualityStatus};
use myrmeon_runtime::market_adapter::{
    parse_symbol_rules, BinancePublicEndpoints, BinanceWireAdapter, WireProtocol,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

// ---------------------------------------------------------------------------------------
// Real captured official REST samples (public, read-only; values vary at run time).
// ---------------------------------------------------------------------------------------

/// Spot GET /api/v3/depth?symbol=BTCUSDT&limit=5 response captured 2026-12-02.
const REAL_SPOT_DEPTH: &str = r#"{"lastUpdateId":104077381243,"bids":[["60480.09000000","8.27512000"],["60480.08000000","0.01267000"],["60480.00000000","0.00400000"],["60479.37000000","0.00017000"],["60479.11000000","0.02112000"]],"asks":[["60480.10000000","0.54192000"],["60480.11000000","0.04163000"],["60480.42000000","0.00017000"],["60480.51000000","0.00018000"],["60480.52000000","0.29827000"]]}"#;

/// USD-M GET /fapi/v1/depth?symbol=BTCUSDT&limit=5 response captured 2026-12-02.
const REAL_PERP_DEPTH: &str = r#"{"lastUpdateId":12299322841650,"E":1796149035509,"T":1796149035506,"bids":[["60449.00","6.632"],["60448.90","0.006"],["60448.80","0.006"],["60448.50","0.001"],["60448.40","0.025"]],"asks":[["60449.10","2.645"],["60449.20","0.003"],["60449.30","0.587"],["60449.40","0.011"],["60449.60","0.004"]]}"#;

/// Compact exchangeInfo symbol objects derived from the real public responses captured
/// 2026-12-02 (filters/tick/step values are the official values; unrelated marketing fields
/// are omitted for a readable deterministic fixture).
const REAL_SPOT_EXCHANGE_INFO: &str = r#"{"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","filters":[{"filterType":"PRICE_FILTER","minPrice":"0.01000000","maxPrice":"1000000.00000000","tickSize":"0.01000000"},{"filterType":"LOT_SIZE","minQty":"0.00001000","maxQty":"9000.00000000","stepSize":"0.00001000"},{"filterType":"ICEBERG_PARTS","limit":100},{"filterType":"NOTIONAL","minNotional":"5.00000000"}]}]}"#;
const REAL_PERP_EXCHANGE_INFO: &str = r#"{"symbols":[{"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","filters":[{"filterType":"PRICE_FILTER","minPrice":"556.80","maxPrice":"4529764","tickSize":"0.10"},{"filterType":"LOT_SIZE","minQty":"0.001","maxQty":"1000","stepSize":"0.001"},{"filterType":"MARKET_LOT_SIZE","minQty":"0","maxQty":"120","stepSize":"0"},{"filterType":"MIN_NOTIONAL","notional":"5"}]}]}"#;

fn envelope(stream: &str, data: &str) -> String {
    format!(r#"{{"stream":"{stream}","data":{data}}}"#)
}

fn spot_snapshot_with_id(update_id: u64) -> String {
    let value = Json::parse(REAL_SPOT_DEPTH).unwrap();
    value
        .set("lastUpdateId", Json::int(update_id as i64))
        .canonical_string()
}

fn perp_snapshot_with_id(update_id: u64) -> String {
    let value = Json::parse(REAL_PERP_DEPTH).unwrap();
    value
        .set("lastUpdateId", Json::int(update_id as i64))
        .canonical_string()
}

// ---------------------------------------------------------------------------------------
// Loopback HTTP / WebSocket fixture servers driven through the real transport crates.
// ---------------------------------------------------------------------------------------

struct HttpFixture {
    base: String,
    _handle: thread::JoinHandle<()>,
}

fn spawn_http_fixture(exchange_info: String, depth_snapshots: Vec<String>) -> HttpFixture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let counter = Arc::new(AtomicUsize::new(0));
    let handle = thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let counter = counter.clone();
            let exchange_info = exchange_info.clone();
            let depth_snapshots = depth_snapshots.clone();
            thread::spawn(move || {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => return,
                        Ok(count) => {
                            request.extend_from_slice(&buffer[..count]);
                            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let body = if path.contains("exchangeInfo") {
                    exchange_info.clone()
                } else if path.contains("depth") {
                    let index = counter.fetch_add(1, Ordering::SeqCst);
                    depth_snapshots
                        .get(index.min(depth_snapshots.len().saturating_sub(1)))
                        .cloned()
                        .unwrap_or_default()
                } else {
                    return;
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    HttpFixture {
        base,
        _handle: handle,
    }
}

struct WsFixture {
    url: String,
    _handle: thread::JoinHandle<()>,
}

/// Scripted real WebSocket server: each entry is one accepted connection's frames.
fn spawn_ws_fixture(connections: Vec<Vec<String>>) -> WsFixture {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/stream", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        for frames in connections {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            let Ok(mut socket) = tungstenite::accept(stream) else {
                continue;
            };
            for frame in frames {
                if socket
                    .send(tungstenite::Message::text(frame))
                    .and_then(|_| socket.flush())
                    .is_err()
                {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let _ = socket.close(None);
        }
        // Keep the listener open so a final connect attempt is refused only after the script:
        // drop(listener) refuses further connects.
        drop(listener);
    });
    WsFixture {
        url,
        _handle: handle,
    }
}

fn spot_adapter(ws_url: &str, rest_base: &str, max_reconnects: u32) -> BinanceWireAdapter {
    BinanceWireAdapter::public_ws(
        WireProtocol::BinanceSpot,
        "BTCUSDT",
        "data:public:read",
        5,
        5000,
        Some(ws_url),
        Some(rest_base),
        max_reconnects,
        None,
    )
    .unwrap()
}

// ---------------------------------------------------------------------------------------
// Spot bridge: real REST snapshot + enveloped WS frames + reconnect + duplicates.
// ---------------------------------------------------------------------------------------

#[test]
fn spot_ws_rest_bridge_reconnect_and_duplicate_suppression() {
    let http = spawn_http_fixture(
        REAL_SPOT_EXCHANGE_INFO.to_string(),
        vec![spot_snapshot_with_id(100), spot_snapshot_with_id(200)],
    );
    let ws = spawn_ws_fixture(vec![
        vec![
            envelope(
                "btcusdt@depth@100ms",
                r#"{"e":"depthUpdate","E":1700000001000,"s":"BTCUSDT","U":101,"u":105,"b":[["60480.09000000","8.27512000"]],"a":[["60480.10000000","0.54192000"]]}"#,
            ),
            // Stale delta (u <= snapshot lastUpdateId) must be a duplicate, never an event.
            envelope(
                "btcusdt@depth@100ms",
                r#"{"e":"depthUpdate","E":1700000001100,"s":"BTCUSDT","U":98,"u":100,"b":[["60480.09000000","8.27512000"]],"a":[["60480.10000000","0.54192000"]]}"#,
            ),
            envelope(
                "btcusdt@aggTrade",
                r#"{"e":"aggTrade","E":1700000001200,"s":"BTCUSDT","a":42,"p":"60480.09000000","q":"0.50000000","T":1700000001200,"m":false}"#,
            ),
            envelope(
                "btcusdt@bookTicker",
                r#"{"u":400900217,"s":"BTCUSDT","b":"60480.09000000","B":"1.0","a":"60480.10000000","A":"1.0"}"#,
            ),
        ],
        vec![envelope(
            "btcusdt@depth@100ms",
            r#"{"e":"depthUpdate","E":1700000002000,"s":"BTCUSDT","U":201,"u":205,"b":[["60480.08000000","0.01267000"]],"a":[["60480.11000000","0.04163000"]]}"#,
        )],
    ]);
    let mut adapter = spot_adapter(&ws.url, &http.base, 1);
    let mut kinds = Vec::new();
    let mut generations = Vec::new();
    let mut occurrences = std::collections::BTreeSet::new();
    while let Some(event) = adapter.next_event().unwrap() {
        assert!(
            occurrences.insert(event.native_occurrence_id.clone()),
            "native occurrence {} was delivered twice",
            event.native_occurrence_id
        );
        kinds.push(event.kind);
        generations.push(event.source_generation);
    }
    assert_eq!(
        kinds,
        vec![
            ChannelKind::BookSnapshot,
            ChannelKind::BookDelta,
            ChannelKind::Trade,
            ChannelKind::Quote,
            ChannelKind::BookSnapshot,
            ChannelKind::BookDelta,
        ],
        "documented bridge decodes the injected REST snapshot, deltas, trade and quote"
    );
    assert_eq!(
        generations,
        vec![1, 1, 1, 1, 2, 2],
        "a forced reconnect bumps the source generation and injects a fresh snapshot"
    );
    assert_eq!(adapter.bridge().gaps, 0, "the bridge is continuous: {kinds:?}");
    assert_eq!(
        adapter.bridge().duplicates, 1,
        "the stale delta is suppressed as a duplicate"
    );
    assert_eq!(
        adapter.transport(),
        "controlled-ws-http-fixture",
        "loopback WS/HTTP is a controlled fixture, never live qualification"
    );
    let metrics = adapter.transport_metrics();
    let transport = metrics.get("transport_report").expect("transport report");
    assert_eq!(transport.int_field("reconnects").unwrap(), 2);
    assert_eq!(transport.int_field("rest_snapshots").unwrap(), 2);
    assert!(
        transport.int_field("ws_messages").unwrap() >= 5,
        "all scripted WS frames were consumed"
    );
    let http_report = transport.get("http").expect("http report");
    assert_eq!(http_report.int_field("requests").unwrap(), 3);
    assert_eq!(http_report.int_field("last_status").unwrap(), 200);
    let rules = transport.get("rules").expect("exchange rules");
    assert_eq!(rules.str_field("symbol").unwrap(), "BTCUSDT");
    assert_eq!(rules.str_field("price_tick").unwrap(), "0.01000000");
    assert_eq!(rules.str_field("qty_step").unwrap(), "0.00001000");
    assert!(!transport.str_field("rules_digest").unwrap().is_empty());
    assert!(
        !transport.str_field("rest_snapshot_digest").unwrap().is_empty(),
        "the REST snapshot readback digest is reported"
    );
}

// ---------------------------------------------------------------------------------------
// Perp bridge: `pu` continuity, gap marking and product-specific mark channels.
// ---------------------------------------------------------------------------------------

#[test]
fn perp_ws_pu_bridge_gap_and_mark_like_channels() {
    let snapshot_id = 12_299_322_841_650u64;
    let http = spawn_http_fixture(
        REAL_PERP_EXCHANGE_INFO.to_string(),
        vec![perp_snapshot_with_id(snapshot_id)],
    );
    // Official USD-M rule: the FIRST delta after the REST snapshot is bridged by the U/u
    // overlap (U <= lastUpdateId && u >= lastUpdateId); `pu` continuity is only required
    // from the second delta onwards, so a mismatching pu here must still be accepted.
    let bridging = format!(
        r#"{{"e":"depthUpdate","E":1700000001000,"T":1700000001000,"s":"BTCUSDT","U":{},"u":{},"pu":{},"b":[["60449.00","6.632"]],"a":[["60449.10","2.645"]]}}"#,
        snapshot_id,
        snapshot_id + 5,
        snapshot_id - 7
    );
    let mismatch = format!(
        r#"{{"e":"depthUpdate","E":1700000001100,"T":1700000001100,"s":"BTCUSDT","U":{},"u":{},"pu":{},"b":[["60449.00","6.632"]],"a":[["60449.10","2.645"]]}}"#,
        snapshot_id + 6,
        snapshot_id + 9,
        snapshot_id - 100
    );
    let ws = spawn_ws_fixture(vec![vec![
        envelope("btcusdt@depth@100ms", &bridging),
        envelope("btcusdt@depth@100ms", &mismatch),
        envelope(
            "btcusdt@markPrice@1s",
            r#"{"e":"markPriceUpdate","E":1700000002000,"s":"BTCUSDT","p":"60450.10000000","i":"60450.00000000","r":"0.00010000","T":1700000100000}"#,
        ),
    ]]);
    let mut adapter = BinanceWireAdapter::public_ws(
        WireProtocol::BinanceUsdMPerp,
        "BTCUSDT",
        "data:public:read",
        5,
        1000,
        Some(&ws.url),
        Some(&http.base),
        1,
        None,
    )
    .unwrap();
    let mut events = Vec::new();
    while let Some(event) = adapter.next_event().unwrap() {
        events.push(event);
    }
    let kinds: Vec<ChannelKind> = events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds[0], ChannelKind::BookSnapshot);
    assert_eq!(kinds[1], ChannelKind::BookDelta);
    assert_eq!(
        events[1].continuity.status,
        QualityStatus::Complete,
        "a matching pu bridges the delta"
    );
    assert_eq!(
        events[2].continuity.status,
        QualityStatus::Gap,
        "a mismatched pu is a marked gap, never a fabricated update"
    );
    assert_eq!(adapter.bridge().gaps, 1);
    assert_eq!(kinds[3], ChannelKind::PerpMark);
    assert_eq!(kinds[4], ChannelKind::PerpIndex);
    assert_eq!(kinds[5], ChannelKind::PerpFunding);
    match &events[5].payload {
        MarketPayload::PerpFunding { rate, .. } => {
            assert_eq!(*rate, myrmeon_core::fixed::Cash::parse("0.0001").unwrap());
        }
        other => panic!("unexpected perp funding payload {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------
// Real exchange rules: parse, validate and reject invalid wire levels.
// ---------------------------------------------------------------------------------------

#[test]
fn real_exchange_symbol_rules_validate_public_snapshot_levels() {
    let spot_rules = parse_symbol_rules(
        WireProtocol::BinanceSpot,
        &Json::parse(REAL_SPOT_EXCHANGE_INFO).unwrap(),
        "BTCUSDT",
    )
    .unwrap();
    assert_eq!(spot_rules.symbol, "BTCUSDT");
    assert_eq!(spot_rules.status, "TRADING");
    assert_eq!(spot_rules.price_tick.as_deref(), Some("0.01000000"));
    assert_eq!(spot_rules.qty_step.as_deref(), Some("0.00001000"));
    assert_eq!(spot_rules.min_notional.as_deref(), Some("5.00000000"));
    let perp_rules = parse_symbol_rules(
        WireProtocol::BinanceUsdMPerp,
        &Json::parse(REAL_PERP_EXCHANGE_INFO).unwrap(),
        "BTCUSDT",
    )
    .unwrap();
    assert_eq!(perp_rules.price_tick.as_deref(), Some("0.10"));
    assert_eq!(perp_rules.qty_step.as_deref(), Some("0.001"));
    assert_eq!(perp_rules.min_notional.as_deref(), Some("5"));

    // Real captured public snapshot levels satisfy the real filters.
    let snapshot = Json::parse(REAL_SPOT_DEPTH).unwrap();
    let levels = |key: &str| -> Vec<myrmeon_core::event::Level> {
        snapshot
            .get(key)
            .and_then(Json::as_array)
            .unwrap()
            .iter()
            .map(|row| {
                let pair = row.as_array().unwrap();
                myrmeon_core::event::Level {
                    price: myrmeon_core::fixed::Price::parse(pair[0].as_str().unwrap()).unwrap(),
                    qty: myrmeon_core::fixed::Qty::parse(pair[1].as_str().unwrap()).unwrap(),
                }
            })
            .collect()
    };
    spot_rules
        .validate_levels(&levels("bids"), &levels("asks"))
        .expect("real public snapshot satisfies the real tick/step filters");

    // A price that violates the tick and a quantity that violates the lot step are rejected
    // explicitly, never silently rounded into a fabricated level.
    let bad_price = vec![myrmeon_core::event::Level {
        price: myrmeon_core::fixed::Price::parse("60480.091").unwrap(),
        qty: myrmeon_core::fixed::Qty::parse("0.00001000").unwrap(),
    }];
    let error = spot_rules.validate_levels(&bad_price, &[]).unwrap_err();
    assert!(format!("{error}").contains("tick size"), "{error}");
    let bad_qty = vec![myrmeon_core::event::Level {
        price: myrmeon_core::fixed::Price::parse("60480.09000000").unwrap(),
        qty: myrmeon_core::fixed::Qty::parse("0.000015").unwrap(),
    }];
    let error = spot_rules.validate_levels(&[], &bad_qty).unwrap_err();
    assert!(format!("{error}").contains("lot step"), "{error}");
    // An unlisted symbol is explicitly unsupported, not defaulted.
    assert!(parse_symbol_rules(
        WireProtocol::BinanceSpot,
        &Json::parse(REAL_SPOT_EXCHANGE_INFO).unwrap(),
        "NOTLISTED"
    )
    .is_err());
}

#[test]
fn public_spot_trade_subscription_declares_and_decodes_individual_and_aggregate() {
    let http = spawn_http_fixture(REAL_SPOT_EXCHANGE_INFO.to_string(), vec![spot_snapshot_with_id(100)]);
    let ws = spawn_ws_fixture(vec![vec![
        envelope("btcusdt@aggTrade", r#"{"e":"aggTrade","s":"BTCUSDT","a":42,"f":42,"l":44,"p":"60480.09","q":"5","T":1700000001200,"m":false}"#),
        envelope("btcusdt@trade", r#"{"e":"trade","s":"BTCUSDT","t":42,"p":"60480.09","q":"1","T":1700000001200,"m":false}"#),
    ]]);
    let mut adapter = BinanceWireAdapter::public_ws(WireProtocol::BinanceSpot, "BTCUSDT",
        "data:controlled:read", 2, 5000, Some(&ws.url), Some(&http.base), 1, Some("btcusdt@trade".into())).unwrap();
    assert!(adapter.discover().iter().any(|b| b.channel == ChannelKind::IndividualTrade));
    assert_eq!(adapter.next_event().unwrap().unwrap().kind, ChannelKind::BookSnapshot);
    let agg = adapter.next_event().unwrap().unwrap();
    let individual = adapter.next_event().unwrap().unwrap();
    assert_eq!((agg.kind, individual.kind), (ChannelKind::Trade, ChannelKind::IndividualTrade));
    assert_ne!(agg.logical_occurrence(), individual.logical_occurrence());
}

#[test]
fn official_public_endpoints_match_the_documented_urls_and_streams() {
    let spot = BinancePublicEndpoints::spot("BTCUSDT").unwrap();
    assert!(spot
        .ws_url
        .starts_with("wss://stream.binance.com:9443/stream?streams=btcusdt@depth@100ms"));
    assert!(spot.ws_url.contains("btcusdt@aggTrade"));
    assert!(!spot.streams.iter().any(|s| s.ends_with("@trade")));
    let both = BinancePublicEndpoints::from_config(
        WireProtocol::BinanceSpot, "BTCUSDT", None, None, Some("btcusdt@trade")
    ).unwrap();
    assert!(both.ws_url.contains("btcusdt@trade"));
    assert!(both.ws_url.contains("btcusdt@aggTrade"));
    assert!(spot.ws_url.contains("btcusdt@bookTicker"));
    assert_eq!(
        spot.depth_url(100),
        "https://api.binance.com/api/v3/depth?symbol=BTCUSDT&limit=100"
    );
    assert_eq!(
        spot.exchange_info_url(),
        "https://api.binance.com/api/v3/exchangeInfo?symbol=BTCUSDT"
    );
    assert_eq!(spot.transport(), "public-ws-tls-direct");
    assert!(!spot.docs_revision.is_empty());
    let perp = BinancePublicEndpoints::usdm_perp("BTCUSDT").unwrap();
    assert!(perp
        .ws_url
        .starts_with("wss://fstream.binance.com/public/stream?streams=btcusdt@depth@100ms"));
    assert!(perp.market_ws_url.as_ref().unwrap().starts_with("wss://fstream.binance.com/market/stream?streams="));
    assert!(perp.market_ws_url.as_ref().unwrap().contains("btcusdt@markPrice@1s"));
    assert!(!perp.ws_url.contains("@markPrice"));
    assert_eq!(
        perp.depth_url(100),
        "https://fapi.binance.com/fapi/v1/depth?symbol=BTCUSDT&limit=100"
    );
    // Perp mark/index/funding come from the perp feed only; the spot endpoint never claims
    // them and no open-interest WebSocket channel is invented here.
    assert!(!spot.ws_url.contains("markPrice"));
    assert!(!perp.ws_url.contains("openInterest"));
}

// ---------------------------------------------------------------------------------------
// Real `myrmeon-reader` binary over the local controlled WS/HTTP fixture.
// ---------------------------------------------------------------------------------------

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_myrmeon-reader")
}

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::var_os("MYRMEON_R1_TEST_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"))
        .join("r1-public-adapter")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

fn reader_config(
    dir: &Path,
    addr: &str,
    token: &str,
    boot: &str,
    ws_url: &str,
    rest_base: &str,
) -> PathBuf {
    let value = Json::object()
        .set("service_addr", Json::str(addr))
        .set("token", Json::str(token))
        .set(
            "boot_file",
            Json::str(dir.join("boot.txt").display().to_string()),
        )
        .set("interval_ms", Json::int(0))
        .set("limit", Json::int(0))
        .set("loop", Json::Bool(false))
        .set("raw_dir", Json::str(dir.join("raw").display().to_string()))
        .set(
            "ready_file",
            Json::str(dir.join("reader-ready.json").display().to_string()),
        )
        .set("venue", Json::str("binance-spot"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("timeline", Json::str("r1-public-timeline"))
        .set("source_generation", Json::int(1))
        .set("start_sequence", Json::int(1))
        .set("publish_depth", Json::int(5))
        .set("raw_queue", Json::int(16))
        .set("feed_mode", Json::str("wire"))
        .set("wire_protocol", Json::str("binance-spot"))
        .set("wire_public_ws", Json::str(ws_url))
        .set("wire_rest_base", Json::str(rest_base))
        .set("max_reconnects", Json::int(1))
        .set("authorized_scope", Json::str("data:public:read"))
        .set(
            "market_policy",
            Json::object().set("cut_deadline_ns", Json::int(2_000_000_000)),
        );
    let path = dir.join("reader.json");
    std::fs::write(&path, value.canonical_string()).expect("write reader config");
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).unwrap();
    path
}

fn service_stub(
    listener: TcpListener,
    token: String,
    boot: String,
) -> thread::JoinHandle<Vec<Json>> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("reader connect");
        myrmeon_platform::ipc::set_timeouts(&stream, 60_000, 60_000).unwrap();
        myrmeon_platform::ipc::handshake_server(&mut stream, &token, &boot).expect("handshake");
        myrmeon_platform::ipc::write_frame(
            &mut stream,
            &Json::object().set("type", Json::str("WELCOME")),
        )
        .unwrap();
        let mut frames = Vec::new();
        while let Ok(frame) = myrmeon_platform::ipc::read_frame(&mut stream) {
            frames.push(frame);
        }
        frames
    })
}

fn read_json(path: &Path) -> Json {
    Json::parse(&std::fs::read_to_string(path).expect("read json")).expect("parse json")
}

#[test]
fn real_reader_public_ws_fixture_e2e_reports_controlled_transport() {
    let dir = work_dir("reader-ws-fixture");
    let http = spawn_http_fixture(
        REAL_SPOT_EXCHANGE_INFO.to_string(),
        vec![spot_snapshot_with_id(100), spot_snapshot_with_id(200)],
    );
    let ws = spawn_ws_fixture(vec![
        vec![
            envelope(
                "btcusdt@depth@100ms",
                r#"{"e":"depthUpdate","E":1700000001000,"s":"BTCUSDT","U":101,"u":105,"b":[["60480.09000000","8.27512000"]],"a":[["60480.10000000","0.54192000"]]}"#,
            ),
            envelope(
                "btcusdt@aggTrade",
                r#"{"e":"aggTrade","E":1700000001200,"s":"BTCUSDT","a":42,"p":"60480.09000000","q":"0.50000000","T":1700000001200,"m":false}"#,
            ),
        ],
        vec![envelope(
            "btcusdt@depth@100ms",
            r#"{"e":"depthUpdate","E":1700000002000,"s":"BTCUSDT","U":201,"u":205,"b":[["60480.08000000","0.01267000"]],"a":[["60480.11000000","0.04163000"]]}"#,
        )],
    ]);
    let token = "r1-public-ws-token".to_string();
    let boot = "r1-public-ws-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_addr = listener.local_addr().unwrap().to_string();
    let config = reader_config(&dir, &service_addr, &token, &boot, &ws.url, &http.base);
    let stub = service_stub(listener, token, boot);
    let output = Command::new(bin())
        .arg("--config")
        .arg(&config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run reader binary");
    assert!(
        output.status.success(),
        "reader failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frames = stub.join().unwrap();
    let fault_lines = std::fs::read_to_string(dir.join("reader-ready.faults.jsonl"))
        .expect("persisted Reader reconnect observations");
    let fault_rows: Vec<_> = fault_lines.lines().filter(|line| !line.is_empty())
        .map(|line| Json::parse(line).unwrap()).collect();
    let reconnect = fault_rows.iter().find(|row| row.str_field("phase").unwrap() == "RECONNECTED")
        .expect("the Reader observed a new connection generation");
    assert_eq!(reconnect.str_field("schema").unwrap(), "myrmeon-fault-observation/1");
    assert_eq!(reconnect.get("occurred_at_ns"), Some(&Json::Null));
    let recovered = fault_rows.iter().find(|row| row.str_field("phase").unwrap() == "PROGRESS_CONFIRMED")
        .expect("the Reader wrote a cut from the new generation");
    assert_eq!(recovered.get("evidence").unwrap().str_field("incident_id"), reconnect.str_field("event_id"));
    assert!(recovered.int_field("observed_at_ns").unwrap() >= reconnect.int_field("observed_at_ns").unwrap());
    let generation = reconnect.get("last_progress").unwrap().int_field("source_generation").unwrap();
    let first_new_cut_index = frames.iter().position(|frame| {
        frame.str_field("type").ok() == Some(myrmeon_runtime::protocol::MARKET_CUT)
            && frame.get("cut").and_then(|cut| cut.get("cut_ref"))
                .and_then(|reference| reference.int_field("source_generation").ok()) == Some(generation)
    }).expect("actual first new generation cut");
    let progress = recovered.get("last_progress").unwrap();
    assert_eq!(progress.int_field("source_generation").unwrap(), generation);
    assert_eq!(progress.int_field("reader_publication_sequence").unwrap(), first_new_cut_index as i64 + 1);
    assert_eq!(fault_rows.iter().filter(|row| row.str_field("phase").ok() == Some("PROGRESS_CONFIRMED")
        && row.get("evidence").and_then(|e| e.str_field("incident_id").ok()) == reconnect.str_field("event_id").ok()).count(), 1);
    let cuts: Vec<&Json> = frames
        .iter()
        .filter(|frame| frame.str_field("type").unwrap_or("") == myrmeon_runtime::protocol::MARKET_CUT)
        .collect();
    let typed: Vec<&Json> = frames
        .iter()
        .filter(|frame| frame.str_field("type").unwrap_or("") == myrmeon_runtime::protocol::MARKET_EVENT)
        .collect();
    assert!(
        cuts.len() >= 4,
        "snapshot+delta for both connections publish pinned cuts: {}",
        cuts.len()
    );
    assert!(!typed.is_empty(), "the trade typed relay frame is published");
    for frame in cuts.iter().chain(typed.iter()) {
        for event in frame.get("events").and_then(Json::as_array).unwrap() {
            assert_eq!(event.get("logical_time").unwrap().str_field("timeline").unwrap(),"r1-public-timeline");
        }
    }
    let report = read_json(&dir.join("raw").join("reader-report.json"));
    assert_eq!(report.str_field("mode").unwrap(), "wire-public-ws");
    // Both sessions yielded usable data. No explicit limit or shutdown
    // ended the Reader, so the second close exhausted the single retry.
    assert!(report.bool_field("execution_ok").unwrap());
    assert!(report.bool_field("data_ready").unwrap());
    assert_eq!(report.str_field("status").unwrap(), "DEGRADED");
    assert_eq!(report.str_field("dataset_quality").unwrap(), "RETRY_EXHAUSTED");
    let qualification = report.get("qualification").expect("qualification");
    assert_eq!(
        qualification.str_field("status").unwrap(),
        "CONTROLLED_WS_HTTP_FIXTURE",
        "a loopback WS/HTTP pair is never claimed as live public qualification"
    );
    assert_eq!(
        qualification.str_field("transport").unwrap(),
        "controlled-ws-http-fixture"
    );
    assert!(!qualification.bool_field("live_public_qualified").unwrap());
    let bridge = report.get("bridge").expect("bridge/transport metrics");
    assert_eq!(bridge.int_field("gaps").unwrap(), 0, "bridge continuity kept");
    let transport = bridge.get("transport_report").expect("transport report");
    assert_eq!(transport.str_field("transport").unwrap(), "controlled-ws-http-fixture");
    assert_eq!(transport.int_field("reconnects").unwrap(), 2);
    assert_eq!(transport.int_field("rest_snapshots").unwrap(), 2);
    let rules = transport.get("rules").expect("exchange rules");
    assert_eq!(rules.str_field("symbol").unwrap(), "BTCUSDT");
    assert!(
        !transport.str_field("rules_digest").unwrap().is_empty(),
        "the real rules digest is reported"
    );
    assert_eq!(
        report
            .get("publish")
            .and_then(|publish| publish.bool_field("failed").ok())
            .unwrap(),
        false
    );
    // Evidence capture.
    let evidence = std::env::var_os("MYRMEON_R1_TEST_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
        .join("evidence").join("r1-market");
    std::fs::create_dir_all(&evidence).unwrap();
    let _ = std::fs::copy(
        dir.join("raw").join("reader-report.json"),
        evidence.join("i07-reader-ws-fixture-report.json"),
    );
    let _ = std::fs::copy(
        dir.join("raw").join("raw-quality.json"),
        evidence.join("i07-reader-ws-fixture-quality.json"),
    );
}

// ---------------------------------------------------------------------------------------
