//! Controlled in-memory owner, real digests and Journal events. No venue client.
use super::extension_owner_tests::configured_desk;
use super::*;

const PRIVATE: &str = "private-operator";

fn off() -> Json {
    Json::object().set("mode", Json::str("OFF"))
}

#[test]
fn g6_private_owner_binds_switches_and_account_charge_to_the_draw() {
    for (principal_off, term_off) in [(true, false), (false, true), (true, true)] {
        let (mut sim, _, mut grant) = configured_desk(Mode::LiveControlled);
        if principal_off {
            grant = grant.set("principal_limit", off());
        }
        if term_off {
            grant = grant.set("expires_at_ms", off());
        }
        refresh_owner(&mut sim.rt, Product::Spot);
        assert!(
            capital::simulate_redelivery(&mut sim.rt, &grant)
                .unwrap()
                .is_none()
        );
        assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
        sim.ack();
        refresh_owner(&mut sim.rt, Product::Spot);
        let reply = capital::query(&sim.rt, PRIVATE, &cmd("STATUS"), None);
        let projection = reply.get("capital").unwrap();
        assert_eq!(projection.str_field("projection"), Ok("DURABLE"));
        assert_eq!(
            projection.get("remaining_principal"),
            grant.get("principal_limit")
        );
        assert_eq!(projection.str_field("allocated_principal"), Ok("0"));
        assert_eq!(
            projection.get("grant").unwrap().get("expires_at_ms"),
            grant.get("expires_at_ms")
        );
        assert_eq!(reply.get("grant_extension_review").is_none(), term_off);
        let balance = projection.get("source_balance").unwrap();
        assert_eq!(balance.bool_field("funding_evidence_ready"), Ok(true));
        assert_eq!(balance.str_field("free"), Ok("5000"));
        let binding = sim.rt.capital_owner.take();
        sim.rt.capital_owner = Some(capital::Owner::new(
            String::new(),
            mpsc::channel().0,
            true,
            None,
            Some(Digest::of(b"stale owner")),
            None,
        ));
        let stale = capital::query(&sim.rt, PRIVATE, &cmd("STATUS"), None);
        assert_eq!(
            stale
                .get("capital")
                .unwrap()
                .get("source_balance")
                .unwrap()
                .bool_field("funding_evidence_ready"),
            Ok(false)
        );
        assert!(capital::simulate_redelivery(&mut sim.rt, &grant).is_err());
        sim.rt.capital_owner = binding;
        let next = grant
            .clone()
            .set("grant_generation", Json::int(2))
            .set("command_id", Json::str("changed"))
            .set(
                "principal_limit",
                if principal_off {
                    Json::str("100")
                } else {
                    off()
                },
            );
        assert!(capital::simulate_redelivery(&mut sim.rt, &next).is_err());
        let draw = desk_allocation("80");
        let mut plan = Json::parse(
            r#"{"operation":"ALLOCATE","principal":"private-operator",
            "credential_revision":1,"task_id":"desktop","strategy_id":"A","allocation":null,
            "task_remaining":"100","task_committed":null}"#,
        )
        .unwrap()
        .set(
            "service_sha256",
            grant.get("credential_binding").unwrap().clone(),
        )
        .set("grant", projection.get("grant").unwrap().clone())
        .set("source_balance", balance.clone())
        .set(
            "remaining_principal",
            projection.get("remaining_principal").unwrap().clone(),
        )
        .set("request", draw.clone());
        if principal_off {
            // A signature over an otherwise exact plan missing the account charge is stale.
            assert!(
                capital::simulate_owner_apply(
                    &mut sim.rt,
                    &draw,
                    false,
                    Some(Digest::of_json(&plan))
                )
                .is_err()
            );
            plan = plan.set("allocated_principal", Json::str("0"));
        }
        assert!(
            capital::simulate_owner_apply(&mut sim.rt, &draw, false, Some(Digest::of_json(&plan)))
                .unwrap()
                .is_none()
        );
        sim.ack();
        refresh_owner(&mut sim.rt, Product::Spot);
        let add = cmd("ADD_PRINCIPAL")
            .set("allocation_id", Json::str("A"))
            .set("amount", Json::str("21"));
        assert!(capital::simulate_verified(&mut sim.rt, &add, Some(&add)).is_err());
        let after = capital::query(&sim.rt, PRIVATE, &cmd("STATUS"), None);
        let projection = after.get("capital").unwrap();
        assert_eq!(projection.str_field("allocated_principal"), Ok("80"));
        assert_eq!(
            projection.get("source_balance").unwrap().str_field("free"),
            Ok("4920")
        );
        let remaining = if principal_off {
            off()
        } else {
            Json::str("20")
        };
        assert_eq!(projection.get("remaining_principal"), Some(&remaining));
        let _ = shutdown_stop(&mut sim.rt, "stop", "emergency");
        let allowed_amount = add.set("amount", Json::str("1"));
        assert!(
            capital::simulate_verified(&mut sim.rt, &allowed_amount, Some(&allowed_amount))
                .is_err()
        );
        assert!(sim.rt.stopped && sim.rt.gateway.is_stopped());
        assert_eq!(sim.rt.gateway.attempted_count(), 0);
    }
}

#[test]
fn g6_open_term_still_closes_contract_once_and_replays_without_renewal() {
    let (mut sim, mut replay, grant) = configured_desk(Mode::LiveControlled);
    propose(
        &mut sim.rt,
        grant
            .set("principal_limit", off())
            .set("expires_at_ms", off()),
    );
    let mut log = sim.ack_events();
    propose(&mut sim.rt, desk_allocation("80"));
    log.extend(sim.ack_events());
    let activation = reviewed_desk_activation(&sim.rt);
    propose(&mut sim.rt, activation);
    log.extend(sim.ack_events());
    let id = StrategyId::new("A").unwrap();
    let expiry = sim
        .rt
        .core()
        .capital()
        .confirmed_contract(&id)
        .unwrap()
        .expires_at_ms;
    assert_eq!(sim.rt.core().grant_expiry_deadline_ms(), None);
    capital::simulate_worker_row(&mut sim.rt, id.clone());
    capital::retire_expired_desk_workers(&mut sim.rt, expiry - 1);
    assert_eq!(capital::worker_status(&sim.rt).as_array().unwrap().len(), 1);
    capital::retire_expired_desk_workers(&mut sim.rt, expiry);
    assert_eq!(capital::worker_status(&sim.rt), Json::array(vec![]));
    assert_desk_projection(&sim.rt, "AWAITING_JOURNAL");
    let events = sim.ack_events();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload.str_field("schema"),
        Ok("myrmeon-desk-contract-expired/1")
    );
    log.extend(events);
    capital::retire_expired_desk_workers(&mut sim.rt, expiry + 1);
    assert!(sim.wire.try_recv().is_err());
    replay.replay_events(&log).unwrap();
    let restart = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    for core in [sim.rt.core(), &replay, &restart] {
        assert_eq!(core.semantic_digest(), sim.rt.core().semantic_digest());
        assert_eq!(core.grant_expiry_deadline_ms(), None);
        assert!(core.capital().active_contract(&id, expiry - 1).is_none());
        assert!(!core.capital().grant_expired());
        let grant = core.capital().confirmed_grant().unwrap();
        assert_eq!(grant.generation, 1);
        assert_eq!(grant.expires_at_ms, None);
        assert_eq!(grant.principal_limit, None);
        assert!(core.grant_extension_review(expiry).is_err());
    }
}

#[test]
fn g6_finite_extension_preserves_principal_off_and_cannot_undo_revocation() {
    let (mut sim, mut replay, grant) = configured_desk(Mode::LiveControlled);
    propose(&mut sim.rt, grant.set("principal_limit", off()));
    let mut log = sim.ack_events();
    refresh_owner(&mut sim.rt, Product::Spot);
    let core = sim.rt.core();
    let before = core.capital().confirmed_grant().unwrap();
    let binding = before.credential_binding;
    let mut extended = before.clone();
    *extended.expires_at_ms.as_mut().unwrap() += 60_000;
    let command = core
        .review_grant_extension(
            "extend",
            before,
            &extended,
            capital::contract_now_ms(&sim.rt),
        )
        .unwrap()
        .unwrap()
        .to_json();
    assert!(
        capital::extension::simulate(&mut sim.rt, &command, binding)
            .unwrap()
            .is_none()
    );
    log.extend(sim.ack_events());
    assert!(sim.rt.core().pending_capital_receipt().is_some());
    log.extend(sim.ack_events());
    assert_eq!(sim.rt.core().capital().confirmed_grant(), Some(&extended));
    let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    assert_eq!(restored.capital().confirmed_grant(), Some(&extended));
    assert!(
        capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE"))
            .unwrap()
            .is_none()
    );
    log.extend(sim.ack_events());
    let receipt = capital::extension::simulate(&mut sim.rt, &command, binding)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.str_field("status"), Ok("DURABLE"));
    replay.replay_events(&log).unwrap();
    let restored = EconomicCore::from_state_json(&sim.rt.core().to_state_json()).unwrap();
    for core in [&replay, &restored, sim.rt.core()] {
        assert_eq!(core.semantic_digest(), sim.rt.core().semantic_digest());
        assert!(core.capital().confirmed_grant().is_none());
        let grant = core.capital().grant().unwrap();
        assert!(grant.revoked);
        assert_eq!(grant.generation, 1);
        assert_eq!(grant.principal_limit, None);
        assert_eq!(grant.expires_at_ms, extended.expires_at_ms);
    }
    assert!(sim.wire.try_recv().is_err());
}
