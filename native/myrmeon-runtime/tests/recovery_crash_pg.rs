//! Real-PostgreSQL crash/recovery integration tests (task-12, directive sections 17-18/A03).
//!
//! These drive the real recovery read path against a REAL PostgreSQL database:
//! durable replay of a real `EconomicCore` event set, D+1 tail-loss explicitness, missing
//! native fills installed from the independent venue tape, UNKNOWN open orders keeping the
//! restore gate closed, and a deterministic second-crash recovery over an absolute
//! two-runtime-epoch stream. They also verify the `CoreAcceptedDecisionCursor` correspondence
//! of the strategy private state at the recovered durable boundary.
//!
//! Must run with a disposable PostgreSQL (see evidence/journal-v2/run-evidence.ps1):
//!   MYRMEON_TEST_PG_PORT / MYRMEON_TEST_PG_HOST / MYRMEON_TEST_PG_USER / MYRMEON_TEST_PG_PASSWORD /
//!   MYRMEON_TEST_PG_DATABASE
//! Without `MYRMEON_TEST_PG_PORT` every test prints SKIP and returns. Use
//! `CARGO_TARGET_DIR=...\myrmeon-target-jr2`.

use myrmeon_core::core::{cut_ref, descriptor_for, proposal_for, EconomicCore, EconomicCoreConfig};
use myrmeon_core::event::{
    Action, DecisionProposal, DomainEvent, DomainEventType, VenueReport, VenueReportKind,
};
use myrmeon_core::fixed::{Bps, Cash, Price, Qty};
use myrmeon_core::ids::{
    AccountId, AssetId, ChannelId, DecisionKey, DecisionSlot, Digest, InstrumentId, LogicalRunId,
    Mode, Product, ScopeId, Side, StrategyId, TriggerKey, VenueId,
};
use myrmeon_core::json::Json;
use myrmeon_core::risk::{CapitalAuthorization, RiskLimits};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use myrmeon_platform::durable::DurableLog;
use myrmeon_platform::pg::{self, PgConfig, PgConnection};
use myrmeon_runtime::recovery::{
    assemble_recovery_proofs, classify_strategy_state, replay_durable_epochs, restore,
    CoreAcceptedDecisionCursor, DurableEpoch, MarketSourceEvidence, PersistedStrategyState,
    RecoveryConfig, RecoveryOutcome, SendingAuthorityEvidence, StrategyPrivateState, StrategyStateInput,
    StrategyStateMode, WarmupDisposition,
};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "support/venue_tail.rs"]
mod venue_tail;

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
        application_name: "myrmeon-c-recovery-jr2-test".into(),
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
    let dir = target_dir().join("jr2-tests").join(unique_tag(test));
    std::fs::create_dir_all(&dir).expect("test dir");
    dir
}

// -----------------------------------------------------------------------------------
// Real Economic Core fixture (same opening state as the live service)
// -----------------------------------------------------------------------------------

struct CoreFixture {
    core: EconomicCore,
    strategy: StrategyId,
    timeline: TimelineId,
    logical: LogicalTime,
    mono: MonoTime,
}

fn core_fixture(risk_domain: &str) -> CoreFixture {
    let descriptor = descriptor_for(
        "dom-sim",
        risk_domain,
        Mode::Paper,
        "sim",
        "acct-sim",
        "BTCUSDT",
        Product::Spot,
        &["BTC", "USDT"],
    )
    .unwrap();
    let config = EconomicCoreConfig {
        descriptor,
        base: AssetId::new("BTC").unwrap(),
        quote: AssetId::new("USDT").unwrap(),
        fee_bps: Bps(10),
        limits: RiskLimits {
            max_order_notional: Cash::parse("10000").unwrap(),
            min_order_notional: Cash::parse("1").unwrap(),
            max_in_flight_notional: Cash::parse("20000").unwrap(),
            max_open_orders: 8,
            max_position_notional: Cash::ZERO,
            max_account_position_notional: Cash::ZERO,
            price_band_bps: Some(Bps::ONE_HUNDRED_PERCENT),
        },
        capital: CapitalAuthorization::fixed(Cash::parse("10000").unwrap()),
        client_namespace: "acct.run".into(),
        logical_run: LogicalRunId::new("run-1").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: "risk/1".into(),
    };
    core_fixture_config(config)
}

fn core_fixture_config(config: EconomicCoreConfig) -> CoreFixture {
    let timeline = TimelineId::new("tl-core-recovery").unwrap();
    let mut core = EconomicCore::new(config, timeline.clone()).unwrap();
    core.install_balance(&AssetId::new("USDT").unwrap(), Cash::parse("10000").unwrap())
        .unwrap();
    core.install_balance(&AssetId::new("BTC").unwrap(), Cash::parse("5").unwrap())
        .unwrap();
    let strategy = StrategyId::new("s1").unwrap();
    core.allocate(
        &strategy,
        &AssetId::new("USDT").unwrap(),
        Cash::parse("6000").unwrap(),
    )
    .unwrap();
    core.allocate_inventory(
        &strategy,
        &AssetId::new("BTC").unwrap(),
        Cash::parse("1").unwrap(),
        Cash::parse("100").unwrap(),
    )
    .unwrap();
    CoreFixture {
        core,
        strategy,
        timeline,
        logical: LogicalTime::new(TimelineId::new("tl-core-recovery").unwrap(), 1000),
        mono: MonoTime::new("boot-test", 1000),
    }
}

fn core_proposal(
    fixture: &CoreFixture,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
) -> DecisionProposal {
    let descriptor = &fixture.core.config().descriptor;
    let scope = format!("{}-BTCUSDT", descriptor.venue);
    let trigger = TriggerKey {
        mode: descriptor.mode,
        logical_run: LogicalRunId::new("run-1").unwrap(),
        scope: ScopeId::new(&scope).unwrap(),
        schedule_digest: Digest::of(b"schedule"),
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: format!("trade:{slot}"),
    };
    let decision_key = DecisionKey {
        strategy_id: fixture.strategy.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(slot),
    };
    let cut = cut_ref(&scope, slot as u64 + 1, &fixture.timeline).unwrap();
    proposal_for(
        decision_key,
        trigger,
        cut,
        fixture.strategy.clone(),
        LogicalRunId::new("run-1").unwrap(),
        1,
        0,
        vec![Action::PlaceIoc {
            venue: descriptor.venue.clone(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side,
            price: Price::parse(price).unwrap(),
            qty: Qty::parse(qty).unwrap(),
        }],
    )
}

fn core_fill_report(
    fixture: &CoreFixture,
    client_order_id: &str,
    native_trade_id: &str,
    qty: &str,
    price: &str,
    fee: &str,
) -> VenueReport {
    VenueReport {
        claim_position: None,
        gross_quote: None,
        venue: fixture.core.config().descriptor.venue.clone(),
        account: AccountId::new("acct-sim").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        venue_order_id: format!("v-{native_trade_id}"),
        client_order_id: client_order_id.to_string(),
        native_trade_id: Some(native_trade_id.to_string()),
        kind: VenueReportKind::Filled,
        qty: Qty::parse(qty).unwrap(),
        price: Price::parse(price).unwrap(),
        fee: Cash::parse(fee).unwrap(),
        fee_asset: AssetId::new("USDT").unwrap(),
        time: fixture.logical.clone(),
        provenance: "sim".into(),
    }
}

fn admit_order(fixture: &mut CoreFixture, slot: u32, qty: &str) -> (String, myrmeon_core::event::DecisionReceipt) {
    let proposal = core_proposal(fixture, slot, Side::Buy, "100", qty);
    let receipt = fixture
        .core
        .admit(
            &proposal,
            &fixture.logical,
            &fixture.mono,
            Some(Price::parse("100").unwrap()),
        )
        .expect("admit order");
    let client = receipt.order_refs[0].client_order_id.as_str().to_string();
    (client, receipt)
}

fn fill_order(fixture: &mut CoreFixture, client: &str, native_trade_id: &str, qty: &str, price: &str, fee: &str) {
    let report = core_fill_report(fixture, client, native_trade_id, qty, price, fee);
    fixture
        .core
        .apply_report(&report, &fixture.logical, &fixture.mono)
        .expect("apply fill report");
}

// -----------------------------------------------------------------------------------
// PostgreSQL / venue tape helpers (the recovery read path is strictly read-only)
// -----------------------------------------------------------------------------------

fn pg_connect(pg: &PgConfig) -> PgConnection {
    PgConnection::connect(pg).expect("live pg connect")
}

fn ensure_schema(pg: &PgConfig) {
    let mut connection = pg_connect(pg);
    connection
        .simple_query(
            "CREATE SCHEMA IF NOT EXISTS myrmeon_journal;\
             CREATE TABLE IF NOT EXISTS myrmeon_journal.journal_events (\
                 stream_id text NOT NULL, epoch bigint NOT NULL, sequence bigint NOT NULL,\
                 event_id text NOT NULL, event_type text NOT NULL, payload jsonb NOT NULL,\
                 logical_run text NOT NULL, auth_generation bigint NOT NULL,\
                 financial_revision bigint NOT NULL,\
                 recorded_at timestamptz NOT NULL DEFAULT now(),\
                 PRIMARY KEY (stream_id, epoch, sequence));\
             CREATE TABLE IF NOT EXISTS myrmeon_journal.journal_streams (\
                 stream_id text NOT NULL, epoch bigint NOT NULL,\
                 PRIMARY KEY (stream_id, epoch), durable_prefix bigint NOT NULL,\
                 durable_digest text NOT NULL,\
                 updated_at timestamptz NOT NULL DEFAULT now());",
        )
        .expect("recovery test schema");
}

fn clean_stream(pg: &PgConfig, stream_id: &str) {
    let mut connection = pg_connect(pg);
    connection
        .simple_query(&format!(
            "DELETE FROM myrmeon_journal.journal_events WHERE stream_id = {}; DELETE FROM myrmeon_journal.journal_streams WHERE stream_id = {};",
            pg::quote_literal(stream_id),
            pg::quote_literal(stream_id)
        ))
        .expect("clean stream rows");
}

/// Write a journal-shaped absolute durable prefix: event rows plus one absolute watermark row
/// per runtime epoch. `epochs` carries `(epoch, events)` in absolute order; each watermark is
/// the last sequence of that epoch and its event id (R02 absolute per-(stream, epoch) rows).
fn write_durable_prefix(
    pg: &PgConfig,
    stream_id: &str,
    epochs: &[(u64, Vec<DomainEvent>)],
) {
    let mut connection = pg_connect(pg);
    let mut all = Vec::new();
    for (epoch, events) in epochs {
        for event in events {
            assert_eq!(event.stream_epoch, *epoch);
            connection
                .simple_query(&format!(
                    "INSERT INTO myrmeon_journal.journal_events (stream_id, epoch, sequence, event_id, event_type, payload, logical_run, auth_generation, financial_revision) \
                     VALUES ({}, {}, {}, {}, {}, {}::jsonb, {}, {}, {});",
                    pg::quote_literal(stream_id),
                    event.stream_epoch,
                    event.sequence,
                    pg::quote_literal(&event.event_id.hex()),
                    pg::quote_literal(event.event_type.as_str()),
                    pg::quote_literal(&event.to_json().canonical_string()),
                    pg::quote_literal(event.logical_run.as_str()),
                    event.auth_generation,
                    event.financial_revision
                ))
                .expect("insert journal event row");
            all.push(event);
        }
        let last = all.last().expect("epoch has events");
        assert_eq!(last.stream_epoch, *epoch);
        connection
            .simple_query(&format!(
                "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest) \
                 VALUES ({}, {}, {}, {});",
                pg::quote_literal(stream_id),
                epoch,
                last.sequence,
                pg::quote_literal(&last.event_id.hex())
            ))
            .expect("insert absolute watermark row");
    }
}

fn journal_row_count(pg: &PgConfig, stream_id: &str) -> u64 {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT COUNT(*) FROM myrmeon_journal.journal_events WHERE stream_id = {}",
            pg::quote_literal(stream_id)
        ))
        .expect("count rows");
    rows[0][0]
        .as_deref()
        .unwrap_or("0")
        .parse()
        .unwrap_or(0)
}

fn journal_watermarks(pg: &PgConfig, stream_id: &str) -> Vec<(u64, u64)> {
    let mut connection = pg_connect(pg);
    let rows = connection
        .simple_query(&format!(
            "SELECT epoch, durable_prefix FROM myrmeon_journal.journal_streams WHERE stream_id = {} ORDER BY epoch",
            pg::quote_literal(stream_id)
        ))
        .expect("read watermarks");
    rows.iter()
        .map(|row| {
            (
                row[0].as_deref().and_then(|v| v.parse().ok()).unwrap_or(0),
                row[1].as_deref().and_then(|v| v.parse().ok()).unwrap_or(0),
            )
        })
        .collect()
}

fn write_tape(path: &Path, trades: &[(&str, &str, &str, &str, &str)]) {
    let mut log = DurableLog::open(path).expect("venue tape");
    for (client_order_id, native_trade_id, qty, price, fee) in trades {
        let payload = Json::object()
            .set("client_order_id", Json::str(*client_order_id))
            .set("venue_order_id", Json::str(format!("v-{native_trade_id}")))
            .set("native_trade_id", Json::str(*native_trade_id))
            .set("side", Json::str("BUY"))
            .set("qty", Json::str(*qty))
            .set("price", Json::str(*price))
            .set("fee", Json::str(*fee))
            .set("at_ns", Json::int(1));
        log.append(&payload, true).expect("tape append");
    }
}

fn recovery_config(
    pg: &PgConfig,
    stream_id: &str,
    tape: Option<PathBuf>,
    boot_file: &Path,
    max_events: usize,
) -> RecoveryConfig {
    RecoveryConfig {
        pg: pg.clone(),
        stream_id: stream_id.to_string(),
        replay_through_epoch: None,
        venue_tape: tape,
        timeline: "tl-core-recovery".into(),
        boot_file: boot_file.to_path_buf(),
        max_events,
    }
}

/// Build a private-state envelope for the recovered strategy at an accepted decision cursor.
fn private_state(
    strategy: &str,
    manifest: Digest,
    state_schema: &str,
    warmup_samples: u64,
    accepted_cursor: u64,
) -> StrategyPrivateState {
    let raw = Json::object()
        .set("schema", Json::str(state_schema))
        .set("ema_fast", Json::str("100"))
        .set("ema_slow", Json::str("99"))
        .set("samples", Json::int(warmup_samples as i64))
        .set("last_apply_sequence", Json::int(accepted_cursor as i64))
        .set("last_source_generation", Json::int(1))
        .set("accepted_cursor", Json::int(accepted_cursor as i64))
        .canonical_bytes();
    StrategyPrivateState {
        strategy_instance: strategy.to_string(),
        manifest_digest: Some(manifest),
        state_schema: state_schema.to_string(),
        state_digest: Digest::of(&raw),
        warmup_samples,
        accepted_cursor,
        raw_state: raw,
    }
}

// -----------------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------------

/// D+1 loss (a produced event after D that never became durable) is explicit, never
/// fabricated, and a missing native fill observed by the independent venue tape is installed
/// during reconciliation. Strategy private state must correspond exactly to the recovered
/// Core accepted decision cursor; a cursor-0 fallback is UNRECOVERABLE.
#[test]
fn d_plus_one_loss_is_explicit_and_missing_fill_is_reconciled() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP d_plus_one_loss_is_explicit_and_missing_fill_is_reconciled: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG recovery_crash_pg::d_plus_one_loss_is_explicit_and_missing_fill_is_reconciled starting");
    ensure_schema(&pg_config);
    let tag = unique_tag("tail-loss");
    let risk_domain = format!("risk-jr2-tail-{tag}");
    let stream_id = format!("domain:{risk_domain}");
    clean_stream(&pg_config, &stream_id);
    let dir = temp_dir("tail-loss");
    let boot_file = dir.join("boot-namespace.txt");
    let tape = dir.join("venue-tape.jsonl");

    // Live session: order A decision+install+fill+terminal (events 1..=4) and order B
    // decision+install (events 5..=6). Only 1..=4 ever became durable: the service died
    // before the Journal received 5..=6.
    let mut live = core_fixture(&risk_domain);
    let (client_a, _receipt_a) = admit_order(&mut live, 0, "2");
    fill_order(&mut live, &client_a, "simt-a", "2", "100", "0.2");
    let (client_b, _receipt_b) = admit_order(&mut live, 1, "1");
    let produced = live.core.drain_events();
    assert_eq!(produced.len(), 6, "A: 4 events, B: 2 events");
    let live_full_digest = live.core.semantic_digest();
    let durable: Vec<DomainEvent> = produced[..4].to_vec();
    assert_eq!(durable.last().unwrap().sequence, 4);
    write_durable_prefix(&pg_config, &stream_id, &[(1, durable.clone())]);
    write_tape(&tape, &[(&client_a, "simt-a", "2", "100", "0.2")]);

    // Expected state: replay of exactly the durable prefix 1..=4 (no B, no fabricated tail).
    let mut expected = core_fixture(&risk_domain);
    let expected_epochs = vec![DurableEpoch {
        epoch: 1,
        durable_prefix: 4,
        durable_digest: durable[3].event_id,
        events: durable.clone(),
    }];
    let expected_replay = replay_durable_epochs(&expected_epochs, &mut expected.core).unwrap();

    let mut recovered = core_fixture(&risk_domain);
    let config = recovery_config(&pg_config, &stream_id, Some(tape.clone()), &boot_file, 10_000);
    let outcome = restore(&config, &mut recovered.core).expect("recovery");
    assert_eq!(outcome.durable_prefix, 4, "D+1 loss must not be claimed as durable");
    assert_eq!(outcome.replay.events, 4);
    assert_eq!(outcome.replay.semantic_digest, expected_replay.semantic_digest);
    assert_eq!(outcome.replay.semantic_digest, expected.core.semantic_digest());
    // The durable replay remains epoch 1; restore adopts writer epoch 2 only
    // afterwards. Compare every state field with that explicit transition applied.
    assert_eq!(live.core.stream_epoch(), 1);
    assert_eq!(expected.core.stream_epoch(), 1);
    assert_eq!(recovered.core.stream_epoch(), 2);
    let mut expected_recovered = EconomicCore::from_state_json(&expected.core.to_state_json()).unwrap();
    expected_recovered.set_stream_epoch(2);
    assert_eq!(recovered.core.semantic_snapshot(), expected_recovered.semantic_snapshot());
    assert_ne!(recovered.core.semantic_digest(), outcome.replay.semantic_digest);
    assert_ne!(
        outcome.replay.semantic_digest, live_full_digest,
        "the lost tail must not be fabricated into the recovered state"
    );
    // The lost order B never appears in the recovered state.
    let recovered_json = recovered.core.to_state_json().canonical_string();
    assert!(
        !recovered_json.contains(&client_b),
        "event 5..=6 were never durable and must not be invented"
    );
    // The venue tape repeats A's durable fill (skipped) and carries no extra trade.
    assert!(outcome.reconciliation.complete, "{:?}", outcome.reconciliation);
    assert!(outcome.reconciliation.installed_fills.is_empty());
    assert!(outcome.restore_complete, "{}", outcome.reason);
    assert_eq!(journal_row_count(&pg_config, &stream_id), 4);

    // Strategy private state at the recovered Core accepted decision cursor is EQUIVALENT.
    let core_cursor = CoreAcceptedDecisionCursor(outcome.replay.last_sequence);
    assert_eq!(core_cursor.value(), 4);
    let manifest = Digest::of(b"manifest-s1");
    let state = private_state("s1", manifest, "myrmeon-state/1", 321, 4);
    let input = StrategyStateInput {
        strategy_instance: "s1".into(),
        installed_manifest_digest: manifest,
        expected_state_schema: "myrmeon-state/1".into(),
        persisted: PersistedStrategyState::Present(state),
        core_accepted_decision_cursor: core_cursor,
        approved_reinitialization: None,
    };
    let decision = classify_strategy_state(&input);
    assert_eq!(decision.mode, StrategyStateMode::EquivalentRestore);
    assert_eq!(decision.warmup, WarmupDisposition::Preserved { samples: 321 });
    // A cursor-0 private state is NOT silently accepted as equivalent.
    let stale_state = private_state("s1", manifest, "myrmeon-state/1", 321, 0);
    let stale = classify_strategy_state(&StrategyStateInput {
        strategy_instance: "s1".into(),
        installed_manifest_digest: manifest,
        expected_state_schema: "myrmeon-state/1".into(),
        persisted: PersistedStrategyState::Present(stale_state),
        core_accepted_decision_cursor: core_cursor,
        approved_reinitialization: None,
    });
    assert_eq!(stale.mode, StrategyStateMode::Unrecoverable);
    assert_eq!(stale.reason, "CORE_ACCEPTED_DECISION_CURSOR_MISMATCH");

    clean_stream(&pg_config, &stream_id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Missing native fills are installed as `RECOVERY_OBSERVED_*` facts from the independent
/// venue tape; an open local order with no observable venue fact stays UNKNOWN and keeps the
/// restore gate closed. Proofs remain separate (economics vs strategy vs sending vs market).
#[test]
fn missing_fill_installed_and_unknown_keeps_restore_gate_closed() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP missing_fill_installed_and_unknown_keeps_restore_gate_closed: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG recovery_crash_pg::missing_fill_installed_and_unknown_keeps_restore_gate_closed starting");
    ensure_schema(&pg_config);
    let tag = unique_tag("missing-fill");
    let risk_domain = format!("risk-jr2-fill-{tag}");
    let stream_id = format!("domain:{risk_domain}");
    clean_stream(&pg_config, &stream_id);
    let dir = temp_dir("missing-fill");
    let boot_file = dir.join("boot-namespace.txt");
    let partial_tape = dir.join("venue-tape-partial.jsonl");
    let complete_tape = dir.join("venue-tape-complete.jsonl");

    // A is fully journaled; B's decision+install are durable but its fill is not.
    let mut live = core_fixture(&risk_domain);
    let (client_a, _) = admit_order(&mut live, 0, "2");
    fill_order(&mut live, &client_a, "simt-a", "2", "100", "0.2");
    let (client_b, _) = admit_order(&mut live, 1, "1");
    let rendered = live.core.drain_events();
    assert_eq!(rendered.len(), 6);
    write_durable_prefix(&pg_config, &stream_id, &[(1, rendered.clone())]);
    assert!(recovered_b_unknown(
        &pg_config,
        &stream_id,
        &boot_file,
        &partial_tape,
        &client_a,
        &client_b,
        &risk_domain,
    ));
    let installed = recovered_b_installed(
        &pg_config,
        &stream_id,
        &boot_file,
        &complete_tape,
        &client_a,
        &client_b,
        &risk_domain,
    );
    assert_eq!(installed, vec!["simt-b".to_string()]);

    clean_stream(&pg_config, &stream_id);
    let _ = std::fs::remove_dir_all(&dir);
}

fn recovered_b_unknown(
    pg_config: &PgConfig,
    stream_id: &str,
    boot_file: &Path,
    partial_tape: &Path,
    client_a: &str,
    client_b: &str,
    risk_domain: &str,
) -> bool {
    // The venue tape observes only A's already-durable fill: local order B remains UNKNOWN.
    write_tape(partial_tape, &[(client_a, "simt-a", "2", "100", "0.2")]);
    let mut recovered = core_fixture(risk_domain);
    let config = recovery_config(pg_config, stream_id, Some(partial_tape.to_path_buf()), boot_file, 10_000);
    let outcome = restore(&config, &mut recovered.core).expect("recovery partial");
    assert_eq!(outcome.durable_prefix, 6);
    assert_eq!(
        outcome.reconciliation.unknown_open_orders,
        vec![client_b.to_string()],
        "a local open order without an observable venue fact is UNKNOWN"
    );
    assert!(!outcome.reconciliation.complete);
    assert!(!outcome.restore_complete);
    // Proofs are separate: even with perfect strategy/sending/market the economics are
    // blocked, so trading is not allowed.
    let strategy_state = private_state("s1", Digest::of(b"manifest-s1"), "myrmeon-state/1", 50, 6);
    let decision = classify_strategy_state(&StrategyStateInput {
        strategy_instance: "s1".into(),
        installed_manifest_digest: Digest::of(b"manifest-s1"),
        expected_state_schema: "myrmeon-state/1".into(),
        persisted: PersistedStrategyState::Present(strategy_state),
        core_accepted_decision_cursor: CoreAcceptedDecisionCursor(6),
        approved_reinitialization: None,
    });
    let proofs = assemble_recovery_proofs(
        &outcome,
        &decision,
        &SendingAuthorityEvidence {
            previous_generation_revoked: true,
            durable_stop_checked: true,
            control_intact: true,
            unresolved_unknown_orders: 1,
        },
        &MarketSourceEvidence {
            reader_session_proved: true,
            source_generation_continuous: true,
            gap: false,
        },
    );
    assert!(!proofs.economic_ready());
    assert!(!proofs.trading_allowed());
    true
}

fn recovered_b_installed(
    pg_config: &PgConfig,
    stream_id: &str,
    boot_file: &Path,
    complete_tape: &Path,
    client_a: &str,
    client_b: &str,
    risk_domain: &str,
) -> Vec<String> {
    let _ = client_a;
    // The complete tape repeats A's durable fill and adds B's real, previously unjournaled fill.
    write_tape(
        complete_tape,
        &[(client_b, "simt-b", "1", "100", "0.1")],
    );
    let mut recovered = core_fixture(risk_domain);
    let config = recovery_config(pg_config, stream_id, Some(complete_tape.to_path_buf()), boot_file, 10_000);
    let outcome = restore(&config, &mut recovered.core).expect("recovery complete");
    assert_eq!(outcome.durable_prefix, 6);
    assert_eq!(outcome.reconciliation.installed_fills, vec!["simt-b".to_string()]);
    assert!(outcome.reconciliation.unresolved_fills.is_empty());
    assert!(outcome.reconciliation.unknown_open_orders.is_empty());
    assert!(outcome.reconciliation.complete, "{:?}", outcome.reconciliation);
    assert!(outcome.restore_complete, "{}", outcome.reason);
    let open_orders: Vec<String> = recovered
        .core
        .orders()
        .filter(|(_, order)| order.is_open())
        .map(|(_, order)| order.client_order_id.as_str().to_string())
        .collect();
    assert!(open_orders.is_empty(), "open orders after reconciliation: {open_orders:?}");
    // The recovery-installed fact is journalable economic state: the lost fill is now real.
    assert_ne!(
        recovered.core.semantic_digest(),
        outcome.replay.semantic_digest,
        "installing a missing fill changes the economic state"
    );
    outcome.reconciliation.installed_fills
}

/// The same durable prefix has exactly the same replay digest. Each recovery then
/// installs the same missing native fill in epoch 3, with its own installation clock.
/// Its complete state must replay from that attempt's real correction events; new
/// observation event identities are not required to match across wall-clock instants.
#[test]
fn second_crash_recovery_over_absolute_two_epoch_stream_is_deterministic() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP second_crash_recovery_over_absolute_two_epoch_stream_is_deterministic: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    eprintln!("LIVE_PG recovery_crash_pg::second_crash_recovery_over_absolute_two_epoch_stream_is_deterministic starting");
    ensure_schema(&pg_config);
    let tag = unique_tag("second-crash");
    let risk_domain = format!("risk-jr2-second-{tag}");
    let stream_id = format!("domain:{risk_domain}");
    clean_stream(&pg_config, &stream_id);
    let dir = temp_dir("second-crash");
    let boot_file = dir.join("boot-namespace.txt");
    let tape = dir.join("venue-tape.jsonl");

    // Runtime epoch 1: A decision+install+fill+terminal (absolute 1..=4).
    let mut live = core_fixture(&risk_domain);
    let (client_a, _) = admit_order(&mut live, 0, "2");
    fill_order(&mut live, &client_a, "simt-a", "2", "100", "0.2");
    let epoch_one = live.core.drain_events();
    assert_eq!(epoch_one.len(), 4);
    // The first crash: a fresh core replays epoch 1 and continues at absolute 5 in epoch 2.
    let mut restarted = core_fixture(&risk_domain);
    let epoch_one_captured = vec![DurableEpoch {
        epoch: 1,
        durable_prefix: 4,
        durable_digest: epoch_one[3].event_id,
        events: epoch_one.clone(),
    }];
    let first_replay = replay_durable_epochs(&epoch_one_captured, &mut restarted.core).unwrap();
    assert_eq!(first_replay.last_sequence, 4);
    assert_eq!(restarted.core.stream_epoch(), 1);
    restarted.core.set_stream_epoch(2);
    let (client_b, _) = admit_order(&mut restarted, 1, "1");
    let epoch_two = restarted.core.drain_events();
    assert_eq!(epoch_two.len(), 2);
    assert_eq!(epoch_two[0].sequence, 5);
    assert_eq!(epoch_two[1].sequence, 6);
    assert_eq!(restarted.core.stream_epoch(), 2);
    let live_digest = restarted.core.semantic_digest();
    write_durable_prefix(
        &pg_config,
        &stream_id,
        &[(1, epoch_one.clone()), (2, epoch_two.clone())],
    );
    write_tape(
        &tape,
        &[(&client_b, "simt-b", "1", "100", "0.1")],
    );
    assert_eq!(journal_watermarks(&pg_config, &stream_id), vec![(1, 4), (2, 6)]);

    let durable_epochs = vec![
        DurableEpoch { epoch: 1, durable_prefix: 4, durable_digest: epoch_one[3].event_id, events: epoch_one },
        DurableEpoch { epoch: 2, durable_prefix: 6, durable_digest: epoch_two[1].event_id, events: epoch_two },
    ];
    let verify_corrected_state = |core: &mut EconomicCore, outcome: &RecoveryOutcome| {
        assert_eq!(core.stream_epoch(), 3);
        let corrections = core.drain_events();
        assert_eq!(corrections.iter().map(|event| event.event_type).collect::<Vec<_>>(),
            vec![DomainEventType::FillApplied, DomainEventType::OrderTerminal, DomainEventType::RecoveryObserved]);
        let installed_at = outcome.diagnostics.get("installation_logical_time").unwrap().int_field("ticks_ns").unwrap();
        let observed_mono = outcome.diagnostics.get("observation_mono_time").unwrap();
        for (index, event) in corrections.iter().enumerate() {
            assert_eq!(event.stream_epoch, 3);
            assert_eq!(event.sequence, 7 + index as u64);
            assert_eq!(event.event_id, event.compute_event_id());
            assert_eq!(event.payload_digest, Digest::of_json(&event.payload));
            assert_eq!(event.logical_time, LogicalTime::new(TimelineId::new("tl-core-recovery").unwrap(), installed_at));
            assert_eq!(event.mono_time, MonoTime::new(observed_mono.str_field("boot").unwrap(), observed_mono.int_field("ticks_ns").unwrap()));
        }
        assert_eq!(core.seq(), 9);
        assert_eq!(core.last_event_id(), Some(corrections[2].event_id));
        assert_eq!(corrections[2].payload.int_field("observed_logical_ns").unwrap(), installed_at);
        assert_eq!(corrections[2].payload.int_field("occurrence_ns").unwrap(), 1);
        let fill = VenueReport::from_json(corrections[0].payload.get("report").unwrap()).unwrap();
        assert_eq!(fill.client_order_id, client_b);
        assert_eq!(fill.venue_order_id, "v-simt-b");
        assert_eq!(fill.native_trade_id.as_deref(), Some("simt-b"));
        assert_eq!(fill.qty, Qty::parse("1").unwrap());
        assert_eq!(fill.price, Price::parse("100").unwrap());
        assert_eq!(fill.fee, Cash::parse("0.1").unwrap());
        assert_eq!(fill.fee_asset, AssetId::new("USDT").unwrap());

        // Independently replay the real durable prefix and this attempt's exact
        // correction events. No state field, including last_event_id, is discarded.
        let mut expected = core_fixture(&risk_domain);
        let replay = replay_durable_epochs(&durable_epochs, &mut expected.core).unwrap();
        assert_eq!(replay.semantic_digest, live_digest);
        assert_eq!(expected.core.stream_epoch(), 2);
        expected.core.set_stream_epoch(3);
        expected.core.replay_events(&corrections).unwrap();
        assert_eq!(core.semantic_snapshot(), expected.core.semantic_snapshot());
        let book = core.ledger().strategy(&StrategyId::new("s1").unwrap()).unwrap();
        let quote = book.assets.balance(&AssetId::new("USDT").unwrap());
        assert_eq!((quote.free, quote.reserved, quote.settlement_due),
            (Cash::parse("5699.7").unwrap(), Cash::ZERO, Cash::ZERO));
        assert_eq!(book.assets.balance(&AssetId::new("BTC").unwrap()).free, Cash::parse("4").unwrap());
        assert_eq!(book.fees_paid, Cash::parse("0.3").unwrap());
        assert_eq!(core.metrics().fills, 2);
        corrections
    };

    // First recovery after the second crash.
    let mut recovered = core_fixture(&risk_domain);
    let config = recovery_config(&pg_config, &stream_id, Some(tape.clone()), &boot_file, 10_000);
    let outcome = restore(&config, &mut recovered.core).expect("first recovery");
    assert_eq!(outcome.durable_prefix, 6, "absolute prefix across runtime epochs");
    assert_eq!(outcome.replay.replayed_epochs, vec![1, 2]);
    assert_eq!(outcome.replay.events, 6);
    assert_eq!(outcome.replay.last_sequence, 6);
    assert_eq!(outcome.replay.semantic_digest, live_digest);
    assert_eq!(outcome.reconciliation.installed_fills, vec!["simt-b".to_string()]);
    assert!(outcome.restore_complete, "{}", outcome.reason);
    let first_corrections = verify_corrected_state(&mut recovered.core, &outcome);

    // Second identical recovery (another crash with the same durable authority).
    let mut again = core_fixture(&risk_domain);
    let second = restore(&config, &mut again.core).expect("second recovery");
    assert_eq!(second.durable_prefix, 6);
    assert_eq!(second.replay.semantic_digest, outcome.replay.semantic_digest);
    assert_eq!(
        second.reconciliation.installed_fills,
        outcome.reconciliation.installed_fills
    );
    assert_eq!(second.replay.last_event_id, outcome.replay.last_event_id);
    let second_corrections = verify_corrected_state(&mut again.core, &second);
    // Verify the entire correction event representation as well: only the new
    // observation clock and its explicitly encoded observed_logical_ns may differ.
    // The latter is part of RecoveryObserved's payload identity, hence last_event_id.
    for (first, observed) in first_corrections.iter().zip(&second_corrections) {
        let mut expected = first.clone();
        expected.logical_time = observed.logical_time.clone();
        expected.mono_time = observed.mono_time.clone();
        if expected.event_type == DomainEventType::RecoveryObserved {
            expected.payload = expected.payload.set("observed_logical_ns", Json::int(observed.logical_time.ticks_ns));
        }
        expected.payload_digest = Digest::of_json(&expected.payload);
        expected.event_id = expected.compute_event_id();
        assert_eq!(observed, &expected);
    }
    assert_eq!(again.core.ledger(), recovered.core.ledger());
    assert!(second.restore_complete);

    // Recovery is read-only: the durable authority is unchanged by either restore.
    assert_eq!(journal_row_count(&pg_config, &stream_id), 6);
    assert_eq!(journal_watermarks(&pg_config, &stream_id), vec![(1, 4), (2, 6)]);

    clean_stream(&pg_config, &stream_id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A recovery configuration without an independent venue tape can never claim a complete
/// restore (an empty/missing observation is not proof that nothing happened at the venue).
#[test]
fn no_venue_tape_is_not_a_complete_restore() {
    let _serial = serial_pg();
    let Some(pg_config) = pg_config() else {
        eprintln!("SKIP no_venue_tape_is_not_a_complete_restore: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    ensure_schema(&pg_config);
    let tag = unique_tag("no-tape");
    let risk_domain = format!("risk-jr2-notape-{tag}");
    let stream_id = format!("domain:{risk_domain}");
    clean_stream(&pg_config, &stream_id);
    let dir = temp_dir("no-tape");
    let boot_file = dir.join("boot-namespace.txt");
    let mut live = core_fixture(&risk_domain);
    let (_client_a, _) = admit_order(&mut live, 0, "2");
    let rendered = live.core.drain_events();
    write_durable_prefix(&pg_config, &stream_id, &[(1, rendered)]);
    let mut recovered = core_fixture(&risk_domain);
    let config = recovery_config(&pg_config, &stream_id, None, &boot_file, 10_000);
    let outcome = restore(&config, &mut recovered.core).expect("recovery without tape");
    assert!(!outcome.restore_complete);
    assert_eq!(outcome.reason, "VENUE_TAPE_NOT_CONFIGURED");
    assert!(!outcome.reconciliation.attempted);
    assert!(!outcome.reconciliation.complete);
    clean_stream(&pg_config, &stream_id);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn f02_missing_fill_from_native_fee_tape_settles_once() {
    let Some(pg) = pg_config() else {
        eprintln!("SKIP f02_missing_fill: requires MYRMEON_TEST_PG_PORT");
        return;
    };
    let _serial = serial_pg();
    ensure_schema(&pg);
    let domain = unique_tag("f02");
    let stream = format!("domain:{domain}");
    let dir = temp_dir("f02-fee");
    let mut f = core_fixture(&domain);
    let (client, _) = admit_order(&mut f, 0, "2");
    let prefix = f.core.drain_events();
    write_durable_prefix(&pg, &stream, &[(1, prefix.clone())]);
    let mut fill = core_fill_report(&f, &client, "late-fee", "2", "100", "0.002");
    fill.fee_asset = AssetId::new("BTC").unwrap();
    let tape_path = dir.join("venue-fees.jsonl");
    let row = Json::object()
        .set("client_order_id", Json::str(&client))
        .set("venue_order_id", Json::str(&fill.venue_order_id))
        .set("native_trade_id", Json::str("late-fee"))
        .set("qty", Json::str("2"))
        .set("price", Json::str("100"))
        .set("side", Json::str("BUY"))
        .set("fee", Json::str("0.002"))
        .set("fee_asset", Json::str("BTC"))
        .set("at_ns", Json::int(1000));
    DurableLog::open(&tape_path)
        .unwrap()
        .append(&row, true)
        .unwrap();
    let cfg = recovery_config(&pg, &stream, Some(tape_path), &dir.join("boot"), 100);
    let mut restarted = core_fixture(&domain);
    let recovery = restore(&cfg, &mut restarted.core).unwrap();
    assert!(recovery.restore_complete, "{:?}", recovery.diagnostics);
    assert_eq!(recovery.durable_prefix, prefix.last().unwrap().sequence);
    assert_eq!(recovery.reconciliation.installed_fills, ["late-fee"]);
    let book = restarted
        .core
        .ledger()
        .strategy(&restarted.strategy)
        .unwrap();
    let base = AssetId::new("BTC").unwrap();
    assert_eq!(
        book.assets.balance(&base).free,
        Cash::parse("2.998").unwrap()
    );
    assert_eq!(book.lot_qty(&base).unwrap(), Cash::parse("2.998").unwrap());
    assert_eq!(
        book.assets.balance(&AssetId::new("USDT").unwrap()).free,
        Cash::parse("5800").unwrap()
    );
    assert_eq!(book.non_quote_fees[&base], Cash::parse("0.002").unwrap());
    let digest = restarted.core.semantic_digest();
    restarted
        .core
        .apply_report(&fill, &restarted.logical, &restarted.mono)
        .unwrap();
    assert_eq!(restarted.core.semantic_digest(), digest);
    assert_eq!(restarted.core.metrics().fills, 1);
    println!(
        "PG stream={stream} D={} tape-only fill installed once, BTC=2.998 quote=5800 BTC_fee=0.002",
        recovery.durable_prefix
    );
}
