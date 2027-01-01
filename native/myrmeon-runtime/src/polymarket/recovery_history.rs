//! Bounded historical fill comparison. CLOB pages and wallet logs discover transactions.
//! Only canonical wallet logs supply fill IDs, economic amounts or ownership.
use super::*;
use crate::recovery::NativeRecoveryReport;
use crate::service::recovery_review::Failure;

type ReviewResult<T> = std::result::Result<T, Failure>;

#[path = "recovery_logs.rs"]
mod logs;

const MAX_FILLS: usize = 2_000;

fn gap() -> EconError {
    invalid("unverified prediction wallet history")
}

pub(super) fn unverified() -> Json {
    Json::object().set("status", Json::str("UNVERIFIED"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Fill {
    order: String,
    intent: String,
    instrument: InstrumentId,
    side: Side,
    qty: Cash,
    gross: Cash,
    price: Price,
    fee: Cash,
    position: Option<ClaimPosition>,
}

impl Fill {
    // A negative risk record can require exact re-association. The digest
    // never authorizes ownership, replaces a receipt or supplies FIFO order.
    fn identity(&self, id: &str) -> Digest {
        Digest::of_json(&Json::object()
            .set("trade", Json::str(id))
            .set("order", Json::str(&self.order))
            .set("intent", Json::str(&self.intent))
            .set("instrument", Json::str(self.instrument.as_str()))
            .set("side", Json::str(self.side.as_str()))
            .set("qty", Json::str(self.qty.to_string()))
            .set("price", Json::str(self.price.to_string()))
            .set("gross_pusd", Json::str(self.gross.to_string()))
            .set("fee_pusd", Json::str(self.fee.to_string())))
    }

    fn validate(&self, id: &str, price: Price) -> Result<()> {
        self.position.ok_or_else(gap)?.validate(id)?;
        if !self.qty.is_positive()
            || !self.gross.is_positive()
            || self.fee.is_negative()
            || price != execution_price(self.gross, self.qty)?
        {
            return Err(gap());
        }
        Ok(())
    }
}

/// The historical cash movement is a comparison constraint. It does not
/// supply native consideration. A finalized receipt must independently
/// give the exact same amount and execution price.
pub(crate) fn posted_amount(side: Side, fill: &myrmeon_core::oms::FillRecord) -> Result<Cash> {
    match fill.gross_quote {
        Some(amount) => Ok(amount),
        None => match side {
            Side::Buy => fill.price.mul_qty_ceil(fill.qty.to_qty()?),
            Side::Sell => fill.price.mul_qty_floor(fill.qty.to_qty()?),
        },
    }
}

fn trade_identity(id: &str) -> Option<&str> {
    let (tx, index) = id.strip_prefix("137:")?.split_once(':')?;
    native(tx).ok()?;
    (index.parse::<u64>().ok()?.to_string() == index).then_some(tx)
}

// A scan can encounter several finalized logs for one unposted order.
// Consume the *same* remaining liability across all transactions. No credit
// for proceeds or price improvement can move to another order.
struct Remaining {
    instrument: InstrumentId,
    side: Side,
    shares: Option<Cash>,
    principal: Option<Cash>,
    cash: Cash,
    fee_rate: Option<Bps>,
    unposted: BTreeSet<Digest>,
}

impl Remaining {
    fn for_order(order: &OrderEntry) -> Option<Self> {
        if !order.writer_started
            || !order.is_open() && !order.terminal_cumulative_qty.is_some_and(|qty| qty > order.filled_qty)
        {
            return None;
        }
        let shares = match (order.terminal_cumulative_qty, order.buy_budget) {
            (None, Some(_)) => None,
            (target, _) => Some(target.unwrap_or(order.qty).checked_sub(order.filled_qty).ok()?),
        };
        let principal = match order.buy_budget {
            Some(budget) => Some(budget.max_principal.checked_sub(order.spent_principal).ok()?),
            None => None,
        };
        Some(Self {
            instrument: order.instrument.clone(),
            side: order.side,
            shares: if order.side == Side::Sell { Some(shares?.min(order.reserved_qty)) } else { shares },
            principal,
            cash: order.reserved_cash,
            fee_rate: None,
            unposted: BTreeSet::new(),
        })
    }

    fn consume(&mut self, fill: &Fill) -> Result<()> {
        if self.instrument != fill.instrument || self.side != fill.side || fill.fee > fill.gross {
            return Err(gap());
        }
        if let Some(rate) = self.fee_rate {
            if fill.fee > fill.gross.fee_ceil(rate)? { return Err(gap()); }
        }
        if let Some(shares) = &mut self.shares {
            *shares = shares.checked_sub(fill.qty)?;
            if shares.is_negative() { return Err(gap()); }
        }
        if self.side == Side::Buy {
            if let Some(principal) = &mut self.principal {
                *principal = principal.checked_sub(fill.gross)?;
                if principal.is_negative() { return Err(gap()); }
            }
            self.cash = self.cash.checked_sub(fill.gross)?.checked_sub(fill.fee)?;
            if self.cash.is_negative() { return Err(gap()); }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Book {
    remaining: BTreeMap<String, Remaining>,
    orders: BTreeMap<String, String>,
    intents: BTreeSet<String>,
    fills: BTreeMap<String, Fill>,
    references: BTreeMap<String, String>,
    pub(crate) missing_position: usize,
    pub(crate) missing_gross: usize,
}

impl Book {
    fn bind(&mut self, id: &str, intent: &str) -> Result<()> {
        native(id)?;
        if self.orders.insert(id.to_owned(), intent.to_owned()).is_some_and(|s| s != intent) {
            return Err(gap());
        }
        Ok(())
    }

    pub(crate) fn snapshot(core: &EconomicCore) -> ReviewResult<Self> {
        let mut book = Self::from_orders(core.orders().map(|(_, order)| order))?;
        for hold in book.remaining.values_mut() {
            hold.fee_rate = core.instrument_fee_bps(&hold.instrument).ok();
        }
        Ok(book)
    }

    pub(super) fn from_orders<'a>(orders: impl Iterator<Item = &'a OrderEntry>) -> ReviewResult<Self> {
        let mut book = Self::default();
        let mut positions = BTreeSet::new();
        let mut blocks = BTreeMap::new();
        let mut transactions = BTreeMap::new();
        for (i, order) in orders.filter(|o| o.product == Product::PredictionClaim).enumerate() {
            let intent = format!("0x{}", order.id.hex());
            let problem = |code, field| Failure::read("LOCAL_HISTORY", code, field)
                .at("ORDER", format!("order-{}", i + 1)).local();
            if !book.intents.insert(intent.clone()) {
                return Err(problem("HISTORY_ID_COLLISION", "intent"));
            }
            if let Some(hold) = Remaining::for_order(order) {
                book.remaining.insert(intent.clone(), hold);
            }
            if let Some(id) = &order.venue_order_id {
                native(id).map_err(|_| problem("HISTORY_IDENTITY_CONFLICT", "venue_order_id"))?;
                book.bind(id, &intent).map_err(|_| problem("HISTORY_ID_COLLISION", "venue_order_id"))?;
            }
            for (j, fill) in order.fills.iter().enumerate() {
                let reference = format!("order-{}/fill-{}", i + 1, j + 1);
                let problem = |code, field| {
                    let issue = Failure::read("LOCAL_HISTORY", code, field)
                        .at("HISTORY", reference.clone()).local();
                    if matches!(field, "price" | "claim_position") {
                        issue.inventory(&order.instrument)
                    } else {
                        issue
                    }
                };
                if book.fills.len() >= MAX_FILLS {
                    return Err(problem("HISTORY_CAPACITY", "fills"));
                }
                if order.venue_order_id.as_deref() != Some(&fill.venue_order_id) {
                    return Err(problem("HISTORY_IDENTITY_CONFLICT", "venue_order_id"));
                }
                let id = &fill.native_trade_id;
                let tx = trade_identity(id).ok_or_else(|| problem("HISTORY_IDENTITY_CONFLICT", "native_trade_id"))?;
                if book.fills.contains_key(id) {
                    return Err(problem("HISTORY_ID_COLLISION", "native_trade_id"));
                }
                if fill.fee_asset.as_str() != "pUSD" {
                    return Err(problem("HISTORY_FEE_DENOMINATION", "fee_asset"));
                }
                if fill.fee.is_negative() {
                    return Err(problem("HISTORY_AMOUNT_INVALID", "fee"));
                }
                if !fill.qty.is_positive() {
                    return Err(problem("HISTORY_AMOUNT_INVALID", "qty"));
                }
                let gross = posted_amount(order.side, fill)
                    .map_err(|_| problem("HISTORY_AMOUNT_INVALID", "gross_quote"))?;
                if !gross.is_positive() {
                    return Err(problem("HISTORY_AMOUNT_INVALID", "gross_quote"));
                }
                if fill.gross_quote.is_some() && execution_price(gross, fill.qty) != Ok(fill.price) {
                    return Err(problem("HISTORY_PRICE_MISMATCH", "price"));
                }
                if let Some(at) = fill.claim_position {
                    at.validate(id).map_err(|_| problem("HISTORY_POSITION_INVALID", "claim_position"))?;
                    let block = (at.height, at.block_hash);
                    if !positions.insert((at.height, at.log_index))
                        || blocks.insert(at.height, at.block_hash).is_some_and(|old| old != at.block_hash)
                        || transactions.insert(tx, block).is_some_and(|old| old != block)
                    {
                        return Err(problem("HISTORY_POSITION_CONFLICT", "claim_position"));
                    }
                } else {
                    book.missing_position += 1;
                }
                book.missing_gross += usize::from(fill.gross_quote.is_none());
                book.references.insert(id.clone(), reference);
                book.fills.insert(id.clone(), Fill {
                    order: fill.venue_order_id.clone(),
                    intent: intent.clone(),
                    instrument: order.instrument.clone(),
                    side: order.side,
                    qty: fill.qty,
                    gross,
                    price: fill.price,
                    fee: fill.fee,
                    position: fill.claim_position,
                });
            }
        }
        Ok(book)
    }

    pub(crate) fn covers(&self, required: &BTreeSet<Digest>) -> bool {
        if required.is_empty() { return true; }
        let facts: BTreeSet<_> = self.fills.iter().map(|(id, fill)| fill.identity(id)).collect();
        required.is_subset(&facts)
    }

    pub(super) fn bind_reserved(&mut self, tracked: &Tracked) -> Result<()> {
        self.bind(&format!("{:#x}", tracked.order), &format!("{:#x}", tracked.metadata))
    }

    fn difference(&self, id: &str, local: &Fill, proof: &Fill) -> ReviewResult<()> {
        let (code, field) = if local.order != proof.order {
            ("HISTORY_IDENTITY_CONFLICT", "venue_order_id")
        } else if local.intent != proof.intent {
            ("HISTORY_IDENTITY_CONFLICT", "intent")
        } else if local.instrument != proof.instrument {
            ("HISTORY_IDENTITY_CONFLICT", "instrument")
        } else if local.side != proof.side {
            ("HISTORY_IDENTITY_CONFLICT", "side")
        } else if local.qty != proof.qty {
            ("HISTORY_AMOUNT_CONFLICT", "qty")
        } else if local.gross != proof.gross {
            ("HISTORY_AMOUNT_CONFLICT", "gross_quote")
        } else if local.price != proof.price {
            ("HISTORY_PRICE_MISMATCH", "price")
        } else if local.fee != proof.fee {
            ("HISTORY_AMOUNT_CONFLICT", "fee")
        } else if proof.position.is_none() || local.position.is_some() && local.position != proof.position {
            ("HISTORY_POSITION_CONFLICT", "claim_position")
        } else {
            return Ok(());
        };
        Err(self.receipt_failure(id, code, field))
    }

    fn receipt_failure(&self, id: &str, code: &'static str, field: &'static str) -> Failure {
        let issue = Failure::read("CHAIN_RECEIPTS", code, field);
        let issue = match self.references.get(id) {
            Some(reference) => issue.at("HISTORY", reference.clone()),
            None => issue,
        };
        if let Some(fill) = self.fills.get(id).filter(|_| matches!(field, "price" | "claim_position")) {
            issue.inventory(&fill.instrument)
        } else {
            issue
        }
    }

    // Direct recovery may have proved fills that are not in the prefix yet.
    // Never count an already booked fill twice or accept changed economics.
    fn with_direct(mut self, core: &EconomicCore, report: &NativeRecoveryReport) -> ReviewResult<Self> {
        let unavailable = || Failure::read("ORDER_BINDING", "ORDER_BINDING_UNVERIFIED", "fills");
        for row in &report.orders {
            let order = core
                .order_by_client_id(&row.client_order_id)
                .ok_or_else(unavailable)?;
            if !row.is_resolved() && row.venue_order_id.is_none() {
                // Its original intent still participates in collision checks.
                continue;
            }
            let id = row.venue_order_id.as_deref().ok_or_else(unavailable)?;
            if order
                .venue_order_id
                .as_deref()
                .is_some_and(|known| known != id)
            {
                return Err(unavailable());
            }
            self.bind(id, &format!("0x{}", order.id.hex())).map_err(|_| unavailable())?;
        }
        for fill in &report.evidence.trades {
            let order = core
                .order_by_client_id(&fill.client_order_id)
                .ok_or_else(unavailable)?;
            let intent = format!("0x{}", order.id.hex());
            if self.orders.get(&fill.venue_order_id) != Some(&intent)
                || fill.instrument.as_ref() != Some(&order.instrument)
                || fill.side != order.side
                || fill.fee_asset.as_ref().map(|a| a.as_str()) != Some("pUSD")
            {
                return Err(unavailable());
            }
            let value = Fill {
                order: fill.venue_order_id.clone(),
                intent,
                instrument: order.instrument.clone(),
                side: order.side,
                qty: Cash::from(fill.qty),
                gross: fill.gross_quote.ok_or_else(unavailable)?,
                price: fill.price,
                fee: fill.fee,
                position: fill.claim_position,
            };
            value.validate(&fill.native_trade_id, fill.price).map_err(|_| unavailable())?;
            if let Some(prior) = self.fills.get(&fill.native_trade_id) {
                self.difference(&fill.native_trade_id, prior, &value)?;
            } else if !self.remaining.get_mut(&value.intent).is_some_and(|hold| hold.consume(&value).is_ok()) {
                let mut issue = Failure::read("CHAIN_RECEIPTS", "HISTORY_AMOUNT_CONFLICT", "remaining_reserve");
                issue.external.insert(value.identity(&fill.native_trade_id));
                return Err(issue);
            }
            // A second verified view constrains the scan, never Core's ledger.
            self.fills.insert(fill.native_trade_id.clone(), value);
            if self.fills.len() > MAX_FILLS {
                return Err(unavailable());
            }
        }
        Ok(self)
    }

    fn compare(&mut self, id: &str, fill: Fill, token: &str) -> ReviewResult<Option<Json>> {
        if let Some(local) = self.fills.get(id) {
            self.difference(id, local, &fill)?;
            self.fills.remove(id);
            return Ok(None);
        }
        let binding = self.orders.get(&fill.order);
        if binding.is_some() || self.intents.contains(&fill.intent) {
            let mut hold = self.remaining.get_mut(&fill.intent);
            let (code, field) = if binding != Some(&fill.intent) {
                ("HISTORY_IDENTITY_CONFLICT", if binding.is_some() { "intent" } else { "venue_order_id" })
            } else if hold.as_ref().is_some_and(|h| h.instrument != fill.instrument || h.side != fill.side) {
                ("HISTORY_IDENTITY_CONFLICT", "order_terms")
            } else {
                if let Some(h) = hold.as_deref_mut() {
                    if h.consume(&fill).is_ok() {
                        // The original debit is still held. Wait for normal accounting.
                        h.unposted.insert(fill.identity(id));
                        return Err(Failure::read("CHAIN_RECEIPTS", "WALLET_EXECUTION_CONFLICT", "native_trade_id"));
                    }
                }
                ("HISTORY_AMOUNT_CONFLICT", "remaining_reserve")
            };
            // A different hash cannot spend this order's hold. Require the
            // exact negative fact to be covered before clearing the dispute.
            let mut issue = Failure::read("CHAIN_RECEIPTS", code, field);
            issue.external.insert(fill.identity(id));
            if code == "HISTORY_AMOUNT_CONFLICT" {
                if let Some(h) = hold {
                    // A later page cannot erase the earlier legs of an overrun.
                    issue.external.append(&mut h.unposted);
                }
            }
            return Err(issue);
        }
        Ok(Some(
            Json::object()
                .set("classification", Json::str("EXTERNAL"))
                .set("venue_order_id", Json::str(fill.order))
                .set("native_trade_id", Json::str(id))
                .set("asset_id", Json::str(token))
                .set("side", Json::str(fill.side.as_str()))
                .set("qty", Json::str(fill.qty.to_string()))
                .set("gross_pusd", Json::str(fill.gross.to_string()))
                .set("fee_pusd", Json::str(fill.fee.to_string())),
        ))
    }
}

#[derive(Default, PartialEq, Eq)]
struct Hints {
    quantities: BTreeMap<B256, BTreeMap<String, Cash>>,
    takers: BTreeSet<B256>,
    makers: BTreeSet<B256>,
}

impl Hints {
    // A trade may be repeated across pages. Sum each trade ID once per
    // native order, and compare with all of that order's receipt logs.
    fn record(&mut self, order: B256, id: &str, size: &str) -> Result<()> {
        let qty = Cash::from(Qty::parse(size)?);
        if !qty.is_positive() || id.is_empty() || id.len() > 256 {
            return Err(gap());
        }
        if self
            .quantities
            .entry(order)
            .or_default()
            .insert(id.to_owned(), qty)
            .is_some_and(|old| old != qty)
        {
            return Err(gap());
        }
        Ok(())
    }

    fn verify_quantity(&self, order: B256, fills: &[Json]) -> Result<()> {
        let listed = self
            .quantities
            .get(&order)
            .ok_or_else(gap)?
            .values()
            .try_fold(Cash::ZERO, |sum, row| sum.checked_add(*row))?;
        let actual = fills.iter().try_fold(Cash::ZERO, |sum, row| {
            sum.checked_add(amount(row, "shares_1e6")?)
        })?;
        if listed != actual {
            return Err(gap());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Discovery {
    pages: usize,
    rows: usize,
    bindings: BTreeMap<(B256, String), (B256, String)>,
    transactions: BTreeMap<B256, BTreeMap<String, Hints>>,
}

fn native(value: &str) -> Result<B256> {
    value
        .parse::<B256>()
        .ok()
        .filter(|id| *id != B256::ZERO && format!("{id:#x}") == value)
        .ok_or_else(gap)
}

impl Discovery {
    fn add(&mut self, row: &Json, condition: &str, wallet: Address) -> Result<()> {
        self.rows += 1;
        if self.rows > MAX_FILLS {
            return Err(invalid("trade row limit"));
        }
        if row.str_field("market")? != condition {
            return Err(gap());
        }
        let tx = native(row.str_field("transaction_hash")?)?;
        let hints = self
            .transactions
            .entry(tx)
            .or_default()
            .entry(condition.to_owned())
            .or_default();
        let taker = native(row.str_field("taker_order_id")?)?;
        let trade = row.str_field("id")?;
        let mut own = BTreeSet::new();
        let makers = array(row, "maker_orders")?;
        if makers.is_empty() || makers.len() > 128 {
            return Err(gap());
        }
        for maker in makers {
            let id = native(maker.str_field("order_id")?)?;
            if maker
                .str_field("maker_address")?
                .parse::<Address>()
                .map_err(|_| gap())?
                == wallet
            {
                if !own.insert(id) {
                    return Err(gap());
                }
                hints.record(id, trade, maker.str_field("matched_amount")?)?;
                hints.makers.insert(id);
            }
        }
        if !own.contains(&taker) {
            hints.record(taker, trade, row.str_field("size")?)?;
        }
        if own.is_empty() {
            hints.takers.insert(taker);
        }
        // A transaction can contain more than one order. A repeated trade
        // for one order cannot switch transactions or conditions.
        own.insert(taker);
        for order in own {
            let key = (order, trade.to_owned());
            let binding = (tx, condition.to_owned());
            if self
                .bindings
                .get(&key)
                .is_some_and(|prior| prior != &binding)
            {
                return Err(gap());
            }
            self.bindings.insert(key, binding);
            if self.bindings.len() > 2 * MAX_FILLS {
                return Err(invalid("trade row limit"));
            }
        }
        if self.transactions.len() > 128 {
            return Err(invalid("transaction limit"));
        }
        Ok(())
    }

    // This second query is independently paginated over the whole wallet.
    // A difference is a reason to reconcile, never an inferred zero fill.
    fn wallet(client: &Client) -> Result<Self> {
        let path = format!("/data/trades?maker_address={:#x}", client.wallet.funder);
        let mut all = Self::default();
        let rows = recovery_lookup::pages(&path, |url| client.clob_optional(url))?;
        for row in rows {
            all.add(&row, row.str_field("market")?, client.wallet.funder)?;
        }
        Ok(all)
    }

    fn agrees(&self, other: &Self) -> bool {
        self.bindings == other.bindings && self.transactions == other.transactions
    }

    fn scan(&mut self, client: &Client, claim: &OutcomeAsset) -> Result<()> {
        let mut pages = Pages::default();
        loop {
            self.pages += 1;
            if self.pages > 128 || pages.cursor.as_ref().is_some_and(|s| s.len() > 1024) {
                return Err(invalid("recovery trade page limit"));
            }
            if client.visit_trades(claim, &mut pages, |row| {
                self.add(row, &claim.condition, client.wallet.funder)
            })? {
                return Ok(());
            }
        }
    }
}
fn amount(row: &Json, key: &str) -> Result<Cash> {
    row.str_field(key)?
        .parse::<i128>()
        .ok()
        .filter(|n| *n >= 0)
        .and_then(|n| n.checked_mul(100))
        .map(Cash::from_raw)
        .ok_or_else(gap)
}

pub(super) struct Observation {
    pub(super) doc: Json,
    pub(super) unmatched: bool,
    pub(super) external: BTreeSet<Digest>,
    pub(super) disagreement: bool,
}

// The closed loopback parent supplies the original receipt commitments.
// A missing transaction in both query indexes still requires a canonical
// receipt. An entry in this map is never ownership or financial evidence.
#[cfg(feature = "controlled-claim-custody")]
fn retained_receipts(client: &Client) -> Result<BTreeMap<B256, Digest>> {
    let raw = std::env::var("MYRMEON_RV1_CLAIM_RECEIPTS").map_err(|_| gap())?;
    if raw.len() > 24576 {
        return Err(gap());
    }
    let doc = Json::parse(&raw)?;
    doc.config_fields("claim custody", &["schema", "account", "wallet", "receipts"])?;
    let entries = array(&doc, "receipts")?;
    if doc.str_field("schema")? != "controlled-polygon-receipts/1"
        || doc.str_field("account")? != client.account.as_str()
        || doc.str_field("wallet")? != format!("{:#x}", client.wallet.funder)
        || !(1..=128).contains(&entries.len())
    {
        return Err(gap());
    }
    let mut originals = BTreeMap::new();
    for row in entries {
        row.config_fields("original receipt", &["tx", "sha256"])?;
        let tx = native(row.str_field("tx")?)?;
        let pin = Digest::parse_hex(row.str_field("sha256")?)?;
        if pin == Digest::ZERO || originals.insert(tx, pin).is_some() {
            return Err(gap());
        }
    }
    Ok(originals)
}

// A restricted check cannot authorize a write. The Service must additionally
// prove unchanged holds, current ledger coverage and the request's own grant.
fn pinned_inventory(
    client: &Client,
    registry: &BTreeMap<(Address, String), OutcomeAsset>,
    height: u64,
) -> Result<Vec<alloy_primitives::U256>> {
    let mut balances = Vec::with_capacity(registry.len() + 1);
    let rpc = Polygon { agent: &client.rpc, url: &client.rpc_url };
    let block = format!("0x{height:x}");
    for claim in std::iter::once(None).chain(registry.values().map(Some)) {
        let path = match claim {
            None => client.wallet.balance_path("COLLATERAL", None),
            Some(c) => client.wallet.balance_path(c.route()?.allowance_asset, Some(&c.asset_id)),
        };
        let clob = client.clob_get(&path)?;
        let units = rpc.finalized_units(client.wallet, claim, &block)?;
        if clob.get("error").is_some() || clob.str_field("balance")? != units.to_string() {
            return Err(gap());
        }
        balances.push(units);
    }
    Ok(balances)
}

pub(super) fn page_failure(error: &EconError) -> Failure {
    let (code, field) = if error == &invalid("incomplete or repeated trade cursor")
        || error == &invalid("ORDER_LOOKUP_PAGING_UNVERIFIED")
    {
        ("TRADE_PAGES_INCOMPLETE", "next_cursor")
    } else if error == &invalid("recovery trade page limit") {
        ("WALLET_CAPACITY", "pages")
    } else if error == &invalid("trade row limit") {
        ("WALLET_CAPACITY", "trades")
    } else if error == &invalid("transaction limit") {
        ("WALLET_CAPACITY", "transactions")
    } else {
        ("WALLET_TRADES_UNVERIFIED", "trades")
    };
    Failure::read("TRADE_PAGES", code, field)
}

// The default conversion is confined to this receipt collection function.
// Discard provider errors at the boundary, including on early returns.
struct ReadFailure(Failure);
impl From<EconError> for ReadFailure {
    fn from(_: EconError) -> Self {
        Self(Failure::read("CHAIN_RECEIPTS", "WALLET_FILL_HISTORY_UNVERIFIED", "receipts"))
    }
}

impl From<Failure> for ReadFailure {
    fn from(issue: Failure) -> Self {
        Self(issue)
    }
}

pub(super) fn collect(client: &Client, book: Book, reserved_review: bool) -> ReviewResult<Observation> {
    let mut facts = BTreeSet::new();
    scan(client, book, reserved_review, &mut facts)
        .map_err(|issue| retain_facts(issue.0, facts))
}

// A later timeout, missing page or bounded late fill cannot undo a finalized
// external debit already witnessed in this scan.
fn retain_facts(mut issue: Failure, facts: BTreeSet<Digest>) -> Failure {
    if !facts.is_empty() {
        if issue.external.is_empty() {
            issue = Failure::read("CHAIN_RECEIPTS", "EXTERNAL_WALLET_FILL_UNRESOLVED", "fills");
        }
        issue.external.extend(facts);
    }
    issue
}

fn scan(client: &Client, mut book: Book, reserved_review: bool, external_facts: &mut BTreeSet<Digest>)
    -> std::result::Result<Observation, ReadFailure>
{
    let mut registry = BTreeMap::new();
    let mut conditions = BTreeMap::new();
    let mut exchanges = BTreeSet::new();
    {
        let rolling = client.rolling_claims.read().map_err(|_| gap())?;
        for (claim, _) in client.claims.values().chain(rolling.values()) {
            let exchange = claim
                .route()?
                .exchange
                .parse::<Address>()
                .map_err(|_| gap())?;
            exchanges.insert(exchange);
            if registry
                .insert((exchange, claim.asset_id.clone()), claim.clone())
                .is_some()
            {
                return Err(gap().into());
            }
            conditions
                .entry(claim.condition.clone())
                .or_insert_with(|| claim.clone());
        }
    }
    if conditions.is_empty() {
        return Err(gap().into());
    }
    let mut discovery = Discovery::default();
    for claim in conditions.values() {
        discovery.scan(client, claim).map_err(|error| page_failure(&error))?;
    }
    let wallet = client.wallet.funder;
    let mut cache = WitnessCache {
        strict_recovery_rpc: true,
        ..Default::default()
    };
    let mut window = logs::Window::begin(client, &exchanges, &mut cache,
        reserved_review && !cfg!(feature = "controlled-claim-custody"))
        .map_err(|_| Failure::read("CHAIN_RECEIPTS", "WALLET_LOGS_UNVERIFIED", "chain_logs"))?;
    // Only an explicitly unsupported log method can reach this branch.
    // Keep direct order verification, the entire registered trade index and
    // every finalized receipt. Neither index alone can stand in for the other.
    let wallet_scan = if !window.indexed() {
        let all = Discovery::wallet(client).map_err(|error| page_failure(&error))?;
        if !all.agrees(&discovery) {
            return Err(Failure::read("TRADE_PAGES", "WALLET_EXECUTION_CONFLICT", "trades").into());
        }
        let balances = pinned_inventory(client, &registry, window.height())
            .map_err(|_| Failure::read("OPEN_INVENTORY", "FUNDING_INVENTORY_UNVERIFIED", "funding_inventory"))?;
        Some((all, balances))
    } else {
        None
    };
    window.include(&mut discovery)?;
    #[cfg(feature = "controlled-claim-custody")]
    let originals = retained_receipts(client)?;
    #[cfg(feature = "controlled-claim-custody")]
    for tx in originals.keys() {
        discovery.transactions.entry(*tx).or_default();
    }
    if discovery.transactions.len() > 128 {
        return Err(Failure::read("CHAIN_RECEIPTS", "WALLET_CAPACITY", "transactions").into());
    }
    let mut positions = BTreeSet::new();
    let mut blocks = BTreeMap::new();
    let mut external = Vec::new();
    let mut late = None;
    let mut count = 0;
    let transactions = discovery.transactions.len();
    for (tx, mut hints) in discovery.transactions {
        let witness = client.witness(tx, &mut cache)?.ok_or_else(||
            Failure::read("CHAIN_RECEIPTS", "HISTORY_RECEIPT_MISSING", "receipts"))?;
        #[cfg(feature = "controlled-claim-custody")]
        let original_count = {
            if originals.get(&tx) != Some(&Digest::of_json(receipt::field(&witness, "receipt")?)) {
                return Err(gap().into());
            }
            positions.len()
        };
        // Each transaction appears exactly once. Keep only the shared chain
        // and finalized head instead of retaining every receipt and block.
        cache.by_tx.clear();
        let mut covered = BTreeSet::new();
        for (exchange, token, order) in
            receipt::wallet_candidates(tx, &witness, wallet, &exchanges)?
        {
            let claim = registry.get(&(exchange, token.clone())).ok_or_else(gap)?;
            let listed = hints
                .get_mut(&claim.condition)
                .filter(|h| h.quantities.contains_key(&order));
            let obs = receipt::observe(claim, wallet, order, tx, &witness)?;
            if obs.str_field("status")? != "FINALIZED_ORDER_FILL" {
                return Err(gap().into());
            }
            let in_trades = listed.is_some();
            for row in array(&obs, "fills")? {
                let id = row.str_field("native_trade_id")?;
                let (height, log_index) = chain_position(&obs, row)?;
                let hash = Digest::parse_hex(
                    obs.str_field("block_hash")?
                        .strip_prefix("0x")
                        .ok_or_else(gap)?,
                )?;
                let position = ClaimPosition {
                    height,
                    log_index,
                    block_hash: hash,
                };
                position.validate(id)?;
                if !positions.insert((height, log_index))
                    || blocks.insert(height, hash).is_some_and(|old| old != hash)
                {
                    return Err(book.receipt_failure(id, "HISTORY_POSITION_CONFLICT", "claim_position").into());
                }
                if positions.len() > MAX_FILLS {
                    return Err(Failure::read("CHAIN_RECEIPTS", "WALLET_CAPACITY", "fills").into());
                }
                let qty = amount(row, "shares_1e6")?;
                let gross = amount(row, "gross_pusd_1e6")?;
                let fill = Fill {
                    order: format!("{order:#x}"),
                    intent: row.str_field("metadata")?.into(),
                    instrument: claim.instrument.clone(),
                    side: Side::parse(row.str_field("side")?)?,
                    qty,
                    gross,
                    price: execution_price(gross, qty)?,
                    fee: amount(row, "fee_pusd_1e6")?,
                    position: Some(position),
                };
                window.check(tx, position, &witness, in_trades)?;
                let identity = (!book.fills.contains_key(id)).then(|| fill.identity(id));
                match book.compare(id, fill, &token) {
                    Ok(Some(detail)) => {
                        external_facts.insert(identity.ok_or_else(gap)?);
                        count += 1;
                        if external.len() < 32 {
                            external.push(detail);
                        }
                    }
                    Ok(None) => (),
                    // Keep scanning. A later log may exceed this same reserve.
                    Err(issue) if issue.code == "WALLET_EXECUTION_CONFLICT" => late = Some(issue),
                    Err(issue) => return Err(issue.into()),
                }
            }
            if let Some(hint) = listed {
                hint.verify_quantity(order, array(&obs, "fills")?)?;
                hint.makers.remove(&order);
                hint.takers.remove(&order);
                covered.insert(claim.condition.clone());
            }
        }
        #[cfg(feature = "controlled-claim-custody")]
        if positions.len() == original_count {
            return Err(gap().into());
        }
        if hints.len() != covered.len()
            || hints
                .values()
                .any(|h| !h.makers.is_empty() || !h.takers.is_empty())
        {
            return Err(gap().into());
        }
    }
    if let Some(id) = book.fills.keys().next() {
        return Err(book.receipt_failure(id, "HISTORY_RECEIPT_MISSING", "native_trade_id").into());
    }
    let status = if let Some((previous, balances)) = wallet_scan {
        let current = Discovery::wallet(client).map_err(|error| page_failure(&error))?;
        if !previous.agrees(&current) {
            return Err(Failure::read("FINAL_REVALIDATION", "WALLET_EXECUTION_CONFLICT", "trades").into());
        }
        let latest = pinned_inventory(client, &registry, window.height())
            .map_err(|_| Failure::read("FINAL_REVALIDATION", "FUNDING_INVENTORY_UNVERIFIED", "funding_inventory"))?;
        if latest != balances {
            return Err(Failure::read("FINAL_REVALIDATION", "FUNDING_INVENTORY_UNVERIFIED", "funding_inventory").into());
        }
        "RESERVED_REVIEW_ONLY"
    } else {
        "OBSERVED"
    };
    let (chain_check, disagreement) = window.finish(client, &exchanges)
        .map_err(|_| Failure::read("FINAL_REVALIDATION", "WALLET_LOGS_UNVERIFIED", "chain_logs"))?;
    if let Some(issue) = late {
        return Err(issue.into());
    }
    let doc = Json::object()
        .set("chain_check", chain_check)
        .set("status", Json::str(status))
        .set("scope", Json::str("REGISTERED_CONDITIONS"))
        .set("condition_count", Json::int(conditions.len() as i64))
        .set("page_count", Json::int(discovery.pages as i64))
        .set("transaction_count", Json::int(transactions as i64))
        .set("fill_count", Json::int(positions.len() as i64))
        .set("legacy_missing_position", Json::int(book.missing_position as i64))
        .set("legacy_missing_gross", Json::int(book.missing_gross as i64))
        .set("external_count", Json::int(count))
        .set("details_truncated", Json::Bool(count > 32))
        .set("external_fills", Json::array(external));
    Ok(Observation {
        doc,
        unmatched: count > 0,
        external: std::mem::take(external_facts),
        disagreement,
    })
}

pub(super) fn observe(client: &Client, core: &EconomicCore, report: &mut NativeRecoveryReport,
    scoped_recovery: bool) {
    // Retain any contradiction already observed locally or on a direct read.
    // A scoped UNKNOWN cannot finish restoration. Do not make it wait for a
    // second, wallet-wide remote sweep before its current-resource review.
    let book = Book::snapshot(core).and_then(|book| book.with_direct(core, report));
    if scoped_recovery && report.orders.iter().any(|row|
        row.state == crate::recovery::RecoveryOrderState::Unknown)
    {
        if let Ok(book) = &book {
            report.issues.push("WALLET_FILL_HISTORY_UNVERIFIED".into());
            report.wallet_fill_history = Some(unverified()
                .set("deferred", Json::Bool(true))
                .set("legacy_missing_position", Json::int(book.missing_position as i64))
                .set("legacy_missing_gross", Json::int(book.missing_gross as i64)));
            return;
        }
    }
    let result = book.and_then(|book| collect(client, book, false));
    report.wallet_fill_history = Some(match result {
        Ok(obs) => {
            if obs.unmatched {
                report.issues.push("EXTERNAL_WALLET_FILL_UNRESOLVED".into());
            }
            if obs.disagreement {
                report.issues.push("WALLET_FILL_INDEX_DISAGREEMENT".into());
            }
            obs.doc
        }
        Err(failure) => {
            if !failure.external.is_empty() {
                report.issues.push("EXTERNAL_WALLET_FILL_UNRESOLVED".into());
            }
            report.issues.push("WALLET_FILL_HISTORY_UNVERIFIED".into());
            failure.project(unverified())
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Fill {
        Fill {
            order: format!("0x{:064x}", 123),
            intent: format!("0x{:064x}", 234),
            instrument: InstrumentId::new("pm.test").unwrap(),
            side: Side::Buy,
            qty: Cash::parse("4").unwrap(),
            gross: Cash::parse("2").unwrap(),
            price: Price::parse("0.50").unwrap(),
            fee: Cash::parse("0.08").unwrap(),
            position: Some(ClaimPosition {
                height: 9,
                log_index: 1,
                block_hash: Digest::parse_hex(&"11".repeat(32)).unwrap(),
            }),
        }
    }

    #[test]
    fn wallet_history_external_fact_cannot_be_retired_by_disappearance_or_different_economics() {
        let id = format!("137:0x{}:1", "ab".repeat(32));
        let required = BTreeSet::from([row().identity(&id)]);
        let mut book = Book::default();
        assert!(book.covers(&BTreeSet::new()));
        assert!(!book.covers(&required));
        book.fills.insert(id.clone(), Fill { fee: Cash::ZERO, ..row() });
        assert!(!book.covers(&required));
        book.fills.insert(id.clone(), Fill { intent: "other".into(), ..row() });
        assert!(!book.covers(&required));
        book.fills.insert(id.clone(), Fill { position: None, ..row() });
        assert!(book.covers(&required));
        assert!(book.compare(&id, row(), "512").unwrap().is_none());
        assert!(book.fills.is_empty());
    }

    #[test]
    fn wallet_history_retained_order_bounds_and_finalized_cross_bindings() {
        use myrmeon_core::ids::{ClientOrderId, LogicalOrderId, StrategyId};
        let fill = row();
        let mut order = OrderEntry::install(
            LogicalOrderId(Digest::parse_hex(&fill.intent[2..]).unwrap()),
            ClientOrderId::new("desk", 1).unwrap(), StrategyId::new("desk-tickets").unwrap(),
            VenueId::new("polymarket").unwrap(), fill.instrument.clone(),
            Product::PredictionClaim, Side::Buy, fill.price,
            Cash::parse("10").unwrap(), Cash::parse("5").unwrap(), Cash::ZERO, 0, 1, 1,
        );
        order.writer_started = true;
        order.venue_order_id = Some(fill.order.clone());
        order.state = OrderState::Unknown;
        let book = |entry: &OrderEntry| Book::from_orders(std::iter::once(entry)).unwrap();
        let mut scan = book(&order);
        for id in ["a", "b"] {
            let issue = scan.compare(id, row(), "512").unwrap_err();
            assert_eq!(issue.code, "WALLET_EXECUTION_CONFLICT");
            assert!(issue.external.is_empty());
        }
        let extra = scan.compare("c", row(), "512").unwrap_err();
        assert_eq!(extra.code, "HISTORY_AMOUNT_CONFLICT");
        assert_eq!(extra.external, BTreeSet::from([
            fill.identity("a"), fill.identity("b"), fill.identity("c")
        ]));
        for different in [
            Fill { intent: format!("0x{:064x}", 987), ..row() },
            Fill { order: format!("0x{:064x}", 987), ..row() },
            Fill { side: Side::Sell, ..row() },
            Fill { instrument: InstrumentId::new("pm.other").unwrap(), ..row() },
        ] {
            let identity = different.identity("x");
            let issue = book(&order).compare("x", different, "512").unwrap_err();
            assert_eq!(issue.code, "HISTORY_IDENTITY_CONFLICT");
            assert!(issue.external.contains(&identity));
        }
        order.reserved_cash = fill.gross; // principal alone cannot cover the fee
        assert_eq!(book(&order).compare("x", row(), "512").unwrap_err().code, "HISTORY_AMOUNT_CONFLICT");
        order.state = OrderState::Filled;
        order.reserved_cash = Cash::ZERO;
        order.terminal_cumulative_qty = Some(order.qty);
        order.filled_qty = order.qty;
        assert_eq!(book(&order).compare("x", row(), "512").unwrap_err().code, "HISTORY_AMOUNT_CONFLICT");
    }

    #[test]
    fn wallet_history_retains_finalized_external_facts_across_partial_scan_failure() {
        let prior = row().identity("first");
        let later = row().identity("second");
        let page = Failure::read("TRADE_PAGES", "WALLET_EXECUTION_CONFLICT", "trades");
        assert_eq!(retain_facts(page.clone(), BTreeSet::new()), page);
        let issue = retain_facts(page, BTreeSet::from([prior]));
        assert_eq!(issue.code, "EXTERNAL_WALLET_FILL_UNRESOLVED");
        assert_eq!(issue.external, BTreeSet::from([prior]));
        let mut collision = Failure::read("CHAIN_RECEIPTS", "HISTORY_IDENTITY_CONFLICT", "intent");
        collision.external.insert(later);
        let issue = retain_facts(collision, BTreeSet::from([prior]));
        assert_eq!(issue.code, "HISTORY_IDENTITY_CONFLICT");
        assert_eq!(issue.external, BTreeSet::from([prior, later]));
    }

    #[test]
    fn wallet_history_rejects_changed_fill_and_ambiguous_external_identity() {
        let local = row();
        let id = format!("137:0x{}:1", "ab".repeat(32));
        assert!(local.validate(&id, Price::parse("0.50").unwrap()).is_ok());
        assert!(local
            .validate(&id, Price::parse("0.50000001").unwrap())
            .is_err());
        let book = || {
            let mut book = Book::default();
            book.bind(&local.order, &local.intent).unwrap();
            book.intents.insert(local.intent.clone());
            book.fills.insert(id.clone(), local.clone());
            book
        };
        assert!(book().compare(&id, local.clone(), "512").unwrap().is_none());
        for mismatch in [
            Fill {
                fee: Cash::ZERO,
                ..row()
            },
            Fill {
                qty: Cash::parse("4.000001").unwrap(),
                ..row()
            },
            Fill {
                gross: Cash::parse("2.000001").unwrap(),
                ..row()
            },
            Fill {
                position: Some(ClaimPosition {
                    height: 10,
                    ..local.position.unwrap()
                }),
                ..row()
            },
            Fill {
                side: Side::Sell,
                ..row()
            },
            Fill {
                order: format!("0x{:064x}", 999),
                ..row()
            },
            Fill {
                intent: format!("0x{:064x}", 998),
                ..row()
            },
        ] {
            assert!(book().compare(&id, mismatch, "512").is_err());
        }
        assert!(book().compare("different", row(), "512").is_err());
        let other = Fill {
            order: format!("0x{:064x}", 456),
            ..row()
        };
        assert!(book().compare("different", other.clone(), "512").is_err());
        let foreign = Fill {
            intent: format!("0x{:064x}", 789),
            ..other
        };
        let detail = book()
            .compare("different", foreign, "512")
            .unwrap()
            .unwrap();
        assert_eq!(detail.str_field("fee_pusd").unwrap(), "0.08");
        assert_eq!(detail.str_field("classification").unwrap(), "EXTERNAL");
    }

    #[test]
    fn wallet_history_checks_total_across_logs_and_duplicate_trade_pages() {
        let order = B256::from([5u8; 32]);
        let mut hint = Hints::default();
        hint.record(order, "t1", "1.25").unwrap();
        hint.record(order, "t1", "1.2500").unwrap();
        let row = |s: &str| Json::object().set("shares_1e6", Json::str(s));
        let fills = [row("1250000"), row("2750000")];
        assert!(hint.verify_quantity(order, &fills).is_err());
        hint.record(order, "t2", "2.75").unwrap();
        hint.verify_quantity(order, &fills).unwrap();
        hint.verify_quantity(order, &[row("4000000")]).unwrap();
        assert!(hint.verify_quantity(order, &[row("3999999")]).is_err());
        assert!(hint.record(order, "t1", "1.250001").is_err());
    }

    #[test]
    fn wallet_history_distinguishes_wallet_roles_and_repeated_transaction_hints() {
        let wallet = Address::from([3u8; 20]);
        let tx = B256::from([4u8; 32]);
        let maker = B256::from([5u8; 32]);
        let taker = B256::from([6u8; 32]);
        let trade = |owner: Address| {
            Json::object()
                .set("market", Json::str("claim"))
                .set("id", Json::str("t1"))
                .set("size", Json::str("4"))
                .set("transaction_hash", Json::str(format!("{tx:#x}")))
                .set("taker_order_id", Json::str(format!("{taker:#x}")))
                .set(
                    "maker_orders",
                    Json::array(vec![Json::object()
                        .set("order_id", Json::str(format!("{maker:#x}")))
                        .set("matched_amount", Json::str("4"))
                        .set("maker_address", Json::str(format!("{owner:#x}")))]),
                )
        };
        let mut scan = Discovery::default();
        for _ in 0..2 {
            scan.add(&trade(wallet), "claim", wallet).unwrap();
        }
        let hints = &scan.transactions[&tx]["claim"];
        assert_eq!(hints.makers, BTreeSet::from([maker]));
        assert!(hints.takers.is_empty());
        scan.add(&trade(Address::from([7u8; 20])), "claim", wallet)
            .unwrap();
        assert_eq!(
            scan.transactions[&tx]["claim"].takers,
            BTreeSet::from([taker])
        );
        assert!(scan.add(&trade(wallet), "other", wallet).is_err());
        let conflicting = trade(wallet).set(
            "transaction_hash",
            Json::str(format!("{:#x}", B256::from([9u8; 32]))),
        );
        assert!(scan.add(&conflicting, "claim", wallet).is_err());
        let moved = trade(wallet).set("market", Json::str("other"));
        assert!(scan.add(&moved, "other", wallet).is_err());
        let separate = conflicting.set("id", Json::str("t2"));
        scan.add(&separate, "claim", wallet).unwrap();
        for hash in ["", "0x00", &format!("{:#x}", B256::ZERO)] {
            assert!(scan
                .add(
                    &trade(wallet).set("transaction_hash", Json::str(hash)),
                    "claim",
                    wallet
                )
                .is_err());
        }
        assert!(amount(
            &Json::object().set("fee", Json::str(i128::MAX.to_string())),
            "fee"
        )
        .is_err());
    }
}
