use super::*;
use std::sync::atomic::Ordering;

fn resume(image: &Json, phase: &str) -> AsyncHarness {
    let mut resumed = AsyncHarness::new(online_params(), false);
    resumed
        .restore(image)
        .unwrap_or_else(|error| panic!("{phase}: {error}"));
    assert_eq!(resumed.snapshot(), *image, "{phase}");
    resumed
}

fn async_image(image: &Json) -> AsyncState {
    serde_json::from_str(image.str_field("async").unwrap()).unwrap()
}

fn reject_job(image: &Json, job: AsyncJob) {
    let mut state = async_image(image);
    state.job = Some(Arc::new(job));
    let altered = image
        .clone()
        .set("async", Json::str(serde_json::to_string(&state).unwrap()));
    assert!(AsyncHarness::new(online_params(), false)
        .restore(&altered)
        .is_err());
}

// A fresh process has no dangling trainer to reap. Its late-result counters
// may differ, but all stored learner data, adoption facts and decisions agree.
fn assert_same_learning(live: &AsyncHarness, resumed: &AsyncHarness) {
    assert_eq!(
        live.snapshot().get("checkpoint"),
        resumed.snapshot().get("checkpoint")
    );
    assert_eq!(
        live.component.managed_learning().unwrap().adoption_state(),
        resumed
            .component
            .managed_learning()
            .unwrap()
            .adoption_state()
    );
    assert_eq!(
        live.component.decision_state(),
        resumed.component.decision_state()
    );
}

#[test]
fn s09_gap_checkpoint_during_second_fit_restores_before_poll_and_after_cleanup() {
    let sample = binding("sample");
    let control = Arc::new(TestFitControl::hold_second());
    let mut live = AsyncHarness::with_hook(online_params(), false, control.clone());
    let mut n = 0;
    adopt_ready_model(&mut live, &sample, &mut n);
    let cursor = 50 + n;
    confirm_latest(&mut live, cursor);
    wait_background_pending(&mut live, &sample, &mut n);
    let deadline = Instant::now() + Duration::from_secs(5);
    while control.calls.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "second fit never started");
        std::thread::sleep(Duration::from_millis(1));
    }

    let before = live.snapshot();
    let frozen_before = live.component.freeze_snapshot();
    let mut gap = next_event(&sample, &mut n);
    gap.continuity.status = QualityStatus::Gap;
    let gap_value = live.update(&gap);
    let immediate = live.snapshot();
    let frozen_gap = live.component.freeze_snapshot();
    control.release();
    assert!(
        Instant::now() < deadline,
        "gap waited for the fit barrier timeout"
    );
    assert!(!gap_value.is_ready());
    assert_eq!(live.number("quality_resets"), 1);
    assert_eq!(live.number("late_results"), 0);
    assert_eq!(frozen_before.materialize(), before);
    assert_eq!(frozen_gap.materialize(), immediate);

    let mut pre = resume(&before, "before gap");
    let mut post = resume(&immediate, "immediately after gap, before any poll");
    assert_eq!(pre.update(&gap), gap_value);
    assert_same_learning(&live, &pre);
    assert_same_learning(&live, &post);
    assert!(async_image(&immediate).job.is_none());
    assert!(async_image(&pre.snapshot()).job.is_none());

    let job = async_image(&before).job.unwrap();
    assert_eq!(job.base_version, 1);
    assert!(!job.base_model_digest.is_empty());
    reject_job(
        &before,
        AsyncJob {
            base_model_digest: Digest::ZERO.hex(),
            ..(*job).clone()
        },
    );
    reject_job(
        &before,
        AsyncJob {
            batch_digest: Digest::ZERO.hex(),
            ..(*job).clone()
        },
    );
    reject_job(
        &before,
        AsyncJob {
            rng: job.rng ^ 1,
            ..(*job).clone()
        },
    );
    reject_job(
        &before,
        AsyncJob {
            base_version: job.base_version + 1,
            ..(*job).clone()
        },
    );
    // A stale epoch must fail even when the effective base digest now matches.
    reject_job(
        &immediate,
        AsyncJob {
            base_model_digest: String::new(),
            ..(*job).clone()
        },
    );

    // Join only after release. A common replay boundary fixes the exact tick
    // for cleanup and for the next useful adoption, independent of CPU speed.
    let first = next_event(&sample, &mut n);
    live.component.set_deterministic_replay(true);
    let value = live.update(&first);
    assert!(!value.is_ready());
    assert_eq!(live.number("late_results"), 1);
    assert!(!live.boolean("candidate_ready"));
    assert!(!live.boolean("background_pending"));
    let clean = live.component.freeze_snapshot().materialize();
    assert_eq!(clean, live.snapshot());
    let mut after = resume(&clean, "after cleanup");
    after.component.set_deterministic_replay(true);
    for branch in [&mut pre, &mut post] {
        branch.component.set_deterministic_replay(true);
        assert_eq!(branch.update(&first), value);
        assert_same_learning(&live, branch);
    }
    let adopted = async_image(&before).adoption.unwrap().to_json();
    for branch in [&live, &pre, &post, &after] {
        assert_eq!(branch.number("model_version"), 1);
        assert_eq!(branch.diagnostics().get("adoption"), Some(&adopted));
        assert!(branch
            .component
            .managed_learning()
            .unwrap()
            .adoption_blocks(cursor));
        assert!(!branch
            .component
            .managed_learning()
            .unwrap()
            .adoption_blocks(cursor + 1));
    }

    // Horizon one, two labels, then a poll. Only new-epoch rows can train v2.
    for _ in 0..3 {
        let event = next_event(&sample, &mut n);
        let value = live.update(&event);
        for branch in [&mut pre, &mut post, &mut after] {
            assert_eq!(branch.update(&event), value);
            assert_same_learning(&live, branch);
        }
        assert_eq!(value.is_ready(), live.number("model_version") == 2);
    }
    assert_eq!(live.number("model_version"), 2);
    assert_eq!(live.number("late_results"), 1);
    assert_eq!(control.calls.load(Ordering::SeqCst), 3);
}

/// Check the non-deterministic legacy poll before the stale trainer returns.
#[test]
fn s09_legacy_window_keeps_polling_while_revoked_fit_is_still_held() {
    let sample = binding("sample");
    let control = Arc::new(TestFitControl::hold_second());
    let mut live = AsyncHarness::with_hook(window_params(), false, control.clone());
    let mut n = 0;
    adopt_ready_model(&mut live, &sample, &mut n);
    confirm_latest(&mut live, 50 + n);
    wait_background_pending(&mut live, &sample, &mut n);
    let deadline = Instant::now() + Duration::from_secs(5);
    while control.calls.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut gap = next_event(&sample, &mut n);
    gap.continuity.status = QualityStatus::Gap;
    assert!(!live.update(&gap).is_ready());
    // Enough clean rows for a replacement. The old thread must neither
    // block these polls nor permit a second training thread to start.
    for _ in 0..3 {
        assert!(!live.update(&next_event(&sample, &mut n)).is_ready());
        assert!(async_image(&live.snapshot()).job.is_none());
        assert_eq!(live.number("late_results"), 0);
        assert_eq!(control.calls.load(Ordering::SeqCst), 2);
    }
    control.release();
    assert!(Instant::now() < deadline, "poll waited for the fit barrier");
    live.component.set_deterministic_replay(true);
    live.update(&next_event(&sample, &mut n));
    assert_eq!(live.number("late_results"), 1);
    assert_eq!(live.number("model_version"), 1);
    assert!(!live.boolean("candidate_ready"));
    let job = async_image(&live.snapshot()).job.unwrap();
    assert_eq!(job.base_version, 1);
    assert_eq!(job.epoch, 1);
}
