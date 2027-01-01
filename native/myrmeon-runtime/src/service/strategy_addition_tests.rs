//! Authenticated owner-loop simulation. No network, credential store or child process.
use super::*;

fn activation(rt: &Runtime, name: &str, add: bool) -> Json {
    let mut terms = Json::object()
        .set("instrument", Json::str(&rt.config.instrument))
        .set(
            "manifest",
            myrmeon_core::strategy::StrategyManifest::with_defaults(name)
                .unwrap()
                .to_json(),
        )
        .set("program", Json::object())
        .set(
            "desk_limits_v2",
            Json::object().set("max_order", Json::str("10")),
        )
        .set("shared_quote_v1", Json::str("ACCOUNT_FREE"))
        .set("account_task_v1", Json::str("desktop"));
    if add {
        let grant = rt.core().capital().confirmed_grant().unwrap().to_json();
        terms = terms.set(
            "add_strategy_v1",
            Json::object()
                .set("grant_sha256", Json::str(Digest::of_json(&grant).hex()))
                .set("task_id", Json::str("desktop"))
                .set("strategy_id", Json::str(name)),
        );
    }
    let row = desk_activation(name, &format!("contract-{name}"));
    let contract = row
        .get("contract")
        .unwrap()
        .clone()
        .set("config_digest", Json::str(Digest::of_json(&terms).hex()))
        .set("definition", terms);
    row.set("command_id", Json::str(format!("activate-{name}")))
        .set("contract", contract)
}

fn setup(product: Product) -> (Sim, EconomicCore, Vec<DomainEvent>) {
    let (mut sim, opening, grant) = desk_setup_product(Mode::LiveControlled, product);
    let config = &mut sim.rt.config;
    config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str("private-operator"))
            .set("account_watch", Json::Bool(true)),
    );
    config.recovery = Some(Json::object());
    config.opening_book = Some(OpeningBook::DeskTickets);
    let source = grant.get("principal_source").unwrap().clone().set(
        "strategies_by_task",
        Json::object().set("desktop", Json::array(vec![Json::str("A")])),
    );
    propose(&mut sim.rt, grant.set("principal_source", source));
    let mut log = sim.ack_events();
    let a = activation(&sim.rt, "A", false);
    propose(&mut sim.rt, a);
    log.extend(sim.ack_events());
    refresh_owner(&mut sim.rt, product);
    capital::simulate_attached_worker(&mut sim.rt, StrategyId::new("A").unwrap(), 42);
    (sim, opening, log)
}

fn review(rt: &mut Runtime, request: &Json) -> Digest {
    let preview = capital::simulate_owner_apply(rt, request, true, None)
        .unwrap()
        .unwrap();
    assert_eq!(preview.str_field("status"), Ok("PREFLIGHTED"));
    Digest::parse_hex(preview.str_field("review_sha256").unwrap()).unwrap()
}

#[test]
fn strategy_addition_keeps_a_lease_and_never_starts_b_across_stop_or_revoke() {
    for product in [Product::Spot, Product::PredictionClaim] {
        for revoke in [false, true] {
            let (mut sim, mut replay, mut log) = setup(product);
            let a = StrategyId::new("A").unwrap();
            let b = StrategyId::new("B").unwrap();
            let before = sim.rt.core().capital().confirmed_grant().unwrap().clone();
            let unreviewed = activation(&sim.rt, "B", false);
            assert!(capital::simulate_owner_apply(&mut sim.rt, &unreviewed, true, None).is_err());
            let request = activation(&sim.rt, "B", true);
            let stale = review(&mut sim.rt, &request);
            let current = review(&mut sim.rt, &request);
            assert!(
                capital::simulate_owner_apply(&mut sim.rt, &request, false, Some(stale)).is_err()
            );
            assert!(capital::simulate_owner_apply(&mut sim.rt, &request, false, None).is_err());
            assert_eq!(sim.rt.core().capital().confirmed_grant(), Some(&before));
            assert!(sim.rt.core().capital().allocation("B").is_none());
            assert!(sim.rt.gateway.capital_lease_active(&a));
            let launches = capital::WORKER_LAUNCH_ATTEMPTS.get();
            assert!(
                capital::simulate_owner_apply(&mut sim.rt, &request, false, Some(current))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(sim.rt.core().capital().confirmed_grant(), Some(&before));
            assert!(sim.rt.gateway.capital_lease_active(&a));
            assert!(!sim.rt.gateway.capital_lease_active(&b));
            assert_eq!(
                capital::simulate_redelivery(&mut sim.rt, &request)
                    .unwrap()
                    .unwrap()
                    .str_field("status"),
                Ok("AWAITING_JOURNAL")
            );
            if revoke {
                assert!(capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE"))
                    .unwrap()
                    .is_none());
                assert!(!sim.rt.gateway.capital_lease_active(&a));
            } else {
                sim.rt.stopped = true;
                sim.rt.send_control = "PARENT_STOP";
            }
            log.extend(sim.ack_events());
            if revoke {
                log.extend(sim.ack_events());
            }
            assert_eq!(sim.rt.core().capital().grant().unwrap().revoked, revoke);
            assert_eq!(
                sim.rt.core().capital().confirmed_contract(&b).is_none(),
                revoke
            );
            assert_eq!(sim.rt.core().capital().allocations().count(), 2);
            let receipt = capital::simulate_redelivery(&mut sim.rt, &request)
                .unwrap()
                .unwrap();
            assert_eq!(receipt.str_field("status"), Ok("DURABLE"));
            assert_eq!(capital::WORKER_LAUNCH_ATTEMPTS.get(), launches);
            assert!(!sim.rt.gateway.capital_lease_active(&b));
            assert_eq!(sim.rt.gateway.attempted_count(), 0);
            assert!(sim.wire.try_recv().is_err());
            replay.replay_events(&log).unwrap();
            assert_eq!(replay.capital(), sim.rt.core().capital());
        }
    }
}

#[test]
fn strategy_addition_owner_restart_drops_preflight_and_revoke_wins_before_commit() {
    let (mut sim, mut replay, log) = setup(Product::Spot);
    let request = activation(&sim.rt, "B", true);
    let stale = review(&mut sim.rt, &request);
    let before = sim.rt.core().capital().confirmed_grant().unwrap().clone();
    replay.replay_events(&log).unwrap();
    // Simulate loss of the owner and its ephemeral challenges, retaining the
    // authenticated journal prefix. No grant-only transition can be replayed.
    *sim.rt.core_mut() = replay;
    sim.rt
        .gateway
        .close_capital_lease(&StrategyId::new("A").unwrap());
    sim.rt.capital_owner = Some(capital::Owner::new(
        String::new(),
        mpsc::channel().0,
        true,
        None,
        Some(before.credential_binding),
        None,
    ));
    refresh_owner(&mut sim.rt, Product::Spot);
    assert!(capital::simulate_owner_apply(&mut sim.rt, &request, false, Some(stale)).is_err());
    assert_eq!(sim.rt.core().capital().confirmed_grant(), Some(&before));
    assert!(sim.rt.core().capital().allocation("B").is_none());
    let fresh = review(&mut sim.rt, &request);
    assert!(capital::simulate_redelivery(&mut sim.rt, &cmd("REVOKE"))
        .unwrap()
        .is_none());
    sim.ack();
    assert!(capital::simulate_owner_apply(&mut sim.rt, &request, false, Some(fresh)).is_err());
    assert!(sim.rt.core().capital().grant().unwrap().revoked);
    assert!(sim.rt.core().capital().allocation("B").is_none());
    assert!(sim.wire.try_recv().is_err());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}
