"""Loopback-only cold restart with real Journal, Supervisor, Service, Reader and CLI."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from unittest.mock import patch
import uuid

from check_supervised_execution import EXE, cli, database, read, save, stop_test_supervisor, supervised, write_feed
from check_supervised_retirement import Retirement, wait_for


def cold_recovery(out, bins, proc, control, refresh, posts, *, delayed, fault=None, after_recovery=None, after_stop=None, candidate_switch=False, refused_shutdown=False,
                  before_resume=None):
    service = read(out / "service.json")
    assert service["mode"] == "LIVE_CONTROLLED" and service["venue"]["addr"].startswith("127.0.0.1:")
    report = out / "supervisor-report.json"
    first = wait_for(lambda: read(report), lambda r: r["state"] == "READY")
    if not (out / "launch.json").exists():
        save(out / "launch.json", dict(review="fixture-reader", at_ns=time.time_ns()))
    command_id = ("p1-" if candidate_switch else "") + uuid.uuid4().hex
    reason = "P1 candidate version switch" if candidate_switch else "maintenance-upgrade-reader"
    ack = control("--config", str(out / "control.json"), "--action", "stop",
                  "--command-id", command_id, "--reason", reason)
    assert ack["durable_ack"] and not posts()
    if candidate_switch:
        record = read(Path(service["stop_file"]))
        assert record["command_id"] == command_id
        digest = hashlib.sha256(json.dumps(record, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    if after_stop is not None:
        after_stop()
    stop_test_supervisor(proc)
    if os.name == "posix":
        # The process group receives SIGTERM together. The supervisor can
        # exit before its children. Require the real owner check to succeed.
        deadline = time.monotonic() + 8
        while True:
            try:
                cli["verified_owner_exit"](out)
                break
            except ValueError as exc:
                if str(exc) != "Previous process still present" or time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)
    refresh()

    # Only the LIVE-only approval projection is simulated. The original
    # three-component plan, identity checks and control IPC remain in use.
    def projection(lane, original, **kwargs):
        assert lane == out and original == service
        return cli["review_components"](service, dict(funding_source="desk-tickets",
            manual_operator=service["execution_risk"]["manual_operator"], strategy_grants=[],
            required_components=["journal", "service", "reader"]))

    seen = []
    def resume_op(lane, operation, *args, **kwargs):
        assert operation == "RESUME_ACCOUNT"
        if not seen:
            start = read(report)
            assert start["launch_id"] != first["launch_id"]
            assert start["state"] == ("BLOCKED" if delayed else "READY"), start["state"]
            expected = {"journal", "service"} if delayed else {"journal", "service", "reader"}
            assert set(start["components"]) == expected
            assert start["components"]["service"]["stopped"]
            if before_resume:
                before_resume(start)
            seen.append(start)
            if refused_shutdown:
                # The stopped owner is from an earlier writer. Its file must not
                # authorize shutdown of this process or consume the deferred plan.
                assert delayed and not posts()
                rejected_id = uuid.uuid4().hex
                request = out / (".shutdown-" + rejected_id)
                save(request, dict(launch_id=start["launch_id"], command_id=rejected_id))
                os.replace(request, out / "supervisor-shutdown.json")
                refused = wait_for(lambda: read(report),
                    lambda row: row.get("shutdown_command_id") == rejected_id, seconds=10)
                assert refused["launch_id"] == start["launch_id"]
                assert refused["state"] == "BLOCKED" and refused["shutdown_active"] is False
                assert refused["shutdown_reason"] and set(refused["components"]) == expected
                assert refused["components"]["service"]["pid"] == start["components"]["service"]["pid"]
                print("REFUSED", refused["shutdown_reason"], "deferred reader retained for retry", flush=True)
            if fault == "reader-launch":
                # Only the private fixture log is affected. A directory in its
                # place causes the OS to refuse the original spawn redirection.
                log = out / "reader.log"
                assert read(out / "supervisor.json")["components"]["reader"]["log"] == str(log)
                if log.is_file():
                    log.rename(out / "reader-first.log")
                log.mkdir()
            if fault == "changed-reader":
                config = out / "reader.json"
                save(config, dict(read(config), interval_ms=499))
        if candidate_switch:
            kwargs["maintenance_stop_sha256"] = digest
        return cli["personal_control"](lane, operation, *args, **kwargs)

    def confirm(*args):
        if fault == "late-stop":
            assert read(report)["state"] == "READY"
            stopped = control("--config", str(out / "control.json"), "--action", "stop",
                              "--command-id", uuid.uuid4().hex, "--reason", "fixture-emergency")
            assert stopped["durable_ack"]
        return cli["_confirm_personal_status"](*args)

    launched = []
    popen = subprocess.Popen
    def record(cmd, *args, **kwargs):
        child = popen(cmd, *args, **kwargs)
        if Path(cmd[0]) == bins / ("myrmeon-supervisor" + EXE):
            launched.append(child)
        return child

    try:
        with patch.dict(cli["native"].__globals__, binary=lambda n: bins / (n + EXE),
                        inspect_components=projection, personal_control=resume_op,
                        _confirm_personal_status=confirm), patch.object(subprocess, "Popen", record):
            try:
                cli["resume_personal_account"](out)
            except cli["RecoveryFault"] as error:
                expected = {"late-stop": "RECOVERY_STOP_REMAINS_ACTIVE",
                            "changed-reader": "RECOVERY_READER_CONFIGURATION_CHANGED"}
                if fault == "reader-launch":
                    assert error.code == "RECOVERY_READERS_NOT_READY", error.code
                    failed = wait_for(lambda: read(report),
                        lambda r: r.get("reader_error") == "READER_NOT_READY", seconds=5)
                    assert failed["components"]["reader"]["status"] == "FAILED"
                    assert not posts()
                    (out / "reader.log").rmdir()
                    recovered = wait_for(lambda: read(report), lambda r: r.get("state") == "READY", seconds=12)
                    assert recovered.get("reader_error") is None
                    reader_pid = recovered["components"]["reader"]["pid"]
                    time.sleep(2.2)
                    assert read(report)["components"]["reader"]["pid"] == reader_pid
                    print("READER_RETRY", reader_pid, "same PID after two retry intervals", flush=True)
                elif not fault or error.code != expected[fault] or error.context["retryable"]:
                    raise
            else:
                assert not fault, "false recovery success"
        last = read(report)
        assert last["launch_id"] == seen[0]["launch_id"]
        rows = last["components"]
        assert rows["service"]["writer_instance_id"] == seen[0]["components"]["service"]["writer_instance_id"]
        assert len(launched) == 1 and launched[0].pid == last["pid"] and not posts()
        if fault == "changed-reader":
            assert last["state"] == "BLOCKED" and set(rows) == {"journal", "service"}
            assert last["reader_error"] == "REVIEWED_READER_CONFIGURATION_CHANGED"
        else:
            assert last["state"] == "READY" and set(rows) == {"journal", "service", "reader"}
            assert rows["reader"]["pid"] == read(out / "reader-ready.json")["pid"]
        print("PASS", service["domain"]["product"], seen[0]["state"], fault or "resumed",
              "same writer, zero order posts", flush=True)
        if after_recovery is not None:
            assert not fault
            after_recovery(launched[0])
    finally:
        for child in launched:
            stop_test_supervisor(child)


if __name__ == "__main__":
    from check_owner_reuse import Peer
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.add_argument("--candidate-switch", action="store_true")
    parser.add_argument("--refused-shutdown", action="store_true",
                        help="Submit an ineligible shutdown while the original Reader is deferred")
    parser.add_argument("--fault", choices=("late-stop", "changed-reader", "reader-launch"))
    parser.set_defaults(personal=True, pool_fixture=True,
                        second_spot=False, supervised_reader=True)
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    class InterruptedHistory(Peer):
        interrupt = False
        def route(self, method, path, params):
            if self.interrupt and method == "GET" and path == "/api/v3/openOrders":
                self.interrupt = False
                return 503, dict(code=-1000, msg="controlled recovery witness unavailable")
            return super().route(method, path, params)

    retirement = Retirement("flat")
    retirement.peer = InterruptedHistory
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        with database(root, args.pg_bin):
            with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, proc, _, _, control, env):
                def refresh():
                    write_feed(out, "SPOT", None, 250, lead=8, tail=240)
                    peer.interrupt = True
                with patch.dict(os.environ, env):
                    cold_recovery(out, args.bin_dir, proc, control, refresh, lambda: peer.submitted,
                                  delayed=True, fault=args.fault, candidate_switch=args.candidate_switch,
                                  refused_shutdown=args.refused_shutdown)
                assert not peer.interrupt
