//! G4. Pin the present cash and cancellation boundaries on an offline controlled desk.
use super::*;
use myrmeon_core::{
    event::{Action, TransportKind, VenueReport},
    ledger::Balance,
    native_order::NativeOrder,
    EconError,
};

const CLOSED: &str = "desk exit requires closed orders and an inactive contract";
const INACTIVE: &str = "capital grant expired, revoked or stopped";
const UNSETTLED: &str =
    "capital book has open or unknown orders, positions, or settlement responsibility";

fn funded() -> (Fixture, Json) {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(
        &mut f,
        grant_mode("2000", "2000", true, Mode::LiveControlled),
    );
    committed(&mut f, allocate("fund-A", "A", "800", "main-task"));
    committed(&mut f, allocate("fund-B", "B", "400", "main-task"));
    (f, opening)
}

fn blocked(f: &mut Fixture, row: &Json, now: u64, what: &'static str) {
    let command = CapitalCommand::from_json(row).unwrap();
    let before = f.core.to_state_json();
    let count = f.core.pending_event_count();
    for _ in 0..2 {
        assert_eq!(
            f.core.preflight_capital_command(&command, now),
            Err(EconError::Conflict { what })
        );
        assert_eq!(
            f.core
                .propose_capital_command(&command, now, &f.logical, &f.mono),
            Err(EconError::Conflict { what })
        );
        assert_eq!(f.core.capital_command_receipt(&command).unwrap(), None);
        assert_eq!(f.core.to_state_json(), before);
        assert_eq!(f.core.pending_event_count(), count);
    }
}

fn balance(f: &Fixture, owner: &str, free: &str, reserved: &str) {
    let book = f.core.ledger().strategy(&strategy(owner)).unwrap();
    assert_eq!(
        book.assets.balance(&asset("USDT")),
        Balance {
            free: cash(free),
            reserved: cash(reserved),
            settlement_due: Cash::ZERO,
        }
    );
}

#[test]
fn g4_revoked_flat_book_waits_for_its_contract_deadline_then_returns_once() {
    let (mut f, opening) = funded();
    committed(&mut f, activate("run-A", "A", 1, None));
    committed(&mut f, command("revoke", "REVOKE"));
    assert!(f.core.capital().grant().unwrap().revoked);
    assert!(!f.core.capital().grant_expired());
    assert!(f
        .core
        .capital()
        .active_contract(&strategy("A"), 101)
        .is_none());
    assert_eq!(
        f.core.reviewed_desk_return("A", cash("800")).unwrap(),
        (cash("800"), Cash::ZERO)
    );
    blocked(&mut f, &give_back("ordinary", "A", "800"), 101, INACTIVE);
    let row = reviewed_exit(&f, "800");
    blocked(&mut f, &row, 499, CLOSED);
    let request = CapitalCommand::from_json(&row).unwrap();
    f.core.preflight_capital_command(&request, 500).unwrap();
    let CapitalSubmission::Pending(receipt) = f
        .core
        .propose_capital_command(&request, 500, &f.logical, &f.mono)
        .unwrap()
    else {
        panic!("new exit requires ACK")
    };
    let mut events = f.core.drain_events();
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let revision = f.core.financial_revision();
    assert_eq!(
        f.core
            .propose_capital_command(&request, 501, &f.logical, &f.mono)
            .unwrap(),
        CapitalSubmission::Pending(receipt.clone())
    );
    balance(&f, "A", "0", "0");
    balance(&f, "desk-tickets", "8800", "800");
    ack(&mut f, &receipt);
    assert_eq!(
        f.core
            .propose_capital_command(&request, 502, &f.logical, &f.mono)
            .unwrap(),
        CapitalSubmission::Durable(receipt)
    );
    assert_eq!(f.core.financial_revision(), revision);
    balance(&f, "desk-tickets", "9600", "0");
    balance(&f, "B", "400", "0");
    assert!(f.core.capital().grant().unwrap().revoked);
    assert!(f.core.capital().confirmed_grant().is_none());
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("15000")
    );
    events.extend(f.core.drain_events());
    replay_history(&f, &opening, &events);
}

fn resting_buy(f: &mut Fixture, book: &str) -> (ApprovedOrderRef, VenueReport) {
    committed(f, activate("run", book, 1, None));
    let mut p = make_proposal(
        f,
        &strategy(book),
        1,
        Side::Buy,
        "100",
        "1",
        Product::Spot,
        "BTCUSDT",
    );
    p.trigger_key.mode = Mode::LiveControlled;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    let price = Price::parse("100").unwrap();
    p.actions = vec![Action::PlaceNative {
        venue: VenueId::new("binance").unwrap(),
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        product: Product::Spot,
        side: Side::Buy,
        price,
        qty: Qty::parse("1").unwrap(),
        total_pusd: None,
        reduce_only: false,
        native_order: NativeOrder {
            order_type: "LIMIT".into(),
            time_in_force: Some("GTC".into()),
            ..Default::default()
        },
    }];
    let mut admitted = f.core.admit(&p, &f.logical, &f.mono, Some(price)).unwrap();
    assert_eq!(admitted.disposition, Disposition::Accepted);
    let order = admitted.order_refs.remove(0);
    let fact = transport_start(f, &order, "writer", 1);
    f.core
        .install_transport_fact(&fact, &f.logical, &f.mono)
        .unwrap();
    let mut report = fill_report(
        f,
        &order,
        VenueReportKind::Accepted,
        "0",
        "0",
        "0",
        "",
        "BTCUSDT",
    );
    report.venue = order.venue.clone();
    report.venue_order_id = "117".into();
    report.native_trade_id = None;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.confirmed_order_approval(&order.logical_order_id),
        Some(admitted.accepted_cursor)
    );
    report.kind = VenueReportKind::Canceled;
    (order, report)
}

fn cancel_after_revoke(f: &mut Fixture, order: &ApprovedOrderRef) {
    let id = order.logical_order_id;
    let owner = f.core.capital().order_owner(&id).unwrap().clone();
    let cursor = f.core.confirmed_order_approval(&id).unwrap();
    let revoke = pending(f, command("revoke", "REVOKE"));
    assert_eq!(
        f.core
            .capital()
            .cancellation_owner(&id, &order.instrument, cursor, cursor),
        None
    );
    ack(f, &revoke);
    assert_eq!(
        f.core
            .capital()
            .cancellation_owner(&id, &order.instrument, cursor, cursor - 1),
        None
    );
    assert_eq!(
        f.core
            .capital()
            .cancellation_owner(&id, &order.instrument, cursor, cursor),
        Some(&owner)
    );
    assert!(f
        .core
        .capital()
        .confirmed_contract(&owner.strategy)
        .is_none());
    let fingerprint = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
    let cancel = |core: &mut EconomicCore, key: &str, fingerprint| {
        core.operator_cancel(
            &owner.strategy,
            id,
            order.auth_generation,
            fingerprint,
            key,
            Digest::of(key.as_bytes()),
            f.mono.ticks_ns + 100,
            &f.logical,
            &f.mono,
        )
    };
    let (seq, intent) = cancel(&mut f.core, "cancel", fingerprint).unwrap();
    let intent = intent.unwrap();
    assert_eq!(intent.target().logical_order_id, id);
    assert_eq!(intent.native_order_id(), Some("117"));
    let mut fact = transport_start(f, order, "writer", 1);
    fact.attempt_id = intent.attempt();
    for kind in [
        TransportKind::CancelWriterStarted,
        TransportKind::CancelHandedOff,
    ] {
        fact.kind = kind;
        fact.writer_sequence += 1;
        f.core
            .install_transport_fact(&fact, &f.logical, &f.mono)
            .unwrap();
    }
    let before = f.core.to_state_json();
    let count = f.core.pending_event_count();
    assert_eq!(
        cancel(&mut f.core, "cancel", fingerprint).unwrap(),
        (seq, None)
    );
    let fresh = Digest::of_json(&f.core.order(&id).unwrap().to_state_json());
    assert_eq!(
        cancel(&mut f.core, "another", fresh),
        Err(EconError::Unsupported("CANCEL_TARGET_UNAVAILABLE"))
    );
    assert_eq!(f.core.to_state_json(), before);
    assert_eq!(f.core.pending_event_count(), count);
    assert_eq!(f.core.order(&id).unwrap().reserved_cash, cash("100.1"));
}

#[test]
fn rc5_missing_cancel_keeps_sibling_reserve_out_of_the_revoked_exit_exception() {
    let (mut f, opening) = funded();
    let (order, terminal) = resting_buy(&mut f, "B");
    let id = order.logical_order_id;
    let approval = f.core.confirmed_order_approval(&id).unwrap();
    let mut history = f.core.drain_events();
    f.core.set_stream_epoch(f.core.stream_epoch() + 1);
    committed(&mut f, command("revoke", "REVOKE"));
    history.extend(f.core.drain_events());
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
    for image in [f.core.recovery_image().unwrap(), replay.compact_recovery_image().unwrap()] {
        f.core = EconomicCore::from_recovery_image(image).unwrap();
        assert!(f.core.cancel_tail_uncertain(&id));
        assert_eq!(f.core.confirmed_order_approval(&id), Some(approval));
        assert_eq!(f.core.order(&id).unwrap().cancel_attempt, None);
        assert!(!f.core.desk_exit_orders_clear(None));
        assert!(!f.core.desk_exit_orders_clear(Some(&strategy("A"))));
        let row = reviewed_exit(&f, "800");
        blocked(&mut f, &row, 101, CLOSED);
        balance(&f, "A", "800", "0");
        balance(&f, "B", "299.9", "100.1");
    }
    f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
    assert!(!f.core.cancel_tail_uncertain(&id));
    assert!(f.core.desk_exit_orders_clear(Some(&strategy("A"))));
    let row = reviewed_exit(&f, "800");
    let receipt = pending(&mut f, row);
    ack(&mut f, &receipt);
    balance(&f, "A", "0", "0");
    balance(&f, "B", "400", "0");
    history.extend(f.core.drain_events());
    replay.replay_events(&history).unwrap();
    assert_eq!(replay.semantic_digest(), f.core.semantic_digest());
}

#[test]
fn g4_only_b_has_an_order_but_a_cannot_exit_until_b_settles() {
    let (mut f, opening) = funded();
    let (order, terminal) = resting_buy(&mut f, "B");
    cancel_after_revoke(&mut f, &order);
    balance(&f, "B", "299.9", "100.1");
    balance(&f, "A", "800", "0");
    assert!(f.core.capital().contract(&strategy("A")).is_none());
    assert_eq!(
        f.core.reviewed_desk_return("A", cash("800")).unwrap(),
        (cash("800"), Cash::ZERO)
    );
    let first = reviewed_exit(&f, "800");
    assert!(!f.core.desk_exit_orders_clear(None));
    blocked(&mut f, &first, 101, CLOSED);
    f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().state,
        OrderState::Canceled
    );
    balance(&f, "B", "400", "0");
    blocked(
        &mut f,
        &first,
        102,
        "desk exit requires an inactive grant and current operator review",
    );
    let refreshed = reviewed_exit(&f, "800");
    let cmd = CapitalCommand::from_json(&refreshed).unwrap();
    let CapitalSubmission::Pending(receipt) = f
        .core
        .propose_capital_command(&cmd, 102, &f.logical, &f.mono)
        .unwrap()
    else {
        panic!("exit must await ACK")
    };
    ack(&mut f, &receipt);
    balance(&f, "desk-tickets", "9600", "0");
    balance(&f, "A", "0", "0");
    balance(&f, "B", "400", "0");
    assert!(f.core.capital().grant().unwrap().revoked);
    replay(&mut f, &opening);
}

#[test]
fn g4_late_fill_keeps_its_fee_and_owner_and_free_cash_still_requires_a_flat_book() {
    let (mut f, opening) = funded();
    let (order, mut terminal) = resting_buy(&mut f, "A");
    let id = order.logical_order_id;
    let owner = f.core.capital().order_owner(&id).unwrap().clone();
    cancel_after_revoke(&mut f, &order);
    let mut trade = terminal.clone();
    trade.kind = VenueReportKind::PartiallyFilled;
    trade.native_trade_id = Some("201".into());
    trade.price = Price::parse("100").unwrap();
    trade.qty = Qty::parse("0.2").unwrap();
    // Controlled Spot derives the cost of this limit buy from price and quantity.
    trade.fee = cash("0.02");
    f.core.apply_report(&trade, &f.logical, &f.mono).unwrap();
    balance(&f, "A", "699.9", "80.08");
    let free_only = reviewed_exit(&f, "100");
    blocked(&mut f, &free_only, 500, CLOSED);

    // The terminal reports another execution before its trade arrives.
    terminal.qty = Qty::parse("0.3").unwrap();
    f.core.apply_report(&terminal, &f.logical, &f.mono).unwrap();
    let mut events = f.core.drain_events();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert!(f.core.has_unresolved_settlement());
    balance(&f, "A", "699.9", "80.08");
    let uncertain = reviewed_exit(&f, "100");
    blocked(
        &mut f,
        &uncertain,
        501,
        "desk funding requires explicit risk and cost clearance",
    );

    trade.native_trade_id = Some("202".into());
    trade.qty = Qty::parse("0.1").unwrap();
    trade.fee = cash("0.01");
    for _ in 0..2 {
        f.core.apply_report(&trade, &f.logical, &f.mono).unwrap();
    }
    let end = f.core.order(&id).unwrap();
    assert_eq!(end.state, OrderState::Canceled);
    assert_eq!(end.released, cash("70.07"));
    assert_eq!(end.filled_qty, cash("0.3"));
    assert_eq!(end.fills.len(), 2);
    assert_eq!(f.core.capital().order_owner(&id), Some(&owner));
    assert!(f.core.desk_evidence_clear());
    assert!(f.core.active_orders().next().is_none());
    let book = f.core.ledger().strategy(&strategy("A")).unwrap();
    assert_eq!(book.fees_paid, cash("0.03"));
    assert_eq!(book.lots.len(), 2);
    for ((lot, fill), (id, cost)) in book
        .lots
        .iter()
        .zip(&end.fills)
        .zip([("201", "20"), ("202", "10")])
    {
        let key = myrmeon_core::ids::NativeFillKey {
            venue: order.venue.clone(),
            account: trade.account.clone(),
            instrument: order.instrument.clone(),
            native_trade_id: fill.native_trade_id.clone(),
        };
        assert_eq!(lot.fill_ref, Some(key.digest()));
        assert_eq!(lot.qty, fill.qty);
        assert_eq!(lot.open_entry_fee().unwrap(), fill.fee);
        assert_eq!(fill.native_trade_id, id);
        assert_eq!(fill.gross_quote, None);
        assert_eq!(lot.cost, cash(cost));
    }
    assert_eq!(book.assets.balance(&asset("BTC")).free, cash("0.3"));
    balance(&f, "A", "769.97", "0");
    balance(&f, "B", "400", "0");
    balance(&f, "desk-tickets", "8800", "0");
    f.core
        .ledger()
        .check_conservation(&BTreeMap::from([
            (asset("USDT"), cash("14969.97")),
            (asset("BTC"), cash("0.3")),
        ]))
        .unwrap();
    let with_inventory = reviewed_exit(&f, "100");
    blocked(&mut f, &with_inventory, 502, UNSETTLED);
    assert!(f.core.capital().grant().unwrap().revoked);
    events.extend(f.core.drain_events());
    replay_history(&f, &opening, &events);
}

#[test]
fn g4_idle_a_returns_once_while_b_keeps_its_confirmed_order_and_cancel_right() {
    let (mut f, opening) = funded();
    let (order, _) = resting_buy(&mut f, "B");
    let id = order.logical_order_id;
    let original = f.core.order(&id).unwrap().clone();
    assert_eq!(original.state, OrderState::Acked);
    assert_eq!(original.cancel_attempt, None);
    assert_eq!(original.reserved_cash, cash("100.1"));
    let owner = f.core.capital().order_owner(&id).unwrap().clone();
    let approval = f.core.confirmed_order_approval(&id).unwrap();
    assert!(!f.core.desk_exit_orders_clear(None));

    let revoke = pending(&mut f, command("revoke", "REVOKE"));
    assert!(!f.core.desk_exit_orders_clear(None));
    let row = reviewed_exit(&f, "800");
    blocked(
        &mut f,
        &row,
        101,
        "capital command awaiting durable Journal acknowledgment",
    );
    ack(&mut f, &revoke);
    let grant = f.core.capital().grant().unwrap().clone();
    assert!(grant.revoked);
    assert!(!f.core.capital().grant_expired());
    assert!(f.core.desk_exit_orders_clear(None));
    assert!(f.core.desk_exit_orders_clear(Some(&strategy("A"))));
    assert!(!f.core.desk_exit_orders_clear(Some(&strategy("B"))));
    let request = CapitalCommand::from_json(&row).unwrap();
    let revision = f.core.financial_revision();
    f.core.preflight_capital_command(&request, 102).unwrap();
    let submit_exit = |core: &mut EconomicCore| {
        core.propose_capital_command(&request, 102, &f.logical, &f.mono)
            .unwrap()
    };
    let CapitalSubmission::Pending(receipt) = submit_exit(&mut f.core) else {
        panic!("the new return must await durable acknowledgment")
    };
    assert_eq!(receipt.effect.str_field("returned_principal"), Ok("800"));
    assert_eq!(
        submit_exit(&mut f.core),
        CapitalSubmission::Pending(receipt.clone())
    );
    balance(&f, "A", "0", "0");
    balance(&f, "desk-tickets", "8800", "800");
    balance(&f, "B", "299.9", "100.1");
    assert_eq!(f.core.order(&id), Some(&original));
    assert_eq!(f.core.capital().grant(), Some(&grant));
    assert_eq!(f.core.capital().remaining_principal(), Some(cash("800")));

    // A crash after the event became durable can lose the reply to this owner.
    let mut events = f.core.drain_events();
    assert_eq!(events.last().unwrap().event_id, receipt.event_id);
    let mut recovered = EconomicCore::from_state_json(&opening).unwrap();
    recovered.replay_events(&events).unwrap();
    assert_eq!(recovered.pending_capital_receipt(), None);
    assert_eq!(recovered.capital().grant(), Some(&grant));
    assert_eq!(
        submit_exit(&mut recovered),
        CapitalSubmission::Durable(receipt.clone())
    );
    assert_eq!(recovered.pending_event_count(), 0);
    ack(&mut f, &receipt);
    assert_eq!(recovered.semantic_digest(), f.core.semantic_digest());
    f.core = recovered;
    assert_eq!(f.core.financial_revision(), revision + 1);
    assert!(f.core.verified_revolving_exit(&strategy("A")).unwrap());
    assert_eq!(f.core.capital().remaining_principal(), Some(cash("1600")));
    assert_eq!(
        f.core.capital().remaining_task_principal("main-task"),
        Some(cash("1600"))
    );
    assert_eq!(
        f.core.ledger().total(&asset("USDT")).unwrap(),
        cash("15000")
    );
    balance(&f, "A", "0", "0");
    balance(&f, "desk-tickets", "9600", "0");
    balance(&f, "B", "299.9", "100.1");
    assert_eq!(f.core.order(&id), Some(&original));
    assert_eq!(f.core.confirmed_order_approval(&id), Some(approval));
    assert_eq!(
        f.core
            .capital()
            .cancellation_owner(&id, &order.instrument, approval, receipt.sequence),
        Some(&owner)
    );
    assert!(f
        .core
        .capital()
        .confirmed_contract(&owner.strategy)
        .is_none());
    let (_, intent) = f
        .core
        .operator_cancel(
            &owner.strategy,
            id,
            order.auth_generation,
            Digest::of_json(&original.to_state_json()),
            "cancel-B",
            Digest::of(b"cancel-B"),
            f.mono.ticks_ns + 100,
            &f.logical,
            &f.mono,
        )
        .unwrap();
    let intent = intent.unwrap();
    assert_eq!(intent.target().logical_order_id, id);
    assert_eq!(intent.native_order_id(), Some("117"));
    balance(&f, "B", "299.9", "100.1");
    assert_eq!(f.core.capital().grant(), Some(&grant));
    events.extend(f.core.drain_events());
    replay_history(&f, &opening, &events);
}

#[test]
fn g4_sibling_fill_invalidates_the_review_before_a_returns_cash() {
    let (mut f, opening) = funded();
    let (order, mut trade) = resting_buy(&mut f, "B");
    committed(&mut f, command("revoke", "REVOKE"));
    let row = reviewed_exit(&f, "800");
    let request = CapitalCommand::from_json(&row).unwrap();
    f.core.preflight_capital_command(&request, 101).unwrap();
    trade.kind = VenueReportKind::PartiallyFilled;
    trade.native_trade_id = Some("203".into());
    trade.price = Price::parse("100").unwrap();
    trade.qty = Qty::parse("0.2").unwrap();
    trade.fee = cash("0.02");
    f.core.apply_report(&trade, &f.logical, &f.mono).unwrap();
    blocked(
        &mut f,
        &row,
        102,
        "desk exit requires an inactive grant and current operator review",
    );
    assert_eq!(
        f.core.order(&order.logical_order_id).unwrap().state,
        OrderState::PartiallyFilled
    );
    balance(&f, "B", "299.9", "80.08");
    balance(&f, "A", "800", "0");
    balance(&f, "desk-tickets", "8800", "0");
    assert!(f.core.capital().grant().unwrap().revoked);
    replay(&mut f, &opening);
}
