//! R1 I02 counterexamples: a GAP/INVALID quality fact in the real Worker path is classified
//! against the strategy's *declared* source/channel/component dependencies, never applied as
//! a normal input, and never converted into a new financial risk.
//!
//! Scenarios (TEST-SCENARIOS.md I02):
//! * book sequence gap: current-book dependants become NOT_READY, a correct complete book
//!   snapshot repairs them, and unrelated components keep updating while the gate is active;
//!   after repair the component values and decision intents match the no-gap oracle run;
//! * missing trade history: a new book snapshot can never clear it, so the trade-history
//!   dependent component stays UNRECOVERABLE and its rule is gated (NOT_READY / no new risk);
//! * a GAP on an unrelated declared source does not gate the healthy strategy, while a gap
//!   on a decision/perpetual source it depends on does;
//! * duplicate/replay occurrences never re-apply a fact.

mod mc_support;

use myrmeon_core::event::MarketCut;
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Product, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, Continuity, MarketPayload, NormalizedMarketEvent,
    QualityStatus, SourceBinding,
};
use myrmeon_platform::ipc::{handshake_server, read_frame, set_timeouts, write_frame};
use myrmeon_runtime::protocol;
use mc_support::*;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_myrmeon-strategy-worker")
}

fn work_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("r1-worker-quality")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

fn write_json(path: &Path, value: &Json) {
    std::fs::write(path, value.canonical_string()).expect("write json");
}

fn read_json(path: &Path) -> Json {
    let text = std::fs::read_to_string(path).expect("read json");
    Json::parse(&text).expect("parse json")
}

fn account_json(revision: u64) -> Json {
    protocol::account_view(
        Cash::parse("10000").unwrap(),
        Cash::ZERO,
        Cash::ZERO,
        revision,
        1,
    )
}

fn levels(bid: &str, ask: &str) -> (Vec<myrmeon_core::event::Level>, Vec<myrmeon_core::event::Level>) {
    (
        vec![myrmeon_core::event::Level {
            price: Price::parse(bid).unwrap(),
            qty: Qty::parse("2").unwrap(),
        }],
        vec![myrmeon_core::event::Level {
            price: Price::parse(ask).unwrap(),
            qty: Qty::parse("3").unwrap(),
        }],
    )
}

/// Declared source binding for these fixtures: typed events carry one level, so the declared
/// compact depth is 0 (never a depth-shortfall rejection for a fixture event).
fn data_binding(
    alias: &str,
    venue: &str,
    product: Product,
    channel: ChannelKind,
    fields: &[&str],
) -> SourceBinding {
    let mut declared = binding(alias, venue, product, channel, fields, 0, "data:fixture:read");
    declared.required_depth = 0;
    declared
}
fn book_delta(
    binding: &SourceBinding,
    sequence: u64,
    at_ns: i64,
    bid: &str,
    ask: &str,
) -> NormalizedMarketEvent {
    let (bids, asks) = levels(bid, ask);
    let mut event = event(
        binding.clone(),
        sequence,
        at_ns,
        at_ns,
        MarketPayload::Book {
            image: None,
            is_snapshot: false,
            bids,
            asks,
            update_id: Some(sequence),
        },
    );
    event.native_occurrence_id = format!("delta:{sequence}");
    event
}

fn book_snapshot(
    binding: &SourceBinding,
    sequence: u64,
    at_ns: i64,
    bid: &str,
    ask: &str,
) -> NormalizedMarketEvent {
    let (bids, asks) = levels(bid, ask);
    let mut event = event(
        binding.clone(),
        sequence,
        at_ns,
        at_ns,
        MarketPayload::Book {
            image: None,
            is_snapshot: true,
            bids,
            asks,
            update_id: Some(sequence),
        },
    );
    event.native_occurrence_id = format!("snapshot:{sequence}");
    event
}

fn trade(binding: &SourceBinding, sequence: u64, at_ns: i64, price: &str) -> NormalizedMarketEvent {
    trade_event(binding.clone(), sequence, at_ns, price)
}

fn funding(binding: &SourceBinding, sequence: u64, at_ns: i64, rate: &str) -> NormalizedMarketEvent {
    funding_event(binding.clone(), sequence, at_ns, at_ns, rate)
}

fn observation(
    binding: &SourceBinding,
    sequence: u64,
    at_ns: i64,
    close: &str,
) -> NormalizedMarketEvent {
    let mut event = event(
        binding.clone(),
        sequence,
        at_ns,
        at_ns,
        MarketPayload::Observation {
            close: Price::parse(close).unwrap(),
            volume: Some(Qty::parse("10").unwrap()),
        },
    );
    event.native_occurrence_id = format!("obs:{sequence}");
    event
}

fn degraded(mut event: NormalizedMarketEvent, kind: QualityStatus, reason: &str) -> NormalizedMarketEvent {
    event.continuity = Continuity {
        status: kind,
        reason: reason.to_string(),
    };
    event
}

/// One MARKET_CUT frame carrying the exact typed events of the step (the real Reader path also
/// relays them this way; the cut provides the current book used to price an action).
fn cut_frame(cut: &MarketCut, events: &[NormalizedMarketEvent], revision: u64) -> Json {
    let mut cut = cut.clone();
    if let [event] = events {
        if matches!(event.payload, MarketPayload::Book { .. }) && cut.venue == event.binding.venue
            && cut.instrument == event.binding.instrument && cut.cut_ref.available_at_ns == event.available_at_ns {
            // The real Reader publishes the applied occurrence and its cut together.
            cut.cut_ref.source_identity.clone_from(&event.native_occurrence_id);
            cut.cut_ref.apply_sequence = event.source_sequence;
            cut.cut_ref.source_generation = event.source_generation;
        }
    }
    protocol::market_cut_with_events(
        &cut,
        Some(account_json(revision)),
        events,
    )
}

fn capability_frames(bindings: &[SourceBinding]) -> Vec<Json> {
    let mut by_venue: std::collections::BTreeMap<String, (Product, Vec<ChannelKind>, String)> =
        std::collections::BTreeMap::new();
    for binding in bindings {
        let entry = by_venue
            .entry(binding.venue.as_str().to_string())
            .or_insert_with(|| (binding.product, Vec::new(), binding.schema_version.clone()));
        if !entry.1.contains(&binding.channel) {
            entry.1.push(binding.channel);
        }
    }
    let qualification = Json::object()
        .set("status", Json::str("CONTROLLED_FIXTURE"))
        .set("live_public_qualified", Json::Bool(false));
    by_venue
        .into_iter()
        .map(|(venue, (product, channels, schema))| {
            let capability = AdapterCapability {
                venue: VenueId::new(venue.clone()).unwrap(),
                product,
                channels,
                max_depth: 5,
                supports_history: true,
                schema_version: schema,
            };
            let venue_bindings: Vec<SourceBinding> = bindings
                .iter()
                .filter(|binding| binding.venue.as_str() == venue)
                .cloned()
                .collect();
            protocol::reader_capability(
                &format!("{venue}:controlled-fixture"),
                &capability,
                &venue_bindings,
                &qualification,
            )
        })
        .collect()
}

fn worker_install_reply(capabilities: Vec<Json>) -> Json {
    Json::object()
        .set("type", Json::str(protocol::WORKER_INSTALLED))
        .set("auth_generation", Json::int(1))
        .set("first_start_proven", Json::Bool(true))
        .set("accepted_cursor", Json::int(0))
        .set("economic_revision", Json::int(0))
        .set("gateway_stopped", Json::Bool(false))
        .set("market_capability", Json::array(capabilities))
}

/// Scripted service stub: handshake + install reply, then publish the scripted frames and
/// record every proposal the real Worker sends. It acknowledges proposals so the Worker's
/// receipt path is exercised too.
fn scripted_stub(
    listener: TcpListener,
    token: String,
    boot: String,
    capabilities: Vec<Json>,
    frames: Vec<Json>,
) -> thread::JoinHandle<Vec<Json>> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("worker connect");
        set_timeouts(&stream, 60_000, 60_000).unwrap();
        handshake_server(&mut stream, &token, &boot).expect("worker handshake");
        write_frame(&mut stream, &Json::object().set("type", Json::str("WELCOME"))).unwrap();
        let install = read_frame(&mut stream).expect("install");
        assert_eq!(
            install.str_field("type").unwrap(),
            protocol::WORKER_INSTALL
        );
        write_frame(&mut stream, &worker_install_reply(capabilities)).unwrap();
        let mut proposals = Vec::new();
        let mut cursor = 0u64;
        for frame in &frames {
            write_frame(&mut stream, frame).expect("publish frame");
            let _ = stream.set_read_timeout(Some(Duration::from_millis(60)));
            let mut idle = 0;
            while idle < 3 {
                match read_frame(&mut stream) {
                    Ok(proposal) => {
                        let parsed = protocol::proposal_from(&proposal).expect("proposal");
                        cursor += 1;
                        let receipt = myrmeon_core::event::DecisionReceipt {
                            decision_key: parsed.decision_key.as_string(),
                            disposition: myrmeon_core::event::Disposition::Accepted,
                            accepted_cursor: cursor,
                            economic_revision: 1,
                            order_refs: Vec::new(),
                        };
                        write_frame(&mut stream, &protocol::receipt_message(&receipt))
                            .expect("receipt");
                        proposals.push(proposal);
                        idle = 0;
                    }
                    Err(_) => idle += 1,
                }
            }
            let _ = stream.set_read_timeout(Some(Duration::from_millis(60_000)));
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
        while let Ok(proposal) = read_frame(&mut stream) {
            proposals.push(proposal);
        }
        proposals
    })
}

fn run_worker(config: &Path, trace_dir: &Path) -> std::process::Output {
    let _ = std::fs::remove_dir_all(trace_dir);
    std::fs::create_dir_all(trace_dir).unwrap();
    Command::new(bin())
        .arg("--config")
        .arg(config)
        .env("MYRMEON_TRACE_DIR", trace_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run worker binary")
}

fn worker_config(
    dir: &Path,
    addr: &str,
    boot: &str,
    token: &str,
    bindings: &[SourceBinding],
    plan: &myrmeon_core::component::CalculationPlan,
    program: &myrmeon_core::strategy::Program,
    decision_triggers: &[ChannelKind],
    product: Product,
) -> PathBuf {
    let registry = registry();
    let manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        "mc-worker",
        "1.0.0",
        plan.clone(),
        bindings.to_vec(),
        decision_triggers.to_vec(),
        product,
        vec!["READ_MARKET".into(), "SPOT_IOC".into()],
        &registry,
    )
    .unwrap();
    let value = Json::object()
        .set("engine", Json::str("component-plan"))
        .set("service_addr", Json::str(addr))
        .set("token", Json::str(token))
        .set(
            "boot_file",
            Json::str(dir.join("boot.txt").display().to_string()),
        )
        .set("strategy_id", Json::str("mc-worker"))
        .set("venue", Json::str(SPOT))
        .set("instrument", Json::str(INSTRUMENT))
        .set("mode", Json::str("PAPER"))
        .set("logical_run", Json::str("r1-quality-run"))
        .set("product", Json::str("SPOT"))
        .set("manifest", manifest.to_json())
        .set("program", program.to_json())
        .set(
            "source_bindings",
            Json::array(bindings.iter().map(SourceBinding::to_json).collect()),
        )
        .set(
            "decision_triggers",
            Json::array(
                decision_triggers
                    .iter()
                    .map(|channel| Json::str(channel.as_str()))
                    .collect(),
            ),
        )
        .set("component_plan", plan.to_json())
        .set(
            "state_path",
            Json::str(dir.join("worker-state.bin").display().to_string()),
        )
        .set(
            "log_path",
            Json::str(dir.join("worker-decisions.jsonl").display().to_string()),
        )
        .set(
            "ready_file",
            Json::str(dir.join("worker-ready.json").display().to_string()),
        )
        .set(
            "report_path",
            Json::str(dir.join("worker-report.json").display().to_string()),
        )
        .set(
            "market_policy",
            Json::object().set("cut_deadline_ns", Json::int(2_000_000_000)),
        );
    let path = dir.join("worker.json");
    write_json(&path, &value);
    std::fs::write(dir.join("boot.txt"), format!("{boot}\n")).unwrap();
    path
}

fn trace_records(trace_dir: &Path) -> Vec<Json> {
    let path = trace_dir.join("worker-trace.jsonl");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Json::parse(line).expect("trace json"))
        .collect()
}

fn final_step_values(records: &[Json]) -> Option<Json> {
    records
        .iter()
        .rev()
        .find(|record| {
            matches!(
                record.str_field("kind").unwrap_or(""),
                "EVENT" | "TYPED_EVENT"
            ) && record.get("values").is_some()
        })
        .map(|record| record.get("values").unwrap().clone())
}

fn proposal_decision_keys(proposals: &[Json]) -> Vec<String> {
    proposals
        .iter()
        .map(|proposal| {
            protocol::proposal_from(proposal)
                .expect("proposal")
                .decision_key
                .as_string()
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Scenario 1: recoverable current-book gap.
// ---------------------------------------------------------------------------------------

#[test]
fn book_gap_is_not_ready_until_snapshot_and_unrelated_components_continue() {
    let dir = work_dir("book-gap");
    let token = "r1-quality-token".to_string();
    let boot = "r1-quality-boot".to_string();

    let book = data_binding(
        "spot-book",
        SPOT,
        Product::Spot,
        ChannelKind::BookDelta,
        &["best_bid", "best_ask", "mid", "spread"],
    );
    let book_snapshot_binding = data_binding(
        "spot-book-snapshot",
        SPOT,
        Product::Spot,
        ChannelKind::BookSnapshot,
        &["best_bid", "best_ask", "mid", "spread"],
    );
    let perp_funding = data_binding(
        "perp-funding",
        PERP,
        Product::Perpetual,
        ChannelKind::PerpFunding,
        &["funding_rate"],
    );
    let bindings = vec![book.clone(), book_snapshot_binding.clone(), perp_funding.clone()];
    let calc_plan = plan(
        vec![
            instance(
                "spread",
                "spread",
                Json::object(),
                vec![
                    ("bid".into(), "spot-book", "best_bid"),
                    ("ask".into(), "spot-book", "best_ask"),
                ],
            ),
            instance("funding", "funding_rate", Json::object(), vec![]),
        ],
        vec![],
    );
    let rules = program(vec![
        buy_rule(
            "book-spread",
            compare(component_operand("spread"), "GT", constant("0")),
        ),
        buy_rule(
            "funding-above",
            compare(
                raw_operand("perp-funding", "funding_rate"),
                "GT",
                constant("0.00005000"),
            ),
        ),
    ]);
    let triggers = vec![ChannelKind::BookDelta, ChannelKind::PerpFunding];

    // Frames: complete delta, BOOK GAP, funding fact, snapshot repair, complete delta.
    let mut frames = Vec::new();
    // Only deeper prices changed, while the attached Reader cut still has 100/101.
    let delta1 = book_delta(&book, 1, 1_000_000_000, "95", "105");
    let gap = degraded(
        book_delta(&book, 2, 2_000_000_000, "99.0", "101.0"),
        QualityStatus::Gap,
        "depth update sequence gap",
    );
    let funding_fact = funding(&perp_funding, 1, 3_000_000_000, "0.0001");
    let snapshot = book_snapshot(&book_snapshot_binding, 3, 4_000_000_000, "100.0", "101.0");
    let delta2 = book_delta(&book, 4, 5_000_000_000, "100.5", "101.5");
    frames.push(cut_frame(&cut(1_000_000_000, "100", "101", Some("100.5"), 1), &[delta1.clone()], 1));
    frames.push(cut_frame(&cut(2_000_000_000, "99", "101", Some("100.5"), 2), &[gap.clone()], 2));
    frames.push(cut_frame(&cut(3_000_000_000, "99", "101", Some("100.5"), 3), &[funding_fact.clone()], 3));
    frames.push(cut_frame(&cut(4_000_000_000, "100", "101", Some("100.5"), 4), &[snapshot.clone()], 4));
    frames.push(cut_frame(&cut(5_000_000_000, "100.5", "101.5", Some("100.5"), 5), &[delta2.clone()], 5));

    let config = worker_config(
        &dir,
        "127.0.0.1:0",
        &boot,
        &token,
        &bindings,
        &calc_plan,
        &rules,
        &triggers,
        Product::Spot,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    // Rewrite the config with the real address.
    let mut config_value = read_json(&config);
    config_value = config_value.set("service_addr", Json::str(addr));
    write_json(&config, &config_value);
    let stub = scripted_stub(
        listener,
        token.clone(),
        boot.clone(),
        capability_frames(&bindings),
        frames.clone(),
    );
    let output = run_worker(&config, &dir.join("trace-gap"));
    assert!(
        output.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    let report = read_json(&dir.join("worker-report.json"));
    let quality = report.get("quality").expect("quality report");
    assert_eq!(
        quality.int_field("gaps_observed").unwrap(),
        1,
        "book gap is recorded as a quality fact"
    );
    assert!(
        quality.int_field("repair_events").unwrap() >= 1,
        "the complete book snapshot is recorded as the repair"
    );
    assert!(quality.bool_field("decision_ready").unwrap());
    assert_eq!(
        quality
            .get("instance_states")
            .and_then(|states| states.str_field("spread").ok())
            .unwrap(),
        "RECOVERED"
    );
    assert!(
        quality.int_field("gated_decision_steps").unwrap() >= 1,
        "the funding-step decision was gated while the book was untrusted"
    );
    assert!(
        quality.int_field("suppressed_actions").unwrap() >= 1,
        "a real action was suppressed, not silently lost"
    );
    assert_eq!(report.str_field("status").unwrap(), "READY");
    // While gated, the unrelated funding component still updated (independent computation).
    assert_eq!(
        reports_component_calls(&report, "funding"),
        1,
        "the unrelated funding component was updated while the gate was active"
    );
    // Proposals: the first book step and the final repaired book step. The funding step while
    // the book was untrusted produced no proposal.
    assert_eq!(proposals.len(), 2, "proposals={:?}", proposals);
    let gap_run_keys = proposal_decision_keys(&proposals);
    let first = trace_records(&dir.join("trace-gap")).into_iter()
        .find(|row| row.str_field("kind") == Ok("EVENT")).unwrap();
    let spread = first.get("values").unwrap().as_array().unwrap().iter()
        .find(|value| value.str_field("instance_id") == Ok("spread")).unwrap().get("value").unwrap();
    assert_eq!(spread.str_field("numeric"), Ok("1"));
    let gap_values = final_step_values(&trace_records(&dir.join("trace-gap"))).expect("trace values");

    // Oracle run: same feed without the gap/repair pair. The final component state and the
    // surviving decision intents must match (the repair restores an equivalent book basis).
    let oracle_dir = work_dir("book-gap-oracle");
    let oracle_config = worker_config(
        &oracle_dir,
        "127.0.0.1:0",
        &boot,
        &token,
        &bindings,
        &calc_plan,
        &rules,
        &triggers,
        Product::Spot,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut oracle_value = read_json(&oracle_config);
    oracle_value = oracle_value.set("service_addr", Json::str(addr));
    write_json(&oracle_config, &oracle_value);
    let oracle_frames = vec![
        frames[0].clone(),
        frames[2].clone(),
        cut_frame(&cut(5_000_000_000, "100.5", "101.5", Some("100.5"), 5), &[delta2], 5),
    ];
    let stub = scripted_stub(
        listener,
        token.clone(),
        boot.clone(),
        capability_frames(&bindings),
        oracle_frames,
    );
    let output = run_worker(&oracle_config, &oracle_dir.join("trace-oracle"));
    assert!(
        output.status.success(),
        "oracle worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let oracle_proposals = stub.join().unwrap();
    assert_eq!(oracle_proposals.len(), 3, "oracle publishes the funding step too");
    let oracle_keys = proposal_decision_keys(&oracle_proposals);
    let oracle_values =
        final_step_values(&trace_records(&oracle_dir.join("trace-oracle"))).expect("oracle values");
    // First and last decision intents survive identically in the repaired run.
    assert_eq!(gap_run_keys[0], oracle_keys[0]);
    assert_eq!(gap_run_keys[1], oracle_keys[2]);
    // Final component state (declared values) matches the no-gap oracle.
    assert_eq!(gap_values, oracle_values);
    // Persist evidence.
    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evidence")
        .join("r1-market");
    std::fs::create_dir_all(&evidence).unwrap();
    let _ = std::fs::copy(
        dir.join("worker-report.json"),
        evidence.join("i02-worker-book-gap-report.json"),
    );
    let _ = std::fs::copy(
        dir.join("trace-gap").join("worker-trace.jsonl"),
        evidence.join("i02-worker-book-gap-trace.jsonl"),
    );
}

// ---------------------------------------------------------------------------------------
// R1 stale RAW_FIELD counterexample through the real Worker binary.
// ---------------------------------------------------------------------------------------

/// Before the R1 fix, a RAW_FIELD consumed from a valid book delta stayed in the per-alias
/// freshness cache after the same alias was classified GAP/UNTRUSTED. A decision trigger that
/// arrived while the book was still untrusted could therefore read the old value and publish a
/// new proposal even though the current authoritative book was unknown. The real Worker binary
/// must gate that step (Unknown), suppress the action, and only recover after a complete
/// snapshot repair plus a fresh delta.
#[test]
fn stale_raw_field_cache_cannot_publish_a_gated_worker_proposal() {
    let dir = work_dir("stale-raw-field");
    let token = "r1-stale-raw-token".to_string();
    let boot = "r1-stale-raw-boot".to_string();
    let book = data_binding(
        "spot-book",
        SPOT,
        Product::Spot,
        ChannelKind::BookDelta,
        &["best_bid", "best_bid_qty"],
    );
    let mut snapshot_binding = data_binding(
        "spot-book-snapshot",
        SPOT,
        Product::Spot,
        ChannelKind::BookSnapshot,
        &["best_bid", "best_bid_qty"],
    );
    snapshot_binding.freshness_ns = 10_000_000_000;
    let spot_trade = data_binding(
        "spot-trade",
        SPOT,
        Product::Spot,
        ChannelKind::Trade,
        &["last_trade_price"],
    );
    let bindings = vec![book.clone(), snapshot_binding.clone(), spot_trade.clone()];
    let calc_plan = plan(vec![], vec![]);
    let rules = program(vec![buy_rule(
        "stale-book-qty",
        compare(
            raw_operand("spot-book", "best_bid_qty"),
            "GT",
            constant("1.5"),
        ),
    )]);
    let triggers = vec![ChannelKind::BookDelta, ChannelKind::BookSnapshot, ChannelKind::Trade];
    let delta1 = book_delta(&book, 1, 1_000_000_000, "100.0", "101.0");
    let gap = degraded(
        book_delta(&book, 2, 2_000_000_000, "99.0", "101.0"),
        QualityStatus::Gap,
        "book bridge sequence gap",
    );
    let snapshot = book_snapshot(&snapshot_binding, 3, 3_000_000_000, "100.0", "101.0");
    let during_untrusted = trade(&spot_trade, 2, 2_500_000_000, "100.5");
    let delta_after = book_delta(&book, 4, 4_000_000_000, "100.5", "101.5");
    let frames = vec![
        cut_frame(&cut(1_000_000_000, "100", "101", Some("100.5"), 1), &[delta1], 1),
        cut_frame(&cut(2_000_000_000, "99", "101", Some("100.5"), 2), &[gap], 2),
        cut_frame(&cut(2_500_000_000, "100", "101", Some("100.5"), 2), &[during_untrusted], 2),
        cut_frame(&cut(3_000_000_000, "100", "101", Some("100.5"), 3), &[snapshot], 3),
        cut_frame(&cut(4_000_000_000, "100.5", "101.5", Some("100.5"), 4), &[delta_after], 4),
    ];
    let config = worker_config(
        &dir, "127.0.0.1:0", &boot, &token, &bindings, &calc_plan, &rules, &triggers,
        Product::Spot,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut config_value = read_json(&config);
    config_value = config_value.set("service_addr", Json::str(addr));
    write_json(&config, &config_value);
    let stub = scripted_stub(
        listener, token.clone(), boot.clone(), capability_frames(&bindings), frames,
    );
    let output = run_worker(&config, &dir.join("trace"));
    assert!(output.status.success(), "worker failed: {}", String::from_utf8_lossy(&output.stderr));
    let proposals = stub.join().unwrap();
    let report = read_json(&dir.join("worker-report.json"));
    let quality = report.get("quality").expect("quality report");
    assert_eq!(quality.int_field("gaps_observed").unwrap(), 1);
    assert!(quality.int_field("repair_events").unwrap() >= 1);
    // Exactly the first pre-gap step and the final fresh-delta step may place an order. The
    // gap step must be gated and the stale cached best_bid_qty=2 must not be readable there.
    let order_prices = |items: &[Json]| -> Vec<String> {
        items.iter().filter_map(|proposal| {
            let actions = proposal.get("proposal")?.get("actions")?.as_array()?;
            actions.iter().find(|action| action.str_field("kind").ok() == Some("PLACE_IOC"))?
                .str_field("price").ok().map(str::to_string)
        }).collect()
    };
    assert_eq!(order_prices(&proposals), vec!["101", "101.5"], "proposals={:?}", proposals);
    assert!(proposals.iter().all(|proposal| {
        !proposal.get("proposal").and_then(|p| p.get("trigger_key"))
            .and_then(|k| k.str_field("canonical_occurrence_key").ok())
            .unwrap_or("").contains("delta:2")
    }), "the gap step must not publish any proposal");
    assert!(proposals.iter().all(|proposal| {
        !proposal.get("proposal").and_then(|p| p.get("trigger_key"))
            .and_then(|k| k.str_field("canonical_occurrence_key").ok())
            .unwrap_or("").contains("trade:2")
    }), "the trade trigger during the untrusted book must not read the stale cached fact");
    assert!(quality.int_field("gated_decision_steps").unwrap() >= 1);
    assert!(quality.int_field("suppressed_actions").unwrap() >= 1);
}


#[test]
fn trade_history_gap_is_unrecoverable_from_a_new_snapshot_and_blocks_new_risk() {
    let dir = work_dir("trade-gap");
    let token = "r1-trade-token".to_string();
    let boot = "r1-trade-boot".to_string();
    let book = data_binding(
        "spot-book",
        SPOT,
        Product::Spot,
        ChannelKind::BookDelta,
        &["best_bid", "best_ask", "mid", "spread"],
    );
    let mut book_snapshot_binding = data_binding(
        "spot-book-snapshot",
        SPOT,
        Product::Spot,
        ChannelKind::BookSnapshot,
        &["best_bid", "best_ask", "mid", "spread"],
    );
    book_snapshot_binding.freshness_ns = 10_000_000_000;
    let mut spot_trade = data_binding(
        "spot-trade",
        SPOT,
        Product::Spot,
        ChannelKind::Trade,
        &["last_trade_price"],
    );
    spot_trade.freshness_ns = 10_000_000_000;
    let bindings = vec![
        book.clone(),
        book_snapshot_binding.clone(),
        spot_trade.clone(),
    ];
    let calc_plan = plan(
        vec![
            instance(
                "ema",
                "ema.standard",
                Json::object().set("period", Json::int(3)),
                vec![("in".into(), "spot-trade", "last_trade_price")],
            ),
            instance(
                "spread",
                "spread",
                Json::object(),
                vec![
                    ("bid".into(), "spot-book", "best_bid"),
                    ("ask".into(), "spot-book", "best_ask"),
                ],
            ),
        ],
        vec![],
    );
    let rules = program(vec![
        buy_rule(
            "trade-ema",
            compare(component_operand("ema"), "GT", constant("100")),
        ),
        buy_rule(
            "stale-raw-trade",
            compare(raw_operand("spot-trade", "last_trade_price"), "GT", constant("100")),
        ),
        buy_rule(
            "book-spread-or-ema",
            Json::object().set("kind", Json::str("OR")).set("items", Json::array(vec![
                compare(component_operand("ema"), "GT", constant("100")),
                compare(component_operand("spread"), "GT", constant("0")),
            ])),
        ),
    ]);
    let triggers = vec![ChannelKind::Trade, ChannelKind::BookDelta, ChannelKind::BookSnapshot];
    let mut frames = Vec::new();
    for (index, price) in ["101.0", "102.0", "103.0", "104.0"].iter().enumerate() {
        let sequence = (index + 1) as u64;
        let at = sequence as i64 * 1_000_000_000;
        frames.push(cut_frame(
            &cut(at, "100", "101", Some(price), sequence),
            &[trade(&spot_trade, sequence, at, price)],
            sequence,
        ));
    }
    // Missing trade occurrence: cannot be reconstructed from book state.
    let gap = degraded(
        trade(&spot_trade, 5, 5_000_000_000, "150.0"),
        QualityStatus::Gap,
        "trade occurrence missing (delivery gap)",
    );
    frames.push(cut_frame(
        &cut(5_000_000_000, "100", "101", Some("104.0"), 5),
        &[gap],
        5,
    ));
    // A correct book snapshot repairs the current-book family only.
    let snapshot = book_snapshot(&book_snapshot_binding, 6, 6_000_000_000, "100", "101");
    frames.push(cut_frame(
        &cut(6_000_000_000, "100", "101", Some("104.0"), 6),
        &[snapshot],
        6,
    ));
    // Post-gap complete facts: the independent book component keeps updating, but the
    // trade-history dependent rule must not create new risk.
    let trade_after = trade(&spot_trade, 7, 7_000_000_000, "151.0");
    let book_after = book_delta(&book, 8, 8_000_000_000, "100.5", "101");
    frames.push(cut_frame(
        &cut(7_000_000_000, "100", "101", Some("151.0"), 7),
        &[trade_after],
        7,
    ));
    frames.push(cut_frame(
        &cut(8_000_000_000, "100.5", "101", Some("151.0"), 8),
        &[book_after],
        8,
    ));
    let partial = degraded(trade(&spot_trade, 9, 9_000_000_000, "177"), QualityStatus::Partial, "bounded_reconstruction");
    frames.push(cut_frame(&cut(9_000_000_000, "100.5", "101", Some("177"), 9), &[partial], 9));

    let config = worker_config(
        &dir,
        "127.0.0.1:0",
        &boot,
        &token,
        &bindings,
        &calc_plan,
        &rules,
        &triggers,
        Product::Spot,
    );
    // Replay the exact normalized facts supplied to the process Worker. Only the
    // post-GAP triggers are compared; the archive contains no pre-snapshot book.
    use myrmeon_runtime::backtest::{BacktestConfig, run_plan, PlanDriverBoundary, PlanExecutionModel};
    use myrmeon_runtime::historical_adapter::{HistoricalFormat, HistoricalFeedConfig};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut replay = BacktestConfig::load(&root.join("evidence/mc-replay/configs/mc-b-ema-spread.json")).unwrap();
    replay.manifest = myrmeon_core::strategy::StrategyManifest::component_plan_manifest(
        &replay.strategy_id, &replay.strategy_version, calc_plan.clone(), bindings.clone(),
        triggers.clone(), Product::Spot, replay.authorized_capabilities.clone(), &registry()).unwrap();
    replay.component_plan = Some(calc_plan.clone());
    replay.program = rules.clone();
    replay.decision_triggers = triggers.clone();
    replay.source_bindings = bindings.clone();
    replay.venue = SPOT.to_string();
    replay.instrument = book.instrument.as_str().into();
    replay.data_quality_policy.accept_incomplete = true;
    replay.historical_feeds = bindings.iter().map(|binding| {
        let path = dir.join(format!("{}.jsonl", binding.alias));
        let mut rows = String::new();
        for frame in &frames {
            for row in frame.get("events").unwrap().as_array().unwrap() {
                if NormalizedMarketEvent::from_json(row).unwrap().binding == *binding {
                    rows.push_str(&row.canonical_string()); rows.push('\n');
                }
            }
        }
        std::fs::write(&path, rows).unwrap();
        HistoricalFeedConfig { path, binding: binding.clone(), format: HistoricalFormat::NormalizedMarketEventJsonl,
            provenance: "mc-fixture".into(), rules_version: "rules/1".into(), dataset_instrument: None,
            expected_evidence_origin: None }
    }).collect();
    let historical = run_plan(&replay, myrmeon_core::ids::Mode::Backtest, PlanExecutionModel::NoExecution,
        PlanDriverBoundary::Backtest).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut config_value = read_json(&config);
    config_value = config_value.set("service_addr", Json::str(addr));
    write_json(&config, &config_value);
    let stub = scripted_stub(
        listener,
        token.clone(),
        boot.clone(),
        capability_frames(&bindings),
        frames,
    );
    let output = run_worker(&config, &dir.join("trace"));
    assert!(
        output.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    let report = read_json(&dir.join("worker-report.json"));
    let quality = report.get("quality").expect("quality report");
    assert_eq!(quality.int_field("gaps_observed").unwrap(), 1);
    assert_eq!(
        quality
            .get("instance_states")
            .and_then(|states| states.str_field("ema").ok())
            .unwrap(),
        "UNRECOVERABLE",
        "missing trade history can never be repaired by a snapshot"
    );
    assert_eq!(
        quality
            .get("channel_states")
            .and_then(|states| states.str_field("TRADE").ok())
            .unwrap(),
        "UNRECOVERABLE"
    );
    // The independent book component was never affected by the trade gap. It is either not
    // listed (no quality fact ever touched it) or explicitly RECOVERED, never blocked.
    let spread_state = quality
        .get("instance_states")
        .and_then(|states| states.str_field("spread").ok())
        .map(str::to_string);
    assert!(
        spread_state.is_none() || spread_state.as_deref() == Some("RECOVERED"),
        "the book component is independent and stays healthy: {spread_state:?}"
    );
    assert!(!quality.bool_field("decision_ready").unwrap());
    assert_eq!(report.str_field("status").unwrap(), "NOT_READY");
    let gate = quality.get("gate").expect("gate reason");
    assert_eq!(
        gate.str_field("reason").unwrap(),
        "QUALITY_DEPENDENCY_NOT_READY"
    );
    assert!(gate
        .str_field("required_action")
        .unwrap()
        .contains("equivalent replay"));
    assert_eq!(quality.int_field("gated_decision_steps").unwrap(), 0,
        "no unrelated rule or observed point sample taints the execution book");
    assert!(
        reports_component_calls(&report, "spread") >= 1,
        "independent book component continues to be called after the trade gap"
    );
    assert_eq!(
        reports_component_calls(&report, "ema"),
        5,
        "the trade component still applies every post-gap occurrence it does have (no skip)"
    );
    let records = trace_records(&dir.join("trace"));
    let intents: Vec<_> = records.iter().filter(|r| r.str_field("kind").ok() == Some("INTENT")).collect();
    assert_eq!(intents.len(), proposals.len());
    let post_gap: Vec<_> = intents.iter().filter(|r| r.int_field("ordinal").unwrap() >= 5).collect();
    assert_eq!(post_gap.len(), 3);
    assert_eq!(quality.int_field("partial_observed").unwrap(), 1);
    assert!(!historical.intent_trace[8].bool_field("decision").unwrap());
    // Snapshot: the pre-GAP raw trade is unavailable even within its freshness window.
    // New trade: its actual price is visible. New book: raw trade plus TRUE OR UNKNOWN.
    for ((step, expected), intent) in [(6, 0), (7, 1), (8, 2)].into_iter().zip(post_gap) {
        assert_eq!(intent.int_field("ordinal").unwrap(), step as i64);
        let paper = intent.get("actions").unwrap().as_array().unwrap();
        let replay = historical.intent_trace[step - 1].get("actions").unwrap().as_array().unwrap();
        for actions in [paper, replay] {
            assert_eq!(actions.iter().filter(|a| a.str_field("kind").unwrap() == "PLACE_IOC").count(), expected);
        }
        for (p, r) in paper.iter().zip(replay) {
            assert_eq!(p.str_field("kind").unwrap(), r.str_field("kind").unwrap());
            if p.str_field("kind").unwrap() == "PLACE_IOC" {
                for field in ["side", "venue", "instrument", "price"] {
                    assert_eq!(p.str_field(field).unwrap(), r.str_field(field).unwrap());
                }
            }
        }
    }
    // Evidence.
    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evidence")
        .join("r1-market");
    std::fs::create_dir_all(&evidence).unwrap();
    let _ = std::fs::copy(
        dir.join("worker-report.json"),
        evidence.join("i02-worker-trade-gap-report.json"),
    );
    let _ = std::fs::copy(
        dir.join("trace").join("worker-trace.jsonl"),
        evidence.join("i02-worker-trade-gap-trace.jsonl"),
    );
}

fn reports_component_calls(report: &Json, instance: &str) -> i64 {
    report
        .get("component_calls")
        .and_then(|calls| calls.int_field(instance).ok())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------------------
// Scenario 3: an unrelated declared source gap does not gate a healthy strategy.
// ---------------------------------------------------------------------------------------

#[test]
fn gap_on_an_unrelated_source_does_not_gate_a_healthy_strategy() {
    let dir = work_dir("unrelated-gap");
    let token = "r1-unrelated-token".to_string();
    let boot = "r1-unrelated-boot".to_string();
    let spot_observation = data_binding(
        "spot-obs",
        SPOT,
        Product::Spot,
        ChannelKind::Observation,
        &["close"],
    );
    let perp_funding = data_binding(
        "perp-funding",
        PERP,
        Product::Perpetual,
        ChannelKind::PerpFunding,
        &["funding_rate"],
    );
    let bindings = vec![spot_observation.clone(), perp_funding.clone()];
    let calc_plan = plan(
        vec![instance("funding", "funding_rate", Json::object(), vec![])],
        vec![],
    );
    let rules = program(vec![buy_rule(
        "funding-above",
        compare(
            raw_operand("perp-funding", "funding_rate"),
            "GT",
            constant("0.00005000"),
        ),
    )]);
    let triggers = vec![ChannelKind::PerpFunding];
    let observation_gap = degraded(
        observation(&spot_observation, 1, 1_000_000_000, "100.0"),
        QualityStatus::Gap,
        "unrelated observation delivery gap",
    );
    let funding_fact = funding(&perp_funding, 1, 2_000_000_000, "0.0001");
    let frames = vec![
        cut_frame(
            &cut(1_000_000_000, "100", "101", Some("100.0"), 1),
            &[observation_gap],
            1,
        ),
        cut_frame(
            &cut(2_000_000_000, "100", "101", Some("100.0"), 2),
            &[funding_fact],
            2,
        ),
    ];
    let config = worker_config(
        &dir,
        "127.0.0.1:0",
        &boot,
        &token,
        &bindings,
        &calc_plan,
        &rules,
        &triggers,
        Product::Spot,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut config_value = read_json(&config);
    config_value = config_value.set("service_addr", Json::str(addr));
    write_json(&config, &config_value);
    let stub = scripted_stub(
        listener,
        token,
        boot,
        capability_frames(&bindings),
        frames,
    );
    let output = run_worker(&config, &dir.join("trace"));
    assert!(
        output.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let proposals = stub.join().unwrap();
    let report = read_json(&dir.join("worker-report.json"));
    let quality = report.get("quality").expect("quality report");
    assert_eq!(quality.int_field("gaps_observed").unwrap(), 1);
    assert_eq!(
        quality
            .get("channel_states")
            .and_then(|states| states.str_field("OBSERVATION").ok())
            .unwrap(),
        "UNRECOVERABLE",
        "the unrelated source gap is still recorded honestly"
    );
    assert!(
        quality.bool_field("decision_ready").unwrap(),
        "an unrelated source gap must not gate the healthy decision path"
    );
    assert_eq!(quality.int_field("gated_decision_steps").unwrap(), 0);
    assert_eq!(
        proposals.len(),
        1,
        "the healthy funding decision was published"
    );
    assert_eq!(report.str_field("status").unwrap(), "READY");
    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("evidence")
        .join("r1-market");
    std::fs::create_dir_all(&evidence).unwrap();
    let _ = std::fs::copy(
        dir.join("worker-report.json"),
        evidence.join("i02-worker-unrelated-gap-report.json"),
    );
}

#[test]
fn a3_book_gap_restart_does_not_repair_recursive_ema_or_other_market() {
    let dir = work_dir("source-history-restart");
    let book = data_binding(
        "btc",
        SPOT,
        Product::Spot,
        ChannelKind::BookDelta,
        &["best_bid", "best_ask"],
    );
    let snap = data_binding(
        "btc-image",
        SPOT,
        Product::Spot,
        ChannelKind::BookSnapshot,
        &["best_bid", "best_ask"],
    );
    let mut eth = snap.clone();
    eth.alias = "eth-image".into();
    eth.instrument = myrmeon_core::ids::InstrumentId::new("ETHUSDT").unwrap();
    let bindings = vec![book.clone()];
    let calculation = plan(
        vec![
            instance(
                "spread",
                "spread",
                Json::object(),
                vec![
                    ("bid".into(), "btc", "best_bid"),
                    ("ask".into(), "btc", "best_ask"),
                ],
            ),
            instance(
                "ema",
                "ema.standard",
                Json::object().set("period", Json::int(3)),
                vec![("in".into(), "btc", "best_bid")],
            ),
        ],
        vec![],
    );
    let p = program(vec![buy_rule(
        "ema",
        compare(component_operand("ema"), "GT", constant("100")),
    )]);
    let config = worker_config(
        &dir,
        "127.0.0.1:0",
        "a3",
        "test",
        &bindings,
        &calculation,
        &p,
        &[ChannelKind::BookDelta],
        Product::Spot,
    );
    let run = |name: &str, frames: Vec<Json>| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        write_json(
            &config,
            &read_json(&config).set(
                "service_addr",
                Json::str(listener.local_addr().unwrap().to_string()),
            ),
        );
        let stub = scripted_stub(
            listener,
            "test".into(),
            "a3".into(),
            capability_frames(&[book.clone(), snap.clone(), eth.clone()]),
            frames,
        );
        let result = run_worker(&config, &dir.join(name));
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(stub.join().unwrap().is_empty());
        read_json(&dir.join("worker-report.json"))
    };
    let gap = degraded(
        book_delta(&book, 2, 2000, "99", "101"),
        QualityStatus::Gap,
        "missing update",
    );
    let bad = run(
        "observed",
        vec![cut_frame(
            &cut(2000, "99", "101", Some("100"), 2),
            &[gap],
            2,
        )],
    );
    let states = |r: &Json| {
        r.get("quality")
            .unwrap()
            .get("instance_states")
            .unwrap()
            .clone()
    };
    assert_eq!(states(&bad).str_field("ema").unwrap(), "UNRECOVERABLE");
    let mut eth_cut = cut(3000, "199", "201", Some("200"), 3);
    eth_cut.instrument = eth.instrument.clone();
    eth_cut.cut_ref.scope = myrmeon_core::ids::ScopeId::new(format!("{}-ETHUSDT", SPOT)).unwrap();
    let foreign = run(
        "restart-eth",
        vec![cut_frame(
            &eth_cut,
            &[book_snapshot(&eth, 3, 3000, "199", "201")],
            3,
        )],
    );
    assert_eq!(states(&foreign).str_field("spread").unwrap(), "NOT_READY");
    let own = run(
        "restart-btc",
        vec![cut_frame(
            &cut(4000, "99", "101", Some("100"), 4),
            &[book_snapshot(&snap, 4, 4000, "99", "101")],
            4,
        )],
    );
    assert_eq!(states(&own).str_field("spread").unwrap(), "RECOVERED");
    assert_eq!(states(&own).str_field("ema").unwrap(), "UNRECOVERABLE");
    assert_eq!(own.int_field("events_applied").unwrap(), 0);
    let quality = own.get("quality").unwrap();
    assert_eq!(quality.get("alias_states").unwrap().str_field("btc").unwrap(), "RECOVERED");
    assert!(!quality.bool_field("decision_ready").unwrap());
    println!("A3 actual worker starts=3 ETH snapshot spread=NOT_READY BTC snapshot spread=RECOVERED recursive_EMA=UNRECOVERABLE");
}

#[cfg(feature = "candle")]
#[test]
fn candle_book_delta_training_crosses_old_spot_limit_and_requires_actual_history() {
    use myrmeon_core::event::Level;
    use myrmeon_runtime::market_adapter::CowBook;

    let book = data_binding("spot-book", SPOT, Product::Spot, ChannelKind::BookDelta, &["best_bid"]);
    let mut snapshot = book.clone();
    snapshot.alias = "spot-book-snapshot".into();
    snapshot.channel = ChannelKind::BookSnapshot;
    let calculation = plan(
        vec![instance(
            "forecast",
            "online.candle",
            Json::object()
                .set("horizon_events", Json::int(2))
                .set("batch_size", Json::int(1))
                .set("initialization", Json::str("zero"))
                .set("learning_rate", Json::str("0.002")),
            vec![
                ("sample".into(), "spot-book", "best_bid"),
                ("label".into(), "spot-book", "best_bid"),
                ("f1".into(), "spot-book", "best_bid"),
            ],
        )],
        vec![],
    );
    let p = program(vec![buy_rule(
        "forecast",
        compare(component_operand("forecast"), "GT", constant("100")),
    )]);
    let mut ladder = CowBook::for_wire_protocol(Some("binance-spot"));
    let asks = levels("90", "102").1;
    let initial_bids: Vec<_> = (0..4088)
        .map(|i| Level { price: Price::from_raw(9_000_000_000 + i), qty: Qty::parse("1").unwrap() })
        .collect();
    ladder.apply_snapshot(&initial_bids, &asks).unwrap();
    let mut full = Vec::new();
    let mut with_gap = Vec::new();
    for n in 1..=16 {
        let bid = format!("100.{:02}", n);
        let at = n as i64 * 1_000_000_000;
        let delta = book_delta(&book, n, at, &bid, "102");
        let MarketPayload::Book { bids, asks, .. } = &delta.payload else { unreachable!() };
        let version = ladder.apply_delta(bids, asks).unwrap();
        assert_eq!(version.book_level_count(0), 4088 + n as usize);
        let (top, _) = CowBook::cut_levels(&version, 1);
        assert_eq!(top[0].price, Price::parse(&bid).unwrap());
        let pinned_cut = cut(at, &bid, "102", Some("100"), n);
        full.push(cut_frame(&pinned_cut, &[delta.clone()], n));
        let gap_event = match n {
            9 => degraded(delta, QualityStatus::Gap, "missing depth update"),
            10 => book_snapshot(&snapshot, n, at, &bid, "102"),
            _ => delta,
        };
        with_gap.push(cut_frame(&pinned_cut, &[gap_event], n));
    }
    let run = |name, frames| {
        let dir = work_dir(name);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = worker_config(
            &dir,
            &listener.local_addr().unwrap().to_string(),
            name,
            "test",
            std::slice::from_ref(&book),
            &calculation,
            &p,
            &[ChannelKind::BookDelta],
            Product::Spot,
        );
        let stub = scripted_stub(listener, "test".into(), name.into(),
            capability_frames(&[book.clone(), snapshot.clone()]), frames);
        let trace_dir = dir.join("trace");
        let result = run_worker(&config, &trace_dir);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        for proposal in stub.join().unwrap() {
            let proposal = protocol::proposal_from(&proposal).unwrap();
            assert!(proposal.actions.iter().all(|action| matches!(action, myrmeon_core::event::Action::NoOrder)));
        }
        (read_json(&dir.join("worker-report.json")), trace_records(&trace_dir))
    };
    let (_, replay) = run("candle-complete-history", full);
    let (gap_report, gap_trace) = run("candle-missing-history", with_gap);
    let diagnostics = |trace: &[Json], event| {
        trace.iter().find(|row| row.int_field("ordinal").ok() == Some(event)).unwrap()
            .get("component_diagnostics").unwrap().get("forecast").unwrap().clone()
    };
    let before = diagnostics(&replay, 8);
    let after = diagnostics(&replay, 16);
    assert!(before.int_field("label_rows_trained").unwrap() > 0);
    for metric in ["label_rows_trained", "optimizer_step", "inferences_this_process"] {
        assert!(after.int_field(metric).unwrap() > before.int_field(metric).unwrap(), "{metric}");
    }
    assert_eq!(after.int_field("quality_resets").unwrap(), 0);
    assert_eq!(after.get("last_fit_layers_changed"), Some(&Json::array(vec![Json::Bool(true)])));
    let quality = gap_report.get("quality").unwrap();
    assert_eq!(quality.get("alias_states").unwrap().str_field("spot-book").unwrap(), "RECOVERED");
    assert_eq!(quality.get("instance_states").unwrap().str_field("forecast").unwrap(), "UNRECOVERABLE");
    assert_eq!(gap_report.int_field("events_applied").unwrap(), 14);
    let gap_before = diagnostics(&gap_trace, 8).int_field("label_rows_trained").unwrap();
    let gap_after = diagnostics(&gap_trace, 16).int_field("label_rows_trained").unwrap();
    assert!(gap_before > 0);
    assert_eq!(gap_before, gap_after);
    println!("Candle crossed 4096 bids: complete history trained labels {} -> {}; missing history {} -> {}",
        before.int_field("label_rows_trained").unwrap(), after.int_field("label_rows_trained").unwrap(),
        gap_before, gap_after);
}

#[test]
fn m06_foreign_funding_trigger_cannot_supply_the_spot_order_price() {
    let dir = work_dir("m06-price");
    let boot = "m06-boot";
    let token = "m06-token";
    let binding = data_binding(
        "funding",
        PERP,
        Product::Perpetual,
        ChannelKind::PerpFunding,
        &["funding_rate"],
    );
    let bindings = vec![binding.clone()];
    let plan = plan(
        vec![instance("fund", "funding_rate", Json::object(), vec![])],
        vec![],
    );
    let rules = program(vec![buy_rule(
        "buy-spot",
        compare(
            raw_operand("funding", "funding_rate"),
            "GT",
            constant("0.00005"),
        ),
    )]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = worker_config(
        &dir,
        &listener.local_addr().unwrap().to_string(),
        boot,
        token,
        &bindings,
        &plan,
        &rules,
        &[ChannelKind::PerpFunding],
        Product::Spot,
    );
    let spot = cut(2_000_000_000, "100", "101", Some("100"), 20);
    let mut frames = Vec::new();
    for n in 1..=3 {
        let at = n * 1_000_000_000;
        let event = funding(&binding, n as u64, at, "0.0001");
        let mut foreign = cut(at, "898", "899", Some("899"), n as u64);
        foreign.venue = binding.venue.clone();
        foreign.cut_ref.scope =
            myrmeon_core::ids::ScopeId::new(format!("{}-{}", PERP, INSTRUMENT)).unwrap();
        let mut frame =
            cut_frame(&foreign, &[event], n as u64).set("source_product", Json::str("PERP"));
        if n != 2 {
            frame = frame
                .set("execution_product", Json::str("SPOT"))
                .set("execution_book", spot.to_json());
        }
        frames.push(frame);
    }
    let stub = scripted_stub(
        listener,
        token.into(),
        boot.into(),
        capability_frames(&bindings),
        frames,
    );
    let out = run_worker(&config, &dir.join("trace"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let proposals = stub.join().unwrap();
    assert_eq!(proposals.len(), 1);
    let proposal = protocol::proposal_from(&proposals[0]).unwrap();
    assert_eq!(
        proposal.dependencies,
        vec![protocol::execution_price_ref(&spot, Product::Spot)]
    );
    assert_eq!(
        proposal.cut_ref.scope.as_str(),
        format!("{}-{}", PERP, INSTRUMENT)
    );
    assert!(
        matches!(&proposal.actions[..], [myrmeon_core::event::Action::PlaceIoc {price, product:Product::Spot, ..}] if *price==Price::parse("101").unwrap())
    );
    println!("M06 actual Worker foreign_ask=899 future_pin_orders=0 missing_pin_orders=0 valid_spot_ask=101 orders=1 exact_dependency={}",protocol::execution_price_ref(&spot,Product::Spot).hex());
}

// Run the actual Worker binary over its normal IPC decoder. The stub is not a
// Service admission test: its job is to exercise absent/valid/expired/future pins.
#[test]
fn execution_deadline_typed_trade_cannot_revive_cached_cut() {
    let dir = work_dir("typed-execution-deadline");
    let boot = "typed-deadline-boot";
    let token = "typed-deadline-token";
    let book_binding = data_binding("spot-book", SPOT, Product::Spot,
        ChannelKind::BookSnapshot, &["best_bid", "best_ask"]);
    let mut trade_binding = data_binding("spot-trade", SPOT, Product::Spot,
        ChannelKind::Trade, &["last_trade_price"]);
    trade_binding.freshness_ns = 10_000_000_000;
    let bindings = vec![book_binding.clone(), trade_binding.clone()];
    let calculation = plan(vec![instance("ema", "ema.standard",
        Json::object().set("period", Json::int(3)),
        vec![("in".into(), "spot-trade", "last_trade_price")])], vec![]);
    let rules = program(vec![buy_rule("buy", compare(
        raw_operand("spot-trade", "last_trade_price"), "GT", constant("0")))]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = worker_config(&dir, &listener.local_addr().unwrap().to_string(), boot,
        token, &bindings, &calculation, &rules, &[ChannelKind::Trade], Product::Spot);
    let t = 1_000_000_000i64;
    let mut book = cut(t, "100", "101", Some("100"), 1);
    let book_event = book_snapshot(&book_binding, 1, t, "100", "101");
    book.cut_ref.source_identity = book_event.native_occurrence_id.clone();
    book.cut_ref.source_generation = book_event.source_generation;
    book.cut_ref.original_deadline_ns = t + 10;
    let mut frames = vec![cut_frame(&book, &[book_event], 0)];
    let future = cut(t + 14, "120", "121", Some("120"), 20);
    // A valid cached carrier alone is not sufficient. The explicit pin must also
    // be visible at the actual observation, including the inclusive expiry boundary.
    for (i, (dt, pin)) in [(5,None),(6,Some(&book)),(10,Some(&book)),
        (11,None),(12,Some(&book)),(13,Some(&future))].into_iter().enumerate() {
        let event = trade(&trade_binding, (i + 2) as u64, t + dt, "105");
        let mut frame = protocol::market_event(&[event], Some(&book.cut_ref), Some(account_json(i as u64)));
        if let Some(price_book) = pin {
            frame = frame.set("execution_product", Json::str("SPOT"))
                .set("execution_book", price_book.to_json());
        }
        frames.push(frame);
    }
    let mut fresh = cut(t + 20, "110", "111", Some("110"), 8);
    let fresh_event = book_snapshot(&book_binding, 8, t + 20, "110", "111");
    fresh.cut_ref.source_identity = fresh_event.native_occurrence_id.clone();
    fresh.cut_ref.source_generation = fresh_event.source_generation;
    fresh.cut_ref.original_deadline_ns = t + 30;
    frames.push(cut_frame(&fresh, &[fresh_event], 7));
    frames.push(protocol::market_event(&[trade(&trade_binding, 9, t + 21, "105")],
        Some(&fresh.cut_ref), Some(account_json(8)))
        .set("execution_product", Json::str("SPOT")).set("execution_book", fresh.to_json()));
    let stub = scripted_stub(listener, token.into(), boot.into(), capability_frames(&bindings), frames);
    let output = run_worker(&config, &dir.join("trace"));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let proposals = stub.join().unwrap();
    let placements: Vec<_> = proposals.iter().map(|m| protocol::proposal_from(m).unwrap())
        .filter(|p| p.actions.iter().any(myrmeon_core::event::Action::is_placement)).collect();
    assert_eq!(placements.len(), 3);
    for (proposal, price_book, price) in [(&placements[0],&book,"101"),
        (&placements[1],&book,"101"),(&placements[2],&fresh,"111")] {
        assert_eq!(proposal.dependencies, vec![protocol::execution_price_ref(price_book, Product::Spot)]);
        assert!(matches!(&proposal.actions[..], [myrmeon_core::event::Action::PlaceIoc {price: p,..}]
            if *p == Price::parse(price).unwrap()));
    }
    let records = trace_records(&dir.join("trace"));
    let typed: Vec<_> = records.iter().filter(|r| r.str_field("kind").ok() == Some("TYPED_EVENT")).collect();
    assert_eq!(typed.len(), 7);
    for (record,(dt, expected)) in typed.iter().zip([(5,None),(6,Some(&book)),(10,Some(&book)),
        (11,None),(12,None),(13,None),(21,Some(&fresh))]) {
        assert_eq!(record.int_field("execution_observed_ns").unwrap(), t + dt);
        assert_eq!(record.int_field("events_applied").unwrap(), 1);
        let reference = expected.map_or(Json::Null, |b| Json::str(protocol::execution_price_ref(b,Product::Spot).hex()));
        assert_eq!(record.get("execution_price_ref"), Some(&reference));
    }
    assert_eq!(reports_component_calls(&read_json(&dir.join("worker-report.json")), "ema"), 7,
        "missing execution evidence must not suppress the independent trade calculation");
}
