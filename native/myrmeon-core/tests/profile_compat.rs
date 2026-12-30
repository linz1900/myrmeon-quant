//! Legacy configuration acceptance at the public economic boundary.

#[rustfmt::skip]
mod common;

use common::{asset, config};
use myrmeon_core::core::{
    validate_instrument_assets as validate, EconomicCore, EconomicCoreConfig,
};
use myrmeon_core::event::SpotFeePolicy;
use myrmeon_core::ids::Product::{Perpetual, PredictionClaim, Spot};
use myrmeon_core::time::TimelineId;
use myrmeon_core::{Cash, EconError, InstrumentId, Result, VenueId};

#[test]
fn legacy_product_and_unit_bindings() -> Result<()> {
    for (venue, product, symbol, base, quote) in [
        ("binance", Spot, "BTCUSDT", "BTC", "USDT"),
        ("binance", Perpetual, "BTCUSDT", "BTC", "USDT"),
        ("binance-spot", Spot, "SOLUSDT", "SOL", "USDT"),
        ("binance-usdm", Perpetual, "ETHUSDT", "ETH", "USDT"),
        ("binance-perp", Perpetual, "BTCUSDT", "BTC", "USDT"),
        ("sim-spot", Spot, "local", "BTC", "USD"),
        ("sim-perp", Perpetual, "BTCUSDT-PERP", "BTC", "USDT"),
        ("sim", Perpetual, "BTCUSDT", "BTC", "USDT"),
        ("polymarket", PredictionClaim, "YES", "YES", "pUSD"),
        ("opaque", Spot, "BTCUSDT", "X", "USD"),
        ("opaque", Spot, "BTCUSDT-PERP", "X", "USD"),
    ] {
        validate(venue, product, symbol, base, quote)?;
    }
    for (venue, product, symbol, base, quote) in [
        ("binance", PredictionClaim, "YES", "YES", "pUSD"),
        ("binance-spot", Perpetual, "BTCUSDT", "BTC", "USDT"),
        ("binance-usdm", Spot, "BTCUSDT", "BTC", "USDT"),
        ("binance-perp", Spot, "BTCUSDT", "BTC", "USDT"),
        ("binance", Spot, "SOLUSD", "SOL", "USDT"),
        ("binance", Spot, "BTCUSDT", "BTCU", "SDT"),
        ("sim", Spot, "BTCUSDT-PERP", "BTC", "USDT"),
        ("sim-spot", Perpetual, "BTCUSDT", "BTC", "USDT"),
        ("sim-perp", Spot, "BTCUSDT", "BTC", "USDT"),
        ("sim-perp", Perpetual, "BTCUSDT-PERP", "BTC", "USD"),
        ("sim", Spot, "ETHUSDT", "BTC", "USDT"),
        ("polymarket", Spot, "YES", "YES", "pUSD"),
        ("polymarket", PredictionClaim, "YES", "NO", "pUSD"),
        ("polymarket", PredictionClaim, "YES", "YES", "USD"),
        ("opaque", PredictionClaim, "YES", "NO", "pUSD"),
        ("opaque", Spot, "X", "USD", "USD"),
    ] {
        assert!(
            matches!(
                validate(venue, product, symbol, base, quote),
                Err(EconError::InvalidInput(_))
            ),
            "{venue} {product:?} {symbol} {base}/{quote}"
        );
    }
    Ok(())
}

fn open(cfg: EconomicCoreConfig) -> Result<EconomicCore> {
    EconomicCore::new(cfg, TimelineId::new("profile-test")?)
}

#[test]
fn constructor_preserves_venue_scope_and_margin_settlement() -> Result<()> {
    let mut cfg = config(Spot, "BTCUSDT");
    cfg.base = asset("X");
    cfg.descriptor.settlement_assets = vec![asset("X"), asset("USDT")];
    cfg.descriptor.venue = VenueId::new("opaque")?;
    open(cfg.clone())?;
    cfg.descriptor.venue = VenueId::new("binance-spot")?;
    assert!(matches!(open(cfg), Err(EconError::InvalidInput(_))));

    let mut cfg = config(Spot, "BTCUSDT");
    cfg.descriptor.settlement_assets = vec![asset("USDT")];
    assert!(matches!(open(cfg.clone()), Err(EconError::InvalidInput(_))));
    cfg.descriptor.product = Perpetual;
    cfg.descriptor.venue = VenueId::new("binance-usdm")?;
    open(cfg.clone())?;
    cfg.descriptor.settlement_assets = vec![asset("BTC")];
    assert!(matches!(open(cfg), Err(EconError::InvalidInput(_))));
    Ok(())
}

#[test]
fn historical_strategy_cap_does_not_authorize_an_account_cap() -> Result<()> {
    let mut cfg = config(Spot, "BTCUSDT");
    cfg.limits.max_position_notional = Cash::parse("100")?;
    open(cfg.clone())?;
    cfg.limits.max_account_position_notional = Cash::parse("200")?;
    assert!(matches!(open(cfg.clone()), Err(EconError::InvalidInput(_))));
    cfg.risk_contract_version = "myrmeon-risk/2".into();
    open(cfg)?;
    Ok(())
}

#[test]
fn third_fee_asset_requires_explicit_spot_authorization() -> Result<()> {
    let mut cfg = config(Spot, "BTCUSDT");
    let cap = Cash::parse("1")?;
    cfg.descriptor.spot_fees = SpotFeePolicy::Third {
        asset: asset("BNB"),
        max_per_order: cap,
    };
    assert!(matches!(open(cfg.clone()), Err(EconError::InvalidInput(_))));
    cfg.descriptor.settlement_assets.push(asset("BNB"));
    let mut core = open(cfg.clone())?;
    assert!(core
        .install_spot_instrument(InstrumentId::new("BNBUSDT")?, asset("BNB"))
        .is_err());
    core.install_spot_instrument(InstrumentId::new("ETHUSDT")?, asset("ETH"))?;
    for (name, max_per_order) in [("BTC", cap), ("USDT", cap), ("BNB", Cash::ZERO)] {
        let mut bad = cfg.clone();
        bad.descriptor.spot_fees = SpotFeePolicy::Third {
            asset: asset(name),
            max_per_order,
        };
        assert!(matches!(open(bad), Err(EconError::InvalidInput(_))));
    }
    cfg.descriptor.product = Perpetual;
    assert!(matches!(open(cfg), Err(EconError::Unsupported(_))));
    Ok(())
}
