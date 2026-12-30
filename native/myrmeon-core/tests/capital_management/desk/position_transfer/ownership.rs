//! A surviving purchase with identical economics is not the lost origin.
use super::*;

const DESK: &str = "desk-tickets";

fn reject_missing_purchase(core: &EconomicCore, original: &ApprovedOrderRef) {
    let mut lost = core.to_state_json();
    let Json::Object(root) = &mut lost else { unreachable!() };
    let missing = original.logical_order_id.hex();
    // Remove the local order and its client, venue and fill bindings. Keep all remaining
    // receipts, transfers, lots and wallet totals, then recompute the seal.
    for (field, id) in [
        ("orders", "id"),
        ("client_index", "order"),
        ("venue_index", "order"),
        ("fill_index", "order"),
    ] {
        let Some(Json::Array(rows)) = root.get_mut(field) else { unreachable!() };
        let before = rows.len();
        rows.retain(|row| row.str_field(id) != Ok(missing.as_str()));
        assert_eq!(rows.len() + 1, before, "{field}");
    }
    let Some(Json::Array(orders)) = root.get("orders") else { unreachable!() };
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].str_field("strategy"), Ok("C"));
    assert!(EconomicCore::from_state_json(&reseal_transfer_snapshot(lost)).is_err());
}

fn unchanged_custody(f: &Fixture, origin: Digest) {
    for (owner, qty, cost, fee) in [
        (DESK, "0.2", "19.8", "0.01"),
        ("A", "0.4", "39.6", "0.02"),
        ("B", "0.4", "39.6", "0.02"),
    ] {
        let book = f.core.ledger().strategy(&strategy(owner)).unwrap();
        let balance = book.assets.balance(&asset("BTC"));
        assert_eq!((balance.free, balance.reserved), (cash(qty), Cash::ZERO));
        assert_eq!(book.lots.len(), 1);
        let lot = &book.lots[0];
        assert_eq!(lot.fill_ref, Some(origin));
        assert_eq!(
            (lot.qty, lot.cost, lot.open_entry_fee().unwrap()),
            (cash(qty), cash(cost), cash(fee))
        );
    }
    assert_eq!(f.core.capital().position_transfers().count(), 2);
}

// The optional joint driver appends exactly these synthetic events through a
// real local Journal and returns a separately queried PostgreSQL snapshot.
// Normal cargo tests run in memory and never touch stdin or a database.
fn journal_round_trip(events: &mut Vec<DomainEvent>) {
    use std::io::Write;
    if std::env::var("MYRMEON_QA_OWNERSHIP").as_deref() != Ok("stdio-v1") {
        return;
    }
    let original = Json::array(events.iter().map(DomainEvent::to_json).collect());
    println!("OWNERSHIP_ROWS={}", original.canonical_string());
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let observed = Json::parse(&line).unwrap();
    assert_eq!(observed, original);
    *events = observed.as_array().unwrap().iter()
        .map(|row| DomainEvent::from_json(row).unwrap()).collect();
}

#[test]
fn ownership_same_wallet_loss_dispute_revoke_and_proven_sale() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let buy = filled_manual_before_grant(&mut f);
    let origin = f.core.ledger().strategy(&strategy(DESK)).unwrap().lots[0].fill_ref.unwrap();
    let mut original = fill_report(&f, &buy, VenueReportKind::Filled, "1", "99", "0.05",
                                   "manual-fill", "BTCUSDT");
    original.venue = buy.venue.clone();
    let proof = original.to_json()
        .set("risk_domain", Json::str(f.core.config().descriptor.risk_domain.as_str()))
        .set("product", Json::str("SPOT"))
        .set("side", Json::str("BUY"));

    committed(&mut f, grant_mode("1000", "1000", true, Mode::LiveControlled));
    committed(&mut f, allocate("cash-C", "C", "300", "main-task"));
    committed(&mut f, activate("run-C", "C", 1, None));
    for (from, to, qty) in [(DESK, "A", "0.8"), ("A", "B", "0.4")] {
        let move_lot = transfer_position(&format!("move-{to}"), to, to, "main-task",
            &[(from, qty)], f.core.financial_revision())
            .set("instrument", Json::str("BTCUSDT")).set("asset", Json::str("BTC"));
        committed(&mut f, move_lot);
    }
    // Same symbol, price, quantity and fee as the original manual purchase.
    spot_trade(&mut f, "C", 1, Side::Buy, "99", "0.05");
    let sibling = f.core.ledger().strategy(&strategy("C")).unwrap().lots[0].fill_ref.unwrap();
    assert_ne!(origin, sibling);
    assert_eq!(f.core.ledger().total(&asset("BTC")).unwrap(), cash("2"));
    assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("14801.9"));
    unchanged_custody(&f, origin);
    let posted = f.core.ledger().to_state_json();
    let mut history = f.core.drain_events();
    reject_missing_purchase(&f.core, &buy);

    // Only the complete original event history supplies the missing buy.
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&history).unwrap();
    assert_eq!(restored.semantic_digest(), f.core.semantic_digest());
    f.core = restored;
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&buy));
    let mut conflicting = original.clone();
    conflicting.fee = cash("0.06");
    assert!(f.core.apply_report(&conflicting, &f.logical, &f.mono).is_err());
    history.extend(f.core.drain_events());
    let conflict = history.iter().find(|e| e.payload.str_field("disposition") == Ok("FILL_CONFLICT"))
        .unwrap().payload_digest;
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    assert!(!f.core.is_stopped());
    for owner in [DESK, "A", "B"] {
        assert!(f.core.settlement_blocked(&strategy(owner)));
    }
    assert!(!f.core.settlement_blocked(&strategy("C")));
    assert!(f.core.capital_domain_uncertain());
    // Even C's genuine purchase does not cover aggregate desk uncertainty.
    let refused = admit_spot(&mut f, "C", 2, Side::Sell, "100");
    assert_eq!(refused.disposition.code(), Some("CAPITAL_CONTRACT_AUTHORITY"));
    assert!(refused.order_refs.is_empty());
    assert_eq!(f.core.orders().count(), 2);
    assert_eq!(f.core.ledger().to_state_json(), posted);

    let wrong = proof.clone().set("native_trade_id", Json::str("C-1"));
    assert!(f.core.resolve_fill_conflict(conflict, &wrong, Digest::of_json(&wrong),
                                        &f.logical, &f.mono).is_err());
    assert!(f.core.capital_domain_uncertain());
    f.core.resolve_fill_conflict(conflict, &proof, Digest::of_json(&proof), &f.logical, &f.mono).unwrap();
    f.core.apply_report(&original, &f.logical, &f.mono).unwrap();
    assert!(!f.core.capital_domain_uncertain());
    assert_eq!(f.core.ledger().to_state_json(), posted);

    // Custody gives B inventory, not an execution contract. Even an order
    // exactly covered by B's lot needs its own contract. C's stays current.
    let mut proposal = make_proposal(
        &f, &strategy("B"), 3, Side::Sell, "100", "0.4", Product::Spot, "BTCUSDT",
    );
    proposal.trigger_key.mode = Mode::LiveControlled;
    proposal.decision_key.trigger_digest = proposal.trigger_key.digest();
    let Action::PlaceIoc { venue, .. } = &mut proposal.actions[0] else { unreachable!() };
    *venue = VenueId::new("binance").unwrap();
    let blocked = f.core.admit(&proposal, &f.logical, &f.mono, None).unwrap();
    assert_eq!(blocked.disposition.code(), Some("CAPITAL_CONTRACT_AUTHORITY"));
    assert!(blocked.order_refs.is_empty());
    assert!(f.core.capital().confirmed_contract(&strategy("C")).is_some());
    assert_eq!(f.core.ledger().to_state_json(), posted);

    // Hold the contract, inventory and proposal constant in the STOP control.
    let mut stopped = desk_mode(Mode::LiveControlled);
    stopped.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    stopped.core.stop("ownership-control", &stopped.logical, &stopped.mono).unwrap();
    stopped.core = EconomicCore::from_state_json(&stopped.core.to_state_json()).unwrap();
    assert!(stopped.core.is_stopped());
    let blocked = admit_spot(&mut stopped, "C", 4, Side::Sell, "100");
    assert!(blocked.order_refs.is_empty());
    assert_ne!(blocked.disposition, Disposition::Accepted);
    assert_eq!(stopped.core.ledger().to_state_json(), posted);

    let allowed = admit_spot(&mut f, "C", 4, Side::Sell, "100");
    assert_eq!(allowed.disposition, Disposition::Accepted);
    assert_eq!(allowed.order_refs.len(), 1);
    let sale = &allowed.order_refs[0];
    let owner = f.core.capital().order_owner(&sale.logical_order_id).unwrap().clone();
    assert_eq!(owner.strategy, strategy("C"));
    assert_eq!(f.core.ledger().allocated_reserved(&asset("BTC")).unwrap(), cash("1"));
    unchanged_custody(&f, origin);

    // Revocation fences new orders, including from C. Its previously
    // admitted order retains its owner and must still settle exactly once.
    committed(&mut f, command("revoke", "REVOKE"));
    history.extend(f.core.drain_events());
    journal_round_trip(&mut history);
    let mut pending = EconomicCore::from_state_json(&opening).unwrap();
    pending.replay_events(&history).unwrap();
    assert_eq!(pending.semantic_digest(), f.core.semantic_digest());
    f.core = pending;
    assert!(f.core.capital().confirmed_grant().is_none());
    assert_eq!(f.core.capital().order_owner(&sale.logical_order_id), Some(&owner));
    let refused = admit_spot(&mut f, "C", 5, Side::Buy, "99");
    assert!(refused.order_refs.is_empty());
    assert_eq!(refused.disposition.code(), Some("CAPITAL_CONTRACT_AUTHORITY"));
    assert_eq!(f.core.ledger().allocated_reserved(&asset("BTC")).unwrap(), cash("1"));
    let mut fill = fill_report(&f, sale, VenueReportKind::Filled, "1", "100", "0.05",
                               "C-close", "BTCUSDT");
    fill.venue = sale.venue.clone();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    history.extend(f.core.drain_events());
    let settled = f.core.ledger().to_state_json();
    f.core = EconomicCore::from_recovery_image(f.core.compact_recovery_image().unwrap()).unwrap();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&original, &f.logical, &f.mono).unwrap();
    assert_eq!(f.core.ledger().to_state_json(), settled);
    assert_eq!(f.core.orders().count(), 3);
    assert_eq!(f.core.order(&sale.logical_order_id).unwrap().state, OrderState::Filled);
    assert_eq!(f.core.ledger().total(&asset("BTC")).unwrap(), cash("1"));
    assert_eq!(f.core.ledger().total(&asset("USDT")).unwrap(), cash("14901.85"));
    assert_eq!(free(&f, "C"), cash("300.9"));
    assert!(f.core.ledger().strategy(&strategy("C")).unwrap().lots.is_empty());
    unchanged_custody(&f, origin);
    history.extend(f.core.drain_events());
    journal_round_trip(&mut history);
    replay_history(&f, &opening, &history);
    println!("OWNERSHIP_DIGEST={}", f.core.semantic_digest().hex());
}
