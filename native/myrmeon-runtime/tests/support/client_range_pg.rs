//! Controlled range writer only. The peer, Journal and two dying writers
//! run in separate processes on loopback. No production activation path.
use super::*;
use myrmeon_core::core::{ClientIdFormat, ClientRangeRequest, ShutdownCut};
use myrmeon_core::ids::ClientTag;
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{read_frame, write_frame};
use myrmeon_runtime::journal::JournalOutbox;
use myrmeon_runtime::jsonutil;
use myrmeon_runtime::recovery::load_durable_epochs;
use std::net::TcpStream;

#[path = "journal_process.rs"]
mod journal_process;
use journal_process::JournalProcess;

#[path = "external_spot_pg.rs"]
mod external;

#[path = "inventory_pg.rs"]
pub(super) mod multi;

pub(super) struct Journal(JournalProcess);

fn connect(dir: &Path) -> (TcpStream, Json) {
    let state = dir.join("journal");
    let ready = jsonutil::load(&state.join("journal-ready.json")).unwrap();
    let config = jsonutil::load(&state.join("journal.json")).unwrap();
    let boot = boot_namespace(&state.join("boot-namespace.txt")).unwrap();
    JournalProcess::connect_to(
        ready.str_field("bind").unwrap(),
        config.str_field("token").unwrap(),
        &boot,
    )
}

fn request(f: &CoreFixture, stream: &str, prior: Option<u64>, start: u64) -> ClientRangeRequest {
    let core = &f.core;
    let opening = Digest::of_json(&core.config().to_json());
    ClientRangeRequest {
        opening_digest: opening,
        recovery_anchor: Digest::of(b"synthetic independently bounded legacy interval"),
        session_id: Digest::of(&core.stream_epoch().to_be_bytes()),
        writer_epoch: core.stream_epoch(),
        stream_id: stream.into(),
        predecessor: core
            .client_range_head()
            .map_or(Digest::ZERO, |event| event.event_id),
        durable_prefix: core.seq(),
        durable_digest: core.last_event_id().unwrap_or_default(),
        verified_upper_bound: prior,
        start,
        end_exclusive: start + 8,
        format: ClientIdFormat::TaggedV1,
        slots: vec![core.client_slot(opening, 7, &f.strategy, "1").unwrap()],
    }
}

fn send(client: &mut TcpStream, outbox: &JournalOutbox) {
    write_frame(client, &outbox.append_message().unwrap()).unwrap();
}

fn apply_ack(client: &mut TcpStream, outbox: &mut JournalOutbox, expected: u64) {
    let frame = read_frame(client).unwrap();
    let progress = outbox
        .apply_ack_frame(&frame)
        .unwrap_or_else(|e| panic!("ACK {e:?}, {frame:?}"));
    assert_eq!(progress.durable_prefix, expected);
    assert_eq!(outbox.pending_events(), 0);
}

fn readback(pg: &PgConfig, stream: &str, expected: &DomainEvent) -> DomainEvent {
    // Test observer only. Never scan the stream on a placement path.
    let limit = Instant::now() + WAIT;
    while journal_watermarks(pg, stream).last().copied()
        != Some((expected.stream_epoch, expected.sequence))
    {
        assert!(Instant::now() < limit, "reservation did not commit");
        std::thread::sleep(Duration::from_millis(10));
    }
    let history = load_durable_epochs(&mut pg_connect(pg), stream, None, 100).unwrap();
    let head = history.last().unwrap();
    assert_eq!(head.durable_digest, expected.event_id);
    let event = head.events.last().unwrap();
    assert_eq!(event, expected);
    event.clone()
}

pub(super) fn first_writer(
    pg: &PgConfig,
    dir: &Path,
    stream: &str,
    f: &mut CoreFixture,
    prefix: &[DomainEvent],
) {
    let mut outbox = JournalOutbox::new(stream, 1);
    outbox.resume_from_durable(0, Digest::ZERO).unwrap();
    let (mut client, welcome) = connect(dir);
    outbox.session_started(&welcome).unwrap();
    outbox.produce(prefix).unwrap();
    send(&mut client, &outbox);
    let base = f.core.seq();
    assert_eq!(prefix.len() as u64, base);
    apply_ack(&mut client, &mut outbox, base);
    jsonutil::save(&dir.join("pre-reservation.json"), &f.core.to_state_json()).unwrap();

    let req = request(f, stream, Some(42), 42);
    let event = f
        .core
        .reserve_client_range(req, &f.logical, &f.mono)
        .unwrap();
    outbox.produce(&f.core.drain_events()).unwrap();
    send(&mut client, &outbox);
    // Do not consume any ACK before closing the first Journal connection.
    let durable = readback(pg, stream, &event);
    drop(client);
    assert_eq!(outbox.session_lost(), 1);
    assert_eq!(outbox.durable_prefix(), base);
    assert_eq!(f.core.reserved_client_upper_bound(), None);
    assert!(f.core.client_range_pending());
    let (mut client, welcome) = connect(dir);
    outbox.session_started(&welcome).unwrap();
    assert_eq!(outbox.durable_prefix(), base);
    send(&mut client, &outbox); // byte-identical retained Journal event only
    let committed = base + 1;
    apply_ack(&mut client, &mut outbox, committed);
    assert_eq!(journal_row_count(pg, stream), committed);
    if dir.join("scan-mode").exists() {
        std::fs::write(dir.join("reserved-prefix"), committed.to_string()).unwrap();
    }
    f.core.confirm_client_range(&durable).unwrap();
    assert_eq!(f.core.reserved_client_upper_bound(), Some(50));
    eprintln!(
        "B1 lost reservation ACK D={base} readback={committed} retained=1 exact_resend_rows={committed} confirmed=[42,50)"
    );
}

fn assert_blocked(outcome: &RecoveryOutcome) {
    assert!(!outcome.restore_complete);
    assert!(!outcome.reconciliation.complete);
    assert_eq!(outcome.reason, "CLIENT_RANGE_REVERSE_INVENTORY_REQUIRED");
    assert!(!outcome
        .diagnostics
        .bool_field("liability_recovered")
        .unwrap());
    assert!(!outcome
        .diagnostics
        .bool_field("narrow_personal_recovery_eligible")
        .unwrap());
}

fn reject_placement(f: &mut CoreFixture) {
    let proposal = core_proposal(f, 7, Side::Buy, "100", "1");
    let receipt = f
        .core
        .admit(
            &proposal,
            &f.logical,
            &f.mono,
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    let reason = if f.core.external_order_obligations().len() > 0 {
        "EXTERNAL_ORDER_RECONCILIATION_REQUIRED"
    } else {
        "CLIENT_RANGE_UNAVAILABLE"
    };
    assert_eq!(receipt.disposition.code(), Some(reason));
    assert!(receipt.order_refs.is_empty());
}

pub(super) fn second_writer(
    pg: &PgConfig,
    dir: &Path,
    cfg: &ServiceConfig,
    f: &mut CoreFixture,
) -> ! {
    let stream = format!("domain:{}", cfg.risk_domain);
    let config = recovery_config(pg, &stream, Some(dir.join("trades")), &cfg.boot_file, 100);
    assert_blocked(&restore(&config, &mut f.core).unwrap());
    assert_eq!(f.core.reserved_client_upper_bound(), Some(50));
    assert_eq!(f.core.stream_epoch(), 2);
    let mut outbox = JournalOutbox::new(stream.clone(), 2);
    outbox
        .resume_from_durable(f.core.seq(), f.core.last_event_id().unwrap())
        .unwrap();
    let (mut client, welcome) = connect(dir);
    outbox.session_started(&welcome).unwrap();
    if dir.join("scan-mode").exists() {
        multi::observe(f, cfg, dir, &mut client, &mut outbox);
    } else if dir.join("inventory").exists() {
        external::observe(f, cfg);
    } else {
        let req = request(f, &stream, Some(50), 50);
        f.core
            .reserve_client_range(req, &f.logical, &f.mono)
            .unwrap();
    }
    let events = f.core.drain_events();
    assert_eq!(events.len(), 1);
    outbox.produce(&events).unwrap();
    send(&mut client, &outbox);
    readback(pg, &stream, &events[0]);
    assert_eq!(outbox.durable_prefix(), events[0].sequence - 1);
    assert_eq!(f.core.reserved_client_upper_bound(), Some(50));
    reject_placement(f);
    std::fs::write(dir.join("second-commit"), []).unwrap();
    std::thread::sleep(Duration::from_secs(45));
    panic!("parent did not interrupt second writer before ACK");
}

impl Journal {
    pub(super) fn new(dir: &Path, pg: &PgConfig) -> Self {
        Self(JournalProcess::start(&dir.join("journal"), pg))
    }

    pub(super) fn check_restarts(
        &mut self,
        pg: &PgConfig,
        dir: &Path,
        cfg: &ServiceConfig,
        client: &str,
    ) {
        let stream = format!("domain:{}", cfg.risk_domain);
        let config = recovery_config(pg, &stream, Some(dir.join("trades")), &cfg.boot_file, 100);
        let opening = core_config_from_service(cfg).unwrap();
        assert_eq!(
            ClientOrderId::from_encoded(client)
                .unwrap()
                .decode_in(&cfg.client_namespace)
                .unwrap(),
            (42, ClientTag::Strategy(7))
        );
        if dir.join("scan-mode").exists() {
            return multi::check_restarts(&mut self.0, pg, dir, cfg, client);
        }
        let mut stale = core_fixture_config(opening.clone());
        stale.core = EconomicCore::from_state_json(
            &jsonutil::load(&dir.join("pre-reservation.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stale.core.seq(), 4);
        stale.core.set_stream_epoch(2);
        stale.core.begin_client_range_registration().unwrap();
        let req = request(&stale, &stream, None, stale.core.next_client_ordinal());
        assert!(stale
            .core
            .reserve_client_range(req, &stale.logical, &stale.mono)
            .is_err());
        reject_placement(&mut stale);
        assert!(stale.core.compact_recovery_image().is_err());
        eprintln!("B1 stale legacy snapshot D=4 prior_upper=unproved placement=blocked");

        self.0.restart();
        let mut second = spawn_writer(dir, true);
        second.wait_for(&dir.join("second-commit"));
        assert_eq!(second.0.try_wait().unwrap(), None);
        second.0.kill().unwrap();
        assert!(!second.0.wait().unwrap().success());
        self.0.restart();
        assert_eq!(journal_watermarks(pg, &stream), [(1, 5), (2, 6)]);
        assert_eq!(journal_row_count(pg, &stream), 6);
        for attempt in 1..=2 {
            let mut f = core_fixture_config(opening.clone());
            let outcome = restore(&config, &mut f.core).unwrap();
            assert_blocked(&outcome);
            assert_eq!(outcome.durable_prefix, 6);
            assert_eq!(f.core.stream_epoch(), 3);
            let inventory = dir.join("inventory").exists();
            assert_eq!(
                f.core.reserved_client_upper_bound(),
                Some(if inventory { 50 } else { 58 })
            );
            assert_eq!(f.core.last_session_client_ordinal(), None);
            assert!(f.core.order_by_client_id(client).is_none());
            let scope = &f.core.config().descriptor;
            let hint = f
                .core
                .client_tag_candidate(&scope.account, &scope.venue, client)
                .unwrap();
            assert_eq!(hint.slot, 7);
            assert_eq!(f.core.metrics().fills, 1);
            assert!(outcome.reconciliation.installed_fills.is_empty());
            if inventory {
                external::check(&mut f, cfg, client, attempt);
                reject_placement(&mut f);
                continue;
            }
            let overlap = request(&f, &stream, Some(50), 50);
            assert!(f
                .core
                .reserve_client_range(overlap, &f.logical, &f.mono)
                .is_err());
            reject_placement(&mut f);
            eprintln!("B1 recovery={attempt} second_crash_before_ack=true D=6 upper=58 candidate=7 attributed=false blocked={}", outcome.reason);
        }
        if !dir.join("inventory").exists() {
            self.check_empty_stream(pg, cfg);
        }
    }

    fn check_empty_stream(&self, pg: &PgConfig, cfg: &ServiceConfig) {
        let mut opening = core_config_from_service(cfg).unwrap();
        opening.descriptor.risk_domain =
            myrmeon_core::RiskDomainId::new(unique_tag("range-only")).unwrap();
        let stream = myrmeon_core::multidomain::journal_stream_id(&opening.descriptor.risk_domain);
        let mut f = core_fixture_config(opening.clone());
        let req = request(&f, &stream, Some(1), 1);
        let session = req.session_id;
        let event = f
            .core
            .reserve_client_range(req, &f.logical, &f.mono)
            .unwrap();
        let (mut socket, welcome) = self.0.connect();
        let mut outbox = JournalOutbox::new(stream.clone(), 1);
        outbox.resume_from_durable(0, Digest::ZERO).unwrap();
        outbox.session_started(&welcome).unwrap();
        let mut commit = |core: &mut EconomicCore| {
            outbox.produce(&core.drain_events()).unwrap();
            send(&mut socket, &outbox);
            apply_ack(&mut socket, &mut outbox, core.seq());
        };
        commit(&mut f.core);
        f.core
            .confirm_client_range(&readback(pg, &stream, &event))
            .unwrap();
        let recovery = recovery_config(pg, &stream, None, &cfg.boot_file, 100);
        let mut fresh = core_fixture_config(opening.clone());
        assert_blocked(&restore(&recovery, &mut fresh.core).unwrap());
        assert_eq!(fresh.core.orders().count(), 0);
        f.core
            .stop_for_command(
                "lane",
                "stop",
                "maintenance-upgrade-fixture",
                &f.logical,
                &f.mono,
            )
            .unwrap();
        commit(&mut f.core);
        let cut = ShutdownCut {
            scope: ScopeId::new("lane").unwrap(),
            writer_instance: session,
            shutdown_command: "exit".into(),
            stop_command: "stop".into(),
            gateway_facts: 0,
            venue_reports: 0,
            monitor_clients: Vec::new(),
            durable_prefix: f.core.seq(),
            durable_digest: f.core.last_event_id().unwrap(),
        };
        f.core
            .record_shutdown_boundary(&cut, &f.logical, &f.mono)
            .unwrap();
        commit(&mut f.core);
        let history = load_durable_epochs(&mut pg_connect(pg), &stream, None, 100).unwrap();
        let mut check = core_fixture_config(opening);
        replay_durable_epochs(&history, &mut check.core).unwrap();
        assert!(check.core.at_shutdown_boundary());
        assert_eq!(check.core.semantic_digest(), f.core.semantic_digest());
        assert_eq!(check.core.reserved_client_upper_bound(), Some(9));
        assert_eq!(check.core.last_session_client_ordinal(), None);
        assert!(
            myrmeon_runtime::recovery::restore_economic_state(&recovery, &mut check.core, 1)
                .is_err()
        );
        eprintln!(
            "B1 empty stream no tape blocked=true shutdown_marker_D=3 upper=9 last_used=none"
        );
        clean_stream(pg, &stream);
    }
}
