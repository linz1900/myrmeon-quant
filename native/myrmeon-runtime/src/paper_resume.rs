//! Fresh authorization for one explicitly paused PAPER strategy.
//! The prepared generation is private to the candidate until file verification.
use super::*;

#[cfg(all(
    test,
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
use crate::recovery::paper_settlement::partial;

#[path = "paper_resume/receipt.rs"]
pub(in crate::service) mod receipt_recovery;

#[path = "paper_resume/unsent.rs"]
mod unsent;
pub(in crate::service) use unsent::{assigned, released};
pub(super) use unsent::check as deferred_callback;

const STAGE: &str = "RESUMING_PAUSE";

pub(in crate::service) fn pending<'a>(rt: &'a Runtime, id: &StrategyId) -> Option<&'a Json> {
    let row = rt.lifecycle.as_ref()?.row(id.as_str())?;
    let attempt = row.get("resume_attempt")?;
    (field(row, "stage") == Some(STAGE)
        && attempt.uint_field("epoch") == Ok(rt.restore.epoch)
        && field(attempt.get("request")?, "writer_instance_id") == Some(&rt.writer_instance_id)
        && field(attempt, "writer") == rt.restore.current_writer.as_deref())
    .then_some(attempt)
}

pub(super) fn require_owner(rt: &Runtime, m: &Manager, row: &Json) -> Result<()> {
    if field(row, "stage") != Some("PAUSED")
        || !rt.worker_by_strategy.is_empty()
        || !m.children.is_empty()
        || !m.tickets.is_empty()
        || !m.ready.is_empty()
        || !m.offline.is_empty()
        || !m.recoveries.is_empty()
        || row.get("resume_attempt").is_some()
    {
        return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED"));
    }
    Ok(())
}

pub(super) fn verified_head(rt: &Runtime, id: &StrategyId, row: &Json, paused: &Json) -> Result<Json> {
    let restored = &rt.restore;
    let shared_lane = paused.get("shared_lane").and_then(Json::as_object);
    if (shared_lane.is_none() && !pause::exclusive(rt, id.as_str()))
        || !rt.stopped
        || !rt.gateway.is_stopped()
        || !rt.restart_grants.is_empty()
        || !rt.stopped_strategies.contains(id)
        || rt.stopped_strategies.len() != shared_lane.map_or(1, |lane| lane.len())
        || rt.send_control != "AWAITING_SEND_GRANT"
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || rt.gateway.identity_conflicted(id)
        || rt.gateway_disconnected
        || rt.backpressure
        || rt.durable_fences.contains_key(id)
        || rt.final_stops.contains_key(id)
        || !rt.economic_restore_complete
        || !restored.reconciled_in_memory
        || rt.historical_read_pending
        || rt.core().has_unresolved_settlement()
        || rt.core().settlement_blocked(id)
        || rt.core().orders().any(|(_, o)| {
            (o.strategy != *id && !shared_lane.is_some_and(|s| s.contains_key(o.strategy.as_str())))
                || rt.core().order_obligation_open(o)
        })
        || rt.core().external_order_obligations().len() != 0
        || journal_admission_blocked(rt)
        || rt.journal.epoch() != restored.epoch
        || rt.core().seq() != rt.journal.durable_prefix()
        || rt.core().last_event_id() != Some(rt.journal.durable_digest())
        || rt.gateway.auth_generation() != rt.core().auth_generation()
        || row.uint_field("generation") != Ok(rt.core().auth_generation())
        || row.int_field("expires_at_ns")? <= rt.authority.utc_now_ns()
        || restored.previous_writer.is_none()
        || restored.previous_writer == restored.current_writer
        || field(paused, "writer") == restored.current_writer.as_deref()
        || paused.uint_field::<u64>("service_epoch")?.checked_add(2).is_none_or(|first|
            restored.epoch < first || (restored.epoch != first && paused.get("pending_order").is_none()))
    {
        return Err(invalid("RESUME_RECONCILED_EXCLUSIVE_LANE_REQUIRED"));
    }
    let diagnostics = restored
        .diagnostics
        .as_ref()
        .ok_or_else(|| invalid("RESUME_RECOVERY_REQUIRED"))?;
    // In a clean /2 pause, every original order needs a matching terminal
    // or its own proven risk refusal. Pending settlement schemas are separate.
    let terminals = diagnostics.int_field("terminal_witnesses")?;
    let clean_shared = shared_lane.is_some() && field(paused, "schema") == Some(shared::PAUSE);
    let all_unsent = clean_shared && terminals == 0
        && diagnostics.bool_field("paper_unsent_coverage") == Ok(true);
    let mixed = clean_shared && terminals > 0
        && diagnostics.bool_field("paper_mixed_coverage") == Ok(true);
    if shared_lane.is_some()
        && !all_unsent && !mixed
        && diagnostics.bool_field("paper_terminal_coverage") != Ok(true)
    {
        return Err(invalid("SHARED_PAPER_TERMINAL_HISTORY_UNPROVEN"));
    }
    let proof = object(diagnostics, "recovery_proof")?;
    let coverage = object(diagnostics, "account_coverage")?;
    // The native collector flag covers exchange requests only. This PAPER
    // lane must have had no outstanding local orders entering tape recovery.
    let liabilities = object(diagnostics, "liability_recovery")?;
    if field(diagnostics, "account_authority") != Some("EXTERNAL")
        || field(diagnostics, "account_witness_digest").is_none_or(|v| !trace_digest(v))
        || proof.bool_field("account_history") != Ok(true)
        || liabilities.bool_field("native_collector_ran") != Ok(false)
        || liabilities.bool_field("strict_restore_complete") != Ok(true)
        || liabilities.int_field("expected_order_count") != Ok(0)
        || diagnostics.int_field("unknown_open_orders") != Ok(0)
        || (terminals == 0 && !all_unsent)
        || coverage.bool_field("complete") != Ok(true)
        || coverage.int_field("from_ns")? != 0
        || coverage.int_field("through_ns")? < diagnostics.int_field("prior_durable_logical_ns")?
        || !diagnostics
            .get("witness_differences")
            .and_then(Json::as_array)
            .is_some_and(|a| a.is_empty())
    {
        return Err(invalid("RESUME_ACCOUNT_HISTORY_UNPROVEN"));
    }
    // The split fixture must also pass the pinned overlap check below.
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    {
        let schema = diagnostics
            .get("paper_settlement_witness")
            .and_then(|w| field(w, "schema"));
        let split = matches!(
            schema,
            Some(
                partial::SCHEMA
                    | partial::FEE_SCHEMA
                    | partial::SIBLING_SCHEMA
                    | partial::FIRST_SCHEMA
            )
        );
        if (split
            || partial::enabled()
            || partial::fee_marker()
            || partial::sibling_marker()
            || partial::first_marker())
            && (!split
                || schema != partial::selected_schema()
                || field(paused, "schema") != Some(shared::BATCH))
        {
            return Err(invalid("RESUME_SETTLEMENT_WITNESS_CHANGED"));
        }
    }
    let settlement = if matches!(
        field(paused, "schema"),
        Some(shared::PENDING | shared::BATCH)
    ) {
        let proof = diagnostics
            .get("paper_settlement_witness")
            .ok_or_else(|| invalid("RESUME_SETTLEMENT_WITNESS_MISSING"))?;
        let ends = object(diagnostics, "verified_epoch_ends")?;
        let original = if let Some(original) = proof.get("settlement_ends") {
            let head = ends.as_array().and_then(|rows| rows.first())
                .ok_or_else(|| invalid("RESUME_QUIET_HISTORY_UNPROVEN"))?;
            if proof.get("quiet_epoch") != head.get("epoch")
                || proof.get("quiet_head") != head.get("event_id")
                || head.uint_field::<u64>("epoch")?.checked_add(1) != Some(restored.epoch)
            { return Err(invalid("RESUME_QUIET_HISTORY_UNPROVEN")); }
            original
        } else {
            if paused.uint_field::<u64>("service_epoch")?.checked_add(2) != Some(restored.epoch) {
                return Err(invalid("RESUME_SETTLEMENT_EPOCH_GAP"));
            }
            ends
        };
        if !settlement_epochs(paused, proof, original)
            || !settlement_matches(
                paused,
                proof,
                &crate::recovery::paper_settlement::ledger(rt.core()),
            )
        {
            return Err(invalid("RESUME_SETTLEMENT_WITNESS_CHANGED"));
        }
        #[cfg(test)]
        overlap::check(rt, paused)?;
        Some(Digest::of_json(proof))
    } else {
        None
    };
    if settlement.is_none()
        && (!diagnostics
            .get("verified_epoch_ends")
            .and_then(Json::as_array)
            .is_some_and(|ends| {
                ends.iter().any(|end| {
                    end.get("epoch") == paused.get("service_epoch")
                        && end.get("sequence") == paused.get("durable_prefix")
                        && end.get("event_id") == paused.get("durable_digest")
                })
            })
            || paused.str_field("ledger_digest")?
                != Digest::of_json(&rt.core().ledger().to_state_json()).hex())
    {
        return Err(invalid("RESUME_PAUSE_PREFIX_OR_LEDGER_CHANGED"));
    }
    let instrument = InstrumentId::new(object(row, "execution_scope")?.str_field("instrument")?)?;
    if instrument.as_str() != rt.config.instrument {
        return Err(invalid("RESUME_INSTRUMENT_CHANGED"));
    }
    let (reader, until) = rt
        .execution_book_sources
        .get(&instrument)
        .ok_or_else(|| invalid("RESUME_READER_REQUIRED"))?;
    let cut = rt
        .execution_books
        .get(&instrument)
        .ok_or_else(|| invalid("RESUME_BOOK_REQUIRED"))?;
    if *until <= Instant::now()
        || !rt
            .sessions
            .get(reader)
            .is_some_and(|s| s.role == PeerRole::Reader && !s.reader_closed.load(Ordering::Acquire))
        || !cut
            .bids
            .first()
            .zip(cut.asks.first())
            .is_some_and(|(b, a)| b.price < a.price)
    {
        return Err(invalid("RESUME_FRESH_EXECUTION_SOURCE_REQUIRED"));
    }
    let view = account_view_for(rt, None, false, id, Some(&instrument));
    let mut account = view.as_object().unwrap().clone();
    account.remove("auth_generation");
    let account = Json::Object(account);
    crate::worker::parse_paused_account(&account)?;
    let head = Json::object()
        .set("reader_session", Json::int(*reader as i64))
        .set(
            "source_generation",
            Json::int(cut.cut_ref.source_generation as i64),
        )
        .set("account", account)
        .set(
            "account_witness_digest",
            object(diagnostics, "account_witness_digest")?.clone(),
        )
        .set("prefix", Json::int(rt.core().seq() as i64))
        .set("event_id", Json::str(rt.journal.durable_digest().hex()));
    Ok(match settlement {
        Some(digest) => head.set("settlement_digest", Json::str(digest.hex())),
        None => head,
    })
}

// Preserve the original first-cycle witness shape. A later release must
// bind both writer ends in addition to the exact sealed economic prefix.
fn settlement_epochs(paused: &Json, proof: &Json, ends: &Json) -> bool {
    let Some(ends) = ends.as_array() else { return false };
    let Some(replacement) = ends.first() else { return false };
    let Ok(epoch) = paused.uint_field::<u64>("service_epoch") else { return false };
    let Some(next) = epoch.checked_add(1) else { return false };
    if replacement.uint_field::<u64>("epoch") != Ok(next)
        || replacement.get("event_id") != proof.get("prior_head")
    {
        return false;
    }
    if epoch == 1 {
        if field(proof, "schema") == Some(crate::recovery::paper_settlement::SPLIT_SCHEMA)
            && !ends.get(1).is_some_and(|source| {
                source.int_field("epoch") == Ok(1)
                    && source.get("event_id") == proof.get("service_head")
            })
        {
            return false;
        }
        return paused.get("previous_resume").is_none();
    }
    let Some(source) = ends.get(1) else { return false };
    let Some(previous) = paused.get("previous_resume") else { return false };
    let Ok(epoch_generation) = paused.uint_field::<u64>("expected_auth_generation") else { return false };
    let Ok(prefix) = paused.uint_field::<u64>("durable_prefix") else { return false };
    source.uint_field::<u64>("epoch") == Ok(epoch)
        && source.uint_field::<u64>("sequence").is_ok_and(|end| end >= prefix)
        && field(source, "event_id").is_some_and(trace_digest)
        && source.get("event_id") == proof.get("service_head")
        && proof.uint_field::<u64>("service_epoch") == Ok(epoch)
        && proof.uint_field::<u64>("settlement_epoch") == Ok(next)
        && proof.uint_field::<u64>("auth_generation") == Ok(epoch_generation)
        && previous.get("request").is_some_and(|request| {
            request.uint_field::<u64>("service_epoch") == Ok(epoch)
                && request.uint_field::<u64>("target_auth_generation") == Ok(epoch_generation)
        })
}

fn settlement_matches(paused: &Json, witness: &Json, ledger: &str) -> bool {
    if field(witness, "schema") == Some(crate::recovery::paper_settlement::SPLIT_SCHEMA) {
        return crate::recovery::paper_settlement::split_matches(paused, witness, ledger);
    }
    let linked = if field(paused, "schema") == Some(shared::BATCH) {
        batch_settlement(witness)
    } else {
        field(witness, "schema") == Some("myrmeon-paper-settlement/1")
            && ["fill_event", "terminal_event"]
                .iter()
                .all(|key| field(witness, key).is_some_and(trace_digest))
    };
    linked
        && field(witness, "settled_ledger_digest") == Some(ledger)
        && [
            "durable_prefix",
            "durable_digest",
            "ledger_digest",
            "economic_revision",
            "pending_order",
        ]
        .iter()
        .all(|key| paused.get(key).is_some() && paused.get(key) == witness.get(key))
        && field(witness, "prior_head").is_some_and(trace_digest)
}

// Only consume the in-process replay result. The replay matches each event
// to its order. Both approvals must then cover the complete ordered digest.
fn batch_settlement(witness: &Json) -> bool {
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    if partial::enabled()
        || partial::fee_marker()
        || partial::sibling_marker()
        || partial::first_marker()
    {
        return partial::selected_schema()
            .is_some_and(|schema| field(witness, "schema") == Some(schema))
            && partial_batch_settlement(witness);
    }
    let Some(batch) = witness.get("pending_order") else {
        return false;
    };
    let (Some(orders), Some(executions)) = (
        batch.get("orders").and_then(Json::as_array),
        witness.get("executions").and_then(Json::as_array),
    ) else {
        return false;
    };
    if field(witness, "schema") != Some("myrmeon-paper-settlement/2")
        || field(batch, "schema") != Some(crate::recovery::paper_settlement::BATCH)
        || orders.len() != 2
        || executions.len() != 2
    {
        return false;
    }
    let mut events = std::collections::BTreeSet::new();
    let mut remaining = std::collections::BTreeSet::new();
    for row in orders {
        let Some(id) = field(row, "order_ref").filter(|s| trace_digest(s)) else {
            return false;
        };
        if !remaining.insert(id) {
            return false;
        }
    }
    for execution in executions {
        if !field(execution, "order_ref").is_some_and(|id| remaining.remove(id)) {
            return false;
        }
        for key in ["fill_event", "terminal_event"] {
            if !field(execution, key).is_some_and(|id| trace_digest(id) && events.insert(id)) {
                return false;
            }
        }
    }
    remaining.is_empty()
}

#[cfg(all(
    test,
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
fn partial_batch_settlement(witness: &Json) -> bool {
    let Some(batch) = witness.get("pending_order") else {
        return false;
    };
    let (Some(orders), Some(executions)) = (
        batch.get("orders").and_then(Json::as_array),
        witness.get("executions").and_then(Json::as_array),
    ) else {
        return false;
    };
    let mut ids = std::collections::BTreeSet::new();
    let schema = field(witness, "schema");
    if schema == Some(partial::FIRST_SCHEMA) {
        // Only this controlled first charge has three different ledger images.
        // The proof builder replays them. Both approvals bind the whole proof.
        if !cfg!(feature = "paper-fee-fixtures")
            || witness.as_object().is_none_or(|row| row.len() != 12)
            || ![
                "durable_digest",
                "ledger_digest",
                "pending_ledger_digest",
                "settled_ledger_digest",
            ]
            .iter()
            .all(|key| field(witness, key).is_some_and(|id| trace_digest(id) && ids.insert(id)))
        {
            return false;
        }
    } else if witness.get("pending_ledger_digest").is_some() {
        return false;
    }
    match schema {
        Some(partial::SCHEMA) if witness.get("fee_event").is_none() => {}
        Some(partial::FEE_SCHEMA | partial::SIBLING_SCHEMA | partial::FIRST_SCHEMA) => {
            for key in ["fee_event", "prior_head"] {
                if !field(witness, key).is_some_and(|id| trace_digest(id) && ids.insert(id)) {
                    return false;
                }
            }
        }
        _ => return false,
    }
    if field(batch, "schema") != Some(crate::recovery::paper_settlement::BATCH)
        || orders.len() != 2
        || executions.len() != 2
    {
        return false;
    }
    if matches!(
        schema,
        Some(partial::SIBLING_SCHEMA | partial::FIRST_SCHEMA)
    ) {
        let (Some(sibling), Some(execution)) =
            (batch.get("sibling_order"), witness.get("sibling_execution"))
        else {
            return false;
        };
        if field(sibling, "strategy") != Some("second-paper")
            || orders
                .iter()
                .any(|order| field(order, "strategy") != Some("example-paper"))
            || field(sibling, "order_ref") != field(execution, "order_ref")
            || execution.as_object().is_none_or(|row| row.len() != 3)
            || !["order_ref", "fill_event", "terminal_event"]
                .iter()
                .all(|key| {
                    field(execution, key).is_some_and(|id| trace_digest(id) && ids.insert(id))
                })
        {
            return false;
        }
    } else if batch.get("sibling_order").is_some() || witness.get("sibling_execution").is_some() {
        return false;
    }
    for ((order, execution), count) in orders.iter().zip(executions).zip([2, 1]) {
        let Some(fills) = execution.get("fill_events").and_then(Json::as_array) else {
            return false;
        };
        if execution.as_object().is_none_or(|row| row.len() != 3)
            || !field(order, "order_ref").is_some_and(|id| {
                trace_digest(id) && ids.insert(id) && field(execution, "order_ref") == Some(id)
            })
            || fills.len() != count
            || !fills.iter().all(|f| {
                f.as_str()
                    .is_some_and(|id| trace_digest(id) && ids.insert(id))
            })
            || !field(execution, "terminal_event")
                .is_some_and(|id| trace_digest(id) && ids.insert(id))
        {
            return false;
        }
    }
    true
}

#[cfg(all(
    test,
    feature = "capital-controlled-fixtures",
    feature = "client-range-fixtures"
))]
#[test]
fn shared_paper_partial_requires_ordered_distinct_three_fill_proof() {
    let order = |ch: &str| Json::object().set("order_ref", Json::str(ch.repeat(64)));
    let execution = |ch: &str, fills: &[&str], terminal: &str| {
        order(ch)
            .set(
                "fill_events",
                Json::array(fills.iter().map(|s| Json::str(s.repeat(64))).collect()),
            )
            .set("terminal_event", Json::str(terminal.repeat(64)))
    };
    let proof = Json::object()
        .set("schema", Json::str(partial::SCHEMA))
        .set(
            "pending_order",
            Json::object()
                .set(
                    "schema",
                    Json::str(crate::recovery::paper_settlement::BATCH),
                )
                .set("orders", Json::array(vec![order("a"), order("b")])),
        );
    let a = execution("a", &["1", "2"], "3");
    let b = execution("b", &["4"], "5");
    let check =
        |rows| partial_batch_settlement(&proof.clone().set("executions", Json::array(rows)));
    assert!(check(vec![a.clone(), b.clone()]));
    let charged = proof
        .clone()
        .set("schema", Json::str(partial::FEE_SCHEMA))
        .set("prior_head", Json::str("7".repeat(64)))
        .set("executions", Json::array(vec![a.clone(), b.clone()]));
    assert!(!partial_batch_settlement(&charged));
    let charged = charged.set("fee_event", Json::str("6".repeat(64)));
    assert!(partial_batch_settlement(&charged));
    for repeated in ["1", "3", "4", "7", "a"] {
        assert!(!partial_batch_settlement(
            &charged
                .clone()
                .set("fee_event", Json::str(repeated.repeat(64)))
        ));
    }
    let sibling = order("c").set("strategy", Json::str("second-paper"));
    let targets = ["a", "b"]
        .into_iter()
        .map(|ch| order(ch).set("strategy", Json::str("example-paper")))
        .collect();
    let batch = charged
        .get("pending_order")
        .unwrap()
        .clone()
        .set("orders", Json::array(targets))
        .set("sibling_order", sibling);
    let sibling_execution = order("c")
        .set("fill_event", Json::str("8".repeat(64)))
        .set("terminal_event", Json::str("9".repeat(64)));
    let mixed = charged
        .clone()
        .set("schema", Json::str(partial::SIBLING_SCHEMA))
        .set("pending_order", batch);
    assert!(!partial_batch_settlement(&mixed));
    let mixed = mixed.set("sibling_execution", sibling_execution.clone());
    assert!(partial_batch_settlement(&mixed));
    let first = mixed
        .clone()
        .set("schema", Json::str(partial::FIRST_SCHEMA))
        .set("durable_prefix", Json::int(18))
        .set("durable_digest", Json::str("10".repeat(32)))
        .set("economic_revision", Json::int(14))
        .set("ledger_digest", Json::str("d".repeat(64)))
        .set("settled_ledger_digest", Json::str("f".repeat(64)));
    assert!(!partial_batch_settlement(&first));
    let first = first.set("pending_ledger_digest", Json::str("e".repeat(64)));
    assert_eq!(
        partial_batch_settlement(&first),
        cfg!(feature = "paper-fee-fixtures")
    );
    for (key, value) in [
        ("schema", Json::str(partial::SIBLING_SCHEMA)),
        ("pending_ledger_digest", Json::str("d".repeat(64))),
        ("pending_ledger_digest", Json::str("f".repeat(64))),
        ("pending_ledger_digest", Json::str("malformed")),
        ("fee_event", Json::str("e".repeat(64))),
        ("fee_event", Json::str("8".repeat(64))),
        ("sibling_execution", Json::Null),
        ("unverified_extra", Json::Null),
    ] {
        assert!(!partial_batch_settlement(&first.clone().set(key, value)));
    }
    for (key, ch) in [
        ("order_ref", "a"),
        ("fill_event", "1"),
        ("terminal_event", "6"),
    ] {
        let invalid = sibling_execution.clone().set(key, Json::str(ch.repeat(64)));
        assert!(!partial_batch_settlement(
            &mixed.clone().set("sibling_execution", invalid)
        ));
    }
    assert!(!partial_batch_settlement(
        &mixed.set("schema", Json::str(partial::FEE_SCHEMA))
    ));
    assert!(!partial_batch_settlement(
        &charged.set("schema", Json::str(partial::SCHEMA))
    ));
    assert!(!check(vec![b.clone(), a.clone()]));
    for bad in [
        execution("a", &["1"], "3"),
        execution("a", &["1", "1"], "3"),
        execution("a", &["1", "4"], "3"),
        execution("a", &["1", "2"], "5"),
        execution("a", &["1", "z"], "3"),
        execution("c", &["1", "2"], "3"),
        a.clone().set("fill_event", Json::str("1".repeat(64))),
    ] {
        assert!(!check(vec![bad, b.clone()]));
    }
    assert!(!partial_batch_settlement(
        &proof
            .set("schema", Json::str("myrmeon-paper-settlement/2"))
            .set("executions", Json::array(vec![a, b]))
    ));
}

#[test]
fn shared_paper_batch_requires_two_distinct_pairs() {
    let order = |ch: &str| Json::object().set("order_ref", Json::str(ch.repeat(64)));
    let pair = |id: &str, f: &str, t: &str| {
        order(id)
            .set("fill_event", Json::str(f.repeat(64)))
            .set("terminal_event", Json::str(t.repeat(64)))
    };
    let proof = Json::object()
        .set("schema", Json::str("myrmeon-paper-settlement/2"))
        .set(
            "pending_order",
            Json::object()
                .set(
                    "schema",
                    Json::str(crate::recovery::paper_settlement::BATCH),
                )
                .set("orders", Json::array(vec![order("a"), order("b")])),
        );
    let check = |rows| batch_settlement(&proof.clone().set("executions", Json::array(rows)));
    let a = pair("a", "1", "2");
    assert!(check(vec![pair("b", "3", "4"), a.clone()]));
    assert!(!check(vec![a.clone()]));
    for invalid in [
        pair("b", "2", "4"),
        pair("b", "3", "3"),
        pair("a", "3", "4"),
        pair("c", "3", "4"),
    ] {
        assert!(!check(vec![a.clone(), invalid]));
    }
}

#[test]
fn paper_pending_cycle_settlement_matches_only_the_two_current_writers() {
    let digest = |ch: char| Json::str(ch.to_string().repeat(64));
    let resumed = Json::object()
        .set("service_epoch", Json::int(5))
        .set("target_auth_generation", Json::int(3));
    let pause = Json::object()
        .set("service_epoch", Json::int(5))
        .set("durable_prefix", Json::int(75))
        .set("expected_auth_generation", Json::int(3))
        .set("previous_resume", Json::object().set("request", resumed));
    let end = |epoch, sequence, ch| Json::object()
        .set("epoch", Json::int(epoch))
        .set("sequence", Json::int(sequence))
        .set("event_id", digest(ch));
    let ends = Json::array(vec![end(6, 78, 'b'), end(5, 77, 'a')]);
    let proof = Json::object()
        .set("service_epoch", Json::int(5))
        .set("settlement_epoch", Json::int(6))
        .set("auth_generation", Json::int(3))
        .set("prior_head", digest('b'))
        .set("service_head", digest('a'));
    assert!(settlement_epochs(&pause, &proof, &ends));
    for key in proof.as_object().unwrap().keys() {
        assert!(!settlement_epochs(&pause, &proof.clone().set(key, Json::Null), &ends), "{key}");
    }
    for stale in [
        vec![end(4, 60, 'b'), end(3, 57, 'a')],
        vec![end(6, 78, 'b'), end(5, 70, 'a')],
        vec![end(6, 78, 'b')],
    ] {
        assert!(!settlement_epochs(&pause, &proof, &Json::array(stale)));
    }
    let first = Json::object().set("service_epoch", Json::int(1));
    let legacy = Json::object().set("prior_head", digest('c'));
    let ends = Json::array(vec![end(2, 12, 'c'), end(1, 11, 'd')]);
    assert!(settlement_epochs(&first, &legacy, &ends));
}

#[test]
fn shared_paper_settlement_requires_the_exact_seal_and_result() {
    let anchor = Json::object()
        .set("durable_prefix", Json::int(24))
        .set("durable_digest", Json::str("a".repeat(64)))
        .set("ledger_digest", Json::str("b".repeat(64)))
        .set("economic_revision", Json::int(3))
        .set(
            "pending_order",
            Json::object().set("order_ref", Json::str("owned")),
        );
    let proof = anchor
        .clone()
        .set("schema", Json::str("myrmeon-paper-settlement/1"))
        .set("prior_head", Json::str("c".repeat(64)))
        .set("fill_event", Json::str("d".repeat(64)))
        .set("terminal_event", Json::str("e".repeat(64)))
        .set("settled_ledger_digest", Json::str("new"));
    assert!(settlement_matches(&anchor, &proof, "new"));
    assert!(!settlement_matches(&anchor, &proof, "other"));
    for key in proof.as_object().unwrap().keys() {
        assert!(
            !settlement_matches(&anchor, &proof.clone().set(key, Json::Null), "new"),
            "{key}"
        );
    }
}

pub(super) fn approved(
    m: &Manager,
    reference: &str,
    row: &Json,
    req: &Json,
    rt: &Runtime,
) -> Result<(Json, Option<Digest>)> {
    let doc = m.approvals()?;
    let grant = m.approved_from(&doc, reference, "resume", "resume_paused_strategy")?;
    let mut expected = ExecutionAuthorization::from_json(object(row, "deadline_authorization")?)?;
    expected.auth_generation = req.uint_field("target_auth_generation")?;
    expected.authorization_ref = reference.to_owned();
    // Deployment and deadline references are distinct. Resolve the original
    // approval by the installation's retained hash within the same snapshot.
    let pin = row.str_field("approval_hash")?;
    let original = object(&doc, "approvals")?
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .filter_map(|a| field(a, "approval_ref"))
                .find(|v| hash(v) == pin)
        })
        .ok_or_else(|| invalid("RESUME_DEPLOYMENT_APPROVAL_MISSING"))?;
    let issued = cycle::authority(m, &doc, row, original)?;
    if Digest::of_json(&issued).hex() != row.str_field("approval_content_digest")?
        || issued.get("deadline_authorization") != row.get("deadline_authorization")
        || grant.int_field("expires_at_ns")? > row.int_field("expires_at_ns")?
        || field(&grant, "digest") != Some(Digest::of_json(req).hex().as_str())
        || field(&grant, "risk_domain") != Some(&rt.config.risk_domain)
        || field(&grant, "lane_scope") != Some(rt.config.scope.as_str())
        || grant.get("deadline_authorization") != Some(&expected.to_json())
    {
        return Err(invalid("RESUME_APPROVAL_REJECTED"));
    }
    let gateway = shared::gateway_reference(object(row, "pause")?, req, reference)?
        .map(|key| shared::gateway_approval(m, &doc, key, &grant))
        .transpose()?;
    Ok((grant, gateway))
}

fn recheck_approvals(m: &Manager, row: &Json, rt: &Runtime) -> Result<()> {
    let attempt = object(row, "resume_attempt")?;
    let request = object(attempt, "request")?;
    #[cfg(all(test, feature = "paper-fee-fixtures"))]
    if partial::first_marker() {
        let witness = rt
            .restore
            .diagnostics
            .as_ref()
            .and_then(|d| d.get("paper_settlement_witness"))
            .ok_or_else(|| invalid("RESUME_SETTLEMENT_WITNESS_MISSING"))?;
        let digest = Digest::of_json(witness).hex();
        if !partial::first_fee()
            || field(witness, "schema") != Some(partial::FIRST_SCHEMA)
            || request.str_field("settlement_digest")? != digest
            || object(attempt, "head")?.str_field("settlement_digest")? != digest
        {
            return Err(invalid("RESUME_SETTLEMENT_WITNESS_CHANGED"));
        }
    }
    let reference = object(attempt, "deadline_authorization")?.str_field("authorization_ref")?;
    let (worker, gateway) = approved(m, reference, row, request, rt)?;
    let used = object(&m.store, "used")?;
    let command = request.get("lifecycle_command_id");
    let gateway_ref = shared::gateway_reference(object(row, "pause")?, request, reference)?;
    if used.get(&hash(reference)) != command
        || gateway_ref.is_some_and(|key| used.get(&hash(key)) != command)
        || field(attempt, "approval_digest") != Some(Digest::of_json(&worker).hex().as_str())
        || attempt.get("gateway_approval_digest") != gateway.map(|d| Json::str(d.hex())).as_ref()
    {
        return Err(invalid("RESUME_SESSION_OR_AUTHORITY_CHANGED"));
    }
    Ok(())
}

// Separate immutable source and candidate paths. Never copy the old process
// ticket or consult a path supplied by a Worker or a control command.
// Review verifies the sealed files without opening the writable input store.
// Only submission may repair a torn suffix and create the candidate directory.
pub(super) fn verify_source(
    rt: &Runtime,
    id: &StrategyId,
    row: &Json,
    pause: &Json,
    approval: Option<&Json>,
) -> Result<(PathBuf, Json, Json)> {
    let m = rt.lifecycle.as_ref().unwrap();
    let root = m
        .worker_state_root(id.as_str())
        .ok_or_else(|| invalid("RESUME_STATE_ROOT_UNAVAILABLE"))?;
    let proof =
        load_final_stop_proof(&root)?.ok_or_else(|| invalid("RESUME_FINAL_PROOF_MISSING"))?;
    if proof.get("seal") != pause.get("proof_digest")
        || proof.get("states") != row.get("final_stop_states")
        || proof.get("auth_generation") != row.get("generation")
        || proof.get("strategy") != row.get("strategy_id")
        || [
            "service_epoch",
            "owner_session",
            "program_digest",
            "manifest_digest",
            "accepted_cursor",
            "input_cursor",
        ]
        .iter()
        .any(|k| proof.get(k) != pause.get(k))
        || !pause::idle(&proof)
    {
        return Err(invalid("RESUME_FINAL_PROOF_OR_PENDING_MISMATCH"));
    }
    let prior = jsonutil::load(&root.join("worker.json"))?;
    let manifest = StrategyManifest::from_json(object(&prior, "manifest")?)?;
    let program = Program::from_json(object(&prior, "program")?)?;
    if let Some(approval) = approval {
        let grant = ExecutionAuthorization::from_json(object(approval, "deadline_authorization")?)?;
        grant.validate(&manifest)?;
    }
    program.verify(&manifest)?;
    if manifest.digest().hex() != row.str_field("manifest_digest")?
        || program.digest().hex() != row.str_field("program_digest")?
        || program.requires_external_strategy() != (pause::fills_selected() || pause.get("reviewed_events") == Some(&Json::Bool(true)))
        || !pause::compatible_program(&program, &manifest, field(pause, "schema"))
        || crate::worker::paper_recovery_policy(&manifest) != "DETERMINISTIC_COMPONENTS"
        || myrmeon_core::strategy::EconomicInputs::requested(object(&prior, "program")?)
    {
        return Err(invalid("RESUME_ARTIFACT_UNSUPPORTED"));
    }
    let boundary = pause.uint_field::<u64>("input_cursor")?;
    let suffix = root.join("input-suffix");
    if approval.is_some() {
        let limits = worker_history_limits(rt.config.strategy_management.as_ref())?;
        let saved = InputSuffixStore::open(&suffix, limits.0, limits.1)?.recover_after(boundary)?;
        if saved.last_appended != boundary
            || saved.durable_end != boundary
            || !saved.frames.is_empty()
            || InputSuffixStore::read_meta(&suffix)? != Some((boundary, boundary))
        {
            return Err(invalid("RESUME_SUFFIX_NOT_DRAINED"));
        }
    } else if InputSuffixStore::read_meta(&suffix)? != Some((boundary, boundary)) {
        return Err(invalid("RESUME_SUFFIX_NOT_DRAINED"));
    }
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let observer = overlap::source_observer(pause)?;
    #[cfg(not(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    )))]
    let observer = None;
    shared::verify_pause_source(&root, &proof, observer)?;
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    overlap::callback_state(rt, id)?;
    if pause.get("reviewed_events") == Some(&Json::Bool(true)) {
        event_batch(rt, id, pause, &root, &proof)?;
    }
    Ok((root, proof, prior))
}

fn callback_snapshot(private: &crate::recovery::PersistedStrategyState) -> Result<Json> {
    let missing = || invalid("RESUME_CALLBACK_IMAGE_INVALID");
    let crate::recovery::PersistedStrategyState::Present(saved) = private else { return Err(missing()); };
    let raw = std::str::from_utf8(&saved.raw_state).map_err(|_| missing())?;
    let snapshot = Json::parse_persisted_worker_state(raw)?;
    if snapshot.canonical_bytes() != saved.raw_state || Digest::of_json(&snapshot) != saved.state_digest {
        return Err(missing());
    }
    Ok(snapshot)
}

pub(super) fn check_callback(m: &Manager, id: &str, private: &crate::recovery::PersistedStrategyState) -> Result<()> {
    let row = m.row(id).ok_or_else(|| invalid("STRATEGY_NOT_INSTALLED"))?;
    if row.get("pause").and_then(|p| p.get("reviewed_events")) == Some(&Json::Bool(true)) {
        let expected = object(row, "resume_verified")?.str_field("callback_memory_digest")?;
        if Digest::of_json(object(&callback_snapshot(private)?, "callback_memory")?).hex() != expected {
            return Err(invalid("RESUME_CALLBACK_CHECKPOINT_CHANGED"));
        }
    }
    Ok(())
}

pub(super) fn callback_source(id: &StrategyId, pause: &Json, root: &Path, proof: &Json) -> Result<(Json, Program)> {
    callback_file(id, pause, root, proof.str_field("checkpoint_file_digest")?)
}

fn callback_file(id: &StrategyId, pause: &Json, root: &Path, digest: &str) -> Result<(Json, Program)> {
    let missing = || invalid("RESUME_CALLBACK_SOURCE_UNVERIFIED");
    let bytes = std::fs::read(root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE)).map_err(|_| missing())?;
    if Digest::of(&bytes).hex() != digest {
        return Err(missing());
    }
    let (_, private) = crate::worker_checkpoint::decode(bytes, id.as_str())?;
    let snapshot = callback_snapshot(&crate::recovery::PersistedStrategyState::Present(private))?;
    let config = jsonutil::load(&root.join("worker.json"))?;
    let program = Program::from_json(object(&config, "program")?)?;
    if program.digest().hex() != pause.str_field("program_digest")? {
        return Err(missing());
    }
    Ok((snapshot, program))
}

fn event_batch(rt: &Runtime, id: &StrategyId, pause: &Json, root: &Path, proof: &Json) -> Result<Json> {
    let (snapshot, program) = callback_source(id, pause, root, proof)?;
    let history = rt.restore.diagnostics.as_ref().and_then(|d| d.get("paper_callback_history"))
        .ok_or_else(|| invalid("RESUME_CALLBACK_SOURCE_UNVERIFIED"))?;
    let batch = crate::worker::reviewed_events::project(pause, history, &snapshot, &program)?;
    event_window::verify(rt, pause, batch, &snapshot, &program)
}

fn prepare_candidate(
    rt: &Runtime,
    id: &StrategyId,
    row: &Json,
    pause: &Json,
    approval: &Json,
) -> Result<PathBuf> {
    let m = rt.lifecycle.as_ref().unwrap();
    let (root, proof, prior) = verify_source(rt, id, row, pause, Some(approval))?;
    let suffix = root.join("input-suffix");
    let dir = m.installation_root(row)
        .ok_or_else(|| invalid("RESUME_STATE_ROOT_UNAVAILABLE"))?
        .join(format!("resume-{}", rt.restore.epoch));
    std::fs::create_dir(&dir).map_err(|_| invalid("RESUME_CANDIDATE_DIRECTORY_UNAVAILABLE"))?;
    let state = crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE;
    let copy = |from: &Path, to: &Path| -> Result<()> {
        std::fs::copy(from, to).map_err(|_| invalid("RESUME_STATE_COPY_FAILED"))?;
        Ok(())
    };
    copy(&root.join(state), &dir.join(state))?;
    jsonutil::save_durable(&final_proof_file(&dir), &proof)?;
    let target = dir.join("input-suffix");
    std::fs::create_dir(&target).map_err(|_| invalid("RESUME_CANDIDATE_SUFFIX_UNAVAILABLE"))?;
    copy(
        &InputSuffixStore::meta_path(&suffix),
        &InputSuffixStore::meta_path(&target),
    )?;
    let mut worker = prior.as_object().unwrap().clone();
    worker.remove("reinitialize");
    let local = |file: &str| Json::str(dir.join(file).to_string_lossy());
    let worker = Json::Object(worker)
        .set("service_addr", Json::str(&m.addr))
        .set("token", Json::str(&rt.config.token))
        .set(
            "boot_file",
            Json::str(rt.config.boot_file.to_string_lossy()),
        )
        .set("logical_run", Json::str(&rt.config.logical_run))
        .set("state_path", local(state))
        .set("ready_file", local("ready.json"))
        .set("report_path", local("worker-report.json"))
        .set("log_path", local("worker.jsonl"));
    let path = dir.join("worker.json");
    jsonutil::save_durable(&path, &worker)?;
    Ok(path)
}

fn launch_reply(cmd: &str, tag: &str, epoch: u64) -> Json {
    control_result(cmd, "RESUME_LAUNCHED", "AWAITING_VERIFIED_WORKER")
        .set("strategy", Json::str(tag))
        .set("service_epoch", Json::int(epoch as i64))
}

pub(super) fn request(rt: &mut Runtime, msg: &Json, cmd: &str, digest: &str) -> Result<Json> {
    let req = object(msg, "request")?;
    req.config_fields(
        "PAPER resume",
        &[
            "schema",
            "control_protocol",
            "lifecycle_command_id",
            "expected_auth_generation",
            "target_auth_generation",
            "service_epoch",
            "writer_instance_id",
            "stream_id",
            "account_witness_digest",
            "pause_seal",
            "gateway_approval_ref",
            "settlement_digest",
            "strategy_id",
            "install_id",
            "manifest_digest",
            "program_digest",
            "validation_digest",
        ],
    )?;
    let tag = req.str_field("strategy_id")?;
    let id = StrategyId::new(tag)?;
    let reference = msg.str_field("approval_ref")?;
    let reference_hash = hash(reference);
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m
        .row(tag)
        .ok_or_else(|| invalid("STRATEGY_NOT_INSTALLED"))?;
    require_owner(rt, m, row)?;
    if object(&m.store, "used")?.get(&reference_hash).is_some() {
        return Err(invalid("RESUME_PAUSED_OWNER_REQUIRED"));
    }
    let pause = pause::intact(rt, &id, row, latest_scoped_stop(rt, &id).as_deref())?;
    let generation = rt.core().auth_generation();
    let next = generation
        .checked_add(1)
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or_else(|| invalid("GENERATION_EXHAUSTED"))?;
    let gateway_ref = shared::gateway_reference(pause, req, reference)?;
    if gateway_ref.is_some_and(|key| {
        m.store
            .get("used")
            .and_then(|u| u.get(&hash(key)))
            .is_some()
    }) {
        return Err(invalid("RESUME_GATEWAY_APPROVAL_ALREADY_USED"));
    }
    if field(req, "control_protocol") != Some(VERSION)
        || field(req, "lifecycle_command_id") != Some(cmd)
        || field(msg, "strategy") != Some(tag)
        || !pause::pinned(req, row)
        || req.get("pause_seal") != pause.get("seal")
        || req.uint_field("expected_auth_generation") != Ok(generation)
        || msg.uint_field("generation") != Ok(generation)
        || req.uint_field("target_auth_generation") != Ok(next)
        || req.uint_field("service_epoch") != Ok(rt.restore.epoch)
        || req.str_field("writer_instance_id")? != rt.writer_instance_id
        || field(req, "stream_id") != Some(rt.journal.stream_id())
    {
        return Err(invalid("RESUME_TARGET_MISMATCH"));
    }
    disk_fence(rt, row)?;
    let head = verified_head(rt, &id, row, pause)?;
    if req.get("settlement_digest") != head.get("settlement_digest") {
        return Err(invalid("RESUME_SETTLEMENT_WITNESS_CHANGED"));
    }
    if req.get("account_witness_digest") != head.get("account_witness_digest") {
        return Err(invalid("RESUME_ACCOUNT_WITNESS_CHANGED"));
    }
    let (approval, gateway_approval) = approved(m, reference, row, req, rt)?;
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).map_err(|_| invalid("OS_RANDOM_UNAVAILABLE"))?;
    let ticket = myrmeon_core::sha256::hex(&nonce);
    let path = prepare_candidate(rt, &id, row, pause, &approval)?;
    let attempt = Json::object()
        .set("request", req.clone())
        .set(
            "approval_digest",
            Json::str(Digest::of_json(&approval).hex()),
        )
        .set(
            "deadline_authorization",
            object(&approval, "deadline_authorization")?.clone(),
        )
        .set("expires_at_ns", object(&approval, "expires_at_ns")?.clone())
        .set("epoch", Json::int(rt.restore.epoch as i64))
        .set(
            "writer",
            Json::str(rt.restore.current_writer.as_deref().unwrap()),
        )
        .set("head", head);
    let attempt = if pause.get("reviewed_events") == Some(&Json::Bool(true)) {
        let root = m.worker_state_root(tag).ok_or_else(|| invalid("RESUME_STATE_ROOT_UNAVAILABLE"))?;
        let proof = load_final_stop_proof(&root)?.ok_or_else(|| invalid("RESUME_FINAL_PROOF_MISSING"))?;
        if proof.get("seal") != pause.get("proof_digest") {
            return Err(invalid("RESUME_FINAL_PROOF_CHANGED"));
        }
        attempt.set("reviewed_events", event_batch(rt, &id, pause, &root, &proof)?)
    } else { attempt };
    let attempt = match gateway_approval {
        Some(digest) => attempt.set("gateway_approval_digest", Json::str(digest.hex())),
        None => attempt,
    };
    let updated = row
        .clone()
        .set("stage", Json::str(STAGE))
        .set("resume_attempt", attempt)
        .set("worker_resume_epoch", Json::int(rt.restore.epoch as i64));
    let reply = launch_reply(cmd, tag, rt.restore.epoch);
    let store = tagged(
        &tagged(&m.store, "used", &reference_hash, Json::str(cmd)),
        "entries",
        tag,
        updated,
    );
    let store = match gateway_ref {
        Some(key) => tagged(&store, "used", &hash(key), Json::str(cmd)),
        None => store,
    };
    let m = rt.lifecycle.as_mut().unwrap();
    m.save(receipt(&store, cmd, digest, &reply))?;
    let trace = paper_trace_dir(m, tag, &rt.config);
    let child = spawn_worker(&path, &ticket, None, trace.as_deref())
        .map_err(|_| invalid("WORKER_START_FAILED"))?;
    m.children.insert(tag.into(), child);
    m.tickets.insert(tag.into(), ticket);
    Ok(reply)
}

pub(in crate::service) fn candidate_grant(
    rt: &Runtime,
    id: &StrategyId,
) -> Option<ExecutionAuthorization> {
    ExecutionAuthorization::from_json(pending(rt, id)?.get("deadline_authorization")?).ok()
}

fn check(rt: &Runtime, id: &StrategyId, sid: u64) -> Result<()> {
    let tag = id.as_str();
    let attempt = pending(rt, id).ok_or_else(|| invalid("RESUME_NO_CANDIDATE"))?;
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m.row(tag).unwrap();
    let pause = pause::intact(rt, id, row, latest_scoped_stop(rt, id).as_deref())?;
    disk_fence(rt, row)?;
    if jsonutil::load(&m.path)? != m.store {
        return Err(invalid("RESUME_REGISTRY_CHANGED"));
    }
    let head = verified_head(rt, id, row, pause)?;
    let session = rt
        .sessions
        .get(&sid)
        .ok_or_else(|| invalid("RESUME_WORKER_MISSING"))?;
    recheck_approvals(m, row, rt)?;
    let grant = candidate_grant(rt, id).ok_or_else(|| invalid("RESUME_GRANT_MISSING"))?;
    if rt.worker_by_strategy.get(id) != Some(&sid)
        || rt.worker_by_strategy.len() != 1
        || !session.clean_restore_only
        || session.callback_events != (pause::fills_selected() || attempt.get("reviewed_events").is_some())
        || session.economic_inputs
        || session.managed_adoption
        || !session.writer.ordered_worker_inputs
        || session.strategy.as_ref() != Some(id)
        || session.reader_closed.load(Ordering::Acquire)
        || !m.children.contains_key(tag)
        || !m.tickets.contains_key(tag)
        || session.installed_auth_generation != Some(grant.auth_generation)
        || session.manifest_digest != Some(grant.manifest_digest)
        || session.program_digest.map(|d| d.hex()).as_deref() != field(row, "program_digest")
        || session.durable_accepted_cursor != Some(pause.uint_field("accepted_cursor")?)
        || session.execution_instrument.as_ref().map(|v| v.as_str())
            != Some(rt.config.instrument.as_str())
        || !fresh_execution_source(rt, session)
        || grant.auth_generation != rt.core().auth_generation() + 1
        || object(attempt, "head")? != &head
        || attempt.int_field("expires_at_ns")? <= rt.authority.utc_now_ns()
    {
        return Err(invalid("RESUME_SESSION_OR_AUTHORITY_CHANGED"));
    }
    Ok(())
}

pub(super) fn ready(
    rt: &Runtime,
    id: &StrategyId,
    sid: u64,
    msg: &Json,
    verified: &Json,
) -> Result<()> {
    check(rt, id, sid)?;
    let session = &rt.sessions[&sid];
    let input = verified.uint_field::<u64>("input_cursor")?;
    let accepted = verified.uint_field::<u64>("accepted_cursor")?;
    if history_head(session) != Some(input)
        || msg.uint_field::<u64>("generation").ok() != session.installed_auth_generation
    {
        return Err(invalid("RESUME_READY_BOUNDARY_CHANGED"));
    }
    let attempt = pending(rt, id).unwrap();
    let account = object(object(attempt, "head")?, "account")?.clone();
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let observations = overlap::prepare(rt, id, &account, input, accepted)?;
    let supervisor = durable_supervisor_for_session(rt, sid)
        .ok_or_else(|| invalid("RESUME_SUPERVISOR_MISSING"))?;
    {
        let mut owner = supervisor
            .lock()
            .map_err(|_| invalid("RESUME_SUPERVISOR_UNAVAILABLE"))?;
        if !matches!(owner.catch_up, Some(CatchUpCheckpoint::AwaitingReady))
            || owner.fence.is_some()
            || owner.pending.is_some()
            || owner.paused_account.is_some()
            || owner.paused_continuity.is_none()
        {
            return Err(invalid("RESUME_BARRIER_ALREADY_ISSUED"));
        }
        owner.catch_up = Some(CatchUpCheckpoint::AwaitingReport);
        owner.paused_account = Some(account.clone());
        #[cfg(all(
            test,
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        ))]
        if let Some((_, expected)) = &observations {
            owner.paused_observer = Some(expected.clone());
        }
    }
    let barrier = protocol::message("MANAGED_WORKER_CATCH_UP")
        .set("input_head", Json::int(input as i64))
        .set("accepted_cursor", Json::int(accepted as i64))
        .set("require_verified_checkpoint", Json::Bool(true))
        .set("paused_account", account);
    let barrier = match attempt.get("reviewed_events") {
        Some(batch) => barrier.set("reviewed_events", batch.clone()),
        None => barrier,
    };
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let barrier = match observations {
        Some((batch, _)) => barrier.set("paused_observations", batch),
        None => barrier,
    };
    if !session
        .writer
        .enqueue_encoded(encode_frame(&barrier).into(), true, false, None, true)
    {
        return Err(invalid("RESUME_BARRIER_UNDELIVERED"));
    }
    #[cfg(test)]
    overlap::sent(&barrier)?;
    Ok(())
}

pub(super) fn reported(rt: &Runtime, id: &StrategyId, sid: u64, msg: &Json) -> Result<()> {
    check(rt, id, sid)?;
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let expected_callback = overlap::callback_state(rt, id)?;
    let supervisor = durable_supervisor_for_session(rt, sid)
        .ok_or_else(|| invalid("RESUME_SUPERVISOR_MISSING"))?;
    let mut owner = supervisor
        .lock()
        .map_err(|_| invalid("RESUME_SUPERVISOR_UNAVAILABLE"))?;
    let facts = owner
        .clean_restore_facts
        .as_ref()
        .ok_or_else(|| invalid("RESUME_CLEAN_PROOF_MISSING"))?;
    let expected = pending(rt, id).and_then(|a| a.get("reviewed_events")).unwrap_or(facts);
    let digest = Digest::parse_hex(expected.str_field("state_digest")?)?;
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let digest = match expected_callback {
        Some((state, _)) => state,
        None => digest,
    };
    if !matches!(owner.catch_up, Some(CatchUpCheckpoint::AwaitingReport))
        || owner.paused_account.is_none()
        || msg.uint_field("generation") != Ok(owner.identity.auth_generation)
        || field(msg, "manifest_digest") != Some(owner.identity.manifest.as_str())
        || msg.str_field("state_digest")? != digest.hex()
        || ["input_cursor", "accepted_cursor"]
            .iter()
            .any(|key| msg.get(key) != facts.get(key))
    {
        return Err(invalid("RESUME_CHECKPOINT_REPORT_CHANGED"));
    }
    owner.catch_up = Some(CatchUpCheckpoint::Reported {
        input: facts.uint_field("input_cursor")?,
        accepted: facts.uint_field("accepted_cursor")?,
        digest,
    });
    Ok(())
}

/// Revalidate after background I/O. A durable attempt alone never releases
/// either fence, including on restart after the final registry write.
pub(in crate::service) fn confirm(
    rt: &mut Runtime,
    id: &StrategyId,
    sid: u64,
    reply: &Json,
) -> Result<()> {
    check(rt, id, sid)?;
    let tag = id.as_str();
    let attempt = pending(rt, id).unwrap();
    let grant = candidate_grant(rt, id).unwrap();
    let head = object(attempt, "head")?;
    let approval = Digest::parse_hex(attempt.str_field("approval_digest")?)?;
    let expiry = attempt.int_field("expires_at_ns")?;
    let m = rt.lifecycle.as_ref().unwrap();
    let row = m.row(tag).unwrap();
    let pause = object(row, "pause")?;
    let stop = pause.str_field("stop_command_id")?.to_owned();
    let release = shared::release(rt, sid, row, pause, attempt)?;
    let program = Digest::parse_hex(row.str_field("program_digest")?)?;
    let verified = head
        .clone()
        .set("worker_session", Json::int(sid as i64))
        .set("input_cursor", object(pause, "input_cursor")?.clone())
        .set("accepted_cursor", object(pause, "accepted_cursor")?.clone())
        .set("file_digest", object(reply, "file_digest")?.clone())
        .set(
            "checkpoint_generation",
            object(reply, "checkpoint_generation")?.clone(),
        );
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "client-range-fixtures"
    ))]
    let verified = overlap::verified_digest(rt, id, sid, verified)?;
    let verified = match attempt.get("reviewed_events") {
        Some(batch) => verified.set("callback_memory_digest", object(batch, "memory_digest")?.clone())
            .set("callback_batch_digest", Json::str(Digest::of_json(batch).hex()))
            .set("economic_cursor", object(batch, "economic_cursor")?.clone()),
        None => verified,
    };
    let activated = object(row, "order_timeline")?
        .clone()
        .set("resume_epoch", Json::int(rt.restore.epoch as i64))
        .set("resume_writer", Json::str(&rt.writer_instance_id));
    let instrument = rt.sessions[&sid]
        .execution_instrument
        .clone()
        .ok_or_else(|| invalid("RESUME_INSTRUMENT_MISSING"))?;
    let prepared = row.clone().set("resume_verified", verified);
    let updated = prepared
        .clone()
        .set("stage", Json::str("ACTIVE"))
        .set("order_timeline", activated)
        .set("clean_completion", Json::Bool(false))
        .set("cross_service_restore_allowed", Json::Bool(false))
        .set("final_stop_proof_digest", Json::Null)
        .set("final_stop_states", Json::Null)
        .set("generation", Json::int(grant.auth_generation as i64))
        .set("expires_at_ns", Json::int(expiry))
        .set("deadline_authorization", grant.to_json())
        .set("approval_content_digest", Json::str(approval.hex()))
        .set("approval_hash", Json::str(hash(&grant.authorization_ref)));
    let active = tagged(&m.store, "entries", tag, updated);
    let stored = tagged(&m.store, "entries", tag, prepared);
    let callback = unsent::Guard::start(m, id, pause, attempt, reply)?;
    let opening = Opening {
        callback,
        owner: sid,
        source: row.clone(),
        shared_registry: release.as_ref().map(|_| Digest::of_json(&stored)),
        shared_checkpoint: release.as_ref().map(|_| reply.clone()),
        after_sequence: rt.execution_books[&instrument].cut_ref.apply_sequence,
        placement_in_flight: None,
        refused: BTreeMap::new(),
        first_cut: std::cell::OnceCell::new(),
    };
    rt.lifecycle.as_mut().unwrap().save(stored)?;
    #[cfg(test)]
    overlap::confirmed(rt, id)?;
    let path = rt
        .lifecycle
        .as_ref()
        .unwrap()
        .worker_state_root(tag)
        .ok_or_else(|| invalid("RESUME_CANDIDATE_MISSING"))?
        .join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    crate::worker_checkpoint::matches_verified_file(&path, reply)
        .map_err(|_| invalid("RESUME_VERIFIED_FILE_CHANGED"))?;
    // Saving a verified intent grants no rights. Check both approvals after
    // storage and retain the on-disk fence if this owner dies during handoff.
    check(rt, id, sid)?;
    if !matches!(
        rt.lifecycle
            .as_mut()
            .unwrap()
            .children
            .get_mut(tag)
            .map(Child::try_wait),
        Some(Ok(None))
    ) {
        return Err(invalid("RESUME_CANDIDATE_EXITED"));
    }
    // Only now is the consumed account boundary durably bound to this
    // exact image. Enqueue the reply before releasing either send fence.
    let supervisor = durable_supervisor_for_session(rt, sid)
        .ok_or_else(|| invalid("RESUME_SUPERVISOR_MISSING"))?;
    {
        let mut owner = supervisor
            .lock()
            .map_err(|_| invalid("RESUME_SUPERVISOR_UNAVAILABLE"))?;
        owner.sync_suffix_fence();
        if owner.fence.is_some()
            || owner.paused_account.is_none()
            || !matches!(owner.catch_up, Some(CatchUpCheckpoint::Reported { .. }))
            || owner.delivery.is_some()
            || owner.verified_generation != reply.uint_field::<u64>("checkpoint_generation")?
            || !send_to_id(&rt.sessions, sid, reply)
        {
            return Err(invalid("RESUME_CHECKPOINT_REPLY_UNDELIVERED"));
        }
        owner.schedule_verified(reply, Instant::now());
        owner.catch_up = None;
        owner.catch_up_anchor = None;
        owner.paused_account = None;
        owner.paused_continuity = None;
        #[cfg(all(
            test,
            feature = "capital-controlled-fixtures",
            feature = "client-range-fixtures"
        ))]
        {
            owner.paused_observer = None;
        }
    }
    let current = rt.core().auth_generation();
    rt.gateway.bind_strategy_lease(id, approval, expiry);
    if rt.config.stop_file.try_exists().unwrap_or(true)
        || rt.sessions[&sid].reader_closed.load(Ordering::Acquire)
        || !fresh_execution_source(rt, &rt.sessions[&sid])
        || !rt.gateway.release_paper_pause(
            id,
            &stop,
            current,
            grant.auth_generation,
            approval,
            release.as_ref(),
        )
    {
        return Err(invalid("RESUME_RELEASE_FENCE_CHANGED"));
    }
    rt.core_mut().set_auth_generation(grant.auth_generation);
    rt.stopped_strategies.remove(id);
    rt.restart_grants
        .insert(id.clone(), (grant.manifest_digest, program));
    rt.stopped = false;
    rt.send_control = "SCOPED_RESTART_AUTHORIZED";
    let session = rt.sessions.get_mut(&sid).unwrap();
    session.clean_restore_only = false;
    session.ready_generation = Some(grant.auth_generation);
    let m = rt.lifecycle.as_mut().unwrap();
    m.store = active;
    m.first_order = None;
    m.opening = Some(opening);
    m.tickets.remove(tag);
    m.ready.insert(tag.to_owned(), sid);
    Ok(())
}

pub(in crate::service) fn blocked(rt: &Runtime, id: &StrategyId, err: EconError) -> bool {
    rt.diagnostics.append(
        rt.config.status_file.with_extension("management.log"),
        &Json::object()
            .set("type", Json::str("PAUSED_RESUME_BLOCKED"))
            .set("strategy", Json::str(id.as_str()))
            .set("reason", Json::str(err.to_string())),
    );
    false
}

pub(super) struct Opening {
    callback: Option<unsent::Guard>,
    owner: u64,
    source: Json,
    shared_registry: Option<Digest>,
    shared_checkpoint: Option<Json>,
    after_sequence: u64,
    placement_in_flight: Option<PendingPlacement>,
    refused: BTreeMap<Digest, Option<Digest>>,
    first_cut: std::cell::OnceCell<Option<FirstBook>>,
}

struct PendingPlacement {
    decision: String,
    // A durable acceptance alone says nothing about delivery. Capture the
    // Core watermark after all orders in this decision are proven unsent.
    terminal: Option<u64>,
}

impl PendingPlacement {
    fn committed(&self, through: u64) -> bool {
        self.terminal.is_some_and(|seq| seq <= through)
    }
}

#[derive(PartialEq, Eq)]
struct FirstBook {
    reader: u64,
    cut: Digest,
    account: Digest,
    validity: Digest,
}

// A typed event can reuse an earlier book boundary. It can never reuse
// the book input's trigger namespace or its exact Service-issued ticket.
fn book_validity(message: &Json, cut: Digest, schedule: Digest, trigger: Digest) -> Option<Digest> {
    let ticket = message.get("order_validity")?;
    let body = ticket.get("payload")?;
    (schedule == trigger
        && trigger != Digest::of(b"myrmeon-typed-source-schedule/1")
        && body.bool_field("typed") == Ok(false)
        && body.str_field("cut").ok()? == cut.hex()
        && field(ticket, "seal").is_some_and(|s| !s.is_empty()))
    .then(|| Digest::of_json(ticket))
}

#[test]
fn shared_paper_same_boundary_typed_input_cannot_claim_an_idle_first_book() {
    let cut = Digest::of(b"first-book");
    let schedule = Digest::of(b"book-schedule");
    let typed = Digest::of(b"myrmeon-typed-source-schedule/1");
    let frame = |kind, seal: &str| {
        Json::object().set(
            "order_validity",
            Json::object().set("seal", Json::str(seal)).set(
                "payload",
                Json::object()
                    .set("cut", Json::str(cut.hex()))
                    .set("typed", Json::Bool(kind)),
            ),
        )
    };
    let first = frame(false, "first");
    let ticket = book_validity(&first, cut, schedule, schedule).unwrap();
    assert_eq!(book_validity(&first, cut, schedule, typed), None);
    assert_eq!(book_validity(&first, cut, typed, typed), None);
    assert_eq!(
        book_validity(&frame(true, "second"), cut, schedule, schedule),
        None
    );
    assert_eq!(
        book_validity(&Json::object(), cut, schedule, schedule),
        None
    );
    assert_ne!(
        book_validity(&frame(false, "second"), cut, schedule, schedule),
        Some(ticket)
    );
}

// The first proposal must refer to the first book that was actually
// dispatched. A later market update cannot change the pinned input.
pub(in crate::service) fn dispatched(
    rt: &Runtime,
    strategy: &StrategyId,
    reader: u64,
    cut: Option<&MarketCut>,
    message: &Json,
) {
    if let Some(opening) = rt
        .lifecycle
        .as_ref()
        .and_then(|manager| manager.opening.as_ref())
    {
        if rt.worker_by_strategy.get(strategy) == Some(&opening.owner) {
            // A typed event can also run the strategy. If one arrives first,
            // a later book must not be substituted as the first input.
            opening.first_cut.get_or_init(|| {
                let boundary = &cut?.cut_ref;
                Some(FirstBook {
                    reader,
                    cut: boundary.digest(),
                    account: Digest::of_json(message.get("account")?),
                    validity: book_validity(
                        message,
                        boundary.digest(),
                        boundary.schedule_digest,
                        boundary.schedule_digest,
                    )?,
                })
            });
        }
    }
}

/// Preserve the installation anchor for historical queries. Require a fresh
/// writer binding on the current view so that a pre-pause UI token is stale.
pub(super) fn current_timeline(rt: &Runtime, row: &Json, timeline: &Json) -> bool {
    match timeline.get("resume_epoch") {
        None => timeline.uint_field("epoch") == Ok(rt.journal.epoch()),
        Some(_) => {
            timeline.uint_field("resume_epoch") == Ok(rt.journal.epoch())
                && row.uint_field("worker_resume_epoch") == Ok(rt.journal.epoch())
                && field(timeline, "resume_writer") == Some(&rt.writer_instance_id)
                && row
                    .get("resume_verified")
                    .and_then(Json::as_object)
                    .is_some()
                && row
                    .get("pause")
                    .and_then(|p| p.get("book"))
                    .is_some_and(|original| {
                        original
                            .clone()
                            .set("resume_epoch", Json::int(rt.journal.epoch() as i64))
                            .set("resume_writer", Json::str(&rt.writer_instance_id))
                            == *timeline
                    })
        }
    }
}

pub(super) fn disk_fence(rt: &Runtime, row: &Json) -> Result<()> {
    let m = rt.lifecycle.as_ref().unwrap();
    let pause = object(row, "pause")?;
    let path = &rt.config.status_file;
    let snapshot = jsonutil::load(&path.with_extension("strategy-stops.json"))?;
    let log = gateway::load_revocations(&path.with_extension("strategy-revocations.jsonl"))
        .map_err(EconError::InvalidInput)?;
    let original = cycle::source_root(m, row, pause)?;
    let proof =
        load_final_stop_proof(&original)?.ok_or_else(|| invalid("RESUME_FINAL_PROOF_MISSING"))?;
    let tags = match pause.get("shared_lane").and_then(Json::as_object) {
        Some(lane) => Json::array(lane.keys().map(Json::str).collect()),
        None => Json::array(vec![object(row, "strategy_id")?.clone()]),
    };
    if field(&snapshot, "schema") != Some("myrmeon-strategy-stops/1")
        || snapshot.get("strategies") != Some(&tags)
        || snapshot.get("last_command_id") != pause.get("stop_command_id")
        || field(&snapshot, "last_reason") != Some("EXPLICIT_PAPER_PAUSE")
        || log.len() != rt.scoped_stops.commands.len()
        || log
            .iter()
            .any(|r| rt.scoped_stops.commands.get(&r.command_id) != Some(r))
        || log
            .iter()
            .rev()
            .find(|r| r.risk_domain == rt.risk_domain)
            .map(|r| r.command_id.as_str())
            != field(pause, "stop_command_id")
        || proof.get("seal") != pause.get("proof_digest")
    {
        return Err(invalid("RESUME_DURABLE_FENCE_CHANGED"));
    }
    // Once released, only the candidate may advance. The original state
    // must still match the paused proof when the first proposal arrives.
    if (m.opening.is_some() || m.first_order.is_some()) && pause.get("shared_lane").is_some() {
        shared::verify_sealed_checkpoint(&original, &proof)
            .map_err(|_| invalid("SHARED_PAPER_SOURCE_CHECKPOINT_MISMATCH"))?;
    }
    Ok(())
}

fn verify_release(rt: &Runtime, opening: &Opening, id: &StrategyId, attempt: &Json) -> Result<()> {
    let m = rt.lifecycle.as_ref().unwrap();
    let original = &opening.source;
    recheck_approvals(m, original, rt)?;
    let pause = object(original, "pause")?;
    #[cfg(test)]
    overlap::check(rt, pause)?;
    shared::verify_binding(rt, id, pause)?;
    if let Some(release) = shared::release(rt, opening.owner, original, pause, attempt)? {
        if opening.shared_registry != Some(Digest::of_json(&jsonutil::load(&m.path)?))
            || !rt.gateway.shared_paper_active(
                id,
                Digest::parse_hex(attempt.str_field("approval_digest")?)?,
                release.approval,
            )
            || rt.stopped_strategies.contains(id)
            || rt.stopped_strategies.len() != release.sibling_stops.len()
            || rt.worker_by_strategy.len() != 1
            || rt.restart_grants.len() != 1
        {
            return Err(invalid("SHARED_PAPER_GATEWAY_AUTHORITY_CHANGED"));
        }
    }
    Ok(())
}

// An accepted hold and a proven-unsent order both consume their input.
// Recheck the release against the next proposal and current execution book.
fn before_first_write(
    rt: &Runtime,
    opening: &Opening,
    proposal: &DecisionProposal,
    message: &Json,
    sid: u64,
) -> Result<()> {
    let id = &proposal.strategy_instance;
    let original = &opening.source;
    let attempt = object(original, "resume_attempt")?;
    let head = object(attempt, "head")?;
    let grant = ExecutionAuthorization::from_json(object(attempt, "deadline_authorization")?)?;
    let reader = head.uint_field::<u64>("reader_session")?;
    let session = rt
        .sessions
        .get(&sid)
        .ok_or_else(|| invalid("RESUME_WORKER_MISSING"))?;
    let instrument = session
        .execution_instrument
        .as_ref()
        .ok_or_else(|| invalid("RESUME_INSTRUMENT_MISSING"))?;
    disk_fence(rt, original)?;
    verify_release(rt, opening, id, attempt)?;
    let anchor = opening
        .shared_checkpoint
        .as_ref()
        .ok_or_else(|| invalid("SHARED_PAPER_DEFERRED_CHECKPOINT_MISSING"))?;
    shared::deferred_checkpoint(
        rt,
        session,
        sid,
        proposal,
        anchor,
        &opening.refused,
        opening
            .placement_in_flight
            .as_ref()
            .map(|p| p.decision.as_str()),
    )
    .map_err(|_| invalid("SHARED_PAPER_DEFERRED_CHECKPOINT_MISMATCH"))?;
    if sid != opening.owner
        || opening.placement_in_flight.as_ref().is_some_and(|prior|
            prior.decision == proposal.decision_key.as_string() || !prior.committed(rt.journal.durable_prefix()))
        || opening.shared_registry.is_none()
        || field(original, "strategy_id") != Some(id.as_str())
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || rt.authority.utc_now_ns() >= attempt.int_field("expires_at_ns")?
        || rt.worker_by_strategy.get(id) != Some(&sid)
        || !rt.gateway.strategy_lease_active(id)
        || rt.gateway.auth_generation() != grant.auth_generation
        || proposal.auth_generation != grant.auth_generation
        || rt.core().auth_generation() != grant.auth_generation
        || proposal.trigger_key.mode != Mode::Paper
        || proposal.trigger_key.logical_run != proposal.logical_run
        || proposal.trigger_key.scope != proposal.cut_ref.scope
        || proposal.decision_key.trigger_digest != proposal.trigger_key.digest()
        || proposal.predecessor_revision != rt.core().financial_revision()
        || proposal.decision_key.predecessor_revision != proposal.predecessor_revision
        || session.reader_closed.load(Ordering::Acquire)
        || rt
            .sessions
            .get(&reader)
            .is_none_or(|s| s.role != PeerRole::Reader || s.reader_closed.load(Ordering::Acquire))
        || proposal.cut_ref.apply_sequence <= opening.after_sequence
        || proposal.cut_ref.source_generation != head.uint_field::<u64>("source_generation")?
        || rt.execution_book_sources.get(instrument).map(|(r, _)| *r) != Some(reader)
        || !rt
            .execution_books
            .get(instrument)
            .is_some_and(|book| book.cut_ref == proposal.cut_ref)
        || !fresh_execution_source(rt, session)
        || book_validity(
            message,
            proposal.cut_ref.digest(),
            proposal.cut_ref.schedule_digest,
            proposal.trigger_key.schedule_digest,
        )
        .is_none()
    {
        return Err(invalid("RESUME_FIRST_ORDER_AUTHORITY_CHANGED"));
    }
    Ok(())
}

fn first(
    rt: &Runtime,
    opening: &Opening,
    proposal: &DecisionProposal,
    message: &Json,
    sid: u64,
) -> Result<()> {
    let m = rt.lifecycle.as_ref().unwrap();
    let id = &proposal.strategy_instance;
    let session = rt
        .sessions
        .get(&sid)
        .ok_or_else(|| invalid("RESUME_WORKER_MISSING"))?;
    let original = &opening.source;
    let attempt = object(original, "resume_attempt")?;
    let head = object(attempt, "head")?;
    let grant = ExecutionAuthorization::from_json(object(attempt, "deadline_authorization")?)?;
    let instrument = session
        .execution_instrument
        .as_ref()
        .ok_or_else(|| invalid("RESUME_INSTRUMENT_MISSING"))?;
    let reader = head.uint_field::<u64>("reader_session")?;
    disk_fence(rt, original)?;
    let validity = book_validity(
        message,
        proposal.cut_ref.digest(),
        proposal.cut_ref.schedule_digest,
        proposal.trigger_key.schedule_digest,
    )
    .ok_or_else(|| invalid("RESUME_FIRST_TRIGGER_CHANGED"))?;
    if let Some(anchor) = &opening.shared_checkpoint {
        if !shared::first_checkpoint_matches(m, session, proposal, anchor)
            .map_err(|_| invalid("SHARED_PAPER_CANDIDATE_CHECKPOINT_MISMATCH"))?
        {
            return Err(invalid("SHARED_PAPER_PENDING_PROPOSAL_MISMATCH"));
        }
    }
    verify_release(rt, opening, id, attempt)?;
    let account = object(head, "account")?;
    let revision = account.uint_field::<u64>("economic_revision")?;
    let expected = account
        .clone()
        .set("auth_generation", Json::int(grant.auth_generation as i64));
    if sid != opening.owner
        || field(original, "strategy_id") != Some(id.as_str())
        || rt.config.stop_file.try_exists().unwrap_or(true)
        || rt.authority.utc_now_ns() >= attempt.int_field("expires_at_ns")?
        || rt.worker_by_strategy.get(id) != Some(&sid)
        || !rt.gateway.strategy_lease_active(id)
        || rt.gateway.auth_generation() != grant.auth_generation
        || proposal.auth_generation != grant.auth_generation
        || proposal.trigger_key.mode != Mode::Paper
        || proposal.trigger_key.logical_run != proposal.logical_run
        || proposal.trigger_key.scope != proposal.cut_ref.scope
        || proposal.decision_key.trigger_digest != proposal.trigger_key.digest()
        || opening.first_cut.get().and_then(Option::as_ref)
            != Some(&FirstBook {
                reader,
                cut: proposal.cut_ref.digest(),
                account: Digest::of_json(&expected),
                validity,
            })
        || proposal.predecessor_revision != revision
        || proposal.decision_key.predecessor_revision != revision
        || rt
            .sessions
            .get(&reader)
            .is_none_or(|s| s.role != PeerRole::Reader || s.reader_closed.load(Ordering::Acquire))
        || proposal.cut_ref.apply_sequence <= opening.after_sequence
        || proposal.cut_ref.source_generation != head.uint_field::<u64>("source_generation")?
        || rt
            .execution_book_sources
            .get(instrument)
            .map(|(reader, _)| *reader)
            != Some(reader)
        || !rt
            .execution_books
            .get(instrument)
            .is_some_and(|c| c.cut_ref.source_generation == proposal.cut_ref.source_generation)
        || !fresh_execution_source(rt, session)
        || session.reader_closed.load(Ordering::Acquire)
        || rt.core().seq() != head.uint_field::<u64>("prefix")?
        || rt.journal.durable_prefix() != rt.core().seq()
        || rt.journal.durable_digest().hex() != head.str_field("event_id")?
        || rt.core().financial_revision()
            != object(head, "account")?.uint_field::<u64>("economic_revision")?
    {
        return Err(invalid("RESUME_FIRST_DECISION_AUTHORITY_CHANGED"));
    }
    Ok(())
}

pub(in crate::service) use crate::worker::receipts::UNSENT_COMMIT_PENDING;

/// An uncommitted hold or a placement awaiting its first byte cannot
/// establish a new placement boundary. Refuse only the competing proposal.
/// The existing Gateway and STOP checks still own the earlier attempt.
pub(in crate::service) fn deferred_wait(
    rt: &Runtime,
    proposal: &DecisionProposal,
    sid: u64,
) -> Option<&'static str> {
    let review = rt.lifecycle.as_ref()?.first_order.as_ref()?;
    let id = &proposal.strategy_instance;
    if review.owner != sid
        || !proposal.actions.iter().any(|action| action.is_placement())
        || rt.gateway.failed_paper_review().is_some()
        || rt.gateway.shared_paper_wrote(id)
    {
        return None;
    }
    if let Some(pending) = &review.placement_in_flight {
        if rt
            .core()
            .orders()
            .any(|(_, order)| order.strategy == *id && rt.core().order_obligation_open(order))
        {
            return Some("RESUME_FIRST_WRITE_PENDING");
        }
        if !pending.committed(rt.journal.durable_prefix()) {
            return Some(UNSENT_COMMIT_PENDING);
        }
    }
    if rt.sessions.get(&sid)?.durable_accepted_cursor? > rt.journal.durable_prefix() {
        return Some("RESUME_RECEIPT_COMMIT_PENDING");
    }
    None
}

pub(in crate::service) fn first_allowed(
    rt: &mut Runtime,
    proposal: &DecisionProposal,
    message: &Json,
    sid: u64,
) -> bool {
    let Some(manager) = rt.lifecycle.as_ref() else {
        return true;
    };
    if manager
        .row(proposal.strategy_instance.as_str())
        .is_some_and(|row| row.get("resume_attempt").is_some())
        && rt.gateway.failed_paper_review().is_some()
    {
        close_failed_review(rt);
        return false;
    }
    let Some(opening) = manager.opening.as_ref() else {
        if let Some(review) = manager.first_order.as_ref() {
            if rt.gateway.shared_paper_wrote(&proposal.strategy_instance) {
                rt.lifecycle.as_mut().unwrap().first_order = None;
                return true;
            }
            if proposal.actions.iter().any(|action| action.is_placement()) {
                #[cfg(test)]
                paper_recovery_cuts::before_first(sid, proposal);
                if let Err(error) = before_first_write(rt, review, proposal, message, sid) {
                    let id = &proposal.strategy_instance;
                    rt.gateway.stop_strategy(id, "RESUME_FIRST_ORDER_BLOCKED");
                    rt.stopped_strategies.insert(id.clone());
                    stopped(rt, id.as_str());
                    return blocked(rt, id, error);
                }
            }
        }
        return true;
    };
    #[cfg(test)]
    let altered = paper_recovery_cuts::typed_first(proposal);
    #[cfg(test)]
    let proposal = altered.as_ref().unwrap_or(proposal);
    #[cfg(test)]
    paper_recovery_cuts::before_first(sid, proposal);
    if let Err(error) = first(rt, opening, proposal, message, sid) {
        let id = &proposal.strategy_instance;
        rt.gateway
            .stop_strategy(id, "RESUME_FIRST_DECISION_BLOCKED");
        rt.stopped_strategies.insert(id.clone());
        stopped(rt, id.as_str());
        return blocked(rt, id, error);
    }
    true
}

// A local refusal has no Core decision row. Keep its exact proposal until
// the first-write review ends. Never treat its cursor as an acceptance.
pub(in crate::service) fn remember_refusal(
    rt: &mut Runtime,
    sid: u64,
    proposal: &DecisionProposal,
    receipt: &DecisionReceipt,
) {
    if receipt.disposition == Disposition::Accepted {
        return;
    }
    if let Some(review) = rt
        .lifecycle
        .as_mut()
        .and_then(|m| m.first_order.as_mut())
        .filter(|review| review.owner == sid)
    {
        let key = Digest::of_json(&receipt.to_json());
        let payload = proposal.payload_digest();
        if let Some(existing) = review.refused.get_mut(&key) {
            if *existing != Some(payload) {
                *existing = None;
            }
        } else if review.refused.len() < DEFAULT_WORKER_HISTORY_FRAMES {
            review.refused.insert(key, Some(payload));
        }
    }
}

pub(in crate::service) fn accepted(
    rt: &mut Runtime,
    sid: u64,
    sequence: u64,
    receipt: &DecisionReceipt,
    placement: bool,
) {
    let Some(m) = rt.lifecycle.as_mut() else {
        return;
    };
    if m.opening.as_ref().is_some_and(|o| o.owner == sid) {
        let mut reviewed = m.opening.take().unwrap();
        if reviewed.shared_registry.is_some() {
            reviewed.after_sequence = sequence;
            m.first_order = Some(reviewed);
        }
    }
    // Even when the opening decision places an order the review must
    // survive a failed write. Only a positive writer result retires it.
    if let Some(review) = m.first_order.as_mut().filter(|r| r.owner == sid) {
        if placement {
            if let Some(guard) = &mut review.callback {
                guard.accept(receipt);
            }
            review.after_sequence = sequence;
            review.placement_in_flight = Some(PendingPlacement {
                decision: receipt.decision_key.clone(),
                terminal: None,
            });
        }
    }
}

/// Called only after the Core accepted a local or writer-side unsent fact.
/// A different order, a partial outcome or a repeated fact cannot move the fence.
pub(in crate::service) fn record_unsent(
    rt: &mut Runtime,
    order: myrmeon_core::ids::LogicalOrderId,
) {
    let Some(pending) = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.first_order.as_ref())
        .and_then(|r| r.placement_in_flight.as_ref())
        .filter(|p| p.terminal.is_none())
    else {
        return;
    };
    let core = rt.core();
    let Some(record) = core.decision(&pending.decision) else {
        return;
    };
    let orders = &record.receipt.order_refs;
    if !orders.iter().any(|o| o.logical_order_id == order)
        || !orders.iter().all(|o| {
            core.order(&o.logical_order_id)
                .is_some_and(|entry| entry.state == myrmeon_core::oms::OrderState::ProvenNotSent)
        })
    {
        return;
    }
    let seq = core.seq();
    if let Some(pending) = rt
        .lifecycle
        .as_mut()
        .and_then(|m| m.first_order.as_mut())
        .and_then(|r| r.placement_in_flight.as_mut())
    {
        pending.terminal = Some(seq);
    }
}

#[cfg(test)]
#[test]
fn shared_paper_zero_prefix_requires_a_separate_terminal_commit() {
    let mut pending = PendingPlacement {
        decision: "fixture".to_owned(),
        terminal: None,
    };
    assert!(!pending.committed(u64::MAX));
    pending.terminal = Some(53);
    assert!(!pending.committed(52));
    assert!(pending.committed(53));
    assert!(pending.committed(54));
}

pub(in crate::service) fn close_failed_review(rt: &mut Runtime) {
    if let Some(id) = rt.gateway.failed_paper_review() {
        if rt.stopped_strategies.insert(id.clone()) {
            rt.gateway.stop_strategy(&id, "RESUME_FIRST_WRITE_BLOCKED");
            stopped(rt, id.as_str());
            blocked(rt, &id, invalid("RESUME_FIRST_WRITE_AUTHORITY_CHANGED"));
        }
    }
}
