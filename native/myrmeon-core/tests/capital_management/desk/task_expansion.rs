//! G3. Separate a deadline, a ceiling, membership and the actual cash posting.
use super::*;
use myrmeon_core::capital::CapitalGrant;

fn authority(total: &str, ceiling: &str, reusable: bool, members: &[&str]) -> Json {
    let row = desk_grant(total, ceiling, reusable);
    let task = row.get("task_limits").unwrap().get("main-task").unwrap().clone()
        .set("max_cumulative_notional", Json::str("190"));
    let mut source = row.get("principal_source").unwrap().clone();
    if !reusable {
        source = source.set("rotation_tasks", Json::array(vec![]));
    }
    let scope = Json::object().set(
        "main-task",
        Json::array(members.iter().map(|id| Json::str(*id)).collect()),
    );
    row.set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set("task_limits", Json::object().set("main-task", task))
        .set("principal_source", source.set("strategies_by_task", scope))
}

fn reviewed(f: &Fixture, row: Json, id: &str) -> Json {
    let next = f.core.capital().grant().unwrap().generation + 1;
    row.set("command_id", Json::str(id))
        .set("grant_generation", Json::int(next as i64))
        .set("expires_at_ms", Json::int(3000))
        .set(
            "reviewed_replacement_digest",
            Json::str(f.core.reviewed_replacement_digest().unwrap().hex()),
        )
}

fn second_task(row: Json, owner: &str) -> Json {
    let limits = row.get("task_limits").unwrap().clone();
    let task = limits.get("main-task").unwrap().clone();
    let source = row.get("principal_source").unwrap().clone();
    let scope = source.get("strategies_by_task").unwrap().clone()
        .set("second-task", Json::array(vec![Json::str(owner)]));
    row.set("task_limits", limits.set("second-task", task))
        .set("principal_source", source.set("strategies_by_task", scope))
}

fn submit_at(f: &mut Fixture, row: &Json, time: u64) -> CapitalSubmission {
    let cmd = CapitalCommand::from_json(row).unwrap();
    f.core.preflight_capital_command(&cmd, time).unwrap();
    f.core.propose_capital_command(&cmd, time, &f.logical, &f.mono).unwrap()
}

#[test]
fn g3_confirmed_extension_and_higher_total_leave_a_as_the_only_member() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    let only_a = authority("800", "800", false, &["A"]);
    committed(&mut f, only_a.clone());
    committed(&mut f, allocate("fund-A", "A", "800", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    let before = f.core.capital().allocation("A").unwrap().clone();
    let grant = f.core.capital().confirmed_grant().unwrap().clone();
    let mut requested = grant.clone();
    requested.expires_at_ms = Some(2000);
    let expanded = authority("800", "800", false, &["A", "B"])
        .set("expires_at_ms", Json::int(2000));
    assert!(f.core.review_grant_extension(
        "expand", &grant, &CapitalGrant::read(&expanded).unwrap(), 100,
    ).is_err());
    let extension = f.core.review_grant_extension("extend", &grant, &requested, 100)
        .unwrap().unwrap();
    let CapitalSubmission::Pending(intent) = f.core.propose_grant_extension(
        &extension, &grant.principal, grant.credential_binding, 100, &f.logical, &f.mono,
    ).unwrap() else { panic!() };
    assert!(f.core.ack_grant_extension_intent(
        intent.epoch, intent.sequence, intent.event_id, 100, &f.logical, &f.mono,
    ).unwrap().is_none());
    let (epoch, sequence, id) = f.core.pending_capital_ack_target().unwrap();
    assert_ne!(id, intent.event_id);
    assert_eq!(f.core.ack_capital_command(epoch, sequence, id).unwrap(), Some(intent));
    assert_eq!(f.core.capital().confirmed_grant(), Some(&requested));
    assert!(f.core.capital().active_contract(&strategy("A"), 100).is_some());
    assert_eq!(f.core.capital().allocation("A"), Some(&before));
    let draw = allocate("fund-B", "B", "800", "main-task");
    deny_at(&mut f, draw.clone(), 100);

    let raised = only_a.set("principal_limit", Json::str("1600"));
    let replacement = reviewed(&f, raised, "raise-total").set("expires_at_ms", Json::int(2000));
    let addition = second_task(replacement.clone(), "B");
    assert!(CapitalCommand::from_json(&second_task(replacement.clone(), "A")).is_err());
    deny_at(&mut f, addition, 100);
    committed(&mut f, replacement);
    requested.grant.generation = 2;
    requested.principal_limit = Some(cash("1600"));
    assert_eq!(f.core.capital().confirmed_grant(), Some(&requested));
    assert_eq!(f.core.capital().remaining_principal(), Some(cash("800")));
    deny_at(&mut f, draw.set("grant_generation", Json::int(2)), 100);
    // A reviewed replacement closes the prior contract, unlike an extension.
    let mut closed = before;
    closed.revolving.as_mut().unwrap().closed_contract_generation = 1;
    assert_eq!(f.core.capital().allocation("A"), Some(&closed));
    assert!(f.core.capital().active_contract(&strategy("A"), 100).is_none());
    assert!(f.core.observe_grant_expiry(2000, &f.logical, &f.mono).unwrap());
    let members = authority("1600", "1600", false, &["A", "B"]);
    let row = reviewed(&f, members, "members-only");
    let CapitalSubmission::Pending(review) = submit_at(&mut f, &row, 2001) else { panic!() };
    ack(&mut f, &review);
    // Even with room under both ceilings, the original Task forbids a second draw.
    assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(cash("800")));
    let second = allocate("fund-B", "B", "800", "main-task").set("grant_generation", Json::int(3));
    deny_at(&mut f, second, 2001);
    assert!(f.core.capital().allocation("B").is_none());
    assert_eq!(free(&f, "A"), cash("800"));
    assert_eq!(free(&f, "desk-tickets"), cash("9200"));
    replay(&mut f, &opening);
}

#[test]
fn g3_prior_impact_review_can_add_a_member_after_expiry_but_not_a_task_or_cash() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    // This Task already permits rotation and further contributions.
    let only_a = authority("2000", "1500", true, &["A"]);
    committed(&mut f, only_a.clone());
    committed(&mut f, allocate("fund-A", "A", "800", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "90", "0");
    exit(&mut f, give_back("return-A", "A", "100"));
    let draw = allocate("fund-B", "B", "800", "main-task");
    deny_at(&mut f, draw.clone(), 600);
    let both = authority("2000", "1500", true, &["A", "B"]);
    let live = reviewed(&f, both.clone(), "live");
    deny_at(&mut f, live, 600);
    assert!(f.core.observe_grant_expiry(1000, &f.logical, &f.mono).unwrap());
    let new_task = reviewed(&f, second_task(only_a, "B"), "new-task");
    deny_at(&mut f, new_task, 1001);
    let prior = f.core.capital().allocation("A").unwrap().clone();
    let history = f.core.ledger().strategy(&strategy("A")).unwrap().clone();
    assert_eq!(history.lifetime_bought, cash("100"));
    assert_eq!(history.lifetime_sold, cash("90"));
    assert_eq!(prior.revolving.as_ref().unwrap().loss, cash("10"));
    assert_eq!(prior.revolving.as_ref().unwrap().returned, cash("100"));
    let row = reviewed(&f, both, "add-member");
    let CapitalSubmission::Pending(review) = submit_at(&mut f, &row, 1001) else { panic!() };
    ack(&mut f, &review);
    assert_eq!(f.core.capital().confirmed_grant(), Some(&CapitalGrant::read(&row).unwrap()));
    assert!(f.core.capital().allocation("B").is_none());
    assert_eq!(free(&f, "desk-tickets"), cash("9300"));
    let draw = draw.set("grant_generation", Json::int(2));
    deny_at(&mut f, draw.clone().set("amount", Json::str("800.00000001")), 1002);
    let count = f.core.pending_event_count();
    let CapitalSubmission::Pending(receipt) = submit_at(&mut f, &draw, 1002) else { panic!() };
    assert_eq!(submit_at(&mut f, &draw, 1002), CapitalSubmission::Pending(receipt.clone()));
    ack(&mut f, &receipt);
    assert_eq!(f.core.pending_event_count(), count + 1);
    replay(&mut f, &opening);
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(submit_at(&mut f, &draw, 1003), CapitalSubmission::Durable(receipt));
    assert_eq!(submit_at(&mut f, &row, 1003), CapitalSubmission::Durable(review));
    assert_eq!(free(&f, "desk-tickets"), cash("8500"));
    assert_eq!(free(&f, "B"), cash("800"));
    assert_eq!(free(&f, "A"), cash("690"));
    assert_eq!(f.core.capital().remaining_principal(), Some(cash("500")));
    assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(Cash::ZERO));
    assert_eq!(f.core.capital().allocation("A"), Some(&prior));
    assert_eq!(f.core.ledger().strategy(&strategy("A")), Some(&history));
    let give = give_back("still-available", "A", "690").set("grant_generation", Json::int(2));
    f.core.preflight_capital_command(&CapitalCommand::from_json(&give).unwrap(), 1003).unwrap();
    assert_eq!(f.core.pending_event_count(), 0);
}

const REVIEW: &str = "reviewed_replacement_digest";

fn proposal(mode: Mode, ceiling: &str) -> (Fixture, Json, Json) {
    let mut f = desk_mode(mode);
    let opening = f.core.to_state_json();
    let grant = authority("1600", ceiling, false, &["A"]);
    let source = grant.get("principal_source").unwrap().clone().set("mode", Json::str(mode.as_str()));
    let first = grant.set("principal_source", source);
    committed(&mut f, first.clone());
    committed(&mut f, allocate("fund-A", "A", "800", "main-task"));
    let next = second_task(first, "B")
        .set("command_id", Json::str("add-task"))
        .set("grant_generation", Json::int(2))
        .set("expires_at_ms", Json::int(3000));
    (f, opening, next)
}

#[test]
fn g3_only_exact_expired_task_review_then_separate_draw_credits_b_once() {
    for mode in [Mode::Paper, Mode::LiveControlled] {
        let paper = mode == Mode::Paper;
        let (mut f, opening, row) = proposal(mode, if paper { "1000" } else { "800" });
        let next = CapitalGrant::read(&row).unwrap();
        committed(&mut f, activate("run-A", "A", 1, None));
        if !paper {
            spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
            spot_trade(&mut f, "A", 2, Side::Sell, "90", "0");
        }
        let prior = f.core.reviewed_replacement_digest().unwrap();
        assert!(f.core.reviewed_task_addition_digest(&next).is_err());
        // Wall clock alone cannot stand in for the owner's recorded closure.
        deny_at(&mut f, row.clone().set(REVIEW, Json::str(next.task_addition_digest(prior).hex())), 1001);
        assert!(f.core.observe_grant_expiry(1001, &f.logical, &f.mono).unwrap());
        if !paper {
            let stale = f.core.reviewed_task_addition_digest(&next).unwrap();
            let exit = reviewed_exit(&f, "100");
            let CapitalSubmission::Pending(r) = submit_at(&mut f, &exit, 1002) else { panic!() };
            ack(&mut f, &r);
            deny_at(&mut f, row.clone().set(REVIEW, Json::str(stale.hex())), 1003);
        }
        let previous = f.core.capital().grant().unwrap();
        assert!(previous.validate_expired_renewal(&next).is_err());
        assert_eq!(previous.validate_task_addition(&next).unwrap(), &strategy("B"));
        let prior = f.core.reviewed_replacement_digest().unwrap();
        let proof = f.core.reviewed_task_addition_digest(&next).unwrap();
        let canonical = Json::object()
            .set("schema", Json::str("myrmeon-desk-task-addition/1"))
            .set("prior_review_sha256", Json::str(prior.hex()))
            .set("next_grant_sha256", Json::str(Digest::of_json(&next.to_json()).hex()));
        assert_eq!(proof, Digest::of_json(&canonical));
        deny_at(&mut f, row.clone(), 1003);
        deny_at(&mut f, row.clone().set(REVIEW, Json::str(prior.hex())), 1003);
        let request = row.set(REVIEW, Json::str(proof.hex()));
        deny_at(&mut f, request.clone().set("expires_at_ms", Json::int(3001)), 1003);
        deny_at(&mut f, request.clone(), 3000);
        let a = f.core.capital().allocation("A").unwrap().clone();
        let ledger = f.core.ledger().strategy(&strategy("A")).unwrap().clone();
        if !paper {
            assert_eq!(a.revolving.as_ref().unwrap().loss, cash("10"));
            assert_eq!(a.revolving.as_ref().unwrap().returned, cash("100"));
            assert_eq!((ledger.lifetime_bought, ledger.lifetime_sold), (cash("100"), cash("90")));
        }
        let remaining = f.core.capital().remaining_principal();
        let count = f.core.pending_event_count();
        let draw = allocate("fund-B", "B", "800", "second-task").set("grant_generation", Json::int(2));
        let CapitalSubmission::Pending(review) = submit_at(&mut f, &request, 1003) else { panic!() };
        assert_eq!(submit_at(&mut f, &request, 1003), CapitalSubmission::Pending(review.clone()));
        deny_at(&mut f, draw.clone(), 1003);
        ack(&mut f, &review);
        assert_eq!(f.core.capital().confirmed_grant(), Some(&next));
        assert_eq!(f.core.capital().remaining_principal(), remaining);
        assert_eq!(free(&f, "desk-tickets"), cash(if paper { "9200" } else { "9300" }));
        assert!(f.core.capital().allocation("B").is_none());
        // PAPER has spare Task capacity. LIVE_CONTROLLED has spare total capacity.
        deny_at(&mut f, draw.clone().set("amount", Json::str("800.00000001")), 1004);
        let CapitalSubmission::Pending(receipt) = submit_at(&mut f, &draw, 1004) else { panic!() };
        assert_eq!(free(&f, "B"), Cash::ZERO);
        assert_eq!(submit_at(&mut f, &draw, 1004), CapitalSubmission::Pending(receipt.clone()));
        ack(&mut f, &receipt);
        assert_eq!(f.core.pending_event_count(), count + 2);
        replay(&mut f, &opening);
        f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert_eq!(submit_at(&mut f, &request, 1005), CapitalSubmission::Durable(review));
        assert_eq!(submit_at(&mut f, &draw, 1005), CapitalSubmission::Durable(receipt));
        assert_eq!(f.core.pending_event_count(), 0);
        assert_eq!(free(&f, "B"), cash("800"));
        assert_eq!(free(&f, "desk-tickets"), cash(if paper { "8400" } else { "8500" }));
        assert_eq!(f.core.capital().remaining_principal(), Some(cash(if paper { "0" } else { "100" })));
        assert_eq!(f.core.capital().allocation("A"), Some(&a));
        assert_eq!(f.core.ledger().strategy(&strategy("A")), Some(&ledger));
        assert!(!f.core.capital().allocation("B").unwrap().allow_additional_principal);
        assert!(f.core.capital().active_contract(&strategy("A"), 1005).is_none());
        assert!(f.core.capital().contract(&strategy("B")).is_none());
    }
}

#[test]
fn g3_even_a_recomputed_digest_cannot_change_delegation_or_expand_live_authority() {
    let (mut f, _, row) = proposal(Mode::Paper, "800");
    assert!(f.core.observe_grant_expiry(1000, &f.logical, &f.mono).unwrap());
    let prior = f.core.reviewed_replacement_digest().unwrap();
    let limits = row.get("task_limits").unwrap().clone();
    let task = limits.get("main-task").unwrap().clone();
    let source = row.get("principal_source").unwrap().clone();
    let swapped = Json::object()
        .set("main-task", Json::array(vec![Json::str("B")]))
        .set("second-task", Json::array(vec![Json::str("A")]));
    for invalid in [
        row.clone().set("principal_limit", Json::str("1601")),
        row.clone().set("grant_generation", Json::int(3)),
        row.clone().set("expires_at_ms", Json::int(1000)),
        row.clone().set("credential_binding", Json::str(Digest::of(b"other").hex())),
        row.clone().set("task_limits", limits.clone().set("main-task",
            task.clone().set("max_principal", Json::str("801")))),
        row.clone().set("task_limits", limits.set("second-task",
            task.set("allow_additional_principal", Json::Bool(true)))),
        row.clone().set("principal_source", source.clone().set("strategies_by_task", swapped)),
        row.clone().set("principal_source", source.set("rotation_tasks", Json::array(vec![Json::str("second-task")]))),
    ] {
        let next = CapitalGrant::read(&invalid).unwrap();
        assert!(f.core.reviewed_task_addition_digest(&next).is_err());
        deny_at(&mut f, invalid.set(REVIEW, Json::str(next.task_addition_digest(prior).hex())), 1001);
    }
    let valid = CapitalGrant::read(&row).unwrap();
    let proof = f.core.reviewed_task_addition_digest(&valid).unwrap();
    let revoke = pending(&mut f, command("revoke", "REVOKE"));
    ack(&mut f, &revoke);
    assert!(f.core.reviewed_task_addition_digest(&valid).is_err());
    deny_at(&mut f, row.set(REVIEW, Json::str(proof.hex())), 1001);

    let (mut live, _, row) = proposal(Mode::Live, "800");
    assert!(live.core.observe_grant_expiry(1000, &live.logical, &live.mono).unwrap());
    let next = CapitalGrant::read(&row).unwrap();
    let prior = live.core.reviewed_replacement_digest().unwrap();
    assert!(live.core.reviewed_task_addition_digest(&next).is_err());
    deny_at(&mut live, row.set(REVIEW, Json::str(next.task_addition_digest(prior).hex())), 1001);
}
