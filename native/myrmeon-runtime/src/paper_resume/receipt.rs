//! Observation only. A sealed checkpoint can still predate socket delivery.
//! In particular it cannot establish the last receipt consumed by a Worker.
use super::*;
use myrmeon_core::core::DecisionRecord;

#[path = "stopped_suffix.rs"]
mod stopped_suffix;
#[path = "interruption.rs"]
mod interruption;

const UNVERIFIED: &str = "RECEIPT_EVIDENCE_UNVERIFIED";

fn blocked(reason: &str) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-paper-receipt-recovery/1"))
        .set("status", Json::str("BLOCKED"))
        .set("reason", Json::str(reason))
        .set("delivery", Json::str("UNKNOWN"))
}

// The launch receipt is saved before Worker startup. A replacement can
// observe that attempt without knowing whether the Worker ever ran.
fn stopped_resume_report(
    row: &Json,
    restored_epoch: u64,
    inspect_verified: impl FnOnce() -> Result<Option<Json>>,
) -> Option<Json> {
    if field(row, "stage") != Some(STAGE)
        || row.get("pause")?.get("shared_lane").is_none()
    {
        return None;
    }
    if row.get("resume_verified").is_some() {
        return inspect_verified().unwrap_or_else(|_| Some(blocked(UNVERIFIED)));
    }
    let attempt = row.get("resume_attempt")?;
    let epoch = attempt.uint_field::<u64>("epoch").ok()?;
    if epoch == 0 || epoch >= restored_epoch {
        return None;
    }
    Some(
        blocked("RESUME_CONFIRMATION_UNVERIFIED")
            .set("service_epoch", attempt.get("epoch")?.clone())
            .set("send_authority", Json::Bool(false)),
    )
}

/// Read the Service-selected files once during stopped startup. Do not open
/// InputSuffixStore here. Its normal open can repair a torn segment.
pub(in crate::service) fn observe(rt: &mut Runtime) {
    let Some(m) = rt.lifecycle.as_ref() else {
        return;
    };
    if !pause::ordinary(rt) || !rt.stopped || !rt.gateway.is_stopped() {
        return;
    }
    let mut reports = BTreeMap::new();
    for id in &rt.stopped_strategies {
        let Some(row) = m.row(id.as_str()) else {
            continue;
        };
        let report = stopped_resume_report(row, rt.restore.epoch, || inspect(rt, m, id, row));
        if let Some(report) = report {
            reports.insert(id.clone(), (Digest::of_json(row), report));
        }
    }
    let interrupted = interruption::observe(rt, m);
    let m = rt.lifecycle.as_mut().unwrap();
    m.interruption_recovery = interrupted;
    m.receipt_recovery = reports;
}

// Validate the archived inputs to confirm(), not a new approval. The old
// authorization may already have expired. Never read or consume a fresh pair.
fn launch_record(req: &Json, head: &Json, verified: &Json, receipts: &Json) -> Result<()> {
    let missing = || invalid(UNVERIFIED);
    let mut original = verified.as_object().ok_or_else(missing)?.clone();
    for key in [
        "worker_session",
        "input_cursor",
        "accepted_cursor",
        "file_digest",
        "checkpoint_generation",
    ] {
        original.remove(key).ok_or_else(missing)?;
    }
    let cmd = req.str_field("lifecycle_command_id")?;
    let saved = object(receipts, cmd)?;
    let reply = launch_reply(
        cmd,
        req.str_field("strategy_id")?,
        req.uint_field("service_epoch")?,
    );
    let settled = matches!(
        field(req, "schema"),
        Some(shared::SETTLED | shared::BATCH_SETTLED)
    );
    head.config_fields(
        "PAPER resume head",
        &[
            "reader_session",
            "source_generation",
            "account",
            "account_witness_digest",
            "prefix",
            "event_id",
            "settlement_digest",
        ],
    )?;
    crate::worker::parse_paused_account(object(head, "account")?)?;
    head.uint_field::<u64>("source_generation")?;
    if Json::Object(original) != *head
        || head.uint_field::<u64>("reader_session")? == 0
        || head.uint_field::<u64>("prefix")? == 0
        || !field(head, "event_id").is_some_and(trace_digest)
        || !field(head, "account_witness_digest").is_some_and(trace_digest)
        || req.get("account_witness_digest") != head.get("account_witness_digest")
        || settled != head.get("settlement_digest").is_some()
        || (settled && !field(head, "settlement_digest").is_some_and(trace_digest))
        || req.get("settlement_digest") != head.get("settlement_digest")
        || !field(verified, "file_digest").is_some_and(trace_digest)
        || !field(saved, "digest").is_some_and(trace_digest)
        || object(saved, "reply")? != &reply
    {
        return Err(missing());
    }
    Ok(())
}

fn inspect(rt: &Runtime, m: &Manager, id: &StrategyId, row: &Json) -> Result<Option<Json>> {
    let missing = || invalid(UNVERIFIED);
    let root = m.worker_state_root(id.as_str()).ok_or_else(missing)?;
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let state = crate::worker_checkpoint::read(&path, id.as_str())
        .0
        .ok_or_else(missing)?;
    let resume = object(&state, "resume")?;
    let pending = object(resume, "pending_decisions")?
        .as_object()
        .ok_or_else(missing)?;
    // The old pause proves the installation only. This is not a new pause.
    let pause = pause::intact(rt, id, row, latest_scoped_stop(rt, id).as_deref())?;
    disk_fence(rt, row)?;
    let attempt = object(row, "resume_attempt")?;
    let verified = object(row, "resume_verified")?;
    let req = object(attempt, "request")?;
    let epoch = attempt.uint_field::<u64>("epoch")?;
    let generation = req.uint_field::<u64>("target_auth_generation")?;
    let grant = object(attempt, "deadline_authorization")?;
    let worker = grant.str_field("authorization_ref")?;
    let gateway = shared::gateway_reference(pause, req, worker)?.ok_or_else(missing)?;
    let command = req.str_field("lifecycle_command_id")?;
    let used = object(&m.store, "used")?;
    launch_record(
        req,
        object(attempt, "head")?,
        verified,
        object(&m.store, "receipts")?,
    )?;
    if epoch >= rt.restore.epoch
        || !rt.restore.reconciled_in_memory
        || rt.send_control != "AWAITING_SEND_GRANT"
        || !pause::pinned(req, row)
        || req.get("pause_seal") != pause.get("seal")
        || req.str_field("stream_id")? != rt.journal.stream_id()
        || req.uint_field::<u64>("service_epoch")? != epoch
        || row.uint_field::<u64>("worker_resume_epoch")? != epoch
        || grant.uint_field::<u64>("auth_generation")? != generation
        || [worker, gateway]
            .iter()
            .any(|reference| field(used, &hash(reference)) != Some(command))
        || !field(attempt, "approval_digest").is_some_and(trace_digest)
        || !field(attempt, "gateway_approval_digest").is_some_and(trace_digest)
        || field(req, "control_protocol") != Some(VERSION)
        || req.get("expected_auth_generation") != row.get("generation")
        || req
            .uint_field::<u64>("expected_auth_generation")?
            .checked_add(1)
            != Some(generation)
        || verified.get("input_cursor") != pause.get("input_cursor")
        || verified.get("accepted_cursor") != pause.get("accepted_cursor")
    {
        return Err(missing());
    }
    let diagnostics = rt.restore.diagnostics.as_ref().ok_or_else(missing)?;
    let mut ends = object(diagnostics, "verified_epoch_ends")?
        .as_array()
        .ok_or_else(missing)?
        .iter()
        .filter(|e| e.uint_field::<u64>("epoch") == Ok(epoch));
    let end = ends.next().ok_or_else(missing)?;
    if ends.next().is_some()
        || end.uint_field::<u64>("sequence")? > rt.restore.durable_prefix
        || !field(end, "event_id").is_some_and(trace_digest)
    {
        return Err(missing());
    }
    let scope = worker_recovery_scope(
        rt,
        id,
        Digest::parse_hex(row.str_field("manifest_digest")?)?,
        Some(Digest::parse_hex(row.str_field("program_digest")?)?),
    );
    let latest = rt
        .core()
        .worker_decision_history(id, row.str_field("strategy_version")?)
        .filter(|r| {
            r.strategy.as_ref() == Some(id) && r.receipt.disposition == Disposition::Accepted
        })
        .map(|r| &r.receipt)
        .max_by_key(|receipt| receipt.accepted_cursor)
        .ok_or_else(missing)?;
    if pending.is_empty() {
        return inspect_idle(
            &root, &state, row, verified, &scope, epoch, generation, end, latest,
        );
    }
    let key = checkpoint(&state, row, verified, &scope, epoch, generation)?;
    if key == latest.decision_key || resume.str_field("last_decision_key")? != latest.decision_key {
        return Err(missing());
    }
    let anchor = resume.str_field("last_decision_key")?;
    let lookup = |key: &str| -> Result<&DecisionRecord> {
        let record = rt.core().decision(key).ok_or_else(missing)?;
        let proposal = record.original_proposal.as_ref().ok_or_else(missing)?;
        if record.strategy.as_ref() != Some(id)
            || proposal.strategy_instance != *id
            || proposal.decision_key.strategy_id != *id
            || proposal.decision_key.strategy_version != row.str_field("strategy_version")?
            || proposal.logical_run.as_str() != rt.config.logical_run
            || proposal.trigger_key.logical_run != proposal.logical_run
            || proposal.trigger_key.mode != Mode::Paper
            || proposal.trigger_key.scope != proposal.cut_ref.scope
            || proposal.decision_key.trigger_digest != proposal.trigger_key.digest()
            || proposal.auth_generation != generation
            || proposal.decision_key.as_string() != key
            || proposal.payload_digest() != record.payload_digest
            || record.receipt.decision_key != key
        {
            return Err(missing());
        }
        Ok(record)
    };
    let accepted = lookup(anchor)?;
    if rt.core().decision(key).is_none() {
        // A release refusal can be local to the old Service. A checkpoint
        // and a suffix can identify the gap but cannot recreate its original.
        return stopped_suffix::observe(&root, &state, verified, end, &accepted.receipt, key)
            .map(Some);
    }
    let rejected = lookup(key)?;
    report(
        resume,
        verified,
        end,
        &accepted.receipt,
        &rejected.receipt,
        rejected.payload_digest,
    )
    .map(Some)
}

// A private image may be internally consistent yet older than the retained
// Service inputs or accepted decisions. This is an observation, never an ACK.
fn idle_checkpoint(
    state: &Json,
    row: &Json,
    scope: &str,
    epoch: u64,
    generation: u64,
    end: &Json,
    latest: &DecisionReceipt,
) -> Result<(u64, u64)> {
    let resume = object(state, "resume")?;
    let input = resume.uint_field::<u64>("input_cursor")?;
    let accepted = state.uint_field::<u64>("accepted_cursor")?;
    let key = resume.str_field("last_decision_key")?;
    let identity = Json::object()
        .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
        .set("last_decision_key", Json::str(key))
        .set("accepted_cursor", Json::int(accepted as i64))
        .set("receipts", Json::array(Vec::new()));
    if !pause::idle(resume)
        || !trace_digest(key)
        || resume.str_field("scope")? != scope
        || state.str_field("strategy_instance")? != row.str_field("strategy_id")?
        || state.str_field("manifest_digest")? != row.str_field("manifest_digest")?
        || resume.str_field("program_digest")? != row.str_field("program_digest")?
        || resume.uint_field::<u64>("service_epoch")? != epoch
        || resume.uint_field::<u64>("owner_session")? == 0
        || resume.uint_field::<u64>("auth_generation")? != generation
        || resume.str_field("paper_recovery_policy")? != "DETERMINISTIC_COMPONENTS"
        || accepted > latest.accepted_cursor
        || latest.accepted_cursor > end.uint_field::<u64>("sequence")?
        || (accepted == latest.accepted_cursor && key != latest.decision_key)
        || resume.get("accepted_cursor") != state.get("accepted_cursor")
        || resume.str_field("receipt_digest")? != Digest::of_json(&identity).hex()
    {
        return Err(invalid(UNVERIFIED));
    }
    Ok((input, accepted))
}

fn inspect_idle(
    root: &Path,
    state: &Json,
    row: &Json,
    verified: &Json,
    scope: &str,
    epoch: u64,
    generation: u64,
    end: &Json,
    latest: &DecisionReceipt,
) -> Result<Option<Json>> {
    let (input, accepted) = idle_checkpoint(state, row, scope, epoch, generation, end, latest)?;
    if state.uint_field::<u64>("checkpoint_generation")?
        < verified.uint_field::<u64>("checkpoint_generation")?
        || input < verified.uint_field::<u64>("input_cursor")?
        || accepted < verified.uint_field::<u64>("accepted_cursor")?
    {
        return Err(invalid(UNVERIFIED));
    }
    let gap = stopped_suffix::idle_gap(root, input);
    let report = match gap {
        Ok(Some(report)) => report,
        Ok(None) if accepted == latest.accepted_cursor => return Ok(None),
        Ok(None) => blocked("ACCEPTED_DECISION_AHEAD_OF_CHECKPOINT"),
        Err(_) => blocked("IDLE_INPUT_SUFFIX_UNVERIFIED"),
    };
    Ok(Some(
        report
            .set("service_epoch", Json::int(epoch as i64))
            .set("input_cursor", Json::int(input as i64))
            .set("accepted_cursor", Json::int(accepted as i64))
            .set(
                "journal_accepted_cursor",
                Json::int(latest.accepted_cursor as i64),
            )
            .set("economic_cursor", object(end, "sequence")?.clone())
            .set("economic_event_id", object(end, "event_id")?.clone())
            .set("pending_decisions", Json::int(0))
            .set("delivered_receipt_cursor", Json::Null)
            .set("send_authority", Json::Bool(false)),
    ))
}

// The snapshot's receipt digest binds the last accepted key and the drained
// replay set. It does not count the rejection that is still pending here.
pub(crate) fn checkpoint<'a>(
    state: &'a Json,
    row: &Json,
    verified: &Json,
    scope: &str,
    epoch: u64,
    generation: u64,
) -> Result<&'a str> {
    let resume = object(state, "resume")?;
    let pending = object(resume, "pending_decisions")?;
    let entries = pending.as_object().ok_or_else(|| invalid(UNVERIFIED))?;
    let identity = Json::object()
        .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
        .set("pending_decisions", pending.clone());
    let receipts = Json::object()
        .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
        .set(
            "last_decision_key",
            object(resume, "last_decision_key")?.clone(),
        )
        .set("accepted_cursor", object(state, "accepted_cursor")?.clone())
        .set("receipts", Json::array(Vec::new()));
    if entries.len() != 1
        || resume.str_field("scope")? != scope
        || state.str_field("strategy_instance")? != row.str_field("strategy_id")?
        || state.str_field("manifest_digest")? != row.str_field("manifest_digest")?
        || resume.str_field("program_digest")? != row.str_field("program_digest")?
        || resume.uint_field::<u64>("service_epoch")? != epoch
        || resume.uint_field::<u64>("owner_session")?
            != verified.uint_field::<u64>("worker_session")?
        || resume.uint_field::<u64>("auth_generation")? != generation
        || resume.bool_field("clean_close")?
        || resume.str_field("paper_recovery_policy")? != "DETERMINISTIC_COMPONENTS"
        || state.uint_field::<u64>("checkpoint_generation")?
            <= verified.uint_field::<u64>("checkpoint_generation")?
        || resume.uint_field::<u64>("input_cursor")?
            <= verified.uint_field::<u64>("input_cursor")?
        || resume.get("accepted_cursor") != state.get("accepted_cursor")
        || resume.str_field("pending_digest")? != Digest::of_json(&identity).hex()
        || resume.str_field("receipt_digest")? != Digest::of_json(&receipts).hex()
    {
        return Err(invalid(UNVERIFIED));
    }
    Ok(entries.keys().next().unwrap())
}

pub(crate) fn report(
    resume: &Json,
    verified: &Json,
    end: &Json,
    accepted: &DecisionReceipt,
    rejected: &DecisionReceipt,
    payload: Digest,
) -> Result<Json> {
    let Disposition::Rejected { code } = &rejected.disposition else {
        return Err(invalid(UNVERIFIED));
    };
    // The rejected receipt carries Core's predecessor sequence. It is
    // neither an accepted decision nor evidence of receipt delivery.
    if field(object(resume, "pending_decisions")?, &rejected.decision_key)
        != Some(payload.hex().as_str())
        || field(resume, "last_decision_key") != Some(accepted.decision_key.as_str())
        || !rejected.order_refs.is_empty()
        || accepted.disposition != Disposition::Accepted
        || accepted.decision_key == rejected.decision_key
        || accepted.accepted_cursor != resume.uint_field::<u64>("accepted_cursor")?
        || accepted.accepted_cursor <= verified.uint_field::<u64>("prefix")?
        || rejected.accepted_cursor < accepted.accepted_cursor
        || rejected.accepted_cursor >= end.uint_field::<u64>("sequence")?
    {
        return Err(invalid(UNVERIFIED));
    }
    Ok(blocked("READ_ONLY_OWNER_REQUIRED")
        .set("service_epoch", object(resume, "service_epoch")?.clone())
        .set("owner_session", object(resume, "owner_session")?.clone())
        .set("decision_key", Json::str(&rejected.decision_key))
        .set("payload_digest", Json::str(payload.hex()))
        .set("code", Json::str(code))
        .set("economic_cursor", object(end, "sequence")?.clone())
        .set("economic_event_id", object(end, "event_id")?.clone())
        .set("worker_economic_cursor", Json::Null)
        .set("input_cursor", object(resume, "input_cursor")?.clone())
        .set(
            "accepted_cursor",
            object(resume, "accepted_cursor")?.clone(),
        )
        .set("last_decision_key", Json::str(&accepted.decision_key))
        .set("delivered_receipt_cursor", Json::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_paper_receipt_distinguishes_interrupted_launch_from_verified_recovery() {
        let row = Json::object()
            .set("stage", Json::str(STAGE))
            .set("pause", Json::object().set("shared_lane", Json::object()))
            .set("resume_attempt", Json::object().set("epoch", Json::int(3)));
        let unconfirmed = |r: &Json, epoch| {
            stopped_resume_report(r, epoch, || panic!("no verified checkpoint to inspect"))
        };
        assert!(unconfirmed(&row, 3).is_none());
        assert!(unconfirmed(&row.clone().set("pause", Json::object()), 4).is_none());
        let report = unconfirmed(&row, 4).unwrap();
        assert_eq!(report, blocked("RESUME_CONFIRMATION_UNVERIFIED")
            .set("service_epoch", Json::int(3))
            .set("send_authority", Json::Bool(false)));
        assert_eq!(field(&report, "delivery"), Some("UNKNOWN"));
        let verified = row.set("resume_verified", Json::object());
        let existing = blocked("READ_ONLY_OWNER_REQUIRED");
        assert_eq!(
            stopped_resume_report(&verified, 4, || Ok(Some(existing.clone()))),
            Some(existing)
        );
    }

    #[test]
    fn shared_paper_receipt_requires_complete_confirmed_head_and_launch_receipt() {
        let req = Json::object()
            .set("schema", Json::str(shared::BATCH_SETTLED))
            .set("lifecycle_command_id", Json::str("restart"))
            .set("strategy_id", Json::str("target"))
            .set("service_epoch", Json::int(3))
            .set("account_witness_digest", Json::str(hash("witness")))
            .set("settlement_digest", Json::str(hash("settlement")));
        let account = Json::object()
            .set("position", Json::str("1"))
            .set("projected_position", Json::str("1"))
            .set("base_free", Json::str("1"))
            .set("cash_free", Json::str("199"))
            .set("economic_revision", Json::int(7));
        let head = Json::object()
            .set("reader_session", Json::int(2))
            .set("source_generation", Json::int(1))
            .set("prefix", Json::int(49))
            .set("event_id", Json::str(hash("prior")))
            .set("account", account)
            .set("account_witness_digest", Json::str(hash("witness")))
            .set("settlement_digest", Json::str(hash("settlement")));
        let confirm = |h: &Json| {
            h.clone()
                .set("worker_session", Json::int(4))
                .set("input_cursor", Json::int(14))
                .set("accepted_cursor", Json::int(41))
                .set("file_digest", Json::str(hash("file")))
                .set("checkpoint_generation", Json::int(3))
        };
        let saved = |tag, epoch| {
            Json::object().set(
                "restart",
                Json::object()
                    .set("digest", Json::str(hash("command")))
                    .set("reply", launch_reply("restart", tag, epoch)),
            )
        };
        let receipts = saved("target", 3);
        let verified = confirm(&head);
        assert!(launch_record(&req, &head, &verified, &receipts).is_ok());
        assert!(launch_record(&req, &Json::object(), &verified, &receipts).is_err());
        for key in head.as_object().unwrap().keys() {
            let mut fields = head.as_object().unwrap().clone();
            fields.remove(key);
            let partial = Json::Object(fields);
            assert!(
                launch_record(&req, &partial, &verified, &receipts).is_err(),
                "{key}"
            );
            assert!(
                launch_record(&req, &partial, &confirm(&partial), &receipts).is_err(),
                "{key}"
            );
        }
        for key in ["account_witness_digest", "settlement_digest"] {
            let wrong = req.clone().set(key, Json::str(hash("changed")));
            assert!(launch_record(&wrong, &head, &verified, &receipts).is_err());
        }
        for bad in [Json::object(), saved("sibling", 3), saved("target", 4)] {
            assert!(launch_record(&req, &head, &verified, &bad).is_err());
        }
    }

    fn resume() -> Json {
        let pending = Json::object().set("second", Json::str(hash("stale")));
        let pending_id = Json::object()
            .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
            .set("pending_decisions", pending.clone());
        let receipts = Json::object()
            .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
            .set("last_decision_key", Json::str("first"))
            .set("accepted_cursor", Json::int(51))
            .set("receipts", Json::array(Vec::new()));
        Json::object()
            .set("scope", Json::str("scope"))
            .set("program_digest", Json::str(hash("program")))
            .set("owner_session", Json::int(4))
            .set("service_epoch", Json::int(3))
            .set("auth_generation", Json::int(2))
            .set(
                "paper_recovery_policy",
                Json::str("DETERMINISTIC_COMPONENTS"),
            )
            .set("input_cursor", Json::int(17))
            .set("clean_close", Json::Bool(false))
            .set("last_decision_key", Json::str("first"))
            .set("accepted_cursor", Json::int(51))
            .set(
                "receipt_digest",
                Json::str(Digest::of_json(&receipts).hex()),
            )
            .set("pending_decisions", pending)
            .set(
                "pending_digest",
                Json::str(Digest::of_json(&pending_id).hex()),
            )
    }

    #[test]
    fn shared_paper_receipt_requires_the_same_worker_and_both_identities() {
        let verified = Json::object()
            .set("worker_session", Json::int(4))
            .set("input_cursor", Json::int(14))
            .set("checkpoint_generation", Json::int(3));
        let row = Json::object()
            .set("strategy_id", Json::str("target"))
            .set("manifest_digest", Json::str(hash("manifest")))
            .set("program_digest", Json::str(hash("program")));
        let state = Json::object()
            .set("strategy_instance", Json::str("target"))
            .set("manifest_digest", Json::str(hash("manifest")))
            .set("accepted_cursor", Json::int(51))
            .set("checkpoint_generation", Json::int(4))
            .set("resume", resume());
        let check =
            |s: &Json| checkpoint(s, &row, &verified, "scope", 3, 2).is_ok_and(|k| k == "second");
        assert!(check(&state));
        for (key, value) in [
            ("scope", Json::str("other")),
            ("program_digest", Json::str(hash("other"))),
            ("owner_session", Json::int(5)),
            ("service_epoch", Json::int(2)),
            ("auth_generation", Json::int(3)),
            ("input_cursor", Json::int(14)),
            ("accepted_cursor", Json::int(53)),
            ("last_decision_key", Json::str("second")),
            ("clean_close", Json::Bool(true)),
            ("receipt_digest", Json::str(hash("altered"))),
            (
                "pending_decisions",
                Json::object().set("second", Json::str(hash("altered"))),
            ),
        ] {
            assert!(
                !check(&state.clone().set("resume", resume().set(key, value))),
                "{key}"
            );
        }
        for (key, value) in [
            ("strategy_instance", Json::str("sibling")),
            ("manifest_digest", Json::str(hash("other"))),
            ("checkpoint_generation", Json::int(3)),
            ("accepted_cursor", Json::int(53)),
        ] {
            assert!(!check(&state.clone().set(key, value)), "{key}");
        }
    }

    #[test]
    fn shared_paper_receipt_keeps_journal_input_acceptance_and_delivery_separate() {
        let verified = Json::object().set("prefix", Json::int(49));
        let end = Json::object()
            .set("sequence", Json::int(57))
            .set("event_id", Json::str(hash("end")));
        let accepted = DecisionReceipt {
            decision_key: "first".into(),
            disposition: Disposition::Accepted,
            accepted_cursor: 51,
            economic_revision: 8,
            order_refs: vec![],
        };
        let rejected = DecisionReceipt {
            decision_key: "second".into(),
            disposition: Disposition::Rejected {
                code: "TARGET_POSITION_CHANGED".into(),
            },
            accepted_cursor: 53,
            economic_revision: 8,
            order_refs: vec![],
        };
        let payload = Digest::of(b"stale");
        let check =
            |r: &DecisionReceipt, digest| report(&resume(), &verified, &end, &accepted, r, digest);
        let observed = check(&rejected, payload).unwrap();
        assert_eq!(observed, check(&rejected, payload).unwrap());
        assert_eq!(observed.str_field("status"), Ok("BLOCKED"));
        assert_eq!(observed.str_field("delivery"), Ok("UNKNOWN"));
        assert_eq!(observed.int_field("economic_cursor"), Ok(57));
        assert_eq!(observed.int_field("input_cursor"), Ok(17));
        assert_eq!(observed.int_field("accepted_cursor"), Ok(51));
        assert_eq!(observed.get("delivered_receipt_cursor"), Some(&Json::Null));
        assert_eq!(observed.get("worker_economic_cursor"), Some(&Json::Null));
        assert!(check(&rejected, Digest::of(b"other proposal")).is_err());
        for wrong in [
            DecisionReceipt {
                decision_key: "other".into(),
                ..rejected.clone()
            },
            DecisionReceipt {
                disposition: Disposition::Accepted,
                ..rejected.clone()
            },
            DecisionReceipt {
                accepted_cursor: 50,
                ..rejected.clone()
            },
            DecisionReceipt {
                accepted_cursor: 57,
                ..rejected.clone()
            },
        ] {
            assert!(check(&wrong, payload).is_err());
        }
        assert!(blocked(UNVERIFIED).get("decision_key").is_none());
    }
}
