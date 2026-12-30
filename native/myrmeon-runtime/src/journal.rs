//! Independent Rust Journal: receives the economic stream over IPC and makes it durable
//! in PostgreSQL. Tracks per-stream P/R/D watermarks; the Journal never sends orders.
//!
//! # One logical economic stream across runtime epochs (R02)
//!
//! The Trading Service increments its runtime `epoch` on every start, but the economic
//! sequence is one continuous logical stream: after recovery the new epoch continues at
//! the prior absolute durable prefix `D + 1`. The Journal therefore treats the sequence
//! numbers as **absolute** for the whole stream:
//!
//! - On a new epoch for an existing `stream_id` the stream base is the maximum
//!   `durable_prefix` over all existing epochs; the first accepted sequence is `base+1`.
//! - Every `(stream_id, epoch)` watermark row (`journal_streams.durable_prefix`) stores
//!   the absolute durable prefix, never a per-epoch `1..N` value.
//! - ACK `received_prefix` / `durable_prefix` are absolute, and `durable_prefix` can
//!   never move backwards (a new epoch keeps `D` unchanged until it durably advances).
//! - Digest conflicts, sequence regressions below `D`, and stale epochs are rejected; a
//!   received gap is buffered exactly as before (D only advances over a contiguous run).
//!
//! Epoch 1 keeps the previous behaviour: base 0 and first sequence 1.

#[path = "journal_prefix.rs"]
pub(crate) mod prefix;

#[path = "journal_order_identity.rs"]
mod order_identity;
#[path = "journal_paper_namespace.rs"]
pub(crate) mod paper_namespace;
#[path = "journal_archive.rs"]
mod archive;
pub(crate) use archive::{archived_order, was_order_archived, ArchivedOrderKey};
pub(crate) use order_identity::{prove_order_identities_at_anchor, OrderIdentityClaim, OrderIdentityScope};

use crate::jsonutil;
use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{DomainEvent, JournalAck};
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::durable::DurableLog;
use myrmeon_platform::ipc::{bind, handshake_server, read_frame, set_timeouts, write_frame};
use myrmeon_platform::pg::{self, PgConfig, PgConnection};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct JournalConfig {
    pub bind: String,
    pub token: String,
    pub boot_file: PathBuf,
    pub state_dir: PathBuf,
    pub ready_file: PathBuf,
    pub pg: PgConfig,
    pub max_received: usize,
    /// Additive durable identity index (contract §06b). Default **disabled**.
    pub identity_index: IdentityIndexConfig,
    pub rolling_prefix: bool,
}

impl JournalConfig {
    pub fn load(path: &Path) -> Result<JournalConfig> {
        let value = jsonutil::load(path)?;
        let pg = jsonutil::object(&value, "pg")?;
        Ok(JournalConfig {
            bind: jsonutil::string(&value, "bind")?,
            token: jsonutil::string(&value, "token")?,
            boot_file: PathBuf::from(jsonutil::string(&value, "boot_file")?),
            state_dir: PathBuf::from(jsonutil::string(&value, "state_dir")?),
            ready_file: PathBuf::from(jsonutil::string(&value, "ready_file")?),
            pg: PgConfig {
                host: jsonutil::string(pg, "host")?,
                port: jsonutil::int(pg, "port")? as u16,
                user: jsonutil::string(pg, "user")?,
                password: jsonutil::string(pg, "password")?,
                database: jsonutil::string(pg, "database")?,
                application_name: "myrmeon-c-journal".into(),
                connect_timeout_ms: 5_000,
            },
            max_received: value.config_integer_in("max_received", 0, i64::MAX)?.unwrap_or(200000) as usize,
            identity_index: IdentityIndexConfig::from_journal_json(&value)?,
            rolling_prefix: value.config_bool("rolling_prefix")?.unwrap_or(false),
        })
    }
}

/// Per-stream journal state. Sequence numbers and watermarks are absolute for the single
/// logical economic stream; `epoch` is only the runtime generation that produces them.
struct StreamState {
    epoch: u64,
    /// Absolute durable prefix the current epoch started from.
    base: u64,
    base_digest: Digest,
    /// Received (accepted, possibly not yet durable) events of the current epoch, keyed by
    /// absolute sequence.
    received: BTreeMap<u64, (Digest, DomainEvent)>,
    /// Absolute durable prefix; never moves backwards.
    durable: u64,
    durable_digest: Digest,
    local: Option<DurableLog>,
    /// Identity-index coverage of this stream when the additive index is enabled.
    identity: Option<IdentityIndexState>,
    prefix: Option<prefix::Chain>,
}

impl StreamState {
    fn new(epoch: u64, base: u64, base_digest: Digest) -> StreamState {
        StreamState {
            epoch,
            base,
            base_digest,
            received: BTreeMap::new(),
            durable: base,
            durable_digest: base_digest,
            local: None,
            identity: None,
            prefix: None,
        }
    }

    fn received_prefix(&self) -> u64 {
        // This implementation ACKs only after the prefix is committed in PostgreSQL.
        self.durable
    }

    fn advance_durable(&mut self) {
        while let Some((digest, _)) = self.received.remove(&(self.durable + 1)) {
            self.durable += 1;
            self.durable_digest = digest;
        }
    }

    /// Switch to a newer runtime epoch, keeping the absolute durable prefix monotone.
    fn switch_epoch(&mut self, load: StreamLoad) {
        let base = load.base.max(self.durable);
        let base_digest = if base == self.durable {
            self.durable_digest
        } else {
            load.base_digest
        };
        let local = self.local.take();
        let mut next = StreamState::new(load.epoch, base, base_digest);
        next.received = load.received;
        next.durable = load.durable.max(base);
        next.durable_digest = if load.durable >= base {
            load.durable_digest
        } else {
            base_digest
        };
        next.local = local;
        next.identity = load.identity;
        next.prefix = load.prefix;
        next.advance_durable();
        *self = next;
    }
}

/// State needed to serve an append for one stream/epoch, loaded from the absolute
/// per-(stream, epoch) watermark rows plus the current epoch's event rows.
#[derive(Debug)]
struct StreamLoad {
    epoch: u64,
    base: u64,
    base_digest: Digest,
    durable: u64,
    durable_digest: Digest,
    received: BTreeMap<u64, (Digest, DomainEvent)>,
    identity: Option<IdentityIndexState>,
    prefix: Option<prefix::Chain>,
}

pub(crate) fn ensure_schema(pg: &mut PgConnection) -> Result<()> {
    pg.simple_query(
        "CREATE SCHEMA IF NOT EXISTS myrmeon_journal;\
         CREATE TABLE IF NOT EXISTS myrmeon_journal.journal_events (\
             stream_id text NOT NULL,\
             epoch bigint NOT NULL,\
             sequence bigint NOT NULL,\
             event_id text NOT NULL,\
             event_type text NOT NULL,\
             payload jsonb NOT NULL,\
             logical_run text NOT NULL,\
             auth_generation bigint NOT NULL,\
             financial_revision bigint NOT NULL,\
             recorded_at timestamptz NOT NULL DEFAULT now(),\
             PRIMARY KEY (stream_id, epoch, sequence)\
         );\
         CREATE TABLE IF NOT EXISTS myrmeon_journal.journal_streams (\
             stream_id text NOT NULL,\
             epoch bigint NOT NULL,\
             PRIMARY KEY (stream_id, epoch),\
             durable_prefix bigint NOT NULL,\
             durable_digest text NOT NULL,\
             updated_at timestamptz NOT NULL DEFAULT now()\
         );\
         CREATE TABLE IF NOT EXISTS myrmeon_journal.paper_namespace_owners (\
             namespace_digest text PRIMARY KEY,\
             stream_id text NOT NULL UNIQUE,\
             owner_digest text NOT NULL,\
             requires_range boolean NOT NULL\
         );",
    )
    .map_err(|e| EconError::InvalidInput(format!("pg schema: {e}")))?;
    Ok(())
}

fn load_watermarks(
    pg: &mut PgConnection,
    stream_id: &str,
) -> Result<Vec<(u64, u64, Digest)>> {
    let sql = format!(
        "SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY epoch",
        pg::quote_literal(stream_id)
    );
    let rows = pg
        .simple_query(&sql)
        .map_err(|e| EconError::InvalidInput(format!("pg load stream: {e}")))?;
    rows.iter().map(|row| parse_watermark(row)).collect()
}

fn parse_watermark(row: &[Option<String>]) -> Result<(u64, u64, Digest)> {
    let field = |index: usize| row.get(index).and_then(Option::as_deref);
    let invalid = || EconError::Conflict { what: "invalid Journal watermark fields" };
    let epoch = field(0).and_then(|text| text.parse().ok()).ok_or_else(invalid)?;
    let prefix = field(1).and_then(|text| text.parse().ok()).ok_or_else(invalid)?;
    let digest = Digest::parse_hex(field(2).ok_or_else(invalid)?)?;
    if epoch == 0 || ((prefix == 0) != (digest == Digest::ZERO)) {
        return Err(invalid());
    }
    Ok((epoch, prefix, digest))
}

/// Load the state needed to serve `incoming_epoch` for a stream.
///
/// Returns `Ok(None)` when `incoming_epoch` is older than the highest persisted epoch
/// (a stale runtime generation that must be rejected, never served). Epoch 1 and a
/// stream with no watermark rows have base 0. A resumable epoch's received rows must be
/// contiguous from the prior epochs' maximum durable prefix, and its watermark must have
/// a matching event row exactly as before.
#[cfg(test)]
fn load_stream(
    pg: &mut PgConnection, stream_id: &str, incoming_epoch: u64, identity: &IdentityIndexConfig,
) -> Result<Option<StreamLoad>> {
    load_stream_with_prefix(pg, stream_id, incoming_epoch, identity, None)
}

fn load_stream_with_prefix(
    pg: &mut PgConnection,
    stream_id: &str,
    incoming_epoch: u64,
    identity: &IdentityIndexConfig,
    prefix_dir: Option<&Path>,
) -> Result<Option<StreamLoad>> {
    // A previous connection may have lost its reply while its backend was still
    // finishing COMMIT. Take the same database transaction lock as append BEFORE
    // reading D. A process-local mutex alone cannot fence that old backend.
    // READ COMMITTED deliberately obtains a new snapshot for the SELECT after the
    // lock wait, even if this database role has a different default isolation level.
    let result = (|| {
        pg.simple_query(&stream_transaction_start(stream_id))
            .map_err(|e| EconError::InvalidInput(format!("pg load stream lock: {e}")))?;
        let chain = match prefix_dir {
            Some(directory) => prefix::load(pg, directory, stream_id)?,
            None => None,
        };
        let loaded = load_stream_locked(pg, stream_id, incoming_epoch, chain)?;
        let loaded = match loaded {
            Some((mut load, needs_watermark)) => {
                let before = load.durable;
                while let Some((digest, _)) = load.received.remove(&(load.durable + 1)) {
                    load.durable += 1;
                    load.durable_digest = digest;
                }
                if load.prefix.is_some() && load.durable != before {
                    return Err(EconError::Conflict {
                        what: "rolling Journal prefix cannot advance without the committed chain",
                    });
                }
                if needs_watermark || load.durable != before {
                    // Epoch adoption and commit-then-reply-loss repair are part of
                    // this same locked transaction, never a second/nested BEGIN.
                    let mut sql = watermark_sql(stream_id, load.epoch, load.durable, &load.durable_digest);
                    if let Some(chain) = load.prefix {
                        sql.push_str(&chain.watermark_sql(stream_id, load.epoch));
                    }
                    pg.simple_query(&sql)
                        .map_err(|e| EconError::InvalidInput(format!("pg load stream watermark: {e}")))?;
                }
                if identity.enabled {
                    load.identity = Some(load_identity_state(
                        pg,
                        identity,
                        stream_id,
                        load.durable,
                        &load.durable_digest,
                    )?);
                }
                Some(load)
            }
            None => None,
        };
        pg.simple_query("COMMIT")
            .map_err(|e| EconError::InvalidInput(format!("pg load stream commit: {e}")))?;
        Ok(loaded)
    })();
    if result.is_err() {
        let _ = pg.simple_query("ROLLBACK");
    }
    result
}

/// Caller holds the stream's PostgreSQL transaction advisory lock.
fn load_stream_locked(
    pg: &mut PgConnection,
    stream_id: &str,
    incoming_epoch: u64,
    chain: Option<prefix::Chain>,
) -> Result<Option<(StreamLoad, bool)>> {
    let watermarks = if chain.is_some() {
        // The rolling verifier has already proved monotone watermarks through the head.
        // Only the current and immediately preceding epoch can affect the append base.
        let sql = format!("SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams \
            WHERE stream_id = {} ORDER BY epoch DESC LIMIT 2", pg::quote_literal(stream_id));
        pg.simple_query_bounded(&sql, pg::QueryBudget::SMALL)
            .map_err(|error| EconError::InvalidInput(format!("pg load Journal head watermarks: {error}")))?
            .iter().map(|row| parse_watermark(row)).collect::<Result<Vec<_>>>()?
    } else {
        load_watermarks(pg, stream_id)?
    };
    if let Some(highest) = watermarks.iter().map(|(epoch, _, _)| *epoch).max() {
        if incoming_epoch < highest {
            return Ok(None);
        }
    }
    // The absolute base of this epoch is the maximum durable prefix over prior epochs.
    let base_row = watermarks
        .iter()
        .copied()
        .filter(|(epoch, _, _)| *epoch < incoming_epoch)
        .max_by_key(|row| (row.1, row.0));
    let (base, base_digest) = base_row
        .map(|(_, prefix, digest)| (prefix, digest))
        .unwrap_or((0, Digest::ZERO));
    if let Some((base_epoch, base_prefix, base_digest)) = base_row.filter(|_| chain.is_none()) {
        if base_prefix > 0 {
            // The absolute base is only trustworthy if its event row still exists and
            // matches the recorded digest; otherwise the stream's durable history was
            // tampered with/reset and must fail closed (a recovery would reject it too).
            let check_sql = format!(
                "SELECT 1 FROM myrmeon_journal.journal_events WHERE stream_id = {} AND epoch <= {} AND sequence = {} AND event_id = {} LIMIT 1",
                pg::quote_literal(stream_id),
                base_epoch,
                base_prefix,
                pg::quote_literal(&base_digest.hex())
            );
            let found = pg
                .simple_query(&check_sql)
                .map_err(|e| EconError::InvalidInput(format!("pg load stream base: {e}")))?;
            if found.is_empty() {
                return Err(EconError::Conflict {
                    what: "prior epoch durable watermark has no matching event row",
                });
            }
        }
    }
    let current = watermarks.iter().find(|(epoch, _, _)| *epoch == incoming_epoch);
    let (durable, digest) = current.map(|(_, d, id)| (*d, *id)).unwrap_or((base, base_digest));
    if durable < base || (durable == base && digest != base_digest) {
        return Err(EconError::Conflict { what: "journal epoch watermark regressed" });
    }
    let filter = format!("stream_id={} AND epoch={}", pg::quote_literal(stream_id), incoming_epoch);
    if chain.is_some() {
        // The sealed admission covers earlier bodies and the rolling verifier has
        // checked every newly durable row above it under this same stream lock.
        // The only extra check is for rows that intrude into this epoch's base.
        let overlapping = pg.simple_query_bounded(
            &format!("SELECT 1 FROM myrmeon_journal.journal_events WHERE {filter} AND sequence <= {base} LIMIT 1"),
            pg::QueryBudget::SMALL,
        ).map_err(|error| EconError::InvalidInput(format!("pg verify epoch start: {error}")))?;
        if !overlapping.is_empty() {
            return Err(EconError::Conflict { what: "journal epoch contains a prior prefix row" });
        }
    } else {
        // Legacy streams retain their full scalar validation until admitted.
        let checked = pg.simple_query(&format!(
            "SELECT COUNT(*) FILTER (WHERE sequence <= {base}), COUNT(*) FILTER (WHERE sequence > {base}),
             MAX(event_id) FILTER (WHERE sequence = {durable}) FROM myrmeon_journal.journal_events
             WHERE {filter} AND sequence <= {durable}"))
            .map_err(|error| EconError::InvalidInput(format!("pg verify durable prefix: {error}")))?;
        let row = checked.first().ok_or(EconError::Conflict { what: "missing journal prefix evidence" })?;
        if row[0].as_deref() != Some("0") || row[1].as_deref() != Some(&(durable-base).to_string())
            || (durable > base && row[2].as_deref() != Some(&digest.hex())) {
            return Err(EconError::Conflict { what: "journal durable prefix has missing or conflicting rows" });
        }
    }
    let received = load_received(pg, stream_id, incoming_epoch, durable)?;
    Ok(Some((StreamLoad { epoch:incoming_epoch, base, base_digest, durable,
        durable_digest:digest, received, identity: None, prefix: chain }, current.is_none())))
}

fn load_received(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    durable: u64,
) -> Result<BTreeMap<u64, (Digest, DomainEvent)>> {
    load_received_range(pg, stream_id, epoch, durable, None)
}

fn load_received_range(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    durable: u64,
    through: Option<u64>,
) -> Result<BTreeMap<u64, (Digest, DomainEvent)>> {
    let upper = through.map_or(String::new(), |end| format!(" AND sequence <= {end}"));
    let sql = format!(
        "SELECT sequence, event_id, payload::text FROM myrmeon_journal.journal_events WHERE stream_id = {} AND epoch = {} AND sequence > {}{upper} ORDER BY sequence",
        pg::quote_literal(stream_id), epoch, durable
    );
    let rows = pg
        .simple_query(&sql)
        .map_err(|e| EconError::InvalidInput(format!("pg load events: {e}")))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let bad = || EconError::Conflict { what: "invalid persisted Journal event" };
        let sequence=row[0].as_ref().and_then(|s|s.parse::<u64>().ok()).ok_or_else(bad)?;
        let event_id=Digest::parse_hex(row[1].as_deref().ok_or_else(bad)?)?;
        let event=DomainEvent::from_json(&Json::parse(row[2].as_deref().ok_or_else(bad)?)?)?;
        if event.event_id!=event_id || event.sequence!=sequence || event.stream_epoch!=epoch {
            return Err(bad());
        }
        out.insert(sequence, (event_id, event));
    }
    Ok(out)
}

/// Deterministic, server-owned advisory key; no process-random Rust hashing.
/// Collisions only serialize two streams conservatively: all rows are still
/// selected by the original full stream_id/epoch/sequence keys.
fn stream_transaction_start(stream_id: &str) -> String {
    format!(
        "BEGIN ISOLATION LEVEL READ COMMITTED; SELECT pg_advisory_xact_lock(hashtextextended({}, 0));",
        pg::quote_literal(&format!("myrmeon-journal-stream/1:{stream_id}"))
    )
}

#[cfg(test)]
fn persist_batch(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    events: &[DomainEvent],
    durable: u64,
    digest: &Digest,
    identity: Option<(&IdentityIndexConfig, &IdentityIndexState)>,
) -> Result<Option<IdentityIndexState>> {
    persist_batch_with_prefix(pg, stream_id, epoch, events, durable, digest, identity, None)
}

fn persist_batch_with_prefix(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    events: &[DomainEvent],
    durable: u64,
    digest: &Digest,
    identity: Option<(&IdentityIndexConfig, &IdentityIndexState)>,
    prefix: Option<&(prefix::Chain, String)>,
) -> Result<Option<IdentityIndexState>> {
    let mut prefix = prefix.map_or(AppendPrefix::Disabled, AppendPrefix::PreviouslyReceived);
    persist_journal_batch(pg, stream_id, epoch, events, durable, digest, identity, &mut prefix)
}

/// A contiguous batch binds the rolling hash to the exact bytes in its INSERT.
/// Closing a prior gap also has to bind rows already stored by earlier appends.
enum AppendPrefix<'a> {
    Disabled,
    PreviouslyReceived(&'a (prefix::Chain, String)),
    Contiguous { chain: prefix::Chain, guard: String },
}

impl AppendPrefix<'_> {
    fn chain(&self) -> Option<prefix::Chain> {
        match self {
            Self::Disabled => None,
            Self::PreviouslyReceived((chain, _)) | Self::Contiguous { chain, .. } => Some(*chain),
        }
    }
}

fn persist_journal_batch(
    pg: &mut PgConnection, stream_id: &str, epoch: u64, events: &[DomainEvent], durable: u64,
    digest: &Digest, identity: Option<(&IdentityIndexConfig, &IdentityIndexState)>, prefix: &mut AppendPrefix<'_>,
) -> Result<Option<IdentityIndexState>> {
    if events.is_empty() { return Ok(None); }
    if events.iter().any(archive::is_archive_event) && (identity.is_none() || matches!(prefix, AppendPrefix::Disabled)) {
        return Err(EconError::Conflict { what: "order archive requires enabled Journal identity and prefix proofs" });
    }
    if let Some((config, previous)) = identity {
        debug_assert!(config.enabled);
        return append_identity_batch(pg, stream_id, epoch, events, durable, digest, previous, prefix)
            .map(Some);
    }
    let mut sql = stream_transaction_start(stream_id);
    for event in events { sql.push_str(&journal_event_insert_sql(stream_id, epoch, event, prefix)); }
    append_watermark_sql(&mut sql, stream_id, epoch, durable, digest, prefix)?;
    sql.push_str("COMMIT;");
    if let Err(error) = pg.simple_query(&sql) {
        let _ = pg.simple_query("ROLLBACK");
        return Err(EconError::InvalidInput(format!("pg append transaction: {error}")));
    }
    Ok(None)
}

fn append_watermark_sql(
    sql: &mut String, stream: &str, epoch: u64, durable: u64, digest: &Digest, prefix: &AppendPrefix<'_>,
) -> Result<()> {
    let chain = match prefix {
        AppendPrefix::Disabled => {
            sql.push_str(&watermark_sql(stream, epoch, durable, digest));
            return Ok(());
        }
        AppendPrefix::PreviouslyReceived((chain, extension)) => { sql.push_str(extension); chain }
        AppendPrefix::Contiguous { chain, guard } => { sql.push_str(guard); chain }
    };
    sql.push_str(&chain.committed_watermark_sql(stream, epoch, durable, digest)?);
    Ok(())
}

fn watermark_sql(stream_id: &str, epoch: u64, durable: u64, digest: &Digest) -> String {
    format!(
        "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest, updated_at) \
         VALUES ({}, {}, {}, {}, now()) \
         ON CONFLICT (stream_id, epoch) DO UPDATE SET durable_prefix = EXCLUDED.durable_prefix, durable_digest = EXCLUDED.durable_digest, updated_at = now();",
        pg::quote_literal(stream_id),
        epoch,
        durable,
        pg::quote_literal(&digest.hex())
    )
}

// -----------------------------------------------------------------------------------
// myrmeon-identity-index/1: additive durable identity index (contract §06b, default off)
// -----------------------------------------------------------------------------------
//
// The index is *additive*: its schema objects are created, written and read only when
// `JournalConfig.identity_index.enabled` is true. The disabled (default) path is exactly
// the legacy Journal: no schema objects, no extra SQL statement, no lookup, and full
// replay remains the economic authority.
//
// When enabled, each append is one identity transaction:
//   1. BEGIN + advisory stream lock + bounded read of the candidate identity keys already
//      stored for this stream;
//   2. equal-digest repeats are idempotent (no new row), different-digest repeats are a
//      durable CONFLICT that aborts the append and keeps the first proof position/digest;
//   3. the new identity rows, the per-stream coverage row bound to the durable Journal
//      head, the writer high-water rows, the journal_events rows and the journal_streams
//      watermark are written in ONE PostgreSQL transaction behind a coverage guard, so an
//      identity row can never commit without its journal event (or vice versa).
//
// `identity_rows.payload_digest` is always a full canonical fact/report/proposal/event
// digest, never a key-only hash. Every row also stores its establishing
// `(event_epoch,event_sequence,event_id)`; the exact evidence always remains in
// journal_events and is never duplicated here.

/// Semantic version of the additive identity index (contract §06b schema).
pub const IDENTITY_INDEX_VERSION: u32 = 1;
/// Version string published in evidence and used by the rollout/rollback gate.
pub const IDENTITY_INDEX_SCHEMA: &str = "myrmeon-identity-index/1";
/// Single source of truth for the additive DDL (sql/myrmeon-identity-index-1.up.sql).
const IDENTITY_INDEX_UP_SQL: &str = include_str!("../sql/myrmeon-identity-index-1.up.sql");
/// Explicit down migration reference; never executed automatically by the Journal.
pub const IDENTITY_INDEX_DOWN_SQL: &str = include_str!("../sql/myrmeon-identity-index-1.down.sql");

/// Count of identity-index SQL statements issued by this process. Evidence that the
/// disabled path issues none and that no normal-admission path issues any: only Journal
/// append/load/backfill/verify code in this module touches the counter.
static IDENTITY_INDEX_SQL_STATEMENTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub fn identity_index_sql_statement_count() -> u64 {
    IDENTITY_INDEX_SQL_STATEMENTS.load(std::sync::atomic::Ordering::SeqCst)
}

fn note_identity_sql_statements(statements: u64) {
    IDENTITY_INDEX_SQL_STATEMENTS.fetch_add(statements, std::sync::atomic::Ordering::SeqCst);
}

/// Stable fail-closed mapping for identity-index PostgreSQL errors.
fn identity_pg_error(context: &str, error: pg::PgError) -> EconError {
    EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: {context}: {error}"))
}

/// Opt-in configuration of the additive identity index.
///
/// Default **disabled**: before enabling, the operator must apply the additive schema,
/// backfill existing streams (`rebuild_identity_index`) and record the real multi-epoch
/// EXPLAIN/row/byte/append-latency evidence required by contract §06/§15. A stored
/// `index_version` differing from `required_version` fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityIndexConfig {
    pub enabled: bool,
    pub required_version: u32,
}

impl Default for IdentityIndexConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            required_version: IDENTITY_INDEX_VERSION,
        }
    }
}

impl IdentityIndexConfig {
    fn from_journal_json(value: &Json) -> Result<IdentityIndexConfig> {
        let Some(section) = value.config_object("identity_index")? else {
            return Ok(IdentityIndexConfig::default());
        };
        let enabled = section.config_bool("enabled")?.unwrap_or(false);
        let required_version = section
            .config_integer_in("required_version", 1, i32::MAX as i64)?
            .map(|version| version as u32)
            .unwrap_or(IDENTITY_INDEX_VERSION);
        Ok(IdentityIndexConfig {
            enabled,
            required_version,
        })
    }
}

fn identity_genesis_chain(stream_id: &str) -> Digest {
    Digest::of(format!("{IDENTITY_INDEX_SCHEMA}:genesis:{stream_id}").as_bytes())
}

/// Per-stream identity coverage state: generation + anchor + digest chain + row ordinal.
/// `initialized == false` means no `identity_meta` row exists yet (fresh stream only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdentityIndexState {
    pub(crate) index_version: u32,
    pub(crate) generation: u64,
    pub(crate) coverage_epoch: u64,
    pub(crate) coverage_sequence: u64,
    pub(crate) coverage_event_id: Digest,
    pub(crate) coverage_chain: Digest,
    pub(crate) row_ordinal: u64,
    pub(crate) initialized: bool,
}

impl IdentityIndexState {
    fn genesis(stream_id: &str) -> IdentityIndexState {
        IdentityIndexState {
            index_version: IDENTITY_INDEX_VERSION,
            generation: 1,
            coverage_epoch: 0,
            coverage_sequence: 0,
            coverage_event_id: Digest::ZERO,
            coverage_chain: identity_genesis_chain(stream_id),
            row_ordinal: 0,
            initialized: false,
        }
    }

    fn coverage_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
            .set("index_version", Json::int(self.index_version as i64))
            .set("generation", Json::int(self.generation as i64))
            .set("coverage_epoch", Json::int(self.coverage_epoch as i64))
            .set("coverage_sequence", Json::int(self.coverage_sequence as i64))
            .set("coverage_event_id", Json::str(self.coverage_event_id.hex()))
            .set("coverage_chain", Json::str(self.coverage_chain.hex()))
            .set("row_ordinal", Json::int(self.row_ordinal as i64))
    }
}

/// One identity row derived from a durable journal event, before ordinal/chain assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DerivedIdentityRow {
    class: &'static str,
    key_digest: Digest,
    payload_digest: Digest,
    key_text: Option<String>,
    order_ref: Option<String>,
    aux: Option<String>,
    // Stable scope of a native order across its distinct status reports. Existing
    // index rows retain their establishing report as the payload and chain evidence.
    venue_responsibility: Option<Digest>,
    event_epoch: u64,
    event_sequence: u64,
    event_id: Digest,
}

impl DerivedIdentityRow {
    fn matches_content(&self, prior_payload: Digest, prior_venue: Option<Digest>) -> bool {
        if self.class == "VENUE" {
            self.venue_responsibility.is_some_and(|scope| Some(scope) == prior_venue)
        } else {
            self.payload_digest == prior_payload
        }
    }

    fn chain_input(&self, previous: &Digest) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            previous.hex(),
            self.class,
            self.key_digest.hex(),
            self.payload_digest.hex(),
            self.event_epoch,
            self.event_sequence,
            self.event_id.hex()
        )
    }
}

fn derived_identity_row(
    class: &'static str,
    key_digest: Digest,
    payload_digest: Digest,
    key_text: Option<String>,
    order_ref: Option<String>,
    aux: Option<String>,
    event: &DomainEvent,
) -> DerivedIdentityRow {
    DerivedIdentityRow {
        class,
        key_digest,
        payload_digest,
        key_text,
        order_ref,
        aux,
        venue_responsibility: None,
        event_epoch: event.stream_epoch,
        event_sequence: event.sequence,
        event_id: event.event_id,
    }
}

fn venue_order_responsibility(event: &DomainEvent, report: &myrmeon_core::event::VenueReport) -> Option<Digest> {
    let order = event.order_ref?;
    if report.venue_order_id.is_empty() || report.client_order_id.is_empty() {
        return None;
    }
    Some(Digest::of_json(&Json::object()
        .set("schema", Json::str("myrmeon-venue-order-responsibility/1"))
        .set("venue", Json::str(report.venue.as_str()))
        .set("account", Json::str(report.account.as_str()))
        .set("instrument", Json::str(report.instrument.as_str()))
        .set("venue_order_id", Json::str(&report.venue_order_id))
        .set("client_order_id", Json::str(&report.client_order_id))
        .set("logical_order_id", Json::str(order.hex()))))
}

/// Derive every contractual identity class from one verified durable journal event.
///
/// Pure and deterministic: append, backfill and verify all use exactly this derivation.
/// Unknown/legacy payload shapes contribute no identity row (identity stays unknown, never
/// fabricated); the journal position (`EVENT`) identity is always derived.
fn derive_identity_rows(event: &DomainEvent) -> Result<Vec<DerivedIdentityRow>> {
    use myrmeon_core::core::decision_origin_digest;
    use myrmeon_core::event::{DecisionProposal, DomainEventType, TransportFact, VenueReport};
    use myrmeon_core::ids::NativeFillKey;

    let mut rows = Vec::with_capacity(4);
    let order_ref = event.order_ref.map(|id| id.hex());

    // Journal position identity: absolute (epoch, sequence) plus the full event identity.
    rows.push(derived_identity_row(
        "EVENT",
        order_identity::event_key(event.stream_epoch, event.sequence),
        event.event_id,
        Some(format!("{}:{}", event.stream_epoch, event.sequence)),
        order_ref.clone(),
        Some(event.event_type.as_str().to_string()),
        event,
    ));

    // DecisionKey + historical proposal/receipt identity.
    let decision_key_text = event.payload.str_field("decision_key").ok().map(str::to_string);
    let payload_digest = event
        .payload
        .str_field("payload_digest")
        .ok()
        .and_then(|hex| Digest::parse_hex(hex).ok());
    if let (Some(key_text), Some(payload_digest)) = (decision_key_text.as_ref(), payload_digest) {
        let key_digest =
            Digest::parse_hex(key_text).unwrap_or_else(|_| Digest::of(key_text.as_bytes()));
        let receipt_order_ref = event
            .payload
            .get("receipt")
            .and_then(|receipt| receipt.get("order_refs"))
            .and_then(Json::as_array)
            .and_then(|refs| refs.first())
            .and_then(|reference| reference.str_field("logical_order_id").ok())
            .map(str::to_string)
            .or_else(|| order_ref.clone());
        rows.push(derived_identity_row(
            "DECISION",
            key_digest,
            payload_digest,
            Some(key_text.clone()),
            receipt_order_ref,
            None,
            event,
        ));
        // Consumed trigger origin: one origin -> first decision key. Only a verified embedded
        // proposal derives it; a legacy record without that payload stays unproven.
        if let Some(proposal) = event
            .payload
            .get("original_proposal")
            .and_then(|raw| DecisionProposal::from_json(raw).ok())
        {
            rows.push(derived_identity_row(
                "ORIGIN",
                decision_origin_digest(&proposal),
                proposal.payload_digest(),
                Some(proposal.decision_key.as_string()),
                None,
                Some(proposal.strategy_instance.as_str().to_string()),
                event,
            ));
        }
    }

    match event.event_type {
        DomainEventType::OrderInstalled => {
            let order_id = event.payload.str_field("order_id").ok().map(str::to_string);
            let client_order_id = event
                .payload
                .str_field("client_order_id")
                .ok()
                .map(str::to_string);
            if let (Some(order_id), Some(client_order_id)) = (order_id, client_order_id) {
                if let Ok(key) = Digest::parse_hex(&order_id) {
                    rows.push(derived_identity_row(
                        "ORDER",
                        key,
                        event.payload_digest,
                        Some(order_id.clone()),
                        Some(order_id),
                        Some(client_order_id.clone()),
                        event,
                    ));
                }
                rows.push(derived_identity_row(
                    "CLIENT",
                    order_identity::client_key(&client_order_id),
                    event.payload_digest,
                    Some(client_order_id),
                    order_ref.clone(),
                    None,
                    event,
                ));
            }
        }
        DomainEventType::TransportInstalled => {
            if let Ok(fact) = TransportFact::from_json(&event.payload) {
                rows.push(derived_identity_row(
                    "TRANSPORT",
                    order_identity::transport_key(&fact.writer_id, fact.writer_sequence),
                    fact.content_digest(),
                    Some(format!("{}:{}", fact.writer_id, fact.writer_sequence)),
                    Some(fact.logical_order_id.hex()),
                    Some(fact.kind.as_str().to_string()),
                    event,
                ));
            }
        }
        DomainEventType::ConflictObserved => {
            rows.push(derived_identity_row(
                "CONFLICT",
                Digest::of_json(&event.payload),
                event.payload_digest,
                event.payload.get("code").and_then(Json::as_str).map(str::to_string),
                order_ref.clone(),
                None,
                event,
            ));
        }
        _ => {}
    }

    // Report / venue order / native fill identities from the canonical report payload.
    if let Some(report) = event
        .payload
        .get("report")
        .and_then(|raw| VenueReport::from_json(raw).ok())
    {
        let report_digest = report.report_digest();
        rows.push(derived_identity_row(
            "REPORT",
            report_digest,
            report_digest,
            Some(report.client_order_id.clone()),
            order_ref.clone(),
            Some(report.venue.as_str().to_string()),
            event,
        ));
        if let Some(responsibility) = venue_order_responsibility(event, &report) {
            let mut row = derived_identity_row(
                "VENUE",
                Digest::of_json(
                    &Json::object()
                        .set("schema", Json::str("myrmeon-venue-order-identity/1"))
                        .set("instrument", Json::str(report.instrument.as_str()))
                        .set("venue_order_id", Json::str(report.venue_order_id.clone())),
                ),
                report_digest,
                Some(report.venue_order_id.clone()),
                order_ref.clone(),
                Some(report.instrument.as_str().to_string()),
                event,
            );
            row.venue_responsibility = Some(responsibility);
            rows.push(row);
        }
        if let Some(native_trade_id) = report.native_trade_id.clone() {
            let fill = NativeFillKey {
                venue: report.venue.clone(),
                account: report.account.clone(),
                instrument: report.instrument.clone(),
                native_trade_id,
            };
            let fill_digest = fill.digest();
            rows.push(derived_identity_row(
                "FILL",
                fill_digest,
                report_digest,
                Some(fill.native_trade_id.clone()),
                order_ref,
                Some(report.instrument.as_str().to_string()),
                event,
            ));
        }
    }
    rows.extend(archive::derive_archive_rows(event)?);
    Ok(rows)
}

/// Writer high-water rows derived from actual-writer transport facts in the batch.
fn derive_identity_watermarks(event: &DomainEvent) -> Vec<(String, u64)> {
    use myrmeon_core::event::TransportFact;
    match TransportFact::from_json(&event.payload) {
        Ok(fact) => vec![(fact.writer_id, fact.writer_sequence)],
        Err(_) => Vec::new(),
    }
}

/// Candidate rows of one batch, de-duplicated by (class, key_digest). A same-key
/// different-payload pair inside one batch is a conflict proven by the first occurrence.
fn candidate_identity_rows<'a>(
    events: impl IntoIterator<Item = &'a DomainEvent>,
) -> Result<(Vec<DerivedIdentityRow>, BTreeMap<String, u64>)> {
    let mut candidates: Vec<DerivedIdentityRow> = Vec::new();
    let mut index: BTreeMap<(&'static str, Digest), usize> = BTreeMap::new();
    let mut watermarks: BTreeMap<String, u64> = BTreeMap::new();
    for event in events {
        for (writer, sequence) in derive_identity_watermarks(event) {
            let high = watermarks.entry(writer).or_insert(0);
            *high = (*high).max(sequence);
        }
        for row in derive_identity_rows(event)? {
            match index.get(&(row.class, row.key_digest)) {
                Some(first) => {
                    let first_row = &candidates[*first];
                    if !row.matches_content(first_row.payload_digest, first_row.venue_responsibility)
                        || (archive::is_archive_class(row.class)
                            && candidates[*first].event_id != row.event_id)
                    {
                        return Err(EconError::Conflict {
                            what: "myrmeon-identity-index/1 conflict inside one append batch",
                        });
                    }
                }
                None => {
                    index.insert((row.class, row.key_digest), candidates.len());
                    candidates.push(row);
                }
            }
        }
    }
    Ok((candidates, watermarks))
}

fn identity_sql_text(value: &Option<String>) -> String {
    match value {
        Some(text) => pg::quote_literal(text),
        None => "NULL".to_string(),
    }
}

fn journal_event_insert_sql(stream_id: &str, epoch: u64, event: &DomainEvent, prefix: &mut AppendPrefix<'_>) -> String {
    let payload = event.to_json().canonical_string();
    let (column, value) = if let AppendPrefix::Contiguous { chain, .. } = prefix {
        let hash = chain.advance_envelope(epoch, event, Digest::of(payload.as_bytes()));
        (", prefix_digest", format!(", '{}'", hash.hex()))
    } else { ("", String::new()) };
    format!(
        "INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision{column}) VALUES ({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {}{value});",
        pg::quote_literal(stream_id),
        epoch,
        event.sequence,
        pg::quote_literal(&event.event_id.hex()),
        pg::quote_literal(event.event_type.as_str()),
        pg::quote_literal(&payload),
        pg::quote_literal(event.logical_run.as_str()),
        event.auth_generation,
        event.financial_revision,
    )
}

/// Build the guarded write half after the existing rows were classified.
fn build_identity_write(
    stream_id: &str,
    epoch: u64,
    next_durable: u64,
    next_digest: &Digest,
    previous: &IdentityIndexState,
    candidates: &[DerivedIdentityRow],
    existing: &BTreeMap<(&'static str, Digest), (Digest, u64, u64)>,
    watermarks: &BTreeMap<String, u64>,
    events: &[DomainEvent],
    prefix: &mut AppendPrefix<'_>,
) -> Result<(String, IdentityIndexState)> {
    // Ordinals and the SHA-256 chain are assigned only to rows actually inserted, so the
    // stored row_ordinal sequence reconstructs the chain exactly (verify/backfill).
    let mut chain = previous.coverage_chain;
    let mut ordinal = previous.row_ordinal;
    let mut inserts = String::new();
    let mut inserted = 0usize;
    for row in candidates {
        if existing.contains_key(&(row.class, row.key_digest)) {
            continue;
        }
        ordinal += 1;
        chain = Digest::of(row.chain_input(&chain).as_bytes());
        if inserted > 0 {
            inserts.push(',');
        }
        inserts.push_str(&format!(
            "({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            pg::quote_literal(stream_id),
            pg::quote_literal(row.class),
            pg::quote_literal(&row.key_digest.hex()),
            pg::quote_literal(&row.payload_digest.hex()),
            identity_sql_text(&row.key_text),
            identity_sql_text(&row.order_ref),
            identity_sql_text(&row.aux),
            row.event_epoch,
            row.event_sequence,
            pg::quote_literal(&row.event_id.hex()),
            ordinal,
            pg::quote_literal(&chain.hex())
        ));
        inserted += 1;
    }

    let guard = if previous.initialized {
        format!(
            "DO $myrmeon_identity$ BEGIN IF NOT EXISTS (SELECT 1 FROM myrmeon_journal.identity_meta WHERE stream_id = {} AND index_version = {} AND generation = {} AND coverage_epoch = {} AND coverage_sequence = {} AND coverage_event_id = {} AND row_ordinal = {}) THEN RAISE EXCEPTION 'myrmeon-identity-index/1 coverage guard failed for stream %', {}; END IF; END $myrmeon_identity$;",
            pg::quote_literal(stream_id),
            previous.index_version,
            previous.generation,
            previous.coverage_epoch,
            previous.coverage_sequence,
            pg::quote_literal(&previous.coverage_event_id.hex()),
            previous.row_ordinal,
            pg::quote_literal(stream_id)
        )
    } else {
        format!(
            "DO $myrmeon_identity$ BEGIN IF EXISTS (SELECT 1 FROM myrmeon_journal.identity_meta WHERE stream_id = {}) THEN RAISE EXCEPTION 'myrmeon-identity-index/1 duplicate stream coverage for %', {}; END IF; END $myrmeon_identity$;",
            pg::quote_literal(stream_id),
            pg::quote_literal(stream_id)
        )
    };

    let mut sql = String::new();
    sql.push_str(&guard);
    if inserted > 0 {
        sql.push_str("INSERT INTO myrmeon_journal.identity_rows (stream_id, class, key_digest, payload_digest, key_text, order_ref, aux, event_epoch, event_sequence, event_id, row_ordinal, chain_digest) VALUES ");
        sql.push_str(&inserts);
        sql.push_str(" ON CONFLICT (stream_id, class, key_digest) DO NOTHING;");
    }
    if previous.initialized {
        sql.push_str(&format!(
            "UPDATE myrmeon_journal.identity_meta SET index_version = {}, coverage_epoch = {}, coverage_sequence = {}, coverage_event_id = {}, coverage_chain = {}, row_ordinal = {}, verified_at = now() WHERE stream_id = {} AND generation = {};",
            previous.index_version,
            epoch,
            next_durable,
            pg::quote_literal(&next_digest.hex()),
            pg::quote_literal(&chain.hex()),
            ordinal,
            pg::quote_literal(stream_id),
            previous.generation
        ));
    } else {
        sql.push_str(&format!(
            "INSERT INTO myrmeon_journal.identity_meta (stream_id, index_version, generation, coverage_epoch, coverage_sequence, coverage_event_id, coverage_chain, row_ordinal) VALUES ({}, {}, {}, {}, {}, {}, {}, {});",
            pg::quote_literal(stream_id),
            previous.index_version,
            previous.generation,
            epoch,
            next_durable,
            pg::quote_literal(&next_digest.hex()),
            pg::quote_literal(&chain.hex()),
            ordinal
        ));
    }
    for (writer, high_water) in watermarks {
        sql.push_str(&format!(
            "INSERT INTO myrmeon_journal.identity_watermarks (stream_id, kind, owner, high_water) VALUES ({}, 'WRITER', {}, {}) ON CONFLICT (stream_id, kind, owner) DO UPDATE SET high_water = GREATEST(myrmeon_journal.identity_watermarks.high_water, EXCLUDED.high_water);",
            pg::quote_literal(stream_id),
            pg::quote_literal(writer),
            high_water
        ));
    }
    for event in events {
        sql.push_str(&journal_event_insert_sql(stream_id, epoch, event, prefix));
    }
    append_watermark_sql(&mut sql, stream_id, epoch, next_durable, next_digest, prefix)?;
    sql.push_str("COMMIT;");
    Ok((
        sql,
        IdentityIndexState {
            index_version: previous.index_version,
            generation: previous.generation,
            coverage_epoch: epoch,
            coverage_sequence: next_durable,
            coverage_event_id: *next_digest,
            coverage_chain: chain,
            row_ordinal: ordinal,
            initialized: true,
        },
    ))
}

fn identity_class(name: &str) -> Result<&'static str> {
    Ok(match name {
        "EVENT" => "EVENT",
        "DECISION" => "DECISION",
        "ORIGIN" => "ORIGIN",
        "TRANSPORT" => "TRANSPORT",
        "CLIENT" => "CLIENT",
        "VENUE" => "VENUE",
        "ORDER" => "ORDER",
        "FILL" => "FILL",
        "REPORT" => "REPORT",
        "ARCHIVE" => "ARCHIVE",
        "ARCHIVED_ORDER" => "ARCHIVED_ORDER",
        "ARCHIVED_CLIENT" => "ARCHIVED_CLIENT",
        "REHYDRATED_ORDER" => "REHYDRATED_ORDER",
        "CONFLICT" => "CONFLICT",
        other => {
            return Err(EconError::InvalidInput(format!(
                "IDENTITY_INDEX_CORRUPT: unknown identity class {other}"
            )))
        }
    })
}

fn parse_identity_lookup_row(row: &[Option<String>]) -> Result<((&'static str, Digest), (Digest, u64, u64))> {
    let bad = || EconError::InvalidInput("IDENTITY_INDEX_CORRUPT: identity lookup row".into());
    let class = identity_class(row.first().and_then(Option::as_deref).ok_or_else(bad)?)?;
    let key_digest = Digest::parse_hex(row[1].as_deref().ok_or_else(bad)?)?;
    let payload_digest = Digest::parse_hex(row[2].as_deref().ok_or_else(bad)?)?;
    let epoch = row[3].as_deref().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    let sequence = row[4].as_deref().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    Ok(((class, key_digest), (payload_digest, epoch, sequence)))
}

/// Append everything for one Journal batch inside the identity transaction. Returns the new
/// coverage state or a durable conflict; the caller keeps its existing error/retire policy.
fn append_identity_batch(
    pg: &mut PgConnection,
    stream_id: &str,
    epoch: u64,
    events: &[DomainEvent],
    next_durable: u64,
    next_digest: &Digest,
    previous: &IdentityIndexState,
    prefix: &mut AppendPrefix<'_>,
) -> Result<IdentityIndexState> {
    let result = (|| {
        let invalid = || EconError::Conflict { what: "identity append durable range mismatch" };
        let count = next_durable.checked_sub(previous.coverage_sequence).ok_or_else(invalid)?;
        let mut durable: Vec<_> = events.iter().filter(|event| event.sequence <= next_durable).collect();
        let mut read = stream_transaction_start(stream_id);
        let stored;
        if (durable.len() as u64) < count {
            // Only a gap fill reads already received bodies. Ordinary contiguous appends
            // acquire the lock and classify existing keys in one database round trip.
            pg.simple_query(&read).map_err(|error| identity_pg_error("append lock", error))?;
            read.clear();
            stored = load_received_range(
                pg, stream_id, epoch, previous.coverage_sequence, Some(next_durable),
            )?;
            durable.extend(stored.values().map(|(_, event)| event));
        }
        durable.sort_unstable_by_key(|event| event.sequence);
        if durable.len() as u64 != count
            || durable.last().map_or(previous.coverage_event_id, |event| event.event_id) != *next_digest
            || durable.iter().enumerate().any(|(index, event)| {
                event.stream_epoch != epoch
                    || event.sequence != previous.coverage_sequence + 1 + index as u64
            })
        {
            return Err(invalid());
        }
        let (candidates, watermarks) = candidate_identity_rows(durable)?;
        let compare_venue_scope = candidates.iter().any(|row| row.class == "VENUE");
        if !candidates.is_empty() {
            let evidence = if compare_venue_scope {
                ", i.event_id, i.order_ref, CASE WHEN i.class = 'VENUE' THEN e.payload::text END
                 FROM myrmeon_journal.identity_rows i LEFT JOIN myrmeon_journal.journal_events e
                 ON i.class = 'VENUE' AND e.stream_id=i.stream_id AND e.epoch=i.event_epoch
                 AND e.sequence=i.event_sequence AND e.event_id=i.event_id"
            } else {
                " FROM myrmeon_journal.identity_rows i"
            };
            read.push_str(&format!(
                "SELECT i.class, i.key_digest, i.payload_digest, i.event_epoch, i.event_sequence{evidence} WHERE i.stream_id = {} AND (i.class, i.key_digest) IN (",
                pg::quote_literal(stream_id)
            ));
            for (index, row) in candidates.iter().enumerate() {
                if index > 0 {
                    read.push(',');
                }
                read.push_str(&format!(
                    "({}, {})",
                    pg::quote_literal(row.class),
                    pg::quote_literal(&row.key_digest.hex())
                ));
            }
            read.push_str(");");
        }
        let read_rows = pg.simple_query(&read)
            .map_err(|error| identity_pg_error("append identity read", error))?;
        note_identity_sql_statements(1 + (!candidates.is_empty()) as u64);
        let mut existing = BTreeMap::new();
        let mut venue_scopes = BTreeMap::new();
        for row in &read_rows {
            if row.len() == 1 {
                continue; // The advisory-lock SELECT returns one column.
            }
            if row.len() != if compare_venue_scope { 8 } else { 5 } {
                return Err(EconError::Conflict { what: "malformed durable identity append row" });
            }
            let (key, value) = parse_identity_lookup_row(row)?;
            if key.0 == "VENUE" {
                let bad = || EconError::Conflict { what: "durable venue order ownership lacks its establishing Journal report" };
                let original = DomainEvent::from_json(&Json::parse(row[7].as_deref().ok_or_else(bad)?)?)?;
                if original.event_id.hex() != row[5].as_deref().ok_or_else(bad)?
                    || original.stream_epoch != value.1 || original.sequence != value.2
                    || stream_id.strip_prefix("domain:").is_some_and(|domain| original.domain_id.as_str() != domain)
                {
                    return Err(bad());
                }
                let original_scope = derive_identity_rows(&original)?.into_iter().find(|evidence| {
                    evidence.class == "VENUE" && evidence.key_digest == key.1
                        && evidence.payload_digest == value.0 && evidence.order_ref == row[6]
                }).and_then(|evidence| evidence.venue_responsibility).ok_or_else(bad)?;
                venue_scopes.insert(key.1, original_scope);
            }
            existing.insert(key, value);
        }
        // Preserve the first durable fact on conflict. No identity or Journal row commits.
        for row in &candidates {
            if existing.get(&(row.class, row.key_digest))
                .is_some_and(|(first, epoch, sequence)| !row.matches_content(*first, venue_scopes.get(&row.key_digest).copied())
                    || (archive::is_archive_class(row.class)
                        && (*epoch != row.event_epoch || *sequence != row.event_sequence)))
            {
                return Err(EconError::Conflict {
                    what: "myrmeon-identity-index/1 durable conflict: same identity key with different payload digest",
                });
            }
        }
        let (write, next) = build_identity_write(
            stream_id, epoch, next_durable, next_digest, previous,
            &candidates, &existing, &watermarks, events, prefix,
        )?;
        pg.simple_query(&write)
            .map_err(|error| identity_pg_error("append identity write", error))?;
        note_identity_sql_statements(1);
        Ok(next)
    })();
    if result.is_err() {
        let _ = pg.simple_query("ROLLBACK");
    }
    result
}

/// Create the additive identity schema (only called when the config gate is enabled).
pub(crate) fn ensure_identity_schema(pg: &mut PgConnection) -> Result<()> {
    pg.simple_query(IDENTITY_INDEX_UP_SQL).map_err(|error| {
        EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: identity schema: {error}"))
    })?;
    note_identity_sql_statements(1);
    // Read-back proves the coverage objects (table + published view) are usable, not only
    // that the DDL text was accepted.
    pg.simple_query(
        "SELECT 1 FROM myrmeon_journal.identity_meta LIMIT 1; SELECT 1 FROM myrmeon_journal.identity_coverage LIMIT 1;",
    )
    .map_err(|error| {
        EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: identity schema: {error}"))
    })?;
    note_identity_sql_statements(2);
    Ok(())
}

/// Read the per-stream coverage row without comparing it to the durable head.
fn read_identity_coverage_row(
    pg: &mut PgConnection,
    stream_id: &str,
) -> Result<Option<IdentityIndexState>> {
    let sql = format!(
        "SELECT index_version, generation, coverage_epoch, coverage_sequence, coverage_event_id, coverage_chain, row_ordinal FROM myrmeon_journal.identity_meta WHERE stream_id = {}",
        pg::quote_literal(stream_id)
    );
    note_identity_sql_statements(1);
    let rows = pg.simple_query(&sql).map_err(|error| {
        EconError::InvalidInput(format!(
            "IDENTITY_INDEX_UNAVAILABLE: identity coverage read: {error}"
        ))
    })?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let corrupt = || EconError::InvalidInput("IDENTITY_INDEX_CORRUPT: coverage row is malformed".into());
    if row.len() != 7 {
        return Err(corrupt());
    }
    let field_u64 = |value: &Option<String>| value.as_deref().and_then(|v| v.parse::<u64>().ok());
    Ok(Some(IdentityIndexState {
        index_version: row[0]
            .as_deref()
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or_else(corrupt)?,
        generation: field_u64(&row[1]).ok_or_else(corrupt)?,
        coverage_epoch: field_u64(&row[2]).ok_or_else(corrupt)?,
        coverage_sequence: field_u64(&row[3]).ok_or_else(corrupt)?,
        coverage_event_id: Digest::parse_hex(row[4].as_deref().unwrap_or_default())?,
        coverage_chain: Digest::parse_hex(row[5].as_deref().unwrap_or_default())?,
        row_ordinal: field_u64(&row[6]).ok_or_else(corrupt)?,
        initialized: true,
    }))
}

/// Load and structurally verify the per-stream coverage row against the durable Journal
/// head. Missing/mismatched/corrupt coverage fails closed (no append is served).
fn load_identity_state(
    pg: &mut PgConnection,
    config: &IdentityIndexConfig,
    stream_id: &str,
    durable: u64,
    durable_digest: &Digest,
) -> Result<IdentityIndexState> {
    let Some(state) = read_identity_coverage_row(pg, stream_id)? else {
        if durable == 0 {
            return Ok(IdentityIndexState::genesis(stream_id));
        }
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_MISSING: stream {stream_id} has durable prefix {durable} but no identity coverage; run identity backfill before enabling the index"
        )));
    };
    if state.index_version != config.required_version {
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_VERSION_MISMATCH: stream {stream_id} requires identity index version {} but stored version is {}",
            config.required_version, state.index_version
        )));
    }
    if state.generation == 0
        || (durable == 0 && (state.coverage_sequence != 0 || state.coverage_event_id != Digest::ZERO))
    {
        return Err(EconError::InvalidInput(
            "IDENTITY_INDEX_CORRUPT: coverage generation/anchor is invalid".into(),
        ));
    }
    if state.coverage_sequence != durable || state.coverage_event_id != *durable_digest {
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_COVERAGE_MISMATCH: stream {stream_id} identity coverage {}:{} differs from durable head {durable}:{}",
            state.coverage_epoch,
            state.coverage_sequence,
            durable_digest.hex()
        )));
    }
    if durable > 0 {
        // The anchor event must still exist and match, otherwise the coverage claim is stale
        // or the journal history was tampered with.
        let anchor_sql = format!(
            "SELECT 1 FROM myrmeon_journal.journal_events WHERE stream_id = {} AND sequence = {} AND event_id = {} LIMIT 1",
            pg::quote_literal(stream_id),
            durable,
            pg::quote_literal(&state.coverage_event_id.hex())
        );
        note_identity_sql_statements(1);
        let anchor = pg.simple_query(&anchor_sql).map_err(|error| {
            EconError::InvalidInput(format!(
                "IDENTITY_INDEX_UNAVAILABLE: identity anchor read: {error}"
            ))
        })?;
        if anchor.is_empty() {
            return Err(EconError::InvalidInput(format!(
                "IDENTITY_INDEX_COVERAGE_MISMATCH: stream {stream_id} coverage anchor event is absent from journal_events"
            )));
        }
    }
    Ok(state)
}

fn identity_page_insert_sql(
    stream_id: &str,
    candidates: &[(DerivedIdentityRow, u64, Digest)],
) -> String {
    let mut sql = String::new();
    if candidates.is_empty() {
        return sql;
    }
    sql.push_str("INSERT INTO myrmeon_journal.identity_rows (stream_id, class, key_digest, payload_digest, key_text, order_ref, aux, event_epoch, event_sequence, event_id, row_ordinal, chain_digest) VALUES ");
    for (index, (row, ordinal, chain)) in candidates.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push_str(&format!(
            "({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            pg::quote_literal(stream_id),
            pg::quote_literal(row.class),
            pg::quote_literal(&row.key_digest.hex()),
            pg::quote_literal(&row.payload_digest.hex()),
            identity_sql_text(&row.key_text),
            identity_sql_text(&row.order_ref),
            identity_sql_text(&row.aux),
            row.event_epoch,
            row.event_sequence,
            pg::quote_literal(&row.event_id.hex()),
            ordinal,
            pg::quote_literal(&chain.hex())
        ));
    }
    sql.push(';');
    sql
}

/// Durable identity backfill / rebuild for one stream (management path, never admission).
///
/// Only the additive identity objects are touched; journal_events / journal_streams are
/// never modified. The rebuild canonicalizes row order by absolute journal sequence and
/// bumps the index generation. Bounded pages (256 events) keep memory and statements
/// constrained. Requires `identity_index.enabled`.
pub(crate) fn rebuild_identity_index(
    pg: &mut PgConnection,
    config: &IdentityIndexConfig,
    stream_id: &str,
) -> Result<IdentityIndexState> {
    if !config.enabled {
        return Err(EconError::Unsupported(
            "identity index is disabled; enable it only after migration/backfill evidence",
        ));
    }
    pg.simple_query(&stream_transaction_start(stream_id))
        .map_err(|error| identity_pg_error("backfill lock", error))?;
    let result = (|| -> Result<IdentityIndexState> {
        let epochs = load_watermarks(pg, stream_id)?;
        let (_, head_prefix, head_digest) = epochs.last()
            .copied().unwrap_or((0, 0, Digest::ZERO));
        let old_generation = read_identity_coverage_row(pg, stream_id)?
            .map(|state| state.generation)
            .unwrap_or(0);
        let generation = old_generation.checked_add(1)
            .ok_or(EconError::Overflow("identity index generation"))?;
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
            pg::quote_literal(stream_id), pg::quote_literal(stream_id), pg::quote_literal(stream_id)
        ))
        .map_err(|error| {
            EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: backfill reset: {error}"))
        })?;
        note_identity_sql_statements(1);
        let mut state = IdentityIndexState {
            index_version: config.required_version,
            generation,
            coverage_epoch: 0,
            coverage_sequence: 0,
            coverage_event_id: Digest::ZERO,
            coverage_chain: identity_genesis_chain(stream_id),
            row_ordinal: 0,
            initialized: true,
        };
        let mut seen = BTreeMap::new();
        let mut watermarks: BTreeMap<String, u64> = BTreeMap::new();
        let mut last_sequence = 0u64;
        let mut last_digest = Digest::ZERO;
        for (epoch, prefix, digest) in epochs {
            if prefix < last_sequence || (prefix == last_sequence && digest != last_digest) {
                return Err(EconError::Conflict { what: "identity backfill epoch watermark regressed" });
            }
            if prefix == last_sequence {
                continue;
            }
            crate::recovery::visit_epoch_event_pages(
                pg, stream_id, epoch, last_sequence + 1, prefix, digest, |pg, events| {
                    let mut page_rows = Vec::new();
                    for event in events {
                        for (writer, high) in derive_identity_watermarks(&event) {
                            let entry = watermarks.entry(writer).or_insert(0);
                            *entry = (*entry).max(high);
                        }
                        for candidate in derive_identity_rows(&event)? {
                            let key = (candidate.class, candidate.key_digest);
                            match seen.entry(key) {
                                std::collections::btree_map::Entry::Occupied(first) => {
                                    let (payload, venue_scope) = *first.get();
                                    if !candidate.matches_content(payload, venue_scope)
                                        || archive::is_archive_class(candidate.class)
                                    {
                                        return Err(EconError::Conflict {
                                            what: "myrmeon-identity-index/1 conflict in durable Journal history",
                                        });
                                    }
                                    continue;
                                }
                                std::collections::btree_map::Entry::Vacant(first) => {
                                    first.insert((candidate.payload_digest, candidate.venue_responsibility));
                                }
                            }
                            state.row_ordinal += 1;
                            state.coverage_chain =
                                Digest::of(candidate.chain_input(&state.coverage_chain).as_bytes());
                            page_rows.push((candidate, state.row_ordinal, state.coverage_chain));
                        }
                    }
                    if !page_rows.is_empty() {
                        pg.simple_query(&identity_page_insert_sql(stream_id, &page_rows))
                            .map_err(|error| identity_pg_error("backfill insert", error))?;
                        note_identity_sql_statements(1);
                    }
                    Ok(())
                },
            )?;
            last_sequence = prefix;
            last_digest = digest;
            state.coverage_epoch = epoch;
        }
        for (writer, high) in &watermarks {
            pg.simple_query(&format!(
                "INSERT INTO myrmeon_journal.identity_watermarks (stream_id, kind, owner, high_water) VALUES ({}, 'WRITER', {}, {}) ON CONFLICT (stream_id, kind, owner) DO UPDATE SET high_water = GREATEST(myrmeon_journal.identity_watermarks.high_water, EXCLUDED.high_water);",
                pg::quote_literal(stream_id),
                pg::quote_literal(writer),
                high
            ))
            .map_err(|error| {
                EconError::InvalidInput(format!(
                    "IDENTITY_INDEX_UNAVAILABLE: backfill watermark: {error}"
                ))
            })?;
            note_identity_sql_statements(1);
        }
        state.coverage_sequence = head_prefix;
        state.coverage_event_id = head_digest;
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.identity_meta (stream_id, index_version, generation, coverage_epoch, coverage_sequence, coverage_event_id, coverage_chain, row_ordinal) VALUES ({}, {}, {}, {}, {}, {}, {}, {});",
            pg::quote_literal(stream_id),
            state.index_version,
            state.generation,
            state.coverage_epoch,
            state.coverage_sequence,
            pg::quote_literal(&state.coverage_event_id.hex()),
            pg::quote_literal(&state.coverage_chain.hex()),
            state.row_ordinal
        ))
        .map_err(|error| {
            EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: backfill meta: {error}"))
        })?;
        note_identity_sql_statements(1);
        pg.simple_query("COMMIT").map_err(|error| {
            EconError::InvalidInput(format!(
                "IDENTITY_INDEX_UNAVAILABLE: backfill commit: {error}"
            ))
        })?;
        Ok(state)
    })();
    if result.is_err() {
        let _ = pg.simple_query("ROLLBACK");
    }
    result
}

/// Full structural + chain verification of the identity index for one stream
/// (`identity-verify`; bounded pages, management path only).
pub(crate) fn verify_identity_index(
    pg: &mut PgConnection,
    config: &IdentityIndexConfig,
    stream_id: &str,
) -> Result<Json> {
    if !config.enabled {
        return Err(EconError::Unsupported("identity index is disabled"));
    }
    let state = read_identity_coverage_row(pg, stream_id)?.ok_or_else(|| {
        EconError::InvalidInput("IDENTITY_INDEX_MISSING: no identity coverage row".into())
    })?;
    if state.index_version != config.required_version {
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_VERSION_MISMATCH: stored {} required {}",
            state.index_version, config.required_version
        )));
    }
    let head_sql = format!(
        "SELECT durable_prefix, durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY durable_prefix DESC, epoch DESC LIMIT 1",
        pg::quote_literal(stream_id)
    );
    note_identity_sql_statements(1);
    let head = pg
        .simple_query(&head_sql)
        .map_err(|error| identity_pg_error("verify journal head", error))?;
    let (head_prefix, head_digest) = match head.first() {
        Some(row) if row.len() == 2 => (
            row[0].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
            Digest::parse_hex(row[1].as_deref().unwrap_or_default()).unwrap_or(Digest::ZERO),
        ),
        _ => (0, Digest::ZERO),
    };
    if state.coverage_sequence != head_prefix || state.coverage_event_id != head_digest {
        return Err(EconError::InvalidInput(
            "IDENTITY_INDEX_COVERAGE_MISMATCH: identity coverage is not the durable head".into(),
        ));
    }
    // Recompute the chain over the stored rows in row_ordinal order (bounded pages).
    let mut recomputed = identity_genesis_chain(stream_id);
    let mut ordinal = 0u64;
    let mut classes: BTreeMap<String, u64> = BTreeMap::new();
    let mut after = 0u64;
    const PAGE: i64 = 512;
    loop {
        let sql = format!(
            "SELECT class, key_digest, payload_digest, event_epoch, event_sequence, event_id, row_ordinal, chain_digest FROM myrmeon_journal.identity_rows WHERE stream_id = {} AND row_ordinal > {} ORDER BY row_ordinal LIMIT {}",
            pg::quote_literal(stream_id), after, PAGE
        );
        note_identity_sql_statements(1);
        let rows = pg
            .simple_query(&sql)
            .map_err(|error| identity_pg_error("identity row read", error))?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            if row.len() != 8 {
                return Err(EconError::InvalidInput(
                    "IDENTITY_INDEX_CORRUPT: identity row".into(),
                ));
            }
            let class = row[0].as_deref().unwrap_or_default().to_string();
            let key_digest = Digest::parse_hex(row[1].as_deref().unwrap_or_default())?;
            let payload_digest = Digest::parse_hex(row[2].as_deref().unwrap_or_default())?;
            let event_epoch = row[3].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let event_sequence = row[4].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let event_id = Digest::parse_hex(row[5].as_deref().unwrap_or_default())?;
            if event_epoch == 0 || event_sequence == 0 || event_sequence > head_prefix {
                return Err(EconError::InvalidInput(
                    "IDENTITY_INDEX_CORRUPT: identity proof lies outside the durable prefix".into(),
                ));
            }
            let stored_ordinal = row[6].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let stored_chain = Digest::parse_hex(row[7].as_deref().unwrap_or_default())?;
            if stored_ordinal != ordinal + 1 {
                return Err(EconError::InvalidInput(
                    "IDENTITY_INDEX_CORRUPT: non-contiguous row_ordinal".into(),
                ));
            }
            ordinal = stored_ordinal;
            recomputed = Digest::of(
                format!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    recomputed.hex(),
                    class,
                    key_digest.hex(),
                    payload_digest.hex(),
                    event_epoch,
                    event_sequence,
                    event_id.hex()
                )
                .as_bytes(),
            );
            if recomputed != stored_chain {
                return Err(EconError::InvalidInput(
                    "IDENTITY_INDEX_CORRUPT: stored chain digest mismatch".into(),
                ));
            }
            *classes.entry(class).or_insert(0) += 1;
            after = stored_ordinal;
        }
    }
    if ordinal != state.row_ordinal || recomputed != state.coverage_chain {
        return Err(EconError::InvalidInput(
            "IDENTITY_INDEX_CORRUPT: row_ordinal/chain does not cover the coverage row".into(),
        ));
    }
    Ok(Json::object()
        .set("ok", Json::Bool(true))
        .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
        .set("stream_id", Json::str(stream_id))
        .set("index_version", Json::int(state.index_version as i64))
        .set("generation", Json::int(state.generation as i64))
        .set("coverage", state.coverage_json())
        .set("journal_head_sequence", Json::int(head_prefix as i64))
        .set("journal_head_event_id", Json::str(head_digest.hex()))
        .set("rows", Json::int(ordinal as i64))
        .set(
            "classes",
            Json::Object(
                classes
                    .into_iter()
                    .map(|(class, count)| (class, Json::int(count as i64)))
                    .collect(),
            ),
        ))
}

/// Operator-only disk-configured lookup. The credentials and index enable switch
/// come from the same local Journal config. This connection cannot submit events.
pub fn inspect_identity(config: &JournalConfig, stream: &str, action: &str, args: &[String]) -> Result<Json> {
    let domain = stream.strip_prefix("domain:").ok_or(EconError::Unsupported("domain stream required"))?;
    myrmeon_core::ids::RiskDomainId::new(domain)?;
    if !config.identity_index.enabled || config.identity_index.required_version != IDENTITY_INDEX_VERSION {
        return Err(EconError::Unsupported("supported enabled identity index required"));
    }
    let mut pg_config = config.pg.clone();
    pg_config.application_name = "myrmeon-control-identity-read".into();
    let mut pg = PgConnection::connect(&pg_config).map_err(|e| identity_pg_error("operator connection", e))?;
    pg.set_query_timeout(std::time::Duration::from_secs(2)).map_err(|e| identity_pg_error("operator deadline", e))?;
    match (action, args) {
        ("historical-order", [kind, value]) => {
            if !config.rolling_prefix { return Err(EconError::Unsupported("historical order requires rolling prefix")); }
            let key = match kind.as_str() {
                "order" => ArchivedOrderKey::Order(myrmeon_core::ids::LogicalOrderId(Digest::parse_hex(value)?)),
                "client" => ArchivedOrderKey::Client(value),
                _ => return Err(EconError::Unsupported("historical-order requires order or client")),
            };
            let (decision, order) = archived_order(&mut pg, stream, key)?
                .ok_or(EconError::NotFound { what: "verified archived order" })?;
            Ok(Json::object().set("stream_id", Json::str(stream)).set("decision_key", Json::str(decision))
                .set("order", order.to_state_json()))
        }
        ("identity-lookup", [_, _]) | ("identity-verify", []) => {
            pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .map_err(|e| identity_pg_error("operator read snapshot", e))?;
            let result = if let [class, key] = args {
                lookup_identity(&mut pg, &config.identity_index, stream, class, &Digest::parse_hex(key)?)?
            } else {
                verify_identity_index(&mut pg, &config.identity_index, stream)?
            };
            pg.simple_query("COMMIT").map_err(|e| identity_pg_error("operator read completion", e))?;
            Ok(result)
        }
        _ => Err(EconError::Unsupported("invalid offline identity inspection arguments")),
    }
}

/// Exact durable identity lookup (exception/management path, never normal admission).
///
/// Requires the index to be enabled and its coverage to equal the current durable Journal
/// head; otherwise it fails closed instead of returning a negative answer.
pub(crate) fn lookup_identity(
    pg: &mut PgConnection,
    config: &IdentityIndexConfig,
    stream_id: &str,
    class: &str,
    key_digest: &Digest,
) -> Result<Json> {
    if !config.enabled {
        return Err(EconError::Unsupported("identity index is disabled"));
    }
    let class = identity_class(class)?;
    let coverage = identity_coverage_for_restore(pg, config, stream_id)?;
    let sql = format!(
        "SELECT payload_digest, event_epoch, event_sequence, event_id FROM myrmeon_journal.identity_rows WHERE stream_id = {} AND class = {} AND key_digest = {}",
        pg::quote_literal(stream_id),
        pg::quote_literal(class),
        pg::quote_literal(&key_digest.hex())
    );
    note_identity_sql_statements(1);
    let rows = pg
        .simple_query(&sql)
        .map_err(|error| identity_pg_error("identity lookup", error))?;
    let mut found = Json::object()
        .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
        .set("class", Json::str(class))
        .set("key_digest", Json::str(key_digest.hex()))
        .set("coverage", coverage.clone());
    match rows.first() {
        Some(row) if row.len() == 4 => {
            let (_, (payload_digest, event_epoch, event_sequence)) = parse_identity_lookup_row(&[
                Some(class.to_owned()), Some(key_digest.hex()), row[0].clone(),
                row[1].clone(), row[2].clone(),
            ])?;
            if event_sequence == 0 || event_sequence > coverage.uint_field::<u64>("coverage_sequence")? {
                return Err(EconError::InvalidInput(
                    "IDENTITY_INDEX_CORRUPT: lookup row lies outside the durable prefix".into(),
                ));
            }
            let event_id = Digest::parse_hex(row[3].as_deref().unwrap_or_default())?;
            // A positive proof for retirement must survive a stale or corrupt index
            // row. Read one authoritative event by its PK and rederive the identity.
            note_identity_sql_statements(1);
            crate::recovery::visit_epoch_event_pages(
                pg, stream_id, event_epoch, event_sequence, event_sequence, event_id,
                |_, events| {
                    if !derive_identity_rows(&events[0])?.iter().any(|evidence| {
                        evidence.class == class && evidence.key_digest == *key_digest
                            && evidence.payload_digest == payload_digest
                    }) {
                        return Err(EconError::Conflict { what: "identity index row differs from its authoritative Journal event" });
                    }
                    Ok(())
                },
            )?;
            found = found
                .set("state", Json::str("FOUND"))
                .set("payload_digest", Json::str(row[0].clone().unwrap_or_default()))
                .set("event_epoch", Json::str(row[1].clone().unwrap_or_default()))
                .set("event_sequence", Json::str(row[2].clone().unwrap_or_default()))
                .set("event_id", Json::str(row[3].clone().unwrap_or_default()));
        }
        None => { found = found.set("state", Json::str("NOT_FOUND")); }
        Some(_) => return Err(EconError::Conflict { what: "invalid identity lookup result" }),
    }
    Ok(found)
}

/// Verify that the identity index exists, is the required version and its per-stream
/// coverage is exactly the durable Journal head (additive restore gate).
///
/// Missing/corrupt/version-mismatched coverage fails closed with a stable reason code.
pub(crate) fn identity_coverage_for_restore(
    pg: &mut PgConnection,
    config: &IdentityIndexConfig,
    stream_id: &str,
) -> Result<Json> {
    let head_sql = format!(
        "SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY durable_prefix DESC, epoch DESC LIMIT 1",
        pg::quote_literal(stream_id)
    );
    note_identity_sql_statements(1);
    let head = pg.simple_query(&head_sql).map_err(|error| {
        EconError::InvalidInput(format!("IDENTITY_INDEX_UNAVAILABLE: journal head: {error}"))
    })?;
    let (head_epoch, head_prefix, head_digest) = match head.first() {
        Some(row) if row.len() >= 3 => (
            row[0].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
            row[1].as_deref().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
            Digest::parse_hex(row[2].as_deref().unwrap_or_default())?,
        ),
        _ => (0, 0, Digest::ZERO),
    };
    let state = read_identity_coverage_row(pg, stream_id)?.ok_or_else(|| {
        EconError::InvalidInput(format!(
            "IDENTITY_INDEX_MISSING: stream {stream_id} has no identity coverage"
        ))
    })?;
    if state.index_version != config.required_version {
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_VERSION_MISMATCH: stored {} required {}",
            state.index_version, config.required_version
        )));
    }
    if state.coverage_sequence != head_prefix || state.coverage_event_id != head_digest {
        return Err(EconError::InvalidInput(format!(
            "IDENTITY_INDEX_COVERAGE_MISMATCH: coverage {}:{} != durable head {head_epoch}:{head_prefix}",
            state.coverage_epoch, state.coverage_sequence
        )));
    }
    Ok(Json::object()
        .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
        .set("stream_id", Json::str(stream_id))
        .set("index_version", Json::int(state.index_version as i64))
        .set("generation", Json::int(state.generation as i64))
        .set("coverage_epoch", Json::int(state.coverage_epoch as i64))
        .set("coverage_sequence", Json::int(state.coverage_sequence as i64))
        .set("coverage_event_id", Json::str(state.coverage_event_id.hex()))
        .set("coverage_chain", Json::str(state.coverage_chain.hex()))
        .set("row_ordinal", Json::int(state.row_ordinal as i64))
        .set("journal_head_sequence", Json::int(head_prefix as i64))
        .set("journal_head_event_id", Json::str(head_digest.hex())))
}

/// Verify coverage against an event anchor proved in the same PG snapshot.
/// The epoch belongs to the event row even if a newer watermark inherited it.
pub(crate) fn identity_coverage_at_anchor(
    pg: &mut PgConnection,
    stream_id: &str,
    anchor: crate::recovery::RecoveryAnchor,
) -> Result<Json> {
    let state = read_identity_coverage_row(pg, stream_id)?.ok_or(EconError::Conflict {
        what: "missing identity index coverage for economic checkpoint",
    })?;
    if state.index_version != IDENTITY_INDEX_VERSION || state.generation == 0
        || state.coverage_epoch != anchor.epoch || state.coverage_sequence != anchor.sequence
        || state.coverage_event_id != anchor.event_id
    {
        return Err(EconError::Conflict {
            what: "identity index does not cover the verified economic checkpoint anchor",
        });
    }
    Ok(state.coverage_json().set("stream_id", Json::str(stream_id)))
}

/// Row/byte/class statistics for evidence (management path only).
pub(crate) fn identity_index_stats(pg: &mut PgConnection, stream_id: &str) -> Result<Json> {
    note_identity_sql_statements(1);
    let classes = pg.simple_query(&format!(
        "SELECT class, COUNT(*), COALESCE(SUM(octet_length(key_digest) + octet_length(payload_digest) + COALESCE(octet_length(key_text),0) + COALESCE(octet_length(order_ref),0) + COALESCE(octet_length(aux),0) + octet_length(event_id) + octet_length(chain_digest) + 64),0) FROM myrmeon_journal.identity_rows WHERE stream_id = {} GROUP BY class ORDER BY class",
        pg::quote_literal(stream_id)
    ))
    .map_err(|error| identity_pg_error("identity row stats", error))?;
    let mut class_rows = BTreeMap::new();
    for row in &classes {
        if row.len() == 3 {
            class_rows.insert(
                row[0].clone().unwrap_or_default(),
                Json::object()
                    .set("rows", Json::str(row[1].clone().unwrap_or_else(|| "0".into())))
                    .set("bytes", Json::str(row[2].clone().unwrap_or_else(|| "0".into()))),
            );
        }
    }
    note_identity_sql_statements(1);
    let sizes = pg.simple_query(
        "SELECT relname, pg_total_relation_size(c.oid) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'myrmeon_journal' AND relname IN ('identity_meta','identity_rows','identity_watermarks') ORDER BY relname",
    )
    .map_err(|error| identity_pg_error("identity object sizes", error))?;
    let mut object_bytes = BTreeMap::new();
    for row in &sizes {
        if row.len() == 2 {
            object_bytes.insert(
                row[0].clone().unwrap_or_default(),
                Json::str(row[1].clone().unwrap_or_else(|| "0".into())),
            );
        }
    }
    Ok(Json::object()
        .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
        .set("stream_id", Json::str(stream_id))
        .set("classes", Json::Object(class_rows))
        .set("object_bytes", Json::Object(object_bytes)))
}

/// `EXPLAIN (ANALYZE, BUFFERS)` of the exact identity lookup and coverage read queries.
pub(crate) fn explain_identity_lookup(
    pg: &mut PgConnection,
    stream_id: &str,
    class: &str,
    key_digest: &Digest,
) -> Result<Json> {
    note_identity_sql_statements(2);
    let lookup = pg.simple_query(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT TEXT) SELECT payload_digest, event_epoch, event_sequence, event_id FROM myrmeon_journal.identity_rows WHERE stream_id = {} AND class = {} AND key_digest = {}",
        pg::quote_literal(stream_id),
        pg::quote_literal(class),
        pg::quote_literal(&key_digest.hex())
    ))
    .map_err(|error| identity_pg_error("identity lookup explain", error))?;
    let coverage = pg.simple_query(&format!(
        "EXPLAIN (ANALYZE, BUFFERS, FORMAT TEXT) SELECT index_version, generation, coverage_epoch, coverage_sequence, coverage_event_id, coverage_chain, row_ordinal FROM myrmeon_journal.identity_meta WHERE stream_id = {}",
        pg::quote_literal(stream_id)
    ))
    .map_err(|error| identity_pg_error("identity coverage explain", error))?;
    let lines = |rows: &[Vec<Option<String>>]| {
        Json::array(
            rows.iter()
                .filter_map(|row| row.first().cloned().flatten())
                .map(Json::str)
                .collect(),
        )
    };
    Ok(Json::object()
        .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
        .set("lookup_explain", lines(&lookup))
        .set("coverage_explain", lines(&coverage)))
}


fn ack_for(stream_id: &str, state: &StreamState, session: &str) -> JournalAck {
    JournalAck {
        session_id: session.to_string(),
        stream_id: stream_id.to_string(),
        epoch: state.epoch,
        received_prefix: state.received_prefix(),
        durable_prefix: state.durable,
        verified_digest: state.durable_digest,
    }
}

fn ack_frame(ack: &JournalAck, chain: Option<prefix::Chain>) -> Json {
    let reply = protocol::journal_ack_message(ack);
    match chain {
        Some(chain) => chain.describe_ack(reply),
        None => reply,
    }
}

// -----------------------------------------------------------------------------------
// Producer-side P/R/D: retained raw outbox, validated durable ACKs and crash resend
// -----------------------------------------------------------------------------------
//
// The independent Journal process owns the durable authority; the Trading Service owns the
// producer side of the same three watermarks:
//
// - P (produced): every economic event the single Core writer issued, in absolute sequence.
// - R (received): the contiguous prefix the current Journal session validated, taken from
//   validated ACKs of that session only. R suppresses re-transmission on the same session
//   and NEVER releases the producer's memory copy (R is not durable).
// - D (durable): the contiguous prefix a validated ACK proved was committed by real
//   PostgreSQL. Only D releases the raw events it covers, exactly `D - previous_D` events
//   (never a hard-coded `-1`, never an unrelated batch size).
//
// A reconnecting service re-authenticates, resets R to the verified absolute D (old-session
// ACKs no longer count), and retransmits the identical raw `D+1..=P` events. The Journal
// contract is `(stream, epoch, sequence, event_id, digest)` idempotent, so a retransmit after
// an unknown/lost commit ACK cannot duplicate economic settlement; when the Journal already
// committed further than the producer knew, its exact readback ACK advances D and releases
// the exact events. There is no disk WAL on the producer side: the retained raw events are
// a bounded in-memory copy until a validated durable ACK. This is deliberately a strict
// risk (service death between D and P loses that tail), never a promise of zero loss.

/// Hard bound on the producer's retained raw events (memory, not disk). Must stay in the
/// same approved order of magnitude as the Journal's `max_received`; overflow blocks new
/// risk in the caller instead of dropping an economic event.
pub const DEFAULT_MAX_RETAINED_EVENTS: usize = 200_000;

/// Why a Journal ACK was rejected. A rejected ACK never advances `D`, never advances `R`
/// and never releases a retained raw event, so a stale/forged/cross-stream ACK cannot
/// corrupt the producer's accounting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AckReject {
    /// No authenticated Journal session is active: an ACK from a dead session cannot count.
    NoActiveSession,
    /// The ACK names another Journal session (late ACK of a replaced connection).
    StaleSession { ack: String, current: String },
    /// The ACK names another stable economic stream.
    StreamMismatch { ack: String, expected: String },
    /// The ACK names another runtime epoch of the stream.
    EpochMismatch { ack: u64, expected: u64 },
    /// Forged/ahead ACK: the claimed durable prefix exceeds the producer's `P`.
    DurableAheadOfProduced { ack: u64, produced: u64 },
    /// Forged/ahead ACK: the claimed received prefix exceeds the producer's `P`.
    ReceivedAheadOfProduced { ack: u64, produced: u64 },
    /// A reply cannot verify a retained suffix that was never in this append.
    AheadOfAppend { received: u64, through: u64 },
    /// `D <= R` must hold; an ACK violating it is inconsistent.
    DurableAheadOfReceived { durable: u64, received: u64 },
    /// `D` is monotone: an ACK below the already verified durable prefix is stale/forged.
    DurableRegression { ack: u64, current: u64 },
    /// Within one authenticated session `R` is monotone; a lower `R` is stale/forged.
    ReceivedRegression { ack: u64, current: u64 },
    /// A durable prefix below the verified `D` cannot be received before it.
    ReceivedBelowDurable { received: u64, durable: u64 },
    /// The ACK digest does not identify the event at the claimed durable prefix.
    DurableDigestMismatch {
        sequence: u64,
        ack: Digest,
        retained: Digest,
    },
    /// The claimed durable prefix is not backed by a contiguous retained raw event: the
    /// producer cannot verify the exact key+digest, so it must fail closed and release
    /// nothing (the exact readback/retry path resolves it).
    DurablePrefixNotRetained { sequence: u64 },
    /// The wire frame is not a valid `JOURNAL_ACK` message.
    Malformed { detail: String },
}

impl AckReject {
    pub(crate) fn is_integrity_fault(&self) -> bool {
        matches!(self,
            Self::DurableAheadOfProduced { .. }
                | Self::ReceivedAheadOfProduced { .. }
                | Self::AheadOfAppend { .. }
                | Self::DurableAheadOfReceived { .. }
                | Self::DurableDigestMismatch { .. }
        )
    }

    pub fn code(&self) -> &'static str {
        match self {
            AckReject::NoActiveSession => "NO_ACTIVE_SESSION",
            AckReject::StaleSession { .. } => "STALE_SESSION",
            AckReject::StreamMismatch { .. } => "STREAM_MISMATCH",
            AckReject::EpochMismatch { .. } => "EPOCH_MISMATCH",
            AckReject::DurableAheadOfProduced { .. } => "DURABLE_AHEAD_OF_PRODUCED",
            AckReject::ReceivedAheadOfProduced { .. } => "RECEIVED_AHEAD_OF_PRODUCED",
            AckReject::AheadOfAppend { .. } => "AHEAD_OF_APPEND",
            AckReject::DurableAheadOfReceived { .. } => "DURABLE_AHEAD_OF_RECEIVED",
            AckReject::DurableRegression { .. } => "DURABLE_REGRESSION",
            AckReject::ReceivedRegression { .. } => "RECEIVED_REGRESSION",
            AckReject::ReceivedBelowDurable { .. } => "RECEIVED_BELOW_DURABLE",
            AckReject::DurableDigestMismatch { .. } => "DURABLE_DIGEST_MISMATCH",
            AckReject::DurablePrefixNotRetained { .. } => "DURABLE_PREFIX_NOT_RETAINED",
            AckReject::Malformed { .. } => "MALFORMED_ACK",
        }
    }
}

impl std::fmt::Display for AckReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AckReject::NoActiveSession => write!(f, "no authenticated journal session"),
            AckReject::StaleSession { ack, current } => {
                write!(f, "stale journal session {ack} (current {current})")
            }
            AckReject::StreamMismatch { ack, expected } => {
                write!(f, "journal stream mismatch: ack {ack}, expected {expected}")
            }
            AckReject::EpochMismatch { ack, expected } => {
                write!(f, "journal epoch mismatch: ack {ack}, expected {expected}")
            }
            AckReject::DurableAheadOfProduced { ack, produced } => write!(
                f,
                "durable prefix {ack} is ahead of produced prefix {produced}"
            ),
            AckReject::ReceivedAheadOfProduced { ack, produced } => write!(
                f,
                "received prefix {ack} is ahead of produced prefix {produced}"
            ),
            AckReject::AheadOfAppend { received, through } => write!(
                f,
                "received prefix {received} exceeds the append ending at {through}"
            ),
            AckReject::DurableAheadOfReceived { durable, received } => {
                write!(f, "durable prefix {durable} is ahead of received {received}")
            }
            AckReject::DurableRegression { ack, current } => {
                write!(f, "durable prefix regressed: ack {ack}, current {current}")
            }
            AckReject::ReceivedRegression { ack, current } => {
                write!(f, "received prefix regressed: ack {ack}, current {current}")
            }
            AckReject::ReceivedBelowDurable { received, durable } => write!(
                f,
                "received prefix {received} is below the verified durable prefix {durable}"
            ),
            AckReject::DurableDigestMismatch {
                sequence,
                ack,
                retained,
            } => write!(
                f,
                "durable digest mismatch at sequence {sequence}: ack {}, retained {}",
                ack.hex(),
                retained.hex()
            ),
            AckReject::DurablePrefixNotRetained { sequence } => write!(
                f,
                "claimed durable prefix is not backed by a retained raw event at sequence {sequence}"
            ),
            AckReject::Malformed { detail } => write!(f, "malformed journal ACK: {detail}"),
        }
    }
}

impl std::error::Error for AckReject {}

/// The exact progress a validated ACK proves. `released_events` is the number of raw
/// retained events the ACK makes reclaimable (the actual batch count, never `-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckProgress {
    pub session_id: String,
    pub received_prefix: u64,
    pub durable_prefix: u64,
    pub durable_digest: Digest,
    /// Retained raw events released by this ACK: exactly `durable - previous_durable`.
    pub released_events: usize,
    pub durable_advanced: u64,
    /// True when the ACK confirms already-known watermarks (duplicate/no-progress ACK).
    pub duplicate: bool,
}

/// Producer-side P/R/D tracker and bounded raw outbox (`retained[D+1..=P]`).
///
/// This is the reusable state machine the `service.rs` Journal sender thread must own
/// (the Journal stays the only PG writer). It never performs IO and never copies events to
/// disk: a raw event is retained in memory from `produce` until a validated durable ACK
/// covers it, and is released exactly then.
#[derive(Debug)]
pub struct JournalOutbox {
    stream_id: String,
    epoch: u64,
    produced: u64,
    received: u64,
    durable: u64,
    durable_digest: Digest,
    /// Immutable raw events at absolute sequences `durable+1..=produced`.
    retained: BTreeMap<u64, DomainEvent>,
    event_sizes: BTreeMap<u64, usize>,
    session: Option<String>,
    /// Diagnostic only. A WELCOME establishes a baseline, never an ACK.
    session_start_durable: u64,
    last_ack_advance: Option<u64>,
    max_retained: usize,
    /// Exact byte size of the retained raw copies: the sum of each retained event's
    /// canonical JSON bytes. O(1) for status/backpressure, maintained on produce/release.
    pending_bytes: u64,
    /// Raw events released by the most recent validated advancing ACK (`take_released`).
    last_released: Vec<DomainEvent>,
    /// Lifetime diagnostics: retained events/bytes are released exactly once, by a validated
    /// durable ACK. These counters let status/evidence check the retained/lifetime relation.
    released_events_total: u64,
    released_bytes_total: u64,
}

/// Exact retained raw-copy size of one economic event: its canonical JSON bytes. This is the
/// raw copy the outbox must keep byte-identical until a validated durable ACK releases it.
fn retained_event_bytes(event: &DomainEvent) -> u64 {
    event.to_json().canonical_string().len() as u64
}

impl JournalOutbox {
    pub fn new(stream_id: impl Into<String>, epoch: u64) -> JournalOutbox {
        JournalOutbox {
            stream_id: stream_id.into(),
            epoch,
            produced: 0,
            received: 0,
            durable: 0,
            durable_digest: Digest::ZERO,
            retained: BTreeMap::new(),
            event_sizes:BTreeMap::new(),
            session: None,
            session_start_durable: 0,
            last_ack_advance: None,
            max_retained: DEFAULT_MAX_RETAINED_EVENTS,
            pending_bytes: 0,
            last_released: Vec::new(),
            released_events_total: 0,
            released_bytes_total: 0,
        }
    }

    /// Tracking bound; a produce batch that would exceed it is rejected atomically so the
    /// caller keeps the events and can stop accepting new risk (no silent drop).
    pub fn with_max_retained(mut self, max_retained: usize) -> JournalOutbox {
        self.max_retained = max_retained.max(1);
        self
    }

    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Absolute P: the last economic sequence the Core produced.
    pub fn produced_prefix(&self) -> u64 {
        self.produced
    }

    /// Absolute R: the last contiguous prefix the current session validated (never durable).
    pub fn received_prefix(&self) -> u64 {
        self.received
    }

    /// Absolute D: the last PG-verified contiguous durable prefix (monotone).
    pub fn durable_prefix(&self) -> u64 {
        self.durable
    }

    pub fn durable_digest(&self) -> Digest {
        self.durable_digest
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Number of raw events still retained in memory: exactly `P - D`.
    pub fn retained_count(&self) -> usize {
        self.retained.len()
    }

    /// Producer-side pending count used by status/backpressure: the actual event count,
    /// never `-1` and never an unrelated fixed decrement.
    pub fn pending_events(&self) -> usize {
        self.retained.len()
    }

    /// Exact bytes of the retained raw copies (`retained[D+1..=P]`), used by status and
    /// capacity observability. Tracked incrementally, so it is O(1) and cannot drift as long
    /// as every produce/release goes through this outbox.
    pub fn pending_bytes(&self) -> u64 {
        self.pending_bytes
    }

    /// The configured bound on retained raw events. Together with `remaining_capacity` and
    /// `capacity_blocked` this is the admission signal for new financial risk: capacity/lag
    /// protection limits new risk, it never discards an event that was already produced.
    pub fn max_retained(&self) -> usize {
        self.max_retained
    }

    pub fn remaining_capacity(&self) -> usize {
        self.max_retained.saturating_sub(self.retained.len())
    }

    /// True when no further produce can succeed without a validated durable ACK first: the
    /// Service must not accept new risk while this is set. Already-retained raw copies stay
    /// retained and are retransmitted.
    pub fn capacity_blocked(&self) -> bool {
        self.retained.len() >= self.max_retained
    }

    /// New-risk admission signal: keep `reserve_events` free slots for already-existing
    /// financial responsibility (fills/reports/terminal/control facts) instead of spending
    /// the whole bound on new risk. Capacity/lag protection limits NEW risk only.
    pub fn risk_admission_open(&self, reserve_events: usize) -> bool {
        self.remaining_capacity() > reserve_events
    }

    /// A Journal session is live and there is something the sender must (re)transmit:
    /// exactly the mechanical condition for enqueueing the next `append_message`.
    pub fn has_outstanding(&self) -> bool {
        self.session.is_some() && !self.retained.is_empty()
    }

    /// Total raw events released by validated durable ACKs over this outbox's lifetime.
    pub fn released_events_total(&self) -> u64 {
        self.released_events_total
    }

    /// Total raw bytes released by validated durable ACKs over this outbox's lifetime.
    pub fn released_bytes_total(&self) -> u64 {
        self.released_bytes_total
    }

    /// Take the raw events released by the most recent validated advancing ACK (exactly the
    /// `D+1..=new_D` prefix, byte-identical to what was produced). An ACK rejected or a
    /// duplicate ACK releases nothing, so this is empty in those cases. The caller only needs
    /// this for evidence/credit accounting: memory was already reclaimed by `validate_ack`.
    pub fn take_released(&mut self) -> Vec<DomainEvent> {
        std::mem::take(&mut self.last_released)
    }

    /// Absolute retained sequence range `(D+1)..=P` (empty head when `P == D`).
    pub fn retained_prefixes(&self) -> Vec<u64> {
        self.retained.keys().copied().collect()
    }

    pub fn retained_events(&self) -> Vec<DomainEvent> {
        self.retained.values().cloned().collect()
    }

    pub(crate) fn pending_matching(&self, include: impl Fn(&DomainEvent) -> bool) -> bool {
        self.retained.values().any(include)
    }

    /// Seed the outbox from the durable authority read during recovery, before any new
    /// event is produced. `durable_prefix` is the absolute PG-verified prefix.
    pub fn resume_from_durable(
        &mut self,
        durable_prefix: u64,
        durable_digest: Digest,
    ) -> Result<()> {
        if self.produced != 0 || !self.retained.is_empty() {
            return Err(EconError::Conflict {
                what: "journal outbox resume must happen before any produce",
            });
        }
        if self.durable != 0 || durable_prefix < self.durable {
            return Err(EconError::Conflict {
                what: "journal outbox durable prefix cannot regress on resume",
            });
        }
        self.durable = durable_prefix;
        self.received = durable_prefix;
        self.produced = durable_prefix;
        self.durable_digest = durable_digest;
        Ok(())
    }

    /// Record a produced batch. The batch is bounded, contiguous and identity-verified
    /// before anything is stored; on error the outbox is unchanged and the caller retains
    /// ownership of the batch.
    pub fn produce(&mut self, events: &[DomainEvent]) -> Result<usize> {
        if events.is_empty() {
            return Ok(0);
        }
        let mut expected = self
            .produced
            .checked_add(1)
            .ok_or(EconError::Overflow("journal produce sequence"))?;
        let expected_domain = self.stream_id.strip_prefix("domain:").map(str::to_string);
        let mut batch_bytes = 0u64;
        let mut sizes=Vec::with_capacity(events.len());
        let envelope=protocol::journal_append(&self.stream_id,self.epoch,&[]).canonical_string().len();
        for event in events {
            if event.stream_epoch != self.epoch {
                return Err(EconError::Conflict {
                    what: "produced event epoch does not match the journal outbox epoch",
                });
            }
            if event.sequence != expected {
                return Err(EconError::Conflict {
                    what: "produced events are not a contiguous absolute batch",
                });
            }
            if let Some(domain) = &expected_domain {
                if event.domain_id.as_str() != domain {
                    return Err(EconError::Conflict {
                        what: "produced event domain does not match the journal stream",
                    });
                }
            }
            if event.event_id != event.compute_event_id()
                || event.payload_digest != Digest::of_json(&event.payload)
            {
                return Err(EconError::Conflict {
                    what: "produced event identity/digest does not verify",
                });
            }
            let bytes=retained_event_bytes(event) as usize;
            if envelope+bytes > myrmeon_platform::ipc::MAX_FRAME_BYTES {
                return Err(EconError::LimitExceeded {rule:"journal_single_event_frame_bytes",limit:myrmeon_platform::ipc::MAX_FRAME_BYTES.to_string(),observed:(envelope+bytes).to_string()});
            }
            sizes.push(bytes);
            batch_bytes = batch_bytes.saturating_add(bytes as u64);
            expected = expected
                .checked_add(1)
                .ok_or(EconError::Overflow("journal produce sequence"))?;
        }
        let new_total = self.retained.len().saturating_add(events.len());
        if new_total > self.max_retained {
            return Err(EconError::LimitExceeded {
                rule: "journal_retained_events",
                limit: self.max_retained.to_string(),
                observed: new_total.to_string(),
            });
        }
        for (event,bytes) in events.iter().zip(sizes) {
            self.event_sizes.insert(event.sequence,bytes);
            self.retained.insert(event.sequence, event.clone());
        }
        self.pending_bytes = self.pending_bytes.saturating_add(batch_bytes);
        self.produced = expected - 1;
        Ok(events.len())
    }

    /// A Journal session was authenticated: adopt its session identity, reset R to the
    /// verified absolute D (ACKs of the old session can never count again) and report how
    /// many retained raw events must be retransmitted as `D+1..=P`.
    pub fn session_started(&mut self, welcome: &Json) -> Result<usize> {
        if welcome.str_field("type").unwrap_or("") != protocol::WELCOME {
            return Err(EconError::InvalidInput(
                "journal session start requires a WELCOME frame".into(),
            ));
        }
        let session = welcome.str_field("session")?.to_string();
        if session.is_empty() {
            return Err(EconError::InvalidJson(
                "journal WELCOME has no session id".into(),
            ));
        }
        self.session = Some(session);
        self.session_start_durable = self.durable;
        self.last_ack_advance = None;
        self.received = self.durable;
        Ok(self.retained.len())
    }

    /// The session died: keep every retained raw event, stop trusting its R (reset to the
    /// verified durable prefix) and clear the session identity. A later session must
    /// re-authenticate and retransmit `D+1..=P`.
    pub fn session_lost(&mut self) -> usize {
        self.session = None;
        self.last_ack_advance = None;
        self.received = self.durable;
        self.retained.len()
    }

    /// The raw append frame for the current retained prefix, or `None` when no session is
    /// active or nothing is outstanding. The identical frame is used for retransmission.
    pub fn append_message(&self) -> Option<Json> {
        self.append_with_end().map(|(frame, _)| frame)
    }

    pub(crate) fn append_with_end(&self) -> Option<(Json, u64)> {
        if self.session.is_none() || self.retained.is_empty() {
            return None;
        }
        // R-only acknowledgements never release data. Retry from verified D until
        // PostgreSQL commits, then advance; reconnect reuses the identical prefix.
        let frame=protocol::journal_append(&self.stream_id,self.epoch,&[]);
        let mut size=frame.canonical_string().len();
        let mut events=Vec::new();
        let mut through = self.durable;
        for (sequence,event) in &self.retained {
            let next=size+self.event_sizes[sequence]+usize::from(!events.is_empty());
            // Aim for 1 MiB ordinary batches. One larger legal event travels alone.
            if !events.is_empty() && next>1024*1024 {break;}
            events.push(event.to_json());
            through = *sequence;
            size=next;
        }
        Some((frame.set("events",Json::array(events)), through))
    }

    /// Validate one ACK against the exact producer state and apply its progress atomically.
    ///
    /// Accepted only when the session, stream and epoch match the live identity, the
    /// prefixes are causally consistent (`D <= R <= P`), `D` does not regress, the digest
    /// identifies the event at the claimed durable prefix, and every event the ACK would
    /// release is still retained as an identical raw event.
    pub fn validate_ack(&mut self, ack: &JournalAck) -> std::result::Result<AckProgress, AckReject> {
        self.validate_append_ack(ack, self.produced)
    }

    fn validate_append_ack(&mut self, ack: &JournalAck, through: u64) -> std::result::Result<AckProgress, AckReject> {
        // A rejected/duplicate ACK releases nothing: never leave a previous batch takeable.
        self.last_released.clear();
        let current_session = self
            .session
            .clone()
            .ok_or(AckReject::NoActiveSession)?;
        if ack.session_id != current_session {
            return Err(AckReject::StaleSession {
                ack: ack.session_id.clone(),
                current: current_session,
            });
        }
        if ack.stream_id != self.stream_id {
            return Err(AckReject::StreamMismatch {
                ack: ack.stream_id.clone(),
                expected: self.stream_id.clone(),
            });
        }
        if ack.epoch != self.epoch {
            return Err(AckReject::EpochMismatch {
                ack: ack.epoch,
                expected: self.epoch,
            });
        }
        if ack.durable_prefix > self.produced {
            return Err(AckReject::DurableAheadOfProduced {
                ack: ack.durable_prefix,
                produced: self.produced,
            });
        }
        if ack.received_prefix > self.produced {
            return Err(AckReject::ReceivedAheadOfProduced {
                ack: ack.received_prefix,
                produced: self.produced,
            });
        }
        if ack.received_prefix > through {
            return Err(AckReject::AheadOfAppend { received: ack.received_prefix, through });
        }
        if ack.durable_prefix > ack.received_prefix {
            return Err(AckReject::DurableAheadOfReceived {
                durable: ack.durable_prefix,
                received: ack.received_prefix,
            });
        }
        if ack.durable_prefix < self.durable {
            return Err(AckReject::DurableRegression {
                ack: ack.durable_prefix,
                current: self.durable,
            });
        }
        if ack.received_prefix < self.durable {
            return Err(AckReject::ReceivedBelowDurable {
                received: ack.received_prefix,
                durable: self.durable,
            });
        }
        if ack.received_prefix < self.received {
            return Err(AckReject::ReceivedRegression {
                ack: ack.received_prefix,
                current: self.received,
            });
        }
        if ack.durable_prefix == self.durable {
            if ack.verified_digest != self.durable_digest {
                return Err(AckReject::DurableDigestMismatch {
                    sequence: ack.durable_prefix,
                    ack: ack.verified_digest,
                    retained: self.durable_digest,
                });
            }
            let duplicate = ack.received_prefix == self.received;
            self.received = ack.received_prefix;
            self.last_ack_advance = Some(0);
            return Ok(AckProgress {
                session_id: ack.session_id.clone(),
                received_prefix: ack.received_prefix,
                durable_prefix: ack.durable_prefix,
                durable_digest: ack.verified_digest,
                released_events: 0,
                durable_advanced: 0,
                duplicate,
            });
        }
        // Advancing D: every absolute sequence it covers must still be retained identically,
        // and the ACK digest must identify the event at the new prefix (continuous prefix).
        let mut released = 0usize;
        let mut released_bytes = 0u64;
        let mut released_events: Vec<DomainEvent> = Vec::new();
        let mut digest_at_prefix = Digest::ZERO;
        let mut sequence = self.durable + 1;
        while sequence <= ack.durable_prefix {
            match self.retained.get(&sequence) {
                Some(event) => {
                    if sequence == ack.durable_prefix {
                        digest_at_prefix = event.event_id;
                    }
                    released += 1;
                    released_bytes = released_bytes.saturating_add(self.event_sizes[&sequence] as u64);
                    released_events.push(event.clone());
                }
                None => {
                    return Err(AckReject::DurablePrefixNotRetained { sequence });
                }
            }
            sequence += 1;
        }
        if digest_at_prefix != ack.verified_digest {
            return Err(AckReject::DurableDigestMismatch {
                sequence: ack.durable_prefix,
                ack: ack.verified_digest,
                retained: digest_at_prefix,
            });
        }
        let previous_durable = self.durable;
        for sequence in (previous_durable + 1)..=ack.durable_prefix {
            self.retained.remove(&sequence);
            self.event_sizes.remove(&sequence);
        }
        self.pending_bytes = self.pending_bytes.saturating_sub(released_bytes);
        self.released_events_total = self.released_events_total.saturating_add(released as u64);
        self.released_bytes_total = self.released_bytes_total.saturating_add(released_bytes);
        self.last_released = released_events;
        self.durable = ack.durable_prefix;
        self.durable_digest = ack.verified_digest;
        self.received = ack.received_prefix;
        self.last_ack_advance = Some(ack.durable_prefix - previous_durable);
        Ok(AckProgress {
            session_id: ack.session_id.clone(),
            received_prefix: ack.received_prefix,
            durable_prefix: ack.durable_prefix,
            durable_digest: ack.verified_digest,
            released_events: released,
            durable_advanced: ack.durable_prefix - previous_durable,
            duplicate: false,
        })
    }

    /// Parse and validate one `JOURNAL_ACK` frame. A malformed/foreign frame never moves a
    /// watermark.
    pub fn apply_ack_frame(
        &mut self,
        frame: &Json,
    ) -> std::result::Result<AckProgress, AckReject> {
        self.apply_ack_frame_with_header(frame, self.produced).map(|(progress, _)| progress)
    }

    /// Return the already parsed header only after the retained prefix was verified.
    pub(crate) fn apply_ack_frame_with_header(
        &mut self,
        frame: &Json,
        through: u64,
    ) -> std::result::Result<(AckProgress, JournalAck), AckReject> {
        let ack = protocol::journal_ack_from(frame).map_err(|error| AckReject::Malformed {
            detail: error.to_string(),
        })?;
        let progress = self.validate_append_ack(&ack, through)?;
        Ok((progress, ack))
    }

    /// Producer watermarks for status/evidence: intentional separate P/R/D values plus the
    /// exact retained copy accounting (count and bytes) and the capacity/admission signal.
    pub fn watermarks_json(&self) -> Json {
        Json::object()
            .set("stream_id", Json::str(self.stream_id.clone()))
            .set("epoch", Json::int(self.epoch as i64))
            .set("produced_prefix", Json::int(self.produced as i64))
            .set("received_prefix", Json::int(self.received as i64))
            .set("durable_prefix", Json::int(self.durable as i64))
            .set("durable_digest", Json::str(self.durable_digest.hex()))
            .set("retained_events", Json::int(self.retained.len() as i64))
            .set("pending_bytes", Json::int(self.pending_bytes as i64))
            .set("max_retained", Json::int(self.max_retained as i64))
            .set("capacity_blocked", Json::Bool(self.capacity_blocked()))
            .set("session_connected", Json::Bool(self.session.is_some()))
            .set("session_start_durable_prefix", self.session.as_ref()
                .map_or(Json::Null, |_| Json::int(self.session_start_durable as i64)))
            .set("last_ack_durable_advance", self.last_ack_advance
                .map_or(Json::Null, |delta| Json::int(delta as i64)))
            .set(
                "released_events_total",
                Json::int(self.released_events_total as i64),
            )
            .set(
                "released_bytes_total",
                Json::int(self.released_bytes_total as i64),
            )
            .set(
                "session",
                match &self.session {
                    Some(session) => Json::str(session.clone()),
                    None => Json::Null,
                },
            )
    }
}

pub fn run(config_path: &Path) -> Result<()> {
    let config = JournalConfig::load(config_path)?;
    let fault_context = crate::faults::Context::beside(&config.ready_file, None, None, None);
    let faults = std::sync::Arc::new(crate::faults::Observer::spawn(fault_context.clone()));
    let boot = boot_namespace(&config.boot_file)
        .map_err(|e| EconError::InvalidInput(format!("boot: {e}")))?;
    std::fs::create_dir_all(&config.state_dir)
        .map_err(|e| EconError::InvalidInput(format!("state dir: {e}")))?;
    let mut pg = PgConnection::connect(&config.pg)
        .map_err(|e| EconError::InvalidInput(format!("pg connect: {e}")))?;
    ensure_schema(&mut pg)?;
    if config.identity_index.enabled {
        ensure_identity_schema(&mut pg)?;
    }
    let prefix_publisher = if config.rolling_prefix {
        prefix::ensure_schema(&mut pg)?;
        Some(prefix::HeadPublisher::start(config.state_dir.clone())?)
    } else { None };
    let streams = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let listener = bind(&config.bind)
        .map_err(|e| EconError::InvalidInput(format!("bind journal: {e}")))?;
    let ready = Json::object()
        .set("status", Json::str("READY"))
        .set("bind", Json::str(listener.local_addr().map(|a| a.to_string()).unwrap_or_default()))
        .set("pg_backend_pid", Json::int(pg.backend_pid as i64))
        .set("rolling_prefix", Json::Bool(config.rolling_prefix))
        .set("pid", Json::int(std::process::id() as i64))
        .set(
            "identity_index",
            Json::str(if config.identity_index.enabled {
                IDENTITY_INDEX_SCHEMA
            } else {
                "disabled"
            }),
        );
    let _ = jsonutil::save(&config.ready_file, &ready);
    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {continue;};
        let streams = streams.clone();
        let boot = boot.clone();
        let config = config.clone();
        let faults = faults.clone();
        let fault_context = fault_context.clone();
        let prefix_publisher = prefix_publisher.clone();
        std::thread::spawn(move || {
            if let Err(err) = serve_session(stream, &config, &boot, streams, prefix_publisher.as_ref()) {
                let reason = crate::faults::reason(&err);
                faults.queue(fault_context.observe("JOURNAL", "JOURNAL_SESSION", "INTERRUPTED", reason));
                eprintln!("Journal connection closed: {reason}");
            }
        });
    }
    Ok(())
}

type JournalStreams = std::sync::Arc<std::sync::Mutex<BTreeMap<String,std::sync::Arc<std::sync::Mutex<Option<StreamState>>>>>>;

fn durable_matches(pg: &mut PgConnection, stream_id: &str, epoch: u64, duplicates: &[&DomainEvent]) -> Result<bool> {
    let expected = duplicates.iter().map(|event| format!("({}::bigint,{},{}::jsonb)",
        event.sequence, pg::quote_literal(&event.event_id.hex()),
        pg::quote_literal(&event.to_json().canonical_string()),
    )).collect::<Vec<_>>().join(",");
    let rows = pg.simple_query_bounded(&format!(
        "SELECT count(*) FROM (VALUES {expected}) AS sent(sequence,event_id,payload) \
         JOIN myrmeon_journal.journal_events AS stored ON stored.stream_id={} AND stored.epoch={epoch} \
         AND stored.sequence=sent.sequence AND stored.event_id=sent.event_id AND stored.payload=sent.payload",
        pg::quote_literal(&stream_id),
    ), pg::QueryBudget::SMALL).map_err(|e| EconError::InvalidInput(format!("pg duplicate envelope verification: {e}")))?;
    let matched = rows.first().and_then(|row| row.first()).and_then(Option::as_deref)
        .and_then(|count| count.parse::<usize>().ok());
    Ok(matched == Some(duplicates.len()))
}

// A different lane directory must not permit another PAPER writer to
// start at the same empty stream. Use the actual database session, separate
// from the short transaction locks used to commit each batch. The stream
// lease ends on disconnect. The PAPER namespace assignment survives it.
fn claim_paper_writer(pg: &mut PgConnection, id: &str) -> Result<bool> {
    let domain = id.strip_prefix("domain:").ok_or(EconError::Unsupported("PAPER domain required"))?;
    myrmeon_core::ids::RiskDomainId::new(domain)?;
    let name = pg::quote_literal(&format!("myrmeon-paper-writer/1:{id}"));
    let rows = pg.simple_query(&format!(
        "SELECT CASE WHEN pg_try_advisory_lock(hashtextextended({name}, 0)) THEN 1 ELSE 0 END"
    )).map_err(|_| EconError::Unsupported("PAPER writer check unavailable"))?;
    match rows.as_slice() {
        [row] if row.len() == 1 && row[0].as_deref() == Some("1") => Ok(true),
        [row] if row.len() == 1 && row[0].as_deref() == Some("0") => Ok(false),
        _ => Err(EconError::Unsupported("invalid PAPER writer result")),
    }
}

fn serve_session(
    mut stream: std::net::TcpStream, config: &JournalConfig, boot: &str, streams: JournalStreams,
    prefix_publisher: Option<&prefix::HeadPublisher>,
) -> Result<()> {
    use std::io::Write;
    if set_timeouts(&stream,60_000,60_000).is_err() || handshake_server(&mut stream,&config.token,boot).is_err() {return Ok(());}
    let mut pg = PgConnection::connect(&config.pg).map_err(|e|EconError::InvalidInput(format!("Journal stream PG connect: {e}")))?;
    let mut acks_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config.state_dir.join("acks.jsonl"))
        .map_err(|e| EconError::InvalidInput(format!("acks log: {e}")))?;
    let mut append_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config.state_dir.join("appends.jsonl"))
        .map_err(|e| EconError::InvalidInput(format!("append log: {e}")))?;
    let mut error_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config.state_dir.join("errors.jsonl"))
        .map_err(|e| EconError::InvalidInput(format!("error log: {e}")))?;
        let session = format!("journal-{}-{}", std::process::id(), jsonutil::now_ns());
        let mut paper_writer = None;
        let mut paper_owner = None;
        let welcome = protocol::message(protocol::WELCOME)
            .set("paper_stream_writer", Json::Bool(true))
            .set(paper_namespace::FIELD, Json::str(paper_namespace::VERSION))
            .set("session", Json::str(session.clone()))
            .set("pid", Json::int(std::process::id() as i64));
        if write_frame(&mut stream, &welcome).is_err() {
            return Ok(());
        }
        {
            use std::io::Write as _;
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(config.state_dir.join("connections.jsonl"))
            {
                let _ = writeln!(
                    log,
                    "{}",
                    Json::object()
                        .set("event", Json::str("accepted"))
                        .set("session", Json::str(session.clone()))
                        .canonical_string()
                );
            }
        }
        loop {
            let Ok(message) = read_frame(&mut stream) else {
                {
                    use std::io::Write as _;
                    if let Ok(mut log) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(config.state_dir.join("connections.jsonl"))
                    {
                        let _ = writeln!(
                            log,
                            "{}",
                            Json::object()
                                .set("event", Json::str("closed"))
                                .set("session", Json::str(session.clone()))
                                .canonical_string()
                        );
                    }
                }
                break;
            };
            if message.str_field("type") == Ok(protocol::JOURNAL_PAPER_WRITER) {
                let id = message.str_field("stream_id")?;
                if paper_writer.is_some() || message.str_field("session")? != session
                    || message.str_field(paper_namespace::FIELD) != Ok(paper_namespace::VERSION) {
                    return Err(EconError::Conflict { what: "unexpected PAPER writer request" });
                }
                let acquired = claim_paper_writer(&mut pg, id)?;
                write_frame(&mut stream, &protocol::message(protocol::JOURNAL_PAPER_WRITER)
                    .set("session", Json::str(&session)).set("stream_id", Json::str(id))
                    .set(paper_namespace::FIELD, Json::str(paper_namespace::VERSION))
                    .set("acquired", Json::Bool(acquired)))
                    .map_err(|e| EconError::InvalidInput(e.to_string()))?;
                if !acquired { return Ok(()); }
                paper_writer = Some(id.to_owned());
                continue;
            }
            if message.str_field("type") == Ok(protocol::JOURNAL_PAPER_NAMESPACE) {
                let id = paper_writer.as_deref().filter(|_| paper_owner.is_none())
                    .ok_or(EconError::Unsupported("PAPER namespace requires one stream claim"))?;
                paper_owner = Some(paper_namespace::Owner::accept(&mut pg, &mut stream, id, &session, &message)?);
                continue;
            }
            if message.str_field("type") == Ok(protocol::JOURNAL_VERIFY) {
                let (id, epoch, events) = protocol::journal_append_from(
                    &message.set("type", Json::str(protocol::JOURNAL_APPEND)))?;
                let rows = events.iter().collect::<Vec<_>>();
                let verified = !rows.is_empty() && durable_matches(&mut pg, &id, epoch, &rows)?;
                write_frame(&mut stream, &protocol::message(protocol::JOURNAL_VERIFY)
                    .set("verified", Json::Bool(verified)))
                    .map_err(|e| EconError::InvalidInput(e.to_string()))?;
                continue;
            }
            if message.str_field("type") == Ok(protocol::JOURNAL_PING) {
                pg.simple_query("SELECT 1").map_err(|_| EconError::InvalidInput("Journal database unavailable".into()))?;
                write_frame(&mut stream, &protocol::message(protocol::JOURNAL_PONG))
                    .map_err(|e| EconError::InvalidInput(e.to_string()))?;
                continue;
            }
            if message.str_field("type") == Ok(protocol::JOURNAL_ADOPT_CHAIN) {
                if !config.rolling_prefix {
                    write_frame(&mut stream, &protocol::error_message(
                        "JOURNAL_CHAIN_DISABLED", "rolling Journal prefix is disabled",
                    )).map_err(|error| EconError::InvalidInput(error.to_string()))?;
                    continue;
                }
                let id = message.str_field("stream_id")?;
                let expected = prefix::Head {
                    epoch: message.uint_field("last_epoch")?,
                    sequence: message.uint_field("durable_prefix")?,
                    event_id: Digest::parse_hex(message.str_field("durable_digest")?)?,
                };
                let slot = streams.lock().map_err(|_| EconError::Conflict { what: "Journal stream registry" })?
                    .entry(id.to_owned()).or_default().clone();
                let mut holder = slot.lock().map_err(|_| EconError::Conflict { what: "Journal stream owner" })?;
                let result = prefix::admit(&mut pg, &config.state_dir, id, expected);
                // A commit may outlive its reply. Force the next append to load PG.
                *holder = None;
                let chain = result?;
                let reply = chain.describe(id, protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
                    .set("identity_index_enabled", Json::Bool(config.identity_index.enabled))
                    .set("stream_id", Json::str(id))
                    .set("last_epoch", Json::int(expected.epoch as i64))
                    .set("durable_prefix", Json::int(expected.sequence as i64))
                    .set("durable_digest", Json::str(expected.event_id.hex())));
                write_frame(&mut stream, &reply)
                    .map_err(|error| EconError::InvalidInput(error.to_string()))?;
                continue;
            }
            if message.str_field("type")==Ok(protocol::JOURNAL_STREAM_HEAD) {
                let id=message.str_field("stream_id")?;
                let literal=pg::quote_literal(id);
                #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                let verify_empty = message.get("verify_empty_spot_watermark") == Some(&Json::Bool(true))
                    && !config.rolling_prefix && !config.identity_index.enabled;
                #[cfg(not(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures")))]
                let verify_empty = false;
                // Fence an append whose client died while its backend was still committing.
                if config.rolling_prefix || verify_empty {
                    pg.simple_query(&stream_transaction_start(id))
                        .map_err(|error| EconError::InvalidInput(error.to_string()))?;
                }
                let chain = if config.rolling_prefix {
                    prefix::load(&mut pg, &config.state_dir, id)?
                } else {
                    None
                };
                let rows=pg.simple_query(&format!("SELECT GREATEST(s.epoch,COALESCE((SELECT MAX(epoch) FROM myrmeon_journal.journal_events WHERE stream_id={literal}),0)), \
                    COALESCE(w.durable_prefix,0), COALESCE(w.durable_digest,repeat('0',64)), s.epoch, \
                    (SELECT payload->>'schema' FROM myrmeon_journal.journal_events WHERE stream_id={literal} ORDER BY epoch, sequence LIMIT 1) \
                    FROM (SELECT COALESCE(MAX(epoch),0) AS epoch FROM myrmeon_journal.journal_streams WHERE stream_id={literal}) s \
                    LEFT JOIN LATERAL (SELECT durable_prefix,durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id={literal} AND durable_prefix>0 ORDER BY epoch DESC LIMIT 1) w ON TRUE"))
                    .map_err(|err|EconError::InvalidInput(format!("read prior stream epoch: {err}")))?;
                let epoch=rows.first().and_then(|r|r.first()).and_then(Option::as_ref).and_then(|s|s.parse::<i64>().ok())
                    .filter(|n|*n>=0).ok_or_else(||EconError::InvalidInput("unverified stream head".into()))?;
                let row = &rows[0];
                let prefix = row.get(1).and_then(Option::as_deref).and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n >= 0).ok_or(EconError::Unsupported("invalid durable stream head"))?;
                let digest = Digest::parse_hex(row.get(2).and_then(Option::as_deref).unwrap_or(""))?;
                let watermark_epoch = row.get(3).and_then(Option::as_deref).and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n >= 0).ok_or(EconError::Unsupported("invalid durable watermark epoch"))?;
                let reply = protocol::message(protocol::JOURNAL_STREAM_HEAD).set("stream_id",Json::str(id))
                    .set("first_event_schema", row.get(4).and_then(Option::as_deref).map_or(Json::Null, Json::str))
                    .set("last_epoch", Json::int(epoch)).set("watermark_epoch", Json::int(watermark_epoch))
                    .set("durable_prefix", Json::int(prefix))
                    .set("durable_digest", Json::str(digest.hex()));
                #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                let reply = if verify_empty
                    && epoch > 0 && epoch == watermark_epoch && prefix == 0 && digest == Digest::ZERO
                    && empty_spot_witness_absent(&config.state_dir, id)
                    && crate::recovery::empty_spot::verified_zero(&mut pg, id, epoch as u64)?
                {
                    reply.set("verified_empty_watermark", Json::Bool(true))
                } else { reply };
                let reply = if let Some(chain) = chain {
                    chain.describe(id, reply.set("identity_index_enabled", Json::Bool(config.identity_index.enabled)))
                } else { reply };
                if config.rolling_prefix || verify_empty {
                    pg.simple_query("COMMIT").map_err(|error| EconError::InvalidInput(error.to_string()))?;
                }
                write_frame(&mut stream,&reply).map_err(|e|EconError::InvalidInput(format!("stream head reply: {e}")))?;
                continue;
            }
            if message.str_field("type") != Ok(protocol::JOURNAL_APPEND) {
                let _ = write_frame(
                    &mut stream,
                    &protocol::error_message("UNEXPECTED", "journal accepts only appends"),
                );
                continue;
            }
            let parsed = protocol::journal_append_from(&message);
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(config.state_dir.join("frames.jsonl"))
            {
                use std::io::Write as _;
                let _ = writeln!(
                    log,
                    "{}",
                    Json::object()
                        .set("type", Json::str(message.str_field("type").unwrap_or("")))
                        .set("ok", Json::Bool(parsed.is_ok()))
                        .set(
                            "detail",
                            Json::str(match &parsed {
                                Ok(_) => String::new(),
                                Err(err) => err.to_string(),
                            })
                        )
                        .canonical_string()
                );
            }
            let Ok((stream_id, epoch, events)) = parsed else {
                let _ = write_frame(
                    &mut stream,
                    &protocol::error_message("BAD_APPEND", "invalid append"),
                );
                continue;
            };
            if paper_writer.as_ref().is_some_and(|id| id != &stream_id) {
                return Err(EconError::Conflict { what: "PAPER writer stream changed" });
            }
            if paper_writer.is_some() && paper_owner.is_none()
                || paper_owner.as_ref().is_some_and(|owner| events.iter().any(|e| !owner.covers(e)))
                || paper_owner.is_none() && events.iter().any(paper_namespace::paper_admission)
            {
                return Err(EconError::Conflict { what: "PAPER client namespace changed or missing" });
            }
            let slot = streams.lock().map_err(|_|EconError::Conflict{what:"Journal stream registry"})?
                .entry(stream_id.clone()).or_default().clone();
            let mut holder = slot.lock().map_err(|_|EconError::Conflict{what:"Journal stream owner"})?;
            if holder.is_none() {
                if !config.rolling_prefix
                    && prefix::witness_path(&config.state_dir, &stream_id).try_exists()
                        .map_err(|error| EconError::InvalidInput(error.to_string()))?
                {
                    return Err(EconError::Conflict {
                        what: "rolling Journal prefix is disabled for an admitted stream",
                    });
                }
                let load = match load_stream_with_prefix(
                    &mut pg, &stream_id, epoch, &config.identity_index,
                    config.rolling_prefix.then_some(config.state_dir.as_path()),
                ) {
                    Ok(Some(load)) => load,
                    Ok(None) => {
                        let _ = write_frame(
                            &mut stream,
                            &protocol::error_message(
                                "EPOCH_MISMATCH",
                                "stream epoch is older than the durable generation",
                            ),
                        );
                        continue;
                    }
                    // Inconsistent durable history (e.g. pre-R02 per-epoch sequence reset
                    // or a tampered watermark): fail this session closed, but keep the
                    // Journal alive for other streams instead of exiting the process.
                    Err(EconError::Conflict { .. }) => {
                        let _ = write_frame(
                            &mut stream,
                            &protocol::error_message(
                                "STALE_EPOCH_STATE",
                                "durable journal history is not a contiguous absolute stream",
                            ),
                        );
                        continue;
                    }
                    Err(error) => {
                        // Loading can itself commit an adopted/repaired watermark.
                        // An unknown reply must not leave a previous generation cached.
                        *holder = None;
                        return Err(error);
                    }
                };
                let mut state = StreamState::new(load.epoch, load.base, load.base_digest);
                state.received = load.received;
                state.durable = load.durable;
                state.durable_digest = load.durable_digest;
                state.identity = load.identity;
                state.prefix = load.prefix;
                // load_stream already verified/advanced D under the database stream
                // lock and committed any repaired watermark before publishing it.
                // PG has already authenticated the durable prefix. This copy is
                // diagnostic only; never allow a damaged sidecar to block recovery.
                let identity = Digest::of(stream_id.as_bytes()).hex();
                // Rolling streams retain the previous diagnostic segments and start a
                // new one per Journal process, so a fresh process opens no old log body.
                let name = match prefix_publisher.filter(|_| state.prefix.is_some()) {
                    Some(publisher) => format!("journal-{identity}-{}.jsonl", publisher.diagnostic_segment),
                    None => format!("journal-{identity}.jsonl"),
                };
                let path = config.state_dir.join(name);
                state.local = match DurableLog::open(&path) {
                    Ok(log) => Some(log),
                    Err(error) => {
                        // Keep the original bytes as evidence; do not truncate or
                        // try to repair an untrusted diagnostic digest chain.
                        eprintln!("Journal diagnostic copy unavailable for {stream_id}: {error}");
                        let _ = writeln!(error_log, "{}", Json::object()
                            .set("error", Json::str("LOCAL_DIAGNOSTIC_OPEN_FAILED"))
                            .set("stream_id", Json::str(&stream_id))
                            .set("detail", Json::str(error.to_string())).canonical_string());
                        None
                    }
                };
                *holder = Some(state);
            }
            let state = holder.as_mut().expect("loaded stream state");
            if epoch < state.epoch {
                // A stale runtime generation must never move the absolute D backwards.
                let _ = write_frame(
                    &mut stream,
                    &protocol::error_message("EPOCH_MISMATCH", "stream epoch regression"),
                );
                continue;
            }
            if epoch > state.epoch {
                // New runtime generation of the same continuous economic stream: keep the
                // absolute D as the new epoch's base and persist it under the new epoch so
                // the per-(stream, epoch) watermark rows stay absolute and monotone.
                let load = match load_stream_with_prefix(
                    &mut pg, &stream_id, epoch, &config.identity_index,
                    config.rolling_prefix.then_some(config.state_dir.as_path()),
                ) {
                    Ok(Some(load)) => load,
                    Ok(None) => {
                        let _ = write_frame(
                            &mut stream,
                            &protocol::error_message("EPOCH_MISMATCH", "stream epoch regression"),
                        );
                        continue;
                    }
                    Err(EconError::Conflict { .. }) => {
                        let _ = write_frame(
                            &mut stream,
                            &protocol::error_message(
                                "STALE_EPOCH_STATE",
                                "durable journal history is not a contiguous absolute stream",
                            ),
                        );
                        continue;
                    }
                    Err(error) => {
                        // The newer epoch may have committed even if this connection
                        // lost its COMMIT reply. No other session may keep the old epoch.
                        *holder = None;
                        return Err(error);
                    }
                };
                state.switch_epoch(load);
            }
            let mut accepted = Vec::new();
            let mut conflict = None;
            let mut incoming = BTreeMap::new();
            let mut duplicates = Vec::new();
            for event in &events {
                if event.sequence == 0 {
                    conflict = Some("sequence zero".to_string());
                    break;
                }
                if event.stream_epoch != epoch {
                    conflict = Some(format!(
                        "event epoch {} does not match append epoch {}",
                        event.stream_epoch, epoch
                    ));
                    break;
                }
                if let Some(previous) = incoming.insert(event.sequence, event) {
                    if previous.event_id != event.event_id
                        || previous.to_json() != event.to_json()
                    {
                        conflict=Some(format!("different event at repeated sequence {}",event.sequence));
                        break;
                    }
                    continue;
                }
                match state.received.get(&event.sequence) {
                    Some((digest, earlier)) if digest == &event.event_id
                        && earlier.to_json() == event.to_json() => {}
                    Some(_) => {
                        conflict = Some(format!("sequence {} digest conflict", event.sequence));
                        break;
                    }
                    None => {
                        if event.sequence <= state.durable {
                            if event.sequence <= state.base {
                                conflict=Some(format!("sequence {} belongs to an earlier epoch",event.sequence));
                                break;
                            }
                            duplicates.push(event);
                            continue;
                        }
                        accepted.push(event.clone());
                    }
                }
                if state.received.len() + accepted.len() > config.max_received {
                    conflict = Some("journal received buffer full".to_string());
                    break;
                }
            }
            if conflict.is_none() && !duplicates.is_empty() {
                if !durable_matches(&mut pg, &stream_id, epoch, &duplicates)? {
                    conflict = Some("durable duplicate envelope mismatch".into());
                }
            }
            if let Some(detail) = conflict {
                let _ = write_frame(
                    &mut stream,
                    &protocol::error_message("CONFLICT", &detail),
                );
                let ack = ack_for(&stream_id, state, &session);
                let _ = write_frame(&mut stream, &ack_frame(&ack, state.prefix));
                continue;
            }
            if !accepted.is_empty() {
                // Local copy first (owned by the Journal until D), then PostgreSQL commit.
                if let Some(local) = state.local.as_mut() {
                    let copied = (|| {
                        for event in &accepted { local.append(&event.to_json(), false)?; }
                        local.sync()
                    })();
                    if let Err(error) = copied {
                        eprintln!("Journal diagnostic copy retired for {stream_id}: {error}");
                        let _ = writeln!(error_log, "{}", Json::object()
                            .set("error", Json::str("LOCAL_DIAGNOSTIC_APPEND_FAILED"))
                            .set("stream_id", Json::str(&stream_id))
                            .set("detail", Json::str(error.to_string())).canonical_string());
                        state.local = None;
                    }
                }
                let (mut next,mut digest)=(state.durable,state.durable_digest);
                let contiguous = |sequence| incoming.get(&sequence).copied()
                    .or_else(|| state.received.get(&sequence).map(|(_, event)| event));
                while let Some(event) = contiguous(next + 1) {
                    next += 1;
                    digest = event.event_id;
                }
                let buffered;
                let mut prefix = match state.prefix {
                    None => AppendPrefix::Disabled,
                    Some(chain) if accepted.len() as u64 == next - state.durable
                        && accepted.iter().enumerate().all(|(i, event)| event.sequence == state.durable + 1 + i as u64) => {
                        AppendPrefix::Contiguous { chain, guard: chain.guard_sql(&stream_id, state.epoch, state.durable, state.durable_digest) }
                    }
                    Some(chain) => {
                        buffered = chain.extend(&stream_id, state.epoch, state.durable, state.durable_digest,
                            (state.durable + 1..=next).map(|sequence| contiguous(sequence).expect("contiguous range")));
                        AppendPrefix::PreviouslyReceived(&buffered)
                    }
                };
                let identity_previous = if config.identity_index.enabled {
                    Some(state.identity.clone().ok_or_else(|| EconError::Conflict {
                        what: "IDENTITY_INDEX_UNAVAILABLE: enabled stream has no identity coverage state",
                    })?)
                } else {
                    None
                };
                match persist_journal_batch(
                    &mut pg,
                    &stream_id,
                    state.epoch,
                    &accepted,
                    next,
                    &digest,
                    identity_previous.as_ref().map(|previous| (&config.identity_index, previous)),
                    &mut prefix,
                ) {
                    Ok(next_identity) => {
                        if let Some(chain) = prefix.chain() {
                            state.prefix = Some(chain);
                            if next / prefix::WITNESS_STRIDE > state.durable / prefix::WITNESS_STRIDE {
                                if let Some(publisher) = prefix_publisher {
                                    publisher.publish(&stream_id, chain);
                                }
                            }
                        }
                        if let Some(next_identity) = next_identity {
                            state.identity = Some(next_identity);
                        }
                        for event in accepted {
                            state
                                .received
                                .insert(event.sequence, (event.event_id, event));
                        }
                        // Advance the absolute durable prefix over contiguous sequences.
                        state.advance_durable();
                    }
                    Err(err) => {
                        let _ = writeln!(
                            error_log,
                            "{}",
                            Json::object()
                                .set("error", Json::str(err.to_string()))
                                .set(
                                    "sequences",
                                    Json::array(
                                        accepted
                                            .iter()
                                            .map(|e| Json::int(e.sequence as i64))
                                            .collect()
                                    )
                                )
                                .canonical_string()
                        );
                        let _ = error_log.flush();
                        // A failed batch may already have committed before its reply was
                        // lost. Neither this PG client nor the cached D/received set is
                        // sufficient evidence for another append. Invalidate under the
                        // existing per-stream lock, including every session's shared slot,
                        // and retire the session. The next authenticated session gets a
                        // fresh PG connection and reloads/validates the durable prefix and
                        // persisted out-of-order rows before classifying any resend.
                        // Uncommitted input remains owned by the producer until a verified
                        // D ACK; the local diagnostic log is never a substitute for PG.
                        *holder = None;
                        drop(holder);
                        drop(pg);
                        let _ = write_frame(
                            &mut stream,
                            &protocol::error_message("PG_UNAVAILABLE", &err.to_string()),
                        );
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        return Err(err);
                    }
                }
            }
            let seq_list: Vec<i64> = events.iter().map(|e| e.sequence as i64).collect();
            let _ = writeln!(
                append_log,
                "{}",
                Json::object()
                    .set("sequences", Json::array(seq_list.into_iter().map(Json::int).collect()))
                    .canonical_string()
            );
            let ack = ack_for(&stream_id, state, &session);
            let prefix = state.prefix;
            drop(holder);
            let line = Json::object()
                .set("ack", ack.to_json())
                .set("received_events", Json::int(events.len() as i64));
            let _ = writeln!(acks_log, "{}", line.canonical_string());
            let _ = acks_log.flush();
            // Hold the actual post-commit reply until the private recovery
            // test kills this Journal process. The owner lock is released,
            // so a second session can also exercise the stale writer fence.
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "local-covered-journal"))]
            if stream_id == "domain:dated" && config.rolling_prefix {
                let gate = config.state_dir.join(format!("test-epoch-{}-{}", epoch, ack.durable_prefix));
                if gate.is_file() {
                    crate::jsonutil::save_bytes_durable(
                        &gate.with_extension("committed"), ack.verified_digest.hex().as_bytes(),
                    )?;
                    // No path to a late ACK. The guarded parent owns the child lifetime.
                    return read_frame(&mut stream)
                        .map(|_| ()).map_err(|e| EconError::InvalidInput(e.to_string()));
                }
            }
            // Controlled process probe only. Commit the close marker normally,
            // then lose the response on every resend until the fixture releases it.
            #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            if events.iter().any(|event| event.event_type == myrmeon_core::event::DomainEventType::ShutdownBoundaryRecorded)
                && config.state_dir.join("test-drop-close-ack").is_file()
            {
                let _ = std::fs::write(config.state_dir.join("test-close-ack-withheld"), b"withheld");
                let _ = stream.shutdown(std::net::Shutdown::Both);
                break;
            }
            if write_frame(&mut stream, &ack_frame(&ack, prefix)).is_err() {
                break;
            }
        }
    Ok(())
}

#[cfg(test)]
#[path = "journal_fault_tests.rs"]
mod fault_tests;

#[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
fn empty_spot_witness_absent(directory: &Path, stream: &str) -> bool {
    // A cold append would reject an admitted rolling stream. A dangling
    // witness or an unavailable state directory is insufficient evidence too.
    directory.is_dir() && matches!(
        std::fs::symlink_metadata(prefix::witness_path(directory, stream)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::event::DomainEventType;
    use myrmeon_core::ids::{LogicalRunId, RiskDomainId};
    use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
    use myrmeon_platform::ipc::{handshake_client, read_frame, write_frame, PeerRole};
    use std::net::TcpStream;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    include!("journal_venue_ownership_tests.rs");
    include!("journal_prefix_append_benchmark.rs");

    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    #[test]
    fn b1_empty_spot_requires_a_verifiably_absent_rolling_witness() {
        let dir = std::env::temp_dir().join(format!("spot-witness-{}-{}", std::process::id(), crate::jsonutil::now_ns()));
        let stream = "domain:empty";
        assert!(!empty_spot_witness_absent(&dir, stream));
        std::fs::create_dir(&dir).unwrap();
        assert!(empty_spot_witness_absent(&dir, stream));
        let path = prefix::witness_path(&dir, stream);
        std::fs::write(&path, b"stale").unwrap();
        assert!(!empty_spot_witness_absent(&dir, stream));
        assert!(!empty_spot_witness_absent(&path, stream));
        assert!(empty_spot_witness_absent(&dir, "domain:other"));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn live_pg_config() -> Option<PgConfig> {
        let port = std::env::var("MYRMEON_TEST_PG_PORT").ok()?.parse::<u16>().ok()?;
        Some(PgConfig {
            host: std::env::var("MYRMEON_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
            port,
            user: std::env::var("MYRMEON_TEST_PG_USER").unwrap_or_else(|_| "myrmeon_c".into()),
            password: std::env::var("MYRMEON_TEST_PG_PASSWORD")
                .unwrap_or_else(|_| "myrmeon_c_test_pw".into()),
            database: std::env::var("MYRMEON_TEST_PG_DATABASE")
                .unwrap_or_else(|_| "myrmeon_c_test".into()),
            application_name: "myrmeon-c-journal-live-test".into(),
            connect_timeout_ms: 5_000,
        })
    }

    fn test_event(sequence: u64, epoch: u64, decision_suffix: &str) -> DomainEvent {
        let timeline = TimelineId::new("tl-journal-live-test").unwrap();
        let logical = LogicalTime::new(timeline.clone(), sequence as i64 * 1_000);
        let mono = MonoTime::new("boot-journal-live-test", sequence as i64 * 1_000);
        DomainEvent::issue(
            RiskDomainId::new("journal-live-risk").unwrap(),
            epoch,
            sequence,
            DomainEventType::DecisionAccepted,
            Json::object()
                .set(
                    "decision_key",
                    Json::str(format!("dk-{epoch}-{sequence}-{decision_suffix}")),
                )
                .set("payload_digest", Json::str("00".repeat(32))),
            None,
            None,
            None,
            None,
            LogicalRunId::new("run-journal-live").unwrap(),
            1,
            sequence,
            Vec::new(),
            logical,
            mono,
            "journal-live-test",
        )
    }

    fn read_error_frame(stream: &mut TcpStream) -> Json {
        let frame = read_frame(stream).expect("error frame");
        assert_eq!(
            frame.str_field("type").expect("frame type"),
            "ERROR",
            "expected an ERROR frame, got {}",
            frame.canonical_string()
        );
        frame
    }

    fn read_ack(stream: &mut TcpStream) -> JournalAck {
        protocol::journal_ack_from(&read_frame(stream).expect("ack frame")).expect("journal ack")
    }

    /// Live end-to-end check of the rewritten PostgreSQL client + R02 epoch continuity: a
    /// real Journal process path authenticates with the server's SCRAM-SHA-256 challenge
    /// through the mature `postgres` crate, commits durable batches for runtime epochs 1..4
    /// of ONE absolute economic stream, acknowledges ABSOLUTE P/R/D watermarks (epoch 1:
    /// D=3, epoch 2: D=6, epoch 3: D=8, epoch 4: D=10), tolerates identical resends,
    /// rejects stale epochs/forks, buffers received gaps and is readable back from
    /// PostgreSQL. Requires `MYRMEON_TEST_PG_PORT` with a disposable database.
    #[test]
    fn live_journal_commits_durable_prefix_through_mature_pg_client() {
        let Some(pg_config) = live_pg_config() else {
            eprintln!("SKIP live_journal_commits_durable_prefix_through_mature_pg_client: MYRMEON_TEST_PG_PORT not set");
            return;
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!(
                "myrmeon-journal-live-{}-{}",
                std::process::id(),
                nanos
            ));
        eprintln!("LIVE_PG journal::live_journal_commits_durable_prefix_through_mature_pg_client starting");
        std::fs::create_dir_all(&dir).expect("journal test dir");
        let boot_file = dir.join("boot-namespace.txt");
        let boot = boot_namespace(&boot_file).expect("boot namespace");
        let token = "journal-live-test-token";
        let config_path = dir.join("journal.json");
        let config_json = Json::object()
            .set("bind", Json::str("127.0.0.1:0"))
            .set("token", Json::str(token))
            .set("boot_file", Json::str(boot_file.to_string_lossy().to_string()))
            .set("state_dir", Json::str(dir.join("state").to_string_lossy().to_string()))
            .set("ready_file", Json::str(dir.join("ready.json").to_string_lossy().to_string()))
            .set("max_received", Json::int(3))
            .set(
                "pg",
                Json::object()
                    .set("host", Json::str(pg_config.host.clone()))
                    .set("port", Json::int(pg_config.port as i64))
                    .set("user", Json::str(pg_config.user.clone()))
                    .set("password", Json::str(pg_config.password.clone()))
                    .set("database", Json::str(pg_config.database.clone())),
            );
        jsonutil::save(&config_path, &config_json).expect("journal config");
        std::thread::spawn(move || {
            let _ = run(&config_path);
        });
        let ready_path = dir.join("ready.json");
        let mut ready = None;
        for _ in 0..400 {
            if let Ok(value) = jsonutil::load(&ready_path) {
                ready = Some(value);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let ready = ready.expect("journal ready file");
        assert_eq!(ready.str_field("status").unwrap(), "READY");
        let bind = ready.str_field("bind").unwrap().to_string();
        let mut stream = TcpStream::connect(&bind).expect("connect live journal");
        set_timeouts(&stream, 5_000, 5_000).expect("socket timeouts");
        let welcome =
            handshake_client(&mut stream, PeerRole::Journal, token, &boot, "journal-live-session")
                .expect("journal handshake");
        assert_eq!(welcome.str_field("type").unwrap(), "WELCOME");

        let stream_id = format!("domain:journal-live-{}", std::process::id());
        // R02: ONE absolute economic stream across runtime epochs. Epoch 1 durably ends at
        // absolute sequence 3; epoch 2 must be accepted and continue at 4..=6 with an
        // ABSOLUTE ACK, and epoch 3 at 7..=8.
        let epoch_one: Vec<DomainEvent> = (1..=3).map(|s| test_event(s, 1, "a")).collect();
        let append_one = protocol::journal_append(&stream_id, 1, &epoch_one);
        write_frame(&mut stream, &append_one).expect("epoch1 append");
        let ack = read_ack(&mut stream);
        assert_eq!(ack.stream_id, stream_id);
        assert_eq!(ack.epoch, 1);
        assert_eq!(ack.received_prefix, 3);
        assert_eq!(ack.durable_prefix, 3);
        assert_eq!(ack.verified_digest, epoch_one[2].event_id);

        // Identical resend: idempotent, the absolute durable prefix does not move.
        write_frame(&mut stream, &append_one).expect("epoch1 resend");
        let resent = read_ack(&mut stream);
        assert_eq!(resent.durable_prefix, 3);
        assert_eq!(resent.verified_digest, ack.verified_digest);

        // New runtime epoch continues the same absolute stream at 4..=6. Before R02 this
        // was rejected with EPOCH_MISMATCH and no second epoch could ever be durable.
        let epoch_two: Vec<DomainEvent> = (4..=6).map(|s| test_event(s, 2, "b")).collect();
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 2, &epoch_two),
        )
        .expect("epoch2 append");
        let ack_two = read_ack(&mut stream);
        assert_eq!(ack_two.epoch, 2);
        assert_eq!(ack_two.received_prefix, 6, "R must be absolute");
        assert_eq!(ack_two.durable_prefix, 6, "D must continue at 4..=6");
        assert_eq!(ack_two.verified_digest, epoch_two[2].event_id);

        let mut changed = epoch_one.clone();
        changed[0].provenance.push_str("-changed");
        for (events, expected) in [(&epoch_one, true), (&changed, false)] {
            let verify = protocol::journal_append(&stream_id, 1, events)
                .set("type", Json::str(protocol::JOURNAL_VERIFY));
            write_frame(&mut stream, &verify).unwrap();
            let result = read_frame(&mut stream).unwrap();
            assert_eq!(result.str_field("type").unwrap(), protocol::JOURNAL_VERIFY);
            assert_eq!(result.bool_field("verified").unwrap(), expected);
        }

        // A third runtime epoch continues at 7..=8.
        let epoch_three: Vec<DomainEvent> = (7..=8).map(|s| test_event(s, 3, "c")).collect();
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 3, &epoch_three),
        )
        .expect("epoch3 append");
        let ack_three = read_ack(&mut stream);
        assert_eq!(ack_three.epoch, 3);
        assert_eq!(ack_three.received_prefix, 8);
        assert_eq!(ack_three.durable_prefix, 8);
        assert_eq!(ack_three.verified_digest, epoch_three[1].event_id);

        // A stale runtime epoch is rejected and can never move the absolute D backwards.
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 2, &epoch_two),
        )
        .expect("stale epoch append");
        let stale_error = read_error_frame(&mut stream);
        assert_eq!(stale_error.str_field("code").unwrap(), "EPOCH_MISMATCH");

        // Fork/conflict: the same (epoch, sequence) with different content is rejected and
        // the ACK still carries the unchanged absolute D.
        let conflicting = test_event(7, 3, "conflict-fork");
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 3, &[conflicting]),
        )
        .expect("conflict append");
        let conflict_error = read_error_frame(&mut stream);
        assert_eq!(conflict_error.str_field("code").unwrap(), "CONFLICT");
        let after_conflict = read_ack(&mut stream);
        assert_eq!(after_conflict.durable_prefix, 8);

        // Received gap: absolute 10 before 9 is buffered (R/D stay 8); receiving 9 makes
        // 9..=10 durable, so the ACK then reports absolute R = D = 10.
        let gap_event = test_event(10, 4, "gap");
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 4, &[gap_event]),
        )
        .expect("gap append");
        let gap_ack = read_ack(&mut stream);
        assert_eq!(gap_ack.epoch, 4);
        assert_eq!(gap_ack.received_prefix, 8, "a gap cannot advance R");
        assert_eq!(gap_ack.durable_prefix, 8, "a gap cannot advance D");
        let fill_event = test_event(9, 4, "fill-gap");
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 4, &[fill_event]),
        )
        .expect("fill gap append");
        let filled_ack = read_ack(&mut stream);
        assert_eq!(filled_ack.epoch, 4);
        assert_eq!(filled_ack.received_prefix, 10);
        assert_eq!(filled_ack.durable_prefix, 10);

        // Independent PostgreSQL readback: per-(stream, epoch) rows hold ABSOLUTE prefixes,
        // and MAX(durable_prefix) is the absolute D recovery will read.
        let mut pg = PgConnection::connect(&pg_config).expect("readback connect");

        // The capacity bounds uncommitted gaps, not a stream's lifetime. A single
        // >1MiB event and its byte-identical duplicate traverse the actual socket.
        let large_stream=format!("{stream_id}-long");
        for seq in 1..=12 {
            let suffix=if seq==12 {"x".repeat(1_100_000)} else {"small".to_owned()};
            let event=test_event(seq,1,&suffix);
            let frame=protocol::journal_append(&large_stream,1,std::slice::from_ref(&event));
            write_frame(&mut stream,&frame).unwrap();
            let ack=read_ack(&mut stream);
            assert_eq!((ack.durable_prefix,ack.verified_digest),(seq,event.event_id));
            if seq==12 {
                write_frame(&mut stream,&frame).unwrap();
                assert_eq!(read_ack(&mut stream).verified_digest,event.event_id);
                let rows=pg.simple_query(&format!("SELECT payload::text FROM myrmeon_journal.journal_events
                    WHERE stream_id={} AND epoch=1 AND sequence=12",pg::quote_literal(&large_stream))).unwrap();
                assert_eq!(DomainEvent::from_json(&Json::parse(rows[0][0].as_deref().unwrap()).unwrap()).unwrap(),event);
            }
        }

        // R02 fail-closed + liveness: an inconsistent durable history (e.g. the pre-R02
        // per-epoch sequence reset or a tampered watermark) is rejected with
        // STALE_EPOCH_STATE, but the Journal process/session keeps serving valid streams.
        let legacy_stream = format!("{stream_id}-legacy");
        pg.simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 1, 5, {}) ON CONFLICT (stream_id, epoch) DO NOTHING;",
            pg::quote_literal(&legacy_stream),
            pg::quote_literal(&"33".repeat(32))
        ))
        .expect("insert legacy watermark");
        write_frame(
            &mut stream,
            &protocol::journal_append(&legacy_stream, 2, &[test_event(6, 2, "legacy")]),
        )
        .expect("legacy append");
        let stale_state_error = read_error_frame(&mut stream);
        assert_eq!(
            stale_state_error.str_field("code").unwrap(),
            "STALE_EPOCH_STATE"
        );
        // The same session still serves the valid stream: runtime epoch 5 continues at 11.
        let epoch_five = test_event(11, 5, "after-stale-state");
        write_frame(
            &mut stream,
            &protocol::journal_append(&stream_id, 5, &[epoch_five]),
        )
        .expect("epoch5 append");
        let ack_five = read_ack(&mut stream);
        assert_eq!(ack_five.epoch, 5);
        assert_eq!(ack_five.received_prefix, 11);
        assert_eq!(ack_five.durable_prefix, 11);
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&legacy_stream),
            pg::quote_literal(&legacy_stream)
        ))
        .expect("cleanup legacy stream rows");

        let watermarks = pg
            .simple_query(&format!(
                "SELECT epoch, durable_prefix FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY epoch",
                pg::quote_literal(&stream_id)
            ))
            .expect("watermark readback");
        assert_eq!(
            watermarks.len(),
            5,
            "one absolute watermark row per runtime epoch: {watermarks:?}"
        );
        let prefixes: Vec<String> = watermarks
            .iter()
            .map(|row| row[1].clone().unwrap_or_default())
            .collect();
        assert_eq!(
            prefixes,
            vec![
                "3".to_string(),
                "6".to_string(),
                "8".to_string(),
                "10".to_string(),
                "11".to_string()
            ]
        );
        let max_prefix = pg
            .simple_query(&format!(
                "SELECT MAX(durable_prefix) FROM myrmeon_journal.journal_streams WHERE stream_id = {}",
                pg::quote_literal(&stream_id)
            ))
            .expect("max durable prefix");
        assert_eq!(max_prefix[0][0].as_deref(), Some("11"));
        let events_readback = pg
            .simple_query(&format!(
                "SELECT sequence FROM myrmeon_journal.journal_events WHERE stream_id = {} ORDER BY sequence",
                pg::quote_literal(&stream_id)
            ))
            .expect("event sequence readback");
        let sequences: Vec<String> = events_readback
            .iter()
            .map(|row| row[0].clone().unwrap_or_default())
            .collect();
        assert_eq!(
            sequences,
            (1..=11u64).map(|s| s.to_string()).collect::<Vec<_>>(),
            "absolute sequences are unique and contiguous across epochs"
        );
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&stream_id)
        ))
        .expect("cleanup journal live rows");
        // The journal thread keeps running until the test process exits; its temporary
        // state directory is under target/test-tmp and is intentionally not deleted here.
    }

    // ---- producer-side P/R/D tracker: exhaustive ACK validation (no database) ---------

    fn tracker_event(sequence: u64, epoch: u64, domain: &str) -> DomainEvent {
        let timeline = TimelineId::new("tl-journal-live-test").unwrap();
        let logical = LogicalTime::new(timeline.clone(), sequence as i64 * 1_000);
        let mono = MonoTime::new("boot-journal-live-test", sequence as i64 * 1_000);
        DomainEvent::issue(
            RiskDomainId::new(domain).unwrap(),
            epoch,
            sequence,
            DomainEventType::DecisionAccepted,
            Json::object()
                .set("decision_key", Json::str(format!("dk-{epoch}-{sequence}")))
                .set("payload_digest", Json::str("00".repeat(32))),
            None,
            None,
            None,
            None,
            LogicalRunId::new("run-journal-live").unwrap(),
            1,
            sequence,
            Vec::new(),
            logical,
            mono,
            "journal-live-test",
        )
    }

    const TRACKER_STREAM: &str = "domain:journal-live-risk";

    #[test]
    fn backlog_above_ipc_frame_is_contiguous_and_byte_bounded() {
        let mut box_=JournalOutbox::new(TRACKER_STREAM,1);
        let batch=tracker_events(1,1..=2048);
        box_.produce(&batch).unwrap();
        box_.session_started(&Json::object().set("type",Json::str(protocol::WELCOME)).set("session",Json::str("proof"))).unwrap();
        assert!(box_.pending_bytes()>1024*1024);
        let first=box_.append_message().unwrap();
        assert!(first.canonical_bytes().len()<=1024*1024);
        let (_,_,events)=protocol::journal_append_from(&first).unwrap();
        let end=events.last().unwrap().sequence;
        assert!(end<2048);
        box_.session_lost();
        box_.session_started(&Json::object().set("type",Json::str(protocol::WELCOME)).set("session",Json::str("again"))).unwrap();
        assert_eq!(first,box_.append_message().unwrap());
        let ack=tracker_ack(&box_,"again",end,end);
        box_.validate_ack(&ack).unwrap();
        let (_,_,suffix)=protocol::journal_append_from(&box_.append_message().unwrap()).unwrap();
        assert_eq!(suffix[0].sequence,end+1);
        println!("A2 total=2048 first={end} bytes={} next={}",first.canonical_bytes().len(),suffix[0].sequence);
    }

    fn tracker_events(
        stream_epoch: u64,
        sequences: std::ops::RangeInclusive<u64>,
    ) -> Vec<DomainEvent> {
        sequences
            .map(|sequence| tracker_event(sequence, stream_epoch, "journal-live-risk"))
            .collect()
    }

    fn welcome_frame(session: &str) -> Json {
        protocol::message(protocol::WELCOME).set("session", Json::str(session))
    }

    fn tracker_ack(outbox: &JournalOutbox, session: &str, received: u64, durable: u64) -> JournalAck {
        // The real digest at the claimed durable prefix: the retained raw event, or the
        // already-verified durable digest when the prefix is the current D (duplicate ACK).
        let verified_digest = match outbox.retained.get(&durable) {
            Some(event) => event.event_id,
            None if durable == outbox.durable => outbox.durable_digest,
            None => Digest::ZERO,
        };
        JournalAck {
            session_id: session.to_string(),
            stream_id: outbox.stream_id.clone(),
            epoch: outbox.epoch,
            received_prefix: received,
            durable_prefix: durable,
            verified_digest,
        }
    }

    #[test]
    fn producer_tracker_counts_retained_events_exactly_on_batch_produce_and_ack() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        // Batch produce reports the actual event count (not -1) and pending equals P-D.
        assert_eq!(outbox.produce(&tracker_events(1, 1..=3)).unwrap(), 3);
        assert_eq!(outbox.produced_prefix(), 3);
        assert_eq!(outbox.pending_events(), 3);
        assert_eq!(outbox.retained_count(), 3);
        let ack = tracker_ack(&outbox, "session-a", 3, 3);
        let progress = outbox.validate_ack(&ack).unwrap();
        assert_eq!(progress.released_events, 3, "batch ACK releases the actual count");
        assert_eq!(progress.durable_advanced, 3);
        assert!(!progress.duplicate);
        assert_eq!(outbox.pending_events(), 0, "never off-by-one");
        // Second batch: the ACK releases exactly that batch count.
        assert_eq!(outbox.produce(&tracker_events(1, 4..=6)).unwrap(), 3);
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 6, 6))
            .unwrap();
        assert_eq!(progress.released_events, 3);
        assert_eq!(outbox.retained_count(), 0);
        assert_eq!(outbox.durable_prefix(), 6);
        // A duplicate ACK is a no-op but still validates the digest/prefix.
        let duplicate = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 6, 6))
            .unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.released_events, 0);
        assert_eq!(outbox.durable_prefix(), 6);
    }

    #[test]
    fn producer_tracker_never_releases_copies_on_received_only() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        outbox.produce(&tracker_events(1, 1..=5)).unwrap();
        // R=5 but D=3: only the D-covered copies are released; R alone keeps 4 and 5.
        let ack = tracker_ack(&outbox, "session-a", 5, 3);
        let progress = outbox.validate_ack(&ack).unwrap();
        assert_eq!(progress.released_events, 3);
        assert_eq!(progress.received_prefix, 5);
        assert_eq!(outbox.received_prefix(), 5);
        assert_eq!(outbox.retained_count(), 2, "R is not durable and never releases");
        assert_eq!(outbox.retained_prefixes(), vec![4, 5]);
    }

    #[test]
    fn producer_tracker_rejects_stale_forged_and_regressing_acks() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 2);
        outbox.resume_from_durable(4, Digest::ZERO).unwrap();
        // No session: an ACK from a dead session cannot count.
        let no_session = JournalAck {
            session_id: "session-a".into(),
            stream_id: outbox.stream_id.clone(),
            epoch: 2,
            received_prefix: 4,
            durable_prefix: 4,
            verified_digest: Digest::ZERO,
        };
        assert_eq!(outbox.validate_ack(&no_session), Err(AckReject::NoActiveSession));
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        outbox.produce(&tracker_events(2, 5..=7)).unwrap();
        // Stale session / wrong stream / wrong epoch.
        let mut stale = tracker_ack(&outbox, "session-a", 7, 7);
        stale.session_id = "session-old".into();
        assert!(matches!(
            outbox.validate_ack(&stale),
            Err(AckReject::StaleSession { .. })
        ));
        let mut stream_ack = tracker_ack(&outbox, "session-a", 7, 7);
        stream_ack.stream_id = "domain:other".into();
        assert!(matches!(
            outbox.validate_ack(&stream_ack),
            Err(AckReject::StreamMismatch { .. })
        ));
        let mut epoch_ack = tracker_ack(&outbox, "session-a", 7, 7);
        epoch_ack.epoch = 1;
        assert!(matches!(
            outbox.validate_ack(&epoch_ack),
            Err(AckReject::EpochMismatch { .. })
        ));
        // Forged: D beyond P / R beyond P / D beyond R.
        assert!(matches!(
            outbox.validate_ack(&tracker_ack(&outbox, "session-a", 8, 8)),
            Err(AckReject::DurableAheadOfProduced { .. })
        ));
        assert!(matches!(
            outbox.validate_ack(&tracker_ack(&outbox, "session-a", 9, 7)),
            Err(AckReject::ReceivedAheadOfProduced { .. })
        ));
        assert!(matches!(
            outbox.validate_ack(&tracker_ack(&outbox, "session-a", 5, 6)),
            Err(AckReject::DurableAheadOfReceived { .. })
        ));
        // D never regresses: the verified resumed D=4 cannot be moved down.
        assert!(matches!(
            outbox.validate_ack(&tracker_ack(&outbox, "session-a", 7, 3)),
            Err(AckReject::DurableRegression { .. })
        ));
        // R may run ahead of D (that never releases copies); a later R below the already
        // received prefix within the same session is stale/forged.
        let ahead = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 7, 5))
            .unwrap();
        assert_eq!(ahead.released_events, 1, "only the D-covered event is released");
        assert_eq!(outbox.received_prefix(), 7);
        assert_eq!(outbox.retained_prefixes(), vec![6, 7], "R releases nothing");
        let mut received_regression = tracker_ack(&outbox, "session-a", 7, 5);
        received_regression.received_prefix = 6;
        assert!(matches!(
            outbox.validate_ack(&received_regression),
            Err(AckReject::ReceivedRegression { .. })
        ));
        // Digest at the claimed durable prefix must match the retained raw event.
        let mut wrong_digest = tracker_ack(&outbox, "session-a", 7, 7);
        wrong_digest.verified_digest = Digest::of(b"forged");
        assert!(matches!(
            outbox.validate_ack(&wrong_digest),
            Err(AckReject::DurableDigestMismatch { .. })
        ));
        // None of the rejected ACKs may release anything: D is still 5, 6 and 7 retained.
        assert_eq!(outbox.durable_prefix(), 5);
        assert_eq!(outbox.retained_prefixes(), vec![6, 7]);
        // A malformed frame never moves a watermark.
        let malformed = protocol::message(protocol::JOURNAL_ACK).set("ack", Json::str("nope"));
        assert!(matches!(
            outbox.apply_ack_frame(&malformed),
            Err(AckReject::Malformed { .. })
        ));
        assert_eq!(outbox.durable_prefix(), 5);
    }

    #[test]
    fn producer_tracker_rejects_durable_prefix_without_retained_raw_event() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        outbox.produce(&tracker_events(1, 1..=3)).unwrap();
        // Simulate a retention defect: the raw event at absolute 2 is no longer retained.
        // An ACK claiming D=3 cannot be verified against the exact key+digest and must fail
        // closed without releasing anything.
        outbox.retained.remove(&2);
        let mut forged = tracker_ack(&outbox, "session-a", 3, 3);
        forged.durable_prefix = 3;
        forged.received_prefix = 3;
        forged.verified_digest = Digest::of(b"unverifiable");
        assert!(matches!(
            outbox.validate_ack(&forged),
            Err(AckReject::DurablePrefixNotRetained { sequence: 2 })
        ));
        assert_eq!(outbox.durable_prefix(), 0);
        assert_eq!(outbox.retained_count(), 2);
        // A forged prefix beyond P is caught even earlier.
        let raw = test_event(3, 1, "gap");
        outbox.retained.insert(2, test_event(2, 1, "tracker"));
        let mut ahead = tracker_ack(&outbox, "session-a", 3, 4);
        ahead.verified_digest = raw.event_id;
        assert!(matches!(
            outbox.validate_ack(&ahead),
            Err(AckReject::DurableAheadOfProduced { .. })
        ));
        // A valid 0->3 advance through the exact retained events succeeds.
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 3, 3))
            .unwrap();
        assert_eq!(progress.released_events, 3);
        assert_eq!(outbox.retained_count(), 0);
    }

    #[test]
    fn producer_tracker_reset_and_resend_keep_raw_events_identical() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 3);
        outbox.resume_from_durable(10, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        outbox.produce(&tracker_events(3, 11..=13)).unwrap();
        let before = outbox.append_message().expect("append").canonical_string();
        let raw_before = outbox.retained_events();
        // Session death: every retained raw event survives, R resets to verified D.
        assert_eq!(outbox.session_lost(), 3);
        assert_eq!(outbox.received_prefix(), 10);
        assert_eq!(outbox.retained_count(), 3);
        assert!(outbox.append_message().is_none(), "no append without a session");
        outbox.session_started(&welcome_frame("session-b")).unwrap();
        let after = outbox.append_message().expect("resend").canonical_string();
        assert_eq!(after, before, "retransmission is byte-identical");
        assert_eq!(outbox.retained_events(), raw_before);
        // Batch grow before reconnect: P=15, retained D+1..=P = 11..=15.
        outbox.produce(&tracker_events(3, 14..=15)).unwrap();
        assert_eq!(outbox.pending_events(), 5);
    }

    #[test]
    fn producer_tracker_produce_is_atomic_and_bounded() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1)
            .with_max_retained(4);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        outbox.produce(&tracker_events(1, 1..=3)).unwrap();
        // Non-contiguous batch is rejected atomically.
        let gap = tracker_events(1, 5..=5);
        assert!(outbox.produce(&gap).is_err());
        assert_eq!(outbox.retained_prefixes(), vec![1, 2, 3]);
        // A batch that would overflow the bounded memory is rejected, not truncated.
        let overflow = tracker_events(1, 4..=6);
        assert!(matches!(
            outbox.produce(&overflow),
            Err(EconError::LimitExceeded { .. })
        ));
        assert_eq!(outbox.produced_prefix(), 3);
        assert_eq!(outbox.retained_prefixes(), vec![1, 2, 3]);
        // Wrong epoch batch is rejected atomically.
        let wrong_epoch = tracker_events(2, 4..=4);
        assert!(outbox.produce(&wrong_epoch).is_err());
        // Resume after produce is a conflict (recovery seeds D before any new event).
        assert!(outbox.resume_from_durable(3, Digest::ZERO).is_err());
    }

    /// Service-adapter helper: `pending_bytes` is the exact canonical size of the retained
    /// raw copies, `take_released` yields exactly the D-covered prefix (byte-identical), and
    /// rejected/duplicate ACKs release nothing.
    #[test]
    fn producer_tracker_pending_bytes_and_take_released_are_exact() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        assert_eq!(outbox.pending_bytes(), 0);
        assert_eq!(outbox.released_events_total(), 0);
        let batch = tracker_events(1, 1..=5);
        let batch_bytes: u64 = batch
            .iter()
            .map(|event| event.to_json().canonical_string().len() as u64)
            .sum();
        outbox.produce(&batch).unwrap();
        assert_eq!(outbox.pending_bytes(), batch_bytes);
        // R=5 but D=3: only the D-covered 1..=3 raw copies are released.
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 5, 3))
            .unwrap();
        assert_eq!(progress.released_events, 3);
        let released = outbox.take_released();
        assert_eq!(released, batch[0..3].to_vec(), "exactly the D prefix, in order");
        let released_bytes: u64 = released
            .iter()
            .map(|event| event.to_json().canonical_string().len() as u64)
            .sum();
        assert_eq!(outbox.pending_bytes(), batch_bytes - released_bytes);
        assert_eq!(outbox.released_events_total(), 3);
        assert_eq!(outbox.released_bytes_total(), released_bytes);
        assert_eq!(outbox.retained_events(), batch[3..5].to_vec());
        assert!(outbox.take_released().is_empty(), "a second take yields nothing");
        // A non-advancing ACK may progress R (session receive progress) but releases nothing
        // and never leaves a stale takeable batch; an identical repeat is a duplicate no-op.
        outbox.produce(&tracker_events(1, 6..=7)).unwrap();
        let received_only = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 7, 3))
            .unwrap();
        assert!(!received_only.duplicate);
        assert_eq!(received_only.released_events, 0);
        assert_eq!(outbox.received_prefix(), 7);
        assert_eq!(outbox.durable_prefix(), 3);
        assert!(outbox.take_released().is_empty());
        let duplicate = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 7, 3))
            .unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.released_events, 0);
        assert!(outbox.take_released().is_empty());
        let expected_pending: u64 = tracker_events(1, 4..=7)
            .iter()
            .map(|event| event.to_json().canonical_string().len() as u64)
            .sum();
        assert_eq!(outbox.pending_bytes(), expected_pending);
        // A rejected ACK releases nothing and keeps the retained bytes/watermarks intact.
        let mut forged = tracker_ack(&outbox, "session-a", 7, 7);
        forged.verified_digest = Digest::of(b"forged");
        assert!(outbox.validate_ack(&forged).is_err());
        assert!(outbox.take_released().is_empty());
        assert_eq!(outbox.durable_prefix(), 3);
        assert_eq!(outbox.pending_events(), 4);
        // The remaining 4..=7 release exactly on the real D=7 ACK.
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 7, 7))
            .unwrap();
        assert_eq!(progress.released_events, 4);
        assert_eq!(outbox.take_released(), tracker_events(1, 4..=7));
        assert_eq!(outbox.pending_bytes(), 0);
        assert_eq!(outbox.pending_events(), 0);
        assert_eq!(outbox.released_events_total(), 7);
    }

    /// Service-adapter helper: capacity/admission signals limit NEW risk only. Already
    /// retained raw copies are never dropped or truncated by the bound.
    #[test]
    fn producer_tracker_capacity_helpers_gate_new_risk_only() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 1).with_max_retained(4);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        assert_eq!(outbox.max_retained(), 4);
        assert_eq!(outbox.remaining_capacity(), 4);
        assert!(!outbox.capacity_blocked());
        assert!(!outbox.has_outstanding());
        outbox.produce(&tracker_events(1, 1..=4)).unwrap();
        assert_eq!(outbox.remaining_capacity(), 0);
        assert!(outbox.capacity_blocked(), "new risk must be refused at the bound");
        assert!(outbox.has_outstanding());
        // The bound is a rejection, not a truncation: all four raw copies stay retained.
        assert!(matches!(
            outbox.produce(&tracker_events(1, 5..=5)),
            Err(EconError::LimitExceeded { .. })
        ));
        assert_eq!(outbox.retained_prefixes(), vec![1, 2, 3, 4]);
        // A validated durable ACK frees exact capacity for new risk.
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 2, 2))
            .unwrap();
        assert_eq!(progress.released_events, 2);
        assert_eq!(outbox.remaining_capacity(), 2);
        assert!(!outbox.capacity_blocked());
        outbox.produce(&tracker_events(1, 5..=6)).unwrap();
        assert!(outbox.capacity_blocked());
        assert_eq!(outbox.retained_prefixes(), vec![3, 4, 5, 6]);
        // Admission reserve: with a reserve of one event, the last slot is kept for an
        // existing-obligation fact and a new-risk decision is refused one event early.
        let mut reserved = JournalOutbox::new(TRACKER_STREAM, 1).with_max_retained(3);
        reserved.resume_from_durable(0, Digest::ZERO).unwrap();
        reserved.session_started(&welcome_frame("session-a")).unwrap();
        reserved.produce(&tracker_events(1, 1..=2)).unwrap();
        assert!(reserved.risk_admission_open(0));
        assert!(
            !reserved.risk_admission_open(1),
            "new risk is refused while the reserved obligation slot is the last free slot"
        );
    }

    /// Service-adapter helper: the status snapshot counts exactly retained events/bytes, the
    /// P/R/D watermarks and the lifetime release relation.
    #[test]
    fn producer_tracker_watermarks_json_counts_match_retained_state() {
        let mut outbox = JournalOutbox::new(TRACKER_STREAM, 2);
        outbox.resume_from_durable(10, Digest::ZERO).unwrap();
        outbox.session_started(&welcome_frame("session-a")).unwrap();
        let batch = tracker_events(2, 11..=13);
        outbox.produce(&batch).unwrap();
        let expected_bytes: u64 = batch
            .iter()
            .map(|event| event.to_json().canonical_string().len() as u64)
            .sum();
        let status = outbox.watermarks_json();
        assert_eq!(status.int_field("produced_prefix").unwrap(), 13);
        assert_eq!(status.int_field("received_prefix").unwrap(), 10);
        assert_eq!(status.int_field("durable_prefix").unwrap(), 10);
        assert_eq!(status.int_field("retained_events").unwrap(), 3);
        assert_eq!(status.int_field("pending_bytes").unwrap(), expected_bytes as i64);
        assert_eq!(status.int_field("max_retained").unwrap(), DEFAULT_MAX_RETAINED_EVENTS as i64);
        assert!(!status.bool_field("capacity_blocked").unwrap());
        assert_eq!(status.str_field("session").unwrap(), "session-a");
        assert_eq!(status.int_field("released_events_total").unwrap(), 0);
        let progress = outbox
            .validate_ack(&tracker_ack(&outbox, "session-a", 11, 11))
            .unwrap();
        assert_eq!(progress.released_events, 1);
        let status = outbox.watermarks_json();
        assert_eq!(status.int_field("durable_prefix").unwrap(), 11);
        assert_eq!(status.int_field("retained_events").unwrap(), 2);
        assert_eq!(status.int_field("released_events_total").unwrap(), 1);
        assert_eq!(
            status.int_field("released_bytes_total").unwrap() as u64,
            batch[0].to_json().canonical_string().len() as u64
        );
        assert_eq!(
            status.int_field("pending_bytes").unwrap() as u64,
            expected_bytes - batch[0].to_json().canonical_string().len() as u64
        );
    }
    // ---------------------------------------------------------------------------
    // R9 T06 / 06b: real isolated-PG identity-index evidence (ignored by default).
    // Commands:
    //   cargo +1.100.1 test -p myrmeon-runtime --lib --release --locked \
    //     --features "candle polymarket-native" round9_final_pg_identity_ \
    //     -- --ignored --nocapture --test-threads=1
    // ---------------------------------------------------------------------------

    fn identity_enabled_config() -> IdentityIndexConfig {
        IdentityIndexConfig {
            enabled: true,
            required_version: IDENTITY_INDEX_VERSION,
        }
    }

    fn identity_test_stream(tag: &str) -> String {
        format!(
            "round9-identity-{tag}-{}-{}",
            std::process::id(),
            crate::jsonutil::now_ns()
        )
    }

    fn identity_event(
        sequence: u64,
        epoch: u64,
        event_type: DomainEventType,
        payload: Json,
        order_ref: Option<myrmeon_core::ids::LogicalOrderId>,
    ) -> DomainEvent {
        let timeline = TimelineId::new("tl-journal-identity-test").unwrap();
        let logical = LogicalTime::new(timeline.clone(), sequence as i64 * 1_000);
        let mono = MonoTime::new("boot-journal-identity-test", sequence as i64 * 1_000);
        DomainEvent::issue(
            RiskDomainId::new("journal-identity-risk").unwrap(),
            epoch,
            sequence,
            event_type,
            payload,
            order_ref,
            None,
            None,
            None,
            LogicalRunId::new("run-journal-identity").unwrap(),
            1,
            sequence,
            Vec::new(),
            logical,
            mono,
            "journal-identity-test",
        )
    }

    /// A representative batch covering EVENT/DECISION/ORDER/CLIENT/TRANSPORT identities.
    fn identity_batch(epoch: u64, sequence: u64) -> Vec<DomainEvent> {
        use myrmeon_core::event::{TransportFact, TransportKind};
        use myrmeon_core::ids::SendAttemptId;
        let decision = identity_event(
            sequence,
            epoch,
            DomainEventType::DecisionAccepted,
            Json::object()
                .set("decision_key", Json::str(format!("{:064x}", sequence)))
                .set("payload_digest", Json::str(Digest::of(format!("payload-{sequence}").as_bytes()).hex())),
            None,
        );
        let order_id = myrmeon_core::ids::LogicalOrderId(Digest::of(format!("order-{sequence}").as_bytes()));
        let order = identity_event(
            sequence + 1,
            epoch,
            DomainEventType::OrderInstalled,
            Json::object()
                .set("order_id", Json::str(order_id.hex()))
                .set("client_order_id", Json::str(format!("acct.run-{sequence}"))),
            Some(order_id),
        );
        let fact = TransportFact {
            writer_id: "identity-writer".into(),
            writer_sequence: sequence + 1,
            attempt_id: SendAttemptId::derive(order_id, 1, 0),
            logical_order_id: order_id,
            kind: TransportKind::WriterStarted,
            wire_digest: Digest::of(format!("wire-{sequence}").as_bytes()),
            clock: MonoTime::new("boot-journal-identity-test", sequence as i64 * 1_000),
            causal_ref: None,
        };
        let transport = identity_event(
            sequence + 2,
            epoch,
            DomainEventType::TransportInstalled,
            fact.to_json(),
            Some(order_id),
        );
        vec![decision, order, transport]
    }

    fn pg_identity_head(pg: &mut PgConnection, stream: &str) -> (u64, String) {
        let rows = pg
            .simple_query(&format!(
                "SELECT durable_prefix, durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY durable_prefix DESC, epoch DESC LIMIT 1",
                pg::quote_literal(stream)
            ))
            .expect("journal head readback");
        match rows.first() {
            Some(row) => (
                row[0].as_deref().and_then(|v| v.parse().ok()).unwrap_or(0),
                row[1].clone().unwrap_or_default(),
            ),
            None => (0, String::new()),
        }
    }

    fn reset_identity_objects(pg: &mut PgConnection) {
        let _ = pg.simple_query(IDENTITY_INDEX_DOWN_SQL);
        let _ = pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.identity_rows WHERE stream_id LIKE 'round9-identity-%'; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id LIKE 'round9-identity-%'; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id LIKE 'round9-identity-%';"
        ));
    }

    /// Disabled (default) Journal path: no additive schema objects, no identity SQL at all,
    /// and the legacy append transaction still commits normally.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_disabled_default_writes_nothing() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        let stream = identity_test_stream("disabled");
        let before = identity_index_sql_statement_count();
        let events = identity_batch(1, 1);
        persist_batch(&mut pg, &stream, 1, &events, events[2].sequence, &events[2].event_id, None)
            .expect("legacy append");
        let after = identity_index_sql_statement_count();
        assert_eq!(before, after, "disabled path must issue no identity-index SQL");
        let objects = pg
            .simple_query(
                "SELECT to_regclass('myrmeon_journal.identity_meta'), to_regclass('myrmeon_journal.identity_rows'), to_regclass('myrmeon_journal.identity_coverage')",
            )
            .expect("identity object probe");
        assert!(objects[0].iter().all(Option::is_none), "disabled path must not create identity objects: {objects:?}");
        assert_eq!(pg_identity_head(&mut pg, &stream).0, 3);
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup");
    }

    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_indexes_only_the_durable_prefix() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        let stream = identity_test_stream("durable-only");
        let first = identity_batch(1, 1);
        let load = load_stream(&mut pg, &stream, 1, &identity).unwrap().unwrap();
        let state = persist_batch(
            &mut pg, &stream, 1, &first[2..], 0, &Digest::ZERO,
            Some((&identity, load.identity.as_ref().unwrap())),
        ).unwrap().unwrap();
        assert_eq!(state.row_ordinal, 0);
        let event_key = |event: &DomainEvent| {
            derive_identity_rows(event).unwrap().into_iter().find(|row| row.class == "EVENT").unwrap().key_digest
        };
        let lookup = |pg: &mut PgConnection, event: &DomainEvent| {
            lookup_identity(pg, &identity, &stream, "EVENT", &event_key(event))
                .unwrap().str_field("state").unwrap().to_owned()
        };
        assert_eq!(lookup(&mut pg, &first[2]), "NOT_FOUND");

        // Reload from PostgreSQL to establish that closing the gap does not depend
        // upon memory retained by the previous connection.
        drop(pg);
        let mut pg = PgConnection::connect(&config).unwrap();
        let load = load_stream(&mut pg, &stream, 1, &identity).unwrap().unwrap();
        assert_eq!(load.received.len(), 1);
        let state = persist_batch(
            &mut pg, &stream, 1, &first[..2], 3, &first[2].event_id,
            Some((&identity, load.identity.as_ref().unwrap())),
        ).unwrap().unwrap();
        assert_eq!(lookup(&mut pg, &first[2]), "FOUND");
        assert_eq!(state.coverage_sequence, 3);

        let abandoned = identity_batch(1, 4);
        let state = persist_batch(
            &mut pg, &stream, 1, &abandoned[2..], 3, &first[2].event_id,
            Some((&identity, &state)),
        ).unwrap().unwrap();
        assert_eq!(lookup(&mut pg, &abandoned[2]), "NOT_FOUND");
        let next_epoch = load_stream(&mut pg, &stream, 2, &identity).unwrap().unwrap();
        assert!(next_epoch.received.is_empty());
        assert_eq!(next_epoch.identity.as_ref().unwrap().row_ordinal, state.row_ordinal);

        let second = identity_batch(2, 4);
        let state = persist_batch(
            &mut pg, &stream, 2, &second, 6, &second[2].event_id,
            Some((&identity, next_epoch.identity.as_ref().unwrap())),
        ).unwrap().unwrap();
        assert_eq!(lookup(&mut pg, &second[2]), "FOUND");
        assert_eq!(lookup(&mut pg, &abandoned[2]), "NOT_FOUND");
        let rebuilt = rebuild_identity_index(&mut pg, &identity, &stream).unwrap();
        assert_eq!(rebuilt.coverage_sequence, 6);
        assert_eq!(rebuilt.coverage_event_id, second[2].event_id);
        assert_eq!(rebuilt.coverage_chain, state.coverage_chain);
        assert_eq!(rebuilt.row_ordinal, state.row_ordinal);
        assert_eq!(lookup(&mut pg, &abandoned[2]), "NOT_FOUND");
        let original_raw = pg.simple_query(&format!(
            "SELECT event_id FROM myrmeon_journal.journal_events WHERE stream_id = {} AND epoch = 1 AND sequence = 6",
            pg::quote_literal(&stream),
        )).unwrap();
        assert_eq!(original_raw[0][0].as_deref(), Some(abandoned[2].event_id.hex().as_str()));
        let key = event_key(&second[2]);
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_rows SET payload_digest={} WHERE stream_id={} AND class='EVENT' AND key_digest={}",
            pg::quote_literal(&Digest::ZERO.hex()), pg::quote_literal(&stream), pg::quote_literal(&key.hex()),
        )).unwrap();
        assert!(lookup_identity(&mut pg, &identity, &stream, "EVENT", &key)
            .unwrap_err().to_string().contains("differs from its authoritative Journal event"));
    }


    /// Enabled path: identity rows + coverage are committed in the same Journal append
    /// transaction, coverage equals the durable head across multiple runtime epochs, and the
    /// structural verifier reproduces the entire chain.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_coverage_matches_head_same_transaction() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        let stream = identity_test_stream("coverage");

        // Fresh stream: genesis coverage, then two in-order batches in epoch 1.
        let load = load_stream(&mut pg, &stream, 1, &identity)
            .expect("fresh load")
            .expect("fresh stream");
        assert_eq!(load.durable, 0);
        let mut previous = Some(load.identity.clone().expect("identity state"));
        let events = identity_batch(1, 1);
        let next = events.last().unwrap();
        let state = persist_batch(
            &mut pg,
            &stream,
            1,
            &events,
            next.sequence,
            &next.event_id,
            previous.as_ref().map(|previous| (&identity, previous)),
        )
        .expect("identity append")
        .expect("identity state");
        assert_eq!(state.coverage_sequence, 3);
        assert_eq!(state.coverage_event_id, next.event_id);
        assert!(state.initialized);
        previous = Some(state);
        let head = pg_identity_head(&mut pg, &stream);
        assert_eq!(head.0, 3);
        assert_eq!(head.1, next.event_id.hex());
        let second = identity_batch(1, 4);
        let second_last = second.last().unwrap().clone();
        let state = persist_batch(
            &mut pg,
            &stream,
            1,
            &second,
            second_last.sequence,
            &second_last.event_id,
            previous.as_ref().map(|previous| (&identity, previous)),
        )
        .expect("second identity append")
        .expect("identity state 2");
        assert_eq!(state.coverage_sequence, 6);

        // New runtime epoch of the same absolute stream keeps the coverage at the head.
        let load = load_stream(&mut pg, &stream, 2, &identity)
            .expect("epoch-2 load")
            .expect("same stream");
        assert_eq!(load.identity.as_ref().unwrap().coverage_sequence, 6);
        let epoch_two = identity_batch(2, 7);
        let epoch_two_last = epoch_two.last().unwrap().clone();
        let state = persist_batch(
            &mut pg,
            &stream,
            2,
            &epoch_two,
            epoch_two_last.sequence,
            &epoch_two_last.event_id,
            load.identity.as_ref().map(|previous| (&identity, previous)),
        )
        .expect("epoch-2 identity append")
        .expect("identity state 3");
        assert_eq!(state.coverage_epoch, 2);
        assert_eq!(state.coverage_sequence, 9);
        assert_eq!(pg_identity_head(&mut pg, &stream).0, 9);

        // Journal head and identity coverage were committed atomically: the coverage row
        // names the exact durable head event id.
        let meta = pg
            .simple_query(&format!(
                "SELECT coverage_epoch, coverage_sequence, coverage_event_id FROM myrmeon_journal.identity_coverage WHERE stream_id = {}",
                pg::quote_literal(&stream)
            ))
            .expect("coverage readback");
        assert_eq!(meta[0][0].as_deref(), Some("2"));
        assert_eq!(meta[0][1].as_deref(), Some("9"));
        assert_eq!(
            meta[0][2].as_deref(),
            Some(epoch_two_last.event_id.hex().as_str())
        );

        // Every contractual class that the input derives is present.
        let verify = verify_identity_index(&mut pg, &identity, &stream).expect("verify");
        assert!(verify.bool_field("ok").unwrap());
        assert_eq!(verify.uint_field::<u64>("rows").unwrap(), 21);
        let classes = verify.get("classes").unwrap();
        for class in ["EVENT", "DECISION", "ORDER", "CLIENT", "TRANSPORT"] {
            assert!(
                classes.int_field(class).unwrap() > 0,
                "missing identity class {class}: {}",
                verify.canonical_string()
            );
        }
        let stats = identity_index_stats(&mut pg, &stream).expect("stats");
        eprintln!("R9_T06_IDENTITY_STATS {}", stats.canonical_string());
        // Contract §06/§15 gate evidence on a MULTI-EPOCH history: exact row/byte/class
        // accounting plus EXPLAIN (ANALYZE, BUFFERS) of the coverage and lookup narrow index
        // scans for a stream whose absolute prefix spans runtime epochs 1..=2.
        let multi_epoch_explain = explain_identity_lookup(
            &mut pg,
            &stream,
            "EVENT",
            &Digest::of_json(
                &Json::object()
                    .set("schema", Json::str("myrmeon-journal-event-identity/1"))
                    .set("epoch", Json::int(2))
                    .set("sequence", Json::int(7)),
            ),
        )
        .expect("multi-epoch explain");
        let multi_epoch = Json::object()
            .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
            .set("stream_id", Json::str(stream.clone()))
            .set("epochs", Json::int(2))
            .set("journal_head", Json::int(9))
            .set("coverage", verify.get("coverage").cloned().unwrap())
            .set("stats", stats)
            .set("explain", multi_epoch_explain);
        eprintln!("R9_T06_PG_MULTI_EPOCH {}", multi_epoch.canonical_string());
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup journal");
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup identity");
    }

    /// Durable conflict proof: same identity key + different full payload digest is refused
    /// with no journal/financial mutation, and the first proof position is retained.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_conflict_proof_retains_first_fact() {
        use myrmeon_core::event::{TransportFact, TransportKind};
        use myrmeon_core::ids::SendAttemptId;
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        let stream = identity_test_stream("conflict");
        let order_id = myrmeon_core::ids::LogicalOrderId(Digest::of(b"conflict order"));
        let fact = |wire: &str| TransportFact {
            writer_id: "conflict-writer".into(),
            writer_sequence: 1,
            attempt_id: SendAttemptId::derive(order_id, 1, 0),
            logical_order_id: order_id,
            kind: TransportKind::WriterStarted,
            wire_digest: Digest::of(wire.as_bytes()),
            clock: MonoTime::new("boot-journal-identity-test", 1_000),
            causal_ref: None,
        };
        let first = identity_event(
            1,
            1,
            DomainEventType::TransportInstalled,
            fact("first wire").to_json(),
            Some(order_id),
        );
        let load = load_stream(&mut pg, &stream, 1, &identity)
            .expect("load")
            .expect("stream");
        let state = persist_batch(
            &mut pg,
            &stream,
            1,
            std::slice::from_ref(&first),
            1,
            &first.event_id,
            Some((&identity, load.identity.as_ref().unwrap())),
        )
        .expect("first append")
        .expect("state");
        let head_before = pg_identity_head(&mut pg, &stream);
        // A different canonical fact under the same (writer_id, writer_sequence) key must be
        // refused; the transaction is rolled back before anything is written.
        let conflict = identity_event(
            2,
            1,
            DomainEventType::TransportInstalled,
            fact("different wire").to_json(),
            Some(order_id),
        );
        let error = persist_batch(
            &mut pg,
            &stream,
            1,
            std::slice::from_ref(&conflict),
            2,
            &conflict.event_id,
            Some((&identity, &state)),
        );
        match error {
            Err(EconError::Conflict { what }) => {
                assert!(what.contains("durable conflict"), "unexpected conflict text: {what}")
            }
            other => panic!("expected durable identity conflict, got {other:?}"),
        }
        assert_eq!(pg_identity_head(&mut pg, &stream), head_before, "conflict must not advance D");
        let rows = pg
            .simple_query(&format!(
                "SELECT payload_digest, event_epoch, event_sequence FROM myrmeon_journal.identity_rows WHERE stream_id = {} AND class = 'TRANSPORT'",
                pg::quote_literal(&stream)
            ))
            .expect("transport row readback");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][2].as_deref(), Some("1"), "first proof position retained");
        assert_eq!(
            rows[0][0].as_deref(),
            Some(fact("first wire").content_digest().hex().as_str())
        );
        // The identical fact repeated in a later event is idempotent: no new row, no conflict,
        // and coverage still advances with the journal head.
        let repeat = identity_event(
            2,
            1,
            DomainEventType::TransportInstalled,
            fact("first wire").to_json(),
            Some(order_id),
        );
        let state = persist_batch(
            &mut pg,
            &stream,
            1,
            std::slice::from_ref(&repeat),
            2,
            &repeat.event_id,
            Some((&identity, &state)),
        )
        .expect("identical repeat")
        .expect("state");
        assert_eq!(state.coverage_sequence, 2);
        let rows = pg
            .simple_query(&format!(
                "SELECT payload_digest, event_sequence FROM myrmeon_journal.identity_rows WHERE stream_id = {} AND class = 'TRANSPORT'",
                pg::quote_literal(&stream)
            ))
            .expect("transport row readback 2");
        assert_eq!(rows.len(), 1, "idempotent repeat must not add a row");
        assert_eq!(rows[0][1].as_deref(), Some("1"));
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup");
    }

    /// Backfill equivalence: a rebuild over the authoritative journal yields the same rows,
    /// chain and coverage as the append-built index; down/up migration restores it.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_backfill_equivalence_and_rollback() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        let stream = identity_test_stream("backfill");
        let load = load_stream(&mut pg, &stream, 1, &identity)
            .expect("load")
            .expect("stream");
        let mut state = load.identity.clone().expect("genesis state");
        let mut next_sequence = 1u64;
        for _ in 0..3 {
            let events = identity_batch(1, next_sequence);
            let last = events.last().unwrap().clone();
            state = persist_batch(
                &mut pg,
                &stream,
                1,
                &events,
                last.sequence,
                &last.event_id,
                Some((&identity, &state)),
            )
            .expect("append")
            .expect("state");
            next_sequence = last.sequence + 1;
        }
        let rows_sql = |pg: &mut PgConnection| {
            pg.simple_query(&format!(
                "SELECT class, key_digest, payload_digest, event_epoch, event_sequence, event_id FROM myrmeon_journal.identity_rows WHERE stream_id = {} ORDER BY class, key_digest",
                pg::quote_literal(&stream)
            ))
            .expect("row snapshot")
        };
        let before_rows = rows_sql(&mut pg);
        let before_chain = state.coverage_chain.hex();
        let rebuilt = rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild");
        assert_eq!(rebuilt.coverage_sequence, state.coverage_sequence);
        assert_eq!(rebuilt.coverage_event_id, state.coverage_event_id);
        assert_eq!(rebuilt.coverage_chain, state.coverage_chain);
        assert_eq!(rebuilt.generation, state.generation + 1);
        assert_eq!(rows_sql(&mut pg), before_rows, "backfill must reproduce the index rows");
        let verify = verify_identity_index(&mut pg, &identity, &stream).expect("verify after rebuild");
        assert!(verify.bool_field("ok").unwrap());
        assert_eq!(verify.get("coverage").unwrap().str_field("coverage_chain").unwrap(), before_chain);
        // Explicit rollback keeps the Journal authority intact and disables the index; a
        // fresh up-migration + rebuild restores an equivalent index.
        pg.simple_query(IDENTITY_INDEX_DOWN_SQL).expect("rollback");
        let gone = pg
            .simple_query("SELECT to_regclass('myrmeon_journal.identity_meta')")
            .expect("probe");
        assert!(gone[0][0].is_none());
        assert_eq!(pg_identity_head(&mut pg, &stream).0, state.coverage_sequence);
        ensure_identity_schema(&mut pg).expect("re-apply schema");
        let restored = rebuild_identity_index(&mut pg, &identity, &stream).expect("re-rebuild");
        assert_eq!(restored.coverage_chain, state.coverage_chain);
        assert_eq!(rows_sql(&mut pg), before_rows);
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup");
    }

    /// Missing/corrupt/version-mismatched/stale coverage and an absent index object all fail
    /// closed; the exact lookup never answers NOT_FOUND from an unverified index.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_missing_or_corrupt_fails_closed() {
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        let stream = identity_test_stream("failclosed");
        let load = load_stream(&mut pg, &stream, 1, &identity)
            .expect("load")
            .expect("stream");
        let events = identity_batch(1, 1);
        let last = events.last().unwrap().clone();
        let state = persist_batch(
            &mut pg,
            &stream,
            1,
            &events,
            last.sequence,
            &last.event_id,
            Some((&identity, &load.identity.as_ref().unwrap())),
        )
        .expect("append")
        .expect("state");
        let key = Digest::of(b"missing identity key");
        assert_eq!(
            lookup_identity(&mut pg, &identity, &stream, "FILL", &key)
                .expect("authoritative miss")
                .str_field("state")
                .unwrap(),
            "NOT_FOUND"
        );
        let fail = |pg: &mut PgConnection, needle: &str| {
            let error = load_stream(pg, &stream, 2, &identity)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(
                error.contains(needle),
                "expected {needle}, got {error}"
            );
        };
        // Missing coverage row.
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("delete meta");
        fail(&mut pg, "IDENTITY_INDEX_MISSING");
        // Corrupt coverage anchor/sequence.
        rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET coverage_sequence = coverage_sequence - 1 WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("corrupt sequence");
        fail(&mut pg, "IDENTITY_INDEX_COVERAGE_MISMATCH");
        // Corrupt anchor event id.
        rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild again");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET coverage_event_id = repeat('0',64) WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("corrupt anchor");
        fail(&mut pg, "IDENTITY_INDEX_COVERAGE_MISMATCH");
        // Wrong index version.
        rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild 3");
        pg.simple_query(&format!(
            "UPDATE myrmeon_journal.identity_meta SET index_version = 2 WHERE stream_id = {}",
            pg::quote_literal(&stream)
        ))
        .expect("wrong version");
        fail(&mut pg, "IDENTITY_INDEX_VERSION_MISMATCH");
        // Missing index object (table dropped): unavailable, not "no identity".
        rebuild_identity_index(&mut pg, &identity, &stream).expect("rebuild 4");
        pg.simple_query("DROP TABLE myrmeon_journal.identity_rows")
            .expect("drop rows table");
        assert!(verify_identity_index(&mut pg, &identity, &stream).is_err());
        assert!(lookup_identity(&mut pg, &identity, &stream, "FILL", &key).is_err());
        ensure_identity_schema(&mut pg).expect("re-apply schema");
        pg.simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
            pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream)
        ))
        .expect("cleanup");
        let _ = state;
    }

    /// Multi-epoch EXPLAIN / row / byte / append-latency evidence (contract §06/§15 gate).
    /// Emits one `R9_T06_PG_EVIDENCE {...}` line per mode for the evidence bundle.
    #[test]
    #[ignore = "requires an explicitly configured disposable PostgreSQL database"]
    fn round9_final_pg_identity_evidence_explain_rows_bytes_latency() {
        fn pct(sorted: &[u128], p: f64) -> u128 {
            if sorted.is_empty() {
                return 0;
            }
            let index = ((sorted.len() as f64 - 1.0) * p).round() as usize;
            sorted[index]
        }
        let config = live_pg_config().expect("configure the isolated MYRMEON_TEST_PG database");
        let mut pg = PgConnection::connect(&config).expect("live PG connect");
        ensure_schema(&mut pg).expect("journal schema");
        reset_identity_objects(&mut pg);
        ensure_identity_schema(&mut pg).expect("identity schema");
        let identity = identity_enabled_config();
        for enabled in [false, true] {
            let stream = identity_test_stream(if enabled { "latency-on" } else { "latency-off" });
            let mut state = if enabled {
                Some(
                    load_stream(&mut pg, &stream, 1, &identity)
                        .expect("load")
                        .expect("stream")
                        .identity
                        .clone()
                        .expect("identity genesis"),
                )
            } else {
                None
            };
            let mut next_sequence = 1u64;
            let rounds = std::env::var("MYRMEON_R9_IDENTITY_ROUNDS").map_or(40, |rounds| {
                rounds.parse::<u64>().expect("positive identity measurement rounds")
            });
            assert!(rounds > 0 && rounds <= 20_000);
            let mut samples = Vec::with_capacity(rounds as usize);
            for _ in 0..rounds {
                let events = identity_batch(1, next_sequence);
                let last = events.last().unwrap().clone();
                let started = std::time::Instant::now();
                let result = persist_batch(
                    &mut pg,
                    &stream,
                    1,
                    &events,
                    last.sequence,
                    &last.event_id,
                    if enabled {
                        Some((&identity, state.as_ref().unwrap()))
                    } else {
                        None
                    },
                );
                samples.push(started.elapsed().as_micros());
                if enabled {
                    state = result.expect("identity append");
                } else {
                    result.expect("legacy append");
                }
                next_sequence = last.sequence + 1;
            }
            let mut sorted = samples.clone();
            sorted.sort_unstable();
            let stats = identity_index_stats(&mut pg, &stream).expect("stats");
            let key = Digest::of_json(
                &Json::object()
                    .set("schema", Json::str("myrmeon-journal-event-identity/1"))
                    .set("epoch", Json::int(1))
                    .set("sequence", Json::int(1)),
            );
            let explain = if enabled {
                Some(explain_identity_lookup(&mut pg, &stream, "EVENT", &key).expect("explain"))
            } else {
                None
            };
            let head = pg_identity_head(&mut pg, &stream);
            let evidence = Json::object()
                .set("schema", Json::str(IDENTITY_INDEX_SCHEMA))
                .set("mode", Json::str(if enabled { "enabled" } else { "disabled" }))
                .set("rounds", Json::int(rounds as i64))
                .set("journal_head", Json::int(head.0 as i64))
                .set("append_latency_us_p50", Json::int(pct(&sorted, 0.50) as i64))
                .set("append_latency_us_p95", Json::int(pct(&sorted, 0.95) as i64))
                .set("append_latency_us_p99", Json::int(pct(&sorted, 0.99) as i64))
                .set("append_latency_us_min", Json::int(sorted.first().copied().unwrap_or(0) as i64))
                .set("append_latency_us_max", Json::int(sorted.last().copied().unwrap_or(0) as i64))
                .set("stats", stats)
                .set(
                    "explain",
                    explain.unwrap_or_else(|| Json::object().set("state", Json::str("disabled"))),
                );
            eprintln!("R9_T06_PG_EVIDENCE {}", evidence.canonical_string());
            pg.simple_query(&format!(
                "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {}",
                pg::quote_literal(&stream), pg::quote_literal(&stream)
            ))
            .expect("cleanup journal");
            if enabled {
                pg.simple_query(&format!(
                    "DELETE FROM myrmeon_journal.identity_rows WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_watermarks WHERE stream_id = {}; DELETE FROM myrmeon_journal.identity_meta WHERE stream_id = {};",
                    pg::quote_literal(&stream), pg::quote_literal(&stream), pg::quote_literal(&stream)
                ))
                .expect("cleanup identity");
            }
        }
    }

}
