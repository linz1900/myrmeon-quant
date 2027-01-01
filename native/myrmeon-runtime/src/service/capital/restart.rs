//! Opt-in cross-Service continuation. Account replay restores responsibilities.
//! A predecessor must separately prove a live Worker and its exact input boundary.
use super::*;
use myrmeon_core::core::OrderScope;

pub(in crate::service) struct Input {
    path: PathBuf,
    owner: u64,
    key: String,
}

impl Input {
    fn proof(&self, cursor: u64) -> Json {
        use myrmeon_core::sha256::{hex, hmac_sha256};
        Json::object().set("cursor", Json::int(cursor as i64))
            .set("seal", Json::str(hex(&hmac_sha256(self.key.as_bytes(), &cursor.to_le_bytes()))))
    }

    // Called on this Worker's socket writer before a numbered input can
    // leave it. A gap between this write and the checkpoint blocks recovery.
    pub(in crate::service) fn advance(&self, owner: u64, cursor: u64) -> bool {
        self.owner == owner && cursor <= i64::MAX as u64
            && jsonutil::save_durable(&self.path, &self.proof(cursor)).is_ok()
    }
}

pub(super) struct Prior {
    cursor: u64,
    accepted: u64,
    resume: Json,
    pub(super) released: bool,
}

fn marker(rt: &Runtime, c: &CapitalContract, epoch: u64, writer: &str, sid: u64) -> Option<(Json, Input)> {
    let grant = rt.core().capital().confirmed_grant()?;
    let body = Json::object()
        .set("schema", Json::str("myrmeon-running-contract/1"))
        .set("account_origin", Json::str(rt.config.account_origin.hex()))
        .set("stream", Json::str(rt.risk_domain.as_str()))
        .set("contract", Json::str(Digest::of_json(&c.to_json()).hex()))
        .set("grant", Json::str(&grant.grant_id))
        .set("grant_generation", Json::int(grant.generation as i64))
        .set("binding", Json::str(grant.credential_binding.hex()))
        .set("auth_generation", Json::int(rt.core().auth_generation() as i64))
        .set("epoch", Json::int(epoch as i64))
        .set("writer", Json::str(writer)).set("session", Json::int(sid as i64));
    let seal = deadline_seal(rt, &body);
    let input = Input {
        path: worker_root(&rt.config, lease_id(c)).join("input-head.json"),
        owner: sid,
        key: deadline_seal(rt, &body.clone().set("purpose", Json::str("input"))),
    };
    Some((body.set("seal", Json::str(seal)), input))
}

fn supported(c: &CapitalContract) -> bool {
    c.resume_if_running()
        && contract_manifest(c).is_ok_and(|m| crate::worker::paper_recovery_policy(&m) == "DETERMINISTIC_COMPONENTS")
        && c.definition.get("program").and_then(|p| Program::from_json(p).ok())
            .is_some_and(|p| p.custom().is_none())
}

fn previous(rt: &Runtime, c: &CapitalContract) -> Option<Prior> {
    let root = worker_root(&rt.config, lease_id(c));
    let record = jsonutil::load(&root.join("running.json")).ok()?;
    let sid = record.uint_field::<u64>("session").ok().filter(|s| *s > 0)?;
    let epoch = rt.restore.epoch.checked_sub(1)?;
    let (expected, input) = marker(rt, c, epoch, rt.restore.previous_writer.as_deref()?, sid)?;
    if expected != record { return None; }
    let (header, state) = crate::worker_checkpoint::read(&root.join("worker.json.state"), c.strategy.as_str());
    let header = header?;
    let recovery::PersistedStrategyState::Present(state) = state else { return None; };
    let resume = header.get("resume")?;
    let cursor = resume.uint_field::<u64>("input_cursor").ok()?;
    let scope = worker_recovery_scope(rt, &c.strategy, c.manifest_digest, Some(c.program_digest));
    if jsonutil::load(&input.path).ok()? != input.proof(cursor)
        || state.manifest_digest != Some(c.manifest_digest)
        || !crate::worker_checkpoint::verified_pending(&header).ok()?.is_empty()
        || resume.str_field("scope") != Ok(scope.as_str())
        || resume.str_field("program_digest") != Ok(c.program_digest.hex().as_str())
        || resume.uint_field::<u64>("owner_session") != Ok(sid)
        || resume.uint_field::<u64>("auth_generation") != Ok(rt.core().auth_generation())
        || resume.uint_field::<u64>("service_epoch") != Ok(epoch)
        || resume.bool_field("clean_close") != Ok(false)
    { return None; }
    Some(Prior { cursor, accepted: state.accepted_cursor, resume: resume.clone(), released: false })
}

pub(in crate::service) fn attach(rt: &Runtime, id: &StrategyId, sid: u64, checkpoint: Option<&Json>,
    accepted: u64, exact: bool, history: &Arc<Mutex<WorkerInputHistory>>) -> Result<(bool, bool)> {
    let Some(c) = rt.core().capital().contract(id).filter(|c| supported(c)) else { return Ok((false, false)); };
    if !rt.config.mode.uses_native_venue() { return Ok((false, false)); }
    let denied = || invalid("CAPITAL_RESTART_CHECKPOINT_UNPROVEN");
    let prior = rt.capital_owner.as_ref().and_then(|o| o.restarts.get(id));
    let cursor = if let Some(p) = prior {
        if p.released || !exact || p.accepted != accepted || checkpoint != Some(&p.resume) {
            return Err(denied());
        }
        p.cursor
    } else { 0 };
    let (_, input) = marker(rt, c, rt.restore.epoch, rt.restore.current_writer.as_deref().ok_or_else(denied)?, sid)
        .ok_or_else(denied)?;
    let session = rt.sessions.get(&sid).ok_or_else(denied)?;
    if !input.advance(sid, cursor) || session.writer.shared.restart_input.set(input).is_err() {
        return Err(denied());
    }
    history.lock().map_err(|_| denied())?.cursor = cursor;
    Ok((true, prior.is_some()))
}

pub(super) fn record(rt: &Runtime, c: &CapitalContract, sid: u64) -> bool {
    let Some(writer) = rt.restore.current_writer.as_deref() else { return false; };
    let Some((body, _)) = marker(rt, c, rt.restore.epoch, writer, sid) else { return false; };
    jsonutil::save_durable(&worker_root(&rt.config, lease_id(c)).join("running.json"), &body).is_ok()
}

pub(super) fn retire(config: &ServiceConfig, lease: Digest) {
    let path = worker_root(config, lease).join("running.json");
    if path.try_exists().unwrap_or(true) && jsonutil::save_durable(&path, &Json::Null).is_err() {
        // Failure to replace a stale positive marker must fail closed.
        let _ = std::fs::OpenOptions::new().write(true).truncate(true).open(path)
            .and_then(|file| file.sync_all());
    }
}

fn healthy(rt: &Runtime, id: &StrategyId) -> bool {
    let core = rt.core();
    let Some(owner) = rt.capital_owner.as_ref() else {return false};
    let Some(grant) = core.capital().confirmed_grant() else {return false};
    if !rt.config.mode.uses_native_venue() || rt.restore.epoch < 2
        || rt.restore.previous_writer.is_none() || rt.restore.current_writer.is_none()
        || rt.restore.previous_writer == rt.restore.current_writer || rt.restore.durable_digest.is_none()
        || !(rt.economic_restore_complete && rt.restore.reconciled_in_memory || rt.restore.personal_review_ready)
        || rt.restore.epoch != core.stream_epoch() || rt.journal.epoch() != core.stream_epoch()
        || rt.journal.durable_prefix() < rt.restore.correction_end
        || rt.gateway.auth_generation() != core.auth_generation() || rt.margin_read_only
        || rt.scoped_stops.invalid || rt.stopped_strategies.contains(id)
        || rt.durable_fences.contains_key(id) || rt.gateway.identity_conflicted(id)
        || core.strategy_identity_conflicted(id) || core.is_stopped() || core.stop_reason().is_some()
        // A current Worker can finish a durable operator drain. Never launch
        // a new Worker from a reduction record or treat it as a send grant.
        || rt.protection.reducing(id) && !(released(rt, id) && operator::exit_requested(rt, id))
        || rt.gateway_disconnected || rt.backpressure
        || rt.historical_read_pending || rt.shutdown.active() || rt.shutdown.rejected_input()
        || rt.shutdown.reports_pending() || rt.journal_integrity_fault.is_some() || rt.journal_invalid_batch
        || core.pending_capital_receipt().is_some() || owner.verifying || owner.deferred_revoke.is_some()
        || !wallet_scope_valid(owner) || owner.credential_binding != Some(grant.credential_binding)
        || grant.desk_source.is_some() && !desk_grant_bound(rt, grant)
        || !core.capital().active_contract(id, contract_now_ms(rt)).is_some_and(CapitalContract::resume_if_running)
        || core.external_order_obligations().len() != 0 || core.held_historical_input().is_some()
        || core.has_pending_prediction_redemptions() || core.pending_installations() != 0
    { return false; }
    match order_isolation::scope(rt) {
        OrderScope::Clear => true,
        scope => core.managed_scope_bound(id, &scope)
            || (rt.config.product == Product::Spot && scope.independent_of(id)),
    }
}

fn startup(rt: &Runtime, id: &StrategyId) -> bool {
    rt.stopped && rt.send_control == "AWAITING_SEND_GRANT" && rt.gateway.is_stopped()
        && !rt.config.stop_file.try_exists().unwrap_or(true)
        && rt.gateway.stop_records().iter().all(|stop|
            stop.target != gateway::StopTarget::strategy(id) && (stop.target != gateway::StopTarget::Lane
                || stop.reason == "INITIAL_STOP" && stop.command_id == "startup"
                    && stop.auth_generation == rt.core().auth_generation()))
}

pub(super) fn restore(rt: &mut Runtime) {
    if rt.restore.epoch < 2 || rt.capital_owner.is_none() {return;}
    let contracts: Vec<_> = rt.core().capital().contracts().filter(|c| c.resume_if_running()).cloned().collect();
    for c in contracts {
        let id = &c.strategy;
        if rt.capital_owner.as_ref().is_none_or(|o| o.workers.contains_key(id) || o.restarts.contains_key(id))
            || !supported(&c) || !startup(rt, id) || !healthy(rt, id)
            || check_definition(&rt.config, &c).is_err() { continue; }
        let Some(proof) = previous(rt, &c) else {continue};
        rt.capital_owner.as_mut().unwrap().restarts.insert(id.clone(), proof);
        launch_and_log(rt, &c, false, true);
    }
}

pub(super) fn ready(rt: &Runtime, id: &StrategyId, msg: &Json) -> bool {
    rt.capital_owner.as_ref().and_then(|o| o.restarts.get(id)).is_none_or(|p|
        !p.released && msg.str_field("outcome") == Ok("EQUIVALENT_RESTORE")
            && msg.uint_field::<u64>("input_cursor") == Ok(p.cursor)
            && msg.uint_field::<u64>("accepted_cursor") == Ok(p.accepted))
}

pub(in crate::service) fn waiting(rt: &Runtime, id: &StrategyId) -> bool {
    rt.capital_owner.as_ref().and_then(|o| o.restarts.get(id)).is_some_and(|p| !p.released)
}

pub(in crate::service) fn released(rt: &Runtime, id: &StrategyId) -> bool {
    rt.capital_owner.as_ref().and_then(|o| o.restarts.get(id)).is_some_and(|p| p.released)
}

// This only retains an already queued item. Dispatch still requires
// allowed(), including a healthy, fully applied report cut.
pub(in crate::service) fn waiting_for_report(rt: &Runtime, id: &StrategyId) -> bool {
    released(rt, id) && startup(rt, id) && rt.gateway.restarted_worker_active(id)
}

pub(in crate::service) fn allowed(rt: &Runtime, id: &StrategyId) -> bool {
    released(rt, id) && healthy(rt, id)
        && rt.worker_by_strategy.get(id).and_then(|sid| rt.sessions.get(sid)).is_some_and(|s|
            s.ready_generation == Some(rt.core().auth_generation())
                && s.installed_auth_generation == Some(rt.core().auth_generation()))
        && (rt.stopped && rt.send_control == "AWAITING_SEND_GRANT" || sends_open(rt)
            || !rt.stopped && rt.send_control == "AUTHORIZED" && rt.restore.personal_review_ready)
        && rt.gateway.restarted_worker_active(id)
}

pub(in crate::service) fn any(rt: &Runtime) -> bool {
    rt.capital_owner.as_ref().is_some_and(|o| o.restarts.keys().any(|id| allowed(rt, id)))
}

pub(super) fn poll(rt: &mut Runtime) {
    let Some(owner) = rt.capital_owner.as_ref() else { return; };
    let pending: Vec<_> = owner.restarts.iter().filter(|(_,p)| !p.released).map(|(id,_)|id.clone()).collect();
    if pending.is_empty() || !shutdown::durable_head(rt) || journal_admission_blocked(rt)
        || client_session::denial(rt, 1).is_some() {return;}
    for id in pending {
        if !healthy(rt, &id) || !startup(rt, &id) || !rt.protection.independent_spot_ready(rt, &id)
            || !rt.protection.restart_matched(rt) {continue;}
        let Some(worker) = rt.capital_owner.as_ref().and_then(|o| o.workers.get(&id)) else {continue};
        let Some(sid) = worker.ready else {continue};
        let Some(session) = rt.sessions.get(&sid) else {continue};
        let Some(c) = rt.core().capital().active_contract(&id, contract_now_ms(rt)) else {continue};
        let generation = rt.core().auth_generation();
        if worker.child.is_none() || worker.error.is_some() || worker.lease != lease_id(c)
            || !worker.resume_allowed || worker.restart_release || rt.worker_by_strategy.get(&id) != Some(&sid)
            || session.strategy.as_ref() != Some(&id) || session.role != PeerRole::Worker
            || session.reader_closed.load(Ordering::Acquire) || session.clean_restore_only
            || session.installed_auth_generation != Some(generation) || session.ready_generation != Some(generation)
            || session.manifest_digest != Some(c.manifest_digest) || session.program_digest != Some(c.program_digest)
        {continue;}
        let lease = worker.send_lease;
        let closed = session.reader_closed.clone();
        let Some(mut expiry) = i64::try_from(grant_end(rt, c)).ok().and_then(|end|end.checked_mul(1_000_000)) else {continue};
        let scope = rt.capital_owner.as_ref().unwrap().usdm_scope;
        if let Some(scope) = scope {expiry = expiry.min(scope.utc_ns);}
        rt.gateway.bind_worker_lease(&id, lease, expiry, scope.map(|s| s.at), Some((sid, closed.clone())));
        if !rt.gateway.bind_restarted_worker(&id, lease, generation, closed) || !record(rt, c, sid) {
            rt.gateway.close_capital_lease(&id);
            continue;
        }
        let owner = rt.capital_owner.as_mut().unwrap();
        owner.workers.get_mut(&id).unwrap().restart_release = true;
        owner.restarts.get_mut(&id).unwrap().released = true;
        rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
            &Json::object().set("type", Json::str("CAPITAL_RESTART_AUTHORITY_DERIVED"))
                .set("strategy_id", Json::str(id.as_str())).set("session", Json::int(sid as i64))
                .set("writer", Json::str(&rt.writer_instance_id)).set("generation", Json::int(generation as i64))
                .set("epoch", Json::int(rt.restore.epoch as i64)).set("durable_prefix", Json::int(rt.journal.durable_prefix() as i64)));
        if let Ok(ready) = jsonutil::load(&rt.config.ready_file) {
            if ready.str_field("writer_instance_id") == Ok(rt.writer_instance_id.as_str()) {
                rt.diagnostics.snapshot(rt.config.ready_file.clone(), &rt.restore.with_proof(ready)
                    .set("status", Json::str("READY")).set("scoped_worker_ready", Json::Bool(true)));
            }
        }
        write_status(rt);
    }
}

fn grant_end(rt: &Runtime, c: &CapitalContract) -> u64 {
    rt.core().capital().confirmed_grant().and_then(|g| g.expires_at_ms)
        .map_or(c.expires_at_ms, |end| end.min(c.expires_at_ms))
}
