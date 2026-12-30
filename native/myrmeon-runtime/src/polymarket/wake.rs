//! H1 wake layer: one ordered verification state per tracked own order.
//!
//! Private observations are read-only hints. A hint only advances a local
//! version and pulls the existing per-order reconciliation job forward; it
//! never books a fill. `covered_version` is what a REST query actually
//! covered. A stale cumulative read (for example 0 after a hint of 6) does not
//! cover the hint and keeps it pending with one bounded follow-up. The same
//! state also accepts a confirmed trade's transaction hash and hands it to the
//! existing finalized-receipt verifier, so a sufficiently evidenced private
//! report can reach the normal `VenueReport` path without ever being applied
//! from the WebSocket frame itself.
//!
//! There is no second queue and no per-hint HTTP: each tracked order already
//! owns exactly one job in `reconciliation::Scheduler`; this state only
//! controls that job's next due time and what its next query must cover.
use super::private_stream::{
    H1Config, MakerLeg, Observation, OrderObservation, StreamMetrics, TradeObservation,
};
use crate::reconciliation::JobWake;
use alloy_primitives::B256;
use myrmeon_core::{
    event::VenueReportKind,
    fixed::Qty,
    ids::{Digest, Side},
    json::Json,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const SEEN_CAP: usize = 4096;
const DEMAND_CAP: usize = 512;
const KNOWN_CAP: usize = 4096;
const AMBIGUOUS_KEYS: usize = 64;
const AMBIGUOUS_PER_KEY: usize = 32;

fn normalize_order_id(text: &str) -> Option<String> {
    let text = text.trim();
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("0x{}", hex.to_ascii_lowercase()))
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OrderBinding {
    /// Normalized venue order hash when it is already known. A recovered
    /// intent whose POST response was lost starts with `None` and binds later.
    pub(crate) order_id: Option<String>,
    pub(crate) client_id: String,
    pub(crate) condition: String,
    pub(crate) asset_id: String,
    pub(crate) side: Side,
    pub(crate) requested: Qty,
    pub(crate) order_kind: String,
    pub(crate) owner: String,
}

#[derive(Clone, Debug)]
enum Target<'a> {
    Order(&'a OrderObservation),
    Taker(&'a TradeObservation),
    Maker(&'a TradeObservation, &'a MakerLeg),
}

fn target_order_id(target: &Target) -> Option<String> {
    match target {
        Target::Order(row) => normalize_order_id(&row.order_id),
        Target::Taker(row) => row.taker_order_id.as_deref().and_then(normalize_order_id),
        Target::Maker(_, leg) => normalize_order_id(&leg.order_id),
    }
}

fn targets(observation: &Observation) -> Vec<Target<'_>> {
    match observation {
        Observation::Order(row) => vec![Target::Order(row)],
        Observation::Trade(row) => {
            let taker = row.taker_order_id.as_deref().and_then(normalize_order_id);
            let mut out = Vec::new();
            if taker.is_some() {
                out.push(Target::Taker(row));
            }
            for leg in &row.maker_orders {
                if leg.matched_amount.is_zero() {
                    continue;
                }
                if normalize_order_id(&leg.order_id) == taker {
                    continue;
                }
                out.push(Target::Maker(row, leg));
            }
            out
        }
    }
}

fn targets_for_order<'a>(observation: &'a Observation, order_id: &str) -> Vec<Target<'a>> {
    targets(observation)
        .into_iter()
        .filter(|target| target_order_id(target).as_deref() == Some(order_id))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DemandKind {
    Cumulative,
    Trade { trade_id: String },
}

#[derive(Clone, Debug)]
struct Demand {
    version: u64,
    kind: DemandKind,
    /// The hinted quantity this demand is about (cumulative quantity for an
    /// order frame; the own maker leg amount, or taker size, for a trade).
    matched: Qty,
    /// Cumulative hints can be covered by progress. Trade hints need an
    /// exact id or a matching receipt. Neither is a Core acknowledgement.
    covered: bool,
    /// Local hint lifecycle only. Never releases Core resources.
    /// Set for matching finalized adapter reports, not cumulative progress.
    settled: bool,
    /// Transaction linked by REST trade identity or a bound CONFIRMED frame.
    tx: Option<B256>,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ApplyEffect {
    pub(crate) advanced: bool,
    pub(crate) mismatch: bool,
}

#[derive(Clone, Debug, Default)]
struct SeenFrames {
    set: BTreeSet<u64>,
    order: VecDeque<u64>,
}
impl SeenFrames {
    fn insert(&mut self, fingerprint: u64) -> bool {
        if !self.set.insert(fingerprint) {
            return false;
        }
        self.order.push_back(fingerprint);
        while self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

#[derive(Default)]
struct Ambiguous {
    by_id: BTreeMap<String, VecDeque<Arc<Observation>>>,
    order: VecDeque<String>,
    total: usize,
}
impl Ambiguous {
    fn push(&mut self, id: String, observation: Arc<Observation>) {
        if !self.by_id.contains_key(&id) {
            while self.by_id.len() >= AMBIGUOUS_KEYS {
                let Some(old) = self.order.pop_front() else { break };
                if let Some(rows) = self.by_id.remove(&old) {
                    self.total = self.total.saturating_sub(rows.len());
                }
            }
            self.by_id.insert(id.clone(), VecDeque::new());
            self.order.push_back(id.clone());
        }
        let rows = self.by_id.get_mut(&id).expect("inserted");
        while rows.len() >= AMBIGUOUS_PER_KEY {
            if rows.pop_front().is_some() {
                self.total = self.total.saturating_sub(1);
            }
        }
        rows.push_back(observation);
        self.total = self.total.saturating_add(1);
    }
    fn take(&mut self, id: &str) -> Vec<Arc<Observation>> {
        let Some(rows) = self.by_id.remove(id) else { return Vec::new() };
        self.total = self.total.saturating_sub(rows.len());
        self.order.retain(|key| key != id);
        rows.into_iter().collect()
    }
}

#[derive(Default)]
pub(crate) struct HubCounters {
    pub(crate) observations: AtomicU64,
    pub(crate) duplicates: AtomicU64,
    pub(crate) ambiguous: AtomicU64,
    pub(crate) mismatched: AtomicU64,
    pub(crate) wakes: AtomicU64,
    pub(crate) dispatches: AtomicU64,
    pub(crate) followups: AtomicU64,
    unresolved_at_close: AtomicU64,
}

fn counter(value: &AtomicU64) -> i64 {
    i64::try_from(value.load(Ordering::Relaxed)).unwrap_or(i64::MAX)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct QueryEvidence {
    pub(crate) order_not_found: bool,
    /// Latest `clob_order_state` cumulative quantity seen in this query, if any.
    pub(crate) qty: Option<Qty>,
    pub(crate) status_terminal: bool,
    /// Trade ids (`id`) of belonging `/data/trades` rows.
    pub(crate) trade_ids: BTreeSet<String>,
    pub(crate) trade_txs: BTreeSet<(String, B256)>,
    pub(crate) report_txs: BTreeMap<B256, Option<Qty>>,
    /// Stable keys of belonging trade rows (`id:...` or content digest).
    pub(crate) trade_rows: BTreeSet<String>,
    /// Transaction hashes of belonging trade rows.
    pub(crate) tx_hashes: BTreeSet<B256>,
    pub(crate) scan_complete: bool,
    pub(crate) terminal_report_emitted: bool,
    /// A repeat verification is not another delivery or a Core ACK.
    pub(crate) terminal_rechecked: bool,
    /// A page started under another version cannot close a coverage gap.
    pub(crate) prior_page_epoch: bool,
    pub(crate) booked_qty: Qty,
    pub(crate) confirmed_txs: BTreeSet<B256>,
}

impl QueryEvidence {
    /// This adapter uses chain:transaction:log as the identity of each
    /// finalized report. Multiple logs for one tx are ambiguous without
    /// a leg mapping. Do not use an order-wide sum to resolve them.
    pub(crate) fn record_report_txs<'a>(&mut self, rows: impl Iterator<Item = (&'a str, Qty)>) {
        for (id, qty) in rows {
            let mut parts = id.split(':');
            let (Some("137"), Some(hash), Some(log), None) =
                (parts.next(), parts.next(), parts.next(), parts.next()) else { continue };
            if log.parse::<u64>().is_err() { continue; }
            let Ok(tx) = hash.parse::<B256>() else { continue };
            self.report_txs.entry(tx).and_modify(|x| *x = None).or_insert(Some(qty));
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct QueryOutcome {
    pub(crate) at: Instant,
    pub(crate) poll: Duration,
    pub(crate) dispatch_version: u64,
    pub(crate) evidence: QueryEvidence,
    pub(crate) error: Option<String>,
    pub(crate) rate_wait: Option<Duration>,
    pub(crate) pages_pending: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Dispatch {
    pub(crate) dispatch_version: u64,
    /// The query must re-read order state and, even when the cumulative value
    /// has not moved, run a fresh paginated `/data/trades` discovery pass.
    pub(crate) force_scan: bool,
    /// Confirmed private transaction hashes to feed the existing receipt
    /// verifier. They never become reports without `finalized()` checks.
    pub(crate) private_txs: Vec<B256>,
    pub(crate) already_in_flight: bool,
}

#[derive(Default)]
struct WatchState {
    latest_version: u64,
    dispatch_version: u64,
    covered_version: u64,
    in_flight: bool,
    need_followup: bool,
    attempts: u32,
    next_allowed: Option<Instant>,
    normal_due: Option<Instant>,
    scan_after: Option<Instant>,
    scan_version: u64,
    status_hint: Option<u64>,
    capacity_gap: Option<u64>,
    // A lost trade identity cannot be reconstructed from one cumulative read.
    trade_overflow: bool,
    // Set only AFTER successful terminal sink delivery. In-memory, per watch.
    forwarded: Option<(VenueReportKind, Qty, u64)>,
    last_hint_at: Option<Instant>,
    last_dispatch_at: Option<Instant>,
    dispatches: u64,
    followups: u64,
    duplicates: u64,
    mismatches: u64,
    dropped: u64,
    hinted_cumulative: Qty,
    booked_qty: Qty,
    demands: BTreeMap<String, Demand>,
    confirmed_txs: BTreeSet<B256>,
    failed_trades: BTreeMap<String, i64>,
    observed_qty: Option<Qty>,
    last_error: Option<String>,
    sealing: bool,
    terminal: bool,
}

impl WatchState {
    fn bump(&mut self) -> u64 {
        self.latest_version = self.latest_version.saturating_add(1);
        self.latest_version
    }

    // Delayed trade hints may duplicate already reported fills. Only
    // cumulative order frames can raise the cumulative high water mark.
    fn gap(&mut self) -> ApplyEffect {
        self.dropped = self.dropped.saturating_add(1);
        if self.capacity_gap.is_some_and(|v| v > self.dispatch_version) {
            return ApplyEffect::default();
        }
        let v = self.bump();
        self.capacity_gap = Some(v);
        ApplyEffect { advanced: true, mismatch: false }
    }

    fn ensure_demand_capacity(&mut self) {
        while self.demands.len() >= DEMAND_CAP {
            let oldest_done = self
                .demands
                .iter()
                .filter(|(_, d)| d.settled)
                .min_by_key(|(_, d)| d.version)
                .map(|(key, _)| key.clone());
            match oldest_done {
                Some(key) => {
                    self.demands.remove(&key);
                }
                None => break,
            }
        }
    }

    fn ingest_cumulative(&mut self, q: Qty, now: Instant) -> ApplyEffect {
        if self.terminal || q <= self.hinted_cumulative || q <= self.booked_qty {
            // A later old cumulative value never rolls back a larger hint; an
            // equal value on a different frame is the same fact.
            if self.terminal {
                self.dropped = self.dropped.saturating_add(1);
            }
            return ApplyEffect::default();
        }
        if !self.demands.contains_key("cum") {
            self.ensure_demand_capacity();
            if self.demands.len() >= DEMAND_CAP {
                // Preserve the scalar lower bound even if no demand slot is free.
                self.hinted_cumulative = q;
                return self.gap();
            }
        }
        let version = self.bump();
        self.last_hint_at = Some(now);
        self.hinted_cumulative = q;
        let entry = self.demands.entry("cum".into()).or_insert_with(|| Demand {
            version,
            kind: DemandKind::Cumulative,
            matched: q,
            covered: false,
            settled: false,
            tx: None,
        });
        entry.version = version;
        entry.matched = q;
        entry.covered = self.booked_qty >= q;
        entry.settled = self.booked_qty >= q;
        ApplyEffect { advanced: true, mismatch: false }
    }

    fn ingest_trade(
        &mut self,
        trade_id: &str,
        matched: Qty,
        tx: Option<B256>,
        class: TradeClass,
        ts: Option<i64>,
        now: Instant,
    ) -> ApplyEffect {
        if self.terminal || trade_id.is_empty() || matched.is_zero() {
            return ApplyEffect::default();
        }
        let key = format!("trade:{trade_id}");
        let failed = class == TradeClass::Failed;
        let at = ts.unwrap_or(0);
        if let Some(prev) = self.failed_trades.get(trade_id).copied() {
            if at <= prev || !failed && class != TradeClass::Confirmed {
                self.dropped = self.dropped.saturating_add(1);
                return ApplyEffect::default();
            }
        }
        if failed {
            if !self.failed_trades.contains_key(trade_id) && self.failed_trades.len() >= KNOWN_CAP {
                self.trade_overflow = true;
                return self.gap();
            }
            self.failed_trades.insert(trade_id.to_owned(), at);
            self.mismatches = self.mismatches.saturating_add(1);
        }
        let tx = if class == TradeClass::Confirmed {
            tx.filter(|hash| *hash != B256::ZERO)
        } else { None };
        let old = self.demands.get(&key).cloned();
        if let Some(prev) = &old {
            if !failed && (prev.matched != matched ||
                prev.tx.is_some() && tx.is_some() && prev.tx != tx) {
                self.mismatches = self.mismatches.saturating_add(1);
                return self.gap();
            }
            if !failed && (tx.is_none() || prev.tx == tx) {
                self.duplicates = self.duplicates.saturating_add(1);
                return ApplyEffect::default();
            }
        } else {
            self.ensure_demand_capacity();
            if self.demands.len() >= DEMAND_CAP {
                self.trade_overflow = true;
                return self.gap();
            }
        }
        // Even a FAILED message is only a request for an authoritative
        // refresh. It cannot settle a hint or undo an existing fill.
        let version = self.bump();
        self.last_hint_at = Some(now);
        self.demands.insert(key, Demand {
            version,
            kind: DemandKind::Trade { trade_id: trade_id.to_owned() },
            matched: old.map_or(matched, |d| d.matched),
            covered: false,
            settled: false,
            tx,
        });
        ApplyEffect { advanced: true, mismatch: failed }
    }

    fn recompute_covered(&mut self) {
        let uncovered = self
            .demands
            .values()
            .filter(|d| !(d.covered || d.settled))
            .map(|d| d.version)
            .chain(self.status_hint)
            .chain(self.capacity_gap)
            .min();
        let computed = match uncovered {
            Some(version) => version.saturating_sub(1),
            None => self.latest_version,
        };
        self.covered_version = self.covered_version.max(computed).min(self.latest_version);
        self.need_followup = uncovered.is_some();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TradeClass {
    Matched,
    Confirmed,
    Failed,
}

fn trade_class(status: Option<&str>) -> TradeClass {
    let status = status.unwrap_or_default().trim();
    let normalized = status.strip_prefix("TRADE_STATUS_").unwrap_or(status);
    match normalized {
        "FAILED" => TradeClass::Failed,
        "CONFIRMED" => TradeClass::Confirmed,
        _ => TradeClass::Matched,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalStep {
    Retry,
    Delivered,
    Rechecked,
}

pub(crate) struct OrderWatch {
    order_id: Mutex<String>,
    client_id: String,
    condition: String,
    asset_id: String,
    side: Side,
    requested: Qty,
    order_kind: String,
    owner: String,
    state: Mutex<WatchState>,
    waker: Mutex<Option<JobWake>>,
    finished: AtomicBool,
    counters: Arc<HubCounters>,
}

impl OrderWatch {
    fn new(binding: OrderBinding, counters: Arc<HubCounters>) -> Self {
        Self {
            order_id: Mutex::new(binding.order_id.clone().unwrap_or_default()),
            client_id: binding.client_id,
            condition: binding.condition,
            asset_id: binding.asset_id,
            side: binding.side,
            requested: binding.requested,
            order_kind: binding.order_kind,
            owner: binding.owner,
            state: Mutex::new(WatchState::default()),
            waker: Mutex::new(None),
            finished: AtomicBool::new(false),
            counters,
        }
    }

    pub(crate) fn order_id(&self) -> String {
        self.order_id.lock().map(|id| id.clone()).unwrap_or_default()
    }
    fn set_order_id(&self, id: &str) {
        if let Ok(mut current) = self.order_id.lock() {
            *current = id.to_owned();
        }
    }

    pub(crate) fn attach_waker(&self, wake: JobWake) {
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        let mut waker = self.waker.lock().unwrap();
        if !self.finished.load(Ordering::Acquire) {
            *waker = Some(wake);
        }
        drop(waker);
        self.wake_if_pending();
    }

    pub(crate) fn mark_finished(&self) {
        self.finished.store(true, Ordering::Release);
        if let Ok(mut waker) = self.waker.lock() {
            waker.take();
        }
    }

    fn wake_if_pending(&self) -> bool {
        if self.finished.load(Ordering::Acquire) {
            return false;
        }
        let state = self.state.lock().unwrap();
        if state.terminal || state.in_flight || state.latest_version <= state.covered_version {
            return false;
        }
        drop(state);
        if let Ok(waker) = self.waker.lock() {
            if let Some(wake) = waker.as_ref() {
                wake.wake();
                return true;
            }
        }
        false
    }

    fn text_ok(value: &Option<String>, expected: &str) -> bool {
        value.as_deref().is_none_or(|text| text.is_empty() || text == expected)
    }
    fn side_ok(value: &Option<String>, expected: Side) -> bool {
        value
            .as_deref()
            .filter(|text| !text.is_empty())
            .is_none_or(|text| Side::parse(text).ok() == Some(expected))
    }

    fn apply_target(&self, target: &Target, now: Instant) -> ApplyEffect {
        let order_id = self.order_id();
        let mut state = self.state.lock().unwrap();
        if !order_id.is_empty() && target_order_id(target).as_deref() != Some(order_id.as_str()) {
            state.mismatches = state.mismatches.saturating_add(1);
            return ApplyEffect { advanced: false, mismatch: true };
        }
        let mismatch = |state: &mut WatchState| -> ApplyEffect {
            state.mismatches = state.mismatches.saturating_add(1);
            ApplyEffect { advanced: false, mismatch: true }
        };
        if state.terminal { return ApplyEffect::default(); }
        match target {
            Target::Order(row) => {
                if !Self::text_ok(&row.owner, &self.owner)
                    || !Self::text_ok(&row.market, &self.condition)
                    || !Self::text_ok(&row.asset_id, &self.asset_id)
                    || !Self::side_ok(&row.side, self.side)
                    || !Self::text_ok(&row.order_type, &self.order_kind)
                {
                    return mismatch(&mut state);
                }
                if self.requested.is_positive() {
                    if row.size_matched > self.requested {
                        return mismatch(&mut state);
                    }
                    if let Some(original) = row.original_size {
                        if original != self.requested {
                            return mismatch(&mut state);
                        }
                    }
                }
                let mut effect = state.ingest_cumulative(row.size_matched, now);
                let cancel = matches!(row.event_kind.as_deref(), Some("CANCELLATION"))
                    || matches!(row.status.as_deref(), Some("CANCELED" | "CANCELLED" | "EXPIRED"));
                if cancel && state.status_hint.is_none() {
                    let version = state.bump();
                    state.status_hint = Some(version);
                    effect.advanced = true;
                }
                effect
            }
            Target::Taker(row) => {
                if !Self::text_ok(&row.owner, &self.owner)
                    || !Self::text_ok(&row.market, &self.condition)
                    || !Self::text_ok(&row.asset_id, &self.asset_id)
                    || !Self::side_ok(&row.side, self.side)
                {
                    return mismatch(&mut state);
                }
                let Some(matched) = row.size.filter(|q| q.is_positive()) else {
                    return ApplyEffect::default();
                };
                if self.requested.is_positive() && matched > self.requested {
                    return mismatch(&mut state);
                }
                state.ingest_trade(
                    &row.trade_id,
                    matched,
                    row.transaction_hash.filter(|_| row.owner.as_deref() == Some(self.owner.as_str())
                        && row.market.as_deref() == Some(self.condition.as_str())
                        && row.asset_id.as_deref() == Some(self.asset_id.as_str())
                        && row.side.as_deref().is_some_and(|s| !s.is_empty())),
                    trade_class(row.status.as_deref()),
                    row.timestamp,
                    now,
                )
            }
            Target::Maker(row, leg) => {
                if !Self::text_ok(&leg.owner, &self.owner)
                    || !Self::text_ok(&row.market, &self.condition)
                    || !Self::text_ok(&leg.asset_id, &self.asset_id)
                    || (leg.asset_id.is_none() && !Self::text_ok(&row.asset_id, &self.asset_id))
                    || !Self::side_ok(&leg.side, self.side)
                {
                    return mismatch(&mut state);
                }
                if self.requested.is_positive() && leg.matched_amount > self.requested {
                    return mismatch(&mut state);
                }
                state.ingest_trade(
                    &row.trade_id,
                    leg.matched_amount,
                    // Complementary top-level assets can wake the known
                    // maker order, but only a fully bound leg can seed a tx.
                    row.transaction_hash.filter(|_| leg.owner.as_deref() == Some(self.owner.as_str())
                        && row.market.as_deref() == Some(self.condition.as_str())
                        && leg.asset_id.as_deref() == Some(self.asset_id.as_str())
                        && row.asset_id.as_deref() == Some(self.asset_id.as_str())
                        && leg.side.as_deref().is_some_and(|s| !s.is_empty())),
                    trade_class(row.status.as_deref()),
                    row.timestamp,
                    now,
                )
            }
        }
    }

    /// Per-order earliest query time after a 429/backoff step. A hint wake
    /// that arrives earlier is a no-op until this time.
    pub(crate) fn gate(&self, now: Instant) -> Option<Duration> {
        let state = self.state.lock().unwrap();
        state
            .next_allowed
            .and_then(|at| at.checked_duration_since(now))
            .filter(|wait| !wait.is_zero())
    }

    pub(crate) fn begin_query(&self, now: Instant) -> Dispatch {
        let mut state = self.state.lock().unwrap();
        if state.in_flight {
            return Dispatch {
                dispatch_version: state.dispatch_version,
                force_scan: false,
                private_txs: Vec::new(),
                already_in_flight: true,
            };
        }
        let retry_discovery = state.need_followup;
        state.in_flight = true;
        state.need_followup = false;
        state.dispatch_version = state.latest_version;
        state.last_dispatch_at = Some(now);
        state.dispatches = state.dispatches.saturating_add(1);
        let force_scan = (retry_discovery || state.latest_version > state.covered_version) &&
            (state.scan_version < state.latest_version || state.scan_after.is_none_or(|at| now >= at));
        if force_scan { state.scan_version = state.latest_version; }
        let mut private_txs = BTreeSet::new();
        for demand in state.demands.values() {
            if demand.settled {
                continue;
            }
            if let Some(tx) = demand.tx {
                if !state.confirmed_txs.contains(&tx) {
                    private_txs.insert(tx);
                }
            }
        }
        self.counters.dispatches.fetch_add(1, Ordering::Relaxed);
        Dispatch {
            dispatch_version: state.dispatch_version,
            force_scan,
            private_txs: private_txs.into_iter().collect(),
            already_in_flight: false,
        }
    }

    /// Only the per-order reconciliation job calls this method. A hint
    /// arriving during the sink call must keep that same job alive. On the
    /// next coherent scan an identical terminal is checked, never sent twice.
    /// A contradictory terminal is retained as an explicit conflict.
    pub(crate) fn terminal_step(
        &self, version: u64, kind: VenueReportKind, qty: Qty, fresh_scan: bool,
        sink: impl FnOnce() -> bool,
    ) -> Result<TerminalStep, &'static str> {
        let previous = {
            let state = self.state.lock().unwrap();
            // A cumulative hint is a lower bound on any terminal quantity, even
            // when no table overflow was recorded. Never deliver a terminal cut
            // below an uncovered hint; the same job must first verify it.
            if qty < state.hinted_cumulative {
                return Ok(TerminalStep::Retry);
            }
            if state.capacity_gap.is_some() || state.forwarded.is_some() {
                if !fresh_scan {
                    return Ok(TerminalStep::Retry);
                }
            }
            state.forwarded
        };
        if !self.try_seal_terminal(version) {
            return Ok(TerminalStep::Retry);
        }
        if let Some((sent_kind, sent_qty, _)) = previous {
            return if sent_kind == kind && sent_qty == qty {
                Ok(TerminalStep::Rechecked)
            } else {
                Err("terminal conflict after adapter delivery")
            };
        }
        if !sink() {
            return Err("terminal report delivery failed");
        }
        self.state.lock().unwrap().forwarded = Some((kind, qty, version));
        Ok(TerminalStep::Delivered)
    }

    // Unverified stream activity can veto a cancel retry. It never proves OPEN.
    pub(super) fn clear_for_cancel_observation(&self) -> bool {
        !self.finished.load(Ordering::Acquire) && self.state.lock().is_ok_and(|state| {
            !state.in_flight && !state.sealing && !state.terminal && state.forwarded.is_none()
                && !state.need_followup && state.latest_version == state.covered_version
                && !state.trade_overflow && state.demands.values().all(|demand| demand.settled)
        })
    }

    pub(crate) fn terminal_recheck_pending(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.forwarded.is_some() && !state.terminal
    }

    /// Serialize the terminal decision with ingestion (never hold the
    /// state lock across sink delivery). A later version needs a fresh read.
    pub(crate) fn try_seal_terminal(&self, version: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.in_flight || state.terminal || state.sealing || version != state.dispatch_version
            || state.latest_version != version { return false; }
        // Keep ingesting observations until delivery resolves. An unsuccessful
        // sink cannot leave a deduped, unrecorded frame behind.
        state.sealing = true;
        true
    }

    pub(crate) fn finish_query(&self, outcome: QueryOutcome) {
        let mut state = self.state.lock().unwrap();
        state.in_flight = false;
        let dispatch = outcome.dispatch_version;
        let evidence = &outcome.evidence;
        state.booked_qty = evidence.booked_qty;
        if let Some(qty) = evidence.qty {
            state.observed_qty = Some(qty);
        }
        if let Some(error) = &outcome.error {
            state.last_error = Some(error.chars().take(240).collect());
        } else if evidence.terminal_report_emitted {
            state.last_error = None;
        }

        let terminal_seen = evidence.terminal_report_emitted || evidence.terminal_rechecked;
        // A rejected terminal delivery must leave the watch open.
        state.sealing = false;
        for tx in &evidence.confirmed_txs {
            if state.confirmed_txs.len() < KNOWN_CAP { state.confirmed_txs.insert(*tx); }
        }
        let booked = state.booked_qty;
        let mut by_tx = BTreeMap::<B256, usize>::new();
        let mut tx_by_trade = BTreeMap::<&str, Option<B256>>::new();
        for (id, tx) in &evidence.trade_txs {
            tx_by_trade.entry(id.as_str()).and_modify(|entry| *entry = None).or_insert(Some(*tx));
        }
        for demand in state.demands.values_mut() {
            if demand.version > dispatch { continue; }
            match &demand.kind {
                DemandKind::Cumulative => {
                    // A newer cumulative quantity proves the hint's *quantity*
                    // only together with a complete trade scan: a query that
                    // read the order without scanning (for example a follow-up
                    // that became due just before its scan backoff) must not
                    // cover the hint and let the early scan stand down before
                    // the hinted fill is actually discovered and booked.
                    if (evidence.qty.is_some_and(|q| q >= demand.matched) && evidence.scan_complete)
                        || booked >= demand.matched
                    {
                        demand.covered = true;
                    }
                    if booked >= demand.matched { demand.settled = true; }
                }
                DemandKind::Trade { trade_id } => {
                    if let Some(candidate) = tx_by_trade.get(trade_id.as_str()) {
                        if candidate.is_none() || demand.tx.is_some() && demand.tx != *candidate {
                            demand.tx = None;
                            demand.covered = false;
                            continue;
                        }
                        demand.tx = *candidate;
                        demand.covered = evidence.trade_ids.contains(trade_id);
                    }
                    if let Some(tx) = demand.tx {
                        *by_tx.entry(tx).or_default() += 1;
                    }
                }
            }
        }
        for demand in state.demands.values_mut() {
            if demand.version > dispatch { continue; }
            if let Some(tx) = demand.tx {
                if by_tx.get(&tx) == Some(&1)
                    && evidence.report_txs.get(&tx) == Some(&Some(demand.matched))
                    && evidence.confirmed_txs.contains(&tx)
                {
                    demand.covered = true;
                    demand.settled = true;
                }
            }
        }
        let clean = outcome.error.is_none() && outcome.rate_wait.is_none()
            && !outcome.pages_pending && !evidence.prior_page_epoch
            && dispatch == state.latest_version;
        let coherent_scan = clean && evidence.scan_complete
            && evidence.qty == Some(booked) && booked >= state.hinted_cumulative;
        // Overflow may hide distinct native trades: an open order with a
        // complete but lagging page cannot retire this duty. Keep bounded
        // discovery active until a coherent terminal scan. No synthetic fills.
        if state.capacity_gap.is_some_and(|v| v <= dispatch) && coherent_scan
            && (!state.trade_overflow || terminal_seen && evidence.status_terminal) {
            state.capacity_gap = None;
        }
        let late_unsettled = state.forwarded.is_some_and(|(_, _, sent)| {
            state.demands.values().any(|d| d.version > sent && !d.settled)
        });
        let terminal = terminal_seen && clean && state.capacity_gap.is_none() && !late_unsettled;
        if terminal {
            state.status_hint = None;
        } else if state.forwarded.is_some() && state.capacity_gap.is_none() {
            // Prevent both a stale terminal cut and a non-scanning follow-up
            // from closing this watch. Do not bump on every unsuccessful poll.
            state.capacity_gap = Some(state.latest_version);
        }
        state.terminal = terminal;
        state.recompute_covered();
        let pending = state.need_followup && !terminal;
        let base = outcome.poll.max(Duration::from_millis(1));
        let now = outcome.at;
        // An optional hint query must not move a scheduled REST poll back.
        // Retry-After is the one hard exception. Page continuations do not
        // consume the retry budget or decrement historical counters.
        if !outcome.pages_pending || outcome.error.is_some() {
            if state.normal_due.is_none_or(|due| due <= now) {
                state.normal_due = Some(now + base);
            }
            if pending {
                if state.scan_after.is_none_or(|due| due <= now) {
                    state.attempts = state.attempts.saturating_add(1);
                    let step = base.max(Duration::from_millis(20))
                        .saturating_mul(1u32 << state.attempts.saturating_sub(1).min(3));
                    state.scan_after = Some(now + step);
                }
                state.followups = state.followups.saturating_add(1);
                self.counters.followups.fetch_add(1, Ordering::Relaxed);
            } else {
                state.attempts = 0;
                state.scan_after = None;
            }
        }
        state.next_allowed = if let Some(wait) = outcome.rate_wait {
            Some(now + wait)
        } else if outcome.pages_pending && outcome.error.is_none() {
            None
        } else if pending || outcome.error.is_some() {
            // One coalesced continuation for a version missed in flight.
            let delay = if dispatch < state.latest_version { Duration::from_millis(20) } else { base };
            Some(state.normal_due.unwrap_or(now + base).min(now + delay))
        } else {
            None
        };
    }

    pub(crate) fn newer_signal(&self, version: u64) -> bool {
        let state = self.state.lock().unwrap();
        state.latest_version > version || state.demands.values().any(|d| !d.settled)
    }

    pub(crate) fn next_delay(&self, poll: Duration) -> Duration {
        let state = self.state.lock().unwrap();
        let next = state.next_allowed.or(state.normal_due);
        next.map_or(poll, |at| at.saturating_duration_since(Instant::now()))
            .max(Duration::from_millis(1))
    }

    fn snapshot_json(&self) -> Json {
        let state = self.state.lock().unwrap();
        let pending = state.demands.values().filter(|d| !d.settled).count();
        let uncovered = state.demands.values().filter(|d| !(d.covered || d.settled)).count();
        let next_in = state
            .next_allowed
            .map(|at| at.saturating_duration_since(Instant::now()).as_millis() as i64)
            .unwrap_or(0);
        Json::object()
            .set("order_id", Json::str(self.order_id()))
            .set("client_order_id", Json::str(&self.client_id))
            .set("latest_version", Json::int(state.latest_version as i64))
            .set("dispatch_version", Json::int(state.dispatch_version as i64))
            .set("covered_version", Json::int(state.covered_version as i64))
            .set("in_flight", Json::Bool(state.in_flight))
            .set("need_followup", Json::Bool(state.need_followup))
            .set("attempts", Json::int(i64::from(state.attempts)))
            .set("dispatches", Json::int(state.dispatches as i64))
            .set("followups", Json::int(state.followups as i64))
            .set("pending_fills", Json::int(pending as i64))
            .set("uncovered_hints", Json::int(uncovered as i64))
            .set("hinted_cumulative", Json::str(state.hinted_cumulative.to_canonical()))
            .set("booked_qty", Json::str(state.booked_qty.to_canonical()))
            .set(
                "observed_qty",
                state.observed_qty.map_or(Json::Null, |qty| Json::str(qty.to_canonical())),
            )
            .set("next_allowed_in_ms", Json::int(next_in))
            .set("coverage_gap", Json::Bool(state.capacity_gap.is_some()))
            .set("trade_identity_overflow", Json::Bool(state.trade_overflow))
            .set("terminal_recheck", Json::Bool(state.forwarded.is_some() && !state.terminal))
            .set("terminal_pending", Json::Bool(state.status_hint.is_some()))
            .set("terminal", Json::Bool(state.terminal))
            .set(
                "last_error",
                state.last_error.as_deref().map_or(Json::Null, Json::str),
            )
            .set("mismatches", Json::int(state.mismatches as i64))
            .set("dropped", Json::int(state.dropped as i64))
    }
}

pub(crate) struct HintHub {
    cfg: H1Config,
    orders: Mutex<BTreeMap<String, Arc<OrderWatch>>>,
    ambiguous: Mutex<Ambiguous>,
    seen: Mutex<SeenFrames>,
    counters: Arc<HubCounters>,
    stream: Arc<StreamMetrics>,
    /// Bounded, coalescing account-observation signal. Unknown/unattributable
    /// activity and stream gaps may only request one earlier account read; the
    /// observer owns its rate limit and nothing here claims an order.
    account_hint: Mutex<Option<crate::account_watch::AccountHint>>,
    gap_epoch: AtomicU64,
    status_errors: AtomicU64,
    status_signal: Option<std::sync::mpsc::SyncSender<()>>,
}

impl HintHub {
    pub(crate) fn new(cfg: H1Config) -> Arc<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        let path = cfg.status_file.clone();
        let hub = Arc::new(Self {
            status_signal: path.as_ref().map(|_| tx),
            cfg,
            orders: Mutex::new(BTreeMap::new()),
            ambiguous: Mutex::new(Ambiguous::default()),
            seen: Mutex::new(SeenFrames::default()),
            counters: Arc::new(HubCounters::default()),
            stream: Arc::new(StreamMetrics::default()),
            account_hint: Mutex::new(None),
            gap_epoch: AtomicU64::new(0),
            status_errors: AtomicU64::new(0),
        });
        if let Some(path) = path {
            let weak = Arc::downgrade(&hub);
            let task = std::thread::Builder::new().name("pm-h1-status".into()).spawn(move || {
                while rx.recv().is_ok() {
                    let Some(hub) = weak.upgrade() else { break };
                    if write_status_file(&path, &hub.status_json()).is_err() {
                        hub.status_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    drop(hub);
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            if task.is_err() { hub.status_errors.fetch_add(1, Ordering::Relaxed); }
        }
        hub
    }

    pub(crate) fn cfg(&self) -> &H1Config {
        &self.cfg
    }
    pub(crate) fn stream_metrics(&self) -> Arc<StreamMetrics> {
        self.stream.clone()
    }
    /// Attach the account observer's coalescing hint. This carries no order
    /// identity, no observation lease and no authority; it only asks the
    /// account reader to look sooner.
    pub(crate) fn bind_account(&self, account: &str) {
        *self.account_hint.lock().unwrap() =
            Some(crate::account_watch::account_hint_for(account));
    }
    fn notify_account(&self) {
        if let Ok(hint) = self.account_hint.lock() {
            if let Some(hint) = hint.as_ref() {
                hint.notify();
            }
        }
    }
    /// Accept one decoded frame. Frame-level dedupe happens before any order
    /// state is touched, so an identical retransmit neither advances a version
    /// nor refreshes a retry budget. Unknown order ids are kept in a bounded
    /// ambiguous index; they are never claimed as own or external.
    pub(crate) fn on_observation(self: &Arc<Self>, observation: Observation) {
        self.counters.observations.fetch_add(1, Ordering::Relaxed);
        {
            let mut seen = self.seen.lock().unwrap();
            if !seen.insert(observation.fingerprint()) {
                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        let now = Instant::now();
        let mut touched = false;
        let mut wake = false;
        // An unattributed target (not one of our bound orders) or a bound
        // frame that positively mismatches may indicate external activity.
        // It only requests an earlier bounded account observation.
        let mut account_signal = false;
        let observation = Arc::new(observation);
        for target in targets(&observation) {
            let Some(id) = target_order_id(&target) else { continue };
            // Lock order: orders -> ambiguous. Registration first publishes
            // under orders, then drains ambiguous. There is no insertion gap.
            let watch = {
                let orders = self.orders.lock().unwrap();
                let watch = orders.get(&id).cloned();
                if watch.is_none() {
                    self.ambiguous.lock().unwrap().push(id.clone(), observation.clone());
                }
                watch
            };
            match watch {
                Some(watch) => {
                    touched = true;
                    let effect = watch.apply_target(&target, now);
                    if effect.mismatch {
                        self.counters.mismatched.fetch_add(1, Ordering::Relaxed);
                        account_signal = true;
                    }
                    if effect.advanced {
                        wake |= watch.wake_if_pending();
                    }
                }
                None => {
                    self.counters.ambiguous.fetch_add(1, Ordering::Relaxed);
                    account_signal = true;
                }
            }
        }
        if account_signal {
            self.notify_account();
        }
        if wake {
            self.counters.wakes.fetch_add(1, Ordering::Relaxed);
        }
        if touched || wake {
            self.write_status(false);
        }
    }

    pub(crate) fn register(self: &Arc<Self>, binding: OrderBinding) -> Arc<OrderWatch> {
        let watch = Arc::new(OrderWatch::new(binding.clone(), self.counters.clone()));
        let known = binding.order_id.as_deref().and_then(normalize_order_id);
        if let Some(id) = known {
            watch.set_order_id(&id);
            self.orders.lock().unwrap().insert(id.clone(), watch.clone());
            self.bind_pending(&watch, &id);
        }
        self.write_status(false);
        watch
    }

    /// Bind a recovered/sending order id to its already-registered watch and
    /// replay the bounded ambiguous candidates that were waiting for it.
    pub(crate) fn bind(self: &Arc<Self>, watch: &Arc<OrderWatch>, order_id: &str) {
        let Some(id) = normalize_order_id(order_id) else { return };
        watch.set_order_id(&id);
        self.orders.lock().unwrap().insert(id.clone(), watch.clone());
        self.bind_pending(watch, &id);
        self.write_status(false);
    }

    fn bind_pending(self: &Arc<Self>, watch: &Arc<OrderWatch>, id: &str) {
        let pending = self.ambiguous.lock().unwrap().take(id);
        let now = Instant::now();
        for observation in pending {
            for target in targets_for_order(&observation, id) {
                let effect = watch.apply_target(&target, now);
                if effect.mismatch {
                    self.counters.mismatched.fetch_add(1, Ordering::Relaxed);
                }
                if effect.advanced && watch.wake_if_pending() {
                    self.counters.wakes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    pub(crate) fn unregister(self: &Arc<Self>, watch: &Arc<OrderWatch>) {
        watch.mark_finished();
        {
            let state = watch.state.lock().unwrap();
            if state.capacity_gap.is_some() || state.status_hint.is_some() || state.trade_overflow
                || state.demands.values().any(|d| !d.settled) {
                self.counters.unresolved_at_close.fetch_add(1, Ordering::Relaxed);
            }
        }
        let id = watch.order_id();
        if !id.is_empty() {
            let mut orders = self.orders.lock().unwrap();
            if orders.get(&id).is_some_and(|current| Arc::ptr_eq(current, watch)) {
                orders.remove(&id);
            }
        }
        self.write_status(true);
    }

    pub(crate) fn status_json(self: &Arc<Self>) -> Json {
        let mut orders = Vec::new();
        let mut pending_orders = 0i64;
        let mut covered_orders = 0i64;
        let mut in_flight = 0i64;
        let watches: Vec<_> = self.orders.lock().unwrap().values().cloned().collect();
        for watch in watches {
            let state = watch.state.lock().unwrap();
            if state.in_flight {
                in_flight += 1;
            }
            if state.need_followup || state.latest_version > state.covered_version {
                pending_orders += 1;
            } else if state.latest_version > 0 {
                covered_orders += 1;
            }
            drop(state);
            orders.push(watch.snapshot_json());
        }
        let stream = &self.stream;
        let connected = stream.connected.load(Ordering::Acquire);
        let generation = stream.generation.load(Ordering::Acquire);
        let status = Json::object()
            .set("schema", Json::str("myrmeon-polymarket-h1-status/1"))
            .set("enabled", Json::Bool(true))
            .set("connected", Json::Bool(connected))
            .set("subscribed", Json::Bool(stream.subscribed.load(Ordering::Acquire)))
            .set("auth_rejections", Json::int(counter(&stream.auth_rejections)))
            .set("stream_dropped", Json::int(counter(&stream.dropped)))
            .set("stream_gaps", Json::int(counter(&stream.gaps)))
            .set("queue_bytes", Json::int(counter(&stream.queue_bytes)))
            .set("quantity_source", Json::str("adapter_reports"))
            .set("unresolved_at_close", Json::int(counter(&self.counters.unresolved_at_close)))
            .set("status_errors", Json::int(counter(&self.status_errors)))
            .set("generation", Json::int(generation as i64))
            .set(
                "last_pong_ms",
                Json::int(stream.last_pong_ms.load(Ordering::Relaxed)),
            )
            .set(
                "last_connect_ms",
                Json::int(stream.last_connect_ms.load(Ordering::Relaxed)),
            )
            .set("connects", Json::int(counter(&stream.connects)))
            .set("reconnects", Json::int(counter(&stream.reconnects)))
            .set(
                "connect_failures",
                Json::int(counter(&stream.connect_failures)),
            )
            .set("observations", Json::int(counter(&self.counters.observations)))
            .set("decoded", Json::int(counter(&stream.observations)))
            .set("ignored_frames", Json::int(counter(&stream.ignored)))
            .set("duplicates", Json::int(counter(&self.counters.duplicates)))
            .set("ambiguous", Json::int(counter(&self.counters.ambiguous)))
            .set("mismatched", Json::int(counter(&self.counters.mismatched)))
            .set("wakes", Json::int(counter(&self.counters.wakes)))
            .set("dispatches", Json::int(counter(&self.counters.dispatches)))
            .set("followups", Json::int(counter(&self.counters.followups)))
            .set("queue_depth", Json::int(stream.queue_depth.load(Ordering::Relaxed)))
            .set("overflow", Json::int(counter(&stream.overflow)))
            .set("pending_orders", Json::int(pending_orders))
            .set("covered_orders", Json::int(covered_orders))
            .set("in_flight_orders", Json::int(in_flight))
            .set("tracked_orders", Json::int(orders.len() as i64))
            .set("orders", Json::array(orders));
        status
    }

    pub(crate) fn write_status(self: &Arc<Self>, _force: bool) {
        // The stream notification also signals connection/overflow gaps,
        // independently of whether diagnostics were enabled.
        let gap = self.stream.gaps.load(Ordering::Acquire);
        if self.gap_epoch.fetch_max(gap, Ordering::AcqRel) < gap {
            let watches: Vec<_> = self.orders.lock().unwrap().values().cloned().collect();
            *self.ambiguous.lock().unwrap() = Ambiguous::default();
            *self.seen.lock().unwrap() = SeenFrames::default();
            for watch in watches {
                let mut state = watch.state.lock().unwrap();
                if !state.terminal {
                    let v = state.bump();
                    state.capacity_gap = Some(v);
                    drop(state);
                    if watch.wake_if_pending() { self.counters.wakes.fetch_add(1, Ordering::Relaxed); }
                }
            }
            // A disconnect/reconnect or queue overflow leaves a wallet-wide
            // coverage gap. Ask the account observer to refresh sooner; this
            // still cannot claim or release any unbound order.
            self.notify_account();
        }
        if let Some(tx) = &self.status_signal { let _ = tx.try_send(()); }
    }
}

fn write_status_file(path: &Path, value: &Json) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)?;
        }
    }
    use std::io::Write;
    static TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(".myrmeon-h1-{}-{}.tmp", std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let written = file.write_all(value.canonical_string().as_bytes());
    drop(file);
    let outcome = written.and_then(|_| std::fs::rename(&temp, path));
    if outcome.is_err() { let _ = std::fs::remove_file(&temp); }
    outcome
}

/// Stable row key for `/data/trades` rows. Prefer the CLOB trade id; fall back
/// to a content digest so a synthetic peer without `id` still gets a fresh-row
/// signal that is not confused with an old row.
pub(crate) fn trade_row_key(row: &Json) -> String {
    if let Some(id) = row.get("id").and_then(Json::as_str).filter(|s| !s.is_empty()) {
        return format!("id:{id}");
    }
    format!("row:{}", Digest::of(&row.canonical_bytes()).hex())
}

#[cfg(test)]
mod evidence_regressions {
    use super::*;
    fn watch() -> OrderWatch {
        OrderWatch::new(OrderBinding {
            order_id: None, client_id:"order".into(), condition:"market".into(),
            asset_id:"17".into(), side: Side::Buy, requested: Qty::parse("10").unwrap(),
            order_kind:"GTC".into(), owner:"owner".into()
        }, Arc::new(HubCounters::default()))
    }
    fn trade(w:&OrderWatch, id:&str, tx:Option<B256>, class: TradeClass, ts:i64) -> ApplyEffect {
        w.state.lock().unwrap().ingest_trade(id, Qty::parse("2").unwrap(),tx,class,Some(ts),Instant::now())
    }
    fn finish(w:&OrderWatch, d:Dispatch, e:QueryEvidence) {
        w.finish_query(QueryOutcome {
            at:Instant::now(),poll:Duration::from_secs(2),dispatch_version:d.dispatch_version,
            evidence:e,error:None,rate_wait:None,pages_pending:false,
        });
    }
    #[test]
    fn one_row_cannot_cover_two_trades_or_settle_a_different_tx() {
        let w=watch();
        trade(&w,"A",Some(B256::repeat_byte(1)),TradeClass::Confirmed,1);
        trade(&w,"B",None,TradeClass::Matched,1);
        let d=w.begin_query(Instant::now());
        let mut e=QueryEvidence::default();
        e.trade_rows.insert("id:B".into());
        e.trade_ids.insert("B".into());
        let tx=B256::repeat_byte(2);
        e.trade_txs.insert(("B".into(),tx));
        e.confirmed_txs.insert(tx);
        e.booked_qty=Qty::parse("2").unwrap();
        e.qty=Some(e.booked_qty);
        e.report_txs.insert(tx,Some(e.booked_qty));
        finish(&w,d,e);
        let s=w.state.lock().unwrap();
        assert_eq!(s.covered_version,0);
        assert!(s.need_followup && s.demands["trade:B"].settled);
        assert!(!s.demands["trade:A"].covered && !s.demands["trade:A"].settled);
    }
    #[test]
    fn late_hint_does_not_double_count() {
        let w=watch();
        let d=w.begin_query(Instant::now());
        let mut e=QueryEvidence::default();
        e.booked_qty=Qty::parse("4").unwrap();
        e.trade_ids.insert("A".into());
        finish(&w,d,e);
        trade(&w,"A",None,TradeClass::Matched,1);
        let mut s=w.state.lock().unwrap();
        assert!(s.ingest_cumulative(Qty::parse("6").unwrap(),Instant::now()).advanced);
    }
    #[test]
    fn recheck_terminal_and_unseal_failed_delivery() {
        let w=watch();
        let d=w.begin_query(Instant::now());
        trade(&w,"A",None,TradeClass::Matched,1);
        assert!(!w.try_seal_terminal(d.dispatch_version));
        finish(&w,d,QueryEvidence::default());
        assert!(w.state.lock().unwrap().need_followup);
        let d=w.begin_query(Instant::now());
        assert!(w.try_seal_terminal(d.dispatch_version));
        finish(&w,d,QueryEvidence::default());
        assert!(!w.state.lock().unwrap().terminal);
    }
    #[test]
    fn matched_hash_rejected_and_failure_requires_corroboration() {
        let w=watch();
        trade(&w,"A",Some(B256::repeat_byte(1)),TradeClass::Matched,1);
        let d=w.begin_query(Instant::now());
        assert!(d.private_txs.is_empty());
        trade(&w,"A",None,TradeClass::Failed,5);
        assert!(!trade(&w,"A",Some(B256::repeat_byte(2)),TradeClass::Confirmed,2).advanced);
        finish(&w,d,QueryEvidence::default());
        let s=w.state.lock().unwrap();
        assert!(s.need_followup && !s.demands["trade:A"].settled);
    }
    #[test]
    fn stale_does_not_move_normal_deadline() {
        let w=watch();
        let d=w.begin_query(Instant::now());
        finish(&w,d,QueryEvidence::default());
        let due=w.state.lock().unwrap().normal_due;
        trade(&w,"A",None,TradeClass::Matched,1);
        for _ in 0..4 {
            let d=w.begin_query(Instant::now());
            finish(&w,d,QueryEvidence::default());
            let s=w.state.lock().unwrap();
            assert_eq!(s.normal_due,due);
            assert!(s.next_allowed<=due);
        }
    }
    #[test]
    fn covered_unsettled_survives_capacity_pressure() {
        let w=watch();
        trade(&w,"A",None,TradeClass::Matched,1);
        let d=w.begin_query(Instant::now());
        let mut e=QueryEvidence::default();
        e.trade_ids.insert("A".into());
        e.trade_txs.insert(("A".into(),B256::repeat_byte(3)));
        finish(&w,d,e);
        for i in 0..DEMAND_CAP { trade(&w,&format!("after{i}"),None,TradeClass::Matched,1); }
        let s=w.state.lock().unwrap();
        assert_eq!(s.demands.len(),DEMAND_CAP);
        assert!(s.demands["trade:A"].covered && !s.demands["trade:A"].settled);
        assert!(s.capacity_gap.is_some());
    }
    #[test]
    fn trade_id_without_hash_requires_later_discovery() {
        let w=watch();
        trade(&w, "A", None, TradeClass::Matched, 1);
        let d=w.begin_query(Instant::now());
        let mut e=QueryEvidence::default();
        e.trade_ids.insert("A".into());
        e.booked_qty=Qty::parse("2").unwrap();
        e.qty=Some(e.booked_qty);
        finish(&w,d,e);
        assert!(w.state.lock().unwrap().need_followup);
        let d=w.begin_query(Instant::now()+Duration::from_secs(3));
        assert!(d.force_scan);
        let mut e=QueryEvidence::default();
        e.trade_ids.insert("A".into());
        e.trade_txs.insert(("A".into(),B256::repeat_byte(2)));
        finish(&w,d,e);
        let s=w.state.lock().unwrap();
        assert!(s.demands["trade:A"].covered && !s.demands["trade:A"].settled);
    }
    #[test]
    fn new_gap_while_querying_supersedes_old_cut() {
        let w=watch();
        assert!(w.state.lock().unwrap().gap().advanced);
        let d=w.begin_query(Instant::now());
        assert!(w.state.lock().unwrap().gap().advanced);
        assert!(!w.state.lock().unwrap().gap().advanced);
        let mut e=QueryEvidence::default();
        e.scan_complete=true;
        finish(&w,d,e);
        assert!(w.state.lock().unwrap().capacity_gap.is_some());
    }
    /// T05: a cumulative hint may only be marked covered by a quantity read
    /// that also completed its trade scan. A follow-up that became due just
    /// before its scan backoff can read the new cumulative without scanning;
    /// it must not let the early scan stand down before the hinted fill is
    /// actually discovered and booked. The next complete scan then covers it.
    #[test]
    fn t05_quantity_read_without_complete_scan_does_not_cover_cumulative_hint() {
        let w = watch();
        let q6 = Qty::parse("6").unwrap();
        let q10 = Qty::parse("10").unwrap();
        assert!(w.state.lock().unwrap().ingest_cumulative(q6, Instant::now()).advanced);
        let d = w.begin_query(Instant::now());
        assert!(d.force_scan);
        let finish_fast = |w: &OrderWatch, d: Dispatch, evidence: QueryEvidence| {
            w.finish_query(QueryOutcome {
                at: Instant::now(),
                poll: Duration::from_millis(100),
                dispatch_version: d.dispatch_version,
                evidence,
                error: None,
                rate_wait: None,
                pages_pending: false,
            });
        };
        finish_fast(&w, d, QueryEvidence {
            qty: Some(Qty::ZERO),
            booked_qty: Qty::ZERO,
            scan_complete: true,
            ..QueryEvidence::default()
        });
        assert!(w.state.lock().unwrap().need_followup && w.state.lock().unwrap().covered_version == 0);

        std::thread::sleep(Duration::from_millis(120));
        let d = w.begin_query(Instant::now());
        assert!(d.force_scan);
        finish_fast(&w, d, QueryEvidence {
            qty: Some(q10),
            booked_qty: Qty::ZERO,
            scan_complete: false,
            ..QueryEvidence::default()
        });
        {
            let state = w.state.lock().unwrap();
            assert!(!state.demands["cum"].covered, "non-scanning quantity read covered the hint");
            assert!(!state.demands["cum"].settled);
            assert!(state.need_followup, "the hint must stay pending until a complete scan");
            assert_eq!(state.covered_version, 0);
        }
        // A later complete scan does cover the quantity (still not booked).
        std::thread::sleep(Duration::from_millis(260));
        let d = w.begin_query(Instant::now());
        assert!(d.force_scan);
        finish_fast(&w, d, QueryEvidence {
            qty: Some(q10),
            booked_qty: Qty::ZERO,
            scan_complete: true,
            ..QueryEvidence::default()
        });
        {
            let state = w.state.lock().unwrap();
            assert!(state.demands["cum"].covered);
            assert!(!state.demands["cum"].settled);
            assert!(!state.need_followup);
        }
    }
    #[test]
    fn failed_delivery_keeps_concurrent_hint() {
        let w=watch();
        let d=w.begin_query(Instant::now());
        assert!(w.try_seal_terminal(d.dispatch_version));
        assert!(!w.try_seal_terminal(d.dispatch_version));
        assert!(trade(&w, "B", None, TradeClass::Matched, 2).advanced);
        finish(&w,d,QueryEvidence::default());
        let s=w.state.lock().unwrap();
        assert!(s.need_followup && !s.terminal && !s.sealing);
    }
    #[test]
    fn multiple_logs_are_not_a_single_match() {
        let mut e=QueryEvidence::default();
        let tx=B256::repeat_byte(1);
        let a=format!("137:{tx:#x}:5");
        let b=format!("137:{tx:#x}:6");
        let qty=Qty::parse("2").unwrap();
        e.record_report_txs([(a.as_str(),qty),(b.as_str(),qty)].into_iter());
        assert_eq!(e.report_txs.get(&tx),Some(&None));
    }
    /// W04: a hint which arrives after the terminal version was sealed (during
    /// delivery) must keep the watch open even when the terminal report was
    /// accepted successfully; the delivered cut cannot cover the newer hint.
    #[test]
    fn successful_terminal_delivery_does_not_swallow_a_late_hint() {
        let w=watch();
        let d=w.begin_query(Instant::now());
        assert!(w.try_seal_terminal(d.dispatch_version));
        assert!(trade(&w,"late",None,TradeClass::Matched,2).advanced);
        let mut e=QueryEvidence::default();
        e.terminal_report_emitted=true;
        e.booked_qty=Qty::parse("2").unwrap();
        e.qty=Some(e.booked_qty);
        finish(&w,d,e);
        let s=w.state.lock().unwrap();
        assert!(!s.terminal, "a delivered terminal cut must not close the newer hint");
        assert!(s.need_followup);
        assert!(!s.demands["trade:late"].settled);
        assert_eq!(s.covered_version,0);
    }
    /// W06: a FAILED hint stays pending; an older confirmation cannot override
    /// it, while a newer CONFIRMED hint may supply the transaction for the
    /// existing receipt verifier.
    #[test]
    fn failed_trade_needs_newer_corroborated_confirmation() {
        let w=watch();
        assert!(trade(&w,"A",None,TradeClass::Failed,5).advanced);
        let d=w.begin_query(Instant::now());
        assert!(d.force_scan);
        let mut e=QueryEvidence::default();
        e.qty=Some(Qty::parse("0").unwrap());
        e.scan_complete=true;
        finish(&w,d,e);
        assert!(w.state.lock().unwrap().need_followup, "FAILED must not settle a trade");
        assert!(!trade(&w,"A",Some(B256::repeat_byte(9)),TradeClass::Confirmed,4).advanced,
            "an older confirmation cannot override a newer FAILED");
        assert!(trade(&w,"A",Some(B256::repeat_byte(9)),TradeClass::Confirmed,6).advanced);
        let next=w.begin_query(Instant::now()+Duration::from_secs(3));
        assert_eq!(next.private_txs,vec![B256::repeat_byte(9)]);
    }
    #[test]
    fn r2_uncovered_cumulative_hint_blocks_terminal_below_its_lower_bound() {
        let w = watch();
        let q = Qty::parse("2").unwrap();
        let now = Instant::now();
        assert!(w.state.lock().unwrap().ingest_cumulative(Qty::parse("6").unwrap(), now).advanced);
        let d = w.begin_query(now);
        assert!(d.force_scan);
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q,
            true, || panic!("terminal below an uncovered cumulative hint must not be delivered")),
            Ok(TerminalStep::Retry));
        finish(&w, d, QueryEvidence { qty: Some(q), booked_qty: q, status_terminal: true,
            scan_complete: true, ..QueryEvidence::default() });
        assert!(!w.state.lock().unwrap().terminal, "the uncovered lower bound keeps the job open");
        assert!(w.state.lock().unwrap().need_followup);
        // The same job's next coherent read reaches the hinted total; only then
        // may it deliver the terminal once.
        let d = w.begin_query(now + Duration::from_secs(2));
        let q = Qty::parse("6").unwrap();
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q, true, || true),
            Ok(TerminalStep::Delivered));
        finish(&w, d, QueryEvidence { qty: Some(q), booked_qty: q, status_terminal: true,
            terminal_report_emitted: true, scan_complete: true, ..QueryEvidence::default() });
        {
            let state = w.state.lock().unwrap();
            assert!(state.terminal);
            assert!(state.demands["cum"].settled);
        }
        assert!(!w.terminal_recheck_pending());
    }

    #[test]
    fn r2_terminal_sink_race_rechecks_without_double_delivery() {
        let w = watch();
        let q = Qty::parse("2").unwrap();
        let tx = B256::repeat_byte(9);
        let d = w.begin_query(Instant::now());
        let sent = w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q, false, || {
            assert!(trade(&w, "late", Some(tx), TradeClass::Confirmed, 5).advanced);
            true
        });
        assert_eq!(sent, Ok(TerminalStep::Delivered));
        finish(&w, d, QueryEvidence { terminal_report_emitted: true, booked_qty: q,
            qty: Some(q), status_terminal: true, ..QueryEvidence::default() });
        assert!(w.terminal_recheck_pending());

        let d = w.begin_query(Instant::now() + Duration::from_secs(3));
        assert!(d.force_scan);
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q,
            false, || panic!("old continuation cannot send again")), Ok(TerminalStep::Retry));
        finish(&w, d, QueryEvidence { scan_complete: true, prior_page_epoch: true,
            qty: Some(q), booked_qty: q, ..QueryEvidence::default() });
        assert!(w.terminal_recheck_pending());
        let d = w.begin_query(Instant::now() + Duration::from_secs(9));
        assert!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, Qty::parse("4").unwrap(),
            true, || panic!("contradictory terminal cannot be sent")).is_err());
        finish(&w, d, QueryEvidence::default());
        assert!(w.terminal_recheck_pending());
        let d = w.begin_query(Instant::now() + Duration::from_secs(20));
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q, true,
            || panic!("same terminal delivered twice")), Ok(TerminalStep::Rechecked));
        let mut e = QueryEvidence { qty: Some(q), booked_qty: q, status_terminal: true,
            terminal_rechecked: true, scan_complete: true, ..QueryEvidence::default() };
        e.confirmed_txs.insert(tx);
        e.report_txs.insert(tx, Some(q));
        finish(&w, d, e);
        assert!(w.state.lock().unwrap().terminal);
        assert!(!w.terminal_recheck_pending());
    }

    #[test]
    fn r2_failed_sink_has_no_delivery_key() {
        let w = watch();
        let d = w.begin_query(Instant::now());
        assert!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, Qty::ZERO,
            false, || false).is_err());
        finish(&w, d, QueryEvidence::default());
        assert!(w.state.lock().unwrap().forwarded.is_none());
        let d = w.begin_query(Instant::now());
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, Qty::ZERO,
            false, || true), Ok(TerminalStep::Delivered));
        finish(&w, d, QueryEvidence { terminal_report_emitted: true, status_terminal: true,
            qty: Some(Qty::ZERO), ..QueryEvidence::default() });
        assert!(!w.terminal_recheck_pending());
    }

    #[test]
    fn r2_overflow_survives_empty_pages_lag_and_retry_after() {
        let w = watch();
        let q = Qty::parse("6").unwrap();
        let now = Instant::now();
        for i in 0..=DEMAND_CAP {
            w.state.lock().unwrap().ingest_trade(&format!("id{i}"), Qty::parse("0.01").unwrap(),
                None, TradeClass::Matched, Some(1), now);
        }
        {
            let mut state = w.state.lock().unwrap();
            assert!(state.trade_overflow);
            assert_eq!(state.demands.len(), DEMAND_CAP);
            state.ingest_cumulative(q, now);
            assert_eq!(state.hinted_cumulative, q);
        }
        let d = w.begin_query(now);
        assert!(d.force_scan);
        finish(&w, d, QueryEvidence { qty: Some(Qty::ZERO), scan_complete: true,
            ..QueryEvidence::default() });
        assert!(w.state.lock().unwrap().capacity_gap.is_some());
        let d = w.begin_query(now + Duration::from_secs(3));
        let at = now + Duration::from_secs(3);
        w.finish_query(QueryOutcome { at, dispatch_version: d.dispatch_version,
            poll: Duration::from_secs(2), error: None, pages_pending: false,
            rate_wait: Some(Duration::from_secs(120)),
            evidence: QueryEvidence { qty: Some(q), booked_qty: q, scan_complete: true,
                ..QueryEvidence::default() } });
        assert_eq!(w.gate(at + Duration::from_secs(1)), Some(Duration::from_secs(119)));
        assert!(w.state.lock().unwrap().capacity_gap.is_some());
        let d = w.begin_query(at + Duration::from_secs(121));
        assert!(d.force_scan);
        finish(&w, d, QueryEvidence { scan_complete: true, qty: Some(q), booked_qty: q,
            ..QueryEvidence::default() });
        assert!(w.state.lock().unwrap().capacity_gap.is_some(), "still open, identity was dropped");
        let d = w.begin_query(at + Duration::from_secs(140));
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q,
            false, || panic!("no fresh page")), Ok(TerminalStep::Retry));
        assert_eq!(w.terminal_step(d.dispatch_version, VenueReportKind::Canceled, q,
            true, || true), Ok(TerminalStep::Delivered));
        finish(&w, d, QueryEvidence { scan_complete: true, qty: Some(q), booked_qty: q,
            status_terminal: true, terminal_report_emitted: true, ..QueryEvidence::default() });
        let state = w.state.lock().unwrap();
        assert!(state.terminal && state.capacity_gap.is_none());
        assert!(state.trade_overflow, "audit flag survives scan completion");
        assert_eq!(state.demands.len(), DEMAND_CAP);
        assert!(state.demands.values().all(|d| !d.settled));
    }

    #[test]
    fn r2_new_overflow_between_pages_invalidates_previous_epoch() {
        let w = watch();
        assert!(w.state.lock().unwrap().gap().advanced);
        let now = Instant::now();
        let d = w.begin_query(now);
        w.finish_query(QueryOutcome { at: now, dispatch_version: d.dispatch_version,
            poll: Duration::from_secs(2), error: None, pages_pending: true,
            rate_wait: None, evidence: QueryEvidence::default() });
        assert!(w.state.lock().unwrap().gap().advanced);
        assert!(!w.state.lock().unwrap().gap().advanced);
        let d = w.begin_query(now);
        finish(&w, d, QueryEvidence { prior_page_epoch: true, qty: Some(Qty::ZERO),
            scan_complete: true, ..QueryEvidence::default() });
        assert!(w.state.lock().unwrap().capacity_gap.is_some());
        let d = w.begin_query(now + Duration::from_secs(3));
        finish(&w, d, QueryEvidence { scan_complete: true, qty: Some(Qty::ZERO),
            ..QueryEvidence::default() });
        assert!(w.state.lock().unwrap().capacity_gap.is_none());
    }

    /// H13 adapter-side: concurrent status writers use unique temp files and
    /// an atomic replace; the published file always parses and no half-written
    /// temp file is left behind.
    #[test]
    fn status_file_replacement_is_atomic_and_leaves_no_temp_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "myrmeon-h1-status-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("h1.json");
        let value = Json::object()
            .set("schema", Json::str("myrmeon-polymarket-h1-status/1"))
            .set("n", Json::int(0));
        let mut writers = Vec::new();
        for worker in 0..4i64 {
            let path = path.clone();
            let value = value.clone();
            writers.push(std::thread::spawn(move || {
                for i in 0..25i64 {
                    write_status_file(&path, &value.clone().set("n", Json::int(worker * 100 + i))).unwrap();
                }
            }));
        }
        for writer in writers { writer.join().unwrap(); }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(Json::parse(&text).unwrap().int_field("n").is_ok(), "status file is half-written");
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["h1.json".to_owned()], "temp status files were left behind");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
