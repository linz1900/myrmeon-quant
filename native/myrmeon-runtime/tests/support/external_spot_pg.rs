//! Phase 2a. The peer and the signed account inventory are independent of
//! the writer's missing B and the A-only local trade tape.
use super::*;

fn scan(cfg: &ServiceConfig) -> Json {
    BinanceTransport::controlled_spot_inventory(cfg).unwrap()
}

fn expect_refusal(f: &mut CoreFixture, evidence: &Json) {
    let before = f.core.semantic_digest();
    let queued = f.core.pending_event_count();
    assert!(f
        .core
        .observe_external_spot_order(evidence, &f.logical, &f.mono)
        .is_err());
    assert_eq!(f.core.semantic_digest(), before);
    assert_eq!(f.core.pending_event_count(), queued);
}

pub(super) fn observe(f: &mut CoreFixture, cfg: &ServiceConfig) {
    let evidence = scan(cfg);
    let wallet = evidence.get("wallet").unwrap();
    let order = &evidence.get("orders").unwrap().as_array().unwrap()[0];
    let changed = |field: &str, value| {
        evidence
            .clone()
            .set("orders", Json::array(vec![order.clone().set(field, value)]))
    };
    for invalid in [
        evidence
            .clone()
            .set("account", Json::str("different-account")),
        evidence.clone().set("native_account_uid", Json::int(42)),
        evidence.clone().set("venue", Json::str("different-venue")),
        evidence.clone().set("product", Json::str("PERPETUAL")),
        evidence.clone().set(
            "wallet",
            wallet.clone().set("openOrdersComplete", Json::Bool(false)),
        ),
        evidence.clone().set(
            "wallet",
            wallet.clone().set("nextCursor", Json::str("more")),
        ),
        evidence
            .clone()
            .set("wallet", wallet.clone().set("openOrderCount", Json::int(2))),
        evidence
            .clone()
            .set("orders", Json::array(vec![order.clone(), order.clone()])),
        changed("orderId", Json::Null),
        changed("symbol", Json::str("OTHER")),
        changed("orderListId", Json::int(4)),
        changed("executedQty", Json::str("0.1")),
        changed("status", Json::str("CANCELED")),
        changed("side", Json::str("SELL")),
    ] {
        expect_refusal(f, &invalid);
    }
    let ledger = f.core.ledger().to_state_json();
    let revision = f.core.financial_revision();
    assert_eq!(f.core.metrics().fills, 1);
    assert!(f
        .core
        .observe_external_spot_order(&evidence, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(f.core.seq(), 6);
    assert_eq!(f.core.financial_revision(), revision + 1);
    assert_eq!(f.core.ledger().to_state_json(), ledger);
    assert_eq!(f.core.metrics().fills, 1);
    assert_eq!(f.core.pending_event_count(), 1);
    assert!(!f
        .core
        .observe_external_spot_order(&evidence, &f.logical, &f.mono)
        .unwrap());
    // A changed amount or native ID cannot merge by alias, and a vanished
    // order cannot release even a zero-fill liability without terminal evidence.
    expect_refusal(f, &changed("price", Json::str("99")));
    expect_refusal(f, &changed("orderId", Json::int(9002)));
    expect_refusal(f, &evidence.clone().set("orders", Json::array(vec![])));
    assert!(f.core.begin_client_range_registration().is_err());
    assert_eq!(f.core.pending_event_count(), 1);
}

fn obligation(core: &EconomicCore, client: &str) {
    assert_eq!(core.external_order_obligations().len(), 1);
    assert!(core.has_unresolved_settlement());
    assert_eq!(core.shutdown_obligations().len(), 1);
    let row = core.external_order_obligations().next().unwrap();
    let key = row.get("native_key").unwrap();
    for (name, value) in [
        ("account", "acct-sim"),
        ("venue", "binance"),
        ("product", "SPOT"),
        ("instrument", "BTCUSDT"),
        ("native_id_type", "ORDER_ID"),
        ("native_id", "9001"),
    ] {
        assert_eq!(key.str_field(name), Ok(value));
    }
    assert_eq!(key.int_field("native_account_uid"), Ok(7819));
    for (name, value) in [
        ("attribution", "EXTERNAL"),
        ("execution_state", "OPEN"),
        ("native_status", "NEW"),
        ("current_client_id", client),
        ("original_qty", "1"),
        ("remaining_qty", "1"),
        ("cumulative_qty", "0"),
        ("asset", "USDT"),
        ("principal", "100"),
        ("fee_hold", "0.1"),
        ("required_hold", "100.1"),
        ("venue_lock_overlap", "100"),
        ("additional_hold", "0.1"),
        ("available_at_cut", "9699.7"),
    ] {
        assert_eq!(row.str_field(name), Ok(value), "{name}");
    }
    assert_eq!(row.get("original_client_id"), Some(&Json::Null));
    assert!(row.get("strategy").is_none());
    assert!(core.order_by_client_id(client).is_none());
    assert_eq!(core.metrics().fills, 1);
    assert_eq!(
        core.ledger()
            .allocated_reserved(&core.config().quote)
            .unwrap(),
        Cash::ZERO
    );
    assert_eq!(
        core.ledger().total(&core.config().quote).unwrap(),
        Cash::parse("9799.8").unwrap()
    );
}

pub(super) fn check(f: &mut CoreFixture, cfg: &ServiceConfig, client: &str, attempt: usize) {
    obligation(&f.core, client);
    let evidence = scan(cfg);
    let before = f.core.semantic_digest();
    assert!(!f
        .core
        .observe_external_spot_order(&evidence, &f.logical, &f.mono)
        .unwrap());
    assert_eq!(f.core.semantic_digest(), before);
    assert_eq!(f.core.pending_event_count(), 0);
    assert!(f.core.begin_client_range_registration().is_err());
    for image in [
        f.core.recovery_image().unwrap(),
        f.core.compact_recovery_image().unwrap(),
    ] {
        let loaded = EconomicCore::from_recovery_image(image).unwrap();
        obligation(&loaded, client);
        assert_eq!(loaded.semantic_digest(), before);
    }
    eprintln!("RV1 recovery={attempt} D=6 OPEN EXTERNAL native=9001 reserved=100.1 locked=100 extra=0.1 count=1 fills_added=0 full_and_compact=true");
}
