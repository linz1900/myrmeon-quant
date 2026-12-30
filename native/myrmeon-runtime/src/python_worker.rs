//! One external callback per Worker or local Replay. Only the profile selects code.
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{DomainEvent, DomainEventType};
use myrmeon_core::fixed::Cash;
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use myrmeon_core::strategy::{
    custom::{Inputs, Outputs, Spec},
    ComponentPlanEngine,
};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::Duration;

#[cfg(windows)]
mod windows;

const MAX_LINE: usize = 16_384;
const TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn bind(engine: &mut ComponentPlanEngine) -> Result<()> {
    engine.bind_replay_callback(callback)
}

pub fn run_profile_replay(config: &Path, out: &Path) -> Result<Json> {
    crate::backtest::run_external(config, out, |spec, inputs, time, trigger| {
        invoke(spec, inputs, time, trigger, true)
    })
}

pub(crate) fn bind_paper(engine: &mut ComponentPlanEngine) -> Result<()> {
    engine.bind_replay_callback(|spec, inputs, time, trigger| {
        invoke(spec, inputs, time, trigger, true)
    })
}

fn failed() -> EconError {
    EconError::Unsupported("External strategy callback unavailable or invalid. Worker must stop")
}

thread_local! {
    static SESSION: RefCell<Session> = const { RefCell::new(Session::Fresh) };
    static STATE: RefCell<String> = const { RefCell::new(String::new()) };
    #[cfg(test)]
    static TEST_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn checked_state(m: &Json) -> Result<&str> {
    let value = m.str_field("state")?;
    if value.len() > 4096 {
        return Err(failed());
    }
    Ok(value)
}

pub(crate) fn set_state(m: &Json) -> Result<()> {
    let value = checked_state(m)?;
    STATE.with(|slot| value.clone_into(&mut slot.borrow_mut()));
    Ok(())
}

pub(crate) fn state() -> String {
    STATE.with(|slot| slot.borrow().clone())
}

pub(crate) const OBSERVATION_FIELDS: &[&str] = &[
    "venue",
    "instrument",
    "product",
    "side",
    "price",
    "qty",
    "fee",
    "fee_asset",
    "gross_quote",
    "kind",
    "state",
    "filled_qty",
    "released",
    "reduce_only",
    "close_only",
    "native_trade_id",
];

/// The caller filters by strategy instance. Only expose scalars from the
/// economic record, never a free-form venue payload or account identifiers.
pub(crate) fn observation(e: &DomainEvent) -> Option<Json> {
    use DomainEventType::*;
    e.strategy_instance.as_ref()?;
    if !matches!(
        e.event_type,
        OrderInstalled
            | TransportInstalled
            | OrderSent
            | OrderAcknowledged
            | FillApplied
            | OrderTerminal
            | ReservationReleased
    ) {
        return None;
    }
    let mut event = Json::object()
        .set("kind", Json::str(e.event_type.as_str()))
        .set("epoch", Json::int(e.stream_epoch as i64))
        .set("sequence", Json::int(e.sequence as i64))
        .set("time_ns", Json::int(e.logical_time.ticks_ns))
        .set("order_id", Json::str(e.order_ref?.hex()));
    if let Some(fill) = e.fill_ref {
        event = event.set("fill_ref", Json::str(fill.hex()));
    }
    let mut report = Json::object();
    for source in std::iter::once(&e.payload).chain(e.payload.get("report")) {
        for &field in OBSERVATION_FIELDS {
            if let Some(value @ (Json::Str(_) | Json::Bool(_))) = source.get(field) {
                report = report.set(field, value.clone());
            }
        }
        if let Some(time) = source
            .get("time")
            .and_then(|t| t.int_field("ticks_ns").ok())
        {
            report = report.set("time_ns", Json::int(time));
        }
    }
    Some(event.set("report", report))
}

pub(crate) fn observe(spec: &Spec, paper: bool, memory: &mut Json, event: &Json) -> Result<()> {
    if !spec.events || !spec.external() || memory.str_field("schema")? != "external/1" {
        return Err(failed());
    }
    let previous = (memory.int_field("epoch")?, memory.int_field("sequence")?);
    let next = (event.int_field("epoch")?, event.int_field("sequence")?);
    let digest = Digest::of_json(event);
    // A Journal epoch change does not restart economic sequence numbers.
    // Filtering for a strategy permits gaps, never reuse of an old position.
    if previous.0 < 0 || previous.1 < 0 || next.1 <= 0 || next.0 < previous.0 || next.1 < previous.1 {
        return Err(failed());
    }
    if next.1 == previous.1 {
        if next.0 != previous.0 || memory.str_field("last_event")? != digest.hex() {
            return Err(failed());
        }
        return set_state(memory);
    }
    set_state(memory)?;
    let time = event.int_field("time_ns")?;
    SESSION.with(|slot| {
        let mut session = slot.try_borrow_mut().map_err(|_| failed())?;
        session.require_mode(paper)?;
        session.step(
            spec,
            Step::Observation(event),
            time,
            digest,
            TIMEOUT,
            || launch(spec, paper),
        )
    })?;
    *memory = std::mem::replace(memory, Json::Null)
        .set("state", Json::str(state()))
        .set("epoch", Json::int(next.0))
        .set("sequence", Json::int(next.1))
        .set("last_event", Json::str(digest.hex()));
    Ok(())
}

enum Step<'a> {
    Decision(&'a Inputs),
    Observation(&'a Json),
}

pub(crate) fn session_failed() -> bool {
    SESSION.with(|slot| matches!(*slot.borrow(), Session::Failed))
}

fn callback(spec: &Spec, inputs: &Inputs, time_ns: i64, trigger: Digest) -> Result<Outputs> {
    invoke(spec, inputs, time_ns, trigger, false)
}

fn invoke(
    spec: &Spec,
    inputs: &Inputs,
    time_ns: i64,
    trigger: Digest,
    paper: bool,
) -> Result<Outputs> {
    SESSION.with(|slot| {
        let mut session = slot.try_borrow_mut().map_err(|_| failed())?;
        session.require_mode(paper)?;
        session.step(
            spec,
            Step::Decision(inputs),
            time_ns,
            trigger,
            TIMEOUT,
            || launch(spec, paper),
        )
    })
}

fn launch(spec: &Spec, paper: bool) -> Result<Host> {
    launch_bound(spec, paper, false)
}

fn launch_bound(spec: &Spec, paper: bool, require_history: bool) -> Result<Host> {
    // Even a replacement thread must not silently start another copy.
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    // Test workers have per-thread, isolated roots. Production remains one-shot.
    if !cfg!(test) && CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(failed());
    }
    #[cfg(not(test))]
    let root = std::env::var_os(if paper {
        "MYRMEON_PAPER_CALLBACK_ROOT"
    } else {
        "MYRMEON_OPERATOR_ROOT"
    })
    .ok_or_else(failed)?;
    // Unit tests cannot fall through to a real operator workspace.
    #[cfg(test)]
    let root = TEST_ROOT
        .with(|slot| slot.borrow().clone())
        .ok_or_else(failed)?;
    Host::start_bound(Path::new(&root), spec, paper, require_history)
}

// Install and recovery have already validated the program. Keep file I/O,
// digest verification and process creation out of the first decision.
// Never send a synthetic step or reset a session advanced during recovery.
pub(crate) fn prepare(spec: &Spec, paper: bool) -> Result<()> {
    prepare_bound(spec, paper, false)
}

pub(crate) fn prepare_bound(spec: &Spec, paper: bool, require_history: bool) -> Result<()> {
    SESSION.with(|slot| {
        let mut session = slot.try_borrow_mut().map_err(|_| failed())?;
        session.require_mode(paper)?;
        match &*session {
            Session::Running(host) if !require_history && &host.spec == spec => return Ok(()),
            Session::Fresh => (),
            _ => return Err(failed()),
        }
        *session = Session::Failed;
        *session = Session::Running(Box::new(launch_bound(spec, paper, require_history)?));
        Ok(())
    })
}

enum Session {
    Fresh,
    Running(Box<Host>),
    Failed,
}

impl Session {
    fn require_mode(&mut self, paper: bool) -> Result<()> {
        if let Self::Running(host) = self {
            if matches!(host.child, Process::Paper(_)) != paper {
                *self = Self::Failed;
                return Err(EconError::Unsupported(
                    "External callback execution mode changed",
                ));
            }
        }
        Ok(())
    }

    fn step(
        &mut self,
        spec: &Spec,
        step: Step<'_>,
        time_ns: i64,
        trigger: Digest,
        timeout: Duration,
        start: impl FnOnce() -> Result<Host>,
    ) -> Result<Outputs> {
        // Leave the session failed and drop the child on every early return.
        // A lost reply cannot tell us whether the callback already ran.
        let mut host = match std::mem::replace(self, Self::Failed) {
            Self::Fresh => Box::new(start()?),
            Self::Running(host) => host,
            Self::Failed => return Err(failed()),
        };
        if &host.spec != spec {
            return Err(failed());
        }
        let (inputs, event) = match step {
            Step::Decision(inputs) if inputs.keys().eq(spec.inputs.keys()) => (
                Json::Object(
                    inputs
                        .iter()
                        .map(|(key, value)| {
                            (
                                key.clone(),
                                Json::str(Cash::from_raw(*value).to_canonical()),
                            )
                        })
                        .collect(),
                ),
                None,
            ),
            Step::Observation(event) if spec.events => (Json::object(), Some(event)),
            _ => return Err(failed()),
        };
        let expected = spec.paper_replay.as_ref().map(|profile| match event {
            Some(row) => crate::worker::reviewed_events::reduce(profile, &state(), row),
            None => Ok(state()),
        }).transpose()?;
        let mut frame = Json::object()
            .set("name", Json::str(&spec.name))
            .set("version", Json::int(spec.version))
            .set("source_sha256", Json::str(spec.digest.hex()))
            .set("time_ns", Json::str(time_ns.to_string()))
            .set("inputs", inputs);
        frame = if spec.events {
            frame
                .set("schema", Json::str("myrmeon-strategy-step/2"))
                .set("event", event.cloned().unwrap_or(Json::Null))
                .set("state", Json::str(state()))
        } else {
            frame.set("schema", Json::str("myrmeon-strategy-step/1"))
        };
        let id = Digest::of_json(&frame.clone().set("trigger", Json::str(trigger.hex()))).hex();
        let mut line = frame.set("id", Json::str(&id)).canonical_bytes();
        line.push(b'\n');
        let reply = host.exchange(line, timeout).map_err(|error| {
            if matches!(error, EconError::DeadlineExceeded{..}) || matches!(host.child, Process::Paper(_)) {
                error
            } else {
                EconError::Unsupported("External strategy callback failed under required Windows isolation. Worker must stop")
            }
        })?;
        let result = decode(&reply, &id, spec, event.is_some(), expected.as_deref()).map_err(|_| failed())?;
        *self = Self::Running(host);
        Ok(result)
    }
}

fn decode(line: &str, id: &str, spec: &Spec, event: bool, expected: Option<&str>) -> Result<Outputs> {
    let reply = Json::parse(line)?;
    reply.config_fields(
        "strategy response",
        if spec.events {
            &["id", "outputs", "state"]
        } else {
            &["id", "outputs"]
        },
    )?;
    let values = reply
        .get("outputs")
        .and_then(Json::as_object)
        .ok_or_else(failed)?;
    if reply.str_field("id")? != id
        || (event && !values.is_empty())
        || (!event && !values.keys().eq(spec.outputs.iter()))
    {
        return Err(failed());
    }
    let outputs = values
        .iter()
        .map(|(key, value)| {
            let number = match value {
                Json::Null => None,
                _ => Some(Cash::parse(value.as_str().ok_or_else(failed)?)?.raw()),
            };
            Ok((key.clone(), number))
        })
        .collect::<Result<Outputs>>()?;
    if spec.events {
        if let Some(next) = expected {
            if checked_state(&reply)? != next {
                return Err(failed());
            }
        }
        set_state(&reply)?;
    }
    Ok(outputs)
}

struct Host {
    spec: Spec,
    child: Process,
    requests: SyncSender<Vec<u8>>,
    responses: Receiver<String>,
}

enum Process {
    Paper(Child),
    #[cfg(windows)]
    Operator(windows::Isolated),
}

impl Process {
    fn running(&mut self) -> Result<bool> {
        match self {
            Self::Paper(child) => Ok(child.try_wait().map_err(|_| failed())?.is_none()),
            #[cfg(windows)]
            Self::Operator(child) => child.running(),
        }
    }
}

struct Pipes {
    child: Process,
    input: Box<dyn Write + Send>,
    output: Box<dyn Read + Send>,
}

impl Drop for Process {
    fn drop(&mut self) {
        match self {
            Self::Paper(child) => {
                if child.kill().is_ok() {
                    let _ = child.wait();
                } else {
                    let _ = child.try_wait();
                }
            }
            #[cfg(windows)]
            Self::Operator(_) => {} // Isolated owns the process handle and termination.
        }
    }
}

impl Host {
    #[cfg(test)]
    fn start(root: &Path, spec: &Spec) -> Result<Self> {
        Self::start_profile(root, spec, true)
    }

    #[cfg(test)]
    fn start_profile(root: &Path, spec: &Spec, paper: bool) -> Result<Self> {
        Self::start_bound(root, spec, paper, false)
    }

    fn start_bound(root: &Path, spec: &Spec, paper: bool, require_history: bool) -> Result<Self> {
        let _profile_files = if spec.paper_replay.is_some() {
            if !paper { return Err(failed()); }
            Some(crate::worker::reviewed_events::pin_profile(spec)?)
        } else {
            None
        };
        if require_history && (!paper || !spec.rust_process) {
            return Err(failed());
        }
        if !root.is_absolute() || !spec.external() {
            return Err(failed());
        }
        let root = root.canonicalize().map_err(|_| failed())?;
        let file = |relative: &str| -> Result<PathBuf> {
            let path = root.join(relative);
            if !path.is_file() || path.canonicalize().map_err(|_| failed())? != path {
                return Err(failed());
            }
            Ok(path)
        };
        if paper && root.join("operator-profile.json").exists() {
            return Err(failed());
        }
        if spec.rust_process {
            if !paper {
                file("operator-profile.json")?;
            }
            let exe = file(&format!("strategies/{}.exe", spec.digest.hex()))?;
            let (_pinned, digest) = crate::worker::fill_history::pin(&exe).map_err(|_| failed())?;
            if digest != spec.digest {
                return Err(failed());
            }
            let pipes = if paper {
                let cwd = exe.parent().ok_or_else(failed)?;
                match crate::worker::fill_history::command(spec)? {
                    Some((command, _worker_pin)) => Self::spawn(command, cwd)?,
                    None if require_history => return Err(failed()),
                    None => Self::spawn(Command::new(&exe), cwd)?,
                }
            } else {
                #[cfg(not(windows))]
                return Err(failed());
                #[cfg(windows)]
                windows::launch(&exe, None, spec, "")?
            };
            return Self::connect(spec, pipes);
        }
        let profile = crate::jsonutil::load(&file(if paper {
            "python-profile.json"
        } else {
            "operator-profile.json"
        })?)
        .map_err(|_| failed())?;
        let python = Path::new(profile.str_field("python").map_err(|_| failed())?);
        if !python.is_absolute() || !python.is_file() {
            return Err(failed());
        }
        #[cfg(windows)]
        if !python
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(failed());
        }
        let script = file("program/tools/research/myrmeon_callback_host.py")?;
        let sdk = file("program/tools/research/myrmeon_strategy.py")?;
        let source = file(&format!("strategies/{}.py", spec.digest.hex()))?;
        // The host also checks the exact bytes it compiles after the first request.
        if Digest::of(&std::fs::read(&source).map_err(|_| failed())?) != spec.digest {
            return Err(failed());
        }

        let outputs = spec
            .outputs
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let pipes = if paper {
            Self::paper(python, &root, &script, &source, spec, &outputs)?
        } else {
            #[cfg(not(windows))]
            {
                let _ = sdk;
                return Err(EconError::Unsupported(
                    "operator Python isolation requires Windows",
                ));
            }
            #[cfg(windows)]
            windows::launch(python, Some((&sdk, &script, &source)), spec, &outputs)?
        };
        Self::connect(spec, pipes)
    }

    fn paper(
        python: &Path,
        root: &Path,
        script: &Path,
        source: &Path,
        spec: &Spec,
        outputs: &str,
    ) -> Result<Pipes> {
        let mut cmd = Command::new(python);
        cmd.args(["-I", "-B", "-u"])
            .arg(script)
            .arg("--source")
            .arg(source)
            .arg("--sha256")
            .arg(spec.digest.hex())
            .arg(format!("--name={}", spec.name))
            .arg("--version")
            .arg(spec.version.to_string())
            .arg(format!("--outputs={outputs}"));
        Self::spawn(cmd, &root.join("program"))
    }

    fn spawn(mut cmd: Command, cwd: &Path) -> Result<Pipes> {
        cmd.env_clear()
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
            for key in ["SystemRoot", "WINDIR"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }

        let mut child = cmd.spawn().map_err(|_| failed())?;
        let input = Box::new(child.stdin.take().ok_or_else(failed)?);
        let output = Box::new(child.stdout.take().ok_or_else(failed)?);
        Ok(Pipes {
            child: Process::Paper(child),
            input,
            output,
        })
    }

    fn connect(spec: &Spec, pipes: Pipes) -> Result<Self> {
        let (requests, commands) = mpsc::sync_channel::<Vec<u8>>(1);
        let (replies, responses) = mpsc::sync_channel(1);
        let host = Self {
            spec: spec.clone(),
            child: pipes.child,
            requests,
            responses,
        };
        let mut writer = pipes.input;
        let mut reader = BufReader::new(pipes.output);
        // Both directions can block. Keep them off the decision thread and
        // cover the whole exchange with a single receive deadline.
        std::thread::Builder::new()
            .name("python-callback-io".into())
            .spawn(move || {
                for request in commands {
                    let mut line = String::new();
                    if writer.write_all(&request).is_err()
                        || writer.flush().is_err()
                        || reader
                            .by_ref()
                            .take(MAX_LINE as u64 + 1)
                            .read_line(&mut line)
                            .is_err()
                        || line.len() > MAX_LINE
                        || !line.ends_with('\n')
                        || replies.try_send(line).is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| failed())?;
        Ok(host)
    }

    fn exchange(&mut self, request: Vec<u8>, timeout: Duration) -> Result<String> {
        if request.len() > MAX_LINE || !self.child.running()? {
            return Err(failed());
        }
        self.requests.try_send(request).map_err(|_| failed())?;
        let line = self.responses.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => EconError::DeadlineExceeded {
                kind: "External strategy callback",
            },
            RecvTimeoutError::Disconnected => failed(),
        })?;
        if !self.child.running()? {
            return Err(failed());
        }
        Ok(line)
    }
}

#[cfg(test)]
#[path = "../tests/mc_support/mod.rs"]
mod mc_support;

#[cfg(test)]
mod economic_callback;

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::strategy::Program;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    struct Fixture {
        root: PathBuf,
        program: Program,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            SESSION.with(|slot| slot.replace(Session::Failed));
            TEST_ROOT.with(|slot| slot.replace(None));
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        fn new(source: &[u8]) -> Option<Self> {
            let python = PathBuf::from(std::env::var_os("MYRMEON_TEST_PYTHON")?);
            assert!(python.is_absolute() && python.is_file());
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "myrmeon python {}-{}-{}",
                std::process::id(),
                crate::jsonutil::now_ns(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let digest = Digest::of(source).hex();
            let program = serde_json::json!({"schema":"myrmeon-strategy-ir/1","rules":[{
                "id":"custom","when":{"kind":"ALWAYS"},"action":{"kind":"CUSTOM_STRATEGY",
                "name":"inventory_target","language":"PYTHON","version":1,"source_sha256":digest,
                "inputs":{"bid":{"kind":"BEST_BID"},"position":{"kind":"POSITION"},
                    "entry":{"kind":"CONST","value":"100"},"exit":{"kind":"CONST","value":"105"},
                    "size":{"kind":"CONST","value":"1"}},"outputs":["target"]}},
                {"id":"trade","when":{"kind":"ALWAYS"},"action":{"kind":"TARGET_POSITION_IOC",
                    "quantity":{"kind":"STRATEGY_OUTPUT","name":"target"},"price_offset_bps":0}}]});
            let program = Program::from_json(&Json::parse(&program.to_string()).unwrap()).unwrap();
            let fixture = Self { root, program };
            let tools = fixture.root.join("program/tools/research");
            fs::create_dir_all(&tools).unwrap();
            for file in ["myrmeon_callback_host.py", "myrmeon_strategy.py"] {
                fs::copy(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../tools/research")
                        .join(file),
                    tools.join(file),
                )
                .unwrap();
            }
            fs::create_dir(fixture.root.join("strategies")).unwrap();
            fs::write(fixture.root.join(format!("strategies/{digest}.py")), source).unwrap();
            let profile = serde_json::json!({"python":python});
            fs::write(
                fixture.root.join("python-profile.json"),
                format!("\u{feff}{profile}"),
            )
            .unwrap();
            Some(fixture)
        }

        fn spec(&self) -> &Spec {
            self.program.custom().unwrap()
        }

        fn step(&self, session: &mut Session, bid: i128, timeout: Duration) -> Result<Outputs> {
            let inputs = [
                ("bid", bid),
                ("entry", 100),
                ("exit", 105),
                ("position", 0),
                ("size", 1),
            ]
            .into_iter()
            .map(|(key, v)| (key.into(), v * 100_000_000))
            .collect();
            session.step(
                self.spec(),
                Step::Decision(&inputs),
                100,
                Digest::of(&bid.to_le_bytes()),
                timeout,
                || Host::start(&self.root, self.spec()),
            )
        }
    }

    #[test]
    fn bound_python_drives_component_plan_intents() {
        exercise_bound_python(false);
    }

    #[test]
    fn custom_external_score_drives_python_but_cannot_supply_an_execution_price() {
        exercise_bound_python(true);
    }

    fn exercise_bound_python(external_score: bool) {
        use super::mc_support as mc;
        use myrmeon_core::component::ComponentLimits;
        use myrmeon_core::event::Action;
        use myrmeon_core::fixed::Price;
        use myrmeon_core::ids::{Product, Side};
        use myrmeon_core::market::ChannelKind;
        use myrmeon_core::strategy::{ExecutionScope, StrategyEngine, WorkerState};

        let Some(f) = Fixture::new(include_bytes!(
            "../../../examples/custom-strategy/inventory_target.py"
        )) else {
            return;
        };
        let book = mc::spot_book(2_000_000_000);
        let plan = mc::plan(vec![], vec![]);
        let mut sources = vec![book.clone()];
        let mut program = f.program.clone();
        if external_score {
            use myrmeon_core::market::custom;
            let mut b = book.clone();
            b.alias = "reference".into();
            b.venue = myrmeon_core::ids::VenueId::new("custom").unwrap();
            b.channel = ChannelKind::Custom;
            b.required_fields = vec!["custom.decimal.score".into()];
            b.required_depth = 0;
            b.schema_version = custom::schema(&b.required_fields).unwrap();
            sources.push(b);
            let mut doc: serde_json::Value =
                serde_json::from_str(&program.to_json().canonical_string()).unwrap();
            doc["rules"][0]["action"]["inputs"]["bid"] = serde_json::json!({
                "kind":"RAW_FIELD", "alias":"reference", "field":"custom.decimal.score"
            });
            program = Program::from_json(&Json::parse(&doc.to_string()).unwrap()).unwrap();
        }
        let mut manifest = mc::component_manifest(
            plan.clone(),
            sources.clone(),
            vec![ChannelKind::BookSnapshot],
            Product::Spot,
            vec!["READ_MARKET", "SPOT_IOC"],
        );
        manifest.mode_compat = vec!["BACKTEST".into()];
        let mut engine = ComponentPlanEngine::new(program).unwrap();
        bind_paper(&mut engine).unwrap();
        engine
            .set_execution_scope(ExecutionScope {
                venue: book.venue.clone(),
                instrument: book.instrument.clone(),
                product: Product::Spot,
            })
            .unwrap();
        engine
            .install_component_plan(
                &manifest,
                &plan,
                &mc::registry(),
                ComponentLimits::default(),
            )
            .unwrap();
        // No root was available during binding or plan compilation.
        TEST_ROOT.with(|slot| slot.replace(Some(f.root.clone())));
        let mut state = WorkerState::default();
        for (sequence, bid, ask, held, side, price) in [
            (1, "100", "101", "0", Side::Buy, "101"),
            (2, "105", "106", "1", Side::Sell, "105"),
        ] {
            let at = sequence as i64 * 1_000_000_000;
            let (bid, ask, price) = if external_score {
                // The book by itself is inside the no-trade band on both ticks.
                ("102", "103", if sequence == 1 { "103" } else { "102" })
            } else {
                (bid, ask, price)
            };
            let mut events = vec![mc::book_event(book.clone(), sequence, at, bid, ask)];
            if external_score {
                use myrmeon_core::market::{custom::Fields, MarketPayload};
                let mut reference = events[0].clone();
                reference.binding = sources[1].clone();
                reference.schema_version = reference.binding.schema_version.clone();
                reference.kind = ChannelKind::Custom;
                reference.source_generation = 1;
                reference.native_occurrence_id = format!("external-{sequence}");
                let value = if sequence == 1 { "98" } else { "110" };
                let raw = Json::object().set("custom.decimal.score", Json::str(value));
                reference.payload =
                    MarketPayload::Custom(std::sync::Arc::new(Fields::parse(&raw).unwrap()));
                reference.validate().unwrap();
                events.insert(0, reference);
            }
            let mut input = mc::input(
                mc::cut(at, bid, ask, None, sequence),
                at,
                events,
                "500",
                held,
            );
            input.account.position = Cash::parse(held).unwrap().raw();
            input.account.projected_position = Some(input.account.position);
            let draft = engine
                .on_event(&mut state, &input, &mc::virtual_clock(at))
                .unwrap();
            assert!(
                matches!(draft.actions.as_slice(),
                [Action::PlaceIoc {side: actual, price: px, qty, ..}]
                if *actual == side && *px == Price::parse(price).unwrap()
                    && Cash::from(*qty) == Cash::parse("1").unwrap()),
                "unexpected draft: {:?}",
                draft.actions
            );
        }
    }

    #[test]
    #[cfg(windows)]
    fn windows_isolated_operator_callback() {
        let Some(python) = std::env::var_os("MYRMEON_TEST_ISOLATED_PYTHON") else {
            return;
        };
        let canary = std::env::temp_dir().join(format!(
            "myrmeon-private-{}-{}.fixture",
            std::process::id(),
            crate::jsonutil::now_ns()
        ));
        struct Canary(PathBuf);
        impl Drop for Canary {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        fs::File::create_new(&canary)
            .unwrap()
            .write_all(b"synthetic")
            .unwrap();
        let _cleanup = Canary(canary.clone());
        let source = format!(
            r#"
import os
assert 'MYRMEON_TEST_ISOLATED_PYTHON' not in os.environ
def on_event(frame):
    try:
        with open({},'rb'):
            return {{'target':'0'}}
    except PermissionError:
        return {{'target':'1'}}
"#,
            serde_json::json!(canary)
        );
        let f = Fixture::new(source.as_bytes()).unwrap();
        fs::write(
            f.root.join("operator-profile.json"),
            serde_json::json!({"python":PathBuf::from(python)}).to_string(),
        )
        .unwrap();
        let mut session = Session::Fresh;
        let inputs = f.spec().inputs.keys().map(|key| (key.clone(), 0)).collect();
        for time_ns in [100, 110] {
            let out = session
                .step(
                    f.spec(),
                    Step::Decision(&inputs),
                    time_ns,
                    Digest::ZERO,
                    TIMEOUT,
                    || Host::start_profile(&f.root, f.spec(), false),
                )
                .unwrap();
            assert_eq!(
                out["target"],
                Some(100_000_000),
                "private fixture was readable"
            );
        }
    }

    #[test]
    fn observation_excludes_non_order_events_and_account_fields() {
        use myrmeon_core::ids::{LogicalOrderId, LogicalRunId, RiskDomainId, StrategyId};
        use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
        let mut event = DomainEvent::issue(
            RiskDomainId::new("dom").unwrap(), 1, 42, DomainEventType::FillApplied,
            Json::parse(r#"{"report":{"qty":"1.25","fee":"0.01","time":{"ticks_ns":95,"timeline":"private"},"account":"private","provenance":"private","unknown":"private"},"settlement":"private"}"#).unwrap(),
            Some(LogicalOrderId(Digest::ZERO)), None, Some(Digest::ZERO),
            Some(StrategyId::new("s1").unwrap()), LogicalRunId::new("run").unwrap(),
            1, 1, vec![], LogicalTime::new(TimelineId::new("tl").unwrap(),100),
            MonoTime::new("boot",200), "core",
        );
        let frame = observation(&event).unwrap();
        let report = frame.get("report").unwrap();
        assert_eq!(report.str_field("qty").unwrap(), "1.25");
        assert_eq!(report.str_field("fee").unwrap(), "0.01");
        assert_eq!(report.int_field("time_ns").unwrap(), 95);
        assert_eq!(frame.int_field("time_ns").unwrap(), 100);
        assert!(!String::from_utf8(frame.canonical_bytes())
            .unwrap()
            .contains("private"));
        event.event_type = DomainEventType::StopEffective;
        assert!(observation(&event).is_none());
        event.event_type = DomainEventType::OrderInstalled;
        event.strategy_instance = None;
        assert!(observation(&event).is_none());
    }

    #[test]
    fn external_events_restore_after_process_restart_and_commit_only_valid_replies() {
        let Some(f) = Fixture::new(
            br#"
def on_event(frame):
    if frame["event"] is None:
        return {"target":frame["state"]}
    assert not frame["inputs"]
    if frame["event"]["kind"] == "FILL_APPLIED":
        frame["state"] = str(int(frame["state"] or "0") + 1)
        return {}
    return {"target":"1"}
"#,
        ) else {
            return;
        };
        TEST_ROOT.with(|slot| slot.replace(Some(f.root.clone())));
        use super::mc_support as mc;
        use myrmeon_core::component::ComponentLimits;
        use myrmeon_core::ids::Product;
        use myrmeon_core::market::ChannelKind;
        use myrmeon_core::strategy::{ExecutionScope, StrategyEngine, WorkerState};
        let mut doc: serde_json::Value =
            serde_json::from_str(&f.program.to_json().canonical_string()).unwrap();
        doc["rules"][0]["action"]["events"] = serde_json::json!(true);
        let program = Program::from_json(&Json::parse(&doc.to_string()).unwrap()).unwrap();
        let spec = program.custom().unwrap().clone();
        let book = mc::spot_book(2_000_000_000);
        let plan = mc::plan(vec![], vec![]);
        let mut manifest = mc::component_manifest(
            plan.clone(),
            vec![book.clone()],
            vec![ChannelKind::BookSnapshot],
            Product::Spot,
            vec!["READ_MARKET", "SPOT_IOC"],
        );
        manifest.mode_compat = vec!["BACKTEST".into()];
        let installed = || {
            let mut engine = ComponentPlanEngine::new(program.clone()).unwrap();
            bind_paper(&mut engine).unwrap();
            engine
                .set_execution_scope(ExecutionScope {
                    venue: book.venue.clone(),
                    instrument: book.instrument.clone(),
                    product: Product::Spot,
                })
                .unwrap();
            engine
                .install_component_plan(
                    &manifest,
                    &plan,
                    &mc::registry(),
                    ComponentLimits::default(),
                )
                .unwrap();
            engine
        };
        let mut original = installed();
        let event = Json::object()
            .set("epoch", Json::int(1))
            .set("sequence", Json::int(3))
            .set("kind", Json::str("FILL_APPLIED"))
            .set("time_ns", Json::int(100));
        observe(
            &spec,
            true,
            original.callback_memory.as_mut().unwrap(),
            &event,
        )
        .unwrap();
        assert_eq!(state(), "1");
        let saved = original.callback_memory.clone().unwrap();
        let snapshot = original.snapshot(&WorkerState::default());
        drop(original);
        SESSION.with(|slot| slot.replace(Session::Fresh));
        STATE.with(|slot| slot.borrow_mut().clear());
        let mut resumed = installed();
        let invalid = Json::parse(std::str::from_utf8(&snapshot).unwrap())
            .unwrap()
            .set(
                "callback_memory",
                saved.clone().set("program", Json::str(Digest::ZERO.hex())),
            );
        assert!(matches!(
            resumed.restore(&invalid.canonical_bytes(), 0),
            Err(EconError::Unsupported(
                "external strategy checkpoint mismatch"
            ))
        ));
        resumed.restore(&snapshot, 0).unwrap();
        let mut memory = resumed.callback_memory.take().unwrap();
        assert_eq!(memory, saved);
        observe(&spec, true, &mut memory, &event).unwrap();
        assert_eq!(memory, saved);
        assert_eq!(state(), "1");
        assert!(SESSION.with(|slot| matches!(*slot.borrow(), Session::Fresh)));
        for mismatch in [
            event.clone().set("time_ns", Json::int(101)),
            event.clone().set("sequence", Json::int(2)),
            event.clone().set("epoch", Json::int(2)).set("sequence", Json::int(2)),
            event.clone().set("epoch", Json::int(2)),
        ] {
            assert!(observe(&spec, true, &mut memory, &mismatch).is_err());
            assert_eq!(memory, saved);
            assert!(SESSION.with(|slot| matches!(*slot.borrow(), Session::Fresh)));
        }
        let mut second = event.clone().set("epoch", Json::int(2)).set("sequence", Json::int(6));
        observe(&spec, true, &mut memory, &second).unwrap();
        let advanced = memory.clone();
        observe(&spec, true, &mut memory, &second).unwrap();
        assert!(observe(&spec, true, &mut memory, &event.set("sequence", Json::int(7))).is_err());
        assert_eq!(memory, advanced);
        assert_eq!(state(), "2");
        eprintln!("CALLBACK_EPOCH restored=1:3 refused=2:2,2:3,1:7 accepted=2:6 exact_retries=2 fills=2");
        let inputs = spec.inputs.keys().map(|key| (key.clone(), 0)).collect();
        assert_eq!(
            invoke(&spec, &inputs, 101, Digest::ZERO, true).unwrap()["target"],
            Some(200_000_000)
        );
        second = second
            .set("kind", Json::str("ORDER_TERMINAL"))
            .set("sequence", Json::int(7));
        let saved = memory.clone();
        assert!(observe(&spec, true, &mut memory, &second).is_err());
        assert_eq!(memory, saved);
        assert!(session_failed());
        assert!(decode(
            r#"{"id":"x","outputs":{"target":"1"},"state":"bad"}"#,
            "x",
            &spec,
            true,
            None
        )
        .is_err());
        assert!(set_state(&Json::object().set("state", Json::str("x".repeat(4097)))).is_err());
        assert_eq!(state(), "2");
    }

    #[test]
    fn paper_session_cannot_serve_operator_requests() {
        let Some(f) = Fixture::new(b"def on_event(frame): return {'target':'0'}\n") else {
            return;
        };
        let mut session = Session::Fresh;
        f.step(&mut session, 100, TIMEOUT).unwrap();
        session.require_mode(true).unwrap();
        assert!(session.require_mode(false).is_err());
        assert!(matches!(session, Session::Failed));
        assert!(f.step(&mut session, 101, TIMEOUT).is_err());
    }

    #[test]
    fn preparing_before_ready_preserves_state_and_never_injects_a_step() {
        let Some(f) = Fixture::new(
            b"n=0\ndef on_event(frame):\n    global n\n    n+=1\n    return {'target':str(n)}\n",
        ) else {
            return;
        };
        TEST_ROOT.with(|slot| slot.replace(Some(f.root.clone())));
        for n in 1..=2 {
            prepare(f.spec(), true).unwrap();
            SESSION.with(|slot| {
                let mut session = slot.borrow_mut();
                assert!(matches!(*session, Session::Running(_)));
                let outputs = f.step(&mut session, 100 + n, TIMEOUT).unwrap();
                assert_eq!(outputs["target"], Some(n * 100_000_000));
            });
        }
        assert!(prepare(f.spec(), false).is_err());
        assert!(prepare(f.spec(), true).is_err());
    }

    #[test]
    fn synthetic_inventory() {
        let Some(f) = Fixture::new(include_bytes!(
            "../../../examples/custom-strategy/inventory_target.py"
        )) else {
            return;
        };
        let mut session = Session::Fresh;
        assert_eq!(
            f.step(&mut session, 100, TIMEOUT).unwrap()["target"],
            Some(100_000_000)
        );
        assert_eq!(
            f.step(&mut session, 105, TIMEOUT).unwrap()["target"],
            Some(0)
        );
    }

    #[test]
    fn state_and_timeout_are_sticky() {
        let Some(f) = Fixture::new(
            br#"
import os, time
assert "MYRMEON_TEST_PYTHON" not in os.environ
n = 0
def on_event(frame):
    global n
    n += 1
    if n > 2:
        time.sleep(30)
    return {"target": str(n)}
"#,
        ) else {
            return;
        };
        let mut session = Session::Fresh;
        assert_eq!(
            f.step(&mut session, 100, TIMEOUT).unwrap()["target"],
            Some(100_000_000)
        );
        assert_eq!(
            f.step(&mut session, 101, TIMEOUT).unwrap()["target"],
            Some(200_000_000)
        );
        let start = Instant::now();
        assert!(matches!(
            f.step(&mut session, 102, Duration::from_millis(100)),
            Err(EconError::DeadlineExceeded { .. })
        ));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(f.step(&mut session, 103, TIMEOUT).is_err());
        assert!(matches!(session, Session::Failed));
    }

    #[test]
    fn invalid_output_and_changed_source_stop_the_session() {
        let Some(f) = Fixture::new(b"def on_event(frame): return {'target': 1.0}\n") else {
            return;
        };
        let mut session = Session::Fresh;
        assert!(f.step(&mut session, 100, TIMEOUT).is_err());
        assert!(matches!(session, Session::Failed));
        fs::write(
            f.root
                .join(format!("strategies/{}.py", f.spec().digest.hex())),
            b"def on_event(frame): return {'target': '1'}\n",
        )
        .unwrap();
        assert!(Host::start(&f.root, f.spec()).is_err());
        assert!(f.step(&mut session, 101, TIMEOUT).is_err());
    }
}
