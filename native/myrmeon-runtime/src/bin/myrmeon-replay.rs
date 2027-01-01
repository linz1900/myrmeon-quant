//! myrmeon-replay: deterministic Backtest runner using the shared Rust kernel.
//!
//! The independent stdin-only local inspection and simulation commands
//! return 0 for a verified result (including a requested PREFIX), 1 on
//! refusal and 2 for usage. Only COMPLETE covers the full local tape.
//!
//! # Configured Backtest exit convention (I08)
//!
//! Completion is judged from the real `outcome.status` of the produced report, never
//! from determinism alone:
//!
//! | exit | meaning |
//! |------|---------|
//! | `0`  | `outcome.status == "COMPLETE"` — a complete, data-quality-accepted run. This is the ONLY success code. |
//! | `1`  | runtime/config failure with no usable report (no completion claim). |
//! | `2`  | usage error (unchanged). |
//! | `3`  | `outcome.status == "ABORTED"` (early termination, resource cap or non-determinism). The partial report is still printed on stdout and written to `--out`; it preserves the real computed input/time ranges and must never be presented as a complete result. |
//! | `4`  | data-quality refusal (`DATA_QUALITY_NOT_ACCEPTED`, fail closed): no performance result exists. A structured refusal record is written to `--out` stating `outcome.status = "REFUSED"` / `reason = "DATA_QUALITY_REFUSED"` and `complete = false`. |
//!
//! A caller must never derive "deploy/complete success" from exit `0` alone or from the
//! legacy `deterministic` field: it must read `outcome.status`. The MCP facade, the
//! durable task ledger and the batch runners in this candidate implement exactly that.
//!
//! The `--out` report for `ABORTED` is the real partial result: the shared kernel already
//! records `outcome.detail.aborted_runs`, `input` accounting and the real
//! `logical_time.first/last_available_at_ns` window of the data that was actually
//! consumed, so a consumer can retain the partial range instead of inventing success.

use myrmeon_core::error::EconError;
use myrmeon_core::json::Json;
use myrmeon_core::sha256;
use myrmeon_runtime::backtest;
use myrmeon_runtime::jsonutil;
use std::path::{Path, PathBuf};

/// Exit code: a real complete run (`outcome.status == COMPLETE`).
const EXIT_COMPLETE: i32 = 0;
/// Exit code: runtime/config failure (no report / cannot judge completion).
const EXIT_FAILED: i32 = 1;
/// Exit code: usage error.
const EXIT_USAGE: i32 = 2;
/// Exit code: aborted run with a preserved partial report.
const EXIT_ABORTED: i32 = 3;
/// Exit code: data-quality refusal (fail closed, no performance result).
const EXIT_DATA_QUALITY_REFUSED: i32 = 4;

const OUTCOME_COMPLETE: &str = "COMPLETE";
const OUTCOME_ABORTED: &str = "ABORTED";
const OUTCOME_REFUSED: &str = "REFUSED";
const DATA_QUALITY_PREFIX: &str = "DATA_QUALITY_NOT_ACCEPTED";

fn callback(spec:&myrmeon_core::strategy::custom::Spec, inputs:&myrmeon_core::strategy::custom::Inputs,
    time_ns:i64,trigger:myrmeon_core::ids::Digest) -> Result<myrmeon_core::strategy::custom::Outputs,EconError> {
    use std::io::{BufRead,Read,Write};
    use myrmeon_core::fixed::Cash;
    if spec.events {return Err(EconError::Unsupported("event callbacks require --strategy-profile"));}
    let invalid=||EconError::Unsupported("incomplete or invalid strategy callback response");
    let frame=Json::object().set("schema",Json::str("myrmeon-strategy-step/1"))
        .set("name",Json::str(&spec.name)).set("version",Json::int(spec.version))
        .set("source_sha256",Json::str(spec.digest.hex()))
        .set("time_ns",Json::str(time_ns.to_string()))
        .set("inputs",Json::Object(inputs.iter().map(|(k,v)|
            (k.clone(),Json::str(Cash::from_raw(*v).to_canonical()))).collect()));
    let id=myrmeon_core::ids::Digest::of_json(&frame.clone().set("trigger",Json::str(trigger.hex()))).hex();
    {
        let mut out=std::io::stdout().lock();
        writeln!(out,"{}",frame.set("id",Json::str(&id)).canonical_string())
            .and_then(|_|out.flush()).map_err(|_|invalid())?;
    }
    let mut line=String::new();
    std::io::stdin().lock().take(16385).read_line(&mut line).map_err(|_|invalid())?;
    if line.len()>16384 || !line.ends_with('\n'){return Err(invalid())}
    let reply=Json::parse(&line)?;
    reply.config_fields("strategy reply",&["id","outputs"])?;
    if reply.str_field("id")?!=id{return Err(invalid())}
    let values=reply.get("outputs").and_then(Json::as_object).ok_or_else(invalid)?;
    values.iter().map(|(key,v)|Ok((key.clone(),if *v==Json::Null {None}
        else {Some(Cash::parse(v.as_str().ok_or_else(invalid)?)?.raw())}))).collect()
}

fn main() {
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "--config FILE [--out FILE] | --check-config FILE | --research | --validate-local-table SHA256 | --local-market-capabilities SHA256 SCOPE [EXPECTED] | --run-local-market SHA256 SCOPE EXPECTED ID ACTION | --prepare-local-portfolio SHA256 SCOPE EXPECTED MODE VISIBLE_THEN_MEMBER [CLOCK_NS ...] | --settle-local-market SHA256 SCOPE EXPECTED ID MODE PRIOR_SHA256 [CLOCK_NS ...] AT_NS | --inspect-local-depth SHA256 < REQUEST | --simulate-local-depth SHA256 [COUNT] | --resume-local-depth SHA256 PRIOR_SHA256 [COUNT] | --stream-local-depth HEADER_SHA256 [CURSOR_SHA256] | --stream-local-worker WORKER_SHA256 HEADER_SHA256 [CURSOR_SHA256] | --audit-local-cash BINDING_SHA256 | --review-local-cash BINDING_SHA256") {
        return;
    }
    let explicit: Vec<_> = std::env::args_os().skip(1).collect();
    if explicit.first().is_some_and(|arg| arg == "--validate-local-table") {
        if explicit.len() != 2 {
            eprintln!("LOCAL_TABLE_USAGE");
            std::process::exit(EXIT_USAGE);
        }
        let pin = explicit[1].to_str().unwrap_or("");
        match myrmeon_runtime::local_depth::market_table::validate(std::io::stdin().lock(), pin) {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(_) => {
                eprintln!("LOCAL_TABLE_INVALID");
                std::process::exit(EXIT_FAILED);
            }
        }
        return;
    }
    if explicit.first().is_some_and(|arg| arg == "--local-market-capabilities"
        || arg == "--run-local-market" || arg == "--settle-local-market" || arg == "--prepare-local-portfolio") {
        use myrmeon_runtime::local_depth::catalog::{Access, Catalog, STALE};
        let query = explicit[0] == "--local-market-capabilities";
        let settle = explicit[0] == "--settle-local-market";
        let portfolio = explicit[0] == "--prepare-local-portfolio";
        if (query && !(3..=4).contains(&explicit.len()))
            || (settle && !(8..=1031).contains(&explicit.len()))
            || (portfolio && !(6..=1030).contains(&explicit.len()))
            || (!query && !settle && !portfolio && explicit.len() != 6)
        {
            eprintln!("LOCAL_MARKETS_USAGE");
            std::process::exit(EXIT_USAGE);
        }
        let result = (|| {
            let arg = |i: usize| explicit[i].to_str().ok_or(EconError::Unsupported("market argument"));
            let catalog = Catalog::read(std::io::stdin().lock(), arg(1)?, Access::parse(arg(2)?)?)?;
            if query {
                catalog.capabilities(if explicit.len() == 4 { Some(arg(3)?) } else { None }).cloned()
            } else if settle || portfolio {
                let start = if portfolio { 6 } else { 7 };
                let clocks = (start..explicit.len()).map(|i| {
                    let value = arg(i)?;
                    value.parse::<i64>().ok()
                        .filter(|ns| *ns >= 0 && ns.to_string() == value)
                        .ok_or(EconError::Unsupported("market delivery clock"))
                }).collect::<Result<Vec<_>, _>>()?;
                if portfolio {
                    if arg(5)? != "VISIBLE_THEN_MEMBER" {
                        return Err(EconError::Unsupported("portfolio tie order"));
                    }
                    catalog.portfolio(arg(3)?, arg(4)?, &clocks)
                } else {
                    catalog.settle(arg(3)?, arg(4)?, arg(5)?, arg(6)?, &clocks)
                }
            } else {
                catalog.run(arg(3)?, arg(4)?, arg(5)?)
            }
        })();
        match result {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(error) => {
                if matches!(error, EconError::Conflict { what: STALE }) {
                    eprintln!("LOCAL_MARKETS_STALE");
                } else {
                    eprintln!("LOCAL_MARKETS_INVALID");
                }
                std::process::exit(EXIT_FAILED);
            }
        }
        return;
    }
    if explicit.first().is_some_and(|arg| arg == "--audit-local-cash" || arg == "--review-local-cash") {
        let [_, pin] = explicit.as_slice() else {
            eprintln!("usage: myrmeon-replay (--audit-local-cash | --review-local-cash) BINDING_SHA256 < EVIDENCE");
            std::process::exit(EXIT_USAGE);
        };
        use myrmeon_runtime::local_depth::committed::{inspect_cut, review_cut};
        let input = std::io::stdin().lock();
        let pin = pin.to_str().unwrap_or_default();
        let result = if explicit[0] == "--review-local-cash" {
            review_cut(input, pin)
        } else {
            inspect_cut(input, pin)
        };
        match result {
            Ok(summary) => println!("{}", summary.canonical_string()),
            Err(_) => {
                eprintln!("LOCAL_CASH_AUDIT_REFUSED");
                std::process::exit(EXIT_FAILED);
            }
        }
        return;
    }
    if explicit.first().is_some_and(|arg| arg == "--stream-local-worker") {
        if !(3..=4).contains(&explicit.len()) {
            eprintln!("usage: myrmeon-replay --stream-local-worker WORKER_SHA256 HEADER_SHA256 [CURSOR_SHA256]");
            std::process::exit(EXIT_USAGE);
        }
        let result = myrmeon_runtime::local_depth::run_worker_stream(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            explicit[1].to_str().unwrap_or_default(),
            explicit[2].to_str().unwrap_or_default(),
            explicit.get(3).map(|arg| arg.to_str().unwrap_or_default()),
        );
        if let Err(err) = result {
            eprintln!("LOCAL_STREAM_REFUSED {err}");
            std::process::exit(EXIT_FAILED);
        }
        return;
    }
    if explicit.first().is_some_and(|arg| arg == "--stream-local-depth") {
        if !(2..=3).contains(&explicit.len()) {
            eprintln!("usage: myrmeon-replay --stream-local-depth HEADER_SHA256 [CURSOR_SHA256]");
            std::process::exit(EXIT_USAGE);
        }
        let result = myrmeon_runtime::local_depth::run_stream(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            explicit[1].to_str().unwrap_or_default(),
            explicit.get(2).map(|arg| arg.to_str().unwrap_or_default()),
        );
        if let Err(err) = result {
            eprintln!("LOCAL_STREAM_REFUSED {err}");
            std::process::exit(EXIT_FAILED);
        }
        return;
    }
    let resume = explicit.first().is_some_and(|arg| arg == "--resume-local-depth");
    if resume || explicit.first().is_some_and(|arg| arg == "--simulate-local-depth") {
        let required = if resume { 3 } else { 2 };
        if !(required..=required + 1).contains(&explicit.len()) {
            eprintln!("usage: myrmeon-replay --simulate-local-depth SHA256 [COUNT] | --resume-local-depth SHA256 PRIOR_SHA256 [COUNT]");
            std::process::exit(EXIT_USAGE);
        }
        let pin = explicit[1].to_str().unwrap_or_default();
        let prior = resume.then(|| explicit[2].to_str().unwrap_or_default());
        let count = explicit.get(required).map(|arg| {
            arg.to_str().and_then(|s| s.parse::<usize>().ok()).unwrap_or_else(|| {
                eprintln!("invalid local input count");
                std::process::exit(EXIT_USAGE);
            })
        });
        match myrmeon_runtime::local_depth::run_pinned(std::io::stdin().lock(), pin, prior, count) {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(err) => {
                eprintln!("LOCAL_CASH_REFUSED {err}");
                std::process::exit(EXIT_FAILED);
            }
        }
        return;
    }
    if explicit.first().is_some_and(|arg| arg == "--inspect-local-depth") {
        let [_, pin] = explicit.as_slice() else {
            eprintln!("usage: myrmeon-replay --inspect-local-depth SHA256 < REQUEST");
            std::process::exit(EXIT_USAGE);
        };
        match myrmeon_runtime::local_depth::inspect_reference(
            std::io::stdin().lock(), pin.to_str().unwrap_or_default(),
        ) {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(_) => {
                eprintln!("LOCAL_DEPTH_INSPECTION_REFUSED");
                std::process::exit(EXIT_FAILED);
            }
        }
        return;
    }
    if let [action, path] = explicit.as_slice() {
        if action == "--check-config" {
            let path = Path::new(path);
            let result = match backtest::BacktestConfig::load(path) {
                Ok(_) => config_identity(path).set("ok", Json::Bool(true)),
                Err(err) => Json::object().set("ok", Json::Bool(false))
                    .set("error", Json::str("INVALID_BACKTEST_CONFIG"))
                    .set("detail", Json::str(err.to_string())),
            };
            let ok = result.get("ok").and_then(Json::as_bool) == Some(true);
            println!("{}", result.canonical_string());
            std::process::exit(if ok { EXIT_COMPLETE } else { EXIT_FAILED });
        }
    }
    if std::env::args().nth(1).as_deref()==Some("--research") {
        match myrmeon_runtime::research::run(){Ok(v)=>println!("{}",v.canonical_string()),Err(e)=>{eprintln!("{e}");std::process::exit(1);}}
        return;
    }

    let diagnostics = Diagnostics::start(&explicit);
    let mut args = std::env::args().skip(1);
    let mut external=false;
    let mut profile=false;
    let mut config: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--strategy-stdio" if !external && !profile => external=true,
            "--strategy-profile" if !external && !profile => profile=true,
            "--config" => config = args.next().map(PathBuf::from),
            "--out" => output = args.next().map(PathBuf::from),
            other => diagnostics.finish(EXIT_USAGE, "USAGE", || eprintln!("unknown argument {other}")),
        }
    }
    let Some(config) = config else {
        diagnostics.finish(EXIT_USAGE, "USAGE", || {
            eprintln!("usage: myrmeon-replay --config <backtest.json> [--out report.json]");
        });
    };
    let config_identity = config_identity(&config);
    let result = if profile {
        let Some(path)=output.as_deref() else {
            diagnostics.finish(EXIT_USAGE, "USAGE", || eprintln!("--strategy-profile requires --out"));
        };
        myrmeon_runtime::run_profile_replay(&config,path)
    } else if external {
        let Some(path)=output.as_deref() else {
            diagnostics.finish(EXIT_USAGE, "USAGE", || eprintln!("--strategy-stdio requires --out"));
        };
        backtest::run_external(&config,path,callback)
    } else {
        let mut stdout = std::io::BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
        backtest::run_report(&config, output.as_deref(), &mut stdout)
    };
    match result {
        Ok(outcome) => {
            let status = outcome
                .get("status")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            let reason = outcome
                .get("reason")
                .and_then(Json::as_str)
                .unwrap_or("UNKNOWN")
                .to_string();
            match status.as_str() {
                OUTCOME_COMPLETE => {
                    // Only a real COMPLETE outcome returns success.
                    diagnostics.finish(EXIT_COMPLETE, "COMPLETE", || {});
                }
                OUTCOME_ABORTED => diagnostics.finish(EXIT_ABORTED, abort_code(&reason), || {
                    eprintln!(
                        "outcome ABORTED ({reason}): the partial result is preserved and was \
                         written to --out; this is not a complete backtest result"
                    );
                }),
                OUTCOME_REFUSED => diagnostics.finish(EXIT_DATA_QUALITY_REFUSED, "REFUSED", || {
                    eprintln!(
                        "outcome REFUSED ({reason}): no complete performance result exists; \
                         refusing to report success"
                    );
                }),
                other => diagnostics.finish(EXIT_FAILED, "INVALID_OUTCOME", || {
                    eprintln!(
                        "unrecognized outcome.status {other:?}: completion cannot be proven; \
                         refusing to report success"
                    );
                }),
            }
        }
        Err(err) => {
            let rendered = err.to_string();
            if is_data_quality_refusal(&err) {
                // Fail closed: the input did not satisfy the declared data-quality policy.
                // Write a structured refusal record so callers can distinguish this from a
                // crash and never treat it as a complete result.
                let refusal = refusal_record(&config, &config_identity, &rendered, output.as_deref());
                if let Some(path) = output.as_deref() {
                    if let Err(save_err) = jsonutil::save(path, &refusal) {
                        if !diagnostics.0 {
                            eprintln!("could not write refusal record to {}: {save_err}", path.display());
                        }
                    }
                }
                if !external {println!("{}", refusal.canonical_string());}
                diagnostics.finish(EXIT_DATA_QUALITY_REFUSED, "DATA_QUALITY_REFUSED", || {
                    eprintln!(
                        "data-quality refusal ({DATA_QUALITY_PREFIX}): no complete performance \
                         result exists; refusing to report success"
                    );
                });
            }
            diagnostics.finish(EXIT_FAILED, failure_code(&err), || eprintln!("backtest failed: {rendered}"));
        }
    }
}

/// Configured Replay only. Never copy argument, callback or kernel text into a record.
struct Diagnostics(bool);

impl Diagnostics {
    fn start(args: &[std::ffi::OsString]) -> Self {
        let enabled = args.iter().any(|arg| arg == "--config")
            && std::env::var_os("MYRMEON_REPLAY_DIAGNOSTICS").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        if enabled {
            Self::emit("STARTED", None);
        }
        Self(enabled)
    }

    fn record(code: &'static str, exit: Option<i32>) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-replay-diagnostic/1"))
            .set("stage", Json::str(if exit.is_some() { "FINISH" } else { "START" }))
            .set("code", Json::str(code))
            .set("exit_code", exit.map_or(Json::Null, |value| Json::int(i64::from(value))))
    }

    fn emit(code: &'static str, exit: Option<i32>) {
        use std::io::Write;
        // A closed diagnostic pipe must not change the backtest outcome.
        let _ = writeln!(std::io::stderr().lock(), "{}", Self::record(code, exit).canonical_string());
    }

    fn finish(&self, exit: i32, code: &'static str, legacy: impl FnOnce()) -> ! {
        if self.0 {
            Self::emit(code, Some(exit));
        } else {
            legacy();
        }
        std::process::exit(exit);
    }
}

fn abort_code(reason: &str) -> &'static str {
    match reason {
        "EVENT_LIMIT" => "EVENT_LIMIT",
        "DECISION_LIMIT" => "DECISION_LIMIT",
        "FILL_LIMIT" => "FILL_LIMIT",
        "NON_DETERMINISTIC" => "NON_DETERMINISTIC",
        "PERP_MAINTENANCE_MARGIN_BREACH" => "PERP_MAINTENANCE_MARGIN_BREACH",
        _ => "ABORTED",
    }
}

fn failure_code(error: &EconError) -> &'static str {
    match error {
        EconError::InvalidInput(_) => "INVALID_INPUT",
        EconError::InvalidJson(_) => "INVALID_JSON",
        EconError::InvalidDecimal(_) => "INVALID_DECIMAL",
        EconError::Unsupported(
            "incomplete or invalid strategy callback response"
            | "External strategy callback unavailable or invalid. Worker must stop",
        ) => "CALLBACK_FAILED",
        EconError::Unsupported(_) => "UNSUPPORTED",
        EconError::DeadlineExceeded { .. } => "DEADLINE_EXCEEDED",
        EconError::LimitExceeded { .. } => "LIMIT_EXCEEDED",
        EconError::Overflow(_) | EconError::DivisionByZero(_) => "ARITHMETIC_ERROR",
        EconError::InsufficientFunds { .. } => "INSUFFICIENT_FUNDS",
        EconError::InsufficientInventory { .. } => "INSUFFICIENT_INVENTORY",
        EconError::Conflict { .. } | EconError::DuplicateConflict { .. }
        | EconError::StaleGeneration { .. } => "CONFLICT",
        EconError::NotFound { .. } | EconError::UnknownOrder { .. } => "NOT_FOUND",
        EconError::ModeViolation { .. } => "MODE_VIOLATION",
        EconError::InvalidTransition { .. } | EconError::ClockNamespace { .. } => "RUNTIME_ERROR",
    }
}

/// True only for the kernel's fail-closed data-quality refusal (not a generic failure).
fn is_data_quality_refusal(error: &EconError) -> bool {
    matches!(error, EconError::InvalidInput(message) if message.contains(DATA_QUALITY_PREFIX))
}

fn config_identity(path: &Path) -> Json {    let digest = match std::fs::read(path) {
        Ok(bytes) => sha256::hex(&sha256::sha256(&bytes)),
        Err(err) => format!("UNREADABLE:{err}"),
    };
    Json::object()
        .set("config", Json::str(path.to_string_lossy().to_string()))
        .set("config_sha256", Json::str(digest))
}

/// Structured, fail-closed refusal document (`myrmeon-backtest-refusal/1`).
///
/// It deliberately carries no performance fields: the run was refused before any
/// economic result existed, so nothing may be presented as complete.
fn refusal_record(
    config: &Path,
    config_identity: &Json,
    rendered_error: &str,
    output: Option<&Path>,
) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-backtest-refusal/1"))
        .set("generated_ns", Json::int(jsonutil::now_ns()))
        .set(
            "outcome",
            Json::object()
                .set("status", Json::str(OUTCOME_REFUSED))
                .set("reason", Json::str("DATA_QUALITY_REFUSED"))
                .set("aborted", Json::Bool(false))
                .set("complete", Json::Bool(false))
                .set(
                    "detail",
                    Json::object()
                        .set("error", Json::str(rendered_error.to_string()))
                        .set("data_quality_accepted", Json::Bool(false)),
                ),
        )
        .set("input", config_identity.clone())
        .set("config", Json::str(config.to_string_lossy().to_string()))
        .set(
            "output",
            match output {
                Some(path) => Json::str(path.to_string_lossy().to_string()),
                None => Json::Null,
            },
        )
        .set(
            "data_quality",
            Json::object()
                .set("accepted", Json::Bool(false))
                .set(
                    "detail",
                    Json::str(
                        "the configured data-quality policy refused the recorded input; no \
                         performance result was computed or may be presented",
                    ),
                ),
        )
        .set("complete", Json::Bool(false))
        .set(
            "result_may_be_presented_as_complete",
            Json::Bool(false),
        )
        .set("exit_code", Json::int(EXIT_DATA_QUALITY_REFUSED as i64))
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn diagnostic_records_are_compact_and_have_only_four_fields() {
        for (stage, code, exit) in [
            ("START", "STARTED", None),
            ("FINISH", "COMPLETE", Some(EXIT_COMPLETE)),
            ("FINISH", "CALLBACK_FAILED", Some(EXIT_FAILED)),
            ("FINISH", "USAGE", Some(EXIT_USAGE)),
            ("FINISH", "PERP_MAINTENANCE_MARGIN_BREACH", Some(EXIT_ABORTED)),
            ("FINISH", "DATA_QUALITY_REFUSED", Some(EXIT_DATA_QUALITY_REFUSED)),
        ] {
            let line = Diagnostics::record(code, exit).canonical_string();
            assert!(line.len() < 128 && !line.contains(['\r', '\n']));
            let value = Json::parse(&line).unwrap();
            assert_eq!(value.as_object().unwrap().len(), 4);
            assert_eq!(value.str_field("schema").unwrap(), "myrmeon-replay-diagnostic/1");
            assert_eq!(value.str_field("stage").unwrap(), stage);
            assert_eq!(value.str_field("code").unwrap(), code);
            assert_eq!(value.get("exit_code"), Some(&exit.map_or(Json::Null, |v| Json::int(i64::from(v)))));
        }
    }

    #[test]
    fn diagnostic_codes_never_echo_untrusted_reason_or_error_text() {
        let detail = "EVENT_LIMIT\n{\"code\":\"COMPLETE\"} C:\\private\\config.json".repeat(1000);
        assert_eq!(abort_code(&detail), "ABORTED");
        assert_eq!(abort_code("EVENT_LIMIT"), "EVENT_LIMIT");
        assert_eq!(abort_code("NON_DETERMINISTIC"), "NON_DETERMINISTIC");
        assert_eq!(failure_code(&EconError::InvalidInput(detail.clone())), "INVALID_INPUT");
        assert_eq!(failure_code(&EconError::InvalidJson(detail)), "INVALID_JSON");
        assert_eq!(failure_code(&EconError::Unsupported("private detail")), "UNSUPPORTED");
        let callback = EconError::Unsupported("External strategy callback unavailable or invalid. Worker must stop");
        assert_eq!(failure_code(&callback), "CALLBACK_FAILED");
        assert_eq!(failure_code(&EconError::DeadlineExceeded { kind: "private" }), "DEADLINE_EXCEEDED");
    }
}
