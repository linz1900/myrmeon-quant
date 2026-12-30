//! Two concurrent PAPER reservations and a separately witnessed closing fee.
use super::*;
use crate::history::order_metrics_tests::fixture_core;
use myrmeon_core::{
    core::{cut_ref, proposal_for},
    event::{VenueReport, VenueReportKind},
    fixed::{Price, Qty},
    ids::{ChannelId, DecisionKey, DecisionSlot, ScopeId, TriggerKey},
    time::{LogicalTime, MonoTime},
};

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}

fn reserve(core: &mut EconomicCore, owner: &str, side: Side, qty: &str) -> ApprovedOrderRef {
    let strategy = StrategyId::new(owner).unwrap();
    let cfg = core.config();
    let cut = cut_ref("sim-BTCUSDT", 1, core.timeline()).unwrap();
    let trigger = TriggerKey {
        mode: cfg.descriptor.mode,
        logical_run: cfg.logical_run.clone(),
        scope: ScopeId::new("sim-BTCUSDT").unwrap(),
        schedule_digest: cut.schedule_digest,
        channel: ChannelId::new("trade").unwrap(),
        canonical_occurrence_key: "trade:0".into(),
    };
    let decision = DecisionKey {
        strategy_id: strategy.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(0),
    };
    let action = Action::PlaceIoc {
        venue: cfg.descriptor.venue.clone(),
        instrument: cfg.descriptor.instrument.clone(),
        product: Product::Spot,
        side,
        price: Price::parse("101").unwrap(),
        qty: Qty::parse(qty).unwrap(),
    };
    let proposal = proposal_for(
        decision,
        trigger,
        cut,
        strategy,
        cfg.logical_run.clone(),
        core.auth_generation(),
        0,
        vec![action],
    );
    let now = LogicalTime::new(core.timeline().clone(), 1000);
    core.admit(&proposal, &now, &MonoTime::new("test", 1000), None)
        .unwrap()
        .order_refs[0]
        .clone()
}

fn wallet(total: &str, available: &str) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let locked = cash(total).checked_sub(cash(available)).unwrap();
    snapshot
        .available_balance("USDT", cash(total), cash(available), locked)
        .unwrap();
    snapshot
        .available_balance("BTC", cash("0.4"), cash("0.4"), Cash::ZERO)
        .unwrap();
    snapshot
}

fn page(hold: Json, fee: &str, total: &str) -> Json {
    let fact = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
        .set("hold", hold)
        .set("fact_id", Json::str("first-fee"))
        .set("fee", Json::str(fee))
        .set("at_ns", Json::int(1000));
    let balance = |asset: &str, amount: &str| {
        Json::object()
            .set("asset", Json::str(asset))
            .set("free", Json::str(amount))
            .set("locked", Json::str("0"))
    };
    let statement = Json::object()
        .set("schema", Json::str("myrmeon-account-witness/1"))
        .set("risk_domain", Json::str("local-risk"))
        .set("account", Json::str("local-account"))
        .set("venue", Json::str("sim"))
        .set("product", Json::str("SPOT"))
        .set("cutoff_ns", Json::int(1000))
        .set(
            "coverage",
            Json::object()
                .set("from_ns", Json::int(0))
                .set("through_ns", Json::int(1000))
                .set("complete", Json::Bool(true)),
        )
        .set("settlements", Json::array(vec![]))
        .set("positions", Json::array(vec![]))
        .set(
            "balances",
            Json::array(vec![balance("USDT", total), balance("BTC", "0.4")]),
        );
    Json::object()
        .set("schema", Json::str("myrmeon-paper-first-fees/1"))
        .set("statement", statement)
        .set("fees", Json::array(vec![fact]))
}

#[test]
fn late_quote_hold_and_charge_reduce_sibling_room_exactly_once_after_restore() {
    let mut core = fixture_core();
    let quote = core.config().quote.clone();
    core.install_balance(&quote, cash("500")).unwrap();
    for name in ["a", "b"] {
        core.allocate(&StrategyId::new(name).unwrap(), &quote, cash("250"))
            .unwrap();
    }
    let a = reserve(&mut core, "a", Side::Buy, "0.4");
    let b = reserve(&mut core, "b", Side::Buy, "1");
    let now = LogicalTime::new(core.timeline().clone(), 1000);
    let mono = MonoTime::new("test", 1000);
    let mut report = VenueReport {
        claim_position: None,
        gross_quote: Some(cash("20.2")),
        venue: a.venue.clone(),
        account: core.config().descriptor.account.clone(),
        instrument: a.instrument.clone(),
        venue_order_id: "venue-a".into(),
        client_order_id: a.client_order_id.as_str().into(),
        native_trade_id: Some("t2".into()),
        kind: VenueReportKind::PartiallyFilled,
        qty: Qty::parse("0.2").unwrap(),
        price: Price::parse("101").unwrap(),
        fee: cash("0.0202"),
        fee_asset: quote.clone(),
        time: now.clone(),
        provenance: "sim".into(),
    };
    core.apply_report(&report, &now, &mono).unwrap();
    report.kind = VenueReportKind::Filled;
    report.native_trade_id = Some("t3".into());
    report.fee = Cash::ZERO;
    let hold = core
        .apply_paper_buy_awaiting_fee(&report, &now, &mono)
        .unwrap();
    let sequence = core.drain_events().last().unwrap().sequence;
    let image = core.recovery_image().unwrap();
    let stamp = ResourceStamp {
        epoch: core.stream_epoch(),
        generation: core.auth_generation(),
        start_sequence: sequence,
        end_sequence: sequence,
        observed_ns: 100,
        valid_until_ns: 200,
        observed_wall_ns: 1000,
    };
    let observe = |core: &EconomicCore, snapshot: &Snapshot, stamp: ResourceStamp| {
        resource_inputs(
            None,
            &Default::default(),
            core,
            snapshot,
            &stamp,
            &BTreeMap::new(),
            None,
        )
        .unwrap()
    };
    let first = wallet("459.5798", "101.12119999");
    let inputs = observe(&core, &first, stamp);
    let baseline = &inputs.baseline;
    let aid = a.logical_order_id;
    let bid = b.logical_order_id;
    assert_eq!(inputs.current[&aid].worst, cash("40.4404"));
    assert_eq!(inputs.current[&bid].worst, cash("101.101"));
    assert_eq!(*baseline, BTreeMap::from([(aid, cash("40.4202"))]));
    let original = ObservedShortages::default()
        .observe(stamp, &first, &inputs, 150, 1)
        .unwrap();
    assert_eq!(original.orders[&aid].worst_unreflected, cash("0.0202"));
    assert!(!original.order_allows(&bid, 150, 1));
    for (amount, total, covered) in [
        ("0.0202", "459.5596", false),
        ("0.02019999", "459.55960001", true),
        ("0", "459.5798", true),
    ] {
        let mut restored = EconomicCore::from_recovery_image(image.clone()).unwrap();
        let pending = resource_current(None, &restored).unwrap();
        assert_eq!(pending.current, inputs.current);
        let proof = page(hold.clone(), amount, total);
        assert_eq!(
            restored
                .reconcile_paper_first_fees(&proof, &now, &mono)
                .unwrap(),
            1
        );
        assert_eq!(
            restored
                .reconcile_paper_first_fees(&proof, &now, &mono)
                .unwrap(),
            0
        );
        let through = restored.drain_events().last().unwrap().sequence;
        let closed = EconomicCore::from_recovery_image(restored.recovery_image().unwrap()).unwrap();
        let local = resource_current(None, &closed).unwrap();
        assert_eq!(local.current[&bid], inputs.current[&bid]);
        let updated = ResourceView::project_local(
            stamp,
            &first,
            local,
            baseline,
            &BTreeMap::new(),
            Some(&original),
        )
        .unwrap();
        assert_eq!(updated.orders[&aid].worst_unreflected, cash(amount));
        assert_eq!(updated.order_allows(&bid, 150, 1), covered);
        // Once the new independent balance includes the debit, the remaining
        // 101.101 is available to the other reservation in all three cases.
        let next = wallet(total, "101.101");
        let later = ResourceStamp {
            start_sequence: through,
            end_sequence: through,
            observed_ns: 120,
            observed_wall_ns: 1020,
            ..stamp
        };
        let current = observe(&closed, &next, later);
        let fresh = ObservedShortages::default()
            .observe(later, &next, &current, 150, 1)
            .unwrap();
        assert_eq!(fresh.orders[&aid].worst_unreflected, Cash::ZERO);
        assert!(fresh.order_allows(&bid, 150, 1));
        assert_eq!(
            fresh.ceiling_for_new(&b.strategy_instance, &quote),
            Some(Cash::ZERO)
        );
    }
}

#[test]
fn shared_quote_contention_leaves_an_independent_reserved_sale_usable() {
    let mut core = fixture_core();
    let quote = core.config().quote.clone();
    let base = core.config().base.clone();
    core.install_balance(&quote, cash("500")).unwrap();
    core.install_balance(&base, cash("0.4")).unwrap();
    for name in ["a", "b"] {
        core.allocate(&StrategyId::new(name).unwrap(), &quote, cash("250"))
            .unwrap();
    }
    core.allocate_inventory(
        &StrategyId::new("c").unwrap(),
        &base,
        cash("0.4"),
        cash("40"),
    )
    .unwrap();
    let a = reserve(&mut core, "a", Side::Buy, "1");
    let b = reserve(&mut core, "b", Side::Buy, "1");
    let c = reserve(&mut core, "c", Side::Sell, "0.4");
    let sequence = core.drain_events().last().unwrap().sequence;
    let stamp = ResourceStamp {
        epoch: core.stream_epoch(),
        generation: core.auth_generation(),
        start_sequence: sequence,
        end_sequence: sequence,
        observed_ns: 100,
        valid_until_ns: 200,
        observed_wall_ns: 1000,
    };
    let inputs = resource_current(None, &core).unwrap();
    assert_eq!(inputs.current.len(), 3);
    assert_eq!(inputs.current[&a.logical_order_id].worst, cash("101.101"));
    assert_eq!(inputs.current[&b.logical_order_id].worst, cash("101.101"));
    assert_eq!(inputs.current[&c.logical_order_id].worst, cash("0.4"));
    let before = core.recovery_image().unwrap();
    for (free, veto) in [("202.202", false), ("202.20199999", true)] {
        let snapshot = wallet("500", free);
        let resources = ObservedShortages::default()
            .observe(stamp, &snapshot, &inputs, 150, 1)
            .unwrap();
        assert!(resources.shortages.is_empty() && resources.conflict.is_none());
        let fence = Fence {
            resources: Some(resources),
            ..Fence::default()
        };
        assert_eq!(fence.order(&a, 150), veto);
        assert_eq!(fence.order(&b, 150), veto);
        assert!(!fence.order(&c, 150));
        assert!(fence.order(&c, 200));
        assert_eq!(core.recovery_image().unwrap(), before);
    }
}
