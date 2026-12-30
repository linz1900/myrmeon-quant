//! Durable, controlled Spot account discovery. Only B is submitted during
//! this test. The strategy and personal orders predate the lost tail.
use super::*;
use myrmeon_core::core::SpotInventoryScan;

pub(in super::super) fn install_desk(f: &mut CoreFixture) {
    f.core
        .allocate(
            &StrategyId::new("desk-tickets").unwrap(),
            &AssetId::new("USDT").unwrap(),
            Cash::parse("1000").unwrap(),
        )
        .unwrap();
}

pub(in super::super) fn prior_orders(f: &mut CoreFixture) {
    let strategy = f
        .core
        .admit(
            &gtc(f, 2),
            &f.logical,
            &f.mono,
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    let terms = Json::parse(
        r#"{
        "schema":"myrmeon-order-request/2","account_scope":"acct-sim","request_id":"prior-ticket",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,
        "policy_version":1,"deadline_ns":"60000000000","wait_policy":"NO_WAIT",
        "order":{"venue":"binance","product":"SPOT","instrument":"BTCUSDT",
        "side":"BUY","order_type":"LIMIT","time_in_force":"GTC","price":"100",
        "quantity_kind":"BASE","quantity":"1","fee_upper_bps":10}
    }"#,
    )
    .unwrap();
    let confirm = Json::object()
        .set("request_id", Json::str("prior-ticket"))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    f.core
        .submit_personal_request(&terms, &confirm, &f.logical, &f.mono)
        .unwrap();
    let ticket = f
        .core
        .admit_personal_request(
            "prior-ticket",
            &StrategyId::new("desk-tickets").unwrap(),
            1,
            Price::parse("100").unwrap(),
            &Default::default(),
            &f.logical,
            &f.mono,
        )
        .unwrap()
        .unwrap();
    for (order, client, id) in [
        (&strategy.order_refs[0], "acct.run-2", "9101"),
        (&ticket, "acct.run-3", "9102"),
    ] {
        assert_eq!(order.client_order_id.as_str(), client);
        let mut report = core_fill_report(f, client, "unused", "0", "100", "0");
        report.kind = VenueReportKind::Accepted;
        report.venue_order_id = id.into();
        report.native_trade_id = None;
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    }
}

fn read(dir: &Path, cfg: &ServiceConfig, stage: &str) -> SpotInventoryScan {
    std::fs::write(dir.join("scan-mode"), stage).unwrap();
    let scan = BinanceTransport::controlled_spot_scan(cfg).unwrap();
    assert_eq!(scan.pages.len(), if stage == "gap" { 1 } else { 2 });
    assert_eq!(scan.pages[0].next_cursor.as_deref(), Some("two"));
    scan
}

fn apply(f: &mut CoreFixture, scan: &SpotInventoryScan) {
    let before = f.core.ledger().to_state_json();
    let revision = f.core.financial_revision();
    assert!(f
        .core
        .observe_spot_inventory(scan, &f.logical, &f.mono)
        .unwrap());
    assert!(!f
        .core
        .observe_spot_inventory(scan, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(f.core.pending_event_count(), 1);
    assert_eq!(f.core.financial_revision(), revision + 1);
    assert_eq!(f.core.ledger().to_state_json(), before);
    assert_eq!(f.core.metrics().fills, 1);
}

fn append(f: &mut CoreFixture, client: &mut TcpStream, outbox: &mut JournalOutbox) {
    let events = f.core.drain_events();
    assert_eq!(events.len(), 1);
    outbox.produce(&events).unwrap();
    send(client, outbox);
    apply_ack(client, outbox, f.core.seq());
}

fn check(core: &EconomicCore, stage: &str) {
    check_observation(core, stage, core.spot_inventory().unwrap());
}

fn check_observation(core: &EconomicCore, stage: &str, snapshot: &Json) {
    let unknown = matches!(stage, "unknown" | "later" | "partial");
    let complete = stage != "gap";
    let timeout = stage == "timeout";
    let bounded = complete && !unknown && !timeout;
    assert_eq!(snapshot.bool_field("open_orders_complete"), Ok(complete));
    assert_eq!(snapshot.bool_field("history_proven"), Ok(false));
    assert_eq!(
        snapshot.bool_field("bounded"),
        Ok(bounded),
        "{:?}",
        snapshot.get("restrictions")
    );
    let locals = snapshot
        .get("matched_local_orders")
        .unwrap()
        .as_object()
        .unwrap();
    let uncertain = snapshot
        .get("uncertain_local_orders")
        .unwrap()
        .as_object()
        .unwrap();
    assert_eq!(
        locals.len(),
        if timeout { 1 } else { 2 },
        "{:?}",
        snapshot.get("basis")
    );
    assert_eq!(uncertain.len(), usize::from(timeout));
    let restrictions = snapshot.get("restrictions").unwrap().as_array().unwrap();
    assert_eq!(
        restrictions.contains(&Json::str("BOUND_LOCAL_STATE_UNCERTAIN")),
        timeout
    );
    for (id, owner) in [("9101", "s1"), ("9102", "desk-tickets")] {
        let records = if timeout && id == "9101" {
            uncertain
        } else {
            locals
        };
        assert!(records
            .values()
            .any(
                |row| row.get("native_key").unwrap().str_field("native_id") == Ok(id)
                    && row.str_field("strategy") == Ok(owner)
            ));
    }
    let count = if !complete {
        1
    } else if unknown {
        4
    } else {
        3
    };
    assert_eq!(core.external_order_obligations().len(), count);
    assert!(!core.external_order_obligations().any(|row| row
        .get("native_key")
        .unwrap()
        .str_field("native_id")
        == Ok("9101")));
    assert_eq!(core.shutdown_obligations().len(), count + 2);
    assert!(core.has_unresolved_settlement());
    assert!(core
        .external_order_obligations()
        .all(|row| row.str_field("attribution") == Ok("EXTERNAL")
            && row.get("strategy").is_none()
            && row.get("logical_order_id").is_none()));
    let order = |id: &str| {
        core.external_order_obligations()
            .find(|row| row.get("native_key").unwrap().str_field("native_id") == Ok(id))
            .unwrap()
    };
    assert_eq!(order("9001").str_field("required_hold"), Ok("100.1"));
    if complete {
        assert_eq!(
            order("9201").str_field("current_client_id"),
            Ok("acct.run-3")
        );
        assert_eq!(
            order("9202").str_field("current_client_id"),
            Ok("acct.run-2")
        );
    }
    if unknown {
        assert_eq!(
            core.external_order_obligations()
                .filter(|row| row.str_field("reason") == Ok("INCOMPLETE_KEY"))
                .count(),
            1
        );
    }
    let resources = snapshot.get("resources").unwrap();
    let base = resources.get("BTC").unwrap();
    let quote = resources.get("USDT").unwrap();
    assert_eq!(quote.str_field("local_reserved"), Ok("200.2"));
    assert_eq!(quote.str_field("local_required"), Ok("200.2"));
    assert_eq!(quote.str_field("total"), Ok("9899.9"));
    if stage == "partial" {
        let row = order("9201");
        assert_eq!(row.str_field("native_status"), Ok("PARTIALLY_FILLED"));
        assert_eq!(row.str_field("remaining_qty"), Ok("0.8"));
        assert_eq!(row.str_field("required_hold"), Ok("80.08"));
        let reasons = snapshot.get("restrictions").unwrap().as_array().unwrap();
        assert!(reasons.contains(&Json::str("UNCLAIMED_EXECUTION")));
        assert!(reasons.contains(&Json::str("BALANCE_MISMATCH")));
        for (name, value) in [
            ("external_principal", "180"),
            ("external_fee", "0.18"),
            ("lock_overlap", "380"),
            ("additional_hold", "0.38"),
            ("effective_hold", "380.38"),
        ] {
            assert_eq!(quote.str_field(name), Ok(value), "{name}");
        }
    } else if complete {
        for (name, value) in [
            ("external_principal", "200"),
            ("external_fee", "0.2"),
            ("lock_overlap", "400"),
            ("additional_hold", "0.4"),
            ("effective_hold", "400.4"),
        ] {
            assert_eq!(quote.str_field(name), Ok(value), "{name}");
        }
        assert_eq!(base.str_field("total"), Ok("6"));
        assert_eq!(base.str_field("effective_hold"), Ok("2"));
        assert_eq!(base.str_field("additional_hold"), Ok("0"));
    }
    if bounded {
        assert_eq!(base.str_field("usable"), Ok("4"));
        assert_eq!(quote.str_field("usable"), Ok("9499.5"));
    } else {
        assert_eq!(base.get("usable"), Some(&Json::Null));
        assert_eq!(quote.get("usable"), Some(&Json::Null));
    }
}

pub(super) fn observe(
    f: &mut CoreFixture,
    cfg: &ServiceConfig,
    dir: &Path,
    client: &mut TcpStream,
    outbox: &mut JournalOutbox,
) {
    let gap = read(dir, cfg, "gap");
    apply(f, &gap);
    check(&f.core, "gap");
    append(f, client, outbox);
    images(f, "gap");
    let complete = read(dir, cfg, "complete");
    for (index, name, value) in [
        (1, "clientOrderId", "acct.run-3"),
        (2, "price", "98"),
        (1, "origQty", "2"),
    ] {
        let mut bad = complete.clone();
        let row = &mut bad.pages[0].orders[index];
        *row = row.clone().set(name, Json::str(value));
        let before = f.core.semantic_digest();
        assert!(f
            .core
            .observe_spot_inventory(&bad, &f.logical, &f.mono)
            .is_err());
        assert_eq!(before, f.core.semantic_digest());
    }
    apply(f, &complete);
    check(&f.core, "complete");
    eprintln!(
        "RV1 signed gap D={} complete before crash, external=3 local=2 USDT=9499.5 BTC=4",
        outbox.durable_prefix()
    );
}

fn images(f: &CoreFixture, stage: &str) {
    for image in [
        f.core.recovery_image().unwrap(),
        f.core.compact_recovery_image().unwrap(),
    ] {
        let restored = EconomicCore::from_recovery_image(image).unwrap();
        check(&restored, stage);
        assert_eq!(f.core.semantic_digest(), restored.semantic_digest());
    }
}

pub(super) fn check_restarts(
    journal: &mut JournalProcess,
    pg: &PgConfig,
    dir: &Path,
    cfg: &ServiceConfig,
    client: &str,
) {
    let stream = format!("domain:{}", cfg.risk_domain);
    let config = recovery_config(pg, &stream, Some(dir.join("trades")), &cfg.boot_file, 100);
    let base = journal_row_count(pg, &stream);
    assert!(base > 5);
    journal.restart();
    let mut second = spawn_writer(dir, true);
    second.wait_for(&dir.join("second-commit"));
    assert_eq!(second.0.try_wait().unwrap(), None);
    second.0.kill().unwrap();
    assert!(!second.0.wait().unwrap().success());
    journal.restart();
    assert_eq!(journal_watermarks(pg, &stream), [(1, base), (2, base + 2)]);
    let recover = |stage: &str, expected: u64| {
        let mut f = core_fixture_config(core_config_from_service(cfg).unwrap());
        install_desk(&mut f);
        let result = restore(&config, &mut f.core).unwrap();
        assert_blocked(&result);
        assert_eq!(result.durable_prefix, expected);
        assert_eq!(f.core.seq(), expected);
        assert_eq!(f.core.metrics().fills, 1);
        assert!(result.reconciliation.installed_fills.is_empty());
        assert!(f.core.order_by_client_id(client).is_none());
        assert_eq!(f.core.reserved_client_upper_bound(), Some(50));
        check(&f.core, stage);
        images(&f, stage);
        assert!(f.core.begin_client_range_registration().is_err());
        let same = read(dir, cfg, stage);
        assert!(!f
            .core
            .observe_spot_inventory(&same, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(f.core.pending_event_count(), 0);
        f
    };
    let mut f = recover("complete", base + 2);
    let mut outbox = JournalOutbox::new(stream.clone(), 3);
    outbox
        .resume_from_durable(f.core.seq(), f.core.last_event_id().unwrap())
        .unwrap();
    let (mut socket, welcome) = connect(dir);
    outbox.session_started(&welcome).unwrap();
    // A failed status read has no new native ID. The earlier ACK established
    // 9101 independently and its reservation survives the uncertainty.
    let mut report = core_fill_report(&f, "acct.run-2", "unused", "0", "100", "0");
    report.native_trade_id = None;
    report.kind = VenueReportKind::Unknown;
    report.venue_order_id.clear();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    append(&mut f, &mut socket, &mut outbox);
    apply(&mut f, &read(dir, cfg, "timeout"));
    check(&f.core, "timeout");
    append(&mut f, &mut socket, &mut outbox);
    drop(socket);
    journal.restart();
    let mut f = recover("timeout", base + 4);
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(f.core.stream_epoch(), 4);
    let mut outbox = JournalOutbox::new(stream.clone(), 4);
    outbox
        .resume_from_durable(f.core.seq(), f.core.last_event_id().unwrap())
        .unwrap();
    let (mut socket, welcome) = connect(dir);
    outbox.session_started(&welcome).unwrap();
    report.kind = VenueReportKind::Accepted;
    report.venue_order_id = "9101".into();
    // Replaying the original ACK is not fresh confirmation.
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.pending_event_count(), 0);
    assert_eq!(
        f.core
            .order_by_client_id("acct.run-2")
            .unwrap()
            .state
            .as_str(),
        "UNKNOWN"
    );
    f.logical.ticks_ns += 1;
    report.time = f.logical.clone();
    report.provenance = "fixture:status-after-timeout".into();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core
            .order_by_client_id("acct.run-2")
            .unwrap()
            .state
            .as_str(),
        "ACKED"
    );
    append(&mut f, &mut socket, &mut outbox);
    // ACK restores the order. The earlier cut survives only as history.
    assert!(f.core.spot_inventory().is_none());
    check_observation(&f.core, "timeout", f.core.last_spot_inventory().unwrap());
    for stage in ["recovered", "unknown", "later", "partial"] {
        apply(&mut f, &read(dir, cfg, stage));
        check(&f.core, stage);
        append(&mut f, &mut socket, &mut outbox);
        images(&f, stage);
    }
    drop(socket);
    journal.restart();
    assert_eq!(
        journal_watermarks(pg, &stream),
        [(1, base), (2, base + 2), (3, base + 4), (4, base + 9)]
    );
    assert_eq!(journal_row_count(pg, &stream), base + 9);
    let mut last = recover("partial", base + 9);
    reject_placement(&mut last);
    eprintln!(
        "RV1 native=9101 ACK->UNKNOWN->scan D={} compact->ACK->new scan D={} external_copies=0 hold_once=true",
        base + 4,
        base + 6
    );
    eprintln!("RV1 PG base={base} complete D={} unknown retained D={} partial D={} full+compact=true unclaimed_fill=0.2 no_release=true",base+2,base+8,base+9);
}

pub(in super::super) fn check_tape(events: &[serde_json::Value]) {
    let reads: Vec<_> = events.iter().filter(|e| e["method"] == "GET").collect();
    assert_eq!(reads.len(), 40);
    for (i, cut) in reads.chunks_exact(4).enumerate() {
        for (j, route) in ["account", "openOrders", "openOrders", "account"]
            .iter()
            .enumerate()
        {
            let event = cut[j];
            assert!(event["raw_request_line"]
                .as_str()
                .unwrap()
                .starts_with(&format!("GET /api/v3/{route}?")));
            assert_eq!(event["authenticated"], true);
            assert!(event["tls"].as_str().unwrap().starts_with("TLS"));
            assert_eq!(
                event["response_status"],
                if i == 0 && j == 2 { 503 } else { 200 }
            );
            assert!(!["symbol", "orderId", "origClientOrderId"]
                .iter()
                .any(|name| event["params"].get(*name).is_some()));
            if j == 2 {
                assert_eq!(event["params"]["cursor"], "two");
            }
        }
    }
    eprintln!("RV1 paged scans=10 signed GETs=40 missing second page=503 POSTs=1 DELETEs=0");
}
