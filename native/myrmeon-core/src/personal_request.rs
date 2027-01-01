//! Personal requests share the Core economic checks and OMS, without a strategy decision.
//! The authenticated account writer must commit the outbox before publishing
//! a result. Confirmation is a terms binding, never proof of authority.
use super::*;
use crate::fixed::{Price, Qty};

#[derive(Debug, Clone)]
pub(super) struct Record {
    pub(super) request: Json,
    pub(super) digest: Digest,
    pub(super) approved: Option<ApprovedOrderRef>,
    rejection: Option<Json>,
    state: &'static str,
    at: i64,
    submitted: Option<(i64, u64)>,
    deadline: i64,
    seq: u64,
}

type ActivityKey = (i64, u64, Option<LogicalOrderId>);
pub(super) type ActivityIndex = std::collections::BTreeMap<ActivityKey, String>;

fn invalid() -> EconError {
    EconError::InvalidInput("invalid personal request or transition".into())
}

impl Record {
    pub(super) fn max_order(&self) -> Result<Option<Cash>> {
        self.request
            .get("order")
            .ok_or_else(invalid)?
            .config_str("max_order")?
            .map(Cash::parse)
            .transpose()
    }
    fn activity_key(&self) -> ActivityKey {
        let (time, seq) = self.submitted.unwrap_or((self.at, self.seq));
        (time, seq, None)
    }

    fn row(&self) -> Json {
        let mut row = Json::object();
        if let Some((at, seq)) = self.submitted {
            row = row.set("submitted_ns", Json::int(at)).set("submitted_seq", Json::int(seq as i64));
        }
        if let Some(r) = &self.approved {
            row = row.set("approved", r.to_json())
        }
        if let Some(r) = &self.rejection {
            row = row.set("rejection", r.clone())
        }
        row.set("terms", self.request.clone())
            .set("terms_sha256", Json::str(self.digest.hex()))
            .set("request", Json::str(self.state))
            .set("at_ns", Json::int(self.at))
            .set("sequence", Json::int(self.seq as i64))
    }

    fn status(&self) -> Json {
        let reason = match self.state {
            "WAITING" => "AWAITING_ACCOUNT_SYNC",
            "EXPIRED" => "EXPIRED_BEFORE_DISPATCH",
            _ => "WITHDRAWN_BEFORE_DISPATCH",
        };
        let row = Json::object()
            .set(
                "request_id",
                self.request.get("request_id").unwrap().clone(),
            )
            .set("request", Json::str(self.state))
            .set("strategy_decision", Json::Null)
            .set("admission", Json::Null)
            .set("order", Json::Null)
            .set("order_id", Json::Null)
            .set(
                "write",
                Json::str(if self.state == "WAITING" {
                    "NOT_STARTED"
                } else {
                    "PROVEN_NOT_SENT"
                }),
            )
            .set("liability", Json::str("NONE"))
            .set("reason", Json::str(reason))
            // Domain sequence is not a Journal acknowledgement.
            .set("journal_sequence", Json::Null);
        if let Some(rej) = &self.rejection {
            return row
                .set("admission", Json::str("REJECTED"))
                .set("reason", rej.get("code").unwrap().clone())
                .set("detail", rej.get("detail").unwrap().clone());
        }
        row
    }
}

impl EconomicCore {
    /// Only an explicitly reviewed resting order may wait.
    pub fn personal_wait_allowed(terms: &Json) -> bool {
        terms.str_field("schema") == Ok("myrmeon-order-request/2")
            && terms.str_field("wait_policy") == Ok("UNTIL_DEADLINE")
            && terms.get("order").is_some_and(Self::resting_personal_order)
    }

    fn resting_personal_order(order: &Json) -> bool {
        match order.str_field("order_type") {
            Ok("GTC") => order.get("time_in_force").is_none(),
            Ok("LIMIT") => order.str_field("time_in_force") == Ok("GTC"),
            _ => false,
        }
    }

    pub fn personal_limit_independent(&self, order: &Json) -> Result<bool> {
        let limits = &self.config.limits;
        let needs_mark = self.config.descriptor.product == Product::Spot
            && order.str_field("side")? == "BUY"
            && (limits.max_position_notional.is_positive()
                || limits.max_account_position_notional.is_positive());
        Ok(Self::resting_personal_order(order) && order.config_str("price")?.is_some()
            && limits.price_band_bps.is_none() && !needs_mark)
    }

    pub(super) fn personal_deadline(&self, r: &Json) -> Result<i64> {
        let d = &self.config.descriptor;
        if r.str_field("schema")? != "myrmeon-order-request/2" {
            return Err(EconError::Unsupported("REINITIALIZE_REQUIRED: incompatible manual order request"));
        }
        r.config_fields(
            "request",
            &[
                "schema",
                "request_id",
                "account_scope",
                "book",
                "origin",
                "authorization_generation",
                "policy_version",
                "deadline_ns",
                "wait_policy",
                "order",
            ],
        )?;
        let id = r.str_field("request_id")?;
        let deadline = r
            .str_field("deadline_ns")?
            .parse::<i64>()
            .map_err(|_| invalid())?;
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
            || (r.str_field("wait_policy")? != "NO_WAIT" && !Self::personal_wait_allowed(r))
            || r.str_field("origin")? != "PERSONAL"
            || r.str_field("book")? != "personal"
            || r.str_field("account_scope")? != d.account.as_str()
            || r.int_field("authorization_generation")? <= 0
            || r.int_field("policy_version")? <= 0
            || deadline <= 0
            || deadline.to_string() != r.str_field("deadline_ns")?
        {
            return Err(invalid());
        }
        let o = r.get("order").ok_or_else(invalid)?;
        o.config_fields(
            "order",
            &[
                "venue",
                "product",
                "instrument",
                "side",
                "order_type",
                "quantity_kind",
                "quantity",
                "price",
                "fee_upper_bps",
                "time_in_force",
                "max_order",
                "reduce_only",
                "market_spec",
            ],
        )?;
        if o.str_field("venue")? != d.venue.as_str()
            || o.str_field("product")? != d.product.as_str()
            || !(0..=10000).contains(&o.int_field("fee_upper_bps")?)
        {
            return Err(invalid());
        }
        o.config_object("market_spec")?;
        Self::personal_action(o, None)?;
        Ok(deadline)
    }

    fn decode_personal(&self, row: &Json) -> Result<Record> {
        let request = row.get("terms").ok_or_else(invalid)?;
        let deadline = self.personal_deadline(request)?;
        let at = row.int_field("at_ns")?;
        let state = match row.str_field("request")? {
            "ADMITTED" if at < deadline => "ADMITTED",
            "REJECTED" if at < deadline => "REJECTED",
            "WAITING" if at < deadline => "WAITING",
            "WITHDRAWN" if at < deadline => "WITHDRAWN",
            "EXPIRED" if at >= deadline => "EXPIRED",
            _ => return Err(invalid()),
        };
        let rec = Record {
            request: request.clone(),
            approved: row
                .get("approved")
                .map(ApprovedOrderRef::from_json)
                .transpose()?,
            rejection: row.get("rejection").cloned(),
            digest: Digest::of_json(request),
            state,
            at,
            deadline,
            seq: row.uint_field("sequence")?,
            submitted: if row.get("submitted_ns").is_some() {
                Some((row.int_field("submitted_ns")?, row.uint_field("submitted_seq")?))
            } else { None },
        };
        if rec.submitted.is_some_and(|(t,n)| t < 0 || t > at || n == 0 || n >= rec.seq || matches!(state, "WAITING" | "ADMITTED")) {
            return Err(invalid());
        }
        if rec.approved.is_some() != (state == "ADMITTED")
            || rec.rejection.is_some() != (state == "REJECTED")
        {
            return Err(invalid());
        }
        if let Some(rej) = &rec.rejection {
            rej.str_field("code")?;
            rej.str_field("detail")?;
        }
        if at < 0 || rec.seq == 0 || rec.row() != *row {
            return Err(invalid());
        }
        if let Some(r) = &rec.approved {
            let request = &rec.request;
            let action =
                Self::personal_action(request.get("order").ok_or_else(invalid)?, Some(r.price))?;
            let Action::PlaceNative {
                venue,
                instrument,
                product,
                side,
                price,
                qty,
                native_order,
                total_pusd,
                reduce_only,
            } = action
            else {
                return Err(invalid());
            };
            // One-way admission can tighten an ordinary opposite-side order.
            // Replay proves it from the position before installation. A later
            // checkpoint must use the installed order, as fills can have closed it.
            let promoted = !reduce_only && r.perp_options.reduce_only
                && product == Product::Perpetual && !self.perp_hedge_mode
                && match self.order(&r.logical_order_id) {
                    Some(order) => order.reduce_only && order.strategy == r.strategy_instance
                        && order.product == product && order.instrument == instrument
                        && order.side == side && order.qty == Cash::from(qty),
                    None => self.perp_reduction_fits(&r.strategy_instance, &instrument, side, Cash::from(qty), None)?,
                };
            if venue != r.venue
                || instrument != r.instrument
                || product != r.product
                || side != r.side
                || price != r.price
                || qty != r.qty
                || Some(&native_order) != r.native_order.as_ref()
                || (reduce_only != r.perp_options.reduce_only && !promoted)
                || total_pusd != r.buy_budget.map(|b| b.total)
            {
                return Err(invalid());
            }
            if self.personal_order_id(&rec) != r.logical_order_id
                || rec.digest != r.logical_payload_digest
                || r.auth_generation != request.uint_field::<u64>("authorization_generation")?
                || r.domain != self.config.descriptor.risk_domain
                || r.mode != self.config.descriptor.mode
                || self
                    .personal_book
                    .as_ref()
                    .is_some_and(|owner| owner != &r.strategy_instance)
            {
                return Err(invalid());
            }
        }
        Ok(rec)
    }

    pub(super) fn personal_requests_json(&self) -> Json {
        Json::array(self.personal_requests.values().map(Record::row).collect())
    }

    pub(super) fn restore_personal_requests(&mut self, rows: &Json) -> Result<()> {
        let mut sequences = std::collections::BTreeMap::new();
        for row in rows.as_array().ok_or_else(invalid)? {
            let rec = self.decode_personal(row)?;
            let id = rec.request.str_field("request_id")?.to_owned();
            if let Some(r) = &rec.approved {
                self.personal_book = Some(r.strategy_instance.clone());
            }
            if rec.seq > self.seq
                || sequences.insert(rec.seq, id.clone()).is_some()
                || rec.request.uint_field::<u64>("authorization_generation")? > self.auth_generation
                || self.personal_requests.insert(id, rec).is_some()
            {
                return Err(invalid());
            }
        }
        for (id, record) in &self.personal_requests {
            if let Some(order) = record.approved.as_ref().and_then(|r| self.orders.get(&r.logical_order_id)) {
                self.personal_activity.remove(&(order.created_logical_ns, 0, Some(order.id)));
            }
            if self.personal_activity.insert(record.activity_key(), id.clone()).is_some() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn store_personal(&mut self, id: String, record: Record) {
        if let Some(old) = self.personal_requests.get(&id) {
            self.personal_activity.remove(&old.activity_key());
        }
        self.personal_activity.insert(record.activity_key(), id.clone());
        self.personal_requests.insert(id, record);
    }

    pub(super) fn index_strategy_order(&mut self, order: &OrderEntry) {
        if matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled) {
            self.personal_activity.insert((order.created_logical_ns, 0, Some(order.id)), String::new());
        }
    }

    pub fn account_activity_page(&self, cursor: Option<&str>, limit: usize)
        -> Result<(Vec<(i64, &str, Option<LogicalOrderId>)>, Option<String>)>
    {
        self.account_activity_matching(cursor, limit, |_, _| true)
    }

    /// Page the existing activity index without materializing unrelated orders.
    /// A sparse match can yield a short page with a continuation. Bound the
    /// work on the writer thread and resume after the last inspected key.
    pub fn account_activity_matching(&self, cursor: Option<&str>, limit: usize,
        mut include: impl FnMut(&str, Option<LogicalOrderId>) -> bool)
        -> Result<(Vec<(i64, &str, Option<LogicalOrderId>)>, Option<String>)>
    {
        use std::ops::Bound::{Excluded, Unbounded};
        let end = if let Some(cursor) = cursor {
            let key = if let Some(hex) = cursor.strip_prefix('o') {
                let id = LogicalOrderId(Digest::parse_hex(hex)?);
                (self.order(&id).ok_or_else(invalid)?.created_logical_ns, 0, Some(id))
            } else {
                let (time, seq) = cursor.split_once(':').ok_or_else(invalid)?;
                (time.parse().map_err(|_| invalid())?, seq.parse().map_err(|_| invalid())?, None)
            };
            if !self.personal_activity.contains_key(&key) { return Err(invalid()); }
            Excluded(key)
        } else { Unbounded };
        let mut entries = self.personal_activity.range((Unbounded, end)).rev();
        let mut page = Vec::new();
        let mut last = None;
        if limit == 0 { return Ok((page, None)); }
        for (&key, request) in entries.by_ref().take(limit.max(1024)) {
            last = Some(key);
            if include(request, key.2) {
                page.push((key.0, request.as_str(), key.2));
                if page.len() == limit { break; }
            }
        }
        let next = last.filter(|_| entries.next().is_some()).map(|(time, seq, order)| {
            order.map_or_else(|| format!("{time}:{seq}"), |id| format!("o{}", id.hex()))
        });
        Ok((page, next))
    }

    pub(super) fn replay_personal_request(&mut self, event: &DomainEvent) -> Result<()> {
        let mut row = event.payload.clone();
        if let Json::Object(fields) = &mut row { fields.remove("shared_sources"); }
        let rec = self.decode_personal(&row)?;
        if rec.approved.is_none() && event.payload.get("shared_sources").is_some() { return Err(invalid()); }
        let id = rec.request.str_field("request_id")?.to_owned();
        if self.empty_spot_prefix_active() { return Err(invalid()); }
        if event.strategy_instance.is_some()
            || event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.logical_time.timeline_id != self.timeline
            || event.logical_time.ticks_ns != rec.at
            || event.sequence != rec.seq
        {
            return Err(invalid());
        }
        match self.personal_requests.get(&id) {
            None if matches!(rec.state, "WAITING" | "EXPIRED")
                && !self.stopped
                && rec.request.uint_field::<u64>("authorization_generation")?
                    == self.auth_generation => {}
            Some(old)
                if old.state == "WAITING"
                    && rec.state != "WAITING"
                    && old.digest == rec.digest
                    && rec.submitted.is_none_or(|v| v == (old.at,old.seq))
                    && old.at <= rec.at => {}
            _ => return Err(invalid()),
        }
        if let Some(r) = &rec.approved {
            if self.stopped
                || r.auth_generation != self.auth_generation
                || r.economic_revision != self.financial_revision + 1
            {
                return Err(invalid());
            }
            let next = self.replay_client_batch(std::slice::from_ref(r), None)?;
            self.replay_draw(std::slice::from_ref(r), &event.payload)?;
            self.reserve_for_order_ref(r)?;
            self.pending_installs.insert(r.logical_order_id);
            self.replay_order_behavior(r, None)?;
            self.personal_book = Some(r.strategy_instance.clone());
            self.financial_revision += 1;
            self.next_client_ordinal = next;
        }
        self.store_personal(id, rec);
        Ok(())
    }

    fn record_personal(
        &mut self,
        rec: Record,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        if logical.timeline_id != self.timeline || rec.at < 0 || rec.seq > i64::MAX as u64 {
            return Err(invalid());
        }
        let status = rec.status();
        let id = rec.request.str_field("request_id")?.to_owned();
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::PersonalRequestChanged,
            rec.row(),
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.store_personal(id, rec);
        self.emit(event);
        Ok(status)
    }

    /// Read-side equivalent of recovery membership for one selected order.
    /// A legacy terminal can carry a hold even after its final fill is settled.
    pub fn order_liability_unresolved(&self, order: &OrderEntry) -> bool {
        !order.reserved_cash.is_zero()
            || !order.reserved_qty.is_zero()
            || !order.reserved_fee.is_zero()
            || self.order_obligation_open(order)
    }

    /// The original order can be terminal while a fill or hold needs settlement.
    pub fn order_liability(&self, order: &OrderEntry) -> &'static str {
        if !self.order_liability_unresolved(order) {
            // A terminal fill can consume more fees than were reserved.
            // The shortfall belongs to the book, not necessarily this order.
            match self.ledger.strategy(&order.strategy) {
                Some(book) if book.assets.has_settlement_due() => "BOOK_SETTLEMENT_DUE",
                Some(_) => "NONE",
                None => "UNKNOWN",
            }
        } else if order.state.is_terminal() {
            "SETTLEMENT_PENDING"
        } else if order.filled_qty.is_positive() {
            "PARTIAL_AND_RESERVED"
        } else {
            "RESERVED"
        }
    }

    pub fn personal_request(&self, id: &str) -> Option<Json> {
        let rec = self.personal_requests.get(id)?;
        let mut row = rec.status();
        if let Some(r) = &rec.approved {
            let order = self.order(&r.logical_order_id);
            let (state, write, liability, reason) = match order {
                None => (
                    "UNKNOWN",
                    "POSSIBLY_SENT",
                    "RESERVED",
                    Json::str("RECONCILIATION_PENDING"),
                ),
                Some(o) => {
                    let write = match o.state {
                        OrderState::ProvenNotSent => "PROVEN_NOT_SENT",
                        OrderState::Installed if !o.writer_started => "NOT_STARTED",
                        OrderState::Sent | OrderState::Unknown | OrderState::Installed => {
                            "POSSIBLY_SENT"
                        }
                        _ => "CONFIRMED",
                    };
                    let liability = self.order_liability(o);
                    (
                        o.state.as_str(),
                        write,
                        liability,
                        if o.state == OrderState::Unknown {
                            Json::str("RECONCILIATION_PENDING")
                        } else {
                            Json::Null
                        },
                    )
                }
            };
            row = row
                .set("admission", Json::str("ACCEPTED"))
                .set("order", Json::str(state))
                .set("order_id", Json::str(r.logical_order_id.hex()))
                .set("write", Json::str(write))
                .set("liability", Json::str(liability))
                .set("reason", reason);
        }
        Some(row)
    }

    /// Absolute deadline on this Core's logical timeline. Duplicates only query.
    pub fn submit_personal_request(
        &mut self,
        request: &Json,
        confirmation: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        let deadline = self.personal_deadline(request)?;
        let id = request.str_field("request_id")?;
        let digest = Digest::of_json(request);
        confirmation.config_fields("confirmation", &["request_id", "terms_sha256"])?;
        if confirmation.str_field("request_id")? != id
            || confirmation.str_field("terms_sha256")? != digest.hex()
        {
            return Err(invalid());
        }
        if self.archived_spot_request(id)? {
            return Err(EconError::DuplicateConflict { key: id.into() });
        }
        // Archive delivery can lag the first verified account observation.
        // Never let an early retry occupy a lost request's ID in that window.
        if self.empty_spot_prefix_active() {
            return Err(EconError::Conflict { what: "manual request during lost Spot prefix recovery" });
        }
        if let Some(old) = self.personal_requests.get(id) {
            if old.digest != digest {
                return Err(EconError::DuplicateConflict { key: id.into() });
            }
            return Ok(self.personal_request(id).unwrap());
        }
        self.personal_spot_buy_reserve(request)?;
        let generation = request.uint_field("authorization_generation")?;
        if generation != self.auth_generation {
            return Err(EconError::StaleGeneration {
                expected: self.auth_generation,
                observed: generation,
            });
        }
        if self.stopped {
            return Err(EconError::Conflict {
                what: "personal request intake stopped",
            });
        }
        let at = logical.ticks_ns;
        let rec = Record {
            request: request.clone(),
            digest,
            approved: None,
            rejection: None,
            deadline,
            at,
            submitted: None,
            seq: self.seq.checked_add(1).ok_or_else(invalid)?,
            state: if at >= deadline { "EXPIRED" } else { "WAITING" },
        };
        self.record_personal(rec, logical, mono)
    }

    fn close_personal(
        &mut self,
        id: &str,
        withdraw: bool,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        let mut rec = self
            .personal_requests
            .get(id)
            .ok_or(EconError::NotFound {
                what: "personal request",
            })?
            .clone();
        if rec.state != "WAITING" {
            return Ok(self.personal_request(id).unwrap());
        }
        if logical.ticks_ns < rec.at {
            return Err(invalid());
        }
        rec.submitted = Some((rec.at, rec.seq));
        rec.at = logical.ticks_ns;
        if rec.at >= rec.deadline {
            rec.state = "EXPIRED"
        } else if withdraw {
            rec.state = "WITHDRAWN"
        } else {
            return Ok(self.personal_request(id).unwrap());
        }
        rec.seq = self.seq.checked_add(1).ok_or_else(invalid)?;
        self.record_personal(rec, logical, mono)
    }

    pub fn withdraw_personal_request(
        &mut self,
        id: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        self.close_personal(id, true, logical, mono)
    }

    pub fn expire_personal_request(
        &mut self,
        id: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        self.close_personal(id, false, logical, mono)
    }
}
impl EconomicCore {
    pub fn validate_personal_terms(&self, r: &Json) -> Result<i64> {
        let deadline = self.personal_deadline(r)?;
        self.personal_spot_buy_reserve(r)?;
        Ok(deadline)
    }

    /// Principal, quote-denominated fee and total hold for a fixed BASE spot buy.
    /// Keep decoding historical records separate from admission of new tickets.
    pub fn personal_spot_buy_reserve(&self, request: &Json) -> Result<Option<(Cash, Cash, Cash)>> {
        let o = request.get("order").ok_or_else(invalid)?;
        if o.str_field("venue")? != "binance" || o.str_field("product")? != "SPOT"
            || o.str_field("side")? != "BUY" || o.str_field("quantity_kind")? != "BASE"
        {
            return Ok(None);
        }
        let principal = match o.str_field("order_type")? {
            "MARKET" => o.config_str("max_order")?.map(Cash::parse).transpose()?
                .filter(|amount| amount.is_positive() && amount.raw() < ACCOUNT_LIMIT_PLACEHOLDER_RAW)
                .ok_or(EconError::Unsupported("PERSONAL_PAYMENT_CAP_REQUIRED"))?,
            "LIMIT" => Price::parse(o.str_field("price")?)?.mul_qty_ceil(Qty::parse(o.str_field("quantity")?)?)?,
            _ => return Ok(None),
        };
        let instrument = InstrumentId::new(o.str_field("instrument")?)?;
        let rate = self.instrument_fee_bps(&instrument)?;
        let (fee, total) = self.spot_buy_hold(principal, rate)?;
        Ok(Some((principal, fee, total)))
    }

    pub fn personal_terms(&self, id: &str) -> Option<&Json> {
        Some(&self.personal_requests.get(id)?.request)
    }
    pub fn personal_terms_digest(&self, id: &str) -> Option<Digest> {
        Some(self.personal_requests.get(id)?.digest)
    }
    /// Borrow only keys and their last transition sequence. No terms, account
    /// snapshot, orders or trade history are materialized for pagination.
    pub fn personal_request_index(&self) -> impl ExactSizeIterator<Item = (&str, u64)> {
        self.personal_requests.iter().map(|(id, record)| (id.as_str(), record.seq))
    }

    pub fn personal_sequence(&self, id: &str) -> Option<u64> {
        Some(self.personal_requests.get(id)?.seq)
    }
    pub fn personal_order_sequence(&self, id: &str) -> Option<u64> {
        self.personal_order_ref(id)?;
        self.personal_sequence(id)?.checked_add(1)
    }
    pub fn personal_order_ref(&self, id: &str) -> Option<&ApprovedOrderRef> {
        self.personal_requests.get(id)?.approved.as_ref()
    }
    pub fn personal_waiting(&self) -> Vec<String> {
        self.personal_requests
            .iter()
            .filter(|(_, r)| r.state == "WAITING")
            .map(|(k, _)| k.clone())
            .collect()
    }

    // Read only. Admission still reserves atomically. After journal ACK the
    // same proof counts the installed order exactly once, not as a new request.
    pub fn personal_reduction_available(&self, owner: &StrategyId, terms: &Json, installed: Option<&OrderEntry>) -> Result<bool> {
        let Action::PlaceNative { product, instrument, venue, side, qty, reduce_only, .. } =
            Self::personal_action(terms.get("order").ok_or_else(invalid)?, None)? else { return Ok(false) };
        let amount = Cash::from(qty);
        if !amount.is_positive() || self.config.descriptor.product != product || self.config.descriptor.venue != venue
            || installed.is_some_and(|o| &o.strategy != owner || o.instrument != instrument
                || o.product != product || o.side != side || o.qty != amount || !o.filled_qty.is_zero()
                || o.venue != venue || o.state != OrderState::Installed || o.writer_started) {
            return Ok(false);
        }
        if product != Product::Perpetual {
            let Some(base) = self.instrument_base(&instrument) else { return Ok(false) };
            let Some(book) = self.ledger.strategy(owner) else { return Ok(false) };
            let balance = book.assets.balance(base);
            let amount = self.spot_sell_hold(amount)?;
            return Ok(side == Side::Sell && match installed {
                None => balance.free >= amount,
                Some(o) => o.reserved_qty >= amount && balance.reserved >= o.reserved_qty,
            });
        }
        // A preview needs explicit intent. After admission the installed
        // constraint is authoritative, including an automatic reduction.
        if !installed.map_or(reduce_only, |o| o.reduce_only) || self.perp_hedge_mode {
            return Ok(false);
        }
        self.perp_reduction_fits(owner, &instrument, side, amount, installed)
    }

    fn perp_reduction_fits(&self, owner: &StrategyId, instrument: &InstrumentId, side: Side,
        amount: Cash, installed: Option<&OrderEntry>) -> Result<bool> {
        let Some(position) = self.perp.position(owner, instrument) else { return Ok(false) };
        if !(position.qty.is_positive() && side == Side::Sell || position.qty.is_negative() && side == Side::Buy) {
            return Ok(false);
        }
        let mut claimed = amount;
        for order in self.orders.obligations().filter(|o| &o.strategy == owner && &o.instrument == instrument
            && o.side == side && installed.is_none_or(|current| o.id != current.id)) {
            if order.close_authority_ref.is_some() { return Ok(false); }
            claimed = claimed.checked_add(order.outstanding_qty()?)?;
        }
        Ok(claimed <= position.qty.abs()?)
    }

    /// Validate exactly the same native terms used for personal admission.
    pub fn personal_placement_dependency(
        &self,
        owner: &StrategyId,
        terms: &Json,
        missing: &std::collections::BTreeSet<String>,
    ) -> Result<Option<&'static str>> {
        let Action::PlaceNative { instrument, side, price, native_order, .. } =
            Self::personal_action(terms.get("order").ok_or_else(invalid)?, None)?
        else { return Err(invalid()) };
        Ok(self.placement_dependency(owner, &instrument, side, price, Some(&native_order), missing))
    }

    fn personal_action(o: &Json, reference: Option<Price>) -> Result<Action> {
        let venue = VenueId::new(o.str_field("venue")?)?;
        let product = Product::parse(o.str_field("product")?)?;
        let instrument = InstrumentId::new(o.str_field("instrument")?)?;
        let side = Side::parse(o.str_field("side")?)?;
        let quantity = Qty::parse(o.str_field("quantity")?)?;
        let kind = o.str_field("order_type")?;
        let unit = o.str_field("quantity_kind")?;
        let reduce_only = o.config_bool("reduce_only")?.unwrap_or(false);
        let price = o.config_str("price")?.map(Price::parse).transpose()?;
        let cap = o.config_str("max_order")?.map(Cash::parse).transpose()?;
        if !quantity.is_positive()
            || quantity.to_canonical() != o.str_field("quantity")?
            || price.is_some_and(|p| {
                !p.is_positive()
                    || Some(p.to_canonical().as_str()) != o.get("price").and_then(Json::as_str)
            })
            || cap.is_some_and(|p| !p.is_positive())
            || product != Product::Perpetual && o.get("reduce_only").is_some()
        {
            return Err(invalid());
        }
        let mut terms = crate::native_order::NativeOrder {
            order_type: kind.into(),
            time_in_force: o.config_str("time_in_force")?.map(str::to_owned),
            ..Default::default()
        };
        let budget = match (venue.as_str(), product) {
            ("polymarket", Product::PredictionClaim) => {
                let budget = side == Side::Buy && matches!(kind, "FAK" | "FOK");
                if !matches!(kind, "GTC" | "FAK" | "FOK")
                    || price.ok_or_else(invalid)?.raw() >= 100_000_000
                    || unit != if budget { "TOTAL_PUSD" } else { "SHARES" }
                {
                    return Err(invalid());
                }
                budget
            }
            ("binance", Product::Spot | Product::Perpetual) => {
                if unit != "BASE"
                    || !matches!(kind, "LIMIT" | "MARKET")
                    || (kind == "LIMIT") != price.is_some()
                    || (kind == "LIMIT") != terms.time_in_force.is_some()
                    || (kind == "MARKET" && cap.is_none())
                {
                    return Err(invalid());
                }
                if product == Product::Spot && side == Side::Buy && kind == "MARKET" {
                    terms.quote_notional_limit = cap;
                }
                false
            }
            _ => return Err(invalid()),
        };
        terms.validate(&venue, product, side, budget, reduce_only)?;
        Ok(Action::PlaceNative {
            venue,
            instrument,
            product,
            side,
            price: price.or(reference).unwrap_or(Price::ZERO),
            qty: if budget { Qty::ZERO } else { quantity },
            total_pusd: budget.then_some(Cash::from(quantity)),
            reduce_only,
            native_order: terms,
        })
    }

    pub(super) fn personal_order_id(&self, rec: &Record) -> LogicalOrderId {
        self.personal_order_id_for(rec.digest)
    }

    pub(super) fn personal_order_id_for(&self, digest: Digest) -> LogicalOrderId {
        LogicalOrderId(Digest::of_json(
            &Json::object()
                .set("schema", Json::str("personal-order/1"))
                .set(
                    "domain",
                    Json::str(self.config.descriptor.risk_domain.as_str()),
                )
                .set("digest", Json::str(digest.hex())),
        ))
    }

    pub(super) fn verify_personal_install(
        &self,
        id: &str,
        o: &OrderEntry,
        event: &DomainEvent,
    ) -> Result<()> {
        let r = self.personal_order_ref(id).ok_or_else(invalid)?;
        if !self.pending_installs.contains(&o.id)
            || self.personal_order_sequence(id) != Some(event.sequence)
            || r.client_order_id != o.client_order_id
            || r.native_order != o.native_order
            || r.buy_budget != o.buy_budget
            || r.perp_estimate != o.perp_estimate
            || r.side != o.side
            || r.instrument != o.instrument
            || r.price != o.price
            || Cash::from(r.qty) != o.qty
            || r.reserved_cash != o.reserved_cash
            || Cash::from(r.reserved_qty) != o.reserved_qty
            || r.reserved_fee != o.reserved_fee
            || r.perp_options.reduce_only != o.reduce_only
            || r.perp_options.close_only != o.close_only
            || r.deadline_mono_ns != o.deadline_mono_ns
            || r.auth_generation != o.auth_generation
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn accept_personal(
        &mut self,
        old: &Record,
        r: &ApprovedOrderRef,
        funding: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        let mut rec = old.clone();
        rec.state = "ADMITTED";
        rec.at = logical.ticks_ns;
        rec.seq = self.seq;
        rec.approved = Some(r.clone());
        self.personal_book = Some(r.strategy_instance.clone());
        let mut row = rec.row();
        if let Some(sources) = funding.get("shared_sources") {
            row = row.set("shared_sources", sources.clone());
        }
        let event = self.issue_event(
            DomainEventType::PersonalRequestChanged,
            row,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.store_personal(rec.request.str_field("request_id").unwrap().to_owned(), rec);
        self.emit(event);
    }

    pub(super) fn reject_personal(
        &mut self,
        old: &Record,
        code: &str,
        detail: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        let mut rec = old.clone();
        rec.state = "REJECTED";
        rec.submitted = Some((rec.at, rec.seq));
        rec.at = logical.ticks_ns;
        rec.seq = self.next_sequence();
        rec.rejection = Some(
            Json::object()
                .set("code", Json::str(code))
                .set("detail", Json::str(detail)),
        );
        let event = self.issue_event(
            DomainEventType::PersonalRequestChanged,
            rec.row(),
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.store_personal(rec.request.str_field("request_id").unwrap().to_owned(), rec);
        self.emit(event);
    }

    pub fn reject_personal_request(
        &mut self,
        id: &str,
        reason: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        if reason.is_empty()
            || reason.len() > 96
            || !reason
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(invalid());
        }
        let status = self.expire_personal_request(id, logical, mono)?;
        let rec = self.personal_requests.get(id).unwrap().clone();
        if rec.state != "WAITING" {
            return Ok(status);
        }
        if logical.timeline_id != self.timeline {
            return Err(invalid());
        }
        self.reject_personal(&rec, reason, reason, logical, mono);
        Ok(self.personal_request(id).unwrap())
    }

    /// Only the authenticated single writer supplies the account's funded
    /// personal allocation and any required market reference. A returned
    /// reference is new dispatch eligibility, conditional on a durable batch ACK.
    #[allow(clippy::too_many_arguments)]
    pub fn admit_personal_request(
        &mut self,
        id: &str,
        book: &StrategyId,
        policy_version: u64,
        reference: Price,
        books: &std::collections::BTreeMap<InstrumentId, crate::event::MarketCut>,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Option<ApprovedOrderRef>> {
        if logical.timeline_id != self.timeline {
            return Err(invalid());
        }
        self.expire_personal_request(id, logical, mono)?;
        let rec = self.personal_requests.get(id).unwrap().clone();
        if rec.state != "WAITING" {
            return Ok(None);
        }
        let o = rec.request.get("order").ok_or_else(invalid)?;
        let independent = self.personal_limit_independent(o)?;
        let market_price = reference.is_positive().then_some(reference);
        let action = Self::personal_action(o, market_price)?;
        if self.personal_spot_buy_reserve(&rec.request).is_err() {
            let code = "PERSONAL_PAYMENT_CAP_REQUIRED";
            self.reject_personal(&rec, code, code, logical, mono);
            return Ok(None);
        }
        let instrument = InstrumentId::new(o.str_field("instrument")?)?;
        let fee = self.instrument_fee_bps(&instrument)?.0;
        let reason = if self.stopped {
            Some("STOP_EFFECTIVE")
        } else if rec.request.uint_field::<u64>("authorization_generation")? != self.auth_generation
        {
            Some("STALE_AUTH_GENERATION")
        } else if policy_version != rec.request.uint_field::<u64>("policy_version")? {
            Some("POLICY_VERSION_CHANGED")
        } else if market_price.is_none() && !independent {
            Some("MARKET_REFERENCE_REQUIRED")
        } else if self
            .personal_book
            .as_ref()
            .is_some_and(|owner| owner != book)
            || self.ledger.strategy(book).is_none()
            || self.capital.allocation_for_strategy(book).is_some()
            || self.capital.contract(book).is_some()
            || self.strategy_identity_conflicted(book)
            || (self.personal_book.is_none()
                && self
                    .decisions
                    .values()
                    .any(|d| d.strategy.as_ref() == Some(book)))
        {
            Some("PERSONAL_BOOK_UNAVAILABLE")
        } else if fee > o.int_field("fee_upper_bps")? {
            let detail = format!(
                "fee_upper_bps limit={} observed={}",
                o.int_field("fee_upper_bps")?,
                fee
            );
            self.reject_personal(&rec, "FEE_LIMIT", &detail, logical, mono);
            return Ok(None);
        } else {
            None
        };
        if let Some(code) = reason {
            self.reject_personal(&rec, code, code, logical, mono);
            return Ok(None);
        }
        let expires = books.get(&instrument).filter(|_| !independent).map_or(rec.deadline, |book| {
            rec.deadline.min(book.cut_ref.original_deadline_ns)
        });
        // A journal ACK does not restart an immediate order's send window.
        let expires = if Self::personal_wait_allowed(&rec.request) {
            expires
        } else {
            expires.min(rec.at.saturating_add(self.config.order_deadline_ns))
        };
        let remaining = expires.saturating_sub(logical.ticks_ns).min(self.config.order_deadline_ns);
        if remaining <= 0 {
            let code = "SEND_WINDOW_EXPIRED";
            self.reject_personal(&rec, code, code, logical, mono);
            return Ok(None);
        }
        let deadline = mono.ticks_ns.checked_add(remaining).ok_or_else(invalid)?;
        let result = self.admit_economic(
            None,
            Some(&rec),
            book,
            &[action],
            self.auth_generation,
            None,
            logical,
            mono,
            |_| market_price,
            &[],
            Some(deadline),
            books,
        )?;
        match result {
            EconomicAdmission::Personal(order) => Ok(order),
            EconomicAdmission::Strategy(_) => unreachable!("personal origin"),
        }
    }
}
