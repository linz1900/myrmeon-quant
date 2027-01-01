//! Regression boundary from the 2dbaa05 position-limit probe.
mod common;
use common::*;
use myrmeon_core::{
    core::EconomicCore,
    event::{Action, DecisionProposal, DecisionReceipt, VenueReportKind},
    fixed::{Bps, Cash, Price},
    ids::{InstrumentId, Product, Side, VenueId},
};

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn setup(product: Product, limit: &str, account: &str, version: &str) -> Fixture {
    let mut f = spot_core();
    let mut c = config(product, name(product));
    if product == Product::PredictionClaim {
        c.base = asset("pm.yes");
        c.quote = asset("pUSD");
        c.descriptor.settlement_assets = vec![c.base.clone(), c.quote.clone()];
        c.fee_bps = Bps(1000);
    }
    let q = c.quote.clone();
    c.risk_contract_version = version.into();
    c.limits.max_position_notional = cash(limit);
    c.limits.max_account_position_notional = cash(account);
    f.core = EconomicCore::new(c, f.timeline.clone()).unwrap();
    f.core.install_balance(&q, cash("20000")).unwrap();
    f.core.allocate(&f.strategy, &q, cash("10000")).unwrap();
    f
}
fn name(p: Product) -> &'static str {
    match p {
        Product::Spot => "BTCUSDT",
        Product::Perpetual => "BTCUSDT-PERP",
        Product::PredictionClaim => "pm.yes",
    }
}
fn buy(f: &Fixture, p: Product, slot: u32, qty: &str) -> DecisionProposal {
    make_proposal(f, &f.strategy, slot, Side::Buy, "100", qty, p, name(p))
}
fn submit(f: &mut Fixture, p: &DecisionProposal) -> DecisionReceipt {
    f.core
        .admit(p, &f.logical, &f.mono, Some(Price::parse("100").unwrap()))
        .unwrap()
}
fn pm(f: &Fixture, slot: u32, total: &str) -> DecisionProposal {
    let mut p = buy(f, Product::PredictionClaim, slot, "1");
    p.actions = vec![Action::BuyFakBudget {
        venue: VenueId::new("sim").unwrap(),
        instrument: InstrumentId::new("pm.yes").unwrap(),
        product: Product::PredictionClaim,
        price: Price::parse("0.70").unwrap(),
        total: cash(total),
    }];
    p
}
const V2: &str = "myrmeon-risk/2";
#[test]
fn installed_buy_counts_once_after_another_fill_changes_valuation() {
    for (strategy_limit, account_limit, symbol, blocked) in [
        ("0", "199", "BTCUSDT", true),
        ("199", "0", "BTCUSDT", true),
        ("200", "200", "BTCUSDT", false),
        ("199", "199", "ETHUSDT", false),
    ] {
        let mut f = setup(Product::Spot, strategy_limit, account_limit, V2);
        if symbol == "ETHUSDT" {
            f.core.install_spot_instrument(InstrumentId::new(symbol).unwrap(), asset("ETH")).unwrap();
        }
        f.core.set_spot_position_mark(&InstrumentId::new(symbol).unwrap(), Price::parse("100").unwrap());
        let a = make_proposal(&f, &f.strategy, 0, Side::Buy, "98", "1", Product::Spot, "BTCUSDT");
        let b = make_proposal(&f, &f.strategy, 1, Side::Buy, "100", "1", Product::Spot, symbol);
        let first = submit(&mut f, &a);
        let second = submit(&mut f, &b);
        let id = second.order_refs[0].logical_order_id;
        assert_eq!(f.core.installed_position_block(&id), None);
        run_report(&mut f, &first.order_refs[0], VenueReportKind::Filled, "1", "98", "0", "t1", "BTCUSDT", "w", 1);
        assert_eq!(f.core.installed_position_block(&id), blocked.then_some("POSITION_LIMIT"), "{symbol}");
    }
}

#[test]
fn spot_and_perp_single_pending_and_filled() {
    for p in [Product::Spot, Product::Perpetual] {
        for (qty, settled) in [("2", false), ("1", false), ("1", true)] {
            let mut f = setup(p, "150", "0", V2);
            let first = buy(&f, p, 0, qty);
            let a = submit(&mut f, &first);
            if qty == "2" {
                assert!(a.order_refs.is_empty(), "{p:?}");
                continue;
            }
            assert_eq!(a.order_refs.len(), 1);
            if settled {
                run_report(
                    &mut f,
                    &a.order_refs[0],
                    VenueReportKind::Filled,
                    qty,
                    "100",
                    "0.1",
                    "t1",
                    name(p),
                    "w",
                    1,
                );
            }
            let second = buy(&f, p, 1, "1");
            let b = submit(&mut f, &second);
            assert!(b.order_refs.is_empty(), "{p:?} settled={settled}");
            assert!(format!("{:?}", b.disposition).contains("POSITION_LIMIT"));
        }
    }
}
#[test]
fn prediction_requires_explicit_cost_semantics() {
    for (v, lim, ok) in [
        ("risk/1", "0", true),
        ("risk/1", "150", false),
        (V2, "150", true),
        (V2, "5.5", true),
        (V2, "5.49999999", false),
    ] {
        let mut f = setup(Product::PredictionClaim, lim, "0", v);
        let p = pm(&f, 0, "5.5");
        let a = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
        assert_eq!(
            !a.order_refs.is_empty(),
            ok,
            "{v}/{lim} {:?}",
            a.disposition
        );
    }
}
#[test]
fn account_counts_other_books_and_unallocated_and_batch_is_atomic() {
    for product in [Product::Spot, Product::Perpetual] {
        let mut f = setup(product, "150", "180", V2);
        let other = strategy("other");
        if product == Product::Spot {
            f.core
                .allocate(&other, &asset("USDT"), cash("5000"))
                .unwrap();
        }
        let p = buy(&f, product, 1, "1");
        let mut batch = p.clone();
        batch.actions.push(p.actions[0].clone());
        assert!(submit(&mut f, &batch).order_refs.is_empty());
        let p = buy(&f, product, 2, "1");
        assert_eq!(submit(&mut f, &p).order_refs.len(), 1);
        // USD-M keeps its existing single-owner constraint. Isolate the account cap
        // separately below. Two owners must never enable cross-wallet trading.
        if product == Product::Perpetual {
            let p = buy(&f, product, 3, "0.5");
            assert_eq!(submit(&mut f, &p).order_refs.len(), 1);
            f.core
                .allocate(&other, &asset("USDT"), cash("5000"))
                .unwrap();
            let p = buy(&f, product, 4, "0.1");
            assert!(format!("{:?}", submit(&mut f, &p).disposition)
                .contains("FILL_RECONCILIATION_REQUIRED"));
            continue;
        }
        let p = make_proposal(&f, &other, 3, Side::Buy, "100", "1", product, name(product));
        assert!(submit(&mut f, &p).order_refs.is_empty());
    }
    let mut f = setup(Product::Spot, "0", "150", V2);
    f.core
        .install_balance(&asset("BTC"), cash("0.50000001"))
        .unwrap();
    let p = buy(&f, Product::Spot, 1, "1");
    assert!(submit(&mut f, &p).order_refs.is_empty());
}

#[test]
fn account_only_equality_and_atomic_unit() {
    for product in [Product::Spot, Product::Perpetual] {
        let mut f = setup(product, "0", "150", V2);
        let p = buy(&f, product, 1, "1.50000001");
        assert!(submit(&mut f, &p).order_refs.is_empty());
        let p = buy(&f, product, 2, "1.5");
        assert_eq!(submit(&mut f, &p).order_refs.len(), 1);
    }
}
#[test]
fn legacy_cap_needs_confirmation_and_current_mark_reprices_only_buys() {
    let mut f = setup(Product::Spot, "150", "0", "risk/1");
    let p = buy(&f, Product::Spot, 1, "1");
    assert!(format!("{:?}", submit(&mut f, &p).disposition).contains("RECONFIRM"));
    let mut f = setup(Product::Spot, "150", "0", V2);
    let p = buy(&f, Product::Spot, 2, "1");
    assert!(f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .is_empty());
    let p = buy(&f, Product::Spot, 3, "1");
    let a = submit(&mut f, &p);
    run_report(
        &mut f,
        &a.order_refs[0],
        VenueReportKind::Filled,
        "1",
        "100",
        "0.1",
        "t1",
        "BTCUSDT",
        "w",
        1,
    );
    let sell = make_proposal(
        &f,
        &f.strategy,
        4,
        Side::Sell,
        "160",
        "1",
        Product::Spot,
        "BTCUSDT",
    );
    assert_eq!(
        f.core
            .admit(
                &sell,
                &f.logical,
                &f.mono,
                Some(Price::parse("160").unwrap())
            )
            .unwrap()
            .order_refs
            .len(),
        1
    );
    let p = buy(&f, Product::Spot, 5, "0.1");
    assert!(f
        .core
        .admit(&p, &f.logical, &f.mono, Some(Price::parse("160").unwrap()))
        .unwrap()
        .order_refs
        .is_empty());
}
#[test]
fn partial_cancel_duplicate_and_restore_release_only_the_unfilled_part() {
    let mut f = setup(Product::Spot, "150", "150", V2);
    let opening = f.core.to_state_json();
    let p = buy(&f, Product::Spot, 1, "1.5");
    let a = submit(&mut f, &p);
    let r = &a.order_refs[0];
    run_report(
        &mut f,
        r,
        VenueReportKind::PartiallyFilled,
        "0.5",
        "100",
        "0.05",
        "t1",
        "BTCUSDT",
        "w",
        1,
    );
    let mut report = fill_report(
        &f,
        r,
        VenueReportKind::PartiallyFilled,
        "0.5",
        "100",
        "0.05",
        "t1",
        "BTCUSDT",
    );
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let p = buy(&f, Product::Spot, 2, "0.01");
    assert!(submit(&mut f, &p).order_refs.is_empty());
    report.kind = VenueReportKind::Canceled;
    report.native_trade_id = None;
    report.fee = Cash::ZERO;
    f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
    let events = f.core.drain_events();
    let state = f.core.to_state_json();
    let mut replay = EconomicCore::from_state_json(&opening).unwrap();
    replay.replay_events(&events).unwrap();
    assert_eq!(replay.to_state_json(), state);
    for core in [replay, EconomicCore::from_state_json(&state).unwrap()] {
        f.core = core;
        let p = buy(&f, Product::Spot, 3, "1.00000001");
        assert!(submit(&mut f, &p).order_refs.is_empty());
        let p = buy(&f, Product::Spot, 4, "1");
        assert_eq!(submit(&mut f, &p).order_refs.len(), 1);
    }
}
#[test]
fn outcome_books_use_fifo_and_unspent_budget_without_cross_netting() {
    let mut f = setup(Product::PredictionClaim, "5.5", "5.5", V2);
    f.core.install_balance(&asset("pm.yes"), cash("2")).unwrap();
    let p = pm(&f, 1, "4.5");
    assert!(f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .is_empty());
    f.core
        .allocate_inventory(&f.strategy, &asset("pm.yes"), cash("2"), cash("1"))
        .unwrap();
    let p = pm(&f, 2, "4.50000001");
    assert!(f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .is_empty());
    let p = pm(&f, 3, "4.5");
    let r = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    assert_eq!(r.order_refs.len(), 1);
    let p = pm(&f, 4, "2");
    assert!(f
        .core
        .admit(&p, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .is_empty());
}

#[test]
fn missing_oms_leg_blocks_risk_across_snapshot_and_later_events() {
    let mut f = setup(Product::Spot, "150", "150", V2);
    let opening = f.core.to_state_json();
    let p = buy(&f, Product::Spot, 0, "1");
    assert_eq!(submit(&mut f, &p).order_refs.len(), 1);
    let events = f.core.drain_events();
    f.core = EconomicCore::from_state_json(&opening).unwrap();
    f.core.replay_events(&events[..1]).unwrap();
    for slot in 1..=2 {
        f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        let p = buy(&f, Product::Spot, slot, "1");
        assert!(format!("{:?}", submit(&mut f, &p).disposition).contains("PENDING_ORDER_INSTALL"));
    }
}
#[test]
fn newest_spot_mark_does_not_change_original_price_band_or_get_overwritten() {
    let mut f = setup(Product::Spot, "150", "0", V2);
    f.core.install_balance(&asset("BTC"), cash("1")).unwrap();
    f.core
        .allocate_inventory(&f.strategy, &asset("BTC"), cash("1"), cash("100"))
        .unwrap();
    f.core.set_spot_position_mark(
        &InstrumentId::new("BTCUSDT").unwrap(),
        Price::parse("140").unwrap(),
    );
    for slot in 0..2 {
        let mut p = buy(&f, Product::Spot, slot, "0.25");
        p.actions.extend(
            make_proposal(
                &f,
                &f.strategy,
                slot,
                Side::Sell,
                "100",
                "0.1",
                Product::Spot,
                "BTCUSDT",
            )
            .actions,
        );
        if slot == 1 {
            p.actions.reverse();
        }
        assert!(format!("{:?}", submit(&mut f, &p).disposition).contains("POSITION_LIMIT"));
    }
}

#[test]
fn latched_account_conflict_and_receipt_survive_prefix_and_checkpoint() {
    use myrmeon_core::{ids::Digest, json::Json};
    let mut f = setup(Product::Spot, "0", "0", V2);
    let opening = f.core.to_state_json();
    let payload = Json::object().set("latched", Json::Bool(true));
    let digest = Digest::of_json(&payload);
    let change = |core: &mut EconomicCore, cmd, identity| {
        core.change_risk(
            "account-watch",
            0,
            "observer",
            "difference",
            Some((cmd, identity)),
            payload.clone(),
            &f.logical,
            &f.mono,
        )
    };
    let seq = change(&mut f.core, "one", digest).unwrap();
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&f.core.drain_events()).unwrap();
    let mut second = EconomicCore::from_state_json(&restored.to_state_json()).unwrap();
    for core in [&mut f.core, &mut restored, &mut second] {
        assert_eq!(change(core, "one", digest).unwrap(), seq);
        assert!(change(core, "one", Digest::of(b"forged")).is_err());
        assert!(change(core, "two", digest).is_err());
        assert_eq!(
            core.risk_record("account-watch").unwrap().get("value"),
            Some(&payload)
        );
        assert_eq!(core.seq(), seq);
        assert!(core.drain_events().is_empty());
    }
}
