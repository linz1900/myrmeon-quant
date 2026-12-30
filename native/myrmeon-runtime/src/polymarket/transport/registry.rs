//! Startup-only validation. The same decoded claims, grids and fees move
//! from the verified Journal prefix into the observer and the active client.
use super::*;

type Claims = BTreeMap<InstrumentId, (OutcomeAsset, Price)>;

// These govern different paths. The 32-claim guard applies only to the
// static-only observer. Registration and an extended observer use the total.
const STATIC_ONLY_LIMIT: usize = 32;
const COMBINED_LIMIT: usize = 576;

fn combined_capacity(total: usize) -> Result<()> {
    if total > COMBINED_LIMIT {
        return Err(EconError::LimitExceeded {
            rule: "polymarket_combined_claims",
            limit: COMBINED_LIMIT.to_string(),
            observed: total.to_string(),
        });
    }
    Ok(())
}

pub(super) fn watch_capacity(opening: usize, extensions: usize) -> Result<()> {
    if extensions == 0 && opening > STATIC_ONLY_LIMIT {
        return Err(EconError::LimitExceeded {
            rule: "polymarket_static_observer_claims",
            limit: STATIC_ONLY_LIMIT.to_string(),
            observed: opening.to_string(),
        });
    }
    combined_capacity(opening.saturating_add(extensions))
}

/// A balance read needs full terms only for active instruments and outstanding
/// evidence. Keep every asset binding for wallet-wide external order matching.
pub(super) struct WatchClaims {
    pub(super) details: Claims,
    pub(super) assets: BTreeMap<String, String>,
}

pub(super) fn watch_claims(
    opening: &Claims, extensions: &Claims, retired: &BTreeSet<String>, referenced: &BTreeSet<&str>,
) -> Result<WatchClaims> {
    watch_capacity(opening.len(), extensions.len())?;
    if retired.iter().any(|id| InstrumentId::new(id).map_or(true, |key| !extensions.contains_key(&key))) {
        return Err(crate::account_watch::unavailable());
    }
    let mut assets = BTreeMap::new();
    let mut details = Claims::new();
    for (id, terms) in opening.iter().chain(extensions) {
        let name = id.as_str();
        if assets.insert(name.to_owned(), terms.0.asset_id.clone()).is_some() {
            return Err(crate::account_watch::unavailable());
        }
        if !retired.contains(name) || referenced.contains(name) {
            details.insert(id.clone(), terms.clone());
        }
    }
    Ok(WatchClaims { details, assets })
}

pub(crate) struct MarketRegistry {
    pub(super) claims: Claims,
    pub(super) claim_fees: BTreeMap<InstrumentId, Bps>,
    pub(super) rules: MarketRules,
    pub(super) extensions: Claims,
    check: MarketCheck,
}

#[derive(Default)]
pub(crate) struct MarketCheck {
    conflicts: BTreeMap<InstrumentId, String>,
    missing: BTreeSet<InstrumentId>,
    static_count: usize,
    tickets: usize,
    rolled: usize,
}

impl MarketRegistry {
    pub(crate) fn new(service: &ServiceConfig, cfg: &Json) -> Result<Self> {
        let want = std::iter::once(service.instrument.as_str())
            .chain(service.spot_instruments.keys().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let mut claims = BTreeMap::new();
        let mut claim_fees = BTreeMap::new();
        let mut rules = MarketRules::default();
        let mut assets = BTreeSet::new();
        for row in array(cfg, "claims")? {
            let aid = row.str_field("asset_id")?;
            let claim = market_outcomes(field(row, "market")?)?
                .into_iter()
                .find(|a| a.asset_id == aid)
                .ok_or_else(|| invalid("unbound execution asset"))?;
            claim.route()?;
            if claim.version == crate::polymarket::MarketVersion::PositionManager {
                crate::polymarket::positions::v2_condition(&claim)?;
            }
            let tick = tick_field(row, "tick_size").unwrap_or_else(|error| {
                rules.observe(&claim.instrument, 0, Err(error));
                Price::ZERO
            });
            let fee = Bps::new(row.int_field("fee_upper_bps")?)?;
            claim_fees.insert(claim.instrument.clone(), fee);
            // The peer's explicit maximum is part of the trusted, local financial fixture.
            if !assets.insert(aid) || fee.0 > service.fee_bps.0
                || (fee != service.fee_bps && !service.personal_books())
                || !want.contains(claim.instrument.as_str())
                || claims
                    .insert(claim.instrument.clone(), (claim, tick))
                    .is_some()
            {
                return Err(invalid(
                    "market rule, bound instrument or fee authorization mismatch",
                ));
            }
        }
        if claims.len() != want.len() {
            return Err(invalid("missing approved native outcome binding"));
        }
        Ok(Self { claims, claim_fees, rules, extensions: Claims::new(), check: MarketCheck::default() })
    }

    pub(crate) fn restore_tickets(&mut self, service: &ServiceConfig, core: &EconomicCore) -> Result<()> {
        if !core.personal_markets().is_empty() && !service.has_manual_book() {
            return Err(EconError::Unsupported("ticket markets require the original personal account"));
        }
        for (id, row) in core.personal_markets() {
            match ticket_terms(id, row, &self.claims, &self.extensions) {
                Ok((claim, tick, fee)) => {
                    self.rules.ticket_fees.insert(id.clone(), fee);
                    self.extensions.insert(id.clone(), (claim, tick));
                }
                Err(error) => {
                    self.check.conflicts.insert(id.clone(), error.to_string());
                    // Do not look up either half of a duplicate token binding.
                    for (other, (c, _)) in self.claims.iter().chain(&self.extensions) {
                        if row.str_field("asset_id") == Ok(c.asset_id.as_str()) {
                            self.check.conflicts.insert(other.clone(), error.to_string());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[cfg(feature="interval")]
    pub(crate) fn restore_pair(&mut self, pair: &myrmeon_core::core::IntervalPair, rows: &Json, fee: Bps) -> Result<()> {
        let additions = rolling_terms(pair, rows, fee, &self.claims, &self.extensions)?;
        self.extensions.extend(additions);
        Ok(())
    }

    /// Also cover positions and settlement assets without a surviving order.
    /// Unopened future slots are not registered instruments yet.
    pub(crate) fn check(&mut self, core: &EconomicCore) -> Result<MarketCheck> {
        for asset in &core.config().descriptor.settlement_assets {
            if asset == &core.config().quote { continue; }
            let id = InstrumentId::new(asset.as_str())?;
            if core.instrument_base(&id) == Some(asset) && !self.claims.contains_key(&id)
                && !self.extensions.contains_key(&id) && !self.check.conflicts.contains_key(&id) {
                self.check.missing.insert(id);
            }
        }
        self.check.static_count = self.claims.len();
        self.check.tickets = self.rules.ticket_fees.len();
        self.check.rolled = self.extensions.len() - self.check.tickets;
        Ok(std::mem::take(&mut self.check))
    }
}

impl MarketCheck {
    pub(super) fn require_instrument(&self, id: &InstrumentId) -> Result<()> {
        if let Some(reason) = self.conflicts.get(id) {
            Err(invalid(&format!("conflicting replayed CLOB market {id}: {reason}")))
        } else if self.missing.contains(id) {
            Err(invalid(&format!("missing replayed CLOB market {id}")))
        } else { Ok(()) }
    }

    pub(super) fn issues(&self) -> Vec<String> {
        self.conflicts.keys().chain(&self.missing)
            .filter_map(|id| self.require_instrument(id).err().map(|e| e.to_string())).collect()
    }

    pub(crate) fn require_complete(&self) -> Result<()> {
        if let Some(id) = self.conflicts.keys().chain(&self.missing).next() {
            return self.require_instrument(id);
        }
        Ok(())
    }

    pub(crate) fn diagnostics(&self) -> Json {
        let extensions = self.tickets + self.rolled;
        // Numerical capacity alone cannot attest a market, a remote read or
        // the independent recovery event budget.
        let capacity = Json::object()
            .set("registered", Json::int((self.static_count + extensions) as i64))
            .set("static_only_limit", Json::int(STATIC_ONLY_LIMIT as i64))
            .set("combined_limit", Json::int(COMBINED_LIMIT as i64))
            .set("static_only", Json::Bool(extensions == 0))
            .set("within_limit", Json::Bool(watch_capacity(self.static_count, extensions).is_ok()));
        Json::object()
            .set("watch_capacity", capacity)
            .set("status", Json::str(if self.require_complete().is_ok() {"VERIFIED"} else {"BLOCKED"}))
            .set("static_claims", Json::int(self.static_count as i64))
            .set("personal_claims", Json::int(self.tickets as i64))
            .set("rolling_claims", Json::int(self.rolled as i64))
            .set("issues", Json::array(self.issues().iter().map(Json::str).collect()))
    }
}

pub(super) fn ticket_terms(id: &InstrumentId, row: &Json, claims: &Claims, extras: &Claims) -> Result<(OutcomeAsset, Price, Bps)> {
    let asset = row.str_field("asset_id")?;
    let claim = market_outcomes(field(row, "market")?)?.into_iter()
        .find(|c| c.instrument == *id && c.asset_id == asset)
        .ok_or_else(|| invalid("ticket outcome binding"))?;
    claim.route()?;
    if claim.version == crate::polymarket::MarketVersion::PositionManager {
        crate::polymarket::positions::v2_condition(&claim)?;
    }
    let tick = tick_field(row, "tick_size")?;
    let fee = Bps::new(row.int_field("fee_upper_bps")?)?;
    if !tick.is_positive() || tick.raw() >= SCALE as i64
        || claims.values().any(|(other,_)| other.asset_id == asset || other.instrument == *id) {
        return Err(invalid("ticket conflicts with static market"));
    }
    if !extras.contains_key(id) {
        combined_capacity(claims.len().saturating_add(extras.len()).saturating_add(1))?;
    }
    if extras.iter().any(|(key, (c, t))| {
        if key == id { c != &claim || *t != tick } else { c.asset_id == asset }
    }) {
        return Err(invalid("conflicting ticket asset or price grid"));
    }
    Ok((claim, tick, fee))
}

#[cfg(feature="interval")]
pub(super) fn rolling_terms(pair: &myrmeon_core::core::IntervalPair, rows: &Json, fee_bps: Bps, registered: &Claims, extra: &Claims) -> Result<Claims> {
    let claims=rows.as_array().filter(|v|v.len()==2).ok_or_else(||invalid("controlled pair claims"))?;
    let mut additions=BTreeMap::new();
    for (i,row) in claims.iter().enumerate(){
        let claim=market_outcomes(field(row,"market")?)?.into_iter().find(|c|c.asset_id==pair.assets[i] && c.instrument==pair.instruments[i])
            .ok_or_else(||invalid("rolling market binding"))?;
        claim.route()?;
        if claim.version==crate::polymarket::MarketVersion::PositionManager { crate::polymarket::positions::v2_condition(&claim)?; }
        let tick=tick_field(row, "tick_size")?;
        if !tick.is_positive() || tick.raw()>=SCALE as i64 || row.int_field("fee_upper_bps")?!=fee_bps.0
            || row.str_field("asset_id")?!=claim.asset_id || registered.contains_key(&claim.instrument) || extra.contains_key(&claim.instrument)
        || registered.values().chain(extra.values()).any(|(c, _)| c.asset_id == claim.asset_id) {
            return Err(invalid("invalid rolling claim terms"))
        }
        additions.insert(claim.instrument.clone(),(claim,tick));
    }
    if additions.len() != 2 {
        return Err(invalid("invalid rolling pair"));
    }
    combined_capacity(registered.len().saturating_add(extra.len()).saturating_add(2))?;
    Ok(additions)
}
