//! Low frequency risk decisions form their own Journal stream within the
//! economic prefix. They cannot be silently ignored by an older replay engine.
use super::*;
use std::collections::BTreeMap;

const CANCEL_SCOPE: &str = "operator-cancel/";

// Indexed with the order table so a later cumulative correction can close
// the gate again. A DELETE writer outcome alone cannot release a reservation.
pub(super) fn settled_desk_cancel(order: &OrderEntry) -> bool {
    use crate::event::TransportKind::{CancelHandedOff, CancelPossiblySent};
    order.state == OrderState::Canceled
        && matches!(order.cancel_transport, Some(CancelHandedOff | CancelPossiblySent))
        && order.native_order.is_some()
        && order.venue_order_id.as_ref().is_some_and(|id| !id.is_empty())
        && order.terminal_cumulative_qty == Some(order.filled_qty)
        && order.reserved_cash.is_zero()
        && order.reserved_qty.is_zero()
        && order.reserved_fee.is_zero()
}

// Reproduce the entire native binding, including the attempt derived from the
// immutable command ID. A scope name alone is never evidence of cancellation.
fn desk_cancel_binding(
    core: &EconomicCore, command: &str, receipt: &Json,
) -> Option<(LogicalOrderId, SendAttemptId)> {
    let scope = receipt.str_field("scope").ok()?;
    let id = LogicalOrderId(Digest::parse_hex(scope.strip_prefix(CANCEL_SCOPE)?).ok()?);
    let after = receipt.get("after")?;
    let request = receipt.str_field("request").ok()?;
    let order = core.order(&id)?;
    if command.is_empty() || order.strategy.as_str() != crate::capital::DESK
        || core.config.descriptor.mode != Mode::LiveControlled || order.product != Product::Spot
        || order.venue.as_str() != "binance" || order.native_order.is_none()
        || order.venue_order_id.as_deref().is_none_or(str::is_empty)
        || scope != format!("{CANCEL_SCOPE}{}", id.hex())
    {
        return None;
    }
    // Revision and payload are not part of the persisted cancellation record.
    let expected = crate::cancel::CancelIntent::prepare_bound(
        &core.config, order, after.int_field("deadline_mono_ns").ok()?, 0,
        command, Digest::parse_hex(request).ok()?, order.auth_generation,
    ).ok()?;
    (expected.record() == *after).then_some((id, expected.attempt()))
}

// Only persisted evidence belongs here. Live marks, policy evaluation and
// journal durability remain with the existing protection owner. Rebuild these
// counts from the current rows on restore, never from historical receipt count.
#[derive(Clone, Debug, Default)]
struct DeskEvidence {
    cancels: usize,
    policies: usize,
    blocked: usize,
    invalid_binding: bool,
}

fn loss_scope(scope: &str) -> bool {
    scope == "loss/account" || scope.strip_prefix("loss/strategy:")
        .is_some_and(|id| StrategyId::new(id).is_ok())
}

// Initial policy seeds have no reading. Only a later valued record can
// replace them. A latched breach survives a healthy subsequent reading.
fn valued_loss(value: &Json) -> Option<bool> {
    let reading = value.get("reading")?;
    let daily = value.config_str("daily_loss").ok()?.map(Cash::parse).transpose().ok()?;
    let drawdown = value.config_integer_in("drawdown_bps", 1, 10000).ok()?;
    if value.get("trigger").is_some() || reading.bool_field("currently_over") != Ok(false)
        || daily.is_some_and(|d| !d.is_positive())
        || value.bool_field("explicit").is_err()
        || value.int_field("start_ns").ok()? > value.int_field("time_ns").ok()?
        || value.int_field("time_ns").ok()? > reading.int_field("at_ns").ok()?
    {
        return None;
    }
    let amount = |row: &Json, key: &str| Cash::parse(row.str_field(key).ok()?).ok();
    amount(value, "day_open")?;
    amount(value, "flow")?;
    amount(reading, "equity")?;
    amount(reading, "unit_nav")?;
    if !amount(value, "units")?.is_positive() || !amount(value, "high_water")?.is_positive()
        || amount(reading, "net_daily_loss")?.is_negative() || reading.int_field("drawdown_bps").ok()? < 0
    {
        return None;
    }
    Some(daily.is_some() || drawdown.is_some())
}

impl DeskEvidence {
    fn update(&mut self, scope: &str, value: &Json, add: bool) {
        let counter = if scope.starts_with(CANCEL_SCOPE) {
            &mut self.cancels
        } else if scope == "valuation-complete" {
            return;
        } else {
            match loss_scope(scope).then(|| valued_loss(value)).flatten() {
                Some(true) => &mut self.policies,
                Some(false) => return,
                None => &mut self.blocked,
            }
        };
        if add { *counter += 1; } else { *counter -= 1; }
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct Records {
    desk: DeskEvidence,
    pub(super) pnl_cut: u64,
    values: BTreeMap<String, Json>,
    receipts: BTreeMap<String, Json>,
}
impl Records {
    pub(super) fn snapshot(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-risk-state/1"))
            .set("pnl_cut", Json::int(self.pnl_cut as i64))
            .set("values", Json::Object(self.values.clone()))
            .set("receipts", Json::Object(self.receipts.clone()))
    }
    pub(super) fn restore(v: &Json, core: &EconomicCore) -> Result<Self> {
        let seq = core.seq;
        if v.str_field("schema")? != "myrmeon-risk-state/1" {
            return Err(EconError::Unsupported("risk snapshot version"));
        }
        let read = |field: &str| {
            v.get(field)
                .and_then(Json::as_object)
                .cloned()
                .ok_or(EconError::InvalidJson("risk snapshot map".into()))
        };
        let pnl_cut = v.uint_field::<u64>("pnl_cut")?;
        if pnl_cut > seq {
            return Err(EconError::InvalidJson(
                "risk valuation ahead of checkpoint".into(),
            ));
        }
        let mut state = Self {
            desk: DeskEvidence::default(),
            pnl_cut,
            values: read("values")?,
            receipts: read("receipts")?,
        };
        for row in state.values.values().chain(state.receipts.values()) {
            let sequence = row.uint_field::<u64>("sequence")?;
            if sequence == 0 || sequence > seq {
                return Err(EconError::InvalidJson("invalid risk cursor".into()));
            }
        }
        for (scope, row) in &state.values {
            state.desk.update(scope, row.get("value").unwrap_or(&Json::Null), true);
        }
        state.desk.invalid_binding = state.bound_desk_receipts(core) != Some(true);
        Ok(state)
    }

    // Cold restore only. A proven-not-sent attempt may have been superseded,
    // but each current scope needs exactly one matching receipt and OMS attempt.
    fn bound_desk_receipts(&self, core: &EconomicCore) -> Option<bool> {
        let mut matched = std::collections::BTreeSet::new();
        for (command, receipt) in &self.receipts {
            let scope = receipt.str_field("scope").ok()?;
            let after = receipt.get("after")?;
            let current = self.values.get(scope)?;
            let seq = receipt.uint_field::<u64>("sequence").ok()?;
            let latest = current.uint_field::<u64>("sequence").ok()?;
            if receipt.as_object()?.len() != 4 || current.as_object()?.len() != 2 || seq > latest {
                return None;
            }
            if loss_scope(scope) {
                // Risk control commands have their own durable receipts. They
                // cannot stand in for an OMS cancellation, even on retry.
                if command.is_empty() || Digest::parse_hex(receipt.str_field("request").ok()?).is_err()
                    || after.as_object().is_none() || seq == latest && current.get("value")? != after
                { return None; }
                continue;
            }
            let (id, attempt) = desk_cancel_binding(core, command, receipt)?;
            if seq == latest && (current.get("value")? != after
                || core.order(&id)?.cancel_attempt != Some(attempt) || !matched.insert(scope))
            {
                return None;
            }
        }
        Some(matched.len() == self.desk.cancels)
    }

    fn install(&mut self, row: &Json, seq: u64, desk_cancel: bool) -> Result<()> {
        let scope = row.str_field("scope")?;
        let prev = self.values.get(scope).unwrap_or(&Json::Null);
        let after = row
            .get("after")
            .filter(|v| v.as_object().is_some())
            .ok_or(EconError::InvalidJson("risk after".into()))?;
        if scope.is_empty()
            || row.str_field("schema")? != "myrmeon-risk-change/1"
            || row.str_field("before")? != Digest::of_json(prev).hex()
            || row.uint_field::<u64>("sequence")? != seq
            || row.str_field("actor")?.is_empty()
            || row.str_field("reason")?.is_empty()
        {
            return Err(EconError::Conflict {
                what: "risk scope, version or actor",
            });
        }
        if let Some(id) = row.config_str("command_id")? {
            if id.is_empty() || self.receipts.contains_key(id) {
                return Err(EconError::Conflict {
                    what: "duplicate risk command",
                });
            }
            self.receipts.insert(
                id.into(),
                Json::object()
                    .set("sequence", Json::int(seq as i64))
                    .set("request", Json::str(row.str_field("request")?))
                    .set("scope", Json::str(scope))
                    .set("after", after.clone()),
            );
        }
        if scope.starts_with(CANCEL_SCOPE) && !desk_cancel
            || scope == "valuation-complete" && row.get("command_id").is_some()
        {
            self.desk.invalid_binding = true;
        }
        if let Some(old) = self.values.get(scope) {
            self.desk.update(scope, old.get("value").unwrap_or(&Json::Null), false);
        }
        self.desk.update(scope, after, true);
        self.values.insert(
            scope.into(),
            Json::object()
                .set("sequence", Json::int(seq as i64))
                .set("value", after.clone()),
        );
        Ok(())
    }
}

impl EconomicCore {
    pub fn active_orders(&self) -> impl Iterator<Item = &OrderEntry> {
        self.orders.obligations()
    }
    pub fn pending_installations(&self) -> usize {
        self.pending_installs.len()
    }
    pub fn pending_fill_count(&self) -> usize {
        self.pending_fills.len()
    }
    /// Only the in-memory correction batch produced after durable replay.
    pub fn correction_owners(&self) -> impl Iterator<Item = Option<&StrategyId>> {
        self.outbox
            .iter()
            .filter(|e| e.event_type == DomainEventType::FillApplied)
            .map(|e| {
                e.order_ref
                    .as_ref()
                    .and_then(|id| self.order(id))
                    .map(|o| &o.strategy)
            })
    }
    pub fn pnl_cut(&self) -> u64 {
        self.risk_records.as_ref().map_or(0, |r| r.pnl_cut)
    }
    pub fn evidence_sequence(&self) -> u64 {
        self.evidence_sequence
    }
    pub fn risk_states(&self) -> impl Iterator<Item = (&str, &Json)> {
        self.risk_records
            .iter()
            .flat_map(|r| r.values.iter().map(|(s, v)| (s.as_str(), v)))
    }
    // Installation/replay bind each distinct scope to its exact OMS attempt.
    // Restore verifies that same join before this constant-time coverage check.
    pub(super) fn desk_risk_clear(&self) -> bool {
        let index = &self.orders.changes;
        let attempts = index.desk_cancel_attempts;
        if attempts != index.desk_cancel_settled { return false; }
        let Some(r) = &self.risk_records else { return attempts == 0; };
        if r.desk.invalid_binding || r.desk.cancels != attempts || r.desk.blocked != 0 {
            return false;
        }
        // Statistics alone do not publish completion markers. An enabled
        // policy needs a complete valuation of the latest economic event.
        let Some(marker) = r.values.get("valuation-complete") else {
            return r.desk.policies == 0 || r.pnl_cut == 0;
        };
        let Some(value) = marker.get("value") else { return false; };
        if value.as_object().is_none_or(|row| row.len() != 1) { return false; }
        let Ok(cut) = value.uint_field::<u64>("cut") else { return false; };
        cut > 0 && cut <= r.pnl_cut && marker.uint_field::<u64>("sequence").is_ok_and(|seq| seq > cut)
            && (r.desk.policies == 0 || cut == r.pnl_cut)
    }
    pub fn risk_record(&self, scope: &str) -> Option<&Json> {
        self.risk_records.as_ref()?.values.get(scope)
    }
    pub fn risk_receipt(&self, id: &str) -> Option<&Json> {
        self.risk_records.as_ref()?.receipts.get(id)
    }
    pub fn change_risk(
        &mut self,
        scope: &str,
        expected: u64,
        actor: &str,
        reason: &str,
        command: Option<(&str, Digest)>,
        after: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<u64> {
        if scope.starts_with(CANCEL_SCOPE) {
            return Err(EconError::Unsupported("use operator_cancel for cancellation"));
        }
        self.record_risk(scope, expected, actor, reason, command, after, logical, mono)
    }

    /// The operator cannot create placements or consume a Worker's decision cursor.
    /// One risk event binds the command receipt and OMS attempt for recovery.
    pub fn operator_cancel(
        &mut self, owner: &StrategyId, target: LogicalOrderId, generation: u64,
        fingerprint: Digest, command_id: &str, request: Digest, deadline: i64,
        logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<(u64, Option<crate::cancel::CancelIntent>)> {
        let scope = format!("{CANCEL_SCOPE}{}", target.hex());
        if let Some(prior) = self.risk_receipt(command_id) {
            if prior.str_field("scope")? != scope || prior.str_field("request")? != request.hex() {
                return Err(EconError::Conflict { what: "operator command identity" });
            }
            return Ok((prior.uint_field("sequence")?, None));
        }
        let deny = || EconError::Unsupported("CANCEL_TARGET_UNAVAILABLE");
        let order = self.order(&target).ok_or_else(deny)?;
        if !matches!(self.config.descriptor.mode, Mode::Live | Mode::LiveControlled)
            || self.is_stopped() || generation != self.auth_generation()
            || order.auth_generation != generation || &order.strategy != owner
            || !order.is_open() || order.native_order.is_none()
            || order.venue_order_id.as_deref().is_none_or(str::is_empty)
            || order.cancel_attempt.is_some() && order.cancel_transport != Some(crate::event::TransportKind::CancelProvenNotSent)
            || deadline <= mono.ticks_ns || Digest::of_json(&order.to_state_json()) != fingerprint
        {
            return Err(deny());
        }
        let cancel = crate::cancel::CancelIntent::prepare_bound(&self.config, order, deadline,
            self.financial_revision.checked_add(1).ok_or(EconError::Overflow("cancel revision"))?,
            command_id, request, generation)?;
        let expected = self.risk_record(&scope).map(|v| v.uint_field("sequence")).transpose()?.unwrap_or(0);
        let seq = self.record_risk(&scope, expected, "local-operator", "cancel selected order",
            Some((command_id, request)), cancel.record(), logical, mono)?;
        let mut entry = self.orders.get_mut(&target).expect("validated operator target");
        crate::cancel::record_attempt(&mut entry, cancel.attempt())?;
        Ok((seq, Some(cancel)))
    }

    fn record_risk(
        &mut self, scope: &str, expected: u64, actor: &str, reason: &str,
        command: Option<(&str, Digest)>, after: Json, logical: &LogicalTime, mono: &MonoTime,
    ) -> Result<u64> {
        if self.timeline != logical.timeline_id {
            return Err(EconError::Conflict {
                what: "risk timeline",
            });
        }
        if let Some((id, digest)) = command {
            if let Some(receipt) = self.risk_receipt(id) {
                if receipt.str_field("request")? != digest.hex()
                    || receipt.str_field("scope")? != scope
                {
                    return Err(EconError::Conflict {
                        what: "risk command identity",
                    });
                }
                return receipt.uint_field("sequence");
            }
        }
        let prior = self.risk_record(scope);
        if prior
            .map(|v| v.uint_field::<u64>("sequence"))
            .transpose()?
            .unwrap_or(0)
            != expected
        {
            return Err(EconError::Conflict {
                what: "stale risk revision",
            });
        }
        let seq = self
            .seq
            .checked_add(1)
            .ok_or(EconError::Overflow("risk sequence"))?;
        let mut payload = Json::object()
            .set("schema", Json::str("myrmeon-risk-change/1"))
            .set("sequence", Json::int(seq as i64))
            .set("scope", Json::str(scope))
            .set("actor", Json::str(actor))
            .set("reason", Json::str(reason))
            .set(
                "before",
                Json::str(Digest::of_json(prior.unwrap_or(&Json::Null)).hex()),
            )
            .set("after", after);
        if let Some((id, digest)) = command {
            payload = payload
                .set("command_id", Json::str(id))
                .set("request", Json::str(digest.hex()));
        }
        let desk_cancel = command.is_some_and(|(id, _)| desk_cancel_binding(self, id, &payload).is_some());
        self.risk_records
            .get_or_insert_with(Default::default)
            .install(&payload, seq, desk_cancel)?;
        self.next_sequence();
        let event = self.issue_event(
            DomainEventType::RiskProtectionChanged,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.emit(event);
        Ok(seq)
    }
    pub(super) fn replay_risk(&mut self, event: &DomainEvent) -> Result<()> {
        let scope = event.payload.str_field("scope")?;
        let mut desk_cancel = false;
        if let Some(id) = scope.strip_prefix(CANCEL_SCOPE) {
            let target = LogicalOrderId(Digest::parse_hex(id)?);
            let record = event.payload.get("after").ok_or(EconError::Unsupported("missing cancel binding"))?;
            if record.str_field("target")? != id || event.payload.str_field("actor")? != "local-operator" {
                return Err(EconError::Conflict { what: "operator cancel binding" });
            }
            let command = event.payload.str_field("command_id")?;
            desk_cancel = desk_cancel_binding(self, command, &event.payload).is_some();
            let mut entry = self.orders.get_mut(&target).ok_or(EconError::Conflict { what: "missing operator target" })?;
            crate::cancel::replay_attempt(&mut entry, record, command, &self.config.descriptor.account)?;
        }
        self.risk_records
            .get_or_insert_with(Default::default)
            .install(&event.payload, event.sequence, desk_cancel)
    }
}
