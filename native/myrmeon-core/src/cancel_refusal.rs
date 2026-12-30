//! A refused DELETE proves delivery, never cancellation. Only a separate,
//! trusted, exact OPEN read may make another authorization eligible.
//! Neither fact releases money, occupies a new attempt or starts a writer.
use super::*;
use crate::event::TransportKind::{CancelRefused, CancelRefusedOpen};
use std::collections::{BTreeMap, BTreeSet};

const OPEN_WRITER: &str = "economic-core:pm-refusal-open:";

fn invalid() -> EconError {
    EconError::Conflict {
        what: "invalid Polymarket cancellation refusal evidence",
    }
}

pub(super) fn state_schema(ranges: bool, disputes: bool, receipts: bool) -> &'static str {
    match (ranges, receipts) {
        (false, true) => "myrmeon-core-state/6",
        (true, true) => "myrmeon-core-state/7",
        (_, false) => terminal_evidence::state_schema(ranges, disputes),
    }
}

pub(super) fn validate_external_writer(fact: &TransportFact) -> Result<()> {
    if fact.kind == CancelRefusedOpen || fact.writer_id.starts_with(OPEN_WRITER) {
        return Err(invalid());
    }
    Ok(())
}

fn valid_clock(clock: &MonoTime) -> bool {
    !clock.boot_namespace.trim().is_empty() && clock.ticks_ns >= 0
}

// Receipts survive a subsequent authorization. The current cancel fields
// in OMS alone cannot distinguish a retired proof from a stripped one.
#[derive(Clone, Debug, Default)]
pub(super) struct Evidence(BTreeMap<SendAttemptId, Receipt>);

#[derive(Clone, Debug)]
struct Receipt {
    refused: TransportFact,
    open: Option<(TransportFact, Qty)>,
}

impl Evidence {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn authorized(&self, attempts: &BTreeMap<SendAttemptId, LogicalOrderId>) -> bool {
        self.0
            .iter()
            .all(|(attempt, receipt)| attempts.get(attempt) == Some(&receipt.refused.logical_order_id))
    }

    pub(super) fn json(&self) -> Json {
        Json::array(
            self.0
                .values()
                .map(|row| {
                    let mut entry = Json::object().set("refused", row.refused.to_json());
                    if let Some((fact, qty)) = &row.open {
                        entry = entry
                            .set("open", fact.to_json())
                            .set("verified_cumulative", Json::str(qty.to_canonical()));
                    }
                    entry
                })
                .collect(),
        )
    }

    pub(super) fn read(value: &Json) -> Result<Self> {
        let mut receipts = Self::default();
        for row in value.as_array().ok_or_else(invalid)? {
            let refused = TransportFact::from_json(row.get("refused").ok_or_else(invalid)?)?;
            let open = match row.get("open") {
                Some(fact) => Some((
                    TransportFact::from_json(fact)?,
                    Qty::parse(row.str_field("verified_cumulative")?)?,
                )),
                None => None,
            };
            if receipts
                .0
                .insert(refused.attempt_id, Receipt { refused, open })
                .is_some()
            {
                return Err(invalid());
            }
        }
        if receipts.is_empty() || receipts.json() != *value {
            return Err(invalid());
        }
        Ok(receipts)
    }
}

impl EconomicCore {
    fn validate_refusal(&self, order: &OrderEntry, fact: &TransportFact) -> Result<()> {
        validate_external_writer(fact)?;
        let scope = &self.config.descriptor;
        if !scope.mode.uses_native_venue()
            || scope.venue != order.venue
            || scope.product != Product::PredictionClaim
            || order.product != scope.product
            || self.instrument_base(&order.instrument).is_none()
            || order.venue.as_str() != "polymarket"
            || fact.kind != CancelRefused
            || fact.logical_order_id != order.id
            || fact.wire_digest != fact.attempt_id.0
            || fact.causal_ref.is_some()
            || fact.writer_id.trim().is_empty()
            || !(1..=i64::MAX as u64).contains(&fact.writer_sequence)
            || !valid_clock(&fact.clock)
            || self.client_index.get(order.client_order_id.as_str()) != Some(&order.id)
        {
            return Err(invalid());
        }
        Ok(())
    }

    // Use the booked prefix at read time. Later fills/terminal events must
    // restore without changing the identity of the earlier OPEN proof.
    fn refusal_open_fact(
        &self,
        order: &OrderEntry,
        refused: &TransportFact,
        cumulative: Qty,
        clock: &MonoTime,
    ) -> Result<TransportFact> {
        let native = order.venue_order_id.as_deref().ok_or_else(invalid)?;
        let hash = native.strip_prefix("0x").ok_or_else(invalid)?;
        let terms = order.native_order.as_ref().ok_or_else(invalid)?;
        let qty = Cash::from(cumulative);
        if !order.is_resting_prediction()
            || !valid_clock(clock)
            || hash.len() != 64
            || hash.bytes().all(|b| b == b'0')
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || self
                .venue_index
                .get(&self.venue_order_key(&order.instrument, native))
                != Some(&order.id)
            || !order.writer_started
            || order.attempt_id.is_none()
            || qty > order.filled_qty
            || qty >= order.qty
        {
            return Err(invalid());
        }
        terms.validate(
            &order.venue,
            order.product,
            order.side,
            order.buy_budget.is_some(),
            order.reduce_only,
        )?;
        let scope = &self.config.descriptor;
        let mut fills = Vec::new();
        let mut seen = BTreeSet::new();
        let mut booked = Cash::ZERO;
        let mut total = Cash::ZERO;
        let mut fees = Cash::ZERO;
        for fill in &order.fills {
            let key = crate::ids::NativeFillKey {
                venue: order.venue.clone(),
                account: scope.account.clone(),
                instrument: order.instrument.clone(),
                native_trade_id: fill.native_trade_id.clone(),
            }
            .digest();
            if fill.venue_order_id != native
                || fill.native_trade_id.is_empty()
                || !seen.insert(key)
                || !fill.qty.is_positive()
                || self.fill_index.get(&key) != Some(&order.id)
            {
                return Err(invalid());
            }
            if booked < qty {
                booked = booked.checked_add(fill.qty)?;
                fills.push(Json::str(fill.fill_digest.hex()));
            }
            total = total.checked_add(fill.qty)?;
            fees = fees.checked_add(fill.fee)?;
        }
        if booked != qty || total != order.filled_qty || fees != order.fees {
            return Err(invalid());
        }
        let binding = Json::object()
            .set("schema", Json::str("myrmeon-pm-cancel-refused-open/1"))
            .set("mode", Json::str(scope.mode.as_str()))
            .set("risk_domain", Json::str(scope.risk_domain.as_str()))
            .set("account", Json::str(scope.account.as_str()))
            .set("venue", Json::str(order.venue.as_str()))
            .set("instrument", Json::str(order.instrument.as_str()))
            .set("product", Json::str(order.product.as_str()))
            .set("order", Json::str(order.id.hex()))
            .set("strategy", Json::str(order.strategy.as_str()))
            .set("auth_generation", Json::int(order.auth_generation as i64))
            .set("client", Json::str(order.client_order_id.as_str()))
            .set("native", Json::str(native))
            .set("terms", terms.to_json())
            .set("side", Json::str(order.side.as_str()))
            .set("price", Json::str(order.price.to_canonical()))
            .set("qty", Json::str(order.qty.to_canonical()))
            .set(
                "placement",
                Json::str(order.attempt_id.ok_or_else(invalid)?.hex()),
            )
            .set("cancel", Json::str(refused.attempt_id.hex()))
            .set("verified_cumulative", Json::str(cumulative.to_canonical()))
            .set("booked", Json::array(fills));
        Ok(TransportFact {
            writer_id: format!("{OPEN_WRITER}{}", refused.attempt_id.hex()),
            writer_sequence: 1,
            logical_order_id: order.id,
            attempt_id: refused.attempt_id,
            kind: CancelRefusedOpen,
            wire_digest: Digest::of_json(&binding),
            causal_ref: Some(refused.content_digest()),
            clock: clock.clone(),
        })
    }

    /// Trusted native adapter only, after a signed read has verified the
    /// original order and its complete trade history. The proof is never
    /// accepted for an uncertain delivery or an unbound native identity.
    pub fn confirm_cancel_refusal_open(
        &mut self,
        order_id: LogicalOrderId,
        attempt: SendAttemptId,
        native_order_id: &str,
        verified_cumulative: Qty,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        let order = self.orders.get(&order_id).ok_or_else(invalid)?;
        let receipt = self.cancel_refusals.0.get(&attempt).ok_or_else(invalid)?;
        if order.cancel_attempt != Some(attempt)
            || receipt.refused.logical_order_id != order_id
            || order.venue_order_id.as_deref() != Some(native_order_id)
            || Cash::from(verified_cumulative) != order.filled_qty
            || logical.timeline_id != self.timeline
        {
            return Err(invalid());
        }
        if let Some((_, prior)) = &receipt.open {
            return if *prior == verified_cumulative && order.cancel_transport == Some(CancelRefusedOpen) {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        let fact = self.refusal_open_fact(order, &receipt.refused, verified_cumulative, mono)?;
        self.install_checked_transport(&fact, logical, mono)
    }

    pub(super) fn check_refusal_event(&self, fact: &TransportFact, event: &DomainEvent) -> Result<()> {
        if !matches!(fact.kind, CancelRefused | CancelRefusedOpen) {
            return validate_external_writer(fact);
        }
        let order = self.orders.get(&fact.logical_order_id).ok_or_else(invalid)?;
        if event.payload != fact.to_json()
            || event.attempt_ref != Some(fact.attempt_id)
            || event.strategy_instance.as_ref() != Some(&order.strategy)
            || event.fill_ref.is_some()
            || event.provenance != "economic-core"
            || !event.causal_refs.is_empty()
            || self.financial_revision.checked_add(1) != Some(event.financial_revision)
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn apply_order_transport(
        &mut self,
        order: &mut OrderEntry,
        fact: &TransportFact,
        logical: &LogicalTime,
        mono: &MonoTime,
    ) -> Result<()> {
        if !matches!(fact.kind, CancelRefused | CancelRefusedOpen) {
            return order.install_transport(fact);
        }
        if logical.timeline_id != self.timeline || !valid_clock(mono) {
            return Err(invalid());
        }
        if fact.kind == CancelRefused {
            self.validate_refusal(order, fact)?;
            if self.cancel_refusals.0.contains_key(&fact.attempt_id) {
                return Err(invalid());
            }
            order.install_transport(fact)?;
            self.cancel_refusals.0.insert(
                fact.attempt_id,
                Receipt {
                    refused: fact.clone(),
                    open: None,
                },
            );
            return Ok(());
        }

        let receipt = self.cancel_refusals.0.get(&fact.attempt_id).ok_or_else(invalid)?;
        let native = order.venue_order_id.as_deref().ok_or_else(invalid)?;
        let cumulative = order.filled_qty.to_qty()?;
        if receipt.open.is_some()
            || receipt.refused.logical_order_id != order.id
            || order.cancel_attempt != Some(fact.attempt_id)
            || order.cancel_transport != Some(CancelRefused)
            || !matches!(
                (order.state, order.filled_qty.is_zero()),
                (OrderState::Acked, true) | (OrderState::PartiallyFilled, false)
            )
            || order.terminal_cumulative_qty.is_some()
            || self.terminal_disputed(&order.id)
            || self.pending_fills.values().any(|(id, _, _)| *id == order.id)
            || self.account_observations.conflicts_with_order_identity(
                order,
                order.client_order_id.as_str(),
                native,
            )
            || *fact != self.refusal_open_fact(order, &receipt.refused, cumulative, mono)?
        {
            return Err(invalid());
        }
        self.cancel_refusals
            .0
            .get_mut(&fact.attempt_id)
            .ok_or_else(invalid)?
            .open = Some((fact.clone(), cumulative));
        order.cancel_transport = Some(CancelRefusedOpen);
        Ok(())
    }

    pub(super) fn validate_cancel_refusals(&self) -> Result<()> {
        let rows = &self.cancel_refusals.0;
        let mut identities = BTreeSet::new();
        for (attempt, row) in rows {
            let order = self
                .orders
                .get(&row.refused.logical_order_id)
                .ok_or_else(invalid)?;
            self.validate_refusal(order, &row.refused)?;
            if order.cancel_attempt.is_none() || *attempt != row.refused.attempt_id {
                return Err(invalid());
            }
            if let Some((fact, qty)) = &row.open {
                if *fact != self.refusal_open_fact(order, &row.refused, *qty, &fact.clock)? {
                    return Err(invalid());
                }
            } else if order.cancel_attempt != Some(*attempt) {
                return Err(invalid());
            }
            for fact in std::iter::once(&row.refused).chain(row.open.iter().map(|(fact, _)| fact)) {
                let key = (fact.writer_id.clone(), fact.writer_sequence);
                if self
                    .transport_seen
                    .get(&key)
                    .is_none_or(|digest| digest.is_some_and(|d| d != fact.content_digest()))
                    || self
                        .writer_sequences
                        .get(&fact.writer_id)
                        .is_none_or(|seq| *seq < fact.writer_sequence)
                    || !identities.insert(key)
                {
                    return Err(invalid());
                }
            }
        }
        for order in self.orders.values() {
            let receipt = order.cancel_attempt.and_then(|attempt| rows.get(&attempt));
            match (order.cancel_transport, receipt) {
                (Some(CancelRefused | CancelRefusedOpen), Some(row))
                    if order.id == row.refused.logical_order_id
                        && (order.cancel_transport == Some(CancelRefusedOpen)) == row.open.is_some() => {}
                (Some(CancelRefused | CancelRefusedOpen), _) | (_, Some(_)) => return Err(invalid()),
                _ => {}
            }
        }
        if self
            .transport_seen
            .keys()
            .any(|key| key.0.starts_with(OPEN_WRITER) && !identities.contains(key))
            || self.writer_sequences.iter().any(|(writer, seq)| {
                writer.starts_with(OPEN_WRITER)
                    && (*seq != 1 || !identities.contains(&(writer.clone(), *seq)))
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
}
