//! A positive prefix is irreversible. Keep the second order on its original
//! writer claim while the Service accounts for the first one's lost reply.
use super::*;
use gateway::GatewayEvent;
use std::sync::atomic::AtomicBool;

const WAIT: Duration = Duration::from_secs(5);

struct Peer {
    first: AtomicBool,
    cancel: bool,
    bytes: mpsc::Sender<String>,
    blocked: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Peer {
    fn lose_reply(&self) -> std::io::Result<()> {
        self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        Err(std::io::ErrorKind::ConnectionReset.into())
    }
}

impl VenueTransport for Peer {
    fn endpoint(&self) -> String { "memory".into() }

    fn send_cancel(&self, intent: &CancelIntent, write: &mut FirstWrite<'_>) -> std::io::Result<()> {
        write(&mut || {
            self.bytes.send(intent.attempt().hex()).unwrap();
            Ok(1)
        })?;
        self.lose_reply()
    }

    fn send_order(&self, message: &Json, write: &mut FirstWrite<'_>) -> std::io::Result<()> {
        let first = self.first.swap(false, Ordering::AcqRel);
        let mut byte = || {
            self.bytes.send(message.str_field("logical_order_id").unwrap().to_owned()).unwrap();
            Ok(1)
        };
        if first {
            write(&mut byte)?;
            if !self.cancel { return self.lose_reply(); }
        } else {
            // Even after the installation ACK the writer cannot cross an
            // outstanding attempt. Retry the same buffer on this claim.
            assert_eq!(write(&mut byte).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            self.blocked.send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
            write(&mut byte)?;
        }
        Ok(())
    }
}

fn reserve(sim: &mut Sim, id: &str) -> ApprovedOrderRef {
    let rt = &mut sim.rt;
    let deadline = rt.visible_time(&rt.authority.now(), None).ticks_ns + 1_000_000_000;
    let terms = Json::parse(r#"{
        "schema":"myrmeon-order-request/2","account_scope":"synthetic","book":"personal",
        "origin":"PERSONAL","authorization_generation":1,"policy_version":1,"wait_policy":"NO_WAIT",
        "order":{"venue":"polymarket","product":"PREDICTION_CLAIM","instrument":"synthetic-outcome",
        "side":"BUY","order_type":"GTC","quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}
    }"#).unwrap().set("request_id", Json::str(id)).set("deadline_ns", Json::str(deadline.to_string()));
    let msg = command(1, Json::object().set("operation", Json::str("SUBMIT"))
        .set("request_id", Json::str(id)).set("terms", terms.clone())
        .set("review_sha256", Json::str(Digest::of_json(&terms).hex())));
    personal::dispatch(rt, &msg).unwrap();
    sim.ack();
    personal::advance(&mut sim.rt);
    assert!(personal_gateway::drain_pending(&sim.rt));
    sim.rt.core().personal_order_ref(id).unwrap().clone()
}

fn install(sim: &mut Sim, fact: &TransportFact) {
    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    order_isolation::writer_fact(rt, fact, &logical, &mono).unwrap();
    rt.shutdown.applied_writer(true, fact.writer_sequence);
    order_isolation::finish_writer(rt, fact, true, false);
    assert!(!rt.shutdown.rejected_input());
    while sim.rt.journal_awaiting_ack.is_some() { sim.ack(); }
}

fn scenario(cancel: bool, interrupt: &str) {
    use TransportKind::*;
    let mut sim = Sim::fixture(false, None, true);
    let rt = &mut sim.rt;
    rt.config.allocations[0].0 = "desk-tickets".into();
    rt.config.limits.price_band_bps = None;
    rt.config.execution_authorizations.clear();
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    let (domains, mut lanes, _) = install_lanes(std::slice::from_ref(&rt.config)).unwrap();
    rt.domains = domains;
    rt.risk_domain = lanes.pop().unwrap();
    rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0, true, None, None, None));
    rt.gateway.shutdown();
    let (bytes, written) = mpsc::channel();
    let (blocked, waiting) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    let config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
        .with_risk_domain(rt.risk_domain.clone()).with_authorized_strategies(["desk-tickets".to_owned()]);
    let gate = gateway::PreparedGate::new(&config, &rt.authority);
    rt.shutdown.delivery = Arc::new(shutdown::Delivery::bound(&gate));
    rt.gateway = GatewayWriter::spawn_on(gate, config, Arc::new(Peer {
        first: AtomicBool::new(true), cancel, bytes, blocked, release: Mutex::new(resume),
    }), rt.authority.clone(), Box::new(move |e| { let _ = tx.send(e); }));
    observe_with_cut(rt, "10000", Cash::ZERO);
    await_match(rt);
    let next = |order: &ApprovedOrderRef, kind| {
        let GatewayEvent::Fact(f) = events.recv_timeout(WAIT).unwrap() else { panic!() };
        assert_eq!((f.logical_order_id, f.kind), (order.logical_order_id, kind));
        f
    };
    let a = reserve(&mut sim, "first");
    sim.ack();
    assert_eq!(written.recv_timeout(WAIT).unwrap(), a.logical_order_id.hex());
    let start = next(&a, WriterStarted);
    install(&mut sim, &start);
    let mut repeat = None;
    if cancel {
        install(&mut sim, &next(&a, HandedOff));
        let rt = &mut sim.rt;
        let ack = VenueReport {
            claim_position: None, kind: VenueReportKind::Accepted, venue: a.venue.clone(),
            account: AccountId::new(&rt.config.account).unwrap(), instrument: a.instrument.clone(),
            venue_order_id: EXIT_CLAIM_HASH.into(), client_order_id: a.client_order_id.as_str().into(),
            native_trade_id: None, qty: Qty::ZERO, price: a.price, gross_quote: None,
            fee: Cash::ZERO, fee_asset: AssetId::new(&rt.config.quote).unwrap(),
            time: rt.visible_time(&rt.authority.now(), None), provenance: "sim".into(),
        };
        apply_sale_report(rt, ack);
        flush_core_events(rt);
        sim.ack();
        let status = personal_gateway::status(&sim.rt, "first").unwrap();
        let row = &status.get("orders").unwrap().as_array().unwrap()[0];
        let msg = command(2, Json::object().set("operation", Json::str("CANCEL"))
            .set("request_id", Json::str("first")).set("order", row.get("id").unwrap().clone())
            .set("order_revision", row.get("revision").unwrap().clone()));
        personal_gateway::cancel(&mut sim.rt, &msg).unwrap();
        repeat = Some(msg);
        sim.ack();
        let delete = next(&a, CancelWriterStarted);
        assert_eq!(written.recv_timeout(WAIT).unwrap(), delete.attempt_id.hex());
        install(&mut sim, &delete);
    }
    let hold = sim.rt.core().prediction_order_hold(&a.logical_order_id).unwrap();
    assert!(hold.amount.is_positive() && hold.fee_buffer.is_positive());
    let b = reserve(&mut sim, "second");
    assert_eq!(a.instrument, b.instrument);
    release.send(()).unwrap();
    let lost = next(&a, if cancel { CancelPossiblySent } else { PossiblySent });
    assert!(sim.rt.gateway.awaiting_attempt(lost.attempt_id));
    sim.ack();
    waiting.recv_timeout(WAIT).unwrap();
    assert!(written.try_recv().is_err());
    match interrupt {
        "stop" => { sim.rt.gateway.stop(); sim.rt.gateway.resume(); }
        "integrity" => sim.rt.journal_invalid_batch = true,
        "" => (),
        _ => unreachable!(),
    }
    install(&mut sim, &lost);
    assert!(!sim.rt.gateway.awaiting_attempt(lost.attempt_id));
    assert_eq!(sim.rt.core().prediction_order_hold(&a.logical_order_id), Some(hold));
    let dependency = |side| sim.rt.core().placement_dependency(&b.strategy_instance,
        &b.instrument, side, b.price, b.native_order.as_ref(), &BTreeSet::new());
    assert_eq!(dependency(Side::Buy), None);
    assert_eq!(dependency(Side::Sell), Some("POTENTIAL_SELF_MATCH"));
    let row = sim.rt.core().order(&a.logical_order_id).unwrap();
    assert_eq!(row.attempt_id, Some(start.attempt_id));
    if let Some(msg) = repeat {
        assert_eq!(row.cancel_attempt, Some(lost.attempt_id));
        assert_eq!(row.cancel_transport, Some(CancelPossiblySent));
        assert_eq!(personal_gateway::cancel(&mut sim.rt, &msg).unwrap().bool_field("replayed"), Ok(true));
    } else {
        assert_eq!(row.state.as_str(), "UNKNOWN");
    }
    release.send(()).unwrap();
    if interrupt.is_empty() {
        next(&b, WriterStarted);
        next(&b, HandedOff);
        assert_eq!(written.recv_timeout(WAIT).unwrap(), b.logical_order_id.hex());
    } else {
        next(&b, ProvenNotSent);
    }
    sim.rt.gateway.shutdown();
    assert!(written.try_recv().is_err() && events.try_recv().is_err());
}

#[test]
fn r6_cancel_lost_reply_keeps_reserve_and_rechecks_same_instrument() {
    scenario(true, "");
    scenario(true, "stop");
    scenario(true, "integrity");
}

#[test]
fn r6_cancel_shared_barrier_also_rechecks_ambiguous_placement() {
    scenario(false, "");
    scenario(false, "stop");
}
