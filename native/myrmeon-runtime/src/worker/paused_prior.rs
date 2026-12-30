//! Build the pre-pause image with ordinary receipt, observation and market
//! handlers. The guarded owner pins the original authenticated Journal batch.
use super::super::CutClock;
use super::{
    decision, invalid, paused_batch, python_worker, require, Digest, Json, Result, WorkerConfig,
    WorkerEngine, WorkerState,
};
use myrmeon_core::event::{DecisionReceipt, Disposition};

pub(super) fn initialize(
    config: &WorkerConfig,
    header: &Json,
    source: &Json,
    engine: &mut WorkerEngine,
    state: &mut WorkerState,
) -> Result<i64> {
    source.config_fields("pre-pause evidence", &["history", "receipts", "book"])?;
    let history = source.get("history").ok_or_else(invalid)?;
    let book = source.get("book").ok_or_else(invalid)?;
    let receipts = source
        .get("receipts")
        .and_then(Json::as_array)
        .ok_or_else(invalid)?;
    require(receipts.len() == 3 && history.get("through") == header.get("through"))?;
    let scan = header
        .clone()
        .set("operation", Json::str("APPLY"))
        .set("after", history.get("after").ok_or_else(invalid)?.clone())
        .set("batch_digest", Json::str(Digest::of_json(history).hex()));
    let events = paused_batch::validate(&scan, history, &config.strategy_id)?;
    let mut pending = receipts.iter();
    let mut seen = std::collections::BTreeSet::new();
    let mut floor = 0;
    for event in &events {
        floor = floor.max(event.int_field("time_ns")?);
        if event.str_field("kind")? == "ORDER_INSTALLED" {
            let raw = pending.next().ok_or_else(invalid)?;
            let receipt = DecisionReceipt::from_json(raw)?;
            let [order] = receipt.order_refs.as_slice() else {
                return Err(invalid());
            };
            require(
                receipt.to_json() == *raw
                    && receipt.disposition == Disposition::Accepted
                    && receipt.accepted_cursor == event.uint_field::<u64>("sequence")?
                    && receipt.accepted_cursor > state.accepted_cursor
                    && order.strategy_instance.as_str() == config.strategy_id
                    && order.product == config.product
                    && order.venue.as_str() == config.venue
                    && order.instrument.as_str() == config.instrument
                    && seen.insert(receipt.decision_key.clone())
                    && order.logical_order_id.hex() == event.str_field("order_id")?,
            )?;
            engine.on_decision_receipt(state, &receipt);
            require(state.accepted_cursor == receipt.accepted_cursor)?;
        }
        let WorkerEngine::Component(component) = engine else {
            return Err(invalid());
        };
        if let Some(spec) = component.event_spec().cloned() {
            let memory = component.callback_memory.as_mut().ok_or_else(invalid)?;
            python_worker::observe(&spec, true, memory, event)?;
        } else {
            require(
                !config.program.requires_external_strategy() && component.callback_memory.is_none(),
            )?;
        }
    }
    require(
        pending.next().is_none()
            && state.accepted_cursor == header.uint_field::<u64>("accepted_cursor")?,
    )?;
    let framed = header.clone().set("decision_input", book.clone());
    let input = decision::input(config, &framed, state, floor)?;
    let clock = CutClock::new();
    clock.set(&input.logical_time);
    let draft = engine.on_event(state, &input, &clock, Some(&input.cut))?;
    require(
        matches!(
            draft.actions.as_slice(),
            [myrmeon_core::event::Action::NoOrder]
        ) && state.samples == 1
            && state.last_apply_sequence == 1
            && state.last_source_generation == 1
            && state.accepted_cursor == header.uint_field::<u64>("accepted_cursor")?,
    )?;
    Ok(input.logical_time.ticks_ns)
}
