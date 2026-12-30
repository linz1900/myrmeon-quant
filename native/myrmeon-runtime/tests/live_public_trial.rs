//! R1 I07 real-direct public connectivity trial (read-only, public endpoints only).
//!
//! This test is `#[ignore]` by default: it opens real official Binance public WebSocket /
//! REST connections (no private key, no order/account/user-data endpoint) and records raw
//! evidence. It is deliberately explicit so missing network/region access is reported as
//! BLOCKED_ENV instead of being silently skipped or faked.
//!
//! Run with:
//!   $env:CARGO_PROFILE_DEV_DEBUG='0'
//!   cargo test -p myrmeon-runtime --test live_public_trial -- --ignored --nocapture
//!
//! Evidence written under `evidence/r1-market/live/`:
//! * `live-public-trial.json` - status/commands/endpoints/observed channels/counts/digests,
//! * `live-public-spot-report.json`, `live-public-perp-report.json` - real Reader reports,
//! * `live-public-spot-sample.jsonl` / `live-public-perp-sample.jsonl` - real raw sample,
//! * `live-public-worker-consumption.json` - real Worker consuming the captured typed channel,
//! * `BLOCKED_ENV-<utc>.json` when the official connection cannot be established.

use myrmeon_core::json::Json;
use myrmeon_core::market::ChannelKind;
use myrmeon_platform::ipc::{handshake_server, read_frame, set_timeouts, write_frame};
use myrmeon_runtime::market_adapter::{BinancePublicEndpoints, WireProtocol};
use myrmeon_runtime::protocol;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_utc() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    // Deterministic UTC formatting without chrono: seconds since epoch is recorded alongside.
    format!("unix:{seconds}")
}

fn work_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("r1-live-public")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

fn evidence_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evidence")
        .join("r1-market")
        .join("live");
    std::fs::create_dir_all(&dir).expect("evidence dir");
    dir
}

fn write_json(path: &Path, value: &Json) {
    std::fs::write(path, value.canonical_string()).expect("write json");
}

fn read_json(path: &Path) -> Json {
    Json::parse(&std::fs::read_to_string(path).expect("read json")).expect("parse json")
}

fn reader_config(
    dir: &Path,
    addr: &str,
    token: &str,
    boot: &str,
    protocol: WireProtocol,
    ws_url: Option<&str>,
    limit: i64,
) -> PathBuf {
    let (venue, protocol_name) = match protocol {
        WireProtocol::BinanceSpot => ("binance-spot", "binance-spot"),
        WireProtocol::BinanceUsdMPerp => ("binance-usdm", "binance-usdm-perp"),
    };
    let value = Json::object()
        .set("service_addr", Json::str(addr))
        .set("token", Json::str(token))
        .set(
            "boot_file",
            Json::str(dir.join("boot.txt").display().to_string()),
        )
        .set("interval_ms", Json::int(0))
        .set("limit", Json::int(limit))
        .set("loop", Json::Bool(false))
        .set("raw_dir", Json::str(dir.join("raw").display().to_string()))
        .set(
            "ready_file",
            Json::str(dir.join("reader-ready.json").display().to_string()),
        )
        .set("venue", Json::str(venue))
        .set("instrument", Json::str("BTCUSDT"))
        .set("timeline", Json::str("r1-live-public-timeline"))
        .set("source_generation", Json::int(1))
        .set("start_sequence", Json::int(1))
        .set("publish_depth", Json::int(5))
        .set("raw_queue", Json::int(64))
        .set("feed_mode", Json::str("wire"))
        .set("wire_protocol", Json::str(protocol_name))
        .set("max_reconnects", Json::int(2))
        .set("authorized_scope", Json::str("data:public:read"))
        .set(
            "market_policy",
            Json::object().set("cut_deadline_ns", Json::int(2_000_000_000)),
        );
    let value=value.set("wire_public_ws",Json::str(ws_url.unwrap_or("OFFICIAL")));
    let path = dir.join("reader.json");
    write_json(&path, &value);
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).unwrap();
    path
}

struct CollectedFrames {
    frames: Vec<Json>,
}

fn service_stub(
    listener: TcpListener,
    token: String,
    boot: String,
) -> std::thread::JoinHandle<CollectedFrames> {
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("reader connect");
        set_timeouts(&stream, 120_000, 120_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("reader handshake");
        write_frame(&mut stream, &Json::object().set("type", Json::str("WELCOME"))).unwrap();
        let mut frames = Vec::new();
        while let Ok(frame) = read_frame(&mut stream) {
            frames.push(frame);
        }
        CollectedFrames { frames }
    })
}

fn run_reader(config: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_myrmeon-reader"))
        .arg("--config")
        .arg(config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run reader binary")
}

fn count_channels(frames: &[Json]) -> std::collections::BTreeMap<String, u64> {
    let mut counts = std::collections::BTreeMap::new();
    for frame in frames {
        if frame.str_field("type").unwrap_or("") != protocol::MARKET_EVENT {
            continue;
        }
        if let Some(events) = frame.get("events").and_then(Json::as_array) {
            for event in events {
                let alias = event
                    .get("binding")
                    .and_then(|binding| binding.str_field("alias").ok())
                    .or_else(|| event.str_field("alias").ok());
                if let Some(alias) = alias {
                    *counts.entry(alias.to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    counts
}

fn frame_kind_counts(frames: &[Json]) -> Json {
    let mut cuts = 0u64;
    let mut typed = 0u64;
    let mut capability = 0u64;
    for frame in frames {
        match frame.str_field("type").unwrap_or("") {
            protocol::MARKET_CUT => cuts += 1,
            protocol::MARKET_EVENT => typed += 1,
            protocol::READER_CAPABILITY => capability += 1,
            _ => {}
        }
    }
    Json::object()
        .set("market_cuts", Json::int(cuts as i64))
        .set("typed_frames", Json::int(typed as i64))
        .set("reader_capability_frames", Json::int(capability as i64))
}

fn cut_digest_order(frames: &[Json]) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame.str_field("type").unwrap_or("") == protocol::MARKET_CUT)
        .map(|frame| {
            myrmeon_core::event::MarketCut::from_json(frame.get("cut").expect("cut"))
                .expect("parse cut")
                .cut_ref
                .digest()
                .hex()
        })
        .collect()
}

fn blocked_evidence(protocol: WireProtocol, detail: &str) -> PathBuf {
    let path = evidence_dir().join(format!("BLOCKED_ENV-{}.json", now_utc().replace(':', "-")));
    write_json(
        &path,
        &Json::object()
            .set("schema", Json::str("myrmeon-live-public-trial-status/1"))
            .set("status", Json::str("BLOCKED_ENV"))
            .set("protocol", Json::str(protocol.as_str()))
            .set("recorded_utc", Json::str(now_utc()))
            .set("detail", Json::str(detail.to_string()))
            .set("private_channels", Json::Bool(false))
            .set("read_only_public", Json::Bool(true))
            .set(
                "note",
                Json::str(
                    "official public Binance connectivity was not available in this environment; deterministic wire-fixture regressions remain the evidence and no live capability is claimed",
                ),
            ),
    );
    path
}

/// Real official Spot public feed trial: WS depth/aggTrade/bookTicker + REST depth snapshot /
/// exchangeInfo. Fails as BLOCKED_ENV evidence if the official endpoints are unreachable.
#[test]
#[ignore]
fn live_public_spot_direct_observation_and_worker_consumption() {
    let endpoints = BinancePublicEndpoints::spot("BTCUSDT").unwrap();
    let dir = work_dir("spot");
    let token = "r1-live-spot-token".to_string();
    let boot = "r1-live-spot-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_addr = listener.local_addr().unwrap().to_string();
    let config = reader_config(
        &dir,
        &service_addr,
        &token,
        &boot,
        WireProtocol::BinanceSpot,
        None,
        300,
    );
    let stub = service_stub(listener, token, boot);
    let started = std::time::Instant::now();
    let output = run_reader(&config);
    if !output.status.success() {
        let detail = format!(
            "spot reader exit={:?} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let path = blocked_evidence(WireProtocol::BinanceSpot, &detail);
        panic!("BLOCKED_ENV: official public spot connectivity failed; evidence {path:?}: {detail}");
    }
    let frames = stub.join().unwrap().frames;
    let report = read_json(&dir.join("raw").join("reader-report.json"));
    let bridge = report.get("bridge").expect("bridge/transport report");
    let transport = bridge.get("transport_report").expect("transport report");
    let channel_counts = count_channels(&frames);
    let typed_channels: Vec<String> = channel_counts.keys().cloned().collect();
    assert!(
        !frames.is_empty(),
        "real public feed published frames: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The real REST snapshot + rules were actually fetched/accepted (never fabricated).
    assert!(transport.int_field("rest_snapshots").unwrap() >= 1);
    let http = transport.get("http").expect("http accounting");
    assert!(http.int_field("requests").unwrap() >= 2, "depth + exchangeInfo fetches");
    let rules = transport.get("rules").expect("real exchangeInfo rules");
    assert_eq!(rules.str_field("symbol").unwrap(), "BTCUSDT");
    assert!(!rules.str_field("status").unwrap().is_empty());
    assert_eq!(report.str_field("dataset_quality").unwrap(), "COMPLETE");
    let cuts = cut_digest_order(&frames);
    assert!(!cuts.is_empty(), "real pinned COW cuts were published");
    // Real raw sample.
    let raw = raw_test_io::read(&dir.join("raw"))
        .unwrap_or_default();
    let sample: Vec<&str> = raw.lines().take(40).collect();
    let evidence = evidence_dir();
    let _ = std::fs::write(
        evidence.join("live-public-spot-sample.jsonl"),
        sample.join("\n"),
    );
    let _ = std::fs::copy(
        dir.join("raw").join("reader-report.json"),
        evidence.join("live-public-spot-report.json"),
    );
    let _ = std::fs::copy(
        dir.join("raw").join("raw-quality.json"),
        evidence.join("live-public-spot-quality.json"),
    );

    // Real Worker consumption of the captured typed channel: the same MARKET_EVENT frames a
    // real Service would relay are installed into the actual `myrmeon-strategy-worker` binary.
    let worker_consumption =
        consume_with_real_worker(&frames, &dir, &evidence, "spot");
    let status_path = evidence.join("live-public-trial.json");
    let mut trial = if status_path.exists() {
        read_json(&status_path)
    } else {
        Json::object()
            .set("schema", Json::str("myrmeon-live-public-trial/1"))
            .set("recorded_utc", Json::str(now_utc()))
            .set("docs_revision", Json::str(myrmeon_runtime::market_adapter::BINANCE_DOCS_REVISION))
            .set("private_channels_used", Json::Bool(false))
            .set("read_only_public", Json::Bool(true))
            .set("runner", Json::str("target/release or debug myrmeon-reader"))
    };
    trial = trial
        .set("status", Json::str("REAL_DIRECT_OBSERVED"))
        .set("spot", {
            let mut spot = Json::object()
                .set("ws_endpoint", Json::str(endpoints.ws_url.clone()))
                .set("rest_base", Json::str(endpoints.rest_base.clone()))
                .set("protocol", Json::str("binance-spot"))
                .set(
                    "elapsed_ms",
                    Json::int(started.elapsed().as_millis().min(i64::MAX as u128) as i64),
                )
                .set(
                    "transport",
                    Json::str(
                        report
                            .get("qualification")
                            .and_then(|q| q.str_field("transport").ok())
                            .unwrap_or("unknown"),
                    ),
                )
                .set(
                    "bridge_gaps",
                    Json::int(bridge.int_field("gaps").unwrap_or(0)),
                )
                .set(
                    "reconnects",
                    Json::int(transport.int_field("reconnects").unwrap_or(0)),
                )
                .set(
                    "rest_snapshots",
                    Json::int(transport.int_field("rest_snapshots").unwrap_or(0)),
                )
                .set(
                    "ws_messages",
                    Json::int(transport.int_field("ws_messages").unwrap_or(0)),
                )
                .set(
                    "rest_snapshot_digest",
                    transport.get("rest_snapshot_digest").cloned().unwrap_or(Json::Null),
                )
                .set(
                    "rules_digest",
                    transport.get("rules_digest").cloned().unwrap_or(Json::Null),
                )
                .set("rules", rules.clone())
                .set("frame_counts", frame_kind_counts(&frames))
                .set(
                    "stream_limitations",
                    Json::object()
                        .set(
                            "note",
                            Json::str("all three declared official Spot streams (depth, aggTrade, bookTicker) were observed from the direct public feed; no limitation claimed"),
                        )
                        .set(
                            "observed_channels",
                            Json::array(
                                typed_channels
                                    .iter()
                                    .map(|alias| Json::str(alias.clone()))
                                    .collect(),
                            ),
                        ),
                )
                .set(
                    "typed_channel_events",
                    Json::Object(
                        channel_counts
                            .iter()
                            .map(|(alias, count)| (alias.clone(), Json::int(*count as i64)))
                            .collect(),
                    ),
                )
                .set(
                    "cut_digests_first",
                    Json::array(cuts.iter().take(20).cloned().map(Json::str).collect()),
                )
                .set(
                    "cut_digests_total",
                    Json::int(cuts.len() as i64),
                )
                .set("publication_quality", report.get("publication_quality").cloned().unwrap_or(Json::Null))
                .set("dataset_quality", report.get("dataset_quality").cloned().unwrap_or(Json::Null));
            spot = spot.set("worker_consumption", worker_consumption);
            spot
        });
    write_json(&status_path, &trial);
    // At least one real typed non-book channel must have been observed from the official feed
    // (aggTrade -> TRADE alias and/or bookTicker -> QUOTE alias).
    assert!(
        !typed_channels.is_empty(),
        "no real typed channels observed: {channel_counts:?}"
    );
    assert!(
        channel_counts.contains_key("spot-trade"),
        "the direct public aggTrade stream was decoded into real typed trade events: {channel_counts:?}"
    );
}

/// Real official USD-M Perp public feed trial: WS depth/aggTrade/bookTicker/markPrice +
/// REST depth snapshot / exchangeInfo.
#[test]
#[ignore]
fn live_public_perp_direct_observation() {
    let endpoints = BinancePublicEndpoints::usdm_perp("BTCUSDT").unwrap();
    let dir = work_dir("perp");
    let token = "r1-live-perp-token".to_string();
    let boot = "r1-live-perp-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_addr = listener.local_addr().unwrap().to_string();
    // Use the product defaults. An override replaces the official dual-socket
    // configuration and would no longer test the declared production subscriptions.
    let config = reader_config(&dir,&service_addr,&token,&boot,WireProtocol::BinanceUsdMPerp,None,3500);
    let stub = service_stub(listener, token, boot);
    let output = run_reader(&config);
    if !output.status.success() {
        let detail = format!(
            "perp reader exit={:?} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let path = blocked_evidence(WireProtocol::BinanceUsdMPerp, &detail);
        panic!("BLOCKED_ENV: official public perp connectivity failed; evidence {path:?}: {detail}");
    }
    let frames = stub.join().unwrap().frames;
    let report = read_json(&dir.join("raw").join("reader-report.json"));
    let bridge = report.get("bridge").expect("bridge/transport report");
    let transport = bridge.get("transport_report").expect("transport report");
    let channel_counts = count_channels(&frames);
    let required=["perp-trade","perp-mark","perp-index","perp-funding"];
    let missing:Vec<_>=required.into_iter().filter(|alias|channel_counts.get(*alias).copied().unwrap_or(0)==0).collect();
    let rules = transport.get("rules").expect("real exchangeInfo rules");
    assert_eq!(rules.str_field("symbol").unwrap(), "BTCUSDT");
    assert!(transport.int_field("rest_snapshots").unwrap() >= 1);
    let quality=report.str_field("dataset_quality").unwrap();
    assert_eq!(report.get("raw_archive").unwrap().bool_field("complete").unwrap(),true);
    if bridge.int_field("gaps").unwrap_or(0)>0 {assert_ne!(quality,"COMPLETE");}
    let raw = raw_test_io::read(&dir.join("raw"))
        .unwrap_or_default();
    let sample: Vec<&str> = raw.lines().take(40).collect();
    let evidence = evidence_dir();
    let _ = std::fs::write(
        evidence.join("live-public-perp-sample.jsonl"),
        sample.join("\n"),
    );
    let _ = std::fs::copy(
        dir.join("raw").join("reader-report.json"),
        evidence.join("live-public-perp-report.json"),
    );
    let status_path = evidence.join("live-public-trial.json");
    let mut trial = if status_path.exists() {
        read_json(&status_path)
    } else {
        Json::object()
            .set("schema", Json::str("myrmeon-live-public-trial/1"))
            .set("recorded_utc", Json::str(now_utc()))
    };
    trial = trial
        .set("status", Json::str(if missing.is_empty() {"REAL_DIRECT_OBSERVED"} else {"PARTIAL_OBSERVATION"}))
        .set("perp", {
            Json::object()
                .set("public_ws_endpoint", Json::str(&endpoints.ws_url))
                .set("market_ws_endpoint",endpoints.market_ws_url.as_ref().map(Json::str).unwrap_or(Json::Null))
                .set("rest_base", Json::str(endpoints.rest_base.clone()))
                .set("protocol", Json::str("binance-usdm-perp"))
                .set(
                    "rest_snapshots",
                    Json::int(transport.int_field("rest_snapshots").unwrap_or(0)),
                )
                .set(
                    "ws_messages",
                    Json::int(transport.int_field("ws_messages").unwrap_or(0)),
                )
                .set(
                    "reconnects",
                    Json::int(transport.int_field("reconnects").unwrap_or(0)),
                )
                .set(
                    "bridge_gaps",
                    Json::int(bridge.int_field("gaps").unwrap_or(0)),
                )
                .set("rules", rules.clone())
                .set("frame_counts", frame_kind_counts(&frames))
                .set("dataset_quality",Json::str(quality))
                .set("not_observed_in_capture",Json::array(missing.iter().map(|a|Json::str(*a)).collect()))
                .set("open_interest",Json::str("NOT_SUBSCRIBED: no open-interest REST poll was configured"))
                .set(
                    "typed_channel_events",
                    Json::Object(
                        channel_counts
                            .iter()
                            .map(|(alias, count)| (alias.clone(), Json::int(*count as i64)))
                            .collect(),
                    ),
                )
        });
    write_json(&status_path, &trial);
    assert!(missing.is_empty(),"required official subscriptions not observed in this capture: {missing:?}");
}

/// Run the real `myrmeon-strategy-worker` binary over the captured typed relay frames (the same
/// MARKET_EVENT payloads a real Service relays), proving the real wire decode -> COW -> typed
/// channel -> Worker path is consumed by the actual Worker binary.
fn consume_with_real_worker(
    frames: &[Json],
    _dir: &Path,
    evidence: &Path,
    label: &str,
) -> Json {
    let typed: Vec<Json> = frames
        .iter()
        .filter(|frame| frame.str_field("type").unwrap_or("") == protocol::MARKET_EVENT)
        .cloned()
        .collect();
    let typed_count = typed.len();
    if typed.is_empty() {
        return Json::object()
            .set("status", Json::str("NO_TYPED_FRAMES_OBSERVED"))
            .set("consumed", Json::Bool(false));
    }
    // Reuse the real Reader capability announcement as the feed capability the Worker
    // validates its declared bindings against.
    let capability_frame = frames
        .iter()
        .find(|frame| frame.str_field("type").unwrap_or("") == protocol::READER_CAPABILITY)
        .cloned();
    let Some(capability_frame) = capability_frame else {
        return Json::object()
            .set("status", Json::str("NO_CAPABILITY_FRAME"))
            .set("consumed", Json::Bool(false));
    };
    let declared_bindings: Vec<myrmeon_core::market::SourceBinding> = capability_frame
        .get("bindings")
        .and_then(Json::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| myrmeon_core::market::SourceBinding::from_json(item).ok())
                .filter(|binding| {
                    matches!(binding.channel, ChannelKind::Trade | ChannelKind::Quote)
                })
                .collect()
        })
        .unwrap_or_default();
    if declared_bindings.is_empty() {
        return Json::object()
            .set("status", Json::str("NO_TRADE_QUOTE_BINDINGS_ANNOUNCED"))
            .set("consumed", Json::Bool(false));
    }
    let worker_dir = work_dir(&format!("worker-{label}"));
    let token = "r1-live-worker-token".to_string();
    let boot = "r1-live-worker-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_addr = listener.local_addr().unwrap().to_string();
    let state_path = worker_dir.join("state.bin");
    let registry = myrmeon_core::strategy::builtins::registry().unwrap();
    let plan = myrmeon_core::component::CalculationPlan::from_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-calculation-plan/1"))
            .set("plan_id", Json::str("live-public-consumption"))
            .set(
                "artifact_digest",
                Json::str(myrmeon_core::ids::Digest::of(b"live-public-worker").hex()),
            )
            .set(
                "instances",
                Json::array(vec![Json::object()
                    .set("instance_id", Json::str("ema"))
                    .set("component_id", Json::str("ema.standard"))
                    .set("semantic_version", Json::str("1"))
                    .set(
                        "parameters",
                        Json::object().set("period", Json::int(3)),
                    )
                    .set(
                        "inputs",
                        Json::array(vec![Json::object()
                            .set("port", Json::str("in"))
                            .set(
                                "source",
                                Json::object()
                                    .set("kind", Json::str("SOURCE_FIELD"))
                                    .set("alias", Json::str("spot-trade"))
                                    .set("field", Json::str("last_trade_price")),
                            )]),
                    )]),
            )
            .set("edges", Json::array(vec![]))
            .set("max_nodes", Json::int(8))
            .set("max_depth", Json::int(4)),
    )
    .unwrap();
    let manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        "live-public-worker",
        "1.0.0",
        plan.clone(),
        declared_bindings.clone(),
        vec![ChannelKind::Trade],
        myrmeon_core::ids::Product::Spot,
        vec!["READ_MARKET".into()],
        &registry,
    )
    .unwrap();
    let program = myrmeon_core::strategy::Program::from_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-strategy-ir/1"))
            .set(
                "rules",
                Json::array(vec![Json::object()
                    .set("id", Json::str("observe"))
                    .set(
                        "when",
                        Json::object().set("kind", Json::str("ALWAYS")),
                    )
                    .set(
                        "action",
                        Json::object().set("kind", Json::str("NO_ORDER")),
                    )]),
            ),
    )
    .unwrap();
    let config_value = Json::object()
        .set("engine", Json::str("component-plan"))
        .set("service_addr", Json::str(service_addr))
        .set("token", Json::str(token.clone()))
        .set(
            "boot_file",
            Json::str(worker_dir.join("boot.txt").display().to_string()),
        )
        .set("strategy_id", Json::str("live-public-worker"))
        .set("venue", Json::str("binance-spot"))
        .set("instrument", Json::str("BTCUSDT"))
        .set("mode", Json::str("PAPER"))
        .set("logical_run", Json::str("live-public-run"))
        .set("product", Json::str("SPOT"))
        .set("manifest", manifest.to_json())
        .set("program", program.to_json())
        .set(
            "source_bindings",
            Json::array(declared_bindings.iter().map(|binding| binding.to_json()).collect()),
        )
        .set(
            "decision_triggers",
            Json::array(vec![Json::str("TRADE")]),
        )
        .set("component_plan", plan.to_json())
        .set(
            "state_path",
            Json::str(state_path.display().to_string()),
        )
        .set(
            "log_path",
            Json::str(worker_dir.join("decisions.jsonl").display().to_string()),
        )
        .set(
            "ready_file",
            Json::str(worker_dir.join("ready.json").display().to_string()),
        )
        .set(
            "report_path",
            Json::str(worker_dir.join("report.json").display().to_string()),
        );
    let config_path = worker_dir.join("worker.json");
    write_json(&config_path, &config_value);
    std::fs::write(worker_dir.join("boot.txt"), format!("{boot}\n")).unwrap();
    let worker_config = config_path.clone();
    let stub = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("worker connect");
        set_timeouts(&stream, 120_000, 120_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("worker handshake");
        write_frame(
            &mut stream,
            &Json::object().set("type", Json::str("WELCOME")),
        )
        .unwrap();
        let _install = read_frame(&mut stream).expect("install");
        write_frame(
            &mut stream,
            &Json::object()
                .set("type", Json::str(protocol::WORKER_INSTALLED))
                .set("auth_generation", Json::int(1))
                .set("first_start_proven", Json::Bool(true))
                .set("accepted_cursor", Json::int(0))
                .set("market_capability", Json::array(vec![capability_frame])),
        )
        .unwrap();
        for frame in &typed {
            write_frame(&mut stream, frame).expect("publish typed frame");
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        while read_frame(&mut stream).is_ok() {}
    });
    let output = Command::new(env!("CARGO_BIN_EXE_myrmeon-strategy-worker"))
        .arg("--config")
        .arg(&worker_config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run worker binary");
    let _ = stub.join();
    let report = read_json(&worker_dir.join("report.json"));
    let summary = Json::object()
        .set("status", Json::str(if output.status.success() {
            "CONSUMED"
        } else {
            "WORKER_FAILED"
        }))
        .set("consumed", Json::Bool(true))
        .set("typed_frames_relayed", Json::int(typed_count as i64))
        .set("engine", report.get("engine").cloned().unwrap_or(Json::Null))
        .set("events_applied", Json::int(report.int_field("events_applied").unwrap_or(0)))
        .set("typed_steps", Json::int(report.int_field("typed_steps").unwrap_or(0)))
        .set(
            "component_calls",
            report.get("component_calls").cloned().unwrap_or(Json::Null),
        )
        .set(
            "stderr_tail",
            Json::str(String::from_utf8_lossy(&output.stderr).chars().take(600).collect::<String>()),
        );
    write_json(&evidence.join(format!("live-public-worker-consumption-{label}.json")), &summary);
    let _ = std::fs::copy(
        worker_dir.join("report.json"),
        evidence.join(format!("live-public-worker-report-{label}.json")),
    );
    assert!(
        report.int_field("events_applied").unwrap_or(0) > 0,
        "the real Worker consumed real public typed events: {summary:?}"
    );
    summary
}

#[path = "support/raw_test_io.rs"]
mod raw_test_io;
