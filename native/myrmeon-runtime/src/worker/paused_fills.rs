//! Explicit, reviewed, side-effect-free PAPER callbacks for the controlled
//! Worker. The callback is a separate contract from component-plan recovery.
//! No name, manifest flag, control message or code digest alone opts it in.
use super::*;
use myrmeon_core::strategy::{CmpOp, RuleAction};

const SOURCE: &[u8] = include_bytes!("../../../../tools/research/paused_fill_count.py");
const HOST: &[u8] = include_bytes!("../../../../tools/research/myrmeon_callback_host.py");
const SDK: &[u8] = include_bytes!("../../../../tools/research/myrmeon_strategy.py");

// Reviewed Windows SDK example. A different build requires a new review,
// even with the same strategy name and outputs. No runtime pin override.
const RUST_BINARY: &str = "4d92a4793a59eb9d36e4ffb75fd1c3675d80c53d9fc4bb16c5f4de843494513c";
const RUST_SIZE: u64 = 680960;

fn rust_selected() -> bool {
    std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT").is_some_and(|root| {
        PathBuf::from(root)
            .join("fixture-rust-fills")
            .try_exists()
            .unwrap_or(true)
    })
}

fn invalid() -> EconError {
    EconError::Conflict {
        what: "PAUSED_FILL_POLICY_MISMATCH",
    }
}

fn partial_profile() -> bool {
    std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT")
        .is_some_and(|root| PathBuf::from(root).join("fixture-partial").is_file())
}

pub(crate) fn policy() -> Json {
    policy_for(partial_profile())
}

pub(crate) fn policy_for(partial: bool) -> Json {
    callback_policy(partial, rust_selected())
}

fn callback_policy(partial: bool, rust: bool) -> Json {
    if rust && partial {
        return Json::object()
            .set("policy", Json::str("myrmeon-paper-rust-fills/1"))
            .set("source_sha256", Json::str(RUST_BINARY));
    }
    let version = if partial {
        "myrmeon-paper-fills/2"
    } else {
        "myrmeon-paper-fills/1"
    };
    Json::object()
        .set("policy", Json::str(version))
        .set("source_sha256", Json::str(Digest::of(SOURCE).hex()))
}

fn reviewed_action(spec: &myrmeon_core::strategy::custom::Spec) -> bool {
    spec.external()
        && spec.events
        && spec.name == "paused_fills"
        && spec.version == 1
        && (if spec.rust_process {
            spec.digest.hex() == RUST_BINARY
        } else {
            spec.digest == Digest::of(SOURCE)
        })
        && spec.inputs == BTreeMap::from([("bid".into(), Operand::BestBid)])
        && spec.outputs == BTreeSet::from(["count".into()])
}

fn reviewed_close(condition: &Expr, partial: bool) -> bool {
    let fixed = |value| Operand::Const(Cash::parse(value).unwrap().raw());
    let equal = |left, value| Expr::Compare {
        left,
        op: CmpOp::Eq,
        right: fixed(value),
    };
    let expected = |count| {
        Expr::And(vec![
            equal(Operand::BestBid, "100.5"),
            equal(Operand::StrategyOutput("count".into()), count),
        ])
    };
    *condition == expected("3") || (!partial && *condition == expected("2"))
}

fn spec_is_reviewed(program: &Program) -> bool {
    let [first, starter, buy, close] = program.rules.as_slice() else {
        return false;
    };
    if !program.custom().is_some_and(|spec| {
        reviewed_action(spec)
            && spec.rust_process == rust_selected()
            && (!spec.rust_process || partial_profile())
    }) {
        return false;
    }
    let fixed = |value| Operand::Const(Cash::parse(value).unwrap().raw());
    let compare = |left, op, value| Expr::Compare {
        left,
        op,
        right: fixed(value),
    };
    let target = |value| RuleAction::TargetPosition {
        quantity: fixed(value),
        price_offset_bps: 0,
    };
    let at_bid = |price| compare(Operand::BestBid, CmpOp::Eq, price);
    first.id == "fill_counter"
        && first.when == Expr::Always
        && starter.id == "starter"
        && starter.action == target("0.4")
        && starter.when
            == Expr::And(vec![
                at_bid("100"),
                compare(Operand::CashFree, CmpOp::Gt, "250"),
            ])
        && buy.id == "open"
        && buy.when == at_bid("100")
        && buy.action == target("1")
        && close.id == "close"
        && close.action == target("0")
        && reviewed_close(&close.when, partial_profile())
}

// Only a local, staged test profile beneath the disposable parent is eligible.
// The host also pins the actual executable through Windows process creation.
fn profile(rust: bool) -> Result<()> {
    let env = |key| std::env::var_os(key).map(PathBuf::from).ok_or_else(invalid);
    let canonical = |path: &Path| path.canonicalize().map_err(|_| invalid());
    let temp = canonical(&std::env::temp_dir())?;
    let root = canonical(&env("MYRMEON_PAPER_CALLBACK_ROOT")?)?;
    if !root.starts_with(&temp)
        || root == temp
        || root
            .join("operator-profile.json")
            .try_exists()
            .unwrap_or(true)
    {
        return Err(invalid());
    }
    let file = |name: &str| {
        let path = root.join(name);
        if !path.is_file() || canonical(&path)? != path {
            return Err(invalid());
        }
        Ok(path)
    };
    if rust != rust_selected() {
        return Err(invalid());
    }
    if rust {
        // Only the joint, partial, stopped-sibling test accepts this executable.
        for (name, expected) in [
            ("fixture-partial", b"".as_slice()),
            ("fixture-sibling-pending", b"between".as_slice()),
            ("fixture-rust-fills", RUST_BINARY.as_bytes()),
        ] {
            let path = file(name)?;
            if path.metadata().map_err(|_| invalid())?.len() != expected.len() as u64
                || std::fs::read(path).map_err(|_| invalid())? != expected
            {
                return Err(invalid());
            }
        }
        let exe = file(&format!("strategies/{RUST_BINARY}.exe"))?;
        if exe.metadata().map_err(|_| invalid())?.len() != RUST_SIZE
            || Digest::of(&std::fs::read(exe).map_err(|_| invalid())?).hex() != RUST_BINARY
        {
            return Err(invalid());
        }
        return Ok(());
    }
    let interpreter = env("MYRMEON_TEST_PYTHON")?;
    if !interpreter.is_absolute() || !interpreter.is_file() {
        return Err(invalid());
    }
    let profile = jsonutil::load(&file("python-profile.json")?)?;
    profile.config_fields("test interpreter", &["python"])?;
    let python = Path::new(profile.str_field("python")?);
    if !python.is_absolute() || canonical(python)? != canonical(&interpreter)? {
        return Err(invalid());
    }
    for (name, bytes) in [
        ("program/tools/research/myrmeon_callback_host.py", HOST),
        ("program/tools/research/myrmeon_strategy.py", SDK),
        (
            &format!("strategies/{}.py", Digest::of(SOURCE).hex()),
            SOURCE,
        ),
    ] {
        let path = file(name)?;
        if path.metadata().map_err(|_| invalid())?.len() != bytes.len() as u64
            || std::fs::read(path).map_err(|_| invalid())? != bytes
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn reviewed(program: &Program, manifest: &StrategyManifest) -> bool {
    spec_is_reviewed(program)
        && manifest.mode_compat == ["BACKTEST", "PAPER"]
        && manifest.order_deadline_ns.is_some()
        && manifest.native_program_digest.is_none()
        && manifest
            .calculation_plan
            .as_ref()
            .is_some_and(|p| p.instances.is_empty())
        && program.verify(manifest).is_ok()
        && program
            .custom()
            .is_some_and(|spec| profile(spec.rust_process).is_ok())
}

pub(super) fn authorized(welcome: &Json, config: &WorkerConfig) -> bool {
    config.mode == Mode::Paper
        && config.engine_mode == "component-plan"
        && welcome
            .get("paused_observer")
            .and_then(|o| o.get("callback"))
            == Some(&policy())
        && (!config.program.custom().is_some_and(|s| s.rust_process)
            || welcome
                .get("paused_observer")
                .and_then(|o| o.get("coverage_policy"))
                .and_then(Json::as_str)
                == Some(managed_observer::SIBLING_COVERAGE))
        && welcome.str_field("program_digest") == Ok(&config.program.digest().hex())
        && welcome.str_field("manifest_digest") == Ok(&config.manifest.digest().hex())
        && reviewed(&config.program, &config.manifest)
}

// Only this feature-gated, explicitly enrolled callback can reach the
// barrier. A staged cut is one-way. No file can release it into a save.
fn interrupted_after(count: usize, memory: &Json, rust: bool) -> Result<()> {
    let root = PathBuf::from(std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT").ok_or_else(invalid)?);
    let request = root.join(format!("fixture-callback-stop-{count}"));
    if !request.try_exists().map_err(|_| invalid())? {
        return Ok(());
    }
    profile(rust)?;
    if !request.is_file() || request.metadata().map_err(|_| invalid())?.len() != 0 {
        return Err(invalid());
    }
    let marker = root.join("callback-interrupted.json");
    if marker.try_exists().map_err(|_| invalid())? {
        return Err(invalid());
    }
    jsonutil::save_durable(
        &marker,
        &Json::object()
            .set("worker_pid", Json::int(i64::from(std::process::id())))
            .set("processed", Json::int(count as i64))
            .set("memory", Json::str(Digest::of_json(memory).hex()))
            .set("sequence", Json::int(memory.int_field("sequence")?)),
    )?;
    let end = Instant::now() + Duration::from_secs(12);
    while Instant::now() < end && !root.join("fixture-callback-abort").is_file() {
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(EconError::Conflict {
        what: "CONTROLLED_CALLBACK_INTERRUPTED",
    })
}

// Check both sides of every order boundary before invoking the first callback.
// The observer has already checked the contiguous sequence and unique digests.
pub(super) fn check_layout(rows: &[Json], partial: bool) -> Result<()> {
    let first = if partial { 3 } else { 2 };
    if rows.len() != first + 2 {
        return Err(invalid());
    }
    let (a, b) = rows.split_at(first);
    let mut orders = BTreeSet::new();
    let mut trades = BTreeSet::new();
    for group in [a, b] {
        let (last, fills) = group.split_last().ok_or_else(invalid)?;
        let terminal = last.get("event").ok_or_else(invalid)?;
        let order = terminal.str_field("order_id")?;
        if terminal.str_field("kind")? != "ORDER_TERMINAL" || !orders.insert(order) {
            return Err(invalid());
        }
        for (index, row) in fills.iter().enumerate() {
            let event = row.get("event").ok_or_else(invalid)?;
            if event.str_field("kind")? != "FILL_APPLIED" || event.str_field("order_id")? != order {
                return Err(invalid());
            }
            if partial {
                let report = event.get("report").ok_or_else(invalid)?;
                let expected = if index + 1 == fills.len() {
                    "FILLED"
                } else {
                    "PARTIALLY_FILLED"
                };
                let trade = report.str_field("native_trade_id")?;
                if report.str_field("kind")? != expected
                    || trade.is_empty()
                    || !trades.insert(trade)
                {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

// Commit only a complete ordered delivery. No market evaluation runs here.
// A failed step retires this process and cannot make its local copy durable.
pub(super) fn deliver(engine: &mut WorkerEngine, message: &Json) -> Result<()> {
    let Some(batch) = message.get("paused_observations") else {
        return Ok(());
    };
    let Some(contract) = batch.get("contract").and_then(|c| c.get("callback")) else {
        return Ok(());
    };
    let WorkerEngine::Component(engine) = engine else {
        return Err(invalid());
    };
    let spec = engine.event_spec().ok_or_else(invalid)?.clone();
    if contract != &policy() || !reviewed_action(&spec) {
        return Err(invalid());
    }
    profile(spec.rust_process)?;
    if spec.rust_process
        && batch
            .get("contract")
            .and_then(|c| c.get("coverage_policy"))
            .and_then(Json::as_str)
            != Some(managed_observer::SIBLING_COVERAGE)
    {
        return Err(invalid());
    }
    let memory = engine.callback_memory.as_mut().ok_or_else(invalid)?;
    let mut candidate = memory.clone();
    let rows = jsonutil::array(batch, "rows")?;
    check_layout(rows, contract == &policy_for(true))?;
    if !candidate.str_field("state")?.is_empty()
        || candidate.int_field("sequence")?
            > batch
                .get("after")
                .ok_or_else(invalid)?
                .int_field("sequence")?
    {
        return Err(invalid());
    }
    for (processed, row) in rows.iter().enumerate() {
        interrupted_after(processed, &candidate, spec.rust_process)?;
        let event = row.get("event").ok_or_else(invalid)?;
        crate::python_worker::observe(&spec, true, &mut candidate, event)?;
    }
    *memory = candidate;
    interrupted_after(rows.len(), memory, spec.rust_process)
}

#[test]
fn paused_fills_partial_requires_three_for_the_first_sale() {
    for (threshold, whole, partial) in [
        ("1", false, false),
        ("2", true, false),
        ("3", true, true),
        ("4", false, false),
    ] {
        let condition = Expr::And(vec![
            Expr::Compare {
                left: Operand::BestBid,
                op: CmpOp::Eq,
                right: Operand::Const(Cash::parse("100.5").unwrap().raw()),
            },
            Expr::Compare {
                left: Operand::StrategyOutput("count".into()),
                op: CmpOp::Eq,
                right: Operand::Const(Cash::parse(threshold).unwrap().raw()),
            },
        ]);
        assert_eq!(reviewed_close(&condition, false), whole);
        assert_eq!(reviewed_close(&condition, true), partial);
    }
}

#[test]
fn paused_fills_layout_is_enrolled_before_the_first_report() {
    let row = |order: &str, kind: &str, trade: &str| {
        Json::object().set(
            "event",
            Json::object()
                .set("order_id", Json::str(order))
                .set(
                    "kind",
                    Json::str(if trade.is_empty() {
                        "ORDER_TERMINAL"
                    } else {
                        "FILL_APPLIED"
                    }),
                )
                .set(
                    "report",
                    Json::object()
                        .set("kind", Json::str(kind))
                        .set("native_trade_id", Json::str(trade)),
                ),
        )
    };
    let correct = [
        row("a", "PARTIALLY_FILLED", "1"),
        row("a", "FILLED", "2"),
        row("a", "", ""),
        row("b", "FILLED", "3"),
        row("b", "", ""),
    ];
    assert_ne!(policy_for(true), policy_for(false));
    assert!(check_layout(&correct, true).is_ok());
    assert!(check_layout(&correct, false).is_err());
    assert!(check_layout(&correct[1..], false).is_ok());
    assert!(check_layout(&correct[1..], true).is_err());
    for (i, bad) in [
        (0, row("a", "FILLED", "1")),
        (1, row("a", "FILLED", "1")),
        (1, row("b", "FILLED", "2")),
        (2, row("b", "", "")),
        (3, row("b", "PARTIALLY_FILLED", "3")),
        (4, row("a", "", "")),
    ] {
        let mut changed = correct.clone();
        changed[i] = bad;
        assert!(check_layout(&changed, true).is_err());
    }
}

#[test]
fn paused_fills_rust_binary_is_distinct_from_the_python_source() {
    let wire = r#"{"rules":[{"id":"fill_counter","when":{"kind":"ALWAYS"},"action":{
        "kind":"CUSTOM_STRATEGY","name":"paused_fills","language":"RUST_PROCESS","version":1,
        "source_sha256":"BINARY","events":true,"inputs":{"bid":{"kind":"BEST_BID"}},"outputs":["count"]
    }}]}"#.replace("BINARY", RUST_BINARY);
    let parsed = Program::from_json(&Json::parse(&wire).unwrap()).unwrap();
    let spec = parsed.custom().unwrap();
    assert!(reviewed_action(spec));
    assert!(!spec_is_reviewed(&parsed));
    let policy = callback_policy(true, true);
    assert_ne!(policy, callback_policy(true, false));
    assert_ne!(policy, callback_policy(false, true));
    assert_eq!(policy.str_field("source_sha256").unwrap(), RUST_BINARY);
    let mut changed = spec.clone();
    changed.rust_process = false;
    assert!(!reviewed_action(&changed));
    let mut changed = spec.clone();
    changed.digest = Digest::of(SOURCE);
    assert!(!reviewed_action(&changed));
    let mut changed = spec.clone();
    changed.events = false;
    assert!(!reviewed_action(&changed));
}

#[test]
fn paused_fills_requires_the_reviewed_event_contract_and_a_full_plan() {
    let wire = r#"{"rules":[{"id":"fill_counter","when":{"kind":"ALWAYS"},"action":{
        "kind":"CUSTOM_STRATEGY","name":"paused_fills","language":"PYTHON","version":1,
        "source_sha256":"SOURCE","events":true,"inputs":{"bid":{"kind":"BEST_BID"}},"outputs":["count"]
    }}]}"#.replace("SOURCE", &Digest::of(SOURCE).hex());
    let parsed = Program::from_json(&Json::parse(&wire).unwrap()).unwrap();
    let spec = parsed.custom().unwrap();
    assert!(reviewed_action(spec));
    assert!(!spec_is_reviewed(&parsed));
    let changes: [fn(&mut myrmeon_core::strategy::custom::Spec); 7] = [
        |s| s.digest = Digest::ZERO,
        |s| s.events = false,
        |s| s.rust_process = true,
        |s| s.inputs.clear(),
        |s| s.outputs.clear(),
        |s| s.version = 2,
        |s| s.name.push('2'),
    ];
    for change in changes {
        let mut other = spec.clone();
        change(&mut other);
        assert!(!reviewed_action(&other));
    }
}
