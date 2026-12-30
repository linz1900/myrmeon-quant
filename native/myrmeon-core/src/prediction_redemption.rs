use super::*;
use crate::fixed::scale_ratio;
use std::collections::{BTreeMap, BTreeSet};

#[path = "prediction_simulated_settlement.rs"]
mod simulated_settlement;
#[path = "prediction_reverted_fee.rs"]
mod reverted_fee;
pub(super) const REVERTED_FEE: &str = "prediction-reverted-fee/1";
pub(super) const REVERTED_STATE: &str = "myrmeon-unattributed-redemption-fees/1";

const REDEMPTION: &str = "PREDICTION_REDEMPTION_SETTLED";
const PENDING: &str = "PREDICTION_REDEMPTION_RESERVED";

/// Derived exclusively from committed settlement evidence. Opening inventory
/// and purchases cannot establish whether a particular asset was burned.
#[derive(Clone, Debug, Default)]
pub(super) struct ClaimDisposals {
    owners: BTreeMap<StrategyId, BTreeSet<InstrumentId>>,
    unknown: bool,
}

impl ClaimDisposals {
    pub(super) fn affects(&self, owner: &StrategyId, instrument: &InstrumentId) -> bool {
        self.unknown || self.owners.get(owner).is_some_and(|ids| ids.contains(instrument))
    }

    fn observe(&mut self, owner: StrategyId, instrument: InstrumentId) {
        self.owners.entry(owner).or_default().insert(instrument);
    }
}

impl EconomicCore {
    pub fn pending_prediction_redemption(&self, id: Digest) -> bool {
        self.pending_redemptions.contains_key(&id)
    }

    /// Local, not yet handed to a sender. A replayed/ambiguous hold has no such proof.
    pub fn only_pending_redemption(&self, id: Digest) -> bool {
        self.pending_redemptions.len() == 1 && self.pending_prediction_redemption(id)
    }

    pub fn has_pending_prediction_redemptions(&self) -> bool {
        !self.pending_redemptions.is_empty()
    }

    /// Current redemption share liabilities by book, separate from open orders.
    pub fn pending_redemption_reservations(&self) -> Result<BTreeMap<(StrategyId, AssetId), Cash>> {
        let mut reserved = BTreeMap::<(StrategyId, AssetId), Cash>::new();
        for (id, plan) in &self.pending_redemptions {
            if self.completed_prediction_redemption(*id) {
                return Err(EconError::Conflict { what: "completed redemption still pending" });
            }
            for leg in array(plan, "legs")? {
                let instrument = InstrumentId::new(leg.str_field("instrument")?)?;
                let base = self.instrument_base(&instrument).ok_or(EconError::NotFound { what: "redemption instrument" })?;
                for (strategy, shares) in owners(leg)? {
                    let amount = reserved.entry((strategy, base.clone())).or_default();
                    *amount = amount.checked_add(shares)?;
                }
            }
        }
        Ok(reserved)
    }

    pub fn completed_prediction_redemption(&self, id: Digest) -> bool {
        self.applied_redemptions.contains_key(&Self::settled_plan_id(id))
    }

    fn settled_plan_id(id: Digest) -> Digest {
        Digest::of_json(&Json::array(vec![Json::str("POLYGON_REDEMPTION_PLAN"), Json::str(id.hex())]))
    }

    fn redemption_hold_id(&self, plan: &Json, logical: &LogicalTime) -> Result<Digest> {
        if logical.timeline_id != self.timeline || self.is_stopped() {
            return Err(EconError::Conflict { what: "redemption lane is stopped or has the wrong timeline" });
        }
        let id = Digest::of_json(plan);
        if self.completed_prediction_redemption(id) {
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        Ok(id)
    }

    /// Reserve exactly the disposition authorized by the lane. Gateway must wait for
    /// durable ownership of this intent and reuse its identity after any interruption.
    pub fn reserve_prediction_redemption(
        &mut self, plan: &Json, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<Digest> {
        let id = self.redemption_hold_id(plan, logical)?;
        if self.pending_redemptions.contains_key(&id) {
            return Ok(id);
        }
        for leg in array(plan, "legs")? {
            let instrument = InstrumentId::new(leg.str_field("instrument")?)?;
            if let Some(reason) = self.history_dependency(Some(&instrument)) {
                return Err(EconError::Unsupported(reason));
            }
        }
        self.stage_redemption_holds(plan)?;
        self.pending_redemptions.insert(id, plan.clone());
        self.financial_revision += 1;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RecoveryObserved, Json::object().set("disposition", Json::str(PENDING))
                .set("plan", plan.clone()), None, None, None, None, logical, mono,
        );
        self.emit(event);
        Ok(id)
    }

    fn stage_redemption_holds(&mut self, plan: &Json) -> Result<()> {
        if !self.account_observations.reverted_fees.is_empty() {
            return Err(EconError::Conflict { what: "unattributed redemption fee" });
        }
        if self.config.descriptor.product != Product::PredictionClaim {
            return Err(EconError::Unsupported("redemption outside a prediction domain"));
        }
        let legs = array(plan, "legs")?;
        if legs.is_empty() {
            return Err(EconError::InvalidInput("empty redemption reservation".into()));
        }
        let mut staged = BTreeMap::new();
        let mut used = BTreeSet::new();
        for leg in legs {
            let instrument = InstrumentId::new(leg.str_field("instrument")?)?;
            let base = self.instrument_base(&instrument).ok_or(EconError::NotFound { what: "redemption instrument" })?;
            if !used.insert(base.clone()) || self.orders.values().any(|entry|
                entry.instrument == instrument && self.order_obligation_open(entry))
            {
                return Err(EconError::Conflict { what: "redemption overlaps a live obligation" });
            }
            let owners = owners(leg)?;
            if owners.is_empty() {
                return Err(EconError::InvalidInput("empty redemption ownership".into()));
            }
            for (strategy, shares) in owners {
                let book = stage(&mut staged, self, &strategy)?;
                if self.mixed_claim_book(&strategy, &instrument) && book.lot_qty(base)? != shares {
                    return Err(EconError::Conflict { what: "partial redemption requires proved claim FIFO" });
                }
                if book.lot_qty(base)? < shares {
                    return Err(EconError::Conflict { what: "redemption exceeds owned lots" });
                }
                book.assets.reserve(base, shares)?;
            }
        }
        for (strategy, book) in staged {
            *self.ledger.strategy_mut(&strategy).expect("staged strategy exists") = book;
        }
        Ok(())
    }

    /// Install a finalized redemption supplied by the trusted account adapter.
    /// The fact and its attribution plan are journaled atomically across all affected strategies.
    /// The observation that a payout exists does not enter this path.
    pub fn apply_finalized_prediction_redemption(
        &mut self, fact: &Json, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<bool> {
        if logical.timeline_id != self.timeline {
            return Err(EconError::Conflict { what: "redemption timeline mismatch" });
        }
        let id = self.redemption_at(fact, Some(logical))?;
        if self.account_observations.reverted_fees.contains_key(&id) {
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        let digest = Digest::of_json(fact);
        if let Some((installed, _)) = self.applied_redemptions.get(&id) {
            if *installed == digest {
                return Ok(false);
            }
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        let scoped = self.live_claims();
        let attribution = self.install_redemption(id, digest, fact, None, true, scoped)?;
        let mut payload = Json::object().set("disposition", Json::str(REDEMPTION))
            .set("retain_quote_proceeds", Json::Bool(true));
        if scoped {
            payload = payload.set("retain_claim_scope_v1", Json::Bool(true));
        }
        self.financial_revision += 1;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RecoveryObserved,
            payload.set("fact", fact.clone()).set("attribution", attribution),
            None, None, None, None, logical, mono,
        );
        self.emit(event);
        Ok(true)
    }

    fn redemption_id(&self, fact: &Json) -> Result<Digest> {
        self.redemption_at(fact, None)
    }

    fn redemption_at(&self, fact: &Json, at: Option<&LogicalTime>) -> Result<Digest> {
        if fact.get("simulated_settlement_id").is_some() || fact.get("resolution_observation").is_some() {
            return self.simulated_redemption_id(fact, at);
        }
        crate::prediction_receipt::verify_attached(fact)?;
        let tx = Digest::parse_hex(fact.str_field("transaction_id")?)?;
        let wallet = fact.str_field("wallet")?;
        if wallet.len() != 42 || !wallet.starts_with("0x")
            || !wallet[2..].bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || wallet[2..].bytes().all(|byte| byte == b'0')
            || tx == Digest::ZERO
        {
            return Err(EconError::InvalidInput("invalid finalized redemption identity".into()));
        }
        // One financial observation covers the entire transaction for this wallet.
        Ok(Digest::of_json(&Json::array(vec![Json::str("POLYGON"), Json::str(wallet), Json::str(tx.hex())])))
    }

    pub(super) fn replay_redemption(&mut self, event: &DomainEvent) -> Result<bool> {
        let payload = &event.payload;
        match payload.get("disposition").and_then(Json::as_str) {
            Some(PENDING) => {
                let plan = payload.get("plan").ok_or_else(|| EconError::InvalidJson("missing redemption plan".into()))?;
                let id = self.redemption_hold_id(plan, &event.logical_time)?;
                if self.pending_redemptions.contains_key(&id) {
                    return Err(EconError::DuplicateConflict { key: id.hex() });
                }
                self.stage_redemption_holds(plan)?;
                self.pending_redemptions.insert(id, plan.clone());
                self.financial_revision += 1;
                return Ok(true);
            }
            Some(REDEMPTION) => {}
            _ => return Ok(false),
        }
        // STOP closes new reservations. It cannot erase a finalized wallet observation.
        if event.logical_time.timeline_id != self.timeline {
            return Err(EconError::Conflict { what: "redemption timeline mismatch" });
        }
        let fact = payload.get("fact").ok_or_else(|| EconError::InvalidJson("missing redemption fact".into()))?;
        let expected = payload.get("attribution").ok_or_else(|| EconError::InvalidJson("missing redemption attribution".into()))?;
        let id = self.redemption_at(fact, Some(&event.logical_time))?;
        if self.applied_redemptions.contains_key(&id) || self.account_observations.reverted_fees.contains_key(&id) {
            return Err(EconError::DuplicateConflict { key: id.hex() });
        }
        let retain = payload.config_bool("retain_quote_proceeds")?.unwrap_or(false);
        let scoped = payload.config_bool("retain_claim_scope_v1")?.unwrap_or(false);
        if scoped && (!self.live_claims() || !retain) {
            return Err(EconError::InvalidInput("invalid claim scope marker".into()));
        }
        self.install_redemption(id, Digest::of_json(fact), fact, Some(expected), retain, scoped)?;
        self.financial_revision += 1;
        Ok(true)
    }

    pub(super) fn restore_claim_disposals(&mut self) -> Result<()> {
        let scoped = self.live_claims();
        let mut markers = BTreeSet::new();
        for (id, (digest, source)) in &self.applied_redemptions {
            let Some(fact) = source else { continue };
            if self.redemption_id(fact)? != *id || Digest::of_json(fact) != *digest {
                return Err(EconError::Conflict { what: "invalid redemption scope evidence" });
            }
            if let Some(plan) = fact.get("reservation") {
                let reservation = Digest::parse_hex(plan.as_str().ok_or(EconError::Conflict {
                    what: "invalid redemption reservation",
                })?)?;
                // The Service uses this second index to avoid resubmitting a settled
                // plan. It must identify the very same fact without a second payout.
                let marker = Self::settled_plan_id(reservation);
                if self.applied_redemptions.get(&marker) != Some(&(*digest, None)) {
                    return Err(EconError::Conflict { what: "redemption completion marker mismatch" });
                }
                markers.insert((marker, *digest));
            }
            if !scoped { continue; }
            for leg in array(fact, "legs")? {
                let market = InstrumentId::new(leg.str_field("instrument")?)?;
                for (owner, amount, _, _) in split_leg(leg, None)? {
                    if amount.is_positive() {
                        self.claim_disposals.observe(owner, market.clone());
                    }
                }
            }
        }
        if !scoped { return Ok(()); }
        // An older digest-only payout cannot identify the burned book. A
        // matching reservation marker is just a second index for a known fact.
        self.claim_disposals.unknown = self.applied_redemptions.iter().any(|(id, (digest, fact))| {
            fact.is_none() && !markers.contains(&(*id, *digest))
        });
        Ok(())
    }

    /// Check the same native fee split as the original posting, independently
    /// of the book under verification. A reservation marker is not a second fee.
    pub(super) fn native_redemption_fees(&self) -> Result<BTreeMap<(StrategyId, AssetId), Cash>> {
        let mut fees = BTreeMap::new();
        for (id, (digest, source)) in &self.applied_redemptions {
            let Some(fact) = source else { continue };
            if self.config.descriptor.product != Product::PredictionClaim
                || self.redemption_id(fact)? != *id || Digest::of_json(fact) != *digest
            {
                return Err(EconError::Conflict { what: "redemption fee evidence mismatch" });
            }
            for leg in array(fact, "legs")? {
                let asset = AssetId::new(leg.str_field("fee_asset")?)?;
                if asset == self.config.quote { continue; }
                for (owner, _, _, fee) in split_leg(leg, None)? {
                    if fee.is_positive() {
                        let sum = fees.entry((owner, asset.clone())).or_insert(Cash::ZERO);
                        *sum = sum.checked_add(fee)?;
                    }
                }
            }
        }
        Ok(fees)
    }

    // The cash ledger records the actual collateral. Only a positive share
    // of a non-quote payout lacks a realized value in the report currency.
    pub(super) fn unvalued_redemption(&self, owner: &StrategyId) -> Result<bool> {
        for (_, fact) in self.applied_redemptions.values() {
            let Some(fact) = fact else { continue };
            for leg in array(fact, "legs")? {
                if leg.str_field("collateral_asset")? != self.config.quote.as_str()
                    && split_leg(leg, None)?.iter().any(|(id, _, paid, _)| id == owner && paid.is_positive())
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Quote receipts are separate from sale turnover. An old digest without
    /// its fact cannot establish a positive payout for any particular owner.
    pub(super) fn quote_redemption_proceeds(&self, owner: &StrategyId) -> Result<Cash> {
        let mut gross = Cash::ZERO;
        for (_, fact) in self.applied_redemptions.values() {
            let Some(fact) = fact else { continue };
            for leg in array(fact, "legs")? {
                if leg.str_field("collateral_asset")? == self.config.quote.as_str() {
                    for (id, _, paid, _) in split_leg(leg, None)? {
                        if &id == owner {
                            gross = gross.checked_add(paid)?;
                        }
                    }
                }
            }
        }
        Ok(gross)
    }

    fn install_redemption(
        &mut self, id: Digest, digest: Digest, fact: &Json, expected: Option<&Json>, retain_quote: bool,
        retain_scope: bool,
    ) -> Result<Json> {
        if self.config.descriptor.product != Product::PredictionClaim {
            return Err(EconError::Unsupported("redemption outside a prediction domain"));
        }
        let mut staged = BTreeMap::new();
        let mut used = BTreeSet::new();
        let mut attributions = Vec::new();
        let mut entry_fees = BTreeMap::new();
        let mut retain_fact = retain_scope;
        let mut affected = Vec::new();
        let legs = array(fact, "legs")?;
        let reservation = fact.get("reservation").map(|_| fact.str_field("reservation").and_then(Digest::parse_hex)).transpose()?;
        let pending = reservation.map(|id| {
            let plan = self.pending_redemptions.get(&id).ok_or(EconError::NotFound { what: "redemption reservation" })?;
            if plan.str_field("wallet")? != fact.str_field("wallet")? {
                return Err(EconError::Conflict { what: "redemption wallet disagrees with reservation" });
            }
            array(plan, "legs")
        }).transpose()?;
        if legs.is_empty() {
            return Err(EconError::InvalidInput("empty redemption".into()));
        }
        if pending.is_some_and(|planned| planned.len() != legs.len()) {
            return Err(EconError::Conflict { what: "redemption position scope disagrees with reservation" });
        }
        for leg in legs {
            let instrument = InstrumentId::new(leg.str_field("instrument")?)?;
            let base = self.instrument_base(&instrument).ok_or(EconError::NotFound { what: "redemption instrument" })?;
            let collateral = AssetId::new(leg.str_field("collateral_asset")?)?;
            let fee_asset = AssetId::new(leg.str_field("fee_asset")?)?;
            if !used.insert(base.clone()) || base == &collateral || base == &fee_asset {
                return Err(EconError::InvalidInput("ambiguous redemption asset".into()));
            }
            let planned = pending.map(|rows| {
                rows.iter().find(|row| row.str_field("instrument").ok() == Some(instrument.as_str()))
                    .ok_or(EconError::NotFound { what: "reserved redemption instrument" })
            }).transpose()?;
            for (strategy, amount, paid, charged) in split_leg(leg, planned)? {
                if amount.is_positive() {
                    affected.push((strategy.clone(), instrument.clone()));
                }
                // POL gas is a separate native debit, never a pUSD valuation.
                // Unfunded fees retain the ordinary settlement_due risk block.
                let external_fee = fee_asset != self.config.quote && charged.is_positive();
                if self.desk_source_active() && self.capital.allocation_for_strategy(&strategy).is_some()
                    && (collateral != self.config.quote && paid.is_positive()
                        || external_fee && fee_asset.as_str() != "POL")
                {
                    return Err(EconError::Conflict { what: "desk redemption lacks settlement currency attribution" });
                }
                retain_fact |= external_fee || (retain_quote || collateral != self.config.quote) && paid.is_positive();
                let book = stage(&mut staged, self, &strategy)?;
                if amount.is_positive() && self.mixed_claim_book(&strategy, &instrument)
                    && book.lot_qty(base)? != amount {
                    return Err(EconError::Conflict { what: "partial redemption requires proved claim FIFO" });
                }
                if reservation.is_some() {
                    book.assets.release(base, amount)?;
                }
                let (result, entry_fee) = book.settle_redemption(
                    base, &self.config.quote, &collateral, amount, paid, &fee_asset, charged,
                )?;
                let fees = entry_fees.entry(strategy.clone()).or_insert(Cash::ZERO);
                *fees = fees.checked_add(entry_fee)?;
                attributions.push(result.set("strategy", Json::str(strategy.as_str()))
                    .set("instrument", Json::str(instrument.as_str())));
            }
        }
        let attributions = Json::array(attributions);
        if expected.is_some_and(|value| value != &attributions) {
            return Err(EconError::Conflict { what: "redemption replay disagrees with recorded financial attribution" });
        }
        // One final transaction is one realization per owner. Stage all
        // counters before replacing any book, including on Journal replay.
        let mut revolving = Vec::new();
        if self.desk_source_active() {
            for (strategy, book) in &staged {
                if let Some(a) = self.capital.allocation_for_strategy(strategy) {
                    let previous = self.ledger.strategy(strategy).expect("staged strategy exists");
                    let delta = book.realized_pnl.checked_sub(previous.realized_pnl)?
                        .checked_sub(entry_fees[strategy])?;
                    revolving.push(self.stage_revolving_realization(a, delta, book.lots.is_empty())?);
                }
            }
        }
        for (id, counters) in revolving {
            self.capital.allocations.get_mut(&id).expect("staged book").revolving = Some(counters);
        }
        let recipients: Vec<_> = staged.keys().filter(|id| self.shared_flow(id).is_positive()).cloned().collect();
        for (strategy, book) in staged {
            *self.ledger.strategy_mut(&strategy).expect("staged strategy exists") = book;
        }
        for strategy in recipients {
            self.settle_shared_quote(&strategy)?;
        }
        // A derived view cannot undo or interrupt an authoritative payout.
        if self.rebuild_position_inventory().is_err(){if let Some(i)=self.position_inventory.as_mut(){i.invalid=true;}}
        if self.live_claims() {
            if retain_fact {
                for (owner, market) in affected {
                    self.claim_disposals.observe(owner, market);
                }
            } else {
                self.claim_disposals.unknown = true;
            }
        }
        self.applied_redemptions.insert(id, (digest, retain_fact.then(|| Box::new(fact.clone()))));
        if let Some(id) = reservation {
            self.pending_redemptions.remove(&id);
            self.applied_redemptions.insert(Self::settled_plan_id(id), (digest, None));
        }
        Ok(attributions)
    }
}

// Cumulative ratios in strategy order conserve both transfers down to the last atom.
fn split_leg(leg: &Json, planned: Option<&Json>) -> Result<Vec<(StrategyId, Cash, Cash, Cash)>> {
    let shares = Cash::parse(leg.str_field("burned_shares")?)?;
    let received = Cash::parse(leg.str_field("received")?)?;
    let fee = Cash::parse(leg.str_field("fee")?)?;
    if !shares.is_positive() || received.is_negative() || fee.is_negative() {
        return Err(EconError::InvalidInput("invalid redemption amounts".into()));
    }
    let positions = owners(leg)?;
    if let Some(plan) = planned {
        if positions != owners(plan)? {
            return Err(EconError::Conflict { what: "finalized burn disagrees with reserved ownership" });
        }
    }
    let mut assigned = Cash::ZERO;
    let mut previous_paid = Cash::ZERO;
    let mut previous_fee = Cash::ZERO;
    let mut rows = Vec::with_capacity(positions.len());
    for (strategy, amount) in positions {
        assigned = assigned.checked_add(amount)?;
        let paid = scale_ratio(received, assigned.raw(), shares.raw(), false)?;
        let charged = scale_ratio(fee, assigned.raw(), shares.raw(), false)?;
        rows.push((strategy, amount, paid.checked_sub(previous_paid)?, charged.checked_sub(previous_fee)?));
        previous_paid = paid;
        previous_fee = charged;
    }
    if assigned != shares {
        return Err(EconError::Conflict { what: "redemption burn does not match resolved ownership" });
    }
    Ok(rows)
}

fn owners(leg: &Json) -> Result<BTreeMap<StrategyId, Cash>> {
    let mut owners = BTreeMap::new();
    for row in array(leg, "owners")? {
        let strategy = StrategyId::new(row.str_field("strategy")?)?;
        let shares = Cash::parse(row.str_field("shares")?)?;
        if !shares.is_positive() || owners.insert(strategy, shares).is_some() {
            return Err(EconError::InvalidInput("invalid redemption ownership".into()));
        }
    }
    Ok(owners)
}

fn stage<'a>(
    staged: &'a mut BTreeMap<StrategyId, crate::ledger::StrategyBook>,
    core: &EconomicCore, strategy: &StrategyId,
) -> Result<&'a mut crate::ledger::StrategyBook> {
    use std::collections::btree_map::Entry;
    Ok(match staged.entry(strategy.clone()) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(core.ledger.strategy(strategy)
            .ok_or(EconError::NotFound { what: "redemption strategy" })?.clone()),
    })
}

fn array<'a>(json: &'a Json, key: &str) -> Result<&'a [Json]> {
    json.get(key).and_then(Json::as_array)
        .map(|list| list.as_slice())
        .ok_or_else(|| EconError::InvalidJson(format!("missing redemption array {key}")))
}
