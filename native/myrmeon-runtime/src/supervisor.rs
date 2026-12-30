//! Native Supervisor: starts/stops the candidate components, drives control commands and
//! records real fault-injection timings. Not a trading authority.

mod restart;
use crate::jsonutil;
use crate::cpu_affinity::{self, Role};
use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ControlAction, ControlCommand};
use myrmeon_core::ids::{Mode, ScopeId};
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole};
use myrmeon_platform::proc::ChildHandle;
use std::collections::BTreeMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ComponentSpec {
    pub program: PathBuf,
    pub config: PathBuf,
    pub log: PathBuf,
    pub autostart: bool,
    interval: bool,
}

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub work_dir: PathBuf,
    pub boot_file: PathBuf,
    pub components: BTreeMap<String, ComponentSpec>,
    pub scenario: Vec<Json>,
    pub report_path: PathBuf,
    pub control_addr: String,
    pub token: String,
    pub control_token: String,
    pub mode: Mode,
    pub scope: String,
    pub shutdown: bool,
    pub cpu_affinity: Option<Json>,
    pub product_lane: bool,
    restart: Option<Json>,
}

impl SupervisorConfig {
    pub fn load(path: &Path) -> Result<SupervisorConfig> {
        let value = jsonutil::load(path)?;
        let mut specs: BTreeMap<String, ComponentSpec> = BTreeMap::new();
        let components = jsonutil::object(&value, "components")?
            .as_object()
            .ok_or_else(|| EconError::InvalidJson("components must be an object".into()))?;
        for (name, spec) in components {
            let interval = spec.config_bool("interval_worker")?.unwrap_or(false);
            if interval && (name != "worker" || !cfg!(feature="interval") || !value.config_bool("product_lane")?.unwrap_or(false)) {
                return Err(EconError::Unsupported("interval_worker requires the product Worker and interval feature"));
            }
            specs.insert(
                name.clone(),
                ComponentSpec {
                    interval,
                    program: PathBuf::from(jsonutil::string(spec, "program")?),
                    config: PathBuf::from(jsonutil::string(spec, "config")?),
                    log: PathBuf::from(jsonutil::string(spec, "log")?),
                    autostart: spec.config_bool("autostart")?.unwrap_or(true),
                },
            );
        }
        Ok(SupervisorConfig {
            work_dir: PathBuf::from(jsonutil::string(&value, "work_dir")?),
            boot_file: PathBuf::from(jsonutil::string(&value, "boot_file")?),
            restart: value.get("auto_restart").cloned(),
            components: specs,
            scenario: jsonutil::array(&value, "scenario")?.clone(),
            report_path: PathBuf::from(jsonutil::string(&value, "report_path")?),
            control_addr: jsonutil::string(&value, "control_addr")?,
            token: jsonutil::string(&value, "token")?,
            control_token: jsonutil::string(&value, "control_token")?,
            mode: Mode::parse(value.str_field("mode")?)?,
            scope: jsonutil::string(&value, "scope")?,
            shutdown: value.config_bool("shutdown")?.unwrap_or(true),
            cpu_affinity: value.get("cpu_affinity").cloned(),
            product_lane: value.config_bool("product_lane")?.unwrap_or(false),
        })
    }
}

struct Managed {
    handle: ChildHandle,
    spec: ComponentSpec,
    exit_observed: bool,
}

fn replacement_denial(action: &str, unconfirmed: bool, running: bool) -> Option<&'static str> {
    match action {
        "start" | "restart" | "recover" if unconfirmed => Some("TREE_STOP_UNCONFIRMED"),
        "start" if running => Some("COMPONENT_ALREADY_RUNNING"),
        _ => None,
    }
}

fn observe_exits(managed: &mut BTreeMap<String, Managed>, faults: &crate::faults::Context) {
    for (name, child) in managed {
        if child.exit_observed {
            continue;
        }
        if let Some(status) = child.handle.wait_timeout(Duration::ZERO) {
            child.exit_observed = true;
            faults.persist(&faults.observe("SUPERVISOR", "COMPONENT_PROCESS",
                "EXIT_OBSERVED", if status.success() { "PROCESS_EXITED" } else { "PROCESS_ERROR_EXIT" })
                .set("evidence", Json::object().set("component", Json::str(name.as_str()))
                    .set("component_pid", Json::int(i64::from(child.handle.pid)))
                    .set("exit_code", status.code().map(|code| Json::int(i64::from(code))).unwrap_or(Json::Null))));
        }
    }
}

fn start_component(name: &str, spec: &ComponentSpec, placement: Option<&Json>) -> Result<ChildHandle> {
    launch_component(name, spec, placement, 0)
}

fn launch_component(name: &str, spec: &ComponentSpec, placement: Option<&Json>, attempt: u32) -> Result<ChildHandle> {
    let args = vec![
        if spec.interval {
            if jsonutil::load(&spec.config)?.str_field("mode")? == "LIVE" {
                "--interval-live"
            } else {
                "--interval-paper"
            }
        } else { "--config" }.to_string(),
        spec.config.display().to_string(),
    ];
    let launch_plan = placement.cloned().map(|plan| plan.set("launch_id", Json::str(myrmeon_platform::ipc::new_session_token())));
    let mut env = vec![(cpu_affinity::PLAN_ENV.into(), launch_plan.as_ref().map(Json::canonical_string).unwrap_or_default())];
    if name == "reader" {
        env.push((crate::reader::RESTART_ATTEMPT.into(), attempt.to_string()));
    }
    let mut handle = ChildHandle::spawn(
        name,
        &spec.program,
        &args,
        &env,
        None,
        Some(&spec.log),
    )
    .map_err(|e| EconError::InvalidInput(format!("spawn {name}: {e}")))?;
    if let Some(placement) = launch_plan.as_ref() {
        let role = Role::executable(&spec.program)
            .ok_or_else(|| EconError::InvalidInput("CPU_AFFINITY_UNKNOWN_COMPONENT_BINARY".into()))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cpu_affinity::has_receipt(&spec.config, role, handle.pid, placement) {
            if Instant::now() >= deadline {
                return Err(EconError::InvalidInput(format!("CPU_AFFINITY_CHILD_READBACK_MISSING: {name}")));
            }
            if handle.wait_timeout(Duration::ZERO).is_some()
                && !cpu_affinity::has_receipt(&spec.config, role, handle.pid, placement) {
                return Err(EconError::InvalidInput(format!("CPU_AFFINITY_CHILD_EXITED_BEFORE_READBACK: {name}")));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(handle)
}

fn control(
    config: &SupervisorConfig,
    boot: &str,
    command: ControlCommand,
) -> Result<Json> {
    control_frame(config, boot, protocol::control_message(&command))
}

fn control_frame(config: &SupervisorConfig, boot: &str, mut message: Json) -> Result<Json> {
    let mut stream = TcpStream::connect(&config.control_addr)
        .map_err(|e| EconError::InvalidInput(format!("control connect: {e}")))?;
    set_timeouts(&stream, 10_000, 10_000)
        .map_err(|e| EconError::InvalidInput(format!("control socket: {e}")))?;
    handshake_client(
        &mut stream,
        PeerRole::Control,
        &config.token,
        boot,
        "supervisor",
    )
    .map_err(|e| EconError::InvalidInput(format!("control handshake: {e}")))?;
    if let Json::Object(ref mut map) = message {
        map.insert(
            "control_token".into(),
            Json::str(config.control_token.clone()),
        );
    }
    write_frame(&mut stream, &message)
        .map_err(|e| EconError::InvalidInput(format!("control send: {e}")))?;
    read_frame(&mut stream).map_err(|e| EconError::InvalidInput(format!("control reply: {e}")))
}

fn wait_ready(path: &Path, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

pub fn run(config_path: &Path) -> Result<()> {
    let config = SupervisorConfig::load(config_path)?;
    #[cfg(windows)]
    let config = crate::installed_selection::bind_components(config_path, config)?;
    let placement = cpu_affinity::plan(config.cpu_affinity.as_ref())?
        .map(|plan| plan.set("deployment_id", Json::str(myrmeon_platform::ipc::new_session_token())));
    if placement.is_some() && config.components.values().any(|spec| Role::executable(&spec.program).is_none()) {
        return Err(EconError::InvalidInput("CPU_AFFINITY_UNKNOWN_COMPONENT_BINARY".into()));
    }
    if config.mode == Mode::Live && !config.product_lane {
        return Err(EconError::Unsupported("Live requires an approved product lane"));
    }
    if config.mode != Mode::Live {
        if let Some(service) = config.components.get("service") {
            if jsonutil::load(&service.config)?.str_field("mode") == Ok("LIVE") {
                return Err(EconError::Unsupported("Live Supervisor mode mismatch"));
            }
        }
    }
    if config.product_lane {
        return run_product_lane(config_path, &config, placement.as_ref());
    }
    if config.restart.is_some() {
        return Err(EconError::Unsupported("auto_restart requires product_lane"));
    }
    run_with_placement(config_path, config, placement.as_ref())
}

fn current_ready(spec: &ComponentSpec, handle: &mut ChildHandle) -> Result<Json> {
    let ready = PathBuf::from(jsonutil::string(&jsonutil::load(&spec.config)?, "ready_file")?);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(document) = jsonutil::load(&ready) {
            if document.int_field("pid") == Ok(i64::from(handle.pid)) {
                // Reconciliation can finish in memory before its corrections
                // reach the Journal. Keep waiting within the same startup
                // budget; only the Service can promote its own ready file.
                let pending = handle.name == "service"
                    && document.str_field("status") == Ok("BLOCKED")
                    && document.bool_field("reconciled_in_memory") == Ok(true)
                    && document.bool_field("economic_restore_complete") == Ok(false);
                if !pending {
                    return Ok(document);
                }
            }
        }
        if let Some(status) = handle.wait_timeout(Duration::ZERO) {
            return Err(EconError::InvalidInput(format!("{} exited ({status}); see {}", handle.name, spec.log.display())));
        }
        if Instant::now() >= deadline {
            return Err(EconError::InvalidInput(format!("{} readiness timed out; see {}", handle.name, spec.log.display())));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn maintenance_handoff_ready(stop: &Json, status: &Json, durable: i64, stop_seq: i64) -> bool {
    let reason = stop.str_field("reason").ok();
    let responsibilities = status.get("responsibilities");
    // This second exit path is only for a normal maintenance stop whose
    // durable core event still proves the same reason. The reason text alone
    // is never sufficient; a user emergency STOP therefore remains excluded.
    let generation = match (
        stop.int_field("auth_generation"),
        status.int_field("auth_generation"),
    ) {
        (Ok(stop), Ok(live)) if stop > 0 && stop == live => Some(stop),
        _ => None,
    };
    let same_scope = stop.str_field("scope").ok().is_some_and(|scope| {
        !scope.is_empty() && status.str_field("scope") == Ok(scope)
    });
    let same_domain = stop.str_field("risk_domain").ok().is_some_and(|domain| {
        !domain.is_empty() && status.str_field("risk_domain") == Ok(domain)
    });
    stop.str_field("schema") == Ok("myrmeon-stop-revoke/1")
        && stop.str_field("type") == Ok("STOP")
        && same_scope
        && same_domain
        && reason.is_some_and(|value| value.starts_with("maintenance-upgrade-"))
        && status.str_field("stop_reason").ok() == reason
        && generation.is_some()
        && status.int_field("economic_stop_sequence") == Ok(stop_seq)
        && responsibilities
            .and_then(|value| value.bool_field("sending_stopped").ok())
            == Some(true)
        && status.bool_field("stopped") == Ok(true)
        && status.bool_field("gateway_stopped") == Ok(true)
        && status.str_field("send_control") == Ok("PARENT_STOP")
        && status.int_field("pending_events") == Ok(0)
        && durable >= stop_seq
        && status
            .get("journal")
            .and_then(|journal| journal.int_field("produced_prefix").ok())
            == Some(durable)
        && status
            .get("journal")
            .and_then(|journal| journal.int_field("retained_events").ok())
            == Some(0)
}

fn live_status(config: &SupervisorConfig, boot: &str) -> Result<Json> {
    let command = ControlCommand::new("supervisor", format!("status-{}", jsonutil::now_ns()),
        config.mode, ScopeId::new(&config.scope)?, 0, None, ControlAction::Status)?;
    control(config, boot, command)
}

/// Both reconciled shutdown and maintenance transfer require the identical
/// live writer, STOP and sealed producer proof. A stale file or P=D alone
/// cannot authorize terminating any child.
fn verified_shutdown(stop: &Json, status: &Json, id: &str, boot: &str, pid: u32) -> Option<&'static str> {
    let journal = status.get("journal")?;
    let proof = status.get("shutdown")?;
    let obligations = status.get("responsibilities")?;
    let reconciliation = status.get("financial_reconciliation")?;
    let durable = journal.int_field("durable_prefix").ok()?;
    let count = proof.int_field("obligation_count").ok()?;
    let sequence = stop.int_field("economic_stop_sequence").ok()?;
    let generation = stop.int_field("auth_generation").ok()?;
    let epoch = stop.int_field("writer_epoch").ok()?;
    let digest = journal.str_field("durable_digest").ok()?;
    let command = stop.str_field("command_id").ok()?;
    let reason = stop.str_field("reason").ok()?;
    if id.trim().is_empty() || boot.is_empty() || command.is_empty() || reason.is_empty()
        || status.str_field("type") != Ok(protocol::STATUS_REPORT)
        || status.int_field("pid") != Ok(i64::from(pid))
        || stop.str_field("schema") != Ok("myrmeon-stop-revoke/1")
        || stop.str_field("type") != Ok("STOP")
        || stop.str_field("writer_state") != Ok("LANE_GATE_CLOSED")
        || stop.str_field("boot_namespace") != Ok(boot)
        || ["scope", "mode", "account_id", "risk_domain", "boot_namespace", "writer_instance_id"].iter()
            .any(|k| !stop.str_field(k).is_ok_and(|s| !s.is_empty() && status.str_field(k) == Ok(s)))
        || epoch <= 0 || status.int_field("writer_epoch") != Ok(epoch) || journal.int_field("epoch") != Ok(epoch)
        || generation <= 0 || status.int_field("auth_generation") != Ok(generation)
        || status.int_field("gateway_auth_generation") != Ok(generation)
        || status.str_field("effective_stop_command_id") != Ok(command)
        || status.str_field("stop_reason") != Ok(reason)
        || status.int_field("economic_stop_sequence") != Ok(sequence)
        || sequence <= 0 || durable < sequence || status.int_field("seq") != Ok(durable)
        || !["stopped", "gateway_stopped", "stop_durability", "journal_stop_durable",
             "economic_restore_complete"].iter().all(|k| status.bool_field(k) == Ok(true))
        || status.str_field("send_control") != Ok("PARENT_STOP")
        || status.bool_field("historical_order_read_pending") != Ok(false)
        || status.bool_field("unresolved_settlement") != Ok(false)
        || !["pending_events", "gateway_in_flight", "core_pending_events", "journal_deferred_batches"]
            .iter().all(|k| status.int_field(k) == Ok(0))
        || journal.int_field("produced_prefix") != Ok(durable)
        || journal.int_field("received_prefix") != Ok(durable)
        || journal.int_field("retained_events") != Ok(0) || journal.int_field("pending_bytes") != Ok(0)
        || !journal.str_field("session").is_ok_and(|s| !s.is_empty())
        || myrmeon_core::Digest::parse_hex(digest).is_err()
        || !match proof.get("failure") {
            Some(Json::Null) => true,
            None => proof.str_field("proof") == Ok("LEGACY_DRAIN_NO_CLOSE_RECORD"),
            Some(_) => false,
        }
        || proof.str_field("phase") != Ok("SEALED") || proof.str_field("command_id") != Ok(id)
        || proof.str_field("stop_digest") != Ok(myrmeon_core::Digest::of_json(stop).hex().as_str())
        || proof.bool_field("writers_drained") != Ok(true) || proof.bool_field("reports_drained") != Ok(true)
        || proof.int_field("gateway_facts").ok()? < 0 || proof.int_field("venue_reports").ok()? < 0
        || proof.int_field("accepted_reports").ok()? != proof.int_field("venue_reports").ok()?
        || proof.int_field("sequence") != Ok(durable) || proof.str_field("digest") != Ok(digest)
        || obligations.bool_field("sending_stopped") != Ok(true)
        || obligations.bool_field("settlement_pending") != Ok(false)
        || obligations.int_field("pending_installations") != Ok(0)
        || obligations.int_field("pending_fills") != Ok(0)
        || obligations.int_field("order_count") != Ok(count)
        || reconciliation.int_field("unclaimed_count") != Ok(0)
        || reconciliation.int_field("terminal_missing_detail_count") != Ok(0)
    { return None; }
    // A local close is a separate durable event following STOP. A legacy
    // drain remains valid only in modes without a Journal close writer.
    let local = matches!(Mode::parse(stop.str_field("mode").ok()?).ok()?, Mode::Paper | Mode::LiveControlled);
    match (local, count, proof.str_field("proof").ok()?) {
        (false, 0, "LEGACY_DRAIN_NO_CLOSE_RECORD")
            if status.int_field("open_orders") == Ok(0) => Some("RECONCILED_SHUTDOWN"),
        (true, 0, "JOURNAL_BOUNDARY")
            if durable > sequence && status.int_field("open_orders") == Ok(0) => Some("RECONCILED_SHUTDOWN"),
        (true, n, "JOURNAL_BOUNDARY") if n > 0 && durable > sequence && status.int_field("open_orders") == Ok(n)
            && maintenance_handoff_ready(stop, status, durable, sequence)
            => Some("MAINTENANCE_HANDOFF_DURABLE_AND_WRITERS_STOPPED"),
        _ => None,
    }
}

enum ShutdownOutcome {
    Refused(String),
    Unconfirmed(String),
    Committed(&'static str, Json),
}

fn shutdown_ready(config: &SupervisorConfig, boot: &str, stop_path: &Path,
                  id: &str, pid: u32) -> ShutdownOutcome {
    use ShutdownOutcome::*;
    let Ok(stop) = jsonutil::load(stop_path) else {
        return Refused("DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED".into());
    };
    if stop.str_field("scope") != Ok(config.scope.as_str())
        || stop.str_field("mode") != Ok(config.mode.as_str())
        || stop.str_field("boot_namespace") != Ok(boot)
    { return Refused("CURRENT_DURABLE_STOP_REQUIRED".into()); }
    let frame = |kind| protocol::message(kind)
        .set("scope", Json::str(&config.scope)).set("mode", Json::str(config.mode.as_str()))
        .set("command_id", Json::str(id)).set("stop", stop.clone());
    let Ok(reply) = control_frame(config, boot, frame("SHUTDOWN_DRAIN")) else {
        return Unconfirmed("DRAIN_REQUEST_UNCONFIRMED".into());
    };
    if reply.str_field("command_id") != Ok(id) || reply.str_field("type") != Ok(protocol::CONTROL_RESULT) {
        return Unconfirmed("DRAIN_REQUEST_UNCONFIRMED".into());
    }
    if reply.str_field("status") != Ok("DRAINING") {
        return Refused(reply.str_field("reason").unwrap_or("DRAIN_REFUSED").into());
    }
    let deadline = Instant::now() + Duration::from_secs(16);
    loop {
        let Ok(status) = live_status(config, boot) else { return Unconfirmed("DRAIN_STATUS_UNCONFIRMED".into()); };
        let Some(proof) = status.get("shutdown") else { return Unconfirmed("DRAIN_PROOF_REQUIRED".into()); };
        if proof.str_field("command_id") != Ok(id) || jsonutil::load(stop_path).as_ref() != Ok(&stop) {
            return Unconfirmed("DRAIN_IDENTITY_CHANGED".into());
        }
        match proof.str_field("phase") {
            Ok("DRAINING" | "AWAITING_DURABILITY") if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Ok("SEALED") => {}
            _ => return Unconfirmed(proof.str_field("failure").unwrap_or("DRAIN_UNCONFIRMED").into()),
        }
        let Some(kind) = verified_shutdown(&stop, &status, id, boot, pid) else {
            return Unconfirmed("DRAIN_PROOF_INVALID".into());
        };
        let result = control_frame(config, boot, frame("SHUTDOWN_COMMIT").set("proof", proof.clone()));
        return if result.is_ok_and(|r| r.str_field("type") == Ok(protocol::CONTROL_RESULT)
            && r.str_field("command_id") == Ok(id) && r.str_field("status") == Ok("COMMITTED"))
        { Committed(kind, proof.clone()) } else { Unconfirmed("DRAIN_COMMIT_UNCONFIRMED".into()) };
    }
}

// Validate the complete plan before starting even the first child. A
// recovery copy may omit a static Worker only after checking the original.
pub(crate) fn check_live_components(config: &SupervisorConfig, lane: &crate::service::ServiceConfig,
                         bin: &Path, omit_worker: bool) -> Result<()> {
    let root = &config.work_dir;
    let mut names: Vec<_> = lane.required_components().into_iter()
        .filter(|name| !omit_worker || *name != "worker").map(str::to_owned).collect();
    if lane.manual_operator().is_some() {
        names.extend((1..=lane.spot_instruments.len()).map(|n| format!("reader_route{n}")));
    }
    let mismatch = || EconError::Unsupported("Live Supervisor plan differs from approved account");
    if config.mode != lane.mode || !config.product_lane || config.scope != lane.scope.as_str()
        || config.boot_file != lane.boot_file || config.control_addr != lane.bind
        || config.token != lane.token || config.control_token != lane.control_token
        || lane.ready_file != root.join("service-ready.json")
        || config.report_path != root.join("supervisor-report.json")
        || config.components.len() != names.len()
        || omit_worker && !lane.account_only_recovery()
    {
        return Err(mismatch());
    }
    for name in names {
        let component = config.components.get(&name).ok_or_else(mismatch)?;
        let program = match name.as_str() {
            "journal" => "myrmeon-journal",
            "service" => "myrmeon-trading-service",
            "worker" => "myrmeon-strategy-worker",
            _ => "myrmeon-reader",
        };
        if component.interval || !component.autostart
            || component.config != root.join(format!("{name}.json"))
            || component.program != bin.join(format!("{program}{}", std::env::consts::EXE_SUFFIX))
        {
            return Err(mismatch());
        }
    }
    Ok(())
}

fn check_live_plan(path: &Path, config: &SupervisorConfig) -> Result<()> {
    let service = config.components.get("service").ok_or(EconError::Unsupported("missing Live Service"))?;
    let raw = jsonutil::load(&service.config)?;
    if raw.str_field("mode")? != "LIVE" {
        return Err(EconError::Unsupported("Live Supervisor mode mismatch"));
    }
    // Rolling series own a different, sealed component plan and resolve
    // their market on startup. Never perform discovery in the Supervisor.
    #[cfg(feature="interval")]
    if raw.get("series_authority").is_some() {
        // A field name alone cannot establish the separate series workflow.
        // The existing offline review validates both templates and the window.
        crate::interval_rollover::authority::inspect(&raw)
            .map_err(|e| EconError::InvalidInput(e.to_string()))?;
        return Ok(());
    }
    let lane = crate::service::ServiceConfig::load(&service.config)?;
    crate::credentials::check_live_approval(&lane)?;
    let exe = std::env::current_exe().map_err(|err| EconError::InvalidInput(err.to_string()))?;
    let bin = exe.parent().ok_or(EconError::Unsupported("missing native runtime directory"))?;
    let original_path = config.work_dir.join("supervisor.json");
    let mut omit_worker = false;
    if path != original_path {
        if path.parent() != Some(config.work_dir.as_path())
            || !path.file_name().and_then(|name| name.to_str()).is_some_and(|name|
                name.starts_with("resume-") && name.ends_with(".json"))
        {
            return Err(EconError::Unsupported("unexpected account recovery configuration"));
        }
        let original = SupervisorConfig::load(&original_path)?;
        let prior_bin = original.components.get("service")
            .and_then(|spec| spec.program.parent())
            .filter(|p| p.is_absolute() && p.file_name().is_some_and(|name| name == "bin")
                && !p.components().any(|part| part == std::path::Component::ParentDir))
            .ok_or(EconError::Unsupported("invalid original runtime directory"))?;
        // Validate historical names and paths, but launch only this Supervisor's siblings.
        check_live_components(&original, &lane, prior_bin, false)?;
        if original.components.contains_key("worker") && lane.account_only_recovery() {
            if lane.read_epoch()? == 0 {
                return Err(EconError::Unsupported("missing prior account epoch"));
            }
            omit_worker = true;
        }
    }
    check_live_components(config, &lane, bin, omit_worker)?;
    if !lane.execution_authorizations.is_empty() {
        // The artifact is still part of the approval for a dormant Worker.
        lane.verify_original_worker(&config.work_dir.join("worker.json"))?;
    }
    Ok(())
}

fn failed_component(detail: String, pid: Option<u32>) -> Json {
    let row = Json::object().set("status", Json::str("FAILED")).set("detail", Json::str(detail));
    match pid {
        Some(pid) => row.set("pid", Json::int(i64::from(pid))),
        None => row,
    }
}

fn start_managed(name: &str, spec: &ComponentSpec, placement: Option<&Json>,
    managed: &mut BTreeMap<String, Managed>) -> Result<Json> {
    let mut handle = start_component(name, spec, placement)?;
    let ready = current_ready(spec, &mut handle);
    managed.insert(name.to_owned(), Managed { handle, spec: spec.clone(), exit_observed: false });
    ready
}

// A late READY must be the blocked Service promoting its own recovery.
// Never start a Worker or retry a component that has already run.
fn accepts_personal_reader(status: &Json) -> bool {
    status.bool_field("economic_restore_complete") == Ok(false)
        && status.bool_field("personal_review_ready") == Ok(true)
        && status.str_field("recovery_basis") == Ok("ORDER_RESERVES_RETAINED")
        && status.int_field("restore_epoch").is_ok_and(|v| v > 1)
        && matches!(status.str_field("mode"), Ok("LIVE" | "LIVE_CONTROLLED"))
}

// A scoped Worker needs fresh Reader input. Neither the account nor a static
// Worker receives send permission from this readiness indication.
fn accepts_scoped_reader(status: &Json) -> bool {
    status.bool_field("scoped_worker_ready") == Ok(true)
        && status.bool_field("stopped") == Ok(true)
        && status.int_field("restore_epoch").is_ok_and(|epoch| epoch > 1)
        && matches!(status.str_field("mode"), Ok("LIVE" | "LIVE_CONTROLLED"))
        && (status.bool_field("economic_restore_complete") == Ok(true) || accepts_personal_reader(status))
}

fn resumed_service(original: &Json, next: &Json) -> bool {
    original.str_field("status") == Ok("BLOCKED")
        && original.bool_field("economic_restore_complete") == Ok(false)
        && original.int_field("restore_epoch").is_ok_and(|epoch| epoch >= 2)
        && original.str_field("writer_instance_id").is_ok_and(|id| !id.is_empty())
        && ["pid", "writer_instance_id", "scope", "mode", "restore_epoch", "boot_namespace"]
            .iter().all(|key| original.get(key).is_some() && original.get(key) == next.get(key))
        && next.str_field("status") == Ok("READY")
        && (next.bool_field("stopped") == Ok(false) || accepts_scoped_reader(next))
        && (next.bool_field("economic_restore_complete") == Ok(true) || accepts_personal_reader(next))
}

fn eligible_service_ready(original: &Json, ready: &Json, pid: u32, boot: &str, scope: &str, mode: Mode) -> bool {
    ready.int_field("pid") == Ok(i64::from(pid))
        && ready.str_field("scope") == Ok(scope) && ready.str_field("mode") == Ok(mode.as_str())
        && ready.str_field("boot_namespace") == Ok(boot)
        && ready.str_field("writer_instance_id").is_ok_and(|id| !id.is_empty())
        && ready.int_field("restore_epoch").is_ok_and(|epoch| epoch > 0)
        && ready.str_field("status") == Ok("READY")
        && (ready.bool_field("stopped") == Ok(false) || accepts_scoped_reader(ready))
        && (ready.bool_field("economic_restore_complete") == Ok(true) || accepts_personal_reader(ready))
        && match original.str_field("status") {
            Ok("BLOCKED") => resumed_service(original, ready),
            Ok("FAILED") => true, // unresolved startup, authenticated IPC and live child required
            Ok("READY") => ["writer_instance_id", "restore_epoch", "pid"].iter()
                .all(|key| original.get(key) == ready.get(key)),
            _ => false,
        }
}

fn same_running_service(ready: &Json, live: &Json) -> bool {
    live.str_field("type") == Ok(protocol::STATUS_REPORT)
        && ["pid", "writer_instance_id", "scope", "mode", "restore_epoch", "boot_namespace"]
            .iter().all(|key| ready.get(key).is_some() && ready.get(key) == live.get(key))
        && (accepts_scoped_reader(ready) && accepts_scoped_reader(live)
            && live.bool_field("gateway_stopped") == Ok(true)
            && live.str_field("send_control") == Ok("AWAITING_SEND_GRANT")
            || !accepts_scoped_reader(ready)
            && (live.bool_field("economic_restore_complete") == Ok(true)
            && !accepts_personal_reader(ready)
            || accepts_personal_reader(ready) && accepts_personal_reader(live)
                && live.str_field("send_control") == Ok("AUTHORIZED"))
        && live.bool_field("stopped") == Ok(false)
        && live.bool_field("gateway_stopped") == Ok(false))
        && live.get("shutdown").is_some_and(|s| s.str_field("phase") == Ok("IDLE"))
}

// Static Worker restarts need the current owner's control state too. A
// non-zero process exit is not evidence that its strategy can be restarted.
fn worker_restart_allowed(worker: &Json, ready: &Json, live: &Json) -> Option<bool> {
    let strategy = worker.str_field("strategy_id").ok()?;
    if strategy.is_empty() || ready.str_field("status") != Ok("READY") { return None; }
    if accepts_personal_reader(ready) || accepts_scoped_reader(ready) || !same_running_service(ready, live) { return Some(false); }
    let stopped = live.get("stopped_strategies")?.as_array()?;
    let consumed = live.get("consumed_single_strategy")?;
    Some(!stopped.iter().any(|row| row.as_str().is_none_or(|s| s == strategy))
        && (consumed == &Json::Null || consumed.as_str().is_some_and(|s| s != strategy)))
}

fn deferred_reader_error(stop: &Path, config: &Path, reviewed: myrmeon_core::Digest) -> Option<&'static str> {
    match stop.try_exists() {
        Ok(true) => return Some("RECOVERY_STOPPED_DURING_READER_START"),
        Err(_) => return Some("RECOVERY_STOP_EVIDENCE_UNAVAILABLE"),
        Ok(false) => {}
    }
    if jsonutil::load(config).is_ok_and(|doc| myrmeon_core::Digest::of_json(&doc) == reviewed) {
        None
    } else {
        Some("REVIEWED_READER_CONFIGURATION_CHANGED")
    }
}

fn run_product_lane(config_path: &Path, config: &SupervisorConfig, placement: Option<&Json>) -> Result<()> {
    if config.mode == Mode::Live {
        let path = std::path::absolute(config_path).map_err(|err| EconError::InvalidInput(err.to_string()))?;
        check_live_plan(&path, config)?;
    }
    let lock_path = config.work_dir.join("supervisor.lock");
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(lock_path).map_err(|err| EconError::InvalidInput(format!("lane lock: {err}")))?;
    lock.try_lock().map_err(|err| EconError::InvalidInput(format!("lane already held or lock unavailable: {err}")))?;
    let faults = crate::faults::Context::beside(config_path, Some(config.mode.as_str()), Some(&config.scope), None);
    let boot = boot_namespace(&config.boot_file).map_err(|err| EconError::InvalidInput(format!("boot: {err}")))?;
    // A supplemental source uses the same native Reader binary. Start it before
    // the execution feed so that the Worker sees its declared capabilities.
    let mut names = vec!["journal", "venue", "service"];
    let mut aliases = std::collections::BTreeSet::new();
    for (key, spec) in &config.components {
        let Some(alias) = key.strip_prefix("reader_") else { continue };
        let doc = jsonutil::load(&spec.config)?;
        if matches!(config.mode, Mode::Live | Mode::LiveControlled) {
            let svc = config.components.get("service").ok_or(EconError::Unsupported("missing account service"))?;
            let lane = crate::service::ServiceConfig::load(&svc.config)?;
            let reader = crate::reader::ReaderConfig::load(&spec.config)?;
            let first = config.components.get("reader").ok_or(EconError::Unsupported("missing primary reader"))?;
            if !lane.personal_books() || config.mode != lane.mode || spec.interval || spec.program != first.program
                || !spec.autostart || reader.custom_source.is_some() || reader.feed_mode != "wire"
                || reader.token != lane.token || reader.timeline != lane.timeline
                || reader.boot_file != lane.boot_file || reader.service_addr != lane.bind
                || !lane.spot_instruments.contains_key(&reader.instrument)
                || !aliases.insert(reader.instrument.clone()) || aliases.len()>63
                || !alias.strip_prefix("route").is_some_and(|n| n.parse::<usize>().is_ok_and(|i| i>0 && i<=63 && i.to_string()==n))
                || reader.ready_file != config.work_dir.join(format!("{key}-ready.json"))
                || reader.raw_dir != config.work_dir.join(format!("{key}-raw"))
                || (config.mode == Mode::LiveControlled && (reader.wire_public_ws.is_some()
                    || reader.wire_public_addr.is_some() || reader.wire_rest_base.is_some()))
                || (config.mode == Mode::Live && doc.str_field("wire_public_ws")? != "OFFICIAL")
            {
                return Err(EconError::Unsupported("invalid supplemental account Reader"));
            }
            names.push(key.as_str());
            continue;
        }
        let source = jsonutil::object(&doc, "custom_source")?;
        if config.mode != Mode::Paper || spec.interval
            || config.components.get("reader").map(|r| &r.program) != Some(&spec.program)
            || doc.str_field("feed_mode")? != "custom" || source.bool_field("archive_only")?
            || source.str_field("alias")? != alias || alias.is_empty()
            || !aliases.insert(alias.to_owned()) || aliases.len() > 16
            || !source.str_field("publisher_addr")?.parse::<std::net::SocketAddr>()
                .is_ok_and(|a| a.ip().is_loopback() && a.port()!=0)
        {
            return Err(EconError::Unsupported("invalid supplemental Paper Reader"));
        }
        names.push(key.as_str());
    }
    names.extend(["reader","worker"]);
    let service = config.components.get("service").ok_or(EconError::Unsupported("lane needs Service"))?;
    let service_doc = jsonutil::load(&service.config)?;
    let stop_path = PathBuf::from(jsonutil::string(&service_doc, "stop_file")?);
    let mut deferred = Vec::new();
    let personal_mode = matches!(config.mode, Mode::Live | Mode::LiveControlled);
    if personal_mode && !config.components.contains_key("worker")
        && service_doc.str_field("mode") == Ok(config.mode.as_str())
        && crate::service::ServiceConfig::load(&service.config)?.has_manual_book()
    {
        for &name in &names {
            if name != "reader" && !name.starts_with("reader_") { continue; }
            if let Some(spec) = config.components.get(name) {
                deferred.push((name, myrmeon_core::Digest::of_json(&jsonutil::load(&spec.config)?)));
            }
        }
    }
    let request_path = config.work_dir.join("supervisor-shutdown.json");
    let mut retries = restart::Policy::load(config)?;
    let launch = myrmeon_platform::ipc::new_session_token();
    let mut report = Json::object()
        .set("schema", Json::str("myrmeon-lane-status/1"))
        .set("scope", Json::str(config.scope.as_str()))
        .set("mode", Json::str(config.mode.as_str()))
        .set("boot_namespace", Json::str(boot.as_str()))
        .set("pid", Json::int(i64::from(std::process::id())))
        .set("launch_id", Json::str(launch.as_str()));
    let mut components = Json::object();
    let mut managed = BTreeMap::new();
    let write_report = |report: &Json, state, components: &Json| {
        jsonutil::save_durable(&config.report_path, &report.clone().set("state", Json::str(state))
            .set("components", components.clone()))
    };
    write_report(&report, "STARTING", &components)?;
    let mut phase = "READY";
    for &name in &names {
        let Some(spec) = config.components.get(name) else { continue; };
        let result = start_managed(name, spec, placement, &mut managed);
        match result {
            Ok(ready) => {
                let current = ready.str_field("status").unwrap_or("BLOCKED").to_owned();
                components = components.set(name, ready);
                if current != "READY" {
                    phase = "BLOCKED";
                    break;
                }
            }
            Err(err) => {
                components = components.set(name, failed_component(err.to_string(),
                    managed.get(name).map(|child| child.handle.pid)));
                if !managed.contains_key("service") || (name == "service" && managed.get_mut(name).is_some_and(|child| child.handle.confirm_exit())) {
                    write_report(&report, "FAILED", &components)?;
                    return Err(err);
                }
                phase = "BLOCKED";
                break;
            }
        }
        write_report(&report, "STARTING", &components)?;
    }
    if let Some(placement) = placement {
        jsonutil::save_durable(&cpu_affinity::plan_path(config_path), placement)?;
    }
    write_report(&report, phase, &components)?;
    // Retain the reviewed Reader plan while the original Service is alive.
    // A readiness timeout can precede a valid READY from the same process.
    let mut started = phase == "READY";
    let mut shutdown_active = false;
    let service_pin = myrmeon_core::Digest::of_json(&service_doc);
    let original_service = components.get("service").cloned().unwrap_or(Json::Null);
    let mut next_reader_retry = Instant::now();
    if started || !managed.contains_key("journal") || !managed.contains_key("service")
        || !matches!(original_service.str_field("status"), Ok("BLOCKED" | "FAILED" | "READY"))
    { deferred.clear(); }
    loop {
        for (name, child) in &mut managed {
            if child.exit_observed { continue; }
            if let Some(status) = child.handle.wait_timeout(Duration::ZERO) {
                let clean_reader = name == "reader" && status.success();
                let component = components.get(name).cloned().unwrap_or_else(Json::object);
                components = components.set(name, component.set("process_state", Json::str(if clean_reader { "COMPLETED" } else { "EXITED" }))
                    .set("exit_code", status.code().map(|code| Json::int(i64::from(code))).unwrap_or(Json::Null)));
                if !clean_reader { phase = "BLOCKED"; }
                if started && !status.success() {
                    retries.schedule(name, &mut components);
                }
                child.exit_observed = true;
                faults.persist(&faults.observe("SUPERVISOR", "COMPONENT_PROCESS", "EXIT_OBSERVED",
                    if status.success() { "PROCESS_EXITED" } else { "PROCESS_ERROR_EXIT" })
                    .set("evidence", Json::object().set("component_pid",Json::int(i64::from(child.handle.pid)))
                        .set("component", Json::str(name.as_str()))));
                write_report(&report, phase, &components)?;
            }
        }
        let requested = jsonutil::load(&request_path).ok().and_then(|request| {
            (request.str_field("launch_id") == Ok(&*launch)).then(|| request.str_field("command_id").ok().map(str::to_owned)).flatten()
        });
        if let Some(request_id) = requested.filter(|id| report.str_field("shutdown_command_id") != Ok(id)) {
            let pid = managed["service"].handle.pid;
            let outcome = shutdown_ready(config, &boot, &stop_path, &request_id, pid);
            // Keep the command id for older clients as the request outcome.
            // Only an accepted drain or unconfirmed handoff inhibits restarts.
            report = report.set("shutdown_command_id", Json::str(&request_id));
            match outcome {
                ShutdownOutcome::Committed(kind, proof) => {
                    let mut confirmed = managed.get_mut("service").is_some_and(|service|
                        service.handle.wait_timeout(Duration::from_secs(5)).is_some_and(|s| s.success()));
                    report = report.set("shutdown_reason", Json::str(kind))
                        .set("shutdown_active", Json::Bool(true));
                    if confirmed {
                        // Service EOF lets the Worker finish its private checkpoint and the
                        // Readers close their inputs. Racing taskkill with that exit can
                        // obscure whether the tree was stopped. Share one grace period
                        // across all feeds, only after the durable drain and Service exit.
                        let grace = Instant::now() + Duration::from_secs(2);
                        for &name in names.iter().rev() {
                            if name != "worker" && name != "reader" && !name.starts_with("reader_") { continue; }
                            if let Some(child) = managed.get_mut(name).filter(|c| !c.handle.tree_stop_failed()) {
                                let _ = child.handle.wait_timeout(grace.saturating_duration_since(Instant::now()));
                            }
                        }
                        for &name in names.iter().rev() {
                            if let Some(child) = managed.get_mut(name) {
                                let error = if child.handle.tree_stop_failed() {
                                    Some("previous tree stop failed".to_owned())
                                } else if child.handle.confirm_exit() {
                                    None
                                } else {
                                    child.handle.terminate_tree().err().map(|error| error.to_string())
                                };
                                if let Some(error) = error {
                                    confirmed = false;
                                    faults.persist(&faults.observe("SUPERVISOR", "COMPONENT_PROCESS", "BLOCKED",
                                        "TREE_STOP_UNCONFIRMED").set("evidence", Json::object()
                                        .set("component", Json::str(name))
                                        .set("termination", Json::str(&error))
                                        .set("component_pid", Json::int(i64::from(child.handle.pid)))));
                                }
                            }
                        }
                    }
                    // Preserve the exact ingress proof accepted by the Service,
                    // not a later STATUS snapshot or the entire control exchange.
                    if confirmed && proof.str_field("proof") == Ok("JOURNAL_BOUNDARY") {
                        report = report.set("shutdown_boundary", proof);
                    }
                    return write_report(&report, if confirmed { "EXITED" } else { "SHUTDOWN_UNCONFIRMED" }, &components);
                }
                ShutdownOutcome::Refused(reason) => {
                    report = report.set("shutdown_reason", Json::str(reason));
                }
                ShutdownOutcome::Unconfirmed(reason) => {
                    shutdown_active = true;
                    phase = "BLOCKED";
                    report = report.set("shutdown_reason", Json::str(reason));
                }
            }
            report = report.set("shutdown_active", Json::Bool(shutdown_active));
            write_report(&report, phase, &components)?;
        }
        if !deferred.is_empty() && !shutdown_active && Instant::now() >= next_reader_retry
            && ["journal", "service"].iter().all(|name| managed.get_mut(*name)
                .is_some_and(|c| !c.exit_observed && !c.handle.confirm_exit()))
        {
            next_reader_retry = Instant::now() + Duration::from_secs(1);
            let service_pid = managed["service"].handle.pid;
            let same_owner = || -> Option<Json> {
                if myrmeon_core::Digest::of_json(&jsonutil::load(&service.config).ok()?) != service_pin
                    || stop_path.try_exists().unwrap_or(true) { return None; }
                let ready = jsonutil::load(Path::new(service_doc.str_field("ready_file").ok()?)).ok()?;
                if !eligible_service_ready(&original_service, &ready, service_pid, &boot,
                    &config.scope, config.mode) { return None; }
                let live = live_status(config, &boot).ok()?;
                if !same_running_service(&ready, &live) { return None; }
                Some(ready)
            };
            if let Some(next) = same_owner() {
                let issue = |(name, digest): &(&str, myrmeon_core::Digest)|
                    deferred_reader_error(&stop_path, &config.components[*name].config, *digest);
                let mut error = deferred.iter().find_map(issue);
                if error.is_none() {
                    components = components.set("service", next);
                    for &(name, digest) in &deferred {
                        let spec = &config.components[name];
                        if let Some(reason) = issue(&(name, digest)) { error = Some(reason); break; }
                        let existing = managed.get_mut(name)
                            .and_then(|child| if child.handle.confirm_exit() { None } else { Some(child) });
                        let row = if let Some(child) = existing {
                            // A delayed Reader is still owned. Never launch its replacement
                            // until exit is positively established.
                            let path = PathBuf::from(jsonutil::load(&spec.config)?.str_field("ready_file")?);
                            jsonutil::load(&path).ok()
                                .filter(|ready| ready.int_field("pid") == Ok(i64::from(child.handle.pid)))
                                .unwrap_or_else(|| Json::object().set("status", Json::str("STARTING")))
                        } else {
                            if same_owner().is_none() { error = Some("SERVICE_CHANGED"); break; }
                            write_report(&report, "STARTING", &components)?;
                            managed.remove(name); // Only a confirmed exit can reach this branch with an old handle.
                            start_managed(name, spec, placement, &mut managed)
                                .unwrap_or_else(|e| failed_component(e.to_string(),
                                    managed.get(name).map(|child| child.handle.pid)))
                        };
                        let ready = row.str_field("status") == Ok("READY");
                        components = components.set(name, row);
                        if !ready { error = Some("READER_NOT_READY"); break; }
                    }
                }
                error = error.or_else(|| deferred.iter().find_map(issue));
                started = error.is_none() && same_owner().is_some()
                    && config.components.keys().all(|name| components.get(name)
                        .is_some_and(|row| row.str_field("status") == Ok("READY")))
                    && managed.values_mut().all(|child| !child.exit_observed && !child.handle.confirm_exit());
                if started { deferred.clear(); }
                report = report.set("reader_error", error.map_or(Json::Null, Json::str));
                phase = if started { "READY" } else { "BLOCKED" };
                write_report(&report, phase, &components)?;
            }
        }
        if started && retries.poll(&mut managed, &mut components, placement, &faults,
            &stop_path, shutdown_active, |worker, ready| {
                worker_restart_allowed(worker, ready, &live_status(config, &boot).ok()?)
            }) {
            phase = if managed.iter().all(|(name,c)| {
                let row = components.get(name);
                row.and_then(|v|v.str_field("process_state").ok()) == Some("COMPLETED")
                    || (!c.exit_observed && row.and_then(|v|v.str_field("status").ok()) == Some("READY"))
            }) { "READY" } else { "BLOCKED" };
            write_report(&report, phase, &components)?;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn run_with_placement(config_path: &Path, config: SupervisorConfig, placement: Option<&Json>) -> Result<()> {
    let faults = crate::faults::Context::beside(config_path, Some(config.mode.as_str()), Some(&config.scope), None);
    let boot = boot_namespace(&config.boot_file)
        .map_err(|e| EconError::InvalidInput(format!("boot: {e}")))?;
    std::fs::create_dir_all(&config.work_dir)
        .map_err(|e| EconError::InvalidInput(format!("work dir: {e}")))?;
    let mut managed: BTreeMap<String, Managed> = BTreeMap::new();
    let mut report_steps: Vec<Json> = Vec::new();
    let supervisor_start = Instant::now();
    let mut start_order = vec!["venue", "journal", "service", "reader", "worker"];
    if let Ok(names) = jsonutil::object(&jsonutil::load(config_path)?, "components")
        .map(|value| value.as_object().cloned())
    {
        if let Some(names) = names {
            start_order.retain(|name| names.contains_key(*name));
        }
    }
    for name in &start_order {
        let Some(spec) = config.components.get(*name) else { continue };
        if !spec.autostart {
            continue;
        }
        let handle = start_component(name, spec, placement)?;
        managed.insert(name.to_string(), Managed {
            handle,
            spec: spec.clone(),
            exit_observed: false,
        });
    }
    if let Some(placement) = placement {
        jsonutil::save_durable(&cpu_affinity::plan_path(config_path), placement)?;
    }
    // Wait for component readiness files where the component config exposes one.
    for (name, _managed) in managed.iter() {
        if let Ok(component_config) = jsonutil::load(&_managed.spec.config) {
            if let Some(ready) = component_config.get("ready_file").and_then(Json::as_str) {
                let ready = wait_ready(Path::new(ready), Duration::from_secs(20));
                if !ready {
                    faults.persist(&faults.observe("SUPERVISOR", "COMPONENT_READINESS", "BLOCKED", "READY_NOT_OBSERVED")
                        .set("evidence", Json::object().set("component", Json::str(name.as_str()))
                            .set("component_pid", Json::int(i64::from(_managed.handle.pid)))));
                }
                report_steps.push(
                    Json::object()
                        .set("step", Json::str(format!("ready:{name}")))
                        .set("ok", Json::Bool(ready))
                        .set(
                            "elapsed_ns",
                            Json::int(supervisor_start.elapsed().as_nanos() as i64),
                        ),
                );
            }
        }
    }
    let scenario = config.scenario.clone();
    // A failed tree stop can leave a descendant after its root exits.
    // Keep read and shutdown actions available, but never replace that lane.
    let mut unconfirmed = false;
    for step in &scenario {
        observe_exits(&mut managed, &faults);
        let action = step.str_field("action").unwrap_or("");
        let started = Instant::now();
        let mut result = Json::object()
            .set("action", Json::str(action))
            .set("at_ns", Json::int(supervisor_start.elapsed().as_nanos() as i64));
        let component = step.str_field("component").unwrap_or("");
        let running = action == "start"
            && managed.get_mut(component).is_some_and(|entry| !entry.handle.confirm_exit());
        if let Some(reason) = replacement_denial(action, unconfirmed, running) {
            report_steps.push(result.set("ok", Json::Bool(false))
                .set("component", Json::str(component)).set("error", Json::str(reason)));
            continue;
        }
        match action {
            "sleep" => {
                let ms = step.int_field("ms").unwrap_or(0) as u64;
                let end = Instant::now() + Duration::from_millis(ms);
                while let Some(remaining) = end.checked_duration_since(Instant::now()) {
                    std::thread::sleep(remaining.min(Duration::from_millis(250)));
                    observe_exits(&mut managed, &faults);
                }
                result = result.set("ok", Json::Bool(true));
            }
            "stop" => {
                let scope = ScopeId::new(step.str_field("scope").unwrap_or(&config.scope))?;
                let command = ControlCommand::new(
                    "supervisor",
                    format!("stop-{}", jsonutil::now_ns()),
                    config.mode,
                    scope.clone(),
                    step.int_field("expected_revision").unwrap_or(0) as u64,
                    None,
                    ControlAction::Stop {
                        scope,
                        reason: step.str_field("reason").unwrap_or("operator stop").to_string(),
                    },
                )?;
                match control(&config, &boot, command) {
                    Ok(reply) => {
                        result = result
                            .set("ok", Json::Bool(true))
                            .set("reply", reply)
                            .set("elapsed_ns", Json::int(started.elapsed().as_nanos() as i64))
                            .set("elapsed_ms", Json::int(started.elapsed().as_millis() as i64));
                    }
                    Err(err) => {
                        result = result
                            .set("ok", Json::Bool(false))
                            .set("error", Json::str(err.to_string()));
                    }
                }
            }
            "status" => {
                let command = ControlCommand::new(
                    "supervisor",
                    format!("status-{}", jsonutil::now_ns()),
                    config.mode,
                    ScopeId::new(&config.scope)?,
                    0,
                    None,
                    ControlAction::Status,
                )?;
                match control(&config, &boot, command) {
                    Ok(reply) => {
                        result = result.set("ok", Json::Bool(true)).set("reply", reply);
                    }
                    Err(err) => {
                        result = result
                            .set("ok", Json::Bool(false))
                            .set("error", Json::str(err.to_string()));
                    }
                }
            }
            "recover" => {
                let command = ControlCommand::new(
                    "supervisor",
                    format!("recover-{}", jsonutil::now_ns()),
                    config.mode,
                    ScopeId::new(&config.scope)?,
                    0,
                    step.str_field("approval_ref").ok().map(|s| s.to_string()),
                    ControlAction::RequestRecovery {
                        scope: ScopeId::new(&config.scope)?,
                        approval_ref: step.str_field("approval_ref").ok().map(|s| s.to_string()),
                    },
                )?;
                match control(&config, &boot, command) {
                    Ok(reply) => {
                        result = result.set("ok", Json::Bool(true)).set("reply", reply);
                    }
                    Err(err) => {
                        result = result
                            .set("ok", Json::Bool(false))
                            .set("error", Json::str(err.to_string()));
                    }
                }
            }
            "kill" => {
                let component = step.str_field("component").unwrap_or("");
                match managed.get_mut(component) {
                    Some(entry) => {
                        let kill_started = Instant::now();
                        let terminated = entry.handle.terminate_tree();
                        result = result.set("component", Json::str(component))
                            .set("ok", Json::Bool(terminated.is_ok()));
                        if terminated.is_ok() {
                            result = result.set("kill_to_confirmed_exit_ns",
                                Json::int(kill_started.elapsed().as_nanos() as i64));
                        } else {
                            unconfirmed = true;
                            result = result.set("error", Json::str("TREE_STOP_UNCONFIRMED"));
                        }
                    }
                    None => {
                        result = result.set("ok", Json::Bool(false)).set(
                            "error",
                            Json::str("unknown component"),
                        );
                    }
                }
            }
            "start" => {
                let component = step.str_field("component").unwrap_or("");
                match config.components.get(component) {
                    Some(spec) => {
                        let started_ok = start_component(component, spec, placement);
                        match started_ok {
                            Ok(handle) => {
                                managed.insert(
                                    component.to_string(),
                                    Managed {
                                        handle,
                                        spec: spec.clone(),
                                        exit_observed: false,
                                    },
                                );
                                let wait = crate::jsonutil::opt_int(step, "wait_ready_ms")
                                    .ok()
                                    .flatten()
                                    .unwrap_or(0) as u64;
                                if wait > 0 {
                                    let ready_path = jsonutil::load(&spec.config)
                                        .ok()
                                        .and_then(|c| {
                                            c.get("ready_file")
                                                .and_then(Json::as_str)
                                                .map(|s| s.to_string())
                                        });
                                    if let Some(path) = ready_path {
                                        let ready = wait_ready(
                                            Path::new(&path),
                                            Duration::from_millis(wait),
                                        );
                                        result = result.set("ready", Json::Bool(ready));
                                    }
                                }
                                result = result.set("ok", Json::Bool(true));
                            }
                            Err(err) => {
                                result = result
                                    .set("ok", Json::Bool(false))
                                    .set("error", Json::str(err.to_string()));
                            }
                        }
                    }
                    None => {
                        result = result.set("ok", Json::Bool(false)).set(
                            "error",
                            Json::str("unknown component"),
                        );
                    }
                }
            }
            "restart" => {
                let component = step.str_field("component").unwrap_or("");
                if managed.get_mut(component).is_some_and(|entry| entry.handle.terminate_tree().is_err()) {
                    unconfirmed = true;
                    report_steps.push(result.set("ok", Json::Bool(false))
                        .set("component", Json::str(component)).set("error", Json::str("TREE_STOP_UNCONFIRMED")));
                    continue;
                }
                match config.components.get(component) {
                    Some(spec) => match start_component(component, spec, placement) {
                        Ok(handle) => {
                            faults.persist(&faults.observe("SUPERVISOR", "COMPONENT_PROCESS", "RESTARTED",
                                "PROCESS_SPAWNED_PROGRESS_UNKNOWN").set("evidence", Json::object()
                                .set("component", Json::str(component)).set("component_pid", Json::int(i64::from(handle.pid)))));
                            managed.insert(
                                component.to_string(),
                                Managed {
                                    handle,
                                    spec: spec.clone(),
                                    exit_observed: false,
                                },
                            );
                            result = result.set("ok", Json::Bool(true));
                        }
                        Err(err) => {
                            result = result
                                .set("ok", Json::Bool(false))
                                .set("error", Json::str(err.to_string()));
                        }
                    },
                    None => {
                        result = result.set("ok", Json::Bool(false));
                    }
                }
            }
            "mark" => {
                result = result
                    .set("ok", Json::Bool(true))
                    .set("label", Json::str(step.str_field("label").unwrap_or("")));
            }
            other => {
                result = result
                    .set("ok", Json::Bool(false))
                    .set("error", Json::str(format!("unknown scenario action {other}")));
            }
        }
        report_steps.push(result);
    }
    let mut shutdown_results = Vec::new();
    observe_exits(&mut managed, &faults);
    if config.shutdown {
        for (name, entry) in managed.iter_mut() {
            let terminated = entry.handle.terminate_tree();
            unconfirmed |= terminated.is_err();
            shutdown_results.push(
                Json::object()
                    .set("component", Json::str(name.clone()))
                    .set("confirmed_exit", Json::Bool(terminated.is_ok())),
            );
        }
    }
    let report = Json::object()
        .set("schema", Json::str("myrmeon-supervisor-report/1"))
        .set("boot_namespace", Json::str(boot))
        .set("pid", Json::int(std::process::id() as i64))
        .set(
            "total_elapsed_ns",
            Json::int(supervisor_start.elapsed().as_nanos() as i64),
        )
        .set("steps", Json::array(report_steps))
        .set("shutdown", Json::array(shutdown_results));
    let report = if unconfirmed {
        report.set("shutdown_reason", Json::str("TREE_STOP_UNCONFIRMED"))
    } else {
        report
    };
    let report = match placement {
        Some(placement) => report.set("cpu_affinity", placement.clone()),
        None => report,
    };
    jsonutil::save(&config.report_path, &report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{failed_component, maintenance_handoff_ready};
    use myrmeon_core::json::Json;

    #[test]
    fn tree_failure_blocks_replacement_but_keeps_shutdown_and_inspection() {
        for action in ["start", "restart", "recover"] {
            assert_eq!(super::replacement_denial(action, true, false), Some("TREE_STOP_UNCONFIRMED"));
            assert_eq!(super::replacement_denial(action, false, false), None);
        }
        assert_eq!(super::replacement_denial("start", false, true), Some("COMPONENT_ALREADY_RUNNING"));
        for action in ["stop", "status", "kill"] {
            assert_eq!(super::replacement_denial(action, true, true), None);
        }
    }

    #[test]
    fn deferred_readers_require_same_recovered_service() {
        let old = Json::parse(r#"{"pid":7,"mode":"LIVE","scope":"test","boot_namespace":"test",
            "writer_instance_id":"current","status":"BLOCKED","restore_epoch":2,
            "economic_restore_complete":false,"stopped":true}"#).unwrap();
        let done = old.clone().set("economic_restore_complete", Json::Bool(true))
            .set("status", Json::str("READY")).set("stopped", Json::Bool(false));
        assert!(super::resumed_service(&old, &done));
        assert!(!super::resumed_service(&done, &done));
        for (key, value) in [
            ("pid", Json::int(8)), ("mode", Json::str("PAPER")), ("scope", Json::str("wrong")),
            ("writer_instance_id", Json::str("other")), ("restore_epoch", Json::int(3)),
            ("boot_namespace", Json::str("reboot")), ("stopped", Json::Bool(true)),
            ("status", Json::str("BLOCKED")), ("economic_restore_complete", Json::Bool(false)),
        ] {
            assert!(!super::resumed_service(&old, &done.clone().set(key, value)), "{key}");
        }
    }

    #[test]
    fn failed_launch_keeps_only_a_known_child_pid() {
        let failed = failed_component("startup".into(), Some(91));
        assert_eq!(failed.int_field("pid"), Ok(91));
        assert_eq!(failed.str_field("status"), Ok("FAILED"));
        assert!(failed_component("spawn".into(), None).get("pid").is_none());
    }

    #[test]
    fn reader_start_rechecks_stop_and_original_config_before_reporting_ready() {
        let dir = std::env::temp_dir().join(format!("reader-recheck-{}-{}",
            std::process::id(), myrmeon_platform::ipc::new_session_token()));
        std::fs::create_dir(&dir).unwrap();
        let stop = dir.join("stop.json");
        let config = dir.join("reader.json");
        let initial = Json::object().set("market", Json::str("original"));
        let pin = myrmeon_core::Digest::of_json(&initial);
        crate::jsonutil::save(&config, &initial).unwrap();
        let check = || super::deferred_reader_error(&stop, &config, pin);
        assert_eq!(check(), None);
        std::fs::write(&stop, "stopped").unwrap();
        assert_eq!(check(), Some("RECOVERY_STOPPED_DURING_READER_START"));
        std::fs::remove_file(&stop).unwrap();
        crate::jsonutil::save(&config, &Json::object()).unwrap();
        assert_eq!(check(), Some("REVIEWED_READER_CONFIGURATION_CHANGED"));
        std::fs::remove_file(&config).unwrap();
        assert_eq!(check(), Some("REVIEWED_READER_CONFIGURATION_CHANGED"));
        std::fs::remove_dir(dir).unwrap();
    }

    fn ready_pair() -> (Json, Json) {
        let reason = "maintenance-upgrade-test";
        let stop = Json::object()
            .set("schema", Json::str("myrmeon-stop-revoke/1"))
            .set("type", Json::str("STOP"))
            .set("scope", Json::str("test-scope"))
            .set("risk_domain", Json::str("test-domain"))
            .set("reason", Json::str(reason))
            .set("auth_generation", Json::int(7));
        let status = Json::object()
            .set("scope", Json::str("test-scope"))
            .set("risk_domain", Json::str("test-domain"))
            .set("stop_reason", Json::str(reason))
            .set("auth_generation", Json::int(7))
            .set("economic_stop_sequence", Json::int(11))
            .set("responsibilities", Json::object().set("sending_stopped", Json::Bool(true)))
            .set("stopped", Json::Bool(true))
            .set("gateway_stopped", Json::Bool(true))
            .set("send_control", Json::str("PARENT_STOP"))
            .set("pending_events", Json::int(0))
            .set("journal", Json::object()
                .set("produced_prefix", Json::int(12))
                .set("retained_events", Json::int(0)));
        (stop, status)
    }

    #[test]
    fn maintenance_handoff_requires_durable_stopped_writers_and_matching_core_stop() {
        let (stop, status) = ready_pair();
        assert!(maintenance_handoff_ready(&stop, &status, 12, 11));

        let mut emergency = stop.clone();
        emergency = emergency.set("reason", Json::str("user-emergency"));
        assert!(!maintenance_handoff_ready(&emergency, &status, 12, 11));

        let stale = stop.clone().set("reason", Json::str("maintenance-upgrade-forged"));
        assert!(!maintenance_handoff_ready(&stale, &status, 12, 11),
            "the prefix alone cannot override the durable core stop reason");

        let open_gate = status.clone().set("gateway_stopped", Json::Bool(false));
        assert!(!maintenance_handoff_ready(&stop, &open_gate, 12, 11));
        let pending = status.clone().set("pending_events", Json::int(1));
        assert!(!maintenance_handoff_ready(&stop, &pending, 12, 11));
        let unpersisted = status.clone().set("journal", Json::object()
            .set("produced_prefix", Json::int(13)).set("retained_events", Json::int(0)));
        assert!(!maintenance_handoff_ready(&stop, &unpersisted, 12, 11));
        assert!(!maintenance_handoff_ready(&stop, &status, 10, 11));
        let wrong_generation = status.clone().set("auth_generation", Json::int(8));
        assert!(!maintenance_handoff_ready(&stop, &wrong_generation, 12, 11));
        for field in ["auth_generation", "economic_stop_sequence", "risk_domain", "scope"] {
            let missing_stop = stop.clone();
            let missing_stop = match field {
                "auth_generation" => missing_stop.set("auth_generation", Json::Null),
                "risk_domain" => missing_stop.set("risk_domain", Json::Null),
                "scope" => missing_stop.set("scope", Json::Null),
                _ => missing_stop,
            };
            let missing_status = status.clone();
            let missing_status = match field {
                "auth_generation" => missing_status.set("auth_generation", Json::Null),
                "economic_stop_sequence" => missing_status.set("economic_stop_sequence", Json::Null),
                "risk_domain" => missing_status.set("risk_domain", Json::Null),
                "scope" => missing_status.set("scope", Json::Null),
                _ => missing_status,
            };
            assert!(!maintenance_handoff_ready(&missing_stop, &missing_status, 12, 11),
                "missing {field} must not prove a maintenance handoff");
        }
        let wrong_sequence = status.clone().set("economic_stop_sequence", Json::int(10));
        assert!(!maintenance_handoff_ready(&stop, &wrong_sequence, 12, 11));
        let wrong_domain = status.clone().set("risk_domain", Json::str("other-domain"));
        assert!(!maintenance_handoff_ready(&stop, &wrong_domain, 12, 11));
        let wrong_scope = status.clone().set("scope", Json::str("other-scope"));
        assert!(!maintenance_handoff_ready(&stop, &wrong_scope, 12, 11));
    }

    fn sealed_pair(count: i64) -> (Json, Json) {
        let (stop, status) = ready_pair();
        let common = |row: Json| row.set("mode", Json::str("LIVE_CONTROLLED"))
            .set("account_id", Json::str("synthetic")).set("boot_namespace", Json::str("boot"))
            .set("writer_instance_id", Json::str("writer")).set("writer_epoch", Json::int(3));
        let stop = common(stop).set("command_id", Json::str("stop"))
            .set("writer_state", Json::str("LANE_GATE_CLOSED"))
            .set("economic_stop_sequence", Json::int(11));
        let digest = myrmeon_core::Digest::of(b"close").hex();
        let status = common(status).set("type", Json::str(super::protocol::STATUS_REPORT))
            .set("pid", Json::int(123)).set("gateway_auth_generation", Json::int(7))
            .set("effective_stop_command_id", Json::str("stop")).set("seq", Json::int(12))
            .set("stop_durability", Json::Bool(true)).set("journal_stop_durable", Json::Bool(true))
            .set("economic_restore_complete", Json::Bool(true)).set("gateway_in_flight", Json::int(0))
            .set("core_pending_events", Json::int(0)).set("journal_deferred_batches", Json::int(0))
            .set("historical_order_read_pending", Json::Bool(false))
            .set("unresolved_settlement", Json::Bool(false)).set("open_orders", Json::int(count))
            .set("responsibilities", Json::object().set("sending_stopped", Json::Bool(true))
                .set("order_count", Json::int(count)).set("pending_installations", Json::int(0))
                .set("pending_fills", Json::int(0)).set("settlement_pending", Json::Bool(false)))
            .set("financial_reconciliation", Json::object().set("unclaimed_count", Json::int(0))
                .set("terminal_missing_detail_count", Json::int(0)))
            .set("journal", Json::object().set("session", Json::str("journal"))
                .set("epoch", Json::int(3)).set("durable_digest", Json::str(&digest))
                .set("received_prefix", Json::int(12)).set("produced_prefix", Json::int(12))
                .set("durable_prefix", Json::int(12)).set("retained_events", Json::int(0))
                .set("pending_bytes", Json::int(0)))
            .set("shutdown", Json::object().set("phase", Json::str("SEALED"))
                .set("failure", Json::Null)
                .set("command_id", Json::str("request"))
                .set("stop_digest", Json::str(myrmeon_core::Digest::of_json(&stop).hex()))
                .set("writers_drained", Json::Bool(true)).set("reports_drained", Json::Bool(true))
                .set("gateway_facts", Json::int(2)).set("venue_reports", Json::int(1))
                .set("accepted_reports", Json::int(1)).set("sequence", Json::int(12))
                .set("digest", Json::str(digest)).set("obligation_count", Json::int(count))
                .set("proof", Json::str("JOURNAL_BOUNDARY")));
        (stop, status)
    }

    #[test]
    fn shutdown_both_exits_require_live_identity_and_sealed_ingress() {
        for count in [0, 1] {
            let (stop, status) = sealed_pair(count);
            let check = |s: &Json| super::verified_shutdown(&stop, s, "request", "boot", 123);
            let mut incomplete = status.get("shutdown").unwrap().as_object().unwrap().clone();
            incomplete.remove("failure");
            assert!(check(&status.clone().set("shutdown", Json::Object(incomplete))).is_none());
            assert!(check(&status).is_some());
            for field in ["writer_instance_id", "boot_namespace", "risk_domain", "scope", "account_id",
                "auth_generation", "writer_epoch", "effective_stop_command_id", "economic_stop_sequence",
                "gateway_stopped", "gateway_auth_generation", "journal_stop_durable", "stop_durability",
                "core_pending_events", "journal_deferred_batches", "historical_order_read_pending", "seq"] {
                assert!(check(&status.clone().set(field, Json::Null)).is_none(), "{field}");
            }
            let proof = status.get("shutdown").unwrap().clone();
            for (field, value) in [("phase", Json::str("DRAINING")), ("command_id", Json::str("other")),
                ("failure", Json::str("LATE_REPORT")),
                ("writers_drained", Json::Bool(false)), ("reports_drained", Json::Bool(false)),
                ("accepted_reports", Json::int(2)), ("sequence", Json::int(11)), ("digest", Json::str("stale"))] {
                assert!(check(&status.clone().set("shutdown", proof.clone().set(field, value))).is_none());
            }
            for (field, value) in [("received_prefix", Json::int(11)), ("session", Json::Null),
                ("pending_bytes", Json::int(2)), ("retained_events", Json::int(1))] {
                let journal = status.get("journal").unwrap().clone().set(field, value);
                assert!(check(&status.clone().set("journal", journal)).is_none());
            }
            let legacy = status.clone().set("shutdown", proof.set("proof", Json::str("LEGACY_DRAIN_NO_CLOSE_RECORD")));
            assert!(check(&legacy).is_none());
            for mode in ["PAPER", "LIVE"] {
                let with_mode = |s: Json| s.set("mode", Json::str(mode));
                let target = with_mode(stop.clone());
                let verify = |s: &Json| {
                    let proof = s.get("shutdown").unwrap().clone().set("stop_digest",
                        Json::str(myrmeon_core::Digest::of_json(&target).hex()));
                    let current = with_mode(s.clone()).set("shutdown", proof);
                    super::verified_shutdown(&target, &current, "request", "boot", 123).is_some()
                };
                assert_eq!(verify(&status), mode == "PAPER");
                assert_eq!(verify(&legacy), mode == "LIVE" && count == 0);
            }
            assert!(super::verified_shutdown(&stop, &status, "request", "other", 123).is_none());
            assert!(super::verified_shutdown(&stop, &status, "request", "boot", 999).is_none());
        }
    }

    #[test]
    fn order_isolation_reader_requires_resumed_writer_and_never_promotes_a_worker() {
        let original = Json::parse(r#"{"pid":7,"mode":"LIVE","scope":"test","boot_namespace":"test",
            "writer_instance_id":"current","status":"BLOCKED","restore_epoch":2,
            "economic_restore_complete":false,"stopped":true}"#).unwrap();
        let ready = original.clone().set("status", Json::str("READY"))
            .set("recovery_basis", Json::str("ORDER_RESERVES_RETAINED"))
            .set("personal_review_ready", Json::Bool(true)).set("stopped", Json::Bool(false));
        let live = ready.clone().set("type", Json::str("STATUS_REPORT"))
            .set("gateway_stopped", Json::Bool(false)).set("send_control", Json::str("AUTHORIZED"))
            .set("shutdown", Json::object().set("phase", Json::str("IDLE")));
        assert!(super::eligible_service_ready(&original, &ready, 7, "test", "test", super::Mode::Live));
        assert!(super::same_running_service(&ready, &live));
        let worker = Json::object().set("strategy_id", Json::str("s"));
        assert_eq!(super::worker_restart_allowed(&worker, &ready, &live), Some(false));
        let scoped = |doc: Json| doc.set("stopped", Json::Bool(true)).set("scoped_worker_ready", Json::Bool(true));
        let scoped_ready = scoped(ready.clone());
        let scoped_live = scoped(live.clone()).set("gateway_stopped", Json::Bool(true))
            .set("send_control", Json::str("AWAITING_SEND_GRANT"));
        assert!(super::eligible_service_ready(&original, &scoped_ready, 7, "test", "test", super::Mode::Live));
        assert!(super::same_running_service(&scoped_ready, &scoped_live));
        assert_eq!(super::worker_restart_allowed(&worker, &scoped_ready, &scoped_live), Some(false));
        for (key, value) in [("writer_instance_id", Json::str("other")), ("scoped_worker_ready", Json::Bool(false)),
            ("gateway_stopped", Json::Bool(false)), ("send_control", Json::str("PARENT_STOP"))] {
            assert!(!super::same_running_service(&scoped_ready, &scoped_live.clone().set(key, value)), "{key}");
        }
        for (key, value) in [("writer_instance_id", Json::str("other")),
            ("restore_epoch", Json::int(3)), ("recovery_basis", Json::str("incomplete")),
            ("stopped", Json::Bool(true)), ("gateway_stopped", Json::Bool(true)),
            ("send_control", Json::str("PARENT_STOP")), ("personal_review_ready", Json::Bool(false))] {
            assert!(!super::same_running_service(&ready, &live.clone().set(key, value)), "{key}");
        }
    }

    #[test]
    fn shutdown_refusal_does_not_replace_live_reader_or_restart_a_stopped_worker() {
        let old = Json::object().set("status", Json::str("FAILED"));
        let ready = Json::parse(r#"{"pid":7,"mode":"LIVE","scope":"test","boot_namespace":"test",
            "writer_instance_id":"current","status":"READY","restore_epoch":2,
            "economic_restore_complete":true,"stopped":false}"#).unwrap();
        let live = ready.clone().set("type", Json::str("STATUS_REPORT"))
            .set("gateway_stopped", Json::Bool(false))
            .set("consumed_single_strategy", Json::Null)
            .set("stopped_strategies", Json::array(vec![]))
            .set("shutdown", Json::object().set("phase", Json::str("IDLE")));
        assert!(super::eligible_service_ready(&old, &ready, 7, "test", "test", super::Mode::Live));
        assert!(!super::eligible_service_ready(&old, &ready, 8, "test", "test", super::Mode::Live));
        let worker = Json::object().set("strategy_id", Json::str("s"));
        let allowed = |status: &Json| super::worker_restart_allowed(&worker, &ready, status);
        assert_eq!(allowed(&live), Some(true));
        for (field, val) in [("stopped_strategies", Json::array(vec![Json::str("s")])),
            ("consumed_single_strategy", Json::str("s")), ("gateway_stopped", Json::Bool(true)),
            ("shutdown", Json::object().set("phase", Json::str("DRAINING"))),
            ("writer_instance_id", Json::str("stale"))] {
            assert_eq!(allowed(&live.clone().set(field, val)), Some(false));
        }
    }
}
