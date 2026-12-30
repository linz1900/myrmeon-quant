//! Historical market adapter + deterministic PIT replay driver (supplement MC/1, MC-04).
//!
//! A historical adapter converts recorded/synthetic history into
//! [`NormalizedMarketEvent`] values with real point-in-time identity
//! (`occurred_at_ns` / `received_at_ns` / `available_at_ns` / logical time). The adapter
//! never exposes a value before its declared availability and never fabricates a channel
//! or a missing field: unavailable product-specific payloads are simply absent.
//!
//! The [`ReplayDriver`] merges one or more declared sources by `available_at_ns` under
//! the frozen `myrmeon-replay-order/1` total order, advances a `VirtualClock` to the exact
//! visibility time and hands exactly one visible event per step to the caller. It
//! contains no indicator, strategy or financial implementation: the caller installs the
//! SAME `CalculationPlan`/`ComponentPlanEngine`/`EconomicCore` used by Paper/Live.
//!
//! Module ownership note: this file is declared from `backtest.rs` through
//! `#[path = "historical_adapter.rs"]` until the lead promotes it in `lib.rs`.

use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ExactCutRef, Level, MarketCut};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{Digest, InstrumentId, Product, ScopeId, VenueId};
use myrmeon_core::json::Json;
use myrmeon_core::market::{
    AdapterCapability, ChannelKind, Continuity, HistoricalMarketAdapter, MarketPayload,
    NormalizedMarketEvent, QualityStatus, SourceBinding,
};
use myrmeon_core::replay::{Phase, ReplayScheduler, ScheduledEvent};
use myrmeon_core::time::{LogicalTime, TimelineId, VirtualClock};
use crate::market_adapter::SymbolRules;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Fixed replay phase for market-state publication.
// These are original local observations, with no earlier simulated venue tape.
const MARKET_PHASE: Phase = Phase::Observation;
pub(crate) const DEFAULT_CUT_DEADLINE_NS: i64 = 5_000_000_000;
/// Bound on the explicitly reported cadence gaps per source (counts stay exact).
pub const MAX_REPORTED_GAPS: usize = 256;

// ---------------------------------------------------------------------------
// Data quality propagation (directive section 10 / section 20)
//
// A replay/backtest result must record what the recorded input actually was. Nothing here
// filters, interpolates, pads or deletes recorded rows: every discovered defect is listed
// as an explicit issue and the result is marked INCOMPLETE instead of complete. Accepting
// an incomplete input is a separate, explicit decision recorded on the result (the
// `data_quality` block of the backtest/replay report and its acceptance policy).
// ---------------------------------------------------------------------------

/// One cadence gap: two consecutive visible events of the same source are further apart
/// than the declared recording interval. `gap_ns` is the missing span, i.e. the excess
/// over one declared interval, never a fabricated event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataGap {
    pub after_sequence: u64,
    pub before_sequence: u64,
    pub after_available_at_ns: i64,
    pub before_available_at_ns: i64,
    pub delta_ns: i64,
    pub gap_ns: i64,
}

impl DataGap {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("after_sequence", Json::int(self.after_sequence as i64))
            .set("before_sequence", Json::int(self.before_sequence as i64))
            .set("after_available_at_ns", Json::int(self.after_available_at_ns))
            .set("before_available_at_ns", Json::int(self.before_available_at_ns))
            .set("delta_ns", Json::int(self.delta_ns))
            .set("gap_ns", Json::int(self.gap_ns))
    }
}

#[derive(Debug, Clone)]
struct RetainedDepthLadder {
    seed: [Option<i64>; 2],
    bids: Vec<Level>,
    asks: Vec<Level>,
}

impl RetainedDepthLadder {
    fn to_json(&self) -> Json {
        let bound = |price: Option<i64>| price.map_or(Json::Null, |raw| Json::str(Price::from_raw(raw).to_canonical()));
        Json::object().set("schema", Json::str("myrmeon-binance-cow-state/1"))
            .set("seed_bid_bound", bound(self.seed[0])).set("seed_ask_bound", bound(self.seed[1]))
            .set("all_bids", levels_to_json(&self.bids)).set("all_asks", levels_to_json(&self.asks))
    }
    fn from_json(value: &Json) -> Result<Self> {
        if value.str_field("schema")? != "myrmeon-binance-cow-state/1" {
            return Err(EconError::InvalidInput("unsupported depth ladder certificate".into()));
        }
        let bound = |field: &str| -> Result<Option<i64>> {
            match value.get(field) {
                Some(Json::Null) => Ok(None),
                Some(Json::Str(text)) => Ok(Some(Price::parse(text)?.raw())),
                _ => Err(EconError::InvalidInput(format!("missing or invalid retained ladder bound: {field}"))),
            }
        };
        let bids = levels_from_json(value.get("all_bids"))?;
        let asks = levels_from_json(value.get("all_asks"))?;
        if bids.windows(2).any(|pair| pair[0].price.raw() <= pair[1].price.raw())
            || asks.windows(2).any(|pair| pair[0].price.raw() >= pair[1].price.raw()) {
            return Err(EconError::InvalidInput("retained ladder not strictly best-first".into()));
        }
        Ok(Self { seed: [bound("seed_bid_bound")?, bound("seed_ask_bound")?], bids, asks })
    }
}

/// A real Reader depth-refresh takeover recorded in the Raw archive.
///
/// This is maintenance state, never a market event: it carries the exact authoritative
/// ladder at the takeover boundary, the Reader sequence boundary, the source generation and
/// the distinct REST-receipt and takeover-visible times. Replay applies it at its visible
/// time without producing a strategy step.
#[derive(Debug, Clone)]
pub(crate) struct RawDepthTakeover {
    pub alias: String,
    pub venue: String,
    pub product: Product,
    pub instrument: String,
    pub authorized_scope: String,
    pub provenance: String,
    pub schema_version: String,
    pub rules_version: String,
    pub generation: u64,
    pub authority_source_sequence: u64,
    pub authority_last_update_id: u64,
    pub snapshot_update_id: u64,
    pub snapshot_digest: String,
    pub rest_snapshot_received_at_ns: i64,
    pub takeover_visible_at_ns: i64,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub certified_bid_depth: u32,
    pub certified_ask_depth: u32,
    pub snapshot_depth: u32,
    pub raw_seq: Option<u64>,
    pub bid_price_min: Option<String>,
    pub bid_price_max: Option<String>,
    pub ask_price_min: Option<String>,
    pub ask_price_max: Option<String>,
    retained_ladder: Option<RetainedDepthLadder>,
}

impl RawDepthTakeover {
    pub(crate) fn from_json(value: &Json) -> Result<RawDepthTakeover> {
        parse_depth_takeover(value)
    }

    pub(crate) fn digest(&self) -> Digest {
        Digest::of_json(&self.to_json())
    }

    pub(crate) fn to_json(&self) -> Json {
        let row = Json::object()
            .set("schema", Json::str("myrmeon-raw-depth-refresh/1"))
            .set("alias", Json::str(self.alias.clone()))
            .set("venue", Json::str(self.venue.clone()))
            .set("product", Json::str(self.product.as_str()))
            .set("instrument", Json::str(self.instrument.clone()))
            .set("authorized_scope", Json::str(self.authorized_scope.clone()))
            .set("provenance", Json::str(self.provenance.clone()))
            .set("schema_version", Json::str(self.schema_version.clone()))
            .set("rules_version", Json::str(self.rules_version.clone()))
            .set("generation", Json::int(self.generation as i64))
            .set("authority_source_sequence", Json::int(self.authority_source_sequence as i64))
            .set("authority_last_update_id", Json::int(self.authority_last_update_id as i64))
            .set("snapshot_update_id", Json::int(self.snapshot_update_id as i64))
            .set("snapshot_digest", Json::str(self.snapshot_digest.clone()))
            .set("rest_snapshot_received_at_ns", Json::int(self.rest_snapshot_received_at_ns))
            .set("takeover_visible_at_ns", Json::int(self.takeover_visible_at_ns))
            .set("bids", levels_to_json(&self.bids))
            .set("asks", levels_to_json(&self.asks))
            .set("certified_bid_depth", Json::int(self.certified_bid_depth as i64))
            .set("certified_ask_depth", Json::int(self.certified_ask_depth as i64))
            .set("snapshot_depth", Json::int(self.snapshot_depth as i64))
            .set(
                "coverage",
                Json::object()
                    .set("certified_bid_depth", Json::int(self.certified_bid_depth as i64))
                    .set("certified_ask_depth", Json::int(self.certified_ask_depth as i64))
                    .set("bid_price_min", self.bid_price_min.clone().map_or(Json::Null, Json::str))
                    .set("bid_price_max", self.bid_price_max.clone().map_or(Json::Null, Json::str))
                    .set("ask_price_min", self.ask_price_min.clone().map_or(Json::Null, Json::str))
                    .set("ask_price_max", self.ask_price_max.clone().map_or(Json::Null, Json::str)),
            );
        if let Some(ladder) = &self.retained_ladder {
            row.set("ladder_state", ladder.to_json())
                .set("raw_seq", self.raw_seq.map_or(Json::Null, |seq| Json::int(seq as i64)))
        } else { row }
    }
}

fn levels_to_json(levels: &[Level]) -> Json {
    Json::array(
        levels
            .iter()
            .map(|level| Json::array(vec![
                Json::str(level.price.to_canonical()),
                Json::str(level.qty.to_canonical()),
            ]))
            .collect(),
    )
}

fn levels_from_json(value: Option<&Json>) -> Result<Vec<Level>> {
    let Some(rows) = value.and_then(Json::as_array) else {
        return Err(EconError::InvalidInput("depth takeover levels missing".into()));
    };
    let mut levels = Vec::with_capacity(rows.len());
    for row in rows {
        let pair = row.as_array().ok_or_else(|| {
            EconError::InvalidInput("depth takeover level must be a [price,qty] pair".into())
        })?;
        if pair.len() != 2 {
            return Err(EconError::InvalidInput(
                "depth takeover level must contain exactly two values".into(),
            ));
        }
        let price = pair[0]
            .as_str()
            .ok_or_else(|| EconError::InvalidInput("depth takeover price must be a string".into()))?;
        let qty = pair[1]
            .as_str()
            .ok_or_else(|| EconError::InvalidInput("depth takeover qty must be a string".into()))?;
        levels.push(Level {
            price: Price::parse(price)?,
            qty: Qty::parse(qty)?,
        });
    }
    Ok(levels)
}

fn price_bound(levels: &[Level], highest: bool) -> Option<String> {
    let level = if highest {
        levels.iter().max_by_key(|level| level.price.raw())
    } else {
        levels.iter().min_by_key(|level| level.price.raw())
    }?;
    Some(level.price.to_canonical())
}

fn parse_depth_takeover(doc: &Json) -> Result<RawDepthTakeover> {
    let product = Product::parse(doc.str_field("product")?)?;
    let bids = levels_from_json(doc.get("bids"))?;
    let asks = levels_from_json(doc.get("asks"))?;
    let certificate = doc.get("coverage");
    let certified_bid_depth = doc
        .uint_field("certified_bid_depth")
        .or_else(|_| certificate.map(|coverage| coverage.uint_field("certified_bid_depth")).unwrap_or(Err(EconError::InvalidInput("missing certified bid depth".into()))))?;
    let certified_ask_depth = doc
        .uint_field("certified_ask_depth")
        .or_else(|_| certificate.map(|coverage| coverage.uint_field("certified_ask_depth")).unwrap_or(Err(EconError::InvalidInput("missing certified ask depth".into()))))?;
    if bids.len() < certified_bid_depth as usize || asks.len() < certified_ask_depth as usize {
        return Err(EconError::InvalidInput(
            "depth takeover ladder is shorter than its certified coverage".into(),
        ));
    }
    let retained_ladder = doc.get("ladder_state").map(RetainedDepthLadder::from_json).transpose()?;
    if let Some(ladder) = retained_ladder.as_ref() {
        if bids.len() != certified_bid_depth as usize || asks.len() != certified_ask_depth as usize
            || !ladder.bids.starts_with(&bids) || !ladder.asks.starts_with(&asks) {
            return Err(EconError::InvalidInput("retained ladder differs from certified prefix".into()));
        }
        if doc.int_field("takeover_visible_at_ns")? < doc.int_field("rest_snapshot_received_at_ns")? {
            return Err(EconError::InvalidInput("depth takeover precedes REST receipt".into()));
        }
    }
    let required_u64 = |field: &str| -> Result<u64> {
        let value = doc.uint_field(field)?;
        Ok(value)
    };
    let bid_price_min = price_bound(&bids, false);
    let bid_price_max = price_bound(&bids, true);
    let ask_price_min = price_bound(&asks, false);
    let ask_price_max = price_bound(&asks, true);
    Ok(RawDepthTakeover {
        alias: doc.str_field("alias")?.to_string(),
        venue: doc.str_field("venue")?.to_string(),
        product,
        instrument: doc.str_field("instrument")?.to_string(),
        authorized_scope: doc.str_field("authorized_scope")?.to_string(),
        provenance: doc.str_field("provenance")?.to_string(),
        schema_version: doc.str_field("schema_version")?.to_string(),
        rules_version: doc.str_field("rules_version")?.to_string(),
        generation: required_u64("generation")?,
        authority_source_sequence: required_u64("authority_source_sequence")?,
        authority_last_update_id: required_u64("authority_last_update_id")?,
        snapshot_update_id: required_u64("snapshot_update_id")?,
        snapshot_digest: doc.str_field("snapshot_digest")?.to_string(),
        rest_snapshot_received_at_ns: doc.int_field("rest_snapshot_received_at_ns")?,
        takeover_visible_at_ns: doc.int_field("takeover_visible_at_ns")?,
        bids,
        asks,
        certified_bid_depth,
        certified_ask_depth,
        snapshot_depth: doc.uint_field("snapshot_depth").unwrap_or(0),
        raw_seq: doc.int_field("raw_seq").ok().and_then(|value| u64::try_from(value).ok()),
        bid_price_min,
        bid_price_max,
        ask_price_min,
        ask_price_max,
        retained_ladder,
    })
}

/// Raw per-row counters gathered by a decoder, before any semantic analysis.
#[derive(Debug, Clone, Default)]
pub struct DecodeStats {
    source_clock: Option<TimelineId>,
    pub(crate) archive_bounds: Option<(i64, i64)>,
    /// Real depth-refresh takeover maintenance rows in archive order.
    pub(crate) takeovers: Vec<RawDepthTakeover>,
    /// Non-blank data rows the recorded file contains (comment/blank lines are separate).
    pub input_rows_total: u64,
    /// Blank or `#`-comment lines skipped by the decoder (never data rows).
    pub skipped_blank_lines: u64,
    /// Rows carrying at least one field unknown to the decoder.
    pub unknown_field_rows: u64,
    /// Unknown field name -> number of rows carrying it.
    pub unknown_fields: BTreeMap<String, u64>,
    pub unknown_at: Vec<(i64, Vec<String>)>,
    unknown_window: Option<((i64, i64), Option<i64>)>,
    first_unknown_clock: Option<i64>,
    suppress_unknown_history: bool,
    window_unknown_rows: u64,
    window_unknown_fields: BTreeMap<String, u64>,
    pub duplicates_dropped: u64,
    /// Sequential decode passes over the recorded bytes. `1` means the whole-file
    /// identity fingerprint was folded into the same forward decode (C2 unindexed
    /// JSONL); `2` means the historical separate fingerprint pass plus decode.
    pub sequential_passes: u8,
    /// Physical bytes consumed for the identity fingerprint. For a folded pass this is
    /// the whole file; otherwise the fingerprint pass reads the whole file.
    pub bytes_identity_read: u64,
    /// Payload bytes actually decoded (decompressed for `.zst`), when measured.
    pub bytes_decoded: Option<u64>,
    /// Rows the decoder actually read and validated from the file (may be smaller than
    /// the recorded total when Parquet row groups are pruned).
    pub decoded_rows: u64,
    /// Parquet row-group accounting: groups present in the footer / groups decoded.
    pub row_groups_total: Option<u64>,
    pub row_groups_decoded: Option<u64>,
    /// Total recorded rows in the file footer when it differs from `decoded_rows`.
    pub rows_total_in_file: Option<u64>,
    /// Declared scope of the decode when it is not a full-recording scan.
    pub decoding_scope: Option<String>,
    /// Whole-file SHA-256 computed by the folded forward pass (only when passes == 1);
    /// otherwise the caller fills this with the separate fingerprint pass result.
    pub(crate) identity_sha256: Option<String>,
}

impl DecodeStats {
    fn note_row(&mut self) {
        self.input_rows_total += 1;
    }

    fn note_unknown(&mut self, keys: &[String], available: i64) {
        let first = *self.first_unknown_clock.get_or_insert(available);
        if keys.is_empty() {
            return;
        }
        self.unknown_field_rows += 1;
        if !self.suppress_unknown_history {
            self.unknown_at.push((available, keys.to_vec()));
        }
        if self.unknown_window.is_some_and(|((start, end), origin)| {
            let shift = origin.map_or(Some(0), |origin| origin.checked_sub(first));
            shift.and_then(|shift| available.checked_add(shift)).is_some_and(|time| (start..=end).contains(&time))
        }) {
            self.window_unknown_rows += 1;
            for key in keys {
                *self.window_unknown_fields.entry(key.clone()).or_default() += 1;
            }
        }
        for key in keys {
            *self.unknown_fields.entry(key.clone()).or_insert(0) += 1;
        }
    }
}

/// Fields of a recorded JSON row that are not part of the declared decoder schema.
fn unknown_keys(row: &Json, known: &[&str]) -> Vec<String> {
    match row {
        Json::Object(map) => map
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// Explicit data-quality metadata of one recorded source. `status()` is COMPLETE only when
/// no defect was discovered; every defect is reported, nothing is silently repaired.
#[derive(Debug, Clone, Default)]
pub struct SourceDataQuality {
    pub alias: String,
    pub channel: String,
    pub format: String,
    pub path: String,
    pub input_sha256: String,
    pub input_rows_total: u64,
    pub consumed_events: u64,
    pub skipped_blank_lines: u64,
    pub unknown_field_rows: u64,
    pub unknown_fields: BTreeMap<String, u64>,
    pub quality_complete: u64,
    pub quality_partial: u64,
    pub quality_gap: u64,
    /// Continuity reason -> count for PARTIAL/GAP events (e.g. `bounded_reconstruction`).
    pub partial_reasons: BTreeMap<String, u64>,
    pub required_depth: u64,
    pub min_bid_depth: u64,
    pub max_bid_depth: u64,
    pub min_ask_depth: u64,
    pub max_ask_depth: u64,
    /// Events whose visible book depth was below the declared `required_depth`.
    pub depth_shortfall_events: u64,
    pub observed_book_events: u64,
    pub unknown_depth_events: u64,
    pub sequence_break_events: u64,
    pub projected_sequence_jumps: u64,
    pub producer_continuity_unconfirmed: u64,
    pub native_trade_id_gaps_total: u64,
    pub native_trade_id_gaps: Vec<Json>,
    pub native_trade_continuity_unconfirmed: u64,
    pub ambiguous_tie_events: u64,
    pub depth_intervals: Vec<DepthInterval>,
    pub depth_intervals_total: u64,
    pub last_depth_status: Option<&'static str>,
    pub selected_window_depth: Option<Json>,
    pub unknown_at: Vec<(i64,Vec<String>)>,
    pub(crate) window_unknown: Option<(u64, BTreeMap<String, u64>)>,
    pub expected_interval_ns: Option<i64>,
    /// Observed cadence extremes between consecutive visible events (informational).
    pub min_timestamp_delta_ns: i64,
    pub max_timestamp_delta_ns: i64,
    pub reported_gaps: Vec<DataGap>,
    /// Exact number of cadence gaps found (the bounded list above may hold fewer).
    pub gaps_total: u64,
    pub gap_ns_total: i64,
    pub first_available_at_ns: i64,
    pub last_available_at_ns: i64,
    /// Recorded availability of the first event before any logical-time rebase.
    pub recorded_first_available_at_ns: i64,
    pub logical_time_origin_ns: Option<i64>,
    /// Uniform shift applied to every recorded timestamp of this source (0 = none).
    pub logical_time_shift_ns: i64,
    /// Configuration and observed modeled delay are independent. Recorded
    /// receipt/visibility clocks have no modeled delay, even for a zero request.
    pub requested_visibility_delay_ns: Option<i64>,
    pub archive_visibility_delay_ns: Option<i64>,
    /// First visible occurrence, receipt and availability after window selection and rebasing.
    pub first_visible_clocks: Option<(Option<i64>, i64, i64)>,
    pub duplicates_dropped: u64,
}

#[derive(Debug, Clone)]
pub struct DepthInterval {
    status: &'static str,
    first: i64,
    last: i64,
    events: u64,
}

impl SourceDataQuality {
    pub(crate) fn rebase_summary(&self) -> &'static str {
        if self.logical_time_shift_ns != 0 {
            "UNIFORM_REBASE_TO_DECLARED_ORIGIN"
        } else if self.archive_visibility_delay_ns.is_some() {
            "MODELED_RECEIPT_AND_AVAILABILITY"
        } else {
            "RECORDED_TIMESTAMPS"
        }
    }

    pub(crate) fn visibility_json(&self) -> Json {
        if HistoricalFormat::parse(&self.format).is_err() { return Json::Null; }
        let modeled = self.archive_visibility_delay_ns;
        let clock = if modeled.is_some() {
            "MODELED_RECEIPT_AND_AVAILABILITY"
        } else {
            "RECORDED_RECEIPT_AND_AVAILABILITY"
        };
        Json::object()
            .set("clock", Json::str(clock))
            .set("requested_delay_ns", self.requested_visibility_delay_ns.map_or(Json::Null, Json::int))
            .set("applied_delay_ns", Json::int(modeled.unwrap_or(0)))
            .set("shift_ns", Json::int(self.logical_time_shift_ns))
            .set("first_visible_event", self.first_visible_clocks.map_or(Json::Null, |(occurred, received, available)|
                Json::object().set("occurred_at_ns", occurred.map_or(Json::Null, Json::int))
                    .set("received_at_ns", Json::int(received))
                    .set("available_at_ns", Json::int(available))))
    }

    fn observe_book(&mut self, observation: BookApplication, time: i64) {
        self.sequence_break_events += u64::from(observation.sequence_break);
        self.projected_sequence_jumps += u64::from(observation.projected_jump);
        self.producer_continuity_unconfirmed += u64::from(observation.unconfirmed_jump);
        let status = if let Some((bids, asks)) = observation.depth {
            let (bids, asks) = (bids as u64, asks as u64);
            self.min_bid_depth = if self.observed_book_events == 0 { bids } else { self.min_bid_depth.min(bids) };
            self.min_ask_depth = if self.observed_book_events == 0 { asks } else { self.min_ask_depth.min(asks) };
            self.max_bid_depth = self.max_bid_depth.max(bids);
            self.max_ask_depth = self.max_ask_depth.max(asks);
            self.observed_book_events += 1;
            if bids < self.required_depth || asks < self.required_depth {
                self.depth_shortfall_events += 1;
                "DECLARED_DEPTH_SHORTFALL"
            } else {
                "COVERED"
            }
        } else if let Some(reason) = observation.unknown {
            self.unknown_depth_events += 1;
            reason
        } else {
            return;
        };
        if self.last_depth_status == Some(status) {
            if self.depth_intervals_total as usize <= MAX_REPORTED_GAPS {
                let last = self.depth_intervals.last_mut().expect("observed depth interval");
                last.last = time;
                last.events += 1;
            }
            return;
        }
        self.last_depth_status = Some(status);
        self.depth_intervals_total += 1;
        if self.depth_intervals.len() < MAX_REPORTED_GAPS {
            self.depth_intervals.push(DepthInterval { status, first: time, last: time, events: 1 });
        }
    }

    fn depth_json(&self) -> Json {
        Json::object()
            .set("required", Json::int(self.required_depth as i64))
            .set("min_bid", Json::int(self.min_bid_depth as i64))
            .set("max_bid", Json::int(self.max_bid_depth as i64))
            .set("min_ask", Json::int(self.min_ask_depth as i64))
            .set("max_ask", Json::int(self.max_ask_depth as i64))
            .set("shortfall_events", Json::int(self.depth_shortfall_events as i64))
            .set("observed_book_events", Json::int(self.observed_book_events as i64))
            .set("unknown_depth_events", Json::int(self.unknown_depth_events as i64))
            .set("sequence_break_events", Json::int(self.sequence_break_events as i64))
            .set("projected_sequence_jumps", Json::int(self.projected_sequence_jumps as i64))
            .set("producer_continuity_unconfirmed", Json::int(self.producer_continuity_unconfirmed as i64))
            .set("intervals", Json::array(self.depth_intervals.iter().take(MAX_REPORTED_GAPS).map(|span| Json::object()
                .set("status", Json::str(span.status))
                .set("first_available_at_ns", Json::int(span.first)).set("last_available_at_ns", Json::int(span.last))
                .set("events", Json::int(span.events as i64))).collect()))
            .set("intervals_total", Json::int(self.depth_intervals_total as i64))
            .set("intervals_truncated", Json::Bool(self.depth_intervals_total as usize > self.depth_intervals.len()))
            .set("note", Json::str("Counts both sides of the applied authoritative ladder. Interval endpoints are observed event visibility times."))
    }

    /// Hard defects: discovered facts that make the decoded input incomplete *and* whose
    /// use must be explicitly accepted by the Agent (missing declared-cadence rows, unknown
    /// columns, a recorded gap event, internal row accounting mismatch).
    pub fn issue_codes(&self) -> Vec<&'static str> {
        let mut codes = Vec::new();
        if self.input_rows_total != self.consumed_events {
            codes.push("ROW_ACCOUNTING_MISMATCH");
        }
        if self.unknown_field_rows > 0 {
            codes.push("UNKNOWN_FIELDS");
        }
        if self.quality_gap > 0 {
            codes.push("GAP_CONTINUITY");
        }
        if self.gaps_total > 0 {
            codes.push("DATASET_TIME_GAP");
        }
        if self.native_trade_id_gaps_total > 0 {
            codes.push("NATIVE_TRADE_ID_GAP");
        }
        codes
    }

    /// Recorded quality facts that do not prove data loss but must not be presented as a
    /// complete continuous history (they are reported on every event and in the totals).
    pub fn warning_codes(&self) -> Vec<&'static str> {
        let mut codes = Vec::new();
        if self.quality_partial > 0 {
            codes.push("PARTIAL_CONTINUITY");
        }
        if self.depth_shortfall_events > 0 {
            codes.push("DECLARED_DEPTH_SHORTFALL");
        }
        if self.unknown_depth_events > 0 { codes.push("BOOK_DEPTH_UNKNOWN"); }
        if self.sequence_break_events > 0 { codes.push("PRODUCER_SEQUENCE_BREAK"); }
        if self.producer_continuity_unconfirmed > 0 { codes.push("PRODUCER_CONTINUITY_UNCONFIRMED"); }
        if self.native_trade_continuity_unconfirmed > 0 { codes.push("NATIVE_TRADE_CONTINUITY_UNCONFIRMED"); }
        if self.ambiguous_tie_events > 0 { codes.push("UNRESOLVED_VISIBILITY_TIE"); }
        if self.duplicates_dropped > 0 {
            codes.push("DUPLICATE_OCCURRENCE_DROPPED");
        }
        codes
    }

    pub fn status(&self) -> &'static str {
        if !self.issue_codes().is_empty() {
            "INCOMPLETE"
        } else if !self.warning_codes().is_empty() {
            "PARTIAL"
        } else {
            "COMPLETE"
        }
    }

    pub fn issues(&self) -> Vec<Json> {
        let mut issues = Vec::new();
        if self.input_rows_total != self.consumed_events {
            issues.push(
                Json::object()
                    .set("code", Json::str("ROW_ACCOUNTING_MISMATCH"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("input_rows", Json::int(self.input_rows_total as i64))
                    .set("consumed_events", Json::int(self.consumed_events as i64)),
            );
        }
        if self.unknown_field_rows > 0 {
            issues.push(
                Json::object()
                    .set("code", Json::str("UNKNOWN_FIELDS"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("rows", Json::int(self.unknown_field_rows as i64))
                    .set(
                        "fields",
                        Json::Object(
                            self.unknown_fields
                                .iter()
                                .map(|(key, count)| (key.clone(), Json::int(*count as i64)))
                                .collect(),
                        ),
                    ),
            );
        }
        if self.quality_gap > 0 {
            issues.push(
                Json::object()
                    .set("code", Json::str("GAP_CONTINUITY"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("gap_events", Json::int(self.quality_gap as i64))
                    .set(
                        "reasons",
                        Json::Object(
                            self.partial_reasons
                                .iter()
                                .map(|(key, count)| (key.clone(), Json::int(*count as i64)))
                                .collect(),
                        ),
                    ),
            );
        }
        if self.gaps_total > 0 {
            issues.push(
                Json::object()
                    .set("code", Json::str("DATASET_TIME_GAP"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("expected_interval_ns", Json::int(self.expected_interval_ns.unwrap_or(0)))
                    .set("gap_count", Json::int(self.gaps_total as i64))
                    .set("gap_ns_total", Json::int(self.gap_ns_total))
                    .set(
                        "gaps",
                        Json::array(self.reported_gaps.iter().map(DataGap::to_json).collect()),
                    )
                    .set("gaps_truncated", Json::Bool(self.gaps_total as usize > self.reported_gaps.len())),
            );
        }
        if self.native_trade_id_gaps_total > 0 {
            issues.push(Json::object()
                .set("code", Json::str("NATIVE_TRADE_ID_GAP"))
                .set("source", Json::str(&self.alias))
                .set("events", Json::int(self.native_trade_id_gaps_total as i64))
                .set("intervals", Json::array(self.native_trade_id_gaps.clone()))
                .set("intervals_truncated", Json::Bool(self.native_trade_id_gaps_total as usize > self.native_trade_id_gaps.len())));
        }
        issues
    }

    /// Warning-level recorded quality facts (reported, never silently repaired).
    pub fn warnings(&self) -> Vec<Json> {
        let mut warnings = Vec::new();
        for (code, events) in [("BOOK_DEPTH_UNKNOWN", self.unknown_depth_events),
            ("PRODUCER_SEQUENCE_BREAK", self.sequence_break_events),
            ("PRODUCER_CONTINUITY_UNCONFIRMED", self.producer_continuity_unconfirmed),
            ("NATIVE_TRADE_CONTINUITY_UNCONFIRMED", self.native_trade_continuity_unconfirmed),
            ("UNRESOLVED_VISIBILITY_TIE", self.ambiguous_tie_events)] {
            if events != 0 {
                warnings.push(Json::object().set("code", Json::str(code)).set("source", Json::str(&self.alias))
                    .set("events", Json::int(events as i64)));
            }
        }
        if self.quality_partial > 0 {
            warnings.push(
                Json::object()
                    .set("code", Json::str("PARTIAL_CONTINUITY"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("partial_events", Json::int(self.quality_partial as i64))
                    .set(
                        "reasons",
                        Json::Object(
                            self.partial_reasons
                                .iter()
                                .map(|(key, count)| (key.clone(), Json::int(*count as i64)))
                                .collect(),
                        ),
                    ),
            );
        }
        if self.depth_shortfall_events > 0 {
            warnings.push(
                Json::object()
                    .set("code", Json::str("DECLARED_DEPTH_SHORTFALL"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("required_depth", Json::int(self.required_depth as i64))
                    .set("min_bid_depth", Json::int(self.min_bid_depth as i64))
                    .set("min_ask_depth", Json::int(self.min_ask_depth as i64))
                    .set("events", Json::int(self.depth_shortfall_events as i64))
                    .set(
                        "note",
                        Json::str(
                            "the recorded source did not provide the declared depth for these events; missing levels are reported, never padded or fabricated",
                        ),
                    ),
            );
        }
        if self.duplicates_dropped > 0 {
            warnings.push(
                Json::object()
                    .set("code", Json::str("DUPLICATE_OCCURRENCE_DROPPED"))
                    .set("source", Json::str(self.alias.clone()))
                    .set("count", Json::int(self.duplicates_dropped as i64))
                    .set(
                        "note",
                        Json::str(if self.format == HistoricalFormat::B13BinanceBookDataset.as_str() {
                            "repeated occurrence or already covered Spot depth range counted once"
                        } else {
                            "exact redelivery of one occurrence; counted, never applied twice"
                        }),
                    ),
            );
        }
        warnings
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("alias", Json::str(self.alias.clone()))
            .set("channel", Json::str(self.channel.clone()))
            .set("format", Json::str(self.format.clone()))
            .set("path", Json::str(self.path.clone()))
            .set("input_sha256", Json::str(&self.input_sha256))
            .set("status", Json::str(self.status()))
            .set("input_rows_total", Json::int(self.input_rows_total as i64))
            .set("consumed_events", Json::int(self.consumed_events as i64))
            .set("skipped_blank_lines", Json::int(self.skipped_blank_lines as i64))
            .set("unknown_field_rows", Json::int(self.unknown_field_rows as i64))
            .set(
                "unknown_fields",
                Json::Object(
                    self.unknown_fields
                        .iter()
                        .map(|(key, count)| (key.clone(), Json::int(*count as i64)))
                        .collect(),
                ),
            )
            .set(
                "continuity",
                Json::object()
                    .set("complete", Json::int(self.quality_complete as i64))
                    .set("partial", Json::int(self.quality_partial as i64))
                    .set("gap", Json::int(self.quality_gap as i64))
                    .set(
                        "partial_reasons",
                        Json::Object(
                            self.partial_reasons
                                .iter()
                                .map(|(key, count)| (key.clone(), Json::int(*count as i64)))
                                .collect(),
                        ),
                    ),
            )
            .set(
                "depth",
                self.depth_json(),
            )
            .set("selected_window_depth", self.selected_window_depth.clone().unwrap_or(Json::Null))
            .set("visibility", self.visibility_json())
            // Existing consumers use the presence of this object as a modeled-clock flag.
            .set("archive_visibility", self.archive_visibility_delay_ns.map_or(Json::Null, |delay| {
                let field = if self.format == HistoricalFormat::BinanceIndividualTradeZip.as_str()
                    || self.format == HistoricalFormat::BinanceAggregateTradeZip.as_str()
                {
                    "delay_from_exchange_trade_ns"
                } else {
                    "delay_from_synthetic_event_ns"
                };
                Json::object().set("clock", Json::str("MODELED_RECEIPT_AND_AVAILABILITY"))
                    .set(field, Json::int(delay))
            }))
            .set(
                "cadence",
                Json::object()
                    .set(
                        "expected_interval_ns",
                        match self.expected_interval_ns {
                            Some(v) => Json::int(v),
                            None => Json::Null,
                        },
                    )
                    .set("gap_count", Json::int(self.gaps_total as i64))
                    .set("gap_ns_total", Json::int(self.gap_ns_total))
                    .set("gaps", Json::array(self.reported_gaps.iter().map(DataGap::to_json).collect()))
                    .set(
                        "gaps_truncated",
                        Json::Bool(self.gaps_total as usize > self.reported_gaps.len()),
                    )
                    .set("observed_delta_min_ns", Json::int(self.min_timestamp_delta_ns))
                    .set("observed_delta_max_ns", Json::int(self.max_timestamp_delta_ns))
                    .set(
                        "cadence_claimed",
                        Json::Bool(self.expected_interval_ns.is_some()),
                    ),
            )
            .set("first_available_at_ns", (self.consumed_events > 0).then(|| Json::int(self.first_available_at_ns)).unwrap_or(Json::Null))
            .set("last_available_at_ns", (self.consumed_events > 0).then(|| Json::int(self.last_available_at_ns)).unwrap_or(Json::Null))
            .set(
                "logical_time",
                Json::object()
                    .set(
                        "recorded_first_available_at_ns",
                        Json::int(self.recorded_first_available_at_ns),
                    )
                    .set(
                        "origin_ns",
                        match self.logical_time_origin_ns {
                            Some(v) => Json::int(v),
                            None => Json::Null,
                        },
                    )
                    .set("shift_ns", Json::int(self.logical_time_shift_ns))
                    .set("rebase_summary", Json::str(self.rebase_summary())),
            )
            .set("duplicates_dropped", Json::int(self.duplicates_dropped as i64))
            .set("issues", Json::array(self.issues()))
            .set("warnings", Json::array(self.warnings()))
    }
}

/// Data-quality metadata of a whole replay/backtest input (all declared sources).
#[derive(Debug, Clone)]
pub struct DataQualityReport {
    pub sources: Vec<SourceDataQuality>,
    /// Stream-level defects (e.g. plan warm-up / short history). Informational accounting
    /// belongs in `accounting`, not here.
    pub stream_issues: Vec<Json>,
    /// Row/event accounting proof (informational; never a defect by itself).
    pub accounting: Json,
}

impl Default for DataQualityReport {
    fn default() -> Self {
        DataQualityReport {
            sources: Vec::new(),
            stream_issues: Vec::new(),
            accounting: Json::Null,
        }
    }
}

impl DataQualityReport {
    pub fn is_complete(&self) -> bool {
        self.stream_issues.is_empty()
            && self.sources.iter().all(|source| {
                source.issue_codes().is_empty() && source.warning_codes().is_empty()
            })
    }

    pub fn status(&self) -> &'static str {
        if !self.issue_codes().is_empty() {
            "INCOMPLETE"
        } else if !self.warning_codes().is_empty() {
            "PARTIAL"
        } else {
            "COMPLETE"
        }
    }

    pub fn issue_codes(&self) -> Vec<String> {
        let mut codes: Vec<String> = Vec::new();
        for source in &self.sources {
            for code in source.issue_codes() {
                if !codes.iter().any(|known| known == code) {
                    codes.push(code.to_string());
                }
            }
        }
        for issue in &self.stream_issues {
            if let Ok(code) = issue.str_field("code") {
                let code = code.to_string();
                if !codes.iter().any(|known| *known == code) {
                    codes.push(code);
                }
            }
        }
        codes
    }

    /// Warning-level recorded quality facts across all sources (deduplicated codes).
    pub fn warning_codes(&self) -> Vec<String> {
        let mut codes: Vec<String> = Vec::new();
        for source in &self.sources {
            for code in source.warning_codes() {
                if !codes.iter().any(|known| known == code) {
                    codes.push(code.to_string());
                }
            }
        }
        codes
    }

    pub fn warnings(&self) -> Vec<Json> {
        self.sources
            .iter()
            .flat_map(|source| source.warnings())
            .collect()
    }

    pub fn issues(&self) -> Vec<Json> {
        let mut issues: Vec<Json> = self
            .sources
            .iter()
            .flat_map(|source| source.issues())
            .collect();
        issues.extend(self.stream_issues.iter().cloned());
        issues
    }

    pub fn totals(&self) -> Json {
        let mut input_rows = 0i64;
        let mut consumed = 0i64;
        let mut skipped = 0i64;
        let mut unknown_rows = 0i64;
        let mut partial = 0i64;
        let mut gaps = 0i64;
        let mut gap_ns = 0i64;
        let mut shortfall = 0i64;
        let mut duplicates = 0i64;
        for source in &self.sources {
            input_rows += source.input_rows_total as i64;
            consumed += source.consumed_events as i64;
            skipped += source.skipped_blank_lines as i64;
            unknown_rows += source.unknown_field_rows as i64;
            partial += (source.quality_partial + source.quality_gap) as i64;
            gaps += source.gaps_total as i64;
            gap_ns += source.gap_ns_total;
            shortfall += source.depth_shortfall_events as i64;
            duplicates += source.duplicates_dropped as i64;
        }
        Json::object()
            .set("input_rows_total", Json::int(input_rows))
            .set("consumed_events", Json::int(consumed))
            .set("skipped_blank_lines", Json::int(skipped))
            .set("unknown_field_rows", Json::int(unknown_rows))
            .set("continuity_not_complete_events", Json::int(partial))
            .set("gap_count", Json::int(gaps))
            .set("gap_ns_total", Json::int(gap_ns))
            .set("depth_shortfall_events", Json::int(shortfall))
            .set("duplicates_dropped", Json::int(duplicates))
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-data-quality/1"))
            .set("status", Json::str(self.status()))
            .set(
                "issues",
                Json::array(self.issues()),
            )
            .set("issue_codes", Json::array(self.issue_codes().into_iter().map(Json::str).collect()))
            .set(
                "warning_codes",
                Json::array(self.warning_codes().into_iter().map(Json::str).collect()),
            )
            .set("warnings", Json::array(self.warnings()))
            .set("accounting", self.accounting.clone())
            .set("totals", self.totals())
            .set(
                "sources",
                Json::array(self.sources.iter().map(SourceDataQuality::to_json).collect()),
            )
    }
}

/// Build the per-source quality record from the decoded events plus the decoder counters.
fn analyze_source_quality(
    feed: &HistoricalFeedConfig,
    options: &HistoricalFeedOptions,
    stats: &DecodeStats,
    recorded_first_available_at_ns: i64,
    shift_ns: i64,
    first: Option<i64>,
    last: Option<i64>,
    count: u64,
) -> SourceDataQuality {
    SourceDataQuality {
        alias: feed.binding.alias.clone(),
        channel: feed.binding.channel.as_str().to_string(),
        format: feed.format.as_str().to_string(),
        path: feed.path.display().to_string(),
        input_rows_total: stats.input_rows_total,
        consumed_events: count + stats.duplicates_dropped,
        skipped_blank_lines: stats.skipped_blank_lines,
        unknown_field_rows: stats.unknown_field_rows,
        unknown_fields: stats.unknown_fields.clone(),
        unknown_at: stats.unknown_at.clone(),
        window_unknown: stats.unknown_window.map(|_| (stats.window_unknown_rows, stats.window_unknown_fields.clone())),
        duplicates_dropped: stats.duplicates_dropped,
        required_depth: feed.binding.required_depth as u64,
        expected_interval_ns: options.expected_interval_ns,
        first_available_at_ns: stats.archive_bounds.map(|bounds| bounds.0.saturating_add(shift_ns))
            .or(first).unwrap_or(0),
        last_available_at_ns: stats.archive_bounds.map(|bounds| bounds.1.saturating_add(shift_ns))
            .or(last).unwrap_or(0),
        recorded_first_available_at_ns,
        logical_time_origin_ns: options.logical_time_origin_ns,
        logical_time_shift_ns: shift_ns,
        requested_visibility_delay_ns: options.archive_visibility_delay_ns,
        ..Default::default()
    }
}

fn observe_event_quality(quality: &mut SourceDataQuality, previous: Option<&NormalizedMarketEvent>, event: &NormalizedMarketEvent) {
        quality.first_visible_clocks.get_or_insert((event.occurred_at_ns, event.received_at_ns, event.available_at_ns));
        if let Some(previous) = previous {
            let delta = event.available_at_ns.saturating_sub(previous.available_at_ns);
            if quality.quality_complete + quality.quality_partial + quality.quality_gap > 1 {
                quality.min_timestamp_delta_ns = quality.min_timestamp_delta_ns.min(delta);
                quality.max_timestamp_delta_ns = quality.max_timestamp_delta_ns.max(delta);
            } else {
                quality.min_timestamp_delta_ns = delta;
                quality.max_timestamp_delta_ns = delta;
            }
        }
        match event.continuity.status {
            QualityStatus::Complete => quality.quality_complete += 1,
            QualityStatus::Partial => quality.quality_partial += 1,
            QualityStatus::Gap => quality.quality_gap += 1,
        }
        if event.continuity.status != QualityStatus::Complete {
            let reason = if event.continuity.reason.is_empty() {
                "unstated".to_string()
            } else {
                event.continuity.reason.clone()
            };
            *quality.partial_reasons.entry(reason).or_insert(0) += 1;
        }
        if let Some(gap) = previous.and_then(|prior| scan_visibility_gap(quality.expected_interval_ns, prior, event)) {
            record_cadence_gap(quality, gap);
        }
}

// Spot @trade carries a per-symbol raw trade ID in t. Aggregate IDs and
// other venues' occurrence IDs do not establish continuity of that series.
fn observe_trade_continuity(
    quality: &mut SourceDataQuality,
    previous: Option<&NormalizedMarketEvent>,
    event: &NormalizedMarketEvent,
) {
    let spot_trade = |event: &NormalizedMarketEvent| {
        event.binding.venue.as_str() == "binance-spot"
            && event.binding.product == Product::Spot
            && event.schema_version == myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA
            && event.provenance == "binance-spot:wire/1"
            && matches!(event.payload, MarketPayload::IndividualTrade { .. })
    };
    if !spot_trade(event) {
        return;
    }

    let id = |event: &NormalizedMarketEvent| -> Option<i64> {
        event.native_occurrence_id.strip_prefix("individual-trade:")?
            .parse::<i64>().ok().filter(|id| *id >= 0)
    };
    let Some(current_id) = id(event) else {
        quality.native_trade_continuity_unconfirmed += 1;
        return;
    };
    let Some(previous) = previous.filter(|previous| spot_trade(previous)) else { return };
    let Some(previous_id) = id(previous).filter(|previous_id| *previous_id < current_id) else {
        quality.native_trade_continuity_unconfirmed += 1;
        return;
    };
    if current_id - previous_id > 1 {
        quality.native_trade_id_gaps_total += 1;
        if quality.native_trade_id_gaps.len() < MAX_REPORTED_GAPS {
            quality.native_trade_id_gaps.push(Json::object()
                .set("previous_trade_id", Json::int(previous_id))
                .set("next_trade_id", Json::int(current_id))
                .set("first_missing_trade_id", Json::int(previous_id + 1))
                .set("last_missing_trade_id", Json::int(current_id - 1))
                .set("previous_source_sequence", Json::int(previous.source_sequence as i64))
                .set("next_source_sequence", Json::int(event.source_sequence as i64)));
        }
    }
}

fn record_cadence_gap(quality: &mut SourceDataQuality, gap: DataGap) {
    quality.gaps_total += 1;
    quality.gap_ns_total = quality.gap_ns_total.saturating_add(gap.gap_ns);
    if quality.reported_gaps.len() < MAX_REPORTED_GAPS {
        quality.reported_gaps.push(gap);
    }
}

/// Rebase one validated event without changing its point-in-time ordering.
fn rebase_event(event: &mut NormalizedMarketEvent, shift: i64) -> Result<()> {
    if shift == 0 {
        return Ok(());
    }
    event.occurred_at_ns = event.occurred_at_ns.map(|t| {
        t.checked_add(shift).ok_or(EconError::Overflow("rebased occurred_at"))
    }).transpose()?;
    event.received_at_ns = event
        .received_at_ns
        .checked_add(shift)
        .ok_or(EconError::Overflow("rebased received_at"))?;
    event.available_at_ns = event
        .available_at_ns
        .checked_add(shift)
        .ok_or(EconError::Overflow("rebased available_at"))?;
    event.logical_time = LogicalTime::new(
        event.logical_time.timeline_id.clone(),
        event.available_at_ns,
    );
    event.validate()?;
    // PIT ordering is shift-invariant; re-check it explicitly rather than assume.
    if event.occurred_at_ns.is_some_and(|t| event.received_at_ns < t)
        || event.available_at_ns < event.received_at_ns
        || event.logical_time.ticks_ns != event.available_at_ns
    {
        return Err(EconError::InvalidInput(
            "logical time rebase violated point-in-time ordering".into(),
        ));
    }
    Ok(())
}

/// Walk one decoded source and record continuity gaps between two events of the same
/// source that are not covered by a declared cadence interval.
pub fn scan_visibility_gap(
    expected_interval_ns: Option<i64>,
    previous: &NormalizedMarketEvent,
    current: &NormalizedMarketEvent,
) -> Option<DataGap> {
    let interval = expected_interval_ns?;
    let delta = current
        .available_at_ns
        .saturating_sub(previous.available_at_ns);
    if delta > interval {
        Some(DataGap {
            after_sequence: previous.source_sequence,
            before_sequence: current.source_sequence,
            after_available_at_ns: previous.available_at_ns,
            before_available_at_ns: current.available_at_ns,
            delta_ns: delta,
            gap_ns: delta - interval,
        })
    } else {
        None
    }
}


mod binance_trade;
mod spill;
use spill::{EventSpool, RecordedEvent, Seen, SpoolReader, SpoolWriter};
use crate::historical_parquet::ReplayRowWindow;

/// Recorded representation a historical feed is decoded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoricalFormat {
    /// `datasets/synthetic-spot-600.jsonl`: one full book snapshot per line.
    SyntheticSpotBookJsonl,
    /// `datasets/synthetic-spot-600.jsonl`: last-price observation per line.
    SyntheticSpotObservationJsonl,
    /// b13 `binance_replay_inputs` schema-2.5 dataset document (`books` + `timings`).
    B13BinanceBookDataset,
    /// b13 `usdm-funding-observation/2`-shaped funding observation lines.
    B13FundingObservationJsonl,
    /// Native typed observations exported by the Reader with their original digests.
    NormalizedMarketEventJsonl,
    /// Sealed native typed observations in the historical columnar schema.
    NormalizedMarketEventParquet,
    /// Official Spot or USD-M public archive, one individual trade per row.
    BinanceIndividualTradeZip,
    /// Official Spot or USD-M public archive, one aggregate trade per row.
    BinanceAggregateTradeZip,
}

impl HistoricalFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            HistoricalFormat::SyntheticSpotBookJsonl => "SYNTHETIC_SPOT_BOOK_JSONL",
            HistoricalFormat::SyntheticSpotObservationJsonl => "SYNTHETIC_SPOT_OBSERVATION_JSONL",
            HistoricalFormat::B13BinanceBookDataset => "B13_BINANCE_BOOK_DATASET",
            HistoricalFormat::B13FundingObservationJsonl => "B13_FUNDING_OBSERVATION_JSONL",
            HistoricalFormat::NormalizedMarketEventJsonl => "NORMALIZED_MARKET_EVENT_JSONL",
            HistoricalFormat::NormalizedMarketEventParquet => "NORMALIZED_MARKET_EVENT_PARQUET",
            HistoricalFormat::BinanceIndividualTradeZip => "BINANCE_TRADES_ZIP",
            HistoricalFormat::BinanceAggregateTradeZip => "BINANCE_AGG_TRADES_ZIP",
        }
    }

    pub fn parse(text: &str) -> Result<HistoricalFormat> {
        Ok(match text {
            "SYNTHETIC_SPOT_BOOK_JSONL" => HistoricalFormat::SyntheticSpotBookJsonl,
            "SYNTHETIC_SPOT_OBSERVATION_JSONL" => HistoricalFormat::SyntheticSpotObservationJsonl,
            "B13_BINANCE_BOOK_DATASET" => HistoricalFormat::B13BinanceBookDataset,
            "B13_FUNDING_OBSERVATION_JSONL" => HistoricalFormat::B13FundingObservationJsonl,
            "NORMALIZED_MARKET_EVENT_JSONL" => HistoricalFormat::NormalizedMarketEventJsonl,
            "NORMALIZED_MARKET_EVENT_PARQUET" => HistoricalFormat::NormalizedMarketEventParquet,
            "BINANCE_TRADES_ZIP" => HistoricalFormat::BinanceIndividualTradeZip,
            "BINANCE_AGG_TRADES_ZIP" => HistoricalFormat::BinanceAggregateTradeZip,
            other => {
                return Err(EconError::InvalidInput(format!(
                    "unknown historical feed format {other}"
                )))
            }
        })
    }
}

/// One declared historical source: one typed channel + one recorded file.
#[derive(Debug, Clone)]
pub struct HistoricalFeedConfig {
    pub format: HistoricalFormat,
    pub path: PathBuf,
    pub binding: SourceBinding,
    /// Provenance label recorded on every event; must not claim a source it cannot prove.
    pub provenance: String,
    /// Rules/decoder version recorded on every event.
    pub rules_version: String,
    /// For b13 datasets: the `instrument_id` the recorded document must declare.
    pub dataset_instrument: Option<String>,
    /// Optional b13 `evidence_origin` expected for the recorded fixture.
    pub expected_evidence_origin: Option<String>,
}

/// Optional per-source replay policy (kept out of [`HistoricalFeedConfig`] so existing
/// callers keep their construction site unchanged).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoricalFeedOptions {
    /// Declared recording cadence for this source. When present, a larger gap between two
    /// consecutive visible events is recorded as an explicit data-quality gap (never
    /// silently bridged, interpolated or dropped). When absent the cadence is *unspecified*
    /// and no gap claim is made in either direction.
    pub expected_interval_ns: Option<i64>,
    /// Optional logical-time rebase: the source's first decoded event is exposed at this
    /// `available_at_ns` instead of its recorded timestamp and every later event keeps its
    /// exact recorded delta/source order. This is the only supported way to align a
    /// recorded dataset with a live Paper run's runtime-generated logical clock; it never
    /// changes ordering or relative timing and the shift is recorded in the report.
    pub logical_time_origin_ns: Option<i64>,
    /// Synthetic rows default to zero modeled receipt/visibility delay. Trade ZIP
    /// requires an explicit value. Recorded clocks only accept zero or omission.
    pub archive_visibility_delay_ns: Option<i64>,
    /// Optional absolute visibility range to allocate. The archive is still read and verified.
    pub archive_visibility_window: Option<(i64, i64)>,
}

impl HistoricalFeedConfig {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("format", Json::str(self.format.as_str()))
            .set("path", Json::str(self.path.display().to_string()))
            .set("binding", self.binding.to_json())
            .set("provenance", Json::str(self.provenance.clone()))
            .set("rules_version", Json::str(self.rules_version.clone()))
            .set(
                "dataset_instrument",
                match &self.dataset_instrument {
                    Some(v) => Json::str(v.clone()),
                    None => Json::Null,
                },
            )
            .set(
                "expected_evidence_origin",
                match &self.expected_evidence_origin {
                    Some(v) => Json::str(v.clone()),
                    None => Json::Null,
                },
            )
    }

    pub fn from_json(value: &Json) -> Result<HistoricalFeedConfig> {
        Ok(HistoricalFeedConfig {
            format: HistoricalFormat::parse(value.str_field("format")?)?,
            path: PathBuf::from(value.str_field("path")?),
            binding: SourceBinding::from_json(
                value
                    .get("binding")
                    .ok_or_else(|| EconError::InvalidJson("missing historical binding".into()))?,
            )?,
            provenance: value.str_field("provenance")?.to_string(),
            rules_version: value.str_field("rules_version")?.to_string(),
            dataset_instrument: crate::jsonutil::opt_string(value,"dataset_instrument")?,
            expected_evidence_origin: crate::jsonutil::opt_string(value,"expected_evidence_origin")?,
        })
    }
}

/// One declared historical source resolved from a config, in stable source-rank order.
#[derive(Debug, Clone)]
pub struct HistoricalSource {
    pub feed: HistoricalFeedConfig,
    pub source_rank: u16,
}

// ---------------------------------------------------------------------------
// Bounded exact parsing helpers
// ---------------------------------------------------------------------------

fn parse_levels_bid_ask(
    value: &Json,
    price_field: &str,
    qty_field: &str,
) -> Result<Vec<Level>> {
    let arrays = value
        .as_array()
        .ok_or_else(|| EconError::InvalidJson("levels must be an array".into()))?;
    arrays
        .iter()
        .map(|level| {
            Ok(Level {
                price: Price::parse(level.str_field(price_field)?)?,
                qty: Qty::parse(level.str_field(qty_field)?)?,
            })
        })
        .collect()
}

fn validate_book_levels(bids: &[Level], asks: &[Level]) -> Result<()> {
    let mut previous: Option<Price> = None;
    for level in bids {
        if !level.price.is_positive() || !level.qty.is_positive() {
            return Err(EconError::InvalidInput(
                "historical bid level is not positive".into(),
            ));
        }
        if let Some(prev) = previous {
            if level.price >= prev {
                return Err(EconError::InvalidInput(
                    "historical bids are not strictly descending".into(),
                ));
            }
        }
        previous = Some(level.price);
    }
    previous = None;
    for level in asks {
        if !level.price.is_positive() || !level.qty.is_positive() {
            return Err(EconError::InvalidInput(
                "historical ask level is not positive".into(),
            ));
        }
        if let Some(prev) = previous {
            if level.price <= prev {
                return Err(EconError::InvalidInput(
                    "historical asks are not strictly ascending".into(),
                ));
            }
        }
        previous = Some(level.price);
    }
    if let (Some(bid), Some(ask)) = (bids.first(), asks.first()) {
        if bid.price >= ask.price {
            return Err(EconError::InvalidInput("historical book is crossed".into()));
        }
    }
    Ok(())
}

/// Parse an ISO-8601 UTC timestamp into Unix nanoseconds, rejecting ambiguity.
///
/// Accepted forms mirror the b13 recorded fixtures: `2026-01-01T00:00:05Z`,
/// `2026-01-01T00:00:01.000000Z` and `2026-11-28T15:17:35.105000+00:00`.
pub fn parse_utc_ns(text: &str) -> Result<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || !text.contains('T') {
        return Err(EconError::InvalidInput(format!(
            "timestamp is not ISO-8601 UTC: {text}"
        )));
    }
    let (date, time) = text
        .split_once('T')
        .ok_or_else(|| EconError::InvalidInput("timestamp lacks T separator".into()))?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp year".into()))?;
    let month: i64 = date_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp month".into()))?;
    let day: i64 = date_parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp day".into()))?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(EconError::InvalidInput(format!(
            "invalid timestamp date: {text}"
        )));
    }
    let (clock, offset_ns) = if let Some(rest) = time.strip_suffix('Z') {
        (rest, 0i64)
    } else if let Some(index) = time.rfind(['+', '-']) {
        let (clock, offset) = time.split_at(index);
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let offset = &offset[1..];
        let (hours, minutes) = offset
            .split_once(':')
            .ok_or_else(|| EconError::InvalidInput("invalid timestamp offset".into()))?;
        let hours: i64 = hours
            .parse()
            .map_err(|_| EconError::InvalidInput("invalid timestamp offset hours".into()))?;
        let minutes: i64 = minutes
            .parse()
            .map_err(|_| EconError::InvalidInput("invalid timestamp offset minutes".into()))?;
        if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
            return Err(EconError::InvalidInput("timestamp offset out of range".into()));
        }
        (clock, sign * (hours * 3_600 + minutes * 60) * 1_000_000_000)
    } else {
        return Err(EconError::InvalidInput(
            "timestamp must carry a UTC designator or offset".into(),
        ));
    };
    let (hms, fraction) = match clock.split_once('.') {
        Some((hms, fraction)) => (hms, Some(fraction)),
        None => (clock, None),
    };
    let mut parts = hms.split(':');
    let hour: i64 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp hour".into()))?;
    let minute: i64 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp minute".into()))?;
    let second: i64 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| EconError::InvalidInput("invalid timestamp second".into()))?;
    if parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return Err(EconError::InvalidInput(format!(
            "invalid timestamp clock: {text}"
        )));
    }
    let mut fraction_ns: i64 = 0;
    if let Some(digits) = fraction {
        if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(EconError::InvalidInput(
                "invalid timestamp fractional seconds".into(),
            ));
        }
        let mut value: i64 = digits
            .parse()
            .map_err(|_| EconError::InvalidInput("timestamp fraction overflow".into()))?;
        for _ in digits.len()..9 {
            value = value
                .checked_mul(10)
                .ok_or(EconError::Overflow("timestamp fraction"))?;
        }
        fraction_ns = value;
    }
    // Days since Unix epoch (Howard Hinnant's civil-from-days inverse, bounded years).
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days
        .checked_mul(86_400)
        .and_then(|v| v.checked_add(hour * 3_600 + minute * 60 + second))
        .ok_or(EconError::Overflow("timestamp days"))?;
    let ns = seconds
        .checked_mul(1_000_000_000)
        .and_then(|v| v.checked_add(fraction_ns))
        .ok_or(EconError::Overflow("timestamp nanoseconds"))?;
    ns.checked_sub(offset_ns)
        .ok_or(EconError::Overflow("timestamp offset"))
}

fn continuity_for_quality(quality: &str) -> Continuity {
    match quality {
        "complete" | "good" => Continuity::complete(),
        "bounded_reconstructed" => Continuity {
            status: QualityStatus::Partial,
            reason: "bounded_reconstruction".into(),
        },
        other => Continuity {
            status: QualityStatus::Partial,
            reason: format!("recorded_quality:{other}"),
        },
    }
}

fn synthesize_event(
    binding: &SourceBinding,
    payload: MarketPayload,
    occurred_at_ns: i64,
    received_at_ns: i64,
    available_at_ns: i64,
    source_sequence: u64,
    source_generation: u64,
    native_occurrence_id: String,
    timeline: &TimelineId,
    provenance: &str,
    rules_version: &str,
    continuity: Continuity,
) -> Result<NormalizedMarketEvent> {
    let logical_time = LogicalTime::new(timeline.clone(), available_at_ns);
    let event = NormalizedMarketEvent {
        binding: binding.clone(),
        kind: binding.channel,
        schema_version: binding.schema_version.clone(),
        native_occurrence_id,
        source_sequence,
        source_generation,
        occurred_at_ns: Some(occurred_at_ns),
        received_at_ns,
        available_at_ns,
        logical_time,
        provenance: provenance.to_string(),
        rules_version: rules_version.to_string(),
        continuity,
        payload,
    };
    validate_pit(&event)?;
    validate_required_fields(&event)?;
    Ok(event)
}

/// Enforce monotonic, non-fabricated PIT order for one recorded event.
fn validate_pit(event: &NormalizedMarketEvent) -> Result<()> {
    event.validate()?;
    if event.occurred_at_ns.is_some_and(|t| event.received_at_ns < t) {
        return Err(EconError::InvalidInput(
            "historical receipt precedes occurrence".into(),
        ));
    }
    if event.available_at_ns < event.received_at_ns {
        return Err(EconError::InvalidInput(
            "historical availability precedes receipt".into(),
        ));
    }
    if event.logical_time.ticks_ns != event.available_at_ns {
        return Err(EconError::InvalidInput(
            "historical logical time must equal the visibility time".into(),
        ));
    }
    Ok(())
}

fn payload_offers_field(payload: &MarketPayload, field: &str) -> bool {
    match (payload, field) {
        (MarketPayload::Custom(fields), key) => fields.json().get(key).is_some(),
        (MarketPayload::Book { .. }, "bids" | "asks" | "update_id") => true,
        (MarketPayload::Book { bids, .. }, "best_bid") => !bids.is_empty(),
        (MarketPayload::Book { asks, .. }, "best_ask") => !asks.is_empty(),
        (MarketPayload::Trade { .. } | MarketPayload::IndividualTrade { .. }
            | MarketPayload::AggregateTrade { .. }, "price" | "qty" | "side") => true,
        (MarketPayload::Quote { bid, .. }, "bid" | "best_bid") => bid.is_some(),
        (MarketPayload::Quote { ask, .. }, "ask" | "best_ask") => ask.is_some(),
        (MarketPayload::PerpMark { .. }, "price" | "mark") => true,
        (MarketPayload::PerpIndex { .. }, "price" | "index") => true,
        (MarketPayload::PerpFunding { .. }, "rate" | "funding_rate" | "next_funding_ns") => true,
        (MarketPayload::PerpOpenInterest { .. }, "qty" | "open_interest") => true,
        (MarketPayload::Observation { .. }, "close" | "price") => true,
        (MarketPayload::Observation { volume, .. }, "volume") => volume.is_some(),
        _ => false,
    }
}

/// Fail closed when a declared required field is not actually present in the payload.
fn validate_required_fields(event: &NormalizedMarketEvent) -> Result<()> {
    validate_binding_fields(event, &event.binding)
}

fn validate_binding_fields(event: &NormalizedMarketEvent, binding: &SourceBinding) -> Result<()> {
    for field in &binding.required_fields {
        // Absolute fields on an edit are resolved only after its snapshot and all
        // intervening events of the same producer have been applied.
        if matches!(event.payload, MarketPayload::Book { is_snapshot: false, .. })
            && myrmeon_core::strategy::builtins::field_channels(field).contains(&ChannelKind::BookDelta)
        {
            continue;
        }
        // Side is a supported field with value-level availability. A trade with
        // no recorded side still carries valid price, quantity and timing.
        if matches!(field.as_str(), "trade_side" | "aggressor_side")
            && event.payload.trade_values().is_some() {
            continue;
        }
        match field.as_str() {
            "bids" | "asks" | "best_bid" | "best_ask" | "update_id" | "price" | "qty" | "side"
            | "bid" | "ask" | "mark" | "index" | "rate" | "funding_rate" | "next_funding_ns"
            | "open_interest" | "close" | "volume" => {
                if !payload_offers_field(&event.payload, field) {
                    return Err(EconError::InvalidInput(format!(
                        "source {} declares required field {} but the recorded event does not provide it",
                        binding.alias, field
                    )));
                }
            }
            _ if myrmeon_core::strategy::builtins::field_unit(field).is_some() => {
                if myrmeon_core::strategy::builtins::field_value(event, field).is_none() {
                    return Err(EconError::InvalidInput(format!(
                        "source {} lacks declared field {field}", binding.alias
                    )));
                }
            }
            _ => {
                return Err(EconError::Unsupported(
                    "historical source declares an unknown required field",
                )
                .into())
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Format decoders
// ---------------------------------------------------------------------------

/// Keep the file identity pinned while hashing and decoding. On Windows another writer
/// cannot open the handle. On Unix an in-place change invalidates the run, and a rename
/// leaves the original descriptor (and therefore its bytes) intact.
struct ReplayInput {
    file: std::fs::File,
    initial: std::fs::Metadata,
    compressed: bool,
}

/// Shared counters/state of a folded forward pass: the whole-file identity SHA-256 is
/// updated from the *physical* reader chain while the decoder consumes it, so an
/// unindexed JSONL source is hashed and decoded in one sequential pass instead of two.
#[derive(Default)]
struct FoldState {
    hasher: myrmeon_core::sha256::Sha256,
    physical_bytes: u64,
    decoded_bytes: u64,
}

struct FoldPhysical<R> {
    inner: R,
    state: Arc<Mutex<FoldState>>,
}

impl<R: std::io::Read> std::io::Read for FoldPhysical<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 {
            let mut state = self.state.lock().expect("fold state");
            state.hasher.update(&buf[..read]);
            state.physical_bytes += read as u64;
        }
        Ok(read)
    }
}

struct FoldDecoded<R> {
    inner: R,
    state: Arc<Mutex<FoldState>>,
}

impl<R: std::io::Read> std::io::Read for FoldDecoded<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 {
            self.state.lock().expect("fold state").decoded_bytes += read as u64;
        }
        Ok(read)
    }
}

impl ReplayInput {
    fn open(path: &Path) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        { use std::os::windows::fs::OpenOptionsExt; options.share_mode(1); }
        let file = options.open(path).map_err(input_io)?;
        let initial = file.metadata().map_err(input_io)?;
        Ok(Self { file, initial, compressed: path.extension().is_some_and(|ext| ext == "zst") })
    }

    fn file(&self) -> Result<std::fs::File> {
        use std::io::Seek;
        let mut copy = self.file.try_clone().map_err(input_io)?;
        copy.rewind().map_err(input_io)?;
        Ok(copy)
    }

    fn reader(&self) -> Result<Box<dyn std::io::Read>> {
        let file = self.file()?;
        if self.compressed {
            Ok(Box::new(zstd::Decoder::new(file).map_err(input_io)?))
        } else {
            Ok(Box::new(file))
        }
    }

    /// A single-pass reader whose physical bytes are folded into the identity SHA-256.
    /// The caller must inspect the shared state after the decoder reached EOF; a short
    /// physical read (e.g. a decoder that stopped before padding) falls back to the
    /// separate [`Self::fingerprint`] pass instead of claiming a wrong identity.
    fn folded_reader(&self) -> Result<(Box<dyn std::io::Read>, Arc<Mutex<FoldState>>)> {
        let state = Arc::new(Mutex::new(FoldState::default()));
        let physical = FoldPhysical { inner: self.file()?, state: state.clone() };
        let decoded: Box<dyn std::io::Read> = if self.compressed {
            Box::new(zstd::Decoder::new(physical).map_err(input_io)?)
        } else {
            Box::new(physical)
        };
        Ok((Box::new(FoldDecoded { inner: decoded, state: state.clone() }), state))
    }

    /// Final identity from a folded pass. Returns `None` when the whole physical file was
    /// not consumed by the decoder (the caller then uses the separate fingerprint pass).
    fn folded_identity(&self, state: &Arc<Mutex<FoldState>>) -> Result<Option<(String, u64, u64)>> {
        let (physical_bytes, decoded_bytes, hasher) = {
            let guard = state.lock().expect("fold state");
            (guard.physical_bytes, guard.decoded_bytes, guard.hasher.clone())
        };
        self.verify_unchanged()?;
        if physical_bytes != self.initial.len() {
            return Ok(None);
        }
        Ok(Some((
            myrmeon_core::sha256::hex(&hasher.finalize()),
            physical_bytes,
            decoded_bytes,
        )))
    }

    fn verify_unchanged(&self) -> Result<()> {
        let after = self.file.metadata().map_err(input_io)?;
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            (self.initial.ctime(), self.initial.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
        };
        #[cfg(not(unix))]
        let changed = false;
        if changed || self.initial.len() != after.len() || self.initial.modified().map_err(input_io)? != after.modified().map_err(input_io)? {
            return Err(EconError::InvalidInput("BACKTEST_INPUT_CHANGED during decode".into()));
        }
        Ok(())
    }

    fn fingerprint(&self) -> Result<String> {
        use std::io::Read;
        let mut reader = self.file()?;
        let mut sha = myrmeon_core::sha256::Sha256::new();
        let mut buf = [0u8; 32768];
        loop {
            let len = reader.read(&mut buf).map_err(input_io)?;
            if len == 0 { break; }
            sha.update(&buf[..len]);
        }
        self.verify_unchanged()?;
        Ok(myrmeon_core::sha256::hex(&sha.finalize()))
    }
}

fn input_io(err: std::io::Error) -> EconError {
    EconError::InvalidInput(format!("historical input: {err}"))
}

fn feed_lines(input: &ReplayInput) -> Result<impl Iterator<Item=Result<String>>> {
    use std::io::BufRead;
    Ok(std::io::BufReader::new(input.reader()?).lines().map(|row| row.map_err(input_io)))
}

fn dataset_line(json_line: &str, index: usize) -> Result<Json> {
    Json::parse(json_line).map_err(|e| {
        EconError::InvalidJson(format!("historical feed row {} is invalid: {e}", index + 1))
    })
}

const SYNTHETIC_BOOK_KEYS: &[&str] = &["ts_ns", "bids", "asks", "last_price"];
// The observation decoder reads the same combined synthetic spot dataset: `bids`/`asks`
// are the book columns, not unknown fields for this declared view.
const SYNTHETIC_OBSERVATION_KEYS: &[&str] = &["ts_ns", "last_price", "bids", "asks"];
// Every column the b13 schema-2.5 engineering fixture records. "Unknown field" means a
// column outside the recorded format, not a column this decoder does not consume.
const B13_BOOK_KEYS: &[&str] = &[
    "instrument_id",
    "bids",
    "asks",
    "event_time",
    "received_at",
    "available_at",
    "quality",
    "schema_version",
    "source",
    "state_hash",
];
const B13_TIMING_KEYS: &[&str] = &[
    "available_at",
    "book_sha256",
    "event_final_update_id",
    "event_first_update_id",
    "event_raw_sha256",
    "event_time",
    "evidence_origin",
    "processing_completed_at",
    "received_at",
    "schema_version",
    "snapshot_last_update_id",
    "snapshot_raw_sha256",
    "stage",
    "timing_model",
];
const B13_FUNDING_KEYS: &[&str] = &[
    "profile",
    "symbol",
    "funding_time",
    "received_at",
    "available_at",
    "funding_rate",
    "next_funding_time",
    "funding_id",
    "evidence_origin",
    "mark_price",
    "schema_version",
    "source_event_id",
];

#[derive(Default)]
pub(crate) struct NativeRows {
    pub stats: DecodeStats,
    previous: Option<(i64, u64, u64)>,
    seen: Seen,
}

impl NativeRows {
    pub(crate) fn with_stats(stats: DecodeStats) -> Self {
        Self { stats, ..Self::default() }
    }

    pub fn consume(&mut self, feed: &HistoricalFeedConfig, row: &Json, index: usize) -> Result<Option<NormalizedMarketEvent>> {
        let event=NormalizedMarketEvent::from_json(row)?;
        let identity=&event.binding;
        if row.str_field("schema")? != "myrmeon-normalized-market-event/1" || row.str_field("digest")? != event.digest().hex()
            || row.int_field("source_sequence")? < 0 || row.int_field("source_generation")? < 0
            || identity.venue!=feed.binding.venue || identity.product!=feed.binding.product || identity.instrument!=feed.binding.instrument
            || identity.channel!=feed.binding.channel || event.kind!=identity.channel
            || event.schema_version!=feed.binding.schema_version || identity.schema_version!=feed.binding.schema_version
            || identity.authorized_scope!=feed.binding.authorized_scope || event.provenance!=feed.provenance || event.rules_version!=feed.rules_version
            || self.stats.source_clock.as_ref().is_some_and(|id|id!=&event.logical_time.timeline_id) {
            return Err(EconError::InvalidInput(format!("recorded source identity or digest mismatch on row {}",index+1)));
        }
        self.stats.note_row();
        let key = format!("{}:{}", event.source_generation, event.native_occurrence_id);
        let digest = Digest::of_json(row);
        match self.seen.insert(key, digest)? {
            Some(previous) if previous == digest => {
                self.stats.duplicates_dropped += 1;
                return Ok(None);
            }
            Some(_) => return Err(EconError::DuplicateConflict {
                key: format!("{}:{}:{}", feed.binding.alias, event.source_generation, event.native_occurrence_id),
            }),
            None => {}
        }
        let order=(event.available_at_ns,event.source_generation,event.source_sequence);
        if self.previous.is_some_and(|previous|order<previous) {
            return Err(EconError::InvalidInput(format!("historical source {} is not in availability order", feed.binding.alias)));
        }
        self.previous=Some(order);
        let known=event.to_json();
        let extra:Vec<String>=row.as_object().into_iter().flatten().filter(|(key,_)|known.get(key).is_none()).map(|(key,_)|key.clone()).collect();
        self.stats.note_unknown(&extra,event.available_at_ns);
        self.stats.source_clock.get_or_insert(event.logical_time.timeline_id.clone());
        event.validate()?;
        if event.available_at_ns<event.received_at_ns {
            return Err(EconError::InvalidInput("historical availability precedes receipt".into()));
        }
        validate_binding_fields(&event,&feed.binding)?;
        Ok(Some(event))
    }
}

/// Proof for the open producer-sequence interval between two projected rows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ArchiveProjection {
    pub previous_sequence: u64,
    pub last_omitted_book_sequence: Option<u64>,
}

#[derive(Default)]
struct RawProjectionCoverage {
    raw_position: Option<(String, i64)>,
    selected: Option<NormalizedMarketEvent>,
    last_sequence: u64,
    last_omitted_book_sequence: Option<u64>,
    covered: bool,
}

impl RawProjectionCoverage {
    fn observe_record(&mut self, record: &Json) {
        let session = record.str_field("raw_session").ok().filter(|session| !session.is_empty());
        let sequence = record.int_field("raw_seq").ok().filter(|sequence| *sequence > 0);
        self.covered &= self.raw_position.as_ref().zip(session.zip(sequence))
            .is_some_and(|((prior_session, prior_sequence), (session, sequence))|
                prior_session == session && prior_sequence.checked_add(1) == Some(sequence));
        self.raw_position = session.zip(sequence).map(|(session, sequence)| (session.to_owned(), sequence));
    }

    fn follows(&self, event: &NormalizedMarketEvent) -> bool {
        self.covered && self.selected.as_ref().is_some_and(|prior| {
            prior.source_generation == event.source_generation
                && producer_key(prior, Some(prior.logical_time.timeline_id.as_str()))
                    == producer_key(event, Some(event.logical_time.timeline_id.as_str()))
                && self.last_sequence.checked_add(1) == Some(event.source_sequence)
                && event.continuity.status != QualityStatus::Gap
        })
    }

    fn observe_omitted(&mut self, event: &NormalizedMarketEvent) {
        if self.selected.is_none() && event.continuity.status != QualityStatus::Gap {
            // Before the first row of this channel, another projected channel may
            // already hold the producer's baseline. The replay ladder must have
            // reached this anchor before it can apply the intervening proof.
            self.select(event);
            return;
        }
        self.covered = self.follows(event);
        self.last_sequence = event.source_sequence;
        if matches!(event.payload, MarketPayload::Book { .. }) {
            self.last_omitted_book_sequence = Some(event.source_sequence);
        }
    }

    fn select(&mut self, event: &NormalizedMarketEvent) -> Option<ArchiveProjection> {
        let proof = self.selected.as_ref().filter(|prior| {
            prior.source_sequence.checked_add(1).is_some_and(|next| next < event.source_sequence)
                && self.follows(event)
        }).map(|prior| ArchiveProjection {
            previous_sequence: prior.source_sequence,
            last_omitted_book_sequence: self.last_omitted_book_sequence,
        });
        self.selected = Some(event.clone());
        self.last_sequence = event.source_sequence;
        self.last_omitted_book_sequence = None;
        self.covered = self.raw_position.is_some();
        proof
    }
}

pub(crate) fn visit_native_text(
    feed: &HistoricalFeedConfig, reader_archive: bool,
    visit: impl FnMut(Json, NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    let input = crate::market_adapter::open_market_archive(&feed.path).map_err(input_io)?;
    visit_native_reader(feed, reader_archive, input, DecodeStats::default(), visit)
}

fn visit_native_reader(feed: &HistoricalFeedConfig, reader_archive: bool, input: impl std::io::Read,
    stats: DecodeStats, mut visit: impl FnMut(Json, NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    use std::io::{BufRead, BufReader};
    let reader = BufReader::new(input);
    let mut rows = NativeRows::with_stats(stats);
    let mut coverage = RawProjectionCoverage::default();
    for (index, line) in reader.lines().enumerate() {
        let line = line.map_err(|error| EconError::InvalidInput(error.to_string()))?;
        if line.trim().is_empty() {
            rows.stats.skipped_blank_lines += 1;
            continue;
        }
        let doc = dataset_line(&line, index)?;
        let row = if reader_archive || (feed.binding.channel == ChannelKind::Custom
            && doc.str_field("schema")? == "myrmeon-raw-market-event/1") {
            coverage.observe_record(&doc);
            match doc.str_field("schema")? {
                "myrmeon-raw-wire/1" => continue,
                // A real REST depth-refresh maintenance record: it documents an actual
                // snapshot/takeover but is not a market event and never becomes Replay input.
                "myrmeon-raw-depth-refresh/1" => {
                    let takeover = parse_depth_takeover(&doc)?;
                    if takeover.venue == feed.binding.venue.as_str()
                        && takeover.product == feed.binding.product
                        && takeover.instrument == feed.binding.instrument.as_str()
                        && matches!(feed.binding.channel, ChannelKind::BookDelta | ChannelKind::BookSnapshot)
                    {
                        rows.stats.takeovers.push(takeover);
                    }
                    continue;
                }
                "myrmeon-raw-feed-error/1" | "myrmeon-raw-feed-reconnect/1" => return Err(
                    EconError::InvalidInput("Reader segment contains a feed interruption; normalize contiguous intervals separately".into())
                ),
                "myrmeon-raw-market-event/1" => {}
                _ => return Err(EconError::InvalidInput("unexpected typed Reader archive record".into())),
            }
            let row = doc.get("event").ok_or_else(|| EconError::InvalidInput("missing Reader archive event".into()))?;
            if row.str_field("digest")? != doc.str_field("event_digest")? {
                return Err(EconError::InvalidInput("Reader archive event digest mismatch".into()));
            }
            let binding = SourceBinding::from_json(row.get("binding").ok_or_else(|| EconError::InvalidInput("missing Reader archive binding".into()))?)?;
            if binding.channel != feed.binding.channel || binding.venue != feed.binding.venue
                || binding.product != feed.binding.product || binding.instrument != feed.binding.instrument
            {
                let event = NormalizedMarketEvent::from_json(row)?;
                event.validate()?;
                if row.str_field("schema")? != "myrmeon-normalized-market-event/1"
                    || row.str_field("digest")? != event.digest().hex()
                    || event.kind != event.binding.channel || event.schema_version != event.binding.schema_version
                    || row.int_field("source_sequence")? < 0 || row.int_field("source_generation")? < 0
                {
                    return Err(EconError::InvalidInput("invalid omitted Reader event identity or digest".into()));
                }
                coverage.observe_omitted(&event);
                continue;
            }
            row
        } else {
            &doc
        };
        if let Some(event) = rows.consume(feed, row, index)? {
            let proof = if reader_archive { coverage.select(&event) } else { None };
            visit(row.clone(), event, proof)?;
        }
    }
    Ok(rows.stats)
}

fn decode_native_events(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    window: Option<ReplayRowWindow>,
    stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    let project = |_row, mut event: NormalizedMarketEvent, proof| {
        event.binding=feed.binding.clone();
        // Replay dispatch uses visibility after verifying the producer identity and clock.
        event.logical_time=LogicalTime::new(timeline.clone(),event.available_at_ns);
        emit(event, proof)
    };
    let mut stats=if feed.format==HistoricalFormat::NormalizedMarketEventParquet {
        crate::historical_parquet::visit_file_with_stats(feed, input.file()?, window, stats, project)?
    } else if feed.format==HistoricalFormat::NormalizedMarketEventJsonl {
        // C2 unindexed JSONL: fold the mandatory whole-file identity fingerprint into the
        // single forward decode pass. A short physical read falls back to the separate
        // fingerprint pass (two records) instead of claiming a wrong identity.
        let (reader, fold) = input.folded_reader()?;
        let mut decode_stats = visit_native_reader(feed, false, reader, stats, project)?;
        match input.folded_identity(&fold)? {
            Some((identity, physical, decoded)) => {
                decode_stats.sequential_passes = 1;
                decode_stats.bytes_identity_read = physical;
                decode_stats.bytes_decoded = Some(decoded);
                decode_stats.identity_sha256 = Some(identity);
            }
            None => {
                decode_stats.sequential_passes = 2;
                decode_stats.bytes_identity_read = input.initial.len();
                decode_stats.identity_sha256 = Some(input.fingerprint()?);
            }
        }
        decode_stats
    } else {
        visit_native_reader(feed, false, input.reader()?, stats, project)?
    };
    if stats.decoded_rows == 0 {
        stats.decoded_rows = stats.input_rows_total;
    }
    Ok(stats)
}

// Both synthetic projections use the data-row ordinal for identity. The physical
// line index belongs only to parse diagnostics, never to book continuity.
fn decode_synthetic_book(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    delay_ns: i64,
    mut stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    for (index, line) in feed_lines(input)?.enumerate() {
        let line=line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            stats.skipped_blank_lines += 1;
            continue;
        }
        stats.note_row();
        let row = dataset_line(&line, index)?;
        let occurred = row.int_field("ts_ns")?;
        let visible = occurred.checked_add(delay_ns).ok_or(EconError::Overflow("synthetic book visibility"))?;
        stats.note_unknown(&unknown_keys(&row, SYNTHETIC_BOOK_KEYS), visible);
        let bids = parse_levels_bid_ask(
            row.get("bids")
                .ok_or_else(|| EconError::InvalidJson("synthetic row lacks bids".into()))?,
            "price",
            "qty",
        )?;
        let asks = parse_levels_bid_ask(
            row.get("asks")
                .ok_or_else(|| EconError::InvalidJson("synthetic row lacks asks".into()))?,
            "price",
            "qty",
        )?;
        validate_book_levels(&bids, &asks)?;
        let sequence = stats.input_rows_total;

        emit(synthesize_event(
            &feed.binding,
            MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids,
                asks,
                update_id: Some(sequence),
            },
            occurred,
            visible,
            visible,
            sequence,
            1,
            format!("{}:1:{}", feed.binding.alias, sequence),
            timeline,
            &feed.provenance,
            &feed.rules_version,
            Continuity::complete(),
        )?, None)?;
    }
    Ok(stats)
}

fn decode_synthetic_observation(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    delay_ns: i64,
    mut stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    for (index, line) in feed_lines(input)?.enumerate() {
        let line=line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            stats.skipped_blank_lines += 1;
            continue;
        }
        stats.note_row();
        let row = dataset_line(&line, index)?;
        let occurred = row.int_field("ts_ns")?;
        let visible = occurred.checked_add(delay_ns).ok_or(EconError::Overflow("synthetic observation visibility"))?;
        stats.note_unknown(&unknown_keys(&row, SYNTHETIC_OBSERVATION_KEYS), visible);
        let close = Price::parse(row.str_field("last_price")?)?;
        let sequence = stats.input_rows_total;

        emit(synthesize_event(
            &feed.binding,
            MarketPayload::Observation {
                close,
                volume: None,
            },
            occurred,
            visible,
            visible,
            sequence,
            1,
            format!("{}:1:{}", feed.binding.alias, sequence),
            timeline,
            &feed.provenance,
            &feed.rules_version,
            Continuity::complete(),
        )?, None)?;
    }
    Ok(stats)
}

fn b13_spot_rules(document: &Json, binding: &SourceBinding) -> Result<SymbolRules> {
    let instrument = document.get("instrument")
        .ok_or_else(|| EconError::InvalidJson("b13 dataset lacks instrument".into()))?;
    let asset = |name| instrument.str_field(name)?.strip_prefix("binance:")
        .filter(|asset| !asset.is_empty())
        .ok_or_else(|| EconError::InvalidInput(format!("b13 invalid Binance asset in {name}")));
    let base = asset("position_asset_id")?;
    let quote = asset("quote_asset_id")?;
    let symbol = format!("{base}{quote}");
    let id = instrument.str_field("instrument_id")?;
    let mut id_parts = id.rsplit(':');
    if binding.product != Product::Spot || binding.venue.as_str() != "binance-spot"
        || binding.instrument.as_str() != symbol || id_parts.next() != Some(symbol.as_str())
        || id_parts.next() != Some("binance")
        || base == quote || instrument.str_field("product_type")? != "spot_pair"
        || instrument.str_field("quantity_unit")? != base
        || instrument.str_field("price_unit")? != format!("binance:{quote}/{base}")
    {
        return Err(EconError::InvalidInput(format!(
            "b13 instrument/units {id} {base}/{quote} do not match {} {} {}",
            binding.venue.as_str(), binding.product.as_str(), binding.instrument.as_str()
        )));
    }
    let field = |name: &str, allow_zero: bool| -> Result<String> {
        let value = Cash::parse(instrument.str_field(name)?)?;
        if value.raw() < 0 || !allow_zero && value.raw() == 0 {
            return Err(EconError::InvalidInput(format!("invalid b13 order filter {name}")));
        }
        Ok(value.to_canonical())
    };
    let tick = field("price_tick", false)?;
    let step = field("quantity_step", false)?;
    if let Some(sessions) = document.get("sessions") {
        for session in sessions.as_array()
            .ok_or_else(|| EconError::InvalidJson("b13 sessions must be an array".into()))? {
            if session.str_field("symbol")? != symbol || session.str_field("instrument_id")? != id
                || session.str_field("base_asset_id")? != instrument.str_field("position_asset_id")?
                || session.str_field("quote_asset_id")? != instrument.str_field("quote_asset_id")?
                || Cash::parse(session.str_field("price_tick")?)?.to_canonical() != tick
                || Cash::parse(session.str_field("quantity_step")?)?.to_canonical() != step
            {
                return Err(EconError::InvalidInput("b13 session instrument or grid mismatch".into()));
            }
        }
    }
    Ok(SymbolRules {
        symbol, status: "RECORDED".into(), base_asset: base.into(), quote_asset: quote.into(),
        price_tick: Some(tick), qty_step: Some(step), min_qty: Some(field("minimum_quantity", true)?),
        min_notional: Some(field("minimum_notional", true)?), max_qty: None,
    })
}

/// Each B13 book is an absolute image after a Spot diff. Its seed is repeated
/// in timings and is not a new liquidity baseline on every row.
#[derive(Clone, Copy)]
struct B13DepthBatch {
    snapshot: Option<u64>,
    first: Option<u64>,
    last: Option<u64>,
}

impl B13DepthBatch {
    fn from_timing(timing: &Json) -> Self {
        // Normalized event and spool IDs must round-trip through signed JSON integers.
        let id = |key: &str| {
            let value = timing.get(key)?;
            let number = value.as_i64().or_else(|| {
                let text = value.as_str()?;
                if !text.bytes().all(|b| b.is_ascii_digit()) { return None; }
                text.parse::<i64>().ok()
            })?;
            u64::try_from(number).ok()
        };
        Self {
            snapshot: id("snapshot_last_update_id"),
            first: id("event_first_update_id"),
            last: id("event_final_update_id"),
        }
    }

    fn occurrence(self, alias: &str, timing: &Json) -> String {
        let id = |value: Option<u64>| value.map_or_else(|| "?".into(), |n| n.to_string());
        let raw = timing.str_field("event_raw_sha256").map(str::to_owned)
            .unwrap_or_else(|_| Digest::of_json(timing).hex());
        format!("{alias}:diff:{raw}:snapshot:{}:range:{}-{}", id(self.snapshot), id(self.first), id(self.last))
    }
}

#[derive(Default)]
struct B13DepthBridge {
    snapshot: Option<u64>,
    boundary: Option<u64>,
    fenced: bool,
}

impl B13DepthBridge {
    fn classify(&self, batch: B13DepthBatch) -> (crate::market_adapter::DepthBridgeStep, Option<ArchiveProjection>) {
        use crate::market_adapter::{depth_bridge_step, DepthBridgeStep, WireProtocol};
        let (Some(snapshot), Some(first), Some(last)) = (batch.snapshot, batch.first, batch.last) else {
            return (DepthBridgeStep::Gap("b13 missing or invalid depth proof"), None);
        };
        if first > last {
            return (DepthBridgeStep::Gap("b13 inverted depth range"), None);
        }
        let bridge = |anchor, initial| {
            depth_bridge_step(WireProtocol::BinanceSpot, anchor, initial, first, last, None)
        };
        let prior = bridge(self.boundary, false);
        if matches!(prior, DepthBridgeStep::Duplicate) {
            return (DepthBridgeStep::Duplicate, None);
        }
        let fresh_seed = self.snapshot != Some(snapshot);
        if self.snapshot.is_some_and(|old| snapshot < old)
            || self.fenced && (!fresh_seed || self.boundary.is_some_and(|id| snapshot < id))
        {
            return (DepthBridgeStep::Gap("b13 fresh depth snapshot required"), None);
        }
        if fresh_seed {
            // A reconnect must prove its own first diff even if the prior
            // connection would have covered the same range.
            match bridge(Some(snapshot), true) {
                DepthBridgeStep::Apply => {}
                other => return (other, None),
            }
        } else if !matches!(prior, DepthBridgeStep::Apply) {
            return (prior, None);
        }
        // Only a range spanning the previous cursor proves the open interval.
        // A newer seed beyond a genuine gap can rebase, but cannot erase the break.
        let proof = self.boundary.filter(|&id| !self.fenced
            && matches!(prior, DepthBridgeStep::Apply) && last > id + 1)
            .map(|previous_sequence| ArchiveProjection { previous_sequence, last_omitted_book_sequence: None });
        (DepthBridgeStep::Apply, proof)
    }
}

// Overlapping deliveries can describe different ranges ending at the same
// update. Their absolute books must agree. A raw event also binds the diff
// range and exchange time, independently of a reconnect's seed or receipt.
fn b13_repeated_book(seen: &mut Seen, event: &NormalizedMarketEvent) -> Result<bool> {
    let mut check = |key: String, digest: Digest| match seen.insert(key.clone(), digest)? {
        Some(old) if old != digest => Err(EconError::DuplicateConflict { key }),
        Some(_) => Ok(true),
        None => Ok(false),
    };
    let (raw, range) = event.native_occurrence_id.rsplit_once(":snapshot:")
        .and_then(|(raw, evidence)| Some((raw, evidence.split_once(":range:")?.1)))
        .ok_or(EconError::Conflict { what: "missing B13 occurrence evidence" })?;
    let book = Digest::of_json(&event.payload.to_json());
    let diff = Json::array(vec![Json::str(range), Json::str(book.hex()),
        event.occurred_at_ns.map_or(Json::Null, Json::int)]);
    let repeated = check(format!("b13-raw:{raw}"), Digest::of_json(&diff))?;
    let MarketPayload::Book { update_id: Some(last), .. } = &event.payload else { return Ok(repeated); };
    check(format!("b13-book:{}:{last}", event.binding.alias), book)
}

fn decode_b13_binance_dataset(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    mut stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<(DecodeStats, SymbolRules)> {
    let text = std::io::read_to_string(input.reader()?).map_err(input_io)?;
    let document = Json::parse(&text)?;
    let rules = b13_spot_rules(&document, &feed.binding)?;
    let books = document
        .get("books")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("b13 dataset lacks books".into()))?;
    let timings = document
        .get("timings")
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson("b13 dataset lacks timings".into()))?;
    if books.len() != timings.len() {
        return Err(EconError::InvalidInput(
            "b13 dataset book/timing row counts differ".into(),
        ));
    }

    stats.input_rows_total = books.len() as u64;
    let instrument = document
        .get("instrument")
        .ok_or_else(|| EconError::InvalidJson("b13 dataset lacks instrument".into()))?;
    let dataset_instrument = instrument.str_field("instrument_id")?;
    if let Some(expected) = &feed.dataset_instrument {
        if expected != dataset_instrument {
            return Err(EconError::InvalidInput(format!(
                "b13 dataset instrument {dataset_instrument} does not match declared {expected}"
            )));
        }
    }
    let rules_version = instrument.str_field("rules_version")?;
    if rules_version != feed.rules_version {
        return Err(EconError::InvalidInput("b13 instrument rules_version differs from the declared source".into()));
    }
    let evidence_origin = document
        .get("evidence_origin")
        .and_then(Json::as_str)
        .unwrap_or("UNRECORDED");
    if let Some(expected) = &feed.expected_evidence_origin {
        if expected != evidence_origin {
            return Err(EconError::InvalidInput(format!(
                "b13 dataset evidence origin {evidence_origin} does not match declared {expected}"
            )));
        }
    }
    let mut bridge = B13DepthBridge::default();
    let mut seen = Seen::default();
    for (book, timing) in books.iter().zip(timings) {
        if book.str_field("instrument_id")? != dataset_instrument {
            return Err(EconError::InvalidInput(
                "b13 dataset book instrument mismatch".into(),
            ));
        }
        let bids = parse_levels_bid_ask(
            book.get("bids")
                .ok_or_else(|| EconError::InvalidJson("b13 book lacks bids".into()))?,
            "price",
            "quantity",
        )?;
        let asks = parse_levels_bid_ask(
            book.get("asks")
                .ok_or_else(|| EconError::InvalidJson("b13 book lacks asks".into()))?,
            "price",
            "quantity",
        )?;
        validate_book_levels(&bids, &asks)?;
        let occurred = parse_utc_ns(book.str_field("event_time")?)?;
        let received = parse_utc_ns(book.str_field("received_at")?)?;
        let available = parse_utc_ns(
            book.get("available_at")
                .and_then(Json::as_str)
                .or_else(|| timing.get("available_at").and_then(Json::as_str))
                .ok_or_else(|| EconError::InvalidJson("b13 book lacks available_at".into()))?,
        )?;
        let mut unknown=unknown_keys(book,B13_BOOK_KEYS);
        unknown.extend(unknown_keys(timing,B13_TIMING_KEYS));
        stats.note_unknown(&unknown,available);
        let batch = B13DepthBatch::from_timing(timing);
        let quality = book.get("quality").and_then(Json::as_str).unwrap_or("unknown");
        // A gap with no final ID cannot advance the cursor. Keep update_id
        // absent and report the last known boundary (zero before any evidence).
        let boundary = bridge.boundary.max(batch.last);
        let provenance = format!("b13:{dataset_instrument}:{evidence_origin}");
        let mut event = synthesize_event(
            &feed.binding,
            MarketPayload::Book {
                image: None,
                is_snapshot: true,
                bids,
                asks,
                update_id: batch.last,
            },
            occurred,
            received,
            available,
            boundary.unwrap_or_default(),
            1,
            batch.occurrence(&feed.binding.alias, timing),
            timeline,
            &provenance,
            rules_version,
            continuity_for_quality(quality),
        )?;
        b13_repeated_book(&mut seen, &event)?;
        let (step, proof) = bridge.classify(batch);
        match step {
            crate::market_adapter::DepthBridgeStep::Duplicate => {
                stats.duplicates_dropped += 1;
                continue;
            }
            crate::market_adapter::DepthBridgeStep::Gap(reason) => {
                event.continuity = Continuity { status: QualityStatus::Gap, reason: reason.into() };
            }
            crate::market_adapter::DepthBridgeStep::Apply => {}
        }
        bridge.fenced = event.continuity.status == QualityStatus::Gap;
        bridge.snapshot = bridge.snapshot.max(batch.snapshot);
        bridge.boundary = boundary;
        emit(event, proof)?;
    }
    Ok((stats, rules))
}

fn decode_b13_funding_observations(
    feed: &HistoricalFeedConfig,
    input: &ReplayInput,
    timeline: &TimelineId,
    mut stats: DecodeStats,
    mut emit: impl FnMut(NormalizedMarketEvent, Option<ArchiveProjection>) -> Result<()>,
) -> Result<DecodeStats> {
    for (index, line) in feed_lines(input)?.enumerate() {
        let line=line?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            stats.skipped_blank_lines += 1;
            continue;
        }
        stats.note_row();
        let row = dataset_line(&line, index)?;
        let profile = row.str_field("profile")?;
        if !matches!(
            profile,
            "usdm-funding-observation/2" | "usdm-funding-stream/1"
        ) {
            return Err(EconError::Unsupported(
                "funding observation profile is not b13 usdm funding",
            )
            .into());
        }
        // The engineering observation identifies the symbol in SYMBOL:timestamp.
        // Stream exports can supply it explicitly. Check every available identity.
        let explicit_symbol = row.get("symbol").map(|_| row.str_field("symbol")).transpose()?;
        let mut symbols = ["funding_id", "source_event_id"].into_iter().filter_map(|field| {
            let (symbol, timestamp) = row.get(field)?.as_str()?.split_once(':')?;
            timestamp.parse::<i64>().ok().map(|_| symbol)
        }).chain(explicit_symbol).peekable();
        if feed.binding.product != Product::Perpetual
            || !matches!(feed.binding.venue.as_str(), "binance-perp" | "binance-usdm")
            || symbols.peek().is_none() || symbols.any(|symbol| symbol != feed.binding.instrument.as_str())
        {
            return Err(EconError::InvalidInput("b13 funding instrument does not match the recorded USD-M source".into()));
        }
        let occurred = parse_utc_ns(row.str_field("funding_time")?)?;
        let received = parse_utc_ns(row.str_field("received_at")?)?;
        let available = parse_utc_ns(row.str_field("available_at")?)?;
        stats.note_unknown(&unknown_keys(&row, B13_FUNDING_KEYS),available);
        let rate = Cash::parse(row.str_field("funding_rate")?)?;
        let next_funding_ns = match row.get("next_funding_time") {
            Some(Json::Str(text)) => Some(parse_utc_ns(text)?),
            _ => None,
        };
        let occurrence = row
            .get("funding_id")
            .and_then(Json::as_str)
            .map(|v| v.to_string())
            .unwrap_or_else(|| format!("{}:funding:{index}", feed.binding.alias));

        emit(synthesize_event(
            &feed.binding,
            MarketPayload::PerpFunding {
                rate,
                next_funding_ns,
            },
            occurred,
            received,
            available,
            (index + 1) as u64,
            1,
            occurrence,
            timeline,
            &feed.provenance,
            &feed.rules_version,
            Continuity::complete(),
        )?, None)?;
    }
    Ok(stats)
}

fn capability_for(feed: &HistoricalFeedConfig, supports_history: bool) -> AdapterCapability {
    AdapterCapability {
        venue: feed.binding.venue.clone(),
        product: feed.binding.product,
        channels: vec![feed.binding.channel],
        max_depth: feed.binding.required_depth,
        supports_history,
        schema_version: feed.binding.schema_version.clone(),
    }
}

// ---------------------------------------------------------------------------
// Loaded feed adapters
// ---------------------------------------------------------------------------

/// A fully decoded historical source. Implements the shared [`HistoricalMarketAdapter`]
/// boundary so replay consumes recorded history through the same typed interface.
#[derive(Debug)]
pub struct LoadedHistoricalAdapter {
    archive_projections: BTreeMap<(u64, u64), ArchiveProjection>,
    takeovers: Vec<RawDepthTakeover>,
    feed: HistoricalFeedConfig,
    recorded_clock: Option<TimelineId>,
    symbol_rules: Option<SymbolRules>,
    capability: AdapterCapability,
    events: Vec<NormalizedMarketEvent>,
    spool: Option<EventSpool>,
    merge_first: i64,
    quality: SourceDataQuality,
    standalone_quality: std::sync::OnceLock<SourceDataQuality>,
    /// Exact per-source input I/O accounting (identity/decoded bytes, passes, row groups).
    io_accounting: Json,
    cursor: usize,
    rank: u16,
}

impl LoadedHistoricalAdapter {
    pub fn load(feed: HistoricalFeedConfig, timeline: &TimelineId, rank: u16) -> Result<Self> {
        Self::load_with_options(feed, HistoricalFeedOptions::default(), timeline, rank)
    }

    /// Load a source with explicit replay options (declared cadence + optional logical-time
    /// rebase). Both are reported in the resulting data-quality metadata.
    pub fn load_with_options(
        feed: HistoricalFeedConfig,
        options: HistoricalFeedOptions,
        timeline: &TimelineId,
        rank: u16,
    ) -> Result<Self> {
        Self::load_inner(feed, options, timeline, rank, false, None, false)
    }

    fn load_inner(
        feed: HistoricalFeedConfig,
        options: HistoricalFeedOptions,
        timeline: &TimelineId,
        rank: u16,
        spooled: bool,
        stream_window: Option<(i64, i64)>,
        isolated_non_book_source: bool,
    ) -> Result<Self> {
        feed.binding.validate()?;
        let delay = options.archive_visibility_delay_ns.unwrap_or(0);
        if delay < 0 {
            return Err(EconError::InvalidInput("archive_visibility_delay_ns must be nonnegative".into()));
        }
        let modeled = match feed.format {
            HistoricalFormat::SyntheticSpotBookJsonl | HistoricalFormat::SyntheticSpotObservationJsonl
            | HistoricalFormat::BinanceIndividualTradeZip | HistoricalFormat::BinanceAggregateTradeZip => true,
            HistoricalFormat::B13BinanceBookDataset | HistoricalFormat::B13FundingObservationJsonl
            | HistoricalFormat::NormalizedMarketEventJsonl | HistoricalFormat::NormalizedMarketEventParquet => {
                if delay != 0 {
                    return Err(EconError::InvalidInput(format!(
                        "{} has recorded receipt and availability clocks and does not support nonzero archive_visibility_delay_ns",
                        feed.format.as_str()
                    )));
                }
                false
            }
        };
        let input = ReplayInput::open(&feed.path)?;
        let mut symbol_rules = None;
        let mut events = Vec::new();
        let mut spool = spooled.then(SpoolWriter::create).transpose()?;
        let mut archive_projections = BTreeMap::new();
        let mut recorded_first = None;
        let mut previous: Option<NormalizedMarketEvent> = None;
        let mut shift_ns = 0;
        let mut event_count = 0;
        let mut measured_delay = None;
        let mut emit = |mut event: NormalizedMarketEvent, proof| -> Result<()> {
            // Validate the decoder's result before the separate uniform rebase.
            // The ZIP reader already applies its delay before archive selection.
            if modeled {
                measured_delay = event.occurred_at_ns.and_then(|at| event.available_at_ns.checked_sub(at));
                if measured_delay != Some(delay) || event.received_at_ns != event.available_at_ns {
                    return Err(EconError::Conflict { what: "modeled historical visibility differs from request" });
                }
            }
            if recorded_first.is_none() {
                recorded_first = Some(event.available_at_ns);
                if let Some(origin) = options.logical_time_origin_ns {
                    shift_ns = origin.checked_sub(event.available_at_ns)
                        .ok_or(EconError::Overflow("logical time rebase"))?;
                }
            }
            rebase_event(&mut event, shift_ns)?;
            let order = |event: &NormalizedMarketEvent| (event.available_at_ns, event.source_generation, event.source_sequence);
            if previous.as_ref().is_some_and(|previous| order(previous) > order(&event)) {
                return Err(EconError::InvalidInput(format!("historical source {} is not in availability order", feed.binding.alias)));
            }
            event_count += 1;
            previous = Some(event.clone());
            if let Some(spool) = &mut spool {
                spool.push(&event, proof)?;
            } else {
                if let Some(proof) = proof {
                    archive_projections.insert((event.source_generation, event.source_sequence), proof);
                }
                events.push(event);
            }
            Ok(())
        };
        let stats = DecodeStats {
            unknown_window: stream_window.map(|range| (range, options.logical_time_origin_ns)),
            suppress_unknown_history: spooled,
            ..Default::default()
        };
        let mut stats = match feed.format {
            HistoricalFormat::SyntheticSpotBookJsonl => {
                if feed.binding.channel != ChannelKind::BookSnapshot {
                    return Err(EconError::InvalidInput(
                        "synthetic book feed requires a BOOK_SNAPSHOT binding".into(),
                    ));
                }
                decode_synthetic_book(&feed, &input, timeline, delay, stats, &mut emit)?
            }
            HistoricalFormat::SyntheticSpotObservationJsonl => {
                if feed.binding.channel != ChannelKind::Observation {
                    return Err(EconError::InvalidInput(
                        "synthetic observation feed requires an OBSERVATION binding".into(),
                    ));
                }
                decode_synthetic_observation(&feed, &input, timeline, delay, stats, &mut emit)?
            }
            HistoricalFormat::B13BinanceBookDataset => {
                if feed.binding.channel != ChannelKind::BookSnapshot {
                    return Err(EconError::InvalidInput(
                        "b13 book dataset feed requires a BOOK_SNAPSHOT binding".into(),
                    ));
                }
                let (stats, rules) = decode_b13_binance_dataset(&feed, &input, timeline, stats, &mut emit)?;
                symbol_rules = Some(rules);
                stats
            }
            HistoricalFormat::B13FundingObservationJsonl => {
                if feed.binding.channel != ChannelKind::PerpFunding {
                    return Err(EconError::InvalidInput(
                        "b13 funding feed requires a PERP_FUNDING binding".into(),
                    ));
                }
                decode_b13_funding_observations(&feed, &input, timeline, stats, &mut emit)?
            }
            HistoricalFormat::NormalizedMarketEventJsonl | HistoricalFormat::NormalizedMarketEventParquet => {
                let parquet_window = if spooled {
                    stream_window.filter(|_| options.logical_time_origin_ns.is_none())
                } else {
                    options.archive_visibility_window
                }.map(|(start, end)| ReplayRowWindow { start, end, isolated_non_book_source });
                decode_native_events(&feed, &input, timeline, parquet_window, stats, &mut emit)?
            }
            HistoricalFormat::BinanceIndividualTradeZip | HistoricalFormat::BinanceAggregateTradeZip =>
                binance_trade::decode(&feed, &input, timeline, &options, stats, &mut emit)?,
        };
        // Every source needs an exact identity fingerprint. Native JSONL folds it into the
        // forward decode; the other formats use the historical separate fingerprint pass.
        if stats.sequential_passes == 0 {
            stats.sequential_passes = 2;
            stats.bytes_identity_read = input.initial.len();
        }
        if stats.decoded_rows == 0 {
            stats.decoded_rows = stats.input_rows_total;
        }
        if event_count == 0 {
            return Err(EconError::InvalidInput(format!(
                "historical source {} contains no events",
                feed.binding.alias
            )));
        }
        let recorded_first = recorded_first.expect("decoded at least one event");
        let first = recorded_first.checked_add(shift_ns);
        let last = previous.map(|event| event.available_at_ns);
        for takeover in &mut stats.takeovers {
            // Alias is a replay binding, not the recorded producer identity. Validate
            // the immutable source before mapping the local alias and clock together.
            if takeover.venue != feed.binding.venue.as_str() || takeover.instrument != feed.binding.instrument.as_str()
                || takeover.product != feed.binding.product || takeover.authorized_scope != feed.binding.authorized_scope
                || takeover.provenance != feed.provenance || takeover.schema_version != feed.binding.schema_version
                || takeover.rules_version != feed.rules_version
                || !matches!(feed.binding.channel, ChannelKind::BookDelta | ChannelKind::BookSnapshot) {
                return Err(EconError::InvalidInput("recorded depth takeover source mismatch".into()));
            }
            takeover.alias = feed.binding.alias.clone();
            takeover.takeover_visible_at_ns = takeover.takeover_visible_at_ns.checked_add(shift_ns)
                .ok_or(EconError::Overflow("rebased depth takeover availability"))?;
            takeover.rest_snapshot_received_at_ns = takeover.rest_snapshot_received_at_ns.checked_add(shift_ns)
                .ok_or(EconError::Overflow("rebased depth takeover REST receipt"))?;
        }
        let recorded_first = stats.archive_bounds.map_or(recorded_first, |bounds| bounds.0);
        let capability = capability_for(&feed, true);
        if !capability.supports(feed.binding.channel, feed.binding.required_depth) {
            return Err(EconError::InvalidInput(
                "historical capability does not cover the declared channel/depth".into(),
            ));
        }
        let mut quality = analyze_source_quality(
            &feed,
            &options,
            &stats,
            recorded_first,
            shift_ns,
            first,
            last,
            event_count,
        );
        quality.archive_visibility_delay_ns = measured_delay;
        quality.input_sha256 = match stats.identity_sha256.take() {
            Some(identity) => identity,
            None => input.fingerprint()?,
        };
        // Exact input I/O accounting for the T14 acceptance: identity bytes are always the
        // whole file, decoded bytes/rows are what the decoder actually consumed, and the
        // pass count states whether the fingerprint was folded into the active decode.
        let io_accounting = Json::object()
            .set("bytes_identity_read", Json::int(stats.bytes_identity_read as i64))
            .set(
                "bytes_decoded",
                stats.bytes_decoded.map_or(Json::Null, |bytes| Json::int(bytes as i64)),
            )
            .set("sequential_passes", Json::int(stats.sequential_passes as i64))
            .set("decoded_rows", Json::int(stats.decoded_rows as i64))
            .set(
                "row_groups_total",
                stats.row_groups_total.map_or(Json::Null, |groups| Json::int(groups as i64)),
            )
            .set(
                "row_groups_decoded",
                stats.row_groups_decoded.map_or(Json::Null, |groups| Json::int(groups as i64)),
            )
            .set(
                "rows_total_in_file",
                stats.rows_total_in_file.map_or(Json::Null, |rows| Json::int(rows as i64)),
            )
            .set(
                "decoding_scope",
                stats.decoding_scope.clone().map_or(Json::Null, Json::str),
            );
        Ok(LoadedHistoricalAdapter {
            feed,
            recorded_clock: stats.source_clock,
            archive_projections,
            takeovers: stats.takeovers,
            symbol_rules,
            capability,
            events,
            spool: spool.map(SpoolWriter::finish).transpose()?,
            merge_first: if stats.decoding_scope.as_ref().is_some_and(|scope| scope.contains("LEADING")) {
                stats.archive_bounds.expect("pruned archive bounds").0
            } else {
                first.expect("checked rebase of first event")
            },
            quality,
            io_accounting,
            standalone_quality: Default::default(),
            cursor: 0,
            rank,
        })
    }

    pub fn feed(&self) -> &HistoricalFeedConfig {
        &self.feed
    }

    pub fn rank(&self) -> u16 {
        self.rank
    }

    pub fn events(&self) -> &[NormalizedMarketEvent] {
        &self.events
    }

    /// Explicit data-quality metadata of this recorded source.
    pub fn quality(&self) -> &SourceDataQuality {
        self.standalone_quality.get_or_init(|| {
            let mut quality = self.quality.clone();
            let mut view = ReplayMarketView::default();
            let mut ladders = RecordedLadders::new();
            let mut prior = None;
            for event in &self.events {
                let observation = view.apply_with_projection(event, &mut ladders, self.recorded_clock.as_ref().map(TimelineId::as_str), self.archive_projections.get(&(event.source_generation, event.source_sequence)).copied())
                    .unwrap_or(BookApplication { unknown: Some("INVALID_SOURCE_BOOK"), ..Default::default() });
                if observation.stale_generation {
                    continue;
                }
                observe_trade_continuity(&mut quality, prior, event);
                observe_event_quality(&mut quality, prior, event);
                quality.observe_book(observation, event.available_at_ns);
                prior = Some(event);
            }
            quality
        })
    }

    pub fn source_digest(&self) -> Digest {
        Digest::of_json(&Json::array(
            self.events.iter().map(NormalizedMarketEvent::to_json).collect(),
        ))
    }

    pub fn remaining(&self) -> usize {
        self.events.len().saturating_sub(self.cursor)
    }
}

impl HistoricalMarketAdapter for LoadedHistoricalAdapter {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }

    fn bindings(&self) -> Vec<SourceBinding> {
        vec![self.feed.binding.clone()]
    }

    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        let event = self.events.get(self.cursor).cloned();
        if event.is_some() {
            self.cursor += 1;
        }
        Ok(event)
    }
}

/// Deterministic k-way PIT merge of several historical adapters.
///
/// Availability comes first. At a tie a native producer's channels share its sequence
/// within a generation. Independent recorders use a stable identity tie-break and
/// expose the unrecoverable interleaving in the quality report.
pub struct MergedHistoricalAdapter {
    capability: AdapterCapability,
    sources: Vec<LoadedHistoricalAdapter>,
    remaining: Vec<MergeInput>,
    duplicates_dropped: u64,
    projection_groups: BTreeMap<String, String>,
    takeovers: Vec<RawDepthTakeover>,
}

struct MergeInput {
    resident: std::vec::IntoIter<NormalizedMarketEvent>,
    reader: Option<SpoolReader>,
    head: Option<RecordedEvent>,
}

impl MergeInput {
    fn new(source: &mut LoadedHistoricalAdapter) -> Result<Self> {
        let mut reader = source.spool.take().map(|spool| spool.read()).transpose()?;
        let head = reader.as_mut().map(SpoolReader::next).transpose()?.flatten();
        Ok(Self { resident: std::mem::take(&mut source.events).into_iter(), reader, head })
    }

    fn peek(&self) -> Option<&NormalizedMarketEvent> {
        self.head.as_ref().map(|row| &row.0).or_else(|| self.resident.as_slice().first())
    }

    fn next(&mut self, projections: &BTreeMap<(u64, u64), ArchiveProjection>) -> Result<Option<RecordedEvent>> {
        if let Some(reader) = &mut self.reader {
            let next = reader.next()?;
            if next.is_none() {
                self.reader = None;
            }
            return Ok(std::mem::replace(&mut self.head, next));
        }
        Ok(self.resident.next().map(|event| {
            let proof = projections.get(&(event.source_generation, event.source_sequence)).copied();
            (event, proof)
        }))
    }
}

impl MergedHistoricalAdapter {
    pub fn new(mut sources: Vec<LoadedHistoricalAdapter>) -> Result<MergedHistoricalAdapter> {
        if sources.is_empty() {
            return Err(EconError::InvalidInput(
                "historical replay requires at least one source".into(),
            ));
        }
        let first = sources[0].capability();
        let capability = AdapterCapability {
            venue: first.venue.clone(),
            product: first.product,
            channels: sources
                .iter()
                .flat_map(|source| source.capability().channels.clone())
                .collect(),
            max_depth: sources
                .iter()
                .map(|source| source.capability().max_depth)
                .max()
                .unwrap_or(0),
            supports_history: true,
            schema_version: first.schema_version.clone(),
        };
        let remaining = sources.iter_mut().map(MergeInput::new).collect::<Result<Vec<_>>>()?;
        // The two synthetic views can project different columns of the very same
        // recorded row. Their declared adapter ranks order those simultaneous
        // projections; a different file or a native producer receives no such rank.
        let mut projection_groups = BTreeMap::new();
        for source in &sources {
            if !matches!(source.feed.format, HistoricalFormat::SyntheticSpotBookJsonl | HistoricalFormat::SyntheticSpotObservationJsonl) { continue; }
            let feed = &source.feed;
            let peers: Vec<_> = sources.iter().filter(|source| {
                let candidate = &source.feed;
                matches!(candidate.format, HistoricalFormat::SyntheticSpotBookJsonl | HistoricalFormat::SyntheticSpotObservationJsonl)
                    && candidate.path == feed.path && candidate.provenance == feed.provenance
                    && candidate.binding.venue == feed.binding.venue && candidate.binding.product == feed.binding.product
                    && candidate.binding.instrument == feed.binding.instrument && candidate.binding.authorized_scope == feed.binding.authorized_scope
            }).collect();
            if peers.len() > 1 {
                let group = peers.iter().map(|peer| &peer.feed.binding.alias).min().unwrap();
                projection_groups.insert(feed.binding.alias.clone(), group.clone());
            }
        }
        Ok(MergedHistoricalAdapter {
            capability,
            takeovers: sources
                .iter_mut()
                .flat_map(|source| std::mem::take(&mut source.takeovers))
                .collect(),
            sources,
            remaining,
            duplicates_dropped: 0,
            projection_groups,
        })
    }

    pub fn duplicates_dropped(&self) -> u64 {
        self.duplicates_dropped
    }

    fn peek_index(&self) -> Option<usize> {
        self.remaining.iter().enumerate().filter_map(|(index, rows)| {
            let event = rows.peek()?;
            let mut producer = producer_key(event, self.sources[index].recorded_clock.as_ref().map(TimelineId::as_str));
            let mut projection_rank = 0;
            if let Some(group) = self.projection_groups.get(&event.binding.alias) {
                producer.6 = Some(group);
                projection_rank = self.sources[index].rank;
            }
            Some((index, (event.available_at_ns, producer, event.source_generation,
                event.source_sequence, projection_rank, event.binding.alias.as_str(), event.native_occurrence_id.as_str())))
        }).min_by_key(|(_, key)| *key).map(|(index, _)| index)
    }

    fn next_record(&mut self) -> Result<Option<(usize, RecordedEvent)>> {
        let Some(index) = self.peek_index() else { return Ok(None); };
        let record = self.remaining[index].next(&self.sources[index].archive_projections)?;
        Ok(record.map(|record| (index, record)))
    }
}

impl HistoricalMarketAdapter for MergedHistoricalAdapter {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }

    fn bindings(&self) -> Vec<SourceBinding> {
        self.sources
            .iter()
            .map(|source| source.feed.binding.clone())
            .collect()
    }

    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        Ok(self.next_record()?.map(|(_, (event, _))| event))
    }
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

/// The complete visible historical event stream, already PIT-ordered and de-duplicated.
#[derive(Debug, Clone)]
pub struct HistoricalEventStream {
    symbol_rules: BTreeMap<MarketKey, SymbolRules>,
    prior_market_events: Vec<NormalizedMarketEvent>,
    prior_spool: Option<EventSpool>,
    component_rows: Option<ComponentRows>,
    recorded_bounds: Vec<(String, i64, i64, String)>,
    recorded_first: i64,
    book_horizons: BTreeMap<MarketKey, i64>,
    prior_takeovers: Vec<RawDepthTakeover>,
    takeovers: Vec<RawDepthTakeover>,
    recorded_clocks: BTreeMap<String, TimelineId>,
    archive_projections: BTreeMap<String, BTreeMap<(u64, u64), ArchiveProjection>>,
    events: Vec<NormalizedMarketEvent>,
    book_observations: Vec<BookApplication>,
    bindings: Vec<SourceBinding>,
    /// Declared source rank per alias (audit/diagnostics only).
    #[allow(dead_code)]
    ranks: BTreeMap<String, u16>,
    duplicates_dropped: u64,
    quality: DataQualityReport,
}

#[derive(Debug, Clone)]
struct ComponentRows {
    spool: EventSpool,
    count: usize,
    first: i64,
    last: i64,
    ranks: BTreeMap<String, u16>,
    channels: BTreeMap<String, u64>,
    aliases: BTreeMap<String, u64>,
    digest: Digest,
    source_digests: Vec<(String, Digest)>,
}

fn canonical_array_row(sha: &mut myrmeon_core::sha256::Sha256, row: &[u8], delimiter: bool) {
    if delimiter {
        sha.update(b",");
    }
    sha.update(row);
}

fn canonical_array_rows(sha: &mut myrmeon_core::sha256::Sha256, rows: impl Iterator<Item = Json>) {
    for (index, row) in rows.enumerate() {
        canonical_array_row(sha, &row.canonical_bytes(), index > 0);
    }
}

struct ComponentRowsWriter {
    spool: SpoolWriter,
    count: usize,
    first: Option<i64>,
    last: i64,
    ranks: BTreeMap<String, u16>,
    channels: BTreeMap<String, u64>,
    aliases: BTreeMap<String, u64>,
    digest: myrmeon_core::sha256::Sha256,
    by_alias: BTreeMap<String, myrmeon_core::sha256::Sha256>,
}

impl ComponentRowsWriter {
    fn create(bindings: &[SourceBinding]) -> Result<Self> {
        let mut digest = myrmeon_core::sha256::Sha256::new();
        digest.update(br#"{"bindings":["#);
        canonical_array_rows(&mut digest, bindings.iter().map(SourceBinding::to_json));
        digest.update(br#"],"events":["#);
        Ok(Self {
            spool: SpoolWriter::create()?, count: 0, first: None, last: 0,
            ranks: BTreeMap::new(), channels: BTreeMap::new(), aliases: BTreeMap::new(),
            digest, by_alias: BTreeMap::new(),
        })
    }

    fn push(&mut self, event: &NormalizedMarketEvent, proof: Option<ArchiveProjection>) -> Result<()> {
        let row = event.to_json();
        let bytes = row.canonical_bytes();
        canonical_array_row(&mut self.digest, &bytes, self.count != 0);
        let next_rank = self.ranks.len().min(u16::MAX as usize) as u16;
        self.ranks.entry(event.binding.alias.clone()).or_insert(next_rank);
        *self.channels.entry(event.kind.as_str().into()).or_default() += 1;
        let alias_count = self.aliases.entry(event.binding.alias.clone()).or_default();
        let sha = self.by_alias.entry(event.binding.alias.clone()).or_insert_with(|| {
            let mut sha = myrmeon_core::sha256::Sha256::new();
            sha.update(b"[");
            sha
        });
        canonical_array_row(sha, &bytes, *alias_count != 0);
        *alias_count += 1;
        self.first.get_or_insert(event.available_at_ns);
        self.last = event.available_at_ns;
        self.count += 1;
        self.spool.push_row(row, &bytes, proof)
    }

    fn finish(mut self, takeovers: impl Iterator<Item = Json>) -> Result<ComponentRows> {
        self.digest.update(br#"],"takeovers":["#);
        canonical_array_rows(&mut self.digest, takeovers);
        self.digest.update(b"]}");
        let source_digests = self.by_alias.into_iter().map(|(alias, mut sha)| {
            sha.update(b"]");
            (alias, Digest::from_bytes(sha.finalize()))
        }).collect();
        Ok(ComponentRows {
            spool: self.spool.finish()?, count: self.count, first: self.first.unwrap_or(0),
            last: self.last, ranks: self.ranks, channels: self.channels, aliases: self.aliases,
            digest: Digest::from_bytes(self.digest.finalize()), source_digests,
        })
    }
}

impl HistoricalEventStream {
    fn archive_projection(&self, event: &NormalizedMarketEvent) -> Option<ArchiveProjection> {
        self.archive_projections.get(&event.binding.alias)?
            .get(&(event.source_generation, event.source_sequence)).copied()
    }

    /// Load every configured source and merge them in the frozen PIT order.
    pub fn load(feeds: &[HistoricalSource], timeline: &TimelineId) -> Result<HistoricalEventStream> {
        Self::load_with_options(feeds, timeline, &BTreeMap::new())
    }

    /// Load the stream with per-source replay options keyed by source alias (declared
    /// cadence / logical-time rebase). Sources without an entry use recorded timestamps and
    /// make no cadence claim.
    pub fn load_with_options(
        feeds: &[HistoricalSource],
        timeline: &TimelineId,
        options: &BTreeMap<String, HistoricalFeedOptions>,
    ) -> Result<HistoricalEventStream> {
        let mut adapters = Vec::with_capacity(feeds.len());
        for source in feeds {
            let feed_options = options
                .get(&source.feed.binding.alias)
                .cloned()
                .unwrap_or_default();
            adapters.push(LoadedHistoricalAdapter::load_with_options(
                source.feed.clone(),
                feed_options,
                timeline,
                source.source_rank,
            )?);
        }
        Self::from_adapters(adapters)
    }

    pub(crate) fn load_component(
        feeds: &[HistoricalSource],
        timeline: &TimelineId,
        options: &BTreeMap<String, HistoricalFeedOptions>,
        window: Option<(i64, i64)>,
    ) -> Result<Self> {
        if window.is_some_and(|(start, end)| start > end) {
            return Err(EconError::InvalidInput("invalid research visibility range".into()));
        }
        let mut adapters = Vec::with_capacity(feeds.len());
        for source in feeds {
            let feed_options = options.get(&source.feed.binding.alias).cloned().unwrap_or_default();
            let binding = &source.feed.binding;
            // A depth or trade event from the same producer can depend on omitted
            // sequence numbers. Keep the full prefix for all shared markets, books, and
            // trade channels that publish a last price into compact cuts.
            let isolated_non_book_source = !matches!(binding.channel,
                ChannelKind::BookDelta | ChannelKind::BookSnapshot | ChannelKind::Trade)
                && !feeds.iter().any(|other| {
                    !std::ptr::eq(other, source)
                        && other.feed.binding.venue == binding.venue
                        && other.feed.binding.product == binding.product
                        && other.feed.binding.instrument == binding.instrument
                });
            adapters.push(LoadedHistoricalAdapter::load_inner(
                source.feed.clone(), feed_options, timeline, source.source_rank, true, window, isolated_non_book_source,
            )?);
        }
        Self::merge_adapters(adapters, true, window)
    }

    pub fn from_adapters(adapters: Vec<LoadedHistoricalAdapter>) -> Result<HistoricalEventStream> {
        Self::merge_adapters(adapters, false, None)
    }

    fn merge_adapters(
        adapters: Vec<LoadedHistoricalAdapter>,
        spooled: bool,
        window: Option<(i64, i64)>,
    ) -> Result<Self> {
        let mut merged = MergedHistoricalAdapter::new(adapters)?;
        let mut symbol_rules = BTreeMap::new();
        for source in &merged.sources {
            if let Some(rules) = &source.symbol_rules {
                let binding = &source.feed.binding;
                let key = (binding.venue.as_str().to_owned(), binding.instrument.as_str().to_owned(), binding.product);
                if symbol_rules.insert(key, rules.clone()).as_ref().is_some_and(|known| known != rules) {
                    return Err(EconError::InvalidInput("conflicting recorded order filters for one market".into()));
                }
            }
        }
        let mut bindings = merged.bindings();
        bindings.sort_by(|left, right| left.alias.cmp(&right.alias));
        let ranks=merged.sources.iter().map(|s|(s.feed.binding.alias.clone(),s.rank)).collect();
        let recorded_clocks: BTreeMap<_, _> = merged.sources.iter().filter_map(|source|
            Some((source.feed.binding.alias.clone(), source.recorded_clock.clone()?))).collect();
        let mut duplicates_dropped: u64 = merged.sources.iter().map(|source| source.quality.duplicates_dropped).sum();
        let mut source_qualities: Vec<_> = merged.sources.iter().map(|source| source.quality.clone()).collect();
        let mut qualities: BTreeMap<_, _> = source_qualities.iter_mut().map(|quality|
            (quality.alias.clone(), quality)).collect();
        let mut duplicates_by_source = BTreeMap::<String, u64>::new();
        let mut alias_counts = BTreeMap::new();
        for binding in &bindings {
            *alias_counts.entry(binding.alias.clone()).or_insert(0usize) += 1;
        }
        let mut selected = window.map(|(start, end)| qualities.values().map(|source|
            (source.alias.clone(), Self::window_quality(source, start, end))).collect::<BTreeMap<_, _>>());
        let mut view = ReplayMarketView::default();
        let mut ladders = RecordedLadders::new();
        let mut takeovers = std::mem::take(&mut merged.takeovers);
        takeovers.sort_by(|left, right| {
            (left.takeover_visible_at_ns, left.raw_seq, left.alias.as_str(), left.snapshot_digest.as_str())
                .cmp(&(right.takeover_visible_at_ns, right.raw_seq, right.alias.as_str(), right.snapshot_digest.as_str()))
        });
        let mut seen_takeovers = BTreeMap::new();
        let mut unique_takeovers = Vec::with_capacity(takeovers.len());
        for takeover in takeovers {
            let clock = recorded_clocks.get(&takeover.alias).map(TimelineId::as_str);
            let key = ((takeover.venue.clone(), takeover.instrument.clone(), takeover.product,
                takeover.authorized_scope.clone(), takeover.provenance.clone(), takeover.schema_version.clone(),
                takeover.rules_version.clone(), clock.map(str::to_owned), clock.is_none().then(|| takeover.alias.clone())),
                takeover.generation, takeover.authority_source_sequence, takeover.snapshot_digest.clone(), takeover.raw_seq);
            // Alias is projected; all the other archived state must agree.
            let digest = Digest::of_json(&takeover.to_json().set("alias", Json::Null));
            match seen_takeovers.insert(key, digest) {
                Some(previous) if previous != digest => return Err(EconError::InvalidInput("conflicting depth takeover projections".into())),
                Some(_) => {},
                None => unique_takeovers.push(takeover),
            }
        }
        let mut takeovers = unique_takeovers;
        let mut pending_takeovers = takeovers.iter().peekable();
        let mut seen = Seen::default();
        let mut previous = None;
        let mut previous_by_alias = BTreeMap::new();
        let mut tie_counts = BTreeMap::<String, (u64, u64)>::new();
        let mut tied_start = 0;
        let mut ambiguous = false;
        let recorded_first = merged.sources.iter().map(|source| source.merge_first).min()
            .expect("merge requires sources");
        let mut stale_by_alias = BTreeMap::<String, i64>::new();
        let mut visible_events = 0;
        let mut selected_events = 0;
        let mut component_writer = spooled.then(|| ComponentRowsWriter::create(&bindings)).transpose()?;
        let mut book_horizons = BTreeMap::new();
        let mut events = Vec::new();
        let mut book_observations = Vec::new();
        let mut archive_projections = BTreeMap::<_, BTreeMap<_, _>>::new();
        let mut prior_writer = None::<SpoolWriter>;
        while let Some((index, (event, proof))) = merged.next_record()? {
            let source = &merged.sources[index];
            let alias = &event.binding.alias;
            // Native validation already proves unique occurrence identity per source.
            // Synthetic occurrences embed their line number and ZIP IDs are strictly monotone.
            if source.feed.format == HistoricalFormat::B13BinanceBookDataset {
                if alias_counts[alias] > 1 && b13_repeated_book(&mut seen, &event)? {
                    duplicates_dropped += 1;
                    *duplicates_by_source.entry(alias.clone()).or_default() += 1;
                    continue;
                }
            } else if alias_counts[alias] > 1 || source.feed.format == HistoricalFormat::B13FundingObservationJsonl {
                let identity = format!("{}:{}:{}:{}", alias, event.binding.channel.as_str(),
                    event.source_generation, event.native_occurrence_id);
                match seen.insert(identity.clone(), event.digest())? {
                    Some(previous) if previous == event.digest() => {
                        duplicates_dropped += 1;
                        *duplicates_by_source.entry(alias.clone()).or_default() += 1;
                        continue;
                    }
                    Some(_) => return Err(EconError::DuplicateConflict { key: identity }),
                    None => {}
                }
            }
            let time = event.available_at_ns;
            let clock = |alias: &str| recorded_clocks.get(alias).map(TimelineId::as_str);
            while pending_takeovers.peek().is_some_and(|t| t.takeover_visible_at_ns <= time) {
                let takeover = pending_takeovers.next().expect("peeked takeover");
                view.apply_takeover(takeover, &mut ladders, clock(&takeover.alias))?;
            }
            let observation = view.apply_with_projection(&event, &mut ladders, clock(alias), proof)?;
            // Only the merged scan sees the producer boundary across sibling
            // channels. Reject older generations before cadence, horizon, warm
            // prefix, scheduling or any execution state can observe their rows.
            if observation.stale_generation {
                *stale_by_alias.entry(alias.clone()).or_default() += 1;
                continue;
            }
            visible_events += 1;
            if matches!(event.binding.channel, ChannelKind::BookSnapshot | ChannelKind::BookDelta) {
                book_horizons.insert(ReplayMarketView::scope_key(&event), time);
            }
            let prior = previous_by_alias.insert(alias.clone(), event.clone());
            let quality = qualities.get_mut(alias).expect("loaded alias");
            observe_trade_continuity(quality, prior.as_ref(), &event);
            observe_event_quality(quality, prior.as_ref(), &event);
            quality.observe_book(observation, time);

            let new_tie = previous.as_ref().is_none_or(|a: &NormalizedMarketEvent| a.available_at_ns != time);
            if new_tie {
                Self::finish_tie(&mut qualities, selected.as_mut(), &mut tie_counts,
                    &mut book_observations[tied_start..], ambiguous);
                tied_start = book_observations.len();
                ambiguous = false;
            } else {
                let a = previous.as_ref().expect("previous event in tie");
                let same_projection = merged.projection_groups.get(&a.binding.alias)
                    .is_some_and(|group| merged.projection_groups.get(alias) == Some(group));
                ambiguous |= !same_projection && (producer_key(a, clock(&a.binding.alias)) != producer_key(&event, clock(alias))
                    || a.source_generation != event.source_generation || a.source_sequence == event.source_sequence);
            }
            let tie = tie_counts.entry(alias.clone()).or_default();
            tie.0 += 1;
            let inside = window.is_none_or(|(start, end)| (start..=end).contains(&time));
            if let Some(((start, end), selected)) = window.zip(selected.as_mut()) {
                let q = selected.get_mut(alias).expect("loaded alias");
                Self::observe_window_event(q, prior.as_ref(), &event, observation, start, end);
                tie.1 += u64::from(inside);
                if time < start {
                    if prior_writer.is_none() {
                        prior_writer = Some(SpoolWriter::create()?);
                    }
                    prior_writer.as_mut().expect("initialized prefix spool").push(&event, proof)?;
                }
            }
            previous = Some(event.clone());
            if inside {
                selected_events += 1;
                if let Some(writer) = &mut component_writer {
                    writer.push(&event, proof)?;
                } else {
                    if let Some(proof) = proof {
                        archive_projections.entry(alias.clone()).or_default()
                            .insert((event.source_generation, event.source_sequence), proof);
                    }
                    book_observations.push(observation);
                    events.push(event);
                }
            }
        }
        Self::finish_tie(&mut qualities, selected.as_mut(), &mut tie_counts,
            &mut book_observations[tied_start..], ambiguous);
        if visible_events == 0 {
            return Err(EconError::InvalidInput("historical event stream is empty".into()));
        }
        if selected_events == 0 {
            return Err(EconError::InvalidInput("DATA_QUALITY_NOT_ACCEPTED: no recorded events in requested range".into()));
        }
        for takeover in pending_takeovers {
            view.apply_takeover(takeover, &mut ladders,
                recorded_clocks.get(&takeover.alias).map(TimelineId::as_str))?;
        }
        for source in &mut source_qualities {
            source.duplicates_dropped += duplicates_by_source.get(&source.alias).copied().unwrap_or(0);
        }
        source_qualities.sort_by(|a, b| a.alias.cmp(&b.alias));
        let recorded_bounds = source_qualities.iter().map(|q|
            (q.alias.clone(), q.first_available_at_ns, q.last_available_at_ns, q.input_sha256.clone())).collect();
        let mut quality = DataQualityReport {
            sources: source_qualities,
            stream_issues: Vec::new(),
            accounting: Json::Null,
        };
        // Preserve raw input accounting independently of the visible stream.
        let total_input: u64 = quality.sources.iter().map(|source| source.input_rows_total).sum();
        let total_consumed: u64 = quality
            .sources
            .iter()
            .map(|source| source.consumed_events)
            .sum();
        quality.accounting = Json::object()
            .set("market_ordering", Json::str("myrmeon-recorded-market-order/2"))
            .set("visibility_tie_rule", Json::str("Use producer sequence within a generation. Columns projected from one synthetic row use their declared ranks. Independent producers use a stable identity tie-break and report uncertain interleaving."))
            .set("input_rows_total", Json::int(total_input as i64))
            .set("consumed_events", Json::int(total_consumed as i64))
            .set("visible_events", Json::int(visible_events as i64))
            .set("duplicates_dropped", Json::int(duplicates_dropped as i64))
            .set(
                "proof",
                Json::str(if quality.sources.iter().any(|source|
                    source.format == HistoricalFormat::B13BinanceBookDataset.as_str() && source.duplicates_dropped > 0)
                {
                    "each decoded row is visible, a duplicate, a covered B13 depth range or a discarded stale generation"
                } else {
                    "each decoded row is visible, an exact duplicate or a discarded stale generation"
                }),
            );
        quality.accounting = quality.accounting.clone()
            .set("stale_generation_events_dropped", Json::int(stale_by_alias.values().sum()))
            .set("stale_generation_events_by_source", Json::Object(stale_by_alias.into_iter()
                .map(|(alias, count)| (alias, Json::int(count))).collect()))
            .set("depth_refresh_takeovers", Json::int(takeovers.len() as i64));
        // Exact per-input-class I/O accounting. Identity bytes are the mandatory whole-file
        // fingerprint scope; decoded rows/bytes are what this decode actually read. When a
        // columnar source prunes row groups the scope is declared, never silently changed.
        let mut bytes_identity_read: i64 = 0;
        let mut bytes_decoded: i64 = 0;
        let mut bytes_decoded_measured = true;
        let mut sequential_passes: i64 = 1;
        let mut decoded_rows: i64 = 0;
        let mut row_groups_total: i64 = 0;
        let mut row_groups_decoded: i64 = 0;
        let mut row_groups_measured = true;
        let mut rows_total_in_file: i64 = 0;
        let mut rows_total_measured = true;
        let mut sources_io = Vec::with_capacity(merged.sources.len());
        for source in &merged.sources {
            let io = &source.io_accounting;
            bytes_identity_read += io.int_field("bytes_identity_read").unwrap_or(0);
            match io.int_field("bytes_decoded") {
                Ok(value) => bytes_decoded += value,
                Err(_) => bytes_decoded_measured = false,
            }
            sequential_passes = sequential_passes.max(io.int_field("sequential_passes").unwrap_or(0));
            decoded_rows += io.int_field("decoded_rows").unwrap_or(0);
            match io.int_field("rows_total_in_file") {
                Ok(value) => rows_total_in_file += value,
                Err(_) => rows_total_measured = false,
            }
            match (io.int_field("row_groups_total"), io.int_field("row_groups_decoded")) {
                (Ok(total), Ok(decoded)) => {
                    row_groups_total += total;
                    row_groups_decoded += decoded;
                }
                _ => row_groups_measured = false,
            }
            sources_io.push((source.feed.binding.alias.clone(), io.clone()));
        }
        let input_io = Json::object()
            .set("bytes_identity_read", Json::int(bytes_identity_read))
            .set(
                "bytes_decoded",
                if bytes_decoded_measured { Json::int(bytes_decoded) } else { Json::Null },
            )
            .set("sequential_passes", Json::int(sequential_passes))
            .set("decoded_rows", Json::int(decoded_rows))
            .set(
                "rows_total_in_file",
                if rows_total_measured { Json::int(rows_total_in_file) } else { Json::Null },
            )
            .set(
                "row_groups_total",
                if row_groups_measured { Json::int(row_groups_total) } else { Json::Null },
            )
            .set(
                "row_groups_decoded",
                if row_groups_measured { Json::int(row_groups_decoded) } else { Json::Null },
            )
            .set("sources", Json::Object(sources_io.into_iter().collect()));
        quality.accounting = quality.accounting.clone().set("input_io", input_io);
        let mut prior_takeovers = Vec::new();
        if let Some(((start, end), selected)) = window.zip(selected) {
            Self::apply_window_quality(&mut quality, selected, start, end);
            takeovers.retain(|takeover| takeover.takeover_visible_at_ns <= end);
            let prior = takeovers.partition_point(|takeover| takeover.takeover_visible_at_ns < start);
            prior_takeovers.extend(takeovers.drain(..prior));
        }
        let component_rows = component_writer.map(|writer| {
            writer.finish(prior_takeovers.iter().chain(&takeovers).map(RawDepthTakeover::to_json))
        }).transpose()?;
        Ok(HistoricalEventStream {
            symbol_rules, component_rows,
            prior_market_events: Vec::new(),
            prior_spool: prior_writer.map(SpoolWriter::finish).transpose()?,
            recorded_bounds,
            recorded_first,
            book_horizons,
            prior_takeovers,
            takeovers,
            recorded_clocks,
            archive_projections,
            events,
            book_observations,
            bindings,
            ranks,
            duplicates_dropped,
            quality,
        })
    }

    /// Explicit data-quality metadata of the recorded input, including per-source issues.
    pub fn quality(&self) -> &DataQualityReport {
        &self.quality
    }

    /// Filters are bound to the recorded execution market, independent of which
    /// signal or component triggered an order.
    pub fn execution_rules(&self, venue: &str, product: Product, instrument: &str,
        base: &str, quote: &str) -> Result<Option<&SymbolRules>> {
        let rules = self.symbol_rules.get(&(venue.to_owned(), instrument.to_owned(), product));
        if rules.is_some_and(|rule| rule.base_asset != base || rule.quote_asset != quote) {
            return Err(EconError::InvalidInput("b13 execution assets differ from recorded price/quantity units".into()));
        }
        Ok(rules)
    }

    fn window_quality(source: &SourceDataQuality, start: i64, end: i64) -> SourceDataQuality {
        let mut q=SourceDataQuality {
            alias:source.alias.clone(),channel:source.channel.clone(),format:source.format.clone(),path:source.path.clone(),
            input_sha256:source.input_sha256.clone(),required_depth:source.required_depth,expected_interval_ns:source.expected_interval_ns,
            logical_time_origin_ns:source.logical_time_origin_ns,logical_time_shift_ns:source.logical_time_shift_ns,
            requested_visibility_delay_ns:source.requested_visibility_delay_ns,
            archive_visibility_delay_ns:source.archive_visibility_delay_ns,
            recorded_first_available_at_ns:source.recorded_first_available_at_ns,..Default::default()
        };
        if let Some((rows, fields)) = &source.window_unknown {
            q.unknown_field_rows = *rows;
            q.unknown_fields.clone_from(fields);
        } else {
            for (recorded, keys) in &source.unknown_at {
                if recorded.checked_add(source.logical_time_shift_ns).is_some_and(|time| (start..=end).contains(&time)) {
                    q.unknown_field_rows += 1;
                    for key in keys { *q.unknown_fields.entry(key.clone()).or_default() += 1; }
                }
            }
        }
        q
    }

    fn observe_window_event(
        q: &mut SourceDataQuality,
        prior: Option<&NormalizedMarketEvent>,
        event: &NormalizedMarketEvent,
        observation: BookApplication,
        start: i64,
        end: i64,
    ) {
        let inside = |time: i64| (start..=end).contains(&time);
        // The full recording can prove a cadence gap crossing either window edge.
        // These bounding observations are evidence only. Workers consume the selected events.
        if let Some(prev) = prior.filter(|p| !inside(p.available_at_ns) || !inside(event.available_at_ns)) {
            if let Some(mut gap) = scan_visibility_gap(q.expected_interval_ns, prev, event) {
                let missing_from = event.available_at_ns.saturating_sub(gap.gap_ns).max(start);
                if missing_from <= end && missing_from < event.available_at_ns {
                    gap.gap_ns = event.available_at_ns.min(end).saturating_sub(missing_from);
                    record_cadence_gap(q, gap);
                }
            }
        }
        if !inside(event.available_at_ns) { return; }
        if q.consumed_events==0 { q.first_available_at_ns=event.available_at_ns; }
        q.last_available_at_ns=event.available_at_ns;
        q.input_rows_total+=1;
        q.consumed_events+=1;
        observe_trade_continuity(q, prior, event);
        observe_event_quality(q, prior.filter(|p| inside(p.available_at_ns)), event);
        q.observe_book(observation,event.available_at_ns);
    }

    fn apply_window_quality(
        quality: &mut DataQualityReport,
        mut selected: BTreeMap<String, SourceDataQuality>,
        start: i64,
        end: i64,
    ) {
        let archive=quality.to_json();
        for source in &mut quality.sources {
            let mut q=selected.remove(&source.alias).expect("loaded alias");
            q.selected_window_depth=Some(q.depth_json().set("start_ns",Json::int(start)).set("end_ns",Json::int(end)));
            *source=q;
        }
        quality.accounting=quality.accounting.clone()
            .set("registered_recording",archive).set("quality_scope",Json::str("SELECTED_VISIBILITY_WINDOW"));
    }

    fn finish_tie(
        qualities: &mut BTreeMap<String, &mut SourceDataQuality>,
        mut selected: Option<&mut BTreeMap<String, SourceDataQuality>>,
        counts: &mut BTreeMap<String, (u64, u64)>,
        observations: &mut [BookApplication],
        ambiguous: bool,
    ) {
        if ambiguous {
            for (alias, (archive_count, selected_count)) in counts.iter() {
                qualities.get_mut(alias).expect("loaded alias").ambiguous_tie_events += archive_count;
                if let Some(selected) = &mut selected {
                    selected.get_mut(alias).expect("loaded alias").ambiguous_tie_events += selected_count;
                }
            }
            for observation in observations {
                observation.ambiguous = true;
            }
        }
        counts.clear();
    }

    pub(crate) fn recorded_bounds(&self) -> &[(String, i64, i64, String)] {
        &self.recorded_bounds
    }

    pub(crate) fn market_horizon(&self, venue: &str, product: Product, instrument: &str) -> i64 {
        self.book_horizons.get(&(venue.to_owned(), instrument.to_owned(), product))
            .copied().unwrap_or(self.recorded_first)
    }

    /// Scope quality, model input and trading to availability. Earlier market facts can
    /// seed the book. The full decoder accounting remains independently identified.
    pub fn select_visibility_window(&mut self, start: i64, end: i64) -> Result<()> {
        if start > end { return Err(EconError::InvalidInput("invalid research visibility range".into())); }
        let mut selected: BTreeMap<_, _> = self.quality.sources.iter().map(|source|
            (source.alias.clone(), Self::window_quality(source, start, end))).collect();
        let mut previous = BTreeMap::new();
        for (event, observation) in self.events.iter().zip(&self.book_observations) {
            let alias = event.binding.alias.as_str();
            let q = selected.get_mut(alias).expect("loaded alias");
            let prior = previous.insert(alias, event);
            Self::observe_window_event(q, prior, event, *observation, start, end);
            if (start..=end).contains(&event.available_at_ns) {
                q.ambiguous_tie_events += u64::from(observation.ambiguous);
            }
        }
        Self::apply_window_quality(&mut self.quality, selected, start, end);
        self.events.truncate(self.events.partition_point(|event|event.available_at_ns<=end));
        self.book_observations.truncate(self.events.len());
        self.takeovers.retain(|takeover| takeover.takeover_visible_at_ns <= end);
        let prior_takeovers = self.takeovers.partition_point(|takeover| takeover.takeover_visible_at_ns < start);
        self.prior_takeovers.extend(self.takeovers.drain(..prior_takeovers));
        let prior=self.events.partition_point(|event|event.available_at_ns<start);
        self.prior_market_events.extend(self.events.drain(..prior));
        self.book_observations.drain(..prior);
        if self.events.is_empty(){return Err(EconError::InvalidInput("DATA_QUALITY_NOT_ACCEPTED: no recorded events in requested range".into()));}
        Ok(())
    }

    /// Mutable access used by callers that add result-level issues (e.g. plan warmup).
    pub fn quality_mut(&mut self) -> &mut DataQualityReport {
        &mut self.quality
    }

    pub fn events(&self) -> &[NormalizedMarketEvent] {
        &self.events
    }

    pub fn bindings(&self) -> &[SourceBinding] {
        &self.bindings
    }

    pub fn len(&self) -> usize {
        self.component_rows.as_ref().map_or(self.events.len(), |rows| rows.count)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn duplicates_dropped(&self) -> u64 {
        self.duplicates_dropped
    }

    pub fn first_available_at_ns(&self) -> i64 {
        self.component_rows.as_ref().map(|rows| rows.first)
            .or_else(|| self.events.first().map(|e| e.available_at_ns)).unwrap_or(0)
    }

    pub fn last_available_at_ns(&self) -> i64 {
        self.component_rows.as_ref().map(|rows| rows.last)
            .or_else(|| self.events.last().map(|e| e.available_at_ns)).unwrap_or(0)
    }

    /// Canonical digest over the ordered visible events (the "same visible input" proof).
    pub fn digest(&self) -> Digest {
        if let Some(rows) = &self.component_rows {
            return rows.digest;
        }
        let mut sha = myrmeon_core::sha256::Sha256::new();
        sha.update(b"{\"bindings\":[");
        canonical_array_rows(&mut sha, self.bindings.iter().map(SourceBinding::to_json));
        sha.update(b"],\"events\":[");
        canonical_array_rows(&mut sha, self.events.iter().map(NormalizedMarketEvent::to_json));
        sha.update(b"],\"takeovers\":[");
        canonical_array_rows(
            &mut sha,
            self.prior_takeovers.iter().chain(&self.takeovers).map(RawDepthTakeover::to_json),
        );
        sha.update(b"]}");
        Digest::from_bytes(sha.finalize())
    }

    /// Per-source digest list, used by backtest/paper equality evidence.
    pub fn source_digests(&self) -> Vec<(String, Digest)> {
        if let Some(rows) = &self.component_rows {
            return rows.source_digests.clone();
        }
        let mut by_alias = BTreeMap::new();
        for event in &self.events {
            use std::collections::btree_map::Entry;
            let sha = match by_alias.entry(event.binding.alias.as_str()) {
                Entry::Vacant(entry) => {
                    let mut sha = myrmeon_core::sha256::Sha256::new();
                    sha.update(b"[");
                    entry.insert(sha)
                }
                Entry::Occupied(entry) => {
                    let sha = entry.into_mut();
                    sha.update(b",");
                    sha
                }
            };
            sha.update(&event.to_json().canonical_bytes());
        }
        by_alias
            .into_iter()
            .map(|(alias, mut sha)| {
                sha.update(b"]");
                (alias.to_owned(), Digest::from_bytes(sha.finalize()))
            })
            .collect()
    }

    /// Events whose visibility time is `<= logical_ns` in the declared order. This is
    /// the only visibility API; callers cannot ask for a future value.
    pub fn visible_through(&self, logical_ns: i64) -> impl Iterator<Item = &NormalizedMarketEvent> {
        self.events
            .iter()
            .filter(move |event| event.available_at_ns <= logical_ns)
    }

    /// Visible event count per declared channel (used for honest warm-up/short-history
    /// accounting; a component that never sees enough samples must be reported that way).
    pub fn event_counts_by_channel(&self) -> BTreeMap<String, u64> {
        if let Some(rows) = &self.component_rows {
            return rows.channels.clone();
        }
        let mut counts = BTreeMap::new();
        for event in &self.events {
            *counts
                .entry(event.kind.as_str().to_string())
                .or_insert(0) += 1;
        }
        counts
    }

    /// Visible event count per declared source alias.
    pub fn event_counts_by_alias(&self) -> BTreeMap<String, u64> {
        if let Some(rows) = &self.component_rows {
            return rows.aliases.clone();
        }
        let mut counts = BTreeMap::new();
        for event in &self.events {
            *counts.entry(event.binding.alias.clone()).or_insert(0) += 1;
        }
        counts
    }
}

// ---------------------------------------------------------------------------
// Deterministic replay driver
// ---------------------------------------------------------------------------

type MarketKey = (String, String, Product);
// Native Reader channels share one producer sequence. Legacy file adapters number
// their bindings independently even when their underlying data file is shared.
type RecordedProducer = (String, String, Option<(String, String, String)>, Option<String>);

fn producer_key<'a>(event: &'a NormalizedMarketEvent, clock: Option<&'a str>)
    -> (&'a str, Product, &'a str, &'a str, &'a str, Option<(&'a str, &'a str, &'a str)>, Option<&'a str>) {
    let binding = &event.binding;
    (binding.venue.as_str(), binding.product, binding.instrument.as_str(), binding.authorized_scope.as_str(),
        event.provenance.as_str(), clock.map(|id| (id, event.schema_version.as_str(), event.rules_version.as_str())),
        clock.is_none().then_some(binding.alias.as_str()))
}

/// Latest visible market view assembled only from already-dispatched events.
#[derive(Debug, Clone, Default)]
pub struct ReplayMarketView {
    books: BTreeMap<MarketKey, (Vec<Level>, Vec<Level>, RecordedProducer)>,
    last_trades: BTreeMap<MarketKey, (Price, RecordedProducer)>,
}

#[derive(Default)]
struct RecordedLadder {
    cow: crate::market_adapter::CowBook,
    generation: u64,
    sequence: u64,
    valid: bool,
    seen: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct BookApplication {
    stale_generation: bool,
    ambiguous: bool,
    depth: Option<(usize, usize)>,
    unknown: Option<&'static str>,
    sequence_break: bool,
    projected_jump: bool,
    unconfirmed_jump: bool,
    new_baseline: bool,
}

// Book snapshots and their deltas are separate typed channels. Match their common
// producer, product and authorization rather than treating each alias as a new ladder.
type RecordedLadders = BTreeMap<(MarketKey, RecordedProducer), RecordedLadder>;

/// Shadow uses the same continuity and delta application as recorded data.
/// Each view is confined to one pinned Reader producer.
#[cfg(feature = "interval")]
#[derive(Default)]
pub(crate) struct IntervalView {
    view: ReplayMarketView,
    ladders: RecordedLadders,
}

#[cfg(feature = "interval")]
impl IntervalView {
    pub(crate) fn asks(&self, e: &NormalizedMarketEvent) -> Option<&[Level]> {
        self.view.books.get(&ReplayMarketView::scope_key(e)).map(|(_, asks, _)| asks.as_slice())
    }
    pub(crate) fn update(&mut self, e: &NormalizedMarketEvent) -> Result<Option<Price>> {
        self.update_projected(e, None)
    }
    pub(crate) fn update_projected(&mut self, e: &NormalizedMarketEvent, proof: Option<ArchiveProjection>) -> Result<Option<Price>> {
        let applied = self.view.apply_with_projection(e, &mut self.ladders, Some("interval"), proof)?;
        if applied.stale_generation || applied.unknown.is_some() {
            return Ok(None);
        }
        Ok(self.view.books.get(&ReplayMarketView::scope_key(e))
            .and_then(|(_, asks, _)| asks.first().map(|level| level.price)))
    }
}

impl ReplayMarketView {
    fn scope_key(event: &NormalizedMarketEvent) -> (String, String, Product) {
        (
            event.binding.venue.as_str().to_string(),
            event.binding.instrument.as_str().to_string(),
            event.binding.product,
        )
    }

    #[cfg(test)]
    fn apply(&mut self, event: &NormalizedMarketEvent, ladders: &mut RecordedLadders, clock: Option<&str>) -> Result<BookApplication> {
        self.apply_with_projection(event, ladders, clock, None)
    }

    fn apply_with_projection(&mut self, event: &NormalizedMarketEvent, ladders: &mut RecordedLadders,
        clock: Option<&str>, proof: Option<ArchiveProjection>) -> Result<BookApplication> {
        let key = Self::scope_key(event);
        let producer = (
            event.binding.authorized_scope.clone(),
            event.provenance.clone(),
            clock.map(|id| (id.to_owned(), event.schema_version.clone(), event.rules_version.clone())),
            clock.is_none().then(|| event.binding.alias.clone()),
        );
        let row = ladders.entry((key.clone(), producer.clone())).or_insert_with(|| {
            let protocol = match event.schema_version.as_str() {
                myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA => Some("binance-spot"),
                myrmeon_core::wire_capabilities::BINANCE_USDM_SCHEMA => Some("binance-usdm-perp"),
                _ => return RecordedLadder::default(),
            };
            RecordedLadder { cow: crate::market_adapter::CowBook::for_wire_protocol(protocol), ..Default::default() }
        });
        // The existing ladder key includes the recorded producer clock and
        // authority. Never let an old snapshot, mark or gap rewind that cursor.
        if row.seen && event.source_generation < row.generation {
            return Ok(BookApplication { stale_generation: true, ..Default::default() });
        }
        let contiguous = row.generation == event.source_generation
            && row.sequence.checked_add(1) == Some(event.source_sequence);
        let gap = event.continuity.status == QualityStatus::Gap
            || clock.is_some() && event.continuity.status != QualityStatus::Complete
                && matches!(event.payload, MarketPayload::Book { .. });
        let forward_jump = row.seen && row.generation == event.source_generation
            && row.sequence.checked_add(1).is_some_and(|next| next < event.source_sequence);
        let covered = proof.filter(|proof| forward_jump && proof.previous_sequence <= row.sequence);
        let projected_jump = covered.is_some() && !gap;
        let book_contiguous = contiguous || covered.is_some_and(|proof|
            proof.last_omitted_book_sequence.is_none_or(|sequence| sequence <= row.sequence));
        let mut applied = BookApplication {
            sequence_break: row.seen && ((!contiguous && !projected_jump) || gap),
            projected_jump,
            unconfirmed_jump: clock.is_some() && forward_jump && covered.is_none() && !gap,
            ..Default::default()
        };
        if !book_contiguous || gap {
            row.valid = false;
            if self.books.get(&key).is_some_and(|(_, _, owner)| owner == &producer) {
                self.books.remove(&key);
                applied.unknown = Some("BOOK_SEQUENCE_DISCONTINUITY");
            }
            if self.last_trades.get(&key).is_some_and(|(_, owner)| owner == &producer) {
                self.last_trades.remove(&key);
            }
        }
        row.sequence = event.source_sequence;
        row.generation = event.source_generation;
        row.seen = true;
        if gap {
            if matches!(event.payload, MarketPayload::Book { .. }) { applied.unknown = Some("BOOK_SEQUENCE_DISCONTINUITY"); }
            return Ok(applied);
        }
        match &event.payload {
            MarketPayload::Book {is_snapshot,bids,asks,..} => {
                let version=if *is_snapshot {
                    applied.new_baseline = row.cow.has_snapshot() && !row.valid;
                    row.valid=true;
                    row.cow.apply_snapshot(bids,asks)?
                }else{
                    if !row.valid || !row.cow.has_snapshot() {
                        applied.unknown = Some(if row.cow.has_snapshot() { "BOOK_SEQUENCE_DISCONTINUITY" } else { "BOOK_WITHOUT_SOURCE_SNAPSHOT" });
                        return Ok(applied);
                    }
                    row.cow.apply_delta(bids,asks)?
                };
                applied.unknown = None;
                applied.depth = Some((version.certified_depth(0), version.certified_depth(1)));
                let (bids,asks)=crate::market_adapter::CowBook::cut_levels(&version,myrmeon_core::event::MAX_CUT_DEPTH as u32);
                if clock == Some("interval") && matches!((bids.first(), asks.first()), (Some(b), Some(a)) if b.price >= a.price) {
                    row.valid = false;
                    self.books.remove(&key);
                    applied.unknown = Some("CROSSED_BOOK");
                    applied.depth = None;
                    return Ok(applied);
                }
                self.books.insert(key, (bids, asks, producer));
            }
            MarketPayload::Quote { .. } => {} // Published prices are available in the typed event; quotes contain no executable sizes.
            MarketPayload::Trade { price, .. } | MarketPayload::AggregateTrade { price, .. } => {
                self.last_trades
                    .insert(key, (*price, producer));
            }
            // Only the legacy/default trade stream supplies last_trade in compact cuts.
            MarketPayload::IndividualTrade { .. }
            | MarketPayload::PerpMark { .. }
            | MarketPayload::PerpIndex { .. }
            | MarketPayload::PerpFunding { .. }
            | MarketPayload::PerpOpenInterest { .. }
            | MarketPayload::Observation { .. }
            | MarketPayload::Custom(_)
            | MarketPayload::Empty => {}
        }
        Ok(applied)
    }

    fn apply_takeover(
        &mut self,
        takeover: &RawDepthTakeover,
        ladders: &mut RecordedLadders,
        clock: Option<&str>,
    ) -> Result<()> {
        let key = (
            takeover.venue.clone(),
            takeover.instrument.clone(),
            takeover.product,
        );
        let producer = (
            takeover.authorized_scope.clone(),
            takeover.provenance.clone(),
            clock.map(|id| {
                (
                    id.to_owned(),
                    takeover.schema_version.clone(),
                    takeover.rules_version.clone(),
                )
            }),
            clock.is_none().then(|| takeover.alias.clone()),
        );
        let row = ladders.entry((key.clone(), producer.clone())).or_insert_with(|| {
            let protocol = match takeover.schema_version.as_str() {
                myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA => "binance-spot",
                myrmeon_core::wire_capabilities::BINANCE_USDM_SCHEMA => "binance-usdm-perp",
                _ => return RecordedLadder::default(),
            };
            RecordedLadder {
                cow: crate::market_adapter::CowBook::for_wire_protocol(Some(protocol)),
                ..Default::default()
            }
        });
        let ladder = takeover.retained_ladder.as_ref().ok_or_else(|| EconError::InvalidInput(
            "DATA_QUALITY_NOT_ACCEPTED: legacy depth takeover lacks retained ladder/seed boundary; re-record or recover the exact archive from independent evidence".into()))?;
        if row.seen && (row.generation != takeover.generation || row.sequence > takeover.authority_source_sequence) {
            return Err(EconError::InvalidInput("depth takeover would rewind producer boundary".into()));
        }
        let version = row.cow.restore_refresh_state(&ladder.bids, &ladder.asks, ladder.seed,
            [takeover.certified_bid_depth as usize, takeover.certified_ask_depth as usize])?;
        let (bids, asks) = crate::market_adapter::CowBook::cut_levels(&version,
            takeover.certified_bid_depth.max(takeover.certified_ask_depth));
        if bids != takeover.bids || asks != takeover.asks {
            return Err(EconError::InvalidInput("depth takeover certified prefix mismatch".into()));
        }
        row.valid = true;
        row.seen = true;
        row.generation = takeover.generation;
        row.sequence = takeover.authority_source_sequence;
        // Reader does not publish a cut at maintenance takeover. The internal
        // ladder advances, but other typed events must still see the last published
        // book. apply_with_projection publishes the next actual Book event.
        Ok(())
    }

    fn venue(&self, key: &(String, String, Product)) -> String {
        key.0.clone()
    }

    fn instrument(&self, key: &(String, String, Product)) -> String {
        key.1.clone()
    }
}

/// One visible historical market step handed to the strategy worker.
#[derive(Debug, Clone)]
pub struct ReplayStep {
    pub ordinal: u64,
    pub logical_time: LogicalTime,
    pub event: NormalizedMarketEvent,
    pub cut: MarketCut,
    pub source_rank: u16,
    pub duplicates_seen: u64,
    pub new_liquidity_baseline: bool,
}

/// Deterministic historical driver: PIT order, virtual clock, visible-only delivery.
pub struct ReplayDriver {
    clock: VirtualClock,
    timeline: TimelineId,
    cut_deadline_ns: i64,
    scheduler: ReplayScheduler,
    schedule_digest: Digest,
    view: ReplayMarketView,
    ladders: RecordedLadders,
    ranks: BTreeMap<String, u16>,
    next_market_root: usize,
    spooled_rows: Option<SpoolReader>,
    next_spooled_row: Option<RecordedEvent>,
    dispatched_spooled_row: Option<RecordedEvent>,
    dispatch_ordinal: u64,
    steps: u64,
    duplicates_seen: u64,
}

impl ReplayDriver {
    /// The driver invalidates only the depth image owned by the discontinuous producer.
    pub fn has_visible_book(&self, cut: &MarketCut, product: Product) -> bool {
        self.view.books.contains_key(&(cut.venue.as_str().into(),cut.instrument.as_str().into(),product))
    }

    pub fn new(
        stream: &HistoricalEventStream,
        timeline: TimelineId,
        max_events: usize,
    ) -> Result<ReplayDriver> {
        Self::through(stream, timeline, max_events, stream.last_available_at_ns(), DEFAULT_CUT_DEADLINE_NS)
    }

    pub(crate) fn through(
        stream: &HistoricalEventStream,
        timeline: TimelineId,
        max_events: usize,
        horizon: i64,
        cut_deadline_ns: i64,
    ) -> Result<ReplayDriver> {
        let start_ns = stream.first_available_at_ns();
        let mut scheduler = ReplayScheduler::new(start_ns, horizon, max_events);
        let schedule_digest = stream.digest();
        let mut ranks = BTreeMap::new();
        let mut spooled_rows = None;
        let mut next_spooled_row = None;
        if let Some(rows) = &stream.component_rows {
            ranks.clone_from(&rows.ranks);
            let mut reader = rows.spool.read()?;
            next_spooled_row = reader.next()?;
            if next_spooled_row.is_none() {
                return Err(EconError::Conflict { what: "historical event spool contains no rows" });
            }
            spooled_rows = Some(reader);
        } else {
            for event in stream.events() {
                let next_rank = ranks.len().min(u16::MAX as usize) as u16;
                ranks.entry(event.binding.alias.clone()).or_insert(next_rank);
            }
        }
        if stream.last_available_at_ns() > horizon {
            return Err(EconError::InvalidInput("event beyond run horizon".into()));
        }
        scheduler.reserve_ordered_roots(stream.len())?;
        if let Some(first) = next_spooled_row.as_ref().map(|row| &row.0).or_else(|| stream.events().first()) {
            scheduler.schedule_ordered_root(Self::market_root(first, 0))?;
        }
        let clock = VirtualClock::new(timeline.clone(), start_ns);
        let mut view=ReplayMarketView::default();
        let mut ladders=RecordedLadders::new();
        let mut warm_takeovers = stream.prior_takeovers.iter().chain(stream.takeovers.iter()
            .take_while(|takeover| takeover.takeover_visible_at_ns < start_ns)).peekable();
        let mut warm = |event: &NormalizedMarketEvent, proof| -> Result<()> {
            while warm_takeovers.peek().is_some_and(|t| t.takeover_visible_at_ns <= event.available_at_ns) {
                let takeover = warm_takeovers.next().expect("peeked takeover");
                view.apply_takeover(takeover, &mut ladders,
                    stream.recorded_clocks.get(&takeover.alias).map(TimelineId::as_str))?;
            }
            view.apply_with_projection(event, &mut ladders,
                stream.recorded_clocks.get(&event.binding.alias).map(TimelineId::as_str),
                proof)?;
            Ok(())
        };
        for event in &stream.prior_market_events {
            warm(event, stream.archive_projection(event))?;
        }
        if let Some(spool) = &stream.prior_spool {
            let mut events = spool.read()?;
            while let Some((event, proof)) = events.next()? {
                warm(&event, proof)?;
            }
        }
        for takeover in warm_takeovers {
            view.apply_takeover(takeover, &mut ladders,
                stream.recorded_clocks.get(&takeover.alias).map(TimelineId::as_str))?;
        }
        // Maintenance is scheduled after the visible market rows. The scheduler orders by
        // dispatch time, so it is applied exactly at its takeover-visible time and never
        // before the market state the Reader had when it performed the takeover.
        for (index, takeover) in stream.takeovers.iter().enumerate() {
            if takeover.takeover_visible_at_ns < start_ns
                || takeover.takeover_visible_at_ns > horizon
            {
                continue;
            }
            let payload = Json::object()
                .set("index", Json::int(index as i64))
                .set("alias", Json::str(takeover.alias.clone()))
                .set("snapshot_digest", Json::str(takeover.snapshot_digest.clone()));
            scheduler.schedule(ScheduledEvent::new(
                "BOOK_TAKEOVER",
                takeover.takeover_visible_at_ns,
                MARKET_PHASE,
                0,
                (index + 1) as u64,
                takeover.digest(),
                payload,
                takeover.takeover_visible_at_ns,
                takeover.takeover_visible_at_ns,
            ))?;
        }
        Ok(ReplayDriver {
            clock,
            timeline,
            cut_deadline_ns,
            scheduler,
            schedule_digest,
            view,
            ladders,
            ranks,
            next_market_root: 1,
            spooled_rows,
            next_spooled_row,
            dispatched_spooled_row: None,
            dispatch_ordinal: 0,
            steps: 0,
            duplicates_seen: stream.duplicates_dropped(),
        })
    }

    pub fn clock(&self) -> &VirtualClock {
        &self.clock
    }

    pub(crate) fn scheduler(&mut self) -> &mut ReplayScheduler {
        &mut self.scheduler
    }

    fn market_root(event: &NormalizedMarketEvent, index: usize) -> ScheduledEvent {
        let payload = Json::object()
            .set("alias", Json::str(event.binding.alias.clone()))
            .set("channel", Json::str(event.binding.channel.as_str()))
            .set("occurrence", Json::str(event.native_occurrence_id.clone()));
        ScheduledEvent::new(
            "MARKET_EVENT",
            event.available_at_ns,
            MARKET_PHASE,
            // Preserve the PIT merge order within the recorded market phase. Its
            // receipts follow independent simulated receipts at a timestamp tie.
            1,
            index as u64 + 1,
            event.digest(),
            payload,
            event.occurred_at_ns,
            event.available_at_ns,
        )
    }

    pub(crate) fn step_scheduled(&mut self, stream: &HistoricalEventStream) -> Result<Option<ScheduledEvent>> {
        let scheduled = self.scheduler.step();
        if scheduled.as_ref().is_some_and(|event| event.kind == "MARKET_EVENT") {
            if let Some(reader) = &mut self.spooled_rows {
                self.dispatched_spooled_row = self.next_spooled_row.take();
                self.next_spooled_row = reader.next()?;
            }
            let next = self.next_spooled_row.as_ref().map(|row| &row.0)
                .or_else(|| stream.events().get(self.next_market_root));
            if let Some(event) = next {
                self.scheduler.schedule_ordered_root(Self::market_root(event, self.next_market_root))?;
                self.next_market_root += 1;
            } else if self.next_market_root < stream.len() {
                return Err(EconError::Conflict { what: "historical event spool ended before the recorded row count" });
            }
        }
        Ok(scheduled)
    }

    pub fn schedule_digest(&self) -> Digest {
        self.schedule_digest
    }

    pub fn steps(&self) -> u64 {
        self.steps
    }

    pub fn timeline(&self) -> &TimelineId {
        &self.timeline
    }

    /// Pop the next event that is visible at its recorded availability time.
    ///
    /// The event stream was merged in PIT order, so every step is causally after the
    /// previous one and no value is ever exposed before `available_at_ns`.
    pub fn next_step(&mut self, stream: &HistoricalEventStream) -> Result<Option<ReplayStep>> {
        loop {
            let Some(scheduled) = self.step_scheduled(stream)? else {
                return Ok(None);
            };
            if scheduled.kind == "BOOK_TAKEOVER" {
                self.apply_takeover(stream, &scheduled)?;
                continue;
            }
            return self.apply_market_event(stream, &scheduled).map(Some);
        }
    }

    /// Apply one real Reader depth-refresh maintenance row. This changes only the
    /// reconstructed book state used by later events; it is not a strategy step and
    /// produces no market cut, event, decision or order.
    pub(crate) fn apply_takeover(
        &mut self,
        stream: &HistoricalEventStream,
        scheduled: &ScheduledEvent,
    ) -> Result<()> {
        if scheduled.kind != "BOOK_TAKEOVER" {
            return Err(EconError::Conflict {
                what: "expected a depth-refresh maintenance record",
            });
        }
        let index = scheduled
            .payload
            .int_field("index")
            .ok()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| EconError::InvalidInput("depth takeover index missing".into()))?;
        let takeover = stream.takeovers.get(index).ok_or_else(|| {
            EconError::InvalidInput("scheduled depth takeover is not in the stream".into())
        })?;
        if takeover.digest() != scheduled.key.event_id {
            return Err(EconError::Conflict {
                what: "scheduled depth takeover identity mismatch",
            });
        }
        self.clock.advance_to(takeover.takeover_visible_at_ns)?;
        self.view.apply_takeover(
            takeover,
            &mut self.ladders,
            stream.recorded_clocks.get(&takeover.alias).map(TimelineId::as_str),
        )
    }

    pub(crate) fn apply_market_event(
        &mut self,
        stream: &HistoricalEventStream,
        scheduled: &ScheduledEvent,
    ) -> Result<ReplayStep> {
        if scheduled.kind != "MARKET_EVENT" {
            return Err(EconError::Conflict { what: "expected a historical market observation" });
        }
        // The ordinal is assigned in the frozen merge order. A spooled root holds its
        // exact row until dispatch, and resident callers look up the same ordinal.
        let missing = || EconError::Conflict { what: "scheduled historical event is not in the stream" };
        let (mut event, proof) = if self.spooled_rows.is_some() {
            self.dispatched_spooled_row.take().ok_or_else(missing)?
        } else {
            let index = scheduled.key.stable_ordinal.saturating_sub(1) as usize;
            let event = stream.events().get(index).ok_or_else(missing)?;
            (event.clone(), stream.archive_projection(event))
        };
        if event.digest() != scheduled.key.event_id {
            return Err(EconError::Conflict {
                what: "scheduled historical event identity mismatch",
            });
        }
        let applied = self.view.apply_with_projection(&event, &mut self.ladders,
            stream.recorded_clocks.get(&event.binding.alias).map(TimelineId::as_str),
            proof)?;
        if applied.stale_generation {
            return Err(EconError::Conflict { what: "stale generation escaped historical scan" });
        }
        let logical = self.clock.advance_to(event.available_at_ns)?;
        if event.available_at_ns > logical.ticks_ns {
            return Err(EconError::InvalidInput(
                "historical driver advanced past availability".into(),
            ));
        }
        if let Some(reason) = applied.unknown {
            // Partial deltas are observations. The market view has already fenced
            // execution depth, so they can be counted without supplying liquidity.
            if !matches!(event.continuity.status, QualityStatus::Gap | QualityStatus::Partial)
                && matches!(event.payload, MarketPayload::Book { is_snapshot: false, .. }) {
                return Err(EconError::InvalidInput(format!("DATA_QUALITY_NOT_ACCEPTED: BOOK_DELTA_WITHOUT_CONTIGUOUS_SNAPSHOT {reason} source={} time={} sequence={}", event.binding.alias, event.available_at_ns, event.source_sequence)));
            }
        }
        self.dispatch_ordinal += 1;
        let scope = ScopeId::new(format!(
            "{}-{}",
            event.binding.venue.as_str(),
            event.binding.instrument.as_str()
        ))?;
        let key = ReplayMarketView::scope_key(&event);
        let (bids, asks) = self
            .view
            .books
            .get(&key)
            .map(|(bids, asks, _)| (bids.clone(), asks.clone()))
            .unwrap_or_default();
        let last_price = self
            .view
            .last_trades
            .get(&key)
            .map(|(price, _)| *price);
        let cut = MarketCut {
            venue: VenueId::new(self.view.venue(&key))?,
            instrument: InstrumentId::new(self.view.instrument(&key))?,
            cut_ref: ExactCutRef {
                scope,
                source_generation: event.source_generation,
                apply_sequence: self.dispatch_ordinal,
                source_identity: event.native_occurrence_id.clone(),
                schedule_digest: self.schedule_digest,
                rules_version: event.rules_version.clone(),
                occurred_at_ns: event.occurred_at_ns,
                received_at_ns: event.received_at_ns,
                available_at_ns: event.available_at_ns,
                logical_time: logical.clone(),
                original_deadline_ns: event.available_at_ns.checked_add(self.cut_deadline_ns)
                    .ok_or(EconError::Overflow("recorded execution cut deadline"))?,
            },
            bids,
            asks,
            last_price,
        };
        // Only this producer's successful snapshot/delta application sets depth.
        // A quote, gap or sibling source can carry a cut for execution, never for
        // this event's absolute feature fields.
        if applied.depth.is_some() && !event.attach_book_image(&cut) {
            return Err(EconError::Conflict { what: "applied book does not match its replay occurrence" });
        }
        let rank = self
            .ranks
            .get(&event.binding.alias)
            .copied()
            .unwrap_or(0);
        let step = ReplayStep {
            ordinal: self.dispatch_ordinal,
            logical_time: logical,
            event,
            cut,
            source_rank: rank,
            duplicates_seen: self.duplicates_seen,
            new_liquidity_baseline: applied.new_baseline,
        };
        self.steps += 1;
        Ok(step)
    }
}

/// Convenience: drive an entire stream, invoking `handler` once per visible event.
pub fn drive<F>(driver: &mut ReplayDriver, stream: &HistoricalEventStream, mut handler: F) -> Result<u64>
where
    F: FnMut(&ReplayStep) -> Result<()>,
{
    let mut count = 0;
    while let Some(step) = driver.next_step(stream)? {
        handler(&step)?;
        count += 1;
    }
    Ok(count)
}

/// An empty in-memory historical adapter (used by negative tests to prove that an
/// adapter without events cannot fabricate visibility).
pub struct EmptyHistoricalAdapter {
    feed: HistoricalFeedConfig,
    capability: AdapterCapability,
}

impl EmptyHistoricalAdapter {
    pub fn new(feed: HistoricalFeedConfig) -> Result<EmptyHistoricalAdapter> {
        feed.binding.validate()?;
        let capability = capability_for(&feed, true);
        Ok(EmptyHistoricalAdapter { feed, capability })
    }
}

impl HistoricalMarketAdapter for EmptyHistoricalAdapter {
    fn capability(&self) -> &AdapterCapability {
        &self.capability
    }

    fn bindings(&self) -> Vec<SourceBinding> {
        vec![self.feed.binding.clone()]
    }

    fn next_event(&mut self) -> Result<Option<NormalizedMarketEvent>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isoutc_parser_accepts_recorded_formats_and_rejects_ambiguous_ones() {
        // 2026-01-01T00:00:00Z == 1767225600 seconds since the Unix epoch.
        assert_eq!(parse_utc_ns("2026-01-01T00:00:00Z").unwrap(), 1_767_225_600_000_000_000);
        assert_eq!(
            parse_utc_ns("2026-01-01T00:00:01.000000Z").unwrap(),
            1_767_225_601_000_000_000
        );
        assert_eq!(
            parse_utc_ns("2026-11-28T15:17:35.105000+00:00").unwrap(),
            1_795_879_055_105_000_000
        );
        assert!(parse_utc_ns("2026-01-01 00:00:00").is_err());
        assert!(parse_utc_ns("2026-01-01T00:00:00").is_err());
        assert!(parse_utc_ns("2026-13-01T00:00:00Z").is_err());
    }

    #[test]
    fn refresh_takeover_is_internal_until_book_event_and_preserves_seed() {
        let binding = SourceBinding {
            alias: "depth-snapshot".into(), venue: VenueId::new("binance-spot").unwrap(),
            product: Product::Spot, instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel: ChannelKind::BookSnapshot,
            schema_version: myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA.into(),
            required_fields: vec!["bids".into(), "asks".into()], required_depth: 1,
            freshness_ns: 100, authorized_scope: "data:public:read".into(),
        };
        let level = |raw| Level { price: Price::from_raw(raw), qty: Qty::from_raw(10) };
        let snapshot = synthesize_event(&binding, MarketPayload::Book { image: None,
            is_snapshot: true, bids: vec![level(100)], asks: vec![level(101)], update_id: Some(1) },
            1, 1, 1, 1, 1, "snapshot-1".into(), &TimelineId::new("fixture").unwrap(),
            "binance-spot:wire/1", "binance-wire/1", Continuity::complete()).unwrap();
        let key = ReplayMarketView::scope_key(&snapshot);
        let mut view = ReplayMarketView::default();
        let mut ladders = RecordedLadders::new();
        view.apply(&snapshot, &mut ladders, Some("clock-a")).unwrap();
        let takeover = RawDepthTakeover {
            alias: binding.alias.clone(), venue: binding.venue.as_str().into(), product: binding.product,
            instrument: binding.instrument.as_str().into(), authorized_scope: binding.authorized_scope.clone(),
            provenance: snapshot.provenance.clone(), schema_version: snapshot.schema_version.clone(),
            rules_version: snapshot.rules_version.clone(), generation: 1, authority_source_sequence: 1,
            authority_last_update_id: 1, snapshot_update_id: 1, snapshot_digest: "fixture".into(),
            rest_snapshot_received_at_ns: 2, takeover_visible_at_ns: 3,
            bids: vec![level(100), level(98)], asks: vec![level(101)],
            certified_bid_depth: 2, certified_ask_depth: 1, snapshot_depth: 100, raw_seq: Some(3),
            bid_price_min: None, bid_price_max: None, ask_price_min: None, ask_price_max: None,
            retained_ladder: Some(RetainedDepthLadder { seed: [Some(95), Some(101)],
                bids: vec![level(100), level(98), level(90)], asks: vec![level(101)] }),
        };
        // An old record cannot faithfully restore the original seed boundary.
        let mut old = takeover.clone(); old.retained_ladder = None;
        assert!(view.apply_takeover(&old, &mut ladders, Some("clock-a")).is_err());
        // Serialize and parse the same exact-state certificate used in Parquet.
        let restored = RawDepthTakeover::from_json(&takeover.to_json()).unwrap();
        view.apply_takeover(&restored, &mut ladders, Some("clock-a")).unwrap();
        assert_eq!(view.books.get(&key).unwrap().0, vec![level(100)]);
        let mut delta = snapshot.clone();
        delta.binding.alias = "depth".into(); delta.binding.channel = ChannelKind::BookDelta;
        delta.kind = ChannelKind::BookDelta; delta.native_occurrence_id = "diff-2".into();
        delta.source_sequence = 2;
        delta.payload = MarketPayload::Book { image: None, is_snapshot: false,
            bids: vec![level(97)], asks: vec![], update_id: Some(2) };
        let application = view.apply(&delta, &mut ladders, Some("clock-a")).unwrap();
        assert_eq!(application.depth, Some((3, 1)));
        assert_eq!(view.books.get(&key).unwrap().0, vec![level(100), level(98), level(97)]);
    }

    #[test]
    fn sequence_loss_invalidates_only_the_market_image_of_its_producer() {
        let binding = SourceBinding {
            alias: "depth-snapshot".into(),
            venue: VenueId::new("venue").unwrap(),
            product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel: ChannelKind::BookSnapshot,
            schema_version: "fixture/1".into(),
            required_fields: vec!["bids".into(), "asks".into()],
            required_depth: 1,
            freshness_ns: 100,
            authorized_scope: "data:fixture:read".into(),
        };
        let level = |value| Level { price: Price::from_raw(value), qty: Qty::from_raw(10) };
        let snapshot = synthesize_event(&binding, MarketPayload::Book {
            image: None,
            is_snapshot: true, bids: vec![level(10)], asks: vec![level(11)], update_id: Some(1),
        }, 1, 1, 1, 1, 1, "snapshot-1".into(), &TimelineId::new("fixture").unwrap(),
            "reader-A", "fixture/1", Continuity::complete()).unwrap();
        let key = ReplayMarketView::scope_key(&snapshot);
        let mut quote = snapshot.clone();
        quote.native_occurrence_id = "quote-3".into();
        quote.binding.channel = ChannelKind::Quote;
        quote.kind = ChannelKind::Quote;
        quote.binding.alias = "prices".into();
        quote.binding.required_fields.clear();
        quote.binding.required_depth = 0;
        quote.payload = MarketPayload::Quote { bid: Some(Price::from_raw(10)), ask: None };
        quote.source_sequence = 3;
        quote.validate().unwrap();

        let mut view = ReplayMarketView::default();
        let mut ladders = RecordedLadders::new();
        view.apply(&snapshot, &mut ladders, Some("clock-a")).unwrap();
        let mut delta = snapshot.clone();
        delta.kind = ChannelKind::BookDelta;
        delta.binding.channel = delta.kind;
        delta.source_sequence = 2;
        delta.native_occurrence_id = "diff-2".into();
        delta.payload = MarketPayload::Book {
            image: None, is_snapshot: false, bids: vec![level(9)], asks: vec![], update_id: Some(2),
        };
        assert_eq!(view.apply(&delta, &mut ladders, Some("other-clock")).unwrap().unknown, Some("BOOK_WITHOUT_SOURCE_SNAPSHOT"));
        delta.rules_version = "other-rules".into();
        assert_eq!(view.apply(&delta, &mut ladders, Some("clock-a")).unwrap().unknown, Some("BOOK_WITHOUT_SOURCE_SNAPSHOT"));
        let mut foreign = quote.clone();
        foreign.provenance = "reader-B".into();
        foreign.continuity.status = QualityStatus::Gap;
        view.apply(&foreign, &mut ladders, Some("clock-a")).unwrap();
        assert!(view.books.contains_key(&key));
        view.apply(&quote, &mut ladders, Some("other-reader-clock")).unwrap();
        assert!(view.books.contains_key(&key));
        view.apply(&quote, &mut ladders, Some("clock-a")).unwrap();
        assert!(!view.books.contains_key(&key));
        assert_eq!(myrmeon_core::strategy::builtins::field_value(&quote, "best_bid"), Some(10));
        assert_eq!(myrmeon_core::strategy::builtins::field_value(&quote, "best_ask"), None);

        let mut file_view = ReplayMarketView::default();
        let mut file_ladders = RecordedLadders::new();
        file_view.apply(&snapshot, &mut file_ladders, None).unwrap();
        file_view.apply(&quote, &mut file_ladders, None).unwrap();
        assert!(file_view.books.contains_key(&key));
    }

    #[test]
    fn quality_mapping_never_defaults_to_complete() {
        assert_eq!(
            continuity_for_quality("bounded_reconstructed").status,
            QualityStatus::Partial
        );
        assert_eq!(continuity_for_quality("unknown").status, QualityStatus::Partial);
    }

    fn f5_feed(format: HistoricalFormat, channel: ChannelKind) -> HistoricalFeedConfig {
        HistoricalFeedConfig {
            format,
            path: std::env::temp_dir().join(format!("myrmeon-f5-{:016x}.jsonl", getrandom::u64().unwrap())),
            binding: SourceBinding {
                alias: "clock".into(), venue: VenueId::new("binance-spot").unwrap(), product: Product::Spot,
                instrument: InstrumentId::new("BTCUSDT").unwrap(), channel,
                schema_version: myrmeon_core::wire_capabilities::BINANCE_SPOT_SCHEMA.into(),
                required_fields: vec![], required_depth: 0, freshness_ns: 100, authorized_scope: "data:spot:read".into(),
            },
            provenance: "fixture".into(), rules_version: "fixture".into(),
            dataset_instrument: None, expected_evidence_origin: None,
        }
    }

    fn f5_options(delay: i64) -> HistoricalFeedOptions {
        HistoricalFeedOptions { archive_visibility_delay_ns: Some(delay), ..Default::default() }
    }

    fn assert_visibility(quality: &SourceDataQuality, requested: Option<i64>, modeled: Option<i64>,
        clocks: (i64, i64, i64), shift: i64)
    {
        let report = quality.to_json();
        let visibility = report.get("visibility").unwrap();
        assert_eq!(visibility.get("requested_delay_ns"), Some(&requested.map_or(Json::Null, Json::int)));
        assert_eq!(visibility.int_field("applied_delay_ns"), Ok(modeled.unwrap_or(0)));
        assert_eq!(visibility.int_field("shift_ns"), Ok(shift));
        assert_eq!(report.get("archive_visibility") != Some(&Json::Null), modeled.is_some());
        let first = visibility.get("first_visible_event").unwrap();
        assert_eq!(first.int_field("occurred_at_ns"), Ok(clocks.0));
        assert_eq!(first.int_field("received_at_ns"), Ok(clocks.1));
        assert_eq!(first.int_field("available_at_ns"), Ok(clocks.2));
    }

    #[test]
    fn f5_synthetic_delay_precedes_rebase_window_and_dispatch() {
        let timeline = TimelineId::new("f5").unwrap();
        for (format, channel) in [
            (HistoricalFormat::SyntheticSpotBookJsonl, ChannelKind::BookSnapshot),
            (HistoricalFormat::SyntheticSpotObservationJsonl, ChannelKind::Observation),
        ] {
            let feed = f5_feed(format, channel);
            let row = r#"{"ts_ns":100,"bids":[{"price":"99","qty":"1"}],"asks":[{"price":"101","qty":"1"}],"last_price":"100","extra":1}"#;
            std::fs::write(&feed.path, row).unwrap();
            let feeds = [HistoricalSource { feed: feed.clone(), source_rank: 0 }];
            for (request, origin) in [(None, None), (Some(0), None), (Some(50), None), (Some(50), Some(1000))] {
                let delay = request.unwrap_or(0);
                let visible = origin.unwrap_or(100 + delay);
                let shift = visible - (100 + delay);
                let options = BTreeMap::from([(feed.binding.alias.clone(), HistoricalFeedOptions {
                    archive_visibility_delay_ns: request, logical_time_origin_ns: origin, ..Default::default()
                })]);
                let mut resident = HistoricalEventStream::load_with_options(&feeds, &timeline, &options).unwrap();
                resident.select_visibility_window(visible, visible).unwrap();
                let spooled = HistoricalEventStream::load_component(&feeds, &timeline, &options, Some((visible, visible))).unwrap();
                assert_eq!(resident.digest(), spooled.digest());
                for stream in [resident, spooled] {
                    let quality = &stream.quality().sources[0];
                    assert_eq!(quality.unknown_field_rows, 1);
                    assert_visibility(quality, request, Some(delay), (100 + shift, visible, visible), shift);
                    let mut driver = ReplayDriver::new(&stream, timeline.clone(), 10).unwrap();
                    let step = driver.next_step(&stream).unwrap().unwrap();
                    assert_eq!(step.event.occurred_at_ns, Some(100 + shift));
                    assert_eq!(step.event.received_at_ns, visible);
                    assert_eq!(step.event.available_at_ns, visible);
                    assert_eq!(step.logical_time.ticks_ns, visible);
                    assert_eq!(step.cut.cut_ref.available_at_ns, visible);
                }
            }
            for delay in [-1, i64::MAX] {
                assert!(LoadedHistoricalAdapter::load_with_options(feed.clone(), f5_options(delay), &timeline, 0).is_err());
            }
            std::fs::remove_file(feed.path).unwrap();
        }
    }

    #[test]
    fn f5_trade_zip_delay_is_required_and_applied_once_before_selection() {
        use std::io::Write;
        let timeline = TimelineId::new("f5").unwrap();
        for (format, channel, stream, csv) in [
            (HistoricalFormat::BinanceIndividualTradeZip, ChannelKind::IndividualTrade, "trades", "1,100,1,100,100,false,true"),
            (HistoricalFormat::BinanceAggregateTradeZip, ChannelKind::Trade, "aggTrades", "1,100,1,1,1,100,false,true"),
        ] {
            let mut feed = f5_feed(format, channel);
            feed.path.set_extension("zip");
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&feed.path).unwrap());
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            writer.start_file(format!("BTCUSDT-{stream}-2024-01-01.csv"), options).unwrap();
            writer.write_all(csv.as_bytes()).unwrap();
            writer.finish().unwrap();
            assert!(LoadedHistoricalAdapter::load(feed.clone(), &timeline, 0).is_err());
            for delay in [0, 50] {
                let occurred = 100_000_000;
                let visible = occurred + delay;
                let options = HistoricalFeedOptions { archive_visibility_window: Some((visible, visible)), ..f5_options(delay) };
                let adapter = LoadedHistoricalAdapter::load_with_options(feed.clone(), options, &timeline, 0).unwrap();
                assert_visibility(adapter.quality(), Some(delay), Some(delay), (occurred, visible, visible), 0);
                assert_eq!(adapter.events()[0].available_at_ns, visible);
                assert_eq!(adapter.quality().to_json().get("archive_visibility").unwrap()
                    .int_field("delay_from_exchange_trade_ns"), Ok(delay));
            }
            std::fs::remove_file(feed.path).unwrap();
        }
    }

    #[test]
    fn f5_recorded_clocks_preserve_receipt_and_visibility_and_reject_extra_delay() {
        let timeline = TimelineId::new("f5").unwrap();
        let native = f5_feed(HistoricalFormat::NormalizedMarketEventJsonl, ChannelKind::Observation);
        let payload = MarketPayload::Observation { close: Price::parse("100").unwrap(), volume: None };
        let event = synthesize_event(&native.binding, payload, 100, 120, 150, 1, 1, "observation".into(),
            &timeline, &native.provenance, &native.rules_version, Continuity::complete()).unwrap();
        std::fs::write(&native.path, event.to_json().canonical_bytes()).unwrap();
        let parquet = HistoricalFeedConfig { path: native.path.with_extension("parquet"),
            format: HistoricalFormat::NormalizedMarketEventParquet, ..native.clone() };
        crate::historical_parquet::normalize(&native, false, &parquet.path).unwrap();
        let book = b13_source(vec![b13_timing(100, 101, 105)], false).feed;
        let mut funding = f5_feed(HistoricalFormat::B13FundingObservationJsonl, ChannelKind::PerpFunding);
        funding.binding.product = Product::Perpetual;
        funding.binding.venue = VenueId::new("binance-usdm").unwrap();
        std::fs::write(&funding.path, r#"{"profile":"usdm-funding-observation/2","symbol":"BTCUSDT","funding_time":"2026-01-01T00:00:01Z","received_at":"2026-01-01T00:00:02Z","available_at":"2026-01-01T00:00:03Z","funding_rate":"0.0001"}"#).unwrap();
        let t = parse_utc_ns("2026-01-01T00:00:01Z").unwrap();
        let b13 = (t, t + 1_000_000_000, t + 2_000_000_000);
        for (feed, clocks) in [(native, (100, 120, 150)), (parquet, (100, 120, 150)), (book, b13), (funding, b13)] {
            for request in [None, Some(0)] {
                let options = HistoricalFeedOptions { archive_visibility_delay_ns: request, ..Default::default() };
                let adapter = LoadedHistoricalAdapter::load_with_options(feed.clone(), options, &timeline, 0).unwrap();
                assert_visibility(adapter.quality(), request, None, clocks, 0);
                assert_eq!(adapter.events()[0].available_at_ns, clocks.2);
            }
            let error = LoadedHistoricalAdapter::load_with_options(feed.clone(), f5_options(50), &timeline, 0).unwrap_err();
            assert!(error.to_string().contains("recorded receipt and availability clocks"));
            std::fs::remove_file(feed.path).unwrap();
        }
    }

    fn b13_timing(seed: i64, first: i64, last: i64) -> Json {
        Json::object().set("snapshot_last_update_id", Json::str(seed.to_string()))
            .set("event_first_update_id", Json::str(first.to_string()))
            .set("event_final_update_id", Json::str(last.to_string()))
    }

    fn b13_source(timings: Vec<Json>, conflicting_ask: bool) -> HistoricalSource {
        let path = std::env::temp_dir().join(format!("myrmeon-f3-{:016x}.json", getrandom::u64().unwrap()));
        let instrument = Json::parse(r#"{
            "instrument_id":"engineering:binance:BTCUSDT", "product_type":"spot_pair",
            "position_asset_id":"binance:BTC", "quote_asset_id":"binance:USDT",
            "quantity_unit":"BTC", "price_unit":"binance:USDT/BTC", "rules_version":"fixture",
            "price_tick":"1", "quantity_step":"1", "minimum_quantity":"1", "minimum_notional":"1"
        }"#).unwrap();
        let book = Json::parse(r#"{
            "instrument_id":"engineering:binance:BTCUSDT", "quality":"bounded_reconstructed",
            "event_time":"2026-01-01T00:00:01Z", "received_at":"2026-01-01T00:00:02Z",
            "bids":[{"price":"99","quantity":"5"}], "asks":[{"price":"100","quantity":"5"}]
        }"#).unwrap();
        let mut books: Vec<_> = (0..timings.len()).map(|i| book.clone().set("available_at", Json::str(
            if i == 0 { "2026-01-01T00:00:03Z" } else { "2026-01-01T00:00:04Z" }
        ))).collect();
        if conflicting_ask {
            let asks = Json::parse(r#"[{"price":"101","quantity":"5"}]"#).unwrap();
            books[1] = books[1].clone().set("asks", asks);
        }
        let document = Json::object().set("instrument", instrument)
            .set("books", Json::array(books)).set("timings", Json::array(timings));
        std::fs::write(&path, document.canonical_bytes()).unwrap();
        HistoricalSource { source_rank: 0, feed: HistoricalFeedConfig {
            format: HistoricalFormat::B13BinanceBookDataset, path,
            binding: SourceBinding {
                alias: "book".into(), venue: VenueId::new("binance-spot").unwrap(), product: Product::Spot,
                instrument: InstrumentId::new("BTCUSDT").unwrap(), channel: ChannelKind::BookSnapshot,
                schema_version: "binance-spot-book/2.5".into(), required_fields: vec![], required_depth: 1,
                freshness_ns: 6_000_000_000, authorized_scope: "data:spot:read".into(),
            },
            provenance: "b13:engineering:binance:BTCUSDT:UNRECORDED".into(), rules_version: "fixture".into(),
            dataset_instrument: None, expected_evidence_origin: None,
        }}
    }

    fn b13_streams(timings: Vec<Json>, window: Option<(i64, i64)>) -> [HistoricalEventStream; 2] {
        let timeline = TimelineId::new("f3").unwrap();
        let feeds = [b13_source(timings, false)];
        let mut resident = HistoricalEventStream::load(&feeds, &timeline).unwrap();
        if let Some((start, end)) = window {
            resident.select_visibility_window(start, end).unwrap();
        }
        let spooled = HistoricalEventStream::load_component(&feeds, &timeline, &BTreeMap::new(), window).unwrap();
        std::fs::remove_file(&feeds[0].feed.path).unwrap();
        assert_eq!(resident.digest(), spooled.digest());
        [resident, spooled]
    }

    #[test]
    fn f3_b13_conflicting_final_book_or_raw_diff_fails_before_deduplication() {
        let same_raw = |last| b13_timing(100, 101, last).set("event_raw_sha256", Json::str("repeated"));
        for source in [
            b13_source(vec![b13_timing(100, 101, 105), b13_timing(100, 102, 105)], true),
            b13_source(vec![same_raw(105), same_raw(106)], false),
        ] {
            let error = LoadedHistoricalAdapter::load(source.feed.clone(), &TimelineId::new("f3").unwrap(), 0)
                .unwrap_err();
            std::fs::remove_file(source.feed.path).unwrap();
            assert!(matches!(error, EconError::DuplicateConflict { .. }));
        }
    }

    #[test]
    fn f3_b13_same_time_splits_overlaps_and_repeats_preserve_consumed_depth() {
        use myrmeon_core::ids::Side;
        use myrmeon_core::simulation::{FeeSchedule, SimulatedBook};

        for (batches, duplicates) in [
            (vec![b13_timing(99, 101, 105)], 0),
            (vec![b13_timing(99, 101, 102), b13_timing(99, 103, 105)], 0),
            (vec![b13_timing(99, 98, 105), b13_timing(99, 101, 105), b13_timing(99, 99, 102),
                b13_timing(99, 100, 100)], 3),
            (vec![b13_timing(100, 99, 105)], 0),
        ] {
            let timings: Vec<_> = std::iter::once(b13_timing(99, 100, 100)).chain(batches).collect();
            let time = parse_utc_ns("2026-01-01T00:00:04Z").unwrap();
            for window in [None, Some((time, time))] {
                for stream in b13_streams(timings.clone(), window) {
                    assert_eq!(stream.duplicates_dropped(), duplicates);
                    let quality = &stream.quality().sources[0];
                    assert_eq!((quality.sequence_break_events, quality.quality_gap), (0, 0));
                    assert_eq!(quality.input_rows_total, quality.consumed_events);
                    if duplicates > 0 && window.is_none() {
                        assert!(stream.quality().accounting.str_field("proof").unwrap().contains("covered B13"));
                    }
                    assert!(quality.projected_sequence_jumps > 0);
                    let mut driver = ReplayDriver::new(&stream, TimelineId::new("f3").unwrap(), 10).unwrap();
                    let mut pool = SimulatedBook::default();
                    let buy = |pool: &mut SimulatedBook| pool.execute_ioc(Side::Buy, Price::parse("100").unwrap(),
                        Qty::parse("5").unwrap(), &FeeSchedule::default()).unwrap().filled_qty().unwrap();
                    let mut last = 0;
                    while let Some(step) = driver.next_step(&stream).unwrap() {
                        assert!(!step.new_liquidity_baseline);
                        assert_eq!(step.event.continuity.reason, "bounded_reconstruction");
                        assert!(step.event.native_occurrence_id.contains(":range:"));
                        last = step.event.source_sequence;
                        pool.observe(&step.cut.bids, &step.cut.asks).unwrap();
                        if last == 100 { assert_eq!(buy(&mut pool), Qty::parse("5").unwrap()); }
                    }
                    assert_eq!(last, 105);
                    if window.is_none() { assert!(buy(&mut pool).is_zero()); }
                }
            }
        }
    }

    #[test]
    fn f3_b13_gap_fences_images_until_a_fresh_snapshot_bridges() {
        let timings = vec![
            b13_timing(99, 100, 100), b13_timing(99, 102, 105), b13_timing(99, 106, 107),
            b13_timing(110, 112, 112), b13_timing(112, 113, 115), b13_timing(112, 116, 120),
        ];
        for stream in b13_streams(timings, None) {
            let quality = &stream.quality().sources[0];
            assert_eq!((quality.quality_gap, quality.unknown_depth_events), (3, 3));
            let mut driver = ReplayDriver::new(&stream, TimelineId::new("f3").unwrap(), 10).unwrap();
            for (last, gap, rebase) in [(100, false, false), (105, true, false), (107, true, false),
                (112, true, false), (115, false, true), (120, false, false)]
            {
                let step = driver.next_step(&stream).unwrap().unwrap();
                assert_eq!(step.event.source_sequence, last);
                assert_eq!(step.event.continuity.status == QualityStatus::Gap, gap);
                assert_eq!(step.cut.asks.is_empty(), gap);
                assert_eq!(step.new_liquidity_baseline, rebase);
            }
            assert!(driver.next_step(&stream).unwrap().is_none());
        }
    }

    #[test]
    fn f3_b13_first_batch_requires_a_seed_and_a_valid_covering_range() {
        let valid = b13_timing(100, 101, 105);
        for (timing, gap) in [
            (valid.clone(), false),
            (b13_timing(100, 98, 105), false),
            (b13_timing(100, 102, 105), true),
            (b13_timing(100, 106, 105), true),
            (valid.clone().set("snapshot_last_update_id", Json::Null), true),
            (valid.clone().set("event_first_update_id", Json::str("bad")), true),
            (valid.set("event_final_update_id", Json::Null), true),
        ] {
            let has_last = timing.str_field("event_final_update_id").is_ok();
            for stream in b13_streams(vec![timing], None) {
                let mut driver = ReplayDriver::new(&stream, TimelineId::new("f3").unwrap(), 10).unwrap();
                let step = driver.next_step(&stream).unwrap().unwrap();
                assert_eq!(step.event.continuity.status == QualityStatus::Gap, gap);
                assert_eq!(step.cut.asks.is_empty(), gap);
                if !has_last {
                    assert!(matches!(step.event.payload, MarketPayload::Book { update_id: None, .. }));
                    assert_eq!(step.event.source_sequence, 0);
                }
            }
        }
    }

    #[test]
    fn f1_window_uses_shared_producer_prefix_without_fencing_an_independent_clock() {
        let timeline = TimelineId::new("replay").unwrap();
        let scratch = std::env::temp_dir().join(format!("myrmeon-f1-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&scratch).unwrap();
        let mut feeds = Vec::new();
        let level = |price| Level { price: Price::from_raw(price), qty: Qty::from_raw(10) };
        for (alias, clock, channel, rows) in [
            ("snap", "reader", ChannelKind::BookSnapshot, &[(10, 2, 1), (40, 1, 9)][..]),
            ("diff", "reader", ChannelKind::BookDelta, &[(20, 1, 8), (30, 2, 2)][..]),
            ("quote", "other", ChannelKind::Quote, &[(22, 1, 1)][..]),
        ] {
            let binding = SourceBinding {
                alias: alias.into(), venue: VenueId::new("sim").unwrap(), product: Product::Spot,
                instrument: InstrumentId::new("BTCUSDT").unwrap(), channel,
                schema_version: "fixture/1".into(), required_fields: vec![], required_depth: 0,
                freshness_ns: 100, authorized_scope: "data:test".into(),
            };
            let path = scratch.join(format!("{alias}.jsonl"));
            let mut text = String::new();
            for &(time, generation, sequence) in rows {
                let payload = match channel {
                    ChannelKind::Quote => MarketPayload::Quote { bid: Some(Price::from_raw(90)), ask: None },
                    _ => MarketPayload::Book {
                        image: None, is_snapshot: channel == ChannelKind::BookSnapshot,
                        bids: vec![level(79)], asks: vec![level(if generation == 1 { 80 } else { 100 })],
                        update_id: Some(sequence),
                    },
                };
                let event = synthesize_event(&binding, payload, time, time, time, sequence, generation,
                    format!("{alias}-{time}"), &TimelineId::new(clock).unwrap(), "fixture", "v1",
                    Continuity::complete()).unwrap();
                text.push_str(&event.to_json().canonical_string());
                text.push('\n');
            }
            std::fs::write(&path, text).unwrap();
            feeds.push(HistoricalSource { source_rank: feeds.len() as u16, feed: HistoricalFeedConfig {
                format: HistoricalFormat::NormalizedMarketEventJsonl, path, binding,
                provenance: "fixture".into(), rules_version: "v1".into(), dataset_instrument: None,
                expected_evidence_origin: None,
            }});
        }
        let mut resident = HistoricalEventStream::load(&feeds, &timeline).unwrap();
        assert_eq!(resident.market_horizon("sim", Product::Spot, "BTCUSDT"), 30);
        let mut view = ReplayMarketView::default();
        let mut ladders = RecordedLadders::new();
        let mut baseline = resident.events()[0].clone();
        let mut delta = resident.events()[2].clone();
        view.apply(&baseline, &mut ladders, Some("reader")).unwrap();
        delta.source_generation = 3;
        assert!(view.apply(&delta, &mut ladders, Some("reader")).unwrap().unknown.is_some());
        assert!(view.books.is_empty());
        assert!(view.apply(&baseline, &mut ladders, Some("reader")).unwrap().stale_generation);
        baseline.source_generation = 3;
        baseline.source_sequence = 3;
        assert!(view.apply(&baseline, &mut ladders, Some("reader")).unwrap().new_baseline);

        resident.select_visibility_window(20, 40).unwrap();
        let spooled = HistoricalEventStream::load_component(&feeds, &timeline, &BTreeMap::new(), Some((20, 40))).unwrap();
        for stream in [&resident, &spooled] {
            assert_eq!(stream.quality().accounting.int_field("stale_generation_events_dropped"), Ok(2));
            let mut driver = ReplayDriver::new(stream, timeline.clone(), 100).unwrap();
            let quote = driver.next_step(stream).unwrap().unwrap();
            assert_eq!(quote.event.binding.alias, "quote");
            let next = driver.next_step(stream).unwrap().unwrap();
            assert_eq!(next.event.available_at_ns, 30);
            assert_eq!(next.cut.asks[0].price, Price::from_raw(100));
            assert!(!next.new_liquidity_baseline);
            assert!(driver.next_step(stream).unwrap().is_none());
        }
        for source in feeds { std::fs::remove_file(source.feed.path).unwrap(); }
        std::fs::remove_dir(scratch).unwrap();
    }

    #[test]
    fn round9_task14_component_spool_seeds_selected_delta_with_unselected_book_prefix() {
        let timeline = TimelineId::new("task14-book-prefix").unwrap();
        let mut binding = SourceBinding {
            alias: "snapshot".into(), venue: VenueId::new("sim").unwrap(), product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(), channel: ChannelKind::BookSnapshot,
            schema_version: "historical-prefix/1".into(), required_fields: vec![], required_depth: 0,
            freshness_ns: 0, authorized_scope: "data:task14:read".into(),
        };
        let scratch = std::env::temp_dir().join(format!("myrmeon-prefix-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&scratch).unwrap();
        let mut feeds = Vec::new();
        for (alias, times) in [("snapshot", &[(10i64, 1u64)][..]), ("delta", &[(20, 2), (30, 3), (40, 4)])] {
            let is_snapshot = alias == "snapshot";
            binding.alias = alias.into();
            binding.channel = if is_snapshot { ChannelKind::BookSnapshot } else { ChannelKind::BookDelta };
            let level = |price, qty| Level { price: Price::from_raw(price), qty: Qty::from_raw(qty) };
            let path = scratch.join(format!("{alias}.jsonl"));
            let mut data = String::new();
            for (time, sequence) in times.iter().copied() {
                let bids = match sequence {
                    1 => vec![level(100, 10)],
                    2 => vec![level(100, 31)],
                    _ => vec![],
                };
                let asks = match sequence {
                    1 => vec![level(105, 10)],
                    3 => vec![level(105, 38)],
                    _ => vec![level(105, 42)],
                };
                let event = synthesize_event(&binding,
                    MarketPayload::Book { image: None, is_snapshot, bids, asks, update_id: Some(sequence) },
                    time, time, time, sequence, 1, format!("book:{sequence}"), &timeline,
                    "task14/book", "historical-prefix/1", Continuity::complete()).unwrap();
                data.push_str(&event.to_json().canonical_string());
                data.push('\n');
            }
            std::fs::write(&path, data).unwrap();
            feeds.push(HistoricalSource { source_rank: feeds.len() as u16, feed: HistoricalFeedConfig {
                format: HistoricalFormat::NormalizedMarketEventJsonl, path,
                binding: binding.clone(), provenance: "task14/book".into(),
                rules_version: "historical-prefix/1".into(), dataset_instrument: None, expected_evidence_origin: None,
            }});
        }

        let window = (30, 30);
        let mut reference = HistoricalEventStream::load(&feeds, &timeline).unwrap();
        reference.select_visibility_window(window.0, window.1).unwrap();
        let spooled = HistoricalEventStream::load_component(&feeds, &timeline, &BTreeMap::new(), Some(window)).unwrap();
        let mut expected = ReplayDriver::new(&reference, timeline.clone(), 10).unwrap();
        let mut driver = ReplayDriver::new(&spooled, timeline, 10).unwrap();
        let expected = expected.next_step(&reference).unwrap().unwrap();
        let actual = driver.next_step(&spooled).unwrap().unwrap();
        assert_eq!(actual.cut, expected.cut);
        assert_eq!(actual.cut.bids[0].qty, Qty::from_raw(31));
        assert_eq!(actual.cut.asks[0].qty, Qty::from_raw(38));
        assert!(driver.next_step(&spooled).unwrap().is_none());
        for source in &feeds {
            std::fs::remove_file(&source.feed.path).unwrap();
        }
        std::fs::remove_dir(&scratch).unwrap();
    }
    /// T14 C2: an unindexed normalized JSONL source is read exactly once. The mandatory
    /// whole-file identity fingerprint is folded into the forward decode (no second read),
    /// the exact byte/row accounting is exposed, and the identity equals the sha256 of the
    /// recorded file bytes.
    #[test]
    fn round9_task14_unindexed_jsonl_identity_fingerprint_is_one_forward_pass() {
        let timeline = TimelineId::new("task14-jsonl").unwrap();
        let binding = SourceBinding {
            alias: "native-jsonl".into(),
            venue: VenueId::new("sim").unwrap(),
            product: Product::Spot,
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            channel: ChannelKind::Observation,
            schema_version: "task14-observation/1".into(),
            required_fields: vec!["close".into()],
            required_depth: 0,
            freshness_ns: 0,
            authorized_scope: "data:task14:read".into(),
        };
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("task14-tests")
            .join(format!("jsonl-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("native.jsonl");
        let mut text = String::new();
        for index in 0..200i64 {
            let at = 1_000 + index;
            let event = synthesize_event(
                &binding,
                MarketPayload::Observation {
                    close: Price::from_raw(100 + index),
                    volume: None,
                },
                at,
                at,
                at,
                (index + 1) as u64,
                1,
                format!("native:{}", index + 1),
                &timeline,
                "task14/jsonl",
                "task14-observation/1",
                Continuity::complete(),
            )
            .unwrap();
            text.push_str(&event.to_json().canonical_string());
            text.push('\n');
        }
        // Blank lines are counted by the decoder but never become events.
        text.push('\n');
        std::fs::write(&path, &text).unwrap();
        let file_bytes = std::fs::read(&path).unwrap();
        let expected_identity =
            myrmeon_core::sha256::hex(&myrmeon_core::sha256::sha256(&file_bytes));
        let feed = HistoricalFeedConfig {
            format: HistoricalFormat::NormalizedMarketEventJsonl,
            path: path.clone(),
            binding: binding.clone(),
            provenance: "task14/jsonl".into(),
            rules_version: "task14-observation/1".into(),
            dataset_instrument: None,
            expected_evidence_origin: None,
        };
        let loaded = LoadedHistoricalAdapter::load(feed.clone(), &timeline, 0).unwrap();
        assert_eq!(
            loaded.io_accounting.int_field("sequential_passes").unwrap(),
            1
        );
        assert_eq!(
            loaded.io_accounting.int_field("bytes_identity_read").unwrap(),
            file_bytes.len() as i64
        );
        assert_eq!(
            loaded.io_accounting.int_field("bytes_decoded").unwrap(),
            file_bytes.len() as i64
        );
        assert_eq!(
            loaded.io_accounting.int_field("decoded_rows").unwrap(),
            200
        );
        assert_eq!(loaded.quality.input_sha256, expected_identity);
        assert_eq!(loaded.quality.input_rows_total, 200);
        assert_eq!(loaded.events.len(), 200);
        let stream = HistoricalEventStream::from_adapters(vec![loaded]).unwrap();
        let input_io = stream
            .quality()
            .accounting
            .get("input_io")
            .expect("input_io accounting");
        assert_eq!(input_io.int_field("sequential_passes").unwrap(), 1);
        assert_eq!(input_io.int_field("decoded_rows").unwrap(), 200);
        assert_eq!(
            input_io.int_field("bytes_identity_read").unwrap(),
            file_bytes.len() as i64
        );
        let mut peer = feed.clone();
        peer.binding.alias = "second-projection".into();
        let feeds = [HistoricalSource { feed, source_rank: 1 }, HistoricalSource { feed: peer, source_rank: 0 }];
        let options = feeds.iter().map(|source| (source.feed.binding.alias.clone(),
            HistoricalFeedOptions { logical_time_origin_ns: Some(2_000), expected_interval_ns: Some(1), ..Default::default() },
        )).collect();
        let window = (2_150, 2_170);
        let mut resident = HistoricalEventStream::load_with_options(&feeds, &timeline, &options).unwrap();
        resident.select_visibility_window(window.0, window.1).unwrap();
        let spooled = HistoricalEventStream::load_component(&feeds, &timeline, &options, Some(window)).unwrap();
        assert!(spooled.events.is_empty());
        assert!(spooled.prior_market_events.is_empty());
        assert!(spooled.prior_spool.is_some());
        assert_eq!(spooled.len(), 42);
        assert_eq!(spooled.digest(), resident.digest());
        assert_eq!(spooled.source_digests(), resident.source_digests());
        assert_eq!(spooled.quality().to_json(), resident.quality().to_json());
        let mut a = ReplayDriver::new(&resident, timeline.clone(), 100).unwrap();
        let mut b = ReplayDriver::new(&spooled, timeline, 100).unwrap();
        for _ in 0..spooled.len() {
            let expected = a.next_step(&resident).unwrap().unwrap();
            let observed = b.next_step(&spooled).unwrap().unwrap();
            assert_eq!(expected.event, observed.event);
            assert_eq!(expected.cut, observed.cut);
            assert_eq!(expected.source_rank, observed.source_rank);
        }
        assert!(b.next_step(&spooled).unwrap().is_none());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
