mod client_ranges {
    use super::*;
    use crate::ids::{AccountId, ClientTag};

    const NS: &str = "lane-0123456789abcdefabcd";

    include!("spot_inventory_tests.rs");
    mod attribution { include!("spot_attribution_tests.rs"); }

    fn lane() -> Fixture {
        let mut f = fixture_in(Mode::LiveControlled, "binance");
        f.core.config.client_namespace = NS.into();
        let desk = StrategyId::new("desk-tickets").unwrap();
        f.core
            .allocate(
                &desk,
                &AssetId::new("USDT").unwrap(),
                Cash::parse("1000").unwrap(),
            )
            .unwrap();
        f
    }

    fn request(f: &Fixture, start: u64, end_exclusive: u64) -> ClientRangeRequest {
        let opening = Digest::of(b"unchanged verified account opening");
        let core = &f.core;
        ClientRangeRequest {
            opening_digest: opening,
            recovery_anchor: Digest::of(b"verified external interval"),
            session_id: Digest::of(&core.stream_epoch().to_be_bytes()),
            writer_epoch: core.stream_epoch(),
            stream_id: crate::multidomain::journal_stream_id(&core.config.descriptor.risk_domain),
            predecessor: core
                .client_range_head()
                .map_or(Digest::ZERO, |e| e.event_id),
            durable_prefix: core.seq(),
            durable_digest: core.last_event_id().unwrap_or_default(),
            verified_upper_bound: Some(start),
            start,
            end_exclusive,
            format: ClientIdFormat::TaggedV1,
            slots: vec![core.client_slot(opening, 7, &f.strategy, "1").unwrap()],
        }
    }

    fn stage(f: &mut Fixture, req: ClientRangeRequest) -> DomainEvent {
        let event = f
            .core
            .reserve_client_range(req, &f.logical, &f.mono)
            .unwrap();
        assert!(f.core.confirm_client_range(&event).is_err());
        assert_eq!(f.core.drain_events(), [event.clone()]);
        DomainEvent::from_json(&event.to_json()).unwrap()
    }

    fn register(f: &mut Fixture, start: u64, end: u64) -> DomainEvent {
        let req = request(f, start, end);
        let event = stage(f, req);
        f.core.confirm_client_range(&event).unwrap();
        event
    }

    pub(super) fn terminal_fixture(ranges: bool) -> (Fixture, ApprovedOrderRef) {
        let mut f = lane();
        if ranges {
            register(&mut f, 41, 50);
        }
        let order = place(&mut f, 0, 1, "1").order_refs[0].clone();
        (f, order)
    }

    #[test]
    fn rv1_unaliased_order_holds_once_and_rejects_resealed_attribution_or_stamp() {
        let mut f = lane();
        register(&mut f, 41, 50);
        f.core.set_stream_epoch(2);
        let scope = &f.core.config.descriptor;
        let quote = &f.core.config.quote;
        let total = f.core.ledger.total(quote).unwrap();
        let wallet = Json::parse(
            r#"{"uid":7819,"accountType":"SPOT","openOrderCount":1,
            "openOrdersComplete":true,"nextCursor":null,"updateTime":9,
            "makerCommission":250,"takerCommission":100}"#,
        )
        .unwrap()
        .set(
            "balances",
            Json::array(vec![Json::object()
                .set("asset", Json::str(quote.as_str()))
                .set("free", Json::str(total.to_canonical()))
                .set("locked", Json::str("0"))]),
        );
        let order = Json::parse(
            r#"{"orderId":9001,"price":"100.00000001","origQty":"1",
            "executedQty":"0","status":"NEW","orderListId":-1,"updateTime":8,
            "type":"LIMIT","timeInForce":"GTC","side":"BUY"}"#,
        )
        .unwrap()
        .set("symbol", Json::str(scope.instrument.as_str()));
        let scan = Json::object()
            .set("schema", Json::str("myrmeon-controlled-spot-inventory/1"))
            .set("account", Json::str(scope.account.as_str()))
            .set("native_account_uid", Json::int(7819))
            .set("venue", Json::str(scope.venue.as_str()))
            .set("product", Json::str(scope.product.as_str()))
            .set("wallet", wallet)
            .set("orders", Json::array(vec![order]));
        let mut replay = f.core.clone();
        assert!(f
            .core
            .observe_external_spot_order(&scan, &f.logical, &f.mono)
            .unwrap());
        let event = f.core.drain_events().pop().unwrap();
        let row = f.core.external_order_obligations().next().unwrap();
        assert_eq!(row.get("current_client_id"), Some(&Json::Null));
        assert_eq!(row.str_field("fee_hold"), Ok("2.50000001"));
        assert_eq!(row.str_field("additional_hold"), Ok("102.50000002"));
        assert_eq!(f.core.ledger.to_state_json(), replay.ledger.to_state_json());
        for (field, value) in [
            ("attribution", "STRATEGY"),
            ("additional_hold", "0"),
            ("execution_state", "CLOSED"),
        ] {
            let mut forged = event.clone();
            forged.payload = forged.payload.set(field, Json::str(value));
            forged.payload_digest = Digest::of_json(&forged.payload);
            forged.event_id = forged.compute_event_id();
            assert!(replay.replay_event(&forged).is_err());
        }
        let mut changed = event.clone();
        changed.mono_time.ticks_ns += 1;
        assert_eq!(changed.compute_event_id(), event.event_id);
        assert!(replay.replay_event(&changed).is_err());
        replay.replay_event(&event).unwrap();
        replay.replay_event(&event).unwrap();
        assert!(replay.replay_event(&changed).is_err());
        assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
        let mut migrated = replay.clone();
        let next = inventory_scan(10, vec![scan.get("orders").unwrap().as_array().unwrap()[0].clone()]);
        assert!(migrated.observe_spot_inventory(&next, &f.logical, &f.mono).unwrap());
        assert_eq!(migrated.external_order_obligations().len(), 1);
        assert_eq!(resource(&migrated, "USDT").str_field("external_required"), Ok("102.50000002"));
        let clone = EconomicCore::from_state_json(&migrated.to_state_json()).unwrap();
        assert_eq!(clone.semantic_digest(), migrated.semantic_digest());
        let body = replay.semantic_snapshot();
        let observations = body.get("account_observations").unwrap().clone();
        let key = Digest::of_json(event.payload.get("native_key").unwrap()).hex();
        let rows = Json::object().set(&key, changed.to_json());
        let forged = body.set(
            "account_observations",
            observations.set("external_orders_v1", rows),
        );
        let seal = Digest::of_json(&forged);
        assert!(
            EconomicCore::from_state_json(&forged.set("digest", Json::str(seal.hex()))).is_err()
        );
    }

    fn place(f: &mut Fixture, id: u32, count: usize, version: &str) -> DecisionReceipt {
        let mut proposal = make_proposal(f, id, Side::Buy, "100", "1");
        proposal.decision_key.strategy_version = version.into();
        proposal.actions.resize(count, proposal.actions[0].clone());
        f.core
            .admit(
                &proposal,
                &f.logical,
                &f.mono,
                Some(Price::parse("100").unwrap()),
            )
            .unwrap()
    }

    fn ticket(f: &mut Fixture, id: &str) -> ApprovedOrderRef {
        let terms = Json::parse(
            r#"{
          "schema":"myrmeon-order-request/2","account_scope":"acct-sim",
          "book":"personal","origin":"PERSONAL","authorization_generation":1,
          "policy_version":1,"deadline_ns":"60000000000","wait_policy":"NO_WAIT",
          "order":{"venue":"binance","product":"SPOT","instrument":"BTCUSDT",
          "side":"BUY","order_type":"LIMIT","time_in_force":"GTC","price":"100",
          "quantity_kind":"BASE","quantity":"1","fee_upper_bps":10}
        }"#,
        )
        .unwrap()
        .set("request_id", Json::str(id));
        let confirm = Json::object()
            .set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
        f.core
            .submit_personal_request(&terms, &confirm, &f.logical, &f.mono)
            .unwrap();
        f.core
            .admit_personal_request(
                id,
                &StrategyId::new("desk-tickets").unwrap(),
                1,
                Price::parse("100").unwrap(),
                &Default::default(),
                &f.logical,
                &f.mono,
            )
            .unwrap()
            .unwrap()
    }

    fn paper_range(f: &Fixture, start: u64, end: u64) -> ClientRangeRequest {
        let mut r = ClientRangeRequest {
            format: ClientIdFormat::Decimal,
            slots: vec![],
            ..request(f, start, end)
        };
        if let Some(last) = f.core.client_range_head().filter(|e| e.stream_epoch == r.writer_epoch) {
            let marker = EconomicCore::paper_client_marker(last, f.core.client_range_is_extension()).unwrap();
            r.recovery_anchor = Digest::of_json(&marker);
        }
        r
    }

    fn start_paper_range(f: &mut Fixture, start: u64, end: u64) -> DomainEvent {
        f.core.fence_paper_client_ids().unwrap();
        let r = paper_range(f, start, end);
        let event = f.core.reserve_paper_client_ids(r, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.drain_events(), [event.clone()]);
        f.core.confirm_paper_client_ids(&event).unwrap();
        assert!(!f.core.client_range_is_extension());
        event
    }

    #[test]
    fn b1_paper_extension_keeps_the_tail_and_admits_one_cross_range_decision() {
        let mut f = fixture_in(Mode::Paper, "sim");
        let mut replay = f.core.clone();
        let first = start_paper_range(&mut f, 1, 3);
        let mut all = vec![first.clone()];
        let old = EconomicCore::paper_client_marker(&first, false).unwrap();
        assert_eq!(old.str_field("schema").unwrap(), "myrmeon-paper-client-session/1");
        assert!(EconomicCore::paper_client_marker(&first, true).is_err());
        let mut legacy = EconomicCore::from_recovery_image(f.core.recovery_image().unwrap()).unwrap();
        assert_eq!(legacy.paper_client_ids_remaining(), None);

        let req = paper_range(&f, 3, 4);
        assert_eq!(req.recovery_anchor, Digest::of_json(&old));
        let second = f.core.extend_paper_client_ids(req, &f.logical, &f.mono).unwrap();
        assert!(f.core.confirm_paper_client_extension(&second).is_err());
        all.extend(f.core.drain_events());
        assert!(f.core.client_range_pending() && f.core.client_range_is_extension());
        assert_eq!(f.core.paper_client_ids_remaining(), Some(2));
        assert_eq!(f.core.reserved_client_upper_bound(), Some(3));
        assert!(f.core.recovery_image().is_err() && f.core.compact_recovery_image().is_err());
        assert!(f.core.confirm_paper_client_extension(&first).is_err());
        assert!(EconomicCore::paper_client_marker(&second, false).is_err());
        let pin = EconomicCore::paper_client_marker(&second, true).unwrap();
        assert_eq!(pin.str_field("schema").unwrap(), "myrmeon-paper-client-session/2");
        assert_eq!(pin.str_field("event_id").unwrap(), second.event_id.hex());
        assert_eq!(pin.uint_field::<u64>("sequence").unwrap(), second.sequence);
        assert_eq!(place(&mut f, 0, 1, "1").order_refs[0].client_order_id.as_str(), "acct.run-1");
        let before = f.core.ledger().to_state_json();
        let rejected = place(&mut f, 1, 2, "1");
        assert_eq!(rejected.disposition.code(), Some("CLIENT_RANGE_UNAVAILABLE"));
        assert!(rejected.order_refs.is_empty());
        assert_eq!(before, f.core.ledger().to_state_json());
        assert_eq!(f.core.next_client_ordinal(), 2);
        assert_eq!(f.core.paper_client_ids_remaining(), Some(1));
        all.extend(f.core.drain_events());
        f.core.confirm_paper_client_extension(&second).unwrap();
        assert!(f.core.confirm_paper_client_extension(&second).is_err());

        let req = paper_range(&f, 4, 6);
        assert_eq!(req.recovery_anchor, Digest::of_json(&pin));
        let third = f.core.extend_paper_client_ids(req, &f.logical, &f.mono).unwrap();
        all.extend(f.core.drain_events());
        assert_eq!(f.core.paper_client_ids_remaining(), Some(2));
        assert_eq!(f.core.client_batch(2, None, false).unwrap().next, 4);
        assert!(f.core.client_batch(3, None, false).is_err());
        f.core.confirm_paper_client_extension(&third).unwrap();
        assert_eq!(f.core.paper_client_ids_remaining(), Some(4));
        let receipt = place(&mut f, 2, 4, "1");
        let ids: Vec<_> = receipt.order_refs.iter().map(|o| o.client_order_id.as_str()).collect();
        assert_eq!(ids, ["acct.run-2", "acct.run-3", "acct.run-4", "acct.run-5"]);
        assert_eq!(f.core.paper_client_ids_remaining(), Some(0));
        assert!(f.core.client_batch(1, None, false).is_err());
        assert!(f.core.client_batch(0, None, false).is_ok());
        all.extend(f.core.drain_events());

        replay.replay_events(&all).unwrap();
        replay.replay_events(&all).unwrap();
        legacy.replay_events(&all[1..]).unwrap();
        let full = EconomicCore::from_recovery_image(f.core.recovery_image().unwrap()).unwrap();
        let compact = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        for reader in [&replay, &legacy, &full, &compact] {
            assert_eq!(reader.semantic_digest(), f.core.semantic_digest());
            assert_eq!(reader.last_session_client_ordinal(), Some(5));
            assert_eq!(reader.reserved_client_upper_bound(), Some(6));
            assert!(reader.client_range_is_extension());
            assert_eq!(reader.paper_client_ids_remaining(), None);
        }
    }

    #[test]
    fn b1_paper_extension_rejects_downgrade_and_retires_a_lost_ack_across_writers() {
        let mut f = fixture_in(Mode::Paper, "sim");
        let mut restart = f.core.clone();
        let first = start_paper_range(&mut f, 1, 4);
        restart.replay_event(&first).unwrap();
        let valid = paper_range(&f, 4, 8);
        let before = f.core.semantic_digest();
        type Change = fn(&mut ClientRangeRequest);
        for change in [
            (|r: &mut ClientRangeRequest| r.recovery_anchor = Digest::of(b"old marker")) as Change,
            |r| r.session_id = Digest::of(b"wrong owner"),
            |r| r.writer_epoch += 1,
            |r| r.verified_upper_bound = Some(3),
            |r| r.start = 3,
            |r| { r.start = 5; r.verified_upper_bound = Some(5); },
            |r| r.format = ClientIdFormat::TaggedV1,
            |r| r.predecessor = Digest::ZERO,
        ] {
            let mut bad = valid.clone();
            change(&mut bad);
            assert!(f.core.extend_paper_client_ids(bad, &f.logical, &f.mono).is_err());
            assert_eq!(f.core.semantic_digest(), before);
            assert_eq!(f.core.pending_event_count(), 0);
        }
        let row = f.core.extend_paper_client_ids(valid, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        let further = paper_range(&f, 8, 10);
        assert!(f.core.extend_paper_client_ids(further, &f.logical, &f.mono).is_err());
        f.core.fence_paper_client_ids().unwrap();
        assert!(f.core.confirm_paper_client_ids(&row).is_err());
        assert!(f.core.confirm_paper_client_extension(&row).is_err());
        assert_eq!(f.core.paper_client_ids_remaining(), None);
        assert!(f.core.client_batch(1, None, false).is_err());
        assert!(f.core.client_batch(0, None, false).is_ok());
        for (key, value) in [
            ("schema", Json::str("myrmeon-client-range/1")),
            ("recovery_anchor", Json::str(Digest::of(b"stale").hex())),
        ] {
            let mut altered = row.clone();
            altered.payload = altered.payload.set(key, value);
            altered.payload_digest = Digest::of_json(&altered.payload);
            altered.event_id = altered.compute_event_id();
            assert!(restart.replay_event(&altered).is_err());
        }
        restart.replay_event(&row).unwrap();
        assert_eq!(restart.reserved_client_upper_bound(), Some(8));
        assert_eq!(restart.last_session_client_ordinal(), None);
        assert!(restart.confirm_paper_client_extension(&row).is_err());
        assert!(restart.client_batch(1, None, false).is_err());
        f.core = EconomicCore::from_recovery_image(restart.compact_recovery_image().unwrap()).unwrap();
        f.core.set_stream_epoch(2);
        f.core.fence_paper_client_ids().unwrap();
        let overlap = paper_range(&f, 4, 9);
        assert!(f.core.reserve_paper_client_ids(overlap, &f.logical, &f.mono).is_err());
        let replacement = start_paper_range(&mut f, 8, 10);
        assert!(EconomicCore::paper_client_marker(&replacement, false).is_ok());
        assert_eq!(f.core.last_session_client_ordinal(), None);
        assert_eq!(place(&mut f, 0, 1, "1").order_refs[0].client_order_id.as_str(), "acct.run-8");
        f.core.drain_events();
        let restored = EconomicCore::from_recovery_image(f.core.recovery_image().unwrap()).unwrap();
        for n in 1..8 {
            assert!(!restored.client_was_allocatable(&ClientOrderId::new("acct.run", n).unwrap()));
        }
        assert_eq!(restored.last_session_client_ordinal(), Some(8));
    }

    #[test]
    fn b1_paper_writer_waits_for_exact_release_then_retires_the_tail() {
        let mut f = fixture_in(Mode::Paper, "sim");
        let mut replay = f.core.clone();
        f.core.fence_paper_client_ids().unwrap();
        assert!(f.core.client_batch(1, None, false).is_err());
        assert!(f.core.client_batch(0, None, false).is_ok());
        let decimal = |f: &Fixture, start, end| ClientRangeRequest {
            format: ClientIdFormat::Decimal, slots: vec![], ..request(f, start, end)
        };
        let first = decimal(&f, 1, 4);
        let event = f.core.reserve_paper_client_ids(first, &f.logical, &f.mono).unwrap();
        assert!(f.core.confirm_paper_client_ids(&event).is_err());
        assert_eq!(f.core.drain_events(), vec![event.clone()]);
        let mut wrong = event.clone();
        wrong.mono_time.ticks_ns += 1;
        assert!(f.core.confirm_paper_client_ids(&wrong).is_err());
        assert!(f.core.client_batch(1, None, false).is_err());
        f.core.confirm_paper_client_ids(&event).unwrap();
        assert_eq!(f.core.client_batch(3, None, false).unwrap().next, 4);
        assert!(f.core.client_batch(4, None, false).is_err());

        replay.replay_event(&event).unwrap();
        assert!(replay.client_batch(1, None, false).is_err());
        replay.set_stream_epoch(2);
        replay.fence_paper_client_ids().unwrap();
        assert!(replay.confirm_paper_client_ids(&event).is_err());
        f.core = replay;
        let stale = decimal(&f, 3, 8);
        assert!(f.core.reserve_paper_client_ids(stale, &f.logical, &f.mono).is_err());
        let second = decimal(&f, 4, 8);
        let row = f.core.reserve_paper_client_ids(second, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        f.core.confirm_paper_client_ids(&row).unwrap();
        assert_eq!(f.core.client_batch(1, None, false).unwrap().start, 4);
        assert!(lane().core.fence_paper_client_ids().is_err());
    }

    #[test]
    fn b1_no_allocation_before_readback_and_no_authority_from_replay() {
        let mut f = lane();
        let opening = f.core.clone();
        let req = request(&f, 42, 44);
        let event = stage(&mut f, req.clone());
        assert_eq!(f.core.next_client_ordinal(), 42);
        assert_eq!(f.core.reserved_client_upper_bound(), None);
        assert!(f
            .core
            .reserve_client_range(req, &f.logical, &f.mono)
            .is_err());
        assert_eq!(
            place(&mut f, 0, 1, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        let mut bad = event.clone();
        bad.mono_time.ticks_ns += 1;
        assert!(f.core.confirm_client_range(&bad).is_err());
        let blocked = f.core.drain_events();
        f.core.confirm_client_range(&event).unwrap();
        assert_eq!(f.core.reserved_client_upper_bound(), Some(44));
        assert_eq!(f.core.last_session_client_ordinal(), None);
        let image = f.core.to_state_json();
        assert_eq!(image.str_field("schema").unwrap(), "myrmeon-core-state/3");
        assert!(EconomicCore::from_state_json(
            &image.clone().set("schema", Json::str(CORE_STATE_SCHEMA))
        )
        .is_err());
        let mut replay = opening;
        replay.replay_event(&event).unwrap();
        assert!(replay.replay_event(&bad).is_err());
        replay.replay_events(&blocked).unwrap();
        let mut snapshot = EconomicCore::from_state_json(&image).unwrap();
        for restored in [&mut replay, &mut snapshot] {
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
            assert!(restored.confirm_client_range(&event).is_err());
            assert!(restored
                .client_batch(1, Some((&f.strategy, "1")), false)
                .is_err());
        }
        let order = place(&mut f, 1, 1, "1");
        assert_eq!(
            order.order_refs[0].client_order_id.as_str(),
            format!("{NS}-S070000016")
        );
        assert_eq!(f.core.last_session_client_ordinal(), Some(42));
        let tail = f.core.drain_events();
        for restored in [&mut replay, &mut snapshot] {
            restored.replay_events(&tail).unwrap();
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
        }
    }

    #[test]
    fn rv2_empty_legacy_namespace_replays_strategy_and_manual_but_refuses_migration() {
        let mut f = lane();
        f.core.config.client_namespace.clear();
        let mut replay = f.core.clone();
        let strategy = place(&mut f, 0, 1, "1");
        let manual = ticket(&mut f, "legacy-empty");
        assert_eq!(strategy.order_refs[0].client_order_id.as_str(), "-1");
        assert_eq!(manual.client_order_id.as_str(), "-2");
        replay.replay_events(&f.core.drain_events()).unwrap();
        let restored =
            EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap()).unwrap();
        for core in [&replay, &restored] {
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            for id in ["-1", "-2"] {
                let order = core.order_by_client_id(id).unwrap();
                assert!(core.client_was_allocatable(&ClientOrderId::from_encoded(id).unwrap()));
                assert_eq!(order.client_order_id.as_str(), id);
            }
            assert!(core.order_by_client_id("-01").is_none());
        }
        f.core.set_stream_epoch(2);
        for format in [ClientIdFormat::TaggedV1, ClientIdFormat::Decimal] {
            let mut req = request(&f, 3, 10);
            req.format = format;
            if format == ClientIdFormat::Decimal {
                req.slots.clear();
            }
            assert!(f
                .core
                .reserve_client_range(req, &f.logical, &f.mono)
                .is_err());
        }
        assert_eq!(f.core.pending_event_count(), 0);
        assert_eq!(
            place(&mut f, 1, 1, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
    }

    fn next_native(f: &Fixture, end: u64, slots: Vec<ClientSlot>) -> ClientRangeRequest {
        let start = f.core.reserved_client_upper_bound().unwrap_or(1);
        let mut req = request(f, start, end);
        if req.predecessor != Digest::ZERO {
            req.recovery_anchor = req.predecessor;
        }
        req.slots = slots;
        req
    }

    #[test]
    fn rv2_native_long_prefix_explicit_decimal_retains_activation_and_retired_cuts() {
        let mut f = lane();
        let mut short = next_native(&f, 4, vec![]);
        short.format = ClientIdFormat::Decimal;
        assert!(f.core.reserve_native_client_ids(short.clone(), &f.logical, &f.mono).is_err());
        f.core.config.client_namespace = "x".repeat(35);
        assert!(f.core.reserve_native_client_ids(short, &f.logical, &f.mono).is_err());

        let mut f = lane();
        let ns = "x".repeat(32);
        f.core.config.client_namespace = ns.clone();
        let mut replay = f.core.clone();
        let opening = request(&f, 1, 4).opening_digest;
        let slot = |version: &str| replay.bound_client_slot(
            opening, 7, &f.strategy, version, Some(Digest::of(version.as_bytes())),
        ).unwrap();
        let old = slot("1");
        let new = slot("2");
        let mut initial = next_native(&f, 4, vec![old.clone()]);
        assert!(f.core.reserve_native_client_ids(initial.clone(), &f.logical, &f.mono).is_err());
        initial.format = ClientIdFormat::Decimal;
        let mut unknown = initial.clone();
        unknown.verified_upper_bound = None;
        assert!(f.core.reserve_native_client_ids(unknown, &f.logical, &f.mono).is_err());
        let first = f.core.reserve_native_client_ids(initial, &f.logical, &f.mono).unwrap();
        assert_eq!(first.payload.str_field("schema").unwrap(), "myrmeon-client-range/4");
        assert_eq!(first.payload.str_field("format").unwrap(), "DECIMAL");
        let mut rows = f.core.drain_events();
        assert!(f.core.client_batch(1, None, false).is_err());
        f.core.confirm_native_client_ids(&first).unwrap();
        let order = place(&mut f, 1, 1, "1").order_refs[0].clone();
        assert_eq!(order.client_order_id.as_str(), format!("{ns}-1"));
        let manual = ticket(&mut f, "decimal-manual");
        assert_eq!(manual.client_order_id.as_str(), format!("{ns}-2"));
        rows.extend(f.core.drain_events());
        let mut extension = next_native(&f, 6, vec![old]);
        extension.format = ClientIdFormat::Decimal;
        let next = f.core.extend_native_client_ids(extension, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.client_range_predecessor(), Some(&first));
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&next).unwrap();
        assert!(f.core.client_batch(3, Some((&f.strategy, "1")), false).is_ok());
        let mut rotation = next_native(&f, 10, vec![new]);
        rotation.format = ClientIdFormat::Decimal;
        let changed = f.core.rotate_native_client_ids(rotation, &f.logical, &f.mono).unwrap();
        assert_eq!(changed.payload.str_field("schema").unwrap(), "myrmeon-client-range/3");
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&changed).unwrap();
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        let new_order = place(&mut f, 2, 1, "2").order_refs[0].clone();
        assert_eq!(new_order.client_order_id.as_str(), format!("{ns}-6"));
        rows.extend(f.core.drain_events());
        replay.replay_events(&rows).unwrap();
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        for core in [&restored, &replay] {
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            let d = &core.config().descriptor;
            assert!(core.client_tag_candidate(&d.account, &d.venue, order.client_order_id.as_str()).is_none());
            assert!(core.client_batch(1, None, false).is_err());
            assert!(core.client_was_allocatable(&order.client_order_id));
            for n in 3..6 {
                let skipped = ClientOrderId::encode_in(&ns, n, ClientTag::Decimal).unwrap();
                assert!(!core.client_was_allocatable(&skipped));
            }
        }
    }

    #[test]
    fn rv2_external_tag_hint_is_scoped_confirmed_and_read_only() {
        let mut f = lane();
        let opening = request(&f, 1, 4).opening_digest;
        let slot = f.core.bound_client_slot(opening, 7, &f.strategy, "1",
            Some(Digest::of(b"activation"))).unwrap();
        let initial = next_native(&f, 4, vec![slot.clone()]);
        let event = f.core.reserve_native_client_ids(initial, &f.logical, &f.mono).unwrap();
        let d = f.core.config().descriptor.clone();
        let hint = |core: &EconomicCore, raw: &str|
            core.client_tag_hint(&d.account, &d.venue, d.product, raw);
        let copied = format!("{NS}-S070000001");
        assert_eq!(hint(&f.core, &copied), Json::Null);
        f.core.drain_events();
        f.core.confirm_native_client_ids(&event).unwrap();
        let before = f.core.semantic_digest();
        let result = hint(&f.core, &copied);
        assert_eq!(result.str_field("book"), Ok(f.strategy.as_str()));
        assert_eq!(result.bool_field("candidate_only"), Ok(true));
        assert_eq!(result.str_field("contract_instance").unwrap(), slot.contract_instance.hex());
        for client in [format!("{NS}-S070000004"), format!("{NS}-M000000001"),
            format!("{NS}-S080000001"), format!("{NS}-1"), format!("x{NS}-S070000001")] {
            assert_eq!(hint(&f.core, &client), Json::Null);
        }
        assert_eq!(f.core.client_tag_hint(&AccountId::new("other").unwrap(), &d.venue, d.product, &copied), Json::Null);
        assert_eq!(f.core.client_tag_hint(&d.account, &VenueId::new("other").unwrap(), d.product, &copied), Json::Null);
        assert_eq!(f.core.client_tag_hint(&d.account, &d.venue, Product::Perpetual, &copied), Json::Null);
        assert!(f.core.order_by_client_id(&copied).is_none());
        assert_eq!(f.core.semantic_digest(), before);
        assert_eq!(f.core.pending_event_count(), 0);
    }

    #[test]
    fn rv2_native_rotation_burns_prefetched_tails_and_replays_mixed_history() {
        let mut f = lane();
        let mut replay = f.core.clone();
        let opening = request(&f, 1, 3).opening_digest;
        let slot = |version: &str| replay.bound_client_slot(
            opening, 7, &f.strategy, version, Some(Digest::of(version.as_bytes())),
        ).unwrap();
        let old = slot("1");
        let new = slot("2");
        let initial = next_native(&f, 3, vec![old.clone()]);
        let row = f.core.reserve_native_client_ids(initial, &f.logical, &f.mono).unwrap();
        let mut rows = f.core.drain_events();
        f.core.confirm_native_client_ids(&row).unwrap();
        let first = place(&mut f, 1, 1, "1").order_refs[0].clone();
        rows.extend(f.core.drain_events());
        let extension = next_native(&f, 7, vec![old.clone()]);
        let row = f.core.extend_native_client_ids(extension, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.current_native_client_slots(), Some(std::slice::from_ref(&old)));
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&row).unwrap();
        assert!(f.core.client_batch(5, Some((&f.strategy, "1")), false).is_ok());
        let rotation = next_native(&f, 10, vec![new.clone()]);
        let mut unknown = rotation.clone();
        unknown.verified_upper_bound = None;
        assert!(f.core.rotate_native_client_ids(unknown, &f.logical, &f.mono).is_err());
        assert!(f.core.extend_native_client_ids(rotation.clone(), &f.logical, &f.mono).is_err());
        let mut stale = rotation.clone();
        stale.recovery_anchor = Digest::of(b"other reservation");
        assert!(f.core.rotate_native_client_ids(stale, &f.logical, &f.mono).is_err());
        let row = f.core.rotate_native_client_ids(rotation, &f.logical, &f.mono).unwrap();
        assert_eq!(row.payload.str_field("schema").unwrap(), "myrmeon-client-range/3");
        let mut incompatible = replay.clone();
        incompatible.replay_events(&rows).unwrap();
        let mut changed = row.clone();
        changed.payload = changed.payload.set("schema", Json::str("myrmeon-client-range/1"));
        changed.payload_digest = Digest::of_json(&changed.payload);
        changed.event_id = changed.compute_event_id();
        assert!(incompatible.replay_event(&changed).is_err());
        assert!(f.core.client_range_is_extension() && f.core.client_range_is_rotation());
        assert_eq!(f.core.next_client_ordinal(), 7);
        assert_eq!(f.core.last_session_client_ordinal(), Some(1));
        assert!(f.core.current_native_client_slots().is_none());
        assert!(f.core.client_batch(1, None, false).is_err());
        assert!(f.core.client_batch(1, Some((&f.strategy, "2")), false).is_err());
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&row).unwrap();
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        let manual = ticket(&mut f, "after-rotation");
        assert_eq!(manual.client_order_id.decode_in(NS).unwrap(), (7, ClientTag::Manual));
        let second = place(&mut f, 2, 1, "2").order_refs[0].clone();
        assert_eq!(second.client_order_id.decode_in(NS).unwrap(), (8, ClientTag::Strategy(7)));
        rows.extend(f.core.drain_events());
        replay.replay_events(&rows).unwrap();
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        for core in [&f.core, &replay, &restored] {
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            let d = &core.config().descriptor;
            for (order, slot) in [(&first, &old), (&second, &new)] {
                assert_eq!(core.client_tag_candidate(&d.account, &d.venue, order.client_order_id.as_str()), Some(slot));
                let hint = core.client_tag_hint(&d.account, &d.venue, d.product, order.client_order_id.as_str());
                assert_eq!(hint.str_field("contract_instance").unwrap(), slot.contract_instance.hex());
                assert!(core.client_was_allocatable(&order.client_order_id));
            }
            for n in 2..=7 {
                let skipped = ClientOrderId::encode_in(NS, n, ClientTag::Strategy(7)).unwrap();
                assert_eq!(core.client_tag_hint(&d.account, &d.venue, d.product, skipped.as_str()), Json::Null);
                if n == 7 { continue; } // The actual ordinal belongs to a manual ticket.
                assert!(!core.client_was_allocatable(&skipped));
            }
        }
        for cold in [&replay, &restored] {
            assert!(cold.current_native_client_slots().is_none());
            assert!(cold.client_batch(1, None, false).is_err());
        }
    }

    #[test]
    fn rv2_native_rotation_requires_durable_managed_activation_and_replacement() {
        use crate::capital::{CapitalCommand, CapitalSubmission};
        let mut f = lane();
        f.strategy = StrategyId::new("managed").unwrap();
        let mut replay = f.core.clone();
        let initial = next_native(&f, 4, vec![]);
        let opening = initial.opening_digest;
        let row = f.core.reserve_native_client_ids(initial, &f.logical, &f.mono).unwrap();
        let mut rows = f.core.drain_events();
        f.core.confirm_native_client_ids(&row).unwrap();
        assert_eq!(f.core.current_native_client_slots().unwrap().len(), 0);
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        let submit = |f: &mut Fixture, request: Json| {
            let command = CapitalCommand::from_json(&request).unwrap();
            let CapitalSubmission::Pending(r) = f.core.propose_capital_command(
                &command, 100, &f.logical, &f.mono,
            ).unwrap() else { panic!("expected pending capital change") };
            if request.str_field("action") == Ok("ACTIVATE_CONTRACT") {
                assert!(f.core.managed_client_slot(opening, 1, &f.strategy, "1").is_err());
            }
            f.core.ack_capital_command(r.epoch, r.sequence, r.event_id).unwrap();
            f.core.drain_events()
        };
        let command = |id: &str, action: &str| Json::object()
            .set("command_id", Json::str(id)).set("action", Json::str(action))
            .set("grant_id", Json::str("owner")).set("grant_generation", Json::int(1));
        rows.extend(submit(&mut f, command("grant", "AUTHORIZE")
            .set("principal", Json::str("private-operator"))
            .set("credential_binding", Json::str(Digest::of(b"synthetic peer").hex()))
            .set("principal_limit", Json::str("500")).set("expires_at_ms", Json::int(1000))
            .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
            .set("task_limits", Json::parse(r#"{"task":{"max_principal":"500","allow_additional_principal":false}}"#).unwrap())));
        rows.extend(submit(&mut f, command("allocate", "ALLOCATE")
            .set("allocation_id", Json::str("book")).set("strategy_id", Json::str("managed"))
            .set("amount", Json::str("500")).set("allow_additional_principal", Json::Bool(false))
            .set("task_id", Json::str("task"))));
        let activate = |id: &str, generation: i64| {
            let definition = Json::parse(r#"{"instrument":"BTCUSDT","manifest":{"strategy_version":"1"}}"#).unwrap();
            let contract = Json::object()
                .set("strategy_id", Json::str("managed")).set("allocation_id", Json::str("book"))
                .set("contract_id", Json::str("same-label")).set("generation", Json::int(generation))
                .set("manifest_digest", Json::str(Digest::of_json(definition.get("manifest").unwrap()).hex()))
                .set("program_digest", Json::str(Digest::of(b"program").hex()))
                .set("config_digest", Json::str(Digest::of_json(&definition).hex()))
                .set("definition", definition).set("kind", Json::str("CONTINUOUS"))
                .set("execution_id", Json::Null).set("expires_at_ms", Json::int(500));
            command(id, "ACTIVATE_CONTRACT").set("contract", contract)
        };
        rows.extend(submit(&mut f, activate("first", 1)));
        let old = f.core.managed_client_slot(opening, 1, &f.strategy, "1").unwrap();
        assert!(f.core.managed_client_slot(opening, 1, &f.strategy, "wrong").is_err());
        let req = next_native(&f, 8, vec![old.clone()]);
        let row = f.core.rotate_native_client_ids(req, &f.logical, &f.mono).unwrap();
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&row).unwrap();
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_ok());
        // Changing only the approved grant deadline must not rotate a book.
        let grant = f.core.capital().confirmed_grant().unwrap().clone();
        let mut later = grant.clone();
        later.expires_at_ms = Some(2000);
        let extension = f.core.review_grant_extension("later", &grant, &later, 101).unwrap().unwrap();
        let CapitalSubmission::Pending(intent) = f.core.propose_grant_extension(
            &extension, &grant.principal, grant.credential_binding, 102, &f.logical, &f.mono,
        ).unwrap() else { panic!("expected durable extension intent") };
        rows.extend(f.core.drain_events());
        f.core.ack_grant_extension_intent(
            intent.epoch, intent.sequence, intent.event_id, 103, &f.logical, &f.mono,
        ).unwrap();
        rows.extend(f.core.drain_events());
        let (epoch, sequence, digest) = f.core.pending_capital_ack_target().unwrap();
        f.core.ack_capital_command(epoch, sequence, digest).unwrap();
        assert_eq!(f.core.managed_client_slot(opening, 1, &f.strategy, "1").unwrap(), old);
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_ok());
        rows.extend(submit(&mut f, activate("replacement", 2)));
        let new = f.core.managed_client_slot(opening, 1, &f.strategy, "1").unwrap();
        assert_eq!(new.generation, 2);
        assert_ne!(old.activation, new.activation);
        assert_ne!(old.contract_instance, new.contract_instance);
        assert!(f.core.bound_client_slot(opening, 1, &f.strategy, "1", old.activation).is_err());
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        let req = next_native(&f, 12, vec![new.clone()]);
        let row = f.core.rotate_native_client_ids(req, &f.logical, &f.mono).unwrap();
        rows.extend(f.core.drain_events());
        f.core.confirm_native_client_ids(&row).unwrap();
        assert_eq!(f.core.last_session_client_ordinal(), None);
        let order = place(&mut f, 1, 1, "1").order_refs[0].clone();
        assert_eq!(order.client_order_id.decode_in(NS).unwrap(), (8, ClientTag::Strategy(1)));
        rows.extend(f.core.drain_events());
        replay.replay_events(&rows).unwrap();
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        for core in [&replay, &restored] {
            let d = &core.config().descriptor;
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            assert_eq!(core.client_tag_candidate(&d.account, &d.venue, order.client_order_id.as_str()), Some(&new));
            assert!(core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        }
    }

    #[test]
    fn rv2_native_activation_and_confirmed_range_preserve_the_old_book() {
        let mut f = lane();
        let opening = f.core.clone();
        let legacy = place(&mut f, 0, 1, "1").order_refs[0].clone();
        let mut rows = f.core.drain_events();
        f.core.set_stream_epoch(2);
        f.core.fence_native_client_ids().unwrap();
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        let activation = Digest::of(b"static grant and program");
        let mut req = request(&f, 42, 44);
        let slot = f.core.bound_client_slot(req.opening_digest, 7, &f.strategy, "1", Some(activation)).unwrap();
        let changed = f.core.bound_client_slot(req.opening_digest, 7, &f.strategy, "1",
            Some(Digest::of(b"replacement"))).unwrap();
        assert_ne!(slot.contract_instance, changed.contract_instance);
        req.slots = vec![slot.clone()];
        let mut unknown = req.clone();
        unknown.verified_upper_bound = None;
        assert!(f.core.reserve_native_client_ids(unknown, &f.logical, &f.mono).is_err());
        let event = f.core.reserve_native_client_ids(req, &f.logical, &f.mono).unwrap();
        assert!(f.core.confirm_native_client_ids(&event).is_err());
        rows.extend(f.core.drain_events());
        assert!(f.core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        f.core.confirm_native_client_ids(&event).unwrap();
        let current = place(&mut f, 1, 1, "1").order_refs[0].clone();
        assert_eq!(current.client_order_id.as_str(), format!("{NS}-S070000016"));
        rows.extend(f.core.drain_events());
        let mut replay = opening;
        replay.replay_events(&rows).unwrap();
        for core in [replay, EconomicCore::from_state_json(&f.core.to_state_json()).unwrap()] {
            assert_eq!(core.order_by_client_id(legacy.client_order_id.as_str()).unwrap().id, legacy.logical_order_id);
            let d = &core.config.descriptor;
            assert_eq!(core.client_tag_candidate(&d.account, &d.venue, current.client_order_id.as_str()), Some(&slot));
            assert!(core.client_batch(1, Some((&f.strategy, "1")), false).is_err());
        }
    }

    #[test]
    fn rv2_legacy_checkpoint_then_manual_gap_and_tagged_strategy_replay_twice() {
        let mut f = lane();
        let opening = f.core.clone();
        let old = place(&mut f, 0, 1, "1");
        let legacy = ticket(&mut f, "old");
        assert_eq!(legacy.client_order_id.as_str(), format!("{NS}-2"));
        let mut all = f.core.drain_events();
        let old_count = all.len();
        let checkpoint = f.core.compact_recovery_image().unwrap();
        assert_eq!(
            f.core.to_state_json().str_field("schema").unwrap(),
            CORE_STATE_SCHEMA
        );
        f.core.set_stream_epoch(2);
        all.push(register(&mut f, 43, 48));
        let checkpoint2 = f.core.recovery_image().unwrap();
        let manual = ticket(&mut f, "after-gap");
        let new = place(&mut f, 1, 1, "1");
        assert_eq!(manual.client_order_id.as_str(), format!("{NS}-M000000017"));
        assert_eq!(
            new.order_refs[0].client_order_id.as_str(),
            format!("{NS}-S070000018")
        );
        all.extend(f.core.drain_events());
        for _ in 0..2 {
            for (mut core, offset) in [
                (opening.clone(), 0),
                (
                    EconomicCore::from_recovery_image(checkpoint.clone()).unwrap(),
                    old_count,
                ),
                (
                    EconomicCore::from_recovery_image(checkpoint2.clone()).unwrap(),
                    old_count + 1,
                ),
                (
                    EconomicCore::from_state_json(&f.core.to_state_json()).unwrap(),
                    all.len(),
                ),
            ] {
                core.replay_events(&all[offset..]).unwrap();
                assert_eq!(core.next_client_ordinal(), 45);
                assert_eq!(core.last_session_client_ordinal(), Some(44));
                assert_eq!(core.reserved_client_upper_bound(), Some(48));
                assert_eq!(core.semantic_digest(), f.core.semantic_digest());
                for r in [&old.order_refs[0], &legacy, &manual, &new.order_refs[0]] {
                    assert_eq!(
                        core.order_by_client_id(r.client_order_id.as_str())
                            .unwrap()
                            .id,
                        r.logical_order_id
                    );
                }
            }
        }
    }

    #[test]
    fn b1_whole_batch_and_async_extension_use_only_confirmed_ranges() {
        let mut f = lane();
        register(&mut f, 41, 43);
        let req = request(&f, 43, 45);
        let extension = stage(&mut f, req);
        assert_eq!(f.core.reserved_client_upper_bound(), Some(43));
        assert!(f.core.client_range_pending());
        assert!(f.core.recovery_image().is_err());
        assert!(f.core.compact_recovery_image().is_err());
        assert!(EconomicCore::from_state_json(&f.core.to_state_json()).is_err());
        let before = f.core.ledger().to_state_json();
        assert_eq!(
            place(&mut f, 0, 3, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        assert_eq!(before, f.core.ledger().to_state_json());
        assert_eq!(f.core.next_client_ordinal(), 41);
        assert_eq!(place(&mut f, 1, 2, "1").order_refs.len(), 2);
        assert_eq!(
            place(&mut f, 2, 1, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        assert_eq!(f.core.last_session_client_ordinal(), Some(42));
        f.core.confirm_client_range(&extension).unwrap();
        let second = place(&mut f, 3, 2, "1");
        assert_eq!(
            second.order_refs[0]
                .client_order_id
                .decode_in(NS)
                .unwrap()
                .0,
            43
        );
        assert_eq!(f.core.next_client_ordinal(), 45);
        assert_eq!(
            place(&mut f, 4, 1, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
    }

    #[test]
    fn rv2_reject_unproved_bounds_wrong_writer_rollback_scope_and_slot_reuse() {
        let mut f = lane();
        let mut first = request(&f, 42, 64);
        first.verified_upper_bound = None;
        assert!(f
            .core
            .reserve_client_range(first, &f.logical, &f.mono)
            .is_err());
        let event = register(&mut f, 42, 64);
        let before = f.core.semantic_digest();
        type Mutation = fn(&mut ClientRangeRequest);
        for change in [
            (|r: &mut ClientRangeRequest| r.verified_upper_bound = Some(63)) as Mutation,
            |r| r.start = 63,
            |r| r.predecessor = Digest::ZERO,
            |r| r.stream_id.push('x'),
            |r| r.durable_digest = Digest::ZERO,
            |r| r.durable_prefix = 100,
            |r| r.writer_epoch = 2,
            |r| r.session_id = Digest::of(b"other writer"),
            |r| r.opening_digest = Digest::of(b"other opening"),
            |r| r.recovery_anchor = Digest::ZERO,
            |r| r.slots.push(r.slots[0].clone()),
            |r| r.slots[0].generation += 1,
            |r| r.slots[0].contract_instance = Digest::of(b"replacement"),
            |r| r.end_exclusive = i64::MAX as u64 + 1,
        ] {
            let mut req = request(&f, 64, 80);
            change(&mut req);
            assert!(f
                .core
                .reserve_client_range(req, &f.logical, &f.mono)
                .is_err());
            assert_eq!(f.core.semantic_digest(), before);
            assert_eq!(f.core.pending_event_count(), 0);
        }
        let mut other = lane();
        other.core.config.client_namespace = "changed".into();
        assert!(other.core.replay_event(&event).is_err());
        let mut other = lane();
        other.core.config.descriptor.account = AccountId::new("other").unwrap();
        assert!(other.core.replay_event(&event).is_err());
    }

    #[test]
    fn b1_lost_extension_tail_retired_after_lane_restart_without_allocating_a_replacement() {
        use crate::multidomain::MultiDomain;
        let mut f = lane();
        let mut replay = f.core.clone();
        let mut all = vec![register(&mut f, 41, 44)];
        place(&mut f, 0, 1, "1");
        all.extend(f.core.drain_events());
        all.push(register(&mut f, 44, 48));
        assert_eq!(f.core.last_session_client_ordinal(), Some(41));
        let mut lanes = MultiDomain::new("fixture", f.timeline.clone()).unwrap();
        let domain = lanes.install_core_lane(f.core.clone()).unwrap();
        let snapshot = lanes.lane(&domain).unwrap().to_state_json();
        let mut restarted = MultiDomain::new("fixture", f.timeline.clone()).unwrap();
        restarted.restore_lane(&snapshot).unwrap();
        f.core = restarted.lane(&domain).unwrap().core().clone();
        assert_eq!(f.core.reserved_client_upper_bound(), Some(48));
        assert_eq!(f.core.last_session_client_ordinal(), Some(41));
        assert!(f
            .core
            .client_batch(1, Some((&f.strategy, "1")), false)
            .is_err());
        f.core.set_stream_epoch(2);
        assert_eq!(f.core.last_session_client_ordinal(), None);
        all.push(register(&mut f, 48, 51));
        assert_eq!(f.core.next_client_ordinal(), 48);
        assert_eq!(f.core.last_session_client_ordinal(), None);
        assert_eq!(
            ticket(&mut f, "first")
                .client_order_id
                .decode_in(NS)
                .unwrap(),
            (48, ClientTag::Manual)
        );
        all.extend(f.core.drain_events());
        replay.replay_events(&all).unwrap();
        assert_eq!(f.core.semantic_digest(), replay.semantic_digest());
        let restored =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        for core in [&f.core, &replay, &restored] {
            assert_eq!(core.last_session_client_ordinal(), Some(48));
            for n in 42..48 {
                assert!(!core.client_was_allocatable(
                    &ClientOrderId::encode_in(NS, n, ClientTag::Strategy(7)).unwrap()
                ));
            }
        }
    }

    #[test]
    fn rv2_candidate_never_binds_the_order_and_replacement_keeps_historical_slots() {
        let mut f = lane();
        register(&mut f, 42, 50);
        let acct = f.core.config.descriptor.account.clone();
        let venue = f.core.config.descriptor.venue.clone();
        let old_client = format!("{NS}-S070000016");
        let copied = f
            .core
            .client_tag_candidate(&acct, &venue, &old_client)
            .unwrap()
            .clone();
        assert!(f.core.order_by_client_id(&old_client).is_none());
        assert!(f
            .core
            .client_tag_candidate(&AccountId::new("wrong").unwrap(), &venue, &old_client)
            .is_none());
        assert!(f
            .core
            .client_tag_candidate(&acct, &VenueId::new("changed").unwrap(), &old_client)
            .is_none());
        assert!(f
            .core
            .client_tag_candidate(&acct, &venue, &format!("{NS}-S080000016"))
            .is_none());
        assert_eq!(
            place(&mut f, 0, 1, "1").order_refs[0]
                .client_order_id
                .as_str(),
            old_client
        );
        assert_eq!(
            place(&mut f, 1, 1, "2").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        f.core.drain_events();
        f.core.set_stream_epoch(2);
        let mut req = request(&f, 50, 60);
        req.slots[0] = f
            .core
            .client_slot(req.opening_digest, 7, &f.strategy, "2")
            .unwrap();
        let event = stage(&mut f, req);
        f.core.confirm_client_range(&event).unwrap();
        let replacement = place(&mut f, 2, 1, "2");
        let client = replacement.order_refs[0].client_order_id.as_str();
        let slot = f.core.client_tag_candidate(&acct, &venue, client).unwrap();
        assert_ne!(slot.contract_instance, copied.contract_instance);
        assert_eq!(
            f.core.client_tag_candidate(&acct, &venue, &old_client),
            Some(&copied)
        );
        assert!(f
            .core
            .client_tag_candidate(&acct, &venue, &format!("{NS}-M000000016"))
            .is_none());
    }

    #[test]
    fn b1_missing_ordinal_duplicate_tag_and_resealed_snapshot_are_rejected() {
        let mut f = lane();
        register(&mut f, 41, 48);
        let mut snapshot = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        let a = place(&mut f, 0, 1, "1");
        let first = f.core.drain_events();
        place(&mut f, 1, 1, "1");
        let second = f.core.drain_events();
        let alter = |event: &DomainEvent, client: ClientOrderId| {
            let mut next = event.clone();
            let mut receipt =
                DecisionReceipt::from_json(next.payload.get("receipt").unwrap()).unwrap();
            receipt.order_refs[0].client_order_id = client;
            next.payload = next.payload.set("receipt", receipt.to_json());
            next.payload_digest = Digest::of_json(&next.payload);
            next.event_id = next.compute_event_id();
            next
        };
        let skip = alter(
            &first[0],
            ClientOrderId::encode_in(NS, 42, ClientTag::Strategy(7)).unwrap(),
        );
        assert!(snapshot.replay_event(&skip).is_err());
        snapshot.replay_events(&first).unwrap();
        for client in [
            a.order_refs[0].client_order_id.clone(),
            ClientOrderId::encode_in(NS, 41, ClientTag::Manual).unwrap(),
            ClientOrderId::encode_in(NS, 42, ClientTag::Strategy(8)).unwrap(),
        ] {
            assert!(snapshot.replay_event(&alter(&second[0], client)).is_err());
        }
        snapshot.replay_events(&second).unwrap();
        assert_eq!(snapshot.semantic_digest(), f.core.semantic_digest());
        for forged in [42, 44] {
            let body = f
                .core
                .semantic_snapshot()
                .set("next_client_ordinal", Json::int(forged));
            let seal = Digest::of_json(&body);
            assert!(
                EconomicCore::from_state_json(&body.set("digest", Json::str(seal.hex()))).is_err()
            );
        }
    }

    #[test]
    fn rv2_mixed_legacy_and_tagged_archive_reads_preserve_original_evidence() {
        // Archive eligibility is deliberately Paper-only.
        let mut f = fixture_in(Mode::Paper, "binance");
        f.core.config.client_namespace = NS.into();
        let reader = Arc::new(ArchiveReferenceReader::default());
        f.core.set_historical_order_reader(reader.clone());
        let mut identities = Vec::new();
        for i in 0..2 {
            if i == 1 {
                register(&mut f, 42, 45);
            }
            let r = place(&mut f, i, 1, "1");
            let id = r.order_refs[0].logical_order_id;
            let client = r.order_refs[0].client_order_id.clone();
            f.core
                .install_local_not_sent(
                    &id,
                    LocalNotSentReason::WriterQueueFull,
                    &Json::object(),
                    &f.logical,
                    &f.mono,
                )
                .unwrap();
            let proof = fixture_archive_proof(
                &f.core,
                &r.decision_key,
                Digest::of(b"unchanged verified account opening"),
            );
            reader
                .rows
                .lock()
                .unwrap()
                .insert(id, (r.decision_key, f.core.order(&id).unwrap().clone()));
            assert!(f
                .core
                .archive_local_unsent(&proof, &f.logical, &f.mono)
                .unwrap());
            f.core.release_durable_archives(f.core.seq());
            f.core.drain_events();
            identities.push((id, client));
        }
        let mut restored =
            EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
        restored.set_historical_order_reader(reader);
        assert!(!restored.archived_client_possible(&format!("{NS}-2")));
        assert!(!restored.archived_client_possible(&format!("{NS}-S070000017")));
        for (id, client) in identities {
            assert!(restored.historical_client_read_needed(client.as_str()));
            restored
                .ensure_historical_client(client.as_str(), &f.logical, &f.mono)
                .unwrap();
            assert_eq!(restored.order_by_client_id(client.as_str()).unwrap().id, id);
        }
    }

    #[test]
    fn b1_decimal_fallback_signed_ceiling_and_cancel_only_do_not_consume_a_slot() {
        let mut f = lane();
        f.core.config.client_namespace = "x".into();
        let end = i64::MAX as u64;
        let mut req = request(&f, end - 1, end);
        req.slots.clear();
        req.format = ClientIdFormat::Decimal;
        let event = stage(&mut f, req);
        f.core.confirm_client_range(&event).unwrap();
        assert_eq!(
            place(&mut f, 0, 2, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        let receipt = place(&mut f, 1, 1, "1");
        let order = &receipt.order_refs[0];
        assert_eq!(order.client_order_id.as_str(), format!("x-{}", end - 1));
        let alternate = ClientOrderId::encode_in("x", end - 1, ClientTag::Strategy(1)).unwrap();
        let d = &f.core.config.descriptor;
        assert!(f
            .core
            .client_tag_candidate(&d.account, &d.venue, alternate.as_str())
            .is_none());
        assert!(!f.core.client_was_allocatable(&alternate));
        assert_eq!(
            place(&mut f, 2, 1, "1").disposition.code(),
            Some("CLIENT_RANGE_UNAVAILABLE")
        );
        f.core
            .install_transport_fact(&transport_start(&f, order, 1), &f.logical, &f.mono)
            .unwrap();
        let mut cancel = make_proposal(&f, 3, Side::Buy, "100", "1");
        cancel.actions = vec![Action::Cancel {
            venue: order.venue.clone(),
            instrument: order.instrument.clone(),
            target: order.logical_order_id,
        }];
        f.core.drain_events();
        let mut snapshot = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        let admitted = f
            .core
            .admit_inner(&cancel, &f.logical, &f.mono, |_| None, &[], Some(i64::MAX))
            .unwrap();
        assert_eq!(admitted.cancel_intents.len(), 1);
        assert_eq!(f.core.next_client_ordinal(), end);
        snapshot.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(snapshot.semantic_digest(), f.core.semantic_digest());
    }
}
