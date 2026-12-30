//! Deterministic covered IOC streams. The only published value
//! is a verified prefix. No partial mutation escapes a rejected experiment.

mod catalog;
#[cfg(feature = "local-covered-journal")]
pub mod journal;
mod program;
mod reported;
mod stream;
pub use catalog::{catalog_program, settle_catalog_program};
pub use program::peer::{ProgramPeer, ProgramWorker};
pub use stream::{ProgramStream, WorkerStream};

use super::{DeliveryBook, Outcome, Pricing};
use crate::event::ExactCutRef;
use crate::fee_rules::FeeOrder;
use crate::ids::{AssetId, Side};
use crate::local_series::{continuous, DepthBinding};
use crate::simulation::{FeeSchedule, SimulatedBook};
use crate::{Cash, Digest, EconError, InstrumentId, Json, Price, Qty, Result, ScopeId, StrategyId};
use std::collections::{BTreeMap, BTreeSet};

fn bad(why: &'static str) -> EconError {
    EconError::InvalidInput(why.into())
}
fn field<'a>(v: &'a Json, name: &'static str) -> Result<&'a Json> {
    v.get(name).ok_or(bad(name))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Model {
    Top,
    Levels,
    Adverse(u32),
    Reported,
}

impl Model {
    fn parse(input: &Json) -> Result<Self> {
        match input.as_str() {
            Some("top-ioc/1") => Ok(Self::Top),
            Some("levels-ioc/1") => Ok(Self::Levels),
            Some("reported-ioc/1") => Ok(Self::Reported),
            None if input.str_field("schema")? == "levels-ioc/2" => {
                input.config_fields("levels-ioc/2", &["schema", "slippage_ticks"])?;
                Ok(Self::Adverse(input.uint_field("slippage_ticks")?))
            }
            _ => Err(EconError::Unsupported("local simulation contract")),
        }
    }

    fn depth(self) -> usize {
        match self {
            Self::Top => 1,
            Self::Levels | Self::Adverse(_) | Self::Reported => 8,
        }
    }
}

struct Pool {
    binding: DepthBinding,
    last: Option<ExactCutRef>,
    displayed_bid: Option<Price>,
    used: BTreeSet<String>,
    liquidity: SimulatedBook,
}

enum Status {
    Queued,
    Insufficient,
    Frozen,
    Ineligible,
    Cancelled,
    Zero,
    Partial,
    Filled,
}
impl Status {
    fn name(&self) -> &'static str {
        match self {
            Self::Queued => "QUEUED",
            Self::Insufficient => "INSUFFICIENT",
            Self::Frozen => "FROZEN",
            Self::Ineligible => "INELIGIBLE",
            Self::Cancelled => "CANCELLED",
            Self::Zero => "ZERO",
            Self::Partial => "PARTIAL",
            Self::Filled => "FILLED",
        }
    }
}

struct Order {
    strategy: StrategyId,
    listing: InstrumentId,
    side: Side,
    qty: Qty,
    limit: Price,
    submitted: i64,
    arrival: i64,
    pay: AssetId,
    reserved: Cash,
    intent: Digest,
    cancellation: Option<Digest>,
    status: Status,
    filled: Qty,
    model: Model,
    executions: Vec<Digest>,
    fees: Option<FeeOrder>,
    fee_tier: Option<Json>,
}

impl Order {
    // Keep the displayed level for depletion. A worse settlement price must
    // cross the original limit and still buy or sell a nonzero quote amount.
    fn execution_price(&self, shown: Price, tick: Price, qty: Qty) -> Result<Option<Price>> {
        let Model::Adverse(ticks) = self.model else {
            return Ok(Some(shown));
        };
        let shift = i128::from(ticks) * i128::from(tick.raw());
        let raw = i128::from(shown.raw());
        let shifted = match self.side {
            Side::Buy => raw + shift,
            Side::Sell => raw - shift,
        };
        // Anything outside the positive price range must already violate
        // the limit. Check before narrowing to the fixed representation.
        let limit = i128::from(self.limit.raw());
        if match self.side {
            Side::Buy => shifted > limit,
            Side::Sell => shifted < limit,
        } {
            return Ok(None);
        }
        let price = Price::from_raw(shifted as i64);
        Ok((!price.mul_qty_floor(qty)?.is_zero()).then_some(price))
    }

    fn report(&self, id: &ScopeId) -> Json {
        let single = match self.executions.as_slice() {
            [id] => Json::str(id.hex()),
            _ => Json::Null,
        };
        let row = Json::object()
            .set("id", Json::str(id.as_str()))
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("listing", Json::str(self.listing.as_str()))
            .set("status", Json::str(self.status.name()))
            .set("filled", Json::str(self.filled.to_canonical()))
            .set("asset", Json::str(self.pay.as_str()))
            .set("reserved", Json::str(self.reserved.to_canonical()))
            .set("submitted_ns", Json::int(self.submitted))
            .set("arrival_ns", Json::int(self.arrival))
            .set("intent", Json::str(self.intent.hex()))
            .set("execution", single);
        let row = match &self.fee_tier {
            Some(tier) => row.set("fee_tier", tier.clone()),
            None => row,
        };
        if self.model == Model::Top {
            return row;
        }
        let ids = self.executions.iter().map(|d| Json::str(d.hex())).collect();
        row.set("executions", Json::array(ids)).set(
            "fee_order",
            self.fees.as_ref().map_or(Json::Null, FeeOrder::snapshot),
        )
    }

    fn close_fees(&mut self) -> Result<()> {
        if let Some(fees) = &mut self.fees {
            let close = Digest::of_json(&Json::array(vec![
                Json::str("levels-ioc/1-close"),
                Json::str(self.intent.hex()),
            ]));
            let effect = fees.close(close)?;
            let valid = if self.model == Model::Reported {
                fees.held() == fees.expected() && fees.charged().is_zero()
            } else {
                fees.held().is_zero() && fees.expected() == fees.charged()
            };
            if effect.duplicate || !valid || fees.filled() != self.filled {
                return Err(bad("unconfirmed simulated fee"));
            }
        }
        Ok(())
    }

    fn release(&mut self, account: &mut DeliveryBook) -> Result<()> {
        account
            .ledger
            .strategy_mut(&self.strategy)?
            .assets
            .release(&self.pay, self.reserved)?;
        self.reserved = Cash::ZERO;
        Ok(())
    }
}

struct Session {
    model: Model,
    programs: Option<program::Programs>,
    account: DeliveryBook,
    pools: BTreeMap<InstrumentId, Pool>,
    orders: BTreeMap<ScopeId, Order>,
    arrivals: BTreeMap<(i64, usize), ScopeId>,
    now: i64,
    prefix: Digest,
    fills: Vec<Json>,
    reported: reported::Reports,
    #[cfg(feature = "local-covered-journal")]
    effects: Option<Vec<Json>>,
}

impl Session {
    fn open(input: &Json) -> Result<Self> {
        let programmed = match input.str_field("schema")? {
            "local-covered-session/1" => false,
            "local-covered-program/1" | "local-covered-program/2" | "local-covered-program/3" => {
                true
            }
            _ => return Err(EconError::Unsupported("local simulation contract")),
        };
        if programmed {
            input.config_fields(
                "covered program",
                &["schema", "account", "source", "model", "events", "bindings"],
            )?;
        } else {
            input.config_fields(
                "covered session",
                &["schema", "account", "source", "model", "events"],
            )?;
        }
        let source = field(input, "source")?;
        source.config_fields("execution source", &["alias", "scope", "generation"])?;
        let generation = source.int_field("generation")?;
        let model = Model::parse(field(input, "model")?)?;
        // Delayed native fees have a separate program and Worker contract.
        // Never reinterpret the amounts of a previously accepted program.
        let delayed = input.str_field("schema")? == "local-covered-program/3";
        if programmed && delayed != (model == Model::Reported)
            || source.str_field("scope")? != "local:simulation"
            || generation < 1
        {
            return Err(EconError::Unsupported("local simulation contract"));
        }
        let config = field(input, "account")?;
        let account = DeliveryBook::open(config, Digest::of_json(config))?;
        let scope = ScopeId::new(source.str_field("alias")?)?;
        let mut identity = vec![
            field(input, "schema")?.clone(),
            field(input, "model")?.clone(),
            source.clone(),
            Json::str(account.contract.pin.hex()),
        ];
        let programs = if programmed {
            identity.push(field(input, "bindings")?.clone());
            Some(program::Programs::read(input, &account)?)
        } else {
            None
        };
        let prefix = Digest::of_json(&Json::array(identity));
        let mut pools = BTreeMap::new();
        for term in config.config_array("listings")?.ok_or(bad("listings"))? {
            let listing = InstrumentId::new(term.str_field("listing")?)?;
            let binding = DepthBinding {
                scope: scope.clone(),
                listing: listing.clone(),
                venue: account.contract.venue.clone(),
                generation,
                age: account.contract.max_age,
                revision: Digest::of_json(term),
                schedule: prefix,
            };
            pools.insert(
                listing,
                Pool {
                    binding,
                    last: None,
                    displayed_bid: None,
                    used: BTreeSet::new(),
                    liquidity: SimulatedBook::default(),
                },
            );
        }
        let mut reported = reported::Reports::default();
        if model == Model::Reported {
            reported.bind(&account)?;
        }
        Ok(Self {
            model,
            programs,
            account,
            pools,
            orders: BTreeMap::new(),
            arrivals: BTreeMap::new(),
            now: 0,
            prefix,
            fills: Vec::new(),
            reported,
            #[cfg(feature = "local-covered-journal")]
            effects: None,
        })
    }

    fn book(&mut self, event: &Json) -> Result<crate::event::MarketCut> {
        let listing = InstrumentId::new(event.str_field("listing")?)?;
        let pool = self
            .pools
            .get_mut(&listing)
            .ok_or(bad("unregistered execution book"))?;
        let mut row = event.clone();
        if let Json::Object(v) = &mut row {
            v.remove("type");
        }
        let terms = &self.account.contract.listings[&listing];
        let cut = pool
            .binding
            .cut(&terms.market, &terms.calendar, &row, self.now)?;
        if cut.bids.is_empty()
            || cut.asks.is_empty()
            || cut.bids.len() > self.model.depth()
            || cut.asks.len() > self.model.depth()
            || (self.programs.as_ref().is_some_and(|p| p.warming_enabled())
                && pool.last.is_none()
                && cut.cut_ref.apply_sequence != 1)
            || !continuous(pool.last.as_ref(), &cut.cut_ref)
            || !pool.used.insert(cut.cut_ref.source_identity.clone())
        {
            return Err(bad("invalid depth or discontinuous execution book"));
        }
        // The first eligible snapshot after a closure or halt establishes
        // a new execution session. Merely aging or replaying a book does not.
        let session = terms.calendar.at(self.now)?;
        if pool.last.as_ref().is_some_and(|old| {
            session.book_state(old.occurred_at_ns) == crate::trading_calendar::BookState::BeforeOpen
        }) {
            pool.liquidity = SimulatedBook::default();
        }
        pool.liquidity.observe(&cut.bids, &cut.asks)?;
        pool.displayed_bid = Some(cut.bids[0].price);
        pool.last = Some(cut.cut_ref.clone());
        Ok(cut)
    }

    fn eligible(&self, listing: &InstrumentId, submitted: i64) -> Result<bool> {
        let c = &self.account.contract;
        let session = c.listings[listing].calendar.at(self.now)?;
        let Some(last) = self.pools[listing].last.as_ref() else {
            return Ok(false);
        };
        let depth = last.occurred_at_ns.ok_or(bad("missing book time"))?;
        Ok(session.require_depth(submitted).is_ok()
            && session.require_depth(depth).is_ok()
            && c.listings[listing]
                .market
                .check_time(depth, last.available_at_ns, self.now, c.max_age)
                .is_ok())
    }

    fn submit(&mut self, event: &Json, index: usize) -> Result<()> {
        event.config_fields(
            "synthetic ioc",
            &[
                "type", "id", "strategy", "listing", "side", "limit", "qty", "delay_ns", "at_ns",
            ],
        )?;
        let id = ScopeId::new(event.str_field("id")?)?;
        let intent = Digest::of_json(event);
        if let Some(old) = self.orders.get(&id) {
            return if old.intent == intent {
                Ok(())
            } else {
                Err(EconError::DuplicateConflict {
                    key: id.into_string(),
                })
            };
        }
        let delay = event.int_field("delay_ns")?;
        if delay < 0 {
            return Err(bad("negative delay"));
        }
        let arrival = self
            .now
            .checked_add(delay)
            .ok_or(EconError::Overflow("arrival"))?;
        let strategy = StrategyId::new(event.str_field("strategy")?)?;
        let listing = InstrumentId::new(event.str_field("listing")?)?;
        let side = Side::parse(event.str_field("side")?)?;
        let qty = Qty::parse(event.str_field("qty")?)?;
        let limit = Price::parse(event.str_field("limit")?)?;
        let c = &self.account.contract;
        let terms = c
            .listings
            .get(&listing)
            .ok_or(bad("unknown order listing"))?;
        terms.market.check_level(limit, qty)?;
        if limit.to_canonical() != event.str_field("limit")?
            || qty.to_canonical() != event.str_field("qty")?
        {
            return Err(bad("noncanonical order terms"));
        }
        let eligible = self.eligible(&listing, self.now)?;
        let pay = if side == Side::Buy {
            c.quote.clone()
        } else {
            terms.market.base.clone()
        };
        let frozen = self.reported.frozen(&self.account.ledger);
        let volume = self.account.prior_volume(&listing)?;
        let assets = &mut self.account.ledger.strategy_mut(&strategy)?.assets;
        let mut fee_tier = None;
        let mut reserved = Cash::ZERO;
        let mut admitted = None;
        let status = if frozen {
            Status::Frozen
        } else if !eligible {
            Status::Ineligible
        } else {
            // A buy may round up once per execution. On a sale the limit
            // is a floor. Its fees come out of actual quote proceeds, so
            // bind a ceiling using the largest representable execution price.
            let (n, exact) = terms
                .market
                .execution_bounds(qty, self.model.depth() as u32);
            let cap = match (self.model, side) {
                // Single-tier top orders keep their legacy fill-time binding.
                // A tiered sale must cover price improvement without rebinding.
                (Model::Top, Side::Sell) if volume.is_some() => {
                    Price::from_raw(i64::MAX).mul_qty_floor(qty)?
                }
                (Model::Top, _) => limit.mul_qty_ceil(qty)?,
                (Model::Levels | Model::Adverse(_) | Model::Reported, Side::Buy) => limit
                    .mul_qty_ceil(qty)?
                    .checked_add(Cash::from_raw(if exact { 0 } else { i128::from(n - 1) }))?,
                (Model::Levels | Model::Adverse(_) | Model::Reported, Side::Sell) => {
                    Price::from_raw(i64::MAX).mul_qty_floor(qty)?
                }
            };
            let fees = terms.fees.bind(
                intent,
                self.now,
                volume.unwrap_or(Cash::ZERO),
                qty,
                cap,
                n,
            )?;
            fee_tier = volume.map(|v| DeliveryBook::fee_tier(v, &fees));
            let needed = if side == Side::Buy {
                cap.checked_add(fees.reserve())?
            } else {
                Cash::from(qty)
            };
            if assets.balance(&pay).free < needed {
                Status::Insufficient
            } else {
                assets.reserve(&pay, needed)?;
                reserved = needed;
                if self.model != Model::Top || volume.is_some() {
                    admitted = Some(fees);
                }
                self.arrivals.insert((arrival, index), id.clone());
                Status::Queued
            }
        };
        self.orders.insert(
            id,
            Order {
                strategy,
                listing,
                side,
                qty,
                limit,
                submitted: self.now,
                arrival,
                pay,
                reserved,
                intent,
                cancellation: None,
                status,
                filled: Qty::ZERO,
                model: self.model,
                executions: Vec::new(),
                fees: admitted,
                fee_tier,
            },
        );
        Ok(())
    }

    fn cancel(&mut self, event: &Json) -> Result<()> {
        event.config_fields("cancel", &["type", "id", "strategy", "at_ns"])?;
        let id = ScopeId::new(event.str_field("id")?)?;
        let o = self.orders.get_mut(&id).ok_or(bad("unknown cancel id"))?;
        if event.str_field("strategy")? != o.strategy.as_str() {
            return Err(bad("wrong cancel owner"));
        }
        let digest = Digest::of_json(event);
        if o.cancellation == Some(digest) {
            return Ok(());
        }
        if !matches!(o.status, Status::Queued) {
            return Err(bad("order no longer queued"));
        }
        o.release(&mut self.account)?;
        o.close_fees()?;
        o.cancellation = Some(digest);
        o.status = Status::Cancelled;
        Ok(())
    }

    fn arrive(&mut self, id: &ScopeId) -> Result<()> {
        let o = &self.orders[id];
        if matches!(o.status, Status::Cancelled) {
            return Ok(());
        }
        let eligible = self.eligible(&o.listing, o.submitted)?;
        let o = self
            .orders
            .get_mut(id)
            .ok_or(bad("arrival without order"))?;
        if !matches!(o.status, Status::Queued) {
            return Err(bad("arrival without reservation"));
        }
        // Reprice the existing hold and actual delivery inside the same
        // unpublished transition. No other command can spend the release.
        let held = o.reserved;
        let frozen = self.reported.frozen(&self.account.ledger);
        o.release(&mut self.account)?;
        if frozen {
            o.status = Status::Frozen;
            return o.close_fees();
        }
        if !eligible {
            o.status = Status::Ineligible;
            return o.close_fees();
        }
        let pool = self
            .pools
            .get_mut(&o.listing)
            .ok_or(bad("arrival without book"))?;
        // The shared matcher excludes notional below one quote atom even
        // on a buy. A reservation ceiling cannot create executable value.
        // Reuse public depth matching only. All money, rounding, fee and
        // value-date effects belong to the selected delivery rules.
        let quote =
            pool.liquidity
                .quote_funded(o.side, o.limit, o.qty, None, &FeeSchedule::default())?;
        if quote.fills.len() > self.model.depth() {
            return Err(bad("execution exceeds admitted depth"));
        }
        let tick = self.account.contract.listings[&o.listing].market.tick;
        let mut executions = Vec::with_capacity(quote.fills.len());
        for fill in quote.fills {
            let Some(price) = o.execution_price(fill.price, tick, fill.qty)? else {
                break;
            };
            executions.push((fill.price, price, fill.qty));
        }
        if executions.is_empty() {
            o.status = Status::Zero;
            return o.close_fees();
        }
        self.account.check_capacity(executions.len())?;
        let cut = pool.last.as_ref().ok_or(bad("no execution cut"))?;
        let mut spent = Cash::ZERO;
        for (index, (displayed, price, qty)) in executions.into_iter().enumerate() {
            // Native trade identity is scoped by the contract's listing and
            // wallet. Use only the immutable order ID and ordinal within it.
            let adverse = matches!(o.model, Model::Adverse(_));
            let trade = if adverse || (o.model == Model::Reported && self.programs.is_some()) {
                // The same ordinal can recur under a different source generation,
                // rule, calendar, funding contract or strategy definition.
                Digest::of_json(&Json::array(vec![
                    Json::str(if adverse {
                        "levels-ioc/2"
                    } else {
                        "reported-program-fill/1"
                    }),
                    Json::str(pool.binding.schedule.hex()),
                    Json::str(id.as_str()),
                    Json::int(index as i64),
                    Json::str(o.intent.hex()),
                    Json::str(price.to_canonical()),
                    Json::str(qty.to_canonical()),
                    Json::int(self.now),
                ]))
                .hex()
            } else if o.model != Model::Top {
                Digest::of_json(&Json::array(vec![
                    Json::str(if o.model == Model::Reported {
                        "reported-ioc/1"
                    } else {
                        "levels-ioc/1"
                    }),
                    Json::str(id.as_str()),
                    Json::int(index as i64),
                ]))
                .hex()
            } else {
                id.as_str().to_owned()
            };
            let fact = Json::object()
                .set("venue", Json::str(self.account.contract.venue.as_str()))
                .set("wallet", Json::str(self.account.contract.wallet.as_str()))
                .set("listing", Json::str(o.listing.as_str()))
                .set("strategy", Json::str(o.strategy.as_str()))
                .set("trade", Json::str(trade))
                .set("side", Json::str(o.side.as_str()))
                .set("qty", Json::str(qty.to_canonical()))
                .set("price", Json::str(price.to_canonical()))
                .set(
                    "depth_ns",
                    Json::int(cut.occurred_at_ns.ok_or(bad("missing execution time"))?),
                )
                .set("visible_ns", Json::int(cut.available_at_ns))
                .set("traded_ns", Json::int(self.now));
            let mut estimate = Cash::ZERO;
            let pricing = match (self.model, o.fees.as_mut()) {
                (Model::Top, None) => Pricing::Single(Some(o.submitted)),
                (Model::Top | Model::Levels | Model::Adverse(_), Some(fees)) => {
                    Pricing::Admitted(fees)
                }
                (Model::Reported, Some(fees)) => Pricing::Reported(fees, &mut estimate),
                _ => return Err(bad("incorrect IOC fee binding")),
            };
            let Outcome::Accepted(delivery) = self.account.execute_at(&fact, pricing)? else {
                return Err(bad("execution identity reused"));
            };
            spent = spent.checked_add(delivery.payable)?;
            if delivery.pay != o.pay || spent > held {
                return Err(bad("arrival exceeds hold"));
            }
            pool.liquidity.consume_fill(o.side, displayed, qty)?;
            #[cfg(feature = "local-covered-journal")]
            if let Some(trace) = &mut self.effects {
                journal::record(trace, &delivery);
            }
            o.executions.push(delivery.id);
            o.filled = o.filled.checked_add(qty)?;
            let fact = if o.model == Model::Reported {
                if o.side == Side::Buy {
                    spent = spent.checked_add(estimate)?;
                    if spent > held {
                        return Err(bad("uncovered fee estimate"));
                    }
                }
                self.reported.execution(&delivery, estimate)?;
                fact.set("expected_fee", Json::str(estimate.to_canonical()))
            } else if let Model::Adverse(ticks) = o.model {
                fact.set("displayed_price", Json::str(displayed.to_canonical()))
                    .set("slippage_ticks", Json::int(i64::from(ticks)))
            } else {
                fact
            };
            let fact = if o.model != Model::Top {
                fact.set("order", Json::str(id.as_str()))
            } else {
                fact
            };
            self.fills.push(
                fact.set("delivery", Json::str(delivery.id.hex()))
                    .set("value_ns", Json::int(delivery.value_ns))
                    .set("fee", Json::str(delivery.quote_fee.to_canonical()))
                    .set("principal", Json::str(delivery.principal.to_canonical()))
                    .set("source_sequence", Json::int(cut.apply_sequence as i64))
                    .set("book", Json::str(cut.digest().hex())),
            );
        }
        o.close_fees()?;
        o.status = if o.filled == o.qty {
            Status::Filled
        } else {
            Status::Partial
        };
        Ok(())
    }

    fn clock(&mut self, ns: i64) -> Result<()> {
        if ns < self.now {
            return Err(bad("reversed simulation time"));
        }
        self.account.contract.check_clock(ns)?;
        if self
            .account
            .pending
            .first_key_value()
            .is_some_and(|((due, _), _)| *due <= ns)
        {
            let _posted = if self.model == Model::Reported {
                let ids = self
                    .account
                    .advance_with(ns, |d, ledger| self.reported.observe(d, ledger))?;
                self.reported.posted(&mut self.account, &ids)?;
                ids
            } else {
                self.account.advance(ns)?
            };
            #[cfg(feature = "local-covered-journal")]
            if let Some(trace) = &mut self.effects {
                trace.extend(_posted.into_iter().map(journal::post));
            }
        }
        self.now = ns;
        Ok(())
    }

    fn flush(&mut self, ns: i64) -> Result<()> {
        while self
            .arrivals
            .first_key_value()
            .is_some_and(|((due, _), _)| *due <= ns)
        {
            let ((time, _), id) = self.arrivals.pop_first().expect("checked queue head");
            self.clock(time)?;
            self.arrive(&id)?;
            if self.model == Model::Reported {
                self.reported.cover(&mut self.account)?;
            }
        }
        self.clock(ns)
    }

    fn apply(&mut self, event: &Json, index: usize) -> Result<()> {
        self.apply_inner(event, index, None)
    }

    fn apply_inner(
        &mut self,
        event: &Json,
        index: usize,
        link: Option<program::peer::Link<'_>>,
    ) -> Result<()> {
        let kind = event.str_field("type")?;
        let ns = event.int_field(if kind == "BOOK" {
            "visible_ns"
        } else {
            "at_ns"
        })?;
        self.flush(ns)?;
        match kind {
            "BOOK" => {
                let cut = self.book(event)?;
                if let Some(mut programs) = self.programs.take() {
                    programs.react(self, Some(&cut), index, link)?;
                    self.programs = Some(programs);
                }
            }
            "FEE" if self.model == Model::Reported => {
                let change = self.fee(event)?;
                if let Some(programs) = self.programs.as_mut() {
                    programs.fee(event, index, change, link)?;
                }
            }
            _ if self.programs.is_some() && kind != "CLOCK" => {
                return Err(bad("program inputs require books or clocks"))
            }
            "IOC" => self.submit(event, index)?,
            "CANCEL" => self.cancel(event)?,
            "CLOCK" => {
                event.config_fields("clock", &["type", "at_ns"])?;
                if link.is_some() {
                    let mut programs = self.programs.take().ok_or(bad("missing clock worker"))?;
                    programs.react(self, None, index, link)?;
                    self.programs = Some(programs);
                }
            }
            _ => return Err(bad("unsupported simulation event")),
        }
        if self.model == Model::Reported && matches!(kind, "CANCEL" | "FEE") {
            self.reported.cover(&mut self.account)?;
        }
        self.flush(ns)?;
        self.prefix = Digest::of_json(&Json::array(vec![
            Json::str(self.prefix.hex()),
            event.clone(),
        ]));
        Ok(())
    }

    fn portfolio(&self, queued: &super::Holds<'_>) -> Result<Json> {
        let contract = &self.account.contract;
        let mut quotes = Vec::new();
        for (listing, pool) in &self.pools {
            if !self.eligible(listing, self.now)? {
                continue;
            }
            let cut = pool.last.as_ref().ok_or(bad("missing current book"))?;
            quotes.push(crate::valuation::Quote {
                base: contract.listings[listing].market.base.clone(),
                quote: contract.quote.clone(),
                rate: pool.displayed_bid.ok_or(bad("missing displayed bid"))?,
                source: cut.digest().hex(),
                observed_ns: cut.occurred_at_ns.ok_or(bad("book time"))?,
                available_ns: cut.available_at_ns,
                max_age_ns: contract.max_age,
            });
        }
        let r = self.account.project(
            &contract.quote,
            self.now,
            &quotes,
            queued,
            self.model == Model::Reported,
        )?;
        let cash = |v: Cash| Json::str(v.to_canonical());
        let total = r.portfolio.total();
        let marks = Json::array(
            r.marks
                .values()
                .map(|m| {
                    let q = &m.quote;
                    Json::object()
                        .set("base", Json::str(q.base.as_str()))
                        .set("rate", Json::str(q.rate.to_canonical()))
                        .set("book", Json::str(&q.source))
                        .set("observed_ns", Json::int(q.observed_ns))
                        .set("visible_ns", Json::int(q.available_ns))
                        .set("max_age_ns", Json::int(q.max_age_ns))
                })
                .collect(),
        );
        let lines = Json::array(
            r.lines
                .iter()
                .map(|l| {
                    Json::object()
                        .set("strategy", Json::str(l.book.2.as_str()))
                        .set("asset", Json::str(l.asset.as_str()))
                        .set("economic", cash(l.economic))
                        .set("value", l.value.map_or(Json::Null, cash))
                })
                .collect(),
        );
        Ok(Json::object()
            .set("basis", Json::str("DISPLAYED_BID"))
            .set("currency", Json::str(contract.quote.as_str()))
            .set("total", total.map_or(Json::Null, cash))
            .set("omitted", Json::int(r.portfolio.omitted as i64))
            .set("lines", lines)
            .set("marks", marks))
    }

    fn report(&self, pin: Digest, count: usize, length: usize) -> Result<Json> {
        self.account.ledger.check_invariants()?;
        // Every reserved unit must be attributable to exactly one queued
        // intent or one undischarged obligation, even at a partial prefix.
        let mut locks: BTreeMap<(&StrategyId, &AssetId), Cash> = BTreeMap::new();
        for o in self
            .orders
            .values()
            .filter(|o| matches!(o.status, Status::Queued))
        {
            locks
                .entry((&o.strategy, &o.pay))
                .or_default()
                .add_assign(o.reserved)?;
        }
        if self.model == Model::Reported {
            self.reported.locks(&self.account, &mut locks)?;
        }
        let queued = locks.clone();
        for p in self.account.pending() {
            locks
                .entry((&p.strategy, &p.pay))
                .or_default()
                .add_assign(p.payable)?;
        }
        for (id, book) in self.account.ledger.strategies() {
            for (asset, balance) in book.assets.assets() {
                if (!balance.settlement_due.is_zero()
                    && (self.model != Model::Reported || asset != &self.account.contract.quote))
                    || locks.remove(&(id, asset)).unwrap_or_default() != balance.reserved
                {
                    return Err(bad("unattributed reservation"));
                }
            }
        }
        if !locks.is_empty() {
            return Err(bad("missing reservation"));
        }
        let (orders, sales) = if self.model == Model::Reported {
            self.reported.projection(&self.orders, &self.account)?
        } else {
            (
                self.orders.iter().map(|(id, o)| o.report(id)).collect(),
                self.account
                    .sales
                    .iter()
                    .map(|(id, e)| e.to_json().set("id", Json::str(id.hex())))
                    .collect(),
            )
        };
        let report = Json::object()
            .set("schema", Json::str("local-covered-result/1"))
            .set(
                "status",
                Json::str(if count < length {
                    "PREFIX"
                } else if !queued.is_empty()
                    || !self.account.pending.is_empty()
                    || self.reported.pending(&self.account.ledger)
                {
                    "PENDING"
                } else {
                    "COMPLETE"
                }),
            )
            .set("portfolio", self.portfolio(&queued)?)
            .set("sales", Json::array(sales))
            .set("input", Json::str(pin.hex()))
            .set("prefix", Json::str(self.prefix.hex()))
            .set("through", Json::int(count as i64))
            .set("as_of_ns", Json::int(self.now))
            .set("orders", Json::array(orders))
            .set("fills", Json::array(self.fills.clone()))
            .set("pending", Json::array(self.account.pending_rows()))
            .set("ledger", self.account.ledger.to_state_json());
        let report = self.account.with_turnover(report);
        match &self.programs {
            Some(programs) => Ok(programs.report(report)),
            None => Ok(report),
        }
    }
}

/// Recompute an exact finite prefix, verifying an optional pinned prior before
/// applying new events. This is pure historical matching, never a send or a
/// Product Journal restore. Queue ties follow the order of accepted inputs.
pub fn match_session(
    input: &Json,
    pin: Digest,
    through: usize,
    prior: Option<(&Json, Digest)>,
) -> Result<Json> {
    if Digest::of_json(input) != pin {
        return Err(bad("unverified simulation input"));
    }
    let events = input
        .config_array("events")?
        .filter(|a| (1..=1024).contains(&a.len()) && (1..=a.len()).contains(&through))
        .ok_or(bad("invalid simulation prefix"))?;
    let mut s = Session::open(input)?;
    let resume = if let Some((h, expected)) = prior {
        let n = usize::try_from(h.int_field("through")?).map_err(|_| bad("invalid prior count"))?;
        if Digest::of_json(h) != expected
            || !(1..=through).contains(&n)
            || h.str_field("input")? != pin.hex()
        {
            return Err(bad("unverified prior simulation result"));
        }
        Some((n, h))
    } else {
        None
    };
    for (i, event) in events[..through].iter().enumerate() {
        s.apply(event, i)?;
        if let Some((n, h)) = resume {
            if n == i + 1 && &s.report(pin, n, events.len())? != h {
                return Err(bad("prior simulation differs from reconstruction"));
            }
        }
    }
    s.report(pin, through, events.len())
}
