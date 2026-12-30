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
            Json::array(vec![Json::str("second-symbol")]),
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
            .set("allocation_id", Json::str("second-symbol"))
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
        reviewed_replacement_digest: None,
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
        reviewed_replacement_digest: None,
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
    sim.rt.config.opening_book = sim.rt.config.desktop_opening();
    assert!(sim.rt.config.personal_books());
    assert_eq!(lookup(&sim.rt, original.clone()), before);
    for (field, value) in [("principal", "other"), ("credential_binding", "changed")] {
        let altered = original.clone().set(field, Json::str(value));
        assert_eq!(lookup(&sim.rt, altered).str_field("status"), Ok("BLOCKED"));
    }
    assert!(sim.wire.try_recv().is_err());
}

#[cfg(feature = "capital-controlled-fixtures")]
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
    sim.rt.config.mode = Mode::LiveControlled;
    sim.rt.config.capital_fixture = Some((Digest::of(b"test credential revision"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = Some(OpeningBook::ControlledFixture);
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
        reviewed_replacement_digest: None,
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

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn t25_risk_delegation_requires_fixture_but_revocation_survives_loss_of_authority() {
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
    sim.rt.config.mode = Mode::LiveControlled;
    sim.rt.config.capital_fixture = Some((Digest::of(b"test credential revision"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = Some(OpeningBook::ControlledFixture);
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
    grant.expires_at_ms = Some(1);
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
    let book = "second-symbol";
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
                .set("kind", Json::str("CONTINUOUS"))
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
            reviewed_replacement_digest: None,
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

// The real control dispatcher and framed session writer run against a synthetic
// owner. Keep the same peer open through grant replacement and revocation.
#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn t25_control_dispatch_rechecks_retained_peer_and_counts_writes() {
    use myrmeon_core::capital::{CapitalAction, CapitalCommand};
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, true);
    sim.rt.config.mode = Mode::LiveControlled;
    sim.rt.config.capital_fixture = Some((Digest::of(b"test credential revision"), sim._scratch.0.clone()));
    sim.rt.config.opening_book = Some(OpeningBook::ControlledFixture);
    allocate_for_risk(&mut sim);
    sim.ack_events();
    let row = delegation().set("risk_select", Json::Bool(true));
    let cap = simulated_capability(&row).unwrap();
    let risk = simulated_capability(&row.clone().set("manage", Json::Bool(false))).unwrap();
    let mut peers = vec![];
    for (id, capability) in [(1, Some(cap)), (2, Some(risk)), (3, None)] {
        if let Some(ref c) = capability {
            assert!(accepts_capital_session(&sim.rt, PeerRole::Control, c));
        }
        let (writer, peer, _reader) = crate::service::tests::writer_test_pair();
        peers.push(peer);
        sim.rt.sessions.insert(
            id,
            Session {
                reader_closed: Default::default(),
                #[cfg(feature = "interval")]
                managed_reader: false,
                capital_capability: capability,
                durable_accepted_cursor: None,
                managed_adoption: false,
                clean_restore_only: false,
                declared_window_ns: None,
                execution_instrument: None,
                id,
                role: PeerRole::Control,
                writer,
                strategy: None,
                buy_budget_authorized: false,
                economic_inputs: false,
                callback_events: false,
                economic_mark: Default::default(),
                native_rules: Vec::new(),
                ioc_authorized: false,
                manifest_digest: None,
                strategy_version: None,
                program_digest: None,
                installed_auth_generation: None,
                ready_generation: None,
                subscriptions: Vec::new(),
                subscription_aliases: Default::default(),
                subscription_channels: Default::default(),
            },
        );
    }
    let mut call = |rt: &mut Runtime, id: u64, request: Json, operator: bool, expected: &str| {
        let seq = rt.core().seq();
        let mut msg = protocol::message("CAPITAL_CONTROL")
            .set("scope", Json::str(rt.config.scope.as_str()))
            .set("mode", Json::str(rt.config.mode.as_str()))
            .set("request", request);
        if operator {
            msg = msg
                .set("principal", Json::str(PRINCIPAL))
                .set("control_token", Json::str(&rt.config.control_token));
        }
        assert!(handle_session_message(rt, id, &msg));
        let reply = read_frame(&mut peers[id as usize - 1]).unwrap();
        assert_eq!(reply.str_field("status"), Ok(expected), "{reply:?}");
        assert_eq!(rt.core().seq(), seq);
        reply
    };
    call(&mut sim.rt, 3, cmd("STATUS"), false, "BLOCKED");
    call(&mut sim.rt, 3, cmd("STATUS"), true, "OK");
    call(&mut sim.rt, 1, cmd("STATUS"), true, "BLOCKED");
    let view = call(&mut sim.rt, 1, cmd("STATUS"), false, "OK");
    let scoped = view.get("capital").unwrap();
    assert_eq!(scoped.str_field("task_id"), Ok("desktop"));
    for key in ["grant", "source_balance", "remaining_principal"] {
        assert!(scoped.get(key).is_none(), "{key}");
    }
    call(&mut sim.rt, 2, cmd("STATUS"), false, "BLOCKED");
    let status = cmd("RISK_STATUS").set("scope", Json::str("strategy:A"));
    call(&mut sim.rt, 2, status.clone(), false, "OK");
    for target in ["account", "strategy:B"] {
        call(
            &mut sim.rt,
            2,
            status.clone().set("scope", Json::str(target)),
            false,
            "BLOCKED",
        );
    }
    let allocation = |name: &str| {
        Json::object()
            .set("strategy_id", Json::str(name))
            .set("allocation_id", Json::str(name))
            .set("amount", Json::str("1"))
            .set("allow_additional_principal", Json::Bool(false))
    };
    let book = |action| cmd(action).set("allocation_id", Json::str("outside"));
    let commands = [
        book("ALLOCATE")
            .set("strategy_id", Json::str("outside"))
            .set("task_id", Json::str("other"))
            .set("amount", Json::str("1"))
            .set("allow_additional_principal", Json::Bool(false)),
        book("ADD_PRINCIPAL").set("amount", Json::str("1")),
        cmd("SPLIT")
            .set("source_allocation_id", Json::str("second-symbol"))
            .set(
                "allocations",
                Json::array(vec![allocation("left"), allocation("right")]),
            ),
        book("RETURN_PRINCIPAL")
            .set("amount", Json::str("1"))
            .set("other_cash", Json::str("0")),
        cmd("REVOKE"),
    ];
    for request in commands {
        CapitalCommand::from_json(&request).unwrap();
        for id in [1, 2, 3] {
            call(&mut sim.rt, id, request.clone(), false, "BLOCKED");
        }
    }
    // A valid contract envelope still requires contract-use permission.
    let definition = Json::object().set("instrument", Json::str("BTCUSDT"));
    let activate = cmd("ACTIVATE_CONTRACT").set(
        "contract",
        Json::object()
            .set("strategy_id", Json::str("A"))
            .set("allocation_id", Json::str("second-symbol"))
            .set("contract_id", Json::str("t25"))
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
            .set(
                "expires_at_ms",
                Json::int(jsonutil::now_ns() / 1_000_000 + 30000),
            ),
    );
    CapitalCommand::from_json(&activate).unwrap();
    for request in [cmd("PREFLIGHT").set("command", activate.clone()), activate] {
        // A fully authenticated operator cannot send a live order via a Worker.
        // Only the simulated dispatcher's mode changes. No adapter is opened.
        let before = sim.rt.core().semantic_digest();
        sim.rt.config.mode = Mode::Live;
        let reply = call(&mut sim.rt, 3, request.clone(), true, "BLOCKED");
        assert!(reply.str_field("reason").unwrap().contains("REINITIALIZE_REQUIRED"), "{reply:?}");
        assert_eq!(sim.rt.core().semantic_digest(), before);
        sim.rt.config.mode = Mode::LiveControlled;
        for id in [1, 2, 3] {
            let reply = call(&mut sim.rt, id, request.clone(), false, "BLOCKED");
            let reason = match id {
                1 => "CAPITAL_CAPABILITY_SCOPE_DENIED",
                2 => "RISK_ONLY_CAPABILITY",
                _ => "CAPITAL_CONTROL_AUTHORITY_REQUIRED",
            };
            assert!(reply.str_field("reason").unwrap().contains(reason));
        }
    }
    let mut grant = sim.rt.core().capital().grant().unwrap().clone();
    grant.grant.generation += 1;
    propose(
        &mut sim.rt,
        CapitalCommand {
            reviewed_replacement_digest: None,
            command_id: "renew-peer".into(),
            action: CapitalAction::Authorize(grant),
        }
        .to_json(),
    );
    call(&mut sim.rt, 1, cmd("STATUS"), false, "BLOCKED");
    sim.ack_events();
    for generation in [1, 2] {
        call(
            &mut sim.rt,
            1,
            cmd("STATUS").set("grant_generation", Json::int(generation)),
            false,
            "BLOCKED",
        );
        call(
            &mut sim.rt,
            2,
            status
                .clone()
                .set("grant_generation", Json::int(generation)),
            false,
            "BLOCKED",
        );
    }
    propose(
        &mut sim.rt,
        cmd("REVOKE").set("grant_generation", Json::int(2)),
    );
    sim.ack_events();
    call(&mut sim.rt, 1, cmd("STATUS"), false, "BLOCKED");
    assert!(sim.wire.try_recv().is_err());
}

#[test]
fn t25_initial_risk_preview_uses_disposable_strategy_valuation() {
    let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
    sim_grant(&mut sim, false);
    allocate_for_risk(&mut sim);
    sim.ack_events();
    let status = cmd("RISK_STATUS").set("scope", Json::str("strategy:A"));
    let candidate = Json::object().set("metric", Json::str("daily_loss")).set("value", Json::str("1"));
    let preview = status.clone().set("initial_limit", candidate.clone());
    let read = |rt: &mut Runtime, request: &Json| {
        protection::loss::command(rt, PRINCIPAL, None, request).unwrap()
    };
    let before = sim.rt.core().semantic_digest();
    assert!(read(&mut sim.rt, &status).get("initial_trigger").is_none());
    let view = read(&mut sim.rt, &preview);
    assert_eq!(view.bool_field("initial_trigger"), Ok(false), "{view:?}");
    assert_eq!(view.get("policy"), Some(&Json::Null));
    let drawdown = status.clone().set("initial_limit", candidate.clone().set("metric", Json::str("drawdown_bps")));
    assert_eq!(read(&mut sim.rt, &drawdown).bool_field("initial_trigger"), Ok(false));
    let invalid = status.clone().set("initial_limit", candidate.set("value", Json::str("0")));
    assert!(read(&mut sim.rt, &invalid).bool_field("initial_trigger").is_err());
    let missing = preview.clone().set("scope", Json::str("strategy:missing"));
    assert!(read(&mut sim.rt, &missing).bool_field("initial_trigger").is_err());
    let cap = simulated_capability(&delegation().set("risk_select", Json::Bool(true))).unwrap();
    let delegated = protection::loss::command(&mut sim.rt, PRINCIPAL, Some(&cap), &preview).unwrap();
    assert!(delegated.get("initial_trigger").is_none());
    assert_eq!(sim.rt.core().semantic_digest(), before);
    let apply = cmd("RISK_SET").set("scope", Json::str("strategy:A"))
        .set("metric", Json::str("daily_loss")).set("value", Json::str("1"))
        .set("reason", Json::str("fixture")).set("expected_revision", Json::int(0));
    protection::loss::command(&mut sim.rt, PRINCIPAL, None, &apply).unwrap();
    sim.ack_events();
    let applied = read(&mut sim.rt, &preview);
    assert!(applied.get("initial_trigger").is_none());
    let policy = applied.get("policy").unwrap();
    assert_eq!(policy.bool_field("durable"), Ok(true));
    assert_eq!(policy.bool_field("loss_latched"), view.bool_field("initial_trigger"));
    assert!(sim.wire.try_recv().is_err());
}
