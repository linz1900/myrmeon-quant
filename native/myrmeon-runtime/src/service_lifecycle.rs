//! Paper-only management on the existing authenticated trading-service lane.
//! Persistent commands and approvals are separate from ephemeral Worker sessions.
use super::*;
use myrmeon_core::strategy::{ExecutionAuthorization, Program, StrategyManifest};
use std::process::{Child, Command, Stdio};

const VERSION: &str = "myrmeon-strategy-control/1";
fn invalid(reason: &str) -> EconError {
    EconError::InvalidInput(reason.into())
}
fn object<'a>(doc: &'a Json, field: &str) -> Result<&'a Json> {
    doc.get(field)
        .ok_or_else(|| invalid(&format!("missing {field}")))
}
fn field<'a>(doc: &'a Json, key: &str) -> Option<&'a str> {
    doc.get(key).and_then(Json::as_str)
}
/// Attribution is descriptive metadata from the service-owned, already verified approval.
fn creator_from_approval(approval: &Json) -> Option<Json> {
    fn label(value: &str, max: usize) -> Option<&str> {
        let value = value.trim();
        (!value.is_empty() && value.len() <= max && !value.chars().any(char::is_control))
            .then_some(value)
    }
    let creator = approval.get("creator_attribution")?;
    let display_name = label(field(creator, "display_name")?, 180)?;
    let approved_by = label(field(approval, "approved_by")?, 180)?;
    let mut attribution = Json::object()
        .set("display_name", Json::str(display_name))
        .set("approved_by", Json::str(approved_by))
        .set("source", Json::str("PARENT_APPROVAL"));
    if let Some(reference) = field(creator, "stable_ref").and_then(|v| label(v, 220)) {
        attribution = attribution.set("stable_ref", Json::str(reference));
    }
    Some(attribution)
}

fn hash(text: &str) -> String {
    myrmeon_core::sha256::hex(&myrmeon_core::sha256::sha256(text.as_bytes()))
}
fn tagged(doc: &Json, group: &str, key: &str, value: Json) -> Json {
    doc.clone().set(
        group,
        doc.get(group)
            .cloned()
            .unwrap_or_else(Json::object)
            .set(key, value),
    )
}
pub(super) struct Manager {
    config: Json,
    path: PathBuf,
    allowed: BTreeSet<String>,
    store: Json,
    addr: String,
    children: BTreeMap<String, Child>,
    tickets: BTreeMap<String, String>,
    ready: BTreeMap<String, u64>,
    offline: BTreeMap<StrategyId, OfflineWorker>,
    recoveries: BTreeMap<StrategyId, WorkerRecovery>,
    retired_inputs: BTreeSet<(StrategyId, Digest)>,
    pub(super) latest: BTreeMap<String, NormalizedMarketEvent>,
}
impl Manager {
    pub(super) fn open(
        config: &ServiceConfig,
        addr: String,
    ) -> Result<Option<Self>> {
        let path = config.status_file.with_extension("paper-registry.json");
        let exists = path.try_exists().map_err(|e| invalid(&e.to_string()))?;
        let enrollment=config.status_file.with_extension("paper-management.json");
        let enrolled=enrollment.try_exists().map_err(|e| invalid(&e.to_string()))?;
        if enrolled && !exists {return Err(invalid("PAPER_REGISTRY_RESTORE_REQUIRED"));}
        let Some(policy) = config.strategy_management.as_ref() else {
            if exists || enrolled {
                return Err(invalid("PAPER_MANAGEMENT_POLICY_REQUIRED"));
            }
            return Ok(None);
        };
        if config.mode != Mode::Paper {
            return Err(invalid("strategy_management requires PAPER"));
        }
        policy.str_field("principal")?;
        policy.str_field("approvals_file")?;
        let tags = object(policy, "managed_strategies")?
            .as_array()
            .ok_or_else(|| invalid("managed_strategies array required"))?;
        let mut allowed = BTreeSet::new();
        for tag in tags {
            let id = StrategyId::new(
                tag.as_str()
                    .ok_or_else(|| invalid("invalid managed strategy"))?,
            )?;
            if !allowed.insert(id.as_str().to_owned()) {
                return Err(invalid("duplicate managed strategy"));
            }
        }
        let store = if exists {
            let stored = jsonutil::load(&path)?;
            if stored.str_field("schema")? != "myrmeon-paper-registry/1"
                || field(&stored, "scope") != Some(config.scope.as_str())
                || field(&stored, "domain") != Some(&config.risk_domain)
            {
                return Err(invalid("invalid Paper registry identity"));
            }
            for group in ["entries", "receipts", "used"] {
                if object(&stored, group)?.as_object().is_none() {
                    return Err(invalid("invalid Paper registry"));
                }
            }
            stored
        } else {
            let empty = Json::object()
                .set("schema", Json::str("myrmeon-paper-registry/1"))
                .set("scope", Json::str(config.scope.as_str()))
                .set("domain", Json::str(&config.risk_domain))
                .set("entries", Json::object())
                .set("receipts", Json::object())
                .set("used", Json::object());
            jsonutil::save_durable(&path, &empty)?;
            empty
        };
        let marker=Json::object().set("schema",Json::str("myrmeon-paper-enrollment/1")).set("scope",Json::str(config.scope.as_str())).set("risk_domain",Json::str(&config.risk_domain));
        if enrolled {
            if jsonutil::load(&enrollment)? != marker {return Err(invalid("PAPER_ENROLLMENT_IDENTITY_MISMATCH"));}
        }else{jsonutil::save_durable(&enrollment,&marker)?;}
        Ok(Some(Self {
            config: policy.clone(),
            allowed,
            path,
            store,
            addr,
            children: BTreeMap::new(),
            tickets: BTreeMap::new(),
            ready: BTreeMap::new(),
            offline: BTreeMap::new(),
            recoveries: BTreeMap::new(),
            retired_inputs: BTreeSet::new(),
            latest: BTreeMap::new(),
        }))
    }
    fn row(&self, id: &str) -> Option<&Json> {
        self.store.get("entries")?.get(id)
    }
    fn save(&mut self, store: Json) -> Result<()> {
        jsonutil::save_durable(&self.path, &store)?;
        self.store = store;
        Ok(())
    }
    fn approved(&self, reference: &str) -> Result<Json> {
        self.approved_action(reference, "deploy", "submit_strategy_plan")
    }

    fn approved_action(&self, reference: &str, scope: &str, action: &str) -> Result<Json> {
        let doc = jsonutil::load(Path::new(self.config.str_field("approvals_file")?))?;
        if doc.str_field("schema")? != "myrmeon-mcp-approvals/1" {
            return Err(invalid("APPROVAL_STORE_INVALID"));
        }
        let rows = object(&doc, "approvals")?
            .as_array()
            .ok_or_else(|| invalid("APPROVAL_STORE_INVALID"))?;
        let mut matches = rows
            .iter()
            .filter(|r| field(r, "approval_ref") == Some(reference));
        let row = matches.next().ok_or_else(|| invalid("APPROVAL_UNKNOWN"))?;
        if matches.next().is_some()
            || row.get("used").and_then(Json::as_bool) == Some(true)
            || row.int_field("expires_at_ns")? <= jsonutil::now_ns()
            || field(row, "scope") != Some(scope)
            || field(row, "action") != Some(action)
            || field(row, "mode") != Some("PAPER")
            || field(row, "principal") != field(&self.config, "principal")
            || field(row, "approved_by")
                .is_none_or(|v| v.is_empty() || ["self", "mcp"].contains(&v))
        {
            return Err(invalid("APPROVAL_REJECTED"));
        }
        Ok(row.clone())
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        for child in self.children.values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
pub(super) fn managed(rt: &Runtime, id: &str) -> bool {
    rt.lifecycle
        .as_ref()
        .is_some_and(|m| m.allowed.contains(id) || m.row(id).is_some())
}
pub(super) fn execution_authorization(
    rt: &Runtime,
    id: &StrategyId,
) -> Option<ExecutionAuthorization> {
    ExecutionAuthorization::from_json(
        rt.lifecycle
            .as_ref()?
            .row(id.as_str())?
            .get("deadline_authorization")?,
    )
    .ok()
}
fn current(rt: &Runtime, id: &str) -> Option<Json> {
    let manager = rt.lifecycle.as_ref()?;
    let row = manager.row(id)?;
    let strategy = StrategyId::new(id).ok()?;
    let attached = manager
        .ready
        .get(id)
        .is_some_and(|sid| rt.worker_by_strategy.get(&strategy) == Some(sid));
    let stop_id = latest_scoped_stop(rt, &strategy);
    let release = field(row, "releases_stop_command_id");
    let pending_replacement = field(row, "stage") == Some("INSTALLED")
        && release.is_some()
        && stop_id.as_deref() == release;
    let stopped = rt.stopped_strategies.contains(&strategy) && !pending_replacement;
    let expired = row.int_field("expires_at_ns").unwrap_or(0) <= jsonutil::now_ns();
    let permitted = manager.allowed.contains(id)
        && !rt.stopped
        && !rt.gateway.is_strategy_stopped(&strategy)
        && !rt.gateway.identity_conflicted(&strategy)
        && rt.economic_restore_complete
        && row.int_field("generation").ok() == Some(rt.core().auth_generation() as i64)
        && !expired;
    let active = attached && permitted && field(row, "stage") == Some("ACTIVE");
    let active = active && rt.gateway.strategy_lease_active(&strategy);
    let recovery = manager.recoveries.get(&strategy);
    let clean_attached = attached && !expired && field(row, "stage") == Some("RESTORED_CLEAN");
    let stage = if clean_attached {
        "RESTORED_CLEAN"
    } else if stopped {
        "STOPPED"
    } else if field(row, "stage") == Some("REJECTED") {
        "REJECTED"
    } else if active {
        "ACTIVE"
    } else if let Some(recovery) = recovery.filter(|r| !matches!(r.phase, RecoveryPhase::Recovered)) {
        if matches!(recovery.phase, RecoveryPhase::Blocked(_)) { "RECOVERY_BLOCKED" } else { "RECOVERING" }
    } else if attached {
        "WORKER_READY"
    } else {
        "INSTALLED"
    };
    Some(
        row.clone()
            .set("stage", Json::str(stage))
            .set("status", Json::str(stage))
            .set("active", Json::Bool(active))
            .set("worker_ready", Json::Bool(attached && (!stopped || clean_attached)))
            .set(
                "worker_session",
                if attached && (!stopped || clean_attached) {
                    manager.ready.get(id).map(|sid| Json::int(*sid as i64)).unwrap_or(Json::Null)
                } else {
                    Json::Null
                },
            )
            .set("stopped", Json::Bool(stopped))
            .set("scoped_stop_command_id", stop_id.map_or(Json::Null, Json::str))
            .set("worker_pid", manager.children.get(id).map_or(Json::Null, |child| Json::int(child.id() as i64)))
            .set("worker_recovery", recovery.map_or(Json::Null, WorkerRecovery::public))
            .set("authorization_expired", Json::Bool(expired)),
    )
}
fn latest_scoped_stop(rt: &Runtime, strategy: &StrategyId) -> Option<String> {
    let target = gateway::StopTarget::strategy(strategy);
    rt.gateway.stop_records().into_iter().rev()
        .find(|record| record.target == target)
        .map(|record| record.command_id)
}

pub(super) fn admit(rt: &Runtime, id: &StrategyId, session: u64) -> bool {
    if !managed(rt, id.as_str()) {
        return true;
    }
    let Some(m) = rt.lifecycle.as_ref() else {
        return false;
    };
    m.allowed.contains(id.as_str())
        && rt.gateway.strategy_lease_active(id)
        && m.ready.get(id.as_str()) == Some(&session)
        && m.row(id.as_str()).is_some_and(|row| {
            field(row, "stage") == Some("ACTIVE")
                && row.int_field("generation").ok() == Some(rt.core().auth_generation() as i64)
                && row.int_field("expires_at_ns").unwrap_or(0) > jsonutil::now_ns()
        })
}
pub(super) fn worker_allowed(
    rt: &Runtime,
    id: &str,
    msg: &Json,
    manifest: &StrategyManifest,
) -> bool {
    if !managed(rt, id) {
        return true;
    }
    let Some(m) = rt.lifecycle.as_ref() else {
        return false;
    };
    if !m.allowed.contains(id) {
        return false;
    }
    let Some(row) = m.row(id) else { return false };
    let Some(token) = m.tickets.get(id) else {
        return false;
    };
    let restarting = m.recoveries.get(&manifest.strategy_id)
        .is_some_and(|recovery| matches!(recovery.phase, RecoveryPhase::Launching));
    field(msg, "management_ticket") == Some(token.as_str())
        && (field(row, "stage") == Some("INSTALLED") || clean_restore_expected(rt, &manifest.strategy_id).is_some()
            || restarting && may_recover(rt, &manifest.strategy_id))
        && field(msg, "paper_recovery_policy") == Some(crate::worker::paper_recovery_policy(manifest))
        && field(row, "manifest_digest") == Some(&manifest.digest().hex())
        && field(msg, "mode") == Some("PAPER")
        && field(msg, "logical_run") == Some(&rt.config.logical_run)
        && field(msg, "execution_instrument")
            == row
                .get("execution_scope")
                .and_then(|v| field(v, "instrument"))
        && msg
            .get("program")
            .and_then(|v| Program::from_json(v).ok())
            .is_some_and(|p| field(row, "program_digest") == Some(&p.digest().hex()))
}
pub(super) fn ready(rt: &mut Runtime, sid: u64, msg: &Json) -> bool {
    let Some(id) = rt.sessions.get(&sid).and_then(|s| s.strategy.clone()) else {
        return false;
    };
    if !managed(rt, id.as_str()) || rt.worker_by_strategy.get(&id) != Some(&sid) {
        return false;
    }
    if let Some(recovery) = rt.lifecycle.as_ref().and_then(|m| m.recoveries.get(&id)) {
        if let RecoveryPhase::Replaying { input_head, accepted } = recovery.phase {
            return recovery_barrier(rt, id, sid, msg, input_head, accepted);
        }
        return false;
    }
    if pending_clean_restore(rt, &id).is_some() {
        let Some(expected) = clean_restore_expected(rt, &id) else { return false; };
        let Some(actual) = msg.get("clean_restore") else { return false; };
        let Some(verified) = durable_supervisor_for_session(rt, sid)
            .and_then(|supervisor| supervisor.lock().ok()?.clean_restore_facts.clone()) else { return false; };
        if actual != &verified
            || field(msg, "outcome") != Some("EQUIVALENT_RESTORE")
            || msg.get("generation") != expected.get("generation")
            || msg.get("manifest_digest") != expected.get("manifest_digest")
            || msg.get("input_cursor") != verified.get("input_cursor")
            || msg.get("accepted_cursor") != verified.get("accepted_cursor") {
            return false;
        }
        let row = expected.clone().set("stage", Json::str("RESTORED_CLEAN"))
            .set("clean_restore_verified", verified);
        let m = rt.lifecycle.as_mut().unwrap();
        if m.save(tagged(&m.store, "entries", id.as_str(), row)).is_err() {
            return false;
        }
        m.tickets.remove(id.as_str());
        m.ready.insert(id.as_str().into(), sid);
        return true;
    }
    let m = rt.lifecycle.as_mut().unwrap();
    let Some(row) = m.row(id.as_str()) else {
        return false;
    };
    if field(msg, "manifest_digest") != field(row, "manifest_digest")
        || msg.get("generation") != row.get("generation")
        || !m.tickets.contains_key(id.as_str())
    {
        return false;
    }
    m.tickets.remove(id.as_str());
    m.ready.insert(id.as_str().into(), sid);
    true
}
pub(super) fn capture(rt: &mut Runtime, events: &[NormalizedMarketEvent]) {
    if let Some(manager) = &mut rt.lifecycle {
        for event in events {
            if manager
                .latest
                .get(&event.binding.alias)
                .is_none_or(|prior| {
                    (
                        event.source_generation,
                        event.source_sequence,
                        event.available_at_ns,
                    ) >= (
                        prior.source_generation,
                        prior.source_sequence,
                        prior.available_at_ns,
                    )
                })
            {
                manager
                    .latest
                    .insert(event.binding.alias.clone(), event.clone());
            }
        }
    }
}

pub(super) struct OfflineWorker {
    pub(super) session: Session,
    pub(super) head_at_disconnect: u64,
}

#[derive(Clone, Copy)]
pub(super) enum RecoveryPhase {
    Launching,
    Replaying { input_head: u64, accepted: u64 },
    Draining { input_head: u64, accepted: u64 },
    Recovered,
    Blocked(&'static str),
}

struct WorkerRecovery {
    phase: RecoveryPhase,
    old_pid: u32,
    new_pid: Option<u32>,
    old_session: Option<u64>,
    started: Instant,
    observed_at_ns: i64,
    proof: Option<Json>,
}

impl WorkerRecovery {
    fn public(&self) -> Json {
        let (phase, reason) = match self.phase {
            RecoveryPhase::Launching => ("LAUNCHING", None),
            RecoveryPhase::Replaying { .. } => ("RESTORING", None),
            RecoveryPhase::Draining { .. } => ("CATCHING_UP", None),
            RecoveryPhase::Recovered => ("PROGRESS_CONFIRMED", None),
            RecoveryPhase::Blocked(reason) => ("BLOCKED", Some(reason)),
        };
        Json::object().set("phase", Json::str(phase))
            .set("reason", reason.map_or(Json::Null, Json::str))
            .set("old_pid", Json::int(self.old_pid as i64))
            .set("old_session", self.old_session.map_or(Json::Null, |sid| Json::int(sid as i64)))
            .set("new_pid", self.new_pid.map_or(Json::Null, |pid| Json::int(pid as i64)))
            .set("exit_observed_at_ns", Json::int(self.observed_at_ns))
            .set("proof", self.proof.clone().unwrap_or(Json::Null))
    }
}

fn may_recover(rt: &Runtime, id: &StrategyId) -> bool {
    let Some(m) = rt.lifecycle.as_ref() else { return false; };
    rt.config.mode == Mode::Paper && m.allowed.contains(id.as_str())
        && !rt.stopped && !rt.core().is_stopped() && !rt.gateway.is_stopped()
        && !rt.stopped_strategies.contains(id) && !rt.gateway.is_strategy_stopped(id)
        && !rt.gateway.identity_conflicted(id) && rt.economic_restore_complete
        && rt.gateway.strategy_lease_active(id)
        && m.row(id.as_str()).is_some_and(|row| field(row, "stage") == Some("ACTIVE")
            && row.int_field("generation").ok() == Some(rt.core().auth_generation() as i64)
            && row.int_field("expires_at_ns").unwrap_or(0) > jsonutil::now_ns())
}

pub(super) fn history_head(session: &Session) -> Option<u64> {
    let slot = session.writer.shared.worker_history.lock().ok()?;
    let cursor = slot.as_ref()?.1.lock().ok()?.cursor;
    Some(cursor)
}

fn drop_retired_inputs(
    history: &mut BTreeMap<(StrategyId, Digest), Arc<Mutex<WorkerInputHistory>>>,
    retired: &mut BTreeSet<(StrategyId, Digest)>,
    strategy: &StrategyId,
    activity: bool,
) {
    if activity { return; }
    retired.retain(|key| {
        if &key.0 != strategy { return true; }
        history.remove(key);
        false
    });
}

pub(super) fn release_settled_inputs(rt: &mut Runtime, strategy: &StrategyId) {
    let Some(m) = rt.lifecycle.as_ref() else { return; };
    if !m.retired_inputs.iter().any(|(id, _)| id == strategy) { return; }
    let recovering = m.offline.contains_key(strategy) || m.recoveries.get(strategy)
        .is_some_and(|recovery| !matches!(recovery.phase, RecoveryPhase::Recovered | RecoveryPhase::Blocked(_)));
    let outstanding = rt.core().settlement_blocked(strategy) || rt.core().orders().any(|(_, order)| {
        &order.strategy == strategy && rt.core().order_obligation_open(order)
    });
    let m = rt.lifecycle.as_mut().unwrap();
    drop_retired_inputs(&mut rt.worker_inputs, &mut m.retired_inputs, strategy, recovering || outstanding);
}

pub(super) fn offline_workers(rt: &Runtime) -> impl Iterator<Item = (&StrategyId, &Session)> {
    rt.lifecycle.iter().flat_map(|m| m.offline.iter()).map(|(strategy, worker)| (strategy, &worker.session))
}

pub(super) fn detached(rt: &mut Runtime, mut session: Session) {
    session.writer.close_with_reason("PEER_DISCONNECTED");
    let Some(id) = session.strategy.clone() else { return; };
    // R9 03: the normal-STOP final protocol owns this session's shutdown evidence; a
    // socket EOF inside the final handshake is never treated as a recoverable crash.
    if rt.final_stops.get(&id).is_some_and(|state| state.owner_session == session.id) {
        return;
    }
    if rt.worker_by_strategy.get(&id) != Some(&session.id) { return; }
    rt.worker_by_strategy.remove(&id);
    let Some(m) = rt.lifecycle.as_mut() else { return; };
    // A failed candidate is never the new baseline for another automated attempt.
    if m.ready.remove(id.as_str()) != Some(session.id) { return; }
    if let Some(head_at_disconnect) = history_head(&session) {
        m.offline.insert(id, OfflineWorker { session, head_at_disconnect });
    }
}

fn recovery_event(rt: &Runtime, id: &StrategyId, phase: &'static str, reason: &'static str, exit_code: Option<i32>) {
    if let Some(recovery) = rt.lifecycle.as_ref().and_then(|m| m.recoveries.get(id)) {
        write_fault(rt, rt.faults.observe("WORKER", "MANAGED_PAPER_WORKER", phase, reason)
            .set("evidence", recovery.public().set("strategy_id", Json::str(id.as_str()))
                .set("exit_code", exit_code.map_or(Json::Null, |code| Json::int(code as i64)))));
    }
}

pub(super) fn block_recovery(rt: &mut Runtime, id: &StrategyId, reason: &'static str) {
    let Some(m) = rt.lifecycle.as_mut() else { return; };
    let Some(recovery) = m.recoveries.get_mut(id) else { return; };
    recovery.phase = RecoveryPhase::Blocked(reason);
    m.offline.remove(id);
    m.tickets.remove(id.as_str());
    m.ready.remove(id.as_str());
    if let Some(child) = m.children.remove(id.as_str()) { reap(child); }
    recovery_event(rt, id, "BLOCKED", reason, None);
}

fn reap(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.kill();
        let _ = child.wait();
    });
}

pub(super) fn poll_workers(rt: &mut Runtime, tx: &mpsc::Sender<Event>) {
    // R9 03: a Worker in a normal-STOP finalisation is observed by the final-stop state
    // machine (real PID/exit proof), never reaped or replaced by the generic recovery
    // path: an exited clean boundary is a completion, not an interrupted recovery.
    let final_pending: BTreeMap<_, _> = rt
        .final_stops
        .iter()
        .filter(|(_, state)| !state.is_finished())
        .map(|(strategy, state)| (strategy.as_str(), state.pid))
        .collect();
    let Some(m) = rt.lifecycle.as_mut() else { return; };
    let finished: Vec<_> = m.children.iter_mut()
        .filter(|(id, child)| final_pending.get(id.as_str()) != Some(&child.id()))
        .filter_map(|(id, child)| {
            child.try_wait().transpose().map(|result| (id.clone(), child.id(), result))
        }).collect();
    for (id, pid, result) in finished {
        let Ok(id) = StrategyId::new(id) else { continue; };
        let Some(m) = rt.lifecycle.as_mut() else { return; };
        let interrupted_recovery = m.recoveries.get(&id)
            .is_some_and(|recovery| !matches!(recovery.phase, RecoveryPhase::Recovered));
        if interrupted_recovery {
            block_recovery(rt, &id, "REPLACEMENT_EXITED_BEFORE_CATCH_UP");
            continue;
        }
        if result.is_ok() { m.children.remove(id.as_str()); }
        if let Some(session) = rt.worker_by_strategy.get(&id).and_then(|sid| rt.sessions.remove(sid)) {
            detached(rt, session);
        }
        let m = rt.lifecycle.as_mut().unwrap();
        let old_session = m.offline.get(&id).map(|offline| offline.session.id);
        let recovery = WorkerRecovery {
            phase: RecoveryPhase::Launching, old_pid: pid, old_session, new_pid: None,
            started: Instant::now(), observed_at_ns: jsonutil::now_ns(), proof: None,
        };
        m.recoveries.insert(id.clone(), recovery);
        if result.is_err() {
            block_recovery(rt, &id, "OWNED_PROCESS_EXIT_UNVERIFIED");
        } else if old_session.is_none() || !may_recover(rt, &id) {
            block_recovery(rt, &id, "ACTIVE_PAPER_AUTHORITY_OR_SESSION_UNAVAILABLE");
        } else {
            recovery_event(rt, &id, "INTERRUPTED", "OWNED_WORKER_EXITED", result.ok().and_then(|s| s.code()));
            launch_replacement(rt, &id, tx);
        }
    }
    let expired: Vec<_> = rt.lifecycle.as_ref().unwrap().recoveries.iter()
        .filter(|(_, recovery)| !matches!(recovery.phase, RecoveryPhase::Recovered | RecoveryPhase::Blocked(_))
            && recovery.started.elapsed() >= Duration::from_secs(30))
        .map(|(id, _)| id.clone()).collect();
    for id in expired { block_recovery(rt, &id, "REPLACEMENT_PROOF_TIMEOUT"); }
}

fn launch_replacement(rt: &mut Runtime, id: &StrategyId, tx: &mpsc::Sender<Event>) {
    let mut nonce = [0u8; 32];
    if getrandom::fill(&mut nonce).is_err() {
        block_recovery(rt, id, "WORKER_TICKET_RANDOM_UNAVAILABLE");
        return;
    }
    let m = rt.lifecycle.as_mut().unwrap();
    let Some(validation) = m.row(id.as_str()).and_then(|row| field(row, "validation_digest")) else {
        block_recovery(rt, id, "INSTALLED_ARTIFACT_UNAVAILABLE");
        return;
    };
    let path = m.path.with_extension("workers").join(validation).join("worker.json");
    let ticket = myrmeon_core::sha256::hex(&nonce);
    m.tickets.insert(id.as_str().into(), ticket.clone());
    let id = id.clone();
    let sender = tx.clone();
    std::thread::spawn(move || {
        let child = spawn_worker(&path, &ticket);
        if let Err(mpsc::SendError(Event::ManagedWorkerLaunched(_, _, Ok(mut child)))) =
            sender.send(Event::ManagedWorkerLaunched(id, ticket, child))
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    });
}

pub(super) fn launched(rt: &mut Runtime, id: StrategyId, ticket: String, result: std::io::Result<Child>) {
    let expected = rt.lifecycle.as_ref().and_then(|m| m.tickets.get(id.as_str())) == Some(&ticket);
    match result {
        Ok(child) if expected && may_recover(rt, &id) => {
            let m = rt.lifecycle.as_mut().unwrap();
            m.recoveries.get_mut(&id).unwrap().new_pid = Some(child.id());
            m.children.insert(id.as_str().into(), child);
            if m.ready.contains_key(id.as_str()) { m.tickets.remove(id.as_str()); }
            recovery_event(rt, &id, "ACTION_TAKEN", "OWNED_REPLACEMENT_LAUNCHED", None);
        }
        Ok(child) => reap(child),
        Err(_) if expected => block_recovery(rt, &id, "REPLACEMENT_LAUNCH_FAILED"),
        Err(_) => {}
    }
}

pub(super) fn restart_cut(rt: &Runtime, id: &StrategyId) -> Option<u64> {
    rt.lifecycle.as_ref()?.offline.get(id).map(|offline| offline.head_at_disconnect)
}

pub(super) fn restart_attached(rt: &mut Runtime, id: &StrategyId, input_head: u64, accepted: u64) {
    let m = rt.lifecycle.as_mut().unwrap();
    m.offline.remove(id);
    m.recoveries.get_mut(id).unwrap().phase = RecoveryPhase::Replaying { input_head, accepted };
}

pub(super) fn same_ready_proof(rt: &Runtime, sid: u64, msg: &Json, input_head: u64, accepted: u64) -> bool {
    let Some(session) = rt.sessions.get(&sid) else { return false; };
    session.manifest_digest.is_some_and(|digest| field(msg, "manifest_digest") == Some(digest.hex().as_str()))
        && msg.int_field("generation").ok() == Some(rt.core().auth_generation() as i64)
        && msg.int_field("input_cursor").ok() == Some(input_head as i64)
        && msg.int_field("accepted_cursor").ok() == Some(accepted as i64)
}

fn recovery_barrier(rt: &mut Runtime, id: StrategyId, sid: u64, msg: &Json, input_head: u64, accepted: u64) -> bool {
    if !may_recover(rt, &id) || !same_ready_proof(rt, sid, msg, input_head, accepted)
        || field(msg, "outcome") != Some("EQUIVALENT_RESTORE") {
        block_recovery(rt, &id, "EQUIVALENT_RESTORE_PROOF_REJECTED");
        return false;
    }
    let head = match queue_recovery_barrier(rt, sid, accepted) {
        Ok(head) => head,
        Err(reason) => { block_recovery(rt, &id, reason); return false; }
    };
    rt.lifecycle.as_mut().unwrap().recoveries.get_mut(&id).unwrap().phase =
        RecoveryPhase::Draining { input_head: head, accepted };
    true
}

pub(super) fn queue_recovery_barrier(rt: &Runtime, sid: u64, accepted: u64) -> std::result::Result<u64, &'static str> {
    let session = rt.sessions.get(&sid).ok_or("RECOVERY_INPUT_HEAD_UNAVAILABLE")?;
    let head = history_head(session).ok_or("RECOVERY_INPUT_HEAD_UNAVAILABLE")?;
    // The acknowledgement shares the input FIFO without claiming an input cursor.
    let barrier = protocol::message("MANAGED_WORKER_CATCH_UP")
        .set("input_head", Json::int(head as i64)).set("accepted_cursor", Json::int(accepted as i64));
    if !session.writer.enqueue(encode_frame(&barrier), true, false) { return Err("RECOVERY_BARRIER_DELIVERY_FAILED"); }
    Ok(head)
}

pub(super) fn caught_up(rt: &mut Runtime, sid: u64, msg: &Json) -> bool {
    let Some(id) = rt.sessions.get(&sid).and_then(|session| session.strategy.clone()) else { return false; };
    if rt.worker_by_strategy.get(&id) != Some(&sid) { return false; }
    let Some(recovery) = rt.lifecycle.as_ref().and_then(|m| m.recoveries.get(&id)) else { return false; };
    let RecoveryPhase::Draining { input_head, accepted } = recovery.phase else { return false; };
    let state_digest = field(msg, "state_digest").and_then(|value| Digest::parse_hex(value).ok());
    if !may_recover(rt, &id) || !same_ready_proof(rt, sid, msg, input_head, accepted) || state_digest.is_none() {
        block_recovery(rt, &id, "CATCH_UP_PROOF_REJECTED");
        return false;
    }
    let m = rt.lifecycle.as_mut().unwrap();
    m.ready.insert(id.as_str().into(), sid);
    // Retain the ticket until the launch result arrived, then consume it.
    if m.children.contains_key(id.as_str()) { m.tickets.remove(id.as_str()); }
    let proof = Json::object()
        .set("worker_session", Json::int(sid as i64))
        .set("input_cursor", Json::int(input_head as i64))
        .set("accepted_cursor", Json::int(accepted as i64))
        .set("state_digest", Json::str(state_digest.unwrap().hex()))
        .set("at_ns", Json::int(jsonutil::now_ns()));
    let recovery = m.recoveries.get_mut(&id).unwrap();
    recovery.phase = RecoveryPhase::Recovered;
    recovery.proof = Some(proof);
    recovery_event(rt, &id, "PROGRESS_CONFIRMED", "EQUIVALENT_WORKER_CAUGHT_UP", None);
    true
}
pub(super) fn list(rt: &Runtime, tag: Option<&str>) -> Json {
    let rows = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.store.get("entries")?.as_object())
        .into_iter()
        .flatten()
        .filter(|(id, _)| tag.is_none_or(|v| v == id.as_str()))
        .filter_map(|(id, _)| current(rt, id))
        .collect();
    Json::object()
        .set("protocol", Json::str(VERSION))
        .set("status", Json::str("OK"))
        .set("strategies", Json::array(rows))
        .set(
            "superseded",
            Json::array(
                rt.lifecycle
                    .as_ref()
                    .and_then(|m| m.store.get("history")?.as_object())
                    .into_iter()
                    .flatten()
                    .filter(|(_, v)| tag.is_none_or(|id| field(v, "strategy_id") == Some(id)))
                    .map(|(_, v)| v.clone())
                    .collect(),
            ),
        )
}

/// Resolve a UI run against the current registry and runtime in the same dispatch as the read.
pub(super) fn bound_run<'a>(rt: &'a Runtime, id: &str, run: &Json) -> Result<&'a Json> {
    let row = rt.lifecycle.as_ref().and_then(|manager| manager.row(id));
    let mismatch = || invalid("RUN_IDENTITY_MISMATCH");
    let row = row.ok_or_else(mismatch)?;
    let timeline = row.get("order_timeline").ok_or_else(mismatch)?;
    let execution = row.get("execution_scope").ok_or_else(mismatch)?;
    let metadata_matches = ["strategy_version", "install_id", "manifest_digest"]
        .iter()
        .all(|key| field(row, key).is_some_and(|value| !value.is_empty() && field(run, key) == Some(value)));
    if run.as_object().map(|fields| fields.len()) != Some(5)
        || !metadata_matches
        || rt.config.mode != Mode::Paper
        || run.get("order_timeline") != Some(timeline)
        || run.get("execution_scope") != Some(execution)
        || field(timeline, "account") != Some(&rt.config.account)
        || field(timeline, "scope") != Some(rt.config.scope.as_str())
        || field(timeline, "logical_run") != Some(&rt.config.logical_run)
        || field(timeline, "stream_id") != Some(rt.journal.stream_id())
        || timeline.int_field("epoch").ok() != Some(rt.journal.epoch() as i64)
        || field(timeline, "quote_asset") != Some(&rt.config.quote)
    {
        return Err(mismatch());
    }
    Ok(row)
}

pub(super) fn has_exclusive_ledger(rt: &Runtime, id: &str, row: &Json) -> bool {
    let replaced = rt.lifecycle.as_ref().is_some_and(|manager| {
        manager.store.get("history").and_then(Json::as_object).is_some_and(|history| {
            history.values().any(|entry| field(entry, "strategy_id") == Some(id))
        })
    });
    !replaced && match row.get("exclusive_install_ledger") {
        Some(Json::Bool(exclusive)) => *exclusive,
        _ => row.get("order_timeline").and_then(|timeline| timeline.int_field("after_sequence").ok()) == Some(0),
    }
}
pub(super) fn trace_source(rt:&Runtime, id:&str, version:Option<&str>)->Result<Json>{
    let m=rt.lifecycle.as_ref().ok_or_else(||invalid("STRATEGY_MANAGEMENT_DISABLED"))?;
    let row=m.row(id).filter(|r|version.is_none_or(|v|field(r,"strategy_version")==Some(v))).or_else(||{
        m.store.get("history")?.as_object()?.values().find(|r|field(r,"strategy_id")==Some(id) && field(r,"strategy_version")==version)
    }).ok_or_else(||invalid("VERSION_NOT_FOUND"))?;
    let digest=row.str_field("validation_digest")?;
    let path=m.path.with_extension("workers").join(digest).join("decisions").join(crate::worker::TRACE_FILE);
    Ok(Json::object().set("status",Json::str("OK")).set("strategy_id",Json::str(id)).set("strategy_version",Json::str(row.str_field("strategy_version")?))
       .set("manifest_digest",Json::str(row.str_field("manifest_digest")?)).set("program_digest",Json::str(row.str_field("program_digest")?))
       .set("trace_file",Json::str(path.to_string_lossy().to_string())))
}
fn receipt(store: &Json, key: &str, digest: &str, reply: &Json) -> Json {
    tagged(
        store,
        "receipts",
        key,
        Json::object()
            .set("digest", Json::str(digest))
            .set("reply", reply.clone()),
    )
}
fn install(rt: &mut Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<Json> {
    let req = object(msg, "request")?;
    let artifact = object(req, "artifact")?;
    let reference = msg.str_field("approval_ref")?;
    let id = req.str_field("strategy_id")?;
    let strategy = StrategyId::new(id)?;
    if !rt
        .lifecycle
        .as_ref()
        .is_some_and(|m| m.allowed.contains(id))
    {
        return Err(invalid("NOT_AUTHORIZED_STRATEGY"));
    }
    let m = rt.lifecycle.as_ref().unwrap();
    let approval = m.approved(reference)?;
    let ref_hash = hash(reference);
    if m.store.get("used").and_then(|v| v.get(&ref_hash)).is_some() {
        return Err(invalid("APPROVAL_ALREADY_USED"));
    }
    let generation = rt.core().auth_generation();
    if req.str_field("schema")? != "myrmeon-strategy-install-request/1"
        || req.str_field("control_protocol")? != VERSION
        || req.str_field("lifecycle_command_id")? != cmd
        || req.bool_field("production_execution")?
        || !req.bool_field("no_inherited_positions")?
    {
        return Err(invalid("INVALID_INSTALL_REQUEST"));
    }
    if req.int_field("expected_auth_generation")? != generation as i64 {
        return Err(invalid("GENERATION_STALE"));
    }
    let validated = myrmeon_core::manifest_validation::validate(artifact);
    let manifest = StrategyManifest::from_json(object(artifact, "manifest")?)?;
    let program = artifact
        .get("program")
        .map(Program::from_json)
        .transpose()?
        .unwrap_or_default();
    let validation = validated.str_field("validation_digest")?;
    if !validated.bool_field("ok")?
        || validation != req.str_field("validation_digest")?
        || validation != approval.str_field("digest")?
        || manifest.strategy_id != strategy
        || manifest.digest().hex() != req.str_field("manifest_digest")?
        || manifest.strategy_version != req.str_field("strategy_version")?
        || manifest.state_schema_version != req.str_field("state_schema_version")?
        || !manifest.mode_compat.iter().any(|v| v == "PAPER")
    {
        return Err(invalid("ARTIFACT_APPROVAL_MISMATCH"));
    }
    let scope = object(artifact, "execution_scope")?;
    let ins = InstrumentId::new(scope.str_field("instrument")?)?;
    if scope.str_field("venue")? != rt.config.venue_name
        || scope.str_field("product")? != rt.config.product.as_str()
        || !rt
            .domains
            .authorization(&rt.risk_domain, &strategy)
            .is_some_and(|a| a.instruments.contains(&ins))
        || !rt.config.allocations.iter().any(|(s, _, _)| s == id)
        || approval.str_field("lane_scope")? != rt.config.scope.as_str()
        || approval.str_field("risk_domain")? != rt.config.risk_domain
    {
        return Err(invalid("UNAUTHORIZED_EXECUTION_SCOPE"));
    }
    for b in &manifest.source_bindings {
        authorize_binding(rt, b).map_err(invalid)?;
        if !rt.reader_sources.values().any(|r| {
            r.bindings.iter().any(|declared| {
                declared.alias == b.alias
                    && declared.venue == b.venue
                    && declared.product == b.product
                    && declared.instrument == b.instrument
                    && declared.channel == b.channel
                    && declared.schema_version == b.schema_version
                    && declared.authorized_scope == b.authorized_scope
            })
        }) {
            return Err(invalid("READER_BINDING_UNAVAILABLE"));
        }
    }
    let grant = ExecutionAuthorization::from_json(object(&approval, "deadline_authorization")?)?;
    if grant.auth_generation != generation {
        return Err(invalid("GENERATION_STALE"));
    }
    grant.validate(&manifest)?;
    let replacing = m.row(id);
    let prior = if let Some(old) = replacing {
        if !rt.stopped_strategies.contains(&strategy)
            || field(&approval, "replaces_validation_digest") != field(old, "validation_digest")
            || manifest.strategy_version == old.str_field("strategy_version")?
        {
            return Err(invalid("INSTALL_STATE_CONFLICT"));
        }
        let required = approval.str_field("releases_stop_command_id")?;
        if latest_scoped_stop(rt, &strategy).as_deref() != Some(required) {
            return Err(invalid("STOP_RELEASE_APPROVAL_REQUIRED"));
        }
        if rt.final_stops.get(&strategy).is_some_and(|state| !state.is_finished()) {
            return Err(invalid("FINAL_STOP_IN_PROGRESS"));
        }
        Some(old.str_field("validation_digest")?.to_owned())
    } else {
        if rt.stopped_strategies.contains(&strategy)
            || rt.worker_by_strategy.contains_key(&strategy)
        {
            return Err(invalid("INSTALL_STATE_CONFLICT"));
        }
        None
    };
    let dir = m.path.with_extension("workers").join(validation);
    let config_path = dir.join("worker.json");
    let text_path = |file: &str| Json::str(dir.join(file).to_string_lossy().to_string());
    let mut wc = Json::object()
        .set("service_addr", Json::str(&m.addr))
        .set("token", Json::str(&rt.config.token))
        .set(
            "boot_file",
            Json::str(rt.config.boot_file.to_string_lossy()),
        )
        .set("logical_run", Json::str(&rt.config.logical_run))
        .set("mode", Json::str("PAPER"))
        .set("strategy_id", Json::str(id))
        .set("instrument", Json::str(ins.as_str()))
        .set("venue", Json::str(&rt.config.venue_name))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("engine", Json::str("component-plan"))
        .set("manifest", manifest.to_json())
        .set("program", program.to_json())
        .set("ready_file", text_path("ready.json"))
        .set("state_path", text_path("private-state.json"))
        .set("log_path", text_path("worker.jsonl"))
        .set("report_path", text_path("worker-report.json"));
    if prior.is_some() {
        wc = wc.set(
            "reinitialize",
            Json::object()
                .set("approval_ref", Json::str(&ref_hash))
                .set("reason", Json::str("APPROVED_VERSION_REWARM")),
        );
    }
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| invalid("OS_RANDOM_UNAVAILABLE"))?;
    let ticket = myrmeon_core::sha256::hex(&random);
    jsonutil::save_durable(&config_path, &wc)?;
    let install_id = format!("paper-{}", hash(cmd));
    let plan = manifest
        .calculation_plan
        .as_ref()
        .ok_or_else(|| invalid("COMPONENT_PLAN_REQUIRED"))?;
    let components: BTreeSet<_> = plan
        .instances
        .iter()
        .map(|i| (&i.component_id, &i.semantic_version))
        .collect();
    let clean_ledger = replacing.is_none()
        && !rt.core().orders().any(|(_, order)| order.strategy == strategy)
        && !rt.core().perp().strategies().any(|(owner, _)| owner == &strategy)
        && rt.core().ledger().strategy(&strategy).is_none_or(|book| {
            book.lots.is_empty() && book.non_quote_fees.is_empty()
                && [book.realized_pnl, book.fees_paid, book.lifetime_bought, book.lifetime_sold]
                    .iter().all(|amount| *amount == Cash::ZERO)
        });
    let mut row = Json::object()
        .set("strategy_id", Json::str(id))
        .set("strategy_version", Json::str(&manifest.strategy_version))
        .set("manifest_digest", Json::str(manifest.digest().hex()))
        .set("program_digest", Json::str(program.digest().hex()))
        .set("validation_digest", Json::str(validation))
        .set("plan_digest", Json::str(plan.digest().hex()))
        .set("artifact_digest", Json::str(manifest.artifact_digest.hex()))
        .set(
            "state_schema_version",
            Json::str(&manifest.state_schema_version),
        )
        .set("install_id", Json::str(&install_id))
        .set("stage", Json::str("INSTALLED"))
        .set("deadline_authorization", grant.to_json())
        .set("generation", Json::int(generation as i64))
        .set("approval_hash", Json::str(&ref_hash))
        .set(
            "approval_content_digest",
            Json::str(Digest::of_json(&approval).hex()),
        )
        .set(
            "expires_at_ns",
            Json::int(approval.int_field("expires_at_ns")?),
        )
        .set("execution_scope", scope.clone())
        .set(
            "data_authorization",
            Json::array(
                manifest
                    .source_bindings
                    .iter()
                    .map(SourceBinding::to_json)
                    .collect(),
            ),
        )
        .set(
            "component_versions",
            Json::array(
                components
                    .into_iter()
                    .map(|(id, v)| {
                        Json::object()
                            .set("component_id", Json::str(id))
                            .set("semantic_version", Json::str(v))
                    })
                    .collect(),
            ),
        )
        .set("no_inherited_positions", Json::Bool(true))
        .set("production_execution", Json::Bool(false))
        .set("exclusive_install_ledger", Json::Bool(clean_ledger))
        .set("management_principal", Json::str(m.config.str_field("principal")?))
        .set(
            "order_timeline",
            Json::object()
                .set("schema", Json::str("myrmeon-order-journal-scope/1"))
                .set("account", Json::str(&rt.config.account))
                .set("scope", Json::str(rt.config.scope.as_str()))
                .set("logical_run", Json::str(&rt.config.logical_run))
                .set("stream_id", Json::str(rt.journal.stream_id()))
                .set("epoch", Json::int(rt.journal.epoch() as i64))
                .set("after_sequence", Json::int(rt.core().seq() as i64))
                .set("quote_asset", Json::str(&rt.config.quote)),
        );
    if let Some(attribution) = creator_from_approval(&approval) {
        row = row.set("creator_attribution", attribution);
    }
    if let Some(prior) = prior {
        row = row.set("previous_validation_digest", Json::str(prior)).set(
            "releases_stop_command_id",
            Json::str(approval.str_field("releases_stop_command_id")?),
        );
    }
    let reply = row
        .clone()
        .set("status", Json::str("INSTALLED"))
        .set("worker_ready", Json::Bool(false))
        .set("active", Json::Bool(false));
    let store = tagged(
        &tagged(&m.store, "used", &ref_hash, Json::str(cmd)),
        "entries",
        id,
        row.clone(),
    );
    let superseded_manifest = replacing.and_then(|old| field(old, "manifest_digest"))
        .and_then(|value| Digest::parse_hex(value).ok());
    let store = if let Some(old) = replacing {
        tagged(
            &store,
            "history",
            old.str_field("install_id")?,
            old.clone()
                .set("stage", Json::str("STOPPED"))
                .set("active", Json::Bool(false))
                .set("worker_ready", Json::Bool(false)),
        )
    } else {
        store
    };
    let store = receipt(&store, cmd, digest, &reply);
    let m = rt.lifecycle.as_mut().unwrap();
    m.save(store)?;
    m.ready.remove(id);
    m.recoveries.remove(&strategy);
    m.offline.remove(&strategy);
    if let Some(manifest) = superseded_manifest {
        m.retired_inputs.insert((strategy.clone(), manifest));
    }
    release_settled_inputs(rt, &strategy);
    let m = rt.lifecycle.as_mut().unwrap();
    match spawn_worker(config_path.as_path(), &ticket) {
        Ok(child) => {
            m.children.insert(id.into(), child);
            m.tickets.insert(id.into(), ticket);
            Ok(reply)
        }
        Err(_) => {
            let rejected = row
                .set("stage", Json::str("REJECTED"))
                .set("reason", Json::str("WORKER_START_FAILED"));
            m.save(tagged(&m.store, "entries", id, rejected))?;
            Err(invalid("WORKER_START_FAILED"))
        }
    }
}

pub(super) fn spawn_worker(config_path: &Path, ticket: &str) -> std::io::Result<Child> {
    spawn_worker_with_profile(config_path, ticket, None)
}

pub(super) fn spawn_worker_with_profile(config_path: &Path, ticket: &str, profile: Option<&Path>) -> std::io::Result<Child> {
    let dir = config_path.parent().ok_or_else(|| std::io::Error::other("missing worker config directory"))?;
    let binary = std::env::current_exe()?
        .with_file_name(format!(
            "myrmeon-strategy-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("process.log"))?;
    let mut process = Command::new(binary);
    if let Some(root) = profile {
        process.env("MYRMEON_OPERATOR_ROOT", root);
    }
    process
        .arg("--config")
        .arg(config_path)
        .env(crate::product_env::WORKER_TICKET, ticket)
        .env(crate::worker::TRACE_ENV, dir.join("decisions"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x08000000);
    }
    process.spawn()
}
/// An explicit restore can attach an exact prior installation while the durable
/// strategy STOP continues to fence all input and financial admission.
pub(super) fn pending_clean_restore<'a>(rt: &'a Runtime, strategy: &StrategyId) -> Option<&'a Json> {
    let row = rt.lifecycle.as_ref()?.row(strategy.as_str())?;
    (field(row, "stage") == Some("RESTORING_CLEAN")
        && row.uint_field("clean_restore_epoch") == Ok(rt.restore.epoch)).then_some(row)
}

fn clean_restore_expected<'a>(rt: &'a Runtime, strategy: &StrategyId) -> Option<&'a Json> {
    let row = pending_clean_restore(rt, strategy)?;
    (row.uint_field("generation") == Ok(rt.core().auth_generation())
        && row.int_field("expires_at_ns").ok()? > jsonutil::now_ns()
        && rt.stopped_strategies.contains(strategy)
        && rt.gateway.strategy_lease_active(strategy)).then_some(row)
}

fn restore_clean(rt: &mut Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<Json> {
    let req = object(msg, "request")?;
    let id = req.str_field("strategy_id")?;
    let strategy = StrategyId::new(id)?;
    let generation = rt.core().auth_generation();
    let reference = msg.str_field("approval_ref")?;
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m.row(id).ok_or_else(|| invalid("STRATEGY_NOT_INSTALLED"))?;
    let approval = m.approved_action(reference, "restore", "restore_clean_strategy")?;
    let ref_hash = hash(reference);
    if !m.allowed.contains(id) || m.store.get("used").and_then(|used| used.get(&ref_hash)).is_some()
        || field(req, "schema") != Some("myrmeon-clean-strategy-restore-request/1")
        || field(req, "control_protocol") != Some(VERSION) || field(req, "lifecycle_command_id") != Some(cmd)
        || field(msg, "strategy") != Some(id) || req.uint_field("expected_auth_generation") != Ok(generation)
        || msg.uint_field("generation") != Ok(generation) || req.uint_field("service_epoch") != Ok(rt.restore.epoch)
        || field(req, "manifest_digest") != field(row, "manifest_digest")
        || field(req, "program_digest") != field(row, "program_digest")
        || field(&approval, "digest") != Some(Digest::of_json(req).hex().as_str())
        || field(&approval, "risk_domain") != Some(&rt.config.risk_domain)
        || field(&approval, "lane_scope") != Some(rt.config.scope.as_str()) {
        return Err(invalid("CLEAN_RESTORE_APPROVAL_REJECTED"));
    }
    if rt.restore.epoch <= 1 || rt.restore.current_writer.is_none() || rt.restore.previous_writer.is_none()
        || rt.config.binance.is_some() || !rt.economic_restore_complete || rt.core().has_unresolved_settlement()
        || journal_admission_blocked(rt) || rt.send_control != "AWAITING_SEND_GRANT"
        || !rt.stopped_strategies.contains(&strategy) || !rt.gateway.is_strategy_stopped(&strategy)
        || rt.worker_by_strategy.contains_key(&strategy) || m.children.contains_key(id)
        || !matches!(field(row, "stage"), Some("STOPPED" | "RESTORING_CLEAN"))
        || row.get("cross_service_restore_allowed").and_then(Json::as_bool) != Some(true) {
        return Err(invalid("CLEAN_RESTORE_LANE_OR_WORKER_UNAVAILABLE"));
    }
    let dir = m.worker_state_root(id).ok_or_else(|| invalid("WORKER_DURABLE_ROOT_UNRESOLVED"))?;
    let proof = load_final_stop_proof(&dir)?.ok_or_else(|| invalid("CLEAN_RESTORE_PROOF_MISSING"))?;
    let states = object(&proof, "states")?;
    let proof_epoch = proof.uint_field::<u64>("service_epoch")?;
    if proof_epoch >= rt.restore.epoch || field(&proof, "seal") != field(req, "final_stop_proof_digest")
        || field(&proof, "seal") != field(row, "final_stop_proof_digest")
        || field(&proof, "strategy") != Some(id) || field(&proof, "manifest_digest") != field(row, "manifest_digest")
        || field(&proof, "program_digest") != field(row, "program_digest")
        || states.get("cross_service_restore_allowed").and_then(Json::as_bool) != Some(true)
        || field(states, "command_id") != field(req, "stop_command_id")
        || latest_scoped_stop(rt, &strategy).as_deref() != field(req, "stop_command_id") {
        return Err(invalid("CLEAN_RESTORE_PROOF_IDENTITY_MISMATCH"));
    }
    let path = dir.join("worker.json");
    let prior = jsonutil::load(&path)?;
    let manifest = StrategyManifest::from_json(object(&prior, "manifest")?)?;
    let program = Program::from_json(object(&prior, "program")?)?;
    if field(row, "manifest_digest") != Some(manifest.digest().hex().as_str())
        || field(row, "program_digest") != Some(program.digest().hex().as_str()) {
        return Err(invalid("CLEAN_RESTORE_INSTALLED_ARTIFACT_CHANGED"));
    }
    let grant = ExecutionAuthorization::from_json(object(&approval, "deadline_authorization")?)?;
    if grant.auth_generation != generation || grant.authorization_ref != reference {
        return Err(invalid("GENERATION_STALE"));
    }
    grant.validate(&manifest)?;
    let mut worker = prior.as_object().cloned().ok_or_else(|| invalid("WORKER_CONFIG_REQUIRED"))?;
    worker.remove("reinitialize");
    let path_json = |name: &str| Json::str(dir.join(name).to_string_lossy());
    let worker = Json::Object(worker).set("service_addr", Json::str(&m.addr))
        .set("token", Json::str(&rt.config.token)).set("boot_file", Json::str(rt.config.boot_file.to_string_lossy()))
        .set("logical_run", Json::str(&rt.config.logical_run))
        .set("state_path", path_json("private-state.json")).set("ready_file", path_json("ready.json"))
        .set("report_path", path_json("worker-report.json")).set("log_path", path_json("worker.jsonl"));
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| invalid("OS_RANDOM_UNAVAILABLE"))?;
    let ticket = myrmeon_core::sha256::hex(&random);
    let expiry = approval.int_field("expires_at_ns")?;
    let approval_digest = Digest::of_json(&approval);
    let updated = row.clone().set("stage", Json::str("RESTORING_CLEAN"))
        .set("generation", Json::int(generation as i64)).set("expires_at_ns", Json::int(expiry))
        .set("deadline_authorization", grant.to_json())
        .set("clean_restore_epoch", Json::int(rt.restore.epoch as i64));
    let reply = control_result(cmd, "RESTORE_LAUNCHED", "SCOPED_STOP_REMAINS_EFFECTIVE")
        .set("strategy", Json::str(id)).set("service_epoch", Json::int(rt.restore.epoch as i64));
    jsonutil::save_durable(&path, &worker)?;
    let updated = tagged(&tagged(&m.store, "used", &ref_hash, Json::str(cmd)), "entries", id, updated);
    let m = rt.lifecycle.as_mut().unwrap();
    m.save(receipt(&updated, cmd, digest, &reply))?;
    let child = spawn_worker(&path, &ticket).map_err(|_| invalid("WORKER_START_FAILED"))?;
    rt.gateway.bind_strategy_lease(&strategy, approval_digest, expiry);
    m.children.insert(id.into(), child);
    m.tickets.insert(id.into(), ticket);
    Ok(reply)
}

fn activate(rt: &mut Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<Json> {
    let req = object(msg, "request")?;
    let id = req.str_field("strategy_id")?;
    let strategy = StrategyId::new(id)?;
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m
        .row(id)
        .ok_or_else(|| invalid("STRATEGY_NOT_INSTALLED"))?
        .clone();
    let reference = msg.str_field("approval_ref")?;
    let approval = m.approved(reference)?;
    if !m.allowed.contains(id)
        || row.str_field("approval_content_digest")? != Digest::of_json(&approval).hex()
        || field(msg, "strategy") != Some(id)
        || req.str_field("schema")? != "myrmeon-strategy-activate-request/1"
        || req.str_field("control_protocol")? != VERSION
        || req.str_field("lifecycle_command_id")? != cmd
        || field(req, "manifest_digest") != field(&row, "manifest_digest")
        || field(req, "strategy_version") != field(&row, "strategy_version")
        || row.str_field("approval_hash")? != hash(reference)
        || field(&row, "validation_digest") != field(&approval, "digest")
        || req.bool_field("production_execution")?
        || !req.bool_field("no_inherited_positions")?
    {
        return Err(invalid("APPROVAL_REJECTED"));
    }
    let generation = rt.core().auth_generation() as i64;
    if rt.stopped
        || rt.gateway.is_stopped()
        || !rt.economic_restore_complete
        || rt.core().is_stopped()
    {
        return Err(invalid("LANE_STOPPED"));
    }
    if req.int_field("expected_auth_generation")? != generation
        || row.int_field("generation")? != generation
        || msg.int_field("generation")? != generation
    {
        return Err(invalid("GENERATION_STALE"));
    }
    if !m
        .ready
        .get(id)
        .is_some_and(|s| rt.worker_by_strategy.get(&strategy) == Some(s))
    {
        return Err(invalid("STRATEGY_NOT_READY"));
    }
    // The replacement can register and restore its Worker while the previous
    // version still owes fills. Only activation removes the scoped send fence.
    if field(&row, "previous_validation_digest").is_some()
        && field(&row, "stage") != Some("ACTIVE")
        && (rt.core().settlement_blocked(&strategy)
            || rt.core().orders().any(|(_, order)| {
                order.strategy == strategy && rt.core().order_obligation_open(order)
            }))
    {
        return Err(invalid("PREVIOUS_VERSION_OBLIGATIONS_PENDING"));
    }
    let stopped = rt.stopped_strategies.contains(&strategy);
    if stopped {
        let stop = row.str_field("releases_stop_command_id")?;
        if field(&approval, "releases_stop_command_id") != Some(stop)
            || latest_scoped_stop(rt, &strategy).as_deref() != Some(stop)
        {
            return Err(invalid("STOP_RELEASE_APPROVAL_REQUIRED"));
        }
    }
    let expires_at_ns = approval.int_field("expires_at_ns")?;
    let approval_digest = Digest::of_json(&approval);
    let row = row.set("stage", Json::str("ACTIVE"));
    let reply = row
        .clone()
        .set("status", Json::str("ACTIVE"))
        .set("active", Json::Bool(true))
        .set("worker_ready", Json::Bool(true));
    let store = receipt(&tagged(&m.store, "entries", id, row), cmd, digest, &reply);
    rt.lifecycle.as_mut().unwrap().save(store)?;
    rt.gateway.bind_strategy_lease(&strategy, approval_digest, expires_at_ns);
    if stopped {
        rt.gateway.resume_strategy(&strategy);
        rt.stopped_strategies.remove(&strategy);
    }
    Ok(reply)
}
pub(super) fn dispatch(rt: &mut Runtime, sid: u64, msg: &Json) -> bool {
    let cmd = field(msg, "command_id").unwrap_or("");
    let reply = (|| -> Result<Json> {
        if field(msg, "control_token") != Some(&rt.config.control_token)
            || field(msg, "scope") != Some(rt.config.scope.as_str())
            || field(msg, "mode") != Some(rt.config.mode.as_str())
            || field(msg, "protocol") != Some(VERSION)
        {
            return Err(invalid("MANAGEMENT_AUTHORIZATION_DENIED"));
        }
        if field(msg, "action") == Some("arm-single-execution") {
            return super::arm_single_execution(rt, msg);
        }
        if field(msg, "action") == Some("personal-order") {
            return super::personal::dispatch(rt, msg);
        }
        if field(msg, "action") == Some("operator-contract") {
            return super::operator::dispatch(rt, msg);
        }
        let m = rt
            .lifecycle
            .as_ref()
            .ok_or_else(|| invalid("STRATEGY_MANAGEMENT_DISABLED"))?;
        if field(msg, "principal") != field(&m.config, "principal") || rt.config.mode != Mode::Paper
        {
            return Err(invalid("MANAGEMENT_AUTHORIZATION_DENIED"));
        }
        let action = msg.str_field("action")?;
        if action == "strategy-status" {
            return Ok(list(rt, field(msg, "strategy")));
        }
        if action == "strategy-view" {
            return super::paper_view::query(rt, object(msg, "request")?);
        }
        if cmd.is_empty() || cmd.len() > 128 {
            return Err(invalid("INVALID_COMMAND_ID"));
        }
        let digest = Digest::of_json(msg).hex();
        if let Some(saved) = m.store.get("receipts").and_then(|v| v.get(cmd)) {
            if field(saved, "digest") != Some(&digest) {
                return Err(invalid("IDEMPOTENCY_CONFLICT"));
            }
            return Ok(object(saved, "reply")?.clone());
        }
        let result = match action {
            "install-strategy" => install(rt, msg, cmd, &digest),
            "restore-clean-strategy" => restore_clean(rt, msg, cmd, &digest),
            "activate-strategy" => activate(rt, msg, cmd, &digest),
            _ => Err(invalid("UNKNOWN_ACTION")),
        };
        match result {
            Ok(v) => Ok(v),
            Err(e) => {
                let reply = failed(cmd, e);
                let m = rt.lifecycle.as_mut().unwrap();
                m.save(receipt(&m.store, cmd, &digest, &reply))?;
                Ok(reply)
            }
        }
    })()
    .unwrap_or_else(|e| failed(cmd, e));
    send_to_id(&rt.sessions, sid, &reply);
    true
}
fn failed(cmd: &str, e: EconError) -> Json {
    let reason = match e {
        EconError::InvalidInput(s) => s,
        other => other.to_string(),
    };
    control_result(cmd, "REJECTED", &reason)
}
pub(super) fn replay_stop(
    rt: &Runtime,
    cmd: &str,
    strategy: &StrategyId,
    reason: &str,
) -> Option<Json> {
    let manager = rt.lifecycle.as_ref()?;
    if let Some(saved) = manager.store.get("stop_receipts").and_then(|r| r.get(cmd)) {
        if field(saved, "strategy") == Some(strategy.as_str())
            && field(saved, "reason") == Some(reason)
        {
            return saved.get("reply").cloned();
        }
        return Some(control_result(cmd, "BLOCKED", "IDEMPOTENCY_CONFLICT"));
    }
    // A crash may have committed the revocation before its reply. Re-appending the
    // command to the durable revocation journal would make startup validation fail.
    if rt
        .gateway
        .stop_records()
        .iter()
        .any(|record| record.command_id == cmd)
    {
        return Some(control_result(cmd, "DEGRADED", "STOP_RECEIPT_UNAVAILABLE"));
    }
    None
}
pub(super) fn save_stop(
    rt: &mut Runtime,
    cmd: &str,
    strategy: &StrategyId,
    reason: &str,
    reply: &Json,
) -> Result<()> {
    if let Some(m) = rt.lifecycle.as_mut() {
        let saved = Json::object()
            .set("strategy", Json::str(strategy.as_str()))
            .set("reason", Json::str(reason))
            .set("reply", reply.clone());
        m.save(tagged(&m.store, "stop_receipts", cmd, saved))?;
    }
    Ok(())
}
pub(super) fn stopped(rt: &mut Runtime, id: &str) {
    let Ok(strategy) = StrategyId::new(id) else { return; };
    if let Some(m) = rt.lifecycle.as_mut() {
        m.tickets.remove(id);
        m.ready.remove(id);
        m.offline.remove(&strategy);
        m.recoveries.remove(&strategy);
        if let Some(manifest) = m.row(id).and_then(|row| field(row, "manifest_digest"))
            .and_then(|value| Digest::parse_hex(value).ok()) {
            m.retired_inputs.insert((strategy.clone(), manifest));
        }
        if let Some(child) = m.children.remove(id) {
            // The STOP gate and revocation already hold. Reap this version independently.
            reap(child);
        }
    }
    release_settled_inputs(rt, &strategy);
}

impl Manager {
    /// R9 02a: the Service-owned trusted root of one managed Worker installation. It is
    /// derived from the management registry (the same directory the Service itself used
    /// to write the Worker config/state path), never from a Worker message.
    pub(super) fn worker_state_root(&self, id: &str) -> Option<PathBuf> {
        let row = self.row(id)?;
        let validation = field(row, "validation_digest")?;
        Some(self.path.with_extension("workers").join(validation))
    }

    pub(super) fn worker_pid(&self, id: &str) -> Option<u32> {
        self.children.get(id).map(|child| child.id())
    }

    /// Observe (without killing) the real managed Worker process exit. The child is
    /// removed from the managed set so the caller can persist the independent PID/exit
    /// evidence; the exit status is *not* a clean claim by itself.
    pub(super) fn observe_worker_exit(
        &mut self,
        id: &str,
        pid: u32,
    ) -> Option<std::io::Result<Option<std::process::ExitStatus>>> {
        let child = self.children.get_mut(id).filter(|child| child.id() == pid)?;
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Some(mut exited) = self.children.remove(id) {
                    let _ = exited.wait();
                }
                Some(Ok(Some(status)))
            }
            Ok(None) => Some(Ok(None)),
            Err(error) => Some(Err(error)),
        }
    }

    /// Persist the normal-STOP clean completion and the cross-Service restore allowance
    /// into the same durable registry that owns the managed Worker installation.
    pub(super) fn record_clean_stop(
        &mut self,
        id: &str,
        proof: &Json,
        states: &Json,
    ) -> Result<()> {
        let Some(row) = self.row(id).cloned() else { return Ok(()); };
        let updated = row
            .set("stage", Json::str("STOPPED"))
            .set("active", Json::Bool(false))
            .set("worker_ready", Json::Bool(false))
            .set("clean_completion", Json::Bool(true))
            .set("cross_service_restore_allowed", Json::Bool(true))
            .set(
                "final_stop_proof_digest",
                proof.get("seal").cloned().unwrap_or(Json::Null),
            )
            .set("final_stop_states", states.clone());
        let store = tagged(&self.store, "entries", id, updated);
        self.save(store)
    }
}

pub(super) fn trusted_worker_state_dir(rt: &Runtime, strategy: &StrategyId) -> Option<PathBuf> {
    rt.lifecycle.as_ref()?.worker_state_root(strategy.as_str())
}

pub(super) fn worker_pid(rt: &Runtime, id: &str) -> Option<u32> {
    rt.lifecycle.as_ref()?.worker_pid(id)
}

pub(super) fn try_wait_final_worker(
    rt: &mut Runtime,
    id: &str,
    pid: u32,
) -> Option<std::io::Result<Option<std::process::ExitStatus>>> {
    let manager = rt.lifecycle.as_mut()?;
    manager.observe_worker_exit(id, pid)
}

pub(super) fn record_clean_stop(rt: &mut Runtime, strategy: &StrategyId, proof: &Json, states: &Json) {
    if let Some(manager) = rt.lifecycle.as_mut() {
        let _ = manager.record_clean_stop(strategy.as_str(), proof, states);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_settled_retired_manifest_history_is_released() {
        let owner = StrategyId::new("owner").unwrap();
        let other = StrategyId::new("other").unwrap();
        let retired_key = (owner.clone(), Digest::of(b"retired"));
        let active = (owner.clone(), Digest::of(b"active"));
        let sibling = (other, Digest::of(b"retired"));
        let mut history = [retired_key.clone(), active.clone(), sibling.clone()].into_iter()
            .map(|key| (key, Arc::default())).collect();
        let mut retired = BTreeSet::from([retired_key.clone(), sibling.clone()]);

        drop_retired_inputs(&mut history, &mut retired, &owner, true);
        assert!(history.contains_key(&retired_key));
        drop_retired_inputs(&mut history, &mut retired, &owner, false);
        assert!(!history.contains_key(&retired_key));
        assert!(history.contains_key(&active));
        assert!(history.contains_key(&sibling));
        assert_eq!(retired, BTreeSet::from([sibling]));
    }
}
