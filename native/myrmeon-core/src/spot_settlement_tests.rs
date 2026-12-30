// Cross-order delivery is independent of exchange execution order.
fn spot_pair(f: &mut Fixture, second_id: &str) -> Vec<VenueReport> {
    let mut reports = Vec::new();
    for (slot, id, price) in [(0, "99", "100"), (1, second_id, "110")] {
        let mut buy = make_proposal(f, slot, Side::Buy, "110", "1");
        let sor = id.starts_with("sor:");
        if sor {
            buy.actions = vec![Action::PlaceNative {
                venue: VenueId::new("binance").unwrap(),
                instrument: InstrumentId::new("BTCUSDT").unwrap(),
                product: Product::Spot,
                side: Side::Buy,
                price: Price::parse("110").unwrap(),
                qty: Qty::parse("1").unwrap(),
                total_pusd: None,
                reduce_only: false,
                native_order: crate::native_order::NativeOrder {
                    order_type: "LIMIT".into(),
                    time_in_force: Some("IOC".into()),
                    sor: Some(true),
                    ..Default::default()
                },
            }];
        }
        let admitted = f.core.admit(&buy, &f.logical, &f.mono, None).unwrap();
        let order = &admitted.order_refs[0];
        let start = transport_start(f, order, u64::from(slot) + 1);
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        let mut fill = fill_report(f, order, VenueReportKind::Filled, "1", price, "0", id);
        fill.venue = order.venue.clone();
        fill.venue_order_id = (29 + slot).to_string();
        fill.provenance = if sor {
            "binance:myAllocations:allocation-time"
        } else {
            "binance:myTrades:trade-time"
        }
        .into();
        fill.gross_quote = Some(Cash::parse(price).unwrap());
        fill.time.ticks_ns = 100 + i64::from(slot);
        reports.push(fill);
    }
    reports
}

fn pending_full(f: &mut Fixture, report: &VenueReport) {
    let mut full = report.clone();
    full.provenance = "binance:spot-full:order-transact-time".into();
    full.time.ticks_ns = 120;
    full.gross_quote = None;
    let result = f.core.apply_report(&full, &f.logical, &f.mono);
    assert_eq!(
        f.core.report_outcome(&full, result).unwrap(),
        ReportOutcome::AwaitingSpotQuote
    );
}

fn spot_page(reports: &[VenueReport]) -> ObservedVenueState {
    let mut trades: Vec<_> = reports
        .iter()
        .map(|fill| VenueTrade {
            claim_position: None,
            gross_quote: fill.gross_quote,
            instrument: Some(fill.instrument.clone()),
            fee_asset: Some(fill.fee_asset.clone()),
            venue_order_id: fill.venue_order_id.clone(),
            client_order_id: fill.client_order_id.clone(),
            native_trade_id: fill.native_trade_id.clone().unwrap(),
            side: Side::Buy,
            qty: fill.qty,
            price: fill.price,
            fee: fill.fee,
            at_ns: fill.time.ticks_ns,
        })
        .collect();
    trades.sort_by_key(|t| t.at_ns);
    ObservedVenueState {
        trades,
        open_client_order_ids: vec![],
    }
}

#[test]
fn live_spot_tape_orders_mixed_pending_payments_after_restart() {
    for sor_time in [99, 100, 101] {
        let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let mut reports = spot_pair(&mut f, "sor:2000");
        reports[1].time.ticks_ns = sor_time;
        pending_full(&mut f, &reports[0]);
        let result = f.core.apply_report(&reports[1], &f.logical, &f.mono);
        assert_eq!(
            f.core.report_outcome(&reports[1], result).unwrap(),
            ReportOutcome::AwaitingSpotQuote
        );
        let mut events = f.core.drain_events();
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        let page = spot_page(&reports);
        let result = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
        assert_eq!(
            result.installed_fills,
            page.trades
                .iter()
                .map(|t| t.native_trade_id.clone())
                .collect::<Vec<_>>()
        );
        assert!(result.unresolved_fills.is_empty() && result.can_send);
        let first = &f
            .core
            .order_by_client_id(&reports[0].client_order_id)
            .unwrap()
            .fills[0];
        assert_eq!(
            (
                first.at_ns,
                first.order_transaction_ns,
                first.trade_occurrence_ns
            ),
            (100, Some(120), None)
        );
        let repeated = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
        assert!(repeated.installed_fills.is_empty() && repeated.can_send);
        events.extend(f.core.drain_events());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        for event in &events {
            replay.replay_event(event).unwrap();
            if event.payload.str_field("disposition") == Ok("FILL_PENDING_QUOTE") {
                replay =
                    EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap())
                        .unwrap();
            }
        }
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }
}

fn spot_sale(f: &mut Fixture, qty: &str) {
    let sell = make_proposal(f, 2, Side::Sell, "105", qty);
    let admitted = f.core.admit(&sell, &f.logical, &f.mono, None).unwrap();
    let order = &admitted.order_refs[0];
    let start = transport_start(f, order, 3);
    f.core
        .install_transport_fact(&start, &f.logical, &f.mono)
        .unwrap();
    let mut sale = fill_report(f, order, VenueReportKind::Filled, qty, "105", "0", "101");
    sale.venue = order.venue.clone();
    sale.venue_order_id = "31".into();
    sale.provenance = "binance:myTrades:trade-time".into();
    sale.time.ticks_ns = 130;
    sale.gross_quote = Some(Cash::parse(if qty == "1" { "105" } else { "52.5" }).unwrap());
    f.core.apply_report(&sale, &f.logical, &f.mono).unwrap();
}

#[test]
fn live_spot_unseen_earlier_buy_reorders_intact_inventory_across_restart() {
    for path in [
        "direct",
        "checkpoint",
        "tape",
        "same-time",
        "same-tape-time",
        "sor",
    ] {
        let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let mut reports = spot_pair(&mut f, if path == "sor" { "sor:2000" } else { "100" });
        if path == "same-time" {
            reports[0].time.ticks_ns = reports[1].time.ticks_ns;
        }
        if path != "sor" {
            pending_full(&mut f, &reports[1]);
        }
        if path == "same-tape-time" {
            for report in &mut reports {
                report.time.ticks_ns = 120;
            }
            let newer_only = spot_page(&reports[1..]);
            assert!(
                f.core
                    .reconcile(&newer_only, &f.logical, &f.mono)
                    .unwrap()
                    .can_send
            );
        } else {
            f.core
                .apply_report(&reports[1], &f.logical, &f.mono)
                .unwrap();
        }
        let mut events = f.core.drain_events();
        if path != "direct" {
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap())
                .unwrap();
        }
        let page = spot_page(&reports);
        if path != "tape" {
            pending_full(&mut f, &reports[0]);
            if path != "same-tape-time" {
                f.core
                    .apply_report(&reports[0], &f.logical, &f.mono)
                    .unwrap();
            }
        }
        for pass in 0..2 {
            let result = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
            assert!(
                result.can_send && result.unresolved_fills.is_empty(),
                "{path} {result:?}"
            );
            assert_eq!(
                result.installed_fills.len(),
                usize::from(pass == 0 && matches!(path, "tape" | "same-tape-time"))
            );
            assert!(!f.core.settlement_blocked(&f.strategy));
            let costs: Vec<_> = f
                .core
                .ledger()
                .strategy(&f.strategy)
                .unwrap()
                .lots
                .iter()
                .map(|l| l.cost.to_canonical())
                .collect();
            assert_eq!(costs, ["100", "110"]);
            events.extend(f.core.drain_events());
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap())
                .unwrap();
        }
        spot_sale(&mut f, "1");
        let book = f.core.ledger().strategy(&f.strategy).unwrap();
        assert_eq!(book.realized_pnl, Cash::parse("5").unwrap());
        assert_eq!(
            book.lot_cost(&AssetId::new("BTC").unwrap()).unwrap(),
            Cash::parse("110").unwrap()
        );
        events.extend(f.core.drain_events());
        assert_eq!(
            events
                .iter()
                .filter(|e| e.payload.get("spot_fifo_before_v1").is_some())
                .count(),
            1
        );
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        for event in &events {
            if event.payload.get("spot_fifo_before_v1").is_some() {
                // A valid envelope cannot substitute for the missing FIFO proof.
                let mut missing = event.clone();
                let Json::Object(row) = &mut missing.payload else { unreachable!() };
                row.remove("spot_fifo_before_v1");
                missing.payload_digest = Digest::of_json(&missing.payload);
                missing.event_id = missing.compute_event_id();
                let before = replay.semantic_digest();
                assert!(replay.replay_event(&missing).is_err());
                assert_eq!(replay.semantic_digest(), before);
            }
            replay.replay_event(event).unwrap();
            if event.payload.get("spot_fifo_before_v1").is_some() {
                replay =
                    EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap())
                        .unwrap();
            }
        }
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }
}

#[test]
fn live_spot_unseen_earlier_execution_stays_fenced_after_a_sale() {
    for qty in ["0.5", "1"] {
        let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let reports = spot_pair(&mut f, "100");
        pending_full(&mut f, &reports[1]);
        f.core
            .apply_report(&reports[1], &f.logical, &f.mono)
            .unwrap();
        spot_sale(&mut f, qty);
        let ledger = f.core.ledger().to_state_json();
        let page = spot_page(&reports);
        let mut events = f.core.drain_events();
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        pending_full(&mut f, &reports[0]);
        let err = f
            .core
            .apply_report(&reports[0], &f.logical, &f.mono)
            .unwrap_err();
        assert!(err.to_string().contains("precedes settled FIFO history"));
        for _ in 0..2 {
            let result = f.core.reconcile(&page, &f.logical, &f.mono).unwrap();
            assert!(!result.can_send && result.unresolved_fills.contains(&"99".to_owned()));
            assert_eq!(f.core.ledger().to_state_json(), ledger);
            events.extend(f.core.drain_events());
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap())
                .unwrap();
        }
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert!(replay.settlement_blocked(&f.strategy));
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }
}

#[test]
fn live_spot_rejects_inverted_journal_and_fences_inconsistent_checkpoint() {
    let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
    let opening = f.core.to_state_json();
    f.core.drain_events();
    let reports = spot_pair(&mut f, "100");
    f.core
        .apply_report(&reports[1], &f.logical, &f.mono)
        .unwrap();
    // Build an old prefix exactly as before the new-arrival fence existed.
    f.core.posted_spot = Default::default();
    f.core
        .apply_report(&reports[0], &f.logical, &f.mono)
        .unwrap();
    let history = f.core.drain_events();
    let snapshot = f.core.to_state_json();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    assert!(matches!(replay.replay_events(&history),
        Err(EconError::Conflict { what: "replayed fill settlement mismatch" })));
    // Even if an inconsistent checkpoint has the current format, an
    // authenticated cut must fence it without rewriting any previous fill.
    let mut restart = EconomicCore::from_state_json(&snapshot).unwrap();
    let page = spot_page(&reports);
    let core = &mut restart;
    let old_ledger = core.ledger().to_state_json();
    let result = core.reconcile(&page, &f.logical, &f.mono).unwrap();
    assert!(!result.can_send && result.unresolved_fills.contains(&"99".to_owned()));
    assert!(core.settlement_blocked(&f.strategy));
    assert_eq!(old_ledger, core.ledger().to_state_json());
    let events = core.drain_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload.str_field("disposition"),
        Ok("FILL_CONFLICT")
    );
    let mut restored = EconomicCore::from_state_json(&snapshot).unwrap();
    restored.replay_events(&events).unwrap();
    assert_eq!(core.to_state_json(), restored.to_state_json());
    assert!(
        !restored
            .reconcile(&page, &f.logical, &f.mono)
            .unwrap()
            .can_send
    );
    assert!(restored.drain_events().is_empty());
}

#[test]
fn live_spot_pending_time_evidence_survives_reversed_sources() {
    for path in ["trades-full", "tape-full-trades", "tape-trades-full"] {
        let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
        let opening = f.core.to_state_json();
        f.core.drain_events();
        let rows = spot_pair(&mut f, "100");
        pending_full(&mut f, &rows[0]);
        let mut events = Vec::new();
        for step in path.split('-') {
            match step {
                "tape" => {
                    let page = spot_page(&rows[1..]);
                    assert!(
                        !f.core
                            .reconcile(&page, &f.logical, &f.mono)
                            .unwrap()
                            .can_send
                    );
                }
                "full" => pending_full(&mut f, &rows[1]),
                _ => {
                    let applied = f.core.apply_report(&rows[1], &f.logical, &f.mono);
                    assert_eq!(
                        f.core.report_outcome(&rows[1], applied).unwrap(),
                        ReportOutcome::AwaitingSpotQuote
                    );
                }
            }
            events.extend(f.core.drain_events());
            f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap())
                .unwrap();
        }
        pending_full(&mut f, &rows[1]);
        assert!(f.core.drain_events().is_empty());
        let mut changed = rows[1].clone();
        changed.time.ticks_ns += 1;
        assert!(matches!(
            f.core.apply_report(&changed, &f.logical, &f.mono),
            Err(EconError::Conflict { .. })
        ));
        f.core.apply_report(&rows[0], &f.logical, &f.mono).unwrap();
        let fill = &f
            .core
            .order_by_client_id(&rows[1].client_order_id)
            .unwrap()
            .fills[0];
        assert_eq!(
            (fill.order_transaction_ns, fill.trade_occurrence_ns),
            (Some(120), Some(101))
        );
        events.extend(f.core.drain_events());
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }
}

#[test]
fn live_spot_pending_inverted_trade_times_keep_both_reservations() {
    let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
    let mut rows = spot_pair(&mut f, "100");
    rows[0].time.ticks_ns = rows[1].time.ticks_ns + 1;
    let reserved = f.core.ledger().to_state_json();
    pending_full(&mut f, &rows[0]);
    for row in rows.iter().rev() {
        let result = f.core.apply_report(row, &f.logical, &f.mono);
        assert_eq!(
            f.core.report_outcome(row, result).unwrap(),
            ReportOutcome::AwaitingSpotQuote
        );
    }
    assert_eq!(f.core.ledger().to_state_json(), reserved);
    f.core.drain_events();
    let mut restored =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    let repeated = restored
        .reconcile(&spot_page(&rows), &f.logical, &f.mono)
        .unwrap();
    assert!(!repeated.can_send && repeated.installed_fills.is_empty());
    assert!(restored.settlement_blocked(&f.strategy));
    assert_eq!(restored.ledger().to_state_json(), reserved);
}

#[test]
fn live_spot_pending_quote_cannot_rewrite_a_witnessed_trade_time() {
    let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
    f.core.drain_events();
    let rows = spot_pair(&mut f, "100");
    let mut unpaid = rows[0].clone();
    unpaid.provenance = "recovery-observed".into();
    unpaid.gross_quote = None;
    assert!(matches!(
        f.core.apply_report(&unpaid, &f.logical, &f.mono),
        Err(EconError::NotFound {
            what: "finalized native consideration"
        })
    ));
    f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let mut changed = rows[0].clone();
    changed.time.ticks_ns += 1;
    assert!(matches!(
        f.core.apply_report(&changed, &f.logical, &f.mono),
        Err(EconError::Conflict { .. })
    ));
    f.core.apply_report(&rows[0], &f.logical, &f.mono).unwrap();
    let events = f.core.drain_events();
    let at = events
        .iter()
        .position(|e| e.payload.str_field("disposition") == Ok("FILL_PENDING_QUOTE"))
        .unwrap();
    replay.replay_events(&events[..at]).unwrap();
    let mut wrong = events[at].clone();
    wrong.payload = wrong.payload.set("observed", changed.to_json());
    wrong.payload_digest = Digest::of_json(&wrong.payload);
    wrong.event_id = wrong.compute_event_id();
    let before = replay.semantic_digest();
    assert!(matches!(
        replay.replay_event(&wrong),
        Err(EconError::Conflict {
            what: "inconsistent native execution time evidence"
        })
    ));
    assert_eq!(replay.semantic_digest(), before);
    replay.replay_events(&events[at..]).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn live_spot_disputed_payment_needs_the_original_amount_on_recovery() {
    let mut f = fixture_with_inventory(Mode::Live, "binance", Product::Spot, false);
    let rows = spot_pair(&mut f, "100");
    f.core.apply_report(&rows[0], &f.logical, &f.mono).unwrap();
    let posted = f.core.ledger().to_state_json();
    f.core.drain_events();
    let mut disputed = f.core.clone();
    let mut different = rows[0].clone();
    different.gross_quote = Some(Cash::parse("99.99").unwrap());
    assert!(matches!(
        f.core.apply_report(&different, &f.logical, &f.mono),
        Err(EconError::DuplicateConflict { .. })
    ));
    let events = f.core.drain_events();
    let fact = events
        .iter()
        .find(|e| e.payload.str_field("disposition") == Ok("FILL_CONFLICT"))
        .unwrap();
    let conflict = Digest::of_json(&fact.payload);
    let mut replay = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let mut page = spot_page(&rows[..1]);
    let original = replay.trade_observation(&page.trades[0]);
    let proof = Digest::of(b"independent synthetic account statement");

    // Removing the conflicting amount cannot preserve the old resolution
    // key even if the outer snapshot digest is recomputed.
    let mut state = f.core.to_state_json().as_object().unwrap().clone();
    state.remove("digest");
    let observations = state.get_mut("account_observations").unwrap();
    let shortened = fact.payload.clone().set("observed", Json::Null);
    *observations = observations.clone().set("conflicts", Json::object().set(conflict.hex(), shortened));
    let body = Json::Object(state);
    let pin = Digest::of_json(&body);
    assert!(matches!(
        EconomicCore::from_state_json(&body.set("digest", Json::str(pin.hex()))),
        Err(EconError::Conflict { what: "fill conflict snapshot identity" })
    ));

    let mut altered = fact.clone();
    altered.payload = altered.payload.set("order", Json::Null);
    altered.payload_digest = Digest::of_json(&altered.payload);
    altered.event_id = altered.compute_event_id();
    assert!(disputed.replay_event(&altered).is_err());

    // A self-consistent conflict with the amounts reversed still blocks.
    // The confirmation must agree with the actual posted fill.
    altered.payload = fact.payload.clone()
        .set("original", fact.payload.get("observed").unwrap().clone())
        .set("observed", fact.payload.get("original").unwrap().clone());
    altered.payload_digest = Digest::of_json(&altered.payload);
    altered.event_id = altered.compute_event_id();
    disputed.replay_event(&altered).unwrap();
    let other = original.clone().set("gross_quote", Json::str("99.99"));
    assert!(matches!(
        disputed.resolve_fill_conflict(altered.payload_digest, &other, proof, &f.logical, &f.mono),
        Err(EconError::Conflict { what: "Spot dispute differs from posted execution" })
    ));
    assert!(disputed.settlement_blocked(&f.strategy));
    assert_eq!(disputed.ledger().to_state_json(), posted);

    page.trades[0].gross_quote = None;
    let incomplete = replay.trade_observation(&page.trades[0]);
    for (row, pin) in [
        (incomplete.clone(), proof),
        (original.clone(), Digest::ZERO),
        (
            original
                .clone()
                .set("client_order_id", Json::str(&rows[1].client_order_id)),
            proof,
        ),
    ] {
        assert!(f
            .core
            .resolve_fill_conflict(conflict, &row, pin, &f.logical, &f.mono)
            .is_err());
        assert!(f.core.settlement_blocked(&f.strategy));
        assert!(f.core.drain_events().is_empty());
    }
    f.core
        .resolve_fill_conflict(conflict, &original, proof, &f.logical, &f.mono)
        .unwrap();
    let events = f.core.drain_events();
    let [resolved] = events.as_slice() else {
        panic!("expected one resolution")
    };
    let mut missing = resolved.clone();
    missing.payload = missing.payload.set("confirmation", incomplete);
    missing.payload_digest = Digest::of_json(&missing.payload);
    missing.event_id = missing.compute_event_id();
    assert!(replay.replay_event(&missing).is_err());
    assert!(replay.settlement_blocked(&f.strategy));
    replay.replay_event(resolved).unwrap();
    assert!(!replay.settlement_blocked(&f.strategy));
    assert_eq!(replay.ledger().to_state_json(), posted);
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}
