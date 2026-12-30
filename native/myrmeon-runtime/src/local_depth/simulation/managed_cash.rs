//! Private, synthetic PAPER peer. The Worker receives only the currently visible
//! cut. Its original proposals are admitted by Core, never by the reference CLI.
use super::*;
use crate::{jsonutil, local_depth::IncrementalDepth, protocol as wire, worker_checkpoint};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_server, read_frame, set_timeouts, write_frame, PeerRole},
};
use std::{
    fs,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[path = "cash_handoff.rs"]
mod handoff;

const REQUEST: &str = "717210afc795d4f7d396a18d52fd4ee2881c9fd90b4a74456c2d30ee82105ab3";
const WORKER: &str = "2ec78f0f4a6f09e3ec7625d55cecd71080212c1e386c54e8f456ea4600a55519";
const PEER: &str = "synthetic-managed-cash";

struct Managed(Child);
impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Managed {
    fn wait(&mut self, success: bool) {
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert_eq!(status.success(), success, "{status}");
                return;
            }
            assert!(Instant::now() < until, "Worker exit timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn recv(socket: &mut TcpStream, kind: &str) -> Json {
    let value = read_frame(socket).unwrap();
    assert_eq!(value.str_field("type"), Ok(kind), "{value:?}");
    value
}

fn send(socket: &mut TcpStream, doc: &Json) {
    write_frame(socket, doc).unwrap();
}

fn launch(lane: &Path, bin: &Path, config: &Json) -> (Managed, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let boot_path = lane.join("boot");
    let boot = boot_namespace(&boot_path).unwrap();
    let path = lane.join("config.json");
    let cfg = config
        .clone()
        .set(
            "service_addr",
            Json::str(listener.local_addr().unwrap().to_string()),
        )
        .set("token", Json::str(PEER))
        .set("boot_file", Json::str(boot_path.to_str().unwrap()))
        .set(
            "log_path",
            Json::str(lane.join("log.jsonl").to_str().unwrap()),
        )
        .set(
            "ready_file",
            Json::str(lane.join("ready.json").to_str().unwrap()),
        )
        .set(
            "report_path",
            Json::str(lane.join("report.json").to_str().unwrap()),
        );
    jsonutil::save_durable(&path, &cfg).unwrap();
    assert_eq!(Digest::of(&fs::read(bin).unwrap()).hex(), WORKER);
    let mut cmd = Command::new(bin);
    cmd.current_dir(lane)
        .arg("--config")
        .arg(&path)
        .stdin(Stdio::null())
        .env_clear()
        .env("MYRMEON_MANAGED_WORKER_TICKET", PEER)
        .env("TEMP", lane)
        .env("TMP", lane)
        .env("TMPDIR", lane);
    for key in ["SystemRoot", "WINDIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut process = Managed(cmd.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(12);
    let mut socket = loop {
        match listener.accept() {
            Ok((s, addr)) => {
                assert!(addr.ip().is_loopback());
                break s;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(process.0.try_wait().unwrap().is_none() && Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("{e}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    set_timeouts(&socket, 12000, 12000).unwrap();
    let hello = handshake_server(&mut socket, PEER, &boot).unwrap();
    assert_eq!(hello.uint_field::<u32>("pid").unwrap(), process.0.id());
    assert_eq!(hello.str_field("logical_session"), Ok("a"));
    assert_eq!(hello.str_field("role"), Ok(PeerRole::Worker.as_str()));
    (process, socket)
}

struct Peer {
    process: Managed,
    socket: TcpStream,
    identity: Json,
    state: PathBuf,
    lane: PathBuf,
    start: usize,
}

fn frontier(run: &Run<'_>, identity: Json) -> Json {
    identity
        .set("input_cursor", Json::int(run.processed as i64))
        .set(
            "accepted_cursor",
            Json::int(run.actors[0].state.accepted_cursor as i64),
        )
}

fn matches_fields(doc: &Json, expected: &Json) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(doc.get(key), Some(value), "{key}");
    }
}

fn last_key(run: &Run<'_>) -> Json {
    run.core
        .accepted_receipts()
        .max_by_key(|r| r.accepted_cursor)
        .map_or(Json::Null, |r| Json::str(&r.decision_key))
}

fn state_pin(run: &Run<'_>) -> Json {
    Json::str(Digest::of(&run.actors[0].state.to_bytes()).hex())
}

impl Peer {
    // A separate process is deliberately denied input coverage on the last
    // restart. It must refuse before READY and leave the verified image intact.
    fn open(
        root: &Path,
        bin: &Path,
        request: &Json,
        run: &Run<'_>,
        previous: Option<&Json>,
        deny: bool,
    ) -> Option<Self> {
        let n = run.processed as i64;
        let generation = run.core.auth_generation() as i64;
        let lane = root.join(if deny {
            "denied".to_string()
        } else {
            format!("session-{n}")
        });
        fs::create_dir(&lane).unwrap();
        let state = root.join("private-state.json");
        let resumed = previous.is_some();
        assert_eq!(state.exists(), resumed);
        assert_eq!(resumed, n > 0);
        let manifest = &run.actors[0].manifest;
        let program = field(&array(request, "strategies").unwrap()[0], "program").unwrap();
        let binding = field(request, "binding").unwrap();
        let digest = manifest.digest();
        let artifact = Digest::of_json(program);
        assert_eq!(artifact, manifest.artifact_digest);
        let scope = crate::worker::receipts::scope("cash", "demo", "a", digest, Some(artifact));
        let config = Json::object()
            .set("mode", Json::str("PAPER"))
            .set("logical_run", Json::str("demo"))
            .set("venue", Json::str(binding.str_field("venue").unwrap()))
            .set(
                "instrument",
                Json::str(binding.str_field("instrument").unwrap()),
            )
            .set("product", Json::str("SPOT"))
            .set("engine", Json::str("legacy"))
            .set("strategy_id", Json::str("a"))
            .set("manifest", manifest.to_json())
            .set("program", program.clone())
            .set("fast_period", Json::int(2))
            .set("slow_period", Json::int(4))
            .set("state_path", Json::str(state.to_str().unwrap()))
            .set("require_restore", Json::Bool(resumed));
        let expected_resume = previous.map_or(Json::Null, |ack| {
            let verified = worker_checkpoint::verify_committed_file(&state, ack).unwrap();
            assert_eq!(verified.get("state_digest"), Some(&state_pin(run)));
            let (header, _) = worker_checkpoint::decode(fs::read(&state).unwrap(), "a").unwrap();
            let resume = header.unwrap().get("resume").unwrap().clone();
            assert_eq!(resume.bool_field("clean_close"), Ok(true));
            assert_eq!(resume.get("pending_decisions"), Some(&Json::object()));
            assert_eq!(resume.get("last_decision_key"), Some(&last_key(run)));
            resume
        });
        let (mut process, mut socket) = launch(&lane, bin, &config);
        let session = if deny { 101 } else { n + 11 };
        let epoch = if deny {
            3
        } else if n == 2 {
            4
        } else {
            n + 1
        };
        send(
            &mut socket,
            &wire::message(wire::WELCOME)
                .set("session", Json::int(session))
                .set("role", Json::str(PeerRole::Worker.as_str())),
        );
        let install = recv(&mut socket, wire::WORKER_INSTALL);
        assert_eq!(install.str_field("management_ticket"), Ok(PEER));
        assert_eq!(install.str_field("strategy"), Ok("a"));
        assert_eq!(
            install.get("execution_instrument"),
            config.get("instrument")
        );
        assert_eq!(install.get("resume_checkpoint"), Some(&expected_resume));
        for key in ["mode", "program", "engine", "logical_run", "manifest"] {
            assert_eq!(install.get(key), config.get(key), "{key}");
        }
        assert_eq!(
            install.str_field("paper_recovery_policy"),
            Ok("DETERMINISTIC_COMPONENTS")
        );
        assert_eq!(install.bool_field("checkpoint_watermark"), Ok(true));
        let identity = Json::object()
            .set("strategy", Json::str("a"))
            .set("scope", Json::str(&scope))
            .set("manifest_digest", Json::str(digest.hex()))
            .set("program_digest", Json::str(artifact.hex()))
            .set("service_epoch", Json::int(epoch))
            .set("owner_session", Json::int(session))
            .set("auth_generation", Json::int(generation));
        let mut recovery = Json::object()
            .set("scope", Json::str(scope))
            .set("service_epoch", Json::int(epoch))
            .set("input_head", Json::int(n))
            .set("first_start", Json::Bool(!resumed));
        if resumed {
            recovery = recovery
                .set("anchor_valid", Json::Bool(true))
                .set("receipts_complete", Json::Bool(true))
                .set("input_coverage", Json::Bool(!deny))
                .set("same_epoch", Json::Bool(false))
                .set("clean_cross_service_restore", Json::Bool(true))
                .set("replay_frames", Json::int(0))
                .set("original_receipts", Json::array(vec![]));
        }
        let installed = wire::message(wire::WORKER_INSTALLED)
            .set("session", Json::int(session))
            .set("strategy", Json::str("a"))
            .set("manifest_digest", Json::str(digest.hex()))
            .set("program_digest", Json::str(artifact.hex()))
            .set(
                "accepted_cursor",
                Json::int(run.actors[0].state.accepted_cursor as i64),
            )
            .set("auth_generation", Json::int(generation))
            .set("worker_recovery", recovery)
            .set("managed_recovery_required", Json::Bool(resumed))
            .set("checkpoint_watermark", Json::Bool(true))
            .set("durable_watermark_required", Json::Bool(true))
            .set("managed_ready_required", Json::Bool(true));
        send(&mut socket, &installed);
        if deny {
            process.wait(false);
            let report = jsonutil::load(&lane.join("report.json")).unwrap();
            assert_eq!(report.str_field("status"), Ok("BLOCKED"));
            assert_eq!(
                report.get("restore").unwrap().str_field("outcome"),
                Ok("UNRECOVERABLE")
            );
            assert!(read_frame(&mut socket).is_err());
            worker_checkpoint::verify_committed_file(&state, previous.unwrap()).unwrap();
            eprintln!(
                "CASH_MANAGED_BLOCK pid={} input={n} missing_coverage=1 intact=1",
                process.0.id()
            );
            return None;
        }
        let ready = recv(&mut socket, "MANAGED_WORKER_READY");
        assert_eq!(
            ready.str_field("outcome"),
            Ok(if resumed {
                "EQUIVALENT_RESTORE"
            } else {
                "APPROVED_REINITIALIZATION"
            })
        );
        assert_eq!(ready.int_field("generation"), Ok(generation));
        assert_eq!(
            ready.get("manifest_digest"),
            identity.get("manifest_digest")
        );
        matches_fields(&ready, &frontier(run, Json::object()));
        let mut peer = Self {
            process,
            socket,
            identity,
            state,
            lane,
            start: run.processed,
        };
        if resumed {
            let gate = wire::message("MANAGED_WORKER_CATCH_UP")
                .set("require_verified_checkpoint", Json::Bool(true))
                .set("input_head", Json::int(n))
                .set(
                    "accepted_cursor",
                    ready.get("accepted_cursor").unwrap().clone(),
                );
            send(&mut peer.socket, &gate);
            let caught = recv(&mut peer.socket, "MANAGED_WORKER_CAUGHT_UP");
            for key in [
                "manifest_digest",
                "generation",
                "accepted_cursor",
                "input_cursor",
            ] {
                assert_eq!(caught.get(key), ready.get(key), "{key}");
            }
            assert_eq!(caught.get("state_digest"), Some(&state_pin(run)));
            peer.verify(run, None);
            eprintln!(
                "CASH_MANAGED_RESTORE pid={} input={n} accepted={} state={}",
                peer.process.0.id(),
                run.actors[0].state.accepted_cursor,
                caught.str_field("state_digest").unwrap()
            );
        }
        Some(peer)
    }

    fn verify(&mut self, run: &Run<'_>, boundary: Option<&Json>) -> Json {
        let ack = recv(&mut self.socket, "WORKER_CHECKPOINT_COMMITTED");
        matches_fields(&ack, &frontier(run, self.identity.clone()));
        assert_eq!(ack.bool_field("clean_close"), Ok(boundary.is_some()));
        let expected = if let Some(seal) = boundary {
            for key in ["pending_digest", "receipt_digest"] {
                assert_eq!(ack.get(key), seal.get(key), "{key}");
            }
            ack.clone()
        } else {
            ack.clone()
                .set("catch_up_state_digest", state_pin(run))
                .set("catch_up_anchor", last_key(run))
        };
        let verified = worker_checkpoint::verify_committed_file(&self.state, &expected).unwrap();
        assert_eq!(verified.get("state_digest"), Some(&state_pin(run)));
        assert!(worker_checkpoint::verify_committed_file(
            &self.state,
            &expected.clone().set("owner_session", Json::int(999))
        )
        .is_err());
        send(
            &mut self.socket,
            &crate::service::checkpoint_reply_verified(&ack),
        );
        ack
    }

    fn stop(mut self, run: &Run<'_>) -> Json {
        let expected = frontier(run, self.identity.clone());
        send(
            &mut self.socket,
            &expected
                .clone()
                .set("type", Json::str("FINAL_INPUT_BOUNDARY"))
                .set("schema", Json::str("myrmeon-final-input-boundary/1"))
                .set("command_id", Json::str(PEER)),
        );
        let ack = recv(&mut self.socket, "FINAL_INPUT_BOUNDARY_ACK");
        matches_fields(&ack, &expected);
        let commit = self.verify(run, Some(&ack));
        self.process.wait(true);
        worker_checkpoint::verify_committed_file(&self.state, &commit).unwrap();
        let report = jsonutil::load(&self.lane.join("report.json")).unwrap();
        assert_eq!(report.bool_field("final_clean_completion"), Ok(true));
        assert_eq!(report.get("input_failure"), Some(&Json::Null));
        for key in ["proposals", "receipts", "events_applied", "cut_steps"] {
            assert_eq!(
                report.int_field(key),
                Ok((run.processed - self.start) as i64),
                "{key}"
            );
        }
        for key in [
            "engine_errors",
            "state_checkpoint_failures",
            "quality_checkpoint_failures",
        ] {
            assert_eq!(report.int_field(key), Ok(0), "{key}");
        }
        eprintln!(
            "CASH_MANAGED_STOP pid={} start={} end={} accepted={} state={}",
            self.process.0.id(),
            self.start,
            run.processed,
            run.actors[0].state.accepted_cursor,
            state_pin(run).canonical_string()
        );
        commit
    }
}

// Check the legacy engine's own wire identity. It uses slot one and BOOK,
// while the batch oracle uses slot zero and depth. Do not rewrite the proposal.
fn decision(
    mut peer: Option<&mut Peer>,
    retained: Option<&Json>,
    run: &mut Run<'_>,
    row: &NormalizedMarketEvent,
    cut: &MarketCut,
    clock: &VirtualClock,
) -> Result<(DecisionReceipt, Json)> {
    let mut trigger = run.trigger(row, cut)?;
    trigger.channel = ChannelId::new("BOOK")?;
    let input = run.strategy_input(0, row, cut, &trigger)?;
    let account = input.account;
    let view = Json::object()
        .set("cash_free", money(Cash::from_raw(account.cash_free)))
        .set("base_free", money(Cash::from_raw(account.base_free)))
        .set("position", money(Cash::from_raw(account.position)))
        .set(
            "economic_revision",
            Json::int(account.economic_revision as i64),
        );
    let message = wire::market_cut_with_events(cut, Some(view), std::slice::from_ref(row))
        .set("source_product", Json::str("SPOT"))
        .set("worker_input_cursor", Json::int(run.processed as i64));
    let raw = match (&mut peer, retained) {
        (Some(live), None) => {
            send(&mut live.socket, &message);
            recv(&mut live.socket, wire::DECISION_PROPOSAL)
        }
        (None, Some(original)) => original.clone(),
        _ => return Err(mismatch("expected one managed proposal source")),
    };
    let proposal = wire::proposal_from(&raw)?;
    assert_eq!(wire::proposal_message(&proposal), raw);
    // In-process mirror for the exact state and action check, never for placement.
    let actor = &mut run.actors[0];
    let draft = actor.engine.on_event(&mut actor.state, &input, clock)?;
    let mut expected = run.proposal(0, &trigger, cut, draft.actions, draft.state_before)?;
    expected.decision_key.decision_slot = DecisionSlot(1);
    if expected.actions.iter().any(Action::is_placement) {
        expected
            .dependencies
            .push(wire::execution_price_ref(cut, Product::Spot));
    }
    assert_eq!(proposal, expected);
    let now = &row.logical_time;
    let receipt = run.admit(&proposal, now)?;
    assert_eq!(receipt.decision_key, proposal.decision_key.as_string());
    run.receipt(0, &receipt)?;
    Ok((receipt, raw))
}

fn step(
    peer: &mut Peer,
    run: &mut Run<'_>,
    row: &NormalizedMarketEvent,
    cut: &MarketCut,
    clock: &VirtualClock,
) -> Result<()> {
    let (receipt, raw) = decision(Some(peer), None, run, row, cut, clock)?;
    let now = &row.logical_time;
    let proposal = wire::proposal_from(&raw)?;
    match run.processed {
        1 => assert_eq!(
            receipt.disposition,
            Disposition::Rejected {
                code: "RISK_LIMIT".into()
            }
        ),
        2 => assert!(matches!(proposal.actions.as_slice(), [Action::NoOrder])),
        3 => assert_eq!(receipt.order_refs.len(), 1),
        _ => unreachable!(),
    }
    send(&mut peer.socket, &wire::receipt_message(&receipt));
    for order in &receipt.order_refs {
        assert_eq!(run.processed, 3);
        run.transport(order, now)?;
        let reports = run.venue.submit_ioc(
            &order.client_order_id,
            order.side,
            order.price,
            order.qty,
            now.clone(),
        )?;
        run.settle(order, &reports, now, None)?;
    }
    run.balanced()?;
    assert_eq!(
        run.actors[0].state.accepted_cursor,
        [0, 2, 4][run.processed - 1]
    );
    eprintln!(
        "CASH_MANAGED_STEP pid={} input={} proposal={} orders={} events={}",
        peer.process.0.id(),
        run.processed,
        Digest::of_json(&raw).hex(),
        receipt.order_refs.len(),
        run.journal.len()
    );
    Ok(())
}

fn compare(root: &Path, bin: &Path, request: &Json, restart: bool) -> Result<Json> {
    fs::create_dir(root).unwrap();
    let (catalog, binding) = crate::local_depth::inspect::catalog_binding(request)?;
    let pin = Digest::of_json(request);
    let contract = Contract::read(request, pin)?;
    assert_eq!(contract.mode, Mode::Paper);
    let terms = catalog.resolve(
        &binding.venue,
        binding.product,
        &InstrumentId::new("BTC-USD")?,
        10,
        12,
    )?;
    let mut run = Run::open(request, pin, Mode::Paper, terms, 3)?;
    let opening = run.core.clone();
    let timeline = run.core.timeline().clone();
    let clock = VirtualClock::new(timeline.clone(), 0);
    let mut feed = IncrementalDepth::new(binding.clone(), DepthRole::Simulation, timeline.clone());
    let mut previous = None;
    let mut peer = None;
    for raw in array(request, "rows")? {
        if peer.is_none() {
            if run.processed == 2 {
                assert!(Peer::open(root, bin, request, &run, previous.as_ref(), true).is_none());
            }
            peer = Peer::open(root, bin, request, &run, previous.as_ref(), false);
        }
        let now = LogicalTime::new(timeline.clone(), raw.int_field("available_at_ns")?);
        let row = feed.push(&catalog, raw, &now)?;
        let cut = run.apply_book(&row, &binding, &clock)?;
        step(peer.as_mut().unwrap(), &mut run, &row, &cut, &clock)?;
        assert_eq!(
            opening
                .clone()
                .replay_owned_batch(&run.journal)?
                .recovery_image()?,
            run.core.recovery_image()?
        );
        if restart || run.processed == 3 {
            previous = Some(peer.take().unwrap().stop(&run));
        }
    }
    assert_eq!(run.journal.len(), 9);
    assert_eq!(run.responses.len(), 1);
    assert_eq!(run.venue.trades.len(), 1);
    // Different proposal identities from local-cash-result/3. Retain only a
    // test comparison projection, never a CLI continuation or checkpoint.
    let report = run.report(run.responses.len())?;
    let mut comparison = Json::object().set("schema", Json::str("managed-cash-comparison/1"));
    for key in [
        "workers",
        "portfolio",
        "responses",
        "journal",
        "trades",
        "orders",
        "programs",
        "input_sha256",
        "terms_sha256",
        "schedule_sha256",
    ] {
        comparison = comparison.set(key, field(&report, key)?.clone());
    }
    jsonutil::save_durable(&root.join("comparison.json"), &comparison)?;
    Ok(comparison)
}

#[test]
#[ignore = "managed_cash.py only. Requires the pinned synthetic fixture and private Worker"]
fn managed_cash_paper() {
    let work = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../plans/2.5.0/work")
        .canonicalize()
        .unwrap();
    let base = work.join("r4-managed-cash");
    let name = std::env::var("MYRMEON_CASH_CASE").unwrap();
    assert!(
        name.starts_with("run-") && name.bytes().all(|v| v.is_ascii_alphanumeric() || v == b'-')
    );
    let root = base.join(name);
    assert_eq!(root.canonicalize().unwrap(), root);
    let bin = work
        .join("r4-late-manual")
        .join("controlled-01")
        .join("myrmeon-strategy-worker.exe");
    let request = jsonutil::load(&root.join("request.json")).unwrap();
    assert_eq!(Digest::of_json(&request).hex(), REQUEST);
    let continuous = compare(&root.join("continuous"), &bin, &request, false).unwrap();
    let restarted = compare(&root.join("restarted"), &bin, &request, true).unwrap();
    assert_eq!(continuous, restarted);
    eprintln!(
        "CASH_MANAGED_COMPARED workers=4 refused=1 fresh_orders=1 trades=1 events=9 digest={}",
        Digest::of_json(&continuous).hex()
    );
}
