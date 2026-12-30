//! Independent perpetual-futures margin domain.
//!
//! Perpetual orders never touch the spot inventory algorithm: there is no base-asset
//! inventory and no FIFO cost basis. Instead each `(strategy, instrument)` pair carries
//! a signed position, a weighted entry price and explicitly posted initial margin in the
//! settlement (quote) asset. Realized PnL is recognized on reduce/close, unrealized PnL is
//! a pure exact-fixed-point read at a caller-supplied mark, and fees are accounted
//! separately for the life of the position.
//!
//! The type is deliberately dependency-free of `DomainLedger`: it computes the exact cash
//! movements (`margin_added`, `margin_released`, `realized_pnl`, `fee`) and the Economic
//! Core applies them to the owning strategy's quote sub-account in one turn. That keeps
//! the spot and perp algorithms separate while preserving a single cash authority.

use crate::error::{EconError, Result};
use crate::fixed::{Bps, Cash, Price};
use crate::ids::{InstrumentId, Side, StrategyId};
use crate::json::Json;
use std::collections::BTreeMap;

pub const PERP_STATE_SCHEMA: &str = "myrmeon-perp-state/1";

/// Per-order perpetual intent supplied by the caller through `EconomicCore::admit_perp`.
///
/// The spot decision action carries no reduce-only flag, so the Economic Core exposes a
/// separate entry point instead of changing the frozen `Action` record. Orders installed
/// with these flags persist them in the OMS and in the deterministic order snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerpOrderOptions {
    pub reduce_only: bool,
    pub close_only: bool,
}

impl PerpOrderOptions {
    pub fn reduce_only() -> PerpOrderOptions {
        PerpOrderOptions {
            reduce_only: true,
            close_only: false,
        }
    }

    pub fn close_only() -> PerpOrderOptions {
        PerpOrderOptions {
            reduce_only: true,
            close_only: true,
        }
    }

    pub fn to_json(self) -> Json {
        Json::object()
            .set("reduce_only", Json::Bool(self.reduce_only))
            .set("close_only", Json::Bool(self.close_only))
    }

    pub fn from_json(value: &Json) -> Result<PerpOrderOptions> {
        let options = PerpOrderOptions {
            reduce_only: value.bool_field("reduce_only")?,
            close_only: value.bool_field("close_only")?,
        };
        if options.close_only && !options.reduce_only {
            return Err(EconError::InvalidJson(
                "close-only intent without reduce-only".into(),
            ));
        }
        Ok(options)
    }
}

fn cash_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn cash_field(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

fn price_field(value: &Json, key: &str) -> Result<Price> {
    Price::parse(value.str_field(key)?)
}

fn instrument_field(value: &Json, key: &str) -> Result<InstrumentId> {
    InstrumentId::new(value.str_field(key)?)
}

fn divide_ceil(value: i128, denominator: i128) -> Option<i128> {
    if denominator == 0 {
        return None;
    }
    let quotient = value / denominator;
    let remainder = value % denominator;
    Some(if remainder != 0 && ((remainder < 0) == (denominator < 0)) {
        quotient + 1
    } else {
        quotient
    })
}

fn raw_field(value: &Json, name: &str) -> Result<i128> {
    value.str_field(name)?.parse::<i128>()
        .map_err(|_| EconError::InvalidInput(format!("invalid {name}")))
}

fn raw_notional(price: Price, qty: Cash) -> Result<i128> {
    i128::from(price.raw()).checked_mul(qty.raw()).ok_or(EconError::Overflow("perpetual notional"))
}

/// Split without constructing the potentially overflowing product of the full basis and quantity.
pub(crate) fn basis_share(basis: i128, part: i128, whole: i128) -> Result<i128> {
    if part == whole { return Ok(basis); }
    let remainder = (basis % whole).checked_mul(part).ok_or(EconError::Overflow("perpetual cost share"))?;
    (basis / whole).checked_mul(part).and_then(|q| q.checked_add(remainder / whole))
        .ok_or(EconError::Overflow("perpetual cost share"))
}

/// Approved margin parameters for one perpetual risk domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerpMarginParams {
    /// Initial margin as basis points of notional (e.g. 1000 = 10%).
    pub initial_margin_bps: Bps,
    /// Maintenance margin as basis points of notional; must not exceed initial margin.
    pub maintenance_margin_bps: Bps,
}

impl Default for PerpMarginParams {
    fn default() -> PerpMarginParams {
        PerpMarginParams {
            initial_margin_bps: Bps(1_000),
            maintenance_margin_bps: Bps(500),
        }
    }
}

impl PerpMarginParams {
    pub fn new(initial_margin_bps: Bps, maintenance_margin_bps: Bps) -> Result<PerpMarginParams> {
        if initial_margin_bps.raw() <= 0 || initial_margin_bps.raw() > 10_000 {
            return Err(EconError::InvalidInput(
                "perpetual initial margin must be in (0, 100%]".into(),
            ));
        }
        if maintenance_margin_bps.raw() < 0
            || maintenance_margin_bps.raw() > initial_margin_bps.raw()
        {
            return Err(EconError::InvalidInput(
                "maintenance margin must be within [0, initial]".into(),
            ));
        }
        Ok(PerpMarginParams {
            initial_margin_bps,
            maintenance_margin_bps,
        })
    }

    /// Ceiled initial margin for an absolute position notional.
    pub fn initial_margin(&self, price: Price, qty: Cash) -> Result<Cash> {
        Self::margin_for(price, qty, self.initial_margin_bps)
    }

    /// Ceiled maintenance margin for an absolute position notional.
    pub fn maintenance_margin(&self, price: Price, qty: Cash) -> Result<Cash> {
        Self::margin_for(price, qty, self.maintenance_margin_bps)
    }

    fn margin_for(price: Price, qty: Cash, bps: Bps) -> Result<Cash> {
        if qty.is_negative() {
            return Err(EconError::InvalidInput(
                "margin on a negative quantity".into(),
            ));
        }
        let notional = price.mul_qty_ceil(qty.to_qty()?)?;
        let product = notional
            .raw()
            .checked_mul(bps.raw() as i128)
            .ok_or(EconError::Overflow("perp margin"))?;
        let margin = divide_ceil(product, 10_000)
            .ok_or(EconError::DivisionByZero("perp margin"))?;
        Ok(Cash::from_raw(margin))
    }

    pub fn to_json(self) -> Json {
        Json::object()
            .set("initial_margin_bps", Json::int(self.initial_margin_bps.raw()))
            .set(
                "maintenance_margin_bps",
                Json::int(self.maintenance_margin_bps.raw()),
            )
    }

    /// Optional operator or research configuration. A serialized ledger snapshot uses
    /// from_json directly; it already carries the exact established requirements.
    pub fn configured(product: crate::ids::Product, block: Option<&Json>) -> Result<Self> {
        let Some(value)=block else {return Ok(Self::default());};
        if product!=crate::ids::Product::Perpetual {
            return Err(EconError::InvalidInput("perp margin settings require a perpetual product".into()));
        }
        value.config_fields("perp",&["initial_margin_bps","maintenance_margin_bps"])?;
        Self::from_json(value)
    }

    pub fn from_json(value: &Json) -> Result<PerpMarginParams> {
        PerpMarginParams::new(
            Bps(value.int_field("initial_margin_bps")?),
            Bps(value.int_field("maintenance_margin_bps")?),
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum PositionSide {
    #[default]
    Both,
    Long,
    Short,
}

impl PositionSide {
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "BOTH" => Ok(Self::Both),
            "LONG" => Ok(Self::Long),
            "SHORT" => Ok(Self::Short),
            _ => Err(EconError::InvalidInput(format!("unsupported perpetual position side {text}"))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Both => "BOTH",
            Self::Long => "LONG",
            Self::Short => "SHORT",
        }
    }

    pub fn reduces(self, side: Side) -> bool {
        matches!((self, side), (Self::Long, Side::Sell) | (Self::Short, Side::Buy))
    }
}

/// Signed position for one strategy in one perpetual instrument and position side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerpPosition {
    pub instrument: InstrumentId,
    pub position_side: PositionSide,
    /// Signed position: positive long, negative short, zero flat.
    pub qty: Cash,
    /// Weighted-average entry price; zero exactly when flat.
    pub entry_price: Price,
    /// Price atoms times quantity atoms (10^-16 quote units). Required for all persisted positions.
    pub entry_notional_raw: Option<i128>,
    /// Sub-cash-atom realized value carried to the next settlement.
    pub realized_remainder_raw: i128,
    /// Explicitly posted initial margin in the settlement asset.
    pub margin: Cash,
    pub realized_pnl: Cash,
    pub fees_paid: Cash,
    /// Quote fees carried by the remaining weighted-average position.
    pub(crate) open_entry_fees: Cash,
    pub opened_ns: i64,
    pub updated_ns: i64,
    pub fill_count: u64,
    pub position_epoch: u64,
}

impl PerpPosition {
    pub fn new(instrument: InstrumentId) -> PerpPosition {
        PerpPosition {
            instrument,
            position_side: PositionSide::Both,
            qty: Cash::ZERO,
            entry_price: Price::ZERO,
            entry_notional_raw: Some(0),
            realized_remainder_raw: 0,
            margin: Cash::ZERO,
            realized_pnl: Cash::ZERO,
            fees_paid: Cash::ZERO,
            open_entry_fees: Cash::ZERO,
            opened_ns: 0,
            updated_ns: 0,
            fill_count: 0,
            position_epoch: 0,
        }
    }

    pub fn is_flat(&self) -> bool {
        self.qty.is_zero()
    }

    pub fn is_long(&self) -> bool {
        self.qty.is_positive()
    }

    pub fn is_short(&self) -> bool {
        self.qty.is_negative()
    }

    pub fn abs_qty(&self) -> Result<Cash> {
        self.qty.abs()
    }

    /// Absolute notional at a supplied price (mark or entry).
    pub fn notional(&self, price: Price) -> Result<Cash> {
        price.mul_qty_ceil(self.abs_qty()?.to_qty()?)
    }

    pub fn entry_notional_ceil(&self) -> Result<Cash> {
        let raw = self.known_basis()?;
        Ok(Cash::from_raw(raw / crate::fixed::SCALE + i128::from(raw % crate::fixed::SCALE != 0)))
    }

    /// Unrealized PnL at an exact mark price.
    pub fn unrealized_pnl(&self, mark: Price) -> Result<Cash> {
        if self.is_flat() {
            return Ok(Cash::ZERO);
        }
        let abs_qty = self.abs_qty()?;
        let entry = self.known_basis()?;
        let marked = raw_notional(mark, abs_qty)?;
        let delta = if self.is_long() { marked - entry } else { entry - marked };
        Ok(Cash::from_raw(delta / crate::fixed::SCALE))
    }

    fn known_basis(&self) -> Result<i128> {
        self.entry_notional_raw
            .ok_or(EconError::NotFound { what: "verified perpetual entry notional" })
    }

    /// Position equity = posted margin + unrealized PnL at the mark.
    pub fn equity(&self, mark: Price) -> Result<Cash> {
        self.margin.checked_add(self.unrealized_pnl(mark)?)
    }

    pub fn maintenance_requirement(
        &self,
        mark: Price,
        params: PerpMarginParams,
    ) -> Result<Cash> {
        if self.is_flat() {
            return Ok(Cash::ZERO);
        }
        params.maintenance_margin(mark, self.abs_qty()?)
    }

    /// Fail closed when equity no longer covers the maintenance requirement.
    pub fn check_maintenance(&self, mark: Price, params: PerpMarginParams) -> Result<()> {
        if self.is_flat() {
            return Ok(());
        }
        let equity = self.equity(mark)?;
        let requirement = self.maintenance_requirement(mark, params)?;
        if equity < requirement {
            return Err(EconError::LimitExceeded {
                rule: "perp_maintenance_margin",
                limit: requirement.to_canonical(),
                observed: equity.to_canonical(),
            });
        }
        Ok(())
    }

    pub fn to_state_json(&self) -> Json {
        let mut body = Json::object();
        if self.position_side != PositionSide::Both {
            body = body.set("position_side", Json::str(self.position_side.as_str()));
        }
        if self.position_epoch != 0 {
            body = body.set("position_epoch", Json::int(self.position_epoch as i64));
        }
        if let Some(basis) = self.entry_notional_raw {
            body = body.set("entry_notional_raw", Json::str(basis.to_string()));
        }
        body.set("instrument", Json::str(self.instrument.as_str()))
            .set("open_entry_fees", cash_json(self.open_entry_fees))
            .set("realized_remainder_raw", Json::str(self.realized_remainder_raw.to_string()))
            .set("qty", cash_json(self.qty))
            .set("entry_price", Json::str(self.entry_price.to_canonical()))
            .set("margin", cash_json(self.margin))
            .set("realized_pnl", cash_json(self.realized_pnl))
            .set("fees_paid", cash_json(self.fees_paid))
            .set("opened_ns", Json::int(self.opened_ns))
            .set("updated_ns", Json::int(self.updated_ns))
            .set("fill_count", Json::int(self.fill_count as i64))
    }

    pub fn from_state_json(value: &Json) -> Result<PerpPosition> {
        if value.get("legacy_cash_adjustment").is_some() || value.get("legacy_display").is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: old perpetual position adjustment"));
        }
        let position = PerpPosition {
            instrument: instrument_field(value, "instrument")?,
            position_side: value.config_str("position_side")?.map(PositionSide::parse).transpose()?.unwrap_or_default(),
            qty: cash_field(value, "qty")?,
            entry_price: price_field(value, "entry_price")?,
            entry_notional_raw: Some(raw_field(value, "entry_notional_raw")?),
            realized_remainder_raw: raw_field(value, "realized_remainder_raw")?,
            margin: cash_field(value, "margin")?,
            realized_pnl: cash_field(value, "realized_pnl")?,
            fees_paid: cash_field(value, "fees_paid")?,
            open_entry_fees: cash_field(value, "open_entry_fees")?,
            opened_ns: value.int_field("opened_ns")?,
            updated_ns: value.int_field("updated_ns")?,
            fill_count: value.uint_field("fill_count")?,
            position_epoch: value.config_integer_in("position_epoch", 0, i64::MAX)?.unwrap_or(0) as u64,
        };
        position.check_self_consistency()?;
        Ok(position)
    }

    fn check_self_consistency(&self) -> Result<()> {
        if self.position_side == PositionSide::Long && self.qty.is_negative()
            || self.position_side == PositionSide::Short && self.qty.is_positive()
        {
            return Err(EconError::Conflict { what: "perpetual hedge position crossed its assigned side" });
        }
        if self.open_entry_fees.is_negative() || self.open_entry_fees > self.fees_paid
            || self.is_flat() && !self.open_entry_fees.is_zero()
        {
            return Err(EconError::Conflict { what: "inconsistent perpetual entry fees" });
        }
        let basis = self.known_basis()?;
        if self.realized_remainder_raw.unsigned_abs() >= crate::fixed::SCALE as u128
            || basis < 0 || (basis == 0) != self.is_flat()
            || !self.is_flat() && (self.fill_count == 0
                || basis / self.abs_qty()?.raw() != i128::from(self.entry_price.raw()))
        {
            return Err(EconError::Conflict { what: "inconsistent perpetual cost basis" });
        }
        if self.margin.is_negative() {
            return Err(EconError::Conflict {
                what: "negative perpetual margin",
            });
        }
        if self.is_flat() {
            if !self.margin.is_zero() {
                return Err(EconError::Conflict {
                    what: "flat perpetual position carries margin",
                });
            }
            if self.entry_price != Price::ZERO {
                return Err(EconError::Conflict {
                    what: "flat perpetual position carries entry price",
                });
            }
        } else if !self.entry_price.is_positive() || !self.margin.is_positive() {
            return Err(EconError::Conflict {
                what: "open perpetual position without entry price or margin",
            });
        }
        Ok(())
    }
}

/// Exact cash movements produced by one perpetual fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerpSettlement {
    /// New margin posted for an open/increase leg (consumed from the order reservation).
    pub margin_added: Cash,
    /// Margin returned for a reduce/close leg (credited to free cash).
    pub margin_released: Cash,
    /// Realized PnL for this fill (credited or debited in free cash).
    pub realized_pnl: Cash,
    /// Venue fee for this fill (consumed from the order reservation).
    pub fee: Cash,
    pub position_qty_after: Cash,
    pub entry_price_after: Price,
    /// True when the position closed completely.
    pub flat: bool,
}

impl PerpSettlement {
    pub fn to_json(self) -> Json {
        Json::object()
            .set("margin_added", cash_json(self.margin_added))
            .set("margin_released", cash_json(self.margin_released))
            .set("realized_pnl", cash_json(self.realized_pnl))
            .set("fee", cash_json(self.fee))
            .set("position_qty_after", cash_json(self.position_qty_after))
            .set(
                "entry_price_after",
                Json::str(self.entry_price_after.to_canonical()),
            )
            .set("flat", Json::Bool(self.flat))
    }

    pub fn from_json(value: &Json) -> Result<PerpSettlement> {
        Ok(PerpSettlement {
            margin_added: cash_field(value, "margin_added")?,
            margin_released: cash_field(value, "margin_released")?,
            realized_pnl: cash_field(value, "realized_pnl")?,
            fee: cash_field(value, "fee")?,
            position_qty_after: cash_field(value, "position_qty_after")?,
            entry_price_after: price_field(value, "entry_price_after")?,
            flat: value.bool_field("flat")?,
        })
    }
}

/// Per-strategy perpetual positions for one risk domain.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PerpLedger {
    positions: BTreeMap<StrategyId, BTreeMap<(InstrumentId, PositionSide), PerpPosition>>,
}

impl PerpLedger {
    pub fn new() -> PerpLedger {
        PerpLedger::default()
    }

    pub fn position(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
    ) -> Option<&PerpPosition> {
        self.position_on(strategy, instrument, PositionSide::Both)
    }

    pub fn position_on(&self, strategy: &StrategyId, instrument: &InstrumentId, position_side: PositionSide) -> Option<&PerpPosition> {
        self.positions.get(strategy)?.get(&(instrument.clone(), position_side))
    }

    pub(crate) fn position_mut(&mut self, owner: &StrategyId, instrument: &InstrumentId, position_side: PositionSide) -> Option<&mut PerpPosition> {
        self.positions.get_mut(owner)?.get_mut(&(instrument.clone(), position_side))
    }

    pub(crate) fn stage_position(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        position_side: PositionSide,
    ) -> PerpLedger {
        let mut staged = PerpLedger::new();
        if let Some(position) = self.position_on(strategy, instrument, position_side) {
            staged
                .positions
                .entry(strategy.clone())
                .or_default()
                .insert((instrument.clone(), position_side), position.clone());
        }
        staged
    }

    pub(crate) fn commit_position(&mut self, strategy: &StrategyId, mut staged: PerpLedger) {
        let positions = staged
            .positions
            .remove(strategy)
            .expect("prepared perpetual fill");
        self.positions
            .entry(strategy.clone())
            .or_default()
            .extend(positions);
    }

    pub fn signed_qty(&self, strategy: &StrategyId, instrument: &InstrumentId) -> Cash {
        self.position(strategy, instrument)
            .map(|position| position.qty)
            .unwrap_or(Cash::ZERO)
    }

    pub fn strategies(
        &self,
    ) -> impl Iterator<Item = (&StrategyId, &BTreeMap<(InstrumentId, PositionSide), PerpPosition>)> {
        self.positions.iter()
    }

    /// Flat iterator over every non-flat position (deterministic order).
    pub fn open_positions(&self) -> impl Iterator<Item = (&StrategyId, &PerpPosition)> {
        self.positions.iter().flat_map(|(strategy, by_instrument)| {
            by_instrument
                .values()
                .filter(|position| !position.is_flat())
                .map(move |position| (strategy, position))
        })
    }

    pub fn has_unknown_basis(&self) -> bool {
        self.strategies().any(|(_, positions)| positions.values().any(|p| p.entry_notional_raw.is_none()))
    }

    pub fn total_margin(&self) -> Result<Cash> {
        self.open_positions()
            .try_fold(Cash::ZERO, |acc, (_, position)| {
                acc.checked_add(position.margin)
            })
    }

    /// Gross close PnL across all symbols and position sides of one owner.
    /// Flat axes retain their realized result. Fees and funding have their own postings.
    pub fn realized_pnl_for(&self, strategy: &StrategyId) -> Result<Cash> {
        self.positions
            .get(strategy)
            .into_iter()
            .flat_map(|positions| positions.values())
            .try_fold(Cash::ZERO, |sum, position| sum.checked_add(position.realized_pnl))
    }

    pub fn total_realized_pnl(&self) -> Result<Cash> {
        let mut total = Cash::ZERO;
        for by_instrument in self.positions.values() {
            for position in by_instrument.values() {
                total = total.checked_add(position.realized_pnl)?;
            }
        }
        Ok(total)
    }

    pub fn total_fees_paid(&self) -> Result<Cash> {
        let mut total = Cash::ZERO;
        for by_instrument in self.positions.values() {
            for position in by_instrument.values() {
                total = total.checked_add(position.fees_paid)?;
            }
        }
        Ok(total)
    }

    /// Unrealized PnL for one strategy/instrument at an exact mark.
    pub fn unrealized_pnl(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        mark: Price,
    ) -> Result<Cash> {
        match self.position(strategy, instrument) {
            Some(position) => position.unrealized_pnl(mark),
            None => Ok(Cash::ZERO),
        }
    }

    /// Equity of one strategy in one instrument at an exact mark.
    pub fn equity(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        mark: Price,
    ) -> Result<Cash> {
        match self.position(strategy, instrument) {
            Some(position) => position.equity(mark),
            None => Ok(Cash::ZERO),
        }
    }

    /// Validate an order against the current position, reduce-only/close semantics and
    /// the no-flip rule before any reservation is taken.
    pub fn check_order(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        side: Side,
        qty: Cash,
        reduce_only: bool,
        close_only: bool,
    ) -> Result<()> {
        self.check_order_on(strategy, instrument, PositionSide::Both, side, qty, reduce_only, close_only)
    }

    pub fn check_order_on(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        position_side: PositionSide,
        side: Side,
        qty: Cash,
        reduce_only: bool,
        close_only: bool,
    ) -> Result<()> {
        if !qty.is_positive() {
            return Err(EconError::InvalidInput(
                "perpetual order quantity must be positive".into(),
            ));
        }
        if close_only && !reduce_only {
            return Err(EconError::InvalidInput(
                "close-only order must also be reduce-only".into(),
            ));
        }
        let current = self.position_on(strategy, instrument, position_side).map_or(Cash::ZERO, |p| p.qty);
        let abs_position = current.abs()?;
        let reduces = (current.is_positive() && side == Side::Sell)
            || (current.is_negative() && side == Side::Buy);
        let hedge_reduces = position_side.reduces(side);
        if position_side != PositionSide::Both && reduce_only && !hedge_reduces {
            return Err(EconError::InvalidInput("order side increases its selected hedge position".into()));
        }
        if reduce_only || hedge_reduces {
            if current.is_zero() {
                return Err(EconError::LimitExceeded {
                    rule: "perp_reduce_only_without_position",
                    limit: "0".into(),
                    observed: qty.to_canonical(),
                });
            }
            if !reduces {
                return Err(EconError::LimitExceeded {
                    rule: "perp_reduce_only_wrong_side",
                    limit: current.to_canonical(),
                    observed: side.as_str().to_string(),
                });
            }
            if qty > abs_position {
                return Err(EconError::LimitExceeded {
                    rule: "perp_reduce_only_exceeds_position",
                    limit: abs_position.to_canonical(),
                    observed: qty.to_canonical(),
                });
            }
            if close_only && qty != abs_position {
                return Err(EconError::LimitExceeded {
                    rule: "perp_close_only_incomplete",
                    limit: abs_position.to_canonical(),
                    observed: qty.to_canonical(),
                });
            }
        } else if reduces && qty > abs_position {
            return Err(EconError::LimitExceeded {
                rule: "perp_position_flip",
                limit: abs_position.to_canonical(),
                observed: qty.to_canonical(),
            });
        }
        Ok(())
    }

    /// Worst-case quote reservation for one perpetual order.
    ///
    /// Open/increase orders reserve initial margin plus the ceiled fee; reduce/close
    /// orders reserve only the fee because they never post new margin.
    pub fn order_requirement(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        params: PerpMarginParams,
        side: Side,
        price: Price,
        qty: Cash,
        reduce_only: bool,
        close_only: bool,
        fee_bps: Bps,
    ) -> Result<Cash> {
        self.order_requirement_on(strategy, instrument, PositionSide::Both, params, side, price, qty, reduce_only, close_only, fee_bps)
    }

    pub fn order_requirement_on(
        &self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        position_side: PositionSide,
        params: PerpMarginParams,
        side: Side,
        price: Price,
        qty: Cash,
        reduce_only: bool,
        close_only: bool,
        fee_bps: Bps,
    ) -> Result<Cash> {
        self.check_order_on(strategy, instrument, position_side, side, qty, reduce_only, close_only)?;
        let notional = price.mul_qty_ceil(qty.to_qty()?)?;
        let fee = notional.fee_ceil(fee_bps)?;
        let current = self.position_on(strategy, instrument, position_side).map_or(Cash::ZERO, |p| p.qty);
        let reduces = (current.is_positive() && side == Side::Sell)
            || (current.is_negative() && side == Side::Buy);
        if reduces || reduce_only {
            return Ok(fee);
        }
        let margin = params.initial_margin(price, qty)?;
        margin.checked_add(fee)
    }

    /// Apply one perpetual fill. Returns the exact cash movements the caller must book.
    ///
    /// An authenticated opposing execution closes the old basis first. A residual
    /// quantity starts at this execution price. Order admission separately limits exposure.
    pub fn settle_fill(
        &mut self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        params: PerpMarginParams,
        side: Side,
        qty: Cash,
        price: Price,
        fee: Cash,
        at_ns: i64,
    ) -> Result<PerpSettlement> {
        self.settle_fill_on(strategy, instrument, PositionSide::Both, params, side, qty, price, fee, at_ns)
    }

    pub fn settle_fill_on(
        &mut self,
        strategy: &StrategyId,
        instrument: &InstrumentId,
        position_side: PositionSide,
        params: PerpMarginParams,
        side: Side,
        qty: Cash,
        price: Price,
        fee: Cash,
        at_ns: i64,
    ) -> Result<PerpSettlement> {
        if !qty.is_positive() {
            return Err(EconError::InvalidInput(
                "perpetual fill quantity must be positive".into(),
            ));
        }
        if !price.is_positive() {
            return Err(EconError::InvalidInput(
                "perpetual fill price must be positive".into(),
            ));
        }
        if fee.is_negative() {
            return Err(EconError::InvalidInput(
                "negative perpetual fee".into(),
            ));
        }
        let mut position = self.position_on(strategy, instrument, position_side).cloned()
            .unwrap_or_else(|| PerpPosition { position_side, ..PerpPosition::new(instrument.clone()) });
        let current = position.qty;
        let old_qty = current.abs()?;
        let delta = if side == Side::Buy { qty } else { qty.checked_neg()? };
        let opposite = !current.is_zero() && current.is_positive() != delta.is_positive();
        let closed = if opposite { qty.min(old_qty) } else { Cash::ZERO };
        let opened = qty.checked_sub(closed)?;
        let old_basis = position.known_basis()?;
        let (consumed, released) = if closed.is_zero() {
            (0, Cash::ZERO)
        } else {
            (basis_share(old_basis, closed.raw(), old_qty.raw())?,
             Cash::from_raw(basis_share(position.margin.raw(), closed.raw(), old_qty.raw())?))
        };
        let closed_value = raw_notional(price, closed)?;
        let realized = if current.is_negative() { consumed - closed_value } else { closed_value - consumed };
        let realized = realized.checked_add(position.realized_remainder_raw)
            .ok_or(EconError::Overflow("perpetual realized PnL"))?;
        let realized_cash = Cash::from_raw(realized / crate::fixed::SCALE);
        let basis = (old_basis - consumed).checked_add(raw_notional(price, opened)?)
            .ok_or(EconError::Overflow("perpetual remaining entry notional"))?;
        let added = params.initial_margin(price, opened)?;
        // Use this exact settlement's close/open split, even if late reports from
        // different orders arrived out of timestamp order. Keep rounding on the open leg.
        let carried = if closed == old_qty {
            Cash::ZERO
        } else {
            let fees = position.open_entry_fees;
            let released = basis_share(fees.raw(), closed.raw(), old_qty.raw())?;
            fees.checked_sub(Cash::from_raw(released))?
        };
        let closing_fee = Cash::from_raw(basis_share(fee.raw(), closed.raw(), qty.raw())?);
        let opening_fee = fee.checked_sub(closing_fee)?;
        position.qty = current.checked_add(delta)?;
        position.entry_notional_raw = Some(basis);
        position.realized_remainder_raw = realized % crate::fixed::SCALE;
        position.entry_price = if position.is_flat() { Price::ZERO } else {
            Price::from_raw(i64::try_from(basis / position.abs_qty()?.raw())
                .map_err(|_| EconError::Overflow("perpetual display entry price"))?)
        };
        position.margin = position.margin.checked_sub(released)?.checked_add(added)?;
        position.realized_pnl = position.realized_pnl.checked_add(realized_cash)?;
        position.fees_paid = position.fees_paid.checked_add(fee)?;
        position.open_entry_fees = carried.checked_add(opening_fee)?;
        position.fill_count = position.fill_count.checked_add(1).ok_or(EconError::Overflow("perpetual fill count"))?;
        if current.is_zero() || (opposite && opened.is_positive()) {
            position.opened_ns = at_ns;
        }
        position.updated_ns = at_ns;
        position.check_self_consistency()?;
        let settlement = PerpSettlement {
            fee, realized_pnl: realized_cash, margin_added: added, margin_released: released,
            position_qty_after: position.qty, entry_price_after: position.entry_price, flat: position.is_flat(),
        };
        self.positions.entry(strategy.clone()).or_default().insert((instrument.clone(), position_side), position);
        Ok(settlement)
    }

    /// Reconcile a restored position with all installed executions on its own axis.
    /// Venue time cannot recover the original installation order of late fills.
    pub(crate) fn check_snapshot_fills<'a>(
        &'a self,
        orders: impl Iterator<Item = &'a crate::oms::OrderEntry>,
        params: PerpMarginParams,
    ) -> Result<()> {
        use crate::fixed::SCALE;

        #[derive(Default)]
        struct Totals {
            qty: Cash,
            fees: Cash,
            count: u64,
            value: Cash,
            fraction: i128,
            mixed: bool,
            margin: Cash,
        }

        let mismatch = || EconError::Conflict {
            what: "perpetual position disagrees with installed fills",
        };
        let mut totals = BTreeMap::new();
        for order in orders.filter(|o| !o.fills.is_empty()) {
            let key = (&order.strategy, &order.instrument, order.perp_position_side()?);
            let row = totals.entry(key).or_insert_with(Totals::default);
            for fill in &order.fills {
                if !fill.qty.is_positive() || !fill.price.is_positive() || fill.fee.is_negative() {
                    return Err(mismatch());
                }
                let delta = if order.side == Side::Buy { fill.qty } else { fill.qty.checked_neg()? };
                row.mixed |= !row.qty.is_zero() && row.qty.is_positive() != delta.is_positive();
                if !row.mixed {
                    row.margin = row.margin.checked_add(params.initial_margin(fill.price, fill.qty)?)?;
                }
                row.qty = row.qty.checked_add(delta)?;
                row.fees = row.fees.checked_add(fill.fee)?;
                row.count = row.count.checked_add(1).ok_or_else(mismatch)?;
                // Keep sub-atom value without multiplying lifetime turnover by SCALE.
                let raw = raw_notional(fill.price, delta)?;
                row.value = row.value.checked_add(Cash::from_raw(raw / SCALE))?;
                row.fraction = row.fraction.checked_add(raw % SCALE).ok_or_else(mismatch)?;
            }
        }

        for (owner, positions) in &self.positions {
            for ((instrument, side), position) in positions {
                let row = totals.remove(&(owner, instrument, *side)).ok_or_else(mismatch)?;
                // Signed purchases minus sales plus realized P&L equals signed open basis.
                let basis = position.known_basis()?;
                let signed = if position.is_short() { -basis } else { basis };
                let fraction = row.fraction.checked_add(position.realized_remainder_raw)
                    .and_then(|sum| sum.checked_sub(signed % SCALE))
                    .ok_or_else(mismatch)?;
                let value = row.value.checked_add(position.realized_pnl)?
                    .checked_add(Cash::from_raw(fraction / SCALE))?;
                // Margin and open fee shares after reductions depend on installation order.
                let opening_mismatch = !row.mixed
                    && (row.margin != position.margin || row.fees != position.open_entry_fees
                        || !position.realized_pnl.is_zero() || position.realized_remainder_raw != 0);
                if row.qty != position.qty || row.fees != position.fees_paid
                    || row.count != position.fill_count || opening_mismatch
                    || fraction % SCALE != 0 || value != Cash::from_raw(signed / SCALE)
                {
                    return Err(mismatch());
                }
            }
        }
        if !totals.is_empty() {
            return Err(mismatch());
        }
        Ok(())
    }

    /// Structural invariants for every stored position.
    pub fn check_invariants(&self) -> Result<()> {
        for by_instrument in self.positions.values() {
            for position in by_instrument.values() {
                position.check_self_consistency()?;
            }
        }
        Ok(())
    }

    /// Margin-breach check for every open position at one mark.
    pub fn check_all_margin(&self, mark: Price, params: PerpMarginParams) -> Result<()> {
        for (_, position) in self.open_positions() {
            position.check_maintenance(mark, params)?;
        }
        Ok(())
    }

    pub fn to_state_json(&self) -> Json {
        let strategies = self
            .positions
            .iter()
            .map(|(strategy, by_instrument)| {
                let positions = by_instrument
                    .values()
                    .map(PerpPosition::to_state_json)
                    .collect::<Vec<_>>();
                Json::object()
                    .set("strategy", Json::str(strategy.as_str()))
                    .set("positions", Json::array(positions))
            })
            .collect::<Vec<_>>();
        Json::object()
            .set("schema", Json::str(PERP_STATE_SCHEMA))
            .set("strategies", Json::array(strategies))
    }

    pub fn from_state_json(value: &Json) -> Result<PerpLedger> {
        if value.str_field("schema")? != PERP_STATE_SCHEMA {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible perpetual ledger"));
        }
        let mut ledger = PerpLedger::default();
        for entry in value
            .get("strategies")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing perp strategies".into()))?
        {
            let strategy = StrategyId::new(entry.str_field("strategy")?)?;
            let mut by_instrument = BTreeMap::new();
            for position_value in entry
                .get("positions")
                .and_then(Json::as_array)
                .ok_or_else(|| EconError::InvalidJson("missing perp positions".into()))?
            {
                let position = PerpPosition::from_state_json(position_value)?;
                if by_instrument
                    .insert((position.instrument.clone(), position.position_side), position)
                    .is_some()
                {
                    return Err(EconError::InvalidJson(
                        "duplicate perp position in snapshot".into(),
                    ));
                }
            }
            if ledger.positions.insert(strategy, by_instrument).is_some() {
                return Err(EconError::InvalidJson(
                    "duplicate perp strategy in snapshot".into(),
                ));
            }
        }
        ledger.check_invariants()?;
        Ok(ledger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strategy(name: &str) -> StrategyId {
        StrategyId::new(name).unwrap()
    }
    fn instrument() -> InstrumentId {
        InstrumentId::new("BTCUSDT-PERP").unwrap()
    }
    fn price(text: &str) -> Price {
        Price::parse(text).unwrap()
    }
    fn cash(text: &str) -> Cash {
        Cash::parse(text).unwrap()
    }
    fn params() -> PerpMarginParams {
        PerpMarginParams::new(Bps(1_000), Bps(500)).unwrap()
    }

    #[test]
    fn open_long_posts_margin_and_tracks_entry() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        let settlement = ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("2"), price("100"), cash("0.2"), 10)
            .unwrap();
        assert_eq!(settlement.margin_added, cash("20"));
        assert_eq!(settlement.position_qty_after, cash("2"));
        assert_eq!(settlement.entry_price_after, price("100"));
        assert!(!settlement.flat);
        let position = ledger.position(&s1, &btc).unwrap();
        assert!(position.is_long());
        assert_eq!(position.margin, cash("20"));
        assert_eq!(position.fees_paid, cash("0.2"));
        ledger.check_invariants().unwrap();
        // Increase at 200: weighted entry becomes 150; margin grows by 10% of 400 = 40.
        let settlement = ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("2"), price("200"), cash("0.2"), 20)
            .unwrap();
        assert_eq!(settlement.margin_added, cash("40"));
        assert_eq!(settlement.entry_price_after, price("150"));
        assert_eq!(ledger.position(&s1, &btc).unwrap().qty, cash("4"));
    }

    #[test]
    fn c7_gross_realized_includes_closed_axes_and_excludes_other_owners_and_fees() {
        let mut ledger = PerpLedger::new();
        let a = strategy("A");
        let b = strategy("B");
        let btc = instrument();
        let eth = InstrumentId::new("ETHUSDT-PERP").unwrap();
        assert_eq!(ledger.realized_pnl_for(&a).unwrap(), Cash::ZERO);
        for (owner, id, axis, side, px, expected) in [
            (&a, &btc, PositionSide::Long, Side::Buy, "100", "0"),
            (&a, &btc, PositionSide::Short, Side::Sell, "110", "0"),
            (&b, &btc, PositionSide::Both, Side::Buy, "80", "0"),
            (&b, &btc, PositionSide::Both, Side::Sell, "110", "0"),
            (&a, &btc, PositionSide::Long, Side::Sell, "97", "-3"),
            (&a, &btc, PositionSide::Short, Side::Buy, "108", "-1"),
            (&a, &eth, PositionSide::Both, Side::Buy, "15", "-1"),
            (&a, &eth, PositionSide::Both, Side::Sell, "14", "-2"),
            (&a, &btc, PositionSide::Long, Side::Buy, "95", "-2"),
        ] {
            ledger.settle_fill_on(owner, id, axis, params(), side, cash("1"), price(px), cash("0.01"), 10).unwrap();
            assert_eq!(ledger.realized_pnl_for(&a).unwrap(), cash(expected));
            ledger = PerpLedger::from_state_json(&ledger.to_state_json()).unwrap();
            assert_eq!(ledger.realized_pnl_for(&a).unwrap(), cash(expected));
        }
        assert_eq!(ledger.realized_pnl_for(&b).unwrap(), cash("30"));
    }

    #[test]
    fn reduce_realizes_exact_pnl_and_releases_margin() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("2"), price("100"), Cash::ZERO, 10)
            .unwrap();
        let settlement = ledger
            .settle_fill(&s1, &btc, params(), Side::Sell, cash("1"), price("120"), cash("0.1"), 20)
            .unwrap();
        assert_eq!(settlement.realized_pnl, cash("20"));
        assert_eq!(settlement.margin_released, cash("10"));
        assert_eq!(settlement.position_qty_after, cash("1"));
        let position = ledger.position(&s1, &btc).unwrap();
        assert_eq!(position.realized_pnl, cash("20"));
        assert_eq!(position.margin, cash("10"));
        // Unrealized at 130 is +30 on the remaining 1 contract; equity = 10 + 30.
        assert_eq!(position.unrealized_pnl(price("130")).unwrap(), cash("30"));
        assert_eq!(position.equity(price("130")).unwrap(), cash("40"));
        // Closing the rest realizes the remaining 30 and returns all margin.
        let settlement = ledger
            .settle_fill(&s1, &btc, params(), Side::Sell, cash("1"), price("130"), Cash::ZERO, 30)
            .unwrap();
        assert_eq!(settlement.realized_pnl, cash("30"));
        assert_eq!(settlement.margin_released, cash("10"));
        assert!(settlement.flat);
        let position = ledger.position(&s1, &btc).unwrap();
        assert!(position.is_flat());
        assert_eq!(position.margin, Cash::ZERO);
        assert_eq!(position.entry_price, Price::ZERO);
        assert_eq!(position.realized_pnl, cash("50"));
        ledger.check_invariants().unwrap();
    }

    #[test]
    fn short_position_unrealized_and_maintenance() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        ledger
            .settle_fill(&s1, &btc, params(), Side::Sell, cash("1"), price("100"), Cash::ZERO, 10)
            .unwrap();
        let position = ledger.position(&s1, &btc).unwrap();
        assert!(position.is_short());
        assert_eq!(position.unrealized_pnl(price("90")).unwrap(), cash("10"));
        assert_eq!(position.unrealized_pnl(price("110")).unwrap(), cash("-10"));
        // 10% margin at 100 = 10; at mark 190 equity is -80, maintenance 9.5 -> breach.
        assert!(position.check_maintenance(price("190"), params()).is_err());
        assert!(ledger.check_all_margin(price("190"), params()).is_err());
        ledger.check_all_margin(price("100"), params()).unwrap();
    }

    #[test]
    fn reduce_only_and_close_only_are_enforced() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        // No position: reduce-only and close-only must be rejected.
        assert!(ledger
            .check_order(&s1, &btc, Side::Sell, cash("1"), true, false)
            .is_err());
        ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("2"), price("100"), Cash::ZERO, 10)
            .unwrap();
        // Wrong side, excess and incomplete close are rejected.
        assert!(ledger
            .check_order(&s1, &btc, Side::Buy, cash("1"), true, false)
            .is_err());
        assert!(ledger
            .check_order(&s1, &btc, Side::Sell, cash("3"), true, false)
            .is_err());
        assert!(ledger
            .check_order(&s1, &btc, Side::Sell, cash("1"), true, true)
            .is_err());
        // Exact close-only is accepted and reserves only the fee.
        ledger
            .check_order(&s1, &btc, Side::Sell, cash("2"), true, true)
            .unwrap();
        assert_eq!(
            ledger
                .order_requirement(&s1, &btc, params(), Side::Sell, price("100"), cash("2"), true, true, Bps(10))
                .unwrap(),
            cash("0.2")
        );
        // An unflagged sell larger than the position would flip: rejected.
        assert!(ledger
            .check_order(&s1, &btc, Side::Sell, cash("3"), false, false)
            .is_err());
    }

    #[test]
    fn observed_flip_closes_old_basis_then_opens_only_the_residual() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("1"), price("100"), Cash::ZERO, 10)
            .unwrap();
        let flip = ledger.settle_fill(&s1, &btc, params(), Side::Sell, cash("2"), price("101"), Cash::ZERO, 20).unwrap();
        assert_eq!(flip.realized_pnl, cash("1"));
        assert_eq!(flip.position_qty_after, cash("-1"));
        assert_eq!(flip.entry_price_after, price("101"));
    }

    #[test]
    fn strategies_are_isolated_inside_one_perp_domain() {
        let mut ledger = PerpLedger::new();
        let a = strategy("a");
        let b = strategy("b");
        let btc = instrument();
        ledger
            .settle_fill(&a, &btc, params(), Side::Buy, cash("1"), price("100"), Cash::ZERO, 10)
            .unwrap();
        assert_eq!(ledger.signed_qty(&a, &btc), cash("1"));
        assert_eq!(ledger.signed_qty(&b, &btc), Cash::ZERO);
        // b cannot reduce a's position.
        assert!(ledger
            .check_order(&b, &btc, Side::Sell, cash("1"), true, true)
            .is_err());
        assert_eq!(ledger.total_margin().unwrap(), cash("10"));
    }

    #[test]
    fn perp_state_json_roundtrips_exactly() {
        let mut ledger = PerpLedger::new();
        let s1 = strategy("s1");
        let btc = instrument();
        ledger
            .settle_fill(&s1, &btc, params(), Side::Sell, cash("3"), price("250"), cash("0.3"), 10)
            .unwrap();
        ledger
            .settle_fill(&s1, &btc, params(), Side::Buy, cash("1"), price("200"), cash("0.1"), 20)
            .unwrap();
        let encoded = ledger.to_state_json();
        let decoded = PerpLedger::from_state_json(&encoded).unwrap();
        assert_eq!(decoded, ledger);
        assert_eq!(decoded.to_state_json().canonical_string(), encoded.canonical_string());
        let params_encoded = params().to_json();
        assert_eq!(
            PerpMarginParams::from_json(&params_encoded).unwrap(),
            params()
        );
        assert!(PerpMarginParams::new(Bps(0), Bps(0)).is_err());
        assert!(PerpMarginParams::new(Bps(1_000), Bps(1_001)).is_err());
    }
}
