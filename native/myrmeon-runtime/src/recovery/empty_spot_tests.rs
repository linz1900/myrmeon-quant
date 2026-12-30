use super::empty_spot::{native_inputs_only, verified_zero, writer_matches};
use super::*;

#[test]
fn b1_empty_spot_rejects_another_writer_or_approval() {
    let approval = |grant| {
        Digest::of_json(&Json::object().set(
            "execution_authorizations",
            Json::array(vec![Json::str(grant)]),
        ))
        .hex()
    };
    let original = approval("original");
    let owner = Json::object()
        .set("writer", Json::str("gw-42-e1-500"))
        .set("controlled_spot_config", Json::str(&original));
    let epoch = Json::object().set("epoch", Json::int(1));
    let pinned = empty_spot::bind_owner(epoch.clone(), &owner);
    assert_ne!(pinned, epoch);
    for other in ["gw-43-e1-500", "gw-42-e1-501"] {
        let substituted = owner.clone().set("writer", Json::str(other));
        assert!(writer_matches(&substituted, 1, Some(&original)));
        assert_ne!(pinned, empty_spot::bind_owner(epoch.clone(), &substituted));
    }
    assert!(writer_matches(&owner, 1, Some(&original)));
    assert!(!writer_matches(&owner, 1, None));
    assert!(!writer_matches(&owner, 2, Some(&original)));
    assert!(!writer_matches(&owner, 1, Some(&approval("successor"))));
    assert!(!writer_matches(
        &Json::object().set("writer", Json::str("gw-42-e1-500")),
        1,
        Some(&original)
    ));
    for id in [
        "",
        " ",
        "writer",
        "gw-0-e1-500",
        "gw-42-e1-0",
        "gw-42-e1-500-x",
    ] {
        assert!(!writer_matches(
            &owner.clone().set("writer", Json::str(id)),
            1,
            Some(&original)
        ));
    }
}

#[test]
fn b1_empty_spot_preserves_pinned_or_external_evidence() {
    let dir = temp_dir("empty-spot-inputs");
    let path = dir.join("witness.json");
    let tape = dir.join("tape.jsonl");
    let mut config = reconciliation_config(1, Some(tape.clone()), dir.join("boot"));
    let block = Json::object().set("account_witness", Json::str(path.to_str().unwrap()));
    let witness = WitnessFile::configured(&block).unwrap();
    assert!(native_inputs_only(&config, witness));
    let pinned = block.clone().set(
        "account_witness_sha256",
        Json::str(Digest::of(b"pinned").hex()),
    );
    assert!(!native_inputs_only(
        &config,
        WitnessFile::configured(&pinned).unwrap()
    ));
    config.replay_through_epoch = Some(1);
    assert!(!native_inputs_only(&config, witness));
    config.replay_through_epoch = None;
    std::fs::write(&path, b"{}").unwrap();
    assert!(!native_inputs_only(&config, witness));
    std::fs::write(&tape, b"").unwrap();
    assert!(!native_inputs_only(&config, None));
    std::fs::remove_dir_all(dir).unwrap();
}

// The PG layer checks the envelope and predecessor. Core separately tests the
// economic meaning of a complete /3 document. Leave no rows after this test.
#[test]
#[ignore = "requires the disposable loopback PostgreSQL harness"]
fn b1_pg_empty_spot_predecessor() {
    let config = live_pg_config().expect("disposable database");
    assert_eq!(config.host, "127.0.0.1");
    assert_eq!(config.user, "fixture");
    assert_eq!(config.database, "interval_test");
    let mut pg = PgConnection::connect(&config).unwrap();
    crate::journal::ensure_schema(&mut pg).unwrap();
    let stream = format!(
        "b1-empty-{}-{}",
        std::process::id(),
        crate::jsonutil::now_ns()
    );
    let quoted = pg::quote_literal(&stream);
    let watermark = |epoch, seq, digest: Digest| {
        format!(
        "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) VALUES ({quoted},{epoch},{seq},'{}')", digest.hex())
    };
    let event = |epoch| {
        issue_event(
            1,
            epoch,
            DomainEventType::RecoveryObserved,
            Json::object()
                .set("schema", Json::str("myrmeon-spot-unranged-inventory/3"))
                .set("previous_writer_epoch", Json::int(1)),
            None,
        )
    };
    let insert = |e: &DomainEvent| {
        format!(
        "INSERT INTO myrmeon_journal.journal_events (stream_id,epoch,sequence,event_id,event_type,payload,logical_run,auth_generation,financial_revision)
         VALUES ({quoted},{},1,'{}','{}',{}::jsonb,'{}',{},{})", e.stream_epoch, e.event_id.hex(), e.event_type.as_str(),
        pg::quote_literal(&e.to_json().canonical_string()), e.logical_run.as_str(), e.auth_generation, e.financial_revision)
    };
    pg.simple_query("BEGIN").unwrap();
    assert!(!verified_zero(&mut pg, &stream, 1).unwrap());
    pg.simple_query("SAVEPOINT pristine").unwrap();
    pg.simple_query(&watermark(1, 0, Digest::of(b"wrong")))
        .unwrap();
    assert!(!verified_zero(&mut pg, &stream, 1).unwrap());
    pg.simple_query("ROLLBACK TO pristine").unwrap();
    let first = event(2);
    pg.simple_query(&insert(&first)).unwrap();
    pg.simple_query(&watermark(2, 1, first.event_id)).unwrap();
    let read = |pg: &mut PgConnection| load_durable_epochs(pg, &stream, None, 1);
    assert!(read(&mut pg)
        .unwrap_err()
        .to_string()
        .contains("missing empty Spot predecessor"));
    pg.simple_query("ROLLBACK TO pristine").unwrap();
    pg.simple_query(&watermark(1, 0, Digest::ZERO)).unwrap();
    assert!(verified_zero(&mut pg, &stream, 1).unwrap());
    assert!(!verified_zero(&mut pg, &stream, 2).unwrap());
    pg.simple_query("SAVEPOINT prior").unwrap();
    pg.simple_query(&watermark(2, 0, Digest::ZERO)).unwrap();
    assert!(!verified_zero(&mut pg, &stream, 1).unwrap());
    pg.simple_query("ROLLBACK TO prior").unwrap();
    pg.simple_query(&insert(&first)).unwrap();
    pg.simple_query(&watermark(2, 1, first.event_id)).unwrap();
    assert!(!verified_zero(&mut pg, &stream, 1).unwrap());
    assert_eq!(read(&mut pg).unwrap()[0].events, vec![first]);
    pg.simple_query(&insert(&event(1))).unwrap();
    assert!(read(&mut pg)
        .unwrap_err()
        .to_string()
        .contains("missing empty Spot predecessor"));
    pg.simple_query("ROLLBACK").unwrap();
    eprintln!("LIVE_PG B1 empty Spot predecessor verified. Absent, corrupt, advanced and stray rows rejected.");
}
