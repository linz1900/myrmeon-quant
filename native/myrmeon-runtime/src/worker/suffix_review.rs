//! Read-only process oracle for a single synthetic, unclean shared PAPER suffix.
//! No store opening, replay callbacks, registry changes, transport or promotion.
use super::*;
use crate::{
    jsonutil::{array, object},
    service::suffix_reader,
    worker_checkpoint,
};
use myrmeon_core::event::DomainEvent;
use std::fs;

#[path = "postsync_consume.rs"]
mod postsync_consume;

fn bad(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

fn require(ok: bool, what: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(bad(what))
    }
}

fn number(doc: &Json, key: &str) -> Result<u64> {
    doc.uint_field(key)
}

fn parse(bytes: &[u8]) -> Result<Json> {
    Json::parse(std::str::from_utf8(bytes).map_err(|_| bad("suffix encoding"))?)
}

// Bind every input to the digest retained by the capturing parent. Never
// discover a missing frame from a private checkpoint or a proposal marker.
fn files(pin: &str) -> Result<Vec<Vec<u8>>> {
    let names = [
        "live.json",
        "opening.json",
        "owner.json",
        "seg-00000000000000000005.mws",
        "suffix-meta.json",
        "witness.json",
    ];
    pinned_files(pin, &names)
}

fn pinned_files(pin: &str, names: &[&str]) -> Result<Vec<Vec<u8>>> {
    require(
        fs::read_dir(".")
            .map_err(|_| bad("suffix directory"))?
            .count()
            == names.len(),
        "suffix inventory",
    )?;
    let mut pins = Vec::new();
    let mut inputs = Vec::new();
    for name in names {
        let meta = fs::symlink_metadata(name).map_err(|_| bad("missing evidence"))?;
        require(
            meta.is_file() && meta.len() <= 512 * 1024,
            "invalid evidence file",
        )?;
        let raw = fs::read(name).map_err(|_| bad("suffix read"))?;
        pins.extend_from_slice(Digest::of(&raw).as_bytes());
        inputs.push(raw);
    }
    require(Digest::of(&pins).hex() == pin, "suffix pin")?;
    Ok(inputs)
}

fn checkpoint(bytes: &[u8], owner: &Json, scope: &str) -> Result<Json> {
    let id = owner.str_field("strategy_id")?;
    let (state, _) = worker_checkpoint::decode(bytes.to_vec(), id)?;
    let state = state.ok_or_else(|| bad("unsealed checkpoint"))?;
    let r = object(&state, "resume")?;
    let identity = Json::object()
        .set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
        .set(
            "last_decision_key",
            Json::str(r.str_field("last_decision_key")?),
        )
        .set(
            "accepted_cursor",
            Json::int(state.int_field("accepted_cursor")?),
        )
        .set("receipts", Json::array(vec![]));
    require(
        state.str_field("strategy_instance")? == id
            && state.get("manifest_digest") == owner.get("manifest_digest")
            && r.get("program_digest") == owner.get("program_digest")
            && r.get("owner_session") == owner.get("worker_session")
            && r.get("auth_generation") == owner.get("generation")
            && r.str_field("scope")? == scope
            && r.int_field("service_epoch")? == 3
            && r.str_field("paper_recovery_policy")? == "DETERMINISTIC_COMPONENTS"
            && !r.bool_field("clean_close")?
            && r.get("accepted_cursor") == state.get("accepted_cursor")
            && object(r, "pending_decisions")? == &Json::object()
            && r.str_field("pending_digest")? == receipts::pending_digest(&BTreeMap::new()).hex()
            && r.str_field("receipt_digest")? == Digest::of_json(&identity).hex(),
        "checkpoint identity",
    )?;
    Ok(state)
}

fn review(pin: &str) -> Result<Json> {
    let raw = files(pin)?;
    let source = parse(&raw[2])?;
    let owner = object(&source, "owner")?;
    let verified = object(owner, "resume_verified")?;
    let w = parse(&raw[5])?;
    let floor = object(&w, "verified")?;
    let rows = array(&source, "events")?;
    let kinds = [
        "RECOVERY_OBSERVED",
        "DECISION_ACCEPTED",
        "ORDER_INSTALLED",
        "TRANSPORT_INSTALLED",
        "RESERVATION_RELEASED",
    ];
    require(
        rows.len() == kinds.len()
            && owner.str_field("strategy_id")? == "example-paper"
            && owner.str_field("install_id")?.starts_with("paper-")
            && Digest::parse_hex(owner.str_field("validation_digest")?)? != Digest::ZERO
            && owner.get("worker_session") == verified.get("worker_session")
            && number(owner, "worker_session")? > 0
            && number(owner, "generation")? == 2,
        "owner identity",
    )?;
    let start = DomainEvent::from_json(&rows[0])?;
    for (i, row) in rows.iter().enumerate() {
        let e = DomainEvent::from_json(row)?;
        require(
            e.to_json() == *row
                && row.str_field("type")? == kinds[i]
                && e.payload_digest == Digest::of_json(&e.payload)
                && e.stream_epoch == 3
                && e.domain_id == start.domain_id
                && e.logical_run == start.logical_run
                && start.sequence.checked_add(i as u64) == Some(e.sequence)
                && (i == 0
                    || (e.auth_generation == 2
                        && row.get("strategy_instance") == owner.get("strategy_id"))),
            "journal linkage",
        )?;
    }
    let scope = receipts::scope(
        start.domain_id.as_str(),
        start.logical_run.as_str(),
        owner.str_field("strategy_id")?,
        Digest::parse_hex(owner.str_field("manifest_digest")?)?,
        Some(Digest::parse_hex(owner.str_field("program_digest")?)?),
    );
    let opening = checkpoint(&raw[1], owner, &scope)?;
    let live = checkpoint(&raw[0], owner, &scope)?;
    let resume = object(&live, "resume")?;
    let held = object(&w, "held")?;
    let pending = object(&w, "pending")?;
    let end = number(resume, "input_cursor")?;
    require(
        rows[0].get("event_id") == verified.get("event_id")
            && start.sequence == number(verified, "prefix")?
            && floor.str_field("file_digest")? == Digest::of(&raw[1]).hex()
            && floor.get("file_digest") == verified.get("file_digest")
            && floor.get("generation") == opening.get("checkpoint_generation")
            && floor.get("generation") == verified.get("checkpoint_generation")
            && floor.get("accepted_cursor") == opening.get("accepted_cursor")
            && floor.get("accepted_cursor") == verified.get("accepted_cursor")
            && floor.get("input_cursor") == verified.get("input_cursor")
            && floor.get("input_cursor") == object(&opening, "resume")?.get("input_cursor")
            && number(floor, "input_cursor")? == 4
            && opening.get("account") == verified.get("account")
            && held.get("owner_session") == owner.get("worker_session")
            && held.str_field("scope")? == scope
            && number(held, "input_cursor")? == 6
            && number(held, "checkpoint_generation")? > number(floor, "generation")?
            && number(&live, "checkpoint_generation")? > number(held, "checkpoint_generation")?
            && pending.get("checkpoint_generation") == live.get("checkpoint_generation")
            && !pending.bool_field("clean_close")?
            && number(pending, "input_cursor")? == end
            && w.get("checkpoint") == Some(&live),
        "owner watermark",
    )?;

    let decision = object(&rows[1], "payload")?;
    let accepted = DecisionReceipt::from_json(object(decision, "receipt")?)?;
    let [order] = accepted.order_refs.as_slice() else {
        return Err(bad("one original order required"));
    };
    let transport = object(&rows[3], "payload")?;
    let release = object(&rows[4], "payload")?;
    let revision = number(&rows[4], "financial_revision")?;
    require(
        accepted.disposition == Disposition::Accepted
            && order.mode == Mode::Paper
            && order.strategy_instance.as_str() == owner.str_field("strategy_id")?
            && order.auth_generation == 2
            && order.domain == start.domain_id
            && accepted.decision_key == decision.str_field("decision_key")?
            && accepted.to_json() == *object(decision, "receipt")?
            && decision.get("receipt") == w.get("initial_receipt")
            && decision.get("decision_key") == resume.get("last_decision_key")
            && accepted.accepted_cursor == number(&rows[2], "sequence")?
            && accepted.accepted_cursor == number(&live, "accepted_cursor")?
            && accepted.economic_revision == number(&rows[1], "financial_revision")?
            && rows[2..]
                .iter()
                .all(|row| row.get("order_ref") == Some(&Json::str(order.logical_order_id.hex())))
            && transport.str_field("kind")? == "PROVEN_NOT_SENT"
            && release.str_field("reason")? == "PROVEN_NOT_SENT"
            && transport.get("writer_id") == release.get("writer_id")
            && transport.get("writer_sequence") == release.get("writer_sequence")
            && rows[3].get("attempt_ref") == rows[4].get("attempt_ref")
            && w.get("release") == Some(&rows[4])
            && object(&opening, "account")?
                .clone()
                .set("economic_revision", Json::int(revision as i64))
                == *object(&live, "account")?,
        "unsent journal",
    )?;

    let suffix = object(&w, "suffix")?;
    let flushed = number(suffix, "flushed_cursor")?;
    let metadata = parse(&raw[4])?;
    require(
        suffix_reader::metadata()? == Some((flushed, flushed))
            && number(&metadata, "flushed_cursor")? == flushed
            && number(&metadata, "last_cursor")? == flushed
            && number(suffix, "segments")? == 1
            && number(suffix, "first_cursor")? == 5
            && number(suffix, "last_cursor")? == end
            && number(suffix, "disk_bytes")? == raw[3].len() as u64
            && suffix.get("fenced") == Some(&Json::Null),
        "suffix metadata",
    )?;
    require(
        flushed == end
            && number(suffix, "pending_frames")? == 0
            && number(suffix, "pending_bytes")? == 0,
        "SUFFIX_NOT_FULLY_DURABLE",
    )?;
    let segment = raw[3]
        .strip_suffix(b"\n")
        .ok_or_else(|| bad("partial suffix"))?;
    let mut frames = Vec::new();
    for (i, line) in segment.split(|b| *b == b'\n').enumerate() {
        let (cursor, bytes) = suffix_reader::frame(line)?;
        let frame = parse(&bytes)?;
        require(
            cursor == i as u64 + 5 && number(&frame, "worker_input_cursor")? == cursor,
            "frame order",
        )?;
        frames.push(frame);
    }
    let proposals = array(&w, "proposals")?;
    require(
        frames.len() as u64 + 4 == end
            && proposals.len() * 2 == frames.len()
            && proposals.len() > 1
            && proposals.first() == decision.get("original_proposal")
            && number(&live, "warmup_samples")? == end / 2,
        "suffix extent",
    )?;

    let mut keys = BTreeSet::new();
    let mut last = number(floor, "accepted_cursor")?;
    let mut prior = None;
    for (i, pair) in frames.chunks_exact(2).enumerate() {
        let market = &pair[0];
        let cut = MarketCut::from_json(object(market, "cut")?)?;
        let [event] = array(market, "events")?.as_slice() else {
            return Err(bad("market occurrence"));
        };
        let source = NormalizedMarketEvent::from_json(event)?;
        let p = DecisionProposal::from_json(&proposals[i])?;
        let key = p.decision_key.as_string();
        let rev = if i == 0 {
            start.financial_revision
        } else {
            revision
        };
        require(
            market.str_field("type")? == protocol::MARKET_CUT
                && cut.to_json() == *object(market, "cut")?
                && p.to_json() == proposals[i]
                && p.dependencies == [protocol::execution_price_ref(&cut, Product::Spot)]
                && p.cut_ref == cut.cut_ref
                && source.to_json() == *event
                && source.source_sequence == p.cut_ref.apply_sequence
                && source.native_occurrence_id == p.cut_ref.source_identity
                && source.source_generation == p.cut_ref.source_generation
                && source.source_generation == number(verified, "source_generation")?
                && prior.is_none_or(|old| Some(old) == p.cut_ref.apply_sequence.checked_sub(1))
                && p.logical_run == start.logical_run
                && p.trigger_key.logical_run == start.logical_run
                && p.trigger_key.mode == Mode::Paper
                && p.decision_key.trigger_digest == p.trigger_key.digest()
                && p.strategy_instance.as_str() == owner.str_field("strategy_id")?
                && p.decision_key.strategy_id == p.strategy_instance
                && p.decision_key.strategy_version == owner.str_field("strategy_version")?
                && p.auth_generation == 2
                && p.predecessor_revision == rev
                && p.decision_key.predecessor_revision == rev
                && number(object(market, "account")?, "economic_revision")? == rev
                && proposals[i].get("actions") == proposals[0].get("actions")
                && keys.insert(key.clone()),
            "proposal identity",
        )?;
        prior = Some(p.cut_ref.apply_sequence);
        let receipt = protocol::receipt_from(&pair[1])?;
        let expected = if i == 0 {
            accepted.clone()
        } else {
            DecisionReceipt {
                decision_key: key.clone(),
                disposition: Disposition::Rejected {
                    code: "RESUME_UNSENT_COMMIT_PENDING".into(),
                },
                accepted_cursor: number(&rows[4], "sequence")?,
                economic_revision: revision,
                order_refs: vec![],
            }
        };
        require(
            receipt.decision_key == key
                && pair[1]
                    == protocol::receipt_message(&receipt)
                        .set("worker_input_cursor", Json::int(6 + 2 * i as i64)),
            "receipt frame",
        )?;
        let mut requests = BTreeMap::from([(key.clone(), p.payload_digest())]);
        let mut originals = BTreeMap::from([(
            key,
            (
                Digest::parse_hex(proposals[i].str_field("payload_digest")?)?,
                expected,
            ),
        )]);
        receipts::resolve(&mut requests, &mut originals, true, last, &receipt)?;
        require(
            requests.is_empty() && originals.is_empty(),
            "unresolved receipt",
        )?;
        if receipt.disposition == Disposition::Accepted {
            require(i == 0 && receipt.accepted_cursor > last, "accepted cursor")?;
            last = receipt.accepted_cursor;
        }
    }
    require(last == accepted.accepted_cursor, "changed acceptance")?;
    Ok(Json::object()
        .set("status", Json::str("VERIFIED_READ_ONLY"))
        .set("pin", Json::str(pin))
        .set("accepted_cursor", Json::int(last as i64))
        .set("input_cursor", Json::int(end as i64))
        .set("rejected", Json::int(proposals.len() as i64 - 1))
        .set("send_authority", Json::Bool(false)))
}

#[test]
#[ignore = "requires a pinned disposable shared PAPER capture"]
fn paper_pending_suffix() {
    let pin = std::env::var("MYRMEON_TEST_SUFFIX_SHA256").expect("missing independent capture pin");
    match review(&pin) {
        Ok(proof) => println!("SUFFIX_PROOF {}", proof.canonical_string()),
        Err(error) => panic!("SUFFIX_REFUSED {error}"),
    }
}
