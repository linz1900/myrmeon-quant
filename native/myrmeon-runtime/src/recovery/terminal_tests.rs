use super::*;
use myrmeon_core::oms::OrderState;

fn terminal_gap(mode: Mode) -> (EconomicCore, String, NativeRecoveryReport) {
    let (core, id, batch, _) = seed_terminal_gap(mode, "risk-sim");
    (core, id, batch)
}

fn seed_terminal_gap(
    mode: Mode,
    domain: &str,
) -> (EconomicCore, String, NativeRecoveryReport, Vec<DomainEvent>) {
    let mut f = core_fixture_for_domain(mode, "binance", domain);
    let id = lost_ack_order_sized(&mut f, 0, "BTCUSDT", true, "3");
    let mut events = f.core.drain_events();
    let mut batch = open_report(&[(&id, "101")]);
    let execution = |native: &str, qty: &str, fee: &str, quote: &str| VenueTrade {
        qty: Qty::parse(qty).unwrap(),
        fee: Cash::parse(fee).unwrap(),
        gross_quote: (mode == Mode::Live).then(|| Cash::parse(quote).unwrap()),
        ..open_trade(&id, "101", native)
    };
    batch.orders[0].native_trade_ids.push("11".into());
    batch
        .evidence
        .trades
        .push(execution("11", "1", "0.1", "100"));
    let outcome = native_outcome(&mut f.core, batch.clone(), 2);
    assert!(outcome.liability_recovered(), "{:?}", outcome.diagnostics);
    let partial = f.core.order_by_client_id(&id).unwrap().clone();
    let terminal = VenueReport {
        claim_position: None,
        venue: partial.venue.clone(),
        account: f.core.config().descriptor.account.clone(),
        instrument: partial.instrument.clone(),
        client_order_id: id.clone(),
        venue_order_id: "101".into(),
        native_trade_id: None,
        kind: VenueReportKind::Canceled,
        qty: Qty::parse("1.5").unwrap(),
        price: Price::parse("100").unwrap(),
        fee: Cash::ZERO,
        fee_asset: AssetId::new("USDT").unwrap(),
        gross_quote: None,
        time: LogicalTime::new(f.core.timeline().clone(), 1300),
        provenance: "binance:order".into(),
    };
    f.core
        .apply_report(&terminal, &terminal.time, &f.mono)
        .unwrap();
    let gap = f.core.order_by_client_id(&id).unwrap();
    assert_eq!(gap.state, OrderState::Canceled);
    assert_eq!(gap.reserved_cash, partial.reserved_cash);
    assert_eq!(gap.filled_qty, Cash::parse("1").unwrap());
    assert!(!gap.terminal_fills_complete() && f.core.has_unresolved_settlement());
    events.extend(f.core.drain_events());
    batch.orders[0].state = RecoveryOrderState::Terminal;
    batch.orders[0].native_trade_ids.push("12".into());
    batch
        .evidence
        .trades
        .push(execution("12", "0.5", "0.05", "50"));
    batch.evidence.terminals.push(VenueTerminalWitness {
        product: Product::Spot,
        cumulative_qty: terminal.qty,
        report: terminal,
    });
    (f.core, id, batch, events)
}

#[test]
fn native_terminal_gap_settles_once_and_conflicts_precede_the_missing_fill() {
    for mode in [Mode::LiveControlled, Mode::Live] {
        let (base, id, complete) = terminal_gap(mode);
        for reason in [VenueReportKind::Canceled, VenueReportKind::Expired] {
            let mut batch = complete.clone();
            batch.evidence.terminals[0].report.kind = reason;
            let disputed = reason == VenueReportKind::Expired;
            let mut core = base.clone();
            let outcome = native_outcome(&mut core, batch.clone(), 3);
            assert_eq!(
                outcome.liability_recovered(),
                !disputed,
                "{:?}",
                outcome.diagnostics
            );
            let order = core.order_by_client_id(&id).unwrap();
            assert_eq!(order.state, OrderState::Canceled);
            assert_eq!(order.filled_qty, Cash::parse("1.5").unwrap());
            assert_eq!(order.fills.len(), 2);
            assert_eq!(order.reserved_cash.is_positive(), disputed);
            assert_eq!(core.terminal_disputed(&order.id), disputed);
            assert_eq!(core.has_unresolved_settlement(), disputed);
            assert_eq!(order_needs_recovery_observation(&core, order), disputed);
            assert_eq!(core.recovery_obligations().count(), usize::from(disputed));
            let events = core.drain_events();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_type == DomainEventType::FillApplied)
                    .count(),
                1
            );
            if disputed {
                assert!(!outcome.restore_complete && !outcome.narrow_personal_recovery_eligible());
                assert_eq!(
                    events[0].payload.str_field("disposition"),
                    Ok("TERMINAL_DISPUTE_V1")
                );
            }
            let full = core.recovery_image().unwrap();
            let compact = core.compact_recovery_image().unwrap();
            for image in [&full, &compact] {
                let restored = EconomicCore::from_recovery_image(image.clone()).unwrap();
                assert_eq!(restored.semantic_snapshot(), core.semantic_snapshot());
                assert_eq!(
                    restored.terminal_disputed(&restored.order_by_client_id(&id).unwrap().id),
                    disputed
                );
            }
            // A private compatibility runner can feed the same synthetic
            // records to the frozen reader. No venue or filesystem input.
            if mode == Mode::LiveControlled
                && std::env::var("MYRMEON_TEST_TERMINAL_COMPAT").as_deref() == Ok("1")
            {
                let trial = Json::object()
                    .set("disputed", Json::Bool(disputed))
                    .set("before", base.recovery_image().unwrap())
                    .set(
                        "events",
                        Json::array(events.iter().map(DomainEvent::to_json).collect()),
                    )
                    .set("full", full)
                    .set("compact", compact);
                println!("TERMINAL_COMPAT {}", trial.canonical_string());
            }
            let mut replay = base.clone();
            for event in &events {
                EconomicCore::replay_event(&mut replay, event).unwrap();
                if disputed {
                    assert!(replay.has_unresolved_settlement());
                    assert!(replay
                        .order_by_client_id(&id)
                        .unwrap()
                        .reserved_cash
                        .is_positive());
                }
            }
            assert_eq!(replay.semantic_snapshot(), core.semantic_snapshot());
            let next = if disputed { batch } else { open_report(&[]) };
            let again = native_outcome(&mut replay, next, 4);
            assert_eq!(again.liability_recovered(), !disputed);
            assert!(replay.drain_events().is_empty());
        }
    }
}

#[test]
fn native_terminal_legacy_ioc_allows_expiry_but_never_open() {
    let mut f = core_fixture_for(Mode::LiveControlled, "binance");
    let proposal = core_proposal(&f, 0, Side::Buy, "100", "3");
    let id = hand_off_order(&mut f, 0, &proposal, false);
    f.core.drain_events();
    let original = f.core.order_by_client_id(&id).unwrap().clone();
    assert!(original.native_order.is_none());
    let mut batch = open_report(&[(&id, "81")]);
    assert!(!native_outcome(&mut f.core, batch.clone(), 2).liability_recovered());
    assert!(f.core.drain_events().is_empty());
    assert_eq!(f.core.order_by_client_id(&id), Some(&original));
    batch.orders[0].state = RecoveryOrderState::Terminal;
    batch.orders[0].native_trade_ids.push("12".into());
    batch.evidence.trades.push(open_trade(&id, "81", "12"));
    let qty = batch.evidence.trades[0].qty;
    batch.evidence.terminals.push(VenueTerminalWitness {
        report: VenueReport {
            claim_position: None,
            venue: original.venue,
            account: f.core.config().descriptor.account.clone(),
            instrument: original.instrument,
            client_order_id: id.clone(),
            venue_order_id: "81".into(),
            native_trade_id: None,
            kind: VenueReportKind::Expired,
            qty,
            price: original.price,
            fee: Cash::ZERO,
            fee_asset: f.core.config().quote.clone(),
            gross_quote: None,
            time: LogicalTime::new(f.core.timeline().clone(), 1300),
            provenance: "binance:order".into(),
        },
        product: Product::Spot,
        cumulative_qty: qty,
    });
    for id_alias in ["0", "0081", "oco:81"] {
        let mut bad = batch.clone();
        let mut copy = f.core.clone();
        bad.orders[0].venue_order_id = Some(id_alias.into());
        bad.evidence.trades[0].venue_order_id = id_alias.into();
        bad.evidence.terminals[0].report.venue_order_id = id_alias.into();
        assert!(!native_outcome(&mut copy, bad, 3).liability_recovered());
        assert!(copy.drain_events().is_empty());
    }
    let outcome = native_outcome(&mut f.core, batch, 3);
    assert!(outcome.liability_recovered(), "{:?}", outcome.diagnostics);
    assert!(!outcome.narrow_personal_recovery_eligible());
    let order = f.core.order_by_client_id(&id).unwrap();
    assert_eq!(order.state, OrderState::Expired);
    assert_eq!(order.filled_qty, Cash::from(qty));
    assert_eq!(order.fills.len(), 1);
    assert!(order.reserved_cash.is_zero());
}

#[test]
fn native_terminal_signed_rejection_survives_replay_with_the_original_proof() {
    use myrmeon_core::oms::{BINANCE_VERIFIED_ALGO_REJECTION, BINANCE_VERIFIED_ZERO_REJECTION};
    for acknowledged in [false, true] {
        let mut f = core_fixture_for(Mode::LiveControlled, "binance");
        let client = lost_ack_order(&mut f, 0, "BTCUSDT", true);
        f.core.drain_events();
        let mut batch = open_report(&[(&client, "91")]);
        if acknowledged {
            assert!(native_outcome(&mut f.core, batch.clone(), 2).liability_recovered());
            f.core.drain_events();
        }
        let original = f.core.order_by_client_id(&client).unwrap().clone();
        assert_eq!(
            original.state,
            if acknowledged {
                OrderState::Acked
            } else {
                OrderState::Unknown
            }
        );
        assert!(original.reserved_cash.is_positive());
        let reject = VenueReport {
            claim_position: None,
            venue: original.venue.clone(),
            account: f.core.config().descriptor.account.clone(),
            instrument: original.instrument.clone(),
            client_order_id: client.clone(),
            venue_order_id: "91".into(),
            native_trade_id: None,
            kind: VenueReportKind::Rejected,
            qty: Qty::ZERO,
            price: Price::ZERO,
            fee: Cash::ZERO,
            fee_asset: f.core.config().quote.clone(),
            gross_quote: None,
            time: LogicalTime::new(f.core.timeline().clone(), 1300),
            provenance: BINANCE_VERIFIED_ZERO_REJECTION.into(),
        };
        batch.orders[0].state = RecoveryOrderState::Terminal;
        batch.evidence.terminals.push(VenueTerminalWitness {
            product: Product::Spot,
            cumulative_qty: Qty::ZERO,
            report: reject.clone(),
        });
        for case in 0..6 {
            let mut bad = batch.clone();
            let row = &mut bad.evidence.terminals[0].report;
            match case {
                0 => row.provenance = "binance:reject:NONE:ORDER_REJECTED".into(),
                1 => row.provenance = BINANCE_VERIFIED_ALGO_REJECTION.into(),
                2 => row.price = Price::parse("100").unwrap(),
                3 => row.venue_order_id = "92".into(),
                4 => row.native_trade_id = Some("4".into()),
                _ => bad.orders[0].native_trade_ids.push("4".into()),
            }
            let mut test = f.core.clone();
            let outcome = native_outcome(&mut test, bad, 3);
            assert!(!outcome.liability_recovered() && !outcome.restore_complete);
            assert_eq!(test.order_by_client_id(&client), Some(&original));
            assert!(test.drain_events().is_empty());
        }
        let mut replay = f.core.clone();
        let outcome = native_outcome(&mut f.core, batch, 3);
        assert!(outcome.liability_recovered(), "{:?}", outcome.diagnostics);
        let order = f.core.order_by_client_id(&client).unwrap();
        assert_eq!(order.state, OrderState::Rejected);
        assert!(order.reserved_cash.is_zero() && order.fills.is_empty());
        let events = f.core.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, DomainEventType::OrderTerminal);
        let proof = VenueReport::from_json(events[0].payload.get("report").unwrap()).unwrap();
        assert_eq!(proof.provenance, BINANCE_VERIFIED_ZERO_REJECTION);
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.semantic_snapshot(), f.core.semantic_snapshot());
        replay.apply_report(&reject, &reject.time, &f.mono).unwrap();
        assert!(replay.drain_events().is_empty());
        assert!(native_outcome(&mut replay, open_report(&[]), 4).liability_recovered());
    }
}

// Reconstruct each possible durable cut on a new kernel. A cut models
// process loss after a verified prefix, without fabricating a venue fill.
#[test]
#[ignore = "requires a disposable loopback PostgreSQL Journal"]
fn controlled_pg_terminal_correction_cuts() {
    let cfg = live_pg_config().expect("isolated PG required");
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.database, "interval_test");
    let mut pg = PgConnection::connect(&cfg).unwrap();
    crate::journal::ensure_schema(&mut pg).unwrap();
    let boot = temp_dir("terminal-cuts");
    for disputed in [false, true] {
        let domain = format!("a6-{}-{}", std::process::id(), u8::from(disputed));
        let mode = Mode::LiveControlled;
        let (mut reference, id, mut batch, prefix) = seed_terminal_gap(mode, &domain);
        assert_eq!(prefix.first().unwrap().sequence, 1);
        if disputed {
            batch.evidence.terminals[0].report.kind = VenueReportKind::Expired;
        }
        let result = native_outcome(&mut reference, batch.clone(), 3);
        assert_eq!(result.liability_recovered(), !disputed);
        let corrections = reference.drain_events();
        let n = corrections.len();
        assert!(n >= 2);
        let expected = reference.order_by_client_id(&id).unwrap().clone();
        let mut config = reconciliation_config(cfg.port, None, boot.join("boot.json"));
        config.pg = cfg.clone();
        config.timeline = reference.timeline().as_str().into();
        config.stream_id = format!("domain:{domain}");
        let stream = pg::quote_literal(&config.stream_id);
        let publish = |pg: &mut PgConnection, events: &[DomainEvent]| {
            paging_checks::insert_fixture_events(pg, &stream, events);
            for e in events {
                pg.simple_query(&format!(
                    "INSERT INTO myrmeon_journal.journal_streams (stream_id, epoch, durable_prefix, durable_digest)
                     VALUES ({stream}, {}, {}, '{}') ON CONFLICT (stream_id, epoch)
                     DO UPDATE SET durable_prefix=EXCLUDED.durable_prefix, durable_digest=EXCLUDED.durable_digest",
                    e.stream_epoch, e.sequence, e.event_id.hex())).unwrap();
            }
        };
        publish(&mut pg, &prefix);
        for cut in 0..=n {
            let head = if cut == 0 {
                prefix.last().unwrap()
            } else {
                let next = &corrections[cut - 1];
                publish(&mut pg, std::slice::from_ref(next));
                next
            };
            let mut core = core_fixture_for_domain(mode, "binance", &domain).core;
            let mut calls = 0;
            let mut collect = |replayed: &EconomicCore| {
                calls += 1;
                assert_eq!(replayed.seq(), head.sequence);
                let order = replayed.order_by_client_id(&id).unwrap();
                if disputed && cut > 0 {
                    assert!(replayed.terminal_disputed(&order.id));
                    assert!(order.reserved_cash.is_positive());
                }
                Ok(if order_needs_recovery_observation(replayed, order) {
                    batch.clone()
                } else {
                    open_report(&[])
                })
            };
            let outcome = restore_with_clock_collected_report(
                &config,
                &mut core,
                head.stream_epoch + 1,
                &AuthorityClockHandle::new("terminal-cuts"),
                RecoveryAccount::External(None),
                Some((head.sequence, head.event_id)),
                RecoveryProbe::Native(&mut collect),
            )
            .unwrap();
            assert_eq!(calls, 1);
            assert_eq!(outcome.replay.last_sequence, head.sequence);
            assert_eq!(
                outcome.liability_recovered(),
                !disputed,
                "cut {cut} {:?}",
                outcome.diagnostics
            );
            assert_eq!(core.has_unresolved_settlement(), disputed);
            let settled = core.order_by_client_id(&id).unwrap();
            assert_eq!(settled.state, expected.state);
            assert_eq!(settled.filled_qty, expected.filled_qty);
            assert_eq!(settled.fills.len(), 2);
            assert_eq!(settled.fees, expected.fees);
            assert_eq!(settled.reserved_cash, expected.reserved_cash);
            assert_eq!(
                core.ledger().to_state_json(),
                reference.ledger().to_state_json()
            );
            let new_events = core.drain_events();
            let count = |kind| {
                corrections[..cut]
                    .iter()
                    .chain(&new_events)
                    .filter(|e| e.event_type == kind)
                    .count()
            };
            assert_eq!(count(DomainEventType::FillApplied), 1, "cut {cut}");
            assert_eq!(count(DomainEventType::TransportInstalled), 0, "cut {cut}");
            let markers = corrections[..cut]
                .iter()
                .chain(&new_events)
                .filter(|e| e.payload.str_field("disposition") == Ok("TERMINAL_DISPUTE_V1"))
                .count();
            assert_eq!(markers, usize::from(disputed), "cut {cut}");
            if cut == n {
                assert!(new_events.is_empty());
            }
            eprintln!("LIVE_PG A6 disputed={disputed} cut={cut}/{n} head={} new={} fills=2 markers={markers}",
                      head.sequence, new_events.len());
        }
    }
    std::fs::remove_dir(&boot).unwrap();
}

#[test]
fn native_terminal_rejects_unbound_or_incomplete_history_before_charging() {
    let (base, id, complete) = terminal_gap(Mode::LiveControlled);
    for case in 0..12 {
        let mut core = base.clone();
        let mut batch = complete.clone();
        let w = &mut batch.evidence.terminals[0];
        w.report.kind = VenueReportKind::Expired;
        match case {
            0 => w.report.venue_order_id = "102".into(),
            1 => w.report.time.timeline_id = TimelineId::new("another").unwrap(),
            2 => w.report.fee = Cash::parse("0.1").unwrap(),
            3 => w.report.qty = Qty::ZERO,
            4 => w.cumulative_qty = Qty::parse("1").unwrap(),
            5 => batch.evidence.trades[0].fee = Cash::ZERO,
            6 => batch.orders[0].native_trade_ids[1] = "11".into(),
            7 => batch.evidence.trades[1].venue_order_id = "102".into(),
            8 => batch.evidence.terminals.clear(),
            9 => batch
                .evidence
                .terminals
                .push(batch.evidence.terminals[0].clone()),
            10 => batch.orders[0].venue_order_id = None,
            _ => batch.evidence.trades[1].side = Side::Sell,
        }
        let outcome = native_outcome(&mut core, batch, 3);
        assert!(
            !outcome.restore_complete && !outcome.liability_recovered(),
            "case {case}"
        );
        assert_eq!(
            core.order_by_client_id(&id),
            base.order_by_client_id(&id),
            "case {case}"
        );
        assert!(core.drain_events().is_empty(), "case {case}");
    }
}
