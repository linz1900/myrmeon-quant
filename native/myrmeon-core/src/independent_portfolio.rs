//! Reconcile independent managed Spot orders with a complete account cut.
//! Neither a client tag nor an economic match assigns an anonymous order.
use super::*;

#[path = "independent_portfolio/bounded.rs"]
mod bounded;

#[derive(Default)]
struct Exposure {
    count: usize,
    principal: Cash,
    cash: Cash,
    extra_quote_fee: Cash,
}

#[derive(Default)]
struct VenueBids {
    extra: Exposure,
    locked: Cash,
    acknowledged: BTreeSet<LogicalOrderId>,
}

impl Exposure {
    fn add(&mut self, notional: Cash, hold: Cash, worst_fee: Cash) -> Result<()> {
        if !notional.is_positive() || hold < notional {
            return Err(invalid());
        }
        self.count = self.count.checked_add(1).ok_or_else(invalid)?;
        self.principal = self.principal.checked_add(notional)?;
        self.cash = self.cash.checked_add(hold)?;
        // A Base reservation consumes principal only. Do not spend the
        // possible alternative quote fee on an unrelated exception.
        let missing = notional.checked_add(worst_fee)?.checked_sub(hold)?;
        if missing.is_negative() {
            return Err(invalid());
        }
        self.extra_quote_fee = self.extra_quote_fee.checked_add(missing)?;
        Ok(())
    }
}

#[derive(Default)]
struct Flows {
    bought: Cash,
    sold: Cash,
    fees: Cash,
    buy_fees: Cash,
    base_fees: BTreeMap<AssetId, Cash>,
    inventory: BTreeMap<AssetId, Cash>,
}

impl Flows {
    fn move_base(&mut self, asset: &AssetId, qty: Cash, credit: bool) -> Result<()> {
        let balance = self.inventory.entry(asset.clone()).or_default();
        *balance = if credit {
            balance.checked_add(qty)?
        } else {
            balance.checked_sub(qty)?
        };
        Ok(())
    }
}

fn independent_open_fields(row: &Json) -> Result<()> {
    row.config_fields(
        "independent Spot open",
        &[
            "symbol",
            "orderId",
            "price",
            "origQty",
            "executedQty",
            "status",
            "orderListId",
            "side",
            "type",
            "timeInForce",
            "updateTime",
            "clientOrderId",
            "origClientOrderId",
        ],
    )
}

impl EconomicCore {
    fn check_anonymous_aliases<'a>(
        &self,
        row: &'a Json,
        prefix: &str,
        aliases: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        for field in ["clientOrderId", "origClientOrderId"] {
            if !matches!(row.get(field), None | Some(Json::Null)) {
                let alias = row.str_field(field)?;
                if alias.is_empty()
                    || !alias.is_ascii()
                    || alias.len() > 36
                    || alias.starts_with(prefix)
                    || self.client_index.contains_key(alias)
                    || !aliases.insert(alias)
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    /// Cheap admission prefilter only. Holds, provenance and authority are
    /// independently rechecked from the current cut before a writer can run.
    pub fn independent_spot_inventory_available(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        qty: Qty,
    ) -> bool {
        let Some(asset) = self.instrument_base(instrument) else {
            return false;
        };
        self.config.descriptor.product == Product::Spot
            && qty.is_positive()
            && self
                .capital
                .confirmed_contract(owner)
                .is_some_and(|contract| {
                    contract.definition.str_field("instrument") == Ok(instrument.as_str())
                })
            && self.ledger.strategy(owner).is_some_and(|book| {
                let balance = book.assets.balance(asset);
                self.spot_sell_hold(Cash::from(qty))
                    .is_ok_and(|hold| balance.free >= hold)
                    && balance.settlement_due.is_zero()
            })
    }

    // Require an approved, unexpired contract and exact book when risking
    // capital. Historical transfers are verified against their own receipts.
    fn portfolio_authority(
        &self,
        owner: &StrategyId,
        symbol: &InstrumentId,
        now: u64,
    ) -> Result<()> {
        let contract = self
            .capital
            .active_contract(owner, now)
            .ok_or_else(invalid)?;
        let allocation = self
            .capital
            .allocation_for_strategy(owner)
            .ok_or_else(invalid)?;
        if contract.kind != CapitalContractKind::Continuous
            || contract.execution_id.is_some()
            || contract.definition.str_field("instrument")? != symbol.as_str()
            || contract.config_digest != Digest::of_json(&contract.definition)
            || contract.allocation_id != allocation.allocation_id
            || allocation.bound_instrument.as_ref() != Some(symbol)
            || allocation
                .revolving
                .as_ref()
                .is_some_and(|r| !r.deficit.is_zero())
            || self.strategy_identity_conflicted(owner)
            || self.settlement_blocked(owner)
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn independent_native_holds(
        &self,
        e: &IndependentSpotEvidence,
        sale_base: &AssetId,
    ) -> Result<VenueBids> {
        let mut outstanding = VenueBids::default();
        let mut ids = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let prefix = format!("{}-", self.config.client_namespace);
        for row in &e.scan.pages[0].orders {
            independent_open_fields(row)?;
            let symbol = InstrumentId::new(row.str_field("symbol")?)?;
            let base = self.instrument_base(&symbol).ok_or_else(invalid)?;
            let id = row.int_field("orderId")?;
            let price = Price::parse(row.str_field("price")?)?;
            let qty = Qty::parse(row.str_field("origQty")?)?;
            if id <= 0
                || base == sale_base
                || !ids.insert((symbol.clone(), id))
                || !(1..=e.cut_ms).contains(&row.int_field("updateTime")?)
                || !price.is_positive()
                || !qty.is_positive()
                || row.str_field("side")? != "BUY"
                || row.str_field("type")? != "LIMIT"
                || row.str_field("timeInForce")? != "GTC"
                || row.str_field("status")? != "NEW"
                || row.int_field("orderListId")? != -1
                || !Qty::parse(row.str_field("executedQty")?)?.is_zero()
            {
                return Err(invalid());
            }
            let principal = price.mul_qty_ceil(qty)?;
            outstanding.locked = outstanding.locked.checked_add(principal)?;
            // Only an existing Journal ACK with both exact protocol keys
            // and identical terms may cover one venue lock. Never turn
            // an unknown placement into an ACK during this proof.
            if let Some(local) = self
                .venue_index
                .get(&self.venue_order_key(&symbol, &id.to_string()))
            {
                let order = self.order(local).ok_or_else(invalid)?;
                if order.state != OrderState::Acked
                    || order.instrument != symbol
                    || order.venue_order_id.as_deref() != Some(id.to_string().as_str())
                    || order.price != price
                    || order.qty != Cash::from(qty)
                    || order.client_order_id.as_str() != row.str_field("clientOrderId")?
                    || !matches!(row.get("origClientOrderId"), None | Some(Json::Null))
                    || !outstanding.acknowledged.insert(*local)
                {
                    return Err(invalid());
                }
                continue;
            }
            self.check_anonymous_aliases(row, &prefix, &mut aliases)?;
            outstanding.extra.add(
                principal,
                self.spot_buy_hold(principal, self.config.fee_bps)?.1,
                principal.fee_ceil(self.config.fee_bps)?,
            )?;
        }
        Ok(outstanding)
    }

    /// Join by instrument and native trade, then by the original order and fill.
    /// Aggregate signed ledger flows separately from open bid reservations.
    fn portfolio_trades(
        &self,
        e: &IndependentSpotEvidence,
        symbols: &BTreeSet<InstrumentId>,
    ) -> Result<BTreeMap<StrategyId, Flows>> {
        let mut flows = BTreeMap::<StrategyId, Flows>::new();
        let mut seen = BTreeSet::new();
        let mut parts = BTreeMap::new();
        for instrument in symbols {
            let asset = self.instrument_base(instrument).ok_or_else(invalid)?;
            for trade in e.trades(instrument)? {
                trade.config_fields(
                    "independent Spot trade",
                    &[
                        "symbol",
                        "id",
                        "orderId",
                        "price",
                        "qty",
                        "quoteQty",
                        "commission",
                        "commissionAsset",
                        "time",
                        "isBuyer",
                    ],
                )?;
                let native = trade.int_field("orderId")?;
                let id = trade.int_field("id")?;
                let time = trade.int_field("time")?;
                let key = crate::ids::NativeFillKey {
                    venue: e.scan.venue.clone(),
                    account: e.scan.account.clone(),
                    instrument: instrument.clone(),
                    native_trade_id: id.to_string(),
                }
                .digest();
                let order = self
                    .fill_index
                    .get(&key)
                    .and_then(|id| self.order(id))
                    .ok_or_else(invalid)?;
                let fill = self.lot_fill(order, key, &mut parts).ok_or_else(invalid)?;
                let buy = order.side == Side::Buy;
                let qty = fill.qty.to_qty()?;
                let floor = fill.price.mul_qty_floor(qty)?;
                let ceil = fill.price.mul_qty_ceil(qty)?;
                let amount = fill.gross_quote.unwrap_or(if buy { ceil } else { floor });
                let (quote_fee, base_fee, fee_basis) = if fill.fee_asset == self.config.quote {
                    (fill.fee, Cash::ZERO, amount)
                } else if &fill.fee_asset == asset {
                    (Cash::ZERO, fill.fee, fill.qty)
                } else {
                    return Err(invalid());
                };
                if !seen.insert(key)
                    || native <= 0
                    || id <= 0
                    || !(1..=e.cut_ms).contains(&time)
                    || &order.instrument != instrument
                    || trade.str_field("symbol")? != instrument.as_str()
                    || trade.bool_field("isBuyer")? != buy
                    || fill.native_trade_id != id.to_string()
                    || fill.venue_order_id != native.to_string()
                    || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
                    || self
                        .venue_index
                        .get(&self.venue_order_key(instrument, &fill.venue_order_id))
                        != Some(&order.id)
                    || fill
                        .trade_occurrence_ns
                        .is_some_and(|ns| ns / 1_000_000 != time)
                    || fill.claim_position.is_some()
                    || !qty.is_positive()
                    || !fill.price.is_positive()
                    || (buy && fill.price > order.price)
                    || (!buy && fill.price < order.price)
                    || !amount.is_positive()
                    || amount < floor
                    || amount > ceil
                    || Price::parse(trade.str_field("price")?)? != fill.price
                    || Cash::parse(trade.str_field("qty")?)? != fill.qty
                    || Cash::parse(trade.str_field("quoteQty")?)? != amount
                    || Cash::parse(trade.str_field("commission")?)? != fill.fee
                    || fill.fee.is_negative()
                    || fill.fee > fee_basis.fee_ceil(self.config.fee_bps)?
                    || trade.str_field("commissionAsset")? != fill.fee_asset.as_str()
                {
                    return Err(invalid());
                }
                let f = flows.entry(order.strategy.clone()).or_default();
                let moved = if buy {
                    fill.qty.checked_sub(base_fee)?
                } else {
                    fill.qty.checked_add(base_fee)?
                };
                if !moved.is_positive() {
                    return Err(invalid());
                }
                if base_fee.is_positive() {
                    let paid = f.base_fees.entry(asset.clone()).or_default();
                    *paid = paid.checked_add(base_fee)?;
                }
                f.move_base(asset, moved, buy)?;
                f.fees = f.fees.checked_add(quote_fee)?;
                if buy {
                    f.bought = f.bought.checked_add(amount)?;
                    f.buy_fees = f.buy_fees.checked_add(quote_fee)?;
                } else {
                    f.sold = f.sold.checked_add(amount)?;
                }
            }
        }
        if seen.len() != self.fill_index.len() {
            return Err(invalid());
        }
        // check_capital_state has already replayed every transfer leg against
        // the original fill, durable receipt, quantity, cost and entry fee.
        for record in self.capital.position_transfers() {
            for source in &record.sources {
                flows
                    .entry(source.source_strategy.clone())
                    .or_default()
                    .move_base(&record.asset, source.quantity, false)?;
                flows
                    .entry(record.destination_strategy.clone())
                    .or_default()
                    .move_base(&record.asset, source.quantity, true)?;
            }
        }
        Ok(flows)
    }
}

impl EconomicCore {
    /// Capture immutable Journal references for the native history reader.
    /// Transfer receipts, desk approvals and fee inventory remain Core-owned.
    pub fn independent_history_orders(&self) -> Result<Vec<OrderEntry>> {
        self.check_capital_state()?;
        self.check_independent_history(true)?;
        let disputed = self.orders.has_unknown();
        if self.orders.values().any(|o| {
            if o.state == OrderState::Installed {
                !disputed || !Self::independent_unwritten(o)
            } else {
                o.state != OrderState::ProvenNotSent && !o.handed_off
            }
        }) {
            return Err(invalid());
        }
        Ok(self.orders.values().cloned().collect())
    }

    // The Gateway can refuse before writing a byte. Preserve the exact
    // historical local-only rule while requiring the original writer fact
    // and the full, single release of the approved debit on a fresh cut.
    fn portfolio_unsent(&self, order: &OrderEntry, bounded: bool) -> Result<bool> {
        if !bounded {
            return Ok(self
                .transport_seen
                .get(&(local_not_sent_writer_id(&order.id), 1))
                .is_some_and(Option::is_some));
        }
        let original = match order.side {
            Side::Buy => {
                let amount = order.price.mul_qty_ceil(order.qty_as_qty()?)?;
                self.spot_buy_hold(amount, self.config.fee_bps)?.1
            }
            Side::Sell => self.spot_sell_hold(order.qty)?,
        };
        Ok(order.terminal_cumulative_qty.is_none()
            && order.released == original
            && self.independent_unsent_proven(order))
    }

    fn check_independent_history(&self, bounded: bool) -> Result<()> {
        // local_unsent_identity can archive PAPER entries only. No native
        // fill, desk transfer source or live no-send can disappear into it.
        if !matches!(
            self.config.descriptor.mode,
            Mode::Live | Mode::LiveControlled
        ) || self.config.descriptor.product != Product::Spot
            || self.archived_order_count() != 0
            || self.held_historical_input().is_some()
            || self.client_index.len() != self.orders.len()
            || !self.decision_identity_coverage_complete()
        {
            return Err(invalid());
        }
        let mut approved = BTreeMap::new();
        for record in self.decisions.values() {
            for order in &record.receipt.order_refs {
                if approved.insert(order.logical_order_id, record).is_some() {
                    return Err(invalid());
                }
            }
        }
        for order in self.orders.values() {
            let desk = self.desk_source_active() && order.strategy.as_str() == crate::capital::DESK;
            let valid_terms = if bounded || order.state.is_terminal() {
                order.native_order.as_ref().is_none_or(strict_limit)
            } else {
                order.native_order.as_ref() == Some(&standalone())
            };
            if order.venue != self.config.descriptor.venue
                || order.product != Product::Spot
                || !order.qty.is_positive()
                || !order.price.is_positive()
                || order.reduce_only
                || order.close_only
                || order.buy_budget.is_some()
                || order.perp_estimate.is_some()
                || order.close_authority_ref.is_some()
                || !order.reserved_fee.is_zero()
                || order.confirmed_working_price.is_some()
                || self.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
                || !valid_terms
                || !desk
                    && (self.capital.order_owner(&order.id).is_none()
                        || !approved.get(&order.id).is_some_and(|r| {
                            if bounded {
                                self.bounded_terms(order, r)
                            } else {
                                Self::independent_terms(order, r)
                            }
                        }))
                || self.strategy_identity_conflicted(&order.strategy)
                || self.settlement_blocked(&order.strategy)
            {
                return Err(invalid());
            }
            if order.state == OrderState::ProvenNotSent
                && (order.writer_started
                    || order.handed_off
                    || order.attempt_id.is_some()
                    || order.venue_order_id.is_some()
                    || order.cancel_attempt.is_some()
                    || order.cancel_transport.is_some()
                    || !order.fills.is_empty()
                    || !order.filled_qty.is_zero()
                    || !order.fees.is_zero()
                    || !order.reserved_cash.is_zero()
                    || !order.reserved_qty.is_zero()
                    || !self.portfolio_unsent(order, bounded)?)
            {
                return Err(invalid());
            }
        }
        if approved.keys().any(|id| self.order(id).is_none()) {
            return Err(invalid());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn portfolio_orders(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        price: Price,
        qty: Qty,
        now: u64,
        sale: Option<&ApprovedOrderRef>,
        mut acknowledged: BTreeSet<LogicalOrderId>,
    ) -> Result<Exposure> {
        let mut unknown = false;
        let mut pending = Exposure::default();
        let mut attempts = BTreeSet::new();
        self.check_independent_history(false)?;
        let mut installed = false;
        for order in self.orders.values() {
            if order.state == OrderState::ProvenNotSent {
                continue;
            }
            if sale.is_some_and(|s| s.logical_order_id == order.id) {
                if installed
                    || &order.strategy != owner
                    || &order.instrument != instrument
                    || order.side != Side::Sell
                    || order.price != price
                    || order.qty != Cash::from(qty)
                    || order.reserved_qty != self.spot_sell_hold(order.qty)?
                    || !order.reserved_cash.is_zero()
                    || order.state != OrderState::Installed
                    || order.writer_started
                    || order.handed_off
                    || order.attempt_id.is_some()
                    || order.cancel_attempt.is_some()
                    || order.cancel_transport.is_some()
                    || !order.fills.is_empty()
                    || order.venue_order_id.is_some()
                    || !order.released.is_zero()
                    || order.auth_generation != self.auth_generation
                    || self.capital.order_owner(&order.id)
                        != self.capital.order_ownership(owner).as_ref()
                {
                    return Err(invalid());
                }
                installed = true;
                continue;
            }
            if !order.writer_started
                || !order.handed_off
                || !attempts.insert(order.attempt_id.ok_or_else(invalid)?)
            {
                return Err(invalid());
            }
            if matches!(order.state, OrderState::Unknown | OrderState::Acked) {
                if order.state == OrderState::Unknown {
                    if order.venue_order_id.is_some() {
                        return Err(invalid());
                    }
                    unknown = true;
                } else if !acknowledged.remove(&order.id) {
                    return Err(invalid());
                }
                self.portfolio_authority(&order.strategy, &order.instrument, now)?;
                let amount = order.price.mul_qty_ceil(order.qty.to_qty()?)?;
                let (_, required) = self.spot_buy_hold(amount, self.config.fee_bps)?;
                if &order.strategy == owner
                    || order.side != Side::Buy
                    || self.instrument_base(&order.instrument) == self.instrument_base(instrument)
                    || order.terminal_cumulative_qty.is_some()
                    || !order.filled_qty.is_zero()
                    || !order.fills.is_empty()
                    || !order.fees.is_zero()
                    || !order.reserved_qty.is_zero()
                    || order.reserved_cash != required
                    || order.cancel_attempt.is_some()
                    || order.cancel_transport.is_some()
                    || order.auth_generation != self.auth_generation
                    || !order.released.is_zero()
                    || self.capital.order_owner(&order.id)
                        != self.capital.order_ownership(&order.strategy).as_ref()
                {
                    return Err(invalid());
                }
                pending.add(amount, required, amount.fee_ceil(self.config.fee_bps)?)?;
            } else {
                // Only completed, independently accounted fills can be a
                // source of inventory. Do not assume an open ACK is final.
                let mut filled = Cash::ZERO;
                let mut fee = Cash::ZERO;
                for fill in &order.fills {
                    filled = filled.checked_add(fill.qty)?;
                    if fill.fee_asset == self.config.quote {
                        fee = fee.checked_add(fill.fee)?;
                    }
                }
                if !matches!(
                    order.state,
                    OrderState::Filled | OrderState::Expired | OrderState::Canceled
                ) || order.terminal_cumulative_qty != Some(filled)
                    || order.filled_qty != filled
                    || filled > order.qty
                    || (order.state == OrderState::Filled && filled != order.qty)
                    || order.venue_order_id.is_none()
                    || !order.reserved_cash.is_zero()
                    || !order.reserved_qty.is_zero()
                    || fee != order.fees
                {
                    return Err(invalid());
                }
            }
        }
        if installed != sale.is_some() || !unknown || !acknowledged.is_empty() {
            return Err(invalid());
        }
        Ok(pending)
    }

    // Reconcile the original fill flows and per-book cash without treating
    // transferred cost or its fee share as a new investment or a second fee.
    fn portfolio_books(
        &self,
        mut flows: BTreeMap<StrategyId, Flows>,
        assets: &BTreeSet<AssetId>,
        sale_base: &AssetId,
        price: Price,
    ) -> Result<(Cash, Cash, Cash)> {
        let mut capital = Cash::ZERO;
        let mut exposure = Cash::ZERO;
        let mut turnover = Cash::ZERO;
        let mut parts = BTreeMap::new();
        let mut used = BTreeMap::<Digest, (Cash, Cash, Cash)>::new();
        for (id, book) in self.ledger.strategies() {
            let mut f = flows.remove(id).unwrap_or_default();
            if f.bought != book.lifetime_bought
                || f.sold != book.lifetime_sold
                || f.fees != book.fees_paid
                || f.base_fees != book.non_quote_fees
            {
                return Err(invalid());
            }
            let quote = &self.config.quote;
            if let Some(a) = self.capital.allocation_for_strategy(id) {
                if a.net_inflow()?
                    .checked_add(self.shared_flow(id))?
                    .checked_add(f.sold)?
                    .checked_sub(f.bought)?
                    .checked_sub(f.fees)?
                    != book.assets.total(quote)?
                    || a.revolving.as_ref().is_some_and(|r| !r.deficit.is_zero())
                {
                    return Err(invalid());
                }
            }
            for asset in assets.iter().filter(|a| *a != quote) {
                let qty = book.assets.total(asset)?;
                if qty != f.inventory.remove(asset).unwrap_or_default()
                    || book.lot_qty(asset)? != qty
                {
                    return Err(invalid());
                }
            }
            if !f.inventory.is_empty() {
                return Err(invalid());
            }
            let mut basis = Cash::ZERO;
            for lot in &book.lots {
                let key = lot.fill_ref.ok_or_else(invalid)?;
                let order = self
                    .fill_index
                    .get(&key)
                    .and_then(|id| self.order(id))
                    .ok_or_else(invalid)?;
                let fill = self.lot_fill(order, key, &mut parts).ok_or_else(invalid)?;
                let fee = lot.open_entry_fee()?;
                let delivered = if fill.fee_asset == lot.asset {
                    fill.qty.checked_sub(fill.fee)?
                } else {
                    fill.qty
                };
                let entry = if fill.fee_asset == self.config.quote {
                    fill.fee
                } else {
                    Cash::ZERO
                };
                let cost = fill
                    .gross_quote
                    .unwrap_or(fill.price.mul_qty_ceil(fill.qty.to_qty()?)?);
                let sum = used.entry(key).or_default();
                sum.0 = sum.0.checked_add(lot.qty)?;
                sum.1 = sum.1.checked_add(lot.cost)?;
                sum.2 = sum.2.checked_add(fee)?;
                if order.side != Side::Buy
                    || self.instrument_base(&order.instrument) != Some(&lot.asset)
                    || !lot.qty.is_positive()
                    || lot.qty > lot.delivered
                    || lot.delivered > delivered
                    || lot.at_ns != fill.at_ns
                    || lot.entry_fee > entry
                    || sum.0 > delivered
                    || sum.1 > cost
                    || sum.2 > entry
                    || (sum.0 == delivered && (sum.1 != cost || sum.2 != entry))
                    || ((&order.strategy != id || lot.delivered != delivered)
                        && !self.position_transfer_holds(id, key))
                    || (&order.strategy == id
                        && lot.delivered == delivered
                        && lot.entry_fee != entry)
                {
                    return Err(invalid());
                }
                basis = basis.checked_add(lot.cost)?;
                capital = capital.checked_add(lot.cost)?.checked_add(fee)?;
                let value = if lot.asset == *sale_base {
                    lot.cost.max(price.mul_qty_ceil(lot.qty.to_qty()?)?)
                } else {
                    lot.cost
                };
                exposure = exposure.checked_add(value)?;
            }
            let moved = self.capital.position_transfer_flows(id)?;
            let cost_sold = f
                .bought
                .checked_add(moved.cost_in)?
                .checked_sub(moved.cost_out)?
                .checked_sub(basis)?;
            if cost_sold.is_negative()
                || f.sold
                    .checked_sub(cost_sold)?
                    .checked_sub(f.fees.checked_sub(f.buy_fees)?)?
                    != book.realized_pnl
            {
                return Err(invalid());
            }
            turnover = turnover.checked_add(f.bought)?.checked_add(f.sold)?;
        }
        if !flows.is_empty() {
            return Err(invalid());
        }
        Ok((capital, exposure, turnover))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn independent_portfolio(
        &self,
        owner: &StrategyId,
        decision: &str,
        instrument: &InstrumentId,
        side: Side,
        price: Price,
        qty: Qty,
        e: &IndependentSpotEvidence,
        mono: &MonoTime,
        sale: Option<&ApprovedOrderRef>,
        mark: Option<Price>,
    ) -> Result<()> {
        let now = e.current_ms(mono)?;
        let d = &self.config.descriptor;
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        let base = self.instrument_base(instrument).ok_or_else(invalid)?;
        let quote = &self.config.quote;
        if !matches!(d.mode, Mode::LiveControlled | Mode::Live)
            || (e.native.is_none() && d.mode != Mode::LiveControlled)
            || d.venue.as_str() != "binance"
            || d.product != Product::Spot
            || !matches!(d.spot_fees, SpotFeePolicy::Quote | SpotFeePolicy::Base)
            || e.scan.account != d.account
            || e.scan.venue != d.venue
            || !e.identity_verified()
            || grant.credential_binding != e.credential_revision
            || grant.account_liability != CapitalAccountLiability::AllocatedCapital
            || self.stopped
            || self.pending_capital_receipt().is_some()
            || !self.pending_installs.is_empty()
            || !self.personal_markets.is_empty()
            || !self.perp_owners.is_empty()
            || !self.decision_identity_coverage_complete()
            || self.has_unresolved_settlement()
            || self.account_observations.unattributed_cost_count() != 0
            || self.external_order_obligations().len() != 0
            // The independent portfolio protocol never supplies a drain permission.
            || !self.desk_placement_clear(owner, decision, false)
            || !price.is_positive()
            || !qty.is_positive()
            || !(1..10_000).contains(&self.config.fee_bps.0)
            || e.scan.wallet.int_field("makerCommission")? != self.config.fee_bps.0
            || e.scan.wallet.int_field("takerCommission")? != self.config.fee_bps.0
        {
            return Err(invalid());
        }
        self.portfolio_authority(owner, instrument, now)?;
        e.scan.wallet.config_fields(
            "independent Spot wallet",
            &[
                "uid",
                "accountType",
                "openOrdersComplete",
                "nextCursor",
                "openOrderCount",
                "makerCommission",
                "takerCommission",
                "updateTime",
                "balances",
                "historyFromId",
                "tradeCounts",
            ],
        )?;
        let mut symbols = BTreeSet::from([d.instrument.clone()]);
        let mut assets = BTreeSet::from([self.config.base.clone(), quote.clone()]);
        for (symbol, asset) in &self.additional_spot_bases {
            if !symbols.insert(symbol.clone()) || !assets.insert(asset.clone()) {
                return Err(invalid());
            }
        }
        if symbols != grant.instruments
            || symbols.len() != e.history.len()
            || assets.len() != rows(&e.scan.wallet, "balances")?.len()
            || !self.ledger.accounted_assets().is_subset(&assets)
        {
            return Err(invalid());
        }
        self.check_capital_state()?;
        self.ledger.check_invariants()?;
        self.check_reservation_consistency()?;
        if self.fill_index_from_orders()? != self.fill_index {
            return Err(invalid());
        }
        if e.bounded_orders() {
            let request = bounded::Request {
                owner,
                instrument,
                side,
                price,
                qty,
                now,
                installed: sale,
                mark: mark.unwrap_or(price),
            };
            return self.bounded_portfolio(&request, e, &symbols, &assets);
        }
        // Preserve the exact /4 and /5 disjoint-sale replay rules.
        if side != Side::Sell {
            return Err(invalid());
        }
        let owned = self
            .ledger
            .strategy(owner)
            .ok_or_else(invalid)?
            .assets
            .balance(base);
        let held = sale.map_or(Cash::ZERO, |order| Cash::from(order.reserved_qty));
        if owned.reserved != held
            || owned.free.checked_add(held)? < self.spot_sell_hold(Cash::from(qty))?
        {
            return Err(invalid());
        }
        let VenueBids {
            extra: native,
            locked: venue_locked,
            acknowledged,
        } = self.independent_native_holds(e, base)?;
        if native.count == 0 {
            return Err(invalid());
        }
        let local =
            self.portfolio_orders(owner, instrument, price, qty, now, sale, acknowledged)?;
        let flows = self.portfolio_trades(e, &symbols)?;
        let (invested, positions, turnover) = self.portfolio_books(flows, &assets, base, price)?;
        for asset in &assets {
            let (free, locked) = e.balance(asset)?;
            let encumbered = if asset == quote {
                venue_locked
            } else {
                Cash::ZERO
            };
            // An unallocated token balance has no verified purchase lot.
            // An equal wallet total cannot supply its missing exposure basis.
            if !self.ledger.suspense(asset).is_zero()
                || (asset != quote && !self.ledger.unallocated(asset).is_zero())
                || locked != encumbered
                || free.checked_add(locked)? != self.ledger.total(asset)?
            {
                return Err(invalid());
            }
        }
        // Only unused account resources may back the additional venue bids.
        // Never take another allocation's free cash, or net any unknown pair.
        let available = self.ledger.available_unallocated(quote)?;
        let additional = native
            .cash
            .checked_add(native.extra_quote_fee)?
            .checked_add(local.extra_quote_fee)?;
        let held_cash = local.cash.checked_add(additional)?;
        let bids = local.principal.checked_add(native.principal)?;
        let limits = &self.config.limits;
        limits.check_order(
            Side::Sell,
            price,
            qty,
            Some(price),
            RiskView {
                open_orders: local.count.checked_add(native.count).ok_or_else(invalid)?,
                in_flight_notional: bids,
                ..Default::default()
            },
        )?;
        let turnover = turnover
            .checked_add(bids)?
            .checked_add(price.mul_qty_ceil(qty)?)?;
        if available < additional
            || e.balance(quote)?.0 < held_cash.checked_sub(venue_locked)?
            || self.ledger.allocated_reserved(quote)? != local.cash
            || invested.checked_add(held_cash)? > self.config.capital.cap
            || (limits.max_account_position_notional.is_positive()
                && positions.checked_add(bids)? > limits.max_account_position_notional)
            || self
                .config
                .capital
                .max_cumulative_notional
                .is_some_and(|cap| turnover > cap)
            || grant.task_limits.values().any(|task| {
                task.max_cumulative_notional
                    .is_some_and(|cap| turnover > cap)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
}
