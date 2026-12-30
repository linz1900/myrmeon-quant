//! Test-only cash handoff. A separate process owns the original commitments.
//! A restored simulator can install a response but may never resubmit its IOC.
use super::*;
use crate::gateway::{
    FirstWrite, GatewayEvent, GatewayWriter, GatewayWriterConfig, PaperReview, PaperStopAnchor,
    SharedPaperRelease, StopTarget, VenueTransport,
};
use crate::local_depth::placement::{classify, commitment, Origin};
use myrmeon_core::time::AuthorityClockHandle;
use std::{
    collections::BTreeMap,
    sync::{mpsc, Arc},
};

#[cfg(feature = "paper-fee-fixtures")]
#[path = "cash_late.rs"]
mod late;

fn pin(value: &Json) -> Json {
    Json::str(Digest::of_json(value).hex())
}
fn journal(run: &Run<'_>) -> Json {
    Json::array(run.journal.iter().map(DomainEvent::to_json).collect())
}

fn evidence(root: &Path, name: &str, value: &Json) -> Result<()> {
    let path = root.join(name);
    assert!(!path.try_exists().unwrap());
    jsonutil::save_durable(&path, value)?;
    Ok(())
}

// Seal the sibling snapshot or stopped Worker file outside the new installation.
fn anchor(root: &Path, owner: &str, file: &str) -> Result<PaperStopAnchor> {
    let checkpoint = root.join(file);
    let bytes = fs::read(&checkpoint).unwrap();
    let proof = jsonutil::load(&root.join(format!("{owner}-stop.json")))?;
    assert_eq!(proof.str_field("strategy_instance")?, owner);
    assert_eq!(
        proof.str_field("checkpoint_file_digest")?,
        Digest::of(&bytes).hex()
    );
    assert_eq!(proof.int_field("checkpoint_file_size")?, bytes.len() as i64);
    PaperStopAnchor::new(root.join(format!("{owner}-stop.json")), checkpoint, &proof)
}

struct Pipe(mpsc::SyncSender<Vec<u8>>);
impl VenueTransport for Pipe {
    fn endpoint(&self) -> String {
        "local-managed-cash".into()
    }
    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()> {
        let bytes = message.canonical_bytes();
        first(&mut || {
            self.0
                .try_send(bytes.clone())
                .map_err(|_| std::io::ErrorKind::WouldBlock)?;
            Ok(bytes.len())
        })?;
        Ok(())
    }
}

struct Lane {
    writer: GatewayWriter,
    facts: mpsc::Receiver<GatewayEvent>,
    frames: mpsc::Receiver<Vec<u8>>,
}

fn authorize(root: &Path, run: &mut Run<'_>, capture: &Json) -> Result<Lane> {
    let a = &run.actors[0].manifest.strategy_id;
    let b = &run.actors[1].manifest.strategy_id;
    let reviews = root.join("reviews.json");
    let doc = jsonutil::load(&reviews)?;
    let read = |key, scope, action| crate::service::cash_fixture_review(&doc, key, scope, action);
    let deploy = read("initial", "deploy", "submit_strategy_plan")?;
    let worker = read("worker", "resume", "resume_paused_strategy")?;
    let gateway = read("writer", "gateway", "resume_shared_paper_strategy")?;
    assert_eq!(deploy.get("digest"), capture.get("request"));
    let expiry = worker.int_field("expires_at_ns")?;
    assert!(expiry <= deploy.int_field("expires_at_ns")?);
    assert_eq!(gateway.int_field("expires_at_ns")?, expiry);
    let binding = pin(&Json::object()
        .set("capture", pin(capture))
        .set("after", pin(&journal(run)))
        .set("generation", Json::int(2))
        .set(
            "lane",
            Json::str(root.file_name().unwrap().to_str().unwrap()),
        ));
    for row in [&worker, &gateway] {
        assert_eq!(row.get("digest"), Some(&binding));
    }
    let worker = Digest::of_json(&worker);
    let proof = SharedPaperRelease {
        first_sessions: Default::default(),
        approval: Digest::of_json(&gateway),
        sibling_stops: BTreeMap::from([("b".into(), "sibling".into())]),
        review: Arc::new(PaperReview::Files {
            approvals: reviews,
            stop: root.join("STOP"),
            deployment: Digest::of_json(&deploy),
            predecessor: None,
            anchors: BTreeMap::from([
                ("a".into(), anchor(root, "a", "private-state.json")?),
                ("b".into(), anchor(root, "b", "sibling.json")?),
            ]),
        }),
    };
    let (tx, frames) = mpsc::sync_channel(1);
    let (events, facts) = mpsc::channel();
    let mut cfg = GatewayWriterConfig::new(
        "replacement",
        Mode::Paper,
        run.core.config().descriptor.account.as_str(),
        "local-managed-cash",
    );
    cfg.initial_stopped = true;
    let writer = GatewayWriter::spawn(
        cfg,
        Arc::new(Pipe(tx)),
        AuthorityClockHandle::new("local"),
        Box::new(move |e| {
            let _ = events.send(e);
        }),
    );
    for (owner, cmd, reason) in [
        (a, "paused", "EXPLICIT_PAPER_PAUSE"),
        (b, "sibling", "USER_STOP"),
    ] {
        writer
            .stop_with_authority(
                StopTarget::strategy(owner),
                &writer.authority(cmd),
                &format!("DURABLE_REVOCATION:{reason}"),
            )
            .unwrap();
    }
    writer.bind_strategy_lease(a, worker, expiry);
    assert!(!writer.release_paper_pause(a, "prior", 1, 2, worker, Some(&proof)));
    assert!(!writer.release_paper_pause(a, "paused", 1, 2, worker, None));
    // One persistent claim per disposable installation, before starting a new owner.
    std::fs::File::create_new(root.join("claimed"))
        .unwrap()
        .sync_all()
        .unwrap();
    assert!(writer.release_paper_pause(a, "paused", 1, 2, worker, Some(&proof)));
    assert!(!writer.release_paper_pause(a, "paused", 1, 2, worker, Some(&proof)));
    assert!(writer.is_strategy_stopped(b) && writer.shared_paper_active(a, worker, proof.approval));
    run.core.set_auth_generation(2);
    Ok(Lane {
        writer,
        facts,
        frames,
    })
}

impl Lane {
    fn write(
        &self,
        run: &mut Run<'_>,
        order: &ApprovedOrderRef,
        now: &LogicalTime,
        revoked: bool,
    ) -> Result<bool> {
        assert_eq!(order.auth_generation, 2);
        assert!(self.writer.submit(order.clone(), 0));
        let attempt = SendAttemptId::derive(order.logical_order_id, 2, 0);
        let mut fact = |kind| -> Result<()> {
            let GatewayEvent::Fact(f) = self.facts.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("no cash transport fact")
            };
            assert_eq!(f.kind, kind);
            assert_eq!(f.logical_order_id, order.logical_order_id);
            assert_eq!(f.attempt_id, attempt);
            run.core.install_transport_fact(&f, now, &f.clock)?;
            run.journal.extend(run.core.drain_events());
            Ok(())
        };
        if revoked {
            fact(TransportKind::ProvenNotSent)?;
            assert!(self.frames.try_recv().is_err());
            assert_eq!(
                self.writer.failed_paper_review().as_ref(),
                Some(&order.strategy_instance)
            );
            return Ok(false);
        }
        fact(TransportKind::WriterStarted)?;
        fact(TransportKind::HandedOff)?;
        let frame = self.frames.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            frame,
            wire::approved_venue_order(order, &attempt.hex()).canonical_bytes()
        );
        assert!(self.writer.shared_paper_wrote(&order.strategy_instance));
        Ok(true)
    }
}

fn submit(
    run: &mut Run<'_>,
    order: &ApprovedOrderRef,
    now: &LogicalTime,
) -> Result<Vec<VenueReport>> {
    run.venue.submit_ioc(
        &order.client_order_id,
        order.side,
        order.price,
        order.qty,
        now.clone(),
    )
}

fn prefix(
    root: &Path,
    request: &Json,
    run: &mut Run<'_>,
    source: &mut LocalDepth,
    clock: &VirtualClock,
    mut peer: Option<Peer>,
    retained: Option<&Json>,
    stop: bool,
) -> Result<Option<Peer>> {
    #[cfg(feature = "paper-fee-fixtures")]
    let mut pending = None;
    let mut proposals = Vec::new();
    let mut placements = Vec::new();
    for n in 1..=2 {
        let (row, cut) = run.advance(source, clock)?;
        let original = retained.map(|c| &array(c, "proposals").unwrap()[n - 1]);
        let (receipt, raw) = decision(peer.as_mut(), original, run, &row, &cut, clock)?;
        proposals.push(raw);
        if let Some(live) = peer.as_mut() {
            send(&mut live.socket, &wire::receipt_message(&receipt));
        }
        assert_eq!(receipt.order_refs.len(), 1);
        let now = &row.logical_time;
        for i in 0..if n == 1 { 2 } else { 1 } {
            // Only the first book reaches the sibling. Freeze that book afterwards.
            let order = if i == 0 {
                receipt.order_refs[0].clone()
            } else {
                run.decide(1, &row, &cut, clock)?.order_refs[0].clone()
            };
            run.transport(&order, now)?;
            let reports = if let Some(capture) = retained {
                let row = &array(capture, "placements")?[placements.len()];
                assert_eq!(row.get("order"), Some(&order.to_json()));
                let reports = array(row, "reports")?
                    .iter()
                    .map(VenueReport::from_json)
                    .collect::<Result<Vec<_>>>()?;
                let proof = Digest::parse_hex(row.str_field("commitment")?)?;
                let origin = classify(
                    Some(proof),
                    &run.core,
                    run.terms,
                    &order,
                    &reports,
                    reports.get(1..).unwrap_or_default(),
                );
                if origin != Origin::Matched {
                    return Err(mismatch("local receipt not attributable"));
                }
                history::restore_response(&mut run.venue, &order, &reports, now)?;
                reports
            } else {
                submit(run, &order, now)?
            };
            let proof = commitment(&run.core, run.terms, &order, &reports).unwrap();
            placements.push(
                Json::object()
                    .set("order", order.to_json())
                    .set(
                        "reports",
                        Json::array(reports.iter().map(VenueReport::to_json).collect()),
                    )
                    .set("commitment", Json::str(proof.hex())),
            );
            if n == 2 {
                assert_eq!(reports.len(), 3);
                let capture = Json::object()
                    .set("request", pin(request))
                    .set("placements", Json::array(placements.clone()))
                    .set("journal", journal(run))
                    .set("proposals", Json::array(proposals.clone()));
                if let Some(c) = retained {
                    for key in ["journal", "placements", "request", "proposals"] {
                        assert_eq!(c.get(key), capture.get(key));
                    }
                } else if stop {
                    let ack = peer.take().unwrap().stop(run);
                    let sibling =
                        Json::parse(std::str::from_utf8(&run.actors[1].state.to_bytes()).unwrap())?;
                    evidence(root, "sibling.json", &sibling)?;
                    evidence(
                        root,
                        "source.json",
                        &capture.set("ack", ack).set("sibling", pin(&sibling)),
                    )?;
                    return Ok(None);
                }
            }
            #[cfg(feature = "paper-fee-fixtures")]
            if i == 1 && root.join("late-wallet.json").try_exists().unwrap() {
                pending = Some(late::stage(run, &order, &reports, now)?);
                continue;
            }
            run.settle(&order, &reports, now, None)?;
        }
        #[cfg(feature = "paper-fee-fixtures")]
        if pending.is_some() {
            if n == 2 {
                late::settle(root, run, pending.take().unwrap(), now)?;
            }
            continue;
        }
        run.balanced()?;
    }
    Ok(peer)
}

fn execute(
    root: &Path,
    bin: &Path,
    request: &Json,
    phase: &str,
    mut run: Run<'_>,
    mut source: LocalDepth,
) -> Result<()> {
    assert_eq!(run.mode, Mode::Paper);
    let opening = run.core.clone();
    let clock = VirtualClock::new(run.core.timeline().clone(), 0);
    let live = matches!(phase, "source" | "reference");
    let retained = if live {
        None
    } else {
        let capture = jsonutil::load(&root.join("source.json"))?;
        assert_eq!(
            pin(&capture),
            Json::str(std::env::var("MYRMEON_CAPTURE_PIN").unwrap())
        );
        Some(capture)
    };
    let worker = if live {
        Peer::open(root, bin, request, &run, None, false)
    } else {
        None
    };
    let mut peer = prefix(
        root,
        request,
        &mut run,
        &mut source,
        &clock,
        worker,
        retained.as_ref(),
        phase == "source",
    )?;
    if phase == "source" {
        return Ok(());
    }
    assert_eq!(
        opening.replay_owned_batch(&run.journal)?.recovery_image()?,
        run.core.recovery_image()?
    );
    let mut lane = None;
    let active = if let Some(capture) = &retained {
        let ack = field(capture, "ack")?;
        let file = root.join("private-state.json");
        worker_checkpoint::verify_committed_file(&file, ack)?;
        let sibling = jsonutil::load(&root.join("sibling.json"))?;
        assert_eq!(capture.get("sibling"), Some(&pin(&sibling)));
        assert_eq!(
            sibling,
            Json::parse(std::str::from_utf8(&run.actors[1].state.to_bytes()).unwrap())?
        );
        if phase == "inspect" {
            evidence(root, "settled.json", &run.report(0)?)?;
            return Ok(());
        }
        assert_eq!(jsonutil::load(&root.join("settled.json"))?, run.report(0)?);
        lane = Some(authorize(root, &mut run, capture)?);
        let active = root.join("replacement");
        fs::create_dir(&active).unwrap();
        fs::copy(file, active.join("private-state.json")).unwrap();
        assert!(Peer::open(&active, bin, request, &run, Some(ack), true).is_none());
        peer = Peer::open(&active, bin, request, &run, Some(ack), false);
        active
    } else {
        root.to_owned()
    };
    let mut peer = peer.unwrap();
    let revoked = phase == "withdraw";
    for n in 3..=4 {
        let (row, cut) = run.advance(&mut source, &clock)?;
        let (receipt, _) = decision(Some(&mut peer), None, &mut run, &row, &cut, &clock)?;
        send(&mut peer.socket, &wire::receipt_message(&receipt));
        assert_eq!(receipt.order_refs.len(), usize::from(n == 4));
        if n == 3 {
            assert!(matches!(receipt.disposition, Disposition::Accepted));
            evidence(&active, "hold.json", &run.report(0)?)?;
            if revoked {
                let path = root.join("reviews.json");
                let doc = jsonutil::load(&path)?;
                let rows = array(&doc, "approvals")?[..2].to_vec();
                jsonutil::save_durable(&path, &doc.set("approvals", Json::array(rows)))?;
            }
        }
        for order in &receipt.order_refs {
            let now = &row.logical_time;
            if let Some(fence) = &lane {
                if !fence.write(&mut run, order, now, revoked)? {
                    continue;
                }
            } else {
                run.transport(order, now)?;
            }
            let reports = submit(&mut run, order, now)?;
            run.settle(order, &reports, now, None)?;
        }
        run.balanced()?;
    }
    let ack = peer.stop(&run);
    evidence(&active, "final-ack.json", &ack)?;
    let sends = if live { 4 } else { usize::from(!revoked) };
    evidence(&active, "result.json", &run.report(sends)?)?;
    eprintln!(
        "MANAGED_CASH phase={phase} sends={sends} trades={} events={}",
        run.venue.trades.len(),
        run.journal.len()
    );
    Ok(())
}

#[test]
#[ignore = "isolated check_cash_handoff.py processes only"]
fn cash_owner() {
    let work = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../plans/2.5.0/work")
        .canonicalize()
        .unwrap();
    let lane = std::env::var("MYRMEON_CASH_CASE").unwrap();
    assert!(lane.len() == 32 && lane.bytes().all(|b| b.is_ascii_hexdigit()));
    let root = work.join("cash-handoff").join(&lane);
    assert_eq!(root.canonicalize().unwrap(), root);
    let phase = std::env::var("MYRMEON_CASH_PHASE").unwrap();
    assert!(matches!(
        phase.as_str(),
        "reference" | "source" | "inspect" | "resume" | "withdraw" | "dispute"
    ));
    let request = jsonutil::load(&root.join("request.json")).unwrap();
    let digest = Digest::of_json(&request);
    assert!(matches!(
        digest.hex().as_str(),
        "a3a1c006c5c1c47049a3be08a8f3badfce50c2d4b8959de675983a93439e76f3"
            | "c5173ac3ce20aaaf28ff925d6e9cc7fb4f133a97e8c1bef02d6d892477ccccc5"
            | "2d8a8f6b20e51f36f65d2d53ed0106e441866d6605744e900d616a89dc6e71e9"
            | "3f2256a1ac7f098d8e6af32f7bf3fe1e0c166be73921d3b6a07b9e27d7c5b020"
    ));
    let bin = work.join("r4-late-manual/controlled-01/myrmeon-strategy-worker.exe");
    let result = Contract::read(&request, digest)
        .unwrap()
        .open(|run, source| execute(&root, &bin, &request, &phase, run, source));
    if phase == "dispute" {
        assert!(matches!(
            result,
            Err(EconError::Conflict {
                what: "local receipt not attributable"
            })
        ));
        assert!(!root.join("claimed").exists() && !root.join("replacement").exists());
    } else {
        result.unwrap();
    }
}
