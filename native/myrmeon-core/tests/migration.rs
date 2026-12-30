//! Exercise the migration reader on original 2.4.0 bytes and disposable PAPER data.
mod common;

use common::{asset, make_proposal, run_report, spot_core};
use myrmeon_core::core::EconomicCore;
use myrmeon_core::event::VenueReportKind;
use myrmeon_core::ids::{Product, Side};
use myrmeon_core::migration::{
    compare_legacy_copy, Comparison, CopyFrontiers, LegacyPins, Publication, ReadOnlyPath,
};
use myrmeon_core::{Cash, Digest, Json, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

const MANUAL: &str = include_str!("fixtures/manual-ticket-240.json");

fn manual_pins() -> LegacyPins {
    let pin = |s: &str| Digest::parse_hex(s).unwrap();
    LegacyPins {
        opening: pin("582855d9723c68190cd252404ad009771d703938e2a89d886a4b5cf518088373"),
        configuration: pin("8f50fe7cf5b321577fa3300cb6b8ad1378716ca01b225538398e396183f117fc"),
        checkpoint: pin("c10685d1017b3c0351eebc55497ef2506c72eb6258f65bd77210a07f0d883e9d"),
        journal: pin("003e3a83a7add0228d3f2953e6627c803e42656310ff9fab0471e5b5ac394e9a"),
        end_sequence: 5,
        end_event: pin("1658b6f5104a22a1a63688a9f7c7b2d2aaf0c63428bb7976638d1e0e78b769f9"),
        end_state: pin("1b09fa1cfda25655514f3d6d2f868402b8d4522b57e4d61ed8743e2c2c351d4e"),
    }
}

// Synthetic out-of-band observations for a private copy. No Service or Worker is started.
fn observations(drained_through: u64) -> CopyFrontiers {
    CopyFrontiers {
        boundary: Digest::of(b"isolated copy with no producers"),
        drained_through,
        worker: Digest::of(b"test worker prefix"),
        commands: Digest::of(b"test command prefix"),
        authority: Digest::of(b"test approval prefix"),
        external_delivery: Digest::of(b"test delivery prefix"),
        published_checkpoints: Digest::of(b"test checkpoint prefix"),
    }
}

fn inspect(doc: &Json, pins: LegacyPins, frontiers: CopyFrontiers) -> Result<Comparison> {
    compare_legacy_copy(
        pins,
        frontiers,
        doc.get("opening").unwrap(),
        doc.get("events").unwrap(),
        doc.get("waiting_checkpoint").unwrap(),
    )
}

#[test]
fn original_waiting_ticket_matches_all_supported_checkpoint_encodings() {
    let doc = Json::parse(MANUAL).unwrap();
    let waiting = doc.get("waiting_checkpoint").unwrap();
    let core = EconomicCore::from_state_json(waiting).unwrap();
    assert_eq!(core.personal_waiting(), ["fixture-gtc-001"]);
    for checkpoint in [
        waiting.clone(),
        core.recovery_image().unwrap(),
        core.compact_recovery_image().unwrap(),
    ] {
        let pins = LegacyPins {
            checkpoint: Digest::of_json(&checkpoint),
            ..manual_pins()
        };
        let copy = doc.clone().set("waiting_checkpoint", checkpoint);
        let result = inspect(&copy, pins, observations(5)).unwrap();
        let report = result.report();
        let end = EconomicCore::from_recovery_image(report.get("image").unwrap().clone()).unwrap();
        assert_eq!(
            end.personal_request("fixture-gtc-001").as_ref(),
            doc.get("expected_status")
        );
        assert_eq!(end.next_client_ordinal(), 2);
        assert_eq!(end.pending_event_count(), 0);
        assert!(end
            .order_by_client_id("acct.run-1")
            .unwrap()
            .reserved_cash
            .is_positive());
        assert!(EconomicCore::from_recovery_image(report.clone()).is_err());
    }
    assert_eq!(doc.canonical_string(), MANUAL);
}

#[test]
fn paper_fill_and_fee_match_uninterrupted_state_and_identity() {
    let mut f = spot_core();
    f.core
        .allocate(&f.strategy, &asset("USDT"), Cash::parse("500").unwrap())
        .unwrap();
    let opening = f.core.to_state_json();
    let buy = make_proposal(
        &f,
        &f.strategy,
        0,
        Side::Buy,
        "100",
        "2",
        Product::Spot,
        "BTCUSDT",
    );
    let order = f
        .core
        .admit(&buy, &f.logical, &f.mono, None)
        .unwrap()
        .order_refs
        .remove(0);
    let mut rows = f.core.drain_events();
    let checkpoint = f.core.compact_recovery_image().unwrap();
    let before = Json::array(rows.iter().map(|row| row.to_json()).collect());
    let original = LegacyPins {
        opening: Digest::of_json(&opening),
        configuration: Digest::of_json(opening.get("config").unwrap()),
        journal: Digest::of_json(&before),
        checkpoint: Digest::of_json(&checkpoint),
        end_sequence: f.core.seq(),
        end_event: f.core.last_event_id().unwrap(),
        end_state: f.core.semantic_digest(),
    };
    let prior = compare_legacy_copy(
        original,
        observations(original.end_sequence),
        &opening,
        &before,
        &checkpoint,
    )
    .unwrap();
    run_report(
        &mut f,
        &order,
        VenueReportKind::Filled,
        "2",
        "100",
        "0.2",
        "trade-1",
        "BTCUSDT",
        "test-gw",
        1,
    );
    rows.extend(f.core.drain_events());
    let journal = Json::array(rows.iter().map(|row| row.to_json()).collect());
    let pins = LegacyPins {
        opening: Digest::of_json(&opening),
        configuration: Digest::of_json(opening.get("config").unwrap()),
        journal: Digest::of_json(&journal),
        checkpoint: Digest::of_json(&checkpoint),
        end_sequence: f.core.seq(),
        end_event: f.core.last_event_id().unwrap(),
        end_state: f.core.semantic_digest(),
    };
    let result = compare_legacy_copy(
        pins,
        observations(pins.end_sequence),
        &opening,
        &journal,
        &checkpoint,
    )
    .unwrap();
    let repaired = prior.forward_checkpoint(&result, &journal).unwrap();
    assert_eq!(Some(&repaired), result.report().get("image"));
    assert_eq!(Digest::of_json(&before), original.journal);
    assert_eq!(Digest::of_json(&checkpoint), original.checkpoint);
    assert!(result.forward_checkpoint(&prior, &before).is_err());
    assert!(prior.forward_checkpoint(&prior, &before).is_err());
    assert!(prior.forward_checkpoint(&result, &before).is_err());
    let replay = EconomicCore::from_recovery_image(repaired).unwrap();
    assert_eq!(
        replay.ledger().total(&asset("USDT")).unwrap(),
        Cash::parse("9799.8").unwrap()
    );
    assert_eq!(
        replay.ledger().total(&asset("BTC")).unwrap(),
        Cash::parse("4").unwrap()
    );
    assert_eq!(
        replay.recovery_image().unwrap(),
        f.core.recovery_image().unwrap()
    );
}

#[test]
fn changed_inputs_gaps_duplicates_and_unbounded_checkpoints_refuse() {
    let doc = Json::parse(MANUAL).unwrap();
    let pins = manual_pins();
    let alternate = Digest::of(b"unrelated history");
    for changed in [
        LegacyPins {
            opening: alternate,
            ..pins
        },
        LegacyPins {
            configuration: alternate,
            ..pins
        },
        LegacyPins {
            checkpoint: alternate,
            ..pins
        },
        LegacyPins {
            journal: alternate,
            ..pins
        },
        LegacyPins {
            end_event: alternate,
            ..pins
        },
        LegacyPins {
            end_state: alternate,
            ..pins
        },
    ] {
        assert!(inspect(&doc, changed, observations(5)).is_err());
    }
    for drained in [0, 4, 6] {
        assert!(inspect(&doc, pins, observations(drained)).is_err());
    }
    let rows = doc.get("events").unwrap().as_array().unwrap();
    for (index, replacement) in [
        (1, rows[0].clone()),
        (1, rows[2].clone()),
        (1, rows[1].clone().set("unrecognized", Json::Bool(true))),
        (
            1,
            rows[1]
                .clone()
                .set("schema", Json::str("myrmeon-domain-event/1")),
        ),
        (4, rows[4].clone().set("payload", Json::Null)),
        (
            2,
            rows[2].clone().set(
                "logical_time",
                rows[2]
                    .get("logical_time")
                    .unwrap()
                    .clone()
                    .set("timeline", Json::str("foreign")),
            ),
        ),
    ] {
        let mut copy = rows.clone();
        copy[index] = replacement;
        let journal = Json::array(copy);
        let altered = LegacyPins {
            journal: Digest::of_json(&journal),
            ..pins
        };
        assert!(inspect(
            &doc.clone().set("events", journal),
            altered,
            observations(5)
        )
        .is_err());
    }
    let shorter = Json::array(rows[..4].to_vec());
    assert!(inspect(&doc.clone().set("events", shorter), pins, observations(5)).is_err());

    let wrong = spot_core().core.recovery_image().unwrap();
    let unrelated = LegacyPins {
        checkpoint: Digest::of_json(&wrong),
        ..pins
    };
    assert!(inspect(
        &doc.clone().set("waiting_checkpoint", wrong),
        unrelated,
        observations(5)
    )
    .is_err());
    let end = inspect(&doc, pins, observations(5))
        .unwrap()
        .report()
        .get("image")
        .unwrap()
        .clone();
    let short = Json::array(rows[..1].to_vec());
    let beyond = LegacyPins {
        checkpoint: Digest::of_json(&end),
        journal: Digest::of_json(&short),
        end_sequence: 1,
        end_state: Digest::parse_hex(
            doc.get("waiting_checkpoint")
                .unwrap()
                .str_field("digest")
                .unwrap(),
        )
        .unwrap(),
        end_event: Digest::parse_hex(rows[0].str_field("event_id").unwrap()).unwrap(),
        ..pins
    };
    let copy = doc
        .clone()
        .set("events", short)
        .set("waiting_checkpoint", end);
    assert!(inspect(&copy, beyond, observations(1)).is_err());
}

#[test]
fn unchanged_cash_cannot_override_changed_or_unknown_frontiers() {
    let doc = Json::parse(MANUAL).unwrap();
    let read = |f| inspect(&doc, manual_pins(), f);
    let original = read(observations(5)).unwrap();
    for index in 0..6 {
        let mut state = observations(5);
        let fields = |f: &mut CopyFrontiers, n, value| match n {
            0 => f.boundary = value,
            1 => f.worker = value,
            2 => f.commands = value,
            3 => f.authority = value,
            4 => f.external_delivery = value,
            _ => f.published_checkpoints = value,
        };
        fields(&mut state, index, Digest::ZERO);
        assert!(read(state).is_err());
        fields(&mut state, index, Digest::of(b"advanced"));
        let current = read(state).unwrap();
        assert!(original
            .after_interruption(&current, Publication::VerifiedAbsent)
            .is_err());
        assert!(original
            .after_interruption(&current, Publication::Published(original.report()))
            .is_err());
    }
    assert!(original
        .after_interruption(&original, Publication::Unknown)
        .is_err());
    let changed = original.report().clone().set("worker", Json::Null);
    assert!(original
        .after_interruption(&original, Publication::Published(&changed))
        .is_err());
}

fn inspect_copy(dir: &Path) -> Comparison {
    let src = fs::read_to_string(dir.join("original")).unwrap();
    assert_eq!(src, MANUAL);
    inspect(&Json::parse(&src).unwrap(), manual_pins(), observations(5)).unwrap()
}

fn write_new(path: PathBuf, bytes: &[u8]) {
    let mut file = File::create_new(path).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn kill_before_and_after_copy_publication() {
    const CHILD: &str = "MYRMEON_OFFLINE_MIGRATION_TEST_CHILD";
    let root = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    if let Some(name) = std::env::var_os(CHILD) {
        let dir = root.join(name);
        assert_eq!(dir.parent(), Some(root.as_path()));
        let proposal = inspect_copy(&dir);
        write_new(dir.join("draft"), &proposal.report().canonical_bytes());
        if dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-after")
        {
            fs::rename(dir.join("draft"), dir.join("published")).unwrap();
        }
        write_new(dir.join("ready.tmp"), b"ready");
        fs::rename(dir.join("ready.tmp"), dir.join("ready")).unwrap();
        std::thread::sleep(Duration::from_secs(30));
        panic!("parent did not interrupt the copy");
    }
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for cut in ["before", "after"] {
        let name = format!("migration-{}-{unique}-{cut}", std::process::id());
        let dir = root.join(&name);
        fs::create_dir(&dir).unwrap();
        write_new(dir.join("original"), MANUAL.as_bytes());
        let original = inspect_copy(&dir);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kill_before_and_after_copy_publication"])
            .env(CHILD, &name)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !dir.join("ready").is_file() && Instant::now() < deadline {
            assert!(
                child.try_wait().unwrap().is_none(),
                "copy child exited before {cut} cut"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        assert_eq!(fs::read(dir.join("ready")).unwrap(), b"ready");
        let published = dir.join("published");
        let draft = dir.join("draft");
        assert_eq!(published.is_file(), cut == "after");
        assert_eq!(draft.is_file(), cut == "before");
        for _ in 0..2 {
            let fresh = inspect_copy(&dir);
            if cut == "after" {
                let report = Json::parse(&fs::read_to_string(&published).unwrap()).unwrap();
                assert_eq!(
                    original
                        .after_interruption(&fresh, Publication::Published(&report))
                        .unwrap(),
                    ReadOnlyPath::PublishedCopy
                );
            } else {
                assert_eq!(
                    original
                        .after_interruption(&fresh, Publication::VerifiedAbsent)
                        .unwrap(),
                    ReadOnlyPath::Original
                );
            }
        }
        eprintln!("migration {cut} publication: child killed, two read-only comparisons, original unchanged");
        fs::remove_file(if cut == "after" { published } else { draft }).unwrap();
        fs::remove_file(dir.join("ready")).unwrap();
        fs::remove_file(dir.join("original")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
