use super::*;

const CLOSES: [i64; 6] = [1, 2, 3, 4, 8, 6];

fn params() -> Json {
    window_params()
        .set("window_size", Json::int(2))
        .set("backend", Json::str("cpu"))
        .set("label", Json::str("value"))
        .set("standardize", Json::Bool(true))
        .set("initialization", Json::str("zero"))
        .set("optimizer", Json::str("sgd"))
        .set("learning_rate", Json::str("0.5"))
}

fn tick(n: u64, close: i64) -> NormalizedMarketEvent {
    let mut input = event(&binding("sample"), n, n as i64 * 100);
    // Keep the harness's second feature constant to isolate the close coefficient.
    input.payload = MarketPayload::Observation {
        close: Price::from_raw(close * SCALE as i64),
        volume: Some(Qty::from_raw(SCALE as u64)),
    };
    input
}

fn stored(harness: &AsyncHarness) -> Stored {
    serde_json::from_str(harness.snapshot().str_field("checkpoint").unwrap()).unwrap()
}

fn check_window_refits(params: Json, closes: &[i64]) {
    let config = Config::parse(&params, 2).unwrap();
    let mut harness = AsyncHarness::new(params, true);
    let mut rng = config.seed;
    let mut previous_digest = String::new();
    for (i, &close) in closes.iter().enumerate() {
        let output = harness.update(&tick(i as u64 + 1, close));
        if i < 3 || i % 2 == 0 {
            continue;
        }
        // Two one-event-ahead labels freeze at i-1. Construct the reference
        // directly from the input stream, independently of the learner's queue.
        let rows = [i - 3, i - 2].map(|j| Row {
            x: vec![closes[j] as f32, 1.0],
            y: closes[j + 1] as f32,
            index: j as u64 + 1,
        });
        let projection = Projection::default();
        let fit = graph::fit(&config, None, &projection, &rows, rng).unwrap();
        rng = fit.rng;
        let expected = Inference::new(&config, &fit.state, &projection, candle_core::Device::Cpu)
            .unwrap()
            .predict(&[close as f32, 1.0])
            .unwrap();
        let state = stored(&harness);
        let model = state.model.as_deref().unwrap();
        let version = (i as u64 - 1) / 2;
        assert_eq!(state.version, version);
        let actual = serde_json::to_value(model).unwrap();
        if version == 2 {
            assert_eq!(actual["standardization"]["mean"][0], 3.5);
        }
        assert_eq!(model.optimizer_step, config.epochs as u64);
        assert_eq!(state.rng, rng);
        assert_eq!(
            actual,
            serde_json::to_value(&fit.state).unwrap(),
            "scaling, weights and optimizer state at version {version}"
        );
        assert_eq!(
            output.numeric,
            Some((f64::from(expected) * SCALE as f64).round_ties_even() as i128)
        );
        let report = harness.diagnostics();
        let adoption = report.get("adoption").unwrap();
        assert_eq!(
            adoption.uint_field::<u64>("base_version").unwrap(),
            version - 1
        );
        assert_eq!(
            adoption.str_field("base_model_digest").unwrap(),
            previous_digest
        );
        assert_eq!(
            adoption.uint_field::<u64>("consumed_through").unwrap(),
            2 * version
        );
        assert!(adoption.bool_field("confirmed").unwrap());
        previous_digest = state.model_digest;
    }
}

#[test]
fn s08_window_sgd_refits_each_frozen_pair() {
    check_window_refits(params(), &CLOSES);
}

#[test]
fn s08_window_adamw_drops_extremes_and_restarts_moments_with_frozen_rng() {
    let config = params()
        .set("optimizer", Json::str("adamw"))
        .set("initialization", Json::str("xavier_uniform"))
        .set("epochs", Json::int(2));
    check_window_refits(config, &[1, 2, 3, 4, 8, 6, 1024, 4096, 7, 9, 11, 13]);
}

#[test]
fn s08_window_waits_for_durability_and_prior_confirmation_without_refreezing() {
    // Legacy window polling joins on the next tick. Keep the explicit durability
    // gate enabled so the live queue can advance beyond the second frozen pair.
    let mut harness = AsyncHarness::new(params(), false);
    for (i, close) in CLOSES.into_iter().enumerate() {
        harness.update(&tick(i as u64 + 1, close));
        if i == 3 {
            assert_eq!(harness.number("model_version"), 0);
            assert!(harness.make_durable(10));
        }
    }
    let first = bind_latest(&mut harness, 100);
    assert!(harness.make_durable(11));
    harness.update(&tick(7, 9));
    assert_eq!(harness.number("model_version"), 1);
    assert!(harness.boolean("candidate_ready"));
    harness
        .component
        .managed_learning_mut()
        .unwrap()
        .confirm_adoption(first.str_field("adoption_id").unwrap(), 101, 12)
        .unwrap();
    let output = harness.update(&tick(8, 10));
    let second = bind_latest(&mut harness, 102);
    assert_eq!(second.int_field("version").unwrap(), 2);
    assert_eq!(second.int_field("base_version").unwrap(), 1);
    assert_eq!(
        second.str_field("base_model_digest").unwrap(),
        first.str_field("model_digest").unwrap()
    );
    assert_eq!(second.int_field("payload_generation").unwrap(), 11);
    assert_eq!(second.int_field("consumed_through").unwrap(), 4);
    assert_eq!(second.int_field("optimizer_step").unwrap(), 1);
    // For x=[3,4], y=[4,8], one zero-initialized MSE step gives w=2 and b=6.
    let model = serde_json::to_value(stored(&harness).model.unwrap()).unwrap();
    assert_eq!(model["standardization"]["mean"][0], 3.5);
    assert_eq!(model["standardization"]["inverse_deviation"][0], 2.0);
    assert_eq!(model["params"][0]["values"][0], 2.0);
    assert_eq!(model["params"][1]["values"][0], 6.0);
    assert_eq!(output.numeric, Some(32 * SCALE));
}

#[test]
fn s08_online_sgd_keeps_scaling_weights_and_optimizer_step() {
    let mut harness = AsyncHarness::new(params().set("training", Json::str("online")), true);
    let mut prediction = None;
    for (i, close) in CLOSES.into_iter().enumerate() {
        prediction = harness.update(&tick(i as u64 + 1, close)).numeric;
    }
    let model = serde_json::to_value(stored(&harness).model.unwrap()).unwrap();
    assert_eq!(harness.number("model_version"), 2);
    assert_eq!(harness.number("optimizer_step"), 2);
    assert_eq!(model["standardization"]["mean"][0], 1.5);
    // The first model predicts [4,5] at [3,4]. Residuals [0,-3] on
    // standardized inputs [3,5] move (w,b) from (0.5,2.5) to (8,4).
    assert_eq!(model["params"][0]["values"][0], 8.0);
    assert_eq!(model["params"][1]["values"][0], 4.0);
    assert_eq!(prediction, Some(76 * SCALE));
}

/// Restored Xavier windows must use the same frozen seed and rows.
#[test]
fn s08_second_xavier_window_resumes_from_the_exact_frozen_job() {
    let config = params()
        .set("optimizer", Json::str("adamw"))
        .set("initialization", Json::str("xavier_uniform"))
        .set("epochs", Json::int(2));
    let mut live = AsyncHarness::new(config.clone(), true);
    for (i, close) in CLOSES[..5].iter().enumerate() {
        live.update(&tick(i as u64 + 1, *close));
    }
    let frozen = live.component.freeze_snapshot().materialize();
    let state: AsyncState = serde_json::from_str(frozen.str_field("async").unwrap()).unwrap();
    let job = state.job.unwrap();
    assert_eq!(job.base_version, 1);
    assert_eq!(job.rng, stored(&live).rng);
    let mut cold = AsyncHarness::new(config, true);
    cold.restore(&frozen).unwrap();
    assert_eq!(cold.snapshot(), frozen);
    let event = tick(6, CLOSES[5]);
    let expected = live.update(&event);
    assert!(expected.is_ready());
    assert_eq!(cold.update(&event), expected);
    assert_eq!(cold.number("model_version"), 2);
    assert_ne!(stored(&cold).rng, job.rng);
    assert_eq!(
        cold.snapshot().get("checkpoint"),
        live.snapshot().get("checkpoint")
    );
    let adoption = cold.diagnostics().get("adoption").unwrap().clone();
    assert!(adoption.str_field("candidate_id").is_ok());
    assert_eq!(Some(&adoption), live.diagnostics().get("adoption"));
}
