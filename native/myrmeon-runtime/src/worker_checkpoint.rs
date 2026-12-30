//! Bounded, versioned local private-state container. Not an IPC format.
//! Small snapshots retain the original JSON representation for existing consumers.
//! Large snapshots store the exact engine bytes, without a hex copy in the envelope.
//!
//! R9 task 02: a private-state file is only a recovery checkpoint once it has really been
//! committed. [`PreparedCheckpoint::encode_generation`] freezes one immutable candidate for
//! a monotonic generation, and [`EncodedCheckpoint::commit`] performs the fsync + atomic
//! rename + real read-back, then publishes an explicit versioned commit extension. The
//! Service verifies that extension against the actual local file through
//! [`verify_committed_file`] before any durable input watermark may advance.
use crate::{jsonutil, recovery::{self, StrategyPrivateState, PersistedStrategyState}};
use myrmeon_core::{component::FrozenJson, error::{EconError, Result}, ids::Digest,
    json::{Json, MAX_DOCUMENT_BYTES, MAX_PERSISTED_WORKER_STATE_BYTES}};
use std::{borrow::Cow, io::Read, path::Path};

const MAGIC: &[u8] = b"MYRMEON-WORKER-STATE/2\n";
const LEGACY_RAW_THRESHOLD: usize = 4 * 1024 * 1024;
const MAX_FILE_BYTES: usize = MAX_DOCUMENT_BYTES + MAX_PERSISTED_WORKER_STATE_BYTES + 64;

/// Explicit version of the commit extension consumed by the Service durable-input-watermark
/// verifier. A message without this exact schema is never a durable watermark.
pub(crate) const COMMITTED_SCHEMA: &str = "myrmeon-worker-checkpoint-committed/2";
/// The verified-facts document returned by [`verify_committed_file`].
pub(crate) const VERIFIED_SCHEMA: &str = "myrmeon-worker-checkpoint-verified/1";
/// Name of the managed Worker private-state file inside the Service-owned Worker directory.
/// The Service derives the absolute path from its trusted management root and only accepts
/// this basename in a commit extension; a Worker can never supply an arbitrary locator.
pub(crate) const MANAGED_PRIVATE_STATE_FILE: &str = "private-state.json";

fn invalid(message: &str) -> EconError { EconError::InvalidJson(message.into()) }
fn digest_hex(value: &Json, key: &str) -> Result<Digest> {
    Digest::parse_hex(value.str_field(key)?)
}

/// Recompute what a managed Worker will actually restore. A seal covers
/// the map and the claimed digest together, but does not prove they agree.
pub(crate) fn verified_pending(
    header: &Json,
) -> Result<std::collections::BTreeMap<String, Digest>> {
    let resume = header.get("resume").ok_or_else(|| invalid("missing managed resume metadata"))?;
    let accepted = header.uint_field::<u64>("accepted_cursor")?;
    if resume.uint_field::<u64>("accepted_cursor")? != accepted {
        return Err(invalid("managed checkpoint accepted cursor mismatch"));
    }
    let rows = resume.get("pending_decisions").and_then(Json::as_object)
        .ok_or_else(|| invalid("missing managed pending decisions"))?;
    let mut pending = std::collections::BTreeMap::new();
    for (key, raw) in rows {
        let value = raw.as_str().ok_or_else(|| invalid("invalid pending decision payload"))?;
        let digest = Digest::parse_hex(value)?;
        if key.trim().is_empty() || digest == Digest::ZERO || value != digest.hex() {
            return Err(invalid("invalid pending decision identity"));
        }
        pending.insert(key.clone(), digest);
    }
    if digest_hex(resume, "pending_digest")? != crate::worker::receipts::pending_digest(&pending)
        || digest_hex(resume, "receipt_digest")? == Digest::ZERO
    {
        return Err(invalid("managed decision evidence mismatch"));
    }
    Ok(pending)
}

enum CheckpointSource {
    Raw(Vec<u8>),
    Frozen(FrozenJson),
}

/// One immutable checkpoint candidate. It is cheap to create on the decision thread because a
/// component image is materialized only when the background writer selects it.
pub(crate) struct PreparedCheckpoint {
    metadata: Json,
    source: CheckpointSource,
}
impl PreparedCheckpoint {
    pub(crate) fn new(metadata: Json, raw: Vec<u8>) -> Self { Self { metadata, source: CheckpointSource::Raw(raw) } }
    pub(crate) fn from_frozen(metadata: Json, state: FrozenJson) -> Self {
        Self { metadata, source: CheckpointSource::Frozen(state) }
    }

    fn raw_bytes(&self) -> Cow<'_, [u8]> {
        match &self.source {
            CheckpointSource::Raw(raw) => Cow::Borrowed(raw.as_slice()),
            CheckpointSource::Frozen(state) => Cow::Owned(state.materialize().canonical_bytes()),
        }
    }

    fn encode_metadata(&self, metadata: Json) -> Result<(Vec<u8>, Digest)> {
        let raw = self.raw_bytes();
        if raw.len() > MAX_PERSISTED_WORKER_STATE_BYTES {
            return Err(EconError::LimitExceeded { rule: "persisted_worker_state_bytes",
                limit: MAX_PERSISTED_WORKER_STATE_BYTES.to_string(), observed: raw.len().to_string() });
        }
        // The engine produced these bytes at the same event boundary. Seal them here,
        // after coalescing; no large hex material is generated by the decision thread.
        let metadata = metadata.set("state_digest", Json::str(Digest::of(raw.as_ref()).hex()));
        if raw.len() <= LEGACY_RAW_THRESHOLD {
            let body = metadata.clone().set("state_bytes", Json::str(recovery::encode_hex(raw.as_ref())));
            let digest = Digest::of_json(&body);
            let bytes = body.set("checkpoint_digest", Json::str(digest.hex())).canonical_bytes();
            if bytes.len() <= MAX_DOCUMENT_BYTES { return Ok((bytes, digest)); }
        }
        let body = metadata.set("schema", Json::str("myrmeon-worker-private-state/2"))
            .set("raw_state_bytes", Json::int(raw.len() as i64));
        let digest = Digest::of_json(&body);
        let header = body.set("checkpoint_digest", Json::str(digest.hex())).canonical_bytes();
        if header.len() > MAX_DOCUMENT_BYTES { return Err(invalid("worker checkpoint metadata exceeds document limit")); }
        let mut bytes = Vec::with_capacity(MAGIC.len() + 8 + header.len() + raw.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(header.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(raw.as_ref());
        Ok((bytes, digest))
    }

    /// Freeze the immutable candidate for `generation`. The generation is part of the sealed
    /// metadata, so a concurrently overwritten file can never be mistaken for this candidate.
    pub(crate) fn encode_generation(&self, generation: u64) -> Result<EncodedCheckpoint> {
        let metadata = self.metadata.clone().set("checkpoint_generation", Json::int(generation as i64));
        let (bytes, seal) = self.encode_metadata(metadata.clone())?;
        Ok(EncodedCheckpoint { bytes, seal, metadata })
    }

    /// The engine produced these bytes at the event boundary. This is a *frozen candidate*:
    /// it is not durable until [`EncodedCheckpoint::commit`] has renamed and read it back.
    #[cfg(test)]
    fn encode(&self) -> Result<Vec<u8>> {
        self.encode_metadata(self.metadata.clone()).map(|(bytes, _)| bytes)
    }

    /// Legacy convenience used by tests and by non-watermark callers: encode generation 0,
    /// commit durably and return the same acknowledgement shape as before R9 task 02.
    pub(crate) fn save(&self, path: &Path) -> Result<Option<Json>> {
        self.encode_generation(0)?.commit(path).map(|committed| committed.ack)
    }
}

/// A frozen candidate for one immutably identified generation. Nothing here is durable yet.
pub(crate) struct EncodedCheckpoint {
    bytes: Vec<u8>,
    seal: Digest,
    metadata: Json,
}

/// The result of a real fsync + atomic rename + read-back of one candidate.
pub(crate) struct CommittedCheckpoint {
    /// The versioned `WORKER_CHECKPOINT_COMMITTED` extension. It is only produced from the
    /// exact bytes that were re-read from the committed destination.
    pub(crate) ack: Option<Json>,
    pub(crate) file_size: u64,
}

impl EncodedCheckpoint {
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    pub(crate) fn paused_digest(&self) -> Digest {
        Digest::of(&self.bytes)
    }

    /// Commit the candidate to `path`, then build the versioned acknowledgement from the real
    /// committed file (never from the in-memory candidate alone).
    pub(crate) fn commit(self, path: &Path) -> Result<CommittedCheckpoint> {
        jsonutil::save_bytes_durable(path, &self.bytes)?;
        let actual = std::fs::read(path).map_err(|error| {
            invalid(&format!("committed Worker checkpoint could not be re-read: {error}"))
        })?;
        if actual != self.bytes {
            return Err(invalid("committed Worker checkpoint read-back differs from the frozen candidate"));
        }
        let file_size = actual.len() as u64;
        let file_digest = Digest::of(&actual);
        let ack = self.build_ack(path, file_size, file_digest)?;
        Ok(CommittedCheckpoint { ack, file_size })
    }

    fn build_ack(&self, path: &Path, file_size: u64, file_digest: Digest) -> Result<Option<Json>> {
        let metadata = &self.metadata;
        let Some(resume) = metadata.get("resume") else { return Ok(None); };
        let Some(scope) = resume.get("scope").and_then(Json::as_str) else { return Ok(None); };
        let Some(manifest) = metadata.get("manifest_digest").and_then(Json::as_str) else { return Ok(None); };
        let Some(epoch) = resume.get("service_epoch").and_then(Json::as_i64) else { return Ok(None); };
        let Some(cursor) = resume.get("input_cursor").and_then(Json::as_i64) else { return Ok(None); };
        if epoch < 0 || cursor < 0 || resume.get("paper_recovery_policy").and_then(Json::as_str) == Some("UNMANAGED") {
            return Ok(None);
        }
        let optional = |key: &str| resume.get(key).cloned().unwrap_or(Json::Null);
        let optional_int = |key: &str| resume.get(key).and_then(Json::as_i64).map(Json::int).unwrap_or(Json::Null);
        let file_name = path.file_name()
            .ok_or_else(|| invalid("worker checkpoint path has no file name"))?
            .to_string_lossy().to_string();
        let ack = crate::protocol::message("WORKER_CHECKPOINT_COMMITTED")
            .set("schema", Json::str(COMMITTED_SCHEMA))
            .set("scope", Json::str(scope)).set("manifest_digest", Json::str(manifest))
            .set("strategy", metadata.get("strategy_instance").cloned().unwrap_or(Json::Null))
            .set("program_digest", optional("program_digest"))
            .set("service_epoch", Json::int(epoch)).set("input_cursor", Json::int(cursor))
            .set("accepted_cursor", metadata.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("owner_session", optional_int("owner_session"))
            .set("auth_generation", optional_int("auth_generation"))
            // R9 task 03: the Service needs to distinguish a final clean boundary checkpoint
            // from an ordinary coalesced commit. This is claimed by the Worker but only
            // becomes a proof after the Service re-reads the real committed file.
            .set("clean_close", resume.get("clean_close").cloned().unwrap_or(Json::Bool(false)))
            .set("checkpoint_generation", metadata.get("checkpoint_generation").cloned().unwrap_or(Json::int(0)))
            .set("pending_digest", optional("pending_digest"))
            .set("receipt_digest", optional("receipt_digest"))
            // Retain the R8 field name for existing consumers; the versioned durable
            // watermark additionally binds `payload_seal` + the real file identity.
            .set("checkpoint_digest", Json::str(self.seal.hex()))
            .set("payload_seal", Json::str(self.seal.hex()))
            .set("file_name", Json::str(file_name))
            .set("file_size", Json::int(file_size as i64))
            .set("file_digest", Json::str(file_digest.hex()));
        let ack = if let Some(facts) = resume.get("model_adoptions") {
            ack.set("model_adoptions_digest", Json::str(Digest::of_json(facts).hex()))
        } else { ack };
        Ok(Some(if let Some(candidates) = resume.get("model_candidates") {
            ack.set("model_candidates_digest", Json::str(Digest::of_json(candidates).hex()))
                .set("model_candidates", candidates.clone())
        } else { ack }))
    }
}

fn verify_seal(value: &Json) -> Result<()> {
    let mut body = value.as_object().ok_or_else(|| invalid("checkpoint must be an object"))?.clone();
    let declared = body.remove("checkpoint_digest").ok_or_else(|| invalid("checkpoint seal missing"))?;
    if declared.as_str() != Some(Digest::of_json(&Json::Object(body)).hex().as_str()) {
        return Err(invalid("worker checkpoint digest mismatch"));
    }
    Ok(())
}

fn decode_framed(bytes: &[u8]) -> Result<(Json, usize)> {
    let start = MAGIC.len() + 8;
    let len_bytes: [u8; 8] = bytes.get(MAGIC.len()..start)
        .ok_or_else(|| invalid("truncated worker checkpoint header length"))?.try_into()
        .map_err(|_| invalid("invalid worker checkpoint header length"))?;
    let len = usize::try_from(u64::from_le_bytes(len_bytes)).map_err(|_| invalid("checkpoint header length overflow"))?;
    if len > MAX_DOCUMENT_BYTES { return Err(invalid("worker checkpoint header too large")); }
    let end = start.checked_add(len).ok_or_else(|| invalid("checkpoint header overflow"))?;
    let header = bytes.get(start..end).ok_or_else(|| invalid("truncated worker checkpoint header"))?;
    let value = Json::parse(std::str::from_utf8(header).map_err(|_| invalid("checkpoint header is not UTF-8"))?)?;
    if value.str_field("schema")? != "myrmeon-worker-private-state/2" || value.get("state_bytes").is_some() {
        return Err(invalid("invalid framed Worker checkpoint schema"));
    }
    verify_seal(&value)?;
    Ok((value, end))
}

// Move raw bytes out of the disk buffer rather than decode a second hex string.
pub(crate) fn decode(mut bytes: Vec<u8>, strategy: &str) -> Result<(Option<Json>, StrategyPrivateState)> {
    if bytes.starts_with(MAGIC) {
        let (value, end) = decode_framed(&bytes)?;
        let raw_len: usize = value.uint_field("raw_state_bytes")?;
        if raw_len > MAX_PERSISTED_WORKER_STATE_BYTES || bytes.len() - end != raw_len {
            return Err(invalid("worker checkpoint raw length mismatch"));
        }
        bytes.drain(..end);
        let state = StrategyPrivateState::from_metadata_and_raw(&value, bytes)?;
        return Ok((Some(value), state));
    }
    let value = Json::parse(std::str::from_utf8(&bytes).map_err(|_| invalid("state file is not UTF-8"))?)?;
    if value.str_field("schema")? == "myrmeon-worker-private-state/1" {
        let sealed = value.get("checkpoint_digest").is_some();
        // A corrupted managed envelope may not fall back to a legacy/raw restore.
        if sealed || value.get("resume").is_some() { verify_seal(&value)?; }
        let state = StrategyPrivateState::from_envelope_json(&value)?;
        return Ok((sealed.then_some(value), state));
    }
    // Explicit legacy raw WorkerState only (unproven manifest, unchanged policy).
    if value.str_field("schema")? != "myrmeon-state/1" || value.get("checkpoint_digest").is_some() {
        return Err(invalid("unknown Worker checkpoint schema"));
    }
    Ok((None, StrategyPrivateState::from_worker_snapshot(&bytes, strategy)?))
}

/// Recheck the bytes last verified by the background reader. Only used for
/// the stopped PAPER handoff, before its successful checkpoint reply.
pub(crate) fn matches_verified_file(path: &Path, reply: &Json) -> Result<()> {
    let size = reply.uint_field::<usize>("file_size")?;
    if size == 0 || size > MAX_FILE_BYTES {
        return Err(invalid("invalid verified file size"));
    }
    let mut file = std::fs::File::open(path)
        .map_err(|_| invalid("verified file unavailable"))?
        .take(size as u64 + 1);
    let mut hash = myrmeon_core::sha256::Sha256::new();
    let mut chunk = [0u8; 16384];
    let mut total = 0;
    loop {
        let n = file.read(&mut chunk).map_err(|_| invalid("verified file unreadable"))?;
        if n == 0 { break; }
        hash.update(&chunk[..n]);
        total += n;
    }
    if total != size || Digest::from_bytes(hash.finalize()) != digest_hex(reply, "file_digest")? {
        return Err(invalid("verified file changed"));
    }
    Ok(())
}

pub(crate) fn read(path: &Path, strategy: &str) -> (Option<Json>, PersistedStrategyState) {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (None, PersistedStrategyState::Missing),
        Err(error) => return (None, PersistedStrategyState::Unreadable { reason: format!("cannot open private state: {error}") }),
    };
    let mut bytes = Vec::new();
    let result = file.take((MAX_FILE_BYTES + 1) as u64).read_to_end(&mut bytes)
        .map_err(|err| invalid(&format!("cannot read Worker checkpoint: {err}")))
        .and_then(|_| if bytes.len() > MAX_FILE_BYTES { Err(invalid("Worker checkpoint file too large")) } else { decode(bytes, strategy) });
    match result {
        Ok((envelope, state)) => (envelope, PersistedStrategyState::Present(state)),
        Err(error) => (None, PersistedStrategyState::Unreadable { reason: error.to_string() }),
    }
}

/// A paused account refresh cannot consume market inputs or change their health.
/// Derive this pin only from the sealed envelope. Older checkpoints without the
/// complete projection remain readable, but cannot prove this transition.
pub(crate) fn paused_continuity_digest(header: &Json) -> Option<Digest> {
    let dedup = header.get("dedup")?;
    let window = dedup.uint_field::<usize>("window").ok()?;
    dedup.uint_field::<u64>("duplicate_events").ok()?;
    dedup.uint_field::<u64>("stale_generation_events").ok()?;
    for source in dedup.get("last_by_source")?.as_object()?.values() {
        source.uint_field::<u64>("generation").ok()?;
        source.uint_field::<u64>("sequence").ok()?;
        source.str_field("occurrence").ok()?;
    }
    let recent = dedup.get("recent")?.as_array()?;
    if window == 0 || recent.len() > window { return None; }
    for pair in recent {
        let [Json::Str(_), Json::Str(_)] = pair.as_array()?.as_slice() else { return None; };
    }
    let cuts = header.get("source_cuts")?;
    for row in cuts.as_array()? {
        row.str_field("product").ok()?;
        myrmeon_core::event::MarketCut::from_json(row.get("cut")?).ok()?;
    }
    let quality = header.get("quality")?;
    if quality.str_field("schema").ok()? != "myrmeon-worker-gap-checkpoint/1"
        || quality.str_field("manifest").ok()? != header.str_field("manifest_digest").ok()? {
        return None;
    }
    let gaps = quality.get("gaps")?.as_array()?;
    let repairs = quality.get("repairs")?.as_object()?;
    for event in gaps.iter().chain(repairs.values()) {
        myrmeon_core::market::NormalizedMarketEvent::from_json(event).ok()?;
    }
    let samples = header.int_field("warmup_samples").ok()?;
    let schema = header.str_field("state_schema").ok()?;
    if samples < 0 || schema.is_empty() { return None; }
    // Hash large sections separately to avoid cloning the occurrence window,
    // books or quality history. Neither the engine bytes nor the account enter
    // this projection. Both have their own independent Service pins.
    Some(Digest::of_json(&Json::object()
        .set("schema", Json::str("myrmeon-worker-paused-continuity/1"))
        .set("dedup", Json::str(Digest::of_json(dedup).hex()))
        .set("source_cuts", Json::str(Digest::of_json(cuts).hex()))
        .set("quality", Json::str(Digest::of_json(quality).hex()))
        .set("warmup_samples", Json::int(samples))
        .set("state_schema", Json::str(schema))))
}

/// The Service's independent verification of a *real committed file* against the versioned
/// commit extension. The expected document is built from the Service's own trusted identity
/// (scope, generated locator, session, epoch) plus the Worker's claimed commit facts; the file
/// must frame, seal, identify and match all of them. Nothing here trusts a Worker-reported
/// digest without re-reading the bytes from the committed destination.
pub(crate) fn verify_committed_file(path: &Path, expected: &Json) -> Result<Json> {
    let expected_file_name = expected.str_field("file_name")?;
    let actual_file_name = path.file_name()
        .ok_or_else(|| invalid("checkpoint locator has no file name"))?
        .to_string_lossy().to_string();
    if actual_file_name != expected_file_name {
        return Err(invalid("worker checkpoint locator name mismatch"));
    }
    let file = std::fs::File::open(path)
        .map_err(|error| invalid(&format!("cannot open committed checkpoint: {error}")))?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64).read_to_end(&mut bytes)
        .map_err(|error| invalid(&format!("cannot read committed checkpoint: {error}")))?;
    if bytes.len() > MAX_FILE_BYTES { return Err(invalid("committed checkpoint file too large")); }
    let file_size = expected.int_field("file_size")?;
    if file_size < 0 || bytes.len() as i64 != file_size {
        return Err(invalid("worker checkpoint file size mismatch"));
    }
    let expected_digest = digest_hex(expected, "file_digest")?;
    if Digest::of(&bytes) != expected_digest {
        return Err(invalid("worker checkpoint file content digest mismatch"));
    }
    let expected_seal = digest_hex(expected, "payload_seal")?;
    // Read the same sealed state the Worker can restore. Neither a matching
    // file digest nor a seal proves the inner state and metadata are consistent.
    let (header, _) = decode(bytes, expected.str_field("strategy")?)?;
    let header = header.ok_or_else(|| invalid("durable watermark requires a sealed managed checkpoint"))?;
    if digest_hex(&header, "checkpoint_digest")? != expected_seal {
        return Err(invalid("worker checkpoint payload seal mismatch"));
    }
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if let Some(observer) = expected.get("paused_observer") {
        if header.get("paused_observer") != Some(observer) {
            return Err(invalid("paused PAPER observation mismatch"));
        }
    }
    let resume = header.get("resume").ok_or_else(|| invalid("worker checkpoint resume facts missing"))?;
    verified_pending(&header)?;
    if let Some(account) = expected.get("paused_account") {
        if expected.get("catch_up_state_digest").is_none() || header.get("account") != Some(account) {
            return Err(invalid("paused PAPER checkpoint account mismatch"));
        }
        crate::worker::parse_paused_account(account)?;
    }
    // Only the Service adds this pin, after validating the replay report. The
    // same decoded file must contain the drained deterministic Worker state.
    if let Some(digest) = expected.get("catch_up_state_digest") {
        let anchor = expected.get("catch_up_anchor").ok_or_else(|| invalid("missing catch-up anchor"))?;
        let accepted = header.int_field("accepted_cursor")?;
        let pending = Json::object().set("schema", Json::str("myrmeon-worker-pending-identity/1"))
            .set("pending_decisions", Json::object());
        let receipts = Json::object().set("schema", Json::str("myrmeon-worker-receipt-identity/1"))
            .set("last_decision_key", anchor.clone()).set("accepted_cursor", Json::int(accepted))
            .set("receipts", Json::array(Vec::new()));
        if header.get("state_digest") != Some(digest)
            || resume.get("last_decision_key") != Some(anchor)
            || digest_hex(resume, "pending_digest")? != Digest::of_json(&pending)
            || digest_hex(resume, "receipt_digest")? != Digest::of_json(&receipts)
            || resume.str_field("paper_recovery_policy")? != "DETERMINISTIC_COMPONENTS"
            || resume.get("pending_decisions") != Some(&Json::object())
            || resume.get("accepted_cursor") != header.get("accepted_cursor")
            || resume.bool_field("clean_close")? {
            return Err(invalid("managed catch-up checkpoint does not match the drained state"));
        }
    }
    if resume.str_field("paper_recovery_policy")? == "UNMANAGED" {
        return Err(invalid("unmanaged worker checkpoint cannot advance a durable watermark"));
    }
    let compare_str = |actual: Option<&Json>, key: &str| -> Result<()> {
        let expected_value = expected.get(key).cloned().unwrap_or(Json::Null);
        if actual.cloned().unwrap_or(Json::Null) != expected_value {
            return Err(invalid(&format!("worker checkpoint {key} mismatch")));
        }
        Ok(())
    };
    let compare_int = |actual: Option<&Json>, key: &str| -> Result<()> {
        if actual.and_then(Json::as_i64) != expected.get(key).and_then(Json::as_i64) {
            return Err(invalid(&format!("worker checkpoint {key} mismatch")));
        }
        Ok(())
    };
    let strategy = header.get("strategy_instance");
    let manifest = header.get("manifest_digest");
    let program = resume.get("program_digest");
    compare_str(strategy, "strategy")?;
    compare_str(manifest, "manifest_digest")?;
    compare_str(program, "program_digest")?;
    compare_str(header.get("checkpoint_generation"), "checkpoint_generation")?;
    compare_str(resume.get("scope"), "scope")?;
    compare_int(resume.get("service_epoch"), "service_epoch")?;
    compare_int(resume.get("owner_session"), "owner_session")?;
    compare_int(resume.get("auth_generation"), "auth_generation")?;
    compare_int(resume.get("input_cursor"), "input_cursor")?;
    compare_str(resume.get("pending_digest"), "pending_digest")?;
    compare_str(resume.get("receipt_digest"), "receipt_digest")?;
    let candidates_digest = if let Some(candidates) = resume.get("model_candidates") {
        let rows = candidates.as_array().filter(|rows| !rows.is_empty())
            .ok_or_else(|| invalid("model candidate list is invalid"))?;
        let mut instances = std::collections::BTreeSet::new();
        for row in rows {
            if !instances.insert(row.str_field("instance")?) {
                return Err(invalid("duplicate model candidate instance"));
            }
            digest_hex(row, "candidate_id")?;
            digest_hex(row, "model_digest")?;
            digest_hex(row, "batch_digest")?;
        }
        Some(Json::str(Digest::of_json(candidates).hex()))
    } else { None };
    // A live commit claims the candidate digest, including explicit absence.
    // Cross-Service readback can derive it directly from the already pinned file.
    if expected.get("model_candidates_digest").is_some() {
        compare_str(candidates_digest.as_ref(), "model_candidates_digest")?;
    }
    compare_str(header.get("accepted_cursor"), "accepted_cursor")?;
    // A legacy/absent generation is not a verified immutable identity.
    if expected.get("checkpoint_generation").and_then(Json::as_i64).unwrap_or(0) <= 0 {
        return Err(invalid("worker checkpoint generation must be positive"));
    }
    let generation = expected.uint_field("checkpoint_generation")?;
    crate::worker_adoption::verified_facts(resume, expected.str_field("manifest_digest")?, generation)?;
    let adoption_digest = resume.get("model_adoptions").map(|facts| Json::str(Digest::of_json(facts).hex()));
    if expected.get("model_adoptions_digest").is_some() {
        compare_str(adoption_digest.as_ref(), "model_adoptions_digest")?;
    }
    if let Some(clean) = expected.get("clean_close") {
        if Some(clean) != resume.get("clean_close").or(Some(&Json::Bool(false))) {
            return Err(invalid("worker checkpoint clean_close mismatch"));
        }
    }
    let clean = resume.get("clean_close") == Some(&Json::Bool(true));
    let required = expected.get("paused_continuity_digest");
    let continuity = if clean || required.is_some() {
        paused_continuity_digest(&header).map(|digest| Json::str(digest.hex()))
    } else { None };
    if required.is_some() && required != continuity.as_ref() {
        return Err(invalid("paused PAPER checkpoint continuity mismatch"));
    }
    let verified = Json::object()
        .set("schema", Json::str(VERIFIED_SCHEMA))
        .set("state_digest", header.get("state_digest").cloned().unwrap_or(Json::Null))
        .set("scope", Json::str(expected.str_field("scope")?))
        .set("strategy", Json::str(expected.str_field("strategy")?))
        .set("manifest_digest", Json::str(expected.str_field("manifest_digest")?))
        .set("checkpoint_generation", Json::int(expected.int_field("checkpoint_generation")?))
        .set("input_cursor", Json::int(expected.int_field("input_cursor")?))
        .set("payload_seal", Json::str(expected.str_field("payload_seal")?))
        .set("file_name", Json::str(expected.str_field("file_name")?))
        .set("file_size", Json::int(file_size))
        .set("file_digest", Json::str(expected.str_field("file_digest")?));
    let verified = match (clean, continuity) {
        (true, Some(pin)) => verified.set("paused_continuity_digest", pin),
        _ => verified,
    };
    let verified = if let Some(facts) = resume.get("model_adoptions") {
        verified.set("model_adoptions", facts.clone())
            .set("adoption_confirmations", resume.get("adoption_confirmations").cloned().unwrap_or(Json::Null))
    } else { verified };
    // The ordinary Service must refuse a controlled enrollment before it
    // consumes either approval, even if the Worker was replaced.
    let verified = match (clean, header.get("paused_observer")) {
        (true, Some(contract)) => verified.set("paused_observer_digest", Json::str(Digest::of_json(contract).hex())),
        _ => verified,
    };
    Ok(match (resume.get("model_candidates"), candidates_digest) {
        (Some(candidates), Some(digest)) => verified
            .set("model_candidates_digest", digest)
            .set("model_candidates", candidates.clone()),
        _ => verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prepared(raw: Vec<u8>) -> PreparedCheckpoint {
        let meta = StrategyPrivateState { strategy_instance: "worker".into(), manifest_digest: Some(Digest::ZERO),
            state_schema: "myrmeon-state/1".into(), state_digest: Digest::ZERO, warmup_samples: 7, accepted_cursor: 23,
            raw_state: Vec::new() }.to_metadata_json().set("resume", Json::object().set("input_cursor", Json::int(41)));
        PreparedCheckpoint::new(meta, raw)
    }
    #[test]
    fn decoupled_checkpoint_encodes_only_when_selected() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let calls = Arc::new(AtomicUsize::new(0));
        let called = calls.clone();
        let expected = Json::object().set("model", Json::str("immutable"));
        let raw = prepared(expected.canonical_bytes());
        let discarded = PreparedCheckpoint::from_frozen(raw.metadata.clone(), FrozenJson::new(move || {
            called.fetch_add(1, Ordering::SeqCst);
            panic!("a coalesced-away image must never materialize")
        }));
        drop(discarded);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let called = calls.clone();
        let frozen = PreparedCheckpoint::from_frozen(raw.metadata.clone(), FrozenJson::new(move || {
            called.fetch_add(1, Ordering::SeqCst);
            expected.clone()
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let encoded = std::thread::spawn(move || frozen.encode().unwrap()).join().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(encoded, raw.encode().unwrap());
        assert!(decode(encoded, "worker").is_ok());
    }
    #[test]
    fn local_checkpoint_large_raw_roundtrip_and_network_limit_unchanged() {
        // More than 16 MiB of valid JSON tests the disk container and state-only parser.
        // This is not a Candle tensor/optimizer integration test.
        let raw = Json::object().set("data", Json::str("a".repeat(MAX_DOCUMENT_BYTES + 1))).canonical_bytes();
        assert!(Json::parse(std::str::from_utf8(&raw).unwrap()).is_err());
        assert!(Json::parse_persisted_worker_state(std::str::from_utf8(&raw).unwrap()).is_ok());
        let item = prepared(raw);
        let dir = std::env::temp_dir().join(format!("myrmeon-framed-state-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        item.save(&path).unwrap();
        let (envelope, state) = read(&path, "worker");
        assert_eq!(envelope.unwrap().get("resume").unwrap().int_field("input_cursor").unwrap(), 41);
        let PersistedStrategyState::Present(state) = state else { panic!("read failed"); };
        assert_eq!(state.raw_state.as_slice(), item.raw_bytes().as_ref());
        assert_eq!(state.accepted_cursor, 23);
        let mut corrupt = std::fs::read(&path).unwrap();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(decode(corrupt, "worker").is_err());
        let mut truncated = std::fs::read(&path).unwrap(); truncated.pop();
        assert!(decode(truncated, "worker").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn local_checkpoint_small_legacy_and_bad_outer_seal() {
        let item = prepared(b"{}".to_vec());
        let bytes = item.encode().unwrap();
        assert!(!bytes.starts_with(MAGIC));
        let (header, state) = decode(bytes.clone(), "worker").unwrap();
        assert!(header.is_some());
        assert_eq!(state.raw_state.as_slice(), item.raw_bytes().as_ref());
        let value = Json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap()
            .set("resume", Json::object().set("input_cursor", Json::int(42)));
        assert!(decode(value.canonical_bytes(), "worker").is_err());
    }

    // ---------------------------------------------------------------------------------
    // R9 task 02: real-file commit extension + independent Service verification
    // ---------------------------------------------------------------------------------

    fn managed_metadata(cursor: i64, generation: i64) -> Json {
        let accepted = 17;
        let pending = Json::object().set("decision-a", Json::str(Digest::of(b"pending-a").hex()));
        let receipts = Digest::of_json(&Json::array(vec![Json::str("decision-a")]));
        let resume = Json::object()
            .set("scope", Json::str("scope-hex"))
            .set("paper_recovery_policy", Json::str("DETERMINISTIC_COMPONENTS"))
            .set("service_epoch", Json::int(3))
            .set("input_cursor", Json::int(cursor))
            .set("owner_session", Json::int(9))
            .set("auth_generation", Json::int(5))
            .set("program_digest", Json::str(Digest::of(b"program").hex()))
            .set("accepted_cursor", Json::int(accepted as i64))
            .set("pending_decisions", pending.clone())
            .set("pending_digest", Json::str(Digest::of_json(&Json::object()
                .set("schema", Json::str("myrmeon-worker-pending-identity/1"))
                .set("pending_decisions", pending)).hex()))
            .set("receipt_digest", Json::str(receipts.hex()));
        recovery::StrategyPrivateState { strategy_instance: "strategy-a".into(), manifest_digest: Some(Digest::of(b"manifest")),
            state_schema: "myrmeon-state/1".into(), state_digest: Digest::ZERO, warmup_samples: 4, accepted_cursor: accepted,
            raw_state: Vec::new() }.to_metadata_json()
            .set("resume", resume)
            .set("checkpoint_generation", Json::int(generation))
    }

    fn commit(path: &Path, cursor: i64, generation: u64) -> CommittedCheckpoint {
        PreparedCheckpoint::new(managed_metadata(cursor, generation as i64), Json::object()
            .set("samples", Json::int(cursor)).canonical_bytes())
            .encode_generation(generation).unwrap().commit(path).unwrap()
    }

    fn expectation(ack: &Json) -> Json {
        Json::object()
            .set("file_name", ack.get("file_name").cloned().unwrap_or(Json::Null))
            .set("file_size", ack.get("file_size").cloned().unwrap_or(Json::Null))
            .set("file_digest", ack.get("file_digest").cloned().unwrap_or(Json::Null))
            .set("payload_seal", ack.get("payload_seal").cloned().unwrap_or(Json::Null))
            .set("scope", ack.get("scope").cloned().unwrap_or(Json::Null))
            .set("strategy", ack.get("strategy").cloned().unwrap_or(Json::Null))
            .set("manifest_digest", ack.get("manifest_digest").cloned().unwrap_or(Json::Null))
            .set("program_digest", ack.get("program_digest").cloned().unwrap_or(Json::Null))
            .set("service_epoch", ack.get("service_epoch").cloned().unwrap_or(Json::Null))
            .set("owner_session", ack.get("owner_session").cloned().unwrap_or(Json::Null))
            .set("auth_generation", ack.get("auth_generation").cloned().unwrap_or(Json::Null))
            .set("checkpoint_generation", ack.get("checkpoint_generation").cloned().unwrap_or(Json::Null))
            .set("input_cursor", ack.get("input_cursor").cloned().unwrap_or(Json::Null))
            .set("accepted_cursor", ack.get("accepted_cursor").cloned().unwrap_or(Json::Null))
            .set("pending_digest", ack.get("pending_digest").cloned().unwrap_or(Json::Null))
            .set("receipt_digest", ack.get("receipt_digest").cloned().unwrap_or(Json::Null))
    }

    mod paused {
        use super::*;
        include!("worker_checkpoint/paused_tests.rs");
    }

    #[test]
    fn task02_committed_ack_binds_real_file_and_generation() {
        let dir = std::env::temp_dir().join(format!("myrmeon-task02-ack-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let committed = commit(&path, 12, 4);
        let ack = committed.ack.clone().expect("managed checkpoint must publish an acknowledgement");
        assert_eq!(ack.str_field("schema").unwrap(), COMMITTED_SCHEMA);
        assert_eq!(ack.int_field("checkpoint_generation").unwrap(), 4);
        assert_eq!(ack.int_field("input_cursor").unwrap(), 12);
        assert_eq!(ack.int_field("owner_session").unwrap(), 9);
        let real = std::fs::read(&path).unwrap();
        assert_eq!(ack.int_field("file_size").unwrap(), real.len() as i64);
        assert_eq!(ack.str_field("file_digest").unwrap(), Digest::of(&real).hex());
        assert_eq!(ack.str_field("payload_seal"), ack.str_field("checkpoint_digest"));
        let verified = verify_committed_file(&path, &expectation(&ack)).unwrap();
        assert_eq!(verified.str_field("schema").unwrap(), VERIFIED_SCHEMA);
        assert_eq!(verified.int_field("checkpoint_generation").unwrap(), 4);
        assert_eq!(verified.int_field("input_cursor").unwrap(), 12);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sealed_v1_verification_checks_decoded_state_against_its_digest() {
        let dir = std::env::temp_dir().join(format!("myrmeon-sealed-v1-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let raw = br#"{"samples":12}"#;
        let good = PreparedCheckpoint::new(managed_metadata(12, 4), raw.to_vec())
            .encode_generation(4).unwrap();
        assert!(!good.bytes.starts_with(MAGIC));
        let ack = good.commit(&path).unwrap().ack.unwrap();
        let verified = verify_committed_file(&path, &expectation(&ack)).unwrap();
        assert_eq!(verified.str_field("state_digest").unwrap(), Digest::of(raw).hex());

        // Seal contradictory contents, then use the real commit path to derive
        // a fresh file digest and ACK for precisely those bytes.
        let metadata = managed_metadata(12, 5).set("state_digest", Json::str(Digest::of(raw).hex()));
        let body = metadata.clone().set("state_bytes", Json::str(recovery::encode_hex(br#"{"samples":13}"#)));
        let seal = Digest::of_json(&body);
        let bytes = body.set("checkpoint_digest", Json::str(seal.hex())).canonical_bytes();
        let ack = EncodedCheckpoint { bytes, seal, metadata }.commit(&path).unwrap().ack.unwrap();
        let error = verify_committed_file(&path, &expectation(&ack)).unwrap_err();
        assert!(matches!(error, EconError::InvalidInput(reason)
            if reason.starts_with("strategy private state digest mismatch")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn managed_seal_and_ack_cannot_mask_conflicting_pending_decisions() {
        let dir = std::env::temp_dir().join(format!("myrmeon-pending-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let metadata = managed_metadata(12, 4);
        let resume = metadata.get("resume").unwrap();
        let altered = Json::object().set("decision-a", Json::str(Digest::of(b"other").hex()));
        for (case, row) in [
            ("unchanged", resume.clone()),
            ("removed", resume.clone().set("pending_decisions", Json::object())),
            ("changed", resume.clone().set("pending_decisions", altered)),
            ("invalid", resume.clone().set("pending_decisions", Json::Null)),
            ("digest", resume.clone().set("pending_digest", Json::str(Digest::ZERO.hex()))),
            ("accepted", resume.clone().set("accepted_cursor", Json::int(18))),
            ("receipt", resume.clone().set("receipt_digest", Json::str(Digest::ZERO.hex()))),
        ] {
            let candidate = metadata.clone().set("resume", row);
            let ack = PreparedCheckpoint::new(candidate.clone(), b"{}".to_vec())
                .encode_generation(4).unwrap().commit(&path).unwrap().ack.unwrap();
            // Each variant has an internally matching file digest, seal and ACK.
            assert_eq!(verify_committed_file(&path, &expectation(&ack)).is_ok(), case == "unchanged", "{case}");
            assert_eq!(verified_pending(&candidate).is_ok(), case == "unchanged", "{case}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn managed_checkpoint_requires_restorable_metadata_in_both_formats() {
        let dir = std::env::temp_dir().join(format!("myrmeon-metadata-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        for framed in [false, true] {
            for (key, value, valid) in [
                ("warmup_samples", Json::int(0), true),
                ("warmup_samples", Json::int(-1), false),
                ("accepted_cursor", Json::int(-1), false),
                ("state_schema", Json::Null, false),
            ] {
                let metadata = managed_metadata(12, 4).set(key, value);
                // A small framed image exercises the same decoder without a large test allocation.
                let raw = br#"{"samples":0}"#;
                let encoded = if framed {
                    let body = metadata.clone()
                        .set("schema", Json::str("myrmeon-worker-private-state/2"))
                        .set("raw_state_bytes", Json::int(raw.len() as i64))
                        .set("state_digest", Json::str(Digest::of(raw).hex()));
                    let seal = Digest::of_json(&body);
                    let header = body.set("checkpoint_digest", Json::str(seal.hex())).canonical_bytes();
                    let mut bytes = MAGIC.to_vec();
                    bytes.extend_from_slice(&(header.len() as u64).to_le_bytes());
                    bytes.extend_from_slice(&header);
                    bytes.extend_from_slice(raw);
                    EncodedCheckpoint { bytes, seal, metadata }
                } else {
                    PreparedCheckpoint::new(metadata, raw.to_vec()).encode_generation(4).unwrap()
                };
                let ack = encoded.commit(&path).unwrap().ack.unwrap();
                let verified = verify_committed_file(&path, &expectation(&ack));
                let (_, restored) = read(&path, "strategy-a");
                assert_eq!(verified.is_ok(), valid, "Service framed={framed} field={key}");
                assert_eq!(matches!(restored, PersistedStrategyState::Present(_)), valid,
                    "Worker framed={framed} field={key}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn task02_verify_rejects_tamper_seal_generation_cursor_size_and_identity() {
        let dir = std::env::temp_dir().join(format!("myrmeon-task02-verify-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let committed = commit(&path, 12, 4);
        let ack = committed.ack.clone().unwrap();
        let good = expectation(&ack);
        assert!(verify_committed_file(&path, &good).is_ok());
        let mutations: Vec<(&str, i64)> = vec![
            ("checkpoint_generation", 5), ("input_cursor", 13), ("accepted_cursor", 18),
            ("service_epoch", 4), ("owner_session", 10), ("auth_generation", 6),
            ("file_size", 1),
        ];
        for (key, value) in mutations {
            let bad = good.clone().set(key, Json::int(value));
            assert!(verify_committed_file(&path, &bad).is_err(), "{key} mutation must not verify");
        }
        let bad = good.clone().set("scope", Json::str("other-scope"));
        assert!(verify_committed_file(&path, &bad).is_err());
        let bad = good.clone().set("payload_seal", Json::str(Digest::of(b"other").hex()));
        assert!(verify_committed_file(&path, &bad).is_err());
        let bad = good.clone().set("file_digest", Json::str(Digest::of(b"other").hex()));
        assert!(verify_committed_file(&path, &bad).is_err());
        let bad = good.clone().set("program_digest", Json::str(Digest::of(b"other").hex()));
        assert!(verify_committed_file(&path, &bad).is_err());
        let bad = good.clone().set("file_name", Json::str("other.json"));
        assert!(verify_committed_file(&path, &bad).is_err());
        // Real byte tamper: the file digest and the inner seal both reject.
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(verify_committed_file(&path, &good).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_verify_requires_a_sealed_managed_checkpoint() {
        let dir = std::env::temp_dir().join(format!("myrmeon-task02-legacy-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let legacy = Json::object().set("schema", Json::str("myrmeon-state/1")).set("samples", Json::int(1));
        std::fs::write(&path, legacy.canonical_bytes()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let expected = expectation(&Json::object()
            .set("file_name", Json::str(MANAGED_PRIVATE_STATE_FILE))
            .set("file_size", Json::int(bytes.len() as i64))
            .set("file_digest", Json::str(Digest::of(&bytes).hex()))
            .set("payload_seal", Json::str(Digest::ZERO.hex()))
            .set("scope", Json::str("scope-hex"))
            .set("strategy", Json::str("strategy-a"))
            .set("manifest_digest", Json::str(Digest::of(b"manifest").hex()))
            .set("program_digest", Json::Null)
            .set("service_epoch", Json::int(3))
            .set("owner_session", Json::int(9))
            .set("auth_generation", Json::int(5))
            .set("checkpoint_generation", Json::int(1))
            .set("input_cursor", Json::int(1))
            .set("accepted_cursor", Json::int(1))
            .set("pending_digest", Json::str(Digest::ZERO.hex()))
            .set("receipt_digest", Json::str(Digest::ZERO.hex())));
        assert!(verify_committed_file(&path, &expected).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task02_failed_commit_retains_previous_readable_generation() {
        let dir = std::env::temp_dir().join(format!("myrmeon-task02-keep-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(MANAGED_PRIVATE_STATE_FILE);
        let first = commit(&path, 12, 1);
        let first_bytes = std::fs::read(&path).unwrap();
        // An oversized candidate fails before any replacement: the old generation stays readable.
        let oversized = PreparedCheckpoint::new(managed_metadata(13, 2),
            Json::object().set("data", Json::str("a".repeat(MAX_PERSISTED_WORKER_STATE_BYTES + 1))).canonical_bytes());
        assert!(oversized.encode_generation(2).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), first_bytes);
        let (envelope, state) = read(&path, "strategy-a");
        assert!(envelope.is_some());
        assert!(matches!(state, PersistedStrategyState::Present(_)));
        assert_eq!(first.file_size, first_bytes.len() as u64);
        let _ = std::fs::remove_dir_all(dir);
    }
}
