//! Volatile proof that a personal Binance book is still funded. The signed
//! account observation never resolves an order, assigns an owner, credits a
//! fill or establishes historical coverage. Missing rows retain their FULL
//! local cost. Only a separate, freshly admitted order may spend the residue.
use super::*;
use crate::account_watch::{unavailable, Snapshot};
use myrmeon_core::{
    core::EconomicCore,
    event::SpotFeePolicy,
    fixed::Bps,
    ids::{LogicalOrderId, StrategyId},
    oms::{OrderEntry, OrderState},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Open {
    symbol: String,
    venue_id: String,
    side: Side,
    reduce_only: bool,
    kind: String,
    tif: String,
    qty: Cash,
    executed: Cash,
    price: Price,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    product: Product,
    by_client: BTreeMap<String, Open>,
    available_margin: Option<Cash>,
}

impl Observation {
    pub(super) fn read(
        product: Product,
        quote: &str,
        balances: &[Json],
        rows: &[Json],
    ) -> Result<Self> {
        let mut by_client = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for row in rows {
            let client = row.str_field("clientOrderId")?;
            let native = row.int_field("orderId")?;
            let symbol = row.str_field("symbol")?;
            let qty = Cash::parse(row.str_field("origQty")?)?;
            let executed = Cash::parse(row.str_field("executedQty")?)?;
            if client.is_empty()
                || native <= 0
                || !ids.insert((symbol, native))
                || executed.is_negative()
                || executed >= qty
                || row.str_field("status")?
                    != if executed.is_zero() {
                        "NEW"
                    } else {
                        "PARTIALLY_FILLED"
                    }
                || (product == Product::Spot && row.int_field("orderListId")? != -1)
                || (product == Product::Perpetual
                    && (row.str_field("positionSide")? != "BOTH"
                        || row.bool_field("closePosition")?))
            {
                return Err(unavailable());
            }
            let open = Open {
                symbol: symbol.into(),
                venue_id: native.to_string(),
                side: Side::parse(row.str_field("side")?)?,
                reduce_only: product == Product::Perpetual && row.bool_field("reduceOnly")?,
                kind: row.str_field("type")?.into(),
                tif: row.str_field("timeInForce")?.into(),
                qty,
                executed,
                price: Price::parse(row.str_field("price")?)?,
            };
            if by_client.insert(client.into(), open).is_some() {
                return Err(unavailable());
            }
        }
        let available_margin = match product {
            Product::Spot => None,
            Product::Perpetual => {
                let asset = balances
                    .iter()
                    .find(|r| r.str_field("asset") == Ok(quote))
                    .ok_or_else(unavailable)?;
                Some(Cash::parse(asset.str_field("availableBalance")?)?)
            }
            _ => return Err(unavailable()),
        };
        Ok(Self {
            product,
            by_client,
            available_margin,
        })
    }

    /// A bound is useful even when an order is absent from the open page.
    /// It is never a not-sent proof, and an extra row cannot impersonate an
    /// absent order by copying its client id, native id or strategy label.
    fn observed(&self, order: &OrderEntry) -> Result<Option<&Open>> {
        let Some(row) = self.by_client.get(order.client_order_id.as_str()) else {
            return Ok(None);
        };
        let terms = order.native_order.as_ref().ok_or_else(unavailable)?;
        if order
            .venue_order_id
            .as_ref()
            .is_some_and(|id| *id != row.venue_id)
            || row.symbol != order.instrument.as_str()
            || row.side != order.side
            || row.qty != order.qty
            || row.executed != order.filled_qty
            || row.reduce_only != order.reduce_only
            || row.price != order.price
            || row.kind != terms.order_type
            || row.tif != terms.time_in_force.as_deref().unwrap_or("GTC")
        {
            return Err(unavailable());
        }
        Ok(Some(row))
    }

    pub(crate) fn check(&self, snapshot: &Snapshot, core: &EconomicCore) -> Result<()> {
        let cfg = core.config();
        if cfg.descriptor.venue.as_str() != "binance"
            || cfg.descriptor.product != self.product
            || !cfg.descriptor.mode.uses_native_venue()
            || core.has_unresolved_settlement()
            || core.pending_installations() != 0
            || core.has_pending_prediction_redemptions()
            || core.external_order_obligations().len() != 0
            || core.held_historical_input().is_some()
            // A verified current-epoch range coexists with retained orders.
            // Coverage still comes from the account snapshot, never the label.
            || core.client_range_head().is_some() && (core.current_native_client_slots().is_none()
                || core.native_client_allocation_restricted())
            || core.client_range_pending()
            || (self.product == Product::Spot
                && core
                    .ledger()
                    .strategy(&StrategyId::new("desk-tickets")?)
                    .is_none())
        {
            return Err(unavailable());
        }
        let mut observed = BTreeSet::new();
        let mut held = BTreeMap::<AssetId, Cash>::new();
        let mut owners = BTreeMap::<(StrategyId, AssetId), Cash>::new();
        let mut visible = BTreeMap::<AssetId, Cash>::new();
        let mut reducing = BTreeMap::<InstrumentId, Cash>::new();
        for order in core.recovery_obligations() {
            if core.ledger().strategy(&order.strategy).is_none()
                || order.auth_generation == 0
                || order.auth_generation > core.auth_generation()
                || order.product != self.product
                || order.venue != cfg.descriptor.venue
                || core
                    .order_by_client_id(order.client_order_id.as_str())
                    .map(|o| o.id)
                    != Some(order.id)
            {
                return Err(unavailable());
            }
            let base = core
                .instrument_base(&order.instrument)
                .ok_or_else(unavailable)?;
            let (asset, amount, risk) = match self.product {
                Product::Spot => {
                    let (amount, principal) = spot_required(
                        order,
                        &cfg.descriptor.spot_fees,
                        core.instrument_fee_bps(&order.instrument)?,
                    )?;
                    (
                        if order.side == Side::Buy {
                            &cfg.quote
                        } else {
                            base
                        },
                        amount,
                        principal,
                    )
                }
                Product::Perpetual => {
                    let qty = remaining(order)?;
                    if core.perp_books().get(&order.instrument) != Some(&order.strategy)
                        || order.perp_position_side()? != PositionSide::Both
                    {
                        return Err(unavailable());
                    }
                    // Use the admission engine's position-aware calculation,
                    // including an opposing limit without an explicit flag.
                    let required = core.perp().order_requirement(
                        &order.strategy,
                        &order.instrument,
                        core.perp_params(),
                        order.side,
                        order.price,
                        qty,
                        order.reduce_only,
                        order.close_only,
                        cfg.fee_bps,
                    )?;
                    let fee = order
                        .price
                        .mul_qty_ceil(qty.to_qty()?)?
                        .fee_ceil(cfg.fee_bps)?;
                    let margin = required.checked_sub(fee)?;
                    if margin.is_zero() {
                        let position = core
                            .perp()
                            .position_on(&order.strategy, &order.instrument, PositionSide::Both)
                            .ok_or_else(unavailable)?;
                        let claimed = reducing.entry(order.instrument.clone()).or_default();
                        *claimed = reduce_claim(position.qty, order.side, *claimed, qty)?;
                    }
                    if order.reserved_cash < required
                        || !order.reserved_qty.is_zero()
                        || !order.reserved_fee.is_zero()
                    {
                        return Err(unavailable());
                    }
                    (&cfg.quote, order.reserved_cash, margin)
                }
                _ => return Err(unavailable()),
            };
            let mut debit = |asset: &AssetId, amount: Cash| -> Result<()> {
                if amount.is_positive() {
                    owners
                        .entry((order.strategy.clone(), asset.clone()))
                        .or_default()
                        .add_assign(amount)?;
                    held.entry(asset.clone()).or_default().add_assign(amount)?;
                }
                Ok(())
            };
            debit(asset, amount)?;
            if let SpotFeePolicy::Third { asset, .. } = &cfg.descriptor.spot_fees {
                debit(asset, order.reserved_fee)?;
            }
            if let Some(row) = self.observed(order)? {
                if core
                    .order_by_venue_id(&order.instrument, &row.venue_id)
                    .is_some_and(|other| other.id != order.id)
                    || !observed.insert((row.symbol.clone(), row.venue_id.clone()))
                {
                    return Err(unavailable());
                }
                visible.entry(asset.clone()).or_default().add_assign(risk)?;
            }
        }
        // Includes other Spot symbols (before route filtering) and USD-M
        // conditional orders. Neither can hide behind another local reserve.
        if observed.len() != self.by_client.len() || observed != snapshot.orders {
            return Err(unavailable());
        }
        // Sum separately for each ledger owner before comparing the wallet.
        // A different owner's surplus or matching account total is not a hold.
        for (owner, book) in core.ledger().strategies() {
            if core.strategy_identity_conflicted(owner) || core.settlement_blocked(owner) {
                return Err(unavailable());
            }
            for (asset, balance) in book.assets.assets() {
                if owners
                    .remove(&(owner.clone(), asset.clone()))
                    .unwrap_or_default()
                    != balance.reserved
                {
                    return Err(unavailable());
                }
            }
        }
        if !owners.is_empty() {
            return Err(unavailable());
        }
        for asset in core
            .ledger()
            .accounted_assets()
            .into_iter()
            .chain(held.keys().cloned())
        {
            let reserved = held.get(&asset).copied().unwrap_or_default();
            if core.ledger().allocated_reserved(&asset)? != reserved
                || !core.ledger().suspense(&asset).is_zero()
                || !snapshot.balances.contains_key(asset.as_str())
                    && !core.ledger().total(&asset)?.is_zero()
            {
                return Err(unavailable());
            }
        }
        for (name, total) in &snapshot.balances {
            let asset = AssetId::new(name)?;
            let locked = snapshot.locked.get(name).copied().ok_or_else(unavailable)?;
            let observed = visible.get(&asset).copied().unwrap_or_default();
            let reserved = held.get(&asset).copied().unwrap_or_default();
            if locked.is_negative() || locked > observed || observed > reserved || *total < reserved
            {
                return Err(unavailable());
            }
            if self.product == Product::Perpetual && asset == cfg.quote {
                // Account free margin must cover *all* local cash that the
                // venue has not already locked, including absent orders.
                let free = self.available_margin.ok_or_else(unavailable)?;
                if !margin_covers(free, core.ledger().total(&asset)?, locked)? {
                    return Err(unavailable());
                }
            }
        }
        Ok(())
    }
}

fn reduce_claim(position: Cash, side: Side, claimed: Cash, qty: Cash) -> Result<Cash> {
    let total = claimed.checked_add(qty)?;
    if !(position.is_positive() && side == Side::Sell
        || position.is_negative() && side == Side::Buy)
        || !qty.is_positive()
        || claimed.is_negative()
        || total > position.abs()?
    {
        return Err(unavailable());
    }
    Ok(total)
}

fn margin_covers(free: Cash, local: Cash, visible_lock: Cash) -> Result<bool> {
    Ok(!free.is_negative()
        && !visible_lock.is_negative()
        && visible_lock <= local
        && free >= local.checked_sub(visible_lock)?)
}

fn remaining(order: &OrderEntry) -> Result<Cash> {
    if !order.is_open()
        || order.filled_qty.is_negative()
        || order.qty <= order.filled_qty
        || !order.price.is_positive()
        || order.terminal_cumulative_qty.is_some()
        || order.close_activation_qty.is_some()
        || order.close_position_discrepancy
        || order.close_only
        || order.reduce_only && order.product != Product::Perpetual
        || order.perp_estimate.is_some()
        || !order.estimated_reserve_shortfall.is_zero()
        || order.buy_budget.is_some()
        || order.native_order.as_ref().is_some_and(|t| {
            !(t.order_type == "LIMIT"
                || order.product == Product::Perpetual
                    && order.reduce_only
                    && t.order_type == "MARKET"
                || order.product == Product::Spot
                    && (t.order_type == "LIMIT_MAKER"
                        || t.order_type == "MARKET"
                            && (order.side == Side::Sell || t.quote_notional_limit.is_some())))
                || t.exchange_order_count() != 1
                || t.price_match.is_some()
                || t.peg_price_type.is_some()
                || t.quote_order_qty.is_some()
                || t.sor == Some(true)
                || t.position_side.as_deref().is_some_and(|p| p != "BOTH")
        })
    {
        return Err(unavailable());
    }
    order.qty.checked_sub(order.filled_qty)
}

fn spot_required(order: &OrderEntry, policy: &SpotFeePolicy, rate: Bps) -> Result<(Cash, Cash)> {
    let qty = remaining(order)?;
    let (reserved, principal, pay_fee) = match order.side {
        Side::Buy if order.reserved_qty.is_zero() => (
            order.reserved_cash,
            match order
                .native_order
                .as_ref()
                .and_then(|t| t.quote_notional_limit)
            {
                Some(cap) => cap,
                None => order.price.mul_qty_ceil(qty.to_qty()?)?,
            },
            *policy == SpotFeePolicy::Quote,
        ),
        Side::Sell if order.reserved_cash.is_zero() => {
            (order.reserved_qty, qty, *policy == SpotFeePolicy::Base)
        }
        _ => return Err(unavailable()),
    };
    let bound = if pay_fee {
        principal.checked_add(principal.fee_ceil(rate)?)?
    } else {
        principal
    };
    let fee_ok = match policy {
        SpotFeePolicy::Third { max_per_order, .. } => order.reserved_fee >= *max_per_order,
        _ => order.reserved_fee.is_zero(),
    };
    if !fee_ok || bound > reserved || !principal.is_positive() {
        return Err(unavailable());
    }
    Ok((reserved, principal))
}

/// Captured on a fresh, matched watch cut. An admission may install another
/// fully funded order. It cannot erase or replace a previous reservation.
#[derive(Clone)]
pub(crate) struct Proof {
    snapshot: Snapshot,
    original: BTreeMap<LogicalOrderId, OrderEntry>,
}
impl Proof {
    pub(crate) fn capture(snapshot: &Snapshot, core: &EconomicCore) -> Self {
        Self {
            snapshot: snapshot.clone(),
            original: core
                .recovery_obligations()
                .map(|o| (o.id, o.clone()))
                .collect(),
        }
    }
    pub(crate) fn missing_clients(&self) -> impl Iterator<Item = &str> {
        self.original
            .values()
            .filter(|o| {
                o.is_open()
                    && self
                        .snapshot
                        .binance
                        .as_ref()
                        .is_some_and(|obs| !obs.by_client.contains_key(o.client_order_id.as_str()))
            })
            .map(|o| o.client_order_id.as_str())
    }
    /// Missing rows can be fully reserved, but cannot prove a working order.
    pub(crate) fn confirms_open(&self, order: &OrderEntry) -> bool {
        self.original.get(&order.id) == Some(order)
            && self.snapshot.binance.as_ref().is_some_and(|obs|
                obs.product == order.product && matches!(obs.observed(order), Ok(Some(_))))
    }

    pub(crate) fn still_funded(&self, core: &EconomicCore) -> bool {
        self.original
            .iter()
            .all(|(id, order)| core.order(id) == Some(order))
            && core.recovery_obligations().all(|o| {
                self.original.contains_key(&o.id)
                    || (o.strategy.as_str() == "desk-tickets"
                        || core.capital().confirmed_contract(&o.strategy).is_some())
                        && o.state == OrderState::Installed
                        && !o.writer_started
                        && !o.handed_off
                        && o.attempt_id.is_none()
                        && o.venue_order_id.is_none()
                        && o.filled_qty.is_zero()
            })
            && self.snapshot.compare_binance_holds(core) == Ok(None)
    }
}

#[cfg(test)]
#[test]
fn retained_reductions_cannot_claim_the_same_position_twice() {
    let c = |n| Cash::from_raw(n);
    for (position, side) in [(c(7), Side::Sell), (c(-7), Side::Buy)] {
        assert_eq!(reduce_claim(position, side, c(5), c(2)), Ok(c(7)));
        assert!(reduce_claim(position, side, c(5), c(3)).is_err());
        assert!(reduce_claim(position, side, c(0), c(0)).is_err());
    }
    assert!(reduce_claim(c(7), Side::Buy, c(0), c(2)).is_err());
    assert!(reduce_claim(c(-7), Side::Sell, c(0), c(2)).is_err());
}
