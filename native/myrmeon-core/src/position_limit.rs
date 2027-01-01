//! Derived local exposure. No history or venue reads at order admission.
use super::*;
use std::collections::BTreeMap;

pub const VERSION: &str = "myrmeon-risk/2";

// Display prices truncate weighted averages. Compare the two rounded-up
// notionals on each axis before summing so one hedge cannot mask the other.
pub(super) fn perp_axis_notional(
    position: &crate::perp::PerpPosition,
    order_price: Price,
) -> Result<Cash> {
    let basis = position.entry_notional_ceil()?;
    Ok(basis.max(position.notional(order_price)?))
}

#[derive(Default, Debug, Clone, Copy)]
struct Exposure {
    cash: Cash,
    qty: Cash,
}
impl Exposure {
    fn change(&mut self, old: Self, new: Self) -> Result<()> {
        self.cash = self.cash.checked_sub(old.cash)?.checked_add(new.cash)?;
        self.qty = self.qty.checked_sub(old.qty)?.checked_add(new.qty)?;
        if self.cash.is_negative() || self.qty.is_negative() {
            return Err(EconError::Conflict {
                what: "inconsistent position index",
            });
        }
        Ok(())
    }
}

// Aggregated native reports are not proof of which OTO leg filled.
// Maximize remaining obligation over the possible allocations of those fills.
fn list_remainder(
    total: Cash,
    working: Cash,
    qty: Cash,
    first: Price,
    second: Price,
    unspent: Cash,
) -> Result<Cash> {
    let pending = total.checked_sub(working)?;
    if pending.is_negative() || qty > total || unspent.is_negative() {
        return Err(EconError::Conflict {
            what: "invalid contingent remainder",
        });
    }
    let a = if first >= second {
        working.min(qty)
    } else {
        qty.checked_sub(pending)?.max(Cash::ZERO)
    };
    let b = qty.checked_sub(a)?;
    Ok(first
        .mul_qty_ceil(cash_to_qty(a)?)?
        .checked_add(second.mul_qty_ceil(cash_to_qty(b)?)?)?
        .min(unspent))
}

#[test]
fn pending_fill_report_can_arrive_before_working_leg() {
    let c = |s| Cash::parse(s).unwrap();
    let hi = Price::parse("120").unwrap();
    let lo = Price::parse("80").unwrap();
    for (a, b) in [(hi, lo), (lo, hi)] {
        assert_eq!(
            list_remainder(c("2"), c("1"), c("1"), a, b, c("120")).unwrap(),
            c("120")
        );
        assert_eq!(
            list_remainder(c("2"), c("1"), c("1"), a, b, c("80")).unwrap(),
            c("80")
        );
    }
}
fn remaining(order: &OrderEntry, fee: Bps) -> Result<Exposure> {
    let qty = order.outstanding_qty()?;
    let cash = match order.product {
        Product::PredictionClaim if order.buy_budget.is_some() => order.reserved_cash,
        Product::PredictionClaim => {
            let principal = order.price.mul_qty_ceil(cash_to_qty(qty)?)?;
            principal.checked_add(principal.fee_ceil(fee)?)?
        }
        Product::Perpetual => order
            .confirmed_working_price
            .unwrap_or(order.price)
            .mul_qty_ceil(cash_to_qty(qty)?)?,
        Product::Spot => {
            if let Some(b) = order.buy_budget {
                b.max_principal.checked_sub(order.spent_principal)?
            } else if let Some(terms) = order.native_order.as_ref().filter(|terms| {
                terms.exchange_order_count() > 1 || terms.quote_notional_limit.is_some()
            }) {
                let cap = match terms.quote_notional_limit {
                    Some(v) => v,
                    None => terms
                        .list_principal(order.price, order.qty_as_qty()?)?
                        .ok_or(EconError::NotFound {
                            what: "list principal",
                        })?,
                };
                // Payment consumed from this exact reservation, excluding quote fees.
                if let Some(working) = terms.working_qty {
                    let working_price = terms.working.as_ref().and_then(|v| v.price).ok_or(
                        EconError::NotFound {
                            what: "working limit",
                        },
                    )?;
                    let pending_price = terms
                        .pending
                        .as_ref()
                        .and_then(|v| v.price)
                        .or_else(|| terms.leg_bound())
                        .ok_or(EconError::NotFound {
                            what: "pending limit",
                        })?;
                    list_remainder(
                        order.qty,
                        Cash::from(working),
                        qty,
                        working_price,
                        pending_price,
                        cap.checked_sub(order.spent_principal)?,
                    )?
                } else if terms.exchange_order_count() > 1 {
                    terms
                        .leg_bound()
                        .ok_or(EconError::NotFound { what: "OCO bound" })?
                        .mul_qty_ceil(cash_to_qty(qty)?)?
                } else {
                    cap.checked_sub(order.spent_principal)?.max(Cash::ZERO)
                }
            } else {
                order.price.mul_qty_ceil(cash_to_qty(qty)?)?
            }
        }
    };
    Ok(Exposure {
        cash,
        qty: if order.product == Product::Perpetual {
            qty
        } else {
            Cash::ZERO
        },
    })
}

#[derive(Default, Debug, Clone)]
pub(super) struct Outstanding {
    pub(super) fee: Bps,
    pub(super) claim_fees: BTreeMap<InstrumentId, Bps>,
    symbols: BTreeMap<InstrumentId, (Exposure, BTreeMap<StrategyId, Exposure>)>,
    pub(super) invalid: bool,
}
impl Outstanding {
    // Clearing order rows during recovery must preserve restored market bindings.
    pub(super) fn clear_orders(&mut self) {
        self.symbols.clear();
        self.invalid = false;
    }

    fn exposure(&self, order: &OrderEntry) -> Result<Exposure> {
        let fee = self.claim_fees.get(&order.instrument).copied().unwrap_or(self.fee);
        remaining(order, fee)
    }

    pub(super) fn adjust(&mut self, o: &OrderEntry, add: bool) {
        if self.invalid
            || o.reduce_only
            || o.product != Product::Perpetual && o.side != Side::Buy
            || !o.is_open() && o.terminal_fills_complete() && o.reserved_cash.is_zero()
        {
            return;
        }
        let update = || -> Result<()> {
            let amount = self.exposure(o)?;
            let (old, new) = if add {
                (Exposure::default(), amount)
            } else {
                (amount, Exposure::default())
            };
            let (account, owners) = self.symbols.entry(o.instrument.clone()).or_default();
            account.change(old, new)?;
            let owner = owners.entry(o.strategy.clone()).or_default();
            owner.change(old, new)?;
            if owner.cash.is_zero() && owner.qty.is_zero() {
                owners.remove(&o.strategy);
            }
            Ok(())
        };
        let mut update = update;
        if update().is_err() {
            self.invalid = true;
        }
    }
}

// Materialized from opening inventory at management/restore time and updated
// from the affected strategy only, after a committed FIFO change.
#[derive(Default, Debug, Clone)]
pub(super) struct Inventory {
    spot_marks: BTreeMap<InstrumentId, Price>,
    unproved: std::collections::BTreeSet<AssetId>,
    totals: BTreeMap<AssetId, (Exposure, BTreeMap<StrategyId, Exposure>)>,
    pub(super) invalid: bool,
}
impl Inventory {
    fn refresh(
        &mut self,
        ledger: &DomainLedger,
        owner: &StrategyId,
        base: &AssetId,
        pm: bool,
    ) -> Result<()> {
        let book = ledger.strategy(owner).ok_or(EconError::NotFound {
            what: "position owner",
        })?;
        let qty = book.assets.total(base)?;
        let cash = if pm {
            let (covered, cost) = book
                .managed_lot_basis()?
                .get(base)
                .copied()
                .unwrap_or_default();
            if covered != qty {
                return Err(EconError::Conflict {
                    what: "missing prediction FIFO basis",
                });
            }
            cost
        } else {
            Cash::ZERO
        };
        let (account, owners) = self.totals.entry(base.clone()).or_default();
        let next = Exposure { qty, cash };
        let prev = owners.insert(owner.clone(), next).unwrap_or_default();
        account.change(prev, next)
    }
}
impl EconomicCore {
    /// Service-only current valuation, independent of the original price band.
    pub fn set_spot_position_mark(&mut self, instrument: &InstrumentId, mark: Price) {
        if self
            .independent_spot_binding
            .as_ref()
            .is_some_and(|h| h.changed(instrument, mark))
        {
            self.independent_spot_binding = None;
        }
        if let Some(inv) = self.position_inventory.as_mut() {
            inv.spot_marks.insert(instrument.clone(), mark);
        }
    }
    /// The current trusted valuation used by the position limits for this instrument.
    pub fn spot_position_mark(&self, instrument: &InstrumentId) -> Option<Price> {
        self.position_inventory
            .as_ref()?
            .spot_marks
            .get(instrument)
            .copied()
    }
    pub(super) fn rebuild_position_inventory(&mut self) -> Result<()> {
        if self.position_inventory.is_none() {
            return Ok(());
        }
        let mut rebuilt = Inventory::default();
        let pm = self.config.descriptor.product == Product::PredictionClaim;
        let owners: Vec<_> = self
            .ledger
            .strategies()
            .map(|(owner, _)| owner.clone())
            .collect();
        for owner in owners {
            if pm {
                self.ledger.restore_managed_lot_basis(&owner)?;
            }
            let book = self.ledger.strategy(&owner).unwrap();
            for (asset, _) in book.assets.assets() {
                if asset != &self.config.quote
                    && (asset == &self.config.base
                        || self.additional_spot_bases.values().any(|b| b == asset))
                {
                    if rebuilt.refresh(&self.ledger, &owner, asset, pm).is_err() {
                        rebuilt.unproved.insert(asset.clone());
                    }
                }
            }
        }
        self.position_inventory = Some(Box::new(rebuilt));
        Ok(())
    }
    pub(super) fn refresh_position_inventory(&mut self, owner: &StrategyId, base: &AssetId) {
        if let Some(index) = self.position_inventory.as_mut() {
            if index
                .refresh(
                    &self.ledger,
                    owner,
                    base,
                    self.config.descriptor.product == Product::PredictionClaim,
                )
                .is_err()
            {
                index.unproved.insert(base.clone());
            }
        }
    }
    pub(super) fn perp_pending_exposure(
        &self, book_key: &StrategyId, instrument: &InstrumentId, position_side: PositionSide,
        side: Side, pending: &[PendingOrder], exclude: Option<LogicalOrderId>,
    ) -> Result<(Cash, Cash, Cash, bool)> {
        let mut same_qty = Cash::ZERO;
        let mut same_notional = Cash::ZERO;
        let mut opposite = false;
        let mut other_hedge_notional = Cash::ZERO;
        for order in self
            .orders
            .obligations()
            .chain(pending.iter().map(|p| &p.entry))
            .filter(|o| {
                Some(o.id) != exclude && o.strategy == *book_key && &o.instrument == instrument
            })
        {
            let qty_left = order.outstanding_qty()?;
            if qty_left.is_zero() {
                continue;
            }
            if order.perp_position_side()? != position_side {
                if !order.reduce_only {
                    other_hedge_notional = other_hedge_notional.checked_add(order.confirmed_working_price.unwrap_or(order.price).mul_qty_ceil(cash_to_qty(qty_left)?)?)?;
                }
                continue;
            }
            if order.side == side {
                same_qty = same_qty.checked_add(qty_left)?;
                same_notional = same_notional
                    .checked_add(order.confirmed_working_price.unwrap_or(order.price).mul_qty_ceil(cash_to_qty(qty_left)?)?)?;
            } else {
                opposite = true;
            }
        }
        Ok((same_qty, same_notional, other_hedge_notional, opposite))
    }

    /// Check a reserved order after a report. Its exposure is already in the
    /// outstanding index. Exclude it before reapplying the admission formula.
    pub fn installed_position_block(&self, id: &LogicalOrderId) -> Option<&'static str> {
        if self.orders.exposure.is_none() {
            return None;
        }
        let Some(o) = self.order(id) else { return Some("POSITION_LIMIT_UNPROVEN"); };
        if !o.is_open() || o.writer_started {
            return Some("POSITION_LIMIT_UNPROVEN");
        }
        self.installed_position_result(o, self.spot_position_mark(&o.instrument))
    }

    /// Preview a replacement Spot mark while the old mark is still installed.
    /// The writer must retire a failed review before publishing the new mark.
    pub fn installed_spot_position_block_at(
        &self, id: &LogicalOrderId, mark: Price,
    ) -> Option<&'static str> {
        let Some(o) = self.order(id) else { return Some("POSITION_LIMIT_UNPROVEN"); };
        if o.product != Product::Spot || !o.is_open() || o.writer_started
            || self.orders.exposure.is_none() || self.position_inventory.is_none()
        {
            return Some("POSITION_LIMIT_UNPROVEN");
        }
        self.installed_position_result(o, Some(mark))
    }

    fn installed_position_result(&self, o: &OrderEntry, reference: Option<Price>) -> Option<&'static str> {
        match self.position_check(o, reference, &[], true) {
            Ok(reason) => reason.map(|(code, _)| code),
            Err(_) => Some("POSITION_LIMIT_UNPROVEN"),
        }
    }

    pub(super) fn check_position_v2(
        &self,
        o: &OrderEntry,
        reference: Option<Price>,
        batch: &[PendingOrder],
    ) -> Result<Option<(&'static str, String)>> {
        let reference = self.spot_position_mark(&o.instrument).or(reference);
        self.position_check(o, reference, batch, false)
    }

    fn position_check(
        &self,
        o: &OrderEntry,
        reference: Option<Price>,
        batch: &[PendingOrder],
        installed: bool,
    ) -> Result<Option<(&'static str, String)>> {
        let Some(index) = self.orders.exposure.as_deref() else {
            return Ok(None);
        };
        if o.reduce_only || o.product != Product::Perpetual && o.side == Side::Sell {
            return Ok(None);
        }
        let basis = match o.product {
            Product::Spot => "spot_reference",
            Product::Perpetual => "gross_margin_notional",
            Product::PredictionClaim => "outcome_fifo_pUSD",
        };
        if index.invalid || self.position_inventory.as_ref().is_some_and(|v| v.invalid) {
            return Ok(Some((
                "POSITION_LIMIT_UNPROVEN",
                format!("basis={basis} reconcile position evidence"),
            )));
        }
        let limits = &self.config.limits;
        let base = self.instrument_base(&o.instrument).unwrap();
        if o.product == Product::Spot {
            if !reference.is_some_and(Price::is_positive) {
                return Ok(Some((
                    "POSITION_LIMIT_PRICE_REQUIRED",
                    "missing current trusted Spot reference".into(),
                )));
            }
            if o.native_order.as_ref().is_some_and(|terms| {
                if terms.exchange_order_count() > 1 {
                    [&terms.working, &terms.pending, &terms.above, &terms.below]
                        .into_iter()
                        .flatten()
                        .any(|leg| leg.price.is_none())
                } else {
                    !terms.has_limit_price(Product::Spot)
                        && terms.quote_notional_limit.is_none()
                        && o.buy_budget.is_none()
                }
            }) {
                return Ok(Some((
                    "POSITION_LIMIT_BOUND_REQUIRED",
                    "no proven maximum executable Spot principal".into(),
                )));
            }
        }
        if self
            .position_inventory
            .as_ref()
            .is_some_and(|v| v.unproved.contains(base))
        {
            return Ok(Some((
                "POSITION_LIMIT_COST_REQUIRED",
                format!("basis={basis} missing confirmed inventory basis"),
            )));
        }
        if limits.max_account_position_notional.is_positive()
            && self.pending_instruments.contains_key(&o.instrument)
        {
            return Ok(Some((
                "POSITION_LIMIT_PENDING_FILL",
                format!(
                    "scope=account basis={basis} instrument={} settlement outstanding",
                    o.instrument.as_str()
                ),
            )));
        }
        let own = index.exposure(o)?;
        let delta = own.cash;
        let mut provisional = Exposure::default();
        for order in batch.iter().map(|p| &p.entry).filter(|v| {
            v.instrument == o.instrument
                && !v.reduce_only
                && (v.side == Side::Buy || v.product == Product::Perpetual)
        }) {
            provisional.change(Exposure::default(), index.exposure(order)?)?;
        }
        for (scope, limit, aggregate) in [
            ("strategy", limits.max_position_notional, false),
            ("account", limits.max_account_position_notional, true),
        ] {
            if limit.is_zero() {
                continue;
            }
            // Preserve the established USD-M strategy algorithm (including hedge-side checks).
            if !aggregate && o.product == Product::Perpetual {
                if installed {
                    let (qty, cash, hedge, _) = self.perp_pending_exposure(
                        &o.strategy, &o.instrument, o.perp_position_side()?, o.side, &[], Some(o.id),
                    )?;
                    let occupied = self.perp.open_positions()
                        .filter(|(owner, p)| *owner == &o.strategy && p.instrument == o.instrument)
                        .try_fold(Cash::ZERO, |sum, (_, p)| sum.checked_add(perp_axis_notional(p, o.price)?))?;
                    let increase = cash.max(o.price.mul_qty_ceil(cash_to_qty(qty)?)?)
                        .checked_add(hedge)?.checked_add(delta)?;
                    if limits.check_position(occupied, increase).is_err() {
                        return Ok(Some(("POSITION_LIMIT", "scope=strategy basis=gross_margin_notional".into())));
                    }
                }
                continue;
            }
            let lookup = |(all, owners): &(Exposure, BTreeMap<StrategyId, Exposure>)| {
                if aggregate {
                    *all
                } else {
                    owners.get(&o.strategy).copied().unwrap_or_default()
                }
            };
            let mut pending = index
                .symbols
                .get(&o.instrument)
                .map(lookup)
                .unwrap_or_default();
            pending.change(if installed { own } else { Exposure::default() }, provisional)?;
            let mut held = self
                .position_inventory
                .as_ref()
                .and_then(|v| v.totals.get(base))
                .map(lookup)
                .unwrap_or_default();
            let occupied = match o.product {
                Product::Spot => {
                    if aggregate {
                        held.qty = held
                            .qty
                            .checked_add(self.ledger.unallocated(base))?
                            .checked_add(self.ledger.suspense(base).max(Cash::ZERO))?;
                    }
                    reference.unwrap().mul_qty_ceil(cash_to_qty(held.qty)?)?
                }
                Product::PredictionClaim => {
                    if self.ledger.unallocated(base).is_positive()
                        || !self.ledger.suspense(base).is_zero()
                    {
                        return Ok(Some((
                            "POSITION_LIMIT_COST_REQUIRED",
                            format!(
                                "scope={scope} basis={basis} missing confirmed initial cost for {}",
                                base.as_str()
                            ),
                        )));
                    }
                    held.cash
                }
                Product::Perpetual => {
                    pending.cash = pending
                        .cash
                        .max(o.price.mul_qty_ceil(cash_to_qty(pending.qty)?)?);
                    // A USD-M lane with any second funded book already fails
                    // structural_settlement_blocked before placement. Both axes
                    // of the only permitted sender count, even when net flat.
                    [PositionSide::Both, PositionSide::Long, PositionSide::Short]
                        .into_iter()
                        .filter_map(|axis| self.perp.position_on(&o.strategy, &o.instrument, axis))
                        .try_fold(Cash::ZERO, |sum, p| {
                            sum.checked_add(perp_axis_notional(p, o.price)?)
                        })?
                }
            };
            if occupied.checked_add(pending.cash)?.checked_add(delta)? > limit {
                return Ok(Some(("POSITION_LIMIT",format!("scope={scope} basis={basis} instrument={} occupied={} pending={} increment={} limit={}",o.instrument.as_str(),occupied.to_canonical(),pending.cash.to_canonical(),delta.to_canonical(),limit.to_canonical()))));
            }
        }
        Ok(None)
    }
}
