// Read-only open-order projection for the gross-balance Polymarket watch.
// Identity is (account-scoped snapshot, canonical instrument, venue order ID).
// This module does not own orders, create events, settle fills or call the venue.
use super::{unavailable, AssetId, BTreeMap, BTreeSet, Cash, Json, Result, Side, Snapshot, WalletTerms};
use myrmeon_core::fixed::{Bps, Price};
use myrmeon_core::ledger::cash_to_qty;

type Key = (String, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Debit {
    Shares(Option<Cash>),
    Quote(Option<(Cash, Cash)>),
    UnknownSide,
}

/// An active resting row requires a positive, exactly representable original
/// size.  Missing or malformed sizes never produce a debit estimate.
fn original(row: &Json) -> Option<Cash> {
    let size = Cash::parse(row.str_field("original_size").ok()?).ok()?;
    (size.is_positive() && cash_to_qty(size).is_ok()).then_some(size)
}

/// Only a non-negative cumulative quantity not exceeding the original size is
/// valid evidence.  Missing, negative, unparseable and 999/10-style rows are
/// unknown, never zero and never a deduction basis.
fn cumulative(row: &Json, size: Option<Cash>) -> Option<Cash> {
    let filled = Cash::parse(row.str_field("size_matched").ok()?).ok()?;
    let size = size?;
    (!filled.is_negative() && filled <= size).then_some(filled)
}

fn remaining(row: &Json) -> Option<Cash> {
    if row.str_field("status").ok()? != "LIVE"
        || !matches!(row.str_field("order_type").ok()?, "GTC" | "GTD")
    {
        return None;
    }
    let size = original(row)?;
    let filled = cumulative(row, Some(size))?;
    if filled >= size {
        return None;
    }
    let left = size.checked_sub(filled).ok()?;
    cash_to_qty(left).ok()?;
    Some(left)
}

fn bid(row: &Json, fee_upper: Option<Bps>) -> Option<(Cash, Cash)> {
    let quantity = cash_to_qty(remaining(row)?).ok()?;
    let price = Price::parse(row.str_field("price").ok()?).ok()?;
    if !price.is_positive() || price >= Price::parse("1").ok()? {
        return None;
    }
    let amount = price.mul_qty_ceil(quantity).ok()?;
    // Only LIVE resting shares. The fee ceiling comes from the venue's current
    // external maker rule (`Snapshot::pm_fee_policy`) when attested, otherwise
    // the documented venue maker maximum (`VENUE_EXTERNAL_MAKER_FEE_BPS`);
    // `fee_ceil` rounds up per order so split small orders never under-cover.
    // An order's own `fee_upper_bps` (taker cap) is never used here.
    // This upper bound is never posted as a fee or deducted from owner_free.
    let maker_rule = match fee_upper {
        Some(bps) => bps,
        None => Bps::new(super::VENUE_EXTERNAL_MAKER_FEE_BPS).ok()?,
    };
    let fee = amount.fee_ceil(maker_rule).ok()?;
    Some((amount, fee))
}

impl WalletTerms {
    pub(crate) fn parse(row: &Json) -> Option<Self> {
        let kind = row.str_field("order_type").ok()?;
        let price = Price::parse(row.str_field("price").ok()?).ok()?;
        if !matches!(kind, "GTC" | "GTD") || !price.is_positive() || price >= Price::parse("1").ok()? {
            return None;
        }
        Some(Self {
            side: match row.str_field("side").ok()? {
                "BUY" => Side::Buy,
                "SELL" => Side::Sell,
                _ => return None,
            },
            size: original(row)?,
            price,
            token: row.str_field("asset_id").ok()?.to_owned(),
            kind: kind.to_owned(),
        })
    }
}

impl Snapshot {
    pub(super) fn pm_cut_matches(&self, key: &Key) -> bool {
        !self.pm_pending.contains_key(key)
            && self.pm_terms.get(key).is_some_and(|terms| self.pm_cut_covers(key, terms))
    }

    pub(super) fn pm_cut_covers(&self, key: &Key, terms: &WalletTerms) -> bool {
        let Some(cut) = self.pm_cut.as_ref() else { return false };
        !cut.wallet.is_empty() && cut.chain_id > 0 && cut.block_number > 0
            && cut.block_hash.len() == 66 && cut.block_hash.starts_with("0x")
            && !terms.token.is_empty() && cut.claims.get(&key.0) == Some(&terms.token)
    }

    pub(crate) fn pm_consistent(&self, key: &Key) -> bool {
        self.pm_cut_matches(key)
            && matches!(self.pm_filled.get(key), Some(Some(q))
                if self.pm_own_verified.get(key) == Some(&Some(*q)))
    }

    pub(crate) fn pm_open_order(&mut self, instrument: &str, id: &str, row: &Json) -> Result<()> {
        // Preserve the existing exact identity validation, even on strict lanes.
        if row.str_field("id")? != id {
            return Err(unavailable());
        }
        // Cross-market mismatch: when the observation knows which claim token
        // an instrument maps to, a row naming another token is refused.
        if let (Some(expected), Ok(actual)) =
            (self.pm_claim_assets.get(instrument), row.str_field("asset_id"))
        {
            if actual != expected {
                return Err(unavailable());
            }
        }
        self.order(instrument, id)?;
        if let Some(terms) = WalletTerms::parse(row) {
            self.pm_terms.insert((instrument.to_owned(), id.to_owned()), terms);
        }
        let size = original(row);
        let value = match row.str_field("side").ok() {
            Some("SELL") => Debit::Shares(remaining(row)),
            Some("BUY") => Debit::Quote(bid(
                row,
                self.pm_fee_policy.as_ref().map(|policy| policy.upper_bps),
            )),
            _ => Debit::UnknownSide,
        };
        if self.pm_rows.insert((instrument.to_owned(), id.to_owned()), value).is_some() {
            return Err(unavailable());
        }
        self.pm_filled.insert(
            (instrument.to_owned(), id.to_owned()),
            cumulative(row, size),
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Projection {
    // Per funding scope, never registered with the Core or routed to a strategy.
    pub(super) external_orders: BTreeMap<Key, Debit>,
    pub(super) holds: BTreeMap<AssetId, Cash>,
    pub(super) fee_bounds: BTreeMap<AssetId, Cash>,
    pub(super) unavailable: BTreeSet<AssetId>,
}

impl Projection {
    fn add(&mut self, asset: &AssetId, value: Option<(Cash, Cash)>) {
        let sum = |map: &BTreeMap<AssetId, Cash>, v| {
            map.get(asset).copied().unwrap_or(Cash::ZERO).checked_add(v).ok()
        };
        let next = value.and_then(|(amount, fee)| {
            Some((sum(&self.holds, amount)?, sum(&self.fee_bounds, fee)?))
        });
        if let Some((amount, fee)) = next {
            self.holds.insert(asset.clone(), amount);
            if fee.is_positive() {
                self.fee_bounds.insert(asset.clone(), fee);
            }
        } else {
            self.unavailable.insert(asset.clone());
        }
    }

    pub(super) fn required(&self, asset: &AssetId) -> Option<Cash> {
        if self.unavailable.contains(asset) {
            return None;
        }
        self.holds.get(asset).copied().unwrap_or(Cash::ZERO)
            .checked_add(self.fee_bounds.get(asset).copied().unwrap_or(Cash::ZERO)).ok()
    }
}

// Called exactly once per accepted account sample, not on every local event.
// Account-wide incomplete evidence is distinct from a known asset's missing quantity.
pub(super) fn project(
    snapshot: &Snapshot,
    managed: &BTreeSet<Key>,
    quote: &AssetId,
    base_for: impl Fn(&str) -> Option<AssetId>,
) -> std::result::Result<Projection, String> {
    if !snapshot.pm_orders_observed || snapshot.pm_rows.len() != snapshot.orders.len() {
        return Err("PM_OPEN_ORDER_PAGE_UNVERIFIED".into());
    }
    let mut out = Projection::default();
    let mut ids = BTreeSet::new();
    for (key, debit) in &snapshot.pm_rows {
        if !snapshot.orders.contains(key) || !ids.insert(key.1.as_str()) {
            return Err("RESOURCE_ORDER_IDENTITY_CONFLICT".into());
        }
        if managed.contains(key) {
            continue;
        }
        out.external_orders.insert(key.clone(), debit.clone());
        let base = || base_for(&key.0).filter(|a| a != quote)
            .ok_or_else(|| "RESOURCE_INSTRUMENT_ASSET_UNKNOWN".to_owned());
        // External rows are not owned by this lane, so their `/data/order`
        // detail/trade verification does not exist.  The wallet-wide row is
        // already identity-, side-, size- and cumulative-validated by
        // `pm_open_order`/`remaining`/`bid`; a valid row contributes only its
        // remaining hold plus the attested fee ceiling.  A malformed row or an
        // unbounded fee yields `None` and is withheld by `add`/`bid`.  Own
        // rows never reach this point (`managed` skips them) and keep their
        // stricter detail+trade+receipt proof in `resource_inputs`.
        match debit {
            Debit::Shares(left) => out.add(&base()?, left.map(|v| (v, Cash::ZERO))),
            Debit::Quote(cost) => out.add(quote, *cost),
            Debit::UnknownSide => {
                out.unavailable.insert(quote.clone());
                out.unavailable.insert(base()?);
            }
        }
    }
    // A previously seen order may have filled between pages. Its absence is
    // not a cancellation. A terminal detail + receipt check retires the hold.
    for (key, terms) in &snapshot.pm_pending {
        // An absent, previously authenticated row remains fully charged
        // through its original local reservation. Visible conflicts stay held.
        if !snapshot.orders.contains(key) && managed.contains(key) {
            continue;
        }
        match terms.side {
            Side::Buy => { out.unavailable.insert(quote.clone()); }
            Side::Sell => {
                let base = base_for(&key.0).filter(|a| a != quote)
                    .or_else(|| AssetId::new(&terms.token).ok())
                    .ok_or_else(|| "RESOURCE_INSTRUMENT_ASSET_UNKNOWN".to_owned())?;
                out.unavailable.insert(base);
            }
        }
    }
    // This adapter attests gross token balances. If an adapter starts reporting
    // net balances, never silently subtract the same lock again, or assume a
    // coincidentally equal total proves coverage of that order.
    for asset in out.holds.keys() {
        if snapshot.locked.get(asset.as_str()) != Some(&Cash::ZERO) {
            out.unavailable.insert(asset.clone());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{LogicalOrderId, ObservedShortages, ResourceExposure, ResourceInputs,
                       ResourceStamp, ResourceView, StrategyId};
    use myrmeon_core::ids::Digest;

    fn a(v: &str) -> AssetId { AssetId::new(v).unwrap() }
    fn c(v: &str) -> Cash { Cash::parse(v).unwrap() }
    fn who() -> StrategyId { StrategyId::new("desk-tickets").unwrap() }
    fn id(v: &str) -> LogicalOrderId { LogicalOrderId(Digest::of(v.as_bytes())) }
    fn stamp() -> ResourceStamp {
        ResourceStamp { epoch: 1, generation: 1, start_sequence: 1, end_sequence: 1,
            observed_ns: 1, observed_wall_ns: 100, valid_until_ns: 10 }
    }
    fn snap() -> Snapshot {
        let mut s = Snapshot::default();
        for (key, amount) in [("YES", "6"), ("NO", "7"), ("pUSD", "100")] {
            s.available_balance(key, c(amount), c(amount), Cash::ZERO).unwrap();
        }
        s.pm_orders_observed = true;
        s.pm_set_fee_policy(Bps::new(50).unwrap(), "review-50bps").unwrap();
        s
    }
    fn row(key: &str, side: &str, size: &str, filled: &str, price: &str) -> Json {
        Json::object().set("id", Json::str(key)).set("status", Json::str("LIVE"))
            .set("side", Json::str(side)).set("order_type", Json::str("GTC"))
            .set("original_size", Json::str(size)).set("size_matched", Json::str(filled))
            .set("price", Json::str(price)).set("asset_id", Json::str("123"))
    }
    fn input(s: &Snapshot, local: &BTreeSet<Key>) -> ResourceInputs {
        let mut data = ResourceInputs::default();
        data.external = std::sync::Arc::new(project(s, local, &a("pUSD"), |x| Some(a(x))).unwrap());
        data.owner_free.insert(who(), BTreeMap::from([
            (a("YES"),c("6")), (a("NO"), c("7")), (a("pUSD"), c("100"))]));
        data.owned_claims = data.owner_free[&who()].clone();
        data
    }
    fn read(s: &Snapshot, data: &ResourceInputs) -> ResourceView {
        ObservedShortages::default().observe(stamp(), s, data, 2, 1).unwrap()
    }
    #[test]
    fn external_fee_bound_comes_from_attested_policy_version_and_rounds_each_order_up() {
        // A different current venue fee rule changes the hold: remaining 28
        // shares at 0.5 = 14 principal, fee ceil(14 * 100 bps) = 0.14.
        let mut s = snap();
        s.pm_set_fee_policy(Bps::new(100).unwrap(), "fee-rule-v2").unwrap();
        s.pm_open_order("YES", "b", &row("b", "BUY", "32", "4", "0.5")).unwrap();
        let v = read(&s, &input(&s, &BTreeSet::new()));
        assert_eq!(v.external.holds[&a("pUSD")], c("14"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.14"));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("85.86")));
        // Without an override the documented venue maker rule (50 bps) applies
        // — never the order/taker fee cap (2500 bps in the wallet LIMIT case),
        // which would over-reserve 2.00 instead of 0.07.
        let mut default_rule = snap();
        default_rule.pm_fee_policy = None;
        default_rule.pm_open_order("YES", "b", &row("b", "BUY", "32", "4", "0.5")).unwrap();
        let v = read(&default_rule, &input(&default_rule, &BTreeSet::new()));
        assert_eq!(v.external.holds[&a("pUSD")], c("14"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.07"));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("85.93")));
        assert!(v.external.unavailable.is_empty());
        // The wallet LIMIT shape: external BUY 20 original / 4 matched @0.5
        // holds 8 principal + 0.04 maker fee at 50 bps, not 2.00 at 2500 bps.
        let mut limit = snap();
        limit.pm_fee_policy = None;
        limit.pm_open_order("YES", "lim", &row("lim", "BUY", "20", "4", "0.5")).unwrap();
        let v = read(&limit, &input(&limit, &BTreeSet::new()));
        assert_eq!(v.external.holds[&a("pUSD")], c("8"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.04"));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("91.96")));
        // Small orders are rounded up individually: each 1-atom principal
        // order at 10 bps costs one full atom of fee, so split orders reserve
        // two atoms where one combined order would need one.
        let mut split = snap();
        split.pm_set_fee_policy(Bps::new(10).unwrap(), "fee-rule-v3").unwrap();
        split.pm_open_order("YES", "s1", &row("s1", "BUY", "1", "0", "0.00000001")).unwrap();
        split.pm_open_order("YES", "s2", &row("s2", "BUY", "1", "0", "0.00000001")).unwrap();
        let v = read(&split, &input(&split, &BTreeSet::new()));
        assert_eq!(v.external.holds[&a("pUSD")], c("0.00000002"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.00000002"));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("99.99999996")));
        let mut combined = snap();
        combined.pm_set_fee_policy(Bps::new(10).unwrap(), "fee-rule-v3").unwrap();
        combined.pm_open_order("YES", "s3", &row("s3", "BUY", "2", "0", "0.00000001")).unwrap();
        let one = read(&combined, &input(&combined, &BTreeSet::new()));
        assert_eq!(one.external.holds[&a("pUSD")], c("0.00000002"));
        assert_eq!(one.external.fee_bounds[&a("pUSD")], c("0.00000001"));
    }
    #[test]
    fn external_sell_partial_is_local_and_does_not_change_claims() {
        let mut s = snap();
        s.pm_open_order("YES", "s", &row("s","SELL","5","3","0.4")).unwrap();
        let data = input(&s, &BTreeSet::new());
        let v = read(&s, &data);
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("4")));
        assert_eq!(v.ceiling_for_new(&who(), &a("NO")), Some(c("7")));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("100")));
        assert_eq!(v.owner_free[&who()][&a("YES")], c("6"));
        assert_eq!(v.assets[&a("YES")].total, c("6"));
        assert!(v.shortages.is_empty() && v.orders.is_empty() && v.conflict.is_none());
        assert!(!v.allows_new(&who(), &a("YES"), c("4.00000001"), 2, 1));
    }
    #[test]
    fn external_bids_share_quote_and_leave_other_outcomes_available() {
        let mut s = snap();
        s.pm_open_order("YES", "b", &row("b","BUY","32","4","0.5")).unwrap();
        s.pm_open_order("NO", "n", &row("n","BUY","10","0","0.2")).unwrap();
        let v = read(&s, &input(&s, &BTreeSet::new()));
        assert_eq!(v.external.external_orders.len(), 2);
        assert_eq!(v.external.holds[&a("pUSD")], c("16"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.08"));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("83.92")));
        assert!(v.allows_new(&who(), &a("YES"), c("6"), 2, 1));
        assert!(!v.allows_new(&who(), &a("pUSD"), c("84"), 2, 1));
    }
    #[test]
    fn external_unknown_amount_or_side_limits_only_possible_debits() {
        for (side, cash_ok, yes_ok) in [("SELL",true,false),("BUY",false,true),("?",false,false)] {
            let mut s = snap();
            s.pm_open_order("YES","x",&row("x",side,"2","3","0.5")).unwrap();
            let v = read(&s, &input(&s,&BTreeSet::new()));
            assert_eq!(v.allows_new(&who(), &a("YES"), c("1"), 2, 1), yes_ok);
            assert_eq!(v.allows_new(&who(), &a("pUSD"), c("1"), 2, 1), cash_ok);
            assert!(v.allows_new(&who(), &a("NO"), c("1"), 2, 1));
            assert!(v.shortages.is_empty() && v.conflict.is_none());
        }
    }
    #[test]
    fn external_holds_survive_local_events_and_gateway_excludes_only_self() {
        let mut s = snap();
        s.pm_open_order("YES","other",&row("other","SELL","2","0","0.5")).unwrap();
        let initial = input(&s,&BTreeSet::new());
        let cut = read(&s,&initial);
        for (qty, valid) in [("4",true), ("5",false)] {
            let mut after = ResourceInputs::default();
            after.current.insert(id("local"), ResourceExposure {
                owner: who(), asset: a("YES"), worst: c(qty),
            });
            let projected = ResourceView::project_local(
                stamp(), &s, after, &initial.baseline, &cut.shortages, Some(&cut)).unwrap();
            assert!(std::sync::Arc::ptr_eq(&cut.external,&projected.external));
            assert_eq!(projected.order_allows(&id("local"),2,1),valid);
            assert!(!projected.order_allows(&id("local"),10,1));
            assert!(!projected.order_allows(&id("local"),2,2));
        }
        assert!(ResourceView::project_local(stamp(), &s, ResourceInputs::default(),
            &initial.baseline, &cut.shortages, None).is_err());
    }
    #[test]
    fn managed_id_is_never_counted_as_foreign_or_deducted_twice() {
        let mut s = snap();
        s.pm_open_order("YES","ours",&row("ours","SELL","2","0","0.5")).unwrap();
        s.pm_open_order("YES","theirs",&row("theirs","SELL","1","0","0.5")).unwrap();
        let mut data = input(&s,&BTreeSet::from([("YES".to_owned(),"ours".to_owned())]));
        data.current.insert(id("A"),ResourceExposure { owner:who(),asset:a("YES"),worst:c("2") });
        data.baseline.insert(id("A"),Cash::ZERO);
        let v = read(&s,&data);
        assert_eq!(v.external.external_orders.len(),1);
        assert!(v.external.external_orders.contains_key(&("YES".into(),"theirs".into())));
        assert!(!v.external.external_orders.contains_key(&("YES".into(),"ours".into())));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("3")));
        assert!(v.order_allows(&id("A"),2,1));
    }
    #[test]
    fn unverified_page_or_duplicate_identity_never_increases_capacity() {
        let mut s = snap();
        let project_page = |page: &Snapshot| project(page,&BTreeSet::new(),&a("pUSD"),|x|Some(a(x)));
        s.pm_orders_observed = false;
        assert!(project_page(&s).is_err());
        s.pm_orders_observed = true;
        assert!(s.pm_open_order("YES","x",&row("y","BUY","2","0","0.5")).is_err());
        s.pm_open_order("YES","x",&row("x","BUY","2","0","0.5")).unwrap();
        assert!(s.pm_open_order("YES","x",&row("x","BUY","2","0","0.5")).is_err());
        s.pm_rows.clear();
        assert!(project_page(&s).is_err());
    }
    #[test]
    fn invalid_cumulative_or_cross_market_rows_never_become_active_credit_evidence() {
        let mut s = snap();
        // Missing cumulative: unknown, never zero and never an active-valid row.
        let missing = Json::object()
            .set("id", Json::str("missing"))
            .set("side", Json::str("SELL"))
            .set("order_type", Json::str("GTC"))
            .set("status", Json::str("LIVE"))
            .set("original_size", Json::str("6"))
            .set("price", Json::str("0.5"));
        s.pm_open_order("YES", "missing", &missing).unwrap();
        assert_eq!(s.pm_filled.get(&("YES".into(), "missing".into())), Some(&None));
        assert!(matches!(
            s.pm_rows.get(&("YES".into(), "missing".into())),
            Some(Debit::Shares(None))
        ));
        assert!(!s.pm_row_active_valid(&("YES".into(), "missing".into())));
        // Negative and over-size (999/10) cumulative are unknown.
        for (id, filled) in [("neg", "-1"), ("over", "999")] {
            s.pm_open_order("YES", id, &row(id, "SELL", "10", filled, "0.5"))
                .unwrap();
            assert_eq!(s.pm_filled.get(&("YES".into(), id.into())), Some(&None));
            assert!(!s.pm_row_active_valid(&("YES".into(), id.into())));
        }
        // Fully-filled row is not an active resting row: terminal check needed.
        s.pm_open_order("YES", "full", &row("full", "SELL", "6", "6", "0.5"))
            .unwrap();
        assert_eq!(
            s.pm_filled.get(&("YES".into(), "full".into())),
            Some(&Some(c("6")))
        );
        assert!(!s.pm_row_active_valid(&("YES".into(), "full".into())));
        // Valid active row with real remainder and valid cumulative is usable.
        s.pm_open_order("YES", "valid", &row("valid", "SELL", "6", "2", "0.5"))
            .unwrap();
        assert!(s.pm_row_active_valid(&("YES".into(), "valid".into())));
        // Cross-market mismatch: a row naming another venue token is refused.
        let mut cross = snap();
        cross.pm_claim_assets.insert("YES".into(), "123".into());
        let mismatched = row("cross", "SELL", "2", "0", "0.5").set("asset_id", Json::str("999"));
        assert!(cross.pm_open_order("YES", "cross", &mismatched).is_err());
        // A duplicate venue id across two instruments is an identity conflict.
        let mut dup = snap();
        dup.pm_open_order("YES", "dup", &row("dup", "SELL", "2", "0", "0.5"))
            .unwrap();
        dup.pm_open_order("NO", "dup", &row("dup", "SELL", "2", "0", "0.5"))
            .unwrap();
        assert!(project(&dup, &BTreeSet::new(), &a("pUSD"), |x| Some(a(x))).is_err());
    }
    #[test]
    fn net_lock_without_attribution_is_not_subtracted_twice() {
        let mut s = snap();
        s.locked.insert("YES".into(), c("2"));
        s.available.insert("YES".into(), c("4"));
        s.pm_open_order("YES","x",&row("x","SELL","2","0","0.7")).unwrap();
        let v = read(&s,&input(&s,&BTreeSet::new()));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")),None);
        assert_eq!(v.ceiling_for_new(&who(), &a("NO")),Some(c("7")));
    }
    #[test]
    fn only_a_new_complete_cut_releases_external_occupancy() {
        let mut s = snap();
        s.pm_open_order("YES","x",&row("x","SELL","6","0","0.8")).unwrap();
        let mut watch = ObservedShortages::default();
        let full = watch.observe(stamp(),&s,&input(&s,&BTreeSet::new()),2,1).unwrap();
        assert_eq!(full.ceiling_for_new(&who(), &a("YES")),Some(Cash::ZERO));
        let s = snap();
        let clean = input(&s,&BTreeSet::new());
        // Whole-account end_sequence is audit only: a newer sequence with the
        // same asset evidence version is accepted and still sees the cut.
        let newer_sequence = ResourceStamp { end_sequence:2, ..stamp() };
        assert!(watch.observe(newer_sequence,&s,&clean,3,1).is_ok());
        let stale_generation = ResourceStamp { generation:2, ..stamp() };
        assert!(watch.observe(stale_generation,&s,&clean,3,1).is_err());
        let fresh = ResourceStamp { observed_ns:4, ..stamp() };
        let free = watch.observe(fresh,&s,&clean,5,1).unwrap();
        assert_eq!(free.ceiling_for_new(&who(), &a("YES")),Some(c("6")));
    }
    #[test]
    fn indexed_limits_match_reference_and_keep_other_orders() {
        let mut s = snap();
        s.pm_open_order("YES","other",&row("other","SELL","2","0","0.5")).unwrap();
        let mut data = input(&s,&BTreeSet::new());
        for (label, asset, amount, reflected) in [
            ("a", "YES", "3", "1"), ("b", "YES", "2", "0"), ("c","NO","7","0"),
            ("d", "pUSD", "4", "4")
        ] {
            data.current.insert(id(label),ResourceExposure {
                owner: who(), asset:a(asset), worst:c(amount)
            });
            data.baseline.insert(id(label),c(reflected));
        }
        let v = read(&s,&data);
        for label in ["YES","NO","pUSD"] {
            let asset = a(label);
            for skip in std::iter::once(None).chain(v.orders.iter()
                .filter(|(_,r)| r.asset == asset).map(|(k,_)| Some(k))) {
                let expected = v.orders.iter().filter(|(k,r)| r.asset == asset && Some(*k)!=skip)
                    .fold(v.external.required(&asset).unwrap(),
                        |sum,(_,r)| sum.checked_add(r.worst_unreflected).unwrap());
                assert_eq!(v.unreflected(&asset,skip),Some(expected));
            }
        }
        assert_eq!(v.ceiling_for_new(&who(),&a("YES")),Some(Cash::ZERO));
        assert!(v.order_allows(&id("a"),2,1));
        data.current.remove(&id("b"));
        let next = ResourceView::project_local(stamp(),&s,data.clone(),&data.baseline,
            &v.shortages, Some(&v)).unwrap();
        assert_eq!(next.ceiling_for_new(&who(),&a("YES")),Some(c("2")));
        assert_eq!(next.unreflected(&a("YES"),Some(&id("a"))),Some(c("2")));
    }
    #[test]
    fn unknown_market_buy_consumes_shared_quote_but_not_registered_outcomes() {
        let mut s = snap();
        let key = super::super::pm_external_instrument("999").unwrap();
        s.pm_open_order(&key, "unknown-bid", &row("unknown-bid", "BUY", "32", "4", "0.5"))
            .unwrap();
        let mut data = ResourceInputs::default();
        data.external = std::sync::Arc::new(project(
            &s, &BTreeSet::new(), &a("pUSD"),
            |name| super::super::pm_external_asset(name).or_else(|| Some(a(name))),
        ).unwrap());
        data.owner_free.insert(who(), BTreeMap::from([
            (a("YES"), c("6")), (a("NO"), c("7")), (a("pUSD"), c("100"))]));
        data.owned_claims = data.owner_free[&who()].clone();
        let v = read(&s, &data);
        assert_eq!(v.external.external_orders.len(), 1);
        assert_eq!(v.external.holds[&a("pUSD")], c("14"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.07"));
        // External rows are not ours: their validated wallet row contributes
        // remaining hold plus the fee ceiling; no owned-order detail is needed.
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("85.93")));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("6")));
        assert_eq!(v.ceiling_for_new(&who(), &a("NO")), Some(c("7")));
    }
    #[test]
    fn external_partial_fills_hold_only_the_remaining_size_without_owned_order_proof() {
        // R1 EXTERNAL "both": an external resting sell of 2 and an external
        // partial BUY (32 original, 4 matched) from another session. These rows
        // have no owned `/data/order` detail or trade history; the wallet row
        // identity/side/size/cumulative is what validates them.
        let mut s = snap();
        s.pm_open_order("YES", "sell", &row("sell", "SELL", "2", "0", "0.75")).unwrap();
        s.pm_open_order("YES", "buy", &row("buy", "BUY", "32", "4", "0.5")).unwrap();
        let v = read(&s, &input(&s, &BTreeSet::new()));
        assert_eq!(v.external.external_orders.len(), 2);
        assert_eq!(v.external.holds[&a("YES")], c("2"));
        assert_eq!(v.external.holds[&a("pUSD")], c("14"));
        assert_eq!(v.external.fee_bounds[&a("pUSD")], c("0.07"));
        assert!(v.external.unavailable.is_empty());
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("4")));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("85.93")));
        // A malformed external row is still withheld rather than guessed.
        let mut broken = snap();
        let mut bad = row("bad", "SELL", "5", "3", "0.4");
        bad = bad.set("original_size", Json::str("not-a-number"));
        broken.pm_open_order("YES", "bad", &bad).unwrap();
        let v = read(&broken, &input(&broken, &BTreeSet::new()));
        assert!(v.external.unavailable.contains(&a("YES")));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), None);
    }
    #[test]
    fn disappearing_external_order_waits_for_its_own_terminal_witness() {
        let mut s = snap();
        let key = ("YES".to_owned(), "lost".to_owned());
        s.pm_pending.insert(key.clone(), WalletTerms::parse(&row("lost","SELL","6","0","0.5")).unwrap());
        let v = read(&s, &input(&s, &BTreeSet::new()));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), None);
        assert_eq!(v.ceiling_for_new(&who(), &a("NO")), Some(c("7")));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("100")));
        s.pm_pending.remove(&key);
        let v = read(&s, &input(&s, &BTreeSet::new()));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("6")));
    }
    #[test]
    fn unknown_market_sell_is_isolated_to_its_raw_token() {
        let mut s = snap();
        let key = super::super::pm_external_instrument("123456").unwrap();
        s.pm_open_order(&key, "unknown-ask", &row("unknown-ask", "SELL", "5", "3", "0.4"))
            .unwrap();
        let mut data = ResourceInputs::default();
        data.external = std::sync::Arc::new(project(
            &s, &BTreeSet::new(), &a("pUSD"),
            |name| super::super::pm_external_asset(name).or_else(|| Some(a(name))),
        ).unwrap());
        data.owner_free.insert(who(), BTreeMap::from([
            (a("YES"), c("6")), (a("NO"), c("7")), (a("pUSD"), c("100"))]));
        data.owned_claims = data.owner_free[&who()].clone();
        let v = read(&s, &data);
        assert_eq!(v.external.holds[&a("123456")], c("2"));
        assert_eq!(v.ceiling_for_new(&who(), &a("YES")), Some(c("6")));
        assert_eq!(v.ceiling_for_new(&who(), &a("NO")), Some(c("7")));
        assert_eq!(v.ceiling_for_new(&who(), &a("pUSD")), Some(c("100")));
    }
}
