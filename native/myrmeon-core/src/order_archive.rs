//! Recovery identities for local orders which never crossed a writer boundary.
use super::*;
use std::collections::BTreeMap;

/// Verified historical lookup, used only for an exception or a management request.
pub trait HistoricalOrderReader: std::fmt::Debug + Send + Sync {
    fn by_id(&self, id: LogicalOrderId) -> Result<(String, OrderEntry)>;
    fn by_client(&self, client: &str) -> Result<(String, OrderEntry)>;
}

const TRANSIT_LIMIT: usize = 16;
#[derive(Clone, Debug, Default)]
pub(super) struct ArchivedOrders {
    pub(super) count: u64,
    pub(super) held: Option<Json>,
    reader: Option<Arc<dyn HistoricalOrderReader>>,
    // An emitted archive may still be in the Journal outbox. Keep its exact material
    // only until its event is durable. Saturation stops maintenance, never admission.
    transit: BTreeMap<LogicalOrderId, (u64, String, OrderEntry)>,
}

fn conflict() -> EconError { EconError::Conflict { what: "historical order identity or checkpoint proof differs" } }

impl EconomicCore {
    pub fn set_historical_order_reader(&mut self, reader: Arc<dyn HistoricalOrderReader>) {
        self.archived.reader = Some(reader);
    }

    pub fn held_historical_input(&self) -> Option<&Json> { self.archived.held.as_ref() }

    pub(super) fn validate_held_input(raw: &Json) -> Result<()> {
        let body = raw.get("body").ok_or_else(conflict)?;
        match raw.str_field("kind")? {
            "VENUE_REPORT" if VenueReport::from_json(body)?.to_json() == *body => (),
            "TRANSPORT" if TransportFact::from_json(body)?.to_json() == *body => (),
            _ => return Err(conflict()),
        }
        if raw.str_field("received_boot")?.is_empty() { return Err(conflict()); }
        raw.int_field("received_ticks")?;
        Ok(())
    }

    /// Record only an exceptional financial input. The original must survive a
    /// crash between starting its lookup and applying the verified financial fact.
    pub fn hold_historical_input(&mut self, raw: Json, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        Self::validate_held_input(&raw)?;
        if let Some(existing) = &self.archived.held {
            return if existing == &raw { Ok(()) } else { Err(conflict()) };
        }
        let payload = Json::object().set("disposition", Json::str("HISTORICAL_INPUT_HELD"))
            .set("input_digest", Json::str(Digest::of_json(&raw).hex())).set("input", raw.clone());
        self.archived.held = Some(raw);
        self.next_sequence();
        let event = self.issue_event(DomainEventType::RecoveryObserved, payload, None, None, None, None, logical, mono);
        self.emit(event);
        Ok(())
    }

    fn verify_held_effect(&self, raw: &Json) -> Result<()> {
        let body = raw.get("body").ok_or_else(conflict)?;
        match raw.str_field("kind")? {
            "TRANSPORT" => {
                let fact = TransportFact::from_json(body)?;
                let key = (fact.writer_id, fact.writer_sequence);
                if self.transport_seen.get(&key) != Some(&Some(Digest::of_json(body))) { return Err(conflict()); }
            }
            "VENUE_REPORT" => {
                let report = VenueReport::from_json(body)?;
                if self.report_already_installed(&report.report_digest()) { return Ok(()); }
                // A native trade from a second transport can be an economic no-op.
                // Verify the settled fill, its owner and any native execution time.
                self.validate_report_scope(&report)?;
                if !matches!(report.kind, VenueReportKind::PartiallyFilled | VenueReportKind::Filled) {
                    return Err(conflict());
                }
                let order = self.order_by_client_id(&report.client_order_id).ok_or_else(conflict)?;
                if self.fill_index.get(&Self::fill_key(&report)?) != Some(&order.id) { return Err(conflict()); }
                let fill = self.match_settled_fill(order, &report).ok_or_else(conflict)?;
                match report.provenance.as_str() {
                    "binance:myTrades:trade-time" if fill.trade_occurrence_ns != Some(report.time.ticks_ns) => return Err(conflict()),
                    "binance:spot-full:order-transact-time" if fill.order_transaction_ns != Some(report.time.ticks_ns) => return Err(conflict()),
                    _ => (),
                }
            }
            _ => return Err(conflict()),
        }
        Ok(())
    }

    pub fn complete_historical_input(&mut self, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        let raw = self.archived.held.as_ref().ok_or_else(conflict)?;
        self.verify_held_effect(raw)?;
        let payload = Json::object().set("disposition", Json::str("HISTORICAL_INPUT_APPLIED"))
            .set("input_digest", Json::str(Digest::of_json(raw).hex()));
        self.archived.held = None;
        self.next_sequence();
        let event = self.issue_event(DomainEventType::RecoveryObserved, payload, None, None, None, None, logical, mono);
        self.emit(event);
        Ok(())
    }

    pub(super) fn replay_historical_input(&mut self, event: &DomainEvent, hold: bool) -> Result<()> {
        if event.order_ref.is_some() || event.fill_ref.is_some() || event.attempt_ref.is_some()
            || event.strategy_instance.is_some() { return Err(conflict()); }
        if hold {
            let raw = event.payload.get("input").ok_or_else(conflict)?;
            Self::validate_held_input(raw)?;
            if self.archived.held.is_some() || Digest::of_json(raw).hex() != event.payload.str_field("input_digest")? {
                return Err(conflict());
            }
            self.archived.held = Some(raw.clone());
        } else {
            let raw = self.archived.held.as_ref().ok_or_else(conflict)?;
            if Digest::of_json(raw).hex() != event.payload.str_field("input_digest")? { return Err(conflict()); }
            self.verify_held_effect(raw)?;
            self.archived.held = None;
        }
        Ok(())
    }

    pub fn archived_order_count(&self) -> u64 { self.archived.count }

    pub fn release_durable_archives(&mut self, durable: u64) {
        self.archived.transit.retain(|_, (seq, _, _)| *seq > durable);
    }

    pub fn archived_id_known(&self, id: LogicalOrderId) -> bool {
        self.archived.count > 0 && !self.orders.contains_key(&id)
            && self.transport_seen.get(&(local_not_sent_writer_id(&id), 1)).is_some_and(Option::is_some)
    }

    pub fn archived_client_possible(&self, client: &str) -> bool {
        if self.archived.count == 0 || self.client_index.contains_key(client) { return false; }
        ClientOrderId::from_encoded(client).is_ok_and(|id| self.client_was_allocatable(&id))
    }

    pub fn historical_client_read_needed(&self, client: &str) -> bool {
        self.archived_client_possible(client)
            && !self.archived.transit.values().any(|(_, _, order)| order.client_order_id.as_str() == client)
    }

    pub fn historical_transport_read_needed(&self, fact: &TransportFact) -> bool {
        self.archived_id_known(fact.logical_order_id)
            && !self.transport_seen.contains_key(&(fact.writer_id.clone(), fact.writer_sequence))
            && !self.archived.transit.contains_key(&fact.logical_order_id)
    }

    pub fn historical_order(&self, id: LogicalOrderId) -> Result<Option<OrderEntry>> {
        if let Some(order) = self.order(&id) { return Ok(Some(order.clone())); }
        if !self.archived_id_known(id) { return Ok(None); }
        let (key, order) = self.read_archived_id(id)?;
        self.check_rehydration(&key, &order)?;
        Ok(Some(order))
    }

    fn read_archived_id(&self, id: LogicalOrderId) -> Result<(String, OrderEntry)> {
        if let Some((_, key, order)) = self.archived.transit.get(&id) {
            return Ok((key.clone(), order.clone()));
        }
        let result = self.archived.reader.as_ref().ok_or_else(conflict)?.by_id(id)?;
        if result.1.id != id { return Err(conflict()); }
        Ok(result)
    }

    pub fn ensure_historical_order(&mut self, id: LogicalOrderId, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if !self.archived_id_known(id) { return Ok(()); }
        let (key, order) = self.read_archived_id(id)?;
        self.rehydrate_local_unsent(&key, order, logical, mono)
    }

    pub fn ensure_historical_client(&mut self, client: &str, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        if !self.archived_client_possible(client) { return Ok(()); }
        let recent = self.archived.transit.values().find(|(_, _, o)| o.client_order_id.as_str() == client);
        let (key, order) = match recent {
            Some((_, key, order)) => (key.clone(), order.clone()),
            None => self.archived.reader.as_ref().ok_or_else(conflict)?.by_client(client)?,
        };
        if order.client_order_id.as_str() != client { return Err(conflict()); }
        self.rehydrate_local_unsent(&key, order, logical, mono)
    }

    fn check_rehydration(&self, key: &str, order: &OrderEntry) -> Result<()> {
        let record = self.decision(key).ok_or_else(conflict)?;
        let [approved] = record.receipt.order_refs.as_slice() else { return Err(conflict()); };
        if record.receipt.disposition != Disposition::Accepted || record.receipt.decision_key != key
            || !self.archived_id_known(order.id) || self.client_index.contains_key(order.client_order_id.as_str())
            || approved.logical_order_id != order.id || approved.client_order_id != order.client_order_id
            || approved.strategy_instance != order.strategy || approved.venue != order.venue
            || approved.instrument != order.instrument || approved.product != order.product
            || approved.auth_generation != order.auth_generation || order.state != OrderState::ProvenNotSent
            || !order.fills.is_empty() || order.venue_order_id.is_some() || order.writer_started || order.handed_off
            || !order.reserved_cash.is_zero() || !order.reserved_qty.is_zero() || !order.reserved_fee.is_zero() {
            return Err(conflict());
        }
        Ok(())
    }

    fn extract_archive_order(&self, proof: &Json) -> Result<Option<OrderEntry>> {
        let key = proof.str_field("decision_key")?;
        let Some((order, origin, proposal, transport)) = self.local_unsent_identity(key) else { return Ok(None); };
        let scope = proof.get("scope").ok_or_else(conflict)?;
        let anchor = proof.get("anchor").ok_or_else(conflict)?;
        let coverage = proof.get("identity_coverage").ok_or_else(conflict)?;
        let sequence: u64 = anchor.uint_field("sequence")?;
        if proof.str_field("class")? != "LOCAL_PROVEN_NOT_SENT" || proof.uint_field::<u64>("generation")? == 0
            || sequence > self.seq || anchor.uint_field::<u64>("epoch")? > self.stream_epoch
            || scope.str_field("timeline")? != self.timeline.as_str()
            || !scope.bool_field("require_identity_index")?
            || scope.str_field("config_digest")? != Digest::of_json(&self.config.to_json()).hex()
            || scope.str_field("logical_run")? != self.config.logical_run.as_str()
            || scope.str_field("risk_domain")? != self.config.descriptor.risk_domain.as_str()
            || proof.str_field("account")? != self.config.descriptor.account.as_str()
            || coverage.get("stream_id") != scope.get("stream_id")
            || coverage.uint_field::<u64>("coverage_sequence")? != sequence
            || coverage.uint_field::<u64>("coverage_epoch")? != anchor.uint_field::<u64>("epoch")?
            || coverage.str_field("coverage_event_id")? != anchor.str_field("event_id")?
            || proof.str_field("order_id")? != order.id.hex() || proof.str_field("origin")? != origin.hex()
            || proof.str_field("proposal_digest")? != proposal.hex() || proof.str_field("transport_digest")? != transport.hex()
            || proof.str_field("order_digest")? != Digest::of_json(&order.to_state_json()).hex() {
            return Ok(None);
        }
        for (json, field) in [(proof,"slot_digest"),(anchor,"prefix_digest"),(anchor,"envelope_digest"),
            (scope,"opening_digest"),(scope,"config_digest"),(coverage,"coverage_chain")] {
            Digest::parse_hex(json.str_field(field)?)?;
        }
        Ok(Some(order.clone()))
    }

    /// Consume a proof emitted by the independently verified checkpoint publisher.
    /// A moved responsibility, saturated transit buffer or absent candidate stays resident.
    pub fn archive_local_unsent(&mut self, proof: &Json, logical: &LogicalTime, mono: &MonoTime) -> Result<bool> {
        if self.archived.reader.is_none() || self.archived.transit.len() >= TRANSIT_LIMIT { return Ok(false); }
        let Some(order) = self.extract_archive_order(proof)? else { return Ok(false); };
        let key = proof.str_field("decision_key")?.to_owned();
        let payload = Json::object().set("schema", Json::str("myrmeon-order-archive/1"))
            .set("disposition", Json::str("ORDER_ARCHIVED")).set("order", order.to_state_json())
            .set("order_digest", Json::str(proof.str_field("order_digest")?)).set("checkpoint_proof", proof.clone());
        self.remove_archive_order(&order)?;
        self.next_sequence();
        let event = self.issue_event(DomainEventType::RecoveryObserved, payload, Some(order.id),
            None, None, Some(order.strategy.clone()), logical, mono);
        self.archived.transit.insert(order.id, (self.seq, key, order));
        self.emit(event);
        Ok(true)
    }

    fn remove_archive_order(&mut self, order: &OrderEntry) -> Result<()> {
        self.archived.count = self.archived.count.checked_add(1).ok_or(EconError::Overflow("archived orders"))?;
        self.orders.remove(&order.id);
        self.client_index.remove(order.client_order_id.as_str());
        Ok(())
    }

    pub fn rehydrate_local_unsent(&mut self, key: &str, order: OrderEntry, logical: &LogicalTime, mono: &MonoTime) -> Result<()> {
        self.check_rehydration(key, &order)?;
        let raw = order.to_state_json();
        let payload = Json::object().set("schema", Json::str("myrmeon-order-rehydrated/1"))
            .set("disposition", Json::str("ORDER_REHYDRATED")).set("decision_key", Json::str(key))
            .set("order_digest", Json::str(Digest::of_json(&raw).hex())).set("order", raw);
        self.next_sequence();
        let event = self.issue_event(DomainEventType::RecoveryObserved, payload, Some(order.id),
            None, None, Some(order.strategy.clone()), logical, mono);
        self.insert_historical_order(order);
        self.emit(event);
        Ok(())
    }

    fn insert_historical_order(&mut self, order: OrderEntry) {
        self.archived.count -= 1;
        self.archived.transit.remove(&order.id);
        self.client_index.insert(order.client_order_id.as_str().to_owned(), order.id);
        self.orders.insert(order.id, order);
    }

    pub(super) fn replay_archive_disposition(&mut self, event: &DomainEvent, retire: bool) -> Result<()> {
        let raw = event.payload.get("order").ok_or_else(conflict)?;
        let order = OrderEntry::from_state_json(raw)?;
        if event.order_ref != Some(order.id) || event.strategy_instance.as_ref() != Some(&order.strategy)
            || event.payload.str_field("order_digest")? != Digest::of_json(raw).hex()
            || order.to_state_json() != *raw || event.fill_ref.is_some() || event.attempt_ref.is_some() { return Err(conflict()); }
        if retire {
            let proof = event.payload.get("checkpoint_proof").ok_or_else(conflict)?;
            if event.payload.str_field("schema")? != "myrmeon-order-archive/1"
                || self.extract_archive_order(proof)?.as_ref() != Some(&order) { return Err(conflict()); }
            self.remove_archive_order(&order)?;
        } else {
            if event.payload.str_field("schema")? != "myrmeon-order-rehydrated/1" { return Err(conflict()); }
            self.check_rehydration(event.payload.str_field("decision_key")?, &order)?;
            self.insert_historical_order(order);
        }
        Ok(())
    }
}

