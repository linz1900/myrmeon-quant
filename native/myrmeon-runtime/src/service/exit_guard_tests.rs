fn protected_sell(rt: &mut Runtime, slot: u32, quantity: &str, leg: &str) -> ApprovedOrderRef {
    try_protected_sell(rt, slot, quantity, leg).unwrap()
}
fn try_protected_sell(
    rt: &mut Runtime,
    slot: u32,
    quantity: &str,
    leg: &str,
) -> Result<ApprovedOrderRef> {
    try_leased_sell(rt, slot, quantity, leg, None)
}
fn try_leased_sell(rt: &mut Runtime, slot: u32, quantity: &str, leg: &str, lease: Option<(u64,Digest)>) -> Result<ApprovedOrderRef> {
    let mut p = binance_limit(rt, slot, Side::Sell, quantity, false);
    let instrument = InstrumentId::new(&rt.config.instrument).unwrap();
    p.position_guard = Some((instrument.clone(), Cash::parse(quantity).unwrap()));
    p.actions = vec![Action::PlaceIoc {
        venue: VenueId::new(&rt.config.venue_name).unwrap(),
        instrument,
        product: Product::Spot,
        side: Side::Sell,
        price: Price::parse("100").unwrap(),
        qty: Qty::parse(quantity).unwrap(),
    }];
    let marker = Json::str(leg);
    assert_eq!(exit_guard::validate_route(&marker,&p,true,false),Err("PROTECTION_REQUIRES_CONTINUOUS_CONTRACT"));
    assert_eq!(exit_guard::validate_route(&marker,&p,false,true),Err("PROTECTION_INTERVAL_BUY_ONLY"));
    assert_eq!(exit_guard::validate_route(&marker,&p,false,false),Ok(()));
    assert_eq!(exit_guard::validate_route(&Json::str("BAD"),&p,false,false),Err("PROTECTION_GUARD_MISMATCH"));
    let first = admit_exit(rt, &p);
    assert_eq!(
        first.receipt.disposition,
        Disposition::Accepted,
        "{:?}",
        first.receipt
    );
    let order = first.submission_refs()[0].clone();
    let now = rt.authority.now();
    let time = rt.visible_time(&now, None);
    if let Err(e) = exit_guard::queue(rt, &p, &order, &marker, None, lease, &time, &now) {
        exit_guard::seal(rt, order.logical_order_id, &now);
        return Err(e);
    }
    Ok(order)
}

#[test]
fn operator_guard_rechecks_worker_and_lease_after_journal_ack() {
    for case in ["valid","replaced","missing","new_worker","late_lease"] {
        let mut sim = Sim::product_fixture(Product::Spot,false,
            Some((Cash::parse("1").unwrap(),Cash::parse("90").unwrap())),true);
        let hash = Digest::of(b"test-lease");
        // Production binds the Worker lease before it can propose a sale.
        // A lease installed only after the reservation must not revive it.
        let owner = binance_limit(&sim.rt, 0, Side::Sell, "1", false).strategy_instance;
        sim.rt.worker_by_strategy.insert(owner.clone(), 42);
        let bind = |rt: &Runtime| rt.gateway.bind_capital_lease(
            &owner, hash, crate::jsonutil::now_ns() + 5_000_000_000, None,
        );
        if case != "late_lease" { bind(&sim.rt); }
        let order = try_leased_sell(&mut sim.rt,0,"1","TAKE",Some((42,hash))).unwrap();
        if case == "late_lease" { bind(&sim.rt); }
        if case == "new_worker" { sim.rt.worker_by_strategy.insert(owner.clone(), 43); }
        flush_core_events(&mut sim.rt);
        exit_guard::release_with(&mut sim.rt, |_,_,_|Some(hash));
        assert_eq!(sim.rt.gateway.attempted_count(),0);
        if case=="missing" {
            sim.ack();
        } else {
            let held=std::mem::take(&mut sim.rt.protection.guards);
            sim.ack();
            sim.rt.protection.guards=held;
            exit_guard::release_with(&mut sim.rt,|_,_,_|Some(if case=="replaced"{Digest::of(b"new")}else{hash}));
        }
        exit_guard::release(&mut sim.rt);
        if case=="valid" {
            assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),"simulated-placement");
            assert_eq!(sim.rt.gateway.attempted_count(),1);
        } else {
            assert_eq!(sim.rt.gateway.attempted_count(),0,"{case}");
            assert!(!sim.rt.core().order_obligation_open(sim.rt.core().order(&order.logical_order_id).unwrap()),"{case}");
        }
    }
}
#[test]
fn operator_protect_guard_waits_for_durable_projection_before_sending() {
    let mut sim = Sim::product_fixture(
        Product::Spot,
        false,
        Some((Cash::parse("1").unwrap(), Cash::parse("90").unwrap())),
        true,
    );
    let order = protected_sell(&mut sim.rt, 0, "1", "TAKE");
    flush_core_events(&mut sim.rt);
    exit_guard::release(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    sim.ack();
    assert_eq!(
        sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
        "simulated-placement"
    );
    exit_guard::release(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 1);
    assert!(sim
        .rt
        .protection
        .guards
        .active
        .contains_key(&order.logical_order_id));
}

#[test]
fn operator_ouo_partial_then_opposite_child_uses_reconciled_remainder() {
    partial_sibling("OUO");
}

#[test]
fn operator_oco_partial_then_opposite_child_sealed_unsent() {
    partial_sibling("OCO");
}

fn partial_sibling(mode: &str) {
    let mut sim = Sim::product_fixture(
        Product::Spot,
        false,
        Some((Cash::parse("1").unwrap(), Cash::parse("90").unwrap())),
        false,
    );
    let risk = sim.rt.config.execution_risk.take().unwrap();
    sim.rt.config.execution_risk = Some(risk.set("protection_link", Json::str(mode)));
    assert!(protection::watching(&sim.rt.config).is_ok());
    let order = protected_sell(&mut sim.rt, 0, "1", "TAKE");
    // Simulate recovery after the original handoff. No fresh queue may be reconstructed.
    sim.rt.protection.guards = Default::default();
    exit_guard::restore(&mut sim.rt).unwrap();
    let ack = accept_order(&mut sim.rt, &order);
    let part = Qty::parse("0.4").unwrap();
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: part,
            native_trade_id: Some("partial-sale".into()),
            gross_quote: None,
            ..ack.clone()
        },
    );
    flush_core_events(&mut sim.rt);
    sim.ack();
    assert!(sim
        .rt
        .protection
        .guards
        .active
        .contains_key(&order.logical_order_id));
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Canceled,
            qty: part,
            ..ack
        },
    );
    flush_core_events(&mut sim.rt);
    assert!(sim.rt.protection.guards.active.is_empty());
    if mode == "OCO" {
        assert!(try_protected_sell(&mut sim.rt, 1, "0.6", "STOP").is_err());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        assert!(sim.rt.core().active_orders().next().is_none());
        let next = protected_sell(&mut sim.rt, 2, "0.6", "TAKE");
        assert_eq!(next.qty, Qty::parse("0.6").unwrap());
        return;
    }
    let next = protected_sell(&mut sim.rt, 1, "0.6", "STOP");
    let k = sim
        .rt
        .protection
        .guards
        .active
        .get(&next.logical_order_id)
        .unwrap();
    let snap = sim
        .rt
        .core()
        .risk_record(k)
        .unwrap()
        .get("value")
        .unwrap()
        .get("snapshot")
        .unwrap();
    assert_eq!(snap.str_field("take"), Ok("0.4"));
    assert_eq!(snap.get("pending").unwrap().str_field("sent"), Ok("0.6"));
    assert_eq!(snap.get("pending").unwrap().bool_field("stop"), Ok(true));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}
