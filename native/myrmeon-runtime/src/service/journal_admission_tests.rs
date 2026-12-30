// Reuse the Service simulation with the real Core, outbox, ACK handlers and
// Gateway writer. The only peer is the in-memory Venue in operator_sim_tests.
#[cfg(feature = "capital-controlled-fixtures")]
mod journal_admission {
    use super::*;

    const ID: &str = "b2-ticket";
    const PRODUCTS: [Product; 2] = [Product::Spot, Product::PredictionClaim];

    include!("waiting_tests.rs");

    #[test]
    fn b2_all_current_session_ahead_claims_stay_blocked_after_welcome() {
        for (produced, received, durable, stale, code) in [
            (2, 3, 3, false, "DURABLE_AHEAD_OF_PRODUCED"),
            (2, 3, 2, false, "RECEIVED_AHEAD_OF_PRODUCED"),
            (2, 1, 2, false, "DURABLE_AHEAD_OF_RECEIVED"),
            (3, 2, 3, false, "DURABLE_AHEAD_OF_RECEIVED"),
            (3, 3, 3, false, "AHEAD_OF_APPEND"),
            (2, 3, 3, true, "STALE_SESSION"),
            (3, 2, 3, true, "STALE_SESSION"),
        ] {
            let mut sim = manual(Product::Spot);
            submit(&mut sim.rt, ID);
            let _lost = take_append(&sim);
            dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
            let expected = sim.rt.journal.append_message().unwrap();
            reconnect(&mut sim, &expected, "current");
            assert_eq!(sim.rt.journal_awaiting_ack, Some(2));
            if produced == 3 {
                submit(&mut sim.rt, "third");
            }
            assert_eq!(sim.rt.journal.produced_prefix(), produced);
            let all = sim.rt.journal.append_message().unwrap();
            let mut claim = protocol::journal_ack_from(&ack_for(&sim.rt, &all, durable)).unwrap();
            claim.received_prefix = received;
            if stale {
                claim.session_id = JOURNAL.into();
            }
            let bytes = sim.rt.journal.pending_bytes();
            handle_journal_ack_frame(&mut sim.rt, &protocol::journal_ack_message(&claim));
            assert_eq!(sim.rt.journal_ack_rejections.get(code), Some(&1));
            assert_eq!(sim.rt.journal_integrity_fault, (!stale).then_some(code));
            assert_eq!(sim.rt.journal.durable_prefix(), 0);
            assert_eq!(sim.rt.journal.pending_bytes(), bytes);
            assert_eq!(sim.rt.journal.released_events_total(), 0);
            assert!(matches!(sim.wire.try_recv(), Ok(JournalWire::Reconnect)));
            assert!(journal_admission_blocked(&sim.rt));
            handle_journal_session_lost(&mut sim.rt);
            sim.rt.journal_retry_after = None;
            handle_journal_welcome(
                &mut sim.rt,
                &protocol::message(protocol::WELCOME).set("session", Json::str("renewed")),
            );
            journal_retry_tick(&mut sim.rt);
            let fresh = ack_for(&sim.rt, &all, produced);
            if stale {
                assert_eq!(take_append(&sim), all);
                handle_journal_ack_frame(&mut sim.rt, &fresh);
                assert_eq!(sim.rt.journal.durable_prefix(), produced);
                assert!(!journal_admission_blocked(&sim.rt));
            } else {
                assert!(sim.wire.try_recv().is_err());
                assert_eq!(journal_admission_denial(&sim.rt, 0), Some(code));
                handle_journal_ack_frame(&mut sim.rt, &fresh);
                assert_eq!(sim.rt.journal_integrity_fault, Some(code));
                assert_eq!(sim.rt.journal.durable_prefix(), 0);
                assert_eq!(sim.rt.journal.pending_bytes(), bytes);
                assert_eq!(sim.rt.journal.released_events_total(), 0);
                assert_eq!(sim.rt.journal.append_message(), Some(all));
                assert!(journal_admission_blocked(&sim.rt));
            }
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
        }
    }

    #[test]
    fn b2_ack_cannot_consume_produced_but_untransmitted_suffix() {
        let mut sim = manual(Product::Spot);
        submit(&mut sim.rt, ID);
        let _outstanding = take_append(&sim);
        dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
        submit(&mut sim.rt, "independent");
        assert_eq!(sim.rt.journal_awaiting_ack, Some(1));
        assert_eq!(sim.rt.journal.produced_prefix(), 3);
        let unsent = sim.rt.journal.append_message().unwrap();
        let ahead = ack_for(&sim.rt, &unsent, 3);
        handle_journal_ack_frame(&mut sim.rt, &ahead);
        assert_eq!(sim.rt.journal_integrity_fault, Some("AHEAD_OF_APPEND"));
        assert_eq!(sim.rt.journal.durable_prefix(), 0);
        assert_eq!(sim.rt.journal.retained_count(), 3);
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }

    #[test]
    fn b2_refused_batch_never_uses_the_following_ack_or_a_new_session_to_clear_conflict() {
        for code in [
            "CONFLICT",
            "EPOCH_MISMATCH",
            "STALE_EPOCH_STATE",
            "PG_UNAVAILABLE",
        ] {
            let mut sim = manual(Product::Spot);
            submit(&mut sim.rt, ID);
            let frame = take_append(&sim);
            let trailing = ack_for(&sim.rt, &frame, 1);
            let Event::JournalError(reason) =
                journal_reply(protocol::error_message(code, "fixture"))
            else {
                panic!("error consumed as ACK");
            };
            handle_journal_error(&mut sim.rt, reason);
            if code != "PG_UNAVAILABLE" {
                handle_journal_ack_frame(&mut sim.rt, &trailing);
                assert_eq!(sim.rt.journal.released_events_total(), 0);
            }
            handle_journal_session_lost(&mut sim.rt);
            sim.rt.journal_retry_after = None;
            handle_journal_welcome(
                &mut sim.rt,
                &protocol::message(protocol::WELCOME).set("session", Json::str("fresh")),
            );
            journal_retry_tick(&mut sim.rt);
            let fresh = ack_for(&sim.rt, &frame, 1);
            if code == "PG_UNAVAILABLE" {
                assert_eq!(take_append(&sim), frame);
                handle_journal_ack_frame(&mut sim.rt, &fresh);
                assert_eq!(sim.rt.journal.released_events_total(), 1);
                assert!(!journal_admission_blocked(&sim.rt));
            } else {
                assert!(sim.wire.try_recv().is_err());
                handle_journal_ack_frame(&mut sim.rt, &fresh);
                assert_eq!(journal_admission_denial(&sim.rt, 0), Some(code));
                assert_eq!(
                    journal_status(&sim.rt).str_field("integrity_fault"),
                    Ok(code)
                );
                assert_eq!(sim.rt.journal.durable_prefix(), 0);
                assert_eq!(sim.rt.journal.released_events_total(), 0);
                assert_eq!(sim.rt.journal.retained_count(), 1);
                assert_eq!(sim.rt.journal.append_message(), Some(frame));
            }
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
        }
    }

    fn limit(sim: &mut Sim, count: usize) {
        let outbox = std::mem::replace(&mut sim.rt.journal, JournalOutbox::new("fixture", 1));
        sim.rt.journal = outbox.with_max_retained(count);
    }

    #[test]
    fn b2_reserve_applies_to_the_whole_batch_after_welcome_or_receive_only_ack() {
        let mut sim = manual(Product::Spot);
        limit(&mut sim, JOURNAL_NEW_RISK_RESERVE + 3);
        assert_eq!(journal_admission_denial(&sim.rt, 2), None);
        assert_eq!(
            journal_admission_denial(&sim.rt, 3),
            Some("INSUFFICIENT_HEADROOM")
        );
        submit(&mut sim.rt, ID);
        let first = take_append(&sim);
        limit(&mut sim, JOURNAL_NEW_RISK_RESERVE + 1);
        reconnect(&mut sim, &first, "headroom");
        assert_eq!(journal_headroom(&sim.rt), 0);
        let recv = ack_for(&sim.rt, &first, 0);
        let bytes = sim.rt.journal.pending_bytes();
        handle_journal_ack_frame(&mut sim.rt, &recv);
        assert_eq!(sim.rt.journal.pending_bytes(), bytes);
        assert_eq!(sim.rt.journal.retained_count(), 1);
        assert_eq!(
            journal_admission_denial(&sim.rt, 0),
            Some("INSUFFICIENT_HEADROOM")
        );
        personal::advance(&mut sim.rt);
        assert!(sim.rt.core().personal_order_ref(ID).is_none());
        sim.rt.journal_retry_after = None;
        journal_retry_tick(&mut sim.rt);
        assert_eq!(take_append(&sim), first);
        let durable = ack_for(&sim.rt, &first, 1);
        handle_journal_ack_frame(&mut sim.rt, &durable);
        assert_eq!(journal_headroom(&sim.rt), 1);
        assert_eq!(journal_admission_denial(&sim.rt, 0), None);
        assert_eq!(
            journal_admission_denial(&sim.rt, 1),
            Some("INSUFFICIENT_HEADROOM")
        );
        personal::advance(&mut sim.rt);
        assert!(sim.rt.core().personal_order_ref(ID).is_none());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        limit(&mut sim, JOURNAL_NEW_RISK_RESERVE + 2);
        personal::advance(&mut sim.rt);
        assert!(sim.rt.core().personal_order_ref(ID).is_some());
        assert_eq!(
            sim.rt.journal.remaining_capacity(),
            JOURNAL_NEW_RISK_RESERVE
        );
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }

    #[test]
    fn b2_deferred_withdrawal_cannot_disappear_behind_a_current_outbox() {
        let mut sim = manual(Product::PredictionClaim);
        submit(&mut sim.rt, ID);
        limit(&mut sim, 1);
        dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
        assert_eq!(sim.rt.journal_deferred.len(), 1);
        sim.ack();
        assert_eq!(
            sim.rt.journal.durable_prefix(),
            sim.rt.journal.produced_prefix()
        );
        assert_eq!(journal_status(&sim.rt).bool_field("caught_up"), Ok(false));
        assert_eq!(
            journal_admission_denial(&sim.rt, 0),
            Some("DEFERRED_EVENTS")
        );
        journal_retry_tick(&mut sim.rt);
        sim.ack();
        assert_eq!(journal_status(&sim.rt).bool_field("caught_up"), Ok(true));
        assert_eq!(sim.rt.journal.released_events_total(), 2);
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }

    #[test]
    fn b2_old_session_or_conflicting_digest_never_releases_a_request() {
        for old in [false, true] {
            let mut sim = manual(Product::Spot);
            submit(&mut sim.rt, ID);
            let batch = take_append(&sim);
            let old_ack = ack_for(&sim.rt, &batch, 1);
            reconnect(&mut sim, &batch, "new-session");
            let bad = if old {
                old_ack
            } else {
                let mut ack = protocol::journal_ack_from(&ack_for(&sim.rt, &batch, 1)).unwrap();
                ack.verified_digest = Digest::of(b"wrong");
                protocol::journal_ack_message(&ack)
            };
            handle_journal_ack_frame(&mut sim.rt, &bad);
            assert_eq!(sim.rt.journal.session_id(), None);
            assert_eq!(sim.rt.journal.durable_prefix(), 0);
            assert_eq!(sim.rt.journal.released_events_total(), 0);
            assert_eq!(sim.rt.journal.retained_count(), 1);
            assert!(journal_admission_blocked(&sim.rt));
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
        }
    }

    #[test]
    fn b2_cold_replay_of_either_committed_barrier_never_recreates_a_send() {
        for product in PRODUCTS {
            for installed in [false, true] {
                let mut sim = manual(product);
                submit(&mut sim.rt, ID);
                let mut events = if installed {
                    let mut log = sim.ack_events();
                    personal::advance(&mut sim.rt);
                    assert!(personal_gateway::drain_pending(&sim.rt));
                    log.extend(protocol::journal_append_from(&take_append(&sim)).unwrap().2);
                    log
                } else {
                    protocol::journal_append_from(&take_append(&sim)).unwrap().2
                };
                let last = events.last().unwrap();
                let (seq, digest) = (last.sequence, last.event_id);
                assert_eq!(sim.rt.gateway.attempted_count(), 0);
                drop(sim);

                // Commit was successful but the original writer did not see its ACK.
                // Fresh Service state contains no pending Gateway permissions.
                let mut next = manual(product);
                let rt = &mut next.rt;
                rt.core_mut().replay_events(&events).unwrap();
                rt.journal.resume_from_durable(seq, digest).unwrap();
                handle_journal_welcome(
                    rt,
                    &protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)),
                );
                assert!(!personal_gateway::drain_pending(rt));
                personal::advance(rt);
                personal_gateway::release_confirmed(rt);
                if installed {
                    let status = dispatch(rt, command(ID, "STATUS")).unwrap();
                    assert_eq!(status.str_field("state"), Ok("UNKNOWN"));
                    assert_eq!(status.str_field("delivery"), Ok("POSSIBLY_SENT"));
                    assert_eq!(status.bool_field("funds_reserved"), Ok(true));
                } else {
                    events.extend(next.ack_events());
                    let status = dispatch(&mut next.rt, command(ID, "STATUS")).unwrap();
                    assert_eq!(status.str_field("state"), Ok("REJECTED"));
                    assert_eq!(status.str_field("reason"), Ok("RESTART_REVIEW_REQUIRED"));
                }
                personal::advance(&mut next.rt);
                assert_eq!(next.rt.gateway.attempted_count(), 0);
                assert!(next.cancels.try_recv().is_err());
            }
        }
    }

    #[test]
    fn b2_stop_and_original_deadline_win_at_either_barrier() {
        for product in PRODUCTS {
            for installed in [false, true] {
                for expired in [false, true] {
                    let mut sim = manual(product);
                    submit(&mut sim.rt, ID);
                    if installed {
                        sim.ack();
                    }
                    if expired {
                        let deadline = sim
                            .rt
                            .core()
                            .personal_terms(ID)
                            .unwrap()
                            .str_field("deadline_ns")
                            .unwrap()
                            .parse::<i64>()
                            .unwrap();
                        // Leave a one-nanosecond original send window at admission.
                        sim.rt.logical_horizon = deadline - i64::from(installed);
                    }
                    if installed {
                        personal::advance(&mut sim.rt);
                        assert!(personal_gateway::drain_pending(&sim.rt));
                    }
                    if !expired {
                        shutdown_stop(&mut sim.rt, "b2-stop", "safety-stop");
                        assert!(sim.rt.gateway.is_stopped());
                    }
                    sim.ack();
                    personal::advance(&mut sim.rt);
                    assert!(!personal_gateway::drain_pending(&sim.rt));
                    if installed {
                        let order = sim.rt.core().personal_order_ref(ID).unwrap();
                        assert_eq!(
                            sim.rt.core().order(&order.logical_order_id).unwrap().state,
                            myrmeon_core::oms::OrderState::ProvenNotSent
                        );
                    } else {
                        assert!(sim.rt.core().personal_order_ref(ID).is_none());
                        let terminal = sim.rt.core().personal_request(ID).unwrap();
                        assert_eq!(
                            terminal.str_field("request"),
                            Ok(if expired { "EXPIRED" } else { "REJECTED" })
                        );
                    }
                    assert_eq!(sim.rt.gateway.attempted_count(), 0);
                    assert!(sim.cancels.try_recv().is_err());
                }
            }
        }
    }

    #[test]
    fn b2_withdrawal_preserved_across_reconnect_and_an_independent_request() {
        for product in PRODUCTS {
            let mut sim = manual(product);
            submit(&mut sim.rt, ID);
            let status = dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
            assert_eq!(
                status.str_field("journal_barrier"),
                Ok("REQUEST_TRANSITION")
            );
            assert_eq!(status.bool_field("withdrawable"), Ok(false));
            submit(&mut sim.rt, "independent");
            let _lost = take_append(&sim);
            handle_journal_session_lost(&mut sim.rt);
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            sim.rt.journal_retry_after = None;
            handle_journal_welcome(
                &mut sim.rt,
                &protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)),
            );
            sim.ack();
            personal::advance(&mut sim.rt);
            let withdrawn = dispatch(&mut sim.rt, command(ID, "STATUS")).unwrap();
            assert_eq!(withdrawn.str_field("state"), Ok("WITHDRAWN"));
            assert!(sim.rt.core().personal_order_ref(ID).is_none());
            assert!(sim.rt.core().personal_order_ref("independent").is_some());
            sim.ack();
            assert_eq!(
                sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
                "simulated-placement"
            );
            assert_eq!(sim.rt.gateway.attempted_count(), 1);
        }
    }

    fn manual(product: Product) -> Sim {
        let mut sim = Sim::product_fixture(product, false, None, true);
        let rt = &mut sim.rt;
        rt.config.allocations[0].0 = "desk-tickets".into();
        rt.config.execution_authorizations.clear();
        rt.config.execution_risk = Some(
            Json::object()
                .set("manual_operator", Json::str("private-operator"))
                .set("account_watch", Json::Bool(true)),
        );
        rt.config.recovery = Some(Json::object());
        rt.config.capital_fixture = Some((Digest::of(b"b2"), sim._scratch.0.clone()));
        rt.config.limits.price_band_bps = None;
        rt.config.limits.max_position_notional = Cash::ZERO;
        rt.config.opening_book = rt.config.desktop_opening();
        rt.capital_owner = Some(capital::Owner::new(
            String::new(),
            mpsc::channel().0,
            true,
            None,
            Some(Digest::of(b"fixture")),
            None,
        ));
        let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
        rt.domains = domains;
        rt.risk_domain = lanes.pop().unwrap();
        rt.gateway.authorize_strategy("desk-tickets");
        observe(rt, "10000", Cash::ZERO);
        await_match(rt);
        assert!(rt.config.manual_orders_authorized());
        sim
    }

    fn command(id: &str, op: &str) -> Json {
        Json::object()
            .set("request_id", Json::str(id))
            .set("operation", Json::str(op))
    }

    fn dispatch(rt: &mut Runtime, request: Json) -> Result<Json> {
        personal::dispatch(
            rt,
            &Json::object()
                .set("principal", Json::str("private-operator"))
                .set("request", request),
        )
    }

    fn submit(rt: &mut Runtime, id: &str) -> Json {
        let mono = rt.authority.now();
        let now = rt.visible_time(&mono, None).ticks_ns;
        dispatch(rt, submission(rt.config.product, id, now + 30_000_000_000)).unwrap()
    }

    fn submission(product: Product, id: &str, deadline: i64) -> Json {
        let order = if product == Product::Spot {
            Json::parse(r#"{"venue":"binance","product":"SPOT","instrument":"BTCUSDT","side":"BUY","order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"1","price":"10","max_order":"11","fee_upper_bps":1000}"#).unwrap()
        } else {
            Json::parse(r#"{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"synthetic-outcome","side":"BUY","order_type":"GTC","quantity_kind":"SHARES","quantity":"10","price":"0.5","fee_upper_bps":1000}"#).unwrap()
        };
        let terms = Json::parse(r#"{"schema":"myrmeon-order-request/2","account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"UNTIL_DEADLINE"}"#).unwrap()
            .set("request_id", Json::str(id))
            .set("deadline_ns", Json::str(deadline.to_string()))
            .set("order", order);
        command(id, "SUBMIT")
            .set("review_sha256", Json::str(Digest::of_json(&terms).hex()))
            .set("terms", terms)
    }

    fn take_append(sim: &Sim) -> Json {
        let JournalWire::Append(frame) = sim.wire.try_recv().unwrap() else {
            panic!("expected append")
        };
        frame
    }

    fn ack_for(rt: &Runtime, frame: &Json, durable: u64) -> Json {
        let (stream_id, epoch, events) = protocol::journal_append_from(frame).unwrap();
        let digest = events
            .iter()
            .find(|event| event.sequence == durable)
            .map_or_else(|| rt.journal.durable_digest(), |event| event.event_id);
        protocol::journal_ack_message(&JournalAck {
            session_id: rt.journal.session_id().unwrap().to_owned(),
            stream_id,
            epoch,
            received_prefix: events.last().unwrap().sequence,
            durable_prefix: durable,
            verified_digest: digest,
        })
    }

    fn reconnect(sim: &mut Sim, frame: &Json, session: &str) {
        handle_journal_session_lost(&mut sim.rt);
        assert!(journal_admission_blocked(&sim.rt));
        sim.rt.journal_retry_after = None;
        handle_journal_welcome(
            &mut sim.rt,
            &protocol::message(protocol::WELCOME).set("session", Json::str(session)),
        );
        assert_eq!(&take_append(sim), frame);
        let status = journal_status(&sim.rt);
        assert_eq!(status.bool_field("session_connected"), Ok(true));
        assert_eq!(status.bool_field("caught_up"), Ok(false));
        assert_eq!(status.get("last_ack_durable_advance"), Some(&Json::Null));
    }

    #[test]
    fn b2_hold_and_lose_each_ack_before_one_dispatch() {
        for product in PRODUCTS {
            let mut sim = manual(product);
            let status = submit(&mut sim.rt, ID);
            assert_eq!(status.str_field("journal_barrier"), Ok("REQUEST"));
            assert_eq!(status.bool_field("withdrawable"), Ok(true));
            let first = take_append(&sim);
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.core().personal_order_ref(ID), None);
            reconnect(&mut sim, &first, "request-retry");
            let received = ack_for(&sim.rt, &first, sim.rt.journal.durable_prefix());
            handle_journal_ack_frame(&mut sim.rt, &received);
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.core().personal_order_ref(ID), None);
            let status = journal_status(&sim.rt);
            assert_eq!(status.int_field("last_ack_durable_advance"), Ok(0));
            assert_eq!(status.bool_field("caught_up"), Ok(false));
            assert!(!journal_admission_blocked(&sim.rt));
            let seq = sim.rt.core().personal_sequence(ID).unwrap();
            let first_ack = ack_for(&sim.rt, &first, seq);
            sim.rt.journal_retry_after = None;
            journal_retry_tick(&mut sim.rt);
            assert_eq!(take_append(&sim), first);
            handle_journal_ack_frame(&mut sim.rt, &first_ack);
            assert_eq!(sim.rt.core().personal_order_ref(ID), None);
            personal::advance(&mut sim.rt);
            let status = dispatch(&mut sim.rt, command(ID, "STATUS")).unwrap();
            assert_eq!(
                status.str_field("journal_barrier"),
                Ok("INSTALLED_ORDER"),
                "{product:?} {status:?}"
            );
            assert_eq!(status.bool_field("withdrawable"), Ok(false));
            // Conditional withdrawal is idempotent once WAITING has ended.
            let late = dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
            assert_eq!(late, status);
            let installed = take_append(&sim);
            reconnect(&mut sim, &installed, "installed-retry");
            let seq = sim.rt.core().personal_order_sequence(ID).unwrap();
            let partial = ack_for(&sim.rt, &installed, seq - 1);
            handle_journal_ack_frame(&mut sim.rt, &partial);
            let status = dispatch(&mut sim.rt, command(ID, "STATUS")).unwrap();
            assert_eq!(status.str_field("journal_barrier"), Ok("INSTALLED_ORDER"));
            assert_eq!(status.str_field("delivery"), Ok("NOT_STARTED"));
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            assert!(sim.cancels.try_recv().is_err());
            let last = take_append(&sim);
            let last_ack = ack_for(&sim.rt, &last, seq);
            handle_journal_ack_frame(&mut sim.rt, &last_ack);
            assert_eq!(
                sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
                "simulated-placement"
            );
            handle_journal_ack_frame(&mut sim.rt, &last_ack);
            personal::advance(&mut sim.rt);
            assert!(!personal_gateway::drain_pending(&sim.rt));
            assert_eq!(sim.rt.gateway.attempted_count(), 1);
            assert!(sim.cancels.try_recv().is_err());
            let status = writer_status(&sim.rt);
            assert_eq!(status.int_field("live_durable_prefix"), Ok(seq as i64));
            assert_eq!(status.int_field("restore_durable_prefix"), Ok(0));
            assert_eq!(
                status.get("journal").unwrap().bool_field("caught_up"),
                Ok(true)
            );
        }
    }
}
