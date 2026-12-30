// Acquire real final checkpoints using the ordinary Worker executable,
// its managed PAPER socket loop and a bounded loopback owner.
use super::*;
use crate::worker::paused::capture;
use crate::worker_checkpoint::verify_committed_file;
use std::time::{Duration, Instant};

include!("capture_peer.rs");

struct Managed(Child);

impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Restore<'a> {
    resume: &'a Json,
    reference: &'a Json,
    decision: &'a Json,
    epoch: i64,
}

pub(super) struct Captured {
    name: &'static str,
    lane: PathBuf,
    normal: PathBuf,
    profile: PathBuf,
    commit: Json,
    worker_digest: Digest,
    pid: u32,
    session: u64,
}

fn launch(
    root: &Path,
    name: &str,
    normal: &Path,
    lane: &Path,
    profile: &Path,
) -> (Managed, TcpStream, String, Json) {
    let bin = root
        .parent()
        .unwrap()
        .join("joined-native/debug")
        .join(format!(
            "myrmeon-strategy-worker{}",
            std::env::consts::EXE_SUFFIX
        ));
    assert!(bin.is_file());
    let path = normal.join("worker.json");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let local = |file: &str| Json::str(normal.join(file).to_str().unwrap());
    let raw = jsonutil::load(&lane.join("worker.json"))
        .unwrap()
        .set(
            "service_addr",
            Json::str(listener.local_addr().unwrap().to_string()),
        )
        .set("boot_file", local("boot.txt"))
        .set("log_path", local("decisions.jsonl"))
        .set("ready_file", local("ready.json"))
        .set("state_path", local("private-state.json"));
    jsonutil::save_durable(&path, &raw).unwrap();
    let boot = boot_namespace(&normal.join("boot.txt")).unwrap();
    let mut cmd = Command::new(&bin);
    cmd.current_dir(&normal)
        .arg("--config")
        .arg(&path)
        .stdin(Stdio::null())
        .env_clear()
        .env("MYRMEON_R1_TEST_ROOT", root)
        .env("MYRMEON_MANAGED_WORKER_TICKET", "rv5-capture")
        .env("MYRMEON_PAPER_CALLBACK_ROOT", profile)
        .env("TEMP", root)
        .env("TMP", root)
        .env("TMPDIR", root);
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
    let mut worker = Managed(cmd.spawn().unwrap());

    let deadline = Instant::now() + Duration::from_secs(10);
    let socket = loop {
        match listener.accept() {
            Ok((socket, addr)) => {
                assert!(addr.ip().is_loopback());
                break socket;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline && worker.0.try_wait().unwrap().is_none(),
                    "no {name} Worker connection"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    set_timeouts(&socket, 10000, 10000).unwrap();

    (worker, socket, boot, raw)
}

fn finish(
    mut worker: Managed,
    mut socket: TcpStream,
    state: &Path,
    ack: &Json,
    verified: &Json,
    epoch: i64,
) {
    write_frame(
        &mut socket,
        &verified
            .clone()
            .set("type", Json::str("WORKER_CHECKPOINT_VERIFIED"))
            .set("service_epoch", Json::int(epoch)),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(exit) = worker.0.try_wait().unwrap() {
            assert!(
                exit.success(),
                "Worker did not accept final verification: {exit}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "stuck Worker after final confirmation"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(verify_committed_file(state, ack).unwrap(), *verified);
}

pub(super) fn run(output: &Path, anchor: &Json) -> Vec<Captured> {
    let root = output.parent().unwrap();
    let mut captures = vec![];
    let scope = anchor.str_field("stream_id").unwrap();
    for (name, staged, profile, session) in [
        ("builtin", "cold", "empty", 71),
        ("python", "overlap", "profile", 72),
        ("rust_process", "overlap", "profile", 73),
    ] {
        let dir = root.join(format!("rv5-{name}"));
        let lane = dir.join(staged);
        let paused = lane.join("private-state.json");
        let pinned = std::fs::read(&paused).unwrap();
        let cut = capture::book(&lane, anchor).unwrap();
        let profile = dir.join(profile);
        assert!(profile.is_dir());
        let normal = dir.join("managed");
        std::fs::create_dir(&normal).unwrap();
        let state = normal.join("private-state.json");

        let (worker, mut socket, boot, raw) = launch(root, name, &normal, &lane, &profile);
        let pid = worker.0.id();
        let ack = capture_peer(
            &mut socket,
            &boot,
            &raw,
            anchor,
            &cut,
            scope,
            session,
            pid,
            None,
        );
        let verified = verify_committed_file(&state, &ack).unwrap();
        assert!(capture::import(&lane, anchor, &state, &ack, session + 1).is_err());
        let stale = anchor
            .clone()
            .set("history_generation", Json::str(Digest::ZERO.hex()));
        assert!(capture::import(&lane, &stale, &state, &ack, session).is_err());
        let wrong = ack
            .clone()
            .set("file_digest", Json::str(Digest::ZERO.hex()));
        assert!(capture::import(&lane, anchor, &state, &wrong, session).is_err());
        assert_eq!(std::fs::read(&paused).unwrap(), pinned);
        capture::import(&lane, anchor, &state, &ack, session).unwrap();
        assert_eq!(std::fs::read(&paused).unwrap(), pinned);

        finish(worker, socket, &state, &ack, &verified, 1);
        eprintln!("RV5_CAPTURE {name} pid={pid} session={session} input=1 accepted=17 clean=true rejected=3 state={} file={}",
            verified.str_field("state_digest").unwrap(), verified.str_field("file_digest").unwrap());

        let worker_digest = Digest::of_json(&jsonutil::load(&lane.join("worker.json")).unwrap());
        captures.push(Captured {
            name,
            lane,
            normal,
            profile,
            commit: ack,
            worker_digest,
            pid,
            session,
        });
    }
    captures
}

pub(super) fn verify_binding(captures: &[Captured], contract: &Json) {
    let name = binding_name();
    assert_eq!(captures.len(), 3);
    let mut matches = Vec::new();
    for old in captures {
        let worker = jsonutil::load(&old.lane.join("worker.json")).unwrap();
        assert_eq!(Digest::of_json(&worker), old.worker_digest);
        let (manifest, program, definition) = artifact(&worker);
        if contract.str_field("manifest_digest").unwrap() == manifest.hex()
            && contract.str_field("program_digest").unwrap() == program.hex()
            && contract.str_field("config_digest").unwrap() == Digest::of_json(&definition).hex()
            && contract.get("definition") == Some(&definition)
        {
            matches.push(old.name);
        }
    }
    assert_eq!(matches, [name.as_str()]);
    eprintln!("RV5_CONTRACT {name} matched=1 excluded=2");
}

pub(super) fn resume(
    captures: &[Captured],
    output: &Path,
    anchor: &Json,
    reference: &Json,
    account: &Json,
    epoch: i64,
) {
    let root = output.parent().unwrap();
    let scope = anchor.str_field("stream_id").unwrap();
    for old in captures {
        let state = old.normal.join("private-state.json");
        verify_committed_file(&state, &old.commit).unwrap();
        let envelope = jsonutil::load(&state).unwrap();
        let resume = envelope.get("resume").unwrap();
        assert_eq!(
            envelope.get("checkpoint_digest"),
            old.commit.get("payload_seal")
        );
        assert_eq!(
            old.worker_digest,
            Digest::of_json(&jsonutil::load(&old.lane.join("worker.json")).unwrap())
        );
        let (cut, decision) = capture::fresh(&old.lane, account, reference).unwrap();
        let restore = Restore {
            resume,
            reference,
            decision: &decision,
            epoch,
        };
        let (worker, mut socket, boot, raw) =
            launch(root, old.name, &old.normal, &old.lane, &old.profile);
        let session = old.session + 10;
        let pid = worker.0.id();
        assert_ne!(old.pid, pid);
        let ack = capture_peer(
            &mut socket,
            &boot,
            &raw,
            anchor,
            &cut,
            scope,
            session,
            pid,
            Some(&restore),
        );
        assert!(
            ack.int_field("checkpoint_generation").unwrap()
                > old.commit.int_field("checkpoint_generation").unwrap()
        );
        let verified = verify_committed_file(&state, &ack).unwrap();
        assert_eq!(verified.get("state_digest"), decision.get("engine_digest"));
        let saved = jsonutil::load(&state).unwrap();
        let final_resume = saved.get("resume").unwrap();
        assert_eq!(final_resume.get("pending_decisions"), Some(&Json::object()));
        assert_eq!(
            final_resume.get("last_decision_key"),
            resume.get("last_decision_key")
        );
        assert_eq!(
            final_resume.get("receipt_digest"),
            resume.get("receipt_digest")
        );
        assert_eq!(
            final_resume.get("pending_digest"),
            resume.get("pending_digest")
        );
        assert_eq!(
            saved.get("state_bytes"),
            jsonutil::load(&old.lane.join("private-state.json"))
                .unwrap()
                .get("state_bytes")
        );
        finish(worker, socket, &state, &ack, &verified, epoch);
        eprintln!("RV5_RESTORE {} pid={pid} session={session} epoch={epoch} input=2 accepted=17 caught_up=true proposal=matched disposition=REJECTED state={}",old.name, verified.str_field("state_digest").unwrap());
    }
}
