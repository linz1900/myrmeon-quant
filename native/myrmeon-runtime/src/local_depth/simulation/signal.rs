//! One comparison at a declared visibility time. A finite run uses the first
//! target cut. A stream selects one cut per new visible reference prefix.
use super::*;
use crate::local_depth::IncrementalDepth;
use myrmeon_core::strategy::CmpOp;

pub(super) struct Signal {
    pub(super) report: Json,
    state: WorkerState,
    visible: Digest,
    at: i64,
    matched: Option<bool>,
    eligible_cut: Option<usize>,
    program: Digest,
}

struct Observed {
    state: WorkerState,
    status: String,
    binding: Digest,
    chain: Digest,
}

pub(in crate::local_depth) fn inspect(document: &Json) -> Result<Json> {
    Ok(Signal::read(document)?.report)
}

fn dated_units(source: &Json, units: &Json) -> Result<()> {
    let terms = field(source, "terms")?;
    let params = field(source, "program")?;
    if terms.str_field("base")? != units.str_field("base")?
        || terms.str_field("quote")? != units.str_field("quote")?
        || params.int_field("fast")? != units.int_field("fast")?
        || params.int_field("slow")? != units.int_field("slow")?
    {
        return Err(mismatch("dated signal units"));
    }
    Ok(())
}

fn dated(source: &Json, units: &Json) -> Result<Observed> {
    dated_units(source, units)?;
    let (report, state) = myrmeon_core::local_series::observe_with_state(source)?;
    let binding = Digest::parse_hex(report.str_field("schedule_sha256")?)?;
    let chain = array(&report, "observations")?
        .last()
        .map(|o| Digest::parse_hex(o.str_field("observation_sha256")?))
        .transpose()?
        .unwrap_or(binding);
    Ok(Observed {
        state,
        binding,
        chain,
        status: report.str_field("status")?.into(),
    })
}

struct SpotObserver {
    catalog: LocalListings,
    spec: SourceBinding,
    native: InstrumentId,
    revision: Digest,
    binding: Digest,
    chain: Digest,
    engine: NativeProgramEngine,
    state: WorkerState,
    deadline: Option<i64>,
}

impl SpotObserver {
    fn open(source: &Json, units: &Json, native: InstrumentId, at: i64) -> Result<Self> {
        source.config_fields(
            "signal reference",
            &["schema", "binding", "as_of_ns", "listings", "rows"],
        )?;
        let (catalog, spec) = super::super::inspect::catalog_binding(source)?;
        LocalDepth::validate_binding(&spec, DepthRole::Reference)?;
        let terms = catalog.resolve(&spec.venue, spec.product, &native, at, at)?;
        if terms.id().listing != spec.instrument
            || terms.assets().0.as_str() != units.str_field("base")?
            || terms.assets().1.as_str() != units.str_field("quote")?
        {
            return Err(mismatch("spot signal units"));
        }
        let revision = terms.digest();
        let binding = Digest::of_json(&Json::array(vec![
            spec.to_json(),
            Json::str(revision.hex()),
        ]));
        let engine = NativeProgramEngine::new(
            Program::default(),
            units.int_field("fast")?,
            units.int_field("slow")?,
        )?;
        Ok(Self {
            catalog,
            spec,
            native,
            revision,
            binding,
            chain: binding,
            engine,
            state: WorkerState::new("local-session-ema/1"),
            deadline: None,
        })
    }

    fn terms(&self, at: i64) -> Result<&SpotTerms> {
        let terms =
            self.catalog
                .resolve(&self.spec.venue, self.spec.product, &self.native, at, at)?;
        if terms.digest() != self.revision {
            return Err(mismatch("changed reference revision"));
        }
        Ok(terms)
    }

    fn push(&mut self, row: &NormalizedMarketEvent) -> Result<()> {
        let cut = cut_for_role(
            row,
            self.terms(row.available_at_ns)?,
            &self.spec,
            &row.logical_time,
            DepthRole::Reference,
        )?;
        if !self.engine.observe_cut(&mut self.state, &cut)? {
            return Err(mismatch("duplicate spot signal"));
        }
        self.deadline = Some(cut.cut_ref.original_deadline_ns);
        self.chain = Digest::of_json(&Json::array(vec![
            Json::str(self.chain.hex()),
            cut.to_json(),
            Json::str(self.state.digest().hex()),
        ]));
        Ok(())
    }

    fn snapshot(&self, at: i64) -> Result<Observed> {
        self.terms(at)?;
        let status = match self.deadline {
            None => "MISSING",
            Some(end) if at > end => "STALE",
            Some(_) => "FRESH",
        };
        Ok(Observed {
            state: self.state.clone(),
            binding: self.binding,
            chain: self.chain,
            status: status.into(),
        })
    }
}

fn spot(source: &Json, units: &Json, at: i64) -> Result<Observed> {
    let rows = array(source, "rows")?;
    let first = rows
        .first()
        .ok_or_else(|| mismatch("missing signal history"))?;
    let native = InstrumentId::new(first.str_field("native")?)?;
    let mut spot = SpotObserver::open(source, units, native, at)?;
    let now = LogicalTime::new(TimelineId::new("local")?, at);
    let mut reader = LocalDepth::load(
        &spot.catalog,
        spot.spec.clone(),
        DepthRole::Reference,
        now,
        rows,
    )?;
    while let Some(row) = HistoricalMarketAdapter::next_event(&mut reader)? {
        spot.push(&row)?;
    }
    spot.snapshot(at)
}

enum Feed {
    Session(myrmeon_core::local_series::SessionObserver),
    Spot(Box<(SpotObserver, IncrementalDepth)>),
}

/// Retain the account-free reader and rule across frames. The reference
/// document is only for the same canonical input pin as standalone inspection.
pub(super) struct Tracker {
    feed: Feed,
    rule: Digest,
    request: Json,
}

impl Tracker {
    pub(super) fn new(doc: &Json, native: Option<InstrumentId>, at: i64) -> Result<Self> {
        let rule = Signal::rule(doc)?;
        let units = field(doc, "units")?;
        let source = field(doc, "reference")?;
        let feed = match (source.str_field("schema")?, native) {
            ("local-session-inspection/1", None) => {
                dated_units(source, units)?;
                Feed::Session(myrmeon_core::local_series::SessionObserver::open(source)?)
            }
            ("local-depth-inspection/1", Some(native)) => {
                let spot = SpotObserver::open(source, units, native, at)?;
                let reader = IncrementalDepth::new(
                    spot.spec.clone(),
                    DepthRole::Reference,
                    TimelineId::new("local")?,
                );
                Feed::Spot(Box::new((spot, reader)))
            }
            _ => return Err(mismatch("signal stream reference binding")),
        };
        let request = doc.clone().set(
            "reference",
            source.clone().set("rows", Json::array(Vec::new())),
        );
        Ok(Self {
            feed,
            rule,
            request,
        })
    }

    pub(super) fn advance(&mut self, row: Option<&Json>, at: i64) -> Result<Signal> {
        let observed = match &mut self.feed {
            Feed::Session(reader) => {
                if let Some(book) = row {
                    reader.push(book)?;
                }
                let (status, _) = reader.status(at)?;
                Observed {
                    state: reader.state().clone(),
                    status: status.into(),
                    binding: reader.schedule(),
                    chain: reader.chain(),
                }
            }
            Feed::Spot(feed) => {
                let (spot, reader) = feed.as_mut();
                if let Some(book) = row {
                    let now = LogicalTime::new(TimelineId::new("local")?, at);
                    spot.push(&reader.push(&spot.catalog, book, &now)?)?;
                }
                spot.snapshot(at)?
            }
        };
        let Json::Object(doc) = &mut self.request else {
            return Err(mismatch("signal request"));
        };
        let Some(Json::Object(source)) = doc.get_mut("reference") else {
            return Err(mismatch("signal source"));
        };
        if let Some(book) = row {
            let Some(Json::Array(rows)) = source.get_mut("rows") else {
                return Err(mismatch("signal rows"));
            };
            rows.push(book.clone());
        }
        source.insert("as_of_ns".into(), Json::int(at));
        Signal::project(&self.request, self.rule, at, observed)
    }
}

impl Signal {
    fn rule(doc: &Json) -> Result<Digest> {
        doc.config_fields("signal", &["schema", "reference", "program", "units"])?;
        let units = field(doc, "units")?;
        units.config_fields("signal units", &["base", "quote", "fast", "slow"])?;
        let raw = field(doc, "program")?;
        let program = Program::from_json(raw)?;
        if doc.str_field("schema")? != "local-signal-inspection/1"
            || program.to_json() != *raw
            || program.rules.len() != 1
            || units.int_field("fast")? != 2
            || units.int_field("slow")? != 4
        {
            return Err(mismatch("signal program or periods"));
        }
        let rule = &program.rules[0];
        let Expr::Compare {
            left: Operand::EmaFast,
            op: CmpOp::Gt,
            right: Operand::EmaSlow,
        } = rule.when
        else {
            return Err(mismatch("signal condition"));
        };
        if !matches!(
            rule.action,
            RuleAction::BuyIoc {
                cash_bps: 1..=10_000,
                price_offset_bps: 0
            }
        ) {
            return Err(mismatch("signal action"));
        }
        let mut manifest = StrategyManifest::with_defaults("local-observer")?;
        manifest.artifact_digest = program.digest();
        program.verify(&manifest)?;

        Ok(program.digest())
    }

    pub(super) fn read(doc: &Json) -> Result<Self> {
        let rule = Self::rule(doc)?;
        let units = field(doc, "units")?;
        let source = field(doc, "reference")?;
        let at = source.int_field("as_of_ns")?;
        let observed = match source.str_field("schema")? {
            "local-session-inspection/1" => dated(source, units)?,
            "local-depth-inspection/1" => spot(source, units, at)?,
            _ => return Err(mismatch("signal reference type")),
        };

        Self::project(doc, rule, at, observed)
    }

    fn project(doc: &Json, program: Digest, at: i64, observed: Observed) -> Result<Self> {
        let units = field(doc, "units")?;
        let state = observed.state;
        let matched =
            (observed.status == "FRESH").then(|| CmpOp::Gt.eval(state.ema_fast, state.ema_slow));
        let binding = Digest::of_json(&Json::array(vec![
            Json::str("local-signal-inspection/1"),
            Json::str(program.hex()),
            units.clone(),
            Json::str(observed.binding.hex()),
        ]));
        let report = Json::object()
            .set("schema", Json::str("local-signal/1"))
            .set("program_sha256", Json::str(program.hex()))
            .set("binding_sha256", Json::str(binding.hex()))
            .set("observation_sha256", Json::str(observed.chain.hex()))
            .set("as_of_ns", Json::int(at))
            .set("status", Json::str(observed.status))
            .set("matched", matched.map_or(Json::Null, Json::Bool))
            .set("ema_fast", money(Cash::from_raw(state.ema_fast)))
            .set("ema_slow", money(Cash::from_raw(state.ema_slow)))
            .set("samples", Json::int(state.samples as i64))
            .set(
                "effective_operations",
                Json::array(vec![Json::str("OBSERVE")]),
            )
            .set("order_reason", Json::str("REFERENCE_ONLY"));
        // A later calendar notice changes the full pin, never this visible decision.
        let visible = Digest::of_json(&report);
        let report = report.set("input_sha256", Json::str(Digest::of_json(doc).hex()));
        Ok(Self {
            report,
            visible,
            state,
            at,
            matched,
            eligible_cut: Some(1),
            program,
        })
    }

    pub(super) fn validate_target(&self, target: &Json, execution: &Json) -> Result<()> {
        self.validate_binding(target, execution)?;
        if target.int_field("as_of_ns")? < self.at {
            return Err(mismatch("signal beyond target horizon"));
        }
        if let Some(row) = array(target, "rows")?.first() {
            if row.int_field("available_at_ns")? != self.at {
                return Err(mismatch("signal and target visibility differ"));
            }
        }
        Ok(())
    }

    pub(super) fn validate_binding(&self, target: &Json, execution: &Json) -> Result<()> {
        execution.config_fields(
            "execution",
            &["venue", "listing", "native", "base", "quote"],
        )?;
        let actors = array(target, "strategies")?;
        if target.str_field("schema")? != "local-cash-run/3"
            || actors.len() != 1
            || Digest::of_json(field(&actors[0], "program")?) != self.program
        {
            return Err(mismatch("signal strategy or version"));
        }
        Ok(())
    }

    pub(super) fn actions(
        &self,
        actor: &mut Actor,
        input: &StrategyInput,
        processed: usize,
    ) -> Result<Vec<Action>> {
        if !actor.engine.observe_cut(&mut actor.state, &input.cut)? {
            return Err(mismatch("duplicate signal target"));
        }
        if self.eligible_cut != Some(processed) || self.matched.is_none() {
            return Ok(vec![Action::NoOrder]);
        }
        // Only the two EMA operands come from the observer. The native rule
        // derives price, amount, route and available cash from the target.
        if input.logical_time.ticks_ns != self.at {
            return Err(mismatch("signal target cut time"));
        }
        let actions = actor.engine.actions_for_observation(&self.state, input)?;
        if self.matched == Some(false) && actions != [Action::NoOrder] {
            return Err(mismatch("inconsistent signal predicate"));
        }
        Ok(actions)
    }
}

impl Run<'_> {
    fn validate_execution(&self, execution: &Json) -> Result<()> {
        let id = self.terms.id();
        let (base, quote) = self.terms.assets();
        if execution.str_field("venue")? != id.venue.as_str()
            || execution.str_field("listing")? != id.listing.as_str()
            || execution.str_field("native")? != self.terms.native().as_str()
            || execution.str_field("base")? != base.as_str()
            || execution.str_field("quote")? != quote.as_str()
        {
            return Err(mismatch("signal execution identity or units"));
        }
        Ok(())
    }

    pub(super) fn bind_stream_signal(
        &mut self,
        mut signal: Signal,
        execution: &Json,
        frame: &Json,
        eligible: bool,
    ) -> Result<()> {
        self.validate_execution(execution)?;
        signal.eligible_cut = eligible.then_some(self.processed + 1);
        // Keep the full header pin for continuation, but bind each decision
        // only to what was visible, including tie order and consumed samples.
        self.schedule = Digest::of_json(&Json::array(vec![
            Json::str("local-signal-stream/1"),
            Json::str(self.schedule.hex()),
            Json::str(signal.visible.hex()),
            execution.clone(),
            Json::str(Digest::of_json(frame).hex()),
            Json::Bool(eligible),
        ]));
        self.result_schema = "local-signal-stream-result/1";
        self.signal = Some(signal);
        Ok(())
    }

    pub(super) fn bind_signal(&mut self, signal: Signal, execution: &Json) -> Result<()> {
        self.validate_execution(execution)?;
        self.schedule = Digest::of_json(&Json::array(vec![
            Json::str("local-signal-run/1"),
            Json::str(self.schedule.hex()),
            Json::str(signal.visible.hex()),
            execution.clone(),
        ]));
        self.result_schema = "local-signal-result/1";
        self.signal = Some(signal);
        Ok(())
    }
}

// An empty tape must still have a valid funded route, program and revision.
// Never construct a market cut or inject a quote for this case.
pub(super) fn missing(
    target: &Json,
    pin: Digest,
    mode: Mode,
    signal: Signal,
    execution: &Json,
) -> Result<Json> {
    let (catalog, binding) = super::super::inspect::catalog_binding(target)?;
    LocalDepth::validate_binding(&binding, DepthRole::Simulation)?;
    let native = InstrumentId::new(execution.str_field("native")?)?;
    let at = signal.at;
    let end = target.int_field("as_of_ns")?;
    let resolve = |t| catalog.resolve(&binding.venue, binding.product, &native, t, t);
    let terms = resolve(at)?;
    if terms.id().listing != binding.instrument || terms.digest() != resolve(end)?.digest() {
        return Err(mismatch("missing target identity"));
    }
    let mut session = Run::open(target, pin, mode, terms, 0)?;
    session.bind_signal(signal, execution)?;
    session.balanced()?;
    session.report(0)
}
