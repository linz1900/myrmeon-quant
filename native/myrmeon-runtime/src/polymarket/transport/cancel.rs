//! One DELETE and an independent, read-only check of a refused attempt.
use super::*;
use crate::gateway::CancelOutcome;
use crate::polymarket::wake::OrderWatch;
use myrmeon_core::{cancel::CancelIntent, event::TransportKind, ids::SendAttemptId};
use std::sync::Mutex;

const MAX_PAGES: usize = 2;
const MAX_TXS: usize = 2;
const READ_WINDOW: Duration = Duration::from_secs(5);

fn unproven() -> EconError {
    invalid("CLOB cancellation has no conclusive open observation")
}

pub(super) fn outcome(order: B256, response: crate::native_http::Response) -> io::Result<CancelOutcome> {
    let unknown = || io::Error::other("Polymarket cancellation outcome unknown");
    if response.status != 200
        || response.reused
        || order == B256::ZERO
        || response.body.as_object().is_none_or(|fields| fields.len() != 2)
    {
        return Err(unknown());
    }
    let id = format!("{order:#x}");
    let canceled = response
        .body
        .get("canceled")
        .and_then(Json::as_array)
        .ok_or_else(unknown)?;
    let refused = response
        .body
        .get("not_canceled")
        .and_then(Json::as_object)
        .ok_or_else(unknown)?;
    match canceled.as_slice() {
        [one] if one.as_str() == Some(&id) && refused.is_empty() => Ok(CancelOutcome::HandedOff),
        [] if refused.len() == 1
            && refused
                .get(&id)
                .and_then(Json::as_str)
                .is_some_and(|reason| !reason.trim().is_empty() && !reason.chars().any(char::is_control)) =>
        {
            Ok(CancelOutcome::Refused)
        }
        _ => Err(unknown()),
    }
}

// Only a live, fully covered resting monitor may corroborate a new lookup.
// Never hold this index over an HTTP, journal, hint or report operation.
#[derive(Default)]
pub(super) struct Monitors(Mutex<BTreeMap<B256, Vec<Cut>>>);

struct Cut {
    registration: Arc<()>,
    client_id: String,
    order: B256,
    qty: Option<Qty>,
    veto: bool,
    watch: Option<Arc<OrderWatch>>,
}

pub(super) struct Registration {
    client: Arc<Client>,
    metadata: B256,
    token: Arc<()>,
}

impl Registration {
    pub(super) fn new(client: &Arc<Client>, t: &Tracked, watch: Option<Arc<OrderWatch>>) -> Option<Self> {
        if !t.terms.kind.rests() {
            return None;
        }
        let token = Arc::new(());
        let mut active = client.cancel_monitors.0.lock().ok()?;
        active.entry(t.metadata).or_default().push(Cut {
            registration: token.clone(),
            client_id: t.client_id.clone(),
            order: t.order,
            qty: None,
            veto: false,
            watch,
        });
        Some(Self {
            client: client.clone(),
            metadata: t.metadata,
            token,
        })
    }

    fn update(&self, change: impl FnOnce(&mut Cut)) {
        if let Ok(mut active) = self.client.cancel_monitors.0.lock() {
            if let Some(cut) = active
                .get_mut(&self.metadata)
                .and_then(|rows| rows.iter_mut().find(|row| Arc::ptr_eq(&row.registration, &self.token)))
            {
                change(cut);
            }
        }
    }

    pub(super) fn begin(&self, order: B256) {
        self.update(|cut| {
            cut.qty = None;
            cut.veto |= cut.order != B256::ZERO && cut.order != order;
            cut.order = order;
        });
    }

    pub(super) fn finish(&self, bounds: &RestingConstraints, evidence: &QueryEvidence, complete: bool) {
        self.update(|cut| {
            cut.veto |= evidence.status_terminal || bounds.terminal.is_some();
            let qty = evidence.booked_qty;
            cut.qty = (complete
                && !cut.veto
                && bounds.required.is_empty()
                && evidence.qty == Some(qty)
                && bounds.highest == Some(qty))
            .then_some(qty);
        });
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut active) = self.client.cancel_monitors.0.lock() {
            if let Some(rows) = active.get_mut(&self.metadata) {
                rows.retain(|row| !Arc::ptr_eq(&row.registration, &self.token));
                if rows.is_empty() {
                    active.remove(&self.metadata);
                }
            }
        }
    }
}

impl Monitors {
    pub(super) fn confirmed_open(&self, t: &Tracked, qty: Qty) -> Result<Arc<()>> {
        let (token, watch) = {
            let active = self.0.lock().map_err(|_| unproven())?;
            let [cut] = active.get(&t.metadata).ok_or_else(unproven)?.as_slice() else {
                return Err(unproven());
            };
            if cut.order != t.order
                || cut.client_id != t.client_id
                || cut.qty != Some(qty)
                || cut.veto
                || active.values().flatten().any(|other| {
                    !Arc::ptr_eq(&cut.registration, &other.registration)
                        && (other.order == t.order || other.client_id == t.client_id)
                })
            {
                return Err(unproven());
            }
            (cut.registration.clone(), cut.watch.clone())
        };
        if watch.is_some_and(|watch| !watch.clear_for_cancel_observation()) {
            return Err(unproven());
        }
        Ok(token)
    }
}

impl Transport {
    pub(super) fn verify_refused_cancel(&self, intent: &CancelIntent) -> Result<Qty> {
        let deadline = Instant::now() + READ_WINDOW;
        let client = &self.client;
        let local = intent.original_order().ok_or_else(unproven)?;
        let target = intent.target();
        let id = intent.native_order_id().ok_or_else(unproven)?;
        let qty = myrmeon_core::ledger::cash_to_qty(local.filled_qty)?;
        if !self.credentials_allow_writes()
            || intent.account() != &client.account
            || target.venue != client.venue
            || target.product != Product::PredictionClaim
            || target.logical_order_id != local.id
            || target.client_order_id != local.client_order_id
            || target.venue != local.venue
            || target.instrument != local.instrument
            || target.product != local.product
            || target.side != local.side
            || target.price != local.price
            || target.qty != local.qty_as_qty()?
            || target.native_order != local.native_order
            || local.terminal_cumulative_qty.is_some()
            || local.venue_order_id.as_deref() != Some(id)
            || qty >= target.qty
            || !matches!(
                (local.state, qty.is_zero()),
                (OrderState::Acked, true) | (OrderState::PartiallyFilled, false)
            )
        {
            return Err(unproven());
        }
        let (t, accepted) = client.tracked_order(local)?;
        if !accepted || t.order == B256::ZERO || id != format!("{:#x}", t.order) || !t.terms.kind.rests() {
            return Err(unproven());
        }
        let monitor = client.cancel_monitors.confirmed_open(&t, qty)?;
        let first = client.cancel_open_row(&t, qty, deadline)?;
        let trades = client.cancel_history(&t, deadline)?;
        trades.verify(client, &t, local, qty, &first, deadline)?;
        if client.cancel_open_row(&t, qty, deadline)? != first
            || client.prepared_identity(t.metadata, &t.client_id, &t.claim.instrument)? != Some(t.order)
            || !Arc::ptr_eq(&monitor, &client.cancel_monitors.confirmed_open(&t, qty)?)
        {
            return Err(unproven());
        }
        client.cancel_time_left(deadline)?;
        Ok(qty)
    }
}

impl Client {
    pub(super) fn cancel_time_left(&self, deadline: Instant) -> Result<()> {
        if Instant::now() >= deadline || self.stopping.load(Ordering::Acquire) || self.rate_gate_remaining().is_some()
        {
            return Err(unproven());
        }
        Ok(())
    }

    fn cancel_read(&self, path: &str, deadline: Instant) -> Result<Json> {
        self.cancel_time_left(deadline)?;
        let body = self.cancel_read_raw(path)?;
        self.cancel_time_left(deadline)?;
        Ok(body)
    }

    fn cancel_read_raw(&self, path: &str) -> Result<Json> {
        if self.stopping.load(Ordering::Acquire) || self.rate_gate_remaining().is_some() {
            return Err(unproven());
        }
        let response = self.clob.cancel_get(path, now_ms()? / 1000).map_err(|_| unproven())?;
        if response.status == 429 {
            self.defer_clob_reads(response.retry_after);
        }
        if response.reused || response.status != 200 {
            return Err(unproven());
        }
        Ok(response.body)
    }

    fn cancel_open_row(&self, t: &Tracked, qty: Qty, deadline: Instant) -> Result<Json> {
        let row = self.cancel_read(&format!("/data/order/{:#x}", t.order), deadline)?;
        self.validate_cancel_open(t, qty, &row)?;
        Ok(row)
    }

    fn validate_cancel_open(&self, t: &Tracked, qty: Qty, row: &Json) -> Result<()> {
        row.config_fields(
            "cancel lookup",
            &[
                "id",
                "owner",
                "maker_address",
                "market",
                "asset_id",
                "side",
                "order_type",
                "original_size",
                "price",
                "expiration",
                "size_matched",
                "status",
                "associate_trades",
                "outcome",
                "created_at",
                "post_only",
            ],
        )?;
        if self.validate_order_state(t, row)? != (qty, OrderStatus::Open)
            || row.str_field("status")? != "LIVE"
            || row.str_field("expiration")? != t.terms.expiration_s.to_string()
            || t.terms.kind == OrderKind::Gtd && now_ms()? / 1000 >= t.terms.expiration_s
            || row.config_str("outcome")?.is_some_and(|s| s != t.claim.outcome)
            || row
                .config_bool("post_only")?
                .is_some_and(|flag| flag != t.terms.post_only)
            || row.config_int("created_at")?.is_some_and(|at| at <= 0)
        {
            return Err(unproven());
        }
        Ok(())
    }

    fn cancel_history(&self, t: &Tracked, deadline: Instant) -> Result<History> {
        let mut pages = Pages::default();
        let mut history = History::default();
        for _ in 0..MAX_PAGES {
            let page = self.cancel_read(&self.trade_page_url(&t.claim, &pages), deadline)?;
            history.page(self, t, &page)?;
            match page.str_field("next_cursor")? {
                "LTE=" => return Ok(history),
                c if pages.seen.insert(c.to_owned()) => {
                    pages.cursor = Some(c.to_owned());
                }
                _ => return Err(unproven()),
            }
        }
        Err(unproven())
    }
}

#[derive(Default)]
struct History {
    rows: BTreeSet<String>,
    matches: BTreeMap<B256, (String, Qty, Price)>,
}

impl History {
    fn page(&mut self, client: &Client, t: &Tracked, page: &Json) -> Result<()> {
        page.config_fields("cancel history", &["data", "next_cursor", "count", "limit"])?;
        let rows = array(page, "data")?;
        if page
            .config_int("count")?
            .is_some_and(|count| usize::try_from(count).ok() != Some(rows.len()))
            || page
                .config_int("limit")?
                .is_some_and(|limit| limit <= 0 || limit < rows.len() as i64)
        {
            return Err(unproven());
        }
        for row in rows {
            self.observe(row, client, t)?;
        }
        let next = page.str_field("next_cursor")?;
        if next.trim().is_empty() || next.len() > 1024 {
            return Err(unproven());
        }
        Ok(())
    }

    fn observe(&mut self, row: &Json, client: &Client, t: &Tracked) -> Result<()> {
        row.config_fields(
            "cancel trade",
            &[
                "id",
                "taker_order_id",
                "maker_orders",
                "transaction_hash",
                "market",
                "asset_id",
                "side",
                "size",
                "fee_rate_bps",
                "price",
                "status",
                "match_time",
                "last_update",
                "outcome",
                "outcome_index",
                "bucket_index",
                "owner",
                "maker_address",
                "trade_owner",
                "trader_side",
                "type",
            ],
        )?;
        let id = row.str_field("id")?;
        if id.trim().is_empty()
            || !self.rows.insert(id.to_owned())
            || row.config_str("market")?.is_some_and(|m| m != t.claim.condition)
        {
            return Err(unproven());
        }
        // A malformed or repeated counterparty ID could conceal this order.
        let taker = placement_hash(field(row, "taker_order_id")?).ok_or_else(unproven)?;
        let mut distinct = BTreeSet::from([taker]);
        let mut own = (taker == t.order).then_some((row, "size", "TAKER"));
        let makers = array(row, "maker_orders")?;
        if makers.is_empty() {
            return Err(unproven());
        }
        for leg in makers {
            leg.config_fields(
                "cancel maker",
                &[
                    "order_id",
                    "owner",
                    "maker_address",
                    "matched_amount",
                    "price",
                    "fee_rate_bps",
                    "asset_id",
                    "outcome",
                    "outcome_index",
                    "side",
                ],
            )?;
            let hash = placement_hash(field(leg, "order_id")?).ok_or_else(unproven)?;
            if !distinct.insert(hash) {
                return Err(unproven());
            }
            if hash == t.order {
                own = Some((leg, "matched_amount", "MAKER"));
            }
        }
        let Some((leg, amount, role)) = own else {
            return Ok(());
        };
        let tx = placement_hash(field(row, "transaction_hash")?).ok_or_else(unproven)?;
        let qty = Qty::parse(leg.str_field(amount)?)?;
        let price = Price::parse(leg.str_field("price")?)?;
        if !qty.is_positive()
            || qty > t.requested
            || !price.is_positive()
            || row.config_str("status")?.is_some_and(|s| s != "CONFIRMED")
            || row.config_str("trader_side")?.is_some_and(|s| s != role)
            || leg.config_str("owner")?.is_some_and(|s| s != client.clob.owner())
            || leg
                .config_str("maker_address")?
                .is_some_and(|s| s.parse::<Address>().ok() != Some(client.wallet.funder))
            || leg.config_str("asset_id")?.is_some_and(|s| s != t.claim.asset_id)
            || leg.config_str("outcome")?.is_some_and(|s| s != t.claim.outcome)
            || leg
                .config_int("outcome_index")?
                .is_some_and(|i| usize::try_from(i).ok() != Some(t.claim.outcome_index))
            || leg
                .config_str("side")?
                .is_some_and(|s| Side::parse(s).ok() != Some(t.side))
            || self.matches.len() >= MAX_TXS
            || self.matches.insert(tx, (id.to_owned(), qty, price)).is_some()
        {
            return Err(unproven());
        }
        Ok(())
    }

    fn associations(&self, local: &OrderEntry, row: &Json) -> Result<()> {
        if self.matches.len() != local.fills.len() {
            return Err(unproven());
        }
        if let Some(associations) = row.get("associate_trades") {
            let ids = associations.as_array().ok_or_else(unproven)?;
            let unique: BTreeSet<_> = ids.iter().filter_map(Json::as_str).collect();
            if ids.len() != self.matches.len()
                || unique.len() != ids.len()
                || self.matches.values().any(|(id, _, _)| !unique.contains(id.as_str()))
            {
                return Err(unproven());
            }
        }
        Ok(())
    }

    fn matching_receipt(&self, tx: B256, reports: &[(ChainPosition, VenueReport)]) -> bool {
        let [(_, report)] = reports else {
            return false;
        };
        self.matches
            .get(&tx)
            .is_some_and(|(_, amount, price)| report.qty == *amount && report.price == *price)
    }

    fn verify(
        &self,
        client: &Client,
        t: &Tracked,
        local: &OrderEntry,
        qty: Qty,
        row: &Json,
        deadline: Instant,
    ) -> Result<()> {
        self.associations(local, row)?;
        // One matching CLOB trade and one finalized order log per transaction.
        // More complex joins need full recovery. Reuse the partial monitor's
        // exact native ID, amount, gross, price, fee and asset comparison.
        let mut proof = ResumedPartial {
            order: Some(local.clone()),
            scanned: BTreeSet::new(),
            finalized: BTreeMap::new(),
        };
        let mut cache = WitnessCache {
            cancel_deadline: Some(deadline),
            ..Default::default()
        };
        for &tx in self.matches.keys() {
            let (true, mut reports) = client.finalized(t, tx, &mut cache)? else {
                return Err(unproven());
            };
            if !self.matching_receipt(tx, &reports) {
                return Err(unproven());
            }
            let (position, report) = reports.remove(0);
            proof.stage(position, report)?;
        }
        let matched = proof.verify(t, qty, OrderStatus::Open, &BTreeMap::new())?;
        if matched.len() != proof.finalized.len() {
            return Err(unproven());
        }
        Ok(())
    }
}

// Only the authenticated cold collector can construct this proof. The ordinary
// settlement pass consumes the same pages and receipts, even if retry proof
// drops out because they establish new fills, a terminal or an unsupported row.
pub(super) struct Cold {
    attempt: SendAttemptId,
    qty: Qty,
    first: Json,
    history: History,
    deadline: Instant,
}

impl Cold {
    pub(super) fn candidate(t: &Tracked, local: &OrderEntry) -> Option<Box<Self>> {
        if local.cancel_transport != Some(TransportKind::CancelRefused)
            || !t.terms.kind.rests()
            || t.order == B256::ZERO
            || local.venue_order_id.as_deref()? != format!("{:#x}", t.order)
            || local.terminal_cumulative_qty.is_some()
        {
            return None;
        }
        let qty = myrmeon_core::ledger::cash_to_qty(local.filled_qty).ok()?;
        if qty >= t.requested
            || !matches!(
                (local.state, qty.is_zero()),
                (OrderState::Acked, true) | (OrderState::PartiallyFilled, false)
            )
        {
            return None;
        }
        Some(Box::new(Self {
            attempt: local.cancel_attempt?,
            qty,
            first: Json::Null,
            history: History::default(),
            deadline: Instant::now() + READ_WINDOW,
        }))
    }

    pub(super) fn initial(cold: &mut Option<Box<Self>>, client: &Client, t: &Tracked) -> Result<(Qty, OrderStatus)> {
        let Some(cut) = cold else {
            return client.clob_order_state(t);
        };
        let first = client.cancel_read_raw(&format!("/data/order/{:#x}", t.order))?;
        let state = client.validate_order_state(t, &first)?;
        if state == (cut.qty, OrderStatus::Open)
            && client.cancel_time_left(cut.deadline).is_ok()
            && client.validate_cancel_open(t, cut.qty, &first).is_ok()
        {
            cut.first = first;
        } else {
            *cold = None;
        }
        Ok(state)
    }

    pub(super) fn page(cold: &mut Option<Box<Self>>, client: &Client, t: &Tracked, pages: &Pages) -> Result<Json> {
        let url = client.trade_page_url(&t.claim, pages);
        let Some(cut) = cold else {
            return client.clob_get(&url);
        };
        let page = client.cancel_read_raw(&url)?;
        if client.cancel_time_left(cut.deadline).is_err()
            || cut.history.page(client, t, &page).is_err()
            || pages.seen.len() + 1 >= MAX_PAGES && page.str_field("next_cursor") != Ok("LTE=")
        {
            *cold = None;
        }
        Ok(page)
    }

    pub(super) fn cache(cold: &mut Option<Box<Self>>, txs: &BTreeSet<B256>, local: &OrderEntry) -> WitnessCache {
        if cold.as_ref().is_some_and(|cut| {
            !cut.history.matches.keys().eq(txs.iter()) || cut.history.associations(local, &cut.first).is_err()
        }) {
            *cold = None;
        }
        WitnessCache {
            strict_recovery_rpc: cold.is_some(),
            ..Default::default()
        }
    }

    pub(super) fn receipt(&self, tx: B256, reports: &[(ChainPosition, VenueReport)]) -> bool {
        self.history.matching_receipt(tx, reports)
    }

    pub(super) fn confirm(
        &self,
        client: &Client,
        t: &Tracked,
        local: &OrderEntry,
        found: &RecoveredOrderEvidence,
        bounds: &mut RestingConstraints,
    ) -> Result<Option<SendAttemptId>> {
        if !found.open || found.verify_local(local).is_err() {
            return Ok(None);
        }
        let Ok(last) = client.cancel_read(&format!("/data/order/{:#x}", t.order), self.deadline) else {
            return Ok(None);
        };
        // Keep an independently observed terminal or higher floor for the
        // resumed monitor. Never publish the older OPEN as the current cut.
        if let Ok((qty, status)) = client.validate_order_state(t, &last) {
            if status != OrderStatus::Open || qty != self.qty {
                bounds.observe(qty, status)?;
                return Err(invalid("CLOB order changed during cancellation observation"));
            }
        }
        let proven = self.first == last
            && client.validate_cancel_open(t, self.qty, &last).is_ok()
            && client
                .prepared_identity(t.metadata, &t.client_id, &t.claim.instrument)
                .ok()
                == Some(Some(t.order))
            && client.cancel_time_left(self.deadline).is_ok();
        Ok(proven.then_some(self.attempt))
    }
}
