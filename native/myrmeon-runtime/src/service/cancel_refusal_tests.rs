use super::*;
use gateway::{CancelOutcome, GatewayEvent};
use std::sync::atomic::AtomicUsize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    RefusedOpen,
    MissingRead,
    Lost,
    HandedOff,
}

struct Peer {
    reply: Reply,
    attempts: mpsc::Sender<SendAttemptId>,
    reads: Arc<AtomicUsize>,
}

impl VenueTransport for Peer {
    fn endpoint(&self) -> String {
        "controlled-cancel".into()
    }
    fn send_order(&self, _: &Json, _: &mut FirstWrite<'_>) -> std::io::Result<()> {
        panic!("a cancellation must not place an order")
    }

    fn cancel_outcome(
        &self,
        intent: &CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> std::io::Result<CancelOutcome> {
        assert_eq!(intent.native_order_id(), Some(EXIT_CLAIM_HASH));
        first(&mut || {
            self.attempts.send(intent.attempt()).unwrap();
            Ok(1)
        })?;
        match self.reply {
            Reply::HandedOff => Ok(CancelOutcome::HandedOff),
            Reply::Lost => Err(std::io::ErrorKind::UnexpectedEof.into()),
            _ => Ok(CancelOutcome::Refused),
        }
    }

    fn refused_cancel_open(&self, intent: &CancelIntent) -> Option<Qty> {
        assert_eq!(intent.native_order_id(), Some(EXIT_CLAIM_HASH));
        self.reads.fetch_add(1, Ordering::SeqCst);
        (self.reply == Reply::RefusedOpen).then_some(Qty::ZERO)
    }
}

fn current_request(sim: &mut Sim, key: u32) -> Json {
    let view = sim.status();
    let row = &view.get("orders").unwrap().as_array().unwrap()[0];
    command(
        key,
        revised("CANCEL", &view)
            .set("order", row.get("id").unwrap().clone())
            .set("order_revision", row.get("revision").unwrap().clone()),
    )
}

fn exercise(reply: Reply) {
    let mut sim = Sim::new(false);
    let first = command(60, resting_order_with_id(&mut sim, EXIT_CLAIM_HASH));
    let held = sim.rt.core().ledger().to_state_json();
    let (tx, rx) = mpsc::channel();
    let (attempts, sent) = mpsc::channel();
    let reads = Arc::new(AtomicUsize::new(0));
    let rt = &mut sim.rt;
    rt.gateway.shutdown();
    let owner = strategy_of(&rt.config);
    rt.gateway = GatewayWriter::spawn(
        GatewayWriterConfig::new(
            "cancel-proof",
            rt.config.mode,
            rt.config.account.clone(),
            "controlled-cancel",
        )
        .with_risk_domain(rt.risk_domain.clone())
        .with_authorized_strategies([owner.as_str().to_owned()]),
        Arc::new(Peer {
            reply,
            attempts,
            reads: reads.clone(),
        }),
        rt.authority.clone(),
        Box::new(move |event| tx.send(event).unwrap()),
    );
    operator::dispatch(rt, &first).unwrap();
    assert!(sent.try_recv().is_err());
    sim.ack();
    let timeout = Duration::from_secs(5);
    let attempt = sent.recv_timeout(timeout).unwrap();
    let final_kind = match reply {
        Reply::Lost => TransportKind::CancelPossiblySent,
        Reply::HandedOff => TransportKind::CancelHandedOff,
        _ => TransportKind::CancelRefused,
    };
    for expected in [TransportKind::CancelWriterStarted, final_kind] {
        let GatewayEvent::Fact(fact) = rx.recv_timeout(timeout).unwrap() else {
            panic!("expected writer fact")
        };
        assert_eq!(fact.attempt_id, attempt);
        assert_eq!(fact.kind, expected);
        let mono = sim.rt.authority.now();
        let logical = sim.rt.visible_time(&mono, None);
        sim.rt
            .domains
            .route_transport_fact(&fact, &logical, &mono)
            .unwrap();
        flush_core_events(&mut sim.rt);
        sim.ack();
    }
    // Refusal by itself is never enough for a second write.
    let blocked = current_request(&mut sim, 61);
    assert!(operator::dispatch(&mut sim.rt, &blocked).is_err());
    assert_eq!(sim.rt.core().ledger().to_state_json(), held);
    assert!(sent.try_recv().is_err());
    #[cfg(feature = "polymarket-native")]
    {
        // Reconstruct the exact durable cut before the optional OPEN lookup.
        // A complete unrelated or switched result still carries no authority.
        use crate::recovery::{NativeRecoveryReport, RecoveryOrderObservation, RecoveryOrderState};
        let mut restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
        let order = restored.active_orders().next().unwrap();
        let id = order.id;
        let client = order.client_order_id.as_str().to_owned();
        let report = |hash: &str| NativeRecoveryReport {
            orders: vec![RecoveryOrderObservation {
                client_order_id: client.clone(),
                state: RecoveryOrderState::Open,
                venue_order_id: Some(hash.into()),
                native_trade_ids: Vec::new(),
                issue: None,
            }],
            order_coverage_complete: true,
            refused_cancel_opens: BTreeMap::from([(client.clone(), attempt)]),
            ..Default::default()
        };
        let bad = format!("0x{}", "22".repeat(32));
        for supplied in [None, Some(SendAttemptId(Digest::ZERO))] {
            let mut stale = restored.clone();
            let mut row = report(EXIT_CLAIM_HASH);
            row.refused_cancel_opens.clear();
            if let Some(id) = supplied {
                row.refused_cancel_opens.insert(client.clone(), id);
            }
            crate::recovery::reconcile_fixture_report(&mut stale, row, 2);
            assert_eq!(stale.order(&id).unwrap().cancel_transport, Some(final_kind));
        }
        let mut mismatch = restored.clone();
        crate::recovery::reconcile_fixture_report(&mut mismatch, report(&bad), 2);
        assert_eq!(
            mismatch.order(&id).unwrap().cancel_transport,
            Some(final_kind)
        );
        crate::recovery::reconcile_fixture_report(&mut restored, report(EXIT_CLAIM_HASH), 2);
        let wanted = if final_kind == TransportKind::CancelRefused {
            TransportKind::CancelRefusedOpen
        } else {
            final_kind
        };
        assert_eq!(restored.order(&id).unwrap().cancel_transport, Some(wanted));
        assert_eq!(restored.ledger().to_state_json(), held);
        let before = restored.seq();
        crate::recovery::reconcile_fixture_report(&mut restored, report(EXIT_CLAIM_HASH), 3);
        assert_eq!(restored.seq(), before);
        assert_eq!(restored.order(&id).unwrap().cancel_transport, Some(wanted));
    }
    if reply == Reply::RefusedOpen {
        let GatewayEvent::RefusedCancelOpen(proof) = rx.recv_timeout(timeout).unwrap() else {
            panic!("expected independent proof")
        };
        let mono = sim.rt.authority.now();
        let logical = sim.rt.visible_time(&mono, None);
        let mut wrong = proof.clone();
        wrong.cumulative = Qty::parse("1").unwrap();
        assert!(!install_refused_cancel_open(
            &mut sim.rt,
            &wrong,
            &logical,
            &mono
        ));
        assert!(install_refused_cancel_open(
            &mut sim.rt,
            &proof,
            &logical,
            &mono
        ));
        flush_core_events(&mut sim.rt);
        sim.ack();
        assert!(operator::dispatch(&mut sim.rt, &first)
            .unwrap()
            .bool_field("replayed")
            .unwrap());
        assert!(sent.try_recv().is_err());
        let fresh = current_request(&mut sim, 62);
        operator::dispatch(&mut sim.rt, &fresh).unwrap();
        assert!(sent.try_recv().is_err());
        sim.ack();
        assert_ne!(sent.recv_timeout(timeout).unwrap(), attempt);
        assert!(!install_refused_cancel_open(
            &mut sim.rt,
            &proof,
            &logical,
            &mono
        ));
        assert!(operator::dispatch(&mut sim.rt, &fresh)
            .unwrap()
            .bool_field("replayed")
            .unwrap());
    }
    sim.rt.gateway.shutdown();
    assert_eq!(
        reads.load(Ordering::SeqCst),
        match reply {
            Reply::Lost | Reply::HandedOff => 0,
            Reply::MissingRead => 1,
            Reply::RefusedOpen => 2,
        }
    );
    assert!(sent.try_recv().is_err());
    assert_eq!(sim.rt.core().ledger().to_state_json(), held);
}

#[test]
fn rc5_unclean_writer_blocks_fresh_operator_cancel_on_all_native_products() {
    for product in [Product::Spot, Product::Perpetual, Product::PredictionClaim] {
        let mut sim = if product == Product::PredictionClaim {
            let mut sim = Sim::new(false);
            resting_order_with_id(&mut sim, EXIT_CLAIM_HASH);
            sim
        } else {
            let mut sim = Sim::product_fixture(product, false, None, false);
            let mut proposal = binance_limit(&sim.rt, 0, Side::Buy, "1", false);
            if product == Product::Spot {
                let Action::PlaceNative { native_order, .. } = &mut proposal.actions[0] else {
                    unreachable!()
                };
                native_order.order_type = "LIMIT_MAKER".into();
                native_order.time_in_force = None;
            }
            let admitted = admit_exit(&mut sim.rt, &proposal);
            assert_eq!(admitted.receipt.disposition, Disposition::Accepted);
            accept_order(&mut sim.rt, &admitted.submission_refs()[0]);
            flush_core_events(&mut sim.rt);
            sim.ack();
            sim
        };
        let before = sim.status();
        let previous = &before.get("orders").unwrap().as_array().unwrap()[0];
        assert_eq!(previous.bool_field("cancelable"), Ok(true));
        let held = sim.rt.core().ledger().to_state_json();
        let epoch = sim.rt.core().stream_epoch();
        sim.rt.core_mut().set_stream_epoch(epoch + 1);
        let image = sim.rt.core().compact_recovery_image().unwrap();
        *sim.rt.core_mut() = EconomicCore::from_recovery_image(image).unwrap();
        let current = sim.status();
        let row = &current.get("orders").unwrap().as_array().unwrap()[0];
        assert_eq!(row.get("id"), previous.get("id"));
        assert_eq!(row.str_field("cancel_state"), Ok("CANCEL_HISTORY_UNVERIFIED"));
        assert_eq!(row.bool_field("cancelable"), Ok(false));
        let request = current_request(&mut sim, 72);
        let before = sim.rt.core().semantic_digest();
        assert!(matches!(
            operator::dispatch(&mut sim.rt, &request),
            Err(EconError::Unsupported("CANCEL_HISTORY_UNVERIFIED"))
        ));
        assert_eq!(sim.rt.core().semantic_digest(), before);
        assert_eq!(sim.rt.core().ledger().to_state_json(), held);
        assert!(sim.rt.operator_cancel.is_none());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        assert!(sim.cancels.try_recv().is_err());
    }
}

#[test]
fn a10_independent_open_requires_a_new_command_and_journal_ack() {
    exercise(Reply::RefusedOpen);
}

#[test]
fn a10_lost_reply_and_missing_open_never_authorize_a_second_write() {
    for outcome in [Reply::Lost, Reply::MissingRead, Reply::HandedOff] {
        exercise(outcome);
    }
}
