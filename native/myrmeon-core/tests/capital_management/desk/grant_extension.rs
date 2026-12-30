//! Offline owner and journal coverage for G1, G2 and G5.
use super::*;
use myrmeon_core::{capital::GrantExtension, EconError};

fn generation_three() -> (Fixture, Json) {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    for generation in 1..=3 {
        committed(
            &mut f,
            desk_grant("2000", "2000", true)
                .set("command_id", Json::str(format!("authorize-{generation}")))
                .set("grant_generation", Json::int(generation)),
        );
    }
    for owner in ["A", "B"] {
        committed(
            &mut f,
            allocate(&format!("allocate-{owner}"), owner, "800", "main-task")
                .set("grant_generation", Json::int(3)),
        );
        committed(
            &mut f,
            activate(&format!("run-{owner}"), owner, 1, None).set("grant_generation", Json::int(3)),
        );
    }
    (f, opening)
}

fn review(f: &Fixture, id: &str, deadline: u64) -> GrantExtension {
    let grant = f.core.capital().confirmed_grant().unwrap();
    let mut requested = grant.clone();
    requested.expires_at_ms = Some(deadline);
    f.core
        .review_grant_extension(id, grant, &requested, 101)
        .unwrap()
        .unwrap()
}

fn extend(
    f: &mut Fixture,
    command: &GrantExtension,
    now_ms: u64,
) -> myrmeon_core::Result<CapitalSubmission> {
    f.core.propose_grant_extension(
        command,
        "private-operator",
        Digest::of(b"verified fixture credential revision"),
        now_ms,
        &f.logical,
        &f.mono,
    )
}

fn propose(f: &mut Fixture, command: &GrantExtension) -> CapitalReceipt {
    let CapitalSubmission::Pending(receipt) = extend(f, command, 103).unwrap() else {
        panic!()
    };
    receipt
}

fn ack_intent(f: &mut Fixture, receipt: &CapitalReceipt, now_ms: u64) -> Option<CapitalReceipt> {
    f.core
        .ack_grant_extension_intent(
            receipt.epoch,
            receipt.sequence,
            receipt.event_id,
            now_ms,
            &f.logical,
            &f.mono,
        )
        .unwrap()
}

fn ack_proof(core: &mut EconomicCore, receipt: &CapitalReceipt) {
    let (epoch, sequence, id) = core.pending_capital_ack_target().unwrap();
    assert_eq!(epoch, receipt.epoch);
    assert!(sequence > receipt.sequence);
    assert_ne!(id, receipt.event_id);
    assert_eq!(
        core.ack_capital_command(epoch, sequence, id)
            .unwrap()
            .as_ref(),
        Some(receipt)
    );
    assert_eq!(core.pending_capital_ack_target(), None);
}

fn reseal(event: &mut DomainEvent) {
    event.payload_digest = Digest::of_json(&event.payload);
    event.event_id = event.compute_event_id();
}

fn legacy_payload(payload: Json, schema: &str) -> Json {
    let Json::Object(mut fields) = payload else {
        panic!()
    };
    fields.remove("confirmation_schema");
    Json::Object(fields).set("schema", Json::str(schema))
}

#[test]
fn unchanged_and_extension_keep_both_running_and_bind_the_original_review() {
    let (mut f, opening) = generation_three();
    let before = f.core.to_state_json();
    let count = f.core.pending_event_count();
    let grant = f.core.capital().confirmed_grant().unwrap();
    assert!(f
        .core
        .review_grant_extension("same", grant, grant, 101)
        .unwrap()
        .is_none());
    let mut changed = grant.clone();
    changed.principal_limit = Some(cash("3000"));
    changed.expires_at_ms = Some(1001);
    assert!(f
        .core
        .review_grant_extension("other", grant, &changed, 101)
        .is_err());
    assert_eq!(f.core.to_state_json(), before);
    assert_eq!(f.core.pending_event_count(), count);

    let first = review(&f, "plus-one", 1001);
    let other = review(&f, "competing", 2000);
    assert!(CapitalCommand::from_json(&first.to_json()).is_err());
    let revision = f.core.financial_revision();
    spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
    assert!(f.core.financial_revision() > revision);
    let current = f.core.capital().to_json();
    let count = f.core.pending_event_count();
    let before_post = f.core.financial_revision();
    let receipt = propose(&mut f, &first);
    let after_post = f.core.financial_revision();
    assert_eq!(after_post, before_post + 1);
    assert_eq!(
        receipt
            .effect
            .uint_field::<u64>("financial_revision_before"),
        Ok(before_post)
    );
    assert_eq!(
        receipt.effect.uint_field::<u64>("financial_revision_after"),
        Ok(after_post)
    );
    assert_eq!(
        extend(&mut f, &first, 104).unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    assert!(extend(&mut f, &other, 104).is_err());
    let mut conflict = first.clone();
    conflict.expires_at_ms += 1;
    assert!(matches!(
        extend(&mut f, &conflict, 104),
        Err(EconError::DuplicateConflict { .. })
    ));
    assert_eq!(f.core.pending_event_count(), count + 1);
    assert_eq!(f.core.financial_revision(), after_post);
    for (epoch, sequence, id) in [
        (receipt.epoch + 1, receipt.sequence, receipt.event_id),
        (receipt.epoch, receipt.sequence + 1, receipt.event_id),
        (receipt.epoch, receipt.sequence, Digest::of(b"wrong")),
    ] {
        assert!(f.core.ack_capital_command(epoch, sequence, id).is_err());
        assert!(f
            .core
            .ack_grant_extension_intent(epoch, sequence, id, 104, &f.logical, &f.mono,)
            .is_err());
        assert_eq!(
            f.core.capital().confirmed_grant().unwrap().expires_at_ms,
            Some(1000)
        );
    }
    for book in ["A", "B"] {
        assert!(f
            .core
            .capital()
            .active_contract(&strategy(book), 104)
            .is_some());
    }
    let mut pending = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(pending.recovery_image().is_err());
    assert!(pending.compact_recovery_image().is_err());
    assert_eq!(
        pending.pending_capital_ack_target(),
        Some((receipt.epoch, receipt.sequence, receipt.event_id))
    );
    assert!(pending
        .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
        .is_err());
    assert!(pending
        .ack_grant_extension_intent(
            receipt.epoch,
            receipt.sequence,
            receipt.event_id,
            104,
            &f.logical,
            &f.mono,
        )
        .unwrap()
        .is_none());
    assert!(ack_intent(&mut f, &receipt, 104).is_none());
    assert_eq!(pending.to_state_json(), f.core.to_state_json());
    assert_eq!(f.core.pending_capital_receipt(), Some(&receipt));
    assert_eq!(
        f.core.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(1000)
    );
    assert_eq!(f.core.grant_expiry_deadline_ms(), Some(1001));
    assert_eq!(
        extend(&mut f, &first, 105).unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    assert!(f
        .core
        .ack_grant_extension_intent(
            receipt.epoch,
            receipt.sequence,
            receipt.event_id,
            105,
            &f.logical,
            &f.mono,
        )
        .is_err());
    assert!(f
        .core
        .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
        .is_err());
    let mut pending = EconomicCore::from_state_json(&pending.to_state_json()).unwrap();
    assert!(pending.recovery_image().is_err());
    assert!(pending.compact_recovery_image().is_err());
    ack_proof(&mut pending, &receipt);
    ack_proof(&mut f.core, &receipt);
    assert_eq!(pending.to_state_json(), f.core.to_state_json());
    assert_eq!(
        extend(&mut f, &first, 105).unwrap(),
        CapitalSubmission::Durable(receipt.clone())
    );
    assert_eq!(f.core.financial_revision(), after_post);
    assert!(extend(&mut f, &other, 105).is_err());
    let next = review(&f, "plus-day", 1001 + 86_400_000);
    let next_receipt = propose(&mut f, &next);
    assert!(ack_intent(&mut f, &next_receipt, 105).is_none());
    ack_proof(&mut f.core, &next_receipt);
    assert_eq!(
        extend(&mut f, &first, 106).unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    assert_eq!(f.core.financial_revision(), after_post + 1);
    assert_eq!(f.core.pending_event_count(), count + 4);
    let mut expected = current;
    let grant = expected
        .get("grant")
        .unwrap()
        .clone()
        .set("expires_at_ms", Json::int(1001 + 86_400_000));
    expected = expected.set("grant", grant);
    assert_eq!(f.core.capital().to_json(), expected);
    assert_eq!(free(&f, "desk-tickets"), cash("8400"));
    assert_eq!(free(&f, "B"), cash("800"));
    for book in ["A", "B"] {
        let owner = strategy(book);
        assert_eq!(
            f.core
                .capital()
                .active_contract(&owner, 499)
                .unwrap()
                .expires_at_ms,
            500
        );
        assert!(f.core.capital().active_contract(&owner, 500).is_none());
    }
    replay(&mut f, &opening);
}

#[test]
fn stale_terms_clock_authority_and_revocation_never_post() {
    let (mut f, opening) = generation_three();
    let command = review(&f, "extend", 3000);
    let before = f.core.to_state_json();
    let changes: [fn(&mut GrantExtension); 8] = [
        |c| c.grant.generation += 1,
        |c| c.grant.grant_id = "wrong".into(),
        |c| c.auth_generation += 1,
        |c| c.reviewed_grant_digest = Digest::of(b"other"),
        |c| c.previous_expires_at_ms -= 1,
        |c| c.expires_at_ms = 1000,
        |c| c.expires_at_ms = 999,
        |c| c.expires_at_ms = u64::MAX,
    ];
    for change in changes {
        let mut invalid = command.clone();
        change(&mut invalid);
        assert!(extend(&mut f, &invalid, 102).is_err());
    }
    assert!(extend(&mut f, &command, 1000).is_err());
    assert!(extend(&mut f, &command, u64::MAX).is_err());
    assert!(f
        .core
        .propose_grant_extension(
            &command,
            "private-operator",
            Digest::of(b"rotated"),
            102,
            &f.logical,
            &f.mono
        )
        .is_err());
    assert!(f
        .core
        .propose_grant_extension(
            &command,
            "other",
            Digest::of(b"verified fixture credential revision"),
            102,
            &f.logical,
            &f.mono
        )
        .is_err());
    assert_eq!(f.core.to_state_json(), before);
    committed(
        &mut f,
        super::command("revoke", "REVOKE").set("grant_generation", Json::int(3)),
    );
    assert!(extend(&mut f, &command, 103).is_err());
    assert!(f.core.capital().grant().unwrap().revoked);
    replay(&mut f, &opening);
}

#[test]
fn old_deadlines_close_during_ack_wait_and_survive_clock_rollback() {
    let (mut f, opening) = generation_three();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    assert!(f
        .core
        .observe_desk_expiry(&strategy("A"), 500, &f.logical, &f.mono)
        .unwrap());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 120)
        .is_none());
    assert!(!f
        .core
        .observe_grant_expiry(999, &f.logical, &f.mono)
        .unwrap());
    assert!(f
        .core
        .observe_grant_expiry(1000, &f.logical, &f.mono)
        .unwrap());
    assert!(!f
        .core
        .observe_grant_expiry(1001, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(ack_intent(&mut f, &receipt, 120), Some(receipt));
    assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(1000));
    assert!(f.core.capital().confirmed_grant().is_none());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("B"), 120)
        .is_none());
    let mut retry = command;
    retry.command_id = "later".into();
    assert!(extend(&mut f, &retry, 120).is_err());
    replay(&mut f, &opening);
}

#[test]
fn stop_before_or_after_submission_cannot_be_cleared_by_ack() {
    for pending in [false, true] {
        let (mut f, opening) = generation_three();
        let command = review(&f, "extend", 2000);
        let receipt = pending.then(|| propose(&mut f, &command));
        f.core.stop("operator stop", &f.logical, &f.mono).unwrap();
        if let Some(receipt) = receipt {
            assert!(ack_intent(&mut f, &receipt, 104).is_none());
            ack_proof(&mut f.core, &receipt);
        } else {
            assert!(extend(&mut f, &command, 103).is_err());
            assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(1000));
        }
        assert_eq!(f.core.stop_reason(), Some("operator stop"));
        let mut next = command;
        next.command_id = "blocked".into();
        assert!(extend(&mut f, &next, 110).is_err());
        replay(&mut f, &opening);
    }
}

#[test]
fn durable_prefix_handles_lost_ack_and_rejects_resealed_tampering() {
    let (mut f, opening) = generation_three();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    let mut history = f.core.drain_events();
    let extension = history.pop().unwrap();
    assert_eq!(
        extension.payload.str_field("schema"),
        Ok("myrmeon-grant-extension/3")
    );
    assert_eq!(extension.payload.get("effect"), Some(&receipt.effect));
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&history).unwrap();
    assert_eq!(recovered.capital().grant().unwrap().expires_at_ms, Some(1000));
    assert!(recovered.capital().receipt("extend").is_none());
    let before = recovered.to_state_json();
    let revision = recovered.financial_revision() as i64;
    let legacy = Json::object()
        .set("grant_extension", command.to_json())
        .set("credits", Json::array(vec![]));
    let with_effect = |effect| extension.payload.clone().set("effect", effect);
    for payload in [
        extension.payload.clone().set("account", Json::str("other")),
        extension
            .payload
            .clone()
            .set("authority_time_ms", Json::int(1000)),
        extension.payload.clone().set("effect", Json::object()),
        extension
            .payload
            .clone()
            .set("schema", Json::str("myrmeon-grant-extension/1")),
        extension
            .payload
            .clone()
            .set("schema", Json::str("myrmeon-grant-extension/2")),
        with_effect(legacy.clone()),
        with_effect(
            legacy
                .clone()
                .set("financial_revision_before", Json::int(revision)),
        ),
        with_effect(legacy.set("financial_revision_after", Json::int(revision + 1))),
        with_effect(
            receipt
                .effect
                .clone()
                .set("financial_revision_after", Json::int(revision)),
        ),
        with_effect(
            receipt
                .effect
                .clone()
                .set("financial_revision_before", Json::int(revision + 1))
                .set("financial_revision_after", Json::int(revision + 2)),
        ),
        extension.payload.clone().set(
            "command",
            command.to_json().set("expires_at_ms", Json::int(3001)),
        ),
        extension.payload.clone().set(
            "command",
            command.to_json().set("principal_limit", Json::str("9000")),
        ),
    ] {
        let mut corrupt = extension.clone();
        corrupt.payload = payload;
        reseal(&mut corrupt);
        assert!(recovered.replay_event(&corrupt).is_err());
        assert_eq!(recovered.to_state_json(), before);
    }
    recovered.replay_event(&extension).unwrap();
    recovered.replay_event(&extension).unwrap();
    assert_eq!(recovered.capital().receipt("extend"), Some(&receipt));
    assert!(recovered.pending_capital_receipt().is_none());
    assert_eq!(
        recovered.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(1000)
    );
    let mut recovered = EconomicCore::from_state_json(&recovered.to_state_json()).unwrap();
    assert!(ack_intent(&mut f, &receipt, 104).is_none());
    let proof = f.core.drain_events().pop().unwrap();
    assert_eq!(
        proof.payload.str_field("schema"),
        Ok("myrmeon-grant-extension-confirmed/1")
    );
    assert_eq!(
        proof.payload.uint_field::<u64>("authority_time_ms"),
        Ok(104)
    );
    assert_eq!(proof.financial_revision, extension.financial_revision);
    assert!(!proof.changes_valuation());
    recovered.replay_event(&proof).unwrap();
    recovered.replay_event(&proof).unwrap();
    assert_eq!(
        recovered.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(3000)
    );
    ack_proof(&mut f.core, &receipt);
    assert_eq!(f.core.to_state_json(), recovered.to_state_json());
    history.push(extension);
    history.push(proof);
    replay_history(&f, &opening, &history);
}

#[test]
fn legacy_extension_keeps_review_digest_and_retries_without_revision_evidence() {
    let (mut f, _) = generation_three();
    let command = review(&f, "extend", 3000);
    let config = f.core.config();
    let d = &config.descriptor;
    let grant = f.core.capital().confirmed_grant().unwrap();
    let reviewed = Json::object()
        .set("schema", Json::str("myrmeon-grant-extension/1"))
        .set("risk_domain", Json::str(d.risk_domain.as_str()))
        .set("mode", Json::str(d.mode.as_str()))
        .set("venue", Json::str(d.venue.as_str()))
        .set("account", Json::str(d.account.as_str()))
        .set("product", Json::str(d.product.as_str()))
        .set("settlement_asset", Json::str(config.quote.as_str()))
        .set("auth_generation", Json::int(command.auth_generation as i64))
        .set("grant", grant.to_json());
    assert_eq!(command.reviewed_grant_digest, Digest::of_json(&reviewed));
    let cut = f.core.to_state_json();
    let before = f.core.financial_revision();
    propose(&mut f, &command);
    let mut old = f.core.drain_events().pop().unwrap();
    let effect = Json::object()
        .set("grant_extension", command.to_json())
        .set("credits", Json::array(vec![]));
    old.payload =
        legacy_payload(old.payload, "myrmeon-grant-extension/1").set("effect", effect.clone());
    reseal(&mut old);
    f.core = EconomicCore::from_state_json(&cut).unwrap();
    f.core.replay_event(&old).unwrap();
    assert_eq!(f.core.financial_revision(), before + 1);
    assert_eq!(
        f.core.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(3000)
    );
    let restored = f.core.to_state_json();
    f.core = EconomicCore::from_state_json(&restored).unwrap();
    let CapitalSubmission::Durable(receipt) = extend(&mut f, &command, 104).unwrap() else {
        panic!()
    };
    assert_eq!(receipt.event_id, old.event_id);
    assert_eq!(receipt.effect, effect);
    assert_eq!(f.core.to_state_json(), restored);
    assert_eq!(f.core.pending_event_count(), 0);
}

#[test]
fn late_intent_ack_and_a_restart_before_its_linked_closure_keep_the_old_term() {
    let (mut f, _) = generation_three();
    f.core.drain_events();
    let opening = f.core.to_state_json();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    assert_eq!(ack_intent(&mut f, &receipt, 1000), Some(receipt.clone()));
    assert!(f.core.capital().grant_expired());
    assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(1000));
    let history = f.core.drain_events();
    assert_eq!(history.len(), 2);
    let closure = &history[1];
    assert_eq!(
        closure.payload.str_field("unconfirmed_extension"),
        Ok("extend")
    );
    assert_eq!(
        closure.payload.str_field("extension_event_id").unwrap(),
        receipt.event_id.hex()
    );
    replay_history(&f, &opening, &history);

    // The intent reached the Journal but its linked closure did not.
    let mut prefix = EconomicCore::from_state_json(&opening).unwrap();
    prefix.replay_event(&history[0]).unwrap();
    assert!(prefix.pending_capital_ack_target().is_none());
    assert_eq!(
        prefix.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(1000)
    );
    f.core = EconomicCore::from_recovery_image(prefix.compact_recovery_image().unwrap()).unwrap();
    f.core.set_stream_epoch(receipt.epoch + 1);
    assert!(f
        .core
        .ack_grant_extension_intent(
            receipt.epoch,
            receipt.sequence,
            receipt.event_id,
            104,
            &f.logical,
            &f.mono,
        )
        .is_err());
    assert_eq!(
        extend(&mut f, &command, 104).unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    assert_eq!(f.core.pending_event_count(), 0);
    assert!(f.core.pending_capital_receipt().is_none());
    assert!(f.core.grant_extension_review(104).is_ok());
    assert!(!f
        .core
        .observe_grant_expiry(999, &f.logical, &f.mono)
        .unwrap());
    assert!(f
        .core
        .observe_grant_expiry(1000, &f.logical, &f.mono)
        .unwrap());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("B"), 120)
        .is_none());
    let plain = f.core.drain_events().pop().unwrap();
    assert!(plain.payload.get("unconfirmed_extension").is_none());
    assert!(plain.payload.get("extension_event_id").is_none());
    replay_history(&f, &opening, &[history[0].clone(), plain]);
}

#[test]
fn proof_wait_keeps_fills_and_independent_expiries_without_a_second_time_decision() {
    for close_new_term in [false, true] {
        let (mut f, opening) = generation_three();
        let command = review(&f, "extend", 3000);
        let receipt = propose(&mut f, &command);
        let posted = f.core.financial_revision();
        spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
        let after_fill = f.core.financial_revision();
        assert!(after_fill > posted);
        assert!(ack_intent(&mut f, &receipt, 499).is_none());
        assert_eq!(f.core.financial_revision(), after_fill);
        assert_eq!(
            f.core.capital().confirmed_grant().unwrap().expires_at_ms,
            Some(1000)
        );
        assert!(f
            .core
            .observe_desk_expiry(&strategy("A"), 500, &f.logical, &f.mono)
            .unwrap());
        assert!(!f
            .core
            .observe_grant_expiry(1000, &f.logical, &f.mono)
            .unwrap());
        assert!(!f
            .core
            .observe_grant_expiry(2999, &f.logical, &f.mono)
            .unwrap());
        if close_new_term {
            assert!(f
                .core
                .observe_grant_expiry(3000, &f.logical, &f.mono)
                .unwrap());
        }
        let revision = f.core.financial_revision();
        let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        ack_proof(&mut restored, &receipt);
        ack_proof(&mut f.core, &receipt);
        assert_eq!(restored.to_state_json(), f.core.to_state_json());
        assert_eq!(f.core.financial_revision(), revision);
        assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(3000));
        assert_eq!(f.core.capital().grant_expired(), close_new_term);
        assert_eq!(free(&f, "A"), cash("700"));
        assert!(f
            .core
            .capital()
            .active_contract(&strategy("A"), 120)
            .is_none());
        assert_eq!(
            f.core
                .capital()
                .active_contract(&strategy("B"), 120)
                .is_none(),
            close_new_term
        );
        replay(&mut f, &opening);
    }
}

#[test]
fn replay_requires_one_exact_timely_same_epoch_proof_or_linked_expiry() {
    let (mut f, _) = generation_three();
    let opening = f.core.to_state_json();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    let intent = f.core.drain_events().pop().unwrap();
    let mut late = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(late
        .observe_grant_expiry(1000, &f.logical, &f.mono)
        .unwrap());
    let closure = late.drain_events().pop().unwrap();
    assert!(ack_intent(&mut f, &receipt, 999).is_none());
    let proof = f.core.drain_events().pop().unwrap();
    let mut prefix = EconomicCore::from_state_json(&opening).unwrap();
    prefix.replay_event(&intent).unwrap();
    let before = prefix.to_state_json();
    for (key, value) in [
        ("command_id", Json::str("different")),
        ("extension_event_id", Json::str(Digest::of(b"other").hex())),
        ("extension_epoch", Json::int(receipt.epoch as i64 + 1)),
        ("extension_sequence", Json::int(receipt.sequence as i64 + 1)),
        ("previous_expires_at_ms", Json::int(999)),
        ("expires_at_ms", Json::int(3001)),
        ("authority_time_ms", Json::int(102)),
        ("authority_time_ms", Json::int(1000)),
        ("effect", receipt.effect.clone()),
    ] {
        let mut forged = proof.clone();
        forged.payload = forged.payload.set(key, value);
        reseal(&mut forged);
        assert!(prefix.replay_event(&forged).is_err(), "{key}");
        assert_eq!(prefix.to_state_json(), before);
    }
    for mut forged in [proof.clone(), closure.clone()] {
        forged.stream_epoch += 1;
        reseal(&mut forged);
        assert!(prefix.replay_event(&forged).is_err());
        assert_eq!(prefix.to_state_json(), before);
    }
    let mut forged = proof.clone();
    forged.financial_revision += 1;
    reseal(&mut forged);
    assert!(prefix.replay_event(&forged).is_err());
    let mut plain = closure.clone();
    let Json::Object(fields) = &mut plain.payload else {
        panic!()
    };
    fields.remove("unconfirmed_extension");
    fields.remove("extension_event_id");
    reseal(&mut plain);
    assert!(prefix.replay_event(&plain).is_err());
    let mut expired = EconomicCore::from_state_json(&before).unwrap();
    expired.replay_event(&closure).unwrap();
    let mut after_expiry = proof.clone();
    after_expiry.sequence += 1;
    after_expiry.financial_revision = expired.financial_revision();
    reseal(&mut after_expiry);
    assert!(expired.replay_event(&after_expiry).is_err());
    prefix.replay_event(&proof).unwrap();
    let mut confirmed = EconomicCore::from_state_json(&prefix.to_state_json()).unwrap();
    for mut forged in [proof, closure] {
        forged.sequence += 1;
        reseal(&mut forged);
        assert!(confirmed.replay_event(&forged).is_err());
        assert_eq!(confirmed.to_state_json(), prefix.to_state_json());
    }
}

#[test]
fn pending_proof_snapshot_rejects_an_early_term_or_a_rebound_decision() {
    let (mut f, _) = generation_three();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    assert!(ack_intent(&mut f, &receipt, 999).is_none());
    let Json::Object(mut fields) = f.core.to_state_json() else {
        panic!()
    };
    fields.remove("digest");
    let body = Json::Object(fields);
    let capital = body.get("book_authority_v2").unwrap();
    let marker = capital.get("extension_intent").unwrap();
    let grant = capital.get("grant").unwrap();
    let mut proof = DomainEvent::from_json(marker.get("confirmation").unwrap()).unwrap();
    proof.payload = proof.payload.set("authority_time_ms", Json::int(1000));
    reseal(&mut proof);
    let wrong_term = grant.clone().set("expires_at_ms", Json::int(3000));
    let wrong_marker = marker.clone().set("confirmation", proof.to_json());
    for forged in [
        body.clone().set(
            "book_authority_v2",
            capital.clone().set("grant", wrong_term),
        ),
        body.clone().set(
            "book_authority_v2",
            capital.clone().set("pending", Json::Null),
        ),
        body.clone()
            .set(
                "book_authority_v2",
                capital.clone().set("extension_intent", wrong_marker),
            )
            .set("last_event_id", Json::str(proof.event_id.hex())),
    ] {
        let digest = Digest::of_json(&forged);
        let state = forged.set("digest", Json::str(digest.hex()));
        assert!(EconomicCore::from_state_json(&state).is_err());
    }
}

#[test]
fn version_two_keeps_immediate_replay_and_its_historical_linked_closure() {
    let (mut f, _) = generation_three();
    let cut = f.core.to_state_json();
    let command = review(&f, "extend", 3000);
    let receipt = propose(&mut f, &command);
    let mut old = f.core.drain_events().pop().unwrap();
    old.payload = legacy_payload(old.payload, "myrmeon-grant-extension/2");
    reseal(&mut old);
    assert_eq!(ack_intent(&mut f, &receipt, 1000), Some(receipt.clone()));
    let mut closure = f.core.drain_events().pop().unwrap();
    closure.payload = closure
        .payload
        .set("extension_event_id", Json::str(old.event_id.hex()));
    reseal(&mut closure);
    f.core = EconomicCore::from_state_json(&cut).unwrap();
    f.core.replay_event(&old).unwrap();
    assert_eq!(
        f.core.capital().confirmed_grant().unwrap().expires_at_ms,
        Some(3000)
    );
    assert_eq!(
        f.core.capital().receipt("extend").unwrap().effect,
        receipt.effect
    );
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    f.core.replay_event(&closure).unwrap();
    assert_eq!(f.core.capital().grant().unwrap().expires_at_ms, Some(1000));
    assert!(f.core.capital().grant_expired());
    replay_history(&f, &cut, &[old, closure]);
}

#[test]
fn extension_revision_overflow_never_posts() {
    let (mut f, _) = generation_three();
    let command = review(&f, "extend", 3000);
    let Json::Object(mut fields) = f.core.to_state_json() else {
        panic!()
    };
    fields.remove("digest");
    let body = Json::Object(fields).set("financial_revision", Json::int(i64::MAX));
    let digest = Digest::of_json(&body);
    let cut = body.set("digest", Json::str(digest.hex()));
    f.core = EconomicCore::from_state_json(&cut).unwrap();
    assert!(matches!(
        extend(&mut f, &command, 103),
        Err(EconError::Overflow(_))
    ));
    assert_eq!(f.core.to_state_json(), cut);
    assert_eq!(f.core.pending_event_count(), 0);
}
