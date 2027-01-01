use super::*;

fn partial_desk() -> Sim {
    let mut sim = Sim::fixture(false, None, true);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.config.fee_bps = Bps(100);
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.gateway.authorize_strategy("desk-tickets");
    sim
}

#[test]
fn r6_only_the_verified_partial_reopens_after_durability_and_needs_cancel_authority() {
    let mut sim = partial_desk();
    let rt = &mut sim.rt;
    let a = manual_fixture_order(rt, 1, CLAIM, Side::Buy, "5");
    let ack = accept_identified(rt, &a, EXIT_CLAIM_HASH);
    let b = manual_fixture_order(rt, 2, CLAIM, Side::Buy, "5");
    accept_identified(rt, &b, &format!("0x{:064x}", 88));
    flush_core_events(rt);
    sim.ack();
    let rt = &mut sim.rt;
    rt.restore.personal_review_ready = true;
    rt.economic_restore_complete = false;
    rt.restore.held_orders = [&a, &b].map(|r| r.client_order_id.as_str().to_owned()).into();
    let status = |rt: &Runtime| personal_gateway::status(rt, "manual-fixture-1").unwrap();
    let fill = VenueReport {
        kind: VenueReportKind::PartiallyFilled, qty: Qty::parse("2").unwrap(),
        fee: Cash::parse("0.0016").unwrap(), gross_quote: Some(Cash::parse("1").unwrap()),
        native_trade_id: Some(format!("137:0x{:064x}:0", 187)), ..ack.clone()
    };
    apply_sale_report(rt, fill.clone());
    apply_sale_report(rt, ack);
    flush_core_events(rt);
    let proof = |row: VenueReport| recovery::PartialOpen {
        id: a.logical_order_id, cumulative: fill.qty, fills: vec![row],
    };
    let held = |rt: &Runtime| {
        let view = status(rt);
        assert_eq!(view.str_field("state"), Ok("UNKNOWN"));
        assert!(view.get("actions").unwrap().as_array().unwrap().is_empty());
    };
    held(rt);
    let before = rt.core().order(&a.logical_order_id).unwrap().clone();
    assert_eq!(before.fills.len(), 1);
    assert!(before.reserved_cash.is_positive());
    recovery_review::observed_partial(rt, proof(fill.clone()));
    held(rt);
    sim.ack();
    let rt = &mut sim.rt;
    recovery_review::poll(rt);
    let view = status(rt);
    assert_eq!(view.str_field("state"), Ok("PARTIALLY_FILLED"));
    assert_eq!(view.get("actions"), Some(&Json::array(vec![Json::str("CANCEL")])));
    assert!(rt.restore.held_orders.contains(b.client_order_id.as_str()));
    assert_eq!(rt.core().order(&a.logical_order_id), Some(&before));
    rt.restore.held_orders.insert(a.client_order_id.as_str().to_owned());
    for bad in [
        VenueReport { fee: Cash::ZERO, ..fill.clone() },
        VenueReport { venue_order_id: format!("0x{:064x}", 88), ..fill.clone() },
        VenueReport { client_order_id: b.client_order_id.as_str().into(), ..fill.clone() },
        VenueReport { native_trade_id: Some("different".into()), ..fill.clone() },
    ] {
        recovery_review::observed_partial(rt, proof(bad));
        held(rt);
    }
    rt.stopped = true;
    recovery_review::observed_partial(rt, proof(fill.clone()));
    let view = status(rt);
    assert_eq!(view.str_field("state"), Ok("PARTIALLY_FILLED"));
    assert!(view.get("actions").unwrap().as_array().unwrap().is_empty());
    assert_eq!(rt.gateway.attempted_count(), 0);
    assert_eq!(rt.core().order(&a.logical_order_id), Some(&before));
}

#[test]
fn r6_partial_state_correction_requires_its_own_durable_ack() {
    use myrmeon_core::{event::DomainEventType, oms::OrderState};
    for legacy_ack in [false, true] {
        let mut sim = partial_desk();
        let rt = &mut sim.rt;
        let ticket = manual_fixture_order(rt, 1, CLAIM, Side::Buy, "5");
        let id = ticket.logical_order_id;
        let ack = accept_identified(rt, &ticket, EXIT_CLAIM_HASH);
        let fill = VenueReport {
            kind: VenueReportKind::PartiallyFilled, qty: Qty::parse("2").unwrap(),
            gross_quote: Some(Cash::parse("1").unwrap()), fee: Cash::parse("0.0016").unwrap(),
            native_trade_id: Some(format!("137:0x{:064x}:0", 188)), ..ack.clone()
        };
        apply_sale_report(rt, fill.clone());
        let partial = rt.core().order(&id).unwrap().clone();
        apply_sale_report(rt, VenueReport {
            kind: VenueReportKind::Unknown, price: Price::ZERO, provenance: "observation-gap".into(),
            ..ack.clone()
        });
        if legacy_ack {
            apply_sale_report(rt, VenueReport { provenance: "recovery-native-open".into(), ..ack });
        }
        assert_eq!(rt.core().order(&id).unwrap().state,
            if legacy_ack { OrderState::Acked } else { OrderState::Unknown });
        flush_core_events(rt);
        sim.ack();
        let rt = &mut sim.rt;
        rt.restore.personal_review_ready = true;
        rt.economic_restore_complete = false;
        rt.restore.held_orders.insert(ticket.client_order_id.as_str().to_owned());
        let proof = || recovery::PartialOpen { id, cumulative: fill.qty, fills: vec![fill.clone()] };
        let before = rt.journal.durable_prefix();
        recovery_review::observed_partial(rt, proof());
        assert_eq!(rt.core().order(&id), Some(&partial));
        recovery_review::poll(rt);
        assert_eq!(rt.journal.durable_prefix(), before);
        assert!(order_isolation::retained(rt, ticket.client_order_id.as_str()));
        let events = sim.ack_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, DomainEventType::OrderAcknowledged);
        let rt = &mut sim.rt;
        recovery_review::poll(rt);
        assert!(!order_isolation::retained(rt, ticket.client_order_id.as_str()));
        recovery_review::observed_partial(rt, proof());
        assert_eq!(rt.core().seq(), before + 1);
        assert_eq!(rt.core().order(&id), Some(&partial));
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn r6_usdm_partial_requires_current_matching_reverse_open() {
    let mut sim = Sim::product_fixture(Product::Perpetual, true, None, true);
    let rt = &mut sim.rt;
    rt.config.fixed_usdm_books = true;
    rt.config.opening_book = Some(OpeningBook::Static(strategy_of(&rt.config)));
    let mut core = configured_core(&rt.config, &rt.timeline).unwrap();
    install_opening_state(&rt.config, &mut core).unwrap();
    rt.domains.replace_core(&rt.risk_domain, core).unwrap();
    await_match(rt);
    let place = binance_limit(rt, 0, Side::Buy, "1", false);
    let admission = admit_exit(rt, &place);
    let ticket = &admission.submission_refs()[0];
    let ack = accept_order(rt, ticket);
    let fill = VenueReport {
        kind: VenueReportKind::PartiallyFilled, qty: Qty::parse("0.4").unwrap(),
        native_trade_id: Some("103".into()), ..ack.clone()
    };
    apply_sale_report(rt, fill.clone());
    flush_core_events(rt);
    sim.ack();
    let rt = &mut sim.rt;
    let order = rt.core().order(&ticket.logical_order_id).unwrap().clone();
    let row = Json::parse(r#"{"symbol":"BTCUSDT","price":"100","origQty":"1","side":"BUY",
        "type":"LIMIT","timeInForce":"GTC","executedQty":"0.4","status":"PARTIALLY_FILLED",
        "positionSide":"BOTH","closePosition":false,"reduceOnly":false}"#).unwrap()
        .set("clientOrderId", Json::str(&ack.client_order_id))
        .set("orderId", Json::int(ack.venue_order_id.parse().unwrap()));
    let snapshot = |rows| Snapshot::r6_usdm_cut(rows);
    let install = |rt: &mut Runtime, cut: Snapshot| {
        assert_eq!(cut.compare_binance_holds(rt.core()), Ok(None));
        protection::init(rt, Some(Box::new(move |_| Ok(cut.clone())))).unwrap();
        await_match(rt);
    };
    let bad = snapshot(vec![row.clone().set("executedQty", Json::str("0.3"))]);
    assert_ne!(bad.compare_binance_holds(rt.core()), Ok(None));
    assert!(!crate::binance::retained::Proof::capture(&bad, rt.core()).confirms_open(&order));
    install(rt, snapshot(vec![]));
    assert!(!rt.protection.reverse_open(rt, &order));
    rt.restore.personal_review_ready = true;
    rt.economic_restore_complete = false;
    rt.restore.held_orders.insert(ack.client_order_id.clone());
    recovery_review::observed_partial(rt, recovery::PartialOpen {
        id: order.id, cumulative: fill.qty, fills: vec![fill],
    });
    assert!(rt.restore.held_orders.contains(&ack.client_order_id));
    install(rt, snapshot(vec![row.clone()]));
    assert!(rt.protection.reverse_open(rt, &order));
    rt.restore.epoch += 1;
    assert!(!rt.protection.reverse_open(rt, &order));
    recovery_review::poll(rt);
    assert!(rt.restore.held_orders.contains(&ack.client_order_id));
    install(rt, snapshot(vec![row]));
    recovery_review::poll(rt);
    assert!(!rt.restore.held_orders.contains(&ack.client_order_id));
    assert_eq!(rt.core().order(&order.id), Some(&order));
    assert_eq!(rt.gateway.attempted_count(), 0);
}
