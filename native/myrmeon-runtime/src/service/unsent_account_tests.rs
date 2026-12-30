// Exercise the real personal request, Core release, collector reconciliation,
// account match and explicit resume control. No external adapter is opened.
use super::*;

fn sealed_prefix() -> Sim {
    let mut sim = spot_personal_fixture();
    let rt = &mut sim.rt;
    let root = &sim._scratch.0;
    rt.config.ready_file = root.join("ready.json");
    rt.config.recovery = Some(
        Json::object()
            .set("venue_tape", Json::str(root.join("tape").to_str().unwrap()))
            .set(
                "account_witness",
                Json::str(root.join("account").to_str().unwrap()),
            ),
    );
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let msg = t08_message(rt, logical.ticks_ns + 60_000_000_000, "SUBMIT");
    let terms = msg
        .get("request")
        .unwrap()
        .get("terms")
        .unwrap()
        .clone()
        .set("wait_policy", Json::str("NO_WAIT"));
    let id = terms.str_field("request_id").unwrap();
    let proof = Json::object()
        .set("request_id", Json::str(id))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    let owner = strategy_of(&rt.config);
    rt.core_mut()
        .submit_personal_request(&terms, &proof, &logical, &mono)
        .unwrap();
    let order = rt
        .core_mut()
        .admit_personal_request(
            id,
            &owner,
            1,
            Price::parse("100").unwrap(),
            &BTreeMap::new(),
            &logical,
            &mono,
        )
        .unwrap()
        .unwrap();
    assert!(order.reserved_cash.is_positive());
    rt.gateway.seal_order(order.logical_order_id);
    rt.core_mut()
        .install_local_not_sent(
            &order.logical_order_id,
            myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff,
            &proof,
            &logical,
            &mono,
        )
        .unwrap();
    rt.observe_scoped_responsibility(order.logical_order_id);
    flush_core_events(rt);
    v06_ack_all(&mut sim);
    let rt = &mut sim.rt;
    assert_eq!(
        rt.core().personal_request(id).unwrap().str_field("write"),
        Ok("PROVEN_NOT_SENT")
    );
    assert_eq!(
        rt.core()
            .ledger()
            .allocated_reserved(&rt.core().config().quote)
            .unwrap(),
        Cash::ZERO
    );
    assert_eq!(rt.journal.durable_prefix(), rt.core().seq());
    assert!(rt.core().seq() > 0);
    rt.gateway.stop();
    rt.stopped = true;
    rt.send_control = "AWAITING_SEND_GRANT";
    rt.economic_restore_complete = false;
    sim
}

#[test]
fn unsent_review_explicit_request_uses_cold_report_even_after_a_resource_match() {
    for case in [
        "clean",
        "external",
        "conflict",
        "incomplete",
        "late-tape",
        "late-journal",
        "late-account",
        "pending-report",
        "rejected-input",
    ] {
        let mut sim = sealed_prefix();
        let mut report = recovery::NativeRecoveryReport {
            order_coverage_complete: case != "incomplete",
            ..Default::default()
        };
        match case {
            "external" => report
                .issues
                .push("EXTERNAL_SPOT_OBLIGATION_UNRESOLVED".into()),
            "conflict" => report.issues.push("SPOT_HISTORY_IDENTITY_CONFLICT".into()),
            _ => {}
        }
        let rt = &mut sim.rt;
        let original = rt.core().seq();
        let before = rt.core().ledger().to_state_json();
        let outcome = recovery::native_outcome(rt.core_mut(), report, 2);
        assert!(!outcome.restore_complete);
        assert_eq!(outcome.durable_prefix, original);
        rt.restore = RestoreState {
            epoch: 2,
            durable_prefix: original,
            durable_digest: Some(outcome.durable_digest.hex()),
            reason: outcome.reason,
            diagnostics: Some(outcome.diagnostics),
            ..Default::default()
        };
        observe(rt, "10000", Cash::ZERO);
        await_match(rt);
        let path = match case {
            "late-tape" => Some("tape"),
            "late-journal" => Some("tape.market-journal"),
            "late-account" => Some("account"),
            _ => None,
        };
        if let Some(name) = path {
            std::fs::write(sim._scratch.0.join(name), b"late").unwrap();
        }
        match case {
            "pending-report" => assert!(rt.shutdown.delivery.reports(vec![1], |_| true)),
            "rejected-input" => rt.shutdown.delivery.reject(),
            _ => {}
        }
        let msg = command(
            2,
            request("RESUME_ACCOUNT")
                .set("request_id", Json::str("review-2"))
                .set("epoch", Json::int(2))
                .set("risk_domain", Json::str(&rt.config.risk_domain)),
        );
        let call = |rt: &mut Runtime| {
            personal::dispatch(rt, &msg)
                .unwrap()
                .str_field("state")
                .unwrap()
                .to_owned()
        };
        let result = call(rt);
        let expected = match case {
            "clean" => "READY",
            "pending-report" | "rejected-input" => "WAITING_FOR_ACCOUNT_AND_JOURNAL",
            _ => "VENUE_RECONCILIATION_REQUIRED",
        };
        assert_eq!(result, expected, "{case} {:?}", rt.restore.diagnostics);
        assert_eq!(rt.stopped, case != "clean", "{case}");
        assert_eq!(rt.gateway.is_stopped(), rt.stopped);
        assert_eq!(rt.economic_restore_complete, !rt.stopped);
        if case == "pending-report" {
            rt.shutdown.applied_report(true);
            assert_eq!(call(rt), "READY");
            assert!(!rt.gateway.is_stopped());
        } else if rt.stopped {
            assert_eq!(call(rt), expected);
            assert!(rt.gateway.is_stopped());
        }
        assert_eq!(rt.core().seq(), original);
        assert_eq!(rt.core().ledger().to_state_json(), before);
        assert_eq!(rt.gateway.attempted_count(), 0);
        eprintln!("unsent review {case} {result}, unchanged prefix {original}, zero attempts");
    }
}
