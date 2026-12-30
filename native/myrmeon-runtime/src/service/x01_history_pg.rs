use super::*;
use crate::{history, journal, recovery::RecoveryConfig};
use myrmeon_core::event::DomainEventType;
use myrmeon_core::state::{capital_to_json, limits_to_json};
use myrmeon_platform::{
    clock::boot_namespace,
    ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole},
};
use std::{
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
};

const TOKEN: &str = "x01-disposable-journal";
const CHILD: &str = "MYRMEON_X01_JOURNAL_CHILD";

const LANE: &str = "x01-history";
const CHILD_TEST: &str = "x01_pg_replacement_history";
include!("rv5_paused_fills/guarded_journal.rs");

// Re-open the controlled Spot desk through the real service config parser.
// Neither the Service nor any venue client is launched.
fn write_opening(lane: &Path, config: &ServiceConfig, journal_addr: SocketAddr) {
    assert_eq!(config.mode, Mode::LiveControlled);
    let limits =
        limits_to_json(&config.limits).set("confirmed_position_basis", Json::str("SPOT_REFERENCE"));
    let mut sources = Json::object().set("capital.cap", Json::str("EXPLICIT"));
    for key in limits.as_object().unwrap().keys() {
        sources = sources.set(key, Json::str("EXPLICIT"));
    }
    let domain = Json::object()
        .set("domain_id", Json::str(&config.domain_id))
        .set("risk_domain", Json::str(&config.risk_domain))
        .set("account", Json::str(&config.account))
        .set("venue", Json::str(&config.venue_name))
        .set("instrument", Json::str(&config.instrument))
        .set("product", Json::str(config.product.as_str()));
    let mut balances = Json::object();
    for (asset, cash) in &config.balances {
        balances = balances.set(asset, Json::str(cash.to_canonical()));
    }
    let allocations = config
        .allocations
        .iter()
        .map(|(strategy, asset, amount)| {
            Json::object()
                .set("strategy", Json::str(strategy))
                .set("asset", Json::str(asset))
                .set("amount", Json::str(amount.to_canonical()))
        })
        .collect();
    let venue = Json::object()
        .set("adapter", Json::str("BINANCE_NATIVE_LOOPBACK"))
        .set("addr", Json::str("127.0.0.1:1"))
        .set("ca_der", Json::str("unused"))
        .set("fixture_credentials", Json::str("unused"));
    let opening = Json::object()
        .set("account_schema", Json::str(ACCOUNT_SCHEMA))
        .set("mode", Json::str(config.mode.as_str()))
        .set("bind", Json::str("127.0.0.1:0"))
        .set("token", Json::str(TOKEN))
        .set("control_token", Json::str("x01-disposable-control"))
        .set(
            "boot_file",
            Json::str(lane.join("boot.txt").to_str().unwrap()),
        )
        .set(
            "ready_file",
            Json::str(lane.join("service-ready.json").to_str().unwrap()),
        )
        .set(
            "status_file",
            Json::str(lane.join("status.json").to_str().unwrap()),
        )
        .set(
            "stop_file",
            Json::str(lane.join("stop.json").to_str().unwrap()),
        )
        .set(
            "capital_fixture_authority_dir",
            Json::str(lane.to_str().unwrap()),
        )
        .set("logical_run", Json::str(&config.logical_run))
        .set("timeline", Json::str(&config.timeline))
        .set("domain", domain)
        .set("base", Json::str(&config.base))
        .set("quote", Json::str(&config.quote))
        .set("fee_bps", Json::int(config.fee_bps.raw()))
        .set(
            "risk_contract_version",
            Json::str(&config.risk_contract_version),
        )
        .set("limits", limits)
        .set("capital", capital_to_json(&config.capital))
        .set("client_namespace", Json::str(&config.client_namespace))
        .set("order_deadline_ns", Json::int(config.order_deadline_ns))
        .set("execution_risk", config.execution_risk.clone().unwrap())
        .set("execution_authorizations", Json::array(vec![]))
        .set(
            "account_policy",
            Json::object()
                .set("schema", Json::str("personal-policy/1"))
                .set("sources", sources),
        )
        .set("balances", balances)
        .set("allocations", Json::array(allocations))
        .set("venue", venue)
        .set(
            "journal",
            Json::object()
                .set("addr", Json::str(journal_addr.to_string()))
                .set("token", Json::str(TOKEN)),
        )
        .set("recovery", config.recovery.clone().unwrap());
    let file = lane.join("service.json");
    jsonutil::save(&file, &opening).unwrap();
    let loaded = ServiceConfig::load(&file).unwrap();
    assert!(loaded.has_manual_book());
    let timeline = TimelineId::new(&loaded.timeline).unwrap();
    let mut actual = configured_core(&loaded, &timeline).unwrap();
    install_opening_state(&loaded, &mut actual).unwrap();
    assert_eq!(
        actual.semantic_digest(),
        prepare_core(config, &timeline).semantic_digest()
    );
}

fn check_pages(
    lane: &Path,
    config: &ServiceConfig,
    log: &[DomainEvent],
    final_cut: bool,
) -> [Json; 2] {
    let mut first_fills = Vec::new();
    let mut replay = prepare_core(config, &TimelineId::new(&config.timeline).unwrap());
    replay.replay_events(log).unwrap();
    let head = log.last().unwrap();
    let events: Vec<_> = log.iter().collect();
    for contract in ["original", "successor"] {
        for section in ["orders", "fills", "decisions"] {
            let count = match (contract, section, final_cut) {
                ("successor", _, false) => 0,
                ("original", "fills", true) => 2,
                _ => 1,
            };
            for offset in 0..count.max(1) {
                let actual =
                    history::read_live_contract(lane, section, offset, 1, Some(contract)).unwrap();
                assert_eq!(actual.str_field("source"), Ok("journal"));
                assert_eq!(actual.str_field("account"), Ok(config.account.as_str()));
                assert_eq!(actual.int_field("durable_prefix"), Ok(head.sequence as i64));
                assert_eq!(
                    actual.str_field("durable_digest"),
                    Ok(head.event_id.hex().as_str())
                );
                assert_eq!(
                    actual.int_field("financial_revision"),
                    Ok(head.financial_revision as i64)
                );
                assert_eq!(
                    actual.get("data").unwrap().as_array().unwrap().len(),
                    usize::from(count > 0)
                );
                if section == "orders" && count != 0 {
                    let order = &actual.get("data").unwrap().as_array().unwrap()[0];
                    let ids: Vec<_> = order
                        .get("timeline")
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|e| {
                            if e.str_field("stage") == Ok("FILL_APPLIED") {
                                Some(e.str_field("native_trade_id").unwrap())
                            } else {
                                assert!(e.get("native_trade_id").is_none());
                                None
                            }
                        })
                        .collect();
                    let expected_ids: &[&str] = match (contract, final_cut) {
                        ("original", false) => &["701"],
                        ("original", true) => &["701", "702"],
                        ("successor", true) => &["703"],
                        _ => unreachable!(),
                    };
                    assert_eq!(ids, expected_ids);
                }
                let expected = history::project_live_contract(
                    config, &events, &replay, contract, section, offset, 1,
                )
                .unwrap();
                for key in [
                    "contract_id",
                    "strategy_id",
                    "strategy_version",
                    "section",
                    "coverage",
                    "order_scope",
                    "execution_metrics",
                    "data",
                    "next_offset",
                ] {
                    assert_eq!(
                        actual.get(key),
                        expected.get(key),
                        "{contract} {section} {offset} {key}"
                    );
                }
                if section == "fills" && offset == 0 {
                    first_fills.push(actual);
                }
            }
        }
    }
    first_fills.try_into().unwrap()
}

fn changed_head(before: &Json, after: &Json, head: &DomainEvent) {
    for key in [
        "journal_stream",
        "account",
        "strategy_id",
        "strategy_version",
        "contract_id",
    ] {
        assert_eq!(
            before.str_field(key).unwrap(),
            after.str_field(key).unwrap()
        );
    }
    assert!(
        before.int_field("durable_prefix").unwrap() < after.int_field("durable_prefix").unwrap()
    );
    assert_ne!(
        before.str_field("durable_digest").unwrap(),
        after.str_field("durable_digest").unwrap()
    );
    assert_eq!(after.int_field("durable_prefix"), Ok(head.sequence as i64));
    assert_eq!(
        after.str_field("durable_digest"),
        Ok(head.event_id.hex().as_str())
    );
}

// Pause each reader after its real watermark SELECT, before loading events. A
// fresh connection must see the committed append while all held pages stay old.
fn append_under_readers(
    lane: &Path,
    old: &DomainEvent,
    new: &DomainEvent,
    append: impl FnOnce(),
) {
    use crate::recovery::AFTER_WATERMARK;
    use std::sync::mpsc;
    use std::thread;

    let cases = [
        ("original", "fills", 1),
        ("successor", "fills", 0),
        ("original", "orders", 0),
        ("successor", "decisions", 0),
    ];
    let wait = Duration::from_secs(15);
    let (ready, arrivals) = mpsc::channel();
    thread::scope(|scope| {
        let mut readers = Vec::new();
        for (contract, section, offset) in cases {
            let prior = history::read_live_contract(lane, section, offset, 1, Some(contract)).unwrap();
            assert_eq!(prior.int_field("durable_prefix"), Ok(old.sequence as i64));
            let (release, resume) = mpsc::channel();
            let started = ready.clone();
            let prefix = old.sequence.to_string();
            let task = scope.spawn(move || {
                AFTER_WATERMARK.set(Some(Box::new(move |pg, query| {
                    started.send(()).unwrap();
                    resume.recv_timeout(wait).unwrap();
                    // The watermark must still name the previous prefix even after
                    // the writer ACK and an independent read of the newer commit.
                    let snapshot = pg.simple_query(query).unwrap();
                    assert_eq!(snapshot.last().unwrap()[1].as_deref(), Some(prefix.as_str()));
                })));
                let page = history::read_live_contract(lane, section, offset, 1, Some(contract)).unwrap();
                for key in [
                    "journal_stream", "durable_prefix", "durable_digest", "financial_revision",
                    "contract_id", "strategy_id", "strategy_version", "section", "execution_metrics",
                    "data", "next_offset",
                ] {
                    assert_eq!(page.get(key), prior.get(key), "{contract} {section} {offset} {key}");
                }
            });
            readers.push((release, task));
        }
        drop(ready);
        for _ in cases {
            arrivals.recv_timeout(wait).unwrap();
        }
        append();
        let fresh = history::read_live_contract(lane, "fills", 0, 1, Some("original")).unwrap();
        assert_eq!(fresh.int_field("durable_prefix"), Ok(new.sequence as i64));
        assert_eq!(fresh.str_field("durable_digest"), Ok(new.event_id.hex().as_str()));
        for (release, _) in &readers {
            release.send(()).unwrap();
        }
        for (_, task) in readers {
            task.join().unwrap();
        }
    });
    eprintln!(
        "LIVE_PG X01 concurrent readers={} held_prefix={} fresh_prefix={}",
        cases.len(), old.sequence, new.sequence
    );
}

#[test]
#[ignore = "requires the guarded disposable loopback PostgreSQL harness"]
fn x01_pg_replacement_history() {
    let (lane, pg) = disposable_lane();
    let file = lane.join("journal.json");
    let config = journal_config(&lane, pg);
    run_journal_child(&file, &config);
    let (sim, log, cut) = x01_replacement_fixture();
    std::fs::create_dir(&lane).unwrap();
    jsonutil::save(&file, &config).unwrap();
    let (mut journal, addr) = start_journal(&lane);
    write_opening(&lane, &sim.rt.config, addr);
    let boot = boot_namespace(&lane.join("boot.txt")).unwrap();
    let mut socket = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    set_timeouts(&socket, 10000, 10000).unwrap();
    handshake_client(&mut socket, PeerRole::Journal, TOKEN, &boot, "x01-readback").unwrap();
    let stream = RecoveryConfig::stream_id_for_risk_domain(&sim.rt.config.risk_domain);
    let append = |socket: &mut TcpStream, start: usize, end: usize| {
        let head = &log[end - 1];
        let batch = protocol::journal_append(&stream, head.stream_epoch, &log[start..end]);
        write_frame(socket, &batch).unwrap();
        let ack = protocol::journal_ack_from(&read_frame(socket).unwrap()).unwrap();
        assert_eq!(ack.stream_id, stream);
        assert_eq!(ack.epoch, head.stream_epoch);
        assert_eq!(ack.durable_prefix, head.sequence);
        assert_eq!(ack.verified_digest, head.event_id);
    };
    let before = log
        .iter()
        .position(|event| {
            event.payload.str_field("schema") == Ok("myrmeon-desk-contract-expired/1")
        })
        .unwrap();
    let terminal = cut
        + log[cut..]
            .iter()
            .position(|event| event.event_type == DomainEventType::DecisionAccepted)
            .unwrap();
    let fills = |contract: &str, offset| {
        history::read_live_contract(&lane, "fills", offset, 1, Some(contract)).unwrap()
    };

    append(&mut socket, 0, before);
    let resting = history::read_live_contract(&lane, "orders", 0, 1, Some("original")).unwrap();
    assert_eq!(
        resting.int_field("durable_prefix"),
        Ok(log[before - 1].sequence as i64)
    );
    assert_eq!(
        resting.str_field("durable_digest"),
        Ok(log[before - 1].event_id.hex().as_str())
    );
    let order = &resting.get("data").unwrap().as_array().unwrap()[0];
    assert_eq!(order.str_field("state"), Ok("ACKED"));
    let original_id = order.str_field("id").unwrap();
    let missing =
        history::read_live_contract(&lane, "orders", 0, 1, Some("successor")).unwrap_err();
    assert!(missing
        .to_string()
        .contains("HISTORY_LIVE_WORKER_IDENTITY_MISMATCH"));

    // After replacement and the late partial, neither contract has another
    // page. Save the end of each result separately from a server-issued offset.
    append(&mut socket, before, cut);
    let [partial, empty] = check_pages(&lane, &sim.rt.config, &log[..cut], false);
    changed_head(&resting, &partial, &log[cut - 1]);
    let rows = partial.get("data").unwrap().as_array().unwrap();
    assert_eq!(rows[0].str_field("order_id"), Ok(original_id));
    assert_eq!(rows[0].str_field("native_trade_id"), Ok("701"));
    assert_eq!(partial.get("next_offset"), Some(&Json::Null));
    assert_eq!(empty.get("next_offset"), Some(&Json::Null));
    let original_end = rows.len();
    let successor_end = empty.get("data").unwrap().as_array().unwrap().len();

    // Probe both previous ends after trade 702. The original now has another
    // row. The successor remains empty despite the shared strategy and book.
    append_under_readers(&lane, &log[cut - 1], &log[terminal - 1], || {
        append(&mut socket, cut, terminal);
    });
    let late = fills("original", original_end);
    let still_empty = fills("successor", successor_end);
    changed_head(&partial, &late, &log[terminal - 1]);
    changed_head(&empty, &still_empty, &log[terminal - 1]);
    let trade = &late.get("data").unwrap().as_array().unwrap()[0];
    assert_eq!(trade.str_field("order_id"), Ok(original_id));
    assert_eq!(trade.str_field("native_trade_id"), Ok("702"));
    assert_eq!(still_empty.get("data"), Some(&Json::array(vec![])));
    assert_eq!(
        still_empty
            .get("execution_metrics")
            .unwrap()
            .int_field("fills"),
        Ok(0)
    );
    let first = fills("original", 0);
    changed_head(&partial, &first, &log[terminal - 1]);
    assert_eq!(first.get("data"), partial.get("data"));
    let cursor = usize::try_from(first.int_field("next_offset").unwrap()).unwrap();
    assert_eq!(cursor, original_end);

    // Resume the actual offset only after the successor's fill is durable.
    // Identical trade data cannot establish a stable head across requests.
    append_under_readers(&lane, &log[terminal - 1], log.last().unwrap(), || {
        append(&mut socket, terminal, log.len());
    });
    let resumed = fills("original", cursor);
    let past_successor = fills("successor", cursor);
    changed_head(&first, &resumed, log.last().unwrap());
    changed_head(&still_empty, &past_successor, log.last().unwrap());
    assert_eq!(resumed.get("data"), late.get("data"));
    assert_eq!(resumed.get("next_offset"), Some(&Json::Null));
    assert_eq!(past_successor.get("data"), Some(&Json::array(vec![])));
    assert_eq!(
        past_successor
            .get("execution_metrics")
            .unwrap()
            .int_field("fills"),
        Ok(1)
    );
    let [_, successor] = check_pages(&lane, &sim.rt.config, &log, true);
    changed_head(&empty, &successor, log.last().unwrap());
    let trade = &successor.get("data").unwrap().as_array().unwrap()[0];
    assert_ne!(trade.str_field("order_id").unwrap(), original_id);
    assert_eq!(trade.str_field("native_trade_id"), Ok("703"));
    drop(socket);
    journal.0.kill().unwrap();
    journal.0.wait().unwrap();
    check_pages(&lane, &sim.rt.config, &log, true);
    eprintln!(
        "LIVE_PG X01 replacement history prefixes={before}/{cut}/{terminal}/{} resumed_offset={cursor} writer_stopped=true",
        log.len()
    );
}
