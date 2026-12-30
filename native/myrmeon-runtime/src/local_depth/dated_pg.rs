//! Private rolling Journal fixture. Each cold client reconstructs from PG.
//! A surviving parent compares proposed rows before forwarding a commit.
//! It deliberately never returns the Journal ACK to that economic client.
use crate::{
    journal::{self, prefix::replay::Pin},
    jsonutil, protocol,
    recovery::{load_durable_epochs, DurableEpoch, RecoveryConfig, AFTER_WATERMARK},
};
use myrmeon_core::{
    delivery::journal::{inspect, simulate_next, simulate_suffix, Witness},
    event::DomainEvent,
    Digest, Json,
};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
    pg::PgConnection,
};
use std::{
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

mod epochs;
mod worker;

const TOKEN: &str = "dated-test-private-journal";
const CHILD: &str = "MYRMEON_DATED_JOURNAL";
const CHILD_TEST: &str = "dated_private_journal_child";
const LANE: &str = "dated-pg";
const STREAM: &str = "domain:dated";

include!("../service/rv5_paused_fills/guarded_journal.rs");
include!("../service/rv5_paused_fills/journal_wire.rs");

fn config(lane: &Path, pg: Json) -> Json {
    journal_config(lane, pg).set("rolling_prefix", Json::Bool(true))
}

#[test]
#[ignore = "only the guarded delivery parent starts the listener"]
fn dated_private_journal_child() {
    let (lane, pg) = disposable_lane();
    assert_eq!(std::env::var(CHILD).unwrap(), "1");
    run_journal_child(&lane.join("journal.json"), &config(&lane, pg));
}

fn pin(name: &str) -> Digest {
    Digest::parse_hex(&std::env::var(name).unwrap()).unwrap()
}
fn number(name: &str) -> usize {
    std::env::var(name).unwrap().parse().unwrap()
}
fn packet(events: &[DomainEvent]) -> Json {
    Json::array(events.iter().map(DomainEvent::to_json).collect())
}
fn decode(raw: &Json) -> Vec<DomainEvent> {
    raw.as_array()
        .unwrap()
        .iter()
        .map(|r| DomainEvent::from_json(r).unwrap())
        .collect()
}
fn wait_for_interruption() -> ! {
    use std::io::Read;
    let _ = std::io::stdin().read(&mut [0]);
    panic!("owner was not interrupted")
}
fn interrupt(mut process: Journal, stage: &str, through: usize) {
    let pid = process.0.id();
    assert!(process.0.try_wait().unwrap().is_none());
    process.0.kill().unwrap();
    assert!(!process.0.wait().unwrap().success());
    eprintln!("DATED_CUT stage={stage} through={through} pid={pid}");
}

struct Case {
    lane: PathBuf,
    cfg: RecoveryConfig,
    test: &'static str,
    request: Json,
    input: Digest,
}

impl Case {
    fn load(&self) -> Vec<DomainEvent> {
        let mut db = PgConnection::connect(&self.cfg.pg).unwrap();
        let mut epochs = load_durable_epochs(&mut db, STREAM, None, 128).unwrap();
        if epochs.is_empty() {
            return vec![];
        }
        assert_eq!(epochs.len(), 1);
        let epoch = epochs.pop().unwrap();
        assert_eq!(epoch.epoch, 1);
        assert_eq!(epoch.durable_prefix, epoch.events.len() as u64);
        assert_eq!(epoch.durable_digest, epoch.events.last().unwrap().event_id);
        epoch.events
    }

    fn witness(&self, prior: &[DomainEvent]) -> Witness {
        Witness {
            input: self.input,
            through: prior.len(),
            archive: Digest::of_json(&packet(prior)),
        }
    }

    fn streaming(&self) -> bool {
        self.test.starts_with("dated_stream_pg_")
            || self.test.starts_with("entry_exit_pg_")
            || self.test.starts_with("worker_roundtrip_pg_")
    }

    fn frame(&self, n: usize, request: bool) -> Json {
        let root = self.lane.parent().unwrap();
        let path = root.join(format!("event-{n}.json"));
        if request {
            assert!(!path.exists());
            eprintln!("DATED_NEXT through={n}");
            let deadline = Instant::now() + Duration::from_secs(20);
            while !path.exists() {
                assert!(Instant::now() < deadline, "missing next program input");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(!root.join(format!("event-{}.json", n + 1)).exists());
        jsonutil::load(&path).unwrap()
    }

    fn client(&self, role: &str) {
        let through = number("MYRMEON_DATED_THROUGH");
        let end = number("MYRMEON_DATED_TO");
        let witness = Witness {
            input: self.input,
            through,
            archive: pin("MYRMEON_DATED_PRIOR"),
        };
        let file = self.lane.join(format!("{role}-{end}"));
        if role == "watermark" {
            let signal = file.clone();
            AFTER_WATERMARK.set(Some(Box::new(move |_, _| {
                jsonutil::save_durable(&signal, &Json::Bool(true)).unwrap();
                wait_for_interruption()
            })));
        }
        let rows = packet(&self.load());
        let result = match role {
            "first" | "repeat" => {
                assert_eq!(through, end);
                inspect(&self.request, &rows, witness).unwrap()
            }
            "simulate" if self.test.starts_with("worker_roundtrip_pg_") => {
                assert_eq!(end, through + 1);
                let event = self.worker_step(&rows, witness, &self.frame(end, false));
                packet(&[event])
            }
            "simulate" if self.streaming() => {
                assert_eq!(end, through + 1);
                packet(&[
                    simulate_next(&self.request, &rows, witness, &self.frame(end, false)).unwrap(),
                ])
            }
            "simulate" => packet(&simulate_suffix(&self.request, &rows, witness, end).unwrap()),
            "import" => {
                // Exact verified rows from the external custodian only. The
                // independent full archive must verify before even a partial import.
                let original =
                    jsonutil::load(&self.lane.parent().unwrap().join("archive.json")).unwrap();
                let old = Witness {
                    input: self.input,
                    through: number("MYRMEON_DATED_START"),
                    archive: pin("MYRMEON_DATED_ARCHIVE"),
                };
                inspect(&self.request, &original, old).unwrap();
                let prefix = original.as_array().unwrap();
                assert!(through < end && end <= old.through);
                assert_eq!(rows.as_array().unwrap(), &prefix[..through]);
                assert_eq!(Digest::of_json(&rows), witness.archive);
                Json::array(prefix[through..end].to_vec())
            }
            _ => panic!("unexpected client phase"),
        };
        jsonutil::save_durable(&file, &result).unwrap();
        if matches!(role, "import" | "simulate") {
            wait_for_interruption()
        }
    }

    fn start(&self, role: &str, prior: &[DomainEvent], end: usize) -> (Journal, Json) {
        let file = self.lane.join(format!("{role}-{end}"));
        assert!(!file.exists());
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--nocapture", "--test-threads=1", self.test])
            .env("MYRMEON_DATED_ROLE", role)
            .env("MYRMEON_DATED_THROUGH", prior.len().to_string())
            .env("MYRMEON_DATED_TO", end.to_string())
            .env("MYRMEON_DATED_PRIOR", self.witness(prior).archive.hex())
            .stdin(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut process = Journal(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if let Ok(doc) = jsonutil::load(&file) {
                return (process, doc);
            }
            if let Some(result) = process.0.try_wait().unwrap() {
                assert!(result.success(), "failed {role} child");
                return (process, jsonutil::load(&file).unwrap());
            }
            assert!(Instant::now() < deadline, "timed out waiting for {role}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn publish(
        &self,
        socket: &mut TcpStream,
        role: &str,
        prior: &mut Vec<DomainEvent>,
        expected: &[DomainEvent],
    ) {
        let before = prior.len();
        let end = expected.len();
        assert_eq!(&expected[..before], prior.as_slice());
        let (client, raw) = self.start(role, prior, end);
        assert_eq!(raw, packet(&expected[before..]));
        let current = Pin::from_journal(STREAM, &head(socket, STREAM)).unwrap();
        assert_eq!(current.anchor.position.sequence, before as u64);
        if let Some(last) = prior.last() {
            assert_eq!(current.anchor.position.event_id, last.event_id);
        }
        let proposed = decode(&raw);
        assert!(protocol::journal_append_from(&protocol::journal_append(
            "domain:cash",
            1,
            &proposed
        ))
        .is_err());
        assert!(
            protocol::journal_append_from(&protocol::journal_append(STREAM, 2, &proposed)).is_err()
        );
        prior.extend(proposed);
        let epoch = DurableEpoch {
            epoch: 1,
            durable_prefix: end as u64,
            durable_digest: prior.last().unwrap().event_id,
            events: prior.clone(),
        };
        commit(socket, STREAM, &epoch, before as u64);
        interrupt(client, role, end);
        assert_eq!(self.load(), *prior);
    }

    fn parent(&self, cuts: &[usize], start: usize, end: usize, original: &Json) {
        assert_eq!(cuts.last(), Some(&end));
        let custody = Witness {
            input: self.input,
            through: start,
            archive: pin("MYRMEON_DATED_ARCHIVE"),
        };
        assert!(self.load().is_empty());
        assert_eq!(Digest::of_json(original), custody.archive);
        let mut prior = Vec::new();
        let mut expected = decode(original);
        assert_eq!(expected.len(), start);
        if start != 0 {
            let missing = packet(&expected[..start - 1]);
            assert!(inspect(&self.request, &missing, custody).is_err());
            assert!(simulate_suffix(&self.request, &missing, custody, end).is_err());
            assert!(inspect(
                &self.request,
                original,
                Witness {
                    archive: Digest::ZERO,
                    ..custody
                }
            )
            .is_err());
            inspect(&self.request, original, custody).unwrap();
        }
        if self.streaming() {
            if start != 0 {
                let mut forged = original.as_array().unwrap().clone();
                let payload = forged[0]
                    .get("payload")
                    .unwrap()
                    .clone()
                    .set("visible_input", Json::str(Digest::ZERO.hex()));
                forged[0] = forged[0].clone().set("payload", payload);
                let replaced = Json::array(forged);
                let resigned = Witness {
                    archive: Digest::of_json(&replaced),
                    ..custody
                };
                assert!(inspect(&self.request, &replaced, resigned).is_err());
            }
        } else {
            expected.extend(simulate_suffix(&self.request, original, custody, end).unwrap());
        }
        let (journal, mut socket) = connect(&self.lane);
        let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
            .set("stream_id", Json::str(STREAM))
            .set("last_epoch", Json::int(0))
            .set("durable_prefix", Json::int(0))
            .set("durable_digest", Json::str(Digest::ZERO.hex()));
        write_frame(&mut socket, &genesis).unwrap();
        let empty = Pin::from_journal(STREAM, &read_frame(&mut socket).unwrap()).unwrap();
        assert_eq!(empty.admitted_sequence(), 0);
        if start != 0 {
            self.publish(&mut socket, "import", &mut prior, &expected[..start - 1]);
            assert!(inspect(&self.request, &packet(&self.load()), custody).is_err());
            self.publish(&mut socket, "import", &mut prior, &expected[..start]);
            assert_eq!(packet(&self.load()), *original);
        }
        for &through in cuts {
            if prior.len() < through {
                if self.streaming() {
                    assert_eq!(prior.len() + 1, through);
                    assert_eq!(prior, expected);
                    let frame = self.frame(through, true);
                    let step =
                        simulate_next(&self.request, &packet(&prior), self.witness(&prior), &frame)
                            .unwrap();
                    expected.push(step);
                }
                self.publish(&mut socket, "simulate", &mut prior, &expected[..through]);
            }
            let (reader, signal) = self.start("watermark", &prior, through);
            assert_eq!(signal, Json::Bool(true));
            interrupt(reader, "watermark", through);
            let observed = inspect(&self.request, &packet(&prior), self.witness(&prior)).unwrap();
            for role in ["first", "repeat"] {
                let (mut client, report) = self.start(role, &prior, through);
                assert!(client.0.wait().unwrap().success());
                assert_eq!(report, observed);
                assert_eq!(self.load(), prior);
                eprintln!(
                    "DATED_READ through={through} report={}",
                    Digest::of_json(&report).hex()
                );
            }
        }
        drop(socket);
        drop(journal);
        assert_eq!(self.load(), expected);
        let report = inspect(&self.request, &packet(&expected), self.witness(&expected)).unwrap();
        eprintln!(
            "LIVE_PG DATED start={start} end={end} report={} archive={}",
            Digest::of_json(&report).hex(),
            self.witness(&expected).archive.hex()
        );
    }
}

fn setup(test: &'static str, mode: &str) -> (Case, Json) {
    let (lane, pg) = disposable_lane();
    let doc = config(&lane, pg);
    let cfg = RecoveryConfig::from_json(
        &doc.clone()
            .set("stream_id", Json::str(STREAM))
            .set("timeline", Json::str("local-covered")),
    )
    .unwrap();
    let request = jsonutil::load(&lane.parent().unwrap().join("experiment.json")).unwrap();
    let input = pin("MYRMEON_DATED_INPUT");
    assert_eq!(Digest::of_json(&request), input);
    let experiment = request.get("template").unwrap_or(&request);
    assert_eq!(
        experiment
            .get("account")
            .unwrap()
            .str_field("mode")
            .unwrap(),
        mode
    );
    let case = Case {
        lane,
        cfg,
        test,
        request,
        input,
    };
    (case, doc)
}

fn run(test: &'static str, mode: &str) {
    let (case, doc) = setup(test, mode);
    if let Ok(role) = std::env::var("MYRMEON_DATED_ROLE") {
        return case.client(&role);
    }
    let start = number("MYRMEON_DATED_START");
    let end = number("MYRMEON_DATED_END");
    let program = test.starts_with("program_pg_");
    assert_eq!(
        case.request.str_field("schema").unwrap(),
        if case.streaming() {
            "local-covered-stream/1"
        } else if program {
            "local-covered-program/1"
        } else {
            "local-covered-session/1"
        }
    );
    let cuts: &[usize] = if case.streaming() {
        let template = case.request.get("template").unwrap();
        let expected =
            if test.starts_with("entry_exit_pg_") || test.starts_with("worker_roundtrip_pg_") {
                "local-covered-program/2"
            } else {
                "local-covered-program/1"
            };
        assert_eq!(template.str_field("schema").unwrap(), expected);
        match (start, end) {
            (0, 5) => &[1, 2, 3, 4, 5],
            (5, 11) => &[5, 6, 7, 8, 9, 10, 11],
            (11, 14) => &[11, 12, 13, 14],
            _ => panic!("unexpected program stream boundary"),
        }
    } else {
        match (program, start, end) {
            (true, 0, 2) => &[1, 2],
            (true, 2, 3) => &[2, 3],
            (true, 3, 4) => &[3, 4],
            (false, 0, 13) => &[4, 6, 10, 12, 13],
            (false, 13, 18) => &[13, 14, 18],
            (false, 18, 21) => &[18, 19, 21],
            _ => panic!("unexpected loss boundary"),
        }
    };
    let original = jsonutil::load(&case.lane.parent().unwrap().join("archive.json")).unwrap();
    std::fs::create_dir(&case.lane).unwrap();
    jsonutil::save_durable(&case.lane.join("journal.json"), &doc).unwrap();
    case.parent(cuts, start, end, &original);
}

#[test]
#[ignore = "guarded disposable PG only"]
fn dated_pg_paper() {
    run("dated_pg_paper", "PAPER")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn dated_pg_backtest() {
    run("dated_pg_backtest", "BACKTEST")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn program_pg_paper() {
    run("program_pg_paper", "PAPER")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn program_pg_backtest() {
    run("program_pg_backtest", "BACKTEST")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn dated_stream_pg_paper() {
    run("dated_stream_pg_paper", "PAPER")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn dated_stream_pg_backtest() {
    run("dated_stream_pg_backtest", "BACKTEST")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn entry_exit_pg_paper() {
    run("entry_exit_pg_paper", "PAPER")
}

#[test]
#[ignore = "guarded disposable PG only"]
fn entry_exit_pg_backtest() {
    run("entry_exit_pg_backtest", "BACKTEST")
}

#[test]
#[ignore = "guarded disposable PG and pinned sibling worker only"]
fn worker_roundtrip_pg_paper() {
    run("worker_roundtrip_pg_paper", "PAPER")
}

#[test]
#[ignore = "guarded disposable PG and pinned sibling worker only"]
fn worker_roundtrip_pg_backtest() {
    run("worker_roundtrip_pg_backtest", "BACKTEST")
}
