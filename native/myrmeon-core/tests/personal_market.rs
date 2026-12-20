mod common;

use common::{asset, config, strategy};
use myrmeon_core::core::{EconomicCore, POSITION_RISK_VERSION};
use myrmeon_core::ids::{InstrumentId, Product, VenueId};
use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};
use myrmeon_core::{Cash, Digest, Json, Mode, Price};

fn fixture(product: Product, cap: &str) -> (EconomicCore, LogicalTime, MonoTime) {
    let mut cfg = config(product, "BTCUSDT");
    cfg.descriptor.mode = Mode::LiveControlled;
    cfg.descriptor.venue = VenueId::new("binance").unwrap();
    cfg.risk_contract_version = POSITION_RISK_VERSION.into();
    cfg.limits.max_position_notional = Cash::parse(cap).unwrap();
    let timeline = TimelineId::new("synthetic").unwrap();
    let mut core = EconomicCore::new(cfg, timeline.clone()).unwrap();
    let funds = Cash::parse("5000").unwrap();
    core.install_balance(&asset("USDT"), funds).unwrap();
    core.allocate(&strategy("desk-tickets"), &asset("USDT"), funds)
        .unwrap();
    (
        core,
        LogicalTime::new(timeline, 1),
        MonoTime::new("boot", 1),
    )
}

fn binding() -> Json {
    Json::parse(r#"{"base":"ETH","quote":"USDT","fee_upper_bps":10,"owner":"desk-tickets","primary_owner":"desk-tickets"}"#).unwrap()
}

#[test]
fn t16_registration_preserves_account_limits_and_binds_only_the_reviewed_symbol() {
    for product in [Product::Spot, Product::Perpetual] {
        let (mut core, logical, mono) = fixture(product, "200");
        let limits = core.config().limits.clone();
        let id = InstrumentId::new("ETHUSDT").unwrap();
        let row = binding();
        let before = core.semantic_digest();
        for bad in [
            row.clone().set("base", Json::str("BTC")),
            row.clone().set("quote", Json::str("USDC")),
            row.clone().set("fee_upper_bps", Json::int(9)),
            row.clone().set("owner", Json::str("other")),
            row.clone()
                .set("max_position_notional", Json::str("999999")),
            row.clone().set("tick_size", Json::str("1")),
            row.clone().set("qty_step", Json::str("1")),
            row.clone().set("initial_margin_bps", Json::int(1)),
        ] {
            assert!(core
                .register_personal_market(&id, &bad, &logical, &mono)
                .is_err());
            assert_eq!(core.semantic_digest(), before);
        }
        assert!(core
            .register_personal_market(&id, &row, &logical, &mono)
            .unwrap());
        let registered = core.semantic_digest();
        assert!(!core
            .register_personal_market(&id, &row, &logical, &mono)
            .unwrap());
        let changed = row.clone().set("owner", Json::str("other"));
        assert!(core
            .register_personal_market(&id, &changed, &logical, &mono)
            .is_err());
        assert_eq!(core.semantic_digest(), registered);
        assert_eq!(core.instrument_base(&id).unwrap().as_str(), "ETH");
        assert_eq!(core.config().limits, limits);
        if product == Product::Perpetual {
            assert_eq!(core.perp_books()[&id].as_str(), "desk-tickets");
        }
        assert_eq!(core.orders().count(), 0);
    }
}

#[test]
fn t16_registered_spot_buy_obeys_the_position_cap_after_restore() {
    let eth = InstrumentId::new("ETHUSDT").unwrap();
    let terms = Json::parse(
        r#"{
        "schema":"myrmeon-order-request/2","request_id":"spot-switch","account_scope":"acct-sim",
        "book":"personal","origin":"PERSONAL","authorization_generation":1,"policy_version":1,
        "wait_policy":"UNTIL_DEADLINE","deadline_ns":"60000000000",
        "order":{"venue":"binance","product":"SPOT","instrument":"ETHUSDT","side":"BUY",
        "order_type":"LIMIT","time_in_force":"GTC","quantity_kind":"BASE","quantity":"1",
        "price":"100","max_order":"200","fee_upper_bps":10}}"#,
    )
    .unwrap();
    let confirmation = Json::object()
        .set("request_id", Json::str("spot-switch"))
        .set("terms_sha256", Json::str(Digest::of_json(&terms).hex()));
    for (cap, allowed) in [("100", true), ("99.99999999", false)] {
        let (mut core, t, m) = fixture(Product::Spot, cap);
        core.register_personal_market(&eth, &binding(), &t, &m)
            .unwrap();
        core.drain_events();
        let mut restored = EconomicCore::from_state_json(&core.to_state_json()).unwrap();
        assert_eq!(restored.semantic_digest(), core.semantic_digest());
        restored
            .submit_personal_request(&terms, &confirmation, &t, &m)
            .unwrap();
        let result = restored
            .admit_personal_request(
                "spot-switch",
                &strategy("desk-tickets"),
                1,
                Price::parse("100").unwrap(),
                &Default::default(),
                &t,
                &m,
            )
            .unwrap();
        let receipt = restored.personal_request("spot-switch").unwrap();
        assert_eq!(result.is_some(), allowed, "{receipt:?}");
        if let Some(order) = result {
            assert_eq!(order.instrument, eth);
        } else {
            assert_eq!(receipt.str_field("reason"), Ok("POSITION_LIMIT"));
            assert_eq!(restored.orders().count(), 0);
        }
    }
}
