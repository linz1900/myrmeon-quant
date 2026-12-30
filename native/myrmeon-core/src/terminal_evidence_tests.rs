mod terminal_evidence_controls {
    use super::*;
    use VenueReportKind as Kind;

    include!("zero_rejection_tests.rs");

    fn c(s: &str) -> Cash {
        Cash::parse(s).unwrap()
    }

    fn evidence(
        f: &Fixture,
        order: &ApprovedOrderRef,
        kind: Kind,
        qty: &str,
        fee: &str,
        trade: Option<&str>,
    ) -> VenueReport {
        let mut report = fill_report(f, order, kind, qty, "100", fee, trade.unwrap_or("unused"));
        report.venue = order.venue.clone();
        report.venue_order_id = "9101".into();
        report.native_trade_id = trade.map(str::to_owned);
        report
    }

    fn booked(mode: Mode) -> (Fixture, ApprovedOrderRef) {
        let mut f = fixture_with_inventory(mode, "binance", Product::Spot, false);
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
        let mut first = evidence(&f, &order, Kind::PartiallyFilled, "1", "0.1", Some("41"));
        if mode == Mode::Live {
            first.gross_quote = Some(c("100"));
            first.provenance = "binance:myTrades:trade-time".into();
        }
        f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        (f, order)
    }

    fn gap(mode: Mode) -> (Fixture, ApprovedOrderRef) {
        let (mut f, order) = booked(mode);
        let cancel = evidence(&f, &order, Kind::Canceled, "1.5", "0", None);
        let mut replay = f.core.clone();
        assert!(!f
            .core
            .observe_terminal_dispute(&cancel, &f.logical, &f.mono)
            .unwrap());
        assert!(f.core.drain_events().is_empty());
        f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
        let mut repeat = cancel.clone();
        repeat.time.ticks_ns += 1;
        f.core.apply_report(&repeat, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, DomainEventType::OrderAcknowledged);
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
        let entry = f.core.order(&order.logical_order_id).unwrap();
        assert_eq!(entry.terminal_cumulative_qty, Some(c("1.5")));
        assert_eq!(entry.filled_qty, c("1"));
        assert_eq!(entry.state, OrderState::Canceled);
        assert_eq!(entry.reserved_cash, c("100.1"));
        assert!(f.core.settlement_blocked(&f.strategy));
        assert!(!f.core.terminal_disputed(&entry.id));
        (f, order)
    }

    fn restore(core: &EconomicCore) -> EconomicCore {
        let full = EconomicCore::from_recovery_image(core.recovery_image().unwrap()).unwrap();
        let compact =
            EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
        assert_eq!(full.semantic_digest(), core.semantic_digest());
        assert_eq!(compact.semantic_digest(), core.semantic_digest());
        compact
    }

    fn missing_detail(f: &Fixture, order: &ApprovedOrderRef) -> ObservedVenueState {
        let trade = VenueTrade {
            claim_position: None,
            venue_order_id: "9101".into(),
            client_order_id: order.client_order_id.as_str().to_owned(),
            native_trade_id: "42".into(),
            instrument: Some(order.instrument.clone()),
            side: Side::Buy,
            qty: Qty::parse("0.5").unwrap(),
            price: Price::parse("100").unwrap(),
            fee: c("0.05"),
            fee_asset: Some(f.core.config.quote.clone()),
            gross_quote: None,
            at_ns: f.logical.ticks_ns + 1,
        };
        ObservedVenueState {
            trades: vec![trade],
            open_client_order_ids: vec![],
        }
    }

    fn settle_detail(f: &mut Fixture, order: &ApprovedOrderRef, disputed: bool) {
        let mut replay = f.core.clone();
        let tape = missing_detail(f, order);
        let receipt = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
        assert_eq!(receipt.installed_fills, ["42"]);
        assert_eq!(receipt.can_send, !disputed);
        let entry = f.core.order(&order.logical_order_id).unwrap();
        assert_eq!(entry.state, OrderState::Canceled);
        assert_eq!(entry.filled_qty, c("1.5"));
        assert_eq!(entry.fees, c("0.15"));
        assert_eq!(
            entry.reserved_cash,
            if disputed { c("50.05") } else { Cash::ZERO }
        );
        assert_eq!(entry.fills.len(), 2);
        assert_eq!(
            f.core.ledger.total(&f.core.config.quote).unwrap(),
            c("9849.85")
        );
        assert_eq!(f.core.order_obligation_open(entry), disputed);
        assert_eq!(f.core.has_unresolved_settlement(), disputed);
        let events = f.core.drain_events();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event_type == DomainEventType::FillApplied)
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .any(|e| e.event_type == DomainEventType::OrderTerminal),
            !disputed
        );
        replay.replay_events(&events).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
        f.core = restore(&replay);
        let again = f.core.reconcile(&tape, &f.logical, &f.mono).unwrap();
        assert!(again.installed_fills.is_empty());
        assert_eq!(again.can_send, !disputed);
        assert!(f.core.drain_events().is_empty());
    }

    #[test]
    fn a6_dispute_requires_its_own_state_schema_with_and_without_ranges() {
        for (ranges, legacy, disputed, wrong_ranges) in [
            (
                false,
                "myrmeon-core-state/2",
                "myrmeon-core-state/4",
                "myrmeon-core-state/5",
            ),
            (
                true,
                "myrmeon-core-state/3",
                "myrmeon-core-state/5",
                "myrmeon-core-state/4",
            ),
        ] {
            let (mut f, order) = client_ranges::terminal_fixture(ranges);
            let cancel = evidence(&f, &order, Kind::Canceled, "0.5", "0", None);
            f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
            f.core.drain_events();
            let state = f.core.to_state_json();
            assert_eq!(state.str_field("schema"), Ok(legacy));
            assert!(
                EconomicCore::from_state_json(&state.set("schema", Json::str(disputed))).is_err()
            );
            restore(&f.core);
            let mut expiry = cancel;
            expiry.kind = Kind::Expired;
            assert!(f
                .core
                .observe_terminal_dispute(&expiry, &f.logical, &f.mono)
                .unwrap());
            f.core.drain_events();
            let state = f.core.to_state_json();
            assert_eq!(state.str_field("schema"), Ok(disputed));
            assert_eq!(
                state.get("config").unwrap().str_field("schema"),
                Ok(CORE_STATE_SCHEMA)
            );
            let restored = restore(&f.core);
            assert!(restored.terminal_disputed(&order.logical_order_id));
            for image in [
                f.core.recovery_image().unwrap(),
                f.core.compact_recovery_image().unwrap(),
            ] {
                let sealed = image.get("state").unwrap();
                assert_eq!(sealed.str_field("schema"), Ok(disputed));
                let observations = sealed.get("account_observations").unwrap();
                let mut missing = observations.as_object().unwrap().clone();
                missing.remove("terminal_disputes_v1");
                for bad_state in [
                    sealed.clone().set("schema", Json::str(legacy)),
                    sealed.clone().set("schema", Json::str(wrong_ranges)),
                    sealed
                        .clone()
                        .set("account_observations", Json::Object(missing)),
                    sealed.clone().set(
                        "account_observations",
                        observations
                            .clone()
                            .set("terminal_disputes_v1", Json::object()),
                    ),
                    sealed.clone().set(
                        "account_observations",
                        observations.clone().set("terminal_disputes_v1", Json::Null),
                    ),
                ] {
                    let mut envelope = image.as_object().unwrap().clone();
                    envelope.remove("image_digest");
                    let body = Json::Object(envelope).set("state", bad_state);
                    let seal = Digest::of_json(&body);
                    let result = EconomicCore::from_recovery_image(
                        body.set("image_digest", Json::str(seal.hex())),
                    );
                    assert!(matches!(
                        result,
                        Err(EconError::Unsupported(_) | EconError::InvalidJson(_))
                    ));
                }
            }
        }
    }

    #[test]
    fn a6_cancellation_gap_settles_only_the_missing_half_after_restart() {
        let (mut f, order) = gap(Mode::LiveControlled);
        f.core = restore(&f.core);
        f.core.set_stream_epoch(2);
        let empty = f
            .core
            .reconcile(&ObservedVenueState::default(), &f.logical, &f.mono)
            .unwrap();
        assert!(!empty.can_send);
        assert!(!f.core.terminal_disputed(&order.logical_order_id));
        settle_detail(&mut f, &order, false);
    }

    #[test]
    fn a6_pretrade_dispute_retains_one_hold_across_journal_and_compact_restart() {
        let (f, order) = gap(Mode::LiveControlled);
        let id = order.logical_order_id;
        for (kind, qty, fee, trade) in [
            (Kind::Expired, "1.5", "0", None),
            (Kind::Canceled, "1", "0", None),
            (Kind::Canceled, "1.75", "0", None),
            (Kind::Canceled, "1.5", "0.1", None),
            (Kind::Filled, "0.5", "0.05", Some("42")),
            (Kind::Rejected, "0", "0", None),
        ] {
            let mut local = fixture_in(Mode::LiveControlled, "binance");
            local.core = restore(&f.core);
            local.core.set_stream_epoch(2);
            let mut replay = local.core.clone();
            let evidence = evidence(&local, &order, kind, qty, fee, trade);
            let prior = local.core.ledger().to_state_json();
            for _ in 0..2 {
                assert!(local
                    .core
                    .observe_terminal_dispute(&evidence, &local.logical, &local.mono)
                    .unwrap());
            }
            assert_eq!(local.core.ledger().to_state_json(), prior);
            assert_eq!(local.core.order(&id), replay.order(&id));
            let events = local.core.drain_events();
            assert_eq!(events.len(), 1);
            let event = &events[0];
            assert_eq!(
                event.payload.str_field("disposition"),
                Ok("TERMINAL_DISPUTE_V1")
            );
            assert_eq!(event.payload.str_field("prior_cumulative"), Ok("1.5"));
            let mut forged = event.clone();
            forged.payload = forged.payload.set("booked_qty", Json::str("0"));
            forged.payload_digest = Digest::of_json(&forged.payload);
            forged.event_id = forged.compute_event_id();
            assert!(replay.replay_event(&forged).is_err());
            replay.replay_events(&events).unwrap();
            replay.replay_events(&events).unwrap();
            let mut altered = event.clone();
            altered.mono_time.ticks_ns += 1;
            assert!(replay.replay_event(&altered).is_err());
            assert_eq!(replay.semantic_digest(), local.core.semantic_digest());
            local.core = restore(&replay);
            settle_detail(&mut local, &order, true);
            assert_eq!(
                local
                    .core
                    .recovery_obligations()
                    .map(|o| o.id)
                    .collect::<Vec<_>>(),
                [id]
            );
            assert_eq!(
                local.core.shutdown_obligations()[0]
                    .str_field("terminal_dispute")
                    .unwrap(),
                event.event_id.hex()
            );
            assert!(local.core.settlement_blocked(&local.strategy));
            let count = local
                .core
                .financial_reconciliation_view()
                .int_field("terminal_dispute_count");
            assert_eq!(count, Ok(1));
            assert!(local
                .core
                .observe_terminal_dispute(&evidence, &local.logical, &local.mono)
                .unwrap());
            assert!(local.core.drain_events().is_empty());
        }
    }

    #[test]
    fn a6_contradiction_is_scoped_and_blocks_maintenance_and_archiving() {
        let (mut f, order) = gap(Mode::LiveControlled);
        let id = order.logical_order_id;
        let conflict = evidence(&f, &order, Kind::Expired, "1.5", "0", None);
        let before = f.core.semantic_digest();
        for field in [
            "account",
            "venue",
            "instrument",
            "client",
            "native",
            "missing",
        ] {
            let mut foreign = conflict.clone();
            match field {
                "account" => foreign.account = crate::ids::AccountId::new("foreign").unwrap(),
                "venue" => foreign.venue = VenueId::new("foreign").unwrap(),
                "instrument" => foreign.instrument = InstrumentId::new("ETHUSDT").unwrap(),
                "client" => foreign.client_order_id = "foreign".into(),
                "native" => foreign.venue_order_id = "9102".into(),
                _ => foreign.venue_order_id.clear(),
            }
            assert!(f
                .core
                .observe_terminal_dispute(&foreign, &f.logical, &f.mono)
                .is_err());
            assert!(f.core.apply_report(&foreign, &f.logical, &f.mono).is_err());
            assert_eq!(f.core.semantic_digest(), before);
            assert!(f.core.drain_events().is_empty());
        }
        assert!(f.core.apply_report(&conflict, &f.logical, &f.mono).is_err());
        assert!(f.core.terminal_disputed(&id));
        assert_eq!(f.core.drain_events().len(), 1);
        f.core
            .stop_for_command(
                "lane",
                "stop",
                "maintenance-upgrade-test",
                &f.logical,
                &f.mono,
            )
            .unwrap();
        f.core.drain_events();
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
        assert!(f
            .core
            .record_shutdown_boundary(&cut, &f.logical, &f.mono)
            .is_err());
        f.core
            .set_historical_order_reader(Arc::new(ArchiveReferenceReader::default()));
        let key = f.core.decisions.keys().next().unwrap().to_string();
        let proof = Json::object().set("decision_key", Json::str(&key));
        assert_eq!(
            f.core.archive_local_unsent(&proof, &f.logical, &f.mono),
            Ok(false)
        );
        assert!(f.core.order(&id).is_some());
        assert_eq!(f.core.archived_order_count(), 0);
    }

    #[test]
    fn a6_verified_late_overrun_records_contradiction_before_economic_event() {
        let (mut f, order) = gap(Mode::LiveControlled);
        let mut replay = f.core.clone();
        let id = order.logical_order_id;
        let fill = evidence(
            &f,
            &order,
            Kind::PartiallyFilled,
            "0.75",
            "0.075",
            Some("42"),
        );
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].payload.str_field("reason"),
            Ok("EXECUTION_EXCEEDS_TERMINAL")
        );
        assert_eq!(events[1].event_type, DomainEventType::FillApplied);
        assert!(events[1].payload.get("terminal_release").is_none());
        let entry = f.core.order(&id).unwrap();
        assert_eq!(entry.filled_qty, c("1.75"));
        assert_eq!(entry.reserved_cash, c("25.025"));
        assert_eq!(entry.fees, c("0.175"));
        replay.replay_event(&events[0]).unwrap();
        assert_eq!(replay.order(&id).unwrap().filled_qty, c("1"));
        let mut interrupted = restore(&replay);
        interrupted
            .apply_report(&fill, &f.logical, &f.mono)
            .unwrap();
        assert_eq!(interrupted.drain_events(), events[1..]);
        replay.replay_event(&events[1]).unwrap();
        let mut core = restore(&replay);
        core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        assert!(core.drain_events().is_empty());
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
    }

    #[test]
    fn a6_same_execution_can_repeat_with_a_conflicting_terminal_reason() {
        let (mut f, order) = gap(Mode::LiveControlled);
        let id = order.logical_order_id;
        let mut replay = f.core.clone();
        let repeated = evidence(&f, &order, Kind::Filled, "1", "0.1", Some("41"));
        for _ in 0..2 {
            f.core.apply_report(&repeated, &f.logical, &f.mono).unwrap();
        }
        let events = f.core.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload.str_field("reason"), Ok("TERMINAL_REASON"));
        assert_eq!(f.core.order(&id), replay.order(&id));
        assert_eq!(
            f.core.ledger().to_state_json(),
            replay.ledger().to_state_json()
        );
        replay.replay_events(&events).unwrap();
        assert_eq!(restore(&replay).semantic_digest(), f.core.semantic_digest());
        settle_detail(&mut f, &order, true);
    }

    #[test]
    fn a6_after_clean_terminal_restore_exclusivity_without_redebiting() {
        use crate::coordination::{BehaviorRule, GroupId, RuleKind};
        let mut f = fixture_with_inventory(Mode::LiveControlled, "binance", Product::Spot, false);
        let rule = BehaviorRule {
            id: "exclusive".into(),
            version: 1,
            kind: RuleKind::InFlightExclusive,
            group: GroupId::new("lane").unwrap(),
            scope: ScopeId::new("binance-BTCUSDT").unwrap(),
            members: [f.strategy.clone()].into(),
            assets: vec![],
            opportunity: None,
            release_when_settled: false,
        };
        f.core.behavior_mut().install_rules(vec![rule]).unwrap();
        let proposal = make_proposal(&f, 0, Side::Buy, "100", "2");
        let order = f
            .core
            .admit(&proposal, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        let id = order.logical_order_id;
        f.core
            .install_transport_fact(&transport_start(&f, &order, 1), &f.logical, &f.mono)
            .unwrap();
        let mut cancel = evidence(&f, &order, Kind::Canceled, "0", "0", None);
        f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        assert!(!f.core.behavior().references_order(id));
        assert!(!f.core.order_position_claims(id).unwrap()[0].1);
        assert_eq!(f.core.order(&id).unwrap().reserved_cash, Cash::ZERO);
        let mut replay = restore(&f.core);
        cancel.kind = Kind::Expired;
        assert!(f
            .core
            .observe_terminal_dispute(&cancel, &f.logical, &f.mono)
            .unwrap());
        let events = f.core.drain_events();
        assert_eq!(events.len(), 1);
        assert!(f.core.behavior().references_order(id));
        assert!(f.core.order_position_claims(id).unwrap()[0].1);
        assert_eq!(f.core.order(&id), replay.order(&id));
        assert_eq!(
            f.core.ledger().to_state_json(),
            replay.ledger().to_state_json()
        );
        replay.replay_events(&events).unwrap();
        assert_eq!(restore(&replay).semantic_digest(), f.core.semantic_digest());
    }

    #[test]
    fn a6_below_booked_or_over_limit_cannot_replace_legitimate_full_fill() {
        for qty in ["0.5", "2.1"] {
            let (mut f, order) = booked(Mode::LiveControlled);
            let id = order.logical_order_id;
            let old = f.core.order(&id).unwrap().clone();
            let mut replay = f.core.clone();
            let cancel = evidence(&f, &order, Kind::Canceled, qty, "0", None);
            assert!(f.core.apply_report(&cancel, &f.logical, &f.mono).is_err());
            assert!(f.core.terminal_disputed(&id));
            assert_eq!(f.core.order(&id), Some(&old));
            replay.replay_events(&f.core.drain_events()).unwrap();
            f.core = restore(&replay);
            let mut full = evidence(&f, &order, Kind::Filled, "1", "0.1", Some("42"));
            if qty == "2.1" {
                full.price = Price::parse("99").unwrap();
            }
            for _ in 0..2 {
                f.core.apply_report(&full, &f.logical, &f.mono).unwrap();
            }
            let events = f.core.drain_events();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_type, DomainEventType::FillApplied);
            replay.replay_events(&events).unwrap();
            assert_eq!(restore(&replay).semantic_digest(), f.core.semantic_digest());
            let entry = f.core.order(&id).unwrap();
            assert_eq!(entry.state, OrderState::Filled);
            assert_eq!(entry.filled_qty, c("2"));
            assert_eq!(entry.fees, c("0.2"));
            assert_eq!(entry.fills.len(), 2);
            assert_eq!(
                entry.reserved_cash,
                if qty == "2.1" { c("1") } else { Cash::ZERO }
            );
            assert!(f.core.order_obligation_open(entry));
            assert!(f.core.terminal_disputed(&id));
            assert!(f.core.has_unresolved_settlement());
            assert_eq!(f.core.active_orders().count(), 0);
            assert_eq!(f.core.recovery_obligations().count(), 1);
        }
    }

    #[test]
    fn a6_pending_payment_cannot_mask_a_changed_final_status_at_any_prefix() {
        let (mut f, order) = gap(Mode::Live);
        let id = order.logical_order_id;
        let mut fill = evidence(&f, &order, Kind::PartiallyFilled, "0.5", "0.05", Some("42"));
        fill.provenance = "binance:spot-full:order-transact-time".into();
        assert!(f.core.apply_report(&fill, &f.logical, &f.mono).is_err());
        f.core.drain_events();
        let pending = restore(&f.core);
        assert_eq!(pending.pending_fill_count(), 1);
        assert!(!pending.terminal_disputed(&id));
        fill.provenance = "binance:myTrades:trade-time".into();
        fill.gross_quote = Some(c("50"));
        fill.kind = Kind::Filled;
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        let events = f.core.drain_events();
        assert_eq!(events.len(), 3);
        assert_eq!(
            events[0].payload.str_field("disposition"),
            Ok("TERMINAL_DISPUTE_V1")
        );
        assert_eq!(
            events[1].payload.str_field("disposition"),
            Ok("FILL_PENDING_QUOTE")
        );
        assert_eq!(events[2].event_type, DomainEventType::FillApplied);
        for prefix in 0..=events.len() {
            let mut replay = pending.clone();
            replay.replay_events(&events[..prefix]).unwrap();
            let mut restart = restore(&replay);
            restart.apply_report(&fill, &f.logical, &f.mono).unwrap();
            assert_eq!(restart.drain_events(), events[prefix..]);
            assert_eq!(restart.semantic_digest(), f.core.semantic_digest());
            let entry = restart.order(&id).unwrap();
            assert_eq!(entry.state, OrderState::Canceled);
            assert_eq!(entry.filled_qty, c("1.5"));
            assert_eq!(entry.fees, c("0.15"));
            assert_eq!(entry.reserved_cash, c("50.05"));
            assert_eq!(entry.fills.len(), 2);
            assert!(restart.terminal_disputed(&id));
            assert_eq!(restart.pending_fill_count(), 0);
        }
    }

    #[test]
    fn a6_pending_full_receipt_cannot_post_until_native_amount_arrives() {
        let (mut f, order) = gap(Mode::Live);
        let mut replay = f.core.clone();
        let mut fill = evidence(&f, &order, Kind::PartiallyFilled, "0.5", "0.05", Some("42"));
        fill.provenance = "binance:spot-full:order-transact-time".into();
        assert!(f.core.apply_report(&fill, &f.logical, &f.mono).is_err());
        assert_eq!(f.core.pending_fill_count(), 1);
        assert!(!f.core.terminal_disputed(&order.logical_order_id));
        assert_eq!(
            f.core.order(&order.logical_order_id).unwrap().reserved_cash,
            c("100.1")
        );
        replay.replay_events(&f.core.drain_events()).unwrap();
        f.core = restore(&replay);
        fill.provenance = "binance:myTrades:trade-time".into();
        fill.gross_quote = Some(c("50"));
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(f.core.pending_fill_count(), 0);
        assert_eq!(
            f.core.order(&order.logical_order_id).unwrap().reserved_cash,
            Cash::ZERO
        );
        assert_eq!(restore(&replay).semantic_digest(), f.core.semantic_digest());
    }

    #[test]
    fn a6_unmarked_historical_expiry_replays_the_prior_lower_bound_rule() {
        let (mut f, order) = gap(Mode::LiveControlled);
        let id = order.logical_order_id;
        let expiry = evidence(&f, &order, Kind::Expired, "1.75", "0", None);
        // Historical ACK wire shape. Previous OMS preserved CANCELED and
        // increased the lower bound. A new native observation is disputed.
        let mut history = f.core.clone();
        history.next_sequence();
        history.financial_revision += 1;
        let prior = history.order(&id).unwrap();
        let event = history.issue_event(
            DomainEventType::OrderAcknowledged,
            history.acknowledgment_event_payload(prior, &expiry),
            Some(id),
            prior.attempt_id,
            None,
            Some(prior.strategy.clone()),
            &f.logical,
            &f.mono,
        );
        let mut replay = f.core.clone();
        replay.replay_event(&event).unwrap();
        let restored = restore(&replay);
        assert_eq!(restored.order(&id).unwrap().state, OrderState::Canceled);
        assert_eq!(
            restored.order(&id).unwrap().terminal_cumulative_qty,
            Some(c("1.75"))
        );
        assert!(!restored.terminal_disputed(&id));
        assert!(f.core.apply_report(&expiry, &f.logical, &f.mono).is_err());
        assert!(f.core.terminal_disputed(&id));
        assert_eq!(
            f.core.order(&id).unwrap().terminal_cumulative_qty,
            Some(c("1.5"))
        );
    }
}
