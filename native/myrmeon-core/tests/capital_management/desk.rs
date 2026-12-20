use super::*;
use myrmeon_core::event::DomainEvent;
use myrmeon_core::{ids::VenueId, Mode};

fn desk_fixture() -> Fixture {
    desk_mode(Mode::Paper)
}
fn desk_mode(mode: Mode) -> Fixture {
    let mut f = spot_core();
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.descriptor.mode = mode;
    cfg.descriptor.venue = VenueId::new("binance").unwrap();
    f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
    f.strategy = strategy("desk-tickets");
    f.core
        .install_balance(&asset("USDT"), cash("15000"))
        .unwrap();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("10000"))
        .unwrap();
    f
}
fn desk_grant(limit: &str, task: &str, additional: bool) -> Json {
    grant_mode(limit, task, additional, Mode::Paper)
}
fn grant_mode(limit: &str, task: &str, additional: bool, mode: Mode) -> Json {
    grant(limit, additional, None)
        .set(
            "task_limits",
            Json::object().set(
                "main-task",
                Json::object()
                    .set("max_principal", Json::str(task))
                    .set("allow_additional_principal", Json::Bool(additional)),
            ),
        )
        .set(
            "principal_source",
            Json::object()
                .set("schema", Json::str("myrmeon-desk-principal/1"))
                .set("book", Json::str("desk-tickets"))
                .set("venue", Json::str("binance"))
                .set("product", Json::str("SPOT"))
                .set("mode", Json::str(mode.as_str()))
                .set("account", Json::str("acct-sim"))
                .set("settlement_asset", Json::str("USDT"))
                .set("rule", Json::str("REVOLVING"))
                .set(
                    "strategies_by_task",
                    Json::object().set(
                        "main-task",
                        Json::array(vec![Json::str("A"), Json::str("B"), Json::str("C")]),
                    ),
                ),
        )
}
fn transfer(id: &str, action: &str, book: &str, amount: &str) -> Json {
    command(id, action)
        .set("allocation_id", Json::str(book))
        .set("amount", Json::str(amount))
}
fn give_back(id: &str, book: &str, amount: &str) -> Json {
    transfer(id, "RETURN_PRINCIPAL", book, amount).set("other_cash", Json::str("0"))
}
fn free(f: &Fixture, owner: &str) -> Cash {
    f.core
        .ledger()
        .strategy(&strategy(owner))
        .unwrap()
        .assets
        .balance(&asset("USDT"))
        .free
}
fn replay(f: &mut Fixture, opening: &Json) {
    let events = f.core.drain_events();
    let expected = f.core.to_state_json();
    let restored = EconomicCore::from_state_json(&expected).unwrap();
    assert_eq!(restored.to_state_json(), expected);
    for _ in 0..2 {
        let mut replay = EconomicCore::from_state_json(opening).unwrap();
        for event in &events {
            let decoded =
                DomainEvent::from_json(&Json::parse(&event.to_json().canonical_string()).unwrap())
                    .unwrap();
            replay.replay_event(&decoded).unwrap();
        }
        assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    }
}

#[test]
fn grant_and_source_are_explicit_and_immutable() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("3000", "2000", true));
    assert_eq!(free(&f, "desk-tickets"), cash("10000"));
    assert!(submit(&mut f, allocate("not-approved", "D", "1", "main-task")).is_err());
    assert!(submit(
        &mut f,
        allocate("not-a-strategy", "desk-tickets", "1", "main-task")
    )
    .is_err());
    assert!(submit(
        &mut f,
        grant("3000", true, None)
            .set("command_id", Json::str("switch"))
            .set("grant_generation", Json::int(2))
    )
    .is_err());
    committed(&mut f, allocate("initial", "A", "800", "main-task"));
    assert_eq!(free(&f, "desk-tickets"), cash("9200"));
    assert_eq!(free(&f, "A"), cash("800"));
    assert_eq!(f.core.ledger().unallocated(&asset("USDT")), cash("5000"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2200"));
    assert_eq!(
        f.core.capital().remaining_task_principal("main-task"),
        Some(cash("1200"))
    );
    replay(&mut f, &opening);
}

fn manual(f: &mut Fixture, id: &str, cap: &str) -> Option<ApprovedOrderRef> {
    let terms = Json::parse(
        r#"{
        "schema":"myrmeon-order-request/2","account_scope":"acct-sim",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,
        "policy_version":1,"deadline_ns":"60000000000","wait_policy":"NO_WAIT"
    }"#,
    )
    .unwrap()
    .set("request_id", Json::str(id))
    .set(
        "order",
        Json::parse(
            r#"{
        "venue":"binance","product":"SPOT","instrument":"BTCUSDT",
        "side":"BUY","order_type":"MARKET","quantity_kind":"BASE",
        "quantity":"1","fee_upper_bps":10
    }"#,
        )
        .unwrap()
        .set("max_order", Json::str(cap)),
    );
    let confirm = Json::object()
        .set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    f.core
        .submit_personal_request(&terms, &confirm, &f.logical, &f.mono)
        .unwrap();
    let order = f
        .core
        .admit_personal_request(
            id,
            &f.strategy,
            1,
            Price::parse("100").unwrap(),
            &Default::default(),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    if order.is_none() {
        assert_eq!(
            f.core
                .personal_request(id)
                .unwrap()
                .str_field("reason")
                .unwrap(),
            "INSUFFICIENT_FUNDS"
        );
    }
    order
}

#[test]
fn reservations_and_returns_are_held_through_matching_ack() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    let allocated = pending(&mut f, allocate("initial", "A", "3000", "main-task"));
    assert_eq!(free(&f, "A"), Cash::ZERO);
    assert_eq!(free(&f, "desk-tickets"), cash("7000"));
    assert!(manual(&mut f, "manual-during-allocate", "8000").is_none());
    ack(&mut f, &allocated);
    let cmd = give_back("give", "A", "2500");
    let returned = pending(&mut f, cmd.clone());
    assert_eq!(free(&f, "A"), cash("500"));
    assert_eq!(free(&f, "desk-tickets"), cash("7000"));
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("15000")
    );
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert_eq!(
        f.core.capital().remaining_task_principal("main-task"),
        Some(Cash::ZERO)
    );
    assert!(submit(&mut f, allocate("early", "B", "1", "main-task")).is_err());
    assert!(f
        .core
        .ack_capital_command(returned.epoch, returned.sequence, allocated.event_id)
        .is_err());
    assert_eq!(pending(&mut f, cmd.clone()), returned);
    assert!(submit(&mut f, give_back("give", "A", "1")).is_err());
    let mut restart = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restart.capital().remaining_principal(), Cash::ZERO);
    restart
        .ack_capital_command(returned.epoch, returned.sequence, returned.event_id)
        .unwrap();
    assert_eq!(restart.capital().remaining_principal(), cash("2500"));
    assert!(manual(&mut f, "manual-during-return", "8000").is_none());
    ack(&mut f, &returned);
    assert_eq!(free(&f, "desk-tickets"), cash("9500"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2500"));
    assert_eq!(
        submit(&mut f, cmd).unwrap(),
        CapitalSubmission::Durable(returned)
    );
    assert!(manual(&mut f, "manual-after-return", "8000").is_some());
    assert!(submit(&mut f, allocate("too-much", "B", "2500", "main-task")).is_err());
    replay(&mut f, &opening);

    let mut f = desk_mode(Mode::LiveControlled);
    assert!(manual(&mut f, "manual-first", "8000").is_some());
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    assert!(submit(&mut f, allocate("overspend", "A", "3000", "main-task")).is_err());
}

#[test]
fn task_history_and_book_permissions_survive_zero_and_renewal() {
    for (task, book) in [(false, true), (true, false)] {
        let mut f = desk_fixture();
        committed(&mut f, desk_grant("5000", "4000", task));
        committed(
            &mut f,
            allocate("initial", "A", "3500", "main-task")
                .set("allow_additional_principal", Json::Bool(book)),
        );
        committed(&mut f, give_back("partial", "A", "1000"));
        assert_eq!(f.core.capital().remaining_principal(), cash("2500"));
        assert_eq!(
            f.core.capital().remaining_task_principal("main-task"),
            Some(cash("1500"))
        );
        committed(&mut f, give_back("full", "A", "2500"));
        assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
        committed(
            &mut f,
            desk_grant("5000", "4000", task)
                .set("command_id", Json::str("renew"))
                .set("grant_generation", Json::int(2)),
        );
        for row in [
            transfer("more", "ADD_PRINCIPAL", "A", "1"),
            allocate("alias", "A", "1", "main-task").set("allocation_id", Json::str("Alias")),
        ] {
            assert!(submit(&mut f, row.set("grant_generation", Json::int(2))).is_err());
        }
        assert_eq!(
            submit(
                &mut f,
                allocate("new", "B", "1", "main-task").set("grant_generation", Json::int(2))
            )
            .is_ok(),
            task
        );
    }
}

#[test]
fn hundred_rotations_reuse_only_durable_principal_and_the_original_books() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("3000", "3000", true));
    for i in 0..100 {
        for owner in ["A", "B"] {
            let id = format!("allocate-{owner}-{i}");
            let draw = if i == 0 {
                allocate(&id, owner, "3000", "main-task")
            } else {
                transfer(&id, "ADD_PRINCIPAL", owner, "3000")
            };
            committed(&mut f, draw);
            assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
            assert!(submit(
                &mut f,
                transfer("excess", "ADD_PRINCIPAL", owner, "0.00000001")
            )
            .is_err());
            committed(
                &mut f,
                give_back(&format!("return-{owner}-{i}"), owner, "3000"),
            );
            assert_eq!(free(&f, "desk-tickets"), cash("10000"));
            assert_eq!(
                f.core.ledger().total(&asset("USDT")).unwrap(),
                cash("15000")
            );
        }
    }
    assert_eq!(f.core.capital().allocations().count(), 2);
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.revolving.as_ref().unwrap().returned, cash("300000"));
    assert_eq!(a.principal_sources.as_ref().unwrap().added, cash("297000"));
    replay(&mut f, &opening);
}

fn admit_spot(f: &mut Fixture, owner: &str, slot: u32, side: Side, price: &str) -> DecisionReceipt {
    let mut proposal = make_proposal(
        f,
        &strategy(owner),
        slot,
        side,
        price,
        "1",
        Product::Spot,
        "BTCUSDT",
    );
    if let myrmeon_core::event::Action::PlaceIoc { venue, .. } = &mut proposal.actions[0] {
        *venue = VenueId::new("binance").unwrap();
    }
    f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap()
}
fn spot_trade(f: &mut Fixture, owner: &str, slot: u32, side: Side, price: &str, fee: &str) {
    let admitted = admit_spot(f, owner, slot, side, price);
    assert_eq!(admitted.disposition, Disposition::Accepted);
    let order = &admitted.order_refs[0];
    let mut report = fill_report(
        f,
        order,
        VenueReportKind::Filled,
        "1",
        price,
        fee,
        &format!("{owner}-{slot}"),
        "BTCUSDT",
    );
    report.venue = order.venue.clone();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
}
fn trading(f: &mut Fixture, amount: &str) {
    committed(f, desk_grant(amount, amount, true));
    committed(f, allocate("initial", "A", amount, "main-task"));
    committed(f, activate("run-A", "A", 1, None));
}
fn exit(f: &mut Fixture, row: Json) {
    let cmd = CapitalCommand::from_json(&row).unwrap();
    let CapitalSubmission::Pending(result) = f
        .core
        .propose_capital_command(&cmd, 600, &f.logical, &f.mono)
        .unwrap()
    else {
        panic!()
    };
    ack(f, &result);
}

#[test]
fn loss_stays_charged_after_a_returns_and_b_profits() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "3000");
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
    assert!(submit(&mut f, give_back("open", "A", "500")).is_err());
    spot_trade(&mut f, "A", 2, Side::Sell, "500", "0");
    assert!(submit(&mut f, give_back("active", "A", "2500")).is_err());
    exit(&mut f, give_back("part", "A", "1000"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.principal, cash("2000"));
    assert_eq!(a.managed_principal().unwrap(), cash("1500"));
    assert_eq!(a.revolving.as_ref().unwrap().loss, cash("500"));
    assert_eq!(a.net_inflow().unwrap(), cash("2000"));
    assert!(f
        .core
        .capital()
        .confirmed_contract(&strategy("A"))
        .is_none());
    exit(&mut f, give_back("rest", "A", "1500"));
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert_eq!(free(&f, "desk-tickets"), cash("9500"));
    assert!(submit(&mut f, allocate("over", "B", "2500.00000001", "main-task")).is_err());
    committed(&mut f, allocate("rotate", "B", "2500", "main-task"));
    committed(&mut f, activate("run-B", "B", 1, None));
    spot_trade(&mut f, "B", 3, Side::Buy, "1000", "0");
    spot_trade(&mut f, "B", 4, Side::Sell, "1500", "0");
    assert!(submit(&mut f, settle("no-policy", "B")).is_err());
    committed(&mut f, policy("policy", "B", 3000));
    committed(&mut f, settle("settlement", "B"));
    let b = f.core.capital().allocation("B").unwrap();
    assert_eq!(b.trading_limit().unwrap(), cash("2650"));
    assert_eq!(b.retained_profit, cash("350"));
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("15000")
    );
    replay(&mut f, &opening);
}

#[test]
fn same_book_recovery_cannot_repair_principal_or_manufacture_a_new_loss() {
    for further_loss in [false, true] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        trading(&mut f, "3000");
        for (slot, price) in [(1, "1000"), (2, "500"), (3, "1000"), (4, "1500")] {
            spot_trade(
                &mut f,
                "A",
                slot,
                if slot % 2 == 1 { Side::Buy } else { Side::Sell },
                price,
                "0",
            );
        }
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(a.trading_limit().unwrap(), cash("2500"));
        assert_eq!(
            a.revolving.as_ref().unwrap().protected_recovery,
            cash("500")
        );
        assert_eq!(free(&f, "A"), cash("3000"));
        assert_eq!(
            admit_spot(&mut f, "A", 5, Side::Buy, "2600")
                .disposition
                .code(),
            Some("CAPITAL_AUTHORIZATION")
        );
        if further_loss {
            spot_trade(&mut f, "A", 6, Side::Buy, "1000", "0");
            spot_trade(&mut f, "A", 7, Side::Sell, "900", "0");
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.trading_limit().unwrap(), cash("2400"));
            assert_eq!(
                a.revolving.as_ref().unwrap().protected_recovery,
                cash("500")
            );
            assert_eq!(free(&f, "A"), cash("2900"));
        } else {
            exit(
                &mut f,
                give_back("exit", "A", "2500").set("other_cash", Json::str("500")),
            );
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.net_inflow().unwrap(), Cash::ZERO);
            assert_eq!(a.principal, cash("500"));
            assert_eq!(free(&f, "desk-tickets"), cash("10000"));
            assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
            assert_eq!(f.core.capital().remaining_principal(), cash("2500"));
        }
        replay(&mut f, &opening);
    }
}
