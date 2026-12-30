//! Join the reverse indexes to original logical orders by scoped native ID.
//! Reuse signed point lookups and the production tracker for all terms, legs,
//! cancel aliases, conditional parents and matching-engine children.
use super::*;
use super::origin::IndexKey;
use crate::binance::order_list;
use crate::binance::recovery::{read_order_evidence, recovery_tracker, OrderEvidence, ReadClaims};

impl History {
    pub fn verify(
        mut self, client: &Client, c: &ServiceConfig, core: &EconomicCore,
        opening: &Opening, bound: u64, unmatched: Option<&mut Option<(Digest, Json)>>,
    ) -> Result<Json> {
        let mut prior = opening.origin.prior.clone();
        let mut ordinals = BTreeSet::new();
        let mut bindings = Vec::new();
        for (_, local) in core.orders() {
            let ordinal = local.client_order_id.decode_in(&c.client_namespace)?.0;
            if ordinal == 0 || ordinal >= bound || !ordinals.insert(ordinal)
                || local.product != c.product || local.venue != client.scope.venue
                || !opening.origin.symbols.contains(&local.instrument)
                || local.close_position_discrepancy
            {
                return Err(missing());
            }
            // Core archives only durable LOCAL_PROVEN_NOT_SENT records.
            // Never demand a remote order for those. A conflicting remote
            // identity will remain in the indexes and reject the whole cut.
            if local.state == OrderState::ProvenNotSent {
                if local.venue_order_id.is_some() || !local.fills.is_empty() || !local.filled_qty.is_zero() {
                    return Err(missing());
                }
                continue;
            }
            let initial = ordinal < opening.origin.upper_exclusive;
            let native = self.verify_order(client, local, &mut prior, initial)?;
            bindings.push(Json::object()
                .set("symbol", Json::str(local.instrument.as_str()))
                .set("clientOrderId", Json::str(local.client_order_id.as_str()))
                .set("venueOrderId", Json::str(native)));
        }
        if !self.empty() {
            // All known native identities have been removed. The remaining
            // rows still block registration even if an alias carries a tag.
            let d = &core.config().descriptor;
            if prior.is_empty() && d.account == client.scope.account && d.venue == client.scope.venue
                && d.product == client.scope.product && d.mode == c.mode
                && core.config().client_namespace == c.client_namespace
            {
                if let Some(output) = unmatched {
                    *output = self.unmatched_candidates(core, opening);
                }
            }
            return Err(missing());
        }
        if !prior.is_empty() || client.verified_account()? != opening.origin.uid {
            return Err(missing());
        }
        let bounds_empty = bindings.is_empty() && bound == 1;
        Ok(Json::object()
            .set("origin_sha256", Json::str(opening.origin.pin.hex()))
            .set("product", Json::str(c.product.as_str()))
            .set("upper_exclusive", Json::int(i64::try_from(bound).map_err(|_| missing())?))
            .set("count", Json::int(bindings.len() as i64))
            .set("orders", Json::array(bindings))
            .set("pages", Json::array(self.boundaries))
            .set("next", Json::Null)
            // The independent account witness owns settlement verification.
            .set("settlements", if core.client_range_head().is_none() && bounds_empty { Json::array(vec![]) } else { Json::Null }))
    }

    pub(super) fn verify_order(
        &mut self, client: &Client, local: &OrderEntry,
        prior: &mut BTreeMap<IndexKey, (String, BTreeSet<i64>)>, initial: bool,
    ) -> Result<String> {
        if local.venue_order_id.is_none() && !local.writer_started { return Err(missing()); }
        let mut claims = ReadClaims::default();
        let proof = read_order_evidence(client, local, &mut Vec::new(), &mut claims, &mut None, true)?;
        let mut tracker = recovery_tracker(&client.scope, local)?;
        tracker.restore_identity(&proof.venue_order_id)?;
        let mut trades = BTreeMap::new();
        for trade in &proof.trades {
            if trades.insert(trade.native_trade_id.as_str(), trade).is_some() { return Err(missing()); }
        }
        let symbol = local.instrument.as_str().to_owned();
        if tracker.order.terms.list_kind().is_some() {
            let key = (symbol, tracker.list_id.ok_or_else(missing)?);
            let parent = self.parents.remove(&key).ok_or_else(missing)?;
            let alias = parent.str_field("listClientOrderId")? == spot_cancel_id(&local.client_order_id);
            order_list::observe_list(&mut tracker, &client.scope, &parent, alias, &mut Vec::new())?;
            if self.open_parents.remove(&key) != proof.terminal.is_none() {
                return Err(missing());
            }
            let direct = claims.spot_legs.iter().copied().collect::<BTreeSet<_>>();
            if direct.len() != tracker.children.len() { return Err(missing()); }
            for leg in &mut tracker.children {
                let id = leg.native_id.ok_or_else(missing)?;
                if !direct.contains(&id) || self.open.contains(&(leg.order.instrument.as_str().to_owned(), id))
                    != claims.open_legs.contains(&id)
                { return Err(missing()); }
                self.check_child(leg, &claims)?;
                self.consume(client, leg, &mut trades, prior, initial, &proof)?;
            }
        } else if tracker.order.terms.algo {
            let key = (symbol, tracker.algo_id.ok_or_else(missing)?);
            let parent = self.parents.remove(&key).ok_or_else(missing)?;
            // An ACK without actualOrderId is never a history proof.
            let raw = parent.str_field("actualOrderId")?;
            tracker.algo_response(&client.scope, &parent, &mut Vec::new(), true)?;
            if let Some(child) = tracker.native_id {
                if raw != child.to_string() || !claims.native.contains(raw)
                    || self.open_parents.contains(&key) { return Err(missing()); }
                self.check_child(&tracker, &claims)?;
                self.consume(client, &mut tracker, &mut trades, prior, initial, &proof)?;
            } else if !raw.is_empty() || self.open_parents.remove(&key) != proof.terminal.is_none()
                || tracker.terminal_status.map(|(kind, _)| kind)
                    != proof.terminal.as_ref().map(|w| w.report.kind)
                || proof.terminal.is_none() && !tracker.signed_usdm_open || !proof.trades.is_empty()
            {
                return Err(missing());
            }
        } else {
            self.consume(client, &mut tracker, &mut trades, prior, initial, &proof)?;
        }
        if !trades.is_empty() { return Err(missing()); }
        Ok(proof.venue_order_id)
    }

    fn check_child(&self, tracker: &Tracker, claims: &ReadClaims) -> Result<()> {
        let native = tracker.native_id.ok_or_else(missing)?;
        let key = (tracker.order.instrument.as_str().to_owned(), native);
        let (original, signed) = claims.child_clients.get(&native).ok_or_else(missing)?;
        let row = self.orders.get(&key).ok_or_else(missing)?;
        if original != tracker.order.client.as_str() || signed != row.str_field("clientOrderId")? {
            return Err(missing());
        }
        if tracker.list_id.is_some() {
            for trade in self.trades.get(&key).into_iter().flatten() {
                let id = trade.int_field("id")?.to_string();
                if claims.list_trades.get(&id) != Some(&native) { return Err(missing()); }
            }
        }
        Ok(())
    }

    fn consume(
        &mut self, client: &Client, tracker: &mut Tracker, trades: &mut BTreeMap<&str, &VenueTrade>,
        prior: &mut BTreeMap<IndexKey, (String, BTreeSet<i64>)>, initial: bool, proof: &OrderEvidence,
    ) -> Result<()> {
        let native = tracker.native_id.ok_or_else(missing)?;
        let key = (tracker.order.instrument.as_str().to_owned(), native);
        let row = self.orders.remove(&key).ok_or_else(missing)?;
        let first = row.int_field("time")?;
        let last = row.int_field("updateTime")?;
        let observed_id = row.str_field("clientOrderId")?;
        if observed_id.is_empty() { return Err(missing()); }
        tracker.order_query_response(&client.scope, &row, &mut Vec::new())?;
        if self.open.remove(&key) != tracker.terminal_status.is_none()
            || proof.terminal.is_some() && tracker.terminal_status.is_none()
            || tracker.list_id.is_none() && tracker.terminal_status.map(|(kind, _)| kind)
                != proof.terminal.as_ref().map(|w| w.report.kind)
        {
            return Err(missing());
        }
        let mut observed = BTreeSet::new();
        let mut quantity = Qty::ZERO;
        for entry in self.trades.remove(&key).unwrap_or_default() {
            let id = entry.int_field("id")?;
            let trade = trades.remove(id.to_string().as_str()).ok_or_else(missing)?;
            let time = entry.int_field("time")?;
            let buy = tracker.order.side == Side::Buy;
            if !observed.insert(id) || !(first..=last).contains(&time)
                || time.checked_mul(1_000_000) != Some(trade.at_ns)
                || entry.int_field("orderId")? != native || entry.str_field("symbol")? != key.0
                || trade.venue_order_id != proof.venue_order_id || trade.side != tracker.order.side
                || trade.qty != Qty::parse(reports::decimal(&entry, "qty")?)?
                || trade.price != Price::parse(reports::decimal(&entry, "price")?)?
                || trade.fee != Cash::parse(reports::decimal(&entry, "commission")?)?
                || trade.fee_asset.as_ref().ok_or_else(missing)?.as_str() != entry.str_field("commissionAsset")?
                || entry.get("side").is_some() && entry.str_field("side")? != trade.side.as_str()
                || entry.get("isBuyer").is_some() && entry.bool_field("isBuyer")? != buy
                || client.scope.product == Product::Spot && entry.bool_field("isBuyer")? != buy
                || client.scope.product == Product::Perpetual && (entry.str_field("side")? != trade.side.as_str()
                    || entry.str_field("positionSide")? != tracker.order.terms.position_side.as_str())
            {
                return Err(missing());
            }
            if trade.gross_quote.is_some() || entry.get("quoteQty").is_some() {
                let amount = Cash::parse(reports::decimal(&entry, "quoteQty")?)?;
                if trade.gross_quote.is_some_and(|x| x != amount)
                    || amount < trade.price.mul_qty_floor(trade.qty)?
                    || amount > trade.price.mul_qty_ceil(trade.qty)?
                { return Err(missing()); }
            }
            quantity = quantity.checked_add(trade.qty)?;
        }
        if quantity != tracker.cumulative { return Err(missing()); }
        match prior.remove(&key) {
            Some((id, trades)) if initial && (id == observed_id || !tracker.order.terms.algo
                && id == tracker.order.client.as_str()) && trades.is_subset(&observed) => (),
            None if !initial => (),
            _ => return Err(missing()),
        }
        Ok(())
    }
}
