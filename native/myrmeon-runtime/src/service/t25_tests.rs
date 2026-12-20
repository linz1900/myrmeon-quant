//! Post-handshake checks against the same capability as the session ages.
use super::*;
use crate::credentials::capital_access::simulated_capability;

const PRINCIPAL: &str = "private-operator";

fn delegation() -> Json {
    Json::object()
        .set("principal", Json::str(PRINCIPAL))
        .set("grant_id", Json::str("owner"))
        .set("grant_generation", Json::int(1))
        .set("task_id", Json::str("desktop"))
        .set("manage", Json::Bool(true))
        .set("use_contracts", Json::Bool(false))
        .set(
            "allocation_ids",
            Json::array(vec![Json::str("desk-tickets")]),
        )
        .set("instruments", Json::array(vec![Json::str("BTCUSDT")]))
        .set(
            "expires_at_ms",
            Json::int(jsonutil::now_ns() / 1_000_000 + 120000),
        )
        .set(
            "credential_binding",
            Json::str(Digest::of(b"test credential revision").hex()),
        )
}

#[test]
fn t25_command_availability_is_private_and_includes_pending_postings() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    let cap = simulated_capability(&delegation()).unwrap();
    let request = cmd("STATUS").set("review_command_id", Json::str("ALLOCATE"));
    let private = |rt: &Runtime| capital::query(rt, PRINCIPAL, &request, None);
    assert_eq!(private(&sim.rt).str_field("available_command_id"), Ok("ALLOCATE"));
    assert!(capital::query(&sim.rt, PRINCIPAL, &cmd("STATUS"), None).get("available_command_id").is_none());
    for denied in [
        capital::query(&sim.rt, PRINCIPAL, &request, Some(&cap)),
        capital::query(&sim.rt, "other", &request, None),
        capital::query(&sim.rt, PRINCIPAL, &request.clone().set("grant_generation", Json::int(2)), None),
    ] {
        assert_eq!(denied.str_field("status"), Ok("BLOCKED"));
        assert!(denied.get("available_command_id").is_none());
    }
    allocate_for_risk(&mut sim);
    assert_eq!(private(&sim.rt).str_field("reason"), Ok("CAPITAL_COMMAND_ID_ALREADY_USED"));
    sim.ack();
    assert_eq!(private(&sim.rt).str_field("reason"), Ok("CAPITAL_COMMAND_ID_ALREADY_USED"));
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_retained_session_requires_current_grant() {
    use myrmeon_core::capital::{CapitalCommand, CapitalSubmission};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    let cap = simulated_capability(&delegation()).unwrap();
    let query =
        |rt: &Runtime, authorization| capital::query(rt, PRINCIPAL, &cmd("STATUS"), authorization);
    assert_eq!(query(&sim.rt, Some(&cap)).str_field("status"), Ok("OK"));
    let mut grant = sim.rt.core().capital().grant().unwrap().clone();
    grant.grant.generation += 1;
    assert!(!cap.covers(&grant));
    assert!(simulated_capability(&delegation().set("expires_at_ms", Json::int(1))).is_err());
    let revoke = CapitalCommand::from_json(&cmd("REVOKE")).unwrap();
    propose(&mut sim.rt, cmd("REVOKE"));
    sim.ack_events();
    assert_eq!(query(&sim.rt, None).str_field("status"), Ok("OK"));
    assert!(matches!(
        sim.rt.core().capital_command_receipt(&revoke).unwrap(),
        Some(CapitalSubmission::Durable(_))
    ));
    assert_eq!(
        query(&sim.rt, Some(&cap)).str_field("status"),
        Ok("BLOCKED")
    );
    assert!(sim.wire.try_recv().is_err());
}

fn allocate_for_risk(sim: &mut Sim) {
    propose(
        &mut sim.rt,
        cmd("ALLOCATE")
            .set("strategy_id", Json::str("A"))
            .set("allocation_id", Json::str("desk-tickets"))
            .set("task_id", Json::str("desktop"))
            .set("amount", Json::str("100"))
            .set("allow_additional_principal", Json::Bool(false)),
    );
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn historical_receipts_require_the_original_private_service() {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    let mut grant = sim.rt.core().capital().grant().unwrap().clone();
    let original = CapitalCommand {
        command_id: "AUTHORIZE".into(),
        action: CapitalAction::Authorize(grant.clone()),
    }.to_json();
    let lookup = |rt: &Runtime, request: Json| {
        let query = cmd("STATUS").set("desktop_commands", Json::array(vec![request]));
        capital::query(rt, PRINCIPAL, &query, None)
    };
    let before = lookup(&sim.rt, original.clone());
    assert_eq!(before.str_field("status"), Ok("OK"));
    assert_eq!(before.get("receipts").unwrap().as_array().unwrap().len(), 1);
    grant.grant.generation += 1;
    let renewal = CapitalCommand {
        command_id: "extend".into(),
        action: CapitalAction::Authorize(grant),
    };
    propose(&mut sim.rt, renewal.to_json());
    sim.ack_events();
    // Generic pools can change operator. Do not grant them the exception.
    assert!(!sim.rt.config.personal_books());
    assert_eq!(lookup(&sim.rt, original.clone()).str_field("status"), Ok("BLOCKED"));
    sim.rt.config.recovery = Some(Json::object());
    sim.rt.config.capital_fixture = Some((Digest::of(b"test credential revision"), sim._scratch.0.clone()));
    assert!(sim.rt.config.personal_books());
    assert_eq!(lookup(&sim.rt, original.clone()), before);
    for (field, value) in [("principal", "other"), ("credential_binding", "changed")] {
        let altered = original.clone().set(field, Json::str(value));
        assert_eq!(lookup(&sim.rt, altered).str_field("status"), Ok("BLOCKED"));
    }
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_session_and_risk_wait_for_grant_acknowledgment() {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let row = delegation().set("risk_select", Json::Bool(true));
    let old = simulated_capability(&row).unwrap();
    let next = simulated_capability(&row.set("grant_generation", Json::int(2))).unwrap();
    let accepts = |rt: &Runtime, cap| accepts_capital_session(rt, PeerRole::Control, cap);
    sim_grant(&mut sim, false);
    sim.rt.config.opening_book = Some(OpeningBook::DeskTickets);
    assert!(!accepts(&sim.rt, &old));
    sim.rt.config.opening_book = Some(OpeningBook::Unallocated);
    assert!(accepts(&sim.rt, &old));
    assert!(!accepts(&sim.rt, &next));
    assert!(!accepts_capital_session(&sim.rt, PeerRole::Reader, &old));
    allocate_for_risk(&mut sim);
    // A pending allocation does not change the durable grant.
    assert!(accepts(&sim.rt, &old));
    sim.ack_events();
    let status = cmd("RISK_STATUS").set("scope", Json::str("strategy:A"));
    let risk = |rt: &mut Runtime, cap, request: &Json| {
        protection::loss::command(rt, PRINCIPAL, Some(cap), request)
    };
    assert!(risk(&mut sim.rt, &old, &status).is_ok());
    let mut renewed = sim.rt.core().capital().grant().unwrap().clone();
    renewed.grant.generation += 1;
    let renewal = CapitalCommand {
        command_id: "renew".into(),
        action: CapitalAction::Authorize(renewed),
    };
    propose(&mut sim.rt, renewal.to_json());
    let future = status.clone().set("grant_generation", Json::int(2));
    let query = |rt: &Runtime| {
        let request = cmd("STATUS").set("grant_generation", Json::int(2));
        capital::query(rt, PRINCIPAL, &request, Some(&next))
    };
    assert_eq!(query(&sim.rt).str_field("status"), Ok("BLOCKED"));
    assert!(!accepts(&sim.rt, &old));
    assert!(!accepts(&sim.rt, &next));
    assert!(risk(&mut sim.rt, &old, &status).is_err());
    assert!(risk(&mut sim.rt, &next, &future).is_err());
    sim.ack_events();
    assert!(!accepts(&sim.rt, &old));
    assert!(accepts(&sim.rt, &next));
    assert_eq!(query(&sim.rt).str_field("status"), Ok("OK"));
    assert!(risk(&mut sim.rt, &old, &status).is_err());
    assert!(risk(&mut sim.rt, &next, &future).is_ok());
    propose(
        &mut sim.rt,
        cmd("REVOKE").set("grant_generation", Json::int(2)),
    );
    assert!(!accepts(&sim.rt, &next));
    assert_eq!(query(&sim.rt).str_field("status"), Ok("BLOCKED"));
    sim.ack_events();
    assert!(!accepts(&sim.rt, &next));
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_risk_delegation_requires_pool_but_revocation_survives_loss_of_authority() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    allocate_for_risk(&mut sim);
    sim.ack_events();
    let delegate = cmd("RISK_DELEGATE")
        .set("scope", Json::str("strategy:A"))
        .set("principal", Json::str(PRINCIPAL))
        .set("task_id", Json::str("desktop"))
        .set(
            "expires_at_ms",
            Json::int(jsonutil::now_ns() / 1_000_000 + 30000),
        )
        .set("metric", Json::str("daily_loss"))
        .set("min", Json::str("1"))
        .set("max", Json::str("2"))
        .set("expected_revision", Json::int(0))
        .set("reason", Json::str("test"));
    let operator =
        |rt: &mut Runtime, request: &Json| protection::loss::command(rt, PRINCIPAL, None, request);
    sim.rt.config.opening_book = Some(OpeningBook::DeskTickets);
    assert!(operator(&mut sim.rt, &delegate).is_err());
    assert!(sim.wire.try_recv().is_err());
    sim.rt.config.opening_book = Some(OpeningBook::Unallocated);
    let receipt = operator(&mut sim.rt, &delegate).unwrap();
    sim.ack_events();
    let revision = receipt
        .get("receipt")
        .unwrap()
        .int_field("sequence")
        .unwrap();
    propose(&mut sim.rt, cmd("REVOKE"));
    sim.ack_events();
    let repeat = delegate
        .set("command_id", Json::str("renew"))
        .set("expected_revision", Json::int(revision));
    assert!(operator(&mut sim.rt, &repeat).is_err());
    assert!(sim.wire.try_recv().is_err());
    let revoke = repeat.set("action", Json::str("RISK_REVOKE"));
    assert!(operator(&mut sim.rt, &revoke).is_ok());
    sim.ack_events();
    assert_eq!(
        operator(&mut sim.rt, &revoke).unwrap().str_field("status"),
        Ok("DURABLE")
    );
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_grant_deadline_precedes_delegation_deadline() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    let cap = simulated_capability(&delegation()).unwrap();
    let mut grant = sim.rt.core().capital().grant().unwrap().clone();
    assert!(cap.covers(&grant));
    grant.expires_at_ms = 1;
    assert!(!cap.covers(&grant));
}

#[test]
fn t25_risk_only_does_not_read_capital_or_account() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    allocate_for_risk(&mut sim);
    sim.ack_events();
    let row = delegation()
        .set("manage", Json::Bool(false))
        .set("risk_select", Json::Bool(true));
    let cap = simulated_capability(&row).unwrap();
    assert_eq!(
        capital::query(&sim.rt, PRINCIPAL, &cmd("STATUS"), Some(&cap)).str_field("status"),
        Ok("BLOCKED")
    );
    let status = cmd("RISK_STATUS").set("scope", Json::str("strategy:A"));
    let read = |rt: &mut Runtime, request: &Json| {
        protection::loss::command(rt, PRINCIPAL, Some(&cap), request)
    };
    let view = read(&mut sim.rt, &status).unwrap();
    assert!(view.get("observer").is_none());
    for target in ["account", "strategy:B"] {
        assert!(read(&mut sim.rt, &status.clone().set("scope", Json::str(target))).is_err());
    }
    assert!(
        read(
            &mut sim.rt,
            &status.clone().set("grant_generation", Json::int(2))
        )
        .is_err()
    );
    assert!(read(&mut sim.rt, &status.set("action", Json::str("RISK_RESUME"))).is_err());
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_worker_visibility_matches_bound_instrument() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    let now = jsonutil::now_ns() / 1_000_000;
    sim_grant(&mut sim, false);
    let book = "desk-tickets";
    propose(
        &mut sim.rt,
        cmd("ALLOCATE")
            .set("strategy_id", Json::str(book))
            .set("allocation_id", Json::str(book))
            .set("task_id", Json::str("desktop"))
            .set("amount", Json::str("100"))
            .set("allow_additional_principal", Json::Bool(false)),
    );
    sim.ack_events();
    let definition = Json::object().set("instrument", Json::str("ETHUSDT")).set(
        "personal_symbol_v1",
        Json::object()
            .set("base", Json::str("ETH"))
            .set("quote", Json::str("USDT"))
            .set("owner", Json::str(book))
            .set("primary_owner", Json::str("strategy-operator"))
            .set("fee_upper_bps", Json::int(10)),
    );
    propose(
        &mut sim.rt,
        cmd("ACTIVATE_CONTRACT").set(
            "contract",
            Json::object()
                .set("strategy_id", Json::str(book))
                .set("allocation_id", Json::str(book))
                .set("contract_id", Json::str("ticket"))
                .set("generation", Json::int(1))
                .set("manifest_digest", Json::str(Digest::of(b"manifest").hex()))
                .set("program_digest", Json::str(Digest::of(b"program").hex()))
                .set(
                    "config_digest",
                    Json::str(Digest::of_json(&definition).hex()),
                )
                .set("definition", definition)
                .set("kind", Json::str("SINGLE_EXECUTION"))
                .set("execution_id", Json::str("once"))
                .set("expires_at_ms", Json::int(now + 30000)),
        ),
    );

    sim.ack_events();
    capital::simulate_worker_row(&mut sim.rt, StrategyId::new(book).unwrap());
    // The private owner registered ETH outside the delegated BTC grant.
    // A broad token does not extend the current authorization.
    let check = |rt: &Runtime, generation: i64, symbols: &[&str], expected: usize| {
        let cap = simulated_capability(
            &delegation().set("grant_generation", Json::int(generation))
                .set("instruments", Json::array(symbols.iter().map(|s| Json::str(*s)).collect())),
        ).unwrap();
        let query = cmd("STATUS").set("grant_generation", Json::int(generation));
        let out = capital::query(rt, PRINCIPAL, &query, Some(&cap));
        assert_eq!(capital::scoped_allocation(rt, &cap, book), expected == 1);
        let scope = out.get("capital").unwrap();
        for list in [
            scope.get("allocations"),
            scope.get("contracts"),
            out.get("workers"),
        ] {
            assert_eq!(
                list.unwrap().as_array().unwrap().len(),
                expected,
                "{symbols:?}"
            );
        }
    };
    let both = ["BTCUSDT", "ETHUSDT"];
    check(&sim.rt, 1, &both, 0);
    check(&sim.rt, 1, &[], 0);
    let eth = simulated_capability(&delegation()
        .set("instruments", Json::array(vec![Json::str("ETHUSDT")]))).unwrap();
    assert!(!accepts_capital_session(&sim.rt, PeerRole::Control, &eth));
    assert_eq!(capital::query(&sim.rt, PRINCIPAL, &cmd("STATUS"), Some(&eth))
        .str_field("status"), Ok("BLOCKED"));
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    for (generation, extended) in [(2, true), (3, false)] {
        let mut grant = sim.rt.core().capital().grant().unwrap().clone();
        grant.grant.generation = generation;
        let symbol = InstrumentId::new("ETHUSDT").unwrap();
        if extended {
            grant.instruments.insert(symbol);
        } else {
            grant.instruments.remove(&symbol);
        }
        propose(&mut sim.rt, CapitalCommand {
            command_id: format!("renew-{generation}"),
            action: CapitalAction::Authorize(grant),
        }.to_json());
        sim.ack_events();
        check(&sim.rt, generation as i64, &both, usize::from(extended));
        check(&sim.rt, generation as i64, &["BTCUSDT"], 0);
        if extended {
            check(&sim.rt, 2, &["ETHUSDT"], 1);
        }
    }
    assert!(sim.wire.try_recv().is_err());
}
