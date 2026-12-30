//! G2 replacement guard. Only Core can compare the last review with the
//! exact prefix just before it closes the previous contracts.
use super::*;

const REVIEW: &str = "reviewed_replacement_digest";

fn desk_with_contracts(second: &str) -> (Fixture, Json) {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("2000", "2000", true));
    // Deliberately reverse activation order. Impact is sorted by strategy.
    for (owner, id) in [("B", second), ("A", "run-A")] {
        committed(
            &mut f,
            allocate(&format!("draw-{owner}"), owner, "800", "main-task"),
        );
        committed(&mut f, activate(id, owner, 1, None));
    }
    (f, opening)
}

fn replacement() -> Json {
    desk_grant("2000", "2000", true)
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set("command_id", Json::str("replace"))
        .set("grant_generation", Json::int(2))
        .set("expires_at_ms", Json::int(2000))
}

// An independent projection of the fixture's STATUS fields, with the exact
// JSON keys, integer types and array ordering used by the desktop review.
fn expected(f: &Fixture, owners: &[&str], expired: bool) -> Digest {
    let grant = f.core.capital().grant().unwrap();
    let contracts = owners
        .iter()
        .map(|&owner| {
            Json::object()
                .set("strategy_id", Json::str(owner))
                .set("allocation_id", Json::str(owner))
                .set("contract_id", Json::str(format!("run-{owner}")))
                .set("generation", Json::int(1))
                .set("expires_at_ms", Json::int(500))
        })
        .collect();
    let impact = Json::object()
        .set(
            "grant_sha256",
            Json::str(Digest::of_json(&grant.to_json()).hex()),
        )
        .set("generation", Json::int(1))
        .set("expired", Json::Bool(expired))
        .set("contracts", Json::array(contracts));
    Digest::of_json(
        &Json::object()
            .set("schema", Json::str("myrmeon-desk-replacement/1"))
            .set("impact", impact)
            .set(
                "financial_revision",
                Json::int(f.core.financial_revision() as i64),
            ),
    )
}

#[test]
fn canonical_review_is_only_valid_for_desk_replacement() {
    let plain = replacement();
    assert_eq!(CapitalCommand::from_json(&plain).unwrap().to_json(), plain);
    let hex = "ab".repeat(32);
    for invalid in [
        Json::Null,
        Json::int(0),
        Json::str("ab"),
        Json::str("gg".repeat(32)),
        Json::str(hex.to_uppercase()),
        Json::str(format!("a中{}", "b".repeat(60))),
    ] {
        assert!(CapitalCommand::from_json(&plain.clone().set(REVIEW, invalid)).is_err());
    }
    for other in [
        plain.clone().set("grant_generation", Json::int(1)),
        grant("2000", true, None)
            .set("grant_generation", Json::int(2))
            .set("instruments", Json::array(vec![Json::str("BTCUSDT")])),
        command("revoke", "REVOKE").set("grant_generation", Json::int(2)),
        allocate("draw", "A", "100", "main-task"),
    ] {
        assert!(CapitalCommand::from_json(&other.set(REVIEW, Json::str(&hex))).is_err());
    }
    let reviewed = plain.set(REVIEW, Json::str(&hex));
    let parsed = CapitalCommand::from_json(&reviewed).unwrap();
    assert_eq!(
        parsed.reviewed_replacement_digest,
        Some(Digest::parse_hex(&hex).unwrap())
    );
    assert_eq!(parsed.to_json(), reviewed);
}

#[test]
fn same_revision_different_contract_and_later_fill_both_invalidate_the_review() {
    let (mut f, _) = desk_with_contracts("run-B");
    let (mut changed, _) = desk_with_contracts("different-contract");
    let digest = expected(&f, &["A", "B"], false);
    assert_eq!(f.core.reviewed_replacement_digest().unwrap(), digest);
    let request = replacement().set(REVIEW, Json::str(digest.hex()));
    let parsed = CapitalCommand::from_json(&request).unwrap();
    let revision = f.core.financial_revision();
    f.core.preflight_capital_command(&parsed, 101).unwrap();
    assert_eq!(changed.core.financial_revision(), revision);
    assert_eq!(changed.core.capital().grant(), f.core.capital().grant());
    assert_ne!(changed.core.reviewed_replacement_digest().unwrap(), digest);
    deny_at(&mut changed, request.clone(), 101);

    spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
    assert!(f.core.financial_revision() > revision);
    assert_eq!(
        f.core.reviewed_replacement_digest().unwrap(),
        expected(&f, &["A", "B"], false)
    );
    deny_at(&mut f, request, 102);
    let fresh = replacement().set(
        REVIEW,
        Json::str(f.core.reviewed_replacement_digest().unwrap().hex()),
    );
    f.core
        .preflight_capital_command(&CapitalCommand::from_json(&fresh).unwrap(), 102)
        .unwrap();
}

#[test]
fn durable_closure_controls_the_impact_even_after_deadline_and_rollback() {
    let (mut f, opening) = desk_with_contracts("run-B");
    let both = expected(&f, &["A", "B"], false);
    let reviewed = replacement().set(REVIEW, Json::str(both.hex()));
    // Passing the contract deadline alone does not remove the contract.
    f.core
        .preflight_capital_command(&CapitalCommand::from_json(&reviewed).unwrap(), 501)
        .unwrap();
    assert!(f
        .core
        .observe_desk_expiry(&strategy("A"), 501, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(
        f.core.reviewed_replacement_digest().unwrap(),
        expected(&f, &["B"], false)
    );
    deny_at(&mut f, reviewed, 110);
    assert!(f
        .core
        .observe_grant_expiry(1000, &f.logical, &f.mono)
        .unwrap());
    let expired = expected(&f, &[], true);
    assert_eq!(f.core.reviewed_replacement_digest().unwrap(), expired);
    let request = replacement().set(REVIEW, Json::str(expired.hex()));
    let parsed = CapitalCommand::from_json(&request).unwrap();
    f.core.preflight_capital_command(&parsed, 1001).unwrap();
    let CapitalSubmission::Pending(receipt) = f
        .core
        .propose_capital_command(&parsed, 1001, &f.logical, &f.mono)
        .unwrap()
    else {
        panic!()
    };
    ack(&mut f, &receipt);
    replay(&mut f, &opening);
}

#[test]
fn matching_review_is_bound_to_one_receipt_across_ack_and_replay() {
    let (mut f, opening) = desk_with_contracts("run-B");
    let digest = expected(&f, &["A", "B"], false);
    let row = replacement().set(REVIEW, Json::str(digest.hex()));
    let command = CapitalCommand::from_json(&row).unwrap();
    let cut = f.core.to_state_json();
    let count = f.core.pending_event_count();
    let receipt = pending(&mut f, row.clone());
    assert!(f.core.reviewed_replacement_digest().is_err());
    assert_eq!(receipt.command_digest, Digest::of_json(&row));
    assert_eq!(
        submit(&mut f, row.clone()).unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    ack(&mut f, &receipt);
    assert_ne!(f.core.reviewed_replacement_digest().unwrap(), digest);
    for owner in ["A", "B"] {
        let book = f.core.capital().allocation(owner).unwrap();
        assert_eq!(
            book.revolving.as_ref().unwrap().closed_contract_generation,
            1
        );
        assert_eq!(free(&f, owner), cash("800"));
    }
    assert_eq!(free(&f, "desk-tickets"), cash("8400"));
    assert!(f
        .core
        .capital()
        .grant()
        .unwrap()
        .to_json()
        .get(REVIEW)
        .is_none());
    f.core.preflight_capital_command(&command, 120).unwrap();
    assert_eq!(
        submit(&mut f, row.clone()).unwrap(),
        CapitalSubmission::Durable(receipt.clone())
    );
    deny_at(&mut f, replacement(), 120);
    deny_at(
        &mut f,
        row.clone()
            .set(REVIEW, Json::str(Digest::of(b"changed").hex())),
        120,
    );
    assert_eq!(f.core.pending_event_count(), count + 1);

    let history = f.core.drain_events();
    let last = history.last().unwrap();
    assert_eq!(last.payload.get("command"), Some(&row));
    let mut recovered = EconomicCore::from_state_json(&cut).unwrap();
    let reseal = |payload: Json| {
        let mut event = last.clone();
        event.payload = payload;
        event.payload_digest = Digest::of_json(&event.payload);
        event.event_id = event.compute_event_id();
        event
    };
    let changed = row
        .clone()
        .set(REVIEW, Json::str(Digest::of(b"stale").hex()));
    let tampered = reseal(last.payload.clone().set("command", changed));
    assert!(recovered.replay_event(&tampered).is_err());
    assert_eq!(recovered.to_state_json(), cut);
    let Json::Object(mut effect) = receipt.effect.clone() else {
        panic!()
    };
    effect.remove("financial_revision_before");
    effect.remove("financial_revision_after");
    let legacy = last
        .payload
        .clone()
        .set("schema", Json::str("myrmeon-capital-management/6"))
        .set("effect", Json::Object(effect));
    assert!(recovered.replay_event(&reseal(legacy.clone())).is_err());
    assert_eq!(recovered.to_state_json(), cut);
    let mut old = EconomicCore::from_state_json(&cut).unwrap();
    old.replay_event(&reseal(legacy.set("command", replacement())))
        .unwrap();
    recovered.replay_event(last).unwrap();
    assert_eq!(
        recovered.capital_command_receipt(&command).unwrap(),
        Some(CapitalSubmission::Durable(receipt))
    );
    assert_eq!(recovered.to_state_json(), f.core.to_state_json());
    replay_history(&f, &opening, &history);
}

#[test]
fn pending_or_revoked_desk_cannot_supply_a_replacement_review() {
    let mut f = desk_fixture();
    assert!(f.core.reviewed_replacement_digest().is_err());
    committed(&mut f, desk_grant("2000", "2000", true));
    let digest = f.core.reviewed_replacement_digest().unwrap();
    let request = replacement().set(REVIEW, Json::str(digest.hex()));
    let receipt = pending(&mut f, command("revoke", "REVOKE"));
    assert!(f.core.reviewed_replacement_digest().is_err());
    deny_at(&mut f, request.clone(), 100);
    ack(&mut f, &receipt);
    assert!(f.core.reviewed_replacement_digest().is_err());
    deny_at(&mut f, request, 101);
}
