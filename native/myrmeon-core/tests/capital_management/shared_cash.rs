use super::*;

pub(super) fn share(f: &mut Fixture, id: &str, amount: &str, task: &str) {
    committed(f, allocate(&format!("allocate-{id}"), id, amount, task));
    let doc = activate(&format!("activate-{id}"), id, 1, None);
    let row = doc.get("contract").unwrap().clone();
    let definition = row.get("definition").unwrap().clone().set("shared_quote_v1", Json::str("ACCOUNT_FREE"));
    committed(f, doc.set("contract", row.set("definition", definition)));
}

#[test]
fn shared_cash_exhaustion_replay_and_duplicate() {
    for first in ["A", "B"] {
        let mut f = spot_core();
        let opening = f.core.to_state_json();
        committed(&mut f, grant("100", true, None));
        share(&mut f, "A", "1", "main-task");
        share(&mut f, "B", "19", "second-task");
        committed(&mut f, allocate("legacy", "L", "60", "second-task"));
        committed(&mut f, activate("legacy-c", "L", 1, None));
        let second = if first == "A" { "B" } else { "A" };
        assert_eq!(f.core.spendable_cash(&strategy(first)).unwrap(), cash("20"));
        let one = order(&mut f, first, 1, Side::Buy, "15", "1");
        let dup = admit(&mut f, first, 1, Side::Buy, "15", "1");
        assert_eq!(dup.disposition, Disposition::Duplicate);
        assert_eq!(f.core.spendable_cash(&strategy(second)).unwrap(), cash("4.985"));
        assert_eq!(admit(&mut f, second, 2, Side::Buy, "15", "1").disposition.code(), Some("INSUFFICIENT_FUNDS"));
        assert_eq!(f.core.spendable_cash(&strategy("L")).unwrap(), cash("60"));
        let mut replay = EconomicCore::from_state_json(&opening).unwrap();
        replay.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(replay.to_state_json(), f.core.to_state_json());
        let mut restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
        post(&mut f, &one, "15", "1", "0.01", "buy");
        assert_eq!(f.core.spendable_cash(&strategy(second)).unwrap(), cash("4.99"));
        restored.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(restored.to_state_json(), f.core.to_state_json());
        let sell = order(&mut f, first, 3, Side::Sell, "16", "1");
        post(&mut f, &sell, "16", "1", "0.01", "sell");
        assert_eq!(f.core.spendable_cash(&strategy(second)).unwrap(), cash("20.98"));
        assert_eq!(flat_profit(&f, first), "0.98");
        assert_eq!(flat_profit(&f, second), "0");
        f.core.ledger().check_invariants().unwrap();
        restored.replay_events(&f.core.drain_events()).unwrap();
        assert_eq!(restored.to_state_json(), f.core.to_state_json());
    }
}

#[test]
fn replay_preserves_actual_donor_across_unrelated_pending_credit() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("100", true, None));
    share(&mut f, "A", "16", "main-task");
    share(&mut f, "B", "19", "second-task");
    share(&mut f, "C", "1", "main-task");
    let receipt = pending(&mut f, command("add-A", "ADD_PRINCIPAL")
        .set("allocation_id", Json::str("A")).set("amount", Json::str("1")));
    order(&mut f, "C", 1, Side::Buy, "15", "1");
    ack(&mut f, &receipt);
    let mut events = f.core.drain_events();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.to_state_json(), f.core.to_state_json());
    let event = events.iter_mut().find(|e| e.payload.get("shared_sources").is_some()).unwrap();
    assert_eq!(event.payload.get("shared_sources").unwrap().str_field("B").unwrap(), "14.015");
    event.payload = event.payload.clone().set("shared_sources", Json::object().set("B", Json::str("15")));
    assert!(EconomicCore::from_state_json(&opening).unwrap().replay_events(&events).is_err());
}

#[test]
fn expired_fixed_book_returns_only_free_quote_to_authorized_siblings() {
    let mut f = spot_core();
    let opening = f.core.to_state_json();
    committed(&mut f, grant("100", true, None));
    committed(&mut f, allocate("legacy", "A", "19", "main-task"));
    committed(&mut f, activate("legacy-c", "A", 1, None));
    let doc = activate("second-contract", "B", 1, None);
    committed(&mut f, allocate("second", "B", "1", "second-task"));
    let row = doc.get("contract").unwrap().clone().set("expires_at_ms", Json::int(900));
    let definition = row.get("definition").unwrap().clone().set("shared_quote_v1", Json::str("ACCOUNT_FREE"));
    committed(&mut f, doc.set("contract", row.set("definition", definition)));
    assert_eq!(f.core.spendable_cash(&strategy("B")).unwrap(), cash("1"));
    assert!(f.core.observe_desk_expiry(&strategy("A"), 500, &f.logical, &f.mono).unwrap());
    assert!(f.core.capital().confirmed_contract(&strategy("A")).is_none());
    assert_eq!(f.core.spendable_cash(&strategy("B")).unwrap(), cash("20"));
    let mut events = f.core.drain_events();
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    order(&mut f, "B", 2, Side::Buy, "15", "1");
    assert_eq!(f.core.spendable_cash(&strategy("B")).unwrap(), cash("4.985"));
    events.extend(f.core.drain_events());
    let mut other = EconomicCore::from_state_json(&opening).unwrap();
    other.replay_events(&events).unwrap();
    assert_eq!(other.to_state_json(), f.core.to_state_json());
}

#[test]
fn shared_cash_respects_task_limit() {
    let mut f = spot_core();
    let doc = grant("100", true, None);
    let tasks = doc.get("task_limits").unwrap().clone();
    let first = tasks.get("main-task").unwrap().clone().set("max_principal", Json::str("8"));
    committed(&mut f, doc.set("task_limits", tasks.set("main-task", first)));
    share(&mut f, "A", "1", "main-task");
    share(&mut f, "B", "19", "second-task");
    assert_eq!(f.core.order_cash_capacity(&strategy("A")).unwrap(), cash("8"));
    assert_eq!(admit(&mut f, "A", 1, Side::Buy, "8", "1").disposition.code(), Some("CAPITAL_AUTHORIZATION"));
    assert_eq!(f.core.spendable_cash(&strategy("A")).unwrap(), cash("20"));
}

#[test]
fn shared_cash_fixed_perp_preserves_margin_ownership() {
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
    let opening = f.core.to_state_json();
    committed(&mut f,grant("100",true,None).set("account_liability",Json::str("FULL_USD_M_WALLET"))
        .set("instruments",Json::array(vec![Json::str(primary.as_str()),Json::str(other.as_str())])));
    for (name, instrument, amount) in [("A", primary.as_str(), "1"), ("B", other.as_str(), "39")] {
        committed(&mut f, allocate(&format!("alloc-{name}"), name, amount, "main-task"));
        let doc = activate(&format!("run-{name}"), name, 1, None);
        let row = doc.get("contract").unwrap().clone();
        let def = row.get("definition").unwrap().clone().set("shared_quote_v1", Json::str("ACCOUNT_FREE"))
            .set("instrument", Json::str(instrument));
        let row = row.set("config_digest",Json::str(Digest::of_json(&def).hex())).set("definition",def);
        committed(&mut f, doc.set("contract", row));
    }
    assert_eq!(f.core.spendable_cash(&strategy("A")).unwrap(), cash("40"));
    let mut p = make_proposal(&f, &strategy("A"), 1, Side::Buy, "100", "1", Product::Perpetual, primary.as_str());
    p.trigger_key.mode = Mode::LiveControlled;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    let receipt = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted);
    let buy = receipt.order_refs[0].clone();
    post(&mut f, &buy, "100", "1", "0.05", "perp-entry");
    assert!(f.core.perp().total_margin().unwrap().is_positive());
    assert_eq!(f.core.spendable_cash(&strategy("B")).unwrap(),cash("29.95"));
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&f.core.drain_events()).unwrap();
    assert_eq!(replay.to_state_json(),f.core.to_state_json());
}
