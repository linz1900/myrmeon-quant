use super::*;
use crate::recovery::{replay_durable_epochs, DurableEpoch, RecoveryAnchor};
use crate::service::rv5_paused_fills::{scan, Observation};
use myrmeon_core::capital::CapitalOrderOwnership;
use myrmeon_core::event::DomainEventType;
use myrmeon_core::ids::LogicalOrderId;

fn assert_final_books(rt: &crate::service::Runtime) {
    let a = StrategyId::new("A").unwrap();
    let b = StrategyId::new("B").unwrap();
    for (id, base, quote, fees) in [
        (&a, "0.27", "52.994", "0.006"),
        (&b, "0.1", "9.999", "0.001"),
    ] {
        let book = rt.core().ledger().strategy(id).unwrap();
        let usd = book.assets.balance(&AssetId::new("USDT").unwrap());
        assert_eq!(usd.free, Cash::parse(quote).unwrap());
        assert_eq!(usd.reserved, Cash::ZERO);
        let btc = book.assets.balance(&AssetId::new("BTC").unwrap());
        assert_eq!(btc.free, Cash::parse(base).unwrap());
        assert_eq!(btc.reserved, Cash::ZERO);
        assert_eq!(book.fees_paid, Cash::parse(fees).unwrap());
        assert_eq!(book.realized_pnl, Cash::ZERO);
    }
}

// Only events released by the simulated Journal transport enter this source.
fn ack(sim: &mut Sim, epochs: &mut Vec<DurableEpoch>) -> RecoveryAnchor {
    let batch = sim.ack_events();
    let last = batch.last().unwrap();
    let head = RecoveryAnchor {
        epoch: last.stream_epoch,
        sequence: last.sequence,
        event_id: last.event_id,
    };
    if epochs.last().is_none_or(|e| e.epoch != head.epoch) {
        epochs.push(DurableEpoch {
            epoch: head.epoch,
            durable_prefix: 0,
            durable_digest: Digest::ZERO,
            events: vec![],
        });
    }
    let epoch = epochs.last_mut().unwrap();
    epoch.events.extend(batch);
    epoch.durable_prefix = sim.rt.journal.durable_prefix();
    epoch.durable_digest = sim.rt.journal.durable_digest();
    assert_eq!(
        (epoch.durable_prefix, epoch.durable_digest),
        (head.sequence, head.event_id)
    );
    head
}

fn resting(sim: &mut Sim, owner: &str, slot: u32) -> (LogicalOrderId, VenueReport) {
    let rt = &mut sim.rt;
    let mut proposal = binance_limit(rt, slot, Side::Buy, "0.1", false);
    proposal.strategy_instance = StrategyId::new(owner).unwrap();
    proposal.decision_key.strategy_id = proposal.strategy_instance.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt
        .core_mut()
        .admit_at_trigger_deadline(
            &proposal,
            &logical,
            &mono,
            Some(Price::parse("100").unwrap()),
            deadline,
        )
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let order = &receipt.order_refs[0];
    let accepted = accept_order(rt, order);
    flush_core_events(rt);
    (order.logical_order_id, accepted)
}

fn post(
    sim: &mut Sim,
    accepted: &VenueReport,
    kind: VenueReportKind,
    qty: &str,
    trade: Option<&str>,
    fee: &str,
) -> VenueReport {
    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let report = VenueReport {
        time: logical.clone(),
        kind,
        qty: Qty::parse(qty).unwrap(),
        native_trade_id: trade.map(str::to_owned),
        fee: Cash::parse(fee).unwrap(),
        ..accepted.clone()
    };
    rt.core_mut()
        .apply_report(&report, &logical, &mono)
        .unwrap();
    flush_core_events(rt);
    report
}

// New Runtime, Core, Gateway, Journal outbox and epoch. No Worker session or
// placement lease is copied into the replay. No venue process is launched.
fn cold(previous: Sim, epochs: &[DurableEpoch]) -> Sim {
    let (mut sim, _, _) = desk_setup(Mode::LiveControlled);
    sim.rt.config.limits = previous.rt.config.limits.clone();
    let mut replay = prepare_core(&sim.rt.config, &sim.rt.timeline);
    let outcome = replay_durable_epochs(epochs, &mut replay).unwrap();
    assert_eq!(outcome.last_sequence, previous.rt.journal.durable_prefix());
    assert_eq!(outcome.last_event_id, previous.rt.journal.durable_digest());
    assert_eq!(
        replay.semantic_digest(),
        previous.rt.core().semantic_digest()
    );
    assert_eq!(
        replay.ledger().to_state_json(),
        previous.rt.core().ledger().to_state_json()
    );
    let next = previous.rt.journal.epoch() + 1;
    replay.set_stream_epoch(next);
    *sim.rt.core_mut() = replay;
    sim.rt.restore.epoch = next;
    sim.rt.logical_horizon = previous.rt.logical_horizon;
    let mut journal = JournalOutbox::new(previous.rt.journal.stream_id(), next);
    journal
        .resume_from_durable(outcome.last_sequence, outcome.last_event_id)
        .unwrap();
    journal
        .session_started(&protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL)))
        .unwrap();
    sim.rt.journal = journal;
    sim
}

fn trades(rows: &[Observation]) -> Vec<&str> {
    rows.iter()
        .filter(|r| r.event.str_field("kind") == Ok("FILL_APPLIED"))
        .map(|r| {
            r.event
                .get("report")
                .unwrap()
                .str_field("native_trade_id")
                .unwrap()
        })
        .collect()
}

mod pg {
    include!("rv5_paused_fills/pg.rs");
}

struct Paused {
    sim: Sim,
    opening: EconomicCore,
    epochs: Vec<DurableEpoch>,
    start: RecoveryAnchor,
    owner: CapitalOrderOwnership,
    first_id: LogicalOrderId,
    second_id: LogicalOrderId,
    first: VenueReport,
    second: VenueReport,
    unrelated: VenueReport,
}

fn paused() -> Paused {
    paused_with_activation(desk_activation("A", "rv5-a"))
}

fn paused_with_activation(activation: Json) -> Paused {
    let (mut sim, _, grant) = desk_setup(Mode::LiveControlled);
    sim.rt.config.limits.max_open_orders = 3;
    let opening = prepare_core(&sim.rt.config, &sim.rt.timeline);
    *sim.rt.core_mut() = opening.clone();
    let mut epochs = Vec::new();
    for row in [
        grant,
        desk_allocation("80"),
        desk_allocation("20")
            .set("command_id", Json::str("fund-b"))
            .set("allocation_id", Json::str("B"))
            .set("strategy_id", Json::str("B")),
        activation.set("command_id", Json::str("activate-a")),
        desk_activation("B", "rv5-b").set("command_id", Json::str("activate-b")),
    ] {
        propose(&mut sim.rt, row);
        ack(&mut sim, &mut epochs);
    }
    let a = StrategyId::new("A").unwrap();
    sim.rt
        .gateway
        .bind_capital_lease(&a, Digest::of(b"rv5-old-lease"), i64::MAX, None);
    assert!(sim.rt.gateway.capital_lease_active(&a));
    let (_, prior) = resting(&mut sim, "A", 0);
    ack(&mut sim, &mut epochs);
    post(
        &mut sim,
        &prior,
        VenueReportKind::Filled,
        "0.1",
        Some("900"),
        "0",
    );
    ack(&mut sim, &mut epochs);
    let (first_id, first) = resting(&mut sim, "A", 1);
    ack(&mut sim, &mut epochs);
    let (second_id, second) = resting(&mut sim, "A", 2);
    ack(&mut sim, &mut epochs);
    let (_, unrelated) = resting(&mut sim, "B", 3);
    let start = ack(&mut sim, &mut epochs);
    let owner = sim
        .rt
        .core()
        .capital()
        .order_owner(&first_id)
        .unwrap()
        .clone();
    assert_eq!(
        sim.rt.core().capital().order_owner(&second_id),
        Some(&owner)
    );
    // Exercise the actual issuance fence only. No pause command or Worker
    // checkpoint is inferred from the lease or Journal watermark.
    sim.rt.gateway.close_capital_lease(&a);
    assert!(!sim.rt.gateway.capital_lease_active(&a));
    Paused {
        sim,
        opening,
        epochs,
        start,
        owner,
        first_id,
        second_id,
        first,
        second,
        unrelated,
    }
}

#[test]
fn rv5_paused_fills_two_replays_select_only_owned_durable_observations() {
    use VenueReportKind::{Canceled, Filled, PartiallyFilled};
    let Paused {
        mut sim,
        opening,
        mut epochs,
        start,
        owner,
        first_id,
        second_id,
        first,
        second,
        unrelated,
    } = paused();
    let a = owner.strategy.clone();
    let decisions = sim.rt.core().decision_identity_state_json();
    let duplicate = post(
        &mut sim,
        &first,
        PartiallyFilled,
        "0.03",
        Some("901"),
        "0.001",
    );
    // The Core saw this observation before D. An incomplete prefix cannot be used.
    assert!(scan(&sim.rt, &epochs, &owner, start, start).is_err());
    let one = ack(&mut sim, &mut epochs);
    let digest = sim.rt.core().semantic_digest();
    let mono = sim.rt.authority.now();
    sim.rt
        .core_mut()
        .apply_report(&duplicate, &duplicate.time, &mono)
        .unwrap();
    assert_eq!(sim.rt.core().semantic_digest(), digest);
    assert_eq!(sim.rt.core().pending_event_count(), 0);
    assert_eq!(
        trades(&scan(&sim.rt, &epochs, &owner, start, one).unwrap()),
        ["901"]
    );
    let mut sim = cold(sim, &epochs);
    assert!(!sim.rt.gateway.capital_lease_active(&a));
    post(&mut sim, &unrelated, Filled, "0.1", Some("990"), "0.001");
    ack(&mut sim, &mut epochs);
    post(
        &mut sim,
        &first,
        PartiallyFilled,
        "0.04",
        Some("902"),
        "0.002",
    );
    ack(&mut sim, &mut epochs);
    post(&mut sim, &first, Canceled, "0.07", None, "0");
    let middle = ack(&mut sim, &mut epochs);
    let mut sim = cold(sim, &epochs);
    let mut merged = scan(&sim.rt, &epochs, &owner, start, middle).unwrap();
    assert_eq!(trades(&merged), ["901", "902"]);
    assert!(merged
        .iter()
        .any(|r| r.event.str_field("kind") == Ok("ORDER_TERMINAL")));
    assert!(!sim.rt.gateway.capital_lease_active(&a));
    post(&mut sim, &second, Filled, "0.1", Some("903"), "0.003");
    let end = ack(&mut sim, &mut epochs);
    let digest = sim.rt.core().semantic_digest();
    let tail = scan(&sim.rt, &epochs, &owner, middle, end).unwrap();
    assert_eq!(trades(&tail), ["903"]);
    merged.extend(tail);
    let all = scan(&sim.rt, &epochs, &owner, start, end).unwrap();
    assert_eq!(merged, all);
    assert_eq!(trades(&all), ["901", "902", "903"]);
    assert_eq!(scan(&sim.rt, &epochs, &owner, start, end).unwrap(), all);
    assert!(scan(&sim.rt, &epochs, &owner, end, end).unwrap().is_empty());
    // Independent order IDs select the live projection on the same raw facts.
    let expected: Vec<_> = epochs
        .iter()
        .flat_map(|e| &e.events)
        .filter(|e| {
            e.sequence > start.sequence
                && (e.order_ref == Some(first_id) || e.order_ref == Some(second_id))
        })
        .filter_map(crate::python_worker::observation)
        .collect();
    assert_eq!(
        all.iter().map(|r| r.event.clone()).collect::<Vec<_>>(),
        expected
    );
    let mut uninterrupted = opening;
    for epoch in &epochs {
        uninterrupted.replay_events(&epoch.events).unwrap();
    }
    assert_eq!(uninterrupted.semantic_digest(), digest);
    assert_eq!(sim.rt.core().semantic_digest(), digest);
    assert_eq!(sim.rt.core().decision_identity_state_json(), decisions);
    assert_final_books(&sim.rt);
    assert!(scan(&sim.rt, &epochs, &owner, start, middle).is_err());
    let mut wrong = owner.clone();
    wrong.generation += 1;
    assert!(scan(&sim.rt, &epochs, &wrong, start, end).is_err());
    wrong = owner.clone();
    wrong.strategy = StrategyId::new("missing").unwrap();
    assert!(scan(&sim.rt, &epochs, &wrong, start, end).is_err());
    let changed = RecoveryAnchor {
        event_id: Digest::ZERO,
        ..start
    };
    assert!(scan(&sim.rt, &epochs, &owner, changed, end).is_err());
    for fault in ["omitted", "reordered", "duplicate", "watermark", "native"] {
        let mut invalid = epochs.clone();
        let segment = &mut invalid[1];
        assert_eq!(segment.events[0].event_type, DomainEventType::FillApplied);
        match fault {
            "omitted" => {
                segment.events.remove(0);
            }
            "reordered" => segment.events.swap(0, 1),
            "duplicate" => segment.events.insert(0, segment.events[0].clone()),
            "watermark" => segment.durable_digest = Digest::ZERO,
            "native" => {
                let event = segment
                    .events
                    .iter_mut()
                    .find(|e| {
                        e.order_ref == Some(first_id)
                            && e.event_type == DomainEventType::FillApplied
                    })
                    .unwrap();
                let report = event
                    .payload
                    .get("report")
                    .unwrap()
                    .clone()
                    .set("venue_order_id", Json::str(&unrelated.venue_order_id));
                event.payload = event.payload.clone().set("report", report);
                event.payload_digest = Digest::of_json(&event.payload);
                event.event_id = event.compute_event_id();
            }
            _ => unreachable!(),
        }
        assert!(
            scan(&sim.rt, &invalid, &owner, start, end).is_err(),
            "{fault}"
        );
    }
    assert_eq!(sim.rt.core().semantic_digest(), digest);
    assert!(capital::placement_lease(&sim.rt, &a, 1).is_none());
    assert!(!sim.rt.gateway.capital_lease_active(&a));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert!(sim.wire.try_recv().is_err());

    // A real expiry and replacement invalidate the old owner's continuation.
    // The new generation cannot start its scan from the prior contract's cut.
    let expiry = sim.rt.core().capital().contract(&a).unwrap().expires_at_ms;
    let mono = sim.rt.authority.now();
    let logical = sim.rt.visible_time(&mono, None);
    assert!(sim
        .rt
        .core_mut()
        .observe_desk_expiry(&a, expiry, &logical, &mono)
        .unwrap());
    flush_core_events(&mut sim.rt);
    let expired = ack(&mut sim, &mut epochs);
    assert!(scan(&sim.rt, &epochs, &owner, start, expired).is_err());
    let activation = desk_activation("A", "rv5-successor");
    let contract = activation
        .get("contract")
        .unwrap()
        .clone()
        .set("generation", Json::int(2));
    propose(&mut sim.rt, activation.set("contract", contract));
    let replacement = ack(&mut sim, &mut epochs);
    assert!(scan(&sim.rt, &epochs, &owner, start, replacement).is_err());
    let mut successor = owner.clone();
    successor.generation = 2;
    successor.contract_id = "rv5-successor".into();
    assert!(scan(&sim.rt, &epochs, &successor, start, replacement).is_err());
    assert!(scan(&sim.rt, &epochs, &successor, replacement, replacement)
        .unwrap()
        .is_empty());
    assert!(!sim.rt.gateway.capital_lease_active(&a));
}
