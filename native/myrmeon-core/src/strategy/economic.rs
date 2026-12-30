//! Read-only, strategy-scoped inputs transported on the existing market frame.
use super::*;

// Full-position indicative sweep. Keep partial depth unknown and the book unchanged.
pub(super) fn estimate(
    bids: &[crate::event::Level],
    asks: &[crate::event::Level],
    product: crate::ids::Product,
    position: i128,
    rate: crate::fixed::Bps,
    field: &str,
) -> Option<i128> {
    use crate::{
        fixed::Qty,
        ids::{Product, Side},
        simulation::{match_ioc, prediction_taker_fee, validate_book, FeeSchedule},
    };
    validate_book(bids, asks).ok()?;
    let (side, levels) = if position > 0 {
        (Side::Sell, bids)
    } else if position < 0 && product == Product::Perpetual {
        (Side::Buy, asks)
    } else {
        return None;
    };
    let qty = Qty::from_raw(position.checked_abs()?.try_into().ok()?);
    let sweep = match_ioc(
        side,
        levels.last()?.price,
        qty,
        bids,
        asks,
        &FeeSchedule { taker_bps: rate },
    )
    .ok()?;
    if sweep.filled_qty().ok()? != qty {
        return None;
    }
    let mut gross = Cash::ZERO;
    let mut fees = Cash::ZERO;
    for fill in sweep.fills {
        gross = gross.checked_add(fill.principal).ok()?;
        let fee = if product == Product::PredictionClaim {
            prediction_taker_fee(fill.qty, fill.price, rate).ok()?
        } else {
            fill.fee
        };
        fees = fees.checked_add(fee).ok()?;
    }
    let top = levels.first()?.price.mul_qty_floor(qty).ok()?;
    let impact = if side == Side::Sell {
        top.checked_sub(gross)
    } else {
        gross.checked_sub(top)
    }
    .ok()?;
    match field {
        "FEES" => Some(fees.raw()),
        "IMPACT" => Some(impact.raw().max(0)),
        "COST" => fees.raw().checked_add(impact.raw().max(0)),
        "NET_QUOTE" => {
            if side == Side::Sell {
                gross.raw().checked_sub(fees.raw())
            } else {
                gross.raw().checked_add(fees.raw())?.checked_neg()
            }
        }
        _ => None,
    }
}

#[test]
fn estimated_exit_requires_depth_and_prices_the_correct_side() {
    use crate::{
        event::Level,
        fixed::{Bps, Qty},
        ids::Product,
    };
    let level = |p: &str| Level {
        price: Price::parse(p).unwrap(),
        qty: Qty::parse("1").unwrap(),
    };
    let bids = [level("100"), level("99")];
    let asks = [level("101"), level("102")];
    let read = |n, field| estimate(&bids, &asks, Product::Perpetual, n * SCALE, Bps(100), field);
    assert_eq!(read(2, "NET_QUOTE"), Some(19701 * SCALE / 100));
    assert_eq!(read(-2, "NET_QUOTE"), Some(-20503 * SCALE / 100));
    assert_eq!(read(2, "COST"), Some(299 * SCALE / 100));
    assert_eq!(read(3, "COST"), None);
    assert_eq!(
        estimate(
            &[level("0.5")],
            &[],
            Product::PredictionClaim,
            SCALE,
            Bps(100),
            "FEES"
        ),
        Some(SCALE / 400)
    );
}

/// Periods are whole sample counts. Both engines truncate the increment toward zero.
pub(super) fn ema_step(prev: Option<i128>, input: i128, period: i128, max: i64) -> Option<i128> {
    if period < SCALE || period % SCALE != 0 || period / SCALE > i128::from(max) {
        return None;
    }
    let prev = prev.unwrap_or(input);
    prev.checked_add(
        input
            .checked_sub(prev)?
            .checked_mul(2)?
            .checked_div(period / SCALE + 1)?,
    )
}

use crate::{
    core::EconomicCore,
    fixed::SCALE,
    ids::{AssetId, InstrumentId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EconomicField {
    AverageEntry,
    CostBasis,
    Realized,
    Reserved,
    Projected,
    PendingNet,
    Unrealized,
    ScopeEquity,
    GrossOpen,
    ExitRequested,
    DecisionTimeSeconds,
    QuoteFeesPaid,
    SettledFunding,
    HeldSeconds,
    OpeningQty,
    High,
    Low,
    PeakPnl,
    TroughPnl,
}
const FIELDS: [(EconomicField, &str); 19] = [
    (EconomicField::AverageEntry, "POSITION_AVG_ENTRY_PRICE"),
    (EconomicField::CostBasis, "POSITION_COST_BASIS"),
    (EconomicField::Realized, "REALIZED_PNL"),
    (EconomicField::Reserved, "CASH_RESERVED"),
    (EconomicField::Projected, "PROJECTED_POSITION"),
    (EconomicField::PendingNet, "PENDING_NET_QUANTITY"),
    (EconomicField::Unrealized, "UNREALIZED_PNL"),
    (EconomicField::ScopeEquity, "EXECUTION_SCOPE_EQUITY"),
    (EconomicField::GrossOpen, "OPEN_ORDER_QUANTITY"),
    (EconomicField::ExitRequested, "EXIT_REQUESTED"),
    (EconomicField::DecisionTimeSeconds, "DECISION_TIME_SECONDS"),
    (EconomicField::QuoteFeesPaid, "QUOTE_FEES_PAID"),
    (EconomicField::SettledFunding, "SETTLED_FUNDING"),
    (EconomicField::HeldSeconds, "POSITION_HELD_SECONDS"),
    (EconomicField::OpeningQty, "POSITION_INITIAL_QUANTITY"),
    (EconomicField::High, "POSITION_HIGH"),
    (EconomicField::Low, "POSITION_LOW"),
    (EconomicField::PeakPnl, "MAX_UNREALIZED_PNL"),
    (EconomicField::TroughPnl, "MIN_UNREALIZED_PNL"),
];
impl EconomicField {
    pub(super) fn tracked(self) -> bool {
        matches!(
            self,
            Self::HeldSeconds
                | Self::OpeningQty
                | Self::High
                | Self::Low
                | Self::PeakPnl
                | Self::TroughPnl
        )
    }
    pub(super) fn parse(name: &str) -> Result<Self> {
        FIELDS
            .iter()
            .find(|(_, n)| *n == name)
            .map(|x| x.0)
            .ok_or_else(|| EconError::InvalidInput(format!("unknown economic field {name}")))
    }
    pub(super) fn name(self) -> &'static str {
        FIELDS[self as usize].1
    }
}
// Decision-sampled window, scoped to one strategy's fixed execution instrument.
// The account supplies settled quantity. Never infer a fill from an intent.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PositionWindow {
    initial: i128,
    start: i64,
    invalid: bool,
    ranges: [Option<i128>; 4],
}
impl PositionWindow {
    pub(super) fn requested(v: &Json) -> bool {
        match v {
            Json::Object(o) => {
                (v.str_field("kind") == Ok("ECONOMIC")
                    && v.str_field("field")
                        .and_then(EconomicField::parse)
                        .is_ok_and(EconomicField::tracked))
                    || o.values().any(Self::requested)
            }
            Json::Array(a) => a.iter().any(Self::requested),
            _ => false,
        }
    }
    pub(super) fn invalidate(&mut self) {
        self.invalid = true;
    }
    pub(super) fn observe(
        &mut self,
        now: i64,
        qty: i128,
        px: Option<i128>,
        econ: Option<EconomicInputs>,
    ) {
        let Some(econ) = econ else {
            self.invalidate();
            return;
        };
        if qty == 0 {
            *self = Self::default();
            return;
        }
        if self.invalid {
            return;
        }
        let pnl = econ.read(EconomicField::Unrealized);
        if qty.signum() != self.initial.signum() {
            *self = Self {
                initial: qty,
                start: now,
                invalid: false,
                ranges: [px, px, pnl, pnl],
            };
            return;
        }
        if now < self.start {
            self.invalidate();
            return;
        }
        for (offset, value) in [(0, px), (2, pnl)] {
            self.ranges[offset] = self.ranges[offset].zip(value).map(|(p, x)| p.max(x));
            self.ranges[offset + 1] = self.ranges[offset + 1].zip(value).map(|(p, x)| p.min(x));
        }
    }
    pub(super) fn read(&self, f: EconomicField, now: i64) -> Option<i128> {
        if self.invalid || self.initial == 0 || now < self.start {
            return None;
        }
        match f {
            EconomicField::HeldSeconds => Some((i128::from(now) - i128::from(self.start)) / 10),
            EconomicField::OpeningQty => Some(self.initial),
            EconomicField::High => self.ranges[0],
            EconomicField::Low => self.ranges[1],
            EconomicField::PeakPnl => self.ranges[2],
            EconomicField::TroughPnl => self.ranges[3],
            _ => None,
        }
    }
    pub(super) fn json(&self) -> Json {
        Json::object()
            .set("version", Json::int(1))
            .set("start", Json::int(self.start))
            .set("initial", Json::str(self.initial.to_string()))
            .set("invalid", Json::Bool(self.invalid))
            .set(
                "ranges",
                Json::array(
                    self.ranges
                        .iter()
                        .map(|v| v.map_or(Json::Null, |x| Json::str(x.to_string())))
                        .collect(),
                ),
            )
    }
    pub(super) fn restore(saved: &Json) -> Result<Self> {
        let err = || EconError::Unsupported("invalid position observation checkpoint");
        let v = saved.get("position_window").ok_or_else(err)?;
        let num = |x: &Json| {
            x.as_str()
                .and_then(|s| s.parse::<i128>().ok())
                .ok_or_else(err)
        };
        let mut s = Self {
            initial: num(v.get("initial").ok_or_else(err)?)?,
            start: v.int_field("start")?,
            invalid: v.bool_field("invalid")?,
            ..Self::default()
        };
        let a = v.get("ranges").and_then(Json::as_array).ok_or_else(err)?;
        if v.int_field("version")? != 1 || a.len() != 4 {
            return Err(err());
        }
        for (out, x) in s.ranges.iter_mut().zip(a) {
            if x != &Json::Null {
                *out = Some(num(x)?);
            }
        }
        for pair in s.ranges.chunks_exact(2) {
            if pair[0].is_some() != pair[1].is_some() || pair[0] < pair[1] {
                return Err(err());
            }
        }
        Ok(s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EconomicInputs([Option<i128>; FIELDS.len()]);
impl EconomicInputs {
    pub fn requested(value: &Json) -> bool {
        match value {
            Json::Object(fields) => {
                matches!(
                    value.get("kind").and_then(Json::as_str),
                    Some("ECONOMIC" | "EXIT_SLICE" | "PROTECT_POSITION_IOC" | "PLACE_NATIVE_BOUND")
                ) || fields.values().any(Self::requested)
            }
            Json::Array(rows) => rows.iter().any(Self::requested),
            _ => false,
        }
    }
    pub fn capture(
        core: &EconomicCore,
        strategy: &StrategyId,
        i: &InstrumentId,
        quote: &AssetId,
        (qty, projected): (Cash, Option<Cash>),
    ) -> Option<Self> {
        let book = core.ledger().strategy(strategy)?;
        let active = core.instrument_base(i)?;
        let balance = book.assets.balance(quote);
        if !balance.settlement_due.is_zero() {
            return None;
        }
        let (avg, cost) = if qty.is_zero() {
            (None, Some(0))
        } else if core.is_perp() {
            let p = core.perp().position(strategy, i).filter(|p| p.qty == qty)?;
            (
                p.entry_notional_raw
                    .map(|_| i128::from(p.entry_price.raw())),
                p.entry_notional_raw
                    .and_then(|v| v.checked_abs())
                    .map(|v| v / SCALE),
            )
        } else {
            match book.managed_lot_basis().ok()?.get(active) {
                Some((held, cost)) if *held == qty && qty.is_positive() => (
                    cost.raw().checked_mul(SCALE)?.checked_div(qty.raw()),
                    Some(cost.raw()),
                ),
                _ => (None, None),
            }
        };
        Some(Self([
            avg,
            cost,
            if core.is_perp() {
                core.perp().realized_pnl_for(strategy).ok().map(Cash::raw)
            } else {
                Some(book.realized_pnl.raw())
            },
            Some(balance.reserved.raw()),
            projected.map(Cash::raw),
            projected.and_then(|p| p.raw().checked_sub(qty.raw())),
            None,
            None,
            projected
                .and_then(|_| core.cached_gross_units(strategy, i))
                .map(Cash::raw),
            Some(0),
            None,
            Some(book.fees_paid.raw()),
            core.booked_funding(strategy).map(Cash::raw),
            None,
            None,
            None,
            None,
            None,
            None,
        ]))
    }
    // Quote balance plus this instrument only. Never expose other books or
    // claim that a partially priced multi-instrument portfolio has a known NAV.
    pub fn marked(
        mut self,
        core: &EconomicCore,
        strategy: &StrategyId,
        i: &InstrumentId,
        quote: &AssetId,
        qty: Cash,
        mark: Option<Price>,
    ) -> Self {
        let mut compute = || -> Option<()> {
            let book = core.ledger().strategy(strategy)?;
            let quote_total = book.assets.balance(quote).total().ok()?;
            let (value, pnl) = if qty.is_zero() {
                (Cash::ZERO, Some(Cash::ZERO))
            } else if core.is_perp() {
                let p = core.perp().position(strategy, i).filter(|p| p.qty == qty)?;
                (p.equity(mark?).ok()?, Some(p.unrealized_pnl(mark?).ok()?))
            } else {
                let value = Cash::from_raw(
                    qty.raw()
                        .checked_mul(i128::from(mark?.raw()))?
                        .checked_div(SCALE)?,
                );
                (
                    value,
                    self.read(EconomicField::CostBasis)
                        .and_then(|c| value.checked_sub(Cash::from_raw(c)).ok()),
                )
            };
            self.0[EconomicField::Unrealized as usize] = pnl.map(Cash::raw);
            self.0[EconomicField::ScopeEquity as usize] =
                quote_total.checked_add(value).ok().map(Cash::raw);
            Some(())
        };
        compute();
        self
    }
    pub fn read(self, f: EconomicField) -> Option<i128> {
        self.0[f as usize]
    }
    pub fn json(self) -> Json {
        FIELDS.iter().fold(Json::object(), |row, (f, k)| {
            if f.tracked()
                || *f == EconomicField::DecisionTimeSeconds
                || (*f == EconomicField::ExitRequested && self.read(*f) == Some(0))
            {
                return row;
            }
            row.set(
                *k,
                self.read(*f)
                    .map_or(Json::Null, |v| Json::str(Cash::from_raw(v).to_canonical())),
            )
        })
    }
    pub fn decode(value: &Json) -> Option<Self> {
        let mut out = [None; FIELDS.len()];
        for (f, k) in FIELDS {
            if f.tracked() || f == EconomicField::DecisionTimeSeconds {
                continue;
            }
            if f == EconomicField::ExitRequested {
                out[f as usize] = Some(match value.get(k) {
                    None => 0,
                    Some(v) => match v.as_str()? {
                        "1" => SCALE,
                        "0" => 0,
                        _ => return None,
                    },
                });
                continue;
            }
            if matches!(
                f,
                EconomicField::QuoteFeesPaid | EconomicField::SettledFunding
            ) && value.get(k).is_none()
            {
                continue;
            }
            out[f as usize] = match value.get(k)? {
                Json::Null => None,
                v => Some(Cash::parse(v.as_str()?).ok()?.raw()),
            };
        }
        Some(Self(out))
    }
}
