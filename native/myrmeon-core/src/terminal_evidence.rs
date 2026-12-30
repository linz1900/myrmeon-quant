//! Native terminal checks run on new evidence only. Historical OMS events
//! retain their original lower-bound semantics. A dispute is a separate,
//! replayable restriction and never supplies an execution or an owner.
use super::*;

pub(super) const DISPOSITION: &str = "TERMINAL_DISPUTE_V1";
const SCHEMA: &str = "myrmeon-terminal-dispute/1";

// The enclosing full and compact image formats share this state gate.
// Preserve every historical undisputed state byte for byte.
pub(super) fn state_schema(ranges: bool, disputes: bool) -> &'static str {
    match (ranges, disputes) {
        (false, false) => CORE_STATE_SCHEMA,
        (true, false) => client_range::STATE_SCHEMA,
        (false, true) => "myrmeon-core-state/4",
        (true, true) => "myrmeon-core-state/5",
    }
}

fn invalid() -> EconError {
    EconError::Conflict {
        what: "invalid or unbound terminal evidence",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Continue,
    Repeat,
    Disputed(&'static str),
}

fn money(q: Cash) -> Json {
    Json::str(q.to_canonical())
}

fn checked_total(order: &OrderEntry, qty: Cash) -> bool {
    order.buy_budget.is_some() || qty <= order.close_activation_qty.unwrap_or(order.qty)
}

fn classify(
    order: &OrderEntry,
    state: OrderState,
    booked: Cash,
    cumulative: Option<Cash>,
    report: &VenueReport,
) -> Result<Verdict> {
    use VenueReportKind as Kind;
    use Verdict::*;
    let qty = Cash::from(report.qty);
    if !state.is_terminal()
        && qty.is_positive()
        && order.close_authority_ref.is_some()
        && order.close_activation_qty.is_none()
    {
        // A whole-side placement quantity is not the signed child's quantity.
        return Err(invalid());
    }
    let reason = match report.kind {
        Kind::Canceled => OrderState::Canceled,
        Kind::Expired => OrderState::Expired,
        Kind::Rejected => OrderState::Rejected,
        Kind::FilledCumulative if order.product == Product::PredictionClaim => OrderState::Filled,
        Kind::Filled => {
            // A verified final-trade witness can contradict the prior reason
            // before its trade or sibling trades arrive. It supplies no posting.
            if qty.is_zero()
                || !report.price.is_positive()
                || report.fee.is_negative()
                || report
                    .native_trade_id
                    .as_ref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                return Err(invalid());
            }
            if state.is_terminal() && state != OrderState::Filled {
                return Ok(Disputed("TERMINAL_REASON"));
            }
            return Ok(Continue);
        }
        Kind::PartiallyFilled => {
            // Only a separately staged execution can take this path.
            let after = booked.checked_add(qty)?;
            if state.is_terminal()
                && state.accepts_fill()
                && cumulative.is_some_and(|q| after > q)
                && qty.is_positive()
                && checked_total(order, after)
                && report
                    .native_trade_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty())
            {
                return Ok(Disputed("EXECUTION_EXCEEDS_TERMINAL"));
            }
            return Err(invalid());
        }
        _ => return Err(invalid()),
    };
    // A status report can carry the venue's order price but no trade.
    if report.native_trade_id.is_some()
        || !report.fee.is_zero()
        || report.gross_quote.is_some()
        || reason == OrderState::Rejected && !qty.is_zero()
    {
        return Ok(Disputed("TERMINAL_ECONOMICS"));
    }
    if state.is_terminal() && state != reason {
        return Ok(Disputed("TERMINAL_REASON"));
    }
    if cumulative.is_some_and(|q| q != qty) {
        return Ok(Disputed("TERMINAL_CUMULATIVE"));
    }
    if qty < booked {
        return Ok(Disputed("BELOW_BOOKED_QUANTITY"));
    }
    if !checked_total(order, qty) {
        return Ok(Disputed("EXCEEDS_APPROVED_QUANTITY"));
    }
    if reason == OrderState::Filled && order.buy_budget.is_none() && qty != order.qty {
        return Ok(Disputed("INCOMPLETE_FULL_QUANTITY"));
    }
    if state == reason && cumulative == Some(qty) {
        return Ok(Repeat);
    }
    Ok(Continue)
}

impl EconomicCore {
    pub fn terminal_disputed(&self, id: &LogicalOrderId) -> bool {
        self.account_observations.terminal_disputes.contains_key(id)
    }

    /// Shared by ordinary input and replay of the new signed rejection.
    /// The order binding is checked separately even for a first native ID.
    pub(super) fn verify_zero_rejection(
        &self,
        order: &OrderEntry,
        report: &VenueReport,
    ) -> Result<()> {
        if !order.accepts_verified_zero_rejection(report)
            || report.fee_asset != self.config.quote
            || self.terminal_disputed(&order.id)
            || self.pending_fills.values().any(|(id, pending, _)| {
                *id == order.id
                    || pending.instrument == order.instrument
                        && pending.venue_order_id == report.venue_order_id
            })
            || self
                .account_observations
                .conflicts_with_zero_rejection(order, report)
            || self.external_order_obligations().any(|fact| {
                fact.get("native_key").is_some_and(|key| {
                    key.str_field("instrument") == Ok(order.instrument.as_str())
                        && key.str_field("native_id") == Ok(report.venue_order_id.as_str())
                })
            })
        {
            return Err(EconError::Conflict {
                what: "Binance rejection lacks a clean zero-execution order",
            });
        }
        self.terminal_binding(order, report)?;
        Ok(())
    }

    // A client alias, including a historical one, is never enough to assign
    // contradictory native evidence. A first coherent terminal can still
    // supply a missing venue ID via the ordinary report transition.
    fn terminal_binding(&self, order: &OrderEntry, report: &VenueReport) -> Result<bool> {
        let d = &self.config.descriptor;
        if !d.mode.uses_native_venue()
            || report.venue != d.venue
            || report.account != d.account
            || report.venue != order.venue
            || order.product != d.product
            || order.instrument != report.instrument
            || report.time.timeline_id != self.timeline
            || report.time.ticks_ns < 0
            || report.client_order_id != order.client_order_id.as_str()
            || self.client_index.get(&report.client_order_id) != Some(&order.id)
            || report.venue_order_id.trim().is_empty()
        {
            return Err(invalid());
        }
        if d.venue.as_str() == "polymarket" {
            let hash = report
                .venue_order_id
                .strip_prefix("0x")
                .ok_or_else(invalid)?;
            if hash.len() != 64
                || !hash.as_bytes().iter().all(u8::is_ascii_hexdigit)
                || hash.as_bytes().iter().all(|b| *b == b'0')
            {
                return Err(invalid());
            }
        }
        let native = self.venue_order_key(&order.instrument, &report.venue_order_id);
        match (&order.venue_order_id, self.venue_index.get(&native)) {
            (None, None) => Ok(false),
            (Some(id), Some(owner)) if id == &report.venue_order_id && owner == &order.id => {
                Ok(true)
            }
            _ => Err(invalid()),
        }
    }

    /// Check a scoped native terminal before same-pass trades can consume a
    /// prior gap. A coherent report is never applied here. True means a
    /// durable restriction exists or was just staged for this exact binding.
    pub fn observe_terminal_dispute(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<bool> {
        Ok(matches!(
            self.check_native_terminal(report, logical, mono)?,
            Verdict::Disputed(_)
        ))
    }

    pub(super) fn check_native_terminal(
        &mut self,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Verdict> {
        if !matches!(
            report.kind,
            VenueReportKind::Canceled
                | VenueReportKind::Expired
                | VenueReportKind::FilledCumulative
                | VenueReportKind::Filled
                | VenueReportKind::Rejected
        ) {
            return Err(invalid());
        }
        let order = self
            .order_by_client_id(&report.client_order_id)
            .ok_or_else(invalid)?;
        if crate::oms::zero_rejection_provenance(report) {
            self.verify_zero_rejection(order, report)?;
            return Ok(if order.state == OrderState::Rejected {
                Verdict::Repeat
            } else {
                Verdict::Continue
            });
        }
        let bound = self.terminal_binding(order, report)?;
        if self.terminal_disputed(&order.id) {
            return Ok(Verdict::Disputed("PRIOR_TERMINAL_DISPUTE"));
        }
        let verdict = classify(
            order,
            order.state,
            order.filled_qty,
            order.terminal_cumulative_qty,
            report,
        )?;
        if let Verdict::Disputed(_) = verdict {
            if !bound {
                return Err(invalid());
            }
            let id = order.id;
            let payload =
                self.dispute_payload(order, report, None, self.auth_generation, logical, mono)?;
            self.install_terminal_dispute(id, payload, logical, mono);
        }
        Ok(verdict)
    }

    // A repeated execution already passed payment checks. For a new execution
    // publish the dispute immediately before FillApplied after ledger checks.
    pub(super) fn late_fill_dispute(
        &self,
        order: &OrderEntry,
        staged: &OrderEntry,
        report: &VenueReport,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Option<Json>> {
        if !self.config.descriptor.mode.uses_native_venue()
            || self.terminal_disputed(&order.id)
            || !order.terminal_cumulative_qty.is_some_and(|q| {
                if report.kind == VenueReportKind::Filled {
                    order.state != OrderState::Filled
                } else {
                    staged.filled_qty > q
                }
            })
        {
            return Ok(None);
        }
        Ok(Some(self.dispute_payload(
            order,
            report,
            None,
            self.auth_generation,
            logical,
            mono,
        )?))
    }

    pub(super) fn install_terminal_dispute(
        &mut self,
        id: LogicalOrderId,
        payload: Json,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) {
        self.issue_account_observation(payload, Some(id), None, logical, mono);
        let event = self
            .outbox
            .last()
            .expect("just issued terminal dispute")
            .clone();
        self.account_observations
            .terminal_disputes
            .insert(id, event);
        self.update_local_position_claims(id);
    }

    fn dispute_payload(
        &self,
        order: &OrderEntry,
        report: &VenueReport,
        historical: Option<&Json>,
        generation: u64,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<Json> {
        if !self.terminal_binding(order, report)?
            || logical.timeline_id != self.timeline
            || logical.ticks_ns < 0
            || mono.ticks_ns < 0
            || mono.boot_namespace.is_empty()
            || generation > i64::MAX as u64
        {
            return Err(invalid());
        }
        let (state, cumulative, count) = if let Some(row) = historical {
            let state = order_state_parse(row.str_field("prior_state")?)?;
            let cumulative = match row.get("prior_cumulative") {
                Some(Json::Null) => None,
                _ => Some(Cash::parse(row.str_field("prior_cumulative")?)?),
            };
            if state.is_terminal()
                && (state != order.state
                    || cumulative.map(|qty| qty.max(order.filled_qty))
                        != order.terminal_cumulative_qty)
            {
                return Err(invalid());
            }
            (state, cumulative, row.uint_field::<usize>("fill_count")?)
        } else {
            (
                order.state,
                order.terminal_cumulative_qty,
                order.fills.len(),
            )
        };
        let mut booked = Cash::ZERO;
        let mut fees = Cash::ZERO;
        let mut seen = std::collections::BTreeSet::new();
        let mut fills = Vec::new();
        for fill in order.fills.get(..count).ok_or_else(invalid)? {
            if fill.venue_order_id != report.venue_order_id
                || !seen.insert(&fill.native_trade_id)
                || !fill.qty.is_positive()
            {
                return Err(invalid());
            }
            booked = booked.checked_add(fill.qty)?;
            if fill.fee_asset == self.config.quote {
                fees = fees.checked_add(fill.fee)?;
            }
            // Exclude timestamps which a later independent Spot receipt can refine.
            fills.push(Json::array(vec![
                Json::str(&fill.native_trade_id),
                money(fill.qty),
                Json::str(fill.price.to_canonical()),
                money(fill.fee),
                Json::str(fill.fee_asset.as_str()),
                fill.gross_quote.map_or(Json::Null, money),
                Json::str(fill.source_report_digest.hex()),
            ]));
        }
        if historical.is_none() && (booked != order.filled_qty || fees != order.fees)
            || cumulative.is_some_and(|q| q < booked)
            || cumulative.is_some() != state.is_terminal()
            || report
                .native_trade_id
                .as_ref()
                .is_some_and(|id| seen.contains(id))
                && (report.kind != VenueReportKind::Filled
                    || self.match_settled_fill(order, report).is_none())
        {
            return Err(invalid());
        }
        let Verdict::Disputed(reason) = classify(order, state, booked, cumulative, report)? else {
            return Err(invalid());
        };
        let payload = Json::object()
            .set("schema", Json::str(SCHEMA))
            .set("disposition", Json::str(DISPOSITION))
            .set("order_id", Json::str(order.id.hex()))
            .set("strategy", Json::str(order.strategy.as_str()))
            .set("product", Json::str(order.product.as_str()))
            .set("prior_state", Json::str(state.as_str()))
            .set("prior_cumulative", cumulative.map_or(Json::Null, money))
            .set("booked_qty", money(booked))
            .set("booked_quote_fees", money(fees))
            .set("fill_count", Json::int(count as i64))
            .set(
                "fill_economics",
                Json::str(Digest::of_json(&Json::array(fills)).hex()),
            )
            .set("reason", Json::str(reason))
            .set("observed", report.to_json());
        Ok(external_order::bind_envelope(
            payload, generation, logical, mono,
        ))
    }

    fn check_terminal_dispute_event(
        &self,
        id: LogicalOrderId,
        event: &DomainEvent,
        historical: bool,
    ) -> Result<()> {
        if event.order_ref != Some(id)
            || event.event_type != DomainEventType::RecoveryObserved
            || event.logical_run != self.config.logical_run
            || event.domain_id != self.config.descriptor.risk_domain
            || event.provenance != "economic-core"
            || event.stream_epoch > self.stream_epoch
            || event.auth_generation > self.auth_generation
            || event.attempt_ref.is_some()
            || event.fill_ref.is_some()
            || event.strategy_instance.is_some()
            || !event.causal_refs.is_empty()
        {
            return Err(invalid());
        }
        let report = VenueReport::from_json(event.payload.get("observed").ok_or_else(invalid)?)?;
        let order = self.order(&id).ok_or_else(invalid)?;
        let expected = self.dispute_payload(
            order,
            &report,
            historical.then_some(&event.payload),
            event.auth_generation,
            &event.logical_time,
            &event.mono_time,
        )?;
        if event.payload != expected {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn replay_terminal_dispute(&mut self, event: &DomainEvent) -> Result<()> {
        let id = event.order_ref.ok_or_else(invalid)?;
        if self.terminal_disputed(&id)
            || self.financial_revision.checked_add(1) != Some(event.financial_revision)
        {
            return Err(invalid());
        }
        self.check_terminal_dispute_event(id, event, false)?;
        self.account_observations
            .terminal_disputes
            .insert(id, event.clone());
        self.update_local_position_claims(id);
        Ok(())
    }

    pub(super) fn validate_terminal_disputes(&self) -> Result<()> {
        let mut sequences = std::collections::BTreeSet::new();
        let mut revisions = std::collections::BTreeSet::new();
        for (&id, event) in &self.account_observations.terminal_disputes {
            if event.sequence == 0
                || event.sequence > self.seq
                || !sequences.insert(event.sequence)
                || event.financial_revision == 0
                || event.financial_revision > self.financial_revision
                || !revisions.insert(event.financial_revision)
                || event.sequence == self.seq && self.last_event_id != Some(event.event_id)
            {
                return Err(invalid());
            }
            self.check_terminal_dispute_event(id, event, event.sequence != self.seq)?;
        }
        Ok(())
    }
}
