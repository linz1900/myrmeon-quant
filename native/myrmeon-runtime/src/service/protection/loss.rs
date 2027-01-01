//! Settlement-asset controls. NAV units are issued or retired at pre-flow NAV.
//! No changes to principal, orders, strategy state or financial_revision.
use super::*;
use myrmeon_core::fixed::scale_ratio;
const ONE: i128 = 100_000_000;
const DAY: i64 = 86_400_000_000_000;
const OFFSET: i64 = 28_800_000_000_000;
fn day(t: i64) -> i64 {
    t.saturating_add(OFFSET).div_euclid(DAY)
}
fn invalid() -> EconError {
    EconError::InvalidInput("RISK_POLICY_OR_VALUATION_INVALID".into())
}
fn amount(v: Cash) -> Json {
    Json::str(v.to_canonical())
}
fn cash(row: &Json, k: &str) -> Result<Cash> {
    Cash::parse(row.str_field(k)?)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Policy {
    daily: Option<Cash>,
    drawdown: Option<i64>,
}
impl Policy {
    fn checked(&self) -> bool {
        self.daily.is_none_or(Cash::is_positive)
            && self.drawdown.is_none_or(|n| (1..=10000).contains(&n))
    }
    fn enabled(&self) -> bool {
        self.daily.is_some() || self.drawdown.is_some()
    }
    fn set(&mut self, metric: &str, value: &str, tighten_only: bool) -> Result<()> {
        match metric {
            "daily_loss" => {
                let v = Cash::parse(value)?;
                if !v.is_positive() || tighten_only && self.daily.is_some_and(|d| v > d) {
                    return Err(invalid());
                }
                self.daily = Some(v);
            }
            "drawdown_bps" => {
                let v = value.parse::<i64>().map_err(|_| invalid())?;
                if !(1..=10000).contains(&v) || tighten_only && self.drawdown.is_some_and(|d| v > d) {
                    return Err(invalid());
                }
                self.drawdown = Some(v);
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
    fn from(r: &Json) -> Result<Self> {
        let p = Self {
            daily: r.config_str("daily_loss")?.map(Cash::parse).transpose()?,
            drawdown: r.config_integer_in("drawdown_bps", 1, 10000)?,
        };
        if !p.checked() {
            return Err(invalid());
        }
        Ok(p)
    }
    fn json(&self) -> Json {
        let mut r = Json::object();
        if let Some(v) = self.daily {
            r = r.set("daily_loss", amount(v));
        }
        if let Some(v) = self.drawdown {
            r = r.set("drawdown_bps", Json::int(v));
        }
        r
    }
}
#[derive(Clone, PartialEq, Eq, Debug)]
struct Basis {
    start: i64,
    last: i64,
    day_open: Cash,
    flow: Cash,
    units: Cash,
    peak: Cash,
}
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct State {
    // Immutable between non-cash postings, including across ordinary repricing.
    movements: Arc<BTreeMap<AssetId, (Cash, u64, i64, Cash)>>,
    // Quote value of internal position movements at the committed cut.
    // Cash principal and external account cuts are independent.
    position_sequence: u64,
    position_flow: Cash,
    policy: Policy,
    seed: Option<Policy>,
    explicitly_set: bool,
    basis: Option<Basis>,
    // Keep active units and flow at the final positive valuation. The
    // post-exit flow can still include losses or returned non-principal cash.
    closed_flow: Option<Cash>,
    latched: Option<String>,
}
#[derive(Clone, Copy, Debug)]
struct Reading {
    equity: Cash,
    daily: Cash,
    nav: Cash,
    drawdown: i64,
    at: i64,
    breach: Option<&'static str>,
}
impl State {
    fn movements(&mut self, rt: &Runtime) -> Result<Cash> {
        let mut flow = Cash::ZERO;
        for (asset, &(qty, count, at)) in rt.core().transfer_cuts() {
            let (prior, n, last, net) = self.movements.get(asset).copied().unwrap_or_default();
            if (qty, count, at) != (prior, n, last) {
                // A witness may include several old flows. A current bid and
                // a cumulative amount cannot prove the NAV at any of them.
                if self.basis.is_some() {
                    return Err(invalid());
                }
                Arc::make_mut(&mut self.movements)
                    .insert(asset.clone(), (qty, count, at, Cash::ZERO));
            }
            flow = flow.checked_add(net)?;
        }
        Ok(flow)
    }
    fn attest_units(&mut self, req: &Json, flow: Cash) -> Result<()> {
        let b = self.basis.as_mut().ok_or_else(invalid)?;
        let units = cash(req, "adjusted_units")?;
        let peak = cash(req, "high_water")?;
        if !units.is_positive() || peak < b.peak {
            return Err(invalid());
        }
        if req.get("day_open").is_none() {
            b.day_open = b.day_open.checked_add(flow.checked_sub(b.flow)?)?;
        }
        b.flow = flow;
        b.units = units;
        b.peak = peak;
        Ok(())
    }
    // The operator supplies a reconciliation of the unpriced movement delta.
    // Bind it to the exact cumulative cut, never replace the historical total.
    fn attest_flow(&mut self, row: &Json, actual: (Cash, u64, i64)) -> Result<()> {
        let id = AssetId::new(row.str_field("asset")?)?;
        let (qty, count, at) = actual;
        let (prior, n, _, net) = self.movements.get(&id).copied().unwrap_or_default();
        let delta = cash(row, "value_delta")?;
        if count <= n
            || count != row.uint_field::<u64>("count")?
            || at != row.int_field("at_ns")?
            || cash(row, "quantity")? != qty
            || (count == n + 1
                && (delta.is_zero() != (qty == prior) || delta.is_negative() != (qty < prior)))
        {
            return Err(invalid());
        }
        Arc::make_mut(&mut self.movements).insert(id, (qty, count, at, net.checked_add(delta)?));
        Ok(())
    }
    fn seed_once(&mut self, policy: Policy) -> Result<bool> {
        if self.seed.as_ref() == Some(&policy) {
            return Ok(false);
        }
        if self.seed.is_some() || self.explicitly_set || self.policy.enabled() {
            return Err(EconError::Conflict {
                what:
                    "configuration conflicts with committed risk policy, use operator risk control",
            });
        }
        self.policy = policy.clone();
        self.seed = Some(policy);
        Ok(true)
    }
    fn json(&self) -> Json {
        let mut r = self
            .policy
            .json()
            .set("explicit", Json::Bool(self.explicitly_set));
        if self.position_sequence != 0 {
            r = r.set("position_sequence", Json::int(self.position_sequence as i64))
                .set("position_flow", amount(self.position_flow));
        }
        if let Some(flow) = self.closed_flow {
            r = r.set("dormant", Json::Bool(true));
            if self.basis.as_ref().is_some_and(|b| b.flow == flow) {
                r = r.set("total_loss", Json::Bool(true));
            }
            if !flow.is_zero() {
                r = r.set("closed_flow", amount(flow));
            }
        }
        if let Some(seed) = &self.seed {
            r = r.set("seed", seed.json());
        }
        if !self.movements.is_empty() {
            r = r.set(
                "noncash",
                Json::Object(
                    self.movements
                        .iter()
                        .map(|(a, (qty, n, at, total))| {
                            (
                                a.as_str().to_owned(),
                                Json::object()
                                    .set("qty", amount(*qty))
                                    .set("count", Json::int(*n as i64))
                                    .set("at", Json::int(*at))
                                    .set("net", amount(*total)),
                            )
                        })
                        .collect(),
                ),
            );
        }
        if let Some(b) = &self.basis {
            r = r
                .set("start_ns", Json::int(b.start))
                .set("time_ns", Json::int(b.last))
                .set("day_open", amount(b.day_open))
                .set("flow", amount(b.flow))
                .set("units", amount(b.units))
                .set("high_water", amount(b.peak));
        }
        if let Some(s) = &self.latched {
            r = r.set("trigger", Json::str(s));
        }
        r
    }
    fn from(r: &Json) -> Result<Self> {
        let basis = if let Some(start) = r.config_int("start_ns")? {
            let b = Basis {
                start,
                last: r.int_field("time_ns")?,
                day_open: cash(r, "day_open")?,
                flow: cash(r, "flow")?,
                units: cash(r, "units")?,
                peak: cash(r, "high_water")?,
            };
            if b.last < b.start || !b.units.is_positive() || !b.peak.is_positive() {
                return Err(invalid());
            }
            Some(b)
        } else {
            None
        };
        let dormant = r.config_bool("dormant")?.unwrap_or(false);
        let closed_flow = match (dormant, r.get("closed_flow")) {
            (true, Some(_)) => Some(cash(r, "closed_flow")?),
            (true, None) => Some(Cash::ZERO),
            (false, Some(_)) => return Err(invalid()),
            (false, None) => None,
        };
        let total_loss = r.config_bool("total_loss")?.unwrap_or(false);
        if let Some(flow) = closed_flow {
            let withdrawn = basis.as_ref().ok_or_else(invalid)?.flow.checked_sub(flow)?;
            if withdrawn.is_negative() || withdrawn.is_zero() != total_loss {
                return Err(invalid());
            }
        } else if total_loss {
            return Err(invalid());
        }
        let (position_sequence, position_flow) = match (r.get("position_sequence"), r.get("position_flow")) {
            (None, None) => (0, Cash::ZERO),
            (Some(_), Some(_)) if r.uint_field::<u64>("position_sequence")? > 0 =>
                (r.uint_field("position_sequence")?, cash(r, "position_flow")?),
            _ => return Err(invalid()),
        };
        Ok(Self {
            position_sequence,
            position_flow,
            closed_flow,
            movements: Arc::new(
                r.config_object("noncash")?
                    .and_then(Json::as_object)
                    .into_iter()
                    .flatten()
                    .map(|(a, v)| {
                        Ok((
                            AssetId::new(a)?,
                            (
                                cash(v, "qty")?,
                                v.uint_field("count")?,
                                v.int_field("at")?,
                                cash(v, "net")?,
                            ),
                        ))
                    })
                    .collect::<Result<_>>()?,
            ),
            policy: Policy::from(r)?,
            seed: r.config_object("seed")?.map(Policy::from).transpose()?,
            explicitly_set: r.config_bool("explicit")?.unwrap_or(false),
            basis,
            latched: r.config_str("trigger")?.map(str::to_owned),
        })
    }
    fn observe_book(&mut self, equity: Cash, flow: Cash, at: i64, verified_cash: bool) -> Result<Reading> {
        if let Some(closed) = self.closed_flow {
            if !verified_cash || equity.is_negative() || equity != flow.checked_sub(closed)? {
                return Err(invalid());
            }
            let b = self.basis.as_mut().ok_or_else(invalid)?;
            if b.flow == closed && equity.is_positive() {
                // No units survived a total loss. Only a verified new deposit
                // starts a segment at unit NAV 1. Retain the historical peak,
                // the day's loss and any latched breach.
                if at < b.last { return Err(invalid()); }
                b.day_open = b.day_open.checked_add(equity)?;
                b.flow = flow;
                b.units = equity;
                b.last = at;
            }
        }
        if verified_cash && equity.is_zero() {
            // Before a withdrawal, equity is the amount actually withdrawn.
            // With no outflow, value the full loss at zero and run both limits.
            let prior = self.basis.as_ref().ok_or_else(invalid)?.flow;
            let withdrawn = prior.checked_sub(flow)?;
            if withdrawn.is_negative() {
                return Err(invalid());
            }
            let mut last = self.observe(withdrawn, prior, at)?;
            self.closed_flow = Some(flow);
            last.equity = Cash::ZERO;
            return Ok(last);
        }
        // When funded again the normal flow adjustment scales units and day
        // opening by the difference from the last active capital, preserving NAV.
        let reading = self.observe(equity, flow, at)?;
        self.closed_flow = None;
        Ok(reading)
    }
    fn observe(&mut self, equity: Cash, flow: Cash, at: i64) -> Result<Reading> {
        if self.basis.is_none() && !equity.is_positive() {
            return Err(invalid());
        }
        let b = self.basis.get_or_insert(Basis {
            start: at,
            last: at,
            day_open: equity,
            flow,
            units: equity,
            peak: Cash::from_raw(ONE),
        });
        if at < b.last {
            return Err(invalid());
        }
        let delta = flow.checked_sub(b.flow)?;
        let before = equity.checked_sub(delta)?;
        if day(at) > day(b.last) {
            b.day_open = before;
            b.last = at;
        }
        if !delta.is_zero() {
            if !before.is_positive() || !equity.is_positive() {
                return Err(invalid());
            }
            let units = scale_ratio(b.units, equity.raw(), before.raw(), true)?;
            if !units.is_positive() {
                return Err(invalid());
            }
            b.units = units;
            b.day_open = b.day_open.checked_add(delta)?;
            b.flow = flow;
            b.last = at;
        }
        let daily = b.day_open.checked_sub(equity)?.max(Cash::ZERO);
        let nav = scale_ratio(equity, ONE, b.units.raw(), false)?;
        if nav > b.peak {
            b.peak = nav;
            b.last = at;
        }
        let diff = b.peak.checked_sub(nav)?;
        let drawdown = i64::try_from(scale_ratio(diff, 10000, b.peak.raw(), false)?.raw())
            .map_err(|_| invalid())?;
        let breach = if self.policy.daily.is_some_and(|d| daily >= d) {
            Some("DAILY_LOSS")
        } else if self.policy.drawdown.is_some_and(|d| drawdown >= d) {
            Some("DRAWDOWN")
        } else {
            None
        };
        if self.latched.is_none() && breach.is_some() {
            self.latched = breach.map(str::to_owned);
            b.last = at;
        }
        Ok(Reading {
            equity,
            daily,
            nav,
            drawdown,
            at,
            breach,
        })
    }
}
impl Reading {
    fn json(self) -> Json {
        Json::object()
            .set("equity", amount(self.equity))
            .set("net_daily_loss", amount(self.daily))
            .set("unit_nav", amount(self.nav))
            .set("drawdown_bps", Json::int(self.drawdown))
            .set("at_ns", Json::int(self.at))
            .set("currently_over", Json::Bool(self.breach.is_some()))
    }
}

const PREFIX: &str = "loss/";
const GLOBAL: &str = "account";
#[derive(Default)]
struct Inventory {
    // Derived only. Cold restore builds the opposite side of the internal
    // flows once. Journal delivery and the subsequent ACK are idempotent.
    flows: BTreeMap<StrategyId, Cash>,
    manual_flow: Cash,
    owners: BTreeMap<StrategyId, BTreeMap<AssetId, Cash>>,
    account: BTreeMap<AssetId, Cash>,
    symbols: BTreeMap<AssetId, InstrumentId>,
    // Latest committed internal movement on each side, including Manual.
    position_sequences: BTreeMap<StrategyId, u64>,
}
impl Inventory {
    // Rebuilt at management boundaries only. A fill refreshes just its owner's
    // base, fee and settlement amounts, without walking sibling books.
    fn reset(&mut self, rt: &Runtime) -> Result<()> {
        let core = rt.core();
        self.account.clear();
        self.owners.clear();
        self.symbols.clear();
        self.position_sequences.clear();
        self.flows.clear();
        self.manual_flow = Cash::ZERO;
        for allocation in core.capital().allocations().filter(|a| a.revolving.is_some()) {
            self.flow(&allocation.strategy, allocation.net_inflow()?)?;
        }
        for (owner, book) in core.ledger().strategies() {
            let balances = book.assets.total_map()?;
            self.owners.insert(owner.clone(), balances);
        }
        for asset in core.ledger().accounted_assets() {
            self.account
                .insert(asset.clone(), core.ledger().total(&asset)?);
        }
        let cfg = core.config();
        self.symbols
            .insert(cfg.base.clone(), cfg.descriptor.instrument.clone());
        for record in core.capital().position_transfers() {
            let sequence = core.capital().receipt(&record.command_id).ok_or_else(invalid)?.sequence;
            self.bind(&record.asset, &record.instrument)?;
            self.position_sequences.insert(record.destination_strategy.clone(), sequence);
            for source in &record.sources {
                self.position_sequences.insert(source.source_strategy.clone(), sequence);
            }
        }
        if !core.is_perp() {
            for (id, asset) in core.additional_instrument_bases() {
                self.bind(asset, id)?;
            }
        }
        for (name, (base, _)) in &rt.config.spot_instruments {
            let id = InstrumentId::new(name)?;
            let asset = core.instrument_base(&id).ok_or_else(invalid)?;
            if asset.as_str() != base {
                return Err(EconError::Conflict { what: "loss valuation route base" });
            }
            self.bind(asset, &id)?;
        }
        Ok(())
    }
    fn bind(&mut self, asset: &AssetId, id: &InstrumentId) -> Result<()> {
        if self.symbols.get(asset).is_some_and(|prior| prior != id) {
            return Err(EconError::Conflict { what: "ambiguous loss valuation instrument" });
        }
        self.symbols.insert(asset.clone(), id.clone());
        Ok(())
    }

    fn flow(&mut self, strategy: &StrategyId, net: Cash) -> Result<()> {
        let previous = self.flows.insert(strategy.clone(), net).unwrap_or_default();
        self.manual_flow = self.manual_flow.checked_sub(net.checked_sub(previous)?)?;
        Ok(())
    }

    fn transfer(&mut self, rt: &Runtime, effect: &Json, changed: &mut BTreeSet<StrategyId>) -> Result<()> {
        let core = rt.core();
        let flows = effect.get("net_inflow_by_strategy").and_then(Json::as_object).ok_or_else(invalid)?;
        let quote = &core.config().quote;
        for key in flows.keys() {
            let owner = StrategyId::new(key)?;
            let allocation = core.capital().allocation_for_strategy(&owner).ok_or_else(invalid)?;
            self.flow(&owner, allocation.net_inflow()?)?;
            changed.insert(owner);
        }
        if effect.get("desk_free_after_ack").is_some() {
            changed.insert(StrategyId::new("desk-tickets")?);
        }
        // Account cash already includes both sides and reserved credits.
        for owner in changed.iter() {
            let book = core.ledger().strategy(owner).ok_or_else(invalid)?;
            self.owners.entry(owner.clone()).or_default().insert(quote.clone(), book.assets.total(quote)?);
        }
        Ok(())
    }
    fn position(
        &mut self, core: &EconomicCore, transfer: &Json, sequence: u64, bid: Option<Price>,
        changed: &mut BTreeSet<StrategyId>, books: &mut BTreeMap<String, Book>,
    ) -> Result<()> {
        let asset = AssetId::new(transfer.str_field("asset")?)?;
        let id = InstrumentId::new(transfer.str_field("instrument")?)?;
        if core.instrument_base(&id) != Some(&asset) {
            return Err(invalid());
        }
        self.bind(&asset, &id)?;
        let mut values = BTreeMap::new();
        let mut received = Cash::ZERO;
        for source in transfer.get("sources").and_then(Json::as_array).ok_or_else(invalid)? {
            let owner = StrategyId::new(source.str_field("source_strategy")?)?;
            let qty = cash(source, "quantity")?.to_qty()?;
            // Value each leg once. The recipient gets precisely the sum
            // retired by the sources, down to the final settlement atom.
            let value = bid.map(|price| price.mul_qty_floor(qty)).transpose()?.unwrap_or_default();
            received = received.checked_add(value)?;
            values.insert(owner, value.checked_neg()?);
        }
        values.insert(StrategyId::new(transfer.str_field("destination_strategy")?)?, received);
        for (owner, value) in values {
            changed.insert(owner.clone());
            let book = core.ledger().strategy(&owner).ok_or_else(invalid)?;
            self.owners.entry(owner.clone()).or_default().insert(asset.clone(), book.assets.total(&asset)?);
            let previous = self.position_sequences.entry(owner.clone()).or_default();
            if *previous >= sequence {
                continue;
            }
            if let Some(b) = books.get_mut(&format!("strategy:{}", owner.as_str())) {
                // A later quote or a repeated ACK cannot stand in for a
                // missing mark at this cut. Keep the mismatch unpriced.
                if *previous == b.state.position_sequence && bid.is_some() {
                    b.state.position_sequence = sequence;
                    b.state.position_flow = b.state.position_flow.checked_add(value)?;
                    b.persist_on_observe = true;
                }
            }
            *previous = sequence;
        }
        Ok(())
    }

    fn fill(&mut self, rt: &Runtime, owner: &StrategyId, instrument: &InstrumentId) -> Result<()> {
        use myrmeon_core::event::SpotFeePolicy;
        let c = rt.core();
        let cfg = c.config();
        let totals = self.owners.get_mut(owner).ok_or_else(invalid)?;
        let book = c.ledger().strategy(owner).ok_or_else(invalid)?;
        let fee = match &cfg.descriptor.spot_fees {
            SpotFeePolicy::Third { asset, .. } => Some(asset),
            _ => None,
        };
        for a in [Some(&cfg.quote), c.instrument_base(instrument), fee]
            .into_iter()
            .flatten()
        {
            let new = book.assets.total(a)?;
            let prior = totals.insert(a.clone(), new).unwrap_or_default();
            let sum = self.account.entry(a.clone()).or_default();
            *sum = sum.checked_add(new.checked_sub(prior)?)?;
        }
        Ok(())
    }
}
#[derive(Default)]
struct Exposure {
    verified_exit_cash: bool,
    amounts: BTreeMap<InstrumentId, Cash>,
    marks: BTreeMap<InstrumentId, (Cash, i64)>,
    expirations: BTreeSet<(i64, InstrumentId)>,
    priced: Cash,
    cash: Cash,
    flow: Cash,
    perp_deadline: Option<i64>,
}
// A later response with the same timestamp cannot move the monotonic
// deadline past its original service-clock horizon after a wall rollback.
fn public_mark_deadline(at: i64, ttl: i64, boot: (i64, i64), evidence: Cut, now: Cut) -> Result<i64> {
    let observed = boot.1.saturating_add(now.start.saturating_sub(boot.0));
    if at > now.wall || at > observed {
        return Err(invalid());
    }
    let expires = at.checked_add(ttl).ok_or_else(invalid)?;
    Ok(boot.0.saturating_add(expires.saturating_sub(boot.1))
        .min(now.start.saturating_add(expires.saturating_sub(now.wall)))
        .min(evidence.start.saturating_add(expires.saturating_sub(evidence.wall))))
}

#[test]
fn same_public_mark_cannot_regain_lifetime_after_clock_rollback() {
    let cut = |start, wall| Cut { epoch: 1, generation: 1, sequence: 0, registered: 0, start, wall };
    assert_eq!(public_mark_deadline(100, 10, (0,100), cut(1,101), cut(2,102)).unwrap(), 10);
    assert_eq!(public_mark_deadline(100, 10, (0,100), cut(11,106), cut(13,108)).unwrap(), 10);
    assert!(public_mark_deadline(114, 10, (0,100), cut(11,116), cut(13,118)).is_err());
}

impl Exposure {
    fn book(
        &mut self,
        rt: &Runtime,
        p: &Inventory,
        owner: Option<&StrategyId>,
        verify_reentry: bool,
        watch: Option<&Watch>,
        now: Cut,
        ttl: i64,
    ) -> Result<()> {
        *self = Exposure::default();
        let core = rt.core();
        let cfg = core.config();
        let quote = &cfg.quote;
        let all = match owner {
            Some(s) => p.owners.get(s).ok_or_else(invalid)?,
            None => &p.account,
        };
        self.cash = all.get(quote).copied().unwrap_or_default();
        if let Some(s) = owner {
            if s.as_str() == "desk-tickets" {
                self.flow = p.manual_flow;
                if self.cash.is_zero() || verify_reentry {
                    self.verified_exit_cash = !p.flows.is_empty() && core.pending_capital_receipt().is_none()
                        && !core.capital_domain_uncertain() && !core.has_unresolved_settlement()
                        && !core.settlement_blocked(s) && cfg.descriptor.product != Product::Perpetual
                        && core.ledger().strategy(s).is_some_and(|book| book.lots.is_empty()
                            && book.assets.balance(quote).reserved.is_zero())
                        && all.iter().all(|(a, qty)| a == quote || qty.is_zero());
                }
            } else if let Some(a) = core.capital().allocation_for_strategy(s) {
                // Fills already changed the owner's equity. Only actual
                // transfers change flow, including surplus returned on exit.
                self.flow = a.net_inflow()?;
                if self.cash.is_zero() || verify_reentry {
                    self.verified_exit_cash = if a.revolving.is_some() {
                        core.verified_revolving_cash(s)
                    } else {
                        core.verified_split_cash_only(s)
                    }.unwrap_or(false);
                }
            }
        }
        for (asset, q) in all {
            if asset == quote || q.is_zero() {
                continue;
            }
            if q.is_negative() || cfg.descriptor.product == Product::Perpetual {
                return Err(invalid());
            }
            let id = p.symbols.get(asset).ok_or_else(invalid)?;
            self.amounts.insert(id.clone(), *q);
        }
        if cfg.descriptor.product == Product::Perpetual {
            for (o, pos) in core
                .perp()
                .open_positions()
                .filter(|(s, _)| owner.is_none_or(|id| id == *s))
            {
                let _ = o;
                let w = watch.ok_or_else(invalid)?;
                let evidence = w.verified.ok_or_else(invalid)?;
                // Public quotes may predate the account read. Never reset
                // their age, even across a wall-clock adjustment.
                let mut until = evidence.start.saturating_add(w.ttl.min(ttl));
                if let Some(at) = w.public_mark_ns {
                    until = until.min(public_mark_deadline(
                        at, ttl, (rt.start_mono, rt.start_wall), evidence, now,
                    )?);
                }
                if evidence.generation != now.generation {
                    return Err(invalid());
                }
                if until <= now.start {
                    return Err(invalid());
                }
                let mark = Price::from_raw(
                    i64::try_from((if pos.instrument == cfg.descriptor.instrument { w.mark }
                        else if core.perp_books().get(&pos.instrument)==Some(o) {
                            w.position_marks.get(pos.instrument.as_str()).copied()
                        } else { None }).ok_or_else(invalid)?.raw()).map_err(|_| invalid())?,
                );
                self.cash = self
                    .cash
                    .checked_add(pos.margin)?
                    .checked_add(pos.unrealized_pnl(mark)?)?;
                self.perp_deadline = Some(self.perp_deadline.map_or(until, |old| old.min(until)));
            }
        }
        Ok(())
    }
    fn fresh_bid(id: &InstrumentId, now: Cut, ttl: i64, rt: &Runtime) -> Option<(Price, i64)> {
        let cut = rt.execution_books.get(id)?;
        let bid = cut.bids.first().filter(|v| v.price.is_positive())?;
        let t = &cut.cut_ref;
        let expiry_clock = rt.risk_time(t, now.start)?;
        let until = now.start.saturating_add(
            t.original_deadline_ns
                .min(t.available_at_ns.saturating_add(ttl))
                .saturating_sub(expiry_clock),
        );
        (until > now.start).then_some((bid.price, until))
    }
    fn reprice(&mut self, id: &InstrumentId, now: Cut, ttl: i64, rt: &Runtime) -> Result<()> {
        let Some(q) = self.amounts.get(id) else {
            return Ok(());
        };
        if let Some((value, expiry)) = self.marks.remove(id) {
            self.priced = self.priced.checked_sub(value)?;
            self.expirations.remove(&(expiry, id.clone()));
        }
        let Some((bid, until)) = Self::fresh_bid(id, now, ttl, rt) else {
            return Ok(());
        };
        let value = bid.mul_qty_floor(q.to_qty()?)?;
        self.priced = self.priced.checked_add(value)?;
        self.marks.insert(id.clone(), (value, until));
        self.expirations.insert((until, id.clone()));
        Ok(())
    }
    fn value(&self, now: i64) -> Result<(Cash, Option<i64>)> {
        let expiry = self
            .expirations
            .first()
            .map(|r| r.0)
            .into_iter()
            .chain(self.perp_deadline)
            .min();
        if self.marks.len() != self.amounts.len() || expiry.is_some_and(|until| until <= now) {
            return Err(invalid());
        }
        Ok((self.cash.checked_add(self.priced)?, expiry))
    }
}
#[derive(Default)]
struct Book {
    owner: Option<StrategyId>,
    state: State,
    sequence: u64,
    exposure: Exposure,
    valid: bool,
    persist_on_observe: bool,
    latest: Option<Reading>,
    // Display-only UTC benchmark. It never changes the UTC+8 loss policy,
    // issues risk events or substitutes for a missing valuation.
    utc_open: Option<(i64, Cash)>,
    armed_at: u64,
    last_seen: i64,
}
impl Book {
    fn include_position(&mut self, cache: &Inventory, core: &EconomicCore) -> Result<()> {
        let Some(owner) = self.owner.as_ref() else { return Ok(()) };
        let sequence = cache.position_sequences.get(owner).copied().unwrap_or_default();
        if self.state.position_sequence != sequence {
            // A newly enabled scope starts at current equity. For an existing
            // basis, an absent historical movement price cannot be inferred.
            if self.state.basis.is_some() || self.state.position_sequence > sequence {
                return Err(invalid());
            }
            self.state.position_sequence = sequence;
            self.persist_on_observe = true;
        }
        self.exposure.flow = self.exposure.flow.checked_add(self.state.position_flow)?;
        // A dormant book may receive inventory instead of a cash draw.
        // Wait for the matching ACK and still require the exact flow/equity
        // identity in observe_book before any surviving units are resumed.
        if self.state.closed_flow.is_some() && sequence > self.sequence
            && !self.exposure.amounts.is_empty() && core.pending_capital_receipt().is_none()
            && !core.capital_domain_uncertain() && !core.has_unresolved_settlement()
            && !core.settlement_blocked(owner)
            && core.ledger().strategy(owner).is_some_and(|book|
                book.assets.assets().all(|(_, v)| v.reserved.is_zero() && v.settlement_due.is_zero()))
        {
            self.exposure.verified_exit_cash = true;
        }
        Ok(())
    }
    fn require_mark_review(&mut self, exposed: bool) -> bool {
        if exposed && self.state.policy.enabled() && self.state.latched.is_none() {
            // Neither fresh prices nor the recovered fill prefix can prove that
            // a price-only trigger did not occur immediately before a crash.
            self.state.latched = Some("UNVERIFIED_MARK_INTERVAL".into());
            return true;
        }
        false
    }
    fn recover_missing_cut(&mut self, cut: u64, assessed: u64) -> bool {
        if self.state.policy.enabled()
            && self.state.latched.is_none()
            && cut > assessed.max(self.sequence)
        {
            self.state.latched = Some("INCOMPLETE_RISK_PREFIX".into());
            return true;
        }
        false
    }
    fn blocked(&self, durable: u64) -> bool {
        self.state.latched.is_some()
            || self.armed_at > durable
            || self.state.policy.enabled() && self.latest.is_none()
    }
    fn gate(&self, durable: u64, now: i64) -> (bool, Option<i64>) {
        if !self.state.policy.enabled() {
            return (self.blocked(durable), None);
        }
        match self.exposure.value(now) {
            Ok((_, expiry)) if self.valid => (self.blocked(durable), expiry),
            _ => (true, None),
        }
    }
    fn observe(&mut self, at: Cut) -> Result<bool> {
        let prior = self.latest.take();
        if !self.valid || at.wall < self.last_seen {
            return Err(invalid());
        }
        let (equity, _) = self.exposure.value(at.start)?;
        let mut next = self.state.clone();
        if let Some(b) = &mut next.basis {
            if day(at.wall) > day(b.last) {
                if let Some(closed) = next.closed_flow.filter(|_| self.exposure.verified_exit_cash) {
                    // The dormant reference is the last real equity, not Q.
                    b.day_open = b.flow.checked_sub(closed)?;
                    b.last = at.wall;
                } else if let Some(before) = prior.filter(|v| day(v.at) + 1 == day(at.wall)) {
                    b.day_open = before.equity;
                    b.last = at.wall;
                } else if next.policy.daily.is_some() {
                    // A missing boundary cannot be replaced by a post-fill mark.
                    return Err(invalid());
                }
            }
        }
        let reading = next.observe_book(equity, self.exposure.flow, at.wall,
            self.owner.is_some() && self.exposure.verified_exit_cash)?;
        let changed = std::mem::take(&mut self.persist_on_observe) || next != self.state;
        if changed {
            self.state = next
        }
        if self.owner.is_none() {
            let today = at.wall.div_euclid(DAY);
            if let Some(previous) = prior.filter(|r| r.at.div_euclid(DAY) + 1 == today) {
                self.utc_open = previous.nav.is_positive().then_some((today, previous.nav));
            }
        }
        self.latest = Some(reading);
        self.last_seen = at.wall;
        Ok(changed)
    }
    fn day_return_bps(&self, reading: Reading, now: i64) -> Option<i64> {
        let (date, nav) = self.utc_open?;
        if self.owner.is_some() || date != reading.at.div_euclid(DAY) || !nav.is_positive()
            || !self.valid || self.exposure.value(now).is_err() {
            return None;
        }
        // NAV normalizes verified deposits and withdrawals at pre-flow NAV.
        // An unverified transfer already invalidates Exposure::book/movements.
        let ratio = scale_ratio(reading.nav, 10_000, nav.raw(), false).ok()?;
        i64::try_from(ratio.raw().checked_sub(10_000)?).ok()
    }
    fn recorded(&self) -> Json {
        let mut state = self.state.json();
        if let Some(reading) = self.latest {
            state = state.set("reading", reading.json());
        }
        if let Some((date, nav)) = self.utc_open {
            state = state.set("utc_day", Json::int(date)).set("utc_open_nav", amount(nav));
        }
        state
    }
    fn valuation_fresh(&self, now: i64) -> Json {
        if !self.state.policy.enabled() {
            return Json::Null;
        }
        Json::Bool(self.valid && self.latest.is_some() && self.exposure.value(now).is_ok())
    }
    fn view(&self, durable: u64, now: i64) -> Json {
        Json::object()
            .set("state", self.state.json())
            .set("loss_latched", Json::Bool(self.state.latched.is_some()))
            .set("valuation_fresh", self.valuation_fresh(now))
            .set(
                "valuation",
                self.latest.map(|reading| reading.json().set("day_return_bps",
                    self.day_return_bps(reading, now).map_or(Json::Null, Json::int))).unwrap_or(Json::Null),
            )
            .set("restricted", Json::Bool(self.gate(durable, now).0))
            .set("revision", Json::int(self.sequence as i64))
            .set("durable", Json::Bool(self.sequence <= durable))
    }
}
#[derive(Default)]
pub(super) struct Limits {
    books: BTreeMap<String, Book>,
    cache: Inventory,
    ttl: i64,
    next: i64,
    dirty: bool,
    marks_changed: Vec<(Option<StrategyId>, bool, Option<i64>)>,
    last_durable: u64,
    on_symbol: BTreeMap<InstrumentId, BTreeSet<String>>,
}
fn owner(name: &str) -> Result<Option<StrategyId>> {
    if name == GLOBAL {
        return Ok(None);
    }
    let s = name.strip_prefix("strategy:").ok_or_else(invalid)?;
    Ok(Some(StrategyId::new(s)?))
}
fn revision(rt: &Runtime, key: &str) -> u64 {
    rt.core()
        .risk_record(key)
        .and_then(|v| v.uint_field("sequence").ok())
        .unwrap_or(0)
}
fn post(
    rt: &mut Runtime,
    key: &str,
    expected: u64,
    by: &str,
    reason: &str,
    cmd: Option<(&str, Digest)>,
    state: Json,
) -> Result<u64> {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    rt.core_mut()
        .change_risk(key, expected, by, reason, cmd, state, &logical, &mono)
}

impl Limits {
    pub(super) fn active(&self) -> bool {
        !self.books.is_empty()
    }
    fn risk_status(&self, fence: &Fence, target: Option<&StrategyId>, durable: u64, now: Cut,
                   sync: Option<&'static str>) -> Json {
        let global = self.books.get(GLOBAL);
        let account = sync.or_else(|| fence.scope_restriction(None, false, now.start, now.generation))
            .or_else(|| global.filter(|b| b.gate(durable, now.start).0).map(|_| "ACCOUNT_LOSS_PROTECTION"));
        let reason = account.or_else(|| target.and_then(|s| {
            fence.restriction(s, false, now.start, now.generation).or_else(|| {
                self.books.get(&format!("strategy:{}", s.as_str()))
                    .filter(|b| b.gate(durable, now.start).0).map(|_| "STRATEGY_LOSS_PROTECTION")
            })
        }));
        // This read never grants authority or exposes the account's policy to a delegate.
        response("OK")
            .set("account_restricted", Json::Bool(account.is_some()))
            .set("account_loss_latched", Json::Bool(global.is_some_and(|b| b.state.latched.is_some())))
            .set("account_valuation_fresh", global.map_or(Json::Null, |b| b.valuation_fresh(now.start)))
            .set("risk_increase", Json::str(if reason.is_some() { "BLOCKED" } else { "REQUIRES_ORDER_CHECKS" }))
            .set("risk_increase_reason", reason.map_or(Json::Null, Json::str))
    }
    pub(super) fn view(&self, rt: &Runtime) -> Json {
        let now = rt.authority.now().ticks_ns;
        Json::Object(
            self.books
                .iter()
                .map(|(k, b)| (k.clone(), b.view(rt.journal.durable_prefix(), now)))
                .collect(),
        )
    }
    fn rebuild(
        &mut self,
        rt: &Runtime,
        watch: Option<&Watch>,
        changed: Option<&BTreeSet<StrategyId>>,
        at: Cut,
    ) -> Result<()> {
        if changed.is_none() {
            self.cache.reset(rt)?;
            self.on_symbol.clear();
        }
        for (key, b) in &mut self.books {
            if changed.is_some_and(|set| b.owner.as_ref().is_some_and(|id| !set.contains(id))) {
                continue;
            }
            if changed.is_some() {
                for id in b.exposure.amounts.keys() {
                    if let Some(names) = self.on_symbol.get_mut(id) {
                        names.remove(key);
                    }
                }
            }
            b.valid = b
                .exposure
                .book(rt, &self.cache, b.owner.as_ref(), b.state.closed_flow.is_some(), watch, at, self.ttl)
                .is_ok();
            b.valid &= b.include_position(&self.cache, rt.core()).is_ok();
            if b.owner.is_none() {
                let previous = b.state.movements.clone();
                if let Ok(flow) = b.state.movements(rt) {
                    b.exposure.flow = b.exposure.flow.checked_add(flow)?;
                    b.persist_on_observe |= previous != b.state.movements;
                } else {
                    b.valid = false;
                }
            }
            for id in b.exposure.amounts.keys().cloned().collect::<Vec<_>>() {
                self.on_symbol
                    .entry(id.clone())
                    .or_default()
                    .insert(key.clone());
                if b.exposure.reprice(&id, at, self.ttl, rt).is_err() {
                    b.valid = false;
                }
            }
        }
        Ok(())
    }
    fn observe(
        &mut self,
        rt: &mut Runtime,
        at: Cut,
        affected: Option<&InstrumentId>,
        changed: Option<&BTreeSet<StrategyId>>,
    ) -> Result<()> {
        let mut sample = |k: &str, b: &mut Book| -> Result<()> {
            let previous = b.state.latched.is_some();
            if b.observe(at).unwrap_or(false) {
                // A new breach closes its scope immediately. A valuation
                // checkpoint by itself grants or withdraws no authority.
                let reason = if !previous && b.state.latched.is_some() {
                    rt.gateway.review_placements(|order, _|
                        b.owner.as_ref().is_some_and(|owner| owner != &order.strategy_instance));
                    "threshold reached"
                } else {
                    "valuation boundary"
                };
                b.sequence = rt.record_observation_as(
                    &format!("{PREFIX}{k}"), b.sequence, "economic-owner", reason, b.recorded(),
                )?;
                self.dirty = true;
            }
            Ok(())
        };
        if let Some(id) = affected {
            if let Some(keys) = self.on_symbol.get(id) {
                for k in keys {
                    let b = self.books.get_mut(k).unwrap();
                    sample(k, b)?;
                }
            }
        } else {
            for (k, b) in &mut self.books {
                if changed.is_some_and(|set| b.owner.as_ref().is_some_and(|id| !set.contains(id))) {
                    continue;
                }
                sample(k, b)?;
            }
        }
        Ok(())
    }
    // A Journal frame can stop between the economic fact and the trigger.
    // Confirm only whole, priced cuts, after all policy rows in this batch.
    fn complete_cut(&mut self, rt: &mut Runtime) -> Result<()> {
        let cut = rt.core().pnl_cut();
        let cursor = revision(rt, "valuation-complete");
        if cursor >= cut {
            return Ok(());
        }
        let now = rt.authority.now().ticks_ns;
        if !self.books.values().any(|b| b.state.policy.enabled())
            || self.books.values().any(|b| {
                b.state.policy.enabled()
                    && (b.latest.is_none() || !b.valid || b.exposure.value(now).is_err())
            })
        {
            return Ok(());
        }
        rt.record_observation_as(
            "valuation-complete", cursor, "economic-owner", "all enabled scopes valued",
            Json::object().set("cut", Json::int(cut as i64)),
        )?;
        self.dirty = true;
        Ok(())
    }
    fn apply(&mut self, f: &mut Fence, rt: &Runtime) {
        let durable = rt.journal.durable_prefix();
        self.last_durable = durable;
        f.strategies.clear();
        f.strategy_expiry.clear();
        f.loss = false;
        f.mark_until = None;
        let now = rt.authority.now().ticks_ns;
        for b in self.books.values() {
            let (hold, expiry) = b.gate(durable, now);
            if let Some(s) = &b.owner {
                if hold {
                    f.strategies.insert(s.clone());
                }
                if let Some(t) = expiry {
                    f.strategy_expiry.insert(s.clone(), t);
                }
            } else {
                f.loss = hold;
                f.mark_until = expiry;
            }
        }
    }
}
pub(super) fn init(rt: &mut Runtime, p: &mut Protection) -> Result<()> {
    let cfg = rt
        .config
        .execution_risk
        .clone()
        .unwrap_or_else(Json::object);
    let limits = &mut p.limits;
    limits.ttl = cfg
        .config_integer_in("max_quote_age_ms", 1, 300_000)?
        .unwrap_or_else(|| {
            if rt.config.product == Product::Perpetual {
                p.watch.as_ref().map_or(5000, |w| w.ttl / 1_000_000)
            } else {
                5000
            }
        })
        * 1_000_000;
    for (key, row) in rt.core().risk_states() {
        if let Some(scope) = key.strip_prefix(PREFIX) {
            let value = row.get("value").ok_or_else(invalid)?;
            let state = State::from(value)?;
            let utc_open = value.int_field("utc_day").ok().zip(cash(value, "utc_open_nav").ok());
            limits.books.insert(
                scope.to_owned(),
                Book {
                    owner: owner(scope)?,
                    utc_open,
                    sequence: row.uint_field("sequence")?,
                    persist_on_observe: row.get("value").and_then(|v| v.get("reading")).is_none(),
                    state,
                    ..Default::default()
                },
            );
        }
    }
    let prior = rt
        .restore
        .diagnostics
        .as_ref()
        .and_then(|v| v.get("risk_before_reconciliation"));
    let cut = match prior.filter(|v| **v != Json::Null) {
        Some(v) => v.uint_field("cut")?,
        None => rt.core().pnl_cut(),
    };
    let uncovered = prior
        .and_then(|v| v.get("unverified_marks"))
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<BTreeSet<_>>>()
        .ok_or_else(invalid)?;
    let mut corrections = BTreeSet::new();
    let mut unscoped = false;
    let mut count = 0;
    for strategy in rt.core().correction_owners() {
        count += 1;
        corrections.insert(GLOBAL.to_owned());
        if let Some(s) = strategy {
            corrections.insert(format!("strategy:{}", s.as_str()));
        } else {
            unscoped = true;
        }
    }
    if rt
        .restore
        .diagnostics
        .as_ref()
        .and_then(|v| v.int_field("installed_fills").ok())
        .unwrap_or(0)
        > count
    {
        unscoped = true;
    }
    let assessed = revision(rt, "valuation-complete");
    for (scope, b) in &mut limits.books {
        if b.recover_missing_cut(cut, assessed)
            || b.require_mark_review(
                unscoped || corrections.contains(scope) || uncovered.contains(scope.as_str()),
            )
        {
            b.sequence = post(
                rt,
                &format!("{PREFIX}{scope}"),
                b.sequence,
                "economic-owner",
                "risk evaluation interrupted",
                None,
                b.state.json(),
            )?;
        }
    }
    let mut seen = BTreeSet::new();
    if let Some(items) = cfg.config_array("policies")? {
        if items.len() > 256 {
            return Err(invalid());
        }
        for rule in items {
            rule.config_fields("risk.policy", &["scope", "daily_loss", "drawdown_bps"])?;
            let scope = rule.str_field("scope")?;
            if !seen.insert(scope) {
                return Err(invalid());
            }
            let policy = Policy::from(rule)?;
            if !policy.enabled() {
                return Err(invalid());
            }
            // Configuration seeds only unconfigured scopes. Committed operator
            // changes and a surviving latch always take precedence on restart.
            let mut state = limits
                .books
                .get(scope)
                .map(|b| b.state.clone())
                .unwrap_or_default();
            if state.seed_once(policy)? {
                let seq = post(
                    rt,
                    &format!("{PREFIX}{scope}"),
                    revision(rt, &format!("{PREFIX}{scope}")),
                    "lane-operator",
                    "initial policy",
                    None,
                    state.json(),
                )?;
                limits.books.insert(
                    scope.to_string(),
                    Book {
                        owner: owner(scope)?,
                        state,
                        sequence: seq,
                        armed_at: seq,
                        // Seeding over statistics may leave the basis unchanged.
                        // Publish the first successful reading even in that case.
                        persist_on_observe: true,
                        ..Default::default()
                    },
                );
            }
        }
    }
    if cfg.config_bool("statistics")?.unwrap_or(false) {
        limits.books.entry(GLOBAL.into()).or_default();
    }
    if rt.config.product == Product::Perpetual
        && limits.books.values().any(|b| b.state.policy.enabled())
        && p.watch.as_ref().is_none_or(|w| w.interval >= limits.ttl)
    {
        return Err(EconError::Unsupported(
            "USD-M loss limits require account watch refresh inside max quote age",
        ));
    }
    if !limits.active() {
        return Ok(());
    }
    let at = Cut::here(rt);
    limits.rebuild(rt, p.watch.as_ref(), None, at)?;
    limits.observe(rt, at, None, None)?;
    limits.complete_cut(rt)?;
    limits.apply(&mut p.fence, rt);
    Ok(())
}

enum Refresh<'a> {
    Events(&'a [DomainEvent]),
    Book(&'a InstrumentId),
    Timer(bool),
}
fn update(rt: &mut Runtime, p: &mut Protection, change: Refresh) -> Result<()> {
    let l = &mut p.limits;
    let at = Cut::here(rt);
    let mut affected = None;
    let mut touched = BTreeSet::new();
    let mut changed = None;
    match change {
        Refresh::Events(rows) => {
            use myrmeon_core::event::DomainEventType::*;
            let mut full = false;
            let mut position = false;
            let mut fill = false;
            for e in rows.iter().filter(|e| e.changes_valuation()) {
                match e.event_type {
                    FillApplied => {
                        fill = true;
                        if full || position { continue; }
                        let o = e
                            .order_ref
                            .as_ref()
                            .and_then(|id| rt.core().order(id))
                            .ok_or_else(invalid)?;
                        l.cache.fill(rt, &o.strategy, &o.instrument)?;
                        touched.insert(o.strategy.clone());
                    }
                    CapitalManagementInstalled => {
                        if let Some(effect) = e.payload.get("effect") {
                            if effect.get("net_inflow_by_strategy").is_some() {
                                if let Some(transfer) = effect.get("position_transfer") {
                                    position = true;
                                    let id = InstrumentId::new(transfer.str_field("instrument")?)?;
                                    let bid = Exposure::fresh_bid(&id, at, l.ttl, rt).map(|(price, _)| price);
                                    l.cache.position(rt.core(), transfer, e.sequence, bid, &mut touched, &mut l.books)?;
                                }
                                l.cache.transfer(rt, effect, &mut touched)?;
                            } else {
                                // Static and margin allocations use different economics.
                                full = true;
                            }
                        }
                    }
                    RecoveryObserved
                    | ReconciliationInstalled
                    | ConflictObserved => {
                        full = true;
                    }
                    _ => {}
                }
            }
            // In a mixed batch the ledger already reflects the last event.
            // Rebuild account totals once, retaining the position cuts above.
            changed = (!full && !(position && fill)).then_some(&touched);
            l.rebuild(rt, p.watch.as_ref(), changed, at)?;
        }
        Refresh::Book(id) => {
            let Some(keys) = l.on_symbol.get(id) else {
                return Ok(());
            };
            for k in keys {
                let b = l.books.get_mut(k).unwrap();
                b.exposure.reprice(id, at, l.ttl, rt)?;
            }
            affected = Some(id);
        }
        Refresh::Timer(mark) => {
            if mark && rt.config.product == Product::Perpetual {
                l.rebuild(rt, p.watch.as_ref(), None, at)?;
            } else if at.start < l.next && l.last_durable == rt.journal.durable_prefix() {
                return Ok(());
            }
            l.next = at.start.saturating_add(250_000_000);
        }
    }
    l.observe(rt, at, affected, changed)?;
    l.complete_cut(rt)?;
    if let Some(id) = affected {
        let durable = rt.journal.durable_prefix();
        let now = rt.authority.now().ticks_ns;
        l.marks_changed.clear();
        for k in l.on_symbol.get(id).into_iter().flatten() {
            let b = &l.books[k];
            let owner = b.owner.as_ref();
            let (hold, until) = b.gate(durable, now);
            let prior = match owner {
                Some(s) => (
                    p.fence.strategies.contains(s),
                    p.fence.strategy_expiry.get(s).copied(),
                ),
                None => (p.fence.loss, p.fence.mark_until),
            };
            if prior != (hold, until) {
                p.fence.set_mark(owner, hold, until, now);
                l.marks_changed.push((owner.cloned(), hold, until));
            }
        }
        rt.gateway.set_mark_fences(&l.marks_changed);
    } else {
        l.apply(&mut p.fence, rt);
    }
    Ok(())
}
fn run(rt: &mut Runtime, change: Refresh, flush: bool) {
    let mut p = std::mem::take(&mut rt.protection);
    let before = (!matches!(change, Refresh::Book(_))).then(|| p.fence.clone());
    let failed = update(rt, &mut p, change).is_err();
    if failed {
        p.blocked = true;
        p.fence.conflict = true;
    }
    if failed || before.is_some_and(|prev| prev != p.fence) {
        rt.gateway.set_risk_fence(p.fence.clone());
    }
    let dirty = std::mem::take(&mut p.limits.dirty);
    rt.protection = p;
    if flush && dirty {
        flush_core_events(rt);
    }
}
/// Publish the reverse lookup only after route installation. A route never supplies a price.
pub(in crate::service) fn published(rt: &mut Runtime, id: &InstrumentId) -> Result<()> {
    let result = (|| {
        let asset = rt.core().instrument_base(id).ok_or_else(invalid)?.clone();
        if rt.config.spot_instruments.get(id.as_str()).is_some_and(|(base, _)| base != asset.as_str()) {
            return Err(EconError::Conflict { what: "loss valuation route base" });
        }
        rt.protection.limits.cache.bind(&asset, id)
    })();
    if result.is_err() {
        rt.protection.blocked = true;
        rt.protection.fence.conflict = true;
        rt.gateway.set_risk_fence(rt.protection.fence.clone());
    }
    result
}

// Exercise the production valuation cut over isolated economic fixtures without
// granting the fixture any route to write production policy or submit orders.
#[cfg(test)]
pub(in crate::service) fn cash_reading(rt: &Runtime, owner: Option<StrategyId>, state: Option<&Json>)
    -> Result<(Json, Json)> {
    let mut book = Book { owner, valid: true, ..Default::default() };
    if let Some(row) = state {
        book.state = State::from(row)?;
    }
    let mut inventory = Inventory::default();
    inventory.reset(rt)?;
    let at = Cut::here(rt);
    book.exposure.book(rt, &inventory, book.owner.as_ref(), book.state.closed_flow.is_some(), None, at, 1)?;
    book.observe(at)?;
    Ok((book.state.json(), book.latest.ok_or_else(invalid)?.json()))
}

/// Every existing strategy basis needs the same current bid on both sides.
pub(in crate::service) fn position_priced(
    rt: &Runtime, id: &InstrumentId, recipient: &StrategyId,
    sources: &[myrmeon_core::capital::PositionTransferSource],
) -> bool {
    let limits = &rt.protection.limits;
    let needs_price = std::iter::once(recipient).chain(sources.iter().map(|s| &s.source_strategy))
        .any(|owner| limits.books.get(&format!("strategy:{}", owner.as_str()))
            .is_some_and(|b| b.state.basis.is_some() || b.state.policy.enabled()));
    !needs_price || Exposure::fresh_bid(id, Cut::here(rt), limits.ttl, rt).is_some()
}

pub(in crate::service) fn funding_allowed(rt: &Runtime, source: &StrategyId) -> bool {
    let p = &rt.protection;
    let now = Cut::here(rt);
    // Funding must still pass every loss, mark, resource and freshness
    // check. Only a closed book's verified local exit is no longer active.
    let retired = p.fence.manual_reducing.as_ref() != Some(source)
        && p.fence.reducing_books.contains(source)
        && rt.core().risk_record(&rt.core().contract_exit_key(source, "manual-reducing")).is_some()
        && rt.core().desk_evidence_clear();
    if p.blocked || (p.watch.is_some() && p.account_sync_reason(rt).is_some())
        || p.fence.worker_lease_restriction(source, retired, now.start, now.generation).is_some() {
        return false;
    }
    let durable = rt.journal.durable_prefix();
    if revision(rt, "valuation-complete") > durable {
        return false;
    }
    [GLOBAL, &format!("strategy:{}", source.as_str())].iter().all(|k| {
        p.limits.books.get(*k).is_none_or(|b| {
            b.sequence <= durable && !b.gate(durable, now.start).0
                && (!b.state.policy.enabled() || b.latest.is_some_and(|r| day(r.at) == day(now.wall)))
        })
    })
}

pub(in crate::service) fn price(rt: &mut Runtime, id: &InstrumentId) {
    if rt.protection.limits.on_symbol.contains_key(id) {
        run(rt, Refresh::Book(id), true);
    }
}
pub(in crate::service) fn financial(rt: &mut Runtime, rows: &[DomainEvent]) {
    if rt.protection.limits.active() && rows.iter().any(DomainEvent::changes_valuation) {
        run(rt, Refresh::Events(rows), false);
    }
}
// The pending transfer may leave the source temporarily unpriceable.
// Rebuild from the released ledger, without reapplying any cash flows.
pub(in crate::service) fn capital_acknowledged(rt: &mut Runtime, event: &DomainEvent) {
    if rt.protection.limits.active() && event.changes_valuation() {
        run(rt, Refresh::Events(std::slice::from_ref(event)), true);
    }
}
pub(super) fn maintain(rt: &mut Runtime, mark: bool) {
    if rt.protection.limits.active() {
        run(rt, Refresh::Timer(mark), true);
    }
}

use crate::credentials::capital_access::Capability;
fn response(status: &str) -> Json {
    protocol::message("CAPITAL_RESULT").set("status", Json::str(status))
}
fn command_digest(principal: &str, operator: bool, req: &Json) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("actor", Json::str(principal))
            .set("operator", Json::Bool(operator))
            .set("request", req.clone()),
    )
}

// A policy revision alone cannot attribute a lost acknowledgment. Only match
// the original private command and expose its durability, never the policy.
fn reviewed_status(
    scope: &str,
    original: &Json,
    stored: Option<&Json>,
    durable: u64,
) -> Result<Json> {
    if !matches!(original.str_field("action")?, "RISK_SET" | "RISK_DISABLE" | "RISK_RESUME")
        || original.str_field("scope")? != scope
        || original.canonical_bytes().len() > 8192
    {
        return Err(invalid());
    }
    let id = original.str_field("command_id")?;
    let digest = command_digest("private-operator", true, original);
    let Some(row) = stored.filter(|row| {
        row.str_field("request") == Ok(digest.hex().as_str())
            && row.str_field("scope") == Ok(format!("{PREFIX}{scope}").as_str())
    }) else {
        return Ok(response("UNKNOWN").set("command_id", Json::str(id)));
    };
    let sequence = row.uint_field::<u64>("sequence")?;
    Ok(response(if sequence <= durable { "DURABLE" } else { "AWAITING_JOURNAL" })
        .set("command_id", Json::str(id))
        .set("receipt", Json::object().set("sequence", Json::int(sequence as i64))))
}
fn receipt(rt: &Runtime, id: &str, digest: Digest) -> Result<Option<Json>> {
    let Some(row) = rt.core().risk_receipt(id) else {
        return Ok(None);
    };
    if row.str_field("request")? != digest.hex() {
        return Err(EconError::Conflict {
            what: "risk command changed",
        });
    }
    let ack = row.uint_field::<u64>("sequence")? <= rt.journal.durable_prefix();
    Ok(Some(
        response(if ack { "DURABLE" } else { "AWAITING_JOURNAL" })
            .set("command_id", Json::str(id))
            .set("receipt", row.clone()),
    ))
}
fn bounded(metric: &str, v: &str) -> Result<i128> {
    let mut p = Policy::default();
    p.set(metric, v, false)?;
    Ok(p.daily
        .map(|c| c.raw())
        .unwrap_or_else(|| p.drawdown.unwrap() as i128))
}
fn check_bounds(grant: &Json, metric: &str, value: &str) -> Result<()> {
    let n = bounded(metric, value)?;
    if grant.str_field("metric")? != metric
        || n < bounded(metric, grant.str_field("min")?)?
        || n > bounded(metric, grant.str_field("max")?)?
    {
        return Err(invalid());
    }
    Ok(())
}
// Build the same disposable valuation for a private preview and a policy change.
// Only control() can journal it or install it in the live limits.
fn evaluated_book(
    rt: &Runtime,
    p: &Protection,
    scope: &str,
    target: Option<StrategyId>,
    mut state: State,
    now: Cut,
    req: &Json,
) -> Result<Book> {
    let action = req.str_field("action")?;
    state.explicitly_set = true;
    if state.policy.enabled()
        && rt.config.product == Product::Perpetual
        && p.watch.as_ref().is_none_or(|w| w.interval >= p.limits.ttl)
    {
        return Err(invalid());
    }
    let mut b = Book {
        state,
        owner: target,
        ..Default::default()
    };
    let mut cache = Inventory::default();
    cache.reset(rt)?;
    b.exposure.book(
        rt,
        &cache,
        b.owner.as_ref(),
        b.state.closed_flow.is_some(),
        p.watch.as_ref(),
        now,
        p.limits.ttl,
    )?;
    b.include_position(&cache, rt.core())?;
    for id in b.exposure.amounts.keys().cloned().collect::<Vec<_>>() {
        b.exposure.reprice(&id, now, p.limits.ttl, rt)?;
    }
    if b.owner.is_none() {
        b.exposure.flow = b.exposure.flow.checked_add(b.state.movements(rt)?)?;
    }
    if let Some(prior) = p.limits.books.get(scope) {
        b.latest = prior.latest;
        b.utc_open = prior.utc_open;
        b.last_seen = prior.last_seen;
    }
    if action == "RISK_VERIFY_BASIS"
        && req
            .config_array("transfers")?
            .is_some_and(|v| !v.is_empty())
    {
        b.state.attest_units(req, b.exposure.flow)?;
    } else if action == "RISK_VERIFY_BASIS" && req.get("day_open").is_some() {
        let base = b.state.basis.as_mut().ok_or_else(invalid)?;
        // day_open is today's flow-adjusted opening value. observe()
        // will still adjust total units for all intervening flows.
        base.day_open = base
            .day_open
            .checked_sub(b.exposure.flow.checked_sub(base.flow)?)?;
    }
    b.valid = true;
    b.observe(now)?;
    Ok(b)
}

fn control(
    rt: &mut Runtime,
    p: &mut Protection,
    principal: &str,
    cap: Option<&Capability>,
    req: &Json,
) -> Result<Json> {
    let action = req.str_field("action")?;
    let scope = req.str_field("scope")?;
    let target = owner(scope)?;
    let now = Cut::here(rt);
    let key = format!("{PREFIX}{scope}");
    let grant_key = format!("risk-select/{scope}");
    let at_ms = u64::try_from(now.wall / 1_000_000).map_err(|_| invalid())?;
    let denied = || EconError::Unsupported("RISK_AUTHORITY_OR_SCOPE");
    let live_strategy = rt.config.mode == Mode::Live && rt.config.has_manual_book()
        && target.as_ref().is_some_and(|id| id.as_str() != "desk-tickets");
    if live_strategy && action != "RISK_STATUS"
        && (!matches!(action, "RISK_SET" | "RISK_DISABLE" | "RISK_RESUME" | "RISK_VERIFY_BASIS")
            || cap.is_some() || principal != "private-operator")
    {
        return Err(denied());
    }
    if let Some(cap) = cap {
        let strategy = target.as_ref().ok_or_else(denied)?;
        let book = rt
            .core()
            .capital()
            .allocation_for_strategy(strategy)
            .ok_or_else(denied)?;
        let grant = rt.core().capital().confirmed_grant().ok_or_else(denied)?;
        if !cap.risk_select
            || !cap.covers(grant)
            || !grant.contains_time(at_ms)
            || req.str_field("grant_id")? != cap.grant.grant_id
            || req.uint_field::<u64>("grant_generation")? != cap.grant.generation
            || !capital::scoped_allocation(rt, cap, &book.allocation_id)
            || !matches!(action, "RISK_STATUS" | "RISK_SELECT")
        {
            return Err(denied());
        }
    }
    let durable = rt.journal.durable_prefix();
    if action == "RISK_STATUS" {
        if let Some(original) = req.get("reviewed_command") {
            if cap.is_some() || principal != "private-operator" {
                return Err(denied());
            }
            let stored = rt.core().risk_receipt(original.str_field("command_id")?);
            return reviewed_status(scope, original, stored, durable);
        }
        let sync = if p.watch.is_some() || p.blocked || rt.config.has_manual_book() {
            p.account_sync_reason(rt)
        } else { None };
        let mut out = p.limits.risk_status(&p.fence, target.as_ref(), durable, now, sync)
            .set(
                "responsibilities",
                responsibility::view_with(rt, target.as_ref(), None, p),
            )
            .set("scope", Json::str(scope))
            .set(
                "policy",
                p.limits
                    .books
                    .get(scope)
                    .map(|b| b.view(durable, now.start))
                    .unwrap_or(Json::Null),
            )
            .set("revision", Json::int(revision(rt, &key) as i64))
            .set(
                "delegation_revision",
                Json::int(revision(rt, &grant_key) as i64),
            );
        if cap.is_none() {
            if principal == "private-operator"
                && target.is_some()
                && !p.limits.books.contains_key(scope)
                && revision(rt, &key) == 0
                && out.str_field("risk_increase") == Ok("REQUIRES_ORDER_CHECKS")
                && !p.blocked
                && now.sequence <= durable
            {
                if let Some(candidate) = req.get("initial_limit") {
                    let preview = (|| -> Result<Json> {
                        let mut state = State::default();
                        state.policy.set(candidate.str_field("metric")?, candidate.str_field("value")?, false)?;
                        let b = evaluated_book(rt, p, scope, target, state, now, req)?;
                        Ok(Json::Bool(b.latest.ok_or_else(invalid)?.breach.is_some()))
                    })();
                    out = out.set("initial_trigger", preview.unwrap_or(Json::Null));
                }
            }
            out = out
                .set("observer", p.status(rt))
                .set("evidence_sequence", Json::int(now.sequence as i64))
                .set("day", Json::int(day(now.wall)))
                .set(
                    "transfer_cuts",
                    Json::array(
                        rt.core()
                            .transfer_cuts()
                            .map(|(id, (qty, n, t))| {
                                Json::object()
                                    .set("asset", Json::str(id.as_str()))
                                    .set("quantity", amount(*qty))
                                    .set("count", Json::int(*n as i64))
                                    .set("at_ns", Json::int(*t))
                            })
                            .collect(),
                    ),
                );
        }
        return Ok(out);
    }
    let id = req.str_field("command_id")?;
    let why = req.str_field("reason")?;
    if id.is_empty()
        || id.len() > 128
        || why.trim().is_empty()
        || why.len() > 512
        || req.canonical_bytes().len() > 8192
    {
        return Err(invalid());
    }
    let digest = command_digest(principal, cap.is_none(), req);
    if let Some(existing) = receipt(rt, id, digest)? {
        return Ok(existing);
    }
    let expected = req.uint_field::<u64>("expected_revision")?;
    if expected > durable || journal_admission_blocked(rt) || p.blocked {
        return Err(EconError::Unsupported("RISK_AWAITING_DURABILITY"));
    }
    if live_strategy {
        let strategy = target.as_ref().ok_or_else(denied)?;
        let grant = rt.core().capital().grant().ok_or_else(denied)?;
        if capital::live_desk_binding(rt) != Some(grant.credential_binding)
            || !rt.economic_restore_complete || !p.restart_matched(rt)
            || rt.core().pending_capital_receipt().is_some() || now.sequence > durable
            || action == "RISK_RESUME" && (!capital::personal_ready(rt)
                || p.fence.scope_restriction(None, false, now.start, now.generation).is_some())
            || rt.core().capital().allocation_for_strategy(strategy).is_none_or(|a| a.revolving.is_none())
            || req.str_field("grant_id")? != grant.grant.grant_id
            || req.uint_field::<u64>("grant_generation")? != grant.grant.generation
            || req.uint_field::<u64>("financial_revision")? != rt.core().financial_revision()
        {
            return Err(denied());
        }
    }
    let cmd = Some((id, digest));
    match action {
        "RISK_DELEGATE" | "RISK_REVOKE" if cap.is_none() => {
            let strategy = target.as_ref().ok_or_else(denied)?;
            let mut after = Json::object().set("active", Json::Bool(action == "RISK_DELEGATE"));
            if action == "RISK_DELEGATE" {
                crate::credentials::capital_access::require_delegable_source(&rt.config)?;
                let allocation = rt
                    .core()
                    .capital()
                    .allocation_for_strategy(strategy)
                    .ok_or_else(denied)?;
                let grant = rt.core().capital().confirmed_grant().ok_or_else(denied)?;
                let expires = req.uint_field::<u64>("expires_at_ms")?;
                if grant.desk_source.is_some()
                    || expires <= at_ms
                    || grant.expires_at_ms.is_none_or(|end| expires > end)
                    || req.str_field("task_id")? != allocation.task_id
                    || req.str_field("principal")? != grant.principal
                    || req.str_field("grant_id")? != grant.grant.grant_id
                    || req.uint_field::<u64>("grant_generation")? != grant.grant.generation
                {
                    return Err(denied());
                }
                check_bounds(req, req.str_field("metric")?, req.str_field("min")?)?;
                for f in [
                    "principal",
                    "task_id",
                    "grant_id",
                    "grant_generation",
                    "expires_at_ms",
                    "metric",
                    "min",
                    "max",
                ] {
                    after = after.set(f, req.get(f).ok_or_else(invalid)?.clone());
                }
            }
            post(rt, &grant_key, expected, principal, why, cmd, after)?;
        }
        "RISK_CLEAR_CONFLICT" if cap.is_none() && scope == GLOBAL => {
            let w = p.watch.as_ref().ok_or_else(denied)?;
            if !p.fence.conflict
                || w.outcome != "MATCHED"
                || !w.verified.is_some_and(|cut| cut.matches(now, w.ttl))
                || durable < rt.core().evidence_sequence()
                || rt.core().has_unresolved_settlement()
            {
                return Err(denied());
            }
            let seq = post(
                rt,
                ACCOUNT,
                expected,
                principal,
                why,
                cmd,
                Json::object()
                    .set("latched", Json::Bool(false))
                    .set("cut", Json::int(now.sequence as i64)),
            )?;
            p.release = Some(seq);
        }
        "RISK_SET" | "RISK_SELECT" | "RISK_DISABLE" | "RISK_RESUME" | "RISK_VERIFY_BASIS" => {
            if action == "RISK_SELECT" {
                let cap = cap.ok_or_else(denied)?;
                let row = rt.core().risk_record(&grant_key).ok_or_else(denied)?;
                let d = row.get("value").ok_or_else(denied)?;
                if row.uint_field::<u64>("sequence")? > durable
                    || row.uint_field::<u64>("sequence")?
                        != req.uint_field::<u64>("delegation_revision")?
                    || !d.bool_field("active")?
                    || d.str_field("principal")? != principal
                    || d.str_field("task_id")? != cap.task_id
                    || d.str_field("grant_id")? != cap.grant.grant_id
                    || d.uint_field::<u64>("grant_generation")? != cap.grant.generation
                    || d.uint_field::<u64>("expires_at_ms")? <= at_ms
                {
                    return Err(denied());
                }
                check_bounds(d, req.str_field("metric")?, req.str_field("value")?)?;
            }
            if target
                .as_ref()
                .is_some_and(|s| rt.core().ledger().strategy(s).is_none())
            {
                return Err(denied());
            }
            let mut state = p
                .limits
                .books
                .get(scope)
                .map(|b| b.state.clone())
                .unwrap_or_default();
            match action {
                "RISK_VERIFY_BASIS" => {
                    if cap.is_some()
                        || !rt.economic_restore_complete
                        || state.basis.is_none()
                        || now.sequence > durable
                        || req.uint_field::<u64>("evidence_sequence")? != now.sequence
                        || rt.core().has_unresolved_settlement()
                        || rt.core().has_pending_prediction_redemptions()
                        || p.fence.conflict
                        || p.watch.as_ref().is_some_and(|w| {
                            w.outcome != "MATCHED"
                                || !w.verified.is_some_and(|c| c.matches(now, w.ttl))
                        })
                    {
                        return Err(denied());
                    }
                    let evidence = Digest::parse_hex(req.str_field("evidence_sha256")?)?;
                    if evidence == Digest::ZERO {
                        return Err(invalid());
                    }
                    let mut changed = false;
                    if let Some(rows) = req.config_array("transfers")? {
                        if target.is_some() {
                            return Err(denied());
                        }
                        for row in rows {
                            let id = AssetId::new(row.str_field("asset")?)?;
                            let actual = rt
                                .core()
                                .transfer_cuts()
                                .find(|(a, _)| *a == &id)
                                .ok_or_else(invalid)?
                                .1;
                            if id == rt.core().config().quote
                                && cash(row, "value_delta")?
                                    != actual.0.checked_sub(
                                        state.movements.get(&id).copied().unwrap_or_default().0,
                                    )?
                            {
                                return Err(invalid());
                            }
                            state.attest_flow(row, *actual)?;
                            changed = true;
                        }
                    }
                    if req.get("day_open").is_some() {
                        let b = state.basis.as_mut().ok_or_else(invalid)?;
                        if day(now.wall) <= day(b.last)
                            || req.int_field("day")? != day(now.wall)
                            || p.limits.books.get(scope).is_none_or(|b| b.latest.is_some())
                        {
                            return Err(invalid());
                        }
                        let open = cash(req, "day_open")?;
                        if !open.is_positive() {
                            return Err(invalid());
                        }
                        b.day_open = open;
                        b.last = now.wall;
                        changed = true;
                    }
                    if !changed {
                        return Err(invalid());
                    }
                    // Attestation and unlocking must be separate durable commands.
                    if state.latched.is_none() {
                        state.latched = Some("RECONCILED_BASIS".into());
                    }
                }
                "RISK_DISABLE" => match req.str_field("metric")? {
                    "daily_loss" => state.policy.daily = None,
                    "drawdown_bps" => state.policy.drawdown = None,
                    _ => return Err(invalid()),
                },
                "RISK_RESUME" => {}
                _ => {
                    let prior = state.policy.clone();
                    state.policy.set(req.str_field("metric")?, req.str_field("value")?, cap.is_some())?;
                    if live_strategy && state.policy == prior {
                        return Err(invalid());
                    }
                }
            }
            let mut b = evaluated_book(rt, p, scope, target, state, now, req)?;
            if action == "RISK_RESUME" {
                if b.state.latched.is_none()
                    || b.latest.is_none_or(|r| r.breach.is_some())
                    || p.fence.conflict
                    || rt.core().has_unresolved_settlement()
                    || rt.core().has_pending_prediction_redemptions()
                    || durable < rt.core().evidence_sequence()
                    || p.watch.as_ref().is_some_and(|w| {
                        w.outcome != "MATCHED" || !w.verified.is_some_and(|c| c.matches(now, w.ttl))
                    })
                {
                    return Err(denied());
                }
                b.state.latched = None;
            }
            b.latest.ok_or_else(invalid)?;
            let mut state = b.recorded();
            if action == "RISK_VERIFY_BASIS" {
                state = state.set("verified_basis", req.clone());
            }
            let seq = post(rt, &key, expected, principal, why, cmd, state)?;
            b.sequence = seq;
            b.armed_at = seq;
            p.limits.books.insert(scope.into(), b);
            if p.limits.rebuild(rt, p.watch.as_ref(), None, now).is_err() {
                p.blocked = true;
                p.fence.conflict = true;
            }
            p.limits.apply(&mut p.fence, rt);
            rt.gateway.set_risk_fence(p.fence.clone());
        }
        _ => return Err(denied()),
    }
    receipt(rt, id, digest)?.ok_or_else(invalid)
}
pub(in crate::service) fn command(
    rt: &mut Runtime,
    principal: &str,
    cap: Option<&Capability>,
    req: &Json,
) -> Result<Json> {
    let mut p = std::mem::take(&mut rt.protection);
    let reply = control(rt, &mut p, principal, cap, req);
    rt.protection = p;
    if rt.core().pending_event_count() > 0 {
        flush_core_events(rt);
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reviewed_risk_status_matches_only_the_exact_private_strategy_command() {
        let scope = "strategy:A";
        let original = Json::object()
            .set("action", Json::str("RISK_SET"))
            .set("scope", Json::str(scope))
            .set("command_id", Json::str("set-1"))
            .set("value", Json::str("10"));
        let stored = Json::object()
            .set("scope", Json::str("loss/strategy:A"))
            .set("sequence", Json::int(9))
            .set("after", Json::str("private"))
            .set("request", Json::str(command_digest("private-operator", true, &original).hex()));
        let lookup = |row: &Json, n| reviewed_status(scope, &original, Some(row), n).unwrap();
        assert_eq!(lookup(&stored, 8).str_field("status"), Ok("AWAITING_JOURNAL"));
        let ack = lookup(&stored, 9);
        assert_eq!(ack.str_field("status"), Ok("DURABLE"));
        assert!(ack.get("receipt").unwrap().get("after").is_none());
        for digest in [
            command_digest("local-operator", true, &original),
            command_digest("private-operator", false, &original),
            command_digest("private-operator", true, &original.clone().set("value", Json::str("9"))),
        ] {
            let row = stored.clone().set("request", Json::str(digest.hex()));
            assert_eq!(lookup(&row, 9).str_field("status"), Ok("UNKNOWN"));
            assert!(lookup(&row, 9).get("receipt").is_none());
        }
        assert!(reviewed_status("strategy:B", &original, Some(&stored), 9).is_err());
        assert_eq!(reviewed_status(scope, &original, None, 9).unwrap().str_field("status"), Ok("UNKNOWN"));
    }
    fn n(a: i64) -> Cash {
        Cash::from_raw(a as i128 * ONE)
    }
    #[test]
    fn utc_account_return_uses_nav_and_never_counts_investor_cash_as_profit() {
        let mut b = Book { valid: true, ..Default::default() };
        let at = |wall| Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: 1, wall };
        let rate = |b: &Book| b.day_return_bps(b.latest.unwrap(), 1);
        b.exposure.cash = n(10_000);
        b.observe(at(DAY - 1)).unwrap();
        assert_eq!(rate(&b), None);
        b.exposure.cash = n(10_060);
        b.observe(at(DAY)).unwrap();
        assert_eq!(rate(&b), Some(60));
        b.exposure.cash = n(20_120);
        b.exposure.flow = n(10_060);
        b.observe(at(DAY + 1)).unwrap();
        assert_eq!(rate(&b), Some(60));
        b.exposure.cash = n(19_920);
        b.observe(at(DAY + 2)).unwrap();
        assert_eq!(rate(&b), Some(-40));
        b.valid = false;
        assert_eq!(rate(&b), None);
        b.valid = true;
        b.observe(at(3 * DAY)).unwrap();
        assert_eq!(rate(&b), None);
    }

    #[test]
    fn manual_flow_counts_each_net_transfer_once_even_on_ack_and_rebuild() {
        let a = StrategyId::new("A").unwrap();
        let b = StrategyId::new("B").unwrap();
        let mut cache = Inventory::default();
        cache.flow(&a, n(300)).unwrap();
        cache.flow(&a, n(300)).unwrap();
        assert_eq!(cache.manual_flow, n(-300));
        cache.flow(&a, n(250)).unwrap();
        cache.flow(&b, n(50)).unwrap();
        assert_eq!(cache.manual_flow, n(-300));
        cache.flow(&a, n(-100)).unwrap();
        cache.flow(&b, n(0)).unwrap();
        assert_eq!(cache.manual_flow, n(100));
        let mut restored = Inventory::default();
        restored.flow(&a, n(-100)).unwrap();
        restored.flow(&b, n(0)).unwrap();
        assert_eq!(restored.manual_flow, cache.manual_flow);
    }

    #[test]
    fn total_loss_is_a_real_breach_and_verified_deposits_cannot_reset_it() {
        let mut book = Book { valid: true, owner: Some(StrategyId::new("A").unwrap()), ..Default::default() };
        let at = |wall| Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: wall, wall };
        book.state.policy.set("daily_loss", "10", false).unwrap();
        book.exposure.cash = n(100);
        book.exposure.flow = n(100);
        book.observe(at(1)).unwrap();
        book.exposure.cash = n(120);
        book.observe(at(2)).unwrap();
        let peak = book.state.basis.as_ref().unwrap().peak;
        book.exposure.cash = n(0);
        book.exposure.verified_exit_cash = true;
        book.observe(at(3)).unwrap();
        let closed = book.state.json();
        assert_eq!(closed.bool_field("total_loss"), Ok(true));
        for day in [0, 2 * DAY] {
            book.state = State::from(&closed).unwrap();
            book.exposure.cash = n(0);
            book.exposure.flow = n(100);
            book.observe(at(day + 4)).unwrap();
            let expected = if day == 0 { n(100) } else { n(0) };
            assert_eq!(book.latest.unwrap().daily, expected);
            assert_eq!(book.latest.unwrap().drawdown, 10000);
            assert_eq!(book.latest.unwrap().nav, n(0));
            assert_eq!(book.state.latched.as_deref(), Some("DAILY_LOSS"));
            book.exposure.cash = n(50);
            book.exposure.flow = n(150);
            book.exposure.verified_exit_cash = false;
            assert!(book.observe(at(day + 5)).is_err());
            book.exposure.verified_exit_cash = true;
            book.observe(at(day + 6)).unwrap();
            assert_eq!(book.latest.unwrap().daily, expected);
            assert_eq!(book.latest.unwrap().nav, n(1));
            assert_eq!(book.state.basis.as_ref().unwrap().peak, peak);
            assert_eq!(book.state.latched.as_deref(), Some("DAILY_LOSS"));
            assert!(book.state.closed_flow.is_none());
        }
    }

    #[test]
    fn verified_exit_retains_loss_and_requires_matching_net_inflow_after_restart() {
        let mut book = Book { valid: true, owner: Some(StrategyId::new("A").unwrap()), ..Default::default() };
        let at = |wall| Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: wall, wall };
        book.state.policy.set("daily_loss", "500", false).unwrap();
        book.exposure.cash = n(3000);
        book.exposure.flow = n(3000);
        book.observe(at(1)).unwrap();
        book.exposure.cash = n(0);
        book.exposure.flow = n(500);
        assert!(book.observe(at(2)).is_err());
        book.exposure.verified_exit_cash = true;
        book.observe(at(3)).unwrap();
        let closed = book.latest.unwrap();
        assert_eq!(closed.daily, n(500));
        assert_eq!(closed.equity, n(0));
        assert_eq!(closed.drawdown, 1666);
        assert_eq!(book.state.latched.as_deref(), Some("DAILY_LOSS"));
        let checkpoint = book.state.json();
        assert!(State::from(&checkpoint.clone().set("closed_flow", amount(n(3000)))).is_err());
        for day in [0, 2 * DAY] {
            book.latest = None;
            book.state = State::from(&checkpoint).unwrap();
            book.exposure.cash = n(0);
            book.exposure.flow = n(500);
            book.observe(at(day + 4)).unwrap();
            book.exposure.cash = n(1000);
            book.exposure.flow = n(1000);
            assert!(book.observe(at(day + 5)).is_err());
            book.exposure.flow = n(1500);
            book.observe(at(day + 6)).unwrap();
            let reopened = book.latest.unwrap();
            assert_eq!(reopened.daily, if day == 0 { n(500) } else { n(0) });
            assert_eq!(reopened.drawdown, closed.drawdown);
            assert_eq!(reopened.nav, closed.nav);
            assert_eq!(book.state.latched.as_deref(), Some("DAILY_LOSS"));
            assert!(book.state.closed_flow.is_none());
        }
    }

    #[test]
    fn drawdown_gate_survives_verified_exit_restart_and_recovery() {
        let fresh = |state| Book {
            valid: true,
            owner: Some(StrategyId::new("A").unwrap()),
            state,
            ..Default::default()
        };
        let at = |wall| Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: wall, wall };
        // At exit the last 2700 is removed from a 3200 deposit after a 4000 peak.
        // Test both sides of the exact 32.5% drawdown boundary.
        for limit in ["3250", "3251"] {
            let mut source = fresh(State::default());
            source.state.policy.set("daily_loss", "501", false).unwrap();
            source.state.policy.set("drawdown_bps", limit, false).unwrap();
            source.exposure.cash = n(3200);
            source.exposure.flow = n(3200);
            source.observe(at(1)).unwrap();
            source.exposure.cash = n(4000);
            source.observe(at(2)).unwrap();
            source.exposure.cash = n(0);
            source.exposure.flow = n(500);
            source.exposure.verified_exit_cash = true;
            source.observe(at(3)).unwrap();
            let locked = limit == "3250";
            let closed = source.latest.unwrap();
            assert_eq!(closed.drawdown, 3250);
            assert_eq!(closed.daily, n(500));
            assert_eq!(source.gate(0, 3).0, locked);
            for offset in [0, 2 * DAY] {
                let mut book = fresh(State::from(&source.state.json()).unwrap());
                // Pending clearance prevents both a dormant mark and re-entry,
                // even if the apparent inflow already matches the cash.
                book.exposure.flow = n(500);
                assert!(book.observe(at(offset + 4)).is_err());
                book.exposure.cash = n(1350);
                book.exposure.flow = n(1850);
                assert!(book.observe(at(offset + 5)).is_err());
                assert!(book.gate(0, offset + 5).0);
                assert_eq!(book.state, source.state);
                book.exposure.verified_exit_cash = true;
                book.observe(at(offset + 6)).unwrap();
                let funded = book.latest.unwrap();
                assert_eq!(funded.nav, closed.nav);
                assert_eq!(funded.drawdown, 3250);
                assert_eq!(funded.daily, if offset == 0 { n(500) } else { n(0) });
                assert_eq!(book.gate(0, offset + 6).0, locked);
                book.exposure.cash = n(2000);
                book.observe(at(offset + 7)).unwrap();
                assert_eq!(book.latest.unwrap().drawdown, 0);
                assert_eq!(book.latest.unwrap().daily, n(0));
                assert_eq!(book.state.latched.as_deref(), locked.then_some("DRAWDOWN"));
                assert_eq!(book.gate(0, offset + 7).0, locked);
            }
        }
    }

    #[test]
    fn full_split_carries_day_loss_peak_and_latch_through_refunding() {
        let mut b = Book { valid: true, owner: Some(StrategyId::new("A").unwrap()), ..Default::default() };
        b.state.policy.set("daily_loss", "5", false).unwrap();
        let at = |wall| Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: wall, wall };
        b.exposure.cash = n(110);
        b.exposure.flow = n(100);
        b.observe(at(1)).unwrap();
        b.exposure.cash = n(120);
        b.observe(at(2)).unwrap();
        b.exposure.cash = n(0);
        b.exposure.flow = n(0);
        assert!(b.observe(at(3)).is_err());
        b.exposure.verified_exit_cash = true;
        b.observe(at(4)).unwrap();
        let closed = b.latest.unwrap();
        assert_eq!(closed.daily, n(10));
        assert_eq!(b.state.latched.as_deref(), Some("DAILY_LOSS"));
        b.state = State::from(&b.state.json()).unwrap();
        b.exposure.cash = n(50);
        b.exposure.flow = n(50);
        b.observe(at(5)).unwrap();
        let funded = b.latest.unwrap();
        assert_eq!(funded.daily, closed.daily);
        assert_eq!(funded.drawdown, closed.drawdown);
        assert_eq!(b.state.latched.as_deref(), Some("DAILY_LOSS"));
        b.exposure.cash = n(0);
        b.exposure.flow = n(0);
        b.observe(at(6)).unwrap();
        b.latest = None;
        b.observe(at(2*DAY)).unwrap();
        assert_eq!(b.latest.unwrap().daily, n(0));
        assert_eq!(b.state.latched.as_deref(), Some("DAILY_LOSS"));
    }

    #[test]
    fn daily_limit_survives_rebound_replay_disable_and_rollover() {
        let mut s = State::default();
        s.policy.set("daily_loss", "300", false).unwrap();
        s.observe(n(10000), n(0), 11).unwrap();
        assert_eq!(s.observe(n(9950), n(0), 12).unwrap().breach, None);
        assert_eq!(
            s.observe(n(9700), n(0), 13).unwrap().breach,
            Some("DAILY_LOSS")
        );
        let mut s = State::from(&s.json()).unwrap();
        s.policy = Policy::default();
        assert!(s.observe(n(10300), n(0), 12).is_err());
        assert_eq!(s.observe(n(10500), n(0), DAY - OFFSET).unwrap().daily, n(0));
        assert_eq!(s.latched.as_deref(), Some("DAILY_LOSS"));
    }
    #[test]
    fn deposits_withdrawals_margin_and_fee_marking() {
        let mut s = State::default();
        s.policy.set("drawdown_bps", "1000", false).unwrap();
        s.observe(n(10000), n(0), 1).unwrap();
        let deposit = s.observe(n(20000), n(10000), 2).unwrap();
        assert_eq!((deposit.nav, deposit.daily), (n(1), n(0)));
        let debit = s.observe(n(15000), n(5000), 3).unwrap();
        assert_eq!((debit.drawdown, debit.daily), (0, n(0)));
        let loss = s.observe(n(13500), n(5000), 4).unwrap();
        assert_eq!(
            (loss.drawdown, loss.daily, loss.breach),
            (1000, n(1500), Some("DRAWDOWN"))
        );
        assert!(s.observe(n(20000), n(5000), 5).unwrap().breach.is_none());
        assert_eq!(s.latched.as_deref(), Some("DRAWDOWN"));
    }
    #[test]
    fn operator_and_scoped_selection() {
        let mut s = State::default();
        let g = Json::object()
            .set("metric", Json::str("daily_loss"))
            .set("min", Json::str("100"))
            .set("max", Json::str("300"));
        assert!(check_bounds(&g, "daily_loss", "300").is_ok());
        for v in ["0", "-2", "99", "300.00000001"] {
            assert!(check_bounds(&g, "daily_loss", v).is_err());
        }
        assert!(check_bounds(&g, "drawdown_bps", "250").is_err());
        s.observe(n(10000), n(0), 1).unwrap();
        s.policy.set("daily_loss", "300", true).unwrap();
        assert!(s.observe(n(9750), n(0), 2).unwrap().breach.is_none());
        s.policy.set("daily_loss", "250", true).unwrap();
        assert!(s.policy.set("daily_loss", "300", true).is_err());
        assert!(s.observe(n(9750), n(0), 2).unwrap().breach.is_some());
        s.policy.set("daily_loss", "320", false).unwrap();
        assert!(s.latched.is_some());
    }
    #[test]
    fn l11_expiry_keeps_the_full_clock_domain_across_policy_restore() {
        let mut policy = State::default();
        policy.policy.set("daily_loss", "5", false).unwrap();
        for restored in [false, true] {
            let mut book = Book {
                state: State::from(&policy.json()).unwrap(),
                ..Default::default()
            };
            assert_eq!(book.gate(0, 1), (true, None));
            book.valid = true;
            book.exposure.cash = n(100);
            assert_eq!(book.gate(0, 1), (true, None));
            let at = Cut { registered: 0, epoch: 1, generation: 1, sequence: 1, start: 1, wall: 1 };
            book.observe(at).unwrap();
            assert_eq!(book.gate(0, i64::MAX), (false, None));
            book.armed_at = 1;
            assert_eq!(book.gate(0, 1), (true, None));
            if !restored {
                policy = book.state.clone();
            }
            for until in [i64::MAX, i64::MAX - 1] {
                book.exposure.perp_deadline = Some(until);
                assert_eq!(book.gate(1, until - 1), (false, Some(until)));
                assert_eq!(book.gate(1, until), (true, None));
            }
            for (name, expiry) in [("A", i64::MAX), ("B", 17)] {
                let id = InstrumentId::new(name).unwrap();
                book.exposure.amounts.insert(id.clone(), n(1));
                assert_eq!(book.gate(1, 1), (true, None));
                book.exposure.marks.insert(id.clone(), (n(10), expiry));
                book.exposure.expirations.insert((expiry, id));
                book.exposure.priced = book.exposure.priced.checked_add(n(10)).unwrap();
                book.exposure.perp_deadline = None;
                assert_eq!(book.gate(1, expiry - 1), (false, Some(expiry)));
                assert_eq!(book.gate(1, expiry), (true, None));
            }
            book.exposure.perp_deadline = Some(11);
            assert_eq!(book.gate(1, 10), (false, Some(11)));
            assert_eq!(book.gate(1, 11), (true, None));
            book.exposure.perp_deadline = Some(i64::MAX);
            assert_eq!(book.gate(1, 16), (false, Some(17)));
        }
    }

    #[test]
    fn missing_mark_is_unknown_and_scoped() {
        let mut b = Book::default();
        b.state.policy.set("daily_loss", "5", false).unwrap();
        b.exposure.cash = n(100);
        let id = InstrumentId::new("X").unwrap();
        b.exposure.amounts.insert(id.clone(), n(1));
        let t = Cut {
            registered: 0,
            epoch: 1,
            generation: 1,
            sequence: 1,
            start: 1,
            wall: 1,
        };
        b.valid = true;
        assert!(b.observe(t).is_err());
        assert!(b.blocked(0));
        assert!(b.latest.is_none());
        b.exposure.marks.insert(id.clone(), (n(10), 5));
        b.exposure.priced = n(10);
        b.exposure.expirations.insert((5, id));
        b.observe(t).unwrap();
        assert_eq!(b.latest.unwrap().equity, n(110));
        assert!(!b.blocked(0));
        assert_eq!(b.gate(0, 4), (false, Some(5)));
        assert_eq!(b.gate(0, 5), (true, None));
        let expired = b.view(0, 5);
        assert_eq!(expired.bool_field("loss_latched"), Ok(false));
        assert_eq!(expired.bool_field("valuation_fresh"), Ok(false));
        assert_eq!(expired.bool_field("restricted"), Ok(true));
        assert_eq!(b.view(0, 4).bool_field("valuation_fresh"), Ok(true));
        let mut limits = Limits::default();
        let strategy = StrategyId::new("A").unwrap();
        let mut fence = Fence::default();
        fence.mark_until = Some(5);
        limits.books.insert(GLOBAL.into(), b);
        let status = limits.risk_status(&fence, Some(&strategy), 0, Cut { start: 5, ..t }, None);
        assert_eq!(status.bool_field("account_restricted"), Ok(true));
        assert_eq!(status.bool_field("account_loss_latched"), Ok(false));
        assert_eq!(status.bool_field("account_valuation_fresh"), Ok(false));
        assert_eq!(status.str_field("risk_increase_reason"), Ok("ACCOUNT_MARK_EXPIRED"));
        assert_eq!(status.str_field("risk_increase"), Ok("BLOCKED"));
        let fresh = limits.risk_status(&fence, Some(&strategy), 0, t, None);
        assert_eq!(fresh.str_field("risk_increase"), Ok("REQUIRES_ORDER_CHECKS"));
        fence.strategy_expiry.insert(strategy.clone(), 1);
        let scoped = limits.risk_status(&fence, Some(&strategy), 0, t, None);
        assert_eq!(scoped.bool_field("account_restricted"), Ok(false));
        assert_eq!(scoped.str_field("risk_increase_reason"), Ok("STRATEGY_MARK_EXPIRED"));
        limits.books.get_mut(GLOBAL).unwrap().state.latched = Some("DAILY_LOSS".into());
        let locked = limits.risk_status(&fence, Some(&strategy), 0, t, None);
        assert_eq!(locked.bool_field("account_loss_latched"), Ok(true));
        assert_eq!(locked.bool_field("account_valuation_fresh"), Ok(true));
        assert_eq!(locked.str_field("risk_increase_reason"), Ok("ACCOUNT_LOSS_PROTECTION"));
        let mut b = limits.books.remove(GLOBAL).unwrap();
        b.state.latched = None;
        assert!(b.observe(Cut { start: 5, ..t }).is_err());
        assert!(b.blocked(0));
    }
}

#[cfg(test)]
mod second_review {
    use super::*;
    #[test]
    fn stats_history_does_not_swallow_policy_and_explicit_disable_survives() {
        let mut state = State::default();
        state
            .observe(Cash::parse("10000").unwrap(), Cash::ZERO, 1)
            .unwrap();
        let mut policy = Policy::default();
        policy.set("daily_loss", "300", false).unwrap();
        let mut restored = State::from(&state.json()).unwrap();
        assert!(restored.seed_once(policy.clone()).unwrap());
        assert!(restored
            .observe(Cash::parse("9600").unwrap(), Cash::ZERO, 2)
            .unwrap()
            .breach
            .is_some());
        restored.explicitly_set = true;
        restored.policy = Policy::default();
        let mut restored = State::from(&restored.json()).unwrap();
        assert!(!restored.seed_once(policy.clone()).unwrap());
        assert!(!restored.policy.enabled());
        assert!(restored.latched.is_some());
        policy.set("daily_loss", "1000", false).unwrap();
        assert!(restored.seed_once(policy).is_err());
    }
    #[test]
    fn split_journal_cut_cannot_reopen_after_midnight() {
        let mut book = Book {
            sequence: 5,
            ..Default::default()
        };
        book.state.policy.set("daily_loss", "300", false).unwrap();
        assert!(!book.recover_missing_cut(6, 7));
        assert!(book.recover_missing_cut(8, 7));
        assert_eq!(
            book.state.latched.as_deref(),
            Some("INCOMPLETE_RISK_PREFIX")
        );
        assert!(book.blocked(999));
    }
    #[test]
    fn zero_transfer_attestation_requires_unchanged_quantity_and_value() {
        let mut s = State::default();
        let record = Json::object()
            .set("asset", Json::str("USDT"))
            .set("quantity", Json::str("0"))
            .set("count", Json::int(1))
            .set("at_ns", Json::int(1))
            .set("value_delta", Json::str("0"));
        let actual = (Cash::ZERO, 1, 1);
        assert!(s
            .attest_flow(&record.clone().set("value_delta", Json::str("1")), actual)
            .is_err());
        assert!(s
            .attest_flow(
                &record.clone().set("quantity", Json::str("1")),
                (Cash::parse("1").unwrap(), 1, 1)
            )
            .is_err());
        s.attest_flow(&record, actual).unwrap();
        assert!(s.attest_flow(&record, actual).is_err());
        assert_eq!(s, State::from(&s.json()).unwrap());
    }
    #[test]
    fn delayed_withdrawal_needs_historical_units_before_repricing() {
        let mut state = State::default();
        state.policy.set("drawdown_bps", "1500", false).unwrap();
        let n = |v| Cash::parse(v).unwrap();
        state.observe(n("10000"), Cash::ZERO, 1).unwrap();
        let req = Json::object().set("adjusted_units", Json::str("5000"));
        assert!(state.attest_units(&req, n("-5000")).is_err());
        assert!(state
            .attest_units(
                &req.clone().set("high_water", Json::str("0.95")),
                n("-5000")
            )
            .is_err());
        state
            .attest_units(&req.set("high_water", Json::str("1")), n("-5000"))
            .unwrap();
        let view = state.observe(n("4000"), n("-5000"), 2).unwrap();
        assert_eq!(view.daily, n("1000"));
        assert_eq!(view.drawdown, 2000);
        assert_eq!(state.latched.as_deref(), Some("DRAWDOWN"));
    }
    #[test]
    fn mark_updates_are_scoped_and_cannot_revive_expired_requests() {
        let mut f = Fence::default();
        let s = StrategyId::new("ema").unwrap();
        let t = StrategyId::new("other").unwrap();
        assert!(!f.set_mark(Some(&s), false, Some(10), 1));
        assert!(f.set_mark(Some(&t), true, None, 1));
        assert!(!f.set_mark(Some(&s), false, Some(20), 2));
        assert!(f.set_mark(Some(&s), false, Some(40), 20));
        assert!(f.strategies.contains(&t));
        assert!(f.set_mark(None, true, None, 25));
        assert!(f.set_mark(Some(&s), true, None, 26));
        assert!(f.loss && f.strategies.contains(&s));
        assert!(!f.strategy_expiry.contains_key(&s));
    }
    #[test]
    fn expired_mark_at_rollover_requires_verified_basis() {
        let mut b = Book {
            valid: true,
            ..Default::default()
        };
        b.state.policy.set("daily_loss", "300", false).unwrap();
        b.exposure.cash = Cash::parse("10000").unwrap();
        let mut cut = Cut {
            registered: 0,
            epoch: 1,
            generation: 1,
            sequence: 1,
            start: 1,
            wall: DAY - OFFSET - 2,
        };
        b.observe(cut).unwrap();
        b.valid = false;
        cut.wall += 1;
        assert!(b.observe(cut).is_err());
        b.valid = true;
        cut.wall += 2;
        b.exposure.cash = Cash::parse("9700").unwrap();
        assert!(b.observe(cut).is_err());
        assert!(b.blocked(999));
        assert!(b.require_mark_review(true));
        assert!(!b.require_mark_review(true));
        assert_eq!(b.state.latched.as_deref(), Some("UNVERIFIED_MARK_INTERVAL"));
        let mut s = State::from(&b.state.json()).unwrap();
        let r = Json::object()
            .set("asset", Json::str("BTC"))
            .set("quantity", Json::str("2"))
            .set("count", Json::int(2))
            .set("at_ns", Json::int(100))
            .set("value_delta", Json::str("500"));
        let actual = (Cash::parse("2").unwrap(), 2, 100);
        assert!(s.attest_flow(&r, (actual.0, 3, 100)).is_err());
        s.attest_flow(&r, actual).unwrap();
        assert!(s.attest_flow(&r, actual).is_err());
        assert_eq!(State::from(&s.json()).unwrap(), s);
    }
    #[test]
    fn first_post_midnight_fill_is_not_the_opening_equity() {
        let mut b = Book {
            valid: true,
            ..Default::default()
        };
        let mut moment = Cut {
            registered: 0,
            epoch: 1,
            generation: 1,
            sequence: 1,
            start: 50,
            wall: DAY - OFFSET - 1,
        };
        b.state.policy.set("daily_loss", "300", false).unwrap();
        b.exposure.cash = Cash::parse("10000").unwrap();
        b.observe(moment).unwrap();
        moment.wall += 2;
        b.exposure.cash = Cash::parse("9700").unwrap();
        b.observe(moment).unwrap();
        assert_eq!(b.state.latched.as_deref(), Some("DAILY_LOSS"));
        assert_eq!(b.latest.unwrap().daily, Cash::parse("300").unwrap());
    }
}
