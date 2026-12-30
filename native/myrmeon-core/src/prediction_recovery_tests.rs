mod prediction_recovery_tests {
    use super::cancel_binding_controls::{account, place};
    use super::*;

    fn amount(value: &str) -> Cash {
        Cash::parse(value).unwrap()
    }

    fn personal() -> Fixture {
        let mut f = account(Mode::LiveControlled, Product::PredictionClaim, true);
        let quote = f.core.config.quote.clone();
        f.core
            .allocate(&f.strategy, &quote, amount("7000"))
            .unwrap();
        assert!(f.core.manual_cash_owner_is_unique());
        f
    }

    fn ticket(
        f: &mut Fixture,
        id: &str,
        side: &str,
        kind: &str,
        quantity: &str,
    ) -> Option<ApprovedOrderRef> {
        let unit = if side == "BUY" && kind == "FAK" {
            "TOTAL_PUSD"
        } else {
            "SHARES"
        };
        let terms = Json::object()
            .set("venue", Json::str("polymarket"))
            .set("product", Json::str(Product::PredictionClaim.as_str()))
            .set("instrument", Json::str("PM.YES"))
            .set("price", Json::str("0.5"))
            .set("quantity", Json::str(quantity))
            .set("quantity_kind", Json::str(unit))
            .set("fee_upper_bps", Json::int(10))
            .set("side", Json::str(side))
            .set("order_type", Json::str(kind));
        let request = Json::parse(
            r#"{"schema":"myrmeon-order-request/2","account_scope":"acct-sim",
            "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,
            "deadline_ns":"60000000000","wait_policy":"NO_WAIT"}"#,
        )
        .unwrap()
        .set("request_id", Json::str(id))
        .set("order", terms);
        let confirmation = Json::object()
            .set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
        f.core
            .submit_personal_request(&request, &confirmation, &f.logical, &f.mono)
            .unwrap();
        f.core
            .admit_personal_request(
                id,
                &f.strategy,
                1,
                Price::parse("0.5").unwrap(),
                &Default::default(),
                &f.logical,
                &f.mono,
            )
            .unwrap()
    }

    fn unknown(f: &mut Fixture, order: &ApprovedOrderRef) {
        let mut start = transport_start(f, order, 1);
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        start.kind = crate::event::TransportKind::PossiblySent;
        start.writer_sequence += 1;
        f.core
            .install_transport_fact(&start, &f.logical, &f.mono)
            .unwrap();
        assert_eq!(
            f.core.order(&order.logical_order_id).unwrap().state,
            OrderState::Unknown
        );
    }

    #[test]
    fn order_isolation_replays_position_and_shared_restrictions_without_a_stale_desk_veto() {
        let mut f = personal();
        let mut replay = f.core.clone();
        let mut seq = 0;
        for (reason, shared, restricted) in [
            ("HISTORY_POSITION_CONFLICT", false, true),
            ("HISTORY_PRICE_MISMATCH", false, true),
            ("HISTORY_AMOUNT_CONFLICT", true, true),
            ("HISTORY_RECHECK_MATCHED", false, false),
        ] {
            let positions = restricted.then(|| Json::str("PM.YES")).into_iter().collect();
            let value = Json::object().set("shared_conflict", Json::Bool(shared))
                .set("positions", Json::array(positions)).set("reason", Json::str(reason));
            seq = f.core.change_risk("polymarket-history", seq, "account-observer",
                reason, None, value, &f.logical, &f.mono).unwrap();
            replay.replay_events(&f.core.drain_events()).unwrap();
            let restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
            for core in [&f.core, &replay, &restored] {
                assert_eq!(core.desk_risk_clear(), !shared);
                let dependency = |symbol: &str, side| core.placement_dependency(
                    &f.strategy, &InstrumentId::new(symbol).unwrap(),
                    side, Price::parse("0.5").unwrap(), None, &Default::default(),
                );
                assert_eq!(dependency("PM.YES", Side::Sell).is_some(), restricted);
                assert_eq!(dependency("PM.YES", Side::Buy).is_some(), shared);
                assert_eq!(dependency("PM.NO", Side::Sell).is_some(), shared);
            }
        }
    }

    #[test]
    fn order_isolation_checks_native_side_cap_and_missing_ack_for_each_product() {
        for product in [Product::Spot, Product::Perpetual, Product::PredictionClaim] {
            for desk in [true, false] {
                let mut f = account(Mode::LiveControlled, product, desk);
                let (order, _) = place(&mut f, desk, 1);
                let before = f.core.to_state_json();
                let missing = [order.client_order_id.as_str().to_owned()].into_iter().collect();
                let scope = f.core.checked_order_scope(&missing).unwrap();
                assert!(!scope.allows_fresh_request(order.client_order_id.as_str()));
                assert!(scope.allows_fresh_request("distinct"));
                let blocked = |side, price, native: Option<&crate::native_order::NativeOrder>| {
                    f.core.placement_dependency(
                        &f.strategy, &order.instrument, side, price, native, &missing,
                    )
                };
                assert_eq!(blocked(Side::Buy, order.price, None), None);
                let reason = if product == Product::Spot {
                    "INDEPENDENT_SPOT_CROSSING_ORDER"
                } else {
                    "POTENTIAL_SELF_MATCH"
                };
                assert_eq!(blocked(Side::Sell, order.price, None), Some(reason));
                let above = Price::parse(if product == Product::PredictionClaim { "0.6" } else { "101" }).unwrap();
                assert_eq!(
                    blocked(Side::Sell, above, order.native_order.as_ref()),
                    (product == Product::PredictionClaim).then_some("CLAIM_FIFO_PREDECESSOR_UNRESOLVED")
                );
                if product != Product::PredictionClaim {
                    let market = crate::native_order::NativeOrder {
                        order_type: "MARKET".into(), ..Default::default()
                    };
                    assert_eq!(blocked(Side::Sell, above, Some(&market)), Some(reason));
                }
                let foreign = ["unbound".to_owned()].into_iter().collect();
                assert_eq!(
                    f.core.checked_order_scope(&foreign),
                    Err("RETAINED_ORDER_BINDING_MISSING")
                );
                assert_eq!(before, f.core.to_state_json());
            }
        }
    }

    #[test]
    fn prediction_recovery_restores_personal_hold_and_admits_only_unencumbered_cash() {
        let mut f = personal();
        let old = ticket(&mut f, "prior", "BUY", "GTC", "10").unwrap();
        unknown(&mut f, &old);
        f.core.drain_events();
        f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(f.core.capital_domain_uncertain());
        assert!(!f.core.capital_shared_uncertainty());
        assert!(!f.core.manual_cash_owner_is_unique());
        let before = f.core.to_state_json();
        let old_holds = f.core.prediction_recovery_holds().unwrap();
        assert_eq!(before, f.core.to_state_json());
        assert_eq!(old_holds.len(), 1);
        assert_eq!(old_holds[0].client_order_id, old.client_order_id.as_str());
        assert_eq!(old_holds[0].venue_order_id, None);
        assert_eq!(old_holds[0].asset, f.core.config.quote);
        assert_eq!(old_holds[0].amount, amount("5.005"));
        assert_eq!(old_holds[0].fee_buffer, amount("0.005"));

        // This fits the original 10,000 but would reuse the unknown order's reserve.
        assert!(ticket(&mut f, "too-large", "BUY", "FAK", "9996").is_none());
        let next = ticket(&mut f, "fresh", "BUY", "FAK", "15").unwrap();
        let holds = f.core.prediction_recovery_holds().unwrap();
        assert_eq!(holds.len(), 2);
        assert!(holds.contains(&old_holds[0]));
        let fresh = holds
            .iter()
            .find(|h| h.client_order_id == next.client_order_id.as_str())
            .unwrap();
        assert_eq!(fresh.venue_order_id, None);
        assert_eq!(fresh.amount, amount("15"));
        assert_eq!(fresh.fee_buffer, amount("0.014986"));
        let cash = f
            .core
            .ledger
            .strategy(&f.strategy)
            .unwrap()
            .assets
            .balance(&f.core.config.quote);
        assert_eq!(cash.reserved, amount("20.005"));
        assert_eq!(cash.free, amount("9979.995"));
        assert_eq!(
            f.core.order(&old.logical_order_id).unwrap().state,
            OrderState::Unknown
        );
    }

    #[test]
    fn prediction_recovery_blocks_incomplete_and_double_counted_reservations() {
        let mut f = personal();
        let (a, _) = place(&mut f, true, 1);
        let (b, _) = place(&mut f, true, 2);
        let holds = f.core.prediction_recovery_holds().unwrap();
        assert_eq!(holds.len(), 2);
        assert!(holds.iter().all(|h| h.venue_order_id.is_some()));
        let quote = f.core.config.quote.clone();
        f.core
            .ledger
            .strategy_mut(&f.strategy)
            .unwrap()
            .assets
            .release(&quote, amount("0.005"))
            .unwrap();
        assert!(f.core.prediction_recovery_holds().is_none());
        // The aggregate now matches the ledger again. One order lacks its fee.
        f.core
            .orders
            .get_mut(&a.logical_order_id)
            .unwrap()
            .reserved_cash = amount("5");
        assert!(f.core.prediction_recovery_holds().is_none());
        f.core
            .orders
            .get_mut(&a.logical_order_id)
            .unwrap()
            .reserved_cash = amount("5.005");
        f.core
            .orders
            .get_mut(&b.logical_order_id)
            .unwrap()
            .reserved_cash = amount("5");
        assert!(f.core.prediction_recovery_holds().is_none());
    }

    #[test]
    fn prediction_recovery_uses_posted_consideration_once_and_keeps_the_remainder() {
        let mut f = personal();
        let (order, ack) = place(&mut f, true, 1);
        let report = VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            native_trade_id: Some("claim-partial".to_owned()),
            qty: Qty::parse("2").unwrap(),
            price: Price::parse("0.4").unwrap(),
            fee: amount("0.0008"),
            gross_quote: Some(amount("0.8")),
            ..ack
        };
        for _ in 0..2 {
            f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            let holds = f.core.prediction_recovery_holds().unwrap();
            assert_eq!(holds.len(), 1);
            assert_eq!(holds[0].amount, amount("4.2042"));
        }
        // Eight shares at the original limit still need 4.004 pUSD.
        let quote = f.core.config.quote.clone();
        f.core
            .ledger
            .strategy_mut(&f.strategy)
            .unwrap()
            .assets
            .release(&quote, amount("0.2042"))
            .unwrap();
        f.core
            .orders
            .get_mut(&order.logical_order_id)
            .unwrap()
            .reserved_cash = amount("4");
        assert!(f.core.prediction_recovery_holds().is_none());
    }

    #[test]
    fn prediction_recovery_preserves_sold_shares_without_crediting_future_proceeds() {
        let mut f = personal();
        let base = f.core.config.base.clone();
        f.core.install_balance(&base, amount("12")).unwrap();
        f.core
            .allocate_inventory(&f.strategy, &base, amount("12"), amount("4"))
            .unwrap();
        let old = ticket(&mut f, "sell", "SELL", "FAK", "10").unwrap();
        unknown(&mut f, &old);
        let holds = f.core.prediction_recovery_holds().unwrap();
        assert_eq!(holds[0].asset, base);
        assert_eq!(holds[0].amount, amount("10"));
        assert_eq!(holds[0].fee_buffer, Cash::ZERO);
        assert!(ticket(&mut f, "double", "SELL", "GTC", "10").is_none());
        assert!(ticket(&mut f, "rest", "SELL", "GTC", "2").is_some());
        let book = &f.core.ledger.strategy(&f.strategy).unwrap().assets;
        assert_eq!(book.balance(&f.core.config.quote).free, amount("10000"));
        assert_eq!(book.balance(&base).reserved, amount("12"));
    }

    #[test]
    fn prediction_recovery_implicit_fak_requires_a_budget_and_no_shared_gap() {
        let mut f = personal();
        let old = ticket(&mut f, "implicit", "BUY", "FAK", "10").unwrap();
        unknown(&mut f, &old);
        f.core
            .orders
            .get_mut(&old.logical_order_id)
            .unwrap()
            .native_order = None;
        let holds = f.core.prediction_recovery_holds().unwrap();
        assert_eq!(holds[0].amount, amount("10"));
        let quote = f.core.config.quote.clone();
        f.core.ledger.add_suspense(&quote, amount("1")).unwrap();
        assert!(f.core.prediction_recovery_holds().is_none());

        let mut f = personal();
        let old = ticket(&mut f, "no-budget", "BUY", "GTC", "10").unwrap();
        f.core
            .orders
            .get_mut(&old.logical_order_id)
            .unwrap()
            .native_order = None;
        assert!(f.core.prediction_recovery_holds().is_none());
    }
}
