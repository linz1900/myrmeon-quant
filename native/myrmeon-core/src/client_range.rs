//! Journalled client-ID ranges. Reservation history survives replay. Permission
//! to allocate is local to one confirmed writer and never enters a checkpoint.
use super::*;
use crate::ids::{AccountId, ClientTag};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const STATE_SCHEMA: &str = "myrmeon-core-state/3";
const SCHEMA: &str = "myrmeon-client-range/1";
// Readers that only know the original single-range PAPER writer must stop
// even when the extension reached the Journal before the first new order.
const PAPER_EXTENSION: &str = "myrmeon-client-range/2";
// Older readers must reject a change of activation table even before the
// first order. A same-writer rotation burns all unused prefetched ordinals.
const NATIVE_ROTATION: &str = "myrmeon-client-range/3";
// A native decimal row still has an activation table, even when empty.
// Never infer approval for it from a legacy decimal reservation.
const NATIVE_DECIMAL: &str = "myrmeon-client-range/4";

fn native_decimal_allowed(cfg: &EconomicCoreConfig) -> bool {
    let max = crate::ids::CLIENT_ORDER_ID_MAX_LEN;
    matches!(cfg.descriptor.mode, Mode::Live | Mode::LiveControlled)
        && cfg.descriptor.venue.as_str() == "binance"
        && matches!(cfg.descriptor.product, Product::Spot | Product::Perpetual)
        && (max - 4..=max - 2).contains(&cfg.client_namespace.len())
}

const LIMIT: u64 = i64::MAX as u64;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "client range or ordinal mismatch",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIdFormat {
    Decimal,
    TaggedV1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSlot {
    pub slot: u16,
    pub contract_instance: Digest,
    pub activation: Option<Digest>,
    pub generation: u64,
    pub book: StrategyId,
    pub strategy_version: String,
}

impl ClientSlot {
    fn json(&self) -> Json {
        let row = Json::object()
            .set("slot", Json::int(self.slot.into()))
            .set("contract_instance", Json::str(self.contract_instance.hex()))
            .set("generation", Json::int(self.generation as i64))
            .set("book", Json::str(self.book.as_str()))
            .set("strategy_version", Json::str(&self.strategy_version));
        match self.activation {
            None => row,
            Some(id) => row.set("activation", Json::str(id.hex())),
        }
    }
}

/// A caller must independently verify the opening, exclusive writer, Journal
/// head and prior exclusive bound. A visible maximum order ID is insufficient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRangeRequest {
    pub opening_digest: Digest,
    pub recovery_anchor: Digest,
    pub session_id: Digest,
    pub writer_epoch: u64,
    pub stream_id: String,
    pub predecessor: Digest,
    pub durable_prefix: u64,
    pub durable_digest: Digest,
    pub verified_upper_bound: Option<u64>,
    pub start: u64,
    pub end_exclusive: u64,
    pub format: ClientIdFormat,
    pub slots: Vec<ClientSlot>,
}

impl ClientRangeRequest {
    fn parse(row: &Json) -> Result<Self> {
        let slots = row
            .get("slots")
            .and_then(Json::as_array)
            .ok_or_else(invalid)?;
        if slots.len() >= 36 * 36 {
            return Err(invalid());
        }
        let slots = slots
            .iter()
            .map(|s| {
                Ok(ClientSlot {
                    slot: s.uint_field("slot")?,
                    activation: s.get("activation").map(|_| {
                        Digest::parse_hex(s.str_field("activation")?)
                    }).transpose()?,
                    contract_instance: Digest::parse_hex(s.str_field("contract_instance")?)?,
                    generation: s.uint_field("generation")?,
                    book: StrategyId::new(s.str_field("book")?)?,
                    strategy_version: s.str_field("strategy_version")?.to_owned(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            opening_digest: Digest::parse_hex(row.str_field("opening_digest")?)?,
            recovery_anchor: Digest::parse_hex(row.str_field("recovery_anchor")?)?,
            session_id: Digest::parse_hex(row.str_field("session_id")?)?,
            writer_epoch: row.uint_field("writer_epoch")?,
            stream_id: row.str_field("stream_id")?.to_owned(),
            predecessor: Digest::parse_hex(row.str_field("predecessor")?)?,
            durable_prefix: row.uint_field("durable_prefix")?,
            durable_digest: Digest::parse_hex(row.str_field("durable_digest")?)?,
            verified_upper_bound: Some(row.uint_field("verified_upper_bound")?),
            start: row.uint_field("start")?,
            end_exclusive: row.uint_field("end_exclusive")?,
            format: match row.str_field("format")? {
                "DECIMAL" => ClientIdFormat::Decimal,
                "TAGGED_V1" => ClientIdFormat::TaggedV1,
                _ => return Err(invalid()),
            },
            slots,
        })
    }

    fn payload(
        &self,
        cfg: &EconomicCoreConfig,
        cursor: u64,
        generation: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
        extension: bool,
        rotation: bool,
        native_decimal: bool,
    ) -> Json {
        let d = &cfg.descriptor;
        Json::object()
            .set("schema", Json::str(if rotation {
                NATIVE_ROTATION
            } else if native_decimal {
                NATIVE_DECIMAL
            } else if extension {
                PAPER_EXTENSION
            } else {
                SCHEMA
            }))
            .set("account", Json::str(d.account.as_str()))
            .set("venue", Json::str(d.venue.as_str()))
            .set("risk_domain", Json::str(d.risk_domain.as_str()))
            .set("product", Json::str(d.product.as_str()))
            .set("mode", Json::str(d.mode.as_str()))
            .set("namespace", Json::str(&cfg.client_namespace))
            .set("logical_run", Json::str(cfg.logical_run.as_str()))
            .set("auth_generation", Json::int(generation as i64))
            .set("timeline", Json::str(logical.timeline_id.as_str()))
            .set("opening_digest", Json::str(self.opening_digest.hex()))
            .set("recovery_anchor", Json::str(self.recovery_anchor.hex()))
            .set("session_id", Json::str(self.session_id.hex()))
            .set("writer_epoch", Json::int(self.writer_epoch as i64))
            .set("stream_id", Json::str(&self.stream_id))
            .set("predecessor", Json::str(self.predecessor.hex()))
            .set("durable_prefix", Json::int(self.durable_prefix as i64))
            .set("durable_digest", Json::str(self.durable_digest.hex()))
            .set(
                "verified_upper_bound",
                Json::int(self.verified_upper_bound.unwrap_or_default() as i64),
            )
            .set("cursor_before", Json::int(cursor as i64))
            .set("start", Json::int(self.start as i64))
            .set("end_exclusive", Json::int(self.end_exclusive as i64))
            .set(
                "format",
                Json::str(match self.format {
                    ClientIdFormat::Decimal => "DECIMAL",
                    ClientIdFormat::TaggedV1 => "TAGGED_V1",
                }),
            )
            .set(
                "slots",
                Json::array(self.slots.iter().map(ClientSlot::json).collect()),
            )
            .set("logical_ns", Json::int(logical.ticks_ns))
            .set("boot", Json::str(&mono.boot_namespace))
            .set("mono_ns", Json::int(mono.ticks_ns))
    }
}

#[derive(Debug, Clone)]
struct Entry {
    event: DomainEvent,
    request: ClientRangeRequest,
    native_decimal: bool,
    by_book: BTreeMap<StrategyId, usize>,
    by_slot: BTreeMap<u16, usize>,
    // All contiguous extensions share one table and one retirement cut.
    segment: u64,
}

#[derive(Debug, Clone, Default)]
pub(super) struct History {
    entries: BTreeMap<u64, Arc<Entry>>,
    sessions: BTreeSet<Digest>,
    retired_at: BTreeMap<u64, u64>,
    prior_issue: Option<u64>,
    legacy_end: u64,
    // Only a locally staged reservation can become usable. Neither field is serialized.
    pending: Option<Digest>,
    confirmed: Option<(u64, u64)>,
}

impl History {
    pub(super) fn json(&self) -> Json {
        Json::array(self.entries.values().map(|e| e.event.to_json()).collect())
    }

    fn last(&self) -> Option<&Entry> {
        self.entries.last_key_value().map(|(_, e)| e.as_ref())
    }

    fn is_extension(&self) -> bool {
        let mut it = self.entries.values().rev();
        matches!((it.next(), it.next()), (Some(last), Some(prior))
            if last.request.writer_epoch == prior.request.writer_epoch)
    }

    fn containing(&self, n: u64) -> Option<&Entry> {
        let (_, row) = self.entries.range(..=n).next_back()?;
        (n < row.request.end_exclusive).then_some(row)
    }

    fn verify_append(
        &self,
        core: &EconomicCore,
        event: &DomainEvent,
        cursor: u64,
    ) -> Result<Entry> {
        let cfg = &core.config;
        let req = ClientRangeRequest::parse(&event.payload)?;
        let prior = req.verified_upper_bound.ok_or_else(invalid)?;
        let rotation = event.payload.str_field("schema")? == NATIVE_ROTATION;
        let native_decimal = event.payload.str_field("schema")? == NATIVE_DECIMAL
            || rotation && req.format == ClientIdFormat::Decimal;
        if native_decimal && (req.format != ClientIdFormat::Decimal || !native_decimal_allowed(cfg)
            || prior != req.start || req.slots.iter().any(|s| s.activation.is_none()))
        {
            return Err(invalid());
        }
        if rotation && (!matches!(cfg.descriptor.mode, Mode::Live | Mode::LiveControlled)
            || (!native_decimal && req.format != ClientIdFormat::TaggedV1)
            || self.last().is_none_or(|prev| {
                let p = &prev.request;
                p.writer_epoch != req.writer_epoch || p.format != req.format
                    || p.slots == req.slots
                    || p.slots.iter().chain(&req.slots).any(|s| s.activation.is_none())
                    || req.start != p.end_exclusive || prior != req.start
                    || req.recovery_anchor != prev.event.event_id
            }))
        {
            return Err(invalid());
        }
        let extension = cfg.descriptor.mode == Mode::Paper
            && self.last().is_some_and(|p| p.request.writer_epoch == req.writer_epoch);
        if cfg.client_namespace.is_empty()
            || event.event_type != DomainEventType::ClientRangeReserved
            || event.domain_id != cfg.descriptor.risk_domain
            || event.logical_run != cfg.logical_run
            || event.stream_epoch != req.writer_epoch
            || !(1..=LIMIT).contains(&req.writer_epoch)
            || event.logical_time.timeline_id != core.timeline
            || event.provenance != "economic-core"
            || event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || !event.causal_refs.is_empty()
            || event.sequence > LIMIT
            || req.durable_prefix.checked_add(1) != Some(event.sequence)
            || (req.durable_prefix == 0) != (req.durable_digest == Digest::ZERO)
            || event.payload_digest != Digest::of_json(&event.payload)
            || event.event_id != event.compute_event_id()
            || !(1..=LIMIT).contains(&event.auth_generation)
            || event.financial_revision > LIMIT
            || event.payload
                != req.payload(
                    cfg,
                    cursor,
                    event.auth_generation,
                    &event.logical_time,
                    &event.mono_time,
                    extension,
                    rotation,
                    native_decimal,
                )
            || req.stream_id != crate::multidomain::journal_stream_id(&cfg.descriptor.risk_domain)
            || req.opening_digest == Digest::ZERO
            || req.session_id == Digest::ZERO
            || req.recovery_anchor == Digest::ZERO
            || cursor < cfg.next_client_ordinal
            || prior == 0
            || prior < cursor
            || req.start < prior
            || req.start >= req.end_exclusive
            || req.end_exclusive > LIMIT
        {
            return Err(invalid());
        }
        if let Some(previous) = self.last() {
            let p = &previous.request;
            // This is also the replay and checkpoint invariant. Within a PAPER
            // writer every ordinal up to the verified ceiling has one encoding.
            if extension {
                let marker = EconomicCore::paper_client_marker(&previous.event, self.is_extension())?;
                if req.format != ClientIdFormat::Decimal
                    || req.start != p.end_exclusive
                    || prior != req.start
                    || req.recovery_anchor != Digest::of_json(&marker)
                {
                    return Err(invalid());
                }
            }
            // Only the versioned rotation can change the table or retire a
            // prefetched tail within one native writer.
            if !rotation && req.writer_epoch == p.writer_epoch
                && (native_decimal || req.slots.iter().chain(&p.slots).any(|s| s.activation.is_some())
                    || p.format == ClientIdFormat::TaggedV1 && p.slots.is_empty()
                        && matches!(cfg.descriptor.mode, Mode::Live | Mode::LiveControlled))
                && (req.slots != p.slots || req.format != p.format
                    || req.start != p.end_exclusive || prior != req.start
                    || req.recovery_anchor != previous.event.event_id)
            {
                return Err(invalid());
            }
            if req.predecessor != previous.event.event_id
                || (req.writer_epoch == p.writer_epoch && previous.native_decimal != native_decimal)
                || req.opening_digest != p.opening_digest
                || req.writer_epoch < p.writer_epoch
                || prior < p.end_exclusive
                || req.durable_prefix < previous.event.sequence
                || (req.durable_prefix == previous.event.sequence
                    && req.durable_digest != previous.event.event_id)
                || (req.writer_epoch == p.writer_epoch && req.session_id != p.session_id)
                || (req.writer_epoch != p.writer_epoch && self.sessions.contains(&req.session_id))
                || cursor < previous.event.payload.uint_field::<u64>("cursor_before")?
                || cursor < previous.segment
                || cursor > p.end_exclusive
                || !self
                    .containing(cursor)
                    .or_else(|| self.containing(cursor.saturating_sub(1)))
                    .is_some_and(|r| r.request.writer_epoch == p.writer_epoch)
            {
                return Err(invalid());
            }
        } else if req.predecessor != Digest::ZERO {
            return Err(invalid());
        }
        let tag = match req.format {
            ClientIdFormat::Decimal if native_decimal || req.slots.is_empty() => ClientTag::Decimal,
            ClientIdFormat::TaggedV1
                if cfg.descriptor.venue.as_str() == "binance"
                    && matches!(cfg.descriptor.product, Product::Spot | Product::Perpetual) =>
            {
                ClientTag::Manual
            }
            _ => return Err(invalid()),
        };
        ClientOrderId::encode_in(&cfg.client_namespace, req.end_exclusive - 1, tag)?;
        let mut by_book = BTreeMap::new();
        let mut by_slot = BTreeMap::new();
        for (i, slot) in req.slots.iter().enumerate() {
            if slot.activation == Some(Digest::ZERO)
                || !(1..1296).contains(&slot.slot)
                || slot.contract_instance == Digest::ZERO
                || !(1..=LIMIT).contains(&slot.generation)
                || slot.strategy_version.is_empty()
                || by_book.insert(slot.book.clone(), i).is_some()
                || by_slot.insert(slot.slot, i).is_some()
            {
                return Err(invalid());
            }
        }
        let segment = self.last()
            .filter(|prev| !rotation && prev.request.writer_epoch == req.writer_epoch)
            .map_or(req.start, |prev| prev.segment);
        Ok(Entry {
            segment,
            native_decimal,
            event: event.clone(),
            request: req,
            by_book,
            by_slot,
        })
    }

    fn append(&mut self, entry: Entry, cursor: u64) -> u64 {
        let r = &entry.request;
        let same_segment = self.last().is_some_and(|p| p.segment == entry.segment);
        if let Some(prev) = self.last() {
            if !same_segment {
                let end = prev.segment;
                self.prior_issue = if prev.request.writer_epoch != r.writer_epoch {
                    None
                } else if cursor > end {
                    Some(cursor - 1)
                } else {
                    self.prior_issue
                };
                self.retired_at.insert(end, cursor);
            }
        } else {
            self.legacy_end = cursor;
        }
        let next = if same_segment { cursor } else { r.start };
        self.sessions.insert(r.session_id);
        self.entries.insert(r.start, Arc::new(entry));
        next
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Batch {
    pub(super) start: u64,
    pub(super) next: u64,
    pub(super) tag: ClientTag,
}

impl EconomicCore {
    pub fn client_range_predecessor(&self) -> Option<&DomainEvent> {
        Some(&self.client_ranges.as_deref()?.entries.values().rev().nth(1)?.event)
    }

    pub fn native_client_allocation_restricted(&self) -> bool {
        self.account_observations.inventory_restricted()
    }

    pub fn client_range_head(&self) -> Option<&DomainEvent> {
        Some(&self.client_ranges.as_deref()?.last()?.event)
    }

    /// Select the marker generation from verified history, never from the pin alone.
    pub fn client_range_is_extension(&self) -> bool {
        self.client_ranges.as_deref().is_some_and(History::is_extension)
    }

    pub fn client_range_is_rotation(&self) -> bool {
        self.client_range_head().is_some_and(|row| row.payload.str_field("schema") == Ok(NATIVE_ROTATION))
    }

    /// A pending extension leaves the original table usable. A pending
    /// rotation has already retired its predecessor and grants no IDs.
    pub fn current_native_client_slots(&self) -> Option<&[ClientSlot]> {
        if !matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled) || self.paper_client_ids_fenced {
            return None;
        }
        let h = self.client_ranges.as_deref()?;
        let (epoch, end) = h.confirmed?;
        let row = h.containing(end.checked_sub(1)?)?;
        (epoch == self.stream_epoch && h.last()?.segment == row.segment
            && (row.native_decimal || row.request.format == ClientIdFormat::TaggedV1)).then_some(row.request.slots.as_slice())
    }

    /// Project the exact Journal row into the local PAPER owner marker.
    /// This projection alone conveys no permission to issue an order.
    pub fn paper_client_marker(event: &DomainEvent, extension: bool) -> Result<Json> {
        let row = &event.payload;
        let r = ClientRangeRequest::parse(row)?;
        if event.event_type != DomainEventType::ClientRangeReserved
            || !(1..=LIMIT).contains(&event.sequence)
            || event.stream_epoch != r.writer_epoch
            || event.payload_digest != Digest::of_json(row)
            || event.event_id != event.compute_event_id()
            || row.str_field("schema")? != (if extension { PAPER_EXTENSION } else { SCHEMA })
            || row.str_field("mode")? != Mode::Paper.as_str()
            || row.str_field("product")? != Product::Spot.as_str()
            || r.format != ClientIdFormat::Decimal
            || !r.slots.is_empty()
            || r.session_id == Digest::ZERO
            || r.start == 0
            || r.verified_upper_bound != Some(r.start)
            || r.start >= r.end_exclusive
            || r.end_exclusive > LIMIT
        {
            return Err(invalid());
        }
        let pin = Json::object()
            .set("session_id", Json::str(r.session_id.hex()))
            .set("start", Json::int(r.start as i64))
            .set("end_exclusive", Json::int(r.end_exclusive as i64));
        Ok(if extension {
            pin.set("schema", Json::str("myrmeon-paper-client-session/2"))
                .set("sequence", Json::int(event.sequence as i64))
                .set("event_id", Json::str(event.event_id.hex()))
                .set("format", Json::str("DECIMAL"))
        } else {
            pin.set("schema", Json::str("myrmeon-paper-client-session/1"))
        })
    }

    pub fn client_range_pending(&self) -> bool {
        #[cfg(any(test, feature = "client-range-fixtures"))]
        if self.client_registration_started && self.client_ranges.is_none() {
            return true;
        }
        self.client_ranges
            .as_deref()
            .is_some_and(|history| history.pending.is_some())
    }

    /// Verified history only. A staged extension does not enlarge this value.
    pub fn reserved_client_upper_bound(&self) -> Option<u64> {
        let h = self.client_ranges.as_deref()?;
        let row = h
            .entries
            .values()
            .rev()
            .nth(usize::from(h.pending.is_some()))?;
        Some(row.request.end_exclusive)
    }

    /// No ordinal was issued when the cursor merely advanced over a retired tail.
    pub fn last_session_client_ordinal(&self) -> Option<u64> {
        let h = self.client_ranges.as_deref()?;
        let last = h.last()?;
        if last.request.writer_epoch != self.stream_epoch {
            return None;
        }
        if self.next_client_ordinal == last.segment {
            return h.prior_issue;
        }
        let n = self.next_client_ordinal.checked_sub(1)?;
        (h.containing(n)?.segment == last.segment).then_some(n)
    }

    /// Fixed lanes bind the approved opening, logical run, version, generation
    /// and book. Managed lanes also bind the immutable allocation and contract.
    /// Neither expiry nor the human-readable strategy label alone is a key.
    pub fn client_slot(
        &self,
        opening: Digest,
        slot: u16,
        book: &StrategyId,
        version: &str,
    ) -> Result<ClientSlot> {
        self.bound_client_slot(opening, slot, book, version, None)
    }

    /// Obtain the approved book instance without trusting any caller-supplied
    /// activation pin. A pure deadline extension changes none of these fields.
    pub fn managed_client_slot(
        &self, opening: Digest, slot: u16, book: &StrategyId, version: &str,
    ) -> Result<ClientSlot> {
        let activation = self.managed_client_activation(book, version)?;
        self.bound_client_slot(opening, slot, book, version, Some(activation))
    }

    fn managed_client_activation(&self, book: &StrategyId, version: &str) -> Result<Digest> {
        let contract = self.capital.confirmed_contract(book).ok_or_else(invalid)?;
        let grant = self.capital.confirmed_grant().ok_or_else(invalid)?;
        let allocation = self.capital.allocation(&contract.allocation_id).ok_or_else(invalid)?;
        let manifest = contract.definition.get("manifest").ok_or_else(invalid)?;
        if &allocation.strategy != book || &contract.strategy != book
            || manifest.str_field("strategy_version")? != version
            || contract.config_digest == Digest::ZERO || grant.credential_binding == Digest::ZERO
        {
            return Err(invalid());
        }
        // Use the immutable definition digest, never hash the strategy program
        // or inspect the order history during a placement.
        Ok(Digest::of_json(&Json::object()
            .set("schema", Json::str("myrmeon-managed-client-activation/1"))
            .set("grant", Json::str(&grant.grant_id))
            .set("grant_generation", Json::int(grant.generation as i64))
            .set("credential", Json::str(grant.credential_binding.hex()))
            .set("task", Json::str(&allocation.task_id))
            .set("allocation", Json::str(&contract.allocation_id))
            .set("strategy", Json::str(book.as_str()))
            .set("version", Json::str(version))
            .set("contract", Json::str(&contract.contract_id))
            .set("generation", Json::int(contract.generation as i64))
            .set("kind", Json::str(contract.kind.as_str()))
            .set("execution", contract.execution_id.as_ref().map(Json::str).unwrap_or(Json::Null))
            .set("configuration", Json::str(contract.config_digest.hex()))
            .set("manifest", Json::str(contract.manifest_digest.hex()))
            .set("program", Json::str(contract.program_digest.hex()))))
    }

    pub fn bound_client_slot(
        &self, opening: Digest, slot: u16, book: &StrategyId, version: &str,
        activation: Option<Digest>,
    ) -> Result<ClientSlot> {
        if activation == Some(Digest::ZERO) || !(1..1296).contains(&slot) || version.is_empty() || opening == Digest::ZERO {
            return Err(invalid());
        }
        let mut key = Json::object()
            .set("schema", Json::str("myrmeon-client-slot/1"))
            .set("opening_digest", Json::str(opening.hex()))
            .set("logical_run", Json::str(self.config.logical_run.as_str()))
            .set("book", Json::str(book.as_str()))
            .set("strategy_version", Json::str(version));
        let generation = if let Some(contract) = self.capital.contract(book) {
            if let Some(pin) = activation {
                if self.managed_client_activation(book, version)? != pin {
                    return Err(invalid());
                }
            }
            key = key
                .set("allocation_id", Json::str(&contract.allocation_id))
                .set("contract_id", Json::str(&contract.contract_id))
                .set("manifest", Json::str(contract.manifest_digest.hex()))
                .set("program", Json::str(contract.program_digest.hex()));
            contract.generation
        } else {
            if self.capital.allocation_for_strategy(book).is_some() {
                return Err(invalid());
            }
            self.auth_generation
        };
        if !(1..=LIMIT).contains(&generation) {
            return Err(invalid());
        }
        if let Some(id) = activation {
            key = key.set("activation", Json::str(id.hex()));
        }
        Ok(ClientSlot {
            slot,
            activation,
            generation,
            book: book.clone(),
            strategy_version: version.to_owned(),
            contract_instance: Digest::of_json(
                &key.set("generation", Json::int(generation as i64)),
            ),
        })
    }

    /// A copied tag can match this index. Never use a match as an instruction
    /// to attach an order, charge a book, send or cancel.
    pub fn client_tag_candidate(
        &self,
        account: &AccountId,
        venue: &VenueId,
        client: &str,
    ) -> Option<&ClientSlot> {
        let d = &self.config.descriptor;
        if account != &d.account || venue != &d.venue {
            return None;
        }
        let (n, ClientTag::Strategy(slot)) = ClientOrderId::from_encoded(client)
            .ok()?
            .decode_in(&self.config.client_namespace)
            .ok()?
        else {
            return None;
        };
        let h = self.client_ranges.as_deref()?;
        let entry = h.containing(n)?;
        if h.pending == Some(entry.event.event_id)
            || entry.request.format != ClientIdFormat::TaggedV1
            || h.retired_at.get(&entry.segment).is_some_and(|cut| n >= *cut)
        {
            return None;
        }
        entry.request.slots.get(*entry.by_slot.get(&slot)?)
    }

    /// Read-only evidence for a supplied client string. Even an exact copy
    /// of a local identifier cannot resolve a distinct native observation.
    /// No order, strategy position, economic fact or permission is changed.
    pub fn client_tag_hint(
        &self, account: &AccountId, venue: &VenueId, product: Product, client: &str,
    ) -> Json {
        let lookup = || -> Option<Json> {
            let d = &self.config.descriptor;
            if product != d.product || !matches!(d.mode, Mode::Live | Mode::LiveControlled)
                || d.venue.as_str() != "binance"
            { return None; }
            let slot = self.client_tag_candidate(account, venue, client)?;
            slot.activation?;
            let id = ClientOrderId::from_encoded(client).ok()?;
            let (ordinal, _) = id.decode_in(&self.config.client_namespace).ok()?;
            let history = self.client_ranges.as_deref()?;
            let entry = history.containing(ordinal)?;
            if ordinal < self.next_client_ordinal {
                // A consumed ordinal cannot be re-labelled with another
                // strategy slot. Do not perform an archive read or guess
                // an absent mapping on the status path.
                let order = self.order_by_client_id(client)?;
                if order.strategy != slot.book || order.venue != *venue || order.product != product
                    || order.client_order_id != id
                { return None; }
            } else if self.paper_client_ids_fenced
                || entry.request.writer_epoch != self.stream_epoch
                || !history.confirmed.is_some_and(|(epoch, end)| epoch == self.stream_epoch
                    && entry.request.end_exclusive <= end)
            {
                // Only a confirmed active interval may suggest a book
                // without any local order. Reservation is not issuance.
                return None;
            }
            Some(slot.json()
                .set("candidate_only", Json::Bool(true))
                .set("ordinal", Json::int(ordinal as i64))
                .set("range_start", Json::int(entry.request.start as i64))
                .set("end_exclusive", Json::int(entry.request.end_exclusive as i64))
                .set("writer_epoch", Json::int(entry.request.writer_epoch as i64))
                .set("range_sequence", Json::int(entry.event.sequence as i64))
                .set("range_event_id", Json::str(entry.event.event_id.hex())))
        };
        lookup().unwrap_or(Json::Null)
    }

    #[cfg(any(test, feature = "client-range-fixtures"))]
    fn fixture_range_allowed(&self) -> bool {
        self.config.descriptor.mode == Mode::LiveControlled
            || cfg!(test) && self.config.descriptor.mode == Mode::Paper
    }

    /// Enter the migration fence before examining a legacy backup. A missing
    /// prior bound must leave even a previously eligible legacy lane closed.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn begin_client_range_registration(&mut self) -> Result<()> {
        if !self.fixture_range_allowed() || self.account_observations.inventory_restricted() {
            return Err(invalid());
        }
        self.client_registration_started = true;
        if self.config.client_namespace.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn reserve_client_range(
        &mut self,
        request: ClientRangeRequest,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<DomainEvent> {
        self.begin_client_range_registration()?;
        self.stage_client_range(request, logical, mono, false)
    }

    // The Service owns the exclusive namespace claim and supplies the verified
    // bound. A failed registration leaves every allocation path fenced.
    pub fn fence_native_client_ids(&mut self) -> Result<()> {
        let d = &self.config.descriptor;
        if !matches!(d.mode, Mode::Live | Mode::LiveControlled) || d.venue.as_str() != "binance"
            || !matches!(d.product, Product::Spot | Product::Perpetual)
        {
            return Err(invalid());
        }
        self.paper_client_ids_fenced = true;
        Ok(())
    }

    pub fn reserve_native_client_ids(
        &mut self, request: ClientRangeRequest, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<DomainEvent> {
        self.fence_native_client_ids()?;
        if request.verified_upper_bound != Some(request.start)
            || (request.format == ClientIdFormat::Decimal && !native_decimal_allowed(&self.config))
            || request.slots.iter().any(|s| s.activation.is_none())
            || self.client_range_head().is_some_and(|h| h.stream_epoch >= self.stream_epoch)
        {
            return Err(invalid());
        }
        self.stage_client_range(request, logical, mono, true)
    }

    pub fn extend_native_client_ids(
        &mut self, request: ClientRangeRequest, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<DomainEvent> {
        if !matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled) || self.paper_client_ids_fenced
            || (request.format == ClientIdFormat::Decimal && !native_decimal_allowed(&self.config))
            || self.current_native_client_slots() != Some(request.slots.as_slice())
            || request.slots.iter().any(|s| s.activation.is_none())
            || self.client_range_head().is_none_or(|h| h.stream_epoch != self.stream_epoch)
        {
            return Err(invalid());
        }
        self.stage_client_range(request, logical, mono, true)
    }

    /// An activation change takes effect in a new range, never by editing
    /// an old slot. A lost acknowledgement cannot reopen either tail.
    pub fn rotate_native_client_ids(
        &mut self, request: ClientRangeRequest, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<DomainEvent> {
        let old = self.current_native_client_slots().ok_or_else(invalid)?;
        if old == request.slots || (request.format == ClientIdFormat::Decimal && !native_decimal_allowed(&self.config))
            || request.writer_epoch != self.stream_epoch
            || request.slots.iter().chain(old).any(|s| s.activation.is_none())
        {
            return Err(invalid());
        }
        self.stage_client_range(request, logical, mono, true)
    }

    pub fn confirm_native_client_ids(&mut self, readback: &DomainEvent) -> Result<()> {
        if self.paper_client_ids_fenced == self.client_range_is_extension()
            || !matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
            || (readback.payload.str_field("format") != Ok("TAGGED_V1")
                && !self.client_ranges.as_deref().and_then(History::last).is_some_and(|row| row.native_decimal))
        {
            return Err(invalid());
        }
        self.confirm_staged_range(readback)?;
        self.paper_client_ids_fenced = false;
        Ok(())
    }

    /// The first legacy native writer must have closed exactly at the
    /// independent durable cut. Later unreserved writers can hide an older gap.
    pub fn closed_native_client_bound(&self, through: u64) -> Option<u64> {
        (matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
            && self.stream_epoch == 2 && through > 0 && self.seq >= through
            && self.client_ranges.is_none()
            && self.shutdown_boundary == Some((1, through)))
            .then_some(self.next_client_ordinal)
    }

    /// An old PAPER cursor alone is never a bound on lost writes. Only a
    /// matching final shutdown at the independently verified end qualifies.
    pub fn closed_paper_client_bound(&self, epoch: u64, through: u64) -> Option<u64> {
        (self.config.descriptor.mode == Mode::Paper
            // A later legacy close cannot certify an earlier crashed writer.
            && epoch == 1
            && self.client_ranges.is_none()
            && self.shutdown_boundary == Some((epoch, through))
            && through > 0
            && self.seq >= through)
            .then_some(self.next_client_ordinal)
    }

    /// Block only new allocations. Existing orders, STOP and recovery remain available.
    pub fn fence_paper_client_ids(&mut self) -> Result<()> {
        if self.config.descriptor.mode != Mode::Paper || self.config.descriptor.product != Product::Spot {
            return Err(invalid());
        }
        self.paper_client_ids_fenced = true;
        Ok(())
    }

    /// The first decimal range for a local simulator writer. Later reservations
    /// use the active writer and a separately acknowledged extension.
    pub fn reserve_paper_client_ids(
        &mut self,
        request: ClientRangeRequest,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<DomainEvent> {
        if self.config.descriptor.mode != Mode::Paper
            || !self.paper_client_ids_fenced
            || request.format != ClientIdFormat::Decimal
            || !request.slots.is_empty()
            || request.verified_upper_bound != Some(request.start)
            || self.client_range_head().is_some_and(|h| h.stream_epoch >= self.stream_epoch)
        {
            return Err(invalid());
        }
        self.stage_client_range(request, logical, mono, false)
    }

    /// None means this process has no active PAPER allocator. Zero denotes
    /// a confirmed but exhausted range. A pending extension never adds capacity.
    pub fn paper_client_ids_remaining(&self) -> Option<u64> {
        if self.paper_client_ids_fenced
            || self.config.descriptor.mode != Mode::Paper
            || self.config.descriptor.product != Product::Spot
        {
            return None;
        }
        let h = self.client_ranges.as_deref()?;
        let (epoch, end) = h.confirmed?;
        if epoch != self.stream_epoch || h.last()?.request.format != ClientIdFormat::Decimal {
            return None;
        }
        end.checked_sub(self.next_client_ordinal)
    }

    /// Prepare a contiguous successor without fencing the still usable tail.
    pub fn extend_paper_client_ids(
        &mut self,
        request: ClientRangeRequest,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<DomainEvent> {
        let remaining = self.paper_client_ids_remaining().ok_or_else(invalid)?;
        if request.start.checked_sub(self.next_client_ordinal) != Some(remaining)
            || request.writer_epoch != self.stream_epoch
        {
            return Err(invalid());
        }
        self.stage_client_range(request, logical, mono, false)
    }

    fn stage_client_range(
        &mut self,
        request: ClientRangeRequest,
        logical: &LogicalTime,
        mono: &MonoTime,
        native: bool,
    ) -> Result<DomainEvent> {
        if self.seq >= LIMIT
            || !self.outbox.is_empty()
            || request.verified_upper_bound.is_none()
            || self.client_ranges.as_deref().is_some_and(|h| {
                h.pending.is_some()
                    || h.last().is_some_and(|p| {
                        p.request.writer_epoch == self.stream_epoch && h.confirmed.is_none()
                    })
            })
        {
            return Err(invalid());
        }
        let payload = request.payload(
            &self.config,
            self.next_client_ordinal,
            self.auth_generation,
            logical,
            mono,
            self.config.descriptor.mode == Mode::Paper
                && self.client_range_head().is_some_and(|h| h.stream_epoch == self.stream_epoch),
            matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
                && self.client_ranges.as_deref().and_then(History::last).is_some_and(|p|
                    p.request.writer_epoch == self.stream_epoch && p.request.slots != request.slots
                    && p.request.slots.iter().chain(&request.slots).all(|s| s.activation.is_some())),
            native && request.format == ClientIdFormat::Decimal,
        );
        let event = DomainEvent::issue(
            self.config.descriptor.risk_domain.clone(),
            self.stream_epoch,
            self.seq + 1,
            DomainEventType::ClientRangeReserved,
            payload,
            None,
            None,
            None,
            None,
            self.config.logical_run.clone(),
            self.auth_generation,
            self.financial_revision,
            Vec::new(),
            logical.clone(),
            mono.clone(),
            "economic-core",
        );
        self.apply_client_range(&event, true)?;
        self.next_sequence();
        self.emit(event.clone());
        Ok(event)
    }

    /// Fixture caller supplies the event obtained by independently verified
    /// Journal readback. A replayed range has no pending local confirmation.
    #[cfg(any(test, feature = "client-range-fixtures"))]
    pub fn confirm_client_range(&mut self, readback: &DomainEvent) -> Result<()> {
        if !self.fixture_range_allowed() {
            return Err(invalid());
        }
        self.confirm_staged_range(readback)
    }

    /// Only the trusted Journal owner may supply the released event.
    pub fn confirm_paper_client_ids(&mut self, readback: &DomainEvent) -> Result<()> {
        if self.config.descriptor.mode != Mode::Paper
            || !self.paper_client_ids_fenced
            || self.client_range_is_extension()
        {
            return Err(invalid());
        }
        self.confirm_staged_range(readback)?;
        self.paper_client_ids_fenced = false;
        Ok(())
    }

    /// The owner supplies the released row only after sealing its new marker.
    /// Re-fencing on an ownership failure also blocks a late extension ACK.
    pub fn confirm_paper_client_extension(&mut self, readback: &DomainEvent) -> Result<()> {
        if self.paper_client_ids_remaining().is_none() || !self.client_range_is_extension() {
            return Err(invalid());
        }
        self.confirm_staged_range(readback)
    }

    fn confirm_staged_range(&mut self, readback: &DomainEvent) -> Result<()> {
        let h = self.client_ranges.as_deref_mut().ok_or_else(invalid)?;
        let last = h.last().ok_or_else(invalid)?;
        if readback != &last.event
            || readback.stream_epoch != self.stream_epoch
            || h.pending != Some(readback.event_id)
            || self.outbox.iter().any(|e| e.sequence == readback.sequence)
        {
            return Err(invalid());
        }
        h.confirmed = Some((self.stream_epoch, last.request.end_exclusive));
        h.pending = None;
        Ok(())
    }

    pub(super) fn apply_client_range(&mut self, event: &DomainEvent, staged: bool) -> Result<()> {
        if self.account_observations.inventory_restricted() {
            return Err(invalid());
        }
        if !self.pending_installs.is_empty()
            || event.stream_epoch != self.stream_epoch
            || event.financial_revision != self.financial_revision
            || event.auth_generation != self.auth_generation
            || event.payload.uint_field::<u64>("durable_prefix")? != self.seq
            || event.payload.str_field("durable_digest")?
                != self.last_event_id.unwrap_or_default().hex()
        {
            return Err(invalid());
        }
        let empty = History::default();
        let h = self.client_ranges.as_deref().unwrap_or(&empty);
        let entry = h.verify_append(self, event, self.next_client_ordinal)?;
        let req = &entry.request;
        for slot in &req.slots {
            if *slot
                != self.bound_client_slot(
                    req.opening_digest,
                    slot.slot,
                    &slot.book,
                    &slot.strategy_version,
                    slot.activation,
                )?
            {
                return Err(invalid());
            }
        }
        let h = self.client_ranges.get_or_insert_with(Default::default);
        self.next_client_ordinal = h.append(entry, self.next_client_ordinal);
        h.pending = staged.then_some(event.event_id);
        if !staged {
            h.confirmed = None;
        }
        Ok(())
    }

    pub(super) fn check_range_redelivery(&self, event: &DomainEvent) -> Result<()> {
        let start = event.payload.uint_field("start")?;
        if !self
            .client_ranges
            .as_deref()
            .and_then(|h| h.entries.get(&start))
            .is_some_and(|e| e.event == *event)
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn client_batch(
        &self,
        count: usize,
        strategy: Option<(&StrategyId, &str)>,
        replay: bool,
    ) -> Result<Batch> {
        if count != 0 && self.account_observations.inventory_restricted() {
            return Err(invalid());
        }
        let mut start = self.next_client_ordinal;
        if !replay && count != 0 && self.paper_client_ids_fenced {
            return Err(EconError::Unsupported("PAPER_CLIENT_ID_RANGE_UNCONFIRMED"));
        }
        let mut tag = ClientTag::Decimal;
        let mut ceiling = LIMIT;
        #[cfg(any(test, feature = "client-range-fixtures"))]
        if !replay && count != 0 && self.client_registration_started && self.client_ranges.is_none()
        {
            return Err(invalid());
        }
        if let Some(h) = self.client_ranges.as_deref().filter(|_| count != 0) {
            let entry = h
                .containing(start)
                .or_else(|| h.entries.range(start..).next().map(|(_, r)| r.as_ref()))
                .ok_or_else(invalid)?;
            let req = &entry.request;
            if req.writer_epoch != self.stream_epoch
                || !replay
                    && !h.confirmed.is_some_and(|(epoch, end)| {
                        epoch == self.stream_epoch && end >= req.end_exclusive
                    })
            {
                return Err(invalid());
            }
            start = start.max(req.start);
            // Each PAPER or activated native successor was checked at append for continuity,
            // writer, format and predecessor. Preflight the whole batch in
            // constant additional work, including when it spans several rows.
            ceiling = if (self.config.descriptor.mode == Mode::Paper
                && req.format == ClientIdFormat::Decimal)
                || (matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
                    && (entry.native_decimal || req.format == ClientIdFormat::TaggedV1)
                    && req.slots.first().is_none_or(|s| s.activation.is_some()))
            {
                if replay && h.pending.is_none() {
                    h.last().ok_or_else(invalid)?.request.end_exclusive
                } else {
                    h.confirmed.filter(|(epoch, _)| *epoch == self.stream_epoch)
                        .ok_or_else(invalid)?.1
                }
            } else {
                req.end_exclusive
            };
            if entry.native_decimal || req.format == ClientIdFormat::TaggedV1 {
                let verified_tag = if let Some((book, version)) = strategy {
                    let slot = &req.slots[*entry.by_book.get(book).ok_or_else(invalid)?];
                    if *slot != self.bound_client_slot(req.opening_digest, slot.slot, book, version, slot.activation)? {
                        return Err(invalid());
                    }
                    ClientTag::Strategy(slot.slot)
                } else {
                    ClientTag::Manual
                };
                if !entry.native_decimal {
                    tag = verified_tag;
                }
            }
        }
        let next = start
            .checked_add(count as u64)
            .filter(|n| *n <= ceiling)
            .ok_or_else(invalid)?;
        Ok(Batch { start, next, tag })
    }

    pub(super) fn replay_client_batch(
        &self,
        refs: &[ApprovedOrderRef],
        strategy: Option<(&StrategyId, &str)>,
    ) -> Result<u64> {
        let batch = self.client_batch(refs.len(), strategy, true)?;
        for (offset, order) in refs.iter().enumerate() {
            if order.client_order_id
                != ClientOrderId::encode_in(
                    &self.config.client_namespace,
                    batch.start + offset as u64,
                    batch.tag,
                )?
                || strategy.is_some_and(|(book, _)| book != &order.strategy_instance)
                || self
                    .client_index
                    .contains_key(order.client_order_id.as_str())
            {
                return Err(invalid());
            }
        }
        Ok(batch.next)
    }

    /// Historical ordinals exclude the verified legacy gap and retired tails.
    pub(super) fn client_was_allocatable(&self, id: &ClientOrderId) -> bool {
        let Ok((n, tag)) = id.decode_in(&self.config.client_namespace) else {
            return false;
        };
        if n < self.config.next_client_ordinal || n >= self.next_client_ordinal {
            return false;
        }
        let Some(h) = self.client_ranges.as_deref() else {
            return tag == ClientTag::Decimal;
        };
        if n < h.legacy_end {
            return tag == ClientTag::Decimal;
        }
        let Some(entry) = h.containing(n) else {
            return false;
        };
        if h.retired_at
            .get(&entry.segment)
            .is_some_and(|end| n >= *end)
        {
            return false;
        }
        match (entry.request.format, tag) {
            (ClientIdFormat::Decimal, ClientTag::Decimal)
            | (ClientIdFormat::TaggedV1, ClientTag::Manual) => true,
            (ClientIdFormat::TaggedV1, ClientTag::Strategy(slot)) => {
                entry.by_slot.contains_key(&slot)
            }
            _ => false,
        }
    }

    pub(super) fn restore_client_ranges(&mut self, rows: &Json) -> Result<()> {
        let mut h = History::default();
        for row in rows.as_array().ok_or_else(invalid)? {
            let event = DomainEvent::from_json(row)?;
            let cursor = event.payload.uint_field("cursor_before")?;
            if event.to_json() != *row
                || event.sequence > self.seq
                || event.stream_epoch > self.stream_epoch
                || event.sequence == self.seq && self.last_event_id != Some(event.event_id)
            {
                return Err(invalid());
            }
            let entry = h.verify_append(self, &event, cursor)?;
            h.append(entry, cursor);
        }
        let last = h.last().ok_or_else(invalid)?;
        let cursor = self.next_client_ordinal;
        if cursor > last.request.end_exclusive
            || cursor < last.segment
            || cursor < last.event.payload.uint_field::<u64>("cursor_before")?
            || !h
                .containing(cursor)
                .or_else(|| h.containing(cursor.saturating_sub(1)))
                .is_some_and(|r| r.request.writer_epoch == last.request.writer_epoch)
        {
            return Err(invalid());
        }
        self.client_ranges = Some(Box::new(h));
        let mut used = BTreeMap::new();
        let mut check = |client: &ClientOrderId,
                         id: LogicalOrderId,
                         book: &StrategyId,
                         manual: Option<bool>|
         -> Result<()> {
            if !self.client_was_allocatable(client) {
                return Err(invalid());
            }
            let (ordinal, tag) = client.decode_in(&self.config.client_namespace)?;
            if let Some((previous, previous_client)) = used.insert(ordinal, (id, client.clone())) {
                if previous != id || previous_client != *client {
                    return Err(invalid());
                }
            }
            match tag {
                ClientTag::Strategy(_) => {
                    let d = &self.config.descriptor;
                    let slot = self
                        .client_tag_candidate(&d.account, &d.venue, client.as_str())
                        .ok_or_else(invalid)?;
                    if &slot.book != book || manual == Some(true) {
                        return Err(invalid());
                    }
                }
                ClientTag::Decimal if manual == Some(false)
                    && self.client_ranges.as_deref().and_then(|h| h.containing(ordinal))
                        .is_some_and(|entry| entry.native_decimal && !entry.by_book.contains_key(book)) =>
                {
                    return Err(invalid());
                }
                ClientTag::Manual if manual == Some(false) => return Err(invalid()),
                _ => {}
            }
            Ok(())
        };
        for order in self.orders.values() {
            check(&order.client_order_id, order.id, &order.strategy, None)?;
        }
        for order in self.decisions.values().flat_map(|d| &d.receipt.order_refs) {
            check(
                &order.client_order_id,
                order.logical_order_id,
                &order.strategy_instance,
                Some(false),
            )?;
        }
        for order in self
            .personal_requests
            .values()
            .filter_map(|r| r.approved.as_ref())
        {
            check(
                &order.client_order_id,
                order.logical_order_id,
                &order.strategy_instance,
                Some(true),
            )?;
        }
        // Never let a later visible ordinal fill a hole in the accepted references.
        let h = self.client_ranges.as_deref().ok_or_else(invalid)?;
        for entry in h.entries.values() {
            let r = &entry.request;
            let end = h
                .retired_at
                .get(&entry.segment)
                .copied()
                .unwrap_or(cursor)
                .min(r.end_exclusive)
                .max(r.start);
            if used.range(r.start..end).count() as u64 != end - r.start {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
