//! Local PAPER owner for funded securities and currencies. A registered wallet
//! and its history survive the Service. A lost process cannot confer a pause.
use super::{approved_row, invalid, object};
use crate::{jsonutil, worker::covered::LocalWorker};
use myrmeon_core::{
    delivery::{ProgramStream, WorkerStream},
    Digest, Json, Result,
};
use std::{
    fs::{self, File},
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
};

#[path = "covered_paper/authority.rs"]
mod authority;
#[path = "covered_paper/pools.rs"]
mod pools;
#[cfg(feature = "local-covered-journal")]
#[path = "covered_paper/durable.rs"]
mod durable;
#[cfg(feature = "local-covered-journal")]
#[path = "covered_paper/outcome.rs"]
mod outcome;
#[cfg(feature = "local-covered-journal")]
pub use outcome::inspect_publication;
#[cfg(feature = "local-covered-journal")]
#[path = "covered_paper/replacement.rs"]
mod replacement;
#[cfg(feature = "local-covered-journal")]
pub use replacement::replace_journal;
#[cfg(feature = "local-covered-journal")]
#[path = "covered_paper/custody.rs"]
mod custody;
#[cfg(feature = "local-covered-journal")]
pub use custody::recover_custody;

const LIMIT: usize = myrmeon_core::json::MAX_DOCUMENT_BYTES;

fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

fn canonical(bytes: &[u8]) -> Result<Json> {
    if bytes.len() > LIMIT {
        return Err(invalid("COVERED_SIZE"));
    }
    let value = Json::parse(std::str::from_utf8(bytes).map_err(|_| invalid("COVERED_ENCODING"))?)?;
    if value.canonical_bytes() != bytes {
        return Err(invalid("COVERED_ENCODING"));
    }
    Ok(value)
}

fn regular(path: &Path, dir: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| invalid("COVERED_PATH"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid("COVERED_REPARSE"));
        }
    }
    if if dir { !meta.is_dir() } else { !meta.is_file() } {
        return Err(invalid("COVERED_PATH"));
    }
    Ok(())
}

fn load(path: &Path) -> Result<Json> {
    regular(path, false)?;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take((LIMIT + 1) as u64).read_to_end(&mut bytes))
        .map_err(|_| invalid("COVERED_READ"))?;
    canonical(&bytes)
}

fn reserve(path: &Path) -> Result<File> {
    let refuse = |_| invalid("COVERED_LOCK");
    if path.try_exists().map_err(refuse)? {
        regular(path, false)?;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path)
        .map_err(refuse)?;
    file.try_lock()
        .map_err(|_| invalid("COVERED_OWNER_PRESENT"))?;
    Ok(file)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Profile {
    Local,
    #[cfg(any(feature = "local-covered-journal", all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
    Controlled,
}

struct Lane {
    profile: Profile,
    root: PathBuf,
    header: Json,
    pin: Digest,
    worker: String,
    name: String,
    _owner: File,
    pools: pools::Claims,
    #[cfg(feature = "local-covered-journal")]
    journal: Option<durable::Connection>,
}

impl Lane {
    #[cfg(any(feature = "local-covered-journal", all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures")))]
    fn open(name: &str, worker: &str, header: &str) -> Result<Self> {
        let exe = std::env::current_exe().map_err(|_| invalid("COVERED_EXECUTABLE"))?;
        let workspace = exe.parent().ok_or_else(|| invalid("COVERED_EXECUTABLE"))?;
        Self::open_in(Profile::Controlled, workspace, name, worker, header)
    }

    fn open_in(profile: Profile, workspace: &Path, name: &str, worker: &str, header: &str) -> Result<Self> {
        if !hex(name, 32) || !hex(worker, 64) || !hex(header, 64) {
            return Err(invalid("COVERED_IDENTITY"));
        }
        let parent = workspace.join("lanes");
        let root = parent.join(name);
        regular(&parent, true)?;
        regular(&root, true)?;
        let owner = reserve(&root.join("owner.lock"))?;
        let pin = Digest::parse_hex(header)?;
        let header = load(&root.join("header.json"))?;
        let account = object(object(&header, "template")?, "account")?;
        if account.str_field("mode")? != "PAPER" || Digest::of_json(&header) != pin {
            return Err(invalid("COVERED_PAPER_REQUIRED"));
        }
        if profile == Profile::Local && header.str_field("schema")? != "local-covered-stream/2" {
            return Err(invalid("COVERED_REGISTERED_POOL_REQUIRED"));
        }
        let pools = pools::Claims::acquire(&parent, &header, account, name, worker)?;
        Ok(Self {
            profile,
            root,
            header,
            pin,
            worker: worker.into(),
            name: name.into(),
            _owner: owner,
            pools,
            #[cfg(feature = "local-covered-journal")]
            journal: None,
        })
    }

    fn journal_required(&self) -> bool {
        #[cfg(feature = "local-covered-journal")]
        {
            self.journal.is_some()
        }
        #[cfg(not(feature = "local-covered-journal"))]
        {
            false
        }
    }

    fn schema(&self) -> &'static str {
        if self.profile == Profile::Local {
            "local-covered-paper-head/1"
        } else if self.journal_required() {
            "covered-journal-head/1"
        } else {
            "covered-paper-head/1"
        }
    }

    fn stream(&self) -> Result<ProgramStream> {
        if self.profile == Profile::Local {
            return ProgramStream::open_registered_paper(&self.header, self.pin);
        }
        let run = ProgramStream::open(&self.header, self.pin)?;
        #[cfg(feature = "local-covered-journal")]
        if self.journal.is_some() {
            return run.record();
        }
        Ok(run)
    }

    fn project(&mut self, head: Json, run: &ProgramStream) -> Result<Json> {
        #[cfg(feature = "local-covered-journal")]
        let head = if let Some(connection) = &mut self.journal {
            head.set("journal", connection.stage(run)?)
        } else {
            head
        };
        Ok(head.set("cursor", run.cursor()?))
    }

    fn check_journal(&self, head: &Json) -> Result<()> {
        #[cfg(feature = "local-covered-journal")]
        if let Some(connection) = &self.journal {
            return connection.verify(head);
        }
        if head.get("journal").is_some() || head.get("cluster_id").is_some() {
            return Err(invalid("COVERED_JOURNAL_REQUIRED"));
        }
        Ok(())
    }

    fn marker(&self, version: u64) -> PathBuf {
        self.root.join(format!("boundary-{version}.json"))
    }

    fn check(&self, head: &Json) -> Result<()> {
        self.check_local_head(head)?;
        self.check_journal(head)
    }

    fn check_local_head(&self, head: &Json) -> Result<()> {
        self.pools.verify(Some(head))?;
        self.check_head_record(head)?;
        let version = head.uint_field::<u64>("version")?;
        if self.marker(version + 1).try_exists().unwrap_or(true) {
            return Err(invalid("COVERED_HEAD_CHANGED"));
        }
        Ok(())
    }

    fn check_head_record(&self, head: &Json) -> Result<()> {
        let version = head.uint_field::<u64>("version")?;
        if !self.journal_required() && head.str_field("schema")? == "covered-journal-head/1" {
            return Err(invalid("COVERED_JOURNAL_REQUIRED"));
        }
        if !(1..=4096).contains(&version)
            || head.str_field("schema")? != self.schema()
            || head.str_field("lane")? != self.name
            || head.str_field("header_sha256")? != self.pin.hex()
            || head.str_field("worker_sha256")? != self.worker
            || load(&self.root.join("header.json"))? != self.header
            || load(&self.marker(version))?.str_field("head_sha256")? != Digest::of_json(head).hex()
            || load(&self.root.join("head.json"))? != *head
        {
            return Err(invalid("COVERED_HEAD_CHANGED"));
        }
        Ok(())
    }

    fn save(&mut self, prior: Option<&Json>, new: Json, action: &str) -> Result<Json> {
        let (version, after) = if let Some(old) = prior {
            self.check(old)?;
            (old.int_field("version")? + 1, Digest::of_json(old).hex())
        } else {
            if self.root.join("head.json").try_exists().unwrap_or(true) {
                return Err(invalid("COVERED_OWNER_EXISTS"));
            }
            (1, "-".into())
        };
        self.publish(prior, new, action, version, after)
    }

    fn publish(
        &mut self,
        prior: Option<&Json>,
        new: Json,
        action: &str,
        version: i64,
        after: String,
    ) -> Result<Json> {
        let head = new.set("version", Json::int(version));
        if version > 4096 || head.canonical_bytes().len() > LIMIT {
            return Err(invalid("COVERED_LIMIT"));
        }
        // Reserve before publishing the local head. A crash between records blocks
        // both the old writer and an inferred replacement.
        let marker = Self::boundary(action, after, &head);
        let active = matches!(action, "DEPLOY" | "RESUME")
            || action == "EVENT" && prior.is_some_and(|p| p.str_field("stage") == Ok("RUNNING"));
        if active {
            self.recheck(&head)?;
        }
        // Advance the separate wallet evidence first. An interruption
        // leaves a discrepancy that neither the old nor an empty lane can use.
        self.pools.advance(version as u64, &marker)?;
        #[cfg(feature = "local-covered-journal")]
        if action == "REPLACE" {
            durable::cut("REPLACE_RESERVED", version as u64);
        }
        self.write_boundary(version as u64, &marker)?;
        #[cfg(feature = "local-covered-journal")]
        if let Some(connection) = &mut self.journal {
            if action == "DEPLOY" {
                connection.admit_empty(&head)?;
            } else if action == "EVENT" {
                connection.append(&head)?;
            } else {
                connection.verify(&head)?;
            }
        }
        self.publish_reserved(head, active)
    }

    fn publish_reserved(&self, head: Json, active: bool) -> Result<Json> {
        self.pools.verify(Some(&head))?;
        // The review can expire or be withdrawn while the wallet, boundary or
        // optional Journal is synced. Leave those reservations in place on failure.
        if active {
            self.recheck(&head)?;
        }
        jsonutil::save_durable(&self.root.join("head.json"), &head)?;
        Ok(head)
    }

    fn boundary(action: &str, after: String, head: &Json) -> Json {
        Json::object()
            .set("action", Json::str(action))
            .set("after_sha256", Json::str(after))
            .set("head_sha256", Json::str(Digest::of_json(head).hex()))
    }

    fn write_boundary(&self, version: u64, marker: &Json) -> Result<()> {
        let path = self.marker(version);
        let mut f = File::create_new(&path).map_err(|_| invalid("COVERED_BOUNDARY_EXISTS"))?;
        f.write_all(&marker.canonical_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|_| invalid("COVERED_BOUNDARY_WRITE"))?;
        drop(f);
        if load(&path)? != *marker {
            return Err(invalid("COVERED_BOUNDARY_READBACK"));
        }
        #[cfg(feature = "local-covered-journal")]
        if marker.str_field("action")? == "REPLACE" {
            durable::cut("REPLACE_MARKED", version);
        }
        Ok(())
    }

    fn start(&self, run: ProgramStream) -> Result<WorkerStream<LocalWorker>> {
        run.attach(|install| LocalWorker::start(&self.worker, install))
    }

    fn open_state(&mut self, prior: &str) -> Result<(Json, Owner)> {
        let run = self.stream()?;
        if prior == "-" {
            self.pools.verify(None)?;
            if self.root.join("head.json").try_exists().unwrap_or(true)
                || self.marker(1).try_exists().unwrap_or(true)
            {
                return Err(invalid("COVERED_OWNER_EXISTS"));
            }
            let initial = opening(self.schema(), &self.name, &self.worker, &self.pin.hex());
            #[cfg(feature = "local-covered-journal")]
            let initial = if let Some(connection) = &self.journal {
                initial
                    .set("cluster_id", Json::str(&connection.cluster_id))
                    .set("journal", durable::projection(&run)?)
            } else {
                initial
            };
            #[cfg(feature = "local-covered-journal")]
            if let Some(connection) = &self.journal {
                connection.require_fresh(&initial)?;
            }
            let head = self.authorize(initial, true)?;
            let active = self.start(run)?;
            self.recheck(&head)?;
            return Ok((self.save(None, head, "DEPLOY")?, Owner::Running(active)));
        }
        let head = load(&self.root.join("head.json"))?;
        if Digest::of_json(&head).hex() != prior {
            return Err(invalid("COVERED_STALE_HEAD"));
        }
        self.check(&head)?;
        self.pools
            .verify_reopen(head.uint_field("version")?, |n| load(&self.marker(n)))?;
        let stage = head.str_field("stage")?;
        if stage == "RUNNING" {
            return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED"));
        }
        let through = head.uint_field::<usize>("through")?;
        let cursor = object(&head, "cursor")?;
        let run = if through == 0 && cursor == &Json::Null {
            run
        } else {
            if object(cursor, "report")?.uint_field::<usize>("through")? != through {
                return Err(invalid("COVERED_FRONTIER"));
            }
            run.restore(cursor)?
        };
        #[cfg(feature = "local-covered-journal")]
        if self.journal.is_some() && head.get("journal") != Some(&durable::projection(&run)?) {
            return Err(invalid("COVERED_JOURNAL_MISMATCH"));
        }
        let owner = match stage {
            "PAUSED" if !run.finished() => {
                verify_pause(&head)?;
                Owner::Paused(run)
            }
            "STOPPED" => stopped(run),
            "COMPLETE" | "PENDING" if run.finished() => Owner::Terminal,
            _ => return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED")),
        };
        Ok((head, owner))
    }
}

fn opening(schema: &str, lane: &str, worker: &str, header: &str) -> Json {
    Json::object()
        .set("schema", Json::str(schema))
        .set("lane", Json::str(lane))
        .set("worker_sha256", Json::str(worker))
        .set("header_sha256", Json::str(header))
        .set("through", Json::int(0))
        .set("receipt_cursor", Json::int(0))
        .set("receipt_sha256", Json::Null)
        .set("cursor", Json::Null)
        .set("stage", Json::str("RUNNING"))
        .set("generation", Json::int(0))
        .set("pause", Json::Null)
        .set("used", Json::array(vec![]))
}

enum Owner {
    Running(WorkerStream<LocalWorker>),
    Paused(ProgramStream),
    Posting(ProgramStream),
    Terminal,
}

fn stopped(run: ProgramStream) -> Owner {
    if run.can_post_stopped() {
        Owner::Posting(run)
    } else {
        Owner::Terminal
    }
}

fn state_pins(cursor: &Json) -> Result<Json> {
    let workers = object(cursor, "report")?
        .config_array("workers")?
        .ok_or_else(|| invalid("COVERED_STATES"))?;
    Ok(Json::array(
        workers
            .iter()
            .map(|w| object(w, "state_sha256").cloned())
            .collect::<Result<Vec<_>>>()?,
    ))
}

fn verify_pause(head: &Json) -> Result<()> {
    let cursor = object(head, "cursor")?;
    let pause = object(head, "pause")?;
    let n = head.uint_field::<usize>("receipt_cursor")?;
    let events = cursor
        .config_array("events")?
        .ok_or_else(|| invalid("COVERED_HISTORY"))?;
    let reported =
        object(cursor, "report")?.str_field("schema")? == "local-covered-program-result/3";
    if n == 0
        || n > events.len()
        || events[n..].iter().any(|e| {
            e.str_field("type") != Ok("CLOCK") && !(reported && e.str_field("type") == Ok("FEE"))
        })
        || pause.str_field("schema")? != "covered-paused/1"
        || pause.uint_field::<usize>("through")? != n
        || pause.uint_field::<usize>("receipt_cursor")? != n
        || pause.get("receipt_sha256") != head.get("receipt_sha256")
        || pause.get("states") != Some(&state_pins(cursor)?)
        || pause.get("generation") != head.get("generation")
    {
        return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED"));
    }
    Ok(())
}

impl Lane {
    fn step(&mut self, owner: Owner, head: &Json, request: &Json) -> Result<(Json, Owner)> {
        if request.str_field("after_sha256")? != Digest::of_json(head).hex() {
            return Err(invalid("COVERED_STALE_COMMAND"));
        }
        let action = request.str_field("action")?;
        if action == "EVENT" {
            request.config_fields("covered event", &["action", "after_sha256", "event"])?;
        } else {
            request.config_fields("covered command", &["action", "after_sha256"])?;
        }
        self.check(head)?;
        let mut new = head.clone();
        let next = match (owner, action) {
            (Owner::Posting(run), "EVENT") => {
                let event = object(request, "event")?;
                if !run.permits_passive(event, true) {
                    return Err(invalid("COVERED_TERMINAL"));
                }
                let run = run.advance(event.clone())?;
                new = self
                    .project(new, &run)?
                    .set("through", Json::int(head.int_field("through")? + 1));
                stopped(run)
            }
            (Owner::Terminal | Owner::Posting(_), _) => return Err(invalid("COVERED_TERMINAL")),
            (owner, "STOP") => {
                // Detach the Worker before preserving the economic state.
                // Only previously committed deliveries may post after STOP.
                drop(owner);
                new = new.set("stage", Json::str("STOPPED"));
                if head.int_field("through")? == 0 {
                    Owner::Terminal
                } else {
                    stopped(self.stream()?.restore(object(head, "cursor")?)?)
                }
            }
            (Owner::Running(run), "PAUSE") => {
                if head.str_field("receipt_sha256")? != run.receipt_pin().hex() {
                    return Err(invalid("COVERED_RECEIPT_REQUIRED"));
                }
                let (stream, worker, proof) = run.pause()?;
                worker.finish()?;
                let seal = proof
                    .set("receipt_sha256", object(head, "receipt_sha256")?.clone())
                    .set("after_sha256", object(request, "after_sha256")?.clone())
                    .set("generation", object(head, "generation")?.clone());
                new = new.set("stage", Json::str("PAUSED")).set("pause", seal);
                verify_pause(&new)?;
                Owner::Paused(stream)
            }
            (Owner::Paused(run), "RESUME") => {
                verify_pause(head)?;
                new = self.authorize(new, false)?;
                let active = self.start(run)?;
                self.recheck(&new)?;
                Owner::Running(active)
            }
            (owner, "EVENT") => {
                let event = object(request, "event")?.clone();
                let (mut next, active) = match owner {
                    Owner::Running(run) => {
                        self.recheck(head)?;
                        let run = run.advance(event)?;
                        new = self
                            .project(new, run.stream())?
                            .set("receipt_sha256", Json::str(run.receipt_pin().hex()))
                            .set("receipt_cursor", Json::int(head.int_field("through")? + 1));
                        (Owner::Running(run), true)
                    }
                    Owner::Paused(run) => {
                        if !run.permits_passive(&event, false) {
                            return Err(invalid("COVERED_PAUSED"));
                        }
                        let run = run.advance(event)?;
                        new = self.project(new, &run)?;
                        (Owner::Paused(run), false)
                    }
                    Owner::Terminal | Owner::Posting(_) => unreachable!(),
                };
                let report = object(object(&new, "cursor")?, "report")?;
                let through = object(report, "through")?.clone();
                let status = report.str_field("status")?.to_owned();
                if status != "PREFIX" {
                    if let Owner::Running(run) = next {
                        run.into_peer().finish()?;
                    }
                    next = Owner::Terminal;
                    new = new.set("stage", Json::str(status));
                }
                new = new.set("through", through);
                if active {
                    self.recheck(head)?;
                } else {
                    verify_pause(&new)?;
                }
                next
            }
            _ => return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED")),
        };
        let saved = self.save(Some(head), new, action)?;
        Ok((saved, next))
    }
}

fn send(head: &Json) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(&head.canonical_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .and_then(|_| out.flush())
        .map_err(|_| invalid("COVERED_OUTPUT"))
}

/// Start a registered, file-backed local simulation. The Worker is always
/// resolved beside the Service executable. The workspace only supplies data.
pub fn run_local(workspace: &Path, name: &str, worker: &str, header: &str, prior: &str) -> Result<()> {
    regular(workspace, true)?;
    let workspace = workspace.canonicalize().map_err(|_| invalid("COVERED_PATH"))?;
    let lane = Lane::open_in(Profile::Local, &workspace, name, worker, header)?;
    serve(lane, prior)
}

#[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
pub fn run(name: &str, worker: &str, header: &str, prior: &str) -> Result<()> {
    serve(Lane::open(name, worker, header)?, prior)
}

#[cfg(feature = "local-covered-journal")]
pub fn run_journal(name: &str, worker: &str, header: &str, prior: &str) -> Result<()> {
    let mut lane = Lane::open(name, worker, header)?;
    lane.journal = Some(durable::Connection::open()?);
    serve(lane, prior)
}

fn serve(mut lane: Lane, prior: &str) -> Result<()> {
    let (mut head, mut owner) = lane.open_state(prior)?;
    send(&head)?;
    let mut input = std::io::stdin().lock();
    loop {
        let mut bytes = Vec::new();
        input
            .by_ref()
            .take((1 << 20) + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| invalid("COVERED_INPUT"))?;
        if bytes.is_empty() {
            return if matches!(owner, Owner::Running(_)) {
                Err(invalid("RESUME_PAUSED_OWNER_REQUIRED"))
            } else {
                Ok(())
            };
        }
        if bytes.pop() != Some(b'\n') {
            return Err(invalid("COVERED_FRAME"));
        }
        let request = canonical(&bytes)?;
        if let Owner::Running(run) = &owner {
            if request.str_field("action")? == "PAUSE"
                && request.str_field("after_sha256")? == Digest::of_json(&head).hex()
            {
                request.config_fields("covered pause", &["action", "after_sha256"])?;
                let reason = if head.str_field("receipt_sha256").ok()
                    != Some(run.receipt_pin().hex().as_str())
                {
                    Some("COVERED_RECEIPT_REQUIRED")
                } else if run.stream().has_queued() {
                    Some("COVERED_QUEUE_ACTIVE")
                } else {
                    None
                };
                if let Some(code) = reason {
                    lane.check(&head)?;
                    send(
                        &Json::object()
                            .set("schema", Json::str("covered-paper-refusal/1"))
                            .set("after_sha256", object(&request, "after_sha256")?.clone())
                            .set("code", Json::str(code)),
                    )?;
                    continue;
                }
            }
        }
        (head, owner) = lane.step(owner, &head, &request)?;
        send(&head)?;
    }
}
