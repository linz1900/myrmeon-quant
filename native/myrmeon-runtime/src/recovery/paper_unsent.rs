//! Match risk refusals separately from witnessed terminals on a simulated Spot book.
//! A missing terminal alone proves nothing. Match the original admission,
//! installation, writer refusal and release against the fully replayed Core.
use super::*;
use myrmeon_core::{
    event::{Action, DomainEventType as Kind, SpotFeePolicy, TransportFact, TransportKind},
    ids::{LogicalOrderId, Mode, Product, SendAttemptId},
    oms::OrderState,
};

pub(super) fn covered(
    core: &EconomicCore,
    epochs: &[DurableEpoch],
    terminals: &[VenueTerminalWitness],
) -> bool {
    let scope = &core.config().descriptor;
    if scope.mode != Mode::Paper
        || scope.product != Product::Spot
        || scope.spot_fees != SpotFeePolicy::Quote
        || core.archived_order_count() != 0
        || core.external_order_obligations().len() != 0
        || core.has_unresolved_settlement()
        || core.orders().count() <= terminals.len()
    {
        return false;
    }
    let mut refused = BTreeSet::new();
    for (_, o) in core.orders() {
        if o.state == OrderState::ProvenNotSent {
            if o.writer_started
                || o.handed_off
                || o.attempt_id.is_some()
                || o.cancel_attempt.is_some()
                || o.cancel_transport.is_some()
                || o.venue_order_id.is_some()
                || !o.fills.is_empty()
                || !o.fees.is_zero()
                || !o.filled_qty.is_zero()
                || o.terminal_cumulative_qty.is_some()
                || order_needs_recovery_observation(core, o)
            {
                return false;
            }
            refused.insert(o.id);
        }
    }
    // Every other order needs its own original terminal. A missing terminal
    // cannot turn a sent order into a refusal, or pay for a sibling's gap.
    if refused.len() + terminals.len() != core.orders().count() {
        return false;
    }
    let sent = core
        .accepted_receipts()
        .flat_map(|r| &r.order_refs)
        .filter(|r| !refused.contains(&r.logical_order_id));
    (terminals.is_empty() || paper_venue_terminals(core, terminals, sent))
        && verify(core, epochs, &refused).is_some()
}

fn verify(
    core: &EconomicCore,
    epochs: &[DurableEpoch],
    refused: &BTreeSet<LogicalOrderId>,
) -> Option<()> {
    let mut installed = BTreeMap::new();
    let mut closed = BTreeSet::new();
    let mut writers = BTreeSet::new();
    for epoch in epochs {
        let mut events = epoch.events.iter();
        while let Some(event) = events.next() {
            match event.event_type {
                Kind::DecisionAccepted => {
                    let record = core.decision(event.payload.str_field("decision_key").ok()?)?;
                    let receipt = &record.receipt;
                    if event.payload.get("receipt")? != &receipt.to_json()
                        || event.order_ref.is_some()
                        || event.attempt_ref.is_some()
                        || event.fill_ref.is_some()
                    {
                        return None;
                    }
                    if receipt.order_refs.is_empty() {
                        continue;
                    }
                    let [approved] = receipt.order_refs.as_slice() else {
                        return None;
                    };
                    let next = events.next()?;
                    let id = approved.logical_order_id;
                    if event.stream_epoch != epoch.epoch
                        || next.event_type != Kind::OrderInstalled
                        || next.order_ref != Some(id)
                        || (refused.contains(&id) && !admitted(core, event, next, id))
                        || installed.insert(id, next).is_some()
                    {
                        return None;
                    }
                }
                Kind::TransportInstalled => {
                    let id = event.order_ref?;
                    let install = *installed.get(&id)?;
                    let fact = TransportFact::from_json(&event.payload).ok()?;
                    if !writers.insert((fact.writer_id.clone(), fact.writer_sequence)) {
                        return None;
                    }
                    if !refused.contains(&id) {
                        if fact.kind == TransportKind::ProvenNotSent || fact.logical_order_id != id
                        {
                            return None;
                        }
                        continue;
                    }
                    let release = events.next()?;
                    let order = core.order(&id)?;
                    let attempt = SendAttemptId::derive(id, order.auth_generation, 0);
                    let expected = Json::object()
                        .set("reason", Json::str("PROVEN_NOT_SENT"))
                        .set("writer_id", Json::str(&fact.writer_id))
                        .set("writer_sequence", Json::int(fact.writer_sequence as i64));
                    if event.stream_epoch != epoch.epoch
                        || !closed.insert(id)
                        || event.sequence <= install.sequence
                        || event.financial_revision <= install.financial_revision
                        || event.sequence.checked_add(1)? != release.sequence
                        || release.financial_revision != event.financial_revision
                        || release.event_type != Kind::ReservationReleased
                        || release.payload != expected
                        || [event, release].iter().any(|e| {
                            e.order_ref != Some(id)
                                || e.attempt_ref != Some(attempt)
                                || !same_scope(install, e)
                        })
                        || fact.kind != TransportKind::ProvenNotSent
                        || fact.logical_order_id != id
                        || fact.attempt_id != attempt
                        || fact.causal_ref.is_some()
                        || fact.writer_id.trim().is_empty()
                        || fact.writer_sequence == 0
                        || fact.wire_digest
                            != crate::gateway::NotSentReason::RiskRestricted.wire_digest()
                        || fact.to_json() != event.payload
                    {
                        return None;
                    }
                }
                Kind::OrderInstalled => return None,
                _ if event
                    .order_ref
                    .is_some_and(|id| !refused.contains(&id) && installed.contains_key(&id)) => {}
                Kind::ReservationReleased => return None,
                _ if event.order_ref.is_some()
                    || event.attempt_ref.is_some()
                    || event.fill_ref.is_some() =>
                {
                    return None
                }
                _ => {}
            }
        }
    }
    let count = core.orders().count();
    (installed.len() == count
        && closed == *refused
        && core.accepted_receipts().flat_map(|r| &r.order_refs).count() == count)
        .then_some(())
}

fn same_scope(origin: &DomainEvent, row: &DomainEvent) -> bool {
    row.stream_epoch == origin.stream_epoch
        && row.strategy_instance == origin.strategy_instance
        && row.auth_generation == origin.auth_generation
        && row.domain_id == origin.domain_id
        && row.logical_run == origin.logical_run
        && row.logical_time.timeline_id == origin.logical_time.timeline_id
        && row.fill_ref.is_none()
        && row.payload_digest == Digest::of_json(&row.payload)
        && row.event_id == row.compute_event_id()
}

fn admitted(
    core: &EconomicCore,
    decision: &DomainEvent,
    install: &DomainEvent,
    id: LogicalOrderId,
) -> bool {
    let Some(order) = core.order(&id) else {
        return false;
    };
    let Ok(key) = decision.payload.str_field("decision_key") else {
        return false;
    };
    let Some(record) = core.decision(key) else {
        return false;
    };
    let receipt = &record.receipt;
    let [approved] = receipt.order_refs.as_slice() else {
        return false;
    };
    let Some(proposal) = record.original_proposal.as_ref() else {
        return false;
    };
    let [Action::PlaceIoc {
        venue,
        instrument,
        product,
        side,
        price,
        qty,
    }] = proposal.actions.as_slice()
    else {
        return false;
    };
    let cfg = core.config();
    let scope = &cfg.descriptor;
    let row = &install.payload;
    let released = match order.side {
        Side::Buy => approved.reserved_qty.is_zero() && order.released == approved.reserved_cash,
        Side::Sell => {
            approved.reserved_cash.is_zero()
                && approved.reserved_qty == approved.qty
                && order.released == Cash::from(approved.reserved_qty)
        }
    };
    released
        && order.released.is_positive()
        && approved.reserved_fee.is_zero()
        && !order.reduce_only
        && !order.close_only
        && order.native_order.is_none()
        && approved.native_order.is_none()
        && approved.buy_budget.is_none()
        && approved.perp_estimate.is_none()
        && approved.close_authority_ref.is_none()
        && !approved.perp_options.reduce_only
        && !approved.perp_options.close_only
        && approved.risk_contract_version == cfg.risk_contract_version
        && approved.mode == scope.mode
        && approved.domain == scope.risk_domain
        && approved.venue == scope.venue
        && approved.instrument == scope.instrument
        && approved.product == scope.product
        && approved.auth_generation == order.auth_generation
        && approved.strategy_instance == order.strategy
        && approved.client_order_id == order.client_order_id
        && approved.logical_order_id == order.id
        && approved.price == order.price
        && Cash::from(approved.qty) == order.qty
        && approved.deadline_mono_ns == order.deadline_mono_ns
        && approved.venue == order.venue
        && approved.instrument == order.instrument
        && approved.side == order.side
        && approved.product == order.product
        && *venue == order.venue
        && *instrument == order.instrument
        && *product == order.product
        && *price == order.price
        && *side == order.side
        && *qty == approved.qty
        && proposal.auth_generation == order.auth_generation
        && proposal.strategy_instance == order.strategy
        && proposal.logical_run == cfg.logical_run
        && decision.logical_run == cfg.logical_run
        && proposal.decision_key.as_string() == receipt.decision_key
        && decision.payload.get("original_proposal") == Some(&proposal.to_json())
        && proposal.payload_digest() == record.payload_digest
        && approved.logical_payload_digest == record.payload_digest
        && decision.payload.str_field("payload_digest").ok()
            == Some(record.payload_digest.hex().as_str())
        && decision.payload.int_field("actions") == Ok(1)
        && decision.payload.get("orders") == Some(&Json::array(vec![Json::str(id.hex())]))
        && decision.sequence.checked_add(1) == Some(install.sequence)
        && receipt.accepted_cursor == install.sequence
        && receipt.economic_revision == install.financial_revision
        && approved.economic_revision == receipt.economic_revision
        && decision.financial_revision == install.financial_revision
        && decision.logical_time.timeline_id == *core.timeline()
        && decision.domain_id == approved.domain
        && decision.auth_generation == order.auth_generation
        && decision.strategy_instance.as_ref() == Some(&order.strategy)
        && same_scope(decision, decision)
        && same_scope(decision, install)
        && install.event_type == Kind::OrderInstalled
        && install.order_ref == Some(id)
        && install.attempt_ref.is_none()
        && row.str_field("decision_key") == Ok(key)
        && row.str_field("strategy") == Ok(order.strategy.as_str())
        && row.str_field("order_id").ok() == Some(id.hex().as_str())
        && row.str_field("client_order_id") == Ok(order.client_order_id.as_str())
        && row.str_field("venue") == Ok(order.venue.as_str())
        && row.str_field("instrument") == Ok(order.instrument.as_str())
        && row.str_field("product") == Ok(order.product.as_str())
        && row.str_field("side") == Ok(order.side.as_str())
        && row.str_field("price").ok() == Some(order.price.to_canonical().as_str())
        && row.str_field("qty").ok() == Some(approved.qty.to_canonical().as_str())
        && row.str_field("reserved_cash").ok()
            == Some(approved.reserved_cash.to_canonical().as_str())
        && row.str_field("reserved_qty").ok() == Some(approved.reserved_qty.to_canonical().as_str())
        && row.get("reserved_fee").is_none()
        && row.int_field("created_logical_ns") == Ok(order.created_logical_ns)
        && row.int_field("deadline_mono_ns") == Ok(approved.deadline_mono_ns)
        && row.uint_field::<u64>("auth_generation") == Ok(approved.auth_generation)
        && row.bool_field("reduce_only") == Ok(false)
        && row.bool_field("close_only") == Ok(false)
}
