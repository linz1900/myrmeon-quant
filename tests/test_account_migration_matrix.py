"""Opt-in, offline T18/T27 cross-build SPOT replay using two real economic cores.

Run python -B tests/test_account_migration_matrix.py --old <trusted baseline root>
--scratch <empty directory>. Use git archive of native/ at 48c2f220 for the old
tree. Builds and artifacts stay under scratch. No account/service discovery,
database, credentials, installation, or exchange. This exercises the kernel's
serialized state and event API, not an operational service downgrade.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

CASES = ("unused", "refused", "authorized", "allocated", "active", "inflight", "revoked", "loss")
NEW_CASES = ("desk", "flat", "recovered", "inventory", "protected")
ROOT = Path(__file__).resolve().parents[1]

# Compile alongside the upstream integration-test helpers in an isolated crate.
# No modifications to either source tree, mocks of the kernel, or re-encoding
# old commands with the new writer.
COMMON = r"""
use myrmeon_core::event::DomainEvent;
use std::{fs, path::PathBuf};

fn artifact(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("MATRIX_DIR").unwrap()).join(name)
}

fn emit(case: &str, f: &mut Fixture, initial: &Json) {
    let history = f.core.drain_events();
    let state = f.core.to_state_json();
    let cut = history.len().saturating_sub(1) / 2;
    let mut prefix = EconomicCore::from_state_json(initial).unwrap();
    prefix.replay_events(&history[..cut]).unwrap();
    let row = Json::object()
        .set("initial", initial.clone())
        .set("checkpoint", prefix.to_state_json())
        .set("events", Json::array(history.iter().map(DomainEvent::to_json).collect()))
        .set("final", state);
    fs::write(artifact(case), row.canonical_bytes()).unwrap();
}

fn load(path: &str) -> Json {
    Json::parse_persisted_economic_state(&fs::read_to_string(artifact(path)).unwrap()).unwrap()
}

#[test]
fn read_matrix() {
    let phase = std::env::var("MATRIX_PHASE").unwrap();
    for case in std::env::var("MATRIX_CASES").unwrap().split(',') {
        println!("reading {case}");
        let data = load(case);
        let expected = data.get("final").unwrap();
        let events: Vec<_> = data.get("events").unwrap().as_array().unwrap().iter().map(|row| {
            let event = DomainEvent::from_json(row).unwrap();
            assert_eq!(&event.to_json(), row);
            event
        }).collect();
        let cut = events.len().saturating_sub(1) / 2;
        let mut full = EconomicCore::from_state_json(data.get("initial").unwrap()).unwrap();
        full.replay_events(&events).unwrap();
        let mut tail = EconomicCore::from_state_json(data.get("checkpoint").unwrap()).unwrap();
        tail.replay_events(&events[cut..]).unwrap();
        let previous = std::env::var("MATRIX_PREVIOUS").unwrap();
        let previous_state = if previous.is_empty() { expected.clone() }
            else { load(&format!("{case}.{previous}")) };
        let resumed = EconomicCore::from_state_json(&previous_state).unwrap();
        // 48c2f220 created a zero-value strategy when it refused an order.
        // Its own journal replay omits that empty book. Preserve both exact
        // representations, and verify the sole baseline discrepancy in Python.
        let replayed = full.to_state_json();
        fs::write(artifact(&format!("{case}.{phase}.full")), replayed.canonical_bytes()).unwrap();
        assert_eq!(tail.to_state_json(), replayed);
        if case != "refused" {
            assert_eq!(Digest::of_json(&replayed), Digest::of_json(expected), "{case}");
            assert_eq!(&replayed, expected);
        } else if phase != "original" {
            assert_eq!(replayed, load("refused.original.full"));
        }
        let actual = resumed.to_state_json();
        fs::write(artifact(&format!("{case}.{phase}")), actual.canonical_bytes()).unwrap();
        assert_eq!(&actual, expected);
        // Reopen a checkpoint after every prefix, including between related
        // events. Each subsequent replay must reach the same journal state.
        let mut prefix = EconomicCore::from_state_json(data.get("initial").unwrap()).unwrap();
        for (i, event) in events.iter().enumerate() {
            prefix.replay_event(event).unwrap();
            let mut recovered = EconomicCore::from_state_json(&prefix.to_state_json()).unwrap();
            recovered.replay_events(&events[i+1..]).unwrap();
            assert_eq!(Digest::of_json(&recovered.to_state_json()), Digest::of_json(&replayed),
                       "{case} after event {}", i+1);
        }
    }
}
"""

OLD = r"""
#[test]
fn write_legacy() {
    for case in std::env::var("MATRIX_CASES").unwrap().split(',') {
        let mut f = spot_core();
        let initial = f.core.to_state_json();
        if case == "refused" {
            assert!(matches!(admit(&mut f, "A", 1, Side::Buy, "10", "1").disposition,
                             Disposition::Rejected { .. }));
        } else if case != "unused" {
            committed(&mut f, grant("500", true, None));
            if case != "authorized" {
                committed(&mut f, allocate("allocate", "A", "50", "main-task"));
                if case != "allocated" {
                    committed(&mut f, activate("first", "A", 1, None));
                    match case {
                        "active" => (),
                        "inflight" => {
                            let buy = order(&mut f, "A", 1, Side::Buy, "10", "1");
                            f.core.hold_unknown_obligation(&buy.logical_order_id,
                                AmbiguousDeliveryReason::OutcomeFactMissing, &Json::object(),
                                &f.logical, &f.mono).unwrap();
                        },
                        "revoked" => { committed(&mut f, command("revoke", "REVOKE")); },
                        "loss" => {
                            let buy = order(&mut f, "A", 1, Side::Buy, "10", "1");
                            post(&mut f, &buy, "10", "1", "0.01", "trade-buy");
                            let sell = order(&mut f, "A", 2, Side::Sell, "9", "1");
                            post(&mut f, &sell, "9", "1", "0.01", "trade-sell");
                            committed(&mut f, policy("policy", "A", 5000));
                            committed(&mut f, settle("settle", "A"));
                        },
                        _ => panic!("unknown fixture"),
                    }
                }
            }
        }
        emit(case, &mut f, &initial);
    }
}

#[test]
fn incompatible_desk() {
    let row = load("desk");
    let mut old = EconomicCore::from_state_json(row.get("initial").unwrap()).unwrap();
    let events = row.get("events").unwrap().as_array().unwrap();
    let first = DomainEvent::from_json(&events[0]).unwrap();
    let error = old.replay_event(&first).unwrap_err();
    println!("old reader rejected first new event: {error}");
    assert!(error.to_string().contains("principal_source"));
    assert!(EconomicCore::from_state_json(row.get("final").unwrap()).is_err());
}
"""

DESK = r"""
#[test]
fn write_desk() {
    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    let order = filled_manual_before_grant(&mut f);
    committed(&mut f, grant_mode("3000", "3000", true, Mode::LiveControlled));
    committed(&mut f, allocate("first-draw", "A", "3000", "main-task"));
    let desk = f.core.ledger().strategy(&f.strategy).unwrap();
    assert_eq!(desk.assets.balance(&asset("BTC")).free, cash("1"));
    assert_eq!(desk.lots[0].cost, cash("99"));
    assert_eq!(desk.fees_paid, cash("0.05"));
    assert_eq!(free(&f, "desk-tickets"), cash("6900.95"));
    assert_eq!(f.core.personal_order_ref("manual-origin"), Some(&order));
    emit("inventory", &mut f, &opening);

    let mut f = desk_mode(Mode::LiveControlled);
    let opening = f.core.to_state_json();
    committed(&mut f, grant_mode("3000", "2000", true, Mode::LiveControlled));
    committed(&mut f, allocate("initial", "A", "800", "main-task"));
    cancel_personal_gtc(&mut f, true, true);
    let scope = "loss/strategy:A";
    risk_update(&mut f, scope, loss_evidence(), Some("policy"));
    risk_update(&mut f, scope, loss_evidence().set("trigger", Json::str("DAILY_LOSS")), None);
    assert!(submit(&mut f, give_back("exit", "A", "700")).is_err());
    emit("protected", &mut f, &opening);

    for (case, first, second, available, loss) in [
        ("flat", "1000", "1000", "3000", "0"),
        ("recovered", "500", "1500", "2500", "500"),
    ] {
        let mut f = desk_fixture();
        let opening = f.core.to_state_json();
        trading(&mut f, "3000");
        for (slot, price) in [(1, "1000"), (2, first), (3, "1000"), (4, second)] {
            let side = if slot % 2 == 1 { Side::Buy } else { Side::Sell };
            spot_trade(&mut f, "A", slot, side, price, "0");
        }
        let book = f.core.capital().allocation("A").unwrap();
        assert_eq!(free(&f, "A"), cash("3000"));
        assert_eq!(book.profit_high_water, Cash::ZERO);
        let rev = book.revolving.as_ref().unwrap();
        assert_eq!(rev.net, Cash::ZERO);
        assert_eq!(rev.protected_recovery, cash(loss));
        assert_eq!(book.trading_limit().unwrap(), cash(available));
        check_desk(&f, "7000", available, loss, "0");
        emit(case, &mut f, &opening);
    }
    let mut cfg = config(Product::Spot, "BTCUSDT");
    cfg.fee_bps = myrmeon_core::fixed::Bps(0);
    let mut f = desk_with_config(Mode::Paper, cfg);
    let opening = f.core.to_state_json();
    trading(&mut f, "3000");
    spot_trade(&mut f, "A", 1, Side::Buy, "1000", "0");
    spot_trade(&mut f, "A", 2, Side::Sell, "500", "0");
    exit(&mut f, give_back("rest", "A", "2500"));
    check_desk(&f, "9500", "0", "500", "2500");
    assert!(submit(&mut f, allocate("over", "B", "2500.00000001", "main-task")).is_err());
    committed(&mut f, command("revoke", "REVOKE"));
    emit("desk", &mut f, &opening);
}

#[test]
fn retry_durable() {
    let mut f = desk_mode(Mode::LiveControlled);
    let protected = load("protected.restart2");
    f.core = EconomicCore::from_state_json(&protected).unwrap();
    for id in ["policy", "cancel", "unsent"] {
        assert!(f.core.risk_receipt(id).is_some());
    }
    assert!(submit(&mut f, give_back("exit", "A", "700")).is_err());
    assert_eq!(f.core.to_state_json(), protected);
    assert!(f.core.drain_events().is_empty());

    for case in ["authorized", "allocated", "active", "inflight", "revoked", "loss", "desk"] {
        let mut f = if case == "desk" { desk_fixture() } else { spot_core() };
        let final_state = load(&format!("{case}.restart2"));
        f.core = EconomicCore::from_state_json(&final_state).unwrap();
        let row = load(case);
        let events = row.get("events").unwrap().as_array().unwrap();
        for event in events {
            let payload = event.get("payload").unwrap();
            if let Some(command) = payload.get("command") {
                let receipt = submit(&mut f, command.clone()).unwrap();
                let CapitalSubmission::Durable(r) = receipt else { panic!("retry pending") };
                assert_eq!(r.command_id, command.str_field("command_id").unwrap());
                assert_eq!(&r.effect, payload.get("effect").unwrap());
            }
        }
        let first = events[0].get("payload").unwrap().get("command").unwrap().clone();
        let altered = first.clone().set("principal_limit", Json::str("9999"));
        assert!(submit(&mut f, altered).is_err());
        if case == "desk" {
            check_desk(&f, "9500", "0", "500", "2500");
            let replacement = first.clone().set("grant_id", Json::str("other"))
                .set("command_id", Json::str("reset"));
            assert!(submit(&mut f, replacement).is_err());
            assert!(submit(&mut f, allocate("revoked", "B", "1", "main-task")).is_err());
        }
        assert_eq!(f.core.to_state_json(), final_state);
        assert!(f.core.drain_events().is_empty());
    }
}

#[test]
fn unknown_source() {
    let mut f = desk_fixture();
    let opening = f.core.to_state_json();
    let grant = desk_grant("3000", "3000", true);
    let source = grant.get("principal_source").unwrap().clone()
        .set("book", Json::str("unknown"));
    assert!(submit(&mut f, grant.set("principal_source", source)).is_err());
    assert_eq!(f.core.to_state_json(), opening);
    assert!(f.core.drain_events().is_empty());
}
"""


def build(root, output, legacy):
    core = root / "native" / "myrmeon-core"
    tests = core / "tests"
    output.mkdir(exist_ok=True)
    manifest = f"""[package]
name = "matrix_{output.name}"
version = "0.0.0"
edition = "2021"
[lib]
path = "lib.rs"
[dependencies]
myrmeon-core = {{path = {json.dumps(core.as_posix())}}}
"""
    (output / "Cargo.toml").write_text(manifest, encoding="utf-8")
    shutil.copytree(tests / "common", output / "common", dirs_exist_ok=True)
    source = (tests / "capital_management.rs").read_text(encoding="utf-8")
    if not legacy:
        desk = output / "capital_management" / "desk.rs"
        desk.parent.mkdir(exist_ok=True)
        desk.write_text((tests / desk.relative_to(output)).read_text(encoding="utf-8") + DESK, encoding="utf-8")
    (output / "lib.rs").write_text(source + COMMON + (OLD if legacy else ""), encoding="utf-8")


def exercise(old, base):
    scratch = Path(tempfile.mkdtemp(dir=base, prefix="matrix-"))
    print(f"Artifacts: {scratch}", flush=True)
    for name, tree in (("legacy", old), ("candidate", ROOT)):
        build(tree, scratch / name, name == "legacy")

    def run(name, test, phase="", previous="", cases=CASES):
        print(name, test, phase, flush=True)
        env = dict(os.environ, MATRIX_DIR=str(scratch), MATRIX_PHASE=phase, MATRIX_PREVIOUS=previous,
                   MATRIX_CASES=",".join(cases), CARGO_TARGET_DIR=str(base / "target"),
                   TMP=str(scratch), TEMP=str(scratch), TMPDIR=str(scratch))
        result = subprocess.run(["cargo", "test", "--offline", "--quiet", "--lib", test,
                        "--", "--exact", "--nocapture"], cwd=scratch / name, env=env,
                       stdout=subprocess.PIPE, text=True)
        print(result.stdout, flush=True)
        result.check_returncode()
        if "test result: ok. 1 passed;" not in result.stdout:
            raise AssertionError(f"Missing or ambiguous test: {test}")

    run("legacy", "write_legacy")
    run("candidate", "desk::write_desk")
    run("legacy", "read_matrix", "original")
    refused = json.loads((scratch / "refused.original").read_bytes())
    replayed = json.loads((scratch / "refused.original.full").read_bytes())
    empty = [{"strategy": "A", "book": {"assets": {"balances": []}, "fees_paid": "0",
              "lifetime_bought": "0", "lifetime_sold": "0", "lots": [], "realized_pnl": "0"}}]
    if refused["ledger"].pop("strategies") != empty or replayed["ledger"].pop("strategies") != []:
        raise AssertionError("Unexpected rejected-only legacy ledger")
    del refused["digest"], replayed["digest"]
    if refused != replayed:
        raise AssertionError("Other rejected-only state differences")
    for phase, previous in (("restart1", ""), ("restart2", "restart1")):
        run("candidate", "read_matrix", phase, previous, CASES + NEW_CASES)
    run("legacy", "read_matrix", "rollback1", "restart2")
    run("legacy", "read_matrix", "rollback2", "rollback1")
    run("legacy", "incompatible_desk")
    run("candidate", "desk::retry_durable")
    run("candidate", "desk::unknown_source")
    for case in CASES + NEW_CASES:
        record = json.loads((scratch / case).read_bytes())
        print(case, len(record["events"]), hashlib.sha256((scratch / f"{case}.restart2").read_bytes()).hexdigest())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    opts = parser.parse_args()
    opts.scratch.mkdir(parents=True, exist_ok=True)
    exercise(opts.old.resolve(), opts.scratch.resolve())
