//! R1 regression: retained RAW_FIELD facts must not survive a market-quality boundary.
//!
//! Each case exercises the same ComponentPlanEngine surface the real Worker uses. The
//! WorkerQuality transition is represented by `set_source_untrusted(alias, blocked)`, which
//! is exactly what `WorkerQuality::apply_to` calls for gap / depth-shortfall / repair states.
mod mc_support;

use mc_support::*;
use myrmeon_core::event::Level;
use myrmeon_core::fixed::{Price, Qty};
use myrmeon_core::ids::Product;
use myrmeon_core::market::{ChannelKind, Continuity, MarketPayload, NormalizedMarketEvent, SourceBinding};
use myrmeon_core::strategy::{ComponentPlanEngine, StrategyEngine, StrategyInput, TruthValue, WorkerState};

fn delta_binding(alias: &str, freshness_ns: i64) -> SourceBinding {
    let mut binding = binding(
        alias,
        SPOT,
        Product::Spot,
        ChannelKind::BookDelta,
        &["best_bid_qty", "best_ask_qty"],
        freshness_ns,
        "data:spot:read",
    );
    binding.required_depth = 5;
    binding
}

fn delta_event(
    binding: SourceBinding,
    sequence: u64,
    at_ns: i64,
    generation: u64,
    bid_qty: &str,
) -> NormalizedMarketEvent {
    let bid = Level { price: Price::parse("100.00").unwrap(), qty: Qty::parse(bid_qty).unwrap() };
    let ask = Level { price: Price::parse("101.00").unwrap(), qty: Qty::parse("1").unwrap() };
    let mut image = mc_support::cut(at_ns, "100.00", "101.00", Some("100.50"), sequence);
    image.bids = vec![bid.clone()];
    image.asks = vec![ask.clone()];
    let mut event = mc_support::event(
        binding,
        sequence,
        at_ns,
        at_ns,
        MarketPayload::Book {
            image: None,
            is_snapshot: false,
            bids: vec![bid],
            asks: vec![ask],
            update_id: Some(sequence),
        },
    );
    event.source_generation = generation;
    image.cut_ref.source_generation = generation;
    image.cut_ref.source_identity = event.native_occurrence_id.clone();
    assert!(event.attach_book_image(&image), "fixture image must certify this exact source occurrence");
    event.continuity = Continuity::complete();
    event
}

fn probe_rule(alias: &str) -> myrmeon_core::json::Json {
    no_order_rule(
        "stale-probe",
        compare(raw_operand(alias, "best_bid_qty"), "GT", constant("1")),
    )
}

fn engine_for(rules: Vec<myrmeon_core::json::Json>, mut bindings: Vec<SourceBinding>) -> ComponentPlanEngine {
    // The Trade channel must be a declared source channel because it is the decision trigger.
    bindings.push(spot_trade(0));
    let plan = plan(vec![], vec![]);
    let manifest = component_manifest(
        plan.clone(),
        bindings,
        vec![ChannelKind::Trade],
        Product::Spot,
        vec!["READ_MARKET"],
    );
    engine(program(rules), &manifest, &plan)
}

fn trade_input(at_ns: i64) -> StrategyInput {
    let trade = trade_event(spot_trade(0), 500, at_ns, "100.50");
    input(cut(at_ns, "100.00", "101.00", Some("100.50"), 500), at_ns, vec![trade], "10000", "0")
}

fn truth(engine: &ComponentPlanEngine, at_ns: i64) -> TruthValue {
    engine.evaluate_rule_truths(&trade_input(at_ns), at_ns).unwrap()[0]
}

#[test]
fn raw_field_cache_does_not_cross_quality_boundary() {
    let binding = delta_binding("depth-delta", 60_000_000_000);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![binding.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(binding.clone(), 1, t0, 1, "42")).unwrap();

    assert_eq!(truth(&engine, t0 + 1_000_000_000), TruthValue::True, "normal fresh delta is visible");
    // Quality boundary: the source becomes untrusted (gap/depth shortfall).
    engine.set_source_untrusted("depth-delta", true);
    assert_eq!(truth(&engine, t0 + 2_000_000_000), TruthValue::Unknown, "blocked source is unknown");
    // Repair evidence unblocks the source, but NO new delta for this alias has arrived yet.
    engine.set_source_untrusted("depth-delta", false);
    assert_eq!(truth(&engine, t0 + 3_000_000_000), TruthValue::Unknown,
        "a repair must not revive the pre-gap cached value");
    // A new delta with the current value is the first valid post-repair raw value.
    engine.apply_market_event(&delta_event(binding, 2, t0 + 4_000_000_000, 1, "0.5")).unwrap();
    assert_eq!(truth(&engine, t0 + 5_000_000_000), TruthValue::False,
        "a post-recovery delta supersedes the stale fact");
}

#[test]
fn freshness_zero_keeps_existing_semantics() {
    let binding = delta_binding("depth-delta", 0);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![binding.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(binding, 1, t0, 1, "42")).unwrap();
    engine.set_source_untrusted("depth-delta", true);
    engine.set_source_untrusted("depth-delta", false);
    assert_eq!(truth(&engine, t0 + 1_000_000_000), TruthValue::Unknown,
        "freshness_ns=0 never reads a retained fact");
}

#[test]
fn unrelated_source_cache_is_not_cleared() {
    let a = delta_binding("depth-a", 60_000_000_000);
    let b = delta_binding("depth-b", 60_000_000_000);
    let rules = vec![
        no_order_rule("probe-a", compare(raw_operand("depth-a", "best_bid_qty"), "GT", constant("1"))),
        no_order_rule("probe-b", compare(raw_operand("depth-b", "best_bid_qty"), "GT", constant("1"))),
    ];
    let mut engine = engine_for(rules, vec![a.clone(), b.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(a, 1, t0, 1, "42")).unwrap();
    engine.apply_market_event(&delta_event(b, 2, t0, 1, "42")).unwrap();
    engine.set_source_untrusted("depth-a", true);
    let at = t0 + 1_000_000_000;
    let truths = engine.evaluate_rule_truths(&trade_input(at), at).unwrap();
    assert_eq!(truths, vec![TruthValue::Unknown, TruthValue::True],
        "only the blocked alias loses its cached value");
    engine.set_source_untrusted("depth-a", false);
    let truths = engine.evaluate_rule_truths(&trade_input(at), at).unwrap();
    assert_eq!(truths, vec![TruthValue::Unknown, TruthValue::True],
        "repair of A does not fabricate a new A value and does not disturb B");
}

#[test]
fn generation_change_drops_previous_generation_cache() {
    let binding = delta_binding("depth-delta", 60_000_000_000);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![binding.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(binding.clone(), 1, t0, 1, "42")).unwrap();
    assert_eq!(truth(&engine, t0 + 1_000_000_000), TruthValue::True);
    engine.observe_source_generation(&delta_event(binding.clone(), 2, t0 + 2_000_000_000, 2, "42")).unwrap();
    assert_eq!(truth(&engine, t0 + 2_000_000_000), TruthValue::Unknown,
        "previous-generation fact is not readable after a reconnect");
    engine.apply_market_event(&delta_event(binding, 2, t0 + 3_000_000_000, 2, "42")).unwrap();
    assert_eq!(truth(&engine, t0 + 4_000_000_000), TruthValue::True,
        "new-generation fact is valid");
}

#[test]
fn checkpoint_restore_does_not_revive_invalidated_cache() {
    let binding = delta_binding("depth-delta", 60_000_000_000);
    let rules = vec![probe_rule("depth-delta")];
    let mut engine = engine_for(rules.clone(), vec![binding.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(binding.clone(), 1, t0, 1, "42")).unwrap();
    engine.set_source_untrusted("depth-delta", true);
    let bytes = engine.snapshot(&WorkerState::default());

    let mut restored = engine_for(rules, vec![binding]);
    restored.restore(&bytes, 0).unwrap();
    restored.set_source_untrusted("depth-delta", false);
    assert_eq!(truth(&restored, t0 + 2_000_000_000), TruthValue::Unknown,
        "checkpoint restore must not resurrect a fact invalidated before the snapshot");
}

#[test]
fn declared_depth_shortfall_recovery_uses_same_boundary() {
    let binding = delta_binding("depth-delta", 60_000_000_000);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![binding.clone()]);
    let t0 = 1_000_000_000i64;
    engine.apply_market_event(&delta_event(binding, 1, t0, 1, "42")).unwrap();
    // WorkerQuality.observe_depth_shortfall blocks this alias; apply_to maps it to the same
    // source-untrusted state used for gaps.
    engine.set_source_untrusted("depth-delta", true);
    let snapshot = book_event(spot_book(0), 2, t0 + 1_000_000_000, "100.00", "101.00");
    assert!(engine.observe_source_generation(&snapshot).unwrap(),
        "same-generation sibling snapshot is repair evidence, not a new delta fact");
    engine.set_source_untrusted("depth-delta", false);
    assert_eq!(truth(&engine, t0 + 1_000_000_000), TruthValue::Unknown,
        "depth-shortfall repair alone must not restore the old cached quantity");
}

#[test]
fn repair_only_snapshot_invalidates_its_producer_but_preserves_independent_funding() {
    let depth = delta_binding("depth-delta", 60_000_000_000);
    let funding = perp_funding(60_000_000_000);
    let rules = vec![
        no_order_rule("depth", compare(raw_operand("depth-delta", "best_bid_qty"), "GT", constant("1"))),
        no_order_rule("funding", compare(raw_operand("perp-funding", "funding_rate"), "GT", constant("0"))),
    ];
    let mut engine = engine_for(rules.clone(), vec![depth.clone(), funding.clone()]);
    let t0 = 1_000_000_000;
    engine.apply_market_event(&delta_event(depth.clone(), 1, t0, 1, "42")).unwrap();
    engine.apply_market_event(&funding_event(funding.clone(), 1, t0, t0, "0.0001")).unwrap();

    // The strategy declares only the delta alias. Worker receives this sibling snapshot
    // as repair-only evidence and does not pass it into ordinary component updates.
    let mut repair = book_event(spot_book(0), 2, t0 + 1_000_000_000, "100.00", "101.00");
    repair.source_generation = 17;
    let before = engine.snapshot(&WorkerState::default());
    let mut wrong_schema = repair.clone();
    wrong_schema.binding.schema_version = "other/1".into();
    assert!(engine.observe_source_generation(&wrong_schema).is_err());
    let mut wrong_channel = repair.clone();
    wrong_channel.binding.channel = ChannelKind::BookDelta;
    assert!(engine.observe_source_generation(&wrong_channel).is_err());
    assert_eq!(engine.snapshot(&WorkerState::default()), before,
        "a contradictory sibling must not advance generation or invalidate cached facts");
    assert!(engine.observe_source_generation(&repair).unwrap());
    let at = t0 + 2_000_000_000;
    assert_eq!(engine.evaluate_rule_truths(&trade_input(at), at).unwrap(),
        vec![TruthValue::Unknown, TruthValue::True]);
    assert!(!engine.apply_market_event(&delta_event(depth.clone(), 3, at, 1, "42")).unwrap(),
        "an old same-producer delta cannot reenter after a repair-only generation boundary");
    assert!(engine.apply_market_event(&funding_event(funding.clone(), 2, at, at, "0.0002")).unwrap(),
        "an independent producer's generation 1 remains valid beside spot generation 17");

    // Producer floors and their identities survive fresh-engine restore. A checkpoint
    // must not turn a repair-only boundary back into an unobserved generation.
    let bytes = engine.snapshot(&WorkerState::default());
    let mut restored = engine_for(rules, vec![depth.clone(), funding]);
    restored.restore(&bytes, 0).unwrap();
    assert!(!restored.apply_market_event(&delta_event(depth.clone(), 4, at, 1, "42")).unwrap());
    assert_eq!(restored.evaluate_rule_truths(&trade_input(at), at).unwrap(),
        vec![TruthValue::Unknown, TruthValue::True]);
    assert!(restored.apply_market_event(&delta_event(depth, 5, at + 1, 17, "0.5")).unwrap());
    assert_eq!(restored.evaluate_rule_truths(&trade_input(at + 2), at + 2).unwrap(),
        vec![TruthValue::False, TruthValue::True]);
}

#[test]
fn declared_event_uses_the_same_source_scoped_boundary_as_repair_evidence() {
    let a = delta_binding("depth-a", 60_000_000_000);
    let b = delta_binding("depth-b", 60_000_000_000);
    let rules = vec![
        no_order_rule("a", compare(raw_operand("depth-a", "best_bid_qty"), "GT", constant("1"))),
        no_order_rule("b", compare(raw_operand("depth-b", "best_bid_qty"), "GT", constant("1"))),
    ];
    let mut engine = engine_for(rules, vec![a.clone(), b.clone()]);
    let t0 = 1_000_000_000;
    engine.apply_market_event(&delta_event(a.clone(), 1, t0, 1, "42")).unwrap();
    let mut independent = delta_event(b.clone(), 1, t0, 1, "42");
    independent.provenance = "independent-fixture:wire/1".into();
    engine.apply_market_event(&independent).unwrap();
    // Direct engine warm-up/Replay ingestion does not depend on Worker making an
    // extra invalidation call. A higher generation of A does not evict B.
    engine.apply_market_event(&delta_event(a, 2, t0 + 1, 9, "0.5")).unwrap();
    assert_eq!(engine.evaluate_rule_truths(&trade_input(t0 + 2), t0 + 2).unwrap(),
        vec![TruthValue::False, TruthValue::True]);
    let mut foreign = book_event(spot_book(0), 3, t0 + 3, "100", "101");
    foreign.binding.authorized_scope = "data:unapproved:read".into();
    assert!(engine.observe_source_generation(&foreign).is_err());
    assert_eq!(engine.evaluate_rule_truths(&trade_input(t0 + 4), t0 + 4).unwrap(),
        vec![TruthValue::False, TruthValue::True]);
}

#[test]
fn stale_generation_in_current_input_cannot_bypass_cache_invalidation() {
    let depth = delta_binding("depth-delta", 60_000_000_000);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![depth.clone()]);
    let t0 = 1_000_000_000;
    engine.apply_market_event(&delta_event(depth.clone(), 1, t0, 1, "42")).unwrap();
    let mut repair = book_event(spot_book(0), 2, t0 + 1, "100", "101");
    repair.source_generation = 2;
    engine.observe_source_generation(&repair).unwrap();
    let at = t0 + 2;
    let mut current = trade_input(at);
    current.events[0].source_generation = 2;
    current.events.push(delta_event(depth, 3, at, 1, "42"));
    let mut state = WorkerState::default();
    let clock = virtual_clock(at);
    engine.on_event(&mut state, &current, &clock).unwrap();
    assert_eq!(engine.evaluate_rule_truths(&current, at).unwrap(), vec![TruthValue::Unknown],
        "current events and retained facts obey the same producer generation floor");
}

#[test]
fn supported_provenance_changes_keep_source_state_bounded_and_restore_exactly() {
    let depth = delta_binding("depth-delta", 60_000_000_000);
    let rules = vec![probe_rule("depth-delta")];
    let mut engine = engine_for(rules.clone(), vec![depth.clone()]);
    for sequence in 1..=16 {
        let mut event = delta_event(depth.clone(), sequence, sequence as i64, 1, "42");
        // The legacy cut helper and the typed Reader use different provenance strings.
        // Keep the existing alias ordering contract; identity changes need no growing map.
        event.provenance = format!("fixture-provenance-{sequence}");
        assert!(engine.apply_market_event(&event).unwrap());
    }
    let bytes = engine.snapshot(&WorkerState::default());
    let json = myrmeon_core::json::Json::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_eq!(json.get("source_boundaries").unwrap().as_array().unwrap().len(), 1);
    let mut restored = engine_for(rules, vec![depth]);
    restored.restore(&bytes, 0).unwrap();
    assert_eq!(truth(&restored, 20), TruthValue::True);
}

#[test]
fn raw_current_input_must_be_an_accepted_fact_even_if_its_identity_is_new() {
    let depth = delta_binding("depth-delta", 60_000_000_000);
    let mut engine = engine_for(vec![probe_rule("depth-delta")], vec![depth.clone()]);
    engine.apply_market_event(&delta_event(depth.clone(), 1, 1, 1, "0.5")).unwrap();
    let mut unprocessed = delta_event(depth, 2, 2, 1, "42");
    unprocessed.provenance = "not-yet-observed-producer".into();
    let mut input = trade_input(2);
    input.events.push(unprocessed.clone());
    assert_eq!(engine.evaluate_rule_truths(&input, 2).unwrap(), vec![TruthValue::False],
        "an unknown producer has no permissive generation-floor fallback; the accepted fresh fact remains 0.5");
    assert!(engine.apply_market_event(&unprocessed).unwrap());
    assert_eq!(engine.evaluate_rule_truths(&input, 2).unwrap(), vec![TruthValue::True],
        "after normal binding/order validation admits the event, its actual value is readable");
}
