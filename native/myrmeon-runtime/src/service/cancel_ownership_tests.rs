use super::*;
use myrmeon_core::capital::{CapitalAction, CapitalCommand};
use myrmeon_core::ids::LogicalOrderId;

mod reviewed_operator {
    use super::*;

    // Same account, token, side and price. Only A lacks a venue confirmation.
    // Rebuild Core, outbox and writer, then exercise the existing operator
    // resume separately from the contract lease. No external venue or process.
    fn cold_books(old_target: bool) -> (Sim, ApprovedOrderRef, ApprovedOrderRef) {
        let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
        let rt = &mut sim.rt;
        rt.config.execution_risk = Some(Json::object().set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)));
        rt.config.opening_book = Some(OpeningBook::DeskTickets);
        rt.config.recovery = Some(Json::object());
        propose(rt, grant);
        sim.ack();
        for name in ["A", "B"] {
            propose(&mut sim.rt, desk_allocation("40").set("command_id", Json::str(format!("allocate-{name}")))
                .set("allocation_id", Json::str(name)).set("strategy_id", Json::str(name)));
            sim.ack();
            let activate = desk_activation(name, &format!("contract-{name}"))
                .set("command_id", Json::str(format!("activate-{name}")));
            let spec = Json::object().set("instrument", Json::str(CLAIM))
                .set("restart_policy_v1", Json::str("RESUME_IF_RUNNING"))
                .set("manual_exit", Json::object().set("cancel_opening", Json::Bool(true))
                    .set("max_attempts", Json::int(2)).set("interval_ms", Json::int(100))
                    .set("timeout_ms", Json::int(60000)));
            let contract = activate.get("contract").unwrap().clone()
                .set("config_digest", Json::str(Digest::of_json(&spec).hex())).set("definition", spec);
            propose(&mut sim.rt, activate.set("contract", contract));
            sim.ack();
        }
        let place = |rt: &mut Runtime, name: &str, slot| {
            let mut p = resting_claim(rt, slot, Side::Buy);
            p.strategy_instance = StrategyId::new(name).unwrap();
            p.decision_key.strategy_id = p.strategy_instance.clone();
            let mono = rt.authority.now();
            let logical = rt.visible_time(&mono, None);
            let receipt = rt.core_mut().admit_at_trigger_deadline(&p, &logical, &mono,
                Some(Price::parse("0.5").unwrap()), mono.ticks_ns + 5_000_000_000).unwrap();
            assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
            receipt.order_refs[0].clone()
        };
        let rt = &mut sim.rt;
        let inherited = old_target.then(|| {
            let b = place(rt, "B", 10);
            accept_identified(rt, &b, EXIT_CLAIM_HASH);
            b
        });
        let a = place(rt, "A", 11);
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        for (writer_sequence, kind) in [(1, TransportKind::WriterStarted), (2, TransportKind::PossiblySent)] {
            rt.core_mut().install_transport_fact(&TransportFact {
                writer_id: "ambiguous".into(), writer_sequence, kind,
                logical_order_id: a.logical_order_id, attempt_id: SendAttemptId::derive(a.logical_order_id, 1, 0),
                wire_digest: Digest::of(b"A"), clock: mono.clone(), causal_ref: None,
            }, &logical, &mono).unwrap();
        }
        flush_core_events(rt);
        let events = sim.ack_events();
        let last = events.last().unwrap();
        let mut cold = restart(&sim, sim.rt.core(), last);
        let rt = &mut cold.rt;
        rt.core_mut().set_stream_epoch(2);
        rt.journal = JournalOutbox::new(format!("domain:{}", rt.config.risk_domain), 2);
        rt.journal.resume_from_durable(last.sequence, last.event_id).unwrap();
        rt.journal.session_started(&protocol::message(protocol::WELCOME)
            .set("session", Json::str(JOURNAL))).unwrap();
        rt.restore.restore_complete = false;
        rt.restore.personal_review_ready = true;
        rt.restore.durable_digest = Some(last.event_id.hex());
        rt.restore.diagnostics = Some(Json::object());
        rt.restore.held_orders.insert(a.client_order_id.as_str().into());
        rt.economic_restore_complete = false;
        rt.stopped = true;
        rt.send_control = "AWAITING_SEND_GRANT";
        rt.gateway.shutdown();
        let (tx, rx) = mpsc::channel();
        let mut config = GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
            .with_risk_domain(rt.risk_domain.clone()).with_authorized_strategies(["desk-tickets".into(), "B".into()]);
        config.initial_stopped = true;
        rt.gateway = GatewayWriter::spawn(config, Arc::new(Venue(tx, false)), rt.authority.clone(), Box::new(|_| {}));
        cold.cancels = rx;
        let lease = Digest::of(b"contract-B");
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let owner = StrategyId::new("B").unwrap();
        rt.gateway.bind_worker_lease(&owner, lease, i64::MAX, None, Some((10, closed.clone())));
        assert!(rt.gateway.bind_restarted_worker(&owner, lease, rt.core().auth_generation(), closed));
        assert!(rt.gateway.restarted_worker_active(&owner));
        // Only a new order from the restored contract has a provable cancel
        // history across an unclosed epoch. An old ACK is a negative control.
        let b = inherited.unwrap_or_else(|| {
            let b = place(rt, "B", 12);
            accept_identified(rt, &b, EXIT_CLAIM_HASH);
            flush_core_events(rt);
            b
        });
        if !old_target { cold.ack(); }
        let rt = &mut cold.rt;
        assert_eq!(rt.core().cancel_tail_uncertain(&b.logical_order_id), old_target);
        let mut page = Snapshot::default();
        page.pm_orders_observed = true;
        page.balance("pUSD", Cash::parse("10000").unwrap(), Cash::ZERO).unwrap();
        page.balance(CLAIM, Cash::ZERO, Cash::ZERO).unwrap();
        page.pm_cut = Some(crate::account_watch::BalanceCut {
            wallet: "0x00000000000000000000000000000000000000aa".into(),
            chain_id: 137, block_number: 100, block_hash: format!("0x{:064x}", 100),
            claims: BTreeMap::from([(CLAIM.into(), "123".into())]),
        });
        let row = Json::object().set("id", Json::str(EXIT_CLAIM_HASH)).set("side", Json::str("BUY"))
            .set("status", Json::str("LIVE")).set("original_size", Json::str("10"))
            .set("size_matched", Json::str("0")).set("asset_id", Json::str("123"))
            .set("order_type", Json::str("GTC")).set("price", Json::str("0.5"));
        page.pm_open_order(CLAIM, EXIT_CLAIM_HASH, &row).unwrap();
        page.pm_own_verified.insert((CLAIM.into(), EXIT_CLAIM_HASH.into()), Some(Cash::ZERO));
        protection::init(rt, Some(Box::new(move |_| Ok(page.clone())))).unwrap();
        await_match(rt);
        assert!(rt.protection.holds_verified(rt, None));
        assert!(order_isolation::scope(rt).independent_of(&b.strategy_instance));
        let status = command(20, selected("contract-B", b.logical_order_id));
        let view = operator::dispatch(rt, &status).unwrap();
        assert_eq!(view.bool_field("restored"), Ok(true));
        assert_eq!(view.bool_field("reduce_only_ready"), Ok(false));
        assert_eq!(view.bool_field("close_and_stop_ready"), Ok(false));
        assert_eq!(view.get("orders").unwrap().as_array().unwrap()[0].bool_field("cancelable"), Ok(false));
        let reduce = revised("REDUCE_ONLY", &view).set("contract", Json::str("contract-B"));
        assert!(operator::dispatch(rt, &command(21, reduce)).is_err());
        let resume = Json::object().set("operation", Json::str("RESUME_ACCOUNT"))
            .set("request_id", Json::str("review")).set("epoch", Json::int(2))
            .set("risk_domain", Json::str(&rt.config.risk_domain));
        assert_eq!(personal::dispatch(rt, &command(22, resume)).unwrap().str_field("state"), Ok("READY"));
        assert!(!rt.economic_restore_complete);
        (cold, a, b)
    }

    #[test]
    fn r6_recovered_operator_cannot_repeat_a_cancel_across_an_unclosed_epoch() {
        let (mut sim, _, b) = cold_books(true);
        let rt = &mut sim.rt;
        let view = operator::dispatch(rt, &command(23, selected("contract-B", b.logical_order_id))).unwrap();
        let row = &view.get("orders").unwrap().as_array().unwrap()[0];
        assert_eq!(row.bool_field("cancelable"), Ok(false));
        assert_eq!(row.str_field("cancel_state"), Ok("CANCEL_HISTORY_UNVERIFIED"));
        let req = revised("CANCEL", &view).set("contract", Json::str("contract-B"))
            .set("order", row.get("id").unwrap().clone())
            .set("order_revision", row.get("revision").unwrap().clone());
        assert!(matches!(operator::dispatch(rt, &command(24, req)),
            Err(EconError::Unsupported("CANCEL_HISTORY_UNVERIFIED"))));
        assert!(rt.operator_cancel.is_none() && sim.cancels.try_recv().is_err());
    }

    #[test]
    fn r6_recovered_operator_cancel_is_order_bound_and_rechecked_after_ack() {
        for case in ["send", "target_lost", "binding", "stop"] {
            let (mut sim, a, b) = cold_books(false);
            let rt = &mut sim.rt;
            let before = rt.core().ledger().to_state_json();
            let status = command(30, selected("contract-B", b.logical_order_id));
            let view = operator::dispatch(rt, &status).unwrap();
            let cancel = command(31, cancel_from(&view));
            assert!(operator::dispatch(rt, &cancel.clone().set("principal", Json::str("worker"))).is_err());
            assert!(operator::dispatch(rt, &command(32, selected("contract-B", a.logical_order_id))).is_err());
            let other = operator::dispatch(rt, &command(33, selected("contract-A", a.logical_order_id))).unwrap();
            let row = &other.get("orders").unwrap().as_array().unwrap()[0];
            assert_eq!(row.str_field("state"), Ok("UNKNOWN"));
            assert_eq!(row.bool_field("cancelable"), Ok(false));
            operator::dispatch(rt, &cancel).unwrap();
            assert!(rt.operator_cancel.is_some() && sim.cancels.try_recv().is_err());
            match case {
                "stop" => {
                    let stop = request("EMERGENCY_STOP").set("contract", Json::str("contract-B"));
                    operator::dispatch(rt, &command(34, stop)).unwrap();
                    assert!(rt.stopped && rt.gateway.is_stopped());
                }
                "binding" => rt.capital_owner = Some(capital::Owner::new(String::new(), mpsc::channel().0,
                    true, None, Some(Digest::of(b"changed")), None)),
                "target_lost" => { rt.restore.held_orders.insert(b.client_order_id.as_str().into()); }
                _ => {}
            }
            sim.ack();
            if case == "send" {
                assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), EXIT_CLAIM_HASH);
                assert_eq!(operator::dispatch(&mut sim.rt, &cancel).unwrap().bool_field("replayed"), Ok(true));
            } else {
                assert_eq!(sim.rt.core().order(&b.logical_order_id).unwrap().cancel_transport,
                    Some(TransportKind::CancelProvenNotSent), "{case}");
            }
            sim.rt.gateway.shutdown();
            assert!(sim.cancels.try_recv().is_err());
            assert_eq!(sim.rt.core().ledger().to_state_json(), before);
            assert_eq!(sim.rt.core().order(&a.logical_order_id).unwrap().reserved_cash, a.reserved_cash);
        }
    }

    #[test]
    fn r6_recovered_reduction_and_drain_keep_their_own_authority() {
        let (mut sim, a, b) = cold_books(false);
        let status = command(41, selected("contract-B", b.logical_order_id));
        let view = operator::dispatch(&mut sim.rt, &status).unwrap();
        assert_eq!(view.bool_field("reduce_only_ready"), Ok(true));
        assert_eq!(view.bool_field("close_and_stop_ready"), Ok(true));
        let reduce = command(42, revised("REDUCE_ONLY", &view).set("contract", Json::str("contract-B")));
        operator::dispatch(&mut sim.rt, &reduce).unwrap();
        sim.ack();
        let view = operator::dispatch(&mut sim.rt, &status).unwrap();
        assert_eq!(view.bool_field("reduction_durable"), Ok(true));
        assert_eq!(view.bool_field("reduce_only_ready"), Ok(false));
        assert_eq!(view.bool_field("close_and_stop_ready"), Ok(true));
        let close = command(43, revised("CLOSE_AND_STOP", &view).set("contract", Json::str("contract-B")));
        operator::dispatch(&mut sim.rt, &close).unwrap();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_none());
        sim.ack();
        operator::finish_if_clear(&mut sim.rt);
        assert!(sim.rt.operator_cancel.is_some() && sim.cancels.try_recv().is_err());
        sim.ack();
        assert_eq!(sim.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), EXIT_CLAIM_HASH);
        assert!(operator::exit_requested(&sim.rt, &b.strategy_instance));
        assert!(!operator::exit_requested(&sim.rt, &a.strategy_instance));
        assert_eq!(sim.rt.core().order(&a.logical_order_id).unwrap().reserved_cash, a.reserved_cash);
        sim.rt.gateway.shutdown();
        assert!(sim.cancels.try_recv().is_err());
    }
}

fn selected(name: &str, id: LogicalOrderId) -> Json {
    request("STATUS")
        .set("contract", Json::str(name))
        .set("order", Json::str(id.hex()))
}

fn cancel_from(view: &Json) -> Json {
    let [row] = view.get("orders").unwrap().as_array().unwrap().as_slice() else {
        panic!("expected exactly one historical order: {view:?}");
    };
    assert_eq!(row.bool_field("cancelable"), Ok(true), "{view:?}");
    revised("CANCEL", view)
        .set("contract", view.get("contract").unwrap().clone())
        .set("order", row.get("id").unwrap().clone())
        .set("order_revision", row.get("revision").unwrap().clone())
}

fn expire(sim: &mut Sim, owner: &StrategyId) -> Vec<DomainEvent> {
    let rt = &mut sim.rt;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let expires = rt.core().capital().contract(owner).unwrap().expires_at_ms;
    assert!(rt
        .core_mut()
        .observe_desk_expiry(owner, expires, &logical, &mono)
        .unwrap());
    flush_core_events(rt);
    sim.ack_events()
}

fn renewal(rt: &Runtime) -> Json {
    let mut grant = rt.core().capital().grant().unwrap().clone();
    grant.grant.generation += 1;
    *grant.expires_at_ms.as_mut().unwrap() += 60000;
    CapitalCommand {
        reviewed_replacement_digest: None,
        command_id: "a12-renew".into(),
        action: CapitalAction::Authorize(grant),
    }
    .to_json()
}

// A new Runtime, Gateway, Journal outbox and Core. There is no inherited
// cancel queue, lease, callback, or original strategy process.
fn restart(sim: &Sim, replay: &EconomicCore, last: &DomainEvent) -> Sim {
    assert_eq!(sim.rt.core().semantic_digest(), replay.semantic_digest());
    let mut cold = Sim::product_fixture(sim.rt.config.product, false, None, false);
    let mut config = sim.rt.config.clone();
    config.stop_file = cold.rt.config.stop_file.clone();
    config.status_file = cold.rt.config.status_file.clone();
    cold.rt.config = config;
    let restored =
        EconomicCore::from_recovery_image(replay.compact_recovery_image().unwrap()).unwrap();
    assert_eq!(restored.semantic_digest(), replay.semantic_digest());
    *cold.rt.core_mut() = restored;
    cold.rt.capital_owner = Some(capital::Owner::new(
        String::new(),
        mpsc::channel().0,
        true,
        None,
        Some(Digest::of(b"test credential revision")),
        None,
    ));
    cold.rt.gateway.shutdown();
    let (tx, rx) = mpsc::channel();
    cold.rt.gateway = GatewayWriter::spawn(
        GatewayWriterConfig::new(
            "sim",
            cold.rt.config.mode,
            cold.rt.config.account.clone(),
            "memory",
        )
        .with_risk_domain(cold.rt.risk_domain.clone())
        .with_authorized_strategies(["desk-tickets".to_owned()]),
        Arc::new(Venue(tx, false)),
        cold.rt.authority.clone(),
        Box::new(|_| {}),
    );
    cold.cancels = rx;
    cold.rt
        .journal
        .resume_from_durable(last.sequence, last.event_id)
        .unwrap();
    cold.rt.restore.epoch = sim.rt.restore.epoch + 1;
    cold
}

fn replace(sim: &mut Sim, owner: &StrategyId, renew: bool) -> Vec<DomainEvent> {
    let mut log = expire(sim, owner);
    if renew {
        let next = renewal(&sim.rt);
        propose(&mut sim.rt, next);
        log.extend(sim.ack_events());
    }
    let row = reviewed_desk_activation(&sim.rt);
    let next = row
        .get("contract")
        .unwrap()
        .clone()
        .set("contract_id", Json::str("replacement"))
        .set("generation", Json::int(2));
    let generation = sim.rt.core().capital().grant().unwrap().generation;
    propose(
        &mut sim.rt,
        row.set("command_id", Json::str("replace"))
            .set("grant_generation", Json::int(generation as i64))
            .set("contract", next),
    );
    let id = sim.rt.core().active_orders().next().unwrap().id;
    assert!(operator::dispatch(&mut sim.rt, &command(1, selected("reviewed", id))).is_err());
    log.extend(sim.ack_events());
    log
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn x01_terminal_subscription_history_has_no_cancel_or_stop_authority() {
    use myrmeon_core::event::DomainEventType;
    let (mut sim, log, _) = x01_replacement_fixture();
    let placed: Vec<_> = log.iter().filter(|event| event.event_type == DomainEventType::OrderInstalled)
        .map(|event| event.order_ref.unwrap()).collect();
    let [old, new] = placed.as_slice() else { panic!("two generations expected") };
    let mut cold = restart(&sim, sim.rt.core(), log.last().unwrap());
    for runner in [&mut sim, &mut cold] {
        let rt = &mut runner.rt;
        let before = rt.core().semantic_digest();
        assert!(rt.core().confirmed_order_approval(old).is_none());
        assert!(rt.core().terminal_contract_approval(old).is_some());
        let request = selected("original", *old);
        let view = operator::dispatch(rt, &command(1, request.clone())).unwrap();
        assert_eq!(view.str_field("order_scope"), Ok("SELECTED_ORDER"));
        assert_eq!(view.get("capital_stop_generation"), Some(&Json::Null));
        assert_eq!(view.get("capital_stop_target"), Some(&Json::Null));
        assert_eq!(view.bool_field("lease_active"), Ok(false));
        let rows = view.config_array("orders").unwrap().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str_field("id").unwrap(), old.hex());
        assert_eq!(rows[0].bool_field("cancelable"), Ok(false));
        assert!(operator::dispatch(rt, &command(2, selected("original", *new))).is_err());
        assert!(operator::dispatch(rt, &command(3, selected("successor", *old))).is_err());
        assert!(operator::dispatch(rt, &command(4, selected("unknown", *old))).is_err());
        let cancel = revised("CANCEL", &view)
            .set("contract", Json::str("original"))
            .set("order", Json::str(old.hex()))
            .set("order_revision", rows[0].get("revision").unwrap().clone());
        assert!(operator::dispatch(rt, &command(5, cancel)).is_err());
        assert!(operator::dispatch(rt, &command(6, request.set("operation", Json::str("EMERGENCY_STOP")))).is_err());
        assert_eq!(before, rt.core().semantic_digest());
        assert!(rt.operator_cancel.is_none() && runner.cancels.try_recv().is_err());
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn x01_replacement_history_keeps_late_fills_with_the_original_order() {
    use crate::history::project_live_contract;
    let (mut sim, mut log, _) = x01_replacement_fixture();
    // A successor sale consumes the oldest lots, not its own buy.
    log.extend(desk_fill(&mut sim, "A", 2, Side::Sell, "704", "0.008"));
    let events: Vec<_> = log.iter().collect();
    for (name, quote, remaining, fee) in [
        ("original", "-10", None, None),
        ("successor", "-0.008", Some("0.1"), Some("0.008")),
    ] {
        let read = |offset| {
            project_live_contract(&sim.rt.config, &events, sim.rt.core(), name, "orders", offset, 1)
                .unwrap().get("contract_economics").unwrap().clone()
        };
        let economics = read(0);
        assert_eq!(economics, read(99));
        let amount = |key, asset: &str| {
            economics.get(key).unwrap().as_array().unwrap().iter()
                .find(|row| row.str_field("asset") == Ok(asset))
                .map(|row| row.str_field("amount").unwrap().to_owned())
        };
        assert_eq!(amount("net_movements", &sim.rt.config.quote).as_deref(), Some(quote));
        assert_eq!(amount("remaining_lots", &sim.rt.config.base).as_deref(), remaining);
        assert_eq!(amount("fill_fees", &sim.rt.config.quote).as_deref(), fee);
        assert_eq!(economics.get("recorded_charges"), economics.get("fill_fees"));
        assert_eq!(economics.get("book_settlement_amounts"), Some(&Json::array(vec![])));
        let inventory = economics.get("origin_inventory").unwrap().as_array().unwrap();
        assert_eq!(inventory.len(), usize::from(remaining.is_some()));
        if let Some(qty) = remaining {
            assert_eq!(inventory[0].str_field("held"), Ok(qty));
            assert_eq!(inventory[0].str_field("held_cost"), Ok("10"));
            assert_eq!(inventory[0].str_field("transferred_out"), Ok("0"));
        }
        assert_eq!(economics.bool_field("book_settlement_due"), Ok(false));
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
mod replacement_pg {
    include!("x01_history_pg.rs");
}

// Bind the installed manifest to the strategy version used by the proposal.
#[cfg(feature = "capital-controlled-fixtures")]
fn x01_activate(rt: &mut Runtime, name: &str, generation: i64) {
    let row = reviewed_desk_activation(rt);
    let contract = row.get("contract").unwrap().clone();
    let definition = contract.get("definition").unwrap().clone();
    let manifest = definition
        .get("manifest")
        .unwrap()
        .clone()
        .set("strategy_version", Json::str("1"));
    let digest = Digest::of_json(&manifest);
    let definition = definition.set("manifest", manifest);
    let contract = contract
        .set("contract_id", Json::str(name))
        .set("generation", Json::int(generation))
        .set("manifest_digest", Json::str(digest.hex()))
        .set(
            "config_digest",
            Json::str(Digest::of_json(&definition).hex()),
        )
        .set("definition", definition);
    propose(
        rt,
        row.set("command_id", Json::str(name))
            .set("contract", contract),
    );
}

#[cfg(feature = "capital-controlled-fixtures")]
fn x01_activated(product: Product) -> (Sim, EconomicCore, Vec<DomainEvent>) {
    let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, product);
    let config = &mut sim.rt.config;
    config.capital_fixture = Some((Digest::of(b"x01-history"), sim._scratch.0.clone()));
    config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)),
    );
    config.recovery = Some(Json::object());
    config.opening_book = config.desktop_opening();
    assert!(config.has_manual_book());
    let replay = prepare_core(config, &sim.rt.timeline);
    *sim.rt.core_mut() = replay.clone();
    propose(&mut sim.rt, grant);
    let mut log = sim.ack_events();
    propose(&mut sim.rt, desk_allocation("80"));
    log.extend(sim.ack_events());
    x01_activate(&mut sim.rt, "original", 1);
    log.extend(sim.ack_events());

    (sim, replay, log)
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn r6_worker_refusal_projections_use_the_verified_writer_after_restart() {
    for local in [true, false] {
        let (mut sim, mut replay, mut log) = x01_activated(Product::PredictionClaim);
        let rt = &mut sim.rt;
        let mut proposal = resting_claim(rt, 0, Side::Buy);
        proposal.strategy_instance = StrategyId::new("A").unwrap();
        proposal.decision_key.strategy_id = proposal.strategy_instance.clone();
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
        let receipt = rt.core_mut().admit_at_trigger_deadline(
            &proposal, &logical, &mono, Some(Price::parse("0.5").unwrap()), deadline,
        ).unwrap();
        let order = &receipt.order_refs[0];
        let id = order.logical_order_id;
        let (stage, category) = if local {
            exit_guard::seal_for(rt, id, &mono, "WORKER_LEASE_INVALIDATED");
            ("SERVICE_BEFORE_HANDOFF", "WORKER_LEASE_INVALIDATED")
        } else {
            let fact = TransportFact {
                writer_id: "fixture-writer".into(), writer_sequence: 1, logical_order_id: id,
                attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
                kind: TransportKind::ProvenNotSent, wire_digest: Digest::of(b"exchange-allowance-insufficient"),
                clock: mono.clone(), causal_ref: None,
            };
            rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
            ("GATEWAY_BEFORE_WRITE", "EXCHANGE_ALLOWANCE_INSUFFICIENT")
        };
        flush_core_events(rt);
        log.extend(sim.ack_events());
        replay.replay_events(&log).unwrap();
        assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
        let events = log.iter().collect::<Vec<_>>();
        let history = crate::history::project_live_contract(
            &sim.rt.config, &events, &replay, "original", "orders", 0, 25,
        ).unwrap();
        let row = &history.get("data").unwrap().as_array().unwrap()[0];
        assert_eq!(row.str_field("id").unwrap(), id.hex());
        assert_eq!(row.get("failure"), Some(&Json::object().set("source", Json::str("local"))
            .set("stage", Json::str(stage)).set("category", Json::str(category))));
    }
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn order_activity_unsent_causes_match_placements_across_replay() {
    use crate::gateway::NotSentReason;
    use myrmeon_core::event::DomainEventType;
    use myrmeon_core::oms::OrderState;
    let (mut sim, mut replay, mut log) = x01_activated(Product::PredictionClaim);
    let rt = &mut sim.rt;
    let mut proposal = resting_claim(rt, 0, Side::Buy);
    proposal.strategy_instance = StrategyId::new("A").unwrap();
    proposal.decision_key.strategy_id = proposal.strategy_instance.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt.core_mut().admit_at_trigger_deadline(
        &proposal, &logical, &mono, Some(Price::parse("0.5").unwrap()), deadline,
    ).unwrap();
    let order = &receipt.order_refs[0];
    let id = order.logical_order_id;
    let fact = TransportFact {
        writer_id: "fixture-writer".into(), writer_sequence: 1, logical_order_id: id,
        attempt_id: SendAttemptId::derive(id, order.auth_generation, 0),
        kind: TransportKind::ProvenNotSent, wire_digest: NotSentReason::RiskRestricted.wire_digest(),
        clock: mono.clone(), causal_ref: None,
    };
    // Reject the wrong attempt on the same Core that will accept the real
    // refusal. The failed proof cannot consume the writer sequence or holds.
    let installed = rt.core().order(&id).unwrap().clone();
    assert_eq!(installed.state, OrderState::Installed);
    assert!(installed.reserved_cash.is_positive());
    let before = rt.domains.to_state_json();
    let seq = rt.core().seq();
    let pending = rt.core().pending_event_count();
    let other = TransportFact { attempt_id: SendAttemptId::derive(id, order.auth_generation, 1), ..fact.clone() };
    assert!(rt.domains.route_transport_fact(&other, &logical, &mono).is_err());
    assert_eq!(rt.core().order(&id), Some(&installed));
    assert_eq!(rt.core().seq(), seq);
    assert_eq!(rt.core().pending_event_count(), pending);
    assert_eq!(rt.domains.to_state_json(), before);
    assert_eq!(rt.core().unsent_diagnostic(&id), None);

    rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
    let released = rt.core().order(&id).unwrap();
    assert_eq!(released.state, OrderState::ProvenNotSent);
    assert_eq!(released.released, installed.reserved_cash);
    assert!(released.reserved_cash.is_zero() && released.reserved_fee.is_zero());
    assert_eq!(rt.core().seq(), seq + 2);
    let after = rt.domains.to_state_json();
    rt.domains.route_transport_fact(&fact, &logical, &mono).unwrap();
    assert_eq!(rt.domains.to_state_json(), after);
    assert_eq!(rt.core().pending_event_count(), pending + 2);
    flush_core_events(rt);
    log.extend(sim.ack_events());
    assert_eq!(log.iter().filter(|e| e.order_ref == Some(id)
        && e.event_type == DomainEventType::ReservationReleased).count(), 1);

    // Rehash a consistent envelope and payload for the wrong attempt, then
    // separately alter just the envelope. Neither can release on replay.
    let pos = log.iter().position(|e| e.order_ref == Some(id)
        && e.event_type == DomainEventType::TransportInstalled).unwrap();
    let mut prefix = replay.clone();
    prefix.replay_events(&log[..pos]).unwrap();
    let held = prefix.to_state_json();
    for body in [other.to_json(), fact.to_json()] {
        let mut altered = log[pos].clone();
        altered.attempt_ref = Some(other.attempt_id);
        altered.payload = body;
        altered.payload_digest = Digest::of_json(&altered.payload);
        altered.event_id = altered.compute_event_id();
        assert!(prefix.replay_event(&altered).is_err());
        assert_eq!(prefix.to_state_json(), held);
    }
    let query = Json::object().set("operation", Json::str("ACCOUNT_ACTIVITY"))
        .set("account_id", Json::str(&sim.rt.config.account)).set("request_id", Json::str("read"));
    let page = personal::dispatch(&mut sim.rt, &command(1, query)).unwrap();
    let live = &page.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(live.str_field("id").unwrap(), id.hex());
    assert_eq!(live.str_field("_strategy_id"), Ok("A"));
    assert_eq!(live.str_field("state"), Ok("PROVEN_NOT_SENT"));
    let cause = Json::object().set("source", Json::str("local")).set("category", Json::str("RISK_RESTRICTED"))
        .set("stage", Json::str("GATEWAY_BEFORE_WRITE"));
    assert_eq!(live.get("failure"), Some(&cause));

    replay.replay_events(&log).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    let events = log.iter().collect::<Vec<_>>();
    let history = crate::history::project_live_contract(
        &sim.rt.config, &events, &replay, "original", "orders", 0, 25,
    ).unwrap();
    let row = &history.get("data").unwrap().as_array().unwrap()[0];
    assert_eq!(row.get("failure"), Some(&cause));
    assert_eq!(replay.unsent_diagnostic(&id), Some(fact.wire_digest));
    let snapshot = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert_eq!(snapshot.unsent_diagnostic(&id), None);
}

#[cfg(feature = "capital-controlled-fixtures")]
fn x01_product_pages(product: Product) {
    use crate::history::project_live_contract;

    let (mut sim, mut replay, mut log) = x01_activated(product);
    let rt = &mut sim.rt;
    let claim = product == Product::PredictionClaim;
    let mut proposal = if claim {
        resting_claim(rt, 0, Side::Buy)
    } else {
        binance_limit(rt, 0, Side::Buy, "0.1", false)
    };
    let owner = StrategyId::new("A").unwrap();
    proposal.strategy_instance = owner.clone();
    proposal.decision_key.strategy_id = owner;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let price = Price::parse(if claim { "0.5" } else { "100" }).unwrap();
    let receipt = rt.core_mut().admit_at_trigger_deadline(
        &proposal, &logical, &mono, Some(price), deadline,
    ).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let [order] = receipt.order_refs.as_slice() else { panic!("expected one order") };
    let id = order.logical_order_id;
    let accepted = if claim {
        accept_identified(rt, order, EXIT_CLAIM_HASH)
    } else {
        accept_order(rt, order)
    };
    let trade = if claim { format!("137:0x{:064x}:0", 188) } else { "705".to_owned() };
    apply_sale_report(rt, VenueReport {
        kind: VenueReportKind::Filled,
        qty: Qty::parse(if claim { "10" } else { "0.1" }).unwrap(),
        fee: Cash::parse("0.01").unwrap(),
        gross_quote: (claim || order.mode.requires_native_consideration(product))
            .then(|| Cash::parse(if claim { "5" } else { "10" }).unwrap()),
        native_trade_id: Some(trade.clone()),
        ..accepted
    });
    flush_core_events(rt);
    log.extend(sim.ack_events());

    // Replay the acknowledged stream before querying any page. The status
    // query uses the running simulator, independently of that replay.
    replay.replay_events(&log).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    let binding = replay.capital().order_owner(&id).unwrap();
    assert_eq!(binding.contract_id, "original");
    let events: Vec<_> = log.iter().collect();
    let read = |section| {
        let page = project_live_contract(&sim.rt.config, &events, &replay, "original", section, 0, 25).unwrap();
        assert_eq!(page.str_field("contract_id"), Ok("original"));
        assert_eq!(page.str_field("strategy_id"), Ok("A"));
        assert_eq!(page.str_field("strategy_version"), Ok("1"));
        assert_eq!(page.get("data").unwrap().as_array().unwrap().len(), 1);
        assert_eq!(page.get("next_offset"), Some(&Json::Null));
        page
    };
    let orders = read("orders");
    let fills = read("fills");
    let decisions = read("decisions");
    assert_eq!(orders.str_field("order_scope"), Ok("LIVE_CONTRACT"));
    assert_eq!(orders.get("execution_metrics"), fills.get("execution_metrics"));
    let economics = orders.get("contract_economics").unwrap();
    assert_eq!(economics.get("binding"), Some(&binding.to_json()));
    assert_eq!(economics.str_field("product"), Ok(product.as_str()));
    let lots = economics.get("origin_inventory").unwrap().as_array().unwrap();
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].str_field("held"), Ok(if claim { "10" } else { "0.1" }));
    assert_eq!(lots[0].str_field("held_entry_fee"), Ok("0.01"));
    let fill = &fills.get("data").unwrap().as_array().unwrap()[0];
    assert_eq!(fill.str_field("order_id").unwrap(), id.hex());
    assert_eq!(fill.str_field("native_trade_id").unwrap(), trade);
    let decision = &decisions.get("data").unwrap().as_array().unwrap()[0];
    let installed = log.iter().find(|event| event.order_ref == Some(id)
        && event.event_type == myrmeon_core::event::DomainEventType::OrderInstalled).unwrap();
    assert_eq!(decision.str_field("decision"), installed.payload.str_field("decision_key"));
    let status = operator::dispatch(&mut sim.rt, &command(1, selected("original", id))).unwrap();
    assert_eq!(status.str_field("order_scope"), Ok("ACTIVE_AND_SELECTED"));
    assert_eq!(status.int_field("capital_stop_generation"), Ok(1));
    let rows = status.get("orders").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].str_field("id").unwrap(), id.hex());
    assert_eq!(rows[0].str_field("state"), Ok("FILLED"));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
    let output = Json::object().set("product", Json::str(product.as_str()))
        .set("orders", orders).set("fills", fills).set("decisions", decisions).set("status", status);
    println!("\nX01_PAGE {}", output.canonical_string());
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn x01_bound_pages_spot() {
    x01_product_pages(Product::Spot);
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn x01_bound_pages_claim() {
    x01_product_pages(Product::PredictionClaim);
}

#[cfg(feature = "capital-controlled-fixtures")]
#[test]
fn x01_bound_pages_perp_rejects_revolving_desk_authority() {
    // A revolving desk cannot stand in for a full USD-M wallet grant.
    let (sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::Perpetual);
    assert!(matches!(CapitalCommand::from_json(&grant),
        Err(EconError::InvalidInput(reason)) if reason == "invalid revolving desk authority"));
    assert!(sim.rt.core().capital().grant().is_none());
    assert!(sim.rt.core().orders().next().is_none());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

// Check each projection against the actual orders and trades before sharing
// these same unmodified Journal batches with the disposable PostgreSQL test.
#[cfg(feature = "capital-controlled-fixtures")]
fn x01_replacement_fixture() -> (Sim, Vec<DomainEvent>, usize) {
    use crate::history::project_live_contract;
    use myrmeon_core::event::DomainEventType;

    let (mut sim, mut replay, mut log) = x01_activated(Product::Spot);
    let owner = StrategyId::new("A").unwrap();
    let rt = &mut sim.rt;
    let mut proposal = binance_limit(rt, 0, Side::Buy, "0.1", false);
    proposal.strategy_instance = owner.clone();
    proposal.decision_key.strategy_id = owner.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt
        .core_mut()
        .admit_at_trigger_deadline(
            &proposal,
            &logical,
            &mono,
            Some(Price::parse("100").unwrap()),
            deadline,
        )
        .unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let original = receipt.order_refs[0].logical_order_id;
    let accepted = accept_order(rt, &receipt.order_refs[0]);
    flush_core_events(rt);
    log.extend(sim.ack_events());
    log.extend(expire(&mut sim, &owner));
    x01_activate(&mut sim.rt, "successor", 2);
    log.extend(sim.ack_events());

    // These are Journal transport batches, including the late reports. Never
    // append an invented history row or change an order's ownership in memory.
    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::PartiallyFilled,
            qty: Qty::parse("0.04").unwrap(),
            native_trade_id: Some("701".into()),
            ..accepted.clone()
        },
    );
    flush_core_events(&mut sim.rt);
    log.extend(sim.ack_events());
    replay.replay_events(&log).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    let cut = log.len();
    let events: Vec<_> = log.iter().collect();
    for (name, expected) in [("original", 1), ("successor", 0)] {
        let page =
            project_live_contract(&sim.rt.config, &events, &replay, name, "orders", 0, 1).unwrap();
        let metrics = page.get("execution_metrics").unwrap();
        let economics = page.get("contract_economics").unwrap();
        for key in ["remaining_lots", "order_reserves"] {
            let rows = economics.get(key).unwrap().as_array().unwrap();
            assert_eq!(rows.len() as i64, expected);
            if expected == 1 && key == "remaining_lots" {
                assert_eq!(rows[0].str_field("amount"), Ok("0.04"));
            }
        }
        for key in [
            "orders",
            "fills",
            "partially_filled_orders",
            "unresolved_orders",
        ] {
            assert_eq!(
                metrics.int_field(key),
                Ok(expected),
                "{name} {key}: {page:?}"
            );
        }
    }

    apply_sale_report(
        &mut sim.rt,
        VenueReport {
            kind: VenueReportKind::Filled,
            qty: Qty::parse("0.06").unwrap(),
            native_trade_id: Some("702".into()),
            ..accepted
        },
    );
    flush_core_events(&mut sim.rt);
    log.extend(sim.ack_events());
    let successor_batch = desk_fill(&mut sim, "A", 1, Side::Buy, "703", "0");
    let successor = successor_batch
        .iter()
        .find(|event| event.event_type == DomainEventType::OrderInstalled)
        .unwrap()
        .order_ref
        .unwrap();
    assert_ne!(original, successor);
    log.extend(successor_batch);
    replay.replay_events(&log[cut..]).unwrap();
    assert_eq!(replay.semantic_digest(), sim.rt.core().semantic_digest());
    let events: Vec<_> = log.iter().collect();
    // A later ledger alone cannot repair an absent original decision binding.
    let mut altered = log.clone();
    let index = altered
        .iter()
        .position(|e| {
            e.event_type == DomainEventType::OrderInstalled && e.order_ref == Some(original)
        })
        .unwrap()
        - 1;
    let receipt = &mut altered[index];
    assert!(receipt.payload.get("capital_order_owner").is_some());
    receipt.payload = receipt
        .payload
        .clone()
        .set("capital_order_owner", Json::Null);
    let altered: Vec<_> = altered.iter().collect();
    let error = project_live_contract(
        &sim.rt.config,
        &altered,
        &replay,
        "original",
        "decisions",
        99,
        1,
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("HISTORY_ORDER_IDENTITY_MISMATCH"));
    // The earlier prefix legitimately had zero successor orders. Paired with
    // the later replay it must fail, even when the requested page is empty.
    for section in ["orders", "fills", "decisions"] {
        let error = project_live_contract(
            &sim.rt.config,
            &events[..cut],
            &replay,
            "successor",
            section,
            1,
            1,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("HISTORY_ORDER_IDENTITY_MISMATCH"));
    }
    for (name, id, trades) in [
        ("original", original, &["701", "702"][..]),
        ("successor", successor, &["703"][..]),
    ] {
        assert_eq!(replay.capital().order_owner(&id).unwrap().contract_id, name);
        let read = |section, offset| {
            project_live_contract(&sim.rt.config, &events, &replay, name, section, offset, 1)
                .unwrap()
        };
        let orders = read("orders", 0);
        assert_eq!(orders.str_field("contract_id"), Ok(name));
        assert_eq!(orders.str_field("strategy_id"), Ok("A"));
        assert_eq!(orders.str_field("strategy_version"), Ok("1"));
        assert_eq!(orders.str_field("order_scope"), Ok("LIVE_CONTRACT"));
        assert_eq!(orders.get("next_offset"), Some(&Json::Null));
        let economics = orders.get("contract_economics").unwrap();
        assert_eq!(economics.get("binding"), Some(&replay.capital().order_owner(&id).unwrap().to_json()));
        let lots = economics.get("remaining_lots").unwrap().as_array().unwrap();
        assert_eq!(lots.len(), 1);
        assert_eq!(lots[0].str_field("amount"), Ok("0.1"));
        for key in ["order_reserves", "fill_fees"] {
            assert!(economics.get(key).unwrap().as_array().unwrap().is_empty());
        }
        let metrics = orders.get("execution_metrics").unwrap();
        assert_eq!(metrics.int_field("orders"), Ok(1));
        assert_eq!(metrics.int_field("fills"), Ok(trades.len() as i64));
        let order = &orders.get("data").unwrap().as_array().unwrap()[0];
        assert_eq!(order.str_field("id"), Ok(id.hex().as_str()));
        assert_eq!(order.str_field("state"), Ok("FILLED"));
        let timeline = order.get("timeline").unwrap().as_array().unwrap();
        assert_eq!(
            timeline
                .iter()
                .filter(|row| row.str_field("stage") == Ok(DomainEventType::FillApplied.as_str()))
                .count(),
            trades.len()
        );
        for (offset, &trade) in trades.iter().enumerate() {
            let fills = read("fills", offset);
            assert_eq!(fills.get("execution_metrics"), Some(metrics));
            let next = if offset + 1 < trades.len() {
                Json::int(1)
            } else {
                Json::Null
            };
            assert_eq!(fills.get("next_offset"), Some(&next));
            let fill = &fills.get("data").unwrap().as_array().unwrap()[0];
            assert_eq!(fill.str_field("order_id"), Ok(id.hex().as_str()));
            assert_eq!(fill.str_field("native_trade_id"), Ok(trade));
        }
        let decisions = read("decisions", 0);
        assert_eq!(decisions.get("next_offset"), Some(&Json::Null));
        let decision = &decisions.get("data").unwrap().as_array().unwrap()[0];
        let installed = log
            .iter()
            .find(|event| {
                event.order_ref == Some(id) && event.event_type == DomainEventType::OrderInstalled
            })
            .unwrap();
        assert_eq!(
            decision.str_field("decision"),
            installed.payload.str_field("decision_key")
        );
    }
    (sim, log, cut)
}

#[test]
fn rc5_superseded_contract_status_remains_visible_after_unclosed_epoch() {
    let (mut sim, owner, _) = desk_resting_order(Product::Spot, false);
    let id = sim.rt.core().active_orders().next().unwrap().id;
    replace(&mut sim, &owner, false);
    let status = command(1, selected("reviewed", id));
    let cancel = cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap());
    let next = sim.rt.core().stream_epoch() + 1;
    sim.rt.core_mut().set_stream_epoch(next);
    let view = operator::dispatch(&mut sim.rt, &status).unwrap();
    let row = &view.get("orders").unwrap().as_array().unwrap()[0];
    assert_eq!(row.bool_field("cancelable"), Ok(false));
    assert_eq!(
        row.str_field("cancel_state"),
        Ok("CANCEL_HISTORY_UNVERIFIED")
    );
    assert!(operator::dispatch(&mut sim.rt, &command(2, cancel)).is_err());
    assert!(sim.rt.operator_cancel.is_none());
    assert!(sim.cancels.try_recv().is_err());
}

#[test]
fn retired_exit_a12_reused_name_does_not_hide_the_second_generations_order() {
    let mut sim = scoped_stop_sim("reviewed");
    let a = StrategyId::new("A").unwrap();
    let mut replay = sim.rt.core().clone();
    let mut events = expire(&mut sim, &a);
    let first_end = events.last().unwrap().sequence;
    let rt = &mut sim.rt;
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    refresh_owner(rt, Product::Spot);
    let row = reviewed_desk_activation(rt);
    let contract = row.get("contract").unwrap().clone().set("generation", Json::int(2));
    let second = row.set("contract", contract).set("command_id", Json::str("second-X"));
    let pre = capital::simulate_owner_apply(rt, &second, true, None).unwrap().unwrap();
    let review = Digest::parse_hex(pre.str_field("review_sha256").unwrap()).unwrap();
    assert!(capital::simulate_owner_apply(rt, &second, false, Some(review)).unwrap().is_none());
    // Only exercise the reviewed installation. No Worker is started.
    rt.stopped = true;
    events.extend(sim.ack_events());
    let rt = &mut sim.rt;
    rt.stopped = false;
    let mut p = binance_limit(rt, 24, Side::Buy, "0.1", false);
    p.strategy_instance = a.clone();
    p.decision_key.strategy_id = a.clone();
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt.core_mut().admit_at_trigger_deadline(&p, &logical, &mono,
        Some(Price::parse("100").unwrap()), deadline).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let id = receipt.order_refs[0].logical_order_id;
    let venue = accept_order(rt, &receipt.order_refs[0]).venue_order_id;
    flush_core_events(rt);
    events.extend(sim.ack_events());
    let status = command(20, selected("reviewed", id));
    let stale = cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap());
    events.extend(expire(&mut sim, &a));
    let row = reviewed_desk_activation(&sim.rt);
    let same = row.get("contract").unwrap().clone().set("generation", Json::int(3));
    let blocked = row.clone().set("contract", same.clone()).set("command_id", Json::str("third-X"));
    let request = CapitalCommand::from_json(&blocked).unwrap();
    let rt = &mut sim.rt;
    assert!(!rt.protection.reducing(&a) && !rt.stopped_strategies.contains(&a));
    let now = capital::contract_now_ms(rt);
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let unchanged = rt.core().semantic_digest();
    assert!(matches!(rt.core().preflight_capital_command(&request, now), Err(EconError::Conflict {
        what: "retiring contract still has order obligations"
    })));
    assert!(matches!(rt.core_mut().propose_capital_command(&request, now, &logical, &mono),
        Err(EconError::Conflict { what: "retiring contract still has order obligations" })));
    assert_eq!(unchanged, rt.core().semantic_digest());
    cancel_from(&operator::dispatch(rt, &status).unwrap());
    let third = same.set("contract_id", Json::str("replacement"));
    propose(&mut sim.rt, row.set("contract", third).set("command_id", Json::str("third-Y")));
    events.extend(sim.ack_events());
    let latest = events.last().unwrap();
    let order = sim.rt.core().order(&id).unwrap();
    assert!(order.reserved_cash.is_positive());
    let cash = order.reserved_cash;
    let capital = sim.rt.core().capital();
    let bound = capital.order_owner(&id).unwrap();
    assert_eq!(bound.generation, 2);
    assert_eq!(capital.cancellation_owner(&id, &order.instrument, receipt.accepted_cursor,
        latest.sequence), Some(bound));
    for wrong in [first_end, latest.sequence] {
        assert!(capital.cancellation_owner(&id, &order.instrument, wrong, latest.sequence).is_none());
    }
    let live = operator::dispatch(&mut sim.rt, &status).unwrap();
    cancel_from(&live);
    replay.replay_events(&events).unwrap();
    let mut cold = restart(&sim, &replay, latest);
    let rt = &mut cold.rt;
    assert!(operator::dispatch(rt, &command(21, stale)).is_err());
    assert!(operator::dispatch(rt, &command(22, selected("replacement", id))).is_err());
    let view = operator::dispatch(rt, &status).unwrap();
    assert_eq!(view.str_field("order_scope"), Ok("SELECTED_ORDER"));
    let cancel = command(23, cancel_from(&view));
    operator::dispatch(rt, &cancel).unwrap();
    operator::release_confirmed(rt);
    assert!(cold.cancels.try_recv().is_err());
    cold.ack();
    assert_eq!(cold.cancels.recv_timeout(Duration::from_secs(5)).unwrap(), venue);
    assert_eq!(operator::dispatch(&mut cold.rt, &cancel).unwrap().bool_field("replayed"), Ok(true));
    cold.rt.gateway.shutdown();
    assert!(cold.cancels.try_recv().is_err());
    assert_eq!(cold.rt.core().order(&id).unwrap().reserved_cash, cash);
    assert_eq!(cold.rt.core().capital().order_owner(&id).unwrap().generation, 2);
}

#[test]
fn a12_retained_subscription_requires_fresh_authority_after_replacement_and_restart() {
    for product in [Product::Spot, Product::PredictionClaim] {
        for phase in ["paused", "expired", "revoked", "renewed"] {
            let (mut sim, owner, venue) = desk_resting_order(product, false);
            let id = sim.rt.core().active_orders().next().unwrap().id;
            let before = sim.rt.core().ledger().to_state_json();
            let status = command(1, selected("reviewed", id));
            let old = cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap());
            let mut replay = sim.rt.core().clone();
            let mut events = replace(&mut sim, &owner, phase == "renewed");
            match phase {
                "expired" => events.extend(expire(&mut sim, &owner)),
                "revoked" => {
                    propose(&mut sim.rt, cmd("REVOKE"));
                    events.extend(sim.ack_events());
                }
                "paused" => {
                    sim.rt.gateway.bind_capital_lease(
                        &owner,
                        Digest::of(b"simulated A"),
                        i64::MAX,
                        None,
                    );
                    assert!(sim.rt.gateway.capital_lease_active(&owner));
                    sim.rt.gateway.close_capital_lease(&owner);
                    assert!(!sim.rt.gateway.capital_lease_active(&owner));
                }
                _ => {}
            }
            replay.replay_events(&events).unwrap();
            let mut cold = restart(&sim, &replay, events.last().unwrap());
            let rt = &mut cold.rt;
            assert!(!operator::cancellation_allowed(rt, &owner, false));
            let current = request("STATUS").set("contract", Json::str("replacement"));
            let current = operator::dispatch(rt, &command(2, current)).unwrap();
            assert!(current
                .get("orders")
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty());
            assert!(operator::dispatch(
                rt,
                &command(3, request("STATUS").set("contract", Json::str("reviewed")))
            )
            .is_err());
            assert!(operator::dispatch(rt, &command(4, old)).is_err());
            let view = operator::dispatch(rt, &status).unwrap();
            assert_eq!(view.bool_field("lease_active"), Ok(false));
            assert_eq!(view.bool_field("group_exit_ready"), Ok(false));
            assert_eq!(view.get("balances"), Some(&Json::Null));
            let cancel = cancel_from(&view);
            assert!(operator::dispatch(
                rt,
                &command(5, cancel.clone().set("contract", Json::str("replacement")))
            )
            .is_err());
            for op in ["REDUCE_ONLY", "CLOSE_AND_STOP", "EMERGENCY_STOP"] {
                let unsafe_request = selected("reviewed", id).set("operation", Json::str(op));
                assert!(operator::dispatch(rt, &command(6, unsafe_request)).is_err());
            }
            assert!(cold.cancels.try_recv().is_err());
            let request = command(7, cancel);
            operator::dispatch(rt, &request).unwrap();
            operator::release_confirmed(rt);
            assert!(cold.cancels.try_recv().is_err());
            cold.ack();
            assert_eq!(
                cold.cancels.recv_timeout(Duration::from_secs(5)).unwrap(),
                venue
            );
            assert_eq!(
                operator::dispatch(&mut cold.rt, &request)
                    .unwrap()
                    .bool_field("replayed"),
                Ok(true)
            );
            cold.rt.gateway.shutdown();
            assert!(cold.cancels.try_recv().is_err());
            assert_eq!(cold.rt.core().ledger().to_state_json(), before);
            assert_eq!(
                cold.rt
                    .core()
                    .capital()
                    .order_owner(&id)
                    .unwrap()
                    .generation,
                1
            );
            assert_eq!(
                cold.rt
                    .core()
                    .capital()
                    .order_owner(&id)
                    .unwrap()
                    .grant
                    .generation,
                1
            );
            assert!(cold.rt.core().order(&id).unwrap().is_open());
        }
    }
}

fn legacy_contract(name: &str, generation: i64, ticket: bool) -> Json {
    let row = desk_activation("A", name);
    let mut contract = row
        .get("contract")
        .unwrap()
        .clone()
        .set("generation", Json::int(generation));
    if ticket {
        contract = contract
            .set("kind", Json::str("SINGLE_EXECUTION"))
            .set("execution_id", Json::str(format!("exec-{name}")));
    }
    row.set("command_id", Json::str(format!("open-{name}")))
        .set("contract", contract)
}

#[test]
fn a12_legacy_ticket_execution_cannot_alias_a_subscription_in_either_direction() {
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut sim = Sim::product_fixture(Product::Spot, false, None, false);
        sim.rt.config.opening_book = Some(OpeningBook::Static(strategy_of(&sim.rt.config)));
        sim_grant(&mut sim, true);
        propose(&mut sim.rt, desk_allocation("50"));
        sim.ack();
        propose(&mut sim.rt, legacy_contract("old", 1, first));
        sim.ack();
        let rt = &mut sim.rt;
        let owner = StrategyId::new("A").unwrap();
        let mut proposal = binance_limit(rt, 4, Side::Buy, "0.1", false);
        proposal.strategy_instance = owner.clone();
        proposal.decision_key.strategy_id = owner;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
        let receipt = rt
            .core_mut()
            .admit_at_trigger_deadline(
                &proposal,
                &logical,
                &mono,
                Some(Price::parse("100").unwrap()),
                deadline,
            )
            .unwrap();
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let id = receipt.order_refs[0].logical_order_id;
        let mut report = accept_order(rt, &receipt.order_refs[0]);
        flush_core_events(rt);
        let status = command(8, selected("old", id));
        let uncommitted = operator::dispatch(rt, &status).unwrap();
        assert_eq!(
            uncommitted.get("orders").unwrap().as_array().unwrap()[0].bool_field("cancelable"),
            Ok(false)
        );
        sim.ack();
        propose(&mut sim.rt, legacy_contract("new", 2, second));
        sim.ack();
        let view = operator::dispatch(&mut sim.rt, &status);
        if !(first && second) {
            assert!(
                view.is_err(),
                "first ticket={first}, second ticket={second}"
            );
            continue;
        }
        let cancel = cancel_from(&view.unwrap());
        report.kind = VenueReportKind::Canceled;
        sim.rt
            .core_mut()
            .apply_report(&report, &logical, &mono)
            .unwrap();
        let view = operator::dispatch(&mut sim.rt, &status).unwrap();
        assert_eq!(
            view.get("orders").unwrap().as_array().unwrap()[0].bool_field("cancelable"),
            Ok(false)
        );
        assert!(operator::dispatch(&mut sim.rt, &command(9, cancel)).is_err());
        assert!(sim.cancels.try_recv().is_err());
    }
}

#[test]
fn a12_identity_and_stop_vetoes_are_checked_again_on_durable_ack() {
    for gate in ["credential", "gateway", "stopped", "identity", "grant"] {
        let (mut sim, owner, _) = desk_resting_order(Product::Spot, false);
        replace(&mut sim, &owner, false);
        let id = sim.rt.core().active_orders().next().unwrap().id;
        let status = command(1, selected("reviewed", id));
        let cancel = cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap());
        let before = sim.rt.core().ledger().to_state_json();
        operator::dispatch(&mut sim.rt, &command(2, cancel)).unwrap();
        assert!(sim.rt.operator_cancel.is_some());
        match gate {
            "credential" => {
                sim.rt.capital_owner = Some(capital::Owner::new(
                    String::new(),
                    mpsc::channel().0,
                    true,
                    None,
                    Some(Digest::of(b"different synthetic binding")),
                    None,
                ))
            }
            "gateway" => {
                sim.rt.gateway.stop_strategy(&owner, "scoped stop");
            }
            "stopped" => {
                sim.rt.stopped_strategies.insert(owner.clone());
            }
            "identity" => sim.rt.gateway.fence_identity_conflict(&owner),
            "grant" => {
                let renewal = renewal(&sim.rt);
                propose(&mut sim.rt, renewal);
                assert!(sim.rt.core().pending_capital_receipt().is_some());
            }
            _ => unreachable!(),
        }
        sim.ack();
        assert_eq!(
            sim.rt.core().order(&id).unwrap().cancel_transport,
            Some(TransportKind::CancelProvenNotSent),
            "{gate}"
        );
        sim.rt.gateway.shutdown();
        assert!(sim.cancels.try_recv().is_err());
        assert_eq!(sim.rt.core().ledger().to_state_json(), before);
    }
}

#[test]
fn a12_no_dispatch_with_pending_activation_and_deferred_revoke() {
    let (mut sim, owner, _) = desk_resting_order(Product::Spot, false);
    let id = sim.rt.core().active_orders().next().unwrap().id;
    let status = command(1, selected("reviewed", id));
    let cancel = cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap());
    expire(&mut sim, &owner);
    let row = reviewed_desk_activation(&sim.rt);
    let next = row
        .get("contract")
        .unwrap()
        .clone()
        .set("contract_id", Json::str("replacement"))
        .set("generation", Json::int(2));
    propose(
        &mut sim.rt,
        row.set("command_id", Json::str("replace"))
            .set("contract", next),
    );
    let binding = sim.rt.core().capital().grant().unwrap().credential_binding;
    let revoke = CapitalCommand::from_json(&cmd("REVOKE")).unwrap();
    capital::simulate_revoke_during_activation(&mut sim.rt, owner, revoke);
    assert!(!capital::manual_cancel_owner_ready(&sim.rt, binding));
    assert!(operator::dispatch(&mut sim.rt, &status).is_err());
    assert!(operator::dispatch(&mut sim.rt, &command(2, cancel)).is_err());
    assert!(sim.rt.operator_cancel.is_none());
    assert!(sim.cancels.try_recv().is_err());
}

#[test]
fn a12_resealed_wrong_grant_book_contract_or_ambiguous_activation_cannot_manage() {
    let (mut sim, owner, _) = desk_resting_order(Product::PredictionClaim, false);
    replace(&mut sim, &owner, false);
    let id = sim.rt.core().active_orders().next().unwrap().id;
    let status = command(1, selected("reviewed", id));
    let cancel = command(
        2,
        cancel_from(&operator::dispatch(&mut sim.rt, &status).unwrap()),
    );
    let original = sim.rt.core().clone();
    let state = original.semantic_snapshot();
    let books = state.get("book_authority_v2").unwrap();
    for (field, value) in [
        ("generation", Json::int(2)),
        ("grant_generation", Json::int(2)),
        ("grant_id", Json::str("other")),
        ("allocation_id", Json::str("B")),
        ("strategy_id", Json::str("B")),
        ("contract_id", Json::str("replacement")),
        ("duplicate", Json::Null),
        ("missing", Json::Null),
        ("instrument", Json::str("other-claim")),
    ] {
        let edited = if matches!(field, "duplicate" | "missing" | "instrument") {
            let mut receipts = books.get("receipts").unwrap().as_array().unwrap().clone();
            let n = receipts
                .iter()
                .position(|r| r.get("effect").unwrap().str_field("contract_id") == Ok("reviewed"))
                .unwrap();
            let receipt = receipts.remove(n);
            if field == "duplicate" {
                receipts.push(receipt.clone());
                receipts.push(receipt.set("command_id", Json::str("duplicate-activation")));
            } else if field == "instrument" {
                let effect = receipt.get("effect").unwrap().clone();
                let book = effect
                    .get("affected_allocations")
                    .unwrap()
                    .as_array()
                    .unwrap()[0]
                    .clone();
                receipts.insert(
                    n,
                    receipt.set(
                        "effect",
                        effect.set(
                            "affected_allocations",
                            Json::array(vec![book.set("instrument", value)]),
                        ),
                    ),
                );
            }
            books.clone().set("receipts", Json::array(receipts))
        } else {
            let binding = books.get("order_owners").unwrap().as_array().unwrap()[0].clone();
            books
                .clone()
                .set("order_owners", Json::array(vec![binding.set(field, value)]))
        };
        let body = state.clone().set("book_authority_v2", edited);
        let digest = Digest::of_json(&body);
        if let Ok(restored) =
            EconomicCore::from_state_json(&body.set("digest", Json::str(digest.hex())))
        {
            *sim.rt.core_mut() = restored;
            assert!(operator::dispatch(&mut sim.rt, &status).is_err(), "{field}");
            assert!(operator::dispatch(&mut sim.rt, &cancel).is_err(), "{field}");
        }
    }
    *sim.rt.core_mut() = original;
    sim.rt.config.account = "other-account".into();
    assert!(operator::dispatch(&mut sim.rt, &cancel).is_err());
    sim.rt.config.account = "synthetic".into();
    sim.rt.config.product = Product::Spot;
    assert!(operator::dispatch(&mut sim.rt, &cancel).is_err());
    assert!(sim.rt.operator_cancel.is_none());
    assert!(sim.cancels.try_recv().is_err());
}
