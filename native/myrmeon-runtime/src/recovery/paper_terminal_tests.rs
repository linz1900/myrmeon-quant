use super::*;
use myrmeon_core::simulation::LIQUIDITY_MODEL;

fn opening() -> CoreFixture {
    let mut f = core_fixture();
    f.core
        .allocate(
            &StrategyId::new("s2").unwrap(),
            &AssetId::new("USDT").unwrap(),
            Cash::parse("400").unwrap(),
        )
        .unwrap();
    f
}

fn buys(owners: &[&str]) -> (Vec<DurableEpoch>, Vec<VenueTerminalWitness>) {
    let mut f = opening();
    let mut records = vec![];
    for (slot, name) in owners.iter().enumerate() {
        f.strategy = StrategyId::new(*name).unwrap();
        let p = core_proposal(&f, slot as u32, Side::Buy, "100", "1");
        let receipt = f
            .core
            .admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
            .unwrap();
        let mut report = core_fill_report(
            &f,
            &receipt.order_refs[0],
            &format!("trade-{slot}"),
            VenueReportKind::Filled,
            "1",
            "100",
            "0.1",
        );
        report.gross_quote = Some(Cash::parse("100").unwrap());
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        records.push(VenueTerminalWitness {
            cumulative_qty: report.qty,
            product: Product::Spot,
            report,
        });
    }
    (captured_core_epochs(f.core.drain_events()), records)
}

#[cfg(feature = "paper-fee-fixtures")]
#[test]
fn paper_zero_prefix_requires_the_replayed_attempt_and_all_other_terminals() {
    check_unsent_sale(Digest::of(b"transport-zero-prefix"));
}

#[cfg(feature = "paper-fee-fixtures")]
#[test]
fn paper_risk_veto_requires_the_replayed_attempt_and_all_other_terminals() {
    check_unsent_sale(crate::gateway::NotSentReason::RiskRestricted.wire_digest());
}

#[cfg(feature = "paper-fee-fixtures")]
#[test]
fn paper_closed_gate_requires_the_replayed_attempt_and_all_other_terminals() {
    check_unsent_sale(crate::gateway::NotSentReason::StopClosed.wire_digest());
}

#[cfg(feature = "paper-fee-fixtures")]
fn check_unsent_sale(wire_digest: Digest) {
    use myrmeon_core::event::{TransportFact, TransportKind};
    use myrmeon_core::ids::SendAttemptId;
    use paper_first_adapter::{covered, verify_unsent};

    let (history, records) = buys(&["s1"]);
    let mut f = opening();
    replay_durable_epochs(&history, &mut f.core).unwrap();
    assert!(verify_unsent(&f.core, &history).unwrap().is_none());
    f.core.drain_events();
    let proposal = core_proposal(&f, 1, Side::Sell, "100", "1");
    let receipt = f
        .core
        .admit(
            &proposal,
            &f.logical,
            &f.mono,
            Some(Price::parse("100").unwrap()),
        )
        .unwrap();
    let order = &receipt.order_refs[0];
    let id = order.logical_order_id;
    let fact = TransportFact {
        writer_id: "gw1".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
        logical_order_id: id,
        kind: TransportKind::ProvenNotSent,
        wire_digest,
        clock: f.mono.clone(),
        causal_ref: None,
    };
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    let mut events = history[0].events.clone();
    events.extend(f.core.drain_events());
    let epochs = captured_core_epochs(events.clone());
    let mut core = opening().core;
    replay_durable_epochs(&epochs, &mut core).unwrap();
    let before = core.semantic_digest();
    let proof = verify_unsent(&core, &epochs).unwrap();
    assert_eq!(proof.unwrap().order_id(), id.hex());
    assert!(!core.paper_terminal_coverage(&records));
    assert!(!covered(&core, &records, None));
    assert!(covered(&core, &records, proof));
    // The ordinary /2 route accepts only a real risk veto. The split-fee
    // fixture above has separate rules for zero prefixes and a closed gate.
    assert_eq!(core.paper_mixed_coverage(&epochs, &records),
        wire_digest == crate::gateway::NotSentReason::RiskRestricted.wire_digest());
    assert!(!covered(&core, &[], proof));
    let mut changed = records.clone();
    changed[0].report.fee = Cash::ZERO;
    assert!(!covered(&core, &changed, proof));
    changed.push(records[0].clone());
    assert!(!covered(&core, &changed, proof));

    let end = events.len();
    // Replay the changed prefix into a new owner, so matching the event
    // digest or the final OMS state alone cannot make this test pass.
    for (name, value) in [
        ("price", Json::str("99")),
        ("qty", Json::str("0.5")),
        ("deadline_mono_ns", Json::int(order.deadline_mono_ns + 1)),
    ] {
        let mut other = events.clone();
        let install = &mut other[end - 3];
        install.payload = install.payload.clone().set(name, value);
        install.payload_digest = Digest::of_json(&install.payload);
        install.event_id = install.compute_event_id();
        let altered = captured_core_epochs(other);
        let mut restored = opening().core;
        replay_durable_epochs(&altered, &mut restored).unwrap();
        assert!(verify_unsent(&restored, &altered).is_err(), "{name}");
    }
    let rejects = |events| assert!(verify_unsent(&core, &captured_core_epochs(events)).is_err());
    let mut substituted = events.clone();
    let mut changed = fact.clone();
    changed.wire_digest = if wire_digest == Digest::of(b"transport-zero-prefix") {
        crate::gateway::NotSentReason::RiskRestricted.wire_digest()
    } else {
        Digest::of(b"transport-zero-prefix")
    };
    substituted[end - 2].payload = changed.to_json();
    rejects(substituted);
    let mut other = events.clone();
    let row = &mut other[end - 2];
    changed.wire_digest = crate::gateway::NotSentReason::DuplicateClaim.wire_digest();
    row.payload = changed.to_json();
    row.payload_digest = Digest::of_json(&row.payload);
    row.event_id = row.compute_event_id();
    rejects(other);
    rejects(events[..end - 1].to_vec());
    let mut extra = events.clone();
    extra.push(events[end - 1].clone());
    rejects(extra);
    let mut other = events.clone();
    other[end - 1].attempt_ref = None;
    rejects(other);
    let mut other = events.clone();
    other[end - 2].auth_generation += 1;
    rejects(other);
    let mut other = events.clone();
    other[end - 3].stream_epoch += 1;
    rejects(other);
    for change in [
        (|f: &mut TransportFact| f.writer_sequence += 1) as fn(&mut TransportFact),
        |f| f.kind = TransportKind::WriteFailed,
        |f| f.wire_digest = Digest::of(b"another prefix"),
        |f| f.attempt_id = SendAttemptId::derive(f.logical_order_id, 0, 2),
    ] {
        let mut altered = fact.clone();
        change(&mut altered);
        let mut other = events.clone();
        other[end - 2].payload = altered.to_json();
        rejects(other);
    }
    assert_eq!(before, core.semantic_digest());
}

#[test]
fn shared_paper_mixed_history_partitions_every_order_once() {
    use myrmeon_core::event::{TransportFact, TransportKind};
    use myrmeon_core::ids::SendAttemptId;

    let (history, mut records) = buys(&["s1", "s2"]);
    let mut f = opening();
    replay_durable_epochs(&history, &mut f.core).unwrap();
    f.core.drain_events();
    let proposal = core_proposal(&f, 2, Side::Buy, "100", "1");
    let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
    let order = &receipt.order_refs[0];
    let id = order.logical_order_id;
    let fact = TransportFact {
        writer_id: "gw1".into(),
        writer_sequence: 1,
        attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
        logical_order_id: id,
        kind: TransportKind::ProvenNotSent,
        wire_digest: crate::gateway::NotSentReason::RiskRestricted.wire_digest(),
        clock: f.mono.clone(),
        causal_ref: None,
    };
    f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
    let mut rows = history[0].events.clone();
    rows.extend(f.core.drain_events());
    let epochs = captured_core_epochs(rows.clone());
    let mut core = opening().core;
    replay_durable_epochs(&epochs, &mut core).unwrap();
    let before = core.semantic_digest();
    records.reverse();
    assert!(core.paper_mixed_coverage(&epochs, &records));
    assert!(!core.paper_unsent_coverage(&epochs));
    assert!(!core.paper_terminal_coverage(&records));
    assert!(!core.paper_mixed_coverage(&epochs, &records[..1]));
    assert!(!core.paper_mixed_coverage(&epochs, &[records[0].clone(), records[0].clone()]));
    let mut changed = records.clone();
    changed[0].report.client_order_id = order.client_order_id.as_str().to_owned();
    assert!(!core.paper_mixed_coverage(&epochs, &changed));
    changed[0] = records[0].clone();
    changed[0].report.fee = Cash::ZERO;
    assert!(!core.paper_mixed_coverage(&epochs, &changed));
    for index in rows.len()-4..rows.len() {
        let mut missing = rows.clone();
        missing.remove(index);
        assert!(!core.paper_mixed_coverage(&captured_core_epochs(missing), &records));
    }
    let mut other = rows;
    let last = other.last_mut().unwrap();
    last.order_ref = history[0].events[1].order_ref;
    last.event_id = last.compute_event_id();
    assert!(!core.paper_mixed_coverage(&captured_core_epochs(other), &records));
    assert_eq!(before, core.semantic_digest());
}

#[test]
fn shared_paper_terminal_coverage_joins_original_orders_not_strategy_counts() {
    let (epochs, mut records) = buys(&["s1", "s1", "s2"]);
    let mut core = opening().core;
    replay_durable_epochs(&epochs, &mut core).unwrap();
    let before = core.semantic_digest();
    records.reverse();
    assert!(core.paper_terminal_coverage(&records));
    // Both owners still have evidence, but one of s1's orders is missing.
    assert!(!core.paper_terminal_coverage(&records[..2]));
    let mut extra = records.clone();
    extra.push(records[0].clone());
    assert!(!core.paper_terminal_coverage(&extra));
    let rejects = |change: fn(&mut VenueTerminalWitness)| {
        let mut rows = records.clone();
        change(&mut rows[0]);
        assert!(!core.paper_terminal_coverage(&rows));
    };
    rejects(|row| row.report.client_order_id = "other".into());
    rejects(|row| row.report.venue_order_id = "other".into());
    rejects(|row| row.report.venue_order_id = "v-trade-0".into());
    rejects(|row| row.report.kind = VenueReportKind::Canceled);
    rejects(|row| row.cumulative_qty = Qty::ZERO);
    rejects(|row| row.report.native_trade_id = Some("trade-0".into()));
    rejects(|row| row.report.fee = Cash::ZERO);
    rejects(|row| row.report.account = AccountId::new("other").unwrap());
    let mut duplicated = records.clone();
    duplicated[1] = records[0].clone();
    assert!(!core.paper_terminal_coverage(&duplicated));
    let mut swapped = records.clone();
    swapped[0].report.venue_order_id = records[1].report.venue_order_id.clone();
    swapped[1].report.venue_order_id = records[0].report.venue_order_id.clone();
    assert!(!core.paper_terminal_coverage(&swapped));
    assert_eq!(before, core.semantic_digest());
}

#[test]
fn shared_paper_terminal_coverage_distinguishes_last_fill_from_cumulative_total() {
    let mut f = opening();
    let p = core_proposal(&f, 0, Side::Buy, "100", "2");
    let receipt = f
        .core
        .admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
        .unwrap();
    let mut report = core_fill_report(
        &f,
        &receipt.order_refs[0],
        "first",
        VenueReportKind::PartiallyFilled,
        "1",
        "100",
        "0.1",
    );
    report.gross_quote = Some(Cash::parse("100").unwrap());
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    report.kind = VenueReportKind::Filled;
    report.native_trade_id = Some("last".into());
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let epochs = captured_core_epochs(f.core.drain_events());
    let mut core = opening().core;
    replay_durable_epochs(&epochs, &mut core).unwrap();
    let mut row = VenueTerminalWitness {
        report,
        cumulative_qty: Qty::parse("2").unwrap(),
        product: Product::Spot,
    };
    assert!(core.paper_terminal_coverage(std::slice::from_ref(&row)));
    row.report.native_trade_id = Some("first".into());
    assert!(!core.paper_terminal_coverage(&[row]));
}

#[test]
fn b1_paper_range_requires_sealed_close_and_every_simulator_terminal() {
    use myrmeon_core::core::{ClientIdFormat, ClientRangeRequest, ShutdownCut};
    use myrmeon_core::ids::ScopeId;
    for (filled, extend) in [(false, false), (true, false), (true, true)] {
        let mut f = opening();
        let first = PaperRange {
            opening: Digest::of(b"opening"), session: Digest::of(b"paper-writer"), epoch: 1,
            start: 1, end: 101, receipt: None,
        };
        let mut pin = first;
        f.core.fence_paper_client_ids().unwrap();
        let request = ClientRangeRequest {
            opening_digest: pin.opening, recovery_anchor: Digest::of(b"prefix"), session_id: pin.session,
            writer_epoch: 1, stream_id: myrmeon_core::multidomain::journal_stream_id(&f.core.config().descriptor.risk_domain),
            predecessor: Digest::ZERO, durable_prefix: 0, durable_digest: Digest::ZERO,
            verified_upper_bound: Some(pin.start), start: pin.start, end_exclusive: pin.end,
            format: ClientIdFormat::Decimal, slots: vec![],
        };
        let row = f.core.reserve_paper_client_ids(request.clone(), &f.logical, &f.mono).unwrap();
        let mut events = f.core.drain_events();
        f.core.confirm_paper_client_ids(&row).unwrap();
        if extend {
            let anchor = EconomicCore::paper_client_marker(&row, false).unwrap();
            let next = f.core.extend_paper_client_ids(ClientRangeRequest {
                recovery_anchor: Digest::of_json(&anchor), predecessor: row.event_id,
                durable_prefix: row.sequence, durable_digest: row.event_id,
                verified_upper_bound: Some(first.end), start: first.end, end_exclusive: 201,
                ..request
            }, &f.logical, &f.mono).unwrap();
            events.extend(f.core.drain_events());
            f.core.confirm_paper_client_extension(&next).unwrap();
            pin = PaperRange {
                start: first.end, end: 201, receipt: Some((next.sequence, next.event_id)), ..first
            };
            // A committed extension with no use of the new segment still
            // requires its own marker, never the last visible order number.
            assert!(pin.matches(&next));
            assert!(!PaperRange { receipt: None, ..pin }.matches(&next));
            assert!(!PaperRange { receipt: Some((next.sequence, row.event_id)), ..pin }.matches(&next));
        }
        let mut trades = vec![];
        let mut terminals = vec![];
        if filled {
            let p = core_proposal(&f, 0, Side::Buy, "100", "1");
            let receipt = f.core.admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
            let mut report = core_fill_report(&f, &receipt.order_refs[0], "trade", VenueReportKind::Filled, "1", "100", "0.1");
            report.gross_quote = Some(Cash::parse("100").unwrap());
            f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            trades.push(VenueTrade {
                claim_position: None, gross_quote: report.gross_quote, instrument: Some(report.instrument.clone()),
                fee_asset: Some(report.fee_asset.clone()), venue_order_id: report.venue_order_id.clone(),
                client_order_id: report.client_order_id.clone(), native_trade_id: "trade".into(),
                side: Side::Buy, qty: report.qty, price: report.price, fee: report.fee, at_ns: report.time.ticks_ns,
            });
            terminals.push(VenueTerminalWitness { cumulative_qty: report.qty, product: Product::Spot, report });
        }
        f.core.stop_for_command("lane", "stop", "maintenance-upgrade-restart", &f.logical, &f.mono).unwrap();
        events.extend(f.core.drain_events());
        let cut = ShutdownCut {
            scope: ScopeId::new("lane").unwrap(), writer_instance: Digest::of(b"writer"),
            shutdown_command: "drain".into(), stop_command: "stop".into(), gateway_facts: 0,
            venue_reports: u64::from(filled), monitor_clients: vec![],
            durable_prefix: f.core.seq(), durable_digest: f.core.last_event_id().unwrap(),
        };
        f.core.record_shutdown_boundary(&cut, &f.logical, &f.mono).unwrap();
        events.extend(f.core.drain_events());
        let check = |closed: bool, exact: bool, companion: bool, complete: bool| {
            let mut core = opening().core;
            let n = events.len() - usize::from(!closed);
            let replay = replay_durable_epochs(&captured_core_epochs(events[..n].to_vec()), &mut core).unwrap();
            let mut config = reconciliation_config(1, None, "unused".into());
            config.timeline = f.timeline.as_str().into();
            let mut inputs = load_reconciliation_inputs(&config, RecoveryAccount::LocalPaperRange(
                if exact { pin } else if extend { first } else { PaperRange { end: 102, ..pin } }
            ), false);
            config.venue_tape = Some("in-memory".into());
            inputs.observed_trades = Some(trades.clone());
            if companion {
                inputs.simulator_header = Some(Json::object()
                    .set("account", Json::str("acct-sim")).set("product", Json::str("SPOT"))
                    .set("instrument", Json::str("BTCUSDT")).set("venue", Json::str("sim")));
                if complete { inputs.terminals = terminals.clone(); }
            }
            let outcome = reconcile_restored(&config, &mut core, &AuthorityClockHandle::new("paper-reopen"), 2,
                inputs, RestoredPrefix {
                    replay, prior_horizon: 1000, account_horizon: 1000,
                    checkpoint_status: "DISABLED".into(), checkpoint_base: 0, checkpoint_details: Json::Null,
                    native_report: None, previously_witnessed_account: false,
                }).unwrap();
            assert_eq!(outcome.restore_complete, closed && exact && companion && complete, "{:?}", outcome.diagnostics);
            assert!(core.is_stopped());
            assert_eq!(core.reserved_client_upper_bound(), Some(pin.end));
        };
        check(true, true, true, true);
        check(false, true, true, true);
        // Old /1 still on disk if the process died before sealing the /2 ACK.
        check(true, false, true, true);
        if !extend {
            check(true, true, false, true);
            if filled { check(true, true, true, false); }
        }
    }
}

#[test]
fn shared_paper_terminal_coverage_requires_zero_fill_cancellation() {
    let mut f = opening();
    let p = core_proposal(&f, 0, Side::Buy, "100", "1");
    let receipt = f
        .core
        .admit(&p, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
        .unwrap();
    let mut report = core_fill_report(
        &f,
        &receipt.order_refs[0],
        "cancel",
        VenueReportKind::Canceled,
        "0",
        "100",
        "0",
    );
    report.native_trade_id = None;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let mut row = VenueTerminalWitness {
        report,
        cumulative_qty: Qty::ZERO,
        product: Product::Spot,
    };
    assert!(f.core.paper_terminal_coverage(std::slice::from_ref(&row)));
    row.report.kind = VenueReportKind::Expired;
    assert!(!f.core.paper_terminal_coverage(&[row]));
}

// Both decisions consume the same tick before either writer result. Vary the
// durable cut, not the independent observation or the opening books.
#[test]
fn shared_paper_pair_requires_each_install_and_write_disposition() {
    use myrmeon_core::event::{TransportFact, TransportKind};
    use myrmeon_core::ids::SendAttemptId;

    let mut f = opening();
    let mut orders = Vec::new();
    for owner in ["s1", "s2"] {
        f.strategy = StrategyId::new(owner).unwrap();
        let proposal = core_proposal(&f, 0, Side::Buy, "100", "1");
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, Some(Price::parse("100").unwrap())).unwrap();
        let [order] = receipt.order_refs.as_slice() else { panic!("expected one buy") };
        assert_eq!(order.reserved_cash, Cash::parse("100.1").unwrap());
        orders.push(order.clone());
    }
    assert_ne!(orders[0].client_order_id, orders[1].client_order_id);
    // Resolve the second order first. Its refusal cannot free the first hold.
    for (index, order) in orders.iter().rev().enumerate() {
        let id = order.logical_order_id;
        let fact = TransportFact {
            writer_id: "shared-paper".into(),
            writer_sequence: index as u64 + 1,
            attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
            logical_order_id: id,
            kind: TransportKind::ProvenNotSent,
            wire_digest: crate::gateway::NotSentReason::RiskRestricted.wire_digest(),
            clock: f.mono.clone(),
            causal_ref: None,
        };
        f.core.install_transport_fact(&fact, &f.logical, &f.mono).unwrap();
    }
    let events = f.core.drain_events();
    use DomainEventType::{DecisionAccepted, OrderInstalled, ReservationReleased, TransportInstalled};
    assert_eq!(events.iter().map(|e| e.event_type).collect::<Vec<_>>(), [
        DecisionAccepted, OrderInstalled, DecisionAccepted, OrderInstalled,
        TransportInstalled, ReservationReleased, TransportInstalled, ReservationReleased,
    ]);
    let dir = temp_dir("paper-pair-cuts");
    let path = dir.join("tape");
    drop(DurableLog::open(&path).unwrap());
    let mut config = reconciliation_config(1, Some(path.clone()), dir.join("unused"));
    config.timeline = f.timeline.as_str().to_owned();
    let quote = AssetId::new("USDT").unwrap();
    for (cut, pending, unknown, held) in [
        (1, 1, 0, [true, false]),
        (3, 1, 1, [true, true]),
        (4, 0, 2, [true, true]),
        (6, 0, 1, [true, false]),
        (8, 0, 0, [false, false]),
    ] {
        let epochs = captured_core_epochs(events[..cut].to_vec());
        let mut core = opening().core;
        let replay = replay_durable_epochs(&epochs, &mut core).unwrap();
        let before = core.ledger().to_state_json();
        let inputs = load_reconciliation_inputs(&config, RecoveryAccount::ClosedLocalSimulator, false);
        assert!(inputs.observed_trades.as_ref().unwrap().is_empty());
        let outcome = reconcile_restored(
            &config,
            &mut core,
            &AuthorityClockHandle::new("shared-paper-pair"),
            2,
            inputs,
            RestoredPrefix {
                replay, prior_horizon: 1000, account_horizon: 1000,
                checkpoint_status: "DISABLED".into(), checkpoint_base: 0,
                checkpoint_details: Json::Null, native_report: None,
                previously_witnessed_account: false,
            },
        ).unwrap();
        let diag = &outcome.diagnostics;
        assert_eq!(outcome.restore_complete, cut == 8, "cut {cut}: {diag:?}");
        assert_eq!(outcome.liability_recovered(), cut == 8);
        assert_eq!(diag.int_field("pending_installations"), Ok(pending));
        assert_eq!(diag.int_field("unknown_open_orders"), Ok(unknown));
        assert_eq!(diag.bool_field("paper_terminal_coverage"), Ok(false));
        assert_eq!(diag.bool_field("paper_unsent_coverage"), Ok(false));
        assert_eq!(diag.bool_field("unsent_review_eligible"), Ok(false));
        let issues = diag.get("witness_differences").unwrap().as_array().unwrap();
        assert_eq!(issues.iter().any(|i| i.as_str().unwrap().starts_with("PENDING_ORDER_INSTALL:")), pending > 0);
        assert_eq!(core.ledger().to_state_json(), before);
        for (index, order) in orders.iter().enumerate() {
            let balance = core.ledger().strategy(&order.strategy_instance).unwrap().assets.balance(&quote);
            assert_eq!(balance.total().unwrap(), Cash::parse(["6000", "400"][index]).unwrap());
            assert_eq!(balance.reserved, if held[index] { order.reserved_cash } else { Cash::ZERO });
        }
        if cut == 6 {
            assert_eq!(outcome.reconciliation.unknown_open_orders, [orders[0].client_order_id.as_str()]);
        }
    }
    let epochs = captured_core_epochs(events.clone());
    let mut replayed = opening().core;
    replay_durable_epochs(&epochs, &mut replayed).unwrap();
    assert!(replayed.paper_unsent_coverage(&epochs));
    assert!(!opening().core.paper_unsent_coverage(&[]));
    for index in 0..events.len() {
        let mut rows = events.clone();
        rows.remove(index);
        assert!(!replayed.paper_unsent_coverage(&captured_core_epochs(rows)), "missing {index}");
    }
    let corrupt = |index: usize, change: fn(&mut DomainEvent)| {
        let mut rows = events.clone();
        let e = &mut rows[index];
        change(e);
        e.payload_digest = Digest::of_json(&e.payload);
        e.event_id = e.compute_event_id();
        assert!(!replayed.paper_unsent_coverage(&captured_core_epochs(rows)));
    };
    corrupt(1, |e| e.payload = e.payload.clone().set("reserved_cash", Json::str("100")));
    corrupt(3, |e| e.strategy_instance = Some(StrategyId::new("s1").unwrap()));
    corrupt(4, |e| e.attempt_ref = None);
    corrupt(5, |e| e.payload = e.payload.clone().set("writer_sequence", Json::int(2)));
    corrupt(6, |e| e.payload = e.payload.clone().set("wire_digest", Json::str(Digest::ZERO.hex())));
    corrupt(7, |e| e.order_ref = None);
    let mut swapped = events.clone();
    swapped.swap(5, 7);
    assert!(!replayed.paper_unsent_coverage(&captured_core_epochs(swapped)));
    let mut mixed = events.clone();
    let mut transport = TransportFact::from_json(&mixed[4].payload).unwrap();
    transport.kind = TransportKind::WriterStarted;
    mixed[4].payload = transport.to_json();
    mixed[4].payload_digest = Digest::of_json(&mixed[4].payload);
    mixed[4].event_id = mixed[4].compute_event_id();
    assert!(!replayed.paper_unsent_coverage(&captured_core_epochs(mixed)));

    // An empty legacy tape without a checked simulator companion cannot
    // witness a new execution even if the account balances reconcile.
    let file = dir.join("account.json");
    let statement = br#"{
        "schema":"myrmeon-account-witness/1","risk_domain":"risk-sim","venue":"sim",
        "account":"acct-sim","product":"SPOT","cutoff_ns":2000,
        "coverage":{"complete":true,"from_ns":0,"through_ns":2000},
        "positions":[],"settlements":[],
        "balances":[{"asset":"BTC","free":"5","locked":"0"},
                    {"asset":"USDT","free":"10000","locked":"0"}]
    }"#;
    std::fs::write(&file, statement).unwrap();
    let account = RecoveryAccount::External(Some(WitnessFile {
        path: &file, pin: Some(WitnessPin::RawBytesV1(Digest::of(statement))),
    }));
    let read = || load_reconciliation_inputs(&config, account, false);
    let mut legacy = read();
    legacy.verify_paper_unsent(&replayed, &epochs);
    assert!(!legacy.paper_unsent_coverage);
    let tape = DurableLog::open(&path).unwrap();
    let mut companion = DurableLog::open(&dir.join("tape.market-journal")).unwrap();
    let header = Json::object()
        .set("kind", Json::str("BASELINE"))
        .set("model", Json::str(LIQUIDITY_MODEL))
        .set("instrument", Json::str("BTCUSDT"))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("acct-sim"))
        .set("product", Json::str("SPOT"))
        .set("trade_prefix", Json::int(tape.last_sequence() as i64))
        .set("trade_digest", Json::str(tape.last_digest().hex()));
    companion.append(&header, true).unwrap();
    drop(companion);
    drop(tape);
    let mut absent = read();
    absent.account = None;
    absent.verify_paper_unsent(&replayed, &epochs);
    assert!(!absent.paper_unsent_coverage);
    let mut sent = read();
    sent.terminals = buys(&["s1"]).1;
    sent.verify_paper_unsent(&replayed, &epochs);
    assert!(!sent.paper_unsent_coverage);
    for valid in [true, false] {
        let mut core = opening().core;
        let replay = replay_durable_epochs(&epochs, &mut core).unwrap();
        let mut inputs = read();
        if !valid {
            inputs.account = Some(inputs.account.take().unwrap().set("balances", Json::array(vec![])));
        }
        inputs.verify_paper_unsent(&core, &epochs);
        assert!(inputs.paper_unsent_coverage);
        let outcome = reconcile_restored(
            &config, &mut core, &AuthorityClockHandle::new("shared-paper-pair"), 2, inputs,
            RestoredPrefix {
                replay, prior_horizon: 1000, account_horizon: 1000,
                checkpoint_status: "DISABLED".into(), checkpoint_base: 0,
                checkpoint_details: Json::Null, native_report: None,
                previously_witnessed_account: false,
            },
        ).unwrap();
        let diag = &outcome.diagnostics;
        assert_eq!(outcome.restore_complete, valid, "{diag:?}");
        assert_eq!(diag.bool_field("paper_unsent_coverage"), Ok(valid), "{diag:?}");
        assert_eq!(diag.bool_field("paper_terminal_coverage"), Ok(false));
        assert_eq!(diag.int_field("terminal_witnesses"), Ok(0));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// Preserve both trades, the complete economic prefix and an independently
// pinned balance statement. Only the companion's last complete row disappears.
#[test]
fn shared_paper_terminal_coverage_detects_valid_short_companion_despite_account_match() {
    let (epochs, records) = buys(&["s1", "s2"]);
    let dir = temp_dir("paper-terminal");
    let path = dir.join("trades");
    let mut tape = DurableLog::open(&path).unwrap();
    let mut companion = DurableLog::open(&dir.join("trades.market-journal")).unwrap();
    let anchored = |row: Json, tape: &DurableLog| {
        row.set("trade_prefix", Json::int(tape.last_sequence() as i64))
            .set("trade_digest", Json::str(tape.last_digest().hex()))
    };
    let header = Json::object()
        .set("kind", Json::str("BASELINE"))
        .set("model", Json::str(LIQUIDITY_MODEL))
        .set("instrument", Json::str("BTCUSDT"))
        .set("venue", Json::str("sim"))
        .set("account", Json::str("acct-sim"))
        .set("product", Json::str(Product::Spot.as_str()));
    companion.append(&anchored(header, &tape), true).unwrap();
    let mut cut = 0;
    for record in &records {
        let r = &record.report;
        let trade = tape_payload(
            &r.client_order_id,
            r.native_trade_id.as_deref().unwrap(),
            "1",
            "100",
            "0.1",
        )
        .set("liquidity_model", Json::str(LIQUIDITY_MODEL))
        .set("instrument", Json::str("BTCUSDT"))
        .set("fee_asset", Json::str("USDT"))
        .set("gross_quote", Json::str("100"))
        .set("at_ns", Json::int(r.time.ticks_ns));
        tape.append(&trade, true).unwrap();
        cut = companion.byte_len().unwrap();
        let terminal = Json::object()
            .set("kind", Json::str("TERMINAL"))
            .set("report", r.to_json())
            .set("cumulative_qty", Json::str("1"))
            .set("product", Json::str(Product::Spot.as_str()));
        companion.append(&anchored(terminal, &tape), true).unwrap();
    }
    drop(tape);
    let account_path = dir.join("account.json");
    let statement = br#"{
        "schema":"myrmeon-account-witness/1","risk_domain":"risk-sim","venue":"sim",
        "account":"acct-sim","product":"SPOT","cutoff_ns":2000,
        "coverage":{"complete":true,"from_ns":0,"through_ns":2000},
        "positions":[],"settlements":[],
        "balances":[{"asset":"BTC","free":"7","locked":"0"},
                    {"asset":"USDT","free":"9799.8","locked":"0"}]
    }"#;
    std::fs::write(&account_path, statement).unwrap();
    let account = RecoveryAccount::External(Some(WitnessFile {
        path: &account_path,
        pin: Some(WitnessPin::RawBytesV1(Digest::of(statement))),
    }));
    let check = |complete| {
        let mut core = opening().core;
        let replay = replay_durable_epochs(&epochs, &mut core).unwrap();
        let mut config = reconciliation_config(1, Some(path.clone()), dir.join("unused"));
        config.timeline = core.timeline().as_str().to_owned();
        let inputs = load_reconciliation_inputs(&config, account, false);
        assert_eq!(inputs.observed_trades.as_ref().unwrap().len(), 2);
        assert_eq!(inputs.terminals.len(), if complete { 2 } else { 1 });
        let header = inputs.simulator_header.as_ref().unwrap();
        let trades = inputs.observed_trades.as_deref().unwrap();
        let before = core.semantic_digest();
        let logical = LogicalTime::new(core.timeline().clone(), 2000);
        let mono = MonoTime::new("preflight", 2000);
        let preflight = |scope: &Json, records: &[VenueTerminalWitness]| {
            core.preflight_paper_tape(scope, trades, records, &logical, &mono)
        };
        preflight(header, &inputs.terminals).unwrap();
        for field in ["account", "venue", "product", "instrument"] {
            assert!(preflight(&header.clone().set(field, Json::str("other")), &[]).is_err());
        }
        let mut bad = inputs.terminals.clone();
        bad[0].report.time.timeline_id = TimelineId::new("other").unwrap();
        assert!(preflight(header, &bad).is_err());
        let mut bad = inputs.terminals.clone();
        bad[0].cumulative_qty = Qty::ZERO;
        assert!(preflight(header, &bad).is_err());
        assert_eq!(core.semantic_digest(), before);
        let outcome = reconcile_restored(
            &config,
            &mut core,
            &AuthorityClockHandle::new("paper-terminal"),
            2,
            inputs,
            RestoredPrefix {
                replay,
                prior_horizon: 1000,
                account_horizon: 1000,
                checkpoint_status: "DISABLED".into(),
                checkpoint_base: 0,
                checkpoint_details: Json::Null,
                native_report: None,
                previously_witnessed_account: false,
            },
        )
        .unwrap();
        let diag = &outcome.diagnostics;
        assert!(outcome.restore_complete, "{diag:?}");
        assert_eq!(
            diag.get("recovery_proof")
                .unwrap()
                .bool_field("account_history"),
            Ok(true)
        );
        assert_eq!(diag.bool_field("paper_terminal_coverage"), Ok(complete));
    };
    check(true);
    companion.truncate_to(cut).unwrap();
    check(false);
    drop(companion);
    std::fs::remove_dir_all(dir).unwrap();
}
