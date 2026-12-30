use super::*;
mod client_inventory;
pub(crate) use client_inventory::NativeHistoryOrigin;
pub(super) use client_inventory::{check_unranged_opening, client_bound};
#[cfg(feature = "controlled-usdm-history")]
mod usdm_history;
use crate::recovery::{
    NativeRecoveryReport, RecoveryOrderObservation, RecoveryOrderState,
};
use crate::venue::VenueTerminalWitness;
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::VenueReport;
use myrmeon_core::oms::{OrderEntry, OrderState};
use myrmeon_core::simulation::VenueTrade;
use myrmeon_core::time::AuthorityClockHandle;

/// A single unbounded scan would let one malformed or stuck venue response pin
/// startup indefinitely. Every round must either complete or make progress;
/// legitimate paginated history is far below this ceiling.
const MAX_RECOVERY_POLL_ROUNDS: usize = 100_000;
/// Spot order lists poll one child per round. Allow a full small list to be
/// visited before deciding that an unfilled child is genuinely still open.
const MAX_IDLE_POLL_ROUNDS: usize = 8;

/// Keep identity-based deduplication independent of FIFO order. Binance trade
/// numbers are scoped to a symbol and SOR allocation IDs have their own sequence.
fn ordered_trades(rows: impl Iterator<Item = VenueTrade>) -> Vec<VenueTrade> {
    let mut trades: Vec<_> = rows.collect();
    trades.sort_by(|a, b| {
        a.instrument.cmp(&b.instrument)
            .then_with(|| a.at_ns.cmp(&b.at_ns))
            .then_with(|| {
                fn sequence(id: &str) -> (bool, usize, &str) {
                    let digits = id.strip_prefix("sor:").unwrap_or(id);
                    (digits != id, digits.len(), digits)
                }
                sequence(&a.native_trade_id).cmp(&sequence(&b.native_trade_id))
            })
    });
    trades
}

/// Startup-only constraints carried across the two authenticated clients.
/// They never enter the economic evidence, a diagnostic file or a placement.
#[derive(Default)]
pub(crate) struct StartupConstraints {
    pub(crate) client_inventory: Option<myrmeon_core::ids::Digest>,
    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    pub(crate) requires_history_check: bool,
    orders: BTreeMap<myrmeon_core::ids::LogicalOrderId, StartupOrder>,
    // Numeric child orders from signed list membership, never list numbers.
    spot_legs: BTreeMap<String, Vec<i64>>,
}

struct StartupOrder {
    account: AccountId,
    client: ClientOrderId,
    instrument: InstrumentId,
    product: Product,
    observed: SignedObservation,
}

#[derive(Clone, Copy)]
struct SignedObservation {
    native_id: Option<i64>,
    algo_id: Option<i64>,
    cumulative: Qty,
    terminal: Option<(Kind, Qty)>,
    rejection: reports::RejectionConstraints,
}

impl StartupConstraints {
    pub(super) fn apply(
        &mut self, scope: &Scope, order: &OrderEntry, tracked: &mut Tracker, spot: Option<&mut InitialSpotRead>,
    ) -> Result<()> {
        let Some(prior) = self.orders.remove(&order.id) else { return Ok(()); };
        let observed = prior.observed;
        if prior.account != scope.account || prior.client != order.client_order_id || prior.product != order.product
            || prior.instrument != order.instrument || tracked.order.terms.list_kind().is_some()
            || tracked.native_id.zip(observed.native_id).is_some_and(|(a, b)| a != b)
            || tracked.algo_id.zip(observed.algo_id).is_some_and(|(a, b)| a != b) {
            return Err(conflict("Binance startup observation scope changed"));
        }
        tracked.apply_rejection_constraints(observed.rejection);
        if tracked.order.terms.algo {
            // A previously exposed child constrains the next parent lookup.
            // The fresh parent must still certify it before a child query.
            tracked.algo_id = tracked.algo_id.or(observed.algo_id);
        } else {
            tracked.native_id = tracked.native_id.or(observed.native_id);
        }
        if let Some(read) = spot {
            // A stale cold lookup cannot displace a higher booked amount.
            if (observed.cumulative.is_positive() || observed.terminal.is_some())
                && Cash::from(observed.cumulative) >= read.bound.minimum {
                read.bound.observe(observed.cumulative, observed.terminal)?;
            }
        } else {
            tracked.cumulative = observed.cumulative;
            tracked.required_terminal = observed.terminal;
        }
        Ok(())
    }
}

/// Read-only recovery shares the writer's authenticated client and original
/// instrument bindings. It never schedules a placement or cancellation.
pub(crate) fn collect_recovery_report(
    service: &ServiceConfig,
    native: &NativeConfig,
    core: &EconomicCore,
    clock: &AuthorityClockHandle,
    startup: &mut StartupConstraints,
) -> Result<NativeRecoveryReport> {
    let service = &service.binance_routes(core)?;
    let client = BinanceTransport::connect(service, native, Arc::new(|_| true), true, false)?;
    let tagged = service.recovery.as_ref().is_some_and(|r| r.bool_field("native_client_range") == Ok(true));
    let mut unmatched = None;
    let prior = tagged.then(|| client_inventory::verify(&client, service, core, &mut unmatched).ok()).flatten();
    let mut report = collect_indexed_batch(&client, recovery_orders(core), startup, Some(core), prior.is_some());
    // A real LIVE snapshot cannot prove complete account history. Failure of
    // the separate controlled witness leaves that proof absent without losing
    // any independently verified orders. A configured file stays authoritative.
    if service.mode == myrmeon_core::ids::Mode::LiveControlled && !client.scope.live {
        let latest = report.evidence.trades.iter().map(|trade| trade.at_ns)
            .chain(report.evidence.terminals.iter().map(|w| w.report.time.ticks_ns))
            .max().unwrap_or(0);
        #[cfg(feature = "controlled-usdm-history")]
        if service.product == Product::Perpetual {
            usdm_history::check(&client, core, &mut report);
        }
        if service.product == Product::Spot && core.external_order_obligations().len() > 0 {
            report.issues.push("EXTERNAL_SPOT_OBLIGATION_UNRESOLVED".into());
        }
        report.evidence.account = super::watch::controlled_recovery_account_witness(
            &client, service, core, clock, latest, &mut report, &startup.spot_legs,
        ).unwrap_or(None);
        #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if super::watch::requires_history_check(&client, service, core) {
            startup.requires_history_check = true;
            report.evidence.account = None;
        }
    }
    if tagged {
        let mut repeated = None;
        let after = client_inventory::verify(&client, service, core, &mut repeated).ok();
        // A pinned external witness remains authoritative. The recovery owner
        // hashes that exact file, checks its horizon and reconciles the ledger.
        // A complete client ID index cannot substitute for those checks.
        let account = service.recovery.as_ref().is_some_and(|r| {
            if r.get("account_witness").is_some() {
                r.get("account_witness_sha256").is_some()
            } else {
                report.evidence.account.is_some()
            }
        });
        if prior.is_some() && prior == after && account
            && report.order_coverage_complete && report.issues.is_empty()
            && report.orders.iter().all(RecoveryOrderObservation::is_resolved)
        {
            startup.client_inventory = after;
            report.local_client_inventory = after;
        } else {
            report.issues.push("LOCAL_CLIENT_INVENTORY_UNVERIFIED".into());
            if prior.is_none() && after.is_none() && unmatched == repeated {
                report.unmatched_client_candidates = unmatched.map(|(_, detail)| detail);
            }
        }
    }
    Ok(report)
}

pub(super) fn recovery_orders(core: &EconomicCore) -> impl Iterator<Item = &OrderEntry> {
    core.recovery_obligations()
}

pub(super) struct OrderEvidence {
    pub venue_order_id: String,
    pub trades: Vec<VenueTrade>,
    pub terminal: Option<VenueTerminalWitness>,
    pub activation: Option<VenueReport>,
}

#[cfg(test)]
pub(super) fn collect_orders<'a>(
    client: &Client,
    orders: impl Iterator<Item = &'a OrderEntry>,
) -> NativeRecoveryReport {
    collect_orders_with_constraints(client, orders, &mut StartupConstraints::default())
}

// A parent is not a matching-engine order. All Spot list kinds share
// one list namespace, while their legs and triggered USD-M children
// compete with standalone orders for the symbol's numeric order IDs.
#[derive(Default)]
struct ReadClaims {
    native: BTreeSet<String>,
    held_trade: Option<String>,
    spot_legs: Vec<i64>,
    open_legs: Vec<i64>,
    // Native ID -> (derived original leg or parent client, signed current client).
    child_clients: BTreeMap<i64, (String, String)>,
    list_trades: BTreeMap<String, i64>,
}

impl ReadClaims {
    fn list(&mut self, value: &str) {
        for tag in ["oco", "oto", "otoco"] {
            self.native.insert(format!("{tag}:{value}"));
        }
    }

    fn claim(&mut self, id: &str) {
        if let Some(("oco" | "oto" | "otoco", value)) = id.split_once(':') {
            self.list(value);
        } else {
            self.native.insert(id.to_owned());
        }
    }

    fn observe(&mut self, tracked: &Tracker) {
        // Only accept IDs installed by the tracker after its identity
        // checks. A failed trade page cannot make a signed leg disappear.
        if let Some(list) = tracked.list_id {
            self.list(&list.to_string());
        }
        if let Some(algo) = tracked.algo_id {
            self.native.insert(format!("algo:{algo}"));
        }
        // A qualified identity followed by an unresolved status is still
        // contrary evidence. Keep it out of the verified order and trade set.
        let (original, child) = tracked.provisional_claims();
        if let Some(id) = original {
            self.native.insert(if tracked.order.terms.algo { format!("algo:{id}") } else { id.to_string() });
        }
        if let Some(id) = child {
            self.native.insert(id.to_string());
        }
        self.spot_legs.extend(tracked.children.iter().filter_map(|c| c.native_id));
        self.open_legs.extend(tracked.children.iter().filter(|c| !c.terminal).filter_map(|c| c.native_id));
        for id in tracked.native_id.iter().chain(&self.spot_legs) {
            self.native.insert(id.to_string());
        }
        if self.held_trade.is_none() {
            self.held_trade = tracked.list_evidence.as_ref()
                .and_then(|state| state.held_trade_id()).map(str::to_owned);
        }
    }
}

#[cfg(test)]
pub(super) fn collect_orders_with_constraints<'a>(
    client: &Client,
    orders: impl Iterator<Item = &'a OrderEntry>,
    startup: &mut StartupConstraints,
) -> NativeRecoveryReport {
    collect_batch(client, orders, startup, None)
}

/// Collect a complete local enumeration. An unresolved row still counts as
/// enumerated, but blocks the liability verdict. Never forward a disputed
/// trade, close activation or terminal to the economic owner.
#[cfg(test)]
pub(super) fn collect_batch<'a>(
    client: &Client,
    orders: impl Iterator<Item = &'a OrderEntry>,
    startup: &mut StartupConstraints,
    retained: Option<&EconomicCore>,
) -> NativeRecoveryReport {
    collect_indexed_batch(client, orders, startup, retained, false)
}

fn collect_indexed_batch<'a>(
    client: &Client,
    orders: impl Iterator<Item = &'a OrderEntry>,
    startup: &mut StartupConstraints,
    retained: Option<&EconomicCore>,
    indexed: bool,
) -> NativeRecoveryReport {
    let mut report = NativeRecoveryReport {
        order_coverage_complete: true,
        ..Default::default()
    };
    startup.spot_legs.clear();
    let mut proofs = Vec::new();
    let mut native_orders = BTreeMap::new();
    let mut trade_owners = BTreeMap::new();
    let mut disputed = BTreeSet::new();
    for (index, order) in orders.enumerate() {
        let mut row = RecoveryOrderObservation {
            client_order_id: order.client_order_id.as_str().to_owned(),
            state: RecoveryOrderState::Unknown,
            venue_order_id: order.venue_order_id.clone(),
            native_trade_ids: Vec::new(),
            issue: None,
        };
        let mut observed = Vec::new();
        let mut claims = ReadClaims::default();
        let mut signed = None;
        let proof = match read_order_evidence(client, order, &mut observed, &mut claims, &mut signed, indexed) {
            Ok(proof) => {
                row.state = if proof.terminal.is_some() {
                    RecoveryOrderState::Terminal
                } else {
                    RecoveryOrderState::Open
                };
                row.venue_order_id = Some(proof.venue_order_id.clone());
                row.native_trade_ids = proof.trades.iter().map(|t| t.native_trade_id.clone()).collect();
                Some(proof)
            }
            Err(EconError::Conflict { what }) => {
                row.state = RecoveryOrderState::Conflict;
                row.issue = Some(what.into());
                None
            }
            Err(_) => {
                // Do not copy untrusted response text or credential details
                // into the durable diagnostic.
                row.issue = Some("Binance order or fill history unverified".into());
                None
            }
        };
        if proof.is_none() {
            if let Some(observed) = signed {
                startup.orders.insert(order.id, StartupOrder {
                    account: client.scope.account.clone(), client: order.client_order_id.clone(),
                    instrument: order.instrument.clone(), product: order.product, observed,
                });
            }
            // A later missing page cannot erase a binding from a validated
            // order row. These are competing claims only, never booked facts.
            row.venue_order_id = row.venue_order_id.or_else(|| observed.iter()
                .find(|r| !r.venue_order_id.is_empty()).map(|r| r.venue_order_id.clone()));
            row.native_trade_ids = observed.into_iter().filter_map(|r| r.native_trade_id).chain(claims.held_trade.take())
                .collect::<BTreeSet<_>>().into_iter().collect();
        }
        for id in &row.native_trade_ids {
            if let Some(previous) = trade_owners.insert((order.instrument.clone(), id.clone()), index) {
                disputed.extend([previous, index]);
            }
        }
        // Binance scopes native ids to a symbol. Even a failed lookup cannot
        // free an existing native binding for a different client order.
        if let Some(id) = &row.venue_order_id {
            claims.claim(id);
        }
        if !claims.spot_legs.is_empty() {
            let active = row.state == RecoveryOrderState::Open && indexed;
            startup.spot_legs.insert(row.client_order_id.clone(), if active { claims.open_legs } else { claims.spot_legs });
        }
        for id in claims.native {
            if retained.and_then(|core| core.order_by_venue_id(&order.instrument, &id))
                .is_some_and(|prior| prior.id != order.id)
            {
                disputed.insert(index);
            }
            if let Some(previous) = native_orders.insert((order.instrument.clone(), id), index) {
                disputed.extend([previous, index]);
            }
        }
        report.orders.push(row);
        proofs.push(proof);
    }
    for (index, proof) in proofs.into_iter().enumerate() {
        if disputed.contains(&index) {
            let row = &mut report.orders[index];
            row.state = RecoveryOrderState::Conflict;
            row.issue = Some("Binance order or trade identity claimed by multiple orders".into());
        } else if let Some(proof) = proof {
            report.evidence.trades.extend(proof.trades);
            report.evidence.terminals.extend(proof.terminal);
            report.evidence.close_activations.extend(proof.activation);
        }
    }
    report.evidence.trades = ordered_trades(report.evidence.trades.into_iter());
    report
}

pub(super) fn recovery_tracker(scope: &Scope, order: &OrderEntry) -> Result<Tracker> {
    if order.product != scope.product || order.venue != scope.venue {
        return Err(conflict("Binance recovery order is outside the configured venue or product"));
    }
    if !scope.includes(&order.instrument) {
        return Err(invalid("Binance recovery instrument is not registered"));
    }
    // A legacy order with no explicit terms was approved as LIMIT/IOC.
    let terms = OrderTerms::new(order.product, order.side, order.reduce_only, order.native_order.clone())?;
    let mut tracked = Tracker::new(NativeOrder {
        client: order.client_order_id.clone(),
        instrument: order.instrument.clone(),
        side: order.side,
        price: order.price,
        qty: myrmeon_core::ledger::cash_to_qty(order.qty)?,
        reduce_only: order.reduce_only,
        terms,
    });
    if let Some(id) = &order.venue_order_id {
        tracked.restore_identity(id).map_err(|_| conflict("invalid durable Binance order identity"))?;
    }
    if tracked.order.terms.list_kind().is_some() {
        super::order_list::seed_booked(&mut tracked, order)?;
    }
    Ok(tracked)
}

#[cfg(test)]
pub(super) fn recovery_order_evidence(
    client: &Client, order: &OrderEntry, reports: &mut Vec<VenueReport>,
) -> Result<OrderEvidence> {
    read_order_evidence(client, order, reports, &mut ReadClaims::default(), &mut None, false)
}

fn read_order_evidence(
    client: &Client, order: &OrderEntry, reports: &mut Vec<VenueReport>, claims: &mut ReadClaims,
    signed: &mut Option<SignedObservation>, indexed: bool,
) -> Result<OrderEvidence> {
    let scope = &client.scope;
    let mut tracked = recovery_tracker(scope, order)?;
    let is_list = tracked.order.terms.list_kind().is_some();
    // Cold collection verifies the whole signed history against the booked
    // order below. Only the attached monitor suppresses prior deliveries.
    if is_list { tracked.list_evidence = None; }
    let result = poll_evidence(client, &mut tracked, reports, signed, indexed);
    // Read constraints once, including on a failed child or later page.
    claims.observe(&tracked);
    result?;
    let proof = verified_evidence(scope, order, &tracked, reports, true, indexed)?;
    if indexed {
        for leg in tracked.children.iter().chain((tracked.order.terms.algo && tracked.native_id.is_some())
            .then_some(&tracked))
        {
            let native = leg.native_id.ok_or_else(|| invalid("incomplete matching-engine ID"))?;
            let echo = leg.signed_child_client.as_ref().ok_or_else(|| invalid("missing signed child ID"))?;
            if claims.child_clients.insert(native, (leg.order.client.as_str().into(), echo.clone())).is_some() {
                return Err(conflict("duplicate indexed child identity"));
            }
        }
        if is_list {
            for trade in &proof.trades {
                let id = trade.native_trade_id.parse().map_err(|_| invalid("invalid list execution ID"))?;
                let leg = tracked.children.iter().find(|c| c.has_list_trade(id))
                    .and_then(|c| c.native_id).ok_or_else(|| invalid("missing signed leg execution"))?;
                claims.list_trades.insert(trade.native_trade_id.clone(), leg);
            }
        }
    }
    verify_zero_spot_history(client, &tracked, &proof)?;
    Ok(proof)
}

fn poll_evidence(
    client: &Client, tracked: &mut Tracker, reports: &mut Vec<VenueReport>,
    signed: &mut Option<SignedObservation>, indexed: bool,
) -> Result<()> {
    let scope = &client.scope;
    let is_list = tracked.order.terms.list_kind().is_some();
    let mut idle = 0usize;
    for _ in 0..MAX_RECOVERY_POLL_ROUNDS {
        let before = reports.len();
        let read = client.poll(tracked, reports);
        if !is_list {
            *signed = Some(SignedObservation {
                native_id: tracked.native_id, algo_id: tracked.algo_id, cumulative: tracked.cumulative,
                terminal: tracked.terminal_status, rejection: tracked.rejection_constraints(),
            });
        }
        read?;
        tracked.flush_confirmed_reports(scope, reports);
        if tracked.complete() || tracked.verified_spot_open() || indexed && indexed_open(tracked).is_some() {
            break;
        }
        if !is_list && !more_history(tracked) {
            // A short final page with a gap, a pending state, and an open
            // USD-M parent/child all need fresh evidence on a later pass.
            return Err(invalid("Binance order status or execution history unresolved"));
        }
        if reports.len() == before {
            idle += 1;
            if idle >= MAX_IDLE_POLL_ROUNDS {
                return Err(invalid("Binance recovery history made no progress"));
            }
        } else {
            idle = 0;
        }
    }
    Ok(())
}

// Ordinary polling requests trades only for positive execution. Before a
// recovered GTC can reopen or release its hold, independently check the
// signed history from the first trade. Never install rows disputing zero.
fn verify_zero_spot_history(client: &Client, tracked: &Tracker, proof: &OrderEvidence) -> Result<()> {
    let terms = &tracked.order.terms;
    if client.scope.product != Product::Spot || terms.list_kind().is_some()
        || terms.approved.order_type != "LIMIT" || terms.approved.time_in_force.as_deref() != Some("GTC")
        || terms.approved.sor == Some(true) || !tracked.cumulative.is_zero()
        || proof.terminal.as_ref().is_some_and(|w| w.report.kind != Kind::Canceled) {
        return Ok(());
    }
    let native = tracked.native_id.ok_or_else(|| invalid("missing signed Spot identity"))?;
    let page = client.read_query(RequestSpec::trades(Product::Spot, &tracked.order.instrument, native, 0)?)?;
    let rows = page.as_array().ok_or_else(|| invalid("invalid Binance trade page"))?;
    if !rows.is_empty() {
        return Err(conflict("Binance Spot trade history contradicts zero cumulative execution"));
    }
    Ok(())
}

pub(super) fn more_history(tracked: &Tracker) -> bool {
    tracked.trade_cursor.is_some() || tracked.allocation_cursor.is_some() || tracked.allocation_scan_done
}

/// Cursor resets discard provisional trades, never the signed order total
/// or an already witnessed terminal. These constraints cannot prove a fill.
#[derive(Clone, Copy)]
struct SpotReadBound {
    minimum: Cash,
    terminal: Option<(Kind, Cash)>,
}

impl SpotReadBound {
    fn for_order(order: &OrderEntry) -> Self {
        let terminal = order.terminal_cumulative_qty.and_then(|amount| {
            let kind = match order.state {
                OrderState::Canceled => Kind::Canceled,
                OrderState::Expired => Kind::Expired,
                OrderState::Filled => Kind::Filled,
                OrderState::Rejected => Kind::Rejected,
                _ => return None,
            };
            Some((kind, amount))
        });
        Self {
            minimum: order.filled_qty.max(order.terminal_cumulative_qty.unwrap_or(Cash::ZERO)),
            terminal,
        }
    }

    fn observe(&mut self, amount: Qty, status: Option<(Kind, Qty)>) -> Result<()> {
        let cumulative = Cash::from(amount);
        if cumulative < self.minimum {
            return Err(conflict("signed Spot cumulative regressed after incomplete history"));
        }
        self.minimum = cumulative;
        let terminal = status.map(|(kind, qty)| (kind, Cash::from(qty)));
        if self.terminal.is_some() && self.terminal != terminal {
            return Err(conflict("signed Spot terminal changed after incomplete history"));
        }
        self.terminal = terminal;
        Ok(())
    }
}

/// On resume, keep the first Spot lookup behind the same proof as startup.
/// Yield after one page so a large history cannot monopolize a scheduler slot.
/// A failed attempt is discarded as a unit before another signed observation.
pub(super) struct InitialSpotRead {
    order: OrderEntry,
    reports: Vec<VenueReport>,
    bound: SpotReadBound,
    disputed_zero: bool,
}

impl InitialSpotRead {
    pub(super) fn for_order(order: &OrderEntry, tracker: &Tracker) -> Option<Box<Self>> {
        (order.product == Product::Spot && tracker.order.terms.list_kind().is_none())
            .then(|| Box::new(Self {
                order: order.clone(), reports: Vec::new(), bound: SpotReadBound::for_order(order),
                disputed_zero: false,
            }))
    }

    pub(super) fn poll(&mut self, client: &Client, tracked: &mut Tracker) -> Result<Option<Vec<VenueReport>>> {
        let read = client.poll(tracked, &mut self.reports);
        // The order GET can succeed even when myTrades or myAllocations
        // fails later in this same turn. Retain its constraints first.
        self.bound.observe(tracked.cumulative, tracked.terminal_status)?;
        read?;
        tracked.flush_confirmed_reports(&client.scope, &mut self.reports);
        if !tracked.complete() && !tracked.verified_spot_open() && more_history(tracked) {
            return Ok(None);
        }
        let proof = verified_evidence(&client.scope, &self.order, tracked, &self.reports, false, false)?;
        if let Err(error) = verify_zero_spot_history(client, tracked, &proof) {
            self.disputed_zero = matches!(error, EconError::Conflict { .. });
            return Err(error);
        }
        // A cold signed binding can suppress the tracker's first-ID ACK.
        // Only this fresh complete OPEN may acknowledge an unbound local ID.
        if proof.terminal.is_none() && self.order.venue_order_id.is_none() && tracked.cumulative.is_zero()
            && !self.reports.iter().any(|r| r.kind == Kind::Accepted) {
            self.reports.push(tracked.report(&client.scope, Kind::Accepted,
                jsonutil::now_ns(), "binance:reconciled-open"));
        }
        if proof.terminal.is_none() && self.order.filled_qty.is_positive()
            && (tracked.unknown_reported || matches!(self.order.state, OrderState::Unknown | OrderState::Acked)) {
            // Only this first complete, signed history has compared each native
            // fill with the replayed ledger. A normal identity ACK must not
            // replace that proof, even when the adapter was already bound.
            if self.order.venue_order_id.as_ref() != Some(&proof.venue_order_id)
                || self.reports.iter().any(|r| r.kind == Kind::Accepted) {
                return Err(conflict("unexpected Binance partial recovery identity or activation"));
            }
            if Cash::from(tracked.cumulative) == self.order.filled_qty {
                let mut ack = tracked.report(&client.scope, Kind::Accepted, jsonutil::now_ns(),
                    myrmeon_core::oms::RECOVERED_PARTIAL_OPEN);
                ack.price = Price::ZERO;
                self.reports.push(ack);
            }
            // A new verified execution itself restores PARTIALLY_FILLED.
            // Suppress the generic confirm_recovered_status ACK in both cases.
            tracked.unknown_reported = false;
        }
        Ok(Some(std::mem::take(&mut self.reports)))
    }

    pub(super) fn reset(&mut self, scope: &Scope, tracked: &mut Tracker) -> Result<()> {
        self.reports.clear();
        // As with a conflicting cold observation, require fresh recovery.
        // A later empty page must not silently erase a competing execution.
        if self.disputed_zero {
            return Err(conflict("disputed Binance zero execution requires cold recovery"));
        }
        let mut fresh = recovery_tracker(scope, &self.order)?;
        // Keep a signed native binding through a missing trade page.
        fresh.native_id = fresh.native_id.or(tracked.native_id);
        fresh.retain_rejection_constraints(tracked);
        fresh.unknown_reported = tracked.unknown_reported;
        *tracked = fresh;
        Ok(())
    }
}

// This is only a candidate. The independently enumerated history and direct
// lookup must still agree before and after checking the whole account.
fn indexed_open(tracked: &Tracker) -> Option<String> {
    if tracked.terminal || tracked.terminal_status.is_some()
        || tracked.cumulative != tracked.accounted || tracked.cumulative >= tracked.order.qty
        || tracked.needs_trade_page() || tracked.order.terms.close_position()
    { return None; }
    if let Some(kind) = tracked.order.terms.list_kind() {
        if !tracked.signed_list_open { return None; }
        return Some(format!("{}:{}", kind.tag(), tracked.list_id?));
    }
    if !tracked.signed_usdm_open { return None; }
    if tracked.order.terms.algo {
        Some(format!("algo:{}", tracked.algo_id?))
    } else {
        Some(tracked.native_id?.to_string())
    }
}

fn verified_evidence(
    scope: &Scope, order: &OrderEntry, tracked: &Tracker, reports: &[VenueReport],
    cold_recovery: bool, indexed: bool,
) -> Result<OrderEvidence> {
    let (venue_order_id, terminal) = if tracked.complete() {
        let witness = tracked.terminal_witness(scope, reports)?
            .ok_or_else(|| invalid("Binance recovery completed without terminal evidence"))?;
        (witness.report.venue_order_id.clone(), Some(witness))
    } else if tracked.verified_spot_open() {
        let id = tracked.native_id.ok_or_else(|| invalid("missing signed Spot identity"))?;
        (id.to_string(), None)
    } else if indexed {
        let id = indexed_open(tracked).ok_or_else(|| invalid("native indexed opening unverified"))?;
        if order.venue_order_id.as_ref() != Some(&id)
            || !matches!(order.state, OrderState::Acked | OrderState::PartiallyFilled)
            || order.filled_qty != Cash::from(tracked.cumulative)
            || tracked.order.terms.approved.price_match.is_some() && (tracked.working_price.is_none()
                || order.confirmed_working_price != tracked.working_price)
        {
            return Err(invalid("indexed open order differs from durable binding"));
        }
        (id, None)
    } else {
        return Err(invalid("Binance order status or execution history unresolved"));
    };
    if venue_order_id.is_empty() || order.venue_order_id.as_ref().is_some_and(|id| id != &venue_order_id) {
        return Err(conflict("Binance recovery order identity changed"));
    }
    let mut order_trades = BTreeMap::<String, VenueTrade>::new();
    for report in reports {
        if !matches!(report.kind, Kind::PartiallyFilled | Kind::Filled) {
            continue;
        }
        let native_trade_id = report
            .native_trade_id
            .clone()
            .ok_or_else(|| invalid("Binance recovery fill lacks a native trade id"))?;
        let trade = VenueTrade {
            claim_position: None,
            gross_quote: report.gross_quote,
            instrument: Some(report.instrument.clone()),
            fee_asset: Some(report.fee_asset.clone()),
            venue_order_id: report.venue_order_id.clone(),
            client_order_id: report.client_order_id.clone(),
            native_trade_id: native_trade_id.clone(),
            side: order.side,
            qty: report.qty,
            price: report.price,
            fee: report.fee,
            at_ns: report.time.ticks_ns,
        };
        if let Some(previous) = order_trades.get(&native_trade_id) {
            // A FULL order reply carries the order transaction time, then the
            // signed trade page re-emits the same trade with its native time and
            // (for Spot) gross quote. Keep that later, richer evidence; all
            // economic fields must still be identical.
            if previous.qty != trade.qty
                || previous.price != trade.price
                || previous.fee != trade.fee
                || previous.fee_asset != trade.fee_asset
                || previous.venue_order_id != trade.venue_order_id
                || previous.client_order_id != trade.client_order_id
                || previous.side != trade.side
            {
                return Err(conflict("conflicting Binance recovery fills"));
            }
        }
        order_trades.insert(native_trade_id, trade);
    }
    let mut cumulative = Qty::ZERO;
    for trade in order_trades.values() {
        if trade.venue_order_id != venue_order_id || trade.client_order_id != order.client_order_id.as_str()
            || trade.instrument.as_ref() != Some(&order.instrument) {
            return Err(conflict("Binance recovery fill identity mismatch"));
        }
        cumulative = cumulative.checked_add(trade.qty)?;
    }
    if cumulative != tracked.cumulative || cumulative != tracked.accounted
        || terminal.as_ref().is_some_and(|w| cumulative != w.cumulative_qty) {
        return Err(conflict("Binance recovery fills disagree with cumulative execution"));
    }
    if order.product == Product::Spot && tracked.order.terms.list_kind().is_none()
        && tracked.order.terms.approved.quote_order_qty.is_none()
        && cumulative == tracked.order.qty && terminal.as_ref().is_some_and(|w| w.report.kind != Kind::Filled) {
        return Err(conflict("Binance terminal reason conflicts with a fully executed Spot order"));
    }
    verify_booked_fills(order, &order_trades, cumulative, terminal.as_ref(), cold_recovery)?;

    // A trigger is distinct from both the parent ACK and the cumulative
    // terminal quantity. Preserve only the verified signed child's origQty.
    let activation = reports.iter().find(|r| r.kind == Kind::Accepted
        && r.provenance == "binance:close-child").cloned();
    if let Some(child) = &activation {
        if order.close_authority_ref.as_deref().is_none_or(|id| id.trim().is_empty())
            || child.venue_order_id != venue_order_id
            || child.client_order_id != order.client_order_id.as_str()
            || !child.qty.is_positive() || child.qty < cumulative
            || order.close_activation_qty.is_some_and(|qty| qty != Cash::from(child.qty)) {
            return Err(conflict("unverified or conflicting Binance close activation"));
        }
    } else if order.close_authority_ref.is_some() && !cumulative.is_zero() {
        return Err(invalid("missing Binance close activation"));
    }
    Ok(OrderEvidence {
        venue_order_id,
        trades: ordered_trades(order_trades.into_values()),
        terminal,
        activation,
    })
}

/// Signed history is a complete set, including already booked fills. An equal
/// cumulative amount cannot substitute one native fill for a different one.
fn verify_booked_fills(
    order: &OrderEntry,
    trades: &BTreeMap<String, VenueTrade>,
    cumulative: Qty,
    terminal: Option<&VenueTerminalWitness>,
    cold_recovery: bool,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut booked = Cash::ZERO;
    for fill in &order.fills {
        let Some(trade) = trades.get(&fill.native_trade_id) else {
            return Err(conflict("booked Binance fill missing from signed order history"));
        };
        if !seen.insert(&fill.native_trade_id)
            || fill.venue_order_id != trade.venue_order_id || fill.qty != Cash::from(trade.qty)
            || fill.price != trade.price || fill.fee != trade.fee
            || trade.fee_asset.as_ref() != Some(&fill.fee_asset)
            || fill.gross_quote.is_some_and(|amount| trade.gross_quote != Some(amount))
            || fill.trade_occurrence_ns.is_some_and(|ns| ns != trade.at_ns) {
            return Err(conflict("booked Binance fill differs from signed order history"));
        }
        booked = booked.checked_add(fill.qty)?;
    }
    let executed = Cash::from(cumulative);
    if booked != order.filled_qty || booked > executed {
        return Err(conflict("booked Binance quantity disagrees with signed order history"));
    }
    if let Some(witness) = terminal {
        let state = match witness.report.kind {
            Kind::Filled => OrderState::Filled,
            Kind::Canceled => OrderState::Canceled,
            Kind::Expired => OrderState::Expired,
            Kind::Rejected => OrderState::Rejected,
            _ => return Err(invalid("missing Binance terminal reason")),
        };
        if order.state.is_terminal() && order.state != state
            || order.terminal_cumulative_qty.is_some_and(|qty| qty != executed) {
            // The cold batch compares every claimant before recording a
            // bound dispute in Core. A monitor must never forward these
            // reports as a normal success or drop its existing guard.
            if cold_recovery && order.venue_order_id.is_some()
                && matches!(order.state, OrderState::Canceled | OrderState::Expired)
                && matches!(state, OrderState::Canceled | OrderState::Expired | OrderState::Filled)
            {
                return Ok(());
            }
            return Err(conflict("Binance terminal disagrees with recorded outcome"));
        }
        if state == OrderState::Rejected {
            if !order.accepts_verified_zero_rejection(&witness.report) {
                return Err(conflict("Binance rejection is not a verified zero-execution order"));
            }
        } else if !order.state.can_transition_to(state) {
            return Err(invalid("unresolved Binance terminal transition"));
        }
    } else if !order.is_open() || order.terminal_cumulative_qty.is_some()
        || !order.qty.checked_sub(executed)?.is_positive() {
        return Err(conflict("Binance OPEN disagrees with recorded order or remainder"));
    }
    Ok(())
}
