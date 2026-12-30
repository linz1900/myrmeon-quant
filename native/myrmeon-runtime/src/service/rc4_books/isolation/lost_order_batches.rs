//! Continue the same recovered account through a manual buy and a later
//! strategy sale, then simultaneous partial terminals. All six original
//! submissions occurred on the lost writer.
use super::*;

#[path = "lost_order_archive.rs"]
mod archive;

pub(super) fn extend(
    sim: &mut Sim,
    opening: &EconomicCore,
    core: &mut EconomicCore,
    journal: &mut Vec<DomainEvent>,
    persist: &mut impl FnMut(&Sim, &EconomicCore, &EconomicCore, &mut EconomicCore, &[DomainEvent]),
    funding: &Json,
    funding_pin: Digest,
    claims: &[(Digest, Json)],
    sale: (Digest, Json),
    client: &str,
    baseline: &Json,
    later: &[(Digest, std::path::PathBuf, String)],
    at: i64,
) {
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    let terms = claims[1].1.get("owner").unwrap().get("request").unwrap();
    let confirmation = Json::object()
        .set("request_id", Json::str("lost-gtc"))
        .set("terms_sha256", Json::str(Digest::of_json(terms).hex()));
    assert!(matches!(
        core.submit_personal_request(terms, &confirmation, &logical, &mono),
        Err(myrmeon_core::EconError::DuplicateConflict { .. })
    ));
    assert!(core.drain_events().is_empty());
    let symbols = baseline.get("symbols").unwrap();
    let initial = symbols.get("BTCUSDT").unwrap();
    let mut orders = initial
        .get("allOrders")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let mut fills = initial.get("myTrades").unwrap().as_array().unwrap().clone();
    let mut origins = claims.to_vec();
    let pins = archive::pins(baseline, at, client, later);
    assert_eq!(pins.len(), 11);
    for delta in 8..=18 {
        let now = at + delta;
        *core = EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        core.set_stream_epoch((delta + 1) as u64);
        let checkpoint = core.clone();
        if delta == 8 {
            orders[2] = orders[2]
                .clone()
                .set("status", Json::str("FILLED"))
                .set("executedQty", Json::str("0.1"))
                .set("cummulativeQuoteQty", Json::str("9.99"))
                .set("updateTime", Json::int(now));
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":703,"id":9003,"price":"99.9","qty":"0.1","quoteQty":"9.99","commission":"0.00999","commissionAsset":"USDT","isBuyer":true}"#).unwrap().set("time",Json::int(now)));
        }
        if delta == 10 {
            origins.push(sale.clone());
            orders.push(Json::parse(r#"{"symbol":"BTCUSDT","side":"SELL","orderId":705,"type":"LIMIT","timeInForce":"GTC","orderListId":-1,"price":"100","origQty":"0.06","executedQty":"0","status":"NEW","cummulativeQuoteQty":"0"}"#).unwrap()
            .set("clientOrderId",Json::str(client)).set("time",Json::int(now)).set("updateTime",Json::int(now)));
        }
        if delta == 11 {
            orders[4] = orders[4]
                .clone()
                .set("status", Json::str("FILLED"))
                .set("executedQty", Json::str("0.06"))
                .set("cummulativeQuoteQty", Json::str("6.06"))
                .set("updateTime", Json::int(now));
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":705,"id":9004,"price":"101","qty":"0.06","quoteQty":"6.06","commission":"0.00606","commissionAsset":"USDT","isBuyer":false}"#).unwrap().set("time",Json::int(now)));
        }
        if delta == 13 {
            assert_eq!(later.len(), 2);
            for ((pin, file, client), (id, side, qty)) in later
                .iter()
                .zip([(706, "BUY", "0.1"), (707, "SELL", "0.04")])
            {
                origins.push((*pin, jsonutil::load(file).unwrap()));
                orders.push(Json::parse(r#"{"symbol":"BTCUSDT","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"price":"100","executedQty":"0","status":"NEW","cummulativeQuoteQty":"0"}"#).unwrap()
                    .set("clientOrderId",Json::str(client)).set("orderId",Json::int(id)).set("side",Json::str(side))
                    .set("origQty",Json::str(qty)).set("time",Json::int(now)).set("updateTime",Json::int(now)));
            }
        }
        if delta == 14 {
            for (idx, qty, gross) in [(5, "0.04", "3.98"), (6, "0.02", "2.02")] {
                orders[idx] = orders[idx]
                    .clone()
                    .set("status", Json::str("PARTIALLY_FILLED"))
                    .set("executedQty", Json::str(qty))
                    .set("cummulativeQuoteQty", Json::str(gross))
                    .set("updateTime", Json::int(now));
            }
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":706,"id":9005,"price":"99.5","qty":"0.04","quoteQty":"3.98","commission":"0","commissionPending":true,"commissionAsset":"USDT","isBuyer":true}"#).unwrap().set("time",Json::int(now)));
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":707,"id":9006,"price":"101","qty":"0.02","quoteQty":"2.02","commission":"0.00202","commissionAsset":"USDT","isBuyer":false}"#).unwrap().set("time",Json::int(now)));
        }
        if delta == 15 {
            orders[5] = orders[5]
                .clone()
                .set("status", Json::str("CANCELED"))
                .set("executedQty", Json::str("0.06"))
                .set("cummulativeQuoteQty", Json::str("5.98"))
                .set("updateTime", Json::int(now));
            orders[6] = orders[6]
                .clone()
                .set("status", Json::str("EXPIRED"))
                .set("updateTime", Json::int(now));
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","orderId":706,"id":9007,"price":"100","qty":"0.02","quoteQty":"2","commission":"0.002","commissionAsset":"USDT","isBuyer":true}"#).unwrap().set("time",Json::int(now)));
        }
        if delta == 17 {
            fills[4] = fills[4]
                .clone()
                .set("commissionPending", Json::Bool(false))
                .set("commission", Json::str("0.00398"));
        }
        let mut open = vec![];
        for order in orders
            .iter()
            .filter(|o| matches!(o.str_field("status"), Ok("NEW" | "PARTIALLY_FILLED")))
        {
            let mut fields = order.as_object().unwrap().clone();
            fields.remove("time");
            fields.remove("cummulativeQuoteQty");
            open.push(Json::Object(fields));
        }
        let mut scan = scan(now, &open);
        let (free, btc, locked) = match delta {
            8 | 9 => ("9969.99001", "0.2", "0"),
            10 => ("9969.99001", "0.14", "0.06"),
            13 => ("9966.04395", "0.1", "0.04"),
            14 => ("9968.08193", "0.14", "0.02"),
            15 | 16 => ("9972.07993", "0.18", "0"),
            17 | 18 => ("9972.07595", "0.18", "0"),
            _ => ("9976.04395", "0.14", "0"),
        };
        let mut balances = scan
            .wallet
            .get("balances")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        balances[0] = balances[0].clone().set("free", Json::str(free)).set(
            "locked",
            Json::str(match delta {
                13 => "20",
                14 => "16",
                _ => "10",
            }),
        );
        balances[1] = balances[1]
            .clone()
            .set("free", Json::str(btc))
            .set("locked", Json::str(locked));
        scan.wallet = scan
            .wallet
            .set("openOrderCount", Json::int(open.len() as i64))
            .set("balances", Json::array(balances));
        scan.after = Some(scan.wallet.clone());
        let statement = |execs: Vec<Json>| {
            baseline.clone().set("through_ms", Json::int(now)).set(
                "symbols",
                symbols.clone().set(
                    "BTCUSDT",
                    initial
                        .clone()
                        .set("allOrders", Json::array(orders.clone()))
                        .set("myTrades", Json::array(execs)),
                ),
            )
        };
        let doc = statement(fills.clone());
        let pin = pins[(delta - 8) as usize];
        // The expected history was sealed before any read. A canceled,
        // zero-fill row can disappear from both indexes without changing
        // either wallet or open orders. Do not repin the returned statement.
        #[cfg(feature = "capital-controlled-fixtures")]
        let (scan, doc) = {
            if delta == 18 {
                let mut missing = orders.clone();
                assert_eq!(missing.remove(1).int_field("orderId"), Ok(702));
                let listings = doc.get("symbols").unwrap();
                let btc = listings
                    .get("BTCUSDT")
                    .unwrap()
                    .clone()
                    .set("allOrders", Json::array(missing));
                let incomplete = doc
                    .clone()
                    .set("symbols", listings.clone().set("BTCUSDT", btc));
                let (observed, response) =
                    crate::binance::PlacementPeer::read_cut(&scan, &incomplete);
                assert_eq!(response, incomplete);
                assert_ne!(pin, Digest::of_json(&response));
                assert_eq!(observed.wallet, scan.wallet);
                assert!(core
                    .settle_empty_spot_orders(
                        &observed,
                        response,
                        pin,
                        funding.clone(),
                        funding_pin,
                        &[("BTCUSDT", 707), ("BTCUSDT", 706)],
                        &logical,
                        &mono
                    )
                    .is_err());
                assert!(core.drain_events().is_empty());
                assert_eq!(core.semantic_digest(), checkpoint.semantic_digest());
            }
            crate::binance::PlacementPeer::read_cut(&scan, &doc)
        };
        assert_eq!(pin, Digest::of_json(&doc));
        let mut truncated = fills.clone();
        truncated.pop().unwrap();
        assert!(core
            .reconcile_empty_spot_origins(
                &scan,
                statement(truncated),
                pin,
                &origins,
                &logical,
                &mono
            )
            .is_err());
        if delta >= 14 {
            let mut missing_marker = fills.clone();
            let mut row = missing_marker[4].as_object().unwrap().clone();
            row.remove("commissionPending").unwrap();
            missing_marker[4] = Json::Object(row);
            assert!(core
                .reconcile_empty_spot_origins(
                    &scan,
                    statement(missing_marker),
                    pin,
                    &origins,
                    &logical,
                    &mono
                )
                .is_err());
        }
        let observe = |c: &mut EconomicCore, d: Json| {
            c.reconcile_empty_spot_origins(
                &scan,
                d.clone(),
                Digest::of_json(&d),
                &origins,
                &logical,
                &mono,
            )
        };
        let post_with = |c: &mut EconomicCore,
                         ids: &[(&str, i64)],
                         archive: &Json,
                         opening_digest: Digest,
                         statement_digest: Digest| {
            c.settle_empty_spot_orders(
                &scan,
                doc.clone(),
                statement_digest,
                archive.clone(),
                opening_digest,
                ids,
                &logical,
                &mono,
            )
        };
        let post = |c: &mut EconomicCore, ids: &[(&str, i64)]| {
            post_with(c, ids, funding, funding_pin, pin)
        };
        // A newly hashed source cannot change a previously accepted fee,
        // remove the middle of the tape, or rotate the opening.
        let mut changed = fills.clone();
        changed[1] = changed[1].clone().set("commission", Json::str("0.005"));
        assert!(observe(core, statement(changed)).is_err());
        let mut omitted = fills.clone();
        omitted.remove(1);
        assert!(observe(core, statement(omitted)).is_err());
        let target = if delta == 9 { 703 } else { 705 };
        let new = if delta >= 13 {
            vec![("BTCUSDT", 707), ("BTCUSDT", 706)]
        } else {
            vec![("BTCUSDT", target)]
        };
        let payment = matches!(delta, 9 | 12 | 18);
        if delta == 15 {
            // Two otherwise identical forks with a waived fee on 9007.
            // Both wallet balances include the waiver. The positive control
            // rules out a refusal caused by a stale or inconsistent wallet.
            for explicit in [false, true] {
                let mut waived = fills.clone();
                waived[4] = waived[4]
                    .clone()
                    .set("commissionPending", Json::Bool(false))
                    .set("commission", Json::str("0.00398"));
                waived[6] = waived[6].clone().set("commission", Json::str("0"));
                if explicit {
                    waived[6] = waived[6]
                        .clone()
                        .set("commissionPending", Json::Bool(false));
                }
                let mut view = scan.clone();
                let mut balances = view
                    .wallet
                    .get("balances")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .clone();
                balances[0] = balances[0].clone().set("free", Json::str("9972.07795"));
                view.wallet = view.wallet.set("balances", Json::array(balances));
                view.after = Some(view.wallet.clone());
                let mut fork = checkpoint.clone();
                let first = statement(waived);
                fork.reconcile_empty_spot_origins(
                    &view,
                    first.clone(),
                    Digest::of_json(&first),
                    &origins,
                    &logical,
                    &mono,
                )
                .unwrap();
                assert_eq!(fork.drain_events().len(), 1);
                let next = first.set("through_ms", Json::int(now + 1));
                view.wallet = view.wallet.set("updateTime", Json::int(now + 1));
                view.pages[0].observed_ms = now + 1;
                view.after = Some(view.wallet.clone());
                let before = fork.clone();
                let result = fork.settle_empty_spot_orders(
                    &view,
                    next.clone(),
                    Digest::of_json(&next),
                    funding.clone(),
                    funding_pin,
                    &new,
                    &logical,
                    &mono,
                );
                if explicit {
                    assert_eq!(result, Ok(true));
                    let b = fork
                        .ledger()
                        .strategy(&StrategyId::new("B").unwrap())
                        .unwrap();
                    assert_eq!(b.fees_paid, cash("0.00398"));
                    assert_eq!(
                        b.assets.balance(&AssetId::new("USDT").unwrap()).free,
                        cash("24.01602")
                    );
                    let mut tail = before;
                    tail.replay_events(&fork.drain_events()).unwrap();
                    let restored =
                        EconomicCore::from_recovery_image(fork.compact_recovery_image().unwrap())
                            .unwrap();
                    assert_eq!(tail.semantic_digest(), restored.semantic_digest());
                } else {
                    assert!(result.is_err());
                    assert!(fork.drain_events().is_empty());
                    assert_eq!(fork.semantic_digest(), before.semantic_digest());
                }
            }
        }
        if delta >= 13 {
            for item in &new {
                assert!(post(core, &[*item]).is_err());
                assert!(core
                    .confirm_empty_spot_cancellation(
                        &scan,
                        doc.clone(),
                        pin,
                        item.0,
                        item.1,
                        &logical,
                        &mono
                    )
                    .is_err());
            }
            if !payment {
                assert!(post(core, &new).is_err());
            }
            if delta >= 15 {
                // Redistribute quantity across trades while preserving the
                // total executed quantity, consideration and commission.
                let mut shifted = fills.clone();
                shifted[4] = shifted[4]
                    .clone()
                    .set("qty", Json::str("0.02"))
                    .set("price", Json::str("99"))
                    .set("quoteQty", Json::str("1.98"));
                shifted[6] = shifted[6]
                    .clone()
                    .set("qty", Json::str("0.04"))
                    .set("quoteQty", Json::str("4"));
                assert!(observe(core, statement(shifted)).is_err());
            }
        }
        if payment {
            assert!(post(core, &[("BTCUSDT", 701), new[0]]).is_err());
            assert!(post(core, &[("BTCUSDT", 704)]).is_err());
            // Change only one commitment at a time on otherwise payable
            // data, independently of history continuity and wallet checks.
            assert_ne!(funding_pin, pin);
            assert!(post_with(core, &new, funding, funding_pin, funding_pin).is_err());
            assert!(post_with(core, &new, funding, pin, pin).is_err());
            let changed_opening = funding.clone().set("version", Json::int(2));
            assert!(post_with(
                core,
                &new,
                &changed_opening,
                Digest::of_json(&changed_opening),
                pin
            )
            .is_err());
            if delta == 12 {
                assert!(core
                    .settle_empty_spot_buys(
                        &scan,
                        doc.clone(),
                        pin,
                        funding.clone(),
                        funding_pin,
                        &new,
                        &logical,
                        &mono
                    )
                    .is_err());
            }
        }
        assert!(core.drain_events().is_empty());
        assert_eq!(core.semantic_digest(), checkpoint.semantic_digest());
        if payment {
            assert_eq!(post(core, &new), Ok(true));
        } else {
            assert_eq!(
                core.reconcile_empty_spot_origins(
                    &scan,
                    doc.clone(),
                    pin,
                    &origins,
                    &logical,
                    &mono
                ),
                Ok(true)
            );
        }
        let issued = core.drain_events();
        assert_eq!(issued.len(), 1);
        persist(sim, opening, &checkpoint, core, &issued);
        journal.extend(issued.clone());
        let mut tail = checkpoint.clone();
        tail.replay_events(&issued).unwrap();
        assert_eq!(tail.semantic_digest(), core.semantic_digest());
        let mut restored =
            EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(restored.semantic_digest(), tail.semantic_digest());
        if payment {
            assert_eq!(post(&mut restored, &new), Ok(false));
            assert!(restored.drain_events().is_empty());
            assert_eq!(restored.semantic_digest(), tail.semantic_digest());
        }
        check(&restored, delta as u64);
    }
}

pub(super) fn check(c: &EconomicCore, seq: u64) {
    let ledger = c.ledger();
    let quote = AssetId::new("USDT").unwrap();
    let btc = AssetId::new("BTC").unwrap();
    let a = ledger.strategy(&StrategyId::new("A").unwrap()).unwrap();
    let desk = ledger
        .strategy(&StrategyId::new("desk-tickets").unwrap())
        .unwrap();
    let b = ledger.strategy(&StrategyId::new("B").unwrap()).unwrap();
    let sold = seq >= 12;
    let partials = seq == 18;
    let bought = seq >= 9;
    assert_eq!(
        a.assets.balance(&quote).free,
        cash(if partials {
            "28.06192"
        } else if sold {
            "26.04394"
        } else {
            "19.99"
        })
    );
    assert_eq!(
        a.assets.balance(&btc).free,
        cash(if partials {
            "0.02"
        } else if sold {
            "0.04"
        } else {
            "0.1"
        })
    );
    assert_eq!(
        a.lot_cost(&btc),
        Ok(cash(if partials {
            "2"
        } else if sold {
            "4"
        } else {
            "10"
        }))
    );
    assert_eq!(
        a.fees_paid,
        cash(if partials {
            "0.01808"
        } else if sold {
            "0.01606"
        } else {
            "0.01"
        })
    );
    assert_eq!(
        a.realized_pnl,
        cash(if partials {
            "0.07192"
        } else if sold {
            "0.05394"
        } else {
            "0"
        })
    );
    if sold {
        let lots: Vec<_> = a.lots_for(&btc).collect();
        assert_eq!(lots.len(), 1);
        assert_eq!(
            lots[0].open_entry_fee(),
            Ok(cash(if partials { "0.002" } else { "0.004" }))
        );
        let d = &c.config().descriptor;
        assert_eq!(
            lots[0].fill_ref,
            Some(
                myrmeon_core::ids::NativeFillKey {
                    venue: d.venue.clone(),
                    account: d.account.clone(),
                    instrument: InstrumentId::new("BTCUSDT").unwrap(),
                    native_trade_id: "9002".into()
                }
                .digest()
            )
        );
    }
    assert_eq!(
        desk.assets.balance(&quote).free,
        cash(if bought { "4990.00001" } else { "5000" })
    );
    assert_eq!(
        desk.assets.balance(&btc).free,
        cash(if bought { "0.1" } else { "0" })
    );
    assert_eq!(desk.fees_paid, cash(if bought { "0.00999" } else { "0" }));
    assert_eq!(
        desk.lot_cost(&btc),
        Ok(cash(if bought { "9.99" } else { "0" }))
    );
    assert_eq!(
        b.assets.balance(&quote).free,
        cash(if partials { "24.01402" } else { "30" })
    );
    assert_eq!(
        b.assets.balance(&btc).free,
        cash(if partials { "0.06" } else { "0" })
    );
    assert_eq!(b.fees_paid, cash(if partials { "0.00598" } else { "0" }));
    assert_eq!(
        b.lot_cost(&btc),
        Ok(cash(if partials { "5.98" } else { "0" }))
    );
    if seq >= 13 {
        assert_eq!(
            ledger.total(&btc),
            Ok(cash(if partials { "0.18" } else { "0.14" }))
        );
    }
    assert_eq!(
        ledger.total(&quote),
        Ok(cash(if partials {
            "9982.07595"
        } else if sold {
            "9986.04395"
        } else if bought {
            "9979.99001"
        } else {
            "9989.99"
        }))
    );
    let held = c.controlled_spot_responsibilities().unwrap();
    let mut ids: Vec<_> = held
        .iter()
        .map(|r| r.get("raw").unwrap().int_field("orderId").unwrap())
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        match seq {
            8 => vec![703, 704],
            10 | 11 => vec![704, 705],
            13..=17 => vec![704, 706, 707],
            _ => vec![704],
        }
    );
    let view = c.last_spot_inventory().unwrap();
    assert_eq!(view.bool_field("bounded"), Ok(false));
    assert_eq!(
        view.get("resources")
            .unwrap()
            .get("USDT")
            .unwrap()
            .str_field("effective_hold"),
        Ok(match seq {
            13 => "20.02",
            14..=17 => "16.016",
            _ if bought => "10.01",
            _ => "20.02",
        })
    );
    if seq >= 13 {
        let btc = view.get("resources").unwrap().get("BTC").unwrap();
        assert_eq!(
            btc.str_field("effective_hold"),
            Ok(match seq {
                13 => "0.04",
                14..=17 => "0.02",
                _ => "0",
            })
        );
    }
    assert!(c.capital().confirmed_grant().is_none());
    assert_eq!(c.metrics().open_orders, 0);
    assert_eq!(c.metrics().fills, 0);
}
