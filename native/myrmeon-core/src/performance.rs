//! Read-only, strategy-owned realized P&L. The posting ledger and capital
//! authorization retain their original cash, inventory and reservation semantics.
use super::*;
use crate::ids::NativeFillKey;
use crate::ledger::StrategyBook;
use std::collections::BTreeMap;

fn amount(value: Option<Cash>) -> Json {
    value
        .map(|n| Json::str(n.to_canonical()))
        .unwrap_or(Json::Null)
}

fn share(value: Cash, part: Cash, whole: Cash) -> Result<Cash> {
    if whole.is_positive() && !part.is_negative() {
        return Ok(Cash::from_raw(crate::perp::basis_share(
            value.raw(),
            part.raw(),
            whole.raw(),
        )?));
    }
    Err(EconError::InvalidInput(
        "invalid fill fee attribution quantity".into(),
    ))
}

struct Realized {
    gross: Cash,
    buy_fees: Option<Cash>,
    sell_fees: Option<Cash>,
    native: BTreeMap<AssetId, Cash>,
    native_complete: bool,
    issues: Vec<&'static str>,
}

impl Realized {
    fn new(gross: Cash) -> Self {
        Self {
            gross,
            buy_fees: Some(Cash::ZERO),
            sell_fees: Some(Cash::ZERO),
            native: BTreeMap::new(),
            native_complete: true,
            issues: Vec::new(),
        }
    }

    fn fee(
        &mut self,
        side: Side,
        asset: &AssetId,
        native: Cash,
        quote_value: Option<Cash>,
    ) -> Result<()> {
        if !native.is_zero() {
            let total = self.native.entry(asset.clone()).or_default();
            *total = total.checked_add(native)?;
        }
        let fees = match side {
            Side::Buy => &mut self.buy_fees,
            Side::Sell => &mut self.sell_fees,
        };
        *fees = fees
            .zip(quote_value)
            .map(|(a, b)| a.checked_add(b))
            .transpose()?;
        Ok(())
    }
}

fn asset_amounts<'a>(amounts: impl Iterator<Item = (&'a AssetId, Cash)>) -> Json {
    Json::array(
        amounts
            .map(|(asset, n)| {
                Json::object()
                    .set("asset", Json::str(asset.as_str()))
                    .set("amount", amount(Some(n)))
            })
            .collect(),
    )
}

impl EconomicCore {
    /// Historical snapshots contain each order's fills and the identity and
    /// remaining quantity of each FIFO lot. This join uses the installed native
    /// fill identity, so simultaneous fills or late reports cannot reorder costs.
    fn spot_realized(&self, owner: &StrategyId, book: &StrategyBook) -> Result<Realized> {
        if self.capital.transfer_flows.contains_key(owner) {
            return self.spot_realized_with_transfers(owner, book);
        }
        let mut remaining = BTreeMap::<_, Cash>::new();
        for lot in &book.lots {
            if let Some(id) = lot.fill_ref {
                let total = remaining.entry(id).or_default();
                *total = total.checked_add(lot.qty)?;
            }
        }
        let mut result = Realized::new(book.realized_pnl);
        // Claim fill fees are quote-only. The remainder is the quote fee
        // already deducted at redemption, independent of still-open buy lots.
        let redeemed = self.config.descriptor.product == Product::PredictionClaim && !self.applied_redemptions.is_empty();
        let mut redemption_fee = book.fees_paid;
        for order in self
            .orders
            .values()
            .filter(|order| &order.strategy == owner)
        {
            if redeemed {
                redemption_fee = redemption_fee.checked_sub(order.fees)?;
            }
            let base = self
                .instrument_base(&order.instrument)
                .ok_or(EconError::NotFound {
                    what: "fill asset binding",
                })?;
            for fill in &order.fills {
                let fee = self.effective_fill_fee(order, fill);
                if fee.is_zero() {
                    continue;
                }
                let base_fee = &fill.fee_asset == base;
                let (closed, delivered) = if order.side == Side::Buy {
                    let key = NativeFillKey {
                        venue: order.venue.clone(),
                        account: self.config.descriptor.account.clone(),
                        instrument: order.instrument.clone(),
                        native_trade_id: fill.native_trade_id.clone(),
                    }
                    .digest();
                    let delivered = if base_fee {
                        fill.qty.checked_sub(fee)?
                    } else {
                        fill.qty
                    };
                    let open = remaining.get(&key).copied().unwrap_or_default();
                    (delivered.checked_sub(open)?, delivered)
                } else {
                    (fill.qty, fill.qty)
                };
                if closed.is_zero() {
                    continue;
                }
                let native = share(fee, closed, delivered)?;
                let quote_value = if fill.fee_asset == self.config.quote {
                    if order.side == Side::Sell {
                        // FIFO settlements already deducted the selling fee.
                        result.gross = result.gross.checked_add(native)?;
                    }
                    Some(native)
                } else if base_fee {
                    // The fee reduces delivered inventory or consumes additional
                    // FIFO inventory. Gross includes its execution-date value once.
                    let principal = match fill.gross_quote {
                        Some(consideration) => consideration,
                        None if order.side == Side::Buy => {
                            fill.price.mul_qty_ceil(cash_to_qty(fill.qty)?)?
                        }
                        None => fill.price.mul_qty_floor(cash_to_qty(fill.qty)?)?,
                    };
                    let full = share(principal, fee, fill.qty)?;
                    let value = share(full, closed, delivered)?;
                    result.gross = result.gross.checked_add(value)?;
                    Some(value)
                } else if native.is_zero() {
                    Some(Cash::ZERO)
                } else {
                    if !result.issues.contains(&"UNVALUED_REALIZED_FEE_ASSET") {
                        result.issues.push("UNVALUED_REALIZED_FEE_ASSET");
                    }
                    None
                };
                result.fee(order.side, &fill.fee_asset, native, quote_value)?;
            }
        }
        if redeemed && redemption_fee.is_positive() {
            result.gross = result.gross.checked_add(redemption_fee)?;
            result.fee(Side::Sell, &self.config.quote, redemption_fee, Some(redemption_fee))?;
        }
        // Gas has no evidenced conversion into the quote asset.
        if redeemed && !book.non_quote_fees.is_empty() {
            result.issues.push("UNVALUED_REALIZED_FEE_ASSET");
            for (asset, fee) in &book.non_quote_fees {
                result.fee(Side::Sell, asset, *fee, None)?;
            }
        }
        Ok(result)
    }

    /// A book that received or sent position fragments no longer owns the
    /// original buy fill of every lot. Attribute the quote buy fees from the
    /// same conserved quantities: original closed fee basis plus the fee
    /// shares that travelled in, less those that travelled out and less the
    /// fee still unamortized on open lots.
    fn spot_realized_with_transfers(&self, owner: &StrategyId, book: &StrategyBook) -> Result<Realized> {
        let mut result = Realized::new(book.realized_pnl);
        let quote = &self.config.quote;
        let redeemed = self.config.descriptor.product == Product::PredictionClaim
            && !self.applied_redemptions.is_empty();
        let mut redemption_fee = book.fees_paid;
        for order in self.orders.values().filter(|order| &order.strategy == owner) {
            if redeemed {
                redemption_fee = redemption_fee.checked_sub(order.fees)?;
            }
            for fill in &order.fills {
                let fee = self.effective_fill_fee(order, fill);
                if fee.is_zero() {
                    continue;
                }
                if &fill.fee_asset != quote {
                    if !result.issues.contains(&"UNVALUED_REALIZED_FEE_ASSET") {
                        result.issues.push("UNVALUED_REALIZED_FEE_ASSET");
                    }
                    result.fee(order.side, &fill.fee_asset, fee, None)?;
                    continue;
                }
                if order.side == Side::Sell {
                    // FIFO settlements already deducted the selling fee.
                    result.gross = result.gross.checked_add(fee)?;
                    result.fee(Side::Sell, quote, fee, Some(fee))?;
                }
            }
        }
        // The buy index already includes quote fees posted after execution.
        let buy_fees = self
            .orders
            .indexed_buy_fees(owner)
            .ok_or(EconError::Conflict {
                what: "realized buy fee basis unavailable",
            })?;
        let flows = self.capital.position_transfer_flows(owner)?;
        let open_now = book
            .lots
            .iter()
            .try_fold(Cash::ZERO, |sum, lot| sum.checked_add(lot.open_entry_fee()?))?;
        let closed_buy = buy_fees
            .checked_add(flows.fee_in)?
            .checked_sub(flows.fee_out)?
            .checked_sub(open_now)?;
        result.fee(Side::Buy, quote, closed_buy, Some(closed_buy))?;
        if redeemed && redemption_fee.is_positive() {
            result.gross = result.gross.checked_add(redemption_fee)?;
            result.fee(Side::Sell, quote, redemption_fee, Some(redemption_fee))?;
        }
        if redeemed && !book.non_quote_fees.is_empty() {
            result.issues.push("UNVALUED_REALIZED_FEE_ASSET");
            for (asset, fee) in &book.non_quote_fees {
                result.fee(Side::Sell, asset, *fee, None)?;
            }
        }
        Ok(result)
    }

    fn perp_realized(&self, owner: &StrategyId) -> Result<Realized> {
        let mut result = Realized::new(self.perp.realized_pnl_for(owner)?);
        for order in self.orders.values().filter(|o| &o.strategy == owner) {
            result.fee(order.side, &self.config.quote, order.fees, Some(order.fees))?;
        }
        if let Some((_, positions)) = self.perp.strategies().find(|(id, _)| *id == owner) {
            for position in positions.values() {
                if position.is_flat() {
                    continue;
                }
                let side = if position.is_long() {
                    Side::Buy
                } else {
                    Side::Sell
                };
                let deferred = position.open_entry_fees.checked_neg()?;
                result.fee(side, &self.config.quote, deferred, Some(deferred))?;
            }
        }
        Ok(result)
    }

    /// Gross trading result less fees belonging to closed units, plus signed
    /// funding cash actually posted. No market rate or unallocated account
    /// transfer is treated as strategy income.
    pub fn realized_performance(&self, owner: &StrategyId) -> Result<Json> {
        let book = self.ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "strategy book",
        })?;
        let mut pnl = if self.is_perp() {
            self.perp_realized(owner)?
        } else {
            self.spot_realized(owner, book)?
        };
        let funding = self
            .account_observations
            .settled_funding(owner, self.ledger.strategies().nth(1).is_none())?;
        if funding.is_none() {
            pnl.issues.push("HISTORICAL_FUNDING_OWNER_UNKNOWN");
        }
        // Keep booked funding and attributed trade amounts visible. A disputed
        // wallet cannot establish the net settlement of a perpetual account.
        let pending_reconciliation = self.is_perp() && self.account_observations.unresolved();
        if pending_reconciliation {
            pnl.issues.push("PERP_ACCOUNT_RECONCILIATION_PENDING");
        }
        let pending_redemption_fee = !self.account_observations.reverted_fees.is_empty();
        if pending_redemption_fee {
            pnl.issues.push("REVERTED_REDEMPTION_FEE_UNATTRIBUTED");
        }
        let mut pending_fees: BTreeMap<AssetId, Cash> = BTreeMap::new();
        let mut pending_count = 0;
        for (_, report, _) in self
            .pending_fills
            .values()
            .filter(|(id, _, _)| self.order(id).is_some_and(|order| &order.strategy == owner))
        {
            pending_count += 1;
            if !report.fee.is_zero() {
                let total = pending_fees.entry(report.fee_asset.clone()).or_default();
                *total = total.checked_add(report.fee)?;
            }
        }
        let missing_fills = self
            .orders
            .values()
            .any(|o| &o.strategy == owner && o.state.is_terminal() && !o.terminal_fills_complete());
        let awaiting_fee = self.paper_quote_fee_pending(owner);
        if awaiting_fee {
            pnl.issues.push("PAPER_QUOTE_FEE_PENDING");
        }
        let complete = pending_count == 0 && !missing_fills && !awaiting_fee;
        if pending_count > 0 {
            pnl.issues.push("FILL_PENDING_SETTLEMENT");
        }
        if missing_fills {
            pnl.issues.push("MISSING_TERMINAL_FILL_DETAILS");
        }
        if !complete {
            pnl.buy_fees = None;
            pnl.sell_fees = None;
            pnl.native_complete = false;
        }
        let fees = pnl
            .buy_fees
            .zip(pnl.sell_fees)
            .map(|(buy, sell)| buy.checked_add(sell))
            .transpose()?;
        let gross = if self.unvalued_redemption(owner)? {
            pnl.issues.push("UNVALUED_REDEMPTION_COLLATERAL");
            None
        } else {
            complete.then_some(pnl.gross)
        };
        let net = gross
            .filter(|_| !pending_reconciliation && !pending_redemption_fee)
            .zip(fees)
            .zip(funding)
            .map(|((gross, fees), funding)| gross.checked_sub(fees)?.checked_add(funding))
            .transpose()?;
        let mut row = Json::object();
        if pending_count > 0 {
            row = row.set("pending_fill_count", Json::int(pending_count)).set(
                "pending_fees_by_asset",
                asset_amounts(pending_fees.iter().map(|(asset, &n)| (asset, n))),
            );
        }
        // A change of ownership closes no trade. Reconcile the sold or
        // redeemed FIFO basis to gross proceeds separately from entry fees.
        // Missing payout evidence makes the denominator unavailable only.
        let basis = if !self.is_perp() && pnl.issues.is_empty() && book.non_quote_fees.is_empty()
            && book.lots.iter().all(|lot| lot.fill_ref.is_some())
        {
            let flows = self.capital.position_transfer_flows(owner)?;
            let closed = book.lifetime_bought.checked_add(flows.cost_in)
                .and_then(|v| v.checked_sub(flows.cost_out))
                .and_then(|v| v.checked_sub(book.deployed_cost(Cash::ZERO, true)?)).ok();
            let proceeds = self.quote_redemption_proceeds(owner)
                .and_then(|paid| book.lifetime_sold.checked_add(paid)).ok();
            closed.filter(|v| v.is_positive() && proceeds.is_some()
                && gross.is_some_and(|g| v.checked_add(g).ok() == proceeds))
        } else { None };
        Ok(row
            .set("closed_entry_cost", amount(basis))
            .set("strategy", Json::str(owner.as_str()))
            .set("quote_asset", Json::str(self.config.quote.as_str()))
            .set("pnl_schema", Json::str("myrmeon-realized-performance/1"))
            .set(
                "realized_pnl_basis",
                Json::str("NET_OF_ATTRIBUTED_FILL_FEES_PLUS_SETTLED_FUNDING"),
            )
            .set(
                "fee_allocation",
                Json::str(if self.is_perp() {
                    "WEIGHTED_AVERAGE_OPEN_POSITION"
                } else {
                    "FIFO_DELIVERED_QUANTITY"
                }),
            )
            .set("gross_realized_pnl", amount(gross))
            .set("realized_buy_fees", amount(pnl.buy_fees))
            .set("realized_sell_fees", amount(pnl.sell_fees))
            .set("realized_fees", amount(fees))
            .set(
                "realized_fees_by_asset",
                if pnl.native_complete {
                    asset_amounts(pnl.native.iter().map(|(asset, &n)| (asset, n)))
                } else {
                    Json::Null
                },
            )
            .set("funding_cashflow", amount(funding))
            .set("net_realized_pnl", amount(net))
            .set("realized_pnl", amount(net))
            .set(
                "realized_pnl_status",
                Json::str(if pnl.issues.is_empty() {
                    "VALUED"
                } else {
                    "PARTIAL"
                }),
            )
            .set(
                "unavailable_reasons",
                Json::array(pnl.issues.into_iter().map(Json::str).collect()),
            )
            // Compatibility field: all quote-denominated trade fees paid, including
            // open inventory. The native breakdown never adds unlike currencies.
            .set("fees_paid", amount(Some(book.fees_paid)))
            .set(
                "fees_paid_by_asset",
                asset_amounts(
                    std::iter::once((&self.config.quote, book.fees_paid))
                        .chain(book.non_quote_fees.iter().map(|(asset, &n)| (asset, n))),
                ),
            ))
    }
}
