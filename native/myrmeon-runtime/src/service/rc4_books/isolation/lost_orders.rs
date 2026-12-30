//! Lost OMS. The independent fixture archive and the account peer survive.
//! Never replay the writer's placements into the replacement Core.
use super::*;
use myrmeon_core::event::DomainEvent;

#[path = "lost_order_batches.rs"]
mod batches;
#[cfg(feature = "capital-controlled-fixtures")]
#[path = "rv1_export.rs"]
mod export;
#[path = "lost_orders_pg.rs"]
mod postgres;

fn desk(sim: &mut Sim) -> ApprovedOrderRef {
    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let id = "lost-gtc";
    let terms=Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"lost-gtc","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"NO_WAIT","order":{"venue":"binance","product":"SPOT","instrument":"BTCUSDT","side":"BUY","order_type":"LIMIT","time_in_force":"GTC","price":"100","quantity_kind":"BASE","quantity":"0.1","fee_upper_bps":10}}"#).unwrap()
        .set("deadline_ns",Json::str((logical.ticks_ns+30_000_000_000).to_string()));
    let confirmation = Json::object()
        .set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    let owner = StrategyId::new("desk-tickets").unwrap();
    rt.core_mut()
        .submit_personal_request(&terms, &confirmation, &logical, &mono)
        .unwrap();
    let order = rt
        .core_mut()
        .admit_personal_request(
            id,
            &owner,
            1,
            Price::parse("100").unwrap(),
            &std::collections::BTreeMap::new(),
            &logical,
            &mono,
        )
        .unwrap()
        .unwrap();
    flush_core_events(rt);
    settle_journal(sim);
    let now = sim.rt.authority.now().ticks_ns;
    submit_placement(&mut sim.rt, &order, None, now);
    order
}

fn scan(at: i64, rows: &[Json]) -> SpotInventoryScan {
    let wallet=Json::parse(r#"{"uid":7819,"accountType":"SPOT","openOrdersComplete":true,"openOrderCount":4,"nextCursor":null,"makerCommission":10,"takerCommission":10,"balances":[{"asset":"USDT","free":"9960","locked":"40"},{"asset":"BTC","free":"0","locked":"0"},{"asset":"ETH","free":"0","locked":"0"}]}"#).unwrap().set("updateTime",Json::int(at));
    // The account is venue-enabled, but the recovery lease cannot write.
    let wallet = wallet.set("canTrade", Json::Bool(true));
    SpotInventoryScan {
        account: myrmeon_core::ids::AccountId::new("synthetic").unwrap(),
        venue: VenueId::new("binance").unwrap(),
        native_uid: 7819,
        after: Some(wallet.clone()),
        wallet,
        pages: vec![SpotInventoryPage {
            cursor: None,
            next_cursor: None,
            observed_ms: at,
            orders: rows.to_vec(),
        }],
    }
}

#[test]
fn rv1_lost_orders_held_once_for_two_strategies_desk_and_outside() {
    for traded in [false, true] {
        run_case(traded, false, |_, _, _, _, _| {});
    }
}

type Origin = (Digest, std::path::PathBuf, String);

fn fixture() -> Sim {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim.recorded_appends = Some(Vec::new());
    sim.rt.config.allocations[0].0 = "desk-tickets".into();
    sim.rt.config.limits.max_open_orders = 5;
    sim.rt.config.limits.max_in_flight_notional = cash("50.05");
    sim
}

fn run_case(
    traded: bool,
    leased: bool,
    persist: impl FnMut(&Sim, &EconomicCore, &EconomicCore, &mut EconomicCore, &[DomainEvent]),
) {
    let mut sim = fixture();
    let original = prepare_core(&sim.rt.config, &sim.rt.timeline);
    *sim.rt.core_mut() = original;
    let barrier = BoundaryBarrier::armed();
    barrier.release();
    let at = jsonutil::now_ns() / 1_000_000;
    let peer = Arc::new(crate::binance::PlacementPeer::new(
        sim.rt.timeline.clone(),
        at,
        leased.then(|| sim.rt.config.clone()),
    ));
    let rx = install_probe_gateway(&mut sim, barrier, peer.clone(), 1);
    activate_books(&mut sim);
    let funding = sim.rt.core().controlled_spot_funding(7819).unwrap();
    let funding_pin = Digest::of_json(&funding);
    let funding_file = sim._scratch.0.join("before-orders.json");
    jsonutil::save_durable(&funding_file, &funding).unwrap();
    sim.rt.gateway.authorize_strategy("desk-tickets");
    let mut pins = Vec::new();
    for (i, name) in ["A", "B", "desk"].iter().enumerate() {
        let order = if i == 2 {
            desk(&mut sim)
        } else {
            submit(&mut sim, name, i as u32 + 1, Side::Buy)
        };
        handoff(&mut sim, &rx, &order);
        let id = 701 + i as i64;
        let ack = peer.ack(&order, id, at);
        report(&mut sim, ack.clone());
        let archive = sim.rt.core().controlled_spot_origin(7819, &ack).unwrap();
        let path = sim._scratch.0.join(format!("origin-{id}.json"));
        jsonutil::save_durable(&path, &archive).unwrap();
        pins.push((
            Digest::of_json(&archive),
            path,
            order.client_order_id.as_str().to_owned(),
        ));
    }
    if traded {
        let first = jsonutil::load(&pins[0].1).unwrap();
        let mut fill = VenueReport::from_json(first.get("ack").unwrap()).unwrap();
        for (id, qty, fee, delta, kind) in [
            ("9001", "0.04", "0.004", 2, VenueReportKind::PartiallyFilled),
            ("9002", "0.06", "0.006", 5, VenueReportKind::Filled),
        ] {
            fill.kind = kind;
            fill.time.ticks_ns = (at + delta) * 1_000_000;
            fill.qty = Qty::parse(qty).unwrap();
            fill.native_trade_id = Some(id.into());
            fill.fee = cash(fee);
            report(&mut sim, fill.clone());
        }
        let sell = submit_at(&mut sim, "A", 3, Side::Sell, "100", "0.06");
        handoff(&mut sim, &rx, &sell);
        let ack = peer.ack(&sell, 705, at + 10);
        report(&mut sim, ack.clone());
        let origin = sim.rt.core().controlled_spot_origin(7819, &ack).unwrap();
        let sale_file = sim._scratch.0.join("origin-705.json");
        jsonutil::save_durable(&sale_file, &origin).unwrap();
        pins.push((
            Digest::of_json(&origin),
            sale_file,
            sell.client_order_id.as_str().to_owned(),
        ));
        let mut executed = ack.clone();
        executed.kind = VenueReportKind::Filled;
        executed.price = Price::parse("101").unwrap();
        executed.qty = Qty::parse("0.06").unwrap();
        executed.native_trade_id = Some("9004".into());
        executed.time.ticks_ns = (at + 11) * 1_000_000;
        executed.fee = cash("0.00606");
        report(&mut sim, executed);
        // Original writer accepted two more orders before loss. Do not
        // reveal either origin until the signed-off time interval reaches it.
        for (id, owner, side, qty, slot) in [
            (706, "B", Side::Buy, "0.1", 4),
            (707, "A", Side::Sell, "0.04", 5),
        ] {
            let submitted = submit_at(&mut sim, owner, slot, side, "100", qty);
            handoff(&mut sim, &rx, &submitted);
            let accepted = peer.ack(&submitted, id, at + 13);
            report(&mut sim, accepted.clone());
            let proof = sim
                .rt
                .core()
                .controlled_spot_origin(7819, &accepted)
                .unwrap();
            let file = sim._scratch.0.join(format!("origin-{id}.json"));
            jsonutil::save_durable(&file, &proof).unwrap();
            pins.push((
                Digest::of_json(&proof),
                file,
                submitted.client_order_id.as_str().to_owned(),
            ));
        }
    }
    if leased {
        #[cfg(feature = "capital-controlled-fixtures")]
        {
            assert!(traded);
            peer.finished(6);
            export::hold_writer(&sim, at, funding_pin, &pins);
        }
        #[cfg(not(feature = "capital-controlled-fixtures"))]
        panic!("RV1 export requires controlled fixtures");
    }
    recover(&mut sim, at, funding_pin, &pins, persist);
    peer.finished(if traded { 6 } else { 3 });
}

fn recover(
    sim: &mut Sim,
    at: i64,
    funding_pin: Digest,
    pins: &[Origin],
    mut persist: impl FnMut(&Sim, &EconomicCore, &EconomicCore, &mut EconomicCore, &[DomainEvent]),
) {
    assert!(matches!(pins.len(), 3 | 6));
    let traded = pins.len() == 6;
    let funding_file = sim._scratch.0.join("before-orders.json");
    let funding = jsonutil::load(&funding_file).unwrap();
    assert_eq!(Digest::of_json(&funding), funding_pin);
    // Restore only cash allocations. No approvals, orders, trades or reservations.
    let mut replacement = sim.rt.config.clone();
    replacement.allocations = funding
        .get("books")
        .unwrap()
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, book)| {
            (
                name.clone(),
                "USDT".into(),
                cash(book.str_field("cash").unwrap()),
            )
        })
        .collect();
    let mut opening = prepare_core(&replacement, &sim.rt.timeline);
    opening
        .install_spot_instrument(
            InstrumentId::new("ETHUSDT").unwrap(),
            AssetId::new("ETH").unwrap(),
        )
        .unwrap();
    let mut archived_ids = Vec::new();
    let mut rows = Vec::new();
    for (i, (pin, path, alias)) in pins[..3].iter().enumerate() {
        let id = 701 + i as i64;
        archived_ids.push(alias.clone());
        let proof = jsonutil::load(path).unwrap();
        assert_eq!(Digest::of_json(&proof), *pin);
        let ack = VenueReport::from_json(proof.get("ack").unwrap()).unwrap();
        assert_eq!(ack.venue_order_id, id.to_string());
        let row=Json::parse(r#"{"symbol":"BTCUSDT","side":"BUY","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"executedQty":"0","status":"NEW"}"#).unwrap()
            .set("orderId",Json::int(id)).set("clientOrderId",Json::str(&ack.client_order_id))
            .set("origQty",Json::str("0.1")).set("price",Json::str("100")).set("updateTime",Json::int(at));
        rows.push(row);
    }
    // An outside bid echoes A's label. The native ID is different.
    rows.push(rows[0].clone().set("orderId", Json::int(704)));
    // Seal the expected, closed synthetic interval independently of the
    // subsequently observed peer rows. The outside order reuses A's alias.
    archived_ids.push(archived_ids[0].clone());
    let expected=Json::parse(r#"{"schema":"myrmeon-spot-statement/1","scope":{"account":"synthetic","native_account_uid":7819,"venue":"binance","product":"SPOT"},"from_id":0}"#).unwrap();
    let expected_rows:Vec<Json>=archived_ids.iter().enumerate().map(|(i,alias)|{
        let row=Json::parse(r#"{"symbol":"BTCUSDT","side":"BUY","type":"LIMIT","timeInForce":"GTC","orderListId":-1,"price":"100","origQty":"0.1","executedQty":"0","status":"NEW","cummulativeQuoteQty":"0"}"#).unwrap()
            .set("orderId",Json::int(701+i as i64)).set("clientOrderId",Json::str(alias))
            .set("time",Json::int(at)).set("updateTime",Json::int(at));
        if traded && i==0{row.set("executedQty",Json::str("0.04")).set("status",Json::str("PARTIALLY_FILLED"))
            .set("cummulativeQuoteQty",Json::str("4")).set("updateTime",Json::int(at+2))}else{row}
    }).collect();
    let blank = Json::parse(r#"{"allOrders":[],"myTrades":[]}"#).unwrap();
    let seals=[2,3,4,5,6,7].map(|delta|{
        let mut fills=if traded{
            vec![Json::parse(r#"{"symbol":"BTCUSDT","id":9001,"orderId":701,"price":"100","qty":"0.04","quoteQty":"4","commissionAsset":"USDT","isBuyer":true}"#).unwrap()
                .set("time",Json::int(at+2)).set("commissionPending",Json::Bool(delta==2))
                .set("commission",Json::str(if delta==2{"0"}else{"0.004"}))]
        }else{vec![]};
        let mut archived = expected_rows.clone();
        if delta >= 5 && traded {
            archived[0] = archived[0].clone().set("status", Json::str("FILLED"))
                .set("executedQty", Json::str("0.1")).set("cummulativeQuoteQty", Json::str("10"))
                .set("updateTime", Json::int(at + 5));
            archived[1] = archived[1].clone().set("status", Json::str("CANCELED"))
                .set("updateTime", Json::int(at + 5));
            fills.push(Json::parse(r#"{"symbol":"BTCUSDT","id":9002,"orderId":701,"price":"100","qty":"0.06","quoteQty":"6","commissionAsset":"USDT","commissionPending":false,"commission":"0.006","isBuyer":true}"#).unwrap().set("time",Json::int(at+5)));
        }
        let btc=blank.clone().set("allOrders",Json::array(archived)).set("myTrades",Json::array(fills));
        let symbols=Json::object().set("BTCUSDT",btc).set("ETHUSDT",blank.clone());
        Digest::of_json(&expected.clone().set("symbols",symbols).set("through_ms",Json::int(at+delta)))
    });
    let mut core = opening.clone();
    let mut replay = opening;
    let ledger = core.ledger().to_state_json();
    *sim.rt.core_mut() = core.clone();
    sim.recorded_appends = None;
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    core.set_stream_epoch(2);
    persist(sim, &replay, &replay, &mut core, &[]);
    core.observe_empty_prefix_spot_inventory(1, &scan(at + 1, &rows), &logical, &mono)
        .unwrap();
    let mut journal = core.drain_events();
    persist(sim, &replay, &replay, &mut core, &journal);
    let archived_desk = jsonutil::load(&pins[2].1).unwrap();
    let terms = archived_desk.get("owner").unwrap().get("request").unwrap();
    let confirmation = Json::object()
        .set("request_id", Json::str("lost-gtc"))
        .set("terms_sha256", Json::str(Digest::of_json(terms).hex()));
    let initial = core.semantic_digest();
    assert!(matches!(
        core.submit_personal_request(terms, &confirmation, &logical, &mono),
        Err(myrmeon_core::EconError::Conflict {
            what: "manual request during lost Spot prefix recovery"
        })
    ));
    assert_eq!(initial, core.semantic_digest());
    assert!(core.drain_events().is_empty());
    if traded {
        rows[0] = rows[0]
            .clone()
            .set("status", Json::str("PARTIALLY_FILLED"))
            .set("executedQty", Json::str("0.04"))
            .set("updateTime", Json::int(at + 2));
    }
    assert!(core
        .controlled_spot_responsibilities()
        .unwrap()
        .iter()
        .all(|r| r.str_field("attribution") == Ok("EXTERNAL")));
    let empty = Json::object()
        .set("allOrders", Json::array(vec![]))
        .set("myTrades", Json::array(vec![]));
    let history = Json::object().set("ETHUSDT", empty.clone()).set(
        "BTCUSDT",
        empty.set(
            "allOrders",
            Json::array(
                rows.iter()
                    .map(|r| {
                        r.clone().set("time", Json::int(at)).set(
                            "cummulativeQuoteQty",
                            Json::str(if r.str_field("executedQty") == Ok("0") {
                                "0"
                            } else {
                                "4"
                            }),
                        )
                    })
                    .collect(),
            ),
        ),
    );
    let mut claims = Vec::new();
    for (step, i) in [0, 2, 1]
        .into_iter()
        .map(Some)
        .chain(traded.then_some(None))
        .enumerate()
    {
        core = EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        core.set_stream_epoch(3 + step as u64);
        if let Some(i) = i {
            let (pin, path, _) = &pins[i];
            claims.push((*pin, jsonutil::load(path).unwrap()));
        }
        let mut current = scan(at + 2 + step as i64, &rows);
        let mut observed = history.clone();
        if traded {
            let mut balances=Json::parse(r#"[{"asset":"USDT","locked":"36"},{"asset":"BTC","free":"0.04","locked":"0"},{"asset":"ETH","free":"0","locked":"0"}]"#).unwrap().as_array().unwrap().clone();
            balances[0] = balances[0].clone().set(
                "free",
                Json::str(if step == 0 { "9960" } else { "9959.996" }),
            );
            current.wallet = current.wallet.set("balances", Json::array(balances));
            current.after = Some(current.wallet.clone());
            let trade=Json::parse(r#"{"symbol":"BTCUSDT","orderId":701,"price":"100","id":9001,"isBuyer":true,"qty":"0.04","quoteQty":"4","commissionAsset":"USDT"}"#).unwrap()
                .set("time",Json::int(at+2)).set("commission",Json::str(if step==0{"0"}else{"0.004"}))
                .set("commissionPending",Json::Bool(step==0));
            let mut btc = history.get("BTCUSDT").unwrap().clone();
            let mut trades = vec![trade.clone()];
            if step == 3 {
                // Both strategy bids disappeared. A filled, B canceled.
                // The two equal desk/outside locks are still present.
                current.pages[0].orders = rows[2..].to_vec();
                current.wallet = current.wallet.set("openOrderCount",Json::int(2))
                    .set("balances", Json::parse(r#"[{"asset":"USDT","free":"9969.99","locked":"20"},{"asset":"BTC","free":"0.1","locked":"0"},{"asset":"ETH","free":"0","locked":"0"}]"#).unwrap());
                current.after = Some(current.wallet.clone());
                let mut orders = btc.get("allOrders").unwrap().as_array().unwrap().clone();
                for (order, status) in orders.iter_mut().zip(["FILLED", "CANCELED"]) {
                    *order = order
                        .clone()
                        .set("status", Json::str(status))
                        .set("updateTime", Json::int(at + 5));
                }
                orders[0] = orders[0]
                    .clone()
                    .set("executedQty", Json::str("0.1"))
                    .set("cummulativeQuoteQty", Json::str("10"));
                btc = btc.set("allOrders", Json::array(orders));
                trades.push(
                    trade
                        .set("id", Json::int(9002))
                        .set("qty", Json::str("0.06"))
                        .set("quoteQty", Json::str("6"))
                        .set("commission", Json::str("0.006"))
                        .set("time", Json::int(at + 5)),
                );
            }
            let btc = btc.set("myTrades", Json::array(trades));
            observed = observed.set("BTCUSDT", btc);
        }
        let doc = current.controlled_statement(observed).unwrap();
        let pin = seals[step];
        if step == 0 && traded {
            // No history was available when the first partial appeared.
            // The later refresh must not erase the already observed 0.04.
            let mut staged = core.clone();
            staged
                .observe_unranged_spot_inventory(&current, &logical, &mono)
                .unwrap();
            let saved = staged.drain_events();
            let mut replayed = core.clone();
            replayed.replay_events(&saved).unwrap();
            let compact =
                EconomicCore::from_recovery_image(staged.compact_recovery_image().unwrap())
                    .unwrap();
            let mut next = current.clone();
            next.wallet = next.wallet.set("updateTime", Json::int(at + 3));
            next.after = Some(next.wallet.clone());
            next.pages[0].observed_ms = at + 3;
            next.pages[0].orders[0] = next.pages[0].orders[0]
                .clone()
                .set("updateTime", Json::int(at + 3));
            let symbols = doc.get("symbols").unwrap();
            let btc = symbols.get("BTCUSDT").unwrap();
            let mut orders = btc.get("allOrders").unwrap().as_array().unwrap().clone();
            orders[0] = orders[0].clone().set("updateTime", Json::int(at + 3));
            let build = |when| {
                let trade = btc.get("myTrades").unwrap().as_array().unwrap()[0]
                    .clone()
                    .set("time", Json::int(when));
                let updated = btc
                    .clone()
                    .set("allOrders", Json::array(orders.clone()))
                    .set("myTrades", Json::array(vec![trade]));
                doc.clone()
                    .set("through_ms", Json::int(at + 3))
                    .set("symbols", symbols.clone().set("BTCUSDT", updated))
            };
            for mut fork in [staged, replayed, compact] {
                let digest = fork.semantic_digest();
                let moved = build(at + 3);
                assert!(fork
                    .reconcile_empty_spot_origins(
                        &next,
                        moved.clone(),
                        Digest::of_json(&moved),
                        &claims,
                        &logical,
                        &mono
                    )
                    .is_err());
                assert_eq!(fork.semantic_digest(), digest);
                assert!(fork.drain_events().is_empty());
                let valid = build(at + 2);
                assert_eq!(
                    fork.reconcile_empty_spot_origins(
                        &next,
                        valid.clone(),
                        Digest::of_json(&valid),
                        &claims,
                        &logical,
                        &mono
                    ),
                    Ok(true)
                );
            }
        }
        if step == 1 {
            // A different manual request can have identical order terms.
            // Even a matching new pin must not change the original logical ID.
            let other = terms.clone().set("request_id", Json::str("other-ticket"));
            let owner = archived_desk
                .get("owner")
                .unwrap()
                .clone()
                .set("request_id", Json::str("other-ticket"))
                .set("request_digest", Json::str(Digest::of_json(&other).hex()))
                .set("request", other);
            let forged = archived_desk.clone().set("owner", owner);
            let mut altered = claims.clone();
            altered[1] = (Digest::of_json(&forged), forged);
            let prior = core.semantic_digest();
            assert!(core
                .reconcile_empty_spot_origins(&current, doc.clone(), pin, &altered, &logical, &mono)
                .is_err());
            assert_eq!(prior, core.semantic_digest());
            assert!(core.drain_events().is_empty());
        }
        if step == 3 {
            // Fork from the same actual pre-loss writer and prefix four.
            // B gets price improvement at the same time as A's second fill.
            let expected_pair = |mut orders: Vec<Json>, mut fills: Vec<Json>, pending: bool| {
                orders[1] = orders[1]
                    .clone()
                    .set("status", Json::str("FILLED"))
                    .set("executedQty", Json::str("0.1"))
                    .set("cummulativeQuoteQty", Json::str("9.9"));
                let t=Json::parse(r#"{"symbol":"BTCUSDT","orderId":702,"price":"99","id":9003,"isBuyer":true,"qty":"0.1","quoteQty":"9.9","commissionAsset":"USDT"}"#).unwrap()
                    .set("time",Json::int(at+5)).set("commissionPending",Json::Bool(pending))
                    .set("commission",Json::str(if pending{"0"}else{"0.0099"}));
                fills.push(t);
                blank
                    .clone()
                    .set("allOrders", Json::array(orders))
                    .set("myTrades", Json::array(fills))
            };
            let symbols = doc.get("symbols").unwrap();
            let btc = symbols.get("BTCUSDT").unwrap();
            let orders = btc.get("allOrders").unwrap().as_array().unwrap().clone();
            let fills = btc.get("myTrades").unwrap().as_array().unwrap().clone();
            // The fork may extend only the already independently sealed baseline.
            assert_eq!(Digest::of_json(&doc), pin);
            for pending in [true, false] {
                let pair = expected_pair(orders.clone(), fills.clone(), pending);
                let mut observed = current.clone();
                let mut balances = observed
                    .wallet
                    .get("balances")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .clone();
                balances[0] = balances[0].clone().set(
                    "free",
                    Json::str(if pending { "9960.09" } else { "9960.0801" }),
                );
                balances[1] = balances[1].clone().set("free", Json::str("0.2"));
                observed.wallet = observed.wallet.set("balances", Json::array(balances));
                observed.after = Some(observed.wallet.clone());
                let pair_doc = doc
                    .clone()
                    .set("symbols", symbols.clone().set("BTCUSDT", pair));
                let mut both = core.clone();
                both.reconcile_empty_spot_origins(
                    &observed,
                    pair_doc.clone(),
                    Digest::of_json(&pair_doc),
                    &claims,
                    &logical,
                    &mono,
                )
                .unwrap();
                let first = both.drain_events();
                assert_eq!(first.len(), 1);
                both = EconomicCore::from_recovery_image(both.compact_recovery_image().unwrap())
                    .unwrap();
                both.set_stream_epoch(7);
                let mut tail = both.clone();
                let later = at + 6;
                observed.pages[0].observed_ms = later;
                observed.wallet = observed.wallet.set("updateTime", Json::int(later));
                observed.after = Some(observed.wallet.clone());
                let paired = pair_doc.set("through_ms", Json::int(later));
                let book = |target: &mut EconomicCore, orders: &[(&str, i64)]| {
                    target.settle_empty_spot_buys(
                        &observed,
                        paired.clone(),
                        Digest::of_json(&paired),
                        funding.clone(),
                        funding_pin,
                        orders,
                        &logical,
                        &mono,
                    )
                };
                let keys = [("BTCUSDT", 702), ("BTCUSDT", 701)];
                for one in &keys {
                    assert!(book(&mut both, &[*one]).is_err());
                }
                assert_eq!(tail.semantic_digest(), both.semantic_digest());
                assert!(both.drain_events().is_empty());
                if pending {
                    assert!(book(&mut both, &keys).is_err());
                    assert!(both.drain_events().is_empty());
                    assert_eq!(both.semantic_digest(), tail.semantic_digest());
                    continue;
                }
                assert_eq!(book(&mut both, &keys), Ok(true));
                let issued = both.drain_events();
                assert_eq!(issued.len(), 1);
                tail.replay_events(&issued).unwrap();
                let mut full = replay.clone();
                full.replay_events(&journal).unwrap();
                full.replay_events(&first).unwrap();
                full.replay_events(&issued).unwrap();
                let mut restored =
                    EconomicCore::from_recovery_image(both.compact_recovery_image().unwrap())
                        .unwrap();
                assert_eq!(book(&mut restored, &[keys[1], keys[0]]), Ok(false));
                assert!(restored.drain_events().is_empty());
                for c in [&both, &tail, &full, &restored] {
                    assert_eq!(c.semantic_digest(), both.semantic_digest());
                    let quote = AssetId::new("USDT").unwrap();
                    let base = AssetId::new("BTC").unwrap();
                    assert_eq!(c.ledger().total(&quote), Ok(cash("9980.0801")));
                    assert_eq!(c.ledger().total(&base), Ok(cash("0.2")));
                    for (name, free, cost, fees) in [
                        ("A", "19.99", "10", "0.01"),
                        ("B", "20.0901", "9.9", "0.0099"),
                    ] {
                        let owner = c
                            .ledger()
                            .strategy(&StrategyId::new(name).unwrap())
                            .unwrap();
                        assert_eq!(owner.assets.balance(&quote).free, cash(free));
                        assert_eq!(owner.assets.balance(&base).free, cash("0.1"));
                        assert_eq!(owner.lot_cost(&base), Ok(cash(cost)));
                        assert_eq!(owner.fees_paid, cash(fees));
                    }
                    assert_eq!(c.controlled_spot_responsibilities().unwrap().len(), 2);
                    assert!(c.capital().confirmed_grant().is_none());
                }
            }
        }
        let mut suffix = core.clone();
        let checkpoint = suffix.clone();
        let mut incomplete = current.clone();
        incomplete.pages.clear();
        assert!(core
            .reconcile_empty_spot_origins(&incomplete, doc.clone(), pin, &claims, &logical, &mono)
            .is_err());
        assert_eq!(core.semantic_digest(), checkpoint.semantic_digest());
        assert!(core.drain_events().is_empty());
        assert!(core
            .reconcile_empty_spot_origins(&current, doc.clone(), pin, &claims, &logical, &mono)
            .unwrap());
        let issued = core.drain_events();
        assert_eq!(issued.len(), 1);
        suffix.replay_events(&issued).unwrap();
        assert_eq!(suffix.semantic_digest(), core.semantic_digest());
        persist(sim, &replay, &checkpoint, &mut core, &issued);
        assert!(!core
            .reconcile_empty_spot_origins(&current, doc.clone(), pin, &claims, &logical, &mono)
            .unwrap());
        assert!(core.drain_events().is_empty());
        journal.extend(issued);
        let mut holds = Cash::ZERO;
        let held = core.controlled_spot_responsibilities().unwrap();
        assert_eq!(held.len(), 4);
        for row in held {
            holds = holds
                .checked_add(cash(row.str_field("required_hold").unwrap()))
                .unwrap();
            let id = row.get("raw").unwrap().int_field("orderId").unwrap();
            let kind = row.str_field("attribution").unwrap();
            if id == 701 && traded {
                let trades = row.get("historical_trades").unwrap().as_array().unwrap();
                assert_eq!(trades.len(), if step == 3 { 2 } else { 1 });
                if step == 3 {
                    assert_eq!(trades[1].int_field("id"), Ok(9002));
                    assert_eq!(trades[1].str_field("commission"), Ok("0.006"));
                }
                assert_eq!(trades[0].int_field("id"), Ok(9001));
                assert_eq!(trades[0].bool_field("commissionPending"), Ok(step == 0));
                assert_eq!(
                    trades[0].str_field("commission"),
                    Ok(if step == 0 { "0" } else { "0.004" })
                );
                assert_eq!(row.str_field("remaining_qty"), Ok("0.06"));
                assert_eq!(row.str_field("required_hold"), Ok("6.006"));
            }
            match id {
                701 | 702 if id == 701 || step >= 2 => {
                    assert_eq!(kind, "STRATEGY");
                    if step == 3 {
                        let terminal = row.get("historical_order").unwrap();
                        assert_eq!(
                            terminal.str_field("status"),
                            Ok(if id == 701 { "FILLED" } else { "CANCELED" })
                        );
                        assert_eq!(row.str_field("execution_state"), Ok("OPEN"));
                    }
                    let owner = row.get("historical_owner").unwrap();
                    assert_eq!(owner.str_field("task_id"), Ok("desktop"));
                    assert_eq!(
                        owner.str_field("book"),
                        Ok(if id == 701 { "A" } else { "B" })
                    );
                    assert_eq!(owner.get("owner").unwrap().int_field("generation"), Ok(1));
                }
                703 if step >= 1 => assert_eq!(kind, "PERSONAL"),
                _ => assert_eq!(kind, "EXTERNAL"),
            }
        }
        assert_eq!(holds, cash(if traded { "36.036" } else { "40.04" }));
        if step == 3 {
            core =
                EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
            core.set_stream_epoch(7);
            let checkpoint = core.clone();
            let end = at + 6;
            current.pages[0].observed_ms = end;
            current.wallet = current.wallet.set("updateTime", Json::int(end));
            current.after = Some(current.wallet.clone());
            let doc = doc.set("through_ms", Json::int(end));
            let seal = seals[4];
            for id in [701, 703, 704] {
                assert!(core
                    .confirm_empty_spot_cancellation(
                        &current,
                        doc.clone(),
                        seal,
                        "BTCUSDT",
                        id,
                        &logical,
                        &mono
                    )
                    .is_err());
                assert_eq!(core.semantic_digest(), checkpoint.semantic_digest());
                assert!(core.drain_events().is_empty());
            }
            assert_eq!(
                core.confirm_empty_spot_cancellation(
                    &current,
                    doc.clone(),
                    seal,
                    "BTCUSDT",
                    702,
                    &logical,
                    &mono
                ),
                Ok(true)
            );
            let issued = core.drain_events();
            assert_eq!(issued.len(), 1);
            persist(sim, &replay, &checkpoint, &mut core, &issued);
            journal.extend(issued);
            assert_eq!(
                core.confirm_empty_spot_cancellation(
                    &current,
                    doc.clone(),
                    seal,
                    "BTCUSDT",
                    702,
                    &logical,
                    &mono
                ),
                Ok(false)
            );
            assert!(core.drain_events().is_empty());
            use std::collections::BTreeMap;
            let mut remaining = BTreeMap::new();
            for row in core.controlled_spot_responsibilities().unwrap() {
                let id = row.get("raw").unwrap().int_field("orderId").unwrap();
                assert!(remaining
                    .insert(id, cash(row.str_field("required_hold").unwrap()))
                    .is_none());
            }
            assert_eq!(
                remaining,
                BTreeMap::from([
                    (701, cash("6.006")),
                    (703, cash("10.01")),
                    (704, cash("10.01"))
                ])
            );
            let view = core.last_spot_inventory().unwrap();
            assert_eq!(view.bool_field("bounded"), Ok(false));
            let usdt = view.get("resources").unwrap().get("USDT").unwrap();
            assert_eq!(usdt.str_field("effective_hold"), Ok("26.026"));
            assert_eq!(usdt.str_field("venue_locked"), Ok("20"));
            assert_eq!(usdt.str_field("additional_hold"), Ok("6.026"));
            assert_eq!(core.ledger().to_state_json(), ledger);
            core =
                EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
            core.set_stream_epoch(8);
            let checkpoint = core.clone();
            let end = at + 7;
            current.pages[0].observed_ms = end;
            current.wallet = current.wallet.set("updateTime", Json::int(end));
            current.after = Some(current.wallet.clone());
            let doc = doc.set("through_ms", Json::int(end));
            let funding = Json::parse(&std::fs::read_to_string(&funding_file).unwrap()).unwrap();
            let seal = seals[5];
            let restore =
                |core: &mut EconomicCore, archive: Json, pin: Digest, ids: &[(&str, i64)]| {
                    core.settle_empty_spot_buys(
                        &current,
                        doc.clone(),
                        seal,
                        archive,
                        pin,
                        ids,
                        &logical,
                        &mono,
                    )
                };
            let selected = [("BTCUSDT", 701)];
            for id in [702, 703, 704] {
                assert!(
                    restore(&mut core, funding.clone(), funding_pin, &[("BTCUSDT", id)]).is_err()
                );
            }
            assert!(restore(&mut core, funding.clone(), Digest::ZERO, &selected).is_err());
            assert!(restore(
                &mut core,
                funding.clone(),
                funding_pin,
                &[selected[0], selected[0]]
            )
            .is_err());
            let books = funding.get("books").unwrap();
            let swapped = funding.clone().set(
                "books",
                books.clone().set("A", books.get("B").unwrap().clone()),
            );
            assert!(restore(
                &mut core,
                swapped.clone(),
                Digest::of_json(&swapped),
                &selected
            )
            .is_err());
            let shifted = funding.clone().set(
                "books",
                books
                    .clone()
                    .set(
                        "A",
                        books.get("A").unwrap().clone().set("cash", Json::str("29")),
                    )
                    .set(
                        "B",
                        books.get("B").unwrap().clone().set("cash", Json::str("31")),
                    ),
            );
            assert!(restore(
                &mut core,
                shifted.clone(),
                Digest::of_json(&shifted),
                &selected
            )
            .is_err());
            assert_eq!(core.semantic_digest(), checkpoint.semantic_digest());
            assert!(core.drain_events().is_empty());
            assert_eq!(
                restore(&mut core, funding.clone(), funding_pin, &selected),
                Ok(true)
            );
            let issued = core.drain_events();
            assert_eq!(issued.len(), 1);
            persist(sim, &replay, &checkpoint, &mut core, &issued);
            journal.extend(issued);
            core =
                EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(
                restore(&mut core, funding.clone(), funding_pin, &selected),
                Ok(false)
            );
            assert!(core.drain_events().is_empty());
            check_posted(&core, &checkpoint);
            let mut tape = core.clone();
            let mut trade =
                myrmeon_core::event::VenueReport::from_json(claims[0].1.get("ack").unwrap())
                    .unwrap();
            trade.kind = VenueReportKind::PartiallyFilled;
            trade.native_trade_id = Some("9001".into());
            trade.qty = Qty::parse("0.04").unwrap();
            trade.fee = cash("0.004");
            trade.gross_quote = Some(cash("4"));
            trade.time.ticks_ns = (at + 2) * 1_000_000;
            tape.apply_report(&trade, &logical, &mono).unwrap();
            trade.fee = cash("0.005");
            assert!(tape.apply_report(&trade, &logical, &mono).is_err());
            assert!(tape.drain_events().is_empty());
            assert_eq!(tape.semantic_digest(), core.semantic_digest());
            trade.native_trade_id = Some("9010".into());
            trade.venue_order_id = "799".into();
            trade.client_order_id = "external".into();
            trade.time.ticks_ns = (at + 8) * 1_000_000;
            tape.apply_report(&trade, &logical, &mono).unwrap();
            let events = tape.drain_events();
            assert_eq!(events.len(), 1);
            let mut tail = core.clone();
            tail.replay_events(&events).unwrap();
            assert_eq!(tail.semantic_digest(), tape.semantic_digest());
            let restored =
                EconomicCore::from_recovery_image(tape.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(restored.semantic_digest(), tail.semantic_digest());
            let (sale_pin, path, client) = &pins[3];
            batches::extend(
                sim,
                &replay,
                &mut core,
                &mut journal,
                &mut persist,
                &funding,
                funding_pin,
                &claims,
                (*sale_pin, jsonutil::load(path).unwrap()),
                client,
                &doc,
                &pins[4..],
                at,
            );
        } else {
            assert_eq!(core.ledger().to_state_json(), ledger);
        }
        assert!(core.capital().confirmed_grant().is_none());
        assert_eq!(core.metrics().fills, 0);
        assert_eq!(core.metrics().open_orders, 0);
    }
    replay.replay_events(&journal).unwrap();
    assert_eq!(core.semantic_digest(), replay.semantic_digest());
}

fn check_posted(core: &EconomicCore, before: &EconomicCore) {
    let quote = AssetId::new("USDT").unwrap();
    let base = AssetId::new("BTC").unwrap();
    let ledger = core.ledger();
    assert_eq!(ledger.total(&quote), Ok(cash("9989.99")));
    assert_eq!(ledger.total(&base), Ok(cash("0.1")));
    let a = ledger.strategy(&StrategyId::new("A").unwrap()).unwrap();
    assert_eq!(a.assets.balance(&quote).free, cash("19.99"));
    assert_eq!(a.fees_paid, cash("0.01"));
    assert_eq!(a.assets.balance(&base).free, cash("0.1"));
    let lots: Vec<_> = a.lots_for(&base).collect();
    assert_eq!(lots.len(), 2);
    for (lot, qty, cost, fee) in [
        (lots[0], "0.04", "4", "0.004"),
        (lots[1], "0.06", "6", "0.006"),
    ] {
        assert_eq!(
            (lot.qty, lot.cost, lot.open_entry_fee().unwrap()),
            (cash(qty), cash(cost), cash(fee))
        );
        assert!(lot.fill_ref.is_some());
    }
    assert_ne!(lots[0].fill_ref, lots[1].fill_ref);
    for name in ["B", "C", "desk-tickets"] {
        let id = StrategyId::new(name).unwrap();
        assert_eq!(
            ledger.strategy(&id).unwrap().to_state_json(),
            before.ledger().strategy(&id).unwrap().to_state_json()
        );
    }
    let held = core.controlled_spot_responsibilities().unwrap();
    assert_eq!(held.len(), 2);
    assert_eq!(
        held.iter()
            .map(|row| row.get("raw").unwrap().int_field("orderId").unwrap())
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([703, 704])
    );
    let view = core.last_spot_inventory().unwrap();
    let usdt = view.get("resources").unwrap().get("USDT").unwrap();
    assert_eq!(usdt.str_field("effective_hold"), Ok("20.02"));
    assert_eq!(usdt.str_field("venue_locked"), Ok("20"));
    assert_eq!(view.bool_field("bounded"), Ok(false));
    assert!(core.capital().confirmed_grant().is_none());
}
