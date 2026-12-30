//! Split a single controlled simulator execution into the delivered gross
//! trade and the first separate charge. Never alter the native history.
use super::*;
use myrmeon_core::event::VenueReport;
use std::sync::OnceLock;

const TRADE: &str = "binance-spott3";
static OWNER: OnceLock<bool> = OnceLock::new();

fn invalid() -> EconError {
    EconError::Conflict {
        what: "controlled PAPER fee confirmation history mismatch",
    }
}

pub(crate) fn install() {
    use paper_settlement::partial;
    let selected = partial::first_fee();
    assert_eq!(partial::first_marker(), selected);
    assert!(!selected || Path::new("fixture-repeat-reports").is_file());
    OWNER.set(selected).unwrap();
}

pub(crate) fn enabled() -> bool {
    OWNER.get() == Some(&true)
}

pub(crate) fn deferred(report: &VenueReport) -> bool {
    enabled() && report.native_trade_id.as_deref() == Some(TRADE)
}

fn gross(report: &mut VenueReport) -> Result<()> {
    if report.native_trade_id.as_deref() != Some(TRADE)
        || report.kind != VenueReportKind::Filled
        || report.venue.as_str() != "binance-spot"
        || report.instrument.as_str() != "BTCUSDT"
        || report.price != Price::parse("101")?
        || report.qty != Qty::parse("0.2")?
        || report.gross_quote != Some(Cash::parse("20.2")?)
        || report.fee != Cash::parse("0.0202")?
        || report.fee_asset.as_str() != "USDT"
        || report.time.ticks_ns <= 0
        || report.claim_position.is_some()
        || report.provenance != "sim-venue"
    {
        return Err(invalid());
    }
    report.fee = Cash::ZERO;
    Ok(())
}

pub(crate) fn deliver(mut report: VenueReport) -> VenueReport {
    if deferred(&report) {
        gross(&mut report).expect("original t3 execution");
    }
    report
}

fn facts(witness: &Json) -> Result<&Json> {
    let fees = witness.get("paper_first_fees").ok_or_else(invalid)?;
    let Some([first, second]) = fees.as_array().map(Vec::as_slice) else {
        return Err(invalid());
    };
    if first != second
        || first.str_field("fact_id")? != "first-fee-t3"
        || first.str_field("fee")? != "0.0202"
        || first
            .get("hold")
            .and_then(|h| h.str_field("native_trade_id").ok())
            != Some(TRADE)
    {
        return Err(invalid());
    }
    Ok(fees)
}

pub(crate) fn reconcile(
    core: &mut EconomicCore,
    witness: &Json,
    logical: &LogicalTime,
    mono: &MonoTime,
) -> Result<usize> {
    let fees = facts(witness)?;
    let page = Json::object()
        .set("schema", Json::str("myrmeon-paper-first-fees/1"))
        .set("statement", witness.clone())
        .set("fees", fees.clone());
    core.reconcile_paper_first_fees(&page, logical, mono)
}

// The ordinary PAPER coverage diagnostic requires a venue terminal for every
// accepted order. In this private fee fixture one direct sale can instead
// have a durable zero-byte outcome. This evidence only admits stopped replay.
#[derive(Clone, Copy)]
pub(super) struct Unsent(myrmeon_core::ids::LogicalOrderId);

impl Unsent {
    pub(super) fn order_id(self) -> String {
        self.0.hex()
    }
}

pub(super) fn verify_unsent(
    core: &EconomicCore,
    epochs: &[DurableEpoch],
) -> Result<Option<Unsent>> {
    use myrmeon_core::event::Action;
    use myrmeon_core::event::{
        DecisionReceipt, DomainEventType as Kind, TransportFact, TransportKind,
    };
    use myrmeon_core::ids::{Mode, Product, SendAttemptId};
    use myrmeon_core::oms::OrderState;

    let mut unsent = core
        .orders()
        .filter(|(_, o)| o.state == OrderState::ProvenNotSent);
    let Some((id, order)) = unsent.next() else {
        return Ok(None);
    };
    if unsent.next().is_some()
        || order.side != Side::Sell
        || order.writer_started
        || order.handed_off
        || order.attempt_id.is_some()
        || order.cancel_attempt.is_some()
        || order.cancel_transport.is_some()
        || order.venue_order_id.is_some()
        || !order.fills.is_empty()
        || !order.fees.is_zero()
        || !order.filled_qty.is_zero()
        || order.terminal_cumulative_qty.is_some()
        || order_needs_recovery_observation(core, order)
    {
        return Err(invalid());
    }
    // An absent venue row is never evidence of non-delivery. Require the
    // entire replayed order history to match the one placement attempt.
    let mut history = epochs
        .iter()
        .flat_map(|e| &e.events)
        .filter(|e| e.order_ref == Some(*id));
    let install = history.next().ok_or_else(invalid)?;
    let transport = history.next().ok_or_else(invalid)?;
    let release = history.next().ok_or_else(invalid)?;
    if history.next().is_some()
        || install.event_type != Kind::OrderInstalled
        || transport.event_type != Kind::TransportInstalled
        || release.event_type != Kind::ReservationReleased
        || transport.sequence.checked_add(1) != Some(release.sequence)
        || install.sequence.checked_add(1) != Some(transport.sequence)
    {
        return Err(invalid());
    }
    let decision = epochs
        .iter()
        .flat_map(|e| &e.events)
        .find(|e| e.sequence.checked_add(1) == Some(install.sequence))
        .ok_or_else(invalid)?;
    let receipt = DecisionReceipt::from_json(decision.payload.get("receipt").ok_or_else(invalid)?)?;
    let [approved] = receipt.order_refs.as_slice() else {
        return Err(invalid());
    };
    let scope = &core.config().descriptor;
    let record = core.decision(&receipt.decision_key).ok_or_else(invalid)?;
    let proposal = record.original_proposal.as_ref().ok_or_else(invalid)?;
    let [Action::PlaceIoc {
        venue,
        instrument,
        product,
        side,
        price,
        qty,
    }] = proposal.actions.as_slice()
    else {
        return Err(invalid());
    };
    if scope.mode != Mode::Paper
        || scope.product != Product::Spot
        || approved.mode != scope.mode
        || approved.domain != scope.risk_domain
        || approved.venue != scope.venue
        || approved.instrument != scope.instrument
        || approved.product != scope.product
        || approved.economic_revision != receipt.economic_revision
        || approved.logical_payload_digest != record.payload_digest
        || proposal.payload_digest() != record.payload_digest
        || receipt.decision_key != proposal.decision_key.as_string()
        || install.payload.str_field("decision_key")? != receipt.decision_key
        || *venue != order.venue
        || *instrument != order.instrument
        || *product != order.product
        || *side != order.side
        || *price != order.price
        || *qty != approved.qty
        || approved.price != order.price
        || Cash::from(approved.qty) != order.qty
        || approved.reserved_qty != approved.qty
        || approved.deadline_mono_ns != order.deadline_mono_ns
        || order.reduce_only
        || order.close_only
        || order.native_order.is_some()
        || approved.perp_options.reduce_only
        || approved.perp_options.close_only
        || !approved.reserved_cash.is_zero()
        || !approved.reserved_fee.is_zero()
        || !order.reserved_qty.is_zero()
        || !order.reserved_cash.is_zero()
        || !order.reserved_fee.is_zero()
    {
        return Err(invalid());
    }
    let fact = TransportFact::from_json(&transport.payload)?;
    let attempt = SendAttemptId::derive(*id, order.auth_generation, 0);
    let expected = Json::object()
        .set("reason", Json::str("PROVEN_NOT_SENT"))
        .set("writer_id", Json::str(&fact.writer_id))
        .set("writer_sequence", Json::int(fact.writer_sequence as i64));
    if decision.event_type != Kind::DecisionAccepted
        || receipt.accepted_cursor != install.sequence
        || receipt.economic_revision != install.financial_revision
        || receipt.economic_revision.checked_add(1) != Some(transport.financial_revision)
        || transport.financial_revision != release.financial_revision
        || !core.accepted_receipts().any(|known| known == &receipt)
        || approved.logical_order_id != *id
        || approved.client_order_id != order.client_order_id
        || approved.auth_generation != order.auth_generation
        || approved.strategy_instance != order.strategy
        || approved.venue != order.venue
        || approved.instrument != order.instrument
        || approved.side != order.side
        || approved.product != order.product
        || order.released != Cash::from(approved.reserved_qty)
        || !order.released.is_positive()
        || [decision, install, transport, release].iter().any(|e| {
            e.stream_epoch != install.stream_epoch
                || e.strategy_instance.as_ref() != Some(&order.strategy)
                || e.auth_generation != order.auth_generation
                || e.fill_ref.is_some()
                || e.domain_id != approved.domain
                || e.logical_run != decision.logical_run
        })
        || transport.attempt_ref != Some(attempt)
        || release.attempt_ref != Some(attempt)
        || fact.attempt_id != attempt
        || fact.logical_order_id != *id
        || fact.kind != TransportKind::ProvenNotSent
        || fact.to_json() != transport.payload
        || fact.writer_id.is_empty()
        || fact.writer_sequence == 0
        // A closed send gate can win the same pre-write race as a risk veto.
        // Neither digest explains the cause of the stop. Require the entire
        // original unsent attempt and release before excluding one terminal.
        || (fact.wire_digest != Digest::of(b"transport-zero-prefix")
            && fact.wire_digest != crate::gateway::NotSentReason::RiskRestricted.wire_digest()
            && fact.wire_digest != crate::gateway::NotSentReason::StopClosed.wire_digest())
        || transport.payload_digest != Digest::of_json(&transport.payload)
        || transport.event_id != transport.compute_event_id()
        || release.payload != expected
    {
        return Err(invalid());
    }
    Ok(Some(Unsent(*id)))
}

pub(super) fn covered(
    core: &EconomicCore,
    terminals: &[VenueTerminalWitness],
    proof: Option<Unsent>,
) -> bool {
    let Some(Unsent(id)) = proof else {
        return core.paper_terminal_coverage(terminals);
    };
    if core.orders().count() != terminals.len() + 1
        || !core.order(&id).is_some_and(|order| {
            order.state == myrmeon_core::oms::OrderState::ProvenNotSent
                && !order_needs_recovery_observation(core, order)
        })
    {
        return false;
    }
    let mut skipped = false;
    let sent = core
        .accepted_receipts()
        .flat_map(|r| &r.order_refs)
        .filter(|r| {
            if r.logical_order_id != id || skipped {
                return true;
            }
            skipped = true;
            false
        });
    paper_venue_terminals(core, terminals, sent) && skipped
}

// Validate the full tape before any debit on the real owner. The ordinary
// terminal check requires every obligation to be clear, so run it on a
// disposable post-charge image. The public diagnostic stays pre-charge.
pub(super) fn validate_coverage(
    core: Option<&EconomicCore>,
    trades: Option<&[VenueTrade]>,
    terminals: &[VenueTerminalWitness],
    statement: Option<&Json>,
    logical: &LogicalTime,
    mono: &MonoTime,
    unsent: Option<Unsent>,
) -> Result<()> {
    let core = core.ok_or_else(invalid)?;
    let trades = trades.ok_or_else(invalid)?;
    let expected: usize = core.orders().map(|(_, o)| o.fills.len()).sum();
    let mut seen = BTreeSet::new();
    if trades.len() != expected || !matches!(expected, 4 | 5) {
        return Err(invalid());
    }
    for t in trades {
        let order = core
            .order_by_client_id(&t.client_order_id)
            .ok_or_else(invalid)?;
        let fill = order.has_fill(&t.native_trade_id).ok_or_else(invalid)?;
        if !seen.insert(&t.native_trade_id)
            || t.instrument.as_ref() != Some(&order.instrument)
            || t.venue_order_id != fill.venue_order_id
            || t.side != order.side
            || t.fee_asset.as_ref() != Some(&fill.fee_asset)
            || t.fee != fill.fee
            || t.price != fill.price
            || Cash::from(t.qty) != fill.qty
            || t.gross_quote != fill.gross_quote
            || t.at_ns != fill.at_ns
            || t.claim_position.is_some()
        {
            return Err(invalid());
        }
    }
    let mut image = core.clone();
    reconcile(&mut image, statement.ok_or_else(invalid)?, logical, mono)?;
    if !covered(&image, terminals, unsent) {
        return Err(invalid());
    }
    Ok(())
}

// read_venue_history has checked the unmodified companion and trade chain.
// Require both independent rows and the exact delayed fact before deriving
// the volatile execution projection used by normal Core reconciliation.
pub(super) fn project(inputs: &mut ReconciliationInputs) -> Result<()> {
    let statement = inputs.account.as_ref().ok_or_else(invalid)?;
    let fact = &facts(statement)?.as_array().ok_or_else(invalid)?[0];
    let mut terminals = inputs
        .terminals
        .iter_mut()
        .filter(|r| r.report.native_trade_id.as_deref() == Some(TRADE));
    let terminal = terminals.next().ok_or_else(invalid)?;
    let mut trades = inputs
        .observed_trades
        .as_mut()
        .ok_or_else(invalid)?
        .iter_mut()
        .filter(|r| r.native_trade_id == TRADE);
    let trade = trades.next().ok_or_else(invalid)?;
    let report = &mut terminal.report;
    if terminals.next().is_some()
        || trades.next().is_some()
        || terminal.cumulative_qty != Qty::parse("0.4")?
        || trade.side != Side::Buy
        || trade.claim_position.is_some()
        || trade.venue_order_id != report.venue_order_id
        || trade.client_order_id != report.client_order_id
        || trade.instrument.as_ref() != Some(&report.instrument)
        || trade.qty != report.qty
        || trade.price != report.price
        || trade.gross_quote != report.gross_quote
        || trade.fee_asset.as_ref() != Some(&report.fee_asset)
        || trade.fee != report.fee
        || trade.at_ns != report.time.ticks_ns
        || fact.int_field("at_ns")? != trade.at_ns
    {
        return Err(invalid());
    }
    gross(report)?;
    if fact
        .get("hold")
        .ok_or_else(invalid)?
        .str_field("report_digest")?
        != report.report_digest().hex()
    {
        return Err(invalid());
    }
    trade.fee = Cash::ZERO;
    Ok(())
}
