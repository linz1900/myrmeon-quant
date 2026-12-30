//! Two-slot publication of a Core rebuilt from PostgreSQL's committed Journal prefix.
use crate::journal::prefix::replay::{self, Anchor, Limits, Pin, Range};
use crate::jsonutil;
use crate::recovery::RecoveryConfig;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::ids::Digest;
use myrmeon_core::json::{Json, MAX_PERSISTED_ECONOMIC_STATE_BYTES};
use myrmeon_platform::pg::PgConnection;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const IMAGE: &str = "myrmeon-economic-checkpoint/4";
const POINTER: &str = "myrmeon-economic-checkpoint-pointer/2";
const POINTER_BYTES: usize = 64 << 10;

pub(crate) fn reject_legacy(doc: &Json) -> Result<()> {
    let legacy = matches!(doc.str_field("schema"), Ok("myrmeon-economic-checkpoint/1"
        | "myrmeon-economic-checkpoint/2" | "myrmeon-economic-checkpoint-pointer/1"))
        || doc.get("image").is_some_and(|image| matches!(image.str_field("schema"),
            Ok("myrmeon-economic-recovery-image/1" | "myrmeon-economic-recovery-image/2")));
    if legacy {
        return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: legacy economic checkpoint"));
    }
    Ok(())
}

fn check_checkpoint_schema(doc: &Json, expected: &str) -> Result<()> {
    reject_legacy(doc)?;
    let unsupported = || EconError::Unsupported(
        "FORWARD_REPAIR_REQUIRED: retain the economic checkpoint and use a compatible reader",
    );
    if doc.str_field("schema")? != expected {
        return Err(unsupported());
    }
    if expected != POINTER {
        let image = doc.get("image").ok_or_else(unsupported)?;
        EconomicCore::check_recovery_schema(image).map_err(|_| unsupported())?;
    }
    Ok(())
}

// A leftover image cannot become an empty opening or be overwritten by a
// checkpoint publisher. Inspect both slots, even the one not selected for
// restore. A torn slot is handled by the pinned previous-generation proof.
pub(crate) fn preflight(status: &Path, epoch: u64) -> Result<()> {
    for (suffix, schema) in [
        ("economic-checkpoint.current.json", POINTER),
        ("economic-checkpoint.json", crate::recovery::ECONOMIC_CHECKPOINT_SCHEMA),
        ("economic-checkpoint.0.json", IMAGE),
        ("economic-checkpoint.1.json", IMAGE),
    ] {
        let path = status.with_extension(suffix);
        let max = if schema == POINTER { POINTER_BYTES } else { MAX_PERSISTED_ECONOMIC_STATE_BYTES };
        let Some(bytes) = read(&path, max)? else { continue; };
        let document = std::str::from_utf8(&bytes).map_err(|_| invalid())
            .and_then(Json::parse_persisted_economic_state);
        match document {
            Ok(doc) => check_checkpoint_schema(&doc, schema)?,
            Err(_) if schema == IMAGE => {}
            Err(error) => return Err(error),
        }
        if epoch == 0 {
            return Err(EconError::Conflict { what: "existing economic checkpoint without a Service epoch" });
        }
    }
    Ok(())
}

#[test]
fn m14_inactive_slot_needs_a_compatible_image_and_state_before_writes() {
    let outer = Json::object().set("schema", Json::str(IMAGE));
    let doc = |image: &str, state: &str| {
        outer.clone().set(
            "image",
            Json::object().set("schema", Json::str(image))
                .set("state", Json::object().set("schema", Json::str(state))),
        )
    };
    for version in ["myrmeon-economic-recovery-image/3", "myrmeon-economic-recovery-image/4"] {
        check_checkpoint_schema(&doc(version, myrmeon_core::CORE_STATE_SCHEMA), IMAGE).unwrap();
        let future = doc(version, "myrmeon-core-state/999");
        assert!(check_checkpoint_schema(&future, IMAGE).unwrap_err().to_string().contains("FORWARD_REPAIR_REQUIRED"));
    }
    let future = doc("myrmeon-economic-recovery-image/5", myrmeon_core::CORE_STATE_SCHEMA);
    assert!(check_checkpoint_schema(&future, IMAGE).is_err());
    assert!(check_checkpoint_schema(&outer, IMAGE).is_err());
}

#[derive(Clone, Copy)]
pub(crate) struct Eviction {
    age_ns: i64,
    generations: u64,
    pub(crate) orders: usize,
    pub(crate) bytes: usize,
    pub(crate) time_ns: u64,
}

impl Eviction {
    fn parse(value: &Json) -> Result<Option<Self>> {
        let Some(eviction) = value.get("eviction") else { return Ok(None); };
        eviction.config_fields("economic_checkpoint.eviction", &["enabled", "min_terminal_age_ns",
            "min_checkpoint_generations", "max_orders_per_batch", "max_bytes_per_batch", "max_work_ns"])?;
        if !eviction.config_bool("enabled")?.unwrap_or(false) { return Ok(None); }
        let required = |key, min, max| eviction.config_integer_in(key, min, max)?
            .ok_or_else(|| EconError::InvalidInput(format!("economic eviction requires {key}")));
        Ok(Some(Self {
            age_ns: required("min_terminal_age_ns", 0, i64::MAX)?,
            generations: required("min_checkpoint_generations", 1, 2)? as u64,
            orders: required("max_orders_per_batch", 1, 16)? as usize,
            bytes: required("max_bytes_per_batch", 256, 4 << 20)? as usize,
            time_ns: required("max_work_ns", 1, 100_000_000)? as u64,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct ArchiveReader {
    pg: myrmeon_platform::pg::PgConfig,
    stream: String,
}

impl std::fmt::Debug for ArchiveReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveReader").field("stream", &self.stream).finish()
    }
}

impl ArchiveReader {
    fn get(&self, key: crate::journal::ArchivedOrderKey<'_>) -> Result<(String, myrmeon_core::oms::OrderEntry)> {
        let mut pg = PgConnection::connect(&self.pg).map_err(|e| EconError::InvalidInput(format!("historical order connection: {e}")))?;
        pg.set_query_timeout(Duration::from_secs(2))
            .map_err(|error| EconError::InvalidInput(format!("historical order statement deadline: {error}")))?;
        crate::journal::archived_order(&mut pg, &self.stream, key)?.ok_or_else(invalid)
    }
}

impl myrmeon_core::core::HistoricalOrderReader for ArchiveReader {
    fn by_id(&self, id: myrmeon_core::ids::LogicalOrderId) -> Result<(String, myrmeon_core::oms::OrderEntry)> {
        self.get(crate::journal::ArchivedOrderKey::Order(id))
    }
    fn by_client(&self, client: &str) -> Result<(String, myrmeon_core::oms::OrderEntry)> {
        self.get(crate::journal::ArchivedOrderKey::Client(client))
    }
}


#[derive(Clone, Copy)]
pub(crate) struct Options {
    cadence: Duration,
    min_events: usize,
    cycle_events: usize,
    tail_events: usize,
    tail_bytes: usize,
    image_bytes: usize,
    require_identity_index: bool,
    pub(crate) eviction: Option<Eviction>,
}

impl Options {
    /// The existing boolean remains the legacy startup-only pilot. Periodic publication
    /// is separately opt-in and requires the rolling Journal plus the existing writer lease.
    pub(crate) fn parse(recovery: Option<&Json>) -> Result<Option<Self>> {
        let Some(value @ Json::Object(_)) =
            recovery.and_then(|json| json.get("economic_checkpoint"))
        else {
            return Ok(None);
        };
        value.config_fields(
            "recovery.economic_checkpoint",
            &[
                "enabled",
                "interval_ms",
                "min_events",
                "cycle_events",
                "tail_events",
                "tail_bytes",
                "image_bytes",
                "require_identity_index",
                "eviction",
            ],
        )?;
        if !value.config_bool("enabled")?.unwrap_or(false) {
            return Ok(None);
        }
        let size = |key, min, max, default| -> Result<usize> {
            Ok(value.config_integer_in(key, min, max)?.unwrap_or(default) as usize)
        };
        let max_events = crate::recovery::DEFAULT_MAX_REPLAY_EVENTS as i64;
        let image_ceiling = MAX_PERSISTED_ECONOMIC_STATE_BYTES as i64;
        let tail_events = size("tail_events", 1, max_events, 65_536)?;
        let cycle_events = size(
            "cycle_events",
            1,
            tail_events as i64,
            4096.min(tail_events as i64),
        )?;
        let eviction = Eviction::parse(value)?;
        if eviction.is_some() && value.config_bool("require_identity_index")? != Some(true) {
            return Err(EconError::Conflict { what: "order eviction requires checkpoint identity coverage" });
        }
        Ok(Some(Self {
            eviction,
            cadence: Duration::from_millis(size("interval_ms", 50, 3_600_000, 10_000)? as u64),
            min_events: size(
                "min_events",
                1,
                cycle_events as i64,
                256.min(cycle_events as i64),
            )?,
            cycle_events,
            tail_events,
            tail_bytes: size("tail_bytes", 1, image_ceiling, 64 << 20)?,
            image_bytes: size("image_bytes", 1, image_ceiling, 64 << 20)?,
            require_identity_index: value
                .config_bool("require_identity_index")?
                .unwrap_or(false),
        }))
    }

    pub(crate) fn requires_identity_index(self) -> bool {
        self.require_identity_index
    }
}

// One owner moves from restore to the private publisher under the service writer lock.
// Absence before the first commit is a witnessed state too.
#[derive(Clone, Copy, Default)]
enum PointerWitness {
    #[default]
    Unseen,
    Known(Option<Digest>),
    Changed,
}

pub(crate) struct Store {
    witness: std::cell::Cell<PointerWitness>,
    pub recovery: RecoveryConfig,
    pub pin: Pin,
    options: Options,
    scope: Json,
    status_path: PathBuf,
    approved: Arc<Mutex<std::collections::VecDeque<Json>>>,
}

#[derive(Clone, Copy)]
struct Slot {
    index: u64,
    generation: u64,
    bytes: usize,
    digest: Digest,
    anchor: Anchor,
}

impl Slot {
    fn to_json(self) -> Json {
        Json::object()
            .set("slot", Json::int(self.index as i64))
            .set("generation", Json::int(self.generation as i64))
            .set("bytes", Json::int(self.bytes as i64))
            .set("digest", Json::str(self.digest.hex()))
            .set("anchor", self.anchor.to_json())
    }

    fn from_json(value: &Json, cap: usize) -> Result<Option<Self>> {
        if value == &Json::Null {
            return Ok(None);
        }
        let slot = Self {
            index: value.uint_field("slot")?,
            generation: value.uint_field("generation")?,
            bytes: value.uint_field("bytes")?,
            digest: Digest::parse_hex(value.str_field("digest")?)?,
            anchor: Anchor::from_json(value.get("anchor").ok_or_else(invalid)?)?,
        };
        if slot.index > 1 || slot.generation == 0 || slot.bytes == 0 || slot.bytes > cap {
            return Err(invalid());
        }
        Ok(Some(slot))
    }
}

#[derive(Default)]
struct Pointer {
    current: Option<Slot>,
    previous: Option<Slot>,
}

const PROOF_SCAN: usize = 32;

#[derive(Default)]
struct OrderProofs {
    after: Option<String>,
    rows: Vec<Json>,
}

impl OrderProofs {
    fn fact(core: &EconomicCore, key: &str) -> Option<Json> {
        let (order, origin, proposal, transport) = core.local_unsent_identity(key)?;
        Some(Json::object()
            .set("class", Json::str("LOCAL_PROVEN_NOT_SENT"))
            .set("order_id", Json::str(order.id.hex()))
            .set("order_digest", Json::str(Digest::of_json(&order.to_state_json()).hex()))
            .set("decision_key", Json::str(key)).set("origin", Json::str(origin.hex()))
            .set("proposal_digest", Json::str(proposal.hex())).set("transport_digest", Json::str(transport.hex())))
    }

    fn prove(pg: &mut PgConnection, stream: &str, anchor: Anchor, coverage: &Json,
        core: &EconomicCore, after: Option<&str>) -> Result<Self> {
        let keys = core.historical_decision_keys(after, PROOF_SCAN);
        let mut rows = Vec::new();
        for key in &keys {
            let Some((order, origin, proposal, transport)) = core.local_unsent_identity(key) else { continue; };
            let config = core.config();
            let scope = crate::journal::OrderIdentityScope {
                order, account: config.descriptor.account.as_str(), domain: config.descriptor.risk_domain.as_str(),
                logical_run: config.logical_run.as_str(),
            };
            let claims = crate::journal::OrderIdentityClaim::proven_not_sent(order, Digest::parse_hex(key)?, origin, proposal, transport);
            if crate::journal::was_order_archived(pg, stream, order.id)? { continue; }
            let (sequence, ticks) = crate::journal::prove_order_identities_at_anchor(pg, stream, anchor.position, coverage, &scope, &claims)?;
            rows.push(Self::fact(core, key).ok_or_else(invalid)?
                .set("release_sequence", Json::int(sequence as i64)).set("release_logical_ns", Json::int(ticks)));
        }
        Ok(Self { after: if keys.len() == PROOF_SCAN { keys.last().cloned() } else { None }, rows })
    }

    fn to_json(&self) -> Json {
        Json::object().set("schema", Json::str("myrmeon-checkpoint-order-proofs/1"))
            .set("after", self.after.as_ref().map_or(Json::Null, Json::str))
            .set("objects", Json::array(self.rows.clone()))
    }

    fn from_json(value: Option<&Json>, core: &EconomicCore, coverage: &Json) -> Result<Self> {
        let Some(value) = value else { return Ok(Self::default()); };
        let rows = value.get("objects").and_then(Json::as_array).ok_or_else(invalid)?;
        if value.str_field("schema")? != "myrmeon-checkpoint-order-proofs/1" || rows.len() > PROOF_SCAN
            || (!rows.is_empty() && coverage == &Json::Null) { return Err(invalid()); }
        let after = match value.get("after") {
            Some(Json::Null) => None,
            Some(Json::Str(key)) => { Digest::parse_hex(key)?; Some(key.clone()) },
            _ => return Err(invalid()),
        };
        let mut seen = std::collections::BTreeSet::new();
        for fact in rows {
            let mut content = fact.as_object().ok_or_else(invalid)?.clone();
            let release = content.remove("release_sequence");
            let ticks = content.remove("release_logical_ns");
            if release.is_some() != ticks.is_some() || release.is_some_and(|s| s.as_i64().is_none_or(|n| n <= 0 || n as u64 > core.seq()))
                || ticks.is_some_and(|t| t.as_i64().is_none()) || !seen.insert(fact.str_field("order_id")?)
                || Self::fact(core, fact.str_field("decision_key")?).as_ref() != Some(&Json::Object(content)) { return Err(invalid()); }
        }
        Ok(Self { after, rows: rows.clone() })
    }
}



struct Base {
    core: EconomicCore,
    anchor: Option<Anchor>,
    horizon: Option<i64>,
    witnessed_account: bool,
    identity_coverage: Json,
    order_proofs: OrderProofs,
}

// An incomplete replay belongs only to one publisher and can never be restored or
// handed to the live Core. Keep its original authenticated goal across cadence ticks.
struct CatchUp {
    base: Base,
    pointer: Option<Pointer>,
    from: Option<Slot>,
    required: Option<Anchor>,
    goal: Anchor,
    start: u64,
    pages: usize,
    bytes: usize,
}

pub(crate) struct Recovered {
    pub core: EconomicCore,
    pub range: Range,
    pub prior_horizon: i64,
    pub witnessed_account: bool,
    pub base_sequence: u64,
    pub generation: u64,
    pub fallback: bool,
    pub identity_coverage: Json,
    pub startup_seed: Json,
}

fn invalid() -> EconError {
    EconError::Conflict {
        what: "economic checkpoint slot, pointer, or scope is invalid",
    }
}

fn seal(body: Json) -> Json {
    let digest = Digest::of_json(&body);
    body.set("seal", Json::str(digest.hex()))
}

fn unseal(mut doc: Json) -> Result<Json> {
    let expected = Digest::parse_hex(doc.str_field("seal")?)?;
    let Json::Object(fields) = &mut doc else {
        return Err(invalid());
    };
    fields.remove("seal");
    if Digest::of_json(&doc) != expected {
        return Err(invalid());
    }
    Ok(doc)
}

fn read(path: &Path, cap: usize) -> Result<Option<Vec<u8>>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(EconError::InvalidInput(format!(
                "economic checkpoint open: {error}"
            )))
        }
    };
    let mut data = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| EconError::InvalidInput(format!("economic checkpoint read: {error}")))?;
    if data.len() > cap {
        return Err(invalid());
    }
    Ok(Some(data))
}

impl Store {
    pub(crate) fn new(
        recovery: RecoveryConfig,
        pin: Pin,
        options: Options,
        status_path: PathBuf,
        opening: &EconomicCore,
    ) -> Result<Self> {
        if opening.seq() != 0 {
            return Err(invalid());
        }
        let scope = Json::object()
            .set("stream_id", Json::str(&recovery.stream_id))
            .set(
                "risk_domain",
                Json::str(opening.config().descriptor.risk_domain.as_str()),
            )
            .set(
                "logical_run",
                Json::str(opening.config().logical_run.as_str()),
            )
            .set("timeline", Json::str(&recovery.timeline))
            .set("config_digest", Json::str(Digest::of_json(&opening.config().to_json()).hex()))
            .set(
                "require_identity_index",
                Json::Bool(options.require_identity_index),
            )
            .set(
                "opening_digest",
                Json::str(Digest::of_json(&opening.semantic_snapshot()).hex()),
            )
            .set(
                "history_admission",
                pin.admission.witness(&recovery.stream_id),
            );
        Ok(Self {
            recovery,
            pin,
            options,
            scope,
            status_path,
            witness: Default::default(),
            approved: Default::default(),
        })
    }

    pub(crate) fn archive_reader(&self) -> Arc<ArchiveReader> {
        Arc::new(ArchiveReader { pg: self.recovery.pg.clone(), stream: self.recovery.stream_id.clone() })
    }

    fn pointer_path(&self) -> PathBuf {
        self.status_path
            .with_extension("economic-checkpoint.current.json")
    }

    fn slot_path(&self, slot: u64) -> PathBuf {
        self.status_path
            .with_extension(format!("economic-checkpoint.{slot}.json"))
    }

    fn check_pointer(&self) -> Result<Option<Vec<u8>>> {
        let bytes = read(&self.pointer_path(), POINTER_BYTES)?;
        match self.witness.get() {
            PointerWitness::Unseen => Ok(bytes),
            PointerWitness::Known(expected) if bytes.as_deref().map(Digest::of) == expected => Ok(bytes),
            _ => {
                self.witness.set(PointerWitness::Changed);
                Err(invalid())
            }
        }
    }

    fn load_pointer(&self) -> Result<Option<Pointer>> {
        let Some(bytes) = self.check_pointer()? else {
            for index in [0, 1] {
                if self
                    .slot_path(index)
                    .try_exists()
                    .map_err(|error| EconError::InvalidInput(error.to_string()))?
                {
                    return Err(invalid());
                }
            }
            self.witness.set(PointerWitness::Known(None));
            return Ok(None);
        };
        let doc = unseal(Json::parse(
            std::str::from_utf8(&bytes).map_err(|_| invalid())?,
        )?)?;
        reject_legacy(&doc)?;
        if doc.str_field("schema")? != POINTER || doc.get("scope") != Some(&self.scope) {
            return Err(invalid());
        }
        let current = Slot::from_json(
            doc.get("current").ok_or_else(invalid)?,
            self.options.image_bytes,
        )?;
        let previous = Slot::from_json(
            doc.get("previous").ok_or_else(invalid)?,
            self.options.image_bytes,
        )?;
        if previous.is_some_and(|prev| {
            current.is_none_or(|cur| {
                prev.index == cur.index
                    || prev.generation >= cur.generation
                    || prev.anchor.position.sequence >= cur.anchor.position.sequence
            })
        }) {
            return Err(invalid());
        }
        self.witness.set(PointerWitness::Known(Some(Digest::of(&bytes))));
        Ok(Some(Pointer { current, previous }))
    }

    fn save_pointer(&self, pointer: &Pointer) -> Result<()> {
        let doc = seal(
            Json::object()
                .set("schema", Json::str(POINTER))
                .set("scope", self.scope.clone())
                .set("current", pointer.current.map_or(Json::Null, Slot::to_json))
                .set(
                    "previous",
                    pointer.previous.map_or(Json::Null, Slot::to_json),
                ),
        );
        let bytes = doc.canonical_bytes();
        if bytes.len() > POINTER_BYTES { return Err(invalid()); }
        self.check_pointer()?;
        jsonutil::save_bytes_durable(&self.pointer_path(), &bytes)?;
        // A rename alone never advances the owner's witness.
        self.witness.set(PointerWitness::Changed);
        if read(&self.pointer_path(), POINTER_BYTES)?.as_deref() != Some(bytes.as_slice()) {
            return Err(invalid());
        }
        self.witness.set(PointerWitness::Known(Some(Digest::of(&bytes))));
        Ok(())
    }

    fn load_slot(&self, slot: Slot) -> Result<Option<Base>> {
        // Failure to read the exact committed bytes can use the independently pinned
        // previous slot. Scope or decoded-state failures block the lane.
        let bytes = match read(&self.slot_path(slot.index), slot.bytes) {
            Ok(Some(bytes)) if bytes.len() == slot.bytes && Digest::of(&bytes) == slot.digest => {
                bytes
            }
            _ => return Ok(None),
        };
        let mut doc = unseal(Json::parse_persisted_economic_state(
            std::str::from_utf8(&bytes).map_err(|_| invalid())?,
        )?)?;
        reject_legacy(&doc)?;
        if doc.str_field("schema")? != IMAGE
            || doc.get("scope") != Some(&self.scope)
            || doc.uint_field::<u64>("generation")? != slot.generation
            || Anchor::from_json(doc.get("anchor").ok_or_else(invalid)?)? != slot.anchor
        {
            return Err(invalid());
        }
        let horizon = match doc.get("prior_horizon") {
            Some(Json::Null) => None,
            Some(value) => Some(value.as_i64().ok_or_else(invalid)?),
            None => return Err(invalid()),
        };
        let witnessed_account = doc.bool_field("witnessed_account")?;
        let observed = doc.get("observed_head").ok_or_else(invalid)?;
        let observed_sequence = observed.uint_field::<u64>("sequence")?;
        let observed_id = Digest::parse_hex(observed.str_field("event_id")?)?;
        if observed_sequence < slot.anchor.position.sequence
            || observed.uint_field::<u64>("epoch")? < slot.anchor.position.epoch
            || (observed_sequence == slot.anchor.position.sequence && observed_id != slot.anchor.position.event_id)
        {
            return Err(invalid());
        }
        let identity_coverage = doc.get("identity_coverage").cloned().ok_or_else(invalid)?;
        if identity_coverage == Json::Null {
            if self.options.require_identity_index && observed_sequence == slot.anchor.position.sequence {
                return Err(invalid());
            }
        } else {
            let _ = Digest::parse_hex(identity_coverage.str_field("coverage_chain")?)?;
            let _ = identity_coverage.uint_field::<u64>("row_ordinal")?;
            if identity_coverage.str_field("schema")? != crate::journal::IDENTITY_INDEX_SCHEMA
                || identity_coverage.str_field("stream_id")? != self.recovery.stream_id
                || identity_coverage.uint_field::<u32>("index_version")? != crate::journal::IDENTITY_INDEX_VERSION
                || identity_coverage.uint_field::<u64>("generation")? == 0
                || identity_coverage.uint_field::<u64>("coverage_epoch")? != slot.anchor.position.epoch
                || identity_coverage.uint_field::<u64>("coverage_sequence")? != slot.anchor.position.sequence
                || Digest::parse_hex(identity_coverage.str_field("coverage_event_id")?)? != slot.anchor.position.event_id
            {
                return Err(invalid());
            }
        }
        let Json::Object(fields) = &mut doc else {
            return Err(invalid());
        };
        let mut core = EconomicCore::from_recovery_image(fields.remove("image").ok_or_else(invalid)?)?;
        if core.archived_order_count() > 0 {
            if !self.options.require_identity_index { return Err(invalid()); }
            core.set_historical_order_reader(self.archive_reader());
        }
        if core.seq() != slot.anchor.position.sequence
            || core.stream_epoch() != slot.anchor.position.epoch
            || core.last_event_id() != Some(slot.anchor.position.event_id)
        {
            return Err(invalid());
        }
        let order_proofs = OrderProofs::from_json(doc.get("order_proofs"), &core, &identity_coverage)?;
        Ok(Some(Base {
            order_proofs,
            core,
            anchor: Some(slot.anchor),
            horizon,
            witnessed_account,
            identity_coverage,
        }))
    }

    fn base(&self, pointer: &Pointer, opening: &EconomicCore) -> Result<(Base, Option<Slot>)> {
        if let Some(current) = pointer.current {
            if let Some(base) = self.load_slot(current)? {
                return Ok((base, Some(current)));
            }
            let previous = pointer.previous.ok_or_else(invalid)?;
            let base = self.load_slot(previous)?.ok_or_else(invalid)?;
            return Ok((base, Some(previous)));
        }
        Ok((
            Base {
                core: opening.clone(),
                anchor: None,
                horizon: None,
                witnessed_account: false,
                identity_coverage: Json::Null,
                order_proofs: OrderProofs::default(),
            },
            None,
        ))
    }

    fn advance(
        &self,
        pg: &mut PgConnection,
        base: Base,
        expected: Option<Pin>,
        must_reach: Option<Anchor>,
        publish_through: Option<Anchor>,
    ) -> Result<(Base, Range)> {
        let cold_restore = base.anchor.is_none() && expected.is_some();
        let limit = match (expected, base.anchor) {
            (Some(_), None) => self.recovery.max_events,
            (Some(_), Some(_)) => self.options.tail_events,
            (None, _) => self.options.cycle_events,
        };
        let limits = Limits {
            events: limit.min(self.recovery.max_events),
            private_publisher: expected.is_none(),
            canonical_bytes: if cold_restore { usize::MAX } else { self.options.tail_bytes },
        };
        let Base {
            core,
            anchor,
            mut horizon,
            mut witnessed_account,
            order_proofs,
            ..
        } = base;
        let mut staged = Some(core);
        pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .map_err(|error| {
                EconError::InvalidInput(format!("economic checkpoint snapshot: {error}"))
            })?;
        let verified = replay::visit(
            pg,
            &self.recovery.stream_id,
            self.pin.admission,
            expected,
            anchor,
            must_reach,
            publish_through,
            limits,
            |events| {
                for event in &events {
                    if event.logical_time.timeline_id.as_str() == self.recovery.timeline {
                        let ticks = event.logical_time.ticks_ns;
                        horizon = Some(horizon.map_or(ticks, |prior| prior.max(ticks)));
                    }
                    witnessed_account |= matches!(
                        event.payload.get("disposition").and_then(Json::as_str),
                        Some("ACCOUNT_SETTLEMENT" | "ACCOUNT_DIFFERENCES")
                    );
                }
                staged = Some(
                    staged
                        .take()
                        .expect("staging owner")
                        .replay_owned_batch(&events)?,
                );
                Ok(())
            },
        );
        let verified = verified.and_then(|range| {
            let mut coverage = Json::Null;
            if self.options.require_identity_index && range.head.sequence != 0
                && range.anchor.position.sequence == range.head.sequence
            {
                coverage = crate::journal::identity_coverage_at_anchor(
                    pg,
                    &self.recovery.stream_id,
                    range.anchor.position,
                )?;
            }
            let proofs = if coverage != Json::Null {
                OrderProofs::prove(pg, &self.recovery.stream_id, range.anchor, &coverage,
                    staged.as_ref().expect("staged replay"), order_proofs.after.as_deref())?
            } else { OrderProofs { after: order_proofs.after, rows: Vec::new() } };
            Ok((range, coverage, proofs))
        });
        let (range, identity_coverage, order_proofs) = match verified {
            Ok(result) => result,
            Err(error) => {
                let _ = pg.simple_query("ROLLBACK");
                return Err(error);
            }
        };
        pg.simple_query("COMMIT").map_err(|error| {
            EconError::InvalidInput(format!("economic checkpoint snapshot completion: {error}"))
        })?;
        let mut core = staged.expect("staging owner");
        if core.archived_order_count() > 0 || self.options.eviction.is_some() {
            if !self.options.require_identity_index { return Err(invalid()); }
            core.set_historical_order_reader(self.archive_reader());
        }
        let anchor = range.anchor;
        if core.seq() != anchor.position.sequence
            || (core.seq() > 0
                && (core.stream_epoch() != anchor.position.epoch
                    || core.last_event_id() != Some(anchor.position.event_id)))
        {
            return Err(invalid());
        }
        Ok((
            Base {
                core,
                anchor: Some(anchor),
                horizon,
                witnessed_account,
                identity_coverage,
                order_proofs,
            },
            range,
        ))
    }

    pub(crate) fn recover(&self, opening: &EconomicCore) -> Result<Recovered> {
        let existing = self.load_pointer()?;
        let empty = Pointer::default();
        let pointer = existing.as_ref().unwrap_or(&empty);
        let (base, used) = self.base(pointer, opening)?;
        let base_sequence = base.anchor.map_or(0, |anchor| anchor.position.sequence);
        let mut pg = PgConnection::connect(&self.recovery.pg)
            .map_err(|error| EconError::InvalidInput(format!("economic checkpoint PG: {error}")))?;
        let latest = pointer.current.filter(|slot| used.map(|used| used.index) != Some(slot.index));
        let (base, range) = self.advance(
            &mut pg, base, Some(self.pin), latest.map(|slot| slot.anchor), None,
        )?;
        // The one-time full restore has already verified old admission and the exact
        // Journal pin. Commit that staged private image before running reconciliation.
        // The periodic worker can then stay within its ordinary cycle budget.
        let startup_seed = if used.is_none() && range.events != 0 {
            match self.write_verified(&base, &range, existing.as_ref(), None, 0) {
                Ok(status) => status,
                Err(error) => Json::object().set("state", Json::str("FAILED"))
                    .set("reason", Json::str(error.to_string())),
            }
        } else {
            Json::Null
        };
        self.check_pointer()?;
        Ok(Recovered {
            core: base.core,
            range,
            prior_horizon: base.horizon.unwrap_or(0),
            witnessed_account: base.witnessed_account,
            identity_coverage: base.identity_coverage,
            startup_seed,
            base_sequence,
            generation: used.map_or(0, |slot| slot.generation),
            fallback: used.map(|slot| slot.index) != pointer.current.map(|slot| slot.index),
        })
    }

    fn publish(
        &self,
        pg: &mut PgConnection,
        opening: &EconomicCore,
        observed: Anchor,
        final_wake: bool,
        staging: &mut Option<CatchUp>,
    ) -> Result<Option<Json>> {
        let stage = match staging.take() {
            Some(stage) => stage,
            None => {
                let pointer = self.load_pointer()?;
                let current = pointer.as_ref().and_then(|p| p.current);
                if let Some(slot) = current {
                    let delta = observed.position.sequence.checked_sub(slot.anchor.position.sequence)
                        .ok_or_else(invalid)?;
                    if delta == 0 && observed != slot.anchor { return Err(invalid()); }
                    if delta == 0 || (!final_wake && delta < self.options.min_events as u64) {
                        return Ok(None);
                    }
                }
                let (base, from) = self.base(pointer.as_ref().unwrap_or(&Pointer::default()), opening)?;
                let start = base.anchor.map_or(0, |a| a.position.sequence);
                // Only this process's private chain may hold a pre-admission prefix.
                if base.anchor.is_some() && start < self.pin.admitted_sequence() { return Err(invalid()); }
                let required = current.filter(|slot| Some(slot.index) != from.map(|old| old.index)).map(|s| s.anchor);
                CatchUp { base, pointer, from, required, goal: observed, start, pages: 0, bytes: 0 }
            }
        };
        let CatchUp { base, pointer, from, required, goal, start, pages, bytes } = stage;
        let before = base.anchor.map_or(0, |a| a.position.sequence);
        let end = before.saturating_add(self.options.cycle_events.min(self.recovery.max_events) as u64);
        let final_chunk = end >= goal.position.sequence;
        let within_chunk = required.filter(|anchor| anchor.position.sequence <= end);
        // Each private chunk checks its starting row, every envelope and the rolling
        // digest in its own read-only snapshot. Only the final chunk can publish, after
        // exact comparison against the independently observed Journal ACK.
        let (base, mut range) = self.advance(pg, base, None, within_chunk, final_chunk.then_some(goal))?;
        if range.anchor.position.sequence <= before || range.anchor.position.sequence > goal.position.sequence {
            return Err(invalid());
        }
        let pages = pages.saturating_add(range.pages);
        let bytes = bytes.saturating_add(range.canonical_bytes);
        let staged_sequence = range.anchor.position.sequence;
        if staged_sequence < goal.position.sequence {
            *staging = Some(CatchUp { base, pointer, from, required: required.filter(|a| a.position.sequence > staged_sequence),
                goal, start, pages, bytes });
            return Ok(Some(Json::object().set("state", Json::str("CATCHING_UP"))
                .set("staged_sequence", Json::int(staged_sequence as i64))
                .set("target_sequence", Json::int(goal.position.sequence as i64))));
        }
        if range.anchor != goal || staged_sequence < self.pin.admitted_sequence() { return Err(invalid()); }
        range.events = usize::try_from(goal.position.sequence - start).map_err(|_| invalid())?;
        range.pages = pages;
        range.canonical_bytes = bytes;
        self.write_verified(&base, &range, pointer.as_ref(), from, start).map(Some)
    }

    fn write_verified(
        &self,
        base: &Base,
        range: &Range,
        pointer: Option<&Pointer>,
        from: Option<Slot>,
        start: u64,
    ) -> Result<Json> {
        let current_generation = pointer
            .and_then(|p| p.current)
            .map_or(0, |slot| slot.generation);
        let generation = current_generation
            .checked_add(1)
            .filter(|value| *value <= i64::MAX as u64)
            .ok_or(EconError::Overflow("economic checkpoint generation"))?;
        let body = seal(
            Json::object()
                .set("schema", Json::str(IMAGE))
                .set("scope", self.scope.clone())
                .set("generation", Json::int(generation as i64))
                .set("anchor", range.anchor.to_json())
                .set(
                    "observed_head",
                    Json::object()
                        .set("epoch", Json::int(range.head.epoch as i64))
                        .set("sequence", Json::int(range.head.sequence as i64))
                        .set("event_id", Json::str(range.head.event_id.hex())),
                )
                .set("prior_horizon", base.horizon.map_or(Json::Null, Json::int))
                .set("witnessed_account", Json::Bool(base.witnessed_account))
                .set("identity_coverage", base.identity_coverage.clone())
                .set("order_proofs", base.order_proofs.to_json())
                .set("image", base.core.compact_recovery_image()?),
        );
        let bytes = body.canonical_bytes();
        if bytes.len() > self.options.image_bytes {
            return Err(EconError::LimitExceeded {
                rule: "economic_checkpoint_image_bytes",
                limit: self.options.image_bytes.to_string(),
                observed: bytes.len().to_string(),
            });
        }
        drop(body);
        // Validate the parser's actual limits before committing either path.
        Json::parse_persisted_economic_state(std::str::from_utf8(&bytes).map_err(|_| invalid())?)?;
        let slot = Slot {
            index: from.map_or(0, |old| 1 - old.index),
            generation,
            bytes: bytes.len(),
            digest: Digest::of(&bytes),
            anchor: range.anchor,
        };
        // A private catch-up can span many wakes. Preserve the verified predecessor,
        // including when recovery had to use the previous slot.
        if let Some(old) = from {
            let prior = read(&self.slot_path(old.index), old.bytes)?.ok_or_else(invalid)?;
            if prior.len() != old.bytes || Digest::of(&prior) != old.digest { return Err(invalid()); }
        }
        self.check_pointer()?;
        if pointer.is_none() {
            // A generation-zero pointer distinguishes an orphan first slot from
            // disappearance of an already published pointer.
            self.save_pointer(&Pointer::default())?;
        }
        jsonutil::save_bytes_durable(&self.slot_path(slot.index), &bytes)?;
        if read(&self.slot_path(slot.index), slot.bytes)?.as_deref() != Some(bytes.as_slice()) {
            return Err(invalid());
        }
        self.save_pointer(&Pointer {
            current: Some(slot),
            previous: from,
        })?;
        if let Some(policy) = self.options.eviction {
            // The handoff to the live owner follows a fresh read of the installed
            // slot and of its committed pointer. Neither the staged image nor a
            // writer's success indication alone grants permission to remove an order.
            if read(&self.slot_path(slot.index), slot.bytes)?.as_deref() != Some(bytes.as_slice())
                || self.load_pointer()?.and_then(|p| p.current).is_none_or(|read|
                    read.digest != slot.digest || read.generation != generation || read.anchor != slot.anchor) {
                return Err(invalid());
            }
            let floor = if policy.generations == 1 { Some(range.anchor.position.sequence) }
                else { from.map(|old| old.anchor.position.sequence) };
            let approved = base.order_proofs.rows.iter().filter(|fact|
                fact.uint_field::<u64>("release_sequence").is_ok_and(|seq| floor.is_some_and(|prior| seq <= prior))
                && fact.int_field("release_logical_ns").is_ok_and(|ts| base.horizon.is_some_and(|now|
                    now.checked_sub(ts).is_some_and(|age| age >= policy.age_ns))))
                .filter_map(|fact| {
                    let (order, _, _, _) = base.core.local_unsent_identity(fact.str_field("decision_key").ok()?)?;
                    let order_bytes = order.to_state_json().canonical_bytes().len();
                    let proof = fact.clone().set("generation", Json::int(generation as i64))
                    .set("slot_digest", Json::str(slot.digest.hex())).set("anchor", range.anchor.to_json())
                    .set("identity_coverage", base.identity_coverage.clone()).set("scope", self.scope.clone())
                    .set("account", Json::str(base.core.config().descriptor.account.as_str()));
                    let bytes = order_bytes.checked_add(proof.canonical_bytes().len())?.checked_add(96)?;
                    Some(proof.set("retirement_bytes", Json::int(bytes as i64)))
                }).collect();
            *self.approved.lock().map_err(|_| invalid())? = approved;
        }
        Ok(
            Json::object()
                .set("state", Json::str("PUBLISHED"))
                .set("generation", Json::int(generation as i64))
                .set("anchor", range.anchor.to_json())
                .set("durable_seen", Json::int(range.head.sequence as i64))
                .set("base_sequence", Json::int(start as i64))
                .set("pages", Json::int(range.pages as i64))
                .set("events", Json::int(range.events as i64))
                .set(
                    "canonical_tail_bytes",
                    Json::int(range.canonical_bytes as i64),
                )
                .set("proved_local_unsent_orders", Json::int(base.order_proofs.rows.len() as i64))
                .set("image_bytes", Json::int(slot.bytes as i64)),
        )
    }

    pub(crate) fn spawn(self, opening: EconomicCore) -> Result<Publisher> {
        let (wake, waiter) = mpsc::sync_channel::<()>(1);
        let eviction = self.options.eviction;
        let approved = Arc::clone(&self.approved);
        let status = Arc::new(Mutex::new(
            Json::object().set("state", Json::str("WAITING")),
        ));
        let shared = Arc::clone(&status);
        let history_generation = self.pin.generation();
        let proof = Arc::new(Mutex::new(self.pin.anchor));
        let worker_proof = Arc::clone(&proof);
        let handle = thread::Builder::new()
            .name("economic-checkpoint".into())
            .spawn(move || {
                let mut connection = None;
                let mut idle_at = None;
                let mut staging = None;
                while let Ok(final_wake) = match waiter.recv_timeout(self.options.cadence) {
                    Ok(()) => Ok(true),
                    Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
                    Err(error) => Err(error),
                } {
                    let observed = match worker_proof.lock() {
                        Ok(proof) => *proof,
                        Err(_) => break,
                    };
                    if observed.position.sequence == 0 || (!final_wake && idle_at == Some(observed)) {
                        continue;
                    }
                    let result = (|| {
                        if connection.is_none() {
                            connection = Some(PgConnection::connect(&self.recovery.pg).map_err(
                                |error| {
                                    EconError::InvalidInput(format!(
                                        "economic publisher PG: {error}"
                                    ))
                                },
                            )?);
                        }
                        self.publish(
                            connection.as_mut().expect("connected publisher"),
                            &opening,
                            observed,
                            final_wake,
                            &mut staging,
                        )
                    })();
                    let Ok(mut latest) = shared.lock() else { break };
                    match result {
                        Ok(Some(update)) => {
                            *latest = update;
                            // An intermediate publication must be allowed to catch up.
                            idle_at = None;
                        }
                        Ok(None) => idle_at = Some(observed),
                        Err(error) => {
                            staging = None;
                            if let Ok(mut pending) = self.approved.lock() { pending.clear(); }
                            idle_at = None;
                            connection = None;
                            *latest = Json::object()
                                .set("state", Json::str("FAILED"))
                                .set("reason", Json::str(error.to_string()));
                        }
                    }
                }
            })
            .map_err(|error| {
                EconError::InvalidInput(format!("economic checkpoint worker: {error}"))
            })?;
        Ok(Publisher {
            eviction, approved,
            wake: Some(wake),
            handle: Some(handle),
            status,
            proof,
            history_generation,
        })
    }
}

pub(crate) struct Publisher {
    eviction: Option<Eviction>,
    approved: Arc<Mutex<std::collections::VecDeque<Json>>>,
    wake: Option<mpsc::SyncSender<()>>,
    handle: Option<JoinHandle<()>>,
    status: Arc<Mutex<Json>>,
    proof: Arc<Mutex<Anchor>>,
    history_generation: Digest,
}

impl Publisher {
    pub(crate) fn take_retirement_batch(&self) -> Option<(Eviction, Vec<Json>)> {
        let policy = self.eviction?;
        let mut pending = self.approved.try_lock().ok()?;
        let count = pending.len().min(policy.orders);
        if count == 0 { return None; }
        Some((policy, pending.drain(..count).collect()))
    }
    pub(crate) fn note_durable(
        &self,
        frame: &Json,
        verified: &myrmeon_core::event::JournalAck,
        sequence: u64,
    ) {
        let proof = frame.get("journal_prefix_anchor").and_then(|value| Anchor::from_json(value).ok());
        let generation = frame.get("history_generation").and_then(Json::as_str)
            .and_then(|value| Digest::parse_hex(value).ok());
        let Some(proof) = proof.filter(|proof| {
            verified.durable_prefix == sequence && proof.position.sequence == sequence
                && proof.position.event_id == verified.verified_digest && proof.position.epoch <= verified.epoch
        }) else { return };
        if generation == Some(self.history_generation) {
            if let Ok(mut known) = self.proof.lock() {
                if known.position.sequence < sequence {
                    *known = proof;
                }
            }
        }
    }

    pub(crate) fn wake(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.try_send(());
        }
    }

    pub(crate) fn status(&self) -> Json {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or(Json::Null)
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.wake.take();
        if let Some(thread) = self.handle.take() {
            let _ = thread.join();
        }
    }
}
