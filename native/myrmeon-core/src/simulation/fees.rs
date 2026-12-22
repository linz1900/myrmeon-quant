use super::MatchFill;
use crate::error::{EconError, Result};
use crate::event::SpotFeePolicy;
use crate::fixed::{Bps, Cash, Price, Qty, SCALE};
use crate::ids::Product;

pub fn prediction_taker_fee(qty: Qty, price: Price, rate: Bps) -> Result<Cash> {
    let price = i128::from(price.raw());
    if !(0..=SCALE).contains(&price) {
        return Err(EconError::InvalidInput(
            "invalid prediction execution price".into(),
        ));
    }
    let quantum = SCALE / 100_000;
    let divisor = SCALE * SCALE * 10_000 * quantum;
    let numerator = i128::from(qty.raw())
        .checked_mul(price * (SCALE - price) * i128::from(rate.raw()))
        .and_then(|value| value.checked_add(divisor / 2))
        .ok_or_else(|| EconError::InvalidInput("prediction fee overflow".into()))?;
    Ok(Cash::from_raw(numerator / divisor * quantum))
}

#[cfg(test)]
#[test]
fn prediction_taker_fee_rounds_once_and_is_symmetric() {
    let qty = Qty::parse("5").unwrap();
    let rate = Bps::new(500).unwrap();
    for price in ["0.49", "0.51"] {
        assert_eq!(
            prediction_taker_fee(qty, Price::parse(price).unwrap(), rate).unwrap(),
            Cash::parse("0.06248").unwrap()
        );
    }
    assert_eq!(
        prediction_taker_fee(qty, Price::parse("1").unwrap(), rate).unwrap(),
        Cash::ZERO
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeSchedule {
    pub taker_bps: Bps,
}

impl Default for FeeSchedule {
    fn default() -> Self {
        FeeSchedule {
            taker_bps: Bps::ZERO,
        }
    }
}

impl FeeSchedule {
    pub(super) fn notional_fee(&self, principal: Cash) -> Result<Cash> {
        principal.fee_ceil(self.taker_bps)
    }

    pub fn fill_fee(
        &self,
        product: Product,
        policy: &SpotFeePolicy,
        fill: &MatchFill,
    ) -> Result<Cash> {
        match product {
            Product::PredictionClaim => prediction_taker_fee(fill.qty, fill.price, self.taker_bps),
            Product::Spot | Product::Perpetual => fill.fee_in(policy, self.taker_bps),
        }
    }
}

impl MatchFill {
    pub fn fee_in(&self, policy: &SpotFeePolicy, rate: Bps) -> Result<Cash> {
        match policy {
            SpotFeePolicy::Quote => Ok(self.fee),
            SpotFeePolicy::Base => Cash::from(self.qty).fee_ceil(rate),
            SpotFeePolicy::Third { .. } => Err(EconError::Unsupported(
                "simulation requires an observed third-asset conversion",
            )),
        }
    }
}

pub fn simulated_fee_policy(product: Product, config: &crate::Json) -> Result<SpotFeePolicy> {
    match SpotFeePolicy::from_config(config)? {
        SpotFeePolicy::Quote => Ok(SpotFeePolicy::Quote),
        SpotFeePolicy::Base if product == Product::Spot => Ok(SpotFeePolicy::Base),
        SpotFeePolicy::Base => Err(EconError::Unsupported(
            "only Spot supports base-denominated simulated fees",
        )),
        SpotFeePolicy::Third { .. } => Err(EconError::Unsupported(
            "synthetic matching needs a third-asset fee price, not just a spending bound",
        )),
    }
}
