use super::*;
use crate::gateway::{
    FirstWrite, GatewayEvent, GatewayWriter, GatewayWriterConfig, VenueTransport,
};
use myrmeon_core::event::TransportKind;
use myrmeon_core::time::AuthorityClockHandle;
use std::sync::{mpsc, Arc};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    Zero,
    FirstUnobserved,
    Partial,
    NoReply,
}

struct Peer(Cut, mpsc::Sender<usize>);

impl VenueTransport for Peer {
    fn endpoint(&self) -> String {
        "in-memory".into()
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        first(&mut || {
            if self.0 == Cut::Zero {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            let bytes = if self.0 == Cut::NoReply {
                message.canonical_string().len()
            } else {
                1
            };
            self.1.send(bytes).unwrap();
            if self.0 == Cut::FirstUnobserved {
                panic!("simulated interruption before prefix length returned");
            }
            Ok(bytes)
        })?;
        if self.0 == Cut::Partial {
            return Err(std::io::ErrorKind::ConnectionReset.into());
        }
        Ok(())
    }
}

#[test]
fn w3_gateway_restart_without_receipt() {
    for cut in [Cut::Zero, Cut::FirstUnobserved, Cut::Partial, Cut::NoReply] {
        let mut live = core_fixture();
        let proposal = core_proposal(&live, 0, Side::Buy, "100", "1");
        let receipt = live
            .core
            .admit(
                &proposal,
                &live.logical,
                &live.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap();
        let order = receipt.order_refs[0].clone();
        let client = order.client_order_id.as_str().to_owned();
        let mut events = live.core.drain_events();
        let installed = events.len();
        let (tx, rx) = mpsc::channel();
        let (peer, bytes) = mpsc::channel();
        let mut config = GatewayWriterConfig::new("w3", Mode::Paper, "acct-sim", "in-memory");
        config.initial_auth_generation = order.auth_generation;
        let mut writer = GatewayWriter::spawn(
            config,
            Arc::new(Peer(cut, peer)),
            AuthorityClockHandle::new("boot-test"),
            Box::new(move |event| tx.send(event).unwrap()),
        );
        assert!(writer.submit(order.clone(), 0));
        writer.shutdown();
        let mut kinds = vec![];
        let mut failed = false;
        for event in rx.try_iter() {
            match event {
                GatewayEvent::Fact(fact) => {
                    kinds.push(fact.kind);
                    live.core
                        .install_transport_fact(&fact, &live.logical, &live.mono)
                        .unwrap();
                }
                GatewayEvent::RefusedCancelOpen(_) => panic!("unexpected cancellation proof"),
                GatewayEvent::TransportError(_) => failed = true,
            }
        }
        let seen: Vec<_> = bytes.try_iter().collect();
        println!("W3 {cut:?} client={client} peer_bytes={seen:?} facts={kinds:?}");
        assert_eq!(failed, cut == Cut::FirstUnobserved);
        assert_eq!(
            writer.send_started_count(),
            u64::from(matches!(cut, Cut::Partial | Cut::NoReply))
        );
        use TransportKind::*;
        match cut {
            Cut::Zero => {
                assert!(seen.is_empty());
                assert_eq!(kinds, [ProvenNotSent]);
            }
            Cut::FirstUnobserved | Cut::Partial => {
                assert_eq!(seen, [1]);
                assert_eq!(kinds, [WriterStarted, PossiblySent]);
            }
            Cut::NoReply => {
                assert_eq!(seen.len(), 1);
                assert!(seen[0] > 1);
                assert_eq!(kinds, [WriterStarted, HandedOff]);
            }
        }
        events.extend(live.core.drain_events());
        // Crash before any transport event becomes durable, between facts, or after handoff.
        for end in installed..=events.len() {
            if cut == Cut::Zero && end != events.len() {
                continue;
            }
            let decoded = events[..end]
                .iter()
                .map(|e| {
                    DomainEvent::from_json(&Json::parse(&e.to_json().canonical_string()).unwrap())
                        .unwrap()
                })
                .collect();
            let mut fresh = core_fixture();
            let replay =
                replay_durable_epochs(&captured_core_epochs(decoded), &mut fresh.core).unwrap();
            if end == events.len() {
                assert_eq!(replay.semantic_digest, live.core.semantic_digest());
            }
            if cut == Cut::Zero {
                assert!(fresh.core.open_client_order_ids().is_empty());
                continue;
            }
            assert_eq!(fresh.core.open_client_order_ids(), [client.clone()]);
            let dir = temp_dir("w3-recovery");
            let tape = dir.join("peer.jsonl");
            drop(DurableLog::open(&tape).unwrap());
            let missing =
                reconcile_venue_tape(&mut fresh.core, &tape, &fresh.timeline, "restart", 2000, 0)
                    .unwrap();
            assert!(!missing.complete);
            assert_eq!(fresh.core.open_client_order_ids(), [client.clone()]);
            let trade = tape_payload(&client, "w3-fill", "1", "100", "0.1");
            DurableLog::open(&tape)
                .unwrap()
                .append(&trade, true)
                .unwrap();
            let found =
                reconcile_venue_tape(&mut fresh.core, &tape, &fresh.timeline, "restart", 3000, 0)
                    .unwrap();
            assert!(found.complete, "{found:?}");
            assert_eq!(found.installed_fills, ["w3-fill"]);
            assert!(fresh.core.open_client_order_ids().is_empty());
            let before = fresh.core.semantic_digest();
            let duplicate =
                reconcile_venue_tape(&mut fresh.core, &tape, &fresh.timeline, "restart", 4000, 0)
                    .unwrap();
            assert!(duplicate.installed_fills.is_empty());
            assert_eq!(before, fresh.core.semantic_digest());
            println!("W3 prefix={end} missing_gate=false late_fill=1 duplicate=0");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn w3_legacy_events_rejected_before_replay_and_current_retry_is_idempotent() {
    let (expected, _, events, _, _) = live_core_session();
    let old = events[0].to_json().set("schema", Json::str("myrmeon-domain-event/1"));
    assert!(DomainEvent::from_json(&old).unwrap_err().to_string().contains("REINITIALIZE_REQUIRED"));
    let unknown = old.set("schema", Json::str("myrmeon-domain-event/999"));
    assert!(DomainEvent::from_json(&unknown).is_err());
    let events = events.iter().map(|e| DomainEvent::from_json(&e.to_json()).unwrap()).collect();
    let epochs = captured_core_epochs(events);
    let mut fresh = core_fixture();
    for _ in 0..2 {
        let replay = replay_durable_epochs(&epochs, &mut fresh.core).unwrap();
        assert_eq!(replay.semantic_digest, expected);
    }
}
