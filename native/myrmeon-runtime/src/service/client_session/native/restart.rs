//! Scoped restart of an exact installed strategy after an upgrade STOP.
//! Allocation, the maintenance end and authority are three separate facts.
use super::{Session, Runtime, ServiceConfig, EconomicCore, Digest, DomainEvent, Json,
    AuthorityClock, jsonutil, flush_core_events};
use crate::service::{fresh_execution_source, install_scoped_restart, journal_admission_blocked,
    personal, shutdown};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy)]
pub(in crate::service) struct Pending {
    end: u64,
    sequence: u64,
    event: Digest,
    stop: Digest,
    worker: u64,
    manifest: Digest,
    program: Digest,
    next: u64,
    expires: i64,
}

fn matching_stop(c: &ServiceConfig, core: &EconomicCore, row: &Json) -> Option<u64> {
    let sequence = core.stop_sequence()?;
    let command = core.active_stop_command_id()?;
    let (epoch, generation, boot) = core.stop_command_owner(command)?;
    let reason = core.stop_reason()?;
    (core.is_stopped() && reason.starts_with("maintenance-upgrade-")
        && generation == core.auth_generation() && sequence > 0
        && core.stop_command(command)?.0 == c.scope.as_str()
        && personal::maintenance_fields(row, &c.risk_domain, generation, sequence, None)
        && row.str_field("reason").ok()? == reason
        && row.str_field("command_id").ok()? == command
        && row.str_field("mode").ok()? == c.mode.as_str()
        && row.str_field("scope").ok()? == c.scope.as_str()
        && row.str_field("account_id").ok()? == c.account
        && row.str_field("writer_state").ok()? == "LANE_GATE_CLOSED"
        && row.uint_field::<u64>("writer_epoch").ok()? == epoch
        && row.str_field("boot_namespace").ok()? == boot
        && Digest::parse_hex(row.str_field("writer_instance_id").ok()?).ok()? != Digest::ZERO)
        .then_some(epoch)
}

pub(in crate::service) fn legacy_writer(c: &ServiceConfig, core: &EconomicCore) -> Option<String> {
    let row = jsonutil::load(&c.stop_file).ok()?;
    if matching_stop(c, core, &row)? != 1 { return None; }
    Some(row.str_field("writer_instance_id").ok()?.to_owned())
}

pub(in crate::service) fn maintenance(rt: &Runtime) -> Option<Digest> {
    if rt.send_control != "PARENT_STOP" || !rt.stopped || !rt.gateway.is_stopped()
        || !rt.restart_grants.is_empty() || !shutdown::stop_durable(rt)
        || rt.stop_durability != Some(true) || rt.gateway.auth_generation() != rt.core().auth_generation()
    { return None; }
    let row = rt.shutdown.stop_record.as_ref()?;
    if matching_stop(&rt.config, rt.core(), row)?.checked_add(1)? != rt.restore.epoch
        || &jsonutil::load(&rt.config.stop_file).ok()? != row
    { return None; }
    Some(Digest::of_json(row))
}

pub(in crate::service) fn begin(rt: &mut Runtime, stop: Digest, worker: u64, manifest: Digest,
    program: Digest, next: u64, expires: i64) -> bool {
    let Session::NativeConfirmed(end) = rt.client_session else { return false };
    if maintenance(rt) != Some(stop) || rt.authority.utc_now_ns() >= expires
        || !shutdown::durable_head(rt) || super::limit(&rt.config, end, 1).is_none()
    { return false; }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    if rt.core_mut().end_personal_maintenance(&logical, &mono, None).is_err() { return false; }
    let sequence = rt.core().seq();
    let Some(event) = rt.core().last_event_id() else { return false };
    rt.client_session = Session::EndingMaintenance(Pending {
        end, sequence, event, stop, worker, manifest, program, next, expires,
    });
    flush_core_events(rt);
    true
}

// Only an ACK for this exact maintenance END can spend the in-memory
// continuation. A crash loses it. No grant is reconstructed from the log.
pub(super) fn finish_inner(rt: &mut Runtime, p: Pending) -> Option<()> {
    let session = rt.sessions.get(&p.worker)?;
    let strategy = session.strategy.clone()?;
    if rt.send_control != "PARENT_STOP" || !rt.stopped || !rt.gateway.is_stopped()
        || !rt.restart_grants.is_empty() || rt.shutdown.active() || rt.core().is_stopped()
        || rt.core().auth_generation().checked_add(1)? != p.next
        || rt.gateway.auth_generation() != rt.core().auth_generation()
        || rt.core().last_event_id() != Some(p.event) || !shutdown::durable_head(rt)
        || rt.journal_integrity_fault.is_some() || journal_admission_blocked(rt)
        || rt.backpressure || rt.gateway_disconnected || rt.core().has_unresolved_settlement()
        || !rt.economic_restore_complete || !rt.restore.reconciled_in_memory
        || rt.worker_by_strategy.get(&strategy) != Some(&p.worker)
        || rt.stopped_strategies.contains(&strategy)
        || session.reader_closed.load(Ordering::Acquire)
        || session.ready_generation != Some(rt.core().auth_generation())
        || session.manifest_digest != Some(p.manifest) || session.program_digest != Some(p.program)
        || !fresh_execution_source(rt, session) || rt.authority.utc_now_ns() >= p.expires
        || Digest::of_json(rt.shutdown.stop_record.as_ref()?) != p.stop
        || Digest::of_json(&jsonutil::load(&rt.config.stop_file).ok()?) != p.stop
    { return None; }
    let archive = rt.config.stop_file.with_extension(format!("maintenance-{}.json", p.sequence));
    if archive.try_exists().ok()? { return None; }
    std::fs::rename(&rt.config.stop_file, &archive).ok()?;
    if Digest::of_json(&jsonutil::load(&archive).ok()?) != p.stop
        || rt.config.stop_file.try_exists().ok()? || rt.authority.utc_now_ns() >= p.expires
        || session.reader_closed.load(Ordering::Acquire) || !fresh_execution_source(rt, session)
    { return None; }
    rt.stop_durability = None;
    rt.shutdown.stop_record = None;
    rt.client_session = Session::NativeConfirmed(p.end);
    rt.sessions.get_mut(&p.worker)?.ready_generation = Some(p.next);
    install_scoped_restart(rt, &strategy, p.manifest, p.program, p.next, true);
    Some(())
}

pub(in crate::service) fn finish(rt: &mut Runtime, p: Pending, released: &[DomainEvent]) -> bool {
    if !released.iter().any(|r| r.sequence == p.sequence && r.event_id == p.event) {
        return false;
    }
    if finish_inner(rt, p).is_none() {
        super::super::restrict(rt);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{consume_scoped_approval, APPROVAL_STORE_SCHEMA, ApprovalFailure};
    use myrmeon_core::ids::{Mode, ScopeId};

    #[test]
    fn native_restart_requires_exact_one_use_maintenance_authority() {
        let path = std::env::temp_dir().join(format!("native-restart-{}-{}.json",
            std::process::id(), jsonutil::now_ns()));
        let scope = ScopeId::new("binance-BTCUSDT").unwrap();
        let policy = Json::object().set("maintenance_stop_sha256", Json::str(Digest::of(b"upgrade").hex()))
            .set("generation", Json::int(2));
        let recovery = Json::object().set("started_utc_ns", Json::int(10));
        let expected = Json::object().set("policy", policy.clone()).set("recovery", recovery.clone());
        let witness = Json::object().set("controller_instance", Json::str("ctrl"))
            .set("previous_writer_exited", Json::Bool(true)).set("observed_at_ns", Json::int(11))
            .set("parent_control", Json::str("AUTHORIZED")).set("recovery", recovery);
        let row = Json::object().set("approval_ref", Json::str("restart"))
            .set("controller_instance", Json::str("ctrl")).set("mode", Json::str("LIVE_CONTROLLED"))
            .set("purpose", Json::str("CONTROLLED_SEND_REAUTHORIZATION"))
            .set("scope", Json::str(scope.as_str())).set("risk_domain", Json::str("risk"))
            .set("stream_id", Json::str("domain:risk")).set("max_uses", Json::int(1))
            .set("issued_at_ns", Json::int(12)).set("expires_at_ns", Json::int(20))
            .set("policy", policy.clone()).set("witness", witness.clone());
        let save = |r| jsonutil::save_durable(&path, &Json::object()
            .set("schema", Json::str(APPROVAL_STORE_SCHEMA)).set("approvals", Json::array(vec![r]))).unwrap();
        let consume = || consume_scoped_approval(&path, "restart", &scope, Mode::LiveControlled,
            "risk", "domain:risk", "start", 15, Some(&expected));
        for bad in [
            row.clone().set("purpose", Json::str("PAPER_ORDINARY_RESTART")),
            row.clone().set("purpose", Json::str("LIVE_SEND_REAUTHORIZATION")),
            row.clone().set("issued_at_ns", Json::int(9)),
            row.clone().set("expires_at_ns", Json::int(15)),
            row.clone().set("witness", witness.set("parent_control", Json::str("STOPPED"))),
            row.clone().set("policy", policy.set("maintenance_stop_sha256", Json::Null)),
        ] {
            save(bad);
            assert!(consume().is_err());
        }
        save(row);
        assert_eq!(consume().unwrap().int_field("expires_at_ns"), Ok(20));
        assert!(matches!(consume(), Err(ApprovalFailure::AlreadyUsed)));
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(path.with_added_extension("lock")).unwrap();
    }
}
