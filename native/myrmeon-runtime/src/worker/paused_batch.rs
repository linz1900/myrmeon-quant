//! Validate the exact projection pinned by the fixture owner. Only the owner
//! can prove completeness and membership in the Journal, including skipped rows.
use crate::journal::prefix::replay::Anchor;
use crate::python_worker::OBSERVATION_FIELDS;
use myrmeon_core::capital::CapitalOrderOwnership;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::DomainEventType;
use myrmeon_core::ids::Digest;
use myrmeon_core::json::Json;
use std::collections::BTreeSet;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "INVALID_PAUSED_ECONOMIC_BATCH",
    }
}

fn field<'a>(row: &'a Json, key: &str) -> Result<&'a Json> {
    row.get(key).ok_or_else(invalid)
}

fn digest(row: &Json, key: &str) -> Result<Digest> {
    let value = row.str_field(key)?;
    let hash = Digest::parse_hex(value)?;
    if hash == Digest::ZERO || hash.hex() != value {
        return Err(invalid());
    }
    Ok(hash)
}

fn boundary(header: &Json, batch: &Json, key: &str) -> Result<Anchor> {
    let value = field(batch, key)?;
    let anchor = Anchor::from_json(value)?;
    if value != field(header, key)?
        || anchor.to_json() != *value
        || anchor.position.epoch == 0
        || anchor.position.sequence == 0
        || [anchor.position.event_id, anchor.envelope, anchor.prefix].contains(&Digest::ZERO)
    {
        return Err(invalid());
    }
    Ok(anchor)
}

pub(super) fn projection(event: &Json, epoch: u64, seq: u64) -> Result<()> {
    use DomainEventType::*;
    event.config_fields(
        "economic observation",
        &[
            "kind", "epoch", "sequence", "time_ns", "order_id", "fill_ref", "report",
        ],
    )?;
    let kind = DomainEventType::parse(event.str_field("kind")?)?;
    if !matches!(
        kind,
        OrderInstalled
            | TransportInstalled
            | OrderSent
            | OrderAcknowledged
            | FillApplied
            | OrderTerminal
            | ReservationReleased
    ) || event.uint_field::<u64>("epoch")? != epoch
        || event.uint_field::<u64>("sequence")? != seq
    {
        return Err(invalid());
    }
    event.int_field("time_ns")?;
    digest(event, "order_id")?;
    if event.get("fill_ref").is_some() || kind == FillApplied {
        digest(event, "fill_ref")?;
    }
    for (name, value) in field(event, "report")?.as_object().ok_or_else(invalid)? {
        let valid = if name == "time_ns" {
            event
                .get("report")
                .is_some_and(|r| r.int_field(name).is_ok())
        } else {
            OBSERVATION_FIELDS.contains(&name.as_str())
                && matches!(value, Json::Str(_) | Json::Bool(_))
        };
        if !valid {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn validate(header: &Json, batch: &Json, strategy: &str) -> Result<Vec<Json>> {
    batch.config_fields(
        "paused observations",
        &[
            "schema",
            "stream_id",
            "history_generation",
            "owner",
            "after",
            "through",
            "observations",
            "prior",
        ],
    )?;
    let stream = batch.str_field("stream_id")?;
    let owner = field(batch, "owner")?;
    let start = boundary(header, batch, "after")?;
    let end = boundary(header, batch, "through")?;
    let rows = field(batch, "observations")?
        .as_array()
        .ok_or_else(invalid)?;
    if (batch.get("prior").is_some() && header.str_field("operation")? != "ANCHOR")
        || rows.len() > 64
        || batch.canonical_bytes().len() > 256 << 10
        || batch.str_field("schema")? != "myrmeon-paused-economic-batch/1"
        || stream != header.str_field("stream_id")?
        || stream.strip_prefix("domain:").is_none_or(str::is_empty)
        || digest(batch, "history_generation")? != digest(header, "history_generation")?
        || digest(header, "batch_digest")? != Digest::of_json(batch)
        || digest(header, "owner_digest")? != Digest::of_json(owner)
        || CapitalOrderOwnership::from_canonical_owner(owner)?
            .strategy
            .as_str()
            != strategy
    {
        return Err(invalid());
    }
    let mut last = start.position;
    let limit = end.position;
    match header.str_field("operation")? {
        "ANCHOR" if start == end && rows.is_empty() => return Ok(Vec::new()),
        "APPLY" | "DECIDE" | "APPLY_DECIDE"
            if last.sequence < limit.sequence
                && last.epoch <= limit.epoch
                && last.event_id != limit.event_id
                && start.prefix != end.prefix =>
        {
            ()
        }
        _ => return Err(invalid()),
    }
    let mut seen = BTreeSet::from([last.event_id]);
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        row.config_fields(
            "economic source",
            &["epoch", "sequence", "event_id", "payload_digest", "event"],
        )?;
        let epoch = row.uint_field::<u64>("epoch")?;
        let seq = row.uint_field::<u64>("sequence")?;
        let id = digest(row, "event_id")?;
        // This is the original payload identity, not the projection's hash.
        digest(row, "payload_digest")?;
        if epoch < last.epoch
            || epoch > limit.epoch
            || seq <= last.sequence
            || seq > limit.sequence
            || !seen.insert(id)
            || (seq == limit.sequence) != (id == limit.event_id)
            || (seq == limit.sequence && epoch != limit.epoch)
        {
            return Err(invalid());
        }
        let event = field(row, "event")?;
        projection(event, epoch, seq)?;
        events.push(event.clone());
        last.epoch = epoch;
        last.sequence = seq;
    }
    Ok(events)
}
