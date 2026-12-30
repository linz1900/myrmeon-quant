// Ordinary Service and outbox, synthetic in-memory Journal transport.
use super::*;

fn writer() -> Sim {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let mut config = service_config("operator", "synthetic", "BTCUSDT");
    config.status_file = sim._scratch.0.join("status.json");
    config.stop_file = sim._scratch.0.join("stop.json");
    config.ready_file = sim._scratch.0.join("ready.json");
    config.account_origin = Digest::of(b"paper-renewal-opening");
    config.recovery = Some(Json::object()
        .set("ordinary_paper_restart", Json::Bool(true))
        .set("paper_client_range", Json::Bool(true)));
    let rt = &mut sim.rt;
    // The generic lane fixture uses input times starting at 1 ns. Run
    // its PAPER clock on that same timeline so the IOC is still valid.
    rt.start_wall = 0;
    let mut core = prepare_core(&config, &rt.timeline);
    core.fence_paper_client_ids().unwrap();
    *rt.core_mut() = core;
    rt.config = config;
    rt.restore.reconciled_in_memory = true;
    let writer = Digest::of(b"paper-renewal-writer");
    rt.writer_instance_id = writer.hex();
    let fence = Json::object()
        .set("schema", Json::str("myrmeon-paper-client-fence/1"))
        .set("writer", Json::str(writer.hex()))
        .set("prior_epoch", Json::int(0))
        .set("prior_prefix", Json::int(0))
        .set("prior_digest", Json::str(Digest::ZERO.hex()))
        .set("range", Json::Null);
    let epoch = rt.config.epoch_record(1)
        .set(paper_namespace::FIELD, client_session::identity(&rt.config).unwrap().pin())
        .set(client_session::FIELD, fence.clone());
    jsonutil::save_durable(&rt.config.status_file.with_extension("epoch"), &epoch).unwrap();
    // Shorten only the first interval to exercise the normal low-water path.
    rt.client_session = client_session::Session::Preparing {
        writer, anchor: Digest::of_json(&fence), start: 1, end: 3,
    };
    client_session::advance(rt, &[]);
    assert_eq!(client_session::denial(rt, 1), Some("PAPER_CLIENT_ID_RANGE_UNCONFIRMED"));
    sim.ack();
    assert_eq!(sim.rt.core().paper_client_ids_remaining(), Some(2));
    sim
}

#[test]
fn b1_paper_renewal_waits_for_busy_outbox_and_retransmits_same_grant() {
    let mut sim = writer();
    let rt = &mut sim.rt;
    let path = rt.config.status_file.with_extension("epoch");
    let saved = jsonutil::load(&path).unwrap();
    let proposal = proposal_for_lane(&rt.config, 0, "100", "1");
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let receipt = rt.core_mut().admit(&proposal, &logical, &mono, Some(Price::parse("100").unwrap())).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    assert_eq!(receipt.order_refs[0].client_order_id.as_str(), "operator.run-1");
    flush_core_events(rt);
    client_session::advance(rt, &[]);
    assert!(!rt.core().client_range_pending());
    sim.ack();
    let JournalWire::Append(original) = sim.wire.try_recv().unwrap() else { panic!("renewal"); };
    let (stream_id, epoch, rows) = protocol::journal_append_from(&original).unwrap();
    let [row] = rows.as_slice() else { panic!("one reservation"); };
    assert_eq!(row.payload.uint_field::<u64>("start"), Ok(3));
    assert_eq!(client_session::denial(&sim.rt, 1), None);
    assert_eq!(client_session::denial(&sim.rt, 2), Some("PAPER_CLIENT_ID_RANGE_EXHAUSTED"));
    handle_journal_session_lost(&mut sim.rt);
    sim.rt.journal_retry_after = None;
    handle_journal_welcome(&mut sim.rt,
        &protocol::message(protocol::WELCOME).set("session", Json::str("replacement")));
    let JournalWire::Append(retry) = sim.wire.try_recv().unwrap() else { panic!("retry"); };
    assert_eq!(retry, original);
    assert_eq!(jsonutil::load(&path).unwrap(), saved);
    assert_eq!(sim.rt.core().reserved_client_upper_bound(), Some(3));
    let ack = protocol::journal_ack_message(&JournalAck {
        session_id: "replacement".into(), stream_id, epoch,
        received_prefix: row.sequence, durable_prefix: row.sequence, verified_digest: row.event_id,
    });
    handle_journal_ack_frame(&mut sim.rt, &ack);
    let sealed = jsonutil::load(&path).unwrap();
    assert_eq!(sealed.get(client_session::FIELD), Some(&EconomicCore::paper_client_marker(row, true).unwrap()));
    assert_eq!(sim.rt.core().reserved_client_upper_bound(), Some(1_000_003));
    assert_eq!(sim.rt.core().next_client_ordinal(), 2);
    assert_eq!(client_session::denial(&sim.rt, 2), None);
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn b1_paper_renewal_pending_at_shutdown_drains_before_close() {
    let mut sim = writer();
    let (tx, rx) = mpsc::channel();
    let (normal, _wake) = mpsc::channel();
    let fast = UrgentIngress { tx, normal, armed: Arc::default() };
    let lane = order_archive::Lane::new(fast, None, None).unwrap();
    sim.rt.shutdown = shutdown::State::new(lane.sender, Arc::default());
    client_session::advance(&mut sim.rt, &[]);
    assert!(sim.rt.core().client_range_pending());
    let stop = shutdown_stop(&mut sim.rt, "stop", "maintenance-upgrade-test");
    assert_eq!(stop.bool_field("durable_ack"), Ok(true));
    let request = protocol::message("SHUTDOWN_DRAIN")
        .set("scope", Json::str(sim.rt.config.scope.as_str()))
        .set("mode", Json::str(sim.rt.config.mode.as_str()))
        .set("control_token", Json::str(&sim.rt.config.control_token))
        .set("command_id", Json::str("drain"))
        .set("stop", sim.rt.shutdown.stop_record.clone().unwrap());
    assert_eq!(shutdown::request(&mut sim.rt, &request).str_field("status"), Ok("DRAINING"));
    let timeout = Duration::from_secs(2);
    assert!(matches!(rx.recv_timeout(timeout), Ok(Event::WritersDrained)));
    sim.rt.shutdown.writers_drained();
    let Ok(Event::ReportsDrained(result)) = rx.recv_timeout(timeout) else { panic!("reports"); };
    sim.rt.shutdown.reports_drained(result);
    shutdown::advance(&mut sim.rt);
    assert!(!sim.rt.core().at_shutdown_boundary());
    sim.ack(); // extension
    assert!(!sim.rt.core().client_range_pending());
    sim.ack(); // STOP
    shutdown::advance(&mut sim.rt);
    let close = sim.ack_events();
    assert_eq!(close.len(), 1);
    assert!(sim.rt.core().at_shutdown_boundary());
    assert_eq!(sim.rt.core().reserved_client_upper_bound(), Some(1_000_003));
    assert_eq!(sim.rt.core().last_session_client_ordinal(), None);
    std::fs::remove_file(sim.rt.config.status_file.with_extension("epoch")).unwrap();
}

#[test]
fn b1_paper_ack_retains_only_its_own_pin_across_local_io_failure() {
    use crate::jsonutil::durable_fault::{during, Step};
    for step in [Step::Sync, Step::Readback, Step::Rename] {
        let mut sim = writer();
        let path = sim.rt.config.status_file.with_extension("epoch");
        let prior = jsonutil::load(&path).unwrap();
        client_session::advance(&mut sim.rt, &[]);
        let events = during(&path, step, || sim.ack_events());
        let [event] = events.as_slice() else { panic!("one acknowledged extension") };
        assert!(client_session::pin_pending(&sim.rt));
        assert_eq!(client_session::status(&sim.rt).str_field("state"), Ok("AWAITING_EPOCH_PIN"));
        assert_eq!(sim.rt.core().reserved_client_upper_bound(), Some(3));
        assert!(client_session::denial(&sim.rt, 3).is_some());
        if step == Step::Rename {
            let foreign = prior.set(client_session::FIELD, Json::Null);
            jsonutil::save_durable(&path, &foreign).unwrap();
            client_session::advance(&mut sim.rt, &[]);
            assert_eq!(client_session::denial(&sim.rt, 1), Some("PAPER_CLIENT_ID_BOUND_UNVERIFIED"));
            assert_eq!(jsonutil::load(&path).unwrap(), foreign);
        } else {
            client_session::advance(&mut sim.rt, &[]);
            assert_eq!(sim.rt.core().reserved_client_upper_bound(), Some(1_000_003));
            assert_eq!(sim.rt.core().client_range_head(), Some(event));
            assert_eq!(sim.rt.core().seq(), event.sequence);
            assert_eq!(jsonutil::load(&path).unwrap().get(client_session::FIELD),
                Some(&EconomicCore::paper_client_marker(event, true).unwrap()));
        }
        assert!(!client_session::pin_pending(&sim.rt));
        assert!(sim.wire.try_recv().is_err());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn b1_paper_exhaustion_allows_only_existing_decision_lookup() {
    let mut sim = writer();
    let rt = &mut sim.rt;
    let path = rt.config.status_file.with_extension("epoch");
    let mut request = proposal_for_lane(&rt.config, 0, "100", "1");
    request.actions.push(request.actions[0].clone());
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let reference = Some(Price::parse("100").unwrap());
    let receipt = rt.core_mut().admit(&request, &logical, &mono, reference).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    assert_eq!(receipt.order_refs.len(), 2);
    let cursor = rt.core().seq();
    assert_eq!(rt.core().paper_client_ids_remaining(), Some(0));
    let next = proposal_for_lane(&rt.config, 1, "100", "1");
    assert_eq!(client_session::proposal_denial(rt, &next, 1), Some("PAPER_CLIENT_ID_RANGE_EXHAUSTED"));
    assert_eq!(client_session::proposal_denial(rt, &request, 2), None);
    let repeated = rt.core_mut().admit(&request, &logical, &mono, reference).unwrap();
    assert_eq!(repeated.disposition, Disposition::Duplicate);
    assert_eq!(repeated.order_refs, receipt.order_refs);
    assert_eq!(rt.core().seq(), cursor);
    assert_eq!(rt.core().next_client_ordinal(), 3);
    assert_eq!(rt.gateway.attempted_count(), 0);
    std::fs::remove_file(path).unwrap();
}
