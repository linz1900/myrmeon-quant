//! Offline fixture only. One pre-pause bid seeds the EMA. The first fresh
//! book completes its warm-up, and the final position gates the cash-sized IOC.
use super::{invalid, require, Json, Result, WorkerConfig, WorkerEngine, WorkerState};
use myrmeon_core::component::{InputSource, ValueState};
use myrmeon_core::fixed::Cash;
use myrmeon_core::market::ChannelKind;
use myrmeon_core::strategy::{CmpOp, Expr, Operand, RuleAction};

pub(super) fn validate(config: &WorkerConfig) -> Result<()> {
    let plan = config.component_plan.as_ref().ok_or_else(invalid)?;
    let ([ema], [book], [rule]) = (
        plan.instances.as_slice(),
        config.source_bindings.as_slice(),
        config.program.rules.as_slice(),
    ) else {
        return Err(invalid());
    };
    let [input] = ema.inputs.as_slice() else {
        return Err(invalid());
    };
    require(
        plan.edges.is_empty()
            && ema.instance_id == "ema"
            && ema.component_id == "ema.standard"
            && ema.semantic_version == "1"
            && ema.parameters == Json::object().set("period", Json::int(2))
            && book.alias == "book"
            && book.channel == ChannelKind::BookSnapshot
            && book.required_fields.iter().any(|field| field == "best_bid")
            && input.port == "in"
            && input.source
                == (InputSource::SourceField {
                    alias: book.alias.clone(),
                    field: "best_bid".into(),
                }),
    )?;
    let gates = Expr::And(vec![
        Expr::Compare {
            left: Operand::Component {
                instance_id: ema.instance_id.clone(),
            },
            op: CmpOp::Gt,
            right: Operand::Const(0),
        },
        Expr::Compare {
            left: Operand::Position,
            op: CmpOp::Gt,
            right: Operand::Const(Cash::parse("0.1")?.raw()),
        },
    ]);
    require(
        rule.when == gates
            && matches!(
                rule.action,
                RuleAction::BuyIoc {
                    cash_bps: 1000,
                    price_offset_bps: 0
                }
            ),
    )
}

pub(super) fn verify(engine: &WorkerEngine, state: &WorkerState) -> Result<()> {
    let WorkerEngine::Component(component) = engine else {
        return Err(invalid());
    };
    require(
        !component.has_managed_learning()
            && component.event_spec().is_none()
            && component.callback_memory.is_none()
            && component.updates() == state.samples
            && state.accepted_cursor > 0,
    )?;
    // The visible output alone cannot attest the hidden seed during warm-up.
    // Check the accumulator without feeding another event to the component.
    let snapshot = component.freeze_checkpoint(state).materialize();
    let [instance] = snapshot
        .get("plan")
        .and_then(|plan| plan.get("instances"))
        .and_then(Json::as_array)
        .ok_or_else(invalid)?
        .as_slice()
    else {
        return Err(invalid());
    };
    let accumulator = instance.get("state").ok_or_else(invalid)?;
    let output = component.values().get("ema").ok_or_else(invalid)?;
    let (value, readiness) = match state.samples {
        1 => ("99", ValueState::NotReady),
        // 99 + (100 - 99) * 2/3, rounded to eight decimal places.
        2 => ("99.66666667", ValueState::Ready),
        _ => return Err(invalid()),
    };
    require(
        instance.str_field("instance_id")? == "ema"
            && accumulator.uint_field::<u64>("samples")? == state.samples
            && accumulator.str_field("value")? == value
            && output.state == readiness
            && output.numeric
                == (readiness == ValueState::Ready).then_some(Cash::parse(value)?.raw()),
    )
}
