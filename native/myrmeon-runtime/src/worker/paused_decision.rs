//! First fresh input for the offline comparison. Both paths use precisely the
//! same public book, account view, clock and identity at the same economic head.
use super::super::{CutClock, WorkerConfig, WorkerEngine};
use super::{invalid, require};
use myrmeon_core::error::Result;
use myrmeon_core::event::{Action, ExactCutRef, Level, MarketCut};
use myrmeon_core::fixed::{Cash, Price, Qty};
use myrmeon_core::ids::{ChannelId, Digest, LogicalRunId, Product, ScopeId, TriggerKey};
use myrmeon_core::json::Json;
use myrmeon_core::market::ChannelKind;
use myrmeon_core::strategy::{
    compute_features, cut_events, CmpOp, Expr, Operand, RuleAction, StrategyInput, WorkerState,
};
use myrmeon_core::time::{LogicalTime, TimelineId};

pub(super) fn input(
    config: &WorkerConfig,
    header: &Json,
    state: &WorkerState,
    observed_ns: i64,
) -> Result<StrategyInput> {
    if !config.program.requires_external_strategy() {
        return book_input(config, header, state, observed_ns);
    }
    // The only intent must be gated by the stateful callback's fill count.
    // An unconditional rule would make matching drafts insufficient evidence.
    let [callback, order] = config.program.rules.as_slice() else {
        return Err(invalid());
    };
    let RuleAction::Custom(spec) = &callback.action else {
        return Err(invalid());
    };
    require(
        spec.events
            && spec.inputs.get("bid") == Some(&Operand::BestBid)
            && spec.outputs.contains("count")
            && order.when
                == (Expr::Compare {
                    left: Operand::StrategyOutput("count".into()),
                    op: CmpOp::Eq,
                    right: Operand::Const(Cash::parse("3")?.raw()),
                })
            && matches!(
                order.action,
                RuleAction::BuyIoc {
                    cash_bps: 1000,
                    price_offset_bps: 0
                }
            ),
    )?;
    book_input(config, header, state, observed_ns)
}

fn book_input(
    config: &WorkerConfig,
    header: &Json,
    state: &WorkerState,
    observed_ns: i64,
) -> Result<StrategyInput> {
    let row = header.get("decision_input").ok_or_else(invalid)?;
    row.config_fields(
        "first fresh book",
        &["sequence", "time_ns", "bid", "ask", "account"],
    )?;
    let snapshot = row.get("account").ok_or_else(invalid)?;
    let view = snapshot.get("view").ok_or_else(invalid)?;
    let owner = snapshot.get("owner").ok_or_else(invalid)?;
    require(
        snapshot.get("through") == header.get("through")
            && Digest::of_json(owner).hex() == header.str_field("owner_digest")?
            && view.int_field("auth_generation")? == 1
            && view.int_field("economic_revision")? > 0,
    )?;
    let pre_pause = header.str_field("operation")? == "ANCHOR";
    let account = super::super::parse_account_view(Some(view))?;
    require(
        account.cash_free > 0
            && account.position == account.base_free
            && if pre_pause {
                // Outstanding native orders have no deterministic projection.
                view.get("projected_position") == Some(&Json::Null)
                    && account.projected_position.is_none()
                    && view.str_field("cash_free")? == "49.98"
                    && view.str_field("base_free")? == "0.1"
                    && row.str_field("bid")? == "99"
                    && row.str_field("ask")? == "100"
            } else {
                account.projected_position == Some(account.position)
            },
    )?;
    let sequence = row.uint_field::<u64>("sequence")?;
    let time_ns = row.int_field("time_ns")?;
    let previous = if pre_pause {
        0
    } else {
        header.uint_field::<u64>("input_cursor")?
    };
    let [source] = config.source_bindings.as_slice() else {
        return Err(invalid());
    };
    require(
        config.product == Product::Spot
            && source.product == config.product
            && source.instrument.as_str() == config.instrument
            && source.venue.as_str() == config.venue
            && source.channel == ChannelKind::BookSnapshot
            && source.required_depth <= 1
            && config.decision_triggers == [source.channel]
            && state.samples == previous
            && state.last_apply_sequence == previous
            && state.last_source_generation == previous
            && state.accepted_cursor == header.uint_field::<u64>("accepted_cursor")?
            && sequence == previous + 1
            && time_ns > observed_ns
            && time_ns > snapshot.int_field("prefix_time_ns")?,
    )?;
    let logical_time = LogicalTime::new(TimelineId::new("rv5-offline")?, time_ns);
    let identity = Json::object()
        .set(
            "through",
            header.get("through").ok_or_else(invalid)?.clone(),
        )
        .set("book", row.clone());
    let level = |side| -> Result<Level> {
        Ok(Level {
            price: Price::parse(row.str_field(side)?)?,
            qty: Qty::parse("10")?,
        })
    };
    let cut = MarketCut {
        venue: source.venue.clone(),
        instrument: source.instrument.clone(),
        cut_ref: ExactCutRef {
            scope: ScopeId::new(format!("{}-{}", config.venue, config.instrument))?,
            source_generation: 1,
            apply_sequence: sequence,
            source_identity: Digest::of_json(&identity).hex(),
            schedule_digest: Digest::of(b"rv5-offline-book/1"),
            rules_version: "rv5-offline/1".into(),
            occurred_at_ns: Some(time_ns),
            received_at_ns: time_ns,
            available_at_ns: time_ns,
            logical_time: logical_time.clone(),
            original_deadline_ns: time_ns
                .checked_add(config.cut_deadline_ns)
                .ok_or_else(invalid)?,
        },
        bids: vec![level("bid")?],
        asks: vec![level("ask")?],
        last_price: None,
    };
    let events = cut_events(&cut, &config.source_bindings)?;
    let [event] = events.as_slice() else {
        return Err(invalid());
    };
    event.validate()?;
    let trigger = TriggerKey {
        mode: config.mode,
        logical_run: LogicalRunId::new(&config.logical_run)?,
        scope: cut.cut_ref.scope.clone(),
        schedule_digest: cut.cut_ref.schedule_digest,
        channel: ChannelId::new(event.kind.as_str())?,
        canonical_occurrence_key: event.logical_occurrence(),
    };
    Ok(StrategyInput {
        features: compute_features(&cut, state),
        cut,
        trigger,
        logical_time,
        events,
        account,
    })
}

pub(super) fn evaluate(
    engine: &mut WorkerEngine,
    state: &mut WorkerState,
    input: &StrategyInput,
) -> Result<Json> {
    let accepted = state.accepted_cursor;
    let sequence = input.cut.cut_ref.apply_sequence;
    let prior = Digest::of(&engine.snapshot(state));
    let clock = CutClock::new();
    clock.set(&input.logical_time);
    // This is the ordinary Worker callback and component evaluator. There is no
    // proposal, Service receipt, order reservation or executable output here.
    let draft = engine.on_event(state, input, &clock, Some(&input.cut))?;
    require(
        state.samples == sequence
            && state.last_apply_sequence == sequence
            && state.last_source_generation == 1
            && state.accepted_cursor == accepted
            && matches!(draft.actions.as_slice(), [Action::PlaceIoc { .. }]),
    )?;
    Ok(Json::object()
        .set(
            "actions",
            Json::array(draft.actions.iter().map(Action::to_json).collect()),
        )
        .set("state_before", Json::str(draft.state_before.hex()))
        .set("state_after", Json::str(draft.state_after.hex()))
        .set("prior_engine_digest", Json::str(prior.hex()))
        .set(
            "engine_digest",
            Json::str(Digest::of(&engine.snapshot(state)).hex()),
        )
        .set("trigger_digest", Json::str(input.trigger.digest().hex()))
        .set("input_cursor", Json::int(state.last_apply_sequence as i64))
        .set("accepted_cursor", Json::int(state.accepted_cursor as i64))
        .set("samples", Json::int(state.samples as i64)))
}
