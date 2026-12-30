use super::*;
use crate::component::{
    CalculationComponent, CalculationPlan, CompiledPlan, ComponentFactory, ComponentInput,
    ComponentLimits, ComponentRegistry, InputBinding,
};
use crate::fixed::{Price, Qty};
use crate::ids::{InstrumentId, Product, VenueId};
use crate::market::{Continuity, MarketPayload};
use crate::strategy::builtins;
use crate::time::{LogicalTime, TimelineId};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn binding(alias: &str) -> SourceBinding {
    SourceBinding {
        alias: alias.into(),
        venue: VenueId::new("sim").unwrap(),
        product: Product::Spot,
        instrument: InstrumentId::new("BTCUSDT").unwrap(),
        channel: ChannelKind::Observation,
        schema_version: "synthetic-spot/1".into(),
        required_fields: vec!["close".into(), "volume".into()],
        required_depth: 0,
        freshness_ns: 4_000,
        authorized_scope: "data:controlled:read".into(),
    }
}

fn event(binding: &SourceBinding, n: u64, time: i64) -> NormalizedMarketEvent {
    let close = 100_000_000 + (n % 7) as i64 * 300_000 + (n % 3) as i64 * 2_000;
    NormalizedMarketEvent {
        binding: binding.clone(),
        kind: binding.channel,
        schema_version: binding.schema_version.clone(),
        native_occurrence_id: format!("{}-{n}", binding.alias),
        source_generation: 1,
        source_sequence: n,
        occurred_at_ns: Some(time),
        received_at_ns: time,
        available_at_ns: time,
        logical_time: LogicalTime::new(TimelineId::new("candle-test").unwrap(), time),
        provenance: "controlled-candle-regression".into(),
        rules_version: "test/1".into(),
        continuity: Continuity::complete(),
        payload: MarketPayload::Observation {
            close: Price::from_raw(close),
            volume: Some(Qty::from_raw(100_000_000 + (n % 5) * 10_000_000)),
        },
    }
}

fn learner(params: Json, sample: &SourceBinding, target: &SourceBinding) -> CompiledPlan {
    let bind = |port: &str, alias: &str, field: &str| InputBinding {
        port: port.into(),
        source: InputSource::SourceField {
            alias: alias.into(),
            field: field.into(),
        },
    };
    let instance = ComponentInstance {
        instance_id: "predict".into(),
        component_id: "online.candle".into(),
        semantic_version: "1".into(),
        parameters: params.set("max_source_age_ns", Json::int(4_000)),
        inputs: vec![
            bind("sample", &sample.alias, "close"),
            bind("f1", &sample.alias, "close"),
            bind("label", &target.alias, "close"),
            bind("f2", &target.alias, "volume"),
        ],
    };
    let plan = CalculationPlan {
        plan_id: "test-candle".into(),
        artifact_digest: Digest::ZERO,
        instances: vec![instance],
        edges: vec![],
        max_nodes: 2,
        max_depth: 2,
    };
    let mut compiled = CompiledPlan::compile(
        &plan,
        &builtins::registry().unwrap(),
        ComponentLimits::default(),
    )
    .unwrap();
    compiled.bind_sources(&BTreeMap::from([
        (sample.alias.clone(), sample.clone()),
        (target.alias.clone(), target.clone()),
    ]));
    compiled.set_deterministic_replay(true);
    compiled
}

fn report(plan: &CompiledPlan) -> Json {
    plan.diagnostics().get("predict").unwrap().clone()
}

#[test]
fn candle_samples_a_clocked_feature_after_its_other_source_goes_idle() {
    let sample = binding("sample");
    let target = binding("target");
    let original = learner(Json::object(), &sample, &target);
    let mut plan = original.plan().clone();
    plan.instances[0].inputs.iter_mut().find(|input| input.port == "f2").unwrap().source =
        InputSource::Upstream { instance_id: "recent".into(), port: "out".into() };
    plan.instances.push(ComponentInstance {
        instance_id: "recent".into(),
        component_id: "rolling".into(),
        semantic_version: "1".into(),
        parameters: Json::object().set("operation", Json::str("SUM")).set("window_ns", Json::int(200)),
        inputs: vec![InputBinding {
            port: "in".into(),
            source: InputSource::SourceField { alias: target.alias.clone(), field: "volume".into() },
        }],
    });
    let mut compiled = CompiledPlan::compile(&plan, &builtins::registry().unwrap(), ComponentLimits::default()).unwrap();
    compiled.bind_sources(&BTreeMap::from([
        (sample.alias.clone(), sample.clone()),
        (target.alias.clone(), target.clone()),
    ]));
    let feature = |compiled: &CompiledPlan| {
        let snapshot = compiled.snapshot();
        let state = snapshot.get("instances").unwrap().as_array().unwrap().iter()
            .find(|value| value.str_field("instance_id") == Ok("predict")).unwrap()
            .get("state").unwrap();
        let stored: Stored = serde_json::from_str(state.str_field("checkpoint").unwrap()).unwrap();
        stored.observations[1].as_ref().unwrap().value
    };
    compiled.update(&event(&target, 1, 100)).unwrap();
    compiled.update(&event(&sample, 1, 150)).unwrap();
    assert!((feature(&compiled) - 1.1).abs() < 0.00001);
    compiled.update(&event(&sample, 2, 300)).unwrap();
    assert_eq!(feature(&compiled), 0.0);
}

#[test]
fn label_transform_sets_the_unit_during_warmup_prediction_and_restore() {
    let sample = binding("sample");
    for (label, unit) in [
        ("value", ComponentUnit::Price),
        ("difference", ComponentUnit::Price),
        ("return", ComponentUnit::Ratio),
        ("direction", ComponentUnit::Ratio),
    ] {
        let params = Json::object().set("label", Json::str(label));
        let mut plan = learner(params.clone(), &sample, &sample);
        assert_eq!(plan.instance_unit("predict"), Some(unit));
        for n in 1..=4 {
            plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
            assert_eq!(plan.values()["predict"].unit, unit);
        }
        assert!(plan.values()["predict"].is_ready());
        let mut restored = learner(params, &sample, &sample);
        restored.restore(&plan.snapshot()).unwrap();
        assert_eq!(restored.values(), plan.values());
        assert_eq!(report(&restored).str_field("output_unit").unwrap(), unit.as_str());
    }
}

#[test]
fn explicit_model_shape_and_window_are_costed_before_tensor_allocation() {
    let params = Json::object()
        .set("layers", Json::array(vec![Json::object().set("width", Json::int(65)); 5]))
        .set("window_size", Json::int(2049))
        .set("pending_limit", Json::int(2050))
        .set("horizon_events", Json::int(513));
    let config = Config::parse(&params, 2).unwrap();
    assert_eq!((config.layers.len(), config.window, config.pending), (5, 2049, 2050));
    assert!(config.bounds().unwrap().0 > 1_000_000);
    let huge = params.set("layers", Json::array(vec![
        Json::object().set("width", Json::int(i64::MAX)),
    ]));
    assert!(Config::parse(&huge, 2).unwrap().bounds().is_err());
}

#[test]
fn decimal_parameters_follow_the_operator_and_tensor_precision() {
    for (name, value) in [
        ("learning_rate", "2"), ("learning_rate", "1e-30"), ("learning_rate_decay", "4"),
        ("huber_delta", "1e-20"), ("huber_delta", "1e9"), ("momentum", "1.25"),
        ("beta1", "0.999995"), ("beta2", "0.9999995"), ("epsilon", "2"),
        ("l1", "12"), ("l2", "128"), ("forgetting", "1e-6"), ("forgetting", "+0010.0e-1"),
        ("learning_rate", "0"), ("forgetting", "0"), ("rff_gamma", "0"), ("rff_gamma", "1e65"),
    ] {
        assert!(Config::parse(&Json::object().set(name, Json::str(value)), 1).is_ok(), "{name}={value}");
    }
    // A zero or negative multiplier is a defined explicit AdamW update.
    for decay in ["0.5", "12"] {
        let params = Json::object().set("optimizer", Json::str("adamw"))
            .set("learning_rate", Json::str("2")).set("weight_decay", Json::str(decay));
        assert!(Config::parse(&params, 1).is_ok());
    }
    for (name, invalid) in [
        ("learning_rate", "1e-50"), ("learning_rate", "inf"), ("l1", "1e-900"),
        ("l1", "-1"), ("l2", "1e-45"), ("epsilon", "0"), ("beta1", "0.999999999"),
        ("beta2", "1"), ("momentum", "0.999999999"), ("forgetting", "1.1"),
        ("forgetting", "-0.1"), ("forgetting", "1.0000000000000000001"),
        ("momentum", "0.99999999999999999999999"), ("rff_gamma", "1e200"),
    ] {
        assert!(Config::parse(&Json::object().set(name, Json::str(invalid)), 1).is_err(), "{name}={invalid}");
    }
}

#[test]
fn small_forgetting_factors_preserve_normalized_single_row_batches() {
    let sample = binding("sample");
    let params = Json::object().set("training", Json::str("window"))
        .set("window_size", Json::int(8)).set("batch_size", Json::int(1))
        .set("min_samples", Json::int(8)).set("train_every_samples", Json::int(8));
    for (forgetting, steps) in [("1e-12", 8), ("0", 1)] {
        let mut plan = learner(params.clone().set("forgetting", Json::str(forgetting)), &sample, &sample);
        for n in 1..=10 {
            plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
        }
        assert_eq!(report(&plan).int_field("numeric_errors").unwrap(), 0);
        assert_eq!(report(&plan).int_field("optimizer_step").unwrap(), steps);
    }
}

#[test]
fn deferred_rff_preserves_initialized_checkpoints_and_rejects_unfunded_dimensions() {
    let sample = binding("sample");
    let params = Json::object().set("rff_features", Json::int(256)).set("seed", Json::int(29));
    let mut current = learner(params.clone(), &sample, &sample);
    let checkpoint = current.snapshot();
    let entry = checkpoint.get("instances").unwrap().as_array().unwrap()[0].clone();
    let component = entry.get("state").unwrap();
    let mut old: Stored = serde_json::from_str(component.str_field("checkpoint").unwrap()).unwrap();
    assert!(old.projection.is_empty());
    assert_eq!(old.rng, 29);

    let mut restarted = learner(params.clone(), &sample, &sample);
    restarted.restore(&checkpoint).unwrap();
    // Older Workers populated these two checkpoint fields at factory creation.
    let mut rng = Rng(old.rng);
    old.projection = Arc::new(Projection::new(&Config::parse(&params, 2).unwrap(), &mut rng).unwrap());
    old.rng = rng.0;
    let component = component.clone().set("checkpoint", Json::str(serde_json::to_string(&old).unwrap()));
    let initialized = checkpoint.set("instances", Json::array(vec![entry.set("state", component)]));
    let mut old_worker = learner(params.clone(), &sample, &sample);
    old_worker.restore(&initialized).unwrap();
    for n in 1..=6 {
        let fact = event(&sample, n, n as i64 * 100);
        let expected = current.update(&fact).unwrap();
        assert_eq!(restarted.update(&fact).unwrap(), expected);
        assert_eq!(old_worker.update(&fact).unwrap(), expected);
        assert_eq!(current.snapshot(), old_worker.snapshot());
    }
    assert!(current.values()["predict"].is_ready());
    restarted.restore(&current.snapshot()).unwrap();
    assert_eq!(current.snapshot(), restarted.snapshot());

    // The selected matrix would need gigabytes. Compilation can estimate and
    // reject it without reserving the matrix or advancing the RNG.
    let giant = learner(params.clone().set("rff_features", Json::int(1_000_000_000)), &sample, &sample);
    assert!(giant.snapshot().canonical_string().len() < 8_192);
    let limits = ComponentLimits { max_state_bytes_per_node: 4_194_304, ..ComponentLimits::default() };
    let error = CompiledPlan::compile(giant.plan(), &builtins::registry().unwrap(), limits).err().unwrap();
    assert!(matches!(error, EconError::LimitExceeded { rule: "component_state_bytes", .. }));
    let overflowing = params.set("rff_features", Json::int(i64::MAX));
    assert!(Config::parse(&overflowing, 2).unwrap().bounds().is_err());
}

#[test]
fn sample_horizon_training_and_adamw_restore() {
    let sample = binding("sample");
    let target = binding("target");
    let params = Json::object()
        .set("optimizer", Json::str("adamw"))
        .set("horizon_events", Json::int(2))
        .set("batch_size", Json::int(2))
        .set("initialization", Json::str("zero"));
    let mut plan = learner(params.clone(), &sample, &target);
    plan.update(&event(&target, 1, 100)).unwrap();
    plan.update(&event(&sample, 1, 101)).unwrap();
    plan.update(&event(&target, 2, 200)).unwrap();
    assert_eq!(report(&plan).int_field("visible_labels").unwrap(), 0);
    plan.update(&event(&sample, 2, 201)).unwrap();
    plan.update(&event(&target, 3, 300)).unwrap();
    assert_eq!(report(&plan).int_field("visible_labels").unwrap(), 1);
    assert_eq!(report(&plan).int_field("model_version").unwrap(), 0);
    plan.update(&event(&sample, 3, 301)).unwrap();
    plan.update(&event(&target, 4, 400)).unwrap();
    plan.update(&event(&sample, 4, 401)).unwrap();
    assert!(
        plan.values()["predict"].is_ready(),
        "{}",
        report(&plan).canonical_string()
    );
    let checkpoint = plan.snapshot();

    let mut restored = learner(params, &sample, &target);
    restored.restore(&checkpoint).unwrap();
    assert_eq!(restored.values(), plan.values());
    restored.update(&event(&target, 4, 400)).unwrap();
    assert_eq!(restored.snapshot(), checkpoint);
    for n in 5..=22 {
        for fact in [
            event(&target, n, n as i64 * 100),
            event(&sample, n, n as i64 * 100 + 1),
        ] {
            assert_eq!(plan.update(&fact).unwrap(), restored.update(&fact).unwrap());
            assert_eq!(plan.snapshot(), restored.snapshot());
        }
    }
    let diagnostics = report(&restored);
    assert_eq!(diagnostics.int_field("visible_labels").unwrap(), 20);
    assert_eq!(diagnostics.int_field("optimizer_step").unwrap(), 10);
    assert_eq!(diagnostics.int_field("min_label_delay_ns").unwrap(), 199);
    assert_eq!(diagnostics.int_field("numeric_errors").unwrap(), 0);
}

#[test]
fn window_rff_restores_pending_job_and_releases_a_complete_version() {
    let sample = binding("sample");
    let params = Json::object()
        .set("training", Json::str("window"))
        .set("optimizer", Json::str("sgd"))
        .set("rff_features", Json::int(16))
        .set("l2", Json::str("0.02"))
        .set("batch_size", Json::int(2))
        .set("min_samples", Json::int(4))
        .set("train_every_samples", Json::int(4))
        .set("window_size", Json::int(12))
        .set("epochs", Json::int(4));
    let mut plan = learner(params.clone(), &sample, &sample);
    for n in 1..=5 {
        plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
    }
    assert_eq!(report(&plan).bool_field("background_pending"), Ok(true));
    assert_eq!(report(&plan).int_field("model_version").unwrap(), 0);
    let checkpoint = plan.snapshot();
    let mut restored = learner(params, &sample, &sample);
    restored.restore(&checkpoint).unwrap();
    for n in 6..=25 {
        let fact = event(&sample, n, n as i64 * 100);
        assert_eq!(plan.update(&fact).unwrap(), restored.update(&fact).unwrap());
        assert_eq!(plan.snapshot(), restored.snapshot());
    }
    assert_eq!(report(&restored).int_field("model_version").unwrap(), 5);
    assert!(restored.values()["predict"].is_ready());
}

#[test]
fn elapsed_horizon_drives_end_to_end_mlp_and_gaps_discard_pending_labels() {
    let sample = binding("sample");
    let layers = Json::array(vec![
        Json::object()
            .set("width", Json::int(6))
            .set("activation", Json::str("tanh")),
        Json::object()
            .set("width", Json::int(4))
            .set("activation", Json::str("tanh")),
    ]);
    let params = Json::object()
        .set("layers", layers)
        .set("label", Json::str("direction"))
        .set("loss", Json::str("bce"))
        .set("output", Json::str("sigmoid"))
        .set("optimizer", Json::str("adamw"))
        .set("batch_size", Json::int(4))
        .set("horizon_ns", Json::int(250))
        .set("train_every_ns", Json::int(400));
    let mut plan = learner(params, &sample, &sample);
    for n in 1..=36 {
        plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
    }
    let diagnostics = report(&plan);
    assert_eq!(diagnostics.int_field("min_label_delay_ns").unwrap(), 300);
    assert_eq!(diagnostics.int_field("max_label_delay_ns").unwrap(), 300);
    assert_eq!(
        diagnostics.int_field("numeric_errors").unwrap(),
        0,
        "{}",
        diagnostics.canonical_string()
    );
    assert_eq!(
        diagnostics.get("last_fit_layers_changed"),
        Some(&Json::array(vec![Json::Bool(true); 3]))
    );
    let labels = diagnostics.int_field("visible_labels").unwrap();

    let mut gap = event(&sample, 37, 3_700);
    gap.continuity.status = QualityStatus::Gap;
    plan.update(&gap).unwrap();
    plan.update(&event(&sample, 38, 3_800)).unwrap();
    assert_eq!(report(&plan).int_field("visible_labels").unwrap(), labels);
    assert_eq!(report(&plan).int_field("quality_resets").unwrap(), 1);
    assert_eq!(report(&plan).int_field("dropped_pending").unwrap(), 3);
    assert!(!plan.values()["predict"].is_ready());
}

#[test]
fn equal_visibility_label_event_does_not_advance_the_event_horizon() {
    let sample = binding("sample");
    let target = binding("target");
    let mut plan = learner(
        Json::object().set("horizon_events", Json::int(2)),
        &sample,
        &target,
    );
    plan.update(&event(&target, 1, 100)).unwrap();
    plan.update(&event(&sample, 1, 200)).unwrap();
    plan.update(&event(&target, 2, 200)).unwrap();
    plan.update(&event(&target, 3, 300)).unwrap();
    assert_eq!(report(&plan).int_field("visible_labels").unwrap(), 0);
    plan.update(&event(&target, 4, 400)).unwrap();
    assert_eq!(report(&plan).int_field("visible_labels").unwrap(), 1);
    assert_eq!(report(&plan).int_field("min_label_delay_ns").unwrap(), 200);
}

#[test]
fn decoupled_candle_frozen_checkpoint_survives_learning_and_restores() {
    let sample = binding("sample");
    for training in ["online", "window"] {
        let params = Json::object().set("training", Json::str(training))
            .set("window_size", Json::int(8)).set("min_samples", Json::int(2))
            .set("train_every_samples", Json::int(2)).set("batch_size", Json::int(2));
        let mut plan = learner(params.clone(), &sample, &sample);
        for n in 1..=8 {
            plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
        }
        assert!(report(&plan).int_field("model_version").unwrap() > 0);
        let expected = plan.snapshot();
        let frozen = plan.freeze_snapshot();
        for n in 9..=12 {
            plan.update(&event(&sample, n, n as i64 * 100)).unwrap();
        }
        let after = plan.snapshot();
        assert_ne!(expected, after);
        let actual = std::thread::spawn(move || {
            let first = frozen.materialize();
            assert_eq!(first, frozen.materialize()); // retry after failed durable write
            first
        }).join().unwrap();
        assert_eq!(actual.canonical_bytes(), expected.canonical_bytes());
        let mut restored = learner(params, &sample, &sample);
        restored.restore(&actual).unwrap();
        assert_eq!(restored.snapshot(), expected);
        for n in 9..=12 {
            restored.update(&event(&sample, n, n as i64 * 100)).unwrap();
        }
        assert_eq!(restored.snapshot(), after);
    }
}

// ---------------------------------------------------------------------------
// R9 Task 04/05 core slice: async background trainer (`online.candle@2`).
// The version 1 tests above stay untouched and continue to pin the old
// deterministic math, `/1`/`/2` bytes and restore rules.
// ---------------------------------------------------------------------------

use super::config::TestFitControl;

fn online_params() -> Json {
    Json::object()
        .set("batch_size", Json::int(2))
        .set("min_samples", Json::int(2))
        .set("train_every_samples", Json::int(2))
        .set("window_size", Json::int(8))
        .set("horizon_events", Json::int(1))
}

fn window_params() -> Json {
    Json::object()
        .set("training", Json::str("window"))
        .set("batch_size", Json::int(2))
        .set("min_samples", Json::int(2))
        .set("train_every_samples", Json::int(2))
        .set("window_size", Json::int(8))
        .set("epochs", Json::int(1))
        .set("horizon_events", Json::int(1))
}

fn async_instance(
    params: Json,
    sample: &SourceBinding,
    target: &SourceBinding,
    version: &str,
) -> ComponentInstance {
    let bind = |port: &str, alias: &str, field: &str| InputBinding {
        port: port.into(),
        source: InputSource::SourceField {
            alias: alias.into(),
            field: field.into(),
        },
    };
    ComponentInstance {
        instance_id: "predict".into(),
        component_id: "online.candle".into(),
        semantic_version: version.into(),
        parameters: params.set("max_source_age_ns", Json::int(4_000)),
        inputs: vec![
            bind("sample", &sample.alias, "close"),
            bind("f1", &sample.alias, "close"),
            bind("label", &target.alias, "close"),
            bind("f2", &target.alias, "volume"),
        ],
    }
}

fn bound_sources(sample: &SourceBinding, target: &SourceBinding) -> BTreeMap<String, SourceBinding> {
    BTreeMap::from([
        (sample.alias.clone(), sample.clone()),
        (target.alias.clone(), target.clone()),
    ])
}

fn next_event(sample: &SourceBinding, n: &mut u64) -> NormalizedMarketEvent {
    *n += 1;
    event(sample, *n, *n as i64 * 100)
}

fn update_component(
    component: &mut Box<dyn CalculationComponent>,
    event: &NormalizedMarketEvent,
) -> ComponentValue {
    let upstream = BTreeMap::new();
    component
        .update(&ComponentInput {
            event,
            upstream: &upstream,
        })
        .unwrap()
}

fn legacy_component(params: Json) -> Box<dyn CalculationComponent> {
    let sample = binding("sample");
    let instance = async_instance(params, &sample, &sample, "1");
    let mut component = Factory.create(&instance).unwrap();
    component.bind_sources(&bound_sources(&sample, &sample));
    component
}

/// Directly drives one `online.candle@2` instance, exactly like `CompiledPlan`
/// does for a single node, so per-instance background-training faults can be
/// attached without any global test hook.
struct AsyncHarness {
    component: Box<dyn CalculationComponent>,
}

impl AsyncHarness {
    fn new(params: Json, deterministic: bool) -> AsyncHarness {
        let sample = binding("sample");
        let instance = async_instance(params, &sample, &sample, "2");
        let mut component = AsyncFactory.create(&instance).unwrap();
        component.bind_sources(&bound_sources(&sample, &sample));
        component.set_deterministic_replay(deterministic);
        AsyncHarness { component }
    }

    fn with_hook(
        params: Json,
        deterministic: bool,
        control: Arc<TestFitControl>,
    ) -> AsyncHarness {
        let sample = binding("sample");
        let instance = async_instance(params, &sample, &sample, "2");
        let mut component = AsyncFactory.create_with_hook(&instance, control).unwrap();
        component.bind_sources(&bound_sources(&sample, &sample));
        component.set_deterministic_replay(deterministic);
        AsyncHarness { component }
    }

    fn update(&mut self, event: &NormalizedMarketEvent) -> ComponentValue {
        update_component(&mut self.component, event)
    }

    fn diagnostics(&self) -> Json {
        self.component.diagnostics().unwrap()
    }

    fn number(&self, key: &str) -> u64 {
        u64::try_from(self.diagnostics().int_field(key).unwrap()).unwrap()
    }

    fn boolean(&self, key: &str) -> bool {
        self.diagnostics().bool_field(key).unwrap()
    }

    fn candidate_id(&self) -> Option<String> {
        self.diagnostics()
            .get("candidate_id")
            .and_then(Json::as_str)
            .map(str::to_owned)
    }

    fn make_durable(&mut self, generation: u64) -> bool {
        let candidate_id = self.candidate_id().expect("prepared candidate identity");
        self.component.managed_learning_mut().unwrap().on_candidate_durable(generation, &candidate_id)
    }

    fn snapshot(&self) -> Json {
        self.component.snapshot()
    }

    fn restore(&mut self, snapshot: &Json) -> Result<()> {
        self.component.restore(snapshot)
    }
}

fn wait_candidate(harness: &mut AsyncHarness, sample: &SourceBinding, n: &mut u64) {
    for _ in 0..300 {
        if harness.boolean("candidate_ready") {
            return;
        }
        harness.update(&next_event(sample, n));
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!(
        "background candidate never became ready: {}",
        harness.diagnostics().canonical_string()
    );
}

fn wait_background_pending(harness: &mut AsyncHarness, sample: &SourceBinding, n: &mut u64) {
    for _ in 0..300 {
        if harness.boolean("background_pending") {
            return;
        }
        harness.update(&next_event(sample, n));
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!(
        "background fit never became pending: {}",
        harness.diagnostics().canonical_string()
    );
}

/// Adopt one fully prepared candidate: observation of the committed generation,
/// then the next ordered boundary.
fn adopt_ready_model(harness: &mut AsyncHarness, sample: &SourceBinding, n: &mut u64) {
    wait_candidate(harness, sample, n);
    let version = harness.number("model_version");
    assert!(
        harness.make_durable(50 + *n),
        "candidate must accept a committed generation"
    );
    harness.update(&next_event(sample, n));
    assert_eq!(
        harness.number("model_version"),
        version + 1,
        "{}",
        harness.diagnostics().canonical_string()
    );
}

fn scoped_adoption(fact: &Json, cursor: u64) -> Json {
    let body = fact.clone()
        .set("scope", Json::str("scope-fixture"))
        .set("manifest_digest", Json::str(Digest::ZERO.hex()))
        .set("adoption_cursor", u64_json(cursor));
    let id = Digest::of_json(&body).hex();
    body.set("adoption_id", Json::str(id))
}

fn bind_latest(harness: &mut AsyncHarness, cursor: u64) -> Json {
    let facts = harness.component.managed_learning_mut().unwrap().take_adoptions();
    let facts = facts.as_array().unwrap();
    assert_eq!(facts.len(), 1);
    let fact = scoped_adoption(&facts[0], cursor);
    harness.component.managed_learning_mut().unwrap().bind_adoption(&fact).unwrap();
    fact
}

fn confirm_latest(harness: &mut AsyncHarness, cursor: u64) {
    let fact = bind_latest(harness, cursor - 1);
    let generation = fact.uint_field::<u64>("payload_generation").unwrap() + 1;
    harness.component.managed_learning_mut().unwrap().confirm_adoption(fact.str_field("adoption_id").unwrap(), cursor, generation).unwrap();
    assert_eq!(harness.number("unconfirmed_adoptions"), 0);
}

#[test]
fn round9_final_async_online_no_adoption_before_durable_and_no_sample_loss() {
    let sample = binding("sample");
    // Version 1 reference: the exact same frozen batch, base model and RNG must
    // produce the identical trained model. Version 2 changes only the scheduling.
    let mut legacy_plan = learner(online_params(), &sample, &sample);
    for n in 1..=3 {
        legacy_plan
            .update(&event(&sample, n, n as i64 * 100))
            .unwrap();
    }
    let legacy_report = report(&legacy_plan);
    assert_eq!(legacy_report.int_field("model_version").unwrap(), 1);
    let legacy_digest = legacy_report.str_field("model_digest").unwrap().to_owned();
    let legacy_step = legacy_report.int_field("optimizer_step").unwrap();

    let mut harness = AsyncHarness::new(online_params(), false);
    let mut n = 0u64;
    for _ in 0..3 {
        harness.update(&next_event(&sample, &mut n));
    }
    wait_candidate(&mut harness, &sample, &mut n);
    let candidate = harness.diagnostics();
    assert_eq!(candidate.int_field("model_version").unwrap(), 0);
    assert_eq!(candidate.int_field("label_rows_trained").unwrap(), 0);
    assert_eq!(candidate.int_field("candidate_samples").unwrap(), 2);
    assert_eq!(
        candidate.str_field("candidate_model_digest").unwrap(),
        legacy_digest,
        "background training must use the exact version 1 math"
    );
    assert_eq!(
        candidate.int_field("optimizer_step").unwrap(),
        0,
        "optimizer step belongs to the published model, not the in-flight candidate"
    );
    let candidate_id = candidate.str_field("candidate_id").unwrap().to_owned();
    assert_eq!(candidate_id.len(), 64);

    // The prepared candidate is not a visible model: no new-semantics decision and
    // no consumed sample before the committed payload generation is observed.
    for _ in 0..2 {
        harness.update(&next_event(&sample, &mut n));
    }
    assert_eq!(harness.number("model_version"), 0);
    assert_eq!(harness.number("label_rows_trained"), 0);
    assert_eq!(harness.number("unconfirmed_adoptions"), 0);
    assert!(!harness.component.managed_learning_mut().unwrap().on_candidate_durable(0, &candidate_id));
    assert!(!harness.component.managed_learning_mut().unwrap().on_candidate_durable(3, "00"));

    assert!(harness.component.managed_learning_mut().unwrap().on_candidate_durable(7, &candidate_id));
    assert_eq!(harness.number("candidate_durable_generation"), 7);
    harness.update(&next_event(&sample, &mut n));
    let adopted = harness.diagnostics();
    assert_eq!(adopted.int_field("model_version").unwrap(), 1);
    assert_eq!(adopted.int_field("label_rows_trained").unwrap(), 2);
    assert_eq!(adopted.int_field("consumed_through").unwrap(), 2);
    assert_eq!(adopted.str_field("model_digest").unwrap(), legacy_digest);
    assert_eq!(adopted.int_field("optimizer_step").unwrap(), legacy_step);
    assert_eq!(adopted.int_field("unconfirmed_adoptions").unwrap(), 1);
    assert!(!adopted.bool_field("candidate_ready").unwrap());
    assert_eq!(adopted.get("adoption").unwrap().int_field("samples_consumed").unwrap(), 2);
    assert_eq!(adopted.get("adoption").unwrap().int_field("consumed_through").unwrap(), 2);

    // Samples are consumed exactly once, at adoption, and never re-consumed by
    // later labels of the live window.
    for _ in 0..3 {
        harness.update(&next_event(&sample, &mut n));
    }
    assert_eq!(harness.number("label_rows_trained"), 2);

    // Adoption facts are handed to the Worker once and stay pending until the
    // numbered durable verification assigns the confirmation cursor D.
    let taken = harness.component.managed_learning_mut().unwrap().take_adoptions();
    assert_eq!(taken.as_array().unwrap().len(), 1);
    assert_eq!(taken.as_array().unwrap()[0].str_field("instance").unwrap(), "predict");
    assert_eq!(
        harness.component.managed_learning_mut().unwrap().take_adoptions().as_array().unwrap().len(),
        0,
        "an adoption fact is sealed once"
    );
    assert_eq!(
        harness.component.managed_learning().unwrap().pending_adoptions().as_array().unwrap().len(),
        1
    );
    let fact = scoped_adoption(&taken.as_array().unwrap()[0], 100);
    let id = fact.str_field("adoption_id").unwrap();
    assert_eq!(fact.int_field("payload_generation").unwrap(), 7);
    harness.component.managed_learning_mut().unwrap().bind_adoption(&fact).unwrap();
    harness.component.managed_learning_mut().unwrap().confirm_adoption(id, 105, 9).unwrap();
    assert_eq!(
        harness.component.managed_learning().unwrap().pending_adoptions().as_array().unwrap().len(),
        0
    );
    harness.component.managed_learning_mut().unwrap().confirm_adoption(id, 110, 12).unwrap();
    harness.component.managed_learning_mut().unwrap().confirm_adoption(id, 101, 8).unwrap();
    harness.component.managed_learning_mut().unwrap().confirm_adoption("other", 500, 20).unwrap();
    let state = harness.component.managed_learning().unwrap().adoption_state().unwrap();
    assert_eq!(state.int_field("consumed_through").unwrap(), 2);
    let adoption = state.get("adoption").unwrap();
    assert_eq!(adoption.int_field("confirmed_input_cursor").unwrap(), 105);
    assert_eq!(adoption.int_field("confirmed_generation").unwrap(), 12);
    assert_eq!(harness.number("stale_confirmations"), 1);
}

#[test]
fn round9_final_async_online_fit_runs_off_strategy_thread() {
    let sample = binding("sample");
    // Fit call 0 publishes the visible model; fit call 1 is blocked for 500 ms.
    let control = Arc::new(TestFitControl::block_then_pass(1, 500));
    let mut harness = AsyncHarness::with_hook(online_params(), false, control);
    let mut n = 0u64;
    adopt_ready_model(&mut harness, &sample, &mut n);
    confirm_latest(&mut harness, 50 + n);
    let version = harness.number("model_version");
    let digest = harness.diagnostics().str_field("model_digest").unwrap().to_owned();
    wait_background_pending(&mut harness, &sample, &mut n);
    assert!(harness.boolean("background_pending"));
    // While the trainer thread is blocked, the strategy thread keeps processing
    // market facts from the last verified model without waiting for the fit.
    let mut max_step = Duration::ZERO;
    for _ in 0..8 {
        let start = Instant::now();
        let value = harness.update(&next_event(&sample, &mut n));
        max_step = max_step.max(start.elapsed());
        assert!(
            value.is_ready(),
            "published model must keep producing ready decisions: {}",
            harness.diagnostics().canonical_string()
        );
        assert_eq!(harness.number("model_version"), version);
    }
    assert!(
        max_step < Duration::from_millis(100),
        "strategy-thread update blocked for {max_step:?} while the trainer was blocked"
    );
    assert!(harness.boolean("background_pending"));
    assert_eq!(harness.diagnostics().str_field("model_digest").unwrap(), digest);
    // After the blocked fit completes, the candidate still waits for the committed
    // payload generation before adoption.
    std::thread::sleep(Duration::from_millis(550));
    wait_candidate(&mut harness, &sample, &mut n);
    assert_eq!(harness.number("model_version"), version);
    assert!(harness.make_durable(60 + n));
    harness.update(&next_event(&sample, &mut n));
    assert_eq!(harness.number("model_version"), version + 1);
    assert!(harness.boolean("candidate_ready") == false);
}

#[test]
fn round9_final_async_online_fit_failure_keeps_model_batch_and_rows() {
    let sample = binding("sample");
    // Fit 0 publishes a model; the next frozen batch fails three bounded retries.
    let control = Arc::new(TestFitControl::fail_between(1, 4));
    let mut harness = AsyncHarness::with_hook(online_params(), false, control);
    let mut n = 0u64;
    adopt_ready_model(&mut harness, &sample, &mut n);
    confirm_latest(&mut harness, 50 + n);
    let version = harness.number("model_version");
    let digest = harness.diagnostics().str_field("model_digest").unwrap().to_owned();
    let trained = harness.number("label_rows_trained");
    for _ in 0..400 {
        harness.update(&next_event(&sample, &mut n));
        if harness.number("fit_failures") == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let failed = harness.diagnostics();
    assert_eq!(failed.int_field("fit_failures").unwrap(), 3);
    assert!(
        failed.get("last_fit_failure").unwrap().as_str().is_some(),
        "every fit failure keeps an explicit failure record"
    );
    assert_eq!(failed.int_field("model_version").unwrap(), version as i64);
    assert_eq!(failed.str_field("model_digest").unwrap(), digest);
    assert_eq!(failed.int_field("label_rows_trained").unwrap(), trained as i64);
    assert_eq!(failed.int_field("unconfirmed_adoptions").unwrap(), 0);
    assert!(!failed.bool_field("candidate_ready").unwrap());
    assert!(failed.int_field("candidate_discards").unwrap() == 0);
    // The last verified model keeps deciding; the failed batch is not consumed.
    let value = harness.update(&next_event(&sample, &mut n));
    assert!(value.is_ready());
    assert_eq!(harness.number("label_rows_trained"), trained);
    // A later batch can train normally once new samples are visible (bounded retry).
    adopt_ready_model(&mut harness, &sample, &mut n);
    assert_eq!(harness.number("model_version"), version + 1);
}

#[test]
fn round9_final_async_online_exhausted_batch_stays_failed_after_restore() {
    let sample = binding("sample");
    let params = online_params();
    let control = Arc::new(TestFitControl::fail_first(MAX_FIT_ATTEMPTS));
    let mut harness = AsyncHarness::with_hook(params.clone(), true, control);
    let mut n = 0;
    for _ in 0..8 {
        harness.update(&next_event(&sample, &mut n));
        if harness.number("fit_failures") == MAX_FIT_ATTEMPTS {
            break;
        }
    }
    assert_eq!(harness.number("fit_failures"), MAX_FIT_ATTEMPTS);
    assert!(!harness.boolean("background_pending"));
    assert_eq!(harness.number("label_rows_trained"), 0);
    let snapshot = harness.snapshot();
    let mut restored = AsyncHarness::new(params, true);
    restored.restore(&snapshot).unwrap();
    assert_eq!(restored.snapshot(), snapshot);

    // Appending rows behind the same frozen prefix must not reset its attempts.
    let labels = restored.number("visible_labels");
    assert!(labels < 8);
    for _ in labels..8 {
        restored.update(&next_event(&sample, &mut n));
        assert!(!restored.boolean("background_pending"));
        assert_eq!(restored.number("model_version"), 0);
    }
    assert_eq!(restored.number("visible_labels"), 8);

    // Eviction changes the prefix and allows a new batch to train.
    restored.update(&next_event(&sample, &mut n));
    assert!(restored.boolean("background_pending"));
    restored.update(&next_event(&sample, &mut n));
    assert_eq!(restored.number("model_version"), 1);
    assert_eq!(restored.number("label_rows_trained"), 2);
    assert_eq!(restored.number("fit_failures"), MAX_FIT_ATTEMPTS);
}

#[test]
fn round9_final_async_online_adoption_overflow_preserves_unconsumed_rows() {
    let sample = binding("sample");
    let instance = async_instance(online_params(), &sample, &sample, "2");
    let mut learner = Learner::instantiate(&instance, true).unwrap();
    learner.bind_sources(&bound_sources(&sample, &sample));
    learner.set_deterministic_replay(true);
    let mut n = 0;
    let upstream = BTreeMap::new();
    for _ in 0..3 {
        learner
            .update(&ComponentInput {
                event: &next_event(&sample, &mut n),
                upstream: &upstream,
            })
            .unwrap();
    }
    learner.observe_background_fit().unwrap();
    learner.state.trained_labels = u64::MAX;
    let snapshot = learner.snapshot();
    let error = learner.adopt_if_ready().unwrap_err();
    assert!(error.to_string().contains("training label counter overflow"));
    assert_eq!(learner.snapshot(), snapshot);
    assert!(learner.candidate_prepared.is_some());
}

#[test]
fn round9_final_async_gap_and_epoch_discard_candidate_not_adopted_model() {
    let sample = binding("sample");
    // Fit 0 publishes a model; fit 1 is blocked while a quality gap advances the
    // continuity epoch.
    let control = Arc::new(TestFitControl::block_then_pass(1, 400));
    let mut harness = AsyncHarness::with_hook(online_params(), false, control);
    let mut n = 0u64;
    adopt_ready_model(&mut harness, &sample, &mut n);
    confirm_latest(&mut harness, 50 + n);
    let version = harness.number("model_version");
    let digest = harness.diagnostics().str_field("model_digest").unwrap().to_owned();
    wait_background_pending(&mut harness, &sample, &mut n);
    let start = Instant::now();
    let mut gap = next_event(&sample, &mut n);
    gap.continuity.status = QualityStatus::Gap;
    harness.update(&gap);
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "gap handling must not wait for the background join"
    );
    assert_eq!(harness.number("quality_resets"), 1);
    // The late trainer result is discarded at the next boundary; the adopted model
    // stays exactly as published.
    std::thread::sleep(Duration::from_millis(450));
    harness.update(&next_event(&sample, &mut n));
    let after = harness.diagnostics();
    assert_eq!(after.int_field("late_results").unwrap(), 1);
    assert!(after.int_field("candidate_discards").unwrap() >= 1);
    assert!(!after.bool_field("candidate_ready").unwrap());
    assert_eq!(after.int_field("model_version").unwrap(), version as i64);
    assert_eq!(after.str_field("model_digest").unwrap(), digest);
    assert_eq!(after.int_field("unconfirmed_adoptions").unwrap(), 0);
}

#[test]
fn round9_final_async_checkpoint_v3_roundtrip_rejects_v2_and_keeps_old_bytes() {
    let sample = binding("sample");
    // Version 1 checkpoint bytes pinned: the async semantic version must never
    // rewrite the legacy `/2` document.
    let mut legacy = legacy_component(online_params());
    let mut n = 0u64;
    for _ in 0..6 {
        update_component(&mut legacy, &next_event(&sample, &mut n));
    }
    let golden = Digest::of_json(&legacy.snapshot()).hex();
    println!("ROUND9_V1_CANDLE_GOLDEN={golden}");
    // The b28ea5a3 pin in 9b387ff has no matching producer document here.
    // Compare with the independently frozen Windows 2.4 cut.
    let fixture = frozen_windows_240();
    assert_eq!(
        golden,
        Digest::of_json(fixture.get("six").unwrap()).hex(),
        "version 1 `/2` checkpoint bytes must stay pinned"
    );

    verify_async_checkpoint_compatibility(&sample, legacy);
}

// The 3bb2401 producer wrote canonical JSON for both complete snapshots.
// Pin those bytes independently of formatting added by the checkout.
fn frozen_windows_240() -> Json {
    let fixture = Json::parse(include_str!("../../../tests/fixtures/candle-240.json")).unwrap();
    assert_eq!(
        Digest::of_json(&fixture).hex(),
        "e2a6ac37a52204bbffcbedfb559f0c8aa8834dbf164db261bccaf51d39c6b4ec",
        "frozen Windows 2.4 producer snapshots changed"
    );
    fixture
}

#[test]
fn candle_240_checkpoint_continues_from_frozen_bytes_and_keeps_schema_guards() {
    let fixture = frozen_windows_240();
    let six = fixture.get("six").unwrap();
    let ten = fixture.get("ten").unwrap();
    let sample = binding("sample");
    let mut n = 0;
    let mut running = legacy_component(online_params());
    for _ in 0..6 {
        update_component(&mut running, &next_event(&sample, &mut n));
    }
    assert_eq!(&running.snapshot(), six);
    let mut restored = legacy_component(online_params());
    restored.restore(six).unwrap();
    assert_eq!(&restored.snapshot(), six);
    for _ in 0..4 {
        let next = next_event(&sample, &mut n);
        assert_eq!(
            update_component(&mut running, &next),
            update_component(&mut restored, &next),
        );
        assert_eq!(running.snapshot(), restored.snapshot());
    }
    assert_eq!(&restored.snapshot(), ten);
    // Reject both real documents and leave both readers unchanged.
    let mut reader = AsyncHarness::new(online_params(), true);
    let fresh = reader.snapshot();
    for document in [six, ten] {
        let error = reader.restore(document).unwrap_err();
        assert!(
            error.to_string().contains("CANDLE_ASYNC_V2_REQUIRES_STATE_V3"),
            "{error}"
        );
        assert_eq!(reader.snapshot(), fresh);
    }
    let error = restored.restore(&fresh).unwrap_err();
    assert!(
        error.to_string().contains("checkpoint schema or component configuration does not match"),
        "{error}"
    );
    assert_eq!(&restored.snapshot(), ten);
}

fn verify_async_checkpoint_compatibility(
    sample: &SourceBinding,
    mut legacy: Box<dyn CalculationComponent>,
) {
    // Deterministic version 2 synchronous boundary: snapshot -> restore -> exact
    // continuation.
    let mut harness = AsyncHarness::new(online_params(), true);
    let mut m = 0u64;
    for _ in 0..4 {
        harness.update(&next_event(sample, &mut m));
    }
    let report = harness.diagnostics();
    assert_eq!(report.int_field("model_version").unwrap(), 1);
    assert_eq!(report.int_field("unconfirmed_adoptions").unwrap(), 0);
    assert_eq!(
        harness.component.managed_learning_mut().unwrap().take_adoptions().as_array().unwrap().len(),
        0,
        "deterministic replay has no durability gate to seal"
    );
    let snapshot = harness.snapshot();
    let mut restored = AsyncHarness::new(online_params(), true);
    restored.restore(&snapshot).unwrap();
    assert_eq!(restored.snapshot(), snapshot);
    for _ in 0..4 {
        let event = next_event(sample, &mut m);
        let a = harness.update(&event);
        let b = restored.update(&event);
        assert_eq!(a, b);
        assert_eq!(harness.snapshot(), restored.snapshot());
    }

    // Explicit compatibility reject: version 2 never migrates a legacy document.
    let legacy_document = snapshot
        .clone()
        .set("schema", Json::str("myrmeon-candle-learning-state/2"));
    let error = restored.restore(&legacy_document).unwrap_err();
    assert!(
        error.to_string().contains("CANDLE_ASYNC_V2_REQUIRES_STATE_V3"),
        "{error}"
    );
    // Version 1 still rejects the version 3 document (same configuration or not).
    let error = legacy.restore(&snapshot).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("checkpoint schema or component configuration does not match"),
        "{error}"
    );
}

#[test]
fn round9_final_async_restore_discards_candidate_and_keeps_unconfirmed_adoption() {
    let sample = binding("sample");
    let mut harness = AsyncHarness::new(online_params(), false);
    let mut n = 0u64;
    // First adoption stays unconfirmed (the numbered confirmation has not arrived).
    wait_candidate(&mut harness, &sample, &mut n);
    assert!(harness.make_durable(3 + n));
    harness.update(&next_event(&sample, &mut n));
    assert_eq!(harness.number("model_version"), 1);
    assert_eq!(harness.number("unconfirmed_adoptions"), 1);
    let fact = bind_latest(&mut harness, 400);
    // A second candidate is prepared while V_c != V_e; it waits for confirmation.
    wait_candidate(&mut harness, &sample, &mut n);
    let snapshot = harness.snapshot();
    let mut restored = AsyncHarness::new(online_params(), false);
    restored.restore(&snapshot).unwrap();
    let report = restored.diagnostics();
    assert_eq!(report.int_field("model_version").unwrap(), 1);
    assert_eq!(report.int_field("unconfirmed_adoptions").unwrap(), 1);
    assert_eq!(restored.component.managed_learning().unwrap().pending_adoptions(), Json::array(vec![fact.clone()]));
    assert!(!restored.component.managed_learning().unwrap().adoption_publication_needed());
    assert!(
        !report.bool_field("candidate_ready").unwrap(),
        "a restored candidate is never re-adopted from a file"
    );
    assert!(report.int_field("candidate_discards").unwrap() >= 1);
    // Tampered candidate payload identity is rejected instead of being adopted.
    let async_text = snapshot.str_field("async").unwrap().to_owned();
    let mut async_state: AsyncState = serde_json::from_str(&async_text).unwrap();
    let candidate = async_state.candidate.as_mut().unwrap();
    let model = candidate.model_state.as_ref().expect("checkpointed candidate model");
    assert_eq!(Learner::digest_model(model), candidate.model_digest);
    Arc::make_mut(&mut candidate.batch)[0].index = 999_999;
    let tampered = snapshot
        .clone()
        .set("async", Json::str(serde_json::to_string(&async_state).unwrap()));
    let error = restored.restore(&tampered).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("async payload identities or model identity are invalid"),
        "{error}"
    );

    let mut async_state: AsyncState = serde_json::from_str(&async_text).unwrap();
    let candidate = async_state.candidate.as_mut().unwrap();
    Arc::make_mut(candidate.model_state.as_mut().unwrap()).optimizer_step += 1;
    let tampered_model = snapshot
        .clone()
        .set("async", Json::str(serde_json::to_string(&async_state).unwrap()));
    assert!(restored.restore(&tampered_model).is_err());

    let instance = async_instance(online_params(), &sample, &sample, "2");
    let learner = Learner::instantiate(&instance, true).unwrap();
    let mut async_state: AsyncState = serde_json::from_str(&async_text).unwrap();
    let candidate = async_state.candidate.as_mut().unwrap();
    candidate.rng = u64::MAX;
    let highest_seed = learner.candidate_digest(candidate);
    candidate.rng -= 1;
    assert_ne!(learner.candidate_digest(candidate), highest_seed);
    let valid_seed = learner.candidate_digest(candidate);
    candidate.prepared_rng = Some(candidate.prepared_rng.unwrap() ^ (1 << 63));
    assert_ne!(learner.candidate_digest(candidate), valid_seed);
    let tampered_rng = snapshot
        .clone()
        .set("async", Json::str(serde_json::to_string(&async_state).unwrap()));
    assert!(restored.restore(&tampered_rng).is_err());

    let mut async_state: AsyncState = serde_json::from_str(&async_text).unwrap();
    async_state.candidate.as_mut().unwrap().model_state = None;
    let incomplete = snapshot
        .clone()
        .set("async", Json::str(serde_json::to_string(&async_state).unwrap()));
    assert!(restored.restore(&incomplete).is_err());

    // Older /3 checkpoints did not serialize a trained candidate model or the
    // final trainer RNG. Restore accepts that historical shape, then discards it.
    let candidate = async_state.candidate.as_mut().unwrap();
    candidate.prepared_rng = None;
    candidate.candidate_id = learner.candidate_digest(candidate);
    let older_checkpoint = snapshot
        .clone()
        .set("async", Json::str(serde_json::to_string(&async_state).unwrap()));
    restored.restore(&older_checkpoint).unwrap();
    assert!(!restored.boolean("candidate_ready"));
    // The executed trade path is still gated: confirmation clears pending state.
    restored.component.managed_learning_mut().unwrap().confirm_adoption("other", 404, 43).unwrap();
    assert_eq!(restored.number("unconfirmed_adoptions"), 1);
    assert_eq!(restored.number("stale_confirmations"), 1);
    let id = fact.str_field("adoption_id").unwrap();
    let generation = fact.uint_field::<u64>("payload_generation").unwrap() + 1;
    restored.component.managed_learning_mut().unwrap().confirm_adoption(id, 405, generation).unwrap();
    assert!(restored.component.managed_learning().unwrap().adoption_blocks(405));
    assert!(!restored.component.managed_learning().unwrap().adoption_blocks(406));
    assert_eq!(restored.number("unconfirmed_adoptions"), 0);
    let confirmed = restored.snapshot();
    restored.restore(&confirmed).unwrap();
    assert!(restored.component.managed_learning().unwrap().adoption_blocks(405));
    assert!(!restored.component.managed_learning().unwrap().adoption_blocks(406));

    // Deserializing a different immutable scope would invalidate the fact hash.
    let mut tampered_state: AsyncState = serde_json::from_str(confirmed.str_field("async").unwrap()).unwrap();
    tampered_state.adoption.as_mut().unwrap().scope.as_mut().unwrap().scope = "other".into();
    let tampered = confirmed.set("async", Json::str(serde_json::to_string(&tampered_state).unwrap()));
    assert!(restored.restore(&tampered).is_err());
}

#[test]
fn round9_final_async_second_candidate_waits_for_confirmation() {
    let sample = binding("sample");
    let mut harness = AsyncHarness::new(online_params(), false);
    let mut n = 0u64;
    adopt_ready_model(&mut harness, &sample, &mut n);
    assert_eq!(harness.number("unconfirmed_adoptions"), 1);
    let first_version = harness.number("model_version");
    let first_fact = bind_latest(&mut harness, 200);
    wait_candidate(&mut harness, &sample, &mut n);
    let candidate_id = harness.candidate_id().unwrap();
    assert!(harness.component.managed_learning_mut().unwrap().on_candidate_durable(30, &candidate_id));
    // One unconfirmed adoption per instance: the prepared candidate must wait.
    harness.update(&next_event(&sample, &mut n));
    assert_eq!(harness.number("model_version"), first_version);
    assert!(harness.boolean("candidate_ready"));
    assert_eq!(harness.number("unconfirmed_adoptions"), 1);
    // D arrives: V_c == V_e, the waiting candidate is adopted.
    let generation = first_fact.uint_field::<u64>("payload_generation").unwrap() + 1;
    harness.component.managed_learning_mut().unwrap().confirm_adoption(first_fact.str_field("adoption_id").unwrap(), 205, generation).unwrap();
    harness.update(&next_event(&sample, &mut n));
    assert_eq!(harness.number("model_version"), first_version + 1);
    assert_eq!(harness.number("unconfirmed_adoptions"), 1);
    assert!(!harness.boolean("candidate_ready"));
}

#[test]
fn round9_final_managed_window_preserves_boundaries_and_requires_confirmed_adoption() {
    let sample = binding("sample");
    let opt_in = |params: Json| params.set("deterministic_worker_recovery", Json::Bool(true));
    let mut legacy_window = legacy_component(opt_in(window_params()));
    let mut legacy_online = legacy_component(opt_in(online_params()));
    let mut unpinned_window = legacy_component(window_params());
    for learner in [&mut legacy_window, &mut legacy_online, &mut unpinned_window] {
        learner.managed_learning_mut().unwrap().enable_managed_adoption_training(false);
    }
    let deterministic = |component: &dyn CalculationComponent| {
        component.diagnostics().unwrap().bool_field("deterministic_replay").unwrap()
    };
    assert!(deterministic(legacy_window.as_ref()));
    assert!(!deterministic(legacy_online.as_ref()));
    assert!(!deterministic(unpinned_window.as_ref()));

    let mut window = AsyncHarness::new(opt_in(window_params()), false);
    window.component.managed_learning_mut().unwrap().enable_managed_adoption_training(false);
    assert!(!deterministic(window.component.as_ref()));
    let mut n = 0;
    for _ in 0..4 {
        window.update(&next_event(&sample, &mut n));
    }
    assert!(window.component.managed_learning_mut().unwrap().take_candidate_checkpoint_request());
    assert_eq!(window.number("model_version"), 0);
    assert!(!window.component.managed_learning().unwrap().adoption_blocks(99));
    assert!(window.make_durable(17));
    assert_eq!(window.number("model_version"), 0);
    window.update(&next_event(&sample, &mut n));
    assert_eq!(window.number("model_version"), 1);
    let fact = bind_latest(&mut window, 100);
    assert_eq!(fact.int_field("core_boundary").unwrap(), 5);
    assert_eq!(fact.int_field("payload_generation").unwrap(), 17);
    assert!(fact.str_field("rng").unwrap().parse::<u64>().is_ok());
    for cursor in 100..=104 {
        assert!(window.component.managed_learning().unwrap().adoption_blocks(cursor));
    }
    window.component.managed_learning_mut().unwrap().confirm_adoption(fact.str_field("adoption_id").unwrap(), 105, 18).unwrap();
    assert!(window.component.managed_learning().unwrap().adoption_blocks(105));
    assert!(!window.component.managed_learning().unwrap().adoption_blocks(106));
}

#[test]
fn round9_final_window_adoption_fact_at_poll_boundary() {
    let sample = binding("sample");
    let mut first = AsyncHarness::new(window_params(), true);
    let mut second = AsyncHarness::new(window_params(), true);
    let mut n = 0u64;
    let mut adoption = None;
    for _ in 0..10 {
        let event = next_event(&sample, &mut n);
        let a = first.update(&event);
        let b = second.update(&event);
        assert_eq!(a, b);
        if adoption.is_none() && first.number("adoptions") == 1 {
            let report = first.diagnostics();
            assert_eq!(report.int_field("unconfirmed_adoptions").unwrap(), 0);
            assert_eq!(report.int_field("dropped_rows").unwrap(), 0);
            adoption = report.get("adoption").cloned();
        }
    }
    let adoption = adoption.expect("window adoption fact");
    // The deterministic poll boundary is recorded and reproducible under a join.
    assert_eq!(adoption.int_field("core_boundary").unwrap(), 4);
    assert_eq!(adoption.int_field("version").unwrap(), 1);
    assert_eq!(adoption.str_field("candidate_id").unwrap().len(), 64);
    assert_eq!(
        first.snapshot(),
        second.snapshot(),
        "identical ordered inputs reproduce the same adoption boundary and state"
    );
    assert_eq!(
        first.diagnostics().get("adoption"),
        second.diagnostics().get("adoption")
    );
    assert_eq!(
        first.component.managed_learning_mut().unwrap().take_adoptions().as_array().unwrap().len(),
        0,
        "offline/deterministic adoption is implicitly confirmed"
    );
}

#[test]
fn round9_final_async_factory_registered_for_manifest() {
    let registry = builtins::registry().unwrap();
    assert!(registry.contains("online.candle", "1"));
    assert!(registry.contains("online.candle", "2"));
    let legacy = registry.describe("online.candle", "1").unwrap();
    assert_eq!(legacy.state_schema_version, SCHEMA);
    let current = registry.describe("online.candle", "2").unwrap();
    assert_eq!(current.semantic_version, "2");
    assert_eq!(current.state_schema_version, ASYNC_SCHEMA);
    assert!(current.restore_policy.starts_with("EXACT"));
    assert_ne!(legacy.implementation_digest, current.implementation_digest);
    // A manifest entry referencing the new semantic version resolves through the
    // static registry and compiles into the same instance shape.
    let sample = binding("sample");
    let plan = CalculationPlan {
        plan_id: "round9-async-manifest".into(),
        artifact_digest: Digest::ZERO,
        instances: vec![async_instance(online_params(), &sample, &sample, "2")],
        edges: vec![],
        max_nodes: 2,
        max_depth: 2,
    };
    let compiled = CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
    assert_eq!(compiled.instance_unit("predict"), Some(ComponentUnit::Ratio));
}

#[test]
fn round9_final_async_state_budget_accounts_for_candidate() {
    let config = Config::parse(&online_params(), 2).unwrap();
    let (sync_bytes, _) = config.bounds().unwrap();
    let (async_bytes, _) = config.bounds_async().unwrap();
    assert!(
        async_bytes > sync_bytes,
        "async payload budget must account for the candidate model and frozen batch"
    );
    // A shape whose synchronous estimate still fits the signed resource counters
    // but whose candidate payload does not raises the explicit async budget code.
    let huge = Json::object().set(
        "layers",
        Json::array(vec![Json::object().set("width", Json::int(20_000_000_000_000_000))]),
    );
    let config = Config::parse(&huge, 1).unwrap();
    assert!(config.bounds().is_ok());
    let error = config.bounds_async().unwrap_err().to_string();
    assert!(error.contains("ASYNC_ADOPTION_STATE_BUDGET"), "{error}");
}

#[test]
fn round9_final_async_component_plan_adoption_hooks() {
    let sample = binding("sample");
    let plan = CalculationPlan {
        plan_id: "round9-async-hooks".into(),
        artifact_digest: Digest::ZERO,
        instances: vec![async_instance(online_params(), &sample, &sample, "2")],
        edges: vec![],
        max_nodes: 2,
        max_depth: 2,
    };
    let mut registry = ComponentRegistry::new();
    registry.register(Box::new(AsyncFactory)).unwrap();
    let mut compiled =
        CompiledPlan::compile(&plan, &registry, ComponentLimits::default()).unwrap();
    compiled.bind_sources(&bound_sources(&sample, &sample));
    compiled.set_deterministic_replay(false);
    let mut n = 0u64;
    for _ in 0..200 {
        if !compiled.candidate_identities().as_array().unwrap().is_empty() {
            break;
        }
        compiled.update(&next_event(&sample, &mut n)).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let identities = compiled.candidate_identities();
    assert_eq!(identities.as_array().unwrap().len(), 1);
    let candidate = &identities.as_array().unwrap()[0];
    assert_eq!(candidate.str_field("instance").unwrap(), "predict");
    let candidate_id = candidate.str_field("candidate_id").unwrap().to_owned();
    assert!(compiled.take_candidate_checkpoint_request());
    assert!(!compiled.take_candidate_checkpoint_request());
    assert!(!compiled.on_candidate_durable("unrelated", 11, &candidate_id));
    assert!(!compiled.on_candidate_durable("predict", 0, &candidate_id));
    assert!(!compiled.on_candidate_durable("predict", 11, &Digest::ZERO.hex()));
    compiled.update(&next_event(&sample, &mut n)).unwrap();
    assert!(!compiled.adoption_publication_needed());
    assert!(!compiled.adoption_blocks(100));
    assert!(compiled.on_candidate_durable("predict", 11, &candidate_id));
    assert!(compiled.on_candidate_durable("predict", 12, &candidate_id));
    assert!(!compiled.adoption_publication_needed());
    compiled.update(&next_event(&sample, &mut n)).unwrap();
    assert_eq!(compiled.candidate_identities().as_array().unwrap().len(), 0);
    assert!(compiled.adoption_publication_needed());
    assert!(compiled.adoption_blocks(100));
    let adoptions = compiled.take_adoptions();
    assert_eq!(adoptions.as_array().unwrap().len(), 1);
    let raw = &adoptions.as_array().unwrap()[0];
    assert_eq!(raw.str_field("instance").unwrap(), "predict");
    assert_eq!(raw.int_field("payload_generation").unwrap(), 11);
    assert!(!compiled.adoption_publication_needed());
    let fact = scoped_adoption(raw, 100);
    let id = fact.str_field("adoption_id").unwrap();
    compiled.confirm_adoption("predict", id, 105, 12).unwrap();
    assert!(compiled.adoption_blocks(105));
    let wrong_model = scoped_adoption(&raw.clone().set("model_digest", Json::str(Digest::ZERO.hex())), 100);
    assert!(compiled.bind_adoption("predict", &wrong_model).is_err());
    compiled.bind_adoption("predict", &fact).unwrap();
    compiled.bind_adoption("predict", &fact).unwrap();
    assert!(compiled.bind_adoption("predict", &scoped_adoption(raw, 101)).is_err());
    assert_eq!(compiled.pending_adoptions(), Json::array(vec![fact.clone()]));
    compiled.confirm_adoption("predict", id, 100, 12).unwrap();
    compiled.confirm_adoption("predict", id, 105, 11).unwrap();
    assert!(compiled.adoption_blocks(105));
    compiled.confirm_adoption("predict", id, 105, 12).unwrap();
    compiled.confirm_adoption("predict", id, 105, 12).unwrap();
    compiled.confirm_adoption("predict", id, 108, 13).unwrap();
    assert_eq!(compiled.pending_adoptions().as_array().unwrap().len(), 0);
    for gated in 100..=105 {
        assert!(compiled.adoption_blocks(gated));
    }
    assert!(!compiled.adoption_blocks(106));
    let state = compiled.adoption_state();
    let state = state.get("predict").unwrap();
    assert_eq!(state.int_field("consumed_through").unwrap(), 2);
    let adoption = state.get("adoption").unwrap();
    assert_eq!(adoption.get("scoped_fact"), Some(&fact));
    assert_eq!(adoption.int_field("confirmed_generation").unwrap(), 13);
    assert_eq!(
        adoption.int_field("confirmed_input_cursor").unwrap(),
        105
    );
}

#[path = "s08_tests.rs"]
mod window_refit;

#[path = "s09_tests.rs"]
mod gap_checkpoint;
