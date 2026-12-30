#[test]
fn audit_late_fill_after_cash_reallocated() {
    let mut f = fixture();
    let p = make_proposal(&f, 0, Side::Buy, "100", "1");
    let r = f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let late = fill_report(&f, &r, VenueReportKind::Filled, "1", "100", "0.1", "late");
    let cancel = VenueReport {
        kind: VenueReportKind::Canceled,
        qty: Qty::ZERO,
        fee: Cash::ZERO,
        native_trade_id: None,
        ..late.clone()
    };
    f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
    let p2 = make_proposal(&f, 1, Side::Buy, "100", "59");
    let r2 = f.core.admit(&p2, &f.logical, &f.mono, None).unwrap();
    assert_eq!(r2.order_refs.len(), 1);
    f.core.drain_events();
    let first = f.core.apply_report(&late, &f.logical, &f.mono);
    let duplicate = f.core.apply_report(&late, &f.logical, &f.mono);
    let order = f.core.order(&r.logical_order_id).unwrap();
    let base = f
        .core
        .ledger()
        .strategy(&f.strategy)
        .unwrap()
        .assets
        .balance(&AssetId::new("BTC").unwrap())
        .free;
    println!(
        "first={:?} retry={:?} oms_filled_qty={} base={} fill_index={}",
        first,
        duplicate,
        order.filled_qty.to_canonical(),
        base.to_canonical(),
        f.core.metrics().fills
    );
    let ev = f.core.drain_events();
    println!(
        "new_events={:?}",
        ev.iter().map(|e| e.event_type.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(base, Cash::parse("2").unwrap());
}

#[test]
fn audit_sell_notional_view() {
    let mut f = fixture();
    let p = make_proposal(&f, 0, Side::Sell, "100", "0.5");
    let r = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(r.order_refs.len(), 1);
    let actual = f.core.risk_view(&f.strategy).unwrap().in_flight_notional;
    println!("spot_sell_notional={} expected=50", actual.to_canonical());
    assert_eq!(actual, Cash::parse("50").unwrap());
}
#[test]
fn audit_base_fee_booking() {
    let mut f = fixture();
    let p = make_proposal(&f, 0, Side::Buy, "100", "2");
    let r = f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    let fact = transport_start(&f, &r, 1);
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    let mut report = fill_report(
        &f,
        &r,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.002",
        "fee-test",
    );
    report.fee_asset = AssetId::new("BTC").unwrap();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let acct = f.core.ledger().strategy(&f.strategy).unwrap();
    let actual_base = acct.assets.balance(&AssetId::new("BTC").unwrap()).free;
    let actual_quote = acct.assets.balance(&AssetId::new("USDT").unwrap()).free;
    println!(
        "base={} quote={} expected_base=2.998 expected_quote=5800",
        actual_base.to_canonical(),
        actual_quote.to_canonical()
    );
    assert_eq!(actual_base, Cash::parse("2.998").unwrap());
    assert_eq!(actual_quote, Cash::parse("5800").unwrap());
}

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}

fn place(f: &mut Fixture, slot: u32, side: Side, qty: &str) -> ApprovedOrderRef {
    let p = make_proposal(f, slot, side, "100", qty);
    f.core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone()
}

fn canceled(report: &VenueReport) -> VenueReport {
    VenueReport {
        kind: VenueReportKind::Canceled,
        qty: Qty::ZERO,
        fee: Cash::ZERO,
        native_trade_id: None,
        ..report.clone()
    }
}

#[test]
fn f01_unprojectable_late_sale_retains_original_across_recovery() {
    let mut f = fixture();
    let base = AssetId::new("BTC").unwrap();
    let a = place(&mut f, 0, Side::Sell, "1");
    let late = fill_report(
        &f,
        &a,
        VenueReportKind::Filled,
        "1",
        "100",
        "0",
        "late-sale",
    );
    f.core
        .apply_report(&canceled(&late), &f.logical, &f.mono)
        .unwrap();
    let b = place(&mut f, 1, Side::Sell, "1");
    let fill = fill_report(&f, &b, VenueReportKind::Filled, "1", "100", "0", "sold");
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    let prefix = f.core.to_state_json();
    let before = f.core.ledger().clone(); // test oracle, outside the installer
    assert!(f.core.apply_report(&late, &f.logical, &f.mono).is_err());
    let pending = f.core.drain_events();
    assert_eq!(pending.len(), 1);
    assert_eq!(f.core.strategy_position(&f.strategy,&a.instrument),Some((Cash::ZERO,None)));
    assert_eq!(pending[0].payload.get("report"), Some(&late.to_json()));
    assert_eq!(f.core.ledger(), &before);
    assert!(f.core.order(&a.logical_order_id).unwrap().fills.is_empty());
    assert_eq!(f.core.metrics().fills, 1);
    assert!(f.core.apply_report(&late, &f.logical, &f.mono).is_err());
    assert!(f.core.drain_events().is_empty());
    let mut recovered = EconomicCore::from_state_json(&prefix).unwrap();
    recovered.replay_events(&pending).unwrap();
    assert_eq!(recovered.semantic_digest(), f.core.semantic_digest());
    recovered = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    assert_eq!(recovered.strategy_position(&f.strategy,&a.instrument),Some((Cash::ZERO,None)));
    let p = make_proposal(&f, 2, Side::Buy, "100", "1");
    assert!(
        matches!(recovered.admit(&p,&f.logical,&f.mono,None).unwrap().disposition,
        Disposition::Rejected { ref code } if code == "FILL_RECONCILIATION_REQUIRED")
    );
    // Verified opening inventory, provided through the existing allocation path.
    recovered
        .allocate_inventory(&f.strategy, &base, cash("1"), cash("80"))
        .unwrap();
    let mut cross_source = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    let mut disputed = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    let conflict = VenueTrade {
        claim_position: None,
        gross_quote: None,
        instrument: Some(late.instrument.clone()), fee_asset: Some(late.fee_asset.clone()),
        venue_order_id: late.venue_order_id.clone(), client_order_id: late.client_order_id.clone(),
        native_trade_id: "late-sale".into(), side: Side::Sell, qty: late.qty,
        price: Price::parse("999").unwrap(), fee: late.fee, at_ns: late.time.ticks_ns,
    };
    let decision = disputed.reconcile(&ObservedVenueState {
        trades: vec![conflict], open_client_order_ids: vec![],
    }, &f.logical, &f.mono).unwrap();
    assert!(!decision.can_send);
    assert_eq!(decision.unresolved_fills, ["late-sale"]);
    assert_eq!(disputed.ledger(), recovered.ledger());
    let conflict_events = disputed.drain_events();
    assert_eq!(conflict_events.len(), 1);
    assert_eq!(conflict_events[0].payload.str_field("disposition").unwrap(), "FILL_CONFLICT");
    let mut replay_conflict = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    replay_conflict.replay_events(&conflict_events).unwrap();
    assert_eq!(disputed.semantic_digest(), replay_conflict.semantic_digest());
    assert!(disputed.settlement_blocked(&f.strategy));
    let mut query = late.clone();
    query.provenance = "order-query".into();
    query.time.ticks_ns += 10;
    cross_source.apply_report(&query, &f.logical, &f.mono).unwrap();
    let journal = cross_source.drain_events();
    let posted = journal.iter().find(|event| event.event_type == DomainEventType::FillApplied).unwrap();
    assert_eq!(posted.payload.get("report"), Some(&late.to_json()));
    let mut replayed = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    let mut altered = posted.clone();
    altered.payload = altered.payload.set("report", query.to_json());
    let before_replay = replayed.semantic_digest();
    assert!(replayed.replay_fill_applied(&altered).is_err());
    assert_eq!(replayed.semantic_digest(), before_replay);
    replayed.replay_events(&journal).unwrap();
    assert_eq!(replayed.semantic_digest(), cross_source.semantic_digest());
    let observed = ObservedVenueState {
        trades: vec![],
        open_client_order_ids: vec![],
    };
    let result = recovered.reconcile(&observed, &f.logical, &f.mono).unwrap();
    assert_eq!(result.installed_fills, ["late-sale"]);
    assert_eq!(recovered.strategy_position(&f.strategy,&a.instrument),Some((Cash::ZERO,Some(Cash::ZERO))));
    assert!(!recovered.settlement_blocked(&f.strategy));
    assert_eq!(recovered.metrics().fills, 2);
    let book = recovered.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(book.assets.balance(&base).total().unwrap(), Cash::ZERO);
    assert_eq!(book.realized_pnl, cash("20"));
    let digest = recovered.semantic_digest();
    recovered.apply_report(&late, &f.logical, &f.mono).unwrap();
    assert_eq!(recovered.semantic_digest(), digest);
}

#[test]
fn f01_overfill_survives_journal_snapshot_and_cross_source_retry() {
    let mut f = fixture();
    let order = place(&mut f, 0, Side::Buy, "1");
    let fill = fill_report(&f, &order, VenueReportKind::Filled, "2", "100", "0", "overfill");
    let before = f.core.to_state_json();
    let ledger = f.core.ledger().clone();
    f.core.drain_events();
    assert!(matches!(f.core.apply_report(&fill, &f.logical, &f.mono),
        Err(EconError::LimitExceeded { rule: "overfill", .. })));
    let events = f.core.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload.get("report"), Some(&fill.to_json()));
    let mut restored = EconomicCore::from_state_json(&before).unwrap();
    restored.replay_events(&events).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    restored = EconomicCore::from_state_json(&restored.to_state_json()).unwrap();
    let key = EconomicCore::fill_key(&fill).unwrap();
    let mut duplicate = fill.clone();
    duplicate.provenance = "query-recovery".into();
    duplicate.time.ticks_ns += 1;
    assert!(matches!(restored.apply_report(&duplicate, &f.logical, &f.mono),
        Err(EconError::LimitExceeded { rule: "overfill", .. })));
    duplicate.price = Price::parse("101").unwrap();
    assert!(matches!(restored.apply_report(&duplicate, &f.logical, &f.mono),
        Err(EconError::DuplicateConflict { .. })));
    assert_eq!(restored.pending_fills[&key].1, fill);
    let conflicts = restored.drain_events();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].payload.str_field("disposition").unwrap(), "FILL_CONFLICT");
    assert_eq!(conflicts[0].payload.get("observed").unwrap().get("source_report"), Some(&duplicate.to_json()));
    assert!(restored.order(&order.logical_order_id).unwrap().fills.is_empty());
    assert!(!restored.fill_index.contains_key(&key));
    assert_eq!(restored.ledger(), &ledger);
    let reconciliation = restored.reconcile(&ObservedVenueState {
        trades: vec![], open_client_order_ids: vec![],
    }, &f.logical, &f.mono).unwrap();
    assert_eq!(reconciliation.unresolved_fills, ["overfill"]);
    assert!(!reconciliation.can_send);
}

#[test]
fn f02_base_fee_sale_preserves_fifo_and_replay() {
    let mut f = fixture();
    f.core.config.descriptor.spot_fees = SpotFeePolicy::Base;
    let opening = f.core.to_state_json();
    let a = place(&mut f, 0, Side::Sell, "0.5");
    assert_eq!(Cash::from(a.reserved_qty), cash("0.5005"));
    let mut fill = fill_report(&f, &a, VenueReportKind::Filled, "0.5", "100", "0.0005", "s");
    fill.fee_asset = AssetId::new("BTC").unwrap();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let book = f.core.ledger().strategy(&f.strategy).unwrap();
    let btc = &f.core.config.base;
    assert_eq!(book.lot_qty(btc).unwrap(), cash("0.4995"));
    assert_eq!(book.assets.balance(btc).free, cash("0.4995"));
    assert_eq!(book.assets.balance(&f.core.config.quote).free, cash("6050"));
    assert_eq!(book.fees_paid, Cash::ZERO);
    assert_eq!(book.non_quote_fees[btc], cash("0.0005"));
    assert_eq!(book.realized_pnl, cash("-0.05"));
    let mut rebuilt = EconomicCore::from_state_json(&opening).unwrap();
    rebuilt.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(rebuilt.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn f02_third_asset_reserved_once_and_replayed_with_native_fee() {
    let mut f = fixture();
    let coin = AssetId::new("BNB").unwrap();
    f.core.config.descriptor.spot_fees = SpotFeePolicy::Third {
        asset: coin.clone(),
        max_per_order: cash("0.5"),
    };
    f.core
        .config
        .descriptor
        .settlement_assets
        .push(coin.clone());
    f.core.install_balance(&coin, cash("2")).unwrap();
    f.core.allocate(&f.strategy, &coin, cash("1")).unwrap();
    let opening = f.core.to_state_json();
    let a = place(&mut f, 0, Side::Buy, "1");
    assert_eq!(a.reserved_fee, cash("0.5"));
    let mut fill = fill_report(
        &f,
        &a,
        VenueReportKind::PartiallyFilled,
        "0.4",
        "100",
        "0.1",
        "fee-a",
    );
    fill.fee_asset = coin.clone();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.order(&a.logical_order_id).unwrap().reserved_fee,
        cash("0.4")
    );
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let mut second = fill.clone();
    second.kind = VenueReportKind::Filled;
    second.qty = Qty::parse("0.6").unwrap();
    second.native_trade_id = Some("fee-b".into());
    second.fee = cash("0.2");
    f.core.apply_report(&second, &f.logical, &f.mono).unwrap();
    let book = f.core.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(book.assets.balance(&coin).free, cash("0.7"));
    assert_eq!(book.assets.balance(&coin).reserved, Cash::ZERO);
    assert_eq!(book.non_quote_fees[&coin], cash("0.3"));
    assert_eq!(book.assets.balance(&f.core.config.quote).free, cash("5900"));
    let mut rebuilt = EconomicCore::from_state_json(&opening).unwrap();
    rebuilt.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(rebuilt.semantic_digest(), f.core.semantic_digest());
    EconomicCore::from_state_json(&rebuilt.to_state_json()).unwrap();
}

#[test]
fn f03_existing_unknown_partial_and_same_proposal_use_remaining_notional() {
    let mut f = fixture();
    f.core.config.limits.max_in_flight_notional = cash("75");
    let a = place(&mut f, 0, Side::Sell, "0.5");
    let fill = fill_report(
        &f,
        &a,
        VenueReportKind::PartiallyFilled,
        "0.2",
        "100",
        "0",
        "partial",
    );
    let mut unknown = canceled(&fill);
    unknown.kind = VenueReportKind::Unknown;
    f.core.apply_report(&unknown, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.risk_view(&f.strategy).unwrap().in_flight_notional,
        cash("50")
    );
    let p = make_proposal(&f, 1, Side::Buy, "100", "0.3");
    assert!(matches!(
        f.core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.risk_view(&f.strategy).unwrap().in_flight_notional,
        cash("30")
    );
    let mut pair = make_proposal(&f, 2, Side::Sell, "100", "0.25");
    pair.actions.push(pair.actions[0].clone());
    assert!(matches!(
        f.core
            .admit(&pair, &f.logical, &f.mono, None)
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    assert_eq!(f.core.metrics().open_orders, 1);
}

#[test]
fn f04_deployed_and_cumulative_caps_have_different_lifetimes() {
    let mut f = fixture();
    f.core.config.capital = CapitalAuthorization::fixed(cash("201"));
    f.core.config.capital.max_cumulative_notional = Some(cash("150"));
    let a = place(&mut f, 0, Side::Buy, "1");
    let p = make_proposal(&f, 1, Side::Buy, "100", "0.1");
    assert!(matches!(
        f.core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    let fill = fill_report(&f, &a, VenueReportKind::Filled, "1", "100", "0.1", "a");
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let sale = place(&mut f, 2, Side::Sell, "0.5");
    let fill = fill_report(&f, &sale, VenueReportKind::Filled, "0.5", "100", "0", "s");
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let p = make_proposal(&f, 3, Side::Buy, "100", "0.1");
    assert!(matches!(
        restored
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .disposition,
        Disposition::Rejected { .. }
    ));
    assert_eq!(
        restored
            .ledger()
            .strategy(&f.strategy)
            .unwrap()
            .lifetime_sold,
        cash("50")
    );
}

#[test]
fn f04_account_risk_cap_never_expands_with_realized_profit() {
    let mut f = fixture();
    f.core.config.capital = CapitalAuthorization::fixed(cash("100"));
    let a = place(&mut f, 0, Side::Sell, "1");
    let fill = fill_report(&f, &a, VenueReportKind::Filled, "1", "150", "1", "profit");
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let p = make_proposal(&f, 1, Side::Buy, "100", "1.4");
    let decision = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(decision.disposition.code(), Some("CAPITAL_AUTHORIZATION"));
}

#[test]
fn b3_two_spot_markets_spend_one_quote_and_recover_one_ledger() {
    let mut f = fixture();
    let eth = AssetId::new("ETH").unwrap();
    let symbol = InstrumentId::new("ETHUSDT").unwrap();
    f.core
        .install_spot_instrument(symbol.clone(), eth.clone())
        .unwrap();
    let opening = f.core.to_state_json();
    let btc = place(&mut f, 10, Side::Buy, "30");
    let propose = |f: &Fixture, slot, qty| {
        let mut p = make_proposal(&f, slot, Side::Buy, "100", qty);
        if let Action::PlaceIoc { instrument, .. } = &mut p.actions[0] {
            *instrument = symbol.clone();
        }
        p
    };
    let too_much = propose(&f, 11, "30");
    let refused = f.core.admit(&too_much, &f.logical, &f.mono, None).unwrap();
    assert!(refused.order_refs.is_empty());
    let legal = propose(&f, 12, "2");
    let eth_order = f
        .core
        .admit(&legal, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    for o in [&btc, &eth_order] {
        let qty = o.qty.to_canonical();
        let mut fill = fill_report(
            &f,
            o,
            VenueReportKind::Filled,
            &qty,
            "100",
            "0",
            "same-native-trade",
        );
        fill.instrument = o.instrument.clone();
        fill.venue_order_id = "same-native-order".into();
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    }
    let events = f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    for evt in &events {
        replay.replay_event(evt).unwrap();
    }
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    let book = f.core.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(book.assets.balance(&eth).free, cash("2"));
    assert_eq!(
        book.assets.balance(&AssetId::new("BTC").unwrap()).free,
        cash("31")
    );
    assert_eq!(
        book.assets.balance(&AssetId::new("USDT").unwrap()).free,
        cash("2800")
    );
    assert_eq!(f.core.metrics().fills, 2);
    assert_eq!(
        EconomicCore::from_state_json(&f.core.to_state_json())
            .unwrap()
            .semantic_digest(),
        f.core.semantic_digest()
    );
    println!("B3 one account USDt=2800 BTC=31 ETH=2 fills=2 duplicate venue/trade ids scoped per instrument; Journal replay equal");
}

#[test]
fn native_rejections_without_order_ids_do_not_share_an_index() {
    let mut f=fixture();
    let opening=f.core.to_state_json();
    for slot in [31,32] {
        let order=place(&mut f,slot,Side::Buy,"1");
        let mut report=fill_report(&f,&order,VenueReportKind::Rejected,"0","0","0","unused");
        report.venue_order_id.clear();
        report.native_trade_id=None;
        f.core.apply_report(&report,&f.logical,&f.mono).unwrap();
        let installed=f.core.order(&order.logical_order_id).unwrap();
        assert_eq!(installed.state,OrderState::Rejected);
        assert_eq!(installed.venue_order_id,None);
        assert!(installed.reserved_cash.is_zero());
    }
    assert!(f.core.venue_index.is_empty());
    let replayed=EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let mut journal=EconomicCore::from_state_json(&opening).unwrap();
    journal.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(journal.semantic_digest(),replayed.semantic_digest());
}

#[test]
fn projected_position_holds_partial_unknown_and_terminal_unreported_units() {
    let mut f=fixture();
    let btc=f.core.config.descriptor.instrument.clone();
    let eth=InstrumentId::new("ETHUSDT").unwrap();
    f.core.install_spot_instrument(eth.clone(),AssetId::new("ETH").unwrap()).unwrap();
    let other=StrategyId::new("unrelated").unwrap();
    f.core.allocate(&other,&f.core.config.quote.clone(),cash("20")).unwrap();
    let view_strategy=f.strategy.clone();
    let check=|core:&EconomicCore,settled:&str,projected:&str|assert_eq!(
        core.strategy_position(&view_strategy,&btc),Some((cash(settled),Some(cash(projected)))));
    check(&f.core,"1","1");
    let buy=place(&mut f,0,Side::Buy,"1");
    check(&f.core,"1","2");
    let sell=place(&mut f,1,Side::Sell,"0.2");
    check(&f.core,"1","1.8");
    assert_eq!(f.core.strategy_position(&f.strategy,&eth),Some((Cash::ZERO,Some(Cash::ZERO))));
    assert_eq!(f.core.strategy_position(&other,&btc),Some((Cash::ZERO,Some(Cash::ZERO))));
    let mut partial=fill_report(&f,&buy,VenueReportKind::PartiallyFilled,"0.4","100","0","first");
    f.core.apply_report(&partial,&f.logical,&f.mono).unwrap();
    check(&f.core,"1.4","1.8");
    let mut unknown=canceled(&partial);
    unknown.kind=VenueReportKind::Unknown;
    f.core.apply_report(&unknown,&f.logical,&f.mono).unwrap();
    check(&f.core,"1.4","1.8");
    let mut terminal=canceled(&partial);
    terminal.qty=Qty::parse("0.7").unwrap();
    f.core.apply_report(&terminal,&f.logical,&f.mono).unwrap();
    check(&f.core,"1.4","1.5");
    f.core=EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    check(&f.core,"1.4","1.5");
    partial.native_trade_id=Some("late-identified".into());
    partial.qty=Qty::parse("0.3").unwrap();
    f.core.apply_report(&partial,&f.logical,&f.mono).unwrap();
    f.core.apply_report(&partial,&f.logical,&f.mono).unwrap();
    check(&f.core,"1.7","1.5");
    let cancel=canceled(&fill_report(&f,&sell,VenueReportKind::Filled,"0","100","0","unused"));
    f.core.apply_report(&cancel,&f.logical,&f.mono).unwrap();
    check(&f.core,"1.7","1.7");
}

#[test]
fn delayed_position_target_cannot_create_the_same_obligation_twice() {
    let mut f = fixture();
    let symbol = f.core.config.descriptor.instrument.clone();
    let expected = f.core.strategy_position(&f.strategy, &symbol).unwrap().1.unwrap();
    let mut first = make_proposal(&f, 0, Side::Buy, "100", "1");
    first.position_guard = Some((symbol.clone(), expected));
    let mut delayed = make_proposal(&f, 1, Side::Buy, "100", "1");
    delayed.position_guard = first.position_guard.clone();
    let original_digest = delayed.payload_digest();
    let roundtrip = DecisionProposal::from_json(&delayed.to_json()).unwrap();
    assert_eq!(roundtrip.payload_digest(),original_digest);
    assert_eq!(f.core.admit(&first,&f.logical,&f.mono,None).unwrap().order_refs.len(),1);
    let result = f.core.admit(&roundtrip,&f.logical,&f.mono,None).unwrap();
    assert!(matches!(result.disposition,Disposition::Rejected {ref code} if code=="TARGET_POSITION_CHANGED"));
    assert_eq!(f.core.metrics().open_orders,1);
    let after = f.core.strategy_position(&f.strategy,&symbol).unwrap().1.unwrap();
    assert_eq!(after,expected.checked_add(cash("1")).unwrap());
    delayed.position_guard = Some((symbol,after));
    assert_ne!(delayed.payload_digest(),original_digest);
}
