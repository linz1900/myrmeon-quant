//! Synthetic projection checks. The caller has already selected the order IDs.
use super::*;
use myrmeon_core::{
    core::{descriptor_for, EconomicCoreConfig, POSITION_RISK_VERSION},
    fixed::{Bps, Cash, Price},
    ids::{AssetId, ClientOrderId, InstrumentId, LogicalRunId, Side, VenueId},
    oms::{FillRecord, OrderState},
    risk::{CapitalAuthorization, RiskLimits},
};

pub(crate) fn fixture_core() -> EconomicCore {
    let config = EconomicCoreConfig {
        descriptor: descriptor_for(
            "fixture", "local-risk", Mode::Paper, "sim", "local-account", "BTCUSDT",
            Product::Spot, &["BTC", "USDT"],
        ).unwrap(),
        base: AssetId::new("BTC").unwrap(),
        quote: AssetId::new("USDT").unwrap(),
        fee_bps: Bps(10),
        limits: RiskLimits::default(),
        capital: CapitalAuthorization::fixed(Cash::parse("1000").unwrap()),
        client_namespace: "fixture".into(),
        logical_run: LogicalRunId::new("test-run").unwrap(),
        next_client_ordinal: 1,
        order_deadline_ns: 5_000_000_000,
        risk_contract_version: POSITION_RISK_VERSION.into(),
    };
    EconomicCore::new(config, TimelineId::new("fixture").unwrap()).unwrap()
}

pub(crate) fn fixture_order(index: u64, state: OrderState) -> OrderEntry {
    let mut order = OrderEntry::install(
        LogicalOrderId(Digest::of(&index.to_le_bytes())),
        ClientOrderId::new("fixture", index).unwrap(),
        StrategyId::new("fixture-strategy").unwrap(),
        VenueId::new("sim").unwrap(),
        InstrumentId::new("BTCUSDT").unwrap(),
        Product::Spot,
        Side::Buy,
        Price::parse("100").unwrap(),
        Cash::parse("2").unwrap(),
        Cash::parse("200").unwrap(),
        Cash::ZERO,
        1,
        i64::MAX,
        1,
    );
    order.state = state;
    if state.is_terminal() {
        order.reserved_cash = Cash::ZERO;
    }
    order
}

#[test]
fn e3_history_counts_terminal_residuals_once_without_reopening_orders() {
    let core = fixture_core();
    for slot in 0..3 {
        let mut order = fixture_order(70 + slot, OrderState::Canceled);
        assert!(!core.order_obligation_open(&order));
        let dust = Cash::from_raw(1);
        match slot {
            0 => order.reserved_cash = dust,
            1 => order.reserved_qty = dust,
            _ => order.reserved_fee = dust,
        }
        let refs = [(&order.id, &order)];
        let page = activity_page(
            Json::object().set("section", Json::str("orders")),
            &[], &core, &refs, &order.strategy, 0, 1,
        ).unwrap();
        let row = &page.get("data").unwrap().as_array().unwrap()[0];
        assert_eq!(row.str_field("state"), Ok("CANCELED"));
        assert_eq!(row.str_field("liability"), Ok("SETTLEMENT_PENDING"));
        assert_eq!(page.get("execution_metrics").unwrap().int_field("unresolved_orders"), Ok(1));
        assert!(!core.order_obligation_open(&order));
    }
}

#[test]
fn e3_history_metrics_include_last_page_exceptions_and_partial_fills() {
    let core = fixture_core();
    let mut partial = fixture_order(3, OrderState::PartiallyFilled);
    partial.filled_qty = Cash::parse("1").unwrap();
    partial.fills.push(FillRecord {
        claim_position: None,
        gross_quote: None,
        native_trade_id: "trade-1".into(),
        fill_digest: Digest::of(b"fill"),
        qty: partial.filled_qty,
        price: partial.price,
        fee: Cash::ZERO,
        fee_asset: AssetId::new("USDT").unwrap(),
        at_ns: 2,
        order_transaction_ns: None,
        trade_occurrence_ns: None,
        venue_order_id: "venue-3".into(),
        source_report_digest: Digest::of(b"report"),
    });
    let orders = [
        fixture_order(1, OrderState::Acked),
        fixture_order(2, OrderState::Canceled),
        partial,
        fixture_order(4, OrderState::Rejected),
        fixture_order(5, OrderState::ProvenNotSent),
        fixture_order(6, OrderState::Unknown),
    ];
    let refs: Vec<_> = orders.iter().map(|order| (&order.id, order)).collect();
    let read = |section: &str, offset, len| {
        activity_page(
            Json::object().set("section", Json::str(section)),
            &[], &core, &refs[..len], &orders[0].strategy, offset, 2,
        ).unwrap()
    };
    let first = read("orders", 0, 6);
    let totals = first.get("execution_metrics").unwrap();
    assert_eq!(first.int_field("next_offset"), Ok(2));
    assert_eq!(totals.int_field("orders"), Ok(6));
    assert_eq!(totals.int_field("unknown_orders"), Ok(1));
    assert_eq!(totals.int_field("failed_orders"), Ok(2));
    assert_eq!(totals.int_field("partially_filled_orders"), Ok(1));
    assert_eq!(totals.int_field("unresolved_orders"), Ok(3));
    assert_eq!(totals.int_field("fills"), Ok(1));
    let last = read("orders", 4, 6);
    assert_eq!(last.get("next_offset"), Some(&Json::Null));
    assert_eq!(last.get("execution_metrics"), Some(totals));
    let rows = last.get("data").unwrap().as_array().unwrap();
    assert_eq!(rows[1].str_field("state"), Ok("UNKNOWN"));
    let beyond = read("orders", 6, 6);
    assert_eq!(beyond.get("data"), Some(&Json::array(vec![])));
    assert_eq!(beyond.get("execution_metrics"), Some(totals));
    let fills = read("fills", 0, 6);
    assert_eq!(fills.get("execution_metrics"), Some(totals));
    let rows = fills.get("data").unwrap().as_array().unwrap();
    assert_eq!(rows[0].str_field("order_id").unwrap(), orders[2].id.hex());
    let empty = read("orders", 0, 0);
    assert_eq!(empty.get("execution_metrics").unwrap().int_field("orders"), Ok(0));
    // A different selection under the very same strategy has its own totals.
    let subset = read("orders", 0, 2);
    let totals = subset.get("execution_metrics").unwrap();
    assert_eq!(totals.int_field("orders"), Ok(2));
    assert_eq!(totals.int_field("unknown_orders"), Ok(0));
    assert_eq!(totals.int_field("failed_orders"), Ok(0));
}
