use myrmeon_core::fee_rules::{
    FeeOrder, FeePolicy,
    Role::{Maker, Taker},
};
use myrmeon_core::ids::AssetId;
use myrmeon_core::{Cash, Digest, Json, Qty, Result};

fn rules() -> Json {
    Json::parse(include_str!("fixtures/fee-rules-order.json")).unwrap()
}
fn c(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn q(s: &str) -> Qty {
    Qty::parse(s).unwrap()
}
fn id(n: u8) -> Digest {
    Digest::of(&[n])
}
fn bind(j: &Json, at: i64, volume: &str) -> Result<FeeOrder> {
    FeePolicy::from_json(j)?.bind(id(0), at, c(volume), q("4"), c("400"), 4)
}
fn restart(order: &FeeOrder) -> Result<FeeOrder> {
    let image = order.snapshot();
    let pin = Digest::of_json(&image);
    let restored = FeeOrder::restore(&Json::parse(&image.canonical_string())?, pin)?;
    assert_eq!(restored.snapshot(), image);
    assert_eq!(
        (
            restored.reserve(),
            restored.expected(),
            restored.held(),
            restored.charged(),
            restored.filled()
        ),
        (
            order.reserve(),
            order.expected(),
            order.held(),
            order.charged(),
            order.filled()
        )
    );
    Ok(restored)
}

#[test]
fn partial_cancel_delayed_zero_and_late_rebate_survive_two_cold_replays() -> Result<()> {
    let mut o = bind(&rules(), 125, "1000")?;
    let usd = AssetId::new("USD")?;
    assert_eq!(o.reserve(), c("0.13"));
    let p = c("100.00000001");
    let first = o.fill(id(1), Maker, q("1"), p)?;
    assert_eq!(
        (first.expected, first.charge, first.held),
        (c("0.06"), Cash::ZERO, c("0.13"))
    );
    let paid = o.report(id(11), id(1), &usd, first.expected)?;
    assert_eq!(
        (paid.charge, paid.released, paid.held),
        (c("0.06"), c("0.06"), c("0.07"))
    );
    // Exact cumulative targets before rounding are .060000000003
    // and .090000000005. The first minimum is not added again.
    assert_eq!(o.fill(id(2), Taker, q("1"), p)?.expected, Cash(1));
    assert_eq!(o.fill(id(3), Taker, q("1"), p)?.expected, c("0.03"));
    assert_eq!((o.filled(), o.expected()), (q("3"), c("0.09000001")));
    let terminal = o.close(id(4))?;
    assert_eq!(
        (terminal.released, terminal.held),
        (c("0.03999999"), c("0.03000001"))
    );
    assert!(o.fill(id(5), Maker, q("1"), c("1")).is_err());
    assert!(o.fill(id(1), Maker, q("1"), p)?.duplicate);
    assert!(o.close(id(4))?.duplicate);
    let mut o = restart(&o)?;
    assert_eq!(o.charged(), c("0.06"));
    let zero = o.report(id(12), id(2), &usd, Cash::ZERO)?;
    assert_eq!(
        (zero.charge, zero.released, zero.held),
        (Cash::ZERO, Cash(1), c("0.03"))
    );
    assert_eq!(o.report(id(13), id(3), &usd, c("0.03"))?.held, Cash::ZERO);
    assert_eq!(o.charged(), c("0.09"));
    let rebate = o.correct(id(14), id(13), &usd, c("-0.01"))?;
    assert_eq!((rebate.charge, rebate.released), (c("-0.04"), Cash::ZERO));
    let mut o = restart(&o)?;
    let duplicate = o.correct(id(14), id(13), &usd, c("-0.01"))?;
    assert!(duplicate.duplicate);
    assert_eq!(
        (duplicate.charge, duplicate.released, o.charged()),
        (Cash::ZERO, Cash::ZERO, c("0.05"))
    );
    let unchanged = o.snapshot();
    assert!(o.correct(id(14), id(13), &usd, c("-0.02")).is_err());
    assert!(o.correct(id(15), id(13), &usd, c("-0.02")).is_err());
    assert!(o.report(id(15), id(2), &usd, c("0")).is_err());
    assert!(o.fill(id(1), Taker, q("1"), p).is_err());
    assert_eq!(unchanged, o.snapshot());
    assert_eq!(o.correct(id(15), id(14), &usd, c("0"))?.charge, c("0.01"));
    Ok(())
}

#[test]
fn scope_changes_cost_while_volume_and_execution_tape_stay_fixed() -> Result<()> {
    let mut o = bind(&rules().set("scope", Json::str("FILL")), 125, "1000")?;
    assert_eq!(o.reserve(), c("0.36000003"));
    for (i, role) in [(1, Maker), (2, Taker), (3, Taker)] {
        assert_eq!(
            o.fill(id(i), role, q("1"), c("100.00000001"))?.expected,
            c("0.06")
        );
    }
    assert_eq!(o.close(id(4))?.held, c("0.18"));
    assert_eq!(o.expected(), c("0.18"));
    let mut low = bind(&rules(), 125, "999.99")?;
    assert_eq!(low.tier_threshold(), Cash::ZERO);
    assert_eq!(low.reserve(), c("0.2"));
    for (i, role) in [(1, Maker), (2, Taker), (3, Taker)] {
        let _ = low.fill(id(i), role, q("1"), c("100.00000001"))?;
    }
    assert_eq!(low.expected(), c("0.13000001"));
    assert_eq!(restart(&low)?.tier_threshold(), Cash::ZERO);
    Ok(())
}

#[test]
fn alternate_fee_asset_fixed_and_fractional_units_with_excess_report() -> Result<()> {
    let tier = Json::parse(
        r#"{"volume":"0","maker_bps":0,"taker_bps":0,"per_unit":"0.00000003","fixed":"0.02","minimum":"0"}"#,
    )?;
    let j = rules()
        .set("asset", Json::str("CREDIT"))
        .set("tiers", Json::array(vec![tier]));
    let mut o = bind(&j, 499, "0")?;
    let asset = o.asset().clone();
    assert_eq!(asset.as_str(), "CREDIT");
    assert_eq!(o.reserve(), c("0.02000012"));
    assert_eq!(
        o.fill(id(1), Maker, q("0.5"), c("100"))?.expected,
        c("0.02000002")
    );
    assert_eq!(o.fill(id(2), Maker, q("0.5"), c("100"))?.expected, Cash(1));
    assert!(o
        .report(id(3), id(1), &AssetId::new("USD")?, c("1"))
        .is_err());
    let excess = o.report(id(3), id(1), &asset, c("1"))?;
    assert_eq!((excess.charge, excess.held), (c("1"), Cash(10)));
    assert_eq!(o.close(id(4))?.held, Cash(1));
    assert_eq!(restart(&o)?.charged(), c("1"));
    assert!(FeePolicy::from_json(&rules().set("asset", Json::str("CREDIT"))).is_err());
    Ok(())
}

#[test]
fn unknown_or_changed_terms_and_broken_evidence_fail_closed() -> Result<()> {
    let j = rules();
    for at in [99, 124, 500] {
        assert!(bind(&j, at, "0").is_err());
    }
    for (key, value) in [
        ("schema", Json::str("myrmeon-fee/2")),
        ("scope", Json::str("DAILY")),
        ("minimum", Json::int(0)),
        ("revision", Json::int(0)),
    ] {
        assert!(FeePolicy::from_json(&j.clone().set(key, value)).is_err());
    }
    let first = &j.config_array("tiers")?.unwrap()[0];
    for bad in [
        first.clone().set("maker_bps", Json::int(-1)),
        first.clone().set("minimum", Json::str("0.000000001")),
        first.clone().set("volume", Json::str("1")),
    ] {
        assert!(FeePolicy::from_json(&j.clone().set("tiers", Json::array(vec![bad]))).is_err());
    }
    let mut o = bind(&j, 125, "1000")?;
    assert_eq!(o.policy_digest(), Digest::of_json(&j));
    let _ = o.fill(id(1), Maker, q("1"), c("1"))?;
    let original = o.snapshot();
    let pin = Digest::of_json(&original);
    for changed in [
        original.clone().set("tier_volume", Json::str("0")),
        original
            .clone()
            .set("policy", j.clone().set("revision", Json::int(8))),
        original.clone().set("facts", Json::array(vec![])),
    ] {
        assert!(FeeOrder::restore(&changed, pin).is_err());
    }
    let row = &original.config_array("facts")?.unwrap()[0];
    for bad in [
        original.clone().set("held", Json::str("0")),
        original
            .clone()
            .set("facts", Json::array(vec![row.clone(), row.clone()])),
    ] {
        assert!(FeeOrder::restore(&bad, Digest::of_json(&bad)).is_err());
    }
    assert_eq!(restart(&o)?.tier_threshold(), c("1000"));
    Ok(())
}

#[test]
fn caps_bad_references_and_arithmetic_errors_do_not_consume_a_fact() -> Result<()> {
    let p = FeePolicy::from_json(&rules())?;
    assert!(p
        .bind(id(0), 125, Cash::ZERO, q("4"), Cash(i128::MAX), 1)
        .is_err());
    let mut o = p.bind(id(0), 125, Cash::ZERO, q("4"), c("400"), 1)?;
    let asset = o.asset().clone();
    let start = o.snapshot();
    for (qty, principal) in [("0", "1"), ("5", "1"), ("1", "401"), ("1", "0")] {
        assert!(o.fill(id(1), Maker, q(qty), c(principal)).is_err());
    }
    assert!(o.report(id(2), id(1), &asset, c("-1")).is_err());
    assert_eq!(o.snapshot(), start);
    let _ = o.fill(id(1), Taker, q("1"), c("1"))?;
    assert!(o.fill(id(2), Taker, q("1"), c("1")).is_err());
    assert!(o.correct(id(2), id(1), &asset, c("-1")).is_err());
    assert!(o.report(id(2), id(1), &asset, Cash(i128::MIN)).is_err());
    assert_eq!(
        o.report(id(2), id(1), &asset, Cash(i128::MAX))?.charge,
        Cash(i128::MAX)
    );
    let mut o = restart(&o)?;
    assert!(o.correct(id(3), id(2), &asset, c("-1")).is_err());
    assert_eq!(
        o.correct(id(3), id(2), &asset, Cash::ZERO)?.charge,
        Cash(-i128::MAX)
    );
    assert_eq!(o.charged(), Cash::ZERO);
    let mut empty = bind(&rules(), 125, "1000")?;
    assert_eq!(empty.close(id(1))?.released, empty.reserve());
    Ok(())
}
