//! A cold Service owns the recovered ledger, never the previous Worker's lease.
//! Compare each interrupted installation with its own receipt and input suffix.
//! This report cannot serve as a clean STOP, a pause or a restart credential.
use super::*;

fn missing() -> EconError {
    invalid("INTERRUPTED_WORKER_EVIDENCE_UNVERIFIED")
}

fn account_end(rt: &Runtime) -> Result<&Json> {
    let report = rt.restore.diagnostics.as_ref().ok_or_else(missing)?;
    let coverage = object(report, "account_coverage")?;
    // Capture the private checkpoint once, at stopped bootstrap. The status
    // path withholds this projection until every correction is durable.
    if !rt.restore.reconciled_in_memory
        || rt.send_control != "AWAITING_SEND_GRANT"
        || rt.scoped_stops.invalid
        || !rt.scoped_stops.unconfirmed.is_empty()
        || !rt.restart_grants.is_empty()
        || !rt.stopped || !rt.gateway.is_stopped()
        || report.str_field("account_authority")? != "EXTERNAL"
        || !trace_digest(report.str_field("account_witness_digest")?)
        || !object(report, "recovery_proof")?.bool_field("account_history")?
        || !object(report, "liability_recovery")?.bool_field("strict_restore_complete")?
        || report.int_field("unknown_open_orders")? != 0
        || !coverage.bool_field("complete")?
        || coverage.int_field("from_ns")? != 0
        || coverage.int_field("through_ns")? < report.int_field("prior_durable_logical_ns")?
        || !object(report, "witness_differences")?.as_array().is_some_and(|a| a.is_empty())
        || !report.bool_field("paper_terminal_coverage")?
        || rt.core().has_unresolved_settlement()
        || rt.core().external_order_obligations().len() != 0
        || rt.core().orders().any(|(_, o)| rt.core().order_obligation_open(o))
    {
        return Err(missing());
    }
    let ends = object(report, "verified_epoch_ends")?.as_array().ok_or_else(missing)?;
    let end = ends.first().ok_or_else(missing)?;
    if end.uint_field::<u64>("epoch")?.checked_add(1) != Some(rt.restore.epoch)
        || end.uint_field::<u64>("sequence")? != rt.restore.durable_prefix
        || !trace_digest(end.str_field("event_id")?)
    {
        return Err(missing());
    }
    Ok(end)
}

fn check_account(saved: &Json, actual: &Json) -> Result<()> {
    crate::worker::parse_paused_account(saved)?;
    crate::worker::parse_paused_account(actual)?;
    // Other books may advance the shared revision without changing this book.
    if saved.uint_field::<u64>("economic_revision")? > actual.uint_field::<u64>("economic_revision")?
        || ["cash_free", "base_free", "position", "projected_position"]
            .iter().any(|key| saved.get(key) != actual.get(key))
    {
        return Err(missing());
    }
    Ok(())
}

// An old image can have the exact same idle cursor as its replacement.
// The Worker records this launch separately, before processing new frames.
fn check_launch(ready: &Json, state: &Json) -> Result<()> {
    let resume = object(state, "resume")?;
    if ready.str_field("status")? != "READY"
        || ready.str_field("strategy")? != state.str_field("strategy_instance")?
        || ready.str_field("manifest_digest")? != state.str_field("manifest_digest")?
        || ready.uint_field::<u64>("owner_session")? != resume.uint_field::<u64>("owner_session")?
        || ready.uint_field::<u64>("service_epoch")? != resume.uint_field::<u64>("service_epoch")?
        || ready.uint_field::<u64>("initial_checkpoint_generation")? >= state.uint_field::<u64>("checkpoint_generation")?
        || ready.uint_field::<u64>("core_accepted_cursor")? > state.uint_field::<u64>("accepted_cursor")?
    {
        return Err(missing());
    }
    Ok(())
}

fn inspect_book(rt: &Runtime, m: &Manager, id: &StrategyId, row: &Json, end: &Json,
    check: &mut &'static str) -> Result<Json> {
    *check = "INSTALLATION_SCOPE";
    let timeline = object(row, "order_timeline")?;
    let epoch = timeline.uint_field::<u64>("epoch")?;
    let generation = row.uint_field::<u64>("generation")?;
    let instrument = InstrumentId::new(object(row, "execution_scope")?.str_field("instrument")?)?;
    if epoch != end.uint_field::<u64>("epoch")?
        || timeline.str_field("stream_id")? != rt.journal.stream_id()
        || timeline.str_field("account")? != rt.config.account
        || timeline.str_field("logical_run")? != rt.config.logical_run
        || timeline.str_field("scope")? != rt.config.scope.as_str()
        || timeline.str_field("quote_asset")? != rt.config.quote
        || generation != rt.core().auth_generation()
        || instrument.as_str() != rt.config.instrument
        || !row.bool_field("exclusive_install_ledger")?
        || row.get("resume_attempt").is_some()
        || row.str_field("strategy_id")? != id.as_str()
        || rt.core().settlement_blocked(id)
        || rt.core().ledger().strategy(id).is_none()
    {
        return Err(missing());
    }
    *check = "INSTALLATION_RECEIPT";
    // The deployment approval owns the install command. Its nested deadline
    // grant has a separate reference and is checked against the stored reply.
    let grant = ExecutionAuthorization::from_json(object(row, "deadline_authorization")?)?;
    let reference = row.str_field("approval_hash")?;
    let cmd = object(&m.store, "used")?.str_field(reference)?;
    let original = object(object(object(&m.store, "receipts")?, cmd)?, "reply")?;
    if row.str_field("install_id")? != format!("paper-{}", hash(cmd))
        || !pause::pinned(original, row)
        || original.get("order_timeline") != Some(timeline)
        || original.get("deadline_authorization") != row.get("deadline_authorization")
        || original.get("execution_scope") != row.get("execution_scope")
        || original.get("approval_content_digest") != row.get("approval_content_digest")
        || !trace_digest(reference) || original.str_field("approval_hash")? != reference
        || original.get("generation") != row.get("generation")
        || original.get("exclusive_install_ledger") != row.get("exclusive_install_ledger")
        || grant.strategy_id != *id || grant.strategy_version != row.str_field("strategy_version")?
        || grant.auth_generation != generation
        || row.str_field("manifest_digest")? != grant.manifest_digest.hex()
    {
        return Err(missing());
    }
    *check = "WORKER_CHECKPOINT";
    let scope = worker_recovery_scope(rt, id, grant.manifest_digest,
        Some(Digest::parse_hex(row.str_field("program_digest")?)?));
    let root = m.worker_state_root(id.as_str()).ok_or_else(missing)?;
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let state = crate::worker_checkpoint::read(&path, id.as_str()).0.ok_or_else(missing)?;
    *check = "WORKER_LAUNCH";
    check_launch(&crate::jsonutil::load(&root.join("ready.json"))?, &state)?;
    let resume = object(&state, "resume")?;
    *check = "ACCEPTED_DECISION";
    let latest = rt.core().worker_decision_history(id, row.str_field("strategy_version")?)
        .filter(|r| r.strategy.as_ref() == Some(id) && r.receipt.disposition == Disposition::Accepted)
        .max_by_key(|r| r.receipt.accepted_cursor).ok_or_else(missing)?;
    let proposal = latest.original_proposal.as_ref().ok_or_else(missing)?;
    let accepted = latest.receipt.accepted_cursor;
    if accepted <= timeline.uint_field::<u64>("after_sequence")?
        || proposal.strategy_instance != *id
        || proposal.decision_key.strategy_id != *id
        || proposal.decision_key.strategy_version != row.str_field("strategy_version")?
        || proposal.logical_run.as_str() != rt.config.logical_run
        || proposal.trigger_key.mode != Mode::Paper
        || proposal.auth_generation != generation
        || proposal.decision_key.as_string() != latest.receipt.decision_key
        || proposal.payload_digest() != latest.payload_digest
        || state.uint_field::<u64>("checkpoint_generation")? == 0
        || resume.bool_field("clean_close")?
        || !object(resume, "pending_decisions")?.as_object().is_some_and(|p| p.is_empty())
    {
        return Err(missing());
    }
    *check = "CHECKPOINT_RECEIPT";
    let (input, cursor) = idle_checkpoint(&state, row, &scope, epoch, generation, end, &latest.receipt)?;
    *check = "INPUT_SUFFIX";
    if input == 0 || cursor != accepted || stopped_suffix::idle_gap(&root, input)?.is_some() {
        return Err(missing());
    }
    *check = "STRATEGY_BALANCE";
    let account = account_view_for(rt, None, false, id, Some(&instrument));
    let mut view = account.as_object().ok_or_else(missing)?.clone();
    view.remove("auth_generation");
    check_account(object(&state, "account")?, &Json::Object(view))?;
    Ok(Json::object()
        .set("status", Json::str("RECONCILED_STOPPED"))
        .set("source_epoch", Json::int(epoch as i64))
        .set("input_cursor", Json::int(input as i64))
        .set("accepted_cursor", Json::int(accepted as i64))
        .set("owner_session", object(resume, "owner_session")?.clone())
        .set("checkpoint_generation", object(&state, "checkpoint_generation")?.clone())
        .set("economic_cursor", object(end, "sequence")?.clone())
        .set("economic_event_id", object(end, "event_id")?.clone())
        .set("cash_free", object(&account, "cash_free")?.clone())
        .set("base_free", object(&account, "base_free")?.clone()))
}

pub(super) fn observe(rt: &Runtime, m: &Manager) -> BTreeMap<StrategyId, (Digest, Json)> {
    let mut observed = BTreeMap::new();
    if m.allowed.len() < 2 || rt.restore.epoch <= 1 {
        return observed;
    }
    let end = account_end(rt).ok();
    for name in &m.allowed {
        let (Ok(id), Some(row)) = (StrategyId::new(name), m.row(name)) else { continue };
        if field(row, "stage") != Some("ACTIVE") || rt.stopped_strategies.contains(&id) {
            continue;
        }
        let mut check = "ACCOUNT_HISTORY";
        let report = end.ok_or_else(missing)
            .and_then(|boundary| inspect_book(rt, m, &id, row, boundary, &mut check))
            .unwrap_or_else(|_| Json::object()
                .set("blocked_check", Json::str(check))
                .set("status", Json::str("BLOCKED"))
                .set("reason", Json::str(if end.is_some() { "BOOK_OR_CHECKPOINT_UNVERIFIED" }
                                         else { "ACCOUNT_OR_SETTLEMENT_UNVERIFIED" })))
            .set("schema", Json::str("myrmeon-paper-interruption/1"))
            .set("strategy_id", Json::str(name))
            .set("install_id", row.get("install_id").cloned().unwrap_or(Json::Null))
            .set("restore_epoch", Json::int(rt.restore.epoch as i64))
            .set("send_authority", Json::Bool(false));
        observed.insert(id, (Digest::of_json(row), report));
    }
    observed
}

#[test]
fn interrupted_books_refuse_previous_launch_at_equal_cursor() {
    let ready = Json::object().set("status", Json::str("READY")).set("strategy", Json::str("s"))
        .set("manifest_digest", Json::str("m")).set("owner_session", Json::int(19))
        .set("service_epoch", Json::int(2)).set("initial_checkpoint_generation", Json::int(53))
        .set("core_accepted_cursor", Json::int(23));
    let state = |session, generation| Json::object()
        .set("strategy_instance", Json::str("s")).set("manifest_digest", Json::str("m"))
        .set("accepted_cursor", Json::int(23)).set("checkpoint_generation", Json::int(generation))
        .set("resume", Json::object().set("owner_session", Json::int(session))
            .set("service_epoch", Json::int(2)).set("input_cursor", Json::int(32)));
    assert!(check_launch(&ready, &state(19, 54)).is_ok());
    for stale in [state(18, 53), state(18, 54), state(19, 53)] {
        assert!(check_launch(&ready, &stale).is_err());
    }
}

#[test]
fn interrupted_books_require_their_own_cash_and_inventory() {
    let account = |cash: &str, qty: &str, revision| Json::object()
        .set("cash_free", Json::str(cash))
        .set("base_free", Json::str(qty))
        .set("position", Json::str(qty))
        .set("projected_position", Json::str(qty))
        .set("economic_revision", Json::int(revision));
    let a = account("98", "1", 8);
    assert!(check_account(&a, &account("98", "1", 10)).is_ok());
    for bad in [account("99", "1", 8), account("98", "2", 8), account("98", "1", 7),
                a.clone().set("projected_position", Json::str("2"))] {
        assert!(check_account(&a, &bad).is_err());
    }
}
