//! Shared exact wire quantities for offline validation and the native adapter.
use super::invalid;
use myrmeon_core::{error::Result, fixed::{Cash, Price, Qty, SCALE}, ids::Side};

#[cfg(feature = "polymarket-native")]
pub(super) fn tick_rule(field: &str, value: &str) -> Result<Price> {
    let raw = crate::instrument_precision::check(field, value)?;
    if raw <= 0 || i128::from(raw) > SCALE / 2 {
        return Err(invalid(&format!("{field}={value}: expected 0.00000001..0.5")));
    }
    Ok(Price::from_raw(raw))
}

#[derive(Clone, Copy)]
pub(crate) enum OrderTarget {
    BuyCollateral(Cash),
    Shares(Side, Qty),
}

pub(crate) fn wire_amounts(
    target: impl Into<OrderTarget>,
    limit: Price,
    tick: Price,
) -> Result<(Side, u128, u128)> {
    let p = i128::from(limit.raw());
    let step = i128::from(tick.raw());
    if step <= 0 || p < step || p > SCALE - step || p % step != 0 {
        return Err(invalid(&format!(
            "limit price outside market grid: price={} tick_size={} expected tick_size..1-tick_size",
            limit.to_canonical(), tick.to_canonical()
        )));
    }
    let (side, size, quote_budget) = match target.into() {
        OrderTarget::BuyCollateral(budget) => (Side::Buy, budget.raw(), true),
        OrderTarget::Shares(side, shares) => (side, i128::from(shares.raw()), false),
    };
    if size <= 0 || size % 100 != 0 {
        return Err(invalid(
            "maker amount is not representable in six decimal base units",
        ));
    }
    // Six base decimals on the wire. The native CLOB precision for the counter amount
    // is tick decimal places plus two, up to the ERC-1155 base precision.
    use myrmeon_core::event::BuyBudget;
    let counter_unit = BuyBudget::counter_unit(tick)?;
    let mut fixed = size / 100;
    if !quote_budget && fixed % 10_000 != 0 {
        return Err(invalid(
            "quantity must align to the native 0.01 share lot",
        ));
    }
    if quote_budget {
        fixed = BuyBudget::maker_units(Cash::from_raw(size), limit, tick)?;
    }
    let (n, d) = if quote_budget {
        (SCALE, p)
    } else {
        (p, SCALE)
    };
    let numerator = fixed
        .checked_mul(n)
        .ok_or_else(|| invalid("counter amount overflow"))?;
    let counter = numerator / d / counter_unit * counter_unit;
    if counter <= 0 || counter.checked_mul(d) != Some(numerator) {
        // The CLOB would truncate: for a BUY this raises its signed maximum price,
        // for a SELL it lowers the signed floor. Never change the requested limit.
        return Err(invalid(
            "signed ratio would weaken the declared limit after rounding",
        ));
    }
    let (maker, taker) = if side == Side::Buy && !quote_budget {
        (counter, fixed)
    } else {
        (fixed, counter)
    };
    Ok((side, maker as u128, taker as u128))
}
