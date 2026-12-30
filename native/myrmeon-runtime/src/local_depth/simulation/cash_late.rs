//! Actual delayed sibling fee, separate from a dispute over the retained fill.
//! Preserve native reports and reconstruct the simulator at its true post-charge balance.
use super::*;

pub(super) fn stage(
    run: &mut Run<'_>,
    order: &ApprovedOrderRef,
    reports: &[VenueReport],
    now: &LogicalTime,
) -> Result<Json> {
    let [ack, fill] = reports else {
        return Err(mismatch("expected sibling ACK and fill"));
    };
    assert_eq!(order.strategy_instance.as_str(), "b");
    assert!(fill.fee.is_positive());
    let mono = MonoTime::new("local", now.ticks_ns);
    run.core.apply_report(ack, now, &mono)?;
    let mut gross = fill.clone();
    gross.fee = Cash::ZERO;
    let hold = run.core.apply_paper_buy_awaiting_fee(&gross, now, &mono)?;
    assert_eq!(
        run.core.apply_paper_buy_awaiting_fee(&gross, now, &mono)?,
        hold
    );
    assert!(run.core.settlement_blocked(&order.strategy_instance));
    run.journal.extend(run.core.drain_events());
    run.responses
        .push(Json::object().set("order", order.to_json()).set(
            "reports",
            Json::array(reports.iter().map(VenueReport::to_json).collect()),
        ));
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
        .set("fact_id", Json::str("sibling-first"))
        .set("hold", hold)
        .set("fee", money(fill.fee)))
}

pub(super) fn settle(
    root: &Path,
    run: &mut Run<'_>,
    fact: Json,
    second_cut: &LogicalTime,
) -> Result<()> {
    let owner = &run.actors[1].manifest.strategy_id;
    assert!(run.core.paper_quote_fee_pending(owner));
    // The fee arrives one tick after the second observable input, even for
    // listings whose effective window starts later than the original fixture.
    let now = second_cut.checked_add_ns(1)?;
    let mono = MonoTime::new("local", now.ticks_ns);
    let fact = fact.set("at_ns", Json::int(now.ticks_ns));
    let wallet = jsonutil::load(&root.join("late-wallet.json"))?;
    let page = |rows: Vec<Json>| {
        let fees = Json::array(rows);
        Json::object()
            .set("schema", Json::str("myrmeon-paper-first-fees/1"))
            .set(
                "statement",
                wallet.clone().set("paper_first_fees", fees.clone()),
            )
            .set("fees", fees)
    };
    let before = run.core.recovery_image()?;
    let wrong = fact.clone().set("fee", Json::str("0"));
    for rows in [vec![], vec![wrong.clone()], vec![fact.clone(), wrong]] {
        assert!(run
            .core
            .reconcile_paper_first_fees(&page(rows), &now, &mono)
            .is_err());
        assert_eq!(run.core.recovery_image()?, before);
        assert!(run.core.paper_quote_fee_pending(owner));
    }
    let proof = page(vec![fact.clone(), fact]);
    assert_eq!(run.core.reconcile_paper_first_fees(&proof, &now, &mono)?, 1);
    assert!(!run.core.settlement_blocked(owner));
    run.journal.extend(run.core.drain_events());
    let posted = run.core.recovery_image()?;
    assert_eq!(run.core.reconcile_paper_first_fees(&proof, &now, &mono)?, 0);
    assert_eq!(run.core.recovery_image()?, posted);
    assert!(run.core.drain_events().is_empty());
    eprintln!("LATE_CASH absent=blocked wrong=blocked conflict=blocked duplicate=once repeated=0");
    run.balanced()
}
