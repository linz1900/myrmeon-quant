use super::*;
use myrmeon_core::event::DomainEvent;
use myrmeon_core::{ids::VenueId, Mode};

#[path = "desk_vectors.rs"]
mod vectors;

fn desk_fixture() -> Fixture {
    desk_mode(Mode::Paper)
}
fn desk_mode(mode: Mode) -> Fixture {
    desk_with_config(mode, config(Product::Spot, "BTCUSDT"))
}

fn desk_with_config(mode: Mode, mut cfg: myrmeon_core::core::EconomicCoreConfig) -> Fixture {
    let mut f = spot_core();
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
        .set("principal", Json::str("private-operator"))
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
                .set("rotation_tasks", Json::array(vec![Json::str("main-task")]))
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
fn check_desk(f: &Fixture, manual: &str, managed: &str, loss: &str, remaining: &str) {
    let capital = f.core.capital();
    let mut principal = Cash::ZERO;
    let mut charged = Cash::ZERO;
    for a in capital.allocations() {
        principal = principal
            .checked_add(a.managed_principal().unwrap())
            .unwrap();
        charged = charged
            .checked_add(a.revolving.as_ref().unwrap().loss)
            .unwrap();
    }
    assert_eq!(free(f, "desk-tickets"), cash(manual));
    assert_eq!(principal, cash(managed));
    assert_eq!(charged, cash(loss));
    assert_eq!(capital.remaining_principal(), cash(remaining));
    assert_eq!(
        capital.remaining_task_principal("main-task"),
        Some(cash(remaining))
    );
    assert_eq!(capital.grant().unwrap().grant.generation, 1);
}

fn replay(f: &mut Fixture, opening: &Json) {
    let events = f.core.drain_events();
    replay_history(f, opening, &events);
}

fn replay_history(f: &Fixture, opening: &Json, events: &[DomainEvent]) {
    let expected = f.core.to_state_json();
    let restored = EconomicCore::from_state_json(&expected).unwrap();
    assert_eq!(restored.to_state_json(), expected);
    for image in [
        f.core.recovery_image().unwrap(),
        f.core.compact_recovery_image().unwrap(),
    ] {
        assert_eq!(
            EconomicCore::from_recovery_image(image)
                .unwrap()
                .semantic_digest(),
            f.core.semantic_digest()
        );
    }
    for _ in 0..2 {
        let mut replay = EconomicCore::from_state_json(opening).unwrap();
        for event in events {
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
    manual_side(f, id, cap, Side::Buy)
}

fn manual_side(f: &mut Fixture, id: &str, cap: &str, side: Side) -> Option<ApprovedOrderRef> {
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
        .set("side", Json::str(side.as_str()))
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
fn last_task_capacity_can_only_be_reserved_once_across_restart() {
    for (winner, loser) in [("B", "C"), ("C", "B")] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        committed(&mut f, desk_grant("5000", "4000", true));
        committed(&mut f, allocate("initial", "A", "3500", "main-task"));
        committed(&mut f, give_back("release", "A", "1000"));
        let first = allocate("first", winner, "1500", "main-task");
        let second = allocate("second", loser, "1500", "main-task");
        let receipt = pending(&mut f, first.clone());
        assert!(submit(&mut f, second.clone()).is_err());
        assert_eq!(free(&f, winner), Cash::ZERO);
        assert_eq!(free(&f, "desk-tickets"), cash("6000"));
        let mut restart = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        restart
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap();
        assert!(restart
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap()
            .is_none());
        ack(&mut f, &receipt);
        assert_eq!(restart.semantic_digest(), f.core.semantic_digest());
        assert_eq!(
            submit(&mut f, first).unwrap(),
            CapitalSubmission::Durable(receipt)
        );
        assert!(submit(&mut f, second.set("amount", Json::str("0.00000001"))).is_err());
        assert!(submit(&mut f, allocate("first", winner, "1", "main-task")).is_err());
        assert_eq!(free(&f, winner), cash("1500"));
        assert_eq!(free(&f, "desk-tickets"), cash("6000"));
        assert!(f.core.capital().allocation(loser).is_none());
        assert_eq!(f.core.capital().remaining_principal(), cash("1000"));
        assert_eq!(
            f.core.capital().remaining_task_principal("main-task"),
            Some(Cash::ZERO)
        );
        replay(&mut f, &opening);
    }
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
    check_desk(&f, "10000", "0", "0", "3000");
    for i in 0..100 {
        for owner in ["A", "B"] {
            let id = format!("allocate-{owner}-{i}");
            let draw = if i == 0 {
                allocate(&id, owner, "3000", "main-task")
            } else {
                transfer(&id, "ADD_PRINCIPAL", owner, "3000")
            };
            committed(&mut f, draw);
            check_desk(&f, "7000", "3000", "0", "0");
            assert_eq!(free(&f, owner), cash("3000"));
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
            check_desk(&f, "10000", "0", "0", "3000");
            assert_eq!(free(&f, owner), Cash::ZERO);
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
    proposal.trigger_key.mode = f.core.config().descriptor.mode;
    proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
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
    // B04 assumes zero fees, including the reserve at admission.
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.fee_bps = myrmeon_core::fixed::Bps(0);
    let mut f = desk_with_config(Mode::Paper, cfg);
    let opening = f.core.to_state_json();
    trading(&mut f, "3000");
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
    assert!(submit(&mut f, give_back("open", "A", "500")).is_err());
    spot_trade(&mut f, "A", 2, Side::Sell, "500", "0");
    assert!(submit(&mut f, give_back("active", "A", "2500")).is_err());
    exit(&mut f, give_back("part", "A", "1000"));
    check_desk(&f, "8000", "1500", "500", "1000");
    assert_eq!(free(&f, "A"), cash("1500"));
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
    check_desk(&f, "9500", "0", "500", "2500");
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
    check_desk(&f, "7000", "2500", "500", "0");
    assert_eq!(b.available_reinvestment().unwrap(), cash("150"));
    assert_eq!(b.trading_limit().unwrap(), cash("2650"));
    assert_eq!(b.retained_profit, cash("350"));
    assert_eq!(
        admit_spot(&mut f, "B", 5, Side::Buy, "2650.01")
            .disposition
            .code(),
        Some("INSUFFICIENT_FUNDS")
    );
    assert_eq!(
        admit_spot(&mut f, "B", 6, Side::Buy, "2650").disposition,
        Disposition::Accepted
    );
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("15000")
    );
    replay(&mut f, &opening);
}

#[test]
fn same_book_recovery_cannot_repair_principal_or_manufacture_a_new_loss() {
    for outcome in ["loss", "exit", "split", "partial-split"] {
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
        assert_eq!(a.revolving.as_ref().unwrap().net, Cash::ZERO);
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
        check_desk(&f, "7000", "2500", "500", "0");
        let checkpoint = f.core.to_state_json();
        let mut events = f.core.drain_events();
        if outcome == "loss" {
            spot_trade(&mut f, "A", 6, Side::Buy, "1000", "0");
            spot_trade(&mut f, "A", 7, Side::Sell, "900", "0");
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.trading_limit().unwrap(), cash("2400"));
            assert_eq!(
                a.revolving.as_ref().unwrap().protected_recovery,
                cash("500")
            );
            assert_eq!(free(&f, "A"), cash("2900"));
            check_desk(&f, "7000", "2400", "600", "0");
            assert_eq!(a.revolving.as_ref().unwrap().net, cash("-100"));
        } else if outcome == "exit" {
            for (principal, other) in [("3000", "0"), ("2499", "500"), ("2500", "499")] {
                let row = give_back("exit", "A", principal).set("other_cash", Json::str(other));
                deny_at(&mut f, row, 600);
            }
            let row = give_back("exit", "A", "2500").set("other_cash", Json::str("500"));
            let cmd = CapitalCommand::from_json(&row).unwrap();
            let CapitalSubmission::Pending(receipt) = f
                .core
                .propose_capital_command(&cmd, 600, &f.logical, &f.mono)
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(
                receipt.effect.get("returned_principal"),
                Some(&Json::str("2500"))
            );
            assert_eq!(receipt.effect.get("other_cash"), Some(&Json::str("500")));
            assert_eq!(free(&f, "desk-tickets"), cash("7000"));
            assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
            assert!(submit(&mut f, allocate("early", "B", "1", "main-task")).is_err());
            ack(&mut f, &receipt);
            assert_eq!(
                submit(&mut f, row).unwrap(),
                CapitalSubmission::Durable(receipt)
            );
            let a = f.core.capital().allocation("A").unwrap();
            assert_eq!(a.net_inflow().unwrap(), Cash::ZERO);
            assert_eq!(a.principal, cash("500"));
            assert_eq!(free(&f, "desk-tickets"), cash("10000"));
            assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
            check_desk(&f, "10000", "0", "500", "2500");
            assert!(submit(&mut f, allocate("over", "B", "2500.00000001", "main-task")).is_err());
        } else {
            let (leg, left) = if outcome == "split" {
                ("1250", "500")
            } else {
                ("1000", "1000")
            };
            assert!(submit(&mut f, split(&[("B", "1250"), ("C", "1251")])).is_err());
            committed(&mut f, split(&[("B", leg), ("C", leg)]));
            check_desk(&f, "7000", "2500", "500", "0");
            assert_eq!(free(&f, "A"), cash(left));
            assert_eq!(free(&f, "B"), cash(leg));
            assert_eq!(free(&f, "C"), cash(leg));
        }
        let tail = f.core.drain_events();
        let mut resumed = EconomicCore::from_state_json(&checkpoint).unwrap();
        resumed.replay_events(&tail).unwrap();
        events.extend(tail);
        replay_history(&f, &opening, &events);
        for core in [&resumed, &f.core] {
            assert_eq!(core.semantic_digest(), f.core.semantic_digest());
            let a = core.capital().allocation("A").unwrap();
            let r = a.revolving.as_ref().unwrap();
            let exited = outcome == "exit";
            assert_eq!(r.other_returned, cash(if exited { "500" } else { "0" }));
            assert_eq!(r.returned, cash(if exited { "2500" } else { "0" }));
            assert_eq!(r.protected_recovery, cash(if exited { "0" } else { "500" }));
            assert_eq!(r.loss, cash(if outcome == "loss" { "600" } else { "500" }));
            assert_eq!(r.net, cash(if outcome == "loss" { "-100" } else { "0" }));
            assert_eq!(a.profit_high_water, Cash::ZERO);
            assert_eq!(a.reinvested_profit, Cash::ZERO);
        }
    }
}

fn split(legs: &[(&str, &str)]) -> Json {
    command("split", "SPLIT")
        .set("source_allocation_id", Json::str("A"))
        .set(
            "allocations",
            Json::array(
                legs.iter()
                    .map(|(name, amount)| spec(Json::object(), name, amount))
                    .collect(),
            ),
        )
}

#[test]
fn split_cannot_move_principal_to_a_strategy_approved_only_under_another_task() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    let approval = desk_grant("5000", "4000", true);
    let limits = approval.get("task_limits").unwrap().clone();
    let task = limits.get("main-task").unwrap().clone();
    let source = approval.get("principal_source").unwrap().clone().set(
        "strategies_by_task",
        Json::object()
            .set(
                "main-task",
                Json::array(vec![Json::str("A"), Json::str("B")]),
            )
            .set("second-task", Json::array(vec![Json::str("C")])),
    );
    committed(
        &mut f,
        approval
            .set("task_limits", limits.set("second-task", task))
            .set("principal_source", source),
    );
    committed(&mut f, allocate("start", "A", "3000", "main-task"));
    deny_at(&mut f, split(&[("B", "100"), ("C", "100")]), 100);
    deny_at(&mut f, allocate("wrong-task", "C", "100", "main-task"), 100);
    committed(&mut f, allocate("correct-task", "C", "100", "second-task"));
    assert_eq!(free(&f, "A"), cash("3000"));
    assert_eq!(free(&f, "C"), cash("100"));
    assert_eq!(free(&f, "desk-tickets"), cash("6900"));
    replay(&mut f, &opening);
}

#[test]
fn split_keeps_loss_and_proves_exit_before_reentry() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "3000");
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
    assert!(submit(&mut f, split(&[("B", "100"), ("C", "100")])).is_err());
    spot_trade(&mut f, "A", 2, Side::Sell, "500", "0");
    let before = f.core.to_state_json();
    for invalid in [
        vec![("B", "1")],
        vec![("B", "1"), ("C", "1"), ("D", "1")],
        vec![("B", "1"), ("B", "100")],
        vec![("B", "0"), ("C", "1")],
        vec![("B", "1250"), ("C", "1250.00000001")],
        vec![("B", "1"), ("D", "1")],
    ] {
        assert!(submit(&mut f, split(&invalid)).is_err());
        assert_eq!(f.core.to_state_json(), before);
    }
    let receipt = pending(&mut f, split(&[("B", "1250"), ("C", "1250")]));
    assert!(!f.core.verified_revolving_exit(&strategy("A")).unwrap());
    for owner in ["A", "B", "C"] {
        assert_eq!(free(&f, owner), Cash::ZERO);
    }
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("14500")
    );
    ack(&mut f, &receipt);
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert_eq!(
        f.core.capital().allocation("A").unwrap().principal,
        cash("500")
    );
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    committed(&mut f, activate("run-B", "B", 1, None));
    spot_trade(&mut f, "B", 3, Side::Buy, "100", "0");
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(restored.verified_revolving_exit(&strategy("A")).unwrap());
    committed(&mut f, give_back("release-C", "C", "100"));
    committed(&mut f, transfer("reenter", "ADD_PRINCIPAL", "A", "100"));
    assert!(f.core.verified_revolving_cash(&strategy("A")).unwrap());
    assert!(!f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .trading_limit()
            .unwrap(),
        cash("100")
    );
    assert_eq!(
        admit_spot(&mut f, "A", 4, Side::Buy, "10")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    replay(&mut f, &opening);
}

#[test]
fn desk_profit_uses_one_watermark_across_manual_due_and_lowered_grant() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("periodic", "A", 3000).set("period_ms", Json::int(100)));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    assert!(submit(&mut f, settle("open", "A")).is_err());
    spot_trade(&mut f, "A", 2, Side::Sell, "110", "0");
    let first = committed(&mut f, settle("manual", "A"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.settlement_sequence, first.sequence);
    assert_eq!(first.effect.str_field("increment"), Ok("60"));
    assert_eq!(a.profit_high_water, cash("60"));
    assert_eq!(a.reinvested_profit, cash("18"));
    assert_eq!(a.retained_profit, cash("42"));
    spot_trade(&mut f, "A", 3, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 4, Side::Sell, "70", "0");

    let due = f.core.due_capital_settlement(200).unwrap();
    let CapitalSubmission::Pending(receipt) =
        f.core.propose_capital_command(&due, 200, &f.logical, &f.mono).unwrap()
    else { panic!("scheduled settlement must await ACK") };
    let manual = CapitalCommand::from_json(&settle("concurrent", "A")).unwrap();
    assert!(f.core.propose_capital_command(&manual, 200, &f.logical, &f.mono).is_err());
    ack(&mut f, &receipt);
    assert_eq!(receipt.effect.str_field("net_realized"), Ok("80"));
    assert_eq!(receipt.effect.str_field("increment"), Ok("20"));
    assert_eq!(receipt.effect.str_field("reinvested"), Ok("6"));
    assert_eq!(receipt.effect.str_field("retained"), Ok("14"));
    let mut history = f.core.drain_events();
    let restored = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(restored.capital().receipt("manual"), Some(&first));
    assert_eq!(restored.capital().receipt(&due.command_id), Some(&receipt));
    let book = restored.capital().allocation("A").unwrap();
    assert_eq!(book.settlement_sequence, receipt.sequence);
    assert_eq!(book.profit_policy.unwrap().next_due_ms, Some(300));
    assert_eq!(f.core.propose_capital_command(&due, 201, &f.logical, &f.mono).unwrap(),
        CapitalSubmission::Durable(receipt));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.profit_high_water, cash("80"));
    assert_eq!(a.reinvested_profit, cash("24"));
    assert_eq!(a.retained_profit, cash("56"));
    assert_eq!(a.profit_policy.unwrap().next_due_ms, Some(300));
    check_desk(&f, "9900", "100", "0", "0");

    let renewed = |f: &mut Fixture, row: Json| -> myrmeon_core::Result<()> {
        let cmd = CapitalCommand::from_json(&row.set("grant_generation", Json::int(2)))?;
        let CapitalSubmission::Pending(receipt) =
            f.core.propose_capital_command(&cmd, 301, &f.logical, &f.mono)?
        else { panic!("renewed command must await ACK") };
        ack(f, &receipt);
        Ok(())
    };
    renewed(&mut f, desk_grant("100", "100", true)
        .set("command_id", Json::str("lower"))
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set("max_reinvest_bps", Json::int(0))).unwrap();
    let over = f.core.due_capital_settlement(301).unwrap();
    assert!(f.core.propose_capital_command(&over, 301, &f.logical, &f.mono).is_err());
    assert!(renewed(&mut f, settle("too-high", "A")).is_err());
    assert!(renewed(&mut f, policy("over", "A", 1)).is_err());
    renewed(&mut f, policy("retain-all", "A", 0)).unwrap();
    renewed(&mut f, settle("after-reset", "A")).unwrap();
    assert!(f.core.due_capital_settlement(301).is_none());
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.profit_high_water, cash("80"));
    assert_eq!(a.available_reinvestment().unwrap(), cash("24"));
    assert_eq!(a.retained_profit, cash("56"));
    history.extend(f.core.drain_events());
    replay_history(&f, &opening, &history);
}

#[test]
fn profit_settlement_order_changes_loss_and_never_revives_spent_reinvestment() {
    for settle_first in [false, true] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        trading(&mut f, "100");
        committed(&mut f, policy("policy", "A", 3000));
        spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", 2, Side::Sell, "150", "0");
        assert!(submit(&mut f, split(&[("B", "1"), ("C", "1")])).is_err());
        if settle_first {
            committed(&mut f, settle("first", "A"));
        }
        spot_trade(&mut f, "A", 3, Side::Buy, "50", "0");
        spot_trade(&mut f, "A", 4, Side::Sell, "10", "0");
        committed(&mut f, settle("last", "A"));
        let a = f.core.capital().allocation("A").unwrap();
        assert_eq!(a.revolving.as_ref().unwrap().net, cash("60"));
        let (high, awarded, available, retained, loss) = if settle_first {
            ("100", "30", "0", "70", "10")
        } else {
            ("60", "18", "18", "42", "0")
        };
        assert_eq!(a.profit_high_water, cash(high));
        assert_eq!(a.reinvested_profit, cash(awarded));
        assert_eq!(a.available_reinvestment().unwrap(), cash(available));
        assert_eq!(a.retained_profit, cash(retained));
        assert_eq!(a.revolving.as_ref().unwrap().loss, cash(loss));
        assert_eq!(free(&f, "A"), a.trading_limit().unwrap());
        replay(&mut f, &opening);
    }
}

#[test]
fn buy_and_sell_fees_reduce_available_profits_then_principal_exactly_once() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("policy", "A", 6000));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "60", "0");
    committed(&mut f, settle("settle", "A"));
    spot_trade(&mut f, "A", 3, Side::Buy, "50", "0.5");
    spot_trade(&mut f, "A", 4, Side::Sell, "43", "0.5");
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.managed_principal().unwrap(), cash("98"));
    assert_eq!(a.available_reinvestment().unwrap(), Cash::ZERO);
    assert_eq!(a.reinvested_profit, cash("6"));
    assert_eq!(a.retained_profit, cash("4"));
    assert_eq!(a.profit_high_water, cash("10"));
    exit(&mut f, give_back("exit", "A", "98"));
    assert_eq!(f.core.capital().remaining_principal(), cash("98"));
    replay(&mut f, &opening);
}

#[test]
fn origin_cannot_be_inferred_or_switched_and_live_rejects_profit_authority() {
    let mut f = desk_fixture();
    let approval = desk_grant("3000", "3000", true);
    for (key, value) in [
        ("schema", "unknown"),
        ("book", "another"),
        ("rule", "CUMULATIVE"),
        ("account", "other"),
        ("venue", "other"),
        ("settlement_asset", "USD"),
        ("mode", "LIVE_CONTROLLED"),
        ("product", "PERPETUAL"),
    ] {
        let source = approval
            .get("principal_source")
            .unwrap()
            .clone()
            .set(key, Json::str(value));
        assert!(submit(&mut f, approval.clone().set("principal_source", source)).is_err());
    }
    let mut live = desk_mode(Mode::Live);
    assert!(submit(&mut live, grant_mode("3000", "3000", true, Mode::Live)).is_err());
    let mut missing = spot_core();
    assert!(submit(&mut missing, approval.clone()).is_err());
    committed(&mut f, grant("3000", true, None));
    committed(&mut f, allocate("old", "A", "3000", "main-task"));
    assert!(submit(&mut f, give_back("attempt", "A", "3000")).is_err());
    assert!(submit(
        &mut f,
        approval
            .set("command_id", Json::str("change-source"))
            .set("grant_generation", Json::int(2))
    )
    .is_err());
    assert_eq!(free(&f, "desk-tickets"), cash("10000"));
    assert_eq!(f.core.ledger().unallocated(&asset("USDT")), cash("2000"));
}

#[test]
fn existing_strategy_cannot_use_additional_cash_until_ack() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("3000", "3000", true));
    committed(&mut f, allocate("start", "A", "1000", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    let added = pending(&mut f, transfer("add", "ADD_PRINCIPAL", "A", "2000"));
    assert_eq!(free(&f, "A"), cash("1000"));
    assert_eq!(
        admit_spot(&mut f, "A", 1, Side::Buy, "2000")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    ack(&mut f, &added);
    assert_eq!(
        admit_spot(&mut f, "A", 2, Side::Buy, "2000").disposition,
        Disposition::Accepted
    );
    replay(&mut f, &opening);
}

#[test]
fn rotation_requires_explicit_consent_and_current_owner_approval() {
    let mut f = desk_fixture();
    let approval = desk_grant("3000", "3000", true);
    let source = approval.get("principal_source").unwrap().clone();
    assert!(submit(
        &mut f,
        approval.clone().set("principal", Json::str("agent"))
    )
    .is_err());
    let restricted = approval.clone().set(
        "principal_source",
        source.set("rotation_tasks", Json::array(vec![])),
    );
    committed(&mut f, restricted);
    committed(&mut f, allocate("start", "A", "1000", "main-task"));
    assert!(submit(&mut f, split(&[("B", "100"), ("C", "100")])).is_err());
    committed(&mut f, give_back("back", "A", "1000"));
    assert!(submit(&mut f, allocate("denied", "B", "1000", "main-task")).is_err());
    committed(&mut f, transfer("same", "ADD_PRINCIPAL", "A", "2000"));
    let expired =
        CapitalCommand::from_json(&transfer("expired", "ADD_PRINCIPAL", "A", "1")).unwrap();
    assert!(f.core.preflight_capital_command(&expired, 1000).is_err());
    assert!(submit(
        &mut f,
        approval
            .set("grant_generation", Json::int(2))
            .set("command_id", Json::str("broaden"))
    )
    .is_err());
    committed(&mut f, command("revoke", "REVOKE"));
    assert!(submit(&mut f, transfer("denied", "ADD_PRINCIPAL", "A", "1")).is_err());
    assert!(submit(&mut f, give_back("not-authorized", "A", "1000")).is_err());
}

#[test]
fn full_loss_survives_deposit_replacement_attempt_and_renewal() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    spot_trade(&mut f, "A", 1, Side::Buy, "99", "1");
    spot_trade(&mut f, "A", 2, Side::Sell, "1", "1");
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    let view = f
        .core
        .capital_book_view(&strategy("A"), &Default::default())
        .unwrap();
    assert_eq!(view.str_field("managed_principal").unwrap(), "0");
    assert_eq!(view.str_field("net_inflow").unwrap(), "100");
    assert_eq!(view.str_field("net_realized_profit").unwrap(), "-100");
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert!(submit(&mut f, give_back("none", "A", "0.00000001")).is_err());
    committed(&mut f, command("revoke", "REVOKE"));
    assert!(submit(
        &mut f,
        desk_grant("100", "100", true)
            .set("grant_id", Json::str("other-grant"))
            .set("command_id", Json::str("reset"))
    )
    .is_err());
    committed(
        &mut f,
        desk_grant("100", "100", true)
            .set("grant_generation", Json::int(2))
            .set("command_id", Json::str("renew")),
    );
    replay(&mut f, &opening);
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("500"))
        .unwrap();
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert!(submit(
        &mut f,
        allocate("full", "B", "1", "main-task").set("grant_generation", Json::int(2))
    )
    .is_err());
}

#[test]
fn reviewed_turnover_is_not_recycled_with_draws() {
    let mut f = desk_fixture();
    let approval = desk_grant("3000", "3000", true);
    let limit = approval
        .get("task_limits")
        .unwrap()
        .get("main-task")
        .unwrap()
        .clone()
        .set("max_cumulative_notional", Json::str("200"));
    committed(
        &mut f,
        approval.set("task_limits", Json::object().set("main-task", limit)),
    );
    committed(&mut f, allocate("start", "A", "3000", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    spot_trade(&mut f, "A", 1, Side::Buy, "100", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "100", "0");
    exit(&mut f, give_back("back", "A", "3000"));
    committed(&mut f, allocate("rotate", "B", "3000", "main-task"));
    committed(&mut f, activate("run-B", "B", 1, None));
    assert_eq!(
        admit_spot(&mut f, "B", 3, Side::Buy, "10")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
}

#[test]
fn deficit_is_preserved_and_funding_stays_blocked() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "101");
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.revolving.as_ref().unwrap().deficit, cash("1"));
    assert_eq!(a.trading_limit().unwrap(), Cash::ZERO);
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("A"))
            .unwrap()
            .assets
            .balance(&asset("USDT"))
            .settlement_due,
        cash("51")
    );
    assert!(!f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert!(submit(&mut f, split(&[("B", "1"), ("C", "1")])).is_err());
    replay(&mut f, &opening);
}

#[test]
fn unplanned_manual_fill_cost_during_return_replays_against_durable_credit() {
    for (fee, free_after, due_after) in [("2000", "1500", "0"), ("4000", "0", "500")] {
        let mut f = desk_mode(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(
            &mut f,
            grant_mode("3000", "3000", true, Mode::LiveControlled),
        );
        committed(&mut f, allocate("start", "A", "3000", "main-task"));
        let order = manual(&mut f, "manual", "6000").unwrap();
        let receipt = pending(&mut f, give_back("back", "A", "2500"));
        // A venue fee in excess of every prior estimate is a fact to reconcile,
        // never permission to use an unacknowledged credit for a new order.
        let mut report = fill_report(
            &f,
            &order,
            VenueReportKind::Filled,
            "1",
            "6000",
            fee,
            "unplanned-fee",
            "BTCUSDT",
        );
        report.venue = order.venue.clone();
        f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
        assert_eq!(free(&f, "desk-tickets"), Cash::ZERO);
        assert!(f.core.has_unresolved_settlement());
        ack(&mut f, &receipt);
        assert_eq!(free(&f, "desk-tickets"), cash(free_after));
        assert_eq!(
            f.core
                .ledger()
                .strategy(&f.strategy)
                .unwrap()
                .assets
                .balance(&asset("USDT"))
                .settlement_due,
            cash(due_after)
        );
        replay(&mut f, &opening);
    }
}

#[test]
fn unresolved_protection_blocks_new_actions_without_losing_prior_fills_or_revoke() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "3000");
    let existing = admit_spot(&mut f, "A", 1, Side::Buy, "500");
    let order = &existing.order_refs[0];
    f.core
        .change_risk(
            "fixture-lock",
            0,
            "risk-owner",
            "fixture",
            None,
            Json::object().set("locked", Json::Bool(true)),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    assert_eq!(
        admit_spot(&mut f, "A", 2, Side::Buy, "100")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    assert!(submit(&mut f, split(&[("B", "1"), ("C", "1")])).is_err());
    committed(&mut f, command("revoke", "REVOKE"));
    let mut report = fill_report(
        &f,
        order,
        VenueReportKind::Filled,
        "1",
        "500",
        "1",
        "prior",
        "BTCUSDT",
    );
    report.venue = order.venue.clone();
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .managed_principal()
            .unwrap(),
        cash("2999")
    );
    replay(&mut f, &opening);
}

#[test]
fn settled_reinvestment_is_other_cash_on_exit_and_cannot_be_reused() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("policy", "A", 10_000));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "60", "0");
    committed(&mut f, settle("settle", "A"));
    let bad = CapitalCommand::from_json(&give_back("too-much", "A", "110")).unwrap();
    assert!(f.core.preflight_capital_command(&bad, 600).is_err());
    exit(
        &mut f,
        give_back("exit", "A", "100").set("other_cash", Json::str("10")),
    );
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.net_inflow().unwrap(), cash("-10"));
    assert_eq!(a.trading_limit().unwrap(), Cash::ZERO);
    assert_eq!(a.profit_high_water, cash("10"));
    assert_eq!(a.reinvested_profit, cash("10"));
    assert_eq!(f.core.capital().remaining_principal(), cash("100"));
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    replay(&mut f, &opening);
}

#[test]
fn periodic_desk_split_and_return_leave_only_active_books_in_the_round() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, grant_mode("300", "300", true, Mode::LiveControlled));
    committed(&mut f, allocate("start", "A", "300", "main-task"));
    committed(&mut f, policy("policy-A", "A", 3000).set("period_ms", Json::int(100)));
    committed(&mut f, activate("A-1", "A", 1, None));
    let original = f.core.due_capital_settlement(250).unwrap();
    committed(&mut f, split(&[("B", "100"), ("C", "200")]));
    assert!(f.core.due_capital_settlement(250).is_none());
    for book in ["B", "C"] {
        committed(&mut f, policy(book, book, 3000).set("period_ms", Json::int(100)));
    }
    committed(&mut f, give_back("partial-B", "B", "50"));
    assert_eq!(f.core.due_capital_settlement(250).unwrap().to_json().str_field("allocation_id"), Ok("B"));
    let pending = pending(&mut f, give_back("rest-B", "B", "50"));
    assert!(f.core.due_capital_settlement(250).is_none());
    ack(&mut f, &pending);
    let mut cursor = myrmeon_core::capital::CapitalSettlementCursor::default();
    let next = cursor.next_due(&f.core, 250).unwrap();
    assert_eq!(next.to_json().str_field("allocation_id"), Ok("C"));
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.due_capital_settlement(250), Some(next));
    // A historical scheduler could already have submitted the old A command.
    // It must still replay with the original event effect and identifier.
    let CapitalSubmission::Pending(old) =
        f.core.propose_capital_command(&original, 250, &f.logical, &f.mono).unwrap()
    else { panic!("historical scheduled settlement must replay") };
    ack(&mut f, &old);
    assert_eq!(f.core.capital_command_receipt(&original).unwrap(), Some(CapitalSubmission::Durable(old)));
    assert!(f.core.due_capital_settlement_after(350, Some((200, "C"))).is_none());
    replay(&mut f, &opening);
}

#[test]
fn periodic_desk_books_keep_reinvestment_and_wake_once_on_refunding() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("period", "A", 10_000).set("period_ms", Json::int(100)));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "60", "0");
    committed(&mut f, settle("settle", "A"));
    let due = f.core.due_capital_settlement(200).unwrap();
    exit(&mut f, give_back("principal", "A", "100"));
    assert_eq!(free(&f, "A"), cash("10"));
    assert_eq!(f.core.due_capital_settlement(600), Some(due.clone()));
    exit(&mut f, give_back("other", "A", "0").set("other_cash", Json::str("10")));
    assert!(f.core.due_capital_settlement(850).is_none());
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(restored.due_capital_settlement(850).is_none());
    let a = restored.capital().allocation("A").unwrap();
    assert_eq!(a.profit_high_water, cash("10"));
    assert_eq!(a.profit_policy.unwrap().next_due_ms, Some(200));
    let add = CapitalCommand::from_json(&transfer("wake", "ADD_PRINCIPAL", "A", "50")).unwrap();
    let CapitalSubmission::Pending(deposit) =
        f.core.propose_capital_command(&add, 850, &f.logical, &f.mono).unwrap()
    else { panic!("deposit must await ACK") };
    assert!(f.core.due_capital_settlement(850).is_none());
    ack(&mut f, &deposit);
    assert!(f.core.capital().confirmed_contract(&strategy("A")).is_none());
    assert_eq!(f.core.due_capital_settlement(850), Some(due.clone()));
    let CapitalSubmission::Pending(receipt) =
        f.core.propose_capital_command(&due, 850, &f.logical, &f.mono).unwrap()
    else { panic!("settlement must await ACK") };
    ack(&mut f, &receipt);
    assert!(f.core.due_capital_settlement(899).is_none());
    assert!(f.core.due_capital_settlement(900).is_some());
    assert_eq!(f.core.capital().allocation("A").unwrap().profit_high_water, cash("10"));
    replay(&mut f, &opening);
}

#[test]
fn periodic_desk_keeps_a_zero_principal_book_with_retained_profit() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    trading(&mut f, "100");
    committed(&mut f, policy("retain", "A", 0).set("period_ms", Json::int(100)));
    spot_trade(&mut f, "A", 1, Side::Buy, "50", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "60", "0");
    committed(&mut f, settle("retained", "A"));
    exit(&mut f, give_back("principal", "A", "100"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.principal, Cash::ZERO);
    assert_eq!(free(&f, "A"), Cash::ZERO);
    assert_eq!(a.retained_profit, cash("10"));
    let due = f.core.due_capital_settlement(600).unwrap();
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.due_capital_settlement(600), Some(due));
    replay(&mut f, &opening);
}

#[test]
fn total_loss_closes_the_contract_until_a_fresh_generation() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("200", "200", true));
    committed(&mut f, allocate("start", "A", "100", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    spot_trade(&mut f, "A", 1, Side::Buy, "99", "1");
    spot_trade(&mut f, "A", 2, Side::Sell, "1", "1");
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert!(f.core.capital().active_contract(&strategy("A"), 101).is_none());
    committed(&mut f, transfer("add", "ADD_PRINCIPAL", "A", "100"));
    assert!(f.core.capital().confirmed_contract(&strategy("A")).is_none());
    assert_eq!(admit_spot(&mut f, "A", 3, Side::Buy, "99").disposition.code(),
        Some("CAPITAL_CONTRACT_AUTHORITY"));
    committed(&mut f, activate("new-A", "A", 2, None));
    assert_eq!(admit_spot(&mut f, "A", 4, Side::Buy, "99").disposition, Disposition::Accepted);
    replay(&mut f, &opening);
}

#[test]
fn deficit_blocks_top_up_even_when_the_venue_has_no_debt() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    committed(&mut f, desk_grant("200", "200", true));
    committed(&mut f, allocate("start", "A", "100", "main-task"));
    committed(&mut f, activate("run-A", "A", 1, None));
    spot_trade(&mut f, "A", 1, Side::Buy, "60", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "20", "0");
    spot_trade(&mut f, "A", 3, Side::Buy, "20", "0");
    spot_trade(&mut f, "A", 4, Side::Sell, "60", "0");
    spot_trade(&mut f, "A", 5, Side::Buy, "50", "12");
    spot_trade(&mut f, "A", 6, Side::Sell, "1", "0");
    assert_eq!(free(&f, "A"), cash("39"));
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.revolving.as_ref().unwrap().deficit, cash("1"));
    assert!(!f.core.has_unresolved_settlement());
    let top_up = transfer("add", "ADD_PRINCIPAL", "A", "100");
    let before = f.core.to_state_json();
    let request = CapitalCommand::from_json(&top_up).unwrap();
    assert!(f.core.preflight_capital_command(&request, 100).is_err());
    assert!(submit(&mut f, top_up).unwrap_err().to_string().contains("desk deficit"));
    assert_eq!(f.core.to_state_json(), before);
    assert_eq!(free(&f, "desk-tickets"), cash("9900"));
    replay(&mut f, &opening);
}

fn filled_manual_before_grant(f: &mut Fixture) -> ApprovedOrderRef {
    let order = manual(f, "manual-origin", "100").unwrap();
    let mut report = fill_report(
        f,
        &order,
        VenueReportKind::Filled,
        "1",
        "99",
        "0.05",
        "manual-fill",
        "BTCUSDT",
    );
    report.venue = order.venue.clone();
    if order.mode.requires_native_consideration(Product::Spot) {
        report.gross_quote = Some(cash("99"));
    }
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().state,
        OrderState::Filled
    );
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&order));
    assert!(f.core.historical_decision_keys(None, 1).is_empty());
    order
}

#[test]
fn live_desk_only_moves_reviewed_principal_without_strategy_or_profit_authority() {
    let mut f = desk_mode(Mode::Live);
    let opening = f.core.to_state_json();
    let personal = filled_manual_before_grant(&mut f);
    let approval = grant_mode("3000", "2000", true, Mode::Live).set("max_reinvest_bps", Json::int(0));
    committed(&mut f, approval.clone());
    let draw = pending(&mut f, allocate("first-draw", "A", "800", "main-task"));
    assert_eq!(free(&f, "A"), Cash::ZERO);
    assert_eq!(free(&f, "desk-tickets"), cash("9100.95"));
    ack(&mut f, &draw);
    assert!(submit(&mut f, activate("no-worker", "A", 1, None)).is_err());
    let denied = admit_spot(&mut f, "A", 1, Side::Buy, "99");
    assert_eq!(denied.disposition.code(), Some("CAPITAL_CONTRACT_AUTHORITY"));
    assert!(denied.order_refs.is_empty());
    deny_at(&mut f, policy("no-policy", "A", 0), 100);
    deny_at(&mut f, settle("no-settle", "A"), 100);
    assert!(submit(&mut f, transfer("too-large", "ADD_PRINCIPAL", "A", "1201")).is_err());
    committed(&mut f, transfer("add", "ADD_PRINCIPAL", "A", "200"));
    committed(&mut f, split(&[("B", "300"), ("C", "100")]));
    committed(&mut f, give_back("part", "B", "300"));
    assert_eq!(free(&f, "desk-tickets"), cash("9200.95"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2300"));
    assert_eq!(f.core.capital().remaining_task_principal("main-task"), Some(cash("1300")));
    let renew = approval.set("command_id", Json::str("renew")).set("grant_generation", Json::int(2));
    assert!(submit(&mut f, renew.clone().set("max_reinvest_bps", Json::int(1))).is_err());
    committed(&mut f, renew);
    committed(&mut f, command("stop", "REVOKE").set("grant_generation", Json::int(2)));
    assert!(submit(&mut f, give_back("after", "A", "600").set("grant_generation", Json::int(2))).is_err());
    let review = reviewed_exit(&f, "600").set("grant_generation", Json::int(2));
    committed(&mut f, review);
    assert_eq!(free(&f, "desk-tickets"), cash("9800.95"));
    assert_eq!(free(&f, "C"), cash("100"));
    let mut events = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&personal));
    assert_eq!(f.core.ledger().strategy(&f.strategy).unwrap().assets.balance(&asset("BTC")).free, cash("1"));
    assert!(f.core.capital().contracts().next().is_none());
    assert!(manual(&mut f, "manual-after", "100").is_some());
    events.extend(f.core.drain_events());
    replay_history(&f, &opening, &events);
}

#[test]
fn completed_manual_history_preserves_inventory_across_first_grant_and_restart() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let first = filled_manual_before_grant(&mut f);
    let manual_events = f.core.drain_events();
    assert!(manual_events
        .iter()
        .all(|e| !matches!(e.event_type, DomainEventType::DecisionAccepted)));
    let image = f.core.compact_recovery_image().unwrap();
    f.core = EconomicCore::from_recovery_image(image).unwrap();
    assert_eq!(free(&f, "desk-tickets"), cash("9900.95"));
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    committed(&mut f, allocate("first-draw", "A", "3000", "main-task"));
    assert_eq!(free(&f, "desk-tickets"), cash("6900.95"));
    assert_eq!(free(&f, "A"), cash("3000"));
    let desk = f.core.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(desk.assets.balance(&asset("BTC")).free, cash("1"));
    assert_eq!(desk.lots[0].cost, cash("99"));
    assert_eq!(desk.fees_paid, cash("0.05"));
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&first));
    assert!(f
        .core
        .capital()
        .order_owner(&first.logical_order_id)
        .is_none());
    assert!(f
        .core
        .capital()
        .allocation_for_strategy(&f.strategy)
        .is_none());
    let tail = f.core.drain_events();
    for image in [
        f.core.compact_recovery_image().unwrap(),
        f.core.recovery_image().unwrap(),
    ] {
        let restored = EconomicCore::from_recovery_image(image).unwrap();
        assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
        assert_eq!(restored.personal_order_ref("manual-origin"), Some(&first));
    }
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    for event in manual_events.iter().chain(tail.iter()) {
        replay.replay_event(event).unwrap();
    }
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn first_grant_leaves_active_manual_reservation_unavailable() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let order = manual(&mut f, "held-order", "8000").unwrap();
    assert_eq!(order.reserved_cash, cash("8008"));
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    assert!(submit(&mut f, allocate("over", "A", "1992.00000001", "main-task")).is_err());
    committed(&mut f, allocate("remaining", "A", "1992", "main-task"));
    assert_eq!(free(&f, "desk-tickets"), Cash::ZERO);
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().reserved_cash,
        cash("8008")
    );
    replay(&mut f, &opening);
}

#[test]
fn first_grant_requires_original_personal_evidence_for_installed_desk_orders() {
    let mut f = desk_mode(Mode::LiveControlled);
    filled_manual_before_grant(&mut f);
    // Model an older snapshot with an OMS record but no personal request registry.
    // A digest by itself cannot identify who approved the original order.
    let Json::Object(mut fields) = f.core.semantic_snapshot() else {
        panic!()
    };
    assert!(fields.remove("personal_requests_v1").is_some());
    let body = Json::Object(fields);
    let digest = Digest::of_json(&body);
    f.core = EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex()))).unwrap();
    let before = f.core.to_state_json();
    let approval = grant_mode("3000", "3000", true, Mode::LiveControlled)
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]));
    let command = CapitalCommand::from_json(&approval).unwrap();
    assert!(f.core.preflight_capital_command(&command, 100).is_err());
    assert!(submit(&mut f, approval).is_err());
    assert_eq!(f.core.to_state_json(), before);
}

#[test]
fn strategy_history_cannot_be_reclassified_as_personal_by_reusing_the_desk_name() {
    let mut f = desk_fixture();
    spot_trade(&mut f, "desk-tickets", 1, Side::Buy, "99", "0.05");
    assert!(!f.core.historical_decision_keys(None, 1).is_empty());
    let before = f.core.to_state_json();
    assert!(submit(&mut f, desk_grant("3000", "3000", true)).is_err());
    assert_eq!(f.core.to_state_json(), before);
}

#[test]
fn restore_of_granted_desk_rechecks_every_personal_order_not_just_the_first() {
    let mut f = desk_mode(Mode::LiveControlled);
    filled_manual_before_grant(&mut f);
    manual(&mut f, "second", "200").unwrap();
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    let body = f.core.semantic_snapshot();
    let only_first = body
        .get("personal_requests_v1")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .clone();
    let incomplete = body.set("personal_requests_v1", Json::array(vec![only_first]));
    let digest = Digest::of_json(&incomplete);
    assert!(
        EconomicCore::from_state_json(&incomplete.set("digest", Json::str(digest.hex())))
            .unwrap_err()
            .to_string()
            .contains("matching personal admission")
    );
}

#[test]
fn first_grant_rejects_unresolved_history_unknown_orders_and_protection() {
    for reason in ["held", "unknown", "risk", "fee"] {
        let mut f = desk_mode(Mode::LiveControlled);
        let order = if reason == "unknown" {
            manual(&mut f, "unknown-order", "200").unwrap()
        } else {
            filled_manual_before_grant(&mut f)
        };
        let mut report = fill_report(
            &f,
            &order,
            VenueReportKind::Unknown,
            "0",
            "99",
            "0",
            "",
            "BTCUSDT",
        );
        report.venue = order.venue.clone();
        report.native_trade_id = None;
        report.venue_order_id.clear();
        match reason {
            "held" => {
                let input = Json::object()
                    .set("kind", Json::str("VENUE_REPORT"))
                    .set("body", report.to_json())
                    .set("received_boot", Json::str("fixture"))
                    .set("received_ticks", Json::int(1));
                f.core
                    .hold_historical_input(input, &f.logical, &f.mono)
                    .unwrap();
            }
            "unknown" => {
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
                assert!(f.core.capital_domain_uncertain());
            }
            "risk" => {
                f.core
                    .change_risk(
                        "fixture-lock",
                        0,
                        "risk-owner",
                        "fixture",
                        None,
                        Json::object().set("locked", Json::Bool(true)),
                        &f.logical,
                        &f.mono,
                    )
                    .unwrap();
            }
            _ => {
                let evidence = Json::parse(r#"{
                    "schema":"myrmeon-account-witness/1","risk_domain":"risk-sim",
                    "venue":"binance","product":"SPOT","account":"acct-sim","cutoff_ns":1000,
                    "coverage":{"from_ns":0,"through_ns":1000,"complete":true},
                    "positions":[],
                    "settlements":[{"id":"account-cost","kind":"ACCOUNT_FEE","asset":"USDT","amount":"-1","at_ns":950}],
                    "balances":[{"asset":"USDT","free":"14899.95","locked":"0"},{"asset":"BTC","free":"1","locked":"0"}]
                }"#).unwrap();
                assert!(f
                    .core
                    .reconcile_account_witness(&evidence, &f.logical, &f.mono)
                    .unwrap()
                    .is_empty());
            }
        }
        let before = f.core.to_state_json();
        assert!(
            submit(
                &mut f,
                grant_mode("3000", "3000", true, Mode::LiveControlled)
            )
            .is_err(),
            "{reason}"
        );
        assert_eq!(f.core.to_state_json(), before);
    }
}

#[test]
fn personal_reservation_survives_checkpoint_before_oms_installation() {
    for (side, asset_name, reserve) in [(Side::Buy, "USDT", "100.1"), (Side::Sell, "BTC", "1")] {
        for funded in [false, true] {
            let mut f = desk_mode(Mode::LiveControlled);
            if side == Side::Sell {
                f.core.install_balance(&asset("BTC"), cash("1")).unwrap();
                f.core
                    .allocate_inventory(&f.strategy, &asset("BTC"), cash("1"), cash("99"))
                    .unwrap();
            }
            if funded {
                committed(
                    &mut f,
                    grant_mode("3000", "3000", true, Mode::LiveControlled),
                );
                committed(&mut f, allocate("draw", "A", "3000", "main-task"));
                f.core.drain_events();
            }
            let mut prefix = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
            let order = manual_side(&mut f, "pending-order", "100", side).unwrap();
            let events = f.core.drain_events();
            let (installation, admitted) = events.split_last().unwrap();
            assert_eq!(installation.event_type, DomainEventType::OrderInstalled);
            prefix.replay_events(admitted).unwrap();
            assert_eq!(prefix.pending_installations(), 1);
            assert!(prefix.order(&order.logical_order_id).is_none());
            assert_eq!(prefix.personal_order_ref("pending-order"), Some(&order));
            let Json::Object(mut fields) = prefix.semantic_snapshot() else {
                panic!()
            };
            assert!(fields.remove("pending_order_installations").is_some());
            let incomplete = Json::Object(fields);
            let digest = Digest::of_json(&incomplete);
            assert!(EconomicCore::from_state_json(
                &incomplete.set("digest", Json::str(digest.hex()))
            )
            .is_err());
            for image in [
                prefix.recovery_image().unwrap(),
                prefix.compact_recovery_image().unwrap(),
            ] {
                let mut restored = EconomicCore::from_recovery_image(image).unwrap();
                assert_eq!(restored.pending_installations(), 1);
                assert_eq!(
                    restored
                        .ledger()
                        .strategy(&f.strategy)
                        .unwrap()
                        .assets
                        .balance(&asset(asset_name))
                        .reserved,
                    cash(reserve)
                );
                restored.replay_event(installation).unwrap();
                assert_eq!(restored.pending_installations(), 0);
                assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
            }
        }
    }
}

#[test]
fn inactive_desk_grant_preserves_receipts_and_cash_without_exit_authority() {
    for cause in ["revoke", "expiry", "stop"] {
        let mut f = desk_mode(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(
            &mut f,
            grant_mode("3000", "2000", true, Mode::LiveControlled),
        );
        committed(&mut f, allocate("initial", "A", "1500", "main-task"));
        let partial = give_back("partial", "A", "500");
        let retry = CapitalCommand::from_json(&partial).unwrap();
        let receipt = pending(&mut f, partial);
        let now = if cause == "expiry" { 1000 } else { 101 };
        if cause == "expiry" {
            // Expiry does not cancel an already accepted posting or replace its ACK.
            assert_eq!(
                f.core
                    .propose_capital_command(&retry, now, &f.logical, &f.mono)
                    .unwrap(),
                CapitalSubmission::Pending(receipt.clone())
            );
            assert_eq!(free(&f, "desk-tickets"), cash("8500"));
            assert_eq!(f.core.capital().remaining_principal(), cash("1500"));
            assert_eq!(
                f.core.capital().remaining_task_principal("main-task"),
                Some(cash("500"))
            );
        }
        ack(&mut f, &receipt);
        let requests = [
            give_back("exit", "A", "1000"),
            transfer("add", "ADD_PRINCIPAL", "A", "1"),
            allocate("rotate", "B", "1", "main-task"),
        ]
        .map(|row| CapitalCommand::from_json(&row).unwrap());
        for request in &requests {
            f.core.preflight_capital_command(request, 100).unwrap();
        }
        if cause == "revoke" {
            committed(&mut f, command("revoke", "REVOKE"));
        } else if cause == "stop" {
            f.core.stop("fixture", &f.logical, &f.mono).unwrap();
        }
        assert_eq!(free(&f, "desk-tickets"), cash("9000"));
        assert_eq!(free(&f, "A"), cash("1000"));
        // Unused principal remains visible after spending authority ends.
        assert_eq!(f.core.capital().remaining_principal(), cash("2000"));
        assert_eq!(
            f.core.capital().remaining_task_principal("main-task"),
            Some(cash("1000"))
        );
        assert_eq!(f.core.capital().grant().unwrap().revoked, cause == "revoke");
        let frozen = f.core.to_state_json();
        let count = f.core.pending_event_count();
        assert_eq!(
            f.core
                .propose_capital_command(&retry, now, &f.logical, &f.mono)
                .unwrap(),
            CapitalSubmission::Durable(receipt)
        );
        for request in requests {
            assert!(
                f.core.preflight_capital_command(&request, now).is_err(),
                "{cause}: {request:?}"
            );
            assert!(
                f.core
                    .propose_capital_command(&request, now, &f.logical, &f.mono)
                    .is_err(),
                "{cause}: {request:?}"
            );
        }
        assert_eq!(f.core.to_state_json(), frozen);
        assert_eq!(f.core.pending_event_count(), count);
        replay(&mut f, &opening);
    }
}

fn cancel_personal_gtc(f: &mut Fixture, retry: bool, report_first: bool) {
    use myrmeon_core::event::TransportKind::*;
    let terms = Json::parse(r#"{"schema":"myrmeon-order-request/2","account_scope":"acct-sim",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,"request_id":"gtc",
        "deadline_ns":"60000000000","wait_policy":"NO_WAIT","order":{"venue":"binance","product":"SPOT",
        "instrument":"BTCUSDT","side":"BUY","order_type":"LIMIT","quantity_kind":"BASE","quantity":"1",
        "fee_upper_bps":10,"max_order":"100","price":"100","time_in_force":"GTC"}}"#).unwrap();
    let confirm = Json::object()
        .set("request_id", Json::str("gtc"))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    let (t, m) = (&f.logical, &f.mono);
    f.core
        .submit_personal_request(&terms, &confirm, t, m)
        .unwrap();
    let approved = f
        .core
        .admit_personal_request(
            "gtc",
            &f.strategy,
            1,
            Price::parse("100").unwrap(),
            &Default::default(),
            t,
            m,
        )
        .unwrap()
        .unwrap();
    let target = approved.logical_order_id;
    let mut fact = transport_start(f, &approved, "writer", 1);
    f.core.install_transport_fact(&fact, t, m).unwrap();
    let mut report = fill_report(
        f,
        &approved,
        VenueReportKind::Accepted,
        "0",
        "0",
        "0",
        "17",
        "BTCUSDT",
    );
    report.venue = approved.venue.clone();
    report.venue_order_id = "123".into();
    report.native_trade_id = None;
    f.core.apply_report(&report, t, m).unwrap();
    assert!(f.core.desk_evidence_clear());
    let exit = CapitalCommand::from_json(&give_back("exit", "A", "800")).unwrap();
    let cancel = |core: &mut EconomicCore, id: &str| {
        let fingerprint = Digest::of_json(&core.order(&target).unwrap().to_state_json());
        core.operator_cancel(
            &f.strategy,
            target,
            1,
            fingerprint,
            id,
            Digest::of(id.as_bytes()),
            m.ticks_ns + 100,
            t,
            m,
        )
        .unwrap()
    };
    if retry {
        fact.attempt_id = cancel(&mut f.core, "unsent").1.unwrap().attempt();
        fact.kind = CancelProvenNotSent;
        fact.writer_sequence += 1;
        f.core.install_transport_fact(&fact, t, m).unwrap();
        assert!(!f.core.desk_evidence_clear());
    }
    let (seq, intent) = cancel(&mut f.core, "cancel");
    fact.attempt_id = intent.unwrap().attempt();
    report.kind = VenueReportKind::Canceled;
    for kind in [
        CancelWriterStarted,
        if report_first {
            CancelHandedOff
        } else {
            CancelPossiblySent
        },
    ] {
        assert!(!f.core.desk_evidence_clear());
        assert!(f.core.preflight_capital_command(&exit, 100).is_err());
        fact.kind = kind;
        fact.writer_sequence += 1;
        f.core.install_transport_fact(&fact, t, m).unwrap();
        if kind == CancelWriterStarted && report_first {
            f.core.apply_report(&report, t, m).unwrap();
        }
    }
    if !report_first {
        assert!(!f.core.desk_evidence_clear());
        // The fill may win the race. It is not proof of a successful cancellation.
        let mut filled = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(!filled.desk_evidence_clear());
        let mut trade = report.clone();
        trade.kind = VenueReportKind::Filled;
        trade.qty = Qty::parse("1").unwrap();
        trade.price = Price::parse("100").unwrap();
        trade.native_trade_id = Some("18".into());
        filled.apply_report(&trade, t, m).unwrap();
        assert_eq!(filled.order(&target).unwrap().state, OrderState::Filled);
        assert!(!filled.desk_evidence_clear());
        f.core.apply_report(&report, t, m).unwrap();
    }
    assert_eq!(cancel(&mut f.core, "cancel"), (seq, None));
    assert_eq!(f.core.order(&target).unwrap().state, OrderState::Canceled);
    assert_eq!(f.core.risk_states().count(), 1);
    assert!(f.core.desk_evidence_clear());
    let mut corrected = f.core.clone();
    report.qty = Qty::parse("0.5").unwrap();
    corrected.apply_report(&report, t, m).unwrap();
    assert!(corrected.has_unresolved_settlement());
    assert!(!corrected.desk_evidence_clear());
}

#[test]
fn confirmed_personal_cancel_preserves_audit_and_allows_desk_return() {
    for retry in [false, true] {
        let mut f = desk_mode(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(
            &mut f,
            grant_mode("3000", "2000", true, Mode::LiveControlled),
        );
        committed(&mut f, allocate("initial", "A", "800", "main-task"));
        cancel_personal_gtc(&mut f, retry, retry);
        assert_eq!(free(&f, "desk-tickets"), cash("9200"));
        let mut checkpoint = f.core.clone();
        checkpoint.drain_events();
        assert!(checkpoint.desk_evidence_clear());
        for image in [
            checkpoint.recovery_image().unwrap(),
            checkpoint.compact_recovery_image().unwrap(),
        ] {
            let restored = EconomicCore::from_recovery_image(image).unwrap();
            assert!(restored.desk_evidence_clear());
            assert_eq!(
                restored.risk_receipt("cancel"),
                f.core.risk_receipt("cancel")
            );
            assert_eq!(restored.risk_receipt("unsent").is_some(), retry);
        }
        committed(&mut f, give_back("exit", "A", "800"));
        assert_eq!(free(&f, "desk-tickets"), cash("10000"));
        assert_eq!(free(&f, "A"), Cash::ZERO);
        replay(&mut f, &opening);
    }
}

fn loss_evidence() -> Json {
    Json::parse(r#"{
        "explicit":true,"start_ns":1,"time_ns":1,"units":"800","high_water":"1",
        "day_open":"800","flow":"800","daily_loss":"10",
        "reading":{"at_ns":2,"currently_over":false,"equity":"800","unit_nav":"1",
            "net_daily_loss":"0","drawdown_bps":0}
    }"#).unwrap()
}

fn risk_update(f: &mut Fixture, scope: &str, value: Json, command: Option<&str>) {
    let prev = f.core.risk_record(scope).map_or(0, |r| r.uint_field("sequence").unwrap());
    let request = command.map(|id| (id, Digest::of_json(&value)));
    f.core.change_risk(scope, prev, "economic-owner", "valuation boundary",
        request, value, &f.logical, &f.mono).unwrap();
}

#[test]
fn desk_loss_evidence_rechecks_current_record_and_cut_with_cancel_history() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, grant_mode("3000", "2000", true, Mode::LiveControlled));
    committed(&mut f, allocate("initial", "A", "800", "main-task"));
    cancel_personal_gtc(&mut f, true, true);
    let scope = "loss/strategy:A";
    risk_update(&mut f, scope, loss_evidence(), Some("policy"));
    assert!(f.core.desk_evidence_clear());
    committed(&mut f, give_back("partial", "A", "100"));
    let cut = f.core.pnl_cut();
    assert!(cut > 0);
    assert!(!f.core.desk_evidence_clear());
    let marker = |seq| Json::object().set("cut", Json::int(seq));
    risk_update(&mut f, "valuation-complete", marker(cut as i64 - 1), None);
    assert!(!f.core.desk_evidence_clear());
    risk_update(&mut f, "valuation-complete", marker(cut as i64), None);
    assert!(f.core.desk_evidence_clear());
    risk_update(&mut f, scope, loss_evidence().set("trigger", Json::str("DAILY_LOSS")), None);
    assert!(submit(&mut f, give_back("exit", "A", "700")).is_err());
    risk_update(&mut f, scope, loss_evidence(), Some("resume"));
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert!(restored.desk_evidence_clear());
    for id in ["policy", "resume", "cancel", "unsent"] {
        assert!(restored.risk_receipt(id).is_some());
    }
    committed(&mut f, give_back("exit", "A", "700"));
    assert!(!f.core.desk_evidence_clear());
    replay(&mut f, &opening);
}

#[test]
fn desk_loss_evidence_rejects_unknown_or_incomplete_rows_on_restore() {
    let over = loss_evidence().get("reading").unwrap().clone().set("currently_over", Json::Bool(true));
    for (scope, row) in [
        ("loss/strategy:", loss_evidence()),
        ("loss/unknown", loss_evidence()),
        ("loss/account", Json::object()),
        ("loss/account", loss_evidence().set("reading", over)),
        ("loss/account", loss_evidence().set("time_ns", Json::int(3))),
        ("loss/account", loss_evidence().set("units", Json::str("0"))),
        ("loss/account", loss_evidence().set("reading", Json::object()
            .set("currently_over", Json::Bool(false)).set("at_ns", Json::int(2)))),
        ("valuation-complete", Json::object().set("cut", Json::int(1))),
    ] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        risk_update(&mut f, scope, row, None);
        assert!(!f.core.desk_evidence_clear(), "{scope}");
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert!(!restored.desk_evidence_clear(), "{scope}");
        replay(&mut f, &opening);
    }
}

#[test]
fn desk_cancel_requires_bound_receipt_and_no_other_risk() {
    check_cancel_evidence(false);
}

#[test]
fn managed_placement_after_personal_cancel_requires_bound_receipt_and_no_other_risk() {
    check_cancel_evidence(true);
}

fn check_cancel_evidence(active: bool) {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        grant_mode("3000", "2000", true, Mode::LiveControlled),
    );
    committed(&mut f, allocate("initial", "A", "800", "main-task"));
    if active {
        committed(&mut f, activate("run-A", "A", 1, None));
    }
    cancel_personal_gtc(&mut f, false, false);
    let body = f.core.semantic_snapshot();
    let risk = body.get("risk_protection").unwrap();
    let receipt = f.core.risk_receipt("cancel").unwrap();
    let exit = CapitalCommand::from_json(&give_back("exit", "A", "800")).unwrap();
    let mut probe = desk_mode(Mode::LiveControlled);
    probe.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    if active {
        assert_eq!(
            admit_spot(&mut probe, "A", 1, Side::Buy, "100").disposition,
            Disposition::Accepted
        );
    } else {
        assert!(probe.core.preflight_capital_command(&exit, 100).is_ok());
    }
    let assert_blocked = |fixture: &mut Fixture| {
        assert!(!fixture.core.desk_evidence_clear());
        if active {
            assert_eq!(
                admit_spot(fixture, "A", 1, Side::Buy, "100")
                    .disposition
                    .code(),
                Some("CAPITAL_CONTRACT_AUTHORITY")
            );
        } else {
            assert!(fixture.core.preflight_capital_command(&exit, 100).is_err());
        }
    };
    for receipts in [
        Json::object(),
        Json::object().set("different-command", receipt.clone()),
        Json::object().set(
            "cancel",
            receipt
                .clone()
                .set("scope", Json::str("operator-cancel/unknown")),
        ),
    ] {
        let incomplete = body
            .clone()
            .set("risk_protection", risk.clone().set("receipts", receipts));
        let digest = Digest::of_json(&incomplete);
        probe.core =
            EconomicCore::from_state_json(&incomplete.set("digest", Json::str(digest.hex())))
                .unwrap();
        assert_blocked(&mut probe);
    }
    f.core
        .change_risk(
            "fixture-lock",
            0,
            "risk-owner",
            "fixture",
            None,
            Json::object().set("locked", Json::Bool(true)),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    assert_blocked(&mut f);
    if !active {
        assert!(submit(&mut f, give_back("exit", "A", "800")).is_err());
    }
    replay(&mut f, &opening);
}

fn reviewed_exit(f: &Fixture, amount: &str) -> Json {
    transfer("exit", "EXIT_PRINCIPAL", "A", amount)
        .set(
            "financial_revision",
            Json::int(f.core.financial_revision() as i64),
        )
        .set("expires_at_ms", Json::int(1_100))
}

fn deny_at(f: &mut Fixture, row: Json, now: u64) {
    let command = CapitalCommand::from_json(&row).unwrap();
    let before = f.core.to_state_json();
    let count = f.core.pending_event_count();
    assert!(
        f.core.preflight_capital_command(&command, now).is_err(),
        "{row:?}"
    );
    assert!(
        f.core
            .propose_capital_command(&command, now, &f.logical, &f.mono)
            .is_err(),
        "{row:?}"
    );
    assert_eq!(f.core.to_state_json(), before);
    assert_eq!(f.core.pending_event_count(), count);
}

#[test]
fn reviewed_renewal_cannot_reopen_a_revoked_grant_or_change_its_receipts() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let first = grant_mode("3000", "2000", true, Mode::LiveControlled)
        .set("instruments", Json::array(vec![Json::str(f.core.config().descriptor.instrument.as_str())]));
    committed(&mut f, first.clone());
    committed(&mut f, allocate("initial", "A", "1500", "main-task"));
    let next = first.clone().set("command_id", Json::str("reviewed"))
        .set("grant_generation", Json::int(2))
        .set("expires_at_ms", Json::int(2000));
    let renewal = CapitalCommand::from_json(&next).unwrap();
    f.core.preflight_capital_command(&renewal, 100).unwrap();
    let revoke = pending(&mut f, command("revoke", "REVOKE"));
    deny_at(&mut f, next.clone(), 101);
    ack(&mut f, &revoke);
    for _ in 0..2 {
        deny_at(&mut f, next.clone(), 102);
        deny_at(&mut f, transfer("add", "ADD_PRINCIPAL", "A", "500"), 102);
        assert!(f.core.capital_command_receipt(&renewal).unwrap().is_none());
        assert!(matches!(submit(&mut f, first.clone()), Ok(CapitalSubmission::Durable(_))));
        assert!(f.core.capital().grant().unwrap().revoked);
        assert_eq!(free(&f, "desk-tickets"), cash("8500"));
        assert_eq!(free(&f, "A"), cash("1500"));
    }
    replay(&mut f, &opening);
}

#[test]
fn operator_exit_consumes_one_review_after_expiry_or_revocation_without_reauthorizing() {
    for revoked in [true, false] {
        let mut f = desk_mode(Mode::LiveControlled);
        let opening = f.core.to_state_json();
        committed(
            &mut f,
            grant_mode("3000", "2000", true, Mode::LiveControlled),
        );
        committed(&mut f, allocate("start", "A", "1500", "main-task"));
        let prior = reviewed_exit(&f, "500");
        deny_at(&mut f, prior.clone(), 999);
        let now = if revoked {
            committed(&mut f, command("revoke", "REVOKE"));
            deny_at(&mut f, prior, 101);
            101
        } else {
            1000
        };
        let grant = f.core.capital().grant().cloned().unwrap();
        let row = reviewed_exit(&f, "500");
        let request = CapitalCommand::from_json(&row).unwrap();
        assert!(request.is_operator_command());
        assert_eq!(request.to_json(), row);
        for (key, value) in [
            ("other_cash", Json::str("0")),
            ("destination", Json::str("B")),
            ("strategy_id", Json::str("B")),
        ] {
            assert!(CapitalCommand::from_json(&row.clone().set(key, value)).is_err());
        }
        deny_at(&mut f, row.clone(), 1100);
        let limit = (now + CapitalCommand::MAX_EXIT_REVIEW_MS) as i64;
        deny_at(&mut f, row.clone().set("expires_at_ms", Json::int(limit + 1)), now);
        let boundary = CapitalCommand::from_json(&row.clone().set("expires_at_ms", Json::int(limit))).unwrap();
        f.core.preflight_capital_command(&boundary, now).unwrap();
        deny_at(
            &mut f,
            row.clone().set("grant_generation", Json::int(2)),
            now,
        );
        deny_at(&mut f, row.clone().set("grant_id", Json::str("wrong")), now);
        deny_at(
            &mut f,
            row.clone().set("allocation_id", Json::str("B")),
            now,
        );
        deny_at(&mut f, row.clone().set("amount", Json::str("0")), now);
        deny_at(&mut f, row.clone().set("amount", Json::str("1501")), now);
        deny_at(&mut f, give_back("ordinary", "A", "500"), now);
        f.core.preflight_capital_command(&request, now).unwrap();
        let CapitalSubmission::Pending(receipt) = f
            .core
            .propose_capital_command(&request, now, &f.logical, &f.mono)
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(receipt.effect.str_field("returned_principal"), Ok("500"));
        assert_eq!(receipt.effect.str_field("other_cash"), Ok("0"));
        assert_eq!(free(&f, "desk-tickets"), cash("8500"));
        assert_eq!(free(&f, "A"), cash("1000"));
        assert_eq!(f.core.capital().remaining_principal(), cash("1500"));
        assert_eq!(
            f.core
                .propose_capital_command(&request, 1100, &f.logical, &f.mono)
                .unwrap(),
            CapitalSubmission::Pending(receipt.clone())
        );
        let mut restart = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        restart
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap();
        ack(&mut f, &receipt);
        assert_eq!(restart.semantic_digest(), f.core.semantic_digest());
        assert_eq!(free(&f, "desk-tickets"), cash("9000"));
        assert_eq!(f.core.capital().remaining_principal(), cash("2000"));
        assert_eq!(
            f.core.capital().remaining_task_principal("main-task"),
            Some(cash("1000"))
        );
        assert_eq!(f.core.capital().grant(), Some(&grant));
        assert!(!grant.contains_time(now));
        let revision = f.core.financial_revision();
        assert_eq!(
            f.core
                .propose_capital_command(&request, 1100, &f.logical, &f.mono)
                .unwrap(),
            CapitalSubmission::Durable(receipt)
        );
        assert_eq!(f.core.financial_revision(), revision);
        for denied in [
            row.clone().set("amount", Json::str("1")),
            row.set("command_id", Json::str("stale")),
            transfer("add", "ADD_PRINCIPAL", "A", "1"),
            allocate("rotate", "B", "1", "main-task"),
            give_back("ordinary", "A", "500"),
        ] {
            deny_at(&mut f, denied, now);
        }
        replay(&mut f, &opening);
    }
}

#[test]
fn operator_exit_preserves_fees_and_charged_loss_after_contract_deadline() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        grant_mode("3000", "3000", true, Mode::LiveControlled),
    );
    committed(&mut f, allocate("start", "A", "3000", "main-task"));
    committed(&mut f, activate("run", "A", 1, None));
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "1");
    spot_trade(&mut f, "A", 2, Side::Sell, "500", "0.5");
    committed(&mut f, command("revoke", "REVOKE"));
    let row = reviewed_exit(&f, "2498.5");
    deny_at(&mut f, row.clone(), 499);
    deny_at(&mut f, row.clone().set("amount", Json::str("2500")), 500);
    exit(&mut f, row);
    let a = f.core.capital().allocation("A").unwrap();
    assert_eq!(a.revolving.as_ref().unwrap().loss, cash("501.5"));
    assert_eq!(a.principal, cash("501.5"));
    assert_eq!(a.managed_principal().unwrap(), Cash::ZERO);
    assert_eq!(a.net_inflow().unwrap(), cash("501.5"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2498.5"));
    assert_eq!(free(&f, "desk-tickets"), cash("9498.5"));
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert!(f.core.capital().grant().unwrap().revoked);
    assert!(f
        .core
        .capital()
        .confirmed_contract(&strategy("A"))
        .is_none());
    replay(&mut f, &opening);
}

#[test]
fn operator_exit_cannot_bypass_stop_protection_open_orders_inventory_or_fees() {
    for case in [
        "stop",
        "protection",
        "open",
        "inventory",
        "fee",
        "legacy",
        "paper",
    ] {
        let mode = if case == "paper" {
            Mode::Paper
        } else {
            Mode::LiveControlled
        };
        let mut f = desk_mode(mode);
        let approval = if case == "legacy" {
            grant("3000", true, None)
        } else {
            grant_mode("3000", "2000", true, mode)
        };
        committed(&mut f, approval);
        committed(&mut f, allocate("start", "A", "1500", "main-task"));
        match case {
            "stop" => {
                f.core.stop("fixture", &f.logical, &f.mono).unwrap();
            }
            "protection" => {
                f.core
                    .change_risk(
                        "fixture-lock",
                        0,
                        "risk-owner",
                        "fixture",
                        None,
                        Json::object().set("locked", Json::Bool(true)),
                        &f.logical,
                        &f.mono,
                    )
                    .unwrap();
            }
            "open" => {
                manual(&mut f, "gtc", "100").unwrap();
            }
            "inventory" => {
                committed(&mut f, activate("run", "A", 1, None));
                spot_trade(&mut f, "A", 1, Side::Buy, "1000", "1");
            }
            "fee" => {
                let evidence = Json::parse(r#"{
                    "schema":"myrmeon-account-witness/1","risk_domain":"risk-sim",
                    "venue":"binance","product":"SPOT","account":"acct-sim","cutoff_ns":1000,
                    "coverage":{"from_ns":0,"through_ns":1000,"complete":true},
                    "positions":[],
                    "settlements":[{"id":"account-cost","kind":"ACCOUNT_FEE","asset":"USDT","amount":"-1","at_ns":950}],
                    "balances":[{"asset":"USDT","free":"14999","locked":"0"},{"asset":"BTC","free":"0","locked":"0"}]
                }"#).unwrap();
                assert!(f
                    .core
                    .reconcile_account_witness(&evidence, &f.logical, &f.mono)
                    .unwrap()
                    .is_empty());
                assert!(!f.core.desk_evidence_clear());
            }
            _ => {}
        }
        let row = reviewed_exit(&f, "100");
        deny_at(&mut f, row, 1000);
    }
}
