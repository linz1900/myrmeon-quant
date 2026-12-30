use super::{FeeOrder, Role};
use crate::fixed::SCALE;
use crate::ids::AssetId;
use crate::{Bps, Cash, Digest, EconError, Json, Qty, Result};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub(super) struct Tier {
    pub volume: Cash,
    maker: Bps,
    taker: Bps,
    unit: Cash,
    fixed: Cash,
    minimum: Cash,
}

impl Tier {
    // One common denominator for both components. Keep sub-atom residues
    // across changes of role until the rule's rounding boundary.
    pub fn variable(self, role: Role, qty: Qty, notional: Cash) -> Result<i128> {
        let rate = match role {
            Role::Maker => self.maker,
            Role::Taker => self.taker,
        };
        let factor = i128::from(rate.raw()) * (SCALE / 10_000);
        let unit = self
            .unit
            .raw()
            .checked_mul(i128::from(qty.raw()))
            .ok_or(EconError::Overflow("unit fee"))?;
        notional
            .raw()
            .checked_mul(factor)
            .and_then(|n| n.checked_add(unit))
            .ok_or(EconError::Overflow("fee basis"))
    }

    fn rounded(n: i128) -> Cash {
        Cash(n / SCALE + i128::from(n % SCALE != 0))
    }

    pub fn target(self, n: i128) -> Result<Cash> {
        Ok(self.fixed.checked_add(Self::rounded(n))?.max(self.minimum))
    }

    fn bound(self, qty: Qty, cap: Cash, count: u32) -> Result<Cash> {
        let worst = if self.maker >= self.taker {
            Role::Maker
        } else {
            Role::Taker
        };
        let n = self.variable(worst, qty, cap)?;
        if count == 1 {
            return self.target(n);
        }
        // Sum of k ceilings exceeds the ceiling of the sum by at most
        // k-1 atoms. Bound each fill's fixed/minimum floor independently.
        let floor = self
            .fixed
            .max(self.minimum)
            .raw()
            .checked_mul(i128::from(count))
            .ok_or(EconError::Overflow("fee floor"))?;
        let rounding = if n == 0 {
            Cash::ZERO
        } else {
            Cash(i128::from(count - 1))
        };
        Cash(floor)
            .checked_add(Self::rounded(n))?
            .checked_add(rounding)
    }
}

/// Immutable local schedule. Resolve a single applicable revision before binding.
#[derive(Debug)]
pub struct FeePolicy {
    pub(super) source: Arc<Json>,
    pub(super) digest: Digest,
    pub(super) asset: AssetId,
    notional_asset: AssetId,
    start: i64,
    end: i64,
    available: i64,
    pub(super) per_fill: bool,
    tiers: Vec<Tier>,
}

impl FeePolicy {
    pub fn from_json(j: &Json) -> Result<Self> {
        j.config_fields(
            "fee policy",
            &[
                "schema",
                "revision",
                "asset",
                "notional_asset",
                "scope",
                "from_ns",
                "until_ns",
                "available_ns",
                "tiers",
            ],
        )?;
        let start = j.int_field("from_ns")?;
        let end = j.int_field("until_ns")?;
        let available = j.int_field("available_ns")?;
        if j.str_field("schema")? != "myrmeon-fee/1"
            || j.int_field("revision")? <= 0
            || start >= end
            || available >= end
        {
            return Err(EconError::InvalidInput("fee revision or validity".into()));
        }
        let per_fill = match j.str_field("scope")? {
            "ORDER" => false,
            "FILL" => true,
            _ => return Err(EconError::Unsupported("fee scope")),
        };
        let asset = AssetId::new(j.str_field("asset")?)?;
        let notional_asset = AssetId::new(j.str_field("notional_asset")?)?;
        let rows = j
            .config_array("tiers")?
            .ok_or(EconError::NotFound { what: "fee tiers" })?;
        if !(1..=128).contains(&rows.len()) {
            return Err(EconError::InvalidInput("fee tier count".into()));
        }
        let mut tiers = Vec::new();
        for row in rows {
            row.config_fields(
                "fee tier",
                &[
                    "volume",
                    "maker_bps",
                    "taker_bps",
                    "per_unit",
                    "fixed",
                    "minimum",
                ],
            )?;
            let tier = Tier {
                volume: Cash::parse(row.str_field("volume")?)?,
                maker: Bps::new(row.int_field("maker_bps")?)?,
                taker: Bps::new(row.int_field("taker_bps")?)?,
                unit: Cash::parse(row.str_field("per_unit")?)?,
                fixed: Cash::parse(row.str_field("fixed")?)?,
                minimum: Cash::parse(row.str_field("minimum")?)?,
            };
            if tiers.last().map_or(!tier.volume.is_zero(), |prev: &Tier| {
                prev.volume >= tier.volume
            }) || tier.unit.is_negative()
                || tier.fixed.is_negative()
                || tier.minimum.is_negative()
            {
                return Err(EconError::InvalidInput(
                    "invalid fee tier or thresholds".into(),
                ));
            }
            if asset != notional_asset && (tier.maker != Bps::ZERO || tier.taker != Bps::ZERO) {
                return Err(EconError::Unsupported(
                    "proportional fee needs same-asset notional",
                ));
            }
            tiers.push(tier);
        }
        Ok(Self {
            source: Arc::new(j.clone()),
            digest: Digest::of_json(j),
            asset,
            notional_asset,
            start,
            end,
            available,
            per_fill,
            tiers,
        })
    }

    /// Both tier volume and execution notionals must use this currency.
    pub fn notional_asset(&self) -> &AssetId {
        &self.notional_asset
    }

    pub(crate) fn effective_at(&self, at: i64) -> bool {
        (self.start..self.end).contains(&at) && self.available <= at
    }

    /// The owner supplies a scoped order identity, historical tier basis
    /// and enforced upper bounds on the synthetic execution stream.
    pub fn bind(
        &self,
        order: Digest,
        admitted_at: i64,
        tier_volume: Cash,
        qty: Qty,
        notional_cap: Cash,
        max_fills: u32,
    ) -> Result<FeeOrder> {
        if order == Digest::ZERO
            || !self.effective_at(admitted_at)
            || tier_volume.is_negative()
            || qty.is_zero()
            || !notional_cap.is_positive()
            || !(1..=4096).contains(&max_fills)
        {
            return Err(EconError::InvalidInput(
                "fee admission or visibility".into(),
            ));
        }
        let tier = *self
            .tiers
            .iter()
            .rev()
            .find(|t| t.volume <= tier_volume)
            .expect("validated zero threshold");
        let reserve = tier.bound(qty, notional_cap, if self.per_fill { max_fills } else { 1 })?;
        Ok(FeeOrder {
            source: self.source.clone(),
            digest: self.digest,
            asset: self.asset.clone(),
            per_fill: self.per_fill,
            tier,
            order,
            admitted_at,
            tier_volume,
            qty,
            notional_cap,
            max_fills,
            reserve,
            held: reserve,
            expected: Cash::ZERO,
            charged: Cash::ZERO,
            filled: Qty::ZERO,
            notional: Cash::ZERO,
            fills: 0,
            variable: 0,
            closed: false,
            facts: Vec::new(),
            index: Default::default(),
        })
    }
}
