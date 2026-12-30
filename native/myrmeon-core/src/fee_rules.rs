//! Pure, admission-bound fee effects for bounded synthetic orders.
//! Stage these transitions with the owning account transaction. There is
//! no balance, delivery, external-order attribution or execution authority.
mod policy;
mod restore;
use crate::ids::AssetId;
use crate::{Cash, Digest, EconError, Json, Qty, Result};
pub use policy::FeePolicy;
use policy::Tier;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Maker,
    Taker,
}

/// All amounts are in the order's fee asset. Only a confirmed charge
/// changes wealth. Release reduces the hold, including any portion paid.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct FeeEffect {
    pub expected: Cash,
    pub charge: Cash,
    pub released: Cash,
    pub held: Cash,
    pub duplicate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fact {
    Fill(Role, Qty, Cash),
    Report(Digest, Cash),
    Correction(Digest, Cash),
    Close,
}

#[derive(Clone, Debug)]
struct Record {
    id: Digest,
    fact: Fact,
    expected: Cash,
    referenced: bool,
}

/// Indexed evidence for one order only. A fill has one report, each
/// report or replacement has at most one successor. The owner supplies
/// authenticated, scoped IDs and the ordered, visible fact prefix.
#[derive(Clone, Debug)]
pub struct FeeOrder {
    source: Arc<Json>,
    digest: Digest,
    asset: AssetId,
    per_fill: bool,
    tier: Tier,
    order: Digest,
    admitted_at: i64,
    tier_volume: Cash,
    qty: Qty,
    notional_cap: Cash,
    max_fills: u32,
    reserve: Cash,
    held: Cash,
    expected: Cash,
    charged: Cash,
    filled: Qty,
    notional: Cash,
    fills: u32,
    variable: i128,
    closed: bool,
    facts: Vec<Record>,
    index: BTreeMap<Digest, usize>,
}

impl FeeOrder {
    pub fn asset(&self) -> &AssetId {
        &self.asset
    }
    pub fn policy_digest(&self) -> Digest {
        self.digest
    }
    pub fn reserve(&self) -> Cash {
        self.reserve
    }
    pub fn held(&self) -> Cash {
        self.held
    }
    pub fn expected(&self) -> Cash {
        self.expected
    }
    pub fn charged(&self) -> Cash {
        self.charged
    }
    pub fn filled(&self) -> Qty {
        self.filled
    }
    pub fn tier_threshold(&self) -> Cash {
        self.tier.volume
    }

    /// Record executed units and principal. The estimate is not a debit.
    pub fn fill(&mut self, id: Digest, role: Role, qty: Qty, notional: Cash) -> Result<FeeEffect> {
        self.apply(id, Fact::Fill(role, qty, notional))
    }

    /// A confirmed amount replaces the estimate for one fill. A negative
    /// amount means an actual rebate. A delayed zero is still evidence.
    pub fn report(
        &mut self,
        id: Digest,
        fill: Digest,
        asset: &AssetId,
        amount: Cash,
    ) -> Result<FeeEffect> {
        self.check_asset(asset)?;
        self.apply(id, Fact::Report(fill, amount))
    }

    /// Reference the latest confirmed fact and replace its signed amount.
    pub fn correct(
        &mut self,
        id: Digest,
        prior: Digest,
        asset: &AssetId,
        replacement: Cash,
    ) -> Result<FeeEffect> {
        self.check_asset(asset)?;
        self.apply(id, Fact::Correction(prior, replacement))
    }

    /// The owner's terminal proof (including partial cancellation) ends
    /// execution. Keep the modeled cost of still-unreported fills locked.
    pub fn close(&mut self, id: Digest) -> Result<FeeEffect> {
        self.apply(id, Fact::Close)
    }

    fn check_asset(&self, asset: &AssetId) -> Result<()> {
        if &self.asset != asset {
            return Err(EconError::Conflict { what: "fee asset" });
        }
        Ok(())
    }

    fn apply(&mut self, id: Digest, fact: Fact) -> Result<FeeEffect> {
        let mut effect = FeeEffect {
            expected: Cash::ZERO,
            charge: Cash::ZERO,
            released: Cash::ZERO,
            held: self.held,
            duplicate: false,
        };
        if let Some(&i) = self.index.get(&id) {
            if self.facts[i].fact != fact {
                return Err(EconError::DuplicateConflict { key: id.hex() });
            }
            effect.duplicate = true;
            return Ok(effect);
        }
        if id == Digest::ZERO || self.facts.len() >= 16_384 {
            return Err(EconError::InvalidInput(
                "fee identity or order evidence limit".into(),
            ));
        }
        match fact {
            Fact::Fill(role, qty, notional) => {
                let filled = self.filled.checked_add(qty)?;
                let principal = self.notional.checked_add(notional)?;
                if self.closed
                    || qty.is_zero()
                    || !notional.is_positive()
                    || self.fills >= self.max_fills
                    || filled > self.qty
                    || principal > self.notional_cap
                {
                    return Err(EconError::InvalidInput(
                        "fee execution outside admitted bounds".into(),
                    ));
                }
                let n = self.tier.variable(role, qty, notional)?;
                let cumulative = self
                    .variable
                    .checked_add(n)
                    .ok_or(EconError::Overflow("fee accumulation"))?;
                let expected = if self.per_fill {
                    self.expected.checked_add(self.tier.target(n)?)?
                } else {
                    self.tier.target(cumulative)?
                };
                if expected > self.reserve {
                    return Err(EconError::Conflict {
                        what: "modeled fee exceeds bound",
                    });
                }
                effect.expected = expected.checked_sub(self.expected)?;
                self.expected = expected;
                self.variable = cumulative;
                self.filled = filled;
                self.notional = principal;
                self.fills += 1;
            }
            Fact::Close => {
                if self.closed {
                    return Err(EconError::Conflict {
                        what: "fee terminal already recorded",
                    });
                }
                effect.released = self.reserve.checked_sub(self.expected)?;
                effect.held = self.held.checked_sub(effect.released)?;
                self.closed = true;
            }
            Fact::Report(prior, amount) | Fact::Correction(prior, amount) => {
                let i = *self.index.get(&prior).ok_or(EconError::NotFound {
                    what: "prior fee fact",
                })?;
                let previous = &self.facts[i];
                if previous.referenced {
                    return Err(EconError::Conflict {
                        what: "fee predecessor already used",
                    });
                }
                effect.charge = match (fact, previous.fact) {
                    (Fact::Report(..), Fact::Fill(..)) => {
                        effect.released = previous.expected;
                        amount
                    }
                    (Fact::Correction(..), Fact::Report(_, old) | Fact::Correction(_, old)) => {
                        amount.checked_sub(old)?
                    }
                    _ => {
                        return Err(EconError::Conflict {
                            what: "wrong fee predecessor",
                        })
                    }
                };
                // Never consume another fill's hold for an unexpected liability.
                // The account owner must book the full charge and fence any deficit.
                effect.held = self.held.checked_sub(effect.released)?;
                let charged = self.charged.checked_add(effect.charge)?;
                // The asymmetric i128 minimum cannot be round-tripped
                // by the decimal codec or negated for a cash posting.
                amount.checked_neg()?;
                effect.charge.checked_neg()?;
                charged.checked_neg()?;
                self.facts[i].referenced = true;
                self.charged = charged;
            }
        }
        self.held = effect.held;
        self.index.insert(id, self.facts.len());
        self.facts.push(Record {
            id,
            fact,
            expected: effect.expected,
            referenced: false,
        });
        Ok(effect)
    }
}
