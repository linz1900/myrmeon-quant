use super::*;

fn history(scan: &SpotInventoryScan, include_closed: bool, fee: &str) -> Json {
    let mut orders = Vec::new();
    if include_closed {
        orders.push(
            inventory_row(100)
                .set("time", Json::int(1))
                .set("status", Json::str("CANCELED"))
                .set("cummulativeQuoteQty", Json::str("0")),
        );
    }
    let mut trades = Vec::new();
    for row in &scan.pages[0].orders {
        let partial = row.str_field("status") == Ok("PARTIALLY_FILLED");
        orders.push(row.clone().set("time", Json::int(8)).set(
            "cummulativeQuoteQty",
            Json::str(if partial { "20" } else { "0" }),
        ));
        if partial {
            let pending = fee == "pending";
            trades.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":9101,"id":7001,"qty":"0.2","quoteQty":"20","price":"100","commissionAsset":"USDT","isBuyer":true,"time":11}"#).unwrap()
                .set("commissionPending",Json::Bool(pending))
                .set("commission",Json::str(if pending{"0"}else{fee})));
        }
    }
    scan.controlled_statement(
        Json::object().set(
            "BTCUSDT",
            Json::object()
                .set("allOrders", Json::array(orders))
                .set("myTrades", Json::array(trades)),
        ),
    )
    .unwrap()
}

fn restart(core: &EconomicCore) -> EconomicCore {
    EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap()
}

#[test]
fn rv1_lost_orders_personal_partial_pins_and_two_restarts() {
    let (mut f, acks, mut rows, opening) = placements();
    assert!(f.core.controlled_spot_origin(7819, &acks[0]).is_err());
    for ack in &acks {
        f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
    }
    let manual = f.core.controlled_spot_origin(7819, &acks[0]).unwrap();
    assert!(f.core.controlled_spot_origin(7819, &acks[1]).is_err()); // No managed Task.
    let pin = Digest::of_json(&manual);
    let mut replay = opening.clone();
    f.core = opening;
    let ledger = f.core.ledger.to_state_json();
    f.core.set_stream_epoch(2);
    f.core
        .observe_empty_prefix_spot_inventory(1, &cut(10, &rows), &f.logical, &f.mono)
        .unwrap();
    let mut journal = f.core.drain_events();
    f.core = restart(&f.core);
    f.core.set_stream_epoch(3);
    rows[0] = rows[0]
        .clone()
        .set("executedQty", Json::str("0.2"))
        .set("status", Json::str("PARTIALLY_FILLED"))
        .set("updateTime", Json::int(11));
    let scan = |at| {
        let mut scan = cut(at, &rows);
        scan.wallet=scan.wallet.set("balances",Json::parse(r#"[{"asset":"BTC","free":"5.2","locked":"0"},{"asset":"USDT","free":"9699.98","locked":"280"}]"#).unwrap());
        scan.after = Some(scan.wallet.clone());
        scan
    };
    let current = scan(12);
    let statement = history(&current, true, "0.02");
    let trusted = Digest::of_json(&statement);
    let claim = (pin, manual.clone());
    let wrong = manual.clone().set("side", Json::str("SELL"));
    let before = f.core.semantic_digest();
    for (doc, claims) in [
        (history(&current, false, "0.02"), vec![claim.clone()]),
        (history(&current, true, "0"), vec![claim.clone()]),
        (statement.clone(), vec![(pin, wrong.clone())]),
        (statement.clone(), vec![(Digest::of_json(&wrong), wrong)]),
        (statement.clone(), vec![claim.clone(), claim.clone()]),
    ] {
        assert!(f
            .core
            .reconcile_empty_spot_origins(&current, doc, trusted, &claims, &f.logical, &f.mono)
            .is_err());
        assert_eq!(before, f.core.semantic_digest());
    }
    let claims = [claim];
    for initial in ["pending", "0"] {
        let mut fork = restart(&f.core);
        let mut prefix = history(&current, false, initial);
        let pin = Digest::of_json(&prefix);
        assert!(fork
            .reconcile_empty_spot_origins(&current, prefix, pin, &claims, &f.logical, &f.mono)
            .unwrap());
        fork.drain_events();
        fork = restart(&fork);
        fork.set_stream_epoch(4);
        let later = scan(14);
        prefix = history(&later, true, initial);
        let pin = Digest::of_json(&prefix);
        // A newly trusted digest cannot insert a canceled bid behind the prior cut.
        assert!(fork
            .reconcile_empty_spot_origins(&later, prefix, pin, &claims, &f.logical, &f.mono)
            .is_err());
        let doc = history(&later, false, "0.02");
        let pin = Digest::of_json(&doc);
        let mut tail = restart(&fork);
        let result = fork.reconcile_empty_spot_origins(
            &later,
            doc.clone(),
            pin,
            &claims,
            &f.logical,
            &f.mono,
        );
        if initial == "0" {
            assert!(result.is_err());
            continue;
        }
        assert_eq!(result, Ok(true));
        let events = fork.drain_events();
        assert_eq!(events.len(), 1);
        tail.replay_events(&events).unwrap();
        assert_eq!(fork.semantic_digest(), tail.semantic_digest());
        let recovered = tail.controlled_spot_responsibilities().unwrap();
        let fills = recovered
            .iter()
            .find_map(|r| r.get("historical_trades"))
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].int_field("id"), Ok(7001));
        assert_eq!(fills[0].str_field("commission"), Ok("0.02"));
        assert_eq!(fills[0].bool_field("commissionPending"), Ok(false));
        assert_eq!(fork.ledger.to_state_json(), ledger);
        assert!(!tail
            .reconcile_empty_spot_origins(&later, doc, pin, &claims, &f.logical, &f.mono)
            .unwrap());
        let next = scan(15);
        let doc = history(&next, false, "0.03");
        let pin = Digest::of_json(&doc);
        assert!(tail
            .reconcile_empty_spot_origins(&next, doc, pin, &claims, &f.logical, &f.mono)
            .is_err());
    }
    let mut suffix = restart(&f.core);
    for changed in [true, false] {
        assert_eq!(
            f.core
                .reconcile_empty_spot_origins(
                    &current,
                    statement.clone(),
                    trusted,
                    &claims,
                    &f.logical,
                    &f.mono
                )
                .unwrap(),
            changed
        );
        journal.extend(f.core.drain_events());
    }
    assert_eq!(journal.len(), 2);
    suffix.replay_event(&journal[1]).unwrap();
    f.core = restart(&f.core);
    replay.replay_events(&journal).unwrap();
    for core in [&f.core, &suffix, &replay] {
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert_eq!(core.ledger.to_state_json(), ledger);
        assert_eq!(core.metrics().fills, 0);
        let held = core.controlled_spot_responsibilities().unwrap();
        assert_eq!(held.len(), 3);
        for row in held {
            if row.get("raw").unwrap().int_field("orderId") == Ok(9101) {
                assert_eq!(row.str_field("attribution"), Ok("PERSONAL"));
                assert_eq!(
                    row.get("historical_owner").unwrap().str_field("request_id"),
                    Ok("unmapped-desk")
                );
                assert_eq!(row.str_field("required_hold"), Ok("80.08"));
            } else {
                assert_eq!(row.str_field("attribution"), Ok("EXTERNAL"));
            }
        }
        assert_eq!(
            cut_resource(core.last_spot_inventory().unwrap(), "USDT").str_field("effective_hold"),
            Ok("280.28")
        );
        assert!(core.order_by_client_id(&acks[0].client_order_id).is_none());
    }
    f.core.set_stream_epoch(4);
    f.core
        .observe_unranged_spot_inventory(&scan(13), &f.logical, &f.mono)
        .unwrap();
    f.core.drain_events();
    f.core = restart(&f.core);
    assert!(f
        .core
        .controlled_spot_responsibilities()
        .unwrap()
        .iter()
        .all(|r| r.str_field("attribution") == Ok("EXTERNAL")));
    let later = scan(14);
    for (closed, fee, origins) in [
        (false, "0.02", &claims[..]),
        (true, "0.03", &claims[..]),
        (true, "0.02", &[][..]),
    ] {
        let doc = history(&later, closed, fee);
        let pin = Digest::of_json(&doc);
        assert!(f
            .core
            .reconcile_empty_spot_origins(&later, doc, pin, origins, &f.logical, &f.mono)
            .is_err());
    }
    let doc = history(&later, true, "0.02");
    let pin = Digest::of_json(&doc);
    assert!(f
        .core
        .reconcile_empty_spot_origins(&later, doc, pin, &claims, &f.logical, &f.mono)
        .unwrap());
}

#[test]
fn rv1_terminal_origins_do_not_create_or_release_quarantine() {
    let (mut f, acks, rows, opening) = placements();
    for ack in &acks {
        f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
    }
    let manual = f.core.controlled_spot_origin(7819, &acks[0]).unwrap();
    let claims = [(Digest::of_json(&manual), manual)];
    for previously_open in [true, false] {
        let mut core = opening.clone();
        core.set_stream_epoch(2);
        let survivors = |at| {
            let mut s = cut(at, &rows[1..]);
            s.wallet = s.wallet.set("balances", Json::parse(r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9800","locked":"200"}]"#).unwrap());
            s.after = Some(s.wallet.clone());
            s
        };
        let first = if previously_open {
            cut(10, &rows)
        } else {
            survivors(10)
        };
        core.observe_empty_prefix_spot_inventory(1, &first, &f.logical, &f.mono)
            .unwrap();
        core.drain_events();
        core = restart(&core);
        core.set_stream_epoch(3);
        let actual = survivors(12);
        let terminal = rows[0]
            .clone()
            .set("time", Json::int(8))
            .set(
                "updateTime",
                Json::int(if previously_open { 11 } else { 9 }),
            )
            .set("status", Json::str("CANCELED"))
            .set("cummulativeQuoteQty", Json::str("0"));
        let statement = |row: Json| {
            let mut all = vec![row];
            all.extend(rows[1..].iter().map(|r| {
                r.clone()
                    .set("time", Json::int(8))
                    .set("cummulativeQuoteQty", Json::str("0"))
            }));
            actual
                .controlled_statement(
                    Json::object().set(
                        "BTCUSDT",
                        Json::object()
                            .set("allOrders", Json::array(all))
                            .set("myTrades", Json::array(vec![])),
                    ),
                )
                .unwrap()
        };
        if previously_open {
            for row in [
                terminal.clone().set("updateTime", Json::int(10)),
                terminal.clone().set("status", Json::str("NEW")),
                terminal
                    .clone()
                    .set("clientOrderId", Json::str("replacement")),
                terminal.clone().set("time", Json::int(9)),
            ] {
                let doc = statement(row);
                let pin = Digest::of_json(&doc);
                let before = core.semantic_digest();
                assert!(core
                    .reconcile_empty_spot_origins(&actual, doc, pin, &[], &f.logical, &f.mono)
                    .is_err());
                assert_eq!(before, core.semantic_digest());
                assert!(core.drain_events().is_empty());
            }
        }
        let doc = statement(terminal.clone());
        let pin = Digest::of_json(&doc);
        assert!(core
            .reconcile_empty_spot_origins(&actual, doc, pin, &claims, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(core.drain_events().len(), 1);
        core = restart(&core);
        let records = core.controlled_spot_history().unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].get("historical_order"), Some(&terminal));
        assert_eq!(records[0].str_field("attribution"), Ok("PERSONAL"));
        assert!(records.iter().all(|row| row.get("required_hold").is_none()));
        let held = core.controlled_spot_responsibilities().unwrap();
        assert_eq!(held.len(), if previously_open { 3 } else { 2 });
        assert_eq!(
            held.iter()
                .filter(|r| r.str_field("attribution") == Ok("PERSONAL"))
                .count(),
            usize::from(previously_open)
        );
        assert_eq!(core.ledger.to_state_json(), opening.ledger.to_state_json());
        assert_eq!(core.metrics().open_orders, 0);
        let mut confirm = core.clone();
        let next = survivors(13);
        let doc = statement(terminal.clone()).set("through_ms", Json::int(13));
        let pin = Digest::of_json(&doc);
        let before = confirm.semantic_digest();
        let mut drift = next.clone();
        drift.wallet = drift.wallet.set("balances",Json::parse(r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9799","locked":"201"}]"#).unwrap());
        drift.after = Some(drift.wallet.clone());
        for (cut, seal, id) in [
            (&drift, pin, 9101),
            (&next, Digest::ZERO, 9101),
            (&next, pin, 9999),
            (&next, pin, 9102),
        ] {
            assert!(confirm
                .confirm_empty_spot_cancellation(
                    cut,
                    doc.clone(),
                    seal,
                    "BTCUSDT",
                    id,
                    &f.logical,
                    &f.mono
                )
                .is_err());
            assert_eq!(before, confirm.semantic_digest());
            assert!(confirm.drain_events().is_empty());
        }
        let outcome = confirm.confirm_empty_spot_cancellation(
            &next,
            doc.clone(),
            pin,
            "BTCUSDT",
            9101,
            &f.logical,
            &f.mono,
        );
        if previously_open {
            assert_eq!(outcome, Ok(true));
            let events = confirm.drain_events();
            assert_eq!(events.len(), 1);
            let mut tail = restart(&core);
            tail.replay_events(&events).unwrap();
            assert_eq!(confirm.semantic_digest(), tail.semantic_digest());
            confirm = restart(&confirm);
            assert_eq!(
                confirm.confirm_empty_spot_cancellation(
                    &next, doc, pin, "BTCUSDT", 9101, &f.logical, &f.mono
                ),
                Ok(false)
            );
            assert_eq!(confirm.external_order_obligations().len(), 2);
            assert_eq!(confirm.controlled_spot_history().unwrap().len(), 3);
            assert_eq!(
                confirm.ledger.to_state_json(),
                opening.ledger.to_state_json()
            );
            assert_eq!(
                cut_resource(confirm.last_spot_inventory().unwrap(), "USDT")
                    .str_field("effective_hold"),
                Ok("200.2")
            );
            assert!(confirm
                .observe_unranged_spot_inventory(&cut(14, &rows), &f.logical, &f.mono)
                .is_err());
            confirm
                .observe_unranged_spot_inventory(&survivors(14), &f.logical, &f.mono)
                .unwrap();
            confirm.drain_events();
            assert_eq!(restart(&confirm).external_order_obligations().len(), 2);
        } else {
            assert!(outcome.is_err());
        }
        core.observe_unranged_spot_inventory(&survivors(13), &f.logical, &f.mono)
            .unwrap();
        assert!(core.controlled_spot_history().unwrap().is_empty());
    }
}

#[test]
fn rv1_two_unfilled_closures_survive_last_hold_and_cannot_resurrect() {
    let mut f = lane();
    let opening = f.core.clone();
    let one = ticket(&mut f, "first-manual");
    let two = ticket(&mut f, "second-manual");
    let (mut f, acks, mut rows, mut core) = recorded_pair(f, opening, one, two);
    rows.truncate(2);
    let claims: Vec<_> = acks
        .iter()
        .map(|ack| {
            f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
            let doc = f.core.controlled_spot_origin(7819, ack).unwrap();
            (Digest::of_json(&doc), doc)
        })
        .collect();
    let mut replay = core.clone();
    let mut first = cut(10, &rows);
    first.wallet=first.wallet.set("balances",Json::parse(r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9800","locked":"200"}]"#).unwrap());
    first.after = Some(first.wallet.clone());
    core.set_stream_epoch(2);
    core.observe_empty_prefix_spot_inventory(1, &first, &f.logical, &f.mono)
        .unwrap();
    let mut events = core.drain_events();
    let terminal: Vec<_> = rows
        .iter()
        .zip(["CANCELED", "EXPIRED"])
        .map(|(r, status)| {
            r.clone()
                .set("status", Json::str(status))
                .set("time", Json::int(8))
                .set("updateTime", Json::int(11))
                .set("cummulativeQuoteQty", Json::str("0"))
        })
        .collect();
    let symbols = Json::object().set(
        "BTCUSDT",
        Json::object()
            .set("allOrders", Json::array(terminal))
            .set("myTrades", Json::array(vec![])),
    );
    for (i, id) in [0, 9102, 9101].into_iter().enumerate() {
        core = restart(&core);
        core.set_stream_epoch(3 + i as u64);
        let scan = inventory_scan(12 + i as i64, vec![]);
        let doc = scan.controlled_statement(symbols.clone()).unwrap();
        let pin = Digest::of_json(&doc);
        let changed = if i == 0 {
            core.reconcile_empty_spot_origins(&scan, doc, pin, &claims, &f.logical, &f.mono)
        } else {
            core.confirm_empty_spot_cancellation(
                &scan, doc, pin, "BTCUSDT", id, &f.logical, &f.mono,
            )
        };
        assert_eq!(changed, Ok(true));
        events.extend(core.drain_events());
        let held = core.controlled_spot_responsibilities().unwrap();
        assert_eq!(held.len(), 2 - i);
        if i == 1 {
            assert_eq!(held[0].get("raw").unwrap().int_field("orderId"), Ok(9101));
        }
    }
    replay.replay_events(&events).unwrap();
    core = restart(&core);
    assert_eq!(core.semantic_digest(), replay.semantic_digest());
    assert_eq!(core.controlled_spot_history().unwrap().len(), 2);
    assert_eq!(core.external_order_obligations().len(), 0);
    assert_eq!(
        core.last_spot_inventory().unwrap().bool_field("bounded"),
        Ok(false)
    );
    assert!(core
        .observe_unranged_spot_inventory(&cut(15, &rows), &f.logical, &f.mono)
        .is_err());
    assert!(core
        .observe_unranged_spot_inventory(&inventory_scan(15, vec![]), &f.logical, &f.mono)
        .unwrap());
    core.drain_events();
    assert_eq!(restart(&core).external_order_obligations().len(), 0);
}
