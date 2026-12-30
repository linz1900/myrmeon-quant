//! RC5. The real Service owns its opening and both recovery epochs.
//! A separate controlled writer supplies the original interrupted strategy
//! prefix. No cancellation record, manual command or offline venue tape is
//! presented to the recovering Service.
use super::*;
use myrmeon_runtime::jsonutil;
use serde_json::Value;

#[path = "journal_process.rs"]
mod journal_process;

fn service(dir: &Path, epoch: i64) -> (Process, Value) {
    let stderr = dir.join(format!("service-{epoch}.log"));
    let mut owner = Process(
        Command::new(env!("CARGO_BIN_EXE_myrmeon-trading-service"))
            .arg("--config")
            .arg(dir.join("service.json"))
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(data) = std::fs::read(dir.join("service-ready.json")) {
            if let Ok(row) = serde_json::from_slice::<Value>(&data) {
                if row["restore_epoch"] == epoch {
                    assert_eq!(row["mode"], "LIVE_CONTROLLED");
                    assert!(row["bind"].as_str().unwrap().starts_with("127.0.0.1:"));
                    assert!(owner.0.try_wait().unwrap().is_none());
                    return (owner, row);
                }
            }
        }
        assert!(
            Instant::now() < deadline && owner.0.try_wait().unwrap().is_none(),
            "Service epoch {epoch} failed: {}",
            std::fs::read_to_string(&stderr).unwrap()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn cut(owner: &mut Process) {
    assert!(owner.0.try_wait().unwrap().is_none());
    owner.0.kill().unwrap();
    assert!(!owner.0.wait().unwrap().success());
}

fn history(pg: &PgConfig, stream: &str) -> Vec<Value> {
    let rows = pg_connect(pg).simple_query(&format!(
        "SELECT epoch,sequence,payload::text FROM myrmeon_journal.journal_events WHERE stream_id = {} ORDER BY epoch,sequence",
        pg::quote_literal(stream))).unwrap();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let value: Value = serde_json::from_str(row[2].as_deref().unwrap()).unwrap();
            assert_eq!(
                row[0].as_deref().unwrap().parse::<u64>().unwrap(),
                value["stream_epoch"].as_u64().unwrap()
            );
            assert_eq!(row[1].as_deref().unwrap().parse::<usize>().unwrap(), i + 1);
            assert_eq!(value["sequence"], i + 1);
            value
        })
        .collect()
}

// Use the production live history reader, including identity and replay checks.
// The held order is on page two. Its obligation must be visible on page one.
fn verify_pages(dir: &Path, mode: &str, client: &str, order: &Value, prefix: usize) {
    let settled = matches!(mode, "canceled" | "alias");
    let disputed = matches!(mode, "missing" | "trade-gap");
    let page = |section: &str, offset| -> Value {
        let row = myrmeon_runtime::history::read_live(dir, section, offset, 1).unwrap();
        serde_json::from_str(&row.canonical_string()).unwrap()
    };
    let first = page("orders", 0);
    let target = page("orders", 1);
    let fill = page("fills", 0);
    let metrics = &first["execution_metrics"];
    assert_eq!(
        metrics,
        &serde_json::json!({
            "orders":2, "fills":1, "failed_orders":0, "partially_filled_orders":0,
            "unresolved_orders":usize::from(!settled), "unknown_orders":usize::from(disputed)
        })
    );
    for result in [&first, &target, &fill] {
        assert_eq!(result["source"], "journal");
        assert_eq!(result["order_scope"], "LIVE_STRATEGY");
        assert_eq!(result["strategy_id"], "s1");
        assert_eq!(result["durable_prefix"], prefix);
        assert_eq!(result["durable_digest"], first["durable_digest"]);
        assert_eq!(&result["execution_metrics"], metrics);
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
    }
    assert_eq!(first["next_offset"], 1);
    assert!(target["next_offset"].is_null() && fill["next_offset"].is_null());
    assert_eq!(first["data"][0]["state"], "FILLED");
    assert_eq!(first["data"][0]["id"], fill["data"][0]["order_id"]);
    assert_ne!(&first["data"][0]["id"], order);
    let row = &target["data"][0];
    assert_eq!(&row["id"], order);
    assert_eq!(row["client_order_id"], client);
    assert_eq!(
        row["state"],
        if settled {
            "CANCELED"
        } else if disputed {
            "UNKNOWN"
        } else {
            "ACKED"
        }
    );
    assert_eq!(row["liability"], if settled { "NONE" } else { "RESERVED" });
    assert_eq!(row["reserved_cash"], if settled { "0" } else { "100.1" });
    assert_eq!(row["released"], if settled { "100.1" } else { "0" });
    assert_eq!(row["writer_started"], true);
    assert_eq!(row["handed_off"], true);
    assert!(row.get("cancelable").is_none());
    if settled {
        assert!(row["cancel_state"].is_null());
    } else {
        assert_eq!(row["cancel_state"], "CANCEL_HISTORY_UNVERIFIED");
    }
}

fn exercise(mode: &str) {
    let _serial = serial_pg();
    let Some(pg) = pg_config() else {
        eprintln!("SKIP rc5 service: MYRMEON_TEST_PG_PORT not set");
        return;
    };
    assert_eq!(pg.host, "127.0.0.1");
    assert_eq!(pg.database, "interval_test");
    eprintln!("LIVE_PG rc5 service {mode}");
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        writer(&pg, Path::new(&dir), false, false);
    }
    ensure_schema(&pg);
    let dir = temp_dir("rc5-service");
    let _cleanup = Scratch(dir.clone());
    let domain = unique_tag("rc5-service");
    let stream = format!("domain:{domain}");
    std::fs::write(dir.join("cancel-mode"), mode).unwrap();
    let mut peer = start_peer(&dir, &domain, false);
    let journal = journal_process::JournalProcess::start(&dir, &pg);
    let settings = jsonutil::load(&dir.join("journal.json")).unwrap();
    let address = jsonutil::load(&dir.join("journal-ready.json")).unwrap();
    let path = dir.join("service.json");
    let config = jsonutil::load(&path)
        .unwrap()
        .set(
            "ready_file",
            Json::str(dir.join("service-ready.json").to_string_lossy()),
        )
        .set("boot_file", settings.get("boot_file").unwrap().clone())
        .set(
            "journal",
            Json::object()
                .set("addr", address.get("bind").unwrap().clone())
                .set("token", settings.get("token").unwrap().clone()),
        )
        .set(
            "recovery",
            Json::object()
                .set("pg", settings.get("pg").unwrap().clone())
                .set("max_events", Json::int(100)),
        );
    jsonutil::save(&path, &config).unwrap();
    let cfg = opening(&dir);
    assert_eq!(cfg.risk_domain, domain);
    assert!(cfg.journal_addr.starts_with("127.0.0.1:"));
    assert!(cfg.execution_authorizations.is_empty());
    // The interrupted writer's original proposal uses this exact identity.
    let mut manifest = myrmeon_core::strategy::StrategyManifest::with_defaults("s1").unwrap();
    manifest.strategy_version = "1".into();
    jsonutil::save(
        &dir.join("worker.json"),
        &Json::object()
            .set("strategy_id", Json::str("s1"))
            .set("manifest", manifest.to_json())
            .set("mode", Json::str(cfg.mode.as_str()))
            .set("logical_run", Json::str(&cfg.logical_run)),
    )
    .unwrap();
    let (mut first, ready) = service(&dir, 1);
    assert_eq!(ready["status"], "READY");
    cut(&mut first);
    assert!(history(&pg, &stream).is_empty());
    let mut sender = spawn_writer(&dir, false);
    sender.wait_for(&dir.join("handed-off"));
    peer.wait_for(&dir.join("cancel-held"));
    cut(&mut sender);
    let tape = || -> Vec<Value> {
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
    assert_eq!(delete["response"]["receipt"], true);
    let mut closed = history(&pg, &stream);
    assert_eq!(closed.len(), if mode == "alias" { 8 } else { 9 });
    assert!(closed
        .iter()
        .all(|e| !e["type"].as_str().unwrap().contains("CANCEL")));
    let order = closed
        .iter()
        .rev()
        .find(|e| e["type"] == "ORDER_INSTALLED")
        .unwrap()["order_ref"]
        .clone();
    assert!(!order.is_null());
    for epoch in 2..=3 {
        let n = tape().len();
        let (mut owner, ready) = service(&dir, epoch);
        let diag: Value =
            serde_json::from_slice(&std::fs::read(dir.join("status.recovery.json")).unwrap())
                .unwrap();
        let proof = &diag["liability_recovery"];
        eprintln!("rc5 service {mode} epoch={epoch} pid={} prefix={} end={} status={} stopped={} reason={} proof={}/{}/{}",
            owner.0.id(), ready["durable_prefix"], ready["recovery_correction_end"],ready["status"],ready["stopped"],
            ready["restore_reason"],proof["terminal_count"],proof["open_count"],proof["unknown_count"]);
        assert_eq!(ready["stopped"], true);
        assert_eq!(diag["account_authority"], "NATIVE_READ_ONLY");
        assert_eq!(diag["current_epoch"], epoch);
        assert_eq!(proof["native_collector_ran"], true);
        // After a durable cancellation the next epoch has no live target.
        let already_closed = epoch > 2 && matches!(mode, "canceled" | "alias");
        let targets = if already_closed { vec![] } else { vec![client] };
        assert_eq!(proof["expected_order_ids"], serde_json::json!(targets));
        assert_eq!(proof["order_count"], targets.len());
        let disputed = matches!(mode, "missing" | "trade-gap");
        assert_eq!(
            proof["terminal_count"],
            usize::from(epoch == 2 && matches!(mode, "canceled" | "alias"))
        );
        assert_eq!(proof["open_count"], usize::from(mode == "open"));
        assert_eq!(proof["unknown_count"], usize::from(disputed));
        if disputed {
            assert_eq!(ready["status"], "BLOCKED");
            assert_eq!(ready["restore_reason"], "VENUE_RECONCILIATION_INCOMPLETE");
        }
        assert_eq!(ready["durable_prefix"], closed.len());
        let end = ready["recovery_correction_end"].as_u64().unwrap() as usize;
        let deadline = Instant::now() + WAIT;
        // UNKNOWN may be appended by the first monitor after startup.
        while {
            let rows = history(&pg, &stream);
            rows.len() < end
                || (disputed
                    && !rows.iter().any(|r| {
                        r["order_ref"] == order
                            && r["type"] == "ORDER_ACKNOWLEDGED"
                            && r["payload"]["state"] == "UNKNOWN"
                    }))
        } {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let control = myrmeon_runtime::control_client::ControlClientConfig {
            addr: ready["bind"].as_str().unwrap().to_owned(),
            boot_file: cfg.boot_file.clone(),
            token: cfg.token.clone(),
            control_token: cfg.control_token.clone(),
            mode: cfg.mode,
            scope: ready["scope"].as_str().unwrap().to_owned(),
        };
        let status = myrmeon_runtime::control_client::status(
            &control,
            ready["boot_namespace"].as_str().unwrap(),
        )
        .unwrap();
        let hold = status
            .get("responsibilities")
            .unwrap()
            .get("reserved")
            .unwrap();
        let settled = matches!(mode, "canceled" | "alias");
        let expected = if settled {
            Json::array(vec![])
        } else {
            Json::array(vec![Json::object()
                .set("asset", Json::str("USDT"))
                .set("amount", Json::str("100.1"))])
        };
        assert_eq!(hold, &expected);
        eprintln!(
            "rc5 service {mode} epoch={epoch} reserve={}",
            hold.canonical_string()
        );
        cut(&mut owner);
        let after = history(&pg, &stream);
        assert!(after.starts_with(&closed));
        let new = &after[closed.len()..];
        eprintln!(
            "rc5 {mode} epoch={epoch} rows={:?} reads={:?}",
            new.iter()
                .map(|e| (&e["type"], &e["payload"]["state"]))
                .collect::<Vec<_>>(),
            tape()[n..]
                .iter()
                .map(|r| r["raw_request_line"]
                    .as_str()
                    .unwrap()
                    .split('?')
                    .next()
                    .unwrap())
                .collect::<Vec<_>>()
        );
        assert!(!new
            .iter()
            .any(|r| matches!(r["type"].as_str(), Some("ORDER_INSTALLED" | "FILL_APPLIED"))));
        assert!(end > closed.len() && end <= after.len());
        assert_eq!(after[end - 1]["type"], "RECOVERY_OBSERVED");
        assert!(new.iter().all(|e| e["stream_epoch"] == epoch));
        assert!(new
            .iter()
            .all(|e| !e["type"].as_str().unwrap().contains("CANCEL")));
        let terminal: Vec<_> = after
            .iter()
            .filter(|event| event["type"] == "ORDER_TERMINAL" && event["order_ref"] == order)
            .collect();
        assert_eq!(terminal.len(), usize::from(settled));
        if settled {
            assert_eq!(terminal[0]["payload"]["state"], "CANCELED");
            assert_eq!(terminal[0]["payload"]["released"], "100.1");
            assert_eq!(terminal[0]["stream_epoch"], 2);
        }
        verify_pages(&dir, mode, client, &order, after.len());
        assert_eq!(history(&pg, &stream), after);
        let rows = tape();
        assert!(rows[n..].iter().all(|r| r["method"] == "GET"));
        if epoch == 2 || !settled {
            let endpoint = |name: &str| {
                rows[n..].iter().any(|r| {
                    r["raw_request_line"]
                        .as_str()
                        .unwrap()
                        .starts_with(&format!("GET /api/v3/{name}?"))
                })
            };
            assert!(endpoint("order"));
            if mode != "missing" {
                assert!(endpoint("myTrades"));
            }
        }
        closed = after;
    }
    drop(peer.0.stdin.take());
    assert!(peer.0.wait().unwrap().success());
    let events = tape();
    assert!(events
        .iter()
        .all(|r| r["authenticated"] == true && r["tls"].as_str().unwrap().starts_with("TLS")));
    for method in ["POST", "DELETE"] {
        assert_eq!(events.iter().filter(|r| r["method"] == method).count(), 1);
    }
    assert!(!dir.join("duplicate-delete").exists());
    drop(journal);
    clean_stream(&pg, &stream);
}

#[test]
fn rc5_service_canceled() {
    exercise("canceled");
}

// Keep all recovery branches independent so one failed cut cannot mask the rest.
#[test]
fn rc5_service_open() {
    exercise("open");
}

#[test]
fn rc5_service_missing() {
    exercise("missing");
}

#[test]
fn rc5_service_trade_gap() {
    exercise("trade-gap");
}

#[test]
fn rc5_service_alias() {
    exercise("alias");
}
