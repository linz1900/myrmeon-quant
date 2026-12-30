//! Compare a normal managed PAPER final checkpoint with the independently
//! sealed replay at the same pause cut. Only the disposable test owner can
//! pass engine bytes from one envelope to the other.
use super::*;

fn reference(lane: &Path, anchor: &Json) -> Result<(WorkerConfig, Json, Json, Vec<u8>, i64)> {
    let header = jsonutil::load(&lane.join("header.json"))?;
    validate_header(&header)?;
    let config = settings(lane, &header)?;
    let (sealed, ack, raw, time) = read_back(&config)?;
    require(
        sealed == header
            && header.str_field("operation")? == "ANCHOR"
            && header.str_field("batch_digest")? == Digest::of_json(anchor).hex()
            && header.get("through") == anchor.get("through")
            && header.get("after") == anchor.get("after")
            && header.get("history_generation") == anchor.get("history_generation")
            && header.get("stream_id") == anchor.get("stream_id")
            && header.str_field("owner_digest")?
                == Digest::of_json(anchor.get("owner").ok_or_else(invalid)?).hex()
            && header.int_field("input_cursor")? == 1
            && header.int_field("accepted_cursor")? == 17,
    )?;
    Ok((config, header, ack, raw, time))
}

pub(crate) fn book(lane: &Path, anchor: &Json) -> Result<Json> {
    let (config, header, _, _, observed) = reference(lane, anchor)?;
    let book = anchor
        .get("prior")
        .and_then(|v| v.get("book"))
        .ok_or_else(invalid)?;
    let view = book
        .get("account")
        .and_then(|v| v.get("view"))
        .ok_or_else(invalid)?;
    require(book.int_field("time_ns")? == observed)?;
    // Only construct the wire frame. The normal Worker receives each of
    // the original receipts over its socket and begins at accepted cursor 0.
    let mut prior = WorkerState::new("myrmeon-state/1");
    prior.accepted_cursor = header.uint_field("accepted_cursor")?;
    let framed = header.set("decision_input", book.clone());
    let input = decision::input(&config, &framed, &prior, 0)?;
    Ok(
        protocol::market_cut_with_events(&input.cut, Some(view.clone()), &input.events)
            .set("worker_input_cursor", Json::int(1)),
    )
}

pub(crate) fn import(
    lane: &Path,
    anchor: &Json,
    normal: &Path,
    ack: &Json,
    session: u64,
) -> Result<()> {
    let (config, header, expected, reference_bytes, observed) = reference(lane, anchor)?;
    let verified = worker_checkpoint::verify_committed_file(normal, ack)?;
    let (Some(envelope), PersistedStrategyState::Present(state)) =
        worker_checkpoint::read(normal, &config.strategy_id)
    else {
        return Err(invalid());
    };
    let resume = envelope.get("resume").ok_or_else(invalid)?;
    let book = anchor
        .get("prior")
        .and_then(|v| v.get("book"))
        .ok_or_else(invalid)?;
    let view = book
        .get("account")
        .and_then(|v| v.get("view"))
        .ok_or_else(invalid)?;
    let last_receipt = anchor
        .get("prior")
        .and_then(|v| v.get("receipts"))
        .and_then(Json::as_array)
        .and_then(|rows| rows.last())
        .ok_or_else(invalid)?;
    let pending = Json::object()
        .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
        .set("pending_decisions", Json::object());
    let receipt = Json::object()
        .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
        .set(
            "last_decision_key",
            last_receipt
                .get("decision_key")
                .ok_or_else(invalid)?
                .clone(),
        )
        .set("accepted_cursor", Json::int(17))
        .set("receipts", Json::array(vec![]));
    require(
        envelope.get("checkpoint_digest") == verified.get("payload_seal")
            && envelope.get("checkpoint_generation") == verified.get("checkpoint_generation")
            && resume.get("last_decision_key") == last_receipt.get("decision_key")
            && resume.str_field("receipt_digest")? == Digest::of_json(&receipt).hex()
            && resume.str_field("pending_digest")? == Digest::of_json(&pending).hex(),
    )?;
    let wallet = envelope.get("account").ok_or_else(invalid)?;
    require(
        [
            "cash_free",
            "base_free",
            "position",
            "projected_position",
            "economic_revision",
        ]
        .iter()
        .all(|k| wallet.get(k).is_some() && wallet.get(k) == view.get(k)),
    )?;
    require(
        resume.bool_field("clean_close")?
            && resume.str_field("paper_recovery_policy")? == "DETERMINISTIC_COMPONENTS"
            && resume.get("scope") == header.get("stream_id")
            && resume.int_field("service_epoch")?
                == header
                    .get("through")
                    .ok_or_else(invalid)?
                    .int_field("epoch")?
            && resume.uint_field::<u64>("owner_session")? == session
            && resume.int_field("auth_generation")? == view.int_field("auth_generation")?
            && resume.str_field("program_digest")? == config.program.digest().hex()
            && resume.get("pending_decisions") == Some(&Json::object())
            && resume.get("input_cursor") == header.get("input_cursor")
            && resume.get("accepted_cursor") == header.get("accepted_cursor")
            && state.manifest_digest == Some(config.manifest.digest())
            && state.warmup_samples == 1
            && state.accepted_cursor == 17
            && state.state_digest.hex() == verified.str_field("state_digest")?
            && state.raw_state == reference_bytes,
    )?;
    // Pin the actual captured bytes to this authenticated economic boundary.
    // Leave the original normal checkpoint, including quality and dedup state,
    // intact. The separate fixture checkpoint cannot resume ordinary delivery.
    let prepared = PreparedCheckpoint::new(metadata(&config, &header, observed)?, state.raw_state);
    let committed = prepared.encode_generation(1)?.commit(&config.state_path)?;
    let actual = committed.ack.ok_or_else(invalid)?;
    require(actual.get("file_digest") == expected.get("file_digest"))?;
    worker_checkpoint::verify_committed_file(&config.state_path, &actual)?;
    Ok(())
}

/// Use the previously verified offline comparison as the oracle for the
/// market input and proposal. Never send this frame to an execution owner.
pub(crate) fn fresh(lane: &Path, account: &Json, reference: &Json) -> Result<(Json, Json)> {
    let path = lane.join(MANAGED_PRIVATE_STATE_FILE);
    let (Some(envelope), PersistedStrategyState::Present(state)) =
        worker_checkpoint::read(&path, "A")
    else {
        return Err(invalid());
    };
    let header = envelope.get("paused_header").ok_or_else(invalid)?;
    validate_header(header)?;
    let config = settings(lane, header)?;
    let decision = envelope.get("decision").ok_or_else(invalid)?;
    let book = header.get("decision_input").ok_or_else(invalid)?;
    require(
        header.str_field("operation")? == "DECIDE"
            && header.str_field("stream_id")? == reference.str_field("stream_id")?
            && header.get("history_generation") == reference.get("history_generation")
            && header.get("through") == reference.get("through")
            && book.get("account") == Some(account)
            && book.str_field("bid")? == "100"
            && book.str_field("ask")? == "101"
            && book.int_field("sequence")? == 2
            && decision.str_field("engine_digest")? == state.state_digest.hex()
            && state.manifest_digest == Some(config.manifest.digest())
            && state.accepted_cursor == 17
            && state.warmup_samples == 2,
    )?;
    let mut prior = WorkerState::new("myrmeon-state/1");
    prior.samples = 1;
    prior.last_apply_sequence = 1;
    prior.last_source_generation = 1;
    prior.accepted_cursor = 17;
    let input = decision::input(
        &config,
        header,
        &prior,
        account.int_field("prefix_time_ns")?,
    )?;
    let frame =
        protocol::market_cut_with_events(&input.cut, account.get("view").cloned(), &input.events)
            .set("worker_input_cursor", Json::int(2));
    Ok((frame, decision.clone()))
}
