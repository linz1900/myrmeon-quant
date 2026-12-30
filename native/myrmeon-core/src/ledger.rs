//! Per-domain asset ledger: one authoritative single writer, per-strategy sub-accounts.
//!
//! Spot settles in exact base/quote units. Each strategy has its own `free`/`reserved`
//! balances and FIFO inventory lots keyed by the inventory asset; the domain books keep
//! unallocated and suspense buckets so currency conservation can be checked at any point.
//!
//! Several `StrategyId`s share one `DomainLedger`: allocation moves value from the
//! domain's `unallocated` bucket into a strategy sub-account, and a strategy can only
//! ever reserve or settle against its own book. `check_lots` / `check_invariants` /
//! `check_conservation` prove the per-strategy and per-asset conservation invariants.

use crate::error::{EconError, Result};
use crate::fixed::{Cash, Price, Qty};
use crate::ids::{AssetId, StrategyId};
use crate::json::Json;
use std::collections::BTreeMap;

pub const LEDGER_STATE_SCHEMA: &str = "myrmeon-ledger-state/2";

fn cash_json(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn cash_field(value: &Json, key: &str) -> Result<Cash> {
    Cash::parse(value.str_field(key)?)
}

fn asset_field(value: &Json, key: &str) -> Result<AssetId> {
    AssetId::new(value.str_field(key)?)
}

fn opt_digest_field(value: &Json, key: &str) -> Result<Option<crate::ids::Digest>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(crate::ids::Digest::parse_hex(v.as_str().ok_or_else(
            || EconError::InvalidJson(format!("{key} is not a string")),
        )?)?)),
    }
}

fn digest_json(value: &crate::ids::Digest) -> Json {
    Json::str(value.hex())
}

/// One strategy's balances for one asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Balance {
    pub free: Cash,
    pub reserved: Cash,
    /// Unfunded portion of an actual settlement. Never spendable or admission capital.
    pub settlement_due: Cash,
}

impl Balance {
    pub fn total(self) -> Result<Cash> {
        self.free
            .checked_add(self.reserved)?
            .checked_sub(self.settlement_due)
    }
}

/// Exact quantities for a strategy, keyed by asset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetLedger {
    balances: BTreeMap<AssetId, Balance>,
}

impl AssetLedger {
    pub fn balance(&self, asset: &AssetId) -> Balance {
        self.balances.get(asset).copied().unwrap_or_default()
    }

    pub fn total(&self, asset: &AssetId) -> Result<Cash> {
        self.balance(asset).total()
    }

    pub fn assets(&self) -> impl Iterator<Item = (&AssetId, &Balance)> {
        self.balances.iter()
    }

    pub fn credit_free(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput("credit of negative amount".into()));
        }
        let entry = self.balances.entry(asset.clone()).or_default();
        let repaid = entry.settlement_due.min(amount);
        let free = entry.free.checked_add(amount.checked_sub(repaid)?)?;
        entry.settlement_due = entry.settlement_due.checked_sub(repaid)?;
        entry.free = free;
        Ok(())
    }

    pub fn debit_free(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput("debit of negative amount".into()));
        }
        let entry = self.balances.entry(asset.clone()).or_default();
        if entry.free < amount {
            return Err(EconError::InsufficientFunds {
                asset: asset.as_str().to_string(),
                required: amount.to_canonical(),
                available: entry.free.to_canonical(),
            });
        }
        entry.free = entry.free.checked_sub(amount)?;
        Ok(())
    }

    /// Move `amount` from free to reserved (funds reservation for one order leg).
    pub fn reserve(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput("reserve of negative amount".into()));
        }
        let reserved = self.balance(asset).reserved.checked_add(amount)?;
        self.debit_free(asset, amount)?;
        self.balances.entry(asset.clone()).or_default().reserved = reserved;
        Ok(())
    }

    /// Only the trusted fill installer may recognize a debit after its reservation
    /// was released. Keep other orders' reservations and disclose the uncovered amount.
    pub(crate) fn cover_observed_fill(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        let balance = self.balances.entry(asset.clone()).or_default();
        let funded = amount.min(balance.free);
        let reserved = balance.reserved.checked_add(amount)?;
        let due = balance
            .settlement_due
            .checked_add(amount.checked_sub(funded)?)?;
        balance.free = balance.free.checked_sub(funded)?;
        balance.reserved = reserved;
        balance.settlement_due = due;
        Ok(())
    }

    /// An archive maintenance turn defers for a wide account instead of scanning it.
    pub(crate) fn settlement_clear_for_retirement(&self) -> bool {
        self.balances.len() <= 32 && !self.has_settlement_due()
    }

    pub fn has_settlement_due(&self) -> bool {
        self.balances
            .values()
            .any(|b| b.settlement_due.is_positive())
    }

    /// Return reservation to free (release of an unused or cancelled reservation).
    pub fn release(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput("release of negative amount".into()));
        }
        let entry = self.balances.entry(asset.clone()).or_default();
        if entry.reserved < amount {
            return Err(EconError::InsufficientFunds {
                asset: asset.as_str().to_string(),
                required: amount.to_canonical(),
                available: entry.reserved.to_canonical(),
            });
        }
        let reserved = entry.reserved.checked_sub(amount)?;
        self.credit_free(asset, amount)?;
        self.balances.entry(asset.clone()).or_default().reserved = reserved;
        Ok(())
    }

    /// Consume reserved funds that left the account (a settled fill or fee).
    pub fn consume_reserved(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput("consume of negative amount".into()));
        }
        let entry = self.balances.entry(asset.clone()).or_default();
        if entry.reserved < amount {
            return Err(EconError::InsufficientFunds {
                asset: asset.as_str().to_string(),
                required: amount.to_canonical(),
                available: entry.reserved.to_canonical(),
            });
        }
        entry.reserved = entry.reserved.checked_sub(amount)?;
        Ok(())
    }

    /// Apply one authenticated cash posting without disturbing order reservations.
    pub(crate) fn apply_external_cash(&mut self, asset: &AssetId, delta: Cash) -> Result<()> {
        let mut staged = AssetLedger::default();
        staged.balances.insert(asset.clone(), self.balance(asset));
        if delta.is_negative() {
            let amount = delta.checked_neg()?;
            staged.cover_observed_fill(asset, amount)?;
            staged.consume_reserved(asset, amount)?;
        } else {
            staged.credit_free(asset, delta)?;
        }
        self.balances.insert(asset.clone(), staged.balance(asset));
        Ok(())
    }

    pub fn total_map(&self) -> Result<BTreeMap<AssetId, Cash>> {
        let mut out = BTreeMap::new();
        for (asset, balance) in &self.balances {
            out.insert(asset.clone(), balance.total()?);
        }
        Ok(out)
    }

    /// Deterministic snapshot of every per-asset balance.
    pub fn to_state_json(&self) -> Json {
        let balances = self
            .balances
            .iter()
            .map(|(asset, balance)| {
                let row = Json::object()
                    .set("asset", Json::str(asset.as_str()))
                    .set("free", cash_json(balance.free))
                    .set("reserved", cash_json(balance.reserved));
                if balance.settlement_due.is_zero() {
                    row
                } else {
                    row.set("settlement_due", cash_json(balance.settlement_due))
                }
            })
            .collect();
        Json::object().set("balances", Json::array(balances))
    }

    pub fn from_state_json(value: &Json) -> Result<AssetLedger> {
        let mut ledger = AssetLedger::default();
        let balances = value
            .get("balances")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing balances".into()))?;
        for entry in balances {
            let asset = asset_field(entry, "asset")?;
            let free = cash_field(entry, "free")?;
            let reserved = cash_field(entry, "reserved")?;
            let settlement_due = match entry.get("settlement_due") {
                None => Cash::ZERO,
                Some(_) => cash_field(entry, "settlement_due")?,
            };
            if free.is_negative()
                || reserved.is_negative()
                || settlement_due.is_negative()
                || (free.is_positive() && settlement_due.is_positive())
            {
                return Err(EconError::InvalidJson(
                    "negative strategy balance in snapshot".into(),
                ));
            }
            if ledger
                .balances
                .insert(
                    asset,
                    Balance {
                        free,
                        reserved,
                        settlement_due,
                    },
                )
                .is_some()
            {
                return Err(EconError::InvalidJson(
                    "duplicate asset balance in snapshot".into(),
                ));
            }
        }
        Ok(ledger)
    }

    fn check_balances(&self) -> Result<()> {
        for (asset, balance) in &self.balances {
            if balance.free.is_negative() || balance.reserved.is_negative() {
                return Err(EconError::Conflict {
                    what: "negative strategy balance",
                });
            }
            let _ = asset;
        }
        Ok(())
    }
}

/// FIFO inventory lot with exact total cost (no per-unit rounding).
///
/// A lot is scoped to one strategy *and one inventory asset*, so a strategy that holds
/// several base assets never mixes FIFO queues. The sum of lot quantities for an asset
/// must equal that asset's total strategy balance (`check_lots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lot {
    pub asset: AssetId,
    pub qty: Cash,
    pub cost: Cash,
    /// Original fill basis. The cash fee was already debited on purchase.
    pub(crate) delivered: Cash,
    pub(crate) entry_fee: Cash,
    pub at_ns: i64,
    pub fill_ref: Option<crate::ids::Digest>,
}

impl Lot {
    /// Cumulative allocation matches the reported fee for the closed fraction.
    /// The final sale absorbs any sub-atom remainder, regardless of fill count.
    pub fn open_entry_fee(&self) -> Result<Cash> {
        if self.qty.is_zero() {
            return Ok(Cash::ZERO);
        }
        if self.entry_fee.is_zero() || self.qty == self.delivered {
            return Ok(self.entry_fee);
        }
        let closed = self.delivered.checked_sub(self.qty)?;
        self.entry_fee.checked_sub(crate::fixed::scale_ratio(
            self.entry_fee, closed.raw(), self.delivered.raw(), false,
        )?)
    }

    pub fn to_state_json(self) -> Json {
        Json::object()
            .set("asset", Json::str(self.asset.as_str()))
            .set("qty", cash_json(self.qty))
            .set("cost", cash_json(self.cost))
            .set("delivered", cash_json(self.delivered))
            .set("entry_fee", cash_json(self.entry_fee))
            .set("at_ns", Json::int(self.at_ns))
            .set(
                "fill_ref",
                match self.fill_ref {
                    Some(digest) => digest_json(&digest),
                    None => Json::Null,
                },
            )
    }

    pub fn from_state_json(value: &Json) -> Result<Lot> {
        let lot = Lot {
            asset: asset_field(value, "asset")?,
            qty: cash_field(value, "qty")?,
            cost: cash_field(value, "cost")?,
            delivered: cash_field(value, "delivered")?,
            entry_fee: cash_field(value, "entry_fee")?,
            at_ns: value.int_field("at_ns")?,
            fill_ref: opt_digest_field(value, "fill_ref")?,
        };
        if !lot.qty.is_positive() || lot.cost.is_negative()
            || lot.delivered < lot.qty || lot.entry_fee.is_negative() {
            return Err(EconError::InvalidJson("invalid inventory lot or entry fee basis".into()));
        }
        Ok(lot)
    }
}

/// One strategy's economic sub-account inside a risk domain.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StrategyBook {
    pub assets: AssetLedger,
    /// Base-asset lots across all inventory assets, FIFO order per asset.
    pub lots: Vec<Lot>,
    pub realized_pnl: Cash,
    /// Quote-asset fees only. Other currencies retain their native units.
    pub fees_paid: Cash,
    pub non_quote_fees: BTreeMap<AssetId, Cash>,
    pub lifetime_bought: Cash,
    pub lifetime_sold: Cash,
    // Derived for tracked books. The ledger's FIFO lots remain authoritative.
    managed_lot_basis: Option<Box<Result<BTreeMap<AssetId, (Cash, Cash)>>>>,
}

impl StrategyBook {
    fn enable_managed_lot_basis(&mut self) {
        if self.managed_lot_basis.is_none() {
            self.managed_lot_basis = Some(Box::new(Ok(BTreeMap::new())));
            Self::apply_managed_lot_changes(&mut self.managed_lot_basis, std::iter::empty(), self.lots.iter());
        }
    }

    pub(crate) fn managed_lot_basis(&self) -> Result<&BTreeMap<AssetId, (Cash, Cash)>> {
        self.managed_lot_basis.as_deref().ok_or(EconError::NotFound { what: "managed inventory basis" })?
            .as_ref().map_err(Clone::clone)
    }

    /// Rebuild the derived basis after a capital-level lot transfer (management
    /// path only, never a fill). An existing error is kept fail-closed.
    pub(crate) fn rebuild_managed_lot_basis(&mut self) {
        let Some(tracked) = self.managed_lot_basis.as_deref_mut() else { return };
        if tracked.is_err() {
            return;
        }
        let mut rows = BTreeMap::<AssetId, (Cash, Cash)>::new();
        for lot in &self.lots {
            let pair = rows.entry(lot.asset.clone()).or_default();
            let qty = pair.0.checked_add(lot.qty);
            let cost = pair.1.checked_add(lot.cost);
            match (qty, cost) {
                (Ok(qty), Ok(cost)) => *pair = (qty, cost),
                (Err(error), _) | (_, Err(error)) => {
                    *tracked = Err(error);
                    return;
                }
            }
        }
        *tracked = Ok(rows);
    }

    /// Cost lots and reserved cash are nonnegative. Grouping by asset
    /// preserves checked addition; the FIFO itself still determines sales.
    pub(crate) fn deployed_cost(&self, reserved: Cash, tracked: bool) -> Result<Cash> {
        if tracked && !reserved.is_negative() {
            if let Ok(basis) = self.managed_lot_basis() {
                return basis.values().try_fold(reserved, |sum, (_, cost)| sum.checked_add(*cost));
            }
        }
        self.lots.iter().try_fold(reserved, |sum, lot| sum.checked_add(lot.cost))
    }

    fn apply_managed_lot_changes<'a>(tracked: &mut Option<Box<Result<BTreeMap<AssetId, (Cash, Cash)>>>>,
        removed: impl Iterator<Item = &'a Lot>, added: impl Iterator<Item = &'a Lot>,
    ) {
        let Some(tracked) = tracked.as_deref_mut() else { return; };
        let Ok(rows) = tracked else { return; };
        let apply = |rows: &mut BTreeMap<AssetId, (Cash, Cash)>| -> Result<()> {
            for lot in removed {
                let pair = rows.get_mut(&lot.asset).ok_or(EconError::Conflict { what: "managed FIFO asset basis missing" })?;
                let qty = pair.0.checked_sub(lot.qty)?;
                let cost = pair.1.checked_sub(lot.cost)?;
                if qty.is_negative() || cost.is_negative() || (qty.is_zero() && !cost.is_zero()) {
                    return Err(EconError::Conflict { what: "managed FIFO basis disagrees with active lots" });
                }
                if qty.is_zero() { rows.remove(&lot.asset); } else { *pair = (qty, cost); }
            }
            for lot in added {
                let pair = rows.entry(lot.asset.clone()).or_default();
                *pair = (pair.0.checked_add(lot.qty)?, pair.1.checked_add(lot.cost)?);
            }
            Ok(())
        };
        if let Err(error) = apply(rows) { *tracked = Err(error); }
    }

    fn push_cost_lot(&mut self, lot: Lot) {
        Self::apply_managed_lot_changes(&mut self.managed_lot_basis, std::iter::empty(), std::iter::once(&lot));
        self.lots.push(lot);
    }

    pub fn has_unvalued_fees(&self, base: &AssetId) -> bool {
        self.non_quote_fees.keys().any(|asset| asset != base)
    }

    /// FIFO lots for exactly one inventory asset.
    pub fn lots_for<'a>(&'a self, asset: &'a AssetId) -> impl Iterator<Item = &'a Lot> + 'a {
        self.lots.iter().filter(move |lot| &lot.asset == asset)
    }

    pub fn lot_qty(&self, asset: &AssetId) -> Result<Cash> {
        self.lots_for(asset)
            .try_fold(Cash::ZERO, |acc, lot| acc.checked_add(lot.qty))
    }

    pub fn lot_cost(&self, asset: &AssetId) -> Result<Cash> {
        self.lots_for(asset)
            .try_fold(Cash::ZERO, |acc, lot| acc.checked_add(lot.cost))
    }

    /// Assets with at least one open FIFO lot.
    pub fn lot_assets(&self) -> Vec<AssetId> {
        let mut assets: Vec<AssetId> = self.lots.iter().map(|lot| lot.asset.clone()).collect();
        assets.sort();
        assets.dedup();
        assets
    }

    fn consume_lots(&mut self, base: &AssetId, consumed: Cash) -> Result<(Cash, Cash)> {
        let mut remaining = consumed;
        let mut cost_basis = Cash::ZERO;
        let mut entry_fee = Cash::ZERO;
        let mut spent_lots: Vec<usize> = Vec::new();
        for (index, lot) in self.lots.iter_mut().enumerate() {
            if remaining.is_zero() {
                break;
            }
            if &lot.asset != base {
                continue;
            }
            let take = lot.qty.min(remaining);
            let lot_cost = if lot.qty.is_zero() {
                Cash::ZERO
            } else if take == lot.qty {
                lot.cost
            } else {
                // Proportional cost with exact integer ratio; remainder stays in lot.
                crate::fixed::scale_ratio(
                    lot.cost,
                    take.raw(),
                    lot.qty.raw(),
                    false,
                )?
            };
            let open_fee = lot.open_entry_fee()?;
            lot.qty = lot.qty.checked_sub(take)?;
            entry_fee = entry_fee.checked_add(open_fee.checked_sub(lot.open_entry_fee()?)?)?;
            lot.cost = lot.cost.checked_sub(lot_cost)?;
            cost_basis = cost_basis.checked_add(lot_cost)?;
            remaining = remaining.checked_sub(take)?;
            if lot.qty.is_zero() {
                spent_lots.push(index);
            }
        }
        if !remaining.is_zero() {
            return Err(EconError::InsufficientInventory {
                asset: base.as_str().to_string(),
                required: consumed.to_canonical(),
                available: consumed.checked_sub(remaining)?.to_canonical(),
            });
        }
        // Remove fully consumed lots without disturbing order of the rest.
        for index in spent_lots.into_iter().rev() {
            self.lots.remove(index);
        }
        if self.managed_lot_basis.is_some() {
            let removed = Lot { asset: base.clone(), qty: consumed, cost: cost_basis,
                delivered: consumed, entry_fee, at_ns: 0, fill_ref: None };
            Self::apply_managed_lot_changes(&mut self.managed_lot_basis, std::iter::once(&removed), std::iter::empty());
        }
        Ok((cost_basis, entry_fee))
    }

    pub(crate) fn settle_redemption(
        &mut self, base: &AssetId, quote: &AssetId, collateral: &AssetId,
        shares: Cash, received: Cash, fee_asset: &AssetId, fee: Cash,
    ) -> Result<(Json, Cash)> {
        self.assets.debit_free(base, shares)?;
        let (cost, entry_fee) = self.consume_lots(base, shares)?;
        self.assets.credit_free(collateral, received)?;
        let quote_fee = if fee_asset == quote { fee } else { Cash::ZERO };
        if fee.is_positive() {
            self.assets.apply_external_cash(fee_asset, fee.checked_neg()?)?;
            if fee_asset != quote {
                let paid = self.non_quote_fees.entry(fee_asset.clone()).or_default();
                *paid = paid.checked_add(fee)?;
            }
        }
        self.fees_paid = self.fees_paid.checked_add(quote_fee)?;
        let pnl = if collateral == quote || received.is_zero() {
            let pnl = received.checked_sub(cost)?.checked_sub(quote_fee)?;
            self.realized_pnl = self.realized_pnl.checked_add(pnl)?;
            cash_json(pnl)
        } else {
            Json::Null
        };
        Ok((Json::object().set("burned_shares", cash_json(shares))
            .set("collateral_asset", Json::str(collateral.as_str()))
            .set("received", cash_json(received))
            .set("fee_asset", Json::str(fee_asset.as_str()))
            .set("fee", cash_json(fee))
            .set("cost_basis", cash_json(cost))
            .set("valuation_asset", Json::str(quote.as_str()))
            .set("realized_pnl", pnl), entry_fee))
    }

    pub fn to_state_json(&self) -> Json {
        let mut row = Json::object();
        if !self.non_quote_fees.is_empty() {
            row = row.set(
                "non_quote_fees",
                Json::array(
                    self.non_quote_fees
                        .iter()
                        .map(|(a, q)| {
                            Json::object()
                                .set("asset", Json::str(a.as_str()))
                                .set("amount", cash_json(*q))
                        })
                        .collect(),
                ),
            );
        }
        row.set("assets", self.assets.to_state_json())
            .set(
                "lots",
                Json::array(self.lots.iter().cloned().map(Lot::to_state_json).collect()),
            )
            .set("realized_pnl", cash_json(self.realized_pnl))
            .set("fees_paid", cash_json(self.fees_paid))
            .set("lifetime_bought", cash_json(self.lifetime_bought))
            .set("lifetime_sold", cash_json(self.lifetime_sold))
    }

    pub fn from_state_json(value: &Json) -> Result<StrategyBook> {
        let lots = value
            .get("lots")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing lots".into()))?
            .iter()
            .map(Lot::from_state_json)
            .collect::<Result<Vec<_>>>()?;
        let mut non_quote_fees = BTreeMap::new();
        if let Some(rows) = value.get("non_quote_fees") {
            for row in rows
                .as_array()
                .ok_or_else(|| EconError::InvalidJson("non_quote_fees array".into()))?
            {
                let amount = cash_field(row, "amount")?;
                if !amount.is_positive()
                    || non_quote_fees
                        .insert(asset_field(row, "asset")?, amount)
                        .is_some()
                {
                    return Err(EconError::InvalidInput("invalid fee total".into()));
                }
            }
        }
        Ok(StrategyBook {
            non_quote_fees,
            assets: AssetLedger::from_state_json(
                value
                    .get("assets")
                    .ok_or_else(|| EconError::InvalidJson("missing assets".into()))?,
            )?,
            lots,
            realized_pnl: cash_field(value, "realized_pnl")?,
            fees_paid: cash_field(value, "fees_paid")?,
            lifetime_bought: cash_field(value, "lifetime_bought")?,
            lifetime_sold: cash_field(value, "lifetime_sold")?,
            managed_lot_basis: None,
        })
    }
}

/// Result of applying one fill to a strategy book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FillSettlement {
    pub cost_basis: Cash,
    pub realized_pnl: Cash,
    /// Previously paid quote fee attributable to the lots just sold.
    pub realized_entry_fee: Cash,
    pub fee: Cash,
    pub released_reservation: Cash,
}

impl FillSettlement {
    pub fn to_json(self) -> Json {
        Json::object()
            .set("cost_basis", cash_json(self.cost_basis))
            .set("realized_pnl", cash_json(self.realized_pnl))
            .set("realized_entry_fee", cash_json(self.realized_entry_fee))
            .set("fee", cash_json(self.fee))
            .set("released_reservation", cash_json(self.released_reservation))
    }

    pub fn from_json(value: &Json) -> Result<FillSettlement> {
        Ok(FillSettlement {
            cost_basis: cash_field(value, "cost_basis")?,
            realized_pnl: cash_field(value, "realized_pnl")?,
            realized_entry_fee: cash_field(value, "realized_entry_fee")?,
            fee: cash_field(value, "fee")?,
            released_reservation: cash_field(value, "released_reservation")?,
        })
    }
}

/// Per-domain ledger: strategy sub-accounts plus unallocated and suspense buckets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainLedger {
    // Net quote received for shared reservations. Balances already include
    // this flow. It is neither principal, realized P&L nor an additional asset.
    pub(crate) shared_net: BTreeMap<StrategyId, Cash>,
    strategies: BTreeMap<StrategyId, StrategyBook>,
    unallocated: BTreeMap<AssetId, Cash>,
    suspense: BTreeMap<AssetId, Cash>,
}

/// Exact replacement values staged by the single economic owner. Capital management
/// touches only quote-free balances and never copies inventory or order state.
#[derive(Default)]
pub(crate) struct CapitalCashPosting {
    pub(crate) unallocated: Option<Cash>,
    pub(crate) desk_cash: Option<(StrategyId, Cash)>,
    pub(crate) strategy_cash: BTreeMap<StrategyId, Cash>,
}

impl DomainLedger {
    pub fn new() -> DomainLedger {
        DomainLedger::default()
    }

    pub fn has_settlement_due(&self) -> bool {
        self.strategies
            .values()
            .any(|book| book.assets.has_settlement_due())
    }

    pub fn strategy(&self, strategy: &StrategyId) -> Option<&StrategyBook> {
        self.strategies.get(strategy)
    }

    pub fn strategy_mut(&mut self, strategy: &StrategyId) -> Result<&mut StrategyBook> {
        self.strategies
            .get_mut(strategy)
            .ok_or_else(|| EconError::NotFound {
                what: "strategy book",
            })
    }

    pub fn ensure_strategy(&mut self, strategy: &StrategyId) -> &mut StrategyBook {
        self.strategies.entry(strategy.clone()).or_default()
    }

    pub fn strategies(&self) -> impl Iterator<Item = (&StrategyId, &StrategyBook)> {
        self.strategies.iter()
    }

    pub fn unallocated(&self, asset: &AssetId) -> Cash {
        self.unallocated.get(asset).copied().unwrap_or_default()
    }

    pub fn suspense(&self, asset: &AssetId) -> Cash {
        self.suspense.get(asset).copied().unwrap_or_default()
    }

    pub fn available_unallocated(&self, asset: &AssetId) -> Result<Cash> {
        Ok(self.unallocated(asset).checked_add(self.suspense(asset).min(Cash::ZERO))?.max(Cash::ZERO))
    }

    pub(crate) fn commit_capital_cash(&mut self, asset: &AssetId, posting: CapitalCashPosting,
        credits: Option<&BTreeMap<StrategyId, Cash>>) {
        if let Some((owner, cash)) = posting.desk_cash {
            // A transfer must never change personal ownership or its tracking policy.
            self.strategies.get_mut(&owner).expect("staged desk book")
                .assets.balances.entry(asset.clone()).or_default().free = cash;
        }
        if let Some(unallocated) = posting.unallocated {
            self.unallocated.insert(asset.clone(), unallocated);
        }
        for (owner, cash) in posting.strategy_cash {
            let book = self.ensure_strategy(&owner);
            book.enable_managed_lot_basis();
            book.assets.balances.entry(asset.clone()).or_default().free = cash;
        }
        if let Some(credits) = credits {
            for (owner, amount) in credits {
                self.strategies.get_mut(owner).expect("staged destination")
                    .assets.reserve(asset, *amount).expect("prechecked capital hold");
            }
        }
    }

    pub(crate) fn release_capital_credits(&mut self, asset: &AssetId,
        credits: &BTreeMap<StrategyId, Cash>) -> Result<()> {
        // Precheck the entire batch before releasing either leg of a split.
        for (owner, amount) in credits {
            let balance = self.strategy(owner).ok_or(EconError::NotFound {
                what: "pending capital destination",
            })?.assets.balance(asset);
            if !amount.is_positive() || balance.reserved < *amount {
                return Err(EconError::Conflict { what: "missing capital hold" });
            }
            balance.free.checked_add(*amount)?;
        }
        for (owner, amount) in credits {
            self.strategy_mut(owner)?.assets.release(asset, *amount)?;
        }
        Ok(())
    }

    pub fn restore_managed_lot_basis(&mut self, owner: &StrategyId) -> Result<()> {
        let book = self.strategy_mut(owner)?;
        book.enable_managed_lot_basis();
        book.managed_lot_basis().map(|_| ())
    }

    /// Install the fully staged FIFO slices of one capital transfer. Called only
    /// by the single economic owner inside the journaled capital posting.
    pub(crate) fn replace_lots_after_transfer(&mut self, owner: &StrategyId, lots: Vec<Lot>) -> Result<()> {
        let book = self.strategy_mut(owner)?;
        book.lots = lots;
        book.rebuild_managed_lot_basis();
        Ok(())
    }

    /// Install externally verified opening balances (management path only).
    pub fn install_unallocated(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {
            return Err(EconError::InvalidInput(
                "unallocated balance cannot be negative".into(),
            ));
        }
        self.unallocated.insert(asset.clone(), amount);
        Ok(())
    }

    /// Move funds from the unallocated bucket into a strategy allocation.
    pub fn allocate(&mut self, strategy: &StrategyId, asset: &AssetId, amount: Cash) -> Result<()> {
        if amount.is_negative() {return Err(EconError::InvalidInput("negative allocation".into()));}
        let available = self.available_unallocated(asset)?;
        if available < amount {
            return Err(EconError::InsufficientFunds {
                asset: asset.as_str().to_string(),
                required: amount.to_canonical(),
                available: available.to_canonical(),
            });
        }
        self.unallocated
            .insert(asset.clone(), self.unallocated(asset).checked_sub(amount)?);
        let book = self.ensure_strategy(strategy);
        book.assets.credit_free(asset, amount)?;
        Ok(())
    }

    /// Allocate opening inventory with an approved cost basis, creating a FIFO lot.
    pub fn allocate_inventory(
        &mut self,
        strategy: &StrategyId,
        asset: &AssetId,
        qty: Cash,
        cost: Cash,
    ) -> Result<()> {
        if qty.is_negative() || cost.is_negative() {
            return Err(EconError::InvalidInput("negative inventory".into()));
        }
        let available = self.unallocated(asset).checked_add(self.suspense(asset).min(Cash::ZERO))?.max(Cash::ZERO);
        if available < qty {
            return Err(EconError::InsufficientFunds {
                asset: asset.as_str().to_string(),
                required: qty.to_canonical(),
                available: available.to_canonical(),
            });
        }
        self.unallocated
            .insert(asset.clone(), self.unallocated(asset).checked_sub(qty)?);
        let book = self.ensure_strategy(strategy);
        book.assets.credit_free(asset, qty)?;
        if qty.is_positive() {
            book.push_cost_lot(Lot {
                asset: asset.clone(),
                qty,
                cost,
                delivered: qty,
                entry_fee: Cash::ZERO,
                at_ns: 0,
                fill_ref: None,
            });
        }
        Ok(())
    }

    /// Return funds from a strategy allocation to the unallocated bucket.
    pub fn deallocate(
        &mut self,
        strategy: &StrategyId,
        asset: &AssetId,
        amount: Cash,
    ) -> Result<()> {
        let book = self.strategy_mut(strategy)?;
        book.assets.debit_free(asset, amount)?;
        let entry = self.unallocated.entry(asset.clone()).or_default();
        *entry = entry.checked_add(amount)?;
        Ok(())
    }

    /// Move an unexplained external difference into suspense (fail-closed).
    pub fn add_suspense(&mut self, asset: &AssetId, amount: Cash) -> Result<()> {
        let entry = self.suspense.entry(asset.clone()).or_default();
        *entry = entry.checked_add(amount)?;
        Ok(())
    }

    pub(crate) fn commit_suspense(&mut self, balances: BTreeMap<AssetId, Cash>) {
        for (asset, balance) in balances {
            if balance.is_zero() { self.suspense.remove(&asset); }
            else { self.suspense.insert(asset, balance); }
        }
    }

    pub(crate) fn suspense_exceeds_unallocated(&self) -> bool {
        self.suspense.iter().any(|(asset, delta)| delta.is_negative() && delta.raw().unsigned_abs()>self.unallocated(asset).raw() as u128)
    }

    pub fn accounted_assets(&self) -> std::collections::BTreeSet<AssetId> {
        self.unallocated.keys().chain(self.suspense.keys()).cloned()
            .chain(self.strategies.values().flat_map(|book| book.assets.assets().map(|(asset, _)| asset.clone())))
            .collect()
    }

    /// Total accounted quantity of an asset across strategies, unallocated and suspense.
    pub fn total(&self, asset: &AssetId) -> Result<Cash> {
        let mut total = self.unallocated(asset).checked_add(self.suspense(asset))?;
        for book in self.strategies.values() {
            total = total.checked_add(book.assets.total(asset)?)?;
        }
        Ok(total)
    }

    /// Conservation check against externally verified totals.
    pub fn check_conservation(&self, expected: &BTreeMap<AssetId, Cash>) -> Result<()> {
        for asset in expected.keys() {
            let observed = self.total(asset)?;
            let want = expected[asset];
            if observed != want {
                return Err(EconError::Conflict {
                    what: "asset conservation",
                });
            }
        }
        Ok(())
    }

    /// Private working set for one observed fill. Copy only touched balances and
    /// the FIFO lots the sale actually consumes. Buys and perpetuals copy no lots.
    pub(crate) fn stage_fill(
        &self,
        strategy: &StrategyId,
        base: &AssetId,
        quote: &AssetId,
        fee_asset: &AssetId,
        reserved_fee_asset: Option<&AssetId>,
        mut sale_qty: Cash,
    ) -> Result<(DomainLedger, Vec<usize>)> {
        let source = self.strategy(strategy).ok_or(EconError::NotFound {
            what: "strategy book",
        })?;
        let mut staged = DomainLedger::new();
        let book = staged.ensure_strategy(strategy);
        for asset in [Some(base), Some(quote), Some(fee_asset), reserved_fee_asset]
            .into_iter()
            .flatten()
        {
            if let Some(balance) = source.assets.balances.get(asset) {
                book.assets.balances.insert(asset.clone(), *balance);
            }
        }
        if let Some(total) = source.non_quote_fees.get(fee_asset) {
            book.non_quote_fees.insert(fee_asset.clone(), *total);
        }
        book.realized_pnl = source.realized_pnl;
        book.fees_paid = source.fees_paid;
        book.lifetime_bought = source.lifetime_bought;
        book.lifetime_sold = source.lifetime_sold;
        let mut indices = Vec::new();
        if sale_qty.is_positive() {
            for (i, lot) in source
                .lots
                .iter()
                .enumerate()
                .filter(|(_, lot)| &lot.asset == base)
            {
                indices.push(i);
                book.lots.push(lot.clone());
                sale_qty = sale_qty.checked_sub(sale_qty.min(lot.qty))?;
                if sale_qty.is_zero() {
                    break;
                }
            }
        }
        Ok((staged, indices))
    }

    /// Install a successfully calculated write set under the existing domain owner.
    pub(crate) fn commit_fill(
        &mut self,
        strategy: &StrategyId,
        mut staged: DomainLedger,
        mut consumed: Vec<usize>,
    ) {
        let mut updated = staged
            .strategies
            .remove(strategy)
            .expect("prepared fill book");
        let book = self
            .strategies
            .get_mut(strategy)
            .expect("single writer owns staged book");
        book.assets.balances.extend(updated.assets.balances);
        book.non_quote_fees.extend(updated.non_quote_fees);
        book.realized_pnl = updated.realized_pnl;
        book.fees_paid = updated.fees_paid;
        book.lifetime_bought = updated.lifetime_bought;
        book.lifetime_sold = updated.lifetime_sold;
        StrategyBook::apply_managed_lot_changes(&mut book.managed_lot_basis,
            consumed.iter().map(|index| &book.lots[*index]), updated.lots.iter());
        if consumed.is_empty() {
            book.lots.append(&mut updated.lots);
        } else {
            // Only the last selected lot can have a remainder.
            if let Some(remainder) = updated.lots.pop() {
                book.lots[consumed.pop().expect("selected FIFO lot")] = remainder;
            }
            if !consumed.is_empty() {
                let mut remove = consumed.into_iter().peekable();
                let mut index = 0;
                book.lots.retain(|_| {
                    let keep = remove.peek() != Some(&index);
                    if !keep {
                        remove.next();
                    }
                    index += 1;
                    keep
                });
            }
        }
    }

    /// Buy fill settlement: consume quote reservation, deliver base, record cost basis.
    ///
    /// `reserved_quote` is the amount reserved at admission; the unused remainder is
    /// released to free. Fees are charged in the quote asset for this candidate.
    pub fn settle_buy(
        &mut self,
        strategy: &StrategyId,
        base: &AssetId,
        quote: &AssetId,
        qty: Cash,
        price: Price,
        fee: Cash,
        reserved_quote: Cash,
        at_ns: i64,
        fill_ref: Option<crate::ids::Digest>,
    ) -> Result<FillSettlement> {
        self.settle_buy_net(
            strategy,
            base,
            quote,
            qty,
            qty,
            price.mul_qty_ceil(cash_to_qty(qty)?)?,
            fee,
            reserved_quote,
            at_ns,
            fill_ref,
        )
    }

    pub(crate) fn settle_buy_net(
        &mut self,
        strategy: &StrategyId,
        base: &AssetId,
        quote: &AssetId,
        qty: Cash,
        delivered: Cash,
        notional: Cash,
        fee: Cash,
        reserved_quote: Cash,
        at_ns: i64,
        fill_ref: Option<crate::ids::Digest>,
    ) -> Result<FillSettlement> {
        if qty.is_negative() || fee.is_negative() || reserved_quote.is_negative() {
            return Err(EconError::InvalidInput("negative fill component".into()));
        }
        if notional.is_negative() {return Err(EconError::InvalidInput("negative fill consideration".into()));}
        let actual = notional.checked_add(fee)?;
        if actual > reserved_quote {
            return Err(EconError::LimitExceeded {
                rule: "buy_fill_exceeds_reservation",
                limit: reserved_quote.to_canonical(),
                observed: actual.to_canonical(),
            });
        }
        let leftover = reserved_quote.checked_sub(actual)?;
        let book = self.strategy_mut(strategy)?;
        book.assets.consume_reserved(quote, actual)?;
        if !leftover.is_zero() {
            book.assets.release(quote, leftover)?;
        }
        book.assets.credit_free(base, delivered)?;
        let cost = notional;
        book.push_cost_lot(Lot {
            asset: base.clone(),
            qty: delivered,
            cost,
            delivered,
            entry_fee: fee,
            at_ns,
            fill_ref,
        });
        book.fees_paid = book.fees_paid.checked_add(fee)?;
        book.lifetime_bought = book.lifetime_bought.checked_add(notional)?;
        Ok(FillSettlement {
            cost_basis: cost,
            realized_pnl: Cash::ZERO,
            realized_entry_fee: Cash::ZERO,
            fee,
            released_reservation: leftover,
        })
    }

    /// Sell fill settlement: consume base reservation and FIFO lots, credit quote proceeds.
    pub fn settle_sell(
        &mut self,
        strategy: &StrategyId,
        base: &AssetId,
        quote: &AssetId,
        qty: Cash,
        price: Price,
        fee: Cash,
        reserved_base: Cash,
        at_ns: i64,
        _fill_ref: Option<crate::ids::Digest>,
    ) -> Result<FillSettlement> {
        self.settle_sell_net(
            strategy,
            base,
            quote,
            qty,
            qty,
            price.mul_qty_floor(cash_to_qty(qty)?)?,
            fee,
            reserved_base,
            at_ns,
            _fill_ref,
        )
    }

    pub(crate) fn settle_sell_net(
        &mut self,
        strategy: &StrategyId,
        base: &AssetId,
        quote: &AssetId,
        qty: Cash,
        consumed: Cash,
        notional: Cash,
        fee: Cash,
        reserved_base: Cash,
        _at_ns: i64,
        _fill_ref: Option<crate::ids::Digest>,
    ) -> Result<FillSettlement> {
        if qty.is_negative() || fee.is_negative() || reserved_base.is_negative() {
            return Err(EconError::InvalidInput("negative fill component".into()));
        }
        if notional.is_negative() {return Err(EconError::InvalidInput("negative fill consideration".into()));}
        let proceeds = notional.checked_sub(fee)?;
        let book = self.strategy_mut(strategy)?;
        if reserved_base < consumed {
            return Err(EconError::LimitExceeded {
                rule: "sell_fill_exceeds_reservation",
                limit: reserved_base.to_canonical(),
                observed: qty.to_canonical(),
            });
        }
        let (cost_basis, realized_entry_fee) = book.consume_lots(base, consumed)?;
        let released = reserved_base.checked_sub(consumed)?;
        book.assets.consume_reserved(base, consumed)?;
        if !released.is_zero() {
            book.assets.release(base, released)?;
        }
        book.assets.credit_free(quote, proceeds)?;
        let pnl = proceeds.checked_sub(cost_basis)?;
        book.realized_pnl = book.realized_pnl.checked_add(pnl)?;
        book.fees_paid = book.fees_paid.checked_add(fee)?;
        book.lifetime_sold = book.lifetime_sold.checked_add(notional)?;
        Ok(FillSettlement {
            cost_basis,
            realized_pnl: pnl,
            realized_entry_fee,
            fee,
            released_reservation: released,
        })
    }

    /// Invariant: lot quantities for `base` equal the strategy's `base` total.
    pub fn check_lots(&self, strategy: &StrategyId, base: &AssetId) -> Result<()> {
        let book = self.strategy(strategy).ok_or(EconError::NotFound {
            what: "strategy book",
        })?;
        let lot_total = book.lot_qty(base)?;
        let balance_total = book.assets.total(base)?;
        if lot_total != balance_total {
            return Err(EconError::Conflict {
                what: "inventory lots vs balance",
            });
        }
        Ok(())
    }

    /// Invariant: every per-asset FIFO queue equals that asset's strategy total.
    ///
    /// Assets with a balance but no lot queue are treated as cash-like allocations
    /// (only the assets that carry lots are inventory). Use `check_lots` to prove a
    /// specific inventory asset equals its queue.
    pub fn check_lots_all(&self) -> Result<()> {
        for (strategy, book) in &self.strategies {
            for asset in book.lot_assets() {
                self.check_lots(strategy, &asset)?;
            }
            for lot in &book.lots {
                if lot.qty.is_negative() || lot.cost.is_negative() {
                    return Err(EconError::Conflict {
                        what: "negative inventory lot",
                    });
                }
            }
        }
        Ok(())
    }

    /// Structural invariants that never depend on external expected totals.
    pub fn check_invariants(&self) -> Result<()> {
        let mut shared = Cash::ZERO;
        for (id, amount) in &self.shared_net {
            if amount.is_zero() || self.strategy(id).is_none() {
                return Err(EconError::Conflict { what: "invalid shared quote owner" });
            }
            shared = shared.checked_add(*amount)?;
        }
        if !shared.is_zero() {
            return Err(EconError::Conflict { what: "unbalanced shared quote" });
        }
        for balance in self.unallocated.values() {
            if balance.is_negative() {
                return Err(EconError::Conflict {
                    what: "negative unallocated bucket",
                });
            }
        }
        for (strategy, book) in &self.strategies {
            book.assets.check_balances().map_err(|_| EconError::Conflict {
                what: "negative strategy balance",
            })?;
            let _ = strategy;
        }
        self.check_lots_all()
    }

    /// Sum of every strategy's free balance for one asset (domain-level view).
    pub fn allocated_free(&self, asset: &AssetId) -> Result<Cash> {
        let mut total = Cash::ZERO;
        for book in self.strategies.values() {
            total = total.checked_add(book.assets.balance(asset).free)?;
        }
        Ok(total)
    }

    /// Sum of every strategy's reserved balance for one asset.
    pub fn allocated_reserved(&self, asset: &AssetId) -> Result<Cash> {
        let mut total = Cash::ZERO;
        for book in self.strategies.values() {
            total = total.checked_add(book.assets.balance(asset).reserved)?;
        }
        Ok(total)
    }

    /// Deterministic snapshot of the whole domain ledger.
    pub fn to_state_json(&self) -> Json {
        let strategies = self
            .strategies
            .iter()
            .map(|(strategy, book)| {
                Json::object()
                    .set("strategy", Json::str(strategy.as_str()))
                    .set("book", book.to_state_json())
            })
            .collect();
        let unallocated = self
            .unallocated
            .iter()
            .map(|(asset, amount)| {
                Json::object()
                    .set("asset", Json::str(asset.as_str()))
                    .set("amount", cash_json(*amount))
            })
            .collect();
        let suspense = self
            .suspense
            .iter()
            .map(|(asset, amount)| {
                Json::object()
                    .set("asset", Json::str(asset.as_str()))
                    .set("amount", cash_json(*amount))
            })
            .collect();
        let mut state = Json::object();
        if !self.shared_net.is_empty() {
            state = state.set("shared_quote_net_v1", Json::array(self.shared_net.iter().map(|(id, amount)|
                Json::object().set("strategy", Json::str(id.as_str())).set("amount", cash_json(*amount))
            ).collect()));
        }
        state.set("schema", Json::str(LEDGER_STATE_SCHEMA))
            .set("strategies", Json::array(strategies))
            .set("unallocated", Json::array(unallocated))
            .set("suspense", Json::array(suspense))
    }

    pub fn from_state_json(value: &Json) -> Result<DomainLedger> {
        if value.str_field("schema")? != LEDGER_STATE_SCHEMA || value.get("retained_profit").is_some() {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible ledger; verify exchange state and reset"));
        }
        let mut strategies = BTreeMap::new();
        for entry in value
            .get("strategies")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing strategies".into()))?
        {
            let strategy = StrategyId::new(entry.str_field("strategy")?)?;
            let book = StrategyBook::from_state_json(
                entry
                    .get("book")
                    .ok_or_else(|| EconError::InvalidJson("missing book".into()))?,
            )?;
            if strategies.insert(strategy, book).is_some() {
                return Err(EconError::InvalidJson(
                    "duplicate strategy book in snapshot".into(),
                ));
            }
        }
        let mut unallocated = BTreeMap::new();
        for entry in value
            .get("unallocated")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing unallocated".into()))?
        {
            let asset = asset_field(entry, "asset")?;
            let amount = cash_field(entry, "amount")?;
            if amount.is_negative() {
                return Err(EconError::InvalidJson("negative unallocated".into()));
            }
            if unallocated.insert(asset, amount).is_some() {
                return Err(EconError::InvalidJson("duplicate unallocated".into()));
            }
        }
        let mut suspense = BTreeMap::new();
        for entry in value
            .get("suspense")
            .and_then(Json::as_array)
            .ok_or_else(|| EconError::InvalidJson("missing suspense".into()))?
        {
            let asset = asset_field(entry, "asset")?;
            let amount = cash_field(entry, "amount")?;
            if suspense.insert(asset, amount).is_some() {
                return Err(EconError::InvalidJson("duplicate suspense".into()));
            }
        }
        let mut shared_net = BTreeMap::new();
        if let Some(entries) = value.get("shared_quote_net_v1") {
            for row in entries.as_array().ok_or_else(|| EconError::InvalidJson("shared quote flows".into()))? {
                let id = StrategyId::new(row.str_field("strategy")?)?;
                if shared_net.insert(id, cash_field(row, "amount")?).is_some() {
                    return Err(EconError::InvalidJson("duplicate shared quote flow".into()));
                }
            }
        }
        let ledger = DomainLedger {
            shared_net,
            strategies,
            unallocated,
            suspense,
        };
        ledger.check_invariants()?;
        Ok(ledger)
    }

    /// Spot buy reservation requirement: worst-case notional at the limit price plus fee.
    pub fn buy_reservation(price: Price, qty: Qty, fee_bps: crate::fixed::Bps) -> Result<Cash> {
        let notional = price.mul_qty_ceil(qty)?;
        notional.checked_add(notional.fee_ceil(fee_bps)?)
    }
}

pub fn cash_to_qty(amount: Cash) -> Result<Qty> {
    amount.to_qty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::Bps;

    fn strategy(name: &str) -> StrategyId {
        StrategyId::new(name).unwrap()
    }
    fn asset(name: &str) -> AssetId {
        AssetId::new(name).unwrap()
    }

    fn funded() -> DomainLedger {
        let mut ledger = DomainLedger::new();
        ledger.install_unallocated(&asset("USDT"), Cash::parse("10000").unwrap()).unwrap();
        ledger.install_unallocated(&asset("BTC"), Cash::parse("2").unwrap()).unwrap();
        ledger
            .allocate(&strategy("s1"), &asset("USDT"), Cash::parse("6000").unwrap())
            .unwrap();
        ledger
            .allocate(&strategy("s2"), &asset("USDT"), Cash::parse("4000").unwrap())
            .unwrap();
        ledger
            .allocate_inventory(
                &strategy("s1"),
                &asset("BTC"),
                Cash::parse("1").unwrap(),
                Cash::parse("100").unwrap(),
            )
            .unwrap();
        ledger
            .allocate_inventory(
                &strategy("s2"),
                &asset("BTC"),
                Cash::parse("1").unwrap(),
                Cash::parse("110").unwrap(),
            )
            .unwrap();
        ledger
    }

    #[test]
    fn partial_sales_and_redemption_share_one_fifo_fee_across_restart() {
        let mut ledger = funded();
        let owner = strategy("s1");
        let quote = asset("USDT");
        let base = asset("YES");
        let quantity = Cash::parse("3").unwrap();
        let unit = Cash::parse("1").unwrap();
        let fee = Cash::from_raw(2);
        let reserve = quantity.checked_add(fee).unwrap();
        ledger.strategy_mut(&owner).unwrap().assets.reserve(&quote, reserve).unwrap();
        let buy = ledger.settle_buy(&owner, &base, &quote, quantity,
            Price::parse("1").unwrap(), fee, reserve, 0, None).unwrap();
        assert_eq!(buy.realized_entry_fee, Cash::ZERO);
        for expected in [0, 1] {
            ledger = DomainLedger::from_state_json(&ledger.to_state_json()).unwrap();
            ledger.strategy_mut(&owner).unwrap().assets.reserve(&base, unit).unwrap();
            let sale = ledger.settle_sell(&owner, &base, &quote, unit,
                Price::parse("1").unwrap(), Cash::ZERO, unit, 1, None).unwrap();
            assert_eq!(sale.realized_entry_fee, Cash::from_raw(expected));
            assert_eq!(FillSettlement::from_json(&sale.to_json()).unwrap(), sale);
        }
        let book = ledger.strategy_mut(&owner).unwrap();
        let (_, last_fee) = book.settle_redemption(
            &base, &quote, &quote, unit, unit, &quote, Cash::ZERO,
        ).unwrap();
        assert_eq!(last_fee, Cash::from_raw(1));
        assert_eq!(book.fees_paid, fee);
        assert_eq!(book.assets.balance(&quote).free, Cash::parse("6000").unwrap().checked_sub(fee).unwrap());
        assert_eq!(book.lot_qty(&base).unwrap(), Cash::ZERO);
    }

    #[test]
    fn ledger_v1_is_refused_even_when_empty() {
        let prior = DomainLedger::new().to_state_json().set("schema", Json::str("myrmeon-ledger-state/1"));
        let err = DomainLedger::from_state_json(&prior).unwrap_err();
        assert!(err.to_string().contains("REINITIALIZE_REQUIRED"));
    }

    #[test]
    fn buy_then_sell_conserves_and_books_pnl() {
        let mut ledger = funded();
        let s1 = strategy("s1");
        let usdt = asset("USDT");
        let btc = asset("BTC");
        let reserve =
            DomainLedger::buy_reservation(Price::parse("100").unwrap(), Qty::parse("2").unwrap(), Bps(10))
                .unwrap();
        ledger.strategy_mut(&s1).unwrap().assets.reserve(&usdt, reserve).unwrap();
        let settled = ledger
            .settle_buy(
                &s1,
                &btc,
                &usdt,
                Cash::parse("2").unwrap(),
                Price::parse("100").unwrap(),
                Cash::parse("0.2").unwrap(),
                reserve,
                1,
                None,
            )
            .unwrap();
        assert_eq!(settled.released_reservation, Cash::ZERO);
        assert_eq!(ledger.strategy(&s1).unwrap().assets.balance(&btc).free, Cash::parse("3").unwrap());
        assert_eq!(
            ledger.strategy(&s1).unwrap().assets.balance(&usdt).free,
            Cash::parse("5799.8").unwrap()
        );
        ledger.check_lots(&s1, &btc).unwrap();
        // Sell one BTC at 120 with 0.1 fee.
        ledger.strategy_mut(&s1).unwrap().assets.reserve(&btc, Cash::parse("1").unwrap()).unwrap();
        let settled = ledger
            .settle_sell(
                &s1,
                &btc,
                &usdt,
                Cash::parse("1").unwrap(),
                Price::parse("120").unwrap(),
                Cash::parse("0.1").unwrap(),
                Cash::parse("1").unwrap(),
                2,
                None,
            )
            .unwrap();
        assert_eq!(settled.cost_basis, Cash::parse("100").unwrap());
        assert_eq!(settled.realized_pnl, Cash::parse("19.9").unwrap());
        ledger.check_lots(&s1, &btc).unwrap();
        // Conservation: domain started with 2 BTC, bought 2 and sold 1 => 3 BTC.
        // USDT total is initial 10000 minus the fees that left the account.
        assert_eq!(ledger.total(&btc).unwrap(), Cash::parse("3").unwrap());
        assert_eq!(ledger.total(&usdt).unwrap(), Cash::parse("9919.7").unwrap());
        // Strategy s2's inventory is untouched.
        assert_eq!(ledger.strategy(&strategy("s2")).unwrap().assets.balance(&btc).free, Cash::parse("1").unwrap());
    }

    #[test]
    fn cannot_sell_other_strategys_inventory() {
        let mut ledger = funded();
        let s2 = strategy("s2");
        let btc = asset("BTC");
        // s2 only has 1 BTC; trying to reserve 1.5 must fail even though s1 also holds BTC.
        assert!(ledger
            .strategy_mut(&s2)
            .unwrap()
            .assets
            .reserve(&btc, Cash::parse("1.5").unwrap())
            .is_err());
    }

    #[test]
    fn fifo_lots_are_consumed_in_order() {
        let mut ledger = DomainLedger::new();
        let s1 = strategy("s1");
        let usdt = asset("USDT");
        let btc = asset("BTC");
        ledger.install_unallocated(&usdt, Cash::parse("1000").unwrap()).unwrap();
        ledger.allocate(&s1, &usdt, Cash::parse("1000").unwrap()).unwrap();
        for (price, qty) in [("100", "1"), ("200", "1")] {
            let reserve = DomainLedger::buy_reservation(
                Price::parse(price).unwrap(),
                Qty::parse(qty).unwrap(),
                Bps(0),
            )
            .unwrap();
            ledger.strategy_mut(&s1).unwrap().assets.reserve(&usdt, reserve).unwrap();
            ledger
                .settle_buy(
                    &s1,
                    &btc,
                    &usdt,
                    Cash::parse(qty).unwrap(),
                    Price::parse(price).unwrap(),
                    Cash::ZERO,
                    reserve,
                    1,
                    None,
                )
                .unwrap();
        }
        ledger.strategy_mut(&s1).unwrap().assets.reserve(&btc, Cash::parse("1").unwrap()).unwrap();
        let settled = ledger
            .settle_sell(
                &s1,
                &btc,
                &usdt,
                Cash::parse("1").unwrap(),
                Price::parse("150").unwrap(),
                Cash::ZERO,
                Cash::parse("1").unwrap(),
                2,
                None,
            )
            .unwrap();
        assert_eq!(settled.cost_basis, Cash::parse("100").unwrap());
        assert_eq!(settled.realized_pnl, Cash::parse("50").unwrap());
        assert_eq!(ledger.strategy(&s1).unwrap().lots[0].cost, Cash::parse("200").unwrap());
    }

    #[test]
    fn conservation_detects_mismatch() {
        let ledger = funded();
        let mut expected = BTreeMap::new();
        expected.insert(asset("USDT"), Cash::parse("9999").unwrap());
        assert!(ledger.check_conservation(&expected).is_err());
        let mut expected = BTreeMap::new();
        expected.insert(asset("USDT"), Cash::parse("10000").unwrap());
        expected.insert(asset("BTC"), Cash::parse("2").unwrap());
        ledger.check_conservation(&expected).unwrap();
    }

    #[test]
    fn buy_reservation_ceils_fees() {
        let reserve =
            DomainLedger::buy_reservation(Price::parse("0.1").unwrap(), Qty::parse("1").unwrap(), Bps(1))
                .unwrap();
        // notional 0.1 + fee ceil(0.00001) = 0.10001
        assert_eq!(reserve.to_canonical(), "0.10001");
    }

    #[test]
    fn per_asset_lots_never_mix_across_inventory_assets() {
        let mut ledger = DomainLedger::new();
        let s1 = strategy("s1");
        let usdt = asset("USDT");
        let btc = asset("BTC");
        let eth = asset("ETH");
        ledger.install_unallocated(&usdt, Cash::parse("10000").unwrap()).unwrap();
        ledger.install_unallocated(&btc, Cash::parse("2").unwrap()).unwrap();
        ledger.install_unallocated(&eth, Cash::parse("20").unwrap()).unwrap();
        ledger.allocate(&s1, &usdt, Cash::parse("10000").unwrap()).unwrap();
        ledger
            .allocate_inventory(&s1, &btc, Cash::parse("2").unwrap(), Cash::parse("200").unwrap())
            .unwrap();
        ledger
            .allocate_inventory(&s1, &eth, Cash::parse("20").unwrap(), Cash::parse("40").unwrap())
            .unwrap();
        let reserved = Cash::parse("0.12345678").unwrap();
        let check = |ledger: &DomainLedger| {
            let book = ledger.strategy(&s1).unwrap();
            assert_eq!(book.deployed_cost(reserved, true), book.deployed_cost(reserved, false));
            assert!(book.deployed_cost(Cash::from_raw(i128::MAX), true).is_err());
        };
        check(&ledger);
        ledger.restore_managed_lot_basis(&s1).unwrap();
        check(&ledger);
        // Sell 1 BTC at 150. FIFO must not touch the ETH queue.
        ledger
            .strategy_mut(&s1)
            .unwrap()
            .assets
            .reserve(&btc, Cash::parse("1").unwrap())
            .unwrap();
        let settled = ledger
            .settle_sell(
                &s1,
                &btc,
                &usdt,
                Cash::parse("1").unwrap(),
                Price::parse("150").unwrap(),
                Cash::ZERO,
                Cash::parse("1").unwrap(),
                2,
                None,
            )
            .unwrap();
        assert_eq!(settled.cost_basis, Cash::parse("100").unwrap());
        assert_eq!(settled.realized_pnl, Cash::parse("50").unwrap());
        let book = ledger.strategy(&s1).unwrap();
        assert_eq!(book.lot_qty(&btc).unwrap(), Cash::parse("1").unwrap());
        assert_eq!(book.lot_cost(&btc).unwrap(), Cash::parse("100").unwrap());
        assert_eq!(book.lot_qty(&eth).unwrap(), Cash::parse("20").unwrap());
        assert_eq!(book.lot_cost(&eth).unwrap(), Cash::parse("40").unwrap());
        check(&ledger);
        let mut restored = DomainLedger::from_state_json(&ledger.to_state_json()).unwrap();
        restored.restore_managed_lot_basis(&s1).unwrap();
        check(&restored);
        ledger.check_lots(&s1, &btc).unwrap();
        ledger.check_lots(&s1, &eth).unwrap();
        ledger.check_lots_all().unwrap();
        ledger.check_invariants().unwrap();
    }

    #[test]
    fn conservation_holds_across_several_strategy_allocations() {
        let ledger = funded();
        ledger.check_invariants().unwrap();
        let mut expected = BTreeMap::new();
        expected.insert(asset("USDT"), Cash::parse("10000").unwrap());
        expected.insert(asset("BTC"), Cash::parse("2").unwrap());
        ledger.check_conservation(&expected).unwrap();
        assert_eq!(
            ledger.allocated_free(&asset("USDT")).unwrap(),
            Cash::parse("10000").unwrap()
        );
        assert_eq!(
            ledger.allocated_free(&asset("BTC")).unwrap(),
            Cash::parse("2").unwrap()
        );
        assert_eq!(ledger.unallocated(&asset("USDT")), Cash::ZERO);
    }

    #[test]
    fn ledger_state_json_roundtrips_exactly() {
        let mut ledger = funded();
        // Exercise non-zero reserved balances and PnL before snapshotting.
        ledger
            .strategy_mut(&strategy("s1"))
            .unwrap()
            .assets
            .reserve(&asset("USDT"), Cash::parse("100").unwrap())
            .unwrap();
        let encoded = ledger.to_state_json();
        let decoded = DomainLedger::from_state_json(&encoded).unwrap();
        assert_eq!(decoded, ledger);
        assert_eq!(decoded.to_state_json().canonical_string(), encoded.canonical_string());
        assert!(DomainLedger::from_state_json(&Json::object()).is_err());
    }

    #[test]
    fn check_invariants_rejects_corrupted_balance() {
        let ledger = funded();
        // Corrupt a lot quantity through snapshot decode: a lot/balance mismatch must fail.
        let mut encoded = ledger.to_state_json();
        if let Json::Object(ref mut root) = encoded {
            if let Some(Json::Array(ref mut strategies)) = root.get_mut("strategies") {
                if let Some(Json::Object(ref mut first)) = strategies.first_mut() {
                    if let Some(Json::Object(ref mut book)) = first.get_mut("book") {
                        if let Some(Json::Array(ref mut lots)) = book.get_mut("lots") {
                            if let Some(Json::Object(ref mut lot)) = lots.first_mut() {
                                lot.insert("qty".into(), Json::str("0"));
                            }
                        }
                    }
                }
            }
        }
        assert!(DomainLedger::from_state_json(&encoded).is_err());
    }
}
