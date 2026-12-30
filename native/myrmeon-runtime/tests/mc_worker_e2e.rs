//! MC-W3/MC06/MC07 real-process evidence: the actual `myrmeon-strategy-worker` binary runs the
//! component plan runtime against a controlled service stub over the real framed IPC
//! protocol, writes its report/state through the background writer, is killed, and is
//! restarted from its persisted snapshot without repeating occurrences or orders.

mod mc_support;

use myrmeon_platform::ipc::{handshake_server, read_frame, set_timeouts, write_frame};
use mc_support::*;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_myrmeon-strategy-worker")
}

fn work_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("mc-e2e")
        .join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

fn write_json(path: &Path, value: &myrmeon_core::json::Json) {
    std::fs::write(path, value.canonical_string()).expect("write json");
}

fn component_worker_config(
    dir: &Path,
    addr: &str,
    boot: &str,
    token: &str,
    state_path: &Path,
    model: &str,
    parameters: myrmeon_core::json::Json,
    threshold: &str,
) -> PathBuf {
    let (model, semantic_version) = model.split_once('@').unwrap_or((model, "1"));
    let ports = if model == "online.candle" {
        vec![
            ("sample".into(), "spot-obs", "close"),
            ("label".into(), "spot-obs", "close"),
            ("f1".into(), "spot-obs", "close"),
        ]
    } else {
        vec![("in".into(), "spot-obs", "close")]
    };
    let node = instance("ema", model, parameters, ports)
        .set("semantic_version", myrmeon_core::json::Json::str(semantic_version));
    let plan = plan(vec![node], vec![]);
    let observation_binding = binding(
        "spot-obs",
        SPOT,
        myrmeon_core::ids::Product::Spot,
        myrmeon_core::market::ChannelKind::Observation,
        &["close"],
        0,
        "data:spot:read",
    );
    let registry = myrmeon_core::strategy::builtins::registry().unwrap();
    let manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        "mc-worker",
        "1.0.0",
        plan.clone(),
        vec![observation_binding.clone()],
        vec![myrmeon_core::market::ChannelKind::Observation],
        myrmeon_core::ids::Product::Spot,
        vec!["READ_MARKET".into(), "SPOT_IOC".into()],
        &registry,
    )
    .unwrap();
    let rules = program(vec![
        buy_rule(
            "ema-above",
            compare(component_operand("ema"), "GT", constant(threshold)),
        ),
        no_order_rule(
            "ema-warmup",
            myrmeon_core::json::Json::object().set(
                "kind",
                myrmeon_core::json::Json::str("ALWAYS"),
            ),
        ),
    ]);
    let value = myrmeon_core::json::Json::object()
        .set("engine", myrmeon_core::json::Json::str("component-plan"))
        .set("service_addr", myrmeon_core::json::Json::str(addr))
        .set("token", myrmeon_core::json::Json::str(token))
        .set(
            "boot_file",
            myrmeon_core::json::Json::str(dir.join("boot.txt").display().to_string()),
        )
        .set("strategy_id", myrmeon_core::json::Json::str("mc-worker"))
        .set("venue", myrmeon_core::json::Json::str(SPOT))
        .set("instrument", myrmeon_core::json::Json::str(INSTRUMENT))
        .set("mode", myrmeon_core::json::Json::str("PAPER"))
        .set("logical_run", myrmeon_core::json::Json::str("mc-e2e-run"))
        .set("product", myrmeon_core::json::Json::str("SPOT"))
        .set("manifest", manifest.to_json())
        .set("program", rules.to_json())
        .set(
            "source_bindings",
            myrmeon_core::json::Json::array(vec![observation_binding.to_json()]),
        )
        .set(
            "decision_triggers",
            myrmeon_core::json::Json::array(vec![myrmeon_core::json::Json::str("OBSERVATION")]),
        )
        .set("component_plan", plan.to_json())
        .set(
            "state_path",
            myrmeon_core::json::Json::str(state_path.display().to_string()),
        )
        .set(
            "log_path",
            myrmeon_core::json::Json::str(dir.join("worker-decisions.jsonl").display().to_string()),
        )
        .set(
            "ready_file",
            myrmeon_core::json::Json::str(dir.join("worker-ready.json").display().to_string()),
        )
        .set(
            "report_path",
            myrmeon_core::json::Json::str(dir.join("worker-report.json").display().to_string()),
        );
    let config_path = dir.join("worker.json");
    write_json(&config_path, &value);
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).unwrap();
    config_path
}

fn cut_frame(sequence: u64, last_price: &str) -> myrmeon_core::json::Json {
    let market_cut = cut(
        sequence as i64 * 1_000_000_000,
        "100",
        "101",
        Some(last_price),
        sequence,
    );
    myrmeon_runtime::protocol::market_cut(&market_cut, None)
}

/// Controlled service stub: handshake, install reply, publish cuts, acknowledge proposals.
/// Returns the proposal frames the real worker sent.
fn service_stub(
    listener: TcpListener,
    token: String,
    boot: String,
    accepted_cursor: u64,
    cuts: Vec<myrmeon_core::json::Json>,
) -> thread::JoinHandle<Vec<myrmeon_core::json::Json>> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("worker connect");
        set_timeouts(&stream, 20_000, 20_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("worker handshake");
        write_frame(
            &mut stream,
            &myrmeon_core::json::Json::object()
                .set("type", myrmeon_core::json::Json::str("WELCOME"))
                .set("auth_generation", myrmeon_core::json::Json::int(1)),
        )
        .unwrap();
        let install = read_frame(&mut stream).expect("install");
        assert_eq!(
            install.str_field("type").unwrap(),
            myrmeon_runtime::protocol::WORKER_INSTALL
        );
        write_frame(
            &mut stream,
            &myrmeon_core::json::Json::object()
                .set(
                    "type",
                    myrmeon_core::json::Json::str(myrmeon_runtime::protocol::WORKER_INSTALLED),
                )
                .set("auth_generation", myrmeon_core::json::Json::int(1))
                // Core accepted decision cursor: bound to the worker private-state restore.
                .set("first_start_proven", myrmeon_core::json::Json::Bool(accepted_cursor == 0))
                .set("accepted_cursor", myrmeon_core::json::Json::int(accepted_cursor as i64)),
        )
        .unwrap();
        let mut proposals = Vec::new();
        let mut accepted_cursor = accepted_cursor;
        for frame in cuts {
            write_frame(&mut stream, &frame).expect("publish cut");
            // The worker does not block on a receipt, but it will send a proposal for a
            // triggered step before the next cut; drain whatever is available then ack.
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(150)));
            loop {
                match read_frame(&mut stream) {
                    Ok(proposal) => {
                        let parsed =
                            myrmeon_runtime::protocol::proposal_from(&proposal).expect("proposal");
                        accepted_cursor += 1;
                        let receipt = myrmeon_core::event::DecisionReceipt {
                            decision_key: parsed.decision_key.as_string(),
                            disposition: myrmeon_core::event::Disposition::Accepted,
                            accepted_cursor,
                            economic_revision: 1,
                            order_refs: Vec::new(),
                        };
                        write_frame(
                            &mut stream,
                            &myrmeon_runtime::protocol::receipt_message(&receipt),
                        )
                        .expect("receipt");
                        proposals.push(proposal);
                        continue;
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(5_000)));
        }
        // Drain trailing proposals, then close so the worker exits and flushes.
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
        while let Ok(proposal) = read_frame(&mut stream) {
            proposals.push(proposal);
        }
        proposals
    })
}

fn run_worker(config: &Path) -> std::process::Output {
    Command::new(bin())
        .arg("--config")
        .arg(config)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run worker binary")
}

fn read_json(path: &Path) -> myrmeon_core::json::Json {
    let text = std::fs::read_to_string(path).expect("report file");
    myrmeon_core::json::Json::parse(&text).expect("report json")
}

#[cfg(feature = "candle")]
#[test]
fn lag_ring_matches_uninterrupted_worker_after_checkpoint_restore() {
    use myrmeon_core::json::Json;
    let reference = work_dir("lag-uninterrupted");
    let restart = work_dir("lag-restart");
    let prices = ["100", "90", "120", "95", "140", "80", "110", "160"];
    let run = |dir: &Path, receipt_cursor: usize, end: usize| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = component_worker_config(
            dir, &listener.local_addr().unwrap().to_string(), "lag-boot", "lag-token",
            &dir.join("lag.bin"), "feature.lag_return@2",
            Json::object().set("lag", Json::int(3)), "0",
        );
        let frames = (receipt_cursor..end)
            .map(|i| cut_frame(i as u64 + 1, prices[i])).collect();
        let peer = service_stub(listener, "lag-token".into(), "lag-boot".into(), receipt_cursor as u64, frames);
        let child = Command::new(bin()).arg("--config").arg(config)
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "Worker {pid}: {}", String::from_utf8_lossy(&output.stderr));
        let proposals = peer.join().unwrap();
        assert_eq!(proposals.len(), end - receipt_cursor);
        assert_eq!(read_json(&dir.join("worker-report.json")).int_field("updates").unwrap(), end as i64);
        (pid, proposals)
    };
    let (reference_pid, expected) = run(&reference, 0, prices.len());
    let (first_pid, mut actual) = run(&restart, 0, 5);
    assert!(restart.join("lag.bin").metadata().unwrap().len() > 0);
    let (next_pid, tail) = run(&restart, 5, prices.len());
    assert_ne!(first_pid, next_pid);
    actual.extend(tail);
    assert_eq!(actual, expected, "complete proposal envelopes, including restored trigger and state identities");
    eprintln!("lag reference_pid={reference_pid} first_pid={first_pid} restored_pid={next_pid} cursor=5 proposals={} full_envelopes_equal=true", actual.len());
}

#[test]
fn rolling_windows_match_backtest_and_real_paper_worker_after_restore() {
    use myrmeon_core::fixed::{Cash, Price, Qty};
    use myrmeon_core::ids::{Mode, Product, Side};
    use myrmeon_core::json::Json;
    use myrmeon_core::market::{ChannelKind, MarketPayload, NormalizedMarketEvent};
    use myrmeon_core::strategy::{builtins, StrategyManifest};
    use myrmeon_runtime::backtest::{
        run_plan, BacktestConfig, PlanDriverBoundary, PlanExecutionModel,
    };

    const SECOND: i64 = 1_000_000_000;
    let dir = work_dir("worker-rolling");
    let state = dir.join("rolling.bin");
    let token = "mc-rolling-token";
    let boot = "mc-rolling-boot";
    let mut trade = spot_trade(0);
    trade.required_depth = 0;
    trade.required_fields = vec!["trade_notional".into(), "aggressor_side".into()];
    let mut quote = binding("spot-quote", SPOT, Product::Spot, ChannelKind::Quote, &["best_bid"], 0, "data:spot:read");
    quote.required_depth = 0;
    let bindings = vec![trade.clone(), quote.clone()];
    let source_json = Json::array(bindings.iter().map(|binding| binding.to_json()).collect());
    let nodes = [("buy", "SUM", "BUY"), ("sell", "SUM", "SELL"), ("matches", "COUNT", "ANY")];
    let plan = plan(nodes.into_iter().map(|(name, operation, side)| instance(
        name, "rolling",
        Json::object().set("window_ns", Json::int(10 * SECOND)).set("capacity", Json::int(16))
            .set("operation", Json::str(operation)).set("aggressor", Json::str(side)),
        vec![("in".into(), "spot-trade", "trade_notional")],
    )).collect(), vec![]);
    let strategy = "mc-rolling";
    let manifest = StrategyManifest::component_plan_manifest(
        strategy, "1.0.0", plan.clone(), bindings, vec![ChannelKind::Quote], Product::Spot,
        vec!["READ_MARKET".into()], &builtins::registry().unwrap(),
    ).unwrap();
    let program = program(vec![no_order_rule("observe", Json::object().set("kind", Json::str("ALWAYS")))]);
    let trigger_json = Json::array(vec![Json::str("QUOTE")]);
    let mut trades = [ (1, Side::Buy, "2000"), (3, Side::Sell, "1000"), (5, Side::Buy, "5000"),
             (8, Side::Sell, "500"), (9, Side::Buy, "3000") ].into_iter().enumerate()
        .map(|(index, (at, side, price))| event(
            trade.clone(), index as u64 + 1, at * SECOND, at * SECOND,
            MarketPayload::AggregateTrade {
                price: Price::parse(price).unwrap(), qty: Qty::parse("1").unwrap(), side: Some(side),
                first_trade_id: Some(index as i64 + 1), last_trade_id: Some(index as i64 + 1),
            },
        )).collect::<Vec<_>>();
    let ticks = [10, 11, 20].into_iter().enumerate().map(|(index, t)| event(
        quote.clone(), index as u64 + 1, t * SECOND, t * SECOND,
        MarketPayload::Quote { bid: Some(Price::parse("100").unwrap()), ask: Some(Price::parse("101").unwrap()) },
    )).collect::<Vec<_>>();

    let mut late = trades[0].clone();
    late.available_at_ns = 12 * SECOND;
    late.received_at_ns = late.available_at_ns;
    late.logical_time.ticks_ns = late.available_at_ns;
    late.native_occurrence_id = "late-trade-6".into();
    late.source_sequence = 6;
    let mut guarded = engine(program.clone(), &manifest, &plan);
    let clock = virtual_clock(10 * SECOND);
    let mut state_before_decision = myrmeon_core::strategy::WorkerState::default();
    let step = input(cut(10 * SECOND, "100", "101", None, 1), 10 * SECOND,
        vec![trades[0].clone(), late], "5000", "0");
    let error = guarded.on_event_with_execution(&mut state_before_decision, &step, &clock, None).unwrap_err();
    assert!(error.to_string().contains("future market data"));
    assert_eq!(guarded.updates(), 0, "a future input must reject the whole step before changing state");

    let record = |name: &str, events: &[NormalizedMarketEvent]| {
        let path = dir.join(format!("{name}.jsonl"));
        std::fs::write(&path, events.iter().map(|e| e.to_json().canonical_string())
            .collect::<Vec<_>>().join("\n") + "\n").unwrap();
        Json::object().set("format", Json::str("NORMALIZED_MARKET_EVENT_JSONL"))
            .set("path", Json::str(path.display().to_string()))
            .set("source", Json::str(events[0].binding.alias.as_str()))
            .set("provenance", Json::str(events[0].provenance.as_str()))
            .set("rules_version", Json::str(events[0].rules_version.as_str()))
    };
    let feeds = Json::array(vec![record("trades", &trades), record("ticks", &ticks)]);
    let strategy_json = Json::object().set("id", Json::str(strategy))
        .set("manifest", manifest.to_json()).set("component_plan", plan.to_json())
        .set("program", program.to_json()).set("decision_triggers", trigger_json.clone())
        .set("authorized_capabilities", Json::array(vec![Json::str("READ_MARKET")]));
    let mut config = Json::parse(include_str!("../../../configs/backtest-ema.json")).unwrap();
    if let Json::Object(data) = &mut config { data.remove("dataset"); }
    let domain = config.get("domain").unwrap().clone().set("venue", Json::str(SPOT));
    let allocation = Json::array(vec![Json::object().set("strategy", Json::str(strategy))
        .set("asset", Json::str("USDT")).set("amount", Json::str("5000"))]);
    let replay_path = dir.join("replay.json");
    write_json(&replay_path, &config.set("timeline", Json::str(TIMELINE))
        .set("domain", domain).set("allocations", allocation).set("strategy", strategy_json)
        .set("historical_feeds", feeds).set("source_bindings", source_json.clone()));
    let replay = run_plan(&BacktestConfig::load(&replay_path).unwrap(), Mode::Backtest,
        PlanExecutionModel::NoExecution, PlanDriverBoundary::Backtest).unwrap();

    std::fs::write(dir.join("boot.txt"), boot).unwrap();
    let run_paper = |part: &str, cursor: u64, events: Vec<NormalizedMarketEvent>| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path = dir.join(format!("paper-{part}.json"));
        let trace_dir = dir.join(part);
        let config = Json::object().set("engine", Json::str("component-plan"))
            .set("service_addr", Json::str(listener.local_addr().unwrap().to_string()))
            .set("token", Json::str(token)).set("mode", Json::str("PAPER")).set("product", Json::str("SPOT"))
            .set("boot_file", Json::str(dir.join("boot.txt").display().to_string()))
            .set("logical_run", Json::str("mc-rolling-run")).set("strategy_id", Json::str(strategy))
            .set("venue", Json::str(SPOT)).set("instrument", Json::str(INSTRUMENT))
            .set("manifest", manifest.to_json()).set("program", program.to_json())
            .set("source_bindings", source_json.clone()).set("decision_triggers", trigger_json.clone())
            .set("component_plan", plan.to_json()).set("state_path", Json::str(state.display().to_string()))
            .set("log_path", Json::str(dir.join(format!("decisions-{part}.jsonl")).display().to_string()))
            .set("ready_file", Json::str(dir.join(format!("ready-{part}.json")).display().to_string()))
            .set("report_path", Json::str(dir.join(format!("report-{part}.json")).display().to_string()));
        write_json(&path, &config);
        let frames = events.into_iter().enumerate().map(|(i, event)|
            myrmeon_runtime::protocol::market_event(&[event], None, Some(account_json(cursor + i as u64 + 1)))).collect();
        let stub = service_stub(listener, token.into(), boot.into(), cursor, frames);
        let output = Command::new(bin()).arg("--config").arg(path)
            .env("MYRMEON_TRACE_DIR", &trace_dir).output().unwrap();
        assert!(output.status.success(), "Paper {part}: {}", String::from_utf8_lossy(&output.stderr));
        let proposals = stub.join().unwrap();
        let trace = std::fs::read_to_string(trace_dir.join("worker-trace.jsonl")).unwrap();
        let rows = trace.lines().map(|row| Json::parse(row).unwrap())
            .filter(|row| row.str_field("kind") == Ok("TYPED_EVENT")).collect::<Vec<_>>();
        (proposals, rows)
    };
    let mut duplicate = trades.last().unwrap().clone();
    duplicate.source_generation = 2;
    trades.push(ticks[0].clone());
    let (proposals, mut paper) = run_paper("before", 0, trades);
    let (_, after) = run_paper("after", proposals.len() as u64, vec![duplicate, ticks[1].clone(), ticks[2].clone()]);
    assert!(after.iter().any(|row| row.int_field("events_applied") == Ok(0)), "cross-generation duplicate must be dropped");
    paper.extend(after);
    let numerics = |row: &Json| row.get("values").unwrap().as_array().unwrap().iter().map(|v|
        Cash::parse(v.get("value").unwrap().str_field("numeric").unwrap()).unwrap().raw()).collect::<Vec<_>>();
    for (t, expected) in [(10, [10_000, 5, 1_500]), (11, [8_000, 4, 1_500]), (20, [0, 0, 0])] {
        let replay_row = replay.component_trace.iter().find(|row| row.int_field("logical_ns") == Ok(t * SECOND)).unwrap();
        let paper_row = paper.iter().find(|row| row.int_field("logical_ns") == Ok(t * SECOND)).unwrap();
        let expected = expected.map(|n| i128::from(n) * myrmeon_core::fixed::SCALE);
        assert_eq!(numerics(replay_row), expected);
        assert_eq!(numerics(paper_row), expected);
    }
}

#[test]
fn real_worker_runs_component_plan_restores_state_and_writes_call_counts() {
    let dir = work_dir("worker");
    let token = "mc-worker-e2e-token".to_string();
    let boot = "mc-boot-namespace".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let state_path = dir.join("worker-state.bin");
    let config = component_worker_config(&dir, &addr, &boot, &token, &state_path,
        "ema.standard", myrmeon_core::json::Json::object().set("period", myrmeon_core::json::Json::int(3)), "100.5");

    // First process: warm up EMA over 3 observations then buy on 4/5; one duplicate cut
    // re-delivered by the controlled service must not resample or re-intend.
    let cuts = vec![
        cut_frame(1, "100"),
        cut_frame(2, "102"),
        cut_frame(3, "104"),
        cut_frame(3, "104"), // duplicated occurrence (same apply_sequence)
        cut_frame(4, "106"),
        cut_frame(5, "108"),
    ];
    let stub = service_stub(listener, token.clone(), boot.clone(), 0, cuts);
    let output = run_worker(&config);
    assert!(
        output.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len(), 5, "one proposal per triggered cut, duplicate skipped");

    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(report.str_field("engine").unwrap(), "component-plan");
    assert_eq!(report.int_field("proposals").unwrap(), 5);
    // The re-delivered duplicate cut produces an explicit no-decision step (no proposal).
    assert_eq!(report.int_field("skipped_no_decision").unwrap(), 1);
    assert_eq!(
        report
            .get("component_calls")
            .and_then(|calls| calls.get("ema"))
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(5),
        "EMA called once per unique observation, duplicate occurrence zero calls"
    );
    assert_eq!(report.int_field("updates").unwrap(), 5);
    assert!(state_path.exists(), "background writer persisted plan state");
    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evidence")
        .join("mc")
        .join("worker-e2e");
    std::fs::create_dir_all(&evidence).unwrap();
    let _ = std::fs::copy(
        dir.join("worker-report.json"),
        evidence.join("worker-report-run1.json"),
    );

    // Restart (kill/restore): a second real worker process restores the snapshot and
    // continues the same trajectory; only the two new occurrences update the component.
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = component_worker_config(&dir, &addr, &boot, &token, &state_path,
        "ema.standard", myrmeon_core::json::Json::object().set("period", myrmeon_core::json::Json::int(3)), "100.5");
    let cuts = vec![cut_frame(6, "110"), cut_frame(7, "112")];
    // The restarted service announces the Core accepted decision cursor (5 receipts in the
    // first run), which the worker binds its EQUIVALENT_RESTORE to.
    let stub = service_stub(listener, token, boot, 5, cuts);
    let output = run_worker(&config);
    assert!(
        output.status.success(),
        "restored worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len(), 2);
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(
        report.int_field("updates").unwrap(),
        7,
        "restored warmup counters continue (5 restored + 2 new)"
    );
    assert_eq!(
        report
            .get("component_calls")
            .and_then(|calls| calls.get("ema"))
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(2)
    );
    let log = std::fs::read_to_string(dir.join("worker-decisions.jsonl")).unwrap_or_default();
    assert!(
        log.lines().count() >= 2,
        "receipts are logged through the background writer"
    );
    let ready = read_json(&dir.join("worker-ready.json"));
    assert_eq!(ready.str_field("status").unwrap(), "READY");
    // Evidence capture: keep the real process report/state/log next to the repo evidence.
    for (source, target) in [
        (dir.join("worker-report.json"), "worker-report-restored.json"),
        (dir.join("worker-decisions.jsonl"), "worker-decisions.jsonl"),
        (state_path.clone(), "worker-state.bin"),
    ] {
        if source.exists() {
            let _ = std::fs::copy(&source, evidence.join(target));
        }
    }
}

#[test]
fn legacy_worker_config_still_works_with_the_new_worker() {
    // Backward compatibility for the service-integration e2e: the historical
    // program + fast_period/slow_period configuration must still run the legacy engine.
    let dir = work_dir("worker-legacy");
    let token = "mc-worker-legacy-token".to_string();
    let boot = "mc-boot-legacy".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let value = myrmeon_core::json::Json::object()
        .set("service_addr", myrmeon_core::json::Json::str(&addr))
        .set("token", myrmeon_core::json::Json::str(&token))
        .set(
            "boot_file",
            myrmeon_core::json::Json::str(dir.join("boot.txt").display().to_string()),
        )
        .set("strategy_id", myrmeon_core::json::Json::str("legacy-ema"))
        .set("venue", myrmeon_core::json::Json::str("sim"))
        .set("instrument", myrmeon_core::json::Json::str(INSTRUMENT))
        .set("mode", myrmeon_core::json::Json::str("PAPER"))
        .set("logical_run", myrmeon_core::json::Json::str("legacy-run"))
        .set("fast_period", myrmeon_core::json::Json::int(3))
        .set("slow_period", myrmeon_core::json::Json::int(8))
        .set(
            "program",
            program(vec![
                buy_rule(
                    "legacy-cross-up",
                    compare(
                        myrmeon_core::json::Json::object()
                            .set("kind", myrmeon_core::json::Json::str("EMA_FAST")),
                        "GT",
                        myrmeon_core::json::Json::object()
                            .set("kind", myrmeon_core::json::Json::str("EMA_SLOW")),
                    ),
                ),
            ])
            .to_json(),
        )
        .set(
            "state_path",
            myrmeon_core::json::Json::str(dir.join("legacy-state.bin").display().to_string()),
        )
        .set(
            "log_path",
            myrmeon_core::json::Json::str(dir.join("legacy-decisions.jsonl").display().to_string()),
        )
        .set(
            "ready_file",
            myrmeon_core::json::Json::str(dir.join("legacy-ready.json").display().to_string()),
        );
    let config_path = dir.join("worker.json");
    write_json(&config_path, &value);
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).unwrap();

    let mut cuts = Vec::new();
    for sequence in 1..=4u64 {
        let market_cut = cut(
            sequence as i64 * 1_000_000_000,
            "100",
            "101",
            Some("100"),
            sequence,
        )
        .with_venue("sim");
        cuts.push(myrmeon_runtime::protocol::market_cut(&market_cut, None));
    }
    let stub = service_stub(listener, token, boot, 0, cuts);
    let output = run_worker(&config_path);
    assert!(
        output.status.success(),
        "legacy worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len(), 4, "legacy engine proposes on every cut as before");
}

trait CutVenue {
    fn with_venue(self, venue: &str) -> Self;
}

impl CutVenue for myrmeon_core::event::MarketCut {
    fn with_venue(mut self, venue: &str) -> Self {
        self.venue = myrmeon_core::ids::VenueId::new(venue).unwrap();
        self.cut_ref.scope = myrmeon_core::ids::ScopeId::new(format!(
            "{}-{}",
            venue,
            self.instrument.as_str()
        ))
        .unwrap();
        self
    }
}

// =======================================================================================
// Task-9 additions: typed relay dispatch, expired-opportunity independence, burst
// retention + MYRMEON_TRACE_DIR, and strategy private-state restore outcomes.
// =======================================================================================

fn json_str(value: &str) -> myrmeon_core::json::Json {
    myrmeon_core::json::Json::str(value)
}

fn worker_install_reply(
    accepted_cursor: u64,
    capabilities: Vec<myrmeon_core::json::Json>,
) -> myrmeon_core::json::Json {
    let mut reply = myrmeon_core::json::Json::object()
        .set("type", json_str(myrmeon_runtime::protocol::WORKER_INSTALLED))
        .set("first_start_proven", myrmeon_core::json::Json::Bool(accepted_cursor == 0))
        .set("auth_generation", myrmeon_core::json::Json::int(1))
        .set(
            "accepted_cursor",
            myrmeon_core::json::Json::int(accepted_cursor as i64),
        )
        .set("economic_revision", myrmeon_core::json::Json::int(0))
        .set("gateway_stopped", myrmeon_core::json::Json::Bool(false));
    if !capabilities.is_empty() {
        reply = reply.set(
            "market_capability",
            myrmeon_core::json::Json::array(capabilities),
        );
    }
    reply
}

/// Scripted service stub used by the typed-dispatch/expiry/burst tests. It hands out
/// receipts (accepted or explicitly rejected) and records every proposal the real worker
/// sends.
struct ScriptedStub {
    accepted_cursor: u64,
    capabilities: Vec<myrmeon_core::json::Json>,
    frames: Vec<myrmeon_core::json::Json>,
    rejection_codes: Vec<String>,
    chunk: usize,
}

fn scripted_stub(
    listener: TcpListener,
    token: String,
    boot: String,
    plan: ScriptedStub,
) -> thread::JoinHandle<Vec<myrmeon_core::json::Json>> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("worker connect");
        set_timeouts(&stream, 60_000, 60_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("worker handshake");
        write_frame(
            &mut stream,
            &myrmeon_core::json::Json::object().set("type", json_str("WELCOME")),
        )
        .unwrap();
        let install = read_frame(&mut stream).expect("install");
        assert_eq!(
            install.str_field("type").unwrap(),
            myrmeon_runtime::protocol::WORKER_INSTALL
        );
        write_frame(
            &mut stream,
            &worker_install_reply(plan.accepted_cursor, plan.capabilities.clone()),
        )
        .unwrap();
        let mut proposals = Vec::new();
        let mut cursor = plan.accepted_cursor;
        let reply = |stream: &mut std::net::TcpStream,
                         proposals: &mut Vec<myrmeon_core::json::Json>,
                         cursor: &mut u64,
                         proposal: myrmeon_core::json::Json| {
            let parsed = myrmeon_runtime::protocol::proposal_from(&proposal).expect("proposal");
            *cursor += 1;
            let disposition = if plan.rejection_codes.is_empty() {
                myrmeon_core::event::Disposition::Accepted
            } else {
                let index = proposals.len() % plan.rejection_codes.len();
                myrmeon_core::event::Disposition::Rejected {
                    code: plan.rejection_codes[index].clone(),
                }
            };
            let receipt = myrmeon_core::event::DecisionReceipt {
                decision_key: parsed.decision_key.as_string(),
                disposition,
                accepted_cursor: *cursor,
                economic_revision: 1,
                order_refs: Vec::new(),
            };
            write_frame(stream, &myrmeon_runtime::protocol::receipt_message(&receipt))
                .expect("receipt");
            proposals.push(proposal);
        };
        let mut index = 0usize;
        while index < plan.frames.len() {
            let end = (index + plan.chunk.max(1)).min(plan.frames.len());
            for frame in &plan.frames[index..end] {
                write_frame(&mut stream, frame).expect("publish frame");
            }
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(25)));
            let mut idle = 0;
            while idle < 3 {
                match read_frame(&mut stream) {
                    Ok(proposal) => {
                        reply(&mut stream, &mut proposals, &mut cursor, proposal);
                        idle = 0;
                    }
                    Err(_) => idle += 1,
                }
            }
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(5_000)));
            index = end;
        }
        // Final drain so a real worker never blocks on its last proposals.
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
        while let Ok(proposal) = read_frame(&mut stream) {
            reply(&mut stream, &mut proposals, &mut cursor, proposal);
        }
        proposals
    })
}

/// Stub for fail-closed worker starts: handshake + install reply only, then wait for the
/// worker process to close the connection.
fn install_only_stub(
    listener: TcpListener,
    token: String,
    boot: String,
    accepted_cursor: u64,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("worker connect");
        set_timeouts(&stream, 20_000, 20_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("worker handshake");
        write_frame(
            &mut stream,
            &myrmeon_core::json::Json::object().set("type", json_str("WELCOME")),
        )
        .unwrap();
        let _install = read_frame(&mut stream).expect("install");
        write_frame(&mut stream, &worker_install_reply(accepted_cursor, Vec::new())).unwrap();
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(2_000)));
        while read_frame(&mut stream).is_ok() {}
    })
}

fn write_config_value(dir: &Path, value: &myrmeon_core::json::Json, boot: &str) -> PathBuf {
    let config_path = dir.join("worker.json");
    std::fs::write(&config_path, value.canonical_string()).expect("write worker config");
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).expect("write boot file");
    config_path
}

fn base_worker_config(
    dir: &Path,
    addr: &str,
    _boot: &str,
    token: &str,
    state_path: &Path,
) -> myrmeon_core::json::Json {
    myrmeon_core::json::Json::object()
        .set("service_addr", json_str(addr))
        .set("token", json_str(token))
        .set(
            "boot_file",
            json_str(&dir.join("boot.txt").display().to_string()),
        )
        .set("strategy_id", json_str("mc-worker"))
        .set("venue", json_str(SPOT))
        .set("instrument", json_str(INSTRUMENT))
        .set("mode", json_str("PAPER"))
        .set("logical_run", json_str("mc-e2e-run"))
        .set("product", json_str("SPOT"))
        .set(
            "state_path",
            json_str(&state_path.display().to_string()),
        )
        .set(
            "log_path",
            json_str(&dir.join("worker-decisions.jsonl").display().to_string()),
        )
        .set(
            "ready_file",
            json_str(&dir.join("worker-ready.json").display().to_string()),
        )
        .set(
            "report_path",
            json_str(&dir.join("worker-report.json").display().to_string()),
        )
}

/// Spot execution strategy whose only market input is authorized Perp funding through the
/// typed relay path (MC-05: market data authorization is not execution authority).
fn funding_worker_config(
    dir: &Path,
    addr: &str,
    boot: &str,
    token: &str,
    state_path: &Path,
    reinitialize: Option<(&str, &str)>,
    require_restore: bool,
) -> PathBuf {
    // Execution-priced Spot strategy: its declared inputs are the Spot book (execution
    // subject) and authorized Perp funding (independent decision input, MC-05).
    let mut spot = spot_book(0);
    // The compact cut in this controlled test provides one level per side; the declared
    // full depth is exactly what the feed provides.
    spot.required_depth = 1;
    let funding = perp_funding(0);
    let calc_plan = myrmeon_core::component::CalculationPlan::empty();
    let registry = myrmeon_core::strategy::builtins::registry().unwrap();
    let manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        "mc-worker",
        "1.0.0",
        calc_plan.clone(),
        vec![spot.clone(), funding.clone()],
        vec![myrmeon_core::market::ChannelKind::PerpFunding],
        myrmeon_core::ids::Product::Spot,
        vec!["READ_MARKET".into(), "SPOT_IOC".into()],
        &registry,
    )
    .unwrap();
    let rules = program(vec![
        buy_rule(
            "funding-above",
            compare(
                raw_operand("perp-funding", "funding_rate"),
                "GT",
                constant("0.00005000"),
            ),
        ),
        no_order_rule(
            "no-order",
            myrmeon_core::json::Json::object().set(
                "kind",
                myrmeon_core::json::Json::str("ALWAYS"),
            ),
        ),
    ]);
    let mut value = base_worker_config(dir, addr, boot, token, state_path)
        .set("engine", json_str("component-plan"))
        .set("manifest", manifest.to_json())
        .set("program", rules.to_json())
        .set(
            "source_bindings",
            myrmeon_core::json::Json::array(vec![spot.to_json(), funding.to_json()]),
        )
        .set(
            "decision_triggers",
            myrmeon_core::json::Json::array(vec![json_str("PERP_FUNDING")]),
        )
        .set("component_plan", calc_plan.to_json());
    if let Some((approval_ref, reason)) = reinitialize {
        value = value.set(
            "reinitialize",
            myrmeon_core::json::Json::object()
                .set("approval_ref", json_str(approval_ref))
                .set("reason", json_str(reason)),
        );
    }
    if require_restore {
        value = value.set("require_restore", myrmeon_core::json::Json::Bool(true));
    }
    write_config_value(dir, &value, boot)
}

/// EMA-over-observation component worker with configurable restore policy.
#[allow(clippy::too_many_arguments)]
fn ema_worker_config(
    dir: &Path,
    addr: &str,
    boot: &str,
    token: &str,
    state_path: &Path,
    reinitialize: Option<(&str, &str)>,
    require_restore: bool,
) -> PathBuf {
    let plan = plan(
        vec![instance(
            "ema",
            "ema.standard",
            myrmeon_core::json::Json::object().set("period", myrmeon_core::json::Json::int(3)),
            vec![("in".into(), "spot-obs", "close")],
        )],
        vec![],
    );
    let observation_binding = binding(
        "spot-obs",
        SPOT,
        myrmeon_core::ids::Product::Spot,
        myrmeon_core::market::ChannelKind::Observation,
        &["close"],
        0,
        "data:spot:read",
    );
    let registry = myrmeon_core::strategy::builtins::registry().unwrap();
    let manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        "mc-worker",
        "1.0.0",
        plan.clone(),
        vec![observation_binding.clone()],
        vec![myrmeon_core::market::ChannelKind::Observation],
        myrmeon_core::ids::Product::Spot,
        vec!["READ_MARKET".into(), "SPOT_IOC".into()],
        &registry,
    )
    .unwrap();
    let rules = program(vec![
        buy_rule(
            "ema-above",
            compare(component_operand("ema"), "GT", constant("100.5")),
        ),
        no_order_rule(
            "ema-warmup",
            myrmeon_core::json::Json::object().set(
                "kind",
                myrmeon_core::json::Json::str("ALWAYS"),
            ),
        ),
    ]);
    let mut value = base_worker_config(dir, addr, boot, token, state_path)
        .set("engine", json_str("component-plan"))
        .set("manifest", manifest.to_json())
        .set("program", rules.to_json())
        .set(
            "source_bindings",
            myrmeon_core::json::Json::array(vec![observation_binding.to_json()]),
        )
        .set(
            "decision_triggers",
            myrmeon_core::json::Json::array(vec![json_str("OBSERVATION")]),
        )
        .set("component_plan", plan.to_json());
    if let Some((approval_ref, reason)) = reinitialize {
        value = value.set(
            "reinitialize",
            myrmeon_core::json::Json::object()
                .set("approval_ref", json_str(approval_ref))
                .set("reason", json_str(reason)),
        );
    }
    if require_restore {
        value = value.set("require_restore", myrmeon_core::json::Json::Bool(true));
    }
    write_config_value(dir, &value, boot)
}

/// The two feeds the Spot strategy consumes: its execution-subject Spot book and authorized
/// Perp funding data.
fn market_capabilities() -> Vec<myrmeon_core::json::Json> {
    let mut spot = spot_book(0);
    spot.required_depth = 1;
    let funding = perp_funding(0);
    let qualification = myrmeon_core::json::Json::object()
        .set("status", json_str("FIXTURE_DETERMINISTIC"))
        .set(
            "live_public_qualified",
            myrmeon_core::json::Json::Bool(false),
        );
    let spot_capability = myrmeon_core::market::AdapterCapability {
        venue: myrmeon_core::ids::VenueId::new(SPOT).unwrap(),
        product: myrmeon_core::ids::Product::Spot,
        channels: vec![
            myrmeon_core::market::ChannelKind::BookSnapshot,
            myrmeon_core::market::ChannelKind::BookDelta,
        ],
        max_depth: 5,
        supports_history: true,
        schema_version: spot.schema_version.clone(),
    };
    let perp_capability = myrmeon_core::market::AdapterCapability {
        venue: myrmeon_core::ids::VenueId::new(PERP).unwrap(),
        product: myrmeon_core::ids::Product::Perpetual,
        channels: vec![
            myrmeon_core::market::ChannelKind::BookSnapshot,
            myrmeon_core::market::ChannelKind::Trade,
            myrmeon_core::market::ChannelKind::PerpFunding,
        ],
        max_depth: 5,
        supports_history: true,
        schema_version: funding.schema_version.clone(),
    };
    vec![
        myrmeon_runtime::protocol::reader_capability(
            "binance-spot:fixture",
            &spot_capability,
            &[spot],
            &qualification,
        ),
        myrmeon_runtime::protocol::reader_capability(
            "binance-usdm-perp:fixture",
            &perp_capability,
            &[funding],
            &qualification,
        ),
    ]
}

/// A pinned Spot book cut with the account view, carrying the exact boundary the typed
/// Perp funding frames are evaluated against.
fn spot_cut_frame(sequence: u64, last_price: &str, revision: u64) -> myrmeon_core::json::Json {
    let market_cut = cut(
        sequence as i64 * 1_000_000_000,
        "100",
        "101",
        Some(last_price),
        sequence,
    );
    myrmeon_runtime::protocol::market_cut(&market_cut, Some(account_json(revision)))
}

fn funding_boundary() -> myrmeon_core::event::ExactCutRef {
    myrmeon_core::event::ExactCutRef {
        scope: myrmeon_core::ids::ScopeId::new(format!("{PERP}-{INSTRUMENT}")).unwrap(),
        source_generation: 1,
        apply_sequence: 1,
        source_identity: "perp-book:1".into(),
        schedule_digest: myrmeon_core::ids::Digest::of(b"mc-schedule"),
        rules_version: "rules/1".into(),
        occurred_at_ns: Some(1_000_000_000),
        received_at_ns: 1_000_000_000,
        available_at_ns: 1_000_000_000,
        logical_time: myrmeon_core::time::LogicalTime::new(timeline(), 1_000_000_000),
        original_deadline_ns: 6_000_000_000,
    }
}

fn account_json(revision: u64) -> myrmeon_core::json::Json {
    myrmeon_runtime::protocol::account_view(
        myrmeon_core::fixed::Cash::parse("10000").unwrap(),
        myrmeon_core::fixed::Cash::ZERO,
        myrmeon_core::fixed::Cash::ZERO,
        revision,
        1,
    )
}

fn typed_funding_frame(
    sequence: u64,
    at_ns: i64,
    rate: &str,
) -> myrmeon_core::json::Json {
    let funding = perp_funding(0);
    let event = funding_event(funding, sequence, at_ns, at_ns, rate);
    myrmeon_runtime::protocol::market_event(
        &[event],
        Some(&funding_boundary()),
        Some(account_json(sequence)),
    ).set("execution_product", myrmeon_core::json::Json::str("SPOT"))
     .set("execution_book", cut(1_000_000_000, "99", "101", Some("100.5"), 1).to_json())
}

#[test]
fn spot_strategy_consumes_perp_funding_through_the_typed_relay() {
    let dir = work_dir("worker-funding");
    let token = "mc-funding-token".to_string();
    let boot = "mc-funding-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = funding_worker_config(
        &dir,
        &addr,
        &boot,
        &token,
        &dir.join("worker-state.bin"),
        None,
        false,
    );
    let stub = scripted_stub(
        listener,
        token,
        boot,
        ScriptedStub {
            accepted_cursor: 0,
            capabilities: market_capabilities(),
            // The Spot book cut supplies the execution price boundary; the first funding
            // update is below the declared threshold, the second one crosses it.
            frames: vec![
                spot_cut_frame(1, "100.5", 0),
                typed_funding_frame(1, 1_000_000_000, "0.00004000"),
                typed_funding_frame(2, 2_000_000_000, "0.00006000"),
            ],
            rejection_codes: Vec::new(),
            chunk: 1,
        },
    );
    let output = run_worker(&config);
    assert!(
        output.status.success(),
        "funding worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(
        proposals.len(),
        2,
        "both typed Perp funding steps trigger the declared decision channel"
    );
    let intent = proposals
        .iter()
        .map(|frame| myrmeon_runtime::protocol::proposal_from(frame).unwrap())
        .find(|proposal| {
            proposal
                .actions
                .iter()
                .any(|action| matches!(action, myrmeon_core::event::Action::PlaceIoc { .. }))
        })
        .expect("a Spot intent when funding crossed the threshold");
    assert_eq!(
        intent.trigger_key.channel.as_str(),
        "PERP_FUNDING",
        "the decision trigger is the typed Perp funding channel"
    );
    assert_eq!(
        intent.cut_ref.scope.as_str(),
        format!("{PERP}-{INSTRUMENT}"),
        "decision identity retains the Perp trigger boundary"
    );
    assert_eq!(intent.dependencies,vec![myrmeon_runtime::protocol::execution_price_ref(
        &cut(1_000_000_000,"99","101",Some("100.5"),1),myrmeon_core::ids::Product::Spot)]);
    let action = intent
        .actions
        .iter()
        .find(|action| matches!(action, myrmeon_core::event::Action::PlaceIoc { .. }))
        .unwrap();
    match action {
        myrmeon_core::event::Action::PlaceIoc { product, venue, .. } => {
            assert_eq!(*product, myrmeon_core::ids::Product::Spot);
            assert_eq!(venue.as_str(), SPOT);
            assert_ne!(
                venue.as_str(),
                PERP,
                "Perp data authorization never becomes Perp execution authority"
            );
        }
        other => panic!("unexpected action {other:?}"),
    }
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(report.int_field("typed_steps").unwrap(), 2);
    assert_eq!(
        report.int_field("events_applied").unwrap(),
        3,
        "the Spot book cut plus both typed Perp funding facts were applied"
    );
    assert_eq!(report.int_field("proposals").unwrap(), 2);
    assert_eq!(report.int_field("receipts").unwrap(), 2);
    assert_eq!(
        report
            .get("capability")
            .and_then(|c| c.get("validated"))
            .and_then(myrmeon_core::json::Json::as_bool),
        Some(true),
        "declared Perp funding binding validated against the announced feed"
    );
}

#[test]
fn expired_opportunity_receipts_never_skip_independent_component_computation() {
    let dir = work_dir("worker-expired");
    let token = "mc-expired-token".to_string();
    let boot = "mc-expired-boot".to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = ema_worker_config(
        &dir,
        &addr,
        &boot,
        &token,
        &dir.join("worker-state.bin"),
        None,
        false,
    );
    // Every proposal is rejected at the send boundary (expired deadline / funds unavailable
    // / rate limited). Component computation must continue regardless.
    let rejection_codes = vec![
        "DEADLINE_EXPIRED".to_string(),
        "INSUFFICIENT_FUNDS".to_string(),
        "RATE_LIMITED".to_string(),
        "JOURNAL_BACKPRESSURE".to_string(),
    ];
    let frames: Vec<myrmeon_core::json::Json> = (1..=20u64)
        .map(|sequence| cut_frame(sequence, &format!("{}", 100 + sequence)))
        .collect();
    let stub = scripted_stub(
        listener,
        token,
        boot,
        ScriptedStub {
            accepted_cursor: 0,
            capabilities: Vec::new(),
            frames,
            rejection_codes,
            chunk: 1,
        },
    );
    let output = run_worker(&config);
    assert!(
        output.status.success(),
        "expired-opportunity worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len(), 20, "every trigger still produced an intent");
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(report.int_field("cut_steps").unwrap(), 20);
    assert_eq!(
        report.int_field("updates").unwrap(),
        20,
        "independent component updates are never skipped by send-boundary rejections"
    );
    assert_eq!(
        report
            .get("component_calls")
            .and_then(|calls| calls.get("ema"))
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(20),
        "the declared component ran on every visible event"
    );
    assert_eq!(report.int_field("receipts").unwrap(), 20);
    assert!(
        report
            .get("receipt_dispositions")
            .and_then(myrmeon_core::json::Json::as_object)
            .map(|map| map.values().any(|count| count.as_i64().unwrap_or(0) == 20))
            .unwrap_or(false),
        "all send-boundary rejections are observed and counted: {:?}",
        report.get("receipt_dispositions")
    );
    assert_eq!(report.int_field("engine_errors").unwrap(), 0);
}

#[test]
fn worker_retains_a_market_burst_then_catches_up_and_traces_every_step() {
    let dir = work_dir("worker-burst");
    let token = "mc-burst-token".to_string();
    let boot = "mc-burst-boot".to_string();
    let trace_dir = dir.join("trace");
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = ema_worker_config(
        &dir,
        &addr,
        &boot,
        &token,
        &dir.join("worker-state.bin"),
        None,
        false,
    );
    let total = 120u64;
    let frames: Vec<myrmeon_core::json::Json> = (1..=total)
        .map(|sequence| cut_frame(sequence, &format!("{}", 100 + sequence)))
        .collect();
    let stub = scripted_stub(
        listener,
        token,
        boot,
        ScriptedStub {
            accepted_cursor: 0,
            capabilities: Vec::new(),
            frames,
            rejection_codes: Vec::new(),
            // A burst larger than one read/write round: the worker's independent consumer
            // FIFO must retain every frame while component steps catch up.
            chunk: 30,
        },
    );
    let output = Command::new(bin())
        .arg("--config")
        .arg(&config)
        .env("MYRMEON_TRACE_DIR", &trace_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run worker binary with trace");
    assert!(
        output.status.success(),
        "burst worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len() as u64, total);
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(report.int_field("cut_steps").unwrap(), total as i64);
    assert_eq!(report.int_field("updates").unwrap(), total as i64);
    assert!(
        report
            .get("input_queue")
            .and_then(|queue| queue.get("peak"))
            .and_then(myrmeon_core::json::Json::as_i64)
            .unwrap_or(0)
            > 1,
        "observable consumer queue retained a burst instead of serialising reads"
    );
    assert!(
        report
            .get("input_queue")
            .and_then(|queue| queue.get("received_total"))
            .and_then(myrmeon_core::json::Json::as_i64)
            .unwrap_or(0)
            >= total as i64,
        "all burst frames entered the unbounded FIFO"
    );
    assert_eq!(
        report
            .get("input_queue")
            .and_then(|queue| queue.get("queued"))
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(0),
        "the consumer caught up after the burst (every frame was processed)"
    );
    // MYRMEON_TRACE_DIR hook: one EVENT line per MARKET_CUT, INTENT for each intent, RECEIPT for
    // each decision; the trace is complete (zero drops).
    let trace_text =
        std::fs::read_to_string(trace_dir.join("worker-trace.jsonl")).expect("worker trace");
    let mut events = 0;
    let mut intents = 0;
    let mut receipts = 0;
    for line in trace_text.lines().filter(|line| !line.trim().is_empty()) {
        let record = myrmeon_core::json::Json::parse(line).expect("trace json");
        match record.str_field("kind").unwrap_or("") {
            "EVENT" => {
                events += 1;
                assert_eq!(
                    record.int_field("ordinal").unwrap(),
                    events,
                    "MARKET_CUT ordinal is contiguous"
                );
                assert!(
                    record
                        .get("values")
                        .and_then(myrmeon_core::json::Json::as_array)
                        .is_some(),
                    "trace records component values"
                );
            }
            "INTENT" => intents += 1,
            "RECEIPT" => receipts += 1,
            _ => {}
        }
    }
    assert_eq!(events, total as i64, "one EVENT per MARKET_CUT");
    assert_eq!(intents, total as i64, "one INTENT per computed action draft");
    assert_eq!(receipts, total as i64, "one RECEIPT per decision receipt");
    let trace = report.get("trace").expect("trace report");
    assert_eq!(trace.int_field("dropped").unwrap(), 0, "trace was not truncated");
    assert!(trace.int_field("written").unwrap() >= total as i64);
}

#[test]
fn unrecoverable_private_state_blocks_the_worker_fail_closed() {
    let dir = work_dir("worker-unrecoverable");
    let token = "mc-unrecoverable-token".to_string();
    let boot = "mc-unrecoverable-boot".to_string();
    let state_path = dir.join("worker-state.bin");
    // A corrupt/foreign private state cannot be silently replaced by cursor 0.
    std::fs::write(&state_path, b"{not a valid private state}").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = ema_worker_config(dir.as_path(), &addr, &boot, &token, &state_path, None, false);
    let stub = install_only_stub(listener, token, boot, 0);
    let output = run_worker(&config);
    stub.join().unwrap();
    assert!(
        !output.status.success(),
        "an UNRECOVERABLE private state must stop the worker"
    );
    let ready = read_json(&dir.join("worker-ready.json"));
    assert_eq!(ready.str_field("status").unwrap(), "BLOCKED");
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(
        report
            .get("restore")
            .and_then(|restore| restore.get("outcome"))
            .and_then(myrmeon_core::json::Json::as_str),
        Some("UNRECOVERABLE"),
        "named restore outcome is published"
    );
    assert!(
        report
            .get("restore")
            .and_then(|restore| restore.get("required_approval_ref"))
            .and_then(myrmeon_core::json::Json::as_str)
            .is_some(),
        "the required approval reference is explicit"
    );
}

#[test]
fn approved_reinitialization_restores_at_the_core_cursor_not_zero() {
    let dir = work_dir("worker-approved-reinit");
    let token = "mc-reinit-token".to_string();
    let boot = "mc-reinit-boot".to_string();
    let state_path = dir.join("worker-state.bin");
    std::fs::write(&state_path, b"{corrupt state from an old artifact}").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().unwrap().to_string();
    let config = ema_worker_config(
        dir.as_path(),
        &addr,
        &boot,
        &token,
        &state_path,
        Some(("approval-ref-42", "operator approved artifact migration")),
        false,
    );
    let stub = scripted_stub(
        listener,
        token,
        boot,
        ScriptedStub {
            accepted_cursor: 17,
            capabilities: Vec::new(),
            frames: vec![cut_frame(1, "101")],
            rejection_codes: Vec::new(),
            chunk: 1,
        },
    );
    let output = run_worker(&config);
    assert!(
        output.status.success(),
        "approved reinitialization worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    stub.join().unwrap();
    let ready = read_json(&dir.join("worker-ready.json"));
    assert_eq!(ready.str_field("status").unwrap(), "READY");
    assert_eq!(
        ready
            .get("restore")
            .and_then(|restore| restore.get("outcome"))
            .and_then(myrmeon_core::json::Json::as_str),
        Some("APPROVED_REINITIALIZATION")
    );
    assert_eq!(
        ready
            .get("restore")
            .and_then(|restore| restore.get("approval_ref"))
            .and_then(myrmeon_core::json::Json::as_str),
        Some("approval-ref-42")
    );
    let report = read_json(&dir.join("worker-report.json"));
    assert_eq!(
        report
            .get("core_accepted_cursor")
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(17),
        "reinitialization targets the announced Core accepted cursor, never a silent 0"
    );
    assert_eq!(
        report
            .get("restore")
            .and_then(|restore| restore.get("cursor"))
            .and_then(myrmeon_core::json::Json::as_i64),
        Some(17)
    );
}#[test]
fn online_direction_in_native_worker_trains_then_trades_without_reinstall() {
    let dir = work_dir("online-direction");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let token = "online-local";
    let boot = "online-session";
    let config = component_worker_config(&dir, &addr, boot, token, &dir.join("state.bin"),
        "online.direction_probability", myrmeon_core::json::Json::object(), "0.6");
    let prices = ["100", "101", "103", "102", "101", "100"];
    let cuts = prices.iter().enumerate().map(|(i, p)| spot_cut_frame(i as u64 + 1, p, i as u64 + 1)).collect();
    let service = service_stub(listener, token.into(), boot.into(), 0, cuts);
    let output = run_worker(&config);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let proposals = service.join().unwrap();
    assert_eq!(proposals.len(), prices.len());
    for (index, wire) in proposals.iter().enumerate() {
        let proposal = myrmeon_runtime::protocol::proposal_from(wire).unwrap();
        let buys = proposal.actions.iter().filter(|a| matches!(a, myrmeon_core::event::Action::PlaceIoc { .. })).count();
        assert_eq!(buys, usize::from(index == 2));
    }
}

/// Apply the same ordered observations to an uninterrupted online learner and to a
/// Worker restored from the checkpoint immediately before its still-in-flight decision.
#[test]
fn online_learner_replays_an_accepted_input_once_before_its_next_intent() {
    use myrmeon_core::{event::{DecisionReceipt, Disposition}, json::Json};
    use myrmeon_runtime::protocol;
    use std::time::{Duration, Instant};
    let prices = ["100", "101", "103", "102", "101", "100"];
    let mut checkpoint = Vec::new();
    let mut original = Vec::new();
    let mut reference_intents = Vec::new();
    let mut expected_state = Json::Null;
    for recovering in [false, true] {
        let dir = work_dir(if recovering { "learner-recovered" } else { "learner-reference" });
        let state = dir.join("state");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = component_worker_config(&dir, &listener.local_addr().unwrap().to_string(),
            "learning-boot", "loopback-token", &state, "online.direction_probability", Json::object(), "0.6");
        if recovering { std::fs::write(&state, &checkpoint).unwrap(); }
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_myrmeon-strategy-worker"))
            .arg("--config").arg(&config).spawn().unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        set_timeouts(&peer, 5000, 5000).unwrap();
        handshake_server(&mut peer, "loopback-token", "learning-boot").unwrap();
        write_frame(&mut peer, &protocol::message("WELCOME")).unwrap();
        let install = read_frame(&mut peer).unwrap();
        if recovering { assert_eq!(install.get("resume_checkpoint").unwrap().int_field("input_cursor").unwrap(), 4); }
        let info = Json::object().set("first_start", Json::Bool(!recovering))
            .set("scope", Json::str("online-learning-fixture")).set("service_epoch", Json::int(1))
            .set("anchor_valid", Json::Bool(recovering)).set("same_epoch", Json::Bool(recovering))
            .set("receipts_complete", Json::Bool(true)).set("input_coverage", Json::Bool(recovering))
            .set("input_head", Json::int(if recovering { 6 } else { 0 }))
            .set("replay_frames", Json::int(if recovering { 2 } else { 0 }))
            .set("original_receipts", Json::array(if recovering { original.clone() } else { vec![] }));
        write_frame(&mut peer, &protocol::message(protocol::WORKER_INSTALLED)
            .set("auth_generation", Json::int(1)).set("accepted_cursor", Json::int(if recovering { 9 } else { 0 }))
            .set("worker_recovery", info)).unwrap();
        for (index, price) in prices.iter().enumerate().skip(if recovering { 2 } else { 0 }) {
            let n = index as u64 + 1;
            write_frame(&mut peer, &spot_cut_frame(n, price, n).set("worker_input_cursor", Json::int((2*n-1) as i64))).unwrap();
            let receipt = if recovering && index == 2 {
                DecisionReceipt::from_json(original[0].get("receipt").unwrap()).unwrap()
            } else {
                let proposal = protocol::proposal_from(&read_frame(&mut peer).unwrap()).unwrap();
                let receipt = DecisionReceipt { decision_key: proposal.decision_key.as_string(),
                    disposition: Disposition::Accepted, accepted_cursor: n*3, economic_revision: n, order_refs: vec![] };
                if recovering {
                    assert_eq!(proposal.payload_digest(), reference_intents[index], "next intent differs at sample {n}");
                } else {
                    reference_intents.push(proposal.payload_digest());
                    if index == 2 { original.push(Json::object().set("receipt", receipt.to_json())
                        .set("payload_digest", Json::str(proposal.payload_digest().hex()))); }
                }
                receipt
            };
            write_frame(&mut peer, &protocol::receipt_message(&receipt).set("worker_input_cursor", Json::int((2*n) as i64))).unwrap();
            if !recovering && index == 1 {
                let bound = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Ok(bytes) = std::fs::read(&state) {
                        if Json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap().int_field("accepted_cursor") == Ok(6) {
                            checkpoint = bytes;
                            break;
                        }
                    }
                    assert!(Instant::now() < bound, "async checkpoint did not arrive");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        drop(peer);
        assert!(child.wait().unwrap().success());
        let final_state = read_json(&state);
        if recovering {
            for key in ["state_bytes", "state_digest", "dedup", "resume", "quality", "source_cuts"] {
                assert_eq!(final_state.get(key), expected_state.get(key), "final {key}");
            }
        } else { expected_state = final_state; }
    }
}

#[cfg(feature = "candle")]
#[test]
fn real_worker_restores_candle_trainer_and_ignores_replayed_market_occurrences() {
    use myrmeon_core::json::Json;

    let dir = std::env::var_os("MYRMEON_CANDLE_TEST_EVIDENCE").map(PathBuf::from)
        .unwrap_or_else(|| work_dir("candle-worker-restore"));
    std::fs::create_dir_all(&dir).unwrap();
    let token = "candle-controlled-restore";
    let boot = "candle-restore-boot";
    let state = dir.join("candle-state.json");
    let uninterrupted = dir.join("uninterrupted-state.json");
    let params = Json::object()
        .set("optimizer", Json::str("adamw"))
        .set("horizon_events", Json::int(2))
        .set("batch_size", Json::int(2))
        .set("seed", Json::int(37));
    let run = |state: &Path, accepted: u64, sequences: &[u64], label: &str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let config = component_worker_config(
            &dir, &addr, boot, token, state, "online.candle", params.clone(), "-1",
        );
        let cuts = sequences.iter().map(|n| cut_frame(*n, &(100 + *n * 2).to_string())).collect();
        let stub = service_stub(listener, token.into(), boot.into(), accepted, cuts);
        let output = run_worker(&config);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let proposals = stub.join().unwrap();
        let report = read_json(&dir.join("worker-report.json"));
        write_json(&dir.join(format!("{label}-report.json")), &report);
        (proposals, report)
    };

    let (first, first_report) = run(&state, 0, &[1, 2, 3, 4, 5, 6], "first");
    assert_eq!(first.len(), 6);
    assert!(first_report.int_field("state_writes").unwrap() > 0);
    let first_model = first_report.get("component_diagnostics").unwrap().get("ema").unwrap();
    assert_eq!(first_model.int_field("model_version"), Ok(2));
    assert_eq!(first_model.int_field("pending_labels"), Ok(2));

    let (resumed, resumed_report) = run(&state, 6, &[5, 6, 7, 8], "restored");
    assert_eq!(resumed.len(), 2, "known market occurrences produced no new intent");
    assert_eq!(resumed_report.get("restore").unwrap().str_field("outcome"), Ok("EQUIVALENT_RESTORE"));
    assert_eq!(resumed_report.int_field("updates"), Ok(8));
    let restored_model = resumed_report.get("component_diagnostics").unwrap().get("ema").unwrap();
    assert_eq!(restored_model.int_field("visible_labels"), Ok(6));
    assert_eq!(restored_model.int_field("optimizer_step"), Ok(3));

    let (_, uninterrupted_report) = run(&uninterrupted, 0, &[1, 2, 3, 4, 5, 6, 7, 8], "uninterrupted");
    let uninterrupted_model = uninterrupted_report.get("component_diagnostics").unwrap().get("ema").unwrap();
    assert_eq!(restored_model.str_field("model_digest"), uninterrupted_model.str_field("model_digest"));
}

mod ordered_model_adoption {
    use super::*;
    use myrmeon_core::event::{Action, DecisionProposal, DecisionReceipt, Disposition};
    use myrmeon_core::ids::Digest;
    use myrmeon_core::json::Json;
    use myrmeon_runtime::protocol;
    use std::io::ErrorKind;
    use std::net::{Shutdown, TcpStream};
    use std::process::{Child, Output};
    use std::time::{Duration, Instant};

    const SCOPE: &str = "ordered-adoption-fixture";
    const BOOT: &str = "ordered-adoption-boot";
    const TOKEN: &str = "ordered-adoption-loopback";
    const READY: &str = "MANAGED_WORKER_READY";
    const COMMITTED: &str = "WORKER_CHECKPOINT_COMMITTED";

    struct Commit {
        ack: Json,
        bytes: Vec<u8>,
        header: Json,
    }

    // Real Worker binary over its regular managed framed IPC. The peer keeps the
    // exact market/control suffix and receipt set and numbers frames explicitly.
    struct WorkerPeer {
        child: Option<Child>,
        socket: TcpStream,
        dir: PathBuf,
        state: PathBuf,
        install: Json,
        session: i64,
        pid: u32,
        manifest_digest: Option<String>,
    }

    impl WorkerPeer {
        #[cfg(feature = "candle")]
        fn start(part: &str, checkpoint: Option<&[u8]>) -> Self {
            let params = Json::object()
                .set("training", Json::str("window"))
                .set("deterministic_worker_recovery", Json::Bool(true))
                .set("optimizer", Json::str("adamw"))
                .set("horizon_events", Json::int(1))
                .set("batch_size", Json::int(2))
                .set("window_size", Json::int(16))
                .set("train_every_events", Json::int(8))
                .set("seed", Json::int(37));
            Self::launch(part, checkpoint, "online.candle@2", params, "CANDLE_CPU_ASYNC_ADOPTION")
        }

        fn launch(part: &str, checkpoint: Option<&[u8]>, model: &str, params: Json, policy: &str) -> Self {
            let dir = work_dir(part);
            let state = dir.join("adoption-state");
            if let Some(bytes) = checkpoint {
                std::fs::write(&state, bytes).unwrap();
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = component_worker_config(
                &dir, &listener.local_addr().unwrap().to_string(), BOOT, TOKEN, &state,
                model, params, "-1",
            );
            let mut child = Command::new(bin())
                .arg("--config").arg(config)
                .env("MYRMEON_MANAGED_WORKER_TICKET", "ordered-adoption-test-ticket")
                .env("MYRMEON_TRACE_DIR", dir.join("trace"))
                .stderr(Stdio::piped())
                .spawn().unwrap();
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
                            let _ = child.kill();
                            let output = child.wait_with_output().unwrap();
                            panic!("Worker did not connect: {}", String::from_utf8_lossy(&output.stderr));
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("Worker listen: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            set_timeouts(&socket, 5000, 5000).unwrap();
            handshake_server(&mut socket, TOKEN, BOOT).unwrap();
            write_frame(&mut socket, &protocol::message("WELCOME")).unwrap();
            let install = read_frame(&mut socket).unwrap();
            assert_eq!(install.str_field("type"), Ok(protocol::WORKER_INSTALL));
            assert_eq!(install.str_field("paper_recovery_policy"), Ok(policy));
            Self { pid: child.id(), child: Some(child), socket, dir, state, install, session: 0, manifest_digest: None }
        }

        fn install_protocol(&mut self, session: i64, accepted: i64, head: i64, replay: &[Json], receipts: Vec<Json>, ordered: bool) {
            self.session = session;
            let recovering = self.install.get("resume_checkpoint") != Some(&Json::Null);
            let mut message = protocol::message(protocol::WORKER_INSTALLED)
                .set("auth_generation", Json::int(1))
                .set("session", Json::int(session))
                .set("program_digest", Json::str(Digest::ZERO.hex()))
                .set("accepted_cursor", Json::int(accepted))
                .set("checkpoint_watermark", Json::Bool(true))
                .set("durable_watermark_required", Json::Bool(true))
                .set("managed_ready_required", Json::Bool(true))
                .set("worker_recovery", Json::object()
                    .set("scope", Json::str(SCOPE))
                    .set("service_epoch", Json::int(1))
                    .set("first_start", Json::Bool(!recovering))
                    .set("anchor_valid", Json::Bool(recovering))
                    .set("same_epoch", Json::Bool(recovering))
                    .set("receipts_complete", Json::Bool(true))
                    .set("input_coverage", Json::Bool(recovering))
                    .set("input_head", Json::int(head))
                    .set("replay_frames", Json::int(replay.len() as i64))
                    .set("original_receipts", Json::array(receipts)));
            if ordered { message = message.set("model_adoption_protocol", Json::str("ORDERED_AD_V3")); }
            self.send(&message);
            for frame in replay {
                self.send(frame);
            }
        }

        fn send(&mut self, frame: &Json) {
            write_frame(&mut self.socket, frame).unwrap();
        }

        fn next(&mut self) -> Json {
            let frame = read_frame(&mut self.socket).unwrap_or_else(|error| {
                panic!("{}: Worker read: {error}", self.dir.display())
            });
            if frame.str_field("type") == Ok(READY) {
                self.manifest_digest = Some(frame.str_field("manifest_digest").unwrap().to_owned());
            }
            frame
        }

        fn proposal(&mut self) -> (Json, DecisionProposal) {
            loop {
                let frame = self.next();
                match frame.str_field("type").unwrap() {
                    COMMITTED => continue,
                    protocol::DECISION_PROPOSAL => {
                        let proposal = protocol::proposal_from(&frame).unwrap();
                        return (frame, proposal);
                    }
                    other => panic!("unexpected {other}: {}", frame.canonical_string()),
                }
            }
        }

        fn commit(&mut self, input_cursor: i64, field: &str) -> Commit {
            loop {
                let frame = self.next();
                assert_eq!(frame.str_field("type"), Ok(COMMITTED), "unexpected proposal before D");
                if frame.int_field("input_cursor") != Ok(input_cursor) || frame.get(field).is_none() {
                    continue;
                }
                let bytes = std::fs::read(&self.state).unwrap();
                assert_eq!(frame.int_field("file_size"), Ok(bytes.len() as i64));
                assert_eq!(frame.str_field("file_digest"), Ok(Digest::of(&bytes).hex().as_str()));
                let header = checkpoint_header(&bytes);
                assert_eq!(header.int_field("checkpoint_generation"), frame.int_field("checkpoint_generation"));
                assert_eq!(header.str_field("checkpoint_digest"), frame.str_field("payload_seal"));
                return Commit { ack: frame, bytes, header };
            }
        }

        // A managed Worker treats socket EOF as an input failure. Finish at
        // the actual receipt boundary and read back the sealed final image.
        fn finish(&mut self, cursor: i64, accepted: i64) -> Output {
            let digest = self.manifest_digest.clone().expect("Worker ready");
            self.send(&protocol::message("FINAL_INPUT_BOUNDARY")
                .set("scope", Json::str(SCOPE))
                .set("service_epoch", Json::int(1))
                .set("owner_session", Json::int(self.session))
                .set("auth_generation", Json::int(1))
                .set("manifest_digest", Json::str(&digest))
                .set("input_cursor", Json::int(cursor))
                .set("accepted_cursor", Json::int(accepted)));
            loop {
                let frame = self.next();
                if frame.str_field("type") == Ok(COMMITTED) {
                    assert_ne!(frame.bool_field("final_boundary"), Ok(true));
                    continue;
                }
                assert_eq!(frame.str_field("type"), Ok("FINAL_INPUT_BOUNDARY_ACK"), "{frame:?}");
                assert_eq!(frame.int_field("input_cursor"), Ok(cursor));
                assert_eq!(frame.int_field("accepted_cursor"), Ok(accepted));
                break;
            }
            let image = self.commit(cursor, "final_boundary");
            assert_eq!(image.ack.bool_field("final_boundary"), Ok(true));
            assert_eq!(image.ack.str_field("manifest_digest"), Ok(digest.as_str()));
            assert_eq!(image.ack.int_field("owner_session"), Ok(self.session));
            assert_eq!(image.ack.int_field("accepted_cursor"), Ok(accepted));
            self.send(&image.ack.set("type", Json::str("WORKER_CHECKPOINT_VERIFIED"))
                .set("schema", Json::str("myrmeon-worker-checkpoint-verified/2"))
                .set("verified_by", Json::str("SERVICE_TRUSTED_ROOT_REAL_FILE_READBACK")));
            self.child.take().unwrap().wait_with_output().unwrap()
        }

        fn disconnect(&mut self) -> Output {
            let _ = self.socket.shutdown(Shutdown::Both);
            self.child.take().unwrap().wait_with_output().unwrap()
        }

        fn kill(mut self) -> Vec<u8> {
            let mut child = self.child.take().unwrap();
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            std::fs::read(&self.state).unwrap()
        }

        fn trace(&self) -> Vec<Json> {
            std::fs::read_to_string(self.dir.join("trace/worker-trace.jsonl")).unwrap()
                .lines().map(|line| Json::parse(line).unwrap()).collect()
        }
    }

    impl Drop for WorkerPeer {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn checkpoint_header(bytes: &[u8]) -> Json {
        let header = if let Some(rest) = bytes.strip_prefix(b"MYRMEON-WORKER-STATE/2\n") {
            let len = u64::from_le_bytes(rest[..8].try_into().unwrap()) as usize;
            &rest[8..8 + len]
        } else {
            bytes
        };
        Json::parse(std::str::from_utf8(header).unwrap()).unwrap()
    }

    fn sequenced(frame: Json, cursor: i64) -> Json {
        frame.set("worker_input_cursor", Json::int(cursor))
    }

    fn market(sequence: u64, cursor: i64) -> Json {
        sequenced(spot_cut_frame(sequence, &(100 + 2 * sequence).to_string(), sequence), cursor)
    }

    fn accepted(proposal: &DecisionProposal, position: u64) -> DecisionReceipt {
        DecisionReceipt {
            decision_key: proposal.decision_key.as_string(),
            disposition: Disposition::Accepted,
            accepted_cursor: position,
            economic_revision: position,
            order_refs: vec![],
        }
    }

    #[test]
    fn ordinary_rolling_keeps_background_saves_without_model_authority() {
        use myrmeon_core::ids::Product;
        let mut trade = spot_trade(0);
        trade.required_depth = 0;
        trade.required_fields = vec!["trade_notional".into(), "aggressor_side".into()];
        let plan = plan(vec![instance(
            "window", "rolling",
            Json::object().set("window_ns", Json::int(10_000_000_000))
                .set("capacity", Json::int(16)).set("operation", Json::str("COUNT"))
                .set("aggressor", Json::str("ANY")),
            vec![("in".into(), "spot-trade", "trade_notional")],
        )], vec![]);
        let channel = trade.channel;
        let manifest = component_manifest(plan.clone(), vec![trade],
            vec![channel], Product::Spot, vec!["READ_MARKET"]);
        assert!(!manifest.mode_compat.iter().any(|mode| mode == "LIVE"));
        assert!(!manifest.requires_managed_ordered_candle());
        let strategy = program(vec![no_order_rule("observe", Json::object().set("kind", Json::str("ALWAYS")))]);
        let mut ordinary = engine(strategy, &manifest, &plan);
        assert!(ordinary.uses_background_checkpoint());
        assert!(!ordinary.has_managed_learning());
        assert!(!ordinary.take_candidate_checkpoint_request());
        assert!(!ordinary.adoption_blocks(1));
        assert!(!ordinary.on_candidate_durable("window", 1, "unrelated"));
        assert!(ordinary.confirm_adoption("window", "unrelated", 1, 1).is_err());
        assert_eq!(ordinary.candidate_identities(), Json::array(vec![]));
        assert_eq!(ordinary.adoption_state(), Json::object());
    }

    #[test]
    fn ordinary_ema_restores_without_learning_or_adoption() {
        let start = |part: &str, image: Option<&[u8]>| {
            let peer = WorkerPeer::launch(part, image, "ema.standard",
                Json::object().set("period", Json::int(3)), "DETERMINISTIC_COMPONENTS");
            assert!(peer.install.get("preferred_model_adoption_protocol").is_none());
            peer
        };
        let step = |peer: &mut WorkerPeer, seq: u64| {
            peer.send(&market(seq, 2 * seq as i64 - 1));
            let (frame, proposal) = peer.proposal();
            for key in ["model_adoptions", "model_input_cursor", "model_candidates"] {
                assert!(frame.get(key).is_none(), "unexpected {key}");
            }
            let receipt = protocol::receipt_message(&accepted(&proposal, seq));
            let mut reply = sequenced(receipt, 2 * seq as i64);
            if seq == 4 {
                reply = reply.set("worker_checkpoint_pressure", Json::Bool(true));
            }
            peer.send(&reply);
            proposal.payload_digest()
        };
        let mut live = start("ordinary-ema-live", None);
        live.install_protocol(1, 0, 0, &[], vec![], false);
        assert_eq!(live.next().str_field("type"), Ok(READY));
        for seq in 1..=4 { step(&mut live, seq); }
        let image = live.commit(8, "checkpoint_generation");
        let resume = image.header.get("resume").unwrap();
        for key in ["model_adoption_protocol", "model_adoptions", "model_candidates", "adoption_confirmations"] {
            assert!(resume.get(key).is_none(), "unexpected {key}");
        }
        let replay = |peer: &mut WorkerPeer| {
            let mut decisions = Vec::new();
            let mut elapsed = Vec::new();
            for seq in 5..=260 {
                let begin = Instant::now();
                decisions.push(Json::str(step(peer, seq).hex()));
                elapsed.push(begin.elapsed().as_micros());
            }
            elapsed.sort_unstable();
            let digest = Digest::of_json(&Json::array(decisions));
            let output = peer.finish(520, 260);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let report = read_json(&peer.dir.join("worker-report.json"));
            assert_eq!(report.int_field("adoption_gated_decisions"), Ok(0));
            assert!(report.get("component_diagnostics").is_none());
            eprintln!("ordinary candle={} pid={} state={} decisions={} ipc_p50_us={} ipc_p95_us={}",
                cfg!(feature = "candle"), peer.pid, Digest::of(&image.bytes).hex(), digest.hex(),
                elapsed[127], elapsed[243]);
            digest
        };
        let expected = replay(&mut live);
        let mut cold = start("ordinary-ema-restored", Some(&image.bytes));
        cold.install_protocol(2, 4, 8, &[], vec![], false);
        let ready = cold.next();
        assert_eq!(ready.str_field("outcome"), Ok("EQUIVALENT_RESTORE"));
        assert_eq!(ready.int_field("input_cursor"), Ok(8));
        assert_eq!(ready.int_field("accepted_cursor"), Ok(4));
        assert_eq!(replay(&mut cold), expected);
    }

    #[cfg(feature = "candle")]
    fn gated_rows(peer: &WorkerPeer) -> Vec<Json> {
        peer.trace().into_iter()
            .filter(|row| row.str_field("kind") == Ok("ADOPTION_GATED"))
            .map(|mut row| {
                // A cold Worker must have its own PID. Compare the complete
                // logical trace after checking process provenance separately.
                assert_eq!(row.int_field("pid"), Ok(peer.pid as i64));
                if let Json::Object(fields) = &mut row { fields.remove("pid"); }
                row
            }).collect()
    }

    #[cfg(feature = "candle")]
    fn confirmation(publication: &Commit, cursor: i64) -> Json {
        let facts = publication.header.get("resume").unwrap().get("model_adoptions").unwrap();
        sequenced(publication.ack.clone()
            .set("type", Json::str("WORKER_CHECKPOINT_VERIFIED"))
            .set("schema", Json::str("myrmeon-worker-checkpoint-verified/2"))
            .set("verified_by", Json::str("SERVICE_TRUSTED_ROOT_REAL_FILE_READBACK"))
            .set("model_adoptions", facts.clone()), cursor)
    }

    #[cfg(feature = "candle")]
    fn run_to_candidate(peer: &mut WorkerPeer, ordered: bool) -> Commit {
        peer.install_protocol(1, 0, 0, &[], vec![], ordered);
        let ready = peer.next();
        assert_eq!(ready.str_field("type"), Ok(READY));
        assert_eq!(ready.int_field("input_cursor"), Ok(0));
        for sequence in 1..=9 {
            peer.send(&market(sequence, (2 * sequence - 1) as i64));
            let (frame, proposal) = peer.proposal();
            assert!(frame.get("model_adoptions").unwrap().as_array().unwrap().is_empty());
            assert!(proposal.actions.iter().all(|action| !matches!(action, Action::PlaceIoc { .. })));
            peer.send(&sequenced(protocol::receipt_message(&accepted(&proposal, sequence)), (2 * sequence) as i64));
            if ordered && sequence == 8 {
                // Leave a bounded trainer interval before the one input that
                // observes the ready candidate. No latency is measured here.
                thread::sleep(Duration::from_millis(200));
            }
        }
        let committed = peer.commit(17, "model_candidates");
        if ordered {
            assert_eq!(committed.header.get("resume").unwrap().str_field("model_adoption_protocol"), Ok("ORDERED_AD_V3"));
        }
        committed
    }

    #[cfg(feature = "candle")]
    #[cfg(windows)]
    #[test]
    fn negotiated_window_recovers_exactly_or_blocks_at_unpublished_boundaries() {
        use std::os::windows::fs::OpenOptionsExt;
        for phase in ["before-fit", "candidate-not-committed", "adopted-not-committed"] {
            let mut old = WorkerPeer::start(&format!("r9-{phase}"), None);
            old.install_protocol(1, 0, 0, &[], vec![], true);
            assert_eq!(old.next().str_field("type"), Ok(READY));
            let mut suffix = Vec::new();
            let mut receipts = Vec::new();
            let mut sequence = 0u64;
            let mut next = |peer: &mut WorkerPeer, pressure: bool, suffix: &mut Vec<Json>, receipts: &mut Vec<Json>| {
                sequence += 1;
                let cursor = 2 * sequence as i64 - 1;
                let frame = market(sequence, cursor);
                peer.send(&frame);
                let (wire, proposal) = peer.proposal();
                assert!(wire.get("model_adoptions").unwrap().as_array().unwrap().is_empty());
                assert!(proposal.actions.iter().all(|a| !matches!(a, Action::PlaceIoc { .. })));
                let receipt = accepted(&proposal, sequence);
                let mut response = sequenced(protocol::receipt_message(&receipt), cursor + 1);
                if pressure { response = response.set("worker_checkpoint_pressure", Json::Bool(true)); }
                peer.send(&response);
                receipts.push(Json::object().set("receipt", receipt.to_json()).set("payload_digest", Json::str(proposal.payload_digest().hex())));
                suffix.extend([frame, response]);
                sequence
            };
            for i in 1..=4 { next(&mut old, i == 4, &mut suffix, &mut receipts); }
            let base = old.commit(8, "checkpoint_generation");
            let resume = base.header.get("resume").unwrap();
            assert!(resume.get("model_candidates").is_none() && resume.get("model_adoptions").is_none());
            suffix.clear();
            receipts.clear();
            let pin = |peer: &WorkerPeer| std::fs::OpenOptions::new().read(true).share_mode(3).open(&peer.state).unwrap();
            let mut locked = (phase == "candidate-not-committed").then(|| pin(&old));
            let mut frozen = base.bytes;
            let last = loop {
                let n = next(&mut old, false, &mut suffix, &mut receipts);
                let row = old.trace().into_iter().rev().find(|row| row.str_field("kind") == Ok("EVENT") && row.int_field("cut_apply_sequence") == Ok(n as i64)).unwrap();
                let diag = row.get("component_diagnostics").unwrap().get("ema").unwrap();
                if phase == "before-fit" {
                    assert_eq!(diag.int_field("model_version"), Ok(0));
                    assert_eq!(diag.int_field("fit_count_this_process"), Ok(0));
                    assert_eq!(diag.bool_field("candidate_ready"), Ok(false));
                    break n;
                }
                if diag.bool_field("candidate_ready") == Ok(true) {
                    assert_eq!(diag.int_field("model_version"), Ok(0));
                    if phase == "adopted-not-committed" {
                        let candidate = old.commit(2 * n as i64 - 1, "model_candidates");
                        frozen = candidate.bytes;
                        locked = Some(pin(&old));
                        let a = 2 * n as i64 + 1;
                        old.send(&market(n + 1, a));
                        let deadline = Instant::now() + Duration::from_secs(5);
                        loop {
                            let rows = gated_rows(&old);
                            if let Some(row) = rows.iter().find(|r| r.int_field("input_cursor") == Ok(a)) {
                                assert_eq!(row.str_field("outcome"), Ok("NO_ORDER"));
                                assert!(!row.get("adoption_ids").unwrap().as_array().unwrap().is_empty());
                                break;
                            }
                            assert!(Instant::now() < deadline, "no A gate");
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                    break n;
                }
                assert!(n < 24, "candidate not ready in bounded input schedule");
                thread::sleep(Duration::from_millis(10));
            };
            if locked.is_some() {
                let deadline = Instant::now() + Duration::from_secs(5);
                let fault = old.dir.join("worker-decisions.faults.jsonl");
                while !std::fs::read_to_string(&fault).unwrap_or_default().contains("STATE_CHECKPOINT_WRITE_FAILED") {
                    assert!(Instant::now() < deadline, "no interrupted real file replacement");
                    thread::sleep(Duration::from_millis(5));
                }
            }
            let step = old.trace().into_iter().rev().find(|r| r.str_field("kind") == Ok("EVENT")).unwrap();
            let before = step.get("component_diagnostics").unwrap().get("ema").unwrap();
            let pid = old.child.as_ref().unwrap().id();
            let crash = old.kill();
            assert_eq!(crash, frozen, "later private generation was never published");
            drop(locked);
            let mut fresh = WorkerPeer::start(&format!("r9-restored-{phase}"), Some(&crash));
            let new_pid = fresh.child.as_ref().unwrap().id();
            assert_ne!(new_pid, pid);
            if phase == "adopted-not-committed" {
                let a = (2 * last + 1) as i64;
                // Supply the entire subsequent history and original receipt. The sole
                // missing proof is the adoption publication, not input or receipt coverage.
                let tail = [suffix.last().unwrap().clone(), market(last + 1, a)];
                let original = vec![receipts.last().unwrap().clone()];
                fresh.install_protocol(2, last as i64, a, &tail, original, true);
                assert!(!fresh.disconnect().status.success());
                let status = read_json(&fresh.dir.join("worker-ready.json"));
                assert_eq!(status.str_field("status"), Ok("BLOCKED"));
                assert_eq!(status.get("restore").unwrap().str_field("reason"), Ok("MODEL_ADOPTION_UNRECORDED"));
                eprintln!("phase={phase} killed={pid} replacement={new_pid} A={a} unconfirmed_gate=true BLOCKED=MODEL_ADOPTION_UNRECORDED");
            } else {
                let receipt_count = receipts.len();
                fresh.install_protocol(2, last as i64, 2 * last as i64, &suffix, receipts, true);
                let ready = fresh.next();
                assert_eq!(ready.str_field("outcome"), Ok("EQUIVALENT_RESTORE"));
                assert_eq!(ready.int_field("input_cursor"), Ok(2 * last as i64));
                assert_eq!(ready.int_field("accepted_cursor"), Ok(last as i64));
                assert!(fresh.finish(2 * last as i64, last as i64).status.success());
                let report = read_json(&fresh.dir.join("worker-report.json"));
                let restored = report.get("restore").unwrap();
                assert_eq!(restored.int_field("original_receipts_applied"), Ok(receipt_count as i64));
                let diag = report.get("component_diagnostics").unwrap().get("ema").unwrap();
                assert_eq!(diag.int_field("model_version"), Ok(0));
                assert_eq!(diag.int_field("optimizer_step"), Ok(0));
                for key in ["visible_labels", "consumed_through", "pending_labels", "label_rows_trained",
                            "model_digest", "model_version", "optimizer_step", "adoption"] {
                    assert_eq!(diag.get(key).unwrap(), before.get(key).unwrap(), "phase={phase} {key}");
                }
                eprintln!("phase={phase} killed={pid} replacement={new_pid} base=8 head={} exact_receipts={receipt_count} version=0 step=0",2*last);
            }
        }
    }

    #[cfg(feature = "candle")]
    #[test]
    fn round9_final_model_adoption_replays_exact_decision_and_receipt() {
        adoption_replays_exact_decision_and_receipt("compatible", false);
    }

    #[cfg(feature = "candle")]
    #[test]
    fn ordered_v3_restores_published_a_and_blocks_candidate_only_after_worker_kill() {
        adoption_replays_exact_decision_and_receipt("v3", true);
    }

    #[cfg(feature = "candle")]
    #[test]
    fn s09_ordered_window_gap_checkpoint_revokes_second_fit_before_poll() {
        use myrmeon_core::{ids::Product, market::{ChannelKind, QualityStatus}, strategy::cut_events};
        use myrmeon_runtime::recovery::StrategyPrivateState;

        // Read this small fixture's sealed engine image, independent of the trace
        // and of whether the trainer thread has already returned to its caller.
        fn learner_image(commit: &Commit) -> (serde_json::Value, serde_json::Value) {
            let private = StrategyPrivateState::from_envelope_json(&commit.header).unwrap();
            let engine: serde_json::Value = serde_json::from_slice(&private.raw_state).unwrap();
            let instance = &engine["plan"]["instances"][0];
            assert_eq!(instance["instance_id"], "ema");
            let field = |key: &str| serde_json::from_str(instance["state"][key].as_str().unwrap()).unwrap();
            (field("checkpoint"), field("async"))
        }

        let run = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let mut live = WorkerPeer::start(&format!("s09-{run}-live"), None);
        run_to_candidate(&mut live, true);
        live.send(&market(10, 19));
        let publication = live.commit(19, "model_adoptions_digest");
        live.send(&confirmation(&publication, 20));
        let facts = publication.header.get("resume").unwrap().get("model_adoptions").unwrap();
        let fact = &facts.as_array().unwrap()[0];
        let digest = fact.str_field("model_digest").unwrap();
        // Event 16 schedules fit two. Pressure on its receipt captures the job
        // without advancing to another learner poll, even on a fast CPU.
        for sequence in 11..=16 {
            live.send(&market(sequence, 2 * sequence as i64 - 1));
            let (wire, proposal) = live.proposal();
            let identity = &wire.get("model_adoptions").unwrap().as_array().unwrap()[0];
            assert_eq!(identity.str_field("model_digest"), Ok(digest));
            assert_eq!(identity.int_field("confirmed_input_cursor"), Ok(20));
            let receipt = protocol::receipt_message(&accepted(&proposal, sequence - 1));
            live.send(&sequenced(receipt, 2 * sequence as i64)
                .set("worker_checkpoint_pressure", Json::Bool(sequence == 16)));
        }
        let before = live.commit(32, "checkpoint_generation");
        let source = binding("spot-obs", SPOT, Product::Spot, ChannelKind::Observation,
            &["close"], 0, "data:spot:read");
        let gap_cut = cut(17_000_000_000, "100", "101", Some("134"), 17);
        let mut gap = cut_events(&gap_cut, &[source]).unwrap().pop().unwrap();
        gap.continuity.status = QualityStatus::Gap;
        gap.continuity.reason = "missing observation".into();
        let boundary = market(17, 33).set("events", Json::array(vec![gap.to_json()]));
        live.send(&boundary);
        let immediate = live.commit(33, "checkpoint_generation");
        assert_eq!(immediate.header.get("quality").unwrap().get("gaps"),
            Some(&Json::array(vec![gap.to_json()])));

        let (old, pending) = learner_image(&before);
        let (blocked, invalidated) = learner_image(&immediate);
        assert_eq!(pending["job"]["base_version"], 1);
        assert_eq!(pending["job"]["base_model_digest"], digest);
        assert_eq!(pending["job"]["epoch"], old["epoch"]);
        assert_eq!(blocked["epoch"].as_u64().unwrap(), old["epoch"].as_u64().unwrap() + 1);
        assert_eq!(blocked["blocked"], true);
        assert_eq!(blocked["needs_new_model"], true);
        assert_eq!(blocked["model_digest"], digest);
        assert_eq!(blocked["model"], old["model"]);
        assert_eq!(invalidated["boundary"], pending["boundary"]);
        assert_eq!(invalidated.get("job"), Some(&serde_json::Value::Null));
        assert_eq!(invalidated.get("candidate"), Some(&serde_json::Value::Null));
        assert_eq!(invalidated["adoption"], pending["adoption"]);
        assert_eq!(invalidated["adoption"]["confirmed_input_cursor"], 20);
        assert_eq!(invalidated["late_results"], 0);

        // The uninterrupted process keeps its local thread. Both cold starts
        // receive only committed bytes and the exact suffix to the same head.
        let next = market(18, 34);
        live.send(&next);
        let (reference_wire, reference) = live.proposal();
        assert!(matches!(reference.actions.as_slice(), [Action::NoOrder]));
        let receipt = sequenced(protocol::receipt_message(&accepted(&reference, 16)), 35);
        live.send(&receipt);
        assert!(live.finish(35, 16).status.success());
        let report = read_json(&live.dir.join("worker-report.json"));
        let expected = report.get("component_diagnostics").unwrap().get("ema").unwrap();
        for (phase, image, suffix) in [
            ("before", &before, std::slice::from_ref(&boundary)),
            ("immediate", &immediate, &[][..]),
        ] {
            let mut cold = WorkerPeer::start(&format!("s09-{run}-{phase}"), Some(&image.bytes));
            assert_eq!(cold.install.get("resume_checkpoint"), image.header.get("resume"));
            cold.install_protocol(2, 15, 33, suffix, vec![], true);
            let ready = cold.next();
            assert_eq!(ready.str_field("type"), Ok(READY));
            assert_eq!(ready.str_field("outcome"), Ok("EQUIVALENT_RESTORE"));
            assert_eq!(ready.int_field("input_cursor"), Ok(33));
            assert_eq!(ready.int_field("accepted_cursor"), Ok(15));
            cold.send(&next);
            let (wire, decision) = cold.proposal();
            assert_eq!(decision.payload_digest(), reference.payload_digest(), "{phase}");
            assert_eq!(wire.get("model_adoptions"), reference_wire.get("model_adoptions"));
            cold.send(&receipt);
            assert!(cold.finish(35, 16).status.success());
            let report = read_json(&cold.dir.join("worker-report.json"));
            let restored = report.get("component_diagnostics").unwrap().get("ema").unwrap();
            assert_eq!(restored.int_field("fit_count_this_process"), Ok(0));
            assert_eq!(restored.bool_field("background_pending"), Ok(false));
            assert_eq!(restored.bool_field("candidate_ready"), Ok(false));
            assert_eq!(restored.int_field("adoptions"), Ok(1));
            assert_eq!(restored.int_field("model_version"), Ok(1));
            assert_eq!(restored.str_field("model_digest"), Ok(digest));
            for key in ["adoption", "quality_resets", "optimizer_step", "consumed_through", "label_rows_trained"] {
                assert_eq!(restored.get(key).unwrap(), expected.get(key).unwrap(), "{phase} {key}");
            }
        }
    }

    #[cfg(feature = "candle")]
    fn adoption_replays_exact_decision_and_receipt(label: &str, ordered: bool) {
        let mut original = WorkerPeer::start(&format!("{label}-adoption-original"), None);
        let candidate = run_to_candidate(&mut original, ordered);
        let candidate_rows = candidate.ack.get("model_candidates").unwrap().as_array().unwrap();
        assert_eq!(candidate_rows.len(), 1);
        assert_eq!(candidate_rows[0].str_field("instance"), Ok("ema"));
        assert!(candidate.header.get("resume").unwrap().get("model_adoptions").is_none());

        let a = 19;
        original.send(&market(10, a));
        let publication = original.commit(a, "model_adoptions_digest");
        let resume = publication.header.get("resume").unwrap();
        assert!(resume.get("adoption_confirmations").is_none());
        let facts = resume.get("model_adoptions").unwrap();
        let fact = &facts.as_array().unwrap()[0];
        assert_eq!(fact.int_field("adoption_cursor"), Ok(a));
        assert_eq!(fact.int_field("payload_generation"), candidate.ack.int_field("checkpoint_generation"));
        assert_eq!(fact.str_field("candidate_id"), candidate_rows[0].str_field("candidate_id"));

        let d = a + 5;
        let mut suffix: Vec<_> = (11..=14).zip(a + 1..d).map(|(seq, cursor)| market(seq, cursor)).collect();
        suffix.push(confirmation(&publication, d));
        suffix.push(market(15, d + 1));
        for frame in &suffix { original.send(frame); }
        let (first_wire, first) = original.proposal();
        assert_eq!(first_wire.int_field("model_input_cursor"), Ok(d + 1));
        assert!(first.actions.iter().any(|action| matches!(action, Action::PlaceIoc { .. })));
        let identity = &first_wire.get("model_adoptions").unwrap().as_array().unwrap()[0];
        assert_eq!(identity.str_field("adoption_id"), fact.str_field("adoption_id"));
        assert_eq!(identity.str_field("model_digest"), fact.str_field("model_digest"));
        assert_eq!(identity.int_field("confirmed_input_cursor"), Ok(d));
        let first_receipt = accepted(&first, 10);
        let receipt_frame = sequenced(protocol::receipt_message(&first_receipt), d + 2);
        original.send(&receipt_frame);
        suffix.push(receipt_frame);

        let live = market(16, d + 3);
        original.send(&live);
        let (expected_wire, expected) = original.proposal();
        let next_receipt = sequenced(protocol::receipt_message(&accepted(&expected, 11)), d + 4);
        original.send(&next_receipt);
        let output = original.finish(d + 4, 11);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let original_rows = gated_rows(&original);
        assert_eq!(original_rows.iter().map(|row| row.int_field("input_cursor").unwrap()).collect::<Vec<_>>(), (a..d).collect::<Vec<_>>());
        assert!(original_rows.iter().all(|row| row.str_field("outcome") == Ok("NO_ORDER")
            && row.int_field("suppressed_actions").is_ok_and(|count| count > 0)));

        // Kill a second real Worker after A has been committed and before it sees
        // any D. Its deterministic boundary and actual file match the reference.
        let mut crashed = WorkerPeer::start(&format!("{label}-adoption-crashed-after-publication"), None);
        run_to_candidate(&mut crashed, ordered);
        crashed.send(&market(10, a));
        let committed = crashed.commit(a, "model_adoptions_digest");
        let published_pid = crashed.child.as_ref().unwrap().id();
        let crash_bytes = crashed.kill();
        assert_eq!(crash_bytes, committed.bytes);
        assert_eq!(crash_bytes, publication.bytes);

        let mut restored = WorkerPeer::start(&format!("{label}-adoption-restored"), Some(&crash_bytes));
        let restored_pid = restored.child.as_ref().unwrap().id();
        assert_ne!(published_pid, restored_pid);
        assert_eq!(restored.install.get("resume_checkpoint"), Some(resume));
        restored.install_protocol(2, 10, d + 2, &suffix, vec![Json::object()
            .set("receipt", first_receipt.to_json())
            .set("payload_digest", Json::str(first.payload_digest().hex()))], ordered);
        let ready = restored.next();
        assert_eq!(ready.str_field("type"), Ok(READY));
        assert_eq!(ready.str_field("outcome"), Ok("EQUIVALENT_RESTORE"));
        assert_eq!(ready.int_field("input_cursor"), Ok(d + 2));
        assert_eq!(ready.int_field("accepted_cursor"), Ok(10));
        restored.send(&live);
        let (restored_wire, reproduced) = restored.proposal();
        assert_eq!(reproduced.payload_digest(), expected.payload_digest());
        assert_eq!(restored_wire.get("model_adoptions"), expected_wire.get("model_adoptions"));
        restored.send(&next_receipt);
        let output = restored.finish(d + 4, 11);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(gated_rows(&restored).as_slice(), &original_rows[1..]);

        let reference_report = read_json(&original.dir.join("worker-report.json"));
        let restored_report = read_json(&restored.dir.join("worker-report.json"));
        let report = |document: &Json| document.get("component_diagnostics").unwrap().get("ema").unwrap().clone();
        for key in ["model_digest", "model_version", "optimizer_step", "label_rows_trained", "consumed_through", "adoption"] {
            assert_eq!(report(&restored_report).get(key), report(&reference_report).get(key), "{key}");
        }
        let restored_status = restored_report.get("restore").unwrap();
        assert_eq!(restored_status.int_field("original_receipts_applied"), Ok(1));
        assert_eq!(restored_status.int_field("replayed_inputs"), Ok(suffix.len() as i64));

        let mut crashed = WorkerPeer::start(&format!("{label}-adoption-crashed-with-candidate"), None);
        let candidate_pid = crashed.child.as_ref().unwrap().id();
        let committed = run_to_candidate(&mut crashed, ordered);
        let crash_bytes = crashed.kill();
        assert_eq!(crash_bytes, committed.bytes);
        let mut unrecorded = WorkerPeer::start(&format!("{label}-adoption-unrecorded"), Some(&crash_bytes));
        let refused_pid = unrecorded.child.as_ref().unwrap().id();
        assert_ne!(candidate_pid, refused_pid);
        unrecorded.install_protocol(2, 9, a - 1, &[], vec![], ordered);
        assert!(!unrecorded.disconnect().status.success());
        let blocked = read_json(&unrecorded.dir.join("worker-ready.json"));
        assert_eq!(blocked.str_field("status"), Ok("BLOCKED"));
        assert_eq!(blocked.get("restore").unwrap().str_field("reason"), Ok("MODEL_ADOPTION_UNRECORDED"));
        eprintln!("protocol={label} published_pid={published_pid} restored={restored_pid} candidate_pid={candidate_pid} refused={refused_pid} BLOCKED=MODEL_ADOPTION_UNRECORDED A={a} D={d} {} gated decisions, {} replayed inputs, first receipt digest {}, next proposal digest {}",
            original_rows.len(), suffix.len(), first.payload_digest().hex(), reproduced.payload_digest().hex());
    }
}
