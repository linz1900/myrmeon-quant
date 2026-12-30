use super::*;
use myrmeon_core::core::{
    cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig, HistoricalOrderReader,
    LocalNotSentReason,
};
use myrmeon_core::event::Action;
use myrmeon_core::ids::{AssetId, ChannelId, DecisionSlot, Product, Side};
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use myrmeon_core::{
    Bps, Cash, DecisionKey, InstrumentId, LogicalRunId, Mode, Price, Qty, ScopeId, StrategyId,
    TriggerKey, VenueId,
};
use std::sync::Arc;

struct Reader(PgConfig, String);

impl std::fmt::Debug for Reader {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("PG archive fixture reader")
            .field("stream", &self.1)
            .finish()
    }
}

impl Reader {
    fn lookup(&self, key: ArchivedOrderKey<'_>) -> Result<(String, OrderEntry)> {
        let mut pg = PgConnection::connect(&self.0)
            .map_err(|error| identity_pg_error("fixture archive read", error))?;
        archived_order(&mut pg, &self.1, key)?.ok_or_else(invalid)
    }
}

impl HistoricalOrderReader for Reader {
    fn by_id(&self, id: LogicalOrderId) -> Result<(String, OrderEntry)> {
        self.lookup(ArchivedOrderKey::Order(id))
    }
    fn by_client(&self, client: &str) -> Result<(String, OrderEntry)> {
        self.lookup(ArchivedOrderKey::Client(client))
    }
}

#[test]
#[ignore = "requires an explicitly configured disposable PostgreSQL database"]
fn round9_final_pg_order_archive_lookup_rehydrates_only_with_durable_evidence() {
    archive_publication(false);
}

#[test]
#[ignore = "requires an explicitly configured disposable PostgreSQL database"]
fn round9_final_pg_order_archive_rejects_pointer_rollback_during_catchup() {
    archive_publication(true);
}

fn archive_publication(rollback: bool) {
    let get = |name| std::env::var(name).expect("configure isolated MYRMEON_TEST_PG database");
    let config = PgConfig {
        host: get("MYRMEON_TEST_PG_HOST"),
        port: get("MYRMEON_TEST_PG_PORT").parse().unwrap(),
        user: get("MYRMEON_TEST_PG_USER"),
        password: get("MYRMEON_TEST_PG_PASSWORD"),
        database: get("MYRMEON_TEST_PG_DATABASE"),
        application_name: "r9-order-archive".into(),
        connect_timeout_ms: 5_000,
    };
    let mut pg = PgConnection::connect(&config).unwrap();
    ensure_schema(&mut pg).unwrap();
    ensure_identity_schema(&mut pg).unwrap();
    prefix::ensure_schema(&mut pg).unwrap();
    let domain = format!(
        "r9-archive-{}-{}",
        std::process::id(),
        crate::jsonutil::now_ns()
    );
    let stream = format!("domain:{domain}");
    let logical_run = LogicalRunId::new("archive-run").unwrap();
    let timeline = TimelineId::new("archive-timeline").unwrap();
    let strategy = StrategyId::new("archive-strategy").unwrap();
    let logical = LogicalTime::new(timeline.clone(), 1_000);
    let mono = MonoTime::new("archive-boot", 1_000);
    let quote = AssetId::new("USDT").unwrap();
    let cash = Cash::parse("10000").unwrap();
    let mut core = EconomicCore::new(
        EconomicCoreConfig {
            descriptor: descriptor_for(
                "archive-domain",
                &domain,
                Mode::Paper,
                "sim",
                "archive-account",
                "BTCUSDT",
                Product::Spot,
                &["BTC", "USDT"],
            )
            .unwrap(),
            base: AssetId::new("BTC").unwrap(),
            quote: quote.clone(),
            fee_bps: Bps(10),
            limits: RiskLimits {
                max_order_notional: cash,
                min_order_notional: Cash::parse("1").unwrap(),
                max_in_flight_notional: cash,
                max_open_orders: 8,
                max_position_notional: Cash::ZERO,
                max_account_position_notional: Cash::ZERO,
                price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
            },
            capital: CapitalAuthorization::fixed(cash),
            client_namespace: "archive.run".into(),
            logical_run: logical_run.clone(),
            next_client_ordinal: 1,
            order_deadline_ns: 5_000_000_000,
            risk_contract_version: "risk/1".into(),
        },
        timeline.clone(),
    )
    .unwrap();
    core.install_balance(&quote, cash).unwrap();
    core.allocate(&strategy, &quote, cash).unwrap();
    let opening = core.clone();
    let price = Price::parse("100").unwrap();
    let trigger = TriggerKey {
        mode: Mode::Paper,
        logical_run: logical_run.clone(),
        scope: ScopeId::new("sim-BTCUSDT").unwrap(),
        schedule_digest: Digest::of(b"archive schedule"),
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: "trade:archive".into(),
    };
    let proposal = proposal_for(
        DecisionKey {
            strategy_id: strategy.clone(),
            strategy_version: "1".into(),
            trigger_digest: trigger.digest(),
            predecessor_revision: 0,
            decision_slot: DecisionSlot(0),
        },
        trigger,
        cut_ref("sim-BTCUSDT", 1, &timeline).unwrap(),
        strategy,
        logical_run,
        1,
        0,
        vec![Action::PlaceIoc {
            venue: VenueId::new("sim").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price,
            qty: Qty::parse("1").unwrap(),
        }],
    );
    let receipt = core.admit(&proposal, &logical, &mono, Some(price)).unwrap();
    let id = receipt.order_refs[0].logical_order_id;
    let client = receipt.order_refs[0].client_order_id.as_str();
    core.install_local_not_sent(
        &id,
        LocalNotSentReason::WriterQueueFull,
        &Json::object(),
        &logical,
        &mono,
    )
    .unwrap();
    let original = core.order(&id).unwrap().clone();
    let events = core.drain_events();
    let terminal = events.last().unwrap();
    assert_eq!(terminal.sequence, 4);
    let identity = IdentityIndexConfig {
        enabled: true,
        required_version: IDENTITY_INDEX_VERSION,
    };
    let loaded = load_stream(&mut pg, &stream, 1, &identity)
        .unwrap()
        .unwrap();
    let state = persist_batch(
        &mut pg,
        &stream,
        1,
        &events,
        terminal.sequence,
        &terminal.event_id,
        Some((&identity, loaded.identity.as_ref().unwrap())),
    )
    .unwrap()
    .unwrap();
    let witness = std::env::temp_dir().join(&domain);
    std::fs::create_dir_all(&witness).unwrap();
    let chain = prefix::admit(
        &mut pg,
        &witness,
        &stream,
        prefix::Head {
            epoch: 1,
            sequence: terminal.sequence,
            event_id: terminal.event_id,
        },
    )
    .unwrap();
    let pin = prefix::replay::Pin::from_journal(
        &stream,
        &chain.describe(
            &stream,
            Json::object()
                .set("stream_id", Json::str(&stream))
                .set("durable_prefix", Json::int(terminal.sequence as i64))
                .set("durable_digest", Json::str(terminal.event_id.hex())),
        ),
    )
    .unwrap();
    let store = crate::economic_checkpoint::Store::new(
        crate::recovery::RecoveryConfig {
            pg: config.clone(),
            stream_id: stream.clone(),
            replay_through_epoch: None,
            venue_tape: None,
            timeline: timeline.as_str().into(),
            boot_file: witness.join("boot"),
            max_events: 64,
        },
        pin,
        crate::economic_checkpoint::Options::parse(Some(
            &Json::object().set(
                "economic_checkpoint",
                Json::object()
                    .set("enabled", Json::Bool(true))
                    .set("require_identity_index", Json::Bool(true))
                    .set("interval_ms", Json::int(3_600_000)).set("cycle_events", Json::int(1))
                    .set("eviction", Json::object().set("enabled", Json::Bool(true))
                        .set("min_terminal_age_ns", Json::int(0)).set("min_checkpoint_generations", Json::int(1))
                        .set("max_orders_per_batch", Json::int(1)).set("max_bytes_per_batch", Json::int(65536))
                        .set("max_work_ns", Json::int(1_000_000))),
            ),
        ))
        .unwrap()
        .unwrap(),
        witness.join("service.status"),
        &opening,
    )
    .unwrap();
    store.recover(&opening).unwrap();
    let publisher = store.spawn(opening.clone()).unwrap();
    let (_, mut batch) = publisher.take_retirement_batch().unwrap();
    assert_eq!(batch.len(), 1);
    let proof = batch.pop().unwrap();
    let installed = std::fs::read(witness.join("service.economic-checkpoint.0.json")).unwrap();
    assert_eq!(proof.str_field("slot_digest").unwrap(), Digest::of(&installed).hex());
    assert!(proof.uint_field::<usize>("retirement_bytes").unwrap() > original.to_state_json().canonical_bytes().len());
    assert!(publisher.take_retirement_batch().is_none());
    let reader = Arc::new(Reader(config, stream.clone()));
    core.set_historical_order_reader(reader.clone());
    assert!(core.archive_local_unsent(&proof, &logical, &mono).unwrap());
    assert_eq!(core.archived_order_count(), 1);
    assert!(core.order(&id).is_none());
    let archive = core.drain_events().pop().unwrap();
    let next = chain.extend(&stream, 1, terminal.sequence, terminal.event_id, [&archive]);
    let state = persist_batch_with_prefix(
        &mut pg,
        &stream,
        1,
        std::slice::from_ref(&archive),
        archive.sequence,
        &archive.event_id,
        Some((&identity, &state)),
        Some(&next),
    )
    .unwrap()
    .unwrap();
    core.release_durable_archives(archive.sequence);
    assert_eq!(
        reader.by_id(id).unwrap(),
        (receipt.decision_key.clone(), original.clone())
    );
    assert_eq!(
        reader.by_client(client).unwrap(),
        (receipt.decision_key.clone(), original.clone())
    );
    assert!(was_order_archived(&mut pg, &stream, id).unwrap());

    // Recommitting the same archive payload at a new sequence is not an ACK retry.
    let duplicate = DomainEvent::issue(
        archive.domain_id.clone(),
        1,
        archive.sequence + 1,
        archive.event_type,
        archive.payload.clone(),
        archive.order_ref,
        None,
        None,
        archive.strategy_instance.clone(),
        archive.logical_run.clone(),
        archive.auth_generation,
        archive.financial_revision,
        Vec::new(),
        logical.clone(),
        mono.clone(),
        "economic-core",
    );
    let duplicate_chain =
        next.0
            .extend(&stream, 1, archive.sequence, archive.event_id, [&duplicate]);
    assert!(persist_batch_with_prefix(
        &mut pg,
        &stream,
        1,
        std::slice::from_ref(&duplicate),
        duplicate.sequence,
        &duplicate.event_id,
        Some((&identity, &state)),
        Some(&duplicate_chain)
    )
    .is_err());
    assert_eq!(
        read_identity_coverage_row(&mut pg, &stream)
            .unwrap()
            .unwrap(),
        state
    );

    let literal = pg::quote_literal(&stream);
    pg.simple_query(&format!(
        "DELETE FROM myrmeon_journal.identity_rows WHERE stream_id={literal} AND class='ARCHIVED_CLIENT'"
    ))
    .unwrap();
    assert!(reader.by_id(id).is_err() && reader.by_client(client).is_err());
    assert!(core
        .ensure_historical_client(client, &logical, &mono)
        .is_err());
    assert!(core.order(&id).is_none() && core.drain_events().is_empty());
    rebuild_identity_index(&mut pg, &identity, &stream).unwrap();
    pg.simple_query(&format!("UPDATE myrmeon_journal.identity_rows SET order_ref={} WHERE stream_id={literal} AND class='ARCHIVED_ORDER'",
        pg::quote_literal(&Digest::ZERO.hex()))).unwrap();
    assert!(reader.by_client(client).is_err());
    let state = rebuild_identity_index(&mut pg, &identity, &stream).unwrap();

    core.ensure_historical_client(client, &logical, &mono)
        .unwrap();
    assert_eq!(core.order(&id), Some(&original));
    assert_eq!(core.archived_order_count(), 0);
    let rehydrated = core.drain_events().pop().unwrap();
    let final_chain = next.0.extend(
        &stream,
        1,
        archive.sequence,
        archive.event_id,
        [&rehydrated],
    );
    persist_batch_with_prefix(
        &mut pg,
        &stream,
        1,
        std::slice::from_ref(&rehydrated),
        rehydrated.sequence,
        &rehydrated.event_id,
        Some((&identity, &state)),
        Some(&final_chain),
    )
    .unwrap()
    .unwrap();
    assert!(reader
        .by_id(id)
        .unwrap_err()
        .to_string()
        .contains("already rehydrated"));
    assert!(was_order_archived(&mut pg, &stream, id).unwrap());
    core.ensure_historical_client(client, &logical, &mono)
        .unwrap();
    assert!(core.drain_events().is_empty());
    let rows = pg
        .simple_query(&format!(
            "SELECT COUNT(*) FROM myrmeon_journal.journal_events WHERE stream_id={literal}"
        ))
        .unwrap();
    assert_eq!(rows[0][0].as_deref(), Some("6"));
    let ack = myrmeon_core::event::JournalAck {
        session_id: "isolated-publisher".into(), stream_id: stream.clone(), epoch: 1,
        received_prefix: rehydrated.sequence, durable_prefix: rehydrated.sequence, verified_digest: rehydrated.event_id,
    };
    let confirmed = final_chain.0.describe_ack(crate::protocol::journal_ack_message(&ack));
    // A pair of individually admissible events exceeds the total byte budget.
    // Compare unpublished progress against the real Journal ACK, and prove both
    // a one-event overflow and an incomplete restore remain hard failures.
    let byte_cap = archive.to_json().canonical_bytes().len().max(rehydrated.to_json().canonical_bytes().len());
    let reply = final_chain.0.describe(&stream, Json::object().set("stream_id", Json::str(&stream))
        .set("durable_prefix", Json::int(ack.durable_prefix as i64)).set("durable_digest", Json::str(ack.verified_digest.hex())));
    let goal = prefix::replay::Pin::from_journal(&stream, &reply).unwrap();
    assert_eq!(Some(&goal.anchor.to_json()), confirmed.get("journal_prefix_anchor"));
    let read = |pg: &mut PgConnection, before, required, private: bool, bytes| {
        pg.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").unwrap();
        let mut seqs = Vec::new();
        let r = prefix::replay::visit(pg, &stream, goal.admission, (!private).then_some(goal),
            Some(before), required, Some(goal.anchor), prefix::replay::Limits {
                private_publisher: private, events: 2, canonical_bytes: bytes,
            }, |page| { seqs.extend(page.iter().map(|e| e.sequence)); Ok(()) });
        pg.simple_query("ROLLBACK").unwrap();
        r.map(|range| (range.anchor, seqs))
    };
    assert!(read(&mut pg, pin.anchor, Some(goal.anchor), true, 1).is_err());
    assert!(read(&mut pg, pin.anchor, Some(goal.anchor), false, byte_cap).is_err());
    let (partial, seqs) = read(&mut pg, pin.anchor, Some(goal.anchor), true, byte_cap).unwrap();
    assert_eq!(seqs, vec![archive.sequence]);
    assert_eq!(partial.position.event_id, archive.event_id);
    let (complete, seqs) = read(&mut pg, partial, Some(goal.anchor), true, byte_cap).unwrap();
    assert_eq!(seqs, vec![rehydrated.sequence]);
    assert_eq!(complete, goal.anchor);
    eprintln!("publisher byte_cap={byte_cap} private_through={} exact_confirmation={}", partial.position.sequence, complete.position.sequence);
    publisher.note_durable(&confirmed, &ack, ack.durable_prefix);
    let wait = |expected: &str| {
        publisher.wake();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let status = publisher.status();
            if status.str_field("state") == Ok(expected) { return status; }
            assert!(std::time::Instant::now() < deadline, "publisher did not reach {expected}: {status:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let staged=wait("CATCHING_UP");
    assert_eq!(staged.int_field("staged_sequence"),Ok(5));
    let pointer_path=witness.join("service.economic-checkpoint.current.json");
    let current = || crate::jsonutil::load(&pointer_path).unwrap().get("current").unwrap().clone();
    assert_eq!(current().int_field("generation"),Ok(1), "private partial replay cannot install a generation");
    let original = std::fs::read(&pointer_path).unwrap();
    if rollback {
        // Replace with a correctly sealed, same-scope generation-zero pointer.
        let mut empty = crate::jsonutil::load(&pointer_path).unwrap();
        let Json::Object(fields) = &mut empty else { unreachable!() };
        fields.remove("seal");
        empty = empty.set("current", Json::Null);
        let digest = Digest::of_json(&empty);
        let replacement = empty.set("seal", Json::str(digest.hex()));
        crate::jsonutil::save_durable(&pointer_path, &replacement).unwrap();
        wait("FAILED");
        assert_eq!(std::fs::read(&pointer_path).unwrap(), replacement.canonical_bytes());
        assert_eq!(std::fs::read(witness.join("service.economic-checkpoint.0.json")).unwrap(), installed);
        assert!(!witness.join("service.economic-checkpoint.1.json").exists());
        assert!(publisher.take_retirement_batch().is_none());
        eprintln!("rollback refused before slot write, staged=5 target=6");
        return;
    }
    let published=wait("PUBLISHED");
    assert_eq!(current().int_field("generation"),Ok(2));
    assert_eq!(published.int_field("events"),Ok(2));
    assert_eq!(current().get("anchor"),confirmed.get("journal_prefix_anchor"));
    assert!(publisher.take_retirement_batch().is_none(), "a positively rehydrated order cannot be retired twice");
    crate::jsonutil::save_bytes_durable(&pointer_path, &original).unwrap();
    wait("FAILED");
    assert_eq!(std::fs::read(&pointer_path).unwrap(), original);
    eprintln!("published pointer rollback rejected on next wake");
    eprintln!("publisher cycle_events=1 private_staged=5 installed_generation_during_stage=1 verified_goal=6 published_generation=2");
    eprintln!(
        "archive_stream={stream} journal_rows=6 archived_at={} rehydrated_at={} retained_orders=1",
        archive.sequence, rehydrated.sequence
    );
}

include!("journal_archive_restart_pg_tests.rs");
