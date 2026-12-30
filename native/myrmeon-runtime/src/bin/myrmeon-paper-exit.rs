//! Dedicated isolated simulated accounts only. No credentials or external service input.
use myrmeon_core::{
    fixed::{Cash, Price, Qty},
    ids::Digest,
    json::Json,
};
use myrmeon_platform::durable::DurableLog;
use myrmeon_runtime::research::PaperStream;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn field<'a>(j: &'a Json, k: &str) -> Result<&'a Json> {
    j.get(k).ok_or_else(|| format!("missing {k}").into())
}
fn rows<'a>(j: &'a Json, k: &str) -> Result<&'a Vec<Json>> {
    field(j, k)?
        .as_array()
        .ok_or_else(|| format!("invalid {k}").into())
}
fn decimal(v: Cash) -> Json {
    Json::str(v.to_string())
}
fn hash(j: &Json) -> String {
    Digest::of(&j.canonical_bytes()).hex()
}
#[derive(Clone)]
struct Account {
    id: String,
    spot: bool,
    entry: Price,
    qty: Cash,
    cash: Cash,
    fees: Cash,
    realized: Cash,
}
#[derive(Clone)]
struct Owner {
    stream: PaperStream,
    accounts: BTreeMap<String, Account>,
    seq: i64,
    last_hash: String,
    state: String,
}
impl Owner {
    fn new(cfg: &Json) -> Result<Self> {
        cfg.config_fields("paper exit", &["schema", "plan", "accounts"])?;
        let plan = field(cfg, "plan")?;
        let profiles = field(cfg, "accounts")?
            .as_object()
            .ok_or("expected accounts")?;
        let markets = field(field(plan, "simulation")?, "markets")?;
        if cfg.str_field("schema")? != "myrmeon-paper-exit/1"
            || plan.str_field("action")? != "exit_schedule"
            || profiles.is_empty()
            || profiles.len() != rows(plan, "legs")?.len()
        {
            return Err("invalid paper plan".into());
        }
        let mut accounts = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for leg in rows(plan, "legs")? {
            let key = leg.str_field("key")?;
            let profile = profiles.get(key).ok_or("missing account")?;
            profile.config_fields(
                "paper account",
                &["account", "entry_price", "quote_balance"],
            )?;
            let id = profile.str_field("account")?.to_owned();
            let qty = Cash::parse(leg.str_field("current")?)?;
            let cash = Cash::parse(profile.str_field("quote_balance")?)?;
            let entry = Price::parse(profile.str_field("entry_price")?)?;
            if id.trim().is_empty()
                || !ids.insert(id.clone())
                || cash < Cash::ZERO
                || !entry.is_positive()
            {
                return Err("invalid or duplicate account".into());
            }
            let spot = match field(markets, key)?.str_field("product")? {
                "SPOT" if !qty.is_negative() => true,
                "LINEAR_PERP" => false,
                _ => return Err("unsupported exit account product or position".into()),
            };
            accounts.insert(
                key.into(),
                Account {
                    id,
                    spot,
                    entry,
                    qty,
                    cash,
                    fees: Cash::ZERO,
                    realized: Cash::ZERO,
                },
            );
        }
        Ok(Self {
            stream: PaperStream::default(),
            accounts,
            seq: 0,
            last_hash: String::new(),
            state: "READY".into(),
        })
    }
    fn summary(&self, reserved: &BTreeMap<String, Qty>) -> Json {
        Json::Object(
            self.accounts
                .iter()
                .map(|(key, a)| {
                    (
                        key.clone(),
                        Json::object()
                            .set("account", Json::str(&a.id))
                            .set("position", decimal(a.qty))
                            .set("entry_price", Json::str(a.entry.to_string()))
                            .set("quote_balance", decimal(a.cash))
                            .set("fees", decimal(a.fees))
                            .set("realized_net", decimal(a.realized))
                            .set(
                                "reserved_quantity",
                                Json::str(
                                    reserved.get(key).copied().unwrap_or_default().to_string(),
                                ),
                            ),
                    )
                })
                .collect(),
        )
    }
    fn step(&mut self, plan: &Json, msg: &Json) -> Result<(Json, BTreeMap<String, Qty>)> {
        msg.config_fields(
            "paper message",
            &["sequence", "frame", "defer_confirmation"],
        )?;
        let seq = msg.int_field("sequence")?;
        if self.seq.checked_add(1) != Some(seq) {
            return Err("unexpected frame sequence".into());
        }
        let mut reserved = BTreeMap::new();
        let event = self.stream.advance(plan, field(msg, "frame")?)?;
        let frame = rows(&event, "frames")?.first().ok_or("missing frame")?;
        for order in rows(frame, "orders")? {
            let key = order.str_field("key")?;
            let a = self.accounts.get_mut(key).ok_or("unbound account")?;
            let qty = Qty::parse(order.str_field("requested")?)?;
            if u128::from(qty.raw()) > a.qty.raw().unsigned_abs()
                || reserved.insert(key.to_string(), qty).is_some()
            {
                return Err("reservation exceeds position".into());
            }
            for f in rows(order, "fills")? {
                let filled = Qty::parse(f.str_field("quantity")?)?;
                let price = Price::parse(f.str_field("price")?)?;
                let fee = Cash::parse(f.str_field("fee")?)?;
                let principal = price.mul_qty_floor(filled)?;
                let basis = a.entry.mul_qty_floor(filled)?;
                let gross = if order.str_field("side")? == "SELL" {
                    a.qty = a.qty.checked_sub(Cash::from(filled))?;
                    principal.checked_sub(basis)?
                } else {
                    a.qty = a.qty.checked_add(Cash::from(filled))?;
                    basis.checked_sub(principal)?
                };
                a.cash = a
                    .cash
                    .checked_add(if a.spot { principal } else { gross })?
                    .checked_sub(fee)?;
                a.realized = a.realized.checked_add(gross)?.checked_sub(fee)?;
                a.fees = a.fees.checked_add(fee)?;
            }
        }
        for leg in rows(&event, "legs")? {
            let a = self
                .accounts
                .get(leg.str_field("key")?)
                .ok_or("unknown leg")?;
            if a.qty != Cash::parse(leg.str_field("position")?)?
                || a.fees != Cash::parse(leg.str_field("fees")?)?
            {
                return Err("paper reconciliation failed".into());
            }
        }
        self.seq = seq;
        self.last_hash = hash(msg);
        self.state = event.str_field("status")?.into();
        Ok((
            event
                .set("accounts", self.summary(&BTreeMap::new()))
                .set("sequence", Json::int(seq)),
            reserved,
        ))
    }
}

struct Pending {
    next: Owner,
    report: Json,
    reserved: BTreeMap<String, Qty>,
}
struct Session {
    owner: Owner,
    pending: Option<Pending>,
}
impl Session {
    fn status(&self) -> Json {
        let zero = BTreeMap::new();
        let (state, locks) = match &self.pending {
            Some(p) => ("AWAITING_CONFIRMATION", &p.reserved),
            None => (self.owner.state.as_str(), &zero),
        };
        Json::object()
            .set("status", Json::str(state))
            .set("committed_sequence", Json::int(self.owner.seq))
            .set(
                "pending_sequence",
                self.pending
                    .as_ref()
                    .map_or(Json::Null, |p| Json::int(p.next.seq)),
            )
            .set("accounts", self.owner.summary(locks))
    }
    fn apply(&mut self, plan: &Json, msg: &Json) -> Result<Json> {
        if let Some(ack) = msg.get("confirm") {
            msg.config_fields("confirm", &["confirm"])?;
            let seq = ack.as_i64().ok_or("invalid confirmation")?;
            if self.pending.as_ref().map(|p| p.next.seq) != Some(seq) {
                return Err("unmatched confirmation".into());
            }
            let p = self.pending.take().unwrap();
            self.owner = p.next;
            return Ok(p.report);
        }
        if self.pending.is_some() {
            return Err("confirmation required".into());
        }
        let defer = msg.config_bool("defer_confirmation")?.unwrap_or(false);
        let mut next = self.owner.clone();
        let (report, reserved) = next.step(plan, msg)?;
        if defer && !reserved.is_empty() {
            self.pending = Some(Pending {
                next,
                report,
                reserved,
            });
            Ok(self.status())
        } else {
            self.owner = next;
            Ok(report)
        }
    }
    fn input(&mut self, plan: &Json, msg: Json, log: &mut DurableLog) -> Result<Json> {
        if msg == Json::object().set("status", Json::Bool(true)) {
            return Ok(self.status());
        }
        if let Some(seq) = msg.get("sequence").and_then(Json::as_i64) {
            let last = self.pending.as_ref().map_or(&self.owner, |p| &p.next);
            if seq == last.seq && hash(&msg) == last.last_hash {
                return Ok(self.status().set("duplicate", Json::Bool(true)));
            }
            if seq <= last.seq {
                return Err("stale or conflicting paper sequence".into());
            }
            if self.pending.is_some() {
                return Ok(self.status().set("blocked", Json::Bool(true)));
            }
        }
        if msg == Json::object().set("confirm", Json::int(self.owner.seq)) && self.owner.seq > 0 {
            return Ok(self.status().set("duplicate", Json::Bool(true)));
        }
        let output = self.apply(plan, &msg)?;
        // No external side effects. On a log failure the caller must terminate.
        log.append(
            &Json::object()
                .set("input", msg)
                .set("result_digest", Json::str(hash(&output))),
            true,
        )?;
        Ok(output)
    }
}
fn run() -> Result<()> {
    let argv = std::env::args_os().skip(1).collect::<Vec<_>>();
    if argv.len() != 2 {
        return Err("expected CONFIG.json DIRECTORY".into());
    }
    myrmeon_runtime::installed_selection::require_writer();
    let cfg = Json::parse(&std::fs::read_to_string(&argv[0])?)?;
    let plan = field(&cfg, "plan")?;
    let dir = Path::new(&argv[1]);
    std::fs::create_dir_all(dir)?;
    let mut guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("paper.lock"))?;
    guard.try_lock()?;
    let path = dir.join("paper.jsonl");
    let mut session = Session {
        owner: Owner::new(&cfg)?,
        pending: None,
    };
    // The locked directory outlives individual processes. A lost log in a
    // previously used directory must not recreate starting inventory.
    let initialized = guard.metadata()?.len() > 0;
    if initialized && !path.try_exists()? {
        return Err("missing paper journal".into());
    }
    if path.try_exists()? {
        if path.metadata()?.len() == 0 {
            return Err("empty paper journal".into());
        }
        use std::io::{Seek, SeekFrom};
        let mut file = File::open(&path)?;
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0u8];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            return Err("incomplete journal tail".into());
        }
    }
    let mut log = DurableLog::open(&path)?;
    if log.records() == 0 {
        if initialized {
            return Err("missing paper journal header".into());
        }
        log.append(&cfg, true)?;
    }
    if !initialized {
        guard.write_all(b"paper-exit/1\n")?;
        guard.sync_all()?;
    }
    let mut lines = BufReader::new(File::open(&path)?).lines();
    if field(
        &Json::parse(&lines.next().ok_or("missing header")??)?,
        "payload",
    )? != &cfg
    {
        return Err("paper configuration changed".into());
    }
    for line in lines {
        let record = Json::parse(&line?)?;
        let p = field(&record, "payload")?;
        let output = session.apply(plan, field(p, "input")?)?;
        if hash(&output) != p.str_field("result_digest")? {
            return Err("recovery result changed".into());
        }
    }
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    loop {
        let mut line = String::new();
        let n = stdin.by_ref().take(2_000_001).read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if n > 2_000_000 {
            return Err("oversized input".into());
        }
        let output = session.input(plan, Json::parse(&line)?, &mut log)?;
        writeln!(stdout, "{}", output.canonical_string())?;
        stdout.flush()?;
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1)
    }
}
