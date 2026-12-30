//! Rust market Reader: owns the real paged copy-on-write book, publishes exact compact
//! cuts from pinned versions and archives Raw on an independent background path.
//!
//! MC-W2/R05 closes the previous prototype path (fixture row cloned straight into a cut,
//! Raw written before the publish):
//!
//! 1. controlled Binance Spot / USD-M Perp wire decode via [`market_adapter`] into the
//!    frozen typed `NormalizedMarketEvent` contract (same boundary as the historical
//!    adapter);
//! 2. the decoded book snapshot/delta is applied to the real `myrmeon-market-state` paged COW
//!    ladder; a pinned immutable version yields the published exact compact cut;
//! 3. the cut is published first; the independent [`RawArchive`] background
//!    writer receives its private copy afterwards and can never block the publish path;
//! 4. bridge gaps are published as marked `Continuity::Gap` events and trigger a
//!    controlled re-snapshot; they are never patched with fabricated levels.
//!
//! The legacy fixture row format is still accepted as a *test/historical driver*
//! identity: rows are applied through the same COW ladder and published as pinned cuts.

// Promoted to a top-level module at integration; re-exported for the documented
// `myrmeon_runtime::reader::market_adapter` path.
pub use crate::market_adapter;
#[path = "reader_capture.rs"]
mod capture;
mod custom;
mod public;
pub use public::public_stream;
pub use custom::custom_binding;

use crate::jsonutil;
use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ExactCutRef, Level, MarketCut};
use myrmeon_core::fixed::{Price, Qty};
use myrmeon_core::ids::{Digest, InstrumentId, ScopeId, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    ChannelKind, Continuity, MarketDataAdapter, MarketPayload, NormalizedMarketEvent, QualityStatus,
    SourceBinding,
};
use myrmeon_core::time::{LogicalTime, TimelineId};
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{handshake_client, set_timeouts, PeerRole};
#[cfg(test)]
use myrmeon_platform::ipc::write_frame;
use market_adapter::{
    raw_event_record, BinanceWireAdapter, CowBook, RawArchive, RefreshDeltaRecord, SnapshotFetchError,
    SnapshotFetchSpec, SnapshotPayload, WireProtocol,
};
use std::collections::BTreeMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ReaderConfig {
    pub custom_source: Option<Json>,
    pub service_addr: String,
    pub capture_duration_ms: Option<u64>,
    pub token: String,
    pub boot_file: PathBuf,
    pub dataset: PathBuf,
    pub interval_ms: u64,
    pub loop_forever: bool,
    pub limit: usize,
    pub raw_dir: PathBuf,
    pub ready_file: PathBuf,
    pub venue: String,
    pub instrument: String,
    pub timeline: String,
    pub schedule_digest: Digest,
    pub source_generation: u64,
    pub start_sequence: u64,
    /// Explicit feed mode: `auto` (default; detect fixture shape), `legacy` (book rows)
    /// or `wire` (controlled Binance wire frames).
    pub feed_mode: String,
    /// Optional wire protocol for a wire feed (`binance-spot` / `binance-usdm-perp`).
    pub wire_protocol: Option<String>,
    pub polymarket_market: Option<Json>,
    /// Optional controlled loopback address instead of a fixture file.
    pub wire_loopback_addr: Option<String>,
    /// Optional *real public-market* newline-JSON/TCP feed endpoint. This selects the
    /// production connection/subscribe/reconnect path; the endpoint and every fact decoded
    /// from it are still reported with `live_public_qualified: false` unless a separate
    /// live qualification run exists. Fixtures never stand in for that qualification.
    pub wire_public_addr: Option<String>,
    /// Optional real public Binance WebSocket market stream URL (Spot/Perp combined stream).
    /// Selects the official public WS + REST snapshot/rules adapter (tungstenite/rustls +
    /// ureq). The URL may be a local `ws://` fixture used by deterministic tests; the report
    /// distinguishes controlled fixture vs direct public transport honestly.
    pub wire_public_ws: Option<String>,
    /// Optional REST base override for the public WS adapter (tests/controlled fixtures).
    pub wire_rest_base: Option<String>,
    /// Optional subscribe document written on every public-feed (re)connect.
    pub wire_subscribe: Option<String>,
    /// Maximum loopback/public reconnect budget.
    pub max_reconnects: u32,
    pub retry_origin: &'static str,
    /// Compact publication depth (bounded by the 20-level compact contract).
    pub publish_depth: u32,
    /// Initial REST book depth used for internal reconstruction (Binance public WS only).
    /// This is deliberately independent of `publish_depth`: a deep authoritative book is
    /// still published only as the configured compact cut.
    pub snapshot_depth: u32,
    /// Enable the asynchronous, low-watermark depth refresh for the Binance public WS path.
    pub active_refresh: bool,
    /// Refresh is allowed after confirmed depth stays below this multiple of publish_depth.
    pub refresh_low_watermark_factor: u32,
    /// Consecutive time below the low watermark before a refresh may start (monotonic clock).
    pub refresh_sustain_ms: u64,
    /// Minimum interval between two refresh attempts for the same authoritative book.
    pub refresh_cooldown_ms: u64,
    /// Upper bound for exponential retry backoff after fetch failure/429.
    pub refresh_max_backoff_ms: u64,
    /// Idle polling interval used to notice refresh completion without another market frame.
    pub refresh_poll_ms: u64,
    /// Maximum buffered raw deltas retained for one in-flight candidate snapshot.
    pub refresh_history: usize,
    /// HTTP timeout for one candidate snapshot fetch (independent of the WS read timeout).
    pub refresh_timeout_ms: u64,
    /// Bounded Raw archive queue capacity (historical configured value; the live FIFO is
    /// unbounded and the value is reported for compatibility only).
    pub raw_queue: usize,
    /// Market-workspace scheduled cut deadline offset (ns) applied to `available_at_ns` for
    /// the frozen `ExactCutRef.original_deadline_ns` identity. Legacy/frozen configs that do
    /// not declare it keep the historical 5s value so existing experiment digests stay
    /// byte-identical; new runs must declare it through `market_policy.cut_deadline_ns`.
    pub cut_deadline_ns: i64,
    /// Declared data authorization scope for the controlled feed adapter.
    pub authorized_scope: String,
}

impl ReaderConfig {
    fn retry_policy(&self) -> Json {
        Json::object()
            .set("origin", Json::str(self.retry_origin))
            .set("mode", Json::str(if self.max_reconnects == u32::MAX { "ONGOING" } else { "FINITE" }))
            .set("max_reconnects", Json::int(self.max_reconnects as i64))
    }

    pub fn load(path: &Path) -> Result<ReaderConfig> {
        Self::from_settings(jsonutil::load(path)?)
    }
    pub(crate) fn from_settings(value: Json) -> Result<ReaderConfig> {
        Self::parse_settings(value, false)
    }

    fn parse_settings(value: Json, public_stream: bool) -> Result<ReaderConfig> {
        let integer = |key: &str, default: i64| -> Result<i64> {
            value.get(key).map(|_| value.int_field(key)).transpose().map(|v| v.unwrap_or(default))
        };
        let unsigned = |key: &str, default: i64| -> Result<u64> {
            u64::try_from(integer(key, default)?).map_err(|_| EconError::InvalidInput(format!("{key} must be nonnegative")))
        };
        let publish_depth = u32::try_from(unsigned("publish_depth", 5)?)
            .map_err(|_| EconError::InvalidInput("invalid publish_depth".into()))?;
        if publish_depth == 0 || publish_depth > myrmeon_core::event::MAX_CUT_DEPTH as u32 {
            return Err(EconError::InvalidInput(
                "publish_depth must be in 1..=20".into(),
            ));
        }
        // Initial book depth is a separate configured value from the compact publish depth.
        // Defaults follow the protocol documented REST maximum; explicit values are validated
        // against the documented Binance limit set and are never silently clamped.
        let wire_protocol = value.config_str("wire_protocol")?.map(str::to_string);
        let public_ws = value.config_str("wire_public_ws")?.is_some();
        let capture_duration_ms = value
            .config_integer_in("capture_duration_ms", 1, 86_400_000)?
            .map(|ms| ms as u64);
        let archive_only = capture_duration_ms.is_some();
        if archive_only && (wire_protocol.as_deref() != Some("polymarket") || !public_ws) {
            return Err(EconError::InvalidInput(
                "archive-only capture requires a Polymarket WebSocket".into(),
            ));
        }
        let snapshot_depth = if public_ws {
            if let Some(protocol) = WireProtocol::parse(
                wire_protocol.as_deref().unwrap_or("binance-spot"),
            )
            .ok()
            {
                let default = market_adapter::default_snapshot_depth(protocol);
                let configured = u32::try_from(unsigned("snapshot_depth", default as i64)?)
                    .map_err(|_| EconError::InvalidInput("invalid snapshot_depth".into()))?;
                market_adapter::validate_snapshot_depth(protocol, configured)?
            } else {
                0
            }
        } else {
            0
        };
        // Asynchronous active depth refresh (Binance public WS only). When the key is absent
        // it is enabled exactly for the real public WS source; the same values are reported in
        // the Reader report so an operator can audit the actual policy in force.
        let active_refresh = if public_ws {
            value.get("active_refresh")
                .map(|_| value.bool_field("active_refresh"))
                .transpose()?
                .unwrap_or(true)
        } else {
            false
        };
        let refresh_low_watermark_factor = u32::try_from(unsigned(
            "refresh_low_watermark_factor",
            2,
        )?)
        .map_err(|_| EconError::InvalidInput("invalid refresh_low_watermark_factor".into()))?;
        if !(1..=20).contains(&refresh_low_watermark_factor) {
            return Err(EconError::InvalidInput(
                "refresh_low_watermark_factor must be in 1..=20".into(),
            ));
        }
        let refresh_sustain_ms = unsigned("refresh_sustain_ms", 1_000)?;
        let refresh_cooldown_ms = unsigned("refresh_cooldown_ms", 30_000)?;
        let refresh_max_backoff_ms = unsigned("refresh_max_backoff_ms", 120_000)?;
        let refresh_poll_ms = unsigned("refresh_poll_ms", 100)?;
        let refresh_history = u32::try_from(unsigned("refresh_history", 4_096)?)
            .map_err(|_| EconError::InvalidInput("invalid refresh_history".into()))? as usize;
        let refresh_timeout_ms = unsigned("refresh_timeout_ms", 5_000)?;
        if !(500..=30_000).contains(&refresh_timeout_ms) {
            return Err(EconError::InvalidInput(
                "refresh_timeout_ms must be in 500..=30000".into(),
            ));
        }
        if refresh_sustain_ms > 60_000 {
            return Err(EconError::InvalidInput(
                "refresh_sustain_ms must be <= 60000".into(),
            ));
        }
        if refresh_cooldown_ms < refresh_sustain_ms || refresh_cooldown_ms > 3_600_000 {
            return Err(EconError::InvalidInput(
                "refresh_cooldown_ms must be between refresh_sustain_ms and 3600000".into(),
            ));
        }
        if refresh_max_backoff_ms < refresh_cooldown_ms || refresh_max_backoff_ms > 3_600_000 {
            return Err(EconError::InvalidInput(
                "refresh_max_backoff_ms must be between refresh_cooldown_ms and 3600000".into(),
            ));
        }
        if !(10..=1_000).contains(&refresh_poll_ms) {
            return Err(EconError::InvalidInput(
                "refresh_poll_ms must be in 10..=1000".into(),
            ));
        }
        if !(64..=65_536).contains(&refresh_history) {
            return Err(EconError::InvalidInput(
                "refresh_history must be in 64..=65536".into(),
            ));
        }
        let custom_source = value.config_object("custom_source")?.cloned();
        let is_custom = value.config_str("feed_mode")? == Some("custom");
        if is_custom != custom_source.is_some() || is_custom && (archive_only || public_ws || wire_protocol.is_some()
            || value.config_str("wire_public_addr")?.is_some() || value.config_str("wire_loopback_addr")?.is_some()) {
            return Err(EconError::Unsupported("custom_source requires isolated feed_mode custom"));
        }
        let (service_addr, token, boot_file) = if public_stream || archive_only || custom::archive_only(custom_source.as_ref())? {
            (String::new(), String::new(), PathBuf::new())
        } else {
            (
                jsonutil::string(&value, "service_addr")?,
                jsonutil::string(&value, "token")?,
                PathBuf::from(jsonutil::string(&value, "boot_file")?),
            )
        };
        let persistent_feed = capture_duration_ms.is_none()
            && value.config_str("wire_public_ws")?.is_some_and(|url| {
                url == "OFFICIAL" || url == crate::polymarket::feed::PUBLIC_WS
            });
        Ok(ReaderConfig {
            custom_source,
            service_addr,
            capture_duration_ms,
            token,
            boot_file,
            // A pure network feed (controlled loopback or real public endpoint) needs no
            // fixture dataset path; a file-backed feed validates it when used.
            dataset: PathBuf::from(
                value.config_str("dataset")?.unwrap_or_default(),
            ),
            interval_ms: u64::try_from(value.int_field("interval_ms")?).map_err(|_| EconError::InvalidInput("negative interval_ms".into()))?,
            loop_forever: value.get("loop").map(|_| value.bool_field("loop")).transpose()?.unwrap_or(false),
            limit: usize::try_from(unsigned("limit", 0)?).map_err(|_| EconError::InvalidInput("invalid limit".into()))?,
            raw_dir: PathBuf::from(jsonutil::string(&value, "raw_dir")?),
            ready_file: PathBuf::from(jsonutil::string(&value, "ready_file")?),
            venue: jsonutil::string(&value, "venue")?,
            instrument: jsonutil::string(&value, "instrument")?,
            timeline: jsonutil::string(&value, "timeline")?,
            schedule_digest: Digest::of(b"reader-schedule/1"),
            source_generation: unsigned("source_generation", 1)?,
            start_sequence: unsigned("start_sequence", 1)?,
            feed_mode: value.config_str("feed_mode")?.unwrap_or("auto")
                .to_string(),
            wire_protocol: value.config_str("wire_protocol")?.map(str::to_string),
            polymarket_market: value.config_object("polymarket_market")?.cloned(),
            wire_loopback_addr: value.config_str("wire_loopback_addr")?
                .map(str::to_string),
            wire_public_addr: value.config_str("wire_public_addr")?
                .map(str::to_string),
            wire_public_ws: value.config_str("wire_public_ws")?
                .map(str::to_string),
            wire_rest_base: value.config_str("wire_rest_base")?
                .map(str::to_string),
            wire_subscribe: value.config_str("wire_subscribe")?
                .map(str::to_string),
            retry_origin: if value.get("max_reconnects").is_some() {
                "EXPLICIT"
            } else if persistent_feed {
                "PERSISTENT_OFFICIAL_DEFAULT"
            } else {
                "FINITE_DEFAULT"
            },
            max_reconnects: u32::try_from(unsigned("max_reconnects", if persistent_feed { u32::MAX.into() } else { 3 })?).map_err(|_| EconError::InvalidInput("invalid max_reconnects".into()))?,
            publish_depth,
            snapshot_depth,
            active_refresh,
            refresh_low_watermark_factor,
            refresh_sustain_ms,
            refresh_cooldown_ms,
            refresh_max_backoff_ms,
            refresh_poll_ms,
            refresh_history,
            refresh_timeout_ms,
            raw_queue: value.config_integer_in("raw_queue", 1, i64::MAX)?.unwrap_or(1024) as usize,
            cut_deadline_ns: jsonutil::cut_deadline(&value)?,
            authorized_scope: value.config_str("authorized_scope")?.unwrap_or("data:controlled:read")
                .to_string(),
        })
    }
}

/// Legacy fixture row: a published book snapshot with an optional last trade price.
struct Row {
    occurrence: String,
    bids: Vec<Level>,
    asks: Vec<Level>,
    last_price: Option<Price>,
}

fn parse_levels(value: &Json) -> Result<Vec<Level>> {
    value
        .as_array()
        .ok_or_else(|| EconError::InvalidJson("levels must be an array".into()))?
        .iter()
        .map(Level::from_json)
        .collect()
}

fn load_rows(path: &Path) -> Result<Vec<Row>> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EconError::InvalidInput(format!("reader dataset: {e}")))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let value = Json::parse(line)?;
        let ordinal = rows.len() + 1;
        let occurrence = value
            .get("occurrence")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "fixture-row:{ordinal}:{}",
                    myrmeon_core::ids::Digest::of_json(&value).hex()
                )
            });
        rows.push(Row {
            occurrence,
            bids: parse_levels(
                value
                    .get("bids")
                    .ok_or_else(|| EconError::InvalidJson("missing bids".into()))?,
            )?,
            asks: parse_levels(
                value
                    .get("asks")
                    .ok_or_else(|| EconError::InvalidJson("missing asks".into()))?,
            )?,
            last_price: match value.get("last_price") {
                Some(Json::Str(text)) => Some(Price::parse(text)?),
                _ => None,
            },
        });
    }
    Ok(rows)
}

/// Detect the fixture identity without guessing channels: a JSONL first non-comment line
/// with `bids`/`asks` arrays is a legacy/historical book-row fixture, anything with wire
/// markers is a controlled wire feed.
fn detect_feed_mode(path: &Path, configured: &str) -> Result<&'static str> {
    match configured {
        "legacy" => return Ok("legacy"),
        "wire" => return Ok("wire"),
        "auto" => {}
        other => {
            return Err(EconError::InvalidInput(format!(
                "unknown feed_mode {other}"
            )))
        }
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| EconError::InvalidInput(format!("reader dataset: {e}")))?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let value = Json::parse(line)?;
        if value.get("bids").is_some() && value.get("asks").is_some() {
            return Ok("legacy");
        }
        return Ok("wire");
    }
    Err(EconError::InvalidInput("reader dataset is empty".into()))
}

struct PublishStats {
    cuts: u64,
    events: u64,
    gaps: u64,
    reconnects: u64,
    publish_ns_max: u64,
    publish_ns_total: u64,
    raw_accepted: u64,
    /// Real Raw-path enqueue/closed errors (never a normal-backlog signal).
    raw_write_errors: u64,
    /// Real permanently-unwritten Raw records (exact ranges are in the archive report).
    raw_dropped: u64,
    channels: BTreeMap<String, u64>,
    /// Typed relay frames/events published for non-book channels.
    typed_frames: u64,
    typed_events: u64,
    /// Cross-generation occurrence duplicates suppressed (same occurrence never counted
    /// twice even if a reconnect replays it).
    duplicate_occurrences: u64,
    /// Bounded recent gap records (quality reporting, never fabricated valid data).
    gap_records: Vec<Json>,
    /// Wire sequencing/bridge continuity facts from the adapter.
    bridge: Option<Json>,
    qualification: Option<Json>,
    /// Non-blocking active depth-refresh facts (candidate requests, takeover outcomes).
    refresh: Option<Json>,
    /// Requested internal snapshot depth / actual certified depth at the end of the run.
    snapshot_depth: u32,
    certified_bid_depth: u32,
    certified_ask_depth: u32,
    low_watermark_depth: u32,
    /// Last processed market event boundary, used only to bind a truthful depth-takeover
    /// maintenance row to the Reader sequence (never a synthetic market event).
    last_event_source_sequence: u64,
    last_event_available_at_ns: i64,
}

/// Bounded most-recent gap records retained in the Reader report.
const GAP_RECORDS_KEPT: usize = 16;

impl PublishStats {
    fn new() -> PublishStats {
        PublishStats {
            cuts: 0,
            events: 0,
            gaps: 0,
            reconnects: 0,
            publish_ns_max: 0,
            publish_ns_total: 0,
            raw_accepted: 0,
            raw_write_errors: 0,
            raw_dropped: 0,
            channels: BTreeMap::new(),
            typed_frames: 0,
            typed_events: 0,
            duplicate_occurrences: 0,
            gap_records: Vec::new(),
            bridge: None,
            qualification: None,
            refresh: None,
            snapshot_depth: 0,
            certified_bid_depth: 0,
            certified_ask_depth: 0,
            low_watermark_depth: 0,
            last_event_source_sequence: 0,
            last_event_available_at_ns: 0,
        }
    }

    fn note_gap(&mut self, event: &NormalizedMarketEvent, kind: &str) {
        // A failed reconnect snapshot and the delivery gap on that same
        // boundary are two causes of one break. Keep both facts for diagnosis.
        let same_boundary = self.gap_records.last().is_some_and(|last|
            last.str_field("alias") == Ok(&event.binding.alias)
            && last.str_field("occurrence") == Ok(&event.native_occurrence_id)
            && last.int_field("generation") == Ok(event.source_generation as i64)
            && last.int_field("sequence") == Ok(event.source_sequence as i64));
        if !same_boundary { self.gaps += 1; }
        if self.gap_records.len() >= GAP_RECORDS_KEPT {
            self.gap_records.remove(0);
        }
        self.gap_records.push(
            Json::object()
                .set("kind", Json::str(kind))
                .set("channel", Json::str(event.kind.as_str()))
                .set("alias", Json::str(event.binding.alias.clone()))
                .set("occurrence", Json::str(event.native_occurrence_id.clone()))
                .set("generation", Json::int(event.source_generation as i64))
                .set("sequence", Json::int(event.source_sequence as i64))
                .set("status", Json::str(event.continuity.status.as_str()))
                .set("reason", Json::str(event.continuity.reason.clone())),
        );
    }

    fn observe_publish(&mut self, elapsed: Duration) {
        let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        self.cuts += 1;
        self.publish_ns_total += ns;
        self.publish_ns_max = self.publish_ns_max.max(ns);
    }

    fn to_json(&self, mode: &str, depth: u32, venue: &str, instrument: &str) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-reader-report/1"))
            .set("mode", Json::str(mode))
            .set("venue", Json::str(venue))
            .set("instrument", Json::str(instrument))
            .set("publish_depth", Json::int(depth as i64))
            .set("requested_snapshot_depth", Json::int(self.snapshot_depth as i64))
            .set("certified_bid_depth", Json::int(self.certified_bid_depth as i64))
            .set("certified_ask_depth", Json::int(self.certified_ask_depth as i64))
            .set("low_watermark_depth", Json::int(self.low_watermark_depth as i64))
            .set("events", Json::int(self.events as i64))
            .set("cuts_published", Json::int(self.cuts as i64))
            .set("typed_frames", Json::int(self.typed_frames as i64))
            .set("typed_events", Json::int(self.typed_events as i64))
            .set(
                "duplicate_occurrences_suppressed",
                Json::int(self.duplicate_occurrences as i64),
            )
            .set("bridge_gaps", Json::int(self.gaps as i64))
            .set("refresh", match self.refresh.as_ref() { Some(refresh) => refresh.clone(), None => Json::Null })
            .set("reconnects", Json::int(self.reconnects as i64))
            .set("raw_accepted", Json::int(self.raw_accepted as i64))
            .set(
                "raw_write_errors",
                Json::int(self.raw_write_errors as i64),
            )
            .set("raw_dropped", Json::int(self.raw_dropped as i64))
            .set(
                "publish_ns_max",
                Json::int(self.publish_ns_max.min(i64::MAX as u64) as i64),
            )
            .set(
                "publish_ns_avg",
                Json::int(if self.cuts == 0 {
                    0
                } else {
                    (self.publish_ns_total / self.cuts).min(i64::MAX as u64) as i64
                }),
            )
            .set(
                "channels",
                Json::Object(
                    self.channels
                        .iter()
                        .map(|(kind, count)| (kind.clone(), Json::int(*count as i64)))
                        .collect(),
                ),
            )
            .set("recent_gaps", Json::array(self.gap_records.clone()))
            .set(
                "bridge",
                match &self.bridge {
                    Some(value) => value.clone(),
                    None => Json::Null,
                },
            )
    }
}

fn build_cut(
    config: &ReaderConfig,
    scope: &ScopeId,
    venue: &VenueId,
    instrument: &InstrumentId,
    timeline: &TimelineId,
    pinned_bids: Vec<Level>,
    pinned_asks: Vec<Level>,
    last_price: Option<Price>,
    generation: u64,
    sequence: u64,
    occurrence: &str,
    occurred_ns: Option<i64>,
    received_ns: i64,
    available_ns: i64,
    rules_version: &str,
) -> Result<MarketCut> {
    let logical = LogicalTime::new(timeline.clone(), occurred_ns.unwrap_or(received_ns));
    let cut = MarketCut {
        venue: venue.clone(),
        instrument: instrument.clone(),
        cut_ref: ExactCutRef {
            scope: scope.clone(),
            source_generation: generation,
            apply_sequence: sequence,
            source_identity: occurrence.to_string(),
            schedule_digest: config.schedule_digest,
            rules_version: rules_version.to_string(),
            occurred_at_ns: occurred_ns,
            received_at_ns: received_ns,
            available_at_ns: available_ns,
            logical_time: logical,
            // Market-workspace configured schedule boundary; never a per-order deadline.
            original_deadline_ns: available_ns.saturating_add(config.cut_deadline_ns),
        },
        bids: pinned_bids,
        asks: pinned_asks,
        last_price,
    };
    cut.validate()?;
    Ok(cut)
}

// ---------------------------------------------------------------------------------------
// I02: non-blocking publication. The Reader ingress/apply loop only enqueues outbound
// frames into an unbounded FIFO; a dedicated per-connection writer thread owns the socket.
// Order is the enqueue order (declared causality is never reordered) and a real write
// failure reports the exact undelivered sequence range instead of substituting "latest".
// ---------------------------------------------------------------------------------------

/// One outbound frame in publication order.
struct OutboundFrame {
    seq: u64,
    queued_at: Instant,
    payload: Box<[u8]>,
    encode_ns: u64,
    recovery: Option<Box<RecoveryPublication>>,
}

/// Bound to the first successfully enqueued book cut of THIS generation, never
/// inferred from a later event or from the total number of typed frames.
struct RecoveryPublication {
    incident: String,
    generation: u64,
    market_cuts: u64,
    context: crate::faults::Context,
    observer: Arc<crate::faults::Observer>,
}

impl RecoveryPublication {
    fn confirm(self, sequence: u64) {
        self.observer.queue(self.context.observe("READER", "PUBLIC_FEED", "PROGRESS_CONFIRMED",
            "NEW_GENERATION_CUT_WRITTEN_TO_SERVICE").set("last_progress", Json::object()
                .set("source_generation", Json::int(self.generation as i64))
                .set("market_cuts", Json::int(self.market_cuts as i64))
                .set("reader_publication_sequence", Json::int(sequence as i64)))
            .set("evidence", Json::object().set("incident_id", Json::str(self.incident))));
    }
}

#[derive(Default)]
struct PublishLive {
    enqueued: AtomicU64,
    written: AtomicU64,
    observe: bool,
    queue_wait_peak_ns: AtomicU64,
    ingress_age_peak_ns: AtomicU64,
    source_skew_peak_ns: AtomicU64,
    clock_exceptions: AtomicU64,
    age_samples: AtomicU64,
    failed: AtomicBool,
    first_not_enqueued: AtomicU64,
    possibly_sent: AtomicU64,
    outstanding_frames_peak: AtomicU64,
    outstanding_bytes: std::sync::atomic::AtomicUsize,
    outstanding_bytes_peak: std::sync::atomic::AtomicUsize,
    windows_pending_writes: AtomicU64,
    error: Mutex<Option<String>>,
}

impl PublishLive {
    // Observe from a weak reference. No file operations or periodic locks
    // on ingress, including when the consumer has stopped reading.
    fn watch(live: &Arc<Self>, dir: std::path::PathBuf) {
        let weak = Arc::downgrade(live);
        let _ = std::thread::Builder::new().name("reader-pressure".into()).spawn(move || {
            use std::io::Write;
            let path = dir.join(format!("reader-pressure-{}-{}.csv",std::process::id(),jsonutil::now_ns()));
            let Ok(mut file) = std::fs::OpenOptions::new().create_new(true).write(true).open(path) else { return };
            let _ = writeln!(file,"utc_ns,enqueued,written,backlog,wire_bytes,peak_frames,peak_bytes,peak_wait_ns,samples,peak_inbound_ns,peak_source_skew_ns,clock_exceptions,failed");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let Some(live) = weak.upgrade() else { break };
                let done = live.written.load(Ordering::Acquire);
                let queued = live.enqueued.load(Ordering::Acquire);
                if writeln!(file,"{},{queued},{done},{},{},{},{},{},{},{},{},{},{}",jsonutil::now_ns(),
                    queued.saturating_sub(done),live.outstanding_bytes.load(Ordering::Relaxed),
                    live.outstanding_frames_peak.load(Ordering::Relaxed),
                    live.outstanding_bytes_peak.load(Ordering::Relaxed),
                    live.queue_wait_peak_ns.load(Ordering::Relaxed),live.age_samples.load(Ordering::Relaxed),
                    live.ingress_age_peak_ns.load(Ordering::Relaxed),live.source_skew_peak_ns.load(Ordering::Relaxed),
                    live.clock_exceptions.load(Ordering::Relaxed),live.failed.load(Ordering::Relaxed)).is_err() { break; }
            }
        });
    }

    fn observe_times(&self, published: i64, received: i64, venue: Option<i64>) {
        // Exchange skew includes clock offset. Never treat it as a deadline.
        let observe = |peak: &AtomicU64, end: i64, start: i64| {
            if let Some(ns) = end.checked_sub(start).filter(|d| start > 0 && (0..86_400_000_000_000).contains(d)) {
                peak.fetch_max(ns as u64, Ordering::Relaxed);
            } else {
                self.clock_exceptions.fetch_add(1, Ordering::Relaxed);
            }
        };
        observe(&self.ingress_age_peak_ns, published, received);
        if let Some(occurred) = venue { observe(&self.source_skew_peak_ns, received, occurred); }
        self.age_samples.fetch_add(1, Ordering::Relaxed);
    }

    fn sample_due(&self) -> bool {
        self.observe && self.enqueued.load(Ordering::Relaxed) % 1024 == 0
    }

    fn set_failure(&self, error: String) {
        self.error.lock().expect("Reader publication error lock poisoned").get_or_insert(error);
        self.failed.store(true, Ordering::Release);
    }
}

/// Honest delivery accounting for one Reader connection: enqueued != delivered.
#[derive(Debug, Clone, Default)]
pub struct PublishOutcome {
    pub enqueued: u64,
    pub written: u64,
    pub outstanding_frames_peak: u64,
    pub outstanding_wire_bytes_peak: usize,
    pub windows_pending_writes: u64,
    pub max_wait_to_write_ns: u64,
    pub max_encode_and_write_ns: u64,
    pub failed: bool,
    pub error: Option<String>,
    pub first_undelivered: Option<u64>,
    pub last_undelivered: Option<u64>,
    pub first_not_enqueued: Option<u64>,
    /// The active frame when a write failed. The peer may have received it despite the failure.
    pub possibly_sent_seq: Option<u64>,
    pub undelivered_count: u64,
    pub last_written_seq: Option<u64>,
}

impl PublishOutcome {
    pub fn complete(&self) -> bool {
        !self.failed && self.enqueued == self.written && self.undelivered_count == 0
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-reader-publish-report/1"))
            .set("mode", Json::str("independent-writer-bounded-fifo"))
            .set("frame_capacity", Json::int(PUBLISH_FRAME_CAPACITY as i64))
            .set("wire_byte_capacity", Json::int(PUBLISH_BYTE_CAPACITY as i64))
            .set("enqueued", Json::int(self.enqueued as i64))
            .set("written", Json::int(self.written as i64))
            .set("outstanding_frames_peak", Json::int(self.outstanding_frames_peak as i64))
            .set("outstanding_wire_bytes_peak", Json::int(self.outstanding_wire_bytes_peak as i64))
            .set("windows_pending_writes", Json::int(self.windows_pending_writes as i64))
            .set("first_not_enqueued_seq", self.first_not_enqueued.map_or(Json::Null, |seq| Json::int(seq as i64)))
            .set("possibly_sent_seq", self.possibly_sent_seq.map_or(Json::Null, |seq| Json::int(seq as i64)))
            .set("max_wait_to_write_ns", Json::int(self.max_wait_to_write_ns as i64))
            .set("max_encode_and_write_ns", Json::int(self.max_encode_and_write_ns as i64))
            .set("failed", Json::Bool(self.failed))
            .set(
                "first_undelivered_seq",
                match self.first_undelivered {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "last_undelivered_seq",
                match self.last_undelivered {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "undelivered_count",
                Json::int(self.undelivered_count as i64),
            )
            .set(
                "last_written_seq",
                match self.last_written_seq {
                    Some(value) => Json::int(value as i64),
                    None => Json::Null,
                },
            )
            .set(
                "error",
                match &self.error {
                    Some(error) => Json::str(error.clone()),
                    None => Json::Null,
                },
            )
    }
}

#[derive(Default)]
struct PublishWriterReport {
    max_wait_to_write_ns: u64,
    max_encode_and_write_ns: u64,
}

// A measured slow consumer drained 4,172 retained frames without losing continuity.
// Retain headroom for that case and the existing 4,000-frame pause test.
const PUBLISH_FRAME_CAPACITY: usize = 8192;
const PUBLISH_BYTE_CAPACITY: usize = myrmeon_platform::ipc::MAX_FRAME_BYTES + 4;

#[cfg(windows)]
type PublicationAbort = Arc<crate::service_winsock_send::CancelSignal>;
#[cfg(not(windows))]
type PublicationAbort = TcpStream;

/// Per-connection publisher with one socket owner and a bounded FIFO.
pub struct PublishOutbox {
    tx: Option<SyncSender<OutboundFrame>>,
    handle: Option<JoinHandle<PublishWriterReport>>,
    live: Arc<PublishLive>,
    abort: Option<PublicationAbort>,
    enqueue: Mutex<()>,
}

impl PublishOutbox {
    fn archive_only() -> Self {
        Self {
            tx: None,
            handle: None,
            live: Arc::new(PublishLive::default()),
            abort: None,
            enqueue: Mutex::new(()),
        }
    }

    pub fn spawn(stream: TcpStream) -> PublishOutbox {
        let samples = std::env::var_os("MYRMEON_EXEC_SAMPLE_DIR").filter(|v| !v.is_empty());
        let live = Arc::new(PublishLive { observe: samples.is_some(), ..Default::default() });
        if let Some(dir) = samples { PublishLive::watch(&live, dir.into()); }
        #[cfg(windows)]
        let abort = crate::service_winsock_send::CancelSignal::new().map(Arc::new);
        #[cfg(not(windows))]
        let abort = stream.try_clone();
        let abort = match abort {
            Ok(abort) => abort,
            Err(error) => {
                live.set_failure(format!("reader publication cancellation setup: {error}"));
                return PublishOutbox {
                    tx: None, handle: None, live, abort: None, enqueue: Mutex::new(()),
                };
            }
        };
        let (tx, rx) = sync_channel::<OutboundFrame>(PUBLISH_FRAME_CAPACITY);
        let writer_live = live.clone();
        #[cfg(windows)]
        let writer_abort = Arc::clone(&abort);
        let handle = std::thread::spawn(move || {
            let mut report = PublishWriterReport::default();
            #[cfg(windows)]
            let write_timeout = match stream.write_timeout() {
                Ok(timeout) => timeout,
                Err(error) => {
                    writer_live.set_failure(format!("reader publication socket timeout: {error}"));
                    return report;
                }
            };
            #[cfg(windows)]
            let send_is_pending = AtomicBool::new(false);
            #[cfg(windows)]
            let mut sender = match crate::service_winsock_send::Sender::new(
                &stream, &writer_abort, &writer_live.windows_pending_writes, &send_is_pending,
            ) {
                Ok(sender) => sender,
                Err(error) => {
                    writer_live.set_failure(format!("reader publication writer setup: {error}"));
                    return report;
                }
            };
            #[cfg(not(windows))]
            let mut stream = stream;
            while let Ok(frame) = rx.recv() {
                if writer_live.failed.load(Ordering::Acquire) {
                    break;
                }
                let write_started = Instant::now();
                let wait_ns = write_started.duration_since(frame.queued_at)
                    .as_nanos().min(i64::MAX as u128) as u64;
                if writer_live.observe && wait_ns > report.max_wait_to_write_ns {
                    writer_live.queue_wait_peak_ns.store(wait_ns, Ordering::Relaxed);
                }
                report.max_wait_to_write_ns = report.max_wait_to_write_ns.max(wait_ns);
                #[cfg(windows)]
                let write_result = sender.write_frame_with_timeout(&frame.payload, write_timeout);
                #[cfg(not(windows))]
                let write_result = myrmeon_platform::ipc::write_frame_payload(&mut stream, &frame.payload);
                let write_ns = write_started.elapsed().as_nanos().min(i64::MAX as u128) as u64;
                let encode_and_write_ns = (write_ns + frame.encode_ns).min(i64::MAX as u64);
                report.max_encode_and_write_ns = report.max_encode_and_write_ns.max(encode_and_write_ns);
                if let Err(error) = write_result {
                    writer_live.possibly_sent.store(frame.seq, Ordering::Release);
                    writer_live.set_failure(format!("reader publish seq {}: {error}", frame.seq));
                    #[cfg(not(windows))]
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    break;
                }
                writer_live.outstanding_bytes.fetch_sub(frame.payload.len() + 4, Ordering::AcqRel);
                writer_live.written.store(frame.seq, Ordering::Release);
                if let Some(recovery) = frame.recovery {
                    // Only a completed local socket write confirms publication progress.
                    (*recovery).confirm(frame.seq);
                }
            }
            report
        });
        PublishOutbox {
            tx: Some(tx), handle: Some(handle), live, abort: Some(abort), enqueue: Mutex::new(()),
        }
    }

    /// Enqueue in publication order without waiting for socket writes or capacity.
    pub fn publish(&self, message: Json) -> Result<()> {
        self.publish_with_recovery(message, None)
    }

    fn publish_with_recovery(&self, message: Json, recovery: Option<RecoveryPublication>) -> Result<()> {
        if self.tx.is_none() && !self.live.failed.load(Ordering::Acquire) {
            return Ok(());
        }
        let _enqueue = self.enqueue.lock().expect("Reader publication lock poisoned");
        let seq = self.live.enqueued.load(Ordering::Relaxed) + 1;
        if self.live.failed.load(Ordering::Acquire) {
            return Err(self.reject(seq, "reader publication already stopped"));
        }
        let encode_started = Instant::now();
        let payload = message.canonical_bytes().into_boxed_slice();
        let encode_ns = encode_started.elapsed().as_nanos().min(i64::MAX as u128) as u64;
        let wire_bytes = payload.len() + 4;
        let outstanding = seq.saturating_sub(self.live.written.load(Ordering::Acquire));
        let retained = self.live.outstanding_bytes.load(Ordering::Acquire);
        if wire_bytes > PUBLISH_BYTE_CAPACITY {
            return Err(self.reject(seq, "reader publication frame exceeds IPC limit"));
        }
        if outstanding > PUBLISH_FRAME_CAPACITY as u64 || retained + wire_bytes > PUBLISH_BYTE_CAPACITY {
            return Err(self.reject(seq, "READER_PUBLICATION_CAPACITY"));
        }
        let reserved = self.live.outstanding_bytes.fetch_add(wire_bytes, Ordering::AcqRel) + wire_bytes;
        let frame = OutboundFrame {
            seq, queued_at: Instant::now(), payload, encode_ns, recovery: recovery.map(Box::new),
        };
        let sender = self.tx.as_ref().expect("running Reader publisher has a sender");
        if let Err(error) = sender.try_send(frame) {
            self.live.outstanding_bytes.fetch_sub(wire_bytes, Ordering::AcqRel);
            let reason = match error {
                TrySendError::Full(_) => "READER_PUBLICATION_CAPACITY",
                TrySendError::Disconnected(_) => "reader publication writer stopped",
            };
            return Err(self.reject(seq, reason));
        }
        self.live.outstanding_frames_peak.fetch_max(outstanding, Ordering::Relaxed);
        self.live.outstanding_bytes_peak.fetch_max(reserved, Ordering::Relaxed);
        self.live.enqueued.store(seq, Ordering::Release);
        Ok(())
    }

    fn reject(&self, seq: u64, reason: &str) -> EconError {
        let _ = self.live.first_not_enqueued.compare_exchange(0, seq, Ordering::AcqRel, Ordering::Acquire);
        self.live.set_failure(reason.to_owned());
        if let Some(abort) = &self.abort {
            #[cfg(windows)]
            abort.request();
            #[cfg(not(windows))]
            let _ = abort.shutdown(std::net::Shutdown::Both);
        }
        let enqueued = self.live.enqueued.load(Ordering::Acquire);
        let written = self.live.written.load(Ordering::Acquire);
        let detail = self.live.error.lock().expect("Reader publication error lock poisoned");
        EconError::InvalidInput(format!(
            "Reader publication interrupted: enqueued={enqueued} written={written} undelivered={} first_not_enqueued={} error={}",
            enqueued.saturating_sub(written), self.live.first_not_enqueued.load(Ordering::Acquire),
            detail.as_deref().unwrap_or("writer stopped"),
        ))
    }

    /// Drain the accepted prefix and distinguish local socket writes from rejected frames.
    pub fn finish(mut self) -> PublishOutcome {
        self.tx.take();
        let report = match self.handle.take().map(JoinHandle::join) {
            Some(Ok(report)) => report,
            Some(Err(_)) => {
                self.live.set_failure("reader publication writer panicked".into());
                PublishWriterReport::default()
            }
            None => PublishWriterReport::default(),
        };
        let enqueued = self.live.enqueued.load(Ordering::Acquire);
        let written = self.live.written.load(Ordering::Acquire);
        let first_not_enqueued = self.live.first_not_enqueued.load(Ordering::Acquire);
        let possibly_sent = self.live.possibly_sent.load(Ordering::Acquire);
        PublishOutcome {
            enqueued,
            written,
            outstanding_frames_peak: self.live.outstanding_frames_peak.load(Ordering::Relaxed),
            outstanding_wire_bytes_peak: self.live.outstanding_bytes_peak.load(Ordering::Relaxed),
            windows_pending_writes: self.live.windows_pending_writes.load(Ordering::Relaxed),
            max_wait_to_write_ns: report.max_wait_to_write_ns,
            max_encode_and_write_ns: report.max_encode_and_write_ns,
            failed: self.live.failed.load(Ordering::Acquire),
            error: self.live.error.lock().expect("Reader publication error lock poisoned").clone(),
            first_undelivered: (written < enqueued).then_some(written + 1),
            last_undelivered: (written < enqueued).then_some(enqueued),
            first_not_enqueued: (first_not_enqueued > 0).then_some(first_not_enqueued),
            possibly_sent_seq: (possibly_sent > 0).then_some(possibly_sent),
            undelivered_count: enqueued.saturating_sub(written),
            last_written_seq: (written > 0).then_some(written),
        }
    }
}

impl Drop for PublishOutbox {
    fn drop(&mut self) {
        // Best-effort drain; `finish` is required for the verified delivery report.
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn publish(
    outbox: &PublishOutbox,
    cut: &MarketCut,
    events: &[NormalizedMarketEvent],
    stats: &mut PublishStats,
    recovery: Option<RecoveryPublication>,
) -> Result<()> {
    let message = protocol::market_cut_with_events(cut, None, events);
    let published = jsonutil::now_ns();
    if outbox.live.sample_due() {
        let reference = &cut.cut_ref;
        outbox.live.observe_times(published, reference.received_at_ns, reference.occurred_at_ns);
    }
    let message = message.set("published_utc_ns",Json::int(published));
    let started = Instant::now();
    outbox
        .publish_with_recovery(message, recovery)
        .map_err(|error| EconError::InvalidInput(format!("reader publish: {error}")))?;
    stats.observe_publish(started.elapsed());
    Ok(())
}

fn enqueue_raw(archive: &RawArchive, value: &Json, stats: &mut PublishStats) {
    // Raw admission is independent of publication and records the exact rejected suffix.
    // The writer retains and drains the already accepted prefix.
    match archive.append(value) {
        Ok(_) => stats.raw_accepted += 1,
        Err(_) => stats.raw_write_errors += 1,
    }
}

/// Publish one typed relay frame for non-book channels. The frame carries the exact cut
/// reference it was published against (the same boundary history uses), the source-ordered
/// typed events and (for gap observations only) their explicit continuity status. This is
/// the frame that makes Trade/Quote/Perp*/Observation dispatch complete instead of a
/// funding-only patch.
fn publish_typed(
    outbox: &PublishOutbox,
    events: &[NormalizedMarketEvent],
    boundary: Option<&ExactCutRef>,
    stats: &mut PublishStats,
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let message = protocol::market_event(events, boundary, None);
    let published = jsonutil::now_ns();
    if outbox.live.sample_due() {
        if let Some(oldest) = events.iter().min_by_key(|event| event.received_at_ns) {
            outbox.live.observe_times(published, oldest.received_at_ns, oldest.occurred_at_ns);
        }
    }
    let message = message.set("published_utc_ns",Json::int(published));
    outbox
        .publish(message)
        .map_err(|error| EconError::InvalidInput(format!("reader typed publish: {error}")))?;
    stats.typed_frames += 1;
    stats.typed_events += events.len() as u64;
    Ok(())
}

/// Bounded cross-generation occurrence dedup.
///
/// A reconnect can replay the same underlying market occurrence under a new source
/// generation. The same occurrence must never be published (and therefore counted) twice,
/// regardless of generation; the adapter's own resync is still published because it is a
/// book *snapshot repair* carrying explicit new generation identity.
struct OccurrenceDedup {
    seen: std::collections::BTreeSet<(String, String)>,
    order: std::collections::VecDeque<(String, String)>,
    capacity: usize,
    suppressed: u64,
}

impl OccurrenceDedup {
    fn new(capacity: usize) -> OccurrenceDedup {
        OccurrenceDedup {
            seen: std::collections::BTreeSet::new(),
            order: std::collections::VecDeque::new(),
            capacity: capacity.max(64),
            suppressed: 0,
        }
    }

    /// Returns `true` when this occurrence is new and may be published.
    fn observe(&mut self, event: &NormalizedMarketEvent) -> bool {
        let key = (
            event.binding.alias.clone(),
            event.native_occurrence_id.clone(),
        );
        if self.seen.contains(&key) {
            self.suppressed += 1;
            return false;
        }
        self.seen.insert(key.clone());
        self.order.push_back(key);
        while self.order.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        true
    }
}

fn run_legacy(
    config: &ReaderConfig,
    rows: &[Row],
    outbox: &PublishOutbox,
    archive: &RawArchive,
    stats: &mut PublishStats,
    capture: &mut capture::Capture,
) -> Result<()> {
    let timeline = TimelineId::new(config.timeline.clone())?;
    let scope = ScopeId::new(format!("{}-{}", config.venue, config.instrument))?;
    let venue = VenueId::new(config.venue.clone())?;
    let instrument = InstrumentId::new(config.instrument.clone())?;
    let ready = Json::object()
        .set("status", Json::str("READY"))
        .set("mode", Json::str("legacy-historical-fixture"))
        .set("rows", Json::int(rows.len() as i64))
        .set("pid", Json::int(std::process::id() as i64));
    let _ = jsonutil::save(&config.ready_file, &ready);
    let mut book = CowBook::default();
    let start_utc = jsonutil::now_ns();
    let mut sequence: u64 = config.start_sequence.saturating_sub(1);
    loop {
        for row in rows {
            sequence += 1;
            if config.limit > 0 && sequence > config.limit as u64 {
                return Ok(());
            }
            let available = start_utc + (sequence as i64) * (config.interval_ms as i64) * 1_000_000;
            // Real paged-COW snapshot application, then an exact pinned compact cut.
            let pinned = book.apply_snapshot(&row.bids, &row.asks)?;
            if let Some(price) = row.last_price {
                book.set_last_trade_price(price);
            }
            let (pinned_bids, pinned_asks) =
                CowBook::cut_levels(&pinned, config.publish_depth);
            let cut = build_cut(
                config,
                &scope,
                &venue,
                &instrument,
                &timeline,
                pinned_bids,
                pinned_asks,
                book.last_trade_price(),
                config.source_generation,
                sequence,
                &row.occurrence,
                Some(sequence as i64),
                available,
                available,
                "rules/1",
            )?;
            // Publish first; Raw archival is an independent non-blocking copy afterwards.
            publish(outbox, &cut, &[], stats, None)?;
            let raw_line = Json::object()
                .set("schema", Json::str("myrmeon-raw-market-row/1"))
                .set("sequence", Json::int(sequence as i64))
                .set("cut_digest", Json::str(cut.cut_ref.digest().hex()))
                .set("cut", cut.to_json())
                .set("cow_version", Json::int(book.version() as i64));
            enqueue_raw(archive, &raw_line, stats);
            stats.events += 1;
            stats.channels.insert("CUT".into(), stats.cuts);
            capture.legacy();
            if config.interval_ms > 0 {
                std::thread::sleep(Duration::from_millis(config.interval_ms));
            }
        }
        if !config.loop_forever {
            break;
        }
    }
    Ok(())
}

/// Resolve the same wire bindings as startup without connecting to a market or Service.
pub fn declared_bindings(config: &ReaderConfig) -> Result<Vec<SourceBinding>> {
    if config.custom_source.is_some() {
        return Ok(vec![custom::binding(config)?]);
    }
    if config.wire_protocol.as_deref() == Some("polymarket") {
        let market = config.polymarket_market.as_ref().ok_or(EconError::Unsupported("Gamma market binding required"))?;
        let outcome = crate::polymarket::market_outcomes(market)?.into_iter()
            .find(|outcome| outcome.instrument.as_str() == config.instrument && config.venue == "polymarket")
            .ok_or(EconError::Unsupported("Polymarket Reader instrument and market disagree"))?;
        return myrmeon_core::wire_capabilities::prediction_market_feed(
            &outcome.instrument, &config.authorized_scope, config.publish_depth).map(|(_, bindings)| bindings);
    }
    if config.feed_mode == "wire" || config.wire_loopback_addr.is_some() ||
        config.wire_public_addr.is_some() || config.wire_public_ws.is_some() {
        let adapter = wire_adapter(config)?;
        return Ok(MarketDataAdapter::discover(&adapter));
    }
    Ok(Vec::new())
}

fn wire_adapter(config: &ReaderConfig) -> Result<BinanceWireAdapter> {
    let protocol = WireProtocol::parse(
        config
            .wire_protocol
            .as_deref()
            .unwrap_or("binance-spot"),
    )?;
    // Official public Binance WS + REST snapshot/rules path first (real direct public feed or
    // a local controlled ws/http fixture in deterministic tests).
    if config.wire_public_ws.is_some() {
        return BinanceWireAdapter::public_ws(
            protocol,
            &config.instrument,
            &config.authorized_scope,
            config.publish_depth,
            config.snapshot_depth,
            config.wire_public_ws.as_deref().filter(|url|*url!="OFFICIAL"),
            config.wire_rest_base.as_deref(),
            config.max_reconnects,
            config.wire_subscribe.clone(),
        );
    }
    // Real public-market path next: connect/subscribe/reconnect over a configured public
    // newline-JSON feed. Fixtures and the controlled loopback stay deterministic tests.
    if let Some(addr) = config.wire_public_addr.as_deref() {
        return BinanceWireAdapter::public_tcp(
            protocol,
            &config.instrument,
            &config.authorized_scope,
            config.publish_depth,
            addr,
            config.max_reconnects,
            0,
            config.wire_subscribe.clone(),
        );
    }
    match &config.wire_loopback_addr {
        Some(addr) => BinanceWireAdapter::loopback(
            protocol,
            &config.instrument,
            &config.authorized_scope,
            config.publish_depth,
            addr,
            config.max_reconnects,
            0,
        ),
        None => BinanceWireAdapter::fixture(
            protocol,
            &config.instrument,
            &config.authorized_scope,
            config.publish_depth,
            &config.dataset,
        ),
    }
}

trait ReaderFeed: MarketDataAdapter {
    fn restart_book_stream(&mut self) -> Result<bool>;
    fn generation(&self) -> u64;
    fn transport(&self) -> &'static str;
    fn transport_metrics(&self) -> Json;
    fn is_public_feed(&self) -> bool;
    fn is_public_ws_source(&self) -> bool;
    fn docs_revision(&self) -> &'static str;

    /// Idle-aware next event. Default feeds keep the original blocking contract; the real
    /// Binance public WS source overrides this so the Reader can advance the refresh state
    /// machine without waiting for the next market frame.
    fn next_event_poll(&mut self, _idle: Duration) -> Result<Option<Option<NormalizedMarketEvent>>> {
        Ok(Some(self.next_event()?))
    }
    /// Independent snapshot fetch specification for active depth refresh (None: unsupported).
    fn snapshot_fetch_spec(&self) -> Option<market_adapter::SnapshotFetchSpec> { None }
    fn start_refresh_recording(&mut self, _capacity: usize) {}
    fn stop_refresh_recording(&mut self) {}
    fn drain_refresh_history(
        &mut self,
    ) -> (Vec<market_adapter::RefreshDeltaRecord>, bool, bool) {
        (Vec::new(), false, false)
    }
    fn bridge_last_update_id(&self) -> Option<u64> { None }
    fn note_refresh_visibility(&mut self, _available_ns: i64) {}
    /// True while the source is inside a bounded reconnect/backoff wait without a live
    /// session. The Reader pauses new actionable refresh attempts from that state (the
    /// in-flight candidate is already invalid) while still polling control/outbox work.
    fn is_reconnect_waiting(&self) -> bool { false }
}

impl ReaderFeed for BinanceWireAdapter {
    fn restart_book_stream(&mut self) -> Result<bool> {
        Ok(BinanceWireAdapter::restart_book_stream(self))
    }
    fn generation(&self) -> u64 { self.generation() }
    fn transport(&self) -> &'static str { self.transport() }
    fn transport_metrics(&self) -> Json { self.transport_metrics() }
    fn is_public_feed(&self) -> bool { self.is_public_feed() }
    fn is_public_ws_source(&self) -> bool { self.is_public_ws_source() }
    fn docs_revision(&self) -> &'static str { market_adapter::BINANCE_DOCS_REVISION }
    fn next_event_poll(&mut self, idle: Duration) -> Result<Option<Option<NormalizedMarketEvent>>> {
        BinanceWireAdapter::next_event_poll(self, idle)
    }
    fn snapshot_fetch_spec(&self) -> Option<market_adapter::SnapshotFetchSpec> {
        BinanceWireAdapter::snapshot_fetch_spec(self)
    }
    fn start_refresh_recording(&mut self, capacity: usize) {
        BinanceWireAdapter::start_refresh_recording(self, capacity)
    }
    fn stop_refresh_recording(&mut self) {
        BinanceWireAdapter::stop_refresh_recording(self)
    }
    fn drain_refresh_history(
        &mut self,
    ) -> (Vec<market_adapter::RefreshDeltaRecord>, bool, bool) {
        BinanceWireAdapter::drain_refresh_history(self)
    }
    fn bridge_last_update_id(&self) -> Option<u64> {
        self.refresh_authority_boundary()
    }
    fn note_refresh_visibility(&mut self, available_ns: i64) {
        BinanceWireAdapter::note_refresh_visibility(self, available_ns);
    }
    fn is_reconnect_waiting(&self) -> bool {
        BinanceWireAdapter::is_reconnect_waiting(self)
    }
}

impl ReaderFeed for crate::polymarket::feed::Feed {
    fn restart_book_stream(&mut self) -> Result<bool> {
        crate::polymarket::feed::Feed::restart_book_stream(self)
    }
    fn generation(&self) -> u64 { self.generation() }
    fn transport(&self) -> &'static str { self.transport() }
    fn transport_metrics(&self) -> Json { self.metrics() }
    fn is_public_feed(&self) -> bool { self.transport() == "polymarket-public-wss" }
    fn is_public_ws_source(&self) -> bool { false } // The WS supplies its own observed baseline.
    fn docs_revision(&self) -> &'static str { "polymarket-market/1" }
}

/// Honest qualification statement published with the capability announcement and report.
fn qualification_statement(config: &ReaderConfig, adapter: &dyn ReaderFeed) -> Json {
    let (status, endpoint) = if let Some(url) = &config.wire_public_ws {
        let local = url.contains("127.0.0.1") || url.contains("localhost");
        (
            if local {
                "CONTROLLED_WS_HTTP_FIXTURE"
            } else {
                "PUBLIC_WS_TLS_DIRECT_CONFIGURED"
            },
            if url=="OFFICIAL" {Json::str("official defaults; see transport_report.endpoints")}
            else {Json::str(url.clone())},
        )
    } else if let Some(addr) = &config.wire_public_addr {
        ("PUBLIC_TCP_PATH_EXERCISED", Json::str(addr.clone()))
    } else if let Some(addr) = &config.wire_loopback_addr {
        ("CONTROLLED_LOOPBACK_FIXTURE", Json::str(addr.clone()))
    } else {
        ("FIXTURE_DETERMINISTIC", Json::Null)
    };
    Json::object()
        .set("schema", Json::str("myrmeon-market-qualification/1"))
        .set("status", Json::str(status))
        .set("endpoint", endpoint)
        // No configuration in this candidate may claim live public qualification: the
        // public path is implemented and exercised, but a live qualification run is
        // separate evidence and fixtures never substitute for it.
        .set("live_public_qualified", Json::Bool(false))
        .set(
            "note",
            Json::str(
                "fixtures/loopback are deterministic tests; the public TCP connection/subscribe/reconnect path is implemented but is not claimed as live public-market qualification",
            ),
        )
        .set("public_feed_adapter", Json::Bool(adapter.is_public_feed()))
        .set("transport", Json::str(adapter.transport()))
        .set("docs_revision", Json::str(adapter.docs_revision()))
        .set(
            "note",
            Json::str(
                "controlled ws/http and tcp relay fixtures are deterministic tests; direct public transport is reported separately and never claims live public qualification from a fixture",
            ),
        )
}

fn feed_identity(config: &ReaderConfig) -> String {
    if config.custom_source.is_some() {return format!("custom:{}", config.instrument);}
    let protocol = config
        .wire_protocol
        .clone()
        .unwrap_or_else(|| "binance-spot".into());
    let kind = if let Some(url) = &config.wire_public_ws {
        if url.contains("127.0.0.1") || url.contains("localhost") {
            "ws-loopback-fixture"
        } else {
            "public-ws"
        }
    } else if config.wire_public_addr.is_some() {
        "public-tcp"
    } else if config.wire_loopback_addr.is_some() {
        "loopback"
    } else {
        "fixture"
    };
    format!("{protocol}:{kind}")
}

/// Immutable publication identity for one reader run.
struct ReaderScope {
    timeline: TimelineId,
    scope: ScopeId,
    venue: VenueId,
    instrument: InstrumentId,
}

impl ReaderScope {
    fn new(config: &ReaderConfig) -> Result<ReaderScope> {
        Ok(ReaderScope {
            timeline: TimelineId::new(config.timeline.clone())?,
            scope: ScopeId::new(format!("{}-{}", config.venue, config.instrument))?,
            venue: VenueId::new(config.venue.clone())?,
            instrument: InstrumentId::new(config.instrument.clone())?,
        })
    }
}

/// Apply one typed book event to the real paged COW ladder, publish the exact pinned
/// compact cut first and only then give the private Raw copy to the bounded writer.
#[allow(clippy::too_many_arguments)]
fn publish_book_event(
    config: &ReaderConfig,
    identity: &ReaderScope,
    book: &mut CowBook,
    outbox: &PublishOutbox,
    stats: &mut PublishStats,
    archive: &RawArchive,
    event: &NormalizedMarketEvent,
    bids: &[Level],
    asks: &[Level],
    is_snapshot: bool,
    last_cut_ref: &mut Option<ExactCutRef>,
    recovery: &mut Option<RecoveryPublication>,
) -> Result<()> {
    let pinned = if is_snapshot {
        book.apply_snapshot(bids, asks)?
    } else {
        book.apply_delta(bids, asks)?
    };
    let (pinned_bids, pinned_asks) = CowBook::cut_levels(&pinned, config.publish_depth);
    let cut = build_cut(
        config,
        &identity.scope,
        &identity.venue,
        &identity.instrument,
        &identity.timeline,
        pinned_bids,
        pinned_asks,
        book.last_trade_price(),
        event.source_generation,
        event.source_sequence,
        &event.native_occurrence_id,
        event.occurred_at_ns,
        event.received_at_ns,
        event.available_at_ns,
        &event.rules_version,
    )?;
    // Attach only to a valid cut of the incident's own generation. A typed
    // event or failed reconstruction cannot discharge this obligation.
    let witness = if recovery.as_ref().is_some_and(|r| r.generation == event.source_generation) {
        recovery.take().map(|mut r| {
            r.market_cuts = stats.cuts + 1;
            r
        })
    } else {
        None
    };
    publish(outbox, &cut, std::slice::from_ref(event), stats, witness)?;
    *last_cut_ref = Some(cut.cut_ref.clone());
    enqueue_raw(archive, &raw_event_record(event), stats);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resync_from_snapshot(
    config: &ReaderConfig,
    identity: &ReaderScope,
    adapter: &mut dyn ReaderFeed,
    snapshot_binding: &SourceBinding,
    book: &mut CowBook,
    outbox: &PublishOutbox,
    stats: &mut PublishStats,
    archive: &RawArchive,
    last_cut_ref: &mut Option<ExactCutRef>,
    recovery: &mut Option<RecoveryPublication>,
) -> Result<bool> {
    match adapter.snapshot(snapshot_binding) {
        Ok(snapshot_event) => {
            let (bids, asks) = match &snapshot_event.payload {
                MarketPayload::Book { is_snapshot: true, bids, asks, .. }
                    if snapshot_event.continuity.status == QualityStatus::Complete => (bids.clone(), asks.clone()),
                _ => {
                    return Err(EconError::Unsupported(
                        "controlled snapshot is not a book snapshot",
                    ))
                }
            };
            publish_book_event(
                config,
                identity,
                book,
                outbox,
                stats,
                archive,
                &snapshot_event,
                &bids,
                &asks,
                true,
                last_cut_ref,
                recovery,
            )?;
            // This snapshot is a real published event, even when the caller takes
            // the gap branch and continues before the ordinary loop footer.
            stats.last_event_source_sequence = snapshot_event.source_sequence;
            stats.last_event_available_at_ns = snapshot_event.available_at_ns;
            Ok(true)
        }
        Err(_) => Ok(false),
    }
}

fn book_rebuild_gap(event: &NormalizedMarketEvent, error: &EconError) -> Option<(NormalizedMarketEvent, &'static str)> {
    let EconError::InvalidInput(detail) = error else {
        return None;
    };
    let reason = match detail.as_str() {
        "cow delta without an applied snapshot" => "BOOK_WITHOUT_SOURCE_SNAPSHOT",
        "cow delta: per-side level cardinality limit exceeded" => "BOOK_LEVEL_LIMIT_RESNAPSHOT",
        "market cut is crossed" => "CROSSED_BOOK_RESNAPSHOT",
        _ => return None,
    };
    let mut gap = event.clone();
    let is_snapshot = matches!(event.payload, MarketPayload::Book { is_snapshot: true, .. });
    gap.payload = MarketPayload::Book { image: None, is_snapshot, bids: vec![], asks: vec![], update_id: None };
    gap.continuity = Continuity { status: QualityStatus::Gap, reason: reason.into() };
    Some((gap, reason))
}

/// Independent, non-blocking candidate-snapshot refresh for the real public WS BookDelta path.
///
/// This is not a second authoritative book: the Reader keeps publishing and applying the live
/// WebSocket book exactly as before. A candidate REST snapshot is fetched on a detached thread,
/// bridged against bounded raw deltas, and can only replace the authority after its sequence
/// boundary equals the current bridge boundary and its compact visible cut agrees with the
/// current authoritative cut.
// One thread per attempt, including HTTP, initial COW construction and all
// incremental catch-up batches. The candidate moves, never clones, across the
// channels. At most one batch is outstanding. Reader never joins a running job.
struct RefreshJob {
    rx: Receiver<std::result::Result<RefreshCandidate, RefreshWorkError>>,
    tx: Sender<RefreshCommand>,
    agent: ureq::Agent,
    handle: JoinHandle<()>,
}

enum RefreshCommand {
    Advance(RefreshCandidate, Vec<RefreshDeltaRecord>),
    Retire(Option<CowBook>, Vec<RefreshDeltaRecord>),
}

enum RefreshWorkError {
    Fetch(SnapshotFetchError),
    Bridge(String),
}

struct RefreshCandidate {
    book: CowBook,
    snapshot_update_id: u64,
    snapshot_depth: u32,
    snapshot_generation: u64,
    snapshot_digest: String,
    snapshot_received_ns: i64,
    last_update_id: u64,
    bridged: bool,
    buffered_deltas: usize,
}

impl RefreshCandidate {
    fn from_snapshot(protocol: WireProtocol, snapshot: SnapshotPayload) -> std::result::Result<Self, String> {
        let mut book = CowBook::for_wire_protocol(Some(protocol.as_str()));
        book.apply_snapshot(&snapshot.bids, &snapshot.asks)
            .map_err(|error| format!("candidate snapshot rejected: {error}"))?;
        Ok(Self {
            book, snapshot_update_id: snapshot.update_id, snapshot_depth: snapshot.snapshot_depth,
            snapshot_generation: snapshot.generation, snapshot_digest: snapshot.digest,
            snapshot_received_ns: snapshot.occurred_ns.unwrap_or(0), last_update_id: snapshot.update_id,
            bridged: false, buffered_deltas: 0,
        })
    }

    fn advance(&mut self, protocol: WireProtocol, records: Vec<RefreshDeltaRecord>) -> std::result::Result<(), String> {
        for record in records {
            if record.generation != self.snapshot_generation {
                return Err("candidate delta generation mismatch".into());
            }
            self.buffered_deltas += 1;
            // Use the same protocol classifier as the authoritative wire bridge.
            match market_adapter::depth_bridge_step(protocol, Some(self.last_update_id), !self.bridged,
                record.first_update_id, record.last_update_id, record.prev_update_id) {
                market_adapter::DepthBridgeStep::Duplicate => continue,
                market_adapter::DepthBridgeStep::Gap(reason) => return Err(format!("candidate {reason}")),
                market_adapter::DepthBridgeStep::Apply => {}
            }
            self.book.apply_delta(&record.bids, &record.asks)
                .map_err(|error| format!("candidate delta rejected: {error}"))?;
            self.last_update_id = record.last_update_id;
            self.bridged = true;
        }
        Ok(())
    }
}

fn refresh_worker(
    spec: SnapshotFetchSpec, protocol: WireProtocol, agent: ureq::Agent,
    tx: Sender<std::result::Result<RefreshCandidate, RefreshWorkError>>,
    rx: Receiver<RefreshCommand>,
) {
    let initial = spec.fetch_with_agent(&agent).map_err(RefreshWorkError::Fetch)
        .and_then(|snapshot| RefreshCandidate::from_snapshot(protocol, snapshot).map_err(RefreshWorkError::Bridge));
    let failed = initial.is_err();
    if tx.send(initial).is_err() || failed { return; }
    while let Ok(command) = rx.recv() {
        match command {
            RefreshCommand::Advance(mut candidate, records) => {
                let next = match candidate.advance(protocol, records) {
                    Ok(()) => Ok(candidate),
                    Err(reason) => Err(RefreshWorkError::Bridge(reason)),
                };
                let failed = next.is_err();
                if tx.send(next).is_err() || failed { return; }
            }
            // Drop the superseded large book off the Reader thread.
            RefreshCommand::Retire(book, records) => { drop(book); drop(records); return; }
        }
    }
}

#[derive(Default)]
struct RefreshStats {
    requests: u64,
    successes: u64,
    failures: u64,
    rejected: u64,
    history_peak: usize,
    last_error: Option<String>,
    last_snapshot_update_id: Option<u64>,
}

/// Explicit separation of the Reader depth-refresh timing classes (T15):
///
/// * **normal cadence** —a fixed interval between healthy low-depth refresh attempts.
///   A normal poll never enters (and cannot be delayed by) the exponential error backoff.
/// * **transient-error backoff** —bounded exponential growth from the normal cadence with
///   *reproducible* deterministic jitter (same attempt sequence => same delays; no entropy
///   or wall-clock input, so evidence is repeatable).
/// * **rate-limit floor** —the 429/418 Retry-After gate kept in its own field, so a
///   gap/abort/reconnect cannot lift a still-valid floor early.
/// * **reconnect/generation switch** —discards candidate work and clears only the
///   non-rate-limit state explicitly; every wait is an absolute deadline the Reader checks,
///   never a sleep, so STOP/maintenance work is never blocked by a retry.
#[derive(Debug)]
struct RefreshSchedule {
    cadence: Duration,
    max_backoff: Duration,
    next_normal_at: Option<Instant>,
    backoff: Duration,
    backoff_until: Option<Instant>,
    rate_limit_until: Option<Instant>,
    normal_polls: u64,
    transient_errors: u32,
    rate_limited: u64,
    aborts: u64,
}

impl RefreshSchedule {
    fn new(cadence: Duration, max_backoff: Duration) -> RefreshSchedule {
        let cadence = cadence.max(Duration::from_millis(1));
        RefreshSchedule {
            cadence,
            max_backoff: max_backoff.max(cadence),
            next_normal_at: None,
            backoff: Duration::ZERO,
            backoff_until: None,
            rate_limit_until: None,
            normal_polls: 0,
            transient_errors: 0,
            rate_limited: 0,
            aborts: 0,
        }
    }

    fn gate(&self) -> Option<Instant> {
        [self.next_normal_at, self.backoff_until, self.rate_limit_until]
            .into_iter()
            .flatten()
            .max()
    }

    fn blocked(&self, now: Instant) -> bool {
        self.gate().is_some_and(|until| now < until)
    }

    /// A normal fixed-cadence poll: allowed only outside the error/rate-limit gates. This is
    /// the only path that starts a healthy low-depth refresh, so a normal poll cannot enter
    /// an unconditional exponential backoff.
    fn begin_normal_poll(&mut self, now: Instant) -> bool {
        if self.blocked(now) {
            return false;
        }
        self.normal_polls = self.normal_polls.saturating_add(1);
        self.next_normal_at = Some(now + self.cadence);
        true
    }

    /// Transient transport error (not 429/418): bounded exponential backoff with bounded
    /// reproducible jitter. The first step is two normal-cadence intervals (preserving the
    /// established refresh timing contract); each further error doubles up to the ceiling.
    fn transient_error(&mut self, now: Instant) {
        self.transient_errors = self.transient_errors.saturating_add(1);
        let base = if self.backoff.is_zero() {
            self.cadence.saturating_mul(2)
        } else {
            self.backoff.saturating_mul(2)
        };
        self.backoff = base.min(self.max_backoff);
        let backoff_ms = u64::try_from(self.backoff.as_millis()).unwrap_or(u64::MAX);
        let jitter = deterministic_poll_jitter_ms(self.transient_errors, backoff_ms);
        self.backoff_until = Some(now + self.backoff + Duration::from_millis(jitter));
        self.next_normal_at = Some(now + self.cadence);
    }

    /// 429/418 rate-limit gate: a dedicated floor (Retry-After when present, else the bounded
    /// maximum). Deliberately separate from the transient backoff so abort/gap/reconnect
    /// cannot clear a still-valid floor.
    fn rate_limited(&mut self, now: Instant, retry_after: Option<Duration>) {
        self.rate_limited = self.rate_limited.saturating_add(1);
        let floor = retry_after.unwrap_or(self.max_backoff).max(self.cadence);
        let until = now + floor;
        self.rate_limit_until = Some(match self.rate_limit_until {
            Some(existing) => existing.max(until),
            None => until,
        });
    }

    /// Candidate discarded by a gap/invalidation: never lifts a still-valid rate-limit floor
    /// and never shortens an active transient backoff.
    fn abort(&mut self, now: Instant) {
        self.aborts = self.aborts.saturating_add(1);
        if !self.blocked(now) {
            self.next_normal_at = Some(now + self.cadence);
        }
    }

    /// Source generation switch/reconnect: clears only non-rate-limit state explicitly
    /// (a valid 429/418 floor survives).
    fn generation_switch(&mut self, now: Instant) {
        self.aborts = self.aborts.saturating_add(1);
        self.backoff = Duration::ZERO;
        self.backoff_until = None;
        self.transient_errors = 0;
        self.next_normal_at = Some(now + self.cadence);
    }

    /// A verified successful takeover: clears the transient error backoff and restarts the
    /// fixed cadence. An elapsed rate-limit floor is cleared; a still-valid one is preserved.
    fn success(&mut self, now: Instant) {
        self.backoff = Duration::ZERO;
        self.backoff_until = None;
        self.transient_errors = 0;
        if self.rate_limit_until.is_some_and(|until| now >= until) {
            self.rate_limit_until = None;
        }
        self.next_normal_at = Some(now + self.cadence);
    }

    fn report(&self, now: Instant) -> Json {
        let remaining = |at: Option<Instant>| {
            Json::int(
                at.map(|until| until.saturating_duration_since(now).as_millis().min(i64::MAX as u128) as i64)
                    .unwrap_or(0),
            )
        };
        Json::object()
            .set("cadence_ms", Json::int(self.cadence.as_millis().min(i64::MAX as u128) as i64))
            .set("max_backoff_ms", Json::int(self.max_backoff.as_millis().min(i64::MAX as u128) as i64))
            .set("normal_polls", Json::int(self.normal_polls.min(i64::MAX as u64) as i64))
            .set("transient_errors", Json::int(i64::from(self.transient_errors)))
            .set("rate_limited", Json::int(self.rate_limited.min(i64::MAX as u64) as i64))
            .set("aborts", Json::int(self.aborts.min(i64::MAX as u64) as i64))
            .set("transient_backoff_ms", Json::int(self.backoff.as_millis().min(i64::MAX as u128) as i64))
            .set("backoff_remaining_ms", remaining(self.backoff_until))
            .set("rate_limit_remaining_ms", remaining(self.rate_limit_until))
            .set("blocked_remaining_ms", remaining(self.gate()))
    }
}

/// Reproducible deterministic jitter in `[0, backoff/4]` (no entropy/wall clock): the same
/// attempt sequence always yields the same bounded delay, so timing evidence is repeatable.
fn deterministic_poll_jitter_ms(attempt: u32, backoff_ms: u64) -> u64 {
    let span = (backoff_ms / 4).max(1);
    let mut mixed = u64::from(attempt)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(0x2545_F491_4F6C_DD1D);
    mixed ^= mixed >> 33;
    mixed = mixed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    mixed ^= mixed >> 33;
    mixed % span
}

struct RefreshRuntime {
    enabled: bool,
    protocol: Option<WireProtocol>,
    publish_depth: u32,
    low_watermark_factor: u32,
    sustain: Duration,
    history_capacity: usize,
    timeout_ms: u64,
    spec: Option<SnapshotFetchSpec>,
    book_binding: Option<SourceBinding>,
    job: Option<RefreshJob>,
    // A canceled HTTP request may still be running. Do not start another attempt
    // until that thread has exited (the HTTP request has its own timeout).
    retired: Option<JoinHandle<()>>,
    candidate: Option<RefreshCandidate>,
    history: Vec<RefreshDeltaRecord>,
    history_total: usize,
    low_since: Option<Instant>,
    schedule: RefreshSchedule,
    stats: RefreshStats,
}

impl RefreshRuntime {
    fn new(config: &ReaderConfig, spec: Option<SnapshotFetchSpec>) -> RefreshRuntime {
        let protocol = WireProtocol::parse(config.wire_protocol.as_deref().unwrap_or("binance-spot")).ok();
        let enabled = config.active_refresh && spec.is_some() && protocol.is_some();
        RefreshRuntime {
            enabled,
            protocol,
            publish_depth: config.publish_depth,
            low_watermark_factor: config.refresh_low_watermark_factor,
            sustain: Duration::from_millis(config.refresh_sustain_ms),
            history_capacity: config.refresh_history,
            timeout_ms: config.refresh_timeout_ms,
            spec,
            book_binding: None,
            job: None,
            retired: None,
            candidate: None,
            history: Vec::new(),
            history_total: 0,
            low_since: None,
            schedule: RefreshSchedule::new(
                Duration::from_millis(config.refresh_cooldown_ms),
                Duration::from_millis(config.refresh_max_backoff_ms),
            ),
            stats: RefreshStats::default(),
        }
    }

    fn report(&self) -> Json {
        Json::object()
            .set("enabled", Json::Bool(self.enabled))
            .set("snapshot_depth", Json::int(self.spec.as_ref().map_or(0, |s| s.snapshot_depth as i64)))
            .set("low_watermark_factor", Json::int(self.low_watermark_factor as i64))
            .set("sustain_ms", Json::int(self.sustain.as_millis().min(i64::MAX as u128) as i64))
            .set("cooldown_ms", Json::int(self.schedule.cadence.as_millis().min(i64::MAX as u128) as i64))
            .set("max_backoff_ms", Json::int(self.schedule.max_backoff.as_millis().min(i64::MAX as u128) as i64))
            .set("health_poll", self.schedule.report(Instant::now()))
            .set("requests", Json::int(self.stats.requests as i64))
            .set("successes", Json::int(self.stats.successes as i64))
            .set("failures", Json::int(self.stats.failures as i64))
            .set("rejected", Json::int(self.stats.rejected as i64))
            .set("in_flight", Json::Bool(self.job.is_some()))
            .set("candidate_pending", Json::Bool(self.candidate.is_some()))
            .set("retired_worker_pending", Json::Bool(self.retired.as_ref().is_some_and(|handle| !handle.is_finished())))
            .set("history_records", Json::int(self.history.len() as i64))
            .set("history_peak", Json::int(self.stats.history_peak as i64))
            .set("last_snapshot_update_id", Json::int(self.stats.last_snapshot_update_id.map_or(-1, |id| id as i64)))
            .set(
                "last_error",
                match self.stats.last_error.as_ref() {
                    Some(error) => Json::str(error.clone()),
                    None => Json::Null,
                },
            )
    }

    fn retire_job(&mut self, book: Option<CowBook>) {
        if let Some(job) = self.job.take() {
            // Retire the old ladder and any buffered delta allocation on the worker.
            // If the worker has already ended, failed send drops its payload here.
            let _ = job.tx.send(RefreshCommand::Retire(book, std::mem::take(&mut self.history)));
            // Every attempt owns its own Agent. Shut down a blocked socket without
            // waiting for its response deadline or touching another request.
            job.agent.shutdown();
            // Disconnect both channels. No candidate from this attempt can be
            // accepted later. Keep the handle only to enforce single flight.
            self.retired = Some(job.handle);
        }
    }

    /// Drop any in-flight/candidate work and stop adapter retention. A reconnect/gap makes the
    /// candidate unusable; the normal documented recovery path owns the book afterwards.
    fn discard_candidate(&mut self, adapter: &mut dyn ReaderFeed) {
        if self.job.is_some() || self.candidate.is_some() {
            self.stats.rejected += 1;
        }
        let discard = self.candidate.take().map(|candidate| candidate.book);
        self.retire_job(discard);
        self.history.clear();
        self.history_total = 0;
        adapter.stop_refresh_recording();
        self.low_since = None;
    }

    /// Candidate invalidated by a gap/abort. Keeps any still-valid 429/418 rate-limit floor
    /// and an active transient backoff (abort must not shorten them).
    fn abort(&mut self, adapter: &mut dyn ReaderFeed, reason: Option<String>) {
        self.discard_candidate(adapter);
        if let Some(reason) = reason {
            self.stats.last_error = Some(reason);
        }
        self.schedule.abort(Instant::now());
    }

    /// Source generation switch/reconnect fact: the same discard path, but only the
    /// non-rate-limit timing state is cleared explicitly; a valid rate-limit floor survives.
    fn reconnect(&mut self, adapter: &mut dyn ReaderFeed, reason: Option<String>) {
        self.discard_candidate(adapter);
        if let Some(reason) = reason {
            self.stats.last_error = Some(reason);
        }
        self.schedule.generation_switch(Instant::now());
    }

    fn finish(&mut self, adapter: &mut dyn ReaderFeed) {
        let discard = self.candidate.take().map(|candidate| candidate.book);
        self.retire_job(discard);
        self.history.clear();
        self.history_total = 0;
        adapter.stop_refresh_recording();
    }

    fn drain_history(&mut self, adapter: &mut dyn ReaderFeed) {
        if !self.enabled {
            return;
        }
        let (records, overflow, invalidated) = adapter.drain_refresh_history();
        if overflow || invalidated {
            let reason = if overflow {
                "candidate delta history overflow"
            } else {
                "candidate invalidated by gap/reconnect"
            };
            self.abort(adapter, Some(reason.to_owned()));
            return;
        }
        for record in records {
            if record.generation != adapter.generation() {
                self.abort(adapter, Some("candidate delta generation mismatch".to_owned()));
                return;
            }
            self.history_total += 1;
            self.history.push(record);
        }
        self.stats.history_peak = self.stats.history_peak.max(self.history_total);
        if self.history_total > self.history_capacity {
            self.abort(adapter, Some("candidate delta history capacity exceeded".to_owned()));
        }
    }

    fn poll_job(&mut self, adapter: &mut dyn ReaderFeed) {
        if self.retired.as_ref().is_some_and(|handle| handle.is_finished()) {
            self.retired = None;
        }
        let Some(job) = self.job.as_ref() else { return };
        if self.candidate.is_some() { return; }
        match job.rx.try_recv() {
            Ok(Ok(candidate)) => {
                self.candidate = Some(candidate);
                if self.candidate.as_ref().is_some_and(|c| c.snapshot_generation != adapter.generation()) {
                    self.abort(adapter, Some("snapshot generation changed before completion".into()));
                }
            }
            Ok(Err(RefreshWorkError::Bridge(reason))) => self.abort(adapter, Some(reason)),
            Ok(Err(RefreshWorkError::Fetch(error))) => {
                let now = Instant::now();
                self.stats.failures += 1;
                match error.status {
                    Some(429) | Some(418) => {
                        // A rate-limit response is both a transient error (bounded exponential
                        // backoff with reproducible jitter) and a dedicated 429/418 Retry-After
                        // floor. The floor lives in its own field, so a later abort/gap/
                        // reconnect cannot lift it early while the error backoff can be reset
                        // by an explicit success/generation switch.
                        self.stats.last_error = Some(format!(
                            "snapshot rate limited (status {}): {}",
                            error.status.unwrap_or(0),
                            error.detail
                        ));
                        self.schedule.transient_error(now);
                        self.schedule
                            .rate_limited(now, error.retry_after_ms.map(Duration::from_millis));
                    }
                    _ => {
                        self.stats.last_error = Some(error.detail);
                        self.schedule.transient_error(now);
                    }
                }
                self.retire_job(None);
                adapter.stop_refresh_recording();
                self.history.clear();
                self.history_total = 0;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.stats.failures += 1;
                self.stats.last_error = Some("snapshot refresh thread ended without a result".into());
                self.schedule.transient_error(Instant::now());
                self.retire_job(None);
                adapter.stop_refresh_recording();
                self.history.clear();
                self.history_total = 0;
            }
        }
    }

    fn start(&mut self, adapter: &mut dyn ReaderFeed) {
        let Some(mut spec) = adapter.snapshot_fetch_spec().or_else(|| self.spec.clone()) else { return };
        let Some(protocol) = self.protocol else { return };
        spec.timeout_ms = self.timeout_ms;
        spec.generation = adapter.generation();
        self.stats.requests += 1;
        let agent = match spec.new_agent() {
            Ok(agent) => agent,
            Err(error) => {
                self.stats.failures += 1;
                self.stats.last_error = Some(error.detail);
                self.schedule.transient_error(Instant::now());
                return;
            }
        };
        adapter.start_refresh_recording(self.history_capacity);
        self.history.clear();
        self.history_total = 0;
        self.low_since = None;
        let (result_tx, result_rx) = channel();
        let (command_tx, command_rx) = channel();
        let worker_agent = agent.clone();
        match std::thread::Builder::new().name("reader-depth-refresh".into())
            .spawn(move || refresh_worker(spec, protocol, worker_agent, result_tx, command_rx)) {
            Ok(handle) => self.job = Some(RefreshJob { rx: result_rx, tx: command_tx, agent, handle }),
            Err(error) => {
                self.stats.failures += 1;
                self.stats.last_error = Some(format!("refresh worker spawn: {error}"));
                adapter.stop_refresh_recording();
                self.schedule.transient_error(Instant::now());
            }
        }
    }

    /// One bounded, non-blocking refresh step. Called after every processed event and on every
    /// idle poll; it never blocks on HTTP, never joins a thread and never waits for the
    /// candidate to catch up.
    fn observe(
        &mut self,
        adapter: &mut dyn ReaderFeed,
        book: &mut CowBook,
        config: &ReaderConfig,
        identity: &ReaderScope,
        outbox: &PublishOutbox,
        stats: &mut PublishStats,
        archive: &RawArchive,
    ) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        self.drain_history(adapter);
        self.poll_job(adapter);
        if self.candidate.is_some() {
            self.try_takeover(adapter, book, config, identity, outbox, stats, archive)?;
        }
        if self.job.is_some() || self.candidate.is_some() || self.retired.is_some() {
            return Ok(());
        }
        if !book.has_snapshot() {
            return Ok(());
        }
        let now = Instant::now();
        if self.schedule.blocked(now) {
            return Ok(());
        }
        let (bid_depth, ask_depth) = book.certified_depth();
        let confirmed = bid_depth.min(ask_depth);
        let watermark = self.publish_depth.saturating_mul(self.low_watermark_factor);
        if confirmed >= watermark {
            self.low_since = None;
            return Ok(());
        }
        let since = *self.low_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= self.sustain && self.schedule.begin_normal_poll(now) {
            self.start(adapter);
        }
        Ok(())
    }

    fn try_takeover(
        &mut self,
        adapter: &mut dyn ReaderFeed,
        book: &mut CowBook,
        config: &ReaderConfig,
        identity: &ReaderScope,
        outbox: &PublishOutbox,
        stats: &mut PublishStats,
        archive: &RawArchive,
    ) -> Result<()> {
        let Some(candidate) = self.candidate.take() else { return Ok(()) };
        let Some(protocol) = self.protocol else { return Ok(()) };
        // Newly arrived deltas belong to this candidate as well. Hand the whole
        // candidate (not the original REST snapshot) back for an incremental batch.
        if !self.history.is_empty() {
            let batch = std::mem::take(&mut self.history);
            let sent = self.job.as_ref().expect("candidate owns one refresh job").tx
                .send(RefreshCommand::Advance(candidate, batch));
            if sent.is_err() {
                self.abort(adapter, Some("candidate worker ended before catch-up".into()));
            }
            return Ok(());
        }
        let Some(authority_last) = adapter.bridge_last_update_id() else {
            self.candidate = Some(candidate);
            return Ok(());
        };
        if candidate.last_update_id != authority_last {
            // No new data: retain the built candidate, do not reconstruct it.
            // It can be ahead of the authority; an overlapping delta will be
            // applied on the worker when the live bridge progresses.
            self.candidate = Some(candidate);
            return Ok(());
        }
        let authority_cut = book.cut_levels_now(self.publish_depth);
        let candidate_cut = candidate.book.cut_levels_now(self.publish_depth);
        if !candidate_cut.0.starts_with(&authority_cut.0) || !candidate_cut.1.starts_with(&authority_cut.1) {
            self.candidate = Some(candidate);
            self.abort(adapter, Some("candidate snapshot differs from the authoritative visible book at the same sequence boundary".into()));
            return Ok(());
        }
        // Atomic takeover of depth only; retain the authoritative trade state.
        let previous_depth = book.certified_depth();
        let RefreshCandidate { book: mut candidate_book, snapshot_update_id, snapshot_depth,
            snapshot_generation, snapshot_digest, snapshot_received_ns, buffered_deltas, .. } = candidate;
        if let Some(price) = book.last_trade_price() { candidate_book.set_last_trade_price(price); }
        let old = std::mem::replace(book, candidate_book);
        self.retire_job(Some(old));
        adapter.stop_refresh_recording();
        self.history.clear();
        self.history_total = 0;
        self.stats.successes += 1;
        self.stats.last_snapshot_update_id = Some(snapshot_update_id);
        self.schedule.success(Instant::now());
        self.low_since = None;
        // Public WS available_at uses the local wall clock, not exchange event time.
        // Preserve local order even on equal wall-clock ticks; the adapter advances
        // the next event's availability past this maintenance boundary.
        let takeover_wall_at_ns = jsonutil::now_ns();
        let takeover_visible_at_ns = takeover_wall_at_ns.max(snapshot_received_ns)
            .max(stats.last_event_available_at_ns.saturating_add(1));
        adapter.note_refresh_visibility(takeover_visible_at_ns);
        let binding = self.book_binding.as_ref();
        let record = Json::object()
            .set("schema", Json::str("myrmeon-raw-depth-refresh/1"))
            .set("alias", Json::str(binding.map_or("", |binding| binding.alias.as_str()).to_string()))
            .set("venue", Json::str(binding.map_or("", |binding| binding.venue.as_str()).to_string()))
            .set("product", Json::str(binding.map_or("", |binding| binding.product.as_str()).to_string()))
            .set("instrument", Json::str(binding.map_or("", |binding| binding.instrument.as_str()).to_string()))
            .set("authorized_scope", Json::str(binding.map_or("", |binding| binding.authorized_scope.as_str()).to_string()))
            .set("provenance", Json::str(format!("{}:wire/1", protocol.as_str())))
            .set("schema_version", Json::str(binding.map_or("", |binding| binding.schema_version.as_str()).to_string()))
            .set("rules_version", Json::str(market_adapter::RULES_VERSION))
            .set("snapshot_update_id", Json::int(snapshot_update_id as i64))
            .set("snapshot_digest", Json::str(snapshot_digest))
            .set("snapshot_depth", Json::int(snapshot_depth as i64))
            .set("rest_snapshot_received_at_ns", Json::int(snapshot_received_ns))
            .set("snapshot_available_at_ns", Json::int(snapshot_received_ns))
            .set("takeover_visible_at_ns", Json::int(takeover_visible_at_ns))
            .set("takeover_wall_at_ns", Json::int(takeover_wall_at_ns))
            .set("generation", Json::int(snapshot_generation as i64))
            .set("authority_last_update_id", Json::int(authority_last as i64))
            .set("authority_source_sequence", Json::int(stats.last_event_source_sequence as i64))
            .set("authority_last_event_available_at_ns", Json::int(stats.last_event_available_at_ns))
            .set("buffered_deltas", Json::int(buffered_deltas as i64))
            .set("previous_bid_depth", Json::int(previous_depth.0 as i64))
            .set("previous_ask_depth", Json::int(previous_depth.1 as i64));
        // Pin in O(1) shared-page work and reserve the Raw sequence at the actual
        // takeover. The writer extracts the full ladder and encodes it in FIFO order.
        match archive.append_depth_refresh(record, book.pinned_version()) {
            Ok(_) => stats.raw_accepted += 1,
            Err(_) => stats.raw_write_errors += 1,
        }
        let _ = (config, identity, outbox);
        Ok(())
    }
}

fn run_wire(
    pair: Option<crate::polymarket::feed::PairInput>,
    config: &ReaderConfig,
    outbox: &PublishOutbox,
    archive: &RawArchive,
    stats: &mut PublishStats,
    capture: &mut capture::Capture,
    fault_context: &crate::faults::Context,
    faults: &Arc<crate::faults::Observer>,
) -> Result<()> {
    let managed_pair = pair.is_some();
    let cancellation=pair.as_ref().map(|p|p.cancel.clone());
    let identity = ReaderScope::new(config)?;
    let mut adapter: Box<dyn ReaderFeed> = if config.wire_protocol.as_deref() == Some("polymarket") {
        let mut feed = crate::polymarket::feed::Feed::new(config, archive)?;
        feed.pair = pair;
        Box::new(feed)
    } else {
        let mut transport = config.clone();
        if managed_pair { transport.max_reconnects = 0; }
        let mut binance = wire_adapter(&transport)?;
        binance.set_timeline(TimelineId::new(config.timeline.clone())?);
        binance.set_source_generation(config.source_generation);
        binance.archive_wire(archive);
        Box::new(binance)
    };
    let capability = adapter.capability().clone();
    let bindings = adapter.discover();
    let qualification = qualification_statement(config, adapter.as_ref());
    let feed = feed_identity(config);
        let extra = Json::object()
            .set("feed", Json::str(&feed))
            .set("protocol", Json::str(config.wire_protocol.as_deref().unwrap_or("binance-spot")))
            .set("capability", adapter.capability().to_json())
            .set(
                "declared_channels",
                Json::array(
                    adapter
                        .discover()
                        .into_iter()
                        .map(|binding| {
                            Json::object()
                                .set("alias", Json::str(binding.alias))
                                .set("channel", Json::str(binding.channel.as_str()))
                                .set(
                                    "required_depth",
                                    Json::int(binding.required_depth as i64),
                                )
                                .set(
                                    "authorized_scope",
                                    Json::str(binding.authorized_scope),
                                )
                        })
                        .collect(),
                ),
            );
    stats.qualification=Some(qualification.clone().set("feed_declaration", extra));
    // Declare exactly what this feed provides (channels/depth/schema/authorization and the
    // honest qualification status) before the first market fact.
    outbox
        .publish(protocol::reader_capability(
            &feed,
            &capability,
            &bindings,
            &qualification,
        ))
        .map_err(|error| EconError::InvalidInput(format!("reader capability publish: {error}")))?;
    let snapshot_binding = bindings
        .iter()
        .find(|binding| binding.channel == ChannelKind::BookSnapshot)
        .cloned()
        .ok_or(EconError::Unsupported(
            "wire adapter declares no book snapshot channel",
        ))?;
    // Declared depth is either provided or explicitly reported unsupported; a binding that
    // requires more than the adapter's declared published depth is never silently fed a
    // shallower ladder.
    let depth_unsupported: Vec<Json> = bindings
        .iter()
        .filter(|binding| binding.required_depth > capability.max_depth)
        .map(|binding| {
            Json::object()
                .set("alias", Json::str(binding.alias.clone()))
                .set("channel", Json::str(binding.channel.as_str()))
                .set("required_depth", Json::int(binding.required_depth as i64))
                .set("provided_depth", Json::int(capability.max_depth as i64))
        })
        .collect();
    let mode_name = if config.wire_public_ws.is_some() {
        "wire-public-ws"
    } else if config.wire_public_addr.is_some() {
        "wire-public-tcp"
    } else {
        "wire-controlled"
    };
    let ready = Json::object()
        .set("status", Json::str("READY"))
        .set("mode", Json::str(mode_name))
        .set("readiness_scope", Json::str("PROCESS"))
        .set("retry_policy", config.retry_policy())
        .set(
            "protocol",
            Json::str(config.wire_protocol.clone().unwrap_or_default()),
        )
        .set("feed", Json::str(feed.clone()))
        .set("capability", capability.to_json())
        .set("qualification", qualification.clone())
        .set("declared_depth", Json::int(config.publish_depth as i64))
        .set(
            "depth_unsupported",
            Json::array(depth_unsupported.clone()),
        )
        .set("pid", Json::int(std::process::id() as i64));
    let _ = jsonutil::save(&config.ready_file, &ready);
    let mut book = CowBook::for_wire_protocol(config.wire_protocol.as_deref());
    let mut dedup = OccurrenceDedup::new(4096);
    let mut last_cut_ref: Option<ExactCutRef> = None;
    let mut refresh = RefreshRuntime::new(config, adapter.snapshot_fetch_spec());
    refresh.book_binding = bindings
        .iter()
        .find(|binding| binding.channel == ChannelKind::BookDelta)
        .cloned();
    let initial_generation = adapter.generation();
    let mut last_generation = initial_generation;
    let mut rebuilding_book = false;
    let mut reconnect = None;
    let mut gap_generation = None;
    let refresh_poll = Duration::from_millis(config.refresh_poll_ms);
    while config.limit == 0 || (stats.events as usize) < config.limit {
        if cancellation.as_ref().is_some_and(|flag|flag.load(std::sync::atomic::Ordering::Acquire)){break;}
        let step = if refresh.enabled && adapter.is_public_ws_source() {
            adapter.next_event_poll(refresh_poll)
        } else {
            adapter.next_event().map(Some)
        }.inspect_err(|_| stats.bridge = Some(adapter.transport_metrics()))?;
        let event = match step {
            None => {
                // No raw market frame in this poll interval. A transport inside a bounded
                // reconnect wait has no live book, so no new actionable refresh attempt is
                // started from it (the candidate is already invalid); otherwise the refresh
                // scheduler still makes progress without another depth event.
                if !adapter.is_reconnect_waiting() {
                    refresh.observe(adapter.as_mut(), &mut book, config, &identity, outbox, stats, archive)?;
                }
                continue;
            }
            Some(None) => break,
            Some(Some(event)) => event,
        };
        stats.events += 1;
        *stats
            .channels
            .entry(event.kind.as_str().to_string())
            .or_insert(0) += 1;
        let generation = event.source_generation;
        // A source-generation bump is the reconnect fact (the initial connection is not a
        // reconnect); identity is never reused and no old book is published as current.
        if generation > last_generation {
            refresh.reconnect(adapter.as_mut(), Some("source generation advanced".to_owned()));
            book = CowBook::for_wire_protocol(config.wire_protocol.as_deref());
            last_cut_ref = None;
            let row = fault_context.observe("READER", "PUBLIC_FEED", "RECONNECTED",
                "SOURCE_GENERATION_ADVANCED").set("last_progress", Json::object()
                    .set("previous_generation", Json::int(last_generation as i64))
                    .set("source_generation", Json::int(generation as i64))
                    .set("market_cuts", Json::int(stats.cuts as i64)));
            reconnect = Some(RecoveryPublication {
                incident: row.str_field("event_id")?.to_owned(),
                generation,
                market_cuts: 0,
                context: fault_context.clone(),
                observer: Arc::clone(faults),
            });
            faults.queue(row);
            last_generation = generation;
            stats.reconnects = generation.saturating_sub(initial_generation);
            let record = Json::object()
                .set("schema", Json::str("myrmeon-raw-feed-reconnect/1"))
                .set("generation", Json::int(generation as i64))
                .set("reconnects", Json::int(stats.reconnects as i64));
            enqueue_raw(archive, &record, stats);
            // The real public WS source injects a fresh validated REST snapshot as the first
            // frame of every (re)connect: that event IS the documented snapshot-bridge, so an
            // external re-snapshot would duplicate it. Any other first event still triggers
            // the controlled re-snapshot below.
            let event_is_complete_book_snapshot = matches!(
                &event.payload,
                MarketPayload::Book {
                    is_snapshot: true,
                    ..
                }
            );
            let resynced = if event_is_complete_book_snapshot {
                true
            } else {
                resync_from_snapshot(
                    config,
                    &identity,
                    adapter.as_mut(),
                    &snapshot_binding,
                    &mut book,
                    outbox,
                    stats,
                    archive,
                    &mut last_cut_ref,
                    &mut reconnect,
                )?
            };
            if !resynced {
                stats.note_gap(&event, "GENERATION_SNAPSHOT_UNAVAILABLE");
            }
        }
        if event.continuity.status == QualityStatus::Gap
            || event.continuity.status != QualityStatus::Complete && matches!(event.payload, MarketPayload::Book { .. }) {
            refresh.abort(adapter.as_mut(), Some("market delivery gap".to_owned()));
            if gap_generation != Some(generation) {
                gap_generation = Some(generation);
                faults.queue(fault_context.observe("READER", "PUBLIC_FEED", "INTERRUPTED",
                    "MARKET_DELIVERY_GAP").set("last_progress", Json::object()
                        .set("source_generation", Json::int(generation as i64))
                        .set("market_cuts", Json::int(stats.cuts as i64))));
            }
            // A bridge gap is published as an explicitly marked typed frame (quality fact,
            // never fabricated levels), archived, and repaired by a controlled re-snapshot
            // when this generation has not been resynced yet.
            stats.note_gap(&event, "DELIVERY_GAP");
            capture.event(&event, stats.gaps, stats.reconnects);
            stats.last_event_source_sequence = stats.last_event_source_sequence.max(event.source_sequence);
            stats.last_event_available_at_ns = stats.last_event_available_at_ns.max(event.available_at_ns);
            enqueue_raw(archive, &raw_event_record(&event), stats);
            publish_typed(
                outbox,
                std::slice::from_ref(&event),
                last_cut_ref.as_ref(),
                stats,
            )?;
            if matches!(event.payload, MarketPayload::Book { .. }) {
                book = CowBook::for_wire_protocol(config.wire_protocol.as_deref());
                last_cut_ref = None;
                rebuilding_book = true;
            }
            if managed_pair {
                // Both outcomes share one socket. Retire this generation after
                // publishing the gap even if subsequent deltas keep arriving.
                return Err(EconError::Unsupported("managed outcome requires a new snapshot"));
            }
            if event.continuity.reason.starts_with("NEX_") && adapter.is_public_feed() {
                // Re-subscribe through the bounded reconnect path after publishing the gap.
                // If exhausted, deltas stay blocked until a verified full snapshot arrives.
                adapter.restart_book_stream()?;
            } else if adapter.is_public_ws_source() {
                if resync_from_snapshot(
                    config,
                    &identity,
                    adapter.as_mut(),
                    &snapshot_binding,
                    &mut book,
                    outbox,
                    stats,
                    archive,
                    &mut last_cut_ref,
                    &mut reconnect,
                )? { rebuilding_book = false; }
            }
            continue;
        }
        capture.event(&event, stats.gaps, stats.reconnects);
        match &event.payload {
            MarketPayload::Book {
                is_snapshot,
                bids,
                asks,
                ..
            } => {
                if rebuilding_book && !*is_snapshot {
                    enqueue_raw(archive, &raw_event_record(&event), stats);
                    continue;
                }
                let result = publish_book_event(
                    config,
                    &identity,
                    &mut book,
                    outbox,
                    stats,
                    archive,
                    &event,
                    bids,
                    asks,
                    *is_snapshot,
                    &mut last_cut_ref,
                    &mut reconnect,
                );
                if let Err(error) = result {
                    let Some((gap, reason)) = book_rebuild_gap(&event, &error) else {
                        return Err(error);
                    };
                    // Publish the quality fact without the previous exact cut. The only
                    // replacement is a newly observed snapshot from the public connection.
                    refresh.abort(adapter.as_mut(), Some("book rebuild quality gap".to_owned()));
                    stats.note_gap(&gap, reason);
                    gap_generation = Some(generation);
                    faults.queue(fault_context.observe("READER", "PUBLIC_FEED", "INTERRUPTED", reason)
                        .set("last_progress", Json::object()
                            .set("source_generation", Json::int(generation as i64))
                            .set("source_sequence", Json::int(event.source_sequence as i64))
                            .set("market_cuts", Json::int(stats.cuts as i64))));
                    enqueue_raw(archive, &raw_event_record(&gap), stats);
                    publish_typed(outbox, std::slice::from_ref(&gap), None, stats)?;
                    if !adapter.restart_book_stream()? {
                        return Err(error);
                    }
                    book = CowBook::for_wire_protocol(config.wire_protocol.as_deref());
                    last_cut_ref = None;
                    rebuilding_book = true;
                } else if *is_snapshot {
                    rebuilding_book = false;
                }
            }
            MarketPayload::Trade { price, .. } | MarketPayload::AggregateTrade { price, .. } => {
                enqueue_raw(archive, &raw_event_record(&event), stats);
                // Same occurrence is never published (or counted) twice, even if a
                // reconnect replays it under a new source generation.
                if dedup.observe(&event) {
                    book.set_last_trade_price(*price);
                    publish_typed(
                        outbox,
                        std::slice::from_ref(&event),
                        last_cut_ref.as_ref(),
                        stats,
                    )?;
                }
            }
            // A second view of the same executions only updates its own typed subscribers.
            MarketPayload::IndividualTrade { .. }
            | MarketPayload::Quote { .. }
            | MarketPayload::PerpMark { .. }
            | MarketPayload::PerpIndex { .. }
            | MarketPayload::PerpFunding { .. }
            | MarketPayload::PerpOpenInterest { .. }
            | MarketPayload::Observation { .. }
            | MarketPayload::Custom(_)
            | MarketPayload::Empty => {
                enqueue_raw(archive, &raw_event_record(&event), stats);
                if dedup.observe(&event) {
                    publish_typed(
                        outbox,
                        std::slice::from_ref(&event),
                        last_cut_ref.as_ref(),
                        stats,
                    )?;
                }
            }
        }
        // Advance the bounded, non-blocking candidate refresh after every processed event.
        stats.last_event_source_sequence = stats.last_event_source_sequence.max(event.source_sequence);
        stats.last_event_available_at_ns = stats.last_event_available_at_ns.max(event.available_at_ns);
        refresh.observe(adapter.as_mut(), &mut book, config, &identity, outbox, stats, archive)?;
        if config.interval_ms > 0 {
            std::thread::sleep(Duration::from_millis(config.interval_ms));
        }
    }
    refresh.finish(adapter.as_mut());
    stats.refresh = Some(refresh.report());
    let (certified_bid_depth, certified_ask_depth) = book.certified_depth();
    stats.snapshot_depth = config.snapshot_depth;
    stats.certified_bid_depth = certified_bid_depth;
    stats.certified_ask_depth = certified_ask_depth;
    stats.low_watermark_depth = config
        .publish_depth
        .saturating_mul(config.refresh_low_watermark_factor);
    stats.bridge = Some(adapter.transport_metrics());
    stats.duplicate_occurrences = dedup.suppressed;
    Ok(())
}
/// Managed feeds restart the entire read-only subscription. One owner spends
/// the budget, including when either member of a mirrored pair terminates.
pub(crate) struct ManagedAttempts {
    left: Option<u64>,
}

impl ManagedAttempts {
    pub(crate) fn new(max_reconnects: u32) -> Self {
        Self { left: (max_reconnects != u32::MAX).then(|| u64::from(max_reconnects) + 1) }
    }

    pub(crate) fn available(&self) -> bool { self.left != Some(0) }

    pub(crate) fn begin(&mut self) -> bool {
        if !self.available() { return false; }
        if let Some(left) = &mut self.left { *left -= 1; }
        true
    }
}

pub(crate) const RESTART_ATTEMPT: &str = "MYRMEON_READER_RESTART_ATTEMPT";

fn restart_generation(initial: u64, attempt: u32) -> Result<u64> {
    initial.checked_add(u64::from(attempt) << 32)
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or(EconError::Overflow("Reader source generation"))
}

pub fn run(config_path: &Path) -> Result<()> {
    let mut config = ReaderConfig::load(config_path)?;
    if let Ok(value) = std::env::var(RESTART_ATTEMPT) {
        let attempt = value.parse().map_err(|_| EconError::Unsupported("invalid Reader restart attempt"))?;
        config.source_generation = restart_generation(config.source_generation, attempt)?;
    }
    run_config(config, None)
}

pub(crate) fn run_config(config: ReaderConfig, pair: Option<crate::polymarket::feed::PairInput>) -> Result<()> {
    let archive_only = config.capture_duration_ms.is_some() || custom::archive_only(config.custom_source.as_ref())?;
    std::fs::create_dir_all(&config.raw_dir)
        .map_err(|e| EconError::InvalidInput(format!("raw dir: {e}")))?;
    // A network source (controlled loopback or real public feed) is always the wire path;
    // only a file-backed dataset needs fixture-shape detection.
    let mode = if config.custom_source.is_some() {
        custom::binding(&config)?;
        "custom".to_string()
    } else if config.wire_public_ws.is_some()
        || config.wire_public_addr.is_some()
        || config.wire_loopback_addr.is_some()
    {
        "wire".to_string()
    } else {
        detect_feed_mode(&config.dataset, &config.feed_mode)?.to_string()
    };
    // Raw uses an independent writer. The archive report publishes the effective
    // outstanding limits alongside the historical configured queue value.
    let archive_name = format!("raw-market-{}.jsonl.zst", crate::market_adapter::new_raw_session());
    let archive = RawArchive::spawn(
        config.raw_dir.join(&archive_name),
        config.raw_queue.max(1),
    )?;
    let mut capture = capture::Capture::start(&config.raw_dir, &archive_name,
        &config.venue, &config.instrument, &mode, &feed_identity(&config),
        (mode != "legacy").then(|| archive.read_boundary()));
    // A single writer owns the socket. A saturated connection stops this Reader and
    // records the accepted-but-unwritten suffix and first rejected publication.
    // The ingress thread never waits for the consumer to drain the queue.
    let outbox = if archive_only {
        PublishOutbox::archive_only()
    } else {
        let boot = boot_namespace(&config.boot_file)
            .map_err(|e| EconError::InvalidInput(format!("boot: {e}")))?;
        let mut stream = TcpStream::connect(&config.service_addr)
            .map_err(|e| EconError::InvalidInput(format!("reader connect: {e}")))?;
        set_timeouts(&stream, 60_000, 60_000)
            .map_err(|e| EconError::InvalidInput(format!("reader socket: {e}")))?;
        handshake_client(&mut stream, PeerRole::Reader, &config.token, &boot, "reader")
            .map_err(|e| EconError::InvalidInput(format!("reader handshake: {e}")))?;
        PublishOutbox::spawn(stream)
    };
    // Keep the sink owner alive through publication drain: a writer must never
    // join the fault-log sink merely because ingress has already stopped.
    let observation_scope = format!("{}-{}", config.venue, config.instrument);
    let fault_context = crate::faults::Context::beside(&config.ready_file, None,
        Some(&observation_scope), None);
    let publication_faults = (mode != "legacy").then(||
        Arc::new(crate::faults::Observer::spawn(fault_context.clone())));
    let mut stats = PublishStats::new();
    let execution: Result<()> = (|| {
        if mode == "custom" {
            custom::run(&config, &outbox, &archive, &mut stats, &mut capture)
        } else if mode == "legacy" {
            let rows = load_rows(&config.dataset)?;
            if rows.is_empty() {
                return Err(EconError::InvalidInput("reader dataset is empty".into()));
            }
            run_legacy(&config, &rows, &outbox, &archive, &mut stats, &mut capture)
        } else {
            run_wire(pair, &config, &outbox, &archive, &mut stats, &mut capture,
                &fault_context, publication_faults.as_ref().expect("wire fault observer"))
        }
    })();
    capture.finalizing();
    let publish_outcome = outbox.finish();
    // The writer has completed all marked frames. Flush observations only now,
    // at finalization (not on the ingress or normal publication path).
    drop(publication_faults);
    if !publish_outcome.complete() {
        let scope = format!("{}-{}", config.venue, config.instrument);
        let faults = crate::faults::Context::beside(&config.ready_file, None, Some(&scope), None);
        faults.persist(&faults.observe("READER", "SERVICE_PUBLICATION", "INTERRUPTED", "PUBLICATION_NOT_COMPLETED")
            .set("last_progress", Json::object().set("frames_written", Json::int(publish_outcome.written as i64))
                .set("frames_undelivered", Json::int(publish_outcome.undelivered_count as i64))));
    }
    let report_mode = if mode == "custom" {
        if archive_only { "custom-archive-only" } else { "custom" }
    } else if archive_only {
        "wire-public-ws-archive-only"
    } else if mode == "legacy" {
        "legacy-historical-fixture"
    } else if config.wire_public_ws.is_some() {
        "wire-public-ws"
    } else if config.wire_public_addr.is_some() {
        "wire-public-tcp"
    } else {
        "wire-controlled"
    };
    let qualification = if mode == "legacy" {
        Json::object()
            .set("schema", Json::str("myrmeon-market-qualification/1"))
            .set("status", Json::str("FIXTURE_DETERMINISTIC"))
            .set("live_public_qualified", Json::Bool(false))
            .set(
                "note",
                Json::str("legacy fixture rows are a deterministic test/historical driver"),
            )
    } else {
        stats.qualification.clone().unwrap_or(Json::Null)
    };
    let report = stats
        .to_json(report_mode, config.publish_depth, &config.venue, &config.instrument)
        .set(
            "source_generation",
            Json::int(config.source_generation as i64),
        )
        .set("raw_queue", Json::int(config.raw_queue as i64))
        .set("raw_fifo", Json::str("bounded"))
        .set("declared_max_depth", Json::int(config.publish_depth as i64))
        .set("qualification", qualification)
        .set(
            "public_feed_endpoint",
            match &config.wire_public_addr {
                Some(addr) => Json::str(addr.clone()),
                None => Json::Null,
            },
        )
        .set(
            "public_ws_endpoint",
            match &config.wire_public_ws {
                Some(url) => Json::str(url.clone()),
                None => Json::Null,
            },
        )
        .set(
            "public_rest_base",
            match &config.wire_rest_base {
                Some(base) => Json::str(base.clone()),
                None => Json::Null,
            },
        )
        .set(
            "live_public_qualified",
            Json::Bool(false),
        )
        .set("publish_metric", Json::str(if archive_only { "not_requested" } else { "enqueue_non_blocking" }))
        .set("publish", if archive_only { Json::Null } else { publish_outcome.to_json() });
    let _ = jsonutil::save(&config.raw_dir.join("reader-report.json"), &report);
    // Drain the Raw FIFO, close the real sink handle and verify the actual file readback.
    // Completeness is never claimed from enqueue counters alone.
    let archive_report = archive.finish();
    let raw_json = archive_report.to_json().set("file", Json::str(&archive_name));
    let publish_ok = publish_outcome.complete();
    let raw_ok = archive_report.complete();
    let execution_ok = execution.is_ok();
    let retry_exhausted = stats.bridge.as_ref()
        .is_some_and(|bridge| bridge.bool_field("retry_exhausted") == Ok(true));
    let data_ready = raw_ok && archive_report.readback.as_ref()
        .is_some_and(|readback| readback.qualifying_events > 0);
    if let Some(readback) = &archive_report.readback {
        stats.channels.clone_from(&readback.market_channels);
        stats.events = stats.channels.values().sum();
    }
    let publication_quality = if archive_only {
        "NOT_REQUESTED"
    } else if publish_ok {
        "COMPLETE"
    } else {
        "UNDELIVERED"
    };
    let dataset_quality = if mode == "custom" && !execution_ok {
        "INCOMPLETE_CUSTOM_STREAM"
    } else if !raw_ok {
        archive_report.integrity.as_str()
    } else if retry_exhausted {
        "RETRY_EXHAUSTED"
    } else if !execution_ok {
        "READER_FAILED"
    } else if stats.gaps > 0 {
        "SOURCE_GAPS"
    } else if !data_ready {
        "NO_MARKET_EVENTS"
    } else {
        "COMPLETE"
    };
    let status = if publish_ok && dataset_quality == "COMPLETE" {
        "READY"
    } else if !execution_ok {
        "FAILED"
    } else {
        "DEGRADED"
    };
    let quality = Json::object()
        .set("schema", Json::str("myrmeon-market-data-quality/1"))
        .set("execution_ok", Json::Bool(execution_ok))
        .set("data_ready", Json::Bool(data_ready))
        .set("dataset_quality", Json::str(dataset_quality))
        .set("venue", Json::str(config.venue.clone()))
        .set("instrument", Json::str(config.instrument.clone()))
        .set("feed", Json::str(feed_identity(&config)))
        .set("source_generation", Json::int(config.source_generation as i64))
        .set("raw", raw_json.clone())
        .set("publish", if archive_only { Json::Null } else { publish_outcome.to_json() })
        .set(
            "raw_integrity",
            Json::str(archive_report.integrity.clone()),
        )
        .set(
            "publication_quality",
            Json::str(publication_quality),
        )
        .set("source_gaps", Json::int(stats.gaps as i64))
        .set(
            "duplicate_occurrences_suppressed",
            Json::int(stats.duplicate_occurrences as i64),
        )
        .set(
            "limitation",
            match (archive_report.integrity.as_str(), publish_ok) {
                ("COMPLETE", true) => Json::str(
                    "raw copy verified by file readback for this session; dataset is a recorded market segment, not a complete history claim",
                ),
                (_, false) => Json::str(
                    "publication was interrupted: the accepted-but-unwritten range and first rejected publication are recorded and must be replayed/refetched",
                ),
                _ => Json::str(
                    "raw copy could not be proven complete: exact unwritten/readback gaps are recorded; affected intervals must be treated as missing in dataset/MCP/backtest consumers",
                ),
            },
        )
        .set("status", Json::str(status));
    let _ = jsonutil::save(&config.raw_dir.join("raw-quality.json"), &quality);
    let raw_rejected = archive_report.rejected_range.as_ref().map_or(0, |range| range.count);
    let final_report = report
        .set("events", Json::int(stats.events as i64))
        .set("channels", Json::Object(stats.channels.iter()
            .map(|(k, v)| (k.clone(), Json::int(*v as i64))).collect()))
        .set("retry_policy", config.retry_policy())
        .set("execution_ok", Json::Bool(execution_ok))
        .set("data_ready", Json::Bool(data_ready))
        .set("raw_rejected_total", Json::int(raw_rejected as i64))
        .set("raw_written", Json::int(archive_report.written as i64))
        .set(
            "raw_enqueued_total",
            Json::int(archive_report.enqueued as i64),
        )
        .set(
            "raw_failed_total",
            Json::int(archive_report.failed as i64),
        )
        .set(
            "raw_residual_total",
            Json::int(archive_report.residual as i64),
        )
        .set(
            "raw_write_errors_total",
            Json::int(archive_report.write_errors as i64),
        )
        .set(
            "raw_dropped_total",
            Json::int((archive_report.failed + archive_report.residual + raw_rejected) as i64),
        )
        .set("raw_integrity", Json::str(archive_report.integrity.clone()))
        .set("raw_archive", raw_json)
        .set("dataset_quality", Json::str(dataset_quality))
        .set(
            "publication_quality",
            Json::str(publication_quality),
        )
        .set(
            "status",
            Json::str(status),
        );
    let _ = jsonutil::save(&config.raw_dir.join("reader-report.json"), &final_report);
    let capture_error = execution.as_ref().err().map(ToString::to_string)
        .or_else(|| (!publish_ok).then(|| "Reader publication incomplete".to_string()))
        .or_else(|| (!raw_ok).then(|| format!("Raw archive integrity {}", archive_report.integrity)));
    capture.quality(execution_ok, dataset_quality);
    capture.finish(&archive_report, stats.gaps, stats.reconnects, capture_error);
    if let Err(error) = execution {
        return Err(error);
    }
    if !publish_ok {
        return Err(EconError::InvalidInput(format!(
            "reader publication incomplete: enqueued={} written={} undelivered={} first_undelivered={:?} last_undelivered={:?} error={}",
            publish_outcome.enqueued,
            publish_outcome.written,
            publish_outcome.undelivered_count,
            publish_outcome.first_undelivered,
            publish_outcome.last_undelivered,
            publish_outcome
                .error
                .clone()
                .unwrap_or_else(|| "writer stopped".into())
        )));
    }
    if !archive_report.complete() {
        return Err(EconError::InvalidInput(format!(
            "raw archive integrity {}: {}",
            archive_report.integrity,
            archive_report
                .errors
                .first()
                .cloned()
                .unwrap_or_else(|| "unwritten ranges recorded in raw-quality.json".into())
        )));
    }
    Ok(())
}

/// Test/evidence helper: build a reader cut directly from a real COW book snapshot.
/// Keeps the COW wiring testable without a live service socket.
pub fn legacy_row_cut_for_test(
    config: &ReaderConfig,
    book: &mut CowBook,
    bids: &[Level],
    asks: &[Level],
    last_price: Option<Price>,
    sequence: u64,
) -> Result<MarketCut> {
    let timeline = TimelineId::new(config.timeline.clone())?;
    let scope = ScopeId::new(format!("{}-{}", config.venue, config.instrument))?;
    let venue = VenueId::new(config.venue.clone())?;
    let instrument = InstrumentId::new(config.instrument.clone())?;
    let pinned = book.apply_snapshot(bids, asks)?;
    if let Some(price) = last_price {
        book.set_last_trade_price(price);
    }
    let (pinned_bids, pinned_asks) = CowBook::cut_levels(&pinned, config.publish_depth);
    let now = jsonutil::now_ns();
    build_cut(
        config,
        &scope,
        &venue,
        &instrument,
        &timeline,
        pinned_bids,
        pinned_asks,
        book.last_trade_price(),
        config.source_generation,
        sequence,
        &format!("fixture-test:{sequence}"),
        Some(now),
        now,
        now,
        "rules/1",
    )
}

/// Convenience for tests: a reader config with controlled defaults (no file I/O).
pub fn test_config(dataset: &Path, venue: &str, instrument: &str) -> ReaderConfig {
    ReaderConfig {
        custom_source: None,
        service_addr: "127.0.0.1:1".into(),
        capture_duration_ms: None,
        token: "test".into(),
        boot_file: PathBuf::new(),
        dataset: dataset.to_path_buf(),
        interval_ms: 0,
        loop_forever: false,
        limit: 0,
        raw_dir: std::env::temp_dir(),
        ready_file: std::env::temp_dir().join("reader-ready.json"),
        venue: venue.into(),
        instrument: instrument.into(),
        timeline: "mc-timeline".into(),
        schedule_digest: Digest::of(b"mc-test"),
        source_generation: 1,
        start_sequence: 1,
        feed_mode: "auto".into(),
        wire_protocol: None,
        polymarket_market: None,
        wire_loopback_addr: None,
        wire_public_addr: None,
        wire_public_ws: None,
        wire_rest_base: None,
        wire_subscribe: None,
        max_reconnects: 3,
        retry_origin: "FINITE_DEFAULT",
        publish_depth: 5,
        snapshot_depth: 0,
        active_refresh: false,
        refresh_low_watermark_factor: 2,
        refresh_sustain_ms: 1_000,
        refresh_cooldown_ms: 30_000,
        refresh_max_backoff_ms: 120_000,
        refresh_poll_ms: 100,
        refresh_history: 4_096,
        refresh_timeout_ms: 5_000,
        raw_queue: 64,
        cut_deadline_ns: 5_000_000_000,
        authorized_scope: "data:controlled:read".into(),
    }
}

/// Build typed events from a published cut through the frozen core helper.
pub fn cut_to_events(cut: &MarketCut, bindings: &[SourceBinding]) -> Result<Vec<NormalizedMarketEvent>> {
    myrmeon_core::strategy::cut_events(cut, bindings)
}

/// Compatibility helper for the legacy `Qty` import surface used by historical drivers.
pub fn level(price: &str, qty: &str) -> Result<Level> {
    Ok(Level {
        price: Price::parse(price)?,
        qty: Qty::parse(qty)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase6_policy_and_managed_attempts() {
        let settings = |url: &str| Json::object()
            .set("service_addr", Json::str("127.0.0.1:1"))
            .set("boot_file", Json::str("unused")).set("token", Json::str("fixture"))
            .set("interval_ms", Json::int(0)).set("raw_dir", Json::str("unused"))
            .set("ready_file", Json::str("unused")).set("timeline", Json::str("fixture"))
            .set("instrument", Json::str("test")).set("venue", Json::str("polymarket"))
            .set("wire_protocol", Json::str("polymarket")).set("wire_public_ws", Json::str(url));
        for url in ["OFFICIAL", crate::polymarket::feed::PUBLIC_WS, "ws://127.0.0.1:1"] {
            let config = ReaderConfig::from_settings(settings(url)).unwrap();
            assert_eq!(config.max_reconnects, if url.starts_with("ws:") { 3 } else { u32::MAX });
            let timed = ReaderConfig::from_settings(settings(url).set("capture_duration_ms", Json::int(1))).unwrap();
            assert_eq!(timed.max_reconnects, 3);
            for n in [0, 1, 3] {
                let config = ReaderConfig::from_settings(settings(url).set("max_reconnects", Json::int(n))).unwrap();
                assert_eq!(config.retry_origin, "EXPLICIT");
                let mut attempts = ManagedAttempts::new(config.max_reconnects);
                let mut count = 0;
                while attempts.begin() { count += 1; }
                assert_eq!(count, n + 1);
            }
        }
    }

    #[test]
    fn phase6_raw_recovery_and_empty_coverage() {
        let snapshot = r#"{"lastUpdateId":100,"bids":[["100","2"]],"asks":[["101","1"]]}"#;
        let delta = r#"{"e":"depthUpdate","E":1700000000200,"s":"BTCUSDT","U":101,"u":105,"b":[["100","1"]],"a":[]}"#;
        let trade = r#"{"e":"aggTrade","E":1700000000100,"s":"BTCUSDT","a":42,"p":"100.25","q":"0.5","T":1700000000100,"m":false}"#;
        for (frames, limit, expected) in [
            (vec![snapshot, delta, trade], 3, "SOURCE_GAPS"),
            (vec![snapshot], 1, "COMPLETE"),
            (vec![snapshot], 0, "RETRY_EXHAUSTED"),
            (vec![], 0, "RETRY_EXHAUSTED"),
        ] {
            let dir = std::env::temp_dir().join(market_adapter::new_raw_session());
            let mut config = test_config(Path::new(""), "binance-spot", "BTCUSDT");
            config.raw_dir = dir.clone();
            config.ready_file = dir.join("ready.json");
            config.wire_protocol = Some("binance-spot".into());
            config.capture_duration_ms = Some(1_000); // direct fixture sink without Service IPC
            config.max_reconnects = u32::from(limit == 3);
            config.limit = limit;
            let (addr, server) = market_adapter::spawn_loopback_feed(
                frames.iter().map(|s| s.to_string()).collect(), (limit == 3).then_some(1)).unwrap();
            config.wire_loopback_addr = Some(addr);
            run_config(config, None).unwrap();
            server.join().unwrap();
            let report = jsonutil::load(&dir.join("reader-report.json")).unwrap();
            let manifest = std::fs::read_dir(&dir).unwrap().map(|r| r.unwrap().path())
                .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("capture-")).unwrap();
            let capture = jsonutil::load(&manifest).unwrap();
            assert_eq!(report.str_field("dataset_quality").unwrap(), expected);
            assert_eq!(report.bool_field("data_ready").unwrap(), !frames.is_empty());
            assert_eq!(report.get("channels"), capture.get("channels"));
            assert_eq!(report.get("events"), capture.get("events"));
            if limit == 3 {
                assert_eq!(capture.get("channels").unwrap().int_field("BOOK_SNAPSHOT").unwrap(), 2);
                assert_eq!(capture.int_field("events").unwrap(), 4);
                assert_eq!(capture.int_field("source_gaps").unwrap(), 1);
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn phase6_polymarket_disconnect_boundaries() {
        for retries in [0, 1, 3] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            let dir = std::env::temp_dir().join(market_adapter::new_raw_session());
            let market = Json::object()
                .set("id", Json::str("109"))
                .set("conditionId", Json::str(format!("0x{:064x}", 512)))
                .set("version", Json::str("v2"))
                .set("outcomes", Json::str(r#"["Yes","No"]"#))
                .set("positionIds", Json::array(vec![Json::str("512"), Json::str("513")]));
            let asset = crate::polymarket::market_outcomes(&market).unwrap().remove(0);
            let mut config = test_config(Path::new(""), "polymarket", asset.instrument.as_str());
            config.raw_dir = dir.clone();
            config.ready_file = dir.join("ready.json");
            config.wire_protocol = Some("polymarket".into());
            config.polymarket_market = Some(market);
            config.wire_public_ws = Some(format!("ws://{addr}"));
            config.capture_duration_ms = Some(60_000);
            config.max_reconnects = retries;
            assert!(run_config(config, None).is_err());
            let report = jsonutil::load(&dir.join("reader-report.json")).unwrap();
            assert_eq!(report.str_field("dataset_quality").unwrap(), "RETRY_EXHAUSTED");
            assert_eq!(report.int_field("bridge_gaps").unwrap(), i64::from(retries));
            assert_eq!(report.get("bridge").unwrap().int_field("connection_attempts").unwrap(), i64::from(retries) + 1);
            assert!(!report.bool_field("data_ready").unwrap());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn phase6_zero_event_normal_stop() {
        let dir = std::env::temp_dir().join(market_adapter::new_raw_session());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("empty.jsonl");
        std::fs::write(&path, "").unwrap();
        let mut config = test_config(&path, "binance-spot", "BTCUSDT");
        config.raw_dir = dir.clone();
        config.ready_file = dir.join("ready.json");
        config.feed_mode = "wire".into();
        config.capture_duration_ms = Some(1000);
        run_config(config, None).unwrap();
        let report = jsonutil::load(&dir.join("reader-report.json")).unwrap();
        assert!(report.bool_field("execution_ok").unwrap());
        assert!(!report.bool_field("data_ready").unwrap());
        assert_eq!(report.str_field("dataset_quality").unwrap(), "NO_MARKET_EVENTS");
        assert_eq!(report.str_field("status").unwrap(), "DEGRADED");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn publication_witness_fixture() -> (PathBuf, crate::faults::Context, Arc<crate::faults::Observer>) {
        let dir = std::env::temp_dir().join(format!("myrmeon-reader-witness-{}-{}", std::process::id(), getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let context = crate::faults::Context::beside(&dir.join("ready.json"), None, Some("witness"), None);
        let observer = Arc::new(crate::faults::Observer::spawn(context.clone()));
        (dir, context, observer)
    }

    #[test]
    fn recovery_witness_written_without_another_market_event() {
        let (dir, context, observer) = publication_witness_fixture();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        set_timeouts(&peer, 5_000, 5_000).unwrap();
        let outbox = PublishOutbox::spawn(stream);
        let incident = context.observe("READER", "PUBLIC_FEED", "RECONNECTED", "SOURCE_GENERATION_ADVANCED");
        let id = incident.str_field("event_id").unwrap().to_owned();
        observer.queue(incident);
        outbox.publish(Json::object().set("type", Json::str("MARKET_EVENT"))).unwrap();
        outbox.publish_with_recovery(Json::object().set("type", Json::str("MARKET_CUT")), Some(RecoveryPublication {
            incident: id.clone(), generation: 7, market_cuts: 3,
            context: context.clone(), observer: Arc::clone(&observer),
        })).unwrap();
        // No additional publication or market event follows. The finalization
        // owner remains alive through drain, then flushes the observation sink.
        assert!(outbox.finish().complete());
        drop(observer);
        assert_eq!(myrmeon_platform::ipc::read_frame(&mut peer).unwrap().str_field("type").unwrap(), "MARKET_EVENT");
        assert_eq!(myrmeon_platform::ipc::read_frame(&mut peer).unwrap().str_field("type").unwrap(), "MARKET_CUT");
        let contents = std::fs::read_to_string(context.path()).unwrap();
        let rows: Vec<Json> = contents.lines().filter(|line| !line.is_empty()).map(|line| Json::parse(line).unwrap()).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].str_field("event_id").unwrap(), id);
        assert_eq!(rows[1].str_field("phase").unwrap(), "PROGRESS_CONFIRMED");
        assert_eq!(rows[1].get("evidence").unwrap().str_field("incident_id").unwrap(), id);
        let progress = rows[1].get("last_progress").unwrap();
        assert_eq!(progress.int_field("source_generation").unwrap(), 7);
        assert_eq!(progress.int_field("reader_publication_sequence").unwrap(), 2);
        assert_eq!(progress.int_field("market_cuts").unwrap(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_frame_rejected_before_enqueue() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        let outbox = PublishOutbox::spawn(stream);
        assert!(outbox.publish(Json::str("x".repeat(myrmeon_platform::ipc::MAX_FRAME_BYTES))).is_err());
        let outcome = outbox.finish();
        assert!(outcome.failed);
        assert_eq!(outcome.first_not_enqueued, Some(1));
        assert_eq!(outcome.written, 0);
        assert_eq!(outcome.first_undelivered, None);
    }

    #[test]
    fn recovery_witness_not_confirmed_on_failed_frame_write() {
        let (dir, context, observer) = publication_witness_fixture();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        // Force a socket write failure after enqueue. Oversized frames are
        // rejected synchronously and cannot test the asynchronous witness.
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let outbox = PublishOutbox::spawn(stream);
        outbox.publish_with_recovery(Json::str("valid-sized frame"), Some(RecoveryPublication {
            incident: "failed-write".into(), generation: 2, market_cuts: 1,
            context: context.clone(), observer: Arc::clone(&observer),
        })).unwrap();
        let outcome = outbox.finish();
        drop(observer);
        assert!(outcome.failed);
        assert_eq!(outcome.written, 0);
        assert_eq!(outcome.first_undelivered, Some(1));
        assert!(!context.path().exists(), "failed publication cannot produce a recovery witness");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn levels(price_bid: &str, price_ask: &str) -> (Vec<Level>, Vec<Level>) {
        (
            vec![level(price_bid, "2").unwrap()],
            vec![level(price_ask, "3").unwrap()],
        )
    }

    fn refresh_test_snapshot(update_id: u64) -> SnapshotPayload {
        let (bids, asks) = levels("100", "101");
        SnapshotPayload { update_id, bids, asks, occurred_ns: Some(1), snapshot_depth: 100,
            generation: 1, digest: "fixture".into() }
    }

    fn refresh_test_delta(u: u64, last: u64, prev: Option<u64>, qty: u64) -> RefreshDeltaRecord {
        RefreshDeltaRecord { first_update_id: u, last_update_id: last, prev_update_id: prev,
            bids: vec![Level { price: Price::parse("100").unwrap(), qty: Qty::from_raw(qty) }],
            asks: vec![], occurred_ns: None, generation: 1 }
    }

    #[test]
    fn refresh_candidate_catches_up_incrementally_across_ahead_snapshot() {
        let protocol = WireProtocol::BinanceSpot;
        let mut candidate = RefreshCandidate::from_snapshot(protocol, refresh_test_snapshot(110)).unwrap();
        candidate.advance(protocol, vec![refresh_test_delta(101, 105, None, 1)]).unwrap();
        assert_eq!((candidate.last_update_id, candidate.book.version()), (110, 1));
        candidate.advance(protocol, vec![refresh_test_delta(106, 115, None, 2)]).unwrap();
        assert_eq!((candidate.last_update_id, candidate.book.version()), (115, 2));
        candidate.advance(protocol, vec![refresh_test_delta(114, 120, None, 3)]).unwrap();
        assert_eq!((candidate.last_update_id, candidate.book.version()), (120, 3));
        assert_eq!(candidate.book.cut_levels_now(1).0[0].qty.raw(), 3);
        assert_eq!(candidate.buffered_deltas, 3);
    }

    #[test]
    fn refresh_candidate_usdm_equal_snapshot_overlap_and_pu() {
        let protocol = WireProtocol::BinanceUsdMPerp;
        let mut candidate = RefreshCandidate::from_snapshot(protocol, refresh_test_snapshot(100)).unwrap();
        candidate.advance(protocol, vec![refresh_test_delta(90, 100, Some(80), 1)]).unwrap();
        assert!(candidate.bridged);
        assert_eq!((candidate.last_update_id, candidate.book.version()), (100, 2));
        candidate.advance(protocol, vec![refresh_test_delta(105, 110, Some(100), 2)]).unwrap();
        assert_eq!((candidate.last_update_id, candidate.book.version()), (110, 3));
        assert!(candidate.advance(protocol, vec![refresh_test_delta(111, 115, Some(109), 3)]).is_err());
        assert_eq!(candidate.last_update_id, 110);
    }

    #[test]
    fn publishing_depth_defaults_only_for_absence() {
        let base = Json::parse(r#"{"service_addr":"127.0.0.1:1","token":"fixture","boot_file":"unused","interval_ms":0,"raw_dir":".","ready_file":"unused","venue":"binance-spot","instrument":"BTCUSDT","timeline":"depth-test"}"#).unwrap();
        let path = std::env::temp_dir().join(format!("myrmeon-depth-{}.json", getrandom::u64().unwrap()));
        for (field, expected) in [
            (None, Some(5)), (Some(Json::int(1)), Some(1)), (Some(Json::str("1")), None),
            (Some(Json::Null), None), (Some(Json::int(0)), None), (Some(Json::int(-1)), None),
            (Some(Json::int(i64::from(u32::MAX)+2)), None),
            (Some(Json::int(myrmeon_core::event::MAX_CUT_DEPTH as i64+1)), None),
        ] {
            let doc = field.map(|v| base.clone().set("publish_depth", v)).unwrap_or(base.clone());
            jsonutil::save(&path, &doc).unwrap();
            assert_eq!(ReaderConfig::load(&path).ok().map(|cfg| cfg.publish_depth), expected);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn snapshot_depth_is_protocol_defaulted_and_strictly_validated() {
        let base = r#"{"service_addr":"127.0.0.1:1","token":"fixture","boot_file":"unused","interval_ms":0,"raw_dir":".","ready_file":"unused","venue":"binance-spot","instrument":"BTCUSDT","timeline":"depth-test","feed_mode":"wire","wire_protocol":"binance-spot","wire_public_ws":"OFFICIAL"}"#;
        let path = std::env::temp_dir().join(format!("myrmeon-snapshot-depth-{}.json", getrandom::u64().unwrap()));
        let load = |doc: &str| {
            jsonutil::save(&path, &Json::parse(doc).unwrap()).unwrap();
            ReaderConfig::load(&path).ok().map(|cfg| cfg.snapshot_depth)
        };
        // Documented protocol defaults.
        assert_eq!(load(base), Some(5000));
        assert_eq!(load(&base.replace("binance-spot", "binance-usdm-perp")), Some(1000));
        // Explicit documented Spot values (the full-depth engineering target included).
        assert_eq!(load(&format!("{base}").replace("\"feed_mode\"", "\"snapshot_depth\":5000,\"feed_mode\"")), Some(5000));
        assert_eq!(load(&format!("{base}").replace("\"feed_mode\"", "\"snapshot_depth\":100,\"feed_mode\"")), Some(100));
        // Non-listed or out-of-protocol values are rejected, not clamped.
        assert_eq!(load(&format!("{base}").replace("\"feed_mode\"", "\"snapshot_depth\":1001,\"feed_mode\"")), None);
        assert_eq!(load(&base.replace("binance-spot", "binance-usdm-perp").replace("\"feed_mode\"", "\"snapshot_depth\":5000,\"feed_mode\"")), None);
        assert_eq!(load(&base.replace("binance-spot", "binance-usdm-perp").replace("\"feed_mode\"", "\"snapshot_depth\":4,\"feed_mode\"")), None);
        // Non-public-WS feed modes have no snapshot-depth request.
        assert_eq!(load(&base.replace(",\"wire_public_ws\":\"OFFICIAL\"", "")), Some(0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_rows_publish_pinned_cow_cuts() {
        let (bids, asks) = levels("100", "101");
        let mut config = test_config(Path::new("unused"), "sim", "BTCUSDT");
        config.publish_depth = 1;
        let mut book = CowBook::default();
        let cut = legacy_row_cut_for_test(
            &config,
            &mut book,
            &bids,
            &asks,
            Some(Price::parse("100.5").unwrap()),
            1,
        )
        .unwrap();
        cut.validate().unwrap();
        assert_eq!(cut.bids.len(), 1);
        assert_eq!(cut.bids[0].price, Price::parse("100").unwrap());
        assert_eq!(cut.asks[0].price, Price::parse("101").unwrap());
        assert_eq!(cut.last_price, Some(Price::parse("100.5").unwrap()));
        assert_eq!(book.version(), 1);
        // Second pinned cut sees the exact new book version, not a cloned row.
        let cut2 = legacy_row_cut_for_test(
            &config,
            &mut book,
            &bids,
            &asks,
            None,
            2,
        )
        .unwrap();
        assert_eq!(cut2.cut_ref.apply_sequence, 2);
        assert_eq!(book.version(), 2);
    }

    #[test]
    fn crossed_and_overflowed_books_emit_gap_without_levels() {
        let instrument = InstrumentId::new(&format!("pm.{}", Digest::of(b"observed claim").hex())).unwrap();
        let (_, bindings) = myrmeon_core::wire_capabilities::prediction_market_feed(
            &instrument, "data:public:polymarket", 1,
        ).unwrap();
        let binding = bindings.into_iter().find(|row| row.channel == ChannelKind::BookDelta).unwrap();
        let (bids, asks) = levels("0.51", "0.50");
        let event = NormalizedMarketEvent {
            schema_version: binding.schema_version.clone(),
            binding,
            kind: ChannelKind::BookDelta,
            native_occurrence_id: "observed-update".into(),
            source_sequence: 27,
            source_generation: 3,
            occurred_at_ns: Some(4),
            received_at_ns: 5,
            available_at_ns: 5,
            logical_time: LogicalTime::new(TimelineId::new("test").unwrap(), 4),
            provenance: "polymarket-market:observed".into(),
            rules_version: "retained-rules".into(),
            continuity: Continuity::complete(),
            payload: MarketPayload::Book { image: None, is_snapshot: false, bids, asks, update_id: Some(27) },
        };
        for (error, reason) in [
            ("market cut is crossed", "CROSSED_BOOK_RESNAPSHOT"),
            ("cow delta: per-side level cardinality limit exceeded", "BOOK_LEVEL_LIMIT_RESNAPSHOT"),
        ] {
            let (gap, observed_reason) = book_rebuild_gap(&event, &EconError::InvalidInput(error.into())).unwrap();
            assert_eq!(observed_reason, reason);
            assert_eq!(gap.source_generation, event.source_generation);
            assert_eq!(gap.source_sequence, event.source_sequence);
            assert_eq!(gap.native_occurrence_id, event.native_occurrence_id);
            assert_eq!(gap.continuity.status, QualityStatus::Gap);
            assert_eq!(gap.continuity.reason, reason);
            assert!(matches!(&gap.payload, MarketPayload::Book { bids, asks, .. } if bids.is_empty() && asks.is_empty()));
            gap.validate().unwrap();
        }
        assert!(book_rebuild_gap(&event, &EconError::InvalidInput("reader publish failed".into())).is_none());
        assert_eq!(event.continuity.status, QualityStatus::Complete);
    }

    #[test]
    fn detect_feed_mode_identifies_legacy_rows() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("reader-mode-test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("mode.jsonl");
        std::fs::write(&path, "{\"bids\":[],\"asks\":[],\"last_price\":\"1\"}\n").unwrap();
        assert_eq!(detect_feed_mode(&path, "auto").unwrap(), "legacy");
        std::fs::write(&path, "{\"e\":\"aggTrade\",\"p\":\"1\",\"q\":\"1\",\"T\":1}\n").unwrap();
        assert_eq!(detect_feed_mode(&path, "auto").unwrap(), "wire");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn health_poll_normal_cadence_is_fixed_and_never_enters_error_backoff() {
        let base = Instant::now();
        let cadence = Duration::from_millis(100);
        let mut schedule = RefreshSchedule::new(cadence, Duration::from_secs(5));
        for step in 0..20u32 {
            let now = base + cadence * step;
            assert!(schedule.begin_normal_poll(now), "normal poll step {step}");
            // Within the fixed cadence another normal poll is gated: a healthy rotation is
            // paced by the cadence, not by any exponential error state.
            assert!(!schedule.begin_normal_poll(now + Duration::from_millis(1)));
            schedule.success(now);
            assert_eq!(schedule.backoff, Duration::ZERO, "normal poll step {step}");
            assert_eq!(schedule.backoff_until, None, "normal poll step {step}");
            assert_eq!(schedule.transient_errors, 0, "normal poll step {step}");
        }
        assert_eq!(schedule.normal_polls, 20);
        assert_eq!(schedule.rate_limited, 0);
        assert_eq!(schedule.aborts, 0);
    }

    #[test]
    fn health_poll_transient_error_backoff_is_bounded_exponential_with_reproducible_jitter() {
        let base = Instant::now();
        let cadence = Duration::from_millis(100);
        let ceiling = Duration::from_millis(1_500);
        let mut schedule = RefreshSchedule::new(cadence, ceiling);
        for attempt in 1..=6u32 {
            let now = base + Duration::from_millis(u64::from(attempt) * 10_000);
            schedule.transient_error(now);
            let expected = cadence
                .saturating_mul(2u32.saturating_pow(attempt))
                .min(ceiling);
            assert_eq!(schedule.backoff, expected, "bounded exponential at attempt {attempt}");
            let total = schedule.backoff_until.unwrap().saturating_duration_since(now);
            assert!(total >= expected, "attempt {attempt}: {total:?} < {expected:?}");
            assert!(
                total <= expected + expected / 4 + Duration::from_millis(1),
                "attempt {attempt}: jitter must stay bounded, {total:?}"
            );
        }
        // The ceiling is really bounded (no unbounded retry growth).
        schedule.transient_error(base + Duration::from_secs(60));
        assert_eq!(schedule.backoff, ceiling);
        // Reproducible: the same attempt sequence from a fresh schedule yields identical gates.
        let mut first = RefreshSchedule::new(cadence, ceiling);
        let mut second = RefreshSchedule::new(cadence, ceiling);
        for attempt in 1..=6u32 {
            let now = base + Duration::from_millis(u64::from(attempt) * 10_000);
            first.transient_error(now);
            second.transient_error(now);
        }
        assert_eq!(first.backoff_until, second.backoff_until);
        assert_eq!(first.transient_errors, second.transient_errors);
    }

    #[test]
    fn health_poll_rate_limit_floor_is_separate_and_survives_abort_and_generation_switch() {
        let base = Instant::now();
        let mut schedule = RefreshSchedule::new(Duration::from_millis(100), Duration::from_secs(2));
        // A 429/418 response is both a transient error (bounded exponential backoff) and a
        // dedicated Retry-After floor; the two gates are tracked separately.
        schedule.transient_error(base);
        schedule.rate_limited(base, Some(Duration::from_secs(5)));
        assert_eq!(schedule.transient_errors, 1);
        let floor = schedule.rate_limit_until.expect("rate-limit floor");
        assert!(floor >= base + Duration::from_secs(5));
        assert!(!schedule.begin_normal_poll(base + Duration::from_millis(500)));
        // Gap/abort must not lift a still-valid rate-limit floor.
        schedule.abort(base + Duration::from_millis(500));
        assert_eq!(schedule.rate_limit_until, Some(floor), "abort cannot lift the 429/418 floor");
        assert!(!schedule.begin_normal_poll(base + Duration::from_millis(1_000)));
        // A reconnect/generation switch clears non-rate-limit state but keeps the floor.
        schedule.generation_switch(base + Duration::from_millis(1_000));
        assert_eq!(schedule.backoff, Duration::ZERO, "generation switch clears transient backoff");
        assert_eq!(schedule.rate_limit_until, Some(floor), "generation switch keeps the floor");
        assert!(!schedule.begin_normal_poll(base + Duration::from_millis(4_999)));
        // Success after the floor elapsed clears it explicitly.
        schedule.success(base + Duration::from_secs(5));
        assert_eq!(schedule.rate_limit_until, None);
        assert!(schedule.begin_normal_poll(base + Duration::from_secs(5) + Duration::from_millis(200)));
        assert_eq!(schedule.rate_limited, 1);
    }

    #[test]
    fn health_poll_abort_preserves_active_transient_backoff_and_success_clears_it() {
        let base = Instant::now();
        let mut schedule = RefreshSchedule::new(Duration::from_millis(100), Duration::from_secs(2));
        schedule.transient_error(base);
        assert!(schedule.blocked(base));
        schedule.abort(base + Duration::from_millis(1));
        assert!(schedule.blocked(base + Duration::from_millis(1)), "abort cannot shorten the backoff");
        assert_eq!(schedule.transient_errors, 1);
        schedule.success(base + Duration::from_millis(2));
        assert_eq!(schedule.backoff, Duration::ZERO);
        assert_eq!(schedule.backoff_until, None);
        assert_eq!(schedule.transient_errors, 0);
    }

    #[test]
    fn health_poll_jitter_is_bounded_and_reproducible() {
        for attempt in 1..=64u32 {
            for backoff_ms in [100u64, 1_000, 30_000] {
                let first = deterministic_poll_jitter_ms(attempt, backoff_ms);
                assert_eq!(first, deterministic_poll_jitter_ms(attempt, backoff_ms));
                assert!(first < (backoff_ms / 4).max(1), "jitter {first} for {backoff_ms}ms");
            }
        }
        // The delay is not a constant: the attempt number changes the reproducible jitter.
        let distinct: std::collections::BTreeSet<u64> =
            (1..=16u32).map(|attempt| deterministic_poll_jitter_ms(attempt, 10_000)).collect();
        assert!(distinct.len() > 1);
    }

    #[test]
    fn health_poll_schedule_waits_are_deadline_checks_not_sleeps() {
        // The retry/backoff path never sleeps on the Reader thread: every wait is a deadline
        // the loop compares against, so STOP/maintenance work cannot be blocked by a retry.
        let base = Instant::now();
        let mut schedule = RefreshSchedule::new(Duration::from_millis(100), Duration::from_secs(2));
        schedule.transient_error(base);
        let start = Instant::now();
        let mut blocked = 0u64;
        for step in 0..100_000u32 {
            if schedule.blocked(base + Duration::from_millis(u64::from(step) % 500)) {
                blocked += 1;
            }
        }
        assert!(blocked > 0);
        assert!(start.elapsed() < Duration::from_secs(2), "schedule checks must not sleep");
    }

    #[test]
    fn health_poll_report_exposes_separated_timers() {
        let base = Instant::now();
        let mut schedule = RefreshSchedule::new(Duration::from_millis(250), Duration::from_secs(30));
        schedule.begin_normal_poll(base);
        schedule.success(base);
        schedule.rate_limited(base, Some(Duration::from_secs(2)));
        let report = schedule.report(base);
        assert_eq!(report.int_field("cadence_ms").unwrap(), 250);
        assert_eq!(report.int_field("max_backoff_ms").unwrap(), 30_000);
        assert_eq!(report.int_field("normal_polls").unwrap(), 1);
        assert_eq!(report.int_field("transient_errors").unwrap(), 0);
        assert_eq!(report.int_field("rate_limited").unwrap(), 1);
        assert!(report.int_field("rate_limit_remaining_ms").unwrap() >= 1_900);
        assert_eq!(report.int_field("transient_backoff_ms").unwrap(), 0);
    }
}

#[test]
fn sampled_ingress_distinguishes_source_skew_and_local_backlog() {
    let stats = PublishLive { observe: true, ..Default::default() };
    assert!(stats.sample_due());
    stats.observe_times(150, 100, Some(90));
    stats.observe_times(90, 100, Some(101));
    assert_eq!(stats.ingress_age_peak_ns.load(Ordering::Relaxed), 50);
    assert_eq!(stats.source_skew_peak_ns.load(Ordering::Relaxed), 10);
    assert_eq!(stats.clock_exceptions.load(Ordering::Relaxed), 2);
    stats.enqueued.store(1023,Ordering::Relaxed);
    assert!(!stats.sample_due());
    stats.enqueued.store(1024,Ordering::Relaxed);
    assert!(stats.sample_due());
}
