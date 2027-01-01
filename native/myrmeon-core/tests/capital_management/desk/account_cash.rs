//! Account-funded strategies reserve in the same Core turn as their orders.
use super::*;

fn activation(owner: &str, generation: i64, task: &str) -> Json {
    let cmd = activate(
        &format!("run-{owner}-{generation}"),
        owner,
        generation,
        None,
    );
    let definition = Json::object()
        .set("manifest", Json::object())
        .set("program", Json::object())
        .set("desk_limits_v2", limits("20"))
        .set("shared_quote_v1", Json::str("ACCOUNT_FREE"))
        .set("account_task_v1", Json::str(task));
    let contract = cmd
        .get("contract")
        .unwrap()
        .clone()
        .set("definition", definition);
    cmd.set("contract", contract)
}

fn view(f: &Fixture, owner: &str) -> Json {
    f.core
        .capital_book_view(&strategy(owner), &BTreeMap::new())
        .unwrap()
}

#[test]
fn zero_at_activation_then_serialize_competing_reservations_and_replay() {
    for (first, second) in [("A", "B"), ("B", "A")] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        committed(&mut f, desk_grant("50", "20.02", false));
        for owner in ["A", "B"] {
            let cmd = activation(owner, 1, "main-task");
            let receipt = pending(&mut f, cmd.clone());
            assert_eq!(receipt.effect.get("credits"), Some(&Json::array(vec![])));
            assert_eq!(free(&f, owner), Cash::ZERO);
            assert_eq!(free(&f, "desk-tickets"), cash("10000"));
            assert_eq!(view(&f, owner).str_field("order_cash_capacity"), Ok("0"));
            assert!(f
                .core
                .capital()
                .confirmed_contract(&strategy(owner))
                .is_none());
            ack(&mut f, &receipt);
            assert_eq!(
                submit(&mut f, cmd).unwrap(),
                CapitalSubmission::Durable(receipt)
            );
            let row = view(&f, owner);
            assert_eq!(row.str_field("account_task_v1"), Ok("main-task"));
            assert_eq!(row.str_field("order_cash_capacity"), Ok("20.02"));
            assert_eq!(row.str_field("spendable_cash"), Ok("10000"));
        }
        assert_snapshot_field_rejected(
            &f.core,
            &["book_authority_v2", "allocations", "0", "revolving"],
            "account_free_v1",
            None,
        );
        assert_eq!(f.core.capital().allocated_principal(), Cash::ZERO);
        assert_eq!(f.core.capital().committed_task_principal("main-task"), None);
        assert_eq!(
            admit_spot(&mut f, first, 1, Side::Buy, "21")
                .disposition
                .code(),
            Some("RISK_LIMIT")
        );
        let admitted = admit_spot(&mut f, first, 2, Side::Buy, "15");
        assert_eq!(admitted.disposition, Disposition::Accepted);
        let order = &admitted.order_refs[0];
        assert_eq!(order.reserved_cash, cash("15.015"));
        let owner = f
            .core
            .capital()
            .order_owner(&order.logical_order_id)
            .unwrap();
        assert_eq!(owner.strategy, strategy(first));
        assert_eq!(owner.allocation_id, first);
        assert_eq!(
            admit_spot(&mut f, first, 2, Side::Buy, "15").disposition,
            Disposition::Duplicate
        );
        assert_eq!(
            view(&f, second).str_field("order_cash_capacity"),
            Ok("5.005")
        );
        assert_eq!(
            admit_spot(&mut f, second, 3, Side::Buy, "6")
                .disposition
                .code(),
            Some("CAPITAL_AUTHORIZATION")
        );
        assert_eq!(free(&f, "desk-tickets"), cash("9984.985"));
        assert_eq!(
            admit_spot(&mut f, second, 4, Side::Buy, "5").disposition,
            Disposition::Accepted
        );
        assert_eq!(view(&f, first).str_field("order_cash_capacity"), Ok("0"));
        assert_eq!(free(&f, "desk-tickets"), cash("9979.98"));
        assert_eq!(
            f.core.ledger().total(&asset("USDT")).unwrap(),
            cash("15000")
        );
        replay(&mut f, &opening);
    }
}

#[test]
fn loss_and_recovery_are_book_performance_without_retiring_the_contract() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("50", "50", false));
    committed(&mut f, activation("A", 1, "main-task"));
    committed(&mut f, activation("B", 1, "main-task"));
    spot_trade(&mut f, "A", 1, Side::Buy, "15", "0.01");
    spot_trade(&mut f, "A", 2, Side::Sell, "14", "0.01");
    assert_eq!(flat_profit(&f, "A"), "-1.02");
    assert_eq!(flat_profit(&f, "B"), "0");
    assert_eq!(free(&f, "desk-tickets"), cash("9998.98"));
    assert_eq!(view(&f, "A").str_field("shared_net"), Ok("1.02"));
    assert_eq!(view(&f, "A").str_field("book_realized_profit"), Ok("-1.02"));
    assert_eq!(view(&f, "B").str_field("spendable_cash"), Ok("9998.98"));
    let mut history = f.core.drain_events();
    replay_history(&f, &opening, &history);
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    spot_trade(&mut f, "A", 3, Side::Buy, "15", "0.01");
    spot_trade(&mut f, "A", 4, Side::Sell, "17", "0.01");
    assert_eq!(flat_profit(&f, "A"), "0.96");
    assert_eq!(view(&f, "A").str_field("shared_net"), Ok("0"));
    assert_eq!(view(&f, "B").str_field("spendable_cash"), Ok("10000.96"));
    assert_eq!(free(&f, "desk-tickets"), cash("10000"));
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
}

#[test]
fn prediction_partial_duplicate_cancel_preserves_inventory_and_returns_only_free_quote() {
    let mut f = poly_recovery::wallet(Mode::Paper);
    let opening = f.core.to_state_json();
    committed(&mut f, poly_recovery::authority(Mode::Paper));
    committed(&mut f, activation("A", 1, "main-task"));
    committed(&mut f, activation("B", 1, "main-task"));
    let mut p = make_proposal(
        &f,
        &strategy("A"),
        1,
        Side::Buy,
        "0.5",
        "10",
        Product::PredictionClaim,
        "PM.YES",
    );
    if let myrmeon_core::event::Action::PlaceIoc { venue, .. } = &mut p.actions[0] {
        *venue = VenueId::new("polymarket").unwrap();
    }
    let receipt = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let order = &receipt.order_refs[0];
    let mut fill = fill_report(
        &f,
        order,
        VenueReportKind::PartiallyFilled,
        "4",
        "0.5",
        "0.001",
        "partial",
        "PM.YES",
    );
    fill.venue = order.venue.clone();
    fill.fee_asset = asset("pUSD");
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let mut history = f.core.drain_events();
    replay_history(&f, &opening, &history);
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    let mut cancel = fill;
    cancel.kind = VenueReportKind::Canceled;
    cancel.native_trade_id = None;
    cancel.fee = Cash::ZERO;
    f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
    assert_eq!(free(&f, "desk-tickets"), cash("997.999"));
    assert_eq!(view(&f, "B").str_field("spendable_cash"), Ok("997.999"));
    assert_eq!(view(&f, "B").str_field("order_cash_capacity"), Ok("498"));
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("A"))
            .unwrap()
            .assets
            .balance(&asset("PM.YES"))
            .free,
        cash("4")
    );
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("B"))
            .unwrap()
            .assets
            .balance(&asset("PM.YES"))
            .free,
        Cash::ZERO
    );
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
}

#[test]
fn distinct_tasks_share_a_grant_ceiling_but_cannot_exchange_book_ownership() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    let grant = desk_grant("20", "20", false);
    let limits = grant.get("task_limits").unwrap().clone();
    let second = limits.get("main-task").unwrap().clone();
    let scope = grant.get("principal_source").unwrap().clone().set(
        "strategies_by_task",
        Json::object()
            .set("main-task", Json::array(vec![Json::str("A")]))
            .set("second-task", Json::array(vec![Json::str("B")])),
    );
    committed(
        &mut f,
        grant
            .set("task_limits", limits.set("second-task", second))
            .set("principal_source", scope),
    );
    assert!(submit(&mut f, activation("B", 1, "main-task")).is_err());
    committed(&mut f, activation("A", 1, "main-task"));
    committed(&mut f, activation("B", 1, "second-task"));
    assert_eq!(
        admit_spot(&mut f, "A", 1, Side::Buy, "12").disposition,
        Disposition::Accepted
    );
    assert_eq!(view(&f, "B").str_field("order_cash_capacity"), Ok("7.988"));
    assert_eq!(
        admit_spot(&mut f, "B", 2, Side::Buy, "8")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
    assert_eq!(
        admit_spot(&mut f, "B", 3, Side::Buy, "7").disposition,
        Disposition::Accepted
    );
    assert_eq!(free(&f, "desk-tickets"), cash("9980.981"));
    replay(&mut f, &opening);
}

#[test]
fn mixed_funding_respects_one_task_in_both_admission_orders() {
    for (first, second) in [("A", "B"), ("B", "A")] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        committed(&mut f, desk_grant("50", "20", true));
        committed(&mut f, allocate("private", "B", "20", "main-task"));
        committed(&mut f, activate("dedicated", "B", 1, None));
        committed(&mut f, activation("A", 1, "main-task"));
        assert_eq!(
            admit_spot(&mut f, first, 1, Side::Buy, "15").disposition,
            Disposition::Accepted
        );
        assert_eq!(
            f.core.order_cash_capacity(&strategy(second)).unwrap(),
            cash("4.985")
        );
        assert_eq!(
            admit_spot(&mut f, second, 2, Side::Buy, "5")
                .disposition
                .code(),
            Some("CAPITAL_AUTHORIZATION")
        );
        assert_eq!(
            admit_spot(&mut f, second, 3, Side::Buy, "4").disposition,
            Disposition::Accepted
        );
        let dedicated_free = if first == "B" { "4.985" } else { "15.996" };
        assert_eq!(free(&f, "B"), cash(dedicated_free));
        replay(&mut f, &opening);
    }
}

#[test]
fn manual_reservations_reduce_account_room_even_when_task_room_is_larger() {
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.capital.cap = cash("120");
    let mut f = desk_with_config(Mode::LiveControlled, cfg);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        grant_mode("120", "100", false, Mode::LiveControlled),
    );
    committed(&mut f, activation("A", 1, "main-task"));
    let held = manual(&mut f, "desk-hold", "105").unwrap();
    let remaining = cash("120").checked_sub(held.reserved_cash).unwrap();
    assert_eq!(
        f.core.order_cash_capacity(&strategy("A")).unwrap(),
        remaining
    );
    assert_eq!(
        admit_spot(&mut f, "A", 1, Side::Buy, "15")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
    assert_eq!(
        admit_spot(&mut f, "A", 2, Side::Buy, "14").disposition,
        Disposition::Accepted
    );
    assert_eq!(
        f.core.order_cash_capacity(&strategy("A")).unwrap(),
        remaining.checked_sub(cash("14.014")).unwrap()
    );
    replay(&mut f, &opening);
}

#[test]
fn generation_and_task_stay_bound_without_reclassifying_a_dedicated_book() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("100", "100", true));
    committed(&mut f, allocate("dedicated", "B", "30", "main-task"));
    assert!(submit(&mut f, activation("B", 1, "main-task")).is_err());
    assert!(submit(&mut f, activation("A", 1, "unapproved")).is_err());
    assert!(submit(&mut f, activation("outside", 1, "main-task")).is_err());
    assert!(submit(&mut f, desk_activation("legacy", "A", limits("20"))).is_err());
    committed(&mut f, activation("A", 1, "main-task"));
    assert_eq!(view(&f, "A").str_field("spendable_cash"), Ok("9970"));
    assert!(f
        .core
        .observe_desk_expiry(&strategy("A"), 500, &f.logical, &f.mono)
        .unwrap());
    assert!(submit(&mut f, transfer("dedicate", "ADD_PRINCIPAL", "A", "10")).is_err());
    assert!(submit(&mut f, activation("A", 2, "unapproved")).is_err());
    assert!(submit(&mut f, activate("replace", "A", 2, None)).is_err());
    committed(&mut f, activation("A", 2, "main-task"));
    spot_trade(&mut f, "A", 1, Side::Buy, "10", "0");
    assert_eq!(free(&f, "B"), cash("30"));
    assert_eq!(free(&f, "desk-tickets"), cash("9960"));
    replay(&mut f, &opening);
}

fn addition(f: &Fixture, id: &str, task: &str) -> Json {
    let grant = f.core.capital().confirmed_grant().unwrap();
    let row = activation(id, 1, task);
    let contract = row.get("contract").unwrap().clone();
    let terms = Json::object()
        .set("task_id", Json::str(task))
        .set("strategy_id", Json::str(id))
        .set(
            "grant_sha256",
            Json::str(Digest::of_json(&grant.to_json()).hex()),
        );
    let definition = contract
        .get("definition")
        .unwrap()
        .clone()
        .set("add_strategy_v1", terms);
    row.set("contract", contract.set("definition", definition))
}

#[test]
fn strategy_addition_preserves_running_books_holds_and_exact_replay() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("50", "20.02", false));
    committed(&mut f, activation("A", 1, "main-task"));
    let first = admit_spot(&mut f, "A", 1, Side::Buy, "15");
    let order = &first.order_refs[0];
    let id = order.logical_order_id;
    let original = f.core.capital().order_owner(&id).unwrap().clone();
    let current = f.core.capital().confirmed_grant().unwrap().clone();
    let a = f
        .core
        .capital()
        .active_contract(&strategy("A"), 101)
        .unwrap()
        .clone();
    let cmd = addition(&f, "D", "main-task");
    let stale = addition(&f, "E", "main-task");
    let before = f.core.semantic_digest();
    let prepared = prepared_command(&f, cmd.clone()).unwrap();
    f.core.preflight_capital_command(&prepared, 100).unwrap();
    assert_eq!(before, f.core.semantic_digest());
    let receipt = pending(&mut f, cmd.clone());
    assert_eq!(
        receipt.effect.uint_field("grant_generation"),
        Ok(current.generation)
    );
    assert_eq!(
        receipt
            .effect
            .get("add_strategy_v1")
            .unwrap()
            .str_field("strategy_id"),
        Ok("D")
    );
    assert_eq!(f.core.capital().confirmed_grant(), Some(&current));
    assert_eq!(
        f.core.capital().active_contract(&strategy("A"), 101),
        Some(&a)
    );
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("D"), 101)
        .is_none());
    assert_eq!(
        submit(&mut f, cmd.clone()).unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    let mut restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.capital().confirmed_grant(), Some(&current));
    restored
        .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
        .unwrap();
    ack(&mut f, &receipt);
    assert_eq!(f.core.semantic_digest(), restored.semantic_digest());
    assert_eq!(
        submit(&mut f, cmd).unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    assert!(submit(&mut f, stale).is_err());
    let mut expected = current.to_json();
    let scope = expected.get("principal_source").unwrap().clone().set(
        "strategies_by_task",
        Json::parse(r#"{"main-task":["A","B","C","D"]}"#).unwrap(),
    );
    expected = expected.set("principal_source", scope);
    assert_eq!(
        f.core.capital().confirmed_grant().unwrap().to_json(),
        expected
    );
    assert_eq!(
        f.core.capital().active_contract(&strategy("A"), 101),
        Some(&a)
    );
    assert_eq!(f.core.capital().order_owner(&id), Some(&original));
    assert_eq!(f.core.order(&id).unwrap().reserved_cash, cash("15.015"));
    assert_eq!(view(&f, "D").str_field("order_cash_capacity"), Ok("5.005"));
    assert_eq!(
        admit_spot(&mut f, "D", 2, Side::Buy, "6")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
    assert_eq!(
        admit_spot(&mut f, "D", 3, Side::Buy, "5").disposition,
        Disposition::Accepted
    );
    let mut history = f.core.drain_events();
    replay_history(&f, &opening, &history);
    let stale_revoke = addition(&f, "E", "main-task");
    committed(&mut f, command("revoke", "REVOKE"));
    assert!(submit(&mut f, stale_revoke).is_err());
    for owner in ["A", "D"] {
        assert!(f
            .core
            .capital()
            .active_contract(&strategy(owner), 101)
            .is_none());
    }
    let mut fill = fill_report(
        &f,
        order,
        VenueReportKind::Filled,
        "1",
        "15",
        "0.01",
        "late-a",
        "BTCUSDT",
    );
    fill.venue = order.venue.clone();
    for _ in 0..2 {
        f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    }
    assert_eq!(f.core.order(&id).unwrap().fills.len(), 1);
    assert_eq!(f.core.capital().order_owner(&id), Some(&original));
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
}

#[test]
fn strategy_addition_rejects_retargeting_duplicate_members_and_extra_permissions() {
    let mut f = desk_fixture();
    let row = desk_grant("50", "20", false);
    let tasks = row.get("task_limits").unwrap().clone();
    let second = tasks.get("main-task").unwrap().clone();
    let source = row.get("principal_source").unwrap().clone().set(
        "strategies_by_task",
        Json::parse(r#"{"main-task":["A"],"other":["B"]}"#).unwrap(),
    );
    committed(
        &mut f,
        row.set("task_limits", tasks.set("other", second))
            .set("principal_source", source),
    );
    let before = f.core.semantic_digest();
    let cmd = addition(&f, "D", "main-task");
    let contract = cmd.get("contract").unwrap().clone();
    let definition = contract.get("definition").unwrap().clone();
    let review = definition.get("add_strategy_v1").unwrap().clone();
    let amended = |terms| {
        cmd.clone()
            .set("contract", contract.clone().set("definition", terms))
    };
    for invalid in [
        activation("D", 1, "main-task"),
        addition(&f, "A", "main-task"),
        addition(&f, "B", "main-task"),
        addition(&f, "D", "unknown"),
        addition(&f, "desk-tickets", "main-task"),
        cmd.clone().set("grant_id", Json::str("other")),
        cmd.clone().set("grant_generation", Json::int(2)),
        cmd.clone()
            .set("contract", contract.clone().set("generation", Json::int(2))),
        cmd.clone().set(
            "contract",
            contract.clone().set("expires_at_ms", Json::int(1001)),
        ),
        amended(definition.clone().set("position_transfer", Json::object())),
        amended(
            definition
                .clone()
                .set("account_task_v1", Json::str("other")),
        ),
        amended(definition.clone().set(
            "add_strategy_v1",
            review.clone().set("strategy_id", Json::str("E")),
        )),
        amended(definition.clone().set(
            "add_strategy_v1",
            review.clone().set("principal_limit", Json::str("60")),
        )),
        amended(definition.clone().set(
            "add_strategy_v1",
            review.set("grant_sha256", Json::str(Digest::of(b"stale").hex())),
        )),
    ] {
        assert!(submit(&mut f, invalid).is_err());
        assert_eq!(f.core.semantic_digest(), before);
    }
    assert!(f
        .core
        .observe_grant_expiry(1000, &f.logical, &f.mono)
        .unwrap());
    assert!(submit(&mut f, cmd).is_err());
}

#[test]
fn strategy_addition_preserves_prior_extension_and_switched_authorization_proofs() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        desk_grant("50", "20", false).set(
            "principal_limit",
            Json::object().set("mode", Json::str("OFF")),
        ),
    );
    let mut history = Vec::new();
    for (id, deadline) in [("D", 1100), ("E", 1200)] {
        let stale = addition(&f, id, "main-task");
        let grant = f.core.capital().confirmed_grant().unwrap();
        let mut next = grant.clone();
        next.expires_at_ms = Some(deadline);
        let extension = f
            .core
            .review_grant_extension(id, grant, &next, 100)
            .unwrap()
            .unwrap();
        let CapitalSubmission::Pending(r) = f
            .core
            .propose_grant_extension(
                &extension,
                "private-operator",
                grant.credential_binding,
                100,
                &f.logical,
                &f.mono,
            )
            .unwrap()
        else {
            panic!()
        };
        f.core
            .ack_grant_extension_intent(r.epoch, r.sequence, r.event_id, 100, &f.logical, &f.mono)
            .unwrap();
        let (epoch, seq, event) = f.core.pending_capital_ack_target().unwrap();
        f.core.ack_capital_command(epoch, seq, event).unwrap();
        assert!(submit(&mut f, stale).is_err());
        let cmd = addition(&f, id, "main-task");
        committed(&mut f, cmd);
        assert_eq!(f.core.grant_expiry_deadline_ms(), Some(deadline));
        assert_eq!(f.core.capital().remaining_principal(), None);
        history.extend(f.core.drain_events());
        replay_history(&f, &opening, &history);
    }
    assert_snapshot_field_rejected(&f.core, &["book_authority_v2"], "strategy_additions", None);
    assert_snapshot_field_rejected(
        &f.core,
        &["book_authority_v2", "strategy_additions", "0"],
        "command_id",
        Some(Json::str("foreign")),
    );
    assert!(f
        .core
        .observe_desk_expiry(&strategy("D"), 500, &f.logical, &f.mono)
        .unwrap());
    committed(&mut f, activation("D", 2, "main-task"));
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
    committed(&mut f, command("revoke", "REVOKE"));
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
}
