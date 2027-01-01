//! Independent bounded observations. Not a recovery witness and never a posting.
use myrmeon_core::{
    core::EconomicCore,
    error::{EconError, Result},
    event::{Action, ApprovedOrderRef},
    fixed::Cash,
    ids::{AssetId, Digest, InstrumentId, LogicalOrderId, Product, Side, StrategyId},
    json::Json,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Coalescing wake signal for the single account observer.
///
/// Unknown external activity (for example a private-stream frame for an order
/// the lane has not bound) may only ask the observer to read sooner. A hint
/// names no order, claims no ownership, creates no debit and never extends the
/// observation lease or its time-to-live. Many notifications collapse into one
/// bounded earlier read which the observer itself rate-limits.
#[derive(Clone, Debug, Default)]
pub(crate) struct AccountHint {
    inner: Arc<AccountHintState>,
}
#[derive(Debug, Default)]
struct AccountHintState {
    pending: AtomicBool,
    notifications: AtomicU64,
    coalesced: AtomicU64,
    consumed: AtomicU64,
}
impl AccountHint {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    /// Record external activity that the caller cannot attribute. Safe to call
    /// from any thread and bounded by a single pending bit.
    pub(crate) fn notify(&self) {
        self.inner.notifications.fetch_add(1, Ordering::Relaxed);
        if self.inner.pending.swap(true, Ordering::AcqRel) {
            self.inner.coalesced.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(crate) fn pending(&self) -> bool {
        self.inner.pending.load(Ordering::Acquire)
    }
    /// Consume every hint accumulated since the previous take. Exactly one
    /// caller sees `true` per pending batch.
    pub(crate) fn take(&self) -> bool {
        if self.inner.pending.swap(false, Ordering::AcqRel) {
            self.inner.consumed.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
    pub(crate) fn summary(&self) -> Json {
        Json::object()
            .set("pending", Json::Bool(self.pending()))
            .set(
                "notifications",
                Json::int(self.inner.notifications.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "coalesced",
                Json::int(self.inner.coalesced.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
            .set(
                "consumed",
                Json::int(self.inner.consumed.load(Ordering::Relaxed).min(i64::MAX as u64) as i64),
            )
    }
}
/// Process-wide account hint registry. An adapter that sees unattributable
/// activity only needs the account identity to request one earlier observation;
/// it gains no authority over orders or balances.
pub(crate) fn account_hint_for(account: &str) -> AccountHint {
    static HINTS: OnceLock<Mutex<BTreeMap<String, AccountHint>>> = OnceLock::new();
    HINTS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(account.to_owned())
        .or_insert_with(AccountHint::new)
        .clone()
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct Fence {
    pub valid_until: Option<i64>,
    pub proof_generation: Option<u64>,
    pub conflict: bool,
    pub loss: bool,
    pub mark_until: Option<i64>,
    pub strategy_expiry: BTreeMap<StrategyId, i64>,
    pub strategies: BTreeSet<StrategyId>,
    // Separate from loss marks. Revaluation and risk-policy changes cannot clear it.
    pub manual_reducing: Option<StrategyId>,
    pub reducing_books: BTreeSet<StrategyId>,
    // Volatile current-resource evidence. None is the old strict account-proof lane.
    pub resources: Option<ResourceView>,
    pub predecessors: Arc<[myrmeon_core::core::PlacementPredecessor]>,
    // Localized inventory incidents are separate from the whole-account proof.
    // Only the managed-personal Polymarket witness installs this state.
    pub inventory: Option<current_resources::inventory::InventoryGuard>,
    pub inventory_quote: Option<AssetId>,
    pub inventory_bases: BTreeMap<InstrumentId, AssetId>,
}
impl Fence {
    // Returns whether queued authority must be invalidated for this scope.
    pub(crate) fn set_mark(
        &mut self,
        owner: Option<&StrategyId>,
        hold: bool,
        until: Option<i64>,
        now: i64,
    ) -> bool {
        let (old, expiry) = if let Some(s) = owner {
            let was = self.strategies.contains(s);
            if was != hold {
                if hold {
                    self.strategies.insert(s.clone());
                } else {
                    self.strategies.remove(s);
                }
            }
            let old = if let Some(t) = until {
                if let Some(e) = self.strategy_expiry.get_mut(s) {
                    Some(std::mem::replace(e, t))
                } else {
                    self.strategy_expiry.insert(s.clone(), t)
                }
            } else {
                self.strategy_expiry.remove(s)
            };
            (was, old)
        } else {
            (
                std::mem::replace(&mut self.loss, hold),
                std::mem::replace(&mut self.mark_until, until),
            )
        };
        old != hold || expiry != until && expiry.is_some_and(|t| now >= t)
    }
    pub fn stale(&self, generation: u64, now: i64) -> bool {
        self.valid_until.is_some_and(|t| now >= t)
            || self.proof_generation.is_some_and(|g| g != generation)
    }
    fn deny(&self, strategy: &StrategyId, reduction: bool, now: i64, generation: u64) -> bool {
        self.restriction(strategy, reduction, now, generation).is_some()
    }
    /// Asset-scoped inventory veto. `None` means only that this layer adds no
    /// further restriction; the original STOP, authorization, loss, capacity
    /// and OMS checks remain mandatory.
    pub(crate) fn inventory_asset_block(
        &self,
        assets: &[AssetId],
    ) -> Option<current_resources::inventory::Block> {
        let guard = self.inventory.as_ref()?;
        let keys: Vec<&str> = assets.iter().map(AssetId::as_str).collect();
        let check = if keys.is_empty() {
            current_resources::inventory::Check::Unresolved
        } else {
            current_resources::inventory::Check::Trade(&keys)
        };
        guard.veto(guard.domain(), check)
    }
    fn inventory_order_block(
        &self,
        order: &ApprovedOrderRef,
    ) -> Option<current_resources::inventory::Block> {
        let guard = self.inventory.as_ref()?;
        if order.product == Product::Perpetual {
            return guard.veto(guard.domain(), current_resources::inventory::Check::Unresolved);
        }
        let base = self
            .inventory_bases
            .get(&order.instrument)
            .cloned()
            .or_else(|| {
                (order.product == Product::PredictionClaim)
                    .then(|| AssetId::new(order.instrument.as_str()).ok())
                    .flatten()
            });
        let Some(base) = base else {
            return guard.veto(guard.domain(), current_resources::inventory::Check::Unresolved);
        };
        let mut assets = vec![base];
        if order.side == Side::Buy {
            let Some(quote) = self.inventory_quote.as_ref() else {
                return guard.veto(
                    guard.domain(),
                    current_resources::inventory::Check::Unresolved,
                );
            };
            assets.push(quote.clone());
        }
        self.inventory_asset_block(&assets)
    }
    /// Every resource a written order depends on under the localized personal
    /// guard: its outcome token and, for a BUY, the shared quote.  `None` means
    /// this lane has no localized dependency map; an empty `Some` means the
    /// dependency is unknown and the final write must therefore fail closed.
    fn managed_dependencies(&self, order: &ApprovedOrderRef) -> Option<Vec<AssetId>> {
        let quote = self.inventory_quote.as_ref()?;
        if order.product == Product::Perpetual {
            return Some(Vec::new());
        }
        let base = self
            .inventory_bases
            .get(&order.instrument)
            .cloned()
            .or_else(|| {
                (order.product == Product::PredictionClaim)
                    .then(|| AssetId::new(order.instrument.as_str()).ok())
                    .flatten()
            });
        let Some(base) = base else { return Some(Vec::new()); };
        let mut assets = vec![base];
        if order.side == Side::Buy {
            assets.push(quote.clone());
        }
        Some(assets)
    }
    pub(crate) fn restriction(&self, strategy: &StrategyId, reduction: bool, now: i64, generation: u64) -> Option<&'static str> {
        self.scope_restriction(Some(strategy), reduction, now, generation)
    }
    // None asks for account-wide restrictions only, without inventing a strategy.
    pub(crate) fn scope_restriction(&self, strategy: Option<&StrategyId>, reduction: bool, now: i64, generation: u64) -> Option<&'static str> {
        self.check_restrictions(strategy, reduction, false, now, generation)
    }
    // A dispatch ticket precedes the decision. A durable drain can solicit
    // a reduction, but is not itself an observed reduction. Keep every
    // freshness, loss, mark and resource check active until the order exists.
    pub(crate) fn worker_lease_restriction(&self, strategy: &StrategyId, draining: bool, now: i64, generation: u64) -> Option<&'static str> {
        self.check_restrictions(Some(strategy), false, draining, now, generation)
    }
    fn check_restrictions(&self, strategy: Option<&StrategyId>, reduction: bool, draining: bool, now: i64, generation: u64) -> Option<&'static str> {
        if self.conflict { return Some("ACCOUNT_CONFLICT"); }
        if let Some(resource) = &self.resources {
            if resource.conflict.is_some() { return Some("ACCOUNT_RESOURCE_CONFLICT"); }
            if !resource.stamp.fresh(generation, now) { return Some("ACCOUNT_RESOURCE_STALE"); }
            // With the localized managed-personal guard installed, shortages
            // are enforced per dependency asset at the actual trade gates.
            // Without it, retain the old fail-closed global rule.
            if self.inventory.is_none()
                && resource.shortages.values().any(|v| v.is_positive())
            {
                return Some("ACCOUNT_RESOURCE_SHORTAGE");
            }
        }
        if reduction { return None; }
        if !draining && strategy.is_some_and(|s| self.manual_reducing.as_ref() == Some(s) || self.reducing_books.contains(s)) {
            return Some("REDUCE_ONLY");
        }
        if self.loss { return Some("ACCOUNT_LOSS_PROTECTION"); }
        if strategy.is_some_and(|s| self.strategies.contains(s)) { return Some("STRATEGY_LOSS_PROTECTION"); }
        if self.mark_until.is_some_and(|t| now >= t) { return Some("ACCOUNT_MARK_EXPIRED"); }
        if strategy.and_then(|s| self.strategy_expiry.get(s)).is_some_and(|t| now >= *t) { return Some("STRATEGY_MARK_EXPIRED"); }
        if self.proof_generation.is_some_and(|g| g != generation) { return Some("ACCOUNT_GENERATION_CHANGED"); }
        if self.valid_until == Some(0) { return Some("ACCOUNT_SYNC_REQUIRED"); }
        self.stale(generation, now).then_some("ACCOUNT_EVIDENCE_EXPIRED")
    }
    pub fn proposal(
        &self,
        core: &EconomicCore,
        owner: &StrategyId,
        actions: &[Action],
        now: i64,
        generation: u64,
    ) -> bool {
        if !self.deny(owner, false, now, generation) {
            return false;
        }
        actions.iter().any(|a| {
            if !a.is_placement() {
                return false;
            }
            if self.conflict {
                return true;
            }
            let (product, side, instrument, axis) = match a {
                Action::PlaceNative {
                    product,
                    side,
                    instrument,
                    native_order,
                    ..
                } => (
                    *product,
                    *side,
                    instrument,
                    native_order.perp_position_side().unwrap_or_default(),
                ),
                Action::PlaceIoc {
                    product,
                    side,
                    instrument,
                    ..
                } => (*product, *side, instrument, Default::default()),
                _ => return true,
            };
            if product != Product::Perpetual {
                return side != Side::Sell;
            }
            // Core will still reject any reversal or already-reserved size,
            // and stamps reduce_only on every provable reduction.
            !core
                .perp()
                .position_on(owner, instrument, axis)
                .is_some_and(|p| {
                    p.qty.is_positive() && side == Side::Sell
                        || p.qty.is_negative() && side == Side::Buy
                })
        })
    }
    pub fn order(&self, o: &ApprovedOrderRef, now: i64) -> bool {
        // A newer observation can reveal a missing predecessor after enqueue.
        // Re-evaluate the exact queued terms before any reduction bypass.
        if self.predecessors.iter().any(|old| old.dependency(
            &o.strategy_instance, &o.instrument, o.side, o.price, o.native_order.as_ref(),
        ).is_some()) {
            return true;
        }
        // Inventory attribution is evaluated before the generic reduction
        // bypass: an old SELL is still a trade dependent on the short asset,
        // and a target-rebuy BUY may spend pUSD while depending on the token.
        if self.inventory_order_block(o).is_some() {
            return true;
        }
        if self.deny(
            &o.strategy_instance,
            if o.product == Product::Perpetual {
                o.perp_options.reduce_only
            } else {
                o.side == Side::Sell
            },
            now,
            o.auth_generation,
        ) {
            return true;
        }
        if let Some(resource) = &self.resources {
            // The final Gateway write re-checks the same action dependencies
            // that preview/admission check: an accepted quote alone is not
            // readiness when the target outcome's evidence is stale or missing.
            if let Some(dependencies) = self.managed_dependencies(o) {
                if dependencies.is_empty()
                    || resource
                        .reserved_dependencies_block(&dependencies, o, now)
                {
                    return true;
                }
            }
            // The observation and the reservation are different facts.  The
            // pre-admission gate checked the remaining user budget; this final
            // check verifies that the venue capacity still covers this order
            // once every other unreflected responsibility has been deducted.
            if !resource.order_allows(&o.logical_order_id, now, o.auth_generation) {
                return true;
            }
        }
        false
    }
}

/// Identity of one confirmed own fill supplied to the account observer at cut
/// start.  The adapter uses it only to read the finalized receipt covering that
/// fill; it is never treated as proof by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FillIdentity {
    pub native_trade_id: String,
    pub venue_order_id: String,
    pub instrument: String,
    pub side: Side,
    pub qty: Cash,
    pub gross_quote: Option<Cash>,
    pub fee: Cash,
    pub fee_asset: String,
}

/// One bounded account-watch read: instruments outside the authorization plus
/// the own fills confirmed by Core before the read started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchInput {
    pub retired: BTreeSet<String>,
    pub fills: Vec<FillIdentity>,
    /// OMS identities, never inferred from a wallet, API credential or row.
    /// Only used for selecting supplemental watch reads, not authorization.
    pub managed_pm: BTreeSet<(String, String)>,
}

/// Trusted balance-cut identity.  Every balance in the Snapshot was read from
/// the CLOB at this canonical finalized block and matched against the chain at
/// the same height/hash.  Fill coverage is always compared to this cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BalanceCut {
    pub wallet: String,
    pub chain_id: u64,
    pub block_number: u64,
    pub block_hash: String,
    /// instrument -> venue outcome asset id (the claim token bound to it).
    pub claims: BTreeMap<String, String>,
}

/// Finalized receipt evidence for one own fill, produced by the trusted adapter.
/// Absence means uncovered; nothing is credited from cumulative quantity or
/// balance equality alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FillCoverage {
    pub native_trade_id: String,
    pub tx_hash: String,
    pub log_index: u64,
    pub block_number: u64,
    pub block_hash: String,
    pub wallet: String,
    pub chain_id: u64,
    pub asset_id: String,
    pub order_hash: String,
    pub side: Side,
    pub shares: Cash,
    pub gross_quote: Cash,
    pub fee: Cash,
    pub fee_asset: String,
}

/// One booked fill's debit in the order's resource asset, covered by a specific
/// finalized balance cut.  This is the only evidence that may mark booked fill
/// cost as already reflected in a balance reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReflectedFills {
    pub proof: ReflectedProof,
    /// native trade id -> booked debit amount in the order's resource asset.
    pub fills: BTreeMap<String, Cash>,
    // Retain evidence only for a repeated read of this exact cut. Height
    // alone does not prove ancestry, even if the block was once finalized.
    pub receipts: BTreeMap<String, FillCoverage>,
    pub instrument: String,
    pub price: myrmeon_core::fixed::Price,
    pub qty: Cash,
    pub resource: AssetId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReflectedProof {
    pub wallet: String,
    pub chain_id: u64,
    pub block_number: u64,
    pub block_hash: String,
    pub generation: u64,
    pub epoch: u64,
}

/// A current account observation has its own lifetime.  It is deliberately not
/// a `Cut`: `Cut` belongs to the recovery/loss verdict and is discarded when an
/// unrelated economic event occurs.  Current resource capacity must be allowed
/// to remain a bound after a local reservation, while never being refreshed by
/// a read that crossed that reservation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResourceStamp {
    pub epoch: u64,
    pub generation: u64,
    pub start_sequence: u64,
    pub end_sequence: u64,
    /// Monotonic service-clock bounds used by the live writer gate.
    pub observed_ns: i64,
    pub valid_until_ns: i64,
    /// UTC observation time for display/audit; never used as a lease clock.
    pub observed_wall_ns: i64,
}

impl ResourceStamp {
    pub(crate) fn fresh(&self, generation: u64, now: i64) -> bool {
        // Whole-account start/end sequences are kept for audit only.  Freshness
        // is decided per asset by the accepted observation's evidence version
        // (see ResourceView::stale), so an unrelated asset's economic event no
        // longer invalidates this lease.  Its own time boundary is never
        // extended by another asset's observation.
        self.generation == generation
            && self.observed_ns <= now
            && now < self.valid_until_ns
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResourceAsset {
    pub total: Cash,
    pub available: Cash,
    pub locked: Cash,
}

/// The maximum this order could still debit the account.  It is derived from
/// the existing reservation/order facts; it is never a ledger posting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceExposure {
    pub owner: StrategyId,
    pub asset: AssetId,
    pub worst: Cash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceOrder {
    pub owner: StrategyId,
    pub asset: AssetId,
    /// Part of this order's worst debit not evidenced in the observation baseline.
    pub worst_unreflected: Cash,
    /// The order identity was already present in the observation-cut Core state.
    pub reflected: bool,
    // Gaps are latched within a single observation. A new or changed debit
    // cannot claim that it was reserved before an existing provisional gap.
    prior_gaps: usize,
}

// Account-scoped policy helpers. Wire to verified Core inputs before use.
// Their standalone tests alone do not change live admission policy.
#[path = "current_resources/mod.rs"]
pub(crate) mod current_resources;

#[path = "inventory_refresh.rs"]
pub(crate) mod inventory_refresh;

#[path = "pm_external.rs"]
mod pm_external;

/// Exact arithmetic inputs are all ordinary current-state values.  No variant
/// stores a second balance: `assets` is the venue observation, `owner_free` is
/// the Core's existing per-owner free bucket, and `orders` is the current
/// obligation projection against the observation cut.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResourceView {
    pub(crate) external: std::sync::Arc<pm_external::Projection>,
    pub stamp: ResourceStamp,
    pub assets: BTreeMap<AssetId, ResourceAsset>,
    // Local settlements since this observation. These amounts never increase
    // spendable capacity or replace the adapter's proof of reflected debits.
    cut: Option<Arc<BalanceCut>>,
    booked: BTreeMap<AssetId, Cash>,
    incoming: BTreeSet<AssetId>,
    gap_index: BTreeMap<AssetId, usize>,
    // Signed current claims minus observed total, separate from the
    // high-water mark that continues to block new spending.
    current_difference: BTreeMap<AssetId, Cash>,
    pub owner_free: BTreeMap<StrategyId, BTreeMap<AssetId, Cash>>,
    // Build the immutable order map and per-asset index in the same projection.
    orders: BTreeMap<LogicalOrderId, ResourceOrder>,
    local_debits: BTreeMap<AssetId, Option<Cash>>,
    /// `owned claim - venue total`, latched so a later external top-up cannot
    /// erase a previously observed shortage without explicit reconciliation.
    pub shortages: BTreeMap<AssetId, Cash>,
    pub conflict: Option<String>,
    /// Per-asset evidence versions captured at the read cut (audit/identity).
    pub versions: BTreeMap<AssetId, u64>,
    /// Asset components that could not be accepted at this cut because their
    /// evidence version changed while the read was in flight.  They are
    /// unavailable for capacity until a later cut covers them again; unrelated
    /// assets in the same view remain usable.
    pub stale: BTreeSet<AssetId>,
}

/// Only an accepted venue read can carry a shortage across observations.
/// Retained across transient read failures for this Watch's lifetime.
#[derive(Clone, Debug, Default)]
pub(crate) struct ObservedShortages(BTreeMap<AssetId, Cash>);

impl ObservedShortages {
    pub(crate) fn observe(
        &mut self,
        stamp: ResourceStamp,
        snapshot: &Snapshot,
        inputs: &ResourceInputs,
        now: i64,
        generation: u64,
    ) -> Result<ResourceView> {
        if !stamp.fresh(generation, now) {
            return Err(unavailable());
        }
        let mut view = ResourceView::from_observation(
            stamp,
            snapshot,
            inputs.owner_free.clone(),
            &inputs.owned_claims,
            &inputs.baseline,
            &inputs.current,
            &self.0,
        )?;
        view.external = inputs.external.clone();
        if view.conflict.is_none() {
            self.0.clone_from(&view.shortages);
        }
        Ok(view)
    }
}

impl ResourceView {
    pub(crate) fn project_local(
        stamp: ResourceStamp,
        snapshot: &Snapshot,
        inputs: ResourceInputs,
        baseline: &BTreeMap<LogicalOrderId, Cash>,
        observed_shortages: &BTreeMap<AssetId, Cash>,
        previous: Option<&Self>,
    ) -> Result<Self> {
        // Never let another local event release a provisional block. A new
        // coherent venue observation is required to retire it.
        let prior = previous
            .filter(|v| v.stamp == stamp && v.conflict.is_none())
            .map(|v| &v.shortages)
            .unwrap_or(observed_shortages);
        let mut view = Self::from_observation(
            stamp,
            snapshot,
            inputs.owner_free,
            &inputs.owned_claims,
            baseline,
            &inputs.current,
            prior,
        )?;
        // The original cut owns the external holds. A local reservation,
        // cancellation or fill cannot refresh, release or reclassify them.
        match previous.filter(|v| v.stamp == stamp) {
            Some(value) => {
                view.external = value.external.clone();
                view.booked.clone_from(&value.booked);
                view.incoming.clone_from(&value.incoming);
                view.gap_index.clone_from(&value.gap_index);
                // An unexplained difference cannot become eligible again
                // through a later fill on this same observation.
                view.gap_index.retain(|asset, _| value.covered_difference(asset));
                for asset in view.shortages.keys() {
                    if !value.shortages.contains_key(asset) {
                        view.gap_index.insert(asset.clone(), view.shortages.len());
                    }
                }
                if !view.gap_index.is_empty() {
                    for (id, hold) in &mut view.orders {
                        if let Some(old) = value.orders.get(id).filter(|old|
                            old.owner == hold.owner && old.asset == hold.asset
                                && old.worst_unreflected == hold.worst_unreflected && old.reflected == hold.reflected)
                        {
                            hold.prior_gaps = old.prior_gaps;
                        }
                    }
                }
                view.versions = value.versions.clone();
                view.stale = value.stale.clone();
            }
            None if snapshot.pm_orders_observed => return Err(unavailable()),
            None => {}
        }
        Ok(view)
    }

    // A booked inflow is newer than the observation, not evidence that
    // previously held assets vanished. Use the exact posted quantity, gross
    // and fee. The old observation still caps all outgoing commitments.
    pub(crate) fn posted_since_cut(&mut self, core: &EconomicCore,
        events: &[myrmeon_core::event::DomainEvent], observed_shortages: &BTreeMap<AssetId, Cash>) -> Result<()> {
        use myrmeon_core::event::DomainEventType::FillApplied;
        let cut = self.stamp.end_sequence;
        for event in events.iter().filter(|e| e.event_type == FillApplied && e.sequence > cut) {
            let order = event.order_ref.and_then(|id| core.order(&id)).ok_or_else(unavailable)?;
            let fill = order.has_fill(event.payload.str_field("native_trade_id")?).ok_or_else(unavailable)?;
            let base = core.instrument_base(&order.instrument).ok_or_else(unavailable)?;
            let quote = &core.config().quote;
            let Some(gross) = fill.gross_quote else { continue; };
            let (units, cash) = match order.side {
                Side::Buy => (fill.qty, gross.checked_neg()?),
                Side::Sell => (fill.qty.checked_neg()?, gross),
            };
            for (asset, mut delta) in [(base, units), (quote, cash)] {
                if &fill.fee_asset == asset { delta = delta.checked_sub(fill.fee)?; }
                self.post_delta(asset, delta, observed_shortages)?;
            }
        }
        Ok(())
    }

    fn post_delta(&mut self, asset: &AssetId, delta: Cash,
        observed_shortages: &BTreeMap<AssetId, Cash>) -> Result<()> {
        let net = self.booked.entry(asset.clone()).or_default();
        *net = net.checked_add(delta)?;
        if (net.is_positive() || self.incoming.contains(asset)) && !observed_shortages.contains_key(asset) {
            self.incoming.insert(asset.clone());
        } else {
            self.incoming.remove(asset);
        }
        Ok(())
    }

    // An authenticated balance renewal may incorporate settlements already
    // counted locally. Never absorb an unexplained movement, lock or rebind.
    pub(crate) fn continuous_asset(&self, next: &Self, asset: &AssetId) -> bool {
        let (Some(old), Some(new)) = (self.assets.get(asset), next.assets.get(asset)) else { return false; };
        if old == new { return true; }
        let Some(delta) = self.booked.get(asset) else { return false; };
        self.cut.as_ref().zip(next.cut.as_ref()).is_some_and(|(a, b)|
            a.wallet == b.wallet && a.chain_id == b.chain_id && a.block_number < b.block_number
                && a.claims.get(asset.as_str()) == b.claims.get(asset.as_str()))
            && next.stamp.observed_ns > self.stamp.observed_ns
            && old.locked == new.locked && old.total.checked_add(*delta).ok() == Some(new.total)
            && old.available.checked_add(*delta).ok() == Some(new.available)
    }

    pub(crate) fn inventory_liabilities_known(&self, asset: &AssetId) -> bool {
        self.unreflected(asset, None).is_some()
    }

    /// Sparse per-asset observations for display after a successful ceiling check.
    /// Preserve absent entries instead of inferring a fee from the principal.
    pub(crate) fn external_reserves(&self, asset: &AssetId) -> (Option<Cash>, Option<Cash>) {
        (self.external.holds.get(asset).copied(), self.external.fee_bounds.get(asset).copied())
    }

    /// External orders are not local reservations. Keep their full debit
    /// and maker fee bound outside transfers out of the personal book.
    pub(crate) fn desk_draw_limit(&self, owner: &StrategyId, asset: &AssetId, free: Cash) -> Option<Cash> {
        let room = free.checked_sub(self.external.required(asset)?).ok()?.max(Cash::ZERO);
        Some(room.min(self.ceiling_for_new(owner, asset)?))
    }

    // A provisional difference caused by a local credit is not a debit.
    // Keep only reservations that predate it, with no new spending capacity.
    // The debit must still fit the original available balance including
    // every local and external obligation, even if the credit is larger.
    fn covered_difference(&self, asset: &AssetId) -> bool {
        self.incoming.contains(asset) && self.booked.get(asset).zip(self.current_difference.get(asset))
            .is_some_and(|(net, difference)| net >= difference)
    }

    fn reserved_gap_covered(&self, hold: &ResourceOrder, asset: &AssetId) -> bool {
        self.covered_difference(asset)
            && self.gap_index.get(asset).is_some_and(|index| hold.prior_gaps < *index)
            && self.assets.get(asset).zip(self.unreflected(asset, None))
                .is_some_and(|(old, required)| old.available >= required)
    }

    fn reserved_dependencies_block(&self, assets: &[AssetId], order: &ApprovedOrderRef, now: i64) -> bool {
        let Some(hold) = self.orders.get(&order.logical_order_id) else { return true; };
        assets.iter().any(|asset| {
            let reason = self.dependency_reason(std::slice::from_ref(asset), order.auth_generation, now);
            reason.is_some() && !(reason == Some("ACCOUNT_RESOURCE_SHORTAGE")
                && self.reserved_gap_covered(hold, asset))
        })
    }

    /// Readiness of every asset a single action depends on (the outcome token
    /// a sell needs, or the target token and shared quote a buy needs).  This
    /// is deliberately separate from account-level sync success: a stale or
    /// missing target asset makes only the dependent action not ready.
    pub(crate) fn dependency_reason(
        &self,
        assets: &[AssetId],
        generation: u64,
        now: i64,
    ) -> Option<&'static str> {
        if self.conflict.is_some() {
            return Some("ACCOUNT_RESOURCE_CONFLICT");
        }
        if !self.stamp.fresh(generation, now) {
            return Some("ACCOUNT_RESOURCE_STALE");
        }
        if assets.is_empty() {
            return Some("ACCOUNT_RESOURCE_UNOBSERVED");
        }
        for asset in assets {
            if self.stale.contains(asset) {
                return Some("ACCOUNT_RESOURCE_STALE");
            }
            if !self.assets.contains_key(asset) {
                return Some("ACCOUNT_RESOURCE_UNOBSERVED");
            }
            if self
                .shortages
                .get(asset)
                .is_some_and(|value| value.is_positive())
            {
                return Some("ACCOUNT_RESOURCE_SHORTAGE");
            }
        }
        None
    }

    fn unreflected(&self, asset: &AssetId, exclude: Option<&LogicalOrderId>) -> Option<Cash> {
        // No scan in preview/admission or at the final Gateway check.
        if self.stale.contains(asset) {
            return None;
        }
        let mut local = self.local_debits.get(asset).copied().unwrap_or(Some(Cash::ZERO))?;
        if let Some(id) = exclude {
            let own = self.orders.get(id)?;
            if &own.asset != asset || own.worst_unreflected.is_negative() {
                return None;
            }
            local = local.checked_sub(own.worst_unreflected).ok()?;
            if local.is_negative() {
                return None;
            }
        }
        self.external.required(asset)?.checked_add(local).ok()
    }

    /// Capacity for a new request from `owner` before Core atomically reserves
    /// it.  `owner_free` is the Core's remaining free bucket at the same
    /// projection; it is intentionally absent for a Gateway post-reservation
    /// check (that uses `order_allows`, which excludes the order itself).
    pub(crate) fn ceiling_for_new(&self, owner: &StrategyId, asset: &AssetId) -> Option<Cash> {
        if self.conflict.is_some()
            || self.stale.contains(asset)
            || self.shortages.get(asset).is_some_and(|v| v.is_positive())
        {
            return None;
        }
        let venue = self.assets.get(asset)?;
        let owner_free = *self.owner_free.get(owner)?.get(asset).unwrap_or(&Cash::ZERO);
        let other = self.unreflected(asset, None)?;
        let venue_cap = venue.available.checked_sub(other).ok()?.max(Cash::ZERO);
        Some(owner_free.min(venue_cap))
    }

    pub(crate) fn allows_new(
        &self,
        owner: &StrategyId,
        asset: &AssetId,
        worst: Cash,
        now: i64,
        generation: u64,
    ) -> bool {
        !worst.is_negative()
            && self.stamp.fresh(generation, now)
            && self
                .ceiling_for_new(owner, asset)
                .is_some_and(|ceiling| worst <= ceiling)
    }

    /// Final Gateway check by reservation/logical-order identity.  This order's
    /// own unreflected responsibility is excluded; every other request's is
    /// still deducted.  The owner's book free is not compared here because Core
    /// has already moved this order's reservation out of free.
    pub(crate) fn order_allows(
        &self,
        id: &LogicalOrderId,
        now: i64,
        generation: u64,
    ) -> bool {
        if self.conflict.is_some() || !self.stamp.fresh(generation, now) {
            return false;
        }
        let Some(order) = self.orders.get(id) else {
            return false;
        };
        if self.stale.contains(&order.asset) {
            return false;
        }
        if order.worst_unreflected.is_negative()
            || self.shortages.get(&order.asset).is_some_and(|v| v.is_positive())
                && !self.reserved_gap_covered(order, &order.asset)
        {
            return false;
        }
        let Some(venue) = self.assets.get(&order.asset) else {
            return false;
        };
        let Some(other) = self.unreflected(&order.asset, Some(id)) else {
            return false;
        };
        let room = venue
            .available
            .checked_sub(other)
            .unwrap_or(Cash::ZERO)
            .max(Cash::ZERO);
        order.worst_unreflected <= room
    }

    /// Turn Core's current exposures into the reflected/unreflected split
    /// against the obligation values captured at the observation cut.  A
    /// decrease is deliberately not a credit: older observations may be
    /// conservative but can never let a fresh request spend released capacity
    /// before a new observation attests it.  A new or increased exposure is
    /// always deducted.
    fn classify_orders(
        baseline: &BTreeMap<LogicalOrderId, Cash>,
        current: &BTreeMap<LogicalOrderId, ResourceExposure>,
        local_debits: &mut BTreeMap<AssetId, Option<Cash>>,
        prior_gaps: usize,
    ) -> BTreeMap<LogicalOrderId, ResourceOrder> {
        let mut orders = BTreeMap::new();
        for (id, exposure) in current {
            let (reflected, worst) = match baseline.get(id) {
                Some(prior) if *prior >= exposure.worst => (true, Cash::ZERO),
                Some(prior) => (
                    true,
                    exposure
                        .worst
                        .checked_sub(*prior)
                        .unwrap_or_default()
                        .max(Cash::ZERO),
                ),
                None => (false, exposure.worst.max(Cash::ZERO)),
            };
            if !worst.is_zero() {
                let cell = local_debits.entry(exposure.asset.clone()).or_insert(Some(Cash::ZERO));
                *cell = (*cell).and_then(|x| x.checked_add(worst).ok());
            }
            orders.insert(
                *id,
                ResourceOrder {
                    owner: exposure.owner.clone(),
                    asset: exposure.asset.clone(),
                    worst_unreflected: worst,
                    reflected,
                    prior_gaps,
                },
            );
        }
        orders
    }

    pub(crate) fn summary(&self) -> Json {
        let amount = |value: Cash| Json::str(value.to_canonical());
        let assets = Json::Object(
            self.assets
                .iter()
                .map(|(asset, value)| {
                    (
                        asset.as_str().to_owned(),
                        Json::object()
                            .set("total", amount(value.total))
                            .set("available", amount(value.available))
                            .set("locked", amount(value.locked)),
                    )
                })
                .collect(),
        );
        let owners = |input: &BTreeMap<StrategyId, BTreeMap<AssetId, Cash>>| {
            Json::Object(
                input
                    .iter()
                    .map(|(owner, rows)| {
                        (
                            owner.as_str().to_owned(),
                            Json::Object(
                                rows.iter()
                                    .map(|(asset, value)| (asset.as_str().to_owned(), amount(*value)))
                                    .collect(),
                            ),
                        )
                    })
                    .collect(),
            )
        };
        let ceilings = Json::Object(
            self.owner_free
                .iter()
                .map(|(owner, rows)| {
                    (
                        owner.as_str().to_owned(),
                        Json::Object(
                            rows.keys()
                                .map(|asset| {
                                    (
                                        asset.as_str().to_owned(),
                                        self.ceiling_for_new(owner, asset)
                                            .map(amount)
                                            .unwrap_or(Json::Null),
                                    )
                                })
                                .collect(),
                        ),
                    )
                })
                .collect(),
        );
        let unreflected = Json::array(
            self.orders
                .iter()
                .filter(|(_, order)| order.worst_unreflected.is_positive())
                .map(|(id, order)| {
                    Json::object()
                        .set("order_id", Json::str(id.hex()))
                        .set("owner", Json::str(order.owner.as_str()))
                        .set("asset", Json::str(order.asset.as_str()))
                        .set("worst", amount(order.worst_unreflected))
                        .set("reflected", Json::Bool(order.reflected))
                })
                .collect(),
        );
        Json::object()
            .set("epoch", Json::int(self.stamp.epoch as i64))
            .set("generation", Json::int(self.stamp.generation as i64))
            .set("start_sequence", Json::int(self.stamp.start_sequence as i64))
            .set("end_sequence", Json::int(self.stamp.end_sequence as i64))
            .set("observed_ns", Json::int(self.stamp.observed_ns))
            .set("observed_wall_ns", Json::int(self.stamp.observed_wall_ns))
            .set("valid_until_ns", Json::int(self.stamp.valid_until_ns))
            .set(
                "conflict",
                self.conflict.clone().map(Json::str).unwrap_or(Json::Null),
            )
            .set(
                "stale_assets",
                Json::array(self.stale.iter().map(|asset| Json::str(asset.as_str())).collect()),
            )
            .set(
                "asset_versions",
                Json::Object(
                    self.versions
                        .iter()
                        .map(|(asset, version)| {
                            (asset.as_str().to_owned(), Json::int(*version as i64))
                        })
                        .collect(),
                ),
            )
            .set("assets", assets)
            .set("external_count", Json::int(self.external.external_orders.len() as i64))
            .set("external_owner", if self.external.external_orders.is_empty() {
                Json::Null
            } else {
                Json::str("EXTERNAL")
            })
            .set("external_holds", Json::Object(self.external.holds.iter()
                .map(|(a, v)| (a.as_str().to_owned(), amount(*v))).collect()))
            .set("external_fee_bounds", Json::Object(self.external.fee_bounds.iter()
                .map(|(a, v)| (a.as_str().to_owned(), amount(*v))).collect()))
            .set("unavailable_assets", Json::array(self.external.unavailable.iter()
                .map(|a| Json::str(a.as_str())).collect()))
            .set("owner_free", owners(&self.owner_free))
            .set("ceilings", ceilings)
            .set("unreflected", unreflected)
            .set(
                "shortages",
                Json::Object(
                    self.shortages
                        .iter()
                        .filter(|(_, value)| value.is_positive())
                        .map(|(asset, value)| (asset.as_str().to_owned(), amount(*value)))
                        .collect(),
                ),
            )
    }

    /// Build the transient view from a current observation.  Only balances
    /// with an adapter-attested `available` value participate; missing fields
    /// stay unknown.  A prior shortage is carried forward, not erased by a
    /// larger later venue total.  Clearing one requires an explicit future
    /// reconciliation path.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_observation(
        stamp: ResourceStamp,
        snapshot: &Snapshot,
        owner_free: BTreeMap<StrategyId, BTreeMap<AssetId, Cash>>,
        owned_claims: &BTreeMap<AssetId, Cash>,
        baseline: &BTreeMap<LogicalOrderId, Cash>,
        current: &BTreeMap<LogicalOrderId, ResourceExposure>,
        prior_shortages: &BTreeMap<AssetId, Cash>,
    ) -> Result<Self> {
        let mut assets = BTreeMap::new();
        // An omitted asset is not evidence that its shortage was resolved.
        let mut shortages = prior_shortages.clone();
        let mut current_difference = BTreeMap::new();
        // Every unusable fact is named with its asset so two different
        // conflicts that share a reason code cannot collapse into one value
        // that later confirms itself.
        let mut conflict_facts: Vec<String> = Vec::new();
        for (name, available) in &snapshot.available {
            let asset = AssetId::new(name)?;
            let total = snapshot.balances.get(name).copied().ok_or_else(unavailable)?;
            let locked = snapshot.locked.get(name).copied().ok_or_else(unavailable)?;
            if available.is_negative()
                || locked.is_negative()
                || total != available.checked_add(locked)?
            {
                conflict_facts.push(format!("RESOURCE_BALANCE_SEMANTICS:{name}"));
                continue;
            }
            assets.insert(
                asset.clone(),
                ResourceAsset {
                    total,
                    available: *available,
                    locked,
                },
            );
            let owned = owned_claims.get(&asset).copied().unwrap_or(Cash::ZERO);
            let excess = owned.checked_sub(total).unwrap_or(Cash::ZERO).max(Cash::ZERO);
            let carried = prior_shortages
                .get(&asset)
                .copied()
                .unwrap_or(Cash::ZERO)
                .max(Cash::ZERO)
                .max(excess);
            if carried.is_positive() {
                current_difference.insert(asset.clone(), owned.checked_sub(total)?);
                shortages.insert(asset, carried);
            }
        }
        for (asset, owned) in owned_claims {
            if owned.is_positive() && !assets.contains_key(asset) {
                conflict_facts.push(format!("RESOURCE_ASSET_UNOBSERVED:{}", asset.as_str()));
            }
        }
        let conflict = (!conflict_facts.is_empty()).then(|| {
            conflict_facts.sort();
            conflict_facts.dedup();
            conflict_facts.join(";")
        });
        let mut local_debits = BTreeMap::new();
        let orders = Self::classify_orders(baseline, current, &mut local_debits, shortages.len());
        Ok(Self {
            external: Default::default(),
            stamp,
            assets,
            cut: snapshot.pm_cut.clone().map(Arc::new),
            booked: BTreeMap::new(),
            incoming: BTreeSet::new(),
            gap_index: BTreeMap::new(),
            current_difference,
            owner_free,
            orders,
            local_debits,
            shortages,
            conflict,
            versions: BTreeMap::new(),
            stale: BTreeSet::new(),
        })
    }
}

/// Read-only projection from the existing single-writer Core.  Nothing here
/// posts to the ledger or changes an order/PnL/cost basis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResourceInputs {
    pub(crate) external: std::sync::Arc<pm_external::Projection>,
    pub owner_free: BTreeMap<StrategyId, BTreeMap<AssetId, Cash>>,
    pub owned_claims: BTreeMap<AssetId, Cash>,
    pub current: BTreeMap<LogicalOrderId, ResourceExposure>,
    pub(crate) unconfirmed_clients: BTreeSet<String>,
    /// Obligations the observation actually attests, keyed to their worst
    /// committed amount at that cut.  Absence means unreflected, never zero.
        pub baseline: BTreeMap<LogicalOrderId, Cash>,
        /// Booked fill cost covered by this balance cut's finalized receipts,
        /// with the exact proof that establishes coverage.  Committed only by
        /// the single writer after the whole observation validates.
        pub(crate) newly_reflected: BTreeMap<LogicalOrderId, ReflectedFills>,
        /// Earlier proofs that remain valid against this cut (same account,
        /// chain, generation, epoch and identical cut block/hash).
        /// They keep an omitted wallet row from losing proven credit.
        pub(crate) retained_reflected: BTreeMap<LogicalOrderId, ReflectedFills>,
}

// A versioned PAPER fee belongs to the closing execution. The original
// fill keeps its zero fee and the terminal OMS row no longer owns the hold.
fn separate_paper_fee(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
) -> (Cash, Cash) {
    let descriptor = &core.config().descriptor;
    if descriptor.mode == myrmeon_core::ids::Mode::Paper
        && order.product == Product::Spot
        && order.side == Side::Buy
    {
        if let Some(fill) = order.fills.last().filter(|f| f.fee.is_zero()) {
            let key = myrmeon_core::ids::NativeFillKey {
                venue: order.venue.clone(),
                account: descriptor.account.clone(),
                instrument: order.instrument.clone(),
                native_trade_id: fill.native_trade_id.clone(),
            };
            return core.separate_quote_fee(order.id, key.digest());
        }
    }
    (Cash::ZERO, Cash::ZERO)
}

fn order_worst(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
) -> std::result::Result<Option<(AssetId, Cash)>, String> {
    if order.product == Product::Perpetual {
        return Err("PERPETUAL_RESOURCE_UNSUPPORTED".into());
    }
    let cfg = core.config();
    let mut worst = if order.side == Side::Buy {
        let (hold, paid) = separate_paper_fee(core, order);
        order.reserved_cash.checked_add(hold)
            .and_then(|amount| amount.checked_add(paid))
            .map_err(|error| error.to_string())?
    } else {
        order.reserved_qty
    };
    let asset = if order.side == Side::Buy {
        cfg.quote.clone()
    } else {
        core.instrument_base(&order.instrument)
            .cloned()
            .ok_or_else(|| "RESOURCE_INSTRUMENT_ASSET_UNKNOWN".to_string())?
    };
    if !order.reserved_fee.is_zero() {
        // A third-asset fee reserves a different resource.  Treating it as the
        // cash/base worst would understate that bucket; fail closed until a
        // dedicated projection exists.
        return Err("THIRD_ASSET_FEE_RESOURCE_UNSUPPORTED".into());
    }
    for fill in &order.fills {
        if order.side == Side::Buy {
            let principal = match fill.gross_quote {
                Some(value) => value,
                None => fill
                    .price
                    .mul_qty_ceil(
                        myrmeon_core::ledger::cash_to_qty(fill.qty)
                            .map_err(|error| error.to_string())?,
                    )
                    .map_err(|error| error.to_string())?,
            };
            worst = worst
                .checked_add(principal)
                .map_err(|error| error.to_string())?;
            if fill.fee_asset == cfg.quote {
                worst = worst
                    .checked_add(fill.fee)
                    .map_err(|error| error.to_string())?;
            }
        } else {
            worst = worst
                .checked_add(fill.qty)
                .map_err(|error| error.to_string())?;
            if fill.fee_asset == asset {
                worst = worst
                    .checked_add(fill.fee)
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    if worst.is_negative() {
        return Err("RESOURCE_NEGATIVE_EXPOSURE".into());
    }
    Ok((!worst.is_zero()).then_some((asset, worst)))
}

/// Project only current Core facts.  This is safe to call after a local
/// reservation because a new order is *supposed* to be absent from the old
/// venue observation.  `baseline` is deliberately empty here; the snapshot-cut
/// caller alone decides which obligations were reflected at that cut.
pub(crate) mod archive;
use archive::Selection;
pub(crate) fn resource_current(
    subset: Option<&Selection>,
    core: &EconomicCore,
) -> std::result::Result<ResourceInputs, String> {
    if core.config().descriptor.product == Product::Perpetual {
        return Err("PERPETUAL_RESOURCE_UNSUPPORTED".into());
    }
    let mut inputs = ResourceInputs::default();
    for (owner, book) in core.ledger().strategies() {
        let mut free = BTreeMap::new();
        for (asset, balance) in book.assets.assets() {
            let amount = balance.free;
            if amount.is_negative() {
                return Err("RESOURCE_NEGATIVE_FREE".into());
            }
            free.insert(asset.clone(), amount);
            let total = balance.total().map_err(|error| error.to_string())?;
            if total.is_positive() {
                let claim = inputs.owned_claims.entry(asset.clone()).or_default();
                *claim = claim
                    .checked_add(total)
                    .map_err(|error| error.to_string())?;
            }
        }
        // Physical claims above are counted exactly once. A pooled ceiling is
        // a per-request limit only and must never be summed across owners.
        free.insert(core.config().quote.clone(),
            core.spendable_cash(owner).map_err(|err| err.to_string())?);
        inputs.owner_free.insert(owner.clone(), free);
    }
    for (id, order) in archive::rows(core, subset) {
        let Some((asset, worst)) = order_worst(core, order)? else {
            continue;
        };
        inputs.current.insert(
            *id,
            ResourceExposure {
                owner: order.strategy.clone(),
                asset: asset.clone(),
                worst,
            },
        );
    }
    // A validated external-attribution disposition reduces the attributed
    // claim for capacity purposes only.  It never writes a fill, PnL or a
    // ledger entry: the durable RESOLVED record itself is the auditable claim
    // offset.  Applying it here keeps the observation comparison and the
    // current-resource projection on the same adjusted ownership.
    let offsets = inventory_external_offsets(core)?;
    for (asset, offset) in offsets {
        let Some(claim) = inputs.owned_claims.get_mut(&asset) else {
            return Err("RESOURCE_ATTRIBUTION_WITHOUT_CLAIM".into());
        };
        *claim = claim
            .checked_sub(offset)
            .map_err(|error| error.to_string())?;
        if claim.is_negative() {
            return Err("RESOURCE_ATTRIBUTION_EXCEEDS_CLAIM".into());
        }
    }
    Ok(inputs)
}

// PM's current balance observer does not attest per-order locks. A visible
// ID proves identity only. Already settled debits can be in the baseline,
// but the live reservation must still be deducted from gross balance.
fn pm_reflected_debit(worst: Cash, reserved: Cash) -> std::result::Result<Cash, String> {
    if reserved.is_negative() || reserved > worst {
        return Err("RESOURCE_RESERVATION_UNPROVEN".into());
    }
    worst.checked_sub(reserved).map_err(|e| e.to_string())
}

/// Validate one proposed fill coverage against the exact order, fill and
/// balance cut.  The adapter attests the receipt was finalized and canonical;
/// here it is bound to the booked fill identity and economics, so a receipt
/// for another order, side, quantity, price, fee or token can never justify a
/// deduction.
pub(crate) fn coverage_matches(
    cut: &BalanceCut,
    coverage: &FillCoverage,
    order: &myrmeon_core::oms::OrderEntry,
    fill: &myrmeon_core::oms::FillRecord,
) -> bool {
    let Some(claim) = cut.claims.get(order.instrument.as_str()) else {
        return false;
    };
    let Some(venue_id) = order.venue_order_id.as_deref() else {
        return false;
    };
    if cut.wallet.is_empty() || cut.chain_id == 0 || cut.block_number == 0 {
        return false;
    }
    if cut.block_hash.len() != 66 || !cut.block_hash.starts_with("0x") {
        return false;
    }
    if claim.is_empty() || venue_id.is_empty() || !fill.qty.is_positive()
        || (!fill.venue_order_id.is_empty() && !fill.venue_order_id.eq_ignore_ascii_case(venue_id))
        || coverage.native_trade_id != fill.native_trade_id
    {
        return false;
    }
    if coverage.asset_id != *claim || coverage.side != order.side {
        return false;
    }
    if coverage.shares != fill.qty {
        return false;
    }
    if !coverage.order_hash.eq_ignore_ascii_case(venue_id) {
        return false;
    }
    if !coverage.wallet.eq_ignore_ascii_case(&cut.wallet) {
        return false;
    }
    if coverage.chain_id != cut.chain_id || coverage.block_number == 0 {
        return false;
    }
    if coverage.block_number > cut.block_number {
        return false;
    }
    if coverage.block_hash.len() != 66 || !coverage.block_hash.starts_with("0x") {
        return false;
    }
    if fill.claim_position.is_some_and(|position| {
        position.validate(&fill.native_trade_id).is_err()
            || position.height != coverage.block_number || position.log_index != coverage.log_index
            || !coverage.block_hash[2..].eq_ignore_ascii_case(&position.block_hash.hex())
    }) {
        return false;
    }
    if coverage.block_number == cut.block_number
        && !coverage.block_hash.eq_ignore_ascii_case(&cut.block_hash)
    {
        return false;
    }
    let gross = match fill.gross_quote {
        Some(value) => value,
        None => match myrmeon_core::ledger::cash_to_qty(fill.qty)
            .ok()
            .and_then(|qty| fill.price.mul_qty_ceil(qty).ok())
        {
            Some(value) => value,
            None => return false,
        },
    };
    if coverage.gross_quote != gross || coverage.fee != fill.fee {
        return false;
    }
    if !coverage.fee_asset.eq_ignore_ascii_case(fill.fee_asset.as_str()) {
        return false;
    }
    // A native trade id is chain:tx:log.  The receipt identity must reproduce
    // that exact transaction and log position.
    let parts: Vec<&str> = fill.native_trade_id.split(':').collect();
    if parts.len() != 3 {
        return false;
    }
    if parts[0].parse::<u64>().ok() != Some(cut.chain_id) {
        return false;
    }
    if !coverage.tx_hash.eq_ignore_ascii_case(parts[1]) {
        return false;
    }
    if coverage.log_index.to_string() != parts[2] {
        return false;
    }
    true
}

/// One booked fill's debit in the order's resource asset.  This mirrors the
/// existing `order_worst` accounting: only principal and the same-asset fee
/// are booked obligations, so a credit can never exceed booked cost.
fn fill_asset_debit(
    quote: &AssetId,
    base: Option<&AssetId>,
    order: &myrmeon_core::oms::OrderEntry,
    fill: &myrmeon_core::oms::FillRecord,
) -> Option<(AssetId, Cash)> {
    if order.product == Product::Perpetual {
        return None;
    }
    match order.side {
        Side::Buy => {
            let principal = match fill.gross_quote {
                Some(value) => value,
                None => fill
                    .price
                    .mul_qty_ceil(myrmeon_core::ledger::cash_to_qty(fill.qty).ok()?)
                    .ok()?,
            };
            let fee = if &fill.fee_asset == quote {
                fill.fee
            } else {
                Cash::ZERO
            };
            Some((quote.clone(), principal.checked_add(fee).ok()?))
        }
        Side::Sell => {
            let base = base?.clone();
            let fee = if fill.fee_asset == base {
                fill.fee
            } else {
                Cash::ZERO
            };
            Some((base, fill.qty.checked_add(fee).ok()?))
        }
    }
}

/// Booked fill debit per native fill that this balance cut's finalized receipt
/// evidence covers.  Absent/mismatched coverage proves nothing and is skipped.
fn covered_fills_now(
    quote: &AssetId,
    base: Option<&AssetId>,
    snapshot: &Snapshot,
    order: &myrmeon_core::oms::OrderEntry,
    exposure: &ResourceExposure,
    booked: Cash,
) -> std::result::Result<BTreeMap<String, Cash>, String> {
    let Some(cut) = snapshot.pm_cut.as_ref() else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    let mut total = Cash::ZERO;
    for fill in &order.fills {
        let Some((asset, cost)) = fill_asset_debit(quote, base, order, fill) else {
            continue;
        };
        if asset != exposure.asset || !cost.is_positive() {
            continue;
        }
        let Some(coverage) = snapshot.pm_fill_coverage.get(&fill.native_trade_id) else {
            continue;
        };
        if !coverage_matches(cut, coverage, order, fill) {
            continue;
        }
        if out.insert(fill.native_trade_id.clone(), cost).is_some() {
            return Err("RESOURCE_FILL_IDENTITY_DUPLICATE".into());
        }
        total = total.checked_add(cost).map_err(|error| error.to_string())?;
    }
    if total > booked {
        return Err("RESOURCE_REFLECTED_EXCEEDS_BOOKED".into());
    }
    Ok(out)
}

/// Carry a previous reflection proof only while it is still valid for this
/// account, chain, generation, epoch and block. Later blocks require new
/// witnesses because this adapter does not provide an ancestry proof.
fn prior_credit(
    quote: &AssetId,
    base: Option<&AssetId>,
    snapshot: &Snapshot,
    stamp: &ResourceStamp,
    order: &myrmeon_core::oms::OrderEntry,
    exposure: &ResourceExposure,
    booked: Cash,
    prior: &ReflectedFills,
) -> Option<(Cash, BTreeMap<String, Cash>)> {
    let cut = snapshot.pm_cut.as_ref()?;
    let proof = &prior.proof;
    if proof.epoch != stamp.epoch || proof.generation != stamp.generation {
        return None;
    }
    if proof.wallet.is_empty() || !proof.wallet.eq_ignore_ascii_case(&cut.wallet) {
        return None;
    }
    if proof.chain_id == 0 || proof.chain_id != cut.chain_id {
        return None;
    }
    if proof.block_number == 0 || proof.block_number != cut.block_number
        || !proof.block_hash.eq_ignore_ascii_case(&cut.block_hash)
        || prior.instrument != order.instrument.as_str()
        || prior.price != order.price || prior.qty != order.qty
        || prior.resource != exposure.asset
    {
        return None;
    }
    let mut total = Cash::ZERO;
    let mut fills = BTreeMap::new();
    for fill in &order.fills {
        let Some((asset, cost)) = fill_asset_debit(quote, base, order, fill) else {
            continue;
        };
        if asset != exposure.asset {
            continue;
        }
        let Some(proven) = prior.fills.get(&fill.native_trade_id).copied() else {
            continue;
        };
        let evidence = prior.receipts.get(&fill.native_trade_id)?;
        if cost != proven || !coverage_matches(cut, evidence, order, fill)
            || snapshot.pm_fill_coverage.get(&fill.native_trade_id).is_some_and(|now| now != evidence)
        {
            return None;
        }
        let credit = proven;
        if !credit.is_positive() {
            continue;
        }
        if fills.insert(fill.native_trade_id.clone(), credit).is_some() {
            return None;
        }
        total = total.checked_add(credit).ok()?;
    }
    (total <= booked && fills.len() == prior.fills.len()).then_some((total, fills))
}

fn cut_proof(stamp: &ResourceStamp, cut: &BalanceCut) -> ReflectedProof {
    ReflectedProof {
        wallet: cut.wallet.clone(),
        chain_id: cut.chain_id,
        block_number: cut.block_number,
        block_hash: cut.block_hash.clone(),
        generation: stamp.generation,
        epoch: stamp.epoch,
    }
}

struct Reflection {
    baseline: Option<Cash>,
    newly: Option<ReflectedFills>,
    retained: Option<ReflectedFills>,
}

/// Decide how much booked fill cost a balance cut proves reflected.  Returns
/// `baseline` credit, an optional new proof to commit after validation, and an
/// optional prior proof retained unchanged for an omitted/non-resting row.
fn reflect_booked_fills(
    quote: &AssetId,
    base: Option<&AssetId>,
    snapshot: &Snapshot,
    stamp: &ResourceStamp,
    order: &myrmeon_core::oms::OrderEntry,
    exposure: &ResourceExposure,
    booked: Cash,
    prior_reflected: Option<&ReflectedFills>,
) -> std::result::Result<Reflection, String> {
    let covered_now = covered_fills_now(quote, base, snapshot, order, exposure, booked)?;
    let prior = prior_reflected.and_then(|prior| {
        prior_credit(quote, base, snapshot, stamp, order, exposure, booked, prior)
    });
    if !covered_now.is_empty() {
        let mut merged = prior
            .as_ref()
            .map(|(_, fills)| fills.clone())
            .unwrap_or_default();
        for (native, cost) in &covered_now {
            merged.insert(native.clone(), *cost);
        }
        let mut total = Cash::ZERO;
        for cost in merged.values() {
            total = total.checked_add(*cost).map_err(|error| error.to_string())?;
        }
        let credit = total.min(booked);
        let newly = if credit.is_positive() {
            snapshot
                .pm_cut
                .as_ref()
                .map(|cut| {
                    let receipts = merged.keys().filter_map(|id| {
                        snapshot.pm_fill_coverage.get(id)
                            .or_else(|| prior_reflected?.receipts.get(id))
                            .map(|receipt| (id.clone(), receipt.clone()))
                    }).collect();
                    ReflectedFills {
                        proof: cut_proof(stamp, cut), fills: merged, receipts,
                        instrument: order.instrument.as_str().to_owned(),
                        price: order.price, qty: order.qty, resource: exposure.asset.clone(),
                    }
                })
        } else {
            None
        };
        return Ok(Reflection {
            baseline: credit.is_positive().then_some(credit),
            newly,
            retained: None,
        });
    }
    if let Some((prior_total, _)) = prior {
        let credit = prior_total.min(booked);
        return Ok(Reflection {
            baseline: credit.is_positive().then_some(credit),
            newly: None,
            retained: credit
                .is_positive()
                .then(|| prior_reflected.cloned())
                .flatten(),
        });
    }
    Ok(Reflection { baseline: None, newly: None, retained: None })
}

/// Local fills, the authenticated wallet page and the detail/trade/receipt
/// check must describe the same order before assigning it to the local book.
fn own_row_matches(
    snapshot: &Snapshot,
    key: &(String, String),
    order: &myrmeon_core::oms::OrderEntry,
) -> bool {
    own_row_identity(snapshot, key, order) && snapshot.pm_consistent(key)
        && snapshot.pm_filled.get(key) == Some(&Some(order.filled_qty))
}

fn own_row_identity(
    snapshot: &Snapshot,
    key: &(String, String),
    order: &myrmeon_core::oms::OrderEntry,
) -> bool {
    let Some(terms) = snapshot.pm_terms.get(key) else { return false };
    snapshot.pm_orders_observed && snapshot.orders.contains(key)
        && snapshot.pm_row_active_valid(key)
        && key.0 == order.instrument.as_str()
        && Some(key.1.as_str()) == order.venue_order_id.as_deref()
        && terms.side == order.side && terms.size == order.qty && terms.price == order.price
}

/// A retained debit needs a bounded original obligation and no contradictory
/// current facts. Fill credits and inventory reconciliation require their own
/// stronger evidence. No historical read outcome is an authorization.
fn retained_debit(
    core: &EconomicCore,
    snapshot: &Snapshot,
    key: &(String, String),
    order: &myrmeon_core::oms::OrderEntry,
    exposure: &ResourceExposure,
) -> bool {
    if !snapshot.pm_full_hold.contains(key) || !snapshot.pm_orders_observed
        || key.0 != order.instrument.as_str() || Some(&key.1) != order.venue_order_id.as_ref()
        || snapshot.locked.get(exposure.asset.as_str()) != Some(&Cash::ZERO)
    {
        return false;
    }
    let terms = if snapshot.orders.contains(key) {
        if !own_row_identity(snapshot, key, order) || !snapshot.pm_cut_matches(key) {
            return false;
        }
        let Some(Some(filled)) = snapshot.pm_filled.get(key) else { return false; };
        if *filled < order.filled_qty || *filled >= order.qty
            || snapshot.pm_own_verified.get(key).is_some_and(|q|
                q.is_some_and(|v| v < *filled || v > order.qty))
        {
            return false;
        }
        snapshot.pm_terms.get(key)
    } else {
        snapshot.pm_pending.get(key)
    };
    let Some(terms) = terms else { return false; };
    snapshot.pm_cut_covers(key, terms)
        && terms.side == order.side && terms.size == order.qty && terms.price == order.price
        && order.native_order.as_ref().is_some_and(|native| terms.kind == native.order_type)
        && core.prediction_order_hold(&order.id).is_some_and(|h|
            h.asset == exposure.asset && h.amount.is_positive() && h.amount <= exposure.worst)
}

/// One pass per observation, limited to the assets that actually need inventory
/// evidence this round (`targets`). A terminal buy can explain missing shares
/// just as a terminal sell can explain missing quote. Do not let repeated reads
/// of a pre-settlement cut confirm either. Unrelated history is skipped.
pub(crate) fn pm_unclean_inventory_assets(
    subset: Option<&Selection>,
    core: &EconomicCore,
    snapshot: &Snapshot,
    targets: &BTreeSet<AssetId>,
) -> BTreeSet<AssetId> {
    let mut uncertain = BTreeSet::new();
    if targets.is_empty() {
        return uncertain;
    }
    let quote = &core.config().quote;
    for (_, order) in archive::rows(core, subset) {
        if order.product != Product::PredictionClaim {
            continue;
        }
        let base = core.instrument_base(&order.instrument).cloned()
            .or_else(|| AssetId::new(order.instrument.as_str()).ok());
        let touches = targets.contains(quote)
            || base.as_ref().is_some_and(|asset| targets.contains(asset))
            || order.fills.iter().any(|fill| {
                fill.fee.is_positive() && targets.contains(&fill.fee_asset)
            });
        if !touches {
            continue;
        }
        let key = order.venue_order_id.as_ref()
            .map(|id| (order.instrument.as_str().to_owned(), id.clone()));
        let identity_ok = if order.state.is_terminal() {
            (order.filled_qty.is_zero() && order.fills.is_empty() || order.terminal_fills_complete())
                && !key.as_ref().is_some_and(|k| snapshot.orders.contains(k))
        } else {
            key.as_ref().is_some_and(|k| own_row_matches(snapshot, k, order))
        };
        let mut ids = BTreeSet::new();
        let covered = order.fills.iter().try_fold(Cash::ZERO, |sum, fill| {
            let receipt = snapshot.pm_fill_coverage.get(&fill.native_trade_id)?;
            if !ids.insert(&fill.native_trade_id)
                || !coverage_matches(snapshot.pm_cut.as_ref()?, receipt, order, fill)
            {
                return None;
            }
            sum.checked_add(fill.qty).ok()
        });
        if !identity_ok || covered != Some(order.filled_qty) {
            uncertain.insert(quote.clone());
            if let Some(base) = base {
                uncertain.insert(base);
            }
            uncertain.extend(order.fills.iter().filter(|f| f.fee.is_positive())
                .map(|f| f.fee_asset.clone()));
        }
    }
    uncertain
}

/// Classify exact local identities independently of whether this read is
/// usable for a balance credit. A stale cut can withhold capacity but cannot
/// turn a known local order into a second, external economic obligation.
/// Called only for an exact instrument and venue ID on this funding domain.
fn register_pm_wallet_row(
    snapshot: &Snapshot,
    key: (String, String),
    side: Side,
    quote: &AssetId,
    base: Option<&AssetId>,
    accounted: &mut BTreeSet<(String, String)>,
    unavailable: &mut BTreeSet<AssetId>,
) -> std::result::Result<(), String> {
    let wrong_or_unknown_side = snapshot.pm_terms.get(&key).is_none_or(|terms| terms.side != side);
    if !accounted.insert(key) {
        return Err("RESOURCE_ORDER_IDENTITY_CONFLICT".into());
    }
    // Excluding this row from the external sum must not lose a debit on
    // the opposite side when wallet terms disagree with the local order.
    if wrong_or_unknown_side {
        let token = base.filter(|a| *a != quote)
            .ok_or_else(|| "RESOURCE_INSTRUMENT_ASSET_UNKNOWN".to_owned())?;
        unavailable.insert(quote.clone());
        unavailable.insert(token.clone());
    }
    Ok(())
}

/// Project the current Core state into resource inputs at an observation cut.
/// Booked fill cost is marked reflected only when finalized receipt evidence
/// covers that exact fill under this balance cut (or a still-valid earlier
/// proof).  Wallet cumulative quantity and coincidentally equal balances are
/// never sufficient.  `accepted` limits reflections to asset components whose
/// evidence version did not change during the read.
pub(crate) fn resource_inputs(
    subset: Option<&Selection>,
    archived: &archive::Proofs,
    core: &EconomicCore,
    snapshot: &Snapshot,
    stamp: &ResourceStamp,
    prior_reflected: &BTreeMap<LogicalOrderId, ReflectedFills>,
    accepted: Option<&BTreeSet<AssetId>>,
) -> std::result::Result<ResourceInputs, String> {
    let mut inputs = resource_current(subset, core)?;
    let prediction = core.config().descriptor.product == Product::PredictionClaim;
    let quote = core.config().quote.clone();
    let mut accounted = BTreeSet::new();
    let mut net_ambiguous = BTreeSet::new();
    let mut local_unavailable = BTreeSet::new();
    for (id, order) in archive::rows(core, subset) {
        let wallet_key = order.venue_order_id.as_ref()
            .map(|venue_id| (order.instrument.as_str().to_owned(), venue_id.clone()));
        let seen = wallet_key.as_ref().is_some_and(|key| snapshot.orders.contains(key));
        if prediction {
            if let Some(key) = wallet_key.as_ref().filter(|_| seen) {
                register_pm_wallet_row(
                    snapshot, key.clone(), order.side, &quote,
                    core.instrument_base(&order.instrument), &mut accounted, &mut local_unavailable,
                )?;
            }
        }
        if prediction && order.is_open() && order.venue_order_id.as_ref().is_some_and(|venue|
            {
                let key = (order.instrument.as_str().to_owned(), venue.clone());
                snapshot.pm_pending_execution.contains(&key)
                    || snapshot.pm_prior_detail_qty.get(&key).is_some_and(|qty| *qty > order.filled_qty)
            })
        {
            inputs.unconfirmed_clients.insert(order.client_order_id.as_str().to_owned());
        }
        let Some(exposure) = inputs.current.get(id) else {
            if seen && prediction {
                let asset = order_worst_asset(core, order)
                    .ok_or_else(|| "RESOURCE_INSTRUMENT_ASSET_UNKNOWN".to_owned())?;
                local_unavailable.insert(asset);
            }
            continue;
        };
        let archived_proof = archived.get(id);
        let accepted_asset = accepted.is_none_or(|assets| assets.contains(&exposure.asset));
        let base = core.instrument_base(&order.instrument).cloned();
        let complete_terminal = order.state.is_terminal() && order.terminal_fills_complete();
        let reserved = if order.side == Side::Buy {
            order.reserved_cash
        } else {
            order.reserved_qty
        };
        if prediction && !accepted_asset {
            // The cut changed for this asset while the read was in flight.  Its
            // old observation cannot be used; a later cut must cover it again.
            local_unavailable.insert(exposure.asset.clone());
            // Still keep an earlier proof that remains valid against this cut
            // (and touches only this order's current fills), so a stale
            // component cannot silently erase unrelated proven watermarks.
            if let Some(prior) = prior_reflected.get(id).or(archived_proof.as_ref()) {
                if let Ok(booked) = pm_reflected_debit(exposure.worst, reserved) {
                    if prior_credit(
                        &quote,
                        base.as_ref(),
                        snapshot,
                        stamp,
                        order,
                        exposure,
                        booked,
                        prior,
                    )
                        .is_some_and(|(total, _)| total.is_positive())
                    {
                        inputs.retained_reflected.insert(*id, prior.clone());
                    }
                }
            }
            continue;
        }
        if let Some(key) = wallet_key.as_ref().filter(|key| prediction
            && !own_row_matches(snapshot, key, order)
            && retained_debit(core, snapshot, key, order, exposure))
        {
            if !seen && !accounted.insert(key.clone()) {
                return Err("RESOURCE_ORDER_IDENTITY_CONFLICT".into());
            }
            if !seen || snapshot.pm_filled.get(key) != Some(&Some(order.filled_qty))
                || snapshot.pm_own_verified.get(key).is_some_and(|q| q.is_some_and(|v| v > order.filled_qty))
            {
                inputs.unconfirmed_clients.insert(order.client_order_id.as_str().to_owned());
            }
            // No baseline credit. Deduct the entire local obligation exactly once.
            continue;
        }
        if seen && prediction {
            let key = wallet_key.as_ref()
                .ok_or_else(|| "RESOURCE_ORDER_IDENTITY_CONFLICT".to_owned())?;
            if order.state.is_terminal() || !own_row_matches(snapshot, key, order) {
                local_unavailable.insert(exposure.asset.clone());
                continue;
            }
            if reserved.is_positive()
                && snapshot.locked.get(exposure.asset.as_str()) != Some(&Cash::ZERO)
            {
                net_ambiguous.insert(exposure.asset.clone());
            }
            let Some(booked) = pm_reflected_debit(exposure.worst, reserved).ok() else {
                local_unavailable.insert(exposure.asset.clone());
                continue;
            };
            if booked.is_zero() && reserved.is_positive()
                && order.filled_qty.is_zero() && order.fills.is_empty()
            {
                // No paid cost to credit. Keep the entire live reservation.
                inputs.baseline.insert(*id, Cash::ZERO);
                continue;
            }
            let reflection = reflect_booked_fills(
                &quote,
                base.as_ref(),
                snapshot,
                stamp,
                order,
                exposure,
                booked,
                prior_reflected.get(id).or(archived_proof.as_ref()),
            )?;
            if let Some(credit) = reflection.baseline {
                inputs.baseline.insert(*id, credit);
            } else {
                local_unavailable.insert(exposure.asset.clone());
            }
            if let Some(newly) = reflection.newly {
                inputs.newly_reflected.insert(*id, newly);
            }
            if let Some(retained) = reflection.retained {
                inputs.retained_reflected.insert(*id, retained);
            }
        } else if prediction && complete_terminal {
            let Some(booked) = pm_reflected_debit(exposure.worst, reserved).ok() else {
                local_unavailable.insert(exposure.asset.clone());
                continue;
            };
            let reflection = reflect_booked_fills(
                &quote,
                base.as_ref(),
                snapshot,
                stamp,
                order,
                exposure,
                booked,
                prior_reflected.get(id).or(archived_proof.as_ref()),
            )?;
            if let Some(credit) = reflection.baseline {
                inputs.baseline.insert(*id, credit);
            } else {
                local_unavailable.insert(exposure.asset.clone());
            }
            if let Some(newly) = reflection.newly {
                inputs.newly_reflected.insert(*id, newly);
            }
            if let Some(retained) = reflection.retained {
                inputs.retained_reflected.insert(*id, retained);
            }
        } else if prediction {
            // Missing wallet row (or terminal with incomplete fills): only a
            // proof that still covers this cut may keep its booked cost
            // reflected.  Absence of a row is never proof; no new deduction is
            // invented and the remaining worst obligation stays deducted.
            let Some(booked) = pm_reflected_debit(exposure.worst, reserved).ok() else {
                continue;
            };
            let reflection = reflect_booked_fills(
                &quote,
                base.as_ref(),
                snapshot,
                stamp,
                order,
                exposure,
                booked,
                prior_reflected.get(id).or(archived_proof.as_ref()),
            )?;
            if let Some(credit) = reflection.baseline {
                inputs.baseline.insert(*id, credit);
            }
            if let Some(newly) = reflection.newly {
                inputs.newly_reflected.insert(*id, newly);
            }
            if let Some(retained) = reflection.retained {
                inputs.retained_reflected.insert(*id, retained);
            }
        } else if seen || complete_terminal {
            // A completed principal is not evidence that the outstanding
            // quote fee was paid. Only a later cut can net the posted fee.
            let (hold, _) = separate_paper_fee(core, order);
            let reflected = exposure.worst.checked_sub(hold).map_err(|e| e.to_string())?;
            inputs.baseline.insert(*id, reflected);
        }
        // A local order not visible in this snapshot is not proof that it was
        // never sent. It remains in `inputs.current` without a baseline entry,
        // so the resource view conservatively counts its still-unsettled worst
        // requirement as an unreflected debit. That deduction is local to the
        // order's asset; it must not invalidate unrelated resources or orders.
    }
    if prediction {
        let mut projection = pm_external::project(snapshot, &accounted, &core.config().quote, |name| {
            if let Some(token) = pm_external_asset(name) {
                return Some(token);
            }
            let instrument = myrmeon_core::ids::InstrumentId::new(name).ok()?;
            core.instrument_base(&instrument).cloned()
        })?;
        projection.unavailable.extend(net_ambiguous);
        projection.unavailable.extend(local_unavailable);
        inputs.external = std::sync::Arc::new(projection);
    }
    Ok(inputs)
}

fn order_worst_asset(core: &EconomicCore, order: &myrmeon_core::oms::OrderEntry) -> Option<AssetId> {
    if order.side == Side::Buy {
        Some(core.config().quote.clone())
    } else {
        core.instrument_base(&order.instrument).cloned()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WalletTerms {
    pub side: Side,
    pub size: Cash,
    pub price: myrmeon_core::fixed::Price,
    pub token: String,
    pub kind: String,
}

/// Venue's default maker-fee ceiling for resting external orders at the
/// reviewed rule version (Polymarket builder maker maximum, 50 bps).  This is
/// deliberately separate from an order's own fee cap: `fee_upper_bps` on a
/// personal order (e.g. 2500 bps) bounds our taker fee, not the maker fee of
/// unrelated resting orders.
pub(crate) const VENUE_EXTERNAL_MAKER_FEE_BPS: i64 = 50;

/// Venue-attested fee upper bound for resting external orders, bound to the
/// rule version it was read under.  When absent the documented venue maker
/// rule (`VENUE_EXTERNAL_MAKER_FEE_BPS`) applies; when present it overrides
/// that default with the current venue rule/version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeePolicy {
    pub upper_bps: myrmeon_core::fixed::Bps,
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Personal Binance watch only. Never accepted as complete account history.
    pub(crate) binance: Option<crate::binance::retained::Observation>,
    pub(crate) pm_orders_observed: bool,
    /// Current venue fee rule and its version for external open orders.
    pub(crate) pm_fee_policy: Option<FeePolicy>,
    pub(crate) pm_terms: BTreeMap<(String, String), WalletTerms>,
    /// Missing or inconsistent rows still awaiting a terminal witness.
    pub(crate) pm_pending: BTreeMap<(String, String), WalletTerms>,
    pub(crate) pm_rows: BTreeMap<(String, String), pm_external::Debit>,
    /// Cumulative `size_matched` reported by the wallet order row, when the
    /// field was present and valid. Missing/None is not zero and is not proof
    /// that booked local fills have appeared on the venue.
    pub(crate) pm_filled: BTreeMap<(String, String), Option<Cash>>,
    /// Trusted identity of the canonical finalized balance cut, when the
    /// adapter supplied one.  Absent means no booked fill cost can be credited.
    pub(crate) pm_cut: Option<BalanceCut>,
    /// Finalized receipt coverage for known own fills, keyed by native trade
    /// id.  Absence means the fill is not proven covered by the balance cut.
    pub(crate) pm_fill_coverage: BTreeMap<String, FillCoverage>,
    /// Optional expected venue token id per instrument, used by
    /// `pm_open_order` to reject cross-market row mismatches.
    pub(crate) pm_claim_assets: BTreeMap<String, String>,
    /// Independent own-order cumulative verification keyed by (instrument,
    /// venue order id): `Some(cash)` is complete identity-bound evidence from
    /// the original order + trades + finalized receipts; `None` means checked
    /// but unverified; absence falls back to conservative wallet-row handling.
    pub(crate) pm_own_verified: BTreeMap<(String, String), Option<Cash>>,
    /// Authenticated wallet binding with no evidence outside the original upper bound.
    /// Eligible only for retaining the full debit. Never authorizes a credit.
    pub(crate) pm_full_hold: BTreeSet<(String, String)>,
    /// Negative evidence only. Never qualifies as a cut, debit credit or fill.
    pub(crate) pm_prior_detail_qty: BTreeMap<(String, String), Cash>,
    pub(crate) pm_pending_execution: BTreeSet<(String, String)>,
    pub balances: BTreeMap<String, Cash>,
    // Explicit adapter-attested venue-free amount.  Legacy total/locked-only
    // snapshots leave this empty and remain on the old exact compare path.
    pub available: BTreeMap<String, Cash>,
    // Expired, flat rolling instruments are outside this observation. Never report them as observed zeros.
    pub retired: BTreeSet<String>,
    pub locked: BTreeMap<String, Cash>,
    pub positions: BTreeMap<(String, String), Cash>,
    pub orders: BTreeSet<(String, String)>,
    pub margin: Option<Cash>,
    pub mark: Option<Cash>,
    pub position_marks: BTreeMap<String,Cash>,
    pub public_mark_ns: Option<i64>,
}
pub(crate) fn unavailable() -> EconError {
    EconError::InvalidInput("incomplete current account evidence".into())
}

const PM_EXTERNAL_ASSET_PREFIX: &str = "pm.external.asset:";

/// Reserved instrument key for a venue token that has no registered claim
/// mapping yet. The suffix is the raw venue asset id, so distinct unknown
/// markets never share a settlement asset by accident.
pub(crate) fn pm_external_instrument(asset_id: &str) -> Result<String> {
    AssetId::new(asset_id)?;
    let key = format!("{PM_EXTERNAL_ASSET_PREFIX}{asset_id}");
    myrmeon_core::ids::InstrumentId::new(key.clone())?;
    Ok(key)
}

pub(crate) fn pm_external_asset(instrument: &str) -> Option<AssetId> {
    AssetId::new(instrument.strip_prefix(PM_EXTERNAL_ASSET_PREFIX)?).ok()
}
impl Snapshot {
    /// Record the venue fee rule that bounds external order fees.  Both the
    /// ceiling and its version must be present; an adapter that cannot attest
    /// them leaves the policy absent and external BUY fees stay unbounded.
    pub(crate) fn pm_set_fee_policy(
        &mut self,
        upper_bps: myrmeon_core::fixed::Bps,
        version: &str,
    ) -> Result<()> {
        if version.trim().is_empty() || upper_bps.0 > 10_000 {
            return Err(unavailable());
        }
        self.pm_fee_policy = Some(FeePolicy {
            upper_bps,
            version: version.to_owned(),
        });
        Ok(())
    }
    /// An active own row is usable evidence only when it is a validated resting
    /// row with a real remainder and a valid cumulative quantity.  Missing,
    /// negative or over-size cumulative values, unknown sides, non-resting
    /// order types and fully-filled rows are not active valid rows.
    pub(crate) fn pm_row_active_valid(&self, key: &(String, String)) -> bool {
        matches!(
            self.pm_rows.get(key),
            Some(pm_external::Debit::Shares(Some(_)) | pm_external::Debit::Quote(Some(_)))
        ) && matches!(self.pm_filled.get(key), Some(Some(_)))
    }

    pub fn balance(&mut self, asset: &str, total: Cash, locked: Cash) -> Result<()> {
        if asset.is_empty()
            || locked.is_negative()
            || self.balances.insert(asset.to_owned(), total).is_some()
        {
            return Err(unavailable());
        }
        self.locked.insert(asset.to_owned(), locked);
        Ok(())
    }
    /// Adapter-facing constructor for venues that can attest free, total and
    /// locked at the same observation.  It refuses arithmetic that would make
    /// `available` a local inference rather than a venue fact.
    pub fn available_balance(
        &mut self,
        asset: &str,
        total: Cash,
        available: Cash,
        locked: Cash,
    ) -> Result<()> {
        if available.is_negative() || total != available.checked_add(locked)? {
            return Err(unavailable());
        }
        self.balance(asset, total, locked)?;
        self.available.insert(asset.to_owned(), available);
        Ok(())
    }
    /// Spot/prediction watchers already attest total and locked at one cut;
    /// free is then exactly total-locked.  USD-M must never use this helper.
    pub(crate) fn derive_spot_available(&mut self) -> Result<()> {
        for (name, total) in &self.balances {
            if self.available.contains_key(name) {
                continue;
            }
            let locked = self.locked.get(name).copied().ok_or_else(unavailable)?;
            let available = total.checked_sub(locked)?;
            if locked.is_negative() || available.is_negative() {
                return Err(unavailable());
            }
            self.available.insert(name.clone(), available);
        }
        Ok(())
    }
    pub fn order(&mut self, instrument: &str, id: &str) -> Result<()> {
        if id.is_empty()
            || instrument.is_empty()
            || !self.orders.insert((instrument.into(), id.into()))
        {
            return Err(unavailable());
        }
        Ok(())
    }
    // Compare only assets/markets included in this authorization. In-flight
    // exchange state is not enough to identify missing fills or free capital.
    pub fn compare(
        &self,
        core: &EconomicCore,
        unbroadcast: Option<myrmeon_core::ids::Digest>,
    ) -> Result<Option<String>> {
        let mut ids = BTreeSet::new();
        if core.has_unresolved_settlement()
            || (core.has_pending_prediction_redemptions()
                && !unbroadcast.is_some_and(|id| core.only_pending_redemption(id)))
        {
            return Err(unavailable());
        }
        for order in core.active_orders() {
            if !order.is_open() || order.state == myrmeon_core::oms::OrderState::Unknown {
                return Err(unavailable());
            }
            let id = order.venue_order_id.as_ref().ok_or_else(unavailable)?;
            if order
                .native_order
                .as_ref()
                .is_some_and(|t| t.exchange_order_count() > 1)
            {
                return Err(unavailable());
            }
            ids.insert((order.instrument.as_str().to_owned(), id.clone()));
        }
        if ids != self.orders {
            return Ok(Some("OPEN_ORDER_IDENTITY".into()));
        }
        self.compare_balances(core)
    }

    /// Account for every Binance row and every retained local debit before
    /// applying the ordinary balance, position and shared margin checks.
    pub(crate) fn compare_binance_holds(&self, core: &EconomicCore) -> Result<Option<String>> {
        self.binance.as_ref().ok_or_else(unavailable)?.check(self, core)?;
        self.compare_balances(core)
    }

    fn compare_balances(&self, core: &EconomicCore) -> Result<Option<String>> {
        let c = core.config();
        let product = c.descriptor.product;
        for (name, value) in &self.balances {
            let asset = AssetId::new(name)?;
            let mut expected = core.ledger().total(&asset)?;
            if product == Product::Perpetual && asset == c.quote {
                expected = expected.checked_add(core.perp().total_margin()?)?;
            }
            if expected != *value {
                return Ok(Some(format!(
                    "BALANCE:{name}:{}:{}",
                    expected.to_canonical(),
                    value.to_canonical()
                )));
            }
            if product == Product::Spot
                && self.locked[name] > core.ledger().allocated_reserved(&asset)?
            {
                return Ok(Some(format!("UNEXPLAINED_LOCK:{name}")));
            }
        }
        if !self.retired.is_empty() && (product != Product::PredictionClaim ||
            self.retired.iter().any(|id| self.balances.contains_key(id) ||
                AssetId::new(id).and_then(|asset| core.ledger().total(&asset)) != Ok(Cash::ZERO)) ||
            core.pending_installations() != 0 || core.has_unresolved_settlement() ||
            core.has_pending_prediction_redemptions() ||
            core.recovery_obligations().any(|order|self.retired.contains(order.instrument.as_str()))) {
            return Err(unavailable());
        }
        if product == Product::PredictionClaim && c.descriptor.settlement_assets.iter()
            .any(|asset|!self.balances.contains_key(asset.as_str()) && !self.retired.contains(asset.as_str())) {
            return Err(unavailable());
        }
        if !self.balances.contains_key(c.quote.as_str())
            || product != Product::Perpetual && !self.balances.contains_key(c.base.as_str())
        {
            return Err(unavailable());
        }
        if product == Product::Perpetual {
            let mut positions = BTreeMap::new();
            for (_, pos) in core.perp().open_positions() {
                let entry = positions
                    .entry((
                        pos.instrument.as_str().to_owned(),
                        pos.position_side.as_str().to_owned(),
                    ))
                    .or_insert(Cash::ZERO);
                *entry = entry.checked_add(pos.qty)?;
            }
            if self.positions != positions {
                return Ok(Some("POSITION_AXIS".into()));
            }
            let margin = self.margin.ok_or_else(unavailable)?;
            if margin.is_negative()
                || margin
                    > core
                        .perp()
                        .total_margin()?
                        .checked_add(core.ledger().allocated_reserved(&c.quote)?)?
            {
                return Ok(Some("MARGIN_ABOVE_FUNDED".into()));
            }
        }
        Ok(None)
    }
    pub fn summary(&self) -> Json {
        Json::object()
            .set(
                "balance_assets",
                Json::array(self.balances.keys().map(Json::str).collect()),
            )
            .set("expired_flat_excluded", Json::int(self.retired.len() as i64))
            .set("position_axes", Json::int(self.positions.len() as i64))
            .set("open_orders", Json::int(self.orders.len() as i64))
            .set(
                "margin",
                self.margin
                    .map(|m| Json::str(m.to_canonical()))
                    .unwrap_or(Json::Null),
            )
    }
}
pub(crate) type Read = Box<dyn Fn(WatchInput) -> Result<Snapshot> + Send>;

#[cfg(feature="interval")]
pub(crate) fn expired_flat(core:&EconomicCore, now:i64)->BTreeSet<String>{
    let mut skip=BTreeSet::new();
    // A decision may already hold quote before its order enters the index.
    // Hold all exclusions until every installation can be checked by identity.
    if core.rolling_proofs().is_empty() || core.pending_installations() != 0 ||
        core.has_unresolved_settlement() || core.has_pending_prediction_redemptions(){return skip;}
    for (pair,_) in core.rolling_proofs() {
        if pair.end_ns<=now {
            for id in &pair.instruments {
                if AssetId::new(id.as_str()).and_then(|a|core.ledger().total(&a))==Ok(Cash::ZERO) {
                    skip.insert(id.as_str().to_owned());
                }
            }
        }
    }
    for order in core.recovery_obligations(){skip.remove(order.instrument.as_str());}
    skip
}
pub(crate) fn account_assets(c: &crate::service::ServiceConfig) -> BTreeSet<String> {
    let mut names: BTreeSet<_> = c.balances.iter().map(|(name, _)| name.clone()).collect();
    names.insert(c.quote.clone());
    if c.product != Product::Perpetual {
        names.insert(c.base.clone());
        names.extend(c.spot_instruments.values().map(|(name, _)| name.clone()));
    }
    names
}

/// Capture bound PM order IDs and fill identities in the same existing pass.
/// The observation cannot assign orders to Core or release a reservation.
pub(crate) fn watch_input(core: &EconomicCore, retired: BTreeSet<String>) -> WatchInput {
    let mut input = WatchInput { retired, ..Default::default() };
    // Only prediction markets use the supplementary venue-ID and fill
    // lookup. Keep retirement exclusions and the separate account checks.
    if core.config().descriptor.product == Product::PredictionClaim {
        append_watch(&mut input, core.orders().map(|(_, order)| order));
    }
    input
}
fn append_watch<'a>(input: &mut WatchInput, orders: impl Iterator<Item=&'a myrmeon_core::oms::OrderEntry>) {
    for order in orders {
        if order.product != Product::PredictionClaim {
            continue;
        }
        let Some(venue_id) = order.venue_order_id.as_ref() else {
            continue;
        };
        if !venue_id.is_empty()
            && (!order.state.is_terminal() || !order.terminal_fills_complete())
        {
            input.managed_pm.insert((order.instrument.as_str().to_owned(), venue_id.clone()));
        }
        for fill in &order.fills {
            if fill.native_trade_id.is_empty() {
                continue;
            }
            input.fills.push(FillIdentity {
                native_trade_id: fill.native_trade_id.clone(),
                venue_order_id: if fill.venue_order_id.is_empty() {
                    venue_id.clone()
                } else {
                    fill.venue_order_id.clone()
                },
                instrument: order.instrument.as_str().to_owned(),
                side: order.side,
                qty: fill.qty,
                gross_quote: fill.gross_quote,
                fee: fill.fee,
                fee_asset: fill.fee_asset.as_str().to_owned(),
            });
        }
    }
}

/// Resource assets whose per-asset evidence versions must be captured at a
/// read cut: configured balances plus every asset reachable from current
/// ledger books, registered markets, open orders and fee assets.
pub(crate) fn resource_asset_set(
    core: &EconomicCore,
    config: &crate::service::ServiceConfig,
) -> BTreeSet<AssetId> {
    let mut out = BTreeSet::new();
    for name in account_assets(config) {
        if let Ok(asset) = AssetId::new(&name) {
            out.insert(asset);
        }
    }
    out.insert(core.config().base.clone());
    out.insert(core.config().quote.clone());
    for (_, book) in core.ledger().strategies() {
        for (asset, _) in book.assets.assets() {
            out.insert(asset.clone());
        }
    }
    let prediction = core.config().descriptor.product == Product::PredictionClaim;
    let mut add_instrument = |instrument: &InstrumentId, out: &mut BTreeSet<AssetId>| {
        if let Some(base) = core.instrument_base(instrument) {
            out.insert(base.clone());
        } else if prediction {
            if let Ok(asset) = AssetId::new(instrument.as_str()) {
                out.insert(asset);
            }
        }
    };
    for instrument in core.personal_markets().keys() {
        add_instrument(instrument, &mut out);
    }
    #[cfg(feature = "interval")]
    for (pair, _) in core.rolling_proofs() {
        for instrument in &pair.instruments {
            add_instrument(instrument, &mut out);
        }
    }
    let (instruments, fees) = core.order_assets();
    for instrument in instruments { add_instrument(instrument, &mut out); }
    out.extend(fees.cloned());
    out
}

/// Current per-asset evidence versions for every tracked resource asset.
pub(crate) fn current_asset_versions(
    core: &EconomicCore,
    config: &crate::service::ServiceConfig,
) -> BTreeMap<AssetId, u64> {
    core.asset_versions_for(resource_asset_set(core, config))
}

/// Assets whose evidence version is unchanged between cut start and completion.
/// Only these components may be accepted from that observation; the others
/// stay stale until a later cut covers them again.
pub(crate) fn accepted_asset_versions(
    start: &BTreeMap<AssetId, u64>,
    current: &BTreeMap<AssetId, u64>,
) -> BTreeSet<AssetId> {
    start
        .iter()
        .filter(|(asset, version)| current.get(*asset) == Some(*version))
        .map(|(asset, _)| asset.clone())
        .collect()
}

/// Necessary quantity test only. Receipt identity and timing are checked below.
pub(crate) fn late_own_sells_explain(
    gap_owned: Cash,
    gap_total: Cash,
    owned_now: Cash,
    late_qty: Cash,
) -> bool {
    late_qty.is_positive() && gap_total == owned_now
        && gap_owned.checked_sub(owned_now).ok() == Some(late_qty)
}

/// Verified own fill identities per resource asset (debit asset of each fill).
/// Recorded on an inventory gap as its evidence reference so a later verified
/// own sell can be identified as arriving after the gap was observed. Only the
/// assets that need evidence this round are collected.
pub(crate) fn own_fill_ids_by_asset(
    core: &EconomicCore,
    targets: &BTreeSet<AssetId>,
) -> BTreeMap<AssetId, BTreeSet<String>> {
    let mut out: BTreeMap<AssetId, BTreeSet<String>> = BTreeMap::new();
    if targets.is_empty() {
        return out;
    }
    let quote = core.config().quote.clone();
    for (_, order) in core.orders() {
        let base = core.instrument_base(&order.instrument);
        for fill in &order.fills {
            if let Some((asset, _)) = fill_asset_debit(&quote, base, order, fill) {
                if !targets.contains(&asset) {
                    continue;
                }
                out.entry(asset)
                    .or_default()
                    .insert(fill.native_trade_id.clone());
            }
        }
    }
    out
}

const RESOLVED_INVENTORY_PREFIX: &str = "account-inventory-resolved/";

/// Ownership already attributed to external activity by a validated durable
/// RESOLVED inventory record.  This is a claim offset only: no fill, PnL or
/// ledger entry is created.  The record is read from the same replayable risk
/// stream that already binds the original ACTIVE incident, so restart and
/// replay reproduce the same offset.
pub(crate) fn inventory_external_offsets(
    core: &EconomicCore,
) -> std::result::Result<BTreeMap<AssetId, Cash>, String> {
    let domain = core.config().descriptor.risk_domain.as_str();
    let prefix = format!("{RESOLVED_INVENTORY_PREFIX}{domain}/");
    let mut out: BTreeMap<AssetId, Cash> = BTreeMap::new();
    for (scope, row) in core.risk_states() {
        let Some(asset_text) = scope.strip_prefix(&prefix) else {
            continue;
        };
        let Some(value) = row.get("value").filter(|value| value.as_object().is_some()) else {
            continue;
        };
        if value.str_field("state") != Ok("RESOLVED") {
            continue;
        }
        let Some(resolution) = value
            .get("resolution")
            .filter(|resolution| resolution.as_object().is_some())
        else {
            continue;
        };
        if resolution.str_field("kind") != Ok("EXTERNAL_ATTRIBUTION") {
            continue;
        }
        if value.str_field("asset") != Ok(asset_text) {
            return Err("RESOURCE_ATTRIBUTION_SCOPE_MISMATCH".into());
        }
        let asset = AssetId::new(asset_text).map_err(|error| error.to_string())?;
        let owned_at_gap = Cash::parse(
            resolution
                .str_field("owned_at_gap")
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let owned_now = Cash::parse(
            resolution
                .str_field("owned_now")
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let evidence_digest = resolution
            .str_field("evidence_digest")
            .map_err(|error| error.to_string())?;
        let evidence = resolution
            .get("evidence")
            .filter(|evidence| evidence.as_object().is_some())
            .ok_or_else(|| "RESOURCE_ATTRIBUTION_EVIDENCE_MISSING".to_string())?;
        if Digest::of_json(evidence).hex() != evidence_digest {
            return Err("RESOURCE_ATTRIBUTION_EVIDENCE_MISMATCH".into());
        }
        let write_off = owned_at_gap
            .checked_sub(owned_now)
            .map_err(|error| error.to_string())?;
        if !write_off.is_positive() {
            return Err("RESOURCE_ATTRIBUTION_QUANTITY_INVALID".into());
        }
        let next = out
            .get(&asset)
            .copied()
            .unwrap_or(Cash::ZERO)
            .checked_add(write_off)
            .map_err(|error| error.to_string())?;
        out.insert(asset, next);
    }
    Ok(out)
}

/// Sum of attributed ownership (free + reserved) for one asset across books,
/// minus any durable external-attribution write-off.
pub(crate) fn owned_claim_total(
    core: &EconomicCore,
    asset: &AssetId,
) -> std::result::Result<Cash, String> {
    let mut total = Cash::ZERO;
    for (_, book) in core.ledger().strategies() {
        for (name, balance) in book.assets.assets() {
            if name == asset {
                total = total
                    .checked_add(balance.total().map_err(|error| error.to_string())?)
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    let offset = inventory_external_offsets(core)?
        .get(asset)
        .copied()
        .unwrap_or(Cash::ZERO);
    total
        .checked_sub(offset)
        .map_err(|error| error.to_string())
}

/// Only original orders and receipts already finalized at the *first* cut
/// can explain it. The new cut establishes coverage, not the time of sale.
/// On replay re-prove exactly the recorded IDs, ignoring subsequent trades.
pub(crate) fn late_own_sell_qty(
    core: &EconomicCore,
    asset: &AssetId,
    gap: &current_resources::inventory::Gap,
    snapshot: &Snapshot,
    selected: Option<&BTreeSet<String>>,
) -> Option<(Cash, BTreeSet<String>)> {
    let first = gap.origin.as_ref()?;
    let cut = snapshot.pm_cut.as_ref()?;
    if first.sells.is_empty() || first.chain != cut.chain_id
        || !first.wallet.eq_ignore_ascii_case(&cut.wallet)
        || cut.block_number <= first.height || asset == &core.config().quote {
        return None;
    }
    let mut qty = Cash::ZERO;
    let mut late = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (_, order) in core.orders() {
        if order.side != Side::Sell || order.product != Product::PredictionClaim
            || core.instrument_base(&order.instrument) != Some(asset) {
            continue;
        }
        let instrument = order.instrument.as_str();
        for fill in &order.fills {
            let id = &fill.native_trade_id;
            if id.trim().is_empty() || !seen.insert(id.to_ascii_lowercase()) {
                return None;
            }
            if gap.own_fills.contains(id) || selected.is_some_and(|ids| !ids.contains(id)) {
                continue;
            }
            let venue = order.venue_order_id.as_deref()?;
            let receipt = snapshot.pm_fill_coverage.get(id)?;
            if !first.sells.contains(&(instrument.to_owned(), venue.to_owned()))
                || first.claims.get(instrument)? != &receipt.asset_id
                || (!fill.venue_order_id.is_empty() && !fill.venue_order_id.eq_ignore_ascii_case(venue))
                || !coverage_matches(cut, receipt, order, fill)
                || !first.covers(receipt.block_number, &receipt.block_hash)
                || !late.insert(id.clone()) {
                return None;
            }
            let (_, cost) = fill_asset_debit(&core.config().quote, Some(asset), order, fill)?;
            if !cost.is_positive() {
                return None;
            }
            qty = qty.checked_add(cost).ok()?;
        }
    }
    if late.is_empty() || selected.is_some_and(|ids| ids != &late) {
        return None;
    }
    Some((qty, late))
}

/// Resource asset an order's committed exposure belongs to.
pub(crate) fn order_reflection_asset(
    core: &EconomicCore,
    order: &myrmeon_core::oms::OrderEntry,
) -> Option<AssetId> {
    order_worst_asset(core, order)
}

#[cfg(all(test, feature = "paper-fee-fixtures"))]
mod paper_fee_capacity;

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::ids::Digest;

    fn c(text: &str) -> Cash {
        Cash::parse(text).unwrap()
    }
    fn asset(name: &str) -> AssetId {
        AssetId::new(name).unwrap()
    }
    fn owner(name: &str) -> StrategyId {
        StrategyId::new(name).unwrap()
    }
    fn id(name: &str) -> LogicalOrderId {
        LogicalOrderId(Digest::of(name.as_bytes()))
    }
    fn stamp(sequence: u64) -> ResourceStamp {
        ResourceStamp {
            epoch: 1,
            generation: 1,
            start_sequence: sequence,
            end_sequence: sequence,
            observed_ns: 100,
            valid_until_ns: 200,
            observed_wall_ns: 1_000,
        }
    }
    fn exposure(owner: &StrategyId, asset: &AssetId, worst: &str) -> ResourceExposure {
        ResourceExposure {
            owner: owner.clone(),
            asset: asset.clone(),
            worst: c(worst),
        }
    }
    fn owners(owner: &StrategyId, asset: &AssetId, free: &str) -> BTreeMap<StrategyId, BTreeMap<AssetId, Cash>> {
        BTreeMap::from([(owner.clone(), BTreeMap::from([(asset.clone(), c(free))]))])
    }
    fn claims(asset: &AssetId, owned: &str) -> BTreeMap<AssetId, Cash> {
        BTreeMap::from([(asset.clone(), c(owned))])
    }

    fn cut_data(total: &str, owned: &str) -> (Snapshot, ResourceInputs) {
        let mut snap = Snapshot::default();
        snap.available_balance("YES", c(total), c(total), Cash::ZERO).unwrap();
        let inputs = ResourceInputs {
            owner_free: owners(&owner("desk-tickets"), &asset("YES"), owned),
            owned_claims: claims(&asset("YES"), owned),
            ..ResourceInputs::default()
        };
        (snap, inputs)
    }

    #[test]
    fn r2_six_credited_is_not_six_available_until_an_accepted_cut() {
        let yes = asset("YES");
        let who = owner("desk-tickets");
        let (old, zero) = cut_data("0", "0");
        let (new, six) = cut_data("6", "6");
        let mut reads = ObservedShortages::default();
        let initial = reads.observe(stamp(6), &old, &zero, 150, 1).unwrap();
        let local = ResourceView::project_local(
            stamp(6), &old, six.clone(), &zero.baseline, &initial.shortages, Some(&initial),
        ).unwrap();
        assert_eq!(local.owner_free[&who][&yes], c("6"));
        assert!(!local.allows_new(&who, &yes, c("6"), 150, 1));
        let mut crossed = reads.observe(stamp(6), &new, &six, 150, 1).unwrap();
        crossed.stamp.end_sequence = 7;
        crossed.stale.insert(yes.clone());
        assert_eq!(crossed.ceiling_for_new(&who, &yes), None);
        assert_eq!(crossed.dependency_reason(std::slice::from_ref(&yes), 1, 150),
                   Some("ACCOUNT_RESOURCE_STALE"));
        let fresh = reads.observe(stamp(7), &new, &six, 150, 1).unwrap();
        assert_eq!(fresh.ceiling_for_new(&who, &yes), Some(c("6")));
        assert!(fresh.allows_new(&who, &yes, c("6"), 150, 1));
        for too_much in ["6.00000001", "7"] {
            assert!(!fresh.allows_new(&who, &yes, c(too_much), 150, 1));
        }
        assert!(!fresh.allows_new(&who, &yes, c("6"), 200, 1));
        assert!(!fresh.allows_new(&who, &yes, c("6"), 150, 2));
    }

    #[test]
    fn r2_exact_key_exclusion_preserves_external_hold_and_opposite_side_veto() {
        let mut snap = Snapshot::default();
        snap.pm_orders_observed = true;
        let quote = asset("pUSD");
        let yes = asset("YES");
        let key = ("YES".to_string(), "mine".to_string());
        let row = |id: &str, side: &str| Json::object()
            .set("id", Json::str(id)).set("asset_id", Json::str("123"))
            .set("side", Json::str(side)).set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE")).set("original_size", Json::str("10"))
            .set("size_matched", Json::str("6")).set("price", Json::str("0.5"));
        snap.balance("YES", c("6"), Cash::ZERO).unwrap();
        snap.balance("pUSD", c("16.88"), Cash::ZERO).unwrap();
        for id in ["mine", "external"] {
            snap.pm_open_order("YES", id, &row(id, "BUY")).unwrap();
        }
        let mut known = BTreeSet::new();
        let mut withheld = BTreeSet::new();
        register_pm_wallet_row(&snap, key.clone(), Side::Buy, &quote, Some(&yes),
                               &mut known, &mut withheld).unwrap();
        assert!(withheld.is_empty());
        let ext = pm_external::project(&snap, &known, &quote, |_| Some(yes.clone())).unwrap();
        assert_eq!(ext.external_orders.len(), 1);
        assert!(ext.external_orders.contains_key(&("YES".into(), "external".into())));
        assert_eq!(ext.holds[&quote], c("2"));
        assert!(register_pm_wallet_row(&snap, key.clone(), Side::Buy, &quote, Some(&yes),
                                       &mut known, &mut withheld).is_err());
        for wrong in [true, false] {
            if !wrong { snap.pm_terms.remove(&key); }
            let mut withheld = BTreeSet::new();
            register_pm_wallet_row(&snap, key.clone(), Side::Sell, &quote, Some(&yes),
                                   &mut BTreeSet::new(), &mut withheld).unwrap();
            assert_eq!(withheld, BTreeSet::from([quote.clone(), yes.clone()]));
        }
    }

    #[test]
    fn r2_original_quantities_reject_checked_sub_overflow() {
        assert!(!late_own_sells_explain(Cash::from_raw(i128::MAX), Cash::from_raw(-1),
                                      Cash::from_raw(-1), Cash::from_raw(1)));
        assert!(!late_own_sells_explain(c("6"), c("4"), c("4"), c("1.99999999")));
        assert!(late_own_sells_explain(c("6"), c("4"), c("4"), c("2")));
    }

    #[test]
    fn c3_local_fill_blocks_only_until_fresh_venue_cut() {
        let mut seen = ObservedShortages::default();
        let (old, four) = cut_data("4", "4");
        let (new, ten) = cut_data("10", "10");
        let original = seen.observe(stamp(7), &old, &four, 150, 1).unwrap();
        let base = asset("YES");
        let who = owner("desk-tickets");
        let temporary = ResourceView::project_local(
            stamp(7), &old, ten.clone(), &four.baseline, &original.shortages, Some(&original),
        ).unwrap();
        assert_eq!(temporary.shortages[&base], c("6"));
        assert!(!temporary.allows_new(&who, &base, c("1"), 150, 1));
        let again = ResourceView::project_local(
            stamp(7), &old, four.clone(), &four.baseline, &original.shortages, Some(&temporary),
        ).unwrap();
        assert!(!again.allows_new(&who, &base, c("1"), 150, 1));
        assert!(seen.observe(stamp(13), &new, &ten, 200, 1).is_err());
        for t in [150, 160] {
            let next = ResourceStamp { observed_ns: t, ..stamp(13) };
            let checked = seen.observe(next, &new, &ten, t, 1).unwrap();
            assert!(checked.shortages.is_empty());
            assert!(checked.allows_new(&who, &base, c("10"), t, 1));
        }
    }

    #[test]
    fn real_shortage_survives_bad_reads_and_topup_within_watch() {
        let mut seen = ObservedShortages::default();
        let (old, six) = cut_data("4", "6");
        let (new, _) = cut_data("6", "6");
        let base = asset("YES");
        let first = seen.observe(stamp(1), &old, &six, 150, 1).unwrap();
        assert_eq!(first.shortages[&base], c("2"));
        let wrong_generation = ResourceStamp { generation: 2, ..stamp(2) };
        assert!(seen.observe(wrong_generation, &new, &six, 150, 1).is_err());
        assert!(seen.observe(stamp(2), &new, &six, 150, 2).is_err());
        let mut broken = new.clone();
        broken.locked.clear();
        assert!(seen.observe(stamp(2), &broken, &six, 150, 1).is_err());
        let missing = seen.observe(stamp(3), &Snapshot::default(), &six, 150, 1).unwrap();
        assert!(missing.conflict.is_some());
        let refreshed = seen.observe(stamp(4), &new, &six, 150, 1).unwrap();
        assert_eq!(refreshed.shortages[&base], c("2"));
        assert!(!refreshed.allows_new(&owner("desk-tickets"), &base, c("1"), 150, 1));
    }

    #[test]
    fn missing_lock_is_not_zero_and_a_visible_pm_order_is_not_a_lock() {
        let mut snap = Snapshot::default();
        snap.balances.insert("YES".to_owned(), c("6"));
        assert!(snap.derive_spot_available().is_err());
        assert_eq!(pm_reflected_debit(c("10"), c("6")).unwrap(), c("4"));
        assert!(pm_reflected_debit(c("1"), c("2")).is_err());
        let who = owner("desk-tickets");
        let base = asset("YES");
        let (snapshot, mut inputs) = cut_data("6", "6");
        let order = id("resting");
        inputs.current.insert(order, exposure(&who, &base, "2"));
        inputs.baseline.insert(order, pm_reflected_debit(c("2"), c("2")).unwrap());
        let view = ObservedShortages::default().observe(stamp(1), &snapshot, &inputs, 150, 1).unwrap();
        assert_eq!(view.ceiling_for_new(&who, &base), Some(c("4")));
        assert!(view.order_allows(&order, 150, 1));
    }

    #[test]
    fn b1_owned_six_against_venue_four_is_a_latched_shortage_not_a_smaller_claim() {
        let owner = owner("desk-tickets");
        let base = asset("YES");
        let mut snap = Snapshot::default();
        snap.available_balance("YES", c("4"), c("4"), c("0")).unwrap();
        let claims = claims(&base, "6");
        let view = ResourceView::from_observation(
            stamp(10),
            &snap,
            owners(&owner, &base, "6"),
            &claims,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(view.shortages.get(&base), Some(&c("2")));
        // The resource layer observes a shortfall. It never writes a reduced
        // claim into the ledger: the input owned claim remains six.
        assert_eq!(claims.get(&base), Some(&c("6")));
        assert!(!view.allows_new(&owner, &base, c("6"), 150, 1));
        assert!(!view.allows_new(&owner, &base, c("1"), 150, 1));

        // Same-process refresh only. No process restart or durable load here.
        let mut topped_up = Snapshot::default();
        topped_up.available_balance("YES", c("6"), c("6"), c("0")).unwrap();
        let rebuilt = ResourceView::from_observation(
            stamp(11),
            &topped_up,
            owners(&owner, &base, "6"),
            &claims,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &view.shortages,
        )
        .unwrap();
        assert_eq!(rebuilt.shortages.get(&base), Some(&c("2")));
        assert_eq!(rebuilt.assets.get(&base).unwrap().total, c("6"));
        assert!(!rebuilt.allows_new(&owner, &base, c("4"), 150, 1));
        println!(
            "R1_OBSERVED {}",
            Json::object()
                .set("id", Json::str("B1"))
                .set(
                    "venue_total",
                    Json::str(view.assets[&base].total.to_canonical())
                )
                .set(
                    "unexplained_shortage",
                    Json::str(view.shortages[&base].to_canonical())
                )
                .set("owned_claim", Json::str(claims[&base].to_canonical()))
                .set(
                    "old_sell6_allowed",
                    Json::Bool(view.allows_new(&owner, &base, c("6"), 150, 1))
                )
                .set(
                    "shortage_after_refresh",
                    Json::str(rebuilt.shortages[&base].to_canonical())
                )
                .canonical_string()
        );
    }

    #[test]
    fn b2_external_lock_reduces_current_capacity_without_becoming_a_fill_or_shortage() {
        let owner = owner("desk-tickets");
        let base = asset("YES");
        let mut snap = Snapshot::default();
        // Owned claim six, venue total six, two locked by a verified external
        // order: the ledger claim remains six; only spendable capacity is four.
        snap.available_balance("YES", c("6"), c("4"), c("2")).unwrap();
        let view = ResourceView::from_observation(
            stamp(20),
            &snap,
            owners(&owner, &base, "6"),
            &claims(&base, "6"),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(view.assets[&base].total, c("6"));
        assert_eq!(view.assets[&base].available, c("4"));
        assert_eq!(view.assets[&base].locked, c("2"));
        assert!(view.shortages.is_empty());
        assert_eq!(view.ceiling_for_new(&owner, &base), Some(c("4")));
        assert!(!view.allows_new(&owner, &base, c("5"), 150, 1));
        assert!(view.allows_new(&owner, &base, c("4"), 150, 1));
        println!(
            "R1_OBSERVED {}",
            Json::object()
                .set("id", Json::str("B2"))
                .set("venue_total", Json::str(view.assets[&base].total.to_canonical()))
                .set("venue_free", Json::str(view.assets[&base].available.to_canonical()))
                .set("venue_locked", Json::str(view.assets[&base].locked.to_canonical()))
                .set(
                    "unexplained_shortage",
                    Json::str(view.shortages
                        .get(&base)
                        .copied()
                        .unwrap_or(Cash::ZERO)
                        .to_canonical())
                )
                .set(
                    "resource_ceiling",
                    Json::str(view.ceiling_for_new(&owner, &base)
                        .unwrap()
                        .to_canonical())
                )
                .set(
                    "sell5_allowed",
                    Json::Bool(view.allows_new(&owner, &base, c("5"), 150, 1))
                )
                .set(
                    "sell4_allowed",
                    Json::Bool(view.allows_new(&owner, &base, c("4"), 150, 1))
                )
                .canonical_string()
        );
    }

    #[test]
    fn b3_self_exclusion_after_first_reservation_rejects_competing_forty() {
        let owner = owner("desk-tickets");
        let cash = asset("pUSD");
        let first = id("first-forty");
        let second = id("second-forty");
        let reflected = id("reflected-twenty");
        let outstanding = id("unreflected-ten");
        let mut snap = Snapshot::default();
        // Total locked 20 includes the already reflected 20 order; available 80.
        snap.available_balance("pUSD", c("100"), c("80"), c("20")).unwrap();
        let baseline = BTreeMap::from([(reflected, c("20"))]);
        let mut current = BTreeMap::from([
            (reflected, exposure(&owner, &cash, "20")),
            (outstanding, exposure(&owner, &cash, "10")),
        ]);
        let before = ResourceView::from_observation(
            stamp(30),
            &snap,
            owners(&owner, &cash, "100"),
            &BTreeMap::new(),
            &baseline,
            &current,
            &BTreeMap::new(),
        )
        .unwrap();
        let reflected_row = &before.orders[&reflected];
        assert!(reflected_row.reflected);
        assert_eq!(reflected_row.worst_unreflected, Cash::ZERO);
        assert_eq!(before.orders[&outstanding].worst_unreflected, c("10"));
        assert_eq!(before.ceiling_for_new(&owner, &cash), Some(c("70")));
        assert!(before.allows_new(&owner, &cash, c("40"), 150, 1));

        // First 40 is now a local reservation not yet visible in the old venue
        // snapshot. It reduces Core free (100 -> 60) and is an unreflected order.
        current.insert(first, exposure(&owner, &cash, "40"));
        let after_first = ResourceView::from_observation(
            stamp(30),
            &snap,
            owners(&owner, &cash, "60"),
            &BTreeMap::new(),
            &baseline,
            &current,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(after_first.ceiling_for_new(&owner, &cash), Some(c("30")));
        assert!(!after_first.allows_new(&owner, &cash, c("40"), 150, 1));
        assert!(after_first.allows_new(&owner, &cash, c("30"), 150, 1));
        // Gateway revalidates the first reservation with its own responsibility
        // excluded: 80 - (40 + 10 - 40) = 70, which still covers its own 40.
        assert!(after_first.order_allows(&first, 150, 1));
        // The other requests keep their deductions.
        assert_eq!(after_first.ceiling_for_new(&owner, &cash), Some(c("30")));
        assert!(after_first.order_allows(&outstanding, 150, 1));
        assert!(after_first.order_allows(&reflected, 150, 1));
        assert!(!after_first.order_allows(&second, 150, 1));

        // A fresh generation, a crossed-sample sequence and expiry all fail.
        assert!(!after_first.order_allows(&first, 150, 2));
        assert!(!after_first.order_allows(&first, 200, 1));
        let mut crossed = stamp(30);
        crossed.end_sequence = 31;
        // An unrelated economic event only changes the audit end sequence; the
        // asset's accepted evidence lease is unaffected.  Generation and
        // expiry boundaries still fail closed.
        assert!(crossed.fresh(1, 150));
        assert!(!crossed.fresh(2, 150));
        assert!(!crossed.fresh(1, 200));
        assert!(after_first.order_allows(&first, 150, 1));
        println!(
            "R1_OBSERVED {}",
            Json::object()
                .set("id", Json::str("B3"))
                .set(
                    "before_race_ceiling",
                    Json::str(before.ceiling_for_new(&owner, &cash).unwrap().to_canonical())
                )
                .set(
                    "race_new_hold",
                    Json::str(after_first.orders[&first].worst_unreflected.to_canonical())
                )
                .set(
                    "after_first_ceiling",
                    Json::str(after_first
                        .ceiling_for_new(&owner, &cash)
                        .unwrap()
                        .to_canonical())
                )
                .set(
                    "second40_allowed",
                    Json::Bool(after_first.allows_new(&owner, &cash, c("40"), 150, 1))
                )
                .set(
                    "first40_gateway_allowed",
                    Json::Bool(after_first.order_allows(&first, 150, 1))
                )
                .set(
                    "stale_snapshot_reopened_capacity",
                    Json::Bool(after_first.allows_new(&owner, &cash, c("40"), 150, 1))
                )
                .canonical_string()
        );
    }

    #[test]
    fn balance_conflicts_name_the_asset_so_different_facts_do_not_share_a_reason() {
        let mut snap = Snapshot::default();
        snap.available_balance("YES", c("6"), c("6"), Cash::ZERO).unwrap();
        snap.available_balance("NO", c("7"), c("7"), Cash::ZERO).unwrap();
        snap.locked.insert("YES".into(), c("1"));
        let view = ResourceView::from_observation(
            stamp(1),
            &snap,
            BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            view.conflict.as_deref(),
            Some("RESOURCE_BALANCE_SEMANTICS:YES")
        );
        let mut other = Snapshot::default();
        other.available_balance("YES", c("6"), c("6"), Cash::ZERO).unwrap();
        other.available_balance("NO", c("7"), c("7"), Cash::ZERO).unwrap();
        other.locked.insert("NO".into(), c("1"));
        let view_no = ResourceView::from_observation(
            stamp(1),
            &other,
            BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            view_no.conflict.as_deref(),
            Some("RESOURCE_BALANCE_SEMANTICS:NO")
        );
        assert_ne!(view.conflict, view_no.conflict);
        // Distinct facts are retained in a stable order instead of collapsed.
        let mut both = snap.clone();
        both.locked.insert("NO".into(), c("1"));
        let view_both = ResourceView::from_observation(
            stamp(1),
            &both,
            BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            view_both.conflict.as_deref(),
            Some("RESOURCE_BALANCE_SEMANTICS:NO;RESOURCE_BALANCE_SEMANTICS:YES")
        );
        // An owned asset missing from the observation names that asset too.
        let absent = ResourceView::from_observation(
            stamp(1),
            &Snapshot::default(),
            BTreeMap::new(),
            &BTreeMap::from([(asset("GHOST"), c("3"))]),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            absent.conflict.as_deref(),
            Some("RESOURCE_ASSET_UNOBSERVED:GHOST")
        );
    }
    #[test]
    fn explicit_available_must_not_be_inferred_from_mismatched_arithmetic() {
        let mut snap = Snapshot::default();
        assert!(snap.available_balance("pUSD", c("6"), c("4"), c("1")).is_err());
        // The legacy total-only constructor remains legal and unavailable stays
        // unknown, so no current-resource capacity is invented from it.
        snap.balance("pUSD", c("6"), c("2")).unwrap();
        assert!(snap.available.is_empty());
    }

    fn buy_fill_order() -> myrmeon_core::oms::OrderEntry {
        use myrmeon_core::fixed::{Price, Qty};
        use myrmeon_core::ids::{ClientOrderId, VenueId};
        use myrmeon_core::oms::{FillRecord, OrderEntry, OrderState};
        let mut order = OrderEntry::install(
            id("partial-buy"),
            ClientOrderId::from_encoded("cid-partial-buy").unwrap(),
            owner("desk-tickets"),
            VenueId::new("polymarket").unwrap(),
            InstrumentId::new("YES").unwrap(),
            Product::PredictionClaim,
            Side::Buy,
            Price::parse("0.5").unwrap(),
            c("10"),
            c("5.5"),
            c("0"),
            1,
            i64::MAX,
            1,
        );
        order.state = OrderState::PartiallyFilled;
        order.filled_qty = c("6");
        order.venue_order_id = Some("0xorder".into());
        order.reserved_cash = c("2.38");
        order.fills = vec![FillRecord {
            claim_position: None,
            gross_quote: Some(c("3.0")),
            native_trade_id: "137:0xabc:7".into(),
            fill_digest: Digest::of(b"fill"),
            qty: c("6"),
            price: Price::parse("0.5").unwrap(),
            fee: c("0.12"),
            fee_asset: asset("pUSD"),
            at_ns: 1,
            order_transaction_ns: None,
            trade_occurrence_ns: None,
            venue_order_id: "0xorder".into(),
            source_report_digest: Digest::of(b"report"),
        }];
        order
    }
    fn hash(ch: char) -> String {
        format!("0x{}", ch.to_string().repeat(64))
    }
    fn evidence_snapshot(block: u64, block_hash: &str) -> Snapshot {
        let mut snap = Snapshot::default();
        snap.pm_cut = Some(BalanceCut {
            wallet: "0xfunder".into(),
            chain_id: 137,
            block_number: block,
            block_hash: block_hash.into(),
            claims: BTreeMap::from([("YES".into(), "123".into())]),
        });
        snap.pm_fill_coverage.insert(
            "137:0xabc:7".into(),
            FillCoverage {
                native_trade_id: "137:0xabc:7".into(),
                tx_hash: "0xabc".into(),
                log_index: 7,
                block_number: 150,
                block_hash: hash('1'),
                wallet: "0xfunder".into(),
                chain_id: 137,
                asset_id: "123".into(),
                order_hash: "0xorder".into(),
                side: Side::Buy,
                shares: c("6"),
                gross_quote: c("3.0"),
                fee: c("0.12"),
                fee_asset: "pUSD".into(),
            },
        );
        snap
    }
    fn reflection_for(
        snap: &Snapshot,
        stamp: &ResourceStamp,
        prior: Option<&ReflectedFills>,
    ) -> Reflection {
        let order = buy_fill_order();
        let exposure = exposure(&owner("desk-tickets"), &asset("pUSD"), "5.5");
        let booked = pm_reflected_debit(c("5.5"), c("2.38")).unwrap();
        assert_eq!(booked, c("3.12"));
        reflect_booked_fills(
            &asset("pUSD"),
            None,
            snap,
            stamp,
            &order,
            &exposure,
            booked,
            prior,
        )
        .unwrap()
    }
    #[test]
    fn covered_finalized_fill_cost_is_credited_only_when_balance_cut_covers_settlement() {
        let obs_stamp = stamp(1);
        // Balance cut at 200 covers the fill settled at 150 on the same account,
        // chain and asset: the 3.12 booked fill cost is proven reflected.
        let covered = evidence_snapshot(200, &hash('a'));
        let r = reflection_for(&covered, &obs_stamp, None);
        assert_eq!(r.baseline, Some(c("3.12")));
        let newly = r.newly.expect("new proof");
        assert_eq!(newly.proof.block_number, 200);
        assert_eq!(newly.fills[&"137:0xabc:7".to_owned()], c("3.12"));
        assert!(r.retained.is_none());

        // Old balance cut (100) predates the fill settlement (150): the
        // cumulative/wallet row alone must not credit 3.12.
        let old = evidence_snapshot(100, &hash('a'));
        let r = reflection_for(&old, &obs_stamp, None);
        assert_eq!(r.baseline, None);
        assert!(r.newly.is_none());

        // Same height with another canonical hash: not the same cut.
        let reorged = evidence_snapshot(150, &hash('b'));
        assert_eq!(reflection_for(&reorged, &obs_stamp, None).baseline, None);

        // Any identity/amount mismatch rejects the receipt evidence.
        for mutate in [
            |cov: &mut FillCoverage| cov.wallet = "0xother".into(),
            |cov: &mut FillCoverage| cov.asset_id = "999".into(),
            |cov: &mut FillCoverage| cov.order_hash = "0xotherorder".into(),
            |cov: &mut FillCoverage| cov.side = Side::Sell,
            |cov: &mut FillCoverage| cov.shares = c("7"),
            |cov: &mut FillCoverage| cov.gross_quote = c("3.01"),
            |cov: &mut FillCoverage| cov.fee = c("0.13"),
            |cov: &mut FillCoverage| cov.log_index = 8,
            |cov: &mut FillCoverage| cov.tx_hash = "0xdef".into(),
            |cov: &mut FillCoverage| cov.block_number = 201,
            |cov: &mut FillCoverage| cov.chain_id = 1,
        ] {
            let mut snap = evidence_snapshot(200, &hash('a'));
            let coverage = snap.pm_fill_coverage.get_mut("137:0xabc:7").unwrap();
            mutate(coverage);
            assert_eq!(reflection_for(&snap, &obs_stamp, None).baseline, None);
        }
        // No balance cut identity at all: no credit, regardless of cumulative.
        let mut no_cut = evidence_snapshot(200, &hash('a'));
        no_cut.pm_cut = None;
        assert_eq!(reflection_for(&no_cut, &obs_stamp, None).baseline, None);
    }
    #[test]
    fn booked_claim_position_must_agree_with_receipt_coverage_below_the_cut() {
        let mut order = buy_fill_order();
        let snapshot = evidence_snapshot(200, &hash('a'));
        let cut = snapshot.pm_cut.as_ref().unwrap();
        let mut receipt = snapshot.pm_fill_coverage["137:0xabc:7"].clone();
        receipt.tx_hash = hash('2');
        receipt.native_trade_id = format!("137:{}:7", receipt.tx_hash);
        order.fills[0].native_trade_id = receipt.native_trade_id.clone();
        order.fills[0].claim_position = Some(myrmeon_core::event::ClaimPosition {
            height: 150, log_index: 7, block_hash: Digest::from_bytes([0x11; 32]),
        });
        assert!(coverage_matches(cut, &receipt, &order, &order.fills[0]));
        receipt.block_number = 151;
        assert!(!coverage_matches(cut, &receipt, &order, &order.fills[0]));
        receipt.block_number = 150;
        receipt.block_hash = hash('3');
        assert!(!coverage_matches(cut, &receipt, &order, &order.fills[0]));
    }

    #[test]
    fn prior_reflection_requires_same_cut_identity_claim_and_order_terms() {
        let order = buy_fill_order();
        let exposure = exposure(&owner("desk-tickets"), &asset("pUSD"), "5.5");
        let obs_stamp = stamp(1);
        let original = evidence_snapshot(200, &hash('a'));
        let prior = reflection_for(&original, &obs_stamp, None).newly.unwrap();
        // A higher block without fresh coverage does not prove ancestry.
        let deposit = Snapshot {
            pm_cut: Some(BalanceCut {
                wallet: "0xfunder".into(),
                chain_id: 137,
                block_number: 220,
                block_hash: hash('c'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            }),
            ..Snapshot::default()
        };
        assert_eq!(reflection_for(&deposit, &obs_stamp, Some(&prior)).baseline, None);
        let mut covered_deposit = evidence_snapshot(220, &hash('c'));
        let r = reflection_for(&covered_deposit, &obs_stamp, Some(&prior));
        assert_eq!(r.baseline, Some(c("3.12")));
        assert!(r.newly.is_some());
        covered_deposit.pm_fill_coverage.clear();
        covered_deposit.pm_cut = original.pm_cut.clone();
        let r = reflection_for(&covered_deposit, &obs_stamp, Some(&prior));
        assert_eq!(r.baseline, Some(c("3.12")));
        let mut remapped = covered_deposit.clone();
        remapped.pm_cut.as_mut().unwrap().claims.insert("YES".into(), "987".into());
        assert_eq!(reflection_for(&remapped, &obs_stamp, Some(&prior)).baseline, None);
        let mut repriced = order.clone();
        repriced.price = myrmeon_core::fixed::Price::parse("0.6").unwrap();
        assert!(prior_credit(&asset("pUSD"), None, &covered_deposit, &obs_stamp,
            &repriced, &exposure, c("3.12"), &prior).is_none());
        assert!(r.newly.is_none());
        assert_eq!(r.retained.as_ref(), Some(&prior));
        // Venue cap after deposit: 17.88 - (5.50 - 3.12) = 15.50.
        let unreflected = c("5.5").checked_sub(r.baseline.unwrap()).unwrap();
        assert_eq!(c("17.88").checked_sub(unreflected).unwrap(), c("15.5"));
        // An older balance cut must not reuse the historical maximum credit.
        let older = Snapshot {
            pm_cut: Some(BalanceCut {
                wallet: "0xfunder".into(),
                chain_id: 137,
                block_number: 150,
                block_hash: hash('d'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            }),
            ..Snapshot::default()
        };
        assert_eq!(reflection_for(&older, &obs_stamp, Some(&prior)).baseline, None);
        // Same height, different hash: not the proven cut.
        let reorged = Snapshot {
            pm_cut: Some(BalanceCut {
                wallet: "0xfunder".into(),
                chain_id: 137,
                block_number: 200,
                block_hash: hash('e'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            }),
            ..Snapshot::default()
        };
        assert_eq!(reflection_for(&reorged, &obs_stamp, Some(&prior)).baseline, None);
        // Another account or chain never carries the proof.
        for cut in [
            BalanceCut {
                wallet: "0xother".into(),
                chain_id: 137,
                block_number: 220,
                block_hash: hash('c'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            },
            BalanceCut {
                wallet: "0xfunder".into(),
                chain_id: 1,
                block_number: 220,
                block_hash: hash('c'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            },
        ] {
            let bad = Snapshot { pm_cut: Some(cut), ..Snapshot::default() };
            assert_eq!(reflection_for(&bad, &obs_stamp, Some(&prior)).baseline, None);
        }
        let mut next_epoch = stamp(1);
        next_epoch.epoch = 2;
        let newer = Snapshot {
            pm_cut: Some(BalanceCut {
                wallet: "0xfunder".into(),
                chain_id: 137,
                block_number: 220,
                block_hash: hash('c'),
                claims: BTreeMap::from([("YES".into(), "123".into())]),
            }),
            ..Snapshot::default()
        };
        assert_eq!(reflection_for(&newer, &next_epoch, Some(&prior)).baseline, None);
        // Once the booked fill is no longer part of this order's responsibility,
        // the prior proof is not carried.
        let mut changed = order.clone();
        changed.fills.clear();
        let booked = pm_reflected_debit(exposure.worst, c("2.38")).unwrap();
        let r = reflect_booked_fills(
            &asset("pUSD"),
            None,
            &newer,
            &obs_stamp,
            &changed,
            &exposure,
            booked,
            Some(&prior),
        )
        .unwrap();
        assert_eq!(r.baseline, None);
    }
    fn inventory_fence(side_asset: &str, with_resources: bool) -> Fence {
        let who = owner("desk-tickets");
        let short = asset(side_asset);
        let gap = current_resources::inventory::Gap {
            domain: "dom".into(),
            asset: side_asset.into(),
            account: "acct".into(),
            epoch: 1,
            generation: 1,
            sample: 1,
            economic_sequence: 1,
            asset_version: 1,
            owned: c("6").raw(),
            venue_total: c("4").raw(),
            own_fills: BTreeSet::new(),
            origin: None,
        };
        let mut fence = Fence {
            inventory: Some(
                current_resources::inventory::InventoryGuard::restore(
                    "dom", 1, &[gap],
                )
                .unwrap(),
            ),
            inventory_quote: Some(asset("pUSD")),
            inventory_bases: BTreeMap::from([
                (InstrumentId::new("YES").unwrap(), short.clone()),
                (InstrumentId::new("NO").unwrap(), asset("NO")),
            ]),
            ..Default::default()
        };
        if with_resources {
            let mut view = ResourceView::default();
            view.stamp = ResourceStamp {
                epoch: 1,
                generation: 1,
                start_sequence: 1,
                end_sequence: 1,
                observed_ns: 1,
                valid_until_ns: 100,
                observed_wall_ns: 1,
            };
            view.shortages.insert(short, c("2"));
            view.owner_free.insert(who, BTreeMap::new());
            fence.resources = Some(view);
        }
        fence
    }
    fn inventory_order(name: &str, instrument: &str, side: Side) -> ApprovedOrderRef {
        use myrmeon_core::event::ApprovedOrderRef;
        use myrmeon_core::fixed::{Price, Qty};
        use myrmeon_core::ids::{ClientOrderId, Digest, Mode, RiskDomainId, VenueId};
        ApprovedOrderRef {
            buy_budget: None,
            native_order: None,
            perp_estimate: None,
            close_authority_ref: None,
            mode: Mode::Live,
            domain: RiskDomainId::new("dom").unwrap(),
            logical_order_id: id(name),
            client_order_id: ClientOrderId::from_encoded(name).unwrap(),
            logical_payload_digest: Digest::of(name.as_bytes()),
            economic_revision: 1,
            deadline_mono_ns: i64::MAX,
            auth_generation: 1,
            risk_contract_version: "risk/1".into(),
            strategy_instance: owner("desk-tickets"),
            venue: VenueId::new("polymarket").unwrap(),
            instrument: InstrumentId::new(instrument).unwrap(),
            product: Product::PredictionClaim,
            side,
            price: Price::parse("0.5").unwrap(),
            qty: Qty::parse("6").unwrap(),
            reserved_cash: c("0"),
            reserved_qty: Qty::ZERO,
            perp_options: Default::default(),
            reserved_fee: Cash::ZERO,
        }
    }
    #[test]
    fn reserved_debit_uses_only_pre_fill_capacity_for_cash_and_inventory() {
        for (name, instrument, side) in [("pUSD", "NO", Side::Buy), ("YES", "YES", Side::Sell)] {
            let debit = asset(name);
            let order = inventory_order("existing", instrument, side);
            let id = order.logical_order_id;
            let owner = &order.strategy_instance;
            let mut snap = Snapshot::default();
            snap.available_balance(name, c("100"), c("25"), c("75")).unwrap();
            snap.available_balance("NO", c("1"), c("1"), Cash::ZERO).unwrap();
            let mut inputs = ResourceInputs {
                owner_free: owners(owner, &debit, "80"),
                owned_claims: claims(&debit, "100"),
                current: BTreeMap::from([
                    (id, exposure(owner, &debit, "10")),
                    (self::id("other"), exposure(owner, &debit, "10")),
                ]),
                ..Default::default()
            };
            let external = Arc::make_mut(&mut inputs.external);
            external.holds.insert(debit.clone(), c("4"));
            external.fee_bounds.insert(debit.clone(), c("1"));
            let mut reads = ObservedShortages::default();
            let before = reads.observe(stamp(1), &snap, &inputs, 150, 1).unwrap();
            assert!(before.order_allows(&id, 150, 1));
            let project = |data: &ResourceInputs, old: &ResourceView| ResourceView::project_local(
                stamp(1), &snap, data.clone(), &data.baseline, &before.shortages, Some(old)).unwrap();
            inputs.owned_claims = claims(&debit, "102");
            let mut after = project(&inputs, &before);
            assert!(!after.order_allows(&id, 150, 1));
            after.post_delta(&debit, c("2"), &before.shortages).unwrap();
            let allows = |view: &ResourceView| {
                let fence = Fence { inventory_quote: Some(asset("pUSD")), resources: Some(view.clone()),
                    inventory: Some(current_resources::inventory::InventoryGuard::restore("dom", 1, &[]).unwrap()),
                    ..Default::default() };
                !fence.order(&order, 150)
            };
            assert!(allows(&after));
            assert!(!after.allows_new(owner, &debit, c("1"), 150, 1));
            assert!(after.ceiling_for_new(owner, &debit).is_none());
            assert!(allows(&project(&inputs, &after)));
            let mut short = after.clone();
            short.post_delta(&debit, c("-0.01"), &before.shortages).unwrap();
            assert!(!allows(&short));
            let mut movement = inputs.clone();
            movement.owned_claims = claims(&debit, "101");
            movement.current.insert(self::id("other"), exposure(owner, &debit, "9"));
            let mut first_credit = project(&movement, &after);
            first_credit.post_delta(&debit, c("-1"), &before.shortages).unwrap();
            assert_eq!(first_credit.shortages[&debit], c("2"));
            assert!(allows(&first_credit));
            assert!(first_credit.ceiling_for_new(owner, &debit).is_none());
            let mut unexplained = project(&movement, &short);
            unexplained.post_delta(&debit, c("1"), &before.shortages).unwrap();
            assert!(!allows(&unexplained));
            movement.owned_claims = claims(&debit, "99");
            let mut first_debit = project(&movement, &before);
            first_debit.post_delta(&debit, c("-1"), &before.shortages).unwrap();
            movement.owned_claims = claims(&debit, "101");
            let mut last_credit = project(&movement, &first_debit);
            last_credit.post_delta(&debit, c("2"), &before.shortages).unwrap();
            assert!(allows(&last_credit));
            let mut observed = after.clone();
            observed.post_delta(&debit, c("1"), &claims(&debit, "1")).unwrap();
            assert!(!allows(&observed));
            let mut excess = after.clone();
            Arc::make_mut(&mut excess.external).fee_bounds.insert(debit.clone(), c("1.01"));
            assert!(!allows(&excess));
            inputs.current.insert(self::id("other"), exposure(owner, &debit, "10.01"));
            assert!(!allows(&project(&inputs, &after)));
            inputs.current.remove(&self::id("other"));
            let late = self::id("late");
            inputs.current.insert(late, exposure(owner, &debit, "1"));
            let projected = project(&inputs, &after);
            assert!(allows(&projected) && !projected.order_allows(&late, 150, 1));
            inputs.current.insert(id, exposure(owner, &debit, "11"));
            assert!(!allows(&project(&inputs, &after)));
        }
    }

    #[test]
    fn localized_gap_blocks_old_sell_and_same_market_buy_but_not_independent_buy() {
        let fence = inventory_fence("YES", false);
        let old_sell = inventory_order("old-sell", "YES", Side::Sell);
        let old_buy = inventory_order("old-buy", "YES", Side::Buy);
        let independent = inventory_order("other", "NO", Side::Buy);
        // Even though a prediction SELL is a reduction, the short token makes
        // this order dependent, and a same-market target buy is also dependent.
        assert!(fence.order(&old_sell, 10));
        assert!(fence.order(&old_buy, 10));
        // Another outcome's BUY only needs pUSD, which is not short.
        assert!(!fence.order(&independent, 10));
    }
    #[test]
    fn localized_gap_removes_the_global_shortage_veto_only_when_guard_exists() {
        let who = owner("desk-tickets");
        let mut fence = inventory_fence("YES", true);
        // With the guard installed, unrelated owners/actions are not blocked
        // by the asset-local shortage at the generic restriction layer.
        assert_eq!(fence.restriction(&who, false, 10, 1), None);
        fence.inventory = None;
        // Without localized coverage the old fail-closed rule remains.
        assert_eq!(
            fence.restriction(&who, false, 10, 1),
            Some("ACCOUNT_RESOURCE_SHORTAGE")
        );
    }
    #[test]
    fn per_asset_stale_component_does_not_block_unaffected_asset() {
        let who = owner("desk-tickets");
        let yes = asset("YES");
        let cash = asset("pUSD");
        let mut snapshot = Snapshot::default();
        snapshot.available_balance("YES", c("6"), c("6"), Cash::ZERO).unwrap();
        snapshot.available_balance("pUSD", c("20"), c("20"), Cash::ZERO).unwrap();
        let mut view = ResourceView::default();
        view.stamp = stamp(7);
        view.assets.insert(
            yes.clone(),
            ResourceAsset { total: c("6"), available: c("6"), locked: Cash::ZERO },
        );
        view.assets.insert(
            cash.clone(),
            ResourceAsset { total: c("20"), available: c("20"), locked: Cash::ZERO },
        );
        view.owner_free.insert(
            who.clone(),
            BTreeMap::from([(yes.clone(), c("6")), (cash.clone(), c("10"))]),
        );
        view.versions = BTreeMap::from([(yes.clone(), 4), (cash.clone(), 9)]);
        // pUSD changed while the read was in flight; the independent YES
        // component was accepted and stays usable at its original lifetime.
        view.stale = BTreeSet::from([cash.clone()]);
        assert_eq!(view.ceiling_for_new(&who, &yes), Some(c("6")));
        assert_eq!(view.ceiling_for_new(&who, &cash), None);
        assert!(view.allows_new(&who, &yes, c("6"), 150, 1));
        assert!(!view.allows_new(&who, &cash, c("1"), 150, 1));
        // Local projection keeps the stale component stale (and its original
        // observation time); it cannot borrow the other asset's freshness.
        let inputs = ResourceInputs {
            owner_free: view.owner_free.clone(),
            owned_claims: BTreeMap::from([(yes.clone(), c("6")), (cash.clone(), c("10"))]),
            ..Default::default()
        };
        let next = ResourceView::project_local(
            view.stamp,
            &snapshot,
            inputs,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Some(&view),
        )
        .unwrap();
        assert_eq!(next.stamp, view.stamp);
        assert_eq!(next.versions, view.versions);
        assert_eq!(next.stale, view.stale);
        assert_eq!(next.ceiling_for_new(&who, &yes), Some(c("6")));
        assert_eq!(next.ceiling_for_new(&who, &cash), None);
    }
    #[test]
    fn per_action_dependency_readiness_gates_the_final_write_without_blocking_independent_actions() {
        let who = owner("desk-tickets");
        let cash = asset("pUSD");
        let yes = asset("YES");
        let no = asset("NO");
        let mut snap = Snapshot::default();
        snap.available_balance("pUSD", c("100"), c("100"), Cash::ZERO).unwrap();
        snap.available_balance("NO", c("7"), c("7"), Cash::ZERO).unwrap();
        let buy_yes = id("buy-yes");
        let buy_no = id("buy-no");
        let current = BTreeMap::from([
            (buy_yes, exposure(&who, &cash, "5")),
            (buy_no, exposure(&who, &cash, "2")),
        ]);
        let baseline = BTreeMap::from([(buy_yes, c("5")), (buy_no, c("2"))]);
        let mut view = ResourceView::from_observation(
            stamp(1),
            &snap,
            BTreeMap::from([(
                who.clone(),
                BTreeMap::from([(cash.clone(), c("100")), (no.clone(), c("7"))]),
            )]),
            &BTreeMap::from([(cash.clone(), c("100")), (no.clone(), c("7"))]),
            &baseline,
            &current,
            &BTreeMap::new(),
        )
        .unwrap();
        view.versions = BTreeMap::from([(cash.clone(), 4), (no.clone(), 7)]);
        let fence = Fence {
            inventory_quote: Some(cash.clone()),
            inventory_bases: BTreeMap::from([
                (InstrumentId::new("YES").unwrap(), yes.clone()),
                (InstrumentId::new("NO").unwrap(), no.clone()),
            ]),
            resources: Some(view.clone()),
            ..Default::default()
        };
        let dependent = inventory_order("buy-yes", "YES", Side::Buy);
        let independent = inventory_order("buy-no", "NO", Side::Buy);
        assert_eq!(
            view.dependency_reason(&[yes.clone(), cash.clone()], 1, 150),
            Some("ACCOUNT_RESOURCE_UNOBSERVED")
        );
        assert_eq!(
            view.dependency_reason(&[no.clone(), cash.clone()], 1, 150),
            None
        );
        assert_eq!(
            view.dependency_reason(&[], 1, 150),
            Some("ACCOUNT_RESOURCE_UNOBSERVED")
        );
        // Final Gateway write: the BUY whose target outcome is not observed is
        // refused even though its quote asset is present and funded; an
        // independent BUY on the observed outcome is still deliverable.
        assert!(fence.order(&dependent, 150));
        assert!(!fence.order(&independent, 150));
        // A stale target component blocks only the action that depends on it.
        let mut stale = view.clone();
        stale.stale.insert(yes.clone());
        assert_eq!(
            stale.dependency_reason(&[yes.clone()], 1, 150),
            Some("ACCOUNT_RESOURCE_STALE")
        );
        assert_eq!(stale.dependency_reason(&[no.clone()], 1, 150), None);
        assert!(Fence { resources: Some(stale), ..fence.clone() }.order(&dependent, 150));
        // An expired lease and a positive shortage are reported distinctly.
        assert_eq!(
            view.dependency_reason(&[no.clone()], 1, 200),
            Some("ACCOUNT_RESOURCE_STALE")
        );
        let mut short = view.clone();
        short.shortages.insert(no.clone(), c("2"));
        assert_eq!(
            short.dependency_reason(&[no.clone()], 1, 150),
            Some("ACCOUNT_RESOURCE_SHORTAGE")
        );
        let empty = ResourceView::default();
        assert_eq!(
            empty.dependency_reason(&[no.clone()], 1, 150),
            Some("ACCOUNT_RESOURCE_STALE")
        );
    }
    #[test]
    fn asset_version_acceptance_is_per_asset_and_late_fills_must_explain_all_reduction() {
        let yes = asset("YES");
        let cash = asset("pUSD");
        let start = BTreeMap::from([(yes.clone(), 5), (cash.clone(), 9)]);
        let current = BTreeMap::from([(yes.clone(), 5), (cash.clone(), 11)]);
        let accepted = accepted_asset_versions(&start, &current);
        assert!(accepted.contains(&yes));
        assert!(!accepted.contains(&cash));
        assert!(accepted_asset_versions(&current, &current).contains(&cash));
        // Gap owned 6 vs venue 4, a verified late own sell of 2 brings owned to
        // 4: the entire ownership reduction is explained.
        assert!(late_own_sells_explain(c("6"), c("4"), c("4"), c("2")));
        // No late own fill: a true external gap is never auto-resolved.
        assert!(!late_own_sells_explain(c("6"), c("4"), c("6"), Cash::ZERO));
        // A partial explanation must retain the original incident.
        assert!(!late_own_sells_explain(c("6"), c("4"), c("5"), c("1")));
        // Any unexplained part of the reduction keeps the original restriction.
        assert!(!late_own_sells_explain(c("6"), c("4"), c("4"), c("1")));
        assert!(!late_own_sells_explain(c("6"), c("4"), c("5"), c("2")));
        // Ownership growth (top-up) or over-reduction cannot resolve either.
        assert!(!late_own_sells_explain(c("6"), c("4"), c("7"), c("2")));
        assert!(!late_own_sells_explain(c("6"), c("4"), c("2"), c("2")));
    }
    #[test]
    fn account_hint_is_bounded_coalesced_and_shared_per_account() {
        let account = "acct-hint-unit-test";
        let a = account_hint_for(account);
        let b = account_hint_for(account);
        assert!(!a.pending());
        // Many notifications from multiple threads collapse into one pending
        // wake batch; the hint carries no order identity or write authority.
        let mut threads = Vec::new();
        for _ in 0..8 {
            let hint = b.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    hint.notify();
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(a.pending());
        assert!(a.take());
        assert!(!b.pending());
        assert!(!b.take());
        let summary = b.summary();
        assert_eq!(summary.int_field("notifications"), Ok(800));
        assert_eq!(summary.int_field("coalesced"), Ok(799));
        assert_eq!(summary.int_field("consumed"), Ok(1));
        assert!(!account_hint_for("another-hint-account").pending());
    }

    #[test]
    fn unfilled_external_sell_only_holds_its_remaining_quantity() {
        let quote = asset("pUSD");
        let yes = asset("YES");
        let who = owner("desk-tickets");
        let mut snap = Snapshot::default();
        snap.pm_orders_observed = true;
        snap.available_balance("YES", c("6"), c("6"), Cash::ZERO).unwrap();
        snap.available_balance("pUSD", c("100"), c("100"), Cash::ZERO).unwrap();
        let row = Json::object()
            .set("id", Json::str("external-sell-2"))
            .set("asset_id", Json::str("123"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE"))
            .set("original_size", Json::str("2"))
            .set("size_matched", Json::str("0"))
            .set("price", Json::str("0.5"));
        snap.pm_open_order("YES", "external-sell-2", &row).unwrap();
        let key = ("YES".to_owned(), "external-sell-2".to_owned());
        // An unfilled resting row is an account hold, never a fill.
        assert_eq!(snap.pm_filled.get(&key), Some(&Some(Cash::ZERO)));
        let ext = pm_external::project(
            &snap, &BTreeSet::new(), &quote, |_| Some(yes.clone()),
        )
        .unwrap();
        assert_eq!(ext.external_orders.len(), 1);
        assert_eq!(ext.required(&yes), Some(c("2")));
        assert_eq!(ext.required(&quote), Some(Cash::ZERO));
        let mut view = ResourceView::from_observation(
            stamp(4), &snap,
            owners(&who, &yes, "6"),
            &claims(&yes, "6"),
            &BTreeMap::new(), &BTreeMap::new(), &BTreeMap::new(),
        )
        .unwrap();
        view.external = Arc::new(ext);
        assert!(view.shortages.is_empty());
        // Exactly two shares are held: four remain usable and five do not.
        assert_eq!(view.ceiling_for_new(&who, &yes), Some(c("4")));
        assert!(view.allows_new(&who, &yes, c("4"), 150, 1));
        assert!(!view.allows_new(&who, &yes, c("5"), 150, 1));
    }

    #[test]
    fn shared_quote_gap_restricts_only_actions_that_depend_on_the_quote() {
        let gap = current_resources::inventory::Gap {
            domain: "dom".into(),
            asset: "pUSD".into(),
            account: "acct".into(),
            epoch: 1,
            generation: 1,
            sample: 1,
            economic_sequence: 1,
            asset_version: 1,
            owned: c("20").raw(),
            venue_total: c("18").raw(),
            own_fills: BTreeSet::new(),
            origin: None,
        };
        let fence = Fence {
            inventory: Some(
                current_resources::inventory::InventoryGuard::restore("dom", 1, &[gap])
                    .unwrap(),
            ),
            inventory_quote: Some(asset("pUSD")),
            inventory_bases: BTreeMap::from([
                (InstrumentId::new("YES").unwrap(), asset("YES")),
                (InstrumentId::new("NO").unwrap(), asset("NO")),
            ]),
            ..Default::default()
        };
        let yes_sell = inventory_order("yes-sell", "YES", Side::Sell);
        let yes_buy = inventory_order("yes-buy", "YES", Side::Buy);
        let no_buy = inventory_order("no-buy", "NO", Side::Buy);
        let no_sell = inventory_order("no-sell", "NO", Side::Sell);
        // A SELL only depends on its outcome token; the shared quote gap does
        // not block it.  Every BUY depends on pUSD and is restricted, whichever
        // market it targets.
        assert!(!fence.order(&yes_sell, 10));
        assert!(!fence.order(&no_sell, 10));
        assert!(fence.order(&yes_buy, 10));
        assert!(fence.order(&no_buy, 10));
        assert!(fence.inventory_asset_block(&[asset("pUSD")]).is_some());
        assert!(fence.inventory_asset_block(&[asset("YES")]).is_none());
        assert!(fence.inventory_asset_block(&[asset("NO")]).is_none());
    }
}
