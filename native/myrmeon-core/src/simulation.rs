//! Shared simulated matching and venue engine (REP04 / S6.2).
//!
//! The same `match_ioc` module is used by the in-process Backtest engine and by the
//! independent Paper venue process. The venue keeps its own ledger and trade ids; Myrmeon
//! never accepts a self-reported fill as truth.

use crate::error::{EconError, Result};
use crate::event::{Level, SpotFeePolicy, VenueReport, VenueReportKind};
use crate::fixed::{Bps, Cash, Price, Qty};
use crate::ids::{
    AccountId, AssetId, ClientOrderId, InstrumentId, LogicalOrderId, Product, Side, StrategyId,
    VenueId,
};
use crate::ledger::{AssetLedger, DomainLedger};
use crate::time::LogicalTime;

mod fees;
pub use fees::{prediction_taker_fee, simulated_fee_policy, FeeSchedule};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchFill {
    pub principal: Cash,
    pub qty: Qty,
    pub price: Price,
    pub fee: Cash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchStatus {
    Filled,
    PartiallyFilled,
    ZeroFilled,
    Rejected,
}

impl MatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchStatus::Filled => "FILLED",
            MatchStatus::PartiallyFilled => "PARTIALLY_FILLED",
            MatchStatus::ZeroFilled => "ZERO_FILLED",
            MatchStatus::Rejected => "REJECTED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchOutcome {
    pub status: MatchStatus,
    pub fills: Vec<MatchFill>,
    pub reject_reason: Option<&'static str>,
}

impl MatchOutcome {
    pub fn filled_qty(&self) -> Result<Qty> {
        // Wide accumulation: the sum of individually legal fills is not itself guaranteed
        // to fit the quantity width, so it is checked rather than wrapped.
        let mut total: u128 = 0;
        for fill in &self.fills {
            total = total
                .checked_add(u128::from(fill.qty.raw()))
                .ok_or(EconError::Overflow("filled quantity total"))?;
        }
        let raw = u64::try_from(total).map_err(|_| EconError::Overflow("filled quantity total"))?;
        Ok(Qty::from_raw(raw))
    }
    pub fn fee_total(&self) -> Cash {
        self.fills
            .iter()
            .fold(Cash::ZERO, |acc, f| acc.checked_add(f.fee).unwrap_or(acc))
    }
}

/// Match an IOC order against a snapshot book, consuming depth in order.
///
/// The book must be validated (sorted, non-crossed). Fills never exceed visible depth.
pub fn match_ioc(
    side: Side,
    limit: Price,
    qty: Qty,
    bids: &[Level],
    asks: &[Level],
    fees: &FeeSchedule,
) -> Result<MatchOutcome> {
    if !qty.is_positive() {
        return Err(EconError::InvalidInput("quantity must be positive".into()));
    }
    if !limit.is_positive() {
        return Err(EconError::InvalidInput("limit price must be positive".into()));
    }
    let mut remaining = qty;
    let mut fills = Vec::new();
    let levels = match side {
        Side::Buy => asks,
        Side::Sell => bids,
    };
    for level in levels {
        if remaining.is_zero() {
            break;
        }
        let crosses = match side {
            Side::Buy => level.price <= limit,
            Side::Sell => level.price >= limit,
        };
        if !crosses {
            break;
        }
        let take = level.qty.min(remaining);
        if !take.is_positive() {
            continue;
        }
        let notional = level.price.mul_qty_floor(take)?;
        // A positive fill needs representable consideration. Do not skip an
        // unconsumed level to buy or sell at a worse price.
        if notional.is_zero() { break; }
        let fee = fees.notional_fee(notional)?;
        fills.push(MatchFill {
            principal: notional,
            qty: take,
            price: level.price,
            fee,
        });
        remaining = remaining.checked_sub(take)?;
    }
    if fills.is_empty() {
        // An IOC that cannot trade is terminal with zero fill, not an error.
        return Ok(MatchOutcome {
            status: MatchStatus::ZeroFilled,
            fills,
            reject_reason: Some("NO_LIQUIDITY"),
        });
    }
    Ok(MatchOutcome {
        status: if remaining.is_zero() {
            MatchStatus::Filled
        } else {
            MatchStatus::PartiallyFilled
        },
        fills,
        reject_reason: None,
    })
}

/// Continuous absolute-size model. A new absolute image changes each price by the
/// observed difference. A removed price loses its history; reappearance starts at its
/// new size. Only an explicitly identified discontinuity establishes a fresh baseline.
pub const LIQUIDITY_MODEL: &str = "myrmeon-sim-continuous-depth/1";

#[derive(Debug, Clone, Default)]
struct LiquiditySide {
    displayed: Vec<Level>,
    remaining: Vec<Level>,
}

impl LiquiditySide {
    fn update(&mut self, levels: &[Level], bids: bool) -> Result<()> {
        if self.displayed == levels {
            return Ok(());
        }
        let mut old = 0;
        let mut remaining = Vec::with_capacity(levels.len());
        for level in levels {
            while old < self.displayed.len() && (if bids {
                self.displayed[old].price > level.price
            } else {
                self.displayed[old].price < level.price
            }) {
                old += 1;
            }
            let consumed = if self.displayed.get(old).is_some_and(|prior| prior.price == level.price) {
                // Invariant: a price can never have consumed more than it displayed.
                // A violation is a defect in the model, not a business clamp.
                self.displayed[old]
                    .qty
                    .raw()
                    .checked_sub(self.remaining[old].qty.raw())
                    .ok_or(EconError::Conflict {
                        what: "simulated depth consumed beyond its displayed size",
                    })?
            } else {
                0
            };
            // Business clamp: a fresh absolute image may be smaller than the amount
            // already consumed from that price, in which case nothing is left to rest.
            let rest = level.qty.raw().checked_sub(consumed).unwrap_or(0);
            remaining.push(Level { price: level.price, qty: Qty::from_raw(rest) });
        }
        self.displayed = levels.to_vec();
        self.remaining = remaining;
        Ok(())
    }
}

/// One public liquidity pool per venue, product and instrument within a simulation.
#[derive(Debug, Clone, Default)]
pub struct SimulatedBook {
    bids: LiquiditySide,
    asks: LiquiditySide,
}

impl SimulatedBook {
    pub fn best_remaining_price(&self, taker_side: Side) -> Option<Price> {
        match taker_side {
            Side::Buy => self.asks.remaining.iter().find(|l| !l.qty.is_zero()),
            Side::Sell => self.bids.remaining.iter().find(|l| !l.qty.is_zero()),
        }.map(|level| level.price)
    }

    pub fn observe(&mut self, bids: &[Level], asks: &[Level]) -> Result<()> {
        validate_book(bids, asks)?;
        self.bids.update(bids, true)?;
        self.asks.update(asks, false)?;
        Ok(())
    }

    fn quote_ioc(&self, side: Side, limit: Price, qty: Qty, fees: &FeeSchedule) -> Result<MatchOutcome> {
        match_ioc(side, limit, qty, &self.bids.remaining, &self.asks.remaining, fees)
    }

    // Budget FAK matching walks the same remaining ask ladder as share IOC. Both collateral
    // and inventory have six native decimals. Fee rounding is charged on each actual fill.
    fn quote_budget(&self,limit:Price,b:crate::event::BuyBudget,fees:&FeeSchedule)->Result<MatchOutcome> {
        self.quote_budget_inner(limit, b, fees, None)
    }

    pub fn quote_prediction_budget(
        &self, limit: Price, budget: crate::event::BuyBudget, fees: &FeeSchedule,
    ) -> Result<MatchOutcome> {
        self.quote_budget_inner(limit, budget, fees, Some(prediction_taker_fee))
    }

    pub fn quote_budget_inner(&self, limit: Price, b: crate::event::BuyBudget, fees: &FeeSchedule,
        prediction_fee: Option<fn(Qty, Price, Bps) -> Result<Cash>>) -> Result<MatchOutcome> {
        if !limit.is_positive() {return Err(EconError::InvalidInput("positive buy limit required".into()));}
        let mut principal=b.max_principal.raw()/100;
        let mut cash=b.total.raw()/100;
        let mut fills=Vec::new();
        for level in &self.asks.remaining {
            if level.price>limit || principal==0 || cash==0 {break;}
            let gross_units = if prediction_fee.is_some() {
                cash.min(principal)
            } else {
                crate::fixed::scale_ratio(Cash::from_raw(cash),10_000,10_000+i128::from(fees.taker_bps.0),false)?.raw().min(principal)
            };
            // Clamp to visible depth before converting to Qty, even with a very large cash cap.
            let book_units=i128::from(level.qty.raw()/100);
            if book_units<=0 {
                if prediction_fee.is_some() && level.qty.is_positive() { break; }
                continue;
            }
            let potential=crate::fixed::scale_ratio(Cash::from_raw(book_units),i128::from(level.price.raw()),crate::fixed::SCALE,true)?.raw();
            let units=if potential<=gross_units {book_units} else {
                crate::fixed::scale_ratio(Cash::from_raw(gross_units),crate::fixed::SCALE,i128::from(level.price.raw()),false)?.raw()
            };
            if units==0 {break;}
            let amounts = |units: i128| -> Result<(i128, i128)> {
                let cost=crate::fixed::scale_ratio(Cash::from_raw(units),i128::from(level.price.raw()),crate::fixed::SCALE,false)?.raw();
                let fee = match prediction_fee {
                    Some(calculate) => calculate(Qty::from_raw((units * 100) as u64), level.price, fees.taker_bps)?.raw() / 100,
                    None => fees.notional_fee(Cash::from_raw(cost))?.raw(),
                };
                Ok((cost, fee))
            };
            // Per-level rounding to five decimals can exhaust the fee allowance.
            // Find the largest affordable micro-share count before committing depth.
            let mut hi = units;
            let mut lo = 0;
            let (cost, fee) = amounts(units)?;
            if cost + fee > cash {
                while lo < hi {
                    let mid = (lo + hi + 1) / 2;
                    let (cost, fee) = amounts(mid)?;
                    if cost + fee <= cash { lo = mid; } else { hi = mid - 1; }
                }
            }
            let units = hi;
            let (cost, fee) = amounts(units)?;
            if cost==0 {
                if prediction_fee.is_some() { break; }
                continue;
            }
            principal-=cost;
            cash=cash.checked_sub(cost+fee).ok_or(EconError::Overflow("budget cash"))?;
            fills.push(MatchFill{qty:Qty::from_raw(u64::try_from(units*100).map_err(|_|EconError::Overflow("budget shares"))?),
                price:level.price,principal:Cash::from_raw(cost*100),fee:Cash::from_raw(fee*100)});
            // A micro-unit left after rounding at the best ask is not
            // permission to cross the same unexhausted ask at a worse price.
            if prediction_fee.is_some() && units * 100 < i128::from(level.qty.raw()) { break; }
        }
        let status=if fills.is_empty(){MatchStatus::ZeroFilled}else if principal==0 {MatchStatus::Filled}else{MatchStatus::PartiallyFilled};
        Ok(MatchOutcome{status,fills,reject_reason:None})
    }

    /// Replaying an independent trade tape uses exactly the same depletion as live matching.
    pub fn consume_fill(&mut self, side: Side, price: Price, qty: Qty) -> Result<()> {
        let (levels, index) = match side {
            Side::Buy => {
                let levels = &mut self.asks.remaining;
                let index = levels.binary_search_by_key(&price, |level| level.price);
                (levels, index)
            }
            Side::Sell => {
                let levels = &mut self.bids.remaining;
                let index = levels.binary_search_by(|level| price.cmp(&level.price));
                (levels, index)
            }
        };
        let level = index.ok().and_then(|i| levels.get_mut(i))
            .filter(|level| qty.is_positive() && qty <= level.qty)
            .ok_or(EconError::Conflict { what: "simulated fill exceeds remaining visible liquidity" })?;
        level.qty = level.qty.checked_sub(qty)?;
        Ok(())
    }

    pub fn execute_ioc(&mut self, side: Side, limit: Price, qty: Qty, fees: &FeeSchedule) -> Result<MatchOutcome> {
        self.execute_funded(side,limit,qty,None,fees)
    }

    pub fn execute_funded(&mut self,side:Side,limit:Price,qty:Qty,budget:Option<crate::event::BuyBudget>,fees:&FeeSchedule)->Result<MatchOutcome> {
        let outcome = self.quote_funded(side, limit, qty, budget, fees)?;
        for fill in &outcome.fills {
            self.consume_fill(side, fill.price, fill.qty)?;
        }
        Ok(outcome)
    }

    /// Quote the current remaining ladder before committing funded venue executions.
    pub fn quote_funded(&self, side: Side, limit: Price, qty: Qty,
        budget: Option<crate::event::BuyBudget>, fees: &FeeSchedule) -> Result<MatchOutcome> {
        match budget {
            Some(b) if side == Side::Buy && qty.is_zero() => self.quote_budget(limit, b, fees),
            Some(_) => Err(EconError::InvalidInput("mixed share and cash order".into())),
            None => self.quote_ioc(side, limit, qty, fees),
        }
    }
}

/// Independent simulated venue: own book, own ledger, own trade sequence.
#[derive(Debug, Clone)]
pub struct SimVenueState {
    pub venue: VenueId,
    pub account: AccountId,
    pub instrument: InstrumentId,
    pub base: AssetId,
    pub quote: AssetId,
    pub ledger: DomainLedger,
    pub markets: std::collections::BTreeMap<InstrumentId, SimulatedBook>,
    pub last_price: Option<Price>,
    pub fees: FeeSchedule,
    pub fee_policy: SpotFeePolicy,
    pub next_trade_id: u64,
    pub next_order_id: u64,
    pub seen_client_orders: std::collections::BTreeMap<String, String>,
    pub trades: Vec<VenueTrade>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueTrade {
    pub gross_quote: Option<Cash>,
    /// Historical single-market tapes predate this field.
    pub instrument: Option<InstrumentId>,
    /// None only for the historical quote-fee tape format.
    pub fee_asset: Option<AssetId>,
    pub venue_order_id: String,
    pub client_order_id: String,
    pub native_trade_id: String,
    pub side: Side,
    pub qty: Qty,
    pub price: Price,
    pub fee: Cash,
    pub at_ns: i64,
}

impl SimVenueState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        venue: VenueId,
        account: AccountId,
        instrument: InstrumentId,
        base: AssetId,
        quote: AssetId,
        base_liquidity: Cash,
        quote_liquidity: Cash,
        fees: FeeSchedule,
    ) -> SimVenueState {
        let mut ledger = DomainLedger::new();
        ledger.install_unallocated(&base, base_liquidity).unwrap();
        ledger.install_unallocated(&quote, quote_liquidity).unwrap();
        SimVenueState {
            venue,
            account,
            instrument,
            base,
            quote,
            ledger,
            markets: Default::default(),
            last_price: None,
            fees,
            fee_policy: SpotFeePolicy::Quote,
            next_trade_id: 1,
            next_order_id: 1,
            seen_client_orders: Default::default(),
            trades: Vec::new(),
        }
    }

    pub fn apply_market(&mut self, bids: Vec<Level>, asks: Vec<Level>, last_price: Option<Price>) -> Result<()> {
        self.markets.entry(self.instrument.clone()).or_default().observe(&bids, &asks)?;
        if let Some(price) = last_price {
            self.last_price = Some(price);
        }
        Ok(())
    }

    /// Submit one IOC. A duplicate client order can never consume the pool again.
    pub fn submit_ioc(
        &mut self,
        client_order_id: &ClientOrderId,
        side: Side,
        limit: Price,
        qty: Qty,
        at: LogicalTime,
    ) -> Result<Vec<VenueReport>> {
        self.submit_funded(client_order_id,side,limit,qty,None,at)
    }

    pub fn submit_funded(&mut self,client_order_id:&ClientOrderId,side:Side,limit:Price,qty:Qty,
        budget:Option<crate::event::BuyBudget>,at:LogicalTime)->Result<Vec<VenueReport>> {
        self.submit_for_product(Product::Spot, client_order_id, side, limit, qty, budget, at)
    }

    pub fn submit_for_product(&mut self, product: Product, client_order_id: &ClientOrderId,
        side: Side, limit: Price, qty: Qty, budget: Option<crate::event::BuyBudget>,
        at: LogicalTime) -> Result<Vec<VenueReport>> {
        self.submit_with_fill_policy(product, client_order_id, side, limit, qty, budget, at, false)
    }

    /// Quote and check all counterparty balances before touching depth or balances.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_with_fill_policy(&mut self, product: Product, client_order_id: &ClientOrderId,
        side: Side, limit: Price, qty: Qty, budget: Option<crate::event::BuyBudget>,
        at: LogicalTime, require_full: bool) -> Result<Vec<VenueReport>> {
        if self.seen_client_orders.contains_key(client_order_id.as_str()) {
            return Err(EconError::DuplicateConflict {
                key: format!("client order {}", client_order_id.as_str()),
            });
        }
        let book=self.markets.entry(self.instrument.clone()).or_default();
        let mut outcome=match budget {
            Some(b) if side == Side::Buy && qty.is_zero() && product == Product::PredictionClaim =>
                book.quote_prediction_budget(limit, b, &self.fees)?,
            Some(b) if side==Side::Buy && qty.is_zero()=>book.quote_budget(limit,b,&self.fees)?,
            Some(_)=>return Err(EconError::InvalidInput("invalid cash order terms".into())),
            None=>book.quote_ioc(side,limit,qty,&self.fees)?,
        };
        if require_full && outcome.status != MatchStatus::Filled {
            outcome.fills.clear();
        }
        let fee_asset = match &self.fee_policy {
            SpotFeePolicy::Base if budget.is_none() => self.base.clone(),
            SpotFeePolicy::Quote => self.quote.clone(),
            _ => return Err(EconError::Unsupported("unsupported simulated fee policy for this order")),
        };
        let mut base_balance = self.ledger.unallocated(&self.base);
        let mut quote_balance = self.ledger.unallocated(&self.quote);
        let mut executable = 0;
        for fill in &mut outcome.fills {
            fill.fee = self.fees.fill_fee(product, &self.fee_policy, fill)?;
            match self.balances_after_fill(&self.base, side, fill, &fee_asset, base_balance, quote_balance) {
                Ok((base, quote)) => {
                    base_balance = base;
                    quote_balance = quote;
                    executable += 1;
                }
                Err(EconError::InsufficientInventory { .. } | EconError::InsufficientFunds { .. }) if executable > 0 || require_full => break,
                Err(err) => return Err(err),
            }
        }
        if require_full && executable != outcome.fills.len() {
            executable = 0;
            base_balance = self.ledger.unallocated(&self.base);
            quote_balance = self.ledger.unallocated(&self.quote);
        }
        let venue_order_id = format!("{}o{}", self.venue.as_str(), self.next_order_id);
        self.next_order_id += 1;
        self.ledger.install_unallocated(&self.base, base_balance)?;
        self.ledger.install_unallocated(&self.quote, quote_balance)?;
        let mut reports = Vec::new();
        reports.push(self.report(
            client_order_id.as_str(),
            &venue_order_id,
            None,
            VenueReportKind::Accepted,
            Qty::ZERO,
            limit,
            Cash::ZERO,
            at.clone(),
        ));
        let mut filled = Qty::ZERO;
        for (i,fill) in outcome.fills[..executable].iter().enumerate() {
            self.markets.get_mut(&self.instrument).expect("quoted market").consume_fill(side, fill.price, fill.qty)?;
            let trade_id = format!("{}t{}", self.venue.as_str(), self.next_trade_id);
            self.next_trade_id += 1;
            self.trades.push(VenueTrade {
                gross_quote: (budget.is_some() || product == Product::PredictionClaim).then_some(fill.principal),
                instrument: Some(self.instrument.clone()),
                fee_asset: Some(fee_asset.clone()),
                venue_order_id: venue_order_id.clone(),
                client_order_id: client_order_id.as_str().to_string(),
                native_trade_id: trade_id.clone(),
                side,
                qty: fill.qty,
                price: fill.price,
                fee: fill.fee,
                at_ns: at.ticks_ns,
            });
            filled = filled.checked_add(fill.qty)?;
            let kind = if budget.is_some() && i+1==outcome.fills.len() && outcome.status==MatchStatus::Filled || budget.is_none() && filled == qty {
                VenueReportKind::Filled
            } else {
                VenueReportKind::PartiallyFilled
            };
            let mut report = self.report(
                client_order_id.as_str(),
                &venue_order_id,
                Some(trade_id),
                kind,
                fill.qty,
                fill.price,
                fill.fee,
                at.clone(),
            );
            report.gross_quote=(budget.is_some() || product == Product::PredictionClaim).then_some(fill.principal);
            report.fee_asset = fee_asset.clone();
            reports.push(report);
        }
        if filled.is_zero() {
            reports.push(self.report(
                client_order_id.as_str(),
                &venue_order_id,
                None,
                VenueReportKind::Canceled,
                Qty::ZERO,
                limit,
                Cash::ZERO,
                at.clone(),
            ));
        } else if reports.last().is_some_and(|r|r.kind==VenueReportKind::PartiallyFilled) {
            reports.push(self.report(
                client_order_id.as_str(),
                &venue_order_id,
                None,
                VenueReportKind::Canceled,
                filled,
                limit,
                Cash::ZERO,
                at.clone(),
            ));
        }
        self.seen_client_orders
            .insert(client_order_id.as_str().to_string(), venue_order_id);
        Ok(reports)
    }

    /// Counterparty cash for a new fill or its original tape row on restart.
    pub fn balances_after_fill(&self, base: &AssetId, side: Side, fill: &MatchFill, fee_asset: &AssetId,
        mut base_balance: Cash, mut quote_balance: Cash) -> Result<(Cash, Cash)> {
        let notional = fill.principal;
        let qty_cash = Cash::from(fill.qty);
        if fill.fee.is_negative() || (fee_asset != base && fee_asset != &self.quote) {
            return Err(EconError::InvalidInput("invalid simulated trade fee or currency".into()));
        }
        let (base_fee, quote_fee) = if fee_asset == base { (fill.fee, Cash::ZERO) } else { (Cash::ZERO, fill.fee) };
        match side {
            Side::Buy => {
                // Strategy bought: venue receives quote, delivers base.
                let delivered = qty_cash.checked_sub(base_fee)?;
                if !delivered.is_positive() {
                    return Err(EconError::InvalidInput("base fee consumes entire purchase".into()));
                }
                if base_balance < delivered {
                    return Err(EconError::InsufficientInventory {
                        asset: base.as_str().to_string(),
                        required: delivered.to_canonical(),
                        available: base_balance.to_canonical(),
                    });
                }
                base_balance = base_balance.checked_sub(delivered)?;
                quote_balance = quote_balance.checked_add(notional)?.checked_add(quote_fee)?;
            }
            Side::Sell => {
                // Strategy sold: venue receives base, delivers quote.
                if quote_balance < notional {
                    return Err(EconError::InsufficientFunds {
                        asset: self.quote.as_str().to_string(),
                        required: notional.to_canonical(),
                        available: quote_balance.to_canonical(),
                    });
                }
                quote_balance = quote_balance.checked_sub(notional)?;
                base_balance = base_balance.checked_add(qty_cash)?.checked_add(base_fee)?;
                quote_balance = quote_balance.checked_add(quote_fee)?;
            }
        }
        Ok((base_balance, quote_balance))
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &self,
        client_order_id: &str,
        venue_order_id: &str,
        native_trade_id: Option<String>,
        kind: VenueReportKind,
        qty: Qty,
        price: Price,
        fee: Cash,
        at: LogicalTime,
    ) -> VenueReport {
        VenueReport {
            gross_quote: None,
            venue: self.venue.clone(),
            account: self.account.clone(),
            instrument: self.instrument.clone(),
            venue_order_id: venue_order_id.to_string(),
            client_order_id: client_order_id.to_string(),
            native_trade_id,
            kind,
            qty,
            price,
            fee,
            fee_asset: self.quote.clone(),
            time: at,
            provenance: "sim-venue".into(),
        }
    }
}

pub fn validate_book(bids: &[Level], asks: &[Level]) -> Result<()> {
    let mut previous: Option<Price> = None;
    for level in bids {
        if !level.price.is_positive() || !level.qty.is_positive() {
            return Err(EconError::InvalidInput("bid level is not positive".into()));
        }
        if let Some(prev) = previous {
            if level.price >= prev {
                return Err(EconError::InvalidInput("bids are not strictly descending".into()));
            }
        }
        previous = Some(level.price);
    }
    previous = None;
    for level in asks {
        if !level.price.is_positive() || !level.qty.is_positive() {
            return Err(EconError::InvalidInput("ask level is not positive".into()));
        }
        if let Some(prev) = previous {
            if level.price <= prev {
                return Err(EconError::InvalidInput("asks are not strictly ascending".into()));
            }
        }
        previous = Some(level.price);
    }
    if let (Some(bid), Some(ask)) = (bids.first(), asks.first()) {
        if bid.price >= ask.price {
            return Err(EconError::InvalidInput("crossed book".into()));
        }
    }
    Ok(())
}

/// Convenience: apply one fill directly to a strategy ledger for backtest accounting.
pub fn apply_venue_fill_to_strategy(
    ledger: &mut DomainLedger,
    strategy: &StrategyId,
    base: &AssetId,
    quote: &AssetId,
    side: Side,
    fill: &MatchFill,
    reserved_cash: Cash,
    reserved_qty: Cash,
    at_ns: i64,
) -> Result<()> {
    match side {
        Side::Buy => {
            let needed = fill.price.mul_qty_ceil(fill.qty)?.checked_add(fill.fee)?;
            if needed > reserved_cash {
                return Err(EconError::LimitExceeded {
                    rule: "buy_fill_reservation",
                    limit: reserved_cash.to_canonical(),
                    observed: needed.to_canonical(),
                });
            }
            ledger.settle_buy(
                strategy,
                base,
                quote,
                Cash::from(fill.qty),
                fill.price,
                fill.fee,
                needed,
                at_ns,
                None,
            )?;
        }
        Side::Sell => {
            let qty = Cash::from(fill.qty);
            if qty > reserved_qty {
                return Err(EconError::LimitExceeded {
                    rule: "sell_fill_reservation",
                    limit: reserved_qty.to_canonical(),
                    observed: qty.to_canonical(),
                });
            }
            ledger.settle_sell(
                strategy,
                base,
                quote,
                qty,
                fill.price,
                fill.fee,
                qty,
                at_ns,
                None,
            )?;
        }
    }
    Ok(())
}

pub fn empty_asset_ledger() -> AssetLedger {
    AssetLedger::default()
}

/// Reconcile helper: compare venue trade tape with the local fill index.
pub fn missing_native_trades(
    venue_trades: &[VenueTrade],
    installed: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    venue_trades
        .iter()
        .filter(|t| !installed.contains(&t.native_trade_id))
        .map(|t| t.native_trade_id.clone())
        .collect()
}

/// Placeholder to keep the venue interface explicit about unused product width.
pub fn product_supported(product: Product) -> bool {
    matches!(product, Product::Spot)
}

/// Venue-level order reference used by the runtime adapter.
pub fn logical_ref(order: LogicalOrderId) -> String {
    order.hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(price: &str, qty: &str) -> Level {
        Level {
            price: Price::parse(price).unwrap(),
            qty: Qty::parse(qty).unwrap(),
        }
    }

    #[test]
    fn ioc_buy_consumes_depth_and_respects_limit() {
        let bids = vec![level("99", "1")];
        let asks = vec![level("100", "1"), level("101", "2")];
        let fees = FeeSchedule {
            taker_bps: Bps(10),
        };
        let outcome = match_ioc(Side::Buy, Price::parse("101.5").unwrap(), Qty::parse("2").unwrap(), &bids, &asks, &fees).unwrap();
        assert_eq!(outcome.status, MatchStatus::Filled);
        assert_eq!(outcome.fills.len(), 2);
        assert_eq!(outcome.fills[0].qty, Qty::parse("1").unwrap());
        assert_eq!(outcome.fills[1].price, Price::parse("101").unwrap());
        // Fee is 0.1% ceiled per fill: 0.1 and 0.101.
        assert_eq!(outcome.fee_total().to_canonical(), "0.201");
    }

    #[test]
    fn simulated_fee_basis_matches_product_and_budget() {
        let mut book = SimulatedBook::default();
        book.observe(&[], &[level("0.49", "5")]).unwrap();
        let fees = FeeSchedule { taker_bps: Bps::new(500).unwrap() };
        let price = Price::parse("0.49").unwrap();
        let qty = Qty::parse("5").unwrap();
        let shares = book.quote_funded(Side::Buy, price, qty, None, &fees).unwrap();
        let fill = &shares.fills[0];
        let quote = SpotFeePolicy::Quote;
        for (product, policy, expected) in [
            (Product::Spot, &quote, "0.1225"),
            (Product::Spot, &SpotFeePolicy::Base, "0.25"),
            (Product::Perpetual, &quote, "0.1225"),
            (Product::PredictionClaim, &quote, "0.06248"),
        ] {
            assert_eq!(fees.fill_fee(product, policy, fill).unwrap(), Cash::parse(expected).unwrap());
        }
        let budget = crate::event::BuyBudget {
            total: Cash::parse("2.51248").unwrap(),
            max_principal: Cash::parse("2.45").unwrap(),
        };
        let cash = book.quote_prediction_budget(price, budget, &fees).unwrap();
        assert_eq!(cash.status, MatchStatus::Filled);
        assert_eq!(cash.filled_qty().unwrap(), qty);
        let fee = fees.fill_fee(Product::PredictionClaim, &quote, fill).unwrap();
        assert_eq!(cash.fee_total(), fee);
        assert_eq!(cash.fills[0].principal.checked_add(fee).unwrap(), budget.total);
    }

    #[test]
    fn ioc_partial_when_limit_excludes_depth() {
        let bids = vec![level("99", "1")];
        let asks = vec![level("100", "1"), level("102", "1")];
        let outcome = match_ioc(Side::Buy, Price::parse("100").unwrap(), Qty::parse("2").unwrap(), &bids, &asks, &FeeSchedule::default()).unwrap();
        assert_eq!(outcome.status, MatchStatus::PartiallyFilled);
        assert_eq!(outcome.filled_qty().unwrap(), Qty::parse("1").unwrap());
        assert!(outcome.reject_reason.is_none());
    }

    #[test]
    fn ioc_zero_fill_is_terminal_not_error() {
        let bids = vec![level("99", "1")];
        let asks = vec![level("100", "1")];
        let outcome = match_ioc(Side::Buy, Price::parse("50").unwrap(), Qty::parse("1").unwrap(), &bids, &asks, &FeeSchedule::default()).unwrap();
        assert_eq!(outcome.status, MatchStatus::ZeroFilled);
        assert!(outcome.fills.is_empty());
    }

    #[test]
    fn continuous_absolute_depth_preserves_depletion_on_both_sides() {
        let mut book = SimulatedBook::default();
        let buy = |book: &mut SimulatedBook, qty| book.execute_ioc(Side::Buy, Price::parse("100").unwrap(),
            Qty::parse(qty).unwrap(), &FeeSchedule::default()).unwrap().filled_qty().unwrap().to_canonical();
        let bids = [level("99", "2")];
        let asks = [level("100", "1"), level("101", "2")];
        book.observe(&bids, &asks).unwrap();
        assert_eq!(buy(&mut book, "0.6"), "0.6");
        book.observe(&bids, &asks).unwrap();
        assert_eq!(buy(&mut book, "1"), "0.4");
        book.observe(&[level("99", "3")], &asks).unwrap();
        assert_eq!(buy(&mut book, "1"), "0");
        book.observe(&bids, &[level("100", "3"), asks[1].clone()]).unwrap();
        assert_eq!(buy(&mut book, "1.25"), "1.25");
        book.observe(&bids, &[level("100", "2"), asks[1].clone()]).unwrap();
        assert_eq!(buy(&mut book, "1"), "0");
        book.observe(&bids, &asks[1..]).unwrap();
        book.observe(&bids, &asks).unwrap();
        assert_eq!(buy(&mut book, "2"), "1");
        assert_eq!(book.execute_ioc(Side::Sell, bids[0].price, Qty::parse("2").unwrap(), &FeeSchedule::default())
            .unwrap().filled_qty().unwrap(), Qty::parse("2").unwrap());
        assert_eq!(book.execute_ioc(Side::Sell, bids[0].price, Qty::parse("2").unwrap(), &FeeSchedule::default())
            .unwrap().filled_qty().unwrap(), Qty::ZERO);
    }

    #[test]
    fn prediction_fok_rolls_back_counterparty_shortage_before_consuming_depth() {
        let base = AssetId::new("outcome").unwrap();
        let quote = AssetId::new("pUSD").unwrap();
        let mut venue = SimVenueState::new(
            VenueId::new("sim").unwrap(), AccountId::new("venue").unwrap(),
            InstrumentId::new("claim").unwrap(), base.clone(), quote.clone(),
            Cash::parse("2").unwrap(), Cash::ZERO, FeeSchedule::default(),
        );
        venue.apply_market(vec![], vec![level("0.40","2"),level("0.45","2")], None).unwrap();
        let at = LogicalTime::new(crate::time::TimelineId::new("tl").unwrap(), 1);
        let submit = |venue: &mut SimVenueState, id, qty| venue.submit_with_fill_policy(
            Product::PredictionClaim, &ClientOrderId::new("test",id).unwrap(), Side::Buy,
            Price::parse("0.45").unwrap(), Qty::parse(qty).unwrap(), None, at.clone(), true,
        ).unwrap();
        let refused = submit(&mut venue, 1, "4");
        assert_eq!(refused.last().unwrap().kind, VenueReportKind::Canceled);
        assert!(venue.trades.is_empty());
        assert_eq!(venue.ledger.unallocated(&base), Cash::parse("2").unwrap());
        assert_eq!(venue.ledger.unallocated(&quote), Cash::ZERO);
        let accepted = submit(&mut venue, 2, "2");
        assert_eq!(accepted.last().unwrap().kind, VenueReportKind::Filled);
        assert_eq!(accepted.last().unwrap().gross_quote, Some(Cash::parse("0.8").unwrap()));
        assert_eq!(venue.ledger.unallocated(&quote), Cash::parse("0.8").unwrap());
    }

    #[test]
    fn venue_is_idempotent_and_keeps_own_ledger() {
        let mut venue = SimVenueState::new(
            VenueId::new("sim").unwrap(),
            AccountId::new("sim-acct").unwrap(),
            InstrumentId::new("BTCUSDT").unwrap(),
            AssetId::new("BTC").unwrap(),
            AssetId::new("USDT").unwrap(),
            Cash::parse("10").unwrap(),
            Cash::parse("100000").unwrap(),
            FeeSchedule {
                taker_bps: Bps(10),
            },
        );
        venue
            .apply_market(
                vec![level("99", "1")],
                vec![level("100", "5")],
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let client = ClientOrderId::new("acct-1", 1).unwrap();
        let at = LogicalTime::new(crate::time::TimelineId::new("tl").unwrap(), 1);
        let reports = venue
            .submit_ioc(&client, Side::Buy, Price::parse("100").unwrap(), Qty::parse("2").unwrap(), at.clone())
            .unwrap();
        assert!(reports.iter().any(|r| r.kind == VenueReportKind::Filled));
        // Venue ledger: delivered 2 BTC, received 200 USDT + 0.2 fee.
        assert_eq!(venue.ledger.unallocated(&AssetId::new("BTC").unwrap()), Cash::parse("8").unwrap());
        assert_eq!(venue.ledger.unallocated(&AssetId::new("USDT").unwrap()), Cash::parse("100200.2").unwrap());
        // Duplicate client order id is rejected (pre-dedup).
        assert!(venue
            .submit_ioc(&client, Side::Buy, Price::parse("100").unwrap(), Qty::parse("1").unwrap(), at)
            .is_err());
    }
}
