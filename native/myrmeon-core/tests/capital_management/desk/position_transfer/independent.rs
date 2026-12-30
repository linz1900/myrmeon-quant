use super::*;
use myrmeon_core::event::SpotFeePolicy;
use myrmeon_core::{
    core::{
        ClientIdFormat, ClientRangeRequest, IndependentSpotEvidence, SpotInventoryPage,
        SpotInventoryScan,
    },
    event::{DecisionProposal, TransportKind},
    native_order::NativeOrder,
};

fn activate_symbol(f: &mut Fixture, book: &str, symbol: &str) {
    let row = activate(&format!("run-{book}"), book, 1, None);
    let manifest = Json::object().set("strategy_version", Json::str("1"));
    let definition = Json::object()
        .set("instrument", Json::str(symbol))
        .set("manifest", manifest.clone());
    let contract = row
        .get("contract")
        .unwrap()
        .clone()
        .set(
            "config_digest",
            Json::str(Digest::of_json(&definition).hex()),
        )
        .set(
            "manifest_digest",
            Json::str(Digest::of_json(&manifest).hex()),
        )
        .set("definition", definition);
    committed(f, row.set("contract", contract));
}
fn place(
    f: &Fixture,
    book: &str,
    symbol: &str,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
) -> DecisionProposal {
    let mut p = make_proposal(
        f,
        &strategy(book),
        slot,
        side,
        price,
        qty,
        Product::Spot,
        symbol,
    );
    p.trigger_key.mode = Mode::LiveControlled;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    p.actions = vec![Action::PlaceNative {
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new(symbol).unwrap(),
        product: Product::Spot,
        side,
        price: Price::parse(price).unwrap(),
        qty: Qty::parse(qty).unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    p
}
fn buy(
    f: &mut Fixture,
    book: &str,
    symbol: &str,
    slot: u32,
    price: &str,
    kind: VenueReportKind,
) -> String {
    let mut p = place(f, book, symbol, slot, Side::Buy, price, "1");
    // The first transfer leg comes from a legacy IOC, the second from GTC.
    if slot == 1 {
        p.actions = vec![Action::PlaceIoc {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new(symbol).unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price: Price::parse(price).unwrap(),
            qty: Qty::parse("1").unwrap(),
        }];
    }
    let r = f
        .core
        .admit(&p, &f.logical, &f.mono, Some(Price::parse(price).unwrap()))
        .unwrap();
    assert_eq!(r.disposition, Disposition::Accepted, "{r:?}");
    let o = &r.order_refs[0];
    let mut t = transport_start(f, o, "writer", u64::from(slot) * 2 - 1);
    f.core
        .install_transport_fact(&t, &f.logical, &f.mono)
        .unwrap();
    t.writer_sequence += 1;
    t.kind = TransportKind::HandedOff;
    f.core
        .install_transport_fact(&t, &f.logical, &f.mono)
        .unwrap();
    let mut report = if kind == VenueReportKind::Filled {
        fill_report(
            f,
            o,
            VenueReportKind::Filled,
            "1",
            price,
            "0.1",
            &(100 + slot).to_string(),
            symbol,
        )
    } else {
        fill_report(f, o, kind, "0", "0", "0", "", symbol)
    };
    report.venue = VenueId::new("binance").unwrap();
    report.time.ticks_ns = i64::from(slot) * 1_000_000;
    if kind == VenueReportKind::Filled {
        report.venue_order_id = (700 + slot).to_string();
        if f.core.config().descriptor.spot_fees == SpotFeePolicy::Base {
            report.fee_asset = asset("BTC");
            report.fee = cash("0.001");
        }
    } else {
        if kind == VenueReportKind::Unknown {
            report.venue_order_id.clear();
        } else {
            report.venue_order_id = "881".into();
        }
        report.native_trade_id = None;
    }
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    o.client_order_id.as_str().into()
}

#[path = "bounded.rs"]
mod bounded;

fn tagged_range(f: &mut Fixture, opening: &Json, owners: &[&str]) -> Vec<DomainEvent> {
    let mut events = f.core.drain_events();
    let start = f.core.next_client_ordinal();
    let opening_digest = Digest::of_json(opening);
    let slots = owners
        .iter()
        .enumerate()
        .map(|(i, id)| {
            f.core
                .managed_client_slot(opening_digest, (i + 1) as u16, &strategy(id), "1")
                .unwrap()
        })
        .collect();
    let request = ClientRangeRequest {
        opening_digest,
        slots,
        writer_epoch: f.core.stream_epoch(),
        stream_id: myrmeon_core::multidomain::journal_stream_id(
            &f.core.config().descriptor.risk_domain,
        ),
        session_id: Digest::of(b"session"),
        recovery_anchor: Digest::of(b"anchor"),
        predecessor: Digest::ZERO,
        verified_upper_bound: Some(start),
        durable_prefix: f.core.seq(),
        durable_digest: f.core.last_event_id().unwrap(),
        format: ClientIdFormat::TaggedV1,
        start,
        end_exclusive: start + 100,
    };
    let row = f
        .core
        .reserve_native_client_ids(request, &f.logical, &f.mono)
        .unwrap();
    events.extend(f.core.drain_events());
    f.core.confirm_native_client_ids(&row).unwrap();
    events
}

#[test]
fn independent_portfolio_transfer_and_tagged_partial_sale() {
    exercise_sale(false, false);
}
#[test]
fn independent_portfolio_base_fee_net_inventory_and_sale_hold() {
    exercise_sale(true, false);
}
#[test]
fn independent_portfolio_bounded_transfer_and_tagged_partial_sale() {
    exercise_sale(false, true);
}
#[test]
fn independent_portfolio_bounded_base_fee_net_inventory_and_sale_hold() {
    exercise_sale(true, true);
}
fn exercise_sale(base_fee: bool, bounded: bool) {
    let mut f = desk_mode(Mode::LiveControlled);
    if base_fee {
        let mut cfg = f.core.config().clone();
        cfg.descriptor.spot_fees = SpotFeePolicy::Base;
        f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
        f.core
            .install_balance(&asset("USDT"), cash("15000"))
            .unwrap();
        f.core
            .allocate(&strategy("opening"), &asset("USDT"), cash("8800"))
            .unwrap();
    }
    for base in ["ETH", "SOL"] {
        f.core
            .install_spot_instrument(
                InstrumentId::new(format!("{base}USDT")).unwrap(),
                asset(base),
            )
            .unwrap();
    }
    let opening = f.core.to_state_json();
    let lane = Digest::of(b"isolated lane");
    let binding = Digest::of(b"isolated approval");
    let symbols = ["BTCUSDT", "ETHUSDT", "SOLUSDT"];
    let g = if base_fee {
        grant("1500", true, None)
    } else {
        grant_mode("1500", "1500", true, Mode::LiveControlled)
    }
    .set("credential_binding", Json::str(binding.hex()))
    .set(
        "instruments",
        Json::array(symbols.iter().map(|s| Json::str(*s)).collect()),
    );
    if base_fee {
        committed(&mut f, g);
    } else {
        let source = g.get("principal_source").unwrap().clone().set(
            "strategies_by_task",
            Json::object().set("main-task", Json::parse(r#"["A","B","C","D"]"#).unwrap()),
        );
        committed(&mut f, g.set("principal_source", source));
    }
    for (id, symbol) in [("A", "BTCUSDT"), ("B", "ETHUSDT"), ("D", "SOLUSDT")] {
        committed(
            &mut f,
            allocate(&format!("draw-{id}"), id, "300", "main-task"),
        );
        activate_symbol(&mut f, id, symbol);
    }
    let buyer = if base_fee {
        committed(&mut f, allocate("draw-C", "C", "300", "main-task"));
        activate_symbol(&mut f, "C", "BTCUSDT");
        "C"
    } else {
        "A"
    };
    buy(&mut f, buyer, "BTCUSDT", 1, "100", VenueReportKind::Filled);
    buy(&mut f, buyer, "BTCUSDT", 2, "100", VenueReportKind::Filled);
    if !base_fee {
        let movement = transfer_position(
            "move-C",
            "C",
            "C",
            "main-task",
            &[("A", "1.25")],
            f.core.financial_revision(),
        )
        .set("instrument", Json::str("BTCUSDT"))
        .set("asset", Json::str("BTC"));
        committed(&mut f, movement);
        activate_symbol(&mut f, "C", "BTCUSDT");
    }
    let mut events = tagged_range(&mut f, &opening, &["A", "B", "C", "D"]);
    let unsent = place(&f, "A", "BTCUSDT", 6, Side::Buy, "10", "1");
    let receipt = f
        .core
        .admit(
            &unsent,
            &f.logical,
            &f.mono,
            Some(Price::parse("10").unwrap()),
        )
        .unwrap();
    let order = &receipt.order_refs[0];
    assert!(f.core.independent_history_orders().is_err());
    f.core
        .install_local_not_sent(
            &order.logical_order_id,
            myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff,
            &Json::object().set("reason", Json::str("synthetic pre-write fence")),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    let other = buy(&mut f, "D", "SOLUSDT", 3, "12", VenueReportKind::Accepted);
    let disputed = buy(&mut f, "B", "ETHUSDT", 4, "10", VenueReportKind::Unknown);
    assert!(f.core.capital_domain_uncertain());
    let history = f.core.independent_history_orders().unwrap();
    assert_eq!(history.len(), 5);
    assert!(
        history
            .iter()
            .any(|r| r.native_order.is_none() && r.state == OrderState::Filled)
    );
    assert!(
        history
            .iter()
            .any(|r| r.id == order.logical_order_id && r.state == OrderState::ProvenNotSent)
    );
    let cut =
        |fee: &str, locked: &str, head: Digest, alias: &str, shortfall: bool, extra_eth: &str| {
            let free = match (shortfall, base_fee) {
                (true, true) => "9788",
                (true, false) => "9787.8",
                (false, true) => "14768",
                (false, false) => "14767.8",
            };
            let balances = vec![
                ("USDT", free, locked),
                ("BTC", if base_fee { "1.998" } else { "2" }, "0"),
                ("ETH", extra_eth, "0"),
                ("SOL", "0", "0"),
            ];
            let wallet = Json::parse(
                r#"{"uid":17,"updateTime":100,"accountType":"SPOT",
          "openOrdersComplete":true,"nextCursor":null,"openOrderCount":3,
          "makerCommission":10,"takerCommission":10,"historyFromId":0,
          "tradeCounts":{"BTCUSDT":2,"ETHUSDT":0,"SOLUSDT":0}}"#,
            )
            .unwrap()
            .set(
                "balances",
                Json::array(
                    balances
                        .into_iter()
                        .map(|(asset, free, locked)| {
                            Json::object()
                                .set("asset", Json::str(asset))
                                .set("free", Json::str(free))
                                .set("locked", Json::str(locked))
                        })
                        .collect(),
                ),
            );
            let bid = |id, symbol, price| {
                Json::parse(
                    r#"{"side":"BUY","origQty":"1","executedQty":"0",
          "type":"LIMIT","timeInForce":"GTC","status":"NEW","orderListId":-1,"updateTime":4}"#,
                )
                .unwrap()
                .set("orderId", Json::int(id))
                .set("symbol", Json::str(symbol))
                .set("price", Json::str(price))
            };
            let price = if shortfall { "2500" } else { "10" };
            let orders = vec![
                bid(1, "ETHUSDT", price),
                bid(2, "ETHUSDT", price),
                bid(881, "SOLUSDT", "12").set("clientOrderId", Json::str(alias)),
            ];
            let scan = SpotInventoryScan {
                account: f.core.config().descriptor.account.clone(),
                venue: VenueId::new("binance").unwrap(),
                native_uid: 17,
                after: Some(wallet.clone()),
                wallet,
                pages: vec![SpotInventoryPage {
                    cursor: None,
                    next_cursor: None,
                    observed_ms: 100,
                    orders,
                }],
            };
            let history = symbols
                .iter()
                .map(|symbol| {
                    let trades = if *symbol == "BTCUSDT" {
                        (1..3)
                            .map(|i| {
                                Json::parse(
                                    r#"{"symbol":"BTCUSDT","price":"100","qty":"1",
                  "quoteQty":"100","commissionAsset":"USDT","isBuyer":true}"#,
                                )
                                .unwrap()
                                .set(
                                    "commissionAsset",
                                    Json::str(if base_fee { "BTC" } else { "USDT" }),
                                )
                                .set("commission", Json::str(fee))
                                .set("id", Json::int(100 + i))
                                .set("orderId", Json::int(700 + i))
                                .set("time", Json::int(i))
                            })
                            .collect()
                    } else {
                        vec![]
                    };
                    Json::parse(
                        r#"{"uid":17,"updateTime":100,"fromId":0,"limit":4000,"nextCursor":null}"#,
                    )
                    .unwrap()
                    .set("symbol", Json::str(*symbol))
                    .set("trades", Json::array(trades))
                })
                .collect();
            let e = if bounded {
                IndependentSpotEvidence::new_bounded(scan, history, binding, head, f.mono.clone())
            } else {
                IndependentSpotEvidence::new(scan, history, binding, head, f.mono.clone())
            }
            .unwrap();
            let commitment = e.native_commitment(4, lane);
            assert!(
                e.clone()
                    .with_native_identity(4, lane, binding, Digest::ZERO)
                    .is_err()
            );
            e.with_native_identity(4, lane, binding, commitment)
                .unwrap()
        };
    let p = place(&f, "C", "BTCUSDT", 5, Side::Sell, "105", "0.5");
    let head = f.core.last_event_id().unwrap();
    let commission = if base_fee { "0.001" } else { "0.1" };
    for bad in [
        cut("0", "32", head, &other, false, "0"),
        cut(commission, "32", head, &disputed, false, "0"),
        // The 5,000 unallocated USDT cover principal but not the extra 5 in fees.
        // The separate manual book cannot supply the missing authority.
        cut(commission, "5012", head, &other, true, "0"),
        cut(commission, "31", head, &other, false, "0"),
        cut(commission, "32", Digest::of(b"changed"), &other, false, "0"),
    ] {
        assert!(
            f.core
                .check_counted_spot_sale_resources(&p, &bad, &f.mono)
                .is_err()
        );
    }
    let mut no_source = f.core.clone();
    no_source
        .install_balance(&asset("ETH"), cash("0.5"))
        .unwrap();
    let unexplained = cut(commission, "32", head, &other, false, "0.5");
    assert!(
        no_source
            .check_counted_spot_sale_resources(&p, &unexplained, &f.mono)
            .is_err()
    );
    let e = cut(commission, "32", head, &other, false, "0");
    let oversized = place(
        &f,
        "C",
        "BTCUSDT",
        5,
        Side::Sell,
        "105",
        if base_fee { "1.998" } else { "1.26" },
    );
    assert!(
        f.core
            .check_counted_spot_sale_resources(&oversized, &e, &f.mono)
            .is_err()
    );
    f.core
        .check_counted_spot_sale_resources(&p, &e, &f.mono)
        .unwrap();
    events.extend(f.core.drain_events());
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&events).unwrap();
    restored
        .check_counted_spot_sale_resources(&p, &e, &f.mono)
        .unwrap();
    assert!(
        restored
            .admit_independent_spot_sale(
                &p,
                &f.logical,
                &f.mono,
                Some(Price::parse("105").unwrap()),
                f.mono.ticks_ns + 1_000_000_000,
                &e
            )
            .is_err()
    );
    let r = f
        .core
        .admit_independent_spot_sale(
            &p,
            &f.logical,
            &f.mono,
            Some(Price::parse("105").unwrap()),
            f.mono.ticks_ns + 1_000_000_000,
            &e,
        )
        .unwrap();
    let o = &r.order_refs[0];
    assert!(o.client_order_id.as_str().contains("S03"));
    assert_eq!(
        Cash::from(o.reserved_qty),
        cash(if base_fee { "0.5005" } else { "0.5" })
    );
    let mut stale = f.mono.clone();
    stale.ticks_ns = e.valid_until_mono_ns() + 1;
    assert!(f.core.verify_independent_spot_sale(o, &e, &stale).is_err());
    let mut fenced = f.core.clone();
    fenced.fence_native_client_ids().unwrap();
    assert!(fenced.take_independent_spot_sale(o, &e, &f.mono).is_err());
    f.core.take_independent_spot_sale(o, &e, &f.mono).unwrap();
    assert!(f.core.take_independent_spot_sale(o, &e, &f.mono).is_err());
    assert!(f.core.capital_domain_uncertain());
    events.extend(f.core.drain_events());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    assert!(replay.take_independent_spot_sale(o, &e, &f.mono).is_err());
}
