//! STOP command identity and a local shutdown boundary. Neither confers send
//! authority nor establishes finality at a venue.
use super::*;
use std::collections::BTreeMap;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "shutdown boundary or STOP identity mismatch",
    }
}

#[derive(Clone, Debug)]
struct StopIdentity {
    scope: String,
    reason: String,
    sequence: u64,
    epoch: u64,
    generation: u64,
    boot: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct StopCommands(BTreeMap<String, StopIdentity>);

impl StopCommands {
    pub(super) fn record(
        &mut self,
        scope: &str,
        id: &str,
        reason: &str,
        sequence: u64,
        owner: (u64, u64, &str),
    ) -> Result<()> {
        let (epoch, generation, boot) = owner;
        if id.trim().is_empty()
            || scope.trim().is_empty()
            || reason.trim().is_empty()
            || sequence == 0
            || self.0.contains_key(id)
            || boot.is_empty()
        {
            return Err(invalid());
        }
        self.0.insert(
            id.into(),
            StopIdentity {
                scope: scope.into(),
                reason: reason.into(),
                sequence,
                epoch,
                generation,
                boot: boot.into(),
            },
        );
        Ok(())
    }

    pub(super) fn snapshot(&self, body: Json) -> Json {
        if self.0.is_empty() {
            return body;
        }
        body.set(
            "stop_commands_v1",
            Json::array(
                self.0
                    .iter()
                    .map(|(id, stop)| {
                        Json::object()
                            .set("command_id", Json::str(id))
                            .set("scope", Json::str(&stop.scope))
                            .set("reason", Json::str(&stop.reason))
                            .set("sequence", Json::int(stop.sequence as i64))
                            .set("epoch", Json::int(stop.epoch as i64))
                            .set("auth_generation", Json::int(stop.generation as i64))
                            .set("boot", Json::str(&stop.boot))
                    })
                    .collect(),
            ),
        )
    }

    pub(super) fn restore(state: &Json) -> Result<Self> {
        let mut commands = Self::default();
        let mut sequences = std::collections::BTreeSet::new();
        for row in state
            .config_array("stop_commands_v1")?
            .into_iter()
            .flatten()
        {
            let sequence = row.uint_field("sequence")?;
            let epoch = row.uint_field("epoch")?;
            let generation = row.uint_field("auth_generation")?;
            if sequence > state.uint_field::<u64>("seq")?
                || !sequences.insert(sequence)
                || epoch > state.uint_field::<u64>("stream_epoch")?
                || generation > state.uint_field::<u64>("auth_generation")?
            {
                return Err(invalid());
            }
            commands.record(
                row.str_field("scope")?,
                row.str_field("command_id")?,
                row.str_field("reason")?,
                sequence,
                (epoch, generation, row.str_field("boot")?),
            )?;
        }
        Ok(commands)
    }
}

/// Caller supplies verified producer positions and the Journal head preceding
/// the marker. All economic fields are recomputed from the stopped Core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShutdownCut {
    pub scope: ScopeId,
    pub writer_instance: Digest,
    pub shutdown_command: String,
    pub stop_command: String,
    pub gateway_facts: u64,
    pub venue_reports: u64,
    pub monitor_clients: Vec<String>,
    pub durable_prefix: u64,
    pub durable_digest: Digest,
}

impl EconomicCore {
    pub fn maintenance_stop(reason: &str) -> bool {
        reason.starts_with("maintenance-upgrade-") || reason == Self::P1_SWITCH_REASON
    }

    pub fn stop_command(&self, id: &str) -> Option<(&str, &str, u64)> {
        let stop = self.stop_commands.0.get(id)?;
        Some((&stop.scope, &stop.reason, stop.sequence))
    }

    pub fn stop_command_owner(&self, id: &str) -> Option<(u64, u64, &str)> {
        let stop = self.stop_commands.0.get(id)?;
        Some((stop.epoch, stop.generation, &stop.boot))
    }

    pub fn active_stop_command_id(&self) -> Option<&str> {
        let seq = self.stop_sequence().filter(|_| self.stopped)?;
        self.stop_commands
            .0
            .iter()
            .find_map(|(id, stop)| (stop.sequence == seq).then_some(id.as_str()))
    }

    pub fn stop_for_command(
        &mut self,
        scope: &str,
        id: &str,
        reason: &str,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<u64> {
        if scope.trim().is_empty()
            || id.trim().is_empty()
            || reason.trim().is_empty()
            || mono.boot_namespace.is_empty()
        {
            return Err(invalid());
        }
        if let Some((target, original, seq)) = self.stop_command(id) {
            return if target == scope
                && original == reason
                && self.stopped
                && self.stop_sequence() == Some(seq)
                && self.stop_reason() == Some(reason)
            {
                Ok(seq)
            } else {
                Err(invalid())
            };
        }
        if self.stopped
            && !(self.stop_reason().is_some_and(Self::maintenance_stop)
                && !Self::maintenance_stop(reason))
        {
            return Err(invalid());
        }
        self.install_stop(reason, None, Some((scope, id)), logical, mono)
    }

    /// Enumerate every open order from the obligation index, without a history
    /// scan. Recovery starts from the original order and deduplicates fills by
    /// native ID. No local poll offset implies complete venue history.
    pub fn shutdown_obligations(&self) -> Vec<Json> {
        self.orders_with_obligations()
            .map(|o| {
                let row = Json::object()
                    .set("order_id", Json::str(o.id.hex()))
                    .set("client_order_id", Json::str(o.client_order_id.as_str()))
                    .set("instrument", Json::str(o.instrument.as_str()))
                    .set("strategy", Json::str(o.strategy.as_str()))
                    .set("state", Json::str(o.state.as_str()))
                    .set(
                        "venue_order_id",
                        o.venue_order_id.as_ref().map_or(Json::Null, Json::str),
                    )
                    .set(
                        "cancel_attempt",
                        o.cancel_attempt.map_or(Json::Null, |a| Json::str(a.hex())),
                    )
                    .set("installed_fills", Json::int(o.fills.len() as i64))
                    .set("installed_qty", Json::str(o.filled_qty.to_canonical()))
                    .set("installed_fees", Json::str(o.fees.to_canonical()))
                    .set("rescan", Json::str("FROM_ORIGINAL_ORDER_BEFORE_REOPEN"));
                match self.account_observations.terminal_disputes.get(&o.id) {
                    Some(event) => row.set("terminal_dispute", Json::str(event.event_id.hex())),
                    None => row,
                }
            })
            .chain(self.external_order_obligations().map(|row| {
                row.clone().set("rescan", Json::str("ACCOUNT_OPEN_ORDERS_AND_HISTORY_BEFORE_REOPEN"))
            }))
            .collect()
    }

    fn shutdown_payload(&self, cut: &ShutdownCut, mono: &MonoTime) -> Result<Json> {
        if self
            .shutdown_boundary
            .is_some_and(|(epoch, _)| epoch == self.stream_epoch)
        {
            return Err(invalid());
        }
        let seq = self.stop_sequence().ok_or_else(invalid)?;
        let reason = self.stop_reason().ok_or_else(invalid)?;
        if !matches!(self.config.descriptor.mode, Mode::Paper | Mode::LiveControlled)
            || !self.stopped
            || self.client_range_pending()
            || self.stop_command(&cut.stop_command) != Some((cut.scope.as_str(), reason, seq))
            || self.stop_command_owner(&cut.stop_command)
                != Some((
                    self.stream_epoch,
                    self.auth_generation,
                    &mono.boot_namespace,
                ))
            || cut.shutdown_command.trim().is_empty()
            || cut.writer_instance == Digest::ZERO
            || cut.durable_prefix != self.seq
            || Some(cut.durable_digest) != self.last_event_id
            || mono.boot_namespace.is_empty()
            || self.pending_installations() != 0
            || self.held_historical_input().is_some()
            || self.has_pending_prediction_redemptions()
            || self.has_unresolved_settlement()
            || cut.gateway_facts > i64::MAX as u64
            || cut.venue_reports > i64::MAX as u64
        {
            return Err(invalid());
        }
        let obligations = self.shutdown_obligations();
        if !obligations.is_empty() && !reason.starts_with("maintenance-upgrade-")
            || cut.monitor_clients.windows(2).any(|p| p[0] >= p[1])
            || cut.monitor_clients.iter().any(|id| {
                !obligations
                    .iter()
                    .any(|o| o.str_field("client_order_id") == Ok(id.as_str()))
            })
        {
            return Err(invalid());
        }
        let range = match (self.client_range_head(), self.reserved_client_upper_bound()) {
            (None, None) => Json::Null,
            (Some(head), Some(end))
                if head.stream_epoch == self.stream_epoch
                    && head.payload.uint_field::<u64>("end_exclusive")? == end
                    && self.next_client_ordinal() <= end =>
            {
                Json::object()
                    .set("head", Json::str(head.event_id.hex()))
                    .set(
                        "last_used",
                        self.last_session_client_ordinal()
                            .map_or(Json::Null, |n| Json::int(n as i64)),
                    )
                    .set("end_exclusive", Json::int(end as i64))
                    .set("next_ordinal", Json::int(self.next_client_ordinal() as i64))
            }
            _ => return Err(invalid()),
        };
        Ok(Json::object()
            .set("schema", Json::str("myrmeon-shutdown-boundary/1"))
            .set("scope", Json::str(cut.scope.as_str()))
            .set(
                "risk_domain",
                Json::str(self.config.descriptor.risk_domain.as_str()),
            )
            .set("writer_epoch", Json::int(self.stream_epoch as i64))
            .set("boot_namespace", Json::str(&mono.boot_namespace))
            .set("writer_instance_id", Json::str(cut.writer_instance.hex()))
            .set("shutdown_command_id", Json::str(&cut.shutdown_command))
            .set("stop_command_id", Json::str(&cut.stop_command))
            .set("economic_stop_sequence", Json::int(seq as i64))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set("stop_reason", Json::str(reason))
            .set("gateway_facts", Json::int(cut.gateway_facts as i64))
            .set("venue_reports", Json::int(cut.venue_reports as i64))
            .set(
                "monitor_clients",
                Json::array(cut.monitor_clients.iter().map(Json::str).collect()),
            )
            .set("through", Json::int(cut.durable_prefix as i64))
            .set("through_digest", Json::str(cut.durable_digest.hex()))
            .set("client_range", range)
            .set("obligations", Json::array(obligations)))
    }

    /// A later emergency STOP replaces the effective command, not the orders
    /// transferred by the close. The old snapshot already carries the boundary,
    /// order obligations and admission cursors. Only a proven later admission
    /// can exclude a still-outstanding order from that earlier cut.
    pub fn shutdown_handoff_clients(&self) -> Option<Vec<String>> {
        let (_, through) = self.shutdown_boundary?;
        let mut owed: BTreeMap<_, _> = self.recovery_obligations()
            .map(|order| (order.id, order.client_order_id.as_str()))
            .collect();
        // While the original STOP holds, no later admissions are possible.
        // Only a superseding STOP or a release needs the cold identity join.
        if !owed.is_empty() && !(self.stopped && self.stop_sequence().is_some_and(|s| s < through)) {
            for decision in self.decisions.values().filter(|d| d.receipt.accepted_cursor > through) {
                for approved in &decision.receipt.order_refs {
                    owed.remove(&approved.logical_order_id);
                }
            }
            for (key, request) in &self.personal_requests {
                if let Some(approved) = request.approved.as_ref() {
                    if self.personal_order_sequence(key).is_some_and(|seq| seq > through) {
                        owed.remove(&approved.logical_order_id);
                    }
                }
            }
        }
        if owed.is_empty() && self.external_order_obligations().len() == 0 {
            return None;
        }
        Some(owed.into_values().map(str::to_owned).collect())
    }

    pub fn at_shutdown_boundary(&self) -> bool {
        self.shutdown_boundary == Some((self.stream_epoch, self.seq))
    }

    pub fn record_shutdown_boundary(
        &mut self,
        cut: &ShutdownCut,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<u64> {
        if !self.outbox.is_empty() {
            return Err(invalid());
        }
        let payload = self.shutdown_payload(cut, mono)?;
        let seq = self.next_sequence();
        let event = self.issue_event(
            DomainEventType::ShutdownBoundaryRecorded,
            payload,
            None,
            None,
            None,
            None,
            logical,
            mono,
        );
        self.emit(event);
        self.shutdown_boundary = Some((self.stream_epoch, seq));
        Ok(seq)
    }

    pub(super) fn replay_shutdown_boundary(&mut self, event: &DomainEvent) -> Result<()> {
        let p = &event.payload;
        let cut = ShutdownCut {
            scope: ScopeId::new(p.str_field("scope")?)?,
            writer_instance: Digest::parse_hex(p.str_field("writer_instance_id")?)?,
            shutdown_command: p.str_field("shutdown_command_id")?.into(),
            stop_command: p.str_field("stop_command_id")?.into(),
            gateway_facts: p.uint_field("gateway_facts")?,
            venue_reports: p.uint_field("venue_reports")?,
            monitor_clients: p
                .get("monitor_clients")
                .and_then(Json::as_array)
                .ok_or_else(invalid)?
                .iter()
                .map(|s| s.as_str().map(str::to_owned).ok_or_else(invalid))
                .collect::<Result<_>>()?,
            durable_prefix: p.uint_field("through")?,
            durable_digest: Digest::parse_hex(p.str_field("through_digest")?)?,
        };
        if event.order_ref.is_some()
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || self.shutdown_payload(&cut, &event.mono_time)? != *p
        {
            return Err(invalid());
        }
        self.shutdown_boundary = Some((event.stream_epoch, event.sequence));
        Ok(())
    }
}
