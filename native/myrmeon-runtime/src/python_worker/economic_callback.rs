//! S03 exercises the actual Python-generated rules, profile driver and both SDKs.
use super::{bind_paper, mc_support as mc, Session, SESSION, TEST_ROOT};
use myrmeon_core::{
    component::ComponentLimits,
    event::Action,
    fixed::Cash,
    ids::Product,
    json::Json,
    market::ChannelKind,
    strategy::{
        ComponentPlanEngine, EconomicInputs, ExecutionScope, Program, StrategyEngine, WorkerState,
    },
    EconError,
};
use std::path::{Path, PathBuf};

struct Profile(PathBuf);

impl Drop for Profile {
    fn drop(&mut self) {
        SESSION.with(|slot| slot.replace(Session::Fresh));
        TEST_ROOT.with(|slot| slot.replace(None));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(language: &str, source: &Path) {
    let root = std::env::temp_dir().join(format!(
        "myrmeon-economic-{}-{}-{language}",
        std::process::id(),
        crate::jsonutil::now_ns()
    ));
    std::fs::create_dir(&root).unwrap();
    let profile = Profile(root);
    let python = std::env::var_os("MYRMEON_TEST_PYTHON").unwrap_or_else(|| "python".into());
    let output = std::process::Command::new(python)
        .args(["-I", "-B"])
        .arg(fixture())
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/research"))
        .arg(&profile.0)
        .arg(language)
        .arg(source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc = Json::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
    let program = Program::from_json(&doc).unwrap();
    TEST_ROOT.with(|slot| slot.replace(Some(profile.0.clone())));

    let book = mc::spot_book(2_000_000_000);
    let plan = mc::plan(vec![], vec![]);
    let mut manifest = mc::component_manifest(
        plan.clone(),
        vec![book.clone()],
        vec![ChannelKind::BookSnapshot],
        Product::Spot,
        vec!["READ_MARKET", "SPOT_IOC"],
    );
    manifest.mode_compat = vec!["BACKTEST".into()];
    let create = |reject: bool| {
        SESSION.with(|slot| slot.replace(Session::Fresh));
        let mut engine = ComponentPlanEngine::new(program.clone()).unwrap();
        if reject {
            engine
                .bind_replay_callback(|_, _, _, _| Err(EconError::Unsupported("callback refused")))
                .unwrap();
        } else {
            bind_paper(&mut engine).unwrap();
        }
        engine
            .set_execution_scope(ExecutionScope {
                venue: book.venue.clone(),
                instrument: book.instrument.clone(),
                product: Product::Spot,
            })
            .unwrap();
        engine
            .install_component_plan(
                &manifest,
                &plan,
                &mc::registry(),
                ComponentLimits::default(),
            )
            .unwrap();
        engine
    };

    // Every book triggers a decision. LAST_PRICE alone is missing on frames 1 and 3.
    // The callback returns all nulls on frame 6 and still commits the new baseline.
    let frames = [
        (None, "0", "0", None),
        (Some("100"), "0", "0", Some(("1", "0"))),
        (None, "1", "0.1", None),
        (Some("102"), "1", "0.1", Some(("0", "1"))),
        (Some("102"), "1", "0.1", Some(("0", "0"))),
        (Some("103"), "2", "0.2", None),
        (Some("102"), "2", "0.2", Some(("0", "0"))),
    ];
    for restart in [false, true] {
        let mut engine = create(false);
        let mut worker = WorkerState::default();
        let mut committed = ("0", "0", "0");
        for (index, (price, position, fees, flags)) in frames.into_iter().enumerate() {
            let sequence = index as u64 + 1;
            let at = sequence as i64 * 1_000_000_000;
            let mut input = mc::input(
                mc::cut(at, "99", "104", price, sequence),
                at,
                vec![mc::book_event(book.clone(), sequence, at, "99", "104")],
                "1000",
                position,
            );
            input.account.position = Cash::parse(position).unwrap().raw();
            input.account.projected_position = Some(input.account.position);
            let economic = serde_json::json!({
                "POSITION_AVG_ENTRY_PRICE": null, "POSITION_COST_BASIS": null,
                "REALIZED_PNL": null, "UNREALIZED_PNL": null, "EXECUTION_SCOPE_EQUITY": null,
                "PENDING_NET_QUANTITY": "0", "PROJECTED_POSITION": position,
                "CASH_RESERVED": "0", "OPEN_ORDER_QUANTITY": "0", "QUOTE_FEES_PAID": fees
            });
            let economic = Json::parse(&economic.to_string()).unwrap();
            input.account.economic = Some(EconomicInputs::decode(&economic).unwrap());
            if restart && sequence == 4 {
                // A failed driver can consume market updates in memory. Retry from
                // the last committed decision, with its untouched SDK baseline.
                let checkpoint = engine.snapshot(&worker);
                // Older gap handling could store nulls for all registers, or
                // just one if an economic input had been unavailable.
                for defect in ["one_null", "all_null", "missing", "unset", "impossible"] {
                    let mut damaged: serde_json::Value =
                        serde_json::from_slice(&checkpoint).unwrap();
                    let values = damaged["adaptive_state"]["values"].as_object_mut().unwrap();
                    match defect {
                        "one_null" => {
                            values.insert("event_fees".into(), serde_json::Value::Null);
                        }
                        "all_null" => {
                            for (name, value) in values {
                                if name.starts_with("event_") {
                                    *value = serde_json::Value::Null;
                                }
                            }
                        }
                        "missing" => {
                            values.remove("event_working");
                        }
                        "unset" => {
                            values.insert("event_initialized".into(), "0".into());
                            values.insert("event_settled".into(), "1".into());
                        }
                        "impossible" => {
                            values.insert("event_initialized".into(), "2".into());
                        }
                        _ => unreachable!(),
                    }
                    let bytes = serde_json::to_vec(&damaged).unwrap();
                    assert!(matches!(create(false).restore(&bytes, 0),
                        Err(EconError::InvalidInput(reason)) if reason.starts_with("CALLBACK_BASELINE_INCOMPLETE:")));
                }
                let mut rejected = create(true);
                let mut attempt = rejected.restore(&checkpoint, 0).unwrap();
                let before = rejected.adaptive_state().unwrap();
                assert!(matches!(
                    rejected.on_event(&mut attempt, &input, &mc::virtual_clock(at)),
                    Err(EconError::Unsupported("callback refused"))
                ));
                let after = rejected.adaptive_state().unwrap();
                assert_eq!(before.get("values"), after.get("values"));
                engine = create(false);
                worker = engine.restore(&checkpoint, 0).unwrap();
            }
            let draft = engine
                .on_event(&mut worker, &input, &mc::virtual_clock(at))
                .unwrap();
            if sequence == 4 {
                assert!(matches!(
                    draft.actions.as_slice(),
                    [Action::PlaceIoc { .. }]
                ));
            } else {
                assert_eq!(draft.actions, vec![Action::NoOrder]);
            }
            if price.is_some() {
                committed = ("1", position, fees);
            }
            let saved = engine.adaptive_state().unwrap();
            let values = saved.get("values").unwrap();
            for (key, expected) in [
                ("ordinary", Some(position)),
                ("event_initialized", Some(committed.0)),
                ("event_settled", Some(committed.1)),
                ("event_fees", Some(committed.2)),
                ("sample", flags.and(price)),
                ("snapshot", flags.map(|v| v.0)),
                ("position_changed", flags.map(|v| v.1)),
                ("fees_changed", flags.map(|v| v.1)),
            ] {
                assert_eq!(
                    values.get(key),
                    Some(&expected.map(Json::str).unwrap_or(Json::Null)),
                    "{language} restart={restart} frame {sequence} {key}"
                );
            }
            if restart && index + 1 < frames.len() {
                let snapshot = engine.snapshot(&worker);
                engine = create(false);
                worker = engine.restore(&snapshot, 0).unwrap();
                assert_eq!(engine.adaptive_state().unwrap(), saved);
            }
        }
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/python_worker/economic_callback.py")
}

#[test]
#[ignore = "requires Python for SDK staging and callbacks"]
fn python_economic_changes_survive_skips_and_restore() {
    run("PYTHON", &fixture());
}

#[test]
#[ignore = "requires Python and the compiled rust-strategy economic_callback example"]
fn rust_economic_changes_survive_skips_and_restore() {
    let binary = std::env::var_os("MYRMEON_TEST_ECONOMIC_CALLBACK").unwrap();
    run("RUST_PROCESS", Path::new(&binary));
}
