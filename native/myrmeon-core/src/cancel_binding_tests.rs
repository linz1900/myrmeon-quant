mod cancel_binding_controls {
    use super::*;
    use crate::event::TransportKind::{
        self, CancelHandedOff, CancelPossiblySent, CancelProvenNotSent, CancelWriterStarted,
    };

    pub(super) fn account(mode: Mode, product: Product, desk: bool) -> Fixture {
        let mut f = fixture_with_inventory(mode, "binance", Product::Spot, false);
        let mut config = f.core.config.clone();
        config.descriptor.product = product;
        if product == Product::PredictionClaim {
            config.descriptor.venue = VenueId::new("polymarket").unwrap();
            config.descriptor.instrument = InstrumentId::new("PM.YES").unwrap();
            config.base = AssetId::new("PM.YES").unwrap();
            config.quote = AssetId::new("pUSD").unwrap();
            config.descriptor.settlement_assets = vec![config.base.clone(), config.quote.clone()];
        }
        if desk {
            f.strategy = StrategyId::new(crate::capital::DESK).unwrap();
        }
        let quote = config.quote.clone();
        f.core = EconomicCore::new(config, f.timeline.clone()).unwrap();
        f.core
            .install_balance(&quote, Cash::parse("10000").unwrap())
            .unwrap();
        f.core
            .allocate(&f.strategy, &quote, Cash::parse("3000").unwrap())
            .unwrap();
        f
    }

    pub(super) fn proposal(f: &Fixture, slot: u32) -> DecisionProposal {
        let domain = &f.core.config.descriptor;
        let mut p = make_proposal(f, slot, Side::Buy, "100", "1");
        let scope = format!("{}-{}", domain.venue, domain.instrument);
        p.trigger_key.scope = ScopeId::new(&scope).unwrap();
        p.decision_key.trigger_digest = p.trigger_key.digest();
        p.cut_ref = cut_ref(&scope, slot as u64 + 1, &f.timeline).unwrap();
        p
    }

    pub(super) fn place(f: &mut Fixture, desk: bool, n: u64) -> (ApprovedOrderRef, VenueReport) {
        place_terms(f, desk, n, None, "")
    }

    fn place_terms(
        f: &mut Fixture,
        desk: bool,
        n: u64,
        terms: Option<crate::native_order::NativeOrder>,
        prefix: &str,
    ) -> (ApprovedOrderRef, VenueReport) {
        let domain = &f.core.config.descriptor;
        let claim = domain.product == Product::PredictionClaim;
        let (quote, size) = if claim { ("0.5", "10") } else { ("100", "1") };
        let price = Price::parse(quote).unwrap();
        let order = if desk {
            let mut terms = Json::object()
                .set("venue", Json::str(domain.venue.as_str()))
                .set("product", Json::str(domain.product.as_str()))
                .set("instrument", Json::str(domain.instrument.as_str()))
                .set("side", Json::str("BUY"))
                .set("price", Json::str(quote))
                .set(
                    "quantity_kind",
                    Json::str(if claim { "SHARES" } else { "BASE" }),
                )
                .set("quantity", Json::str(size))
                .set("fee_upper_bps", Json::int(10))
                .set("order_type", Json::str(if claim { "GTC" } else { "LIMIT" }));
            if !claim {
                terms = terms
                    .set("time_in_force", Json::str("GTC"))
                    .set("max_order", Json::str("100"));
            }
            let id = format!("ticket-{n}");
            let request=Json::parse(r#"{"schema":"myrmeon-order-request/2","account_scope":"acct-sim",
                "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,
                "deadline_ns":"60000000000","wait_policy":"NO_WAIT"}"#).unwrap()
                .set("request_id",Json::str(&id)).set("order",terms);
            let confirmation = Json::object()
                .set("request_id", Json::str(&id))
                .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
            f.core
                .submit_personal_request(&request, &confirmation, &f.logical, &f.mono)
                .unwrap();
            f.core
                .admit_personal_request(
                    &id,
                    &f.strategy,
                    1,
                    price,
                    &Default::default(),
                    &f.logical,
                    &f.mono,
                )
                .unwrap()
                .unwrap()
        } else {
            let mut p = proposal(f, n as u32);
            p.actions = vec![Action::PlaceNative {
                venue: domain.venue.clone(),
                instrument: domain.instrument.clone(),
                product: domain.product,
                side: Side::Buy,
                price,
                qty: Qty::parse(if matches!(prefix, "oto:" | "otoco:") { "3" } else { size }).unwrap(),
                total_pusd: None,
                reduce_only: false,
                native_order: terms.unwrap_or_else(|| crate::native_order::NativeOrder {
                    order_type: if claim { "GTC" } else { "LIMIT" }.into(),
                    time_in_force: (!claim).then(|| "GTC".into()),
                    ..Default::default()
                }),
            }];
            let receipt = f.core.admit(&p, &f.logical, &f.mono, Some(price)).unwrap();
            assert_eq!(receipt.disposition, Disposition::Accepted);
            receipt.order_refs[0].clone()
        };
        f.core
            .install_transport_fact(&transport_start(f, &order, n), &f.logical, &f.mono)
            .unwrap();
        let mut ack = fill_report(
            f,
            &order,
            VenueReportKind::Accepted,
            "0",
            "0",
            "0",
            "unused",
        );
        ack.venue = order.venue.clone();
        ack.instrument = order.instrument.clone();
        ack.venue_order_id = if claim {
            format!("0x{:064x}", 9100 + n)
        } else {
            format!("{prefix}{}", 9100 + n)
        };
        ack.native_trade_id = None;
        ack.fee_asset = f.core.config.quote.clone();
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        (order, ack)
    }

    fn cancel(
        f: &mut Fixture,
        order: &ApprovedOrderRef,
        command: &str,
    ) -> Result<(u64, Option<crate::cancel::CancelIntent>)> {
        let id = order.logical_order_id;
        let fingerprint = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
        f.core.operator_cancel(
            &order.strategy_instance,
            id,
            order.auth_generation,
            fingerprint,
            command,
            Digest::of(command.as_bytes()),
            f.mono.ticks_ns + 100,
            &f.logical,
            &f.mono,
        )
    }

    fn fact(
        f: &mut Fixture,
        order: &ApprovedOrderRef,
        attempt: SendAttemptId,
        n: u64,
        kind: TransportKind,
    ) {
        let mut data = transport_start(f, order, n);
        data.kind = kind;
        data.attempt_id = attempt;
        f.core
            .install_transport_fact(&data, &f.logical, &f.mono)
            .unwrap();
    }

    fn checkpoint(f: &mut Fixture, replay: &mut EconomicCore) {
        let events = f.core.drain_events();
        replay.replay_events(&events).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
        for image in [
            f.core.recovery_image().unwrap(),
            replay.compact_recovery_image().unwrap(),
        ] {
            let restored = EconomicCore::from_recovery_image(image).unwrap();
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
            assert_eq!(restored.desk_risk_clear(), f.core.desk_risk_clear());
            assert_eq!(restored.desk_evidence_clear(), f.core.desk_evidence_clear());
        }
        f.core =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    }

    #[test]
    fn a11_operator_receipts_cover_both_native_modes_and_only_count_desk_targets() {
        for mode in [Mode::LiveControlled, Mode::Live] {
            for product in [Product::Spot, Product::PredictionClaim, Product::Perpetual] {
                for desk in [false, true] {
                    let mut f = account(mode, product, desk);
                    let mut replay = f.core.clone();
                    let (order, mut terminal) = place(&mut f, desk, 1);
                    let id = order.logical_order_id;
                    let held = f.core.order(&id).unwrap().reserved_cash;
                    assert!(held.is_positive());
                    let (first, attempt) = cancel(&mut f, &order, "a").unwrap();
                    let attempt = attempt.unwrap().attempt();
                    assert_eq!(cancel(&mut f, &order, "a").unwrap(), (first, None));
                    assert_eq!(f.core.desk_risk_clear(), !desk);
                    assert_eq!(f.core.order(&id).unwrap().reserved_cash, held);
                    checkpoint(&mut f, &mut replay);
                    fact(&mut f, &order, attempt, 2, CancelProvenNotSent);
                    let (second, another) = cancel(&mut f, &order, "b").unwrap();
                    let another = another.unwrap().attempt();
                    assert_ne!(attempt, another);
                    let identity = f
                        .core
                        .risk_receipt("b")
                        .unwrap()
                        .get("after")
                        .unwrap()
                        .get("operator_binding")
                        .unwrap();
                    assert_eq!(identity.str_field("mode"), Ok(mode.as_str()));
                    assert_eq!(
                        identity.str_field("origin"),
                        Ok(if desk { "PERSONAL" } else { "STRATEGY" })
                    );
                    assert_eq!(
                        identity.str_field("previous_attempt").unwrap(),
                        attempt.hex()
                    );
                    fact(&mut f, &order, another, 3, CancelWriterStarted);
                    fact(&mut f, &order, another, 4, CancelHandedOff);
                    assert_eq!(f.core.terminal_operator_cancel_sequence(&id), None);
                    assert_eq!(f.core.order(&id).unwrap().reserved_cash, held);
                    assert_eq!(f.core.desk_risk_clear(), !desk);
                    checkpoint(&mut f, &mut replay);
                    terminal.kind = VenueReportKind::Canceled;
                    f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
                    assert!(f.core.desk_risk_clear());
                    assert_eq!(f.core.order(&id).unwrap().reserved_cash, Cash::ZERO);
                    checkpoint(&mut f, &mut replay);
                    assert_eq!(f.core.terminal_operator_cancel_sequence(&id), Some(second));
                    assert_eq!(replay.terminal_operator_cancel_sequence(&id), Some(second));
                    assert_eq!(cancel(&mut f, &order, "a").unwrap(), (first, None));
                    assert!(cancel(&mut f, &order, "b").unwrap().1.is_none());
                    assert!(f.core.drain_events().is_empty());
                }
            }
        }
    }

    fn worker(f: &mut Fixture, order: &ApprovedOrderRef, slot: u32) -> DecisionAdmission {
        let mut p = proposal(f, slot);
        p.actions = vec![Action::Cancel {
            venue: order.venue.clone(),
            instrument: order.instrument.clone(),
            target: order.logical_order_id,
        }];
        f.core
            .admit_inner(
                &p,
                &f.logical,
                &f.mono,
                |_| None,
                &[],
                Some(f.mono.ticks_ns + 200),
            )
            .unwrap()
    }

    fn assert_tail_veto(f: &mut Fixture, order: &ApprovedOrderRef, slot: u32) {
        let id = order.logical_order_id;
        assert!(f.core.cancel_tail_uncertain(&id));
        let denied = worker(f, order, slot);
        assert_eq!(
            denied.receipt.disposition.code(),
            Some("CANCEL_HISTORY_UNVERIFIED")
        );
        assert!(denied.cancel_intents.is_empty());
        let before = f.core.semantic_digest();
        assert!(matches!(
            cancel(f, order, "retry"),
            Err(EconError::Unsupported("CANCEL_TARGET_UNAVAILABLE"))
        ));
        assert_eq!(f.core.semantic_digest(), before);
        assert!(f.core.risk_receipt("retry").is_none());
        assert!(f.core.order(&id).unwrap().cancel_attempt.is_none());
    }

    fn list_terms(kind: &str) -> crate::native_order::NativeOrder {
        use crate::native_order::{NativeOrder, OcoLeg};
        let leg = |order_type: &str, price: &str| Box::new(OcoLeg {
            order_type: order_type.into(),
            price: Some(Price::parse(price).unwrap()),
            time_in_force: (order_type != "LIMIT_MAKER").then(|| "GTC".into()),
            trigger_price: (order_type == "STOP_LOSS_LIMIT").then(|| Price::parse("109").unwrap()),
            trailing_delta: None,
            iceberg_qty: None,
        });
        NativeOrder {
            order_type: kind.into(),
            working: (kind != "OCO").then(|| leg("LIMIT", "99")),
            working_qty: (kind != "OCO").then(|| Qty::parse("1").unwrap()),
            pending_qty: (kind != "OCO").then(|| Qty::parse("2").unwrap()),
            pending: (kind == "OTO").then(|| leg("LIMIT_MAKER", "90")),
            above: (kind != "OTO").then(|| leg("STOP_LOSS_LIMIT", "110")),
            below: (kind != "OTO").then(|| leg("LIMIT_MAKER", "90")),
            ..Default::default()
        }
    }

    #[test]
    fn rc5_missing_strategy_cancel_fences_native_parents_and_preserves_bookings() {
        use crate::native_order::NativeOrder;
        let single = |kind: &str, tif: Option<&str>, trigger: bool| NativeOrder {
            order_type: kind.into(),
            time_in_force: tif.map(str::to_owned),
            trigger_price: trigger.then(|| Price::parse("99").unwrap()),
            ..Default::default()
        };
        for (product, terms, prefix) in [
            (Product::Spot, list_terms("OCO"), "oco:"),
            (Product::Spot, list_terms("OTO"), "oto:"),
            (Product::Spot, list_terms("OTOCO"), "otoco:"),
            (Product::Spot, single("LIMIT_MAKER", None, false), ""),
            (Product::Spot, single("TAKE_PROFIT_LIMIT", Some("GTC"), true), ""),
            (Product::Perpetual, single("LIMIT", Some("GTX"), false), ""),
            (Product::Perpetual, single("STOP", Some("GTC"), true), "algo:"),
            (Product::PredictionClaim, single("GTC", None, false), ""),
        ] {
            let mut f = account(Mode::LiveControlled, product, false);
            terms.validate(&f.core.config.descriptor.venue, product, Side::Buy, false, false).unwrap();
            let (order, mut ack) = place_terms(&mut f, false, 1, Some(terms.clone()), prefix);
            let id = order.logical_order_id;
            let held = f.core.ledger().to_state_json();
            f.core.drain_events();
            let mut replay = f.core.clone();
            let lost = worker(&mut f, &order, 2);
            assert_eq!(lost.cancel_intents.len(), 1, "{terms:?}");
            let original = &lost.cancel_intents[0];
            assert_eq!(original.native_order_id(), Some(ack.venue_order_id.as_str()));
            assert_eq!(original.target().native_order.as_ref(), Some(&terms));
            f.core = replay.clone();
            f.core.set_stream_epoch(2);
            f.mono.ticks_ns += 1;
            assert_tail_veto(&mut f, &order, 2);
            ack.provenance = "recovery".into();
            for kind in [VenueReportKind::Unknown, VenueReportKind::Accepted] {
                ack.kind = kind;
                f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
                assert!(f.core.cancel_tail_uncertain(&id));
            }
            assert_eq!(f.core.ledger().to_state_json(), held);
            checkpoint(&mut f, &mut replay);
            assert_tail_veto(&mut f, &order, 3);
            let state = f.core.semantic_snapshot();
            assert_eq!(state.str_field("schema"), Ok("myrmeon-core-native-cancel-tails/1"));
            let mut legacy = state.as_object().unwrap().clone();
            let base = legacy.remove("cancel_history_base_schema").unwrap();
            let marker = legacy.remove("uncertain_native_cancel_tails_v1").unwrap();
            assert_eq!(marker, Json::array(vec![Json::str(id.hex())]));
            legacy.insert("schema".into(), base);
            assert!(reseal(Json::Object(legacy)).is_err());
            assert!(reseal(state.clone().set("uncertain_spot_cancel_tails_v1", marker)).is_err());
            assert!(reseal(state.set("uncertain_native_cancel_tails_v1",
                Json::array(vec![Json::str(id.hex()), Json::str(id.hex())]))).is_err());
            f.core.set_stream_epoch(4);
            assert_tail_veto(&mut f, &order, 4);
            assert_eq!(f.core.ledger().to_state_json(), held);
            ack.kind = VenueReportKind::Canceled;
            f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
            assert!(!f.core.cancel_tail_uncertain(&id));
            assert!(f.core.order(&id).unwrap().state.is_terminal());
            assert!(f.core.semantic_snapshot().get("uncertain_native_cancel_tails_v1").is_none());
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn rc5_mixed_spot_history_returns_to_legacy_only_after_list_terminal() {
        let mut f = account(Mode::LiveControlled, Product::Spot, false);
        let (plain, _) = place(&mut f, false, 1);
        let (parent, mut report) = place_terms(&mut f, false, 2, Some(list_terms("OTOCO")), "otoco:");
        f.core.drain_events();
        let mut replay = f.core.clone();
        f.core.set_stream_epoch(2);
        assert_tail_veto(&mut f, &plain, 3);
        assert_tail_veto(&mut f, &parent, 4);
        checkpoint(&mut f, &mut replay);
        let state = f.core.semantic_snapshot();
        let ids = state.get("uncertain_native_cancel_tails_v1").unwrap().as_array().unwrap();
        assert_eq!(ids.len(), 2);
        assert!(state.get("uncertain_spot_cancel_tails_v1").is_none());
        report.kind = VenueReportKind::Canceled;
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.semantic_snapshot().get("uncertain_spot_cancel_tails_v1"),
                   Some(&Json::array(vec![Json::str(plain.logical_order_id.hex())])));
        assert_tail_veto(&mut f, &plain, 5);
        checkpoint(&mut f, &mut replay);
    }

    #[test]
    fn rc5_spot_cancel_tail_veto_is_target_specific_across_replay_and_images() {
        for mode in [Mode::LiveControlled, Mode::Live] {
            let mut f = account(mode, Product::Spot, false);
            let (order, mut report) = place(&mut f, false, 1);
            f.core.drain_events();
            let mut replay = f.core.clone();

            // The writer could have sent this intent beyond the durable prefix.
            let lost = worker(&mut f, &order, 2);
            assert_eq!(lost.cancel_intents.len(), 1);
            f.core = replay.clone();
            f.core.set_stream_epoch(f.core.stream_epoch() + 1);
            f.mono.ticks_ns += 1;
            assert_tail_veto(&mut f, &order, 2);
            report.provenance = "recovery".into();
            for kind in [VenueReportKind::Unknown, VenueReportKind::Accepted] {
                report.kind = kind;
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                assert!(f.core.cancel_tail_uncertain(&order.logical_order_id));
            }
            assert_eq!(
                f.core.order(&order.logical_order_id).unwrap().state,
                OrderState::Acked
            );
            let (independent, _) = place(&mut f, false, 3);
            replay.replay_events(&f.core.drain_events()).unwrap();
            let digest = f.core.semantic_digest();
            let full = f.core.recovery_image().unwrap();
            let compact = f.core.compact_recovery_image().unwrap();
            for restored in [
                replay,
                EconomicCore::from_recovery_image(full).unwrap(),
                EconomicCore::from_recovery_image(compact).unwrap(),
            ] {
                f.core = restored;
                assert_eq!(f.core.semantic_digest(), digest);
                assert_tail_veto(&mut f, &order, 4);
                assert!(!f.core.cancel_tail_uncertain(&independent.logical_order_id));
                assert_eq!(worker(&mut f, &independent, 5).cancel_intents.len(), 1);
                report.kind = VenueReportKind::Canceled;
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                assert!(!f.core.cancel_tail_uncertain(&order.logical_order_id));
            }
        }
    }

    #[test]
    fn rc5_personal_dispatch_barrier_does_not_inherit_strategy_uncertainty() {
        for product in [Product::Spot, Product::Perpetual, Product::PredictionClaim] {
            let mut f = account(Mode::LiveControlled, product, true);
            let (order, _) = place(&mut f, true, 1);
            f.core.set_stream_epoch(2);
            assert!(!f.core.cancel_tail_uncertain(&order.logical_order_id));
            assert!(f.core.semantic_snapshot().get("uncertain_native_cancel_tails_v1").is_none());
            assert!(cancel(&mut f, &order, "current").unwrap().1.is_some());
        }
    }

    #[test]
    fn rc5_spot_cancel_tail_clean_close_does_not_erase_an_earlier_gap() {
        for (product, field) in [
            (Product::Spot, "uncertain_spot_cancel_tails_v1"),
            (Product::Perpetual, "uncertain_native_cancel_tails_v1"),
            (Product::PredictionClaim, "uncertain_native_cancel_tails_v1"),
        ] {
            for earlier_gap in [false, true] {
                let mut f = account(Mode::LiveControlled, product, false);
                let (order, _) = place(&mut f, false, 1);
                f.core.drain_events();
                let mut replay = f.core.clone();
                if earlier_gap {
                    f.core.set_stream_epoch(f.core.stream_epoch() + 1);
                }
                f.core
                    .stop_for_command(
                        "lane",
                        "stop",
                        "maintenance-upgrade-test",
                        &f.logical,
                        &f.mono,
                    )
                    .unwrap();
                replay.replay_events(&f.core.drain_events()).unwrap();
                let cut = ShutdownCut {
                    scope: ScopeId::new("lane").unwrap(),
                    writer_instance: Digest::of(b"writer"),
                    shutdown_command: "drain".into(),
                    stop_command: "stop".into(),
                    gateway_facts: 0,
                    venue_reports: 0,
                    monitor_clients: vec![order.client_order_id.as_str().into()],
                    durable_prefix: f.core.seq(),
                    durable_digest: f.core.last_event_id().unwrap(),
                };
                f.core
                    .record_shutdown_boundary(&cut, &f.logical, &f.mono)
                    .unwrap();
                replay.replay_events(&f.core.drain_events()).unwrap();
                assert!(replay.at_shutdown_boundary());
                f.core = replay;
                f.core.set_stream_epoch(f.core.stream_epoch() + 1);
                f.core
                    .end_personal_maintenance(&f.logical, &f.mono, None)
                    .unwrap();
                // An old multi-epoch checkpoint with no history field cannot
                // distinguish a genuine clean chain from a hidden earlier gap.
                let mut legacy = f.core.semantic_snapshot().as_object().unwrap().clone();
                let history = legacy.remove(field).unwrap();
                if let Some(base) = legacy.remove("cancel_history_base_schema") {
                    legacy.insert("schema".into(), base);
                }
                assert_eq!(history.as_array().unwrap().len(), usize::from(earlier_gap));
                assert!(reseal(Json::Object(legacy)).is_err());
                if earlier_gap {
                    assert_tail_veto(&mut f, &order, 2);
                } else {
                    assert!(!f.core.cancel_tail_uncertain(&order.logical_order_id));
                    assert_eq!(worker(&mut f, &order, 2).cancel_intents.len(), 1);
                }
            }
        }
    }

    #[test]
    fn a11_worker_and_operator_retries_follow_their_common_attempt_order() {
        for mode in [Mode::Live, Mode::LiveControlled] {
            for product in [Product::Spot, Product::PredictionClaim] {
                let mut f = account(mode, product, false);
                let mut replay = f.core.clone();
                let (order, mut terminal) = place(&mut f, false, 1);
                let earlier = worker(&mut f, &order, 2).cancel_intents[0].attempt();
                assert!(f.core.risk_records.is_none());
                checkpoint(&mut f, &mut replay);
                fact(&mut f, &order, earlier, 2, CancelProvenNotSent);
                let (seq, operator) = cancel(&mut f, &order, "command").unwrap();
                let operator = operator.unwrap().attempt();
                assert_ne!(operator, earlier);
                checkpoint(&mut f, &mut replay);
                fact(&mut f, &order, operator, 3, CancelProvenNotSent);
                let latest = worker(&mut f, &order, 3).cancel_intents[0].attempt();
                assert_ne!(operator, latest);
                checkpoint(&mut f, &mut replay);
                assert_eq!(cancel(&mut f, &order, "command").unwrap(), (seq, None));
                assert!(worker(&mut f, &order, 2).cancel_intents.is_empty());
                assert_eq!(
                    f.core
                        .order(&order.logical_order_id)
                        .unwrap()
                        .cancel_attempt,
                    Some(latest)
                );
                assert!(f.core.desk_risk_clear());
                fact(&mut f, &order, latest, 4, CancelWriterStarted);
                fact(&mut f, &order, latest, 5, CancelHandedOff);
                terminal.kind = VenueReportKind::Canceled;
                f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
                checkpoint(&mut f, &mut replay);
                assert!(f.core.desk_risk_clear());
            }
        }
    }

    #[test]
    fn a11_old_attempt_cannot_reappear_under_the_other_source_after_an_intervening_retry() {
        let mut f = account(Mode::LiveControlled, Product::Spot, false);
        let (order, _) = place(&mut f, false, 1);
        f.core.drain_events();
        let placement = f.core.clone();
        let mut replay = placement.clone();
        let first = worker(&mut f, &order, 2);
        assert_eq!(first.receipt.disposition, Disposition::Accepted);
        let key = first.receipt.decision_key;
        let original = first.cancel_intents[0].attempt();
        fact(&mut f, &order, original, 2, CancelProvenNotSent);
        let other = cancel(&mut f, &order, "retry")
            .unwrap()
            .1
            .unwrap()
            .attempt();
        fact(&mut f, &order, other, 3, CancelProvenNotSent);
        checkpoint(&mut f, &mut replay);
        let before = f.core.semantic_digest();
        assert!(cancel(&mut f, &order, &key).is_err());
        assert_eq!(before, f.core.semantic_digest());
        assert!(f.core.risk_receipt(&key).is_none());

        f.core = placement.clone();
        replay = placement;
        let first = cancel(&mut f, &order, &key).unwrap().1.unwrap().attempt();
        assert_eq!(first, original);
        fact(&mut f, &order, first, 2, CancelProvenNotSent);
        let other = worker(&mut f, &order, 3).cancel_intents[0].attempt();
        fact(&mut f, &order, other, 3, CancelProvenNotSent);
        checkpoint(&mut f, &mut replay);
        let refused = worker(&mut f, &order, 2);
        assert_eq!(refused.receipt.decision_key, key);
        assert_eq!(
            refused.receipt.disposition.code(),
            Some("CANCEL_TARGET_UNAUTHORIZED")
        );
        assert!(refused.cancel_intents.is_empty());
        assert_eq!(
            f.core
                .order(&order.logical_order_id)
                .unwrap()
                .cancel_attempt,
            Some(other)
        );
        checkpoint(&mut f, &mut replay);
        assert!(f.core.desk_risk_clear());
    }

    #[test]
    fn r6_cancel_predecessor_index_follows_open_obligations_across_recovery() {
        let mut f = account(Mode::LiveControlled, Product::Perpetual, false);
        let mut replay = f.core.clone();
        let (order, mut terminal) = place(&mut f, false, 1);
        let intent = cancel(&mut f, &order, "lost").unwrap().1.unwrap();
        fact(&mut f, &order, intent.attempt(), 2, CancelWriterStarted);
        let check = |core: &EconomicCore, count: usize| {
            let missing = Default::default();
            assert_eq!(core.orders.changes.ambiguous_open_cancels, count);
            assert_eq!(core.placement_predecessors(&missing).count(), count);
            assert_eq!(core.placement_dependency(&order.strategy_instance, &order.instrument,
                Side::Sell, order.price, order.native_order.as_ref(), &missing),
                (count != 0).then_some("POTENTIAL_SELF_MATCH"));
        };
        check(&f.core, 0);
        fact(&mut f, &order, intent.attempt(), 3, CancelPossiblySent);
        check(&f.core, 1);
        checkpoint(&mut f, &mut replay);
        for core in [&f.core, &replay] {
            check(core, 1);
            let mut copy = core.clone();
            check(&copy, 1);
            let entry = copy.orders.remove(&order.logical_order_id).unwrap();
            check(&copy, 0);
            copy.orders.insert(order.logical_order_id, entry);
            check(&copy, 1);
        }
        terminal.kind = VenueReportKind::Canceled;
        f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
        check(&f.core, 0);
        checkpoint(&mut f, &mut replay);
        check(&f.core, 0);
        check(&replay, 0);
    }

    #[test]
    fn rc5_terminal_review_requires_original_authority_and_an_actual_writer() {
        for (kind, possible) in [
            (CancelProvenNotSent, false),
            (CancelWriterStarted, true),
            (CancelPossiblySent, true),
        ] {
            let mut f = account(Mode::LiveControlled, Product::Perpetual, false);
            let mut replay = f.core.clone();
            let (order, mut terminal) = place(&mut f, false, 1);
            let id = order.logical_order_id;
            let (cursor, attempt) = cancel(&mut f, &order, "lost").unwrap();
            let attempt = attempt.unwrap().attempt();
            if kind == CancelPossiblySent {
                fact(&mut f, &order, attempt, 2, CancelWriterStarted);
            }
            fact(&mut f, &order, attempt, 3, kind);
            assert_eq!(f.core.terminal_operator_cancel_sequence(&id), None);
            terminal.kind = VenueReportKind::Canceled;
            f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
            checkpoint(&mut f, &mut replay);
            for core in [&f.core, &replay] {
                assert_eq!(core.terminal_operator_cancel_sequence(&id), possible.then_some(cursor));
            }
            let missing = without_approval(&f.core, false);
            assert_eq!(missing.terminal_operator_cancel_sequence(&id), None);
        }
    }

    #[test]
    fn a11_superseded_operator_receipt_stays_bound_across_an_intervening_worker() {
        let mut f = account(Mode::Live, Product::Spot, false);
        let mut replay = f.core.clone();
        let (order, _) = place(&mut f, false, 1);
        let (_, first) = cancel(&mut f, &order, "first").unwrap();
        fact(
            &mut f,
            &order,
            first.unwrap().attempt(),
            2,
            CancelProvenNotSent,
        );
        let worker_attempt = worker(&mut f, &order, 2).cancel_intents[0].attempt();
        fact(&mut f, &order, worker_attempt, 3, CancelProvenNotSent);
        let (_, last) = cancel(&mut f, &order, "last").unwrap();
        assert_ne!(last.unwrap().attempt(), worker_attempt);
        checkpoint(&mut f, &mut replay);
        assert!(f.core.desk_risk_clear());
        let state = f.core.semantic_snapshot();
        let risk = state.get("risk_protection").unwrap();
        let last = f.core.risk_receipt("last").unwrap();
        let lost = risk
            .clone()
            .set("receipts", Json::object().set("last", last.clone()));
        let held = reseal(state.clone().set("risk_protection", lost)).unwrap();
        assert!(!held.desk_risk_clear());
        let stale = f
            .core
            .risk_receipt("first")
            .unwrap()
            .clone()
            .set("sequence", last.get("sequence").unwrap().clone());
        let duplicate = risk.clone().set(
            "receipts",
            Json::object().set("first", stale).set("last", last.clone()),
        );
        assert!(!reseal(state.set("risk_protection", duplicate))
            .unwrap()
            .desk_risk_clear());
    }

    fn replace_after(event: &DomainEvent, after: Json) -> DomainEvent {
        let mut edited = event.clone();
        edited.payload = edited.payload.set("after", after);
        edited.payload_digest = Digest::of_json(&edited.payload);
        edited.event_id = edited.compute_event_id();
        edited
    }

    fn reseal(body: Json) -> Result<EconomicCore> {
        let digest = Digest::of_json(&body);
        EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex())))
    }

    fn without_approval(core: &EconomicCore, desk: bool) -> EconomicCore {
        let mut missing = core.semantic_snapshot().as_object().unwrap().clone();
        if desk {
            missing.remove("personal_requests_v1");
        } else {
            let mut rows = missing
                .get("decisions")
                .unwrap()
                .as_array()
                .unwrap()
                .to_vec();
            let Json::Object(row) = &mut rows[0] else {
                unreachable!()
            };
            row.remove("original_proposal");
            missing.insert("decisions".into(), Json::array(rows));
        }
        reseal(Json::Object(missing)).unwrap()
    }

    #[test]
    fn a11_unproved_open_order_cannot_acquire_new_authority_across_report_updates() {
        for desk in [false, true] {
            let mut f = account(Mode::LiveControlled, Product::Spot, desk);
            let (order, mut report) = place(&mut f, desk, 1);
            let id = order.logical_order_id;
            f.core.drain_events();
            let mut restricted = without_approval(&f.core, desk);
            // Semantic state contains transport keys only. Keep the original
            // facts from this same cut when sealing both recovery images.
            assert!(restricted
                .transport_seen
                .keys()
                .eq(f.core.transport_seen.keys()));
            restricted.transport_seen = f.core.transport_seen.clone();
            cancel(&mut f, &order, "original").unwrap();
            let event = f.core.drain_events().pop().unwrap();
            assert!(restricted.clone().replay_event(&event).is_err());
            for image in [
                restricted.recovery_image().unwrap(),
                restricted.compact_recovery_image().unwrap(),
            ] {
                f.core = EconomicCore::from_recovery_image(image).unwrap().clone();
                assert_eq!(f.core.semantic_digest(), restricted.semantic_digest());
                assert!(f.core.orders.changes.unproven_cancel_origins.contains(&id));
                for kind in [VenueReportKind::Unknown, VenueReportKind::Accepted] {
                    report.kind = kind;
                    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                    let before = f.core.semantic_digest();
                    assert!(f.core.orders.changes.unproven_cancel_origins.contains(&id));
                    assert!(cancel(&mut f, &order, "new").is_err());
                    assert_eq!(before, f.core.semantic_digest());
                }
                if !desk {
                    let result = worker(&mut f, &order, 2);
                    assert_ne!(result.receipt.disposition, Disposition::Accepted);
                    assert!(result.cancel_intents.is_empty());
                    let (another, _) = place(&mut f, false, 3);
                    assert!(cancel(&mut f, &another, "another").unwrap().1.is_some());
                }
                assert!(f.core.order(&id).unwrap().cancel_attempt.is_none());
                report.kind = VenueReportKind::Canceled;
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                assert!(f.core.orders.changes.unproven_cancel_origins.is_empty());
            }
        }
    }

    #[test]
    fn a11_wrong_order_scope_or_authority_cannot_consume_a_command_or_clear_the_gate() {
        let mut f = account(Mode::Live, Product::PredictionClaim, true);
        let (order, _) = place(&mut f, true, 1);
        let id = order.logical_order_id;
        f.core.drain_events();
        let before = f.core.clone();
        let fingerprint = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
        let wrong = StrategyId::new("other").unwrap();
        let (logical, mono) = (f.logical.clone(), f.mono.clone());
        let invalid = |core: &mut EconomicCore| {
            for (owner, generation) in [
                (&wrong, order.auth_generation),
                (&order.strategy_instance, order.auth_generation + 1),
            ] {
                assert!(core
                    .operator_cancel(
                        owner,
                        id,
                        generation,
                        fingerprint,
                        "a",
                        Digest::of(b"a"),
                        mono.ticks_ns + 100,
                        &logical,
                        &mono
                    )
                    .is_err());
            }
        };
        invalid(&mut f.core);
        assert_eq!(f.core.semantic_digest(), before.semantic_digest());
        cancel(&mut f, &order, "a").unwrap();
        invalid(&mut f.core);
        let event = f.core.drain_events().pop().unwrap();
        let after = event.payload.get("after").unwrap();
        let identity = after.get("operator_binding").unwrap();
        let body = f.core.semantic_snapshot();
        let scope = event.payload.str_field("scope").unwrap();
        let risk = body.get("risk_protection").unwrap();
        let receipt = f.core.risk_receipt("a").unwrap();
        let head = f.core.risk_record(scope).unwrap();
        let mut variants = vec![
            after.clone().set("auth_generation", Json::int(2)),
            after.clone().set("deadline_mono_ns", Json::int(0)),
        ];
        for field in [
            "strategy",
            "account",
            "product",
            "venue",
            "instrument",
            "attempt",
            "target",
        ] {
            variants.push(after.clone().set(field, Json::str("foreign")));
        }
        for (field, value) in [
            ("mode", "LIVE_CONTROLLED"),
            ("origin", "STRATEGY"),
            ("schema", "other"),
            ("client_order_id", "other"),
            ("venue_order_id", "other"),
            ("risk_domain", "other"),
            ("command_id", "other"),
            ("request", "other"),
            ("previous_attempt", "other"),
            ("previous_operator", "other"),
            ("sequence", "other"),
        ] {
            variants.push(after.clone().set(
                "operator_binding",
                identity.clone().set(field, Json::str(value)),
            ));
        }
        for bad in variants {
            let mut replay = before.clone();
            assert!(replay
                .replay_event(&replace_after(&event, bad.clone()))
                .is_err());
            assert_eq!(replay.semantic_digest(), before.semantic_digest());
            let forged = risk
                .clone()
                .set(
                    "values",
                    Json::object().set(scope, head.clone().set("value", bad.clone())),
                )
                .set(
                    "receipts",
                    Json::object().set("a", receipt.clone().set("after", bad)),
                );
            let mut held = reseal(body.clone().set("risk_protection", forged)).unwrap();
            assert!(!held.desk_risk_clear());
            assert!(held
                .operator_cancel(
                    &order.strategy_instance,
                    id,
                    order.auth_generation,
                    fingerprint,
                    "a",
                    Digest::of(b"a"),
                    f.mono.ticks_ns + 100,
                    &f.logical,
                    &f.mono
                )
                .is_err());
            assert!(held.drain_events().is_empty());
        }
        for key in [
            "scope",
            "actor",
            "reason",
            "command_id",
            "request",
            "before",
        ] {
            let mut replay = before.clone();
            let mut wrong = event.clone();
            wrong.payload = wrong.payload.set(key, Json::str("foreign"));
            wrong.payload_digest = Digest::of_json(&wrong.payload);
            wrong.event_id = wrong.compute_event_id();
            assert!(replay.replay_event(&wrong).is_err(), "{key}");
            assert_eq!(replay.order(&id).unwrap().cancel_attempt, None);
            assert!(replay.risk_receipt("a").is_none());
            assert_eq!(replay.semantic_digest(), before.semantic_digest());
        }
        let mut missing = body.as_object().unwrap().clone();
        missing.remove("risk_protection");
        assert!(reseal(Json::Object(missing)).is_err());
    }

    #[test]
    fn a11_legacy_history_needs_its_original_approval_and_retains_original_bytes() {
        for desk in [false, true] {
            let mut f = account(Mode::Live, Product::PredictionClaim, desk);
            let (order, mut terminal) = place(&mut f, desk, 1);
            f.core.drain_events();
            let mut replay = f.core.clone();
            let (_, intent) = cancel(&mut f, &order, "old").unwrap();
            let attempt = intent.unwrap().attempt();
            let original = f.core.drain_events().pop().unwrap();
            let mut old = original
                .payload
                .get("after")
                .unwrap()
                .as_object()
                .unwrap()
                .clone();
            old.remove("operator_binding");
            let old = Json::Object(old);
            let event = replace_after(&original, old.clone());
            replay.replay_event(&event).unwrap();
            assert_eq!(replay.risk_receipt("old").unwrap().get("after"), Some(&old));
            f.core = replay.clone();
            fact(&mut f, &order, attempt, 2, CancelWriterStarted);
            fact(&mut f, &order, attempt, 3, CancelHandedOff);
            terminal.kind = VenueReportKind::Canceled;
            f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
            checkpoint(&mut f, &mut replay);
            assert!(f.core.desk_risk_clear());
            assert_eq!(f.core.risk_receipt("old").unwrap().get("after"), Some(&old));
            let absent = without_approval(&f.core, desk);
            assert!(!absent.desk_risk_clear());
            assert_eq!(absent.risk_receipt("old").unwrap().get("after"), Some(&old));
        }
    }

    #[test]
    fn a11_mixed_account_keeps_independent_receipts_and_refusal_never_proves_settlement() {
        let mut f = account(Mode::LiveControlled, Product::Spot, false);
        let desk = StrategyId::new(crate::capital::DESK).unwrap();
        let quote = f.core.config.quote.clone();
        f.core
            .allocate(&desk, &quote, Cash::parse("1000").unwrap())
            .unwrap();
        let mut replay = f.core.clone();
        let (strategy, _) = place(&mut f, false, 1);
        let (sequence, _) = cancel(&mut f, &strategy, "managed").unwrap();
        assert!(f.core.desk_risk_clear());
        f.strategy = desk;
        let (ticket, mut terminal) = place(&mut f, true, 2);
        assert!(cancel(&mut f, &ticket, "managed").is_err());
        let (_, intent) = cancel(&mut f, &ticket, "desk").unwrap();
        let attempt = intent.unwrap().attempt();
        assert!(!f.core.desk_risk_clear());
        checkpoint(&mut f, &mut replay);
        fact(&mut f, &ticket, attempt, 3, CancelWriterStarted);
        fact(&mut f, &ticket, attempt, 4, CancelHandedOff);
        terminal.kind = VenueReportKind::Canceled;
        f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
        checkpoint(&mut f, &mut replay);
        assert!(f.core.desk_risk_clear());
        assert_eq!(f.core.risk_states().count(), 2);
        assert_eq!(
            cancel(&mut f, &strategy, "managed").unwrap(),
            (sequence, None)
        );
        let mut row = f.core.order(&ticket.logical_order_id).unwrap().clone();
        assert!(risk_records::settled_desk_cancel(&row));
        for kind in [
            TransportKind::CancelRefused,
            TransportKind::CancelRefusedOpen,
        ] {
            row.cancel_transport = Some(kind);
            assert!(!risk_records::settled_desk_cancel(&row));
        }
    }
}
