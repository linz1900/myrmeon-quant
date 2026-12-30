//! A private PAPER supervisor witnesses the held frame and process death.
//! It pins the request at the first stopped replacement and compares the
//! saved answer at the second. This receiver opens no Service connection,
//! constructs no strategy engine and never edits the executable checkpoint.
use super::{
    protocol, receipts, BTreeMap, DecisionProposal, DecisionReceipt, Digest, Disposition,
    EconError, Json, Mode, Path, Result,
};
use crate::{
    jsonutil::{array, object},
    service, worker_checkpoint,
};
use myrmeon_core::event::{DomainEvent, DomainEventType as Kind};
use myrmeon_core::json::MAX_DOCUMENT_BYTES;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;

fn failure(what: &'static str) -> EconError {
    EconError::Conflict { what }
}
fn require(ok: bool, what: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(failure(what))
    }
}

fn number(doc: &Json, field: &str) -> Result<u64> {
    doc.uint_field(field)
}

fn digest(doc: &Json, field: &str) -> Result<Digest> {
    let text = doc.str_field(field)?;
    let d = Digest::parse_hex(text)?;
    require(d != Digest::ZERO && d.hex() == text, "invalid digest")?;
    Ok(d)
}

fn decision(event: &DomainEvent, owner: &Json) -> Result<(DecisionReceipt, Digest)> {
    let body = &event.payload;
    let raw = object(body, "original_proposal")?;
    let proposal = DecisionProposal::from_json(raw)?;
    let key = &proposal.decision_key;
    let payload = proposal.payload_digest();
    let stored = object(body, "receipt")?;
    let receipt = DecisionReceipt::from_json(stored)?;
    require(
        proposal.to_json() == *raw
            && proposal.strategy_instance.as_str() == owner.str_field("strategy_id")?
            && proposal.strategy_instance == key.strategy_id
            && key.strategy_version == owner.str_field("strategy_version")?
            && proposal.logical_run == event.logical_run
            && proposal.trigger_key.logical_run == proposal.logical_run
            && proposal.trigger_key.mode == Mode::Paper
            && proposal.trigger_key.scope == proposal.cut_ref.scope
            && key.trigger_digest == proposal.trigger_key.digest()
            && proposal.auth_generation == event.auth_generation
            && key.as_string() == body.str_field("decision_key")?
            && body.str_field("payload_digest")? == payload.hex()
            && receipt.to_json() == *stored
            && receipt.decision_key == key.as_string()
            && receipt.economic_revision == event.financial_revision
            && event.order_ref.is_none(),
        "decision identity mismatch",
    )?;
    Ok((receipt, payload))
}

// Bound this test owner to the observed one-order interruption. The economic
// transaction may finish after the rejection. Its last row identifies the
// epoch, not how much a strategy has consumed.
fn history(request: &Json, owner: &Json, verified: &Json) -> Result<Vec<DomainEvent>> {
    let rows = array(request, "events")?;
    require(rows.len() == 9, "incomplete held sale")?;
    let epoch = number(owner, "service_epoch")?;
    let prefix = number(verified, "prefix")?;
    let mut events = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let event = DomainEvent::from_json(row)?;
        require(
            event.to_json() == *row
                && event.payload_digest == Digest::of_json(&event.payload)
                && event.stream_epoch == epoch
                && prefix.checked_add(i as u64) == Some(event.sequence)
                && owner.str_field("stream_id")? == format!("domain:{}", event.domain_id.as_str())
                && row.get("logical_run") == rows[0].get("logical_run")
                && (i == 0
                    || (event.auth_generation == number(owner, "auth_generation")?
                        && row.get("strategy_instance") == owner.get("strategy_id"))),
            "unmatched journal row",
        )?;
        events.push(event);
    }
    require(
        events[0].event_type == Kind::RecoveryObserved
            && events[0].event_id == digest(verified, "event_id")?
            && events[1].event_type == Kind::DecisionAccepted
            && events[2].event_type == Kind::OrderInstalled,
        "unexpected confirmed boundary",
    )?;
    Ok(events)
}

struct Recovery {
    pending: BTreeMap<String, Digest>,
    original: DecisionReceipt,
    payload: Digest,
    delivered: DecisionReceipt,
    accepted_cursor: u64,
    resolution: Json,
}

impl Recovery {
    // A previously committed projection never re-enters this transition.
    fn resolve(self) -> Result<Json> {
        let mut pending = self.pending;
        let mut originals = BTreeMap::from([(
            self.original.decision_key.clone(),
            (self.payload, self.original),
        )]);
        receipts::resolve(
            &mut pending,
            &mut originals,
            true,
            self.accepted_cursor,
            &self.delivered,
        )?;
        require(
            originals.is_empty()
                && pending.is_empty()
                && self.resolution.str_field("pending_digest")?
                    == receipts::pending_digest(&pending).hex(),
            "unresolved private input",
        )?;
        Ok(self.resolution)
    }
}

fn inspect(request: &Json, pin: &str, bytes: Vec<u8>) -> Result<Recovery> {
    request.config_fields(
        "held PAPER rejection",
        &[
            "schema",
            "owner",
            "confirmed",
            "verified",
            "blocked",
            "held",
            "events",
            "checkpoint_sha256",
        ],
    )?;
    let owner = object(request, "owner")?;
    owner.config_fields(
        "interrupted owner",
        &[
            "strategy_id",
            "strategy_version",
            "install_id",
            "manifest_digest",
            "program_digest",
            "validation_digest",
            "worker_session",
            "auth_generation",
            "service_epoch",
            "stream_id",
            "checkpoint_digest",
        ],
    )?;
    let verified = object(request, "verified")?;
    let epoch = number(owner, "service_epoch")?;
    let generation = number(owner, "auth_generation")?;
    let id = owner.str_field("strategy_id")?;
    let session = number(owner, "worker_session")?;
    require(
        request.str_field("schema")? == "myrmeon-held-rejection/1"
            && pin == Digest::of_json(request).hex()
            && object(request, "confirmed")? == owner
            && !owner.str_field("install_id")?.is_empty()
            && !id.is_empty()
            && !owner.str_field("strategy_version")?.is_empty()
            && epoch > 0
            && generation > 0
            && session > 0
            && session == number(verified, "worker_session")?
            && Digest::of(&bytes) == digest(request, "checkpoint_sha256")?,
        "interrupted owner not confirmed",
    )?;
    digest(owner, "validation_digest")?;
    let (state, _private) = worker_checkpoint::decode(bytes, id)?;
    let state = state.ok_or_else(|| failure("missing checkpoint seal"))?;
    require(
        digest(&state, "checkpoint_digest")? == digest(owner, "checkpoint_digest")?,
        "wrong checkpoint",
    )?;
    let resume = object(&state, "resume")?;
    let events = history(request, owner, verified)?;
    let scope = receipts::scope(
        events[0].domain_id.as_str(),
        events[0].logical_run.as_str(),
        id,
        digest(owner, "manifest_digest")?,
        Some(digest(owner, "program_digest")?),
    );
    let key =
        service::match_receipt_checkpoint(&state, owner, verified, &scope, epoch, generation)?;
    let (accepted, _) = decision(&events[1], owner)?;
    let [order] = accepted.order_refs.as_slice() else {
        return Err(failure("expected one accepted order"));
    };
    let writes: Vec<_> = events[2..]
        .iter()
        .filter(|e| e.event_type != Kind::DecisionRejected)
        .collect();
    require(
        writes.iter().map(|e| e.event_type).eq([
            Kind::OrderInstalled,
            Kind::TransportInstalled,
            Kind::TransportInstalled,
            Kind::OrderAcknowledged,
            Kind::FillApplied,
            Kind::OrderTerminal,
        ]) && writes
            .iter()
            .all(|e| e.order_ref == Some(order.logical_order_id))
            && accepted.accepted_cursor == events[2].sequence,
        "order history mismatch",
    )?;
    let rejection = events[3..]
        .iter()
        .find(|e| e.event_type == Kind::DecisionRejected)
        .ok_or_else(|| failure("missing rejection"))?;
    let (original, payload) = decision(rejection, owner)?;
    let code = "TARGET_POSITION_CHANGED";
    require(
        original.decision_key == key
            && original.disposition == (Disposition::Rejected { code: code.into() })
            && rejection.payload.str_field("code")? == code
            && original.accepted_cursor.checked_add(1) == Some(rejection.sequence)
            && original.economic_revision >= accepted.economic_revision,
        "wrong refusal",
    )?;
    let end = events.last().unwrap().to_json();
    let blocked =
        service::stopped_receipt_report(resume, verified, &end, &accepted, &original, payload)?;
    require(
        object(request, "blocked")? == &blocked,
        "stopped report mismatch",
    )?;
    let held = object(request, "held")?;
    let delivered = protocol::receipt_from(held)?;
    let cursor = number(held, "worker_input_cursor")?;
    let expected = protocol::receipt_message(&original)
        .set("worker_input_cursor", Json::int(cursor as i64))
        .set("owner_session", Json::int(session as i64));
    require(
        *held == expected
            && number(resume, "input_cursor")?.checked_add(1) == Some(cursor)
            && number(verified, "input_cursor")?.checked_add(4) == Some(cursor),
        "held frame mismatch",
    )?;
    let pending = BTreeMap::from([(
        key.to_string(),
        digest(object(resume, "pending_decisions")?, key)?,
    )]);
    let mut resolution = Json::object()
        .set("schema", Json::str("myrmeon-read-only-rejection/1"))
        .set("status", Json::str("RECONCILED_READ_ONLY"))
        .set("request_digest", Json::str(pin))
        .set("owner", owner.clone())
        .set("receipt", original.to_json())
        .set("original_delivery", Json::str("UNKNOWN"))
        .set("delivered_receipt_cursor", Json::int(cursor as i64))
        .set("resolution_count", Json::int(1))
        .set("send_authority", Json::Bool(false))
        .set("pending_decisions", Json::object())
        .set(
            "pending_digest",
            Json::str(receipts::pending_digest(&BTreeMap::new()).hex()),
        );
    for name in [
        "last_decision_key",
        "decision_key",
        "payload_digest",
        "code",
        "input_cursor",
        "accepted_cursor",
        "economic_cursor",
        "economic_event_id",
        "worker_economic_cursor",
    ] {
        resolution = resolution.set(name, object(&blocked, name)?.clone());
    }
    Ok(Recovery {
        pending,
        original,
        payload,
        delivered,
        accepted_cursor: accepted.accepted_cursor,
        resolution,
    })
}

fn io(_: std::io::Error) -> EconError {
    failure("unavailable private receipt directory or file")
}

fn guard(path: &Path) -> Result<(PathBuf, File)> {
    let root = PathBuf::from(
        std::env::var_os("MYRMEON_R1_TEST_ROOT").ok_or_else(|| failure("no test root"))?,
    );
    require(
        root.is_absolute() && path.is_absolute(),
        "absolute test paths required",
    )?;
    let root = root.canonicalize().map_err(io)?;
    let dir = path.canonicalize().map_err(io)?;
    require(
        root == std::env::temp_dir().canonicalize().map_err(io)?
            && dir.parent() == Some(&root)
            && dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("myrmeon-receipt-")),
        "unrecognized private receipt directory",
    )?;
    for name in [
        "owner.lock",
        "request.json",
        "checkpoint.json",
        "resolution.json",
    ] {
        let file = dir.join(name);
        require(
            fs::symlink_metadata(&file).map_err(io)?.is_file()
                && file.canonicalize().map_err(io)? == file,
            "expected regular fixture files",
        )?;
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .open(dir.join("owner.lock"))
        .map_err(io)?;
    lock.try_lock()
        .map_err(|_| failure("another receipt owner is active"))?;
    Ok((dir, lock))
}

fn read(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(io)?
        .take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(io)?;
    require(
        data.len() <= MAX_DOCUMENT_BYTES,
        "receipt evidence exceeds limit",
    )?;
    Ok(data)
}

// The parent kills the test process at the selected boundary. Never infer
// permission to continue from EOF or an unexpected byte on the fixture pipe.
fn barrier(marker: &[u8]) -> Result<()> {
    std::io::stdout().write_all(marker).map_err(io)?;
    std::io::stdout().flush().map_err(io)?;
    let mut signal = [0];
    std::io::stdin().read_exact(&mut signal).map_err(io)?;
    require(signal == *b"+", "no fixture release")
}

pub fn run(args: &[String]) -> Result<Json> {
    let [path, pin, options @ ..] = args else {
        return Err(failure("expected receipt directory and digest"));
    };
    let (cut, prior) = match options {
        [] => (None, None),
        [opt] if opt == "--hold-before-save" || opt == "--hold-after-sync" => {
            (Some(opt.as_str()), None)
        }
        [opt, value] if opt == "--expect-resolution" => (None, Some(value)),
        _ => return Err(failure("unknown receipt operation")),
    };
    let (dir, _lock) = guard(Path::new(path))?;
    let bytes = read(&dir.join("request.json"))?;
    require(
        Digest::of(&bytes).hex() == *pin,
        "wrong external request pin",
    )?;
    let request =
        Json::parse(std::str::from_utf8(&bytes).map_err(|_| failure("invalid request encoding"))?)?;
    let recovery = inspect(&request, pin, read(&dir.join("checkpoint.json"))?)?;
    let path = dir.join("resolution.json");
    let recorded = read(&path)?;
    if cut.is_none() {
        require(
            recorded == recovery.resolution.canonical_bytes()
                && prior.is_none_or(|p| Digest::of(&recorded).hex() == *p),
            "previous resolution missing or different",
        )?;
        return Ok(recovery.resolution);
    }
    require(recorded.is_empty(), "resolution already exists")?;
    let resolution = recovery.resolve()?;
    if cut == Some("--hold-before-save") {
        barrier(b"STAGED\n")?;
    }
    crate::jsonutil::save_durable(&path, &resolution)?;
    if cut == Some("--hold-after-sync") {
        barrier(b"SYNCED\n")?;
    }
    Ok(resolution)
}
