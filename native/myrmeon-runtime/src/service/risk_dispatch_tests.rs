fn record_local_risk(rt: &mut Runtime) {
    let (tx, rx) = mpsc::channel();
    let (normal, _wake) = mpsc::channel();
    let urgent = UrgentIngress { tx, normal, armed: Arc::new(std::sync::atomic::AtomicBool::new(false)) };
    risk_dispatch::schedule(rt, &urgent);
    let Event::RiskRecorded(result) = rx.recv_timeout(Duration::from_secs(4)).unwrap() else { panic!() };
    assert!(result.is_ok(), "{result:?}");
    risk_dispatch::complete(rt, result);
}

#[test]
fn risk_dispatch_cancel_once_without_pg() {
    let mut sim = Sim::new(false);
    let cancel = command(1, resting_order(&mut sim));
    let rt = &mut sim.rt;
    let before = rt.core().ledger().to_state_json();
    let durable = rt.journal.durable_prefix();
    handle_journal_session_lost(rt);
    operator::dispatch(rt, &cancel).unwrap();
    assert_eq!(rt.gateway.attempted_count(), 0);
    record_local_risk(rt);
    assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(), "sim-gtc");
    assert_eq!(operator::dispatch(rt, &cancel).unwrap().bool_field("replayed"), Ok(true));
    operator::release_confirmed(rt);
    assert_eq!(rt.gateway.attempted_count(), 1);
    assert_eq!(rt.journal.durable_prefix(), durable);
    assert_eq!(rt.core().ledger().to_state_json(), before);
}

#[test]
fn risk_dispatch_guard_once_without_pg() {
    let mut sim = Sim::product_fixture(Product::Spot, false,
        Some((Cash::parse("1").unwrap(), Cash::parse("90").unwrap())), true);
    handle_journal_session_lost(&mut sim.rt);
    protected_sell(&mut sim.rt, 0, "1", "STOP");
    flush_core_events(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    record_local_risk(&mut sim.rt);
    assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(), "simulated-placement");
    exit_guard::release(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 1);
}

#[test]
fn risk_dispatch_recover_once_and_reject_wrong_anchor() {
    let mut sim = Sim::new(false);
    let cancel = command(1, resting_order(&mut sim));
    let rt = &mut sim.rt;
    handle_journal_session_lost(rt);
    operator::dispatch(rt, &cancel).unwrap();
    record_local_risk(rt);
    let path = rt.config.status_file.with_extension("risk-journal.json");
    let saved = jsonutil::load(&path).unwrap();
    let epoch = rt.journal.epoch();
    let stream = rt.journal.stream_id();
    let mut head = protocol::message(protocol::JOURNAL_STREAM_HEAD)
        .set("stream_id", Json::str(stream)).set("last_epoch", Json::int(epoch as i64))
        .set("durable_prefix", Json::int(rt.journal.durable_prefix() as i64))
        .set("durable_digest", Json::str(rt.journal.durable_digest().hex()));
    let welcome = protocol::message(protocol::WELCOME).set("session", Json::str(JOURNAL));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut server, _) = listener.accept().unwrap();
    for socket in [&client, &server] {
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    }
    let replay = |state: &mut Json, socket: &mut TcpStream| {
        risk_dispatch::recover(&rt.config, epoch, stream, state, &welcome, socket)
    };
    let mut wrong = head.clone().set("durable_digest", Json::str(Digest::of_json(&saved).hex()));
    assert!(replay(&mut wrong, &mut client).is_err());
    assert!(path.exists());
    let expected = rt.journal.retained_events();
    let mut refreshed = head.clone();
    let peer = thread::spawn(move || {
        let append = read_frame(&mut server).unwrap();
        let (stream_id, received_epoch, events) = protocol::journal_append_from(&append).unwrap();
        assert_eq!(received_epoch, epoch);
        assert_eq!(events.len(), expected.len());
        for (a,b) in events.iter().zip(expected.iter()) {
            assert_eq!(a.event_id, b.event_id);
        }
        let last = events.last().unwrap();
        let ack = protocol::journal_ack_message(&JournalAck {
            session_id: JOURNAL.into(), stream_id, epoch,
            received_prefix: last.sequence, durable_prefix: last.sequence, verified_digest: last.event_id,
        });
        write_frame(&mut server, &ack).unwrap();
        assert_eq!(read_frame(&mut server).unwrap().str_field("type").unwrap(), protocol::JOURNAL_STREAM_HEAD);
        refreshed = refreshed.set("durable_prefix", Json::int(last.sequence as i64))
            .set("durable_digest", Json::str(last.event_id.hex()));
        write_frame(&mut server, &refreshed).unwrap();
        for matched in [false, true] {
            let verify = read_frame(&mut server).unwrap();
            assert_eq!(verify.str_field("type").unwrap(), protocol::JOURNAL_VERIFY);
            assert_eq!(verify.get("events"), append.get("events"));
            write_frame(&mut server, &protocol::message(protocol::JOURNAL_VERIFY)
                .set("verified", Json::Bool(matched))).unwrap();
        }
    });
    replay(&mut head, &mut client).unwrap();
    assert!(!path.exists());
    jsonutil::save_durable(&path, &saved).unwrap();
    let mut ahead = head.clone().set("durable_prefix", Json::int(head.int_field("durable_prefix").unwrap() + 1));
    assert!(replay(&mut ahead, &mut client).is_err());
    assert!(path.exists());
    replay(&mut head, &mut client).unwrap();
    peer.join().unwrap();
    assert!(!path.exists());
    assert_eq!(rt.gateway.attempted_count(), 1);
}

#[test]
fn risk_dispatch_no_local_release_without_writer_lease() {
    let mut sim = Sim::new(false);
    sim.rt.local_risk = risk_dispatch::LocalRisk::new(false);
    let cancel = command(1, resting_order(&mut sim));
    handle_journal_session_lost(&mut sim.rt);
    assert!(operator::dispatch(&mut sim.rt, &cancel).is_err());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert!(!sim.rt.config.status_file.with_extension("risk-journal.json").exists());
}

#[test]
fn risk_dispatch_stop_before_local_cancel_release() {
    let mut sim = Sim::new(false);
    let cancel = command(1, resting_order(&mut sim));
    handle_journal_session_lost(&mut sim.rt);
    operator::dispatch(&mut sim.rt, &cancel).unwrap();
    operator::dispatch(&mut sim.rt, &command(2, request("EMERGENCY_STOP"))).unwrap();
    record_local_risk(&mut sim.rt);
    let order = sim.rt.core().active_orders().next().unwrap();
    assert!(order.is_open());
    assert_eq!(order.cancel_transport, Some(TransportKind::CancelProvenNotSent));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn risk_dispatch_claim_exit_once_without_pg() {
    let mut sim = Sim::fixture(true, Some((Cash::parse("10").unwrap(), Cash::parse("4").unwrap())), true);
    handle_journal_session_lost(&mut sim.rt);
    let close = command(1, revised("CLOSE_AND_STOP", &sim.status()));
    operator::dispatch(&mut sim.rt, &close).unwrap();
    record_local_risk(&mut sim.rt);
    await_match(&mut sim.rt);
    let sell = resting_claim(&sim.rt, 0, Side::Sell);
    let first = admit_exit(&mut sim.rt, &sell);
    let [order] = first.submission_refs() else { panic!() };
    assert!(operator::defer_exit(&mut sim.rt, order, &None, first.receipt.accepted_cursor));
    flush_core_events(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    record_local_risk(&mut sim.rt);
    assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(3)).unwrap(), "simulated-placement");
    operator::release_confirmed(&mut sim.rt);
    assert_eq!(sim.rt.gateway.attempted_count(), 1);
}
