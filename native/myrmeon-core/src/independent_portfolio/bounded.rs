//! Native version 7. Only exact open-order joins share an obligation.
//! Keep the Journal and venue checks separate so a missing row cannot
//! silently retire an existing hold, or create a funded position.
use super::*;

pub(super) struct Request<'a> {
    pub(super) owner: &'a StrategyId,
    pub(super) instrument: &'a InstrumentId,
    pub(super) side: Side,
    pub(super) price: Price,
    pub(super) qty: Qty,
    pub(super) now: u64,
    pub(super) installed: Option<&'a ApprovedOrderRef>,
    pub(super) mark: Price,
}

impl Request<'_> {
    fn check_cross(&self, symbol: &InstrumentId, side: Side, price: Price) -> Result<()> {
        if self.instrument == symbol
            && self.side != side
            && match self.side {
                Side::Buy => self.price >= price,
                Side::Sell => self.price <= price,
            }
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Commitments {
    // RiskView excludes the candidate. RiskLimits::check_order adds it.
    risk: RiskView,
    buys: Cash,
    owner_buys: Cash,
    task_turnover: BTreeMap<String, Cash>,
    anonymous: Cash,
    extra_cash: Cash,
    local: BTreeMap<AssetId, Cash>,
    locks: BTreeMap<AssetId, Cash>,
    matched: BTreeSet<LogicalOrderId>,
    // Check coverage as a multiset. Consuming an entry here never removes
    // it from the anonymous cash, order count, exposure or turnover totals.
    unassigned: BTreeMap<(InstrumentId, Price, Cash), usize>,
}

fn accumulate<K: Ord>(map: &mut BTreeMap<K, Cash>, key: K, amount: Cash) -> Result<()> {
    let total = map.entry(key).or_default();
    *total = total.checked_add(amount)?;
    Ok(())
}

impl Commitments {
    fn outstanding(&mut self, amount: Cash) -> Result<()> {
        self.risk.open_orders = self.risk.open_orders.checked_add(1).ok_or_else(invalid)?;
        self.risk.in_flight_notional = self.risk.in_flight_notional.checked_add(amount)?;
        Ok(())
    }

    fn local_order(
        &mut self,
        core: &EconomicCore,
        request: &Request,
        owner: &StrategyId,
        amount: Cash,
        buy_hold: Option<Cash>,
    ) -> Result<()> {
        if let Some(a) = core.capital.allocation_for_strategy(owner) {
            accumulate(&mut self.task_turnover, a.task_id.clone(), amount)?;
        }
        if let Some(hold) = buy_hold {
            self.buys = self.buys.checked_add(amount)?;
            if owner == request.owner {
                self.owner_buys = self.owner_buys.checked_add(amount)?;
            }
            // Base-policy orders hold principal only. Never lend a sibling
            // the unallocated coverage for a possible quote commission.
            let worst = amount.checked_add(amount.fee_ceil(core.config.fee_bps)?)?;
            self.extra_cash = self
                .extra_cash
                .checked_add(worst.checked_sub(hold)?.max(Cash::ZERO))?;
        }
        Ok(())
    }
}

impl EconomicCore {
    /// This prefilter cannot reserve funds or authorize a send.
    pub fn independent_spot_resources_available(
        &self,
        owner: &StrategyId,
        instrument: &InstrumentId,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> bool {
        if !price.is_positive() || !qty.is_positive() {
            return false;
        }
        if side == Side::Sell {
            return self.independent_spot_inventory_available(owner, instrument, qty);
        }
        self.config.descriptor.product == Product::Spot
            && self.instrument_base(instrument).is_some()
            && self
                .capital
                .confirmed_contract(owner)
                .is_some_and(|contract| {
                    contract.definition.str_field("instrument") == Ok(instrument.as_str())
                })
            && self.ledger.strategy(owner).is_some_and(|book| {
                let balance = book.assets.balance(&self.config.quote);
                balance.settlement_due.is_zero()
                    && price
                        .mul_qty_ceil(qty)
                        .and_then(|amount| self.spot_buy_hold(amount, self.config.fee_bps))
                        .is_ok_and(|(_, hold)| self.spendable_cash(owner).is_ok_and(|free| free >= hold))
            })
    }

    pub(super) fn independent_unwritten(order: &OrderEntry) -> bool {
        order.state == OrderState::Installed
            && !order.writer_started
            && !order.handed_off
            && order.attempt_id.is_none()
            && order.venue_order_id.is_none()
            && order.cancel_attempt.is_none()
            && order.cancel_transport.is_none()
            && order.terminal_cumulative_qty.is_none()
            && order.fills.is_empty()
            && order.filled_qty.is_zero()
            && order.fees.is_zero()
            && order.released.is_zero()
    }

    fn bounded_native(
        &self,
        request: &Request,
        e: &IndependentSpotEvidence,
    ) -> Result<Commitments> {
        let mut covered = Commitments::default();
        let mut ids = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let prefix = format!("{}-", self.config.client_namespace);
        for row in &e.scan.pages[0].orders {
            independent_open_fields(row)?;
            let symbol = InstrumentId::new(row.str_field("symbol")?)?;
            let base = self.instrument_base(&symbol).ok_or_else(invalid)?;
            let id = row.int_field("orderId")?;
            let side = match row.str_field("side")? {
                "BUY" => Side::Buy,
                "SELL" => Side::Sell,
                _ => return Err(invalid()),
            };
            let price = Price::parse(row.str_field("price")?)?;
            let qty = Cash::from(Qty::parse(row.str_field("origQty")?)?);
            let filled = Cash::from(Qty::parse(row.str_field("executedQty")?)?);
            let state = match row.str_field("status")? {
                "NEW" if filled.is_zero() => OrderState::Acked,
                "PARTIALLY_FILLED" if filled.is_positive() => OrderState::PartiallyFilled,
                _ => return Err(invalid()),
            };
            if id <= 0
                || !ids.insert((symbol.clone(), id))
                || !(1..=e.cut_ms).contains(&row.int_field("updateTime")?)
                || !price.is_positive()
                || qty <= filled
                || row.str_field("type")? != "LIMIT"
                || row.str_field("timeInForce")? != "GTC"
                || row.int_field("orderListId")? != -1
            {
                return Err(invalid());
            }
            request.check_cross(&symbol, side, price)?;
            let remaining = qty.checked_sub(filled)?;
            let principal = price.mul_qty_ceil(remaining.to_qty()?)?;
            let (asset, lock) = match side {
                Side::Buy => (&self.config.quote, principal),
                Side::Sell => (base, remaining),
            };
            accumulate(&mut covered.locks, asset.clone(), lock)?;
            let native = id.to_string();
            if let Some(local) = self
                .venue_index
                .get(&self.venue_order_key(&symbol, &native))
            {
                let order = self.order(local).ok_or_else(invalid)?;
                if order.state != state
                    || order.instrument != symbol
                    || order.venue_order_id.as_ref() != Some(&native)
                    || order.side != side
                    || order.price != price
                    || order.qty != qty
                    || order.filled_qty != filled
                    || order.native_order.as_ref() != Some(&standalone())
                    || order.client_order_id.as_str() != row.str_field("clientOrderId")?
                    || !matches!(row.get("origClientOrderId"), None | Some(Json::Null))
                    || !covered.matched.insert(*local)
                {
                    return Err(invalid());
                }
                continue;
            }
            // An unmatched ask has no verified independent source. Every
            // token lot belongs to a specific book and cannot be borrowed.
            if side != Side::Buy || state != OrderState::Acked {
                return Err(invalid());
            }
            self.check_anonymous_aliases(row, &prefix, &mut aliases)?;
            let count = covered.unassigned.entry((symbol, price, qty)).or_default();
            *count = count.checked_add(1).ok_or_else(invalid)?;
            covered.outstanding(principal)?;
            covered.anonymous = covered.anonymous.checked_add(principal)?;
            covered.buys = covered.buys.checked_add(principal)?;
            covered.extra_cash = covered
                .extra_cash
                .checked_add(principal)?
                .checked_add(principal.fee_ceil(self.config.fee_bps)?)?;
        }
        Ok(covered)
    }

    // Rebuild the actual debit from the original approved quantity. A
    // favorable price may leave more than the minimum on hold until the
    // order terminates. That surplus is never available to another order.
    fn bounded_remainder(&self, order: &OrderEntry) -> Result<Option<Cash>> {
        let base = self
            .instrument_base(&order.instrument)
            .ok_or_else(invalid)?;
        let mut filled = Cash::ZERO;
        let mut quote_fees = Cash::ZERO;
        let mut consumed = Cash::ZERO;
        for fill in &order.fills {
            filled = filled.checked_add(fill.qty)?;
            let (quote_fee, base_fee) = if fill.fee_asset == self.config.quote {
                (fill.fee, Cash::ZERO)
            } else if &fill.fee_asset == base {
                (Cash::ZERO, fill.fee)
            } else {
                return Err(invalid());
            };
            quote_fees = quote_fees.checked_add(quote_fee)?;
            let debit = match order.side {
                Side::Buy => fill
                    .gross_quote
                    .unwrap_or(fill.price.mul_qty_ceil(fill.qty.to_qty()?)?)
                    .checked_add(quote_fee)?,
                Side::Sell => fill.qty.checked_add(base_fee)?,
            };
            consumed = consumed.checked_add(debit)?;
        }
        if order.filled_qty != filled || filled > order.qty || quote_fees != order.fees {
            return Err(invalid());
        }
        if order.state.is_terminal() {
            if !matches!(
                order.state,
                OrderState::Filled | OrderState::Expired | OrderState::Canceled
            ) || order.terminal_cumulative_qty != Some(filled)
                || (order.state == OrderState::Filled && filled != order.qty)
                || order.venue_order_id.is_none()
                || !order.reserved_cash.is_zero()
                || !order.reserved_qty.is_zero()
            {
                return Err(invalid());
            }
            return Ok(None);
        }
        let remaining = order.qty.checked_sub(filled)?;
        if !remaining.is_positive()
            || order.terminal_cumulative_qty.is_some()
            || !order.released.is_zero()
            || order.cancel_attempt.is_some()
            || order.cancel_transport.is_some()
            || self.cancel_tail_uncertain(&order.id)
            || order.auth_generation != self.auth_generation
        {
            return Err(invalid());
        }
        let principal = order.price.mul_qty_ceil(remaining.to_qty()?)?;
        match order.side {
            Side::Buy => {
                let original = order.price.mul_qty_ceil(order.qty_as_qty()?)?;
                let hold = |p| self.spot_buy_hold(p, self.config.fee_bps).map(|v| v.1);
                if !order.reserved_qty.is_zero()
                    || order.reserved_cash != hold(original)?.checked_sub(consumed)?
                    || order.reserved_cash < hold(principal)?
                {
                    return Err(invalid());
                }
            }
            Side::Sell => {
                if !order.reserved_cash.is_zero()
                    || order.reserved_qty
                        != self.spot_sell_hold(order.qty)?.checked_sub(consumed)?
                    || order.reserved_qty < self.spot_sell_hold(remaining)?
                {
                    return Err(invalid());
                }
            }
        }
        Ok(Some(principal))
    }

    fn bounded_local(&self, request: &Request, covered: &mut Commitments) -> Result<()> {
        self.check_independent_history(true)?;
        let mut installed = false;
        let mut disputed = false;
        let mut attempts = BTreeSet::new();
        for order in self.orders.values() {
            if order.state == OrderState::ProvenNotSent {
                continue;
            }
            if order.state == OrderState::Installed {
                if !Self::independent_unwritten(order) {
                    return Err(invalid());
                }
            } else if !order.writer_started
                || !order.handed_off
                || !attempts.insert(order.attempt_id.ok_or_else(invalid)?)
            {
                return Err(invalid());
            }
            let Some(amount) = self.bounded_remainder(order)? else {
                continue;
            };
            let desk = self.desk_source_active() && order.strategy.as_str() == crate::capital::DESK;
            if !desk {
                self.portfolio_authority(&order.strategy, &order.instrument, request.now)?;
                if self.capital.order_owner(&order.id)
                    != self.capital.order_ownership(&order.strategy).as_ref()
                {
                    return Err(invalid());
                }
            }
            match order.state {
                OrderState::Unknown => {
                    if desk
                        || &order.strategy == request.owner
                        || order.venue_order_id.is_some()
                        || order.side != Side::Buy
                        || order.native_order.as_ref() != Some(&standalone())
                        || !order.fills.is_empty()
                    {
                        return Err(invalid());
                    }
                    let count = covered
                        .unassigned
                        .get_mut(&(order.instrument.clone(), order.price, order.qty))
                        .ok_or_else(invalid)?;
                    *count = count.checked_sub(1).ok_or_else(invalid)?;
                    disputed = true;
                }
                OrderState::Acked | OrderState::PartiallyFilled
                    if covered.matched.remove(&order.id) => {}
                OrderState::Installed => {}
                _ => return Err(invalid()),
            }
            let (asset, hold) = match order.side {
                Side::Buy => (&self.config.quote, order.reserved_cash),
                Side::Sell => (
                    self.instrument_base(&order.instrument)
                        .ok_or_else(invalid)?,
                    order.reserved_qty,
                ),
            };
            accumulate(&mut covered.local, asset.clone(), hold)?;
            if let Some(approved) = request.installed.filter(|o| o.logical_order_id == order.id) {
                if installed
                    || order.state != OrderState::Installed
                    || &order.strategy != request.owner
                    || &order.instrument != request.instrument
                    || order.side != request.side
                    || order.price != request.price
                    || order.qty != Cash::from(request.qty)
                    || order.client_order_id != approved.client_order_id
                    || order.reserved_cash != approved.reserved_cash
                    || order.reserved_qty != Cash::from(approved.reserved_qty)
                {
                    return Err(invalid());
                }
                installed = true;
                // The candidate is added to exposure and turnover once below,
                // regardless of whether its reservation has been posted yet.
                continue;
            }
            request.check_cross(&order.instrument, order.side, order.price)?;
            covered.outstanding(amount)?;
            covered.local_order(
                self,
                request,
                &order.strategy,
                amount,
                (order.side == Side::Buy).then_some(hold),
            )?;
        }
        if !disputed || !covered.matched.is_empty() || installed != request.installed.is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    // The same comparison is made before admission and at the writer. Add
    // only the candidate's own hold back to its free balance on recheck.
    fn bounded_candidate(&self, request: &Request, covered: &mut Commitments) -> Result<()> {
        let book = self.ledger.strategy(request.owner).ok_or_else(invalid)?;
        let contract = self
            .capital
            .active_contract(request.owner, request.now)
            .ok_or_else(invalid)?;
        let amount = request.price.mul_qty_ceil(request.qty)?;
        if contract.definition.get("desk_limits_v2").is_some()
            && amount > contract.desk_order_cap()?
        {
            return Err(invalid());
        }
        self.config.limits.check_order(
            request.side,
            request.price,
            request.qty,
            Some(request.mark),
            covered.risk,
        )?;
        let (asset, hold) = match request.side {
            Side::Buy => (
                &self.config.quote,
                self.spot_buy_hold(amount, self.config.fee_bps)?.1,
            ),
            Side::Sell => (
                self.instrument_base(request.instrument)
                    .ok_or_else(invalid)?,
                self.spot_sell_hold(Cash::from(request.qty))?,
            ),
        };
        let balance = book.assets.balance(asset);
        let posted = if request.installed.is_some() {
            hold
        } else {
            Cash::ZERO
        };
        if !balance.settlement_due.is_zero()
            || balance.reserved < posted
            || (if request.side == Side::Buy { self.spendable_cash(request.owner)? } else { balance.free }).checked_add(posted)? < hold
        {
            return Err(invalid());
        }
        if request.side == Side::Buy {
            let allocation = self
                .capital
                .allocation_for_strategy(request.owner)
                .ok_or_else(invalid)?;
            let deployed = book.deployed_cost(balance.reserved.checked_sub(posted)?, false)?;
            if match self.shared_headroom(request.owner, posted)? {
                Some(room) => hold > room,
                None => deployed.checked_add(hold)? > self.capital.trading_limit(allocation)?,
            } {
                return Err(invalid());
            }
        }
        covered.local_order(
            self,
            request,
            request.owner,
            amount,
            (request.side == Side::Buy).then_some(hold),
        )?;
        covered.outstanding(amount)?;
        // The local map covers all orders before the wallet comparison.
        if request.installed.is_none() {
            accumulate(&mut covered.local, asset.clone(), hold)?;
        }
        Ok(())
    }

    fn bounded_wallet(
        &self,
        e: &IndependentSpotEvidence,
        assets: &BTreeSet<AssetId>,
        covered: &Commitments,
    ) -> Result<Cash> {
        let quote = &self.config.quote;
        if self.ledger.available_unallocated(quote)? < covered.extra_cash {
            return Err(invalid());
        }
        let mut held_cash = Cash::ZERO;
        for asset in assets {
            let (free, locked) = e.balance(asset)?;
            let mut required = covered.local.get(asset).copied().unwrap_or_default();
            if asset == quote {
                required = required.checked_add(covered.extra_cash)?;
                held_cash = required;
            } else if !self.ledger.unallocated(asset).is_zero() {
                // Every base unit needs an original verified lot, even if
                // no order currently proposes to spend that unit.
                return Err(invalid());
            }
            if !self.ledger.suspense(asset).is_zero()
                || locked != covered.locks.get(asset).copied().unwrap_or_default()
                || free.checked_add(locked)? != self.ledger.total(asset)?
                || locked > required
                || free < required.checked_sub(locked)?
            {
                return Err(invalid());
            }
        }
        Ok(held_cash)
    }

    fn bounded_task_limits(&self, covered: &mut Commitments) -> Result<()> {
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        for (owner, book) in self.ledger.strategies() {
            if let Some(a) = self.capital.allocation_for_strategy(owner) {
                let actual = book.lifetime_bought.checked_add(book.lifetime_sold)?;
                accumulate(&mut covered.task_turnover, a.task_id.clone(), actual)?;
            }
        }
        for (id, turnover) in &covered.task_turnover {
            let task = grant.task_limits.get(id).ok_or_else(invalid)?;
            // Charge every potentially affected task the additional
            // anonymous exposure without assigning any order to a task.
            let worst = turnover.checked_add(covered.anonymous)?;
            if self
                .capital
                .committed_task_principal(id)
                .unwrap_or_default()
                > task.max_principal
                || task.max_cumulative_notional.is_some_and(|cap| worst > cap)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(super) fn bounded_portfolio(
        &self,
        request: &Request,
        e: &IndependentSpotEvidence,
        symbols: &BTreeSet<InstrumentId>,
        assets: &BTreeSet<AssetId>,
    ) -> Result<()> {
        let mut covered = self.bounded_native(request, e)?;
        self.bounded_local(request, &mut covered)?;
        for asset in assets {
            if self.ledger.allocated_reserved(asset)?
                != covered.local.get(asset).copied().unwrap_or_default()
            {
                return Err(invalid());
            }
        }
        self.bounded_candidate(request, &mut covered)?;
        let held_cash = self.bounded_wallet(e, assets, &covered)?;
        let base = self
            .instrument_base(request.instrument)
            .ok_or_else(invalid)?;
        // The position mark and the proposal's price-band reference can
        // differ. The handoff and replay record bind both independently.
        let mark = self
            .spot_position_mark(request.instrument)
            .unwrap_or(request.mark);
        if !mark.is_positive() || !request.mark.is_positive() {
            return Err(invalid());
        }
        let flows = self.portfolio_trades(e, symbols)?;
        let (invested, positions, turnover) =
            self.portfolio_books(flows, assets, base, mark.max(request.price))?;
        let limits = &self.config.limits;
        if request.side == Side::Buy {
            let book = self.ledger.strategy(request.owner).ok_or_else(invalid)?;
            let held = mark.mul_qty_ceil(book.lot_qty(base)?.to_qty()?)?;
            limits.check_position(held, covered.owner_buys)?;
        }
        let turnover = turnover.checked_add(covered.risk.in_flight_notional)?;
        if invested.checked_add(held_cash)? > self.config.capital.cap
            || (limits.max_account_position_notional.is_positive()
                && positions.checked_add(covered.buys)? > limits.max_account_position_notional)
            || self
                .config
                .capital
                .max_cumulative_notional
                .is_some_and(|cap| turnover > cap)
        {
            return Err(invalid());
        }
        self.bounded_task_limits(&mut covered)
    }
}
