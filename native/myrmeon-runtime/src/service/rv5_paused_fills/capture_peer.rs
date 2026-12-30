fn capture_frame(wire: &mut TcpStream, expected: &str) -> Json {
    loop {
        let frame = read_frame(wire).unwrap();
        let kind = frame.str_field("type").unwrap();
        // Callback publication can commit an intermediate image asynchronously.
        if kind == "WORKER_CHECKPOINT_COMMITTED" && !frame.bool_field("clean_close").unwrap() {
            continue;
        }
        assert_eq!(kind, expected, "{frame:?}");
        return frame;
    }
}

fn capture_catch_up(
    wire: &mut TcpStream,
    restore: &Restore<'_>,
    raw: &Json,
    ready: &Json,
    installed: &Json,
    cut: &Json,
) {
    use crate::service::{AckDecision, CatchUpCheckpoint, CheckpointVerificationResult,
        DurableWorkerIdentity, DurableWorkerSupervisor, WorkerInputHistory, verify_worker_checkpoint_file};
    use std::sync::{Arc, Mutex};

    let request = protocol::message("MANAGED_WORKER_CATCH_UP")
        .set("require_verified_checkpoint", Json::Bool(true))
        .set("input_head", Json::int(1))
        .set("accepted_cursor", Json::int(17));
    write_frame(wire, &request).unwrap();
    // The first new book arrives before confirmation and must stay in the FIFO.
    write_frame(wire, cut).unwrap();
    let caught = capture_frame(wire, "MANAGED_WORKER_CAUGHT_UP");
    for key in [
        "manifest_digest",
        "generation",
        "input_cursor",
        "accepted_cursor",
    ] {
        assert_eq!(caught.get(key), ready.get(key), "{key}");
    }
    let prior = restore.decision.str_field("prior_engine_digest").unwrap();
    assert_eq!(caught.str_field("state_digest"), Ok(prior));

    // Replay suppresses publication until CAUGHT_UP. Wait for that exact image
    // on disk and acknowledge it before allowing a new book to overwrite it.
    let commit = read_frame(wire).unwrap();
    assert_eq!(commit.str_field("type"), Ok("WORKER_CHECKPOINT_COMMITTED"));
    assert_eq!(commit.bool_field("clean_close"), Ok(false));
    assert_eq!(commit.get("owner_session"), installed.get("session"));
    assert_eq!(commit.get("scope"), restore.resume.get("scope"));
    assert_eq!(commit.int_field("service_epoch"), Ok(restore.epoch));
    for key in [
        "strategy",
        "manifest_digest",
        "program_digest",
        "auth_generation",
        "accepted_cursor",
    ] {
        assert_eq!(commit.get(key), installed.get(key), "{key}");
    }
    assert_eq!(commit.get("input_cursor"), caught.get("input_cursor"));
    let state = Path::new(raw.str_field("state_path").unwrap());
    let identity = DurableWorkerIdentity {
        scope: restore.resume.str_field("scope").unwrap().into(),
        strategy: installed.str_field("strategy").unwrap().into(),
        manifest: installed.str_field("manifest_digest").unwrap().into(),
        program: Some(installed.str_field("program_digest").unwrap().into()),
        service_epoch: restore.epoch as u64,
        owner_session: installed.uint_field("session").unwrap(),
        auth_generation: installed.uint_field("auth_generation").unwrap(),
    };
    let mut history = WorkerInputHistory::default();
    assert!(history.configure(true, (1024, 8 << 20)));
    history.session = identity.owner_session;
    history.cursor = cut.uint_field("worker_input_cursor").unwrap();
    let mut supervisor = DurableWorkerSupervisor::new(identity, state.parent().unwrap().to_owned(),
        Arc::new(Mutex::new(history)), 1024, 8 << 20).unwrap();
    supervisor.catch_up_anchor = restore.resume.get("last_decision_key").and_then(Json::as_str).map(str::to_owned);
    supervisor.catch_up = Some(CatchUpCheckpoint::Reported {
        input: 1, accepted: 17, digest: Digest::parse_hex(prior).unwrap(),
    });
    let AckDecision::Verify(job) = supervisor.submit_checkpoint_ack(&commit, 17, false)
        else { panic!("unverified catch-up commit: {commit:?}") };
    let verified = verify_worker_checkpoint_file(&job.path, &job.expected).unwrap();
    assert_eq!(verified.str_field("state_digest"), Ok(prior));
    let result = CheckpointVerificationResult {
        key: job.key, owner_session: job.owner_session, catch_up_expected: Some(job.expected),
        generation: commit.uint_field("checkpoint_generation").unwrap(), outcome: Ok(verified),
    };
    let reply = supervisor.on_verification_result(&result, Instant::now()).unwrap();
    assert_eq!(reply.str_field("type"), Ok("WORKER_CHECKPOINT_VERIFIED"));
    let timeout = wire.read_timeout().unwrap();
    wire.set_read_timeout(Some(Duration::from_millis(60))).unwrap();
    let err = wire.peek(&mut [0u8; 1]).expect_err("Worker sent traffic before verification");
    assert!(matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut));
    wire.set_read_timeout(timeout).unwrap();
    write_frame(wire, &reply).unwrap();
}

// Synthetic Paper peer for one managed Worker. The caller verifies the
// final file before sending WORKER_CHECKPOINT_VERIFIED on this same socket.
#[allow(clippy::too_many_arguments)]
fn capture_peer(
    wire: &mut TcpStream,
    boot: &str,
    raw: &Json,
    anchor: &Json,
    cut: &Json,
    scope: &str,
    session: u64,
    pid: u32,
    restore: Option<&Restore<'_>>,
) -> Json {
    use myrmeon_core::event::{Action, DecisionReceipt, Disposition};
    use myrmeon_core::strategy::{ExecutionAuthorization, Program, StrategyManifest};
    use myrmeon_platform::ipc::handshake_server;

    let strategy = raw.str_field("strategy_id").unwrap();
    let manifest = StrategyManifest::from_json(raw.get("manifest").unwrap()).unwrap();
    let program = Program::from_json(raw.get("program").unwrap()).unwrap();
    assert_eq!(manifest.strategy_id.as_str(), strategy);
    assert_eq!(raw.str_field("mode"), Ok("PAPER"));
    let hello = handshake_server(wire, "fixture", boot).unwrap();
    assert_eq!(hello.uint_field::<u32>("pid"), Ok(pid));
    assert_eq!(hello.str_field("role"), Ok(PeerRole::Worker.as_str()));
    assert_eq!(hello.str_field("logical_session"), Ok(strategy));
    let welcome = protocol::message(protocol::WELCOME)
        .set("session", Json::int(session as i64))
        .set("role", Json::str(PeerRole::Worker.as_str()));
    write_frame(wire, &welcome).unwrap();
    let install = capture_frame(wire, protocol::WORKER_INSTALL);
    assert_eq!(install.str_field("management_ticket"), Ok("rv5-capture"));
    assert_eq!(install.str_field("strategy"), Ok(strategy));
    assert_eq!(install.get("execution_instrument"), raw.get("instrument"));
    for key in ["manifest", "program", "logical_run", "mode", "engine"] {
        assert_eq!(install.get(key), raw.get(key), "{key}");
    }
    assert_eq!(
        install.get("source_bindings"),
        raw.get("manifest").unwrap().get("source_bindings")
    );
    let (epoch, head, accepted, outcome) = if let Some(r) = restore {
        assert_eq!(install.get("resume_checkpoint"), Some(r.resume));
        assert_ne!(
            r.resume.uint_field::<u64>("owner_session").unwrap(),
            session
        );
        assert!(r.epoch > r.resume.int_field("service_epoch").unwrap());
        assert_eq!(r.resume.str_field("scope"), Ok(scope));
        assert_eq!(r.resume.bool_field("clean_close"), Ok(true));
        (r.epoch, 1, 17, "EQUIVALENT_RESTORE")
    } else {
        assert_eq!(install.get("resume_checkpoint"), Some(&Json::Null));
        (1, 0, 0, "APPROVED_REINITIALIZATION")
    };
    assert_eq!(
        install.str_field("paper_recovery_policy"),
        Ok("DETERMINISTIC_COMPONENTS")
    );
    assert_eq!(install.bool_field("checkpoint_watermark"), Ok(true));
    let grant = ExecutionAuthorization::new(
        "rv5-capture",
        manifest.strategy_id.clone(),
        manifest.strategy_version.clone(),
        manifest.digest(),
        manifest.order_deadline_ns.unwrap(),
        1,
    )
    .unwrap();
    let mut recovery = Json::object()
        .set("scope", Json::str(scope))
        .set("service_epoch", Json::int(epoch))
        .set("input_head", Json::int(head))
        .set("first_start", Json::Bool(restore.is_none()));
    if restore.is_some() {
        recovery = recovery
            .set("same_epoch", Json::Bool(false))
            .set("anchor_valid", Json::Bool(true))
            .set("receipts_complete", Json::Bool(true))
            .set("input_coverage", Json::Bool(true))
            .set("clean_cross_service_restore", Json::Bool(true))
            .set("replay_frames", Json::int(0));
    }
    let installed = protocol::message(protocol::WORKER_INSTALLED)
        .set("session", Json::int(session as i64))
        .set("strategy", Json::str(strategy))
        .set("manifest_digest", Json::str(manifest.digest().hex()))
        .set("program_digest", Json::str(program.digest().hex()))
        .set("auth_generation", Json::int(1))
        .set("execution_authorization", grant.to_json())
        .set("accepted_cursor", Json::int(accepted))
        .set("worker_recovery", recovery)
        .set("managed_recovery_required", Json::Bool(restore.is_some()))
        .set("checkpoint_watermark", Json::Bool(true))
        .set("durable_watermark_required", Json::Bool(true))
        .set("managed_ready_required", Json::Bool(true));
    write_frame(wire, &installed).unwrap();
    let ready = capture_frame(wire, "MANAGED_WORKER_READY");
    assert_eq!(
        ready.get("manifest_digest"),
        installed.get("manifest_digest")
    );
    assert_eq!(ready.str_field("outcome"), Ok(outcome));
    assert_eq!(ready.int_field("generation"), Ok(1));
    assert_eq!(ready.int_field("input_cursor"), Ok(head));
    assert_eq!(ready.int_field("accepted_cursor"), Ok(accepted));

    let (rows, receipts) = if let Some(r) = restore {
        assert_eq!(r.reference.get("after"), anchor.get("through"));
        (observations(r.reference), &[][..])
    } else {
        let prior = anchor.get("prior").unwrap();
        let rows = observations(prior.get("history").unwrap());
        let receipts = prior.get("receipts").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 11);
        assert_eq!(receipts.len(), 3);
        (rows, receipts.as_slice())
    };
    let mut receipts = receipts.iter();
    for row in rows {
        let event = row.get("event").unwrap();
        if restore.is_none() && event.str_field("kind") == Ok("ORDER_INSTALLED") {
            let receipt = receipts.next().unwrap();
            assert_eq!(receipt.get("accepted_cursor"), event.get("sequence"));
            let frame =
                protocol::message(protocol::DECISION_RECEIPT).set("receipt", receipt.clone());
            write_frame(wire, &frame).unwrap();
        }
        if program.requires_external_strategy() {
            let frame = protocol::message("STRATEGY_EVENT").set("event", event.clone());
            write_frame(wire, &frame).unwrap();
        }
    }
    assert!(receipts.next().is_none());
    assert_eq!(cut.int_field("worker_input_cursor"), Ok(head + 1));
    if let Some(r) = restore {
        capture_catch_up(wire, r, raw, &ready, &installed, cut);
    } else {
        write_frame(wire, cut).unwrap();
    }
    let frame = capture_frame(wire, protocol::DECISION_PROPOSAL);
    let proposal = protocol::proposal_from(&frame).unwrap();
    assert_eq!(frame, protocol::proposal_message(&proposal));
    assert_eq!(proposal.strategy_instance, manifest.strategy_id);
    assert_eq!(proposal.decision_key.strategy_id, manifest.strategy_id);
    assert_eq!(
        proposal.decision_key.strategy_version,
        manifest.strategy_version
    );
    assert_eq!(proposal.decision_key.decision_slot.0, 1);
    assert_eq!(
        proposal.logical_run.as_str(),
        raw.str_field("logical_run").unwrap()
    );
    assert_eq!(proposal.trigger_key.logical_run, proposal.logical_run);
    assert_eq!(proposal.trigger_key.mode, myrmeon_core::ids::Mode::Paper);
    assert!(proposal.perp_options.is_empty() && proposal.position_guard.is_none());
    let book = myrmeon_core::event::MarketCut::from_json(cut.get("cut").unwrap()).unwrap();
    let expected_dependencies = if restore.is_some() {
        vec![protocol::execution_price_ref(
            &book,
            myrmeon_core::ids::Product::Spot,
        )]
    } else {
        vec![]
    };
    assert_eq!(proposal.dependencies, expected_dependencies);
    assert_eq!(proposal.auth_generation, 1);
    assert_eq!(
        proposal.decision_key.trigger_digest,
        proposal.trigger_key.digest()
    );
    let revision = cut
        .get("account")
        .unwrap()
        .uint_field::<u64>("economic_revision")
        .unwrap();
    assert_eq!(proposal.predecessor_revision, revision);
    assert_eq!(proposal.decision_key.predecessor_revision, revision);
    assert_eq!(
        Some(&proposal.cut_ref.to_json()),
        cut.get("cut").unwrap().get("cut_ref")
    );
    let disposition = if let Some(r) = restore {
        let decision = r.decision;
        assert_eq!(
            proposal.trigger_key.digest().hex(),
            decision.str_field("trigger_digest").unwrap()
        );
        assert_eq!(
            proposal.state_before_ref.hex(),
            decision.str_field("state_before").unwrap()
        );
        assert_eq!(
            proposal.proposed_state_after_ref.hex(),
            decision.str_field("state_after").unwrap()
        );
        assert!(matches!(
            proposal.actions.as_slice(),
            [Action::PlaceIoc { .. }]
        ));
        assert_eq!(
            frame.get("proposal").unwrap().get("actions"),
            decision.get("actions")
        );
        Disposition::Rejected {
            code: "RV5_FIXTURE_ONLY".into(),
        }
    } else {
        assert!(matches!(proposal.actions.as_slice(), [Action::NoOrder]));
        Disposition::NoOrder
    };
    let receipt = DecisionReceipt {
        decision_key: proposal.decision_key.as_string(),
        disposition,
        accepted_cursor: 17,
        economic_revision: proposal.predecessor_revision,
        order_refs: Vec::new(),
    };
    write_frame(wire, &protocol::receipt_message(&receipt)).unwrap();

    let boundary = protocol::message("FINAL_INPUT_BOUNDARY")
        .set("schema", Json::str("myrmeon-final-input-boundary/1"))
        .set("command_id", Json::str("rv5-capture"))
        .set("scope", Json::str(scope))
        .set("strategy", Json::str(strategy))
        .set("manifest_digest", Json::str(manifest.digest().hex()))
        .set("program_digest", Json::str(program.digest().hex()))
        .set("service_epoch", Json::int(epoch))
        .set("owner_session", Json::int(session as i64))
        .set("auth_generation", Json::int(1))
        .set("input_cursor", Json::int(head + 1))
        .set("accepted_cursor", Json::int(17));
    write_frame(wire, &boundary).unwrap();
    let ack = capture_frame(wire, "FINAL_INPUT_BOUNDARY_ACK");
    let commit = capture_frame(wire, "WORKER_CHECKPOINT_COMMITTED");
    for key in [
        "scope",
        "strategy",
        "manifest_digest",
        "program_digest",
        "service_epoch",
        "owner_session",
        "auth_generation",
        "input_cursor",
        "accepted_cursor",
    ] {
        assert_eq!(ack.get(key), boundary.get(key), "{key}");
        assert_eq!(commit.get(key), boundary.get(key), "{key}");
    }
    for key in ["pending_digest", "receipt_digest"] {
        assert_eq!(commit.str_field(key).unwrap(), ack.str_field(key).unwrap());
    }
    assert_eq!(commit.bool_field("clean_close"), Ok(true));
    assert!(commit.int_field("checkpoint_generation").unwrap() > 0);
    commit
}
