// Offline Service simulation. Only the submission times are injected. ACK
// processing uses the writer's shared contract clock and the real outbox.
use super::*;
use myrmeon_core::capital::{CapitalCommand, CapitalReceipt, CapitalSubmission, GrantExtension};

fn authorized(late: bool) -> (Sim, EconomicCore, GrantExtension) {
    let (mut sim, mut replay, row) = desk_setup(Mode::LiveControlled);
    let rt = &mut sim.rt;
    let now = capital::contract_now_ms(rt);
    let old = if late { now } else { now + 60_000 };
    let grant =
        CapitalCommand::from_json(&row.set("expires_at_ms", Json::int(old as i64))).unwrap();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    rt.core_mut()
        .propose_capital_command(&grant, now - 2, &logical, &mono)
        .unwrap();
    flush_core_events(rt);
    replay.replay_events(&sim.ack_events()).unwrap();
    let core = sim.rt.core();
    let prior = core.capital().confirmed_grant().unwrap();
    let mut requested = prior.clone();
    requested.expires_at_ms = Some(old + 60_000);
    let extension = core
        .review_grant_extension("extend", prior, &requested, now - 1)
        .unwrap()
        .unwrap();
    (sim, replay, extension)
}

fn submit(rt: &mut Runtime, extension: &GrantExtension, now: u64) -> Result<CapitalSubmission> {
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    rt.core_mut().propose_grant_extension(
        extension,
        "private-operator",
        Digest::of(b"test credential revision"),
        now,
        &logical,
        &mono,
    )
}

fn pending(rt: &mut Runtime, extension: &GrantExtension) -> CapitalReceipt {
    let now = capital::contract_now_ms(rt).min(extension.previous_expires_at_ms - 1);
    let CapitalSubmission::Pending(receipt) = submit(rt, extension, now).unwrap() else {
        panic!("new extension requires a matching Journal ACK");
    };
    flush_core_events(rt);
    assert_eq!(rt.core().pending_capital_receipt(), Some(&receipt));
    assert_eq!(
        rt.core().capital().grant().unwrap().expires_at_ms,
        Some(extension.previous_expires_at_ms)
    );
    receipt
}

#[test]
fn expired_review_closes_at_owner_application_without_submitting_an_extension() {
    let (mut sim, mut replay, extension) = authorized(true);
    let now = capital::observe_extension_deadline(&mut sim.rt).unwrap();
    assert!(now >= extension.previous_expires_at_ms);
    assert!(submit(&mut sim.rt, &extension, now).is_err());
    assert!(sim.rt.core().capital().receipt("extend").is_none());
    let events = sim.ack_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload.str_field("schema"),
        Ok("myrmeon-grant-expired/1")
    );
    assert!(events[0].payload.get("unconfirmed_extension").is_none());
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
}

#[test]
fn on_time_extension_requires_exact_durable_cover_and_preserves_stop() {
    for stop in [false, true] {
        let (mut sim, mut replay, extension) = authorized(false);
        let receipt = pending(&mut sim.rt, &extension);
        let JournalWire::Append(frame) = sim.wire.try_recv().unwrap() else {
            panic!()
        };
        let (stream_id, epoch, events) = protocol::journal_append_from(&frame).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_id, receipt.event_id);
        let received = protocol::journal_ack_message(&JournalAck {
            session_id: JOURNAL.into(),
            stream_id,
            epoch,
            received_prefix: receipt.sequence,
            durable_prefix: sim.rt.journal.durable_prefix(),
            verified_digest: sim.rt.journal.durable_digest(),
        });
        handle_journal_ack_frame(&mut sim.rt, &received);
        assert_eq!(sim.rt.journal.received_prefix(), receipt.sequence);
        assert_eq!(sim.rt.core().pending_capital_receipt(), Some(&receipt));
        assert_eq!(
            sim.rt.core().capital().grant().unwrap().expires_at_ms,
            Some(extension.previous_expires_at_ms)
        );
        sim.rt.journal_retry_after = None;
        journal_retry_tick(&mut sim.rt);
        if stop {
            let reply = shutdown_stop(&mut sim.rt, "stop-before-ack", "emergency");
            assert_eq!(reply.bool_field("durable_ack"), Ok(true));
        }
        let durable = sim.ack_events();
        assert_eq!(durable, events);
        replay.replay_events(&durable).unwrap();
        let old = extension.previous_expires_at_ms;
        assert_eq!(replay.capital().grant().unwrap().expires_at_ms, Some(old));
        assert_eq!(sim.rt.core().pending_capital_receipt(), Some(&receipt));
        assert_eq!(sim.rt.core().capital().grant().unwrap().expires_at_ms, Some(old));
        assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
        // A timely observation is decisive. Time spent persisting the proof
        // cannot trigger an old-term closure or a second confirmation cycle.
        capital::retire_expired_desk_workers(&mut sim.rt, old);
        assert!(!sim.rt.core().capital().grant_expired());
        // STOP was queued behind the intent. The next append can cover
        // both STOP and the proof in one ordered prefix.
        let target = sim.rt.core().pending_capital_ack_target().unwrap();
        let confirmed = sim.ack_events();
        let proof = confirmed.last().unwrap();
        assert_eq!(confirmed.len(), if stop { 2 } else { 1 });
        assert_eq!((proof.stream_epoch, proof.sequence, proof.event_id), target);
        assert_eq!(
            proof.payload.str_field("schema"),
            Ok("myrmeon-grant-extension-confirmed/1")
        );
        assert_eq!(
            proof.payload.str_field("extension_event_id").unwrap(),
            receipt.event_id.hex()
        );
        assert!(
            proof
                .payload
                .uint_field::<u64>("authority_time_ms")
                .unwrap()
                < old
        );
        replay.replay_events(&confirmed).unwrap();
        assert!(sim.rt.core().pending_capital_receipt().is_none());
        assert_eq!(
            sim.rt.core().capital().grant().unwrap().expires_at_ms,
            Some(extension.expires_at_ms)
        );
        if stop {
            assert!(sim.rt.stopped && sim.rt.gateway.is_stopped() && sim.rt.core().is_stopped());
            assert!(replay.is_stopped());
        }
        assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
        assert!(sim.wire.try_recv().is_err());
    }
}

#[test]
fn late_ack_without_maintenance_records_the_previous_deadline_separately() {
    let (mut sim, mut replay, extension) = authorized(true);
    let receipt = pending(&mut sim.rt, &extension);
    let durable = sim.ack_events();
    assert_eq!(durable.len(), 1);
    assert_eq!(durable[0].event_id, receipt.event_id);
    assert!(sim.rt.core().pending_capital_receipt().is_none());
    assert!(sim.rt.core().capital().grant_expired());
    assert_eq!(
        sim.rt.core().capital().grant().unwrap().expires_at_ms,
        Some(extension.previous_expires_at_ms)
    );
    assert_eq!(sim.rt.journal.durable_prefix(), receipt.sequence);
    assert_eq!(sim.rt.journal.produced_prefix(), receipt.sequence + 1);
    assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
    replay.replay_events(&durable).unwrap();
    assert_eq!(
        replay.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(extension.previous_expires_at_ms)
    );
    let closed = sim.ack_events();
    assert_eq!(closed.len(), 1);
    let event = &closed[0];
    assert_eq!(event.sequence, receipt.sequence + 1);
    assert_eq!(
        event.payload.str_field("schema"),
        Ok("myrmeon-grant-expired/1")
    );
    assert_eq!(
        event.payload.str_field("unconfirmed_extension"),
        Ok("extend")
    );
    assert_eq!(
        event.payload.str_field("extension_event_id").unwrap(),
        receipt.event_id.hex()
    );
    assert_eq!(
        event.payload.uint_field::<u64>("expires_at_ms"),
        Ok(extension.previous_expires_at_ms)
    );
    assert!(
        event
            .payload
            .uint_field::<u64>("authority_time_ms")
            .unwrap()
            >= extension.previous_expires_at_ms
    );
    assert_desk_projection(&sim.rt, "DURABLE");
    replay.replay_events(&closed).unwrap();
    assert!(replay.capital().grant_expired());
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn observed_boundary_survives_rollback_and_a_full_outbox_before_ack() {
    let (mut sim, mut replay, extension) = authorized(false);
    let receipt = pending(&mut sim.rt, &extension);
    let old = extension.previous_expires_at_ms;
    let outbox = std::mem::replace(&mut sim.rt.journal, JournalOutbox::new("fixture", 1));
    sim.rt.journal = outbox.with_max_retained(1);
    assert!(journal_admission_blocked(&sim.rt));
    capital::retire_expired_desk_workers(&mut sim.rt, old - 1);
    assert!(!sim.rt.core().capital().grant_expired());
    capital::retire_expired_desk_workers(&mut sim.rt, old);
    assert!(sim.rt.core().capital().grant_expired());
    assert_eq!(sim.rt.core().pending_capital_receipt(), Some(&receipt));
    assert_eq!(sim.rt.journal_deferred.len(), 1);
    assert_eq!(sim.rt.journal.produced_prefix(), receipt.sequence);
    // Simulate a correction before the next owner pass. The ACK handler
    // samples the earlier time itself and must still retain the closure.
    capital::retire_expired_desk_workers(&mut sim.rt, old - 1);
    assert!(capital::contract_now_ms(&sim.rt) < old);
    replay.replay_events(&sim.ack_events()).unwrap();
    assert!(sim.rt.core().capital().confirmed_grant().is_none());
    assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
    journal_retry_tick(&mut sim.rt);
    let closed = sim.ack_events();
    assert_eq!(closed.len(), 1);
    assert_eq!(
        closed[0].payload.uint_field::<u64>("authority_time_ms"),
        Ok(old)
    );
    replay.replay_events(&closed).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    assert_desk_projection(&sim.rt, "DURABLE");
    assert!(sim.rt.journal_deferred.is_empty());
    assert_eq!(sim.rt.journal.durable_prefix(), receipt.sequence + 1);
    assert!(sim.wire.try_recv().is_err());
}

// A slow proof cannot revive a generation after both deadlines have passed.
#[test]
fn a_second_expiry_while_confirmation_is_in_flight_stays_closed() {
    let (mut sim, mut replay, extension) = authorized(false);
    let receipt = pending(&mut sim.rt, &extension);
    replay.replay_events(&sim.ack_events()).unwrap();
    assert_eq!(sim.rt.core().pending_capital_receipt(), Some(&receipt));
    assert_eq!(
        sim.rt.core().grant_expiry_deadline_ms(),
        Some(extension.expires_at_ms)
    );
    capital::retire_expired_desk_workers(&mut sim.rt, extension.expires_at_ms);
    assert!(sim.rt.core().capital().grant_expired());
    assert_eq!(
        sim.rt.core().capital().grant().unwrap().expires_at_ms,
        Some(extension.expires_at_ms)
    );
    let proof = sim.ack_events();
    assert_eq!(proof.len(), 1);
    assert_eq!(
        proof[0].payload.str_field("schema"),
        Ok("myrmeon-grant-extension-confirmed/1")
    );
    replay.replay_events(&proof).unwrap();
    assert!(sim.rt.core().pending_capital_receipt().is_none());
    assert!(sim.rt.core().capital().confirmed_grant().is_none());
    let closed = sim.ack_events();
    assert_eq!(closed.len(), 1);
    assert_eq!(
        closed[0].payload.str_field("schema"),
        Ok("myrmeon-grant-expired/1")
    );
    assert!(closed[0].payload.get("unconfirmed_extension").is_none());
    assert_eq!(
        closed[0].payload.uint_field::<u64>("expires_at_ms"),
        Ok(extension.expires_at_ms)
    );
    replay.replay_events(&closed).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    assert!(replay.capital().grant_expired());
    assert!(sim.wire.try_recv().is_err());
}
