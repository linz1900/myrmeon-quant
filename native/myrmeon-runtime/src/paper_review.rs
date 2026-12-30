//! Prepare, but never submit, a command for the current managed PAPER
//! installation. A review cannot consume a command ID, approval or lease.
use super::*;

const PAUSE: &str = "pause-strategy";
const RESUME: &str = "resume-paused-strategy";

fn target(row: &Json, cmd: &str, generation: u64, epoch: u64) -> Result<Json> {
    let mut request = Json::object()
        .set("control_protocol", Json::str(VERSION))
        .set("lifecycle_command_id", Json::str(cmd))
        .set(
            "expected_auth_generation",
            Json::int(
                generation
                    .try_into()
                    .map_err(|_| invalid("GENERATION_EXHAUSTED"))?,
            ),
        )
        .set(
            "service_epoch",
            Json::int(
                epoch
                    .try_into()
                    .map_err(|_| invalid("GENERATION_EXHAUSTED"))?,
            ),
        );
    for key in [
        "strategy_id",
        "install_id",
        "manifest_digest",
        "program_digest",
        "validation_digest",
    ] {
        request = request.set(key, Json::str(row.str_field(key)?));
    }
    Ok(request)
}

fn reply(cmd: &str, request: Json, reason: &str) -> Json {
    control_result(cmd, "REVIEWED", reason)
        .set("digest", Json::str(Digest::of_json(&request).hex()))
        .set("approved", Json::Bool(reason == "READY"))
        .set("request", request)
}

fn pause_schema(rt: &Runtime, id: &StrategyId) -> Result<&'static str> {
    if pause::exclusive(rt, id.as_str()) {
        return Ok("myrmeon-paper-pause/1");
    }
    if !rt
        .core()
        .orders()
        .any(|(_, order)| rt.core().order_obligation_open(order))
    {
        return Ok(shared::PAUSE);
    }
    // A paired pending settlement carries both original order identities.
    // No inference from the number of visible UI rows.
    if crate::recovery::paper_settlement::pending(rt.core(), id, true).is_some() {
        return Ok(shared::BATCH);
    }
    shared::pending_order(rt, id, false)?;
    Ok(shared::PENDING)
}

pub(super) fn inspect(rt: &Runtime, m: &Manager, msg: &Json, cmd: &str) -> Result<Json> {
    if !pause::ordinary(rt) {
        return Err(invalid("PAUSE_LANE_UNAVAILABLE"));
    }
    if m.store.get("receipts").and_then(|v| v.get(cmd)).is_some() {
        return Err(invalid("COMMAND_ID_ALREADY_USED"));
    }
    let input = object(msg, "request")?;
    input.config_fields(
        "PAPER strategy review",
        &["operation", "run", "gateway_approval_ref"],
    )?;
    let op = input.str_field("operation")?;
    if shared::owns_epoch(m, rt.restore.epoch)
        && !(op == PAUSE && shared::may_pause_again(m, msg, rt.restore.epoch))
    {
        return Err(invalid("SHARED_PAPER_RESTART_SCOPE_LOCKED"));
    }
    let run = object(input, "run")?;
    let tag = msg.str_field("strategy")?;
    let id = StrategyId::new(tag)?;
    let row = match op {
        PAUSE => bound_run(rt, tag, run)?,
        RESUME => bound_installation(rt, tag, run)?,
        _ => return Err(invalid("UNKNOWN_ACTION")),
    };
    let generation = rt.core().auth_generation();
    if let Some(value) = msg.get("generation").filter(|v| **v != Json::Null) {
        if value.as_i64().and_then(|v| u64::try_from(v).ok()) != Some(generation) {
            return Err(invalid("STALE_AUTH_GENERATION"));
        }
    }
    let mut req = target(row, cmd, generation, rt.restore.epoch)?;
    let worker = field(msg, "approval_ref").filter(|s| !s.trim().is_empty());
    let gateway = input.get("gateway_approval_ref");
    if op == PAUSE {
        if gateway.is_some() || worker.is_some() {
            return Err(invalid("UNEXPECTED_PAUSE_APPROVAL"));
        }
        req = req.set("schema", Json::str(pause_schema(rt, &id)?));
        let future = msg
            .clone()
            .set(
                "generation",
                object(&req, "expected_auth_generation")?.clone(),
            )
            .set("action", Json::str(PAUSE))
            .set("request", req.clone());
        pause::prepare(rt, &future, cmd, &Digest::of_json(&future).hex())?;
        return Ok(reply(cmd, req, "READY").set("gateway_required", Json::Bool(false)));
    }

    resume::require_owner(rt, m, row)?;
    let paused = pause::intact(rt, &id, row, latest_scoped_stop(rt, &id).as_deref())?;
    resume::disk_fence(rt, row)?;
    let head = resume::verified_head(rt, &id, row, paused)?;
    resume::verify_source(rt, &id, row, paused, None)?;
    let (schema, shared) = match paused.str_field("schema")? {
        "myrmeon-paper-pause/1" => ("myrmeon-paper-resume/1", false),
        shared::PAUSE => (shared::RESUME, true),
        shared::PENDING => (shared::SETTLED, true),
        shared::BATCH => (shared::BATCH_SETTLED, true),
        _ => return Err(invalid("PAUSE_RECORD_INVALID")),
    };
    let next = generation
        .checked_add(1)
        .and_then(|v| i64::try_from(v).ok())
        .ok_or_else(|| invalid("GENERATION_EXHAUSTED"))?;
    req = req
        .set("schema", Json::str(schema))
        .set("target_auth_generation", Json::int(next))
        .set("writer_instance_id", Json::str(&rt.writer_instance_id))
        .set("stream_id", Json::str(rt.journal.stream_id()))
        .set("pause_seal", object(paused, "seal")?.clone())
        .set(
            "account_witness_digest",
            object(&head, "account_witness_digest")?.clone(),
        );
    if let Some(settlement) = head.get("settlement_digest") {
        req = req.set("settlement_digest", settlement.clone());
    }
    let used = object(&m.store, "used")?;
    if let Some(reference) = gateway {
        let key = reference
            .as_str()
            .filter(|v| !v.trim().is_empty() && shared && Some(*v) != worker)
            .ok_or_else(|| invalid("RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"))?;
        if used.get(&hash(key)).is_some() {
            return Err(invalid("RESUME_GATEWAY_APPROVAL_ALREADY_USED"));
        }
        req = req.set("gateway_approval_ref", reference.clone());
    }
    let reason = if shared && gateway.is_none() {
        "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"
    } else if let Some(reference) = worker {
        if used.get(&hash(reference)).is_some() {
            return Err(invalid("RESUME_APPROVAL_ALREADY_USED"));
        }
        resume::approved(m, reference, row, &req, rt)?;
        "READY"
    } else {
        "RESUME_APPROVAL_REQUIRED"
    };
    let mut result = reply(cmd, req, reason).set("gateway_required", Json::Bool(shared));
    for key in [
        "original_approval_digest",
        "original_expires_at_ns",
        "original_grant_digest",
    ] {
        result = result.set(key, object(paused, key)?.clone());
    }
    Ok(result)
}
