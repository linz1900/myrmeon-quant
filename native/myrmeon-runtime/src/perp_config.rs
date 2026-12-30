//! Shared operator and research inputs. Durable margins are decoded separately.
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::ids::Product;
use myrmeon_core::json::Json;
use myrmeon_core::perp::PerpMarginParams;

fn check_units_and_rates(block: &Json) -> Result<()> {
    // Linear quantities already denote base units. Silently discarding a
    // contract size here changes the exposure, margin and close proceeds.
    for field in ["contract_multiplier", "contract_size", "multiplier"] {
        if block.get(field).is_some() {
            return Err(EconError::InvalidInput(format!(
                "unsupported {field} for linear perpetuals, supply quantities in base units"
            )));
        }
    }
    for field in ["initial_margin_bps", "maintenance_margin_bps"] {
        if block.get(field).is_some() {
            return Err(EconError::InvalidInput(format!(
                "perpetual margin settings belong in perp.{field}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn margin(product: Product, root: &Json, domain: &Json) -> Result<PerpMarginParams> {
    let outer = root.get("perp");
    let inner = domain.get("perp");
    if outer.zip(inner).is_some_and(|(a, b)| a != b) {
        return Err(EconError::InvalidInput(
            "conflicting domain and service perpetual margin requirements".into(),
        ));
    }
    if product == Product::Perpetual {
        check_units_and_rates(root)?;
        check_units_and_rates(domain)?;
        for book in domain.config_array("spot_instruments")?.into_iter().flatten() {
            check_units_and_rates(book)?;
            if book.get("perp").is_some() {
                return Err(EconError::Unsupported(
                    "fixed perpetual books share one margin policy",
                ));
            }
        }
    }
    PerpMarginParams::configured(product, outer.or(inner))
}
