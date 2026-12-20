mod common;

use common::*;
use myrmeon_core::{
    capital::{CapitalCommand, CapitalReceipt, CapitalSubmission},
    core::{AmbiguousDeliveryReason, EconomicCore},
    event::{ApprovedOrderRef, DecisionReceipt, Disposition, DomainEventType, VenueReportKind},
    ids::{InstrumentId, Product, Side},
    oms::OrderState,
    Cash, Digest, Json, Price, Qty,
};
use std::collections::BTreeMap;

fn cash(value: &str) -> Cash {
    Cash::parse(value).unwrap()
}

fn command(id: &str, action: &str) -> Json {
    Json::object()
        .set("command_id", Json::str(id))
        .set("action", Json::str(action))
        .set("grant_id", Json::str("owner-capital"))
        .set("grant_generation", Json::int(1))
}

fn grant(limit: &str, additional: bool, turnover_limit: Option<&str>) -> Json {
    let mut task = Json::object()
        .set("max_principal", Json::str(limit))
        .set("allow_additional_principal", Json::Bool(additional));
    if let Some(limit) = turnover_limit {
        task = task.set("max_cumulative_notional", Json::str(limit));
    }
    command("operator-grant", "AUTHORIZE")
        .set("principal", Json::str("operator-approved-agent"))
        .set(
            "credential_binding",
            Json::str(Digest::of(b"verified fixture credential revision").hex()),
        )
        .set("principal_limit", Json::str(limit))
        .set("expires_at_ms", Json::int(1_000))
        .set(
            "task_limits",
            Json::object()
                .set("main-task", task.clone())
                .set("second-task", task),
        )
        .set("max_reinvest_bps", Json::int(10_000))
}

fn spec(mut row: Json, book: &str, amount: &str) -> Json {
    row = row
        .set("allocation_id", Json::str(book))
        .set("strategy_id", Json::str(book));
    row.set("amount", Json::str(amount))
        .set("allow_additional_principal", Json::Bool(true))
}

fn allocate(id: &str, book: &str, amount: &str, task: &str) -> Json {
    spec(command(id, "ALLOCATE"), book, amount).set("task_id", Json::str(task))
}

fn activate(id: &str, book: &str, generation: i64, execution: Option<&str>) -> Json {
    let definition = Json::object().set("fixture", Json::str(id));
    let kind = if execution.is_some() {
        "SINGLE_EXECUTION"
    } else {
        "CONTINUOUS"
    };
    let contract = Json::object()
        .set("allocation_id", Json::str(book))
        .set("strategy_id", Json::str(book))
        .set("contract_id", Json::str(id))
        .set("generation", Json::int(generation))
        .set(
            "manifest_digest",
            Json::str(Digest::of(format!("manifest {id}").as_bytes()).hex()),
        )
        .set(
            "program_digest",
            Json::str(Digest::of(format!("program {id}").as_bytes()).hex()),
        )
        .set(
            "config_digest",
            Json::str(Digest::of_json(&definition).hex()),
        )
        .set("definition", definition)
        .set("kind", Json::str(kind))
        .set(
            "execution_id",
            execution.map(Json::str).unwrap_or(Json::Null),
        )
        .set("expires_at_ms", Json::int(500));
    command(id, "ACTIVATE_CONTRACT").set("contract", contract)
}

fn settle(id: &str, book: &str) -> Json {
    command(id, "SETTLE_PROFIT").set("allocation_id", Json::str(book))
}

fn policy(id: &str, book: &str, bps: i64) -> Json {
    command(id, "SET_PROFIT_POLICY")
        .set("allocation_id", Json::str(book))
        .set("reinvest_bps", Json::int(bps))
}

fn submit(f: &mut Fixture, mut row: Json) -> myrmeon_core::Result<CapitalSubmission> {
    let instrument = f.core.config().descriptor.instrument.as_str();
    if row.str_field("action") == Ok("AUTHORIZE") && row.get("instruments").is_none() {
        row = row.set("instruments", Json::array(vec![Json::str(instrument)]));
    }
    if row.str_field("action") == Ok("ACTIVATE_CONTRACT") {
        let contract = row.get("contract").unwrap().clone();
        let definition = contract.get("definition").unwrap().clone();
        if definition.get("instrument").is_none() {
            let definition = definition.set("instrument", Json::str(instrument));
            let contract = contract
                .set(
                    "config_digest",
                    Json::str(Digest::of_json(&definition).hex()),
                )
                .set("definition", definition);
            row = row.set("contract", contract);
        }
    }
    f.core
        .propose_capital_command(&CapitalCommand::from_json(&row)?, 100, &f.logical, &f.mono)
}

fn pending(f: &mut Fixture, row: Json) -> CapitalReceipt {
    let CapitalSubmission::Pending(receipt) = submit(f, row).unwrap() else {
        panic!("new capital command must await ACK")
    };
    receipt
}

fn ack(f: &mut Fixture, receipt: &CapitalReceipt) {
    assert_eq!(
        f.core
            .ack_capital_command(receipt.epoch, receipt.sequence, receipt.event_id)
            .unwrap()
            .as_ref(),
        Some(receipt)
    );
}

fn committed(f: &mut Fixture, row: Json) -> CapitalReceipt {
    let receipt = pending(f, row);
    ack(f, &receipt);
    receipt
}

fn admit(
    f: &mut Fixture,
    book: &str,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
) -> DecisionReceipt {
    let d = &f.core.config().descriptor;
    let proposal = make_proposal(
        f,
        &strategy(book),
        slot,
        side,
        price,
        qty,
        d.product,
        d.instrument.as_str(),
    );
    f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap()
}

fn order(
    f: &mut Fixture,
    book: &str,
    slot: u32,
    side: Side,
    price: &str,
    qty: &str,
) -> ApprovedOrderRef {
    let outcome = admit(f, book, slot, side, price, qty);
    assert_eq!(outcome.disposition, Disposition::Accepted);
    outcome.order_refs[0].clone()
}

fn post(f: &mut Fixture, order: &ApprovedOrderRef, price: &str, qty: &str, fee: &str, trade: &str) {
    let mut report = fill_report(
        f,
        order,
        VenueReportKind::Filled,
        qty,
        price,
        fee,
        trade,
        order.instrument.as_str(),
    );
    report.fee_asset = f.core.config().quote.clone();
    if order.product == Product::PredictionClaim {
        report.gross_quote = Some(
            Price::parse(price)
                .unwrap()
                .mul_qty_floor(Qty::parse(qty).unwrap())
                .unwrap(),
        );
    }
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
}

#[test]
fn pool_split_and_matched_ack_interleave_with_existing_resting_fill() {
    let mut f = spot_core();
    let usdt = asset("USDT");
    f.core.install_balance(&usdt, cash("5000")).unwrap();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("initial", "source", "100", "main-task"));
    assert_eq!(f.core.ledger().unallocated(&usdt), cash("4900"));
    assert_eq!(f.core.capital().remaining_principal(), cash("400"));
    assert!(submit(
        &mut f,
        allocate("overspend", "overspend", "401", "main-task")
    )
    .is_err());
    assert!(submit(
        &mut f,
        allocate("bad-task", "bad-task", "1", "unapproved-task")
    )
    .is_err());

    let split = command("split", "SPLIT")
        .set("source_allocation_id", Json::str("source"))
        .set(
            "allocations",
            Json::array(vec![
                spec(Json::object(), "left", "60"),
                spec(Json::object(), "right", "40"),
            ]),
        );
    let mut duplicate_target = split.clone();
    duplicate_target = duplicate_target.set(
        "allocations",
        Json::array(vec![
            spec(Json::object(), "dup", "60"),
            spec(Json::object(), "dup", "40"),
        ]),
    );
    let before = f.core.to_state_json();
    assert!(submit(&mut f, duplicate_target).is_err());
    assert_eq!(f.core.to_state_json(), before);
    committed(&mut f, split);
    assert_eq!(
        f.core.capital().allocation("source").unwrap().principal,
        Cash::ZERO
    );
    assert_eq!(
        f.core.capital().allocation("left").unwrap().principal,
        cash("60")
    );
    assert_eq!(
        f.core.capital().allocation("right").unwrap().principal,
        cash("40")
    );
    assert_eq!(f.core.capital().remaining_principal(), cash("400"));
    assert_eq!(f.core.ledger().total(&usdt).unwrap(), cash("5000"));

    committed(&mut f, activate("left-v1", "left", 1, None));
    let right = pending(&mut f, activate("right-v1", "right", 1, None));
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("right"), 100)
        .is_none());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("left"), 100)
        .is_some());
    ack(&mut f, &right);
    let left_order = order(&mut f, "left", 1, Side::Buy, "20", "1");
    let start = transport_start(&f, &left_order, "fixture-writer", 1);
    f.core
        .install_transport_fact(&start, &f.logical, &f.mono)
        .unwrap();
    let mut venue_ack = fill_report(
        &f,
        &left_order,
        VenueReportKind::Accepted,
        "0",
        "20",
        "0",
        "",
        "BTCUSDT",
    );
    venue_ack.native_trade_id = None;
    f.core
        .apply_report(&venue_ack, &f.logical, &f.mono)
        .unwrap();
    assert_eq!(
        f.core.order(&left_order.logical_order_id).unwrap().state,
        OrderState::Acked
    );
    assert_eq!(
        f.core
            .capital()
            .order_owner(&left_order.logical_order_id)
            .unwrap()
            .generation,
        1
    );

    let topup = command("top-up", "ADD_PRINCIPAL")
        .set("allocation_id", Json::str("left"))
        .set("amount", Json::str("10"));
    let topup_receipt = pending(&mut f, topup.clone());
    assert_eq!(
        submit(&mut f, topup.clone()).unwrap(),
        CapitalSubmission::Pending(topup_receipt.clone())
    );
    assert!(submit(&mut f, topup.clone().set("amount", Json::str("11"))).is_err());
    assert!(f
        .core
        .ack_capital_command(
            topup_receipt.epoch,
            topup_receipt.sequence,
            Digest::of(b"wrong")
        )
        .is_err());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("left"), 100)
        .is_none());
    assert_eq!(
        admit(&mut f, "left", 2, Side::Buy, "1", "1")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    let right_order = order(&mut f, "right", 3, Side::Buy, "10", "1");
    post(
        &mut f,
        &left_order,
        "20",
        "1",
        "0.125",
        "resting-fill-after-management",
    );
    post(
        &mut f,
        &right_order,
        "10",
        "1",
        "0",
        "unrelated-fill-after-management",
    );
    let history = f.core.drain_events();
    assert!(f.core.recovery_image().is_err());
    assert!(f.core.compact_recovery_image().is_err());
    let cut = history
        .iter()
        .position(|event| event.event_id == topup_receipt.event_id)
        .unwrap();
    assert_eq!(
        history[cut].event_type,
        DomainEventType::CapitalManagementInstalled
    );
    assert!(history[cut + 1..]
        .iter()
        .any(|event| event.event_type == DomainEventType::FillApplied));
    let mut before_commit = EconomicCore::from_state_json(&opening).unwrap();
    before_commit.replay_events(&history[..cut]).unwrap();
    assert_eq!(
        before_commit
            .capital()
            .allocation("left")
            .unwrap()
            .principal,
        cash("60")
    );
    assert!(before_commit.capital().receipt("top-up").is_none());
    let mut after_commit = EconomicCore::from_state_json(&opening).unwrap();
    after_commit.replay_events(&history).unwrap();
    assert_eq!(
        after_commit.capital().receipt("top-up"),
        Some(&topup_receipt)
    );
    ack(&mut f, &topup_receipt);
    assert_eq!(f.core.to_state_json(), after_commit.to_state_json());
    assert_eq!(f.core.capital().remaining_principal(), cash("390"));
    let snapshot =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(snapshot.to_state_json(), after_commit.to_state_json());
    assert_eq!(
        submit(&mut f, topup).unwrap(),
        CapitalSubmission::Durable(topup_receipt)
    );
}

#[test]
fn resting_order_carries_its_original_owner_and_reservation_across_contract_handoff() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    let usdt = asset("USDT");
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("allocate", "A", "50", "main-task"));
    committed(&mut f, activate("first", "A", 1, None));
    let first = order(&mut f, "A", 1, Side::Buy, "10", "1");
    assert!(submit(&mut f, activate("unconfirmed-handoff", "A", 2, None)).is_err());
    let mut venue_ack = fill_report(
        &f,
        &first,
        VenueReportKind::Accepted,
        "0",
        "10",
        "0",
        "",
        "BTCUSDT",
    );
    venue_ack.native_trade_id = None;
    f.core
        .apply_report(&venue_ack, &f.logical, &f.mono)
        .unwrap();
    let held = f
        .core
        .ledger()
        .strategy(&strategy("A"))
        .unwrap()
        .assets
        .balance(&usdt)
        .reserved;
    let handoff = pending(&mut f, activate("second", "A", 2, None));
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 100)
        .is_none());
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("A"))
            .unwrap()
            .assets
            .balance(&usdt)
            .reserved,
        held
    );
    assert_eq!(
        f.core
            .capital()
            .order_owner(&first.logical_order_id)
            .unwrap()
            .generation,
        1
    );
    ack(&mut f, &handoff);
    let second = order(&mut f, "A", 2, Side::Buy, "20", "1");
    assert_eq!(
        f.core
            .capital()
            .order_owner(&second.logical_order_id)
            .unwrap()
            .generation,
        2
    );
    post(&mut f, &first, "10", "1", "0", "previous-generation-fill");
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("A"))
            .unwrap()
            .assets
            .balance(&usdt)
            .reserved,
        second.reserved_cash
    );
    assert_eq!(f.core.capital().remaining_principal(), cash("450"));
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(recovered.to_state_json(), f.core.to_state_json());
}

#[test]
fn principal_uses_actual_unallocated_cash_and_respects_stable_task_limits() {
    let mut f = spot_core();
    f.core.install_balance(&asset("USDT"), cash("50")).unwrap();
    committed(&mut f, grant("500", false, None));
    assert!(submit(&mut f, allocate("too-much-cash", "A", "60", "main-task")).is_err());
    committed(&mut f, allocate("original", "A", "25", "main-task"));
    assert!(submit(&mut f, allocate("bypass-top-up", "A2", "10", "main-task")).is_err());
    let add = command("top-up", "ADD_PRINCIPAL")
        .set("allocation_id", Json::str("A"))
        .set("amount", Json::str("10"));
    assert!(submit(&mut f, add).is_err());
    assert!(f
        .core
        .allocate(&strategy("A"), &asset("USDT"), cash("10"))
        .is_err());
    committed(&mut f, allocate("separate-task", "B", "25", "second-task"));
    assert_eq!(f.core.capital().remaining_principal(), cash("450"));
    assert_eq!(
        f.core
            .ledger()
            .available_unallocated(&asset("USDT"))
            .unwrap(),
        Cash::ZERO
    );
    let bad = settle("untrusted-pnl", "A").set("net_realized", Json::str("9999"));
    assert!(CapitalCommand::from_json(&bad).is_err());
}

#[test]
fn retained_profit_uses_net_fees_and_high_water_for_each_ratio() {
    for (bps, trading, retained) in [
        (0, "50", "20"),
        (5000, "60", "10"),
        (8000, "66", "4"),
        (10000, "70", "0"),
    ] {
        let mut f = spot_core();
        let usdt = asset("USDT");
        let opening = f.core.to_state_json();
        committed(&mut f, grant("500", true, None));
        committed(&mut f, allocate("allocate", "A", "50", "main-task"));
        committed(&mut f, activate("activate", "A", 1, None));
        committed(&mut f, policy("profit-policy", "A", bps));
        let buy = order(&mut f, "A", 1, Side::Buy, "25", "1");
        post(&mut f, &buy, "25", "1", "0.75", "buy-fee");
        assert!(submit(&mut f, settle("while-open", "A")).is_err());
        let sell = order(&mut f, "A", 2, Side::Sell, "46.25", "1");
        post(&mut f, &sell, "46.25", "1", "0.5", "sell-fee");
        assert_eq!(
            f.core
                .ledger()
                .strategy(&strategy("A"))
                .unwrap()
                .assets
                .balance(&usdt)
                .free,
            cash("70")
        );
        assert_eq!(
            admit(&mut f, "A", 3, Side::Buy, "51", "1")
                .disposition
                .code(),
            Some("CAPITAL_AUTHORIZATION")
        );

        let row = settle("settle", "A");
        let receipt = committed(&mut f, row.clone());
        let allocation = f.core.capital().allocation("A").unwrap();
        assert_eq!(receipt.effect.str_field("net_realized").unwrap(), "20");
        assert_eq!(allocation.trading_limit().unwrap(), cash(trading));
        assert_eq!(allocation.retained_profit, cash(retained));
        assert_eq!(f.core.ledger().retained_profit(&usdt), cash(retained));
        assert_eq!(f.core.ledger().total(&usdt).unwrap(), cash("10020"));
        assert_eq!(f.core.capital().remaining_principal(), cash("450"));
        assert_eq!(
            submit(&mut f, row).unwrap(),
            CapitalSubmission::Durable(receipt)
        );
        assert_eq!(
            committed(&mut f, settle("resettle", "A"))
                .effect
                .str_field("increment")
                .unwrap(),
            "0"
        );

        let buy = order(&mut f, "A", 4, Side::Buy, "20", "1");
        post(&mut f, &buy, "20", "1", "0", "drawdown-buy");
        let sell = order(&mut f, "A", 5, Side::Sell, "10", "1");
        post(&mut f, &sell, "10", "1", "0", "drawdown-sell");
        assert_eq!(
            committed(&mut f, settle("drawdown", "A"))
                .effect
                .str_field("increment")
                .unwrap(),
            "0"
        );
        let buy = order(&mut f, "A", 6, Side::Buy, "10", "1");
        post(&mut f, &buy, "10", "1", "0", "recovery-buy");
        let sell = order(&mut f, "A", 7, Side::Sell, "25", "1");
        post(&mut f, &sell, "25", "1", "0", "recovery-sell");
        assert_eq!(
            committed(&mut f, settle("recover-peak", "A"))
                .effect
                .str_field("increment")
                .unwrap(),
            "5"
        );
        let events = f.core.drain_events();
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&events).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
    }
}

#[test]
fn round_trip_turnover_survives_grant_renewal_and_restart() {
    let mut f = spot_core();
    let terms = grant("500", true, Some("50"));
    committed(&mut f, terms.clone());
    committed(&mut f, allocate("fund", "A", "60", "main-task"));
    committed(&mut f, activate("first", "A", 1, None));
    for (slot, side, trade) in [(1, Side::Buy, "buy"), (2, Side::Sell, "sell")] {
        let entry = order(&mut f, "A", slot, side, "20", "1");
        post(&mut f, &entry, "20", "1", "0", trade);
    }
    committed(&mut f, terms.set("command_id", Json::str("renew"))
        .set("grant_generation", Json::int(2)).set("expires_at_ms", Json::int(2000)));
    committed(&mut f, activate("second", "A", 2, None).set("grant_generation", Json::int(2)));
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(admit(&mut f, "A", 3, Side::Buy, "10.00000001", "1").disposition.code(),
        Some("CAPITAL_AUTHORIZATION"));
    let _exact_remaining = order(&mut f, "A", 4, Side::Buy, "10", "1");
}

#[test]
fn task_turnover_spans_sibling_books_without_blocking_other_tasks() {
    let mut f = spot_core();
    committed(&mut f, grant("500", true, Some("50")));
    for (book, task) in [("A", "main-task"), ("B", "main-task"), ("C", "second-task")] {
        committed(&mut f, allocate(&format!("alloc-{book}"), book, "60", task));
        committed(&mut f, activate(&format!("contract-{book}"), book, 1, None));
    }
    let a = order(&mut f, "A", 1, Side::Buy, "30", "1");
    assert_eq!(
        admit(&mut f, "B", 2, Side::Buy, "25", "1")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
    let _other_task = order(&mut f, "C", 3, Side::Buy, "30", "1");
    post(&mut f, &a, "30", "1", "0", "turnover-fill");
    assert_eq!(
        admit(&mut f, "B", 4, Side::Buy, "25", "1")
            .disposition
            .code(),
        Some("CAPITAL_AUTHORIZATION")
    );
    let _within_task = order(&mut f, "B", 5, Side::Buy, "20", "1");
}

#[test]
fn unknown_order_and_revoke_preserve_old_generation_and_execution_responsibility() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("allocate", "A", "50", "main-task"));
    committed(&mut f, activate("first", "A", 1, Some("economic-intent-1")));
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 500)
        .is_none());
    let first = order(&mut f, "A", 1, Side::Buy, "10", "1");
    assert!(f
        .core
        .capital()
        .execution_consumed_by("economic-intent-1")
        .is_some());
    let held = f
        .core
        .hold_unknown_obligation(
            &first.logical_order_id,
            AmbiguousDeliveryReason::OutcomeFactMissing,
            &Json::object(),
            &f.logical,
            &f.mono,
        )
        .unwrap();
    assert!(held.reservation_held);
    assert!(submit(&mut f, activate("replacement-too-early", "A", 2, None)).is_err());
    assert_eq!(
        admit(&mut f, "A", 2, Side::Buy, "10", "1")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    post(&mut f, &first, "10", "1", "0", "locally-unknown-late-fill");
    assert!(submit(
        &mut f,
        activate("reuse-execution", "A", 2, Some("economic-intent-1"))
    )
    .is_err());
    committed(&mut f, activate("replacement", "A", 2, None));
    assert_eq!(
        f.core
            .capital()
            .order_owner(&first.logical_order_id)
            .unwrap()
            .generation,
        1
    );
    let sell = order(&mut f, "A", 3, Side::Sell, "12", "1");
    let revoked = pending(&mut f, command("revoke", "REVOKE"));
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 100)
        .is_none());
    post(
        &mut f,
        &sell,
        "12",
        "1",
        "0",
        "old-contract-fill-after-revocation",
    );
    ack(&mut f, &revoked);
    assert!(f.core.capital().grant().unwrap().revoked);
    assert_eq!(
        f.core
            .capital()
            .order_owner(&sell.logical_order_id)
            .unwrap()
            .generation,
        2
    );
    assert_eq!(f.core.capital().remaining_principal(), cash("450"));
    let history = f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn unknown_venue_order_blocks_managed_sibling_book_until_trusted_ack() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    for book in ["A", "B"] {
        committed(
            &mut f,
            allocate(&format!("alloc-{book}"), book, "50", "main-task"),
        );
        committed(&mut f, activate(&format!("first-{book}"), book, 1, None));
    }
    let pending_order = order(&mut f, "A", 1, Side::Buy, "10", "1");
    let mut unknown = fill_report(
        &f,
        &pending_order,
        VenueReportKind::Unknown,
        "0",
        "10",
        "0",
        "",
        "BTCUSDT",
    );
    unknown.native_trade_id = None;
    unknown.venue_order_id.clear();
    f.core.apply_report(&unknown, &f.logical, &f.mono).unwrap();
    assert!(f.core.capital_domain_uncertain());
    assert_eq!(
        admit(&mut f, "B", 2, Side::Buy, "10", "1")
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    assert!(submit(&mut f, activate("blocked-b", "B", 2, None)).is_err());
    let mut history = f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert!(replay.capital_domain_uncertain());
    let snapshot =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert!(snapshot.capital_domain_uncertain());

    let mut ack = fill_report(
        &f,
        &pending_order,
        VenueReportKind::Accepted,
        "0",
        "10",
        "0",
        "",
        "BTCUSDT",
    );
    ack.native_trade_id = None;
    f.core.apply_report(&ack, &f.logical, &f.mono).unwrap();
    assert!(!f.core.capital_domain_uncertain());
    committed(&mut f, activate("safe-b", "B", 2, None));
    let _fresh = order(&mut f, "B", 3, Side::Buy, "10", "1");
    history.extend(f.core.drain_events());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn usd_m_wallet_liability_does_not_increase_tradable_principal() {
    use myrmeon_core::{capital::CapitalAccountLiability, ids::Mode};

    let mut f = perp_core();
    let mut config = f.core.config().clone();
    config.descriptor.mode = Mode::LiveControlled;
    f.core = EconomicCore::new(config, f.timeline.clone()).unwrap();
    f.core.install_balance(&asset("USDT"), cash("500")).unwrap();
    let approval = grant("100", false, None)
        .set("account_liability", Json::str("FULL_USD_M_WALLET"));
    let opening = f.core.to_state_json();
    committed(&mut f, approval.clone());
    committed(&mut f, allocate("margin", "A", "100", "main-task"));
    committed(&mut f, activate("reviewed-perp", "A", 1, None));
    assert_eq!(f.core.capital().grant().unwrap().account_liability, CapitalAccountLiability::FullUsdMWallet);
    assert_eq!(f.core.capital().remaining_principal(), Cash::ZERO);
    assert_eq!(f.core.ledger().available_unallocated(&asset("USDT")).unwrap(), cash("400"));
    assert!(f.core.capital().active_contract(&strategy("A"), 499).is_some());
    assert!(f.core.capital().active_contract(&strategy("A"), 500).is_none());
    assert!(submit(&mut f, approval.set("command_id", Json::str("increase-budget"))
        .set("grant_generation", Json::int(2)).set("principal_limit", Json::str("101"))).is_err());

    let mut partial = perp_core();
    partial.core = EconomicCore::from_state_json(&opening).unwrap();
    committed(&mut partial, grant("100", false, None));
    committed(&mut partial, allocate("margin", "A", "100", "main-task"));
    let rejected = submit(&mut partial, activate("unreviewed-perp", "A", 1, None)).unwrap_err();
    assert!(rejected.to_string().contains("CAPITAL_USDM_FULL_WALLET_APPROVAL_REQUIRED"));
}

#[test]
fn audit_a1_renewal_cannot_reduce_or_forget_an_existing_task_commitment() {
    let mut f = spot_core();
    let grant_doc = grant("500", true, None);
    committed(&mut f, grant_doc.clone());
    committed(&mut f, allocate("principal-before-renewal", "A", "70", "main-task"));
    committed(&mut f, command("split-before-renewal", "SPLIT").set("source_allocation_id", Json::str("A"))
        .set("allocations", Json::array(vec![spec(Json::object(), "B", "10"), spec(Json::object(), "C", "20")])));
    let before = f.core.to_state_json();
    f.core.drain_events();
    let no_topups = |limit: &str| Json::object().set("main-task", Json::object()
        .set("max_principal", Json::str(limit)).set("allow_additional_principal", Json::Bool(false)));
    let renewed = grant_doc.set("command_id", Json::str("renew-short-task"))
        .set("grant_generation", Json::int(2))
        .set("task_limits", no_topups("69"));
    assert!(submit(&mut f, renewed.clone()).is_err(), "renewal shrank the task below its previously committed 70");
    let omitted = renewed.clone().set("command_id", Json::str("renew-without-task"))
        .set("task_limits", Json::object().set("second-task", Json::object()
            .set("max_principal", Json::str("500")).set("allow_additional_principal", Json::Bool(true))));
    assert!(submit(&mut f, omitted).is_err());
    assert_eq!(f.core.to_state_json(), before);

    let valid = renewed.clone().set("command_id", Json::str("renew-exact-task")).set("task_limits", no_topups("70"));
    committed(&mut f, valid.clone());
    let add = command("renewed-topup", "ADD_PRINCIPAL").set("grant_generation", Json::int(2))
        .set("allocation_id", Json::str("B")).set("amount", Json::str("1"));
    assert!(submit(&mut f, add).unwrap_err().to_string().contains("disallows additional principal"));
    let activation = activate("legacy-contract", "A", 1, None).set("grant_generation", Json::int(2));
    committed(&mut f, activation.clone());
    let old_order = order(&mut f, "A", 5, Side::Buy, "100", "0.1");
    let mut events = f.core.drain_events();
    for event in &mut events[..2] {
        event.payload = event.payload.clone().set("schema", Json::str("myrmeon-capital-management/2"));
    }
    let request = events[0].payload.get("command").unwrap().clone().set("task_limits", no_topups("69"));
    events[0].payload = events[0].payload.clone().set("command", request);
    for event in &mut events[..2] {
        event.payload_digest = Digest::of_json(&event.payload);
        event.event_id = event.compute_event_id();
    }
    let mut recovered = spot_core();
    recovered.core = EconomicCore::from_state_json(&before).unwrap();
    recovered.core.replay_events(&events).unwrap();
    assert!(recovered.core.capital().active_contract(&strategy("A"), 100).is_none());
    assert!(submit(&mut recovered, activation.set("command_id", Json::str("blocked-new-contract"))).is_err());
    let refused = admit(&mut recovered, "A", 6, Side::Buy, "100", "0.1");
    assert!(matches!(refused.disposition, Disposition::Rejected { .. }));
    assert!(recovered.core.capital().order_owner(&old_order.logical_order_id).is_some());
    post(&mut recovered, &old_order, "100", "0.1", "0", "legacy-contract-fill");
    committed(&mut recovered, valid.set("command_id", Json::str("correct-lower-legacy-task"))
        .set("grant_generation", Json::int(3)));
}

#[test]
fn audit_a3_no_order_does_not_invalidate_a_verified_funding_cut() {
    use myrmeon_core::{event::Action, ids::Mode};

    let mut f = perp_core();
    let mut config = f.core.config().clone();
    config.descriptor.mode = Mode::LiveControlled;
    f.core = EconomicCore::new(config, f.timeline.clone()).unwrap();
    f.core.install_balance(&asset("USDT"), cash("500")).unwrap();
    committed(&mut f, grant("100", true, None).set("account_liability", Json::str("FULL_USD_M_WALLET")));
    committed(&mut f, allocate("funding-book", "A", "50", "main-task"));
    committed(&mut f, activate("funding-contract", "A", 1, None));
    let instrument = f.core.config().descriptor.instrument.as_str().to_owned();
    let opening = f.core.to_state_json();
    f.core.drain_events();
    let no_order = |f: &mut Fixture, slot| {
        let mut proposal = make_proposal(f, &strategy("A"), slot, Side::Buy, "100", "1", Product::Perpetual, &instrument);
        proposal.trigger_key.mode = Mode::LiveControlled;
        proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
        proposal.actions = vec![Action::NoOrder];
        let receipt = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted);
        assert!(receipt.order_refs.is_empty());
    };
    let request_sequence = f.core.usdm_funding_economic_sequence();
    let financial_revision = f.core.financial_revision();
    for slot in 1..=5 { no_order(&mut f, slot); }
    assert_eq!(f.core.financial_revision(), financial_revision + 5);
    assert_eq!(f.core.usdm_funding_economic_sequence(), request_sequence);
    let (from, through) = f.core.usdm_funding_window(200).unwrap();
    let observation = Json::object().set("from_ms", Json::int(from as i64)).set("through_ms", Json::int(through as i64))
        .set("account", Json::str(f.core.config().descriptor.account.as_str()))
        .set("instrument", Json::str(&instrument)).set("asset", Json::str("USDT"))
        .set("wallet", Json::str("502")).set("venue_flat", Json::Bool(true))
        .set("rows", Json::array(vec![Json::object().set("id", Json::str("123"))
            .set("at_ns", Json::int(150_000_000)).set("kind", Json::str("FUNDING"))
            .set("instrument", Json::str(&instrument)).set("asset", Json::str("USDT")).set("amount", Json::str("2"))]));
    f.core.observe_usdm_funding_window(request_sequence, observation.clone(), &f.logical, &f.mono).unwrap();
    let funding_sequence = f.core.seq();
    assert_eq!(f.core.usdm_funding_economic_sequence(), funding_sequence);
    assert!(!f.core.usdm_profit_funding_ready(funding_sequence - 1, 200));
    no_order(&mut f, 6);
    assert!(f.core.usdm_profit_funding_ready(funding_sequence, 200));

    let next = observation.set("through_ms", Json::int(201));
    f.core.observe_usdm_funding_window(funding_sequence, next.clone(), &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.usdm_funding_economic_sequence(), funding_sequence);
    assert_eq!(f.core.ledger().strategy(&strategy("A")).unwrap().assets.balance(&asset("USDT")).free, cash("52"));
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(recovered.to_state_json(), f.core.to_state_json());
    assert!(EconomicCore::from_state_json(&recovered.to_state_json()).unwrap().usdm_profit_funding_ready(recovered.seq(), 201));

    committed(&mut f, command("capital-actually-changed", "ADD_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("1")));
    assert!(!f.core.usdm_profit_funding_ready(f.core.seq(), 202));
    let next = next.set("through_ms", Json::int(202));
    assert!(f.core.observe_usdm_funding_window(funding_sequence, next.clone(), &f.logical, &f.mono).is_err());
    f.core.observe_usdm_funding_window(f.core.usdm_funding_economic_sequence(), next, &f.logical, &f.mono).unwrap();
    assert!(f.core.usdm_profit_funding_ready(f.core.seq(), 202));
}

#[test]
fn fixed_perp_books_funding_is_atomic_scoped_and_replayable() {
    use myrmeon_core::ids::Mode;
    let mut f = perp_core();
    let mut config = f.core.config().clone();
    config.descriptor.mode = Mode::LiveControlled;
    let primary = config.descriptor.instrument.clone();
    let other = InstrumentId::new("ETHUSDT").unwrap();
    f.core = EconomicCore::new(config, f.timeline.clone()).unwrap();
    let a = (primary.clone(),asset("BTC"),strategy("A"));
    let b = (other.clone(),asset("ETH"),strategy("B"));
    assert!(f.core.bind_perp_books(vec![a.clone(),a.clone()]).is_err());
    f.core.bind_perp_books(vec![a,b]).unwrap();
    f.core.install_balance(&asset("USDT"),cash("500")).unwrap();
    committed(&mut f,grant("100",true,None).set("account_liability",Json::str("FULL_USD_M_WALLET"))
        .set("instruments",Json::array(vec![Json::str(primary.as_str()),Json::str(other.as_str())])));
    committed(&mut f,allocate("margin-a","A","50","main-task"));
    committed(&mut f,allocate("margin-b","B","50","main-task"));
    assert!(submit(&mut f,activate("other-market","B",1,None)).is_err());
    let opening = f.core.to_state_json();
    f.core.drain_events();
    let (from,through) = f.core.usdm_funding_window(200).unwrap();
    let fact = |i: &InstrumentId,id:&str,amount:&str| Json::object()
        .set("kind",Json::str("FUNDING")).set("instrument",Json::str(i.as_str()))
        .set("id",Json::str(id)).set("amount",Json::str(amount))
        .set("asset",Json::str("USDT")).set("at_ns",Json::int(150_000_000));
    let observation = Json::object().set("from_ms",Json::int(from as i64)).set("through_ms",Json::int(through as i64))
        .set("account",Json::str(f.core.config().descriptor.account.as_str()))
        .set("instrument",Json::str(primary.as_str())).set("asset",Json::str("USDT"))
        .set("wallet",Json::str("501")).set("venue_flat",Json::Bool(true))
        .set("rows",Json::array(vec![fact(&primary,"11","2"),fact(&other,"12","-1")]));
    let post = |f:&mut Fixture, data| f.core.observe_usdm_funding_window(
        f.core.usdm_funding_economic_sequence(),data,&f.logical,&f.mono);
    assert!(post(&mut f,observation.clone().set("wallet",Json::str("502"))).is_err());
    assert_eq!(opening,f.core.to_state_json());
    post(&mut f,observation.clone()).unwrap();
    post(&mut f,observation.set("through_ms",Json::int(201))).unwrap();
    for (key,amount) in [("A","52"),("B","49")] {
        assert_eq!(f.core.ledger().strategy(&strategy(key)).unwrap().assets.balance(&asset("USDT")).free,cash(amount));
    }
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(restored.to_state_json(),f.core.to_state_json());
}

#[test]
fn perp_profit_counts_attributed_funding_and_preserves_the_single_margin_owner() {
    let mut f = perp_core();
    let usdt = asset("USDT");
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("margin", "A", "50", "main-task"));
    assert!(submit(
        &mut f,
        allocate("other-margin-owner", "B", "10", "second-task")
    )
    .is_err());
    committed(&mut f, activate("perp-contract", "A", 1, None));
    committed(&mut f, policy("perp-policy", "A", 5000));
    let buy = order(&mut f, "A", 1, Side::Buy, "100", "1");
    post(&mut f, &buy, "100", "1", "0.5", "entry");
    assert!(submit(&mut f, settle("open-margin", "A")).is_err());
    let sell = order(&mut f, "A", 2, Side::Sell, "124", "1");
    post(&mut f, &sell, "124", "1", "0.5", "exit");
    assert_eq!(f.core.perp().total_margin().unwrap(), Cash::ZERO);

    let d = &f.core.config().descriptor;
    let funding = Json::object()
        .set("id", Json::str("verified-funding"))
        .set("kind", Json::str("FUNDING"))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("-3"))
        .set("at_ns", Json::int(999))
        .set("instrument", Json::str(d.instrument.as_str()));
    let witness = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(d.risk_domain.as_str()))
        .set("venue", Json::str(d.venue.as_str()))
        .set("account", Json::str(d.account.as_str()))
        .set("product", Json::str(d.product.as_str()))
        .set("cutoff_ns", Json::int(1000))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(1000))
                .set("complete", Json::Bool(true)),
        )
        .set(
            "balances",
            Json::array(
                [("BTC", "2"), ("USDT", "10020")]
                    .into_iter()
                    .map(|(a, free)| {
                        Json::object()
                            .set("asset", Json::str(a))
                            .set("free", Json::str(free))
                            .set("locked", Json::str("0"))
                    })
                    .collect(),
            ),
        )
        .set("settlements", Json::array(vec![funding]))
        .set(
            "positions",
            Json::array(vec![Json::object()
                .set("instrument", Json::str(d.instrument.as_str()))
                .set("qty", Json::str("0"))
                .set("margin", Json::str("0"))]),
        );
    let problems = f
        .core
        .reconcile_account_witness(&witness, &f.logical, &f.mono)
        .unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let result = committed(&mut f, settle("funded-profit", "A"));
    assert_eq!(result.effect.str_field("net_realized").unwrap(), "20");
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .trading_limit()
            .unwrap(),
        cash("60")
    );
    assert_eq!(f.core.ledger().retained_profit(&usdt), cash("10"));
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(recovered.to_state_json(), f.core.to_state_json());
}

#[test]
fn prediction_profit_waits_for_finalized_redemption_and_counts_its_net_payout() {
    let mut f = spot_core();
    let pusd = asset("pUSD");
    let mut settings = config(Product::PredictionClaim, "PM.YES");
    settings.base = asset("PM.YES");
    settings.quote = pusd.clone();
    settings.descriptor.settlement_assets = vec![settings.base.clone(), pusd.clone()];
    f.core = EconomicCore::new(settings, f.timeline.clone()).unwrap();
    f.core.install_balance(&pusd, cash("200")).unwrap();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("claim-funds", "A", "50", "main-task"));
    committed(&mut f, activate("claim-contract", "A", 1, None));
    committed(&mut f, policy("claim-policy", "A", 8000));
    let buy = order(&mut f, "A", 1, Side::Buy, "0.5", "40");
    post(&mut f, &buy, "0.5", "40", "0.5", "acquired-outcome");
    let owners = Json::array(vec![Json::object()
        .set("strategy", Json::str("A"))
        .set("shares", Json::str("40"))]);
    let wallet = "0x000000000000000000000000000000000000000a";
    let plan = Json::object().set("wallet", Json::str(wallet)).set(
        "legs",
        Json::array(vec![Json::object()
            .set("instrument", Json::str("PM.YES"))
            .set("owners", owners.clone())]),
    );
    let hold = f
        .core
        .reserve_prediction_redemption(&plan, &f.logical, &f.mono)
        .unwrap();
    assert!(submit(&mut f, settle("unfinalized-claim", "A")).is_err());
    let mut history = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert!(f.core.pending_prediction_redemption(hold));
    assert!(submit(&mut f, settle("unfinalized-after-checkpoint", "A")).is_err());
    let fact = Json::object()
        .set("transaction_id", Json::str("a".repeat(64)))
        .set("wallet", Json::str(wallet))
        .set("reservation", Json::str(hold.hex()))
        .set(
            "legs",
            Json::array(vec![Json::object()
                .set("instrument", Json::str("PM.YES"))
                .set("burned_shares", Json::str("40"))
                .set("collateral_asset", Json::str("pUSD"))
                .set("received", Json::str("40"))
                .set("fee_asset", Json::str("pUSD"))
                .set("fee", Json::str("1"))
                .set("owners", owners)]),
        );
    assert!(f
        .core
        .apply_finalized_prediction_redemption(&fact, &f.logical, &f.mono)
        .unwrap());
    let result = committed(&mut f, settle("claim-profit", "A"));
    assert_eq!(result.effect.str_field("net_realized").unwrap(), "18.5");
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .trading_limit()
            .unwrap(),
        cash("64.8")
    );
    assert_eq!(f.core.ledger().retained_profit(&pusd), cash("3.7"));
    assert_eq!(f.core.ledger().total(&pusd).unwrap(), cash("218.5"));
    history.extend(f.core.drain_events());
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&history).unwrap();
    let snapshot = EconomicCore::from_recovery_image(f.core.recovery_image().unwrap()).unwrap();
    assert_eq!(recovered.to_state_json(), snapshot.to_state_json());
}

#[test]
fn scheduled_profit_cursor_survives_checkpoint_coalesces_missed_periods_and_expires() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("alloc-a", "A", "50", "main-task"));
    committed(&mut f, allocate("alloc-b", "B", "10", "main-task"));
    assert!(submit(&mut f, settle("missing-policy", "A")).is_err());
    committed(
        &mut f,
        policy("periodic-a", "A", 8000).set("period_ms", Json::int(100)),
    );
    committed(
        &mut f,
        policy("periodic-b", "B", 5000).set("period_ms", Json::int(110)),
    );
    assert!(submit(
        &mut f,
        settle("self-reported-ratio", "A").set("reinvest_bps", Json::int(10000))
    )
    .is_err());
    assert!(f.core.due_capital_settlement(199).is_none());
    let due = f.core.due_capital_settlement(550).unwrap();
    assert_eq!(due.to_json().int_field("due_at_ms").unwrap(), 200);
    let sibling = f
        .core
        .due_capital_settlement_after(550, Some((200, "A")))
        .unwrap();
    assert_eq!(sibling.to_json().str_field("allocation_id").unwrap(), "B");
    let mut history = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(f.core.due_capital_settlement(550), Some(due.clone()));
    let CapitalSubmission::Pending(receipt) = f
        .core
        .propose_capital_command(&due, 550, &f.logical, &f.mono)
        .unwrap()
    else {
        panic!("scheduled settlement should await ACK")
    };
    assert!(f.core.due_capital_settlement(551).is_none());
    ack(&mut f, &receipt);
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .profit_policy
            .unwrap()
            .next_due_ms,
        Some(600)
    );
    assert_eq!(
        f.core
            .propose_capital_command(&due, 900, &f.logical, &f.mono)
            .unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    assert!(f.core.due_capital_settlement(1000).is_none());
    history.extend(f.core.drain_events());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn loss_cannot_be_stranded_by_splitting_all_legacy_cash() {
    let mut f = spot_core();
    committed(&mut f, grant("5000", true, None));
    committed(&mut f, allocate("initial", "A", "3000", "main-task"));
    committed(&mut f, activate("active", "A", 1, None));
    let buy = order(&mut f, "A", 1, Side::Buy, "100", "10");
    post(&mut f, &buy, "100", "10", "0", "buy");
    let sell = order(&mut f, "A", 2, Side::Sell, "50", "10");
    post(&mut f, &sell, "50", "10", "0", "sell");
    let split = command("all", "SPLIT").set("source_allocation_id", Json::str("A"))
        .set("allocations", Json::array(vec![
            spec(Json::object(), "B", "1250"), spec(Json::object(), "C", "1250"),
        ]));
    let cmd = CapitalCommand::from_json(&split).unwrap();
    let before = f.core.to_state_json();
    assert!(f.core.preflight_capital_command(&cmd, 100).is_err());
    assert!(submit(&mut f, split).unwrap_err().to_string().contains("full split requires verified"));
    assert_eq!(before, f.core.to_state_json());
}

#[test]
fn full_split_rejects_unpriced_cost_without_changing_book_or_receipt() {
    let mut f = spot_core();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("initial", "A", "80", "main-task"));
    let split = command("all", "SPLIT").set("source_allocation_id", Json::str("A"))
        .set("allocations", Json::array(vec![
            spec(Json::object(), "B", "40"), spec(Json::object(), "C", "40"),
        ]));
    let cmd = CapitalCommand::from_json(&split).unwrap();
    let owner = strategy("A");
    f.core.ledger_mut().strategy_mut(&owner).unwrap().non_quote_fees.insert(asset("BNB"), cash("1"));
    let before = f.core.to_state_json();
    assert!(f.core.preflight_capital_command(&cmd, 100).is_err());
    assert!(submit(&mut f, split.clone()).unwrap_err().to_string().contains("unvalued non-quote fee"));
    assert_eq!(before, f.core.to_state_json());
    f.core.ledger_mut().strategy_mut(&owner).unwrap().non_quote_fees.remove(&asset("BNB"));
    let receipt = committed(&mut f, split.clone());
    assert!(f.core.verified_split_cash_only(&owner).unwrap());
    assert_eq!(submit(&mut f, split).unwrap(), CapitalSubmission::Durable(receipt));
}

#[test]
fn split_moves_only_transferable_principal_and_keeps_confirmed_order_reserve() {
    let mut f = spot_core();
    let usdt = asset("USDT");
    committed(&mut f, grant("500", true, None));
    committed(
        &mut f,
        allocate("source-cash", "source", "100", "main-task"),
    );
    committed(&mut f, activate("source-contract", "source", 1, None));
    let resting = order(&mut f, "source", 1, Side::Buy, "20", "1");
    let split = |last| {
        command("split-resting", "SPLIT")
            .set("source_allocation_id", Json::str("source"))
            .set(
                "allocations",
                Json::array(vec![
                    spec(Json::object(), "left", "60"),
                    spec(Json::object(), "right", last),
                ]),
            )
    };
    assert!(submit(&mut f, split("19")).is_err());
    let mut venue_ack = fill_report(
        &f,
        &resting,
        VenueReportKind::Accepted,
        "0",
        "20",
        "0",
        "",
        "BTCUSDT",
    );
    venue_ack.native_trade_id = None;
    f.core
        .apply_report(&venue_ack, &f.logical, &f.mono)
        .unwrap();
    assert!(submit(&mut f, split("20")).is_err());
    committed(&mut f, split("19"));
    let source = f.core.capital().allocation("source").unwrap();
    assert_eq!(source.principal, cash("21"));
    assert_eq!(
        source.principal_sources.as_ref().unwrap().split_out,
        cash("79")
    );
    let child = f
        .core
        .capital()
        .allocation("left")
        .unwrap()
        .principal_sources
        .as_ref()
        .unwrap();
    assert_eq!(child.source_allocation_id.as_deref(), Some("source"));
    assert_eq!(child.split_in, cash("60"));
    assert_eq!(
        f.core
            .ledger()
            .strategy(&strategy("source"))
            .unwrap()
            .assets
            .balance(&usdt)
            .reserved,
        resting.reserved_cash
    );
    assert_eq!(f.core.capital().remaining_principal(), cash("400"));
    assert_eq!(f.core.ledger().total(&usdt).unwrap(), cash("10000"));
}

#[test]
fn capital_view_requires_fresh_marks_and_refuses_unexplained_book_cash() {
    let mut f = spot_core();
    let owner = strategy("A");
    let usdt = asset("USDT");
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("initial", "A", "50", "main-task"));
    committed(
        &mut f,
        command("additional", "ADD_PRINCIPAL")
            .set("allocation_id", Json::str("A"))
            .set("amount", Json::str("20")),
    );
    committed(&mut f, activate("active", "A", 1, None));
    committed(&mut f, policy("settlement-policy", "A", 8000));
    // An external account cash posting is not strategy profit. It changes only the
    // independently available, unallocated quote bucket.
    let d = &f.core.config().descriptor;
    let inbound = Json::object()
        .set("id", Json::str("account-transfer"))
        .set("kind", Json::str("TRANSFER"))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("200"))
        .set("at_ns", Json::int(900));
    let evidence = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str(d.risk_domain.as_str()))
        .set("venue", Json::str(d.venue.as_str()))
        .set("account", Json::str(d.account.as_str()))
        .set("product", Json::str(d.product.as_str()))
        .set("cutoff_ns", Json::int(1000))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(1000))
                .set("complete", Json::Bool(true)),
        )
        .set("settlements", Json::array(vec![inbound]))
        .set("positions", Json::array(vec![]))
        .set(
            "balances",
            Json::array(
                [("USDT", "10200"), ("BTC", "2")]
                    .into_iter()
                    .map(|(a, amount)| {
                        Json::object()
                            .set("asset", Json::str(a))
                            .set("free", Json::str(amount))
                            .set("locked", Json::str("0"))
                    })
                    .collect(),
            ),
        );
    assert!(f
        .core
        .reconcile_account_witness(&evidence, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    let flat = f.core.capital_book_view(&owner, &BTreeMap::new()).unwrap();
    assert_eq!(flat.str_field("free_cash").unwrap(), "70");
    assert_eq!(flat.str_field("net_realized_profit").unwrap(), "0");
    assert_eq!(
        flat.get("principal_sources")
            .unwrap()
            .str_field("added")
            .unwrap(),
        "20"
    );
    let buy = order(&mut f, "A", 1, Side::Buy, "20", "1");
    post(&mut f, &buy, "20", "1", "0", "market-entry");
    let missing = f.core.capital_book_view(&owner, &BTreeMap::new()).unwrap();
    assert_eq!(missing.str_field("deployed_capital").unwrap(), "20");
    assert_eq!(missing.get("unrealized_profit"), Some(&Json::Null));
    assert!(missing
        .str_field("unrealized_unavailable_reason")
        .unwrap()
        .contains("authoritative mark"));
    let fresh = BTreeMap::from([(buy.instrument.clone(), Price::parse("30").unwrap())]);
    assert_eq!(
        f.core
            .capital_book_view(&owner, &fresh)
            .unwrap()
            .str_field("unrealized_profit")
            .unwrap(),
        "10"
    );
    let sell = order(&mut f, "A", 2, Side::Sell, "30", "1");
    post(&mut f, &sell, "30", "1", "0", "market-exit");
    assert_eq!(
        f.core
            .capital_book_view(&owner, &BTreeMap::new())
            .unwrap()
            .str_field("net_realized_profit")
            .unwrap(),
        "10"
    );
    // Simulate an unsupported cash mutation crossing the trusted ledger boundary.
    f.core
        .ledger_mut()
        .strategy_mut(&owner)
        .unwrap()
        .assets
        .credit_free(&usdt, cash("1"))
        .unwrap();
    assert!(submit(&mut f, settle("unexplained-cash", "A"))
        .unwrap_err()
        .to_string()
        .contains("posted cash"));
    f.core
        .ledger_mut()
        .strategy_mut(&owner)
        .unwrap()
        .assets
        .debit_free(&usdt, cash("1"))
        .unwrap();
    f.core
        .ledger_mut()
        .strategy_mut(&owner)
        .unwrap()
        .non_quote_fees
        .insert(asset("BNB"), cash("1"));
    assert!(submit(&mut f, settle("unvalued-fee", "A"))
        .unwrap_err()
        .to_string()
        .contains("unvalued non-quote fee"));
    f.core
        .ledger_mut()
        .strategy_mut(&owner)
        .unwrap()
        .non_quote_fees
        .remove(&asset("BNB"));
    let observed_fee = Json::object()
        .set("id", Json::str("account-cost"))
        .set("kind", Json::str("ACCOUNT_FEE"))
        .set("asset", Json::str("USDT"))
        .set("amount", Json::str("-1"))
        .set("at_ns", Json::int(950));
    let prior_transfer = evidence.get("settlements").unwrap().as_array().unwrap()[0].clone();
    let evidence = evidence
        .set(
            "settlements",
            Json::array(vec![prior_transfer, observed_fee]),
        )
        .set(
            "balances",
            Json::array(
                [("USDT", "10209"), ("BTC", "2")]
                    .into_iter()
                    .map(|(a, amount)| {
                        Json::object()
                            .set("asset", Json::str(a))
                            .set("free", Json::str(amount))
                            .set("locked", Json::str("0"))
                    })
                    .collect(),
            ),
        );
    assert!(f
        .core
        .reconcile_account_witness(&evidence, &f.logical, &f.mono)
        .unwrap()
        .is_empty());
    for id in ["unattributed-account-fee", "unattributed-after-restart"] {
        let state = f.core.to_state_json();
        assert!(submit(&mut f, settle(id, "A"))
            .unwrap_err()
            .to_string()
            .contains("account fee lacks verified capital book attribution"));
        assert_eq!(state, f.core.to_state_json());
        if id == "unattributed-account-fee" {
            f.core = EconomicCore::from_state_json(&state).unwrap();
        }
    }
}

#[test]
fn stable_instruments_survive_grant_renewal_and_fence_order_placement() {
    let mut f = spot_core();
    f.core
        .install_spot_instrument(InstrumentId::new("ETHUSDT").unwrap(), asset("ETH"))
        .unwrap();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("fund-a", "A", "50", "main-task"));
    let other_route = |row: Json| {
        let contract = row.get("contract").unwrap().clone();
        let definition = contract
            .get("definition")
            .unwrap()
            .clone()
            .set("instrument", Json::str("ETHUSDT"));
        row.set(
            "contract",
            contract
                .set(
                    "config_digest",
                    Json::str(Digest::of_json(&definition).hex()),
                )
                .set("definition", definition),
        )
    };
    assert!(submit(
        &mut f,
        other_route(activate("unapproved-eth", "A", 1, None))
    )
    .is_err());
    committed(&mut f, activate("first-route", "A", 1, None));
    committed(
        &mut f,
        grant("500", true, None)
            .set("command_id", Json::str("renew"))
            .set("grant_generation", Json::int(2))
            .set(
                "instruments",
                Json::array(vec![Json::str("BTCUSDT"), Json::str("ETHUSDT")]),
            ),
    );
    assert!(submit(
        &mut f,
        other_route(activate("change-book-route", "A", 2, None))
            .set("grant_generation", Json::int(2))
    )
    .is_err());
    committed(
        &mut f,
        activate("same-book-route", "A", 2, None).set("grant_generation", Json::int(2)),
    );
    committed(
        &mut f,
        allocate("fund-b", "B", "50", "main-task").set("grant_generation", Json::int(2)),
    );
    committed(
        &mut f,
        other_route(activate("new-book-eth", "B", 1, None)).set("grant_generation", Json::int(2)),
    );
    let wrong = make_proposal(
        &f,
        &strategy("A"),
        1,
        Side::Buy,
        "5",
        "1",
        Product::Spot,
        "ETHUSDT",
    );
    assert_eq!(
        f.core
            .admit(&wrong, &f.logical, &f.mono, None)
            .unwrap()
            .disposition
            .code(),
        Some("CAPITAL_CONTRACT_AUTHORITY")
    );
    assert_eq!(
        f.core
            .capital()
            .allocation("A")
            .unwrap()
            .bound_instrument
            .as_ref()
            .unwrap()
            .as_str(),
        "BTCUSDT"
    );
    assert_eq!(
        f.core
            .capital()
            .allocation("B")
            .unwrap()
            .bound_instrument
            .as_ref()
            .unwrap()
            .as_str(),
        "ETHUSDT"
    );
}

#[test]
fn managed_inventory_basis_tracks_partial_fifo_use_and_rebuilds_from_checkpoint() {
    let mut f = spot_core();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("fund", "A", "70", "main-task"));
    committed(&mut f, activate("activate", "A", 1, None));
    let first = order(&mut f, "A", 1, Side::Buy, "20", "1");
    post(&mut f, &first, "20", "1", "0", "first");
    let second = order(&mut f, "A", 2, Side::Buy, "30", "1");
    post(&mut f, &second, "30", "1", "0", "second");
    let sell = order(&mut f, "A", 3, Side::Sell, "40", "1.5");
    post(&mut f, &sell, "40", "1.5", "0", "partial-close");
    let marks = BTreeMap::from([(first.instrument.clone(), Price::parse("40").unwrap())]);
    let view = f.core.capital_book_view(&strategy("A"), &marks).unwrap();
    assert_eq!(view.str_field("deployed_capital").unwrap(), "15");
    assert_eq!(view.str_field("unrealized_profit").unwrap(), "5");
    f.core.drain_events();
    let restored =
        EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(
        restored.capital_book_view(&strategy("A"), &marks).unwrap(),
        view
    );
}

#[test]
fn distinct_account_grant_task_and_draw_limits_survive_renewal() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    for bad in [grant("999999999999999999.99999999", false, None),
                grant("100001", false, None),
                grant("3001", false, None).set("principal_limit", Json::str("3000"))] {
        let bad = bad.set("instruments", Json::array(vec![Json::str("BTCUSDT")]));
        let cmd = CapitalCommand::from_json(&bad).unwrap();
        assert!(f.core.preflight_capital_command(&cmd, 100).is_err());
        assert!(submit(&mut f, bad).is_err());
        assert_eq!(opening, f.core.to_state_json());
    }
    let terms = grant("2000", true, None)
        .set("principal_limit", Json::str("3000"))
        .set("max_reinvest_bps", Json::int(3000));
    committed(&mut f, terms.clone());
    let first = allocate("first-800", "A", "800", "main-task");
    let receipt = committed(&mut f, first.clone());
    assert_eq!(submit(&mut f, first).unwrap(), CapitalSubmission::Durable(receipt));
    let quote = asset("USDT");
    assert_eq!(f.core.ledger().available_unallocated(&quote).unwrap(), cash("9200"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2200"));
    let excess = allocate("too-much", "B", "1200.00000001", "main-task");
    assert!(submit(&mut f, excess).is_err());
    committed(&mut f, terms.set("command_id", Json::str("renew-same-terms"))
        .set("grant_generation", Json::int(2)).set("expires_at_ms", Json::int(2000)));
    let renewed = f.core.capital().grant().unwrap();
    assert_eq!(renewed.principal_limit, cash("3000"));
    assert_eq!(renewed.max_reinvest_bps, 3000);
    assert_eq!(renewed.task_limits["main-task"].max_principal, cash("2000"));
    assert_eq!(f.core.capital().remaining_principal(), cash("2200"));
    committed(&mut f, allocate("remaining-1200", "B", "1200", "main-task")
        .set("grant_generation", Json::int(2)));
    assert_eq!(f.core.capital().remaining_principal(), cash("1000"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn renewed_reinvestment_cap_blocks_old_policy_without_resetting_high_water() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None));
    committed(&mut f, allocate("allocate", "A", "200", "main-task"));
    committed(&mut f, activate("active", "A", 1, None));
    committed(&mut f, policy("initial-policy", "A", 8000));
    for (slot, price) in [(1, "80"), (3, "40")] {
        let buy = order(&mut f, "A", slot, Side::Buy, "20", "1");
        post(&mut f, &buy, "20", "1", "0", &format!("buy-{slot}"));
        let sell = order(&mut f, "A", slot + 1, Side::Sell, price, "1");
        post(&mut f, &sell, price, "1", "0", &format!("sell-{slot}"));
        if slot == 1 {
            let receipt = committed(&mut f, settle("first", "A"));
            assert_eq!(receipt.effect.str_field("increment"), Ok("60"));
        }
    }
    committed(&mut f, grant("500", true, None)
        .set("command_id", Json::str("renew-lower"))
        .set("grant_generation", Json::int(2)).set("max_reinvest_bps", Json::int(3000)));
    assert!(f.core.capital().confirmed_contract(&strategy("A")).is_none());
    let generation_two = |row: Json| row.set("grant_generation", Json::int(2));
    let prior = f.core.to_state_json();
    for attempt in [settle("above-policy", "A"), policy("above-limit", "A", 3001)] {
        assert!(matches!(submit(&mut f, generation_two(attempt)),
            Err(myrmeon_core::EconError::Conflict { what: "profit reinvestment exceeds grant policy" })));
    }
    assert_eq!(f.core.to_state_json(), prior);
    committed(&mut f, generation_two(policy("new-policy", "A", 3000)));
    assert_eq!(f.core.capital().allocation("A").unwrap().profit_high_water, cash("60"));
    let receipt = committed(&mut f, generation_two(settle("second", "A")));
    for (key, value) in [("net_realized","80"), ("increment","20"), ("reinvested","6"), ("retained","14")] {
        assert_eq!(receipt.effect.str_field(key), Ok(value));
    }
    assert_eq!(f.core.capital().allocation("A").unwrap().profit_high_water, cash("80"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn blocked_two_second_book_returns_to_rotation_with_one_second_sibling() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("500", true, None).set("expires_at_ms", Json::int(60_000)));
    for (id, period) in [("A", 2000), ("B", 1000)] {
        committed(&mut f, allocate(&format!("book-{id}"), id, "100", "main-task"));
        committed(&mut f, policy(&format!("policy-{id}"), id, 3000)
            .set("period_ms", Json::int(period)));
    }
    committed(&mut f, activate("active", "A", 1, None));
    let buy = order(&mut f, "A", 1, Side::Buy, "20", "1");
    post(&mut f, &buy, "20", "1", "0", "buy");
    let sell = order(&mut f, "A", 2, Side::Sell, "40", "1");
    let mut cursor = myrmeon_core::capital::CapitalSettlementCursor::default();
    let mut settled = Vec::new();
    let mut refused = false;
    for now in (2100..=12100).step_by(1000) {
        let Some(cmd) = cursor.next_due(&f.core, now) else { continue; };
        let row = cmd.to_json();
        let id = row.str_field("allocation_id").unwrap();
        let due = row.int_field("due_at_ms").unwrap() as u64;
        let result = f.core.propose_capital_command(&cmd, now, &f.logical, &f.mono);
        if id == "A" && !refused {
            assert!(result.is_err());
            refused = true;
            post(&mut f, &sell, "40", "1", "0", "sell");
            continue;
        }
        let CapitalSubmission::Pending(receipt) = result.unwrap() else { panic!("not new"); };
        ack(&mut f, &receipt);
        assert_eq!(f.core.propose_capital_command(&cmd, now, &f.logical, &f.mono).unwrap(),
            CapitalSubmission::Durable(receipt));
        assert!(!settled.contains(&(id.to_owned(), due)));
        settled.push((id.to_owned(), due));
    }
    assert!(refused);
    assert!(settled.contains(&("A".to_owned(), 2100)), "{settled:?}");
    assert!(settled.iter().filter(|(id,_)| id=="A").count() >= 2);
    assert!(settled.iter().filter(|(id,_)| id=="B").count() >= 2);
    assert_eq!(f.core.capital().allocation("A").unwrap().reinvested_profit, cash("6"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
}

#[test]
fn exit_estimate_uses_bid_for_long_and_ask_for_short_without_changing_risk_marks() {
    for (side, expected) in [(Side::Buy, "-2"), (Side::Sell, "-3")] {
        let mut f = perp_core();
        committed(&mut f, grant("500", true, None));
        committed(&mut f, allocate("margin", "A", "50", "main-task"));
        committed(&mut f, activate("perp-contract", "A", 1, None));
        let entry = order(&mut f, "A", 1, side, "100", "1");
        post(&mut f, &entry, "100", "1", "0.5", "entry");
        let before = f.core.to_state_json();
        let prices = |price| BTreeMap::from([(entry.instrument.clone(), Price::parse(price).unwrap())]);
        let owner = strategy("A");
        let view = f.core.capital_book_exit_view(&owner, &prices("98"), &prices("103")).unwrap();
        assert_eq!(view.str_field("unrealized_profit"), Ok(expected));
        assert_eq!(view.str_field("unrealized_basis"), Ok("EXIT_BEST_BID_LONG_BEST_ASK_SHORT"));
        assert_eq!(view.bool_field("exit_fees_included"), Ok(false));
        let no_side = match side {
            Side::Buy => f.core.capital_book_exit_view(&owner, &BTreeMap::new(), &prices("103")),
            Side::Sell => f.core.capital_book_exit_view(&owner, &prices("98"), &BTreeMap::new()),
        }.unwrap();
        assert_eq!(no_side.get("unrealized_profit"), Some(&Json::Null));
        assert_eq!(f.core.capital_book_view(&owner, &prices("100")).unwrap()
            .str_field("unrealized_profit"), Ok("0"));
        assert_eq!(f.core.to_state_json(), before);
    }
}

#[path="capital_management/desk.rs"]
mod desk;

#[test]
fn decisions_without_orders_do_not_install_strategy_books() {
    use myrmeon_core::event::Action;

    let mut f = spot_core();
    let opening = f.core.to_state_json();
    let owner = strategy("manual");
    let rejected = admit(&mut f, "manual", 1, Side::Buy, "100", "1");
    assert_eq!(rejected.disposition.code(), Some("INSUFFICIENT_FUNDS"));
    assert!(rejected.order_refs.is_empty());
    assert!(f.core.ledger().strategy(&owner).is_none());
    let checkpoint = f.core.to_state_json();

    let mut proposal = make_proposal(&f, &owner, 2, Side::Buy, "100", "1", Product::Spot, "BTCUSDT");
    proposal.actions = vec![Action::NoOrder];
    let accepted = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
    assert_eq!(accepted.disposition, Disposition::Accepted);
    assert!(accepted.order_refs.is_empty());
    assert!(f.core.ledger().strategy(&owner).is_none());

    let history = f.core.drain_events();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].event_type, DomainEventType::DecisionRejected);
    assert_eq!(history[1].event_type, DomainEventType::DecisionAccepted);
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history[..1]).unwrap();
    assert_eq!(replay.to_state_json(), checkpoint);
    let mut restored = EconomicCore::from_state_json(&checkpoint).unwrap();
    for core in [&mut replay, &mut restored] {
        core.replay_events(&history[1..]).unwrap();
        assert_eq!(core.semantic_digest(), f.core.semantic_digest());
        assert_eq!(core.to_state_json(), f.core.to_state_json());
    }
}
