//! An independent test parent owns the one simulated book. The strategy
//! process cannot receive the second response until the parent publishes it.
//! Recovery processes have only Journal reads and the retained venue reports.
use super::*;
use crate::local_depth::placement::{classify, commitment, Origin};
use crate::{
    journal::{self, prefix::replay::Pin},
    jsonutil, protocol,
    recovery::{load_durable_epochs, replay_durable_epochs, DurableEpoch, RecoveryConfig},
};
use myrmeon_core::event::{ApprovedOrderRef, VenueReport};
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

mod archive;
mod fresh;
mod frontier;

const TOKEN: &str = "local-depth-journal-test";
const CHILD: &str = "MYRMEON_LOCAL_DEPTH_JOURNAL";
const CHILD_TEST: &str = "local_pg_journal_child";
const LANE: &str = "local-depth";
const STREAM: &str = "domain:pool";
const OWNER: &str = "MYRMEON_LOCAL_DEPTH_OWNER";
const PLACEMENT: &str = "MYRMEON_LOCAL_DEPTH_PLACEMENT";

include!("../service/rv5_paused_fills/guarded_journal.rs");
include!("../service/rv5_paused_fills/journal_wire.rs");

fn publish(lane: &Path, name: &str, data: Json) {
    let path = lane.join(name);
    assert!(!path.exists());
    jsonutil::save_durable(&path, &data).unwrap();
}

fn wait_for(lane: &Path, name: &str, mut running: impl FnMut() -> bool) -> Json {
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        if let Ok(value) = jsonutil::load(&lane.join(name)) {
            return value;
        }
        assert!(
            running() && Instant::now() < deadline,
            "no {name} at guarded process boundary"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn reports(value: &Json) -> Vec<VenueReport> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let report = VenueReport::from_json(row).unwrap();
            assert_eq!(report.to_json(), *row);
            report
        })
        .collect()
}

fn encoded(events: &[DomainEvent]) -> Json {
    Json::array(events.iter().map(DomainEvent::to_json).collect())
}

pub(super) fn submit(
    lane: &Path,
    name: &str,
    events: &[DomainEvent],
    core: &EconomicCore,
    order: &ApprovedOrderRef,
    program: Digest,
) -> Vec<VenueReport> {
    assert!(matches!(name, "a" | "b"));
    publish(
        lane,
        &format!("request-{name}"),
        Json::object()
            .set("order", order.to_json())
            .set("program", Json::str(program.hex()))
            .set("events", encoded(events))
            .set("checkpoint", core.compact_recovery_image().unwrap()),
    );
    reports(&wait_for(lane, &format!("reply-{name}"), || true))
}

#[test]
#[ignore = "only the guarded test parent starts this Journal"]
fn local_pg_journal_child() {
    let (lane, pg) = disposable_lane();
    assert_eq!(std::env::var(CHILD).unwrap(), "1");
    run_journal_child(
        &lane.join("journal.json"),
        &journal_config(&lane, pg).set("rolling_prefix", Json::Bool(true)),
    );
}

fn read_back(cfg: &RecoveryConfig) -> Vec<DurableEpoch> {
    let mut pg = PgConnection::connect(&cfg.pg).unwrap();
    load_durable_epochs(&mut pg, STREAM, None, 64).unwrap()
}

fn restored(cfg: &RecoveryConfig, opening: &Json, checkpoint: &Json) -> EconomicCore {
    let epochs = read_back(cfg);
    let mut full = EconomicCore::from_state_json(opening).unwrap();
    let mut tail = EconomicCore::from_recovery_image(checkpoint.clone()).unwrap();
    replay_durable_epochs(&epochs, &mut full).unwrap();
    replay_durable_epochs(&epochs, &mut tail).unwrap();
    assert_eq!(
        full.recovery_image().unwrap(),
        tail.recovery_image().unwrap()
    );
    tail
}

fn child_owner(lane: &Path, cfg: &RecoveryConfig, mode: Mode, stage: &str) {
    if stage == "submit" {
        drive(mode, false, Some(lane));
        panic!("second response reached the interrupted writer");
    }
    let request = jsonutil::load(&lane.join("request-b")).unwrap();
    let opening = jsonutil::load(&lane.join("opening")).unwrap();
    let mut core = restored(cfg, &opening, request.get("checkpoint").unwrap());
    assert_eq!(core.config().descriptor.mode, mode);
    if matches!(stage, "next-c" | "next-b") {
        return fresh::child(lane, stage, core);
    }
    let order = ApprovedOrderRef::from_json(request.get("order").unwrap()).unwrap();
    let admission =
        EconomicCore::from_recovery_image(request.get("checkpoint").unwrap().clone()).unwrap();
    let (listings, _) = tape();
    let terms = listings
        .resolve(
            &order.venue,
            order.product,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap();
    let pin = std::env::var(PLACEMENT)
        .ok()
        .map(|s| Digest::parse_hex(&s).unwrap());
    let history = reports(&jsonutil::load(&lane.join("unclaimed")).unwrap());
    if stage == "observe" {
        assert!(pin.is_none() && !lane.join("venue-b").exists());
        for key in [archive::ARCHIVE, archive::CAPTURE, PLACEMENT] {
            assert!(std::env::var_os(key).is_none());
        }
        for file in ["independent-history", "custody-received"] {
            assert!(!lane.parent().unwrap().join(file).exists());
        }
        assert!(!lane.join("capture").exists() && !lane.join("reply-b").exists());
        assert_eq!(
            classify(pin, &admission, terms, &order, &[], &history),
            Origin::External
        );
        let open = core.order(&order.logical_order_id).unwrap();
        assert!(core.order_obligation_open(open) && open.venue_order_id.is_none());
        let book = core.ledger().strategy(&order.strategy_instance).unwrap();
        let held = book.assets.balance(&core.config().quote).reserved;
        assert_eq!(held, cash("80.08"));
        assert_eq!(book.assets.balance(&core.config().base).free, Cash::ZERO);
        assert_eq!(book.fees_paid, Cash::ZERO);
        assert_eq!(
            core.recovery_image().unwrap(),
            admission.recovery_image().unwrap()
        );
        assert!(core.drain_events().is_empty());
        eprintln!(
            "T4 {mode} EXTERNAL end={} held={} postings=0",
            core.seq(),
            held.to_canonical()
        );
        return;
    }
    let rows = reports(&jsonutil::load(&lane.join("venue-b")).unwrap());
    assert_eq!(
        classify(pin, &admission, terms, &order, &rows, &history),
        Origin::Matched
    );
    let logical = LogicalTime::new(core.timeline().clone(), 12);
    let mono = MonoTime::new("local", 12);
    let before = core.seq();
    let epoch = match stage {
        "partial" => 2,
        "close" => 3,
        _ => panic!("unrecognized controlled reader"),
    };
    core.set_stream_epoch(epoch);
    if stage == "partial" {
        core.apply_report(&rows[0], &logical, &mono).unwrap();
        core.apply_report(&rows[1], &logical, &mono).unwrap();
    } else {
        core.apply_report(&rows[1], &logical, &mono).unwrap();
        assert_eq!(core.seq(), before, "repeated partial posted twice");
        core.apply_report(&rows[2], &logical, &mono).unwrap();
    }
    let events = core.drain_events();
    assert_eq!(events[0].sequence, before + 1);
    publish(
        lane,
        stage,
        Json::object()
            .set("events", encoded(&events))
            .set("image", core.recovery_image().unwrap()),
    );
    let accepted = wait_for(lane, &format!("ack-{stage}"), || true);
    assert_eq!(
        accepted.as_str(),
        Some(core.last_event_id().unwrap().hex().as_str())
    );
}

// Use the same kill-on-drop process guard as the disposable Journal.
fn owner(stage: &str, mode: Mode, pin: Option<Digest>) -> Journal {
    let test = match mode {
        Mode::Paper => "local_pg_paper_loss",
        Mode::Backtest => "local_pg_backtest_loss",
        _ => unreachable!(),
    };
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_remove(PLACEMENT)
        .env_remove(archive::ARCHIVE)
        .env_remove(archive::CAPTURE);
    cmd.env_remove(fresh::STEP_PIN);
    if let Some(pin) = pin {
        cmd.env(
            if matches!(stage, "next-c" | "next-b") {
                fresh::STEP_PIN
            } else {
                PLACEMENT
            },
            pin.hex(),
        );
    }
    cmd.args(["--ignored", "--nocapture", "--test-threads=1", test])
        .env(OWNER, stage)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Journal(cmd.spawn().unwrap())
}

fn kill_owner(mut owner: Journal) {
    assert!(owner.0.try_wait().unwrap().is_none());
    owner.0.kill().unwrap();
    assert!(!owner.0.wait().unwrap().success());
}

fn append(socket: &mut TcpStream, epoch: u64, prior: u64, doc: &Json) -> u64 {
    let events = doc
        .get("events")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| DomainEvent::from_json(row).unwrap())
        .collect::<Vec<_>>();
    let last = events.last().unwrap();
    let end = last.sequence;
    let batch = DurableEpoch {
        epoch,
        durable_prefix: end,
        durable_digest: last.event_id,
        events,
    };
    commit(socket, STREAM, &batch, prior);
    end
}

fn run(mode: Mode) {
    let (lane, pg) = disposable_lane();
    let config = journal_config(&lane, pg).set("rolling_prefix", Json::Bool(true));
    let cfg = RecoveryConfig::from_json(
        &config
            .clone()
            .set("stream_id", Json::str(STREAM))
            .set("timeline", Json::str("local")),
    )
    .unwrap();
    if let Ok(stage) = std::env::var(OWNER) {
        return child_owner(&lane, &cfg, mode, &stage);
    }
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&lane.join("journal.json"), &config).unwrap();
    let (listings, rows) = tape();
    let mut source = source(&listings, &rows, DepthRole::Simulation);
    let binding = source.simulation_binding().unwrap().clone();
    let terms = listings
        .resolve(
            &binding.venue,
            binding.product,
            &InstrumentId::new("BTC-USD").unwrap(),
            10,
            12,
        )
        .unwrap();
    let initial = open(mode, terms);
    let opening = initial.to_state_json();
    publish(&lane, "opening", opening.clone());
    let (base, quote) = terms.assets();
    let mut venue = SimVenueState::new(
        binding.venue.clone(),
        initial.config().descriptor.account.clone(),
        binding.instrument.clone(),
        base.clone(),
        quote.clone(),
        cash("10"),
        cash("1000"),
        FeeSchedule {
            taker_bps: terms.fee_bps(),
        },
    );
    let row = MarketDataAdapter::snapshot(&mut source, &binding).unwrap();
    let cut = market(&row, terms, &binding, &row.logical_time).unwrap();
    venue.apply_market(cut.bids, cut.asks, None).unwrap();
    let archive_file = lane.parent().unwrap().join("independent-history");
    let replacement = std::env::var(archive::ARCHIVE)
        .ok()
        .map(|s| Digest::parse_hex(&s).unwrap());
    assert_eq!(archive_file.exists(), replacement.is_some());
    let archive_data = replacement.map(|_| {
        let doc = jsonutil::load(&archive_file).unwrap();
        std::fs::remove_file(&archive_file).unwrap();
        doc
    });
    let (journal, mut socket) = connect_with_opening(&lane, Some((&initial, false)));
    // Establish a fresh chain on the empty fixture before the first append.
    let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(STREAM))
        .set("last_epoch", Json::int(0))
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()));
    write_frame(&mut socket, &genesis).unwrap();
    let pin = Pin::from_journal(STREAM, &read_frame(&mut socket).unwrap()).unwrap();
    assert_eq!(pin.admitted_sequence(), 0);
    let mut simulator_calls = 0;
    let capture = std::env::var(archive::CAPTURE).as_deref() == Ok("1");
    assert!(!capture || replacement.is_none());
    let mut end;
    let retained_response;
    if let Some(pin) = replacement {
        let (restored, pin, response) = archive::replace(
            &lane,
            &cfg,
            &initial,
            terms,
            venue,
            &mut socket,
            pin,
            archive_data.unwrap(),
        );
        venue = restored;
        retained_response = Some((pin, response));
        end = 12;
    } else {
        let mut writer = owner("submit", mode, None);
        let mut placements = Vec::new();
        let mut retained = None;
        end = 0;
        for name in ["a", "b"] {
            let req = wait_for(&lane, &format!("request-{name}"), || {
                writer.0.try_wait().unwrap().is_none()
            });
            end = append(&mut socket, 1, end, &req);
            let core = restored(&cfg, &opening, req.get("checkpoint").unwrap());
            assert_eq!(req.str_field("program").unwrap(), program().digest().hex());
            let approved = ApprovedOrderRef::from_json(req.get("order").unwrap()).unwrap();
            let installed = core.order(&approved.logical_order_id).unwrap();
            assert_eq!(installed.client_order_id, approved.client_order_id);
            assert_eq!(installed.strategy.as_str(), name);
            assert_eq!(installed.side, Side::Buy);
            assert_eq!(installed.price, approved.price);
            assert_eq!(installed.qty, Cash::from(approved.qty));
            assert_eq!(installed.instrument, binding.instrument);
            assert_eq!(installed.venue, binding.venue);
            terms
                .check_order(mode, approved.price, approved.qty)
                .unwrap();
            simulator_calls += 1;
            let out = venue
                .submit_ioc(
                    &installed.client_order_id,
                    installed.side,
                    installed.price,
                    approved.qty,
                    row.logical_time.clone(),
                )
                .unwrap();
            let response = Json::array(out.iter().map(VenueReport::to_json).collect());
            if capture {
                placements.push(archive::placement(&core, terms, &approved, &out));
            }
            if name == "a" {
                publish(&lane, "reply-a", response);
            } else {
                assert_eq!(out.len(), 3);
                assert_eq!(out[1].kind, VenueReportKind::PartiallyFilled);
                assert_eq!(out[1].qty.to_canonical(), "0.2");
                assert_eq!(out[2].kind, VenueReportKind::Canceled);
                assert!(!lane.join("reply-b").exists());
                // Only the parent holds this commitment. Independent readers
                // without it see the partial and cancellation but no receipt.
                let pin = commitment(&core, terms, &approved, &out).unwrap();
                if capture {
                    archive::retain(&lane, &cfg, mode, &opening, terms, placements, &mut writer);
                }
                kill_owner(writer);
                assert_eq!(
                    classify(None, &core, terms, &approved, &out, &out[1..]),
                    Origin::External
                );
                assert_eq!(
                    classify(Some(pin), &core, terms, &approved, &out[1..], &out[1..]),
                    Origin::External
                );
                assert_eq!(
                    classify(Some(pin), &initial, terms, &approved, &out, &out[1..]),
                    Origin::Disputed
                );
                assert_eq!(
                    classify(Some(pin), &core, terms, &approved, &out[..2], &out[1..]),
                    Origin::Disputed
                );
                let mut changed = out.clone();
                changed[1].fee = Cash::ZERO;
                assert_eq!(
                    classify(Some(pin), &core, terms, &approved, &out, &changed[1..]),
                    Origin::Disputed
                );
                assert_eq!(
                    classify(Some(pin), &core, terms, &approved, &changed, &changed[1..]),
                    Origin::Disputed
                );
                let mut changed = out.clone();
                for report in &mut changed {
                    report.venue_order_id = "other".into();
                }
                assert_eq!(
                    classify(Some(pin), &core, terms, &approved, &changed, &changed[1..]),
                    Origin::Disputed
                );
                let mut impostor = approved.clone();
                impostor.strategy_instance = StrategyId::new("a").unwrap();
                assert_eq!(
                    classify(Some(pin), &core, terms, &impostor, &out, &out[1..]),
                    Origin::Disputed
                );
                publish(
                    &lane,
                    "unclaimed",
                    Json::array(out[1..].iter().map(VenueReport::to_json).collect()),
                );
                retained = Some((pin, response));
                break;
            }
        }
        retained_response = retained;
    }
    drop(socket);
    drop(journal);
    let request = jsonutil::load(&lane.join("request-b")).unwrap();
    let checkpoint = request.get("checkpoint").unwrap();
    eprintln!(
        "T4 {mode} {} end={end} venue_orders={} venue_trades={}",
        if replacement.is_some() {
            "independent reconstruction"
        } else {
            "original killed before reply"
        },
        venue.seen_client_orders.len(),
        venue.trades.len()
    );
    let mut retained = read_back(&cfg);
    for _ in 0..2 {
        let mut observer = owner("observe", mode, None);
        assert!(observer.0.wait().unwrap().success());
        assert_eq!(read_back(&cfg), retained);
        assert_eq!(venue.seen_client_orders.len(), 2);
    }
    let (pin, response) = retained_response.unwrap();
    publish(&lane, "venue-b", response);
    for (stage, epoch) in [("partial", 2), ("close", 3)] {
        std::fs::remove_file(lane.join("journal-ready.json")).unwrap();
        let (writer, mut socket) = connect_with_opening(&lane, Some((&initial, true)));
        let mut child = owner(stage, mode, Some(pin));
        let doc = wait_for(&lane, stage, || child.0.try_wait().unwrap().is_none());
        end = append(&mut socket, epoch, end, &doc);
        let actual = read_back(&cfg);
        assert_eq!(actual.len(), epoch as usize);
        assert_eq!(&actual[..retained.len()], retained.as_slice());
        let last = actual.last().unwrap();
        assert_eq!(last.durable_prefix, end);
        let rebuilt = restored(&cfg, &opening, checkpoint);
        assert_eq!(
            &rebuilt.recovery_image().unwrap(),
            doc.get("image").unwrap()
        );
        if epoch == 2 {
            kill_owner(child);
            assert!(!lane.join("ack-partial").exists());
        } else {
            publish(&lane, "ack-close", Json::str(last.durable_digest.hex()));
            assert!(child.0.wait().unwrap().success());
        }
        eprintln!(
            "T4 {mode} {stage} epoch={epoch} end={end} owner_ack={}",
            epoch == 3
        );
        retained = actual;
        drop(socket);
        drop(writer);
    }
    for _ in 0..2 {
        let final_core = restored(&cfg, &opening, checkpoint);
        assert_eq!(final_core.seq(), end);
        assert!(final_core
            .orders()
            .all(|(_, o)| !final_core.order_obligation_open(o)));
        for (name, amount, qty, fee) in [
            ("a", "319.92", "0.8", "0.08"),
            ("b", "379.98", "0.2", "0.02"),
        ] {
            let book = final_core
                .ledger()
                .strategy(&StrategyId::new(name).unwrap())
                .unwrap();
            assert_eq!(book.assets.balance(quote).free, cash(amount));
            assert_eq!(book.assets.balance(quote).reserved, Cash::ZERO);
            assert_eq!(book.assets.balance(base).free, cash(qty));
            assert_eq!(book.fees_paid, cash(fee));
        }
        check_totals(&final_core, &venue, "1", "1599.90", "0.10");
        assert_eq!(read_back(&cfg), retained);
    }
    assert_eq!(venue.seen_client_orders.len(), 2);
    assert_eq!(venue.trades.len(), 2);
    assert_eq!(simulator_calls, if replacement.is_some() { 0 } else { 2 });
    if capture || replacement.is_some() {
        eprintln!("T4_CALLS simulator={simulator_calls}");
        archive::final_state(&cfg, &opening, checkpoint);
    }
    let kills = if replacement.is_some() { 1 } else { 2 };
    if fresh::enabled() {
        assert!(capture || replacement.is_some());
        fresh::run(&lane, &cfg, mode, &opening, checkpoint, &mut venue);
        println!("LIVE_PG T4 mode={mode} durable=28 kills={} venue_orders=4 fills=3 recovery_submits=0 fresh_submits=2 replays=2",kills+1);
    } else {
        println!("LIVE_PG T4 mode={mode} durable={end} kills={kills} venue_orders=2 fills=2 recovery_submits=0 replays=2");
    }
}

#[test]
#[ignore = "dedicated loopback PostgreSQL and disposable process tree"]
fn local_pg_paper_loss() {
    run(Mode::Paper)
}
#[test]
#[ignore = "dedicated loopback PostgreSQL and disposable process tree"]
fn local_pg_backtest_loss() {
    run(Mode::Backtest)
}
