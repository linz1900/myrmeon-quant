//! Verified market bindings are replayable independently of an execution grant.
use super::*;

impl EconomicCore {
    fn check_personal_market(&self, id: &InstrumentId, row: &Json) -> Result<AssetId> {
        let d = &self.config.descriptor;
        let bad = || EconError::Unsupported("invalid personal market binding");
        if !d.mode.uses_native_venue() || self.instrument_base(id).is_some() || self.perp_hedge_mode
        {
            return Err(bad());
        }
        let fee = Bps::new(row.int_field("fee_upper_bps")?)?;
        let base = match (d.venue.as_str(), d.product) {
            ("polymarket", Product::PredictionClaim) => {
                row.config_fields(
                    "market_spec",
                    &["market", "asset_id", "tick_size", "fee_upper_bps"],
                )?;
                let tick = Price::parse(row.str_field("tick_size")?)?;
                if !id.as_str().starts_with("pm.")
                    || !tick.is_positive()
                    || tick.raw() >= 100_000_000
                    || row.str_field("asset_id")?.is_empty()
                    || row.get("market").and_then(Json::as_object).is_none()
                    || self
                        .personal_markets
                        .values()
                        .any(|m| m.get("asset_id") == row.get("asset_id"))
                {
                    return Err(bad());
                }
                // The primary claim and this candidate both count.
                let total = self.additional_spot_bases.len() + 2;
                if total > 576 {
                    return Err(EconError::LimitExceeded {
                        rule: "polymarket_combined_claims",
                        limit: "576".into(),
                        observed: total.to_string(),
                    });
                }
                AssetId::new(id.as_str())?
            }
            ("binance", Product::Spot | Product::Perpetual) => {
                row.config_fields(
                    "market_spec",
                    &["base", "quote", "fee_upper_bps", "owner", "primary_owner"],
                )?;
                let owner = StrategyId::new("desk-tickets")?;
                if row.str_field("owner")? != owner.as_str()
                    || row.str_field("primary_owner")? != owner.as_str()
                    || row.str_field("quote")? != self.config.quote.as_str()
                    || fee != self.config.fee_bps
                    || self.additional_spot_bases.len() >= 63
                    || self.is_perp()
                        && (self.perp_owners.contains_key(id)
                            || self
                                .perp_owners
                                .get(&d.instrument)
                                .is_some_and(|old| old != &owner)
                            || self.perp_owners.is_empty()
                                && self.ledger.strategies().any(|(s, _)| s != &owner))
                {
                    return Err(bad());
                }
                AssetId::new(row.str_field("base")?)?
            }
            _ => return Err(bad()),
        };
        validate_instrument_assets(
            d.venue.as_str(),
            d.product,
            id.as_str(),
            base.as_str(),
            self.config.quote.as_str(),
        )?;
        if d.settlement_assets.contains(&base)
            || self.ledger.total(&base)? != Cash::ZERO
            || matches!(&d.spot_fees,SpotFeePolicy::Third{asset,..} if asset==&base)
        {
            return Err(bad());
        }
        Ok(base)
    }

    /// Caller must verify venue metadata off the single writer before publishing.
    pub fn register_personal_market(
        &mut self,
        id: &InstrumentId,
        row: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if logical.timeline_id != self.timeline {
            return Err(EconError::Unsupported("market timeline"));
        }
        if let Some(old) = self.personal_markets.get(id) {
            if old != row {
                return Err(EconError::Conflict {
                    what: "market binding changed",
                });
            }
            return Ok(false);
        }
        let base = self.check_personal_market(id, row)?;
        let seq = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("market sequence"))?;
        self.financial_revision = self
            .financial_revision
            .checked_add(1)
            .ok_or(EconError::Overflow("market revision"))?;
        self.seq = seq;
        let payload = Json::object()
            .set("instrument", Json::str(id.as_str()))
            .set("market_spec", row.clone());
        let event = self.issue_event(
            DomainEventType::PersonalMarketRegistered,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.commit_market_binding(id.clone(), base, row.clone());
        self.emit(event);
        Ok(true)
    }

    pub(super) fn replay_personal_market(&mut self, event: &DomainEvent) -> Result<()> {
        event
            .payload
            .config_fields("market registration", &["instrument", "market_spec"])?;
        let id = InstrumentId::new(event.payload.str_field("instrument")?)?;
        let row = event
            .payload
            .get("market_spec")
            .ok_or(EconError::Unsupported("missing market binding"))?;
        let base = self.check_personal_market(&id, row)?;
        self.financial_revision = self
            .financial_revision
            .checked_add(1)
            .ok_or(EconError::Overflow("market revision"))?;
        self.commit_market_binding(id, base, row.clone());
        Ok(())
    }

    pub(super) fn commit_market_binding(&mut self, id: InstrumentId, base: AssetId, proof: Json) {
        // A single-symbol owner formerly indexed by bare venue order ID.
        // Preserve even historical aliases when qualifying keys on expansion.
        if self.additional_spot_bases.is_empty() {
            let primary = &self.config.descriptor.instrument;
            self.venue_index = std::mem::take(&mut self.venue_index)
                .into_iter()
                .map(|(native, order)| {
                    (
                        Json::array(vec![Json::str(primary.as_str()), Json::str(native)])
                            .canonical_string(),
                        order,
                    )
                })
                .collect();
        }
        if self.is_perp() {
            let primary = StrategyId::new(proof.str_field("primary_owner").expect("checked"))
                .expect("checked");
            let owner =
                StrategyId::new(proof.str_field("owner").expect("checked")).expect("checked");
            self.perp_owners
                .entry(self.config.descriptor.instrument.clone())
                .or_insert(primary);
            self.perp_owners.insert(id.clone(), owner);
        }
        self.additional_spot_bases.insert(id.clone(), base.clone());
        self.config.descriptor.settlement_assets.push(base);
        self.record_market_binding(id, proof).expect("validated market fee");
    }

    /// Reserve basis for this instrument, independent of the submitted ceiling.
    pub fn instrument_fee_bps(&self, id: &InstrumentId) -> Result<Bps> {
        match self.personal_markets.get(id) {
            Some(row) => Bps::new(row.int_field("fee_upper_bps")?),
            None => Ok(self.config.fee_bps),
        }
    }

    // Registration, replay and restore bind each claim before its first order.
    pub(super) fn record_market_binding(&mut self, id: InstrumentId, proof: Json) -> Result<()> {
        let fee = Bps::new(proof.int_field("fee_upper_bps")?)?;
        if self.config.descriptor.product == Product::PredictionClaim {
            if let Some(index) = self.orders.exposure.as_mut() {
                index.claim_fees.insert(id.clone(), fee);
            }
        }
        self.personal_markets.insert(id, proof);
        Ok(())
    }
}
