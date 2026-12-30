#[test]
fn shutdown_stop_escalates_once_and_survives_replay_and_snapshot() {
    let mut f = fixture();
    let mut replay = f.core.clone();
    let first = f
        .core
        .stop_for_command(
            "lane",
            "upgrade",
            "maintenance-upgrade-first",
            &f.logical,
            &f.mono,
        )
        .unwrap();
    let emergency = f
        .core
        .stop_for_command("lane", "urgent", "emergency", &f.logical, &f.mono)
        .unwrap();
    assert_eq!(emergency, first + 1);
    assert_eq!(
        f.core
            .stop_for_command("lane", "urgent", "emergency", &f.logical, &f.mono),
        Ok(emergency)
    );
    let events = f.core.drain_events();
    assert_eq!(events.len(), 2);
    replay.replay_events(&events).unwrap();
    let mut snapshot = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    for core in [&mut f.core, &mut replay, &mut snapshot] {
        assert_eq!(core.active_stop_command_id(), Some("urgent"));
        assert_eq!(core.stop_sequence(), Some(emergency));
        for (scope, id, reason) in [
            ("lane", "upgrade", "maintenance-upgrade-first"),
            ("lane", "urgent", "other"),
            ("wrong", "urgent", "emergency"),
            ("lane", "new", "maintenance-upgrade-after"),
        ] {
            assert!(core
                .stop_for_command(scope, id, reason, &f.logical, &f.mono)
                .is_err());
        }
        assert!(core
            .end_personal_maintenance(&f.logical, &f.mono, None)
            .is_err());
        assert_eq!(core.stop_reason(), Some("emergency"));
        assert_eq!(core.pending_event_count(), 0);
    }
}

#[test]
fn shutdown_legacy_stop_replays_without_minting_command_authority() {
    let mut f = fixture();
    let mut replay = f.core.clone();
    f.core
        .stop("maintenance-upgrade-legacy", &f.logical, &f.mono)
        .unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert!(replay.active_stop_command_id().is_none());
    assert_eq!(replay.stop_reason(), Some("maintenance-upgrade-legacy"));
    replay
        .stop_for_command("lane", "emergency", "emergency", &f.logical, &f.mono)
        .unwrap();
    assert!(replay
        .end_personal_maintenance(&f.logical, &f.mono, None)
        .is_err());
}

include!("migration/closed_tests.rs");

#[test]
fn shutdown_boundary_replays_only_against_the_verified_prefix() {
    for mode in [Mode::Paper, Mode::LiveControlled] {
        verify_shutdown_boundary(mode);
    }
}

fn verify_shutdown_boundary(mode: Mode) {
    let mut f = fixture_in(mode, "binance");
    f.core
        .stop_for_command(
            "lane",
            "stop",
            "maintenance-upgrade-test",
            &f.logical,
            &f.mono,
        )
        .unwrap();
    let mut cut = ShutdownCut {
        scope: ScopeId::new("lane").unwrap(),
        writer_instance: Digest::of(b"writer"),
        shutdown_command: "drain".into(),
        stop_command: "stop".into(),
        gateway_facts: 0,
        venue_reports: 0,
        monitor_clients: vec![],
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
    };
    assert!(f
        .core
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .is_err());
    f.core.drain_events();
    let mut replay = f.core.clone();
    cut.durable_prefix -= 1;
    assert!(f
        .core
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .is_err());
    cut.durable_prefix += 1;
    cut.monitor_clients.push("foreign".into());
    assert!(f
        .core
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .is_err());
    cut.monitor_clients.clear();
    assert!(f
        .core
        .record_shutdown_boundary(&cut, &f.logical, &MonoTime::new("other", 0))
        .is_err());
    let mut stale = f.core.clone();
    stale.set_stream_epoch(stale.stream_epoch() + 1);
    assert!(stale
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .is_err());
    f.core
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .unwrap();
    let event = f.core.drain_events().pop().unwrap();
    let mut forged = event.clone();
    forged.payload = forged
        .payload
        .set("through_digest", Json::str(Digest::ZERO.hex()));
    forged.payload_digest = Digest::of_json(&forged.payload);
    forged.event_id = forged.compute_event_id();
    assert!(replay.replay_event(&forged).is_err());
    replay
        .replay_event(&DomainEvent::from_json(&event.to_json()).unwrap())
        .unwrap();
    assert_eq!(f.core.semantic_snapshot(), replay.semantic_snapshot());
    assert!(replay.at_shutdown_boundary());
    cut.durable_prefix = replay.seq();
    cut.durable_digest = replay.last_event_id().unwrap();
    assert!(replay
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .is_err());
    replay
        .stop_for_command("lane", "urgent", "emergency", &f.logical, &f.mono)
        .unwrap();
    assert!(!replay.at_shutdown_boundary());
}
