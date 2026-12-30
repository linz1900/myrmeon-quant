mod paper_quote_fee_tests {
    use super::*;

    fn money(s: &str) -> Cash {
        Cash::parse(s).unwrap()
    }

    fn partial() -> (Fixture, ApprovedOrderRef, VenueReport) {
        let mut f = fixture_with_inventory(Mode::Paper, "sim", Product::Spot, false);
        let p = make_proposal(&f, 0, Side::Buy, "101", "0.4");
        let order = f
            .core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        let mut first = fill_report(
            &f,
            &order,
            VenueReportKind::PartiallyFilled,
            "0.2",
            "101",
            "0.0202",
            "t2",
        );
        first.gross_quote = Some(money("20.2"));
        f.core.apply_report(&first, &f.logical, &f.mono).unwrap();
        let mut last = first;
        last.kind = VenueReportKind::Filled;
        last.native_trade_id = Some("t3".into());
        last.fee = Cash::ZERO;
        f.core.drain_events();
        (f, order, last)
    }

    fn round_trip(core: &EconomicCore) -> EconomicCore {
        let state = core.to_state_json();
        let by_state = EconomicCore::from_state_json(&state).unwrap();
        assert_eq!(by_state.to_state_json(), state);
        for image in [
            core.recovery_image().unwrap(),
            core.compact_recovery_image().unwrap(),
        ] {
            let restored = EconomicCore::from_recovery_image(image).unwrap();
            assert_eq!(restored.to_state_json(), state);
        }
        by_state
    }

    fn seal(e: &mut DomainEvent) {
        e.payload_digest = Digest::of_json(&e.payload);
        e.event_id = e.compute_event_id();
    }

    #[test]
    fn explicit_hold_reader_keeps_historical_zero_and_rejects_mismatched_event() {
        let (mut f, order, report) = partial();
        let mut replay = round_trip(&f.core);
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        let mut rows = f.core.drain_events();
        assert_eq!(rows.len(), 2);
        let legacy = round_trip(&f.core);
        assert!(!legacy.has_unresolved_settlement());
        assert!(legacy.to_state_json().get("paper_quote_fees").is_none());
        assert_eq!(
            legacy
                .ledger
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(&legacy.config.quote)
                .reserved,
            Cash::ZERO
        );
        let mut old = replay.clone();
        old.replay_events(&rows).unwrap();
        assert_eq!(old.semantic_digest(), legacy.semantic_digest());

        // Construct the proposed wire form before any new writer is used.
        let key = EconomicCore::fill_key(&report).unwrap();
        let anchor = Json::object()
            .set("schema", Json::str("myrmeon-paper-quote-hold/1"))
            .set("venue", Json::str("sim"))
            .set("account", Json::str("acct-sim"))
            .set("instrument", Json::str("BTCUSDT"))
            .set("client_order_id", Json::str(&report.client_order_id))
            .set("venue_order_id", Json::str(&report.venue_order_id))
            .set("native_trade_id", Json::str("t3"))
            .set("fill_ref", Json::str(key.hex()))
            .set("report_digest", Json::str(report.report_digest().hex()))
            .set("fill_sequence", Json::int(rows[0].sequence as i64))
            .set("logical_order_id", Json::str(order.logical_order_id.hex()))
            .set("strategy", Json::str(f.strategy.as_str()))
            .set("asset", Json::str("USDT"))
            .set("reserved", Json::str("0.0202"));
        let detail = rows[0]
            .payload
            .get("settlement")
            .unwrap()
            .clone()
            .set("fee_status", Json::str("PENDING_QUOTE_V1"));
        rows[0].payload = rows[0]
            .payload
            .clone()
            .set("pending_quote_fee_v1", anchor.clone())
            .set("settlement", detail);
        seal(&mut rows[0]);
        let legacy_terminal = rows[1].clone();
        rows[1].payload = rows[1].payload.clone().set("released", Json::str("0"));
        seal(&mut rows[1]);
        for (key, change) in [
            ("reserved", "0.02"),
            ("asset", "BTC"),
            ("strategy", "wrong"),
            ("schema", "unknown"),
            ("native_trade_id", "t2"),
        ] {
            let mut bad = rows[0].clone();
            bad.payload = bad.payload.set(
                "pending_quote_fee_v1",
                anchor.clone().set(key, Json::str(change)),
            );
            seal(&mut bad);
            let before = replay.semantic_digest();
            assert!(replay.replay_event(&bad).is_err());
            assert_eq!(replay.semantic_digest(), before);
        }
        replay.replay_event(&rows[0]).unwrap();
        let mut cut = round_trip(&replay);
        assert!(cut.replay_event(&legacy_terminal).is_err());
        let mut gap = round_trip(&cut);
        let other = make_proposal(&f, 8, Side::Sell, "100", "0.2");
        let refused = gap.admit(&other, &f.logical, &f.mono, None).unwrap();
        assert!(matches!(refused.disposition, Disposition::Rejected { .. }));
        let mut prefix = cut.clone();
        check_prefix(&mut gap, &mut prefix);
        assert!(gap.seq >= rows[1].sequence);
        for core in [&mut gap, &mut prefix] {
            let before = core.semantic_digest();
            assert!(core
                .apply_paper_first_quote_fee(&fact(&anchor, "0.02"), &f.logical, &f.mono)
                .is_err());
            assert_eq!(before, core.semantic_digest());
            assert!(core.settlement_blocked(&f.strategy));
        }
        cut.replay_event(&rows[1]).unwrap();
        let restored = round_trip(&cut);
        assert!(restored.has_unresolved_settlement() && restored.settlement_blocked(&f.strategy));
        assert!(restored.capital_domain_uncertain());
        assert_eq!(
            restored
                .recovery_obligations()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            [order.logical_order_id]
        );
        assert_eq!(
            restored
                .ledger
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(&restored.config.quote)
                .reserved,
            money("0.0202")
        );
        assert_eq!(
            restored
                .order(&order.logical_order_id)
                .unwrap()
                .reserved_cash,
            Cash::ZERO
        );
        assert_ne!(legacy.semantic_digest(), restored.semantic_digest());
        let mut charged = rows[1].clone();
        charged.event_type = DomainEventType::RecoveryObserved;
        charged.sequence += 1;
        charged.financial_revision += 1;
        charged.fill_ref = Some(key);
        let fact = Json::object()
            .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
            .set("hold", anchor)
            .set("fact_id", Json::str("fee-t3"))
            .set("fee", Json::str("0.02"))
            .set("at_ns", Json::int(f.logical.ticks_ns));
        charged.payload = Json::object()
            .set("disposition", Json::str("PAPER_QUOTE_FEE_REPORTED_V1"))
            .set("fact", fact.clone())
            .set("consumed", Json::str("0.02"))
            .set("released", Json::str("0.0002"));
        seal(&mut charged);
        let mut final_core = restored;
        let before = final_core.semantic_digest();
        for change in [
            fact.clone().set("fee", Json::str("0.0203")),
            fact.clone().set("fee", Json::str("-0.01")),
            fact.clone()
                .set("schema", Json::str("myrmeon-paper-first-quote-fee/2")),
            fact.clone().set("at_ns", Json::int(999)),
            fact.clone().set("fact_id", Json::str("")),
            fact.clone().set("extra", Json::Null),
        ] {
            let mut bad = charged.clone();
            bad.payload = bad.payload.set("fact", change);
            seal(&mut bad);
            assert!(final_core.replay_event(&bad).is_err());
            assert_eq!(final_core.semantic_digest(), before);
        }
        final_core.replay_event(&charged).unwrap();
        let mut closed = round_trip(&final_core);
        closed.replay_event(&charged).unwrap();
        let book = closed.ledger.strategy(&f.strategy).unwrap();
        assert_eq!(book.fees_paid, money("0.0402"));
        assert_eq!(book.lots[1].entry_fee, money("0.02"));
        assert_eq!(
            book.assets.balance(&closed.config.quote).reserved,
            Cash::ZERO
        );
        assert_eq!(
            book.assets.balance(&closed.config.quote).free,
            money("5959.5598")
        );
        assert!(!closed.has_unresolved_settlement());
        let mut fresh = charged;
        fresh.sequence += 1;
        fresh.financial_revision += 1;
        seal(&mut fresh);
        assert!(closed.replay_event(&fresh).is_err());
        assert_eq!(closed.semantic_digest(), final_core.semantic_digest());
        let mut wrong = closed.to_state_json();
        wrong = wrong.set(
            "schema",
            Json::str(legacy.to_state_json().str_field("schema").unwrap()),
        );
        assert!(EconomicCore::from_state_json(&wrong).is_err());
    }

    fn fact(hold: &Json, fee: &str) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
            .set("hold", hold.clone())
            .set("fact_id", Json::str("fee-native-t3"))
            .set("fee", Json::str(fee))
            .set("at_ns", Json::int(1000))
    }

    fn check_prefix(core: &mut EconomicCore, replay: &mut EconomicCore) -> Vec<DomainEvent> {
        let rows = core.drain_events();
        for e in &rows {
            replay.replay_event(e).unwrap();
        }
        assert_eq!(core.semantic_digest(), replay.semantic_digest());
        *replay = round_trip(replay);
        rows
    }

    #[test]
    fn first_charge_releases_only_its_hold_and_zero_is_a_fact() {
        for (fee, free, total) in [
            ("0.0202", "5959.5596", "0.0404"),
            ("0.02", "5959.5598", "0.0402"),
            ("0", "5959.5798", "0.0202"),
        ] {
            let (mut f, order, last) = partial();
            let mut replay = round_trip(&f.core);
            let hold = f
                .core
                .apply_paper_buy_awaiting_fee(&last, &f.logical, &f.mono)
                .unwrap();
            let events = check_prefix(&mut f.core, &mut replay);
            assert_eq!(events.len(), 2);
            assert_eq!(hold.str_field("reserved").unwrap(), "0.0202");
            let mut refused = f.core.clone();
            let sale = make_proposal(&f, 3, Side::Sell, "100", "0.4");
            let receipt = refused.admit(&sale, &f.logical, &f.mono, None).unwrap();
            assert_eq!(
                receipt.disposition,
                Disposition::Rejected {
                    code: "FILL_RECONCILIATION_REQUIRED".into()
                }
            );
            let pnl = f.core.realized_performance(&f.strategy).unwrap();
            assert_eq!(pnl.str_field("realized_pnl_status").unwrap(), "PARTIAL");
            assert_eq!(pnl.get("net_realized_pnl"), Some(&Json::Null));
            assert!(f.core.paper_quote_fee_pending(&f.strategy));
            let row = fact(&hold, fee);
            let before = f.core.semantic_digest();
            for bad in [
                fact(&hold, "0.02020001"),
                fact(&hold, "-0.01"),
                fact(&hold.clone().set("native_trade_id", Json::str("t2")), fee),
                fact(&hold.clone().set("strategy", Json::str("other")), fee),
                fact(&hold.clone().set("asset", Json::str("BTC")), fee),
            ] {
                assert!(f
                    .core
                    .apply_paper_first_quote_fee(&bad, &f.logical, &f.mono)
                    .is_err());
                assert_eq!(f.core.semantic_digest(), before);
            }
            assert!(f
                .core
                .apply_paper_first_quote_fee(&row, &f.logical, &f.mono)
                .unwrap());
            let posted = check_prefix(&mut f.core, &mut replay);
            assert_eq!(posted.len(), 1);
            assert_eq!(
                posted[0].financial_revision,
                events[1].financial_revision + 1
            );
            let book = f.core.ledger.strategy(&f.strategy).unwrap();
            assert_eq!(book.assets.balance(&f.core.config.quote).free, money(free));
            assert_eq!(
                book.assets.balance(&f.core.config.quote).reserved,
                Cash::ZERO
            );
            assert_eq!(book.fees_paid, money(total));
            assert_eq!(book.lots[1].entry_fee, money(fee));
            assert_eq!(
                f.core.orders.indexed_buy_fees(&f.strategy),
                Some(money(total))
            );
            assert_eq!(
                f.core.order(&order.logical_order_id).unwrap().fills[1].fee,
                Cash::ZERO
            );
            assert!(!f.core.has_unresolved_settlement());
            for core in [&mut f.core, &mut replay] {
                let digest = core.semantic_digest();
                assert!(!core
                    .apply_paper_first_quote_fee(&row, &f.logical, &f.mono)
                    .unwrap());
                assert_eq!(
                    core.apply_paper_buy_awaiting_fee(&last, &f.logical, &f.mono)
                        .unwrap(),
                    hold
                );
                core.apply_report(&last, &f.logical, &f.mono).unwrap();
                assert_eq!(core.semantic_digest(), digest);
                assert_eq!(core.pending_event_count(), 0);
                let mut altered = core.clone();
                altered
                    .ledger_mut()
                    .strategy_mut(&f.strategy)
                    .unwrap()
                    .fees_paid = money("0.03");
                assert!(EconomicCore::from_state_json(&altered.to_state_json()).is_err());
                for changed in [
                    row.clone().set("fact_id", Json::str("fresh")),
                    fact(&hold, "0.01"),
                ] {
                    let mut disputed = core.clone();
                    for _ in 0..2 {
                        assert!(disputed
                            .apply_paper_first_quote_fee(&changed, &f.logical, &f.mono)
                            .is_err());
                    }
                    assert!(disputed.settlement_blocked(&f.strategy));
                    assert_eq!(disputed.ledger.to_state_json(), core.ledger.to_state_json());
                    assert_eq!(disputed.pending_event_count(), 1);
                    let mut prior = core.clone();
                    let conflict = check_prefix(&mut disputed, &mut prior);
                    assert_eq!(
                        conflict[0].payload.str_field("disposition").unwrap(),
                        "FILL_CONFLICT"
                    );
                    assert!(
                        prior.has_unresolved_settlement() && prior.settlement_blocked(&f.strategy)
                    );
                }
            }
        }
    }

    #[test]
    fn mutual_exclusion_ends_only_at_fee_publication() {
        use crate::coordination::{BehaviorRule, GroupId, RuleKind};
        let (mut f, order, last) = partial();
        f.core
            .install_rules(vec![BehaviorRule {
                id: "pending-fee".into(),
                version: 1,
                kind: RuleKind::InFlightExclusive,
                group: GroupId::new("g").unwrap(),
                scope: ScopeId::new("sim-BTCUSDT").unwrap(),
                members: [f.strategy.clone(), StrategyId::new("s2").unwrap()]
                    .into_iter()
                    .collect(),
                assets: vec![f.core.config.base.clone()],
                opportunity: None,
                release_when_settled: false,
            }])
            .unwrap();
        let mut replay = round_trip(&f.core);
        let hold = f
            .core
            .apply_paper_buy_awaiting_fee(&last, &f.logical, &f.mono)
            .unwrap();
        check_prefix(&mut f.core, &mut replay);
        assert!(f.core.behavior.references_order(order.logical_order_id));
        assert!(f
            .core
            .apply_paper_first_quote_fee(&fact(&hold, "0.02"), &f.logical, &f.mono)
            .unwrap());
        check_prefix(&mut f.core, &mut replay);
        assert!(!f.core.behavior.references_order(order.logical_order_id));
        assert!(!replay.behavior.references_order(order.logical_order_id));
    }

    #[test]
    fn wrong_scope_and_missing_evidence_cannot_convert_a_buy() {
        let (mut f, _, last) = partial();
        for change in [
            "backtest",
            "missing-principal",
            "paid",
            "unbound",
            "different-asset",
            "partial",
            "wrong-time",
            "legacy",
        ] {
            let mut core = f.core.clone();
            let mut r = last.clone();
            match change {
                "backtest" => core.config.descriptor.mode = Mode::Backtest,
                "missing-principal" => r.gross_quote = None,
                "paid" => r.fee = money("0.0202"),
                "unbound" => r.venue_order_id = "other".into(),
                "different-asset" => r.fee_asset = core.config.base.clone(),
                "partial" => r.kind = VenueReportKind::PartiallyFilled,
                "wrong-time" => r.time.ticks_ns += 1,
                "legacy" => core.apply_report(&r, &f.logical, &f.mono).unwrap(),
                _ => unreachable!(),
            }
            let before = core.semantic_digest();
            let count = core.pending_event_count();
            assert!(
                core.apply_paper_buy_awaiting_fee(&r, &f.logical, &f.mono)
                    .is_err(),
                "{change}"
            );
            assert_eq!(core.pending_event_count(), count);
            assert_eq!(before, core.semantic_digest());
        }
        let hold = f
            .core
            .apply_paper_buy_awaiting_fee(&last, &f.logical, &f.mono)
            .unwrap();
        f.core.drain_events();
        let mut corrupt = f.core.clone();
        corrupt.ledger_mut().strategy_mut(&f.strategy).unwrap().lots[1].entry_fee = money("0.01");
        assert!(EconomicCore::from_state_json(&corrupt.to_state_json()).is_err());
        let mut corrupt = f.core.clone();
        corrupt
            .ledger_mut()
            .strategy_mut(&f.strategy)
            .unwrap()
            .assets
            .release(&f.core.config.quote, money("0.0001"))
            .unwrap();
        assert!(EconomicCore::from_state_json(&corrupt.to_state_json()).is_err());
        let mut bad = hold.clone();
        bad = bad.set("fill_sequence", Json::int(42));
        assert!(f
            .core
            .apply_paper_first_quote_fee(&fact(&bad, "0.01"), &f.logical, &f.mono)
            .is_err());
        assert!(f.core.settlement_blocked(&f.strategy));
    }

    #[test]
    fn zero_bound_still_needs_an_explicit_zero() {
        let mut f = fixture_with_inventory(Mode::Paper, "sim", Product::Spot, false);
        f.core.config.fee_bps = Bps(0);
        let p = make_proposal(&f, 0, Side::Buy, "101", "0.4");
        let id = f
            .core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        let mut t = fill_report(
            &f,
            &id,
            VenueReportKind::PartiallyFilled,
            "0.2",
            "101",
            "0",
            "t2",
        );
        t.gross_quote = Some(money("20.2"));
        f.core.apply_report(&t, &f.logical, &f.mono).unwrap();
        f.core.drain_events();
        let mut replay = round_trip(&f.core);
        t.native_trade_id = Some("t3".into());
        t.kind = VenueReportKind::Filled;
        let hold = f
            .core
            .apply_paper_buy_awaiting_fee(&t, &f.logical, &f.mono)
            .unwrap();
        check_prefix(&mut f.core, &mut replay);
        assert_eq!(hold.str_field("reserved").unwrap(), "0");
        assert!(replay.has_unresolved_settlement());
        assert!(replay.settlement_blocked(&f.strategy));
        let before = replay.ledger.to_state_json();
        assert!(f
            .core
            .apply_paper_first_quote_fee(&fact(&hold, "0"), &f.logical, &f.mono)
            .unwrap());
        let rows = check_prefix(&mut f.core, &mut replay);
        assert_eq!(rows.len(), 1);
        assert!(!replay.has_unresolved_settlement());
        assert_eq!(before, replay.ledger.to_state_json());
    }

    #[test]
    fn shared_prefix_and_first_sale_match_replay_and_images() {
        let mut f = fixture_with_inventory(Mode::Paper, "sim", Product::Spot, false);
        f.core = EconomicCore::new(f.core.config.clone(), f.timeline.clone()).unwrap();
        let quote = f.core.config.quote.clone();
        let base = f.core.config.base.clone();
        let sibling = StrategyId::new("s2").unwrap();
        f.core.install_balance(&quote, money("500")).unwrap();
        f.core.install_balance(&base, Cash::ZERO).unwrap();
        f.core.allocate(&f.strategy, &quote, money("300")).unwrap();
        f.core.allocate(&sibling, &quote, money("200")).unwrap();
        let opening = f.core.to_state_json();
        let mut replay = round_trip(&f.core);
        let mut p = make_proposal(&f, 0, Side::Buy, "101", "1");
        p.strategy_instance = sibling.clone();
        p.decision_key.strategy_id = sibling.clone();
        let unrelated = f
            .core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs[0]
            .clone();
        let mut p = make_proposal(&f, 1, Side::Buy, "101", "0.4");
        p.actions
            .extend(make_proposal(&f, 1, Side::Buy, "101", "0.6").actions);
        let orders = f
            .core
            .admit(&p, &f.logical, &f.mono, None)
            .unwrap()
            .order_refs;
        assert_eq!(orders.len(), 2);
        let mut all = check_prefix(&mut f.core, &mut replay);
        let mut t2 = fill_report(
            &f,
            &orders[0],
            VenueReportKind::PartiallyFilled,
            "0.2",
            "101",
            "0.0202",
            "t2",
        );
        t2.gross_quote = Some(money("20.2"));
        f.core.apply_report(&t2, &f.logical, &f.mono).unwrap();
        f.core.apply_report(&t2, &f.logical, &f.mono).unwrap();
        assert_eq!(f.core.pending_event_count(), 1);
        all.extend(check_prefix(&mut f.core, &mut replay));
        let mut t1 = fill_report(
            &f,
            &unrelated,
            VenueReportKind::Filled,
            "1",
            "101",
            "0.101",
            "t1",
        );
        t1.gross_quote = Some(money("101"));
        f.core.apply_report(&t1, &f.logical, &f.mono).unwrap();
        all.extend(check_prefix(&mut f.core, &mut replay));
        let mut t3 = t2;
        t3.kind = VenueReportKind::Filled;
        t3.native_trade_id = Some("t3".into());
        t3.fee = Cash::ZERO;
        let hold = f
            .core
            .apply_paper_buy_awaiting_fee(&t3, &f.logical, &f.mono)
            .unwrap();
        all.extend(check_prefix(&mut f.core, &mut replay));
        let cash = |core: &EconomicCore| {
            core.ledger
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(&quote)
        };
        assert_eq!(cash(&f.core).reserved, money("60.6808"));
        assert!(!f.core.settlement_blocked(&sibling));
        let mut t4 = fill_report(
            &f,
            &orders[1],
            VenueReportKind::Filled,
            "0.6",
            "101",
            "0.0606",
            "t4",
        );
        t4.gross_quote = Some(money("60.6"));
        f.core.apply_report(&t4, &f.logical, &f.mono).unwrap();
        all.extend(check_prefix(&mut f.core, &mut replay));
        assert_eq!(cash(&f.core).free, money("198.899"));
        assert_eq!(cash(&f.core).reserved, money("0.0202"));
        assert_eq!(cash(&f.core).settlement_due, Cash::ZERO);
        assert_eq!(
            f.core.ledger.strategy(&f.strategy).unwrap().fees_paid,
            money("0.0808")
        );
        f.core = round_trip(&round_trip(&f.core));
        let confirmed = fact(&hold, "0.0202");
        assert!(f
            .core
            .apply_paper_first_quote_fee(&confirmed, &f.logical, &f.mono)
            .unwrap());
        all.extend(check_prefix(&mut f.core, &mut replay));
        assert_eq!(cash(&f.core).free, money("198.899"));
        assert_eq!(cash(&f.core).reserved, Cash::ZERO);
        assert_eq!(
            f.core.ledger.strategy(&f.strategy).unwrap().fees_paid,
            money("0.101")
        );
        f.core = round_trip(&f.core);
        assert!(!f
            .core
            .apply_paper_first_quote_fee(&confirmed, &f.logical, &f.mono)
            .unwrap());
        assert_eq!(f.core.pending_event_count(), 0);
        let sale = make_proposal(&f, 2, Side::Sell, "100.5", "1");
        let placed = f.core.admit(&sale, &f.logical, &f.mono, None).unwrap();
        let mut t5 = fill_report(
            &f,
            &placed.order_refs[0],
            VenueReportKind::Filled,
            "1",
            "100.5",
            "0.1005",
            "t5",
        );
        t5.gross_quote = Some(money("100.5"));
        f.core.apply_report(&t5, &f.logical, &f.mono).unwrap();
        all.extend(check_prefix(&mut f.core, &mut replay));
        let pnl = f.core.realized_performance(&f.strategy).unwrap();
        for (k, v) in [
            ("closed_entry_cost", "101"),
            ("realized_buy_fees", "0.101"),
            ("realized_sell_fees", "0.1005"),
            ("gross_realized_pnl", "-0.5"),
            ("net_realized_pnl", "-0.7015"),
            ("realized_pnl_status", "VALUED"),
        ] {
            assert_eq!(pnl.str_field(k).unwrap(), v);
        }
        assert_eq!(cash(&f.core).free, money("299.2985"));
        let other = f.core.ledger.strategy(&sibling).unwrap();
        assert_eq!(other.assets.balance(&base).free, money("1"));
        assert_eq!(other.assets.balance(&quote).free, money("98.899"));
        let mut direct = EconomicCore::from_state_json(&opening).unwrap();
        direct.replay_events(&all).unwrap();
        assert_eq!(direct.semantic_digest(), f.core.semantic_digest());
        assert_eq!(
            all.iter()
                .filter(|e| e.event_type == DomainEventType::FillApplied)
                .count(),
            5
        );
        assert_eq!(
            all.iter()
                .filter(|e| e.event_type == DomainEventType::RecoveryObserved)
                .count(),
            1
        );
    }
}
