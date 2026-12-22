mod common;

use common::*;
use myrmeon_core::core::{validate_instrument_assets, EconomicCore};
use myrmeon_core::event::{ApprovedOrderRef, SpotFeePolicy, VenueReportKind};
use myrmeon_core::ids::{Mode, Product, Side, VenueId};
use myrmeon_core::{Cash, Json};

fn cash(s: &str) -> Cash {
    Cash::parse(s).unwrap()
}

fn order(f: &mut Fixture, slot: u32, side: Side, qty: &str, price: &str) -> ApprovedOrderRef {
    let d = &f.core.config().descriptor;
    let mut p = make_proposal(
        f,
        &f.strategy,
        slot,
        side,
        price,
        qty,
        d.product,
        d.instrument.as_str(),
    );
    p.trigger_key.mode = d.mode;
    p.decision_key.trigger_digest = p.trigger_key.digest();
    let receipt = f.core.admit(&p, &f.logical, &f.mono, None).unwrap();
    receipt
        .order_refs
        .first()
        .unwrap_or_else(|| panic!("slot {slot}: {:?}", receipt.disposition))
        .clone()
}

fn post(
    f: &mut Fixture,
    order: &ApprovedOrderRef,
    qty: &str,
    price: &str,
    fee: &str,
    unit: &str,
    trade: &str,
) {
    let instrument = f.core.config().descriptor.instrument.as_str();
    let mut fill = fill_report(
        f,
        order,
        VenueReportKind::Filled,
        qty,
        price,
        fee,
        trade,
        instrument,
    );
    fill.fee_asset = asset(unit);
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
    f.core.apply_report(&fill, &f.logical, &f.mono).unwrap();
}

fn pnl(f: &Fixture) -> Json {
    f.core.realized_performance(&f.strategy).unwrap()
}

fn check(view: &Json, expected: [(&str, &str); 5]) {
    for (key, value) in expected {
        assert_eq!(view.str_field(key).unwrap(), value, "{key}");
    }
    assert_eq!(view.get("realized_pnl"), view.get("net_realized_pnl"));
}

#[test]
fn actual_consideration_has_one_projection_across_all_driver_modes() {
    for product in [Product::Spot, Product::Perpetual] {
        let mut reference = None;
        for mode in [
            Mode::Backtest,
            Mode::Paper,
            Mode::LiveControlled,
            Mode::Live,
        ] {
            let mut f = spot_core();
            let mut cfg = config(product, "BTCUSDT");
            cfg.descriptor.mode = mode;
            f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
            f.core.install_balance(&asset("USDT"), cash("500")).unwrap();
            f.core
                .allocate(&f.strategy, &asset("USDT"), cash("500"))
                .unwrap();
            for (index, (side, price, fee)) in
                [(Side::Buy, "100", "1"), (Side::Sell, "101.5", "1.015")]
                    .into_iter()
                    .enumerate()
            {
                let id = order(&mut f, index as u32 + 1, side, "1", price);
                let mut report = fill_report(
                    &f,
                    &id,
                    VenueReportKind::Filled,
                    "1",
                    price,
                    fee,
                    &format!("trade-{index}"),
                    "BTCUSDT",
                );
                if mode.requires_native_consideration(product) {
                    report.gross_quote = Some(cash(price));
                }
                f.core.apply_report(&report, &f.logical, &f.mono).unwrap();
            }
            let row = pnl(&f);
            assert_eq!(row.str_field("gross_realized_pnl").unwrap(), "1.5");
            assert_eq!(row.str_field("net_realized_pnl").unwrap(), "-0.515");
            if let Some(expected) = &reference {
                assert_eq!(&row, expected);
            } else {
                reference = Some(row);
            }
        }
    }
}

#[test]
fn fifo_matches_buy_fees_only_as_each_lot_is_sold() {
    let mut f = spot_core();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("1000"))
        .unwrap();
    let opening = f.core.to_state_json();
    let first = order(&mut f, 1, Side::Buy, "2", "100");
    post(&mut f, &first, "2", "100", "2", "USDT", "first");
    let second = order(&mut f, 2, Side::Buy, "1", "110");
    post(&mut f, &second, "1", "110", "3", "USDT", "second");
    assert_eq!(pnl(&f).str_field("realized_fees").unwrap(), "0");
    assert_eq!(pnl(&f).get("closed_entry_cost"), Some(&Json::Null));
    let sell = order(&mut f, 3, Side::Sell, "1", "101.5");
    post(&mut f, &sell, "1", "101.5", "1.015", "USDT", "reduce");
    let view = pnl(&f);
    assert_eq!(view.str_field("closed_entry_cost").unwrap(), "100");
    check(
        &view,
        [
            ("gross_realized_pnl", "1.5"),
            ("realized_buy_fees", "1"),
            ("realized_sell_fees", "1.015"),
            ("realized_fees", "2.015"),
            ("net_realized_pnl", "-0.515"),
        ],
    );
    let replay = f.core.drain_events();
    let mut restored = EconomicCore::from_state_json(&opening).unwrap();
    restored.replay_events(&replay).unwrap();
    assert_eq!(restored.realized_performance(&f.strategy).unwrap(), view);
    f.core = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let close = order(&mut f, 4, Side::Sell, "2", "120");
    post(&mut f, &close, "2", "120", "2.4", "USDT", "close");
    check(
        &pnl(&f),
        [
            ("gross_realized_pnl", "31.5"),
            ("realized_buy_fees", "5"),
            ("realized_sell_fees", "3.415"),
            ("realized_fees", "8.415"),
            ("net_realized_pnl", "23.085"),
        ],
    );
    assert_eq!(
        f.core
            .ledger()
            .strategy(&f.strategy)
            .unwrap()
            .assets
            .total(&asset("USDT"))
            .unwrap(),
        cash("1023.085")
    );
}

#[test]
fn base_fee_is_valued_once_and_third_fees_remain_in_their_own_units() {
    for policy in [
        SpotFeePolicy::Base,
        SpotFeePolicy::Third {
            asset: asset("BNB"),
            max_per_order: cash("0.1"),
        },
    ] {
        let mut f = spot_core();
        let mut cfg = f.core.config().clone();
        cfg.descriptor.spot_fees = policy.clone();
        cfg.descriptor.settlement_assets.push(asset("BNB"));
        f.core = EconomicCore::new(cfg, f.timeline.clone()).unwrap();
        for (unit, quantity) in [("USDT", "500"), ("BNB", "1")] {
            f.core
                .install_balance(&asset(unit), cash(quantity))
                .unwrap();
            f.core
                .allocate(&f.strategy, &asset(unit), cash(quantity))
                .unwrap();
        }
        let base_fee = policy == SpotFeePolicy::Base;
        let unit = if base_fee { "BTC" } else { "BNB" };
        let buy = order(&mut f, 1, Side::Buy, "1", "100");
        post(&mut f, &buy, "1", "100", "0.01", unit, "open");
        assert_eq!(pnl(&f).str_field("net_realized_pnl").unwrap(), "0");
        let sell = order(&mut f, 2, Side::Sell, "0.495", "110");
        post(&mut f, &sell, "0.495", "110", "0.005", unit, "reduce");
        let view = pnl(&f);
        if base_fee {
            check(
                &view,
                [
                    ("gross_realized_pnl", "5"),
                    ("realized_buy_fees", "0.5050505"),
                    ("realized_sell_fees", "0.55"),
                    ("realized_fees", "1.0550505"),
                    ("net_realized_pnl", "3.9449495"),
                ],
            );
        } else {
            assert_eq!(view.str_field("gross_realized_pnl").unwrap(), "4.95");
            assert_eq!(view.get("net_realized_pnl"), Some(&Json::Null));
            assert_eq!(view.get("realized_fees"), Some(&Json::Null));
            assert_eq!(
                view.get("realized_fees_by_asset")
                    .unwrap()
                    .as_array()
                    .unwrap()[0]
                    .str_field("amount")
                    .unwrap(),
                "0.00995"
            );
        }
        let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
        assert_eq!(restored.realized_performance(&f.strategy).unwrap(), view);
    }
}

#[test]
fn actual_perp_flip_attributes_fees_to_closed_and_residual_units_in_installation_order() {
    let mut f = perp_core();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("1000"))
        .unwrap();
    let opening = f.core.to_state_json();
    // A reported cancel releases the opening short. The actual late execution
    // arrives after another order has opened a long and crosses through flat.
    let sell = order(&mut f, 1, Side::Sell, "3", "120");
    let mut cancel = fill_report(
        &f,
        &sell,
        VenueReportKind::Canceled,
        "0",
        "120",
        "0",
        "unused",
        "BTCUSDT-PERP",
    );
    cancel.native_trade_id = None;
    f.core.apply_report(&cancel, &f.logical, &f.mono).unwrap();
    let buy = order(&mut f, 2, Side::Buy, "2", "100");
    post(&mut f, &buy, "2", "100", "2", "USDT", "open");
    post(&mut f, &sell, "3", "120", "3.6", "USDT", "flip");
    check(
        &pnl(&f),
        [
            ("gross_realized_pnl", "40"),
            ("realized_buy_fees", "2"),
            ("realized_sell_fees", "2.4"),
            ("realized_fees", "4.4"),
            ("net_realized_pnl", "35.6"),
        ],
    );
    let events = f.core.drain_events();
    let direct = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    let mut journal = EconomicCore::from_state_json(&opening).unwrap();
    journal.replay_events(&events).unwrap();
    assert_eq!(
        direct.realized_performance(&f.strategy).unwrap(),
        journal.realized_performance(&f.strategy).unwrap()
    );
    // Missing entry fees would change the next close. Require a complete snapshot.
    assert_snapshot_field_rejected(
        &f.core, &["perp", "strategies", "0", "positions", "0"], "open_entry_fees", None,
    );
    f.core = direct;
    let half = order(&mut f, 3, Side::Buy, "0.5", "110");
    post(&mut f, &half, "0.5", "110", "0.55", "USDT", "half");
    check(
        &pnl(&f),
        [
            ("gross_realized_pnl", "45"),
            ("realized_buy_fees", "2.55"),
            ("realized_sell_fees", "3"),
            ("realized_fees", "5.55"),
            ("net_realized_pnl", "39.45"),
        ],
    );
}

#[test]
fn asset_binding_follows_product_reference_and_preserves_opaque_symbols() {
    for (product, venue, symbol, base, quote) in [
        (Product::Spot, "sim", "opaque-spot-42", "USDT", "USDT"),
        (Product::Spot, "binance-spot", "BTCUSDT", "BT", "CUSDT"),
        (Product::Perpetual, "binance-spot", "BTCUSDT", "BTC", "USDT"),
        (Product::Spot, "binance-usdm", "BTCUSDT", "BTC", "USDT"),
        (
            Product::PredictionClaim,
            "polymarket",
            "claim-123",
            "BTC",
            "USDT",
        ),
    ] {
        assert!(validate_instrument_assets(venue, product, symbol, base, quote).is_err());
    }
    assert!(
        validate_instrument_assets("custom", Product::Spot, "opaque-spot-42", "X", "Y").is_ok()
    );
    assert!(validate_instrument_assets(
        "polymarket",
        Product::PredictionClaim,
        "claim-123",
        "claim-123",
        "pUSD"
    )
    .is_ok());
    for mode in [Mode::Paper, Mode::Backtest, Mode::Live] {
        let mut cfg = config(Product::Spot, "BTCUSDT");
        cfg.descriptor.mode = mode;
        cfg.descriptor.venue = VenueId::new("binance").unwrap();
        cfg.base = asset("USDT");
        assert!(EconomicCore::new(cfg, spot_core().timeline).is_err());
    }
}

#[test]
fn unsettled_nonquote_perp_receipt_cannot_hide_behind_zero_performance() {
    let mut f = perp_core();
    f.core
        .allocate(&f.strategy, &asset("USDT"), cash("500"))
        .unwrap();
    let buy = order(&mut f, 1, Side::Buy, "1", "100");
    post(&mut f, &buy, "1", "100", "1", "USDT", "entry");
    let sell = order(&mut f, 2, Side::Sell, "1", "110");
    let mut receipt = fill_report(
        &f,
        &sell,
        VenueReportKind::Filled,
        "1",
        "110",
        "0.003",
        "close",
        "BTCUSDT-PERP",
    );
    receipt.fee_asset = asset("BNB");
    assert!(f.core.apply_report(&receipt, &f.logical, &f.mono).is_err());
    assert!(f.core.has_unresolved_settlement());
    let value = pnl(&f);
    assert_eq!(value.get("gross_realized_pnl"), Some(&Json::Null));
    assert_eq!(value.get("net_realized_pnl"), Some(&Json::Null));
    assert_eq!(value.int_field("pending_fill_count").unwrap(), 1);
    assert_eq!(
        value
            .get("pending_fees_by_asset")
            .unwrap()
            .canonical_string(),
        r#"[{"amount":"0.003","asset":"BNB"}]"#
    );
    assert_eq!(
        value.get("unavailable_reasons").unwrap().canonical_string(),
        r#"["FILL_PENDING_SETTLEMENT"]"#
    );
    let restored = EconomicCore::from_state_json(&f.core.to_state_json()).unwrap();
    assert_eq!(restored.realized_performance(&f.strategy).unwrap(), value);
    assert_eq!(value.str_field("fees_paid").unwrap(), "1");
}
