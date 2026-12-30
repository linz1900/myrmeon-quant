//! A confirmed quote fee is a separate cash movement. The gross exchange
//! and the original settlement identity survive all later corrections.
use super::{bad, field, Order, Session};
use crate::delivery::{Delivery, DeliveryBook, Holds, Model};
use crate::ids::Side;
use crate::ledger::DomainLedger;
use crate::{Cash, Digest, Json, Result, ScopeId, StrategyId};
use std::collections::BTreeMap;

// An immutable interval in the original lot, retained even after disposal.
// Reprice its cumulative endpoints, never a rounded incremental delta.
struct Slice {
    buy: Digest,
    before: Cash,
    after: Cash,
    delivered: Cash,
}

struct Charge {
    owner: StrategyId,
    expected: Cash,
    held: Cash,
    confirmed: Option<(ScopeId, Cash)>,
    posted: bool,
    buy: bool,
    security: bool,
}

impl Charge {
    fn target(&self) -> Cash {
        if self.confirmed.is_none() && (self.buy || self.posted) {
            self.expected
        } else {
            Cash::ZERO
        }
    }

    fn amount(&self) -> Cash {
        self.confirmed.as_ref().map_or(Cash::ZERO, |v| v.1)
    }
}

#[derive(Default)]
pub(super) struct Reports {
    // A native report ID belongs to this funded account, across all orders.
    seen: BTreeMap<ScopeId, Digest>,
    charges: BTreeMap<Digest, Charge>,
    execution_order: Vec<Digest>,
    // Absolute bound on quote postings and allocations, including
    // pending principal. No signed cancellation can conceal an overflow.
    gross_quote: Cash,
    closed: BTreeMap<Digest, Vec<Slice>>,
}

fn cash(value: Cash) -> Json {
    Json::str(value.to_canonical())
}

fn share(amount: Cash, closed: Cash, delivered: Cash) -> Result<Cash> {
    if closed == delivered {
        return Ok(amount);
    }
    if amount.is_zero() || closed.is_zero() {
        return Ok(Cash::ZERO);
    }
    // Delivered and closed are bounded by Qty (u64). Decompose a
    // potentially much larger signed fee before multiplication. The
    // signed remainder has the same sign and truncates toward zero.
    let (n, d) = (closed.raw(), delivered.raw());
    if n < 0 || d <= n || d > i128::from(u64::MAX) {
        return Err(bad("invalid allocation interval"));
    }
    let a = amount.raw();
    let fraction = ((a % d).unsigned_abs() * n as u128 / d as u128) as i128;
    Ok(Cash::from_raw((a / d) * n + fraction * a.signum()))
}

impl Reports {
    pub(super) fn bind(&mut self, account: &DeliveryBook) -> Result<()> {
        self.gross_quote = account.ledger.total(&account.contract.quote)?;
        Ok(())
    }

    pub(super) fn execution(&mut self, d: &Delivery, expected: Cash) -> Result<()> {
        self.gross_quote.add_assign(d.principal)?;
        let buy = d.side == Side::Buy;
        if expected.is_negative() || (!buy && expected >= d.principal) {
            return Err(bad("uncovered sale estimate"));
        }
        let charge = Charge {
            owner: d.strategy.clone(),
            expected,
            held: Cash::ZERO,
            confirmed: None,
            posted: d.value_ns == d.traded_ns,
            buy,
            security: d.model == Model::Security,
        };
        if self.charges.insert(d.id, charge).is_some() {
            return Err(bad("duplicate fee execution"));
        }
        self.execution_order.push(d.id);
        Ok(())
    }

    pub(super) fn observe(&mut self, d: &Delivery, ledger: &DomainLedger) -> Result<()> {
        if d.model != Model::Security || d.side != Side::Sell {
            return Ok(());
        }
        let book = ledger
            .strategy(&d.strategy)
            .ok_or(bad("missing sale owner"))?;
        let mut remaining = d.payable;
        let mut parts = Vec::new();
        for lot in book.lots.iter().filter(|l| l.asset == d.pay) {
            let take = remaining.min(lot.qty);
            let before = lot.delivered.checked_sub(lot.qty)?;
            parts.push(Slice {
                buy: lot.fill_ref.ok_or(bad("missing lot execution"))?,
                before,
                after: before.checked_add(take)?,
                delivered: lot.delivered,
            });
            remaining = remaining.checked_sub(take)?;
            if remaining.is_zero() {
                break;
            }
        }
        if !remaining.is_zero() || self.closed.insert(d.id, parts).is_some() {
            return Err(bad("unmatched sale allocation"));
        }
        Ok(())
    }

    pub(super) fn posted(&mut self, account: &mut DeliveryBook, ids: &[Digest]) -> Result<()> {
        for id in ids {
            let fee = self
                .charges
                .get_mut(id)
                .ok_or(bad("unknown fee execution"))?;
            if fee.posted {
                return Err(bad("duplicate fee delivery"));
            }
            fee.posted = true;
            if !fee.buy && fee.security {
                let book = account.ledger.strategy_mut(&fee.owner)?;
                book.realized_pnl = book.realized_pnl.checked_sub(fee.amount())?;
            }
        }
        self.cover(account)
    }

    // A sale's principal cannot fund an order before delivery. At delivery
    // actual debt takes priority. An uncovered estimate is not debt, but
    // it fences the wallet until funded or replaced by a confirmed report.
    pub(super) fn cover(&mut self, account: &mut DeliveryBook) -> Result<()> {
        let asset = &account.contract.quote;
        // Mode-specific digests must never determine funding priority.
        for id in &self.execution_order {
            let fee = self
                .charges
                .get_mut(id)
                .ok_or(bad("missing execution estimate"))?;
            let missing = fee.target().checked_sub(fee.held)?;
            if missing.is_positive() {
                let assets = &mut account.ledger.strategy_mut(&fee.owner)?.assets;
                let available = missing.min(assets.balance(asset).free);
                if available.is_positive() {
                    assets.reserve(asset, available)?;
                    fee.held = fee.held.checked_add(available)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn frozen(&self, ledger: &DomainLedger) -> bool {
        !self.charges.is_empty()
            && (ledger.has_settlement_due() || self.charges.values().any(|c| c.held != c.target()))
    }

    pub(super) fn pending(&self, ledger: &DomainLedger) -> bool {
        self.frozen(ledger) || self.charges.values().any(|c| c.confirmed.is_none())
    }

    pub(super) fn locks<'a>(
        &'a self,
        account: &'a DeliveryBook,
        locks: &mut Holds<'a>,
    ) -> Result<()> {
        for c in self.charges.values() {
            if c.held.is_positive() {
                locks
                    .entry((&c.owner, &account.contract.quote))
                    .or_default()
                    .add_assign(c.held)?;
            }
        }
        Ok(())
    }

    pub(super) fn projection(
        &self,
        orders: &BTreeMap<ScopeId, Order>,
        account: &DeliveryBook,
    ) -> Result<(Vec<Json>, Vec<Json>)> {
        let mut unallocated = BTreeMap::new();
        let mut sales = Vec::new();
        let mut gains = BTreeMap::<_, Cash>::new();
        for (id, gross) in &account.sales {
            let mut sale = *gross;
            let exit = &self.charges[id];
            sale.fee = exit.amount();
            sale.realized_pnl = sale.realized_pnl.checked_sub(sale.fee)?;
            gains
                .entry(&exit.owner)
                .or_default()
                .add_assign(sale.realized_pnl)?;
            for part in self.closed.get(id).ok_or(bad("missing closed lot"))? {
                let amount = self.charges[&part.buy].amount();
                let end = share(amount, part.after, part.delivered)?;
                let start = share(amount, part.before, part.delivered)?;
                let attributed = end.checked_sub(start)?;
                let remaining = unallocated.entry(part.buy).or_insert(amount);
                *remaining = remaining.checked_sub(attributed)?;
                sale.realized_entry_fee.add_assign(attributed)?;
            }
            sale.realized_pnl.checked_sub(sale.realized_entry_fee)?;
            sales.push(sale.to_json().set("id", Json::str(id.hex())));
        }

        // Compare the attribution with the actual inventory left in the
        // ledger. Lots carry gross principal only in this profile.
        let mut open = BTreeMap::new();
        for (owner, book) in account.ledger.strategies() {
            if gains.get(owner).copied().unwrap_or_default() != book.realized_pnl {
                return Err(bad("inconsistent realized sale charges"));
            }
            for lot in &book.lots {
                let id = lot.fill_ref.ok_or(bad("unattributed gross lot"))?;
                let amount = self.charges[&id].amount();
                let closed = lot.delivered.checked_sub(lot.qty)?;
                let basis = amount.checked_sub(share(amount, closed, lot.delivered)?)?;
                if open.insert(id, basis).is_some() {
                    return Err(bad("reused gross lot"));
                }
            }
        }

        let mut rows = Vec::new();
        let mut totals = BTreeMap::<_, Cash>::new();
        for (id, order) in orders {
            let mut states = Vec::new();
            let mut outstanding = Cash::ZERO;
            let mut charged = Cash::ZERO;
            for execution in &order.executions {
                let c = &self.charges[execution];
                let basis = open.get(execution).copied().unwrap_or_default();
                if c.security
                    && c.buy
                    && c.posted
                    && unallocated
                        .get(execution)
                        .copied()
                        .unwrap_or_else(|| c.amount())
                        != basis
                {
                    return Err(bad("inconsistent entry fee allocation"));
                }
                if c.confirmed.is_none() {
                    outstanding.add_assign(c.expected)?;
                }
                charged.add_assign(c.amount())?;
                states.push(
                    Json::object()
                        .set("delivery", Json::str(execution.hex()))
                        .set("expected", cash(c.expected))
                        .set("held", cash(c.held))
                        .set(
                            "confirmed",
                            c.confirmed.as_ref().map_or(Json::Null, |v| cash(v.1)),
                        )
                        .set(
                            "latest",
                            c.confirmed
                                .as_ref()
                                .map_or(Json::Null, |v| Json::str(v.0.as_str())),
                        )
                        .set("open_entry_fee", cash(basis)),
                );
            }
            if let Some(fees) = &order.fees {
                if !matches!(order.status, super::Status::Queued)
                    && (outstanding != fees.held() || charged != fees.charged())
                {
                    return Err(bad("fee order differs from executions"));
                }
            }
            totals
                .entry(&order.strategy)
                .or_default()
                .add_assign(charged)?;
            rows.push(order.report(id).set("fee_state", Json::array(states)));
        }
        for (strategy, book) in account.ledger.strategies() {
            if totals.get(strategy).copied().unwrap_or_default() != book.fees_paid {
                return Err(bad("ledger differs from fee charges"));
            }
        }
        Ok((rows, sales))
    }
}

fn fact_id(id: &ScopeId) -> Digest {
    Digest::of_json(&Json::array(vec![
        Json::str("reported-ioc/1-fee"),
        Json::str(id.as_str()),
    ]))
}

impl Session {
    // A duplicate and a newly confirmed zero charge have different cursors.
    pub(super) fn fee(&mut self, event: &Json) -> Result<Option<Cash>> {
        event.config_fields(
            "fee report",
            &[
                "type", "at_ns", "id", "order", "strategy", "delivery", "asset", "amount", "prior",
            ],
        )?;
        let id = ScopeId::new(event.str_field("id")?)?;
        let order_id = ScopeId::new(event.str_field("order")?)?;
        let order = self
            .orders
            .get_mut(&order_id)
            .ok_or(bad("unknown fee order"))?;
        let execution = Digest::parse_hex(event.str_field("delivery")?)?;
        let asset = &self.account.contract.quote;
        let amount = Cash::parse(event.str_field("amount")?)?;
        if order.strategy.as_str() != event.str_field("strategy")?
            || event.str_field("asset")? != asset.as_str()
            || execution.hex() != event.str_field("delivery")?
            || !order.executions.contains(&execution)
            || amount.to_canonical() != event.str_field("amount")?
        {
            return Err(bad("invalid fee binding or amount"));
        }
        let mut fact = event.clone();
        if let Json::Object(map) = &mut fact {
            map.remove("at_ns");
        }
        let digest = Digest::of_json(&fact);
        if let Some(old) = self.reported.seen.get(&id) {
            return if *old == digest {
                Ok(None)
            } else {
                Err(bad("conflicting native fee report"))
            };
        }
        let fee = self
            .reported
            .charges
            .get_mut(&execution)
            .ok_or(bad("missing fee charge"))?;
        let fees = order.fees.as_mut().ok_or(bad("missing fee admission"))?;
        let effect = match (field(event, "prior")?, fee.confirmed.as_ref()) {
            (Json::Null, None) => fees.report(fact_id(&id), execution, asset, amount)?,
            (Json::Str(previous), Some((head, _))) if previous == head.as_str() => {
                fees.correct(fact_id(&id), fact_id(head), asset, amount)?
            }
            _ => return Err(bad("invalid fee predecessor")),
        };
        // Preserve enough range for every future discharge, fee allocation
        // and reversal. In particular, i128::MIN cannot round-trip as cash.
        let magnitude = |v: Cash| {
            if v.is_negative() {
                v.checked_neg()
            } else {
                Ok(v)
            }
        };
        self.reported.gross_quote = self
            .reported
            .gross_quote
            .checked_sub(magnitude(fee.amount())?)?
            .checked_add(magnitude(amount)?)?;
        let released = fee.held;
        if effect.duplicate || effect.released < released {
            return Err(bad("unexpected fee release"));
        }
        let book = self.account.ledger.strategy_mut(&order.strategy)?;
        if released.is_positive() {
            book.assets.release(asset, released)?;
        }
        book.assets
            .apply_external_cash(asset, effect.charge.checked_neg()?)?;
        book.fees_paid.add_assign(effect.charge)?;
        if fee.security && !fee.buy && fee.posted {
            book.realized_pnl = book.realized_pnl.checked_sub(effect.charge)?;
        }
        fee.held = Cash::ZERO;
        fee.confirmed = Some((id.clone(), amount));
        #[cfg(feature = "local-covered-journal")]
        if let Some(trace) = &mut self.effects {
            trace.push(
                Json::object()
                    .set("kind", Json::str("FEE"))
                    .set("id", Json::str(id.as_str()))
                    .set("delivery", Json::str(execution.hex()))
                    .set("charge", cash(effect.charge))
                    .set("released", cash(released)),
            );
        }
        self.reported.seen.insert(id, digest);
        Ok(Some(effect.charge))
    }
}
