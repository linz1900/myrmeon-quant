//! Each independent native Spot order requires a current account-wide cut.
//! Only the Service can acquire evidence or mint a permit. The adapter
//! checks the account, credential revision and actual endpoint together.
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
use super::{authenticated_session, DecisionReceipt};
use super::{
    capital, flush_core_events, jsonutil, protection, record_placement_handoff, AuthorityClock,
    DecisionProposal, Digest, EconError, Mode, MonoTime, PeerRole, Price, Product, Result, Runtime,
    StrategyId,
};
use myrmeon_core::core::IndependentSpotEvidence;
use myrmeon_core::event::{Action, ApprovedOrderRef};
use myrmeon_core::ids::{InstrumentId, LogicalOrderId, Side};
use myrmeon_core::json::Json;
use myrmeon_core::strategy::RuleAction;
use std::sync::{atomic::AtomicBool, Arc};

#[path = "known_orders.rs"]
mod known_orders;
#[cfg(all(
    test,
    feature = "client-range-fixtures",
    feature = "capital-controlled-fixtures"
))]
pub(super) mod recovered_watch;
#[cfg(test)]
#[path = "independent_spot_tests.rs"]
mod tests;

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn fixture_binding(uid: i64) -> Digest {
    IndependentSpotEvidence::fixture_binding(uid)
}

#[derive(Default)]
pub(super) enum Acquisition {
    #[default]
    Unused,
    Pending,
    Verified(Box<IndependentSpotEvidence>),
}

fn denied() -> EconError {
    EconError::Conflict {
        what: "INDEPENDENT_SPOT_AUTHORITY_UNAVAILABLE",
    }
}

// Cannot be constructed outside this module or cloned for another dispatch.
pub(crate) struct Permit {
    order: ApprovedOrderRef,
    lease: Digest,
    observed_ms: i64,
    expires_mono_ns: i64,
    reader_closed: Arc<AtomicBool>,
    target: WriterTarget,
}

// A whole batch is counted before the first report enters the financial
// FIFO. Do not allow a priority Journal ACK to jump ahead of a late fill.
pub(crate) struct ReportPrefix {
    delivery: Arc<super::shutdown::Delivery>,
    applied: u64,
}

impl ReportPrefix {
    pub(crate) fn current(&self) -> bool {
        self.delivery.intact_at(self.applied)
    }

    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            delivery: Arc::default(),
            applied: 0,
        }
    }
}

pub(crate) struct WriterTarget {
    pub(crate) reports: ReportPrefix,
    pub(crate) fence: crate::gateway::SpotFence,
    pub(crate) mode: Mode,
    pub(crate) account: String,
    pub(crate) endpoint: String,
}

// Transport selection is part of the approved lane. An arbitrary endpoint,
// a test credential or an unverified original opening cannot select LIVE.
pub(super) fn approved_lane(config: &super::ServiceConfig) -> bool {
    if config.product != Product::Spot
        || config.venue_name != "binance"
        || !config
            .binance
            .as_ref()
            .is_some_and(|adapter| adapter.history_target(config.mode))
        || config.polymarket.is_some()
        || config.live_credential_ref().is_none()
        || !config.personal_books()
    {
        return false;
    }
    match config.mode {
        Mode::Live => {
            config.controlled_spot_digest.is_none()
                && config.live_config_digest.is_some()
                && config.live_opening_digest == Some(config.account_origin)
        }
        Mode::LiveControlled => {
            config.controlled_spot_digest.is_some()
                && config.live_config_digest.is_none()
                && config.live_opening_digest.is_none()
        }
        _ => false,
    }
}

impl Permit {
    pub(crate) fn into_parts(
        self,
    ) -> (
        ApprovedOrderRef,
        Digest,
        i64,
        i64,
        Arc<AtomicBool>,
        WriterTarget,
    ) {
        (
            self.order,
            self.lease,
            self.observed_ms,
            self.expires_mono_ns,
            self.reader_closed,
            self.target,
        )
    }
}

fn authority(
    rt: &Runtime,
    sid: u64,
    strategy: &StrategyId,
    evidence: &IndependentSpotEvidence,
    mono: &MonoTime,
) -> Result<(Digest, WriterTarget)> {
    let core = rt.core();
    let session = rt.sessions.get(&sid).ok_or_else(denied)?;
    let contract = core
        .capital()
        .confirmed_contract(strategy)
        .ok_or_else(denied)?;
    let age = (jsonutil::now_ns() / 1_000_000).saturating_sub(evidence.observed_ms());
    match &rt.capital_owner.as_ref().ok_or_else(denied)?.history {
        Acquisition::Verified(current) if **current == *evidence => {}
        Acquisition::Unused if cfg!(test) && !evidence.has_history_counts() => {}
        _ => return Err(denied()),
    }
    let (binding, endpoint) = if approved_lane(&rt.config) {
        let native = rt.config.binance.as_ref().ok_or_else(denied)?;
        let revision = rt
            .config
            .live_credential_ref()
            .ok_or_else(denied)?
            .revision();
        let lane = rt
            .config
            .live_config_digest
            .or(rt.config.controlled_spot_digest)
            .ok_or_else(denied)?;
        if !evidence.has_history_counts()
            || !evidence.matches_lane(
                revision,
                lane,
                native.native_spot_history_required(&rt.config),
            )
        {
            return Err(denied());
        }
        let binding = core
            .capital()
            .confirmed_grant()
            .ok_or_else(denied)?
            .credential_binding;
        let endpoint =
            native.independent_writer_endpoint(&rt.config, evidence.native_uid(), binding)?;
        (binding, endpoint)
    } else {
        #[cfg(all(
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        ))]
        {
            if rt.config.mode != Mode::LiveControlled
                || rt.config.account != "synthetic"
                || rt.config.controlled_spot_digest.is_some()
                || rt.config.live_credential_ref().is_some()
            {
                return Err(denied());
            }
            (
                fixture_binding(evidence.native_uid()),
                rt.gateway.fixture_spot_endpoint().ok_or_else(denied)?,
            )
        }
        #[cfg(not(all(
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        )))]
        return Err(denied());
    };
    if rt.config.product != Product::Spot
        || rt.config.venue_name != "binance"
        || participates_in_parent_rule(rt, strategy)
        || rt.shutdown.active()
        || rt.shutdown.reports_pending()
        || rt.shutdown.rejected_input()
        || rt.stopped_strategies.contains(strategy)
        || session
            .reader_closed
            .load(std::sync::atomic::Ordering::Acquire)
        || rt.backpressure
        || rt.gateway_disconnected
        || rt.historical_read_pending
        || (rt.stopped || !rt.economic_restore_complete) && !capital::restart::allowed(rt, strategy)
        || !core.capital_domain_uncertain()
        || super::journal_admission_denial(rt, 1).is_some()
        || rt.journal.epoch() != core.stream_epoch()
        || rt.journal.durable_prefix() != core.seq()
        || Some(rt.journal.durable_digest()) != core.last_event_id()
        || rt.protection.reducing(strategy)
        || !rt.protection.independent_spot_ready(rt, strategy)
        || rt.worker_by_strategy.get(strategy) != Some(&sid)
        || session.role != PeerRole::Worker
        || session.strategy.as_ref() != Some(strategy)
        || session.installed_auth_generation != Some(core.auth_generation())
        || session.manifest_digest != Some(contract.manifest_digest)
        || session.program_digest != Some(contract.program_digest)
        || !rt.gateway.capital_lease_active(strategy)
        || evidence.credential_revision() != binding
        || !(0..1000).contains(&age)
        || mono.checked_diff(evidence.observed_mono())? < 0
        || mono.ticks_ns >= evidence.valid_until_mono_ns()
    {
        return Err(denied());
    }
    let lease = capital::controlled_spot_lease(rt, strategy, sid, binding).ok_or_else(denied)?;
    Ok((
        lease,
        WriterTarget {
            reports: ReportPrefix {
                delivery: rt.shutdown.delivery.clone(),
                applied: rt.shutdown.applied_reports(),
            },
            fence: rt.gateway.independent_fence(strategy),
            mode: rt.config.mode,
            account: rt.config.account.clone(),
            endpoint,
        },
    ))
}

// A retiring cut must not get a new writer stamp after a delayed Journal ACK.
// Core mutation invalidates the writer gate first. Leave the pending proposal
// in place so poll/release_confirmed can deliver a refusal or seal it unsent.
pub(super) fn invalidate(rt: &mut Runtime) {
    if matches!(rt.config.mode, Mode::LiveControlled | Mode::Live)
        && rt.config.product == Product::Spot
    {
        rt.core_mut().invalidate_independent_spot_sale();
        if let Some(owner) = rt.capital_owner.as_mut() {
            owner.history = Acquisition::Unused;
        }
    }
}

// A new venue observation supersedes any earlier exception, even on an
// incomplete read. Revoke before touching the transport. The ordinary path
// never performs an exchange lookup inside admission or the writer gate.
fn begin_history(rt: &mut Runtime, strategy: Option<&StrategyId>) -> Result<Digest> {
    rt.gateway.invalidate_independent_spot();
    rt.core_mut().invalidate_independent_spot_sale();
    rt.capital_owner.as_mut().ok_or_else(denied)?.history = Acquisition::Pending;
    let binding = rt
        .core()
        .capital()
        .confirmed_grant()
        .ok_or_else(denied)?
        .credential_binding;
    if !capital::controlled_spot_binding(rt, binding)
        || super::journal_admission_denial(rt, 1).is_some()
        || rt.journal.durable_prefix() != rt.core().seq()
        || Some(rt.journal.durable_digest()) != rt.core().last_event_id()
        || rt.gateway_disconnected
        || rt.backpressure
        || (rt.stopped || !rt.economic_restore_complete) && !strategy.is_some_and(|id| capital::restart::allowed(rt, id))
    {
        return Err(denied());
    }
    Ok(binding)
}

// Standard arrays carry no independent coverage witness. Even an internally
// consistent scan revokes an older cut and cannot grant write permission.
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn scan_history(rt: &mut Runtime) -> Result<myrmeon_core::json::Json> {
    scan_history_with_pin(rt, None)
}

// For a closed fixture interval only. Pin the independent account statement
// before the first HTTP read, including terminal rows with zero wallet effect.
// The scan timestamp varies, so this comparison grants no freshness or rights.
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn scan_history_with_pin(
    rt: &mut Runtime,
    expected: Option<Digest>,
) -> Result<myrmeon_core::json::Json> {
    let binding = begin_history(rt, None)?;
    let store = known_orders::Store::current(rt)?;
    if let Some(expected) = expected {
        if rt.config.account != "synthetic"
            || rt.config.venue_name != "binance"
            || rt.config.mode != Mode::LiveControlled
            || rt.config.product != Product::Spot
        {
            return Err(denied());
        }
        store.require_archive(&mut rt.spot_history_pin, binding, expected)?;
    }
    let scan = crate::binance::BinanceTransport::controlled_spot_history_scan(
        &rt.config,
        rt.core(),
        &rt.authority,
        binding,
    )?;
    store.publish_scan(&mut rt.spot_history_pin, binding, &scan)?;
    Ok(scan)
}

const ARCHIVE_CONFLICT: &str = "SPOT_HISTORY_ARCHIVE_CONFLICT";

// Only the synthetic two-symbol fixture can select this immutable interval.
fn check_archive(pin: Digest, uid: i64, symbols: &Json) -> Result<()> {
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-controlled-spot-archive/1"))
        .set("venue", Json::str("binance"))
        .set("account", Json::str("synthetic"))
        .set("uid", Json::int(uid))
        .set("product", Json::str("SPOT"))
        .set("from_id", Json::int(0))
        .set("symbols", symbols.clone());
    if Digest::of_json(&statement) != pin {
        return Err(EconError::Conflict {
            what: ARCHIVE_CONFLICT,
        });
    }
    Ok(())
}

const IDENTITY_CONFLICT: &str = "SPOT_HISTORY_IDENTITY_CONFLICT";
const INVALID_OBSERVATION: &str = "SPOT_HISTORY_OBSERVATION_UNVERIFIED";

// Only the synthetic history peer or retained evidence selects this check.
// Recovery has no Runtime yet. Use the actual head pinned by the Journal
// before replay. A successful comparison must never construct an Acquisition.
#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn recheck_replayed_history(
    cfg: &super::ServiceConfig,
    core: &myrmeon_core::core::EconomicCore,
    clock: &myrmeon_core::time::AuthorityClockHandle,
    epoch: u64,
    prefix: (u64, Digest),
    pin: &mut Option<Digest>,
    report: &mut crate::recovery::NativeRecoveryReport,
) {
    let Some(grant) = core.capital().confirmed_grant() else {
        report.issues.push("SPOT_HISTORY_BINDING_UNVERIFIED".into());
        return;
    };
    let binding = grant.credential_binding;
    let Ok(store) = known_orders::Store::at_prefix(cfg, core, epoch, prefix.0, prefix.1) else {
        report.issues.push("SPOT_HISTORY_PREFIX_UNVERIFIED".into());
        return;
    };
    let Ok(scan) =
        crate::binance::BinanceTransport::controlled_spot_history_scan(cfg, core, clock, binding)
    else {
        report.issues.push("SPOT_HISTORY_SCAN_UNVERIFIED".into());
        return;
    };
    match store.publish_scan(pin, binding, &scan) {
        Ok(()) => {}
        Err(EconError::Conflict {
            what: ARCHIVE_CONFLICT,
        }) => report.issues.push(ARCHIVE_CONFLICT.into()),
        Err(EconError::Conflict {
            what: IDENTITY_CONFLICT,
        }) => report.issues.push(IDENTITY_CONFLICT.into()),
        Err(EconError::Conflict {
            what: INVALID_OBSERVATION,
        }) => report.issues.push(INVALID_OBSERVATION.into()),
        Err(_) => report.issues.push("SPOT_HISTORY_STORAGE_UNVERIFIED".into()),
    }
}

impl known_orders::Store {
    fn publish_scan(
        &self,
        pin: &mut Option<Digest>,
        binding: Digest,
        scan: &myrmeon_core::json::Json,
    ) -> Result<()> {
        self.publish(
            pin,
            binding,
            scan.int_field("uid")?,
            scan.get("wallet")
                .ok_or_else(denied)?
                .int_field("updateTime")?,
            scan.get("openOrders")
                .and_then(myrmeon_core::json::Json::as_array)
                .ok_or_else(denied)?,
            known_orders::History::Ordinary(scan.get("symbols").ok_or_else(denied)?),
        )
    }
}

/// Probe a stopped fixture without refreshing the store or installing an acquisition.
#[cfg(all(
    test,
    feature = "client-range-fixtures",
    feature = "capital-controlled-fixtures"
))]
pub(super) fn compare_recovered_counts(rt: &Runtime) -> Result<IndependentSpotEvidence> {
    let pin = rt.spot_history_pin.ok_or_else(denied)?;
    let binding = rt
        .core()
        .capital()
        .confirmed_grant()
        .ok_or_else(denied)?
        .credential_binding;
    let (cut, opens, trades, balances) =
        crate::binance::BinanceTransport::controlled_independent_spot(
            &rt.config,
            rt.core(),
            &rt.authority,
            binding,
        )?;
    let store = known_orders::Store::current(rt)?;
    store.compare_counted(
        pin,
        binding,
        cut.native_uid(),
        cut.observed_ms(),
        opens
            .get("orders")
            .and_then(myrmeon_core::json::Json::as_array)
            .ok_or_else(denied)?,
        &trades,
    )?;
    if let Some(pin) = store.archive(Some(pin), cut.observed_ms())? {
        paired_scan(rt, pin, &cut, &opens, &trades, &balances)?;
    }
    Ok(cut)
}

// Counts cover trades, not canceled orders. A pinned interval needs a new
// ordinary traversal for each acquisition. Never use a prior match as a permit.
fn paired_scan(
    rt: &Runtime,
    pin: Digest,
    cut: &IndependentSpotEvidence,
    opens: &Json,
    trades: &[Json],
    balances: &Json,
) -> Result<Json> {
    let scan = crate::binance::BinanceTransport::controlled_spot_history_scan(
        &rt.config,
        rt.core(),
        &rt.authority,
        cut.credential_revision(),
    )?;
    let symbols = scan.get("symbols").ok_or_else(denied)?;
    check_archive(pin, scan.int_field("uid")?, symbols)?;
    let wallet = scan.get("wallet").ok_or_else(denied)?;
    let ordinary = scan
        .get("openOrders")
        .and_then(Json::as_array)
        .ok_or_else(denied)?;
    let counted = opens
        .get("orders")
        .and_then(Json::as_array)
        .ok_or_else(denied)?;
    if scan.int_field("uid")? != cut.native_uid()
        || wallet.int_field("updateTime")? < cut.observed_ms()
        || wallet.get("balances") != Some(balances)
        || counted.len() != ordinary.len()
        || trades.len() != symbols.as_object().ok_or_else(denied)?.len()
    {
        return Err(denied());
    }
    // Counted opens may lack the native creation time and cumulative quote.
    // Every field they do carry must agree for the same native key.
    let mut index = std::collections::BTreeMap::new();
    for row in ordinary {
        let key = (row.str_field("symbol")?, row.int_field("orderId")?);
        if index.insert(key, row).is_some() {
            return Err(denied());
        }
    }
    for row in counted {
        let key = (row.str_field("symbol")?, row.int_field("orderId")?);
        let native = index.remove(&key).ok_or_else(denied)?;
        if row
            .as_object()
            .ok_or_else(denied)?
            .iter()
            .any(|(k, v)| native.get(k) != Some(v))
        {
            return Err(denied());
        }
    }
    for page in trades {
        let pages = symbols
            .get(page.str_field("symbol")?)
            .and_then(|s| s.get("myTrades"))
            .and_then(Json::as_array)
            .ok_or_else(denied)?;
        let mut counted = page
            .get("trades")
            .and_then(Json::as_array)
            .ok_or_else(denied)?
            .iter();
        for part in pages {
            for row in part.as_array().ok_or_else(denied)? {
                if counted.next() != Some(row) {
                    return Err(denied());
                }
            }
        }
        if counted.next().is_some() {
            return Err(denied());
        }
    }
    if rt.authority.now().ticks_ns >= cut.valid_until_mono_ns() {
        return Err(denied());
    }
    Ok(scan)
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn read_history(rt: &mut Runtime) -> Result<IndependentSpotEvidence> {
    let binding = begin_history(rt, None)?;
    let (cut, opens, trades, balances) =
        crate::binance::BinanceTransport::controlled_independent_spot(
            &rt.config,
            rt.core(),
            &rt.authority,
            binding,
        )?;
    accept_history(rt, binding, (cut, opens, trades, balances))
}

type History = (IndependentSpotEvidence, Json, Vec<Json>, Json);

fn accept_history(
    rt: &mut Runtime,
    binding: Digest,
    result: History,
) -> Result<IndependentSpotEvidence> {
    let (cut, opens, trades, balances) = result;
    if !cut.has_history_counts() || cut.credential_revision() != binding {
        return Err(denied());
    }
    let symbols = opens.get("native_symbols");
    if approved_lane(&rt.config)
        && rt
            .config
            .binance
            .as_ref()
            .is_some_and(|adapter| adapter.native_spot_history_required(&rt.config))
        && symbols
            .and_then(Json::as_object)
            .is_none_or(|rows| rows.is_empty())
    {
        return Err(denied());
    }
    let store = known_orders::Store::current(rt)?;
    if let Some(pin) = store.archive(rt.spot_history_pin, cut.observed_ms())? {
        let scan = paired_scan(rt, pin, &cut, &opens, &trades, &balances)?;
        store.publish_scan(&mut rt.spot_history_pin, binding, &scan)?;
    } else {
        store.publish(
            &mut rt.spot_history_pin,
            binding,
            cut.native_uid(),
            cut.observed_ms(),
            opens
                .get("orders")
                .and_then(myrmeon_core::json::Json::as_array)
                .ok_or_else(denied)?,
            symbols.map_or(
                known_orders::History::Counted(&trades),
                known_orders::History::Ordinary,
            ),
        )?;
    }
    rt.capital_owner.as_mut().ok_or_else(denied)?.history =
        Acquisition::Verified(Box::new(cut.clone()));
    Ok(cut)
}

#[cfg(all(
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn submit(
    rt: &mut Runtime,
    sid: u64,
    proposal: &DecisionProposal,
    reference: Price,
    evidence: &IndependentSpotEvidence,
) -> Result<DecisionReceipt> {
    let mono = rt.authority.now();
    let strategy = &proposal.strategy_instance;
    authority(rt, sid, strategy, evidence, &mono)?;
    let session = authenticated_session(&rt.config, sid, strategy, rt.core().auth_generation())?;
    if rt.domains.route_authenticated(&session, proposal)? != rt.risk_domain
        || rt.protection.deny(rt.core(), proposal, &mono)
    {
        return Err(denied());
    }
    let deadline = mono
        .ticks_ns
        .checked_add(rt.config.order_deadline_ns)
        .ok_or_else(denied)?;
    let logical = rt.visible_time(&mono, None);
    let receipt = rt.core_mut().admit_independent_spot_sale(
        proposal,
        &logical,
        &mono,
        Some(reference),
        deadline,
        evidence,
    )?;
    flush_core_events(rt);
    Ok(receipt)
}

#[cfg(all(
    test,
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
pub(super) fn release(
    rt: &mut Runtime,
    sid: u64,
    order: &ApprovedOrderRef,
    evidence: &IndependentSpotEvidence,
) -> Result<()> {
    let fence = rt.gateway.independent_fence(&order.strategy_instance);
    release_order(rt, sid, order, evidence, fence)
}

fn release_order(
    rt: &mut Runtime,
    sid: u64,
    order: &ApprovedOrderRef,
    evidence: &IndependentSpotEvidence,
    fence: crate::gateway::SpotFence,
) -> Result<()> {
    let mono = rt.authority.now();
    // A premature request cannot release a reservation. Once the Journal
    // catches up, even a rejected replacement spends the one-shot binding.
    if rt.journal.durable_prefix() < rt.core().seq() {
        rt.core_mut()
            .check_waiting_independent_spot_sale(order, evidence, &mono)?;
        return Err(denied());
    }
    rt.core_mut()
        .take_independent_spot_sale(order, evidence, &mono)?;
    let (lease, target) = authority(rt, sid, &order.strategy_instance, evidence, &mono)?;
    if target.fence != fence
        || !protection::final_write_ready(rt, order, mono.ticks_ns)
        || order.domain != rt.risk_domain
    {
        return Err(denied());
    }
    let result = rt.gateway.submit_independent_spot(Permit {
        order: order.clone(),
        lease,
        target,
        observed_ms: evidence.observed_ms(),
        expires_mono_ns: evidence.valid_until_mono_ns(),
        reader_closed: rt
            .sessions
            .get(&sid)
            .ok_or_else(denied)?
            .reader_closed
            .clone(),
    });
    if result == crate::gateway::SubmitAttemptOutcome::PendingHandoff {
        // Only a writer fact can finish this handoff. An unsent attempt
        // remains reserved until that fact reaches the economic owner.
        rt.capital_owner
            .as_mut()
            .expect("verified capital owner")
            .pending_independent = Some(Pending::Writing {
            order: order.clone(),
        });
    }
    record_placement_handoff(rt, order, mono.ticks_ns, result);
    Ok(())
}

// One proof in progress through the writer handoff per account. The
// background reader has no access to a sender or the mutable economic owner.
pub(super) enum Pending {
    Reading {
        terms: (InstrumentId, Side, Price),
        sid: u64,
        message: Json,
        binding: Digest,
        lease: Digest,
        head: Digest,
        fence: crate::gateway::SpotFence,
        current: (u64, u64),
        deadline: i64,
        retried: bool,
        job: Option<std::thread::JoinHandle<Result<History>>>,
    },
    Waiting {
        sid: u64,
        order: ApprovedOrderRef,
        through: u64,
        fence: crate::gateway::SpotFence,
        evidence: Box<IndependentSpotEvidence>,
        lease: Digest,
    },
    Writing {
        order: ApprovedOrderRef,
    },
}

impl Pending {
    fn terms(&self) -> (&InstrumentId, Side, Price) {
        match self {
            Self::Reading {
                terms: (symbol, side, price),
                ..
            } => (symbol, *side, *price),
            Self::Waiting { order, .. } | Self::Writing { order } => {
                (&order.instrument, order.side, order.price)
            }
        }
    }
}

pub(super) fn writer_observed(rt: &mut Runtime, id: LogicalOrderId) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    if matches!(&owner.pending_independent, Some(Pending::Writing { order }) if order.logical_order_id == id)
    {
        owner.pending_independent = None;
        owner.history = Acquisition::Unused;
    }
}

fn crosses(held: Side, limit: Price, rival: Side, bound: Option<Price>) -> bool {
    held != rival
        && bound.is_none_or(|price| match held {
            Side::Buy => price <= limit,
            Side::Sell => price >= limit,
        })
}

// This is only a veto. The owner must never infer a fill, move sibling
// funds or grant a new execution right from a competing proposal.
pub(super) fn crossing(
    rt: &Runtime,
    session: &super::Session,
    proposal: &DecisionProposal,
    message: &Json,
) -> bool {
    let Some(pending) = rt
        .capital_owner
        .as_ref()
        .and_then(|o| o.pending_independent.as_ref())
    else {
        return false;
    };
    let (symbol, held, limit) = pending.terms();
    if session.role != PeerRole::Worker
        || session.execution_instrument.as_ref() != Some(symbol)
        || session.installed_auth_generation != Some(proposal.auth_generation)
        || proposal.auth_generation != rt.core().auth_generation()
        || !proposal.actions.iter().any(Action::is_placement)
        || rt
            .core()
            .capital()
            .confirmed_contract(&proposal.strategy_instance)
            .is_none_or(|contract| {
                session.manifest_digest != Some(contract.manifest_digest)
                    || session.program_digest != Some(contract.program_digest)
                    || contract.definition.str_field("instrument") != Ok(symbol.as_str())
            })
        || super::verified_deadline(rt, session.id, proposal, message)
            .is_none_or(|v| v.deadline_mono_ns <= rt.authority.now().ticks_ns)
    {
        return false;
    }
    proposal.actions.iter().any(|action| match action {
        Action::PlaceNative {
            instrument,
            venue,
            product: Product::Spot,
            side,
            native_order,
            price,
            ..
        } if instrument == symbol && venue.as_str() == rt.config.venue_name => {
            // An unpriced opposite order cannot establish a safe price gap.
            let bounded = native_order.has_limit_price(Product::Spot)
                && native_order.exchange_order_count() == 1
                && price.is_positive();
            crosses(held, limit, *side, bounded.then_some(*price))
        }
        Action::PlaceIoc {
            instrument,
            venue,
            product: Product::Spot,
            side,
            price,
            ..
        } if session.ioc_authorized
            && instrument == symbol
            && venue.as_str() == rt.config.venue_name =>
        {
            crosses(held, limit, *side, price.is_positive().then_some(*price))
        }
        _ => false,
    })
}

// An order with a position cap is valued at the latest trusted mark. When
// this changes after reservation the previous computation cannot authorize
// a first byte. While reading, admission will obtain the latest mark itself.
pub(super) fn observe_mark(rt: &mut Runtime, next: &super::MarketCut) {
    let Some(pending) = rt
        .capital_owner
        .as_ref()
        .and_then(|owner| owner.pending_independent.as_ref())
    else {
        return;
    };
    if pending.terms().0 != &next.instrument {
        return;
    }
    let needs_mark = !matches!(pending, Pending::Reading { .. })
        && (rt.config.limits.max_position_notional.is_positive()
            || rt.config.limits.max_account_position_notional.is_positive());
    let mark = |book: &super::MarketCut| {
        book.last_price
            .or_else(|| book.bids.first().map(|level| level.price))
    };
    if rt
        .execution_books
        .get(&next.instrument)
        .is_none_or(|prior| {
            prior.cut_ref.source_generation != next.cut_ref.source_generation
                || prior.cut_ref.original_deadline_ns > next.cut_ref.original_deadline_ns
                || needs_mark
                    && (mark(prior) != mark(next)
                        || rt
                            .risk_time(&next.cut_ref, rt.authority.now().ticks_ns)
                            .is_none())
        })
    {
        invalidate_market(rt, &next.instrument);
    }
}

// Only the matching history handoff depends on this source's continuity.
// Ordinary orders have a separate per-order valuation and book review.
pub(super) fn invalidate_market(rt: &mut Runtime, symbol: &InstrumentId) {
    let Some(owner) = rt.capital_owner.as_mut() else { return; };
    if owner.pending_independent.as_ref().is_none_or(|pending| pending.terms().0 != symbol) {
        return;
    }
    rt.gateway.invalidate_independent_spot();
    rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane")
        .invalidate_independent_spot_sale();
    owner.history = Acquisition::Unused;
}

// Check the side, offset and size together against one installed IOC
// action. A target position or synthetic protection action has extra state
// and cannot borrow a BUY_IOC or SELL_ALL_IOC permission.
fn cash_ioc_terms(
    rule: &RuleAction,
    side: Side,
    best: Price,
    free: super::Cash,
) -> Option<(Price, super::Qty)> {
    use myrmeon_core::strategy::{scale_qty, NativeProgramEngine};
    let (offset, fraction) = match (rule, side) {
        (
            RuleAction::BuyIoc {
                cash_bps,
                price_offset_bps,
            },
            Side::Buy,
        ) if (1..=10_000).contains(cash_bps) => (*price_offset_bps, Some(*cash_bps)),
        (RuleAction::SellAllIoc { price_offset_bps }, Side::Sell) => (*price_offset_bps, None),
        _ => return None,
    };
    let price = NativeProgramEngine::offset_price(best, offset, side).ok()?;
    let size = match fraction {
        Some(bps) => {
            let budget =
                myrmeon_core::fixed::scale_ratio(free, i128::from(bps), 10_000, false).ok()?;
            scale_qty(budget, price).ok()?
        }
        None => free,
    };
    let qty = myrmeon_core::ledger::cash_to_qty(size).ok()?;
    qty.is_positive().then_some((price, qty))
}

pub(super) fn ioc_authorized(
    rt: &Runtime,
    session: &super::Session,
    action: &Action,
    basis: &super::ExecutionPrice,
) -> bool {
    let Action::PlaceIoc {
        instrument,
        side,
        price,
        qty,
        ..
    } = action
    else {
        return true;
    };
    let Some(book) = rt
        .execution_books
        .get(instrument)
        .filter(|book| book.cut_ref == basis.cut)
    else {
        return false;
    };
    let Some((best, asset)) = (match side {
        Side::Buy => book
            .asks
            .first()
            .zip(super::AssetId::new(rt.config.quote.clone()).ok()),
        Side::Sell => book
            .bids
            .first()
            .zip(rt.core().instrument_base(instrument).cloned()),
    }) else {
        return false;
    };
    let Some(ledger) = session
        .strategy
        .as_ref()
        .and_then(|id| rt.core().ledger().strategy(id))
    else {
        return false;
    };
    let free = if *side == Side::Buy {
        let Some(room) = session.strategy.as_ref().and_then(|id| rt.core().order_cash_capacity(id).ok()) else {
            return false;
        };
        room
    } else { ledger.assets.balance(&asset).free };
    session.ioc_authorized
        && session
            .native_rules
            .iter()
            .any(|rule| cash_ioc_terms(rule, *side, best.price, free) == Some((*price, *qty)))
}

// The portfolio evidence path installs directly into Core. Never bypass
// a Parent rule that owns this strategy, or fence an unrelated member.
fn participates_in_parent_rule(rt: &Runtime, strategy: &StrategyId) -> bool {
    rt.groups.iter().any(|group| group.rules.iter().any(|rule| {
        rule.domains.contains(&rt.risk_domain) && rule.rule.members.contains(strategy)
    }))
}

pub(super) fn candidate(
    rt: &Runtime,
    strategy: &StrategyId,
    sid: u64,
    proposal: Option<&DecisionProposal>,
) -> Option<Digest> {
    if !rt.core().capital_domain_uncertain()
        || capital::independent_worker(rt, strategy)
        || rt.capital_owner.as_ref()?.pending_independent.is_some()
        || rt.shutdown.reports_pending()
        || rt.shutdown.rejected_input()
        || !approved_lane(&rt.config)
        || rt.shutdown.active()
        || rt.stopped_strategies.contains(strategy)
        || rt.gateway_disconnected
        || rt.backpressure
        || rt.historical_read_pending
        || (rt.stopped || !rt.economic_restore_complete) && !capital::restart::allowed(rt, strategy)
        || participates_in_parent_rule(rt, strategy)
        || !rt.protection.independent_spot_ready(rt, strategy)
        || rt.protection.reducing(strategy)
        || !rt.gateway.capital_lease_active(strategy)
    {
        return None;
    }
    // An input may carry a lease before the proposal exists. It cannot
    // establish ownership or authorize a read for an unrelated book.
    let contract = rt.core().capital().confirmed_contract(strategy)?;
    let session = rt.sessions.get(&sid)?;
    if session.strategy.as_ref() != Some(strategy)
        || session.role != PeerRole::Worker
        || session
            .reader_closed
            .load(std::sync::atomic::Ordering::Acquire)
        || session.installed_auth_generation != Some(rt.core().auth_generation())
        || session.manifest_digest != Some(contract.manifest_digest)
        || session.program_digest != Some(contract.program_digest)
        || rt.worker_by_strategy.get(strategy) != Some(&sid)
    {
        return None;
    }
    if let Some(proposal) = proposal {
        let (instrument, side, price, qty) = rt.core().independent_spot_candidate(proposal)?;
        if &proposal.strategy_instance != strategy
            || contract.definition.str_field("instrument").ok()? != instrument.as_str()
            || session.execution_instrument.as_ref() != Some(instrument)
            || !rt
                .core()
                .independent_spot_resources_available(strategy, instrument, side, price, qty)
        {
            return None;
        }
    }
    let binding = rt.core().capital().confirmed_grant()?.credential_binding;
    capital::controlled_spot_lease(rt, strategy, sid, binding)
}

// A shared tick can produce ordinary sibling NO_ORDER receipts before a
// placement's Journal prefix is durable. A missing economic revision, a
// non-economic event without the matching revision, or any other proposal
// must retire that attempt. No evidence is ever rebased to another head.
fn idle_progress(idle: Option<(u64, u64)>, from: (u64, u64), to: (u64, u64)) -> bool {
    let (sequence, revision) = from;
    let (next, through) = to;
    next > sequence
        && through > revision
        && next - sequence == through - revision
        && idle.is_some_and(|(start, end)| start <= revision && end == through)
}

fn idle_receipt(payload: &Json) -> bool {
    payload.int_field("actions") == Ok(0)
        && payload
            .get("orders")
            .and_then(Json::as_array)
            .is_some_and(|rows| rows.is_empty())
        && payload.get("cancellations").is_none()
        && payload
            .get("original_proposal")
            .and_then(|p| p.get("actions"))
            .and_then(Json::as_array)
            .is_some_and(|actions| {
                !actions.is_empty()
                    && actions
                        .iter()
                        .all(|a| a.str_field("kind") == Ok("NO_ORDER"))
            })
}

pub(super) fn start(
    rt: &mut Runtime,
    sid: u64,
    proposal: &DecisionProposal,
    message: &Json,
    lease: Digest,
    deadline: i64,
) -> Result<()> {
    let (symbol, side, price, _) = rt
        .core()
        .independent_spot_candidate(proposal)
        .ok_or_else(denied)?;
    let fence = rt.gateway.independent_fence(&proposal.strategy_instance);
    let current = (rt.core().seq(), rt.core().financial_revision());
    let durable = rt.journal.durable_prefix();
    if deadline <= rt.authority.now().ticks_ns
        || rt.journal.produced_prefix() != current.0
        || durable > current.0
    {
        return Err(denied());
    }
    if durable < current.0 {
        let revision = current
            .1
            .checked_sub(current.0 - durable)
            .ok_or_else(denied)?;
        if !idle_progress(rt.idle_revisions, (durable, revision), current)
            || rt.journal.pending_matching(|event| {
                event.event_type != myrmeon_core::event::DomainEventType::DecisionAccepted
                    || !idle_receipt(&event.payload)
            })
        {
            return Err(denied());
        }
    }
    let head = rt.core().last_event_id().ok_or_else(denied)?;
    let binding = rt
        .core()
        .capital()
        .confirmed_grant()
        .ok_or_else(denied)?
        .credential_binding;
    // Let already queued siblings run. No network read or reservation is
    // started until the owner observes a fully verified durable prefix.
    invalidate(rt);
    let owner = rt.capital_owner.as_mut().ok_or_else(denied)?;
    owner.history = Acquisition::Pending;
    owner.pending_independent = Some(Pending::Reading {
        terms: (symbol.clone(), side, price),
        sid,
        message: message.clone(),
        fence,
        binding,
        lease,
        head,
        current,
        deadline,
        retried: false,
        job: None,
    });
    Ok(())
}

pub(super) fn poll(rt: &mut Runtime) {
    let Some(slot) = rt
        .capital_owner
        .as_mut()
        .map(|o| &mut o.pending_independent)
    else {
        return;
    };
    if !matches!(slot, Some(Pending::Reading { job, .. })
        if job.as_ref().is_none_or(|read| read.is_finished()))
    {
        return;
    }
    let Some(Pending::Reading {
        terms,
        sid,
        message,
        fence,
        binding,
        lease,
        head,
        current,
        deadline,
        retried,
        job,
    }) = slot.take()
    else {
        return;
    };
    let Ok(proposal) = crate::protocol::proposal_from(&message) else {
        return;
    };
    let result = (|| -> Result<Option<IndependentSpotEvidence>> {
        // A failed acquisition cannot be retried as an empty decision.
        let rows = job
            .map(|read| read.join().map_err(|_| denied())?)
            .transpose()?;
        let next = (rt.core().seq(), rt.core().financial_revision());
        let latest = rt.core().last_event_id().ok_or_else(denied)?;
        let advanced = head != latest;
        if (advanced && !idle_progress(rt.idle_revisions, current, next))
            || (!advanced && next != current)
            || rt.authority.now().ticks_ns >= deadline
            || rt.gateway.independent_fence(&proposal.strategy_instance) != fence
            || candidate(rt, &proposal.strategy_instance, sid, Some(&proposal)) != Some(lease)
            || !matches!(
                rt.capital_owner.as_ref().map(|o| &o.history),
                Some(Acquisition::Pending)
            )
            || super::journal_admission_denial(rt, 1).is_some()
            || rt.journal.produced_prefix() != next.0
            || rt.journal.durable_prefix() > next.0
        {
            return Err(denied());
        }
        let durable = rt.journal.durable_prefix() == next.0;
        if durable && rt.journal.durable_digest() != latest {
            return Err(denied());
        }
        let mut retried = retried;
        if let Some(rows) = rows {
            if !advanced {
                if !durable {
                    return Err(denied());
                }
                return accept_history(rt, binding, rows).map(Some);
            }
            if retried {
                return Err(denied());
            }
            retried = true;
        }
        let job = if durable {
            // This is a fresh history traversal at the exact new head.
            // Reuse neither pages nor authority from an earlier attempt.
            if begin_history(rt, Some(&proposal.strategy_instance))? != binding {
                return Err(denied());
            }
            let read = crate::binance::BinanceTransport::prepare_spot_history(
                &rt.config,
                rt.core(),
                &rt.authority,
                binding,
            )?;
            Some(
                std::thread::Builder::new()
                    .name("spot-evidence".into())
                    .spawn(read)
                    .map_err(|_| denied())?,
            )
        } else {
            None
        };
        rt.capital_owner
            .as_mut()
            .ok_or_else(denied)?
            .pending_independent = Some(Pending::Reading {
            terms,
            sid,
            message: message.clone(),
            fence,
            binding,
            lease,
            head: latest,
            current: next,
            deadline,
            retried,
            job,
        });
        Ok(None)
    })();
    match result {
        Ok(None) => {}
        Ok(Some(cut)) => {
            // Re-enter all ordinary session, rule, risk, cut and deadline checks.
            super::handle_proposal_with_history(rt, sid, &message, Some(&cut));
        }
        Err(_) => {
            super::refuse_proposal(rt, sid, &proposal, "INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE");
        }
    }
}

pub(super) fn admit(
    rt: &mut Runtime,
    sid: u64,
    proposal: &DecisionProposal,
    logical: &super::LogicalTime,
    reference: Price,
    deadline: Option<i64>,
    evidence: &IndependentSpotEvidence,
) -> Result<myrmeon_core::core::DecisionAdmission> {
    let mono = rt.authority.now();
    authority(rt, sid, &proposal.strategy_instance, evidence, &mono)?;
    if rt.protection.deny(rt.core(), proposal, &mono) {
        return Err(denied());
    }
    let limit = mono
        .ticks_ns
        .checked_add(rt.config.order_deadline_ns)
        .ok_or_else(denied)?;
    rt.core_mut().admit_independent_spot_sale_decision(
        proposal,
        logical,
        &mono,
        Some(reference),
        deadline.ok_or_else(denied)?.min(limit),
        evidence,
    )
}

pub(super) fn queue(
    rt: &mut Runtime,
    sid: u64,
    order: &ApprovedOrderRef,
    evidence: &IndependentSpotEvidence,
    lease: Digest,
) {
    let through = rt.core().seq();
    let fence = rt.gateway.independent_fence(&order.strategy_instance);
    if let Some(owner) = rt
        .capital_owner
        .as_mut()
        .filter(|o| o.pending_independent.is_none())
    {
        owner.pending_independent = Some(Pending::Waiting {
            sid,
            order: order.clone(),
            through,
            fence,
            evidence: Box::new(evidence.clone()),
            lease,
        });
    } else {
        let mono = rt.authority.now();
        super::exit_guard::seal(rt, order.logical_order_id, &mono);
    }
}

pub(super) fn release_confirmed(rt: &mut Runtime) {
    let durable = rt.journal.durable_prefix();
    let Some(slot) = rt
        .capital_owner
        .as_mut()
        .map(|o| &mut o.pending_independent)
    else {
        return;
    };
    if !matches!(slot, Some(Pending::Waiting { through, .. }) if *through <= durable) {
        return;
    }
    let Some(Pending::Waiting {
        sid,
        order,
        through,
        fence,
        evidence,
        lease,
    }) = slot.take()
    else {
        return;
    };
    if through != rt.core().seq()
        || rt.gateway.independent_fence(&order.strategy_instance) != fence
        || capital::controlled_spot_lease(
            rt,
            &order.strategy_instance,
            sid,
            evidence.credential_revision(),
        ) != Some(lease)
        || release_order(rt, sid, &order, &evidence, fence).is_err()
    {
        rt.core_mut().invalidate_independent_spot_sale();
        let mono = rt.authority.now();
        super::exit_guard::seal(rt, order.logical_order_id, &mono);
    }
    flush_core_events(rt);
}
