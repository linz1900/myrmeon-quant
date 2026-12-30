//! Versioned pending quote fees for a local simulated PAPER buy.
//! A terminal execution settles gross inventory. Its original report stays
//! immutable, even when a later, independently identified charge is zero.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[path = "paper_quote_fee/local.rs"]
mod local;
#[path = "paper_quote_fee/managed.rs"]
mod managed;
pub(super) use local::REVERSED;

pub(super) const STATE: &str = "myrmeon-core-paper-quote-fees/1";
pub(super) const POSTED: &str = "PAPER_QUOTE_FEE_REPORTED_V1";
pub(super) const HOLD: &str = "pending_quote_fee_v1";

fn invalid() -> EconError {
    EconError::Conflict {
        what: "inconsistent PAPER quote fee evidence",
    }
}

#[derive(Clone, Debug)]
struct Charge {
    id: String,
    fee: Cash,
    at_ns: i64,
}

#[derive(Clone, Debug)]
pub(super) struct Entry {
    key: Digest,
    order: LogicalOrderId,
    owner: StrategyId,
    original: VenueReport,
    pub(super) held: Cash,
    fill_sequence: u64,
    terminal: Option<Box<DomainEvent>>,
    charge: Option<Charge>,
    reversal: Option<Json>,
}

impl Entry {
    pub(super) fn anchor(&self) -> Json {
        let r = &self.original;
        Json::object()
            .set("schema", Json::str("myrmeon-paper-quote-hold/1"))
            .set("venue", Json::str(r.venue.as_str()))
            .set("account", Json::str(r.account.as_str()))
            .set("instrument", Json::str(r.instrument.as_str()))
            .set("client_order_id", Json::str(&r.client_order_id))
            .set("venue_order_id", Json::str(&r.venue_order_id))
            .set(
                "native_trade_id",
                Json::str(r.native_trade_id.as_ref().expect("verified trade")),
            )
            .set("fill_ref", Json::str(self.key.hex()))
            .set("report_digest", Json::str(r.report_digest().hex()))
            .set("fill_sequence", Json::int(self.fill_sequence as i64))
            .set("logical_order_id", Json::str(self.order.hex()))
            .set("strategy", Json::str(self.owner.as_str()))
            .set("asset", Json::str(r.fee_asset.as_str()))
            .set("reserved", Json::str(self.held.to_canonical()))
    }

    fn fact(&self, c: &Charge) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-paper-first-quote-fee/1"))
            .set("hold", self.anchor())
            .set("fact_id", Json::str(&c.id))
            .set("fee", Json::str(c.fee.to_canonical()))
            .set("at_ns", Json::int(c.at_ns))
    }

    fn decode(&self, row: &Json) -> Result<Charge> {
        let c = Charge {
            id: row.str_field("fact_id")?.into(),
            fee: Cash::parse(row.str_field("fee")?)?,
            at_ns: row.int_field("at_ns")?,
        };
        if c.id.len() > 128
            || c.id.is_empty()
            || !c.id.bytes().all(|b| b.is_ascii_graphic())
            || c.fee.is_negative()
            || c.at_ns < self.original.time.ticks_ns
            || self.fact(&c) != *row
        {
            return Err(invalid());
        }
        Ok(c)
    }

    fn effect(&self, c: &Charge) -> Result<Json> {
        Ok(Json::object()
            .set("disposition", Json::str(POSTED))
            .set("fact", self.fact(c))
            .set("consumed", Json::str(c.fee.to_canonical()))
            .set(
                "released",
                Json::str(self.held.checked_sub(c.fee)?.to_canonical()),
            ))
    }

    fn paid(&self) -> Cash {
        if self.reversal.is_some() {
            Cash::ZERO
        } else {
            self.charge.as_ref().map_or(Cash::ZERO, |c| c.fee)
        }
    }

    fn json(&self) -> Json {
        let body = Json::object()
            .set("hold", self.anchor())
            .set("original", self.original.to_json())
            .set(
                "terminal",
                self.terminal.as_ref().map_or(Json::Null, |t| t.to_json()),
            )
            .set(
                "fact",
                self.charge.as_ref().map_or(Json::Null, |c| self.fact(c)),
            );
        match &self.reversal {
            Some(row) => body.set("reversal", row.clone()),
            None => body,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Book {
    entries: BTreeMap<Digest, Entry>,
    pending: BTreeMap<LogicalOrderId, Digest>,
    facts: BTreeSet<String>,
}

impl Book {
    pub(super) fn pending_orders(&self) -> impl Iterator<Item = LogicalOrderId> + '_ {
        self.pending.keys().copied()
    }

    pub(super) fn pending(&self) -> impl Iterator<Item = (&StrategyId, Cash)> {
        self.pending.values().map(|key| {
            let entry = &self.entries[key];
            (&entry.owner, entry.held)
        })
    }

    pub(super) fn unresolved(&self) -> bool {
        !self.pending.is_empty()
    }
    pub(super) fn tracks(&self, key: &Digest) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) fn insert(&mut self, entry: Entry) {
        if let Some(c) = &entry.charge {
            self.facts.insert(c.id.clone());
            if let Some(row) = &entry.reversal {
                self.facts
                    .insert(row.str_field("fact_id").expect("verified reversal").into());
            }
        } else {
            self.pending.insert(entry.order, entry.key);
        }
        self.entries.insert(entry.key, entry);
    }

    pub(super) fn state(&self, body: Json, legacy: &str) -> Json {
        if self.entries.is_empty() {
            return body.set("schema", Json::str(legacy));
        }
        body.set("schema", Json::str(STATE))
            .set("base_schema", Json::str(legacy))
            .set(
                "paper_quote_fees",
                Json::array(self.entries.values().map(Entry::json).collect()),
            )
    }
}

impl EconomicCore {
    pub fn paper_quote_fee_pending(&self, owner: &StrategyId) -> bool {
        self.paper_fees.pending().any(|(id, _)| id == owner)
    }

    /// Separate quote reserve and posted charge for this exact original fill.
    /// Neither is part of the terminal order reserve or the immutable fill fee.
    pub fn separate_quote_fee(&self, order: LogicalOrderId, key: Digest) -> (Cash, Cash) {
        match self
            .paper_fees
            .entries
            .get(&key)
            .filter(|e| e.order == order)
        {
            Some(entry) => match &entry.charge {
                Some(_) => (Cash::ZERO, entry.paid()),
                None => (entry.held, Cash::ZERO),
            },
            None => (Cash::ZERO, Cash::ZERO),
        }
    }

    pub(super) fn effective_fill_fee(
        &self,
        order: &OrderEntry,
        fill: &crate::oms::FillRecord,
    ) -> Cash {
        if !fill.fee.is_zero() || self.paper_fees.entries.is_empty() || order.side != Side::Buy {
            return fill.fee;
        }
        let key = crate::ids::NativeFillKey {
            venue: order.venue.clone(),
            account: self.config.descriptor.account.clone(),
            instrument: order.instrument.clone(),
            native_trade_id: fill.native_trade_id.clone(),
        }
        .digest();
        self.paper_fees
            .entries
            .get(&key)
            .filter(|e| e.order == order.id)
            .map_or(fill.fee, Entry::paid)
    }

    /// Only the explicit versioned hold can request this path. No legacy
    /// report content (including a fee of zero) selects it on its own.
    pub(super) fn prepare_quote_hold(&self, order: &OrderEntry, r: &VenueReport) -> Result<Entry> {
        let key = Self::fill_key(r)?;
        self.validate_report_scope(r)?;
        let desc = &self.config.descriptor;
        let split = r.provenance == Self::SPLIT_BUY_GROSS;
        if !(cfg!(any(test, feature = "paper-fee-fixtures")) || self.local_quote_profile() || split)
            || split && (order.fills.is_empty() || order.native_order.is_some()
                || r.claim_position.is_some() || r.time.ticks_ns <= 0)
            || self.local_quote_profile() && r.provenance != "sim-venue"
            || desc.mode != Mode::Paper
            || desc.product != Product::Spot
            || desc.spot_fees != SpotFeePolicy::Quote
            || !self.ordinary_simulated_spot(order)
            || order.side != Side::Buy
            || r.kind != VenueReportKind::Filled
            || r.gross_quote.is_none()
            || r.fee_asset != self.config.quote
            || !r.fee.is_zero()
            || r.time.timeline_id != self.timeline
            || r.time.ticks_ns < 0
            || r.venue != order.venue
            || r.instrument != order.instrument
            || r.client_order_id != order.client_order_id.as_str()
            || r.venue_order_id.is_empty()
            || order.venue_order_id.as_deref() != Some(r.venue_order_id.as_str())
            || order.filled_qty.checked_add(Cash::from(r.qty))? != order.qty
            || self.paper_fees.tracks(&key)
            || self.paper_fees.pending.contains_key(&order.id)
        {
            return Err(invalid());
        }
        let base = self.instrument_base(&r.instrument).ok_or_else(invalid)?;
        let held = crate::simulation::verify_spot_amounts(order, r, &self.config, base)?;
        if split && !held.is_positive() {
            return Err(invalid());
        }
        let fill_sequence = self
            .seq
            .checked_add(1)
            .filter(|s| *s <= i64::MAX as u64)
            .ok_or_else(invalid)?;
        Ok(Entry {
            key,
            order: order.id,
            owner: order.strategy.clone(),
            original: r.clone(),
            held,
            fill_sequence,
            terminal: None,
            charge: None,
            reversal: None,
        })
    }

    pub(super) fn restore_quote_fees(&mut self, rows: &Json) -> Result<()> {
        let rows = rows
            .as_array()
            .filter(|r| !r.is_empty())
            .ok_or_else(invalid)?;
        let mut sequences = BTreeSet::new();
        for row in rows {
            let r = VenueReport::from_json(row.get("original").ok_or_else(invalid)?)?;
            let key = Self::fill_key(&r)?;
            let id = self.fill_index.get(&key).ok_or_else(invalid)?;
            let mut before = self.orders.get(id).ok_or_else(invalid)?.clone();
            let last = before.fills.pop().ok_or_else(invalid)?;
            let qty = Cash::from(r.qty);
            if before.state != OrderState::Filled
                || !before.terminal_fills_complete()
                || last.qty != qty
                || last.price != r.price
                || last.fee != r.fee
                || last.fee_asset != r.fee_asset
                || last.gross_quote != r.gross_quote
                || last.venue_order_id != r.venue_order_id
                || last.at_ns != r.time.ticks_ns
                || last.claim_position != r.claim_position
                || Some(&last.native_trade_id) != r.native_trade_id.as_ref()
                || last.fill_digest != r.report_digest()
                || last.source_report_digest != r.report_digest()
                || !self.installed_reports.contains(&last.source_report_digest)
            {
                return Err(invalid());
            }
            before.filled_qty = before.filled_qty.checked_sub(qty)?;
            let mut entry = self.prepare_quote_hold(&before, &r)?;
            entry.fill_sequence = row
                .get("hold")
                .ok_or_else(invalid)?
                .uint_field("fill_sequence")?;
            if entry.fill_sequence == 0
                || entry.fill_sequence > self.seq
                || !sequences.insert(entry.fill_sequence)
            {
                return Err(invalid());
            }
            if let Some(value) = row.get("terminal").filter(|v| **v != Json::Null) {
                let event = DomainEvent::from_json(value)?;
                if !sequences.insert(event.sequence)
                    || event.sequence > self.seq
                    || event.financial_revision > self.financial_revision
                {
                    return Err(invalid());
                }
                self.verify_fee_terminal(&entry, self.orders.get(id).ok_or_else(invalid)?, &event)?;
                entry.terminal = Some(Box::new(event));
            }
            if let Some(fact) = row.get("fact").filter(|v| **v != Json::Null) {
                let c = entry.decode(fact)?;
                if c.fee > entry.held
                    || self.local_quote_profile() && c.fee != entry.held
                    || !entry.valid_split_charge(&c)
                    || entry
                        .terminal
                        .as_ref()
                        .is_none_or(|t| t.sequence >= self.seq)
                    || self.paper_fees.facts.contains(&c.id)
                {
                    return Err(invalid());
                }
                entry.charge = Some(c);
            }
            if let Some(reversal) = row.get("reversal") {
                if !self.local_quote_profile()
                    || self
                        .paper_fees
                        .facts
                        .contains(reversal.str_field("fact_id")?)
                {
                    return Err(invalid());
                }
                entry.verify_reversal(reversal)?;
                entry.reversal = Some(reversal.clone());
            }
            if entry.json() != *row {
                return Err(invalid());
            }
            self.paper_fees.insert(entry);
        }
        Ok(())
    }

    fn verify_fee_terminal(
        &self,
        e: &Entry,
        order: &OrderEntry,
        event: &DomainEvent,
    ) -> Result<()> {
        if event.event_type != DomainEventType::OrderTerminal
            || event.order_ref != Some(e.order)
            || event.sequence <= e.fill_sequence
            || event.fill_ref.is_some()
            || event.event_id != event.compute_event_id()
            || event.payload_digest != Digest::of_json(&event.payload)
            || event.domain_id != self.config.descriptor.risk_domain
            || event.logical_run != self.config.logical_run
            || event.strategy_instance.as_ref() != Some(&e.owner)
            || event.attempt_ref != order.attempt_id
            || event.logical_time.timeline_id != self.timeline
            || event.logical_time.ticks_ns < e.original.time.ticks_ns
            || !order.reserved_cash.is_zero()
            || order.state != OrderState::Filled
            || event.payload != self.terminal_event_payload(order, order.released, &e.original)
        {
            return Err(invalid());
        }
        Ok(())
    }

    // The execution can be a durable cut before its terminal. Another
    // order's event advancing the head is never evidence of this terminal.
    pub(super) fn note_quote_terminal(
        &mut self,
        order: &OrderEntry,
        event: &DomainEvent,
    ) -> Result<()> {
        let Some(key) = self.paper_fees.pending.get(&order.id).copied() else {
            return Ok(());
        };
        let e = &self.paper_fees.entries[&key];
        if e.terminal.is_some() {
            return Err(invalid());
        }
        self.verify_fee_terminal(e, order, event)?;
        self.paper_fees
            .entries
            .get_mut(&key)
            .expect("checked hold")
            .terminal = Some(Box::new(event.clone()));
        Ok(())
    }

    pub(super) fn validate_quote_book(&self) -> Result<()> {
        if self.paper_fees.entries.is_empty() {
            return Ok(());
        }
        let mut totals: BTreeMap<&StrategyId, Cash> = self
            .paper_fees
            .entries
            .values()
            .map(|entry| (&entry.owner, Cash::ZERO))
            .collect();
        for order in self.orders.values() {
            if let Some(sum) = totals.get_mut(&order.strategy) {
                *sum = sum.checked_add(order.fees)?;
            }
        }
        for (owner, total) in totals {
            if self.ledger.strategy(owner).ok_or_else(invalid)?.fees_paid != total {
                return Err(invalid());
            }
        }
        self.validate_quote_lots()
    }

    fn validate_quote_lots(&self) -> Result<()> {
        for e in self.paper_fees.entries.values() {
            let book = self.ledger.strategy(&e.owner).ok_or_else(invalid)?;
            let mut lots = book.lots.iter().filter(|lot| lot.fill_ref == Some(e.key));
            let original_qty = Cash::from(e.original.qty);
            if e.charge.is_none() {
                let lot = lots.next().ok_or_else(invalid)?;
                if lots.next().is_some()
                    || lot.qty != original_qty
                    || lot.delivered != original_qty
                    || lot.asset
                        != *self
                            .instrument_base(&e.original.instrument)
                            .ok_or_else(invalid)?
                    || lot.cost != e.original.gross_quote.ok_or_else(invalid)?
                    || !lot.entry_fee.is_zero()
                {
                    return Err(invalid());
                }
            } else if !self.capital.transfer_flows.contains_key(&e.owner) {
                for lot in lots {
                    if lot.delivered != original_qty || lot.entry_fee != e.paid() {
                        return Err(invalid());
                    }
                }
            }
        }
        Ok(())
    }

    fn fee_target(&self, fact: &Json) -> Result<(&Entry, Charge)> {
        let key = Digest::parse_hex(
            fact.get("hold")
                .ok_or_else(invalid)?
                .str_field("fill_ref")?,
        )?;
        let e = self.paper_fees.entries.get(&key).ok_or_else(invalid)?;
        let c = e.decode(fact)?;
        Ok((e, c))
    }

    fn post_first_fee(&mut self, fact: &Json, event: &DomainEvent) -> Result<()> {
        let (e, c) = self.fee_target(fact)?;
        let id = e.order;
        let key = e.key;
        let owner = e.owner.clone();
        let held = e.held;
        let asset = self.config.quote.clone();
        let order = self.orders.get(&id).ok_or_else(invalid)?;
        if c.fee > held
            || self.local_quote_profile() && c.fee != held
            || !e.valid_split_charge(&c)
            || e.terminal
                .as_ref()
                .is_none_or(|t| t.sequence >= event.sequence)
            || self.account_observations.disputed_fill(key)
            || e.charge.is_some()
            || self.paper_fees.facts.contains(&c.id)
            || event.order_ref != Some(id)
            || event.fill_ref != Some(key)
            || event.attempt_ref != order.attempt_id
            || event.strategy_instance.as_ref() != Some(&owner)
            || event.payload != e.effect(&c)?
            || event.logical_time.timeline_id != self.timeline
            || event.logical_time.ticks_ns < c.at_ns
            || !order.reserved_cash.is_zero()
            || self.fill_index.get(&key) != Some(&id)
            || self.paper_fees.pending.get(&id) != Some(&key)
        {
            return Err(invalid());
        }
        self.validate_quote_lots()?;
        let order_fees = order.fees.checked_add(c.fee)?;
        let book = self.ledger.strategy_mut(&owner)?;
        let total = book.fees_paid.checked_add(c.fee)?;
        let index = book
            .lots
            .iter()
            .position(|lot| lot.fill_ref == Some(key))
            .ok_or_else(invalid)?;
        let mut assets = book.assets.clone();
        assets.consume_reserved(&asset, c.fee)?;
        assets.release(&asset, held.checked_sub(c.fee)?)?;
        book.assets = assets;
        book.fees_paid = total;
        book.lots[index].entry_fee = c.fee;
        self.orders.get_mut(&id).expect("checked order").fees = order_fees;
        self.paper_fees.facts.insert(c.id.clone());
        self.paper_fees
            .entries
            .get_mut(&key)
            .expect("checked hold")
            .charge = Some(c);
        self.paper_fees.pending.remove(&id);
        Ok(())
    }

    // A recorded wallet may corroborate a debit, never introduce one.
    pub(super) fn verify_recorded_paper_fees(&self, witness: &Json) -> Result<()> {
        let rows = witness
            .get("paper_first_fees")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?;
        if rows.is_empty() || witness.get("settlements") != Some(&Json::array(Vec::new())) {
            return Err(invalid());
        }
        let cutoff = witness.int_field("cutoff_ns")?;
        let mut seen = BTreeSet::new();
        for row in rows {
            let (entry, charge) = self.fee_target(row)?;
            if entry
                .charge
                .as_ref()
                .is_none_or(|old| entry.fact(old) != *row)
                || charge.at_ns > cutoff
            {
                return Err(invalid());
            }
            seen.insert(entry.key);
        }
        if seen.len() != self.paper_fees.entries.len() {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn replay_quote_fee(&mut self, event: &DomainEvent) -> Result<()> {
        let fact = event.payload.get("fact").ok_or_else(invalid)?;
        self.post_first_fee(fact, event)?;
        self.financial_revision += 1;
        Ok(())
    }
}

impl EconomicCore {
    #[cfg(any(test, feature = "paper-fee-fixtures"))]
    /// A controlled adapter must explicitly select an unreported fee on the
    /// closing execution. A legacy report is never promoted to a pending fee.
    pub fn apply_paper_buy_awaiting_fee(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        self.stage_paper_quote_fill(report, logical, mono)
    }

    fn stage_paper_quote_fill(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        let key = Self::fill_key(report)?;
        if let Some(entry) = self.paper_fees.entries.get(&key) {
            return if entry.original == *report {
                Ok(entry.anchor())
            } else {
                Err(invalid())
            };
        }
        if self.fill_index.contains_key(&key)
            || self.report_already_installed(&report.report_digest())
            || self.pending_fills.contains_key(&key)
            || self.account_observations.unclaimed.contains_key(&key)
            || self.account_observations.disputed_fill(key)
            || logical.timeline_id != self.timeline
            || logical.ticks_ns < report.time.ticks_ns
        {
            return Err(invalid());
        }
        let id = *self
            .client_index
            .get(&report.client_order_id)
            .ok_or_else(invalid)?;
        let native = self.venue_order_key(&report.instrument, &report.venue_order_id);
        if self.venue_index.get(&native) != Some(&id) {
            return Err(invalid());
        }
        // The private, infrequent route stages the normal fill and its
        // terminal together. Failure cannot publish a legacy pending report.
        let mut candidate = self.clone();
        let mut order = candidate.orders.remove(&id).ok_or_else(invalid)?;
        candidate.apply_report_inner(&mut order, report, logical, mono, true)?;
        candidate.orders.insert(id, order);
        candidate.update_local_position_claims(id);
        let entry = candidate.paper_fees.entries.get(&key).ok_or_else(invalid)?;
        if entry
            .terminal
            .as_ref()
            .is_none_or(|e| e.sequence != candidate.seq)
        {
            return Err(invalid());
        }
        let anchor = entry.anchor();
        candidate.check_integrity_state()?;
        *self = candidate;
        Ok(anchor)
    }

    #[cfg(any(test, feature = "paper-fee-fixtures"))]
    /// Verify the whole native fee history and the post-charge wallet before
    /// publishing any first debit. A failure vetoes the enclosing recovery.
    /// This fixture statement contains only first charges, no transfers or funding.
    pub fn reconcile_paper_first_fees(
        &mut self,
        page: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<usize> {
        self.reconcile_quote_page(page, logical, mono)
    }

    fn reconcile_quote_page(
        &mut self,
        page: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<usize> {
        if self.paper_fees.entries.is_empty()
            || page.str_field("schema")? != "myrmeon-paper-first-fees/1"
            || page.as_object().is_none_or(|obj| obj.len() != 3)
            || logical.timeline_id != self.timeline
        {
            return Err(invalid());
        }
        let statement = page.get("statement").ok_or_else(invalid)?;
        let cutoff = statement.int_field("cutoff_ns")?;
        let descriptor = &self.config.descriptor;
        if statement.str_field("schema")? != "myrmeon-account-witness/1"
            || statement.str_field("risk_domain")? != descriptor.risk_domain.as_str()
            || statement.str_field("account")? != descriptor.account.as_str()
            || statement.str_field("venue")? != descriptor.venue.as_str()
            || statement.str_field("product")? != "SPOT"
            || statement.get("settlements") != Some(&Json::array(Vec::new()))
            || statement.get("positions") != Some(&Json::array(Vec::new()))
            || cutoff > logical.ticks_ns
            || cutoff < 0
        {
            return Err(invalid());
        }
        let rows = page
            .get("fees")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?;
        let mut seen = BTreeMap::new();
        let mut ids = BTreeSet::new();
        let mut ordered = Vec::new();
        for row in rows {
            let (entry, charge) = self.fee_target(row)?;
            if entry.terminal.is_none() || charge.at_ns > cutoff {
                return Err(invalid());
            }
            if let Some(old) = &entry.charge {
                let original = entry.fact(old);
                if *row != original {
                    self.record_fill_conflict(
                        entry.key,
                        Some(entry.order),
                        original,
                        row.clone(),
                        logical,
                        mono,
                    );
                    return Err(invalid());
                }
            }
            if let Some(prior) = seen.insert(entry.key, row) {
                if prior != row {
                    return Err(invalid());
                }
                continue;
            }
            if !ids.insert(charge.id) {
                return Err(invalid());
            }
            ordered.push(row);
        }
        if seen.len() != self.paper_fees.entries.len() {
            return Err(invalid());
        }
        let mut candidate = self.clone();
        let mut count = 0;
        for row in ordered {
            count += usize::from(candidate.apply_paper_first_quote_fee(row, logical, mono)?);
        }
        if let Some(recorded) = statement.get("paper_first_fees") {
            if Some(recorded) != page.get("fees") {
                return Err(invalid());
            }
            candidate.verify_recorded_paper_fees(statement)?;
        }
        if !candidate
            .reconcile_wallet(statement, logical, mono)?
            .is_empty()
            || candidate.has_unresolved_settlement()
        {
            return Err(invalid());
        }
        *self = candidate;
        Ok(count)
    }

    /// A duplicate of the same original statement has no economic event.
    /// A different first charge is a durable conflict, never a correction.
    /// Persist any conflict observation before returning the recovery error.
    pub(super) fn apply_paper_first_quote_fee(
        &mut self,
        fact: &Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        let (entry, charge) = self.fee_target(fact)?;
        if let Some(old) = &entry.charge {
            let original = entry.fact(old);
            if original == *fact {
                return Ok(false);
            }
            if logical.timeline_id == self.timeline && logical.ticks_ns >= charge.at_ns {
                self.record_fill_conflict(
                    entry.key,
                    Some(entry.order),
                    original,
                    fact.clone(),
                    logical,
                    mono,
                );
            }
            return Err(invalid());
        }
        if entry.terminal.is_none() {
            return Err(invalid());
        }
        let order = self.orders.get(&entry.order).ok_or_else(invalid)?;
        let mut candidate = self.clone();
        candidate.financial_revision =
            self.financial_revision.checked_add(1).ok_or_else(invalid)?;
        candidate.next_sequence();
        let event = candidate.issue_event(
            DomainEventType::RecoveryObserved,
            entry.effect(&charge)?,
            Some(order.id),
            order.attempt_id,
            Some(entry.key),
            Some(entry.owner.clone()),
            logical,
            mono,
        );
        candidate.post_first_fee(fact, &event)?;
        candidate.update_local_position_claims(order.id);
        candidate.emit(event);
        candidate.check_integrity_state()?;
        *self = candidate;
        Ok(true)
    }
}
