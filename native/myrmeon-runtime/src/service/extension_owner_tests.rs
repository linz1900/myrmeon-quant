//! Exercise the verified operator boundary without a network, worker or venue.
use super::*;
use myrmeon_core::capital::{CapitalCommand, GrantExtension};

const PRIVATE: &str = "private-operator";

fn setup() -> (Sim, EconomicCore, Vec<DomainEvent>) {
    desk(Mode::LiveControlled)
}

pub(super) fn configured_desk(mode: Mode) -> (Sim, EconomicCore, Json) {
    let (mut sim, opening, grant) = desk_setup(mode);
    let config = &mut sim.rt.config;
    config.execution_risk = Some(
        Json::object()
            .set("manual_operator", Json::str(PRIVATE))
            .set("account_watch", Json::Bool(true)),
    );
    config.recovery = Some(Json::object());
    if mode == Mode::Live {
        config.live_config_digest = Some(Digest::of(b"synthetic service"));
        config.live_opening_digest = Some(Digest::of(b"synthetic opening"));
    } else {
        config.capital_fixture = Some((binding(), sim._scratch.0.clone()));
    }
    config.binance.as_mut().unwrap().credential = crate::credentials::Reference::parse(
        &Json::object()
            .set("credential_ref", Json::str("synthetic"))
            .set("credential_revision", Json::int(1)),
    )
    .unwrap();
    config.opening_book = config.desktop_opening();
    (sim, opening, grant)
}

fn desk(mode: Mode) -> (Sim, EconomicCore, Vec<DomainEvent>) {
    let (mut sim, opening, grant) = configured_desk(mode);
    let mut log = Vec::new();
    for generation in 1..=3 {
        propose(
            &mut sim.rt,
            grant
                .clone()
                .set("command_id", Json::str(format!("authorize-{generation}")))
                .set("grant_generation", Json::int(generation)),
        );
        log.extend(sim.ack_events());
    }
    for owner in ["A", "B"] {
        propose(
            &mut sim.rt,
            desk_allocation("50")
                .set("command_id", Json::str(format!("fund-{owner}")))
                .set("grant_generation", Json::int(3))
                .set("strategy_id", Json::str(owner))
                .set("allocation_id", Json::str(owner)),
        );
        log.extend(sim.ack_events());
        let activation = desk_activation(owner, &format!("contract-{owner}"));
        let activation = if mode == Mode::Live {
            let definition = Json::object()
                .set("instrument", Json::str(&sim.rt.config.instrument))
                .set(
                    "manifest",
                    myrmeon_core::strategy::StrategyManifest::with_defaults(owner)
                        .unwrap()
                        .to_json(),
                )
                .set("program", Json::object())
                .set(
                    "desk_limits_v2",
                    Json::object().set("max_order", Json::str("10")),
                );
            let contract = activation
                .get("contract")
                .unwrap()
                .clone()
                .set(
                    "config_digest",
                    Json::str(Digest::of_json(&definition).hex()),
                )
                .set("definition", definition);
            activation.set("contract", contract)
        } else {
            activation
        };
        propose(
            &mut sim.rt,
            activation
                .set("command_id", Json::str(format!("start-{owner}")))
                .set("grant_generation", Json::int(3)),
        );
        log.extend(sim.ack_events());
    }
    observe(&mut sim.rt, "10000", Cash::ZERO);
    await_match(&mut sim.rt);
    (sim, opening, log)
}

fn binding() -> Digest {
    Digest::of(b"test credential revision")
}

fn status() -> Json {
    cmd("STATUS").set("grant_generation", Json::int(3))
}

fn review(rt: &Runtime, id: &str, extra_ms: i64) -> Json {
    let query = status().set("review_command_id", Json::str(id));
    let response = capital::query(rt, PRIVATE, &query, None);
    assert_eq!(response.str_field("available_command_id"), Ok(id));
    let grant = response.get("capital").unwrap().get("grant").unwrap();
    let Json::Object(mut evidence) = response
        .get("grant_extension_review")
        .expect("eligible grant")
        .clone()
    else {
        panic!()
    };
    assert_eq!(
        evidence.remove("grant_sha256"),
        Some(Json::str(Digest::of_json(grant).hex()))
    );
    let row = Json::Object(evidence)
        .set("action", Json::str("EXTEND_GRANT"))
        .set("command_id", Json::str(id))
        .set(
            "expires_at_ms",
            Json::int(grant.int_field("expires_at_ms").unwrap() + extra_ms),
        );
    assert!(CapitalCommand::from_json(&row).is_err());
    assert_eq!(GrantExtension::from_json(&row).unwrap().to_json(), row);
    row
}

fn lookup(rt: &Runtime, row: &Json) -> Json {
    let query = status().set("desktop_commands", Json::array(vec![row.clone()]));
    capital::query(rt, PRIVATE, &query, None)
}

#[test]
fn g1_owner_two_active_contracts_survive_a_fill_consent_ack_and_retry() {
    let (mut sim, mut replay, mut log) = setup();
    let first = review(&sim.rt, "extend", 1);
    let competing = review(&sim.rt, "competing", 86_400_000);
    let revision = sim.rt.core().financial_revision();
    log.extend(fill_b(&mut sim, 0, Side::Buy, "601"));
    log.extend(fill_b(&mut sim, 1, Side::Sell, "602"));
    observe(&mut sim.rt, "10000", Cash::ZERO);
    await_match(&mut sim.rt);
    assert!(sim.rt.core().financial_revision() > revision);
    assert_eq!(review(&sim.rt, "extend", 1), first);
    let mut row = first;
    for n in 0..2 {
        if n == 1 {
            assert!(capital::extension::simulate(&mut sim.rt, &competing, binding()).is_err());
            row = review(&sim.rt, "next", 86_400_000);
        }
        let rt = &mut sim.rt;
        let before = rt.core().capital().to_json();
        let previous = rt.core().financial_revision();
        assert!(lookup(rt, &row)
            .get("receipts")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        assert!(capital::extension::simulate(rt, &row, binding())
            .unwrap()
            .is_none());
        assert_eq!(
            rt.core().capital().confirmed_grant().unwrap().expires_at_ms.unwrap() as i64,
            row.int_field("previous_expires_at_ms").unwrap()
        );
        let pending = capital::extension::simulate(rt, &row, binding())
            .unwrap()
            .unwrap();
        assert_eq!(pending.str_field("status"), Ok("AWAITING_JOURNAL"));
        assert_eq!(
            lookup(rt, &row).get("receipts"),
            Some(&Json::array(vec![pending.clone()]))
        );
        assert!(capital::query(rt, PRIVATE, &status(), None)
            .get("grant_extension_review")
            .is_none());
        let events = sim.ack_events();
        assert_eq!(events.len(), 1);
        log.extend(events);
        assert_eq!(
            lookup(&sim.rt, &row).get("receipts"),
            Some(&Json::array(vec![pending.clone()]))
        );
        assert_eq!(
            sim.rt
                .core()
                .capital()
                .confirmed_grant()
                .unwrap()
                .expires_at_ms.unwrap() as i64,
            row.int_field("previous_expires_at_ms").unwrap()
        );
        let proof = sim.ack_events();
        assert_eq!(proof.len(), 1);
        assert_eq!(
            proof[0].payload.str_field("schema"),
            Ok("myrmeon-grant-extension-confirmed/1")
        );
        log.extend(proof);
        let rt = &mut sim.rt;
        let receipt = capital::extension::simulate(rt, &row, binding())
            .unwrap()
            .unwrap();
        assert_eq!(receipt.str_field("status"), Ok("DURABLE"));
        assert_eq!(receipt.get("receipt"), pending.get("receipt"));
        assert_eq!(
            lookup(rt, &row).get("receipts"),
            Some(&Json::array(vec![receipt]))
        );
        assert_eq!(rt.core().financial_revision(), previous + 1);
        let after = rt.core().capital().to_json();
        for field in ["contracts", "allocations"] {
            assert!(before.get(field).is_some());
            assert_eq!(before.get(field), after.get(field));
        }
        let grant = rt.core().capital().confirmed_grant().unwrap();
        assert_eq!(grant.generation, 3);
        assert_eq!(
            grant.expires_at_ms.unwrap() as i64,
            row.int_field("expires_at_ms").unwrap()
        );
        assert!(sim.wire.try_recv().is_err());
        observe(rt, "10000", Cash::ZERO);
        await_match(rt);
    }
    replay.replay_events(&log).unwrap();
    assert_eq!(sim.rt.core().semantic_digest(), replay.semantic_digest());
    assert_eq!(sim.rt.gateway.attempted_count(), 0);
}

#[test]
fn g1_owner_never_posts_mismatched_or_stopped_consent() {
    let (mut sim, _, _) = setup();
    let rt = &mut sim.rt;
    let row = review(rt, "extend", 1);
    let other = Digest::of(b"unrelated binding");
    assert!(capital::query(rt, "other", &status(), None)
        .get("grant_extension_review")
        .is_none());
    assert!(capital::extension::simulate(rt, &row, other).is_err());
    for bad in [
        row.clone().set("grant_generation", Json::int(1)),
        row.clone().set("principal", Json::str(PRIVATE)),
        row.clone()
            .set("reviewed_grant_digest", Json::str(other.hex())),
        row.clone().set("auth_generation", Json::int(7)),
    ] {
        assert!(capital::extension::simulate(rt, &bad, binding()).is_err());
    }
    assert!(capital::extension::simulate(rt, &row, binding())
        .unwrap()
        .is_none());
    sim.ack();
    assert!(sim.rt.core().pending_capital_receipt().is_some());
    sim.ack();
    let rt = &mut sim.rt;
    let bad = row.clone().set(
        "expires_at_ms",
        Json::int(row.int_field("expires_at_ms").unwrap() + 1),
    );
    assert_eq!(lookup(rt, &bad).str_field("reason"), Ok("COMMAND_MISMATCH"));
    assert!(capital::extension::simulate(rt, &bad, binding()).is_err());
    observe(rt, "10000", Cash::ZERO);
    await_match(rt);
    let next = review(rt, "next", 1);
    let _ = shutdown_stop(rt, "stop", "emergency");
    assert!(capital::extension::simulate(rt, &next, binding()).is_err());
    assert!(capital::query(rt, PRIVATE, &status(), None)
        .get("grant_extension_review")
        .is_none());
    assert_eq!(
        capital::extension::simulate(rt, &row, binding())
            .unwrap()
            .unwrap()
            .str_field("status"),
        Ok("DURABLE")
    );
    assert!(rt.stopped && rt.gateway.is_stopped());
    assert!(rt.core().capital().receipt("next").is_none());
}

// Compare the real owner projection and the production Python serializer.
#[test]
fn g1_owner_bridge_command_and_original_receipt_agree() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Some(python) = std::env::var_os("MYRMEON_TEST_PYTHON") else {
        eprintln!("SKIP g1_owner_bridge requires MYRMEON_TEST_PYTHON");
        return;
    };
    let run = |data: Json| {
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/extension_review.py");
        let mut bridge = Command::new(&python)
            .args(["-I", "-B", "-X", "utf8"])
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        bridge
            .stdin
            .take()
            .unwrap()
            .write_all(&data.canonical_bytes())
            .unwrap();
        let reply = bridge.wait_with_output().unwrap();
        assert!(
            reply.status.success(),
            "{}",
            String::from_utf8_lossy(&reply.stderr)
        );
        Json::parse(std::str::from_utf8(&reply.stdout).unwrap().trim()).unwrap()
    };
    // The owner runs only in process. Mode selects the private binding checks.
    let (mut sim, _, _) = desk(Mode::Live);
    let before = capital::query(&sim.rt, PRIVATE, &status(), None);
    let request = run(Json::object().set("before", before.clone()));
    assert_eq!(request, review(&sim.rt, "desk-extension", 60_000));
    assert!(
        capital::extension::simulate(&mut sim.rt, &request, binding())
            .unwrap()
            .is_none()
    );
    sim.ack();
    assert!(sim.rt.core().pending_capital_receipt().is_some());
    sim.ack();
    let reply = lookup(&sim.rt, &request);
    let after = capital::query(&sim.rt, PRIVATE, &status(), None);
    assert_eq!(
        run(Json::object()
            .set("before", before)
            .set("reply", reply)
            .set("after", after)),
        request
    );
}
