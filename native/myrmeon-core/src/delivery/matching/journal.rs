//! Finite, synthetic histories. The independent witness supplies both pins and
//! the exact admitted length. Replaying a prefix returns only an inspection.
//! It cannot advance the clock, attach to a wallet or authorize an order.
pub mod custody;
mod incremental;
pub use incremental::{simulate_next, simulate_next_with_worker};

use super::{bad, field, Session};
use crate::delivery::Delivery;
use crate::event::{DomainEvent, DomainEventType};
use crate::time::{LogicalTime, MonoTime, TimelineId};
use crate::{Digest, Json, LogicalRunId, Result, RiskDomainId};
use std::collections::BTreeMap;

// Decode only this bounded simulation shape. Authenticating the predecessor
// and the economic content still requires the complete witnessed prefix.
pub(crate) fn valid_envelope(e: &DomainEvent) -> bool {
    let Some(source) = e.payload.get("source") else {
        return false;
    };
    let key = if source.str_field("type") == Ok("BOOK") {
        "visible_ns"
    } else {
        "at_ns"
    };
    e.domain_id.as_str() == "dated"
        && (1..=e.sequence).contains(&e.stream_epoch)
        && (1..=128).contains(&e.sequence)
        && e.logical_run.as_str() == "local-covered"
        && e.provenance == "local:simulation"
        && e.logical_time.timeline_id.as_str() == "local-covered"
        && source.int_field(key) == Ok(e.logical_time.ticks_ns)
        && e.mono_time == MonoTime::new("local-covered-simulated", e.sequence as i64)
        && e.auth_generation == 0
        && e.financial_revision <= e.sequence
        && e.strategy_instance.is_none()
        && e.fill_ref.is_none()
        && e.attempt_ref.is_none()
        && e.order_ref.is_none()
        && e.causal_refs.len() == usize::from(e.sequence > 1)
        && e.payload.str_field("schema") == Ok("local-covered-transition/1")
        && e.payload_digest == Digest::of_json(&e.payload)
}

pub(super) fn post(id: Digest) -> Json {
    Json::object()
        .set("kind", Json::str("POST"))
        .set("id", Json::str(id.hex()))
}

pub(super) fn record(trace: &mut Vec<Json>, d: &Delivery) {
    trace.push(
        Json::object()
            .set("kind", Json::str("COMMIT"))
            .set("obligation", d.obligation()),
    );
    if d.value_ns == d.traded_ns {
        trace.push(post(d.id));
    }
}

/// Custody comes from outside the losing owner. A digest calculated from
/// whatever rows happen to survive is not evidence of completeness.
#[derive(Clone, Copy)]
pub struct Witness {
    pub input: Digest,
    pub through: usize,
    pub archive: Digest,
}

struct Fold<'a> {
    session: Session,
    source: &'a [Json],
    input: Digest,
    trace: Trace,
    count: usize,
}

pub(super) struct Recording {
    trace: Trace,
    pub(super) rows: Vec<DomainEvent>,
}

impl Recording {
    pub(super) fn new(session: &mut Session) -> Self {
        Self {
            trace: Trace::new(session),
            rows: Vec::new(),
        }
    }

    pub(super) fn push(
        &mut self,
        session: &mut Session,
        source: &Json,
        report: &Json,
        before: usize,
        header: Digest,
    ) -> Result<()> {
        self.rows.push(
            self.trace
                .transition(session, source, report, before, header, 1, true)?,
        );
        Ok(())
    }
}

struct Trace {
    prior: Option<Digest>,
    ledger: Digest,
    orders: BTreeMap<String, Digest>,
    revision: u64,
}

impl<'a> Fold<'a> {
    fn open(doc: &'a Json, pin: Digest) -> Result<Self> {
        // Every boundary binds a complete reporting projection. Keep this
        // bounded research format well below the ordinary simulator limit.
        let source = doc
            .config_array("events")?
            .filter(|rows| (1..=128).contains(&rows.len()))
            .ok_or(bad("delivery Journal length"))?;
        let bytes = doc.canonical_string();
        if bytes.len() > 1_048_576 || Digest::of(bytes.as_bytes()) != pin {
            return Err(bad("delivery Journal experiment"));
        }
        let mut session = Session::open(doc)?;
        let trace = Trace::new(&mut session);
        Ok(Self {
            session,
            source,
            input: pin,
            trace,
            count: 0,
        })
    }

    fn step(&mut self, epoch: u64) -> Result<(DomainEvent, Json)> {
        let source = self
            .source
            .get(self.count)
            .ok_or(bad("end of delivery Journal"))?;
        let before = self.session.fills.len();
        self.session.apply(source, self.count)?;
        self.count += 1;
        let report = self
            .session
            .report(self.input, self.count, self.source.len())?;
        let event = self.trace.transition(
            &mut self.session,
            source,
            &report,
            before,
            self.input,
            epoch,
            false,
        )?;
        Ok((event, report))
    }

    fn restore(doc: &'a Json, rows: &Json, witness: Witness) -> Result<(Self, Option<Json>)> {
        let mut fold = Self::open(doc, witness.input)?;
        let raw = rows.as_array().ok_or(bad("delivery Journal rows"))?;
        if raw.len() != witness.through
            || raw.len() > fold.source.len()
            || Digest::of_json(rows) != witness.archive
        {
            return Err(bad("delivery Journal custody"));
        }
        let mut last = None;
        for original in raw {
            let (expected, report) = fold.step(1)?;
            // Includes even envelope fields that the ordinary decoder ignores.
            if original != &expected.to_json() {
                return Err(bad("delivery Journal reconstruction"));
            }
            last = Some(report);
        }
        Ok((fold, last))
    }
}

/// Read-only. Even a valid empty archive has no economic observation.
pub fn inspect(doc: &Json, rows: &Json, witness: Witness) -> Result<Json> {
    if doc.str_field("schema")? == "local-covered-stream/1" {
        return incremental::inspect(doc, rows, witness);
    }
    Fold::restore(doc, rows, witness)?
        .1
        .ok_or(bad("empty delivery Journal"))
}

/// Explicit simulation only. Return just the proposed suffix. A caller must
/// supply the witnessed old rows again, including for the empty opening.
pub fn simulate_suffix(
    doc: &Json,
    rows: &Json,
    witness: Witness,
    end: usize,
) -> Result<Vec<DomainEvent>> {
    let (mut fold, _) = Fold::restore(doc, rows, witness)?;
    if end <= fold.count || end > fold.source.len() {
        return Err(bad("invalid delivery Journal advance"));
    }
    (fold.count..end)
        .map(|_| fold.step(1).map(|(event, _)| event))
        .collect()
}

// Both finite and incremental experiments record the same economic deltas.
// Only incremental histories have a stable header and a changing visible input.
impl Trace {
    fn new(session: &mut Session) -> Self {
        session.effects = Some(Vec::new());
        Self {
            prior: None,
            ledger: Digest::of_json(&session.account.ledger.to_state_json()),
            orders: BTreeMap::new(),
            revision: 0,
        }
    }

    fn transition(
        &mut self,
        session: &mut Session,
        source: &Json,
        report: &Json,
        before: usize,
        input: Digest,
        epoch: u64,
        visible: bool,
    ) -> Result<DomainEvent> {
        let count = report.uint_field::<u64>("through")?;
        let ledger = Digest::of_json(field(report, "ledger")?);
        let effects = session
            .effects
            .replace(Vec::new())
            .ok_or(bad("missing delivery trace"))?;
        if self.ledger != ledger || !effects.is_empty() {
            self.revision += 1;
            self.ledger = ledger;
        }
        let mut orders = Vec::new();
        for row in report
            .config_array("orders")?
            .ok_or(bad("missing order projection"))?
        {
            let digest = Digest::of_json(row);
            if self.orders.insert(row.str_field("id")?.to_owned(), digest) != Some(digest) {
                orders.push(row.clone());
            }
        }
        let mut payload = Json::object()
            .set("schema", Json::str("local-covered-transition/1"))
            .set("input", Json::str(input.hex()))
            .set("source", source.clone())
            .set("prefix", Json::str(session.prefix.hex()))
            .set("orders", Json::array(orders))
            .set("fills", Json::array(session.fills[before..].to_vec()))
            .set("effects", Json::array(effects))
            .set("report", Json::str(Digest::of_json(report).hex()));
        if visible {
            payload = payload.set("visible_input", field(report, "input")?.clone());
        }
        let event = DomainEvent::issue(
            RiskDomainId::new("dated")?,
            epoch,
            count,
            DomainEventType::LocalCoveredTransition,
            payload,
            None,
            None,
            None,
            None,
            LogicalRunId::new("local-covered")?,
            0,
            self.revision,
            self.prior.into_iter().collect(),
            LogicalTime::new(TimelineId::new("local-covered")?, session.now),
            MonoTime::new("local-covered-simulated", count as i64),
            "local:simulation",
        );
        self.prior = Some(event.event_id);
        Ok(event)
    }
}
