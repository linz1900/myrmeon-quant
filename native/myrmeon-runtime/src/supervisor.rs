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
    let mut message = protocol::control_message(&command);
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

fn shutdown_ready(config: &SupervisorConfig, boot: &str, stop_path: &Path) -> Result<Option<&'static str>> {
    let stop = jsonutil::load(stop_path)?;
    let command = ControlCommand::new("supervisor", format!("status-{}", jsonutil::now_ns()),
        config.mode, ScopeId::new(&config.scope)?, 0, None, ControlAction::Status)?;
    let status = control(config, boot, command)?;
    let journal = jsonutil::object(&status, "journal")?;
    let reconciliation = jsonutil::object(&status, "financial_reconciliation")?;
    let stop_seq = stop.int_field("economic_stop_sequence")?;
    let durable = journal.int_field("durable_prefix")?;
    let base = stop.str_field("scope") == Ok(&*config.scope)
        && stop.str_field("mode") == Ok(config.mode.as_str())
        && stop.str_field("writer_state") == Ok("LANE_GATE_CLOSED")
        && stop_seq > 0 && durable >= stop_seq
        && status.bool_field("stopped") == Ok(true)
        && status.bool_field("gateway_stopped") == Ok(true)
        && journal.int_field("produced_prefix") == Ok(durable)
        && journal.int_field("retained_events") == Ok(0);
    if !base { return Ok(None); }
    if status.bool_field("economic_restore_complete") == Ok(true)
        && status.bool_field("unresolved_settlement") == Ok(false)
        && status.int_field("open_orders") == Ok(0)
        && reconciliation.int_field("unclaimed_count") == Ok(0)
        && reconciliation.int_field("terminal_missing_detail_count") == Ok(0)
    { return Ok(Some("RECONCILED_SHUTDOWN")); }
    if maintenance_handoff_ready(&stop, &status, durable, stop_seq) {
        return Ok(Some("MAINTENANCE_HANDOFF_DURABLE_AND_WRITERS_STOPPED"));
    }
    Ok(None)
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

fn start_managed(name: &str, spec: &ComponentSpec, placement: Option<&Json>,
    managed: &mut BTreeMap<String, Managed>) -> Result<Json> {
    let mut handle = start_component(name, spec, placement)?;
    let ready = current_ready(spec, &mut handle);
    managed.insert(name.to_owned(), Managed { handle, spec: spec.clone(), exit_observed: false });
    ready
}

// A late READY must be the blocked Service promoting its own recovery.
// Never start a Worker or retry a component that has already run.
fn resumed_service(original: &Json, next: &Json) -> bool {
    original.str_field("status") == Ok("BLOCKED")
        && original.bool_field("economic_restore_complete") == Ok(false)
        && original.int_field("restore_epoch").is_ok_and(|epoch| epoch >= 2)
        && original.str_field("writer_instance_id").is_ok_and(|id| !id.is_empty())
        && ["pid", "writer_instance_id", "scope", "mode", "restore_epoch", "boot_namespace"]
            .iter().all(|key| original.get(key).is_some() && original.get(key) == next.get(key))
        && next.str_field("status") == Ok("READY")
        && next.bool_field("stopped") == Ok(false)
        && next.bool_field("economic_restore_complete") == Ok(true)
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
    let personal_mode = config.mode == Mode::Live
        || (cfg!(feature = "capital-controlled-fixtures") && config.mode == Mode::LiveControlled);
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
                components = components.set(name, Json::object().set("status", Json::str("FAILED"))
                    .set("detail", Json::str(err.to_string())));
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
    // Do not turn a failed initial validation into a retry.
    let mut started = phase == "READY";
    if started || managed.len() != 2 || !managed.contains_key("journal")
        || components.get("service").is_none_or(|s| s.str_field("status") != Ok("BLOCKED"))
    {
        deferred.clear();
    }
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
            report = report.set("shutdown_command_id", Json::str(request_id));
            if let Some(kind) = shutdown_ready(config, &boot, &stop_path).unwrap_or(None) {
                report = report.set("shutdown_reason", Json::str(kind));
                let mut confirmed = true;
                for &name in names.iter().rev() {
                    if let Some(child) = managed.get_mut(name) {
                        if !child.handle.confirm_exit() && child.handle.terminate_tree().is_err() {
                            confirmed = false;
                        }
                    }
                }
                return write_report(&report, if confirmed { "EXITED" } else { "SHUTDOWN_UNCONFIRMED" }, &components);
            }
            report = report.set("shutdown_reason", Json::str("DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED"));
            write_report(&report, phase, &components)?;
        }
        if !deferred.is_empty() && report.get("shutdown_command_id").is_none()
            && managed.values().all(|child| !child.exit_observed)
        {
            if let Ok(next) = jsonutil::load(&config.work_dir.join("service-ready.json")) {
                if components.get("service").is_some_and(|old| resumed_service(old, &next)) {
                    let plan = std::mem::take(&mut deferred);
                    let issue = |(name, digest): &(&str, myrmeon_core::Digest)|
                        deferred_reader_error(&stop_path, &config.components[*name].config, *digest);
                    if let Some(error) = plan.iter().find_map(issue) {
                        report = report.set("reader_error", Json::str(error));
                        write_report(&report, "BLOCKED", &components)?;
                        continue;
                    }
                    components = components.set("service", next);
                    for &(name, digest) in &plan {
                        if let Some(error) = issue(&(name, digest)) {
                            report = report.set("reader_error", Json::str(error));
                            break;
                        }
                        write_report(&report, "STARTING", &components)?;
                        let row = start_managed(name, &config.components[name], placement, &mut managed)
                            .unwrap_or_else(|e| Json::object().set("status", Json::str("FAILED"))
                                .set("detail", Json::str(e.to_string())));
                        let ready = row.str_field("status") == Ok("READY");
                        components = components.set(name, row);
                        if !ready { break; }
                    }
                    // A Reader may spend seconds starting. STOP and configuration
                    // changes during that wait must not turn into a READY report.
                    if let Some(error) = plan.iter().find_map(issue) {
                        report = report.set("reader_error", Json::str(error));
                    }
                    started = report.get("reader_error").is_none()
                        && config.components.keys().all(|name| components.get(name)
                        .is_some_and(|row| row.str_field("status") == Ok("READY")))
                        && managed.values_mut().all(|child| child.handle.wait_timeout(Duration::ZERO).is_none());
                    phase = if started { "READY" } else { "BLOCKED" };
                    write_report(&report, phase, &components)?;
                }
            }
        }
        if started && retries.poll(&mut managed, &mut components, placement, &faults,
            &stop_path, report.get("shutdown_command_id").is_some()) {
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
    for step in &scenario {
        observe_exits(&mut managed, &faults);
        let action = step.str_field("action").unwrap_or("");
        let started = Instant::now();
        let mut result = Json::object()
            .set("action", Json::str(action))
            .set("at_ns", Json::int(supervisor_start.elapsed().as_nanos() as i64));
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
                        result = result
                            .set("component", Json::str(component))
                            .set("ok", Json::Bool(terminated.is_ok()))
                            .set(
                                "kill_to_confirmed_exit_ns",
                                Json::int(kill_started.elapsed().as_nanos() as i64),
                            );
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
                if let Some(entry) = managed.get_mut(component) {
                    let _ = entry.handle.terminate_tree();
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
    let report = match placement {
        Some(placement) => report.set("cpu_affinity", placement.clone()),
        None => report,
    };
    jsonutil::save(&config.report_path, &report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::maintenance_handoff_ready;
    use myrmeon_core::json::Json;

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
}
