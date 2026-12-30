use super::*;
use crate::journal::{
    self,
    prefix::replay::{Anchor, Pin},
};
use crate::service::rv5_paused_fills::read_batch;
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
};
use std::{
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
};

const TOKEN: &str = "rv5-disposable-journal";
const CHILD: &str = "MYRMEON_RV5_JOURNAL_CHILD";
const LANE: &str = "rv5-journal";
const CHILD_TEST: &str = "rv5_pg_paused";
include!("guarded_journal.rs");
include!("process.rs");
#[cfg(feature = "client-range-fixtures")]
mod capture {
    include!("capture.rs");
}

include!("journal_wire.rs");

fn restart(
    lane: &Path,
    stream: &str,
    writer: Journal,
    socket: TcpStream,
    saved: &Json,
) -> (Journal, TcpStream, Json) {
    drop(socket);
    drop(writer);
    std::fs::remove_file(lane.join("journal-ready.json")).unwrap();
    let (next, mut socket) = connect(lane);
    let reply = head(&mut socket, stream);
    let prior = Pin::from_journal(stream, saved).unwrap();
    let current = Pin::from_journal(stream, &reply).unwrap();
    assert_eq!(current.generation(), prior.generation());
    assert_eq!(current.anchor, prior.anchor);
    (next, socket, reply)
}

fn observations(batch: &Json) -> &[Json] {
    batch.get("observations").unwrap().as_array().unwrap()
}

fn prefix_time(source: &[DurableEpoch]) -> i64 {
    source
        .iter()
        .flat_map(|epoch| &epoch.events)
        .map(|e| e.logical_time.ticks_ns)
        .max()
        .expect("nonempty authenticated prefix")
}

fn decision_account(output: &Path, view: Json, reference: &Json, time_floor: i64) -> Json {
    assert_eq!(view.str_field("cash_free"), Ok("52.994"));
    assert_eq!(view.str_field("base_free"), Ok("0.27"));
    let account = Json::object()
        .set("view", view)
        .set("prefix_time_ns", Json::int(time_floor))
        .set("through", reference.get("through").unwrap().clone())
        .set("owner", reference.get("owner").unwrap().clone());
    jsonutil::save_durable(&output.join("decision_account.json"), &account).unwrap();
    account
}

fn publish(path: &Path, batch: &Json, expected: &[&str]) {
    let actual: Vec<_> = observations(batch)
        .iter()
        .map(|row| row.get("event").unwrap())
        .filter(|e| e.str_field("kind") == Ok("FILL_APPLIED"))
        .map(|e| {
            e.get("report")
                .unwrap()
                .str_field("native_trade_id")
                .unwrap()
        })
        .collect();
    assert_eq!(actual, expected);
    jsonutil::save_durable(path, batch).unwrap();
    assert_eq!(&jsonutil::load(path).unwrap(), batch);
}

// The guarded owner starts real Workers before the first paused fill.
// At prefix 27 the acknowledgement means that both processes are parked
// after their callbacks and still have the prefix-23 image on disk.
fn overlap(output: &Path, stage: &str, batch: &Json, trades: &[&str]) {
    if std::env::var("MYRMEON_RV5_OVERLAP").as_deref() != Ok("1") {
        return;
    }
    publish(&output.join(format!("{stage}.json")), batch, trades);
    let pin = Digest::of_json(batch).hex();
    eprintln!("RV5_STAGE {stage} {pin}");
    let reply = output.join(format!("{stage}.ready"));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !reply.try_exists().unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "no Worker response for {stage}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read_to_string(reply).unwrap(), pin);
}

#[test]
#[ignore = "requires guarded disposable PostgreSQL with authenticated loopback Journal"]
fn rv5_pg_paused() {
    use VenueReportKind::{Canceled, Filled, PartiallyFilled};
    let (lane, pg) = disposable_lane();
    let file = lane.join("journal.json");
    let config = journal_config(&lane, pg).set("rolling_prefix", Json::Bool(true));
    run_journal_child(&file, &config);
    if std::env::var("MYRMEON_RV5_OWNER_CHILD").as_deref() == Ok("1") {
        service_child(&lane, &config);
        unreachable!();
    }
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&file, &config).unwrap();
    let pg = journal::JournalConfig::load(&file).unwrap().pg;
    let output = lane.with_file_name("rv5");
    std::fs::create_dir(&output).unwrap();
    let mut activation = desk_activation("A", "rv5-a");
    if std::env::var("MYRMEON_RV5_CAPTURE").as_deref() == Ok("1") {
        activation = bound_activation(&output, activation);
    }
    let Paused {
        mut sim,
        mut epochs,
        owner,
        first,
        second,
        unrelated,
        start,
        ..
    } = paused_with_activation(activation);
    let stream = sim.rt.journal.stream_id().to_owned();
    let (writer, mut socket) = connect(&lane);
    let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(&stream))
        .set("last_epoch", Json::int(0))
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()));
    write_frame(&mut socket, &genesis).unwrap();
    let base = Pin::from_journal(&stream, &read_frame(&mut socket).unwrap()).unwrap();
    assert_eq!(base.admitted_sequence(), 0);
    let generation = base.generation();
    let service = std::env::var("MYRMEON_RV5_SERVICE").as_deref() == Ok("1");
    // Preserve a separately authenticated opening cut after activation, before
    // the first accepted order. The owner can now scan pre-pause history too.
    let opening = service.then(|| {
        let mut activated = epochs[0].clone();
        let first = activated
            .events
            .iter()
            .position(|e| e.event_type == DomainEventType::DecisionAccepted)
            .unwrap();
        activated.events.truncate(first);
        let last = activated.events.last().unwrap();
        activated.durable_prefix = last.sequence;
        activated.durable_digest = last.event_id;
        let reply = commit(&mut socket, &stream, &activated, 0);
        Pin::from_journal(&stream, &reply).unwrap().anchor
    });
    let prior = opening.as_ref().map_or(0, |cut| cut.position.sequence);
    let initial = commit(&mut socket, &stream, &epochs[0], prior);
    let pause = Pin::from_journal(&stream, &initial).unwrap().anchor;
    assert_eq!(pause.position, start);
    let (source, anchor) = read_batch(&sim.rt, &pg, &owner, generation, pause, &initial).unwrap();
    assert_eq!(source, epochs);
    assert!(observations(&anchor).is_empty());
    assert_eq!(anchor.get("after"), anchor.get("through"));
    let decisions = sim.rt.core().decision_identity_state_json();
    let anchor = if let Some(opening) = opening {
        let (original, history) =
            read_batch(&sim.rt, &pg, &owner, generation, opening, &initial).unwrap();
        assert_eq!(original, source);
        let receipts: Vec<_> = original
            .iter()
            .flat_map(|epoch| &epoch.events)
            .filter(|event| {
                event.event_type == DomainEventType::DecisionAccepted
                    && event.strategy_instance.as_ref() == Some(&owner.strategy)
            })
            .map(|event| event.payload.get("receipt").unwrap().clone())
            .collect();
        assert_eq!(receipts.len(), 3);
        let view = crate::service::account_view_for(
            &sim.rt,
            None,
            false,
            &owner.strategy,
            Some(&first.instrument),
        );
        assert_eq!(view.str_field("base_free"), Ok("0.1"));
        let floor = prefix_time(&original);
        let snapshot = Json::object()
            .set("view", view)
            .set("owner", owner.to_json())
            .set("through", pause.to_json())
            .set("prefix_time_ns", Json::int(floor));
        let book = Json::object()
            .set("account", snapshot)
            .set("sequence", Json::int(1))
            .set("time_ns", Json::int(jsonutil::now_ns().max(floor + 1)))
            .set("bid", Json::str("99"))
            .set("ask", Json::str("100"));
        eprintln!(
            "RV5_PRIOR observations={} accepted={} input=1",
            observations(&history).len(),
            receipts
                .last()
                .unwrap()
                .int_field("accepted_cursor")
                .unwrap()
        );
        anchor.set(
            "prior",
            Json::object()
                .set("history", history)
                .set("receipts", Json::array(receipts))
                .set("book", book),
        )
    } else {
        anchor
    };
    overlap(&output, "anchor", &anchor, &[]);

    if service {
        return process_run(
            &lane,
            &output,
            &sim,
            owner,
            [first, second, unrelated],
            pause,
            &mut socket,
            &anchor,
            generation,
        );
    }
    // Commit one partial and its exact redelivery, then rebuild from the
    // independently read PostgreSQL envelopes after restarting the Journal.
    let duplicate = post(
        &mut sim,
        &first,
        PartiallyFilled,
        "0.03",
        Some("901"),
        "0.001",
    );
    let one = ack(&mut sim, &mut epochs);
    let mono = sim.rt.authority.now();
    sim.rt
        .core_mut()
        .apply_report(&duplicate, &duplicate.time, &mono)
        .unwrap();
    assert_eq!(sim.rt.core().pending_event_count(), 0);
    let saved = commit(&mut socket, &stream, &epochs[0], start.sequence);
    let (writer, mut socket, reopened) = restart(&lane, &stream, writer, socket, &saved);
    assert!(read_batch(&sim.rt, &pg, &owner, generation, pause, &initial).is_err());
    let (source, _) = read_batch(&sim.rt, &pg, &owner, generation, pause, &reopened).unwrap();
    assert_eq!(source, epochs);
    let mut sim = cold(sim, &source);

    // Keep B partially filled so a later B-only write advances the durable
    // prefix without creating another callback or a fresh order for A.
    post(
        &mut sim,
        &unrelated,
        PartiallyFilled,
        "0.05",
        Some("990"),
        "0.001",
    );
    ack(&mut sim, &mut epochs);
    post(
        &mut sim,
        &first,
        PartiallyFilled,
        "0.04",
        Some("902"),
        "0.002",
    );
    ack(&mut sim, &mut epochs);
    post(&mut sim, &first, Canceled, "0.07", None, "0");
    let middle = ack(&mut sim, &mut epochs);
    let saved = commit(&mut socket, &stream, &epochs[1], one.sequence);
    let (writer, mut socket, reopened) = restart(&lane, &stream, writer, socket, &saved);
    let (source, first_batch) =
        read_batch(&sim.rt, &pg, &owner, generation, pause, &reopened).unwrap();
    assert_eq!(source, epochs);
    let through = Pin::from_journal(&stream, &reopened).unwrap().anchor;
    assert_eq!(through.position, middle);
    let wrong = Anchor {
        prefix: Digest::ZERO,
        ..pause
    };
    assert!(read_batch(&sim.rt, &pg, &owner, generation, wrong, &reopened).is_err());
    assert!(read_batch(&sim.rt, &pg, &owner, Digest::ZERO, pause, &reopened).is_err());
    let mut sim = cold(sim, &source);
    overlap(&output, "first", &first_batch, &["901", "902"]);
    post(&mut sim, &second, Filled, "0.1", Some("903"), "0.003");
    let handoff = ack(&mut sim, &mut epochs);
    let reply = commit(&mut socket, &stream, &epochs[2], middle.sequence);
    let (source, tail) = read_batch(&sim.rt, &pg, &owner, generation, through, &reply).unwrap();
    assert_eq!(source, epochs);
    let boundary = Pin::from_journal(&stream, &reply).unwrap().anchor;
    assert_eq!(boundary.position, handoff);
    overlap(&output, "handoff", &tail, &["903"]);
    post(&mut sim, &unrelated, Filled, "0.05", Some("991"), "0");
    let end = ack(&mut sim, &mut epochs);
    let final_reply = commit(&mut socket, &stream, &epochs[2], handoff.sequence);
    drop(socket);
    drop(writer);
    let (source, empty) =
        read_batch(&sim.rt, &pg, &owner, generation, boundary, &final_reply).unwrap();
    assert_eq!(source, epochs);
    assert!(observations(&empty).is_empty());
    assert_ne!(empty.get("after"), empty.get("through"));
    let (_, reference) = read_batch(&sim.rt, &pg, &owner, generation, pause, &final_reply).unwrap();
    assert_eq!(
        observations(&reference),
        [observations(&first_batch), observations(&tail)].concat()
    );
    assert_eq!(sim.rt.core().decision_identity_state_json(), decisions);
    assert!(!sim.rt.gateway.capital_lease_active(&owner.strategy));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert_final_books(&sim.rt);
    // Pin the authenticated in-memory records over the parent process pipe.
    // Re-reading both candidates from the same directory cannot prove origin.
    let view = crate::service::account_view_for(
        &sim.rt,
        None,
        false,
        &owner.strategy,
        Some(&first.instrument),
    );
    let account = decision_account(&output, view, &reference, prefix_time(&source));
    let batches = Json::object()
        .set("decision_account", account)
        .set("anchor", anchor.clone())
        .set("first", first_batch.clone())
        .set("handoff", tail.clone())
        .set("empty", empty.clone())
        .set("reference", reference.clone());
    eprintln!("RV5_BATCHES_SHA256 {}", Digest::of_json(&batches).hex());
    if std::env::var("MYRMEON_RV5_OVERLAP").as_deref() != Ok("1") {
        publish(&output.join("anchor.json"), &anchor, &[]);
        publish(&output.join("first.json"), &first_batch, &["901", "902"]);
        publish(&output.join("handoff.json"), &tail, &["903"]);
    }
    publish(&output.join("empty.json"), &empty, &[]);
    publish(
        &output.join("reference.json"),
        &reference,
        &["901", "902", "903"],
    );
    eprintln!("LIVE_PG RV5 prefixes={}/{}/{}/{}/{} journal_restarts=2 replay_restores=2 observations={}/{}/0",
        start.sequence,one.sequence,middle.sequence,handoff.sequence,end.sequence,
        observations(&first_batch).len(),observations(&tail).len());
}
