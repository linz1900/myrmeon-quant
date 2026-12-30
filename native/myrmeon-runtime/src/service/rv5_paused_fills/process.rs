// The parent controls the loopback venue, never the running owner's Core.
include!("venue.rs");
include!("late_fee.rs");
include!("steps.rs");

// Select one fixture artifact before the first Journal event. The other two
// Workers exercise the same economics but cannot represent that installation.
fn binding_name() -> String {
    let name = std::env::var("MYRMEON_RV5_CONTRACT").unwrap();
    assert!(matches!(
        name.as_str(),
        "builtin" | "python" | "rust_process"
    ));
    name
}

fn artifact(worker: &Json) -> (Digest, Digest, Json) {
    use myrmeon_core::strategy::{Program, StrategyManifest};
    let manifest = worker.get("manifest").unwrap();
    let program = worker.get("program").unwrap();
    let parsed = StrategyManifest::from_json(manifest).unwrap();
    assert_eq!(parsed.strategy_id.as_str(), "A");
    assert_eq!(worker.str_field("strategy_id"), Ok("A"));
    assert_eq!(worker.str_field("mode"), Ok("PAPER"));
    assert_eq!(worker.str_field("instrument"), Ok("BTCUSDT"));
    let definition = Json::object()
        .set("instrument", Json::str("BTCUSDT"))
        .set("manifest", manifest.clone())
        .set("program", program.clone());
    (
        parsed.digest(),
        Program::from_json(program).unwrap().digest(),
        definition,
    )
}

fn bound_activation(output: &Path, activation: Json) -> Json {
    let name = binding_name();
    let staged = if name == "builtin" { "cold" } else { "overlap" };
    let path = output
        .parent()
        .unwrap()
        .join(format!("rv5-{name}"))
        .join(staged)
        .join("worker.json");
    let (manifest, program, definition) = artifact(&jsonutil::load(&path).unwrap());
    let contract = activation
        .get("contract")
        .unwrap()
        .clone()
        .set("manifest_digest", Json::str(manifest.hex()))
        .set("program_digest", Json::str(program.hex()))
        .set(
            "config_digest",
            Json::str(Digest::of_json(&definition).hex()),
        )
        .set("definition", definition);
    activation.set("contract", contract)
}

fn fee_lane() -> bool {
    std::env::var("MYRMEON_RV5_FEE").as_deref() == Ok("1")
}

fn service_child(lane: &Path, journal: &Json) {
    use crate::service::rv5_paused_fills::{OBSERVER, PEER};
    std::thread::spawn(|| {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    let req = jsonutil::load(&lane.join("start.json")).unwrap();
    let rows = |name| protocol::venue_reports_from(req.get(name).unwrap()).unwrap();
    let accepted = rows("accepted");
    let mut peer = venue_cut(&accepted, &rows("delivered"));
    let statement = req.get("statement").cloned();
    peer.evidence.account = statement.clone();
    let final_seq = if fee_lane() && std::env::var("MYRMEON_RV5_HANDOFF").as_deref() == Ok("1") {
        34
    } else if fee_lane() {
        33
    } else {
        31
    };
    PEER.with(|s| *s.borrow_mut() = Some(peer));
    let (sim, _, _) = desk_setup(Mode::LiveControlled);
    let mut cfg = sim.rt.config.clone();
    drop(sim);
    cfg.limits.max_open_orders = 3;
    cfg.binance = None;
    cfg.execution_risk = None;
    cfg.status_file = lane.join("service.json");
    cfg.ready_file = lane.join("service-ready.json");
    cfg.stop_file = lane.join("stop.json");
    cfg.boot_file = lane.join("boot.txt");
    cfg.journal_token = TOKEN.into();
    cfg.recovery = Some(Json::object().set("pg", journal.get("pg").unwrap().clone()));
    for (key, target) in [
        ("venue", &mut cfg.venue_addr),
        ("journal", &mut cfg.journal_addr),
    ] {
        let addr = req.str_field(key).unwrap().parse::<SocketAddr>().unwrap();
        assert!(addr.ip().is_loopback());
        *target = addr.to_string();
    }
    let dir = lane.to_owned();
    let pg = crate::service::build_recovery_config(&cfg).unwrap().pg;
    let boot = boot_namespace(&cfg.boot_file).unwrap();
    let generation = Digest::parse_hex(req.str_field("generation").unwrap()).unwrap();
    let prefix = req.uint_field::<u64>("prefix").unwrap();
    let published = std::cell::Cell::new(0u64);
    let predecessor = std::cell::RefCell::new(None);
    OBSERVER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |rt| {
            let seq = rt.journal.durable_prefix();
            if seq < prefix || seq != rt.core().seq() || rt.journal.session_id().is_none() {
                return;
            }
            assert!(
                rt.economic_restore_complete && rt.restore.restore_complete,
                "{}",
                rt.restore.reason
            );
            assert!(rt.stopped && rt.gateway.is_stopped());
            assert_eq!(rt.gateway.attempted_count(), 0);
            let order = rt
                .core()
                .order_by_client_id(&accepted[0].client_order_id)
                .unwrap();
            let owner = rt.core().capital().order_owner(&order.id).unwrap();
            assert!(!rt.gateway.capital_lease_active(&owner.strategy));
            assert_eq!(Some(rt.journal.durable_digest()), rt.core().last_event_id());
            if published.get() < seq {
                let snapshot = Json::object()
                    .set("head", Json::str(rt.journal.durable_digest().hex()))
                    .set("ledger", rt.core().ledger().to_state_json())
                    .set(
                        "account",
                        crate::service::account_view_for(
                            rt,
                            None,
                            false,
                            &owner.strategy,
                            Some(&order.instrument),
                        ),
                    )
                    .set("decisions", rt.core().decision_identity_state_json())
                    .set("owner", owner.to_json())
                    .set(
                        "contract",
                        rt.core()
                            .capital()
                            .confirmed_contract(&owner.strategy)
                            .unwrap()
                            .to_json(),
                    )
                    .set("revision", Json::int(rt.core().financial_revision() as i64));
                jsonutil::save_durable(
                    &dir.join(format!("snapshot-{}-{seq}.json", rt.journal.epoch())),
                    &snapshot,
                )
                .unwrap();
                published.set(seq);
            }
            let trigger = dir.join("read.json");
            if !trigger.exists() {
                return;
            }
            let job = jsonutil::load(&trigger).unwrap();
            if job.uint_field::<u64>("seq").unwrap() != seq {
                return;
            }
            if seq == final_seq {
                assert_final_books(rt);
            }
            let after = Anchor::from_json(job.get("after").unwrap()).unwrap();
            let (mut conn, _) = crate::service::connect_journal(&rt.config, &boot).unwrap();
            let proof = head(&mut conn, rt.journal.stream_id());
            let writer = rt.journal.epoch();
            if matches!((writer, prefix), (5, 29) | (7, 32)) && seq == prefix {
                let mut pin = Pin::from_journal(rt.journal.stream_id(), &proof).unwrap();
                let inherited = crate::service::rv5_paused_fills::inherited_head;
                assert!(inherited(rt, &pin));
                let exact = pin;
                pin.head.sequence -= 1;
                assert!(!inherited(rt, &pin));
                pin = exact;
                pin.head.event_id = Digest::ZERO;
                assert!(!inherited(rt, &pin));
                pin = exact;
                pin.head.epoch -= 1;
                pin.anchor.position.epoch = pin.head.epoch;
                assert!(!inherited(rt, &pin));
                let newer = proof.clone().set("last_epoch", Json::int(writer as i64));
                assert!(read_batch(rt, &pg, owner, generation, after, &newer).is_err());
                predecessor.replace(Some(proof.clone()));
                assert_eq!(exact.head.epoch + 1, writer);
                eprintln!("RV5_INHERITED writer={writer} durable_epoch={} sequence={prefix} invalid_rejected=4", exact.head.epoch);
            }
            if writer >= 5 && seq == final_seq {
                let old = predecessor.borrow();
                let stale = old.as_ref().expect("missing predecessor");
                let pin = Pin::from_journal(rt.journal.stream_id(), stale).unwrap();
                assert!(!crate::service::rv5_paused_fills::inherited_head(rt, &pin));
                assert!(read_batch(rt, &pg, owner, generation, after, stale).is_err());
                eprintln!("RV5_STALE_AFTER_APPEND previous={prefix} current={seq} rejected=true");
            }
            let (source, batch) = read_batch(rt, &pg, owner, generation, after, &proof).unwrap();
            if let Some(statement) = &statement {
                let original = jsonutil::load(&dir.join("fee.json")).unwrap();
                verify_statement(&source, &original);
                if prefix >= 31 {
                    let mut corrections = source.iter().flat_map(|epoch| &epoch.events)
                        .filter(|e| e.sequence >= 32 && e.event_type == DomainEventType::RecoveryObserved);
                    let wallet = corrections.next().unwrap();
                    assert_eq!(wallet.sequence, 32);
                    assert_eq!(wallet.stream_epoch, 6);
                    assert_eq!(wallet.payload.str_field("disposition"), Ok("ACCOUNT_DIFFERENCES"));
                    assert_eq!(wallet.payload.get("differences"), Some(&Json::array(vec![])));
                    assert_eq!(wallet.payload.get("witness"), Some(statement));
                    assert!(corrections.next().is_none());
                }
            }
            let mut response = Json::object().set("prefix_time_ns", Json::int(prefix_time(&source)));
            if job.bool_field("steps") == Ok(true) {
                assert!(steps_lane());
                assert_eq!((writer, prefix, seq), (7, 32, 34));
                let pin = Pin::from_journal(rt.journal.stream_id(), &proof).unwrap();
                response = response.set("steps", row_batches(&pg, pin, after, &source, &batch));
            }
            let batch = response.set("batch", batch);
            std::fs::remove_file(trigger).unwrap();
            jsonutil::save_durable(&dir.join("batch.json"), &batch).unwrap();
        }))
    });
    crate::service::run_lane(cfg, Vec::new(), None, None).unwrap();
}

struct OwnerProcess {
    child: Child,
    wire: Option<TcpStream>,
    monitor: Option<std::thread::JoinHandle<()>>,
    epoch: u64,
    lane: PathBuf,
    prefix_time_ns: i64,
}

impl Drop for OwnerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl OwnerProcess {
    fn alive(&mut self, deadline: Instant) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "Service exited in epoch {}",
            self.epoch
        );
        assert!(
            Instant::now() < deadline,
            "Service timeout in epoch {}",
            self.epoch
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    fn wait(&mut self, file: &str) -> Json {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Ok(v) = jsonutil::load(&self.lane.join(file)) {
                return v;
            }
            self.alive(deadline);
        }
    }
    fn start(
        lane: &Path,
        epoch: u64,
        prefix: u64,
        accepted: &[VenueReport],
        delivered: &[VenueReport],
        generation: Digest,
    ) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let journal = jsonutil::load(&lane.join("journal-ready.json")).unwrap();
        let start = Json::object()
            .set(
                "venue",
                Json::str(listener.local_addr().unwrap().to_string()),
            )
            .set("journal", journal.get("bind").unwrap().clone())
            .set("generation", Json::str(generation.hex()))
            .set("prefix", Json::int(prefix as i64))
            .set("accepted", protocol::venue_reports(accepted))
            .set("delivered", protocol::venue_reports(delivered));
        let start = if fee_lane() && prefix >= 27 {
            let file = if prefix >= 31 {
                "current.json"
            } else {
                "fee.json"
            };
            start.set("statement", jsonutil::load(&lane.join(file)).unwrap())
        } else {
            start
        };
        jsonutil::save_durable(&lane.join("start.json"), &start).unwrap();
        if epoch > 2 {
            std::fs::remove_file(lane.join("service-ready.json")).unwrap();
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--nocapture", "--test-threads=1", CHILD_TEST])
            .env("MYRMEON_RV5_OWNER_CHILD", "1")
            .stdin(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut process = Self {
            child: command.spawn().unwrap(),
            wire: None,
            monitor: None,
            epoch,
            lane: lane.to_owned(),
            prefix_time_ns: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(16);
        let mut wire = loop {
            match listener.accept() {
                Ok((wire, _)) => break wire,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => process.alive(deadline),
                Err(e) => panic!("{e}"),
            }
        };
        wire.set_nonblocking(false).unwrap();
        set_timeouts(&wire, 10000, 10000).unwrap();
        let boot = boot_namespace(&lane.join("boot.txt")).unwrap();
        myrmeon_platform::ipc::handshake_server(&mut wire, "venue-token", &boot).unwrap();
        // Observe the request direction continuously. A reset after a forced
        // exit alone cannot tell us what was in the socket before termination.
        let mut reader = wire.try_clone().unwrap();
        process.monitor = Some(std::thread::spawn(move || {
            use std::io::{ErrorKind, Read};
            let deadline = Instant::now() + Duration::from_secs(180);
            loop {
                match reader.read(&mut [0; 1]) {
                    Ok(0) => return,
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                        ) =>
                    {
                        return
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                        ) && Instant::now() < deadline =>
                    {
                        continue
                    }
                    other => panic!("unexpected venue traffic or missing close: {other:?}"),
                }
            }
        }));
        write_frame(&mut wire, &protocol::message(protocol::WELCOME)).unwrap();
        process.wire = Some(wire);
        let mut ready = process.wait("service-ready.json");
        if fee_lane() && (epoch == 4 || epoch == 6) {
            // The startup file can precede the Journal ACK. Require the
            // two corrections and a final READY from this same stopped owner.
            while ready.str_field("status") == Ok("BLOCKED") {
                assert_eq!(
                    ready.str_field("restore_reason"),
                    Ok("RECOVERY_CORRECTIONS_AWAIT_JOURNAL")
                );
                assert_eq!(ready.int_field("pid"), Ok(process.child.id() as i64));
                assert_eq!(ready.bool_field("stopped"), Ok(true));
                assert_eq!(ready.bool_field("economic_restore_complete"), Ok(false));
                process.alive(deadline);
                ready = process.wait("service-ready.json");
            }
            assert_eq!(
                ready.int_field("recovery_correction_end"),
                Ok(if epoch == 4 { 29 } else { 32 })
            );
            assert_eq!(ready.bool_field("economic_restore_complete"), Ok(true));
        }
        assert_eq!(ready.str_field("status"), Ok("READY"), "{ready:?}");
        assert_eq!(ready.bool_field("stopped"), Ok(true));
        assert_eq!(ready.int_field("pid"), Ok(process.child.id() as i64));
        assert_eq!(ready.int_field("restore_epoch"), Ok(epoch as i64));
        assert_eq!(ready.int_field("durable_prefix"), Ok(prefix as i64));
        eprintln!(
            "RV5_SERVICE pid={} epoch={epoch} restored={prefix} stopped=true",
            process.child.id()
        );
        process
    }
    fn snapshot(&mut self, seq: u64) -> Json {
        self.wait(&format!("snapshot-{}-{seq}.json", self.epoch))
    }
    fn send(&mut self, reports: &mut Vec<VenueReport>, rows: &[VenueReport]) {
        write_frame(self.wire.as_mut().unwrap(), &protocol::venue_reports(rows)).unwrap();
        reports.extend_from_slice(rows);
    }
    fn batch(&mut self, seq: u64, after: &Json) -> Json {
        self.read_batch_response(seq, after, false).0
    }
    fn read_batch_response(&mut self, seq: u64, after: &Json, steps: bool) -> (Json, Option<Json>) {
        let mut query = Json::object()
            .set("seq", Json::int(seq as i64))
            .set("after", after.clone());
        if steps {
            query = query.set("steps", Json::Bool(true));
        }
        jsonutil::save_durable(&self.lane.join("read.json"), &query).unwrap();
        let response = self.wait("batch.json");
        self.prefix_time_ns = response.int_field("prefix_time_ns").unwrap();
        let batch = response.get("batch").unwrap().clone();
        std::fs::remove_file(self.lane.join("batch.json")).unwrap();
        assert_eq!(batch.get("after"), Some(after));
        assert_eq!(
            batch.get("through").unwrap().int_field("sequence"),
            Ok(seq as i64)
        );
        assert_eq!(response.get("steps").is_some(), steps);
        (batch, response.get("steps").cloned())
    }
    fn cut(mut self) {
        let monitor = self.monitor.take().unwrap();
        assert!(
            !monitor.is_finished(),
            "venue connection ended before the cut"
        );
        self.child.kill().unwrap();
        assert!(!self.child.wait().unwrap().success());
        monitor.join().unwrap();
        eprintln!("RV5_PEER epoch={} request_bytes_observed=0", self.epoch);
    }
}

fn process_run(
    lane: &Path,
    output: &Path,
    sim: &Sim,
    owner: CapitalOrderOwnership,
    accepted: [VenueReport; 3],
    pause: Anchor,
    socket: &mut TcpStream,
    anchor: &Json,
    generation: Digest,
) {
    use VenueReportKind::{Canceled, Filled, PartiallyFilled};
    // Only epoch 1 is seeded. All subsequent events come from the owner loop.
    assert_eq!(pause.position.sequence, 23);
    let steps = steps_lane();
    jsonutil::save_durable(&lane.join("service.epoch"), &sim.rt.config.epoch_record(1)).unwrap();
    let capture = std::env::var("MYRMEON_RV5_CAPTURE").as_deref() == Ok("1");
    #[cfg(feature = "client-range-fixtures")]
    let images = capture.then(|| capture::run(output, anchor));
    #[cfg(not(feature = "client-range-fixtures"))]
    assert!(!capture, "capture requires the guarded Worker build");
    let mut reports = Vec::new();
    let mut service = OwnerProcess::start(lane, 2, 23, &accepted, &reports, generation);
    let initial = service.snapshot(23);
    assert_eq!(
        initial.get("ledger"),
        Some(&sim.rt.core().ledger().to_state_json())
    );
    assert_eq!(initial.get("owner"), Some(&owner.to_json()));
    let original = sim
        .rt
        .core()
        .capital()
        .confirmed_contract(&owner.strategy)
        .unwrap()
        .to_json();
    assert_eq!(initial.get("contract"), Some(&original));
    assert_eq!(
        initial.get("decisions"),
        Some(&sim.rt.core().decision_identity_state_json())
    );
    let make = |i: usize, kind, qty: &str, trade: Option<&str>, fee: &str| {
        let mut report = accepted[i].clone();
        report.kind = kind;
        report.qty = Qty::parse(qty).unwrap();
        report.fee = Cash::parse(fee).unwrap();
        report.native_trade_id = trade.map(str::to_owned);
        report.time.ticks_ns = jsonutil::now_ns();
        report
    };
    let one = make(0, PartiallyFilled, "0.03", Some("901"), "0.001");
    service.send(&mut reports, &[one.clone(), one]);
    let before = service.snapshot(24);
    service.cut();
    let mut service = OwnerProcess::start(lane, 3, 24, &accepted, &reports, generation);
    assert_eq!(service.snapshot(24), before);
    // Replay the exact prior fill before another order on the same socket.
    // The following prefix proves recovery processed the duplicate in order.
    let duplicate = reports[0].clone();
    service.send(&mut reports, &[duplicate]);
    service.send(
        &mut reports,
        &[
            make(2, PartiallyFilled, "0.05", Some("990"), "0.001"),
            make(0, PartiallyFilled, "0.04", Some("902"), "0.002"),
            make(0, Canceled, "0.07", None, "0"),
        ],
    );
    let before = service.snapshot(27);
    let first = service.batch(27, &pause.to_json());
    service.cut();
    let fee = fee_lane();
    if fee {
        jsonutil::save_durable(&lane.join("fee.json"), &fee_statement(&reports)).unwrap();
    }
    let mut service = OwnerProcess::start(lane, 4, 27, &accepted, &reports, generation);
    if fee {
        let posted = service.snapshot(29);
        for key in ["ledger", "decisions", "owner", "contract"] {
            assert_eq!(posted.get(key), before.get(key), "{key}");
        }
        assert_eq!(
            posted.int_field("revision").unwrap(),
            before.int_field("revision").unwrap() + 2
        );
        let after = first.get("through").unwrap();
        let receipt = service.batch(29, after);
        assert!(observations(&receipt).is_empty());
        service.cut();
        service = OwnerProcess::start(lane, 5, 29, &accepted, &reports, generation);
        assert_eq!(service.snapshot(29), posted);
        assert_eq!(service.batch(29, after), receipt);
        eprintln!(
            "RV5_FEE trade=902 confirmations=1 duplicate_debits=0 observations=0 restored=29"
        );
    } else {
        assert_eq!(service.snapshot(27), before);
    }
    overlap(output, "first", &first, &["901", "902"]);
    service.send(
        &mut reports,
        &[make(1, Filled, "0.1", Some("903"), "0.003")],
    );
    let after = first.get("through").unwrap();
    let mut final_seq = if fee { 33 } else { 31 };
    let tail = service.batch(final_seq - 2, after);
    let interrupt = std::env::var("MYRMEON_RV5_HANDOFF").as_deref() == Ok("1");
    // The old owner has read the tail but neither parked SDK has received
    // it. Only the successor's authenticated read may cross the handoff.
    let tail = if interrupt {
        let through = final_seq - 2;
        let successor = service.epoch + 1;
        let before = service.snapshot(through);
        assert!(!output.join("handoff.json").exists());
        service.cut();
        if fee {
            let current = fee_statement(&reports);
            let previous = jsonutil::load(&lane.join("fee.json")).unwrap();
            assert_eq!(current.get("settlements"), previous.get("settlements"));
            assert!(
                current.int_field("cutoff_ns").unwrap() > previous.int_field("cutoff_ns").unwrap()
            );
            jsonutil::save_durable(&lane.join("current.json"), &current).unwrap();
        }
        service = OwnerProcess::start(lane, successor, through, &accepted, &reports, generation);
        let (through, before, tail) = if fee {
            let refreshed = service.snapshot(32);
            for key in ["ledger", "decisions", "owner", "contract"] {
                assert_eq!(refreshed.get(key), before.get(key), "{key}");
            }
            assert_eq!(
                refreshed.int_field("revision").unwrap(),
                before.int_field("revision").unwrap() + 1
            );
            let wallet_only = service.batch(32, tail.get("through").unwrap());
            assert!(observations(&wallet_only).is_empty());
            let updated = service.batch(32, after);
            assert_eq!(observations(&updated), observations(&tail));
            service.cut();
            assert!(!output.join("handoff.json").exists());
            service = OwnerProcess::start(lane, 7, 32, &accepted, &reports, generation);
            final_seq = 34;
            eprintln!("RV5_REFRESH through=32 new_wallet=1 repeated_fees=0 callbacks=0");
            (32, refreshed, updated)
        } else {
            (through, before, tail)
        };
        assert_eq!(service.snapshot(through), before);
        let recovered = service.batch(through, after);
        assert_eq!(recovered, tail);
        assert!(!output.join("handoff.json").exists());
        eprintln!("RV5_HANDOFF restored={through} before_publication=true tail=equal");
        recovered
    } else {
        tail
    };
    overlap(output, "handoff", &tail, &["903"]);
    service.send(&mut reports, &[make(2, Filled, "0.05", Some("991"), "0")]);
    let empty = service.batch(final_seq, tail.get("through").unwrap());
    let (reference, rows) = service.read_batch_response(final_seq, &pause.to_json(), steps);
    let end = service.snapshot(final_seq);
    assert_eq!(end.get("decisions"), initial.get("decisions"));
    assert_eq!(end.get("owner"), initial.get("owner"));
    assert_eq!(end.get("contract"), Some(&original));
    assert_eq!(
        observations(&reference),
        [observations(&first), observations(&tail)].concat()
    );
    assert_eq!(
        end.get("head"),
        head(socket, "domain:operator").get("durable_digest")
    );
    let view = end.get("account").unwrap().clone();
    let account = decision_account(output, view, &reference, service.prefix_time_ns);
    let batches = Json::object()
        .set("decision_account", account.clone())
        .set("anchor", anchor.clone())
        .set("first", first)
        .set("handoff", tail)
        .set("empty", empty.clone())
        .set("reference", reference.clone());
    eprintln!("RV5_BATCHES_SHA256 {}", Digest::of_json(&batches).hex());
    let steps_pin = rows.map(|rows| publish_steps(output, &batches, &rows));
    publish(&output.join("empty.json"), &empty, &[]);
    publish(
        &output.join("reference.json"),
        &reference,
        &["901", "902", "903"],
    );
    // Keep the last owner alive until both SDKs have evaluated their
    // first book. A new authenticated read must still agree with the cut.
    let pin = Digest::of_json(&batches).hex();
    eprintln!("RV5_DECISION_READY {pin}");
    let done = output.join("decision.ready");
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done.exists() {
        service.alive(deadline);
    }
    assert_eq!(std::fs::read_to_string(done).unwrap(), pin);
    if let Some(expected) = steps_pin {
        let (fresh, rows) = service.read_batch_response(final_seq, &pause.to_json(), true);
        assert_eq!(fresh, reference);
        assert_eq!(Digest::of_json(&rows.unwrap()), expected);
        let saved = jsonutil::load(&output.join("steps.json")).unwrap();
        assert_eq!(Digest::of_json(&saved), expected);
        eprintln!("RV5_STEPS_REVERIFIED {}", expected.hex());
    }
    #[cfg(feature = "client-range-fixtures")]
    if let Some(images) = images {
        assert_eq!(service.batch(final_seq, &pause.to_json()), reference);
        capture::verify_binding(&images, end.get("contract").unwrap());
        capture::resume(
            &images,
            output,
            anchor,
            &reference,
            &account,
            service.epoch as i64,
        );
    }
    assert_eq!(service.batch(final_seq, &pause.to_json()), reference);
    assert_eq!(
        account.int_field("prefix_time_ns").unwrap(),
        service.prefix_time_ns
    );
    service.cut();
    let (count, cuts) = if interrupt && fee {
        (5, "24,27,29,31,32")
    } else if interrupt || fee {
        (3, "24,27,29")
    } else {
        (2, "24,27")
    };
    eprintln!("LIVE_PG RV5 owner_restarts={count} restored={cuts} final={final_seq} owner_snapshots=equal sends=0 decision_boundary=reverified");
}
