//! A complete, account-local replay proof for a paused snapshot Worker.
//! No replay grant or execution state can be obtained from this proof alone.
use super::*;
use myrmeon_core::event::DomainEventType;
use myrmeon_core::ids::{Mode, Product, StrategyId};
use myrmeon_core::oms::OrderState;

#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
#[path = "paper_settlement_partial.rs"]
pub(crate) mod partial;

#[path = "paper_settlement_split.rs"]
mod split;
pub(crate) use split::{matches as split_matches, SCHEMA as SPLIT_SCHEMA};

pub(crate) fn ledger(core: &EconomicCore) -> String {
    Digest::of_json(&core.ledger().to_state_json()).hex()
}

pub(crate) const BATCH: &str = "myrmeon-paper-pending-batch/1";

/// Every target order must belong to the same accepted decision. Keep
/// proposal order for the seal, independently of the order of delivery.
pub(crate) fn pending(core: &EconomicCore, target: &StrategyId, batch: bool) -> Option<Json> {
    let scope = &core.config().descriptor;
    if scope.mode != Mode::Paper
        || scope.product != Product::Spot
        || core.archived_order_count() != 0
        || core.has_unresolved_settlement()
        || core.external_order_obligations().len() != 0
    {
        return None;
    }
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if partial::sibling_marker() {
        return partial::pending_interleaved(core, target, batch);
    }
    split::pending_set(core, target, batch)
}

/// Match the Core proposal limit. A singleton still has its own schema.
pub(crate) fn valid_batch(count: usize) -> bool {
    (2..=myrmeon_core::core::MAX_PROPOSAL_ACTIONS).contains(&count)
}

/// Preserve the original single-sibling encoding. Mixed encodings cannot
/// establish the complete open set.
pub(crate) fn siblings(order: &Json) -> Option<&[Json]> {
    match (order.get("sibling_order"), order.get("sibling_orders")) {
        (None, None) => Some(&[]),
        (Some(row), None) => Some(std::slice::from_ref(row)),
        (None, Some(rows)) => rows.as_array().filter(|a| a.len() > 1).map(Vec::as_slice),
        _ => None,
    }
}

#[test]
fn paper_pending_bounds_require_the_core_limit_and_unambiguous_siblings() {
    let max = myrmeon_core::core::MAX_PROPOSAL_ACTIONS;
    assert!(!valid_batch(1));
    assert!(valid_batch(2) && valid_batch(3) && valid_batch(max));
    assert!(!valid_batch(max + 1));
    let one = Json::object().set("sibling_order", Json::str("a"));
    assert_eq!(siblings(&one).unwrap().len(), 1);
    let multiple = Json::array(vec![Json::str("a"), Json::str("b")]);
    assert_eq!(siblings(&Json::object().set("sibling_orders", multiple.clone())).unwrap().len(), 2);
    assert!(siblings(&one.set("sibling_orders", multiple)).is_none());
    assert!(siblings(&Json::object().set("sibling_orders", Json::array(vec![]))).is_none());
}

fn pending_row(
    core: &EconomicCore,
    target: &StrategyId,
    order: &myrmeon_core::oms::OrderEntry,
) -> Option<Json> {
    let scope = &core.config().descriptor;
    if &order.strategy != target
        || order.product != scope.product
        || order.venue != scope.venue
        || order.side != Side::Buy
        || order.native_order.is_some()
        || order.buy_budget.is_some()
        || order.terminal_cumulative_qty.is_some()
        || order.cancel_attempt.is_some()
        || !order.writer_started
        || !order.handed_off
        || order.attempt_id.is_none()
        || !order.reserved_cash.is_positive()
        || order.auth_generation != core.auth_generation()
    {
        return None;
    }
    let venue_id = order
        .venue_order_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())?;
    let mut refs = core
        .accepted_receipts()
        .flat_map(|r| &r.order_refs)
        .filter(|r| r.logical_order_id == order.id || r.client_order_id == order.client_order_id);
    let approved = refs.next()?;
    if refs.next().is_some()
        || approved.mode != scope.mode
        || approved.domain != scope.risk_domain
        || approved.logical_order_id != order.id
        || approved.client_order_id != order.client_order_id
        || approved.strategy_instance != *target
        || approved.auth_generation != order.auth_generation
        || approved.product != order.product
        || approved.venue != order.venue
        || approved.instrument != order.instrument
        || approved.side != order.side
        || approved.price != order.price
        || Cash::from(approved.qty) != order.qty
        || approved.reserved_cash != split::original_hold(core, order)?
        || approved.native_order.is_some()
        || approved.buy_budget.is_some()
    {
        return None;
    }
    Some(
        Json::object()
            .set("order_ref", Json::str(order.id.hex()))
            .set("client_order_id", Json::str(order.client_order_id.as_str()))
            .set("venue_order_id", Json::str(venue_id))
            .set("strategy", Json::str(target.as_str()))
            .set(
                "approved_digest",
                Json::str(Digest::of_json(&approved.to_json()).hex()),
            )
            .set(
                "order_digest",
                Json::str(Digest::of_json(&order.to_state_json()).hex()),
            ),
    )
}

/// Require exactly one group per pending IOC, with no intervening events.
/// Each group contains the fill, terminal, and (for tape replay) observation.
pub(super) fn witness(opening: &EconomicCore, epochs: &[DurableEpoch]) -> Option<Json> {
    // An enrolled split execution must never be reinterpreted as whole fills.
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    if partial::enabled() || partial::fee_marker() || partial::sibling_marker() || partial::first_marker() {
        return partial::witness(opening, epochs);
    }
    // Consecutive fills may straddle a single-order pause. Match the
    // complete open set at each candidate boundary, never a suffix alone.
    let whole = witness_for(opening, epochs, true).or_else(|| witness_for(opening, epochs, false));
    if whole.is_some() && !split::crosses_owners(epochs) {
        return whole;
    }
    split::witness(opening, epochs).or(whole)
}

fn witness_for(opening: &EconomicCore, epochs: &[DurableEpoch], batch: bool) -> Option<Json> {
    use DomainEventType::*;
    // Only the latest adjacent pause and replacement may settle the next
    // release. Replay all earlier epochs into the image at the pause seal.
    let [prior @ .., first, second] = epochs else { return None };
    if opening.seq() != 0
        || opening.config().descriptor.mode != Mode::Paper
        || epochs.iter().enumerate().any(|(i, epoch)| epoch.epoch != i as u64 + 1)
    {
        return None;
    }
    let (account, recovered) = second.events.split_last()?;
    if account.event_type != RecoveryObserved
        || account.order_ref.is_some()
        || account.fill_ref.is_some()
        || account.attempt_ref.is_some()
        || account.strategy_instance.is_some()
    {
        return None;
    }
    // A crash may split the pair. The old writer contributes complete
    // fill/terminal pairs. The new writer must also prove each tape row.
    let count: usize = if batch { 2 } else { 1 };
    if recovered.len() % 3 != 0 {
        return None;
    }
    let direct = count.checked_sub(recovered.len() / 3)?;
    let (prefix, delivered) = first
        .events
        .split_at_checked(first.events.len().checked_sub(direct * 2)?)?;
    let groups = delivered.chunks_exact(2).chain(recovered.chunks_exact(3));
    if !groups
        .clone()
        .all(|g| g[0].event_type == FillApplied && g[1].event_type == OrderTerminal)
    {
        return None;
    }
    let anchor = prefix.last()?;
    let target = groups.clone().next()?[0].strategy_instance.as_ref()?;
    if !prior.is_empty() {
        // The paused writer can have appended a direct terminal pair after
        // the seal. Bind its actual end separately from the sealed prefix.
        let end = first.events.last()?;
        if end.sequence != first.durable_prefix || end.event_id != first.durable_digest
            || account.sequence != second.durable_prefix || account.event_id != second.durable_digest
        {
            return None;
        }
    }
    let history = prior.iter().flat_map(|epoch| &epoch.events).chain(prefix);
    let mut image = opening.clone();
    image.replay_batch_atomic(&history.collect::<Vec<_>>()).ok()?;
    let original = pending(&image, target, batch)?;
    if image.seq() != anchor.sequence || image.last_event_id() != Some(anchor.event_id) {
        return None;
    }
    let orders = if batch {
        original.get("orders")?.as_array()?.as_slice()
    } else {
        std::slice::from_ref(&original)
    };
    if orders.len() != count || !siblings(&original)?.is_empty() {
        return None;
    }
    let before = ledger(&image);
    let revision = image.financial_revision();
    let mut pairs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for group in groups {
        let fill = &group[0];
        let terminal = &group[1];
        let evidence = group.get(2);
        let order_id = fill.order_ref?;
        let original = orders
            .iter()
            .find(|row| row.str_field("order_ref").ok() == Some(order_id.hex().as_str()))?;
        if !seen.insert(order_id)
            || fill.strategy_instance.as_ref() != Some(target)
            || fill.auth_generation != image.auth_generation()
            || terminal.auth_generation != image.auth_generation()
        {
            return None;
        }
        if fill.event_type != FillApplied
            || terminal.event_type != OrderTerminal
            || fill.fill_ref.is_none()
            || terminal.order_ref != Some(order_id)
            || terminal.strategy_instance.as_ref() != Some(target)
            || terminal.payload.str_field("state") != Ok("FILLED")
            || terminal.payload.get("report") != fill.payload.get("report")
            || fill.payload.get("report")?.str_field("provenance").ok()?
                != if evidence.is_some() {
                    "recovery-observed"
                } else {
                    "sim-venue"
                }
            || account.auth_generation != fill.auth_generation
            || evidence.is_some_and(|e| {
                e.event_type != RecoveryObserved
                    || e.order_ref != fill.order_ref
                    || e.fill_ref != fill.fill_ref
                    || e.attempt_ref.is_some()
                    || e.strategy_instance.is_some()
                    || e.auth_generation != fill.auth_generation
                    || e.logical_time != fill.logical_time
                    || e.mono_time != fill.mono_time
            })
        {
            return None;
        }

        image
            .replay_batch_atomic(&group.iter().collect::<Vec<_>>())
            .ok()?;
        let closed = image.order(&order_id)?;
        if closed.state != OrderState::Filled
            || closed.fills.len() != 1
            || closed.filled_qty != closed.qty
            || closed.fills[0].venue_order_id != original.str_field("venue_order_id").ok()?
            || image.order_obligation_open(closed)
            || image.has_unresolved_settlement()
        {
            return None;
        }
        if let Some(row) = evidence {
            // Core synthesizes the tape fill on the recovery timeline. The
            // separate terminal event records completion of the whole order.
            let report = fill.payload.get("report")?;
            if report.str_field("kind").ok()? != VenueReportKind::PartiallyFilled.as_str()
                || report.get("time")?.str_field("timeline").ok()? != image.timeline().as_str()
            {
                return None;
            }
            if !matches_tape(
                &row.payload,
                &fill.payload,
                closed.fills[0].at_ns,
                fill.logical_time.ticks_ns,
            ) {
                return None;
            }
        }

        pairs.push(
            Json::object()
                .set("order_ref", Json::str(order_id.hex()))
                .set("fill_event", Json::str(fill.event_id.hex()))
                .set("terminal_event", Json::str(terminal.event_id.hex())),
        );
    }
    if image.orders().any(|(_, o)| image.order_obligation_open(o)) {
        return None;
    }
    // PAPER observation clocks can advance after the statement was taken.
    // Require coverage of actual executions, including sibling strategies.
    let last_fill = image
        .orders()
        .flat_map(|(_, order)| &order.fills)
        .map(|record| record.at_ns)
        .max()?;
    let settled = ledger(&image);
    if !clean_account(image, account, last_fill) {
        return None;
    }
    let proof = if batch {
        Json::object()
            .set("schema", Json::str("myrmeon-paper-settlement/2"))
            .set("executions", Json::array(pairs))
    } else {
        let pair = pairs.first()?;
        Json::object()
            .set("schema", Json::str("myrmeon-paper-settlement/1"))
            .set("fill_event", pair.get("fill_event")?.clone())
            .set("terminal_event", pair.get("terminal_event")?.clone())
    };
    let proof = if prior.is_empty() {
        proof
    } else {
        proof
            .set("service_epoch", Json::int(first.epoch as i64))
            .set("service_head", Json::str(first.durable_digest.hex()))
            .set("settlement_epoch", Json::int(second.epoch as i64))
            .set("auth_generation", Json::int(account.auth_generation as i64))
    };
    Some(
        proof
            .set("pending_order", original)
            .set("durable_prefix", Json::int(anchor.sequence as i64))
            .set("durable_digest", Json::str(anchor.event_id.hex()))
            .set("economic_revision", Json::int(revision as i64))
            .set("ledger_digest", Json::str(before))
            .set("settled_ledger_digest", Json::str(settled))
            .set("prior_head", Json::str(account.event_id.hex())),
    )
}

// Core replay has already recomputed and checked the entire FillApplied payload.
fn matches_tape(receipt: &Json, fill: &Json, occurrence: i64, observed: i64) -> bool {
    if occurrence <= 0 {
        return false;
    }
    let mut row = Json::object()
        .set("source", Json::str("venue-account-trade-tape"))
        .set("occurrence_ns", Json::int(occurrence))
        .set("observed_logical_ns", Json::int(observed));
    for key in ["native_trade_id", "qty", "price", "economic_fill_id"] {
        let Some(value) = fill.get(key) else {
            return false;
        };
        row = row.set(key, value.clone());
    }
    receipt == &row
}

fn clean_account(image: EconomicCore, account: &DomainEvent, last_fill: i64) -> bool {
    account.payload.get("witness").and_then(|w| w.get("settlements"))
        .and_then(Json::as_array).is_some_and(Vec::is_empty)
        && reconciled_account(image, account, last_fill)
}

fn reconciled_account(mut image: EconomicCore, account: &DomainEvent, last_fill: i64) -> bool {
    let payload = &account.payload;
    let Some(witness) = payload.get("witness") else {
        return false;
    };
    let Some(coverage) = witness.get("coverage") else {
        return false;
    };
    payload.str_field("disposition") == Ok("ACCOUNT_DIFFERENCES")
        && payload
            .get("differences")
            .and_then(Json::as_array)
            .is_some_and(|d| d.is_empty())
        && witness.str_field("schema") == Ok("myrmeon-account-witness/1")
        && coverage.bool_field("complete") == Ok(true)
        && coverage.int_field("from_ns") == Ok(0)
        && witness
            .int_field("cutoff_ns")
            .is_ok_and(|cut| cut > 0 && cut >= last_fill && coverage.int_field("through_ns") == Ok(cut))
        && witness.get("positions").and_then(Json::as_array).is_some_and(Vec::is_empty)
        // The sole outstanding order closed. A locked amount cannot be
        // explained by the prefix, even if the total matches.
        && witness.get("balances").and_then(Json::as_array).is_some_and(|rows| {
            rows.iter().all(|row| {
                row.str_field("locked").and_then(Cash::parse) == Ok(Cash::ZERO)
            })
        })
        // Consume only the shadow. Recompute identity, asset coverage and
        // balances instead of trusting the journal's empty differences list.
        && if image.split_paper_terminals().next().is_some() {
            image.reconcile_split_paper_quotes(witness, &account.logical_time, &account.mono_time) == Ok(0)
        } else {
            image.reconcile_account_witness(witness, &account.logical_time, &account.mono_time)
                .is_ok_and(|issues| issues.is_empty())
        }
}

#[path = "paper_settlement_continuity.rs"]
mod continuity;
pub(super) use continuity::for_resume;

#[cfg(test)]
#[path = "paper_settlement_tests.rs"]
mod tests;
