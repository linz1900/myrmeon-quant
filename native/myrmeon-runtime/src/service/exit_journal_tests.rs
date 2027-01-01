#[test]
fn operator_exit_group_survives_partial_unknown_and_split_journal() {
    let mut sim = Sim::opening(
        true,
        Some((Cash::parse("10").unwrap(), Cash::parse("4").unwrap())),
    );
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    sim.ack();
    await_match(&mut sim.rt);
    flush_core_events(&mut sim.rt);
    let opening = sim.rt.core().to_state_json();
    let sell = resting_claim(&sim.rt, 0, Side::Sell);
    let first = admit_exit(&mut sim.rt, &sell);
    let accepted = accept_identified(&mut sim.rt, &first.receipt.order_refs[0], EXIT_CLAIM_HASH);
    let four = Qty::parse("4").unwrap();
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: four,
            native_trade_id: Some("held-fill".into()),
            gross_quote: Some(Cash::parse("2").unwrap()),
            ..accepted.clone()
        },
    );
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Unknown,
            ..accepted.clone()
        },
    );
    exit_journal::sync(&mut sim.rt).unwrap();
    let snap = |c: &EconomicCore| {
        c.risk_record(exit_journal::KEY)
            .unwrap()
            .get("value")
            .unwrap()
            .get("snapshot")
            .unwrap()
            .clone()
    };
    let current = snap(sim.rt.core());
    assert_eq!(current.str_field("stop"), Ok("4"));
    assert_ne!(current.get("pending"), Some(&Json::Null));
    let events = sim.rt.core_mut().drain_events();
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&events).unwrap();
    assert_eq!(snap(&recovered), current);
    let mut restarted = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    let mono = sim.rt.authority.now();
    let time = sim.rt.visible_time(&mono, None);
    let cursor = restarted.seq();
    let unchanged = |_: &StrategyId| -> () { panic!("unchanged exit projection must not revoke pending placements") };
    exit_journal::reconcile(&mut restarted, &time, &mono, unchanged).unwrap();
    assert_eq!(cursor, restarted.seq());
    assert_eq!(snap(&restarted), current);
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Canceled,
            qty: four,
            ..accepted
        },
    );
    // Simulate durable economic reports with the projection tail missing.
    restarted
        .replay_events(&sim.rt.core_mut().drain_events())
        .unwrap();
    let fenced = std::cell::Cell::new(false);
    exit_journal::reconcile(&mut restarted, &time, &mono, |owner| { assert_eq!(owner, &strategy_of(&sim.rt.config)); fenced.set(true) }).unwrap();
    assert!(fenced.get());
    assert_eq!(snap(&restarted).str_field("stop"), Ok("4"));
    assert_eq!(snap(&restarted).get("pending"), Some(&Json::Null));
    let final_cursor = restarted.seq();
    exit_journal::reconcile(&mut restarted, &time, &mono, unchanged).unwrap();
    assert_eq!(restarted.seq(), final_cursor);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}
