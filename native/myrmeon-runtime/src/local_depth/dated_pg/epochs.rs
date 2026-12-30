//! Separate producer processes share three ordered epochs. A second connection represents
//! the retiring producer. An observer outside this process stops the test
//! unless all durable rows and account statements match the previous binary.
mod replacement;
use super::*;
use myrmeon_core::delivery::journal::custody::{reconcile, Receipt, Reconciled};
use myrmeon_core::EconError;

fn generation(n: usize) -> u64 {
    match n {
        1..=13 => 1,
        14..=18 => 2,
        19..=21 => 3,
        _ => panic!("invalid test cut"),
    }
}

fn wait_until(path: &Path) {
    let until = Instant::now() + Duration::from_secs(25);
    while !path.is_file() {
        assert!(Instant::now() < until, "missing witness {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_session(lane: &Path, address: SocketAddr, label: &str) -> TcpStream {
    assert!(address.ip().is_loopback() && address.port() != 0);
    let mut other = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
    set_timeouts(&other, 10000, 10000).unwrap();
    let boot = boot_namespace(&lane.join("boot.txt")).unwrap();
    handshake_client(&mut other, PeerRole::Journal, TOKEN, &boot, label).unwrap();
    other
}

fn stale(socket: &mut TcpStream, candidate: &[DomainEvent]) {
    let request = protocol::journal_append(STREAM, candidate[0].stream_epoch, candidate);
    // This request must be well formed. The durable generation must reject it.
    assert!(protocol::journal_append_from(&request).is_ok());
    write_frame(socket, &request).unwrap();
    let reply = read_frame(socket).unwrap();
    assert_eq!(reply.str_field("code").unwrap(), "EPOCH_MISMATCH");
}

fn checked_head(socket: &mut TcpStream, all: &[DomainEvent]) {
    let reply = head(socket, STREAM);
    let tip = all.last().unwrap();
    assert_eq!(
        reply.int_field("last_epoch").unwrap(),
        tip.stream_epoch as i64
    );
    assert_eq!(
        reply.int_field("watermark_epoch").unwrap(),
        tip.stream_epoch as i64
    );
    let p = Pin::from_journal(STREAM, &reply).unwrap();
    assert_eq!(p.anchor.position.sequence, tip.sequence);
    assert_eq!(p.anchor.position.event_id, tip.event_id);
}

impl Case {
    fn receipt(&self, n: usize) -> Receipt {
        let pins = Json::parse(&std::env::var("MYRMEON_DATED_PINS").unwrap()).unwrap();
        Receipt {
            input: self.input,
            through: n,
            epoch: generation(n),
            bundle: Digest::parse_hex(pins.str_field(&n.to_string()).unwrap()).unwrap(),
        }
    }

    fn path(&self, n: usize) -> PathBuf {
        self.lane
            .parent()
            .unwrap()
            .join(format!("witness-{n}.json"))
    }

    // One repeatable snapshot. Do not silently ignore buffered rows outside
    // the durable prefix or a writer epoch without a proved event.
    fn read_epochs(&self, n: usize) -> Vec<DomainEvent> {
        let mut db = PgConnection::connect(&self.cfg.pg).unwrap();
        db.simple_query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .unwrap();
        let groups = load_durable_epochs(&mut db, STREAM, None, 128).unwrap();
        let totals=db.simple_query("SELECT (SELECT count(*) FROM myrmeon_journal.journal_streams), (SELECT count(*) FROM myrmeon_journal.journal_events)").unwrap();
        db.simple_query("COMMIT").unwrap();
        assert_eq!(
            totals[0][0].as_deref().unwrap().parse::<usize>().unwrap(),
            groups.len()
        );
        assert_eq!(
            totals[0][1].as_deref().unwrap().parse::<usize>().unwrap(),
            n
        );
        assert_eq!(
            groups.len(),
            if n == 0 { 0 } else { generation(n) as usize }
        );
        let mut flat = Vec::new();
        for (index, g) in groups.into_iter().enumerate() {
            assert_eq!(g.epoch, index as u64 + 1);
            assert!(!g.events.is_empty());
            assert!(g.events.iter().all(|e| e.stream_epoch == g.epoch));
            flat.extend(g.events);
            assert_eq!(flat.len() as u64, g.durable_prefix);
            assert_eq!(flat.last().unwrap().event_id, g.durable_digest);
        }
        assert_eq!(flat.len(), n);
        flat
    }

    fn capture(&self, n: usize) {
        let path = self.path(n);
        assert!(!path.exists());
        eprintln!("EPOCH_CAPTURE through={n}");
        wait_until(&path);
        self.recover(n);
    }

    fn recover(&self, n: usize) -> Reconciled<'_> {
        let body = jsonutil::load(&self.path(n)).unwrap();
        reconcile(
            &self.request,
            &self.read_epochs(n),
            Some(&body),
            self.receipt(n),
        )
        .unwrap()
    }

    fn disputes(&self, n: usize, importing: bool) -> (usize, usize) {
        let stored = if importing { 0 } else { n };
        let prior = self.read_epochs(stored);
        let verify = |body: Option<&Json>, proof| {
            if importing {
                myrmeon_core::delivery::journal::custody::restore_batch(
                    &self.request,
                    &prior,
                    body,
                    proof,
                    1,
                )
                .map(|_| ())
            } else {
                reconcile(&self.request, &prior, body, proof).map(|_| ())
            }
        };
        let receipt = self.receipt(n);
        let original = jsonutil::load(&self.path(n)).unwrap();
        let s = original.get("statement").unwrap();
        let rows = |name: &str| s.get(name).unwrap().as_array().unwrap().clone();
        let mut fills = rows("fills");
        fills.pop().unwrap();
        let mut orders = rows("orders");
        let foreign = orders[0]
            .clone()
            .set("id", Json::str("external"))
            .set("status", Json::str("OPEN"));
        orders.push(foreign);
        let dispute = if self.request.str_field("model") == Ok("reported-ioc/1") {
            // Both pre-loss cuts have delivered the sale. Dispute the
            // original confirmed entry fee, leaving gross fills untouched.
            let mut orders = rows("orders");
            let entry = orders
                .iter_mut()
                .find(|o| o.str_field("id") == Ok("entry"))
                .unwrap();
            let mut fees = entry.get("fee_state").unwrap().as_array().unwrap().clone();
            assert_eq!(fees[0].str_field("confirmed"), Ok("0.10000001"));
            fees[0] = fees[0].clone().set("confirmed", Json::str("0"));
            *entry = entry.clone().set("fee_state", Json::array(fees));
            ("orders", Json::array(orders))
        } else {
            let mut pending = rows("pending");
            let fx = pending
                .iter_mut()
                .find(|p| {
                    ["receive", "pay"]
                        .iter()
                        .any(|k| p.str_field(k) == Ok("EUR"))
                })
                .unwrap();
            *fx = fx.clone().set("receivable", Json::str("0"));
            ("pending", Json::array(pending))
        };
        let mut changed_fee = rows("fills");
        changed_fee[0] = changed_fee[0].clone().set("fee", Json::str("999"));
        assert!(matches!(
            verify(None, receipt),
            Err(EconError::Conflict {
                what: "missing independent covered history"
            })
        ));
        let mut disputes = 0;
        for (key, value) in [
            ("coverage", Json::str("UNKNOWN")),
            ("orders", Json::array(orders)),
            ("fills", Json::array(fills)),
            ("fills", Json::array(changed_fee)),
            dispute,
            ("wallet", Json::str("wrong-wallet")),
        ] {
            let changed = original.clone().set("statement", s.clone().set(key, value));
            // Refuse both a substitution against the old pin and a newly
            // attested but inconsistent external statement.
            assert!(matches!(
                verify(Some(&changed), receipt),
                Err(EconError::Conflict {
                    what: "unverified covered history boundary"
                })
            ));
            let replacement = Receipt {
                bundle: Digest::of_json(&changed),
                ..receipt
            };
            assert!(matches!(
                verify(Some(&changed), replacement),
                Err(EconError::Conflict {
                    what: "disputed covered statement"
                })
            ));
            disputes += 1;
        }
        assert_eq!(prior, self.read_epochs(stored));
        (1, disputes)
    }

    fn producer(&self, before: usize, n: usize) {
        let ready = jsonutil::load(&self.lane.join("journal-ready.json")).unwrap();
        let address = ready.str_field("bind").unwrap().parse().unwrap();
        let mut socket = open_session(&self.lane, address, "active-dated-producer");
        let epoch = generation(n);
        let prior = if before == 0 {
            vec![]
        } else {
            self.read_epochs(before)
        };
        assert_eq!(self.witness(&prior).archive, pin("MYRMEON_DATED_PRIOR"));
        let events = if before == 0 {
            assert_eq!(n, 11);
            assert!(self.load().is_empty());
            simulate_suffix(&self.request, &packet(&[]), self.witness(&[]), n).unwrap()
        } else {
            self.recover(before).simulate(epoch, n).unwrap()
        };
        let batch = DurableEpoch {
            epoch,
            durable_prefix: n as u64,
            durable_digest: events.last().unwrap().event_id,
            events,
        };
        let frame = protocol::journal_append(STREAM, epoch, &batch.events);
        jsonutil::save_durable(&self.lane.join(format!("producer-{n}")), &frame).unwrap();
        wait_until(&self.lane.join(format!("release-{n}")));
        if before == 0 {
            let genesis = head(&mut socket, STREAM);
            assert_eq!(genesis.int_field("last_epoch"), Ok(0));
            assert_eq!(genesis.int_field("durable_prefix"), Ok(0));
            assert!(self.load().is_empty());
        } else {
            checked_head(&mut socket, &prior);
            assert_eq!(self.read_epochs(before), prior);
            assert_eq!(
                self.recover(before).simulate(epoch, n).unwrap(),
                batch.events
            );
        }
        if matches!(n, 14 | 19) {
            write_frame(&mut socket, &frame).unwrap();
            assert!(read_frame(&mut socket).is_err(), "unexpected Journal ACK");
        } else {
            commit(&mut socket, STREAM, &batch, before as u64);
        }
    }

    fn release(&self, batch: &DurableEpoch, prior: &[DomainEvent]) -> (Journal, Json) {
        let n = batch.durable_prefix;
        let (child, frame) = self.start("producer", prior, n as usize);
        assert_eq!(
            frame,
            protocol::journal_append(STREAM, batch.epoch, &batch.events)
        );
        assert_ne!(child.0.id(), std::process::id());
        eprintln!(
            "EPOCH_PRODUCER through={n} epoch={} pid={}",
            batch.epoch,
            child.0.id()
        );
        std::fs::File::create_new(self.lane.join(format!("release-{n}"))).unwrap();
        (child, frame)
    }

    fn cut_before_ack(
        &self,
        mut server: Journal,
        mut socket: TcpStream,
        batch: &DurableEpoch,
        retired: &[DomainEvent],
        prior: &[DomainEvent],
    ) -> (Journal, TcpStream) {
        let epoch = batch.epoch;
        let n = batch.durable_prefix as usize;
        let before = prior.len() as u64;
        let mut other = open_session(
            &self.lane,
            socket.peer_addr().unwrap(),
            "retiring-dated-writer",
        );
        checked_head(&mut other, prior);
        checked_head(&mut socket, prior);
        assert_eq!(retired[0].stream_epoch + 1, epoch);
        assert_eq!(retired[0].sequence, before + 1);
        assert_eq!(batch.events[0].payload, retired[0].payload);
        assert_ne!(batch.events[0].event_id, retired[0].event_id);

        let gate = self
            .lane
            .join("journal-state")
            .join(format!("test-epoch-{epoch}-{n}"));
        std::fs::File::create_new(&gate).unwrap();
        let (mut producer, frame) = self.release(batch, prior);
        let mark = gate.with_extension("committed");
        wait_until(&mark);
        self.capture(n);
        assert_eq!(
            std::fs::read_to_string(&mark).unwrap(),
            batch.durable_digest.hex()
        );
        let at_commit = self.read_epochs(n);
        // A stale producer can also observe the new committed head. Even a
        // valid, unoccupied next position with the right predecessor is barred.
        let mut next = self.recover(n).simulate(epoch, n + 1).unwrap();
        assert_eq!(next[0].causal_refs, vec![batch.durable_digest]);
        assert_eq!(next[0].sequence, n as u64 + 1);
        next[0].stream_epoch = epoch - 1;
        next[0].event_id = next[0].compute_event_id();
        stale(&mut other, retired);
        stale(&mut other, &next);
        assert_eq!(self.read_epochs(n), at_commit);
        checked_head(&mut other, &at_commit);
        let pid = server.0.id();
        assert!(producer.0.try_wait().unwrap().is_none());
        assert!(server.0.try_wait().unwrap().is_none());
        server.0.kill().unwrap();
        assert!(!server.0.wait().unwrap().success());
        assert!(producer.0.wait().unwrap().success());
        drop((socket, other, server));
        // Only files created by this isolated fixture. Preserve the original
        // chain and all Journal diagnostics for the replacement listener.
        std::fs::remove_file(&gate).unwrap();
        std::fs::remove_file(self.lane.join("journal-ready.json")).unwrap();
        let (replacement, mut fresh) = connect(&self.lane);
        assert_ne!(replacement.0.id(), pid);
        assert_eq!(self.read_epochs(n), at_commit);
        checked_head(&mut fresh, &at_commit);
        let mut obsolete = open_session(
            &self.lane,
            fresh.peer_addr().unwrap(),
            "retiring-dated-writer",
        );
        stale(&mut obsolete, retired);
        stale(&mut obsolete, &next);
        assert_eq!(at_commit, self.read_epochs(n));
        checked_head(&mut obsolete, &at_commit);
        // Retry exactly the original append, then prove that a changed body
        // at the same durable position cannot replace the accepted event.
        assert_eq!(
            protocol::journal_append(STREAM, epoch, &batch.events),
            frame
        );
        commit(&mut fresh, STREAM, batch, before);
        let mut changed = batch.events[0].clone();
        changed.payload = changed.payload.set("report", Json::str(Digest::ZERO.hex()));
        changed.payload_digest = Digest::of_json(&changed.payload);
        changed.event_id = changed.compute_event_id();
        let conflict = protocol::journal_append(STREAM, epoch, &[changed]);
        assert!(protocol::journal_append_from(&conflict).is_ok());
        write_frame(&mut fresh, &conflict).unwrap();
        assert_eq!(
            read_frame(&mut fresh).unwrap().str_field("code").unwrap(),
            "CONFLICT"
        );
        let ack = protocol::journal_ack_from(&read_frame(&mut fresh).unwrap()).unwrap();
        assert_eq!(ack.durable_prefix, batch.durable_prefix);
        assert_eq!(ack.verified_digest, batch.durable_digest);
        checked_head(&mut fresh, &at_commit);
        assert_eq!(at_commit, self.read_epochs(n));
        eprintln!("EPOCH_FENCE through={n} epoch={epoch} before_ack=true retry=identical stale=4");
        (replacement, fresh)
    }

    fn three_epochs(&self) {
        let (start, end) = replacement::range();
        let split = (start, end) != (0, 21);
        assert!(self.load().is_empty());
        let (mut server, mut socket) = connect(&self.lane);
        let genesis = protocol::message(protocol::JOURNAL_ADOPT_CHAIN)
            .set("stream_id", Json::str(STREAM))
            .set("last_epoch", Json::int(0))
            .set("durable_prefix", Json::int(0))
            .set("durable_digest", Json::str(Digest::ZERO.hex()));
        write_frame(&mut socket, &genesis).unwrap();
        let empty = Pin::from_journal(STREAM, &read_frame(&mut socket).unwrap()).unwrap();
        assert_eq!(empty.admitted_sequence(), 0);
        let mut prior = if start == 0 {
            vec![]
        } else {
            self.import_prefix(&mut server, &mut socket, start)
        };
        let (mut missing, mut disputes) = (0, 0);
        for n in [11, 13, 14, 18, 19, 21]
            .into_iter()
            .filter(|&n| n > start && n <= end)
        {
            let epoch = generation(n);
            let before = prior.len();
            let events = if before == 0 {
                simulate_suffix(&self.request, &packet(&[]), self.witness(&[]), n).unwrap()
            } else {
                checked_head(&mut socket, &prior);
                assert_eq!(prior, self.read_epochs(before));
                self.recover(before).simulate(epoch, n).unwrap()
            };
            let batch = DurableEpoch {
                epoch,
                durable_prefix: n as u64,
                durable_digest: events.last().unwrap().event_id,
                events,
            };
            if matches!(n, 14 | 19) {
                let retired = self.recover(before).simulate(epoch - 1, n).unwrap();
                (server, socket) = self.cut_before_ack(server, socket, &batch, &retired, &prior);
            } else {
                let (mut producer, _) = self.release(&batch, &prior);
                assert!(producer.0.wait().unwrap().success());
                self.capture(n);
            }
            prior.extend(batch.events);
            assert_eq!(self.read_epochs(n), prior);
            if matches!(n, 13 | 18) {
                let counts = self.disputes(n, false);
                missing += counts.0;
                disputes += counts.1;
            }
            let verified = self.recover(n);
            for role in ["audit", "repeat"] {
                let (mut reader, result) = self.start(role, &prior, n);
                assert!(reader.0.wait().unwrap().success());
                assert_eq!(&result, verified.report());
            }
            assert_eq!(self.read_epochs(n), prior);
            eprintln!(
                "EPOCH_AUDIT through={n} epoch={epoch} report={}",
                Digest::of_json(verified.report()).hex()
            );
        }
        drop((socket, server));
        assert_eq!(prior, self.read_epochs(end));
        assert_eq!(
            self.recover(end).report().str_field("status"),
            Ok(if end == 21 { "COMPLETE" } else { "PREFIX" })
        );
        if split {
            assert_eq!((missing, disputes), if end == 21 { (0, 0) } else { (1, 6) });
            eprintln!(
                "LIVE_PG DATED_SPLIT start={start} end={end} missing={missing} disputes={disputes}"
            );
        } else {
            assert_eq!((missing, disputes), (2, 12));
            eprintln!(
                "LIVE_PG DATED_EPOCHS epochs=3 through=21 missing={missing} disputes={disputes}"
            );
        }
    }
}

fn execute(test: &'static str, mode: &str) {
    let (case, doc) = setup(test, mode);
    if let Ok(role) = std::env::var("MYRMEON_DATED_ROLE") {
        if role == "restore" {
            return case.import_client(number("MYRMEON_DATED_THROUGH"), number("MYRMEON_DATED_TO"));
        }
        if role == "producer" {
            return case.producer(number("MYRMEON_DATED_THROUGH"), number("MYRMEON_DATED_TO"));
        }
        assert!(matches!(role.as_str(), "audit" | "repeat"));
        let n = number("MYRMEON_DATED_THROUGH");
        assert_eq!(n, number("MYRMEON_DATED_TO"));
        let result = case.recover(n);
        jsonutil::save_durable(&case.lane.join(format!("{role}-{n}")), result.report()).unwrap();
        return;
    }
    std::fs::create_dir(&case.lane).unwrap();
    jsonutil::save_durable(&case.lane.join("journal.json"), &doc).unwrap();
    case.three_epochs();
}

#[test]
#[ignore = "guarded disposable PG only"]
fn dated_epochs_paper() {
    execute("dated_epochs_paper", "PAPER")
}
#[test]
#[ignore = "guarded disposable PG only"]
fn dated_epochs_backtest() {
    execute("dated_epochs_backtest", "BACKTEST")
}
