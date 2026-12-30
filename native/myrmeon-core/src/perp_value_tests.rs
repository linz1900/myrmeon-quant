mod perp_value {
    use super::*;
    use position_limit::perp_axis_notional;

    const HIGH: &str = "0.00000102";
    const LOW: &str = "0.00000101";

    fn capped(account: bool, limit: &str) -> Fixture {
        // In-memory fixture only. Hedge mode needs a native descriptor.
        let mut f = fixture_for(Mode::LiveControlled, "binance", Product::Perpetual);
        let mut config = f.core.config.clone();
        config.risk_contract_version = POSITION_RISK_VERSION.into();
        let cap = Cash::parse(limit).unwrap();
        if account {
            config.limits.max_account_position_notional = cap;
        } else {
            config.limits.max_position_notional = cap;
        }
        let mut core = EconomicCore::new(config, f.timeline.clone()).unwrap();
        core.ledger = f.core.ledger;
        f.core = core;
        f
    }

    fn admit(f: &mut Fixture, slot: u32, side: Side, px: &str, qty: &str) -> DecisionReceipt {
        let mut proposal = make_proposal(f, slot, side, px, qty);
        let price = Price::parse(px).unwrap();
        if f.core.perp_hedge_mode {
            let axis = if side == Side::Buy {
                PositionSide::Long
            } else {
                PositionSide::Short
            };
            proposal.actions = vec![Action::PlaceNative {
                venue: f.core.config.descriptor.venue.clone(),
                instrument: f.core.config.descriptor.instrument.clone(),
                product: Product::Perpetual,
                side,
                price,
                qty: Qty::parse(qty).unwrap(),
                total_pusd: None,
                reduce_only: false,
                native_order: crate::native_order::NativeOrder {
                    order_type: "LIMIT".into(),
                    time_in_force: Some("GTC".into()),
                    position_side: Some(axis.as_str().into()),
                    ..Default::default()
                },
            }];
        } else {
            let Action::PlaceIoc { product, .. } = &mut proposal.actions[0] else {
                unreachable!()
            };
            *product = Product::Perpetual;
        }
        f.core
            .admit(&proposal, &f.logical, &f.mono, Some(price))
            .unwrap()
    }

    fn fill(f: &mut Fixture, slot: u32, side: Side, price: &str, qty: &str) {
        let receipt = admit(f, slot, side, price, qty);
        assert_eq!(receipt.disposition, Disposition::Accepted);
        let order = &receipt.order_refs[0];
        let start = transport_start(f, order, u64::from(slot));
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        let mut report = fill_report(
            f,
            order,
            VenueReportKind::Filled,
            qty,
            price,
            "0",
            &slot.to_string(),
        );
        report.venue = order.venue.clone();
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    }

    fn open(f: &mut Fixture, side: Side) {
        fill(f, 1, side, HIGH, "500000000");
        fill(f, 2, side, LOW, "500000000");
        assert_eq!(
            f.core.risk_view(&f.strategy).unwrap().position_notional,
            Cash::parse("1015").unwrap()
        );
    }

    fn check_limit(f: &mut Fixture, receipt: DecisionReceipt, account: bool, values: &str) {
        assert_eq!(
            receipt.disposition,
            Disposition::Rejected {
                code: "POSITION_LIMIT".into()
            }
        );
        assert!(receipt.order_refs.is_empty());
        let events = f.core.drain_events();
        let event = events
            .iter()
            .rev()
            .find(|e| e.event_type == DomainEventType::DecisionRejected)
            .unwrap();
        let detail = event.payload.str_field("detail").unwrap();
        let scope = if account { "account" } else { "strategy" };
        assert!(
            detail.starts_with(&format!("scope={scope} ")) && detail.contains(values),
            "{detail}"
        );
    }

    #[test]
    fn c6_exact_limit_and_equality_after_restore_and_replay() {
        for account in [false, true] {
            for side in [Side::Buy, Side::Sell] {
                for limit in ["1115", "1116"] {
                    let mut f = capped(account, limit);
                    let opening = f.core.to_state_json();
                    f.core.drain_events();
                    open(&mut f, side);
                    let state = f.core.to_state_json();
                    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
                    replay.replay_events(&f.core.drain_events()).unwrap();
                    assert_eq!(replay.to_state_json(), state);
                    for core in [EconomicCore::from_state_json(&state).unwrap(), replay] {
                        f.core = core;
                        let axis = f
                            .core
                            .perp
                            .position(&f.strategy, &f.core.config.descriptor.instrument)
                            .unwrap();
                        assert_eq!(axis.entry_price, Price::parse(LOW).unwrap());
                        assert_eq!(
                            perp_axis_notional(axis, axis.entry_price).unwrap(),
                            Cash::parse("1015").unwrap()
                        );
                        if limit == "1115" {
                            let receipt = admit(&mut f, 3, side, LOW, "100000000");
                            check_limit(
                                &mut f,
                                receipt,
                                account,
                                "occupied=1015 pending=0 increment=101 limit=1115",
                            );
                        } else {
                            fill(&mut f, 3, side, LOW, "100000000");
                            assert_eq!(
                                f.core.risk_view(&f.strategy).unwrap().position_notional,
                                Cash::parse("1116").unwrap()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn c6_pending_is_additive_and_hedge_axes_are_valued_individually() {
        for account in [false, true] {
            let mut f = capped(account, "1115");
            open(&mut f, Side::Buy);
            assert_eq!(
                admit(&mut f, 3, Side::Buy, LOW, "50000000").disposition,
                Disposition::Accepted
            );
            let receipt = admit(&mut f, 4, Side::Buy, LOW, "50000000");
            check_limit(
                &mut f,
                receipt,
                account,
                "occupied=1015 pending=50.5 increment=50.5 limit=1115",
            );

            let mut f = capped(account, "2125");
            f.core.set_perp_hedge_mode().unwrap();
            open(&mut f, Side::Buy);
            fill(&mut f, 3, Side::Sell, "0.00000100", "1000000000");
            // Long uses exact basis 1015, short uses order-price notional 1010.
            let receipt = admit(&mut f, 4, Side::Buy, LOW, "100000000");
            check_limit(
                &mut f,
                receipt,
                account,
                "occupied=2025 pending=0 increment=101 limit=2125",
            );
        }
    }

    #[test]
    fn c6_ceil_each_candidate_at_cash_precision() {
        let mut axis = crate::perp::PerpPosition::new(InstrumentId::new("BTCUSDT").unwrap());
        axis.qty = Cash::parse("0.1").unwrap();
        axis.entry_price = Price::parse(LOW).unwrap();
        axis.entry_notional_raw = Some(axis.qty.raw() * i128::from(axis.entry_price.raw()));
        axis.fill_count = 1;
        for (order_price, expected) in [("0.00000100", "0.00000011"), ("0.00000111", "0.00000012")]
        {
            assert_eq!(
                perp_axis_notional(&axis, Price::parse(order_price).unwrap()).unwrap(),
                Cash::parse(expected).unwrap()
            );
        }
    }

    #[test]
    fn c6_partial_close_observed_flip_and_missing_basis() {
        let mut f = capped(true, "1116");
        open(&mut f, Side::Buy);
        fill(&mut f, 3, Side::Sell, LOW, "500000000");
        let symbol = f.core.config.descriptor.instrument.clone();
        let axis = f.core.perp.position(&f.strategy, &symbol).unwrap();
        assert_eq!(
            perp_axis_notional(axis, Price::parse(LOW).unwrap()).unwrap(),
            Cash::parse("507.5").unwrap()
        );

        // Only observed settlement can cross zero. Admission must not authorize a flip.
        f.core
            .perp
            .settle_fill(
                &f.strategy,
                &symbol,
                f.core.perp_params,
                Side::Sell,
                Cash::parse("600000000").unwrap(),
                Price::parse(HIGH).unwrap(),
                Cash::ZERO,
                2000,
            )
            .unwrap();
        let axis = f
            .core
            .perp
            .position_mut(&f.strategy, &symbol, PositionSide::Both)
            .unwrap();
        assert!(axis.is_short());
        assert_eq!(
            perp_axis_notional(axis, Price::parse(LOW).unwrap()).unwrap(),
            Cash::parse("102").unwrap()
        );
        axis.entry_notional_raw = None;
        assert!(perp_axis_notional(axis, Price::parse(HIGH).unwrap()).is_err());
        let receipt = admit(&mut f, 4, Side::Sell, LOW, "100000000");
        assert_eq!(
            receipt.disposition,
            Disposition::Rejected {
                code: "FILL_RECONCILIATION_REQUIRED".into()
            }
        );
    }
}
