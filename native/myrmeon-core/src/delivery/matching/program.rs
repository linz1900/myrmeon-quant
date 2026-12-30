//! A binding consumes only its own visible book. The native IR determines
//! the side and size. Session admission owns cash and shared liquidity.
use super::*;
use crate::strategy::CashIntent;
use crate::Mode;
mod fees;
pub mod peer;
use crate::event::MarketCut;
use crate::ids::{ChannelId, LogicalRunId, TriggerKey};
use crate::strategy::{
    AccountView, NativeProgramEngine, Program, RuleAction, StrategyEngine, StrategyInput,
    StrategyManifest, WorkerState,
};

struct Binding {
    strategy: StrategyId,
    listing: InstrumentId,
    engine: NativeProgramEngine,
    program: Digest,
    state: WorkerState,
    delay: i64,
    maximum: Cash,
    warmup: u64,
}

pub(super) struct Programs {
    bindings: Vec<Binding>,
    entry_exit: bool,
    fee_states: Option<Vec<fees::State>>,
    decisions: Vec<Json>,
}

impl Programs {
    pub(super) fn warming_enabled(&self) -> bool {
        self.entry_exit
    }

    pub(super) fn read(doc: &Json, account: &DeliveryBook) -> Result<Self> {
        let delayed = doc.str_field("schema")? == "local-covered-program/3";
        let entry_exit = delayed || doc.str_field("schema")? == "local-covered-program/2";
        let rows = doc
            .config_array("bindings")?
            .filter(|v| (1..=32).contains(&v.len()))
            .ok_or(bad("program binding count"))?;
        let mut programs = Self::from_definitions(rows, entry_exit)?;
        if delayed {
            programs.begin_fees();
        }
        for (binding, row) in programs.bindings.iter().zip(rows) {
            let terms = account
                .contract
                .listings
                .get(&binding.listing)
                .ok_or(bad("program listing"))?;
            if account.ledger.strategy(&binding.strategy).is_none()
                || terms.market.base.as_str() != row.str_field("base")?
                || account.contract.quote.as_str() != row.str_field("quote")?
            {
                return Err(bad("program funding or units"));
            }
        }
        Ok(programs)
    }

    fn from_definitions(rows: &[Json], entry_exit: bool) -> Result<Self> {
        let mut bindings = Vec::new();
        let mut keys = BTreeSet::new();
        for row in rows {
            row.config_fields(
                "program binding",
                &[
                    "strategy",
                    "listing",
                    "base",
                    "quote",
                    "fast",
                    "slow",
                    "program",
                    "delay_ns",
                    "max_order_notional",
                    "warmup_samples",
                ],
            )?;
            let warmup = if entry_exit {
                let n = row.uint_field::<u64>("warmup_samples")?;
                if !(1..=1024).contains(&n) {
                    return Err(bad("invalid covered warmup"));
                }
                n
            } else if row.get("warmup_samples").is_some() {
                return Err(bad("unexpected covered warmup"));
            } else {
                0
            };
            let strategy = StrategyId::new(row.str_field("strategy")?)?;
            let listing = InstrumentId::new(row.str_field("listing")?)?;
            let delay = row.int_field("delay_ns")?;
            let maximum = Cash::parse(row.str_field("max_order_notional")?)?;
            if !keys.insert((strategy.clone(), listing.clone()))
                || delay < 0
                || !maximum.is_positive()
                || maximum.to_canonical() != row.str_field("max_order_notional")?
            {
                return Err(bad("program funding, units or risk limits"));
            }
            let rules = Program::from_local_cash(field(row, "program")?)?;
            let max_rules = if entry_exit { 2 } else { 1 };
            if rules.rules.len() > max_rules {
                return Err(bad("covered program rule count"));
            }
            let mut names = BTreeSet::new();
            let mut sides = BTreeSet::new();
            for rule in &rules.rules {
                if entry_exit && (rule.id.trim().is_empty() || !names.insert(&rule.id)) {
                    return Err(bad("missing or duplicate covered rule name"));
                }
                let side = match rule.action {
                    RuleAction::BuyIoc {
                        price_offset_bps: 0,
                        ..
                    } => "BUY",
                    RuleAction::SellAllIoc {
                        price_offset_bps: 0,
                    } => "SELL",
                    RuleAction::NoOrder => continue,
                    _ => return Err(bad("covered rules require the best price")),
                };
                if !sides.insert(side) {
                    return Err(bad("repeated covered order side"));
                }
            }
            let program = rules.digest();
            let mut manifest = StrategyManifest::with_defaults(strategy.as_str())?;
            manifest.artifact_digest = program;
            manifest.warmup_requirements = warmup;
            manifest.mode_compat = vec!["BACKTEST".into(), "PAPER".into()];
            let mut engine =
                NativeProgramEngine::new(rules, row.int_field("fast")?, row.int_field("slow")?)?;
            engine.install(&manifest)?;
            bindings.push(Binding {
                strategy,
                listing,
                engine,
                program,
                state: WorkerState::new("myrmeon-state/1"),
                delay,
                maximum,
                warmup,
            });
        }
        Ok(Self {
            bindings,
            entry_exit,
            fee_states: None,
            decisions: Vec::new(),
        })
    }

    fn observe(
        &mut self,
        mode: Mode,
        cut: Option<&MarketCut>,
        views: &[(usize, AccountView)],
    ) -> Result<Vec<(usize, Vec<CashIntent>)>> {
        let mut proposals = Vec::new();
        for &(slot, account) in views {
            let binding = &mut self.bindings[slot];
            let cut = cut.ok_or(bad("missing program book"))?;
            if binding.listing != cut.instrument
                || !binding.engine.observe_cut(&mut binding.state, cut)?
            {
                return Err(bad("wrong or repeated program input"));
            }
            if binding.state.samples > binding.warmup {
                proposals.push((slot, binding.intents(mode, cut, account)?));
            }
        }
        Ok(proposals)
    }

    pub(super) fn react(
        &mut self,
        session: &mut Session,
        cut: Option<&MarketCut>,
        index: usize,
        mut link: Option<peer::Link<'_>>,
    ) -> Result<()> {
        // A strategy has only one binding on this listing. Distinct strategies
        // see their own balances before competing for shared displayed depth.
        let mut views = Vec::new();
        for (slot, binding) in self.bindings.iter().enumerate() {
            if cut.is_some_and(|c| c.instrument == binding.listing) {
                views.push((slot, binding.view(session)?));
            }
        }
        let mode = session.account.contract.mode;
        let proposals = match link.as_mut() {
            Some(channel) => channel.propose(self, mode, cut, index, session.now, &views)?,
            None => self.observe(mode, cut, &views)?,
        };
        let first = self.decisions.len();
        if first + proposals.len() > 512 {
            return Err(bad("covered decision limit"));
        }
        for (slot, intents) in proposals {
            let decision = self.bindings[slot].admit(
                session,
                cut.ok_or(bad("decision without a book"))?,
                index,
                slot,
                &intents,
            )?;
            if decision.str_field("status")? == "QUEUED" {
                self.remember_order(slot, index + 1)?;
            }
            self.decisions.push(decision);
        }
        if let Some(link) = link {
            link.receipt(self, first)?;
        }
        Ok(())
    }

    pub(super) fn report(&self, result: Json) -> Json {
        let workers = self
            .bindings
            .iter()
            .map(|a| {
                let mut worker = a.identity();
                if self.entry_exit {
                    worker = worker.set(
                        "warmup_remaining",
                        Json::int(a.warmup.saturating_sub(a.state.samples) as i64),
                    );
                }
                worker
                    .set("samples", Json::int(a.state.samples as i64))
                    .set("accepted_cursor", Json::int(a.state.accepted_cursor as i64))
                    .set("state_sha256", Json::str(a.state.digest().hex()))
            })
            .collect();
        self.with_fees(result)
            .set(
                "schema",
                Json::str(if self.fee_states.is_some() {
                    "local-covered-program-result/3"
                } else if self.entry_exit {
                    "local-covered-program-result/2"
                } else {
                    "local-covered-program-result/1"
                }),
            )
            .set("workers", Json::array(workers))
            .set("decisions", Json::array(self.decisions.clone()))
    }
}

impl Binding {
    fn identity(&self) -> Json {
        Json::object()
            .set("strategy", Json::str(self.strategy.as_str()))
            .set("listing", Json::str(self.listing.as_str()))
            .set("program_sha256", Json::str(self.program.hex()))
    }

    fn view(&self, s: &Session) -> Result<AccountView> {
        let contract = &s.account.contract;
        let market = &contract.listings[&self.listing].market;
        let assets = &s
            .account
            .ledger
            .strategy(&self.strategy)
            .ok_or(bad("program owner"))?
            .assets;
        // A sale still in the queue consumes inventory but has not traded.
        // Fills change economic exposure immediately, on both currency legs.
        let queued = s
            .orders
            .values()
            .filter(|o| {
                o.strategy == self.strategy
                    && o.pay == market.base
                    && matches!(o.status, Status::Queued)
            })
            .try_fold(Cash::ZERO, |total, o| total.checked_add(o.reserved))?;
        let exposure = s
            .account
            .exposure_with_holds(&self.strategy, &market.base, queued)?;
        Ok(AccountView {
            cash_free: assets.balance(&contract.quote).free.raw(),
            base_free: exposure.free.raw(),
            position: exposure.economic.raw(),
            ..Default::default()
        })
    }

    fn intents(
        &self,
        mode: Mode,
        cut: &MarketCut,
        account: AccountView,
    ) -> Result<Vec<CashIntent>> {
        let input = StrategyInput {
            cut: cut.clone(),
            trigger: TriggerKey {
                mode,
                logical_run: LogicalRunId::new("local-covered")?,
                scope: cut.cut_ref.scope.clone(),
                schedule_digest: cut.cut_ref.schedule_digest,
                channel: ChannelId::new("depth")?,
                canonical_occurrence_key: cut.cut_ref.source_identity.clone(),
            },
            logical_time: cut.cut_ref.logical_time.clone(),
            events: Vec::new(),
            features: Default::default(),
            account,
        };
        self.engine.cash_intents(&self.state, &input)
    }

    fn admit(
        &mut self,
        s: &mut Session,
        cut: &MarketCut,
        index: usize,
        slot: usize,
        intents: &[CashIntent],
    ) -> Result<Json> {
        let market = &s.account.contract.listings[&self.listing].market;
        let mut record = self
            .identity()
            .set("at_ns", Json::int(s.now))
            .set("sequence", Json::int(cut.cut_ref.apply_sequence as i64))
            .set("order", Json::Null)
            .set("side", Json::Null)
            .set("qty", Json::Null)
            .set("limit", Json::Null);
        let status = if intents.len() > 1 {
            // Conflict is decided on positive native sizes before lot rounding.
            // Neither rule order nor a later size filter chooses a side.
            "CONFLICTING_INTENTS"
        } else if let Some(intent) = intents.first() {
            let qty = market.floor_size(intent.qty);
            let price = intent.price;
            record = record
                .set("qty", Json::str(qty.to_canonical()))
                .set("side", Json::str(intent.side.as_str()))
                .set("limit", Json::str(price.to_canonical()));
            if qty.is_zero() {
                "BELOW_STEP"
            } else if price.mul_qty_ceil(qty)? > self.maximum {
                "RISK_LIMIT"
            } else {
                // One binding can emit at most one order at this input.
                // Reserve immediately, then match all arrivals in binding order.
                let id = ScopeId::new(format!("program-{}-{}", index + 1, slot + 1))?;
                let order = Json::object()
                    .set("type", Json::str("IOC"))
                    .set("id", Json::str(id.as_str()))
                    .set("strategy", Json::str(self.strategy.as_str()))
                    .set("listing", Json::str(self.listing.as_str()))
                    .set("side", Json::str(intent.side.as_str()))
                    .set("qty", Json::str(qty.to_canonical()))
                    .set("limit", Json::str(price.to_canonical()))
                    .set("delay_ns", Json::int(self.delay))
                    .set("at_ns", Json::int(s.now));
                s.submit(&order, index * 32 + slot)?;
                record = record.set("order", Json::str(id.as_str()));
                s.orders[&id].status.name()
            }
        } else {
            "NO_ORDER"
        };
        if matches!(status, "NO_ORDER" | "QUEUED") {
            self.state.accepted_cursor = (index + 1) as u64;
        }
        Ok(record.set("status", Json::str(status)))
    }
}
