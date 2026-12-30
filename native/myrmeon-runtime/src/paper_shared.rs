//! A shared PAPER pause pins every allocation and every *other* owner's
//! completed STOP. The pause itself never conveys Gateway authority.
use super::*;

pub(super) const PAUSE: &str = "myrmeon-paper-pause/2";
pub(super) const RESUME: &str = "myrmeon-paper-resume/2";
pub(super) const PENDING: &str = "myrmeon-paper-pause/3";
pub(super) const SETTLED: &str = "myrmeon-paper-resume/3";

pub(super) const BATCH: &str = "myrmeon-paper-pause/4";
pub(super) const BATCH_SETTLED: &str = "myrmeon-paper-resume/4";

pub(super) fn pending_order(rt: &Runtime, id: &StrategyId, batch: bool) -> Result<Json> {
    let order = crate::recovery::paper_settlement::pending(rt.core(), id, batch)
        .ok_or_else(|| invalid("SHARED_PAPER_PENDING_ORDER_UNPROVEN"))?;
    let row = rt.lifecycle.as_ref().and_then(|m| m.row(id.as_str()))
        .ok_or_else(|| invalid("SHARED_PAPER_ORDER_ORIGIN_UNPROVEN"))?;
    let accepted = rt.core().worker_decision_history(id, row.str_field("strategy_version")?)
        .filter(|r| r.receipt.disposition == Disposition::Accepted)
        .map(|r| r.receipt.accepted_cursor)
        .max().ok_or_else(|| invalid("SHARED_PAPER_ORDER_ORIGIN_UNPROVEN"))?;
    verify_origins(rt, id, &order, accepted, None)?;
    Ok(order)
}

fn inside_pause(target: u64, sibling: u64, prefix: u64, current: u64) -> bool {
    target <= prefix && sibling <= prefix && prefix <= current
}

#[test]
fn paper_split_settlement_sibling_uses_its_own_stop_before_the_global_seal() {
    assert!(inside_pause(10, 14, 20, 20));
    assert!(inside_pause(10, 14, 20, 25));
    assert!(inside_pause(15, 14, 20, 25));
    assert!(!inside_pause(10, 21, 20, 25));
    assert!(!inside_pause(21, 14, 20, 25));
    assert!(!inside_pause(10, 14, 20, 19));
}

// The original sibling approval has its own installation and STOP boundary.
// Never verify it against the target's accepted cursor or infer its authority
// from the presence of an order in the domain ledger.
fn verify_origins(
    rt: &Runtime,
    id: &StrategyId,
    order: &Json,
    accepted: u64,
    sealed: Option<&Json>,
) -> Result<()> {
    let sibling = order.get("sibling_order");
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let fixture = {
        use crate::recovery::paper_settlement::partial;
        (partial::enabled() || partial::fee_marker() || partial::sibling_marker() || partial::first_marker())
            .then(partial::interleaved)
    };
    #[cfg(not(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    let fixture: Option<bool> = None;
    let invalid_scope = || invalid("SHARED_PAPER_SIBLING_ORDER_UNPROVEN");
    if fixture.is_some_and(|expected| sibling.is_some() != expected) {
        return Err(invalid_scope());
    }
    for pending in crate::recovery::paper_settlement::siblings(order).ok_or_else(invalid_scope)? {
        let name = pending.str_field("strategy")?;
        let other = StrategyId::new(name)?;
        let owner = rt
            .lifecycle
            .as_ref()
            .and_then(|m| m.row(name))
            .ok_or_else(invalid_scope)?;
        let stop = object(owner, "final_stop_states")?;
        let limit = stop.uint_field::<u64>("accepted_cursor")?;
        let prefix = match sealed {
            Some(record) => record.uint_field::<u64>("durable_prefix")?,
            None => rt.core().seq(),
        };
        if &other == id
            || ((fixture.is_some() || order.get("schema").is_some())
                && field(order, "schema") != Some(crate::recovery::paper_settlement::BATCH))
            || pending.get("schema").is_some()
            || field(owner, "stage") != Some("STOPPED")
            || stop.bool_field("clean_completion") != Ok(true)
            || latest_scoped_stop(rt, &other).as_deref() != Some(stop.str_field("command_id")?)
            || !inside_pause(accepted, limit, prefix, rt.core().seq())
        {
            return Err(invalid_scope());
        }
        verify_origin(rt, &other, pending, limit, None)?;
    }
    verify_origin(rt, id, order, accepted, sealed)
}

// A newly pending order belongs to the current writer. Rechecking a sealed
// order after activation must still use the paused writer's decision window.
struct OrderOrigin {
    after: u64,
    generation: u64,
}

impl OrderOrigin {
    fn admits(&self, generation: u64, cursor: u64, orders: usize, through: u64) -> bool {
        generation == self.generation
            && cursor.saturating_sub(orders as u64) > self.after
            && cursor <= through
    }
}

fn order_origin(row: &Json, sealed: Option<&Json>) -> Result<OrderOrigin> {
    let unknown = || invalid("SHARED_PAPER_ORDER_ORIGIN_UNPROVEN");
    let (book, generation) = if let Some(record) = sealed {
        if !pause::pinned(record, row) {
            return Err(unknown());
        }
        (object(record, "book")?, record.uint_field::<u64>("expected_auth_generation")?)
    } else {
        (object(row, "order_timeline")?, row.uint_field::<u64>("generation")?)
    };
    let installed = book.uint_field::<u64>("after_sequence")?;
    if book.int_field("epoch") != Ok(1) {
        return Err(unknown());
    }
    let Some(epoch) = book.get("resume_epoch") else {
        if sealed.is_some_and(|record| {
            record.int_field("service_epoch") != Ok(1) || record.get("previous_resume").is_some()
        }) {
            return Err(unknown());
        }
        return Ok(OrderOrigin { after: installed, generation });
    };
    let (request, prefix) = if sealed.is_none() && field(row, "stage") == Some("ACTIVE") {
        (
            object(object(row, "resume_attempt")?, "request")?,
            object(row, "resume_verified")?.uint_field::<u64>("prefix")?,
        )
    } else {
        let source = match sealed {
            Some(record) => record,
            None if field(row, "stage") == Some("PAUSING") => object(row, "pause_intent")?,
            None => object(row, "pause")?,
        };
        if source.get("service_epoch") != Some(epoch) {
            return Err(unknown());
        }
        let previous = object(source, "previous_resume")?;
        (
            object(previous, "request")?,
            previous.uint_field::<u64>("verified_prefix")?,
        )
    };
    if !pause::pinned(request, row)
        || request.get("service_epoch") != Some(epoch)
        || request.str_field("writer_instance_id")? != book.str_field("resume_writer")?
        || request.uint_field::<u64>("target_auth_generation")? != generation
        || prefix <= installed
    {
        return Err(unknown());
    }
    Ok(OrderOrigin { after: prefix, generation })
}

fn verify_origin(
    rt: &Runtime,
    id: &StrategyId,
    order: &Json,
    accepted: u64,
    sealed: Option<&Json>,
) -> Result<()> {
    use myrmeon_core::event::Action;
    let unknown = || invalid("SHARED_PAPER_ORDER_ORIGIN_UNPROVEN");
    let row = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.row(id.as_str()))
        .ok_or_else(unknown)?;
    let origin = order_origin(row, sealed)?;
    let rows = if field(order, "schema") == Some(crate::recovery::paper_settlement::BATCH) {
        let rows = order
            .get("orders")
            .and_then(Json::as_array)
            .ok_or_else(unknown)?;
        if !crate::recovery::paper_settlement::valid_batch(rows.len()) {
            return Err(unknown());
        }
        rows.as_slice()
    } else {
        std::slice::from_ref(order)
    };
    let digest = rows[0].str_field("approved_digest")?;
    let mut decisions = rt
        .core()
        .worker_decision_history(id, row.str_field("strategy_version")?)
        .filter(|r| {
            r.receipt
                .order_refs
                .iter()
                .any(|a| Digest::of_json(&a.to_json()).hex() == digest)
        });
    let record = decisions.next().ok_or_else(unknown)?;
    let proposal = record.original_proposal.as_ref().ok_or_else(unknown)?;
    let refs = &record.receipt.order_refs;
    if refs.len() != rows.len() || refs.len() != proposal.actions.len() {
        return Err(unknown());
    }
    if decisions.next().is_some()
        || record.receipt.disposition != Disposition::Accepted
        || !origin.admits(proposal.auth_generation, record.receipt.accepted_cursor, refs.len(), accepted)
        || accepted > rt.core().seq()
        || proposal.strategy_instance != *id
        || proposal.decision_key.strategy_id != *id
        || proposal.logical_run.as_str() != rt.config.logical_run
    {
        return Err(unknown());
    }
    let payload = proposal.payload_digest();
    for ((approved, action), row) in refs.iter().zip(&proposal.actions).zip(rows) {
        if proposal.auth_generation != approved.auth_generation
            || approved.strategy_instance != *id
            || row.str_field("approved_digest")? != Digest::of_json(&approved.to_json()).hex()
            || row.str_field("order_ref")? != approved.logical_order_id.hex()
            || row.str_field("client_order_id")? != approved.client_order_id.as_str()
            || payload != approved.logical_payload_digest
            || !matches!(action, Action::PlaceIoc { venue, instrument, product, side, price, qty }
                if venue == &approved.venue && instrument == &approved.instrument
                    && product == &approved.product && side == &approved.side
                    && price == &approved.price && qty == &approved.qty)
        {
            return Err(unknown());
        }
    }
    Ok(())
}

pub(super) fn owns_epoch(m: &Manager, epoch: u64) -> bool {
    m.allowed.iter().any(|tag| {
        m.row(tag).is_some_and(|row| {
            row.get("resume_attempt").is_some_and(|attempt| {
                attempt.uint_field("epoch") == Ok(epoch)
                    && attempt.get("gateway_approval_digest").is_some()
            }) || ["pause_intent", "pause"].iter().any(|key| {
                row.get(key).is_some_and(|record| {
                    record.uint_field("service_epoch") == Ok(epoch)
                        && record.get("previous_resume").and_then(|p| p.get("gateway_approval_digest")).is_some()
                })
            })
        })
    })
}

// A partial reopening may only narrow its own rights. The siblings stay fenced.
pub(super) fn may_pause_again(m: &Manager, msg: &Json, epoch: u64) -> bool {
    field(msg, "strategy").and_then(|id| m.row(id)).is_some_and(|row| {
        field(row, "stage") == Some("ACTIVE") && row.get("resume_verified").is_some()
            && row.get("resume_attempt").is_some_and(|attempt| {
                attempt.uint_field("epoch") == Ok(epoch) && attempt.get("gateway_approval_digest").is_some()
            })
    })
}

// The original owner retains FinalStopState after the clean exit. Later
// owners have only the persisted completion. Never accept failed cleanup as
// clean, and compare stable fields only (age and deadline are observations).
fn sibling_completed(name: &str, stop: &str, saved: &Json, retained: Option<&Json>) -> bool {
    field(saved, "strategy") == Some(name)
        && field(saved, "command_id") == Some(stop)
        && [
            "stop_effective",
            "durable_stop_ack",
            "worker_final_completion",
            "process_exit",
            "clean_completion",
            "cross_service_restore_allowed",
        ]
        .iter()
        .all(|key| saved.bool_field(key) == Ok(true))
        && retained.is_none_or(|state| {
            state.bool_field("clean_completion") == Ok(true)
                && [
                    "strategy",
                    "command_id",
                    "pid",
                    "process",
                    "durable_stop_ack",
                    "worker_final_completion",
                    "process_exit",
                    "accepted_cursor",
                    "input_cursor",
                    "suffix_flushed_cursor",
                    "suffix_last_cursor",
                ]
                .iter()
                .all(|key| state.get(key) == saved.get(key))
        })
}

// Check the stopped installation at shared lifecycle boundaries, including
// candidate admission, post-save release and the first proposal. This is
// evidence of a STOP only. It never installs a grant for the sibling.
fn verify_sibling_files(m: &Manager, name: &str, stop: &str, scope: &str) -> Result<()> {
    let mismatch = || invalid("SHARED_PAPER_SIBLING_PROOF_MISMATCH");
    let row = m.row(name).ok_or_else(mismatch)?;
    let root = m.worker_state_root(name).ok_or_else(mismatch)?;
    let proof = load_final_stop_proof(&root)
        .map_err(|_| mismatch())?
        .ok_or_else(|| invalid("SHARED_PAPER_SIBLING_PROOF_MISSING"))?;
    let states = object(row, "final_stop_states")?;
    if field(&proof, "schema") != Some("myrmeon-worker-final-stop-proof/1")
        || field(&proof, "seal") != field(row, "final_stop_proof_digest")
        || field(&proof, "scope") != Some(scope)
        || field(&proof, "strategy") != Some(name)
        || field(states, "command_id") != Some(stop)
        || proof.get("states") != Some(states)
        || proof.bool_field("clean_close") != Ok(true)
        || row.bool_field("cross_service_restore_allowed") != Ok(true)
        || proof.uint_field::<u64>("auth_generation")? != row.uint_field::<u64>("generation")?
        || proof.str_field("manifest_digest")? != row.str_field("manifest_digest")?
        || proof.str_field("program_digest")? != row.str_field("program_digest")?
        || proof.uint_field::<u64>("checkpoint_input_cursor")?
            != proof.uint_field::<u64>("input_cursor")?
        || proof.uint_field::<u64>("checkpoint_accepted_cursor")?
            != proof.uint_field::<u64>("accepted_cursor")?
    {
        return Err(mismatch());
    }

    verify_sealed_checkpoint(&root, &proof)
        .map(|_| ())
        .map_err(|_| invalid("SHARED_PAPER_SIBLING_CHECKPOINT_MISMATCH"))
}

pub(super) fn verify_sealed_checkpoint(root: &Path, proof: &Json) -> Result<Json> {
    // The proof pins the expected bytes. Only the registry selects the
    // directory and only the Service's fixed basename selects the file.
    let mut expected = Json::object();
    for key in [
        "scope",
        "strategy",
        "manifest_digest",
        "program_digest",
        "service_epoch",
        "owner_session",
        "auth_generation",
        "checkpoint_generation",
        "input_cursor",
        "accepted_cursor",
        "pending_digest",
        "receipt_digest",
        "clean_close",
    ] {
        expected = expected.set(key, object(proof, key)?.clone());
    }
    for key in ["file_name", "file_size", "file_digest", "payload_seal"] {
        expected = expected.set(key, object(proof, &format!("checkpoint_{key}"))?.clone());
    }
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    verify_worker_checkpoint_file(&path, &expected)
        .map_err(|_| invalid("SHARED_PAPER_CHECKPOINT_MISMATCH"))
}

// Re-read the approved clean source before any candidate directory or grant
// usage is recorded. A stopped sibling may remain readable without this pin.
pub(super) fn verify_pause_source(
    root: &Path,
    proof: &Json,
    observer: Option<Digest>,
) -> Result<()> {
    let missing = || invalid("RESUME_PAUSED_INPUT_HISTORY_UNVERIFIED");
    let verified = verify_sealed_checkpoint(root, proof).map_err(|_| missing())?;
    if verified.get("paused_continuity_digest").is_none() {
        return Err(missing());
    }
    if verified.get("paused_observer_digest") != observer.map(|pin| Json::str(pin.hex())).as_ref() {
        return Err(invalid("RESUME_OBSERVER_CONTRACT_CHANGED"));
    }
    Ok(())
}

// A slow first admission can overlap a real coalesced Worker publication.
// The newer image is never a grant. It must still contain the unreceipted
// proposal, even if later inputs have already been processed.
fn pending_window(pending: &Json, new_inputs: u64) -> Result<bool> {
    let Some(entries) = pending.as_object() else {
        return Ok(false);
    };
    if entries.is_empty() || entries.len() as u64 > new_inputs {
        return Ok(false);
    }
    for (key, value) in entries {
        let Some(value) = value.as_str() else {
            return Ok(false);
        };
        for raw in [key.as_str(), value] {
            let digest = Digest::parse_hex(raw)?;
            if digest == Digest::ZERO || digest.hex() != raw {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn first_checkpoint_matches(
    m: &Manager,
    session: &Session,
    proposal: &DecisionProposal,
    anchor: &Json,
) -> Result<bool> {
    let mismatch = || invalid("SHARED_PAPER_CANDIDATE_CHECKPOINT_MISMATCH");
    let name = proposal.strategy_instance.as_str();
    let root = m.worker_state_root(name).ok_or_else(mismatch)?;
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let (state, _private) = crate::worker_checkpoint::read(&path, name);
    let state = state.ok_or_else(mismatch)?;
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    overlap::check_current(m, name, &state, &_private)?;
    resume::check_callback(m, name, &_private)?;
    let generation = state.uint_field::<u64>("checkpoint_generation")?;
    let verified = anchor.uint_field::<u64>("checkpoint_generation")?;
    if generation == verified {
        if state.str_field("checkpoint_digest")? != anchor.str_field("payload_seal")? {
            return Err(mismatch());
        }
        return Ok(true);
    }
    let resume = object(&state, "resume")?;
    let cursor = resume.uint_field::<u64>("input_cursor")?;
    let pending = object(resume, "pending_decisions")?;
    // No receipt can have been delivered for this first proposal yet.
    // Recompute the original drained receipt identity with the current
    // last decision key. An unchanged digest field alone is insufficient.
    let receipts = Json::object()
        .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
        .set(
            "last_decision_key",
            resume
                .get("last_decision_key")
                .ok_or_else(mismatch)?
                .clone(),
        )
        .set(
            "accepted_cursor",
            object(&state, "accepted_cursor")?.clone(),
        )
        .set("receipts", Json::array(Vec::new()));
    let start = anchor.uint_field::<u64>("input_cursor")?;
    let identity = Json::object()
        .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
        .set("pending_decisions", pending.clone());
    if generation < verified
        || cursor <= start
        || cursor > history_head(session).ok_or_else(mismatch)?
        || !pending_window(pending, cursor - start)?
        || resume.str_field("receipt_digest")? != Digest::of_json(&receipts).hex()
        || field(&state, "strategy_instance") != Some(name)
        || state.get("manifest_digest") != anchor.get("manifest_digest")
        || state.get("accepted_cursor") != anchor.get("accepted_cursor")
        || resume.bool_field("clean_close")?
        || field(resume, "paper_recovery_policy") != Some("DETERMINISTIC_COMPONENTS")
        || [
            "scope",
            "service_epoch",
            "owner_session",
            "auth_generation",
            "program_digest",
            "accepted_cursor",
            "receipt_digest",
        ]
        .iter()
        .any(|key| resume.get(key) != anchor.get(key))
        || resume.str_field("pending_digest")? != Digest::of_json(&identity).hex()
    {
        return Err(mismatch());
    }
    let key = proposal.decision_key.as_string();
    let payload = proposal.payload_digest().hex();
    Ok(field(pending, &key) == Some(payload.as_str()))
}

#[path = "paper_deferred.rs"]
mod deferred;
pub(super) use deferred::check as deferred_checkpoint;

pub(super) fn binding(rt: &Runtime, target: &StrategyId, pending: Option<&Json>) -> Result<Json> {
    let unavailable = || invalid("SHARED_PAPER_LANE_UNAVAILABLE");
    let m = rt.lifecycle.as_ref().ok_or_else(unavailable)?;
    let entries = object(&m.store, "entries")?
        .as_object()
        .ok_or_else(unavailable)?;
    if rt.worker_by_strategy.keys().any(|id| id != target) {
        return Err(unavailable());
    }
    if !pause::ordinary(rt)
        || m.allowed.len() < 2
        || !m.allowed.contains(target.as_str())
        || !entries.keys().eq(m.allowed.iter())
        || rt.config.allocations.len() != entries.len()
        || rt
            .stopped_strategies
            .iter()
            .any(|id| !m.allowed.contains(id.as_str()))
    {
        return Err(invalid("SHARED_PAPER_OWNER_SET_MISMATCH"));
    }
    if let Some(expected) = pending {
        let book = object(m.row(target.as_str()).ok_or_else(unavailable)?, "order_timeline")?;
        let epoch_key = if book.get("resume_epoch").is_some() { "resume_epoch" } else { "epoch" };
        if book.uint_field::<u64>(epoch_key)? != rt.restore.epoch
            || &pending_order(
                rt,
                target,
                field(expected, "schema") == Some(crate::recovery::paper_settlement::BATCH),
            )? != expected
        {
            return Err(invalid("SHARED_PAPER_PENDING_ORDER_CHANGED"));
        }
    }
    if rt.core().has_unresolved_settlement()
        || rt.core().external_order_obligations().len() != 0
        || rt.core().orders().any(|(_, order)| {
            !m.allowed.contains(order.strategy.as_str())
                || (pending.is_none() && rt.core().order_obligation_open(order))
        })
    {
        return Err(invalid("SHARED_PAPER_OPEN_OBLIGATION"));
    }
    let mut owners = Json::object();
    for (name, asset, amount) in &rt.config.allocations {
        let id = StrategyId::new(name)?;
        let row = m.row(name).ok_or_else(unavailable)?;
        if owners.get(name).is_some()
            || asset != &rt.config.quote
            || *amount <= Cash::ZERO
            || field(row, "strategy_id") != Some(name)
            || row.bool_field("exclusive_install_ledger") != Ok(true)
            || rt.core().settlement_blocked(&id)
        {
            return Err(invalid("SHARED_PAPER_ALLOCATION_OR_LEDGER_MISMATCH"));
        }
        let mut owner = Json::object().set("quote", Json::str(amount.to_string()));
        if &id != target {
            let stop = latest_scoped_stop(rt, &id)
                .ok_or_else(|| invalid("SHARED_PAPER_SIBLING_STOP_MISSING"))?;
            let ack = object(object(&m.store, "stop_receipts")?, &stop)?;
            if !rt.stopped_strategies.contains(&id)
                || m.children.contains_key(name)
                || m.ready.contains_key(name)
                || m.tickets.contains_key(name)
                || m.recoveries.contains_key(&id)
                || m.offline.contains_key(&id)
            {
                return Err(invalid("SHARED_PAPER_SIBLING_STILL_ATTACHED"));
            }
            let retained = rt
                .final_stops
                .get(&id)
                .map(|state| final_stop_states_json(state, state.clean));
            if field(row, "stage") != Some("STOPPED")
                || row.bool_field("clean_completion") != Ok(true)
                || !sibling_completed(
                    name,
                    &stop,
                    object(row, "final_stop_states")?,
                    retained.as_ref(),
                )
            {
                return Err(invalid("SHARED_PAPER_SIBLING_COMPLETION_MISMATCH"));
            }
            if field(ack, "strategy") != Some(name)
                || object(ack, "reply")?.bool_field("durable_ack") != Ok(true)
                || !rt.scoped_stops.commands.get(&stop).is_some_and(|r| {
                    r.strategy_tag == *name
                        && r.risk_domain == rt.risk_domain
                        && Some(r.reason.as_str()) == field(ack, "reason")
                })
            {
                return Err(invalid("SHARED_PAPER_SIBLING_REVOCATION_MISMATCH"));
            }
            let scope = worker_recovery_scope(
                rt,
                &id,
                Digest::parse_hex(row.str_field("manifest_digest")?)?,
                Some(Digest::parse_hex(row.str_field("program_digest")?)?),
            );
            verify_sibling_files(m, name, &stop, &scope)?;
            owner = owner
                .set("stop_command_id", Json::str(stop))
                .set("installation_digest", Json::str(Digest::of_json(row).hex()));
        }
        owners = owners.set(name, owner);
    }
    Ok(owners)
}

pub(super) fn verify_binding(rt: &Runtime, id: &StrategyId, record: &Json) -> Result<()> {
    let inflight = matches!(field(record, "schema"), Some(PENDING | BATCH));
    if inflight
        && (field(record, "schema") == Some(BATCH))
            != (field(object(record, "pending_order")?, "schema")
                == Some(crate::recovery::paper_settlement::BATCH))
    {
        return Err(invalid("SHARED_PAPER_PENDING_SCHEMA_MISMATCH"));
    }
    if inflight != record.get("pending_order").is_some() {
        return Err(invalid("SHARED_PAPER_PENDING_SCHEMA_MISMATCH"));
    }
    if inflight && record.get("seal").is_some() {
        verify_origins(
            rt,
            id,
            object(record, "pending_order")?,
            record.uint_field("accepted_cursor")?,
            Some(record),
        )?;
    }
    if matches!(field(record, "schema"), Some(PAUSE | PENDING | BATCH)) {
        // The original owner must still report PAUSED at the exact sealed
        // prefix. A changed prefix or any replacement requires settlement.
        let at_seal = record.uint_field::<u64>("service_epoch") == Ok(rt.restore.epoch)
            && record.uint_field::<u64>("durable_prefix") == Ok(rt.core().seq())
            && rt
                .core()
                .last_event_id()
                .is_some_and(|d| record.str_field("durable_digest") == Ok(d.hex().as_str()));
        let pending = if record.get("seal").is_none() || at_seal {
            record.get("pending_order")
        } else {
            None
        };
        if record.get("shared_lane") != Some(&binding(rt, id, pending)?) {
            return Err(invalid("SHARED_PAPER_BINDING_CHANGED"));
        }
    } else if record.get("shared_lane").is_some() {
        return Err(invalid("SHARED_PAPER_SCHEMA_REQUIRED"));
    }
    Ok(())
}

pub(super) fn gateway_reference<'a>(
    pause: &Json,
    req: &'a Json,
    worker: &str,
) -> Result<Option<&'a str>> {
    match (
        field(pause, "schema"),
        field(req, "schema"),
        req.get("gateway_approval_ref"),
    ) {
        (Some("myrmeon-paper-pause/1"), Some("myrmeon-paper-resume/1"), None) => Ok(None),
        (Some(PAUSE), Some(RESUME), Some(Json::Str(reference)))
        | (Some(PENDING), Some(SETTLED), Some(Json::Str(reference)))
        | (Some(BATCH), Some(BATCH_SETTLED), Some(Json::Str(reference)))
            if !reference.trim().is_empty() && reference != worker && !worker.trim().is_empty() =>
        {
            Ok(Some(reference))
        }
        _ => Err(invalid("RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED")),
    }
}

// Both approvals are resolved from the same snapshot, but have distinct
// purposes and one-use references. The deadline belongs to the Worker.
pub(super) fn gateway_approval(
    m: &Manager,
    doc: &Json,
    reference: &str,
    worker: &Json,
) -> Result<Digest> {
    let gateway = m.approved_from(doc, reference, "gateway", "resume_shared_paper_strategy")?;
    if [
        "digest",
        "risk_domain",
        "lane_scope",
        "deadline_authorization",
        "expires_at_ns",
    ]
    .iter()
    .any(|key| gateway.get(key).is_none() || gateway.get(key) != worker.get(key))
    {
        return Err(invalid("RESUME_GATEWAY_APPROVAL_MISMATCH"));
    }
    Ok(Digest::of_json(&gateway))
}

pub(super) fn release(
    rt: &Runtime,
    worker_sid: u64,
    original: &Json,
    pause: &Json,
    attempt: &Json,
) -> Result<Option<gateway::SharedPaperRelease>> {
    if !matches!(field(pause, "schema"), Some(PAUSE | PENDING | BATCH)) {
        return Ok(None);
    }
    let lanes = object(pause, "shared_lane")?
        .as_object()
        .ok_or_else(|| invalid("SHARED_PAPER_LANE_MISSING"))?;
    let manager = rt
        .lifecycle
        .as_ref()
        .ok_or_else(|| invalid("RESUME_OWNER_MISSING"))?;
    let target = pause.str_field("strategy_id")?;
    let changed = || invalid("SHARED_PAPER_STOP_ANCHOR_CHANGED");
    let mut stops = BTreeMap::new();
    let mut anchors = BTreeMap::new();
    for (tag, owner) in lanes {
        let (root, expected) = if tag == target {
            // The candidate has its own resume-<epoch> directory. Pin the
            // original installation even after the registry switches roots.
            (
                cycle::source_root(manager, original, pause)?,
                pause.str_field("proof_digest")?,
            )
        } else {
            stops.insert(tag.clone(), owner.str_field("stop_command_id")?.to_owned());
            let row = manager.row(tag).ok_or_else(changed)?;
            if owner.str_field("installation_digest")? != Digest::of_json(row).hex() {
                return Err(changed());
            }
            (
                manager.worker_state_root(tag).ok_or_else(changed)?,
                row.str_field("final_stop_proof_digest")?,
            )
        };
        let proof = load_final_stop_proof(&root)?.ok_or_else(changed)?;
        if proof.str_field("seal")? != expected || proof.str_field("strategy")? != tag {
            return Err(changed());
        }
        let anchor = gateway::PaperStopAnchor::new(
            final_proof_file(&root),
            root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE),
            &proof,
        )?;
        anchors.insert(tag.clone(), anchor);
    }
    let reader_sid = object(attempt, "head")?.uint_field::<u64>("reader_session")?;
    let worker = rt.sessions.get(&worker_sid)
        .filter(|s| s.role == PeerRole::Worker && s.strategy.as_ref().map(|v| v.as_str()) == Some(target))
        .ok_or_else(|| invalid("RESUME_SESSION_OR_AUTHORITY_CHANGED"))?;
    let reader = rt.sessions.get(&reader_sid)
        .filter(|s| s.role == PeerRole::Reader)
        .ok_or_else(|| invalid("RESUME_SESSION_OR_AUTHORITY_CHANGED"))?;
    // Re-check the same deployment and immediate predecessor verified by
    // cycle::authority, including the distinct shared Gateway authorization.
    let prior_worker = Digest::parse_hex(original.str_field("approval_content_digest")?)?;
    let (deployment, predecessor) = match pause.get("previous_resume") {
        Some(previous) => (
            Digest::parse_hex(previous.str_field("deployment_digest")?)?,
            Some([
                prior_worker,
                Digest::parse_hex(previous.str_field("gateway_approval_digest")?)?,
            ]),
        ),
        None => (prior_worker, None),
    };
    Ok(Some(gateway::SharedPaperRelease {
        first_sessions: [worker.reader_closed.clone(), reader.reader_closed.clone()],
        approval: Digest::parse_hex(attempt.str_field("gateway_approval_digest")?)?,
        sibling_stops: stops,
        review: std::sync::Arc::new(gateway::PaperReview::Files {
            anchors,
            approvals: manager.config.str_field("approvals_file")?.into(),
            stop: rt.config.stop_file.clone(),
            deployment,
            predecessor,
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_pending_cycle_checks_the_sealed_writer_after_new_worker_activation() {
        let mut id = Json::object();
        for key in ["strategy_id", "install_id", "manifest_digest", "program_digest", "validation_digest"] {
            id = id.set(key, Json::str(key));
        }
        let original = Json::object().set("epoch", Json::int(1)).set("after_sequence", Json::int(3));
        let active = |epoch, writer: &str, generation, prefix| {
            let request = id.clone()
                .set("service_epoch", Json::int(epoch))
                .set("writer_instance_id", Json::str(writer))
                .set("target_auth_generation", Json::int(generation));
            id.clone()
                .set("stage", Json::str("ACTIVE"))
                .set("generation", Json::int(generation))
                .set("order_timeline", original.clone()
                    .set("resume_epoch", Json::int(epoch)).set("resume_writer", Json::str(writer)))
                .set("resume_attempt", Json::object().set("request", request))
                .set("resume_verified", Json::object().set("prefix", Json::int(prefix)))
        };
        let first = id.clone().set("book", original.clone()).set("service_epoch", Json::int(1))
            .set("expected_auth_generation", Json::int(1));
        let worker3 = active(3, "writer-3", 2, 15);
        let old = order_origin(&worker3, Some(&first)).unwrap();
        assert!(old.admits(1, 8, 1, 9));
        assert!(!old.admits(2, 8, 1, 9));
        assert!(!order_origin(&worker3, None).unwrap().admits(1, 8, 1, 9));
        let previous = worker3.get("resume_attempt").unwrap().clone()
            .set("verified_prefix", Json::int(15));
        let second = id.clone().set("book", worker3.get("order_timeline").unwrap().clone())
            .set("service_epoch", Json::int(3))
            .set("previous_resume", previous)
            .set("expected_auth_generation", Json::int(2));
        let worker5 = active(5, "writer-5", 3, 30);
        let old = order_origin(&worker5, Some(&second)).unwrap();
        assert!(old.admits(2, 18, 2, 18));
        assert!(!old.admits(3, 18, 2, 18));
        assert!(!old.admits(2, 17, 2, 18));
        assert!(!old.admits(2, 19, 2, 18));
        assert!(!order_origin(&worker5, None).unwrap().admits(2, 18, 2, 18));
        let changed = worker5.clone().set("install_id", Json::str("new"));
        assert!(order_origin(&changed, Some(&second)).is_err());
        for bad in [
            second.clone().set("expected_auth_generation", Json::int(1)),
            second.clone().set("service_epoch", Json::int(5)),
            second.set("previous_resume", Json::object()),
        ] {
            assert!(order_origin(&worker5, Some(&bad)).is_err());
        }
    }

    #[test]
    fn shared_paper_pending_count_follows_coalesced_worker_inputs() {
        let key = Digest::of(b"decision1").hex();
        let extra = Digest::of(b"decision2").hex();
        let one = Json::object().set(&key, Json::str(Digest::of(b"payload1").hex()));
        let two = one
            .clone()
            .set(&extra, Json::str(Digest::of(b"payload2").hex()));
        assert!(pending_window(&one, 1).unwrap());
        assert!(!pending_window(&two, 1).unwrap());
        assert!(pending_window(&two, 2).unwrap());
        assert!(!pending_window(&two.set(&extra, Json::str(Digest::ZERO.hex())), 2).unwrap());
    }

    #[test]
    fn shared_paper_rereads_sibling_proof_and_checkpoint_across_handoff() {
        use crate::worker_checkpoint::{PreparedCheckpoint, MANAGED_PRIVATE_STATE_FILE};
        use std::fs;

        let dir = std::env::temp_dir().join(format!(
            "myrmeon-shared-stop-{}-{}",
            std::process::id(),
            jsonutil::now_ns()
        ));
        fs::create_dir(&dir).unwrap();
        let mut m = Manager::paper_fixture();
        m.path = dir.join("paper-registry.json");
        let manifest = Digest::of(b"manifest-b");
        let program = Digest::of(b"program-b");
        let states = Json::object()
            .set("strategy", Json::str("b"))
            .set("command_id", Json::str("stop-b"))
            .set("stop_effective", Json::Bool(true))
            .set("durable_stop_ack", Json::Bool(true))
            .set("worker_final_completion", Json::Bool(true))
            .set("process_exit", Json::Bool(true))
            .set("clean_completion", Json::Bool(true))
            .set("cross_service_restore_allowed", Json::Bool(true))
            .set("input_cursor", Json::int(8))
            .set("accepted_cursor", Json::int(7));
        let row = Json::object()
            .set("strategy_id", Json::str("b"))
            .set("validation_digest", Json::str(hash("install-b")))
            .set("manifest_digest", Json::str(manifest.hex()))
            .set("program_digest", Json::str(program.hex()))
            .set("generation", Json::int(2));
        m.store = tagged(&m.store, "entries", "b", row);
        let root = m.worker_state_root("b").unwrap();
        fs::create_dir_all(&root).unwrap();
        let state = root.join(MANAGED_PRIVATE_STATE_FILE);
        let resume = Json::object()
            .set("scope", Json::str("scope-b"))
            .set("program_digest", Json::str(program.hex()))
            .set(
                "paper_recovery_policy",
                Json::str("DETERMINISTIC_COMPONENTS"),
            )
            .set("service_epoch", Json::int(1))
            .set("owner_session", Json::int(3))
            .set("auth_generation", Json::int(2))
            .set("input_cursor", Json::int(8))
            .set("accepted_cursor", Json::int(7))
            .set("pending_decisions", Json::object())
            .set("pending_digest", Json::str(crate::worker::receipts::pending_digest(&BTreeMap::new()).hex()))
            .set("receipt_digest", Json::str(hash("receipt")))
            .set("clean_close", Json::Bool(true));
        let metadata = crate::recovery::StrategyPrivateState {
            strategy_instance: "b".into(),
            manifest_digest: Some(manifest),
            state_schema: "myrmeon-state/1".into(),
            state_digest: Digest::ZERO,
            warmup_samples: 4,
            accepted_cursor: 7,
            raw_state: Vec::new(),
        }
        .to_metadata_json()
        .set("resume", resume);
        let commit = |sample| {
            let raw = Json::object()
                .set("sample", Json::int(sample))
                .canonical_bytes();
            PreparedCheckpoint::new(metadata.clone(), raw)
                .encode_generation(4)
                .unwrap()
                .commit(&state)
                .unwrap()
                .ack
                .unwrap()
        };
        let ack = commit(1);
        let mut document = Json::object()
            .set("schema", Json::str("myrmeon-worker-final-stop-proof/1"))
            .set("states", states.clone());
        for key in [
            "strategy",
            "scope",
            "manifest_digest",
            "program_digest",
            "service_epoch",
            "owner_session",
            "auth_generation",
            "input_cursor",
            "accepted_cursor",
            "clean_close",
            "pending_digest",
            "receipt_digest",
            "checkpoint_generation",
        ] {
            document = document.set(key, ack.get(key).unwrap().clone());
        }
        for key in [
            "file_name",
            "file_size",
            "file_digest",
            "payload_seal",
            "input_cursor",
            "accepted_cursor",
        ] {
            document = document.set(format!("checkpoint_{key}"), ack.get(key).unwrap().clone());
        }
        let seal = |time| {
            write_final_stop_proof(&root, document.clone().set("completed_ns", Json::int(time)))
                .unwrap()
        };
        let old = seal(1);
        let proof = seal(2);
        m.record_clean_stop("b", &proof, &states, None).unwrap();
        let check = || verify_sibling_files(&m, "b", "stop-b", "scope-b");
        let denied = |expected: &str| {
            assert!(
                matches!(check(), Err(EconError::InvalidInput(reason)) if reason == expected),
                "{expected}"
            );
        };
        check().unwrap();
        assert!(matches!(verify_pause_source(&root, &proof, None),
            Err(EconError::InvalidInput(reason)) if reason == "RESUME_PAUSED_INPUT_HISTORY_UNVERIFIED"));
        assert!(!root.join("resume-3").exists());
        assert!(verify_sibling_files(&m, "b", "another-stop", "scope-b").is_err());
        assert!(verify_sibling_files(&m, "b", "stop-b", "another-scope").is_err());

        let file = final_proof_file(&root);
        fs::remove_file(&file).unwrap();
        denied("SHARED_PAPER_SIBLING_PROOF_MISSING");
        jsonutil::save_durable(&file, &old).unwrap();
        assert_eq!(load_final_stop_proof(&root).unwrap(), Some(old));
        denied("SHARED_PAPER_SIBLING_PROOF_MISMATCH");
        jsonutil::save_durable(&file, &proof.clone().set("completed_ns", Json::int(3))).unwrap();
        denied("SHARED_PAPER_SIBLING_PROOF_MISMATCH");
        jsonutil::save_durable(&file, &proof).unwrap();
        check().unwrap();

        // Another valid commit with identical metadata and byte length
        // cannot replace the file between admission and release.
        let other = commit(2);
        assert_eq!(other.get("file_size"), ack.get("file_size"));
        assert_ne!(other.get("file_digest"), ack.get("file_digest"));
        verify_worker_checkpoint_file(&state, &other).unwrap();
        denied("SHARED_PAPER_SIBLING_CHECKPOINT_MISMATCH");
        fs::remove_file(&state).unwrap();
        denied("SHARED_PAPER_SIBLING_CHECKPOINT_MISMATCH");
        commit(1);
        check().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_paper_accepts_retained_clean_stop_but_never_pending_or_replaced() {
        let complete = Json::object()
            .set("strategy", Json::str("b"))
            .set("command_id", Json::str("stop-b"))
            .set("stop_effective", Json::Bool(true))
            .set("durable_stop_ack", Json::Bool(true))
            .set("worker_final_completion", Json::Bool(true))
            .set("process_exit", Json::Bool(true))
            .set("clean_completion", Json::Bool(true))
            .set("cross_service_restore_allowed", Json::Bool(true))
            .set("pid", Json::int(42));
        let check = |state: Option<&Json>| sibling_completed("b", "stop-b", &complete, state);
        assert!(check(Some(&complete.clone().set("age_ns", Json::int(800)))));
        assert!(check(None));
        for (key, value) in [
            ("clean_completion", Json::Bool(false)),
            ("process_exit", Json::Bool(false)),
            ("command_id", Json::str("later")),
            ("pid", Json::int(43)),
            ("durable_stop_ack", Json::Bool(false)),
            ("worker_final_completion", Json::Bool(false)),
        ] {
            assert!(!check(Some(&complete.clone().set(key, value))), "{key}");
        }
    }

    #[test]
    fn shared_paper_pause_never_implies_gateway_authority() {
        let pause = Json::object().set("schema", Json::str(PAUSE));
        let req = Json::object().set("schema", Json::str(RESUME));
        let legacy = Json::object().set("schema", Json::str("myrmeon-paper-pause/1"));
        let old = Json::object().set("schema", Json::str("myrmeon-paper-resume/1"));
        assert_eq!(gateway_reference(&legacy, &old, "worker").unwrap(), None);
        assert!(gateway_reference(&pause, &old, "worker").is_err());
        assert!(gateway_reference(&pause, &req, "worker").is_err());
        for value in [Json::Null, Json::str(" "), Json::str("worker")] {
            assert!(gateway_reference(
                &pause,
                &req.clone().set("gateway_approval_ref", value),
                "worker"
            )
            .is_err());
        }
        let current = req.set("gateway_approval_ref", Json::str("gateway"));
        let pending = pause.clone().set("schema", Json::str(PENDING));
        let settled = current.clone().set("schema", Json::str(SETTLED));
        let batch = pause.clone().set("schema", Json::str(BATCH));
        let batch_req = current.clone().set("schema", Json::str(BATCH_SETTLED));
        assert!(gateway_reference(&batch, &settled, "worker").is_err());
        assert!(gateway_reference(&pending, &batch_req, "worker").is_err());
        assert_eq!(
            gateway_reference(&batch, &batch_req, "worker").unwrap(),
            Some("gateway")
        );
        assert!(gateway_reference(&pending, &current, "worker").is_err());
        assert!(gateway_reference(&pause, &settled, "worker").is_err());
        assert!(gateway_reference(&legacy, &settled, "worker").is_err());
        assert!(gateway_reference(&pending, &settled, "gateway").is_err());
        assert_eq!(
            gateway_reference(&pending, &settled, "worker").unwrap(),
            Some("gateway")
        );
        assert!(gateway_reference(&legacy, &current, "worker").is_err());
        assert_eq!(
            gateway_reference(&pause, &current, "worker").unwrap(),
            Some("gateway")
        );
    }

    #[test]
    fn shared_paper_gateway_approval_matches_only_the_same_request_and_deadline() {
        let manager = Manager::paper_fixture();
        let worker = Json::object()
            .set("principal", Json::str("fixture"))
            .set("approved_by", Json::str("owner"))
            .set("mode", Json::str("PAPER"))
            .set(
                "expires_at_ns",
                Json::int(jsonutil::now_ns() + 60_000_000_000),
            )
            .set("digest", Json::str(Digest::of(b"request").hex()))
            .set("risk_domain", Json::str("test"))
            .set("lane_scope", Json::str("lane"))
            .set(
                "deadline_authorization",
                Json::object().set("auth_generation", Json::int(2)),
            )
            .set("approval_ref", Json::str("worker"))
            .set("scope", Json::str("resume"))
            .set("action", Json::str("resume_paused_strategy"));
        let gateway = worker
            .clone()
            .set("approval_ref", Json::str("gateway"))
            .set("scope", Json::str("gateway"))
            .set("action", Json::str("resume_shared_paper_strategy"));
        let verify = |grants| {
            gateway_approval(
                &manager,
                &Json::object().set("approvals", Json::array(grants)),
                "gateway",
                &worker,
            )
        };
        assert!(verify(vec![worker.clone()]).is_err());
        assert!(verify(vec![gateway.clone(), gateway.clone()]).is_err());
        assert_eq!(
            verify(vec![worker.clone(), gateway.clone()]).unwrap(),
            Digest::of_json(&gateway)
        );
        for (field, change) in [
            ("mode", Json::str("LIVE")),
            ("used", Json::Bool(true)),
            ("principal", Json::str("other")),
            ("approved_by", Json::str("self")),
            ("scope", Json::str("resume")),
            ("action", Json::str("resume_paused_strategy")),
            ("risk_domain", Json::str("other")),
            ("lane_scope", Json::str("other")),
            ("expires_at_ns", Json::int(i64::MAX)),
            ("expires_at_ns", Json::int(0)),
            ("digest", Json::str(Digest::ZERO.hex())),
            (
                "deadline_authorization",
                Json::object().set("auth_generation", Json::int(3)),
            ),
        ] {
            assert!(
                verify(vec![gateway.clone().set(field, change)]).is_err(),
                "{field}"
            );
        }
    }
}
