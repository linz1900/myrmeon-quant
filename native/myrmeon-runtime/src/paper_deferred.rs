//! Reconcile the live Worker's last publication with the verified prefix
//! and the bounded input history retained by this Service. Never call the
//! strategy, acknowledge a receipt or advance the watermark here.
use super::*;

fn mismatch() -> EconError {
    invalid("SHARED_PAPER_DEFERRED_CHECKPOINT_MISMATCH")
}

fn receipt_identity(key: &Json, accepted: u64) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
            .set("last_decision_key", key.clone())
            .set("accepted_cursor", Json::int(accepted as i64))
            .set("receipts", Json::array(Vec::new())),
    )
}

fn retained(history: &WorkerInputHistory, sid: u64, from: u64) -> Result<Vec<Arc<[u8]>>> {
    if history.session != sid
        || !history.require_durable
        || history.exhausted
        || history.durable_cursor != from
        || history.cursor.checked_sub(from) != Some(history.frames.len() as u64)
    {
        return Err(mismatch());
    }
    Ok(history.frames.iter().cloned().collect())
}

pub(in crate::service::lifecycle) fn check(
    rt: &Runtime,
    session: &Session,
    sid: u64,
    proposal: &DecisionProposal,
    opening: &Json,
    refused: &BTreeMap<Digest, Option<Digest>>,
    last_placement: Option<&str>,
) -> Result<()> {
    let manager = rt.lifecycle.as_ref().ok_or_else(mismatch)?;
    let id = &proposal.strategy_instance;
    let supervisor = durable_supervisor_for_session(rt, sid).ok_or_else(mismatch)?;
    // Apply the same terminal check on both sides of a checkpoint advance.
    if last_placement.is_some_and(|key| !proven_unsent(rt, id, key)) {
        return Err(mismatch());
    }
    let (verified, outstanding, history) = {
        let mut owner = supervisor.lock().map_err(|_| mismatch())?;
        owner.sync_suffix_fence();
        if owner.fence.is_some() || owner.identity.owner_session != sid {
            return Err(mismatch());
        }
        (
            owner.verified_facts.clone().ok_or_else(mismatch)?,
            owner
                .pending
                .as_ref()
                .map(|p| (p.generation, p.expected.clone())),
            owner.history.clone(),
        )
    };
    let root = manager
        .worker_state_root(id.as_str())
        .ok_or_else(mismatch)?;
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let (state, _private) = crate::worker_checkpoint::read(&path, id.as_str());
    let state = state.ok_or_else(mismatch)?;
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    overlap::check_current(manager, id.as_str(), &state, &_private)?;


    let from = verified.uint_field::<u64>("input_cursor")?;
    let frames = {
        let history = history.lock().map_err(|_| mismatch())?;
        retained(&history, sid, from)?
    };
    let resume = object(&state, "resume")?;
    let cursor = resume.uint_field::<u64>("input_cursor")?;
    resume::deferred_callback(manager, id, &_private, cursor, from, &frames, last_placement)?;
    let generation = state.uint_field::<u64>("checkpoint_generation")?;
    let floor = verified.uint_field::<u64>("checkpoint_generation")?;
    let start = opening.uint_field::<u64>("input_cursor")?;
    let accepted = state.uint_field::<u64>("accepted_cursor")?;
    let pending = object(resume, "pending_decisions")?;
    let identity = Json::object()
        .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
        .set("pending_decisions", pending.clone());
    if let Some((announced, expected)) = outstanding {
        if generation < announced
            || (generation == announced
                && state.get("checkpoint_digest") != expected.get("payload_seal"))
        {
            return Err(mismatch());
        }
    }
    if floor < opening.uint_field::<u64>("checkpoint_generation")?
        || generation < floor
        || (generation == floor && state.get("checkpoint_digest") != verified.get("payload_seal"))
        || from < start
        || cursor < from
        || cursor - from > frames.len() as u64
        || field(&state, "strategy_instance") != Some(id.as_str())
        || state.get("manifest_digest") != opening.get("manifest_digest")
        || state.get("accepted_cursor") != resume.get("accepted_cursor")
        || resume.bool_field("clean_close")?
        || field(resume, "paper_recovery_policy") != Some("DETERMINISTIC_COMPONENTS")
        || [
            "scope",
            "service_epoch",
            "owner_session",
            "auth_generation",
            "program_digest",
        ]
        .iter()
        .any(|key| resume.get(key) != opening.get(key))
        || resume.str_field("pending_digest")? != Digest::of_json(&identity).hex()
        || (pending != &Json::object() && !pending_window(pending, cursor - start)?)
    {
        return Err(mismatch());
    }

    // A coalesced save can precede an accepted hold or include its still
    // pending proposal. Project receipts at both the file and session heads.
    let mut at_file = verified.uint_field::<u64>("accepted_cursor")?;
    let mut last = Digest::parse_hex(verified.str_field("receipt_digest")?)?;
    let mut at_head = at_file;
    let mut waiting = pending.as_object().ok_or_else(mismatch)?.clone();
    for (offset, raw) in frames.iter().enumerate() {
        let frame = Json::parse(std::str::from_utf8(raw).map_err(|_| mismatch())?)?;
        let index = from + offset as u64 + 1;
        if frame.uint_field::<u64>("worker_input_cursor")? != index {
            return Err(mismatch());
        }
        if frame.str_field("type")? != protocol::DECISION_RECEIPT {
            continue;
        }
        let receipt = protocol::receipt_from(&frame)?;
        let key = &receipt.decision_key;
        if receipt.disposition != Disposition::Accepted {
            if index > cursor {
                if let Some(payload) = waiting.remove(key) {
                    let pin = Digest::of_json(&receipt.to_json());
                    if !refused.get(&pin).is_some_and(|saved| {
                        saved.is_some_and(|hash| payload == Json::str(hash.hex()))
                    }) {
                        return Err(mismatch());
                    }
                }
            }
            continue;
        }
        let record = rt.core().decision(key).ok_or_else(mismatch)?;
        let prior = record.original_proposal.as_ref().ok_or_else(mismatch)?;
        if record.receipt != receipt
            || prior.strategy_instance != *id
            || prior.auth_generation != proposal.auth_generation
            || prior.logical_run != proposal.logical_run
            || prior.decision_key.as_string() != *key
            || (!receipt.order_refs.is_empty() && !proven_unsent(rt, id, key))
            || receipt.accepted_cursor <= at_head
        {
            return Err(mismatch());
        }
        at_head = receipt.accepted_cursor;
        if index <= cursor {
            at_file = at_head;
            last = receipt_identity(&Json::str(key), at_file);
        } else if let Some(payload) = waiting.remove(key) {
            if payload != Json::str(record.payload_digest.hex()) {
                return Err(mismatch());
            }
        }
    }
    if let Some(payload) = waiting.remove(&proposal.decision_key.as_string()) {
        if payload != Json::str(proposal.payload_digest().hex()) {
            return Err(mismatch());
        }
    }
    if !waiting.is_empty()
        || accepted != at_file
        || last != receipt_identity(object(resume, "last_decision_key")?, accepted)
        || resume.str_field("receipt_digest")? != last.hex()
        || at_head <= opening.uint_field::<u64>("accepted_cursor")?
        || session.durable_accepted_cursor != Some(at_head)
        || at_head > rt.journal.durable_prefix()
    {
        return Err(mismatch());
    }
    #[cfg(test)]
    paper_recovery_cuts::deferred_observation(generation, floor, cursor, at_file, at_head);
    Ok(())
}

fn proven_unsent(rt: &Runtime, id: &StrategyId, key: &str) -> bool {
    let Some(record) = rt.core().decision(key) else {
        return false;
    };
    record.receipt.disposition == Disposition::Accepted
        && record.receipt.decision_key == key
        && record.receipt.accepted_cursor <= rt.journal.durable_prefix()
        && !record.receipt.order_refs.is_empty()
        && record.receipt.order_refs.iter().all(|approved| {
            rt.core()
                .order(&approved.logical_order_id)
                .is_some_and(|order| {
                    order.strategy == *id
                        && order.state == myrmeon_core::oms::OrderState::ProvenNotSent
                        && !order.writer_started
                        && !order.handed_off
                        && order.fills.is_empty()
                        && order.venue_order_id.is_none()
                        && !rt.core().order_obligation_open(order)
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_paper_deferred_suffix_must_cover_the_exact_owner_and_head() {
        let mut h = WorkerInputHistory::default();
        h.require_durable = true;
        h.session = 4;
        h.cursor = 7;
        h.durable_cursor = 7;
        h.record(4, br#"{"type":"MARKET_CUT"}"#).unwrap();
        assert_eq!(retained(&h, 4, 7).unwrap().len(), 1);
        assert!(retained(&h, 3, 7).is_err());
        assert!(retained(&h, 4, 6).is_err());
        h.exhausted = true;
        assert!(retained(&h, 4, 7).is_err());
        h.exhausted = false;
        h.frames.clear();
        assert!(retained(&h, 4, 7).is_err());
    }
}
