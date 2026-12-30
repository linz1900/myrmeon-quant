//! A bounded, account-isolated cash run. The historical and snapshot
//! consumers use one strategy, admission, execution and accounting path.
//! The only inputs are caller-pinned synthetic data and an optional prior
//! report. Nothing here can select an external gateway or a durable writer.
use super::*;
use myrmeon_core::{
    core::{descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig},
    event::{
        Action, ApprovedOrderRef, DecisionProposal, DecisionReceipt, Disposition, DomainEvent,
        ExactCutRef, MarketCut, TransportFact, TransportKind, VenueReport,
    },
    ids::{ChannelId, DecisionSlot, SendAttemptId},
    listing::CustodyMap,
    multidomain::DomainRoute,
    risk::{CapitalAuthorization, RiskLimits},
    simulation::{FeeSchedule, SimVenueState},
    strategy::{
        AccountView, Expr, NativeProgramEngine, Operand, Program, RuleAction, StrategyEngine,
        StrategyInput, StrategyManifest, WorkerState,
    },
    time::{MonoTime, TimelineId, VirtualClock},
    Cash, DecisionKey, Digest, LogicalRunId, Mode, Price, ScopeId, TriggerKey,
};
use std::io::Read;

pub mod catalog;
mod charges;
pub mod committed;
pub use charges::run_cash_paper;
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
mod cursor_pg;
pub(crate) mod history;
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
mod managed_cash;
mod restore;
pub(super) mod signal;
mod stream;
pub use stream::{run_stream, run_worker_stream};

fn mismatch(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

fn field<'a>(row: &'a Json, key: &'static str) -> Result<&'a Json> {
    row.get(key).ok_or(EconError::NotFound { what: key })
}

fn array<'a>(row: &'a Json, key: &'static str) -> Result<&'a [Json]> {
    field(row, key)?
        .as_array()
        .map(|v| v.as_slice())
        .ok_or_else(|| mismatch(key))
}

pub(crate) fn market(
    row: &NormalizedMarketEvent,
    terms: &SpotTerms,
    binding: &SourceBinding,
    now: &LogicalTime,
) -> myrmeon_core::Result<MarketCut> {
    cut_for_role(row, terms, binding, now, DepthRole::Simulation)
}

fn cut_for_role(
    row: &NormalizedMarketEvent,
    terms: &SpotTerms,
    binding: &SourceBinding,
    now: &LogicalTime,
    role: DepthRole,
) -> myrmeon_core::Result<MarketCut> {
    let deadline = row
        .occurred_at_ns
        .and_then(|t| t.checked_add(binding.freshness_ns))
        .ok_or_else(|| myrmeon_core::EconError::InvalidInput("invalid source deadline".into()))?;
    if binding.authorized_scope != role.scope()
        || !binding.matches_event_identity(row)
        || &row.binding != binding
        || row.rules_version != terms.digest().hex()
        || row.binding.instrument != terms.id().listing
        || row.binding.venue != terms.id().venue
        || row.logical_time.timeline_id != now.timeline_id
        || now.ticks_ns < row.available_at_ns
        || now.ticks_ns > deadline
        || row.continuity != myrmeon_core::Continuity::complete()
    {
        return Err(myrmeon_core::EconError::Conflict {
            what: "local source, revision or time mismatch",
        });
    }
    let (bids, asks) = row
        .payload
        .absolute_book()
        .ok_or_else(|| myrmeon_core::EconError::InvalidInput("invalid absolute depth".into()))?;
    let cut = MarketCut {
        venue: binding.venue.clone(),
        instrument: binding.instrument.clone(),
        cut_ref: ExactCutRef {
            scope: ScopeId::new(&binding.alias)?,
            source_generation: row.source_generation,
            apply_sequence: row.source_sequence,
            source_identity: row.logical_occurrence(),
            schedule_digest: Digest::of_json(&binding.to_json()),
            rules_version: row.rules_version.clone(),
            occurred_at_ns: row.occurred_at_ns,
            received_at_ns: row.received_at_ns,
            available_at_ns: row.available_at_ns,
            logical_time: row.logical_time.clone(),
            original_deadline_ns: deadline,
        },
        bids: bids.to_vec(),
        asks: asks.to_vec(),
        last_price: None,
    };
    cut.validate()?;
    Ok(cut)
}

// The private profile has no transport, plug-in loader or optional file paths.
// Both input records must fit the bounded JSON reader, even after a restart.
const INPUT_LIMIT: usize = 1 << 20;
const REPORT_LIMIT: usize = myrmeon_core::json::MAX_DOCUMENT_BYTES;
const MAX_DECISIONS: usize = 512;

fn verified(raw: &[u8], pin: &str, limit: usize) -> Result<Json> {
    if raw.len() > limit || !Digest::of(raw).hex().eq_ignore_ascii_case(pin) {
        return Err(mismatch("local document pin"));
    }
    Json::parse(std::str::from_utf8(raw).map_err(|_| mismatch("local document encoding"))?)
}

/// Consume one request line and, only when separately pinned, a previous
/// simulation report. Count is the cumulative number of visible input rows.
pub fn run_pinned(
    input: impl Read,
    pin: &str,
    previous: Option<&str>,
    count: Option<usize>,
) -> Result<Json> {
    let limit = INPUT_LIMIT
        + if previous.is_some() {
            REPORT_LIMIT + 4
        } else {
            2
        };
    let mut bytes = Vec::new();
    input
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| mismatch("local input"))?;
    if bytes.len() > limit {
        return Err(mismatch("local input length"));
    }
    let raw = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let mut lines = raw.split(|b| *b == b'\n');
    let first = lines.next().ok_or_else(|| mismatch("missing request"))?;
    let first = first.strip_suffix(b"\r").unwrap_or(first);
    let request = verified(first, pin, INPUT_LIMIT)?;
    let prior = previous
        .map(|proof| {
            verified(
                lines
                    .next()
                    .ok_or_else(|| mismatch("missing prior result"))?,
                proof,
                REPORT_LIMIT,
            )
        })
        .transpose()?;
    if lines.next().is_some() {
        return Err(mismatch("unexpected local input"));
    }
    let request_digest = Digest::of(first);
    if matches!(
        request.str_field("schema")?,
        "local-covered-session/1"
            | "local-covered-program/1"
            | "local-covered-program/2"
            | "local-covered-program/3"
    ) {
        // This version requires canonical bytes on both lines. Recomputing a
        // previous prefix never invokes a callback or transport.
        let previous = prior
            .as_ref()
            .zip(previous)
            .map(|(doc, raw)| Digest::parse_hex(raw).map(|digest| (doc, digest)))
            .transpose()?;
        let end = count.unwrap_or(array(&request, "events")?.len());
        let result =
            myrmeon_core::delivery::match_session(&request, request_digest, end, previous)?;
        if result.canonical_bytes().len() > REPORT_LIMIT {
            return Err(mismatch("local covered result size"));
        }
        return Ok(result);
    }
    let contract = Contract::read(&request, request_digest)?;
    if contract.signal.is_some() {
        if let Some((doc, proof)) = prior.as_ref().zip(previous) {
            if Digest::of_json(doc) != Digest::parse_hex(proof)? {
                return Err(mismatch("noncanonical prior signal result"));
            }
        }
    }
    let report = if array(contract.target, "rows")?.is_empty() {
        let (observation, route) = contract.signal.ok_or_else(|| mismatch("empty tape"))?;
        if prior.is_some() || count.is_some() {
            return Err(mismatch("no target continuation"));
        }
        signal::missing(
            contract.target,
            request_digest,
            contract.mode,
            observation,
            route,
        )?
    } else {
        contract.open(|session, source| run_target(session, source, count, prior))?
    };
    if report.canonical_bytes().len() > REPORT_LIMIT {
        return Err(mismatch("local result exceeds continuation limit"));
    }
    Ok(report)
}

// Hold references only to the caller's input. The scoped operation borrows
// resolved terms from the validated catalog and cannot outlive that catalog.
struct Contract<'a> {
    target: &'a Json,
    signal: Option<(signal::Signal, &'a Json)>,
    mode: Mode,
    pin: Digest,
}

impl<'a> Contract<'a> {
    fn read(request: &'a Json, request_digest: Digest) -> Result<Self> {
        let (target, signal) = if request.str_field("schema")? == "local-signal-run/1" {
            request.config_fields("signal run", &["schema", "signal", "execution", "target"])?;
            if Digest::of_json(request) != request_digest {
                return Err(mismatch("noncanonical signal run"));
            }
            (
                field(request, "target")?,
                Some((
                    signal::Signal::read(field(request, "signal")?)?,
                    field(request, "execution")?,
                )),
            )
        } else {
            (request, None)
        };
        let request = target;
        request.config_fields(
            "local run",
            &[
                "schema",
                "as_of_ns",
                "binding",
                "listings",
                "rows",
                "mode",
                "run",
                "wallet",
                "capital",
                "max_order_notional",
                "venue_base",
                "venue_quote",
                "strategies",
            ],
        )?;
        if !matches!(
            request.str_field("schema")?,
            "local-cash-run/1" | "local-cash-run/2" | "local-cash-run/3"
        ) {
            return Err(EconError::Unsupported("local simulation version"));
        }
        let mode = Mode::parse(request.str_field("mode")?)?;
        if !matches!(mode, Mode::Paper | Mode::Backtest) {
            return Err(EconError::Unsupported("local simulation mode"));
        }
        if let Some((observation, route)) = &signal {
            observation.validate_target(request, route)?;
        }
        Ok(Self {
            target,
            signal,
            mode,
            pin: request_digest,
        })
    }

    fn open<T>(self, operation: impl FnOnce(Run<'_>, LocalDepth) -> Result<T>) -> Result<T> {
        self.open_profile(None, operation)
    }

    fn open_profile<T>(
        self,
        charges: Option<charges::Charges>,
        operation: impl FnOnce(Run<'_>, LocalDepth) -> Result<T>,
    ) -> Result<T> {
        let Self {
            target: request,
            signal,
            mode,
            pin: request_digest,
        } = self;
        let entries = array(request, "rows")?;
        let (catalog, source) = super::inspect::source(request, DepthRole::Simulation)?;
        let binding = source.simulation_binding()?.clone();
        let sample = entries.first().ok_or_else(|| mismatch("empty tape"))?;
        let terms = catalog.resolve(
            &binding.venue,
            binding.product,
            &InstrumentId::new(sample.str_field("native")?)?,
            sample.int_field("occurred_at_ns")?,
            sample.int_field("available_at_ns")?,
        )?;
        // Each simulated decision uses its own visibility time. The closing
        // valuation also needs a fresh book at the requested end of the tape.
        let cutoff = request.int_field("as_of_ns")?;
        let last = entries.last().ok_or_else(|| mismatch("empty tape"))?;
        let deadline = last
            .int_field("occurred_at_ns")?
            .checked_add(binding.freshness_ns)
            .ok_or_else(|| mismatch("local closing deadline"))?;
        if cutoff > deadline
            || catalog
                .resolve(
                    &binding.venue,
                    binding.product,
                    terms.native(),
                    cutoff,
                    cutoff,
                )?
                .digest()
                != terms.digest()
        {
            return Err(mismatch("expired local closing mark"));
        }
        let mut session =
            Run::open_profile(request, request_digest, mode, terms, entries.len(), charges)?;
        if let Some((observation, route)) = signal {
            session.bind_signal(observation, route)?;
        }
        operation(session, source)
    }
}

fn run_target(
    mut session: Run<'_>,
    mut source: LocalDepth,
    count: Option<usize>,
    prior: Option<Json>,
) -> Result<Json> {
    let through = count.unwrap_or(session.total);
    let restored = prior
        .as_ref()
        .map(|p| p.uint_field::<usize>("processed"))
        .transpose()?
        .unwrap_or(0);
    if through == 0
        || through > session.total
        || restored > through
        || (prior.is_some() && restored == 0)
    {
        return Err(mismatch("invalid local continuation boundary"));
    }
    let clock = VirtualClock::new(session.core.timeline().clone(), 0);
    if let Some(previous) = prior {
        session = session.restore(&previous, &mut source, &clock, restored)?;
    }
    let resumed_orders = session.responses.len();
    while session.processed < through {
        let (row, cut) = session.advance(&mut source, &clock)?;
        session.process(&row, &cut, &clock)?;
    }
    session.report(session.responses.len() - resumed_orders)
}

struct Actor {
    allocation: Cash,
    manifest: StrategyManifest,
    engine: NativeProgramEngine,
    state: WorkerState,
}

fn amount(doc: &Json, key: &str) -> Result<Cash> {
    let value = Cash::parse(doc.str_field(key)?)?;
    if !value.is_positive() {
        return Err(mismatch("nonpositive local funding or risk bound"));
    }
    Ok(value)
}

impl Actor {
    fn parse(row: &Json) -> Result<Self> {
        row.config_fields("local strategy", &["id", "allocation", "program"])?;
        let raw = field(row, "program")?;
        let program = Program::from_local_cash(raw)?;
        let mut manifest = StrategyManifest::with_defaults(row.str_field("id")?)?;
        manifest.artifact_digest = program.digest();
        manifest.warmup_requirements = 0;
        manifest.mode_compat = vec!["BACKTEST".into(), "PAPER".into()];
        let mut engine = NativeProgramEngine::new(program, 2, 4)?;
        engine.install(&manifest)?;
        Ok(Self {
            allocation: amount(row, "allocation")?,
            manifest,
            engine,
            state: WorkerState::new("myrmeon-state/1"),
        })
    }
}

struct Run<'a> {
    request: Digest,
    schedule: Digest,
    result_schema: &'static str,
    terms: &'a SpotTerms,
    mode: Mode,
    capital: Cash,
    opening_base: Cash,
    opening_quote: Cash,
    core: EconomicCore,
    venue: SimVenueState,
    actors: Vec<Actor>,
    journal: Vec<DomainEvent>,
    responses: Vec<Json>,
    row_start: usize,
    processed: usize,
    total: usize,
    mark: Option<Price>,
    transport_seq: u64,
    signal: Option<signal::Signal>,
    charges: Option<charges::Charges>,
}

impl<'a> Run<'a> {
    fn open(
        request: &Json,
        pin: Digest,
        mode: Mode,
        terms: &'a SpotTerms,
        total: usize,
    ) -> Result<Self> {
        Self::open_profile(request, pin, mode, terms, total, None)
    }

    fn open_profile(
        request: &Json,
        pin: Digest,
        mode: Mode,
        terms: &'a SpotTerms,
        total: usize,
        charges: Option<charges::Charges>,
    ) -> Result<Self> {
        let rows = array(request, "strategies")?;
        if rows.is_empty() || rows.len() > 32 || rows.len().saturating_mul(total) > MAX_DECISIONS {
            return Err(mismatch("local strategy or decision limit"));
        }
        let capital = amount(request, "capital")?;
        let opening_base = amount(request, "venue_base")?;
        let opening_quote = amount(request, "venue_quote")?;
        let wallet = request.str_field("wallet")?;
        let (base, quote) = terms.assets();
        let descriptor = descriptor_for(
            "local",
            "cash",
            mode,
            terms.id().venue.as_str(),
            wallet,
            terms.id().listing.as_str(),
            terms.id().product,
            &[base.as_str(), quote.as_str()],
        )?;
        let cfg = EconomicCoreConfig {
            descriptor,
            base: base.clone(),
            quote: quote.clone(),
            fee_bps: terms.fee_bps(),
            limits: RiskLimits {
                max_order_notional: amount(request, "max_order_notional")?,
                ..RiskLimits::default()
            },
            capital: CapitalAuthorization::fixed(capital),
            client_namespace: "local".into(),
            logical_run: LogicalRunId::new(request.str_field("run")?)?,
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: if charges.is_some() {
                "local-paper-quote/1"
            } else {
                "risk/1"
            }
            .into(),
        };
        let map = Json::object()
            .set("schema", Json::str("myrmeon-custody-map/1"))
            .set(
                "bindings",
                Json::array(vec![Json::object()
                    .set("route", DomainRoute::of(&cfg).to_json())
                    .set("risk_domain", Json::str("cash"))
                    .set("wallet", Json::str(wallet))
                    .set("custodian", Json::str("local"))]),
            );
        CustodyMap::read(&map, Digest::of_json(&map))?.bind(&cfg, terms)?;
        let venue = SimVenueState::new(
            terms.id().venue.clone(),
            cfg.descriptor.account.clone(),
            terms.id().listing.clone(),
            base.clone(),
            quote.clone(),
            opening_base,
            opening_quote,
            FeeSchedule {
                taker_bps: terms.fee_bps(),
            },
        );
        let mut core = EconomicCore::new(cfg, TimelineId::new("local")?)?;
        core.install_balance(quote, capital)?;
        let mut actors = vec![];
        let mut seen = BTreeSet::new();
        for row in rows {
            let mut actor = Actor::parse(row)?;
            let id = &actor.manifest.strategy_id;
            if !seen.insert(id.clone()) {
                return Err(mismatch("duplicate local strategy"));
            }
            core.allocate(id, quote, actor.allocation)?;
            actor
                .engine
                .set_scope(terms.id().venue.clone(), terms.id().listing.clone());
            actors.push(actor);
        }
        // The full request remains mandatory for continuation. A new
        // experiment may share the same decision prefix with another tape.
        // Preserve v1's exact Journal identities for historical results.
        let (schedule, result_schema) = match request.str_field("schema")? {
            "local-cash-run/1" => (pin, "local-cash-result/1"),
            version @ ("local-cash-run/2" | "local-cash-run/3") => {
                let contract = request
                    .clone()
                    .set("rows", Json::Null)
                    .set("as_of_ns", Json::Null)
                    .set("listings", Json::str(terms.digest().hex()))
                    .set("model", Json::str("local-spot-quote-ioc/1"));
                let schema = if version == "local-cash-run/3" {
                    "local-cash-result/3"
                } else {
                    "local-cash-result/2"
                };
                (Digest::of_json(&contract), schema)
            }
            _ => return Err(EconError::Unsupported("local simulation version")),
        };
        let (schedule, result_schema) = if let Some(profile) = &charges {
            (profile.schedule(schedule), charges::RESULT)
        } else {
            (schedule, result_schema)
        };
        Ok(Self {
            request: pin,
            schedule,
            result_schema,
            terms,
            mode,
            capital,
            opening_base,
            opening_quote,
            core,
            venue,
            actors,
            journal: vec![],
            responses: vec![],
            row_start: 0,
            processed: 0,
            total,
            mark: None,
            transport_seq: 0,
            signal: None,
            charges,
        })
    }

    fn advance(
        &mut self,
        source: &mut LocalDepth,
        clock: &VirtualClock,
    ) -> Result<(NormalizedMarketEvent, MarketCut)> {
        let row = match self.mode {
            Mode::Backtest => HistoricalMarketAdapter::next_event(source)?,
            Mode::Paper => MarketDataAdapter::next_event(source)?,
            _ => return Err(EconError::Unsupported("external cash source")),
        }
        .ok_or_else(|| mismatch("local input gap"))?;
        let cut = self.apply_book(&row, source.simulation_binding()?, clock)?;
        Ok((row, cut))
    }

    fn apply_book(
        &mut self,
        row: &NormalizedMarketEvent,
        binding: &SourceBinding,
        clock: &VirtualClock,
    ) -> Result<MarketCut> {
        let now = clock.advance_to(row.available_at_ns)?;
        let mut cut = market(row, self.terms, binding, &now)?;
        cut.cut_ref.schedule_digest = self.schedule;
        self.venue
            .apply_market(cut.bids.clone(), cut.asks.clone(), None)?;
        self.mark = cut.bids.first().map(|level| level.price);
        self.row_start = self.responses.len();
        self.processed += 1;
        Ok(cut)
    }

    fn trigger(&self, row: &NormalizedMarketEvent, cut: &MarketCut) -> Result<TriggerKey> {
        Ok(TriggerKey {
            mode: self.mode,
            logical_run: self.core.config().logical_run.clone(),
            scope: cut.cut_ref.scope.clone(),
            schedule_digest: cut.cut_ref.schedule_digest,
            channel: ChannelId::new("depth")?,
            canonical_occurrence_key: row.logical_occurrence(),
        })
    }

    fn proposal(
        &self,
        index: usize,
        trigger: &TriggerKey,
        cut: &MarketCut,
        actions: Vec<Action>,
        before: Digest,
    ) -> Result<DecisionProposal> {
        let actor = &self.actors[index];
        let id = &actor.manifest.strategy_id;
        for action in &actions {
            match action {
                Action::PlaceIoc {
                    venue,
                    instrument,
                    product,
                    price,
                    qty,
                    ..
                } if venue == &cut.venue
                    && instrument == &cut.instrument
                    && *product == Product::Spot =>
                {
                    self.terms.check_order(self.mode, *price, *qty)?
                }
                Action::NoOrder if actions.len() == 1 => {}
                _ => return Err(mismatch("local action scope")),
            }
        }
        if actions.is_empty() || actions.len() > actor.manifest.resource_limits.max_actions as usize
        {
            return Err(mismatch("local action count"));
        }
        // Earlier experiments pinned the Journal cursor in both predecessor
        // fields. Keep their replay identities. New decisions depend on the
        // account revision seen by the rule, independent of receipt progress.
        let predecessor = match self.result_schema {
            "local-cash-result/1" | "local-cash-result/2" => actor.state.accepted_cursor,
            "local-cash-result/3"
            | charges::RESULT
            | "local-signal-result/1"
            | "local-signal-stream-result/1" => self.core.financial_revision(),
            _ => return Err(mismatch("unknown decision revision policy")),
        };
        let key = DecisionKey {
            strategy_id: id.clone(),
            strategy_version: actor.manifest.strategy_version.clone(),
            trigger_digest: trigger.digest(),
            predecessor_revision: predecessor,
            decision_slot: DecisionSlot(0),
        };
        let mut p = proposal_for(
            key,
            trigger.clone(),
            cut.cut_ref.clone(),
            id.clone(),
            self.core.config().logical_run.clone(),
            self.core.auth_generation(),
            predecessor,
            actions,
        );
        p.state_before_ref = before;
        p.proposed_state_after_ref = actor.state.digest();
        Ok(p)
    }

    fn strategy_input(
        &self,
        index: usize,
        row: &NormalizedMarketEvent,
        cut: &MarketCut,
        trigger: &TriggerKey,
    ) -> Result<StrategyInput> {
        let (base, quote) = self.terms.assets();
        let actor = &self.actors[index];
        let balances = &self
            .core
            .ledger()
            .strategy(&actor.manifest.strategy_id)
            .ok_or_else(|| mismatch("local book"))?
            .assets;
        Ok(StrategyInput {
            cut: cut.clone(),
            trigger: trigger.clone(),
            logical_time: row.logical_time.clone(),
            features: Default::default(),
            events: vec![row.clone()],
            account: AccountView {
                economic: None,
                cash_free: balances.balance(quote).free.raw(),
                base_free: balances.balance(base).free.raw(),
                position: balances.total(base)?.raw(),
                projected_position: None,
                economic_revision: self.core.financial_revision(),
            },
        })
    }

    fn admit(&mut self, proposal: &DecisionProposal, now: &LogicalTime) -> Result<DecisionReceipt> {
        let admission =
            self.core
                .admit_decision(proposal, now, &MonoTime::new("local", now.ticks_ns), None)?;
        if admission.duplicate
            || !admission.cancel_intents.is_empty()
            || admission.submission_refs() != admission.order_refs()
        {
            return Err(mismatch("unexpected local admission"));
        }
        self.journal.extend(self.core.drain_events());
        Ok(admission.receipt)
    }

    fn decide(
        &mut self,
        index: usize,
        row: &NormalizedMarketEvent,
        cut: &MarketCut,
        clock: &VirtualClock,
    ) -> Result<DecisionReceipt> {
        let trigger = self.trigger(row, cut)?;
        let now = &row.logical_time;
        let input = self.strategy_input(index, row, cut, &trigger)?;
        let actor = &mut self.actors[index];
        let before = actor.state.digest();
        let (actions, after) = if let Some(signal) = &self.signal {
            let actions = signal.actions(actor, &input, self.processed)?;
            (actions, actor.state.digest())
        } else {
            let draft = actor.engine.on_event(&mut actor.state, &input, clock)?;
            (draft.actions, draft.state_after)
        };
        let proposal = self.proposal(index, &trigger, cut, actions, before)?;
        if proposal.proposed_state_after_ref != after {
            return Err(mismatch("local state digest"));
        }
        let receipt = self.admit(&proposal, now)?;
        self.receipt(index, &receipt)?;
        Ok(receipt)
    }

    fn process(
        &mut self,
        row: &NormalizedMarketEvent,
        cut: &MarketCut,
        clock: &VirtualClock,
    ) -> Result<()> {
        let now = &row.logical_time;
        for index in 0..self.actors.len() {
            let receipt = self.decide(index, row, cut, clock)?;
            for order in &receipt.order_refs {
                self.transport(order, now)?;
                let reports = self.venue.submit_ioc(
                    &order.client_order_id,
                    order.side,
                    order.price,
                    order.qty,
                    now.clone(),
                )?;
                self.settle(order, &reports, now, None)?;
            }
        }
        self.balanced()
    }

    fn receipt(&mut self, index: usize, receipt: &DecisionReceipt) -> Result<()> {
        let actor = &mut self.actors[index];
        match receipt.disposition {
            Disposition::Accepted if receipt.accepted_cursor == self.core.seq() => {
                actor.engine.on_decision_receipt(&mut actor.state, receipt);
            }
            Disposition::Rejected { .. } if receipt.order_refs.is_empty() => {}
            _ => return Err(mismatch("unexpected local disposition")),
        }
        Ok(())
    }

    // These are local journal facts only. Historical reconstruction generates
    // the same envelopes for comparison and never calls submit_ioc.
    fn transport(&mut self, order: &ApprovedOrderRef, now: &LogicalTime) -> Result<()> {
        if self.responses.len() >= MAX_DECISIONS {
            return Err(mismatch("local order limit"));
        }
        let mono = MonoTime::new("local", now.ticks_ns);
        for kind in [TransportKind::WriterStarted, TransportKind::HandedOff] {
            self.transport_seq += 1;
            self.core.install_transport_fact(
                &TransportFact {
                    writer_id: "local".into(),
                    writer_sequence: self.transport_seq,
                    attempt_id: SendAttemptId::derive(order.logical_order_id, 1, 0),
                    logical_order_id: order.logical_order_id,
                    kind,
                    wire_digest: Digest::of_json(&order.to_json()),
                    clock: mono.clone(),
                    causal_ref: None,
                },
                now,
                &mono,
            )?;
        }
        self.journal.extend(self.core.drain_events());
        Ok(())
    }

    fn settle(
        &mut self,
        order: &ApprovedOrderRef,
        reports: &[VenueReport],
        now: &LogicalTime,
        durable_end: Option<usize>,
    ) -> Result<bool> {
        let mono = MonoTime::new("local", now.ticks_ns);
        let mut boundary = false;
        for report in reports {
            // One venue report may emit a fill and a terminal event together.
            // A split inside a single report cannot justify a receipt tail.
            boundary |= durable_end == Some(self.journal.len());
            if let Some(profile) = &mut self.charges {
                profile.apply_report(&mut self.core, order, report, self.processed, now, &mono)?;
            } else {
                self.core.apply_report(report, now, &mono)?;
            }
            self.journal.extend(self.core.drain_events());
        }
        self.responses
            .push(Json::object().set("order", order.to_json()).set(
                "reports",
                Json::array(reports.iter().map(VenueReport::to_json).collect()),
            ));
        Ok(boundary)
    }

    fn balanced(&self) -> Result<()> {
        let ledger = self.core.ledger();
        let (base, quote) = self.terms.assets();
        if self
            .core
            .orders()
            .any(|(_, o)| o.is_open() || !o.terminal_fills_complete())
            || self.core.seq() != self.journal.len() as u64
            || self.venue.seen_client_orders.len() != self.responses.len()
        {
            return Err(mismatch("incomplete local order or journal"));
        }
        // The counterparty already received each deferred charge. Until
        // corroborated it is still reserved in the original owner's book.
        let held = self
            .charges
            .as_ref()
            .map_or(Ok(Cash::ZERO), |p| p.held(self.processed, None))?;
        for (asset, initial) in [
            (base, self.opening_base),
            (
                quote,
                self.opening_quote
                    .checked_add(self.capital)?
                    .checked_add(held)?,
            ),
        ] {
            if ledger.suspense(asset) != Cash::ZERO
                || ledger
                    .total(asset)?
                    .checked_add(self.venue.ledger.unallocated(asset))?
                    != initial
            {
                return Err(mismatch("local asset conservation"));
            }
            for actor in &self.actors {
                let book = ledger
                    .strategy(&actor.manifest.strategy_id)
                    .ok_or_else(|| mismatch("local book"))?;
                let bal = book.assets.balance(asset);
                let reserved = match &self.charges {
                    Some(p) if asset == quote => {
                        p.held(self.processed, Some(actor.manifest.strategy_id.as_str()))?
                    }
                    _ => Cash::ZERO,
                };
                if bal.reserved != reserved || bal.settlement_due != Cash::ZERO {
                    return Err(mismatch("unsettled local funds"));
                }
            }
        }
        Ok(())
    }

    fn report(&self, submissions: usize) -> Result<Json> {
        self.report_at(submissions, false)
    }

    fn report_at(&self, submissions: usize, target_expired: bool) -> Result<Json> {
        let mut workers = Json::object();
        let mut strategies = Json::object();
        let mut programs = Json::object();
        let mut fees = Cash::ZERO;
        let ledger = self.core.ledger();
        let (base, quote) = self.terms.assets();
        for actor in &self.actors {
            let id = &actor.manifest.strategy_id;
            let book = ledger.strategy(id).ok_or_else(|| mismatch("local book"))?;
            let bytes = actor.state.to_bytes();
            workers = workers.set(
                id.as_str(),
                Json::parse(std::str::from_utf8(&bytes).map_err(|_| mismatch("worker encoding"))?)?,
            );
            programs = programs.set(id.as_str(), Json::str(actor.manifest.artifact_digest.hex()));
            fees = fees.checked_add(book.fees_paid)?;
            strategies = strategies.set(
                id.as_str(),
                Json::object()
                    .set("cash", money(book.assets.balance(quote).free))
                    .set("base", money(book.assets.balance(base).free))
                    .set("lot_cost", money(book.lot_cost(base)?))
                    .set("fees", money(book.fees_paid))
                    .set("realized", money(book.realized_pnl)),
            );
        }
        let inventory = ledger.total(base)?;
        let cash = ledger.total(quote)?;
        let (equity, mark, valuation) = match self.mark {
            Some(_) if target_expired && !inventory.is_zero() => (None, Json::Null, "STALE"),
            Some(_) if target_expired => (Some(cash), Json::Null, "CASH_ONLY"),
            Some(mark) => (
                Some(cash.checked_add(
                    mark.mul_qty_floor(myrmeon_core::ledger::cash_to_qty(inventory)?)?,
                )?),
                Json::str(mark.to_canonical()),
                "BEST_BID",
            ),
            None if self.signal.is_some() && self.total == 0 && inventory.is_zero() => {
                (Some(cash), Json::Null, "CASH_ONLY")
            }
            _ => return Err(mismatch("missing bid mark")),
        };
        let portfolio = Json::object()
            .set("strategies", strategies)
            .set("cash", money(cash))
            .set("unallocated", money(ledger.unallocated(quote)))
            .set("base", money(inventory))
            .set("fees", money(fees))
            .set("mark", mark)
            .set("valuation", Json::str(valuation))
            .set("equity", equity.map_or(Json::Null, money))
            .set(
                "pnl",
                equity
                    .map(|x| x.checked_sub(self.capital))
                    .transpose()?
                    .map_or(Json::Null, money),
            )
            .set("base_asset", Json::str(base.as_str()))
            .set("quote_asset", Json::str(quote.as_str()));
        let base_report = Json::object().set("schema", Json::str(self.result_schema));
        let base_report = if let Some(signal) = &self.signal {
            base_report
                .set("schedule_sha256", Json::str(self.schedule.hex()))
                .set("signal", signal.report.clone())
                .set(
                    "target_status",
                    Json::str(if self.total == 0 {
                        "MISSING"
                    } else if target_expired {
                        "STALE"
                    } else {
                        "PRESENT"
                    }),
                )
        } else if matches!(
            self.result_schema,
            "local-cash-result/2" | "local-cash-result/3" | charges::RESULT
        ) {
            base_report.set("schedule_sha256", Json::str(self.schedule.hex()))
        } else {
            base_report
        };
        let report = base_report
            .set(
                "status",
                Json::str(if self.processed == self.total {
                    "COMPLETE"
                } else {
                    "PREFIX"
                }),
            )
            .set("mode", Json::str(self.mode.as_str()))
            .set("model", Json::str("local-spot-quote-ioc/1"))
            .set("input_sha256", Json::str(self.request.hex()))
            .set("terms_sha256", Json::str(self.terms.digest().hex()))
            .set("programs", programs)
            .set("processed", Json::int(self.processed as i64))
            .set("orders", Json::int(self.responses.len() as i64))
            .set("trades", Json::int(self.venue.trades.len() as i64))
            .set("submissions", Json::int(submissions as i64))
            .set("portfolio", portfolio)
            .set("workers", workers)
            .set("responses", Json::array(self.responses.clone()))
            .set(
                "journal",
                Json::array(self.journal.iter().map(DomainEvent::to_json).collect()),
            )
            .set("checkpoint", self.core.compact_recovery_image()?);
        match &self.charges {
            Some(p) => p.project(report, self.processed),
            None => Ok(report),
        }
    }
}

fn money(value: Cash) -> Json {
    Json::str(value.to_canonical())
}
