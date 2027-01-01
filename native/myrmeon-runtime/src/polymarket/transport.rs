//! Native CLOB orders. The scope and funds come from Service.
//! CLOB status and finalized on-chain fills are independent witnesses.
use super::{
    clob::Clob,
    invalid, market_outcomes, receipt,
    private_stream::{H1Config, Observation, UserStream},
    signing::{eoa_address, signed_order_for_intent, wire_amounts, OrderKind, OrderTarget, OrderTerms},
    wake::{OrderBinding, QueryEvidence, QueryOutcome, HintHub},
    wallet::{Kind, Polygon, Wallet},
    OutcomeAsset,
};
use crate::{
    adapter::VenueAdapterEvent,
    credentials::{Lease, Reference},
    gateway::{FirstWrite, PlacementRefusal, VenueTransport},
    jsonutil,
    native_http::Pending,
    protocol,
    service::ServiceConfig,
    venue::VenueTerminalWitness,
};
use crate::service::recovery_review::Failure as ReviewFailure;
use alloy_primitives::{Address, B256};
use myrmeon_core::{
    core::EconomicCore,
    error::{EconError, Result},
    event::{BuyBudget, ClaimPosition, VenueReport, VenueReportKind as K},
    fixed::{Bps, Cash, Price, Qty, SCALE},
    ids::{AccountId, AssetId, Digest, InstrumentId, Mode, Product, Side, VenueId},
    json::Json,
    native_order::NativeOrder,
    oms::{OrderEntry, OrderState},
    simulation::VenueTrade,
    time::{LogicalTime, TimelineId},
};
use k256::ecdsa::SigningKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[cfg(test)]
use std::{sync::mpsc, thread};

#[path = "recovery_lookup.rs"]
mod recovery_lookup;
#[path = "recovery_inventory.rs"]
mod recovery_inventory;
#[path = "recovery_history.rs"]
pub(crate) mod recovery_history;

const OWNER: &str = "00000000-0000-0000-0000-000000000000";
/// Bounded default wait when a 429 response carries no usable Retry-After.
const RATE_LIMIT_DEFAULT: Duration = Duration::from_millis(500);
const RATE_LIMIT_MAX: Duration = Duration::from_secs(60);
type Sink = Arc<dyn Fn(VenueAdapterEvent) -> bool + Send + Sync>;
fn now_ms() -> Result<u64> {
    u64::try_from(jsonutil::now_ns() / 1_000_000)
        .map_err(|_| invalid("wall clock before Unix epoch"))
}
fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json> {
    j.get(k).ok_or_else(|| invalid(k))
}
fn array<'a>(j: &'a Json, k: &str) -> Result<&'a [Json]> {
    field(j, k)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(k))
}
fn endpoint(j: &Json, k: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = j
        .str_field(k)?
        .parse()
        .map_err(|_| invalid("numeric local address required"))?;
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err(invalid("controlled endpoint requires loopback"));
    }
    Ok(addr)
}

mod cancel;
mod permissions;
mod registry;
pub(crate) use registry::{MarketCheck, MarketRegistry};

#[derive(Default)]
struct MarketRules {
    ticket_fees: BTreeMap<InstrumentId, Bps>,
    ticks: BTreeMap<InstrumentId, (i64, Result<Price>)>,
}

impl MarketRules {
    fn observe(&mut self, id: &InstrumentId, time: i64, tick: Result<Price>) {
        if self.ticks.get(id).is_none_or(|(last, _)| time >= *last) {
            self.ticks.insert(id.clone(), (time, tick));
        }
    }

    fn current(&self, id: &InstrumentId, bound: Price) -> Result<Price> {
        self.ticks.get(id).map_or(Ok(bound), |(_, tick)| tick.clone())
    }

    fn validate(&self, id: &InstrumentId, bound: Price, target: OrderTarget, price: Price) -> Result<()> {
        let current = self.current(id, bound)?;
        if current != bound && wire_amounts(target, price, current)? != wire_amounts(target, price, bound)? {
            return Err(invalid("changed tick would alter approved order amounts"));
        }
        if let OrderTarget::BuyCollateral(_) = target {
            let shares = wire_amounts(target, price, current)?.2;
            if shares > u128::from(u64::MAX) / 100 {
                return Err(invalid(&format!(
                    "quantity_microshares={shares}: expected at most {} at 0.000001 precision", u64::MAX / 100
                )));
            }
        }
        Ok(())
    }
}

fn tick_field(row: &Json, field: &str) -> Result<Price> {
    super::amounts::tick_rule(field, row.str_field(field).unwrap_or("<missing>"))
}

// Keep the refusal as the immediate typed cause across the preparation
// closure. Ordinary parse, network and signing errors carry no refusal.
#[derive(Debug)]
struct PreparationError(io::Error);
type PreparationResult<T> = std::result::Result<T, PreparationError>;

impl From<EconError> for PreparationError {
    fn from(error: EconError) -> Self { Self(io::Error::other(error)) }
}

impl From<PlacementRefusal> for PreparationError {
    fn from(reason: PlacementRefusal) -> Self { Self(io::Error::other(reason)) }
}

struct Client {
    live: bool,
    credential: Option<Lease>,
    clob: Clob,
    rpc_url: String,
    rpc: ureq::Agent,
    key: SigningKey,
    wallet: Wallet,
    venue: VenueId,
    account: AccountId,
    timeline: TimelineId,
    claims: BTreeMap<InstrumentId, (OutcomeAsset, Price)>,
    rolling_claims: std::sync::RwLock<BTreeMap<InstrumentId,(OutcomeAsset,Price)>>,
    rules: std::sync::RwLock<MarketRules>,
    claim_fees: BTreeMap<InstrumentId, Bps>,
    fee_bps: Bps,
    order_identities: PathBuf,
    sink: Sink,
    stopping: AtomicBool,
    active: AtomicUsize,
    capacity: usize,
    poll: Duration,
    /// Present only when `venue.h1` is explicitly enabled. Off by default.
    hints: Option<Arc<HintHub>>,
    /// Account-scoped 429/Retry-After gate shared by all REST readers on this
    /// client. Hint wakeups never bypass it.
    rate_until: std::sync::Mutex<Option<Instant>>,
    cancel_monitors: cancel::Monitors,
}
struct Permit(Arc<Client>);
impl Drop for Permit {
    fn drop(&mut self) { self.0.active.fetch_sub(1, Ordering::AcqRel); }
}

pub(crate) struct Transport {
    scheduler: crate::reconciliation::Scheduler,
    client: Arc<Client>,
    addr: String,
    capability: String,
    /// H1 user-stream task and bounded dispatcher. `None` when H1 is off and
    /// for read-only recovery preparations.
    stream: std::sync::Mutex<Option<UserStream>>,
}

/// A validated read-only client before it is attached to the Service's report sink.
///
/// Recovery must observe the venue before the live scheduler starts, while the
/// credential lease may only be held once.  `prepare` builds that client and
/// `activate` moves the same lease/client into the live Transport afterwards.
pub(crate) struct PreparedPolymarket {
    scoped_recovery: bool,
    client: Arc<Client>,
    addr: String,
    capability: String,
}
#[derive(Default)]
struct Pages {
    cursor: Option<String>,
    seen: BTreeSet<String>,
}
#[derive(Default)]
struct RecoveryScan {
    pages: Pages,
    pending: std::collections::VecDeque<B256>,
    inspected: BTreeSet<B256>,
    last_page: bool,
    // Only receipts independently confirmed during this pass count toward coverage.
    verified: BTreeSet<B256>,
}

// These finalized facts survive a failed discovery pass. The candidate stays
// separate from Tracked.order until one complete pass confirms every receipt.
const DISCOVERY_CONFLICT: &str = "conflicting signed orders for recovered liability";
struct DiscoveredOrder {
    order: B256,
    conflicted: bool,
    receipts: BTreeMap<B256, Vec<(ChainPosition, VenueReport)>>,
}

impl RecoveryScan {
    fn has_more(&self) -> bool {
        self.pages.cursor.is_some() || !self.pending.is_empty()
    }
}

/// One finalized-witness view shared by every own-order check in a single
/// observation. Transaction receipts are fetched at most once per tx, so a
/// receipt shared by several orders is not re-read for each order.
#[derive(Default)]
struct WitnessCache {
    chain: Option<Json>,
    finalized: Option<Json>,
    by_tx: BTreeMap<B256, Option<Json>>,
    cancel_deadline: Option<Instant>,
    strict_recovery_rpc: bool,
}

#[derive(Clone)]
struct Tracked {
    client_id: String,
    order: B256,
    metadata: B256,
    claim: OutcomeAsset,
    side: Side,
    price: Price,
    requested: Qty,
    maker_units: u128,
    terms: OrderTerms,
}

/// A resting order's verified constraints survive page and receipt retries.
/// A private wake only requests observation. It cannot supply a bound.
#[derive(Default)]
struct RestingConstraints {
    startup_miss: bool,
    highest: Option<Qty>,
    terminal: Option<(Qty, OrderStatus)>,
    required: BTreeSet<B256>,
    discovery: Option<DiscoveredOrder>,
}

impl RestingConstraints {
    fn record_discovery(&mut self, order: B256, tx: B256, rows: Vec<(ChainPosition, VenueReport)>) -> Result<()> {
        let found = self.discovery.get_or_insert_with(|| DiscoveredOrder {
            order, conflicted: false, receipts: BTreeMap::new(),
        });
        if found.order != order {
            // A later omission of either finalized hash cannot resolve a split.
            found.conflicted = true;
            return Err(invalid(DISCOVERY_CONFLICT));
        }
        if found.receipts.contains_key(&tx) {
            return self.verify_discovery(tx, &rows);
        }
        // A repeat must prove the original rows without adding their quantity
        // again. Keep even an unrepresentable total from losing a required tx.
        self.required.insert(tx);
        let prior = self.highest.unwrap_or(Qty::ZERO);
        self.highest = Some(rows.iter().try_fold(prior, |sum, (_, row)| sum.checked_add(row.qty))?);
        found.receipts.insert(tx, rows);
        Ok(())
    }

    fn verify_discovery(&self, tx: B256, reports: &[(ChainPosition, VenueReport)]) -> Result<()> {
        if self.discovery.as_ref().and_then(|d| d.receipts.get(&tx)).is_some_and(|rows| rows != reports) {
            return Err(invalid("finalized CLOB discovery receipt changed"));
        }
        Ok(())
    }

    fn observe(&mut self, qty: Qty, status: OrderStatus) -> Result<()> {
        if self.highest.is_some_and(|prior| qty < prior) {
            return Err(invalid("interrupted CLOB cumulative regressed"));
        }
        // A higher verified cumulative also fences a stale prior terminal.
        self.highest = Some(qty);
        if self.terminal.is_some_and(|prior| prior != (qty, status)) {
            return Err(invalid("interrupted CLOB terminal changed"));
        }
        if status != OrderStatus::Open {
            self.terminal = Some((qty, status));
        }
        Ok(())
    }
}

/// One owned handoff from read-only startup to the same account's monitors.
/// Unresolved observations never enter the economic evidence batch.
#[derive(Default)]
pub(crate) struct RestingRecovery(BTreeMap<String, RestingClaim>);

struct RestingClaim {
    venue: VenueId,
    account: AccountId,
    funder: Address,
    tracked: Tracked,
    bounds: RestingConstraints,
}

impl RestingRecovery {
    fn take(&mut self, client: &Client, current: &mut Tracked) -> Result<RestingConstraints> {
        let Some(claim) = self.0.remove(&current.client_id) else {
            return Ok(RestingConstraints::default());
        };
        let prior = claim.tracked;
        let candidate = claim.bounds.discovery.as_ref().map_or(prior.order, |d| d.order);
        if client.venue != claim.venue || client.account != claim.account || client.wallet.funder != claim.funder
            || current.client_id != prior.client_id || current.metadata != prior.metadata
            || current.claim != prior.claim || current.side != prior.side || current.price != prior.price
            || current.requested != prior.requested || current.maker_units != prior.maker_units
            || current.terms.kind != prior.terms.kind || current.terms.expiration_s != prior.terms.expiration_s
            || current.terms.post_only != prior.terms.post_only
            || (!current.terms.kind.rests() && claim.bounds.discovery.is_none() && !claim.bounds.startup_miss)
            || candidate == B256::ZERO || (prior.order != B256::ZERO && prior.order != candidate)
            || (current.order != B256::ZERO && current.order != candidate)
        {
            return Err(invalid("CLOB startup constraint belongs to another order"));
        }
        // An interrupted discovery leaves prior.order zero. Even a matching
        // preparation appearing since startup cannot skip the complete scan.
        current.order = prior.order;
        Ok(claim.bounds)
    }
}

type ChainPosition = (u64, u64);

fn execution_price(gross: Cash, shares: Cash) -> Result<Price> {
    let px = myrmeon_core::fixed::scale_ratio(gross, SCALE, shares.raw(), false)?;
    Ok(Price::from_raw(
        i64::try_from(px.raw()).map_err(|_| invalid("execution price range"))?,
    ))
}

fn chain_position(observation: &Json, fill: &Json) -> Result<ChainPosition> {
    let height = observation.str_field("height")?.parse().map_err(|_| invalid("fill block height"))?;
    let index = fill.str_field("log_index")?.parse().map_err(|_| invalid("fill log index"))?;
    Ok((height, index))
}

fn chain_order<T>(mut rows: Vec<(ChainPosition, T)>) -> impl Iterator<Item = T> {
    rows.sort_by_key(|(position, _)| *position);
    rows.into_iter().map(|(_, row)| row)
}

struct RecoveredOrderEvidence {
    trades: Vec<(ChainPosition, VenueTrade)>,
    terminal: Option<VenueTerminalWitness>,
    open: bool,
    venue_order_id: String,
}

impl RecoveredOrderEvidence {
    fn verify_local(&self, entry: &OrderEntry) -> Result<()> {
        let mismatch = || invalid("reobserved CLOB order differs from the recovered order");
        let state_matches = match (self.open, self.terminal.as_ref()) {
            (true, None) => entry.terminal_cumulative_qty.is_none() && match entry.state {
                OrderState::Acked => entry.filled_qty.is_zero(),
                OrderState::PartiallyFilled => entry.filled_qty.is_positive(),
                _ => false,
            },
            (false, Some(witness)) => {
                let cumulative = Cash::from(witness.cumulative_qty);
                entry.filled_qty == cumulative && entry.terminal_cumulative_qty == Some(cumulative)
                    && matches!((entry.state, witness.report.kind),
                        (OrderState::Filled, K::FilledCumulative)
                        | (OrderState::Canceled, K::Canceled)
                        | (OrderState::Expired, K::Expired))
            }
            _ => false,
        };
        if !state_matches || entry.venue_order_id.as_deref() != Some(&self.venue_order_id)
            || self.trades.len() != entry.fills.len() {
            return Err(mismatch());
        }
        let mut local: BTreeMap<_, _> = entry.fills.iter().map(|f| (f.native_trade_id.as_str(), f)).collect();
        let mut cumulative = Cash::ZERO;
        let mut fees = Cash::ZERO;
        let mut principal = Cash::ZERO;
        for (_, trade) in &self.trades {
            let fill = local.remove(trade.native_trade_id.as_str()).ok_or_else(mismatch)?;
            if trade.instrument.as_ref() != Some(&entry.instrument) || trade.client_order_id != entry.client_order_id.as_str()
                || trade.side != entry.side || trade.venue_order_id != self.venue_order_id
                || fill.venue_order_id != self.venue_order_id || fill.qty != Cash::from(trade.qty)
                || fill.fee != trade.fee || trade.fee_asset.as_ref() != Some(&fill.fee_asset)
                || fill.price != trade.price || Some(recovery_history::posted_amount(entry.side, fill)?) != trade.gross_quote
                || fill.claim_position.is_some() && fill.claim_position != trade.claim_position {
                return Err(mismatch());
            }
            cumulative = cumulative.checked_add(fill.qty)?;
            fees = fees.checked_add(fill.fee)?;
            principal = principal.checked_add(trade.gross_quote.ok_or_else(mismatch)?)?;
        }
        if !local.is_empty() || cumulative != entry.filled_qty || fees != entry.fees
            || (entry.buy_budget.is_some() && principal != entry.spent_principal) {
            return Err(mismatch());
        }
        Ok(())
    }
}

/// A restored partial can have an UNKNOWN observation, or a historical
/// ACKED receipt with fills. Keep the first complete observation separate
/// from live delivery so an incomplete page cannot replace a booked trade.
struct ResumedPartial {
    // A resumed UNKNOWN needs a state correction. A subsequent interruption
    // already has a delivered partial in the monitor's seen map.
    order: Option<OrderEntry>,
    scanned: BTreeSet<B256>,
    finalized: BTreeMap<String, (ChainPosition, VenueReport)>,
}

impl ResumedPartial {
    fn new(order: &OrderEntry) -> Option<Box<Self>> {
        (order.filled_qty.is_positive()
            && matches!(order.state, OrderState::Unknown | OrderState::Acked | OrderState::PartiallyFilled))
            .then(|| Box::new(Self {
                order: Some(order.clone()), scanned: BTreeSet::new(), finalized: BTreeMap::new(),
            }))
    }

    fn interrupted() -> Box<Self> {
        Box::new(Self { order: None, scanned: BTreeSet::new(), finalized: BTreeMap::new() })
    }

    fn stage(&mut self, position: ChainPosition, report: VenueReport) -> Result<()> {
        let id = report.native_trade_id.clone().ok_or_else(|| invalid("missing finalized trade id"))?;
        if self.finalized.get(&id).is_some_and(|(p, r)| *p != position || r != &report) {
            return Err(invalid("conflicting finalized fill"));
        }
        self.finalized.insert(id, (position, report));
        Ok(())
    }

    fn verify(&self, tracked: &Tracked, qty: Qty, status: OrderStatus,
        seen: &BTreeMap<String, VenueReport>) -> Result<BTreeSet<String>> {
        let mismatch = || invalid("recovered CLOB partial differs from booked execution");
        let hash = format!("{:#x}", tracked.order);
        // The CLOB can still say LIVE when the last finalized fill brings
        // an observed partial to its full size. Deliver that execution after
        // the exact receipt checks below. Never grant a full-size OPEN ACK.
        if qty > tracked.requested || status == OrderStatus::Open && qty == tracked.requested
            && self.order.as_ref().is_some_and(|o| o.state != OrderState::PartiallyFilled) {
            return Err(mismatch());
        }
        let mut total = Qty::ZERO;
        for (_, row) in self.finalized.values() {
            if row.kind != K::PartiallyFilled || row.instrument != tracked.claim.instrument
                || row.venue_order_id != hash || row.client_order_id != tracked.client_id
                || !row.qty.is_positive() || row.gross_quote.is_none()
            { return Err(mismatch()); }
            total = total.checked_add(row.qty)?;
        }
        if total != qty { return Err(mismatch()); }
        let Some(order) = &self.order else {
            if seen.is_empty() || seen.iter().any(|(id, old)| self.finalized.get(id).is_none_or(|(_, row)| old != row)) {
                return Err(mismatch());
            }
            return Ok(seen.keys().cloned().collect());
        };
        if order.venue_order_id.as_deref() != Some(&hash)
            || order.client_order_id.as_str() != tracked.client_id || order.instrument != tracked.claim.instrument
            || order.side != tracked.side || order.terminal_cumulative_qty.is_some()
            || Cash::from(qty) < order.filled_qty
        { return Err(mismatch()); }
        let mut booked = Cash::ZERO;
        let mut fees = Cash::ZERO;
        let mut ids = BTreeSet::new();
        for fill in &order.fills {
            let (_, row) = self.finalized.get(&fill.native_trade_id).ok_or_else(mismatch)?;
            if !ids.insert(fill.native_trade_id.clone()) || fill.venue_order_id != hash
                || fill.qty != Cash::from(row.qty) || fill.price != row.price || fill.fee != row.fee
                || fill.fee_asset != row.fee_asset || Some(recovery_history::posted_amount(order.side, fill)?) != row.gross_quote
                || fill.claim_position.is_some() && fill.claim_position != row.claim_position
            { return Err(mismatch()); }
            booked = booked.checked_add(fill.qty)?;
            fees = fees.checked_add(fill.fee)?;
        }
        if booked != order.filled_qty || fees != order.fees { return Err(mismatch()); }
        Ok(ids)
    }
}

struct RecoveryOrderBundle {
    observation: crate::recovery::RecoveryOrderObservation,
    trades: Vec<(ChainPosition, VenueTrade)>,
    terminal: Option<VenueTerminalWitness>,
}

/// Check an OPEN CLOB order's cumulative matched quantity against both the
/// durable local fills and the finalized fills recovered from the venue.
/// Local fills are not independent proof when the CLOB query omits them, and
/// the union (deduplicated by native trade id) must not exceed or fall short of
/// the venue's cumulative quantity. A missing local fill may be supplied by the
/// venue; a missing venue fill may not be supplied by local data alone.
fn verify_open_cumulative(
    q: Qty,
    local_filled_qty: Cash,
    local_fills: &[(String, Cash)],
    venue_trades: &[(String, Cash)],
) -> Result<()> {
    let mut local = BTreeMap::<String, Cash>::new();
    let mut local_total = Cash::ZERO;
    for (id, qty) in local_fills {
        if local.insert(id.clone(), *qty).is_some() {
            return Err(invalid("duplicate local fill while checking OPEN cumulative"));
        }
        local_total = local_total.checked_add(*qty)?;
    }
    if local_total != local_filled_qty {
        return Err(invalid("local filled quantity disagrees with local fill details"));
    }
    let mut venue = BTreeMap::<String, Cash>::new();
    for (id, qty) in venue_trades {
        if venue.insert(id.clone(), *qty).is_some() {
            return Err(invalid("duplicate recovered CLOB trade while checking OPEN cumulative"));
        }
    }
    for (id, local_qty) in &local {
        match venue.get(id) {
            Some(venue_qty) if venue_qty == local_qty => {}
            Some(_) => return Err(invalid("recovered CLOB fill disagrees with local fill quantity")),
            None => return Err(invalid("local fill absent from recovered CLOB trades")),
        }
    }
    // Every local fill was matched above, so the native trade-id union is the
    // venue map plus any venue-only fills (none are dropped).
    let union = venue.values().try_fold(Cash::ZERO, |sum, qty| sum.checked_add(*qty))?;
    if union != Cash::from(q) {
        return Err(invalid("OPEN CLOB cumulative disagrees with local and recovered fills"));
    }
    Ok(())
}

/// Distinguish a positive contradiction from missing/unfinalized evidence.
/// Everything not positively classified as a contradiction stays UNKNOWN and
/// blocks the liability verdict.
fn recovery_failure_state(error: &EconError) -> crate::recovery::RecoveryOrderState {
    let text = error.to_string();
    let contradiction = [
        "conflicting replayed CLOB market",
        "multiple clients claim one CLOB order hash",
        "invalid recorded CLOB order hash",
        "durable CLOB identity disagrees with the economic journal",
        "conflicting recovered venue trades",
        "conflicting finalized fill",
        DISCOVERY_CONFLICT,
        "signed economic intent disagrees with finalized order",
        recovery_lookup::CONFLICT,
        "CLOB returned another order or market",
        "CLOB resting quantity or expiration disagrees with approval",
        "CLOB cumulative outside approved order quantity",
        "CLOB cumulative disagrees with finalized fills",
        "matched CLOB order has no finalized fill",
        "finalized recovery report is not a fill",
        "duplicate recovered terminal witness",
        "duplicate local fill while checking OPEN cumulative",
        "duplicate recovered CLOB trade while checking OPEN cumulative",
        "local filled quantity disagrees with local fill details",
        "recovered CLOB fill disagrees with local fill quantity",
        "local fill absent from recovered CLOB trades",
        "OPEN CLOB cumulative disagrees with local and recovered fills",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    if contradiction {
        crate::recovery::RecoveryOrderState::Conflict
    } else {
        crate::recovery::RecoveryOrderState::Unknown
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum OrderStatus {
    Open,
    Matched,
    Canceled,
    Expired,
}

fn terminal_kind(kind: OrderKind, status: OrderStatus, full: bool, qty: Qty) -> Result<K> {
    match (kind, status, full) {
        (_, OrderStatus::Matched, true) => Ok(K::FilledCumulative),
        (OrderKind::Fak, OrderStatus::Matched, false) => Ok(K::Canceled),
        (OrderKind::Fok, OrderStatus::Canceled, false) if !qty.is_zero() => {
            Err(invalid("FOK transaction contradicts all-or-none execution"))
        }
        (_, OrderStatus::Canceled, _) => Ok(K::Canceled),
        (_, OrderStatus::Expired, _) => Ok(K::Expired),
        _ => Err(invalid("CLOB reports a full match without fully settled size")),
    }
}

fn placement_hash(value: &Json) -> Option<B256> {
    let id = value.as_str()?;
    if id.len() != 66 || !id.starts_with("0x") {
        return None;
    }
    id.parse().ok().filter(|hash| *hash != B256::ZERO)
}

fn placement_result(order: B256, terms: OrderTerms, status: u16, body: &Json, reused: bool) -> (K, Option<String>) {
    let unknown = (K::Unknown, None);
    let Some(fields) = body.as_object() else { return unknown; };
    if order == B256::ZERO { return unknown; }
    // Only an absent field on a fresh, single request can use connection
    // provenance. Null, empty, malformed and foreign IDs all contradict binding.
    let identified = match body.get("orderID") {
        Some(id) if placement_hash(id) == Some(order) => true,
        None if !reused => false,
        _ => return unknown,
    };
    let Ok(success) = body.config_bool("success") else { return unknown; };
    if status == 200 && success == Some(true) {
        let valid = identified && fields.iter().all(|(key, value)| match key.as_str() {
            "success" | "orderID" => true,
            "status" => matches!(value.as_str(), Some("live" | "matched" | "delayed" | "unmatched")),
            "errorMsg" => value.as_str() == Some(""),
            "transactionsHashes" => value.as_array().is_some_and(|hashes|
                hashes.iter().all(|hash| placement_hash(hash).is_some())),
            "tradeIDs" => value.as_array().is_some_and(|ids|
                ids.iter().all(|id| id.as_str().is_some_and(|s| !s.is_empty()))),
            "makingAmount" | "takingAmount" => value.as_str().is_some(),
            _ => false,
        });
        return if valid && fields.contains_key("status") { (K::Accepted, None) } else { unknown };
    }
    // Keep the two proven single-order envelopes disjoint. Batch/alias
    // fields or accompanying status, trade or fill data rule out a refusal.
    let key = match (status, success) {
        (200, Some(false)) => "errorMsg",
        (400, None | Some(false)) => "error",
        _ => return unknown,
    };
    if fields.keys().any(|k| k != key && k != "success" && k != "orderID") {
        return unknown;
    }
    let reason = body.get(key).and_then(Json::as_str);
    // Only emit fixed tags. A free-form response may contain private details.
    let tag = match reason {
        Some("not enough balance / allowance") => "BALANCE_OR_ALLOWANCE",
        Some("invalid expiration") if terms.kind == OrderKind::Gtd => "INVALID_EXPIRATION",
        Some("invalid post-only order: order crosses book") if terms.post_only => "POST_ONLY_WOULD_CROSS",
        Some("order couldn't be fully filled. FOK orders are fully filled or killed.") if terms.kind == OrderKind::Fok => "FOK_NOT_FILLED",
        Some("no orders found to match with FAK order. FAK orders are partially filled or killed if no match is found.") if terms.kind == OrderKind::Fak => "FAK_NO_MATCH",
        _ => return (K::Unknown, None),
    };
    (K::Rejected, Some(format!("polymarket:reject:{status}:{tag}")))
}

fn unresolved_reply(response: &Option<std::io::Result<crate::native_http::Response>>) -> String {
    use std::io::ErrorKind;
    let reason = match response {
        None => "NO_RESPONSE_HANDLE",
        Some(Err(e)) => match e.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => "TIMEOUT",
            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => "DISCONNECTED",
            ErrorKind::InvalidData => "INVALID_RESPONSE",
            _ => "READ_ERROR",
        },
        Some(Ok(r)) => return format!("polymarket:unresolved:HTTP_{}_{}", r.status,
            if r.reused { "REUSED" } else { "FRESH" }),
    };
    format!("polymarket:unresolved:{reason}")
}

#[test]
fn unresolved_reply_does_not_log_raw_errors() {
    let response = Some(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "private")));
    assert_eq!(unresolved_reply(&response), "polymarket:unresolved:TIMEOUT");
    let response = Some(Ok(crate::native_http::Response {
        status: 400, reused: true, body: Json::str("private"), retry_after: None,
    }));
    assert_eq!(unresolved_reply(&response), "polymarket:unresolved:HTTP_400_REUSED");
}

#[test]
fn rejection_provenance_requires_exact_terms_identity_and_whitelisted_text() {
    let order = B256::repeat_byte(7);
    let body = Json::object().set("error", Json::str("not enough balance / allowance"));
    assert_eq!(placement_result(order, OrderTerms::FAK, 400, &body, false),
        (K::Rejected, Some("polymarket:reject:400:BALANCE_OR_ALLOWANCE".into())));
    for (status, row, reused) in [
        (400, body.clone(), true),
        (400, body.clone().set("orderID", Json::str("other")), false),
        (403, body.clone(), false),
        (400, body.clone().set("success", Json::Bool(true)), false),
        (400, body.set("error", Json::str("not enough balance / allowance: private")), false),
    ] {
        assert_eq!(placement_result(order, OrderTerms::FAK, status, &row, reused), (K::Unknown, None));
    }
    for (terms, text, tag) in [
        (OrderTerms::new(OrderKind::Fok, None, false).unwrap(), "order couldn't be fully filled. FOK orders are fully filled or killed.", "FOK_NOT_FILLED"),
        (OrderTerms::FAK, "no orders found to match with FAK order. FAK orders are partially filled or killed if no match is found.", "FAK_NO_MATCH"),
        (OrderTerms::new(OrderKind::Gtd, Some(1), false).unwrap(), "invalid expiration", "INVALID_EXPIRATION"),
        (OrderTerms::new(OrderKind::Gtc, None, true).unwrap(), "invalid post-only order: order crosses book", "POST_ONLY_WOULD_CROSS"),
    ] {
        let row = Json::object().set("success", Json::Bool(false))
            .set("orderID", Json::str(format!("{order:#x}"))).set("errorMsg", Json::str(text));
        assert_eq!(placement_result(order, terms, 200, &row, true),
            (K::Rejected, Some(format!("polymarket:reject:200:{tag}"))));
        let wrong = OrderTerms::new(OrderKind::Gtc, None, false).unwrap();
        assert_eq!(placement_result(order, wrong, 200, &row, true), (K::Unknown, None));
    }
}

#[test]
fn late_unbound_rejection_cannot_retire_a_reused_order() {
    let order = B256::repeat_byte(7);
    let body = Json::object().set("error", Json::str("not enough balance / allowance"));
    assert_eq!(placement_result(order, OrderTerms::FAK, 400, &body, true), (K::Unknown, None));
    let bound = body.set("orderID", Json::str(format!("{order:#x}")));
    assert_eq!(placement_result(order, OrderTerms::FAK, 400, &bound, true).0, K::Rejected);
}

fn order_terms(native: Option<&NativeOrder>) -> Result<OrderTerms> {
    match native {
        Some(order) => OrderTerms::new(
            OrderKind::parse(&order.order_type)?,
            order.expiration,
            order.post_only.unwrap_or(false),
        ),
        None => Ok(OrderTerms::FAK),
    }
}

fn order_target(
    terms: OrderTerms,
    side: Side,
    quantity: Qty,
    budget: Option<BuyBudget>,
) -> Result<OrderTarget> {
    match (terms.kind.rests(), side, budget) {
        (true, _, None) | (false, Side::Sell, None) if quantity.is_positive() => {
            Ok(OrderTarget::Shares(side, quantity))
        }
        (false, Side::Buy, Some(b)) if quantity.is_zero() => {
            Ok(OrderTarget::BuyCollateral(b.max_principal))
        }
        _ => Err(invalid("CLOB order unit does not match financial approval")),
    }
}

impl Transport {
    pub(crate) fn observe_ticks(&self, events: &[myrmeon_core::market::NormalizedMarketEvent]) {
        use myrmeon_core::market::MarketPayload;
        for event in events {
            let changed = event.continuity.reason == "POLYMARKET_TICK_SIZE_CHANGED";
            if !changed && !matches!(event.payload, MarketPayload::Book { is_snapshot: true, .. }) {
                continue;
            }
            let Some(raw) = event.rules_version.strip_prefix("pm.tick:") else { continue };
            let id = &event.binding.instrument;
            if event.binding.venue != self.client.venue
                || event.binding.product != Product::PredictionClaim
                || (!self.client.claims.contains_key(id) && self.rolling_claim(id).is_err()) {
                continue;
            }
            let field = if changed { "new_tick_size" } else { "tick_size" };
            let tick = super::amounts::tick_rule(field, raw);
            if let Ok(mut rules) = self.client.rules.write() {
                rules.observe(id, event.occurred_at_ns.unwrap_or(event.received_at_ns), tick);
            }
        }
    }

    #[cfg(feature="interval")]
    pub(crate) fn verify_rolling_opening(&self, pair:&myrmeon_core::core::IntervalPair, rows:&Json)->Result<()> {
        let client=&self.client;
        if !client.live {return Ok(())}
        let claims=rows.as_array().filter(|v|v.len()==2).ok_or_else(||invalid("rolling pair claims"))?;
        let polygon=Polygon{agent:&client.rpc,url:&client.rpc_url};
        polygon.check_chain()?;
        for (i,row) in claims.iter().enumerate(){
            let claim=market_outcomes(field(row,"market")?)?.into_iter()
                .find(|c|c.asset_id==pair.assets[i] && c.instrument==pair.instruments[i])
                .ok_or_else(||invalid("rolling claim identity"))?;
            self.verify_claim_terms(&claim,tick_field(row, "tick_size")?)?;
            let path=client.wallet.balance_path(claim.route()?.allowance_asset,Some(&claim.asset_id));
            if client.clob_get(&path)?.str_field("balance")?!="0"
                || polygon.position(client.wallet,&claim)?.to_string()!="0" {
                return Err(invalid("new outcome requires clean opening inventory"));
            }
        }
        let page=client.clob_get("/data/orders")?;
        if !matches!(page.str_field("next_cursor")?,"LTE="|""){return Err(invalid("incomplete order coverage"));}
        for row in array(&page,"data")?{
            if pair.assets.iter().any(|a|row.str_field("asset_id")==Ok(a.as_str())) || row.str_field("asset_id").is_err(){
                return Err(invalid("new outcome opening orders not reconciled"));
            }
        }
        Ok(())
    }
    #[cfg(feature="interval")]
    pub(crate) fn extend_rolling(&self,pair:&myrmeon_core::core::IntervalPair,rows:&Json)->Result<()> {
        let mut extra=self.client.rolling_claims.write().map_err(|_|invalid("rolling claim lock"))?;
        let additions = registry::rolling_terms(pair, rows, self.client.fee_bps, &self.client.claims, &extra)?;
        extra.extend(additions);
        Ok(())
    }
    fn ticket_terms(&self, id: &InstrumentId, row: &Json) -> Result<(OutcomeAsset, Price, Bps)> {
        let extras = self.client.rolling_claims.read().map_err(|_| invalid("claim lock"))?;
        registry::ticket_terms(id, row, &self.client.claims, &extras)
    }

    // Called by the authenticated contract verifier, never on the writer or
    // economic event loop. No network access during Journal application.
    pub(crate) fn verify_ticket_market(&self, id: &InstrumentId, row: &Json) -> Result<()> {
        let (claim, tick, fee) = self.ticket_terms(id, row)?;
        let client = &self.client;
        if client.live { self.verify_terms_with_ceiling(&claim, tick, fee)?; }
        if let Some(old) = client.rules.read().map_err(|_| invalid("market rules lock"))?.ticket_fees.get(id) {
            if *old != fee { return Err(invalid("ticket fee binding changed")); }
            return Ok(());
        }
        let polygon = Polygon { agent: &client.rpc, url: &client.rpc_url };
        polygon.check_chain()?;
        let path = client.wallet.balance_path(claim.route()?.allowance_asset, Some(&claim.asset_id));
        if client.clob_get(&path)?.str_field("balance")? != "0"
            || polygon.position(client.wallet, &claim)?.to_string() != "0" {
            return Err(invalid("new ticket outcome already has inventory to reconcile"));
        }
        let page = client.clob_get("/data/orders")?;
        if !matches!(page.str_field("next_cursor")?, "LTE=" | "") {
            return Err(invalid("incomplete opening order coverage"));
        }
        for order in array(&page, "data")? {
            if order.str_field("asset_id")? == claim.asset_id {
                return Err(invalid("unreconciled orders on the new ticket outcome"));
            }
        }
        Ok(())
    }

    // On recovery inventory can be nonzero. The normal recovery witness and
    // account watcher reconcile it, never reset balances to the opening value.
    pub(crate) fn install_ticket_market(&self, id: &InstrumentId, row: &Json) -> Result<()> {
        // Recheck capacity, identity and tick against the same map revision
        // that will receive the new binding. No remote reads under this lock.
        let mut claims = self.client.rolling_claims.write().map_err(|_| invalid("claim lock"))?;
        let (claim, tick, fee) = registry::ticket_terms(id, row, &self.client.claims, &claims)?;
        let mut rules = self.client.rules.write().map_err(|_| invalid("market rules lock"))?;
        let fees = &mut rules.ticket_fees;
        if fees.get(id).is_some_and(|old| *old != fee) {
            return Err(invalid("conflicting ticket fee evidence"));
        }
        fees.insert(id.clone(), fee);
        claims.insert(id.clone(), (claim, tick));
        Ok(())
    }

    fn rolling_claim(&self,id:&InstrumentId)->Result<(OutcomeAsset,Price)>{
        self.client.rolling_claims.read().ok().and_then(|extra|extra.get(id).cloned()).ok_or_else(||invalid("unregistered claim"))
    }

    pub(crate) fn redemption_wallet(&self) -> Address {
        self.client.wallet.funder
    }

    pub(crate) fn redemption_outcome(&self, instrument: &InstrumentId) -> Result<&OutcomeAsset> {
        self.client.claims.get(instrument).map(|(claim, _)| claim)
            .ok_or_else(|| invalid("redemption outcome outside the lane"))
    }

    pub(crate) fn redemption_resolution(&self, outcomes: &[OutcomeAsset]) -> Result<Json> {
        super::positions::observe_resolution(outcomes, self.redemption_wallet(),
            |method, params| self.client.read_rpc(method, params))
    }

    pub(crate) fn redemption_receipt(
        &self, outcomes: &[OutcomeAsset], asset: &OutcomeAsset, transaction: B256,
    ) -> Result<Json> {
        super::positions::observe_redemption_transaction(outcomes, &asset.asset_id, self.redemption_wallet(),
            transaction, |method, params| self.client.read_rpc(method, params))
    }

    pub(crate) fn controlled_redemption_sender(
        &self, config: &Json, identity_root: &Path,
    ) -> Result<super::redemption_tx::Sender> {
        if self.client.live {
            return Err(invalid("production Polygon redemption sender unavailable"));
        }
        let endpoint = endpoint(config, "tls_addr")?;
        let ca = std::fs::read(config.str_field("ca_der")?)
            .map_err(|_| invalid("cannot read Polygon redemption peer certificate"))?;
        super::redemption_tx::Sender::controlled(endpoint, ca, Duration::from_secs(5),
            identity_root, self.client.wallet, self.client.key.clone())
    }

    pub(crate) fn prepare(service: &ServiceConfig, cfg: &Json, registry: MarketRegistry) -> Result<PreparedPolymarket> {
        if service.product != Product::PredictionClaim
            || !service.mode.uses_native_venue()
            || service.quote != "pUSD"
            || service.venue_name != "polymarket"
            || service.base != service.instrument
        {
            return Err(invalid("controlled product/financial scope"));
        }
        let live = service.mode == Mode::Live;
        let rpc_url = if live {
            let uri = cfg.str_field("polygon_rpc_url")?.parse::<ureq_proto::http::Uri>().map_err(|_|invalid("invalid Polygon RPC URL"))?;
            if uri.scheme_str() != Some("https") || uri.authority().is_none_or(|host| host.as_str().contains('@')) { return Err(invalid("HTTPS Polygon RPC required")); }
            uri.to_string()
        } else { format!("http://{}/", endpoint(cfg, "polygon_rpc_addr")?) };

        let millis = |k: &str, default: u64| -> Result<Duration> {
            let n = match cfg.get(k) {
                Some(_) => u64::try_from(cfg.int_field(k)?).map_err(|_| invalid(k))?,
                None => default,
            };
            if n == 0 {
                return Err(invalid(k));
            }
            Ok(Duration::from_millis(n))
        };
        let timeout = millis("timeout_ms", 5000)?;
        let poll = millis("reconciliation_poll_ms", 1000)?;
        let MarketRegistry { claims, claim_fees, rules, extensions, .. } = registry;
        let rpc = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .proxy(if live {crate::exchange_network::http_proxy().map_err(|_| invalid("invalid exchange proxy"))?} else {None})
                .max_redirects(0)
                .timeout_global(Some(timeout))
                .build(),
        );
        let reference = Reference::parse(cfg)?;
        let mut credential = reference.as_ref().map(|r| r.load(service)).transpose()?;
        let (key, wallet, clob, addr) = if live {
            // Validate endpoint isolation before extracting any LIVE key material.
            let _ = H1Config::parse(cfg, true, Some(&service.status_file))?;
            let credential = credential.as_mut().ok_or_else(||invalid("LIVE Polymarket credential required"))?;
            let key = super::clob::live_key(credential.secret("private_key")?)?;
            let wallet = credential.wallet.ok_or_else(|| invalid("LIVE wallet binding required"))?;
            let api_secret = credential.secret("api_secret")?.to_owned();
            let clob = Clob::official(format!("{:#x}", wallet.signer), credential.secret("api_key")?.to_owned(),
                super::clob::live_secret(&api_secret)?, api_secret,
                credential.secret("passphrase")?.to_owned(), timeout).map_err(|_|invalid("CLOB TLS configuration"))?;
            credential.clear_material();
            (key, wallet, clob, "clob.polymarket.com".to_owned())
        } else {
            let (mut key_seed, owner, secret, phrase) = if let Some(credential) = credential.as_mut() {
                let data = (
                    *Digest::of(credential.secret("wallet_seed")?.as_bytes()).as_bytes(),
                    credential.secret("api_key")?.to_owned(),
                    credential.secret("api_secret")?.as_bytes().to_vec(),
                    credential.secret("passphrase")?.to_owned(),
                );
                credential.clear_material();
                data
            } else {
                (
                    *Digest::of(b"Myrmeon public Polymarket EOA vector 2026").as_bytes(),
                    OWNER.into(),
                    b"public-fixture-only".to_vec(),
                    "local-verification".into(),
                )
            };
            let parsed_key = SigningKey::from_slice(&key_seed).map_err(|_| invalid("invalid controlled EOA seed"));
            zeroize::Zeroize::zeroize(&mut key_seed);
            let key = parsed_key?;
            let wallet = credential.as_ref().and_then(|credential| credential.wallet)
                .unwrap_or_else(|| Wallet::eoa(eoa_address(&key)));
            let addr = endpoint(cfg, "addr")?;
            let cert = std::fs::read(cfg.str_field("ca_der")?)
                .map_err(|_| invalid("cannot read local CLOB peer CA"))?;
            let clob = Clob::controlled(
                addr,
                cert,
                wallet.signer.to_checksum(None),
                owner,
                secret,
                phrase,
                timeout,
            )
            .map_err(|e| invalid(&e.to_string()))?;
            (key, wallet, clob, addr.to_string())
        };
        if let Some(credential) = &credential {
            let observed = format!("{:#x}", wallet.funder);
            credential.require_scope(&observed)?;
            if live || wallet.kind != Kind::Eoa {
                super::clob::verify_wallet(wallet, &key, &clob, Some(&Polygon { agent: &rpc, url: &rpc_url }))?;
            } else {
                if eoa_address(&key) != wallet.signer { return Err(invalid("controlled wallet signer mismatch")); }
                clob.verify_eoa(&key, now_ms()? / 1000).map_err(|_| invalid("EOA account verification failed"))?;
            }
            credential.confirm(&observed)?;
        }
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| invalid("writer randomness"))?;
        let capability = format!("polymarket-local-{}", myrmeon_core::sha256::hex(&nonce));
        // Construct H1 only after the account/credential binding has been
        // verified. Absent or disabled config leaves `hints == None` and the
        // pure REST path byte-for-byte unchanged (no socket, no thread).
        let h1 = H1Config::parse(cfg, live, Some(&service.status_file))?;
        let hints = h1.map(|config| {
            let hub = HintHub::new(config);
            // H07: unattributed account activity or a stream coverage gap may
            // request one earlier bounded account observation. The hub holds
            // no order/account authority; the observer still rate-limits reads.
            hub.bind_account(&service.account);
            hub
        });
        Ok(PreparedPolymarket {
            scoped_recovery: service.supports_scoped_desk() && service.managed_personal_resource_scope(),
            client: Arc::new(Client {
                live,
            credential,
                clob,
                rpc_url,
                rpc,
                key,
                wallet,
                venue: VenueId::new(&service.venue_name)?,
                account: AccountId::new(&service.account)?,
                timeline: TimelineId::new(&service.timeline)?,
                claims,
                rolling_claims: std::sync::RwLock::new(extensions),
                rules: std::sync::RwLock::new(rules),
            claim_fees,
            fee_bps: service.fee_bps,
            order_identities: service.status_file.with_extension("polymarket-orders"),
                // Replaced by `activate` before this read-only client can be used
                // as a live transport. Recovery never emits adapter events.
                sink: Arc::new(|_| true),
                stopping: AtomicBool::new(false),
                active: AtomicUsize::new(0),
                capacity: crate::reconciliation::capacity(),
                poll,
                hints,
                rate_until: std::sync::Mutex::new(None),
                cancel_monitors: Default::default(),
            }),
            addr,
            capability,
        })
    }

    /// Start the single authenticated user stream for this lane when H1 is
    /// enabled. The stream only observes; its sink is the per-order wake hub.
    fn start_h1(self: &Arc<Self>) -> Result<()> {
        let Some(hub) = self.client.hints.clone() else { return Ok(()) };
        let auth = self.client.clob.user_subscription(self.client.live)
            .map_err(|_| invalid("invalid Polymarket user stream credentials"))?;
        let from_stream = hub.clone();
        let observations: Arc<dyn Fn(Observation) + Send + Sync> =
            Arc::new(move |observation| from_stream.on_observation(observation));
        let weak = Arc::downgrade(&hub);
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(hub) = weak.upgrade() {
                hub.write_status(false);
            }
        });
        let stream = UserStream::spawn(
            hub.cfg().clone(),
            auth,
            hub.stream_metrics(),
            observations,
            notify,
        )
        .map_err(|_| invalid("Polymarket user stream could not start"))?;
        *self.stream.lock().map_err(|_| invalid("Polymarket user stream lock"))? = Some(stream);
        hub.write_status(true);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn watch_claim_counts(
        &self, retired: &BTreeSet<String>, referenced: &BTreeSet<&str>,
    ) -> Result<(usize, usize)> {
        let extra = self.client.rolling_claims.read().map_err(|_| invalid("claim lock"))?;
        let cut = registry::watch_claims(&self.client.claims, &extra, retired, referenced)?;
        Ok((cut.details.len(), cut.assets.len()))
    }

    pub(crate) fn watch(self:&Arc<Self>)->crate::account_watch::Read {
        let owner=Arc::downgrade(&self.client);
        // The read closure is Send, called by one account observer. Keep
        // recently visible identities across cuts, never across accounts.
        type Pending = BTreeMap<(String, String), (crate::account_watch::WalletTerms, Cash)>;
        type Key = (String, String);
        struct Evidence {
            cut: Arc<crate::account_watch::BalanceCut>,
            absent: bool,
            high: Cash,
            // Identity-bound cumulative detail is a lower bound for reconciliation
            // only. Even an unverified increase can change dependent inventory.
            detail_high: Cash,
            pending_execution: bool,
            proof: Option<Cash>,
            terminal: bool,
            disputed: bool,
        }
        let observed = std::cell::RefCell::new((Pending::new(), 0usize, BTreeSet::<Key>::new()));
        let evidence = Arc::new(std::sync::Mutex::new(BTreeMap::<Key, Evidence>::new()));
        let running = std::cell::RefCell::new(None::<std::thread::JoinHandle<()>>);
        Box::new(move|input|{
            use crate::account_watch::{BalanceCut, FillCoverage, Snapshot, WatchInput, unavailable};
            let WatchInput { retired, fills, managed_pm } = input;
            let client=owner.upgrade().ok_or_else(unavailable)?;
            // Snapshot the registered asset set under its local lock, then release
            // it before remote reads. Incomplete coverage cannot refresh trust.
            let registry::WatchClaims { details: claims, assets } = {
                let state = observed.borrow();
                let mut referenced = BTreeSet::new();
                if !retired.is_empty() {
                    // Full terms remain available for receipts and previously
                    // tracked own orders even after a local terminal arrived.
                    referenced.extend(fills.iter().map(|fill| fill.instrument.as_str())
                        .chain(managed_pm.iter().map(|key| key.0.as_str()))
                        .chain(state.0.keys().map(|key| key.0.as_str()))
                        .filter(|id| retired.contains(*id)));
                }
                let extra = client.rolling_claims.read().map_err(|_| unavailable())?;
                registry::watch_claims(&client.claims, &extra, &retired, &referenced)?
            };
            let registered = assets.len();
            let polygon=Polygon{agent:&client.rpc,url:&client.rpc_url};
            polygon.check_chain()?;
            let block=polygon.request("eth_getBlockByNumber",vec![Json::str("finalized"),Json::Bool(false)])?;
            let number=block.str_field("number")?;
            if !number.starts_with("0x") || block.str_field("hash")?.len()!=66 {return Err(unavailable());}
            let balance_height = receipt::number(&block, "number").map_err(|_| unavailable())?;
            let mut snapshot=Snapshot::default();
            let mut balance=|name:&str,asset:Option<&OutcomeAsset>|->Result<()>{
                let (kind,token)=if let Some(claim)=asset{(claim.route()?.allowance_asset,Some(&claim.asset_id))}else{("COLLATERAL",None)};
                let path=client.wallet.balance_path(kind,token.map(|id|id.as_str()));
                let row=client.clob_get(&path)?;
                let units=polygon.finalized_units(client.wallet,asset,number)?;
                if units.to_string()!=row.str_field("balance")?{return Err(unavailable());}
                let amount=units.to_string().parse::<i128>().ok().and_then(|v|v.checked_mul(100)).ok_or_else(unavailable)?;
                snapshot.balance(name,Cash::from_raw(amount),Cash::ZERO)
            };
            balance("pUSD",None)?;
            // Keep the full order identity map. Missing or disputed claims fail the entire cut.
            let covered:Vec<_>=claims.iter().filter(|(id,_)| !retired.contains(id.as_str())).collect();
            for batch in covered.chunks(32){
                for (symbol,(claim,_)) in batch {balance(symbol.as_str(),Some(claim))?;}
            }
            snapshot.retired=retired;
            snapshot.pm_claim_assets = assets;
            // A06: attest the venue's *external maker* fee rule + version that
            // bounds resting external BUY holds. This is the Polymarket builder
            // maker maximum (50 bps at this rule version), not the taker fee
            // cap of our own orders (`client.fee_bps` / claim `fee_upper_bps`
            // can be 2500 bps and must never inflate an external maker hold).
            let fee_upper = Bps::new(crate::account_watch::VENUE_EXTERNAL_MAKER_FEE_BPS)
                .map_err(|_| unavailable())?;
            let fee_version = format!(
                "polymarket-builder-maker-max/1;bps={}",
                fee_upper.0
            );
            snapshot.pm_set_fee_policy(fee_upper, &fee_version).map_err(|_| unavailable())?;
            // Wallet-wide read: includes orders created by other sessions on this
            // account. The paginator returns rows only after the terminal cursor.
            // The account rate gate is checked before every page, so a 429 on a
            // later page cannot return the earlier pages as a complete set.
            let rows = client
                .clob
                .open_orders_gated(
                    now_ms()? / 1000,
                    || client.rate_gate_remaining().is_none(),
                    |retry_after| client.defer_clob_reads(retry_after),
                )
                .map_err(|_| unavailable())?;
            let mut authenticated = BTreeSet::new();
            for row in rows {
                let asset=row.str_field("asset_id")?;
                if let Some(symbol) = snapshot.pm_claim_assets.iter()
                    .find_map(|(instrument, token)| (token == asset).then(|| instrument.clone())) {
                    let id = row.str_field("id")?;
                    snapshot.pm_open_order(&symbol, id, &row)?;
                    if managed_pm.contains(&(symbol.clone(), id.to_owned()))
                        && recovery_inventory::compatible_owner(&row, client.wallet.funder, client.clob.owner())
                        && row.str_field("status").ok() == Some("LIVE")
                        && id.parse::<B256>().is_ok_and(|hash| hash != B256::ZERO && id == format!("{hash:#x}"))
                        && claims.values().any(|(claim, _)| claim.instrument.as_str() == symbol
                            && claim.asset_id == asset && row.str_field("market").ok() == Some(claim.condition.as_str()))
                    {
                        authenticated.insert((symbol, id.to_owned()));
                    }
                } else {
                    // An unregistered market must not make its external order
                    // disappear from this account observation. Keep its raw
                    // token identity under a reserved namespace; the resource
                    // projection decides whether it consumes shared pUSD or a
                    // token-scoped holding.
                    let key = crate::account_watch::pm_external_instrument(&asset)?;
                    if snapshot.pm_claim_assets.contains_key(InstrumentId::new(key.clone())?.as_str()) {
                        return Err(unavailable());
                    }
                    snapshot.pm_open_order(&key, row.str_field("id")?, &row)?;
                }
            }
            let check=polygon.request("eth_getBlockByNumber",vec![Json::str(number),Json::Bool(false)])?;
            if check.str_field("hash")?!=block.str_field("hash")?{return Err(unavailable());}
            if client.claims.len()+client.rolling_claims.read().map_err(|_|unavailable())?.len()!=registered{return Err(unavailable());}
            // R1.3a: bind this cut to the canonical finalized block identity
            // that every balance above was read at, then prove each booked own
            // fill from its finalized receipt at or below that same height.
            let mut fill_coverage = BTreeMap::<String, FillCoverage>::new();
            let mut witness_cache = WitnessCache::default();
            for fill in &fills {
                // One unavailable receipt leaves only that fill unproven for
                // this cut; it must not discard unrelated fills/assets.
                // Absence from `pm_fill_coverage` is never credited.
                let Some(proof) = client
                    .fill_coverage(fill, &claims, balance_height, &mut witness_cache)
                    .unwrap_or(None)
                else {
                    continue;
                };
                if fill_coverage.insert(proof.native_trade_id.clone(), proof).is_some() {
                    return Err(unavailable());
                }
            }
            snapshot.pm_fill_coverage = fill_coverage;
            snapshot.pm_cut = Some(BalanceCut {
                wallet: format!("{:#x}", client.wallet.funder).to_ascii_lowercase(),
                chain_id: super::route::CHAIN,
                block_number: balance_height,
                block_hash: block.str_field("hash")?.to_ascii_lowercase(),
                claims: snapshot.pm_claim_assets.clone(),
            });
            if client.claims.len()+client.rolling_claims.read().map_err(|_|unavailable())?.len()!=registered{return Err(unavailable());}
            let cut = snapshot.pm_cut.as_ref().ok_or_else(unavailable)?;
            let mut state = observed.borrow_mut();
            let (tracked, cursor, bound) = &mut *state;
            for (key, terms) in &snapshot.pm_terms {
                // A second client may use this same wallet *and* API key. Even
                // a valid detail + transaction receipt is not an OMS binding.
                // Keep every row in the snapshot; only select own-detail reads
                // by Core's cut-start identity or an unresolved prior binding.
                if !managed_pm.contains(key) && !tracked.contains_key(key) {
                    continue;
                }
                let Some(Some(filled)) = snapshot.pm_filled.get(key) else { continue };
                let (old, high) = tracked.entry(key.clone()).or_insert((terms.clone(), *filled));
                if old != terms || *filled < *high {
                    snapshot.pm_pending.insert(key.clone(), old.clone());
                } else {
                    *high = *filled;
                }
            }
            // Each tracked row had a Core identity. Loss of a wallet row or
            // subsequent removal from active orders does not resolve it.
            // Rotate at most one missing-row identity per observer read.
            let missing = tracked.keys()
                .filter(|key| !snapshot.orders.contains(*key))
                .cloned().collect::<Vec<_>>();
            let retry = (!missing.is_empty()).then(|| &missing[*cursor % missing.len()]);
            *cursor = cursor.wrapping_add(1);
            let mut resolved = Vec::new();
            let mut queries = Vec::new();
            let mut known = evidence.lock().map_err(|_| unavailable())?;
            for (key, (terms, high)) in tracked.iter_mut() {
                let absent = !snapshot.orders.contains(key);
                if absent {
                    snapshot.pm_pending.insert(key.clone(), terms.clone());
                } else if snapshot.pm_pending.contains_key(key)
                    || snapshot.pm_terms.get(key) != Some(terms) || !authenticated.contains(key)
                {
                    bound.remove(key);
                    snapshot.pm_pending.insert(key.clone(), terms.clone());
                    continue;
                } else {
                    bound.insert(key.clone());
                }
                let Some((claim, _)) = claims.values()
                    .find(|(claim, _)| claim.instrument.as_str() == key.0) else { continue };
                let Some(hash) = key.1.parse::<B256>().ok().filter(|hash| *hash != B256::ZERO) else { continue };
                let mut verified = None;
                let mut veto = false;
                if let Some(prior) = known.get_mut(key) {
                    veto = prior.disputed;
                    if prior.pending_execution && managed_pm.contains(key) {
                        snapshot.pm_pending_execution.insert(key.clone());
                    }
                    if prior.detail_high.is_positive() && managed_pm.contains(key) {
                        snapshot.pm_prior_detail_qty.insert(key.clone(), prior.detail_high);
                    }
                    if prior.absent == absent && prior.high == *high && !veto {
                        if absent && prior.terminal && prior.proof.is_some_and(|qty| qty >= *high) {
                            // The only permanent retirement is a verified terminal.
                            resolved.push(key.clone());
                            snapshot.pm_pending.remove(key);
                            continue;
                        }
                        // Never renew a missing-row observation using old LIVE
                        // evidence, or use a different block to credit a fill.
                        if prior.cut.as_ref() == cut {
                            verified = prior.proof;
                            if absent && managed_pm.contains(key) {
                                if let Some(qty) = prior.proof.take().filter(|qty| *qty >= *high) {
                                    *high = qty;
                                    snapshot.pm_pending.remove(key);
                                }
                            }
                        }
                    }
                }
                if bound.contains(key) && managed_pm.contains(key) && !veto {
                    snapshot.pm_full_hold.insert(key.clone());
                }
                if !absent { snapshot.pm_own_verified.insert(key.clone(), verified); }
                if !absent || retry == Some(key) {
                    queries.push((key.clone(), claim.clone(), hash, terms.clone(), *high, absent, managed_pm.contains(key)));
                }
            }
            for key in resolved {
                tracked.remove(&key);
                bound.remove(&key);
                known.remove(&key);
            }
            drop(known);
            // One bounded observer job per wallet. Never wait for a detail,
            // trade page or supplementary receipt on the current balance path.
            let mut job = running.borrow_mut();
            if !queries.is_empty() && job.as_ref().is_none_or(|j| j.is_finished()) {
                let cut = Arc::new(cut.clone());
                let evidence = evidence.clone();
                let hint = crate::account_watch::account_hint_for(client.account.as_str());
                *job = std::thread::Builder::new().name("wallet-order-evidence".into()).spawn(move || {
                    let mut cache = WitnessCache::default();
                    for (key, claim, hash, terms, high, absent, managed) in queries {
                        if client.stopping.load(Ordering::Acquire) { break; }
                        let mut in_bounds = true;
                        let mut pending_execution = false;
                        // Publish negative evidence before history or receipts can
                        // stall. No observer lock is held during remote reads.
                        let observe_detail = |qty: Cash| {
                            if qty.is_zero() { return; }
                            let Ok(mut known) = evidence.lock() else { return; };
                            let row = known.entry(key.clone()).or_insert_with(|| Evidence {
                                cut: cut.clone(), absent, high, detail_high: Cash::ZERO,
                                pending_execution: false, proof: None, terminal: false, disputed: false,
                            });
                            if qty > row.detail_high {
                                row.detail_high = qty;
                                row.pending_execution |= qty > high;
                                row.proof = None;
                                row.terminal = false;
                                drop(known);
                                hint.notify();
                            }
                        };
                        let mut proof = client.own_order_verified(&claim, hash, &terms, &cut,
                            absent, &mut cache, &mut in_bounds, &mut pending_execution, &observe_detail).unwrap_or(None);
                        let terminal = absent && proof.is_some();
                        if absent && managed && proof.is_none() {
                            proof = client.own_order_verified(&claim, hash, &terms, &cut,
                                false, &mut cache, &mut in_bounds, &mut pending_execution, &observe_detail).unwrap_or(None);
                        }
                        let Ok(mut known) = evidence.lock() else { break; };
                        let previous = known.get(&key);
                        // A delayed detail or a transaction hint may affect FIFO.
                        // Neither changes the maximum debit of a bound order.
                        let detail_high = previous.map_or(Cash::ZERO, |row| row.detail_high);
                        if proof.is_some_and(|q| q < high.max(detail_high)) {
                            pending_execution = true;
                            proof = None;
                        }
                        pending_execution = proof.is_none() && (pending_execution
                            || previous.is_some_and(|prior| prior.pending_execution));
                        let disputed = !in_bounds || proof.is_none() && previous.is_some_and(|prior| prior.disputed);
                        let notify = pending_execution && previous.is_none_or(|prior| !prior.pending_execution)
                            || disputed && previous.is_none_or(|prior| !prior.disputed)
                            || proof.is_some() && previous.is_none_or(|prior|
                                prior.proof != proof || prior.absent != absent || prior.disputed);
                        known.insert(key, Evidence { cut: cut.clone(), absent, high, detail_high, pending_execution, proof, terminal, disputed });
                        if notify { hint.notify(); }
                    }
                }).ok();
            }
            snapshot.pm_orders_observed = true;
            Ok(snapshot)
        })
    }

    pub(crate) fn verify_live_opening(&self, service: &ServiceConfig) -> Result<()> {
        let client = &self.client;
        if client.read_rpc("eth_chainId", vec![])?.as_str() != Some("0x89") { return Err(invalid("Polygon mainnet RPC required")); }
        let orders = client.clob_get("/data/orders")?;
        let no_orders = if let Some(rows) = orders.as_array() { rows.is_empty() } else {
            array(&orders, "data")?.is_empty() && matches!(orders.str_field("next_cursor")?, "LTE=" | "")
        };
        if !no_orders { return Err(invalid("existing or unverified CLOB orders require reconciliation")); }
        let mut opening: BTreeMap<_,_> = service.balances.iter().cloned().collect();
        let amount = |balance: &Json| -> Result<Cash> {
            let units: i128 = balance.str_field("balance")?.parse::<u128>().ok()
                .and_then(|v|i128::try_from(v).ok()).and_then(|v|v.checked_mul(100)).ok_or_else(||invalid("invalid CLOB balance"))?;
            Ok(Cash::from_raw(units))
        };
        let cash = client.clob_get(&client.wallet.balance_path("COLLATERAL", None))?;
        if opening.remove("pUSD").unwrap_or(Cash::ZERO) != amount(&cash)? { return Err(invalid("opening collateral differs from CLOB")); }
        let polygon = Polygon { agent: &client.rpc, url: &client.rpc_url };
        if (service.controlled_fixture() || client.wallet.kind != Kind::Eoa)
            && polygon.collateral(client.wallet)?.to_string() != cash.str_field("balance")? {
            return Err(invalid("opening collateral differs from the Polygon funding wallet"));
        }
        for (symbol, (claim,tick)) in &client.claims {
            if client.live { self.verify_claim_terms(claim, *tick)?; }
            let route = claim.route()?;
            let position = client.clob_get(&client.wallet.balance_path(route.allowance_asset, Some(&claim.asset_id)))?;
            if amount(&position)? != opening.remove(symbol.as_str()).unwrap_or(Cash::ZERO) { return Err(invalid("opening outcome balance differs from CLOB")); }
            if (service.controlled_fixture() || client.wallet.kind != Kind::Eoa)
                && polygon.position(client.wallet, claim)?.to_string() != position.str_field("balance")? {
                return Err(invalid("opening outcome balance differs from the Polygon funding wallet"));
            }

        }
        if opening.values().any(|q| *q != Cash::ZERO) { return Err(invalid("opening asset outside observed claim set")); }
        Ok(())
    }

    fn verify_claim_terms(&self, claim: &OutcomeAsset, tick: Price) -> Result<()> {
        self.verify_terms_with_ceiling(claim, tick,
            *self.client.claim_fees.get(&claim.instrument).unwrap_or(&self.client.fee_bps))
    }

    fn verify_terms_with_ceiling(&self, claim: &OutcomeAsset, tick: Price, ceiling: Bps) -> Result<()> {
        let client = &self.client;
        let raw = crate::native_http::public_document(&client.rpc,
            &format!("https://gamma-api.polymarket.com/markets/{}", claim.market_id))
            .map_err(|_| invalid("authoritative Gamma market unavailable"))?;
        Self::require_active_market(claim, &raw)?;
        let observed = crate::native_http::public_document(&client.rpc,
            &format!("https://clob.polymarket.com/tick-size?token_id={}", claim.asset_id))
            .map_err(|_| invalid("minimum_tick_size=<missing>: CLOB price grid unavailable, expected 0.00000001..0.5"))
            .and_then(|doc| tick_field(&doc, "minimum_tick_size"));
        if client.claims.contains_key(&claim.instrument) || self.rolling_claim(&claim.instrument).is_ok() {
            client.rules.write().map_err(|_| invalid("market rules lock"))?
                .observe(&claim.instrument, jsonutil::now_ns(), observed);
        } else if observed? != tick {
            return Err(invalid("CLOB price grid changed"));
        }
        if raw.bool_field("feesEnabled")? {
            let schedule = field(&raw, "feeSchedule")?;
            let rate = field(schedule, "rate")?;
            let rate = Cash::parse(&rate.as_str().map(str::to_owned).unwrap_or_else(|| rate.canonical_string()))?;
            if schedule.int_field("exponent")? < 1 || rate.is_negative()
                || rate.raw() > i128::from(ceiling.0) * (SCALE / 10_000) {
                return Err(invalid("CLOB fees exceed authorized reserve model"));
            }
        }
        Ok(())
    }

    fn require_active_market(claim: &OutcomeAsset, raw: &Json) -> Result<()> {
        if !market_outcomes(raw)?.contains(claim) || !raw.bool_field("acceptingOrders")? || raw.bool_field("closed")? {
            return Err(invalid("approved claim differs from active Gamma market"));
        }
        Ok(())
    }

    pub(crate) fn verify_capital_claim_funding(&self, _service: &ServiceConfig) -> Result<()> {
        self.verify_funding_inventory()
    }

    pub(crate) fn verify_funding_inventory(&self) -> Result<()> {
        let client = &self.client;
        if client.read_rpc("eth_chainId", vec![])?.as_str() != Some("0x89") {
            return Err(invalid("Polygon mainnet RPC required"));
        }
        let polygon = Polygon { agent: &client.rpc, url: &client.rpc_url };
        let cash = client.clob_get(&client.wallet.balance_path("COLLATERAL", None))?;
        if polygon.collateral(client.wallet)?.to_string() != cash.str_field("balance")? {
            return Err(invalid("CLOB collateral differs from the Polygon funding wallet"));
        }
        // Closed historical markets still have collateral and inventory.
        // Tradability belongs to the selected target's placement preflight.
        for (claim, _) in client.claims.values() {
            let route = claim.route()?;
            let position = client.clob_get(&client.wallet.balance_path(route.allowance_asset, Some(&claim.asset_id)))?;
            if polygon.position(client.wallet, claim)?.to_string() != position.str_field("balance")? {
                return Err(invalid("CLOB outcome differs from the Polygon funding wallet"));
            }
        }
        Ok(())
    }

    pub(crate) fn bind_live_origin(&self, fresh: bool, opening: myrmeon_core::ids::Digest) -> Result<()> {
        self.client.credential.as_ref().ok_or_else(||invalid("missing LIVE account"))?.bind_live_origin(fresh, opening)
    }

    pub(crate) fn credentials_allow_writes(&self) -> bool {
        self.client.credential.as_ref().is_none_or(|key| key.can_write)
    }

    fn current_orders(
        &self, orders: &[OrderEntry], held: &BTreeSet<String>,
        stage: &'static str, inventory_stage: &'static str,
    ) -> std::result::Result<BTreeMap<String, (Tracked, Cash)>, ReviewFailure> {
        let mut reserved = BTreeMap::new();
        let mut index = 0;
        let open = self.verify_order_cut(orders, held, &mut reserved, &mut index)
            .map_err(|error| {
                let issue = if error == invalid("incomplete or repeated trade cursor")
                    || error == invalid("recovery trade page limit") {
                    recovery_history::page_failure(&error)
                } else if error == invalid("recovery fill transaction is not finalized") {
                    ReviewFailure::read("CHAIN_RECEIPTS", "HISTORY_RECEIPT_MISSING", "receipts")
                } else if error == invalid("durable CLOB identity disagrees with the economic journal")
                    || error == invalid("missing recorded CLOB order hash") {
                    ReviewFailure::read(stage, "ORDER_BINDING_UNVERIFIED", "venue_order_id")
                } else if error == invalid("conflicting restored CLOB order ownership") {
                    ReviewFailure::read(stage, "HISTORY_ID_COLLISION", "orders")
                } else {
                    ReviewFailure::read(stage, "ORDER_BINDING_UNVERIFIED", "order_status")
                };
                if index == 0 { issue } else { issue.at("ORDER", format!("order-{index}")) }
            })?;
        recovery_inventory::recheck(&self.client, open, &reserved, false)
            .map_err(|_| ReviewFailure::read(inventory_stage, "WALLET_OPEN_INVENTORY_UNVERIFIED", "open_orders"))?;
        Ok(reserved)
    }

    /// Only prove present funding and open liabilities. A held order needs
    /// its original binding and full reserve even if absent from the index.
    /// This deliberately takes no historical book or transaction cursor.
    pub(crate) fn review_current(
        &self, orders: &[OrderEntry], held: &BTreeSet<String>,
    ) -> std::result::Result<Json, ReviewFailure> {
        self.verify_funding_inventory().map_err(|_|
            ReviewFailure::read("OPEN_INVENTORY", "FUNDING_INVENTORY_UNVERIFIED", "funding_inventory"))?;
        // The replay already bound every open liability to a reserve. Never
        // ask the historical resolver for a second verdict on an ACK or a
        // completed sibling just to compare the current wallet inventory.
        // The original held set and status in Service are left untouched.
        let open: Vec<_> = orders.iter().filter(|o| o.is_open()).cloned().collect();
        let mut reserved = held.clone();
        reserved.extend(open.iter().filter(|o| o.venue_order_id.is_some())
            .map(|o| o.client_order_id.as_str().to_owned()));
        let mut pending = BTreeMap::new();
        if !open.is_empty() || !reserved.is_empty() {
            if reserved.len() != open.len() || open.iter().any(|o| !reserved.contains(o.client_order_id.as_str())) {
                return Err(ReviewFailure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "orders"));
            }
            self.verify_order_cut(&open, &reserved, &mut pending, &mut 0)
                .map_err(|_| ReviewFailure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "orders"))?;
        }
        recovery_inventory::recheck(&self.client, Vec::new(), &pending, true)
            .map_err(|_| ReviewFailure::read("OPEN_INVENTORY", "WALLET_OPEN_INVENTORY_UNVERIFIED", "open_orders"))?;
        Ok(Json::object().set("status", Json::str("CURRENT_INVENTORY_ONLY")))
    }

    pub(crate) fn audit_history(
        &self, mut history: recovery_history::Book, reserved: &[OrderEntry], required: &BTreeSet<Digest>,
    ) -> std::result::Result<Json, ReviewFailure> {
        for entry in reserved.iter().filter(|o| o.venue_order_id.is_none()) {
            let (tracked, _) = self.client.tracked_order(entry)
                .map_err(|_| ReviewFailure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "venue_order_id"))?;
            history.bind_reserved(&tracked)
                .map_err(|_| ReviewFailure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "venue_order_id"))?;
        }
        let covered = history.covers(required);
        let observation = self.review_history(history, !reserved.is_empty())?;
        if !covered {
            return Err(ReviewFailure::read("CHAIN_RECEIPTS", "HISTORY_RECEIPT_MISSING", "native_trade_id"));
        }
        Ok(observation)
    }

    pub(crate) fn review_history(
        &self, history: recovery_history::Book, reserved: bool,
    ) -> std::result::Result<Json, ReviewFailure> {
        let observation = recovery_history::collect(&self.client, history, reserved)?;
        if observation.unmatched {
            let mut issue = ReviewFailure::read("CHAIN_RECEIPTS", "EXTERNAL_WALLET_FILL_UNRESOLVED", "fills");
            issue.external = observation.external;
            return Err(issue);
        }
        if observation.disagreement {
            return Err(ReviewFailure::read("CHAIN_RECEIPTS", "WALLET_EXECUTION_CONFLICT", "fills"));
        }
        Ok(observation.doc)
    }

    /// Read-only recheck of an immutable candidate cut on a background worker.
    /// Return only fixed diagnostics to the Service. Never forward a private
    /// transport response, account identifier or arbitrary error text.
    pub(crate) fn review_wallet(
        &self, orders: &[OrderEntry], history: recovery_history::Book, held: &BTreeSet<String>,
    ) -> std::result::Result<Json, ReviewFailure> {
        self.verify_funding_inventory().map_err(|_|
            ReviewFailure::read("OPEN_INVENTORY", "FUNDING_INVENTORY_UNVERIFIED", "funding_inventory"))?;
        self.verify_reserved_wallet(orders, history, held)
    }

    /// A held ID stays unresolved. Its old lookup is not a prerequisite
    /// for the independent wallet scan. The caller retains its full reserve.
    /// This never produces a terminal witness, fill or authority to write.
    fn verify_reserved_wallet(
        &self, orders: &[OrderEntry], history: recovery_history::Book, held: &BTreeSet<String>,
    ) -> std::result::Result<Json, ReviewFailure> {
        let reserved = self.current_orders(orders, held, "ORDER_BINDING", "OPEN_INVENTORY")?;
        let mut history = history;
        for (tracked, _) in reserved.values() {
            history.bind_reserved(tracked)
                .map_err(|_| ReviewFailure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "venue_order_id"))?;
        }
        let history = self.review_history(history, !reserved.is_empty())?;
        if history.str_field("status") == Ok("RESERVED_REVIEW_ONLY") {
            // A new open, a changed cumulative quantity or a colliding native
            // binding during receipt collection invalidates the entire review.
            let current = self.current_orders(orders, held, "FINAL_REVALIDATION", "FINAL_REVALIDATION")?;
            if current.keys().ne(reserved.keys()) {
                return Err(ReviewFailure::read("FINAL_REVALIDATION", "ORDER_BINDING_UNVERIFIED", "orders"));
            }
        }
        Ok(history)
    }

    #[cfg(test)]
    fn verify_restored_orders(&self, orders: &[OrderEntry]) -> Result<Vec<(Tracked, Cash)>> {
        self.verify_order_cut(orders, &BTreeSet::new(), &mut BTreeMap::new(), &mut 0)
    }

    fn verify_order_cut(
        &self, orders: &[OrderEntry], held: &BTreeSet<String>,
        reserved: &mut BTreeMap<String, (Tracked, Cash)>,
        index: &mut usize,
    ) -> Result<Vec<(Tracked, Cash)>> {
        if orders.is_empty() {
            return Err(invalid("empty restored CLOB order set"));
        }
        let mut hashes = BTreeSet::new();
        let mut clients = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut fills = BTreeSet::new();
        let mut bindings = Vec::with_capacity(orders.len());
        for (i, entry) in orders.iter().enumerate() {
            *index = i + 1;
            let (tracked, _) = self.client.tracked_order(entry)?;
            let hash = tracked.order;
            if hash == B256::ZERO || (entry.venue_order_id.is_none() && !held.contains(&tracked.client_id)) {
                return Err(invalid("missing recorded CLOB order hash"));
            }
            bindings.push((entry, tracked));
            if entry.venue != self.client.venue || entry.product != Product::PredictionClaim
                || !hashes.insert(hash) || !clients.insert(entry.client_order_id.as_str()) || !ids.insert(entry.id)
                || entry.fills.iter().any(|f| f.native_trade_id.is_empty() || !fills.insert(f.native_trade_id.as_str())) {
                return Err(invalid("conflicting restored CLOB order ownership"));
            }
        }
        *index = 0;
        if held.iter().any(|id| !clients.contains(id.as_str())) {
            return Err(invalid("unknown reserved CLOB client"));
        }
        let mut open = Vec::new();
        for (i, (entry, mut tracked)) in bindings.into_iter().enumerate() {
            *index = i + 1;
            if held.contains(&tracked.client_id) {
                if !entry.writer_started || !entry.is_open()
                    || entry.venue_order_id.as_deref().is_some_and(|id| id != format!("{:#x}", tracked.order))
                    || entry.terminal_cumulative_qty.is_some()
                {
                    return Err(invalid("reserved CLOB order requires reconciliation"));
                }
                reserved.insert(format!("{:#x}", tracked.order), (tracked, entry.filled_qty));
                continue;
            }
            let found = self.client.read_recovery_order(
                &mut tracked, entry, &mut RestingConstraints::default(), &mut None, false,
            )?;
            found.verify_local(entry)?;
            if found.open {
                open.push((tracked, entry.filled_qty));
            }
        }
        Ok(open)
    }

    #[cfg(test)]
    pub(crate) fn save_recovery_candidate_for_test(&self, entry: &OrderEntry, hash: [u8; 32]) -> Result<()> {
        let (mut tracked, _) = self.client.tracked_order(entry)?;
        tracked.order = B256::from(hash);
        self.client.save_identity(&tracked)
    }

    #[cfg(test)]
    pub(crate) fn resume_observations(
        &self, core: &EconomicCore, startup_conflicts: &BTreeSet<String>,
    ) -> Result<Vec<String>> {
        self.resume_with_resting(core, startup_conflicts, RestingRecovery::default())
    }

    /// Keep valid monitors running even when an unrelated binding is bad.
    /// The caller must keep the recovery gate closed for every pending ID.
    pub(crate) fn resume_with_resting(
        &self, core: &EconomicCore, startup_conflicts: &BTreeSet<String>, resting: RestingRecovery,
    ) -> Result<Vec<String>> {
        self.resume_reviewed(core, startup_conflicts, resting, None)
    }

    pub(crate) fn resume_reviewed(
        &self, core: &EconomicCore, startup_conflicts: &BTreeSet<String>, mut resting: RestingRecovery,
        observer: Option<crate::recovery::PartialObserver>,
    ) -> Result<Vec<String>> {
        let mut pending = Vec::new();
        // One monitor cannot decide ownership of a hash also claimed by a
        // sibling. Stage the current bindings before scheduling any of them.
        for (entry, _, result) in self.client.staged_orders(core) {
            let Some((tracked, accepted, bounds)) = result.ok()
                .filter(|_| !startup_conflicts.contains(entry.client_order_id.as_str()))
                .and_then(|(mut tracked, accepted)| {
                    let bounds = resting.take(&self.client, &mut tracked).ok()?;
                    Some((tracked, accepted, bounds))
                })
            else {
                let id = entry.client_order_id.as_str().to_owned();
                (self.client.sink)(VenueAdapterEvent::Error {
                    code: "POLYMARKET_RECOVERY_PENDING".into(),
                    detail: id.clone(),
                });
                pending.push(id);
                continue;
            };
            crate::reconciliation::reserve(&self.client.active, self.client.capacity, true)
                .map_err(|_| invalid("CLOB recovery counter overflow"))?;
            let permit = Permit(self.client.clone());
            let partial = if tracked.terms.kind.rests() { ResumedPartial::new(entry) } else { None };
            Client::schedule_monitor(&self.scheduler, permit, tracked, None, None,
                accepted && partial.is_none(), partial, bounds, observer.clone().map(|send| (entry.id, send)));
        }
        Ok(pending)
    }
}

fn recovered_orders(core: &EconomicCore) -> impl Iterator<Item = &OrderEntry> {
    core.recovery_obligations()
}

fn recorded_hash(entry: &OrderEntry) -> Result<Option<B256>> {
    entry.venue_order_id.as_deref().map(|id| {
        id.parse::<B256>().ok().filter(|hash| *hash != B256::ZERO)
            .ok_or_else(|| invalid("invalid recorded CLOB order hash"))
    }).transpose()
}

/// A tape cannot correct a malformed durable native ID by silently using a
/// prepared hash or treating the original ID as missing.
pub(crate) fn validate_tape_order_ids(core: &EconomicCore) -> Result<()> {
    for entry in recovered_orders(core) {
        recorded_hash(entry)?;
    }
    Ok(())
}

impl PreparedPolymarket {
    /// Attach the Service sink only after recovery has used this same client for
    /// read-only evidence. No credential lease is acquired a second time.
    pub(crate) fn activate(mut self, sink: Sink) -> Result<Arc<Transport>> {
        {
            let client = Arc::get_mut(&mut self.client)
                .ok_or_else(|| invalid("prepared Polymarket client is already shared"))?;
            client.sink = sink;
        }
        let transport = Arc::new(Transport {
            scheduler: crate::reconciliation::Scheduler::new()
                .map_err(|_| invalid("reconciliation pool"))?,
            client: self.client,
            addr: self.addr,
            capability: self.capability,
            stream: std::sync::Mutex::new(None),
        });
        transport.start_h1()?;
        Ok(transport)
    }

    /// Recovery has no scheduler or stream and cannot enqueue a placement.
    pub(crate) fn collect(&self, core: &EconomicCore, markets: &MarketCheck)
        -> Result<(crate::recovery::NativeRecoveryReport, RestingRecovery)>
    {
        self.client.collect_recovery(core, markets, true, self.scoped_recovery)
    }
}

impl Client {
    fn reserve(self: &Arc<Self>) -> io::Result<Permit> {
        crate::reconciliation::reserve(&self.active, self.capacity, false)?;
        Ok(Permit(self.clone()))
    }

    // Resolve prepared and recorded identities exactly once per pass. A
    // candidate hash is a competing claim even if its own status GET fails.
    fn staged_orders<'a>(&self, core: &'a EconomicCore)
        -> Vec<(&'a OrderEntry, Option<String>, Result<(Tracked, bool)>)>
    {
        let mut claims = BTreeSet::new();
        let mut disputed = BTreeSet::new();
        let mut orders = Vec::new();
        for entry in recovered_orders(core) {
            let mut candidates = BTreeSet::new();
            let tracked = self.tracked_order_with_claims(entry, &mut candidates);
            for &hash in &candidates {
                if !claims.insert(hash) { disputed.insert(hash); }
            }
            orders.push((entry, candidates, tracked));
        }
        orders.into_iter().map(|(entry, candidates, result)| {
            let hash = recorded_hash(entry).ok().flatten().or_else(|| candidates.first().copied());
            let result = if !candidates.is_disjoint(&disputed) {
                Err(invalid("multiple clients claim one CLOB order hash"))
            } else { result };
            let identity = hash.map(|id| format!("{id:#x}")).or_else(|| entry.venue_order_id.clone());
            (entry, identity, result)
        }).collect()
    }

    /// Derive the exact already-signed CLOB scope for one durable order. This
    /// is shared by live resume tracking and recovery evidence; neither guesses
    /// an order identity from a venue trade row.
    fn tracked_order(&self, entry: &OrderEntry) -> Result<(Tracked, bool)> {
        self.tracked_order_with_claims(entry, &mut BTreeSet::new())
    }

    fn tracked_order_with_claims(&self, entry: &OrderEntry, claims: &mut BTreeSet<B256>) -> Result<(Tracked, bool)> {
        // A disputed tracker still competes for every separately validated
        // identity. Read its preparation once and retain both sides of a split.
        let recorded = recorded_hash(entry);
        if let Ok(Some(hash)) = &recorded { claims.insert(*hash); }
        let client_id = entry.client_order_id.as_str().to_owned();
        let metadata = entry.id.hex().parse::<B256>().map_err(|_| invalid("economic intent"))?;
        let prepared = if entry.native_order.is_some() {
            self.prepared_identity(metadata, &client_id, &entry.instrument)?
        } else {
            None
        };
        if let Some(hash) = prepared { claims.insert(hash); }
        let recorded = recorded?;
        if recorded.zip(prepared).is_some_and(|(a, b)| a != b) {
            return Err(invalid("durable CLOB identity disagrees with the economic journal"));
        }
        let extra;
        let (claim, tick) = match self.claims.get(&entry.instrument) {
            Some(row) => row,
            None => {
                extra = self.rolling_claims.read().ok()
                    .and_then(|rows| rows.get(&entry.instrument).cloned())
                    .ok_or_else(|| invalid("unregistered claim"))?;
                &extra
            }
        };
        let qty = myrmeon_core::ledger::cash_to_qty(entry.qty)?;
        let terms = order_terms(entry.native_order.as_ref())?;
        let target = order_target(terms, entry.side, qty, entry.buy_budget)?;
        let (_, maker_units, _) = wire_amounts(target, entry.price, *tick)?;
        let accepted = recorded.is_some()
            && !matches!(entry.state, OrderState::Unknown | OrderState::Sent | OrderState::Installed);
        Ok((Tracked {
            client_id, order: recorded.or(prepared).unwrap_or(B256::ZERO), metadata,
            claim: claim.clone(), side: entry.side, price: entry.price,
            requested: qty, maker_units, terms,
        }, accepted))
    }

    /// Find the native order hash for a recovered intent whose response was
    /// lost. This is the same all-pages, finalized-receipt search as the live
    /// recovery worker, but it completes synchronously before final reconcile.
    fn recover_native_order(&self, t: &mut Tracked, bounds: &mut RestingConstraints) -> Result<()> {
        if t.order != B256::ZERO {
            return Ok(());
        }
        let mut scan = RecoveryScan::default();
        loop {
            if let Some(order) = self.find_signed_order(t, &mut scan, bounds)? {
                t.order = order;
                return Ok(());
            }
            if !scan.has_more() {
                return Err(invalid("no finalized signed order for recovered liability"));
            }
        }
    }

    /// Read one recovered order without emitting anything. Every fill is an
    /// independently finalized `OrderFilled` receipt fact. A terminal witness
    /// exists only when the CLOB's cumulative quantity is covered exactly by
    /// those finalized fills and its terminal kind is valid for the approved
    /// order terms.
    fn read_recovery_order(
        &self, t: &mut Tracked, local: &OrderEntry, bounds: &mut RestingConstraints,
        cold: &mut Option<Box<cancel::Cold>>, defer_missing_history: bool,
    ) -> Result<RecoveredOrderEvidence> {
        self.recover_native_order(t, bounds)?;
        let (state, missing) = if cold.is_none() && local.writer_started && recorded_hash(local)?.is_some() {
            self.recovery_lookup(t)?
        } else {
            (Some(cancel::Cold::initial(cold, self, t)?), "")
        };
        // A scoped startup attaches a monitor to this recorded liability even
        // when both lookups miss. Trade pages cannot prove its terminal state.
        // Let that monitor discover transactions after attachment instead of
        // blocking Service readiness on a second, potentially paginated read.
        // No balance credit, ownership change or release follows from a miss.
        if defer_missing_history && state.is_none() {
            // The journal can retain an earlier ACK even though the current
            // direct and complete filtered lookups found no order.
            bounds.startup_miss = !local.filled_qty.is_positive();
            return Err(invalid(missing));
        }
        // Other recovery paths retain synchronous transaction discovery.
        let observation = match state {
            Some((q, status)) if t.terms.kind.rests() || bounds.discovery.is_some() => bounds.observe(q, status),
            _ => Ok(()),
        };
        let expected = format!("{:#x}", t.order);
        let mut pages = Pages::default();
        let mut txs = BTreeSet::new();
        loop {
            if pages.seen.len() >= 128 {
                return Err(invalid("recovery trade page limit"));
            }
            let page = cancel::Cold::page(cold, self, t, &pages)?;
            let done = self.visit_trade_page(page, &mut pages, |row| {
                let belongs = row.get("taker_order_id").and_then(Json::as_str)
                    == Some(expected.as_str())
                    || row.get("maker_orders").and_then(Json::as_array)
                        .is_some_and(|rows| rows.iter().any(|m| {
                            m.get("order_id").and_then(Json::as_str) == Some(expected.as_str())
                        }));
                if belongs {
                    if let Some(hash) = Self::trade_tx(row)? {
                        txs.insert(hash);
                        if txs.len() > 128 {
                            return Err(invalid("recovery transaction limit"));
                        }
                        if t.terms.kind.rests() || bounds.discovery.is_some() { bounds.required.insert(hash); }
                    }
                }
                Ok(())
            })?;
            if done {
                break;
            }
        }
        if !bounds.required.is_subset(&txs) {
            return Err(invalid("missing finalized CLOB discovery transaction"));
        }
        observation?;
        let mut snapshot = cancel::Cold::cache(cold, &txs, local);
        let mut seen: BTreeMap<String, (ChainPosition, VenueReport)> = BTreeMap::new();
        for tx in txs {
            let (is_final, reports) = self.finalized(t, tx, &mut snapshot)?;
            if !is_final {
                return Err(invalid("recovery fill transaction is not finalized"));
            }
            bounds.verify_discovery(tx, &reports)?;
            if cold.as_ref().is_some_and(|cut| !cut.receipt(tx, &reports)) { *cold = None; }
            for (position, report) in reports {
                let id = report.native_trade_id.clone()
                    .ok_or_else(|| invalid("finalized fill has no native trade id"))?;
                if seen.get(&id).is_some_and(|(at, old)| *at != position || old != &report) {
                    return Err(invalid("conflicting finalized fill"));
                }
                seen.insert(id, (position, report));
            }
        }
        let total = seen.values().try_fold(Qty::ZERO, |sum, (_, row)| sum.checked_add(row.qty))?;
        let (q, status) = state.ok_or_else(|| invalid(missing))?;
        if q != total {
            return Err(invalid("CLOB cumulative disagrees with finalized fills"));
        }
        let mut trades = Vec::with_capacity(seen.len());
        for (position, report) in seen.values() {
            if report.kind != K::PartiallyFilled {
                return Err(invalid("finalized recovery report is not a fill"));
            }
            trades.push((*position, VenueTrade {
                claim_position: report.claim_position,
                gross_quote: Some(report.gross_quote.ok_or_else(|| invalid("fill without gross quote"))?),
                instrument: Some(report.instrument.clone()),
                fee_asset: Some(report.fee_asset.clone()),
                venue_order_id: report.venue_order_id.clone(),
                client_order_id: report.client_order_id.clone(),
                native_trade_id: report.native_trade_id.clone()
                    .ok_or_else(|| invalid("fill without native trade id"))?,
                side: t.side,
                qty: report.qty,
                price: report.price,
                fee: report.fee,
                at_ns: report.time.ticks_ns,
            }));
        }
        if status == OrderStatus::Open {
            let local_fills: Vec<(String, Cash)> = local
                .fills
                .iter()
                .map(|fill| (fill.native_trade_id.clone(), fill.qty))
                .collect();
            let venue_fills: Vec<(String, Cash)> = trades
                .iter()
                .map(|(_, trade)| (trade.native_trade_id.clone(), Cash::from(trade.qty)))
                .collect();
            verify_open_cumulative(q, local.filled_qty, &local_fills, &venue_fills)?;
            return Ok(RecoveredOrderEvidence {
                trades,
                terminal: None,
                open: true,
                venue_order_id: expected,
            });
        }
        if status == OrderStatus::Matched && q.is_zero() {
            return Err(invalid("matched CLOB order has no finalized fill"));
        }
        let full = if t.requested.is_positive() {
            q == t.requested
        } else {
            let spent = seen.values().try_fold(Cash::ZERO, |sum, (_, row)| {
                sum.checked_add(row.gross_quote.ok_or_else(|| invalid("fill without gross quote"))?)
            })?;
            u128::try_from(spent.raw() / 100).ok() == Some(t.maker_units)
        };
        let kind = terminal_kind(t.terms.kind, status, full, q)?;
        let mut report = self.report(t, kind, jsonutil::now_ns())?;
        report.qty = q;
        Ok(RecoveredOrderEvidence {
            trades,
            terminal: Some(VenueTerminalWitness {
                report,
                cumulative_qty: q,
                product: Product::PredictionClaim,
            }),
            open: false,
            venue_order_id: expected,
        })
    }

    #[cfg(test)]
    fn recovery_evidence_report(&self, core: &EconomicCore, markets: &MarketCheck) -> Result<crate::recovery::NativeRecoveryReport> {
        self.recovery_with_resting(core, markets).map(|(report, _)| report)
    }

    #[cfg(test)]
    fn recovery_with_resting(&self, core: &EconomicCore, markets: &MarketCheck)
        -> Result<(crate::recovery::NativeRecoveryReport, RestingRecovery)>
    {
        self.collect_recovery(core, markets, false, false)
    }

    fn collect_recovery(&self, core: &EconomicCore, markets: &MarketCheck, scan_wallet: bool, scoped_recovery: bool)
        -> Result<(crate::recovery::NativeRecoveryReport, RestingRecovery)>
    {
        let mut verified_open = BTreeMap::new();
        let mut pending_open = BTreeMap::new();
        use crate::recovery::{RecoveryOrderObservation, RecoveryOrderState};
        let mut resting = RestingRecovery::default();
        let mut refused_cancel_opens = BTreeMap::new();
        let mut bundles: Vec<RecoveryOrderBundle> = Vec::new();
        for (entry, recorded, staged) in self.staged_orders(core) {
            let client_order_id = entry.client_order_id.as_str().to_owned();
            let mut tracked = match markets.require_instrument(&entry.instrument).and(staged) {
                Ok((tracked, _)) => tracked,
                Err(error) => {
                    let state = recovery_failure_state(&error);
                    bundles.push(RecoveryOrderBundle {
                        observation: RecoveryOrderObservation {
                            client_order_id,
                            state,
                            venue_order_id: recorded,
                            native_trade_ids: Vec::new(),
                            issue: Some(error.to_string()),
                        },
                        trades: Vec::new(),
                        terminal: None,
                    });
                    continue;
                }
            };
            let mut bounds = RestingConstraints::default();
            let mut cold = if core.config().descriptor.account == self.account && entry.venue == self.venue
                && entry.product == Product::PredictionClaim {
                cancel::Cold::candidate(&tracked, entry)
            } else { None };
            let observed = self.read_recovery_order(&mut tracked, entry, &mut bounds, &mut cold, scoped_recovery)
                .and_then(|found| {
                    if let Some(cut) = cold {
                        if let Some(attempt) = cut.confirm(self, &tracked, entry, &found, &mut bounds)? {
                            refused_cancel_opens.insert(client_order_id.clone(), attempt);
                        }
                    }
                    Ok(found)
                });
            match observed {
                Ok(found) => {
                    let state = if found.open { RecoveryOrderState::Open } else { RecoveryOrderState::Terminal };
                    if scan_wallet && found.open {
                        verified_open.insert(client_order_id.clone(), tracked);
                    }
                    let native_trade_ids = found.trades.iter()
                        .map(|(_, trade)| trade.native_trade_id.clone())
                        .collect();
                    bundles.push(RecoveryOrderBundle {
                        observation: RecoveryOrderObservation {
                            client_order_id,
                            state,
                            venue_order_id: Some(found.venue_order_id),
                            native_trade_ids,
                            issue: None,
                        },
                        trades: found.trades,
                        terminal: found.terminal,
                    });
                }
                Err(error) => {
                    let state = recovery_failure_state(&error);
                    if scan_wallet && state == RecoveryOrderState::Unknown {
                        let id = format!("{:#x}", tracked.order);
                        if recorded.as_deref() == Some(&id) {
                            pending_open.insert(id, (tracked.clone(), entry.filled_qty));
                        }
                    }
                    if bounds.startup_miss || bounds.highest.is_some() || bounds.discovery.is_some() {
                        resting.0.insert(client_order_id.clone(), RestingClaim {
                            venue: self.venue.clone(), account: self.account.clone(), funder: self.wallet.funder,
                            tracked, bounds,
                        });
                    }
                    bundles.push(RecoveryOrderBundle {
                        observation: RecoveryOrderObservation {
                            client_order_id,
                            state,
                            venue_order_id: recorded,
                            native_trade_ids: Vec::new(),
                            issue: Some(error.to_string()),
                        },
                        trades: Vec::new(),
                        terminal: None,
                    });
                }
            }
        }

        // A native trade id can belong to only one observed order. Do not abort
        // all other verified orders: mark every colliding order CONFLICT and
        // exclude its evidence from the aggregate that Core may install.
        let mut trade_owner: BTreeMap<String, usize> = BTreeMap::new();
        let mut terminal_owner: BTreeMap<String, usize> = BTreeMap::new();
        let mut conflicts: BTreeMap<usize, &'static str> = BTreeMap::new();
        for (index, bundle) in bundles.iter().enumerate() {
            if !bundle.observation.is_resolved() {
                continue;
            }
            for (_, trade) in &bundle.trades {
                if let Some(&previous) = trade_owner.get(&trade.native_trade_id) {
                    if previous != index {
                        conflicts.insert(previous, "conflicting recovered venue trades");
                        conflicts.insert(index, "conflicting recovered venue trades");
                    }
                } else {
                    trade_owner.insert(trade.native_trade_id.clone(), index);
                }
            }
            if let Some(witness) = &bundle.terminal {
                let key = &witness.report.client_order_id;
                if let Some(&previous) = terminal_owner.get(key) {
                    if previous != index {
                        conflicts.insert(previous, "duplicate recovered terminal witness");
                        conflicts.insert(index, "duplicate recovered terminal witness");
                    }
                } else {
                    terminal_owner.insert(key.clone(), index);
                }
            }
        }
        for (index, issue) in conflicts {
            let bundle = &mut bundles[index];
            refused_cancel_opens.remove(&bundle.observation.client_order_id);
            if bundle.observation.is_resolved() {
                bundle.observation.state = RecoveryOrderState::Conflict;
                bundle.observation.issue = Some(issue.into());
                bundle.trades.clear();
                bundle.terminal = None;
            }
        }

        let mut trades: BTreeMap<String, (ChainPosition, VenueTrade)> = BTreeMap::new();
        let mut terminals = Vec::new();
        let mut terminal_ids = BTreeSet::new();
        for bundle in &bundles {
            if !bundle.observation.is_resolved() {
                continue;
            }
            for (position, trade) in &bundle.trades {
                // Cross-order colliding ids were changed to CONFLICT above.
                trades.entry(trade.native_trade_id.clone()).or_insert_with(|| (*position, trade.clone()));
            }
            if let Some(witness) = &bundle.terminal {
                if terminal_ids.insert(witness.report.client_order_id.clone()) {
                    terminals.push(witness.clone());
                }
            }
        }
        let orders = bundles.into_iter().map(|bundle| bundle.observation).collect();
        // Neither the restored market registry nor order reads prove account history.
        let mut report = crate::recovery::NativeRecoveryReport {
            local_client_inventory: None,
            unmatched_client_candidates: None,
            wallet_open_inventory: None,
            wallet_fill_history: None,
            #[cfg(feature = "controlled-usdm-history")]
            usdm_history: None,
            evidence: crate::recovery::NativeRecoveryEvidence {
                trades: chain_order(trades.into_values().collect()).collect(), terminals, close_activations: Vec::new(), account: None,
            },
            orders,
            refused_cancel_opens,
            issues: markets.issues(),
            // Every local obligation was enumerated above and received exactly
            // one OPEN/TERMINAL/UNKNOWN/CONFLICT observation.
            order_coverage_complete: true,
            #[cfg(feature = "client-range-fixtures")]
            unranged_spot: None,
        };
        if scan_wallet {
            recovery_inventory::observe(self, &mut report, &verified_open, &pending_open, scoped_recovery);
            recovery_history::observe(self, core, &mut report, scoped_recovery);
        }
        Ok((report, resting))
    }

    fn identity_path(&self, metadata: B256) -> PathBuf {
        self.order_identities.join(format!("{metadata:x}.json"))
    }

    fn identity_scope(&self, client_id: &str, instrument: &InstrumentId) -> Json {
        Json::object()
            .set("account", Json::str(self.account.as_str()))
            .set("funder", Json::str(format!("{:#x}", self.wallet.funder)))
            .set("client_order_id", Json::str(client_id))
            .set("instrument", Json::str(instrument.as_str()))
    }

    fn prepared_identity(&self, metadata: B256, client_id: &str, instrument: &InstrumentId) -> Result<Option<B256>> {
        let raw = match std::fs::read_to_string(self.identity_path(metadata)) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(invalid(&format!("read prepared CLOB identity: {e}"))),
        };
        let row = Json::parse(&raw)?;
        if row.get("scope") != Some(&self.identity_scope(client_id, instrument))
            || row.str_field("metadata")? != format!("{metadata:#x}")
        {
            return Err(invalid("prepared CLOB identity is outside the requested economic scope"));
        }
        row.str_field("order_hash")?.parse::<B256>().ok().filter(|h| *h != B256::ZERO)
            .map(Some).ok_or_else(|| invalid("invalid prepared CLOB order hash"))
    }

    fn save_identity(&self, t: &Tracked) -> Result<()> {
        if self.prepared_identity(t.metadata, &t.client_id, &t.claim.instrument)?.is_some() {
            return Err(invalid("CLOB submission for this economic order was already prepared"));
        }
        let row = Json::object()
            .set("scope", self.identity_scope(&t.client_id, &t.claim.instrument))
            .set("metadata", Json::str(format!("{:#x}", t.metadata)))
            .set("order_hash", Json::str(format!("{:#x}", t.order)));
        jsonutil::save_durable(&self.identity_path(t.metadata), &row)
    }

    fn report(&self, t: &Tracked, kind: K, when: i64) -> Result<VenueReport> {
        Ok(VenueReport {
            claim_position: None,
            gross_quote: None,
            venue: self.venue.clone(),
            account: self.account.clone(),
            instrument: t.claim.instrument.clone(),
            venue_order_id: format!("{:#x}", t.order),
            client_order_id: t.client_id.clone(),
            native_trade_id: None,
            kind,
            qty: Qty::ZERO,
            price: Price::ZERO,
            fee: Cash::ZERO,
            fee_asset: AssetId::new("pUSD")?,
            time: LogicalTime::new(self.timeline.clone(), when),
            provenance: "polymarket:clob-observed".into(),
        })
    }
    fn verify_order_allowance(&self, claim: &OutcomeAsset, side: Side, amount: u128) -> PreparationResult<()> {
        let route = claim.route()?;
        let path = match side {
            Side::Buy => self.wallet.balance_path("COLLATERAL", None),
            Side::Sell => self.wallet.balance_path(route.allowance_asset, Some(&claim.asset_id)),
        };
        let snapshot = self.clob_get(&path)?;
        if !self.live {
            return permissions::verify(self, claim, &route, side, amount, &snapshot);
        }
        permissions::verify_exchange(&snapshot, route.exchange, amount)
    }

    fn read_rpc(&self, method: &str, params: Vec<Json>) -> Result<Json> {
        Polygon { agent: &self.rpc, url: &self.rpc_url }.request(method, params)
    }
    fn witness(&self, tx: B256, cache: &mut WitnessCache) -> Result<Option<Json>> {
        // Coalesce only within one scan for one RPC binding. A newer receipt
        // beyond this finalized head remains pending until the next scan.
        if let Some(cached) = cache.by_tx.get(&tx) {
            return Ok(cached.clone());
        }
        let read = |method: &str, params| {
            if let Some(deadline) = cache.cancel_deadline {
                self.cancel_time_left(deadline)?;
            }
            if cache.cancel_deadline.is_some() || cache.strict_recovery_rpc {
                return Polygon { agent: &self.rpc, url: &self.rpc_url }.cancel_observation(method, params);
            }
            self.read_rpc(method, params)
        };
        let chain = match &cache.chain {
            Some(chain) => chain.clone(),
            None => {
                let chain = read("eth_chainId", vec![])?;
                cache.chain = Some(chain.clone());
                chain
            }
        };
        let r = read(
            "eth_getTransactionReceipt",
            vec![Json::str(format!("{tx:#x}"))],
        )?;
        if r == Json::Null {
            cache.by_tx.insert(tx, None);
            return Ok(None);
        }
        let head = match &cache.finalized {
            Some(head) => head.clone(),
            None => {
                let head = read("eth_getBlockByNumber", vec![Json::str("finalized"), Json::Bool(false)])?;
                cache.finalized = Some(head.clone());
                head
            }
        };
        let block = read(
            "eth_getBlockByNumber",
            vec![Json::str(r.str_field("blockNumber")?), Json::Bool(false)],
        )?;
        let w = Json::object()
            .set("chain_id", chain)
            .set("receipt", r)
            .set("block", block)
            .set("finalized", head);
        cache.by_tx.insert(tx, Some(w.clone()));
        Ok(Some(w))
    }
    fn finalized(&self, t: &Tracked, tx: B256, cache: &mut WitnessCache) -> Result<(bool, Vec<(ChainPosition, VenueReport)>)> {
        let Some(w) = self.witness(tx, cache)? else {
            return Ok((false, Vec::new()));
        };
        let obs = receipt::observe(&t.claim, self.wallet.funder, t.order, tx, &w)?;
        match obs.str_field("status")? {
            "FINALIZED_ORDER_FILL" => {}
            "TRANSACTION_REVERTED" | "NO_MATCHING_ORDER_LOG" => return Ok((true, Vec::new())),
            _ => return Ok((false, Vec::new())),
        }
        let when = obs
            .str_field("block_time_s")?
            .parse::<i64>()
            .ok()
            .and_then(|v| v.checked_mul(1_000_000_000))
            .ok_or_else(|| invalid("block time"))?;
        let mut out = Vec::new();
        for fill in array(&obs, "fills")? {
            if fill.str_field("metadata")? != format!("{:#x}", t.metadata)
                || Side::parse(fill.str_field("side")?)? != t.side
            {
                return Err(invalid(
                    "signed economic intent disagrees with finalized order",
                ));
            }
            let amount = |k: &str| -> Result<Cash> {
                let n = fill
                    .str_field(k)?
                    .parse::<i128>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .and_then(|n| n.checked_mul(100))
                    .ok_or_else(|| invalid("chain amount outside economic range"))?;
                Ok(Cash::from_raw(n))
            };
            let gross = amount("gross_pusd_1e6")?;
            let shares = amount("shares_1e6")?;
            let mut report = self.report(t, K::PartiallyFilled, when)?;
            report.qty = myrmeon_core::ledger::cash_to_qty(shares)?;
            report.price = execution_price(gross, shares)?;
            report.gross_quote = Some(gross);
            report.fee = amount("fee_pusd_1e6")?;
            let native = fill.str_field("native_trade_id")?;
            let (height, log_index) = chain_position(&obs, fill)?;
            let block = obs.str_field("block_hash")?.strip_prefix("0x")
                .ok_or_else(|| invalid("fill block hash"))?;
            let position = ClaimPosition { height, log_index, block_hash: Digest::parse_hex(block)? };
            position.validate(native)?;
            report.claim_position = Some(position);
            report.native_trade_id = Some(native.into());
            report.provenance = "polymarket:finalized-polygon-order:header-time".into();
            out.push(((height, log_index), report));
        }
        Ok((true, out))
    }

    /// Read-only R1.3a coverage proof for one booked fill against the
    /// finalized balance cut just read by `Transport::watch`. Only a canonical
    /// finalized `OrderFilled` for this order/wallet/token that matches the
    /// Core fill identity (side, shares, gross, fee, fee asset, tx/log) is
    /// returned. Anything less is omitted so the resource projection cannot
    /// credit it. Receipt/RPC errors fail the entire cut instead of silently
    /// treating a failed observation as coverage.
    fn fill_coverage(
        &self,
        fill: &crate::account_watch::FillIdentity,
        claims: &BTreeMap<InstrumentId, (OutcomeAsset, Price)>,
        balance_height: u64,
        cache: &mut WitnessCache,
    ) -> Result<Option<crate::account_watch::FillCoverage>> {
        use crate::account_watch::FillCoverage;
        let Some((claim, _)) = claims
            .values()
            .find(|(claim, _)| claim.instrument.as_str() == fill.instrument)
        else {
            return Ok(None);
        };
        let parts: Vec<&str> = fill.native_trade_id.split(':').collect();
        if parts.len() != 3 || parts[0].parse::<u64>().ok() != Some(super::route::CHAIN) {
            return Ok(None);
        }
        let Some(tx) = parts[1].parse::<B256>().ok() else { return Ok(None) };
        let Some(log_index) = parts[2].parse::<u64>().ok() else { return Ok(None) };
        let Some(order_hash) = fill
            .venue_order_id
            .parse::<B256>()
            .ok()
            .filter(|hash| *hash != B256::ZERO)
        else {
            return Ok(None);
        };
        let Some(witness) = self.witness(tx, cache)? else { return Ok(None) };
        let observation = receipt::observe(claim, self.wallet.funder, order_hash, tx, &witness)?;
        if observation.str_field("status")? != "FINALIZED_ORDER_FILL" {
            return Ok(None);
        }
        let Some(height) = observation
            .str_field("height")?
            .parse::<u64>()
            .ok()
            .filter(|height| *height > 0 && *height <= balance_height)
        else {
            return Ok(None);
        };
        let block_hash = observation.str_field("block_hash")?.to_ascii_lowercase();
        let Some(rows) = observation.get("fills").and_then(Json::as_array) else { return Ok(None) };
        let Some(filled) = rows
            .iter()
            .find(|row| row.str_field("native_trade_id").ok() == Some(fill.native_trade_id.as_str()))
        else {
            return Ok(None);
        };
        let amount = |key: &str| -> Option<Cash> {
            let units = filled.str_field(key).ok()?.parse::<i128>().ok()?;
            units.checked_mul(100).map(Cash::from_raw)
        };
        let Some(shares) = amount("shares_1e6") else { return Ok(None) };
        let Some(gross) = amount("gross_pusd_1e6") else { return Ok(None) };
        let Some(fee) = amount("fee_pusd_1e6") else { return Ok(None) };
        let Some(side) = filled.str_field("side").ok().and_then(|text| Side::parse(text).ok()) else {
            return Ok(None);
        };
        let fee_asset = "pUSD";
        if side != fill.side
            || shares != fill.qty
            || fee != fill.fee
            || !fill.fee_asset.eq_ignore_ascii_case(fee_asset)
            || fill.gross_quote.is_some_and(|quote| quote != gross)
        {
            return Ok(None);
        }
        Ok(Some(FillCoverage {
            native_trade_id: fill.native_trade_id.clone(),
            tx_hash: format!("{tx:#x}"),
            log_index,
            block_number: height,
            block_hash,
            wallet: format!("{:#x}", self.wallet.funder).to_ascii_lowercase(),
            chain_id: super::route::CHAIN,
            asset_id: claim.asset_id.clone(),
            order_hash: format!("{order_hash:#x}"),
            side,
            shares,
            gross_quote: gross,
            fee,
            fee_asset: fee_asset.to_owned(),
        }))
    }
    /// Time left on the account-scoped 429 gate. The gate is set only by an
    /// actual 429 (Retry-After, or the bounded default when absent) and is
    /// checked before every read on this client so a hint wake cannot turn a
    /// rate-limited lane into a hot loop.
    fn rate_gate_remaining(&self) -> Option<Duration> {
        let mut gate = self.rate_until.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match *gate {
            Some(until) if until > now => Some(until - now),
            Some(_) => {
                *gate = None;
                None
            }
            None => None,
        }
    }
    fn defer_clob_reads(&self, retry_after: Option<Duration>) {
        let now = Instant::now();
        let wait = retry_after.filter(|v| !v.is_zero()).unwrap_or(RATE_LIMIT_DEFAULT);
        // A representable server deadline (including e.g. 120 s) takes priority.
        let until = now.checked_add(wait).unwrap_or_else(|| now + RATE_LIMIT_MAX);
        let mut gate = self.rate_until.lock().unwrap_or_else(|e| e.into_inner());
        if gate.is_none_or(|old| old < until) {
            *gate = Some(until);
        }
    }
    fn clob_get(&self, path: &str) -> Result<Json> {
        self.clob_optional(path)?.ok_or_else(|| invalid("read-only CLOB status 404"))
    }

    fn clob_optional(&self, path: &str) -> Result<Option<Json>> {
        if self.rate_gate_remaining().is_some() {
            return Err(invalid("read-only CLOB is in rate-limit backoff"));
        }
        let r = self
            .clob
            .get(path, now_ms()? / 1000)
            .map_err(|e| invalid(&e.to_string()))?;
        if r.status == 429 {
            self.defer_clob_reads(r.retry_after);
            return Err(invalid("read-only CLOB rate limited"));
        }
        if r.status == 404 { return Ok(None); }
        if r.status != 200 {
            return Err(invalid(&format!("read-only CLOB status {}", r.status)));
        }
        Ok(Some(r.body))
    }

    /// R1.3b authoritative own-order fill evidence for one wallet open order:
    /// identity-validated `/data/order/{hash}`, a complete paginated
    /// `/data/trades` scan for the claim and finalized receipt verification
    /// for every belonging transaction. Returns `None` unless every source is
    /// complete, identity-bound and agrees at this balance cut. Read-only evidence
    /// for `inventory_observation_clean`; it never books or releases anything.
    fn own_order_verified(
        &self,
        claim: &OutcomeAsset,
        order_hash: B256,
        terms: &crate::account_watch::WalletTerms,
        cut: &crate::account_watch::BalanceCut,
        absent: bool,
        cache: &mut WitnessCache,
        full_hold: &mut bool,
        pending_execution: &mut bool,
        observe_detail: &impl Fn(Cash),
    ) -> Result<Option<Cash>> {
        let expected = format!("{order_hash:#x}");
        let Ok(row) = self.clob_get(&format!("/data/order/{expected}")) else { return Ok(None) };
        // An absent detail (including a successful null lookup) supplies
        // neither a contradictory identity nor evidence for a credit.
        // The authenticated wallet row and the original debit still stand.
        if row.get("id").is_none_or(|value| matches!(value, Json::Null)) {
            return Ok(None);
        }
        let identity_ok = row.str_field("id").ok() == Some(expected.as_str())
            && row.str_field("owner").ok() == Some(self.clob.owner())
            && row
                .str_field("maker_address")
                .ok()
                .and_then(|text| text.parse::<Address>().ok())
                == Some(self.wallet.funder)
            && row.str_field("market").ok() == Some(claim.condition.as_str())
            && row.str_field("asset_id").ok() == Some(claim.asset_id.as_str())
            && crate::account_watch::WalletTerms::parse(&row).as_ref() == Some(terms)
            ;
        if !identity_ok {
            *full_hold = false;
            return Ok(None);
        }
        let terminal = matches!(row.str_field("status").ok(),
            Some("MATCHED" | "CANCELED" | "CANCELED_MARKET_RESOLVED" | "EXPIRED"));
        if !terminal && row.str_field("status").ok() != Some("LIVE") {
            return Ok(None);
        }
        let Ok(qty_text) = row.str_field("size_matched") else { return Ok(None) };
        let Ok(order_qty) = Cash::parse(qty_text) else { return Ok(None) };
        if order_qty.is_negative() || order_qty > terms.size
            || (row.str_field("status").ok() == Some("MATCHED") && order_qty != terms.size)
        {
            *full_hold = false;
            return Ok(None);
        }
        observe_detail(order_qty);
        if terminal != absent { return Ok(None); }
        // This independent current liability has no reflection credit. The
        // caller must also bind the wallet row and the Core reservation.
        // An observed transaction for this order vetoes the zero-fill claim
        // even if a later page or its receipt is unavailable.
        // A partial execution remains bounded by the original commitment.
        // Never silently count a matching trade without a transaction as zero.
        let mut missing_tx = false;
        let mut pages = Pages::default();
        let mut txs = BTreeSet::new();
        let mut complete = false;
        for _ in 0..32 {
            let scan = self.visit_trades(claim, &mut pages, |trade| {
                let belongs = trade.get("taker_order_id").and_then(Json::as_str) == Some(expected.as_str())
                    || trade
                        .get("maker_orders")
                        .and_then(Json::as_array)
                        .is_some_and(|rows| {
                            rows.iter().any(|row| {
                                row.get("order_id").and_then(Json::as_str) == Some(expected.as_str())
                            })
                        });
                if belongs {
                    if order_qty.is_zero() { *pending_execution = true; }
                    if let Some(tx) = Self::trade_tx(trade)? {
                        txs.insert(tx);
                    } else {
                        missing_tx = true;
                    }
                }
                Ok(())
            });
            match scan {
                Ok(true) => {
                    complete = true;
                    break;
                }
                Ok(false) => {}
                Err(_) => return Ok(None),
            }
            if txs.len() > 64 {
                return Ok(None);
            }
        }
        if missing_tx || !complete || txs.len() > 64 {
            return Ok(None);
        }
        let mut seen = BTreeSet::new();
        let mut finalized_units: u128 = 0;
        for tx in txs {
            let Ok(Some(witness)) = self.witness(tx, cache) else { return Ok(None) };
            let Ok(observation) = receipt::observe(claim, self.wallet.funder, order_hash, tx, &witness) else {
                return Ok(None);
            };
            match observation.str_field("status") {
                Ok("FINALIZED_ORDER_FILL") => {
                    let Some(height) = observation.str_field("height").ok()
                        .and_then(|s| s.parse::<u64>().ok()) else { return Ok(None) };
                    let hash = observation.str_field("block_hash")?;
                    if height == 0 || height > cut.block_number
                        || hash.len() != 66 || !hash.starts_with("0x")
                        || (height == cut.block_number && !hash.eq_ignore_ascii_case(&cut.block_hash))
                    {
                        return Ok(None);
                    }
                    let Some(rows) = observation.get("fills").and_then(Json::as_array) else {
                        return Ok(None);
                    };
                    if rows.is_empty() { return Ok(None); }
                    for fill in rows {
                        let id = fill.str_field("native_trade_id")?;
                        if id.is_empty() || !seen.insert(id.to_ascii_lowercase())
                            || Side::parse(fill.str_field("side")?).ok().as_ref() != Some(&terms.side)
                        {
                            return Ok(None);
                        }
                        let Some(units) = fill
                            .str_field("shares_1e6")
                            .ok()
                            .and_then(|text| text.parse::<u128>().ok())
                        else {
                            return Ok(None);
                        };
                        if units == 0 { return Ok(None); }
                        let Some(next) = finalized_units.checked_add(units) else {
                            return Ok(None);
                        };
                        finalized_units = next;
                    }
                }
                Ok("TRANSACTION_REVERTED") => {}
                _ => return Ok(None),
            }
        }
        let Some(finalized_raw) = finalized_units
            .checked_mul(100)
            .and_then(|units| i128::try_from(units).ok())
        else {
            return Ok(None);
        };
        let finalized = Cash::from_raw(finalized_raw);
        if finalized > terms.size { *full_hold = false; }
        Ok((order_qty == finalized).then_some(finalized))
    }
    fn trade_page_url(&self, claim: &OutcomeAsset, pages: &Pages) -> String {
        let mut url = format!(
            "/data/trades?maker_address={:#x}&market={}",
            self.wallet.funder, claim.condition
        );
        if let Some(c) = &pages.cursor {
            use std::fmt::Write;
            url.push_str("&next_cursor=");
            for b in c.as_bytes() {
                if b.is_ascii_alphanumeric() || b"-._~".contains(b) {
                    url.push(char::from(*b))
                } else {
                    write!(&mut url, "%{b:02X}").expect("string write");
                }
            }
        }
        url
    }

    fn visit_trades(
        &self,
        claim: &OutcomeAsset,
        pages: &mut Pages,
        visit: impl FnMut(&Json) -> Result<()>,
    ) -> Result<bool> {
        let page = self.clob_get(&self.trade_page_url(claim, pages))?;
        self.visit_trade_page(page, pages, visit)
    }

    fn visit_trade_page(
        &self, page: Json, pages: &mut Pages, mut visit: impl FnMut(&Json) -> Result<()>,
    ) -> Result<bool> {
        {
            for trade in array(&page, "data")? {
                visit(trade)?;
            }
            match page.get("next_cursor").and_then(Json::as_str) {
                Some("LTE=" | "") => { *pages = Pages::default(); return Ok(true); }
                Some(c) if pages.seen.insert(c.to_owned()) => pages.cursor = Some(c.to_owned()),
                _ => return Err(invalid("incomplete or repeated trade cursor")),
            }
            if self.stopping.load(Ordering::Acquire) {
                return Err(invalid("shutdown during reconciliation"));
            }
        }
        Ok(false)
    }
    fn trade_tx(row: &Json) -> Result<Option<B256>> {
        row.get("transaction_hash")
            .and_then(Json::as_str)
            .filter(|hash| !hash.is_empty())
            .map(|hash| {
                hash.parse()
                    .map_err(|_| invalid("invalid trade transaction hash"))
            })
            .transpose()
    }
    fn find_signed_order(
        &self, t: &Tracked, state: &mut RecoveryScan, bounds: &mut RestingConstraints,
    ) -> Result<Option<B256>> {
        if bounds.discovery.as_ref().is_some_and(|d| d.conflicted) {
            return Err(invalid(DISCOVERY_CONFLICT));
        }
        if state.pending.is_empty() && !state.last_page {
            state.last_page = self.visit_trades(&t.claim, &mut state.pages, |trade| {
                if let Some(tx) = Self::trade_tx(trade)? {
                    if state.inspected.insert(tx) { state.pending.push_back(tx); }
                }
                Ok(())
            })?;
        }
        let mut snapshot = WitnessCache::default();
        // Yield after one page or two witnesses. A candidate hash is not
        // actionable until the complete scan has ruled out conflicting hashes.
        for _ in 0..2 {
            let Some(&tx) = state.pending.front() else { break };
            if let Some(w) = self.witness(tx, &mut snapshot)? {
                if let Some(order) = receipt::finalized_intent_order(&t.claim, self.wallet.funder, t.metadata, tx, &w)? {
                    // Reuse this witness only for decoding. Settlement must
                    // independently re-read it under the authenticated order.
                    let candidate = Tracked { order, ..t.clone() };
                    let (finalized, rows) = self.finalized(&candidate, tx, &mut snapshot)?;
                    if !finalized || rows.is_empty() {
                        return Err(invalid("missing finalized CLOB discovery fill"));
                    }
                    bounds.record_discovery(order, tx, rows)?;
                    state.verified.insert(tx);
                }
            }
            state.pending.pop_front();
        }
        if !state.last_page || !state.pending.is_empty() { return Ok(None); }
        let pass = std::mem::take(state);
        if !bounds.required.is_subset(&pass.verified) {
            return Err(invalid("missing finalized CLOB discovery transaction"));
        }
        Ok(bounds.discovery.as_ref().map(|found| found.order))
    }

    /// Bind a CLOB order response to the exact approved order. Both the live
    /// reconciler and restart evidence use these same checks.
    fn clob_order_state(&self, t: &Tracked) -> Result<(Qty, OrderStatus)> {
        let r = self.clob_get(&format!("/data/order/{:#x}", t.order))?;
        self.validate_order_state(t, &r)
    }

    fn validate_order_state(&self, t: &Tracked, r: &Json) -> Result<(Qty, OrderStatus)> {
        if r.str_field("id")? != format!("{:#x}", t.order)
            || r.str_field("owner")? != self.clob.owner()
            || r.str_field("maker_address")?.parse::<Address>().ok() != Some(self.wallet.funder)
            || r.str_field("market")? != t.claim.condition
            || r.str_field("asset_id")? != t.claim.asset_id
            || Side::parse(r.str_field("side")?)? != t.side
            || r.str_field("order_type")? != t.terms.kind.as_str()
        {
            return Err(invalid("CLOB returned another order or market"));
        }
        if t.terms.kind.rests()
            && (Qty::parse(r.str_field("original_size")?)? != t.requested
                || Price::parse(r.str_field("price")?)? != t.price
                || r.str_field("expiration")?.parse::<u64>().ok() != Some(t.terms.expiration_s))
        {
            return Err(invalid("CLOB resting quantity or expiration disagrees with approval"));
        }
        let qty = Qty::parse(r.str_field("size_matched")?)?;
        if t.requested.is_positive() && qty > t.requested {
            return Err(invalid("CLOB cumulative outside approved order quantity"));
        }
        let status = match r.str_field("status")? {
            "LIVE" | "DELAYED" | "UNMATCHED" => OrderStatus::Open,
            "MATCHED" => OrderStatus::Matched,
            "CANCELED" | "CANCELED_MARKET_RESOLVED" | "INVALID" => OrderStatus::Canceled,
            "EXPIRED" if t.terms.kind == OrderKind::Gtd => OrderStatus::Expired,
            _ => return Err(invalid("unrecognized CLOB order status")),
        };
        Ok((qty, status))
    }

    fn reconcile(
        &self,
        t: &Tracked,
        txs: &mut BTreeSet<B256>,
        confirmed: &mut BTreeSet<B256>,
        seen: &mut BTreeMap<String, VenueReport>,
        scan: bool,
        hint_force: bool,
        pages: &mut Pages,
        last_tx: &mut Option<B256>,
        accepted: &mut bool,
        mut partial: Option<&mut ResumedPartial>,
        bounds: &mut RestingConstraints,
        evidence: &mut QueryEvidence,
        terminal_guard: Option<(&super::wake::OrderWatch, u64)>,
    ) -> Result<bool> {
        // Read order status even when the POST response was lost. A failed order query
        // does not invalidate independent settlement facts in known transactions.
        let terminal = self.clob_optional(&format!("/data/order/{:#x}", t.order)).and_then(|row| {
            if let Some(row) = row { return self.validate_order_state(t, &row); }
            evidence.order_not_found = true;
            Err(invalid("read-only CLOB status 404"))
        });
        match &terminal {
            Ok((qty, status)) => {
                evidence.qty = Some(*qty);
                evidence.status_terminal = *status != OrderStatus::Open;
                if t.terms.kind.rests() || bounds.discovery.is_some() {
                    bounds.observe(*qty, *status)?;
                }
            }
            Err(_) => {}
        }
        if terminal.is_ok() && !*accepted && partial.is_none() {
            if !(self.sink)(VenueAdapterEvent::Reports(vec![self.report(t, K::Accepted, jsonutil::now_ns())?])) {
                return Ok(true);
            }
            *accepted = true;
        }
        let already = seen
            .values()
            .try_fold(Qty::ZERO, |a, r| a.checked_add(r.qty))?;
        if t.terms.kind.rests() && terminal.as_ref().is_ok_and(|(q, _)| *q < already) {
            return Err(invalid("CLOB cumulative below finalized fills"));
        }
        // A private hint means "something may be new even if the cumulative
        // value I just read has not moved". It forces a fresh, paginated trade
        // discovery pass; the old `qty > already` and 5 s `last_scan` gates
        // would otherwise skip it. Rate limits are checked by the caller and
        // every REST read here still goes through the same clob_get gate.
        let should_discover = partial.is_some() || !bounds.required.is_subset(txs) || match &terminal {
            Ok((qty, _)) => (*qty > already || hint_force) && (scan || txs.is_empty() || hint_force),
            Err(_) => scan || hint_force,
        };
        if let Some(prior) = partial.as_deref_mut() {
            if pages.cursor.is_none() { prior.scanned.clear(); }
        }
        let discover = if should_discover || pages.cursor.is_some() {
            let expected = format!("{:#x}", t.order);
            let result = self.visit_trades(&t.claim, pages, |row| {
                let belongs = row.get("taker_order_id").and_then(Json::as_str)
                    == Some(expected.as_str())
                    || row
                        .get("maker_orders")
                        .and_then(Json::as_array)
                        .is_some_and(|rows| {
                            rows.iter().any(|m| {
                                m.get("order_id").and_then(Json::as_str) == Some(expected.as_str())
                            })
                        });
                if belongs {
                    let row_tx = Self::trade_tx(row)?;
                    if let Some(hash) = row_tx {
                        txs.insert(hash);
                        // Match the authenticated trade row to this exact order
                        // before a later page or receipt can fail.
                        if t.terms.kind.rests() || bounds.discovery.is_some() { bounds.required.insert(hash); }
                        evidence.tx_hashes.insert(hash);
                    }
                    if let Some(id) = row.get("id").and_then(Json::as_str).filter(|id| !id.is_empty()) {
                        evidence.trade_ids.insert(id.to_owned());
                        if let Some(hash) = row_tx {
                            evidence.trade_txs.insert((id.to_owned(), hash));
                        }
                    }
                    evidence.trade_rows.insert(super::wake::trade_row_key(row));
                }
                Ok(())
            });
            if let Some(prior) = partial.as_deref_mut() {
                prior.scanned.extend(evidence.tx_hashes.iter().copied());
            }
            if matches!(result, Ok(true)) {
                evidence.scan_complete = true;
            }
            result
        } else {
            Ok(true)
        };
        let mut snapshot = WitnessCache::default();
        // Rotate across pending hashes. A single nonfinal or unavailable
        // witness cannot monopolize this worker or starve newer trades.
        let start = *last_tx;
        let pending: Vec<_> = txs.iter().copied().filter(|tx| !confirmed.contains(tx)).collect();
        let pivot = pending.partition_point(|tx| start.is_some_and(|at| *tx <= at));
        let mut batch = Vec::new();
        let mut completed = Vec::new();
        let mut read_error = None;
        for tx in pending[pivot..].iter().chain(&pending[..pivot]).copied().take(2) {
            *last_tx = Some(tx);
            match self.finalized(t, tx, &mut snapshot) {
                Ok((true, reports)) => {
                    bounds.verify_discovery(tx, &reports)?;
                    // A hint alone creates no obligation. A matching final
                    // receipt independently verifies the transaction.
                    if t.terms.kind.rests() && !reports.is_empty() { bounds.required.insert(tx); }
                    batch.extend(reports);
                    completed.push(tx);
                }
                Ok((false, _)) => {}
                Err(error) => {
                    read_error = Some(error);
                    break;
                }
            }
        }
        if let Some(prior) = partial.as_deref_mut() {
            for (position, report) in batch.drain(..) { prior.stage(position, report)?; }
        }
        for r in chain_order(batch) {
            let key = r.native_trade_id.clone().expect("finalized fill has id");
            if let Some(old) = seen.get(&key) {
                if old != &r {
                    return Err(invalid("conflicting finalized fill"));
                }
            } else {
                if !(self.sink)(VenueAdapterEvent::Reports(vec![r.clone()])) {
                    return Ok(true);
                }
                seen.insert(key, r);
            }
        }
        confirmed.extend(completed);
        if let Some(error) = read_error {
            return Err(error);
        }
        match discover {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => {
                // A rejected or cyclic cursor is invalid. Keep all hashes
                // and finalized fills, restart discovery on the next poll.
                *pages = Pages::default();
                return Err(error);
            }
        }
        if confirmed.len() != txs.len() {
            return Ok(false);
        }
        let (q, status) = terminal?;
        if !bounds.required.is_subset(confirmed) {
            return Err(invalid("interrupted CLOB transaction missing from verified history"));
        }
        if let Some(prior) = partial {
            if !evidence.scan_complete || evidence.prior_page_epoch || prior.scanned != *confirmed {
                return Err(invalid("incomplete CLOB partial recovery scan"));
            }
            let booked = if bounds.discovery.is_some() && prior.order.is_none() && seen.is_empty() {
                // This monitor started with a proven fill but no recorded native
                // binding. Only an exact second scan may publish those rows.
                let total = prior.finalized.values().try_fold(Qty::ZERO, |sum, (_, r)| sum.checked_add(r.qty))?;
                if total != q { return Err(invalid("CLOB cumulative differs from discovered fills")); }
                BTreeSet::new()
            } else { prior.verify(t, q, status, seen)? };
            let mut reports = Vec::new();
            if status == OrderStatus::Open && prior.order.as_ref().is_some_and(|o|
                matches!(o.state, OrderState::Unknown | OrderState::Acked) && Cash::from(q) == o.filled_qty)
            {
                let mut ack = self.report(t, K::Accepted, jsonutil::now_ns())?;
                ack.provenance = myrmeon_core::oms::RECOVERED_PARTIAL_OPEN.into();
                reports.push(ack);
            }
            // A genuinely new execution restores the working state itself.
            // Never re-emit the booked fills to manufacture that transition.
            for row in chain_order(std::mem::take(&mut prior.finalized).into_values().collect()) {
                let id = row.native_trade_id.clone().expect("verified native trade id");
                if !booked.contains(&id) { reports.push(row.clone()); }
                seen.insert(id, row);
            }
            if !reports.is_empty() && !(self.sink)(VenueAdapterEvent::Reports(reports)) {
                return Ok(true);
            }
            bounds.discovery = None;
            *accepted = true;
        }
        let total = seen
            .values()
            .try_fold(Qty::ZERO, |a, r| a.checked_add(r.qty))?;
        if status == OrderStatus::Open {
            if q == total { bounds.required.clear(); }
            return Ok(false);
        }
        if q != total || status == OrderStatus::Matched && q.is_zero() {
            return Ok(false);
        }
        let full = if t.requested.is_positive() {
            q == t.requested
        } else {
            let spent = seen.values().try_fold(Cash::ZERO, |a, r| {
                a.checked_add(r.gross_quote.expect("principal"))
            })?;
            u128::try_from(spent.raw() / 100).ok() == Some(t.maker_units)
        };
        let kind = terminal_kind(t.terms.kind, status, full, q)?;
        let mut end = self.report(t, kind, jsonutil::now_ns())?;
        end.qty = q;
        // An observation which won the race against this cut requires a fresh read.
        if let Some((watch, version)) = terminal_guard {
            use super::wake::TerminalStep;
            let scan = evidence.scan_complete && !evidence.prior_page_epoch
                && pages.cursor.is_none() && self.rate_gate_remaining().is_none();
            match watch.terminal_step(version, kind, q, scan,
                || (self.sink)(VenueAdapterEvent::Reports(vec![end])))
                .map_err(|reason| invalid(reason))?
            {
                TerminalStep::Retry => return Ok(false),
                TerminalStep::Delivered => evidence.terminal_report_emitted = true,
                TerminalStep::Rechecked => evidence.terminal_rechecked = true,
            }
            return Ok(true);
        }
        if !(self.sink)(VenueAdapterEvent::Reports(vec![end])) {
            return Err(invalid("terminal report delivery failed"));
        }
        evidence.terminal_report_emitted = true;
        Ok(true)
    }
    fn schedule(pool: &crate::reconciliation::Scheduler, permit: Permit, t: Tracked,
        pending: Option<Pending>, reply: Option<crate::reconciliation::ResponseSlot>, accepted: bool) {
        Self::schedule_monitor(pool, permit, t, pending, reply, accepted, None, RestingConstraints::default(), None);
    }

    fn schedule_monitor(pool: &crate::reconciliation::Scheduler, permit: Permit, mut t: Tracked,
        mut pending: Option<Pending>, mut reply: Option<crate::reconciliation::ResponseSlot>,
        mut accepted: bool, mut partial: Option<Box<ResumedPartial>>, mut bounds: RestingConstraints,
        observer: Option<(myrmeon_core::ids::LogicalOrderId, crate::recovery::PartialObserver)>) {
        let mut verified_fills = 0;
        let restored = reply.is_none();
        let mut missing_reads = u8::from(bounds.startup_miss);
        let mut historical = restored && (bounds.startup_miss || !accepted)
            && partial.is_none() && bounds.highest.is_none();
        let mut initial = !restored;
        let mut first_report = None;
        let mut delivery_failed_at: Option<Instant> = None;
        let mut txs = BTreeSet::new();
        let mut last_error = String::new();
        let mut seen = BTreeMap::new();
        let mut confirmed = BTreeSet::new();
        let mut scan_dispatch: Option<u64> = None;
        let mut last_scan: Option<Instant> = None;
        let mut recovery = RecoveryScan::default();
        let mut pages = Pages::default();
        let mut last_tx = None;
        let client0 = permit.0.clone();
        let hub = client0.hints.clone();
        let watch = hub.as_ref().map(|hub| {
            hub.register(OrderBinding {
                order_id: (t.order != B256::ZERO).then(|| format!("{:#x}", t.order)),
                client_id: t.client_id.clone(),
                condition: t.claim.condition.clone(),
                asset_id: t.claim.asset_id.clone(),
                side: t.side,
                requested: t.requested,
                order_kind: t.terms.kind.as_str().to_owned(),
                owner: client0.clob.owner().to_owned(),
            })
        });
        let cancel_monitor = cancel::Registration::new(&client0, &t, watch.clone());
        let watch_for_waker = watch.clone();
        let hub_for_waker = hub.clone();
        let wake = pool.submit_monitor(restored, Some(t.client_id.clone()), move || {
            let client = &permit.0;
            if client.stopping.load(Ordering::Acquire) {
                if let (Some(h), Some(w)) = (&hub, &watch) { h.unregister(w); }
                return None;
            }
            if std::mem::take(&mut initial) {
                let read = pending.take().map(|p| p.read_placement());
                let response = read.as_ref().and_then(|r| r.as_ref().ok());
                drop(reply.take());
                let (kind, provenance) = response.as_ref().map_or((K::Unknown, None), |r|
                    placement_result(t.order, t.terms, r.status, &r.body, r.reused));
                let provenance = if kind == K::Unknown { Some(unresolved_reply(&read)) } else { provenance };
                first_report = Some((kind, jsonutil::now_ns(), provenance));
                if kind == K::Accepted {
                    if let Some(hashes) = response
                        .as_ref()
                        .and_then(|r| r.body.get("transactionsHashes"))
                        .and_then(Json::as_array)
                    {
                        for h in hashes {
                            if let Some(tx) = h.as_str().and_then(|s| s.parse().ok()) {
                                txs.insert(tx);
                            }
                        }
                    }
                }
            }
            // Retain one immutable decision until its one-report handoff succeeds.
            // Keep the permit and watch on failure. A hint must neither spin
            // delivery nor let a later GET overtake the first transport stage.
            if let Some((kind, when, ref provenance)) = first_report {
                let delay = client.poll.max(Duration::from_millis(50));
                if let Some(wait) = delivery_failed_at.and_then(|at| delay.checked_sub(at.elapsed())) {
                    return Some(wait);
                }
                let delivered = client.report(&t, kind, when).is_ok_and(|mut report| {
                    if let Some(reason) = provenance { report.provenance.clone_from(reason); }
                    (client.sink)(VenueAdapterEvent::Reports(vec![report]))
                });
                if !delivered {
                    delivery_failed_at = Some(Instant::now());
                    return Some(delay);
                }
                first_report = None;
                if kind == K::Rejected {
                    if let (Some(h), Some(w)) = (&hub, &watch) { h.unregister(w); }
                    return None;
                }
                accepted = kind == K::Accepted;
                return Some(Duration::ZERO);
            }
            // A hint wake and a 429/backoff wait both resume here. Neither may
            // start REST before its allowed time: the gate shortens only the
            // normal poll delay, never the rate limit or a previous backoff.
            if let Some(wait) = client.rate_gate_remaining() {
                return Some(wait.max(Duration::from_millis(1)));
            }
            if let Some(w) = watch.as_ref() {
                if let Some(wait) = w.gate(Instant::now()) {
                    return Some(wait.max(Duration::from_millis(1)));
                }
            }
            // Restart never submits. Recover a missing hash only from final evidence.
            if t.order == B256::ZERO {
                match client.find_signed_order(&t, &mut recovery, &mut bounds) {
                    Ok(Some(order)) => {
                        t.order = order;
                        if let (Some(h), Some(w)) = (&hub, &watch) {
                            h.bind(w, &format!("{:#x}", t.order));
                        }
                    }
                    result => {
                        if result.is_ok() && recovery.has_more() {
                            return Some(Duration::ZERO);
                        }
                        if let Err(e) = result {
                            recovery = RecoveryScan::default();
                            if last_error != e.to_string() {
                                last_error = e.to_string();
                                (client.sink)(VenueAdapterEvent::Error {
                                    code: "POLYMARKET_RECOVERY_PENDING".into(),
                                    detail: last_error.clone(),
                                });
                            }
                        }
                        return Some(client.poll.max(Duration::from_secs(1)));
                    }
                }
            }
            if bounds.discovery.is_some() && partial.is_none() {
                // A discovery transaction is a requirement, never an ACK.
                accepted = false;
                partial = Some(ResumedPartial::interrupted());
            }
            let dispatch = watch.as_ref().map(|w| w.begin_query(Instant::now()));
            if dispatch.as_ref().is_some_and(|d| d.already_in_flight) {
                // One job per order: this should be unreachable, and opening a
                // second query here would violate the one-in-flight rule.
                return Some(Duration::from_millis(50));
            }
            let hint_force = dispatch.as_ref().is_some_and(|d| d.force_scan)
                || observer.is_some() && seen.len() > verified_fills && t.terms.kind.rests();
            if let Some(d) = &dispatch {
                for tx in &d.private_txs {
                    // Confirmed private transaction hash -> existing receipt
                    // verifier only. Never a direct WS report.
                    txs.insert(*tx);
                }
            }
            // Prefer transaction hints. Re-scan the paginated history periodically to pick
            // up later matches or replacement transactions even if one hint never settles.
            // An uncovered hint expires the current `last_scan` window at once.
            let scan = hint_force || last_scan.is_none_or(|at: Instant| {
                at.elapsed() >= client.poll.max(Duration::from_secs(5))
            });
            if scan && !hint_force {
                last_scan = Some(Instant::now());
            }
            let version = dispatch.as_ref().map(|d| d.dispatch_version);
            if pages.cursor.is_none() { scan_dispatch = version; }
            let mut evidence = QueryEvidence::default();
            evidence.prior_page_epoch = scan_dispatch != version;
            if let Some(guard) = &cancel_monitor { guard.begin(t.order); }
            let result = client.reconcile(
                &t, &mut txs, &mut confirmed, &mut seen, scan, hint_force, &mut pages, &mut last_tx,
                &mut accepted, partial.as_deref_mut(), &mut bounds, &mut evidence,
                watch.as_deref().zip(dispatch.as_ref().map(|d| d.dispatch_version)),
            );
            // An ordinary read failure is diagnostic only. Keep the existing
            // partial working, require fresh receipts on the next observation
            // and do not generate an UNKNOWN or another identity ACK.
            if accepted && t.terms.kind.rests() && !seen.is_empty() && (result.is_err() || evidence.qty.is_none()) {
                accepted = false;
                partial = Some(ResumedPartial::interrupted());
            }
            if accepted {
                partial = None;
            } else if result.is_err() || evidence.qty.is_none() {
                if let Some(prior) = &mut partial {
                    // Retry from fresh pages and receipts. The independently
                    // bound cumulative, terminal reason and transaction set
                    // outlive this scan, including the first interrupted read.
                    prior.finalized.clear();
                    prior.scanned.clear();
                    txs.clear();
                    confirmed.clear();
                    pages = Pages::default();
                }
            }
            // A continuation begun before a gap cannot attest a fresh first page.
            evidence.scan_complete &= scan_dispatch == version;
            evidence.booked_qty = seen
                .values()
                .try_fold(Qty::ZERO, |total, report| total.checked_add(report.qty))
                .unwrap_or(Qty::ZERO);
            let booked = evidence.booked_qty;
            let scanned = evidence.scan_complete && !evidence.prior_page_epoch;
            if let Some(guard) = &cancel_monitor {
                let complete = matches!(result, Ok(false)) && accepted && partial.is_none()
                    && pages.cursor.is_none() && txs == confirmed;
                guard.finish(&bounds, &evidence, complete);
            }
            if watch.is_some() {
                evidence.confirmed_txs.clone_from(&confirmed);
                evidence.record_report_txs(seen.values().filter_map(|report| {
                    report.native_trade_id.as_deref().map(|id| (id, report.qty))
                }));
            }
            // A confirmed missing historical ID can stay reserved without a timer.
            // Never park an active order, partial, matching trade or unresolved receipt.
            historical &= partial.is_none() && evidence.qty.is_none()
                && txs.is_empty() && seen.is_empty() && evidence.trade_rows.is_empty()
                && bounds.required.is_empty() && bounds.discovery.is_none();
            if historical && evidence.order_not_found && pages.cursor.is_none() {
                missing_reads = missing_reads.saturating_add(1);
            }
            let park = historical && evidence.order_not_found && missing_reads >= 2
                && pages.cursor.is_none() && client.rate_gate_remaining().is_none();
            let rate_wait = client.rate_gate_remaining();
            if let (Some(w), Some(d)) = (watch.as_ref(), dispatch.as_ref()) {
                w.finish_query(QueryOutcome {
                    at: Instant::now(),
                    poll: client.poll,
                    dispatch_version: d.dispatch_version,
                    evidence,
                    error: result.as_ref().err().map(|error| error.to_string()),
                    rate_wait,
                    pages_pending: pages.cursor.is_some() && result.is_ok(),
                });
            }
            // A previously booked partial may have no new report at all.
            // Require the complete scan, exact receipts and the same unique
            // OPEN monitor cut as cancellation, after the hint barrier.
            if let Some((id, send)) = &observer {
                if scanned && seen.len() > verified_fills && booked.is_positive() && booked < t.requested
                    && client.cancel_monitors.confirmed_open(&t, booked).is_ok()
                {
                    verified_fills = seen.len();
                    send(crate::recovery::PartialOpen {
                        id: *id, cumulative: booked, fills: seen.values().cloned().collect(),
                    });
                }
            }
            if let Some(h) = &hub { h.write_status(false); }
            match result {
                // Ok(true) only ends the job when delivery has not raced an
                // unverified hint. Never enqueue a second job or POST again.
                Ok(true) if watch.as_ref().is_some_and(|w| w.terminal_recheck_pending()) => {}
                Ok(true) => {
                    if let (Some(h), Some(w)) = (&hub, &watch) { h.unregister(w); }
                    return None;
                }
                Ok(false) if pages.cursor.is_some() => return Some(Duration::ZERO),
                Ok(false) => {}
                Err(e) if e.to_string() != last_error => {
                    last_scan = None;
                    last_error = e.to_string();
                    (client.sink)(VenueAdapterEvent::Error {
                        code: "POLYMARKET_RECONCILIATION_PENDING".into(),
                        detail: last_error.clone(),
                    });
                }
                Err(_) => { last_scan = None; }
            }
            if park && !watch.as_ref().is_some_and(|w| w.newer_signal(version.unwrap_or_default())) {
                last_scan = None;
                return Some(crate::reconciliation::WAIT_FOR_SIGNAL);
            }
            if let Some(w) = watch.as_ref() {
                return Some(w.next_delay(client.poll));
            }
            Some(client.poll)
        });
        if let Some(w) = watch_for_waker {
            w.attach_waker(wake);
        }
        if let Some(h) = &hub_for_waker {
            h.write_status(false);
        }
    }
}
impl VenueTransport for Transport {
    fn drain_reports(&self) -> std::io::Result<Vec<String>> {
        self.scheduler.drain_reports()
    }

    fn endpoint(&self) -> String {
        self.addr.to_string()
    }
    fn capability(&self) -> String {
        self.capability.clone()
    }
    fn send_cancel(
        &self,
        intent: &myrmeon_core::cancel::CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> io::Result<()> {
        match self.cancel_outcome(intent, first)? {
            crate::gateway::CancelOutcome::HandedOff => Ok(()),
            crate::gateway::CancelOutcome::Refused => Err(io::Error::other("Polymarket cancellation refused")),
        }
    }

    fn cancel_outcome(
        &self,
        intent: &myrmeon_core::cancel::CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> io::Result<crate::gateway::CancelOutcome> {
        let target = intent.target();
        if !self.credentials_allow_writes()
            || intent.account() != &self.client.account
            || target.venue != self.client.venue
            || target.product != Product::PredictionClaim
            || (!self.client.claims.contains_key(&target.instrument) && self.rolling_claim(&target.instrument).is_err())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let order = match intent.native_order_id() {
            Some(id) => id.parse::<B256>().ok().filter(|hash| id == format!("{hash:#x}")),
            None if target.native_order.is_some() => self.client.prepared_identity(
                B256::from(*target.logical_order_id.0.as_bytes()),
                target.client_order_id.as_str(),
                &target.instrument,
            ).map_err(io::Error::other)?,
            None => None,
        }.filter(|id| *id != B256::ZERO)
            .ok_or_else(|| io::Error::other("Polymarket cancellation requires the correlated order hash"))?;
        let response = self.client.clob.cancel(order, now_ms().map_err(io::Error::other)? / 1000, first)?
            .read_placement()?;
        cancel::outcome(order, response)
    }

    fn refused_cancel_open(&self, intent: &myrmeon_core::cancel::CancelIntent) -> Option<Qty> {
        self.verify_refused_cancel(intent).ok()
    }

    fn send_order(&self, m: &Json, first: &mut FirstWrite<'_>) -> io::Result<()> {
        if !self.credentials_allow_writes() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let permit = self.client.reserve()?;
        let prepare = || -> PreparationResult<_> {
            if m.str_field("type")? != protocol::VENUE_ORDER
                || Product::parse(m.str_field("product")?)? != Product::PredictionClaim
            {
                return Err(invalid("approved prediction order required").into());
            }
            let instrument = InstrumentId::new(m.str_field("instrument")?)?;
            let extra;
            let (claim,tick)=match self.client.claims.get(&instrument){
                Some(row)=>row,
                None=>{ extra=self.rolling_claim(&instrument)?; &extra }
            };
            let quantity = Qty::from_raw(crate::instrument_precision::quantity("qty", m.str_field("qty")?)?);
            let side = Side::parse(m.str_field("side")?)?;
            let budget = BuyBudget::read(m)?;
            let native = NativeOrder::read(m)?;
            if let Some(native) = &native {
                native.validate(&self.client.venue, Product::PredictionClaim, side, budget.is_some(), false)?;
            }
            let terms = order_terms(native.as_ref())?;
            let target = order_target(terms, side, quantity, budget)?;
            let price = Price::from_raw(crate::instrument_precision::check("price", m.str_field("price")?)?);
            if self.client.live {
                let ticket_fee = self.client.rules.read().map_err(|_| invalid("market rules lock"))?
                    .ticket_fees.get(&instrument).copied();
                let ceiling = self.client.claim_fees.get(&instrument).copied()
                    .or(ticket_fee).unwrap_or(self.client.fee_bps);
                self.verify_terms_with_ceiling(claim, *tick, ceiling)?;
            }
            let ticket_fee = {
                let rules = self.client.rules.read().map_err(|_| invalid("market rules lock"))?;
                rules.validate(&instrument, *tick, target, price)?;
                rules.ticket_fees.get(&instrument).copied()
            };
            let meta = Digest::parse_hex(m.str_field("logical_order_id")?)?;
            let metadata = B256::from(*meta.as_bytes());
            let attempt = Digest::parse_hex(m.str_field("attempt_id")?)?;
            let salt =
                u64::from_be_bytes(attempt.as_bytes()[..8].try_into().expect("eight bytes")) >> 11;
            // The controlled adapter is available in ordinary builds. Check
            // each placement regardless of test flags, before signing or saving.
            self.client.clob.overlap_order_handshake();
            let required = match budget {
                Some(budget) => u128::try_from(budget.total.raw() / 100)
                    .map_err(|_| invalid("invalid collateral budget"))?,
                None if side == Side::Buy => {
                    let principal = price.mul_qty_ceil(quantity)?;
                    let fee = if self.client.live && self.client.claims.contains_key(&instrument) {
                        self.client.fee_bps
                    } else {
                        self.client.claim_fees.get(&instrument).copied()
                            .or(ticket_fee).unwrap_or(self.client.fee_bps)
                    };
                    let reserve = principal.checked_add(principal.fee_ceil(fee)?)?;
                    u128::try_from(reserve.raw()).map_err(|_| invalid("invalid collateral reserve"))?.div_ceil(100)
                }
                None => wire_amounts(target, price, *tick)?.1,
            };
            let begin = Instant::now();
            let verified = self.client.verify_order_allowance(claim, side, required);
            crate::native_http::record_preflight(begin, false);
            verified?;
            let when = now_ms()?;
            if terms.kind == OrderKind::Gtd && terms.expiration_s < when / 1000 + 180 {
                return Err(invalid("GTD expiration must be at least three minutes in the future").into());
            }
            let signed = signed_order_for_intent(
                claim,
                target,
                price,
                *tick,
                salt,
                when,
                self.client.clob.owner(),
                &self.client.key,
                self.client.wallet,
                metadata,
                terms,
            )?;
            let maker_units = field(&Json::parse(&signed.body)?, "order")?
                .str_field("makerAmount")?
                .parse::<u128>()
                .map_err(|_| invalid("maker amount"))?;
            let tracked = Tracked {
                client_id: m.str_field("client_order_id")?.into(),
                order: signed
                    .order_hash
                    .parse()
                    .map_err(|_| invalid("order hash"))?,
                metadata,
                side,
                price,
                requested: quantity,
                claim: claim.clone(),
                maker_units,
                terms,
            };
            Ok((tracked, signed, when, native.is_some(), *tick, target))
        };
        let (t, msg, when, explicit_native, tick, target) = prepare().map_err(|error| error.0)?;
        let client = self.client.clone();
        let reply = self.scheduler.response_slot()?;
        // Explicit native intents must survive restart even if the reply is lost.
        if explicit_native {
            let begin=std::time::Instant::now();
            let saved=client.save_identity(&t);
            crate::native_http::record_preflight(begin,true);
            saved.map_err(io::Error::other)?;
        }
        let mut wrote = false;
        let outcome = client.clob.submit(&msg, when / 1000, &mut |syscall| {
            if !wrote {
                client.rules.read().map_err(|_| io::Error::other("market rules lock"))?
                    .validate(&t.claim.instrument, tick, target, t.price).map_err(io::Error::other)?;
            }
            let n = first(syscall)?;
            wrote |= n > 0;
            Ok(n)
        });
        let (pending, result) = match outcome {
            Ok(p) => (Some(p), Ok(())),
            Err(e) if wrote => (None, Err(e)),
            Err(e) => return Err(e),
        };
        Client::schedule(&self.scheduler, permit, t, pending, Some(reply), false);
        result
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        self.client.stopping.store(true, Ordering::Release);
        // Stop the user stream before the scheduler/client are released: no
        // new hint can enter once `stopping` is set. Dropping `UserStream`
        // sets its stop flag, joins the reader/dispatcher and closes the socket.
        if let Ok(mut stream) = self.stream.lock() {
            stream.take();
        }
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "refusal_tests.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "cancel_tests.rs"]
mod cancel_tests;

#[cfg(test)]
#[path = "h1_tests.rs"]
mod h1_tests;
