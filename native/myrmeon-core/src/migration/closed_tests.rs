fn stopped_copy_fixture(mode: Mode) -> (Fixture, Json, Json) {
    let mut f = fixture_in(mode, "binance");
    let opening = f.core.to_state_json();
    f.core
        .stop_for_command(
            "lane",
            "stop",
            "maintenance-upgrade-test",
            &f.logical,
            &f.mono,
        )
        .unwrap();
    let mut events = f.core.drain_events();
    let checkpoint = f.core.recovery_image().unwrap();
    let compact = f.core.compact_recovery_image().unwrap();
    let cut = ShutdownCut {
        scope: ScopeId::new("lane").unwrap(),
        writer_instance: Digest::of(b"writer"),
        shutdown_command: "drain".into(),
        stop_command: "stop".into(),
        gateway_facts: 2,
        venue_reports: 1,
        monitor_clients: vec![],
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
    };
    f.core
        .record_shutdown_boundary(&cut, &f.logical, &f.mono)
        .unwrap();
    events.extend(f.core.drain_events());
    let last = events.last().unwrap();
    let p = &last.payload;
    let mut stop = Json::object()
        .set("schema", Json::str("myrmeon-stop-revoke/1"))
        .set("type", Json::str("STOP"))
        .set("mode", Json::str("LIVE_CONTROLLED"))
        .set("account_id", Json::str("acct-sim"))
        .set("reason", Json::str("maintenance-upgrade-test"))
        .set("command_id", Json::str("stop"))
        .set("writer_state", Json::str("LANE_GATE_CLOSED"));
    for key in [
        "scope",
        "boot_namespace",
        "writer_epoch",
        "writer_instance_id",
        "risk_domain",
        "auth_generation",
        "economic_stop_sequence",
    ] {
        stop = stop.set(key, p.get(key).unwrap().clone());
    }
    let proof = Json::object()
        .set("command_id", Json::str("drain"))
        .set("phase", Json::str("SEALED"))
        .set("failure", Json::Null)
        .set("proof", Json::str("JOURNAL_BOUNDARY"))
        .set("stop_digest", Json::str(Digest::of_json(&stop).hex()))
        .set("sequence", Json::int(last.sequence as i64))
        .set("digest", Json::str(last.event_id.hex()))
        .set("obligation_count", Json::int(0))
        .set("writers_drained", Json::Bool(true))
        .set("reports_drained", Json::Bool(true))
        .set("gateway_facts", Json::int(2))
        .set("venue_reports", Json::int(1))
        .set("accepted_reports", Json::int(1));
    let report = Json::object()
        .set("schema", Json::str("myrmeon-lane-status/1"))
        .set("state", Json::str("EXITED"))
        .set("launch_id", Json::str("example"))
        .set("mode", Json::str("LIVE_CONTROLLED"))
        .set("scope", Json::str("lane"))
        .set("boot_namespace", Json::str(&f.mono.boot_namespace))
        .set("shutdown_reason", Json::str("RECONCILED_SHUTDOWN"))
        .set("shutdown_command_id", Json::str("drain"))
        .set("shutdown_active", Json::Bool(true))
        .set("shutdown_boundary", proof.clone());
    let mut frontiers = Json::object();
    for key in [
        "run_manifest",
        "commands",
        "worker",
        "external_delivery",
        "published_checkpoints",
        "authority",
    ] {
        frontiers = frontiers.set(key, Json::str(Digest::of(key.as_bytes()).hex()));
    }
    let source = Json::object()
        .set("schema", Json::str("myrmeon-closed-copy/1"))
        .set("opening", opening)
        .set("checkpoint", checkpoint)
        .set("end_state", Json::str(f.core.semantic_digest().hex()))
        .set(
            "events",
            Json::array(events.iter().map(DomainEvent::to_json).collect()),
        )
        .set("frontiers", frontiers.clone())
        .set("stop", stop)
        .set("supervisor", report.clone());
    (f, source, compact)
}

#[test]
fn m14_paper_close_cannot_pose_as_a_controlled_archive() {
    let (_, paper, _) = stopped_copy_fixture(Mode::Paper);
    let bytes = paper.canonical_bytes();
    assert!(crate::migration::verify_closed_copy(&bytes, Digest::of(&bytes)).is_err());
}

#[test]
fn m14_reopen_forward_copy_after_reservation_without_an_order() {
    use crate::migration::{checked_closed_copy, verify_closed_copy};
    let (mut f, original, _) = stopped_copy_fixture(Mode::LiveControlled);
    let old_pin = Digest::of_json(&original);
    let (_, old) = checked_closed_copy(&original.canonical_bytes(), old_pin).unwrap();
    let mut rows = original.get("events").unwrap().as_array().unwrap().to_vec();
    f.core.set_stream_epoch(f.core.stream_epoch() + 1);
    let request = ClientRangeRequest {
        opening_digest: Digest::of_json(original.get("opening").unwrap()),
        recovery_anchor: old_pin,
        session_id: Digest::of(b"second writer"),
        writer_epoch: f.core.stream_epoch(),
        stream_id: crate::multidomain::journal_stream_id(&f.core.config.descriptor.risk_domain),
        predecessor: Digest::ZERO,
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
        verified_upper_bound: Some(41),
        start: 41,
        end_exclusive: 64,
        format: ClientIdFormat::Decimal,
        slots: vec![],
    };
    let range = f.core.reserve_client_range(request, &f.logical, &f.mono).unwrap();
    rows.extend(f.core.drain_events().iter().map(DomainEvent::to_json));
    f.core.confirm_client_range(&range).unwrap();
    f.core.stop_for_command("lane", "stop-2", "emergency", &f.logical, &f.mono).unwrap();
    rows.extend(f.core.drain_events().iter().map(DomainEvent::to_json));
    let cut = ShutdownCut {
        scope: ScopeId::new("lane").unwrap(),
        writer_instance: Digest::of(b"next writer"),
        shutdown_command: "drain-2".into(),
        stop_command: "stop-2".into(),
        gateway_facts: 2,
        venue_reports: 1,
        monitor_clients: vec![],
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
    };
    f.core.record_shutdown_boundary(&cut, &f.logical, &f.mono).unwrap();
    let last = f.core.drain_events().pop().unwrap();
    rows.push(last.to_json());
    let mut stop = original.get("stop").unwrap().clone()
        .set("command_id", Json::str("stop-2"))
        .set("reason", Json::str("emergency"));
    for key in ["writer_epoch", "writer_instance_id", "economic_stop_sequence"] {
        stop = stop.set(key, last.payload.get(key).unwrap().clone());
    }
    let report = original.get("supervisor").unwrap();
    let proof = report.get("shutdown_boundary").unwrap().clone()
        .set("command_id", Json::str("drain-2"))
        .set("sequence", Json::int(last.sequence as i64))
        .set("digest", Json::str(last.event_id.hex()))
        .set("stop_digest", Json::str(Digest::of_json(&stop).hex()));
    let current = original.clone()
        .set("events", Json::array(rows))
        .set("stop", stop)
        .set("end_state", Json::str(f.core.semantic_digest().hex()))
        .set("supervisor", report.clone()
            .set("launch_id", Json::str("later"))
            .set("shutdown_command_id", Json::str("drain-2"))
            .set("shutdown_boundary", proof));
    let current_pin = Digest::of_json(&current);
    let (_, latest) = checked_closed_copy(&current.canonical_bytes(), current_pin).unwrap();
    let repaired = old.forward_closed_copy(&latest, current.clone()).unwrap();
    assert_eq!(Digest::of_json(&original), old_pin);
    assert_eq!(Digest::of_json(&current), current_pin);
    assert_eq!(repaired.get("events"), current.get("events"));
    assert!(latest.forward_closed_copy(&old, original).is_err());
    let raw = repaired.canonical_bytes();
    let verified = verify_closed_copy(&raw, Digest::of(&raw)).unwrap();
    assert!(!verified.bool_field("send_authority").unwrap());
    let image = repaired.get("checkpoint").unwrap();
    let reader = EconomicCore::from_recovery_image(image.clone()).unwrap();
    assert_eq!(reader.client_range_head(), Some(&range));
    assert_eq!(reader.next_client_ordinal(), 41);
    assert!(reader.at_shutdown_boundary());
    assert_eq!(reader.recovery_image().unwrap(), f.core.recovery_image().unwrap());
}

#[test]
fn closed_copy_requires_the_sealed_producer_cut_and_original_bytes() {
    use crate::migration::verify_closed_copy;
    let (f, source, compact) = stopped_copy_fixture(Mode::LiveControlled);
    let report = source.get("supervisor").unwrap().clone();
    let proof = report.get("shutdown_boundary").unwrap().clone();
    let frontiers = source.get("frontiers").unwrap().clone();
    let inspect = |row: &Json| {
        let bytes = row.canonical_bytes();
        verify_closed_copy(&bytes, Digest::of(&bytes))
    };
    let result = inspect(&source).unwrap();
    // A missing checkpoint can be regenerated from the exact retained
    // prefix. Compare its *end* image with the uninterrupted original.
    for (seq, image) in [
        (0, source.get("opening").unwrap().clone()),
        (1, source.get("checkpoint").unwrap().clone()),
        (1, compact),
        (2, f.core.compact_recovery_image().unwrap()),
    ] {
        let schema = image.str_field("schema").unwrap().to_string();
        let original = source.clone().set("checkpoint", image);
        let pin = Digest::of_json(&original);
        let missing = source.clone().set("checkpoint", Json::Null);
        let request = Json::object()
            .set("schema", Json::str("myrmeon-closed-copy-rebuild/1"))
            .set("copy", missing.clone())
            .set("checkpoint_sequence", Json::int(seq))
            .set("checkpoint_schema", Json::str(schema));
        let rebuild =
            |doc: &Json| crate::migration::rebuild_closed_copy(&doc.canonical_bytes(), pin);
        let repaired = rebuild(&request).unwrap();
        for (name, tail) in [("LF", "\n"), ("CRLF", "\r\n")] {
            let mut framed = original.canonical_bytes();
            framed.extend_from_slice(tail.as_bytes());
            let tagged = request.clone().set("line_ending", Json::str(name));
            assert!(rebuild(&tagged).is_err());
            let restored = crate::migration::rebuild_closed_copy(
                &tagged.canonical_bytes(),
                Digest::of(&framed),
            )
            .unwrap();
            assert_eq!(
                restored.get("verification"),
                Some(&verify_closed_copy(&framed, Digest::of(&framed)).unwrap())
            );
        }
        assert_eq!(repaired.bool_field("send_authority"), Ok(false));
        assert_eq!(
            repaired.get("verification"),
            Some(&inspect(&original).unwrap())
        );
        let proof = repaired.get("forward_comparison").unwrap();
        assert_eq!(
            proof.get("image"),
            Some(&f.core.compact_recovery_image().unwrap())
        );
        assert_eq!(proof.uint_field::<u64>("end_sequence").unwrap(), 2);
        assert_eq!(
            repaired
                .get("verification")
                .unwrap()
                .str_field("comparison")
                .unwrap(),
            Digest::of_json(proof).hex()
        );
        for wrong in [
            request.clone().set("copy", original),
            request
                .clone()
                .set("checkpoint_sequence", Json::int(seq + 1)),
            request
                .clone()
                .set("checkpoint_schema", Json::str("unknown")),
            request
                .clone()
                .set("copy", missing.clone().set("events", Json::array(vec![]))),
            request.clone().set(
                "copy",
                missing.set(
                    "frontiers",
                    frontiers
                        .clone()
                        .set("authority", Json::str(Digest::of(b"changed").hex())),
                ),
            ),
        ] {
            assert!(rebuild(&wrong).is_err());
        }
    }
    assert_eq!(result.bool_field("send_authority"), Ok(false));
    assert_eq!(result.str_field("event"), Ok(f.core.last_event_id().unwrap().hex().as_str()));
    assert!(result.get("image").is_none());
    let mut bytes = source.canonical_bytes();
    let original = Digest::of(&bytes);
    bytes.push(b'\n');
    assert!(verify_closed_copy(&bytes, original).is_err());
    for (key, value) in [
        ("phase", Json::str("DRAINING")),
        ("writers_drained", Json::Bool(false)),
        ("accepted_reports", Json::int(2)),
        ("sequence", Json::int(1)),
        ("proof", Json::str("LEGACY_DRAIN_NO_CLOSE_RECORD")),
        ("obligation_count", Json::int(1)),
        ("digest", Json::str(Digest::ZERO.hex())),
        ("failure", Json::str("LATE_REPORT")),
    ] {
        let bad = report
            .clone()
            .set("shutdown_boundary", proof.clone().set(key, value));
        assert!(
            inspect(&source.clone().set("supervisor", bad)).is_err(),
            "{key}"
        );
    }
    let changed = report.set("state", Json::str("SHUTDOWN_UNCONFIRMED"));
    assert!(inspect(&source.clone().set("supervisor", changed)).is_err());
    assert!(inspect(&source.clone().set(
        "frontiers",
        frontiers.set("worker", Json::str(Digest::ZERO.hex()))
    ))
    .is_err());
}
