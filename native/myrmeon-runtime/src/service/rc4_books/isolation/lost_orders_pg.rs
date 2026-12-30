//! Read each committed empty-prefix observation back before accepting an ACK.
use super::*;
use crate::journal::{self, prefix::replay::Pin};
use crate::recovery::{load_durable_epochs, replay_durable_epochs, DurableEpoch, RecoveryConfig};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
    pg::PgConnection,
};
use std::{
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Instant,
};

const TOKEN: &str = "rv1-disposable-journal";
const CHILD: &str = "MYRMEON_RV1_JOURNAL_CHILD";
const LANE: &str = "rv1-journal";
const CHILD_TEST: &str = "rv1_pg_origins";
include!("../../rv5_paused_fills/guarded_journal.rs");
include!("../../rv5_paused_fills/journal_wire.rs");

fn read_back(config: &RecoveryConfig) -> Vec<DurableEpoch> {
    let mut pg = PgConnection::connect(&config.pg).unwrap();
    load_durable_epochs(&mut pg, &config.stream_id, None, 128).unwrap()
}

#[test]
#[ignore = "requires a guarded disposable PostgreSQL cluster and Journal child"]
fn rv1_pg_origins() {
    let (lane, pg) = disposable_lane();
    let file = lane.join("journal.json");
    let config = journal_config(&lane, pg);
    run_journal_child(&file, &config);
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&file, &config).unwrap();
    let (child, mut socket) = connect(&lane);
    let mut writer = Some(child);
    let mut completed = 0;
    run_case(true, false, |sim, opening, checkpoint, core, events| {
        let stream = sim.rt.journal.stream_id().to_owned();
        let recovery = RecoveryConfig::from_json(
            &config
                .clone()
                .set("stream_id", Json::str(&stream))
                .set("timeline", Json::str(sim.rt.timeline.as_str())),
        )
        .unwrap();
        if events.is_empty() {
            assert_eq!(completed, 0);
            let mut connection = PgConnection::connect(&recovery.pg).unwrap();
            let query = protocol::message(protocol::JOURNAL_STREAM_HEAD)
                .set("stream_id", Json::str(&stream))
                .set("verify_empty_spot_watermark", Json::Bool(true));
            write_frame(&mut socket, &query).unwrap();
            assert!(!crate::recovery::empty_spot::qualifies(
                &read_frame(&mut socket).unwrap(),
                1
            ));
            // Model only the verified predecessor. Never insert a placement,
            // fill or ownership record into the replacement Journal.
            connection.simple_query(&format!(
                "INSERT INTO myrmeon_journal.journal_streams (stream_id,epoch,durable_prefix,durable_digest,updated_at) VALUES ({},1,0,repeat('0',64),now())",
                myrmeon_platform::pg::quote_literal(&stream))).unwrap();
            write_frame(&mut socket, &query).unwrap();
            assert!(crate::recovery::empty_spot::qualifies(
                &read_frame(&mut socket).unwrap(),
                1
            ));
            println!("RV1_ZERO epoch=1 absent_rejected=true verified=true");
            return;
        }
        let [event] = events else {
            panic!("expected a single responsibility observation")
        };
        assert_eq!(event.sequence, completed + 1);
        let epoch = event.stream_epoch;
        if completed == 0 {
            write_frame(
                &mut socket,
                &protocol::journal_append(&stream, epoch, events),
            )
            .unwrap();
            let ack = protocol::journal_ack_from(&read_frame(&mut socket).unwrap()).unwrap();
            assert_eq!(ack.stream_id, stream);
            assert_eq!(ack.epoch, epoch);
            assert_eq!(ack.durable_prefix, event.sequence);
            assert_eq!(ack.verified_digest, event.event_id);
        } else {
            write_frame(
                &mut socket,
                &protocol::journal_append(&stream, epoch, events),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let actual = read_back(&recovery);
                let head = actual.last().unwrap();
                if head.durable_prefix == event.sequence {
                    assert_eq!(head.durable_digest, event.event_id);
                    break;
                }
                assert_eq!(head.durable_prefix, completed);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            // Kill the writer without consuming the socket ACK. The next
            // correction starts from the replacement child's verified head.
            drop(writer.take().unwrap());
            std::fs::remove_file(lane.join("journal-ready.json")).unwrap();
            let (replacement, channel) = connect(&lane);
            writer = Some(replacement);
            socket = channel;
            let verified = head(&mut socket, &stream);
            assert_eq!(verified.uint_field::<u64>("last_epoch"), Ok(epoch));
            assert_eq!(
                verified.uint_field::<u64>("durable_prefix"),
                Ok(event.sequence)
            );
            assert_eq!(
                verified.str_field("durable_digest"),
                Ok(event.event_id.hex().as_str())
            );
        }
        let epochs = read_back(&recovery);
        assert_eq!(epochs.last().unwrap().events.last(), Some(event));
        let mut full = opening.clone();
        replay_durable_epochs(&epochs, &mut full).unwrap();
        assert_eq!(full.semantic_digest(), core.semantic_digest());
        if completed > 0 {
            let mut tail =
                EconomicCore::from_recovery_image(checkpoint.compact_recovery_image().unwrap())
                    .unwrap();
            replay_durable_epochs(&epochs, &mut tail).unwrap();
            assert_eq!(tail.semantic_digest(), full.semantic_digest());
            let held = tail.controlled_spot_responsibilities().unwrap();
            let assigned = held
                .iter()
                .filter(|r| r.str_field("attribution") != Ok("EXTERNAL"))
                .count();
            assert_eq!(
                assigned,
                [0, 1, 2, 3, 3, 2, 1, 1, 0, 1, 1, 0, 2, 2, 2, 2, 2, 0][completed as usize]
            );
            assert_eq!(
                tail.controlled_spot_history().unwrap(),
                full.controlled_spot_history().unwrap()
            );
            if completed >= 4 {
                let rows = tail.controlled_spot_history().unwrap();
                assert_eq!(
                    rows.len(),
                    if completed >= 12 {
                        7
                    } else if completed >= 9 {
                        5
                    } else {
                        4
                    }
                );
                if completed >= 14 {
                    for (i, status, qty, book) in
                        [(5, "CANCELED", "0.06", "B"), (6, "EXPIRED", "0.02", "A")]
                    {
                        let row = rows[i].get("historical_order").unwrap();
                        assert_eq!(row.str_field("status"), Ok(status));
                        assert_eq!(row.str_field("executedQty"), Ok(qty));
                        assert_eq!(
                            rows[i].get("historical_owner").unwrap().str_field("book"),
                            Ok(book)
                        );
                    }
                    let buys = rows[5]
                        .get("historical_trades")
                        .unwrap()
                        .as_array()
                        .unwrap();
                    assert_eq!(buys.len(), 2);
                    assert_eq!(buys[0].bool_field("commissionPending"), Ok(completed < 16));
                    assert_eq!(
                        buys[0].str_field("commission"),
                        Ok(if completed < 16 { "0" } else { "0.00398" })
                    );
                }
                assert_eq!(
                    rows[0].get("historical_order").unwrap().str_field("status"),
                    Ok("FILLED")
                );
                assert_eq!(
                    rows[1].get("historical_order").unwrap().str_field("status"),
                    Ok("CANCELED")
                );
                assert_eq!(rows[2].str_field("attribution"), Ok("PERSONAL"));
                assert_eq!(rows[3].str_field("attribution"), Ok("EXTERNAL"));
                assert_eq!(held.len(), assigned + 1);
                if completed >= 7 {
                    batches::check(&tail, event.sequence);
                    batches::check(&full, event.sequence);
                }
                if completed == 6 {
                    check_posted(&tail, checkpoint);
                    check_posted(&full, checkpoint);
                }
                assert_eq!(
                    held.iter()
                        .any(|r| r.get("raw").unwrap().int_field("orderId") == Ok(702)),
                    completed == 4
                );
            }
            println!("RV1_COMMIT epoch={epoch} prefix={} assigned={assigned} ack_read=false replay=equal",event.sequence);
        }
        *core = full;
        completed += 1;
    });
    assert_eq!(completed, 18);
    println!("LIVE_PG RV1 prefix=18 restarts=17 new_writes=0 external=704 filled=701 canceled=702 trades=9001,9002,9003,9004,9005,9006,9007 retired=702 posted=701,703,705,706,707 partial_cancel=706 partial_expiry=707 A=28.06192/0.02 B=24.01402/0.06 fees=0.01808,0.00598,0.00999 personal=0.1 held=10.01");
}
