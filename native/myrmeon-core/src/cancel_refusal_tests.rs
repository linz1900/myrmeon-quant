mod cancel_refusal_controls {
    use super::cancel_binding_controls::{account, place, proposal};
    use super::*;
    use crate::event::TransportKind::{self, *};

    fn setup(mode: Mode) -> (Fixture, ApprovedOrderRef, VenueReport, EconomicCore) {
        let mut f = account(mode, Product::PredictionClaim, false);
        let replay = f.core.clone();
        let (order, ack) = place(&mut f, false, 1);
        (f, order, ack, replay)
    }

    fn request(f: &mut Fixture, order: &ApprovedOrderRef, slot: u32) -> Option<crate::cancel::CancelIntent> {
        let mut p = proposal(f, slot);
        p.actions = vec![Action::Cancel {
            venue: order.venue.clone(),
            instrument: order.instrument.clone(),
            target: order.logical_order_id,
        }];
        let mut decision = f
            .core
            .admit_inner(
                &p,
                &f.logical,
                &f.mono,
                |_| None,
                &[],
                Some(f.mono.ticks_ns + 1000),
            )
            .unwrap();
        assert!(decision.cancel_intents.len() <= 1);
        decision.cancel_intents.pop()
    }

    fn fact(
        f: &Fixture,
        order: &ApprovedOrderRef,
        attempt: SendAttemptId,
        seq: u64,
        kind: TransportKind,
    ) -> TransportFact {
        TransportFact {
            kind,
            attempt_id: attempt,
            wire_digest: attempt.0,
            ..transport_start(f, order, seq)
        }
    }

    fn install(
        f: &mut Fixture,
        order: &ApprovedOrderRef,
        attempt: SendAttemptId,
        seq: u64,
        kind: TransportKind,
    ) {
        let report = fact(f, order, attempt, seq, kind);
        f.core
            .install_transport_fact(&report, &f.logical, &f.mono)
            .unwrap();
    }

    fn confirm(
        f: &mut Fixture,
        order: &ApprovedOrderRef,
        attempt: SendAttemptId,
        native: &str,
        qty: &str,
    ) -> Result<()> {
        f.core.confirm_cancel_refusal_open(
            order.logical_order_id,
            attempt,
            native,
            Qty::parse(qty)?,
            &f.logical,
            &f.mono,
        )
    }

    fn checkpoint(f: &mut Fixture, replay: &mut EconomicCore) {
        let events = f.core.drain_events();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        for image in [
            f.core.recovery_image().unwrap(),
            replay.compact_recovery_image().unwrap(),
        ] {
            let restored = EconomicCore::from_recovery_image(image).unwrap();
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
        }
        f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    }

    fn fill(f: &mut Fixture, ack: &VenueReport, trade: &str) {
        let report = VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            native_trade_id: Some(trade.to_owned()),
            qty: Qty::parse("1").unwrap(),
            price: Price::parse("0.5").unwrap(),
            fee: Cash::parse("0.0001").unwrap(),
            gross_quote: Some(Cash::parse("0.5").unwrap()),
            ..ack.clone()
        };
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    }

    #[test]
    fn a10_refusal_needs_verified_open_and_fresh_request_across_images_and_replay() {
        for mode in [Mode::LiveControlled, Mode::Live] {
            let (mut f, order, ack, mut replay) = setup(mode);
            let id = order.logical_order_id;
            let intent = request(&mut f, &order, 2).unwrap();
            let attempt = intent.attempt();
            assert_eq!(
                intent.original_order().unwrap().venue_order_id.as_ref(),
                Some(&ack.venue_order_id)
            );
            assert!(intent.record().get("original_order").is_none());
            install(&mut f, &order, attempt, 2, CancelWriterStarted);
            assert_eq!(f.core.to_state_json().str_field("schema"), Ok(CORE_STATE_SCHEMA));
            checkpoint(&mut f, &mut replay);
            let held = f.core.order(&id).unwrap().reserved_cash;
            assert!(held.is_positive());
            install(&mut f, &order, attempt, 5, CancelRefused);
            assert_eq!(
                f.core.to_state_json().str_field("schema"),
                Ok("myrmeon-core-state/6")
            );
            assert!(!f.core.order(&id).unwrap().can_start_cancel_attempt());
            assert!(request(&mut f, &order, 3).is_none());
            checkpoint(&mut f, &mut replay);
            let before = f.core.semantic_digest();
            install(&mut f, &order, attempt, 5, CancelRefused);
            assert_eq!(f.core.semantic_digest(), before);
            confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").unwrap();
            assert_eq!(f.core.order(&id).unwrap().reserved_cash, held);
            assert!(f.core.order(&id).unwrap().can_start_cancel_attempt());
            checkpoint(&mut f, &mut replay);
            confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").unwrap();
            assert_eq!(f.core.pending_event_count(), 0);
            assert!(request(&mut f, &order, 2).is_none());
            assert!(request(&mut f, &order, 3).is_none());
            let mut local = f.core.order(&id).unwrap().clone();
            assert!(crate::cancel::record_attempt(&mut local, attempt).is_err());
            let next = request(&mut f, &order, 4).unwrap().attempt();
            assert_ne!(attempt, next);
            assert!(request(&mut f, &order, 4).is_none());
            assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").is_err());
            let old = fact(&f, &order, attempt, 6, CancelWriterStarted);
            assert!(f.core.install_transport_fact(&old, &f.logical, &f.mono).is_err());
            install(&mut f, &order, next, 6, CancelWriterStarted);
            install(&mut f, &order, next, 7, CancelPossiblySent);
            assert!(confirm(&mut f, &order, next, &ack.venue_order_id, "0").is_err());
            assert!(!f.core.order(&id).unwrap().can_start_cancel_attempt());
            assert_eq!(f.core.order(&id).unwrap().reserved_cash, held);
            checkpoint(&mut f, &mut replay);
        }
    }

    #[test]
    fn a10_partial_exact_bookings_and_later_fills_leave_historical_proof_intact() {
        let (mut f, order, mut ack, mut replay) = setup(Mode::LiveControlled);
        let id = order.logical_order_id;
        fill(&mut f, &ack, "pm-trade-1");
        let intent = request(&mut f, &order, 2).unwrap();
        assert_eq!(intent.original_order().unwrap().fills.len(), 1);
        assert!(intent.execution().filled.is_positive());
        assert_eq!(intent.execution().filled, f.core.order(&id).unwrap().filled_qty);
        assert!(intent.record().get("execution").is_none());
        let attempt = intent.attempt();
        install(&mut f, &order, attempt, 2, CancelWriterStarted);
        install(&mut f, &order, attempt, 3, CancelRefused);
        let before = f.core.order(&id).unwrap().clone();
        assert!(before.reserved_cash.is_positive());
        for qty in ["0", "2", "10"] {
            assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, qty).is_err());
        }
        assert!(confirm(&mut f, &order, attempt, &format!("0x{}", "ef".repeat(32)), "1").is_err());
        let key = Digest::of(b"unsettled");
        f.core
            .pending_fills
            .insert(key, (id, ack.clone(), PendingStamp::from(1)));
        assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "1").is_err());
        f.core.pending_fills.remove(&key);
        f.core.account_observations.unclaimed.insert(
            key,
            Json::object().set("venue_order_id", Json::str(&ack.venue_order_id)),
        );
        assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "1").is_err());
        f.core.account_observations.unclaimed.remove(&key);
        assert_eq!(&before, f.core.order(&id).unwrap());
        confirm(&mut f, &order, attempt, &ack.venue_order_id, "1").unwrap();
        let current = f.core.order(&id).unwrap();
        assert!(current.can_start_cancel_attempt());
        assert_eq!(
            (current.reserved_cash, current.fees, &current.fills),
            (before.reserved_cash, before.fees, &before.fills)
        );
        checkpoint(&mut f, &mut replay);
        fill(&mut f, &ack, "pm-trade-2");
        ack.kind = VenueReportKind::Canceled;
        ack.qty = Qty::parse("2").unwrap();
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        let current = f.core.order(&id).unwrap();
        assert_eq!(current.filled_qty, Cash::parse("2").unwrap());
        assert_eq!(current.fees, Cash::parse("0.0002").unwrap());
        assert_eq!(current.reserved_cash, Cash::ZERO);
        assert!(!current.can_start_cancel_attempt());
        checkpoint(&mut f, &mut replay);
    }

    #[test]
    fn a10_writer_scope_missing_hash_lost_delivery_and_racing_terminal_fail_closed() {
        let (mut f, order, mut ack, mut replay) = setup(Mode::LiveControlled);
        let id = order.logical_order_id;
        let attempt = request(&mut f, &order, 2).unwrap().attempt();
        let refused = fact(&f, &order, attempt, 4, CancelRefused);
        assert!(f
            .core
            .install_transport_fact(&refused, &f.logical, &f.mono)
            .is_err());
        install(&mut f, &order, attempt, 2, CancelWriterStarted);
        for malformed in [
            TransportFact {
                writer_sequence: 0,
                ..refused.clone()
            },
            TransportFact {
                writer_id: String::new(),
                ..refused.clone()
            },
            TransportFact {
                wire_digest: Digest::ZERO,
                ..refused.clone()
            },
            TransportFact {
                causal_ref: Some(attempt.0),
                ..refused.clone()
            },
            TransportFact {
                kind: CancelRefusedOpen,
                ..refused.clone()
            },
        ] {
            assert!(f
                .core
                .install_transport_fact(&malformed, &f.logical, &f.mono)
                .is_err());
        }
        let started = f.core.clone();
        for lost in [CancelHandedOff, CancelPossiblySent] {
            install(&mut f, &order, attempt, 3, lost);
            assert!(f
                .core
                .install_transport_fact(&refused, &f.logical, &f.mono)
                .is_err());
            assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").is_err());
            assert!(request(&mut f, &order, 3).is_none());
            f.core = started.clone();
        }
        f.core.orders.get_mut(&id).unwrap().venue_order_id = None;
        install(&mut f, &order, attempt, 4, CancelRefused);
        assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").is_err());
        f.core = started;
        ack.kind = VenueReportKind::Canceled;
        f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.order(&id).unwrap().reserved_cash, Cash::ZERO);
        let ledger = f.core.ledger.to_state_json();
        install(&mut f, &order, attempt, 4, CancelRefused);
        assert_eq!(ledger, f.core.ledger.to_state_json());
        assert!(confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").is_err());
        assert!(!f.core.order(&id).unwrap().can_start_cancel_attempt());
        checkpoint(&mut f, &mut replay);

        let mut spot = account(Mode::LiveControlled, Product::Spot, false);
        let (order, _) = place(&mut spot, false, 1);
        let intent = request(&mut spot, &order, 2).unwrap();
        assert!(intent.original_order().is_none());
        install(&mut spot, &order, intent.attempt(), 2, CancelWriterStarted);
        let refused = fact(&spot, &order, intent.attempt(), 3, CancelRefused);
        assert!(spot
            .core
            .install_transport_fact(&refused, &spot.logical, &spot.mono)
            .is_err());
    }

    #[test]
    fn a10_replay_rejects_rehashed_malformed_facts_and_resealed_downgrades() {
        let (mut f, order, ack, mut replay) = setup(Mode::LiveControlled);
        let attempt = request(&mut f, &order, 2).unwrap().attempt();
        install(&mut f, &order, attempt, 2, CancelWriterStarted);
        checkpoint(&mut f, &mut replay);
        install(&mut f, &order, attempt, 3, CancelRefused);
        confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").unwrap();
        let events = f.core.drain_events();
        assert_eq!(events.len(), 2);
        for event in events {
            let mut altered = event.clone();
            altered.attempt_ref = None;
            altered.event_id = altered.compute_event_id();
            assert!(replay.replay_event(&altered).is_err());
            for (key, value) in [
                ("wire_digest", Json::str(Digest::ZERO.hex())),
                ("unexpected", Json::Bool(true)),
                ("writer_sequence", Json::int(-1)),
                ("causal_ref", Json::str(Digest::ZERO.hex())),
            ] {
                let mut altered = event.clone();
                altered.payload = altered.payload.set(key, value);
                altered.payload_digest = Digest::of_json(&altered.payload);
                altered.event_id = altered.compute_event_id();
                assert!(replay.replay_event(&altered).is_err(), "{key}");
            }
            if event.payload.str_field("kind") == Ok("CANCEL_REFUSED_OPEN") {
                let fact = TransportFact::from_json(&event.payload).unwrap();
                assert!(replay.install_transport_fact(&fact, &f.logical, &f.mono).is_err());
                let mut altered = event.clone();
                altered.payload = altered.payload.set("kind", Json::str("CANCEL_PROVEN_NOT_SENT"));
                altered.payload_digest = Digest::of_json(&altered.payload);
                altered.event_id = altered.compute_event_id();
                assert!(replay.replay_event(&altered).is_err());
            }
            replay.replay_event(&event).unwrap();
            assert_eq!(
                replay.replay_event(&event).unwrap().disposition,
                ReplayDisposition::Duplicate
            );
        }
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
        let state = f.core.semantic_snapshot();
        let seal = |body: Json| {
            let digest = Digest::of_json(&body);
            body.set("digest", Json::str(digest.hex()))
        };
        assert!(EconomicCore::from_state_json(&seal(state.clone())).is_ok());
        let downgraded = state.clone().set("schema", Json::str(CORE_STATE_SCHEMA));
        assert!(EconomicCore::from_state_json(&seal(downgraded.clone())).is_err());
        let Json::Object(mut fields) = downgraded else {
            unreachable!()
        };
        fields.remove("cancel_refusals_v1");
        assert!(EconomicCore::from_state_json(&seal(Json::Object(fields))).is_err());
        let mut rows = state
            .get("cancel_refusals_v1")
            .unwrap()
            .as_array()
            .unwrap()
            .to_vec();
        rows[0] = rows[0].clone().set("verified_cumulative", Json::str("1"));
        assert!(
            EconomicCore::from_state_json(&seal(state.set("cancel_refusals_v1", Json::array(rows)))).is_err()
        );
    }
    #[test]
    fn a10_operator_retries_once_only_with_new_command_after_a_proved_refusal() {
        let mut f = account(Mode::LiveControlled, Product::PredictionClaim, true);
        let mut replay = f.core.clone();
        let (order, ack) = place(&mut f, true, 1);
        let id = order.logical_order_id;
        let cancel = |f: &mut Fixture, key: &str| {
            let fingerprint = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
            f.core.operator_cancel(
                &order.strategy_instance,
                id,
                order.auth_generation,
                fingerprint,
                key,
                Digest::of(key.as_bytes()),
                f.mono.ticks_ns + 100,
                &f.logical,
                &f.mono,
            )
        };
        let (seq, intent) = cancel(&mut f, "manual-1").unwrap();
        let attempt = intent.unwrap().attempt();
        install(&mut f, &order, attempt, 2, CancelWriterStarted);
        install(&mut f, &order, attempt, 3, CancelRefused);
        assert!(cancel(&mut f, "manual-2").is_err());
        assert!(!f.core.desk_risk_clear());
        checkpoint(&mut f, &mut replay);
        confirm(&mut f, &order, attempt, &ack.venue_order_id, "0").unwrap();
        assert!(!f.core.desk_risk_clear());
        checkpoint(&mut f, &mut replay);
        assert_eq!(cancel(&mut f, "manual-1").unwrap(), (seq, None));
        let next = cancel(&mut f, "manual-2").unwrap().1.unwrap().attempt();
        assert_ne!(attempt, next);
        assert!(cancel(&mut f, "manual-2").unwrap().1.is_none());
        install(&mut f, &order, next, 4, CancelWriterStarted);
        install(&mut f, &order, next, 5, CancelHandedOff);
        checkpoint(&mut f, &mut replay);
        assert_eq!(cancel(&mut f, "manual-1").unwrap(), (seq, None));
        assert!(cancel(&mut f, "manual-2").unwrap().1.is_none());
        assert!(cancel(&mut f, "manual-3").is_err());
    }
}
