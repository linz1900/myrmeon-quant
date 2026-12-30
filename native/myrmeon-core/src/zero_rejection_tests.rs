use crate::oms::{BINANCE_VERIFIED_ALGO_REJECTION, BINANCE_VERIFIED_ZERO_REJECTION};

fn zero_rejection(f: &Fixture, order: &ApprovedOrderRef, algo: bool) -> VenueReport {
    let mut proof = evidence(f, order, Kind::Rejected, "0", "0", None);
    proof.price = Price::ZERO;
    proof.provenance = if algo {
        proof.venue_order_id = "algo:9101".into();
        BINANCE_VERIFIED_ALGO_REJECTION.into()
    } else {
        BINANCE_VERIFIED_ZERO_REJECTION.into()
    };
    proof
}

fn rejectable(
    product: Product,
    algo: bool,
    prior: &str,
) -> (Fixture, ApprovedOrderRef, VenueReport) {
    let mut f = fixture_with_inventory(Mode::LiveControlled, "binance", product, false);
    let opening = f.core.to_state_json();
    let price = Price::parse("100").unwrap();
    let mut proposal = make_proposal(&f, 0, Side::Buy, "100", "2");
    proposal.actions = vec![Action::PlaceNative {
        venue: f.core.config.descriptor.venue.clone(),
        instrument: f.core.config.descriptor.instrument.clone(),
        product,
        side: Side::Buy,
        price,
        qty: Qty::parse("2").unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: crate::native_order::NativeOrder {
            order_type: if algo { "STOP" } else { "LIMIT" }.into(),
            trigger_price: algo.then(|| Price::parse("105").unwrap()),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    let receipt = f
        .core
        .admit(&proposal, &f.logical, &f.mono, Some(price))
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let order = receipt.order_refs[0].clone();
    let proof = zero_rejection(&f, &order, algo);
    let prior_digest = f.core.semantic_digest();
    assert!(f.core.apply_report(&proof, &f.logical, &f.mono).is_err());
    assert_eq!(f.core.semantic_digest(), prior_digest);
    f.core
        .install_transport_fact(&transport_start(&f, &order, 1), &f.logical, &f.mono)
        .unwrap();
    if matches!(prior, "ACKED" | "INTERRUPTED") {
        let mut ack = proof.clone();
        ack.kind = Kind::Accepted;
        ack.provenance = "binance:identity".into();
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
    }
    if matches!(prior, "UNKNOWN" | "INTERRUPTED") {
        let mut interrupted = transport_start(&f, &order, 2);
        interrupted.kind = crate::event::TransportKind::PossiblySent;
        f.core
            .install_transport_fact(&interrupted, &f.logical, &f.mono)
            .unwrap();
    }
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
    f.core = restore(&replay);
    (f, order, proof)
}

#[test]
fn a7_exact_zero_spot_usdm_original_and_untriggered_parent_release_once() {
    for (product, algo) in [
        (Product::Spot, false),
        (Product::Perpetual, false),
        (Product::Perpetual, true),
    ] {
        for prior in ["SENT", "UNKNOWN", "ACKED", "INTERRUPTED"] {
            let (mut f, order, proof) = rejectable(product, algo, prior);
            let id = order.logical_order_id;
            let entry = f.core.order(&id).unwrap();
            assert_eq!(
                entry.state.as_str(),
                if prior == "INTERRUPTED" {
                    "UNKNOWN"
                } else {
                    prior
                }
            );
            assert!(entry.accepts_verified_zero_rejection(&proof));
            assert!(entry.reserved_cash.is_positive());
            let reserved = entry.reserved_cash;
            let mut replay = f.core.clone();
            assert!(!f
                .core
                .observe_terminal_dispute(&proof, &f.logical, &f.mono)
                .unwrap());
            for n in [0, 0, 1] {
                let mut repeated = proof.clone();
                repeated.time.ticks_ns += n;
                f.core.apply_report(&repeated, &f.logical, &f.mono).unwrap();
            }
            let events = f.core.drain_events();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_type, DomainEventType::OrderTerminal);
            assert_eq!(events[0].payload.get("report"), Some(&proof.to_json()));
            let entry = f.core.order(&id).unwrap();
            assert_eq!(entry.state, OrderState::Rejected);
            assert_eq!(entry.venue_order_id.as_ref(), Some(&proof.venue_order_id));
            assert_eq!(entry.terminal_cumulative_qty, Some(Cash::ZERO));
            assert_eq!(entry.released, reserved);
            assert_eq!(entry.reserved_cash, Cash::ZERO);
            assert_eq!(entry.reserved_qty, Cash::ZERO);
            assert!(entry.fills.is_empty());
            assert_eq!(
                f.core
                    .ledger()
                    .strategy(&f.strategy)
                    .unwrap()
                    .assets
                    .balance(&f.core.config.quote)
                    .free,
                c("6000")
            );
            assert!(!f.core.order_obligation_open(entry));
            replay.replay_events(&events).unwrap();
            replay.replay_events(&events).unwrap();
            assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
            let mut restored = restore(&replay);
            let mut repeat = proof.clone();
            repeat.time.ticks_ns += 2;
            restored.apply_report(&repeat, &f.logical, &f.mono).unwrap();
            assert!(restored.drain_events().is_empty());
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
        }
    }
}

#[test]
fn a7_zero_proof_rejects_wrong_scope_invalid_keys_and_disguised_economics() {
    for (product, algo) in [(Product::Spot, false), (Product::Perpetual, true)] {
        let (mut f, order, proof) = rejectable(product, algo, "UNKNOWN");
        let before = f.core.semantic_digest();
        for key in [
            "",
            " ",
            "0",
            "01",
            "+1",
            "-1",
            "9223372036854775808",
            "1.2",
            "algo:0",
            "algo:-1",
            "algo:01",
            "algo:+1",
            "algo:9223372036854775808",
            "oco:9101",
            if algo { "9101" } else { "algo:9101" },
        ] {
            let mut wrong = proof.clone();
            wrong.venue_order_id = key.into();
            assert!(!f
                .core
                .order(&order.logical_order_id)
                .unwrap()
                .accepts_verified_zero_rejection(&wrong));
            assert!(f.core.apply_report(&wrong, &f.logical, &f.mono).is_err());
            assert_eq!(f.core.semantic_digest(), before);
        }
        for field in [
            "client", "account", "venue", "asset", "symbol", "time", "timeline", "kind", "trade",
            "gross", "fee", "qty", "price", "generic", "parent",
        ] {
            let mut bad = proof.clone();
            match field {
                "client" => bad.client_order_id = "other".into(),
                "account" => bad.account = crate::ids::AccountId::new("other").unwrap(),
                "venue" => bad.venue = VenueId::new("other").unwrap(),
                "asset" => bad.fee_asset = AssetId::new("BTC").unwrap(),
                "symbol" => bad.instrument = InstrumentId::new("ETHUSDT").unwrap(),
                "time" => bad.time.ticks_ns = 0,
                "timeline" => bad.time.timeline_id = TimelineId::new("other").unwrap(),
                "kind" => bad.kind = Kind::Accepted,
                "trade" => bad.native_trade_id = Some("123".into()),
                "gross" => bad.gross_quote = Some(Cash::ZERO),
                "fee" => bad.fee = c("0.01"),
                "qty" => bad.qty = Qty::parse("0.5").unwrap(),
                "price" => bad.price = Price::parse("100").unwrap(),
                "generic" => bad.provenance = "binance:reject:NONE:other".into(),
                _ => {
                    bad.provenance = if algo {
                        BINANCE_VERIFIED_ZERO_REJECTION
                    } else {
                        BINANCE_VERIFIED_ALGO_REJECTION
                    }
                    .into()
                }
            }
            assert!(
                f.core.apply_report(&bad, &f.logical, &f.mono).is_err(),
                "{field}"
            );
            assert_eq!(f.core.semantic_digest(), before, "{field}");
            assert!(f.core.drain_events().is_empty());
        }
        let (mut bound, _, mut other) = rejectable(product, algo, "INTERRUPTED");
        other.venue_order_id.push('2');
        let prior = bound.core.semantic_digest();
        assert!(bound
            .core
            .apply_report(&other, &bound.logical, &bound.mono)
            .is_err());
        assert_eq!(bound.core.semantic_digest(), prior);
    }
}

#[test]
fn a7_zero_rejection_vetoed_by_settled_partial_pending_execution_and_unclaimed_trade() {
    for mode in [Mode::LiveControlled, Mode::Live] {
        let (mut f, order) = booked(mode);
        let proof = zero_rejection(&f, &order, false);
        let mut unknown = proof.clone();
        unknown.kind = Kind::Unknown;
        unknown.provenance = "binance:read-timeout".into();
        f.core.apply_report(&unknown, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        f.core = restore(&f.core);
        let before = f.core.semantic_digest();
        assert!(f.core.apply_report(&proof, &f.logical, &f.mono).is_err());
        assert_eq!(f.core.semantic_digest(), before);
        assert_eq!(
            f.core.order(&order.logical_order_id).unwrap().filled_qty,
            c("1")
        );
    }

    let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
    let proposal = make_proposal(&f, 0, Side::Buy, "100", "2");
    let order = f
        .core
        .admit(&proposal, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs[0]
        .clone();
    f.core
        .install_transport_fact(&transport_start(&f, &order, 1), &f.logical, &f.mono)
        .unwrap();
    let proof = zero_rejection(&f, &order, false);
    let mut fill = evidence(&f, &order, Kind::PartiallyFilled, "0.5", "0.05", Some("42"));
    fill.provenance = "binance:spot-full:order-transact-time".into();
    assert!(f.core.apply_report(&fill, &f.logical, &f.mono).is_err());
    assert_eq!(f.core.pending_fill_count(), 1);
    f.core.drain_events();
    f.core = restore(&f.core);
    let before = f.core.semantic_digest();
    assert!(f.core.apply_report(&proof, &f.logical, &f.mono).is_err());
    assert_eq!(f.core.semantic_digest(), before);
    fill.provenance = "binance:myTrades:trade-time".into();
    fill.gross_quote = Some(c("50"));
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().filled_qty,
        c("0.5")
    );
    assert_eq!(f.core.pending_fill_count(), 0);

    let (mut other, order, proof) = rejectable(Product::Spot, false, "UNKNOWN");
    let mut stray = evidence(
        &other,
        &order,
        Kind::PartiallyFilled,
        "0.5",
        "0.05",
        Some("43"),
    );
    stray.client_order_id = "unassigned".into();
    other
        .core
        .apply_report(&stray, &other.logical, &other.mono)
        .unwrap();
    other.core.drain_events();
    other.core = restore(&other.core);
    let before = other.core.semantic_digest();
    assert!(other
        .core
        .apply_report(&proof, &other.logical, &other.mono)
        .is_err());
    assert_eq!(other.core.semantic_digest(), before);
}

#[test]
fn a7_preserves_generic_first_rejection_and_revalidates_signed_replay() {
    for state in [OrderState::Acked, OrderState::Unknown] {
        assert!(!state.can_transition_to(OrderState::Rejected));
    }
    let (mut f, order, mut generic) = rejectable(Product::Spot, false, "SENT");
    let mut replay = f.core.clone();
    generic.venue_order_id.clear();
    generic.provenance = "binance:reject:NONE:first-placement".into();
    f.core.apply_report(&generic, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().state,
        OrderState::Rejected
    );
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(f.core.semantic_digest(), restore(&replay).semantic_digest());

    let (mut f, _, proof) = rejectable(Product::Spot, false, "ACKED");
    let mut replay = f.core.clone();
    f.core.apply_report(&proof, &f.logical, &f.mono).unwrap();
    let event = f.core.drain_events().pop().unwrap();
    for field in [
        "account",
        "fee_asset",
        "provenance",
        "qty",
        "venue_order_id",
    ] {
        let mut bad = event.clone();
        let row = proof
            .to_json()
            .set(field, Json::str(if field == "qty" { "1" } else { "wrong" }));
        bad.payload = bad.payload.set("report", row);
        bad.payload_digest = Digest::of_json(&bad.payload);
        bad.event_id = bad.compute_event_id();
        assert!(replay.replay_event(&bad).is_err());
    }
    replay.replay_event(&event).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}
