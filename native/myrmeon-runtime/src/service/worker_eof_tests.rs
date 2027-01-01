// Synthetic Worker and journal, production placement reviews and writer gate.
use super::*;
use crate::gateway::{GatewayEvent, NotSentReason};
use std::sync::atomic::{AtomicBool, Ordering};

const WAIT: Duration = Duration::from_secs(5);

struct Peer {
    send_a: AtomicBool,
    lose_a: bool,
    parked: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
    sent: mpsc::Sender<String>,
}

impl VenueTransport for Peer {
    fn endpoint(&self) -> String { "memory".into() }

    fn send_order(&self, msg: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        let first_a = self.send_a.swap(false, Ordering::AcqRel);
        if !first_a {
            self.parked.send(()).unwrap();
            self.resume.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        first(&mut || {
            self.sent.send(msg.str_field("logical_order_id").unwrap().into()).unwrap();
            Ok(1)
        })?;
        if first_a && self.lose_a { return Err(std::io::ErrorKind::ConnectionReset.into()); }
        Ok(())
    }
}

fn place(rt: &mut Runtime, owner: &StrategyId, slot: u32) -> myrmeon_core::event::DecisionReceipt {
    let mut p = resting_claim(rt, slot, Side::Buy);
    p.strategy_instance = owner.clone();
    p.decision_key.strategy_id = owner.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let receipt = rt.core_mut().admit_at_trigger_deadline(&p, &logical, &mono,
        Some(Price::parse("0.5").unwrap()), mono.ticks_ns + 5_000_000_000).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    protection::refresh_resource(rt);
    receipt
}

// Enter or resolve A's hold through the registered financial FIFO while
// B waits for its first byte and the independent preview is still pending.
fn report_a(rt: &mut Runtime, a: &ApprovedOrderRef, enter: bool) {
    let report = VenueReport {
        claim_position: None, venue: a.venue.clone(),
        kind: if enter { VenueReportKind::Unknown } else { VenueReportKind::Canceled },
        account: AccountId::new(&rt.config.account).unwrap(), instrument: a.instrument.clone(),
        venue_order_id: if enter { String::new() } else { format!("0x{:064x}", 855) },
        client_order_id: a.client_order_id.as_str().into(),
        native_trade_id: None, qty: Qty::ZERO, price: a.price, gross_quote: None,
        fee: Cash::ZERO, fee_asset: AssetId::new(&rt.config.quote).unwrap(),
        time: rt.visible_time(&rt.authority.now(), None), provenance: "sim".into(),
    };
    let (tx, rx) = mpsc::channel();
    let (normal, _wake) = mpsc::channel();
    let urgent = UrgentIngress { tx, normal, armed: Arc::new(AtomicBool::new(false)) };
    let mut lane = order_archive::Lane::new(urgent, None, None).unwrap();
    assert!(rt.shutdown.delivery.reports(vec![report], |r|
        lane.sender.send(Event::VenueReport(r, rt.authority.now()))));
    let Event::VenueReport(report, mono) = rx.recv_timeout(WAIT).unwrap() else { panic!() };
    handle_venue_report(rt, &mut lane, report, mono);
    assert!(!rt.shutdown.rejected_input() && !rt.shutdown.reports_pending());
    assert_eq!(rt.core().capital_domain_uncertain(), enter);
}

fn scenario(case: &str) {
    let held = matches!(case, "preview" | "revoke" | "held_eof");
    let enter = case == "preview_first_unknown";
    let single = case.starts_with("single");
    let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
    let rt = &mut sim.rt;
    rt.config.limits.price_band_bps = None;
    rt.config.execution_risk = Some(Json::object().set("manual_operator", Json::str("private-operator"))
        .set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.gateway.shutdown();
    let (ready, parked) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let (written, writes) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
        .with_risk_domain(rt.risk_domain.clone())
        .with_authorized_strategies(["desk-tickets".to_owned(), "A".to_owned(), "B".to_owned()]);
    let gate = gateway::PreparedGate::new(&config, &rt.authority);
    let input = gate.reports();
    rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
    rt.gateway = GatewayWriter::spawn_on(gate, config, Arc::new(Peer {
        send_a: AtomicBool::new(held || enter), lose_a: held, parked: ready, resume: Mutex::new(release), sent: written,
    }), rt.authority.clone(), Box::new(move |event| { let _ = tx.send(event); }));
    observe_with_cut(rt, "10000", Cash::ZERO);
    await_match(rt);
    propose(rt, grant);
    sim.ack();
    for name in ["A", "B"] {
        let allocation = desk_allocation("40").set("command_id", Json::str(format!("allocate-{name}")))
            .set("allocation_id", Json::str(name)).set("strategy_id", Json::str(name));
        propose(&mut sim.rt, allocation);
        sim.ack();
        let request = desk_activation(name, &format!("contract-{name}"))
            .set("command_id", Json::str(format!("activate-{name}")));
        let spec = Json::object().set("instrument", Json::str(CLAIM));
        let mut c = request.get("contract").unwrap().clone()
            .set("config_digest", Json::str(Digest::of_json(&spec).hex())).set("definition", spec);
        if name == "B" && single {
            c = c.set("kind", Json::str("SINGLE_EXECUTION")).set("execution_id", Json::str("ticket-B"));
        }
        propose(&mut sim.rt, request.set("contract", c));
        sim.ack();
    }
    let a = StrategyId::new("A").unwrap();
    let b = StrategyId::new("B").unwrap();
    let (lease_a, closed_a) = capital::simulate_worker_input(&mut sim.rt, a.clone(), 10);
    let (lease_b, closed_b) = capital::simulate_worker_input(&mut sim.rt, b.clone(), 20);
    sim.rt.worker_by_strategy.insert(a.clone(), 10);
    sim.rt.worker_by_strategy.insert(b.clone(), 20);
    let next = || {
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else { panic!("expected fact") };
        fact
    };
    let old = (held || enter).then(|| {
        let order = place(&mut sim.rt, &a, 21).order_refs[0].clone();
        flush_core_events(&mut sim.rt);
        sim.ack();
        let now = sim.rt.authority.now().ticks_ns;
        submit_placement_with_capital(&mut sim.rt, &order, None, now, Some(lease_a));
        assert_eq!(writes.recv_timeout(WAIT).unwrap(), order.logical_order_id.hex());
        let end = if enter { TransportKind::HandedOff } else { TransportKind::PossiblySent };
        for kind in [TransportKind::WriterStarted, end] {
            let fact = next();
            assert_eq!(fact.kind, kind);
            let rt = &mut sim.rt;
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
            flush_core_events(rt);
            capital::refresh_risk_fence(rt);
            if kind == TransportKind::PossiblySent {
                rt.gateway.record_capital_attempt_observed(fact.attempt_id);
            }
            while sim.rt.journal_awaiting_ack.is_some() { sim.ack(); }
        }
        assert_eq!(sim.rt.core().capital_domain_uncertain(), held);
        order
    });
    let rt = &mut sim.rt;
    assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
    let receipt = place(rt, &b, 22);
    let order = receipt.order_refs[0].clone();
    if single {
        capital::single_decided(rt, &b, lease_b, &receipt, Some((order.clone(), None)));
        assert_eq!(capital::single(rt, &b), Some(true));
        input.worker_eof(&closed_b);
    } else if held {
        order_isolation::queue(rt, 20, &order, None, lease_b);
    }
    flush_core_events(rt);
    let preview = case.starts_with("preview").then(|| {
        let pending = capital::simulate_rejected_preview(rt, &desk_activation("C", "preview-C"));
        assert!(capital::drain_pending(rt));
        assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
        pending
    });
    sim.ack();
    let rt = &mut sim.rt;
    if !single && !held {
        let now = rt.authority.now().ticks_ns;
        submit_placement_with_capital(rt, &order, None, now, Some(lease_b));
    }
    parked.recv_timeout(WAIT).unwrap();
    assert!(writes.try_recv().is_err());
    match case {
        "eof" | "held_eof" => {
            // No SessionClosed, child polling or Service-side lease retirement.
            input.worker_eof(&closed_b);
            assert_eq!(capital::placement_lease(rt, &b, 20), None);
            assert_eq!(capital::placement_lease(rt, &a, 10), Some(lease_a));
        }
        "reconnect" => {
            input.worker_eof(&closed_b);
            rt.gateway.close_capital_lease(&b);
            rt.worker_by_strategy.insert(b.clone(), 21);
            let replacement = capital::simulate_attached_worker(rt, b.clone(), 21);
            assert_ne!(replacement, lease_b);
            assert_eq!(capital::placement_lease(rt, &b, 20), None);
            assert_eq!(capital::placement_lease(rt, &b, 21), Some(replacement));
        }
        "sibling" => {
            input.worker_eof(&closed_a);
            assert_eq!(capital::placement_lease(rt, &b, 20), Some(lease_b));
        }
        "single_stop" => rt.gateway.stop(),
        "single" => {}
        "revoke" => {
            assert!(capital::simulate_redelivery(rt, &cmd("REVOKE")).unwrap().is_none());
            assert!(!rt.gateway.capital_lease_active(&b));
        }
        "preview" | "preview_first_unknown" => {
            assert!(capital::drain_pending(rt));
            report_a(rt, old.as_ref().unwrap(), enter);
            capital::verified(rt, preview.unwrap());
            assert!(!capital::drain_pending(rt));
            assert!(rt.core().capital().contract(&StrategyId::new("C").unwrap()).is_none());
        }
        _ => unreachable!(),
    }
    resume.send(()).unwrap();
    let fact = next();
    assert_eq!(fact.logical_order_id, order.logical_order_id);
    if matches!(case, "single" | "sibling" | "preview" | "preview_first_unknown") {
        assert_eq!(fact.kind, TransportKind::WriterStarted, "{case}");
        assert_eq!(writes.recv_timeout(WAIT).unwrap(), order.logical_order_id.hex());
        assert_eq!(next().kind, TransportKind::HandedOff);
    } else {
        assert_eq!(fact.kind, TransportKind::ProvenNotSent, "{case}");
        if case.ends_with("eof") {
            assert_eq!(fact.wire_digest, NotSentReason::StrategyAuthorizationExpired.wire_digest());
        }
    }
    if let Some(old) = old {
        let row = rt.core().order(&old.logical_order_id).unwrap();
        if case == "preview" {
            assert_eq!(row.reserved_cash, Cash::ZERO);
        } else {
            assert_eq!(row.state.as_str(), "UNKNOWN");
            assert_eq!((row.reserved_cash, row.reserved_fee), (old.reserved_cash, old.reserved_fee));
        }
    }
    assert!(writes.try_recv().is_err());
}

#[test]
fn r6_worker_eof_is_scoped_before_session_closed() {
    for case in ["eof", "held_eof", "sibling", "reconnect"] { scenario(case); }
}

#[test]
fn r6_consumed_single_handoff_keeps_stop() {
    for case in ["single", "single_stop"] { scenario(case); }
}

#[test]
fn r6_preview_review_preserves_b_but_revocation_retires_it() {
    for case in ["preview_first_unknown", "preview", "revoke"] { scenario(case); }
}

#[test]
fn r6_static_native_worker_eof_is_bound_to_the_admitted_proposal() {
    use myrmeon_core::strategy::{Operand, RuleAction};
    for case in ["before_admission", "before_write", "connected"] {
        let mut sim = Sim::new(false);
        let rt = &mut sim.rt;
        let owner = strategy_of(&rt.config);
        let grant = trusted_execution_authorization(rt, &owner).unwrap();
        assert!(!capital::managed(rt, &owner) && rt.config.single_contract.is_none());
        rt.gateway.shutdown();
        let (ready, parked) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        let (written, writes) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone())
            .with_authorized_strategies([owner.as_str().to_owned()]);
        let gate = gateway::PreparedGate::new(&config, &rt.authority);
        let input = gate.reports();
        rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
        rt.gateway = GatewayWriter::spawn_on(gate, config, Arc::new(Peer {
            send_a: AtomicBool::new(false), lose_a: false, parked: ready,
            resume: Mutex::new(release), sent: written,
        }), rt.authority.clone(), Box::new(move |event| { let _ = tx.send(event); }));
        rt.gateway.bind_strategy_lease(&owner, grant.manifest_digest, rt.authority.contract_now_ns() + 60_000_000_000);
        let p = resting_claim(rt, 42, Side::Buy);
        let [Action::PlaceNative { instrument, native_order, price, qty, .. }] = p.actions.as_slice()
            else { panic!("native order") };
        let (writer, _peer, _reader) = crate::service::tests::writer_test_pair();
        let sid = 17;
        let closed = Arc::new(AtomicBool::new(false));
        rt.sessions.insert(sid, Session {
            reader_closed: closed.clone(), id: sid, role: PeerRole::Worker, writer,
            #[cfg(feature = "interval")]
            managed_reader: false,
            strategy: Some(owner.clone()), strategy_version: Some(p.decision_key.strategy_version.clone()),
            execution_instrument: Some(instrument.clone()), manifest_digest: Some(grant.manifest_digest),
            installed_auth_generation: Some(p.auth_generation), ready_generation: Some(p.auth_generation),
            declared_window_ns: None, program_digest: None, capital_capability: None,
            durable_accepted_cursor: None, managed_adoption: false, clean_restore_only: false,
            buy_budget_authorized: false, economic_inputs: false, callback_events: false,
            economic_mark: Default::default(), ioc_authorized: false, subscriptions: Vec::new(),
            subscription_aliases: Default::default(), subscription_channels: Default::default(),
            native_rules: vec![RuleAction::PlaceNative {
                dynamic: None, side: Side::Buy, price: Some(Operand::Const(i128::from(price.raw()))),
                quantity: Some(Operand::Const(Cash::from(*qty).0)), total_pusd: None,
                reduce_only: false, native_order: native_order.clone(),
            }],
        });
        rt.worker_by_strategy.insert(owner.clone(), sid);
        rt.execution_prices.insert(p.cut_ref.digest(), ExecutionPrice {
            instrument: instrument.clone(), price: *price, paper_best_ask: None,
            cut: p.cut_ref.clone(), market: None, book: None,
        });
        let validity = issue_deadline(rt, &rt.sessions[&sid], None, Some(&p.cut_ref), &[], None);
        let message = protocol::proposal_message(&p).set("order_validity", validity);
        if case == "before_admission" { input.worker_eof(&closed); }
        assert!(handle_session_message(rt, sid, &message));
        let decision = rt.core().decision(&p.decision_key.as_string());
        if case == "before_admission" {
            assert!(decision.is_none() && writes.try_recv().is_err());
            continue;
        }
        let receipt = &decision.unwrap_or_else(|| panic!("admission: {:?}", rt.admission_rejects)).receipt;
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let order = receipt.order_refs[0].logical_order_id;
        parked.recv_timeout(WAIT).unwrap();
        assert!(writes.try_recv().is_err());
        if case == "before_write" { input.worker_eof(&closed); }
        assert!(rt.gateway.strategy_lease_active(&owner));
        assert_eq!(rt.worker_by_strategy.get(&owner), Some(&sid));
        resume.send(()).unwrap();
        let GatewayEvent::Fact(fact) = events.recv_timeout(WAIT).unwrap() else { panic!("expected fact") };
        assert_eq!(fact.logical_order_id, order);
        if case == "connected" {
            assert_eq!(fact.kind, TransportKind::WriterStarted);
            assert_eq!(writes.recv_timeout(WAIT).unwrap(), order.hex());
            let GatewayEvent::Fact(end) = events.recv_timeout(WAIT).unwrap() else { panic!("expected fact") };
            assert_eq!(end.kind, TransportKind::HandedOff);
        } else {
            assert_eq!(fact.kind, TransportKind::ProvenNotSent);
            assert_eq!(fact.wire_digest, NotSentReason::StrategyAuthorizationExpired.wire_digest());
        }
        assert!(writes.try_recv().is_err());
    }
}
