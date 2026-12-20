"""Exercise prepared Paper IOC through actual managed processes and a disposable local Journal."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import subprocess
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
import json

from check_supervised_execution import database
from check_strategy_paper import ROOT, EXE, cli, read, save


def until(observe, label):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        value = observe()
        if value:
            return value
        time.sleep(.08)
    raise AssertionError(label)


@contextmanager
def peers(lane, names):
    processes = []
    try:
        for name in names:
            ready, log = lane / (name + "-ready.json"), lane / (name + ".log")
            ready.unlink(missing_ok=True)
            with log.open("ab") as stream:
                program = read(lane / "supervisor.json")["components"][name]["program"]
                proc = subprocess.Popen([program, "--config", lane / (name + ".json")],
                                        stdout=stream, stderr=stream, stdin=subprocess.DEVNULL,
                                        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            processes.append(proc)
            until(lambda: ready.is_file() or proc.poll() is not None, name)
            assert proc.poll() is None, (name, log.read_text()[-1000:])
        yield
    except Exception:
        for path in lane.rglob("*.log"):
            if path.stat().st_size:
                print(path.name, path.read_text(errors="replace")[-600:])
        raise
    finally:
        for proc in reversed(processes):
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=8)


def check(root, *, desktop_arm=None):
    prepare, native = cli["prepare"], cli["native"]
    lane = root / "prepared"
    args = dict(spec=ROOT / "release/templates/paper-spot.lane.json", pg_config=root / "test.json", strategy_request=None)
    continuous = prepare(SimpleNamespace(lane=root / "continuous", **args))
    assert "single_contract" not in continuous
    compose = continuous["paper_compose"]
    conditional = native("myrmeon-replay", "--research", request=dict(compose, action="compose"))
    compose["program"]["rules"][0]["when"] = {"kind": "ALWAYS"}
    composed = native("myrmeon-replay", "--research", request=dict(compose, action="compose"))
    req = composed["request"]
    request_file = root / "artifact.json"
    save(request_file, conditional["request"])
    args.update(strategy_request=str(request_file), delegate_paper_hours=1)
    try:
        prepare(SimpleNamespace(lane=lane, **args))
    except ValueError as exc:
        assert "scoped installation" in str(exc)
    else:
        raise AssertionError("unmanaged Paper worker accepted")
    try:
        prepare(SimpleNamespace(lane=lane, single_execution_id="paper-01", **args))
    except ValueError as exc:
        assert "pinned positive constant Spot IOC" in str(exc), str(exc)
    else:
        raise AssertionError("conditional strategy accepted as a fixed single execution")
    save(request_file, req)
    output = prepare(SimpleNamespace(lane=lane, single_execution_id="paper-01", **args))
    assert not (lane / "worker.json").exists() and "worker" not in read(lane / "supervisor.json")["components"]
    assert "paper_compose" not in output
    svc = read(lane / "service.json")
    assert output["single_contract_grant"] == dict(output["single_contract"], lane=svc["timeline"])
    for invalid in (dict(strategy_management=None), dict(inventory=[dict(strategy="example-paper", asset="BTC", qty="1", cost="1")]),
                    dict(mode="LIVE_CONTROLLED"), dict(strategy_management=dict(svc["strategy_management"], principal="other")),
                    dict(execution_authorizations=[dict(svc["execution_authorizations"][0], auth_generation=2)]),
                    dict(control_token=svc["token"]), dict(venue=dict(svc["venue"], addr="192.0.2.1:1")),
                    dict(execution_authorizations=[dict(svc["execution_authorizations"][0], program_digest="f"*64)])):
        save(root / "bad.json", dict(svc, **invalid))
        try:
            native("myrmeon-control", "validate-lane", root / "bad.json", lane / "reader.json")
        except ValueError:
            continue
        raise AssertionError("unsafe single-execution configuration accepted")

    def control(action="status", request=None, *extra):
        if request:
            save(root / "request.json", request)
            extra = ("--request", root / "request.json", *extra)
        return native("myrmeon-control", "--config", lane / "control.json", "--action", action, *extra)

    def arm(**changes):
        return control("arm-single-execution", dict(execution, **changes))

    def manage(kind, approval, **fields):
        cmd = kind + "-one"
        manifest = req["manifest"]
        request = dict(schema="myrmeon-strategy-" + kind + "-request/1", control_protocol="myrmeon-strategy-control/1",
                       lifecycle_command_id=cmd, expected_auth_generation=1, strategy_id=manifest["strategy_id"],
                       strategy_version=manifest["strategy_version"], manifest_digest=execution["manifest_digest"],
                       production_execution=False, no_inherited_positions=True, **fields)
        return control(kind + "-strategy", request, "--strategy", manifest["strategy_id"], "--command-id", cmd,
                       "--approval", approval, "--expected-generation", "1")

    execution = dict(output["single_contract"], expires_at_ns=time.time_ns() + 120_000_000_000)
    tape = lane / "venue-tape.jsonl"
    with peers(lane, ["venue", "journal", "service", "reader"]):
        first = control()
        assert not first["single_execution"]["ready_to_arm"] and arm()["status"] == "REJECTED"
        approval_args = SimpleNamespace(lane=lane, input=str(request_file), principal="local-research",
            delegated_only=True, release_strategy_stop=False, delegate_paper_hours=None)
        save(request_file, conditional["request"])
        try:
            cli["approve_paper"](approval_args)
        except ValueError as exc:
            assert "differs from the prepared" in str(exc)
        else:
            raise AssertionError("an alternate program received installation authority")
        assert not read(lane / "approvals.json")["approvals"]
        save(request_file, req)
        approval = cli["approve_paper"](approval_args)["approval_ref"]
        install = manage("install", approval, artifact=req, validation_digest=composed["validation"]["validation_digest"],
                         state_schema_version=req["manifest"]["state_schema_version"])
        assert install["status"] == "INSTALLED", install
        until(lambda: control("strategy-status")["strategies"][0]["worker_ready"], "worker registration")
        assert arm()["status"] == "REJECTED"
        active = manage("activate", approval)
        assert active["status"] == "ACTIVE", active
        assert control()["single_execution"]["ready_to_arm"]
        for mismatch in [dict(execution_id="changed"), dict(program_digest="a"*64), dict(manifest_digest="b"*64),
                         dict(allocation_id="managed"), dict(expires_at_ns=time.time_ns()-1)]:
            assert arm(**mismatch)["status"] == "REJECTED"
        assert not tape.exists() or not tape.stat().st_size
        armed = desktop_arm(lane, execution) if desktop_arm else arm()
        assert armed["state"] in ("ARMED", "AWAITING_JOURNAL", "DECIDED"), armed
        assert arm(expires_at_ns=execution["expires_at_ns"] + 1)["armed_until_ns"] == execution["expires_at_ns"]
        until(lambda: tape.exists() and tape.stat().st_size, "simulated fill")
        decided = arm()
        assert decided["state"] == "DECIDED" and len(decided["receipt"]["order_refs"]) == 1, decided
        assert control()["single_execution"]["receipt"] == decided["receipt"]
        assert not control()["single_execution"]["ready_to_arm"]
        time.sleep(.5)
        fills = [json.loads(line)["payload"] for line in tape.read_bytes().splitlines()]
        assert [(f["side"], f["qty"], f["price"]) for f in fills] == [("BUY", "1", "101")], fills
        original = tape.read_bytes()
        print("PASS prepared Paper, managed activation, rejected mismatches, one IOC and same receipt", flush=True)

    with peers(lane, ["venue", "journal", "service"]):
        restored = control()
        assert restored["writer_instance_id"] != first["writer_instance_id"]
        assert restored["single_execution"]["state"] == "DECIDED", restored["single_execution"]
        assert restored["send_control"] != "AUTHORIZED", restored["send_control"]
        assert restored["single_execution"]["ready_to_arm"] is False
        assert restored["single_execution"]["receipt"] == decided["receipt"], restored["single_execution"]
        assert arm()["receipt"] == decided["receipt"]
        assert tape.read_bytes() == original
        print("PASS writer restart, recovered receipt, no second placement", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="paper-single-") as path:
        root = Path(path)
        with database(root, args.pg_bin.resolve()), patch.dict(cli["prepare"].__globals__,
                binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            check(root)
