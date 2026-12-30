//! Bounded synthetic cash sessions. Flush each verified prefix before
//! receiving the next book or clock. Dated delivery may still be pending.
//! Neither the input nor the continuation can select a transport or a file.
use super::*;
use crate::local_depth::IncrementalDepth;
use std::io::{BufRead, Write};

mod cross;

fn line(input: &mut impl BufRead, limit: usize, pin: Option<Digest>) -> Result<Json> {
    let mut raw = Vec::new();
    input
        .take((limit + 2) as u64)
        .read_until(b'\n', &mut raw)
        .map_err(|_| mismatch("local stream input"))?;
    if raw.pop() != Some(b'\n') {
        return Err(mismatch("incomplete local stream frame"));
    }
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    if raw.len() > limit || pin.is_some_and(|p| p != Digest::of(&raw)) {
        return Err(mismatch("local stream frame length or pin"));
    }
    let doc =
        Json::parse(std::str::from_utf8(&raw).map_err(|_| mismatch("local stream encoding"))?)?;
    if doc.canonical_bytes() != raw {
        return Err(mismatch("noncanonical local stream frame"));
    }
    Ok(doc)
}

fn next(input: &mut impl BufRead, after: Digest) -> Result<Json> {
    let frame = line(input, INPUT_LIMIT, None)?;
    frame.config_fields("stream frame", &["after_sha256", "row"])?;
    if frame.str_field("after_sha256")? != after.hex() {
        return Err(mismatch("local stream predecessor"));
    }
    Ok(field(&frame, "row")?.clone())
}

fn batch_pin(template: &Json, rows: &[Json]) -> Result<Digest> {
    let last = rows.last().ok_or_else(|| mismatch("empty stream prefix"))?;
    let request = template
        .clone()
        .set("rows", Json::array(rows.to_vec()))
        .set("as_of_ns", field(last, "available_at_ns")?.clone());
    let raw = request.canonical_bytes();
    if raw.len() > INPUT_LIMIT {
        return Err(mismatch("local stream tape limit"));
    }
    Ok(Digest::of(&raw))
}

/// A caller must retain the exact latest cursor and its independent pin.
/// A prefix is published only after all strategies have settled this row.
pub fn run_stream(
    mut input: impl BufRead,
    mut output: impl Write,
    header_pin: &str,
    previous: Option<&str>,
) -> Result<()> {
    let pin = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(mismatch("local stream digest format"));
        }
        Digest::parse_hex(s)
    };
    let header_pin = pin(header_pin)?;
    let prior_pin = previous.map(pin).transpose()?;
    let header = line(&mut input, INPUT_LIMIT, Some(header_pin))?;
    if header.str_field("schema")? == "local-signal-stream/1" {
        return cross::run(&mut input, &mut output, &header, header_pin, prior_pin);
    }
    if header.str_field("schema")? == "local-covered-stream/1" {
        return covered(
            &mut input,
            &mut output,
            &header,
            header_pin,
            prior_pin,
            None,
        );
    }
    header.config_fields(
        "local stream",
        &[
            "schema",
            "template",
            "first_sequence",
            "source_generation",
            "count",
        ],
    )?;
    let total = header.uint_field::<usize>("count")?;
    let first_sequence = header.int_field("first_sequence")?;
    let generation = header.int_field("source_generation")?;
    let template = field(&header, "template")?;
    if header.str_field("schema")? != "local-cash-stream/1"
        || template.str_field("schema")? != "local-cash-run/3"
        || template.get("rows").is_some()
        || template.get("as_of_ns").is_some()
        || !(1..=MAX_DECISIONS).contains(&total)
        || generation <= 0
        || first_sequence <= 0
        || first_sequence.checked_add(total as i64 - 1).is_none()
    {
        return Err(mismatch("local stream contract"));
    }
    let contract = Contract::read(template, header_pin)?;
    let (catalog, binding) = super::super::inspect::catalog_binding(template)?;
    let role = DepthRole::Simulation;
    LocalDepth::validate_binding(&binding, role)?;
    let prior = prior_pin
        .map(|pin| line(&mut input, REPORT_LIMIT, Some(pin)))
        .transpose()?;
    let mut rows = match &prior {
        Some(cursor) => {
            cursor.config_fields(
                "stream cursor",
                &["schema", "header_sha256", "rows", "report"],
            )?;
            let rows = array(cursor, "rows")?;
            if cursor.str_field("schema")? != "local-cash-cursor/1"
                || cursor.str_field("header_sha256")? != header_pin.hex()
                || !(1..=total).contains(&rows.len())
            {
                return Err(mismatch("local stream cursor identity"));
            }
            rows.to_vec()
        }
        None => vec![next(&mut input, header_pin)?],
    };
    let first = &rows[0];
    if first.int_field("source_sequence")? != first_sequence
        || first.int_field("source_generation")? != generation
    {
        return Err(mismatch("local stream origin"));
    }
    let terms = catalog.resolve(
        &binding.venue,
        binding.product,
        &InstrumentId::new(first.str_field("native")?)?,
        first.int_field("occurred_at_ns")?,
        first.int_field("available_at_ns")?,
    )?;
    let mut run = Run::open(
        template,
        batch_pin(template, &rows)?,
        contract.mode,
        terms,
        total,
    )?;
    let timeline = run.core.timeline().clone();
    let clock = VirtualClock::new(timeline.clone(), 0);
    let mut feed = IncrementalDepth::new(binding.clone(), role, timeline.clone());
    let at = |row: &Json| -> Result<LogicalTime> {
        Ok(LogicalTime::new(
            timeline.clone(),
            row.int_field("available_at_ns")?,
        ))
    };
    let mut after = prior_pin.unwrap_or(header_pin);
    if let Some(cursor) = prior {
        // Reconstruct both the source frontier and the original simulator.
        // restore audits economic effects without calling submit_ioc.
        for row in &rows {
            feed.push(&catalog, row, &at(row)?)?;
        }
        let mut source = LocalDepth::load(
            &catalog,
            binding.clone(),
            role,
            at(rows.last().unwrap())?,
            &rows,
        )?;
        let report = field(&cursor, "report")?;
        run = run.restore(report, &mut source, &clock, rows.len())?;
        if report.uint_field::<usize>("submissions")? != run.responses.len() - run.row_start {
            return Err(mismatch("local stream submission count"));
        }
    }
    if run.processed == total {
        return end(&mut input);
    }
    while run.processed < total {
        if run.processed == rows.len() {
            rows.push(next(&mut input, after)?);
            run.request = batch_pin(template, &rows)?;
        }
        let raw = &rows[run.processed];
        let event = feed.push(&catalog, raw, &at(raw)?)?;
        // Validate EOF before the final decision or any COMPLETE output.
        if rows.len() == total {
            end(&mut input)?;
        }
        let cut = run.apply_book(&event, &binding, &clock)?;
        run.process(&event, &cut, &clock)?;
        let cursor = Json::object()
            .set("schema", Json::str("local-cash-cursor/1"))
            .set("header_sha256", Json::str(header_pin.hex()))
            .set("rows", Json::array(rows.clone()))
            .set("report", run.report(run.responses.len() - run.row_start)?)
            .canonical_bytes();
        after = publish(&mut output, &cursor)?;
    }
    Ok(())
}

fn publish(output: &mut impl Write, bytes: &[u8]) -> Result<Digest> {
    if bytes.len() > REPORT_LIMIT {
        return Err(mismatch("local stream cursor limit"));
    }
    output
        .write_all(bytes)
        .and_then(|_| output.write_all(b"\n"))
        .and_then(|_| output.flush())
        .map_err(|_| mismatch("local stream output"))?;
    Ok(Digest::of(bytes))
}

pub fn run_worker_stream(
    mut input: impl BufRead,
    mut output: impl Write,
    worker: &str,
    header: &str,
    cursor: Option<&str>,
) -> Result<()> {
    let digest = |s: &str| {
        let pin = Digest::parse_hex(s)?;
        if pin.hex() != s {
            return Err(mismatch("noncanonical worker stream pin"));
        }
        Ok(pin)
    };
    digest(worker)?;
    let pin = digest(header)?;
    let prior = cursor.map(digest).transpose()?;
    let doc = line(&mut input, INPUT_LIMIT, Some(pin))?;
    covered(&mut input, &mut output, &doc, pin, prior, Some(worker))
}

fn covered(
    input: &mut impl BufRead,
    output: &mut impl Write,
    header: &Json,
    pin: Digest,
    prior: Option<Digest>,
    worker: Option<&str>,
) -> Result<()> {
    use crate::worker::covered::LocalWorker;
    use myrmeon_core::delivery::{ProgramStream, WorkerStream};
    enum Owner {
        Inline(ProgramStream),
        Process(WorkerStream<LocalWorker>),
    }
    let mut run = ProgramStream::open(header, pin)?;
    let mut after = pin;
    if let Some(previous) = prior {
        run = run.restore(&line(input, REPORT_LIMIT, Some(previous))?)?;
        after = previous;
    }
    if run.finished() {
        return end(input);
    }
    let mut owner = match worker {
        None => Owner::Inline(run),
        Some(worker_pin) => {
            Owner::Process(run.attach(|install| LocalWorker::start(worker_pin, install))?)
        }
    };
    loop {
        let frame = line(input, INPUT_LIMIT, None)?;
        frame.config_fields("covered stream frame", &["after_sha256", "event"])?;
        if frame.str_field("after_sha256")? != after.hex() {
            return Err(mismatch("covered stream predecessor"));
        }
        let stream = |o: &Owner| match o {
            Owner::Inline(s) => s.last_frame(),
            Owner::Process(w) => w.stream().last_frame(),
        };
        let last = stream(&owner);
        if last {
            end(input)?;
        }
        let event = field(&frame, "event")?.clone();
        owner = match owner {
            Owner::Inline(s) => Owner::Inline(s.advance(event)?),
            Owner::Process(w) => Owner::Process(w.advance(event)?),
        };
        let cursor = match &owner {
            Owner::Inline(s) => s.cursor()?,
            Owner::Process(w) => w.stream().cursor()?,
        }
        .canonical_bytes();
        if last {
            if let Owner::Process(w) = owner {
                w.into_peer().finish()?;
            }
            return publish(output, &cursor).map(|_| ());
        }
        after = publish(output, &cursor)?;
    }
}

fn end(input: &mut impl BufRead) -> Result<()> {
    if !input
        .fill_buf()
        .map_err(|_| mismatch("local stream end"))?
        .is_empty()
    {
        return Err(mismatch("unexpected local stream suffix"));
    }
    Ok(())
}
