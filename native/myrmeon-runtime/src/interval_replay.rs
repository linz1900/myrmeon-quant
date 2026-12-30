//! Read-only timer plans on the historical driver. No transport or account handles.
use super::*;
use execution::ExecutionSpec;
use historical_adapter::{HistoricalFeedOptions, LoadedHistoricalAdapter};
use myrmeon_core::{
    event::Action,
    ids::Side,
    market::{MarketPayload, NormalizedMarketEvent, QualityStatus},
    strategy::interval::{Engine, Event, Fault, Plan},
};
use std::collections::BTreeMap;

pub(crate) fn invalid(msg: impl ToString) -> EconError {
    EconError::InvalidInput(msg.to_string())
}
pub(crate) fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json> {
    j.get(k).ok_or_else(|| invalid(format!("missing {k}")))
}
fn positive(j: &Json, k: &str) -> Result<i64> {
    let n = j.int_field(k)?;
    if n <= 0 {
        return Err(invalid(format!("{k} must be positive")));
    }
    Ok(n)
}

pub(crate) fn binding_key(b: &SourceBinding) -> String {
    format!(
        "{}/{}/{}/{}",
        b.venue.as_str(),
        b.product.as_str(),
        b.instrument.as_str(),
        b.channel.as_str()
    )
}

pub(crate) fn book_key(b: &SourceBinding) -> Option<String> {
    matches!(
        b.channel,
        ChannelKind::BookSnapshot | ChannelKind::BookDelta
    )
    .then(|| {
        format!(
            "{}/{}/{}/BOOK",
            b.venue.as_str(),
            b.product.as_str(),
            b.instrument.as_str()
        )
    })
}

pub(crate) fn project(
    plan: &Plan,
    name: &str,
    e: &NormalizedMarketEvent,
    ask: Option<Price>,
) -> Result<Event> {
    let src = plan
        .sources
        .get(name)
        .ok_or_else(|| invalid("unknown source"))?;
    project_bound(name, &src.binding, src.synthetic_delay_ns.is_some(), e, ask)
}

pub(crate) fn project_bound(
    name: &str,
    binding: &str,
    synthetic_delay: bool,
    e: &NormalizedMarketEvent,
    ask: Option<Price>,
) -> Result<Event> {
    if (binding != binding_key(&e.binding)
        && book_key(&e.binding).as_deref() != Some(binding))
        || synthetic_delay
    {
        return Err(invalid(format!(
            "sources.{name}: binding mismatch or double delay"
        )));
    }
    let price = match &e.payload {
        MarketPayload::Book { .. } => ask,
        MarketPayload::Quote { ask, .. } => *ask,
        MarketPayload::Trade { price, .. }
        | MarketPayload::AggregateTrade { price, .. }
        | MarketPayload::IndividualTrade { price, .. }
        | MarketPayload::PerpIndex { price }
        | MarketPayload::PerpMark { price } => Some(*price),
        MarketPayload::Observation { close, .. } => Some(*close),
        MarketPayload::Empty => None,
        _ => return Err(invalid(format!("sources.{name}: unsupported payload"))),
    };
    let fault = if e.continuity.status != QualityStatus::Complete {
        Some(Fault::Gap)
    } else if e.occurred_at_ns.is_none() || price.is_none() {
        Some(Fault::Missing)
    } else {
        None
    };
    Ok(Event {
        source: name.to_owned(),
        seq: e.source_sequence,
        id: e.logical_occurrence(),
        occurred_at_ns: e.occurred_at_ns.unwrap_or(e.received_at_ns),
        received_at_ns: e.received_at_ns,
        available_at_ns: Some(e.available_at_ns),
        value: price.filter(|_| fault.is_none()).map(|p| p.to_canonical()),
        fault,
    })
}

struct Account {
    core: EconomicCore,
    opening: Json,
    venue: ReplayExecution,
    queue: ReplayScheduler,
    timeline: TimelineId,
    target: String,
    binding: SourceBinding,
    current: Option<MarketCut>,
    age: i64,
    deadline: i64,
    run: LogicalRunId,
    strategy: StrategyId,
    assets: [AssetId; 2],
    tick: Price,
    step: Qty,
    min_qty: Qty,
    ordinal: u64,
    arrivals: BTreeMap<usize, Json>,
    filters: crate::market_adapter::SymbolRules,
}

impl Account {
    fn new(
        plan: &Plan,
        c: &Json,
        bindings: &BTreeMap<String, SourceBinding>,
        stream: &HistoricalEventStream,
        timeline: TimelineId,
    ) -> Result<Self> {
        c.config_fields(
            "execution",
            &[
                "target",
                "base",
                "quote",
                "capital",
                "fee_bps",
                "send_delay_ns",
                "fill_visibility_ns",
                "deadline_ns",
                "time_in_force",
                "tick",
                "step",
                "min_qty",
                "min_notional",
                "max_order_notional",
                "max_position_notional",
                "max_account_position_notional",
                "confirmed_position_basis",
            ],
        )?;
        let target = c.str_field("target")?.to_owned();
        let b = bindings
            .get(&target)
            .ok_or_else(|| invalid("execution.target"))?
            .clone();
        if plan.sources[&target].role != "target"
            || plan.actions.is_empty()
            || plan.actions.iter().any(|a| a.target != target)
            || !matches!(b.product, Product::Spot | Product::PredictionClaim)
            || !matches!(
                b.channel,
                ChannelKind::BookSnapshot | ChannelKind::BookDelta
            )
        {
            return Err(invalid(
                "execution requires a single Spot or PredictionClaim book target",
            ));
        }
        let base = c.str_field("base")?.to_string();
        let quote = c.str_field("quote")?.to_string();
        if plan.sources[&target].unit != quote
            || base == quote
            || (b.product == Product::PredictionClaim && quote != "pUSD")
        {
            return Err(invalid("execution asset mismatch"));
        }
        let assets = [AssetId::new(base.clone())?, AssetId::new(quote.clone())?];
        let amount = Cash::parse(c.str_field("capital")?)?;
        let fee_bps = Bps::new(c.int_field("fee_bps")?)?;
        let minimum = Cash::parse(c.str_field("min_notional")?)?;
        let maximum = Cash::parse(c.str_field("max_order_notional")?)?;
        let tick = Price::parse(c.str_field("tick")?)?;
        let step = Qty::parse(c.str_field("step")?)?;
        let min_qty = Qty::parse(c.str_field("min_qty")?)?;
        if amount <= Cash::ZERO
            || minimum < Cash::ZERO
            || maximum <= Cash::ZERO
            || minimum > maximum
            || tick.raw() <= 0
            || step.raw() <= 0
            || min_qty.raw() <= 0
            || fee_bps.raw() < 0
            || fee_bps.raw() > 10000
        {
            return Err(invalid("invalid capital, grid, order limits or fee"));
        }
        let deadline = positive(c, "deadline_ns")?;
        let age = plan.sources[&target].max_age_ns.min(b.freshness_ns);
        let require_full = match c.str_field("time_in_force")? {
            "FAK" => false,
            "FOK" => true,
            _ => return Err(invalid("unsupported time in force")),
        };
        let budget = plan.actions.iter().any(|a| a.total_pusd.is_some());
        if budget
            && (b.product != Product::PredictionClaim
                || plan.actions.iter().any(|a| a.shares.is_some())
                || step.raw() != 100)
        {
            return Err(invalid("total_pusd requires a prediction target, native micro-share precision and no simultaneous share constraints"));
        }
        let recorded = stream.execution_rules(
            b.venue.as_str(),
            b.product,
            b.instrument.as_str(),
            &base,
            &quote,
        )?;
        let filters = crate::market_adapter::SymbolRules {
            symbol: b.instrument.as_str().into(),
            status: "SIMULATION".into(),
            base_asset: base.clone(),
            quote_asset: quote.clone(),
            price_tick: Some(tick.to_canonical()),
            qty_step: (!budget).then(|| step.to_canonical()),
            min_qty: Some(min_qty.to_canonical()),
            max_qty: recorded.and_then(|r| r.max_qty.clone()),
            min_notional: Some(minimum.to_canonical()),
        };
        if let Some(r) = recorded {
            if budget && (r.max_qty.is_some() || r.qty_step.is_some()) {
                return Err(invalid(
                    "recorded share constraints incompatible with budget",
                ));
            }
            for (known, declared) in [
                (&r.price_tick, &filters.price_tick),
                (&r.qty_step, &filters.qty_step),
                (&r.min_qty, &filters.min_qty),
                (&r.min_notional, &filters.min_notional),
            ] {
                if let Some(value) = known {
                    if Some(Cash::parse(value)?)
                        != declared.as_deref().map(Cash::parse).transpose()?
                    {
                        return Err(invalid("conflict with recorded market filters"));
                    }
                }
            }
        }
        let send = c.int_field("send_delay_ns")?;
        let report = c.int_field("fill_visibility_ns")?;
        let horizon = plan
            .clock
            .end_ns
            .checked_add(send)
            .and_then(|x| x.checked_add(report))
            .ok_or(EconError::Overflow("simulation horizon"))?;
        let strategy = StrategyId::new("interval")?;
        let run = LogicalRunId::new("interval")?;
        let account = "simulation".to_owned();
        let descriptor = descriptor_for(
            "interval",
            "interval",
            Mode::Backtest,
            b.venue.as_str(),
            &account,
            b.instrument.as_str(),
            b.product,
            &[&base, &quote],
        )?;
        let limit = |key: &str| -> Result<Cash> {
            let cap = c
                .config_str(key)?
                .map(Cash::parse)
                .transpose()?
                .unwrap_or(Cash::ZERO);
            if cap < Cash::ZERO {
                return Err(invalid(format!("negative {key}")));
            }
            Ok(cap)
        };
        let risk = BacktestRiskConfig {
            confirmed_position_basis: c.config_str("confirmed_position_basis")?.map(str::to_owned),
            max_order_notional: maximum,
            min_order_notional: minimum,
            max_in_flight_notional: amount,
            max_open_orders: 16,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            max_position_notional: limit("max_position_notional")?,
            max_account_position_notional: limit("max_account_position_notional")?,
            risk_contract_version: myrmeon_core::core::POSITION_RISK_VERSION.into(),
            capital: CapitalAuthorization::fixed(amount),
            order_deadline_ns: deadline,
        };
        risk.validate_position_basis(b.product)?;
        let mut core = EconomicCore::new(
            EconomicCoreConfig {
                descriptor,
                base: assets[0].clone(),
                quote: assets[1].clone(),
                fee_bps,
                limits: risk.limits(),
                capital: risk.capital,
                client_namespace: "sim.interval".into(),
                logical_run: run.clone(),
                next_client_ordinal: 1,
                order_deadline_ns: deadline,
                risk_contract_version: risk.risk_contract_version,
            },
            timeline.clone(),
        )?;
        core.install_balance(&assets[1], amount)?;
        core.allocate(&strategy, &assets[1], amount)?;
        let coverage = stream.market_horizon(b.venue.as_str(), b.product, b.instrument.as_str());
        let venue = ReplayExecution::with_spec(
            ExecutionSpec {
                send_delay_ns: send,
                fill_visibility_ns: report,
                cut_deadline_ns: age,
                order_deadline_ns: deadline,
                independent_prediction_snapshots: false,
                product: b.product,
                perp_margin: Default::default(),
                account,
                base,
                quote: quote.clone(),
                fee_bps,
                spot_fees: Default::default(),
                fill_limit: None,
                allocations: vec![("interval".to_owned(), quote, amount)],
                require_full,
                prediction_tick: budget.then_some(tick),
            },
            horizon,
            coverage,
            Capture::Resident,
        )?;
        let opening = core.to_state_json();
        Ok(Self {
            opening,
            core,
            venue,
            queue: ReplayScheduler::new(plan.clock.start_ns, horizon, 200000),
            timeline,
            target,
            binding: b,
            current: None,
            age,
            deadline,
            run,
            strategy,
            assets,
            tick,
            step,
            min_qty,
            ordinal: 0,
            arrivals: BTreeMap::new(),
            filters,
        })
    }

    fn fresh(&self, t: i64) -> bool {
        self.current.as_ref().is_some_and(|cut| {
            let r = &cut.cut_ref;
            t - r.available_at_ns <= self.age
                && t - r.received_at_ns <= self.age
                && r.occurred_at_ns
                    .is_some_and(|x| x <= t && t - x <= self.age)
                && !cut.asks.is_empty()
        })
    }
    fn dispatch(&mut self, t: i64) -> Result<()> {
        while self.queue.peek().is_some_and(|e| e.key.dispatch_ns <= t) {
            let e = self.queue.step().unwrap();
            let at = LogicalTime::new(self.timeline.clone(), e.key.dispatch_ns);
            let valid = self.fresh(at.ticks_ns);
            if e.kind == execution::ARRIVAL && valid {
                let book = self.current.as_ref().unwrap();
                let ask = self.venue.book.best_remaining_price(Side::Buy);
                self.arrivals.insert(
                    e.payload.uint_field("order")?,
                    Json::object()
                        .set(
                            "displayed_ask",
                            Json::str(book.asks[0].price.to_canonical()),
                        )
                        .set(
                            "remaining_ask",
                            ask.map(|x| Json::str(x.to_canonical()))
                                .unwrap_or(Json::Null),
                        )
                        .set("available_at_ns", Json::int(book.cut_ref.available_at_ns)),
                );
            }
            self.venue
                .dispatch(&mut self.queue, &e, &at, &mut self.core, valid, |order| {
                    replay_violation(Some(&self.filters), order)
                })?;
        }
        Ok(())
    }
    fn submit(&mut self, t: i64, a: &Json, plan_id: &str) -> Result<Json> {
        self.ordinal += 1;
        if self.ordinal > 2048 {
            return Err(invalid("interval intent output capacity exceeded"));
        }
        let intent = a.str_field("intent_id")?;
        let mut row = Json::object()
            .set("intent_id", Json::str(intent))
            .set("t", Json::int(t));
        if !self.fresh(t) {
            return Ok(row.set("risk", Json::str("NO_FRESH_EXECUTION_BOOK")));
        }
        let cut = self.current.as_ref().unwrap();

        let price = Price::parse(a.str_field("limit")?)?;
        if price.raw() == 0
            || price.raw() % self.tick.raw() != 0
            || (self.binding.product == Product::PredictionClaim && price.raw() >= 100_000_000)
        {
            return Ok(row.set("risk", Json::str("INVALID_GRID_OR_MINIMUM")));
        }
        let action = if let Some(budget) = a.get("total_pusd") {
            let total = Cash::parse(budget.as_str().ok_or_else(|| invalid("total_pusd"))?)?;
            let Ok(funded) = myrmeon_core::event::BuyBudget::fund(total, self.core.config().fee_bps) else {
                return Ok(row.set("risk", Json::str("INVALID_GRID_OR_MINIMUM")));
            };
            let Ok(executable) = funded.on_prediction_grid(price, self.tick) else {
                return Ok(row.set("risk", Json::str("INVALID_GRID_OR_MINIMUM")));
            };
            row = row
                .set("executable_principal", Json::str(executable.max_principal.to_canonical()))
                .set("fee_reserve", Json::str(total.checked_sub(funded.max_principal)?.to_canonical()))
                .set("grid_dust", Json::str(funded.max_principal.checked_sub(executable.max_principal)?.to_canonical()));
            if executable.max_principal < price.mul_qty_ceil(self.min_qty)?
                || executable.max_principal < Cash::parse(self.filters.min_notional.as_deref().unwrap_or("0"))?
            {
                return Ok(row.set("risk",Json::str("INVALID_GRID_OR_MINIMUM")));
            }
            Action::BuyFakBudget {
                venue: cut.venue.clone(),
                instrument: cut.instrument.clone(),
                product: self.binding.product,
                price,
                total,
            }
        } else {
            let qty = Qty::parse(a.str_field("shares")?)?;
            if qty < self.min_qty || qty.raw() % self.step.raw() != 0 {
                return Ok(row.set("risk", Json::str("INVALID_GRID_OR_MINIMUM")));
            }
            Action::PlaceIoc {
                venue: cut.venue.clone(),
                instrument: cut.instrument.clone(),
                product: self.binding.product,
                side: Side::Buy,
                price,
                qty,
            }
        };
        let trigger = TriggerKey {
            mode: Mode::Backtest,
            logical_run: self.run.clone(),
            scope: cut.cut_ref.scope.clone(),
            schedule_digest: Digest::of(plan_id.as_bytes()),
            channel: ChannelId::new("interval")?,
            canonical_occurrence_key: intent.to_owned(),
        };
        let rev = self.core.financial_revision();
        let proposal = DecisionProposal {
            decision_key: DecisionKey {
                strategy_id: self.strategy.clone(),
                strategy_version: plan_id.to_owned(),
                trigger_digest: trigger.digest(),
                predecessor_revision: rev,
                decision_slot: DecisionSlot(1),
            },
            trigger_key: trigger,
            cut_ref: cut.cut_ref.clone(),
            predecessor_revision: rev,
            state_before_ref: Digest::of_json(field(a, "before")?),
            proposed_state_after_ref: Digest::of_json(a),
            dependencies: vec![crate::protocol::execution_price_ref(
                cut,
                self.binding.product,
            )],
            actions: vec![action],
            position_guard: None,
            perp_options: Vec::new(),
            strategy_instance: self.strategy.clone(),
            logical_run: self.run.clone(),
            auth_generation: 1,
        };
        let expiry = t
            .checked_add(self.deadline)
            .ok_or(EconError::Overflow("deadline"))?;
        let receipt = self.core.admit_at_trigger_deadline(
            &proposal,
            &LogicalTime::new(self.timeline.clone(), t),
            &MonoTime::new("replay", t),
            cut.last_price.or_else(|| cut.bids.first().map(|x| x.price)),
            expiry,
        )?;
        let parent = ScheduledEvent::new(
            "INTERVAL",
            t,
            Phase::Timer,
            0,
            self.ordinal,
            Digest::of_json(a),
            Json::object(),
            t,
            t,
        );
        self.venue.admit(&mut self.queue, &parent, &receipt, true)?;
        Ok(row
            .set("risk", Json::str(plan_disposition_tag(&receipt)))
            .set(
                "economic_revision",
                Json::int(receipt.economic_revision as i64),
            )
            .set("decision", Json::str(receipt.decision_key))
            .set("request", a.clone()))
    }
    fn finish(mut self) -> Result<Json> {
        self.dispatch(i64::MAX)?;
        // Rebuild from the opening image and emitted transitions, including risk
        // refusals and unresolved obligations. No second matching pass.
        let events = self.core.drain_events();
        let restored = EconomicCore::from_state_json(&self.opening)?.replay_owned_batch(&events)?;
        let digest = self.core.semantic_digest();
        if restored.semantic_digest() != digest {
            return Err(invalid("interval economic replay diverged"));
        }
        let (ledger, pnl) = ledger_snapshot(&self.core, &self.assets)?;
        let mut orders = self
            .venue
            .order_log(&self.core)
            .collect::<Result<Vec<_>>>()?;
        for (i, row) in orders.iter_mut().enumerate() {
            if row.str_field("venue_disposition").ok()
                != Some("OUTCOME_UNKNOWN_AFTER_EXECUTION_COVERAGE")
            {
                if let Some(ask) = self.arrivals.remove(&i) {
                    *row = std::mem::replace(row, Json::Null).set("arrival_book", ask);
                }
            }
        }
        let summary = self
            .venue
            .summary(&self.core)
            .set("economic_events", Json::int(events.len() as i64))
            .set("replayed_state_sha256", Json::str(digest.hex()));
        Ok(Json::object()
            .set("orders", Json::array(orders))
            .set("summary", summary)
            .set("ledger", ledger)
            .set("realized", pnl)
            .set("fees", Json::str(self.venue.fees.to_canonical()))
            .set(
                "fills",
                Json::array(self.venue.fill_log.finish()?.into_memory()),
            ))
    }
}

struct Session {
    engine: Engine,
    account: Option<Account>,
    trace_bytes: usize,
    trace: Vec<Json>,
    receipts: Vec<Json>,
}
impl Session {
    fn through(&mut self, end: i64) -> Result<()> {
        while let Some(t) = self.engine.next_ns().filter(|x| *x <= end) {
            if let Some(acc) = &mut self.account {
                acc.dispatch(t)?
            }
            let mut value = None;
            self.engine
                .advance(t, None, false, |v| value = Some(v))
                .map_err(invalid)?;
            let text = value.ok_or_else(|| invalid("missing grid"))?.to_string();
            self.trace_bytes += text.len();
            if self.trace_bytes > 16 * 1024 * 1024 || self.trace.len() >= 4096 {
                return Err(invalid(
                    "interval trace exceeds 16 MiB or 4096 ticks; narrow the session",
                ));
            }
            let tick = Json::parse(&text)?;
            if let Some(acc) = &mut self.account {
                for a in field(&tick, "actions")?.as_array().unwrap() {
                    if a.str_field("intent_id").is_ok() {
                        self.receipts
                            .push(acc.submit(t, a, tick.str_field("plan_id")?)?);
                    }
                }
                acc.dispatch(t)?;
            }
            self.trace.push(tick);
        }
        Ok(())
    }
}

pub fn run(doc: &Json) -> Result<Json> {
    let plan: Plan =
        serde_json::from_str(&field(doc, "plan")?.canonical_string()).map_err(invalid)?;
    let engine = Engine::compile(plan.clone()).map_err(invalid)?;
    if !engine.eligible_for_timer() {
        return Err(invalid("recorded feeds cannot add synthetic_delay_ns"));
    }
    let timeline = TimelineId::new("interval-replay")?;
    let feeds = field(doc, "feeds")?
        .as_object()
        .ok_or_else(|| invalid("feeds"))?;
    if feeds.len() != plan.sources.len() {
        return Err(invalid("one dataset per source required"));
    }
    let mut adapters = Vec::new();
    let mut bindings = BTreeMap::new();
    let mut names = BTreeMap::new();
    for (name, src) in &plan.sources {
        let entry = feeds
            .get(name)
            .ok_or_else(|| invalid(format!("missing feeds.{name}")))?;
        let mut binding = HistoricalFeedConfig::from_json(field(entry, "feed")?)?.binding;
        let paired = entry.get("delta");
        if paired.is_some() {
            if binding.channel != ChannelKind::BookSnapshot
                || book_key(&binding).as_ref() != Some(&src.binding)
            {
                return Err(invalid(format!(
                    "sources.{name}: paired book needs BOOK and snapshot first"
                )));
            }
        } else if binding_key(&binding) != src.binding || binding.channel == ChannelKind::BookDelta
        {
            return Err(invalid(format!(
                "sources.{name}: binding mismatch or delta missing its snapshot"
            )));
        }
        let primary = field(entry, "feed")?;
        for (index, row) in std::iter::once(entry).chain(paired).enumerate() {
            let feed = HistoricalFeedConfig::from_json(field(row, "feed")?)?;
            if index == 1
                && (feed.binding.channel != ChannelKind::BookDelta
                    || book_key(&feed.binding).as_ref() != Some(&src.binding)
                    || feed.binding.authorized_scope != binding.authorized_scope
                    || feed.binding.schema_version != binding.schema_version
                    || feed.provenance != primary.str_field("provenance")?
                    || feed.rules_version != primary.str_field("rules_version")?)
            {
                return Err(invalid(format!("sources.{name}: book producer mismatch")));
            }
            binding.freshness_ns = binding.freshness_ns.min(feed.binding.freshness_ns);
            if names
                .insert(feed.binding.alias.clone(), name.clone())
                .is_some()
            {
                return Err(invalid("duplicate feed alias"));
            }
            let entry = row;
            let options = HistoricalFeedOptions {
                expected_interval_ns: entry.config_integer_in(
                    "expected_interval_ns",
                    1,
                    i64::MAX,
                )?,
                logical_time_origin_ns: None,
                archive_visibility_delay_ns: entry.config_integer_in(
                    "archive_visibility_delay_ns",
                    0,
                    i64::MAX,
                )?,
                archive_visibility_window: None,
            };
            adapters.push(LoadedHistoricalAdapter::load_with_options(
                feed,
                options,
                &timeline,
                u16::try_from(adapters.len()).map_err(invalid)?,
            )?);
        }
        bindings.insert(name.clone(), binding);
    }
    let stream = HistoricalEventStream::from_adapters(adapters)?;
    if !stream.quality().is_complete() {
        return Err(invalid(format!(
            "DATA_QUALITY_NOT_ACCEPTED: {:?} {:?}",
            stream.quality().issue_codes(),
            stream.quality().warning_codes()
        )));
    }
    let mut driver = ReplayDriver::new(&stream, timeline.clone(), 2_000_000)?;
    let account = doc
        .get("execution")
        .map(|c| Account::new(&plan, c, &bindings, &stream, timeline))
        .transpose()?;
    let mut session = Session {
        engine,
        account,
        trace_bytes: 0,
        trace: vec![],
        receipts: vec![],
    };
    let mut group = Vec::new();
    let mut row = driver.next_step(&stream)?;
    while let Some(first) = row.take() {
        let at = first.event.available_at_ns;
        session.through(if plan.clock.visibility == "lt" {
            at
        } else {
            at - 1
        })?;
        if let Some(acc) = &mut session.account {
            acc.dispatch(at)?
        }
        group.push(first);
        loop {
            row = driver.next_step(&stream)?;
            if !row.as_ref().is_some_and(|r| r.event.available_at_ns == at) {
                break;
            }
            if group.len() >= 65536 {
                return Err(invalid("equal time capacity"));
            }
            group.push(row.take().unwrap());
        }
        group.sort_by_key(|s| {
            (
                names[&s.event.binding.alias].as_str(),
                s.event.source_sequence,
            )
        });
        for step in group.drain(..) {
            let name = &names[&step.event.binding.alias];
            if session.engine.next_ns().is_some() {
                let input = project(
                    &plan,
                    name,
                    &step.event,
                    step.cut.asks.first().map(|x| x.price),
                )?;
                session.engine.ingest(input).map_err(invalid)?;
            }
            if let Some(acc) = session.account.as_mut().filter(|a| &a.target == name) {
                if step.event.continuity.status != QualityStatus::Complete
                    || !matches!(step.event.payload, MarketPayload::Book { .. })
                {
                    acc.current = None;
                } else {
                    if step.new_liquidity_baseline {
                        acc.venue.book = SimulatedBook::default()
                    }
                    acc.venue.book.observe(&step.cut.bids, &step.cut.asks)?;
                    acc.current = Some(step.cut);
                }
            }
        }
    }
    session.through(plan.clock.end_ns)?;
    let mut result = Json::object()
        .set("schema", Json::str("myrmeon-interval-replay/1"))
        .set("input", Json::str(stream.digest().hex()))
        .set("ticks", Json::int(session.trace.len() as i64))
        .set("quality", Json::str(stream.quality().status()))
        .set("visibility", Json::Object(stream.quality().sources.iter().map(|source| {
            let evidence = source.visibility_json()
                .set("source", Json::str(&names[&source.alias]))
                .set("format", Json::str(&source.format));
            (source.alias.clone(), evidence)
        }).collect()))
        .set("trace", Json::array(session.trace))
        .set("receipts", Json::array(session.receipts));
    if let Some(account) = session.account {
        result = result
            .set("simulation", account.finish()?)
            .set("execution", field(doc, "execution")?.clone());
    }
    Ok(result)
}

/// Opt-in, stdout only. A Reader consumer supplies normalized rows in visibility order.
/// Recorded mode freezes original availability. Wall mode cannot backdate late input.
pub fn worker(wall: bool) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::{
        io,
        sync::mpsc::{sync_channel, RecvTimeoutError},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    let mut lines = io::BufReader::new(io::stdin()).lines();
    let plan: Plan = serde_json::from_str(&lines.next().ok_or("missing interval plan")??)?;
    let mut engine = Engine::compile(plan.clone())?;
    if !engine.eligible_for_timer() || wall && !engine.strict() {
        return Err(
            "Reader requires recorded availability and wall mode requires strict visibility".into(),
        );
    }
    let mut routes = BTreeMap::new();
    for (name, s) in &plan.sources {
        let keys = if let Some(prefix) = s.binding.strip_suffix("/BOOK") {
            vec![
                format!("{prefix}/BOOK_SNAPSHOT"),
                format!("{prefix}/BOOK_DELTA"),
            ]
        } else {
            vec![s.binding.clone()]
        };
        for key in keys {
            if routes.insert(key, name.clone()).is_some() {
                return Err("ambiguous Reader binding".into());
            }
        }
    }
    let mut views = BTreeMap::<String, historical_adapter::IntervalView>::new();
    let mut pinned = BTreeMap::new();
    let mut last = BTreeMap::new();
    let (tx, rx) = sync_channel(256);
    std::thread::spawn(move || {
        for line in lines {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let base = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
    let origin = Instant::now();
    let now = || base + origin.elapsed().as_nanos() as i64;
    let emit = |tick: serde_json::Value| println!("{tick}");
    let mut eof = false;
    while let Some(t) = engine.next_ns() {
        let line = if wall {
            let current = now();
            if t <= current {
                engine.advance(current, Some(current), false, emit)?;
                continue;
            }
            let delay = Duration::from_nanos((t - current) as u64);
            if eof {
                std::thread::sleep(delay);
                continue;
            }
            match rx.recv_timeout(delay) {
                Ok(line) => line?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    eof = true;
                    continue;
                }
            }
        } else {
            match rx.recv() {
                Ok(line) => line?,
                Err(_) => {
                    engine.advance(plan.clock.end_ns, None, false, emit)?;
                    break;
                }
            }
        };
        let row = Json::parse(&line)?;
        let e = NormalizedMarketEvent::from_json(&row)?;
        e.validate()?;
        if row.str_field("schema")? != "myrmeon-normalized-market-event/1"
            || row.str_field("digest")? != e.digest().hex()
            || e.kind != e.binding.channel
            || e.available_at_ns < e.received_at_ns
            || e.schema_version != e.binding.schema_version
        {
            return Err("Reader identity, digest or timestamp".into());
        }
        let name = routes
            .get(&binding_key(&e.binding))
            .ok_or("unbound Reader source")?;
        let identity = (
            e.binding.authorized_scope.clone(),
            e.provenance.clone(),
            e.schema_version.clone(),
            e.rules_version.clone(),
            e.logical_time.timeline_id.clone(),
        );
        if pinned
            .entry(name.clone())
            .or_insert_with(|| identity.clone())
            != &identity
        {
            return Err("Reader producer changed".into());
        }
        // Ignore exact Reader retransmissions before touching the ladder or
        // assigning a fresh wall timestamp. Reject a conflicting identity.
        let key = (e.source_generation, e.source_sequence);
        let digest = e.digest();
        if let Some((prior, hash)) = last.insert(name.clone(), (key, digest)) {
            if prior == key && hash == digest {
                continue;
            }
            if prior >= key {
                return Err("nonmonotone Reader frame or conflicting duplicate".into());
            }
        }
        let ask = views.entry(name.clone()).or_default().update(&e)?;
        let mut event = project(&plan, name, &e, ask)?;
        if wall {
            let at = now();
            if e.available_at_ns > at {
                return Err("future Reader availability".into());
            }
            engine.advance(at, Some(at), false, emit)?;
            if engine.next_ns().is_none() {
                break;
            }
            event.available_at_ns = Some(at);
            engine.ingest(event)?;
        } else {
            engine.push(event, false, emit)?
        }
    }
    Ok(())
}
