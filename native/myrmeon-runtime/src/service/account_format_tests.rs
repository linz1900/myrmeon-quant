// Synthetic single-writer simulation, without a gateway or a venue.
#[test]
fn account_format_manual_risk_neutral_transfers_survive_replay_and_checkpoint() {
    let (mut sim, opening, mut log) = funded_desk();
    let manual = "strategy:desk-tickets";
    sim.rt.config.execution_risk = Some(Json::object().set("policies", Json::array(vec![
        Json::object().set("scope", Json::str(manual)).set("daily_loss", Json::str("1")),
        Json::object().set("scope", Json::str("account")).set("daily_loss", Json::str("1")),
    ])));
    install_desk_bid(&mut sim.rt);
    protection::init(&mut sim.rt, None).unwrap();
    settle_protected_desk(&mut sim, &mut log);
    let check = |rt: &mut Runtime, expected: &str| {
        for (scope, flow) in [(manual, expected), ("account", "0")] {
            let status = protected_desk_status(rt, scope);
            let policy = status.get("policy").unwrap();
            assert_eq!(policy.bool_field("loss_latched"), Ok(false));
            assert_eq!(policy.get("state").unwrap().str_field("flow"), Ok(flow));
            let mark = policy.get("valuation").unwrap();
            assert_eq!(mark.str_field("net_daily_loss"), Ok("0"));
            assert_eq!(mark.str_field("unit_nav"), Ok("1"));
        }
    };
    check(&mut sim.rt, "-80");
    propose(&mut sim.rt, cmd("ADD_PRINCIPAL").set("allocation_id", Json::str("A")).set("amount", Json::str("20")));
    settle_protected_desk(&mut sim, &mut log);
    check(&mut sim.rt, "-100");
    let checkpoint = sim.rt.core().compact_recovery_image().unwrap();
    let cut = log.len();
    propose(&mut sim.rt, desk_exit_request(false, "100", "0"));
    settle_protected_desk(&mut sim, &mut log);
    check(&mut sim.rt, "0");
    let mut replay = replay_protected_desk(&sim, &opening, &log);
    check(&mut replay.rt, "0");
    let mut tail = EconomicCore::from_recovery_image(checkpoint).unwrap();
    tail.replay_events(&log[cut..]).unwrap();
    assert_eq!(tail.semantic_digest(), sim.rt.core().semantic_digest());
    let mut restored = restart_protected_desk(&sim, &tail, log.last().unwrap());
    check(&mut restored.rt, "0");
}
