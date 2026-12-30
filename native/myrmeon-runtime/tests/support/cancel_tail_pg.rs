//! RC5. A DELETE reaches the controlled peer, but no cancel event survives.
//! Only the parent inspects the independent peer tape.
use super::*;
use myrmeon_core::event::ApprovedOrderRef;
use myrmeon_runtime::gateway::SubmitAttemptOutcome;

pub(super) fn dispatch(
    live: CoreFixture,
    order: &ApprovedOrderRef,
    gateway: &GatewayWriter,
    clock: &AuthorityClockHandle,
    rx: &mpsc::Receiver<GatewayEvent>,
) {
    assert_eq!(live.core.pending_event_count(), 0);
    let mut proposal = gtc(&live, 2);
    proposal.actions = vec![Action::Cancel {
        venue: order.venue.clone(),
        instrument: order.instrument.clone(),
        target: order.logical_order_id,
    }];
    use myrmeon_core::multidomain::{
        AuthenticatedSession, MultiDomain, StrategyDomainAuthorization,
    };
    let session = AuthenticatedSession::new(
        live.strategy.clone(),
        "rc5",
        AccountId::new("acct-sim").unwrap(),
        live.core.auth_generation(),
    )
    .unwrap();
    let mut domains = MultiDomain::new("rc5", live.timeline.clone()).unwrap();
    let domain = domains.install_core_lane(live.core).unwrap();
    domains
        .install_strategy_authorization(&domain, StrategyDomainAuthorization::full(live.strategy))
        .unwrap();
    let now = clock.now();
    let admission = domains
        .admit_authenticated_prices(
            &session,
            &proposal,
            &live.logical,
            &now,
            &Default::default(),
            Some(now.ticks_ns + 5_000_000_000),
        )
        .unwrap()
        .admission;
    let [intent] = admission.cancel_intents.as_slice() else {
        panic!(
            "expected exactly one authorized cancel: {:?}",
            admission.receipt
        );
    };
    assert_eq!(intent.native_order_id(), Some("9001"));
    assert_eq!(
        gateway.submit_cancel(intent.clone(), clock.now().ticks_ns),
        SubmitAttemptOutcome::PendingHandoff
    );
    let GatewayEvent::Fact(fact) = rx.recv_timeout(WAIT).unwrap() else {
        panic!("missing cancel writer start");
    };
    assert_eq!(fact.kind, TransportKind::CancelWriterStarted);
    assert_eq!(fact.attempt_id, intent.attempt());
    let core = domains.core_mut(&domain).unwrap();
    core.install_transport_fact(&fact, &live.logical, &clock.now())
        .unwrap();
    assert!(core.pending_event_count() >= 2);
    // Leave decision and writer events entirely outside the durable prefix.
}

fn exercise_cut(mode: &str) {
    let _serial = serial_pg();
    let Some(pg) = pg_config() else {
        eprintln!("SKIP rc5: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    assert_eq!(pg.host, "127.0.0.1");
    assert_eq!(pg.database, "interval_test");
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        writer(&pg, Path::new(&dir), false, false);
    }
    eprintln!("LIVE_PG rc5 {mode}");
    ensure_schema(&pg);
    let dir = temp_dir("rc5");
    let _cleanup = Scratch(dir.clone());
    std::fs::write(dir.join("cancel-mode"), mode).unwrap();
    let domain = unique_tag("rc5");
    let stream = format!("domain:{domain}");
    let mut peer = start_peer(&dir, &domain, false);
    let cfg = opening(&dir);
    let mut sender = spawn_writer(&dir, false);
    sender.wait_for(&dir.join("handed-off"));
    peer.wait_for(&dir.join("cancel-held"));
    let tape = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.join("peer.jsonl"))
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    };
    let initial = tape();
    let post = initial.iter().find(|r| r["method"] == "POST").unwrap();
    let delete = initial.iter().find(|r| r["method"] == "DELETE").unwrap();
    let client = post["response"]["clientOrderId"].as_str().unwrap();
    assert_eq!(post["response"]["orderId"], 9001);
    assert_eq!(delete["params"]["origClientOrderId"], client);
    assert_ne!(delete["params"]["newClientOrderId"], client);
    assert_eq!(delete["response"]["receipt"], true);
    assert_eq!(delete["response"]["mode"], mode);
    assert_eq!(sender.0.try_wait().unwrap(), None);
    sender.0.kill().unwrap();
    assert!(!sender.0.wait().unwrap().success());
    let durable = if mode == "alias" { 8 } else { 9 };
    assert_eq!(journal_watermarks(&pg, &stream), [(1, durable)]);
    let config = recovery_config(&pg, &stream, None, &cfg.boot_file, 100);
    for restart in 1..=2 {
        let before = tape().len();
        let mut fresh = core_fixture_config(core_config_from_service(&cfg).unwrap());
        let result =
            BinanceTransport::controlled_spot_restore(&cfg, &config, &mut fresh.core, 2).unwrap();
        let order = fresh.core.order_by_client_id(client).unwrap();
        assert_eq!(order.venue_order_id.as_deref(), Some("9001"));
        assert_eq!((order.cancel_attempt, order.cancel_transport), (None, None));
        assert_eq!(fresh.core.metrics().fills, 1);
        assert_eq!(result.durable_prefix, durable);
        let events = tape();
        let reads = &events[before..];
        assert!(reads
            .iter()
            .all(|r| r["method"] == "GET" && r["authenticated"] == true));
        let statuses: Vec<_> = reads
            .iter()
            .filter(|r| {
                r["raw_request_line"]
                    .as_str()
                    .unwrap()
                    .contains("/api/v3/order?")
            })
            .collect();
        let status = statuses.last().unwrap();
        if mode == "alias" {
            assert_eq!(statuses.len(), 2);
            assert_eq!(statuses[0]["params"]["origClientOrderId"], client);
            assert_eq!(statuses[0]["response"]["code"], -2013);
            assert_eq!(
                status["params"]["origClientOrderId"],
                delete["params"]["newClientOrderId"]
            );
        } else {
            assert_eq!(statuses.len(), 1);
            assert_eq!(status["params"]["orderId"], "9001");
        }
        assert_eq!(
            status["response_status"],
            if mode == "missing" { 400 } else { 200 }
        );
        let trades = reads
            .iter()
            .filter(|r| {
                r["raw_request_line"]
                    .as_str()
                    .unwrap()
                    .contains("/api/v3/myTrades?")
            })
            .count();
        eprintln!("RC5 {mode} restart={restart} durable={} state={:?} reserved={} status={} trade_reads={trades} gate={} reason={}",
            result.durable_prefix, order.state, order.reserved_cash, status["response_status"],
            result.restore_complete, result.reason);
        let settled = matches!(mode, "canceled" | "alias");
        let history_gap = matches!(mode, "trade-gap" | "missing");
        assert_eq!(result.restore_complete, !history_gap);
        assert_eq!(fresh.core.cancel_tail_uncertain(&order.id), !settled);
        if mode != "missing" {
            assert_eq!(trades, 1);
            let history = reads
                .iter()
                .find(|r| {
                    r["raw_request_line"]
                        .as_str()
                        .unwrap()
                        .contains("/api/v3/myTrades?")
                })
                .unwrap();
            assert_eq!(history["params"]["orderId"], "9001");
            assert_eq!(
                history["response_status"],
                if mode == "trade-gap" { 503 } else { 200 }
            );
        }
        if settled {
            assert_eq!(order.state, myrmeon_core::oms::OrderState::Canceled);
            assert!(order.reserved_cash.is_zero());
        } else {
            assert!(order.is_open());
            assert_eq!(order.reserved_cash, Cash::parse("100.1").unwrap());
        }
        assert_eq!(journal_row_count(&pg, &stream), durable);
    }
    drop(peer.0.stdin.take());
    assert!(peer.0.wait().unwrap().success());
    let events = tape();
    assert!(events
        .iter()
        .all(|e| e["authenticated"] == true && e["tls"].as_str().unwrap().starts_with("TLS")));
    for method in ["POST", "DELETE"] {
        assert_eq!(events.iter().filter(|r| r["method"] == method).count(), 1);
    }
    assert!(!dir.join("duplicate-delete").exists());
    clean_stream(&pg, &stream);
}

#[test]
fn rc5_cancel_lost_tail_canceled() {
    exercise_cut("canceled");
}

#[test]
fn rc5_cancel_lost_tail_open() {
    exercise_cut("open");
}

#[test]
fn rc5_cancel_lost_tail_missing() {
    exercise_cut("missing");
}

// External alias and missing trade history exercise distinct recovery cuts.
#[test]
fn rc5_cancel_lost_tail_by_alias() {
    exercise_cut("alias");
}

#[test]
fn rc5_cancel_lost_tail_missing_trade_page() {
    exercise_cut("trade-gap");
}
