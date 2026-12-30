//! Rolling public discovery. Only public Gamma, CLOB metadata and the existing
//! Reader feed are reachable from this runner. No private API or venue writes.
use super::book_sources::{Cursor, Mode, Policy};
use super::*;
use crate::{
    jsonutil::now_ns, market_adapter::RawArchive, polymarket::feed::Feed, reader::ReaderConfig,
};
#[cfg(test)]
use myrmeon_core::market::MarketDataAdapter;
use myrmeon_core::strategy::interval::rollover::Market;
use std::{collections::BTreeSet, path::PathBuf, sync::mpsc::SyncSender, thread};
pub(super) const S: i64 = 1_000_000_000;
const CLOB: &str = "https://clob.polymarket.com";
const GAMMA: &str = "https://gamma-api.polymarket.com/markets/slug/";

#[derive(Clone)]
pub(super) struct Contract {
    pub(super) market: Market,
    pub(super) wire: Value,
    pub(super) family_id: Option<String>,
    pub(super) oracle: Option<String>,
    pub(super) assets: BTreeMap<String, String>,
    pub(super) tick: String,
    pub(super) minimum: String,
    pub(super) bps: i64,
    pub(super) eligible: bool,
    pub(super) observed: i64,
    slug: String,
}
pub(super) enum Msg {
    Reference(Vec<myrmeon_core::strategy::interval::Event>),
    ReferenceGap(Vec<String>, String),
    Found(Contract),
    Frame(i64, Vec<(NormalizedMarketEvent, Option<ArchiveProjection>)>),
    Snapshot(
        i64,
        Vec<(NormalizedMarketEvent, Option<ArchiveProjection>)>,
        String,
        String,
    ),
    Gap(i64, Vec<String>, String),
    Resolved(i64, String, String, String),
    Note(Value),
}

fn get(client: &ureq::Agent, url: &str) -> Result<Value> {
    // Retrying only a read on a transport timeout never resends an order.
    let mut r = match client.get(url).call() {
        Err(ureq::Error::Timeout(_)) => client.get(url).call()?,
        other => other?,
    };
    if r.status() != 200 {
        return Err("metadata status".into());
    }
    Ok(serde_json::from_str(
        &r.body_mut().with_config().limit(1 << 20).read_to_string()?,
    )?)
}
fn timestamp(v: &Value) -> Result<i64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str().ok_or("timestamp")?)?
        .timestamp_nanos_opt()
        .ok_or_else(|| "time range".into())
}
pub(super) fn contract(
    row: &Value,
    details: &Value,
    family: &str,
    start: i64,
    d: i64,
) -> Result<Contract> {
    let slug = format!("{family}{}", start / S);
    if row["slug"] != slug
        || timestamp(&row["eventStartTime"])? != start
        || timestamp(&row["endDate"])? != start + d
        || row["negRisk"] != false
        || row["version"] != "v2"
    {
        return Err("Gamma identity, boundaries or market version".into());
    }
    let mut wire = json!({});
    for k in [
        "id",
        "version",
        "question",
        "slug",
        "conditionId",
        "outcomes",
        "positionIds",
        "clobTokenIds",
        "negRisk",
        "active",
        "closed",
        "acceptingOrders",
        "enableOrderBook",
        "eventStartTime",
        "endDate",
    ] {
        wire[k] = row[k].clone()
    }
    let claims = crate::interval_paper::bound_outcomes(&Json::parse(&wire.to_string())?)?;
    let id = row["conditionId"].as_str().ok_or("condition")?.to_string();
    let mut assets = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let tokens = details["t"].as_array().ok_or("CLOB assets")?;
    if claims.len() != 2 || tokens.len() != 2 || details["v"] != "v2" || details["c"] != id {
        return Err("CLOB identity".into());
    }
    for c in claims {
        if !tokens
            .iter()
            .any(|x| x["t"] == c.asset_id && x["o"] == c.outcome)
        {
            return Err("CLOB outcome mismatch".into());
        }
        bindings.insert(
            c.outcome.clone(),
            format!("polymarket/PREDICTION_CLAIM/{}/BOOK", c.instrument.as_str()),
        );
        assets.insert(c.outcome, c.asset_id);
    }
    let fd = &details["fd"];
    let rate = myrmeon_core::Price::parse(&fd["r"].to_string())?.raw();
    if assets.len() != 2
        || fd["e"] != 1
        || fd["to"] != true
        || row["feesEnabled"] != true
        || myrmeon_core::Price::parse(&row["feeSchedule"]["rate"].to_string())?.raw() != rate
        || row["feeSchedule"]["exponent"] != 1
        || !(0..=100_000_000).contains(&rate)
        || rate % 10_000 != 0
        || !details["mts"].as_f64().is_some_and(|x| x > 0. && x < 1.)
        || !details["mos"].as_f64().is_some_and(|x| x > 0.)
    {
        return Err("unverified terms".into());
    }
    Ok(Contract {
        market: Market {
            start_ns: start,
            end_ns: start + d,
            family: family.into(),
            id,
            bindings,
        },
        family_id: row["events"].as_array().and_then(|es| match es.as_slice() {
            [e] if e["slug"] == slug => e["seriesSlug"].as_str().map(String::from),
            _ => None,
        }),
        oracle: row["resolutionSource"].as_str().map(String::from),
        wire,
        assets,
        tick: details["mts"].to_string(),
        minimum: details["mos"].to_string(),
        bps: rate / 10_000,
        eligible: row["active"] == true
            && row["closed"] == false
            && row["acceptingOrders"] == true
            && row["enableOrderBook"] == true
            && details["ao"] == true
            && row["resolutionStatus"] == "active",
        observed: now_ns(),
        slug,
    })
}
pub(super) fn lookup(client: &ureq::Agent, family: &str, start: i64, d: i64) -> Result<Contract> {
    let (row, details) = lookup_rows(client, family, start)?;
    contract(&row, &details, family, start, d)
}
pub(super) fn lookup_proof(
    client: &ureq::Agent,
    family: &str,
    start: i64,
    d: i64,
) -> Result<String> {
    let (row, details) = lookup_rows(client, family, start)?;
    contract(&row, &details, family, start, d)?;
    Ok(json!({"gamma":row,"clob":details}).to_string())
}
fn lookup_rows(client: &ureq::Agent, family: &str, start: i64) -> Result<(Value, Value)> {
    let r = get(client, &format!("{GAMMA}{family}{}", start / S))?;
    let id = r["conditionId"].as_str().ok_or("condition id")?;
    if id.len() != 66 || !id.starts_with("0x") || !id[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("bad condition".into());
    }
    let details = get(client, &format!("{CLOB}/clob-markets/{id}"))?;
    Ok((r, details))
}

fn winner(
    row: &Value,
    clob: &Value,
    id: &str,
    assets: &BTreeMap<String, String>,
) -> Result<Option<String>> {
    if row["conditionId"] != id || clob["condition_id"] != id {
        return Err("settlement condition".into());
    }
    if row["closed"] != true || row["resolutionStatus"] != "resolved" || clob["closed"] != true {
        return Ok(None);
    }
    let prices: Vec<String> = serde_json::from_str(row["outcomePrices"].as_str().ok_or("prices")?)?;
    let names: Vec<String> = serde_json::from_str(row["outcomes"].as_str().ok_or("outcomes")?)?;
    let tokens = clob["tokens"].as_array().ok_or("tokens")?;
    if names.len() != 2
        || names[0] == names[1]
        || tokens.len() != 2
        || !(prices == ["1", "0"] || prices == ["0", "1"])
    {
        return Err("non-binary or incomplete settlement".into());
    }
    for (idx, name) in names.iter().enumerate() {
        let asset = assets.get(name).ok_or("unknown result")?;
        if row["positionIds"][idx] != *asset
            || !tokens.iter().any(|r| {
                r["token_id"] == *asset
                    && r["outcome"] == *name
                    && r["winner"] == (prices[idx] == "1")
            })
        {
            return Err("settlement evidence disagreement".into());
        }
    }
    Ok(Some(names[usize::from(prices[1] == "1")].clone()))
}

// Each Feed owns one outcome and one generation. Its local sequence spans
// books, trades and quotes. Certify omissions only while reading *every* row.
#[derive(Default)]
struct BookProjection {
    seen: Option<u64>,
    book: Option<u64>,
}
impl BookProjection {
    fn observe(&mut self, seq: u64, book: bool) -> Result<Option<ArchiveProjection>> {
        if self
            .seen
            .is_some_and(|prev| prev.checked_add(1) != Some(seq))
        {
            return Err("discontinuous local Reader sequence".into());
        }
        self.seen = Some(seq);
        if !book {
            return Ok(None);
        }
        Ok(self
            .book
            .replace(seq)
            .filter(|prev| seq - prev > 1)
            .map(|previous_sequence| ArchiveProjection {
                previous_sequence,
                last_omitted_book_sequence: None,
            }))
    }
}

// A lone delayed event can arrive on an otherwise healthy stream. Require
// sustained transport lag, then restart the entire pair from fresh snapshots.
#[derive(Default)]
struct LagWatch(Option<i64>);
impl LagWatch {
    fn reset_due(&mut self, limit: Option<i64>, received: i64, event: i64) -> bool {
        if limit.is_none_or(|n| received.saturating_sub(event) <= n) {
            self.0 = None;
            return false;
        }
        received.saturating_sub(*self.0.get_or_insert(received)) >= S / 2
    }
}

pub(super) fn public_reader(
    wire: &Value,
    ins: &str,
    path: &std::path::Path,
    generation: i64,
    until: i64,
) -> Result<ReaderConfig> {
    Ok(ReaderConfig::from_settings(Json::parse(&json!({
        "venue":"polymarket","timeline":"interval-public","wire_public_ws":"OFFICIAL",
        "interval_ms":0,"raw_dir":path,"ready_file":path.join("ready"),"instrument":ins,
        "source_generation":generation,"wire_protocol":"polymarket","authorized_scope":"data:public:polymarket",
        "polymarket_market":wire,"publish_depth":20,"max_reconnects":0,
        "capture_duration_ms":((until-now_ns())/1_000_000).clamp(1,86400000)
    }).to_string())?)?)
}

fn feed(
    c: &Contract,
    labels: &[String],
    path: &std::path::Path,
    compressed: bool,
    reset_ns: Option<i64>,
    until: i64,
    generation: i64,
    tx: &SyncSender<Msg>,
) -> Result<()> {
    let mut sinks = Vec::new();
    // Invalidate both assets before waiting for the socket or verifying the archive.
    let notify = |reason| {
        if now_ns() < until {
            let _ = tx.send(Msg::Gap(
                c.market.start_ns,
                labels
                    .iter()
                    .map(|l| c.market.bindings[l].clone())
                    .collect(),
                reason,
            ));
        }
    };
    let mut notified = false;
    let result = (|| -> Result<()> {
        let mut socket = None;
        let mut feeds = Vec::new();
        let mut projections = Vec::new();
        let mut assets = Vec::new();
        for label in labels {
            let binding = &c.market.bindings[label];
            let ins = binding.split('/').nth(2).ok_or("instrument")?;
            let cfg = public_reader(&c.wire, ins, path, generation, until)?;
            let suffix = if compressed { "jsonl.zst" } else { "jsonl" };
            let raw = RawArchive::spawn(path.join(format!("{ins}-{generation}.{suffix}")), 4096)?;
            sinks.push((label, raw));
            if socket.is_none() {
                socket = Some(Feed::new(&cfg, &sinks.last().unwrap().1)?);
            }
            feeds.push(Feed::new(&cfg, &sinks.last().unwrap().1)?);
            projections.push(BookProjection::default());
            assets.push(c.assets[label].clone());
        }
        let mut socket = socket.ok_or("missing outcome socket")?;
        let mut watch = LagWatch::default();
        let mut worst_queue_ns = 0;
        let mut delayed_frames = 0u64;
        let mut total_frames = 0u64;
        let mut worst_dispatch_ns = 0;
        let outcome = thread::scope(|scope| -> Result<()> {
            let (sender, receiver) = std::sync::mpsc::sync_channel(512);
            let ids = &assets;
            let reader = scope.spawn(move || {
                while now_ns() < until {
                    match socket.receive_frame(ids) {
                        Ok(Some(wire)) => {
                            if sender.send(Ok(wire)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = sender.send(Err(e));
                            break;
                        }
                    }
                }
            });
            let decoded = (|| -> Result<()> {
                for wire in receiver {
                    let wire = wire?;
                    let queued = now_ns().saturating_sub(wire.1);
                    worst_queue_ns = worst_queue_ns.max(queued);
                    total_frames += 1;
                    delayed_frames += u64::from(queued >= 10_000_000);
                    Feed::process_frame(&mut feeds, &assets, wire)?;
                    let mut frame = Vec::new();
                    for ((feed, projection), label) in
                        feeds.iter_mut().zip(&mut projections).zip(labels)
                    {
                        let ins = c.market.bindings[label]
                            .split('/')
                            .nth(2)
                            .ok_or("instrument")?;
                        for e in feed.drain_frame() {
                            if e.continuity.reason == "POLYMARKET_TICK_SIZE_CHANGED" {
                                return Err("POLYMARKET_TICK_SIZE_CHANGED".into());
                            }
                            let is_book = book_key(&e.binding).is_some();
                            if e.source_generation != generation as u64
                                || e.binding.instrument.as_str() != ins
                                || (!is_book
                                    && !matches!(
                                        e.payload,
                                        MarketPayload::Quote { .. } | MarketPayload::Trade { .. }
                                    ))
                            {
                                return Err("unexpected outcome feed projection".into());
                            }
                            let proof = projection.observe(e.source_sequence, is_book)?;
                            if is_book {
                                frame.push((e, proof));
                            }
                        }
                    }
                    if !frame.is_empty() {
                        let received = frame[0].0.received_at_ns;
                        if let Some(t) = frame.iter().filter_map(|(e, _)| e.occurred_at_ns).max() {
                            if watch.reset_due(reset_ns, received, t) {
                                return Err("SUSTAINED_FEED_LAG".into());
                            }
                        }
                        let before = now_ns();
                        tx.send(Msg::Frame(c.market.start_ns, frame))
                            .map_err(|_| "runner stopped")?;
                        worst_dispatch_ns = worst_dispatch_ns.max(now_ns().saturating_sub(before));
                    }
                }
                Ok(())
            })();
            notify(
                decoded
                    .as_ref()
                    .err()
                    .map_or("closed".into(), |e| e.to_string()),
            );
            notified = true;
            decoded?;
            reader.join().map_err(|_| "public socket reader failed")?;
            Ok(())
        });
        emit(
            json!({"type":"socket_summary","start_ns":c.market.start_ns,"generation":generation,"frames":total_frames,
            "queue_max_ns":worst_queue_ns,"queue_over_10ms":delayed_frames,"dispatch_max_ns":worst_dispatch_ns}),
        );
        outcome
    })();
    if !notified {
        notify(
            result
                .as_ref()
                .err()
                .map_or("closed".into(), |e| e.to_string()),
        );
    }
    let mut complete = true;
    for (label, raw) in sinks {
        let r = raw.finish();
        complete &= r.complete();
        emit(
            json!({"type":"archive","integrity":r.integrity,"asset":c.assets[label],"frames":r.written,"digest":r.content_sha256,
                "missing":r.offered-r.written,"close_error":r.close_error,"generation":generation}),
        );
    }
    if !complete {
        return Err("incomplete public book archive".into());
    }
    result
}
fn subscribe(
    c: Contract,
    labels: Vec<String>,
    path: PathBuf,
    compressed: bool,
    reset_ns: Option<i64>,
    end: i64,
    max_reconnects: u32,
    tx: SyncSender<Msg>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let until = end.min(c.market.end_ns);
        let mut attempts = crate::reader::ManagedAttempts::new(max_reconnects);
        while now_ns() < until && attempts.begin() {
            let reason = feed(
                &c,
                &labels,
                &path,
                compressed,
                reset_ns,
                until,
                now_ns(),
                &tx,
            )
            .err()
            .map_or("closed".into(), |e| e.to_string());
            if reason == "incomplete public book archive" {
                // Never let the coordinator publish a successful final receipt.
                panic!("incomplete public book archive");
            }
            if now_ns() >= until {
                break;
            }
            if !attempts.available() {
                let _ = tx.send(Msg::Note(json!({"type":"reader_retry_exhausted",
                    "start_ns":c.market.start_ns,"max_reconnects":max_reconnects})));
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
    })
}

pub(super) type Claims = BTreeMap<i64, (String, BTreeMap<String, String>)>;
fn poll(
    family: String,
    d: i64,
    end: i64,
    client: ureq::Agent,
    tx: SyncSender<Msg>,
    rx: std::sync::mpsc::Receiver<Claims>,
) {
    let mut due = Claims::new();
    let mut cursor = 0;
    while now_ns() < end {
        let current = now_ns() / d * d;
        for start in [current, current + d] {
            if start >= end {
                continue;
            }
            let msg = lookup(&client, &family, start, d)
                .map(Msg::Found)
                .unwrap_or_else(|e| {
                    Msg::Note(
                        json!({"type":"metadata_pending","start_ns":start,"reason":e.to_string()}),
                    )
                });
            if tx.send(msg).is_err() {
                return;
            }
        }
        for work in rx.try_iter() {
            due = work
        }
        if !due.is_empty() {
            let (&start, (id, assets)) = due.iter().nth(cursor % due.len()).unwrap();
            cursor += 1;
            let found = (|| -> Result<_> {
                let row = get(&client, &format!("{GAMMA}{family}{}", start / S))?;
                if row["resolutionStatus"] != "resolved" {
                    return Ok(None);
                }
                let clob = get(&client, &format!("{CLOB}/markets/{id}"))?;
                Ok(winner(&row, &clob, id, assets)?.map(|label| {
                    Msg::Resolved(start, id.clone(), label, fingerprint(&(row, clob)))
                }))
            })();
            let msg = match found {
                Ok(Some(m)) => m,
                other => Msg::Note(
                    json!({"type":"settlement_pending","start_ns":start,"reason":other.err().map(|e|e.to_string())}),
                ),
            };
            if tx.send(msg).is_err() {
                return;
            }
        }
        thread::sleep(Duration::from_secs(10))
    }
}
fn admit(driver: &mut Driver, c: &Contract, blocked: &BTreeSet<String>, at: i64) -> Result<()> {
    let eligible = c.eligible
        && at - c.observed < 45 * S
        && !c.market.bindings.values().any(|k| blocked.contains(k));
    driver.core.ingest(
        Input {
            available_at_ns: at,
            observation: Observation::Metadata {
                market: c.market.clone(),
                eligible,
            },
        },
        emit,
    )?;
    Ok(())
}
fn run_bounds(now: i64, d: i64, span: i64, align: bool) -> Result<(i64, i64)> {
    if align && span * S % d != 0 {
        return Err("full_windows requires whole periods".into());
    }
    let first = if align { now + (d - now % d) % d } else { now };
    Ok((first, first + span * S))
}
fn check_resume(root: &std::path::Path) -> Result<()> {
    if !root.join("paper-state.json").try_exists()? {
        for file in std::fs::read_dir(root)? {
            if file?.file_name() != "series.lock" {
                return Err("missing paper state in used directory".into());
            }
        }
    }
    Ok(())
}
pub fn run_series() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    let [file, dir, seconds] = args.as_slice() else {
        return Err("--interval-series SPEC NEW_OR_RESUME_DIR SECONDS".into());
    };
    let span = seconds.parse::<i64>()?;
    let mut spec: Value = serde_json::from_slice(&std::fs::read(file)?)?;
    if spec["schema"] != "interval-series/1"
        || !matches!(spec["mode"].as_str(), Some("SHADOW" | "PAPER"))
        || !(1..=604800).contains(&span)
    {
        return Err("expected interval-series/1 SHADOW/PAPER and 1..604800 seconds".into());
    }
    let policy = Policy::parse(&spec, "polymarket")?;
    for venue in ["binance-spot", "binance-usdm"] {
        Policy::parse(&spec, venue)?;
    }
    let hybrid = policy.mode != Mode::Stream;
    if hybrid && spec.get("reconnect_after_lag_ns").is_some() {
        return Err("no lag reconnect with independent snapshots".into());
    }
    let mut cursors = BTreeMap::<String, Cursor>::new();
    let mut selections = BTreeMap::<&str, u64>::new();
    let max_reconnects = spec.get("max_reconnects")
        .map(|value| value.as_u64().and_then(|n| u32::try_from(n).ok())
             .ok_or("invalid series max_reconnects"))
        .transpose()?.unwrap_or(u32::MAX);
    let reset_ns = spec
        .get("reconnect_after_lag_ns")
        .map(|v| {
            v.as_i64()
                .filter(|n| (S..=60 * S).contains(n))
                .ok_or("reconnect_after_lag_ns must be 1..60 s in ns")
        })
        .transpose()?;
    let compressed = match spec.get("book_archive").map(Value::as_str) {
        None | Some(Some("jsonl")) => false,
        Some(Some("jsonl.zst")) => true,
        _ => return Err("expected book_archive jsonl or jsonl.zst".into()),
    };
    if spec["mode"] == "PAPER" {
        crate::installed_selection::require_writer();
    }
    let root = PathBuf::from(dir);
    std::fs::create_dir_all(&root)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("series.lock"))?;
    lock.try_lock()?;
    let d = spec["calendar"]["duration_ns"].as_i64().ok_or("duration")?;
    if !(10 * S..=43200 * S).contains(&d) || d % S != 0 {
        return Err("whole-second duration 10..43200".into());
    }
    if spec.get("series_authority").is_some()
        || (spec["mode"] != "PAPER" && spec.get("paper_scope").is_some())
    {
        return Err("public runner does not grant execution authority".into());
    }
    let base = now_ns();
    let (first, end) = run_bounds(
        base,
        d,
        span,
        spec.get("full_windows")
            .map_or(Some(false), Value::as_bool)
            .ok_or("full_windows")?,
    )?;
    if spec["mode"] == "PAPER" {
        check_resume(&root)?;
    }
    let original = spec.clone();
    spec["calendar"]["origin_ns"] = json!(base / d * d);
    let mut driver = Driver::start(&spec, true)?;
    let family = driver.calendar.family.clone();
    if !family
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || driver.calendar.preload_ns != d
        || driver.calendar.references.len() > 32
        || driver.calendar.template.clock.period_ns < 10_000_000
        || driver.calendar.template.clock.late_budget_ns <= 0
    {
        return Err(
            "series requires slug prefix, full preload, public outcome bindings and bounded clock"
                .into(),
        );
    }
    driver.core.start_observation(base)?;
    let mut study = super::shadow::Study::open(&spec, &driver)?;
    let mut paper = if spec["mode"] == "PAPER" {
        let wallet = super::paper::Paper::open(&original, &root, &driver)?;
        let marker = root.join("paper.initialized");
        if !marker.try_exists()? {
            std::fs::File::create_new(marker)?.sync_all()?;
        }
        Some(wallet)
    } else {
        None
    };
    let client = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .proxy(crate::exchange_network::http_proxy()?)
            .timeout_global(Some(Duration::from_secs(6)))
            .max_redirects(0)
            .build(),
    );
    let (tx, rx) = sync_channel(4096);
    let (due, claims) = sync_channel(1);
    let sender = tx.clone();
    thread::spawn(move || poll(family, d, end, client, sender, claims));
    let mut known = BTreeMap::<i64, Contract>::new();
    let mut blocked = BTreeSet::new();
    let mut rows = 0u64;
    let mut coverage = BTreeMap::<i64, (u64, u64, u64)>::new();
    let mut ticks = 0u64;
    let mut intents = 0u64;
    let mut prior = None;
    let mut last = base;
    let mut pending = None;
    let mut subscriptions: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut spot_rows = 0u64;
    let mut missing = BTreeSet::new();
    let mut counts = BTreeMap::<String, u64>::new();
    subscriptions.extend(super::reference::subscribe(
        &driver.calendar,
        &spec,
        end,
        root.clone(),
        tx.clone(),
    )?);
    let delay = spec
        .get("book_min_delay_ns")
        .map_or(Some(0), Value::as_i64)
        .filter(|n| (0..=S).contains(n))
        .ok_or("book_min_delay_ns")?;
    let mut delayed = std::collections::VecDeque::<(i64, Msg)>::new();
    let mut last_poll = 0;
    let mut log = super::reference::ReferenceLog::create(
        root.join(format!("reference-inputs-{base}.jsonl")),
        compressed,
    )?;
    let (archive, inputs) = sync_channel::<Input>(8192);
    let writer = thread::spawn(move || -> std::io::Result<()> {
        use std::io::Write;
        for input in inputs {
            serde_json::to_writer(&mut log, &input)?;
            log.write_all(b"\n")?;
        }
        log.finish()
    });
    let mut refresh = BTreeMap::<i64, i64>::new();
    let mut gates = BTreeSet::new();
    emit(
        json!({"type":"start","mode":spec["mode"],"plan":fingerprint(&spec),"start":first,"warmup_start":base,"end":end,"outcome_aliases":driver.calendar.outcomes.keys().collect::<Vec<_>>()}),
    );
    loop {
        let now = now_ns().min(end);
        if now < last {
            return Err("UTC clock reversed".into());
        }
        // Invalidate before crossing the first grid with expired evidence.
        // No clock advance here. Ingest at the previous committed watermark.
        for (&start, c) in &known {
            if now - c.observed >= 45 * S && gates.insert(start) && last < c.market.end_ns {
                driver.core.ingest(
                    Input {
                        available_at_ns: last,
                        observation: Observation::Metadata {
                            market: c.market.clone(),
                            eligible: false,
                        },
                    },
                    emit,
                )?;
            }
        }
        last = now;
        if let Some(p) = &mut paper {
            if p.due().is_some_and(|at| at <= now) {
                p.arrive(&driver, &known, &blocked)?
            }
        }
        if let Some(s) = &mut study {
            s.advance(now, &known, now >= end, emit);
        }
        let mut events = Vec::new();
        driver
            .core
            .advance_observed(now, Some(now), true, |event| {
                if event["t"].as_i64().is_some_and(|t| t >= first && t < end) {
                    events.push(event);
                }
            })?;
        // Paper/Study own their pending receipts. No venue receipt can enter this runner.
        driver.core.release_observation_owners();
        for mut event in events {
            let Some(t) = event["t"].as_i64() else {
                continue;
            };
            if t < first || t >= end {
                continue;
            }
            ticks += 1;
            let count = event["decision"]["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["intent_id"].is_string())
                .count();
            let stats = coverage.entry(t / d * d).or_default();
            stats.0 += 1;
            stats.1 += u64::from(event["status"] == "SELECTED");
            stats.2 += count as u64;
            intents += count as u64;
            let key = (event["start_ns"].clone(), event["status"].clone());
            if count > 0 && now < end {
                if let (Some(p), Some(c)) =
                    (&mut paper, known.get(&event["start_ns"].as_i64().unwrap()))
                {
                    p.submit(&event, c, &driver, now_ns())?;
                }
            }
            let extra = event["decision"]["comparisons"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .filter_map(Value::as_array)
                .flatten()
                .any(|a| a["intent_id"].is_string());
            if (count > 0 || extra) && now < end {
                if let (Some(s), Some(c)) =
                    (&mut study, known.get(&event["start_ns"].as_i64().unwrap()))
                {
                    s.schedule(&event, c, &driver)?;
                }
            }
            if prior.as_ref() != Some(&key) || count > 0 || extra || spec["trace_all"] == true {
                super::shadow::annotate(&mut event);
                emit(event.clone());
                prior = Some(key)
            }
        }
        if now >= end {
            break;
        }
        if now - last_poll >= S {
            known.retain(|_, c| c.market.end_ns > now);
            blocked.retain(|k| {
                known
                    .values()
                    .any(|c| c.market.bindings.values().any(|v| v == k))
            });
            gates.retain(|start| known.contains_key(start));
            let mut n = 0;
            while n < subscriptions.len() {
                if subscriptions[n].is_finished() {
                    subscriptions
                        .swap_remove(n)
                        .join()
                        .map_err(|_| "public subscription failed")?;
                } else {
                    n += 1
                }
            }
            cursors.retain(|_, c| c.end > now);
            driver.snapshots.retain(|_, s| s.end > now);
            refresh.retain(|start, _| known.contains_key(start));
            if let Some(p) = &paper {
                let _ = due.try_send(p.claims(now, d)?);
            }
            last_poll = now;
        }
        match pending.take() {
            Some(Msg::ReferenceGap(aliases, reason)) => {
                for alias in &aliases {
                    if missing.insert(alias.clone()) {
                        let input = Input {
                            available_at_ns: now,
                            observation: Observation::ReferenceGap {
                                source: alias.clone(),
                            },
                        };
                        archive
                            .try_send(input.clone())
                            .map_err(|_| "reference archive unavailable or full")?;
                        driver.core.ingest(input, emit)?;
                    }
                }
                emit(json!({"type":"reference_gap","sources":aliases,"reason":reason,"at":now}));
            }
            Some(Msg::Reference(events)) => {
                for mut e in events {
                    let src = &driver.calendar.template.sources[&e.source];
                    e.available_at_ns = Some(now);
                    let count = counts.entry(e.source.clone()).or_default();
                    if missing.remove(&e.source) || *count == 0 {
                        emit(
                            json!({"type":"reference_ready","at":now,"source":e.source,"binding":src.binding}),
                        );
                    }
                    *count += 1;
                    if src.binding.ends_with("/INDIVIDUAL_TRADE") {
                        spot_rows += 1;
                    }
                    let input = Input {
                        available_at_ns: now,
                        observation: Observation::Reference {
                            generation: driver.calendar.references[&e.source].clone(),
                            binding: src.binding.clone(),
                            verified: true,
                            event: e,
                        },
                    };
                    archive
                        .try_send(input.clone())
                        .map_err(|_| "reference archive unavailable or full")?;
                    driver.core.ingest(input, emit)?;
                }
            }
            Some(Msg::Found(c)) if c.market.end_ns > now => {
                let start = c.market.start_ns;
                if let Some(p) = &mut paper {
                    if !p.register(&c, now)? {
                        emit(
                            json!({"type":"market_blocked","reason":"SERIES_IDENTITY_OR_WINDOW","start_ns":start}),
                        );
                        if let Some(old) = known.get_mut(&start) {
                            old.eligible = false;
                            admit(&mut driver, old, &blocked, now)?;
                        }
                        continue;
                    }
                }
                if let Some(old) = known.get(&start) {
                    if old.market.id != c.market.id || old.assets != c.assets {
                        return Err("market replaced inside pinned slot".into());
                    }
                } else {
                    for label in driver.calendar.outcomes.values() {
                        if !c.assets.contains_key(label) {
                            return Err("missing declared outcome".into());
                        }
                    }
                    if hybrid {
                        subscriptions.push(super::polymarket_books::spawn(
                            c.clone(),
                            driver.calendar.outcomes.values().cloned().collect(),
                            &root,
                            compressed,
                            policy,
                            end,
                            tx.clone(),
                        )?);
                    }
                    if policy.mode != Mode::Snapshot {
                        subscriptions.push(subscribe(
                            c.clone(),
                            driver.calendar.outcomes.values().cloned().collect(),
                            root.clone(),
                            compressed,
                            reset_ns,
                            end,
                            max_reconnects,
                            tx.clone(),
                        ));
                    }
                }
                if known.get(&start).is_none_or(|o| {
                    o.tick != c.tick
                        || o.minimum != c.minimum
                        || o.eligible != c.eligible
                        || o.bps != c.bps
                }) {
                    emit(
                        json!({"type":"found","at":now,"market":c.market,"slug":c.slug,"assets":c.assets,"tick":c.tick,"min":c.minimum,"fee_bps":c.bps,"eligible":c.eligible}),
                    );
                }
                if refresh.get(&start).is_some_and(|at| c.observed <= *at) {
                    continue;
                }
                refresh.remove(&start);
                gates.remove(&start);
                admit(&mut driver, &c, &blocked, now)?;
                known.insert(start, c);
            }
            Some(msg @ (Msg::Frame(..) | Msg::Snapshot(..))) => {
                let (start, frame, rest) = match msg {
                    Msg::Frame(s, f) => (s, f, false),
                    Msg::Snapshot(s, f, tick, min) => {
                        let Some(current) = known.get(&s) else {
                            continue;
                        };
                        if !super::polymarket_books::matches_terms(current, &tick, &min)? {
                            if current.eligible {
                                refresh.insert(s, now);
                                let current = known.get_mut(&s).unwrap();
                                current.eligible = false;
                                for label in driver.calendar.outcomes.values() {
                                    let key = current.market.bindings[label].clone();
                                    blocked.insert(key.clone());
                                    cursors.entry(key).or_default().resync = true;
                                }
                                if let Some(study) = &mut study {
                                    study.disconnect(s);
                                }
                                admit(&mut driver, current, &blocked, now)?;
                            }
                            emit(
                                json!({"type":"snapshot_error","start_ns":s,"reason":"book terms differ from current metadata"}),
                            );
                            continue;
                        }
                        if !current.eligible || now - current.observed >= 45 * S {
                            emit(
                                json!({"type":"snapshot_error","start_ns":s,"reason":"metadata or tick changed"}),
                            );
                            continue;
                        }
                        (s, f, true)
                    }
                    _ => unreachable!(),
                };
                if start + d <= now {
                    continue;
                }
                let mut scratch = BTreeMap::new();
                for (e, proof) in frame {
                    let k = book_key(&e.binding).ok_or("not a book")?;
                    let snap = matches!(
                        e.payload,
                        MarketPayload::Book {
                            is_snapshot: true,
                            ..
                        }
                    );
                    if !rest
                        && !snap
                        && (blocked.contains(&k) || cursors.get(&k).is_some_and(|s| s.resync))
                    {
                        continue;
                    }
                    if let Some(mut input) = driver.normalize_into(
                        rest.then_some(&mut scratch),
                        String::new(),
                        e,
                        Some(now),
                        if snap { None } else { proof },
                    )? {
                        let bad = matches!(
                            input.observation,
                            Observation::Book {
                                verified: false,
                                ..
                            }
                        );
                        // One admission clock for signal prices and executable depth.
                        // Stream-only books must also reject a regressing source timestamp.
                        {
                            let cursor = cursors.entry(k.clone()).or_default();
                            cursor.end = start + d;
                            let Observation::Book { event, .. } = &mut input.observation else {
                                return Err("expected book".into());
                            };
                            let age = driver.calendar.template.sources[&event.source].max_age_ns;
                            let stamp = event.occurred_at_ns;
                            let old = driver.snapshots.contains_key(&k);
                            if !cursor.accept(stamp, rest, snap, !bad) {
                                if !rest && !old && cursor.resync && blocked.insert(k.clone()) {
                                    if let Some(s) = &mut study {
                                        s.disconnect(start);
                                    }
                                    admit(&mut driver, &known[&start], &blocked, now)?;
                                    emit(
                                        json!({"type":"book_gap","binding":k,"at":now,"reason":"unverified or regressing WS image"}),
                                    );
                                }
                                continue;
                            }
                            // Never replace selected depth with a failed or older candidate.
                            event.seq = cursor.sequence;
                            let source = if rest { "REST" } else { "WS" };
                            let stream = if rest {
                                let mut s = scratch.remove(&k).ok_or("missing REST depth")?;
                                s.ordinal = event.seq;
                                driver.snapshots.insert(k.clone(), s);
                                &driver.snapshots[&k]
                            } else {
                                driver.snapshots.remove(&k);
                                let s = driver.streams.get_mut(&k).unwrap();
                                s.ordinal = event.seq;
                                &*s
                            };
                            *selections.entry(source).or_default() += 1;
                            if old != rest || event.seq == 1 {
                                emit(
                                    json!({"type":"book_route","venue":"polymarket","binding":k,"source":source,"seq":event.seq,"at":now,"age_ns":now-stamp,"stale":now-stamp>age}),
                                );
                            }
                            if let Some(s) = &mut study {
                                if rest {
                                    s.sampled(&k);
                                }
                                s.observe(&k, stream, now);
                            }
                        }
                        driver.core.ingest(input, emit)?;
                        if (snap || hybrid) && !bad && blocked.remove(&k) {
                            admit(&mut driver, &known[&start], &blocked, now)?
                        }
                        if snap && driver.selected(&k).is_some_and(|s| s.ordinal == 1) {
                            emit(
                                json!({"type":"book","binding":k,"at":now,"start_ns":start,"invalid":bad}),
                            );
                        }
                        rows += 1;
                    }
                }
            }
            Some(Msg::Gap(start, keys, reason)) if start + d > now => {
                let terms_changed = reason == "POLYMARKET_TICK_SIZE_CHANGED";
                if terms_changed || keys.iter().any(|k| !driver.snapshots.contains_key(k)) {
                    if let Some(s) = &mut study {
                        s.disconnect(start);
                    }
                }
                if terms_changed {
                    refresh.insert(start, now);
                    known.get_mut(&start).unwrap().eligible = false;
                }
                delayed.retain(|(_, m)| !matches!(m,Msg::Frame(s,_) if *s==start));
                for k in keys {
                    let cursor = cursors.entry(k.clone()).or_default();
                    cursor.end = start + d;
                    cursor.resync = true;
                    if terms_changed || !driver.snapshots.contains_key(&k) {
                        blocked.insert(k.clone());
                    }
                    emit(json!({"type":"disconnect","binding":k,"reason":reason,"at":now}));
                }
                admit(&mut driver, &known[&start], &blocked, now)?;
            }
            Some(Msg::Resolved(start, id, label, digest)) => {
                if let Some(p) = &mut paper {
                    p.settle(start, id, label, digest)?
                }
            }
            Some(Msg::Note(row)) => emit(row),
            _ => {}
        }
        if delayed.front().is_some_and(|(t, _)| *t <= now_ns()) {
            pending = delayed.pop_front().map(|(_, m)| m);
            continue;
        }
        let wait = (driver
            .core
            .next_ns()
            .min(end)
            .min(study.as_ref().and_then(|s| s.deadline()).unwrap_or(end))
            .min(delayed.front().map_or(end, |(t, _)| *t))
            .min(paper.as_ref().and_then(|p| p.due()).unwrap_or(end))
            - now_ns())
        .max(0) as u64;
        pending = rx.recv_timeout(Duration::from_nanos(wait)).ok();
        if let Some(Msg::Frame(_, ref frame) | Msg::Snapshot(_, ref frame, ..)) = pending {
            let release = frame[0].0.received_at_ns + delay;
            if !delayed.is_empty() || release > now_ns() {
                if delayed.len() >= 16384 {
                    return Err("public book staging capacity".into());
                }
                delayed.push_back((release, pending.take().unwrap()));
            }
        }
    }
    // Release producers blocked on the bounded channel. Finish each raw sink
    // and emit its digest before returning, including a partial final window.
    drop(rx);
    drop(archive);
    writer.join().map_err(|_| "reference archive failed")??;
    let summary = paper.as_mut().map(super::paper::Paper::close).transpose()?;
    let mut start = first / d * d;
    while start < end {
        let (evaluated, selected, signals) = coverage.remove(&start).unwrap_or_default();
        emit(
            json!({"type":"window_summary","start_ns":start,"complete_window":start>=first && start+d<=end,"ticks":evaluated,"selected":selected,"intents":signals}),
        );
        start += d;
    }
    for subscription in subscriptions {
        subscription
            .join()
            .map_err(|_| "public subscription failed")?;
    }
    if !driver.calendar.references.is_empty() && counts.is_empty() {
        return Err("no public reference trades observed".into());
    }
    if rows == 0 {
        return Err("no public book observed".into());
    }
    emit(
        json!({"type":"end","paper":summary,"mode":spec["mode"],"ticks":ticks,"book_events":rows,"book_selections":selections,"reference_counts":counts,"spot_trades":spot_rows,"shadow_intents":intents}),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_day_and_missing_wallet() -> Result<()> {
        let d = 300 * S;
        for base in [0, S, 299 * S, 300 * S] {
            let (first, end) = run_bounds(base, d, 86400, true)?;
            assert_eq!(first % d, 0);
            assert_eq!((end - first) / d, 288);
            assert!(first >= base && first - base < d);
        }
        assert!(run_bounds(S, d, 61, true).is_err());
        let root = std::env::temp_dir().join(format!("series-guard-{}", now_ns()));
        std::fs::create_dir(&root)?;
        check_resume(&root)?;
        std::fs::File::create_new(root.join("paper.initialized"))?;
        assert!(check_resume(&root).is_err());
        std::fs::remove_file(root.join("paper.initialized"))?;
        std::fs::remove_dir(root)?;
        Ok(())
    }
    #[test]
    fn only_observed_non_book_rows_can_bridge_a_jump() {
        let mut p = BookProjection::default();
        assert!(p.observe(1, true).unwrap().is_none());
        assert!(p.observe(2, false).unwrap().is_none());
        assert!(p.observe(3, false).unwrap().is_none());
        let proof = p.observe(4, true).unwrap().unwrap();
        assert_eq!(proof.previous_sequence, 1);
        assert_eq!(proof.last_omitted_book_sequence, None);
        assert!(p.observe(5, true).unwrap().is_none());
        assert!(p.observe(7, true).is_err());
    }
    #[test]
    fn interleaved_trade_does_not_invalidate_the_next_book_delta() -> Result<()> {
        use myrmeon_core::market::QualityStatus;
        let dir = std::env::temp_dir().join(format!("myrmeon-projection-{}", now_ns()));
        std::fs::create_dir(&dir)?;
        let condition = format!("0x{:064x}", 256);
        let market = json!({"id":"10","version":"v2","conditionId":condition,
            "outcomes":["Up","Down"],"positionIds":["256","257"]});
        let outcomes = crate::interval_paper::bound_outcomes(&Json::parse(&market.to_string())?)?;
        let ins = outcomes
            .iter()
            .find(|a| a.asset_id == "257")
            .unwrap()
            .instrument
            .as_str();
        let cfg = public_reader(&market, ins, &dir, now_ns(), now_ns() + S)?;
        assert!(cfg.capture_duration_ms.is_some());
        let tape = dir.join("input.jsonl");
        let cfg = ReaderConfig::from_settings(Json::parse(&json!({
            "venue":"polymarket","timeline":"projection","service_addr":"127.0.0.1:1","token":"fixture",
            "dataset":tape,"boot_file":dir.join("boot"),"interval_ms":0,"raw_dir":dir,"ready_file":dir.join("ready"),
            "instrument":ins,"wire_protocol":"polymarket","authorized_scope":"data:public:polymarket",
            "polymarket_market":market,"publish_depth":20
        }).to_string())?)?;
        let delta = |seq| {
            json!({"event_type":"price_change","price_changes":[{"asset_id":"257","price":"0.99",
            "size":"3696.2298","side":"SELL","epoch":"one","seq":seq}]})
        };
        let rows = [
            json!({"event_type":"book","epoch":"one","seq":418759,"asks":[{"price":"0.99","size":"3712.8699"}],"bids":[]}),
            json!({"event_type":"last_trade_price","price":"0.98","size":"2","side":"BUY"}),
            delta(418760),
            delta(418762),
        ];
        let mut lines = String::new();
        for (i, mut row) in rows.into_iter().enumerate() {
            row["market"] = json!(condition);
            row["asset_id"] = json!("257");
            row["timestamp"] = json!(1000 + i);
            let t = (1000 + i) * 1_000_000;
            lines.push_str(
                &json!({"text":row.to_string(),"received_at_ns":t,"available_at_ns":t}).to_string(),
            );
            lines.push('\n');
        }
        std::fs::write(&tape, lines)?;
        let raw = RawArchive::spawn(dir.join("raw.jsonl"), 16)?;
        let mut feed = Feed::new(&cfg, &raw)?;
        let mut fixed = Stream::default();
        let mut unproven = Stream::default();
        let mut projection = BookProjection::default();
        let mut results = vec![];
        while let Some(e) = feed.next_event()? {
            let book = book_key(&e.binding).is_some();
            let proof = projection.observe(e.source_sequence, book)?;
            if !book {
                continue;
            }
            let old = unproven.apply(String::new(), e.clone(), None)?.unwrap();
            let ask = fixed.apply(String::new(), e.clone(), proof)?.unwrap();
            if e.source_sequence == 3 {
                assert!(old.is_none());
                assert_eq!(ask.unwrap().to_canonical(), "0.99");
                assert_eq!(
                    fixed.view.asks(&e).unwrap()[0].qty.to_canonical(),
                    "3696.2298"
                );
            }
            results.push((ask.is_some(), e.continuity.status == QualityStatus::Gap));
        }
        assert_eq!(results, [(true, false), (true, false), (false, true)]);
        drop(feed);
        raw.finish();
        for file in [tape, dir.join("raw.jsonl")] {
            std::fs::remove_file(file)?;
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn require_two_matching_terminal_sources() {
        let assets = BTreeMap::from([("L".into(), "1".into()), ("R".into(), "2".into())]);
        let g = json!({"conditionId":"c","positionIds":["1","2"],"closed":true,"resolutionStatus":"resolved",
            "outcomePrices":"[\"1\",\"0\"]","outcomes":"[\"L\",\"R\"]"});
        let mut venue = json!({"condition_id":"c","closed":false,"tokens":[
            {"token_id":"1","outcome":"L","winner":true},{"token_id":"2","outcome":"R","winner":false}]});
        assert_eq!(winner(&g, &venue, "c", &assets).unwrap(), None);
        venue["closed"] = json!(true);
        assert_eq!(
            winner(&g, &venue, "c", &assets).unwrap().as_deref(),
            Some("L")
        );
        venue["tokens"][1]["winner"] = json!(true);
        assert!(winner(&g, &venue, "c", &assets).is_err());
        assert!(winner(&g, &venue, "other", &assets).is_err());
    }
}

#[cfg(test)]
#[test]
fn sustained_feed_lag_only() {
    let mut w = LagWatch::default();
    assert!(!w.reset_due(None, 4 * S, 0));
    assert!(!w.reset_due(Some(S), 5 * S, 0));
    assert!(!w.reset_due(Some(S), 6 * S, 5 * S));
    assert!(!w.reset_due(Some(S), 7 * S, 0));
    assert!(!w.reset_due(Some(S), 7 * S + S / 2 - 1, 0));
    assert!(w.reset_due(Some(S), 7 * S + S / 2, 0));
}
