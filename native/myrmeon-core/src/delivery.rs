//! Bounded synthetic cash obligations. A single DomainLedger owns actual assets.
//! A trade commits a covered delivery. The receipt of one leg cannot outrun
//! the debit of the other. No spot fallback, product Journal or order endpoint.
mod contract;
mod history;
mod matching;
#[cfg(feature = "local-covered-journal")]
pub use matching::journal;
pub use matching::{
    catalog_program, match_session, settle_catalog_program, ProgramPeer, ProgramStream, ProgramWorker,
    WorkerStream,
};

use crate::fee_rules::{FeeOrder, Role};
use crate::ids::{AssetId, Side};
use crate::ledger::{DomainLedger, FillSettlement};
use crate::{Cash, Digest, EconError, InstrumentId, Json, Result, StrategyId};
use contract::{Contract, Execution, Model};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub id: Digest,
    pub strategy: StrategyId,
    pub traded_ns: i64,
    pub value_ns: i64,
    pub pay: AssetId,
    pub payable: Cash,
    pub receive: AssetId,
    pub receivable: Cash,
    pub quote_fee: Cash,
    pub principal: Cash,
    model: Model,
    side: Side,
}

impl Delivery {
    // The owner stages both postings and the FIFO update together.
    fn post(&self, ledger: &mut DomainLedger) -> Result<Option<FillSettlement>> {
        match (self.model, self.side) {
            (Model::Security, Side::Buy) => {
                ledger.settle_buy_net(
                    &self.strategy,
                    &self.receive,
                    &self.pay,
                    self.receivable,
                    self.receivable,
                    self.principal,
                    self.quote_fee,
                    self.payable,
                    self.traded_ns,
                    Some(self.id),
                )?;
            }
            (Model::Security, Side::Sell) => {
                let effects = ledger.settle_sell_net(
                    &self.strategy,
                    &self.pay,
                    &self.receive,
                    self.payable,
                    self.payable,
                    self.principal,
                    self.quote_fee,
                    self.payable,
                    self.traded_ns,
                    Some(self.id),
                )?;
                effects
                    .realized_pnl
                    .checked_sub(effects.realized_entry_fee)?;
                return Ok(Some(effects));
            }
            (Model::Currency, _) => {
                // Cash currencies are never tracked as security lots.
                let book = ledger.strategy_mut(&self.strategy)?;
                book.assets.consume_reserved(&self.pay, self.payable)?;
                book.assets.credit_free(&self.receive, self.receivable)?;
                book.fees_paid = book.fees_paid.checked_add(self.quote_fee)?;
            }
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exposure {
    pub free: Cash,
    pub reserved: Cash,
    pub receivable: Cash,
    pub payable: Cash,
    /// Fee-inclusive amount for valuation, never an admission balance.
    pub economic: Cash,
}

type Holds<'a> = BTreeMap<(&'a StrategyId, &'a AssetId), Cash>;

// A simulated multi-price IOC binds one fee accumulator at admission.
// Direct trades and legacy single-price sessions keep their original binding.
enum Pricing<'a> {
    Single(Option<i64>),
    Admitted(&'a mut FeeOrder),
    Reported(&'a mut FeeOrder, &'a mut Cash),
}

pub struct DeliveryBook {
    contract: Contract,
    ledger: DomainLedger,
    clock: i64,
    // Value time, then original admission order for simultaneous deliveries.
    pending: BTreeMap<(i64, usize), Delivery>,
    sales: BTreeMap<Digest, FillSettlement>,
    seen: BTreeMap<Digest, Digest>,
    // Executed quote principal across all strategies of this wallet. This
    // cache is rebuilt from original trades, never from an input balance.
    turnover: BTreeMap<InstrumentId, Cash>,
    facts: Vec<Json>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted(Delivery),
    Duplicate,
}

impl DeliveryBook {
    /// The original contract includes the funded pool, calendar and fees.
    /// Inputs to this helper are private, local and already authenticated.
    pub fn open(input: &Json, pin: Digest) -> Result<Self> {
        let (contract, ledger) = Contract::read(input, pin)?;
        let turnover = contract
            .listings
            .iter()
            .filter(|(_, terms)| terms.tiered)
            .map(|(listing, _)| (listing.clone(), Cash::ZERO))
            .collect();
        Ok(Self {
            contract,
            ledger,
            clock: 0,
            pending: BTreeMap::new(),
            sales: BTreeMap::new(),
            seen: BTreeMap::new(),
            turnover,
            facts: Vec::new(),
        })
    }

    fn prior_volume(&self, listing: &InstrumentId) -> Result<Option<Cash>> {
        let tiered = self.contract.listings.get(listing).map(|terms| terms.tiered);
        let history = self.turnover.get(listing).copied();
        if tiered != Some(history.is_some()) {
            return Err(EconError::Conflict {
                what: "missing or unexpected listing turnover",
            });
        }
        Ok(history)
    }

    fn fee_tier(volume: Cash, fees: &FeeOrder) -> Json {
        Json::object()
            .set("basis", Json::str(contract::TIER_BASIS))
            .set("volume", Json::str(volume.to_canonical()))
            .set("threshold", Json::str(fees.tier_threshold().to_canonical()))
    }

    pub fn ledger(&self) -> &DomainLedger {
        &self.ledger
    }
    /// A posted security sale includes the share of previously paid entry
    /// fees. Subtract that component from realized_pnl for the net result.
    pub fn sale(&self, id: Digest) -> Option<FillSettlement> {
        self.sales.get(&id).copied()
    }
    pub fn as_of_ns(&self) -> i64 {
        self.clock
    }
    pub fn pending(&self) -> impl Iterator<Item = &Delivery> {
        self.pending.values()
    }

    pub fn exposure(&self, strategy: &StrategyId, asset: &AssetId) -> Result<Exposure> {
        self.exposure_with_holds(strategy, asset, Cash::ZERO)
    }

    fn exposure_with_holds(
        &self,
        strategy: &StrategyId,
        asset: &AssetId,
        queued: Cash,
    ) -> Result<Exposure> {
        let b = self
            .ledger
            .strategy(strategy)
            .ok_or(EconError::NotFound {
                what: "delivery strategy",
            })?
            .assets
            .balance(asset);
        let mut receivable = Cash::ZERO;
        let mut payable = Cash::ZERO;
        for p in self.pending().filter(|p| &p.strategy == strategy) {
            if &p.receive == asset {
                receivable = receivable.checked_add(p.receivable)?;
            }
            if &p.pay == asset {
                payable = payable.checked_add(p.payable)?;
            }
        }
        // Balance::total already subtracts a confirmed debit shortfall.
        // Only reported IOC sessions can install one. Direct trades and
        // the older session models cannot create a debt.
        if b.reserved != payable.checked_add(queued)? {
            return Err(EconError::Conflict {
                what: "uncovered delivery or foreign reservation",
            });
        }
        let economic = b.total()?.checked_sub(payable)?.checked_add(receivable)?;
        Ok(Exposure {
            free: b.free,
            reserved: b.reserved,
            payable,
            receivable,
            economic,
        })
    }

    fn check_frontier(&self, ns: i64) -> Result<()> {
        if ns < self.clock || self.facts.len() >= 4096 {
            return Err(EconError::Unsupported(
                "delivery frontier or evidence limit",
            ));
        }
        self.contract.check_clock(ns)?;
        Ok(())
    }

    // Keep one final cut for discharge. An entire incoming match must
    // fit before its first delivery, including at the last allowed input.
    fn check_capacity(&self, executions: usize) -> Result<()> {
        if executions > 4095_usize.saturating_sub(self.facts.len()) {
            return Err(EconError::Unsupported("delivery evidence capacity"));
        }
        Ok(())
    }

    /// A single immediate taker execution per direct order. Reject any
    /// missed value boundary until it is explicitly clocked and discharged.
    pub fn execute(&mut self, fact: &Json) -> Result<Outcome> {
        self.execute_at(fact, Pricing::Single(None))
    }

    // Only the closed simulator can supply an earlier fee admission time.
    // Its reconstruction uses the pinned IOC, never a caller-added trade field.
    fn execute_at(&mut self, fact: &Json, pricing: Pricing<'_>) -> Result<Outcome> {
        let ex = Execution::read(fact, &self.contract)?;
        let id = ex.id;
        let digest = Digest::of_json(fact);
        if let Some(previous) = self.seen.get(&id) {
            return if *previous == digest {
                Ok(Outcome::Duplicate)
            } else {
                Err(EconError::DuplicateConflict { key: id.hex() })
            };
        }
        let t = ex.time;
        self.check_frontier(t)?;
        self.check_capacity(1)?;
        if self
            .pending
            .first_key_value()
            .is_some_and(|((ns, _), _)| *ns <= t)
        {
            return Err(EconError::Conflict {
                what: "advance delivery clock first",
            });
        }
        let terms = ex.terms;
        let due = terms.calendar.delivery_ns(t, terms.days)?;
        self.contract.check_clock(due)?;
        let qty = Cash::from_raw(i128::from(ex.qty.raw()));
        let principal = match ex.side {
            Side::Buy => ex.price.mul_qty_ceil(ex.qty)?,
            Side::Sell => ex.price.mul_qty_floor(ex.qty)?,
        };
        let volume = self.prior_volume(&ex.listing)?;
        let next_volume = volume.map(|v| v.checked_add(principal)).transpose()?;
        let quote = &self.contract.quote;
        let key =
            |kind: &str| Digest::of_json(&Json::array(vec![Json::str(kind), Json::str(id.hex())]));
        // Only a private, unpublished session can lend a fee order here.
        // Its prior hold covers the full IOC. Replace it with each delivery's
        // exact payable, without reserving the order minimum on every leg.
        let mut single;
        let (fees, bound, estimate) = match pricing {
            Pricing::Single(admission) => {
                // A delayed tiered IOC must bring its original admission.
                if admission.is_some() && terms.tiered {
                    return Err(EconError::Conflict { what: "missing admitted fee tier" });
                }
                single = terms.fees.bind(
                    key("order"),
                    admission.unwrap_or(t),
                    volume.unwrap_or(Cash::ZERO),
                    ex.qty,
                    principal,
                    1,
                )?;
                let bound = single.reserve();
                (&mut single, Some(bound), None)
            }
            Pricing::Admitted(fees) => (fees, None, None),
            Pricing::Reported(fees, estimate) => (fees, None, Some(estimate)),
        };
        if fees.asset() != quote {
            return Err(EconError::Unsupported("delivery fee currency"));
        }
        let fill = fees.fill(id, Role::Taker, ex.qty, principal)?;
        if fill.duplicate {
            return Err(EconError::Conflict {
                what: "reused execution fee",
            });
        }
        let fee = if let Some(estimate) = estimate {
            // The delivery exchanges principal only. Its owner covers the
            // estimate separately and posts actual reports at visibility.
            *estimate = fill.expected;
            Cash::ZERO
        } else {
            let confirmed = fees.report(key("fee"), id, quote, fill.expected)?;
            if confirmed.duplicate {
                return Err(EconError::Conflict {
                    what: "reused execution fee",
                });
            }
            confirmed.charge
        };
        if bound.is_some() {
            let _ = fees.close(key("close"))?;
            if !fees.held().is_zero() {
                return Err(EconError::Unsupported("unreleased trade fee"));
            }
        }
        let (pay, receive, hold) = match ex.side {
            Side::Buy => (
                quote,
                &terms.market.base,
                principal.checked_add(bound.unwrap_or(fee))?,
            ),
            Side::Sell => (&terms.market.base, quote, qty),
        };
        let mut next = self.ledger.clone();
        let book = next.strategy_mut(&ex.strategy)?;
        book.assets.reserve(pay, hold)?;
        let (payable, receivable) = match ex.side {
            Side::Buy => (principal.checked_add(fee)?, qty),
            Side::Sell => (qty, principal.checked_sub(fee)?),
        };
        if !receivable.is_positive() || payable > hold {
            return Err(EconError::Unsupported("uncovered trade terms"));
        }
        if hold > payable {
            book.assets.release(pay, hold.checked_sub(payable)?)?;
        }
        let delivery = Delivery {
            id,
            strategy: ex.strategy,
            traded_ns: t,
            value_ns: due,
            pay: pay.clone(),
            payable,
            receive: receive.clone(),
            receivable,
            quote_fee: fee,
            principal,
            model: terms.market.model,
            side: ex.side,
        };
        // This asset is the only one that can grow. All posted balances
        // are nonnegative. Bound the entire wallet including undelivered
        // credits without netting a future debit against them.
        let mut upper_bound = self.ledger.total(receive)?.checked_add(receivable)?;
        for p in self.pending().filter(|p| &p.receive == receive) {
            upper_bound = upper_bound.checked_add(p.receivable)?;
        }
        // Prove dischargeability before committing a hold. Speculative posts
        // never become buying power. This bounded owner prioritizes exactness.
        if t == due {
            delivery.post(&mut next)?;
        }
        next.check_invariants()?;
        if !self.pending.is_empty() || t != due {
            let mut forecast = next.clone();
            let mut inserted = t == due;
            for p in self.pending() {
                if !inserted && due < p.value_ns {
                    delivery.post(&mut forecast)?;
                    inserted = true;
                }
                p.post(&mut forecast)?;
            }
            if !inserted {
                delivery.post(&mut forecast)?;
            }
            forecast.check_invariants()?;
        }
        if t != due {
            self.pending
                .insert((due, self.facts.len()), delivery.clone());
        }
        self.ledger = next;
        self.clock = t;
        self.seen.insert(id, digest);
        // Count exactly once at execution. A later delivery or fee report
        // cannot contribute more turnover, even after a partial cancellation.
        if let Some(value) = next_volume {
            self.turnover.insert(ex.listing, value);
        }
        let mut record = Json::object().set("trade", fact.clone());
        if let (Some(volume), Some(_)) = (volume, bound) {
            record = record.set("fee_tier", Self::fee_tier(volume, fees));
        }
        self.facts.push(record);
        Ok(Outcome::Accepted(delivery))
    }

    /// Advance through a caller-supplied historical cut. A repeated cut is a
    /// no-op. No timed task, authority or mutable calendar is consulted.
    pub fn advance(&mut self, ns: i64) -> Result<Vec<Digest>> {
        self.advance_with(ns, |_, _| Ok(()))
    }

    // An unpublished reported session can retain the closed intervals
    // of each FIFO lot before a sale removes its last remaining units.
    fn advance_with(
        &mut self,
        ns: i64,
        mut observe: impl FnMut(&Delivery, &DomainLedger) -> Result<()>,
    ) -> Result<Vec<Digest>> {
        if ns == self.clock && !self.facts.is_empty() {
            return Ok(Vec::new());
        }
        self.check_frontier(ns)?;
        if self.facts.len() == 4095
            && self
                .pending
                .last_key_value()
                .is_some_and(|((due, _), _)| *due > ns)
        {
            return Err(EconError::Unsupported(
                "final cut must cover all deliveries",
            ));
        }
        let mut next = self.ledger.clone();
        let mut applied = Vec::new();
        for (&k, d) in self.pending.range(..=(ns, usize::MAX)) {
            observe(d, &next)?;
            let sale = d.post(&mut next)?;
            applied.push((k, d.id, sale));
        }
        next.check_invariants()?;
        self.ledger = next;
        self.clock = ns;
        for (key, id, sale) in &applied {
            if let Some(effect) = sale {
                self.sales.insert(*id, *effect);
            }
            self.pending.remove(key);
        }
        self.facts
            .push(Json::object().set("through_ns", Json::int(ns)));
        Ok(applied.into_iter().map(|(_, id, _)| id).collect())
    }

    /// All opening capital is assigned. Emit disjoint books with incoming
    /// assets even before their first delivery creates a ledger entry.
    pub fn value(
        &self,
        currency: &AssetId,
        quotes: &[crate::valuation::Quote],
    ) -> Result<crate::valuation::Report> {
        if self.facts.is_empty() {
            return Err(EconError::Unsupported("missing valuation cut"));
        }
        self.project(currency, self.clock, quotes, &Holds::new(), false)
    }

    fn project(
        &self,
        currency: &AssetId,
        cut: i64,
        quotes: &[crate::valuation::Quote],
        queued: &Holds<'_>,
        include_flat_books: bool,
    ) -> Result<crate::valuation::Report> {
        let mut books = Vec::new();
        for (owner, book) in self.ledger.strategies() {
            let mut assets: std::collections::BTreeSet<_> =
                book.assets.assets().map(|(a, _)| a).collect();
            for d in self.pending().filter(|d| &d.strategy == owner) {
                assets.insert(&d.receive);
            }
            let mut exposures = Vec::new();
            for asset in assets {
                let held = queued.get(&(owner, asset)).copied().unwrap_or_default();
                let economic = self.exposure_with_holds(owner, asset, held)?.economic;
                if !economic.is_zero() {
                    exposures.push((asset.clone(), economic));
                }
            }
            // A confirmed charge may exactly exhaust a funded strategy.
            // Zero is an observation, including while a debt and a pending
            // receivable offset one another. Preserve both in their ledgers.
            if include_flat_books && exposures.is_empty() {
                exposures.push((currency.clone(), Cash::ZERO));
            }
            books.push(crate::valuation::Book {
                venue: self.contract.venue.clone(),
                account: self.contract.wallet.clone(),
                strategy: owner.clone(),
                as_of_ns: cut,
                exposures,
            });
        }
        crate::valuation::value(currency, cut, &books, quotes)
    }
}
