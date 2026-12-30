//! Read a previously pinned, stopped LIVE_CONTROLLED copy. The report
//! cannot establish independent custody, unlock an order or select a writer.
use super::{compare_legacy_copy, read_checkpoint, Comparison, CopyFrontiers, LegacyPins};
use crate::event::{DomainEvent, DomainEventType};
use crate::{Digest, EconError, Json, Result};

pub const CLOSED_COPY_LIMIT: u64 = 64 * 1024 * 1024;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "CLOSED_COPY_UNVERIFIED",
    }
}

fn field<'a>(doc: &'a Json, name: &str) -> Result<&'a Json> {
    doc.get(name).ok_or_else(invalid)
}

/// The pin covers every input byte, including the original rule manifest
/// reference and the observations not derivable from the economic stream.
pub fn verify_closed_copy(bytes: &[u8], pin: Digest) -> Result<Json> {
    Ok(checked_closed_copy(bytes, pin)?.0)
}

/// Retain the read-only comparison for a subsequent publication check.
pub fn checked_closed_copy(bytes: &[u8], pin: Digest) -> Result<(Json, Comparison)> {
    if bytes.len() as u64 > CLOSED_COPY_LIMIT || Digest::of(bytes) != pin {
        return Err(invalid());
    }
    let doc =
        Json::parse_persisted_economic_state(std::str::from_utf8(bytes).map_err(|_| invalid())?)?;
    compare_closed(&doc, pin)
}

impl Comparison {
    /// Keep every field of the later stopped copy except its checkpoint.
    /// Reopen the candidate with the ordinary reader before returning it.
    /// The caller must separately authenticate the archived outside histories.
    pub fn forward_closed_copy(&self, current: &Self, latest: Json) -> Result<Json> {
        if Digest::of_json(field(&latest, "checkpoint")?).hex()
            != current.report.str_field("checkpoint")?
        {
            return Err(invalid());
        }
        let image = self.forward_checkpoint(current, field(&latest, "events")?)?;
        let expected = current.report.clone().set("checkpoint", Json::str(Digest::of_json(&image).hex()));
        let repaired = latest.set("checkpoint", image);
        let bytes = repaired.canonical_bytes();
        let (_, reread) = checked_closed_copy(&bytes, Digest::of(&bytes))?;
        if reread.report != expected {
            return Err(invalid());
        }
        Ok(repaired)
    }
}

/// Regenerate only a missing checkpoint on a private copy. The expected pin
/// belongs to the complete canonical copy captured before loss, never to the
/// repair request. No fallback to the opening or to an earlier writer.
pub fn rebuild_closed_copy(bytes: &[u8], pin: Digest) -> Result<Json> {
    if bytes.len() as u64 > CLOSED_COPY_LIMIT || pin == Digest::ZERO {
        return Err(invalid());
    }
    let request =
        Json::parse_persisted_economic_state(std::str::from_utf8(bytes).map_err(|_| invalid())?)?;
    request.config_fields(
        "checkpoint rebuild",
        &[
            "schema",
            "copy",
            "checkpoint_schema",
            "checkpoint_sequence",
            "line_ending",
        ],
    )?;
    let doc = field(&request, "copy")?;
    if request.str_field("schema")? != "myrmeon-closed-copy-rebuild/1"
        || doc.str_field("schema")? != "myrmeon-closed-copy/1"
        || doc.get("checkpoint") != Some(&Json::Null)
    {
        return Err(invalid());
    }
    let split = request.uint_field::<usize>("checkpoint_sequence")?;
    let schema = request.str_field("checkpoint_schema")?;
    let events = field(doc, "events")?.as_array().ok_or_else(invalid)?;
    let prefix = events.get(..split).ok_or_else(invalid)?;
    let mut core = read_checkpoint(field(doc, "opening")?)?;
    if core.seq() != 0 || core.last_event_id().is_some() {
        return Err(invalid());
    }
    for (index, row) in prefix.iter().enumerate() {
        let event = DomainEvent::from_json(row)?;
        if event.sequence != index as u64 + 1 || &event.logical_time.timeline_id != core.timeline()
        {
            return Err(invalid());
        }
        core = core.replay_owned_batch(std::slice::from_ref(&event))?;
    }
    let checkpoint = match schema {
        crate::CORE_STATE_SCHEMA => core.to_state_json(),
        "myrmeon-economic-recovery-image/3" => core.recovery_image()?,
        "myrmeon-economic-recovery-image/4" => core.compact_recovery_image()?,
        _ => return Err(invalid()),
    };
    let restored = doc.clone().set("checkpoint", checkpoint);
    let mut encoded = restored.canonical_bytes();
    // A capture written with println! includes the record terminator.
    // Recreate only the declared original framing, never strip or try alternatives.
    match request.config_str("line_ending")? {
        None => {}
        Some("LF") => encoded.push(b'\n'),
        Some("CRLF") => encoded.extend_from_slice(b"\r\n"),
        _ => return Err(invalid()),
    }
    if encoded.len() as u64 > CLOSED_COPY_LIMIT || Digest::of(&encoded) != pin {
        return Err(invalid());
    }
    // Both the complete replay and the repaired checkpoint plus tail must
    // reproduce the original sealed end. Export only a read-only envelope.
    let (checked, comparison) = compare_closed(&restored, pin)?;
    Ok(Json::object()
        .set("schema", Json::str("myrmeon-closed-copy-rebuilt/1"))
        .set("verification", checked)
        .set("checkpoint_sequence", Json::int(split as i64))
        .set("checkpoint_schema", Json::str(schema))
        .set("forward_comparison", comparison.report)
        .set("send_authority", Json::Bool(false)))
}

fn compare_closed(doc: &Json, pin: Digest) -> Result<(Json, Comparison)> {
    if doc.str_field("schema")? != "myrmeon-closed-copy/1" {
        return Err(invalid());
    }
    let opening = field(doc, "opening")?;
    let checkpoint = field(doc, "checkpoint")?;
    let events = field(doc, "events")?;
    let last = DomainEvent::from_json(
        events
            .as_array()
            .and_then(|rows| rows.last())
            .ok_or_else(invalid)?,
    )?;
    if last.event_type != DomainEventType::ShutdownBoundaryRecorded {
        return Err(invalid());
    }
    let supervisor = field(doc, "supervisor")?;
    let stop = field(doc, "stop")?;
    let proof = field(supervisor, "shutdown_boundary")?;
    let cut = &last.payload;
    let count = field(cut, "obligations")?
        .as_array()
        .ok_or_else(invalid)?
        .len();
    let reason = if count == 0 {
        "RECONCILED_SHUTDOWN"
    } else {
        "MAINTENANCE_HANDOFF_DURABLE_AND_WRITERS_STOPPED"
    };
    if supervisor.str_field("schema")? != "myrmeon-lane-status/1"
        || supervisor.str_field("state")? != "EXITED"
        || supervisor.str_field("launch_id")?.trim().is_empty()
        || supervisor.str_field("mode")? != "LIVE_CONTROLLED"
        || supervisor.str_field("shutdown_reason")? != reason
        || !supervisor.bool_field("shutdown_active")?
        || supervisor.str_field("shutdown_command_id")? != cut.str_field("shutdown_command_id")?
        || supervisor.str_field("scope")? != cut.str_field("scope")?
        || supervisor.str_field("boot_namespace")? != cut.str_field("boot_namespace")?
        || stop.str_field("schema")? != "myrmeon-stop-revoke/1"
        || stop.str_field("type")? != "STOP"
        || stop.str_field("writer_state")? != "LANE_GATE_CLOSED"
        || stop.str_field("mode")? != "LIVE_CONTROLLED"
        || stop.str_field("command_id")? != cut.str_field("stop_command_id")?
        || stop.str_field("reason")? != cut.str_field("stop_reason")?
        || proof.str_field("proof")? != "JOURNAL_BOUNDARY"
        || proof.str_field("phase")? != "SEALED"
        || proof.get("failure") != Some(&Json::Null)
        || proof.str_field("command_id")? != cut.str_field("shutdown_command_id")?
        || proof.str_field("stop_digest")? != Digest::of_json(stop).hex()
        || !proof.bool_field("writers_drained")?
        || !proof.bool_field("reports_drained")?
        || proof.uint_field::<u64>("sequence")? != last.sequence
        || proof.str_field("digest")? != last.event_id.hex()
        || proof.uint_field::<usize>("obligation_count")? != count
        || proof.uint_field::<u64>("gateway_facts")? != cut.uint_field::<u64>("gateway_facts")?
        || proof.uint_field::<u64>("venue_reports")? != cut.uint_field::<u64>("venue_reports")?
        || proof.int_field("accepted_reports")? != proof.int_field("venue_reports")?
    {
        return Err(invalid());
    }
    for key in [
        "scope",
        "boot_namespace",
        "writer_epoch",
        "writer_instance_id",
        "risk_domain",
        "auth_generation",
        "economic_stop_sequence",
    ] {
        if field(stop, key)? != field(cut, key)? {
            return Err(invalid());
        }
    }
    let config = field(opening, "config")?;
    let descriptor = field(config, "descriptor")?;
    if descriptor.str_field("mode")? != "LIVE_CONTROLLED"
        || stop.str_field("account_id")? != descriptor.str_field("account")?
    {
        return Err(invalid());
    }
    let pins = LegacyPins {
        opening: Digest::of_json(opening),
        configuration: Digest::of_json(config),
        checkpoint: Digest::of_json(checkpoint),
        journal: Digest::of_json(events),
        end_event: last.event_id,
        end_sequence: last.sequence,
        end_state: Digest::parse_hex(doc.str_field("end_state")?)?,
    };
    let frontiers = field(doc, "frontiers")?;
    let digest = |name: &str| Digest::parse_hex(frontiers.str_field(name)?);
    let manifest = digest("run_manifest")?;
    if manifest == Digest::ZERO {
        return Err(invalid());
    }
    let compared = compare_legacy_copy(
        pins,
        CopyFrontiers {
            boundary: Digest::of_json(supervisor),
            drained_through: proof.uint_field("sequence")?,
            worker: digest("worker")?,
            commands: digest("commands")?,
            authority: digest("authority")?,
            external_delivery: digest("external_delivery")?,
            published_checkpoints: digest("published_checkpoints")?,
        },
        opening,
        events,
        checkpoint,
    )?;
    let report = Json::object()
        .set("schema", Json::str("myrmeon-closed-copy-result/1"))
        .set("source", Json::str(pin.hex()))
        .set("run_manifest", Json::str(manifest.hex()))
        .set(
            "comparison",
            Json::str(Digest::of_json(compared.report()).hex()),
        )
        .set("sequence", Json::int(last.sequence as i64))
        .set("event", Json::str(last.event_id.hex()))
        .set("obligation_count", Json::int(count as i64))
        .set("send_authority", Json::Bool(false));
    Ok((report, compared))
}
