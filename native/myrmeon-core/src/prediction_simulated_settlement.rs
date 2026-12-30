//! One simulated claim, owner and observation. Keep the historical Backtest
//! identity. PAPER Replay observations also identify the outcome and run.
use super::*;

fn mismatch() -> EconError {
    EconError::InvalidInput("inconsistent simulated prediction settlement".into())
}

impl EconomicCore {
    pub(super) fn simulated_redemption_id(
        &self,
        fact: &Json,
        at: Option<&LogicalTime>,
    ) -> Result<Digest> {
        let domain = &self.config.descriptor;
        if !matches!(domain.mode, Mode::Backtest | Mode::Paper)
            || domain.product != Product::PredictionClaim
        {
            return Err(EconError::Unsupported(
                "simulated prediction settlement outside a simulated claim",
            ));
        }
        fact.config_fields(
            "simulated settlement",
            &["simulated_settlement_id", "resolution_observation", "legs"],
        )?;
        let resolution = fact.get("resolution_observation").ok_or_else(mismatch)?;
        let namespace = if domain.mode == Mode::Paper {
            resolution.config_fields(
                "PAPER Replay resolution",
                &["available_at_ns", "payout_per_share", "evidence", "instrument", "logical_run", "timeline"],
            )?;
            if domain.venue.as_str() != "polymarket"
                || self.config.quote.as_str() != "pUSD"
                || self.config.base.as_str() != domain.instrument.as_str()
                || resolution.str_field("instrument")? != domain.instrument.as_str()
                || resolution.str_field("logical_run")? != self.config.logical_run.as_str()
                || resolution.str_field("timeline")? != self.timeline.as_str()
            {
                return Err(mismatch());
            }
            "PAPER_REPLAY_PREDICTION_SETTLEMENT"
        } else {
            resolution.config_fields(
                "resolution observation",
                &["available_at_ns", "payout_per_share", "evidence"],
            )?;
            "BACKTEST_PREDICTION_SETTLEMENT"
        };
        let visible = resolution.int_field("available_at_ns")?;
        let rate = Cash::parse(resolution.str_field("payout_per_share")?)?;
        let observed = Digest::of_json(resolution).hex();
        if resolution.str_field("evidence")?.trim().is_empty()
            || rate.is_negative()
            || rate.raw() > crate::fixed::SCALE
            || fact.str_field("simulated_settlement_id")? != observed
            || at.is_some_and(|t| t.timeline_id != self.timeline || t.ticks_ns != visible)
        {
            return Err(mismatch());
        }
        let id = Digest::of_json(&Json::array(vec![
            Json::str(namespace),
            Json::str(observed),
        ]));
        let [leg] = array(fact, "legs")? else {
            return Err(mismatch());
        };
        leg.config_fields(
            "simulated settlement leg",
            &[
                "instrument",
                "collateral_asset",
                "fee_asset",
                "fee",
                "burned_shares",
                "received",
                "owners",
            ],
        )?;
        let [owner] = array(leg, "owners")? else {
            return Err(mismatch());
        };
        owner.config_fields("simulated settlement owner", &["strategy", "shares"])?;
        let strategy = StrategyId::new(owner.str_field("strategy")?)?;
        let book = self.ledger.strategy(&strategy).ok_or_else(mismatch)?;
        let shares = Cash::parse(leg.str_field("burned_shares")?)?;
        if !shares.is_positive()
            || leg.str_field("instrument")? != domain.instrument.as_str()
            || leg.str_field("collateral_asset")? != self.config.quote.as_str()
            || leg.str_field("fee_asset")? != self.config.quote.as_str()
            || leg.str_field("fee")? != "0"
            || leg.str_field("burned_shares")? != shares.to_canonical()
            || owner.str_field("shares")? != shares.to_canonical()
        {
            return Err(mismatch());
        }
        let proceeds = scale_ratio(shares, rate.raw(), crate::fixed::SCALE, false)?;
        if leg.str_field("received")? != proceeds.to_canonical() {
            return Err(mismatch());
        }

        // A checkpoint or identical redelivery sees the post-burn book.
        // Only a new posting and its Journal replay have the pre-burn lots.
        if at.is_some() && !self.applied_redemptions.contains_key(&id) {
            let base = &self.config.base;
            if book.assets.total(base)? != shares
                || book.assets.balance(base).free != shares
                || book.lot_qty(base)? != shares
                || self.orders.values().any(|order| {
                    self.order_obligation_open(order)
                        || order.fills.iter().any(|fill| fill.at_ns > visible)
                })
            {
                return Err(mismatch());
            }
        }
        Ok(id)
    }
}
