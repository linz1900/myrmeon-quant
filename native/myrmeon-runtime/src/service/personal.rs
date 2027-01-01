use super::*;
use myrmeon_core::event::{DomainEvent, DomainEventType};
use myrmeon_platform::pg::{quote_literal, PgConnection};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<String>,
    reasons: BTreeMap<String, String>,
    restored: bool,
    #[cfg(test)]
    pub(super) fixed_clock: Option<myrmeon_core::time::FixedAuthorityClock>,
    maintenance: Option<Json>,
    registration_seq: BTreeMap<InstrumentId, u64>,
}

fn denied() -> EconError {
    EconError::Unsupported("PERSONAL_REQUEST_INVALID")
}

pub(super) fn maintenance_fields(
    record: &Json,
    risk_domain: &str,
    auth_generation: u64,
    stop_sequence: u64,
    binding: Option<Digest>,
) -> bool {
    record.str_field("schema") == Ok("myrmeon-stop-revoke/1")
        && record.str_field("risk_domain") == Ok(risk_domain)
        && record.int_field("auth_generation").ok()
            == i64::try_from(auth_generation).ok()
        && record.int_field("economic_stop_sequence").ok()
            == i64::try_from(stop_sequence).ok()
        && match binding {
            None => record.str_field("reason").is_ok_and(|r| r.starts_with("maintenance-upgrade-")),
            Some(digest) => record.str_field("reason") == Ok(EconomicCore::P1_SWITCH_REASON)
                && record.str_field("writer_state") == Ok("LANE_GATE_CLOSED")
                && record.str_field("command_id").ok().and_then(|s| s.strip_prefix("p1-"))
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                && Digest::of_json(record) == digest,
        }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DurableMaintenance {
    ActiveStop { stop_sequence: u64 },
    Ended {
        end_sequence: u64,
        stop_sequence: u64,
        reason: String,
        binding: Option<Digest>,
        auth_generation: u64,
    },
}

fn classify_durable_maintenance(
    events: &[DomainEvent],
    risk_domain: &str,
    durable: u64,
) -> std::result::Result<Option<DurableMaintenance>, ()> {
    for event in events {
        if event.domain_id.as_str() != risk_domain
            || event.sequence == 0 || event.sequence > durable
            || !matches!(
                event.event_type,
                DomainEventType::StopEffective | DomainEventType::PersonalMaintenanceEnded
            )
        {
            return Err(());
        }
    }
    let Some(latest) = events.first() else {
        return Ok(None);
    };
    if latest.event_type == DomainEventType::StopEffective {
        return Ok(Some(DurableMaintenance::ActiveStop { stop_sequence: latest.sequence }));
    }
    if latest.event_type != DomainEventType::PersonalMaintenanceEnded || events.len() != 2 {
        return Err(());
    }
    let stop = &events[1];
    if stop.event_type != DomainEventType::StopEffective
        || stop.sequence >= latest.sequence
        || latest.payload.uint_field::<u64>("stop_sequence").map_err(|_| ())? != stop.sequence
        || latest.payload.uint_field::<u64>("auth_generation").map_err(|_| ())? != stop.auth_generation
        || latest.auth_generation != stop.auth_generation
        || latest.payload.str_field("reason").map_err(|_| ())?
            != stop.payload.str_field("reason").map_err(|_| ())?
    {
        return Err(());
    }
    let reason = stop.payload.str_field("reason").map_err(|_| ())?.to_string();
    let binding = EconomicCore::maintenance_binding(&latest.payload).map_err(|_| ())?;
    Ok(Some(DurableMaintenance::Ended {
        binding,
        end_sequence: latest.sequence,
        stop_sequence: stop.sequence,
        reason,
        auth_generation: stop.auth_generation,
    }))
}

/// Read only the latest durable STOP/END pair from the Journal, under this stream.
/// A durable row alone is not enough: its domain, sequence, event identity and
/// payload must agree, and an END must be immediately preceded (among STOP/END
/// events) by the exact STOP_EFFECTIVE it names. A later STOP therefore wins.
fn durable_maintenance_for(
    config: &ServiceConfig,
    risk_domain: &str,
    durable: u64,
) -> std::result::Result<Option<DurableMaintenance>, ()> {
    if durable == 0 {
        return Ok(None);
    }
    let recovery = super::build_recovery_config(config).map_err(|_| ())?;
    let mut pg = PgConnection::connect(&recovery.pg).map_err(|_| ())?;
    let sql = format!(
        "SELECT sequence, epoch, event_id, event_type, payload::text \
         FROM myrmeon_journal.journal_events \
         WHERE stream_id = {} AND sequence <= {} \
           AND event_type IN ('STOP_EFFECTIVE','PERSONAL_MAINTENANCE_ENDED') \
         ORDER BY sequence DESC LIMIT 2",
        quote_literal(&recovery.stream_id),
        durable
    );
    let rows = pg.simple_query(&sql).map_err(|_| ())?;
    let mut events = Vec::with_capacity(rows.len());
    for row in &rows {
        let sequence = row.get(0).and_then(Option::as_deref)
            .and_then(|text| text.parse::<u64>().ok()).ok_or(())?;
        let epoch = row.get(1).and_then(Option::as_deref)
            .and_then(|text| text.parse::<u64>().ok()).ok_or(())?;
        let event_id = row.get(2).and_then(Option::as_deref).ok_or(())?;
        let event_type = row.get(3).and_then(Option::as_deref).ok_or(())?;
        let payload = row.get(4).and_then(Option::as_deref).ok_or(())?;
        let event = DomainEvent::from_json(&Json::parse(payload).map_err(|_| ())?)
            .map_err(|_| ())?;
        if event.sequence != sequence || event.stream_epoch != epoch
            || event.event_id.hex() != event_id || event.event_type.as_str() != event_type
            || event.domain_id.as_str() != risk_domain
            || sequence > durable
        {
            return Err(());
        }
        events.push(event);
    }
    classify_durable_maintenance(&events, risk_domain, durable)
}

fn durable_maintenance(rt: &Runtime) -> std::result::Result<Option<DurableMaintenance>, ()> {
    durable_maintenance_for(
        &rt.config,
        &rt.config.risk_domain,
        rt.journal.durable_prefix(),
    )
}

/// Root startup guard. True only when a personal owner has a durable
/// STOP_EFFECTIVE -> PERSONAL_MAINTENANCE_ENDED proof for the exact stop file
/// that is still awaiting its archive rename. Any read/query error is false.
pub(super) fn durable_maintenance_end_pending_archive(
    config: &ServiceConfig,
    core: &EconomicCore,
    durable_prefix: u64,
) -> bool {
    if !config.manual_orders_authorized()
        || core.is_stopped() || core.stop_reason().is_some()
    { return false; }
    let auth_generation = core.auth_generation();
    let Ok(Some(DurableMaintenance::Ended {
        end_sequence, stop_sequence, reason, binding, auth_generation: ended_auth,
    })) = durable_maintenance_for(config, &config.risk_domain, durable_prefix) else {
        return false;
    };
    if ended_auth != auth_generation || end_sequence == 0
        || end_sequence > durable_prefix || stop_sequence == 0
        || stop_sequence >= end_sequence || core.stop_sequence() != Some(stop_sequence)
    { return false; }
    let archive=config.stop_file.with_extension(format!("maintenance-{end_sequence}.json"));
    let (stop_exists, archive_exists) = match (
        config.stop_file.try_exists(), archive.try_exists(),
    ) {
        (Ok(stop), Ok(archive)) => (stop, archive),
        _ => return false,
    };
    if !stop_exists || archive_exists { return false; }
    let Ok(record)=jsonutil::load(&config.stop_file) else { return false; };
    maintenance_fields(&record, &config.risk_domain, auth_generation, stop_sequence, binding)
        && record.str_field("reason") == Ok(reason.as_str())
}

fn status(rt: &Runtime, id: &str) -> Result<Json> {
    let seq = rt.core().personal_sequence(id).ok_or_else(denied)?;
    // The status must identify the winning submission even before its Journal ACK.
    let digest = rt.core().personal_terms_digest(id).ok_or_else(denied)?;
    let durable = rt.journal.durable_prefix();
    let order_seq = rt.core().personal_order_sequence(id);
    let required = order_seq.unwrap_or(seq);
    if seq > durable {
        // ADMITTED and OrderInstalled are consecutive events. Never offer
        // withdrawal after admission, even if neither is durable yet.
        let waiting = rt.core().personal_request(id)
            .is_some_and(|row| row.str_field("request") == Ok("WAITING"));
        let barrier = if order_seq.is_some() {
            "INSTALLED_ORDER"
        } else if waiting {
            "REQUEST"
        } else {
            "REQUEST_TRANSITION"
        };
        return Ok(Json::object()
            .set("status", Json::str("OK"))
            .set("request_id", Json::str(id))
            .set("review_sha256", Json::str(digest.hex()))
            .set("journal_sequence", Json::int(durable as i64))
            .set("required_journal_sequence", Json::int(required as i64))
            .set("journal_barrier", Json::str(barrier))
            // Expose conditional withdrawal without publishing desktop actions
            // ahead of the existing durable activity-page cut.
            .set("withdrawable", Json::Bool(waiting))
            .set("phase", Json::str("REQUEST"))
            .set("state", Json::str("AWAITING_JOURNAL")));
    }
    let mut row = personal_gateway::status(rt, id)?;
    let waiting = row.str_field("request") == Ok("WAITING");
    if waiting {
        if let Some(reason) = rt.personal.reasons.get(id) {
            row = row.set("reason", Json::str(reason));
        }
    }
    Ok(row.set("review_sha256", Json::str(digest.hex()))
        .set("withdrawable", Json::Bool(waiting))
        .set("required_journal_sequence", Json::int(required as i64))
        .set("journal_barrier", if required > durable { Json::str("INSTALLED_ORDER") } else { Json::Null }))
}

fn request_now(rt: &Runtime) -> MonoTime {
    #[cfg(test)]
    if let Some(clock) = &rt.personal.fixed_clock {
        return clock.now();
    }
    rt.authority.now()
}

/// Only the owner may retire inherited waits. The pending queue is local to
/// this writer and retains its original terms and deadlines across reconnects.
pub(super) fn bootstrap(rt: &mut Runtime) -> Result<()> {
    if rt.personal.restored || !(rt.economic_restore_complete || rt.restore.personal_review_ready) || !rt.config.manual_orders_authorized() {
        return Ok(());
    }
    let mut inherited = rt.core().personal_waiting();
    inherited.retain(|id| !rt.personal.pending.contains(id));
    if !inherited.is_empty() {
        let mono = request_now(rt);
        let logical = rt.visible_time(&mono, None);
        for id in inherited {
            order_isolation::update_core(rt, |core|
                core.reject_personal_request(&id, "RESTART_REVIEW_REQUIRED", &logical, &mono))?;
            flush_core_events(rt);
        }
    }
    rt.personal.restored = true;
    Ok(())
}

const UNSENT_MATCHED: &str = "VERIFIED_UNSENT_ACCOUNT_MATCHED";

// Both the cold observation and the current input selection must agree.
// This is also rechecked on the second request after a maintenance end.
fn missing_exports_only(cfg: &Json, diagnostics: &Json) -> bool {
    diagnostics.bool_field("unsent_review_eligible") == Ok(true)
        && cfg.get("account_witness_sha256").is_none()
        && cfg.str_field("venue_tape").is_ok_and(|p| crate::venue::venue_history_absent(Path::new(p)))
        && cfg.str_field("account_witness").is_ok_and(|p|
            matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
}

// Only an explicit operator request can reopen a personal-only owner. No old intent is dispatched.
fn resume(rt: &mut Runtime, req: &Json, id: &str) -> Result<Json> {
    let reply = |state: &str| Ok(Json::object().set("status",Json::str("OK"))
        .set("request_id",Json::str(id)).set("state",Json::str(state)));
    if rt.shutdown.active() || rt.restore.epoch < 2 || req.int_field("epoch")? != rt.restore.epoch as i64
        || req.str_field("risk_domain")? != rt.config.risk_domain.as_str()
        || !rt.stopped || !matches!(rt.send_control,"PARENT_STOP"|"AWAITING_SEND_GRANT")
        || rt.restore.durable_digest.is_none() || rt.restore.diagnostics.is_none()
    { return reply("RECOVERY_SCOPE_BLOCKED"); }
    if rt.gateway_disconnected || rt.backpressure || rt.historical_read_pending
        || rt.shutdown.reports_pending() || rt.shutdown.rejected_input()
        || journal_admission_blocked(rt) || rt.journal.durable_prefix()!=rt.core().seq()
        || !rt.protection.restart_matched(rt)
    { return reply("WAITING_FOR_ACCOUNT_AND_JOURNAL"); }
    if rt.restore.personal_liability_only && !rt.config.managed_personal_resource_scope() {
        return reply("VENUE_RECONCILIATION_REQUIRED");
    }
    if rt.restore.personal_review_ready {
        if !order_isolation::current(rt) || protection::prepare_personal_review(rt).is_err() {
            return reply("WAITING_FOR_ACCOUNT_AND_JOURNAL");
        }
    } else if order_isolation::candidate(&rt.config, &rt.restore) {
        return reply("WAITING_FOR_ACCOUNT_AND_JOURNAL");
    } else if !rt.economic_restore_complete || rt.restore.reason == UNSENT_MATCHED {
        let cfg=rt.config.recovery.as_ref().ok_or_else(denied)?;
        if !matches!(rt.restore.reason.as_str(),"VENUE_TAPE_NOT_CONFIGURED"|"VENUE_RECONCILIATION_INCOMPLETE"|UNSENT_MATCHED)
            || (!rt.economic_restore_complete && rt.restore.durable_prefix!=rt.core().seq())
            || !missing_exports_only(cfg, rt.restore.diagnostics.as_ref().ok_or_else(denied)?)
            || rt.core().external_order_obligations().len()!=0 || rt.core().client_range_head().is_some()
            || rt.core().has_pending_prediction_redemptions() || rt.core().held_historical_input().is_some()
            || rt.core().orders().any(|(_,o)|o.state!=myrmeon_core::oms::OrderState::ProvenNotSent)
            || rt.core().pending_installations()!=0 || rt.core().pending_fill_count()!=0
            || rt.core().has_unresolved_settlement()
        { return reply("VENUE_RECONCILIATION_REQUIRED"); }
        let view=responsibility::view(rt,None,None);
        if view.int_field("position_count")?!=0 || view.int_field("order_count")?!=0
            || !view.get("reserved").and_then(Json::as_array).is_some_and(|v|v.is_empty())
        {return reply("OPEN_RESPONSIBILITIES");}
        rt.core_mut().set_stream_epoch(req.uint_field("epoch")?);
        rt.restore.reconciled_in_memory=true;
        rt.restore.restore_complete=true;
        rt.restore.reason=UNSENT_MATCHED.into();
        rt.economic_restore_complete=true;
    }
    if rt.send_control=="PARENT_STOP" {
        let auth_generation = rt.core().auth_generation();
        let proof = match durable_maintenance(rt) {
            Ok(proof) => proof,
            Err(()) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
        };
        match proof {
            Some(DurableMaintenance::Ended {
                end_sequence, stop_sequence, reason, binding, auth_generation: ended_auth,
            }) => {
                if ended_auth != auth_generation
                    || rt.core().is_stopped() || rt.core().stop_reason().is_some()
                    || rt.core().stop_sequence() != Some(stop_sequence)
                { return reply("STOP_CHANGED"); }
                // The exact end event supplies the archive name. Never derive it from the
                // current head: unrelated events after the end must not change the proof.
                let archive=rt.config.stop_file.with_extension(format!("maintenance-{end_sequence}.json"));
                let (stop_exists, archive_exists) = match (
                    rt.config.stop_file.try_exists(), archive.try_exists(),
                ) {
                    (Ok(stop), Ok(archive)) => (stop, archive),
                    _ => return reply("STOP_EVIDENCE_UNAVAILABLE"),
                };
                let record = match (stop_exists, archive_exists) {
                    (true, false) => match jsonutil::load(&rt.config.stop_file) {
                        Ok(record) => record,
                        Err(_) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
                    },
                    (false, true) => match jsonutil::load(&archive) {
                        Ok(record) => record,
                        Err(_) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
                    },
                    (true, true) => return reply("STOP_CHANGED"),
                    (false, false) => return reply("STOP_REMAINS_ACTIVE"),
                };
                if !maintenance_fields(
                    &record, &rt.config.risk_domain, auth_generation, stop_sequence, binding,
                ) || record.str_field("reason") != Ok(reason.as_str())
                { return reply("STOP_REMAINS_ACTIVE"); }
                if rt.personal.maintenance.as_ref().is_some_and(|original| record != *original) {
                    return reply("STOP_CHANGED");
                }
                if stop_exists {
                    if std::fs::rename(&rt.config.stop_file, &archive).is_err() {
                        return reply("STOP_EVIDENCE_UNAVAILABLE");
                    }
                }
                rt.personal.maintenance=None;
            }
            Some(DurableMaintenance::ActiveStop { stop_sequence }) => {
                let stop_exists = match rt.config.stop_file.try_exists() {
                    Ok(exists) => exists,
                    Err(_) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
                };
                if !stop_exists { return reply("STOP_REMAINS_ACTIVE"); }
                let record = match jsonutil::load(&rt.config.stop_file) {
                    Ok(record) => record,
                    Err(_) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
                };
                let binding = if let Some(value) = req.get("maintenance_stop_sha256") {
                    let digest = Digest::of_json(&record);
                    if value.as_str() != Some(digest.hex().as_str()) { return reply("STOP_CHANGED"); }
                    Some(digest)
                } else { None };
                let record_sequence=record.int_field("economic_stop_sequence").ok()
                    .and_then(|value| u64::try_from(value).ok());
                if !rt.core().is_stopped()
                    || record_sequence != Some(stop_sequence)
                    || rt.core().stop_sequence() != Some(stop_sequence)
                    || rt.core().stop_reason() != record.str_field("reason").ok()
                    || rt.core().active_stop_command_id().is_some_and(|id|
                        record.str_field("command_id") != Ok(id)
                            || rt.core().stop_command(id).map(|c| c.0) != Some(rt.config.scope.as_str()))
                    || rt.shutdown.stop_record.as_ref().is_some_and(|saved| saved != &record)
                    || rt.stop_durability == Some(false)
                    || !maintenance_fields(
                        &record, &rt.config.risk_domain, auth_generation, stop_sequence, binding,
                    )
                { return reply("STOP_REMAINS_ACTIVE"); }
                if rt.personal.maintenance.as_ref().is_some_and(|original| record != *original) {
                    return reply("STOP_CHANGED");
                }
                let mono=rt.authority.now();
                let logical=rt.visible_time(&mono,None);
                if rt.core_mut().end_personal_maintenance(&logical,&mono,binding).is_err() {
                    return reply("STOP_REMAINS_ACTIVE");
                }
                rt.personal.maintenance=Some(record);
                flush_core_events(rt);
                return reply("WAITING_FOR_ACCOUNT_AND_JOURNAL");
            }
            None => return reply("STOP_REMAINS_ACTIVE"),
        }
    }
    let stop_exists = match rt.config.stop_file.try_exists() {
        Ok(exists) => exists,
        Err(_) => return reply("STOP_EVIDENCE_UNAVAILABLE"),
    };
    if stop_exists || rt.core().is_stopped()
        || !rt.personal.pending.is_empty() || !rt.core().personal_waiting().is_empty()
    {return reply("STOP_REMAINS_ACTIVE");}
    rt.gateway.resume();
    rt.stopped=false;
    rt.send_control="AUTHORIZED";
    rt.stop_durability=None;
    rt.shutdown.stop_record=None;
    capital::refresh_risk_fence(rt);
    // A blocked initial restore stops startup before the market readers.
    // Publish only this writer's own readiness after explicit recovery.
    if let Ok(ready) = jsonutil::load(&rt.config.ready_file) {
        if ready.str_field("writer_instance_id") == Ok(rt.writer_instance_id.as_str())
            && ready.int_field("pid") == Ok(i64::from(std::process::id()))
            && ready.int_field("restore_epoch") == Ok(rt.restore.epoch as i64)
        {
            rt.diagnostics.snapshot(rt.config.ready_file.clone(),
                &rt.restore.with_proof(recovery_review::project(rt, ready)).set("status", Json::str("READY")).set("stopped", Json::Bool(false))
                    .set("economic_restore_complete", Json::Bool(rt.economic_restore_complete))
                    .set("reconciled_in_memory", Json::Bool(rt.restore.reconciled_in_memory))
                    .set("restore_reason", Json::str(&rt.restore.reason)));
        }
    }
    write_status(rt);
    reply("READY")
}

// Project only reviewed display fields. Never use the current market, another
// order or the full market_spec to describe a request.
fn original_terms(rt: &Runtime, id: &str) -> Option<Json> {
    let terms = rt.core().personal_terms(id)?;
    let order = terms.get("order")?;
    let mut out = Json::object();
    for field in ["venue", "product", "instrument", "side", "order_type", "time_in_force",
                  "price", "quantity", "quantity_kind", "max_order", "reduce_only", "fee_upper_bps"] {
        if let Some(value) = order.get(field) {
            out = out.set(field, value.clone());
        }
    }
    for field in ["deadline_ns", "wait_policy"] {
        if let Some(value) = terms.get(field) {
            out = out.set(field, value.clone());
        }
    }
    Some(out)
}

/// Read-only account activity from the Core's personal request index and linked order
/// views. It never reads desktop receipts or dispatches work. A page is bound
/// to one economic revision.
fn account_activity(rt: &Runtime, req: &Json, id: &str) -> Result<Json> {
    if req.str_field("account_id")? != rt.config.account { return Err(denied()); }
    let limit = match req.get("limit") {
        None => 25usize,
        Some(value) => {
            let limit = value.as_i64().ok_or_else(denied)?;
            if !(1..=50).contains(&limit) { return Err(denied()); }
            limit as usize
        }
    };
    let cursor = match req.get("cursor") {
        None => None,
        Some(value) => Some(value.as_str().ok_or_else(denied)?.to_owned()),
    };
    let pending_only = match req.get("pending_only") {
        None => false,
        Some(Json::Bool(value)) => *value,
        _ => return Err(denied()),
    };
    // A journal ACK can make a pending request actionable without a new
    // economic event. Invalidate older pages at either boundary.
    let revision = format!("{:x}-{:x}", rt.core().seq(), rt.journal.durable_prefix());
    let scope = Json::object()
        .set("account", Json::str(&rt.config.account))
        .set("environment", Json::str(rt.config.mode.as_str()))
        .set("venue", Json::str(&rt.config.venue_name))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("instrument", Json::str(&rt.config.instrument))
        .set("risk_domain", Json::str(&rt.config.risk_domain))
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set("writer_instance_id", Json::str(&rt.writer_instance_id));
    // Retained ACKs and installed requests can enter or leave review without
    // a new Core event. Pin those facts and the writer to the filtered cursor.
    let revision = if pending_only {
        let clients = order_isolation::missing_clients(rt);
        let pin = scope.clone().set("revision", Json::str(&revision))
            .set("pending_only", Json::Bool(true))
            .set("queue", personal_gateway::review_queue(rt))
            .set("retained", Json::array(clients.into_iter().map(Json::str).collect()));
        // The existing desktop cursor permits 100 bytes including the order ID.
        format!("p{}", &Digest::of_json(&pin).hex()[..32])
    } else { revision };
    let revision_json = Json::str(&revision);
    let mut after = None;
    if let Some(cursor) = cursor.as_deref() {
        let (cursor_revision, cursor_offset) = cursor.split_once(':').ok_or_else(denied)?;
        after = Some(cursor_offset);
        if cursor_revision != revision {
            return Ok(Json::object()
                .set("status", Json::str("OK"))
                .set("request_id", Json::str(id))
                .set("revision", revision_json.clone())
                .set("pending_only", Json::Bool(pending_only))
                .set("scope", scope)
                .set("requests", Json::array(Vec::new()))
                .set("orders", Json::array(Vec::new()))
                .set("unverified", Json::array(Vec::new()))
                .set("complete", Json::Bool(false))
                .set("reason", Json::str("REVISION_CHANGED"))
                .set("next_cursor", Json::Null)
                .set("observed_at_ns", Json::str(rt.authority.utc_now_ns().to_string())));
        }
    }
    let (page, next) = if pending_only {
        rt.core().account_activity_matching(after, limit,
            |request, strategy| personal_gateway::pending_review(rt, request, strategy))?
    } else {
        rt.core().account_activity_page(after, limit)?
    };
    let mut requests = Vec::with_capacity(page.len());
    let mut orders = Vec::new();
    let mut unverified = Vec::new();
    for (rank, (at, request_id, strategy_order)) in page.into_iter().enumerate() {
        if let Some(id) = strategy_order {
            let entry = rt.core().order(&id).ok_or_else(denied)?;
            // This is the owner at admission, even after a contract replacement.
            // Never substitute the current contract of the same strategy.
            let owner = rt.core().capital().order_owner(&id)
                .filter(|bound| bound.strategy == entry.strategy)
                .map_or(Json::Null, |bound| bound.to_json());
            orders.push(personal_gateway::activity_order(rt, entry, false)
                .set("_strategy_id", Json::str(entry.strategy.as_str()))
                .set("_capital_owner", owner)
                .set("_activity_rank", Json::int(rank as i64)));
            continue;
        }
        match status(rt, request_id) {
            Ok(status) => {
                if status.str_field("phase").ok()==Some("RECONCILIATION")
                    || status.str_field("order").ok()==Some("UNKNOWN")
                    || status.str_field("state").ok()==Some("UNKNOWN")
                {
                    unverified.push(Json::str(request_id));
                }
                if let Some(rows)=status.get("orders").and_then(Json::as_array) {
                    orders.extend(rows.iter().cloned().map(|order|
                        order.set("_request_id", Json::str(request_id))));
                }
                let actions=status.get("actions").cloned()
                    .unwrap_or_else(|| Json::array(Vec::new()));
                let mut row = status.set("available_actions", actions).set("_activity_ns", Json::str(at.to_string()));
                if let Some(terms) = original_terms(rt, request_id) {
                    row = row.set("original_terms", terms);
                }
                requests.push(row);
            }
            Err(_) => {
                unverified.push(Json::str(request_id));
                requests.push(Json::object()
                    .set("_activity_ns", Json::str(at.to_string()))
                    .set("request_id", Json::str(request_id))
                    .set("state", Json::str("UNKNOWN"))
                    .set("reason", Json::str("STATUS_UNAVAILABLE"))
                    .set("write", Json::str("UNKNOWN"))
                    .set("liability", Json::str("UNKNOWN"))
                    .set("available_actions", Json::array(Vec::new())));
            }
        }
    }
    let next_cursor = next.map(|key| format!("{revision}:{key}"));
    let complete = rt.economic_restore_complete && next_cursor.is_none() && unverified.is_empty();
    let reason = if !rt.economic_restore_complete {
        Json::str("ACCOUNT_RECONCILIATION_INCOMPLETE")
    } else if !unverified.is_empty() {
        Json::str("SOME_REQUESTS_NEED_REVIEW")
    } else if next_cursor.is_some() {
        Json::str("MORE_REQUESTS")
    } else {
        Json::Null
    };
    Ok(Json::object()
        .set("status", Json::str("OK"))
        .set("request_id", Json::str(id))
        .set("revision", revision_json)
        .set("pending_only", Json::Bool(pending_only))
        .set("scope", scope)
        .set("requests", Json::array(requests))
        .set("orders", Json::array(orders))
        .set("unverified", Json::array(unverified))
        .set("complete", Json::Bool(complete))
        .set("reason", reason)
        .set("next_cursor", next_cursor.map(Json::str).unwrap_or(Json::Null))
        .set("observed_at_ns", Json::str(rt.authority.utc_now_ns().to_string())))
}

fn transient(reason: &str) -> bool {
    matches!(reason,
        "AWAITING_ACCOUNT_SYNC" | "AWAITING_ACCOUNT_READY" | "AWAITING_ACCOUNT_RECHECK"
        | "AWAITING_MARKET" | "ACCOUNT_EVIDENCE_EXPIRED" | "ACCOUNT_RESOURCE_STALE"
        | "ACCOUNT_RESOURCE_UNOBSERVED" | "EXECUTION_BOOK_SOURCE_PENDING"
        | "EXECUTION_BOOK_SESSION_PENDING" | "EXECUTION_BOOK_CUT_PENDING"
        | "EXECUTION_BOOK_BASIS_PENDING" | "EXECUTION_BOOK_STALE"
        | "EXECUTION_BOOK_INCOMPLETE" | "PREDICTION_RESERVATION_UNVERIFIED"
        | "SPOT_RESERVATION_UNVERIFIED" | "MARGIN_RESERVATION_UNVERIFIED")
}

fn quote_reason(reason: &str) -> &'static str {
    match reason {
        "EXECUTION_BOOK_SOURCE_PENDING" => "EXECUTION_BOOK_SOURCE_PENDING",
        "EXECUTION_BOOK_SESSION_PENDING" => "EXECUTION_BOOK_SESSION_PENDING",
        "EXECUTION_BOOK_CUT_PENDING" => "EXECUTION_BOOK_CUT_PENDING",
        "EXECUTION_BOOK_BASIS_PENDING" => "EXECUTION_BOOK_BASIS_PENDING",
        "EXECUTION_BOOK_CLOSED" => "EXECUTION_BOOK_CLOSED",
        "EXECUTION_BOOK_STALE" => "EXECUTION_BOOK_STALE",
        "EXECUTION_BOOK_INCOMPLETE" => "EXECUTION_BOOK_INCOMPLETE",
        _ => "EXECUTION_BOOK_UNAVAILABLE",
    }
}

fn readiness_verdict(terms: &Json, reason: Option<&str>) -> &'static str {
    match reason {
        None => "READY",
        Some("EXECUTION_BOOK_UNAVAILABLE") => "UNKNOWN",
        Some(code) if transient(code) && EconomicCore::personal_wait_allowed(terms) => "WAITABLE",
        Some(_) => "BLOCKED",
    }
}

fn personal_risk_reason(rt: &Runtime, owner: &StrategyId, terms: &Json) -> Option<&'static str> {
    let reduction = rt.core().personal_reduction_available(owner, terms, None).unwrap_or(false);
    let restriction = rt.protection.personal_restriction(rt, owner, reduction);
    if !reduction && terms.get("order").is_some_and(|o| o.bool_field("reduce_only") == Ok(true))
        && restriction.is_none_or(transient)
    {
        return Some("REDUCTION_NOT_PROVEN");
    }
    restriction
}

fn spot_payment_exceeds_cap(order: &Json, reference: Price, cap: Cash) -> Result<bool> {
    // Fixed BASE market buys use the same rounded-up notional in core admission.
    Ok(reference.is_positive() && reference.mul_qty_ceil(Qty::parse(order.str_field("quantity")?)?)? > cap)
}

struct Preflight {
    preview: Json,
    reason: Option<&'static str>,
    can_prepare: bool,
    quote: Option<(Price, BTreeMap<InstrumentId, MarketCut>, Option<MarketTicket>)>,
}

fn preflight(rt: &Runtime, terms: &Json, at: i64, deadline: i64)
    -> Result<Preflight>
{
    let owner = StrategyId::new("desk-tickets")?;
    let order = terms.get("order").ok_or_else(denied)?;
    let symbol = InstrumentId::new(order.str_field("instrument")?)?;
    let independent = rt.venue_market.is_none()
        && rt.core().instrument_base(&symbol).is_some()
        && rt.core().personal_limit_independent(order)?;
    let (quote, market_reason) = if independent {
        (None, None)
    } else {
        match capital::personal_market::quote(rt, &symbol) {
            Ok(quote) => (Some(quote), None),
            Err(EconError::InvalidInput(code)) => (None, Some(quote_reason(&code))),
            Err(e) => return Err(e),
        }
    };
    let reference = quote.as_ref().map_or(Price::ZERO, |q| q.0);
    let control = if at >= deadline {
        Some("REQUEST_EXPIRED")
    } else if terms.uint_field::<u64>("authorization_generation")? != rt.core().auth_generation()
        || terms.int_field("policy_version")? != 1 {
        Some("AUTHORIZATION_CHANGED")
    } else if rt.stopped || rt.core().is_stopped() || rt.gateway.is_stopped() {
        Some("STOP_EFFECTIVE")
    } else if rt.gateway_disconnected {
        Some("GATEWAY_DISCONNECTED")
    } else if rt.backpressure {
        Some("SERVICE_BACKPRESSURE")
    } else if !matches!(rt.send_control, "AUTHORIZED" | "SCOPED_RESTART_AUTHORIZED")
        || rt.gateway.auth_generation() != rt.core().auth_generation() {
        Some("AUTHORITY_INVALIDATED")
    } else if journal_admission_blocked(rt) {
        Some(if EconomicCore::personal_wait_allowed(terms)
            && rt.core().personal_terms(terms.str_field("request_id")?) == Some(terms)
        {
            "AWAITING_JOURNAL"
        } else {
            "JOURNAL_UNAVAILABLE"
        })
    } else if rt.personal.registration_seq.get(&symbol)
        .is_some_and(|seq| *seq > rt.journal.durable_prefix()) {
        Some("AWAITING_JOURNAL")
    } else if !capital::personal_ready(rt) {
        Some("AWAITING_ACCOUNT_READY")
    } else {
        None
    };
    let dependency = rt.core().personal_placement_dependency(
        &owner, terms, &order_isolation::missing_clients(rt))?.or_else(|| {
            (order.str_field("side") == Ok("SELL"))
                .then(|| order_isolation::disposition_dependency(rt, &symbol)).flatten()
        });
    let protection = personal_risk_reason(rt, &owner, terms);
    let resources = super::protection::personal_terms_resource_deny(rt, &owner, terms, reference);
    let mut preview = Json::object();
    let mut budget_reason = None;
    if let Some((principal, fee, total)) = rt.core().personal_spot_buy_reserve(terms)? {
        let free = rt.core().ledger().strategy(&owner)
            .and_then(|_| rt.core().spendable_cash(&owner).ok());
        let limits = &rt.core().config().limits;
        preview = preview
            .set("budget", Json::str(principal.to_canonical()))
            .set("fee", Json::str(fee.to_canonical()))
            .set("reserve", Json::str(total.to_canonical()))
            .set("quote", Json::str(&rt.config.quote))
            .set("available", free.map(|v| Json::str(v.to_canonical())).unwrap_or(Json::Null));
        let exceeds_cap = if order.str_field("order_type")? == "MARKET" {
            spot_payment_exceeds_cap(order, reference, principal)?
        } else {
            order.config_str("max_order")?.map(Cash::parse).transpose()?.is_some_and(|cap| principal > cap)
        };
        budget_reason = if exceeds_cap
            || principal > limits.max_order_notional
            || principal > limits.max_in_flight_notional || principal < limits.min_order_notional
        {
            Some("RISK_LIMIT")
        } else if free.is_none() {
            Some("PERSONAL_BOOK_UNAVAILABLE")
        } else if free.is_some_and(|balance| balance < total) {
            Some("INSUFFICIENT_FUNDS")
        } else {
            None
        };
    }
    if rt.config.product == Product::Spot && budget_reason.is_none() {
        let core = rt.core();
        let book = core.ledger().strategy(&owner);
        if book.is_none() {
            budget_reason = Some("PERSONAL_BOOK_UNAVAILABLE");
        } else if order.str_field("side")? == "SELL" && core.instrument_base(&symbol).is_some()
            && !core.personal_reduction_available(&owner, terms, None)? {
            budget_reason = Some("INSUFFICIENT_INVENTORY");
        } else if let myrmeon_core::event::SpotFeePolicy::Third { asset, max_per_order } =
            &core.config().descriptor.spot_fees {
            if book.is_some_and(|b| b.assets.balance(asset).free < *max_per_order) {
                budget_reason = Some("INSUFFICIENT_FEE_ASSET");
            }
        }
    }
    // A missing observation cannot turn a definite rejection into permission to queue.
    let causes = [control, dependency, budget_reason, protection, resources, market_reason];
    let reason = causes.into_iter().flatten().find(|code| !transient(code))
        .or_else(|| causes.into_iter().flatten().next());
    // A new outcome cannot have an inventory observation until registration.
    // This permits a distinct market review only. The actual order keeps its
    // inventory denial, including on direct submission and at the gateway.
    let can_prepare_market = control.is_none() && dependency.is_none() && budget_reason.is_none() && protection.is_none()
        && market_reason == Some("EXECUTION_BOOK_SOURCE_PENDING")
        && (resources.is_none() || (resources == Some("ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN")
            && rt.config.product == Product::PredictionClaim && rt.core().instrument_base(&symbol).is_none()));
    Ok(Preflight { preview, reason, can_prepare: can_prepare_market, quote })
}

pub(super) fn dispatch(rt: &mut Runtime, msg: &Json) -> Result<Json> {
    if !rt.config.manual_orders_authorized()
        || msg.str_field("principal")? != "private-operator"
    {
        return Err(denied());
    }
    let req = msg.get("request").ok_or_else(denied)?;
    let id = req.str_field("request_id")?;
    let operation = req.str_field("operation")?;
    if operation == "RESUME_ACCOUNT" {return resume(rt,req,id);}
    if operation == "ACCOUNT_ACTIVITY" {return account_activity(rt,req,id);}
    if operation == "STATUS" && (rt.economic_restore_complete || rt.restore.personal_review_ready
        || order_isolation::candidate(&rt.config, &rt.restore)) {return status(rt,id);}
    if !rt.economic_restore_complete && !(rt.restore.personal_review_ready
        && matches!(operation, "CANCEL" | "WITHDRAW" | "PREVIEW" | "SUBMIT" | "PREPARE_MARKET"))
    {return Err(denied());}
    let mono = request_now(rt);
    let logical = if operation == "PREVIEW" {
        LogicalTime::new(rt.timeline.clone(), rt.projected_ticks(&mono))
    } else {
        rt.visible_time(&mono, None)
    };
    match operation {
        "CANCEL" => return personal_gateway::cancel(rt, msg),
        "RESOLVE_INVENTORY_GAP" | "DISPOSE_INVENTORY_GAP" => {
            return super::protection::inventory_gap_disposition(rt, msg);
        }
        "WITHDRAW" => {
            order_isolation::update_core(rt, |core| core.withdraw_personal_request(id, &logical, &mono))?;
            flush_core_events(rt);
        }
        op @ ("PREVIEW" | "PREPARE_MARKET" | "SUBMIT") => {
            let terms = req.get("terms").ok_or_else(denied)?;
            let deadline = rt.core().validate_personal_terms(terms)?;
            if terms.str_field("request_id")? != id {
                return Err(denied());
            }
            if op != "SUBMIT" && rt.core().personal_terms(id).is_some_and(|prior| prior != terms) {
                return Err(EconError::DuplicateConflict { key: id.into() });
            }
            if op == "PREPARE_MARKET" {
                let expected = capital::personal_market::review(rt, terms)?.ok_or_else(denied)?;
                if req.str_field("review_sha256")? != expected.hex() {
                    return Err(denied());
                }
                let order = terms.get("order").ok_or_else(denied)?;
                let symbol = InstrumentId::new(order.str_field("instrument")?)?;
                let Preflight { reason, can_prepare, .. } = preflight(rt, terms, logical.ticks_ns, deadline)?;
                let registered = rt.core().personal_markets().contains_key(&symbol);
                let pending = |rt: &Runtime| rt.personal.registration_seq.get(&symbol)
                    .is_some_and(|seq| *seq > rt.journal.durable_prefix());
                let reply = |status: &str| Json::object().set("request_id", Json::str(id))
                    .set("status", Json::str(status));
                if registered && pending(rt) {
                    return Ok(reply("MARKET_JOURNAL"));
                }
                if registered && capital::personal_market::subscribed(rt, &symbol) {
                    // Subscription is not a quote or permission to place an order.
                    return Ok(reply("MARKET_SUBSCRIBED"));
                }
                if !can_prepare {
                    return Err(EconError::Unsupported(reason.unwrap_or("REFRESH_ORDER_REVIEW")));
                }
                let before = rt.core().seq();
                let prepared = prepare_market(rt, terms, &symbol, &logical, &mono);
                if rt.core().seq() != before {
                    flush_core_events(rt);
                }
                let done = prepared?;
                return Ok(reply(if pending(rt) { "MARKET_JOURNAL" }
                    else if done { "MARKET_SUBSCRIBED" } else { "MARKET_CHECKING" }));
            }
            if op == "PREVIEW" {
                let Preflight { mut preview, reason: inventory_reason, can_prepare, .. } = preflight(rt, terms, logical.ticks_ns, deadline)?;
                if can_prepare {
                    let symbol = InstrumentId::new(terms.get("order").ok_or_else(denied)?.str_field("instrument")?)?;
                    if !capital::personal_market::subscribed(rt, &symbol) {
                        if let Some(key) = capital::personal_market::review(rt, terms)? {
                            preview = preview.set("market_review_sha256", Json::str(key.hex()));
                        }
                    }
                }
                let verdict = readiness_verdict(terms, inventory_reason);
                // The order-level verdict includes quantity, fee and capacity.
                // Keep component readiness distinct from that full PREVIEW.
                let readiness = super::protection::action_readiness(rt, terms)
                    .set("action_ready", Json::Bool(inventory_reason.is_none()))
                    .set("action_reason", inventory_reason.map(Json::str).unwrap_or(Json::Null));
                let observation = super::protection::resource_observation_stamp(rt);
                return Ok(preview
                    .set("status", Json::str("OK"))
                    .set("request_id", Json::str(id))
                    .set("review_sha256", Json::str(Digest::of_json(terms).hex()))
                    .set("verdict", Json::str(verdict))
                    .set("observed_at_ns", Json::str(rt.authority.utc_now_ns().to_string()))
                    .set("deadline_ns", Json::str(deadline.to_string()))
                    .set("wait_policy", Json::str(terms.str_field("wait_policy")?))
                    .set("allowed", Json::Bool(inventory_reason.is_none()))
                    .set(
                        "reason",
                        inventory_reason.map(Json::str).unwrap_or(Json::Null),
                    )
                    .set(
                        "observation_generation",
                        observation
                            .map(|stamp| Json::int(stamp.0 as i64))
                            .unwrap_or(Json::Null),
                    )
                    .set(
                        "observation_epoch",
                        observation
                            .map(|stamp| Json::int(stamp.1 as i64))
                            .unwrap_or(Json::Null),
                    )
                    .set(
                        "observation_sequence",
                        observation
                            .map(|stamp| Json::int(stamp.2 as i64))
                            .unwrap_or(Json::Null),
                    )
                    // Per-action readiness: sync success, named dependency
                    // assets, their evidence versions and the exact reason.
                    .set("readiness", readiness));
            }
            let new = rt.core().personal_terms(id).is_none();
            if new && rt.personal.pending.len() >= 1024 {
                return Err(EconError::Unsupported("REQUEST_QUEUE_FULL"));
            }
            // A duplicate is an observation. Never enqueue it again.
            if let Some(previous) = rt.core().personal_terms_digest(id) {
                let digest = Digest::of_json(terms);
                if req.str_field("review_sha256")? != digest.hex() { return Err(denied()); }
                if previous != digest {
                    return Err(EconError::DuplicateConflict { key: id.into() });
                }
                return status(rt, id);
            }
            if new {
                let Preflight { reason, .. } = preflight(rt, terms, logical.ticks_ns, deadline)?;
                if let Some(code) = reason {
                    if readiness_verdict(terms, reason) != "WAITABLE" {
                        return Err(EconError::Unsupported(code));
                    }
                }
            }
            let proof = Json::object()
                .set("request_id", Json::str(id))
                .set("terms_sha256", Json::str(req.str_field("review_sha256")?));
            order_isolation::update_core(rt, |core| core.submit_personal_request(terms, &proof, &logical, &mono))?;
            flush_core_events(rt);
            if new {
                rt.personal.pending.push_back(id.to_owned())
            }
        }
        _ => return Err(denied()),
    }
    status(rt, id)
}

fn prepare_market(rt: &mut Runtime, terms: &Json, symbol: &InstrumentId,
    logical: &LogicalTime, mono: &MonoTime) -> Result<bool> {
    let owner = StrategyId::new("desk-tickets")?;
    let before = rt.core().seq();
    let prepared = capital::personal_market::prepare(rt, terms, &owner, logical, mono);
    if rt.core().seq() > before {
        let seq = rt.core().seq();
        rt.personal.registration_seq.insert(symbol.clone(), seq);
    }
    prepared
}

fn step(
    rt: &mut Runtime,
    id: &str,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<Option<&'static str>> {
    if rt
        .core()
        .personal_request(id)
        .is_none_or(|j| j.str_field("request") != Ok("WAITING"))
    {
        return Ok(None);
    }
    let terms = rt.core().personal_terms(id).ok_or_else(denied)?.clone();
    let deadline = rt.core().validate_personal_terms(&terms)?;
    if logical.ticks_ns >= deadline {
        order_isolation::update_core(rt, |core| core.expire_personal_request(id, logical, mono))?;
        return Ok(None);
    }
    // Hard refusals (including STOP) take priority even while waiting for
    // durability. No market preparation or admission before the journal ack.
    let check = preflight(rt, &terms, logical.ticks_ns, deadline)?;
    if let Some(code) = check.reason {
        if code != "AWAITING_JOURNAL" && readiness_verdict(&terms, Some(code)) != "WAITABLE" {
            return Err(EconError::Unsupported(code));
        }
    }
    if rt.journal.durable_prefix() < rt.core().personal_sequence(id).ok_or_else(denied)? {
        return Ok(Some("AWAITING_JOURNAL"));
    }
    if matches!(check.reason, Some("AWAITING_ACCOUNT_READY" | "AWAITING_JOURNAL")) {
        return Ok(check.reason);
    }
    let book = StrategyId::new("desk-tickets")?;
    let symbol = InstrumentId::new(
        terms
            .get("order")
            .ok_or_else(denied)?
            .str_field("instrument")?,
    )?;
    if !prepare_market(rt, &terms, &symbol, logical, mono)? {
        return Ok(Some("AWAITING_MARKET"));
    }
    if rt
        .personal
        .registration_seq
        .get(&symbol)
        .is_some_and(|seq| *seq > rt.journal.durable_prefix())
    {
        return Ok(Some("AWAITING_JOURNAL"));
    }
    if check.reason.is_some() {
        return Ok(check.reason);
    }
    // A fresh admission emits both the ADMITTED transition and the installed order.
    if journal_admission_denial(rt, 1).is_some() {
        return Ok(Some("AWAITING_JOURNAL"));
    }
    let (price, books, ticket) = check.quote.unwrap_or_else(|| (Price::ZERO, BTreeMap::new(), None));
    if price.is_positive() && rt.config.spot_instruments.contains_key(symbol.as_str()) {
        order_isolation::spot_mark(rt, &symbol, price);
    }
    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
    let opening = super::spot_receipts::candidate(rt);
    if let Some(order) = order_isolation::update_core(rt, |core|
        core.admit_personal_request(id, &book, 1, price, &books, logical, mono))?
    {
        #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        super::spot_receipts::seal(rt, opening, std::slice::from_ref(&order));
        if let Some(cut) = books.get(&symbol) {
            rt.diagnostics.append(rt.config.status_file.with_extension("personal-timing.jsonl"),
                &Json::object().set("stage",Json::str("admission"))
                    .set("logical_order_id",Json::str(order.logical_order_id.hex()))
                    .set("book_available_at_ns",Json::int(cut.cut_ref.available_at_ns))
                    .set("book_original_deadline_ns",Json::int(cut.cut_ref.original_deadline_ns))
                    .set("order_created_ns",Json::int(logical.ticks_ns))
                    .set("admitted_mono_ns",Json::int(mono.ticks_ns))
                    .set("order_deadline_mono_ns",Json::int(order.deadline_mono_ns))
                    .set("remaining_at_admission_ns",Json::int(order.deadline_mono_ns.saturating_sub(mono.ticks_ns))));
        }
        if let Err(e) = personal_gateway::enqueue(rt, id, order, ticket) {
            rt.gateway_disconnected = true;
            return Err(e);
        }
    }
    Ok(None)
}

pub(super) fn advance(rt: &mut Runtime) {
    if !rt.config.manual_orders_authorized() || !(rt.economic_restore_complete || rt.restore.personal_review_ready) || bootstrap(rt).is_err() {
        return;
    }
    for _ in 0..rt.personal.pending.len().min(8) {
        let Some(id) = rt.personal.pending.pop_front() else {
            break;
        };
        let mono = request_now(rt);
        let logical = rt.visible_time(&mono, None);
        let result = step(rt, &id, &logical, &mono).and_then(|waiting| {
            if let Some(code) = waiting {
                if code != "AWAITING_JOURNAL"
                    && (!transient(code) || !rt.core().personal_terms(&id)
                        .is_some_and(EconomicCore::personal_wait_allowed))
                {
                    return Err(EconError::Unsupported(code));
                }
            }
            Ok(waiting)
        });
        flush_core_events(rt);
        match result {
            Ok(Some(reason)) => {
                rt.personal.reasons.insert(id.clone(), reason.to_owned());
                rt.personal.pending.push_back(id);
            }
            other => {
                rt.personal.reasons.remove(&id);
                if let Err(err) = other {
                    let reason = match &err {
                        EconError::Unsupported(s) => *s,
                        EconError::InvalidInput(s)
                            if s.len() <= 96
                                && s.bytes().all(|b| {
                                    b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit()
                                }) =>
                        {
                            s.as_str()
                        }
                        _ => "PERSONAL_ORDER_INVALID",
                    };
                    if order_isolation::update_core(rt, |core|
                        core.reject_personal_request(&id, reason, &logical, &mono)).is_err()
                    {
                        rt.gateway_disconnected = true;
                    }
                    flush_core_events(rt);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use myrmeon_core::ids::{LogicalRunId, RiskDomainId};
    use myrmeon_core::time::{LogicalTime, MonoTime, TimelineId};

    #[test]
    fn unsent_review_checks_both_absences_on_each_explicit_request() {
        let dir = std::env::temp_dir().join(format!("resume-unsent-{}-{}", std::process::id(), jsonutil::now_ns()));
        std::fs::create_dir(&dir).unwrap();
        let cfg = Json::object()
            .set("venue_tape", Json::str(dir.join("tape").to_str().unwrap()))
            .set("account_witness", Json::str(dir.join("account").to_str().unwrap()));
        let ok = Json::object().set("unsent_review_eligible", Json::Bool(true));
        assert!(missing_exports_only(&cfg, &ok));
        assert!(!missing_exports_only(&cfg, &Json::object()));
        assert!(!missing_exports_only(&cfg, &ok.clone().set("unsent_review_eligible", Json::Bool(false))));
        assert!(!missing_exports_only(&cfg.clone().set("account_witness_sha256", Json::str("a".repeat(64))), &ok));
        for name in ["tape", "tape.market-journal", "account"] {
            let path = dir.join(name);
            std::fs::write(&path, b"new evidence").unwrap();
            assert!(!missing_exports_only(&cfg, &ok));
            std::fs::rename(&path, dir.join(format!("{name}.retained"))).unwrap();
        }
    }

    fn stop_record() -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-stop-revoke/1"))
            .set("risk_domain", Json::str("risk-test"))
            .set("reason", Json::str("maintenance-upgrade-test"))
            .set("auth_generation", Json::int(4))
            .set("economic_stop_sequence", Json::int(5))
    }

    fn stop_payload(reason: &str, auth_generation: u64) -> Json {
        Json::object()
            .set("reason", Json::str(reason))
            .set("auth_generation", Json::int(auth_generation as i64))
    }

    fn control_event(
        sequence: u64,
        event_type: DomainEventType,
        payload: Json,
        auth_generation: u64,
    ) -> DomainEvent {
        DomainEvent::issue(
            RiskDomainId::new("risk-test").unwrap(),
            1,
            sequence,
            event_type,
            payload,
            None, None, None, None,
            LogicalRunId::new("run-test").unwrap(),
            auth_generation,
            0,
            Vec::new(),
            LogicalTime::new(TimelineId::new("tl-test").unwrap(), sequence as i64 * 10),
            MonoTime::new("boot-test", sequence as i64 * 10),
            "test",
        )
    }

    fn ended(reason: &str, auth_generation: u64, stop_sequence: u64) -> DomainEvent {
        control_event(
            6,
            DomainEventType::PersonalMaintenanceEnded,
            stop_payload(reason, auth_generation)
                .set("stop_sequence", Json::int(stop_sequence as i64)),
            auth_generation,
        )
    }

    #[test]
    fn t07_market_preview_checks_rounded_up_payment_at_the_current_quote() {
        let order = Json::object().set("quantity", Json::str("0.02"));
        let cap = Cash::parse("50").unwrap();
        assert!(!spot_payment_exceeds_cap(&order, Price::parse("2500").unwrap(), cap).unwrap());
        for price in ["2500.00000001", "3000"] {
            assert!(spot_payment_exceeds_cap(&order, Price::parse(price).unwrap(), cap).unwrap());
        }
    }

    #[test]
    fn maintenance_record_requires_exact_domain_generation_and_sequence() {
        let record = stop_record();
        assert!(maintenance_fields(&record, "risk-test", 4, 5, None));
        assert!(!maintenance_fields(&record, "other-risk", 4, 5, None));
        assert!(!maintenance_fields(&record, "risk-test", 3, 5, None));
        assert!(!maintenance_fields(&record, "risk-test", 4, 6, None));
        assert!(!maintenance_fields(
            &record.clone().set("auth_generation", Json::Null), "risk-test", 4, 5, None
        ));
        assert!(!maintenance_fields(
            &record.clone().set("reason", Json::str("user-emergency")),
            "risk-test", 4, 5, None
        ));
    }

    #[test]
    fn candidate_switch_requires_the_reviewed_stop_for_resume_and_replay() {
        let reason = "P1 candidate version switch";
        let record = stop_record().set("reason", Json::str(reason))
            .set("writer_state", Json::str("LANE_GATE_CLOSED"))
            .set("command_id", Json::str("p1-0123456789abcdef0123456789abcdef"));
        let binding = Some(Digest::of_json(&record));
        assert!(!maintenance_fields(&record, "risk-test", 4, 5, None));
        assert!(!maintenance_fields(&record, "risk-test", 4, 5, Some(Digest::ZERO)));
        assert!(maintenance_fields(&record, "risk-test", 4, 5, binding));
        for field in ["command_id", "writer_state", "reason", "scope"] {
            let changed = record.clone().set(field, Json::str("other"));
            assert!(!maintenance_fields(&changed, "risk-test", 4, 5, binding));
        }
        for r in ["operator stop", "user-emergency", reason] {
            let stop = control_event(5, DomainEventType::StopEffective, stop_payload(r, 4), 4);
            let mut events = [ended(r, 4, 5), stop];
            assert!(classify_durable_maintenance(&events, "risk-test", 6).is_err());
            events[0].payload = events[0].payload.clone().set("maintenance_stop_sha256", Json::str(binding.unwrap().hex()));
            let result = classify_durable_maintenance(&events, "risk-test", 6);
            if r == reason {
                assert!(matches!(result, Ok(Some(DurableMaintenance::Ended { binding: b, .. })) if b == binding));
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn durable_end_requires_the_exact_prior_maintenance_stop() {
        let stop = control_event(
            5, DomainEventType::StopEffective,
            stop_payload("maintenance-upgrade-test", 4), 4,
        );
        let history = vec![ended("maintenance-upgrade-test", 4, 5), stop];
        assert_eq!(
            classify_durable_maintenance(&history, "risk-test", 6).unwrap(),
            Some(DurableMaintenance::Ended {
                end_sequence: 6,
                stop_sequence: 5,
                reason: "maintenance-upgrade-test".into(),
                binding: None,
                auth_generation: 4,
            })
        );
        // The proof sequence must be durable, not merely present in an event list.
        assert!(classify_durable_maintenance(&history, "risk-test", 5).is_err());
        let wrong_stop = control_event(
            5, DomainEventType::StopEffective,
            stop_payload("maintenance-upgrade-test", 4), 4,
        );
        let wrong_end = ended("maintenance-upgrade-test", 4, 4);
        assert!(classify_durable_maintenance(&[wrong_end, wrong_stop], "risk-test", 6).is_err());
        let missing_stop = vec![ended("maintenance-upgrade-test", 4, 5)];
        assert!(classify_durable_maintenance(&missing_stop, "risk-test", 6).is_err());
        let bad_domain = vec![
            ended("maintenance-upgrade-test", 4, 5),
            control_event(
                5, DomainEventType::StopEffective,
                stop_payload("maintenance-upgrade-test", 4), 4,
            ),
        ];
        assert!(classify_durable_maintenance(&bad_domain, "other-risk", 6).is_err());
    }

    #[test]
    fn later_or_non_maintenance_stop_cannot_be_a_maintenance_end() {
        let later_stop = vec![control_event(
            8, DomainEventType::StopEffective,
            stop_payload("maintenance-upgrade-test", 4), 4,
        )];
        assert_eq!(
            classify_durable_maintenance(&later_stop, "risk-test", 8).unwrap(),
            Some(DurableMaintenance::ActiveStop { stop_sequence: 8 })
        );
        let emergency_stop = control_event(
            5, DomainEventType::StopEffective, stop_payload("user-emergency", 4), 4,
        );
        let emergency_end = ended("user-emergency", 4, 5);
        assert!(classify_durable_maintenance(&[emergency_end, emergency_stop], "risk-test", 6).is_err());
    }
}
