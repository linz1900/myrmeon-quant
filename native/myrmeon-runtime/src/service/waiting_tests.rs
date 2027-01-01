mod waiting {
    use super::*;
    use myrmeon_core::time::FixedAuthorityClock;

    const WALL: i64 = 1_900_000_000_000_000_000;
    const TTL: i64 = 30_000_000_000;
    const OTHER: &str = "independent";

    // Control request time only. The in-memory Gateway keeps its own writer
    // clock and executes its normal authority and first-write checks.
    fn tick(rt: &mut Runtime, ns: i64) {
        rt.personal.fixed_clock = Some(FixedAuthorityClock::new(MonoTime::new("operator-sim", ns)));
    }

    fn owner(product: Product) -> Sim {
        let mut sim = manual(product);
        sim.rt.start_mono = 0;
        sim.rt.start_wall = WALL;
        sim.rt.logical_horizon = WALL;
        tick(&mut sim.rt, 1);
        sim
    }

    fn reads(rt: &mut Runtime, count: usize, id: &str, ns: i64) {
        tick(rt, ns);
        let snapshot = |rt: &Runtime| {
            (
                rt.logical_horizon,
                rt.core().semantic_digest(),
                rt.core().seq(),
                rt.journal.produced_prefix(),
                rt.journal.durable_prefix(),
                rt.journal.pending_bytes(),
                personal_gateway::drain_pending(rt),
                rt.gateway.attempted_count(),
            )
        };
        let before = snapshot(rt);
        let preview =
            submission(rt.config.product, id, WALL + TTL).set("operation", Json::str("PREVIEW"));
        let activity = command("activity", "ACCOUNT_ACTIVITY")
            .set("account_id", Json::str(&rt.config.account));
        for _ in 0..count {
            let row = dispatch(rt, command(id, "STATUS"));
            let review = dispatch(rt, preview.clone());
            if rt.economic_restore_complete {
                assert_eq!(row.unwrap().str_field("request_id"), Ok(id));
                let review = review.unwrap();
                assert_eq!(review.get("review_sha256"), preview.get("review_sha256"));
                if ns >= TTL {
                    assert_eq!(review.str_field("reason"), Ok("REQUEST_EXPIRED"));
                }
            } else {
                assert!(row.is_err() && review.is_err());
            }
            assert_eq!(
                dispatch(rt, activity.clone()).unwrap().str_field("status"),
                Ok("OK")
            );
        }
        assert_eq!(snapshot(rt), before);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Outcome {
        events: Vec<DomainEvent>,
        receipts: Vec<Json>,
        decision: Option<ApprovedOrderRef>,
        digest: Digest,
        writes: u64,
    }

    fn finish(mut sim: Sim, events: Vec<DomainEvent>, receipts: Vec<Json>, id: &str) -> Outcome {
        personal::bootstrap(&mut sim.rt).unwrap();
        personal::advance(&mut sim.rt);
        personal_gateway::release_confirmed(&mut sim.rt);
        let rt = &sim.rt;
        assert_eq!(rt.journal.durable_prefix(), rt.core().seq());
        assert!(rt.core().personal_waiting().is_empty());
        assert!(!personal_gateway::drain_pending(rt));
        assert!(sim.wire.try_recv().is_err());
        assert!(sim.cancels.try_recv().is_err());
        let decision = rt.core().personal_order_ref(id).cloned();
        let writes = rt.gateway.attempted_count();
        assert_eq!(writes, u64::from(decision.is_some()));
        Outcome {
            events,
            receipts,
            decision,
            digest: rt.core().semantic_digest(),
            writes,
        }
    }

    fn compare(run: impl Fn(Product, usize) -> Outcome) {
        for product in PRODUCTS {
            let zero = run(product, 0);
            for count in [1, 64] {
                assert_eq!(
                    run(product, count),
                    zero,
                    "{product:?}, {count} read cycles"
                );
            }
        }
    }

    fn assert_activity(rt: &mut Runtime, submit: &Json, state: &str) {
        let activity = command("activity", "ACCOUNT_ACTIVITY")
            .set("account_id", Json::str(&rt.config.account));
        let page = dispatch(rt, activity).unwrap();
        let rows = page.get("requests").unwrap().as_array().unwrap();
        let row = rows.iter().find(|r| r.get("request_id") == submit.get("request_id")).unwrap();
        assert_eq!(row.str_field("state"), Ok(state));
        assert_eq!(row.get("review_sha256"), submit.get("review_sha256"));
        let display = row.get("original_terms").unwrap();
        let terms = submit.get("terms").unwrap();
        let order = terms.get("order").unwrap();
        for field in ["instrument", "side", "price", "order_type", "time_in_force", "quantity",
                      "quantity_kind", "max_order", "reduce_only", "fee_upper_bps"] {
            assert_eq!(display.get(field), order.get(field), "{field}");
        }
        assert_eq!(display.get("deadline_ns"), terms.get("deadline_ns"));
        assert_eq!(display.get("wait_policy"), terms.get("wait_policy"));
        assert!(display.get("market_spec").is_none());
        assert!(display.get("authorization_generation").is_none());
        assert_eq!(row.get("available_actions").unwrap().as_array().unwrap()
            .contains(&Json::str("WITHDRAW")), state == "WAITING");
    }

    #[test]
    fn two_waiting_requests_keep_their_own_terms_and_only_the_survivor_sends_once() {
        for product in PRODUCTS {
            let mut sim = owner(product);
            personal::bootstrap(&mut sim.rt).unwrap();
            let first = submission(product, ID, WALL + TTL);
            let second = submission(product, OTHER, WALL + TTL + 1);
            let terms = first.get("terms").unwrap().clone();
            let order = terms.get("order").unwrap().clone()
                .set("quantity", Json::str(if product == Product::Spot { "0.5" } else { "5" }))
                .set("price", Json::str(if product == Product::Spot { "9" } else { "0.4" }));
            let terms = terms.set("order", order);
            let first = first.set("review_sha256", Json::str(Digest::of_json(&terms).hex()))
                .set("terms", terms);
            for submit in [&first, &second] {
                dispatch(&mut sim.rt, submit.clone()).unwrap();
                assert_activity(&mut sim.rt, submit, "AWAITING_JOURNAL");
                sim.ack_events();
            }
            for submit in [&first, &second] {
                assert_activity(&mut sim.rt, submit, "WAITING");
            }
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            dispatch(&mut sim.rt, command(ID, "WITHDRAW")).unwrap();
            sim.ack_events();
            assert_activity(&mut sim.rt, &first, "WITHDRAWN");
            assert_activity(&mut sim.rt, &second, "WAITING");
            personal::advance(&mut sim.rt);
            assert!(sim.rt.core().personal_order_ref(ID).is_none());
            assert!(sim.rt.core().personal_order_ref(OTHER).is_some());
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            sim.ack_events();
            assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(), "simulated-placement");
            dispatch(&mut sim.rt, second).unwrap();
            dispatch(&mut sim.rt, first).unwrap();
            personal::advance(&mut sim.rt);
            assert_eq!(sim.rt.gateway.attempted_count(), 1);
            assert!(sim.cancels.try_recv().is_err());
        }
    }

    #[test]
    fn e4_restart_review_is_owned_even_when_recovery_finishes_late() {
        compare(|product, count| {
            let mut prior = owner(product);
            personal::bootstrap(&mut prior.rt).unwrap();
            let submit = submission(product, ID, WALL + TTL);
            let first = dispatch(&mut prior.rt, submit.clone()).unwrap();
            let mut log = prior.ack_events();
            assert_eq!(log.len(), 1);
            drop(prior);

            let mut sim = owner(product);
            let rt = &mut sim.rt;
            rt.economic_restore_complete = false;
            rt.core_mut().replay_events(&log).unwrap();
            rt.logical_horizon = WALL + 1;
            rt.journal
                .resume_from_durable(log[0].sequence, log[0].event_id)
                .unwrap();
            handle_journal_welcome(
                rt,
                &protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)),
            );
            personal::bootstrap(rt).unwrap();
            reads(rt, count, ID, 2);
            assert_eq!(rt.core().personal_waiting(), [ID]);
            rt.economic_restore_complete = true;
            // Exercise the unsafe old first-read window even though the owner
            // now bootstraps before accepting another ingress event.
            reads(rt, count, ID, 3);
            assert_eq!(rt.core().personal_waiting(), [ID]);
            tick(rt, 4);
            personal::bootstrap(rt).unwrap();
            assert_eq!(rt.core().seq(), 2);
            reads(rt, count, ID, 5);
            log.extend(sim.ack_events());
            reads(&mut sim.rt, count, ID, 6);
            assert_activity(&mut sim.rt, &submit, "REJECTED");
            let replay = dispatch(&mut sim.rt, submit).unwrap();
            assert_eq!(replay.str_field("state"), Ok("REJECTED"));
            assert_eq!(replay.str_field("reason"), Ok("RESTART_REVIEW_REQUIRED"));
            assert!(sim.rt.core().personal_order_ref(ID).is_none());
            finish(sim, log, vec![first, replay], ID)
        });
    }

    #[test]
    fn e4_current_owner_reconnect_keeps_withdrawal_and_dispatches_only_the_other_ticket() {
        compare(|product, count| {
            let mut sim = owner(product);
            let rt = &mut sim.rt;
            personal::bootstrap(rt).unwrap();
            let first = dispatch(rt, submission(product, ID, WALL + TTL)).unwrap();
            reads(rt, count, ID, 2);
            let withdrawn = dispatch(rt, command(ID, "WITHDRAW")).unwrap();
            let other = submission(product, OTHER, WALL + TTL);
            let pending = dispatch(rt, other.clone()).unwrap();
            let _lost = take_append(&sim);
            let rt = &mut sim.rt;
            handle_journal_session_lost(rt);
            reads(rt, count, OTHER, 3);
            personal::bootstrap(rt).unwrap();
            personal::advance(rt);
            assert_eq!(rt.core().personal_waiting(), [OTHER]);
            assert_eq!(rt.gateway.attempted_count(), 0);
            rt.journal_retry_after = None;
            handle_journal_welcome(
                rt,
                &protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)),
            );
            let mut log = sim.ack_events();
            assert_eq!(log.len(), 3);
            let rt = &mut sim.rt;
            reads(rt, count, OTHER, 4);
            personal::advance(rt);
            let closed = dispatch(rt, command(ID, "WITHDRAW")).unwrap();
            assert_eq!(closed.str_field("state"), Ok("WITHDRAWN"));
            assert!(rt.core().personal_order_ref(ID).is_none());
            assert!(rt.core().personal_order_ref(OTHER).is_some());
            assert!(personal_gateway::drain_pending(rt));
            let installed = dispatch(rt, command(OTHER, "WITHDRAW")).unwrap();
            assert_eq!(installed.bool_field("withdrawable"), Ok(false));
            assert_eq!(
                installed.str_field("journal_barrier"),
                Ok("INSTALLED_ORDER")
            );
            reads(rt, count, OTHER, 5);
            assert_eq!(rt.gateway.attempted_count(), 0);
            log.extend(sim.ack_events());
            assert_eq!(log.len(), 5);
            assert_eq!(
                sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(),
                "simulated-placement"
            );
            reads(&mut sim.rt, count, OTHER, 6);
            let handed = dispatch(&mut sim.rt, command(OTHER, "WITHDRAW")).unwrap();
            assert_eq!(handed.bool_field("withdrawable"), Ok(false));
            assert_eq!(handed.str_field("request"), Ok("ADMITTED"));
            assert_eq!(dispatch(&mut sim.rt, other).unwrap(), handed);
            finish(
                sim,
                log,
                vec![first, withdrawn, pending, closed, installed, handed],
                OTHER,
            )
        });
    }

    #[test]
    fn e4_preview_at_the_original_deadline_cannot_expire_or_extend_the_wait() {
        compare(|product, count| {
            let mut sim = owner(product);
            personal::bootstrap(&mut sim.rt).unwrap();
            let submit = submission(product, ID, WALL + TTL);
            let first = dispatch(&mut sim.rt, submit.clone()).unwrap();
            let mut log = sim.ack_events();
            reads(&mut sim.rt, count, ID, TTL);
            assert_eq!(sim.rt.core().personal_waiting(), [ID]);
            personal::advance(&mut sim.rt);
            log.extend(sim.ack_events());
            assert_eq!(log.len(), 2);
            let expired = dispatch(&mut sim.rt, submit).unwrap();
            assert_eq!(expired.str_field("state"), Ok("EXPIRED"));
            assert!(sim.rt.core().personal_order_ref(ID).is_none());
            finish(sim, log, vec![first, expired], ID)
        });
    }
}
