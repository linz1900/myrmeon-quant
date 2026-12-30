mod mc_support;

use myrmeon_core::{
    event::Action,
    fixed::Cash,
    ids::{Product, Side},
    json::Json,
    market::{ChannelKind, QualityStatus},
    strategy::{EconomicField, EconomicInputs, Operand, Program, RuleAction, StrategyEngine, WorkerState},
};
use mc_support::*;

fn working_orders(qty: &str) -> EconomicInputs {
    let mut row = Json::object();
    for key in ["POSITION_AVG_ENTRY_PRICE", "POSITION_COST_BASIS", "REALIZED_PNL", "CASH_RESERVED",
        "PROJECTED_POSITION", "PENDING_NET_QUANTITY", "UNREALIZED_PNL", "EXECUTION_SCOPE_EQUITY"] {
        row = row.set(key, Json::Null);
    }
    EconomicInputs::decode(&row.set("OPEN_ORDER_QUANTITY", Json::str(qty))).unwrap()
}

#[test]
fn protective_stop_survives_checkpoint_and_waits_for_terminal_evidence() {
    let book = spot_book(1000);
    let plan = plan(vec![],vec![]);
    let manifest = component_manifest(plan.clone(),vec![book.clone()],vec![ChannelKind::BookSnapshot],Product::Spot,vec!["SPOT_IOC"]);
    let p = program(vec![Json::object().set("id",Json::str("exit"))
        .set("when",Json::object().set("kind",Json::str("ALWAYS")))
        .set("action",Json::object().set("kind",Json::str("PROTECT_POSITION_IOC"))
            .set("stop",constant("95")).set("take",constant("105")).set("price_offset_bps",Json::int(0)))]);
    let mut running = engine(p.clone(), &manifest, &plan);
    let mut state = WorkerState::default();
    for (i,bid,qty,working,exit) in [(1,"90","1","0",true),(2,"100","0.4","0.4",false),
        (3,"100","0.4","0",true),(4,"100","0","0",false),(5,"100","1","0",false)] {
        let t = i as i64 * 10;
        let mut step = input(cut(t,bid,"101",None,i),t,vec![book_event(book.clone(),i,t,bid,"101")],"1000",qty);
        step.account.economic = Some(working_orders(working));
        step.account.position=Cash::parse(qty).unwrap().raw();
        step.account.projected_position=Some(step.account.position);
        let draft=running.on_event(&mut state,&step,&virtual_clock(t)).unwrap();
        if exit {
            assert!(matches!(&draft.actions[..],[Action::PlaceIoc{side:Side::Sell,qty:q,..}] if Cash::from(*q).raw()==step.account.position));
        } else {assert_eq!(draft.actions,vec![Action::NoOrder]);}
        let snapshot=running.snapshot(&state);
        running=engine(p.clone(),&manifest,&plan);
        state=running.restore(&snapshot,0).unwrap();
    }
}

fn adaptive_program(increment: &str) -> Program {
    let when = compare(raw_operand("spot-book", "best_bid"), "GT", constant("90"));
    let previous = Json::object().set("kind", Json::str("STATE"))
        .set("name", Json::str("target")).set("initial", Json::str("0"));
    let update = Json::object().set("kind", Json::str("CALC")).set("op", Json::str("ADD"))
        .set("left", previous.clone()).set("right", constant(increment));
    program(vec![
        Json::object().set("id", Json::str("raise")).set("when", when)
            .set("action", Json::object().set("kind", Json::str("SET_STATE"))
                 .set("name", Json::str("target")).set("value", update)),
        Json::object().set("id", Json::str("rebalance")).set("when", Json::object().set("kind", Json::str("ALWAYS")))
            .set("action", Json::object().set("kind", Json::str("TARGET_POSITION_IOC"))
                 .set("quantity", previous).set("price_offset_bps", Json::int(0))),
    ])
}

#[test]
fn state_target_replay_and_unknown_obligation_use_identical_inputs() {
    let book = spot_book(1_000);
    let plan = plan(vec![], vec![]);
    let manifest = component_manifest(plan.clone(), vec![book.clone()],
        vec![ChannelKind::BookSnapshot], Product::Spot, vec!["SPOT_IOC"]);
    let program = adaptive_program("0.2");
    let mut running = engine(program.clone(), &manifest, &plan);
    let mut state = WorkerState::default();
    let step = |sequence: u64, bid: &str, projected: Option<&str>| {
        let time = sequence as i64 * 10;
        let mut event = input(cut(time,bid,"101",None,sequence),time,
            vec![book_event(book.clone(),sequence,time,bid,"101")],"1000","0");
        event.account.projected_position = projected.map(|qty|Cash::parse(qty).unwrap().raw());
        event
    };
    let first = step(1, "100", Some("0"));
    let decision = running.on_event(&mut state,&first,&virtual_clock(10)).unwrap();
    assert_eq!(decision.actions,vec![Action::NoOrder]); // register update is visible next step
    let snapshot = running.snapshot(&state);
    let mut replay = engine(program, &manifest, &plan);
    let mut restored = replay.restore(&snapshot,0).unwrap();
    let mut revised = engine(adaptive_program("0.5"), &manifest, &plan);
    assert!(revised.restore(&snapshot,0).is_err());
    for (i, bid, projected, size) in [
        (2,"80", Some("0.08"),Some("0.12")),
        (3,"80", Some("0.2"),None), // includes outstanding responsibility
        (4,"100",None,None), // historical account without outstanding projection
        (5,"80",Some("0.5"),Some("-0.1")),
    ] {
        let event = step(i,bid,projected);
        let clock = virtual_clock(i as i64 * 10);
        let result = running.on_event(&mut state,&event,&clock).unwrap();
        let other = replay.on_event(&mut restored,&event,&clock).unwrap();
        assert_eq!(result.actions,other.actions);
        assert_eq!(result.state_after,other.state_after);
        match size {
            None => assert_eq!(result.actions,vec![Action::NoOrder]),
            Some(size) => match &result.actions[..] {
                [Action::PlaceIoc {side,qty,..}] => {
                    let expected = Cash::parse(size).unwrap();
                    assert_eq!(*side,if expected.is_positive(){Side::Buy}else{Side::Sell});
                    assert_eq!(Cash::from(*qty),expected.abs().unwrap());
                }
                unexpected => panic!("unexpected target action {unexpected:?}"),
            }
        }
        let checkpoint = running.snapshot(&state);
        assert_eq!(checkpoint,replay.snapshot(&restored));
        assert!(running.on_event(&mut state,&event,&clock).unwrap().actions.is_empty());
        assert_eq!(checkpoint,running.snapshot(&state));
    }
}

#[test]
fn missing_trigger_is_replayed_and_a_fresh_book_cannot_recreate_path_dependent_state() {
    let mut book = spot_book(1_000);
    book.required_depth = 1;
    let plan = plan(vec![],vec![]);
    let manifest = component_manifest(plan.clone(), vec![book.clone()], vec![ChannelKind::BookSnapshot],
        Product::Spot,vec!["SPOT_IOC"]);
    let mut live = engine(adaptive_program("0.2"), &manifest, &plan);
    let mut state = WorkerState::default();
    let mut reader = book.clone();
    reader.freshness_ns = 2_000;
    let event = |n| {
        let time = n as i64 * 10;
        let mut step = input(cut(time,"100","101",None,n),time,
            vec![book_event(reader.clone(),n,time,"100","101")],"1000","0");
        step.account.projected_position = Some(0);
        step
    };
    live.on_event(&mut state,&event(1),&virtual_clock(10)).unwrap();
    let pre_gap = live.snapshot(&state);
    let mut missing = event(2);
    missing.events[0].continuity.status = QualityStatus::Gap;
    missing.events[0].continuity.reason = "missing trigger".into();
    assert!(live.on_event(&mut state,&missing,&virtual_clock(20)).unwrap().actions.is_empty());
    let mut recovered = engine(adaptive_program("0.2"),&manifest,&plan);
    let mut restored = recovered.restore(&pre_gap,0).unwrap();
    recovered.observe_missing_trigger(&missing.events[0]); // restart with the separately durable Worker GAP
    for (runtime, worker) in [(&mut live, &mut state), (&mut recovered, &mut restored)] {
        let result = runtime.on_event(worker,&event(3),&virtual_clock(30)).unwrap();
        assert_eq!(result.actions,vec![Action::NoOrder]);
        assert_eq!(runtime.adaptive_state().unwrap().get("values").unwrap().get("target"),Some(&Json::Null));
    }
    assert_eq!(live.snapshot(&state), recovered.snapshot(&restored));
}

#[test]
fn missing_trigger_with_different_depth_requires_a_known_assignment() {
    let mut book = spot_book(1_000);
    book.required_depth = 1;
    let plan = plan(vec![], vec![]);
    let manifest = component_manifest(plan.clone(), vec![book.clone()], vec![ChannelKind::BookSnapshot],
        Product::Spot, vec!["SPOT_IOC"]);
    let mut program = adaptive_program("0.2");
    let target = Cash::parse("0.2").unwrap();
    program.rules[0].action = RuleAction::SetState {
        name: "target".into(),
        value: Operand::Const(target.raw()),
    };
    let mut running = engine(program.clone(), &manifest, &plan);
    let mut state = WorkerState::default();
    let step = |n, bid: &str, projected| {
        let time = n as i64 * 10;
        let mut step = input(cut(time, bid, "101", None, n), time,
            vec![book_event(book.clone(), n, time, bid, "101")], "1000", "0");
        step.account.projected_position = Some(projected);
        step.account.economic = Some(working_orders(if projected == 0 { "0" } else { "0.2" }));
        step
    };
    running.on_event(&mut state, &step(1, "100", 0), &virtual_clock(10)).unwrap();
    let mut missing = step(2, "80", 0);
    missing.events[0].binding.required_depth = 5;
    missing.events[0].continuity.status = QualityStatus::Gap;
    running.on_event(&mut state, &missing, &virtual_clock(20)).unwrap();
    let mut replay = engine(program, &manifest, &plan);
    let mut restored = replay.restore(&running.snapshot(&state), 0).unwrap();
    for (n, bid, projected) in [
        (3, "80", 0), // fresh book alone
        (4, "100", 0), // assignment is visible only on the next step
        (5, "80", target.raw()), // outstanding order already projects to the target
        (6, "80", 0),
    ] {
        let input = step(n, bid, projected);
        let clock = virtual_clock(n as i64 * 10);
        let draft = running.on_event(&mut state, &input, &clock).unwrap();
        let other = replay.on_event(&mut restored, &input, &clock).unwrap();
        assert_eq!(draft.state_after, other.state_after);
        assert_eq!(draft.actions, other.actions);
        if n == 6 {
            assert!(matches!(&draft.actions[..], [Action::PlaceIoc { side: Side::Buy, qty, .. }]
                if Cash::from(*qty) == target));
        } else {
            assert_eq!(draft.actions, vec![Action::NoOrder]);
        }
    }
}

#[test]
fn missing_trigger_ignores_unrelated_sources_and_duplicate_or_stale_facts() {
    let mut book = spot_book(1_000);
    book.required_depth = 1;
    let plan = plan(vec![], vec![]);
    let manifest = component_manifest(plan.clone(), vec![book.clone(), spot_trade(1_000)],
        vec![ChannelKind::BookSnapshot], Product::Spot, vec!["SPOT_IOC"]);
    let mut program = adaptive_program("0.2");
    program.rules[0].action = RuleAction::SetState {
        name: "target".into(),
        value: Operand::Economic(EconomicField::OpeningQty),
    };
    let mut running = engine(program, &manifest, &plan);
    let mut state = WorkerState::default();
    let mut first = book_event(book.clone(), 1, 10, "100", "101");
    first.source_generation = 2;
    let mut step = input(cut(10, "100", "101", None, 1), 10, vec![first.clone()], "1000", "0.2");
    step.account.position = Cash::parse("0.2").unwrap().raw();
    step.account.economic = Some(working_orders("0"));
    running.on_event(&mut state, &step, &virtual_clock(10)).unwrap();
    let before = running.adaptive_state().unwrap();
    assert_eq!(before.get("values").unwrap().str_field("target").unwrap(), "0.2");
    assert_eq!(before.get("position_window").unwrap().get("invalid"), Some(&Json::Bool(false)));
    let mut gap = book_event(book, 2, 20, "80", "101");
    gap.source_generation = 2;
    gap.continuity.status = QualityStatus::Gap;
    let mut trade = trade_event(spot_trade(1_000), 2, 20, "80");
    trade.continuity.status = QualityStatus::Gap;
    running.observe_missing_trigger(&trade);
    for case in ["alias", "scope", "schema", "binding schema", "channel", "binding channel",
        "generation", "sequence", "occurrence"] {
        let mut other = gap.clone();
        match case {
            "alias" => other.binding.alias = "other".into(),
            "scope" => other.binding.authorized_scope = "other".into(),
            "schema" => other.schema_version = "other/1".into(),
            "binding schema" => other.binding.schema_version = "other/1".into(),
            "channel" => other.kind = ChannelKind::BookDelta,
            "binding channel" => other.binding.channel = ChannelKind::BookDelta,
            "generation" => other.source_generation = 1,
            "sequence" => other.source_sequence = 1,
            "occurrence" => other.native_occurrence_id = first.native_occurrence_id.clone(),
            _ => unreachable!(),
        }
        running.observe_missing_trigger(&other);
        assert_eq!(running.adaptive_state().unwrap(), before, "{case}");
    }
    gap.binding.required_fields.reverse();
    running.observe_missing_trigger(&gap);
    let after = running.adaptive_state().unwrap();
    assert_eq!(after.get("values").unwrap().get("target"), Some(&Json::Null));
    assert_eq!(after.get("position_window").unwrap().get("invalid"), Some(&Json::Bool(true)));
}
