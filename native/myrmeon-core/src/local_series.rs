//! Account-free research over an explicitly versioned session and depth tape.
//! The only strategy transition here is native observation. There is no
//! account view, decision receipt, execution capability or market writer.
use crate::event::{ExactCutRef, Level, MarketCut, MAX_CUT_DEPTH};
use crate::fixed::SCALE;
use crate::ids::AssetId;
use crate::strategy::{NativeProgramEngine, Program, WorkerState};
use crate::time::{LogicalTime, TimelineId};
use crate::trading_calendar::{BookState, Phase, TradingCalendar};
use crate::{Cash, Digest, EconError, InstrumentId, Json, Price, Qty, Result, ScopeId, VenueId};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Model {
    Security,
    Currency,
}

/// Shared between reference ingestion and the local covered owner. Callers
/// validate the allowed fields of their own envelopes before selecting this.
pub(crate) struct MarketTerms {
    pub model: Model,
    pub base: AssetId,
    pub(crate) tick: Price,
    step: Qty,
    start: i64,
    end: i64,
    known: i64,
}

fn invalid(why: &'static str) -> EconError {
    EconError::InvalidInput(why.into())
}

impl MarketTerms {
    pub(crate) fn read(row: &Json, quote: &AssetId) -> Result<Self> {
        let model = match row.str_field("model")? {
            "cash-security/1" => Model::Security,
            "cash-fx/1" => Model::Currency,
            _ => return Err(EconError::Unsupported("local market model")),
        };
        let base = AssetId::new(row.str_field("base")?)?;
        let tick = Price::parse(row.str_field("tick")?)?;
        let step = Qty::parse(row.str_field("step")?)?;
        let start = row.int_field("from_ns")?;
        let end = row.int_field("until_ns")?;
        let known = row.int_field("available_ns")?;
        if &base == quote
            || row.int_field("revision")? <= 0
            || start < 0
            || start >= end
            || known < 0
            || known >= end
            || !tick.is_positive()
            || !step.is_positive()
            || (model == Model::Security && i128::from(step.raw()) != SCALE)
        {
            return Err(invalid("market version or units"));
        }
        Ok(Self {
            model,
            base,
            tick,
            step,
            start,
            end,
            known,
        })
    }
    pub(crate) fn check_time(
        &self,
        depth: i64,
        visible: i64,
        now: i64,
        max_age: i64,
    ) -> Result<()> {
        if depth < self.start
            || depth < self.known
            || now >= self.end
            || visible < depth
            || visible > now
            || now - depth > max_age
        {
            return Err(invalid("outside visible local market revision or age"));
        }
        Ok(())
    }
    // Validated quantities are integral multiples of the same step at
    // admission and at each visible price. Current depth is not a bound on
    // the number of executions possible after a simulated arrival delay.
    pub(crate) fn execution_bounds(&self, qty: Qty, levels: u32) -> (u32, bool) {
        let n = (qty.raw() / self.step.raw()).min(u64::from(levels)) as u32;
        let exact = (i128::from(self.tick.raw()) * i128::from(self.step.raw())) % SCALE == 0;
        (n, exact)
    }

    pub(crate) fn floor_size(&self, qty: Qty) -> Qty {
        Qty::from_raw(qty.raw() - qty.raw() % self.step.raw())
    }

    pub(crate) fn check_level(&self, price: Price, qty: Qty) -> Result<()> {
        if qty.is_zero()
            || qty.raw() % self.step.raw() != 0
            || !price.is_positive()
            || price.raw() % self.tick.raw() != 0
        {
            return Err(invalid("local market grid"));
        }
        Ok(())
    }
}

fn field<'a>(row: &'a Json, k: &'static str) -> Result<&'a Json> {
    row.get(k).ok_or(EconError::NotFound { what: k })
}

pub(crate) struct DepthBinding {
    pub scope: ScopeId,
    pub listing: InstrumentId,
    pub venue: VenueId,
    pub generation: i64,
    pub age: i64,
    pub revision: Digest,
    pub schedule: Digest,
}

struct Source {
    binding: DepthBinding,
    calendar: TradingCalendar,
    terms: MarketTerms,
}

impl Source {
    fn read(request: &Json) -> Result<Self> {
        let terms = field(request, "terms")?;
        terms.config_fields(
            "observation terms",
            &[
                "listing",
                "revision",
                "from_ns",
                "until_ns",
                "available_ns",
                "base",
                "quote",
                "venue",
                "tick",
                "step",
                "model",
            ],
        )?;
        let source = field(request, "source")?;
        source.config_fields(
            "observation source",
            &["alias", "scope", "generation", "max_age_ns"],
        )?;
        let age = source.int_field("max_age_ns")?;
        let generation = source.int_field("generation")?;
        if source.str_field("scope")? != "local:reference" || generation < 1 || age < 0 {
            return Err(invalid("local reference scope, generation or deadline"));
        }
        let cal = field(request, "calendar")?;
        let calendar = TradingCalendar::read(cal, Digest::of_json(cal))?;
        // The full tape and calendar are retained separately. Future notices
        // and queries never rename an earlier visible observation.
        let schedule = Digest::of_json(&Json::array(vec![
            Json::str("local-session/1"),
            terms.clone(),
            source.clone(),
            field(request, "program")?.clone(),
            field(cal, "id")?.clone(),
            field(cal, "revision")?.clone(),
        ]));
        Ok(Self {
            calendar,
            binding: DepthBinding {
                age,
                generation,
                schedule,
                scope: ScopeId::new(source.str_field("alias")?)?,
                venue: VenueId::new(terms.str_field("venue")?)?,
                listing: InstrumentId::new(terms.str_field("listing")?)?,
                revision: Digest::of_json(terms),
            },
            terms: MarketTerms::read(terms, &AssetId::new(terms.str_field("quote")?)?)?,
        })
    }
}

impl DepthBinding {
    fn levels(&self, terms: &MarketTerms, row: &Json, key: &str) -> Result<Vec<Level>> {
        row.config_array(key)?
            .filter(|a| (1..=MAX_CUT_DEPTH).contains(&a.len()))
            .ok_or(invalid("two-sided observation required"))?
            .iter()
            .map(|v| {
                let level = Level::from_json(v)?;
                if &level.to_json() != v {
                    return Err(invalid("noncanonical depth level"));
                }
                terms.check_level(level.price, level.qty)?;
                Ok(level)
            })
            .collect()
    }

    pub(crate) fn cut(
        &self,
        terms: &MarketTerms,
        calendar: &TradingCalendar,
        row: &Json,
        ceiling: i64,
    ) -> Result<MarketCut> {
        row.config_fields(
            "observation row",
            &[
                "venue",
                "listing",
                "alias",
                "occurrence",
                "generation",
                "sequence",
                "occurred_ns",
                "received_ns",
                "visible_ns",
                "bids",
                "asks",
            ],
        )?;
        let sequence = row.int_field("sequence")?;
        let depth = row.int_field("occurred_ns")?;
        let received = row.int_field("received_ns")?;
        let visible = row.int_field("visible_ns")?;
        if row.str_field("venue")? != self.venue.as_str()
            || row.str_field("listing")? != self.listing.as_str()
            || row.str_field("alias")? != self.scope.as_str()
            || row.int_field("generation")? != self.generation
            || sequence <= 0
            || depth > received
            || received > visible
            || visible > ceiling
        {
            return Err(invalid("invalid observation source or time"));
        }
        terms.check_time(depth, visible, visible, self.age)?;
        calendar.at(visible)?.require_depth(depth)?;
        let occurrence = ScopeId::new(row.str_field("occurrence")?)?;
        let cut = MarketCut {
            venue: self.venue.clone(),
            instrument: self.listing.clone(),
            cut_ref: ExactCutRef {
                scope: self.scope.clone(),
                source_generation: self.generation as u64,
                apply_sequence: sequence as u64,
                source_identity: occurrence.into_string(),
                schedule_digest: self.schedule,
                rules_version: self.revision.hex(),
                occurred_at_ns: Some(depth),
                received_at_ns: received,
                available_at_ns: visible,
                logical_time: LogicalTime::new(TimelineId::new("local-session")?, visible),
                original_deadline_ns: depth
                    .checked_add(self.age)
                    .ok_or(EconError::Overflow("observation deadline"))?,
            },
            bids: self.levels(terms, row, "bids")?,
            asks: self.levels(terms, row, "asks")?,
            last_price: None,
        };
        cut.validate()?;
        Ok(cut)
    }
}

pub(crate) fn continuous(prev: Option<&ExactCutRef>, r: &ExactCutRef) -> bool {
    !prev.is_some_and(|p| {
        r.apply_sequence != p.apply_sequence + 1
            || r.occurred_at_ns < p.occurred_at_ns
            || r.received_at_ns < p.received_at_ns
            || r.available_at_ns < p.available_at_ns
    })
}

/// Return only historical features and an optionally fresh signal. Each
/// observation digest chains the original cut, scope, rule and native state.
pub fn observe(request: &Json) -> Result<Json> {
    observe_with_state(request).map(|(report, _)| report)
}

/// Bounded account-free observations. One source revision, one clock and
/// no target, account state or order permissions. A failed push ends a run.
pub struct SessionObserver {
    src: Source,
    engine: NativeProgramEngine,
    state: WorkerState,
    chain: Digest,
    unique: BTreeSet<String>,
    prev: Option<ExactCutRef>,
    clock: Option<i64>,
}

impl SessionObserver {
    pub fn open(request: &Json) -> Result<Self> {
        request.config_fields(
            "session inspection",
            &[
                "schema", "calendar", "terms", "source", "as_of_ns", "rows", "program",
            ],
        )?;
        if request.str_field("schema")? != "local-session-inspection/1" {
            return Err(EconError::Unsupported("local session schema"));
        }
        let src = Source::read(request)?;
        let program = field(request, "program")?;
        program.config_fields("observation program", &["model", "fast", "slow"])?;
        if program.str_field("model")? != "ema-bid/1" {
            return Err(EconError::Unsupported("observation program"));
        }
        let engine = NativeProgramEngine::new(
            Program { rules: Vec::new() },
            program.int_field("fast")?,
            program.int_field("slow")?,
        )?;

        Ok(Self {
            chain: src.binding.schedule,
            src,
            engine,
            state: WorkerState::new("local-session-ema/1"),
            unique: BTreeSet::new(),
            prev: None,
            clock: None,
        })
    }

    /// Advance at the book's own visibility time. Equal times preserve input order.
    pub fn push(&mut self, row: &Json) -> Result<()> {
        let now = row.int_field("visible_ns")?;
        if self.unique.len() >= 4096 || self.clock.is_some_and(|t| t > now) {
            return Err(invalid("session observation limit or clock"));
        }
        let cut = self
            .src
            .binding
            .cut(&self.src.terms, &self.src.calendar, row, now)?;
        let r = &cut.cut_ref;
        if self.unique.contains(&r.source_identity)
            || !continuous(self.prev.as_ref(), r)
            || !self.engine.observe_cut(&mut self.state, &cut)?
        {
            return Err(invalid("discontinuous observation prefix"));
        }
        self.chain = Digest::of_json(&Json::array(vec![
            Json::str(self.chain.hex()),
            cut.to_json(),
            Json::str(self.state.digest().hex()),
        ]));

        self.unique.insert(r.source_identity.clone());
        self.prev = Some(cut.cut_ref);
        self.clock = Some(now);
        Ok(())
    }

    pub fn status(&mut self, now: i64) -> Result<(&'static str, i64)> {
        if self.clock.is_some_and(|t| t > now) {
            return Err(invalid("reversed observation clock"));
        }
        self.src
            .terms
            .check_time(now, now, now, self.src.binding.age)?;
        let session = self.src.calendar.at(now)?;
        let status = match session.book_state(self.prev.as_ref().and_then(|r| r.occurred_at_ns)) {
            BookState::Ineligible if session.phase == Phase::Halted => "HALTED",
            BookState::Ineligible => "CLOSED",
            BookState::Missing => "MISSING",
            BookState::BeforeOpen => "REOPEN_REQUIRED",
            BookState::Future => return Err(invalid("future book")),
            BookState::CurrentSession
                if self
                    .prev
                    .as_ref()
                    .is_some_and(|r| r.original_deadline_ns < now) =>
            {
                "STALE"
            }
            BookState::CurrentSession => "FRESH",
        };

        self.clock = Some(now);
        Ok((status, session.next_event_ns))
    }

    pub fn state(&self) -> &WorkerState {
        &self.state
    }
    pub fn schedule(&self) -> Digest {
        self.src.binding.schedule
    }
    pub fn chain(&self) -> Digest {
        self.chain
    }
}

/// Return the independently reconstructed observation state for a local rule.
/// This state has no accepted decisions, account or placement capability.
pub fn observe_with_state(request: &Json) -> Result<(Json, WorkerState)> {
    let mut observer = SessionObserver::open(request)?;
    let now = request.int_field("as_of_ns")?;
    let rows = request
        .config_array("rows")?
        .filter(|r| r.len() <= 4096)
        .ok_or(invalid("local observation limit"))?;
    let mut observations = Vec::with_capacity(rows.len());
    for row in rows {
        observer.push(row)?;
        let r = observer
            .prev
            .as_ref()
            .ok_or(invalid("missing observation"))?;
        let state = &observer.state;
        let chain = observer.chain;
        observations.push(
            Json::object()
                .set("occurrence", Json::str(r.source_identity.clone()))
                .set("sequence", Json::int(r.apply_sequence as i64))
                .set("visible_ns", Json::int(r.available_at_ns))
                .set(
                    "ema_fast",
                    Json::str(Cash::from_raw(state.ema_fast).to_canonical()),
                )
                .set(
                    "ema_slow",
                    Json::str(Cash::from_raw(state.ema_slow).to_canonical()),
                )
                .set("samples", Json::int(state.samples as i64))
                .set("observation_sha256", Json::str(chain.hex())),
        );
    }
    let (status, next) = observer.status(now)?;
    let src = &observer.src;
    let state = observer.state;
    let program = field(request, "program")?;
    let signal = if status == "FRESH" {
        use std::cmp::Ordering::*;
        Json::str(match state.ema_fast.cmp(&state.ema_slow) {
            Greater => "UP",
            Less => "DOWN",
            Equal => "FLAT",
        })
    } else {
        Json::Null
    };
    let report = Json::object()
        .set("schema", Json::str("local-session-observation/1"))
        .set("terms_sha256", Json::str(src.binding.revision.hex()))
        .set("calendar_sha256", Json::str(src.calendar.digest().hex()))
        .set("program_sha256", Json::str(Digest::of_json(program).hex()))
        .set("schedule_sha256", Json::str(src.binding.schedule.hex()))
        .set(
            "effective_operations",
            Json::array(vec![Json::str("OBSERVE")]),
        )
        .set("order_reason", Json::str("REFERENCE_ONLY"))
        .set("as_of_ns", Json::int(now))
        .set("status", Json::str(status))
        .set("next_event_ns", Json::int(next))
        .set("signal", signal)
        .set("observations", Json::array(observations));
    Ok((report, state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_query_closes_earlier_visibility_but_allows_ties() {
        let calendar =
            Json::parse(include_str!("../tests/fixtures/trading-calendar.json")).unwrap();
        let doc = Json::parse(
            r#"{
            "schema":"local-session-inspection/1",
            "terms":{"venue":"local-17","listing":"i-17","base":"AAPL","quote":"USD",
                "revision":1,"from_ns":1,"until_ns":2000000000000000000,"available_ns":0,
                "tick":"0.01","step":"1","model":"cash-security/1"},
            "source":{"alias":"feed-7","generation":1,"scope":"local:reference","max_age_ns":1000},
            "program":{"model":"ema-bid/1","fast":2,"slow":4}
        }"#,
        )
        .unwrap()
        .set("calendar", calendar);
        let at = 1773149400000001023;
        let row = Json::parse(
            r#"{
            "venue":"local-17","listing":"i-17","alias":"feed-7","occurrence":"n1",
            "generation":1,"sequence":1,"bids":[{"price":"100","qty":"1"}],
            "asks":[{"price":"101","qty":"1"}]
        }"#,
        )
        .unwrap()
        .set("occurred_ns", Json::int(at - 2))
        .set("received_ns", Json::int(at - 1))
        .set("visible_ns", Json::int(at));
        let mut late = SessionObserver::open(&doc).unwrap();
        assert_eq!(late.status(at + 1).unwrap().0, "MISSING");
        assert!(late.push(&row).is_err());
        assert_eq!(late.state().samples, 0);
        let mut tie = SessionObserver::open(&doc).unwrap();
        assert_eq!(tie.status(at).unwrap().0, "MISSING");
        tie.push(&row).unwrap();
        assert_eq!(tie.status(at).unwrap().0, "FRESH");
        assert!(tie.status(at - 1).is_err());
        assert_eq!(tie.status(at + 999).unwrap().0, "STALE");
    }
}
