//! Explicit pause of one ordinary PAPER installation. An emergency STOP cannot
//! be promoted to a pause by choosing a reason or replaying a management reply.
use super::*;

const PAUSE: &str = "myrmeon-paper-pause/1";

pub(super) fn pinned(req: &Json, row: &Json) -> bool {
    [
        "strategy_id",
        "install_id",
        "manifest_digest",
        "program_digest",
        "validation_digest",
    ]
    .iter()
    .all(|key| field(row, key).is_some_and(|s| !s.is_empty() && field(req, key) == Some(s)))
}

pub(super) fn ordinary(rt: &Runtime) -> bool {
    let cfg = &rt.config;
    let local = |addr: &str| {
        addr.parse::<std::net::SocketAddr>()
            .is_ok_and(|s| s.ip().is_loopback())
    };
    #[cfg(feature = "interval")]
    if rt.interval_paper.is_some() || cfg.rolling_source.is_some() {
        return false;
    }
    cfg.mode == Mode::Paper
        && cfg.product == Product::Spot
        && cfg.single_contract.is_none()
        && cfg.execution_authorizations.is_empty()
        && rt.capital_owner.is_none()
        && cfg.binance.is_none()
        && cfg.opening_book.is_none()
        && cfg.spot_instruments.is_empty()
        && local(&cfg.venue_addr)
        && local(&cfg.journal_addr)
        && cfg.recovery.as_ref().is_some_and(|r| {
            r.get("ordinary_paper_restart") == Some(&Json::Bool(true))
                && r.get("pg")
                    .and_then(|pg| field(pg, "host"))
                    .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                    .is_some_and(|ip| ip.is_loopback())
        })
        && rt.restore.current_writer.is_some()
}

pub(super) fn exclusive(rt: &Runtime, id: &str) -> bool {
    let Some(manager) = &rt.lifecycle else {
        return false;
    };
    ordinary(rt)
        && manager.allowed.len() == 1
        && manager.allowed.contains(id)
        && manager
            .store
            .get("entries")
            .and_then(Json::as_object)
            .is_some_and(|rows| rows.len() == 1)
        && matches!(rt.config.allocations.as_slice(), [(owner, asset, _)] if owner == id && asset == &rt.config.quote)
}

// Only the historical fixture policy uses test enrollment. The ordinary
// Service checks the reviewed callback contract in compatible_program.
pub(super) fn fills_selected() -> bool {
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        overlap::fills_selected()
    }
    #[cfg(not(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    {
        false
    }
}

pub(super) fn compatible_program(
    program: &Program,
    _manifest: &StrategyManifest,
    _schema: Option<&str>,
) -> bool {
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if fills_selected() {
        return _schema == Some(shared::BATCH)
            && crate::worker::paused_fills::reviewed(program, _manifest);
    }
    !program.requires_external_strategy()
        || (matches!(_schema, Some(shared::PENDING | shared::BATCH))
            && crate::worker::reviewed_events::reviewed(program, _manifest))
}

// Review checks the exact same immutable prerequisites as submission. Only
// request() below may stop a worker or commit a receipt.
pub(super) fn prepare(rt: &Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<(Json, Json, String)> {
    let req = object(msg, "request")?;
    req.config_fields(
        "PAPER pause",
        &[
            "schema",
            "control_protocol",
            "lifecycle_command_id",
            "expected_auth_generation",
            "service_epoch",
            "strategy_id",
            "install_id",
            "manifest_digest",
            "program_digest",
            "validation_digest",
        ],
    )?;
    let id = req.str_field("strategy_id")?;
    let strategy = StrategyId::new(id)?;
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m
        .row(id)
        .ok_or_else(|| invalid("STRATEGY_NOT_INSTALLED"))?
        .clone();
    let generation = rt.core().auth_generation();
    if field(msg, "strategy") != Some(id)
        || !matches!(
            field(req, "schema"),
            Some(PAUSE | shared::PAUSE | shared::PENDING | shared::BATCH)
        )
        || field(req, "control_protocol") != Some(VERSION)
        || field(req, "lifecycle_command_id") != Some(cmd)
        || req.uint_field("service_epoch") != Ok(rt.restore.epoch)
        || req.uint_field("expected_auth_generation") != Ok(generation)
        || msg.uint_field("generation") != Ok(generation)
        || !pinned(req, &row)
    {
        return Err(invalid("PAUSE_TARGET_MISMATCH"));
    }
    let pending = matches!(field(req, "schema"), Some(shared::PENDING | shared::BATCH))
        .then(|| shared::pending_order(rt, &strategy, field(req, "schema") == Some(shared::BATCH)))
        .transpose()?;
    let shared_lane = if matches!(
        field(req, "schema"),
        Some(shared::PAUSE | shared::PENDING | shared::BATCH)
    ) {
        Some(shared::binding(rt, &strategy, pending.as_ref())?)
    } else {
        None
    };
    if (shared_lane.is_none() && !exclusive(rt, id))
        || rt.stopped
        || rt.core().is_stopped()
        || rt.gateway.is_stopped()
        || rt.stopped_strategies.contains(&strategy)
        || rt.gateway.is_strategy_stopped(&strategy)
        || rt.scoped_stops.invalid
        || !rt.scoped_stops.unconfirmed.is_empty()
        || !rt.economic_restore_complete
        || rt.historical_read_pending
        || rt.shutdown.active()
        || rt.final_stops.contains_key(&strategy)
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || row.bool_field("exclusive_install_ledger") != Ok(true)
        || !current(rt, id).is_some_and(|view| view.bool_field("active") == Ok(true))
    {
        return Err(invalid("PAUSE_LANE_UNAVAILABLE"));
    }
    let sid = *rt
        .worker_by_strategy
        .get(&strategy)
        .ok_or_else(|| invalid("PAUSE_WORKER_REQUIRED"))?;
    let session = rt
        .sessions
        .get(&sid)
        .ok_or_else(|| invalid("PAUSE_WORKER_REQUIRED"))?;
    if session.clean_restore_only
        || session.economic_inputs
        || session.managed_adoption
        || session.durable_accepted_cursor.is_none()
        || !session.writer.ordered_worker_inputs
        || !admit(rt, &strategy, sid)
        || m.worker_pid(id).is_none()
    {
        return Err(invalid("PAUSE_WORKER_UNSUPPORTED"));
    }
    let root = m
        .worker_state_root(id)
        .ok_or_else(|| invalid("WORKER_DURABLE_ROOT_UNRESOLVED"))?;
    let cfg = jsonutil::load(&root.join("worker.json"))?;
    let manifest = StrategyManifest::from_json(object(&cfg, "manifest")?)?;
    let program = Program::from_json(object(&cfg, "program")?)?;
    if session.callback_events != program.requires_external_strategy()
        || !compatible_program(&program, &manifest, field(req, "schema"))
        || crate::worker::paper_recovery_policy(&manifest) != "DETERMINISTIC_COMPONENTS"
        || session.manifest_digest != Some(manifest.digest())
        || session.program_digest != Some(program.digest())
        || row.str_field("manifest_digest")? != manifest.digest().hex()
        || row.str_field("program_digest")? != program.digest().hex()
    {
        return Err(invalid("PAUSE_ARTIFACT_UNSUPPORTED"));
    }
    let stop_id = format!("pause-{}", hash(digest));
    if rt.scoped_stops.commands.contains_key(&stop_id)
        || m.store
            .get("stop_receipts")
            .and_then(|r| r.get(&stop_id))
            .is_some()
    {
        return Err(invalid("PAUSE_RECEIPT_UNAVAILABLE"));
    }
    let (row, previous) = cycle::retire(rt, row, sid)?;
    let intent = req
        .clone()
        .set("stop_command_id", Json::str(&stop_id))
        .set("owner_session", Json::int(sid as i64))
        .set("request_digest", Json::str(digest))
        .set(
            "original_expires_at_ns",
            Json::int(row.int_field("expires_at_ns")?),
        )
        .set(
            "original_grant_digest",
            Json::str(Digest::of_json(object(&row, "deadline_authorization")?).hex()),
        )
        .set(
            "original_approval_digest",
            Json::str(row.str_field("approval_content_digest")?),
        )
        .set("book", object(&row, "order_timeline")?.clone())
        .set(
            "writer",
            Json::str(rt.restore.current_writer.as_deref().unwrap()),
        );
    let intent = if session.callback_events && !fills_selected() {
        intent.set("reviewed_events", Json::Bool(true))
    } else { intent };
    let intent = match previous {
        Some(source) => intent.set("previous_resume", source),
        None => intent,
    };
    let intent = match shared_lane {
        Some(lane) => intent.set("shared_lane", lane),
        None => intent,
    };
    let intent = match pending {
        Some(order) => intent.set("pending_order", order),
        None => intent,
    };
    Ok((row, intent, stop_id))
}

pub(super) fn request(rt: &mut Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<Json> {
    let (row, intent, stop_id) = prepare(rt, msg, cmd, digest)?;
    let id = msg.str_field("strategy")?;
    let strategy = StrategyId::new(id)?;
    let reason = "EXPLICIT_PAPER_PAUSE";
    let scope = rt.config.scope.clone();
    let command = ControlCommand::new(
        msg.str_field("principal")?,
        &stop_id,
        Mode::Paper,
        scope.clone(),
        0,
        None,
        ControlAction::Stop {
            scope: scope.clone(),
            reason: reason.into(),
        },
    )?;
    // Any loss between the durable revocation and intent commit is a STOP.
    // No veto, retry or verification failure is allowed to reopen it.
    let ack = apply_strategy_stop_scoped(rt, &command, scope.as_str(), id, reason, false);
    if ack.bool_field("durable_ack") != Ok(true)
        || ack.get("final_stop").and_then(Json::as_object).is_none()
        || latest_scoped_stop(rt, &strategy).as_deref() != Some(&stop_id)
    {
        return Err(invalid("PAUSE_BOUNDARY_UNAVAILABLE_CHECK_STOP"));
    }
    let reply = control_result(cmd, "PAUSE_PENDING", "AWAITING_FINAL_CHECKPOINT")
        .set("strategy", Json::str(id))
        .set("durable_ack", Json::Bool(true))
        .set("stop_command_id", Json::str(stop_id));
    let m = rt.lifecycle.as_mut().unwrap();
    let updated = row
        .set("stage", Json::str("PAUSING"))
        .set("pause_intent", intent);
    m.save(receipt(
        &tagged(&m.store, "entries", id, updated),
        cmd,
        digest,
        &reply,
    ))?;
    Ok(reply)
}

pub(in crate::service) fn waiting_for_journal(rt: &Runtime, strategy: &StrategyId) -> bool {
    rt.lifecycle
        .as_ref()
        .and_then(|m| m.row(strategy.as_str()))
        .is_some_and(|row| field(row, "stage") == Some("PAUSING"))
        && rt.journal.durable_prefix() < rt.core().seq()
}

pub(in crate::service) fn finish(
    rt: &Runtime,
    strategy: &StrategyId,
    proof: &Json,
    states: &Json,
) -> Result<Option<Json>> {
    let Some(m) = rt.lifecycle.as_ref() else {
        return Ok(None);
    };
    let Some(row) = m
        .row(strategy.as_str())
        .filter(|row| field(row, "stage") == Some("PAUSING"))
    else {
        return Ok(None);
    };
    let intent = object(row, "pause_intent")?;
    let stop = intent.str_field("stop_command_id")?;
    let cmd = intent.str_field("lifecycle_command_id")?;
    let saved = object(object(&m.store, "receipts")?, cmd)?;
    let prefix = rt.journal.durable_prefix();
    let generation = rt.core().auth_generation();
    let cursor = proof.uint_field::<u64>("accepted_cursor")?;
    let latest = rt
        .core()
        .worker_decision_history(strategy, row.str_field("strategy_version")?)
        .filter(|r| r.receipt.disposition == Disposition::Accepted)
        .map(|r| r.receipt.accepted_cursor)
        .max()
        .unwrap_or(0);
    shared::verify_binding(rt, strategy, intent)?;
    if !pinned(intent, row)
        || saved.get("digest") != intent.get("request_digest")
        || field(object(saved, "reply")?, "stop_command_id") != Some(stop)
        || field(states, "command_id") != Some(stop)
        || latest_scoped_stop(rt, strategy).as_deref() != Some(stop)
        || !rt.gateway.is_strategy_stopped(strategy)
        || !rt.stopped_strategies.contains(strategy)
        || rt.scoped_stops.invalid
        || !rt.scoped_stops.unconfirmed.is_empty()
        || rt.stopped
        || rt.shutdown.active()
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || rt.gateway.is_stopped()
        || rt.core().is_stopped()
        || !rt.economic_restore_complete
        || generation != intent.uint_field::<u64>("expected_auth_generation")?
        || generation != proof.uint_field::<u64>("auth_generation")?
        || proof.uint_field::<u64>("service_epoch")? != rt.restore.epoch
        || proof.get("owner_session") != intent.get("owner_session")
        || field(proof, "strategy") != Some(strategy.as_str())
        || proof.get("manifest_digest") != intent.get("manifest_digest")
        || proof.get("program_digest") != intent.get("program_digest")
        || intent.int_field("original_expires_at_ns")? <= jsonutil::now_ns()
        || prefix != rt.core().seq()
        || Some(rt.journal.durable_digest()) != rt.core().last_event_id()
        || cursor != latest
        || cursor > prefix
        || rt.journal.epoch() != rt.restore.epoch
        || journal_admission_blocked(rt)
    {
        return Err(invalid("PAUSE_ECONOMIC_BOUNDARY_UNPROVEN"));
    }
    // A raced, unadmitted proposal is part of a valid inspection image.
    // Never offer it as an idle trading checkpoint or silently discard it.
    if !idle(proof) {
        return Ok(None);
    }
    let pause = intent
        .clone()
        .set("proof_digest", Json::str(Digest::of_json(proof).hex()))
        .set("accepted_cursor", Json::int(cursor as i64))
        .set("input_cursor", object(proof, "input_cursor")?.clone())
        .set("durable_prefix", Json::int(prefix as i64))
        .set(
            "durable_digest",
            Json::str(rt.journal.durable_digest().hex()),
        )
        .set(
            "economic_revision",
            Json::int(rt.core().financial_revision() as i64),
        )
        .set(
            "ledger_digest",
            Json::str(Digest::of_json(&rt.core().ledger().to_state_json()).hex()),
        );
    let pause = seal_rejections(rt, strategy, &row, proof, pause)?;
    let seal = Digest::of_json(&pause);
    Ok(Some(pause.set("seal", Json::str(seal.hex()))))
}

// The accepted decision cursor never advances for a risk rejection.
// Bind the actual numbered input to its exact economic receipt and payload.
// A fenced, unnumbered send or a failed handoff yields no evidence.
pub(in crate::service) fn record_rejection(
    rt: &Runtime, sid: u64, before: u64, proposal: &DecisionProposal, receipt: &DecisionReceipt,
) {
    let Some(session) = rt.sessions.get(&sid) else { return };
    if session.strategy.as_ref() != Some(&proposal.strategy_instance)
        || receipt.decision_key != proposal.decision_key.as_string()
        || !receipt.order_refs.is_empty() || !session.writer.ordered_worker_inputs
    {
        return;
    }
    let Ok(slot) = session.writer.shared.worker_history.lock() else { return };
    let Some((active, history)) = slot.as_ref() else { return };
    let Ok(mut h) = history.lock() else { return };
    if *active != sid || h.session != sid || !h.require_durable || h.exhausted
        || before.checked_add(1) != Some(h.cursor) { return; }
    let cursor = h.cursor;
    let identity = Json::object().set("receipt", receipt.to_json())
        .set("payload_digest", Json::str(proposal.payload_digest().hex()));
    h.paper_rejections.insert(cursor, Digest::of_json(&identity));
    while h.paper_rejections.len() > h.max_frames.min(512) {
        h.paper_rejections.pop_first();
    }
}

fn seal_rejections(rt: &Runtime, id: &StrategyId, row: &Json, proof: &Json, pause: Json) -> Result<Json> {
    let failed = || invalid("PAUSE_RECEIPT_COVERAGE_UNPROVEN");
    let accepted = proof.uint_field::<u64>("accepted_cursor")?;
    let mut wanted = BTreeSet::new();
    for record in rt.core().worker_decision_history(id, row.str_field("strategy_version")?) {
        if record.receipt.accepted_cursor <= accepted { continue; }
        let proposal = record.original_proposal.as_ref().ok_or_else(failed)?;
        if !matches!(record.receipt.disposition, Disposition::Rejected { .. })
            || !record.receipt.order_refs.is_empty()
            || proposal.auth_generation != rt.core().auth_generation()
            || proposal.payload_digest() != record.payload_digest
            || proposal.decision_key.as_string() != record.receipt.decision_key
            || record.receipt.accepted_cursor >= rt.core().seq() { return Err(failed()); }
        let identity = Json::object().set("receipt", record.receipt.to_json())
            .set("payload_digest", Json::str(record.payload_digest.hex()));
        if !wanted.insert(Digest::of_json(&identity)) { return Err(failed()); }
    }
    if wanted.is_empty() { return Ok(pause); }
    let key = (id.clone(), Digest::parse_hex(row.str_field("manifest_digest")?)?);
    let history = rt.worker_inputs.get(&key).ok_or_else(failed)?.lock().map_err(|_| failed())?;
    let input = proof.uint_field::<u64>("input_cursor")?;
    if history.session != proof.uint_field::<u64>("owner_session")?
        || !history.require_durable || history.exhausted || history.cursor != input
        || history.durable_cursor != input || proof.uint_field::<u64>("checkpoint_input_cursor")? != input
        || !proof.bool_field("clean_close")? { return Err(failed()); }
    let mut covered = Json::object();
    for (&cursor, digest) in &history.paper_rejections {
        if wanted.remove(digest) {
            covered = covered.set(digest.hex(), Json::int(cursor as i64));
        }
    }
    if !wanted.is_empty() { return Err(failed()); }
    Ok(pause.set("delivered_rejections", covered))
}

pub(in crate::service) fn delivered(rt: &Runtime, id: &StrategyId, originals: &[Json], proof: &Json) -> Result<()> {
    let failed = || invalid("PAUSE_RECEIPT_COVERAGE_UNPROVEN");
    let row = rt.lifecycle.as_ref().and_then(|m| m.row(id.as_str())).ok_or_else(failed)?;
    let pause = intact(rt, id, row, latest_scoped_stop(rt, id).as_deref())?;
    if proof.get("seal") != pause.get("proof_digest") || !idle(proof)
        || !proof.bool_field("clean_close")? || proof.get("input_cursor") != pause.get("input_cursor")
        || proof.get("accepted_cursor") != pause.get("accepted_cursor") { return Err(failed()); }
    covered_rejections(pause, originals)
}

fn covered_rejections(pause: &Json, originals: &[Json]) -> Result<()> {
    let failed = || invalid("PAUSE_RECEIPT_COVERAGE_UNPROVEN");
    let covered = object(pause, "delivered_rejections")?.as_object().ok_or_else(failed)?;
    let mut consumed = BTreeSet::new();
    let input = pause.uint_field::<u64>("input_cursor")?;
    for row in originals {
        let receipt = DecisionReceipt::from_json(object(row, "receipt")?)?;
        let cursor = covered.get(&Digest::of_json(row).hex()).and_then(Json::as_i64)
            .and_then(|v| u64::try_from(v).ok()).ok_or_else(failed)?;
        if !matches!(receipt.disposition, Disposition::Rejected { .. }) || !receipt.order_refs.is_empty()
            || receipt.accepted_cursor <= pause.uint_field::<u64>("accepted_cursor")?
            || receipt.accepted_cursor >= pause.uint_field::<u64>("durable_prefix")?
            || cursor == 0 || cursor > input || !consumed.insert(cursor) { return Err(failed()); }
    }
    if covered.len() != consumed.len() { return Err(failed()); }
    Ok(())
}

/// Only the exact stoppage created by the authenticated pause can be resumed.
/// Validate the durable tuple independently of the registry's display stage.
pub(super) fn intact<'a>(
    rt: &Runtime,
    strategy: &StrategyId,
    row: &'a Json,
    latest: Option<&str>,
) -> Result<&'a Json> {
    let pause = object(row, "pause")?;
    let mut body = pause
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("PAUSE_RECORD_INVALID"))?;
    let seal = body.remove("seal");
    let book = object(pause, "book")?;
    let stop = pause.str_field("stop_command_id")?;
    let m = rt
        .lifecycle
        .as_ref()
        .ok_or_else(|| invalid("PAUSE_MANAGER_UNAVAILABLE"))?;
    let saved = object(
        object(&m.store, "receipts")?,
        pause.str_field("lifecycle_command_id")?,
    )?;
    let ack = object(object(&m.store, "stop_receipts")?, stop)?;
    shared::verify_binding(rt, strategy, pause)?;
    if seal != Some(Json::str(Digest::of_json(&Json::Object(body)).hex()))
        || !pinned(pause, row)
        || !matches!(
            field(pause, "schema"),
            Some(PAUSE | shared::PAUSE | shared::PENDING | shared::BATCH)
        )
        || field(pause, "strategy_id") != Some(strategy.as_str())
        || field(pause, "proof_digest") != field(row, "final_stop_proof_digest")
        || field(object(row, "final_stop_states")?, "command_id") != Some(stop)
        || row.bool_field("clean_completion") != Ok(true)
        || row.bool_field("cross_service_restore_allowed") != Ok(true)
        || pause.get("original_expires_at_ns") != row.get("expires_at_ns")
        || pause.get("expected_auth_generation") != row.get("generation")
        || pause.get("original_approval_digest") != row.get("approval_content_digest")
        || pause.str_field("original_grant_digest")?
            != Digest::of_json(object(row, "deadline_authorization")?).hex()
        || pause.get("book") != row.get("order_timeline")
        || field(book, "stream_id") != Some(rt.journal.stream_id())
        || field(book, "account") != Some(&rt.config.account)
        || field(book, "logical_run") != Some(&rt.config.logical_run)
        || field(book, "scope") != Some(rt.config.scope.as_str())
        || field(book, "quote_asset") != Some(&rt.config.quote)
        || saved.get("digest") != pause.get("request_digest")
        || stop != format!("pause-{}", hash(pause.str_field("request_digest")?))
        || field(object(saved, "reply")?, "stop_command_id") != Some(stop)
        || field(ack, "reason") != Some("EXPLICIT_PAPER_PAUSE")
        || field(ack, "strategy") != Some(strategy.as_str())
        || object(ack, "reply")?.bool_field("durable_ack") != Ok(true)
        || latest != Some(stop)
        || rt.scoped_stops.invalid
        || !rt.scoped_stops.unconfirmed.is_empty()
        || rt.core().is_stopped()
        || rt.shutdown.active()
        || !rt.gateway.is_strategy_stopped(strategy)
        || (rt.stopped || rt.gateway.is_stopped()) && rt.send_control != "AWAITING_SEND_GRANT"
    {
        return Err(invalid("PAUSE_PROOF_OR_REVOCATION_CHANGED"));
    }
    Ok(pause)
}

pub(super) fn idle(proof: &Json) -> bool {
    let empty = Json::object()
        .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
        .set("pending_decisions", Json::object());
    field(proof, "pending_digest") == Some(&Digest::of_json(&empty).hex())
}

#[test]
fn paper_pause_projection_binds_delivered_rejections_without_consuming_a_pending_proposal() {
    let rejection = |key: &str, cursor: u64| {
        let receipt = DecisionReceipt {
            decision_key: key.to_owned(),
            disposition: Disposition::Rejected { code: "POSITION_LIMIT".into() },
            accepted_cursor: cursor,
            economic_revision: 9,
            order_refs: vec![],
        };
        Json::object().set("receipt", receipt.to_json())
            .set("payload_digest", Json::str(Digest::of(key.as_bytes()).hex()))
    };
    let rows = [rejection("one", 20), rejection("two", 21)];
    let pins = |second: i64| Json::object().set("accepted_cursor", Json::int(11))
        .set("input_cursor", Json::int(19)).set("durable_prefix", Json::int(22))
        .set("delivered_rejections", Json::object()
            .set(Digest::of_json(&rows[0]).hex(), Json::int(16))
            .set(Digest::of_json(&rows[1]).hex(), Json::int(second)));
    let sealed = pins(19);
    covered_rejections(&sealed, &rows).unwrap();
    assert!(covered_rejections(&pins(20), &rows).is_err());
    assert!(covered_rejections(&pins(16), &rows).is_err());
    assert!(covered_rejections(&sealed, &rows[..1]).is_err());
    assert!(covered_rejections(&sealed, &[rows[0].clone(), rows[0].clone()]).is_err());
    let changed = rows[1].clone().set("payload_digest", Json::str(Digest::ZERO.hex()));
    assert!(covered_rejections(&sealed, &[rows[0].clone(), changed]).is_err());
    assert!(covered_rejections(&sealed.clone().set("accepted_cursor", Json::int(20)), &rows).is_err());
    assert!(covered_rejections(&sealed.set("durable_prefix", Json::int(21)), &rows).is_err());
}

#[test]
fn pause_requires_a_proven_empty_pending_set() {
    let proof = |pending| {
        let identity = Json::object()
            .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
            .set("pending_decisions", pending);
        Json::object().set(
            "pending_digest",
            Json::str(Digest::of_json(&identity).hex()),
        )
    };
    assert!(idle(&proof(Json::object())));
    assert!(!idle(&proof(
        Json::object().set("unadmitted", Json::str(Digest::ZERO.hex()))
    )));
    assert!(!idle(&Json::object()));
}
