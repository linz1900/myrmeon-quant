//! Shutdown is a one-shot operation of this Service writer. STATUS only
//! observes it. Completion markers travel through the same financial FIFO as
//! the data, including when historical reads have their own bounded queue.
use super::*;
use std::sync::atomic::AtomicBool;

const BUDGET: Duration = Duration::from_secs(15);

#[cfg_attr(test, derive(Default))]
pub(super) struct Delivery {
    // Standalone counter tests have no writer. Production binds once
    // before the first producer, even before a restart reads pending orders.
    registration: Option<gateway::ReportGate>,
    accepted: AtomicU64,
    rejected: AtomicBool,
}

impl Delivery {
    pub(super) fn bound(gate: &gateway::PreparedGate) -> Self {
        Self { registration: Some(gate.reports()), accepted: AtomicU64::new(0), rejected: AtomicBool::new(false) }
    }

    // Rejection precedes the decrement on a failed batch. Check in this
    // order so a rolled-back count cannot restore the old writer prefix.
    pub(super) fn ahead_of(&self, applied: u64) -> bool {
        self.accepted.load(Ordering::Acquire) > applied && !self.rejected.load(Ordering::Acquire)
    }

    pub(super) fn intact_at(&self, applied: u64) -> bool {
        self.accepted.load(Ordering::Acquire) == applied && !self.rejected.load(Ordering::Acquire)
    }

    pub(super) fn reject(&self) {
        self.rejected.store(true, Ordering::Release);
    }

    pub(super) fn reports<T>(&self, reports: Vec<T>, send: impl Fn(T) -> bool) -> bool {
        let count = reports.len() as u64;
        // Account for the whole in-flight batch before its first report
        // becomes visible. A correction ACK must not jump ahead of queued input.
        // Registration and every nonblocking write have one order on this
        // lane. Drop the guard before entering the financial FIFO.
        let registered = match &self.registration {
            Some(gate) => gate.register(&self.accepted, count),
            None => self.accepted.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(count)).is_ok(),
        };
        if !registered {
            self.reject();
            return false;
        }
        if !reports.into_iter().all(send) {
            self.reject();
            self.accepted.fetch_sub(count, Ordering::AcqRel);
            return false;
        }
        true
    }
}

#[cfg_attr(test, derive(Default))]
pub(super) struct State {
    pub(super) delivery: Arc<Delivery>,
    pub(super) stop_record: Option<Json>,
    financial: Option<order_archive::FinancialSender>,
    // The drain thread takes the sender. Keep its observations without
    // retaining a channel endpoint that could prevent disconnection.
    queue: Option<Arc<order_archive::QueueSignals>>,
    writers: bool,
    monitors: Option<Vec<String>>,
    facts: u64,
    reports: u64,
    pub(super) placements_deferred: bool,
    pub(super) redemption_pending: bool,
    operation: Option<Operation>,
}

struct Operation {
    command: String,
    stop: Json,
    deadline: Instant,
    failure: Option<&'static str>,
    boundary: Option<Boundary>,
    committed: bool,
}

struct Boundary {
    sequence: u64,
    digest: Digest,
    recorded: bool,
    obligations: usize,
}

impl State {
    pub(super) fn new(financial: order_archive::FinancialSender, delivery: Arc<Delivery>) -> Self {
        Self {
            queue: financial.queue_signals(),
            financial: Some(financial),
            delivery,
            stop_record: None,
            writers: false,
            monitors: None,
            facts: 0,
            reports: 0,
            placements_deferred: false,
            redemption_pending: false,
            operation: None,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.operation.is_some()
    }

    #[cfg(test)]
    pub(super) fn expire(&mut self) {
        self.operation.as_mut().unwrap().deadline = Instant::now();
    }

    pub(super) fn committed(&self) -> bool {
        self.operation.as_ref().is_some_and(|op| op.committed)
    }

    pub(super) fn effective_id<'a>(&'a self, rt: &'a Runtime) -> Option<&'a str> {
        if !rt.stopped || !rt.gateway.is_stopped() {
            return None;
        }
        if self.effective_reason(rt) != rt.core().stop_reason() {
            return self.stop_record.as_ref()?.str_field("command_id").ok();
        }
        rt.core()
            .active_stop_command_id()
            .or_else(|| self.stop_record.as_ref()?.str_field("command_id").ok())
    }

    pub(super) fn effective_reason<'a>(&'a self, rt: &'a Runtime) -> Option<&'a str> {
        let economic = rt.core().stop_reason();
        if rt.stopped && economic.is_none_or(EconomicCore::maintenance_stop) {
            if let Some(local) = self
                .stop_record
                .as_ref()
                .and_then(|r| r.str_field("reason").ok())
                .filter(|r| !EconomicCore::maintenance_stop(r))
            {
                return Some(local);
            }
        }
        economic
    }

    pub(super) fn applied_writer(&mut self, applied: bool, seq: u64) {
        if !applied || self.writers || self.facts.checked_add(1) != Some(seq) {
            self.delivery.reject();
        }
        self.facts = seq;
    }

    pub(super) fn rejected_input(&self) -> bool {
        self.delivery.rejected.load(Ordering::Acquire)
    }

    pub(super) fn reports_pending(&self) -> bool {
        self.delivery.accepted.load(Ordering::Acquire) != self.reports
    }

    pub(super) fn applied_reports(&self) -> u64 {
        self.reports
    }

    pub(super) fn applied_report(&mut self, applied: bool) {
        if !applied || self.monitors.is_some() {
            self.delivery.reject();
        }
        self.reports = self.reports.saturating_add(1);
    }

    pub(super) fn writers_drained(&mut self) {
        if !self.active() || self.writers {
            self.delivery.reject();
        }
        self.writers = true;
    }

    pub(super) fn reports_drained(&mut self, result: std::io::Result<Vec<String>>) {
        if !self.writers
            || self.monitors.is_some()
            || self.reports != self.delivery.accepted.load(Ordering::Acquire)
            || result.is_err()
        {
            self.delivery.reject();
        }
        self.monitors = result.ok();
    }

    fn failure(&self, rt: &Runtime, op: &Operation) -> Option<&'static str> {
        if let Some(reason) = op.failure {
            return Some(reason);
        }
        if self.delivery.rejected.load(Ordering::Acquire) || rt.journal_invalid_batch {
            return Some("PRODUCER_OR_APPLICATION_FAILED");
        }
        if !valid_stop(rt, &op.stop) {
            return Some("STOP_OR_WRITER_CHANGED");
        }
        if op.boundary.as_ref().is_some_and(|b| {
            rt.core().seq() != b.sequence
                || rt.core().last_event_id() != Some(b.digest)
                || self.delivery.accepted.load(Ordering::Acquire) != self.reports
        }) {
            return Some("INPUT_AFTER_BOUNDARY");
        }
        if Instant::now() >= op.deadline && !op.committed {
            return Some("DRAIN_TIMEOUT");
        }
        None
    }

    fn sealed(&self, rt: &Runtime, op: &Operation) -> bool {
        self.failure(rt, op).is_none()
            && op.boundary.as_ref().is_some_and(|b| {
                (!b.recorded || rt.core().at_shutdown_boundary())
                    && quiescent(rt)
                    && durable_head(rt)
            })
    }

    pub(super) fn status(&self, rt: &Runtime) -> Json {
        let Some(op) = &self.operation else {
            return Json::object().set("phase", Json::str("IDLE"));
        };
        let failure = self.failure(rt, op);
        let phase = if failure.is_some() {
            "UNCLEAN"
        } else if self.committed() {
            "COMMITTED"
        } else if self.sealed(rt, op) {
            "SEALED"
        } else if op.boundary.is_some() {
            "AWAITING_DURABILITY"
        } else {
            "DRAINING"
        };
        let mut status = Json::object()
            .set("phase", Json::str(phase))
            .set("command_id", Json::str(&op.command))
            .set("stop_digest", Json::str(Digest::of_json(&op.stop).hex()))
            .set("failure", failure.map_or(Json::Null, Json::str))
            .set("writers_drained", Json::Bool(self.writers))
            .set("reports_drained", Json::Bool(self.monitors.is_some()))
            .set("gateway_facts", Json::int(self.facts as i64))
            .set("venue_reports", Json::int(self.reports as i64))
            .set(
                "accepted_reports",
                Json::int(self.delivery.accepted.load(Ordering::Acquire) as i64),
            );
        if let Some(queue) = &self.queue {
            status = status.set("venue_report_queue_full", Json::Bool(
                queue.venue_report_full.load(Ordering::Acquire),
            ));
        }
        if let Some(b) = &op.boundary {
            status = status
                .set("sequence", Json::int(b.sequence as i64))
                .set("digest", Json::str(b.digest.hex()))
                .set("obligation_count", Json::int(b.obligations as i64))
                .set(
                    "proof",
                    Json::str(if b.recorded {
                        "JOURNAL_BOUNDARY"
                    } else {
                        "LEGACY_DRAIN_NO_CLOSE_RECORD"
                    }),
                );
        }
        status
    }
}

pub(super) fn bind_writer(rt: &Runtime, row: Json) -> Json {
    row.set("account_id", Json::str(&rt.config.account))
        .set("risk_domain", Json::str(&rt.config.risk_domain))
        .set("writer_instance_id", Json::str(&rt.writer_instance_id))
        .set("writer_epoch", Json::int(rt.journal.epoch() as i64))
        .set(
            "boot_namespace",
            Json::str(rt.authority.now().boot_namespace),
        )
}

pub(super) fn target_matches(rt: &Runtime, msg: &Json) -> bool {
    msg.get("account_id")
        .is_none_or(|v| v.as_str() == Some(&rt.config.account))
        && msg
            .get("risk_domain")
            .is_none_or(|v| v.as_str() == Some(&rt.config.risk_domain))
        && msg
            .get("writer_instance_id")
            .is_none_or(|v| v.as_str() == Some(&rt.writer_instance_id))
        && msg
            .get("writer_epoch")
            .is_none_or(|_| msg.uint_field::<u64>("writer_epoch") == Ok(rt.journal.epoch()))
        && msg
            .get("boot_namespace")
            .is_none_or(|v| v.as_str() == Some(&rt.authority.now().boot_namespace))
}

pub(super) fn stop_durable(rt: &Runtime) -> bool {
    rt.shutdown.effective_reason(rt) == rt.core().stop_reason()
        && rt.core().is_stopped()
        && rt
            .core()
            .stop_sequence()
            .is_some_and(|s| s > 0 && s <= rt.journal.durable_prefix())
}

fn local_scope(config: &ServiceConfig, record: &Json) -> bool {
    record.str_field("schema") == Ok("myrmeon-stop-revoke/1")
        && record.str_field("type") == Ok("STOP")
        && record.str_field("scope") == Ok(config.scope.as_str())
        && record.str_field("risk_domain") == Ok(config.risk_domain.as_str())
        && record.str_field("mode") == Ok(config.mode.as_str())
        && record.str_field("writer_state") == Ok("LANE_GATE_CLOSED")
        && record
            .str_field("command_id")
            .is_ok_and(|s| !s.trim().is_empty())
        && record
            .str_field("reason")
            .is_ok_and(|s| !s.trim().is_empty())
        && record
            .get("account_id")
            .is_none_or(|s| s.as_str() == Some(&config.account))
}

fn same_economic_stop(rt: &Runtime, record: &Json) -> bool {
    rt.core().is_stopped()
        && record.uint_field::<u64>("auth_generation") == Ok(rt.core().auth_generation())
        && record.uint_field::<u64>("economic_stop_sequence").ok() == rt.core().stop_sequence()
        && record.str_field("reason").ok() == rt.core().stop_reason()
        && rt.core().active_stop_command_id().is_none_or(|id| {
            record.str_field("command_id") == Ok(id)
                && rt
                    .core()
                    .stop_command(id)
                    .is_some_and(|(scope, _, _)| scope == rt.config.scope.as_str())
        })
}

/// A verified local emergency can be ahead of the durable Journal. Preserve
/// its original command and reason. Never turn a maintenance file alone into
/// a new releasable maintenance authorization.
pub(super) fn replay_local_emergency(
    config: &ServiceConfig,
    core: &mut EconomicCore,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> bool {
    let Ok(row) = jsonutil::load(&config.stop_file) else {
        return false;
    };
    if !local_scope(config, &row)
        || !row
            .str_field("reason")
            .is_ok_and(|r| !EconomicCore::maintenance_stop(r))
    {
        return false;
    }
    core.stop_for_command(
        config.scope.as_str(),
        row.str_field("command_id").unwrap(),
        row.str_field("reason").unwrap(),
        logical,
        mono,
    )
    .is_ok()
}

pub(super) fn restore_stop(rt: &mut Runtime) {
    if !rt.stopped {
        return;
    }
    let Ok(record) = jsonutil::load(&rt.config.stop_file) else {
        return;
    };
    if !local_scope(&rt.config, &record) {
        return;
    }
    // A new writer may have restored the missing STOP at a different
    // sequence. Confirm the matching local command independently. Only the
    // exact current writer and sequence can later authorize a drain.
    let same_emergency = rt.core().active_stop_command_id().is_some_and(|id| {
        record.str_field("command_id") == Ok(id)
            && rt
                .core()
                .stop_command(id)
                .is_some_and(|(scope, reason, _)| {
                    scope == rt.config.scope.as_str()
                        && !EconomicCore::maintenance_stop(reason)
                        && record.str_field("reason") == Ok(reason)
                })
    });
    if same_economic_stop(rt, &record) || same_emergency {
        rt.stop_durability = Some(true);
        rt.shutdown.stop_record = Some(record);
    } else if !record
        .str_field("reason")
        .is_ok_and(EconomicCore::maintenance_stop)
    {
        // A conflicting emergency record cannot be displaced by maintenance.
        rt.shutdown.stop_record = Some(record);
        rt.stop_durability = Some(false);
    }
}

fn retry_local(rt: &Runtime, record: &Json) -> bool {
    if !local_scope(&rt.config, record)
        || !target_matches(rt, record)
        || record.get("writer_instance_id").is_none()
        || !rt.stopped
        || !rt.gateway.is_stopped()
        || !same_economic_stop(rt, record) && record.int_field("economic_stop_sequence") != Ok(0)
    {
        return false;
    }
    if rt.config.stop_file.try_exists().unwrap_or(true) {
        let Ok(existing) = jsonutil::load(&rt.config.stop_file) else {
            return false;
        };
        if existing != *record
            && !(local_scope(&rt.config, &existing)
                && existing
                    .str_field("reason")
                    .is_ok_and(EconomicCore::maintenance_stop)
                && record
                    .str_field("reason")
                    .is_ok_and(|r| !EconomicCore::maintenance_stop(r)))
        {
            return false;
        }
    }
    matches!(
        revoke_stop_durably(&rt.config.stop_file, record),
        StopRevokeOutcome::Durable { .. }
    )
}

// A crash may leave the exact emergency durable only in the Journal. Repair
// the revoke on an explicit retry, never by fabricating a current writer's
// ACK. This record bars sends and carries no current drain authorization.
fn repair_emergency(rt: &Runtime, scope: &str, reason: &str) -> Option<Json> {
    if EconomicCore::maintenance_stop(reason)
        || !rt.economic_restore_complete
        || !rt.stopped
        || !rt.gateway.is_stopped()
        || !stop_durable(rt)
    {
        return None;
    }
    let id = rt.core().active_stop_command_id()?;
    let (target, original, seq) = rt.core().stop_command(id)?;
    if target != scope || original != reason || scope != rt.config.scope.as_str() {
        return None;
    }
    if rt.config.stop_file.try_exists().ok()? {
        // Only replace a proven older maintenance revoke, never a separate
        // emergency, an unknown file, or a revoke from another scope.
        let prior = jsonutil::load(&rt.config.stop_file).ok()?;
        let (lane, previous, prior_seq) = rt
            .core()
            .stop_command(prior.str_field("command_id").ok()?)?;
        if !local_scope(&rt.config, &prior)
            || lane != target
            || !EconomicCore::maintenance_stop(previous)
            || prior.str_field("reason") != Ok(previous)
            || prior_seq >= seq
            || prior.uint_field::<u64>("economic_stop_sequence") != Ok(prior_seq)
        {
            return None;
        }
    }
    let (epoch, generation, boot) = rt.core().stop_command_owner(id)?;
    let record = Json::object()
        .set("schema", Json::str("myrmeon-stop-revoke/1"))
        .set("type", Json::str("STOP"))
        .set("scope", Json::str(target))
        .set("account_id", Json::str(&rt.config.account))
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set("risk_domain", Json::str(&rt.config.risk_domain))
        .set("reason", Json::str(original))
        .set("command_id", Json::str(id))
        .set("auth_generation", Json::int(generation as i64))
        .set("writer_epoch", Json::int(epoch as i64))
        .set("boot_namespace", Json::str(boot))
        .set("economic_stop_sequence", Json::int(seq as i64))
        .set("writer_state", Json::str("LANE_GATE_CLOSED"))
        .set("recovered_from", Json::str("DURABLE_STOP_EFFECTIVE"));
    matches!(
        revoke_stop_durably(&rt.config.stop_file, &record),
        StopRevokeOutcome::Durable { .. }
    )
    .then_some(record)
}

pub(super) fn repeated_stop(
    rt: &mut Runtime,
    command: &ControlCommand,
    scope: &str,
    reason: &str,
) -> Option<Json> {
    let id = command.command_id.as_str();
    let reject = |code| Some(control_result(id, "BLOCKED", code));
    if id.trim().is_empty() || reason.trim().is_empty() {
        return reject("INVALID_STOP_IDENTITY");
    }
    if let Some((target, original, seq)) = rt.core().stop_command(id) {
        if target != scope || original != reason {
            return reject("IDEMPOTENCY_CONFLICT");
        }
        if !rt.core().is_stopped() || rt.core().stop_sequence() != Some(seq) {
            return reject("STOP_SUPERSEDED");
        }
    }
    if rt.shutdown.stop_record.is_none() {
        if let Some(original) = rt.core().active_stop_command_id() {
            // Escalation still has to install a new emergency fact.
            if rt
                .core()
                .stop_reason()
                .is_some_and(EconomicCore::maintenance_stop)
                && !EconomicCore::maintenance_stop(reason)
            {
                return None;
            }
            let original = original.to_owned();
            let restored = repair_emergency(rt, scope, reason);
            rt.stop_durability = Some(restored.is_some());
            rt.shutdown.stop_record = restored;
            write_status(rt);
            return Some(
                control_result(id, "BLOCKED", "STOP_ALREADY_EFFECTIVE")
                    .set("effective_stop_command_id", Json::str(original))
                    .set(
                        "stop_durability",
                        Json::Bool(rt.stop_durability == Some(true)),
                    ),
            );
        }
        return None;
    }
    let record = rt.shutdown.stop_record.as_ref().unwrap();
    if record.str_field("command_id") != Ok(id) {
        if EconomicCore::maintenance_stop(reason)
            && !record
                .str_field("reason")
                .is_ok_and(EconomicCore::maintenance_stop)
        {
            return reject("EMERGENCY_STOP_REMAINS_ACTIVE");
        }
        if !record
            .str_field("reason")
            .is_ok_and(EconomicCore::maintenance_stop)
        {
            if record.str_field("reason") != Ok(reason) || record.str_field("scope") != Ok(scope) {
                return reject("EMERGENCY_STOP_REMAINS_ACTIVE");
            }
            // A second user click can retry the first command's failed file
            // write. It must never mint a receipt under the second UUID.
            let local = if rt.stop_durability == Some(false) {
                retry_local(rt, record)
            } else {
                rt.stop_durability == Some(true)
                    && jsonutil::load(&rt.config.stop_file).as_ref() == Ok(record)
            };
            rt.stop_durability = Some(local);
            let result = control_result(id, "BLOCKED", "STOP_ALREADY_EFFECTIVE")
                .set(
                    "effective_stop_command_id",
                    record.get("command_id").cloned().unwrap_or(Json::Null),
                )
                .set("stop_durability", Json::Bool(local));
            write_status(rt);
            return Some(result);
        }
        return None;
    }
    if !local_scope(&rt.config, record)
        || record.str_field("scope") != Ok(scope)
        || record.str_field("reason") != Ok(reason)
    {
        return reject("IDEMPOTENCY_CONFLICT");
    }
    if !target_matches(rt, record) || record.get("writer_instance_id").is_none() {
        return reject("STOP_COMMAND_OTHER_WRITER");
    }
    if !rt.stopped
        || !rt.gateway.is_stopped()
        || rt.send_control != "PARENT_STOP"
        || !same_economic_stop(rt, record) && record.int_field("economic_stop_sequence") != Ok(0)
    {
        return reject("STOP_SUPERSEDED");
    }
    // Retry a failed local revoke with the very same bytes. A different
    // persisted command can never be used as the receipt for this one.
    if rt.stop_durability == Some(false) {
        if !retry_local(rt, record) {
            return reject("STOP_EVIDENCE_CONFLICT");
        }
        rt.stop_durability = Some(true);
    }
    let local = rt.stop_durability == Some(true)
        && jsonutil::load(&rt.config.stop_file).as_ref() == Ok(record);
    if !local {
        rt.stop_durability = Some(false);
    }
    Some(
        bind_writer(rt, protocol::message(protocol::STOP_ACK))
            .set("command_id", Json::str(id))
            .set(
                "status",
                Json::str(if local { "STOPPED" } else { "DEGRADED" }),
            )
            .set("scope", Json::str(scope))
            .set("mode", Json::str(rt.config.mode.as_str()))
            .set("reason", Json::str(reason))
            .set("memory_gate_closed", Json::Bool(true))
            .set("gateway_stopped", Json::Bool(true))
            .set("durable_ack", Json::Bool(local))
            .set(
                "economic_stop_sequence",
                record
                    .get("economic_stop_sequence")
                    .cloned()
                    .unwrap_or(Json::Null),
            )
            .set(
                "journal_stop_durable",
                Json::Bool(same_economic_stop(rt, record) && stop_durable(rt)),
            )
            .set("send_control", Json::str(rt.send_control))
            .set(
                "responsibilities",
                responsibility::view(rt, None, Some(local)),
            )
            .set("idempotent_replay", Json::Bool(true)),
    )
}

fn valid_stop(rt: &Runtime, record: &Json) -> bool {
    local_scope(&rt.config, record)
        && target_matches(rt, record)
        && same_economic_stop(rt, record)
        && rt.shutdown.stop_record.as_ref() == Some(record)
        && rt.stop_durability == Some(true)
        && rt.stopped
        && rt.gateway.is_stopped()
        && rt.send_control == "PARENT_STOP"
        && rt.core().auth_generation() == rt.gateway.auth_generation()
        && rt.core().auth_generation() > 0
        && rt.core().stop_sequence().is_some_and(|n| n > 0)
        && rt.core().active_stop_command_id().is_some_and(|id| {
            rt.core().stop_command_owner(id)
                == Some((
                    rt.journal.epoch(),
                    rt.gateway.auth_generation(),
                    &rt.authority.now().boot_namespace,
                ))
        })
        && record.get("writer_instance_id").is_some()
        && record.get("boot_namespace").is_some()
        && record.get("writer_epoch").is_some()
}

pub(super) fn durable_head(rt: &Runtime) -> bool {
    let head = rt.core().seq();
    rt.journal.session_id().is_some()
        && !rt.journal_blocked
        && !rt.journal_invalid_batch
        && rt.journal_deferred.is_empty()
        && rt.core().pending_event_count() == 0
        && rt.journal.pending_events() == 0
        && rt.journal.pending_bytes() == 0
        && rt.journal.produced_prefix() == head
        && rt.journal.received_prefix() == head
        && rt.journal.durable_prefix() == head
        && Some(rt.journal.durable_digest()) == rt.core().last_event_id()
}

fn quiescent(rt: &Runtime) -> bool {
    #[cfg(feature = "interval")]
    if !rt.pending_series.is_empty() {
        return false;
    }
    rt.shutdown.writers
        && rt.shutdown.monitors.is_some()
        && !rt.shutdown.redemption_pending
        && rt.gateway.in_flight_count() == 0
        && !rt.historical_read_pending
        && rt.core().held_historical_input().is_none()
        && !rt.gateway_disconnected
        && !rt.backpressure
        && (rt.economic_restore_complete || rt.restore.personal_review_ready)
        && rt.core().pending_installations() == 0
        && rt.operator_cancel.is_none()
        && !rt.local_risk.drain_pending()
        && rt
            .single_execution
            .as_ref()
            .is_none_or(|s| s.pending.is_none())
        && !personal_gateway::drain_pending(rt)
        && !capital::drain_pending(rt)
        && !protection::drain_pending(rt)
}

fn eligible(rt: &Runtime) -> bool {
    rt.economic_restore_complete
        && !rt.core().has_unresolved_settlement()
        && !rt.core().has_pending_prediction_redemptions()
        && rt.core().pending_installations() == 0
        && rt
            .core()
            .financial_reconciliation_view()
            .int_field("unclaimed_count")
            == Ok(0)
}

fn can_record(rt: &Runtime) -> bool {
    matches!(rt.config.mode, Mode::Paper | Mode::LiveControlled)
}

fn start(rt: &mut Runtime, command: &str, stop: Json) {
    let financial = rt.shutdown.financial.take();
    let writer = rt.gateway.begin_drain();
    let market = rt.venue_market.take();
    rt.shutdown.operation = Some(Operation {
        command: command.into(),
        stop,
        deadline: Instant::now() + BUDGET,
        failure: None,
        boundary: None,
        committed: false,
    });
    let (Some(financial), Some(writer)) = (financial, writer) else {
        rt.shutdown.delivery.reject();
        return;
    };
    let delivery = rt.shutdown.delivery.clone();
    let worker = thread::Builder::new()
        .name("shutdown-drain".into())
        .spawn(move || {
            let Ok(transport) = writer.join() else {
                delivery.reject();
                return;
            };
            if !financial.send(Event::WritersDrained) {
                delivery.reject();
                return;
            }
            let result = match market {
                Some(market) => market.drain(),
                None => transport.drain_reports(),
            };
            if !financial.send(Event::ReportsDrained(result)) {
                delivery.reject();
            }
        });
    if worker.is_err() {
        rt.shutdown.delivery.reject();
    }
}

fn boundary(rt: &mut Runtime) -> std::result::Result<Boundary, &'static str> {
    let obligations = rt.core().shutdown_obligations();
    if !eligible(rt) {
        return Err("UNRESOLVED_SETTLEMENT_REQUIRES_RECOVERY");
    }
    if !obligations.is_empty()
        && !rt
            .core()
            .stop_reason()
            .is_some_and(|s| s.starts_with("maintenance-upgrade-"))
    {
        return Err("UNRESOLVED_ORDERS_REQUIRE_MAINTENANCE_HANDOFF");
    }
    let recorded = can_record(rt);
    if !recorded
        && (!obligations.is_empty()
            || rt.shutdown.monitors.as_ref().is_some_and(|m| !m.is_empty())
            || rt.core().client_range_head().is_some())
    {
        return Err("DURABLE_HANDOFF_UNAVAILABLE_REQUIRES_RECOVERY");
    }
    if recorded {
        let cut = myrmeon_core::core::ShutdownCut {
            scope: rt.config.scope.clone(),
            writer_instance: Digest::parse_hex(&rt.writer_instance_id)
                .map_err(|_| "WRITER_IDENTITY_INVALID")?,
            shutdown_command: rt.shutdown.operation.as_ref().unwrap().command.clone(),
            stop_command: rt
                .core()
                .active_stop_command_id()
                .ok_or("STOP_IDENTITY_UNAVAILABLE")?
                .into(),
            gateway_facts: rt.shutdown.facts,
            venue_reports: rt.shutdown.reports,
            monitor_clients: rt
                .shutdown
                .monitors
                .clone()
                .ok_or("MONITOR_BOUNDARY_UNAVAILABLE")?,
            durable_prefix: rt.journal.durable_prefix(),
            durable_digest: rt.journal.durable_digest(),
        };
        let mono = rt.authority.now();
        let logical = rt.visible_time(&mono, None);
        rt.core_mut()
            .record_shutdown_boundary(&cut, &logical, &mono)
            .map_err(|_| "CLOSE_MARKER_REFUSED")?;
        flush_core_events(rt);
    }
    Ok(Boundary {
        sequence: rt.core().seq(),
        digest: rt.core().last_event_id().ok_or("MISSING_DIGEST")?,
        recorded,
        obligations: obligations.len(),
    })
}

pub(super) fn advance(rt: &mut Runtime) {
    let Some(op) = &rt.shutdown.operation else {
        return;
    };
    if op.failure.is_some() || op.committed {
        return;
    }
    if let Some(reason) = rt.shutdown.failure(rt, op) {
        rt.shutdown.operation.as_mut().unwrap().failure = Some(reason);
        write_status(rt);
        return;
    }
    if op.boundary.is_some() || !quiescent(rt) || !durable_head(rt) || super::client_session::pin_pending(rt) {
        return;
    }
    let result = boundary(rt);
    let op = rt.shutdown.operation.as_mut().unwrap();
    match result {
        Ok(b) => op.boundary = Some(b),
        Err(reason) => op.failure = Some(reason),
    }
    write_status(rt);
}

pub(super) fn request(rt: &mut Runtime, msg: &Json) -> Json {
    let id = msg.str_field("command_id").unwrap_or("");
    let refuse = |reason| control_result(id, "BLOCKED", reason);
    if msg.str_field("control_token") != Ok(rt.config.control_token.as_str())
        || msg.str_field("scope") != Ok(rt.config.scope.as_str())
        || msg.str_field("mode") != Ok(rt.config.mode.as_str())
        || id.trim().is_empty()
    {
        return refuse("UNAUTHORIZED_DRAIN");
    }
    let Some(stop) = rt.shutdown.stop_record.clone() else {
        return refuse("STOP_EVIDENCE_REQUIRED");
    };
    if msg.get("stop") != Some(&stop)
        || !valid_stop(rt, &stop)
        || jsonutil::load(&rt.config.stop_file).as_ref() != Ok(&stop)
    {
        return refuse("CURRENT_DURABLE_STOP_REQUIRED");
    }
    if let Some(op) = &rt.shutdown.operation {
        if op.command != id || op.stop != stop {
            return refuse("SHUTDOWN_ALREADY_ACTIVE");
        }
    }
    if msg.str_field("type") == Ok("SHUTDOWN_DRAIN") {
        if !rt.shutdown.active() {
            // Never retire continuing monitors without a durable transfer route.
            if !eligible(rt) {
                return refuse("UNRESOLVED_SETTLEMENT_REQUIRES_RECOVERY");
            }
            if rt.core().active_orders().next().is_some()
                && (!can_record(rt)
                    || !rt
                        .core()
                        .stop_reason()
                        .is_some_and(|s| s.starts_with("maintenance-upgrade-")))
            {
                return refuse("DURABLE_HANDOFF_UNAVAILABLE_REQUIRES_RECOVERY");
            }
            start(rt, id, stop);
        }
        return control_result(id, "DRAINING", "SHUTDOWN_ACCEPTED");
    }
    let Some(op) = &rt.shutdown.operation else {
        return refuse("SHUTDOWN_NOT_STARTED");
    };
    if msg.str_field("type") != Ok("SHUTDOWN_COMMIT")
        || !rt.shutdown.sealed(rt, op)
        || msg.get("proof") != Some(&rt.shutdown.status(rt))
    {
        return refuse("DRAIN_PROOF_CHANGED");
    }
    rt.shutdown.operation.as_mut().unwrap().committed = true;
    control_result(id, "COMMITTED", "SHUTDOWN_BOUNDARY_ACCEPTED")
}

#[test]
fn shutdown_partial_batch_and_late_input_destroy_proof() {
    let mut state = State::default();
    assert!(!state.delivery.reports(vec![1, 2, 3], |n| n != 2));
    assert!(state.delivery.rejected.load(Ordering::Acquire));
    state.delivery = Arc::default();
    state.monitors = Some(vec![]);
    state.applied_report(true);
    assert!(state.delivery.rejected.load(Ordering::Acquire));
    state.delivery = Arc::default();
    state.applied_writer(true, 2);
    assert!(state.delivery.rejected.load(Ordering::Acquire));
}
