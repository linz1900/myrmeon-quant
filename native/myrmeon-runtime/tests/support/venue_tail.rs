//! B1. A real process loses a zero-fill, peer-accepted order. The observer owns
//! the HTTPS receipt. Only the durable prefix and trade tape reach restore().

use super::*;
use myrmeon_core::event::{Disposition, TransportKind};
use myrmeon_core::ids::ClientOrderId;
use myrmeon_core::native_order::NativeOrder;
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle};
use myrmeon_runtime::adapter::VenueAdapterEvent;
use myrmeon_runtime::binance::BinanceTransport;
use myrmeon_runtime::gateway::{
    GatewayEvent, GatewayWriter, GatewayWriterConfig, VenueTransport, WRITER_ID_PREFIX,
};
use myrmeon_runtime::service::{core_config_from_service, ServiceConfig};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const CHILD_DIR: &str = "MYRMEON_TEST_B1_WRITER_DIR";
const WAIT: Duration = Duration::from_secs(15);

#[cfg(feature = "client-range-fixtures")]
#[path = "client_range_pg.rs"]
mod range_pg;
#[cfg(feature = "client-range-fixtures")]
#[path = "cancel_tail_pg.rs"]
mod cancel_tail;
#[cfg(feature = "client-range-fixtures")]
#[path = "strategy_service_pg.rs"]
mod strategy_service;

struct Process(Child);

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Process {
    fn wait_for(&mut self, marker: &Path) {
        let limit = Instant::now() + WAIT;
        while !marker.exists() {
            assert_eq!(
                self.0.try_wait().unwrap(),
                None,
                "missing {}",
                marker.display()
            );
            assert!(
                Instant::now() < limit,
                "timed out waiting for {}",
                marker.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn opening(dir: &Path) -> ServiceConfig {
    let cfg = ServiceConfig::load(&dir.join("service.json")).unwrap();
    assert_eq!(cfg.mode, Mode::LiveControlled);
    assert!(cfg.venue_addr.starts_with("127.0.0.1:"));
    cfg
}

fn gtc(f: &CoreFixture, slot: u32) -> DecisionProposal {
    let mut proposal = core_proposal(f, slot, Side::Buy, "100", "1");
    proposal.actions = vec![Action::PlaceNative {
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        qty: Qty::parse("1").unwrap(),
        price: Price::parse("100").unwrap(),
        reduce_only: false,
        total_pusd: None,
        native_order: NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    proposal
}

fn writer(pg: &PgConfig, dir: &Path, lose_ack: bool, reserved: bool) -> ! {
    let cfg = opening(dir);
    let stream = format!("domain:{}", cfg.risk_domain);
    let mut live = core_fixture_config(core_config_from_service(&cfg).unwrap());
    let paged = dir.join("scan-mode").exists();
    #[cfg(feature = "client-range-fixtures")]
    if paged {
        range_pg::multi::install_desk(&mut live);
    }
    #[cfg(feature = "client-range-fixtures")]
    if reserved && std::env::var_os("MYRMEON_TEST_B1_SECOND").is_some() {
        range_pg::second_writer(pg, dir, &cfg, &mut live);
    }
    let (qty, fee) = if paged { ("1", "0.1") } else { ("2", "0.2") };
    let (a, _) = admit_order(&mut live, 0, qty);
    fill_order(&mut live, &a, "simt-a", qty, "100", fee);
    assert_eq!(live.core.pending_event_count(), 4);
    write_tape(&dir.join("trades"), &[(&a, "simt-a", qty, "100", fee)]);
    #[cfg(feature = "client-range-fixtures")]
    if paged {
        range_pg::multi::prior_orders(&mut live);
    }
    let mut prefix = live.core.drain_events();
    if reserved {
        #[cfg(feature = "client-range-fixtures")]
        range_pg::first_writer(pg, dir, &stream, &mut live, &prefix);
        #[cfg(not(feature = "client-range-fixtures"))]
        unreachable!();
    } else if lose_ack {
        write_durable_prefix(pg, &stream, &[(1, std::mem::take(&mut prefix))]);
    }

    let clock = AuthorityClockHandle::new("boot-test");
    let (reports, incoming) = mpsc::channel();
    let transport = BinanceTransport::new(
        &cfg,
        cfg.binance.as_ref().unwrap(),
        Arc::new(move |event| reports.send(event).is_ok()),
        false,
    )
    .unwrap();
    let mut config = GatewayWriterConfig::new(
        format!("{WRITER_ID_PREFIX}-b1"),
        cfg.mode,
        &cfg.account,
        transport.endpoint(),
    );
    config.initial_auth_generation = live.core.auth_generation();
    config.risk_domain = Some(myrmeon_core::ids::RiskDomainId::new(cfg.risk_domain.clone()).unwrap());
    let (facts, rx) = mpsc::channel();
    let gateway = GatewayWriter::spawn(
        config,
        transport,
        clock.clone(),
        Box::new(move |event| facts.send(event).unwrap()),
    );
    let proposal = gtc(&live, 1);
    let price = Price::parse("100").unwrap();
    let decision = live
        .core
        .admit(&proposal, &live.logical, &clock.now(), Some(price))
        .unwrap();
    assert_eq!(decision.disposition, Disposition::Accepted, "{decision:?}");
    let b = &decision.order_refs[0];
    assert!(gateway.submit(b.clone(), clock.now().ticks_ns));
    for expected in [TransportKind::WriterStarted, TransportKind::HandedOff] {
        let event = rx.recv_timeout(WAIT).unwrap();
        let GatewayEvent::Fact(fact) = event else {
            panic!("gateway failure: {event:?}")
        };
        assert_eq!(fact.kind, expected);
        assert_eq!(fact.logical_order_id, b.logical_order_id);
        live.core
            .install_transport_fact(&fact, &live.logical, &clock.now())
            .unwrap();
    }
    if lose_ack {
        assert!(incoming.try_recv().is_err());
    } else {
        let VenueAdapterEvent::Reports(batch) = incoming.recv_timeout(WAIT).unwrap() else {
            panic!("expected venue acknowledgement");
        };
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].kind, VenueReportKind::Accepted);
        assert_eq!(batch[0].client_order_id, b.client_order_id.as_str());
        assert_eq!(batch[0].venue_order_id, "9001");
        let before_ack = prefix.len() + live.core.pending_event_count();
        live.core
            .apply_report(&batch[0], &live.logical, &clock.now())
            .unwrap();
        prefix.extend(live.core.drain_events());
        if std::fs::read_to_string(dir.join("cancel-mode")).is_ok_and(|mode| mode == "alias") {
            assert_eq!(prefix.len(), before_ack + 1);
            prefix.truncate(before_ack);
        }
        write_durable_prefix(pg, &stream, &[(1, prefix)]);
    }
    assert_eq!(gateway.send_started_count(), 1);
    #[cfg(feature = "client-range-fixtures")]
    if dir.join("cancel-mode").exists() {
        assert!(!reserved && !lose_ack);
        cancel_tail::dispatch(live, b, &gateway, &clock, &rx);
    }
    // No local order, identifier or mapping is written by the barrier.
    std::fs::write(dir.join("handed-off"), []).unwrap();
    std::thread::sleep(Duration::from_secs(45));
    panic!("parent did not interrupt writer");
}

fn spawn_writer(dir: &Path, second: bool) -> Process {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD_DIR, dir)
        .env_remove("MYRMEON_TEST_B1_SECOND");
    if second {
        command.env("MYRMEON_TEST_B1_SECOND", "1");
    }
    Process(command.spawn().unwrap())
}

fn start_peer(dir: &Path, domain: &str, lose_ack: bool) -> Process {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/binance_fixture/venue_tail.py");
    let python = std::env::var_os("MYRMEON_TEST_PYTHON").unwrap_or_else(|| "python".into());
    let mut peer = Command::new(python);
    peer.arg("-B")
        .arg(script)
        .arg(dir)
        .arg(domain)
        .arg(if lose_ack { "hold" } else { "ack" })
        .stdin(Stdio::piped());
    for field in ["HOST", "PORT", "DATABASE", "USER", "PASSWORD"] {
        peer.env_remove(format!("MYRMEON_TEST_PG_{field}"));
    }
    let mut peer = Process(peer.spawn().unwrap());
    peer.wait_for(&dir.join("ready"));
    peer
}

#[derive(PartialEq)]
enum Probe {
    None,
    Single,
    Paged,
}

fn exercise(lose_ack: bool, reserved: bool, probe: Probe) {
    let _serial = serial_pg();
    let Some(pg) = pg_config() else {
        eprintln!("SKIP venue_tail: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    assert_eq!(pg.host, "127.0.0.1");
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        writer(&pg, Path::new(&dir), lose_ack, reserved);
    }
    eprintln!("LIVE_PG venue_tail lose_ack={lose_ack} reserved={reserved}");
    if !reserved {
        ensure_schema(&pg);
    }
    let dir = temp_dir("b1");
    let _cleanup = Scratch(dir.clone());
    if probe == Probe::Paged {
        std::fs::write(dir.join("scan-mode"), "gap").unwrap();
    }
    #[cfg(feature = "client-range-fixtures")]
    let mut journal = reserved.then(|| range_pg::Journal::new(&dir, &pg));
    let domain = unique_tag("b1");
    let stream = format!("domain:{domain}");
    let mut peer = start_peer(&dir, &domain, lose_ack);
    let cfg = opening(&dir);
    let mut sender = spawn_writer(&dir, false);
    sender.wait_for(&dir.join("handed-off"));
    if lose_ack {
        peer.wait_for(&dir.join("reply-held"));
    }
    let tape = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.join("peer.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let initial = tape();
    let post = &initial[0];
    assert_eq!(post["method"], "POST");
    assert_eq!(post["authenticated"], true);
    assert!(post["tls"].as_str().unwrap().starts_with("TLS"));
    assert_eq!(post["response_status"], 200);
    let order = &post["response"];
    assert_eq!(order["status"], "NEW");
    assert_eq!(order["orderId"], 9001);
    assert_eq!(order["timeInForce"], "GTC");
    assert_eq!(order["executedQty"], "0");
    assert!(order["fills"].as_array().unwrap().is_empty());
    let client = order["clientOrderId"].as_str().unwrap();
    assert_eq!(post["params"]["newClientOrderId"], client);
    assert_eq!(sender.0.try_wait().unwrap(), None);
    sender.0.kill().unwrap();
    assert!(!sender.0.wait().unwrap().success());

    let rows = journal_row_count(&pg, &stream);
    assert_eq!(journal_watermarks(&pg, &stream), [(1, rows)]);
    assert_eq!(
        rows,
        if probe == Probe::Paged {
            let before = std::fs::read_to_string(dir.join("reserved-prefix")).unwrap();
            before.parse::<u64>().unwrap()
        } else if reserved {
            5
        } else if lose_ack {
            4
        } else {
            9
        }
    );
    let present = pg_connect(&pg).simple_query(&format!(
        "SELECT EXISTS(SELECT FROM myrmeon_journal.journal_events WHERE stream_id={} AND position({} in payload::text)>0)",
        pg::quote_literal(&stream), pg::quote_literal(client)
    )).unwrap();
    assert_eq!(
        present[0][0].as_deref(),
        Some(if lose_ack { "f" } else { "t" })
    );
    if reserved {
        if probe == Probe::Single {
            std::fs::write(dir.join("inventory"), []).unwrap();
        }
        #[cfg(feature = "client-range-fixtures")]
        journal
            .as_mut()
            .unwrap()
            .check_restarts(&pg, &dir, &cfg, client);
    } else {
        check_legacy(&pg, &dir, &cfg, &stream, client, lose_ack, rows);
    }
    drop(peer.0.stdin.take());
    assert!(peer.0.wait().unwrap().success());
    let events = tape();
    assert_eq!(events.iter().filter(|e| e["method"] == "POST").count(), 1);
    assert!(!events.iter().any(|e| e["method"] == "DELETE"));
    #[cfg(feature = "client-range-fixtures")]
    if probe == Probe::Paged {
        range_pg::multi::check_tape(&events);
    }
    if probe == Probe::Single {
        let reads: Vec<_> = events.iter().filter(|e| e["method"] == "GET").collect();
        assert_eq!(reads.len(), 9);
        for scan in reads.chunks_exact(3) {
            for (event, route) in scan.iter().zip(["account", "openOrders", "account"]) {
                assert!(event["raw_request_line"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("GET /api/v3/{route}?")));
                assert_eq!(event["authenticated"], true);
                assert_eq!(event["response_status"], 200);
                assert!(event["params"].get("symbol").is_none());
                assert!(event["params"].get("orderId").is_none());
                assert!(event["params"].get("origClientOrderId").is_none());
            }
        }
        eprintln!("RV1 complete account scans=3 signed GETs=9 POSTs=1 DELETEs=0");
    }
    eprintln!(
        "B1 peer={} authenticated=true posts=1 deletes=0 status=NEW fills=0",
        post["tls"]
    );
    clean_stream(&pg, &stream);
}

fn check_legacy(
    pg: &PgConfig,
    dir: &Path,
    cfg: &ServiceConfig,
    stream: &str,
    client: &str,
    lose_ack: bool,
    rows: u64,
) {
    let config = recovery_config(pg, stream, Some(dir.join("trades")), &cfg.boot_file, 100);
    for attempt in 1..=2 {
        let mut fresh = core_fixture_config(core_config_from_service(cfg).unwrap());
        let outcome = restore(&config, &mut fresh.core).unwrap();
        assert_eq!(outcome.durable_prefix, rows);
        assert_eq!(outcome.reconciliation.tape_records, 1);
        assert!(outcome.reconciliation.installed_fills.is_empty());
        assert_eq!(fresh.core.metrics().fills, 1);
        let local = fresh.core.order_by_client_id(client);
        let next = fresh.core.next_client_ordinal();
        let collision = ClientOrderId::new(&cfg.client_namespace, next)
            .unwrap()
            .as_str()
            == client;
        if lose_ack {
            assert!(local.is_none(), "trade-only replay cannot invent an owner");
            if outcome.restore_complete || collision {
                eprintln!("B1 GAP: trade-only restore cannot prove reverse inventory or a safe upper bound");
            }
        } else {
            assert!(!outcome.restore_complete);
            assert!(local.unwrap().reserved_cash.is_positive());
            assert_eq!(outcome.reconciliation.unknown_open_orders, [client]);
            assert!(!collision);
        }
        eprintln!(
            "B1 restart={attempt} lose_ack={lose_ack} D={rows} client={client} local={} restore_complete={} next={next} collision={collision} unknown={:?} core_diagnostic_can_send={}",
            local.is_some(), outcome.restore_complete, outcome.reconciliation.unknown_open_orders,
            outcome.reconciliation.core_can_send
        );
    }
    assert_eq!(journal_row_count(pg, stream), rows);
}

#[test]
fn acknowledged_gtc_survives_crash() {
    exercise(false, false, Probe::None);
}

#[test]
fn venue_only_gtc_after_writer_death() {
    exercise(true, false, Probe::None);
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn reserved_gtc_after_two_writer_deaths() {
    exercise(true, true, Probe::None);
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn rv1_external_gtc_survives_two_writer_deaths_without_attribution() {
    exercise(true, true, Probe::Single);
}

#[cfg(feature = "client-range-fixtures")]
#[test]
fn inventory_multi_spot_after_two_writer_deaths() {
    exercise(true, true, Probe::Paged);
}
