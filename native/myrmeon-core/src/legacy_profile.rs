//! Historical 2.1 lane bindings. Keep the original acceptance surface for
//! previously opaque venues. No alias infers a native adapter, permissions,
//! transport or product. Local delayed profiles use a separate versioned reader.

use crate::core::EconomicCoreConfig;
use crate::event::SpotFeePolicy;
use crate::ids::Product;
use crate::{EconError, Mode, Result};

/// Exact native names matter here. A unit-validation alias is not proof that
/// a historical ticket format or a native settlement feed is available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarketBindings {
    Symbols,
    Outcomes,
    None,
}

/// An immutable selection rederived on construction and checkpoint restore.
/// Never serialize this derived cache into historical state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LegacyProfile {
    pub(crate) markets: MarketBindings,
    product: Product,
}

impl LegacyProfile {
    pub(crate) fn resolve(config: &EconomicCoreConfig) -> Result<Self> {
        let d = &config.descriptor;
        validate_instrument_assets(
            d.venue.as_str(),
            d.product,
            d.instrument.as_str(),
            config.base.as_str(),
            config.quote.as_str(),
        )?;
        if !d.settlement_assets.contains(&config.quote)
            || d.product != Product::Perpetual && !d.settlement_assets.contains(&config.base)
        {
            return Err(EconError::InvalidInput(
                "execution assets outside the domain's approved settlement assets".into(),
            ));
        }

        let markets = match d.venue.as_str() {
            "binance" => MarketBindings::Symbols,
            "polymarket" => MarketBindings::Outcomes,
            _ => MarketBindings::None,
        };
        Ok(Self {
            markets,
            product: d.product,
        })
    }

    // Keep fee checks after historical risk validation for error precedence.
    pub(crate) fn check_fees(self, config: &EconomicCoreConfig) -> Result<()> {
        if self.product != Product::Spot && config.descriptor.spot_fees != SpotFeePolicy::Quote {
            return Err(EconError::Unsupported(
                "this product requires quote-denominated fees",
            ));
        }
        if let SpotFeePolicy::Third {
            asset,
            max_per_order,
        } = &config.descriptor.spot_fees
        {
            if asset == &config.base
                || asset == &config.quote
                || !max_per_order.is_positive()
                || !config.descriptor.settlement_assets.contains(asset)
            {
                return Err(EconError::InvalidInput(
                    "invalid third-asset fee authorization".into(),
                ));
            }
        }

        Ok(())
    }

    pub(crate) fn margined(self) -> bool {
        self.product == Product::Perpetual
    }

    pub(crate) fn spot_payments(self, mode: Mode) -> bool {
        mode == Mode::Live
            && self.product == Product::Spot
            && self.markets == MarketBindings::Symbols
    }

    pub(crate) fn claim_evidence(self, mode: Mode) -> bool {
        mode.uses_native_venue()
            && self.product == Product::PredictionClaim
            && self.markets == MarketBindings::Outcomes
    }

    pub(crate) fn posting_product(self, original: Product, staged: Product) -> Result<Product> {
        if original != self.product || staged != self.product {
            return Err(EconError::Conflict {
                what: "fill product outside resolved domain",
            });
        }
        Ok(self.product)
    }
}

/// Validate the operator's settlement units against the execution product and the
/// reference markets shipped with this application. Custom venue identifiers are
/// opaque. Venue metadata and recorded instrument rules can further constrain a lane.
pub fn validate_instrument_assets(
    venue: &str,
    product: Product,
    instrument: &str,
    base: &str,
    quote: &str,
) -> Result<()> {
    if base == quote {
        return Err(EconError::InvalidInput(
            "base and quote must be distinct settlement assets".into(),
        ));
    }
    let binance = matches!(
        venue,
        "binance" | "binance-spot" | "binance-usdm" | "binance-perp"
    );
    let product_matches = match venue {
        "binance-spot" | "sim-spot" => product == Product::Spot,
        "binance-usdm" | "binance-perp" | "sim-perp" => product == Product::Perpetual,
        "binance" => product != Product::PredictionClaim,
        "polymarket" => product == Product::PredictionClaim,
        _ => true,
    };
    if !product_matches {
        return Err(EconError::InvalidInput(format!(
            "execution product does not match venue {venue}"
        )));
    }
    if product == Product::PredictionClaim {
        if base != instrument || quote != "pUSD" {
            return Err(EconError::InvalidInput(
                "prediction claim requires its bound outcome inventory and pUSD".into(),
            ));
        }
        return Ok(());
    }
    let simulated = matches!(venue, "sim" | "sim-spot" | "sim-perp");
    if binance || simulated {
        let known = match instrument {
            "BTCUSDT" => Some(("BTC", "USDT")),
            "ETHUSDT" => Some(("ETH", "USDT")),
            "BTCUSDT-PERP" if simulated && product == Product::Perpetual => Some(("BTC", "USDT")),
            "BTCUSDT-PERP" if simulated => {
                return Err(EconError::InvalidInput(
                    "perpetual instrument in a spot lane".into(),
                ))
            }
            _ => None,
        };
        if known.is_some_and(|units| units != (base, quote))
            || binance && instrument != format!("{base}{quote}")
        {
            return Err(EconError::InvalidInput(format!(
                "asset binding disagrees with {venue} {instrument}"
            )));
        }
    }
    Ok(())
}
