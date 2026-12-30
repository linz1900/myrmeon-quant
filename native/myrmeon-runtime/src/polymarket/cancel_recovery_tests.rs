//! Controlled cancellation across the original Gateway and a cold Core.
use super::*;

// Keep the pre-decision Core as the durable prefix but send the real
// authenticated strategy intent. The missing suffix is never replayed.
fn unpublished_strategy_cancel(f: &Fixture) -> CancelIntent {
    use myrmeon_core::{
        core::{cut_ref, proposal_for},
        event::Action,
        ids::{ChannelId, DecisionKey, DecisionSlot, ScopeId, TriggerKey},
        multidomain::{AuthenticatedSession, MultiDomain, StrategyDomainAuthorization},
    };
    let t = f.intent.target();
    let owner = t.strategy_instance.clone();
    let run = f.prefix.config().logical_run.clone();
    let trigger = TriggerKey {
        mode: Mode::LiveControlled,
        logical_run: run.clone(),
        scope: ScopeId::new("pm5").unwrap(),
        schedule_digest: Digest::of(b"pm5"),
        channel: ChannelId::new("book").unwrap(),
        canonical_occurrence_key: "2".into(),
    };
    let key = DecisionKey {
        strategy_id: owner.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(2),
    };
    let cut = cut_ref("pm5", 2, f.prefix.timeline()).unwrap();
    let logical = cut.logical_time.clone();
    let proposal = proposal_for(
        key,
        trigger,
        cut,
        owner.clone(),
        run,
        t.auth_generation,
        0,
        vec![Action::Cancel {
            venue: t.venue.clone(),
            instrument: t.instrument.clone(),
            target: t.logical_order_id,
        }],
    );
    let mut domains = MultiDomain::new("rc5", f.prefix.timeline().clone()).unwrap();
    let domain = domains.install_core_lane(f.prefix.clone()).unwrap();
    domains
        .install_strategy_authorization(&domain, StrategyDomainAuthorization::full(owner.clone()))
        .unwrap();
    let session =
        AuthenticatedSession::new(owner, "rc5-worker", f.intent.account().clone(), t.auth_generation).unwrap();
    let mono = f.clock.now();
    let mut admission = domains
        .admit_authenticated_prices(
            &session,
            &proposal,
            &logical,
            &mono,
            &BTreeMap::new(),
            Some(mono.ticks_ns + 10_000_000_000),
        )
        .unwrap()
        .admission;
    assert_eq!(admission.cancel_intents.len(), 1, "{:?}", admission.receipt.disposition);
    admission.cancel_intents.remove(0)
}

fn wire_cancel(
    f: &Fixture,
    clock: &AuthorityClockHandle,
    name: &str,
    intent: &CancelIntent,
    reply: Step,
    outcome: TransportKind,
) -> Vec<TransportFact> {
    use crate::gateway::{GatewayEvent, GatewayWriter, GatewayWriterConfig, SubmitAttemptOutcome};
    let (tx, rx) = mpsc::channel();
    let config = GatewayWriterConfig::new(
        name,
        Mode::LiveControlled,
        intent.account().as_str(),
        f.venue.endpoint(),
    )
    .with_risk_domain(intent.target().domain.clone())
    .with_authorized_strategies([intent.target().strategy_instance.as_str().to_owned()]);
    let mut writer = GatewayWriter::spawn(
        config,
        f.venue.clone(),
        clock.clone(),
        Box::new(move |event| tx.send(event).unwrap()),
    );
    let mut facts = vec![];
    f.scripted(vec![reply], None, || {
        assert!(matches!(
            writer.submit_cancel(intent.clone(), clock.now().ticks_ns),
            SubmitAttemptOutcome::PendingHandoff
        ));
        writer.shutdown();
        assert_eq!(writer.send_started_count(), 0);
        for expected in [TransportKind::CancelWriterStarted, outcome] {
            let GatewayEvent::Fact(fact) = rx.try_recv().unwrap() else {
                panic!("missing writer fact")
            };
            assert_eq!(fact.kind, expected);
            assert_eq!(fact.attempt_id, intent.attempt());
            assert_eq!(fact.logical_order_id, intent.target().logical_order_id);
            facts.push(fact);
        }
        assert!(rx.try_recv().is_err());
    });
    facts
}

fn exercise(case: &str) {
    use myrmeon_core::{core::ShutdownCut, ids::ScopeId};
    use TransportKind::{CancelHandedOff, CancelPossiblySent, CancelRefused, CancelRefusedOpen};
    let f = Fixture::new(OrderKind::Gtd, true);
    let id = f.intent.target().logical_order_id;
    let held = f.core.ledger().to_state_json();
    let missing = case == "lost_suffix";
    let lost = missing || case == "lost_reply";
    let clean = !missing && case != "unclosed";
    let first = if missing {
        unpublished_strategy_cancel(&f)
    } else {
        f.intent.clone()
    };
    let facts = wire_cancel(
        &f,
        &f.clock,
        "rc5-first",
        &first,
        if lost {
            (DELETE, "", String::new())
        } else {
            (DELETE, OK, f.refusal())
        },
        if lost { CancelPossiblySent } else { CancelRefused },
    );
    let mut core = if missing { f.prefix.clone() } else { f.core.clone() };
    if !missing {
        for fact in facts {
            core.install_transport_fact(&fact, &f.logical, &fact.clock).unwrap();
        }
    }
    if clean {
        let mono = f.clock.now();
        core.stop_for_command("lane", "stop", "maintenance-upgrade-rc5", &f.logical, &mono)
            .unwrap();
        let drained = core.drain_events();
        assert_eq!(drained.last().unwrap().sequence, core.seq());
        core.record_shutdown_boundary(
            &ShutdownCut {
                scope: ScopeId::new("lane").unwrap(),
                writer_instance: Digest::of(b"rc5-first"),
                shutdown_command: "drain".into(),
                stop_command: "stop".into(),
                gateway_facts: 2,
                venue_reports: 2,
                monitor_clients: vec![f.t.client_id.clone()],
                durable_prefix: core.seq(),
                durable_digest: core.last_event_id().unwrap(),
            },
            &f.logical,
            &mono,
        )
        .unwrap();
    }
    core.drain_events();
    core = EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
    let mut steps = vec![order(&f.open), page(vec![matching_trade(&f.t)], "LTE=")];
    if !lost {
        let last = if case == "changed_open" {
            f.open.clone().set("status", Json::str("CANCELED"))
        } else {
            f.open.clone()
        };
        steps.push(order(&last));
    }
    let verified = !lost && case != "changed_open";
    with_receipt(&f, 10_000, "0x5", || {
        f.scripted(steps, None, || {
            let report = f
                .venue
                .client
                .recovery_evidence_report(&core, &MarketCheck::default())
                .unwrap();
            if case == "changed_open" {
                // The last read supersedes the OPEN. A conflicting batch
                // cannot publish an execution or a terminal to the ledger.
                assert_eq!(report.orders.len(), 1);
                assert!(!report.orders[0].is_resolved());
                assert!(report.evidence.trades.is_empty());
                assert!(report.evidence.terminals.is_empty());
            } else {
                assert_eq!(report.evidence.trades.len(), 1, "{case}");
            }
            assert_eq!(
                report.refused_cancel_opens.get(&f.t.client_id).copied(),
                verified.then(|| first.attempt()),
                "{case}"
            );
            crate::recovery::reconcile_fixture_report(&mut core, report, 2);
        });
    });
    assert_eq!(core.cancel_tail_uncertain(&id), !clean, "{case}");
    let clock = AuthorityClockHandle::new("boot-native-open");
    let logical = LogicalTime::new(core.timeline().clone(), clock.utc_now_ns());
    let request = |core: &mut EconomicCore, key: &str, generation: u64, expired: bool| {
        let mono = clock.now();
        let revision = Digest::of_json(&core.order(&id).unwrap().to_state_json());
        core.operator_cancel(
            &first.target().strategy_instance,
            id,
            generation,
            revision,
            key,
            Digest::of(key.as_bytes()),
            mono.ticks_ns + if expired { 0 } else { 10_000_000_000 },
            &logical,
            &mono,
        )
    };
    let generation = core.auth_generation();
    if clean {
        assert!(request(&mut core, "new", generation, false).is_err());
        core.end_personal_maintenance(&logical, &clock.now(), None).unwrap();
    }
    let order = core.order(&id).unwrap();
    assert_eq!(order.cancel_transport == Some(CancelRefusedOpen), verified, "{case}");
    assert_eq!(order.fills.len(), 1);
    assert_eq!(order.remaining_qty(), Cash::parse("6").unwrap());
    assert_eq!(order.fees, Cash::parse("0.01").unwrap());
    assert_eq!(core.ledger().to_state_json(), held);
    assert!(request(&mut core, "new", generation + 1, false).is_err());
    assert!(request(&mut core, "new", generation, true).is_err());
    core.drain_events();
    let mut replay = EconomicCore::from_recovery_image(core.recovery_image().unwrap()).unwrap();
    let next = request(&mut core, "new", generation, false);
    if case == "refused" {
        let next = next.unwrap().1.unwrap();
        assert_ne!(next.attempt(), first.attempt());
        assert_eq!(next.native_order_id(), first.native_order_id());
        assert_eq!(
            next.original_order().unwrap().remaining_qty(),
            Cash::parse("6").unwrap()
        );
        assert!(request(&mut core, "new", generation, false).unwrap().1.is_none());
        let reply = format!(r#"{{"canceled":["{:#x}"],"not_canceled":{{}}}}"#, f.t.order);
        for fact in wire_cancel(&f, &clock, "rc5-second", &next, (DELETE, OK, reply), CancelHandedOff) {
            core.install_transport_fact(&fact, &logical, &fact.clock).unwrap();
        }
    } else {
        assert!(next.is_err(), "{case}");
    }
    assert_eq!(core.ledger().to_state_json(), held);
    let events = core.drain_events();
    replay.replay_events(&events).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), core.semantic_digest());
    let mut restored = EconomicCore::from_recovery_image(core.compact_recovery_image().unwrap()).unwrap();
    assert!(request(&mut restored, "third", generation, false).is_err());
    assert_eq!(restored.ledger().to_state_json(), held);
    println!(
        "RC5 {case} filled=4 remaining=6 fees=0.01 new_deletes={}",
        usize::from(case == "refused")
    );
}

#[test]
fn rc5_verified_refusal_permits_one_new_delete() {
    exercise("refused")
}
#[test]
fn rc5_lost_reply_blocks_new_delete() {
    exercise("lost_reply")
}
#[test]
fn rc5_unpublished_strategy_delete_stays_blocked() {
    exercise("lost_suffix")
}
#[test]
fn rc5_refusal_proof_does_not_cover_an_unclosed_suffix() {
    exercise("unclosed")
}
#[test]
fn rc5_changed_open_blocks_new_delete() {
    exercise("changed_open")
}
