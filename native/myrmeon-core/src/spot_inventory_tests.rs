fn inventory_lane() -> Fixture {
    let mut f = lane();
    register(&mut f, 41, 50);
    f.core.set_stream_epoch(2);
    f
}

fn local_binding(gtc: bool) -> (Fixture, VenueReport, SpotInventoryScan) {
    let mut f = lane();
    let local = if gtc {
        ticket(&mut f, "bound-ticket")
    } else {
        place(&mut f, 1, 1, "1").order_refs[0].clone()
    };
    let mut ack = fill_report(
        &f,
        &local,
        VenueReportKind::Accepted,
        "0",
        "100",
        "0",
        "fixture",
    );
    ack.venue = VenueId::new("binance").unwrap();
    ack.native_trade_id = None;
    ack.venue_order_id = "9101".into();
    f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    register(&mut f, 41, 50);
    f.core.set_stream_epoch(2);
    let row = inventory_row(9101)
        .set("price", Json::str("100"))
        .set("clientOrderId", Json::str(local.client_order_id.as_str()));
    let mut scan = inventory_scan(10, vec![row]);
    scan.wallet=scan.wallet.set("makerCommission",Json::int(10))
        .set("balances",Json::parse(r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9900","locked":"100"}]"#).unwrap());
    scan.after = Some(scan.wallet.clone());
    (f, ack, scan)
}

#[test]
fn inventory_terminal_native_key_cannot_reenter_as_an_external_order() {
    let (mut f, mut report, scan) = local_binding(true);
    report.kind = VenueReportKind::Canceled;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    let before = f.core.semantic_digest();
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .is_err());
    assert_eq!(f.core.semantic_digest(), before);
    assert_eq!(f.core.external_order_obligations().len(), 0);
}

#[test]
fn inventory_nonconflicting_v2_cut_upgrades_once_without_downgrade() {
    // Without local orders, v3 and v4 have identical projections. The only
    // difference from v2 is the empty map of uncertain bindings.
    let legacy = |core: &mut EconomicCore| {
        let mut event = core.drain_events().pop().unwrap();
        let mut projection = core.spot_inventory().unwrap().as_object().unwrap().clone();
        assert_eq!(
            projection.remove("uncertain_local_orders"),
            Some(Json::object())
        );
        let digest = Digest::of_json(&Json::Object(projection));
        event.payload = event
            .payload
            .set("schema", Json::str("myrmeon-spot-inventory/2"))
            .set("projection_digest", Json::str(digest.hex()));
        event.payload_digest = Digest::of_json(&event.payload);
        event.event_id = event.compute_event_id();
        event
    };
    let mut f = inventory_lane();
    let mut replay = f.core.clone();
    let scan = |stamp| inventory_scan(stamp, vec![inventory_row(9001)]);
    f.core
        .observe_spot_inventory(&scan(10), &f.logical, &f.mono)
        .unwrap();
    replay.replay_event(&legacy(&mut f.core)).unwrap();
    replay = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert!(replay.spot_inventory().is_none());
    assert_eq!(
        replay.last_spot_inventory().unwrap().bool_field("bounded"),
        Ok(true)
    );
    assert!(replay
        .observe_spot_inventory(&scan(11), &f.logical, &f.mono)
        .unwrap());
    assert_eq!(replay.external_order_obligations().len(), 1);
    let head = replay.drain_events().pop().unwrap();
    assert_eq!(
        head.payload.str_field("schema"),
        Ok("myrmeon-spot-inventory/4")
    );
    let mut writer = replay.clone();
    writer
        .observe_spot_inventory(&scan(12), &f.logical, &f.mono)
        .unwrap();
    let before = replay.semantic_digest();
    let mut v3 = writer.outbox.last().unwrap().clone();
    v3.payload = v3
        .payload
        .set("schema", Json::str("myrmeon-spot-inventory/3"));
    v3.payload_digest = Digest::of_json(&v3.payload);
    v3.event_id = v3.compute_event_id();
    assert!(replay.replay_event(&v3).is_err());
    assert!(replay.replay_event(&legacy(&mut writer)).is_err());
    assert_eq!(replay.semantic_digest(), before);
}

#[test]
fn inventory_incompatible_local_terms_cannot_create_an_external_copy() {
    let (mut f, _, scan) = local_binding(false);
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let snapshot = f.core.spot_inventory().unwrap();
    assert!(snapshot
        .get("restrictions")
        .unwrap()
        .as_array()
        .unwrap()
        .contains(&Json::str("INCOMPATIBLE_LOCAL_ORDER")));
    assert_eq!(
        snapshot
            .get("uncertain_local_orders")
            .unwrap()
            .as_object()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(snapshot.bool_field("bounded"), Ok(false));
    assert_eq!(f.core.external_order_obligations().len(), 0);
    assert_eq!(
        resource(&f.core, "USDT").str_field("effective_hold"),
        Ok("100.1")
    );
    let clone = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(clone.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn inventory_v2_uncertain_binding_replays_exactly_and_cannot_auto_transfer() {
    let (mut f, mut report, mut scan) = local_binding(true);
    report.kind = VenueReportKind::Unknown;
    report.venue_order_id.clear();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    let mut prior = f.core.clone();
    // Pin the previous v2 algorithm's output independently of the new writer.
    let digest = "1eee72a0da8b4f9b28465056980565859d8ff82679bfce61d327db29ab285c33";
    f.core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap();
    let mut old = f.core.drain_events().pop().unwrap();
    assert_eq!(
        old.payload.str_field("schema"),
        Ok("myrmeon-spot-inventory/4")
    );
    assert_eq!(f.core.external_order_obligations().len(), 0);
    old.payload = old
        .payload
        .set("schema", Json::str("myrmeon-spot-inventory/2"))
        .set("projection_digest", Json::str(digest));
    old.payload_digest = Digest::of_json(&old.payload);
    old.event_id = old.compute_event_id();
    prior.replay_event(&old).unwrap();
    let mut prior = EconomicCore::from_state_json(&prior.to_state_json()).unwrap();
    assert_eq!(prior.external_order_obligations().len(), 1);
    assert!(prior.spot_inventory().is_none());
    let historical = prior.last_spot_inventory().unwrap();
    assert_eq!(historical.bool_field("bounded"), Ok(false));
    assert_eq!(
        cut_resource(historical, "USDT").str_field("effective_hold"),
        Ok("200.2")
    );
    scan.wallet = scan.wallet.set("updateTime", Json::int(11));
    scan.after = Some(scan.wallet.clone());
    scan.pages[0].observed_ms = 11;
    assert!(prior
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .is_err());
    assert!(prior.drain_events().is_empty());
}

#[test]
fn inventory_prior_redelivery_needs_known_event_and_the_original_envelope() {
    let mut f = inventory_lane();
    let mut replay = f.core.clone();
    for stamp in [10, 11] {
        let scan = inventory_scan(stamp, vec![inventory_row(9001)]);
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
    }
    let events = f.core.drain_events();
    replay.replay_events(&events).unwrap();
    let before = replay.semantic_digest();
    replay.replay_events(&events).unwrap();
    let mut forged = events[0].clone();
    forged.mono_time.ticks_ns += 1;
    assert!(replay.replay_event(&forged).is_err());
    assert_eq!(before, replay.semantic_digest());
    let mut snapshot = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert!(snapshot.replay_event(&events[0]).is_err());
    snapshot.replay_event(&events[1]).unwrap();
    assert_eq!(before, snapshot.semantic_digest());
}

#[test]
fn inventory_single_key_with_an_unresolved_term_has_one_debit_across_scans() {
    let mut f = inventory_lane();
    let a = inventory_row(9001);
    let b = inventory_row(9002);
    let unknown = |row: &Json| row.clone().set("price", Json::Null);
    for (i, orders) in [
        vec![a.clone(), unknown(&b)],
        vec![unknown(&a), unknown(&b)],
        vec![a, b],
    ]
    .into_iter()
    .enumerate()
    {
        let scan = inventory_scan(10 + i as i64, orders);
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(f.core.external_order_obligations().len(), 2);
        let quote = resource(&f.core, "USDT");
        assert_eq!(
            quote.str_field("external_required"),
            Ok(if i == 2 {
                "205.00000004"
            } else {
                "102.50000002"
            })
        );
        assert_eq!(quote.get("usable"), Some(&Json::Null));
        f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    }
}

#[test]
fn inventory_base_fee_rounds_up_and_missing_or_untracked_balances_are_restricted() {
    let mut f = lane();
    f.core.config.descriptor.spot_fees = SpotFeePolicy::Base;
    register(&mut f, 41, 50);
    f.core.set_stream_epoch(2);
    let sell = inventory_row(9001)
        .set("side", Json::str("SELL"))
        .set("origQty", Json::str("2.00000001"));
    let first = inventory_scan(10, vec![sell.clone()]);
    assert!(f
        .core
        .observe_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap());
    let base = resource(&f.core, "BTC");
    assert_eq!(base.str_field("external_fee"), Ok("0.05000001"));
    assert_eq!(base.str_field("usable"), Ok("2.94999998"));
    for (i, raw) in [
        r#"[{"asset":"BTC","free":"5","locked":"0"}]"#,
        r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"10000","locked":"0"},{"asset":"BNB","free":"1","locked":"0"}]"#,
        r#"[{"asset":"BTC","free":"1","locked":"4"},{"asset":"USDT","free":"10000","locked":"0"}]"#,
        r#"[{"asset":"BTC","free":"7","locked":"0"},{"asset":"USDT","free":"10000","locked":"0"}]"#,
    ].into_iter().enumerate() {
        let mut scan=inventory_scan(11+i as i64,vec![sell.clone()]);
        scan.wallet=scan.wallet.set("balances",Json::parse(raw).unwrap());
        scan.after=Some(scan.wallet.clone());
        assert!(f.core.observe_spot_inventory(&scan,&f.logical,&f.mono).unwrap());
        assert_eq!(resource(&f.core,"BTC").get("usable"),Some(&Json::Null));
    }
}

fn inventory_row(id: i64) -> Json {
    Json::parse(
        r#"{"symbol":"BTCUSDT","clientOrderId":"acct.run-2","price":"100.00000001",
        "origQty":"1","executedQty":"0","status":"NEW","orderListId":-1,"updateTime":8,
        "type":"LIMIT","timeInForce":"GTC","side":"BUY"}"#,
    )
    .unwrap()
    .set("orderId", Json::int(id))
}

fn inventory_scan(at: i64, orders: Vec<Json>) -> SpotInventoryScan {
    let wallet = Json::parse(
        r#"{"uid":7819,"accountType":"SPOT","openOrdersComplete":true,
        "makerCommission":250,"takerCommission":10,"nextCursor":null,
        "balances":[{"asset":"USDT","free":"10000","locked":"0"},
                    {"asset":"BTC","free":"5","locked":"0"}]}"#,
    )
    .unwrap()
    .set("updateTime", Json::int(at))
    .set("openOrderCount", Json::int(orders.len() as i64));
    SpotInventoryScan {
        account: AccountId::new("acct-sim").unwrap(),
        venue: VenueId::new("binance").unwrap(),
        native_uid: 7819,
        after: Some(wallet.clone()),
        wallet,
        pages: vec![SpotInventoryPage {
            cursor: None,
            next_cursor: None,
            observed_ms: at,
            orders,
        }],
    }
}

fn resource<'a>(core: &'a EconomicCore, asset: &str) -> &'a Json {
    cut_resource(core.spot_inventory().unwrap(), asset)
}

fn cut_resource<'a>(cut: &'a Json, asset: &str) -> &'a Json {
    cut.get("resources").unwrap().get(asset).unwrap()
}

#[test]
fn inventory_account_scope_and_duplicate_native_rows_reject_the_whole_cut() {
    let mut f = inventory_lane();
    let original = f.core.semantic_digest();
    let row = inventory_row(9001);
    let first = inventory_scan(10, vec![row.clone()]);
    let mut account = first.clone();
    account.account = AccountId::new("other").unwrap();
    let mut venue = first.clone();
    venue.venue = VenueId::new("other").unwrap();
    let mut uid = first.clone();
    uid.native_uid += 1;
    let mut product = first.clone();
    product.wallet = product.wallet.set("accountType", Json::str("FUTURES"));
    let mut overlap = first.clone();
    overlap.pages[0].next_cursor = Some("p2".into());
    overlap.pages.push(SpotInventoryPage {
        cursor: Some("p2".into()),
        next_cursor: None,
        observed_ms: 10,
        orders: vec![row.clone()],
    });
    let mut duplicate_balance = first.clone();
    let balances = Json::parse(
        r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"BTC","free":"5","locked":"0"}]"#,
    )
    .unwrap();
    duplicate_balance.wallet = duplicate_balance.wallet.set("balances", balances);
    for bad in [
        account,
        venue,
        uid,
        product,
        overlap,
        duplicate_balance,
        inventory_scan(10, vec![row.clone(), row.clone()]),
        inventory_scan(
            10,
            vec![row.clone(), row.clone().set("price", Json::str("99"))],
        ),
    ] {
        assert!(f
            .core
            .observe_spot_inventory(&bad, &f.logical, &f.mono)
            .is_err());
        assert_eq!(f.core.semantic_digest(), original);
        assert!(f.core.drain_events().is_empty());
    }
    assert!(f
        .core
        .observe_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap());
    let accepted = f.core.semantic_digest();
    assert!(!f
        .core
        .observe_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap());
    let mut other = inventory_scan(11, vec![row.clone()]);
    other.native_uid = 7820;
    other.wallet = other.wallet.set("uid", Json::int(7820));
    other.after = Some(other.wallet.clone());
    for bad in [
        other,
        inventory_scan(9, vec![row.clone()]),
        inventory_scan(10, vec![]),
        inventory_scan(11, vec![row.clone().set("side", Json::str("SELL"))]),
        inventory_scan(11, vec![row.clone().set("price", Json::str("90"))]),
        inventory_scan(11, vec![row.clone().set("origQty", Json::str("2"))]),
    ] {
        assert!(f
            .core
            .observe_spot_inventory(&bad, &f.logical, &f.mono)
            .is_err());
        assert_eq!(f.core.semantic_digest(), accepted);
    }
    assert_eq!(f.core.drain_events().len(), 1);
}

#[test]
fn inventory_gap_then_complete_then_absence_keeps_reserves_and_no_authority() {
    let mut f = inventory_lane();
    let original = f.core.ledger.to_state_json();
    let buy = inventory_row(9001);
    let sell = inventory_row(9002)
        .set("side", Json::str("SELL"))
        .set("origQty", Json::str("2"));
    let mut gap = inventory_scan(10, vec![buy.clone()]);
    gap.pages[0].next_cursor = Some("p2".into());
    let mut unstable = inventory_scan(11, vec![buy.clone()]);
    unstable.after = None;
    let complete = inventory_scan(12, vec![buy.clone(), sell]);
    let missing = inventory_scan(13, vec![]);
    let mut replay = f.core.clone();
    for (scan, bounded, n) in [
        (&gap, false, 1),
        (&unstable, false, 1),
        (&complete, true, 2),
        (&missing, false, 2),
    ] {
        assert!(f
            .core
            .observe_spot_inventory(scan, &f.logical, &f.mono)
            .unwrap());
        assert!(!f
            .core
            .observe_spot_inventory(scan, &f.logical, &f.mono)
            .unwrap());
        let cut = f.core.spot_inventory().unwrap();
        assert_eq!(cut.bool_field("bounded"), Ok(bounded), "{cut:?}");
        assert_eq!(cut.bool_field("history_proven"), Ok(false));
        assert_eq!(f.core.external_order_obligations().len(), n);
        let quote = resource(&f.core, "USDT");
        assert_eq!(quote.str_field("external_fee"), Ok("2.50000001"));
        assert_eq!(quote.str_field("external_required"), Ok("102.50000002"));
        if n == 2 {
            assert_eq!(
                resource(&f.core, "BTC").str_field("external_required"),
                Ok("2")
            );
        }
        if bounded {
            assert_eq!(quote.str_field("usable"), Ok("9897.49999998"));
            assert_eq!(resource(&f.core, "BTC").str_field("usable"), Ok("3"));
        } else {
            assert_eq!(quote.get("usable"), Some(&Json::Null));
        }
        assert_eq!(original, f.core.ledger.to_state_json());
        let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
        let mut altered = event.clone();
        altered.payload = altered
            .payload
            .set("projection_digest", Json::str(Digest::ZERO.hex()));
        altered.payload_digest = Digest::of_json(&altered.payload);
        altered.event_id = altered.compute_event_id();
        assert!(replay.replay_event(&altered).is_err());
        replay.replay_event(&event).unwrap();
        replay.replay_event(&event).unwrap();
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
        replay = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    }
    let snapshot = replay.semantic_snapshot();
    let observations = snapshot.get("account_observations").unwrap().clone();
    let state = observations.get("spot_inventory_v2").unwrap().clone();
    let altered = state
        .get("projection")
        .unwrap()
        .clone()
        .set("external_orders", Json::array(vec![]));
    let snapshot = snapshot.set(
        "account_observations",
        observations.set("spot_inventory_v2", state.set("projection", altered)),
    );
    let digest = Digest::of_json(&snapshot);
    assert!(
        EconomicCore::from_state_json(&snapshot.set("digest", Json::str(digest.hex()))).is_err()
    );
    let mut empty = inventory_lane();
    empty
        .core
        .observe_spot_inventory(&inventory_scan(10, vec![]), &empty.logical, &empty.mono)
        .unwrap();
    assert!(empty.core.begin_client_range_registration().is_err());
    assert_eq!(
        place(&mut empty, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
}

#[test]
fn inventory_unresolved_rows_are_durable_without_alias_merging_or_credit() {
    let mut f = inventory_lane();
    let alias = inventory_row(9001).set("orderId", Json::Null);
    let rows = vec![
        alias.clone(),
        alias,
        inventory_row(9002).set("price", Json::str("1.000000001")),
        inventory_row(9003).set("symbol", Json::str("OTHERUSDT")),
        inventory_row(9004).set("stopPrice", Json::str("10")),
        inventory_row(9005).set("type", Json::str("MARKET")),
    ];
    for scan in [inventory_scan(10, rows), inventory_scan(11, vec![])] {
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(f.core.external_order_obligations().len(), 6);
        assert_eq!(
            f.core
                .external_order_obligations()
                .filter(|o| o.str_field("reason") == Ok("INCOMPLETE_KEY"))
                .count(),
            2
        );
        assert!(f
            .core
            .external_order_obligations()
            .all(|o| o.str_field("execution_state") == Ok("UNKNOWN")));
        assert_eq!(resource(&f.core, "USDT").get("usable"), Some(&Json::Null));
        f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    }
}

#[test]
fn inventory_partial_order_is_bounded_for_remaining_debit_only_and_never_books_a_fill() {
    let mut f = inventory_lane();
    let original = f.core.ledger.to_state_json();
    let row = inventory_row(9001);
    let partial = row
        .clone()
        .set("executedQty", Json::str("0.2"))
        .set("status", Json::str("PARTIALLY_FILLED"))
        .set("updateTime", Json::int(11));
    for scan in [
        inventory_scan(10, vec![row.clone()]),
        inventory_scan(11, vec![partial]),
    ] {
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
    }
    let obligation = f.core.external_order_obligations().next().unwrap();
    assert_eq!(obligation.str_field("principal"), Ok("80.00000001"));
    assert_eq!(obligation.str_field("fee_hold"), Ok("2.00000001"));
    assert_eq!(obligation.str_field("remaining_qty"), Ok("0.8"));
    assert_eq!(resource(&f.core, "USDT").get("usable"), Some(&Json::Null));
    assert_eq!(f.core.ledger.to_state_json(), original);
    assert_eq!(f.core.metrics().fills, 0);
    assert!(f
        .core
        .observe_spot_inventory(&inventory_scan(12, vec![row]), &f.logical, &f.mono)
        .is_err());
}

fn matched_inventory_witness(scan: &SpotInventoryScan) -> Json {
    Json::parse(
        r#"{"schema":"myrmeon-account-witness/1","risk_domain":"risk-sim",
        "account":"acct-sim","venue":"binance","product":"SPOT","cutoff_ns":10000000,
        "coverage":{"from_ns":0,"through_ns":10000000,"complete":true},
        "settlements":[],"positions":[]}"#,
    )
    .unwrap()
    .set("balances", scan.wallet.get("balances").unwrap().clone())
}

fn unranged_prefix() -> Fixture {
    let mut f = lane();
    let witness = matched_inventory_witness(&inventory_scan(10, vec![]));
    assert!(f
        .core
        .reconcile_account_witness(&witness, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert_eq!(f.core.drain_events().len(), 1);
    f.core.set_stream_epoch(2);
    f
}

fn unranged_bid() -> SpotInventoryScan {
    let mut scan = inventory_scan(11, vec![inventory_row(9001).set("price", Json::str("100"))]);
    let wallet = Json::parse(
        r#"[{"asset":"BTC","free":"5","locked":"0"},
            {"asset":"USDT","free":"9900","locked":"100"}]"#,
    )
    .unwrap();
    scan.wallet = scan
        .wallet
        .set("makerCommission", Json::int(10))
        .set("balances", wallet);
    scan.after = Some(scan.wallet.clone());
    scan
}

#[test]
fn inventory_rc4_missing_origin_keeps_independent_account_usable() {
    use crate::multidomain::{AuthenticatedSession, MultiDomain, StrategyDomainAuthorization};

    let mut f = lane();
    let cut = unranged_bid();
    f.core.set_stream_epoch(2);
    f.core.observe_empty_prefix_spot_inventory(1, &cut, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    let proposal = make_proposal(&f, 7, Side::Buy, "100", "1");
    let price = Some(Price::parse("100").unwrap());
    let quote = AssetId::new("USDT").unwrap();
    let base = AssetId::new("BTC").unwrap();
    let mut config = f.core.config().clone();
    config.descriptor = descriptor_for("dom-other", "risk-other", Mode::LiveControlled,
        "binance", "acct-other", "BTCUSDT", Product::Spot, &["BTC", "USDT"]).unwrap();
    // This independent account legitimately reuses the external client ID.
    config.client_namespace = "acct.run".into();
    config.next_client_ordinal = 2;
    let mut second = EconomicCore::new(config, f.timeline.clone()).unwrap();
    second.install_balance(&quote, Cash::parse("500").unwrap()).unwrap();
    second.allocate(&f.strategy, &quote, Cash::parse("500").unwrap()).unwrap();

    let mut service = MultiDomain::new("spot-custody", f.timeline.clone()).unwrap();
    let lost = service.install_core_lane(f.core.clone()).unwrap();
    let other = service.install_core_lane(second).unwrap();
    for id in [&lost, &other] {
        service.install_strategy_authorization(id, StrategyDomainAuthorization::full(f.strategy.clone())).unwrap();
    }
    let session = |name: &str| {
        AuthenticatedSession::new(f.strategy.clone(), name, AccountId::new(name).unwrap(), 1).unwrap()
    };
    let blocked = service.admit_authenticated(&session("acct-sim"), &proposal, &f.logical, &f.mono, price).unwrap();
    assert_eq!(blocked.risk_domain, lost);
    assert_eq!(blocked.admission.receipt.disposition.code(), Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED"));
    assert!(!blocked.admission.should_submit);
    service.stop(&lost, "controlled hold", &f.logical, &f.mono).unwrap();
    service.drain_events();
    let frozen = service.core(&lost).unwrap().semantic_digest();
    let mut service = MultiDomain::from_state_json(&service.to_state_json()).unwrap();

    let approved = service.admit_authenticated(&session("acct-other"), &proposal, &f.logical, &f.mono, price).unwrap();
    assert_eq!(approved.risk_domain, other);
    assert!(approved.admission.should_submit);
    let [order] = approved.admission.receipt.order_refs.as_slice() else { panic!("one independent buy") };
    let alias = &cut.pages[0].orders[0];
    assert_eq!(alias.str_field("clientOrderId").unwrap(), order.client_order_id.as_str());
    let start = transport_start(&f, order, 1);
    assert_eq!(service.route_transport_fact(&start, &f.logical, &f.mono).unwrap(), other);
    let mut fill = fill_report(&f, order, VenueReportKind::Filled, "1", "100", "0.1", "501");
    fill.venue = order.venue.clone();
    fill.venue_order_id = alias.int_field("orderId").unwrap().to_string();
    // Both aliases match. There is still no original buy in the lost account.
    assert!(service.route_report(&fill, &f.logical, &f.mono).is_err());
    fill.account = AccountId::new("acct-other").unwrap();
    assert_eq!(service.route_report(&fill, &f.logical, &f.mono).unwrap(), other);
    let ledger = service.core(&other).unwrap().ledger();
    assert_eq!(ledger.total(&quote).unwrap().to_canonical(), "399.9");
    assert_eq!(ledger.total(&base).unwrap().to_canonical(), "1");
    assert!(service.is_stopped(&lost).unwrap());
    let held = service.core(&lost).unwrap();
    assert_eq!(held.semantic_digest(), frozen);
    assert_eq!(held.external_order_obligations().len(), 1);
    assert_eq!(cut_resource(held.last_spot_inventory().unwrap(), "USDT").str_field("effective_hold"), Ok("100.1"));
}

#[test]
fn inventory_rc4_unranged_empty_prefix_replays_first_event_and_carries_across_epochs() {
    let mut f = lane();
    let mut replay = f.core.clone();
    let ledger = f.core.ledger.to_state_json();
    let scan = unranged_bid();
    f.core.set_stream_epoch(4);
    let opening = f.core.semantic_digest();
    assert!(f
        .core
        .observe_empty_prefix_spot_inventory(3, &scan, &f.logical, &f.mono)
        .unwrap());
    // Sequence one can only be issued once. Exact reads use the regular API.
    assert!(f
        .core
        .observe_empty_prefix_spot_inventory(3, &scan, &f.logical, &f.mono)
        .is_err());
    assert!(!f
        .core
        .observe_unranged_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let [issued]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let first = DomainEvent::from_json(&issued.to_json()).unwrap();
    assert_eq!(first, issued);
    assert_eq!(first.sequence, 1);
    assert_eq!(first.stream_epoch, 4);
    assert_eq!(first.financial_revision, 1);
    assert_eq!(
        first.payload.str_field("schema"),
        Ok("myrmeon-spot-unranged-inventory/3")
    );
    assert_eq!(first.payload.int_field("previous_writer_epoch"), Ok(3));
    assert_eq!(first.payload.int_field("empty_prefix_sequence"), Ok(0));
    assert_eq!(
        first.payload.get("opening_basis_digest"),
        Some(&Json::str(opening.hex()))
    );
    for name in [
        "empty_prefix_digest",
        "previous_local_event",
        "previous_inventory_event",
    ] {
        assert_eq!(
            first.payload.get(name),
            Some(&Json::str(Digest::ZERO.hex())),
            "{name}"
        );
    }
    replay.replay_event(&first).unwrap();
    replay.replay_event(&first).unwrap();
    let mut full = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    let mut compact =
        EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap()).unwrap();
    for core in [&f.core, &replay, &full, &compact] {
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert_eq!(core.ledger.to_state_json(), ledger);
        assert!(core.spot_inventory().is_none());
        assert!(core.capital_domain_uncertain());
        assert_eq!(core.external_order_obligations().len(), 1);
        assert!(core.order_by_client_id("acct.run-2").is_none());
        let quote = cut_resource(core.last_spot_inventory().unwrap(), "USDT");
        assert_eq!(quote.str_field("local_reserved"), Ok("0"));
        assert_eq!(quote.str_field("lock_overlap"), Ok("100"));
        assert_eq!(quote.str_field("additional_hold"), Ok("0.1"));
        assert_eq!(quote.str_field("effective_hold"), Ok("100.1"));
        assert_eq!(quote.get("usable"), Some(&Json::Null));
    }
    f.core.set_stream_epoch(5);
    assert!(f
        .core
        .observe_unranged_spot_inventory(&inventory_scan(12, vec![]), &f.logical, &f.mono)
        .unwrap());
    let [later]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(later.sequence, 2);
    assert_eq!(later.stream_epoch, 5);
    for name in [
        "schema",
        "previous_writer_epoch",
        "opening_basis_digest",
        "empty_prefix_sequence",
        "empty_prefix_digest",
    ] {
        assert_eq!(later.payload.get(name), first.payload.get(name), "{name}");
    }
    for name in ["previous_local_event", "previous_inventory_event"] {
        assert_eq!(
            later.payload.get(name),
            Some(&Json::str(first.event_id.hex())),
            "{name}"
        );
    }
    for core in [&mut replay, &mut full, &mut compact] {
        core.replay_event(&later).unwrap();
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
    }
    let mut restored =
        EconomicCore::from_recovery_image(compact.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    assert_eq!(restored.ledger.to_state_json(), ledger);
    assert!(restored.spot_inventory().is_none());
    assert_eq!(restored.external_order_obligations().len(), 1);
    let cut = restored.last_spot_inventory().unwrap();
    assert_eq!(
        cut.get("restrictions"),
        Some(&Json::array(vec![
            Json::str("MISSING_EXTERNAL_ORDER"),
            Json::str("UNRANGED_QUARANTINE")
        ]))
    );
    let quote = cut_resource(cut, "USDT");
    assert_eq!(quote.str_field("lock_overlap"), Ok("0"));
    // The missing-row wallet quotes 250 bps, up from the original 10.
    assert_eq!(quote.str_field("additional_hold"), Ok("102.5"));
    assert_eq!(quote.get("usable"), Some(&Json::Null));
    assert!(restored.begin_client_range_registration().is_err());
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
}

#[test]
fn inventory_rc4_unranged_empty_prefix_refuses_fresh_partial_and_conflicting_inputs() {
    let mut f = lane();
    let first = unranged_bid();
    let refuse = |f: &mut Fixture, epoch, scan: &SpotInventoryScan| {
        let before = f.core.semantic_digest();
        let buffered = f.core.pending_event_count();
        assert!(f
            .core
            .observe_empty_prefix_spot_inventory(epoch, scan, &f.logical, &f.mono)
            .is_err());
        assert_eq!(f.core.pending_event_count(), buffered);
        assert_eq!(f.core.semantic_digest(), before);
    };
    refuse(&mut f, 0, &first);
    f.core.set_stream_epoch(3);
    for epoch in [0, 1, 3, u64::MAX] {
        refuse(&mut f, epoch, &first);
    }
    assert!(f
        .core
        .observe_unranged_spot_inventory(&first, &f.logical, &f.mono)
        .is_err());
    refuse(&mut f, 2, &inventory_scan(11, vec![]));
    let mut wrong_uid = first.clone();
    wrong_uid.native_uid += 1;
    refuse(&mut f, 2, &wrong_uid);
    let mut incomplete = first.clone();
    incomplete.after = None;
    refuse(&mut f, 2, &incomplete);
    let mut gap = first.clone();
    gap.pages[0].next_cursor = Some("missing".into());
    refuse(&mut f, 2, &gap);
    let mut mismatch = first.clone();
    mismatch.wallet = mismatch.wallet.set("balances", Json::parse(
        r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9899","locked":"100"}]"#
    ).unwrap());
    mismatch.after = Some(mismatch.wallet.clone());
    refuse(&mut f, 2, &mismatch);
    for row in [
        inventory_row(9002).set("orderId", Json::Null),
        inventory_row(9002).set("price", Json::Null),
        inventory_row(9002).set("orderListId", Json::int(1)),
        inventory_row(9002).set("price", Json::str("10000")),
        inventory_row(9002)
            .set("executedQty", Json::str("0.5"))
            .set("status", Json::str("PARTIALLY_FILLED")),
    ] {
        // One well-formed bid cannot hide a second unsupported row.
        refuse(
            &mut f,
            2,
            &inventory_scan(11, vec![inventory_row(9001), row]),
        );
    }
    f.core.begin_client_range_registration().unwrap();
    refuse(&mut f, 2, &first);
    let mut nonempty = unranged_prefix();
    refuse(&mut nonempty, 1, &first);
}

#[test]
fn inventory_rc4_unranged_empty_prefix_binds_opening_and_rejects_resealed_imports() {
    let mut f = lane();
    let mut replay = f.core.clone();
    f.core.set_stream_epoch(2);
    let scan = unranged_bid();
    f.core
        .observe_empty_prefix_spot_inventory(1, &scan, &f.logical, &f.mono)
        .unwrap();
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let mut other = replay.clone();
    // Same account totals, different provenance of the quote allocation.
    let quote = other.config.quote.clone();
    other
        .allocate(
            &StrategyId::new("other-book").unwrap(),
            &quote,
            Cash::parse("1").unwrap(),
        )
        .unwrap();
    assert_eq!(other.ledger.total(&quote), replay.ledger.total(&quote));
    let opening = other.semantic_digest();
    assert!(other.replay_event(&event).is_err());
    assert_eq!(other.semantic_digest(), opening);
    let reseal = |source: &DomainEvent, field: &str, value: Json| {
        let mut changed = source.clone();
        changed.payload = changed.payload.set(field, value);
        changed.payload_digest = Digest::of_json(&changed.payload);
        changed.event_id = changed.compute_event_id();
        changed
    };
    let before = replay.semantic_digest();
    for (field, value) in [
        ("schema", Json::str("myrmeon-spot-unranged-inventory/1")),
        ("schema", Json::str("myrmeon-spot-unranged-inventory/2")),
        ("previous_writer_epoch", Json::int(2)),
        ("empty_prefix_sequence", Json::int(1)),
        ("empty_prefix_digest", Json::str(opening.hex())),
        ("previous_inventory_event", Json::str(opening.hex())),
        ("previous_local_event", Json::str(opening.hex())),
        ("opening_basis_digest", Json::str(opening.hex())),
    ] {
        let changed = reseal(&event, field, value);
        assert!(replay.replay_event(&changed).is_err(), "{field}");
        assert_eq!(replay.semantic_digest(), before);
    }
    // A self-consistent image seal still cannot replace the opening proof.
    let changed = reseal(&event, "opening_basis_digest", Json::str(opening.hex()));
    let body = f.core.semantic_snapshot();
    let observations = body.get("account_observations").unwrap().clone();
    let cut = observations
        .get("spot_inventory_v2")
        .unwrap()
        .clone()
        .set("event", changed.to_json());
    let image = body
        .set("last_event_id", Json::str(changed.event_id.hex()))
        .set(
            "account_observations",
            observations.set("spot_inventory_v2", cut),
        );
    let seal = Digest::of_json(&image);
    assert!(EconomicCore::from_state_json(&image.set("digest", Json::str(seal.hex()))).is_err());
    replay.replay_event(&event).unwrap();
    f.core
        .observe_unranged_spot_inventory(&inventory_scan(12, vec![]), &f.logical, &f.mono)
        .unwrap();
    let [later]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    for (field, value) in [
        ("schema", Json::str("myrmeon-spot-unranged-inventory/1")),
        ("opening_basis_digest", Json::str(opening.hex())),
        ("previous_local_event", Json::str(Digest::ZERO.hex())),
        ("previous_inventory_event", Json::str(Digest::ZERO.hex())),
    ] {
        assert!(
            replay.replay_event(&reseal(&later, field, value)).is_err(),
            "{field}"
        );
    }
    replay.replay_event(&later).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn inventory_rc4_unranged_quarantine_survives_absence_replay_and_recovery() {
    let mut f = unranged_prefix();
    let mut replay = f.core.clone();
    let ledger = f.core.ledger.to_state_json();
    let prior = f.core.last_event_id().unwrap();
    let first = unranged_bid();
    assert!(f
        .core
        .observe_unranged_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap());
    let digest = f.core.semantic_digest();
    assert!(!f
        .core
        .observe_unranged_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(f.core.semantic_digest(), digest);
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(
        event.payload.str_field("schema"),
        Ok("myrmeon-spot-unranged-inventory/1")
    );
    assert_eq!(event.payload.str_field("mode"), Ok("LIVE_CONTROLLED"));
    assert_eq!(event.payload.int_field("writer_epoch"), Ok(2));
    assert_eq!(event.payload.get("range_event_id"), Some(&Json::Null));
    assert_eq!(
        event.payload.get("previous_local_event"),
        Some(&Json::str(prior.hex()))
    );
    assert_eq!(
        event.payload.get("previous_inventory_event"),
        Some(&Json::str(Digest::ZERO.hex()))
    );
    assert!(f.core.spot_inventory().is_none());
    let cut = f.core.last_spot_inventory().unwrap();
    assert_eq!(
        cut.get("restrictions"),
        Some(&Json::array(vec![Json::str("UNRANGED_QUARANTINE")]))
    );
    let quote = cut_resource(cut, "USDT");
    assert_eq!(quote.str_field("local_reserved"), Ok("0"));
    assert_eq!(quote.str_field("lock_overlap"), Ok("100"));
    assert_eq!(quote.str_field("additional_hold"), Ok("0.1"));
    assert_eq!(quote.str_field("effective_hold"), Ok("100.1"));
    assert_eq!(quote.get("usable"), Some(&Json::Null));
    assert_eq!(cut_resource(cut, "BTC").get("usable"), Some(&Json::Null));
    replay.replay_event(&event).unwrap();
    replay.replay_event(&event).unwrap();
    assert_eq!(replay.semantic_digest(), digest);
    let mut restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();

    // An intervening refusal is a journal event but not an inventory observation.
    assert!(f.core.begin_client_range_registration().is_err());
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
    let [refusal]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let absent = inventory_scan(12, vec![]);
    f.core.set_stream_epoch(3);
    assert!(f
        .core
        .observe_unranged_spot_inventory(&absent, &f.logical, &f.mono)
        .unwrap());
    let [later]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(
        later.payload.get("previous_local_event"),
        Some(&Json::str(refusal.event_id.hex()))
    );
    assert_eq!(
        later.payload.get("previous_inventory_event"),
        Some(&Json::str(event.event_id.hex()))
    );
    for core in [&mut replay, &mut restored] {
        core.replay_event(&refusal).unwrap();
        core.replay_event(&later).unwrap();
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
    }
    let mut compact =
        EconomicCore::from_recovery_image(restored.compact_recovery_image().unwrap()).unwrap();
    for core in [&mut f.core, &mut compact] {
        assert!(core.spot_inventory().is_none());
        let cut = core.last_spot_inventory().unwrap();
        assert_eq!(
            cut.get("restrictions"),
            Some(&Json::array(vec![
                Json::str("MISSING_EXTERNAL_ORDER"),
                Json::str("UNRANGED_QUARANTINE")
            ]))
        );
        let quote = cut_resource(cut, "USDT");
        assert_eq!(quote.str_field("lock_overlap"), Ok("0"));
        assert_eq!(quote.str_field("external_fee"), Ok("2.5"));
        assert_eq!(quote.str_field("additional_hold"), Ok("102.5"));
        assert_eq!(quote.get("usable"), Some(&Json::Null));
        assert_eq!(core.external_order_obligations().len(), 1);
        let obligation = core.external_order_obligations().next().unwrap();
        assert_eq!(obligation.str_field("attribution"), Ok("EXTERNAL"));
        assert_eq!(obligation.str_field("required_hold"), Ok("100.1"));
        assert_eq!(
            obligation.get("native_key").unwrap().str_field("native_id"),
            Ok("9001")
        );
        assert!(core.order_by_client_id("acct.run-2").is_none());
        assert_eq!(core.ledger.to_state_json(), ledger);
        assert!(core.capital_domain_uncertain());
        assert!(core.has_unresolved_settlement());
        assert!(core.client_range_head().is_none());
        assert!(core.begin_client_range_registration().is_err());
        let before = core.semantic_digest();
        assert!(!core
            .observe_unranged_spot_inventory(&absent, &f.logical, &f.mono)
            .unwrap());
        assert!(core
            .observe_unranged_spot_inventory(&first, &f.logical, &f.mono)
            .is_err());
        assert!(core
            .observe_spot_inventory(&inventory_scan(13, vec![]), &f.logical, &f.mono)
            .is_err());
        assert!(core.drain_events().is_empty());
        assert_eq!(core.semantic_digest(), before);
    }
}

#[test]
fn inventory_rc4_unranged_requires_an_external_order_and_a_clean_legacy_prefix() {
    let scan = unranged_bid();
    let refuse = |f: &mut Fixture, observation: &SpotInventoryScan| {
        let digest = f.core.semantic_digest();
        let buffered = f.core.pending_event_count();
        assert!(f
            .core
            .observe_unranged_spot_inventory(observation, &f.logical, &f.mono)
            .is_err());
        assert_eq!(f.core.semantic_digest(), digest);
        assert_eq!(f.core.pending_event_count(), buffered);
    };
    let mut fresh = lane();
    fresh.core.set_stream_epoch(2);
    refuse(&mut fresh, &scan);
    let mut old = lane();
    let witness = matched_inventory_witness(&inventory_scan(10, vec![]));
    old.core
        .reconcile_account_witness(&witness, &old.logical, &old.mono)
        .unwrap();
    let mut buffered = old.core.clone();
    buffered.set_stream_epoch(2);
    assert!(buffered
        .observe_unranged_spot_inventory(&scan, &old.logical, &old.mono)
        .is_err());
    old.core.drain_events();
    refuse(&mut old, &scan);
    let mut f = unranged_prefix();
    refuse(&mut f, &inventory_scan(11, vec![]));
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .is_err());
    let mut wrong = scan.clone();
    wrong.account = AccountId::new("wrong-account").unwrap();
    refuse(&mut f, &wrong);
    f.core.config.descriptor.mode = Mode::Paper;
    refuse(&mut f, &scan);
    f.core.config.descriptor.mode = Mode::LiveControlled;
    f.core.begin_client_range_registration().unwrap();
    refuse(&mut f, &scan);

    let mut ranged = inventory_lane();
    refuse(&mut ranged, &scan);
    ranged
        .core
        .observe_spot_inventory(&scan, &ranged.logical, &ranged.mono)
        .unwrap();
    ranged.core.drain_events();
    refuse(&mut ranged, &inventory_scan(12, vec![]));
    let mut local = lane();
    ticket(&mut local, "unranged-local");
    local.core.drain_events();
    local.core.set_stream_epoch(2);
    refuse(&mut local, &scan);
}

#[test]
fn inventory_rc4_unranged_rejects_resealed_origin_and_redelivery_changes() {
    let mut f = unranged_prefix();
    let mut replay = f.core.clone();
    let first = unranged_bid();
    f.core
        .observe_unranged_spot_inventory(&first, &f.logical, &f.mono)
        .unwrap();
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let before = replay.semantic_digest();
    for (field, value) in [
        ("schema", Json::str("myrmeon-spot-inventory/4")),
        ("schema", Json::str("myrmeon-spot-unranged-inventory/2")),
        ("mode", Json::str("PAPER")),
        ("writer_epoch", Json::int(3)),
        ("range_event_id", Json::str(Digest::ZERO.hex())),
        (
            "previous_local_event",
            Json::str(Digest::of(b"other prefix").hex()),
        ),
        (
            "previous_inventory_event",
            Json::str(Digest::of(b"other inventory").hex()),
        ),
        ("projection_digest", Json::str(Digest::ZERO.hex())),
    ] {
        let mut forged = event.clone();
        forged.payload = forged.payload.set(field, value);
        forged.payload_digest = Digest::of_json(&forged.payload);
        forged.event_id = forged.compute_event_id();
        assert!(replay.replay_event(&forged).is_err(), "{field}");
        assert_eq!(replay.semantic_digest(), before);
    }
    let mut forged = event.clone();
    forged.mono_time.ticks_ns += 1;
    assert!(replay.replay_event(&forged).is_err());
    replay.replay_event(&event).unwrap();
    assert!(replay.replay_event(&forged).is_err());
    f.core
        .observe_unranged_spot_inventory(&inventory_scan(12, vec![]), &f.logical, &f.mono)
        .unwrap();
    let [later]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let mut broken = later.clone();
    broken.payload = broken
        .payload
        .set("previous_inventory_event", Json::str(Digest::ZERO.hex()));
    broken.payload_digest = Digest::of_json(&broken.payload);
    broken.event_id = broken.compute_event_id();
    assert!(replay.replay_event(&broken).is_err());
    replay.replay_event(&later).unwrap();
    replay.replay_event(&event).unwrap();
    assert!(replay.replay_event(&forged).is_err());
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn inventory_rc4_matched_wallet_and_empty_open_pages_do_not_prove_execution_history() {
    let mut f = inventory_lane();
    let scan = inventory_scan(10, vec![]);
    let witness = matched_inventory_witness(&scan);
    assert!(f
        .core
        .reconcile_account_witness(&witness, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert!(!f.core.capital_domain_uncertain());
    f.core.drain_events();
    let mut replay = f.core.clone();
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let cut = f.core.spot_inventory().unwrap();
    assert_eq!(cut.bool_field("open_orders_complete"), Ok(true));
    assert_eq!(cut.bool_field("bounded"), Ok(true));
    assert_eq!(cut.get("restrictions"), Some(&Json::array(vec![])));
    assert_eq!(f.core.external_order_obligations().len(), 0);
    assert_eq!(cut.bool_field("history_proven"), Ok(false));
    assert!(f.core.capital_domain_uncertain());

    // Even a resealed event must derive its history claim from the evidence.
    let promoted = cut.clone().set("history_proven", Json::Bool(true));
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let mut altered = event.clone();
    altered.payload = altered.payload.set(
        "projection_digest",
        Json::str(Digest::of_json(&promoted).hex()),
    );
    altered.payload_digest = Digest::of_json(&altered.payload);
    altered.event_id = altered.compute_event_id();
    assert!(replay.replay_event(&altered).is_err());
    assert!(!replay.capital_domain_uncertain());
    replay.replay_event(&event).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    f.core = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert!(f.core.capital_domain_uncertain());
    // A later account observation advances revision even if every balance
    // is unchanged. It cannot renew the earlier open-order observation.
    let coverage = witness
        .get("coverage")
        .unwrap()
        .clone()
        .set("through_ns", Json::int(11_000_000));
    let later = witness
        .set("cutoff_ns", Json::int(11_000_000))
        .set("coverage", coverage);
    let ledger = f.core.ledger.to_state_json();
    assert!(f
        .core
        .reconcile_account_witness(&later, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    assert_eq!(f.core.ledger.to_state_json(), ledger);
    assert_eq!(f.core.financial_revision(), event.financial_revision + 1);
    assert!(f.core.spot_inventory().is_none());
    assert!(f.core.capital_domain_uncertain());
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
}

#[test]
fn inventory_rc4_mixed_bids_count_locks_once_and_invalidate_stale_fee_bounds() {
    let (mut f, _, local) = local_binding(true);
    let ledger = f.core.ledger.to_state_json();
    let quote = f.core.config.quote.clone();
    let mut replay = f.core.clone();
    let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let mut external = inventory_row(9002).set("price", Json::str("9800.00000001"));
    // Reusing the local alias must neither transfer ownership nor merge native IDs.
    external = external.set(
        "clientOrderId",
        local.pages[0].orders[0]
            .get("clientOrderId")
            .unwrap()
            .clone(),
    );

    // Independent oracle in 1e-8 USDT. Round the fee up on each order.
    const UNIT: i128 = 100_000_000;
    const TOTAL: i128 = 10_000 * UNIT;
    const LOCAL: i128 = 100 * UNIT;
    const OUTSIDE: i128 = 9_800 * UNIT + 1;
    const PRINCIPAL: i128 = LOCAL + OUTSIDE;
    let money = |units| Json::str(Cash::from_raw(units).to_canonical());
    let scan_at = |at, locked, rate| {
        let orders = vec![local.pages[0].orders[0].clone(), external.clone()];
        let mut scan = inventory_scan(at, orders);
        let balances = Json::array(vec![
            Json::object()
                .set("asset", Json::str("USDT"))
                .set("free", money(TOTAL - locked))
                .set("locked", money(locked)),
            Json::object()
                .set("asset", Json::str("BTC"))
                .set("free", Json::str("5"))
                .set("locked", Json::str("0")),
        ]);
        scan.wallet = scan
            .wallet
            .set("balances", balances)
            .set("makerCommission", Json::int(rate));
        scan.after = Some(scan.wallet.clone());
        scan
    };
    for (at, locked, rate) in [
        (10, 0, 10),
        (11, LOCAL, 10),
        (12, PRINCIPAL, 10),
        (13, PRINCIPAL, 100),
        (14, PRINCIPAL, 102),
    ] {
        let scan = scan_at(at, locked, rate);
        let prior = f.core.financial_revision();
        let version = f.core.asset_version(&quote);
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(f.core.financial_revision(), prior + 1);
        assert!(f.core.asset_version(&quote) > version);
        assert_eq!(f.core.external_order_obligations().len(), 1);
        let fact = f.core.external_order_obligations().next().unwrap();
        assert_eq!(fact.str_field("attribution"), Ok("EXTERNAL"));
        assert_eq!(
            fact.get("native_key").unwrap().str_field("native_id"),
            Ok("9002")
        );
        let fee = |units: i128| (units * i128::from(rate) + 9_999) / 10_000;
        let hold = PRINCIPAL + fee(LOCAL) + fee(OUTSIDE);
        let usdt = resource(&f.core, "USDT");
        for (field, expected) in [
            ("local_reserved", LOCAL + LOCAL / 1_000),
            ("local_required", LOCAL + fee(LOCAL)),
            ("external_principal", OUTSIDE),
            ("external_fee", fee(OUTSIDE)),
            ("lock_overlap", locked),
            ("additional_hold", hold - locked),
            ("effective_hold", hold),
        ] {
            assert_eq!(usdt.get(field), Some(&money(expected)), "{field} at {at}");
        }
        let cut = f.core.spot_inventory().unwrap();
        assert_eq!(cut.bool_field("bounded"), Ok(hold <= TOTAL));
        assert_eq!(cut.bool_field("history_proven"), Ok(false));
        if hold <= TOTAL {
            assert_eq!(usdt.get("usable"), Some(&money(TOTAL - hold)));
            assert_eq!(resource(&f.core, "BTC").str_field("usable"), Ok("5"));
        } else {
            assert_eq!(
                cut.get("restrictions"),
                Some(&Json::array(vec![Json::str("ASSET_DEFICIT")]))
            );
            assert_eq!(usdt.get("usable"), Some(&Json::Null));
            assert_eq!(resource(&f.core, "BTC").get("usable"), Some(&Json::Null));
        }
        assert!(f.core.capital_domain_uncertain());
        assert_eq!(f.core.ledger.to_state_json(), ledger);
        let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
        for checked in [&mut replay, &mut restored] {
            checked.replay_event(&event).unwrap();
            assert_eq!(checked.semantic_digest(), f.core.semantic_digest());
            assert_eq!(checked.asset_version(&quote), event.sequence);
        }
        restored = EconomicCore::from_state_json(&restored.to_state_json()).unwrap();
        assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    }

    // Neither a repeat nor a late cheaper cut can undo the fee deficit.
    let before = f.core.semantic_digest();
    let version = f.core.asset_version(&quote);
    assert!(!f
        .core
        .observe_spot_inventory(&scan_at(14, PRINCIPAL, 102), &f.logical, &f.mono)
        .unwrap());
    for stale in [scan_at(12, PRINCIPAL, 10), scan_at(14, PRINCIPAL, 10)] {
        assert!(f
            .core
            .observe_spot_inventory(&stale, &f.logical, &f.mono)
            .is_err());
    }
    assert_eq!(f.core.semantic_digest(), before);
    assert_eq!(f.core.asset_version(&quote), version);
    assert!(f.core.drain_events().is_empty());
}

fn two_book_bids() -> (Fixture, ApprovedOrderRef, ApprovedOrderRef) {
    let mut f = lane();
    let desk = ticket(&mut f, "partial-desk");
    f.core
        .install_transport_fact(&transport_start(&f, &desk, 1), &f.logical, &f.mono)
        .unwrap();
    let (strategy, _) = super::cancel_binding_controls::place(&mut f, false, 2);
    assert_ne!(desk.strategy_instance, strategy.strategy_instance);
    (f, desk, strategy)
}

fn inventory_bid(id: i64, order: &ApprovedOrderRef) -> Json {
    inventory_row(id)
        .set("price", Json::str("100"))
        .set("clientOrderId", Json::str(order.client_order_id.as_str()))
}

#[test]
fn inventory_rc4_unranged_mixed_alias_and_absence_never_transfer_or_clear_the_external_hold() {
    let mut f = lane();
    let (order, mut report) = super::cancel_binding_controls::place(&mut f, false, 1);
    f.core.drain_events();
    f.core.set_stream_epoch(2);
    let mut replay = f.core.clone();
    let ledger = f.core.ledger.to_state_json();
    // The local bid changed its display alias. A distinct native order
    // reuses the old alias. Ownership remains with the indexed order.
    let own = inventory_bid(9101, &order)
        .set(
            "origClientOrderId",
            Json::str(order.client_order_id.as_str()),
        )
        .set("clientOrderId", Json::str("new-alias"));
    let outside = inventory_bid(9001, &order);
    let mut scan = inventory_scan(11, vec![own.clone(), outside]);
    scan.wallet = scan.wallet.set("makerCommission", Json::int(10));
    scan.after = Some(scan.wallet.clone());
    let mut local_only = unranged_bid();
    local_only.pages[0].orders[0] = own.clone();
    assert!(f
        .core
        .observe_unranged_spot_inventory(&local_only, &f.logical, &f.mono)
        .is_err());
    assert!(f
        .core
        .observe_unranged_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let [first]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    let mut downgraded = first.clone();
    downgraded.payload = downgraded
        .payload
        .set("schema", Json::str("myrmeon-spot-unranged-inventory/1"));
    downgraded.payload_digest = Digest::of_json(&downgraded.payload);
    downgraded.event_id = downgraded.compute_event_id();
    assert!(replay.replay_event(&downgraded).is_err());
    replay.replay_event(&first).unwrap();
    let mut restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();

    // The venue no longer lists 9001. Its 100.1 debit remains in addition
    // to the local reserve. Only 100 of principal is covered by a venue lock.
    local_only.wallet = local_only.wallet.set("updateTime", Json::int(12));
    local_only.after = Some(local_only.wallet.clone());
    local_only.pages[0].observed_ms = 12;
    assert!(f
        .core
        .observe_unranged_spot_inventory(&local_only, &f.logical, &f.mono)
        .unwrap());
    let [second]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    for core in [&mut replay, &mut restored] {
        core.replay_event(&second).unwrap();
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert_eq!(core.ledger.to_state_json(), ledger);
        assert_eq!(core.external_order_obligations().len(), 1);
        let external = core.external_order_obligations().next().unwrap();
        assert_eq!(
            external.get("native_key").unwrap().str_field("native_id"),
            Ok("9001")
        );
        assert_eq!(external.str_field("attribution"), Ok("EXTERNAL"));
        let cut = core.last_spot_inventory().unwrap();
        assert_eq!(
            cut.get("matched_local_orders")
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            1
        );
        let quote = cut_resource(cut, "USDT");
        assert_eq!(quote.str_field("local_reserved"), Ok("100.1"));
        assert_eq!(quote.str_field("external_required"), Ok("100.1"));
        assert_eq!(quote.str_field("lock_overlap"), Ok("100"));
        assert_eq!(quote.str_field("additional_hold"), Ok("100.2"));
        assert_eq!(quote.str_field("effective_hold"), Ok("200.2"));
        assert_eq!(quote.get("usable"), Some(&Json::Null));
        assert!(core.spot_inventory().is_none());
    }

    // Only the terminal report can release the local reserve. A subsequent
    // empty cut remains in the same /2 chain and retains the external debit.
    report.kind = VenueReportKind::Canceled;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let terminal = f.core.drain_events();
    let settled = f.core.ledger.to_state_json();
    assert!(f
        .core
        .observe_unranged_spot_inventory(&inventory_scan(13, vec![]), &f.logical, &f.mono)
        .unwrap());
    let [third]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(
        third.payload.str_field("schema"),
        Ok("myrmeon-spot-unranged-inventory/2")
    );
    assert_eq!(
        third.payload.get("previous_inventory_event"),
        Some(&Json::str(second.event_id.hex()))
    );
    restored.replay_events(&terminal).unwrap();
    downgraded = third.clone();
    downgraded.payload = downgraded
        .payload
        .set("schema", Json::str("myrmeon-spot-unranged-inventory/1"));
    downgraded.payload_digest = Digest::of_json(&downgraded.payload);
    downgraded.event_id = downgraded.compute_event_id();
    assert!(restored.replay_event(&downgraded).is_err());
    restored.replay_event(&third).unwrap();
    let mut compact =
        EconomicCore::from_recovery_image(restored.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(compact.semantic_digest(), f.core.semantic_digest());
    assert_eq!(compact.ledger.to_state_json(), settled);
    let quote = cut_resource(compact.last_spot_inventory().unwrap(), "USDT");
    assert_eq!(quote.str_field("local_reserved"), Ok("0"));
    assert_eq!(quote.str_field("external_required"), Ok("102.5"));
    assert_eq!(
        compact
            .external_order_obligations()
            .next()
            .unwrap()
            .str_field("required_hold"),
        Ok("100.1")
    );
    assert_eq!(quote.get("usable"), Some(&Json::Null));
    assert!(compact.capital_domain_uncertain());
    assert!(compact.begin_client_range_registration().is_err());
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
}

#[test]
fn inventory_rc4_unranged_mixed_refuses_an_uncertain_local_even_with_its_native_key() {
    let mut f = lane();
    let (order, mut report) = super::cancel_binding_controls::place(&mut f, false, 1);
    report.kind = VenueReportKind::Unknown;
    report.venue_order_id.clear();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    f.core.set_stream_epoch(2);
    let scan = inventory_scan(11, vec![inventory_bid(9101, &order), inventory_row(9001)]);
    let before = f.core.semantic_digest();
    assert!(f
        .core
        .observe_unranged_spot_inventory(&scan, &f.logical, &f.mono)
        .is_err());
    assert_eq!(f.core.semantic_digest(), before);
    assert!(f.core.drain_events().is_empty());
    assert!(f.core.last_spot_inventory().is_none());
}

#[test]
fn inventory_rc4_changed_opening_balance_expires_a_same_revision_estimate() {
    let mut f = inventory_lane();
    let scan = inventory_scan(10, vec![inventory_row(9001)]);
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let current = f.core.spot_inventory().unwrap().clone();
    let revision = f.core.financial_revision();
    // Keep the cut as historical evidence in the image after a control event.
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
    assert_eq!(f.core.spot_inventory(), Some(&current));
    let quote = f.core.config.quote.clone();
    f.core
        .install_balance(&quote, Cash::parse("1").unwrap())
        .unwrap();
    assert_eq!(f.core.financial_revision(), revision);
    assert!(f.core.spot_inventory().is_none());
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(restored.spot_inventory().is_none());
    assert_eq!(restored.last_spot_inventory(), Some(&current));
    assert_eq!(restored.external_order_obligations().len(), 1);
    assert!(restored.capital_domain_uncertain());
}

#[test]
fn inventory_rc4_desk_fill_expires_both_books_estimates_until_a_new_cut() {
    let (mut f, desk, strategy) = two_book_bids();
    let mut ack = fill_report(
        &f,
        &desk,
        VenueReportKind::Accepted,
        "0",
        "100",
        "0",
        "unused",
    );
    ack.venue = desk.venue.clone();
    ack.venue_order_id = "9101".into();
    ack.native_trade_id = None;
    f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    register(&mut f, 41, 50);
    f.core.set_stream_epoch(2);

    let own = inventory_bid(9101, &desk);
    let other = inventory_bid(9102, &strategy);
    let outside = inventory_row(9002).set("price", Json::str("9702.5"));
    let mut scan = inventory_scan(10, vec![own.clone(), other.clone(), outside.clone()]);
    scan.wallet = scan.wallet.set("makerCommission", Json::int(10));
    scan.after = Some(scan.wallet.clone());
    let mut replay = f.core.clone();
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let current = f.core.spot_inventory().unwrap().clone();
    let revision = f.core.financial_revision();
    assert_eq!(resource(&f.core, "USDT").str_field("usable"), Ok("87.5975"));
    assert_eq!(resource(&f.core, "BTC").str_field("usable"), Ok("5"));
    let [observed]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(observed.financial_revision, revision);
    replay.replay_event(&observed).unwrap();

    // A refusal advances sequence without changing either book's finances.
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
    assert!(f.core.seq() > observed.sequence);
    assert_eq!(f.core.financial_revision(), revision);
    assert_eq!(f.core.spot_inventory(), Some(&current));
    replay.replay_events(&f.core.drain_events()).unwrap();

    let mut fill = fill_report(
        &f,
        &desk,
        VenueReportKind::PartiallyFilled,
        "0.5",
        "80",
        "0.04",
        "41",
    );
    fill.venue = desk.venue.clone();
    fill.venue_order_id = ack.venue_order_id;
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    assert!(f.core.financial_revision() > revision);
    assert!(f.core.spot_inventory().is_none());
    let ledger = f.core.ledger.to_state_json();
    replay.replay_events(&f.core.drain_events()).unwrap();
    replay.replay_event(&observed).unwrap();
    let mut restored =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    for core in [&mut f.core, &mut replay, &mut restored] {
        let digest = core.semantic_digest();
        assert!(!core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .unwrap());
        assert!(core.spot_inventory().is_none());
        assert_eq!(core.last_spot_inventory(), Some(&current));
        assert_eq!(core.external_order_obligations().len(), 1);
        assert!(core.capital_domain_uncertain());
        assert_eq!(core.semantic_digest(), digest);
        assert!(core.drain_events().is_empty());
    }

    // Keep the original fee evidence. Revalue a missing obligation using
    // the peak seen while absent, even after a later wallet fee decrease.
    let mut rows = vec![
        own.set("executedQty", Json::str("0.5"))
            .set("status", Json::str("PARTIALLY_FILLED")),
        other,
    ];
    let balances = Json::parse(
        r#"[{"asset":"BTC","free":"5.5","locked":"0"},
            {"asset":"USDT","free":"9959.96","locked":"0"}]"#,
    )
    .unwrap();
    for (at, rate, external, restriction) in [
        (11, 100, "9799.525", Some("MISSING_EXTERNAL_ORDER")),
        (12, 10, "9799.525", Some("MISSING_EXTERNAL_ORDER")),
        (13, 100, "9799.525", Some("ASSET_DEFICIT")),
        (14, 10, "9712.2025", None),
    ] {
        if at == 13 {
            rows.push(outside.clone());
        }
        let mut next = inventory_scan(at, rows.clone());
        next.wallet = next
            .wallet
            .set("makerCommission", Json::int(rate))
            .set("balances", balances.clone());
        next.after = Some(next.wallet.clone());
        assert!(f
            .core
            .observe_spot_inventory(&next, &f.logical, &f.mono)
            .unwrap());
        let cut = f.core.spot_inventory().unwrap();
        assert_eq!(cut.bool_field("bounded"), Ok(restriction.is_none()));
        assert_eq!(cut.bool_field("history_proven"), Ok(false));
        assert_eq!(f.core.external_order_obligations().len(), 1);
        let usdt = resource(&f.core, "USDT");
        assert_eq!(usdt.str_field("local_reserved"), Ok("160.16"));
        assert_eq!(usdt.str_field("external_required"), Ok(external));
        let floors = cut
            .get("missing_fee_floors_bps")
            .unwrap()
            .as_object()
            .unwrap();
        if at <= 12 {
            let historical = f.core.external_order_obligations().next().unwrap();
            assert_eq!(historical.int_field("fee_upper_bps"), Ok(10));
            assert_eq!(historical.str_field("required_hold"), Ok("9712.2025"));
            assert_eq!(floors.values().collect::<Vec<_>>(), vec![&Json::int(100)]);
            assert_eq!(usdt.str_field("external_fee"), Ok("97.025"));
            if at == 11 {
                assert_eq!(usdt.str_field("effective_hold"), Ok("9960.585"));
            }
        } else {
            assert!(floors.is_empty());
        }
        let btc = resource(&f.core, "BTC");
        if let Some(reason) = restriction {
            let restrictions = if at == 11 {
                vec![Json::str("ASSET_DEFICIT"), Json::str(reason)]
            } else {
                vec![Json::str(reason)]
            };
            assert_eq!(cut.get("restrictions"), Some(&Json::array(restrictions)));
            assert_eq!(usdt.get("usable"), Some(&Json::Null));
            assert_eq!(btc.get("usable"), Some(&Json::Null));
        } else {
            // Only the newly observed, cheaper cut reflects the extra 0.5 BTC.
            assert_eq!(usdt.str_field("usable"), Ok("87.5975"));
            assert_eq!(btc.str_field("usable"), Ok("5.5"));
        }
        assert!(f.core.capital_domain_uncertain());
        assert_eq!(f.core.ledger.to_state_json(), ledger);
        let events = f.core.drain_events();
        let [event] = events.as_slice() else {
            panic!("one inventory observation")
        };
        assert_eq!(
            event.payload.str_field("carry_rule"),
            Ok("MISSING_FEE_PEAK_V1")
        );
        let without_rule = |e: &DomainEvent| {
            let mut old = e.clone();
            let mut fields = old.payload.as_object().unwrap().clone();
            fields.remove("carry_rule");
            old.payload = Json::Object(fields);
            old.payload_digest = Digest::of_json(&old.payload);
            old.event_id = old.compute_event_id();
            old
        };
        if at == 11 {
            let mut legacy = replay.clone();
            let mut old = without_rule(event);
            old.payload = old.payload.set(
                "projection_digest",
                Json::str("ac45622257d29150b16c96ff0aaf75eec833a54b9aac308c4304cf58bc0bd4db"),
            );
            old.payload_digest = Digest::of_json(&old.payload);
            old.event_id = old.compute_event_id();
            legacy.replay_event(&old).unwrap();
            let mut legacy = EconomicCore::from_state_json(&legacy.to_state_json()).unwrap();
            assert!(legacy.spot_inventory().is_none());
            assert_eq!(
                cut_resource(legacy.last_spot_inventory().unwrap(), "USDT")
                    .str_field("external_required"),
                Ok("9712.2025")
            );
            let compact =
                EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap())
                    .unwrap();
            assert_eq!(compact.spot_inventory(), f.core.spot_inventory());
            // An older image proves only a minimum for a missing order.
            // A new lower wallet rate cannot repair that history.
            let missing = |stamp| {
                let mut scan = inventory_scan(stamp, rows.clone());
                scan.wallet = scan
                    .wallet
                    .set("makerCommission", Json::int(10))
                    .set("balances", balances.clone());
                scan.after = Some(scan.wallet.clone());
                scan
            };
            legacy
                .observe_spot_inventory(&missing(12), &f.logical, &f.mono)
                .unwrap();
            let legacy = EconomicCore::from_state_json(&legacy.to_state_json()).unwrap();
            assert!(legacy.spot_inventory().is_none());
            let old = legacy.last_spot_inventory().unwrap();
            assert_eq!(
                cut_resource(old, "USDT").str_field("external_required"),
                Ok("9799.525")
            );
            assert!(old
                .get("restrictions")
                .unwrap()
                .as_array()
                .unwrap()
                .contains(&Json::str("FEE_HISTORY_UNVERIFIED")));
            // Neither a stale page nor a changing wallet can prove a smaller
            // requirement. A higher trailing rate still raises the minimum.
            let mut fork = compact.clone();
            let mut stale = missing(12);
            stale.pages[0].orders.push(outside.clone());
            stale.pages[0].observed_ms = 10;
            stale.wallet = stale.wallet.set("openOrderCount", Json::int(3));
            stale.after = Some(stale.wallet.clone());
            fork.observe_spot_inventory(&stale, &f.logical, &f.mono)
                .unwrap();
            assert_eq!(
                resource(&fork, "USDT").str_field("external_required"),
                Ok("9799.525")
            );
            let mut changing = missing(13);
            changing.after = Some(
                changing
                    .wallet
                    .clone()
                    .set("makerCommission", Json::int(200)),
            );
            fork.observe_spot_inventory(&changing, &f.logical, &f.mono)
                .unwrap();
            fork.observe_spot_inventory(&missing(14), &f.logical, &f.mono)
                .unwrap();
            let observations = fork.drain_events();
            assert_eq!(observations.len(), 3);
            let mut second = compact.clone();
            second.replay_events(&observations).unwrap();
            assert_eq!(second.semantic_digest(), fork.semantic_digest());
            let saved =
                EconomicCore::from_recovery_image(fork.compact_recovery_image().unwrap()).unwrap();
            assert_eq!(
                resource(&saved, "USDT").str_field("external_required"),
                Ok("9896.55")
            );
            assert!(saved.capital_domain_uncertain());
            restored = compact;
            restored.replay_event(event).unwrap();
        } else {
            let before = replay.semantic_digest();
            assert!(replay.replay_event(&without_rule(event)).is_err());
            assert_eq!(replay.semantic_digest(), before);
        }
        for core in [&mut replay, &mut restored] {
            core.replay_events(&events).unwrap();
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            assert_eq!(core.spot_inventory(), f.core.spot_inventory());
        }
    }
}

fn partial_two_book_cut() -> (Fixture, SpotInventoryScan) {
    let (mut f, desk, strategy) = two_book_bids();
    let mut fill = fill_report(
        &f,
        &desk,
        VenueReportKind::PartiallyFilled,
        "0.5",
        "80",
        "0.04",
        "41",
    );
    fill.venue = desk.venue.clone();
    fill.venue_order_id = "9101".into();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    f.core.drain_events();

    let rows = vec![
        inventory_bid(9101, &desk)
            .set("executedQty", Json::str("0.5"))
            .set("status", Json::str("PARTIALLY_FILLED")),
        inventory_bid(9102, &strategy),
        inventory_row(9002).set("price", Json::str("9702.5")),
    ];
    let mut scan = inventory_scan(10, rows);
    let balances = Json::parse(
        r#"[{"asset":"BTC","free":"5.5","locked":"0"},
        {"asset":"USDT","free":"107.46","locked":"9852.5"}]"#,
    )
    .unwrap();
    scan.wallet = scan
        .wallet
        .set("balances", balances)
        .set("makerCommission", Json::int(100));
    scan.after = Some(scan.wallet.clone());
    (f, scan)
}

#[test]
fn inventory_rc4_unranged_mixed_partial_fill_keeps_both_books_and_the_external_debit() {
    let (mut f, scan) = partial_two_book_cut();
    f.core.set_stream_epoch(2);
    let mut replay = f.core.clone();
    let ledger = f.core.ledger.to_state_json();
    assert!(f
        .core
        .observe_unranged_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    assert!(!f
        .core
        .observe_unranged_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(
        event.payload.str_field("schema"),
        Ok("myrmeon-spot-unranged-inventory/2")
    );
    assert_eq!(event.payload.get("range_event_id"), Some(&Json::Null));
    replay.replay_event(&event).unwrap();
    let restored =
        EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap()).unwrap();
    for core in [&f.core, &replay, &restored] {
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert!(core.spot_inventory().is_none());
        assert!(core.capital_domain_uncertain());
        assert_eq!(core.ledger.to_state_json(), ledger);
        let cut = core.last_spot_inventory().unwrap();
        let locals = cut
            .get("matched_local_orders")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(locals.len(), 2);
        assert!(locals
            .values()
            .any(|row| row.str_field("local_state") == Ok("PARTIALLY_FILLED")
                && row.str_field("cumulative_qty") == Ok("0.5")
                && row.str_field("reserved_debit") == Ok("60.06")));
        assert!(locals
            .values()
            .any(|row| row.str_field("local_state") == Ok("ACKED")
                && row.str_field("reserved_debit") == Ok("100.1")));
        assert_eq!(core.external_order_obligations().len(), 1);
        assert_eq!(
            cut.get("restrictions"),
            Some(&Json::array(vec![
                Json::str("ASSET_DEFICIT"),
                Json::str("UNRANGED_QUARANTINE")
            ]))
        );
        let quote = cut_resource(cut, "USDT");
        assert_eq!(quote.str_field("local_reserved"), Ok("160.16"));
        assert_eq!(quote.str_field("local_required"), Ok("161.06"));
        assert_eq!(quote.str_field("external_required"), Ok("9799.525"));
        assert_eq!(quote.str_field("lock_overlap"), Ok("9852.5"));
        assert_eq!(quote.str_field("effective_hold"), Ok("9960.585"));
        assert_eq!(quote.get("usable"), Some(&Json::Null));
    }
    // Later, contradictory or incomplete rows must leave the previous cut intact.
    let mut next = scan.clone();
    next.wallet = next.wallet.set("updateTime", Json::int(11));
    next.after = Some(next.wallet.clone());
    next.pages[0].observed_ms = 11;
    let before = f.core.semantic_digest();
    for (index, field, value) in [
        (0, "executedQty", Json::str("0.4")),
        (0, "executedQty", Json::str("0.6")),
        (0, "price", Json::str("80")),
        (0, "clientOrderId", Json::str("unproven-alias")),
        (0, "timeInForce", Json::str("IOC")),
        (1, "orderId", Json::int(9101)),
        (2, "orderId", Json::int(9101)),
        (2, "orderId", Json::Null),
    ] {
        let mut bad = next.clone();
        let row = &mut bad.pages[0].orders[index];
        *row = row.clone().set(field, value);
        assert!(
            f.core
                .observe_unranged_spot_inventory(&bad, &f.logical, &f.mono)
                .is_err(),
            "{index} {field}"
        );
        assert_eq!(before, f.core.semantic_digest());
    }
    next.pages[0].orders.remove(0);
    next.wallet = next.wallet.set("openOrderCount", Json::int(2));
    next.after = Some(next.wallet.clone());
    assert!(f
        .core
        .observe_unranged_spot_inventory(&next, &f.logical, &f.mono)
        .is_err());
    assert_eq!(before, f.core.semantic_digest());
    assert!(f.core.drain_events().is_empty());
}

#[test]
fn inventory_rc4_price_improvement_cannot_fund_a_second_books_fee_shortfall() {
    let (mut f, mut scan) = partial_two_book_cut();
    register(&mut f, 41, 50);
    f.core.set_stream_epoch(2);
    let mut prior = f.core.clone();
    let ledger = f.core.ledger.to_state_json();
    assert!(f
        .core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    let cut = f.core.spot_inventory().unwrap();
    let usdt = resource(&f.core, "USDT");
    assert_eq!(usdt.str_field("local_reserved"), Ok("160.16"));
    assert_eq!(usdt.str_field("external_required"), Ok("9799.525"));
    // The desk still reserves 100.1 - 40.04 = 60.06 for its remaining 50.50.
    // The other book needs 101 and owns only 100.10 of local reservations.
    assert_eq!(usdt.str_field("local_required"), Ok("161.06"));
    assert_eq!(usdt.str_field("effective_hold"), Ok("9960.585"));
    assert_eq!(cut.bool_field("bounded"), Ok(false));
    assert_eq!(
        cut.get("restrictions"),
        Some(&Json::array(vec![Json::str("ASSET_DEFICIT")]))
    );
    assert_eq!(usdt.get("usable"), Some(&Json::Null));
    assert!(f.core.capital_domain_uncertain());
    assert_eq!(f.core.ledger.to_state_json(), ledger);
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    assert_eq!(
        event.payload.str_field("schema"),
        Ok("myrmeon-spot-inventory/4")
    );
    let mut replay = prior.clone();
    replay.replay_event(&event).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());

    // Preserve the exact pre-fix digest for historical v3 replay. A v4 event
    // with that digest would silently reinstate the 0.90 under-reservation.
    let old_digest = "6535c41cf69380f53baded99d8e8ea6d38acc8b6d00258eb9f0dd771c709621f";
    let mut legacy = event.clone();
    legacy.payload = legacy
        .payload
        .set("projection_digest", Json::str(old_digest));
    legacy.payload_digest = Digest::of_json(&legacy.payload);
    legacy.event_id = legacy.compute_event_id();
    assert!(prior.replay_event(&legacy).is_err());
    legacy.payload = legacy
        .payload
        .set("schema", Json::str("myrmeon-spot-inventory/3"));
    legacy.payload_digest = Digest::of_json(&legacy.payload);
    legacy.event_id = legacy.compute_event_id();
    prior.replay_event(&legacy).unwrap();
    let mut restored = EconomicCore::from_state_json(&prior.to_state_json()).unwrap();
    assert!(restored.spot_inventory().is_none());
    let historical = restored.last_spot_inventory().unwrap();
    assert_eq!(
        cut_resource(historical, "USDT").str_field("usable"),
        Ok("0.275")
    );
    assert!(restored.capital_domain_uncertain());
    assert!(restored
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .is_err());
    assert!(restored.drain_events().is_empty());
    assert_eq!(restored.semantic_digest(), prior.semantic_digest());

    scan.wallet = scan.wallet.set("updateTime", Json::int(11));
    scan.after = Some(scan.wallet.clone());
    scan.pages[0].observed_ms = 11;
    assert!(restored
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(resource(&restored, "USDT"), resource(&f.core, "USDT"));
    prior.replay_events(&restored.drain_events()).unwrap();
    let compact =
        EconomicCore::from_recovery_image(prior.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(compact.semantic_digest(), restored.semantic_digest());
    assert!(compact.capital_domain_uncertain());
    assert_eq!(compact.ledger.to_state_json(), ledger);
}

#[test]
fn inventory_rc4_older_basis_rejects_wrong_debit_asset_or_excess_reservation() {
    let (mut f, _, scan) = local_binding(true);
    f.core
        .observe_spot_inventory(&scan, &f.logical, &f.mono)
        .unwrap();
    let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
    // Move the snapshot beyond the inventory event. Validation must use
    // the retained basis because the current ledger might have changed.
    assert_eq!(
        place(&mut f, 9, 1, "1").disposition.code(),
        Some("EXTERNAL_ORDER_RECONCILIATION_REQUIRED")
    );
    assert!(f.core.seq() > event.sequence);
    let body = f.core.semantic_snapshot();
    assert!(EconomicCore::from_state_json(&f.core.to_state_json()).is_ok());
    let observations = body.get("account_observations").unwrap();
    let state = observations.get("spot_inventory_v2").unwrap();
    let projection = state.get("projection").unwrap();
    let basis = projection.get("basis").unwrap();
    let orders = basis.get("local_orders").unwrap().as_object().unwrap();
    assert_eq!(orders.len(), 1);
    let (key, order) = orders.first_key_value().unwrap();
    assert_eq!(order.str_field("reserved_asset"), Ok("USDT"));
    assert_eq!(order.str_field("reserved_debit"), Ok("100.1"));
    for (field, value) in [
        ("reserved_asset", "BTC"),
        ("reserved_debit", "100.10000001"),
    ] {
        let order = order.clone().set(field, Json::str(value));
        let rows = Json::object().set(key, order);
        let forged = projection
            .clone()
            .set("basis", basis.clone().set("local_orders", rows.clone()))
            .set("matched_local_orders", rows);
        let mut changed = event.clone();
        changed.payload = changed.payload.set(
            "projection_digest",
            Json::str(Digest::of_json(&forged).hex()),
        );
        changed.payload_digest = Digest::of_json(&changed.payload);
        changed.event_id = changed.compute_event_id();
        let inventory = state
            .clone()
            .set("event", changed.to_json())
            .set("projection", forged);
        let snapshot = body.clone().set(
            "account_observations",
            observations.clone().set("spot_inventory_v2", inventory),
        );
        let seal = Digest::of_json(&snapshot);
        let image = snapshot.set("digest", Json::str(seal.hex()));
        assert!(EconomicCore::from_state_json(&image).is_err(), "{field}");
    }
}
