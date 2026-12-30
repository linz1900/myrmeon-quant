//! Lose the client acknowledgement after each independent PostgreSQL commit.
//! The opening orders and delayed reports are synthetic. Journal runs in a child.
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

const TOKEN: &str = "rc3-disposable-journal";
const CHILD: &str = "MYRMEON_RC3_JOURNAL_CHILD";
const LANE: &str = "rc3-journal";
const CHILD_TEST: &str = "rc3_pg_attribution";
include!("../../rv5_paused_fills/guarded_journal.rs");
include!("../../rv5_paused_fills/journal_wire.rs");

fn read_back(config: &RecoveryConfig) -> Vec<DurableEpoch> {
    let mut pg = PgConnection::connect(&config.pg).unwrap();
    load_durable_epochs(&mut pg, &config.stream_id, None, 128).unwrap()
}

fn restore(books: &Books, epochs: &[DurableEpoch]) -> EconomicCore {
    let mut core = restart_generation::opening(books);
    replay_durable_epochs(epochs, &mut core).unwrap();
    core
}

#[test]
#[ignore = "requires a guarded disposable PostgreSQL cluster and Journal child"]
fn rc3_pg_attribution() {
    let (lane, pg) = disposable_lane();
    let file = lane.join("journal.json");
    let config = journal_config(&lane, pg).set("rolling_prefix", Json::Bool(true));
    run_journal_child(&file, &config);
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&file, &config).unwrap();
    let mut books = observe(&[MANUAL, B, A], &[], &[A, B]);
    let rt = &books.sim.rt;
    let stream = rt.journal.stream_id().to_owned();
    let recovery = RecoveryConfig::from_json(
        &config
            .set("stream_id", Json::str(&stream))
            .set("timeline", Json::str(rt.timeline.as_str())),
    )
    .unwrap();
    let ledger = rt.core().ledger().to_state_json();
    let mut expected = books.sim.recorded_appends.take().unwrap();
    let (mut writer, mut socket) = connect(&lane);
    let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
        .set("stream_id", Json::str(&stream))
        .set("last_epoch", Json::int(0))
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()));
    write_frame(&mut socket, &genesis).unwrap();
    assert_eq!(
        Pin::from_journal(&stream, &read_frame(&mut socket).unwrap())
            .unwrap()
            .admitted_sequence(),
        0
    );
    let mut prior = 0;
    for epoch in [1, 2] {
        let events: Vec<_> = expected
            .iter()
            .filter(|e| e.stream_epoch == epoch)
            .cloned()
            .collect();
        let end = events.last().unwrap();
        let batch = DurableEpoch {
            epoch,
            durable_prefix: end.sequence,
            durable_digest: end.event_id,
            events,
        };
        commit(&mut socket, &stream, &batch, prior);
        prior = batch.durable_prefix;
    }

    for (index, id) in [(0, A), (1, B)] {
        let epoch = 2 + index as u64;
        let mut core = restore(&books, &read_back(&recovery));
        core.set_stream_epoch(epoch);
        let mut ack = accepted_venue_report(&mut books.sim, &books.bids[index]);
        ack.venue_order_id = id.to_string();
        ack.provenance = myrmeon_core::oms::CONTROLLED_SPOT_PLACEMENT.into();
        ack.time.ticks_ns = books.bids_ms * 1_000_000;
        let mono = books.sim.rt.authority.now();
        let logical = books.sim.rt.visible_time(&mono, None);
        core.apply_report(&ack, &logical, &mono).unwrap();
        let events = core.drain_events();
        assert_eq!(events.len(), 1);
        let batch = DurableEpoch {
            epoch,
            durable_prefix: core.seq(),
            durable_digest: core.last_event_id().unwrap(),
            events,
        };
        commit(&mut socket, &stream, &batch, prior);
        expected.extend(batch.events);
        let verified = read_back(&recovery);
        let saved = verified.last().unwrap().events.last().unwrap();
        let proof = [VenueReport::from_json(saved.payload.get("report").unwrap()).unwrap()];
        assert_eq!(proof, [ack]);
        let mut core = restore(&books, &verified);
        assert_eq!(core.external_order_obligations().len(), 3 - index);
        let checkpoint = core.compact_recovery_image().unwrap();
        let mut scan = bids(&books, &[B, A, MANUAL], &[A, B]).scan;
        let at = core
            .last_spot_inventory()
            .unwrap()
            .int_field("observed_at_ms")
            .unwrap()
            + 1;
        scan.wallet = scan.wallet.set("updateTime", Json::int(at));
        scan.after = Some(scan.wallet.clone());
        scan.pages[0].observed_ms = at;
        assert!(core
            .reconcile_spot_placements(&scan, &proof, &logical, &mono)
            .unwrap());
        let action = core.drain_events();
        assert_eq!(action.len(), 1);
        assert_eq!(
            action[0].payload.str_field("schema"),
            Ok("myrmeon-spot-attribution/1")
        );
        prior = core.seq();
        let digest = core.semantic_digest();
        drop(core);
        write_frame(
            &mut socket,
            &protocol::journal_append(&stream, epoch, &action),
        )
        .unwrap();
        expected.extend(action);
        // Never read the ACK. An independent connection must see the exact
        // committed event before the Journal child is terminated.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let actual = read_back(&recovery);
            let end = actual.last().unwrap();
            if end.durable_prefix == prior {
                assert_eq!(end.durable_digest, expected.last().unwrap().event_id);
                break;
            }
            assert_eq!(end.durable_prefix, prior - 1);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(writer);
        drop(socket);
        std::fs::remove_file(lane.join("journal-ready.json")).unwrap();
        (writer, socket) = connect(&lane);
        let pin = Pin::from_journal(&stream, &head(&mut socket, &stream)).unwrap();
        assert_eq!(pin.anchor.position.sequence, prior);
        assert_eq!(
            pin.anchor.position.event_id,
            expected.last().unwrap().event_id
        );
        let epochs = read_back(&recovery);
        assert_eq!(
            epochs.iter().flat_map(|e| &e.events).collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        let mut tail = EconomicCore::from_recovery_image(checkpoint).unwrap();
        replay_durable_epochs(&epochs, &mut tail).unwrap();
        for mut recovered in [restore(&books, &epochs), tail] {
            assert_eq!(recovered.semantic_digest(), digest);
            recovered.set_stream_epoch(epoch + 1);
            assert!(!recovered
                .reconcile_spot_placements(&scan, &proof, &logical, &mono)
                .unwrap());
            assert!(recovered.drain_events().is_empty());
            assert_eq!(recovered.ledger().to_state_json(), ledger);
            assert_eq!(recovered.external_order_obligations().len(), 2 - index);
            assert!(recovered.external_order_obligations().any(|row| row
                .get("native_key")
                .unwrap()
                .str_field("native_id")
                == Ok("703")));
            let usdt = recovered
                .last_spot_inventory()
                .unwrap()
                .get("resources")
                .unwrap()
                .get("USDT")
                .unwrap();
            assert_eq!(
                usdt.str_field("effective_hold"),
                Ok(["40.04", "30.03"][index])
            );
            assert_eq!(usdt.get("usable"), Some(&Json::Null));
        }
        books.assert_receipts(None);
        eprintln!("RC3_COMMIT epoch={epoch} prefix={prior} order={id} ack_read=false replay=equal");
    }
    assert_eq!(read_back(&recovery).last().unwrap().durable_prefix, prior);
    eprintln!("LIVE_PG RC3 prefix={prior} restarts=2 new_writes=0 external=703");
}
