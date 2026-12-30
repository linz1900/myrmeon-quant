//! Read-only upper bounds for the native prediction account recovery gate.
use super::*;

/// An exclusive hold already charged to the order's own ledger. The fee buffer
/// is included in the amount. A sell holds shares and cannot spend its proceeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredictionRecoveryHold {
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub instrument: InstrumentId,
    pub side: Side,
    pub asset: AssetId,
    pub amount: Cash,
    pub fee_buffer: Cash,
}

impl EconomicCore {
    /// Return the complete set of local open liabilities or no proof at all.
    /// This does not certify venue inventory, authorize a write, release a hold,
    /// change order state or allow resending the original request.
    pub fn prediction_recovery_holds(&self) -> Option<Vec<PredictionRecoveryHold>> {
        let domain = &self.config.descriptor;
        if !self.live_claims()
            || domain.spot_fees != SpotFeePolicy::Quote
            || self.config.quote.as_str() != "pUSD"
            || self.has_unresolved_settlement()
            || self.has_pending_prediction_redemptions()
            || self.external_order_obligations().len() != 0
            || self.pending_installations() != 0
            || self.held_historical_input().is_some()
            || self.account_observations.unattributed_cost_count() != 0
            || self.capital.pending.is_some()
            || self.capital.pending_position_credit().is_some()
            || domain
                .settlement_assets
                .iter()
                .any(|a| !self.ledger.suspense(a).is_zero())
        {
            return None;
        }
        self.ledger.check_invariants().ok()?;
        self.check_capital_state().ok()?;
        // Compare aggregate reservations per (owner, asset), including two
        // unknown orders that would individually fit the same reserved amount.
        self.check_reservation_consistency().ok()?;
        let mut holds = Vec::new();
        let mut hashes = std::collections::BTreeSet::new();
        for order in self.recovery_obligations() {
            if order.venue_order_id.as_ref().is_some_and(|hash| !hashes.insert(hash.to_ascii_lowercase())) {
                return None;
            }
            holds.push(self.prediction_recovery_hold(order)?);
        }
        Some(holds)
    }

    /// Verify one original binding and its fee-inclusive upper bound. This
    /// cannot attest aggregate funding, custody, or another order's identity.
    pub fn prediction_order_hold(&self, id: &LogicalOrderId) -> Option<PredictionRecoveryHold> {
        self.prediction_recovery_hold(self.order(id)?)
    }

    fn prediction_recovery_hold(&self, order: &OrderEntry) -> Option<PredictionRecoveryHold> {
        let domain = &self.config.descriptor;
        if !self.live_claims()
            || domain.spot_fees != SpotFeePolicy::Quote
            || self.config.quote.as_str() != "pUSD"
            || !order.is_open()
            || order.product != Product::PredictionClaim
            || order.venue != domain.venue
            || order.reduce_only
            || order.close_only
            || order.close_activation_qty.is_some()
            || order.terminal_cumulative_qty.is_some()
            || !order.released.is_zero()
            || !order.reserved_fee.is_zero()
            || !order.price.is_positive()
            || order.price.raw() >= crate::fixed::SCALE as i64
            || self.order_by_client_id(order.client_order_id.as_str())?.id != order.id
        {
            return None;
        }
        if let Some(hash) = &order.venue_order_id {
            let id = hash.strip_prefix("0x")?;
            if id.len() != 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || id.bytes().all(|b| b == b'0')
                || self.order_by_venue_id(&order.instrument, hash)?.id != order.id
            {
                return None;
            }
        }
        let base = self.instrument_base(&order.instrument)?;
        if base == &self.config.quote {
            return None;
        }
        let rate = Bps::new(self.instrument_fee_bps(&order.instrument).ok()?.raw()).ok()?;
        if let Some(terms) = &order.native_order {
            terms
                .validate(
                    &order.venue,
                    order.product,
                    order.side,
                    order.buy_budget.is_some(),
                    order.reduce_only,
                )
                .ok()?;
        } else if order.side == Side::Buy && order.buy_budget.is_none() {
            // An implicit FAK buy spends a pUSD budget, never a share count.
            return None;
        }

        // Use posted native consideration only. Never estimate an earlier fill
        // from the limit price, and never credit possible incoming assets.
        let (mut filled, mut spent, mut fees) = (Cash::ZERO, Cash::ZERO, Cash::ZERO);
        for fill in &order.fills {
            let gross = fill.gross_quote?;
            if !gross.is_positive()
                || !fill.qty.is_positive()
                || fill.fee.is_negative()
                || fill.fee_asset != self.config.quote
                || order.venue_order_id.as_ref() != Some(&fill.venue_order_id)
                || fill.fee > gross.fee_ceil(rate).ok()?
            {
                return None;
            }
            filled = filled.checked_add(fill.qty).ok()?;
            spent = spent.checked_add(gross).ok()?;
            fees = fees.checked_add(fill.fee).ok()?;
        }
        if filled != order.filled_qty || fees != order.fees {
            return None;
        }

        let (asset, amount, fee_buffer) = match order.side {
            Side::Buy => {
                if !order.reserved_qty.is_zero() {
                    return None;
                }
                let (original, remaining) = if let Some(budget) = order.buy_budget {
                    if !order.qty.is_zero()
                        || order.spent_principal != spent
                        || crate::event::BuyBudget::fund(budget.total, rate).ok()? != budget
                    {
                        return None;
                    }
                    (budget.total, budget.max_principal.checked_sub(spent).ok()?)
                } else {
                    if !order.spent_principal.is_zero() || order.qty <= filled {
                        return None;
                    }
                    let full = order
                        .price
                        .mul_qty_ceil(cash_to_qty(order.qty).ok()?)
                        .ok()?;
                    let remaining = order
                        .price
                        .mul_qty_ceil(cash_to_qty(order.outstanding_qty().ok()?).ok()?)
                        .ok()?;
                    (self.spot_buy_hold(full, rate).ok()?.1, remaining)
                };
                let amount = original.checked_sub(spent).ok()?.checked_sub(fees).ok()?;
                if !remaining.is_positive()
                    || amount != order.reserved_cash
                    || amount < self.spot_buy_hold(remaining, rate).ok()?.1
                {
                    return None;
                }
                (
                    self.config.quote.clone(),
                    amount,
                    amount.checked_sub(remaining).ok()?,
                )
            }
            Side::Sell => {
                // Quote fees are deducted from realized proceeds only. The
                // validated fee rate is at most 100% of gross consideration.
                if order.buy_budget.is_some()
                    || !order.spent_principal.is_zero()
                    || !order.reserved_cash.is_zero()
                    || order.qty <= filled
                    || order.reserved_qty
                        != self
                            .spot_sell_hold(order.qty.checked_sub(filled).ok()?)
                            .ok()?
                {
                    return None;
                }
                (base.clone(), order.reserved_qty, Cash::ZERO)
            }
        };
        Some(PredictionRecoveryHold {
            client_order_id: order.client_order_id.as_str().to_owned(),
            venue_order_id: order.venue_order_id.clone(),
            instrument: order.instrument.clone(),
            side: order.side,
            asset,
            amount,
            fee_buffer,
        })
    }
}
