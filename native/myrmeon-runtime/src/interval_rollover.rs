//! Read-only interval rollover over normalized Reader JSONL.
pub(crate) mod authority;
mod book_sources;
mod paper;
mod polymarket_books;
pub(crate) mod reference;
mod series;
mod shadow;
use crate::backtest::interval::{binding_key, book_key, project_bound};
use crate::historical_adapter::{ArchiveProjection, IntervalView};
pub use authority::prepare;
use myrmeon_core::{
    json::Json,
    market::{MarketPayload, NormalizedMarketEvent},
    strategy::interval::{
        fingerprint,
        rollover::{Calendar, Input, Observation, Rollover},
    },
};
use serde_json::{json, Value};
pub use series::run_series;
use std::{
    collections::BTreeMap,
    io::{self, BufRead},
    sync::mpsc::{sync_channel, RecvTimeoutError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn decode(line: &str) -> Result<NormalizedMarketEvent> {
    let row = Json::parse(line)?;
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
    Ok(e)
}

#[derive(Default)]
struct Stream {
    view: IntervalView,
    last: Option<NormalizedMarketEvent>,
    rows: Vec<String>,
    ordinal: u64,
    end: i64,
}

impl Stream {
    // The ladder itself is opaque. Retain the latest snapshot and its suffix
    // so the same implementation can rebuild it after process loss.
    fn apply(
        &mut self,
        line: String,
        e: NormalizedMarketEvent,
        proof: Option<ArchiveProjection>,
    ) -> Result<Option<Option<myrmeon_core::fixed::Price>>> {
        if let Some(last) = &self.last {
            if last.binding.authorized_scope != e.binding.authorized_scope
                || last.provenance != e.provenance
                || last.schema_version != e.schema_version
                || last.rules_version != e.rules_version
                || last.logical_time.timeline_id != e.logical_time.timeline_id
            {
                return Err("Reader producer changed".into());
            }
            let key = (e.source_generation, e.source_sequence);
            let prior = (last.source_generation, last.source_sequence);
            if prior == key && last.digest() == e.digest() {
                return Ok(None);
            }
            if prior >= key {
                return Err("Reader sequence conflict".into());
            }
        }
        if let Some(p) = proof {
            if self.last.as_ref().is_none_or(|last| {
                last.source_generation != e.source_generation
                    || last.source_sequence != p.previous_sequence
            }) {
                return Err("projection does not follow the retained book".into());
            }
        }
        let ask = self.view.update_projected(&e, proof)?;
        if !matches!(
            e.payload,
            MarketPayload::Book {
                is_snapshot: false,
                ..
            }
        ) {
            self.rows.clear();
        }
        // Public series workers persist raw frames and recover with a fresh snapshot.
        if !line.is_empty() {
            self.rows.push(line);
        }
        self.ordinal = self
            .ordinal
            .checked_add(1)
            .ok_or("Reader ordinal exhausted")?;
        self.last = Some(e);
        Ok(Some(ask))
    }
}

struct Driver {
    calendar: Calendar,
    core: Rollover,
    streams: BTreeMap<String, Stream>,
    snapshots: BTreeMap<String, Stream>,
    wall: bool,
}

fn emit(row: Value) {
    println!("{row}");
}

impl Driver {
    fn start(header: &Value, wall: bool) -> Result<Self> {
        let calendar: Calendar = serde_json::from_value(header["calendar"].clone())?;
        let mut streams = BTreeMap::new();
        let core = if let Some(cp) = header.get("resume") {
            let state = &cp["state"];
            if state["schema"] != "interval-reader-rollover/1"
                || state["wall"] != wall
                || cp["digest"] != fingerprint(state)
            {
                return Err("Reader checkpoint version/digest".into());
            }
            let core = Rollover::resume(
                calendar.clone(),
                state["core"].clone(),
                header["prefix"]
                    .as_str()
                    .ok_or("missing independent prefix")?,
            )?;
            for (binding, data) in state["streams"].as_object().ok_or("invalid streams")? {
                let mut stream = Stream::default();
                for row in data["rows"].as_array().ok_or("invalid rows")? {
                    let line = row.as_str().ok_or("invalid row")?;
                    stream.apply(line.into(), decode(line)?, None)?;
                }
                stream.end = data["end"].as_i64().ok_or("invalid end")?;
                stream.ordinal = data["ordinal"].as_u64().ok_or("invalid ordinal")?;
                streams.insert(binding.clone(), stream);
            }
            core
        } else {
            Rollover::compile(calendar.clone())?
        };
        Ok(Self {
            calendar,
            core,
            streams,
            snapshots: Default::default(),
            wall,
        })
    }

    fn checkpoint(&self) {
        let streams: BTreeMap<_, _> = self
            .streams
            .iter()
            .map(|(binding, s)| {
                (
                    binding,
                    json!({"rows":s.rows,"ordinal":s.ordinal,"end":s.end}),
                )
            })
            .collect();
        let state = json!({"schema":"interval-reader-rollover/1","wall":self.wall,"core":self.core.checkpoint(),"streams":streams});
        emit(
            json!({"type":"checkpoint","prefix":self.core.input_digest(),
            "resume":{"digest":fingerprint(&state),"state":state}}),
        );
    }

    fn reader(&mut self, line: String, now: Option<i64>) -> Result<Option<Input>> {
        let e = decode(&line)?;
        self.normalized(line, e, now, None)
    }

    fn selected(&self, binding: &str) -> Option<&Stream> {
        self.snapshots.get(binding).or_else(|| self.streams.get(binding))
    }

    fn normalized(
        &mut self, line:String, e:NormalizedMarketEvent, now:Option<i64>, proof:Option<ArchiveProjection>
    ) -> Result<Option<Input>> {
        self.normalize_into(None, line, e, now, proof)
    }
    fn normalize_into(
        &mut self, scratch: Option<&mut BTreeMap<String,Stream>>,
        line: String,
        e: NormalizedMarketEvent,
        now: Option<i64>,
        proof: Option<ArchiveProjection>,
    ) -> Result<Option<Input>> {
        let at = now.unwrap_or(e.available_at_ns);
        if at < e.available_at_ns {
            return Err("future Reader availability".into());
        }
        let book = book_key(&e.binding);
        let exact = binding_key(&e.binding);
        let binding = book.as_ref().unwrap_or(&exact);
        let plan = &self.calendar.template;
        let mut refs = self.calendar.references.iter().filter(|(alias, _)| {
            let key = &plan.sources[*alias].binding;
            key == binding || key == &exact
        });
        let reference = refs.next();
        if refs.next().is_some() {
            return Err("ambiguous reference".into());
        }
        let target = self.core.book_route(binding, at)?;
        let (alias, end) = match (&target, reference) {
            (Some((start, _, name)), None) if book.is_some() => {
                (name, start + self.calendar.duration_ns)
            }
            (None, Some((name, generation))) if *generation == e.source_generation.to_string() => {
                (name, i64::MAX)
            }
            _ => return Err("unbound or ambiguous Reader source or generation".into()),
        };
        let streams = scratch.unwrap_or(&mut self.streams);
        streams.retain(|_, s| s.end > at);
        let stream = streams.entry(binding.clone()).or_default();
        stream.end = end;
        let Some(ask) = stream.apply(line, e, proof)? else {
            return Ok(None);
        };
        let e = stream.last.as_ref().unwrap();
        let src = &plan.sources[alias];
        let key = if target.is_some() {
            binding
        } else {
            &src.binding
        };
        let mut event = project_bound(alias, key, src.synthetic_delay_ns.is_some(), e, ask)?;
        // Source sequences can restart in a new generation. Admission order
        // stays monotone and identity retains the original generation and row.
        event.seq = stream.ordinal;
        event.id = fingerprint(&(e.source_generation, e.source_sequence, e.digest().hex()));
        event.available_at_ns = Some(at);
        let empty_ask = target.is_some()
            && e.occurred_at_ns.is_some()
            && e.continuity.status == myrmeon_core::market::QualityStatus::Complete
            && stream.view.asks(e).is_some_and(|asks| asks.is_empty());
        if empty_ask {
            event.fault = Some(myrmeon_core::strategy::interval::Fault::NoAsk);
        }
        let verified = empty_ask || event.fault.is_none();
        let observation = if let Some((start_ns, market_id, _)) = target {
            Observation::Book {
                market_id,
                start_ns,
                binding: binding.clone(),
                verified,
                event,
            }
        } else {
            Observation::Reference {
                binding: plan.sources[alias].binding.clone(),
                generation: e.source_generation.to_string(),
                verified,
                event,
            }
        };
        Ok(Some(Input {
            available_at_ns: at,
            observation,
        }))
    }
}

pub fn worker(wall: bool) -> Result<()> {
    let mut lines = io::BufReader::new(io::stdin()).lines();
    let header: Value = serde_json::from_str(&lines.next().ok_or("missing rollover header")??)?;
    let mut driver = Driver::start(&header, wall)?;
    let end = header["through_ns"].as_i64().ok_or("missing through_ns")?;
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
    if wall && end < base {
        return Err("shadow horizon has elapsed".into());
    }
    loop {
        let line = if wall {
            let at = now();
            driver.core.advance(at.min(end), Some(at), emit)?;
            if at >= end {
                break;
            }
            let delay = Duration::from_nanos((driver.core.next_ns().min(end) - at) as u64);
            match rx.recv_timeout(delay) {
                Ok(line) => line?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(delay);
                    continue;
                }
            }
        } else {
            match rx.recv() {
                Ok(line) => line?,
                Err(_) => {
                    driver.core.advance(end, None, emit)?;
                    break;
                }
            }
        };
        let row: Value = serde_json::from_str(&line)?;
        if row == json!({"checkpoint":true}) {
            driver.checkpoint();
            continue;
        }
        let stamp = wall.then(now);
        if stamp.is_some_and(|at| at > end) {
            continue;
        }
        let input = if row.get("observation").is_some() {
            let mut input: Input = serde_json::from_value(row)?;
            let recorded_reference = !wall
                && matches!(
                    &input.observation,
                    Observation::ReferenceGap { .. } | Observation::Reference { .. }
                );
            if !recorded_reference
                && !matches!(
                    input.observation,
                    Observation::Metadata { .. } | Observation::Receipt { .. }
                )
            {
                return Err("expected normalized Reader row".into());
            }
            if let Some(at) = stamp {
                if input.available_at_ns > at {
                    return Err("future metadata or receipt".into());
                }
                input.available_at_ns = at;
            }
            input
        } else {
            let Some(input) = driver.reader(line, stamp)? else {
                continue;
            };
            input
        };
        if input.available_at_ns > end {
            return Err("input beyond horizon".into());
        }
        if let Some(at) = stamp {
            driver.core.advance(at, Some(now()), emit)?;
            driver.core.ingest(input, emit)?;
        } else {
            driver.core.push(input, emit)?;
        }
    }
    Ok(())
}
