//! In-memory signed-read responses and real Core admission. No network or writer.
use super::*;
use myrmeon_core::{
    core::{descriptor_for, EconomicCore, EconomicCoreConfig, POSITION_RISK_VERSION},
    event::{TransportFact, TransportKind},
    fixed::Bps,
    ids::{Digest, LogicalOrderId, LogicalRunId, Mode, SendAttemptId, StrategyId},
    oms::OrderState,
    risk::{CapitalAuthorization, RiskLimits},
    time::{LogicalTime, MonoTime},
};

fn c(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}
fn owner() -> StrategyId {
    StrategyId::new("desk-tickets").unwrap()
}
fn timeline() -> TimelineId {
    TimelineId::new("hold").unwrap()
}
fn times() -> (LogicalTime, MonoTime) {
    (LogicalTime::new(timeline(), 1), MonoTime::new("hold", 1))
}

fn funded(product: Product) -> EconomicCore {
    funded_with_fee(product, Bps(10))
}

fn funded_with_fee(product: Product, fee_bps: Bps) -> EconomicCore {
    let assets: &[&str] = if product == Product::Spot {
        &["BTC", "USDT"]
    } else {
        &["USDT"]
    };
    let cfg = EconomicCoreConfig {
        descriptor: descriptor_for(
            "fixture",
            "local-risk",
            Mode::LiveControlled,
            "binance",
            "local-account",
            "BTCUSDT",
            product,
            assets,
        )
        .unwrap(),
        base: AssetId::new("BTC").unwrap(),
        quote: AssetId::new("USDT").unwrap(),
        fee_bps,
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(c("1000")),
        client_namespace: "fixture".into(),
        logical_run: LogicalRunId::new("hold").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: POSITION_RISK_VERSION.into(),
    };
    let quote = cfg.quote.clone();
    let mut core = EconomicCore::new(cfg, timeline()).unwrap();
    if product == Product::Perpetual {
        core.bind_perp_books(vec![(
            InstrumentId::new("BTCUSDT").unwrap(),
            AssetId::new("BTC").unwrap(),
            owner(),
        )])
        .unwrap();
    }
    core.install_balance(&quote, c("1000")).unwrap();
    if product == Product::Spot {
        core.allocate(&owner(), &quote, c("750")).unwrap();
        core.allocate(&StrategyId::new("managed").unwrap(), &quote, c("250"))
            .unwrap();
    } else {
        core.allocate(&owner(), &quote, c("1000")).unwrap();
    }
    core
}

fn admit(core: &mut EconomicCore, request: &str) -> LogicalOrderId {
    admit_side(core, request, "BUY")
}

fn admit_side(core: &mut EconomicCore, request: &str, side: &str) -> LogicalOrderId {
    let (l, m) = times();
    let terms = Json::parse(
        r#"{
        "schema":"myrmeon-order-request/2","request_id":"order","account_scope":"local-account",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,
        "wait_policy":"UNTIL_DEADLINE","deadline_ns":"60000000000",
        "order":{"venue":"binance","product":"SPOT","instrument":"BTCUSDT","side":"BUY",
        "order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"1",
        "price":"100","max_order":"200","fee_upper_bps":10}}"#,
    )
    .unwrap();
    let order = terms.get("order").unwrap().clone().set(
        "product",
        Json::str(core.config().descriptor.product.as_str()),
    );
    let terms = terms.set("request_id", Json::str(request)).set(
        "order",
        order
            .set("side", Json::str(side))
            .set("fee_upper_bps", Json::int(core.config().fee_bps.0 as i64)),
    );
    let confirmation = Json::object()
        .set("request_id", Json::str(request))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    core.submit_personal_request(&terms, &confirmation, &l, &m)
        .unwrap();
    core.admit_personal_request(
        request,
        &owner(),
        1,
        Price::parse("100").unwrap(),
        &Default::default(),
        &l,
        &m,
    )
    .unwrap()
    .unwrap()
    .logical_order_id
}

fn unknown(core: &mut EconomicCore, id: LogicalOrderId) {
    let (l, m) = times();
    for (i, kind) in [TransportKind::WriterStarted, TransportKind::PossiblySent]
        .into_iter()
        .enumerate()
    {
        core.install_transport_fact(
            &TransportFact {
                writer_id: id.hex(),
                writer_sequence: i as u64 + 1,
                attempt_id: SendAttemptId::derive(id, 1, 0),
                logical_order_id: id,
                kind,
                wire_digest: Digest::of(b"local"),
                clock: m.clone(),
                causal_ref: None,
            },
            &l,
            &m,
        )
        .unwrap();
    }
    assert_eq!(core.order(&id).unwrap().state, OrderState::Unknown);
}

fn snapshot(product: Product, rows: Vec<Json>, free: &str, single: bool) -> Snapshot {
    read_snapshot(product, rows, free, single).unwrap()
}

fn read_snapshot(product: Product, rows: Vec<Json>, free: &str, single: bool) -> Result<Snapshot> {
    let scope = Scope {
        extra: Default::default(),
        live: false,
        perp_hedge_mode: false,
        product,
        venue: VenueId::new("binance").unwrap(),
        account: AccountId::new("local-account").unwrap(),
        instruments: [InstrumentId::new("BTCUSDT").unwrap()]
            .into_iter()
            .collect(),
        quote: AssetId::new("USDT").unwrap(),
        timeline: timeline(),
    };
    let assets = if product == Product::Spot {
        vec!["USDT", "BTC"]
    } else {
        vec!["USDT"]
    };
    observe(
        &scope,
        &assets.into_iter().map(String::from).collect(),
        "BTCUSDT",
        true,
        |path| match path {
            "/api/v3/account" => Json::parse(
                r#"{"canTrade":true,"accountType":"SPOT","balances":[
                {"asset":"USDT","free":"1000","locked":"0"},{"asset":"BTC","free":"0","locked":"0"}]}"#,
            ),
            "/fapi/v3/account" => Ok(Json::object().set(
                "assets",
                Json::array(vec![Json::parse(
                    r#"{"asset":"USDT","walletBalance":"1000","openOrderInitialMargin":"0",
                    "positionInitialMargin":"0"}"#,
                )?
                .set("availableBalance", Json::str(free))]),
            )),
            "/api/v3/openOrders" | "/fapi/v1/openOrders" => Ok(Json::array(rows.clone())),
            "/fapi/v3/positionRisk" | "/fapi/v1/openAlgoOrders" => Ok(Json::array(vec![])),
            "/fapi/v1/multiAssetsMargin" => {
                Ok(Json::object().set("multiAssetsMargin", Json::Bool(!single)))
            }
            _ => panic!("unexpected query {path}"),
        },
    )
}

#[test]
fn retained_unknown_allows_funded_sibling_without_releasing_or_resolving_the_first() {
    for product in [Product::Spot, Product::Perpetual] {
        let mut core = funded(product);
        let first = admit(&mut core, "first");
        unknown(&mut core, first);
        let original = core.order(&first).unwrap().clone();
        let cut = snapshot(product, vec![], "1000", true);
        assert!(cut.compare(&core, None).is_err());
        assert_eq!(cut.compare_binance_holds(&core), Ok(None));
        let proof = retained::Proof::capture(&cut, &core);
        let next = admit(&mut core, "second");
        assert_ne!(first, next);
        assert!(proof.still_funded(&core));
        assert_eq!(core.order(&first), Some(&original));
        assert_eq!(
            core.ledger()
                .allocated_reserved(&core.config().quote)
                .unwrap(),
            original
                .reserved_cash
                .checked_add(core.order(&next).unwrap().reserved_cash)
                .unwrap()
        );
        unknown(&mut core, next);
        assert!(!proof.still_funded(&core));
        assert_eq!(cut.compare_binance_holds(&core), Ok(None));
        assert_eq!(core.order(&first), Some(&original));
    }
}

#[test]
fn retained_spot_requires_all_native_rows_and_exact_remaining_economics() {
    let mut core = funded(Product::Spot);
    let first = admit(&mut core, "first");
    unknown(&mut core, first);
    let row = Json::parse(
        r#"{"symbol":"BTCUSDT","clientOrderId":"fixture-1","orderId":29,
        "price":"100","origQty":"1","side":"BUY","type":"LIMIT","timeInForce":"GTC",
        "executedQty":"0","status":"NEW","orderListId":-1}"#,
    )
    .unwrap();
    let snap = |rows| snapshot(Product::Spot, rows, "", true);
    let mut good = snap(vec![row.clone()]);
    good.locked.insert("USDT".into(), c("100"));
    assert_eq!(good.compare_binance_holds(&core), Ok(None));
    for bad in [
        row.clone().set("clientOrderId", Json::str("foreign")),
        row.clone().set("symbol", Json::str("ETHUSDT")),
        row.clone().set("price", Json::str("200")),
        row.clone()
            .set("status", Json::str("PARTIALLY_FILLED"))
            .set("executedQty", Json::str("0.2")),
    ] {
        assert_ne!(snap(vec![bad]).compare_binance_holds(&core), Ok(None));
    }
    // A duplicate native identity is rejected already at the reader.
    assert!(read_snapshot(Product::Spot, vec![row.clone(), row.clone()], "", true).is_err());
    // A second venue id with the same client id cannot prove a second hold.
    assert_ne!(
        snap(vec![row.clone(), row.set("orderId", Json::int(30))]).compare_binance_holds(&core),
        Ok(None)
    );
    let mut behind = snap(vec![]);
    behind.locked.insert("USDT".into(), c("1"));
    assert_ne!(behind.compare_binance_holds(&core), Ok(None));
    good.balances.insert("USDT".into(), c("999.99"));
    assert_ne!(good.compare_binance_holds(&core), Ok(None));
}

#[test]
fn retained_opposing_limit_reuses_admission_margin_and_fee() {
    for (bps, fee) in [(Bps(10), c("0.1")), (Bps(0), Cash::ZERO)] {
        let mut core = funded_with_fee(Product::Perpetual, bps);
        let symbol = InstrumentId::new("BTCUSDT").unwrap();
        let params = core.perp_params();
        core.perp_mut()
            .settle_fill(
                &owner(),
                &symbol,
                params,
                myrmeon_core::ids::Side::Buy,
                c("2"),
                Price::parse("100").unwrap(),
                Cash::ZERO,
                1,
            )
            .unwrap();
        let order = admit_side(&mut core, "decrease", "SELL");
        unknown(&mut core, order);
        let old = core.order(&order).unwrap();
        // Admission adds the exchange-side reduction constraint automatically.
        assert!(old.reduce_only);
        assert_eq!(old.reserved_cash, fee);
        assert!(matches!(
            core.order_scope(&Default::default()),
            myrmeon_core::core::OrderScope::Retained { .. }
        ));
        let snap = snapshot(Product::Perpetual, vec![], "1000", true);
        // Exercise the reservation calculation separately from the remote
        // position comparison, which has its own contradictory-snapshot test.
        snap.binance.as_ref().unwrap().check(&snap, &core).unwrap();
        assert_eq!(core.order(&order).unwrap().reserved_cash, fee);
    }
}

impl Snapshot {
    // Reuse the signed account/open-order parser in the Service watch test.
    pub(crate) fn r6_usdm_cut(rows: Vec<Json>) -> Self {
        let mut cut = snapshot(Product::Perpetual, rows, "10000", true);
        cut.balances.insert("USDT".into(), c("10000"));
        cut.positions.insert(("BTCUSDT".into(), "BOTH".into()), c("0.4"));
        cut.mark = Some(c("100"));
        cut.margin = Some(c("4"));
        cut
    }
}

#[test]
fn retained_usdm_denies_unexplained_margin_or_position() {
    let mut core = funded(Product::Perpetual);
    let first = admit(&mut core, "first");
    unknown(&mut core, first);
    let check = |free, single| snapshot(Product::Perpetual, vec![], free, single);
    assert_ne!(check("999", true).compare_binance_holds(&core), Ok(None));
    assert_ne!(check("1000", false).compare_binance_holds(&core), Ok(None));
    let mut position = check("1000", true);
    position
        .positions
        .insert(("BTCUSDT".into(), "BOTH".into()), c("1"));
    assert_ne!(position.compare_binance_holds(&core), Ok(None));
}

#[test]
fn retained_managed_claim_does_not_spend_the_personal_book() {
    use myrmeon_core::core::{cut_ref, proposal_for};
    use myrmeon_core::event::Action;
    use myrmeon_core::ids::{ChannelId, DecisionKey, DecisionSlot, ScopeId, TriggerKey};
    let mut core = funded(Product::Spot);
    let managed = StrategyId::new("managed").unwrap();
    let run = LogicalRunId::new("hold").unwrap();
    let cut = cut_ref("binance-BTCUSDT", 1, &timeline()).unwrap();
    let trigger = TriggerKey {
        mode: Mode::LiveControlled,
        logical_run: run.clone(),
        scope: ScopeId::new("binance-BTCUSDT").unwrap(),
        schedule_digest: Digest::of(b"fixture"),
        channel: ChannelId::new("book").unwrap(),
        canonical_occurrence_key: "1".into(),
    };
    let key = DecisionKey {
        strategy_id: managed.clone(),
        strategy_version: "1".into(),
        trigger_digest: trigger.digest(),
        predecessor_revision: 0,
        decision_slot: DecisionSlot(1),
    };
    let proposal = proposal_for(
        key,
        trigger,
        cut,
        managed.clone(),
        run,
        1,
        0,
        vec![Action::PlaceIoc {
            venue: VenueId::new("binance").unwrap(),
            instrument: InstrumentId::new("BTCUSDT").unwrap(),
            product: Product::Spot,
            side: Side::Buy,
            price: Price::parse("100").unwrap(),
            qty: Qty::parse("1").unwrap(),
        }],
    );
    let (l, m) = times();
    let order = core
        .admit(&proposal, &l, &m, None)
        .unwrap()
        .order_refs
        .remove(0);
    unknown(&mut core, order.logical_order_id);
    let quote = core.config().quote.clone();
    let held = core
        .ledger()
        .strategy(&managed)
        .unwrap()
        .assets
        .balance(&quote);
    assert!(held.reserved.is_positive());
    let cut = snapshot(Product::Spot, vec![], "", true);
    assert_eq!(cut.compare_binance_holds(&core), Ok(None));
    let proof = retained::Proof::capture(&cut, &core);
    let next = admit(&mut core, "personal");
    assert!(proof.still_funded(&core));
    assert_eq!(core.order(&next).unwrap().strategy, owner());
    assert_eq!(
        core.ledger()
            .strategy(&managed)
            .unwrap()
            .assets
            .balance(&quote),
        held
    );
    assert_eq!(
        core.order(&order.logical_order_id).unwrap().state,
        OrderState::Unknown
    );
}
