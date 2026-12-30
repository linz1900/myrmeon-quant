//! Interleave reference observations with a funded spot stream. Input order
//! breaks ties at equal visibility times. Only a target can consume a sample.
use super::*;
use crate::local_depth::inspect::catalog_binding;

struct Origin {
    first: i64,
    generation: i64,
}

impl Origin {
    fn read(value: &Json) -> Result<Self> {
        let first = value.int_field("first_sequence")?;
        let generation = value.int_field("source_generation")?;
        if first <= 0 || generation <= 0 {
            return Err(mismatch("invalid signal stream origin"));
        }
        Ok(Self { first, generation })
    }

    fn check(&self, row: &Json, dated: bool, index: usize) -> Result<()> {
        let (seq, generation) = if dated {
            ("sequence", "generation")
        } else {
            ("source_sequence", "source_generation")
        };
        if self.first.checked_add(index as i64) != Some(row.int_field(seq)?)
            || self.generation != row.int_field(generation)?
        {
            return Err(mismatch("unexpected signal stream book"));
        }
        Ok(())
    }
}

struct Frame<'a> {
    book: &'a Json,
    target: bool,
    at: i64,
}

impl<'a> Frame<'a> {
    fn read(frame: &'a Json, dated: bool) -> Result<Self> {
        frame.config_fields("signal stream event", &["side", "book"])?;
        let book = field(frame, "book")?;
        let target = match frame.str_field("side")? {
            "TARGET" => true,
            "REFERENCE" => false,
            _ => return Err(mismatch("invalid signal stream side")),
        };
        let at = book.int_field(if dated && !target {
            "visible_ns"
        } else {
            "available_at_ns"
        })?;
        Ok(Self { book, target, at })
    }
}

struct Observer {
    origin: Origin,
    dated: bool,
    tracker: signal::Tracker,
    count: usize,
    pending: bool,
}

impl Observer {
    fn new(config: &Json, raw: &Json, at: i64) -> Result<Self> {
        let origin = Origin::read(raw)?;
        let source = field(config, "reference")?;
        let dated = match source.str_field("schema")? {
            "local-session-inspection/1" => {
                if field(source, "source")?.int_field("generation")? != origin.generation {
                    return Err(mismatch("reference generation"));
                }
                true
            }
            "local-depth-inspection/1" => false,
            _ => return Err(mismatch("invalid stream reference")),
        };
        let native = if dated {
            raw.config_fields("session origin", &["first_sequence", "source_generation"])?;
            None
        } else {
            raw.config_fields(
                "spot origin",
                &["first_sequence", "source_generation", "native"],
            )?;
            Some(InstrumentId::new(raw.str_field("native")?)?)
        };
        if source.get("rows").is_some() || source.get("as_of_ns").is_some() {
            return Err(mismatch("prefilled stream reference"));
        }

        Ok(Self {
            origin,
            dated,
            tracker: signal::Tracker::new(config, native, at)?,
            count: 0,
            pending: false,
        })
    }

    fn observe(&mut self, frame: &Frame<'_>) -> Result<(signal::Signal, bool)> {
        if !frame.target {
            self.origin.check(frame.book, self.dated, self.count)?;
            self.count += 1;
            self.pending = true;
        }
        let observation = self
            .tracker
            .advance((!frame.target).then_some(frame.book), frame.at)?;
        let eligible = frame.target && std::mem::take(&mut self.pending);
        Ok((observation, eligible))
    }
}

fn cursor(
    run: &Run<'_>,
    pin: Digest,
    rows: Vec<Json>,
    total: usize,
    target_expired: bool,
) -> Result<Json> {
    let mut report = run.report_at(run.responses.len() - run.row_start, target_expired)?;
    if rows.len() < total {
        report = report.set("status", Json::str("PREFIX"));
    }
    Ok(Json::object()
        .set("schema", Json::str("local-signal-cursor/1"))
        .set("header_sha256", Json::str(pin.hex()))
        .set("rows", Json::array(rows))
        .set("report", report))
}

pub(super) fn run(
    input: &mut impl BufRead,
    output: &mut impl Write,
    header: &Json,
    pin: Digest,
    previous: Option<Digest>,
) -> Result<()> {
    header.config_fields(
        "signal stream",
        &[
            "schema",
            "template",
            "reference_origin",
            "target_origin",
            "count",
        ],
    )?;
    let total = header.uint_field::<usize>("count")?;
    let template = field(header, "template")?;
    template.config_fields(
        "signal stream template",
        &["schema", "target", "execution", "signal"],
    )?;
    let execution = field(template, "execution")?;
    let target = field(template, "target")?;
    if !(1..=MAX_DECISIONS).contains(&total)
        || template.str_field("schema")? != "local-signal-run/1"
        || target.str_field("schema")? != "local-cash-run/3"
        || target.get("rows").is_some()
        || target.get("as_of_ns").is_some()
    {
        return Err(mismatch("signal stream template"));
    }
    let target_origin = field(header, "target_origin")?;
    target_origin.config_fields("target origin", &["first_sequence", "source_generation"])?;
    let target_origin = Origin::read(target_origin)?;
    let config = field(template, "signal")?;
    let dated = field(config, "reference")?.str_field("schema")? == "local-session-inspection/1";
    let contract = Contract::read(target, pin)?;
    let (catalog, binding) = catalog_binding(target)?;
    let role = DepthRole::Simulation;
    LocalDepth::validate_binding(&binding, role)?;
    let prior = previous
        .map(|p| line(input, REPORT_LIMIT, Some(p)))
        .transpose()?;
    let mut rows = match &prior {
        Some(doc) => {
            let rows = array(doc, "rows")?;
            if doc.str_field("schema")? != "local-signal-cursor/1"
                || doc.str_field("header_sha256")? != pin.hex()
                || !(1..=total).contains(&rows.len())
            {
                return Err(mismatch("signal stream cursor identity"));
            }
            rows.to_vec()
        }
        None => vec![next(input, pin)?],
    };
    let first = Frame::read(&rows[0], dated)?.at;
    let mut observer = Observer::new(config, field(header, "reference_origin")?, first)?;
    let native = InstrumentId::new(execution.str_field("native")?)?;
    let resolve = |at| catalog.resolve(&binding.venue, binding.product, &native, at, at);
    let terms = resolve(first)?;
    if terms.id().listing != binding.instrument {
        return Err(mismatch("signal stream target listing"));
    }
    let mut run = Run::open(target, pin, contract.mode, terms, 0)?;
    let timeline = run.core.timeline().clone();
    let clock = VirtualClock::new(timeline.clone(), 0);
    let mut feed = IncrementalDepth::new(binding.clone(), role, timeline.clone());
    let mut opening = prior.as_ref().map(|_| run.core.clone());
    let mut after = previous.unwrap_or(pin);
    let mut size = header.canonical_bytes().len();
    let mut time = first;
    let mut target_deadline = None;
    for i in 0..total {
        if i == rows.len() {
            rows.push(next(input, after)?);
        }
        let raw = &rows[i];
        let frame = Frame::read(raw, observer.dated)?;
        let bytes = raw.canonical_bytes();
        size += bytes.len();
        if size > INPUT_LIMIT || frame.at < time || resolve(frame.at)?.digest() != terms.digest() {
            return Err(mismatch("signal stream length, time or revision"));
        }
        time = frame.at;
        if i + 1 == total {
            end(input)?;
        }
        let (signal, eligible) = observer.observe(&frame)?;
        signal.validate_binding(target, execution)?;
        run.request = Digest::of_json(&Json::array(vec![
            Json::str(run.request.hex()),
            Json::str(Digest::of(&bytes).hex()),
        ]));
        run.bind_stream_signal(signal, execution, raw, eligible)?;
        run.row_start = run.responses.len();
        if frame.target {
            target_origin.check(frame.book, false, run.processed)?;
            let now = LogicalTime::new(timeline.clone(), time);
            let event = feed.push(&catalog, frame.book, &now)?;
            run.total += 1;
            let cut = run.apply_book(&event, &binding, &clock)?;
            target_deadline = Some(cut.cut_ref.original_deadline_ns);
            if let (Some(_), Some(doc)) = (&opening, &prior) {
                let report = field(doc, "report")?;
                run.audit_book(
                    &event,
                    &cut,
                    array(report, "journal")?,
                    array(report, "responses")?,
                    None,
                    &mut None,
                )?;
            } else {
                run.process(&event, &cut, &clock)?;
            }
        } else {
            run.balanced()?;
        }

        if opening.is_some() && i + 1 < rows.len() {
            continue;
        }
        let rebuilt = cursor(
            &run,
            pin,
            rows,
            total,
            target_deadline.is_some_and(|d| time > d),
        )?;
        if let Some(core) = opening.take() {
            // Restore, including a pending unconsumed reference, without
            // invoking the simulator's placement path on any historical row.
            if Some(&rebuilt) != prior.as_ref() {
                return Err(mismatch("signal stream cursor projection"));
            }
            run.verify_checkpoint(core, field(&rebuilt, "report")?)?;
        } else {
            after = publish(output, &rebuilt.canonical_bytes())?;
        }
        // Reuse the input buffer. Only the bounded cursor serialization
        // and its pin require visiting the full visible prefix again.
        let Json::Object(mut fields) = rebuilt else {
            return Err(mismatch("signal cursor"));
        };
        let Some(Json::Array(prefix)) = fields.remove("rows") else {
            return Err(mismatch("signal prefix"));
        };
        rows = prefix;
    }
    Ok(())
}
