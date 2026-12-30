//! Controlled empty-prefix recovery. The caller authenticates both archives
//! independently of the scan. Neither a digest nor a client tag is authority.
use super::*;
use crate::ids::{LogicalOrderId, SendAttemptId};

#[path = "spot_buy_recovery.rs"]
mod buys;
#[path = "spot_cancellation.rs"]
mod cancellation;
pub(super) use buys::PAID;
#[path = "spot_open_prefix.rs"]
pub(super) mod open_prefix;
#[path = "spot_statement.rs"]
mod statement;
pub(super) const RETIRED: &str = "retired_unfilled";

pub(super) const FIELD: &str = "historical_spot_evidence";

fn field<'a>(doc: &'a Json, name: &str) -> Result<&'a Json> {
    doc.get(name).ok_or_else(invalid)
}

fn digest(doc: &Json, name: &str) -> Result<Digest> {
    let id = Digest::parse_hex(doc.str_field(name)?)?;
    if id == Digest::ZERO {
        return Err(invalid());
    }
    Ok(id)
}

#[cfg(any(test, feature = "client-range-fixtures"))]
fn pinned(pin: Digest, body: Json) -> Json {
    Json::object()
        .set("pin", Json::str(pin.hex()))
        .set("body", body)
}

fn checked(doc: &Json) -> Result<&Json> {
    let body = field(doc, "body")?;
    if digest(doc, "pin")? != Digest::of_json(body) {
        return Err(invalid());
    }
    Ok(body)
}

impl EconomicCore {
    pub(in super::super) fn archived_spot_request(&self, request: &str) -> Result<bool> {
        let Some(proof) = self
            .account_observations
            .spot_inventory
            .as_deref()
            .and_then(|cut| cut.event.payload.get(FIELD))
        else {
            return Ok(false);
        };
        for claim in array(proof, "origins")? {
            let owner = field(field(claim, "body")?, "owner")?;
            if owner.str_field("kind")? == "PERSONAL" && owner.str_field("request_id")? == request {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn origin_scope(&self, uid: i64, epoch: i64) -> Json {
        let d = &self.config.descriptor;
        Json::object()
            .set("account", Json::str(d.account.as_str()))
            .set("venue", Json::str(d.venue.as_str()))
            .set("product", Json::str("SPOT"))
            .set("native_account_uid", Json::int(uid))
            .set("risk_domain", Json::str(d.risk_domain.as_str()))
            .set("domain", Json::str(d.domain_id.as_str()))
            .set("run", Json::str(self.config.logical_run.as_str()))
            .set("timeline", Json::str(self.timeline.as_str()))
            .set("writer_epoch", Json::int(epoch))
    }

    /// Export on the original writer only. Retain separately from the lost OMS.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_spot_origin(&self, uid: i64, ack: &VenueReport) -> Result<Json> {
        let d = &self.config.descriptor;
        let o = self
            .order_by_client_id(&ack.client_order_id)
            .ok_or_else(invalid)?;
        let attempt = SendAttemptId::derive(o.id, o.auth_generation, 0);
        let native = o.native_order.as_ref().ok_or_else(invalid)?;
        if d.mode != Mode::LiveControlled
            || d.product != Product::Spot
            || d.venue.as_str() != "binance"
            || uid <= 0
            || self.stream_epoch == 0
            || self.stream_epoch > i64::MAX as u64
            || !self.installed_reports.contains(&ack.report_digest())
            || !self.spot_placement_origin(o)
            || o.state != OrderState::Acked
            || !o.filled_qty.is_zero()
            || !o.fees.is_zero()
            || o.venue != d.venue
            || o.product != Product::Spot
            || o.attempt_id != Some(attempt)
            || !o.writer_started
            || !o.handed_off
            || o.cancel_attempt.is_some()
            || self.terminal_disputed(&o.id)
            || o.venue_order_id.as_deref() != Some(ack.venue_order_id.as_str())
            || o.price != ack.price
            || o.instrument != ack.instrument
            || native.to_json()
                != Json::object()
                    .set("order_type", Json::str("LIMIT"))
                    .set("time_in_force", Json::str("GTC"))
        {
            return Err(invalid());
        }
        self.check_origin_ack(ack)?;
        let owner = if self.personal_book.as_ref() == Some(&o.strategy) {
            let (request, record) = self
                .personal_requests
                .iter()
                .find(|(_, r)| {
                    r.approved
                        .as_ref()
                        .is_some_and(|a| a.logical_order_id == o.id)
                })
                .ok_or_else(invalid)?;
            Json::object()
                .set("kind", Json::str("PERSONAL"))
                .set("request", record.request.clone())
                .set("request_id", Json::str(request))
                .set("request_digest", Json::str(record.digest.hex()))
        } else {
            let owner = self.capital.order_owner(&o.id).ok_or_else(invalid)?;
            let allocation = self
                .capital
                .allocation(&owner.allocation_id)
                .ok_or_else(invalid)?;
            if owner.strategy != o.strategy
                || allocation.strategy != o.strategy
                || allocation.task_id.is_empty()
            {
                return Err(invalid());
            }
            let (key, decision) = self
                .decisions
                .iter()
                .find(|(_, r)| {
                    r.receipt
                        .order_refs
                        .iter()
                        .any(|a| a.logical_order_id == o.id)
                })
                .ok_or_else(invalid)?;
            Json::object()
                .set("kind", Json::str("STRATEGY"))
                .set("owner", owner.to_json())
                .set("task_id", Json::str(&allocation.task_id))
                .set("decision", Json::str(key.as_ref()))
                .set("proposal_digest", Json::str(decision.payload_digest.hex()))
        };
        Ok(Json::object()
            .set("schema", Json::str("myrmeon-spot-origin/1"))
            .set("scope", self.origin_scope(uid, self.stream_epoch as i64))
            .set("owner", owner.set("book", Json::str(o.strategy.as_str())))
            .set("logical_order", Json::str(o.id.hex()))
            .set("attempt", Json::str(attempt.hex()))
            .set("generation", Json::int(o.auth_generation as i64))
            .set("side", Json::str(o.side.as_str()))
            .set("quantity", money(o.qty))
            .set("ack", ack.to_json()))
    }

    /// Export the original accepted proposal while the writer still owns
    /// the decision record. A missing resident proposal cannot be recreated.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_spot_decision(&self, origin: &Json) -> Result<Json> {
        let owner = field(origin, "owner")?;
        let key = owner.str_field("decision")?;
        let record = self.decision(key).ok_or_else(invalid)?;
        let proposal = record.original_proposal.as_ref().ok_or_else(invalid)?;
        let [approved] = record.receipt.order_refs.as_slice() else {
            return Err(invalid());
        };
        let ack = VenueReport::from_json(field(origin, "ack")?)?;
        self.check_origin_ack(&ack)?;
        if self.config.descriptor.mode != Mode::LiveControlled
            || self.config.descriptor.product != Product::Spot
            || origin.str_field("schema")? != "myrmeon-spot-origin/1"
            || owner.str_field("kind")? != "STRATEGY"
            || record.receipt.disposition != Disposition::Accepted
            || record.receipt.decision_key != key
            || proposal.decision_key.as_string() != key
            || proposal.payload_digest() != record.payload_digest
            || digest(owner, "proposal_digest")? != record.payload_digest
            || approved.logical_payload_digest != record.payload_digest
            || approved.logical_order_id.0 != digest(origin, "logical_order")?
            || approved.client_order_id.as_str() != ack.client_order_id
            || approved.strategy_instance != proposal.strategy_instance
            || proposal.strategy_instance.as_str() != owner.str_field("book")?
            || proposal.auth_generation != origin.uint_field::<u64>("generation")?
            || proposal.logical_run != self.config.logical_run
        {
            return Err(invalid());
        }
        Ok(proposal.to_json())
    }

    fn check_origin_ack(&self, ack: &VenueReport) -> Result<()> {
        if ack.provenance != crate::oms::CONTROLLED_SPOT_PLACEMENT
            || ack.kind != VenueReportKind::Accepted
            || ack.account != self.config.descriptor.account
            || ack.venue != self.config.descriptor.venue
            || ack.time.timeline_id != self.timeline
            || ack.time.ticks_ns <= 0
            || ack.time.ticks_ns % 1_000_000 != 0
            || ack.native_trade_id.is_some()
            || ack.claim_position.is_some()
            || ack.gross_quote.is_some()
            || !ack.qty.is_zero()
            || !ack.fee.is_zero()
            || ack.fee_asset != self.config.quote
            || !ack.price.is_positive()
            || ack.client_order_id.is_empty()
            || !ack
                .venue_order_id
                .parse::<i64>()
                .is_ok_and(|v| v > 0 && v.to_string() == ack.venue_order_id)
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Both pins must be obtained out of band. A new cut must include all
    /// previously accepted claims. Issuing this observation never places an order.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn reconcile_empty_spot_origins(
        &mut self,
        scan: &SpotInventoryScan,
        history: Json,
        history_pin: Digest,
        origins: &[(Digest, Json)],
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        if origins.len() > MAX_ROWS
            || self
                .account_observations
                .spot_inventory
                .as_deref()
                .is_none_or(|i| inventory_schema(&i.event) != Ok(EMPTY_PREFIX))
        {
            return Err(invalid());
        }
        let proof = Json::object()
            .set("history", pinned(history_pin, history))
            .set(
                "origins",
                Json::array(
                    origins
                        .iter()
                        .map(|(pin, o)| pinned(*pin, o.clone()))
                        .collect(),
                ),
            );
        let mut proof = proof;
        if let Some(prior) = self
            .account_observations
            .spot_inventory
            .as_deref()
            .and_then(|i| i.event.payload.get(FIELD))
        {
            for name in [RETIRED, PAID] {
                if let Some(value) = prior.get(name) {
                    proof = proof.set(name, value.clone());
                }
            }
        }
        self.record_spot_cut(scan, logical, mono, EMPTY_PREFIX, &[], Some(&proof))
    }

    pub(super) fn bind_spot_origins(
        &self,
        payload: Json,
        projection: &Json,
        supplied: Option<&Json>,
        event: Option<&DomainEvent>,
    ) -> Result<Json> {
        let saved = event.is_some_and(|e| e.sequence <= self.seq);
        let prior = if saved {
            None
        } else {
            self.account_observations
                .spot_inventory
                .as_deref()
                .and_then(|i| i.event.payload.get(FIELD))
        };
        let Some(proof) = supplied.or(prior) else {
            return Ok(payload);
        };
        if !cfg!(any(test, feature = "client-range-fixtures"))
            || payload.str_field("schema")? != EMPTY_PREFIX
            || payload.str_field("previous_inventory_event")? == Digest::ZERO.hex()
            || !self.orders.is_empty()
            || !self.installed_reports.is_empty()
            || !self.fill_index.is_empty()
        {
            return Err(invalid());
        }
        let history = checked(field(proof, "history")?)?;
        let through = history.int_field("through_ms")?;
        let cut = projection.int_field("observed_at_ms")?;
        let scope = field(projection, "scope")?;
        if through > cut
            || through < cut && !saved && prior != Some(proof)
            || through == cut && !projection.bool_field("open_orders_complete")?
        {
            return Err(invalid());
        }
        let index = self.verify_statement(
            history,
            scope,
            (through == cut).then_some(projection),
            prior,
        )?;
        let origin_scope = self.origin_scope(
            scope.int_field("native_account_uid")?,
            payload.int_field("previous_writer_epoch")?,
        );
        let claims = array(proof, "origins")?;
        if claims.len() > MAX_ROWS {
            return Err(invalid());
        }
        let mut native = BTreeSet::new();
        let mut clients = BTreeSet::new();
        let mut logical = BTreeSet::new();
        let mut requests = BTreeSet::new();
        let mut pins = BTreeSet::new();
        for claim in claims {
            let o = checked(claim)?;
            let ack = VenueReport::from_json(field(o, "ack")?)?;
            self.check_origin_ack(&ack)?;
            let id = LogicalOrderId(digest(o, "logical_order")?);
            let generation = o.int_field("generation")?;
            let key = (
                ack.instrument.as_str(),
                ack.venue_order_id.parse::<i64>().map_err(|_| invalid())?,
            );
            let row = index.get(&key).ok_or_else(invalid)?;
            if !native.insert((key.0.to_owned(), key.1))
                || !clients.insert(ack.client_order_id.clone())
                || !logical.insert(id)
                || !pins.insert(digest(claim, "pin")?)
                || o.str_field("schema")? != "myrmeon-spot-origin/1"
                || field(o, "scope")? != &origin_scope
                || field(o, "ack")? != &ack.to_json()
                || generation <= 0
                || SendAttemptId::derive(id, generation as u64, 0).0 != digest(o, "attempt")?
                || row.str_field("clientOrderId")? != ack.client_order_id
                || !matches!(row.get("origClientOrderId"), None | Some(Json::Null))
                || row.int_field("time")? != ack.time.ticks_ns / 1_000_000
                || Price::parse(row.str_field("price")?)? != ack.price
                || row.str_field("side")? != o.str_field("side")?
                || amount(row, "origQty")? != amount(o, "quantity")?
            {
                return Err(invalid());
            }
            let owner = field(o, "owner")?;
            let book = StrategyId::new(owner.str_field("book")?)?;
            match owner.str_field("kind")? {
                "PERSONAL" => {
                    if self.personal_order_id_for(digest(owner, "request_digest")?) != id {
                        return Err(invalid());
                    }
                    let request = owner.str_field("request_id")?;
                    if let Some(terms) = owner.get("request") {
                        self.personal_deadline(terms)?;
                        let order = field(terms, "order")?;
                        if Digest::of_json(terms) != digest(owner, "request_digest")?
                            || terms.str_field("request_id")? != request
                            || terms.int_field("authorization_generation")? != generation
                            || order.str_field("instrument")? != key.0
                            || order.str_field("side")? != o.str_field("side")?
                            || order.str_field("order_type")? != "LIMIT"
                            || order.str_field("time_in_force")? != "GTC"
                            || order.str_field("quantity_kind")? != "BASE"
                            || amount(order, "quantity")? != amount(o, "quantity")?
                            || Price::parse(order.str_field("price")?)? != ack.price
                        {
                            return Err(invalid());
                        }
                    }
                    if request.is_empty()
                        || self.personal_requests.contains_key(request)
                        || !requests.insert(request)
                        || owner.get("owner").is_some()
                    {
                        return Err(invalid());
                    }
                }
                "STRATEGY" => {
                    digest(owner, "proposal_digest")?;
                    let data = field(owner, "owner")?;
                    let original = crate::capital::CapitalOrderOwnership::from_json(data)?;
                    if original.to_json() != *data
                        || original.strategy != book
                        || original.generation == 0
                        || owner.str_field("task_id")?.is_empty()
                        || owner.str_field("decision")?.is_empty()
                    {
                        return Err(invalid());
                    }
                }
                _ => return Err(invalid()),
            }
        }
        if proof.get(RETIRED).is_some() {
            let mut settled = cancellation::retired(Some(proof))?;
            for held in array(projection, "external_orders")? {
                if settled.contains(&Digest::of_json(field(held, "native_key")?).hex()) {
                    return Err(invalid());
                }
            }
            for (symbol, id) in native {
                let row = index.get(&(symbol.as_str(), id)).ok_or_else(invalid)?;
                if settled.remove(&Digest::of_json(&native_key(scope, row)?).hex())
                    && (!matches!(row.str_field("status")?, "CANCELED" | "EXPIRED")
                        || !amount(row, "executedQty")?.is_zero())
                {
                    return Err(invalid());
                }
            }
            if !settled.is_empty() {
                return Err(invalid());
            }
        }
        if let Some(old) = prior {
            for claim in array(old, "origins")? {
                if !pins.contains(&digest(claim, "pin")?) {
                    return Err(invalid());
                }
            }
        }
        self.verify_posted_spot_ledger(
            proof,
            payload.int_field("previous_writer_epoch")?,
            projection,
            saved,
        )?;
        Ok(payload.set(FIELD, proof.clone()))
    }

    /// One record per statement order, including orders that were already
    /// terminal before the first surviving scan. Never add holds or postings.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_spot_history(&self) -> Result<Vec<Json>> {
        let inventory = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        if inventory_schema(&inventory.event)? != EMPTY_PREFIX {
            return Err(invalid());
        }
        let Some(proof) = inventory.event.payload.get(FIELD) else {
            return Ok(Vec::new());
        };
        let history = checked(field(proof, "history")?)?;
        if history.int_field("through_ms")? != inventory.projection.int_field("observed_at_ms")? {
            return Ok(Vec::new());
        }
        let scope = field(history, "scope")?;
        let mut owners = BTreeMap::new();
        for claim in array(proof, "origins")? {
            let origin = checked(claim)?;
            let ack = VenueReport::from_json(field(origin, "ack")?)?;
            owners.insert(
                (ack.instrument.as_str().to_owned(), ack.venue_order_id),
                origin,
            );
        }
        let mut records = Vec::new();
        for (symbol, listing) in field(history, "symbols")?.as_object().ok_or_else(invalid)? {
            let mut executions = BTreeMap::<i64, Vec<Json>>::new();
            for trade in array(listing, "myTrades")? {
                executions
                    .entry(trade.int_field("orderId")?)
                    .or_default()
                    .push(trade.clone());
            }
            for order in array(listing, "allOrders")? {
                let id = order.int_field("orderId")?;
                let mut row = Json::object()
                    .set("native_key", native_key(scope, order)?)
                    .set("historical_order", order.clone())
                    .set(
                        "historical_trades",
                        Json::array(executions.remove(&id).unwrap_or_default()),
                    )
                    .set("attribution", Json::str("EXTERNAL"));
                if let Some(origin) = owners.remove(&(symbol.clone(), id.to_string())) {
                    let owner = field(origin, "owner")?;
                    row = row
                        .set("attribution", Json::str(owner.str_field("kind")?))
                        .set("historical_owner", owner.clone())
                        .set("logical_order", field(origin, "logical_order")?.clone());
                }
                records.push(row);
            }
        }
        Ok(records)
    }

    /// Retain the last evidenced hold until an independent settlement rule
    /// releases it. Statement status and quarantine state are separate facts.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn controlled_spot_responsibilities(&self) -> Result<Vec<Json>> {
        let mut history = BTreeMap::new();
        for row in self.controlled_spot_history()? {
            if row.get("historical_owner").is_some() {
                history.insert(Digest::of_json(field(&row, "native_key")?), row);
            }
        }
        let inventory = self
            .account_observations
            .spot_inventory
            .as_deref()
            .ok_or_else(invalid)?;
        inventory
            .obligations()
            .iter()
            .map(|row| {
                let key = field(row, "native_key")?;
                let Some(record) = history.remove(&Digest::of_json(key)) else {
                    return Ok(row.clone());
                };
                if field(&record, "native_key")? != key {
                    return Err(invalid());
                }
                let mut held = row.clone();
                for (name, value) in record.as_object().ok_or_else(invalid)? {
                    held = held.set(name, value.clone());
                }
                Ok(held.set(
                    "missing",
                    Json::array(
                        array(row, "missing")?
                            .iter()
                            .filter(|v| v.as_str() != Some("execution_owner"))
                            .cloned()
                            .collect(),
                    ),
                ))
            })
            .collect()
    }
}
