//! Controlled, leased Spot outage before the first economic event.
//! Neither an empty table nor the lack of a schema string is a proof by itself.
use super::*;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "unverified empty Spot Journal prefix",
    }
}

pub(crate) fn verified_zero(pg: &mut PgConnection, stream: &str, epoch: u64) -> Result<bool> {
    verified_empty_spot_stream(pg, stream, epoch, false)
}

// Bind the exact approved lease, including writer PID and start time, to the
// separately synced epoch record. Do not rely on a diagnostic status snapshot.
pub(crate) fn bind_owner(record: Json, owner: &Json) -> Json {
    record.set(
        "controlled_spot_owner",
        Json::str(Digest::of_json(owner).hex()),
    )
}

// The caller also compares the complete owner against the prior epoch record.
pub(crate) fn writer_matches(owner: &Json, epoch: u64, approved: Option<&str>) -> bool {
    let Some(pin) = approved else { return false };
    if owner.str_field("controlled_spot_config") != Ok(pin) {
        return false;
    }
    let Ok(writer) = owner.str_field("writer") else {
        return false;
    };
    let mut parts = writer.split('-');
    parts.next() == Some("gw")
        && parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .is_some_and(|pid| pid > 0)
        && parts.next() == Some(format!("e{epoch}").as_str())
        && parts
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|wall| wall > 0)
        && parts.next().is_none()
}

pub(crate) fn native_inputs_only(
    config: &RecoveryConfig,
    witness: Option<WitnessFile<'_>>,
) -> bool {
    config.replay_through_epoch.is_none()
        && witness.is_none_or(WitnessFile::reserved_only)
        && config
            .venue_tape
            .as_ref()
            .is_none_or(|path| matches!(path.try_exists(), Ok(false)))
}

pub(crate) fn qualifies(head: &Json, previous: u64) -> bool {
    previous > 0
        && head.uint_field::<u64>("last_epoch") == Ok(previous)
        && head.uint_field::<u64>("watermark_epoch") == Ok(previous)
        && head.get("first_event_schema") == Some(&Json::Null)
        && head.int_field("durable_prefix") == Ok(0)
        && head.str_field("durable_digest") == Ok(Digest::ZERO.hex().as_str())
        && head.bool_field("verified_empty_watermark") == Ok(true)
}

/// The sole allowed output is an unassigned, restricted account observation.
/// Propagate missing proof to the caller before advancing the writer lease.
pub(crate) fn quarantine(
    config: &RecoveryConfig,
    core: &mut EconomicCore,
    epoch: u64,
    clock: &AuthorityClockHandle,
    mut collect: impl FnMut(&EconomicCore) -> Result<NativeRecoveryReport>,
) -> Result<RecoveryOutcome> {
    if epoch < 2
        || core.seq() != 0
        || core.recovery_obligations().next().is_some()
        || !config
            .pg
            .host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        || config.stream_id
            != RecoveryConfig::stream_id_for_risk_domain(
                core.config().descriptor.risk_domain.as_str(),
            )
    {
        return Err(invalid());
    }
    let mut pg = PgConnection::connect(&config.pg).map_err(|_| invalid())?;
    if !verified_zero(&mut pg, &config.stream_id, epoch - 1)? {
        return Err(invalid());
    }
    let report = collect(core)?;
    let scan = report.unranged_spot.as_ref().ok_or_else(invalid)?;
    if !report.order_coverage_complete
        || !report.orders.is_empty()
        || !report.evidence.trades.is_empty()
        || !report.evidence.terminals.is_empty()
        || !report.evidence.close_activations.is_empty()
        || report.evidence.account.is_none()
        || report.issues != ["SPOT_OPEN_SET_MISMATCH"]
        || !verified_zero(&mut pg, &config.stream_id, epoch - 1)?
    {
        return Err(invalid());
    }
    let mono = clock.now();
    let logical = LogicalTime::new(
        TimelineId::new(config.timeline.clone())?,
        clock.utc_now_ns(),
    );
    core.set_stream_epoch(epoch);
    if !core.observe_empty_prefix_spot_inventory(epoch - 1, scan, &logical, &mono)?
        || core.seq() != 1
        || core.external_order_obligations().len() == 0
        || !core.has_unresolved_settlement()
    {
        return Err(invalid());
    }
    let mut blocked = RecoveryOutcome::blocked(
        "EMPTY_SPOT_PREFIX_QUARANTINED",
        ReplayOutcome::default(),
        ReconciliationOutcome::not_attempted(),
    );
    blocked.diagnostics = blocked
        .diagnostics
        .set("current_epoch", Json::int(epoch as i64))
        .set("stream_id", Json::str(&config.stream_id))
        .set(
            "verified_empty_watermark_epoch",
            Json::int((epoch - 1) as i64),
        )
        .set("durable_prefix", Json::int(0))
        .set("durable_digest", Json::str(Digest::ZERO.hex()))
        .set("correction_end", Json::int(core.seq() as i64))
        .set("account_authority", Json::str("NATIVE_READ_ONLY"))
        .set(
            "external_order_count",
            Json::int(core.external_order_obligations().len() as i64),
        )
        .set("liability_recovered", Json::Bool(false))
        .set("narrow_personal_recovery_eligible", Json::Bool(false))
        .set("can_recheck_personal", Json::Bool(false))
        .set(
            "recovery_proof",
            Json::object()
                .set("local_order_coverage", Json::Bool(false))
                .set("reverse_inventory", Json::Bool(false))
                .set("account_history", Json::Bool(false)),
        );
    Ok(blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_empty_spot_requires_explicit_matching_zero_watermark() {
        let head = Json::object()
            .set("last_epoch", Json::int(1))
            .set("watermark_epoch", Json::int(1))
            .set("first_event_schema", Json::Null)
            .set("durable_prefix", Json::int(0))
            .set("durable_digest", Json::str(Digest::ZERO.hex()));
        assert!(!qualifies(&head, 1));
        let head = head.set("verified_empty_watermark", Json::Bool(true));
        assert!(qualifies(&head, 1));
        assert!(!qualifies(&head, 2));
        for (key, bad) in [
            ("verified_empty_watermark", Json::Bool(false)),
            ("first_event_schema", Json::str("unknown")),
            ("durable_prefix", Json::int(1)),
            ("durable_digest", Json::str(Digest::of(b"event").hex())),
            ("last_epoch", Json::int(0)),
            ("watermark_epoch", Json::int(0)),
        ] {
            assert!(!qualifies(&head.clone().set(key, bad), 1), "{key}");
        }
    }
}
