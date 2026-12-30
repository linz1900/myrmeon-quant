//! Local observations only. A feed has no order sink, executable quotes or account.
//! Every accepted row is also a valid input to the registered table reader.
use super::*;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};

const LIMIT: usize = 64 * 1024;

struct Source {
    spec: Json,
    generation: i64,
    sequence: i64,
    previous: Option<Json>,
    received: i64,
    trades: BTreeSet<String>,
}

fn field<'a>(value: &'a Json, key: &str) -> Result<&'a Json> {
    value.get(key).ok_or_else(|| invalid("missing feed field"))
}

impl Source {
    fn new(spec: &Json) -> Result<Self> {
        let mut keys = vec![
            "alias",
            "generation",
            "first_sequence",
            "freshness_ns",
            "units",
            "kind",
        ];
        keys.extend_from_slice(IDENTITY);
        match spec.str_field("kind")? {
            "Bar" | "FundingRate" => {
                require(spec.int_field("period_ns")? > 0, "feed period")?;
                keys.push("period_ns");
            }
            "CustomObservation" => keys.push("name"),
            "CorporateAction" => keys.push("action"),
            _ => {}
        }
        spec.config_fields("local feed binding", &keys)?;
        // Validate every declared source, even if the run ends before its first frame.
        let units = field(spec, "units")?;
        schema(spec, units)?;
        if let Some(volume) = units.get("volume") {
            require(
                matches!(
                    volume.as_str(),
                    Some("SHARES" | "BASE" | "QUOTE" | "CONTRACTS" | "UNKNOWN")
                ),
                "feed volume unit",
            )?;
        }
        for key in IDENTITY {
            text(spec, key)?;
        }
        let generation = spec.int_field("generation")?;
        let first = spec.int_field("first_sequence")?;
        // A delta channel without a separately proved base is not a snapshot.
        require(
            generation > 0
                && first > 0
                && spec.int_field("freshness_ns")? >= 0
                && matches!(
                    spec.str_field("kind")?,
                    "BookSnapshot"
                        | "Quote"
                        | "Trade"
                        | "Bar"
                        | "CustomObservation"
                        | "CorporateAction"
                        | "FundingRate"
                ),
            "unsupported feed binding",
        )?;
        Ok(Self {
            spec: spec.clone(),
            generation,
            sequence: first - 1,
            previous: None,
            received: 0,
            trades: BTreeSet::new(),
        })
    }

    fn accept(&mut self, frame: &Json, frontier: i64, trade_budget: &mut usize) -> Result<()> {
        let row = field(frame, "row")?;
        let generation = frame.int_field("generation")?;
        let sequence = frame.int_field("sequence")?;
        let received = frame.int_field("received_ns")?;
        let event = row.int_field("event_ns")?;
        let visible = row.int_field("visible_ns")?;
        let now = frame.int_field("as_of_ns")?;
        let reset = frame.str_field("operation")? == "RECONNECT";
        require(
            IDENTITY
                .iter()
                .chain(["kind", "units", "period_ns", "name", "action"].iter())
                .all(|key| row.get(key) == self.spec.get(key))
                && now >= frontier
                && event >= 0
                && received >= event
                && received >= self.received
                && visible >= received
                && visible <= now
                && now - event <= self.spec.int_field("freshness_ns")?,
            "source mismatch, stale observation or clock regression",
        )?;
        if reset {
            require(
                self.previous.is_some()
                    && self.generation.checked_add(1) == Some(generation)
                    && sequence == 1
                    && event > frontier,
                "not a fresh reconnect",
            )?;
        } else {
            require(
                frame.str_field("operation")? == "NEXT"
                    && generation == self.generation
                    && self.sequence.checked_add(1) == Some(sequence),
                "feed gap or duplicate",
            )?;
        }

        // Check the seam as well as the current payload. Generation changes
        // are explicit, so only the absolute book identity changes on reconnect.
        let kind = row.str_field("kind")?;
        if kind == "BookSnapshot" {
            require(
                row.int_field("generation")? == generation
                    && row.int_field("sequence")? == sequence,
                "book and source disagree",
            )?;
        }
        let mut pair = Vec::with_capacity(2);
        if let Some(previous) = &self.previous {
            if reset && kind == "BookSnapshot" {
                require(
                    previous.config_array("levels")?.map(Vec::len)
                        == row.config_array("levels")?.map(Vec::len)
                        && previous.get("quality") == row.get("quality"),
                    "book changed on reconnect",
                )?;
                if row.config_array("quality")?.is_some_and(|q| !q.is_empty()) {
                    require(
                        visible - event
                            == previous.int_field("visible_ns")?
                                - previous.int_field("event_ns")?,
                        "visibility model changed",
                    )?;
                }
            } else {
                pair.push(previous.clone());
            }
        }
        pair.push(row.clone());
        validate_rows(&pair, "")?;
        if kind == "Trade" {
            // A provider reconnect never makes an old trade new.
            let id = text(row, "trade_id")?;
            require(
                *trade_budget > 0 && self.trades.insert(id.to_owned()),
                "trade repeated or proof window full",
            )?;
            *trade_budget -= 1;
        }
        self.generation = generation;
        self.sequence = sequence;
        self.received = received;
        self.previous = Some(row.clone());
        Ok(())
    }
}

fn read_line(input: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    let mut raw = Vec::new();
    let n = input
        .take((LIMIT + 2) as u64)
        .read_until(b'\n', &mut raw)
        .map_err(|_| invalid("feed input"))?;
    if n == 0 {
        return Ok(None);
    }
    require(raw.pop() == Some(b'\n'), "truncated feed frame")?;
    if raw.last() == Some(&b'\r') {
        raw.pop();
    }
    require(raw.len() <= LIMIT, "feed frame too large")?;
    Ok(Some(raw))
}

fn parse(line: &[u8]) -> Result<Json> {
    Json::parse(std::str::from_utf8(line).map_err(|_| invalid("feed encoding"))?)
}

/// The caller retains the header and output chain. Replay the original feed
/// to rebuild the same frontier after process loss. A new header is a new run.
pub fn observe(mut input: impl BufRead, mut output: impl Write, pin: &str) -> Result<()> {
    let raw = read_line(&mut input)?.ok_or_else(|| invalid("missing feed header"))?;
    let mut head = Digest::of(&raw);
    require(pin == head.hex(), "feed header digest")?;
    let header = parse(&raw)?;
    header.config_fields("market feed", &["schema", "sources"])?;
    let specs = header
        .config_array("sources")?
        .ok_or_else(|| invalid("no sources"))?;
    require(
        header.str_field("schema")? == "local-market-feed/1" && (1..=64).contains(&specs.len()),
        "feed schema or source count",
    )?;
    let mut sources = BTreeMap::new();
    let mut identities = BTreeSet::new();
    for spec in specs {
        let alias = text(spec, "alias")?;
        let source = Source::new(spec)?;
        let key = IDENTITY
            .iter()
            .chain(["kind", "period_ns", "name", "action"].iter())
            .map(|name| spec.get(name).map(Json::canonical_bytes))
            .collect::<Vec<_>>();
        require(
            identities.insert(key) && sources.insert(alias, source).is_none(),
            "duplicate source",
        )?;
    }
    let mut trade_budget = 1_000_000;
    let mut frontier = 0;
    let mut count = 0_i64;
    while let Some(raw) = read_line(&mut input)? {
        let frame = parse(&raw)?;
        frame.config_fields(
            "observation",
            &[
                "operation",
                "alias",
                "generation",
                "sequence",
                "received_ns",
                "as_of_ns",
                "row",
            ],
        )?;
        let alias = text(&frame, "alias")?;
        let source = sources
            .get_mut(alias)
            .ok_or_else(|| invalid("unregistered alias"))?;
        source.accept(&frame, frontier, &mut trade_budget)?;
        frontier = frame.int_field("as_of_ns")?;
        count = count
            .checked_add(1)
            .ok_or_else(|| invalid("feed cursor exhausted"))?;
        let result = Json::object()
            .set("schema", Json::str("local-market-observation/1"))
            .set("scope", Json::str("local:reference"))
            .set("index", Json::int(count))
            .set("previous_sha256", Json::str(head.hex()))
            .set("frame", frame);
        let bytes = result.canonical_bytes();
        head = Digest::of(&bytes);
        output
            .write_all(&bytes)
            .and_then(|_| output.write_all(b"\n"))
            .and_then(|_| output.flush())
            .map_err(|_| invalid("observation output"))?;
    }
    require(count != 0, "empty observation stream")
}
