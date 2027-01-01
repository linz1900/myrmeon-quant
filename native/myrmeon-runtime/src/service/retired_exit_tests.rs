//! Synthetic desk only. No venue client, account or Worker is started.
use super::*;

fn reduced() -> Sim {
    let mut sim = scoped_stop_sim("reviewed");
    reduce(&mut sim);
    sim
}

fn reduce(sim: &mut Sim) {
    let rt = &mut sim.rt;
    rt.config.opening_book = Some(OpeningBook::DeskTickets);
    rt.config.execution_risk = Some(Json::object()
        .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
    rt.config.recovery = Some(Json::object());
    if rt.core().active_orders().next().is_none() { refresh_owner(rt, Product::Spot); }
    let status = request("STATUS").set("contract", Json::str("reviewed"));
    let view = operator::dispatch(rt, &command(10, status)).unwrap();
    let reduce = revised("REDUCE_ONLY", &view).set("contract", Json::str("reviewed"));
    operator::dispatch(rt, &command(11, reduce)).unwrap();
    sim.ack();
    assert!(!sim.rt.core().desk_evidence_clear());
}

fn ended(sim: &mut Sim) {
    let mut replay = sim.rt.core().clone();
    assert_eq!(retry_scoped_stop(&mut sim.rt, "manual strategy stop").bool_field("durable_ack"), Ok(true));
    capital::maintenance(&mut sim.rt);
    replay.replay_events(&sim.ack_events()).unwrap();
    assert_eq!(sim.rt.core().semantic_digest(), replay.semantic_digest());
    let restored = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
    assert!(restored.desk_evidence_clear());
    *sim.rt.core_mut() = restored;
}

fn successor(rt: &Runtime) -> Json {
    let row = reviewed_desk_activation(rt);
    let contract = row.get("contract").unwrap().clone().set("generation", Json::int(2));
    row.set("command_id", Json::str("successor")).set("contract", contract)
}

#[test]
fn retired_exit_releases_capital_and_keeps_original_receipt() {
    let mut sim = reduced();
    ended(&mut sim);
    let owner = StrategyId::new("A").unwrap();
    let rt = &mut sim.rt;
    assert!(rt.core().grant_extension_review(capital::contract_now_ms(rt)).is_ok());
    let key = operator::book_key(rt.core(), &owner, "manual-reducing");
    let original = rt.core().risk_record(&key).unwrap().clone();
    let mut replay = rt.core().clone();
    let refund = cmd("RETURN_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("80")).set("other_cash", Json::str("0"));
    propose(rt, refund.clone());
    assert!(rt.core().pending_capital_receipt().is_some());
    replay.replay_events(&sim.ack_events()).unwrap();
    assert_eq!(sim.rt.core().capital().remaining_principal(), Some(Cash::parse("100").unwrap()));
    let draw = desk_allocation("40").set("command_id", Json::str("allocate-b"))
        .set("strategy_id", Json::str("B")).set("allocation_id", Json::str("B"));
    for row in [draw, b_activation("next").set("command_id", Json::str("activate-b"))] {
        propose(&mut sim.rt, row);
        replay.replay_events(&sim.ack_events()).unwrap();
    }
    assert_eq!(sim.rt.core().semantic_digest(), replay.semantic_digest());
    assert_eq!(replay.risk_record(&key), Some(&original));
    assert!(sim.rt.gateway.is_strategy_stopped(&owner));
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn retired_exit_same_id_successor_needs_new_review_and_ack() {
    for extra_stop in [false, true] {
        let mut sim = reduced();
        let a = StrategyId::new("A").unwrap();
        let old = operator::book_key(sim.rt.core(), &a, "manual-reducing");
        ended(&mut sim);
        let rt = &mut sim.rt;
        refresh_owner(rt, Product::Spot);
        let next = successor(rt);
        let preview = capital::simulate_owner_apply(rt, &next, true, None).unwrap().unwrap();
        let review = Digest::parse_hex(preview.str_field("review_sha256").unwrap()).unwrap();
        assert!(capital::simulate_owner_apply(rt, &next, false, None).is_err());
        assert!(capital::simulate_owner_apply(rt, &next, false, Some(review)).unwrap().is_none());
        assert!(rt.gateway.is_strategy_stopped(&a));
        if extra_stop { rt.gateway.stop_strategy(&a, "independent STOP"); }
        rt.stopped = true;
        rt.send_control = "PARENT_STOP";
        sim.ack();
        let rt = &mut sim.rt;
        assert_eq!(rt.gateway.is_strategy_stopped(&a), extra_stop);
        assert_eq!(rt.stopped_strategies.contains(&a), extra_stop);
        assert!(rt.core().risk_record(&old).is_some());
        let current = operator::book_key(rt.core(), &a, "manual-reducing");
        assert_ne!(old, current);
        assert!(rt.core().risk_record(&current).is_none());
        assert!(!rt.protection.reducing(&a));
        assert_eq!(rt.gateway.attempted_count(), 0);
        if extra_stop { continue; }
        *rt.core_mut() = EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
        rt.scoped_stops = Default::default();
        load_strategy_stops(rt, true).unwrap();
        assert!(rt.gateway.is_strategy_stopped(&a));
        rt.restore.epoch = 2;
        capital::restore_workers(rt);
        assert!(!rt.gateway.is_strategy_stopped(&a));
        assert!(!rt.stopped_strategies.contains(&a));
        refresh_owner(rt, Product::Spot);
        assert!(!rt.protection.reducing(&a));
        assert_eq!(rt.core().contract_exit_key(&a, "manual-reducing"), current);
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn retired_exit_bare_stop_cannot_end_a_reduction() {
    let mut sim = reduced();
    let rt = &mut sim.rt;
    let scope = rt.config.scope.clone();
    let stop = ControlCommand::new("private-operator", "bare-stop", rt.config.mode, scope.clone(),
        0, None, ControlAction::Stop { scope: scope.clone(), reason: "emergency".into() }).unwrap();
    assert_eq!(apply_strategy_stop_scoped(rt, &stop, scope.as_str(), "A", "emergency", false)
        .bool_field("durable_ack"), Ok(true));
    capital::maintenance(rt);
    let next = successor(rt);
    assert!(capital::simulate_owner_apply(rt, &next, true, None).is_err());
    assert!(rt.core().capital().confirmed_contract(&StrategyId::new("A").unwrap()).is_some());
    assert!(!rt.core().desk_evidence_clear());
    assert_eq!(rt.gateway.attempted_count(), 0);
}

#[test]
fn retired_exit_cannot_cash_out_or_hide_a_held_order() {
    use myrmeon_core::capital::CapitalCommand;
    let mut sim = scoped_stop_sim("reviewed");
    let rt = &mut sim.rt;
    let a = StrategyId::new("A").unwrap();
    let mut proposal = binance_limit(rt, 24, Side::Buy, "0.1", false);
    proposal.strategy_instance = a.clone();
    proposal.decision_key.strategy_id = a;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono.ticks_ns + rt.config.order_deadline_ns;
    let receipt = rt.core_mut().admit_at_trigger_deadline(&proposal, &logical, &mono,
        Some(Price::parse("100").unwrap()), deadline).unwrap();
    assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
    let order = &receipt.order_refs[0];
    accept_order(rt, order);
    flush_core_events(rt);
    sim.ack();
    let before = sim.rt.core().order(&order.logical_order_id).unwrap().reserved_cash;
    assert!(before.is_positive());
    reduce(&mut sim);
    ended(&mut sim);
    let rt = &mut sim.rt;
    let cash = cmd("RETURN_PRINCIPAL").set("allocation_id", Json::str("A"))
        .set("amount", Json::str("80")).set("other_cash", Json::str("0"));
    let preview = |row| rt.core().preflight_capital_command(
        &CapitalCommand::from_json(row).unwrap(), capital::contract_now_ms(rt));
    assert!(preview(&cash).is_err(), "reserved cash was included in the refund");
    let next = successor(rt);
    assert!(matches!(preview(&next), Err(EconError::Conflict {
        what: "retiring contract still has order obligations"
    })), "the reused ID would hide the old cancellation target");
    // A distinct successor can carry an acknowledged historical hold.
    let contract = next.get("contract").unwrap().clone().set("contract_id", Json::str("other"));
    let other = next.clone().set("contract", contract);
    preview(&other).unwrap();
    propose(rt, other);
    sim.ack();
    let rt = &mut sim.rt;
    let a = StrategyId::new("A").unwrap();
    let expiry = rt.core().capital().contract(&a).unwrap().expires_at_ms;
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    assert!(rt.core_mut().observe_desk_expiry(&a, expiry, &logical, &mono).unwrap());
    flush_core_events(rt);
    sim.ack();
    let rt = &sim.rt;
    let reused = next.get("contract").unwrap().clone()
        .set("generation", Json::int(3)).set("expires_at_ms", Json::int(expiry as i64 + 5000));
    let third = next.set("contract", reused).set("command_id", Json::str("third"));
    let request = CapitalCommand::from_json(&third).unwrap();
    assert!(matches!(rt.core().preflight_capital_command(&request, expiry), Err(EconError::Conflict {
        what: "retiring contract still has order obligations"
    })), "an intervening generation must not mask the first hold");
    assert_eq!(rt.core().order(&order.logical_order_id).unwrap().reserved_cash, before);
    assert_eq!(rt.core().capital().order_owner(&order.logical_order_id).unwrap().generation, 1);
    assert_eq!(rt.gateway.attempted_count(), 0);
}

#[test]
fn retired_exit_legacy_scope_stays_with_its_activation() {
    let mut sim = scoped_stop_sim("reviewed");
    let a = StrategyId::new("A").unwrap();
    let rt = &mut sim.rt;
    let key = format!("manual-reducing-{}", Digest::of(b"reviewed").hex());
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let record = Json::object().set("contract", Json::str("reviewed"))
        .set("strategy", Json::str("A")).set("venue", Json::str(&rt.config.venue_name))
        .set("instrument", Json::str(&rt.config.instrument))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("started_ns", Json::int(1)).set("state", Json::str("REDUCING"));
    rt.core_mut().change_risk(&key, 0, "local-operator", "REDUCE_ONLY",
        Some(("operator-0000000000000000000000000000000a", Digest::of(b"legacy request"))),
        record, &logical, &mono).unwrap();
    flush_core_events(rt);
    sim.ack();
    assert_eq!(operator::book_key(sim.rt.core(), &a, "manual-reducing"), key);
    assert!(!sim.rt.core().desk_evidence_clear());
    ended(&mut sim);
    let next = successor(&sim.rt);
    propose(&mut sim.rt, next);
    sim.ack();
    let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    assert_ne!(operator::book_key(&restored, &a, "manual-reducing"), key);
    assert!(restored.risk_record(&key).is_some());
    assert!(restored.desk_evidence_clear());
}

#[test]
fn retired_exit_two_bound_stops_share_one_end_and_preserve_both_receipts() {
    for after_end in [false, true] {
        let (mut sim, a) = draining_before_stop();
        let scope = sim.rt.config.scope.clone();
        let key = format!("flat-{}", Digest::of_json(
            &sim.rt.core().capital().contract(&a).unwrap().to_json()).hex());
        let stop = |rt: &mut Runtime, principal: &str, id: &str, reason: &str| {
            let command = ControlCommand::new(principal, id, rt.config.mode, scope.clone(),
                0, None, ControlAction::Stop { scope: scope.clone(), reason: reason.into() }).unwrap();
            let ack = apply_strategy_stop(rt, &command, scope.as_str(), "A", reason);
            assert_eq!(ack.bool_field("durable_ack"), Ok(true), "{ack:?}");
        };
        let before = sim.rt.core().seq();
        stop(&mut sim.rt, "private-operator", &key, "approved wind-down reconciled");
        if after_end {
            capital::maintenance(&mut sim.rt);
            sim.ack();
        }
        stop(&mut sim.rt, "control-client", "another-stop", "operator stop");
        capital::maintenance(&mut sim.rt);
        if !after_end { sim.ack(); }
        let rt = &mut sim.rt;
        assert_eq!(rt.core().seq(), before + 1);
        let log = rt.config.status_file.with_extension("strategy-revocations.jsonl");
        let rows = gateway::load_revocations(&log).unwrap();
        assert_eq!(rows.len(), 2);
        let first = rows[0].capital_stop.unwrap();
        let second = rows[1].capital_stop.unwrap();
        assert_eq!(first.0, second.0);
        assert_ne!(first.1, second.1);
        assert_eq!(rt.core().capital().ended_contract(&first.1).is_some(), after_end);
        assert_eq!(rt.core().capital().ended_contract(&second.1).is_some(), !after_end);
        for reload in [false, true] {
            if reload {
                rt.scoped_stops = Default::default();
                load_strategy_stops(rt, true).unwrap();
            }
            refresh_owner(rt, Product::Spot);
            let view = operator::dispatch(rt, &command(20,
                request("STATUS").set("contract", Json::str("reviewed")))).unwrap();
            assert_eq!(view.bool_field("stop_durable"), Ok(true), "{view:?}");
            assert_eq!(view.bool_field("retirement_verified"), Ok(true), "{view:?}");
        }
        let next = successor(rt);
        // A bare tag, changed target or unverified command cannot borrow
        // the other command's matching economic end.
        let alias = &rows[usize::from(after_end)];
        let (target, digest) = alias.capital_stop.unwrap();
        for proof in [None, Some((Digest::ZERO, digest)), Some((target, Digest::ZERO))] {
            rt.scoped_stops.commands.get_mut(&alias.command_id).unwrap().capital_stop = proof;
            assert!(capital::simulate_owner_apply(rt, &next, true, None).is_err());
            assert!(rt.gateway.is_strategy_stopped(&a));
        }
        rt.scoped_stops.commands.get_mut(&alias.command_id).unwrap().capital_stop = alias.capital_stop;
        let pre = capital::simulate_owner_apply(rt, &next, true, None).unwrap().unwrap();
        let review = Digest::parse_hex(pre.str_field("review_sha256").unwrap()).unwrap();
        assert!(capital::simulate_owner_apply(rt, &next, false, Some(review)).unwrap().is_none());
        assert!(rt.gateway.is_strategy_stopped(&a));
        rt.stopped = true;
        rt.send_control = "PARENT_STOP";
        sim.ack();
        let rt = &mut sim.rt;
        assert!(!rt.gateway.is_strategy_stopped(&a));
        *rt.core_mut() = EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
        rt.scoped_stops = Default::default();
        load_strategy_stops(rt, true).unwrap();
        rt.restore.epoch = 2;
        capital::restore_workers(rt);
        assert!(!rt.gateway.is_strategy_stopped(&a));
        assert_eq!(gateway::load_revocations(&log).unwrap(), rows);
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

fn draining_before_stop() -> (Sim, StrategyId) {
    let (mut sim, _, _) = funded_desk();
    let a = StrategyId::new("A").unwrap();
    let row = desk_activation("A", "reviewed");
    let contract = row.get("contract").unwrap().clone();
    let terms = contract.get("definition").unwrap().clone().set("manual_exit", Json::object()
        .set("max_attempts", Json::int(2)).set("interval_ms", Json::int(100))
        .set("timeout_ms", Json::int(60000)));
    let contract = contract.set("config_digest", Json::str(Digest::of_json(&terms).hex()))
        .set("definition", terms);
    propose(&mut sim.rt, row.set("contract", contract));
    sim.ack();
    sim.rt.gateway.authorize_strategy("A");
    reduce(&mut sim);
    let rt = &mut sim.rt;
    rt.gateway.bind_capital_lease(&a, Digest::of(b"simulated lease"),
        rt.authority.contract_now_ns() + 30_000_000_000, None);
    let status = request("STATUS").set("contract", Json::str("reviewed"));
    let view = operator::dispatch(rt, &command(12, status)).unwrap();
    let close = revised("CLOSE_AND_STOP", &view).set("contract", Json::str("reviewed"));
    operator::dispatch(rt, &command(13, close)).unwrap();
    sim.ack();
    let rt = &mut sim.rt;
    assert!(operator::exit_requested(rt, &a));
    (sim, a)
}

#[test]
fn retired_exit_account_reason_cannot_supply_the_contract_end() {
    let (mut sim, a) = draining_before_stop();
    let rt = &mut sim.rt;
    let scope = rt.config.scope.clone();
    let reason = "approved wind-down reconciled";
    let halt = ControlCommand::new("control-client", "account-stop", rt.config.mode,
        scope.clone(), 0, None, ControlAction::Stop { scope: scope.clone(), reason: reason.into() }).unwrap();
    assert_eq!(stop_sending(rt, &halt, scope.as_str(), reason).bool_field("durable_ack"), Ok(true));
    sim.ack();
    let rt = &mut sim.rt;
    refresh_owner(rt, Product::Spot);
    assert!(rt.core().capital().confirmed_contract(&a).is_some());
    let view = operator::dispatch(rt, &command(15,
        request("STATUS").set("contract", Json::str("reviewed")))).unwrap();
    assert_eq!(view.bool_field("stopped"), Ok(true));
    assert_eq!(view.bool_field("stop_durable"), Ok(true));
    assert_eq!(view.bool_field("retirement_verified"), Ok(false));
}

#[test]
fn retired_exit_status_uses_only_durable_scoped_completion_across_reload() {
    let (mut sim, a) = draining_before_stop();
    let rt = &mut sim.rt;
    refresh_owner(rt, Product::Spot);
    operator::finish_if_clear(rt);
    assert!(rt.gateway.is_strategy_stopped(&a));
    let status = |rt: &mut Runtime| operator::dispatch(rt, &command(15,
        request("STATUS").set("contract", Json::str("reviewed")))).unwrap();
    assert_eq!(status(rt).bool_field("retirement_verified"), Ok(false));
    capital::maintenance(rt);
    sim.ack();
    let rt = &mut sim.rt;
    assert_ne!(rt.stop_durability, Some(true));
    for reload in [false, true] {
        if reload {
            let restored = EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
            *rt.core_mut() = restored;
            rt.scoped_stops = Default::default();
            load_strategy_stops(rt, true).unwrap();
        }
        refresh_owner(rt, Product::Spot);
        let view = status(rt);
        assert_eq!(view.bool_field("stop_durable"), Ok(true), "{view:?}");
        assert_eq!(view.bool_field("retirement_verified"), Ok(true), "{view:?}");
    }
    let key = rt.scoped_stops.commands.keys().next().unwrap().clone();
    rt.scoped_stops.unconfirmed.push(key);
    assert_eq!(status(rt).bool_field("retirement_verified"), Ok(false));
}

#[test]
fn retired_exit_expiry_before_final_observation_does_not_strand_the_successor() {
    for legacy_stop in [false, true] {
        let (mut sim, a) = draining_before_stop();
        let rt = &mut sim.rt;
        let mut replay = rt.core().clone();
        let expiry = rt.core().capital().contract(&a).unwrap().expires_at_ms;
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        assert!(rt.core_mut().observe_desk_expiry(&a, expiry, &logical, &mono).unwrap());
        rt.gateway.close_capital_lease(&a);
        flush_core_events(rt);
        replay.replay_events(&sim.ack_events()).unwrap();
        let rt = &mut sim.rt;
        assert_eq!(rt.core().semantic_digest(), replay.semantic_digest());
        *rt.core_mut() = EconomicCore::from_state_json(&replay.to_state_json()).unwrap();
        refresh_owner(rt, Product::Spot);
        assert!(operator::exit_requested(rt, &a));
        assert!(rt.protection.restart_matched(rt));
        assert_eq!(responsibility::view(rt, Some(&a), None).str_field("orders_state"), Ok("CLEAR"));
        operator::finish_if_clear(rt);
        assert!(rt.scoped_stops.commands.is_empty());
        assert!(!rt.gateway.is_strategy_stopped(&a));
        let next = successor(rt);
        if legacy_stop {
            // A previous Service could have issued an exact STOP here.
            assert_eq!(retry_scoped_stop(rt, "approved wind-down reconciled")
                .bool_field("durable_ack"), Ok(true));
            capital::maintenance(rt);
            assert_eq!(rt.core().seq(), replay.seq());
            rt.scoped_stops = Default::default();
            load_strategy_stops(rt, true).unwrap();
            let state = replay.semantic_snapshot();
            let mut book = state.get("book_authority_v2").unwrap().clone();
            let Json::Object(ref mut fields) = book else { unreachable!() };
            assert!(fields.remove("desk_expiries").is_some());
            let old = state.set("book_authority_v2", book.set("schema", Json::str("myrmeon-capital-state/4")));
            let digest = Digest::of_json(&old);
            *rt.core_mut() = EconomicCore::from_state_json(&old.set("digest", Json::str(digest.hex()))).unwrap();
            assert!(capital::simulate_owner_apply(rt, &next, true, None).is_err());
            assert!(rt.gateway.is_strategy_stopped(&a));
            *rt.core_mut() = replay;
        }
        let pre = capital::simulate_owner_apply(rt, &next, true, None).unwrap().unwrap();
        let review = Digest::parse_hex(pre.str_field("review_sha256").unwrap()).unwrap();
        assert!(capital::simulate_owner_apply(rt, &next, false, Some(review)).unwrap().is_none());
        assert_eq!(rt.gateway.is_strategy_stopped(&a), legacy_stop);
        rt.stopped = true;
        rt.send_control = "PARENT_STOP";
        sim.ack();
        let rt = &mut sim.rt;
        assert_eq!(rt.core().capital().confirmed_contract(&a).unwrap().generation, 2);
        assert!(!rt.gateway.is_strategy_stopped(&a));
        assert!(!rt.protection.reducing(&a));
        if legacy_stop {
            *rt.core_mut() = EconomicCore::from_state_json(&rt.core().to_state_json()).unwrap();
            rt.scoped_stops = Default::default();
            load_strategy_stops(rt, true).unwrap();
            rt.restore.epoch = 2;
            capital::restore_workers(rt);
            assert!(!rt.gateway.is_strategy_stopped(&a));
        }
        assert_eq!(rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn retired_exit_handoff_preserves_an_installed_manual_buy_until_first_write() {
    for interrupt in [false, true] {
        let (mut sim, _, grant) = desk_setup_product(Mode::LiveControlled, Product::PredictionClaim);
        let rt = &mut sim.rt;
        rt.config.opening_book = Some(OpeningBook::DeskTickets);
        rt.config.execution_risk = Some(Json::object()
            .set("manual_operator", Json::str("private-operator")).set("account_watch", Json::Bool(true)));
        rt.config.recovery = Some(Json::object());
        rt.gateway.shutdown();
        let (tx, writes) = mpsc::channel();
        rt.gateway = GatewayWriter::spawn(
            GatewayWriterConfig::new("sim", rt.config.mode, rt.config.account.clone(), "memory")
                .with_risk_domain(rt.risk_domain.clone())
                .with_authorized_strategies(["desk-tickets".to_owned(), "A".to_owned()]),
            Arc::new(Venue(tx, true)), rt.authority.clone(), Box::new(|_| {}));
        let first = desk_activation("A", "reviewed");
        let terms = Json::object().set("instrument", Json::str(CLAIM));
        let contract = first.get("contract").unwrap().clone()
            .set("config_digest", Json::str(Digest::of_json(&terms).hex())).set("definition", terms);
        for row in [grant, desk_allocation("80"), first.set("contract", contract)] {
            propose(&mut sim.rt, row);
            sim.ack();
        }
        ended(&mut sim);
        let rt = &mut sim.rt;
        refresh_owner(rt, Product::PredictionClaim);
        let a = StrategyId::new("A").unwrap();
        let desk = StrategyId::new("desk-tickets").unwrap();
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        let id = "sibling-buy";
        let request = Json::parse(r#"{"schema":"myrmeon-order-request/2","request_id":"sibling-buy",
            "account_scope":"synthetic","book":"personal","origin":"PERSONAL","authorization_generation":1,
            "policy_version":1,"wait_policy":"UNTIL_DEADLINE","order":{"venue":"polymarket",
            "product":"PREDICTION_CLAIM","instrument":"synthetic-outcome","side":"BUY","order_type":"GTC",
            "quantity_kind":"SHARES","quantity":"2","price":"0.5","fee_upper_bps":1000}}"#).unwrap()
            .set("deadline_ns", Json::str((logical.ticks_ns + 30_000_000_000).to_string()));
        let confirmation = Json::object().set("request_id", Json::str(id))
            .set("terms_sha256", Json::str(Digest::of_json(&request).hex()));
        rt.core_mut().submit_personal_request(&request, &confirmation, &logical, &mono).unwrap();
        let order = rt.core_mut().admit_personal_request(id, &desk, 1, Price::parse("0.5").unwrap(),
            &BTreeMap::new(), &logical, &mono).unwrap().unwrap();
        personal_gateway::enqueue(rt, id, order.clone(), None).unwrap();
        let fence = rt.gateway.review_fence(&order, gateway::PlacementSource::Personal {
            retained: false, request: Arc::from(id),
        });
        let current = |rt: &Runtime| rt.gateway.personal_proof_epoch(&rt.config.account, &order, &fence);
        let original = current(rt).unwrap();
        let ledger = rt.core().ledger().to_state_json();
        let next = successor(rt);
        let pre = capital::simulate_owner_apply(rt, &next, true, None).unwrap().unwrap();
        let review = Digest::parse_hex(pre.str_field("review_sha256").unwrap()).unwrap();
        assert_eq!(current(rt), Some(original));
        assert!(capital::simulate_owner_apply(rt, &next, false, Some(review)).unwrap().is_none());
        assert_eq!(current(rt), Some(original));
        assert_eq!(rt.core().ledger().to_state_json(), ledger);
        assert!(!rt.gateway.capital_lease_active(&a));
        assert!(rt.gateway.is_strategy_stopped(&a));
        assert!(writes.try_recv().is_err());
        // The activation and the already installed manual buy share one
        // Journal batch. Do not launch A's child in this synthetic fixture.
        rt.durable_fences.insert(a.clone(), "TEST_WORKER_OFFLINE");
        if interrupt { rt.gateway.stop(); }
        sim.ack();
        let rt = &mut sim.rt;
        assert_eq!(rt.core().capital().confirmed_contract(&a).unwrap().generation, 2);
        assert!(!personal_gateway::drain_pending(rt));
        if !interrupt {
            assert_eq!(current(rt), Some(original));
            assert_eq!(writes.recv_timeout(Duration::from_secs(3)).unwrap(), "simulated-placement");
            assert_eq!(rt.core().ledger().to_state_json(), ledger);
            personal_gateway::release_confirmed(rt);
        }
        rt.gateway.shutdown();
        assert!(writes.try_recv().is_err());
        assert_eq!(rt.gateway.attempted_count(), if interrupt { 0 } else { 1 });
    }
}
