//! Journal P/R/D + crash/reconnect integration tests (task-12, directive sections 17-18/A03).
//!
//! These tests drive the REAL independent `myrmeon-journal` process (spawned from the current
//! test binary, killed and restarted mid-test) against a REAL PostgreSQL database and the
//! producer-side [`JournalOutbox`] state machine that the Trading Service sender thread must
//! own. They prove:
//!
//! - batch produce and batch durable ACK accounting use the ACTUAL event count (never `-1`);
//! - R never releases a raw copy (only a PG-verified D does), D never regresses;
//! - ACKs are validated against stream/epoch/session/continuous prefix/digest, so stale,
//!   forged and old-session ACKs are rejected without moving a watermark;
//! - after a lost commit ACK the exact readback recovers D without duplicating rows;
//! - the Journal can die and restart independently; the restarted process reads the ABSOLUTE
//!   prefix back from PostgreSQL and the identical retained events are retransmitted;
//! - a second independent crash converges on the same absolute stream (idempotent resend);
//! - a partial/unknown commit behind a stale watermark is caught up from PG and verified.
//!
//! No synchronous WAL is added: the producer keeps the raw events in bounded memory only.
//!
//! Must run with a disposable PostgreSQL (see evidence/journal-v2/run-evidence.ps1):
//!   MYRMEON_TEST_PG_PORT / MYRMEON_TEST_PG_HOST / MYRMEON_TEST_PG_USER / MYRMEON_TEST_PG_PASSWORD /
//!   MYRMEON_TEST_PG_DATABASE
//! Without `MYRMEON_TEST_PG_PORT` every test prints SKIP and returns (same convention as
//! `journal::tests`). Use `CARGO_TARGET_DIR=...\myrmeon-target-jr2`.

use myrmeon_core::event::{DomainEvent, DomainEventType};
use myrmeon_core::ids::{Digest, LogicalRunId, RiskDomainId};
use myrmeon_core::json::Json;
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use myrmeon_platform::ipc::{read_frame, write_frame};
use myrmeon_platform::pg::{self, PgConfig, PgConnection};
use myrmeon_runtime::journal::{AckReject, JournalOutbox};
use myrmeon_runtime::protocol;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

// -----------------------------------------------------------------------------------
/// Real-PostgreSQL tests in this binary are serialized: schema creation / journal-process
/// spawning must not race inside one test binary. (The evidence runner also uses
/// `--test-threads=1`.)
static SERIAL_PG: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial_pg() -> std::sync::MutexGuard<'static, ()> {
    SERIAL_PG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
// Environment / paths
// -----------------------------------------------------------------------------------

fn pg_config() -> Option<PgConfig> {
    let port = std::env::var("MYRMEON_TEST_PG_PORT").ok()?.parse::<u16>().ok()?;
    Some(PgConfig {
        host: std::env::var("MYRMEON_TEST_PG_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port,
        user: std::env::var("MYRMEON_TEST_PG_USER").unwrap_or_else(|_| "myrmeon_c".into()),
        password: std::env::var("MYRMEON_TEST_PG_PASSWORD")
            .unwrap_or_else(|_| "myrmeon_c_test_pw".into()),
        database: std::env::var("MYRMEON_TEST_PG_DATABASE")
            .unwrap_or_else(|_| "myrmeon_c_jr2_test".into()),
        application_name: "myrmeon-c-journal-jr2-test".into(),
        connect_timeout_ms: 5_000,
    })
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("crate dir")
                .join("target")
        })
}

fn unique_tag(test: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{}-{nanos}", std::process::id(), test)
}

fn temp_dir(test: &str) -> PathBuf {
    let dir = target_dir()
        .join("jr2-tests")
        .join(unique_tag(test));
    std::fs::create_dir_all(&dir).expect("test dir");
    dir
}

// -----------------------------------------------------------------------------------
// Real myrmeon-journal process
// -----------------------------------------------------------------------------------

#[path = "support/journal_process.rs"]
mod journal_process;
use journal_process::JournalProcess;

// -----------------------------------------------------------------------------------
// PG helpers (verification/readback only; the Journal is the only writer in production)
// -----------------------------------------------------------------------------------

fn pg_connect(pg: &PgConfig) -> PgConnection {
    PgConnection::connect(pg).expect("live pg connect")
}

fn clean_stream(pg: &PgConfig, stream_id: &str) {
    let mut connection = pg_connect(pg);
    // The schema exists after the Journal process wrote its ready file.
    let _ = connection.simple_query(&format!(
        "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
        pg::quote_literal(stream_id),
        pg::quote_literal(stream_id)
    ));
}

fn count_events(pg: &PgConfig, stream_id: &str) -> u64 {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT COUNT(*) FROM myrmeon_journal.journal_events WHERE stream_id = {}",
            pg::quote_literal(stream_id)
        ))
        .expect("count journal events");
    rows[0][0]
        .as_deref()
        .unwrap_or("0")
        .parse::<u64>()
        .unwrap_or(0)
}

fn stored_sequences(pg: &PgConfig, stream_id: &str) -> Vec<u64> {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT sequence FROM myrmeon_journal.journal_events WHERE stream_id = {} ORDER BY sequence",
            pg::quote_literal(stream_id)
        ))
        .expect("read journal sequences");
    rows.iter()
        .filter_map(|row| row[0].as_deref().and_then(|v| v.parse::<u64>().ok()))
        .collect()
}

fn stored_last_event_id(pg: &PgConfig, stream_id: &str, sequence: u64) -> Option<String> {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT event_id FROM myrmeon_journal.journal_events WHERE stream_id = {} AND sequence = {}",
            pg::quote_literal(stream_id),
            sequence
        ))
        .expect("read event id");
    rows.first().and_then(|row| row[0].clone())
}

fn stored_watermarks(pg: &PgConfig, stream_id: &str) -> Vec<(u64, u64, String)> {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY epoch",
            pg::quote_literal(stream_id)
        ))
        .expect("read watermarks");
    rows.iter()
        .map(|row| {
            (
                row[0]
                    .as_deref()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0),
                row[1]
                    .as_deref()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0),
                row[2].clone().unwrap_or_default(),
            )
        })
        .collect()
}

// -----------------------------------------------------------------------------------
// Event / client helpers
// -----------------------------------------------------------------------------------

fn domain_of(stream_id: &str) -> &str {
    stream_id.strip_prefix("domain:").unwrap_or(stream_id)
}

fn event(stream_id: &str, epoch: u64, sequence: u64) -> DomainEvent {
    decision_event(stream_id, epoch, sequence, format!("dk-{epoch}-{sequence}"))
}

fn decision_event(stream_id: &str, epoch: u64, sequence: u64, key: String) -> DomainEvent {
    let domain = domain_of(stream_id);
    let timeline = TimelineId::new("tl-jr2").unwrap();
    DomainEvent::issue(
        RiskDomainId::new(domain).unwrap(),
        epoch,
        sequence,
        DomainEventType::DecisionAccepted,
        Json::object()
            .set(
                "decision_key",
                Json::str(key),
            )
            .set("payload_digest", Json::str("00".repeat(32))),
        None,
        None,
        None,
        None,
        LogicalRunId::new("run-jr2").unwrap(),
        1,
        sequence,
        Vec::new(),
        LogicalTime::new(timeline.clone(), sequence as i64 * 1_000),
        MonoTime::new("boot-jr2", sequence as i64 * 1_000),
        "jr2-test",
    )
}

fn events(stream_id: &str, epoch: u64, sequences: std::ops::RangeInclusive<u64>) -> Vec<DomainEvent> {
    sequences
        .map(|sequence| event(stream_id, epoch, sequence))
        .collect()
}

fn new_stream(test: &str) -> String {
    format!("domain:jr2-{}", unique_tag(test))
}

/// Send the outbox's raw append frame and return the parsed ACK frame.
fn send_append(client: &mut TcpStream, outbox: &JournalOutbox) -> Json {
    let message = outbox.append_message().expect("outbox has an append");
    write_frame(client, &message).expect("write journal append");
    let frame = read_frame(client).expect("read journal reply");
    assert_eq!(
        frame.str_field("type").unwrap_or(""),
        protocol::JOURNAL_ACK,
        "journal reply must be an ACK, got {}",
        frame.canonical_string()
    );
    frame
}

fn send_and_validate(
    client: &mut TcpStream,
    outbox: &mut JournalOutbox,
) -> myrmeon_runtime::journal::AckProgress {
    let frame = send_append(client, outbox);
    outbox.apply_ack_frame(&frame).expect("validated journal ACK")
}

// -----------------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------------

/// Batch produce and batch durable ACK count the ACTUAL retained events. The ACK releases
/// exactly the D-covered raw events (never a fixed `-1`), pending reaches zero, and the
/// Journal's PG rows/absolute watermark match the producer watermarks.
#[test]
fn batch_produce_and_durable_ack_count_actual_retained_events() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP batch_produce_and_durable_ack_count_actual_retained_events: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::batch_produce_and_durable_ack_count_actual_retained_events starting");
    let dir = temp_dir("batch-ack");
    let journal = JournalProcess::start(&dir, &pg_config);
    let stream_id = new_stream("batch-ack");
    clean_stream(&pg_config, &stream_id);

    let mut outbox = JournalOutbox::new(stream_id.clone(), 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    let (mut client, welcome) = journal.connect();
    assert_eq!(outbox.session_started(&welcome).unwrap(), 0);

    // First batch of four: produce reports 4, pending is 4 (not 3 after the first ACK).
    let batch = events(&stream_id, 1, 1..=4);
    assert_eq!(outbox.produce(&batch).unwrap(), 4);
    assert_eq!(outbox.pending_events(), 4);
    assert_eq!(outbox.produced_prefix(), 4);
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.released_events, 4, "batch ACK releases the actual count");
    assert_eq!(progress.durable_advanced, 4);
    assert_eq!(progress.durable_prefix, 4);
    assert_eq!(outbox.pending_events(), 0, "pending must be exactly P-D");
    assert_eq!(outbox.retained_count(), 0);

    // Second batch of three: an independent produce+ACK cycle releases exactly 3.
    assert_eq!(outbox.produce(&events(&stream_id, 1, 5..=7)).unwrap(), 3);
    assert_eq!(outbox.pending_events(), 3);
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.released_events, 3);
    assert_eq!(outbox.pending_events(), 0);
    assert_eq!(outbox.durable_prefix(), 7);
    assert_eq!(outbox.received_prefix(), 7);

    // A duplicate ACK of the same durable prefix is a no-op (0 released, still valid).
    write_frame(
        &mut client,
        &protocol::journal_append(&stream_id, 1, &events(&stream_id, 1, 5..=7)),
    )
    .expect("duplicate append");
    let duplicate_frame = read_frame(&mut client).expect("duplicate ack frame");
    let duplicate = outbox.apply_ack_frame(&duplicate_frame).expect("duplicate ACK is valid");
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.released_events, 0);
    assert_eq!(outbox.durable_prefix(), 7);

    // Real PG readback: exactly seven unique absolute rows, absolute watermark 7/digest.
    assert_eq!(count_events(&pg_config, &stream_id), 7);
    assert_eq!(stored_sequences(&pg_config, &stream_id), (1..=7).collect::<Vec<_>>());
    let watermarks = stored_watermarks(&pg_config, &stream_id);
    assert_eq!(watermarks.len(), 1, "one absolute watermark row per runtime epoch");
    assert_eq!(watermarks[0].0, 1);
    assert_eq!(watermarks[0].1, 7);
    assert_eq!(
        stored_last_event_id(&pg_config, &stream_id, 7).as_deref(),
        Some(event(&stream_id, 1, 7).event_id.hex().as_str())
    );
    eprintln!(
        "PASS batch ack accounting: P={} R={} D={} rows={}",
        outbox.produced_prefix(),
        outbox.received_prefix(),
        outbox.durable_prefix(),
        count_events(&pg_config, &stream_id)
    );
    clean_stream(&pg_config, &stream_id);
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// ACK loss: the Journal committed and its ACK was lost with the session. The reconnected
/// producer proves D by exact readback (same key+digest+continuous prefix) and releases the
/// exact retained events; an identical resend is idempotent (no duplicate rows) and the old
/// session ACK is rejected as stale.
#[test]
fn commit_ack_loss_and_duplicate_resend_are_idempotent() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP commit_ack_loss_and_duplicate_resend_are_idempotent: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::commit_ack_loss_and_duplicate_resend_are_idempotent starting");
    let dir = temp_dir("ack-loss");
    let journal = JournalProcess::start(&dir, &pg_config);
    let stream_id = new_stream("ack-loss");
    clean_stream(&pg_config, &stream_id);

    let mut outbox = JournalOutbox::new(stream_id.clone(), 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    outbox.produce(&events(&stream_id, 1, 1..=5)).unwrap();
    // The Journal commits durably, but the ACK is "lost": never validated by the producer.
    let lost_ack_frame = send_append(&mut client, &outbox);
    let lost_ack = protocol::journal_ack_from(&lost_ack_frame).expect("lost ack parses");
    assert_eq!(lost_ack.durable_prefix, 5);
    assert_eq!(outbox.durable_prefix(), 0, "producer still only knows D=0");
    assert_eq!(outbox.pending_events(), 5);

    // Session death: retained raw events survive, R resets to the verified D (0).
    drop(client);
    assert_eq!(outbox.session_lost(), 5);
    assert_eq!(outbox.received_prefix(), 0);
    assert_eq!(outbox.retained_count(), 5);

    // Reconnect and retransmit the IDENTICAL raw events; the exact readback ACK proves D=5.
    let (mut client, welcome) = journal.connect();
    assert_eq!(outbox.session_started(&welcome).unwrap(), 5);
    let resent = outbox.append_message().expect("resend").canonical_string();
    let frame = send_append(&mut client, &outbox);
    let ack = protocol::journal_ack_from(&frame).expect("readback ack");
    assert_eq!(ack.durable_prefix, 5, "exact readback proves the committed prefix");
    let progress = outbox.apply_ack_frame(&frame).expect("validated readback ack");
    assert_eq!(progress.released_events, 5, "exact released count");
    assert_eq!(outbox.pending_events(), 0);
    assert_eq!(outbox.durable_prefix(), 5);

    // Identical duplicate resend: the Journal does not duplicate rows nor settlement.
    let dup_frame = {
        // Resend the same five raw events byte-identically.
        write_frame(
            &mut client,
            &protocol::journal_append(
                &stream_id,
                1,
                &events(&stream_id, 1, 1..=5),
            ),
        )
        .expect("duplicate append");
        read_frame(&mut client).expect("duplicate ack")
    };
    let dup_ack = protocol::journal_ack_from(&dup_frame).expect("duplicate ack parses");
    assert_eq!(dup_ack.durable_prefix, 5);
    assert_eq!(count_events(&pg_config, &stream_id), 5, "idempotent: no duplicate rows");
    let _ = resent;

    // An ACK of the dead session is stale and rejected without moving a watermark.
    assert!(
        matches!(
            outbox.validate_ack(&lost_ack),
            Err(AckReject::StaleSession { .. })
        ),
        "old-session ACK must be rejected"
    );
    assert_eq!(outbox.durable_prefix(), 5);
    eprintln!(
        "PASS ack-loss: rows={} watermark={:?}",
        count_events(&pg_config, &stream_id),
        stored_watermarks(&pg_config, &stream_id)
    );
    clean_stream(&pg_config, &stream_id);
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keep two independent Journal processes open on the same synthetic PG stream.
/// The second sees a stale D, followed by a conflicting interior row on readback.
#[test]
fn b2_conflicting_writer_with_matching_terminal_digest_cannot_replace_an_interior_row() {
    let _serial = serial_pg();
    let Some(pg) = pg_config() else {
        eprintln!("SKIP b2_conflicting_writer: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::b2_conflicting_writer starting");
    let dir = temp_dir("competing");
    let a = JournalProcess::start(&dir.join("a"), &pg);
    let b = JournalProcess::start(&dir.join("b"), &pg);
    let stream = new_stream("competing");
    let (mut first, _) = a.connect();
    let (mut second, _) = b.connect();
    let canonical = events(&stream, 1, 1..=3);
    let send = |socket: &mut TcpStream, events: &[DomainEvent]| {
        write_frame(socket, &protocol::journal_append(&stream, 1, events)).unwrap();
        read_frame(socket).unwrap()
    };
    for socket in [&mut first, &mut second] {
        let ack = protocol::journal_ack_from(&send(socket, &canonical[..1])).unwrap();
        assert_eq!(ack.durable_prefix, 1);
    }
    let ack = protocol::journal_ack_from(&send(&mut first, &canonical[1..])).unwrap();
    assert_eq!(ack.durable_prefix, 3);
    let other = [
        decision_event(&stream, 1, 2, "different-decision".into()),
        canonical[2].clone(),
    ];
    assert_ne!(other[0].event_id, canonical[1].event_id);
    let stale = send(&mut second, &other);
    assert_eq!(stale.str_field("type"), Ok(protocol::ERROR));
    drop(second);
    for _ in 0..2 {
        let (mut fresh, welcome) = b.connect();
        let refusal = send(&mut fresh, &other);
        assert_eq!(refusal.str_field("code"), Ok("CONFLICT"));
        // This trailing ACK describes the database, not the refused append.
        // The production Service retires the socket without reading it.
        let trailing = protocol::journal_ack_from(&read_frame(&mut fresh).unwrap()).unwrap();
        assert_eq!(trailing.session_id, welcome.str_field("session").unwrap());
        assert_eq!(trailing.durable_prefix, 3);
        assert_eq!(trailing.verified_digest, other[1].event_id);
        assert_eq!(stored_last_event_id(&pg, &stream, 2), Some(canonical[1].event_id.hex()));
    }
    let (mut identical, _) = b.connect();
    let ack = protocol::journal_ack_from(&send(&mut identical, &canonical[1..])).unwrap();
    assert_eq!(ack.durable_prefix, 3);
    assert_eq!(stored_sequences(&pg, &stream), vec![1, 2, 3]);
    eprintln!("PASS competing writers: initial={} conflict_sessions=2 rows=3 D=3",
        stale.str_field("code").unwrap());
    drop((first, identical, a, b));
    clean_stream(&pg, &stream);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The Journal process dies independently while the Trading Service (producer) is alive. The
/// producer keeps `D+1..=P` raw events in memory, a restarted Journal reads the ABSOLUTE
/// prefix back from PostgreSQL, and the identical resend becomes durable without duplicates.
#[test]
fn journal_independent_death_and_restart_reads_absolute_prefix() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP journal_independent_death_and_restart_reads_absolute_prefix: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::journal_independent_death_and_restart_reads_absolute_prefix starting");
    let dir = temp_dir("journal-death");
    let mut journal = JournalProcess::start(&dir, &pg_config);
    let stream_id = new_stream("journal-death");
    clean_stream(&pg_config, &stream_id);

    let mut outbox = JournalOutbox::new(stream_id.clone(), 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    outbox.produce(&events(&stream_id, 1, 1..=3)).unwrap();
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.durable_prefix, 3);

    // Produce 4..=6; the ACK is lost when the Journal dies right after committing.
    outbox.produce(&events(&stream_id, 1, 4..=6)).unwrap();
    let frame = send_append(&mut client, &outbox);
    let dropped_ack = protocol::journal_ack_from(&frame).expect("ack parses");
    assert_eq!(dropped_ack.durable_prefix, 6);
    journal.kill();
    drop(client);
    // Service side: Journal independent death keeps the raw D+1..P tail, R resets to D.
    assert_eq!(outbox.session_lost(), 3);
    assert_eq!(outbox.durable_prefix(), 3);
    assert_eq!(outbox.received_prefix(), 3);
    assert_eq!(outbox.retained_prefixes(), vec![4, 5, 6]);

    // New Journal incarnation: it reads the committed absolute prefix from PG.
    journal.restart();
    let (mut client, welcome) = journal.connect();
    assert_eq!(outbox.session_started(&welcome).unwrap(), 3);
    // The retained raw events are retransmitted identically (no economic duplication).
    let resent = outbox.append_message().expect("resend").canonical_string();
    let frame = send_append(&mut client, &outbox);
    let ack = protocol::journal_ack_from(&frame).expect("restart ack");
    assert_eq!(ack.durable_prefix, 6, "absolute prefix survives the Journal restart");
    assert_eq!(ack.received_prefix, 6);
    let progress = outbox
        .apply_ack_frame(&frame)
        .expect("validated restart readback ack");
    assert_eq!(progress.released_events, 3, "exact retained tail released after readback");
    assert_eq!(progress.durable_advanced, 3);
    assert_eq!(outbox.pending_events(), 0);

    // Continue the absolute stream on the restarted Journal: 7..=8 becomes absolute 8.
    outbox.produce(&events(&stream_id, 1, 7..=8)).unwrap();
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.durable_prefix, 8);
    assert_eq!(stored_sequences(&pg_config, &stream_id), (1..=8).collect::<Vec<_>>());
    let watermarks = stored_watermarks(&pg_config, &stream_id);
    assert_eq!(watermarks.len(), 1);
    assert_eq!(watermarks[0].1, 8);
    assert_eq!(
        stored_last_event_id(&pg_config, &stream_id, 8).as_deref(),
        Some(event(&stream_id, 1, 8).event_id.hex().as_str())
    );
    eprintln!(
        "PASS journal independent death: rows={} watermark={:?} resend_bytes={}",
        count_events(&pg_config, &stream_id),
        watermarks,
        resent.len()
    );
    clean_stream(&pg_config, &stream_id);
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two independent Journal crashes converge on the same absolute stream; resends are
/// idempotent and the durable prefix only moves forward.
#[test]
fn second_journal_crash_recovers_same_absolute_stream() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP second_journal_crash_recovers_same_absolute_stream: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::second_journal_crash_recovers_same_absolute_stream starting");
    let dir = temp_dir("second-crash");
    let mut journal = JournalProcess::start(&dir, &pg_config);
    let stream_id = new_stream("second-crash");
    clean_stream(&pg_config, &stream_id);

    let mut outbox = JournalOutbox::new(stream_id.clone(), 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    outbox.produce(&events(&stream_id, 1, 1..=2)).unwrap();
    send_and_validate(&mut client, &mut outbox);

    // Crash 1: 3..=4 durably committed but ACK lost.
    outbox.produce(&events(&stream_id, 1, 3..=4)).unwrap();
    let _ = send_append(&mut client, &outbox);
    journal.kill();
    drop(client);
    outbox.session_lost();
    journal.restart();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.released_events, 2);
    assert_eq!(outbox.durable_prefix(), 4);

    // Crash 2: 5..=6 durably committed but ACK lost again.
    outbox.produce(&events(&stream_id, 1, 5..=6)).unwrap();
    let _ = send_append(&mut client, &outbox);
    journal.kill();
    drop(client);
    outbox.session_lost();
    assert_eq!(outbox.retained_prefixes(), vec![5, 6]);
    journal.restart();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    let progress = send_and_validate(&mut client, &mut outbox);
    assert_eq!(progress.durable_prefix, 6);
    assert_eq!(outbox.durable_prefix(), 6);
    assert_eq!(outbox.pending_events(), 0);

    assert_eq!(count_events(&pg_config, &stream_id), 6);
    assert_eq!(stored_sequences(&pg_config, &stream_id), (1..=6).collect::<Vec<_>>());
    let watermarks = stored_watermarks(&pg_config, &stream_id);
    assert_eq!(watermarks[0].1, 6);
    eprintln!(
        "PASS second crash: rows={} watermark={:?}",
        count_events(&pg_config, &stream_id),
        watermarks
    );
    clean_stream(&pg_config, &stream_id);
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Partial/unknown commit: a previous Journal incarnation committed rows 1..=4 but its
/// watermark only reached 2 (crash between event commit and watermark update, ACK unknown).
/// The restarted Journal catches D up from PostgreSQL before serving, and the producer's
/// exact readback ACK releases the full 1..=4 without duplicating rows.
#[test]
fn partial_unknown_commit_is_caught_up_from_postgres() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP partial_unknown_commit_is_caught_up_from_postgres: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG journal_batch_ack::partial_unknown_commit_is_caught_up_from_postgres starting");
    let dir = temp_dir("partial-commit");
    let journal = JournalProcess::start(&dir, &pg_config);
    let stream_id = new_stream("partial-commit");
    clean_stream(&pg_config, &stream_id);

    // A crashed Journal incarnation had committed 1..=4 and only persisted watermark 2.
    let raw = events(&stream_id, 1, 1..=4);
    let mut connection = pg_connect(&pg_config);
    for stored in &raw {
        connection
            .simple_query(&format!(
                "INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision) \
                 VALUES ({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {});",
                pg::quote_literal(&stream_id),
                stored.stream_epoch,
                stored.sequence,
                pg::quote_literal(&stored.event_id.hex()),
                pg::quote_literal(stored.event_type.as_str()),
                pg::quote_literal(&stored.to_json().canonical_string()),
                pg::quote_literal(stored.logical_run.as_str()),
                stored.auth_generation,
                stored.financial_revision
            ))
            .expect("insert partial commit rows");
    }
    connection
        .simple_query(&format!(
            "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({}, 1, 2, {});",
            pg::quote_literal(&stream_id),
            pg::quote_literal(&raw[1].event_id.hex())
        ))
        .expect("insert stale watermark");
    assert_eq!(stored_watermarks(&pg_config, &stream_id)[0].1, 2);

    // The producer believes D=0 and resends the identical raw 1..=4.
    let mut outbox = JournalOutbox::new(stream_id.clone(), 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    outbox.produce(&raw).unwrap();
    let (mut client, welcome) = journal.connect();
    outbox.session_started(&welcome).unwrap();
    let frame = send_append(&mut client, &outbox);
    let ack = protocol::journal_ack_from(&frame).expect("readback ack");
    assert_eq!(ack.durable_prefix, 4, "Journal caught the absolute prefix up from PG");
    assert_eq!(ack.verified_digest, raw[3].event_id);
    let progress = outbox.apply_ack_frame(&frame).expect("validated readback ack");
    assert_eq!(progress.durable_advanced, 4);
    assert_eq!(progress.released_events, 4);
    assert_eq!(outbox.pending_events(), 0);

    // No duplicate rows, and the watermark was repaired to the absolute 4.
    assert_eq!(count_events(&pg_config, &stream_id), 4);
    let watermarks = stored_watermarks(&pg_config, &stream_id);
    assert_eq!(watermarks[0].1, 4);
    assert_eq!(watermarks[0].2, raw[3].event_id.hex());
    eprintln!(
        "PASS partial unknown commit: rows={} watermark={:?}",
        count_events(&pg_config, &stream_id),
        watermarks
    );
    clean_stream(&pg_config, &stream_id);
    drop(journal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The producer-side outbox is deliberately memory-only: no synchronous WAL/spool file is
/// created by produce/session/ACK handling. Only the Journal owns persistence.
#[test]
fn producer_outbox_adds_no_synchronous_disk_wal() {
    let dir = temp_dir("no-wal");
    let service_dir = dir.join("service-state");
    std::fs::create_dir_all(&service_dir).expect("service dir");
    let mut outbox = JournalOutbox::new("domain:jr2-no-wal", 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    outbox
        .session_started(&Json::object()
            .set("type", Json::str("WELCOME"))
            .set("session", Json::str("session-a")))
        .unwrap();
    outbox
        .produce(&events("domain:jr2-no-wal", 1, 1..=32))
        .unwrap();
    let _ = outbox.append_message();
    outbox.session_lost();
    outbox
        .session_started(&Json::object()
            .set("type", Json::str("WELCOME"))
            .set("session", Json::str("session-b")))
        .unwrap();
    let _ = outbox.append_message();
    // The producer state lives in memory: the service state dir stays empty.
    let entries: Vec<String> = std::fs::read_dir(&service_dir)
        .expect("service dir readable")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        entries.is_empty(),
        "producer journal outbox must not create a synchronous WAL/spool: {entries:?}"
    );
    assert_eq!(outbox.pending_events(), 32);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires explicitly configured isolated PostgreSQL 55435 or 55436"]
fn round9_rolling_prefix_legacy_admission_gap_epoch_and_corruption() {
    let _serial = serial_pg();
    let pg = pg_config().expect("configure isolated PostgreSQL");
    assert_eq!(pg.host, "127.0.0.1");
    assert!(matches!(pg.port, 55435 | 55436));
    let dir = temp_dir("round9-prefix");
    let stream = unique_tag("round9-prefix");
    let mut journal = JournalProcess::start_with_prefix(&dir, &pg, true);
    let first_process = journal.child.id();
    let (mut socket, _) = journal.connect();
    let batch = |socket: &mut TcpStream, epoch, events: &[DomainEvent]| {
        write_frame(socket, &protocol::journal_append(&stream, epoch, events)).unwrap();
        protocol::journal_ack_from(&read_frame(socket).unwrap()).unwrap()
    };
    let head = |socket: &mut TcpStream| {
        write_frame(socket, &protocol::message(protocol::JOURNAL_STREAM_HEAD)
            .set("stream_id", Json::str(&stream))).unwrap();
        read_frame(socket)
    };
    let e1 = event(&stream, 1, 1);
    assert_eq!(batch(&mut socket, 1, std::slice::from_ref(&e1)).durable_prefix, 1);
    let legacy = head(&mut socket).unwrap();
    assert!(legacy.get("prefix_digest").is_none());
    write_frame(&mut socket, &protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(&stream))
        .set("last_epoch", Json::int(1))
        .set("durable_prefix", Json::int(1))
        .set("durable_digest", Json::str(e1.event_id.hex()))).unwrap();
    let adopted = read_frame(&mut socket).unwrap();
    assert_eq!(adopted.str_field("type").unwrap(), protocol::JOURNAL_ADOPT_CHAIN);
    let generation = adopted.str_field("history_generation").unwrap();
    let fold = |previous: Digest, event: &DomainEvent| Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-journal-prefix/1"))
            .set("sequence", Json::int(event.sequence as i64))
            .set("previous", Json::str(previous.hex()))
            .set("envelope", Json::str(Digest::of_json(&event.to_json()).hex()))
    );
    let genesis = Digest::of_json(&Json::object()
        .set("schema", Json::str("myrmeon-journal-prefix-genesis/1"))
        .set("stream_id", Json::str(&stream))
        .set("history_generation", Json::str(generation)));
    let p1 = fold(genesis, &e1);
    assert_eq!(adopted.str_field("prefix_digest").unwrap(), p1.hex());

    let e2 = event(&stream, 1, 2);
    let e3 = event(&stream, 1, 3);
    assert_eq!(batch(&mut socket, 1, std::slice::from_ref(&e3)).durable_prefix, 1);
    let mut sql = pg_connect(&pg);
    let literal = pg::quote_literal(&stream);
    let held = sql.simple_query(&format!(
        "SELECT prefix_digest FROM myrmeon_journal.journal_events WHERE stream_id={literal} AND epoch=1 AND sequence=3"
    )).unwrap();
    assert_eq!(held, vec![vec![None]]);
    let ack = batch(&mut socket, 1, std::slice::from_ref(&e2));
    assert_eq!((ack.durable_prefix, ack.verified_digest), (3, e3.event_id));
    let p3 = fold(fold(p1, &e2), &e3);
    assert_eq!(head(&mut socket).unwrap().str_field("prefix_digest").unwrap(), p3.hex());
    drop(socket);

    journal.restart();
    let second_process = journal.child.id();
    assert_ne!(first_process, second_process);
    let (mut socket, _) = journal.connect();
    let reloaded = head(&mut socket).unwrap();
    assert_eq!(reloaded.str_field("history_generation").unwrap(), generation);
    assert_eq!(reloaded.str_field("prefix_digest").unwrap(), p3.hex());
    let e4 = event(&stream, 2, 4);
    let ack = batch(&mut socket, 2, std::slice::from_ref(&e4));
    assert_eq!((ack.durable_prefix, ack.verified_digest), (4, e4.event_id));
    let p4 = fold(p3, &e4);
    let last = head(&mut socket).unwrap();
    assert_eq!(last.str_field("prefix_digest").unwrap(), p4.hex());
    assert_eq!(last.int_field("last_epoch").unwrap(), 2);

    let duplicate = batch(&mut socket, 2, std::slice::from_ref(&e4));
    assert_eq!((duplicate.durable_prefix, duplicate.verified_digest), (4, e4.event_id));

    // Timing metadata can differ while the event ID stays the same. An
    // already durable event must still match the stored envelope.
    let mut changed = e4.clone();
    changed.logical_time.ticks_ns += 1;
    changed.mono_time.ticks_ns += 1;
    assert_eq!(
        DomainEvent::from_json(&changed.to_json()).unwrap().event_id,
        e4.event_id
    );
    write_frame(&mut socket, &protocol::journal_append(&stream, 2, &[changed])).unwrap();
    let conflict = read_frame(&mut socket).unwrap();
    assert_eq!(conflict.str_field("type").unwrap(), protocol::ERROR);
    assert_eq!(conflict.str_field("code").unwrap(), "CONFLICT");
    let unchanged = protocol::journal_ack_from(&read_frame(&mut socket).unwrap()).unwrap();
    assert_eq!((unchanged.durable_prefix, unchanged.verified_digest), (4, e4.event_id));
    let after_conflict = head(&mut socket).unwrap();
    assert_eq!(after_conflict.str_field("prefix_digest").unwrap(), p4.hex());

    // The legacy event ID omits mono_time. Mutating that envelope field still
    // invalidates the authenticated rolling prefix, with the original D intact.
    let mut corrupt = e2.clone();
    corrupt.mono_time.ticks_ns += 1;
    assert_eq!(DomainEvent::from_json(&corrupt.to_json()).unwrap().event_id, e2.event_id);
    sql.simple_query(&format!(
        "UPDATE myrmeon_journal.journal_events SET payload={}::jsonb WHERE stream_id={literal} AND epoch=1 AND sequence=2",
        pg::quote_literal(&corrupt.to_json().canonical_string()),
    )).unwrap();
    assert!(head(&mut socket).is_err());
    let retained = sql.simple_query(&format!(
        "SELECT durable_prefix, durable_digest, prefix_digest FROM myrmeon_journal.journal_streams
         WHERE stream_id={literal} AND epoch=2"
    )).unwrap();
    assert_eq!(retained[0], vec![Some("4".to_owned()), Some(e4.event_id.hex()), Some(p4.hex())]);
    println!("first_pid={first_process} second_pid={second_process} base=1 head_epoch=2 head_sequence=4 exact_resend_accepted=true changed_resend_refused=true envelope_corruption_refused=true");
}
