//! G6. An explicitly disabled Grant limit never creates cash or a contract.
use super::*;
use myrmeon_core::capital::{CapitalAction, CapitalGrant};
use std::collections::BTreeSet;

fn off() -> Json {
    Json::object().set("mode", Json::str("OFF"))
}

fn terms(mode: Mode, principal_off: bool, time_off: bool) -> Json {
    let mut row = grant_mode("2000", "1600", true, mode)
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]));
    if principal_off {
        row = row.set("principal_limit", off());
    }
    if time_off {
        row = row.set("expires_at_ms", off());
    }
    row
}

fn without(row: Json, key: &str) -> Json {
    let Json::Object(mut fields) = row else { panic!() };
    fields.remove(key);
    Json::Object(fields)
}

fn with_capital(snapshot: &Json, capital: Json) -> Json {
    let body = without(snapshot.clone(), "digest").set("book_authority_v2", capital);
    let digest = Digest::of_json(&body);
    body.set("digest", Json::str(digest.hex()))
}

#[test]
fn g6_four_modes_preserve_legacy_hashes_cash_contract_deadlines_and_replay() {
    for mode in [Mode::Paper, Mode::LiveControlled] {
        let mut reviews = BTreeSet::new();
        for (principal_off, time_off) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut f = desk_mode(mode);
            let opening = f.core.to_state_json();
            assert_eq!(f.core.capital().remaining_principal(), Some(Cash::ZERO));
            let row = terms(mode, principal_off, time_off);
            let typed = CapitalCommand::from_json(&row).unwrap();
            assert_eq!(typed.to_json(), row);
            f.core.preflight_capital_command(&typed, 100).unwrap();
            let receipt = pending(&mut f, row.clone());
            assert!(f.core.capital().confirmed_grant().is_none());
            let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
            restored.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap();
            ack(&mut f, &receipt);
            assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
            assert_eq!(submit(&mut f, row).unwrap(), CapitalSubmission::Durable(receipt.clone()));
            assert_eq!(free(&f, "desk-tickets"), cash("10000"));
            assert_eq!(f.core.capital().allocated_principal(), Cash::ZERO);
            let grant = f.core.capital().confirmed_grant().unwrap();
            assert_eq!(grant.principal_limit, (!principal_off).then(|| cash("2000")));
            assert_eq!(grant.expires_at_ms, (!time_off).then_some(1000));
            assert_eq!(f.core.grant_expiry_deadline_ms(), grant.expires_at_ms);
            assert_eq!(grant.contains_time(1000), time_off);
            assert!(f.core.review_grant_extension("same", grant, grant, 100).unwrap().is_none());
            assert_eq!(f.core.grant_extension_review(100).is_err(), time_off);
            assert!(reviews.insert(f.core.reviewed_replacement_digest().unwrap().hex()));
            if mode == Mode::Paper && !principal_off && !time_off {
                // Independent canonical JSON fixture digests from the original finite shape.
                assert_eq!(receipt.command_digest.hex(),
                    "86890c137a0bb3b05a5660f0139ad412bcbb0e161f17f672541d43f6b0a86004");
                assert_eq!(Digest::of_json(&grant.to_json()).hex(),
                    "4aeaa1eb3b53b6c56f5d2d47c31ab0b02763609e2ed7aa016714ac2f4f4e0d57");
            }
            for owner in ["A", "B"] {
                let draw = committed(&mut f, allocate(&format!("fund-{owner}"), owner, "800", "main-task"));
                assert_eq!(draw.effect.get("remaining_principal"), Some(&f.core.capital().remaining_principal_json()));
                committed(&mut f, activate(&format!("run-{owner}"), owner, 1, None));
            }
            spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
            spot_trade(&mut f, "A", 2, Side::Sell, "100", "0");
            assert_eq!(free(&f, "desk-tickets"), cash("8400"));
            assert_eq!(f.core.capital().allocated_principal(), cash("1600"));
            assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(Cash::ZERO));
            assert_eq!(f.core.capital().remaining_principal(), (!principal_off).then(|| cash("400")));
            let expected = if principal_off { off() } else { Json::str("400") };
            assert_eq!(f.core.capital().to_json().get("remaining_principal"), Some(&expected));
            deny_at(&mut f, allocate("task-full", "C", "0.00000001", "main-task"), 101);
            for owner in ["A", "B"] {
                let id = strategy(owner);
                assert!(f.core.capital().active_contract(&id, 499).is_some());
                assert!(f.core.capital().active_contract(&id, 500).is_none());
                assert!(f.core.observe_desk_expiry(&id, 500, &f.logical, &f.mono).unwrap());
                assert!(f.core.capital().active_contract(&id, 499).is_none());
            }
            assert_eq!(f.core.observe_grant_expiry(1000, &f.logical, &f.mono).unwrap(), !time_off);
            assert_eq!(f.core.capital().grant_expired(), !time_off);
            assert_eq!(f.core.capital().confirmed_grant().is_some(), time_off);
            if time_off {
                assert!(!f.core.observe_grant_expiry(i64::MAX as u64, &f.logical, &f.mono).unwrap());
                committed(&mut f, command("revoke", "REVOKE"));
            }
            deny_at(&mut f, give_back("stale-delegation", "A", "1"), 100);
            assert!(f.core.capital().confirmed_grant().is_none());
            assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("15000"));
            replay(&mut f, &opening);
        }
        assert_eq!(reviews.len(), 4);
    }
}

#[test]
fn g6_only_exact_off_on_an_isolated_controlled_spot_desk_is_accepted() {
    let row = terms(Mode::Paper, false, false);
    for key in ["principal_limit", "expires_at_ms"] {
        assert!(CapitalGrant::read(&without(row.clone(), key)).is_err());
        for bad in [
            Json::Null, Json::int(0), Json::str("0"), Json::Bool(false), Json::str("OFF"),
            Json::array(vec![]), Json::object(), off().set("mode", Json::str("off")),
            off().set("mode", Json::str("FINITE")), off().set("value", Json::Null),
        ] {
            assert!(CapitalCommand::from_json(&row.clone().set(key, bad)).is_err());
        }
        for invalid in [
            without(row.clone(), "principal_source"),
            row.clone().set("principal", Json::str("other")),
            row.clone().set("account_liability", Json::str("FULL_USD_M_WALLET")),
            terms(Mode::Live, false, false),
            poly_recovery::authority(Mode::Paper)
                .set("instruments", Json::array(vec![Json::str("PM.YES")])),
        ] {
            let mut typed = CapitalCommand::from_json(&invalid).unwrap();
            assert!(CapitalCommand::from_json(&invalid.set(key, off())).is_err());
            let CapitalAction::Authorize(grant) = &mut typed.action else { panic!() };
            if key == "principal_limit" { grant.principal_limit = None; }
            else { grant.expires_at_ms = None; }
            assert!(grant.validate_new_principal_limits(cash("100000")).is_err());
            let mut f = desk_fixture();
            let opening = f.core.to_state_json();
            assert!(f.core.preflight_capital_command(&typed, 100).is_err());
            assert!(f.core.propose_capital_command(&typed, 100, &f.logical, &f.mono).is_err());
            assert_eq!(f.core.to_state_json(), opening);
        }
    }
    let mut live = desk_mode(Mode::Live);
    deny_at(&mut live, terms(Mode::LiveControlled, true, true), 100);
    let mut f = desk_fixture();
    let placeholder = "999999999999999999.99999999";
    deny_at(&mut f, terms(Mode::Paper, false, true).set("principal_limit", Json::str(placeholder)), 100);
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.capital.cap = cash(placeholder);
    let mut large = desk_with_config(Mode::Paper, cfg);
    let value = desk_grant("1", placeholder, true)
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set("principal_limit", off());
    deny_at(&mut large, value, 100);
    let max = terms(Mode::Paper, true, false).set("expires_at_ms", Json::int(i64::MAX));
    committed(&mut f, max);
    assert_eq!(f.core.grant_expiry_deadline_ms(), Some(i64::MAX as u64));
    assert!(f.core.observe_grant_expiry(i64::MAX as u64, &f.logical, &f.mono).unwrap());
}

fn second_task(row: Json) -> Json {
    let limits = row.get("task_limits").unwrap().clone();
    let task = limits.get("main-task").unwrap().clone()
        .set("allow_additional_principal", Json::Bool(false));
    let source = row.get("principal_source").unwrap().clone();
    let scope = source.get("strategies_by_task").unwrap().clone()
        .set("second-task", Json::array(vec![Json::str("D")]));
    row.set("task_limits", limits.set("second-task", task))
        .set("principal_source", source.set("strategies_by_task", scope))
}

#[test]
fn g6_off_still_enforces_aggregate_account_cap_task_ceiling_return_holds_and_stop() {
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.capital.cap = cash("2000");
    let mut f = desk_with_config(Mode::LiveControlled, cfg);
    let opening = f.core.to_state_json();
    let grant = second_task(terms(Mode::LiveControlled, true, true));
    committed(&mut f, grant);
    committed(&mut f, allocate("first", "A", "1600", "main-task"));
    deny_at(&mut f, transfer("task", "ADD_PRINCIPAL", "A", "1"), 101);
    deny_at(&mut f, allocate("over", "D", "400.00000001", "second-task"), 101);
    let receipt = pending(&mut f, give_back("give", "A", "100"));
    assert_eq!(f.core.capital().remaining_principal(), None);
    assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(Cash::ZERO));
    assert_eq!(free(&f, "desk-tickets"), cash("8400"));
    let draw = allocate("second", "D", "500", "second-task");
    deny_at(&mut f, draw.clone(), 101);
    let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    restored.ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id).unwrap();
    ack(&mut f, &receipt);
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    assert_eq!(free(&f, "desk-tickets"), cash("8500"));
    committed(&mut f, draw);
    assert_eq!(f.core.capital().allocated_principal(), cash("2000"));
    deny_at(&mut f, transfer("account", "ADD_PRINCIPAL", "A", "0.00000001"), 101);
    committed(&mut f, give_back("free", "A", "100"));
    let permitted = transfer("stopped", "ADD_PRINCIPAL", "A", "100");
    f.core.preflight_capital_command(&CapitalCommand::from_json(&permitted).unwrap(), 101).unwrap();
    f.core.stop("operator stop", &f.logical, &f.mono).unwrap();
    deny_at(&mut f, permitted, 101);
    committed(&mut f, command("revoke", "REVOKE"));
    assert_eq!(f.core.capital().allocated_principal(), cash("1900"));
    replay(&mut f, &opening);
}

#[test]
fn g6_manual_reserves_and_real_desk_cash_bound_off_even_with_unallocated_money() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let grant = grant_mode("12000", "12000", true, Mode::LiveControlled)
        .set("principal_limit", off()).set("expires_at_ms", off());
    committed(&mut f, grant);
    deny_at(&mut f, allocate("unallocated", "A", "10000.00000001", "main-task"), 101);
    assert!(manual(&mut f, "manual-hold", "8000").is_some());
    assert_eq!(f.core.capital().allocated_principal(), Cash::ZERO);
    assert_eq!(f.core.capital().remaining_principal_json(), off());
    deny_at(&mut f, allocate("reserved", "A", "3000", "main-task"), 101);
    let available = free(&f, "desk-tickets");
    assert!(available.is_positive() && available < cash("3000"));
    let funded = pending(&mut f, allocate("actual", "A", &available.to_canonical(), "main-task"));
    assert_eq!(free(&f, "A"), Cash::ZERO);
    assert_eq!(free(&f, "desk-tickets"), Cash::ZERO);
    ack(&mut f, &funded);
    assert_eq!(free(&f, "A"), available);
    assert_eq!(f.core.capital().allocated_principal(), available);
    assert_eq!(f.core.ledger().unallocated(&asset("USDT")), cash("5000"));
    assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("15000"));
    replay(&mut f, &opening);
}

#[test]
fn g6_renewal_task_addition_and_extension_cannot_change_either_mode() {
    for (principal_off, time_off) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        let row = terms(Mode::Paper, principal_off, time_off);
        committed(&mut f, row.clone());
        let current = f.core.capital().confirmed_grant().unwrap().clone();
        let prior = f.core.reviewed_replacement_digest().unwrap();
        for (p, t) in [(!principal_off, time_off), (principal_off, !time_off)] {
            let changed = terms(Mode::Paper, p, t);
            assert!(submit(&mut f, changed.clone()).is_err());
            let mut typed = CapitalGrant::read(&changed).unwrap();
            if !t { typed.expires_at_ms = Some(2000); }
            assert!(f.core.review_grant_extension("change", &current, &typed, 101).is_err());
            let renewal = changed.set("grant_generation", Json::int(2))
                .set("command_id", Json::str("replacement"))
                .set("reviewed_replacement_digest", Json::str(prior.hex()));
            let renewal = if t { renewal } else { renewal.set("expires_at_ms", Json::int(2000)) };
            let next = CapitalGrant::read(&renewal).unwrap();
            assert!(current.validate_renewal(&next).is_err());
            assert!(current.validate_expired_renewal(&next).is_err());
            deny_at(&mut f, renewal.clone(), 101);
            let addition = second_task(renewal);
            let next = CapitalGrant::read(&addition).unwrap();
            assert!(current.validate_task_addition(&next).is_err());
            deny_at(&mut f, addition.set("reviewed_replacement_digest",
                Json::str(next.task_addition_digest(prior).hex())), 101);
        }
        if !time_off {
            let mut extended = current.clone();
            extended.expires_at_ms = Some(2000);
            let request = f.core.review_grant_extension("extend", &current, &extended, 101).unwrap().unwrap();
            let CapitalSubmission::Pending(receipt) = f.core.propose_grant_extension(
                &request, &current.principal, current.credential_binding, 102, &f.logical, &f.mono,
            ).unwrap() else { panic!() };
            assert_eq!(f.core.grant_expiry_deadline_ms(), Some(1000));
            if principal_off {
                let pending = f.core.to_state_json();
                let capital = pending.get("book_authority_v2").unwrap().clone();
                assert!(EconomicCore::from_state_json(&pending).is_ok());
                let downgraded = without(capital, "extension_intent");
                assert!(EconomicCore::from_state_json(&with_capital(&pending, downgraded)).is_err());
            }
            assert!(f.core.ack_grant_extension_intent(
                receipt.epoch, receipt.sequence, receipt.event_id, 103, &f.logical, &f.mono,
            ).unwrap().is_none());
            assert_eq!(f.core.capital().confirmed_grant(), Some(&current));
            let (epoch, seq, id) = f.core.pending_capital_ack_target().unwrap();
            f.core.ack_capital_command(epoch, seq, id).unwrap();
            assert_eq!(f.core.capital().confirmed_grant(), Some(&extended));
        }
        replay(&mut f, &opening);
    }
}

#[test]
fn g6_off_requires_its_own_authorization_and_snapshot_receipt() {
    for (principal_off, time_off) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        let row = terms(Mode::Paper, principal_off, time_off);
        committed(&mut f, row);
        let event = f.core.drain_events().remove(0);
        let switched = principal_off || time_off;
        let schema = if switched { "myrmeon-capital-authorization/2" } else { "myrmeon-capital-authorization/1" };
        assert_eq!(event.payload.str_field("schema"), Ok(schema));
        for other in ["myrmeon-capital-authorization/1", "myrmeon-capital-authorization/2",
            "myrmeon-capital-management/6"] {
            if other == schema || !switched && other == "myrmeon-capital-management/6" { continue; }
            let mut bad = event.clone();
            bad.payload = bad.payload.set("schema", Json::str(other));
            if other == "myrmeon-capital-management/6" {
                let effect = bad.payload.get("effect").unwrap().clone();
                let legacy = without(without(effect, "financial_revision_before"), "financial_revision_after");
                bad.payload = bad.payload.set("effect", legacy);
            }
            bad.payload_digest = Digest::of_json(&bad.payload);
            bad.event_id = bad.compute_event_id();
            let mut replayed = EconomicCore::from_state_json(&opening).unwrap();
            assert!(replayed.replay_event(&bad).is_err());
            assert_eq!(replayed.to_state_json(), opening);
        }
        let snapshot = f.core.to_state_json();
        let capital = snapshot.get("book_authority_v2").unwrap();
        assert_eq!(capital.str_field("schema"), Ok(if switched {
            "myrmeon-capital-state/6"
        } else {
            "myrmeon-capital-state/4"
        }));
        let wrong = terms(Mode::Paper, principal_off, !time_off);
        let wrong_grant = CapitalGrant::read(&wrong).unwrap().to_json();
        let changed = capital.clone().set("grant", wrong_grant);
        assert!(EconomicCore::from_state_json(&with_capital(&snapshot, changed.clone())).is_err());
        // Re-tagging old state and copying the edited terms still leaves the
        // original command digest in its receipt.
        let forged = changed.set("schema", Json::str("myrmeon-capital-state/6"))
            .set("switched_authorization", wrong);
        assert!(EconomicCore::from_state_json(&with_capital(&snapshot, forged)).is_err());
        if switched {
            let legacy = without(capital.clone(), "switched_authorization")
                .set("schema", Json::str("myrmeon-capital-state/4"));
            assert!(EconomicCore::from_state_json(&with_capital(&snapshot, legacy)).is_err());
            committed(&mut f, command("close", "REVOKE"));
            let closed = f.core.to_state_json();
            let altered = closed.get("book_authority_v2").unwrap().clone()
                .set("grant", capital.get("grant").unwrap().clone());
            assert!(EconomicCore::from_state_json(&with_capital(&closed, altered)).is_err());
        }
        if time_off {
            let expired = capital.clone().set("expired_grant_generation", Json::int(1))
                .set("grant_expired", Json::Bool(true));
            assert!(EconomicCore::from_state_json(&with_capital(&snapshot, expired)).is_err());
        }
    }
}

#[test]
fn g6_time_off_allows_a_later_finite_contract_and_preserves_reviewed_exit() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, terms(Mode::LiveControlled, true, true));
    committed(&mut f, allocate("fund", "A", "800", "main-task"));
    let row = activate("run", "A", 1, None);
    let contract = row.get("contract").unwrap().clone();
    assert!(submit(&mut f, row.clone().set("contract", contract.clone().set("expires_at_ms", off()))).is_err());
    committed(&mut f, row.set("contract", contract.set("expires_at_ms", Json::int(2000))));
    assert!(!f.core.observe_grant_expiry(1500, &f.logical, &f.mono).unwrap());
    assert!(f.core.capital().active_contract(&strategy("A"), 1500).is_some());
    let revoke = CapitalCommand::from_json(&command("revoke", "REVOKE")).unwrap();
    let CapitalSubmission::Pending(r) = f.core.propose_capital_command(
        &revoke, 1501, &f.logical, &f.mono,
    ).unwrap() else { panic!() };
    ack(&mut f, &r);
    assert!(f.core.capital().active_contract(&strategy("A"), 1502).is_none());
    assert!(!f.core.capital().grant_expired());
    let exit = reviewed_exit(&f, "800").set("expires_at_ms", Json::int(2100));
    deny_at(&mut f, exit.clone(), 1999);
    let request = CapitalCommand::from_json(&exit).unwrap();
    let CapitalSubmission::Pending(receipt) = f.core.propose_capital_command(
        &request, 2000, &f.logical, &f.mono,
    ).unwrap() else { panic!() };
    assert_eq!(free(&f, "desk-tickets"), cash("9200"));
    ack(&mut f, &receipt);
    assert_eq!(free(&f, "desk-tickets"), cash("10000"));
    assert_eq!(f.core.capital().allocated_principal(), Cash::ZERO);
    assert!(f.core.capital().confirmed_grant().is_none());
    replay(&mut f, &opening);
}
