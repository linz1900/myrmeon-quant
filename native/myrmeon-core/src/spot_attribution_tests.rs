// Two indistinguishable local attempts plus an outside order. The native
// placement responses are withheld until after the first account cut.
use super::*;

#[path = "spot_origin_tests.rs"]
mod recovery;

fn setup() -> (
    Fixture,
    Vec<VenueReport>,
    Vec<Json>,
    EconomicCore,
    Vec<DomainEvent>,
) {
    let (mut f, reports, rows, opening) = placements();
    let mut journal = f.core.drain_events();
    journal.push(register(&mut f, 41, 50));
    f.core.set_stream_epoch(2);
    (f, reports, rows, opening, journal)
}

fn placements() -> (Fixture, Vec<VenueReport>, Vec<Json>, EconomicCore) {
    let mut f = lane();
    let opening = f.core.clone();
    let desk = ticket(&mut f, "unmapped-desk");
    let mut proposal = make_proposal(&f, 6, Side::Buy, "100", "1");
    proposal.actions = vec![Action::PlaceNative {
        venue: desk.venue.clone(),
        instrument: desk.instrument.clone(),
        product: Product::Spot,
        side: Side::Buy,
        price: desk.price,
        qty: desk.qty,
        total_pusd: None,
        reduce_only: false,
        native_order: desk.native_order.clone().unwrap(),
    }];
    let strategy = f
        .core
        .admit(&proposal, &f.logical, &f.mono, Some(desk.price))
        .unwrap()
        .order_refs[0]
        .clone();
    assert_ne!(strategy.strategy_instance, desk.strategy_instance);
    recorded_pair(f, opening, desk, strategy)
}

fn recorded_pair(
    mut f: Fixture,
    opening: EconomicCore,
    desk: ApprovedOrderRef,
    strategy: ApprovedOrderRef,
) -> (Fixture, Vec<VenueReport>, Vec<Json>, EconomicCore) {
    let mut reports = Vec::new();
    let mut rows = Vec::new();
    for (index, order) in [&desk, &strategy].into_iter().enumerate() {
        let start = transport_start(&f, order, 2 * index as u64 + 1);
        let mut sent = start.clone();
        sent.writer_sequence += 1;
        sent.kind = crate::event::TransportKind::HandedOff;
        for fact in [start, sent] {
            f.core
                .install_transport_fact(&fact, &f.logical, &f.mono)
                .unwrap();
        }
        let id = 9101 + index as i64;
        let mut ack = fill_report(
            &f,
            order,
            VenueReportKind::Accepted,
            "0",
            "100",
            "0",
            "unused",
        );
        ack.venue = order.venue.clone();
        ack.native_trade_id = None;
        ack.venue_order_id = id.to_string();
        ack.provenance = crate::oms::CONTROLLED_SPOT_PLACEMENT.into();
        ack.time.ticks_ns = 8_000_000;
        reports.push(ack);
        rows.push(inventory_bid(id, order));
    }
    rows.push(inventory_bid(9999, &strategy)); // Same alias, distinct native bid.
    (f, reports, rows, opening)
}

fn denied(f: &mut Fixture, scan: &SpotInventoryScan, receipts: &[VenueReport]) {
    let digest = f.core.semantic_digest();
    assert!(f
        .core
        .reconcile_spot_placements(scan, receipts, &f.logical, &f.mono)
        .is_err());
    assert!(f.core.drain_events().is_empty());
    assert_eq!(f.core.semantic_digest(), digest);
}

#[test]
fn rc3_placement_requires_the_installed_direct_response_not_a_query_or_alias() {
    let (mut f, acks, rows, _, _) = setup();
    f.core
        .observe_spot_inventory(&cut(10, &rows), &f.logical, &f.mono)
        .unwrap();
    f.core.drain_events();
    let scan = cut(11, &rows);
    denied(&mut f, &scan, &acks[..1]);
    let mut query = acks[0].clone();
    query.provenance = "binance:order".into();
    f.core.apply_report(&query, &f.logical, &f.mono).unwrap();
    f.core.drain_events();
    denied(&mut f, &scan, &[query]);
    denied(&mut f, &scan, &acks[..1]);
    held(&f.core, 3, "500.5");
}

#[test]
fn rc3_placement_batch_requires_two_exact_receipts_and_two_complete_cuts() {
    let (mut f, acks, rows, mut replay, mut events) = setup();
    let (mut incomplete, _, _, _, _) = setup();
    let mut first = cut(10, &rows);
    first.after = None;
    incomplete
        .core
        .observe_spot_inventory(&first, &incomplete.logical, &incomplete.mono)
        .unwrap();
    f.core
        .observe_spot_inventory(&cut(10, &rows), &f.logical, &f.mono)
        .unwrap();
    for state in [&mut f, &mut incomplete] {
        for ack in &acks {
            state
                .core
                .apply_report(ack, &state.logical, &state.mono)
                .unwrap();
        }
    }
    events.extend(f.core.drain_events());
    incomplete.core.drain_events();
    let scan = cut(11, &rows);
    denied(&mut incomplete, &scan, &acks);
    denied(&mut f, &scan, &[]);
    denied(&mut f, &scan, &acks[..1]);
    denied(&mut f, &scan, &[acks[0].clone(), acks[0].clone()]);
    let mut damaged = cut(11, &rows);
    damaged.after = None;
    denied(&mut f, &damaged, &acks);
    denied(&mut f, &cut(11, &rows[1..]), &acks);
    let mut different = rows.clone();
    different[0] = different[0]
        .clone()
        .set("clientOrderId", Json::str(&acks[1].client_order_id));
    denied(&mut f, &cut(11, &different), &acks);
    for i in 0..4 {
        let mut bad = acks.clone();
        match i {
            0 => bad[0].price = Price::parse("99").unwrap(),
            1 => bad[0].account = AccountId::new("other").unwrap(),
            2 => bad[0].time.ticks_ns += 1,
            _ => bad[1].venue_order_id = "9999".into(),
        }
        denied(&mut f, &scan, &bad);
    }
    held(&f.core, 3, "500.5");
    assert!(f
        .core
        .reconcile_spot_placements(&scan, &acks, &f.logical, &f.mono)
        .unwrap());
    held(&f.core, 1, "300.3");
    events.extend(f.core.drain_events());
    replay.replay_events(&events).unwrap();
    replay.set_stream_epoch(2);
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn rc3_placement_partially_filled_order_requires_the_original_booked_trade() {
    let (mut f, acks, mut rows, mut replay, mut events) = setup();
    rows[1] = rows[1]
        .clone()
        .set("executedQty", Json::str("0.2"))
        .set("status", Json::str("PARTIALLY_FILLED"))
        .set("updateTime", Json::int(9));
    let partial = |t| {
        let mut scan = cut(t, &rows);
        scan.wallet = scan.wallet.set("balances", Json::parse(r#"[{"asset":"BTC","free":"5.2","locked":"0"},{"asset":"USDT","free":"9699.98","locked":"280"}]"#).unwrap());
        scan.after = Some(scan.wallet.clone());
        scan
    };
    f.core
        .observe_spot_inventory(&partial(10), &f.logical, &f.mono)
        .unwrap();
    f.core.apply_report(&acks[1], &f.logical, &f.mono).unwrap();
    events.extend(f.core.drain_events());
    denied(&mut f, &partial(11), &acks[1..]);
    let mut fill = acks[1].clone();
    fill.kind = VenueReportKind::PartiallyFilled;
    fill.native_trade_id = Some("45".into());
    fill.qty = Qty::parse("0.2").unwrap();
    fill.fee = Cash::parse("0.02").unwrap();
    fill.provenance = "binance:myTrades:trade-time".into();
    fill.time.ticks_ns = 9_000_000;
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    events.extend(f.core.drain_events());
    let booked = f.core.ledger.to_state_json();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    events.extend(f.core.drain_events());
    assert!(f
        .core
        .reconcile_spot_placements(&partial(11), &acks[1..], &f.logical, &f.mono)
        .unwrap());
    events.extend(f.core.drain_events());
    replay.replay_events(&events).unwrap();
    replay.set_stream_epoch(2);
    let restored =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    for state in [&f.core, &replay, &restored] {
        assert_eq!(state.ledger.to_state_json(), booked);
        assert_eq!(state.metrics().fills, 1);
        assert_eq!(state.external_order_obligations().len(), 2);
        let resource = cut_resource(state.last_spot_inventory().unwrap(), "USDT");
        assert_eq!(resource.str_field("local_reserved"), Ok("180.18"));
        assert_eq!(resource.str_field("effective_hold"), Ok("380.38"));
        assert_eq!(resource.get("usable"), Some(&Json::Null));
    }
}

fn cut(t: i64, rows: &[Json]) -> SpotInventoryScan {
    let mut scan = inventory_scan(t, rows.to_vec());
    scan.wallet = scan.wallet.set("makerCommission",Json::int(10))
        .set("balances",Json::parse(r#"[{"asset":"BTC","free":"5","locked":"0"},{"asset":"USDT","free":"9700","locked":"300"}]"#).unwrap());
    scan.after = Some(scan.wallet.clone());
    scan
}

fn held(core: &EconomicCore, count: usize, expected: &str) {
    let projection = core.last_spot_inventory().unwrap();
    assert_eq!(core.external_order_obligations().len(), count);
    assert_eq!(projection.bool_field("history_proven"), Ok(false));
    let usdt = cut_resource(projection, "USDT");
    assert_eq!(usdt.str_field("effective_hold"), Ok(expected));
    assert_eq!(usdt.str_field("local_reserved"), Ok("200.2"));
    assert_eq!(usdt.str_field("lock_overlap"), Ok("300"));
}

#[test]
fn rc3_placement_proof_moves_only_the_matching_hold_and_replays_once() {
    let (mut f, acks, rows, mut replay, mut journal) = setup();
    let balances = f.core.ledger.to_state_json();
    assert!(f
        .core
        .observe_spot_inventory(&cut(10, &rows), &f.logical, &f.mono)
        .unwrap());
    journal.extend(f.core.drain_events());
    held(&f.core, 3, "500.5");
    for (i, ack) in acks.iter().enumerate() {
        let scan = cut(11 + i as i64, &rows);
        f.core.apply_report(ack, &f.logical, &f.mono).unwrap();
        journal.extend(f.core.drain_events());
        let proof = std::slice::from_ref(ack);
        assert!(f
            .core
            .observe_spot_inventory(&scan, &f.logical, &f.mono)
            .is_err());
        let mut before =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        assert!(f
            .core
            .reconcile_spot_placements(&scan, proof, &f.logical, &f.mono)
            .unwrap());
        let [event]: [DomainEvent; 1] = f.core.drain_events().try_into().unwrap();
        assert_eq!(event.event_type, DomainEventType::RecoveryObserved);
        assert_eq!(
            event.payload.str_field("schema"),
            Ok("myrmeon-spot-attribution/1")
        );
        let mut downgrade = event.clone();
        let Json::Object(fields) = &mut downgrade.payload else {
            unreachable!()
        };
        assert!(fields.remove("carry_rule").is_some());
        downgrade.payload_digest = Digest::of_json(&downgrade.payload);
        downgrade.event_id = downgrade.compute_event_id();
        let original = before.semantic_digest();
        assert!(before.replay_event(&downgrade).is_err());
        assert_eq!(before.semantic_digest(), original);
        let mut forged = event.clone();
        forged.payload = forged.payload.set(
            "placement_receipts",
            Json::array(vec![acks[1 - i].to_json()]),
        );
        forged.payload_digest = Digest::of_json(&forged.payload);
        forged.event_id = forged.compute_event_id();
        let old = before.semantic_digest();
        assert!(before.replay_event(&forged).is_err());
        assert_eq!(old, before.semantic_digest());
        before.replay_event(&event).unwrap();
        assert_eq!(before.semantic_digest(), f.core.semantic_digest());
        journal.push(event.clone());
        // Simulate loss after the commit and before the acknowledgement.
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        f.core.set_stream_epoch(3 + i as u64);
        assert!(!f
            .core
            .reconcile_spot_placements(&scan, proof, &f.logical, &f.mono)
            .unwrap());
        assert!(f.core.drain_events().is_empty());
        assert_eq!(f.core.ledger.to_state_json(), balances);
        held(&f.core, 2 - i, if i == 0 { "400.4" } else { "300.3" });
        assert_eq!(
            f.core
                .last_spot_inventory()
                .unwrap()
                .get("matched_local_orders")
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            i + 1
        );
    }
    replay.replay_events(&journal).unwrap();
    replay.set_stream_epoch(4);
    let strategy_id = replay
        .order_by_client_id(&acks[1].client_order_id)
        .unwrap()
        .id;
    assert!(replay.cancel_tail_uncertain(&strategy_id));
    assert!(f.core.cancel_tail_uncertain(&strategy_id));
    assert_eq!(
        cut_resource(replay.last_spot_inventory().unwrap(), "USDT").get("usable"),
        Some(&Json::Null)
    );
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    assert_eq!(replay.metrics().fills, 0);
    let outside = replay.external_order_obligations().next().unwrap();
    assert_eq!(
        outside.get("native_key").unwrap().str_field("native_id"),
        Ok("9999")
    );
    assert!(f
        .core
        .observe_spot_inventory(&cut(13, &rows), &f.logical, &f.mono)
        .unwrap());
    held(&f.core, 1, "300.3");
    assert_eq!(f.core.ledger.to_state_json(), balances);
}
