//! Remove only a proven, never-filled external hold. No ledger credit,
//! strategy activation or authority follows from the inventory correction.
use super::*;

pub(super) fn retired(proof: Option<&Json>) -> Result<BTreeSet<String>> {
    let Some(rows) = proof.and_then(|p| p.get(RETIRED)) else {
        return Ok(BTreeSet::new());
    };
    let rows = rows.as_array().ok_or_else(invalid)?;
    let mut ids = BTreeSet::new();
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return Err(invalid());
    }
    for value in rows {
        let id = value.as_str().ok_or_else(invalid)?;
        if ids.last().is_some_and(|last: &String| last.as_str() >= id)
            || Digest::parse_hex(id)?.hex() != id
        {
            return Err(invalid());
        }
        ids.insert(id.to_owned());
    }
    Ok(ids)
}

impl EconomicCore {
    /// A second independently pinned complete account statement must
    /// corroborate the first terminal cut for this exact native key.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn confirm_empty_spot_cancellation(
        &mut self,
        scan: &SpotInventoryScan,
        history: Json,
        pin: Digest,
        instrument: &str,
        id: i64,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        let old = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        let proof = field(&old.event.payload, FIELD)?;
        let mut keys = retired(Some(proof))?;
        let key = native_key(
            &scan.scope(),
            &Json::object()
                .set("symbol", Json::str(instrument))
                .set("orderId", Json::int(id)),
        )?;
        let fresh = keys.insert(Digest::of_json(&key).hex());
        let next = proof.clone().set("history", pinned(pin, history)).set(
            RETIRED,
            Json::array(keys.into_iter().map(Json::str).collect()),
        );
        if !fresh && (proof != &next || field(&old.event.payload, "scan")? != &scan.json()) {
            return Err(invalid());
        }
        self.record_spot_cut(scan, logical, mono, EMPTY_PREFIX, &[], Some(&next))
    }

    // Replay derives exactly the same removal before hashing the new projection.
    // bind_spot_origins independently checks every retained key against both
    // the matching pre-loss owner and the validated terminal including fills.
    pub(in super::super) fn retire_empty_cancellation(
        &self,
        old: &Inventory,
        scan: &SpotInventoryScan,
        supplied: Option<&Json>,
        carry: &mut Vec<Json>,
    ) -> Result<bool> {
        let prior = old.event.payload.get(FIELD);
        let before = retired(prior)?;
        let after = retired(supplied.or(prior))?;
        if before == after {
            return Ok(!after.is_empty());
        }
        if !before.is_subset(&after) || after.len() != before.len() + 1 {
            return Err(invalid());
        }
        let key = after.difference(&before).next().ok_or_else(invalid)?;
        let prior = prior.ok_or_else(invalid)?;
        let next = supplied.ok_or_else(invalid)?;
        let mut targets = BTreeSet::from([key.clone()]);
        self.confirmed_spot_cut(old, scan, prior, next, carry, &mut targets, true)?;
        Ok(true)
    }

    pub(super) fn confirmed_spot_cut(
        &self,
        old: &Inventory,
        scan: &SpotInventoryScan,
        prior: &Json,
        next: &Json,
        carry: &mut Vec<Json>,
        targets: &mut BTreeSet<String>,
        unfilled: bool,
    ) -> Result<()> {
        let old_doc = checked(field(prior, "history")?)?;
        let new_doc = checked(field(next, "history")?)?;
        let cut = scan.cut()?;
        let previous = old.projection.int_field("observed_at_ms")?;
        let previous_scan = SpotInventoryScan::read(field(&old.event.payload, "scan")?)?;
        if old_doc.int_field("through_ms")? != previous
            || !previous_scan.coverage(previous)?
            || !scan.coverage(cut)?
            || old_doc.clone().set("through_ms", Json::int(cut)) != *new_doc
            || field(next, "origins")? != field(prior, "origins")?
            || previous_scan
                .wallet
                .clone()
                .set("updateTime", Json::int(cut))
                != scan.wallet
            || scan.fee_bound(self.config.fee_bps).is_err()
        {
            return Err(invalid());
        }
        // Require an exact decomposition of every remaining native lock.
        // A lower wallet lock alone cannot identify which order disappeared.
        let mut locked = BTreeMap::new();
        let mut remove = Vec::new();
        let assets = field(field(&old.projection, "basis")?, "assets")?
            .as_object()
            .ok_or_else(invalid)?;
        for row in array(&scan.wallet, "balances")? {
            let name = row.str_field("asset")?;
            let balance = amount(row, "locked")?;
            amount(row, "free")?;
            if locked.insert(name, balance).is_some() {
                return Err(invalid());
            }
        }
        if assets
            .keys()
            .any(|asset| !locked.contains_key(asset.as_str()))
            || !locked.contains_key(self.config.quote.as_str())
        {
            return Err(invalid());
        }
        for symbol in field(new_doc, "symbols")?
            .as_object()
            .ok_or_else(invalid)?
            .keys()
        {
            let asset = self
                .instrument_base(&InstrumentId::new(symbol)?)
                .ok_or_else(invalid)?;
            if !locked.contains_key(asset.as_str()) {
                return Err(invalid());
            }
        }
        for (i, held) in carry.iter().enumerate() {
            let observed = held.int_field("observed_at_ms")?;
            if targets.remove(&Digest::of_json(field(held, "native_key")?).hex()) {
                if observed >= previous
                    || held.get("unresolved_evidence").is_some()
                    || unfilled && !amount(held, "cumulative_qty")?.is_zero()
                {
                    return Err(invalid());
                }
                remove.push(i);
            } else if observed == previous {
                let remaining = locked
                    .get_mut(held.str_field("asset")?)
                    .ok_or_else(invalid)?;
                *remaining = remaining.checked_sub(amount(held, "principal")?)?;
            }
        }
        if locked.values().any(|v| !v.is_zero()) {
            return Err(invalid());
        }
        if !targets.is_empty() {
            return Err(invalid());
        }
        for i in remove.into_iter().rev() {
            carry.remove(i);
        }
        Ok(())
    }
}
