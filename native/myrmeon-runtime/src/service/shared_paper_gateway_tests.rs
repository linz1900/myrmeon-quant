//! Controlled writer tests. No exchange or network transport.
use super::*;

enum FirstAttempt {
    Normal,
    Retry,
    Zero,
    LostCompletion,
}

struct FirstOutcome {
    writes: Arc<CountWrites>,
    first_attempt: Mutex<Option<FirstAttempt>>,
}

impl VenueTransport for FirstOutcome {
    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        let attempt = self.first_attempt.lock().unwrap().take();
        match attempt {
            Some(FirstAttempt::Retry) => {
                match first(&mut || Err(std::io::ErrorKind::WouldBlock.into())) {
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    result => return result.map(|_| ()),
                }
            }
            Some(FirstAttempt::Zero) => return first(&mut || Ok(0)).map(|_| ()),
            Some(FirstAttempt::LostCompletion) => {
                self.writes.send_order(message, first)?;
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            _ => {}
        }
        self.writes.send_order(message, first)
    }

    fn endpoint(&self) -> String {
        self.writes.endpoint()
    }
}

fn fixture(
    mode: Mode,
    barrier: Option<PauseFirst>,
    first_attempt: FirstAttempt,
) -> (
    GatewayWriter,
    Arc<CountWrites>,
    mpsc::Receiver<GatewayEvent>,
    StrategyId,
    StrategyId,
    Digest,
    SharedPaperRelease,
) {
    let mut cfg = GatewayWriterConfig::new("paused", mode, "paper", "controlled-writer");
    cfg.initial_stopped = true;
    if let Some(barrier) = barrier {
        cfg = cfg.with_test_barrier(Arc::new(barrier));
    }
    let venue = Arc::new(CountWrites(AtomicUsize::new(0)));
    let transport = Arc::new(FirstOutcome {
        writes: venue.clone(),
        first_attempt: Mutex::new(Some(first_attempt)),
    });
    let (tx, rx) = mpsc::channel();
    let writer = GatewayWriter::spawn(
        cfg,
        transport,
        AuthorityClockHandle::new("pause"),
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    let a = StrategyId::new("a").unwrap();
    let b = StrategyId::new("b").unwrap();
    for (owner, cmd, reason) in [
        (&a, "pause-a", "DURABLE_REVOCATION:EXPLICIT_PAPER_PAUSE"),
        (&b, "stop-b", "DURABLE_REVOCATION:USER_STOP"),
    ] {
        writer
            .stop_with_authority(StopTarget::strategy(owner), &writer.authority(cmd), reason)
            .unwrap();
    }
    let worker = Digest::of(b"worker");
    writer.bind_strategy_lease(&a, worker, writer.clock.contract_now_ns() + 60_000_000_000);
    let grant = SharedPaperRelease {
        first_sessions: Default::default(),
        review: Arc::new(PaperReview::MemoryOnly),
        approval: Digest::of(b"gateway"),
        sibling_stops: BTreeMap::from([("b".into(), "stop-b".into())]),
    };
    (writer, venue, rx, a, b, worker, grant)
}

#[test]
fn shared_paper_release_compares_every_stop_and_requires_independent_authority() {
    for mode in [Mode::Paper, Mode::LiveControlled, Mode::Live] {
        let (writer, venue, _, a, b, worker, mut grant) = fixture(mode, None, FirstAttempt::Normal);
        let release = |scope: Option<&SharedPaperRelease>| {
            writer.release_paper_pause(&a, "pause-a", 1, 2, worker, scope)
        };
        assert!(!release(None));
        if mode == Mode::Paper {
            let original = grant.approval;
            grant.approval = worker;
            assert!(!release(Some(&grant)));
            grant.approval = original;
            assert!(!writer.release_paper_pause(&a, "earlier", 1, 2, worker, Some(&grant)));
            assert!(!writer.release_paper_pause(&a, "pause-a", 1, 3, worker, Some(&grant)));
            writer.stop_strategy(&b, "LATER_EMERGENCY_STOP");
        }
        assert!(!release(Some(&grant)));
        assert_eq!(writer.auth_generation(), 1);
        assert!(writer.is_stopped());
        assert_eq!(writer.stop_records().len(), 3);
        assert_eq!(venue.0.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn shared_paper_release_requires_both_original_connections() {
    for index in 0..2 {
        let (writer, venue, _, a, b, worker, grant) = fixture(Mode::Paper, None, FirstAttempt::Normal);
        grant.first_sessions[index].store(true, Ordering::Release);
        assert!(!writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
        assert_eq!(writer.auth_generation(), 1);
        assert!(writer.is_stopped() && writer.is_strategy_stopped(&a) && writer.is_strategy_stopped(&b));
        assert_eq!(writer.stop_records().len(), 3);
        assert_eq!(venue.0.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn shared_paper_only_one_owner_can_cross_first_write() {
    let (writer, venue, rx, a, b, worker, grant) = fixture(Mode::Paper, None, FirstAttempt::Normal);
    assert!(writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
    assert!(!writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
    assert_eq!(writer.auth_generation(), 2);
    assert!(!writer.is_stopped());
    assert!(!writer.is_strategy_stopped(&a));
    assert!(writer.is_strategy_stopped(&b));
    assert!(writer.shared_paper_active(&a, worker, grant.approval));
    assert!(!writer.shared_paper_active(&a, worker, Digest::ZERO));
    assert_eq!(writer.stop_records()[0].command_id, "stop-b");
    let send = |id, name, generation, mode, allowed| {
        let mut order = approved(id, name);
        order.mode = mode;
        order.auth_generation = generation;
        assert_eq!(
            writer.submit_with_capital_lease(order.clone(), None, 0, None),
            SubmitAttemptOutcome::PendingHandoff
        );
        let expect = |kind| {
            let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
                panic!("missing transport fact");
            };
            assert_eq!(
                (fact.logical_order_id, fact.kind),
                (order.logical_order_id, kind)
            );
        };
        if allowed {
            expect(TransportKind::WriterStarted);
            expect(TransportKind::HandedOff);
        } else {
            expect(TransportKind::ProvenNotSent);
        }
    };
    send(&a, "granted", 2, Mode::Paper, true);
    send(&b, "stopped", 2, Mode::Paper, false);
    assert_eq!(writer.resume_strategy(&b), 0);
    assert_eq!(writer.stop_records()[0].command_id, "stop-b");
    assert!(writer.is_strategy_stopped(&b));
    send(&b, "generic", 2, Mode::Paper, false);
    let third = StrategyId::new("third").unwrap();
    send(&third, "foreign", 2, Mode::Paper, false);
    send(&a, "prior", 1, Mode::Paper, false);
    // Admission skips a mismatched mode without a fact. A subsequent PAPER
    // fact on this single writer proves the foreign order did not get a turn.
    let mut foreign = approved(&a, "changed");
    foreign.auth_generation = 2;
    assert_eq!(
        writer.submit_with_capital_lease(foreign, None, 0, None),
        SubmitAttemptOutcome::PendingHandoff
    );
    send(&b, "after-mode", 2, Mode::Paper, false);
    writer.bind_strategy_lease(&a, Digest::of(b"replaced"), i64::MAX);
    assert!(!writer.shared_paper_active(&a, worker, grant.approval));
    send(&a, "replacement", 2, Mode::Paper, false);
    assert_eq!(venue.0.load(Ordering::SeqCst), 1);
}

fn stop_proof(owner: &str, checkpoint: &[u8], revision: i64) -> Json {
    let proof = Json::object()
        .set("strategy_instance", Json::str(owner))
        .set("revision", Json::int(revision))
        .set("checkpoint_file_size", Json::int(checkpoint.len() as i64))
        .set(
            "checkpoint_file_digest",
            Json::str(Digest::of(checkpoint).hex()),
        );
    let seal = Digest::of_json(&proof);
    proof.set("seal", Json::str(seal.hex()))
}

#[test]
fn shared_paper_rechecks_original_files_after_queue_before_first_byte() {
    for case in [
        "none",
        "worker",
        "gateway",
        "deploy",
        "ambiguous",
        "stop",
        "missing",
        "missing-a-proof",
        "missing-b-proof",
        "missing-a-checkpoint",
        "missing-b-checkpoint",
        "replace-a-proof",
        "replace-b-proof",
        "replace-a-checkpoint",
        "replace-b-checkpoint",
        "retry-none",
        "retry-replace-b-checkpoint",
        "zero-none",
        "zero-worker",
        "zero-gateway",
        "zero-replace-b-checkpoint",
        "zero-stop",
        "worker-eof",
        "reader-eof",
        "retry-worker-eof",
        "retry-reader-eof",
        "zero-worker-eof",
        "zero-reader-eof",
    ] {
        let (attempt, fault) = if let Some(fault) = case.strip_prefix("retry-") {
            (FirstAttempt::Retry, fault)
        } else if let Some(fault) = case.strip_prefix("zero-") {
            (FirstAttempt::Zero, fault)
        } else {
            (FirstAttempt::Normal, case)
        };
        let id = StrategyId::new("a").unwrap();
        let mut order = approved(&id, "pending");
        order.mode = Mode::Paper;
        order.auth_generation = 2;
        let (paused_tx, paused) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let barrier = PauseFirst {
            id: order.logical_order_id,
            paused: paused_tx,
            release: Mutex::new(release_rx),
        };
        let (writer, venue, rx, a, b, _, mut grant) = fixture(Mode::Paper, Some(barrier), attempt);
        let expiry = crate::jsonutil::now_ns() + 60_000_000_000;
        let rows: Vec<_> = ["deploy", "worker", "gateway"]
            .into_iter()
            .map(|name| {
                Json::object()
                    .set("approval_ref", Json::str(name))
                    .set("expires_at_ns", Json::int(expiry))
            })
            .collect();
        let doc = |rows| {
            Json::object()
                .set("schema", Json::str("myrmeon-mcp-approvals/1"))
                .set("approvals", Json::array(rows))
        };
        let dir = std::env::temp_dir().join(format!(
            "paper-first-{}-{}-{case}",
            std::process::id(),
            crate::jsonutil::now_ns()
        ));
        std::fs::create_dir(&dir).unwrap();
        let approvals = dir.join("reviews.json");
        let stop = dir.join("stop");
        crate::jsonutil::save(&approvals, &doc(rows.clone())).unwrap();
        let worker = Digest::of_json(&rows[1]);
        grant.approval = Digest::of_json(&rows[2]);
        let mut anchors = BTreeMap::new();
        let mut files = BTreeMap::new();
        for owner in ["a", "b"] {
            let checkpoint = format!("checkpoint-{owner}").into_bytes();
            let proof = stop_proof(owner, &checkpoint, 1);
            let proof_name = format!("{owner}-proof");
            let checkpoint_name = format!("{owner}-checkpoint");
            let proof_path = dir.join(&proof_name);
            let checkpoint_path = dir.join(&checkpoint_name);
            std::fs::write(&checkpoint_path, &checkpoint).unwrap();
            std::fs::write(&proof_path, proof.canonical_bytes()).unwrap();
            anchors.insert(
                owner.to_owned(),
                crate::gateway::PaperStopAnchor::new(proof_path, checkpoint_path, &proof).unwrap(),
            );
            // A replacement proof has its own valid seal and still names the
            // original checkpoint. Only the original proof is authorized.
            let replacement = stop_proof(owner, &checkpoint, 2);
            files.insert(
                proof_name,
                (proof.canonical_bytes(), replacement.canonical_bytes()),
            );
            files.insert(checkpoint_name, (checkpoint, b"checkpoint-x".to_vec()));
        }
        grant.review = Arc::new(PaperReview::Files {
            deployment: Digest::of_json(&rows[0]),
            predecessor: None,
            approvals: approvals.clone(),
            stop: stop.clone(),
            anchors,
        });
        writer.bind_strategy_lease(&a, worker, writer.clock.contract_now_ns() + 60_000_000_000);
        assert!(writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
        let expect = |order: &ApprovedOrderRef, kind| {
            let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
                panic!("missing fact for {case}")
            };
            assert_eq!(fact.logical_order_id, order.logical_order_id, "{case}");
            assert_eq!(fact.kind, kind, "{case}");
            fact.wire_digest
        };
        if case.starts_with("zero-") {
            // A finished zero-byte attempt consumes this logical ID, but its
            // review must remain in force for the next distinct placement.
            let mut unwritten = approved(&a, "unwritten");
            unwritten.mode = Mode::Paper;
            unwritten.auth_generation = 2;
            assert_eq!(
                writer.submit_with_capital_lease(unwritten.clone(), None, 0, None),
                SubmitAttemptOutcome::PendingHandoff
            );
            assert_eq!(
                expect(&unwritten, TransportKind::ProvenNotSent),
                Digest::of(b"transport-zero-prefix")
            );
            assert_eq!(venue.0.load(Ordering::SeqCst), 0);
            assert!(!writer.shared_paper_wrote(&a));
            assert!(writer.shared_paper_active(&a, worker, grant.approval));
            // The next distinct order's barrier and fact delimit this duplicate.
            assert_eq!(
                writer.submit_with_capital_lease(unwritten, None, 0, None),
                SubmitAttemptOutcome::PendingHandoff
            );
        }
        assert_eq!(
            writer.submit_with_capital_lease(order.clone(), None, 0, None),
            SubmitAttemptOutcome::PendingHandoff
        );
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        if case.starts_with("retry-") {
            release.send(()).unwrap();
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(venue.0.load(Ordering::SeqCst), 0);
        }
        assert!(!writer.shared_paper_wrote(&a));
        let mut changed = rows.clone();
        match fault {
            "none" => changed.push(rows[0].clone().set("approval_ref", Json::str("unrelated"))),
            "worker-eof" => grant.first_sessions[0].store(true, Ordering::Release),
            "reader-eof" => grant.first_sessions[1].store(true, Ordering::Release),
            "ambiguous" => changed.push(rows[1].clone().set("used", Json::Bool(true))),
            "stop" => std::fs::write(&stop, b"STOP").unwrap(),
            "missing" => std::fs::remove_file(&approvals).unwrap(),
            s if s.starts_with("missing-") => {
                let name = s.strip_prefix("missing-").unwrap();
                assert!(files.contains_key(name));
                std::fs::remove_file(dir.join(name)).unwrap();
            }
            s if s.starts_with("replace-") => {
                let name = s.strip_prefix("replace-").unwrap();
                let (original, replacement) = &files[name];
                assert_eq!(original.len(), replacement.len());
                assert_ne!(original, replacement);
                std::fs::write(dir.join(name), replacement).unwrap();
            }
            other => changed.retain(|row| row.str_field("approval_ref") != Ok(other)),
        }
        if fault != "missing" {
            crate::jsonutil::save(&approvals, &doc(changed)).unwrap();
        }
        release.send(()).unwrap();
        if fault == "none" {
            expect(&order, TransportKind::WriterStarted);
            expect(&order, TransportKind::HandedOff);
            assert!(writer.shared_paper_wrote(&a));
            assert_eq!(venue.0.load(Ordering::SeqCst), 1);
        } else {
            assert_eq!(
                expect(&order, TransportKind::ProvenNotSent),
                if fault.ends_with("-eof") {
                    crate::gateway::NotSentReason::StopClosed.wire_digest()
                } else {
                    crate::gateway::NotSentReason::StrategyAuthorizationExpired.wire_digest()
                },
                "{case}"
            );
            assert_eq!(venue.0.load(Ordering::SeqCst), 0, "{case}");
            for (name, (original, _)) in &files {
                std::fs::write(dir.join(name), original).unwrap();
            }
            if stop.exists() {
                std::fs::remove_file(&stop).unwrap();
            }
            crate::jsonutil::save(&approvals, &doc(rows)).unwrap();
            assert_eq!(writer.failed_paper_review(), Some(a.clone()));
            assert!(!writer.shared_paper_active(&a, worker, grant.approval));
            assert!(writer.is_strategy_stopped(&a) && !writer.strategy_lease_active(&a));
            let mut later = approved(&a, "later");
            later.mode = Mode::Paper;
            later.auth_generation = 2;
            assert_eq!(
                writer.submit_with_capital_lease(later.clone(), None, 0, None),
                SubmitAttemptOutcome::PendingHandoff
            );
            assert_eq!(
                expect(&later, TransportKind::ProvenNotSent),
                crate::gateway::NotSentReason::StopClosed.wire_digest(),
                "{case}"
            );
            assert_eq!(venue.0.load(Ordering::SeqCst), 0);
            assert!(!writer.shared_paper_wrote(&a));
        }
        assert!(writer.is_strategy_stopped(&b));
        for name in files.keys() {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        std::fs::remove_file(&approvals).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}

#[test]
fn shared_paper_lost_completion_never_replays_the_claim_and_honors_stop() {
    let (writer, venue, rx, a, b, worker, grant) =
        fixture(Mode::Paper, None, FirstAttempt::LostCompletion);
    assert!(writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
    let submit = |name| {
        let mut order = approved(&a, name);
        order.mode = Mode::Paper;
        order.auth_generation = 2;
        let id = order.logical_order_id;
        assert_eq!(
            writer.submit_with_capital_lease(order, None, 0, None),
            SubmitAttemptOutcome::PendingHandoff
        );
        id
    };
    let expect = |id, kind| {
        let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("missing transport fact");
        };
        assert_eq!((fact.logical_order_id, fact.kind), (id, kind));
        fact
    };
    let prior = submit("uncertain");
    let started = expect(prior, TransportKind::WriterStarted);
    let unknown = expect(prior, TransportKind::PossiblySent);
    assert_eq!(started.attempt_id, unknown.attempt_id);
    assert!(writer.shared_paper_wrote(&a));
    assert_eq!(venue.0.load(Ordering::SeqCst), 1);

    // Later EOF cannot turn an already positive byte count into an unsent order.
    for closed in &grant.first_sessions {
        closed.store(true, Ordering::Release);
    }
    assert!(writer.shared_paper_wrote(&a));
    assert!(writer.failed_paper_review().is_none());

    // The Gateway owns the one-shot claim, not the Service's OMS. The
    // explicit STOP below is the authority for refusing the distinct order.
    assert_eq!(submit("uncertain"), prior);
    writer.stop_strategy(&a, "LATER_EMERGENCY_STOP");
    let later = submit("after-loss");
    let denied = expect(later, TransportKind::ProvenNotSent);
    assert_eq!(
        denied.wire_digest,
        crate::gateway::NotSentReason::StopClosed.wire_digest()
    );
    assert_eq!(venue.0.load(Ordering::SeqCst), 1);
    assert!(writer.is_strategy_stopped(&a) && writer.is_strategy_stopped(&b));
}

#[test]
fn shared_paper_stop_generation_or_book_gap_wins_at_first_byte() {
    for change in ["generation", "stop", "gap"] {
        let mut order = approved(&StrategyId::new("a").unwrap(), "first");
        order.mode = Mode::Paper;
        order.auth_generation = 2;
        let (paused_tx, paused) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let barrier = PauseFirst {
            id: order.logical_order_id,
            paused: paused_tx,
            release: Mutex::new(release_rx),
        };
        let (writer, venue, rx, a, b, worker, grant) =
            fixture(Mode::Paper, Some(barrier), FirstAttempt::Normal);
        assert!(writer.release_paper_pause(&a, "pause-a", 1, 2, worker, Some(&grant)));
        assert_eq!(
            writer.submit_with_capital_lease(order.clone(), None, 0, None),
            SubmitAttemptOutcome::PendingHandoff
        );
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        if change == "gap" {
            writer.invalidate_shared_paper_book();
        } else if change == "generation" {
            writer.set_auth_generation(3);
        } else {
            writer.stop_strategy(&a, "LATER_EMERGENCY_STOP");
            assert_eq!(writer.resume_strategy(&a), 0);
            assert!(writer.is_strategy_stopped(&a));
        }
        assert_eq!(writer.shared_paper_active(&a, worker, grant.approval), change == "gap");
        release.send(()).unwrap();
        let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("missing refusal");
        };
        assert_eq!(fact.kind, TransportKind::ProvenNotSent);
        assert_eq!(fact.logical_order_id, order.logical_order_id);
        assert_eq!(venue.0.load(Ordering::SeqCst), 0);
        assert!(writer.is_strategy_stopped(&b));
        if change == "gap" {
            assert!(!writer.shared_paper_wrote(&a));
            let mut fresh = approved(&a, "replacement");
            fresh.mode = Mode::Paper;
            fresh.auth_generation = 2;
            assert_eq!(
                writer.submit_with_capital_lease(fresh.clone(), None, 0, None),
                SubmitAttemptOutcome::PendingHandoff
            );
            for kind in [TransportKind::WriterStarted, TransportKind::HandedOff] {
                let GatewayEvent::Fact(fact) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
                    panic!("missing fresh placement");
                };
                assert_eq!((fact.logical_order_id, fact.kind), (fresh.logical_order_id, kind));
            }
            writer.invalidate_shared_paper_book();
            assert!(writer.shared_paper_wrote(&a));
            assert_eq!(venue.0.load(Ordering::SeqCst), 1);
        }
    }
}
