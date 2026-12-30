//! Controlled restoration of terminal orders from a cash-only funding archive.
//! Historical contract evidence never installs approvals or spend authority.
use super::*;
use crate::capital::CapitalOrderOwnership;
#[path = "spot_capital_proof.rs"]
mod capital_proof;

// Keep the original field name for existing controlled buy observations.
const COMPLETE_ONLY: &str = "owned-spot-executions/2";
const POLICY: &str = "owned-spot-executions/3";
pub(in super::super) const PAID: &str = "settled_spot_buys";

fn keys(doc: &Json) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for value in array(doc, "orders")? {
        let id = value.as_str().ok_or_else(invalid)?;
        if ids.last().is_some_and(|prev: &String| prev.as_str() >= id)
            || Digest::parse_hex(id)?.hex() != id
        {
            return Err(invalid());
        }
        ids.insert(id.to_owned());
    }
    if ids.is_empty() || ids.len() > MAX_ROWS {
        return Err(invalid());
    }
    Ok(ids)
}

impl EconomicCore {
    /// Validate an independently committed opening and capital history.
    /// The returned books are only a settlement projection. No grant is restored.
    pub fn verified_spot_funding(funding: &Json, claims: &[Json]) -> Result<Json> {
        match funding.str_field("schema")? {
            "myrmeon-spot-funding/2" => capital_proof::resolve(funding, claims),
            "myrmeon-spot-funding/1"
                if funding.get("capital_head").is_none()
                    && !claims.iter().any(|c| {
                        c.get("body").is_some_and(|b| {
                            b.get("capital_head").is_some()
                                || b.get("admission_revision").is_some()
                                || b.get("owner").is_some_and(|o| o.get("proposal").is_some())
                        })
                    }) =>
            {
                Ok(funding.clone())
            }
            _ => Err(invalid()),
        }
    }

    /// Capture after funding and before the first placement on the lost writer.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_spot_funding(&self, uid: i64) -> Result<Json> {
        let d = &self.config.descriptor;
        let quote = &self.config.quote;
        if d.mode != Mode::LiveControlled
            || d.product != Product::Spot
            || d.venue.as_str() != "binance"
            || uid <= 0
            || self.stream_epoch == 0
            || self.stream_epoch > i64::MAX as u64
            || !self.orders.is_empty()
            || !self.fill_index.is_empty()
            || !self.account_observations.is_empty()
            || self.has_unresolved_settlement()
            || self.capital.pending_receipt().is_some()
            || !self.outbox.is_empty()
            || self
                .ledger
                .accounted_assets()
                .iter()
                .any(|asset| asset != quote)
            || !self.ledger.allocated_reserved(quote)?.is_zero()
            || !self.ledger.suspense(quote).is_zero()
        {
            return Err(invalid());
        }
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        let mut books = Json::object();
        for (book, state) in self.ledger.strategies() {
            let cash = state.assets.balance(quote).free;
            let mut row = Json::object().set("cash", money(cash));
            if let Some(c) = self.capital.contract(book) {
                let a = self
                    .capital
                    .allocation(&c.allocation_id)
                    .ok_or_else(invalid)?;
                if a.strategy != *book
                    || a.principal != cash
                    || a.revolving.is_some()
                    || grant.revoked
                {
                    return Err(invalid());
                }
                let owner = CapitalOrderOwnership {
                    grant: grant.grant.clone(),
                    strategy: book.clone(),
                    allocation_id: c.allocation_id.clone(),
                    contract_id: c.contract_id.clone(),
                    generation: c.generation,
                    execution_id: c.execution_id.clone(),
                };
                row = row
                    .set("owner", owner.to_json())
                    .set("task_id", Json::str(&a.task_id));
            }
            if book.as_str() == crate::capital::DESK {
                if row.get("owner").is_some()
                    || self.capital.allocation_for_strategy(book).is_some()
                {
                    return Err(invalid());
                }
                row = row.set("personal", Json::Bool(true));
            }
            books = books.set(book.as_str(), row);
        }
        Ok(Json::object()
            .set("schema", Json::str("myrmeon-spot-funding/1"))
            .set("scope", self.origin_scope(uid, self.stream_epoch as i64))
            .set("quote", Json::str(quote.as_str()))
            .set("total", money(self.ledger.total(quote)?))
            .set("books", books))
    }

    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn settle_empty_spot_buys(
        &mut self,
        scan: &SpotInventoryScan,
        history: Json,
        pin: Digest,
        funding: Json,
        funding_pin: Digest,
        orders: &[(&str, i64)],
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if orders.is_empty() || orders.len() > MAX_ROWS {
            return Err(invalid());
        }
        let symbols = field(&history, "symbols")?;
        for (symbol, id) in orders {
            let rows = array(field(symbols, symbol)?, "allOrders")?;
            let row = &rows[rows
                .binary_search_by_key(id, |r| r.int_field("orderId").unwrap_or(-1))
                .map_err(|_| invalid())?];
            if row.str_field("side")? != "BUY" {
                return Err(invalid());
            }
        }
        self.settle_empty_spot_orders(
            scan,
            history,
            pin,
            funding,
            funding_pin,
            orders,
            logical,
            mono,
        )
    }

    /// Select only new terminal keys. Redelivery is limited to the last
    /// complete batch with the original scan and the same pins.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn settle_empty_spot_orders(
        &mut self,
        scan: &SpotInventoryScan,
        history: Json,
        pin: Digest,
        funding: Json,
        funding_pin: Digest,
        orders: &[(&str, i64)],
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        let old = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        let proof = field(&old.event.payload, FIELD)?;
        if orders.is_empty() || orders.len() > MAX_ROWS {
            return Err(invalid());
        }
        let mut ids = BTreeSet::new();
        for (symbol, id) in orders {
            let key = native_key(
                &scan.scope(),
                &Json::object()
                    .set("symbol", Json::str(*symbol))
                    .set("orderId", Json::int(*id)),
            )?;
            if !ids.insert(Digest::of_json(&key).hex()) {
                return Err(invalid());
            }
        }
        let funding = pinned(funding_pin, funding);
        let batch = Json::array(ids.iter().cloned().map(Json::str).collect());
        if let Some(prior) = proof.get(PAID) {
            let previous = keys(prior)?;
            if field(prior, "funding")? != &funding {
                return Err(invalid());
            }
            if !previous.is_disjoint(&ids) {
                if prior.get("batch").or_else(|| prior.get("orders")) == Some(&batch)
                    && prior
                        .get("settled_ms")
                        .is_none_or(|value| Some(value) == history.get("through_ms"))
                    && field(proof, "history")? == &pinned(pin, history.clone())
                    && field(&old.event.payload, "scan")? == &scan.json()
                {
                    return Ok(false);
                }
                return Err(invalid());
            }
            ids.extend(previous);
        }
        let paid = Json::object()
            .set("policy", Json::str(POLICY))
            .set("batch", batch)
            .set("settled_ms", Json::int(scan.cut()?))
            .set("funding", funding)
            .set(
                "orders",
                Json::array(ids.into_iter().map(Json::str).collect()),
            );
        let next = proof
            .clone()
            .set("history", pinned(pin, history))
            .set(PAID, paid);
        self.record_spot_cut(scan, logical, mono, EMPTY_PREFIX, &[], Some(&next))
    }

    fn cash_opening(&self, funding: &Json) -> Result<DomainLedger> {
        let quote = &self.config.quote;
        if funding.str_field("schema")? != "myrmeon-spot-funding/1"
            || funding.str_field("quote")? != quote.as_str()
        {
            return Err(invalid());
        }
        let mut ledger = DomainLedger::new();
        ledger.install_unallocated(quote, amount(funding, "total")?)?;
        for (key, row) in field(funding, "books")?.as_object().ok_or_else(invalid)? {
            ledger.allocate(&StrategyId::new(key)?, quote, amount(row, "cash")?)?;
        }
        Ok(ledger)
    }

    // Rebuild in execution order using the normal quote-fee and FIFO posting path.
    // Never charge an unallocated balance or a sibling for a shortfall.
    fn posted_spot_ledger(&self, proof: &Json, epoch: i64, complete: bool) -> Result<DomainLedger> {
        let receipt = field(proof, PAID)?;
        let mut targets = keys(receipt)?;
        let retained = checked(field(receipt, "funding")?)?;
        let claims = array(proof, "origins")?;
        let resolved = Self::verified_spot_funding(retained, claims)?;
        let funding = &resolved;
        let doc = checked(field(proof, "history")?)?;
        Self::verify_spot_funding_window(
            retained,
            claims,
            doc.int_field("through_ms")?,
            Some(doc),
        )?;
        let scope = field(doc, "scope")?;
        if field(funding, "scope")?
            != &self.origin_scope(scope.int_field("native_account_uid")?, epoch)
        {
            return Err(invalid());
        }
        let mut ledger = self.cash_opening(funding)?;
        let partials = receipt.str_field("policy") == Ok(POLICY);
        let expanded = partials || receipt.str_field("policy") == Ok(COMPLETE_ONLY);
        if expanded {
            let at = receipt.int_field("settled_ms")?;
            if at <= 0
                || at > doc.int_field("through_ms")?
                || complete && at != doc.int_field("through_ms")?
            {
                return Err(invalid());
            }
            let batch = keys(&Json::object().set("orders", field(receipt, "batch")?.clone()))?;
            if !batch.is_subset(&targets) {
                return Err(invalid());
            }
        } else if receipt.get("policy").is_some() || receipt.get("batch").is_some() {
            return Err(invalid());
        }
        let mut owners = BTreeMap::new();
        for claim in array(proof, "origins")? {
            let origin = checked(claim)?;
            let ack = VenueReport::from_json(field(origin, "ack")?)?;
            owners.insert(
                (ack.instrument.as_str().to_owned(), ack.venue_order_id),
                field(origin, "owner")?,
            );
        }
        let mut executions = Vec::new();
        for (symbol, listing) in field(doc, "symbols")?.as_object().ok_or_else(invalid)? {
            let instrument = InstrumentId::new(symbol)?;
            let mut selected = BTreeMap::new();
            for row in array(listing, "allOrders")? {
                if !targets.remove(&Digest::of_json(&native_key(scope, row)?).hex()) {
                    continue;
                }
                let order = row.int_field("orderId")?;
                let owner = owners
                    .get(&(symbol.clone(), order.to_string()))
                    .ok_or_else(invalid)?;
                let name = owner.str_field("book")?;
                let book = field(field(funding, "books")?, name)?;
                // The statement verifier proves exact order-level cumulative
                // quantity and consideration. Only real executions are payable.
                // A zero-execution cancellation still has its own retirement path.
                let payable = match row.str_field("status")? {
                    "FILLED" => true,
                    "CANCELED" | "EXPIRED" if partials => {
                        let filled = amount(row, "executedQty")?;
                        filled.is_positive() && filled < amount(row, "origQty")?
                    }
                    _ => false,
                };
                if !payable
                    || !expanded && row.str_field("side")? != "BUY"
                    || expanded && row.int_field("updateTime")? > receipt.int_field("settled_ms")?
                {
                    return Err(invalid());
                }
                match owner.str_field("kind")? {
                    "STRATEGY"
                        if field(owner, "owner")? == field(book, "owner")?
                            && owner.str_field("task_id")? == book.str_field("task_id")?
                            && book.get("personal").is_none() =>
                    {
                        ()
                    }
                    "PERSONAL"
                        if expanded
                            && name == crate::capital::DESK
                            && book.bool_field("personal")?
                            && book.get("owner").is_none()
                            && owner.get("owner").is_none()
                            && !owner.str_field("request_id")?.is_empty()
                            && digest(owner, "request_digest")?
                                == Digest::of_json(field(owner, "request")?) =>
                    {
                        ()
                    }
                    _ => return Err(invalid()),
                }
                selected.insert(order, StrategyId::new(name)?);
            }
            for t in array(listing, "myTrades")? {
                let Some(book) = selected.get(&t.int_field("orderId")?) else {
                    if complete {
                        return Err(invalid());
                    }
                    continue;
                };
                // An absent flag cannot distinguish a true waiver from an
                // incomplete fee report. Keep v1 and v2 replay unchanged.
                if t.get("commissionPending").is_some() && t.bool_field("commissionPending")?
                    || partials
                        && amount(t, "commission")?.is_zero()
                        && t.bool_field("commissionPending") != Ok(false)
                {
                    return Err(invalid());
                }
                executions.push((
                    t.int_field("time")?,
                    instrument.clone(),
                    t.int_field("id")?,
                    book.clone(),
                    t,
                ));
            }
        }
        if !targets.is_empty() || executions.is_empty() {
            return Err(invalid());
        }
        executions.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
        let mut seen = BTreeSet::new();
        let quote = &self.config.quote;
        for (at, instrument, id, book, trade) in executions {
            let key = crate::ids::NativeFillKey {
                venue: self.config.descriptor.venue.clone(),
                account: self.config.descriptor.account.clone(),
                instrument: instrument.clone(),
                native_trade_id: id.to_string(),
            }
            .digest();
            if !seen.insert(key) || self.account_observations.disputed_fill(key) {
                return Err(invalid());
            }
            let base = self.instrument_base(&instrument).ok_or_else(invalid)?;
            let fee = amount(trade, "commission")?;
            let gross = amount(trade, "quoteQty")?;
            let debit = gross.checked_add(fee)?;
            let qty = amount(trade, "qty")?;
            if !trade.bool_field("isBuyer")? {
                if fee > gross {
                    return Err(invalid());
                }
                ledger.strategy_mut(&book)?.assets.reserve(base, qty)?;
                ledger.settle_sell_net(
                    &book,
                    base,
                    quote,
                    qty,
                    qty,
                    gross,
                    fee,
                    qty,
                    at.checked_mul(1_000_000).ok_or_else(invalid)?,
                    Some(key),
                )?;
                continue;
            }
            ledger.strategy_mut(&book)?.assets.reserve(quote, debit)?;
            ledger.settle_buy_net(
                &book,
                base,
                quote,
                qty,
                qty,
                gross,
                fee,
                debit,
                at.checked_mul(1_000_000).ok_or_else(invalid)?,
                Some(key),
            )?;
        }
        ledger.check_invariants()?;
        Ok(ledger)
    }

    pub(in super::super) fn settled_inventory(
        &self,
        old: &Inventory,
        scan: &SpotInventoryScan,
        supplied: Option<&Json>,
        carry: &mut Vec<Json>,
    ) -> Result<Option<DomainLedger>> {
        let prior = old.event.payload.get(FIELD);
        let receipt = prior.and_then(|p| p.get(PAID));
        let after = supplied.or(prior).and_then(|p| p.get(PAID));
        if receipt == after {
            return Ok(None);
        }
        let before = prior.ok_or_else(invalid)?;
        let next = supplied.ok_or_else(invalid)?;
        let mut other = self.account_observations.clone();
        other.spot_inventory = None;
        if before.get(RETIRED) != next.get(RETIRED)
            || self.capital.confirmed_grant().is_some()
            || self.capital.pending_receipt().is_some()
            || !other.is_empty()
            || !self.pending_fills.is_empty()
            || self.ledger.has_settlement_due()
        {
            return Err(invalid());
        }
        let after = after.ok_or_else(invalid)?;
        if receipt.is_some_and(|p| p.str_field("policy") == Ok(POLICY))
            && after.str_field("policy") != Ok(POLICY)
        {
            return Err(invalid());
        }
        let mut outstanding = keys(after)?;
        let epoch = old.event.payload.int_field("previous_writer_epoch")?;
        let opening = if let Some(previous) = receipt {
            if field(previous, "funding")? != field(after, "funding")? {
                return Err(invalid());
            }
            for id in keys(previous)? {
                if !outstanding.remove(&id) {
                    return Err(invalid());
                }
            }
            self.posted_spot_ledger(before, epoch, false)?
        } else {
            let funding = checked(field(after, "funding")?)?;
            let resolved = Self::verified_spot_funding(funding, array(next, "origins")?)?;
            self.cash_opening(&resolved)?
        };
        if opening.to_state_json() != self.ledger.to_state_json() || outstanding.is_empty() {
            return Err(invalid());
        }
        if after.get("policy").is_some() {
            if field(after, "batch")?
                != &Json::array(outstanding.iter().cloned().map(Json::str).collect())
            {
                return Err(invalid());
            }
        } else if receipt.is_some() {
            return Err(invalid());
        }
        self.confirmed_spot_cut(old, scan, before, next, carry, &mut outstanding, false)?;
        let ledger = self.posted_spot_ledger(
            next,
            old.event.payload.int_field("previous_writer_epoch")?,
            true,
        )?;
        let mut assets = ledger.accounted_assets();
        for row in array(&scan.wallet, "balances")? {
            let asset = AssetId::new(row.str_field("asset")?)?;
            if ledger.total(&asset)? != amount(row, "free")?.checked_add(amount(row, "locked")?)? {
                return Err(invalid());
            }
            assets.remove(&asset);
        }
        if !assets.is_empty() {
            return Err(invalid());
        }
        Ok(Some(ledger))
    }

    pub(super) fn verify_posted_spot_ledger(
        &self,
        proof: &Json,
        epoch: i64,
        projection: &Json,
        saved: bool,
    ) -> Result<()> {
        let Some(receipt) = proof.get(PAID) else {
            return Ok(());
        };
        let paid = keys(receipt)?;
        for held in array(projection, "external_orders")? {
            if paid.contains(&Digest::of_json(field(held, "native_key")?).hex()) {
                return Err(invalid());
            }
        }
        if saved {
            let mut expected = self.posted_spot_ledger(proof, epoch, false)?;
            // A later unrelated tape row may have changed suspense. Never
            // use that exception to allow a second charge for a paid trade.
            for fact in self.account_observations.unclaimed.values() {
                if self.restored_spot_trade(fact)? {
                    return Err(invalid());
                }
                for (asset, delta) in self.observation_deltas(fact)? {
                    let value = expected.suspense(&asset).checked_add(delta)?;
                    expected.commit_suspense(BTreeMap::from([(asset, value)]));
                }
            }
            if expected.to_state_json() != self.ledger.to_state_json() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    // Use the durable archive itself as the index after a restart. The
    // normal OMS has no corresponding order in a lost-prefix recovery.
    pub(in super::super::super) fn restored_spot_trade(&self, fact: &Json) -> Result<bool> {
        let Some(proof) = self
            .account_observations
            .spot_inventory
            .as_deref()
            .and_then(|i| i.event.payload.get(FIELD))
        else {
            return Ok(false);
        };
        let Some(receipt) = proof.get(PAID) else {
            return Ok(false);
        };
        let doc = field(field(proof, "history")?, "body")?;
        let trade_id = fact.str_field("native_trade_id")?;
        let Ok(id) = trade_id.parse::<i64>() else {
            return Ok(false);
        };
        let instrument = fact.get("instrument").and_then(Json::as_str);
        for (symbol, listing) in field(doc, "symbols")?.as_object().ok_or_else(invalid)? {
            if instrument.is_some_and(|v| v != symbol) {
                continue;
            }
            let trades = array(listing, "myTrades")?;
            let Ok(idx) = trades.binary_search_by_key(&id, |t| t.int_field("id").unwrap_or(-1))
            else {
                continue;
            };
            let trade = &trades[idx];
            let order_id = trade.int_field("orderId")?;
            let orders = array(listing, "allOrders")?;
            let order = &orders[orders
                .binary_search_by_key(&order_id, |o| o.int_field("orderId").unwrap_or(-1))
                .map_err(|_| invalid())?];
            let key = Digest::of_json(&native_key(field(doc, "scope")?, order)?).hex();
            if array(receipt, "orders")?
                .binary_search_by(|x| x.as_str().unwrap_or("").cmp(&key))
                .is_err()
            {
                continue;
            }
            let venue_id = fact.str_field("venue_order_id")?;
            let client_id = fact.str_field("client_order_id")?;
            if instrument.is_none()
                && !venue_id.is_empty()
                && !client_id.is_empty()
                && venue_id != order_id.to_string()
                && client_id != order.str_field("clientOrderId")?
            {
                // Trade numbers are symbol-local. Two distinct order identities
                // with no symbol do not prove a replay of this particular buy.
                continue;
            }
            if instrument.is_none()
                || trade_id != id.to_string()
                || venue_id != order_id.to_string()
                || client_id != order.str_field("clientOrderId")?
                || fact
                    .get("side")
                    .and_then(Json::as_str)
                    .is_some_and(|s| Some(s) != order.str_field("side").ok())
                || amount(fact, "qty")? != amount(trade, "qty")?
                || Price::parse(fact.str_field("price")?)?
                    != Price::parse(trade.str_field("price")?)?
                || amount(fact, "fee")? != amount(trade, "commission")?
                || !amount(trade, "commission")?.is_zero()
                    && fact.str_field("fee_asset")? != trade.str_field("commissionAsset")?
                || fact.int_field("at_ns")?
                    != trade
                        .int_field("time")?
                        .checked_mul(1_000_000)
                        .ok_or_else(invalid)?
                || fact.get("gross_quote").is_some()
                    && amount(fact, "gross_quote")? != amount(trade, "quoteQty")?
                || crate::event::ClaimPosition::read(fact)?.is_some()
            {
                return Err(EconError::Conflict {
                    what: "recovered Spot execution disagrees with incoming trade",
                });
            }
            return Ok(true);
        }
        Ok(false)
    }
}
