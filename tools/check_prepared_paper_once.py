"""Exercise prepared Paper IOC through actual managed processes and a disposable local Journal."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import subprocess
import shutil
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
def peers(lane, names, test_owner=None, *, service_config=None, venue_config=None):
    processes = []
    try:
        for name in names:
            ready, log = lane / (name + "-ready.json"), lane / (name + ".log")
            ready.unlink(missing_ok=True)
            with log.open("ab") as stream:
                program = read(lane / "supervisor.json")["components"][name]["program"]
                config = service_config if name == "service" and service_config else lane / (name + ".json")
                if name == "venue" and venue_config is not None:
                    config = venue_config
                args = [program, "--config", config]
                cwd = None
                if name == "service" and test_owner:
                    cwd = lane
                    args = [test_owner, "--exact", "service::paper_recovery_cuts::run_owner",
                            "--ignored", "--nocapture", "--test-threads=1"]
                proc = subprocess.Popen(args, cwd=cwd, stdout=stream, stderr=stream, stdin=subprocess.DEVNULL,
                                        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            processes.append(proc)
            until(lambda: ready.is_file() or proc.poll() is not None, name)
            assert proc.poll() is None, (name, log.read_text()[-1000:])
        yield dict(zip(names, processes))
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


def marker(lane, name):
    path = lane / (name + ".json")
    return until(lambda: read(path) if path.is_file() else None, name)


def revoke_during_verification(lane, control, status, cut):
    held = marker(lane, "verified-held")
    waiting = status()
    assert not waiting["worker_ready"] and not waiting["active"], waiting
    assert waiting["worker_recovery"]["phase"] == "CATCHING_UP"
    assert waiting["worker_recovery"]["proof"] is None
    assert not waiting["authorization_expired"] and not waiting["stopped"], waiting
    if cut == "expiry":
        expiry = read(lane / "paper-delegation.json")["expires_at_ns"]
        assert waiting["expires_at_ns"] == expiry and time.time_ns() < expiry

        def expired():
            row = status()
            return row if row["authorization_expired"] else None

        row = until(expired, "unmodified PAPER installation lease expiry")
        assert row["expires_at_ns"] == expiry <= time.time_ns()
        assert row["worker_pid"] == waiting["worker_pid"] and row["worker_pid"], row
        assert row["worker_recovery"]["phase"] == "CATCHING_UP" and row["worker_recovery"]["proof"] is None
        assert not (row["stopped"] or row["scoped_stop_command_id"] or row["active"] or row["worker_ready"]), row
        gate = control()
        assert not gate["stopped"] and not gate["gateway_stopped"] and gate["gateway_sent"] == 0
        print("PASS lease expired without STOP", expiry, row["worker_pid"], flush=True)
    else:
        ack = control("stop", None, "--strategy", waiting["strategy_id"],
                      "--command-id", "paper-catch-up-stop", "--reason", "fixture-revocation")
        assert ack["status"] == "STOPPED" and ack["strategy_stopped"] and not ack["gateway_stopped"], ack
    (lane / "fixture-release").touch()
    result = marker(lane, "verification-result")
    assert result["owner_session"] == held["owner_session"]
    assert result["reply"]["checkpoint_generation"] == held["checkpoint_generation"]
    assert result["verified_generation"] == 0, result
    assert result["reply"]["type"] == "WORKER_CHECKPOINT_REJECTED", result
    assert result["reply"]["reason"] == "CATCH_UP_AUTHORITY_LOST", result
    stopped = status()
    assert stopped["authorization_expired" if cut == "expiry" else "stopped"], stopped
    assert not stopped["worker_ready"] and not stopped["active"], stopped
    assert not result["reply"]["durable_watermark_advanced"], result
    assert not (stopped.get("worker_recovery") or {}).get("proof")
    if cut == "expiry":
        recovery = stopped["worker_recovery"]
        assert recovery["new_pid"] == waiting["worker_pid"] != recovery["old_pid"], recovery
        assert recovery["phase"] == "BLOCKED" and recovery["reason"] == "CATCH_UP_CHECKPOINT_UNVERIFIED"
        assert stopped["worker_session"] is None and stopped["worker_pid"] is None
        assert not stopped["stopped"] and not stopped["scoped_stop_command_id"], stopped
        print("PASS recovery blocked without a ready session", recovery["reason"], flush=True)
    print("PASS verified file refused after", "lease expiry" if cut == "expiry" else "scoped STOP",
          json.dumps(result), flush=True)


def committed_receipt(db, receipt):
    """Read the accepted decision and installed order from a separate PG connection."""
    cursor = db.cursor()
    try:
        cursor.execute("""
            SELECT e.stream_id, e.epoch, e.sequence, e.event_type, e.payload::text, s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.event_type IN ('DECISION_ACCEPTED', 'ORDER_INSTALLED')
               AND e.payload->'payload'->>'decision_key' = %s
             ORDER BY e.epoch, e.sequence
        """, (receipt["decision_key"],))
        records = cursor.fetchall()
        cursor.execute("""
            SELECT e.sequence, e.event_type, e.payload->>'order_ref', e.payload->'payload'->>'kind',
                   e.stream_id, e.epoch, s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.event_type = 'ORDER_INSTALLED'
                OR (e.event_type = 'TRANSPORT_INSTALLED'
                    AND e.payload->'payload'->>'kind' IN ('WRITER_STARTED', 'HANDED_OFF'))
             ORDER BY e.epoch, e.sequence
        """)
        writes = cursor.fetchall()
    finally:
        cursor.close()
    assert len(records) == 2, len(records)
    decision, installed = records
    assert decision[:2] == installed[:2]
    assert (decision[3], installed[3]) == ("DECISION_ACCEPTED", "ORDER_INSTALLED")
    assert decision[2] + 1 == installed[2] == receipt["accepted_cursor"] <= installed[5]
    assert json.loads(decision[4])["payload"]["receipt"] == receipt
    order = json.loads(installed[4])["payload"]
    ref, = receipt["order_refs"]
    assert (order["order_id"], order["client_order_id"]) == (ref["logical_order_id"], ref["client_order_id"])
    assert len(writes) == 3, writes
    only_order, started, sent = writes
    assert only_order[1] == "ORDER_INSTALLED" and only_order[0] == installed[2]
    assert (started[3], sent[3]) == ("WRITER_STARTED", "HANDED_OFF"), writes
    assert started[2] == sent[2] == ref["logical_order_id"]
    assert all(row[4:6] == installed[:2] and row[0] <= row[6] for row in writes)
    return dict(epoch=installed[1], decision=decision[2], installed=installed[2],
                started=started[0], handed_off=sent[0], durable=sent[6])


def interrupt_owner(lane, control, db, owner, receipt):
    """Lose the Service while its authenticated Worker is alive and awaiting delivery."""
    import _winapi

    held = marker(lane, "receipt-held")
    row = control("strategy-status")["strategies"][0]
    assert row["active"] and row["worker_ready"] and row["worker_session"] == held["owner_session"]
    assert held["receipt"] == receipt
    committed = committed_receipt(db, receipt)
    path = next(lane.rglob("private-state.json"))
    old = read(path)
    assert old["resume"]["owner_session"] == row["worker_session"]
    assert old["accepted_cursor"] == 0 and old["resume"]["input_cursor"] < held["worker_input_cursor"]
    worker = _winapi.OpenProcess(0x100000, False, row["worker_pid"])  # SYNCHRONIZE only
    try:
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT
        assert owner.poll() is None and not (lane / "fixture-release").exists()
        owner.kill()
        if owner.wait(timeout=5) == 0:
            raise RuntimeError("PAPER Service exited normally before interruption")
        if _winapi.WaitForSingleObject(worker, 8000) != _winapi.WAIT_OBJECT_0:
            raise RuntimeError("PAPER Worker survived owner loss")
    finally:
        _winapi.CloseHandle(worker)
    assert not (lane / "writer-retired.json").exists()
    saved = read(path)
    assert saved["accepted_cursor"] == 0 and saved["resume"]["input_cursor"] < held["worker_input_cursor"]
    print("PASS Service death before receipt delivery", json.dumps(dict(
        committed=committed, held_input=held["worker_input_cursor"], saved=saved["resume"]["input_cursor"],
        owner_pid=owner.pid, worker_pid=row["worker_pid"], worker_exited=True)), flush=True)


def terminate_owned_worker(lane, binary, status, before, previous, held):
    """Only interrupt the live Worker bound to this disposable fixture and checkpoint."""
    import ctypes
    import _winapi

    pid = before["worker_pid"]
    handle = _winapi.OpenProcess(0x101001, False, pid)  # SYNCHRONIZE | QUERY_LIMITED_INFORMATION | TERMINATE
    try:
        size = ctypes.c_ulong(32768)
        image = ctypes.create_unicode_buffer(size.value)
        if not ctypes.windll.kernel32.QueryFullProcessImageNameW(
                ctypes.c_void_p(handle), 0, image, ctypes.byref(size)):
            raise ctypes.WinError()
        current = status()
        if (Path(image.value).resolve() != binary.resolve() or current["worker_pid"] != pid
                or not current["active"] or current["worker_session"] != before["worker_session"]
                or previous["resume"]["owner_session"] != current["worker_session"]):
            raise RuntimeError("fixture Worker identity changed before interruption")
        _winapi.TerminateProcess(handle, 77)
        if _winapi.WaitForSingleObject(handle, 5000) != _winapi.WAIT_OBJECT_0:
            raise RuntimeError("fixture Worker did not exit")
        if held:
            (lane / "fixture-release").touch()
            assert marker(lane, "writer-retired") == held["owner_session"]
    finally:
        _winapi.CloseHandle(handle)

def replace_paper_worker(lane, control, binary, *, after_fill=False, cut=None, db=None):
    """Interrupt only the process reported by this disposable Windows PAPER lane."""
    def status():
        return control("strategy-status")["strategies"][0]

    def checkpoint(owner=None):
        for path in lane.rglob("private-state.json"):
            try:
                saved = read(path)
                if owner is not None and saved["resume"]["owner_session"] != owner:
                    continue
                accepted = after_fill and (cut != "receipt" or owner is not None)
                if saved["resume"]["input_cursor"] > 0 and (saved["accepted_cursor"] > 0) == accepted:
                    return saved
            except (FileNotFoundError, PermissionError):
                continue

    held = marker(lane, "receipt-held") if cut == "receipt" else None
    previous = until(checkpoint, "managed Worker checkpoint")
    before = status()
    pid = before["worker_pid"]
    if held:
        assert held["owner_session"] == before["worker_session"]
        assert held["receipt"] == control()["single_execution"]["receipt"]
        assert previous["resume"]["input_cursor"] < held["worker_input_cursor"]
        assert previous["accepted_cursor"] == 0 < held["receipt"]["accepted_cursor"]
        committed = committed_receipt(db, held["receipt"])
        print("PASS committed before Worker death", json.dumps(committed), flush=True)
    terminate_owned_worker(lane, binary, status, before, previous, held)

    if cut in ("revoke", "expiry"):
        return revoke_during_verification(lane, control, status, cut)

    def restored():
        row = status()
        recovery = row.get("worker_recovery") or {}
        if recovery.get("phase") == "BLOCKED":
            raise AssertionError(recovery)
        if row["worker_ready"] and row["worker_session"] != before["worker_session"]:
            return row

    row = until(restored, "managed Worker replacement")
    recovery = row["worker_recovery"]
    assert recovery["phase"] == "PROGRESS_CONFIRMED" and row["active"], recovery
    assert recovery["old_pid"] == pid and recovery["new_pid"] == row["worker_pid"] != pid
    proof = recovery["proof"]
    assert proof["worker_session"] == row["worker_session"]
    assert proof["checkpoint_generation"] > previous["checkpoint_generation"]
    assert proof["input_cursor"] >= previous["resume"]["input_cursor"]
    # The Reader stays live. Empty decisions can be accepted between reading
    # the old file and terminating the Worker, and after recovery is confirmed.
    current = until(lambda: checkpoint(row["worker_session"]), "replacement checkpoint")
    assert previous["accepted_cursor"] <= proof["accepted_cursor"] <= current["accepted_cursor"]
    assert proof["checkpoint_generation"] <= current["checkpoint_generation"]
    assert proof["input_cursor"] <= current["resume"]["input_cursor"]
    if proof["checkpoint_generation"] == current["checkpoint_generation"]:
        assert proof["state_digest"] == current["state_digest"]
        assert proof["accepted_cursor"] == current["accepted_cursor"]
    if held:
        ready = read(next(lane.rglob("private-state.json")).with_name("ready.json"))
        restore = ready["restore"]
        assert ready["pid"] == row["worker_pid"] and restore["outcome"] == "EQUIVALENT_RESTORE"
        assert restore["original_receipts_applied"] >= 1
        assert restore["checkpoint_input_cursor"] < held["worker_input_cursor"] <= restore["replayed_input_cursor"]
        assert held["receipt"]["accepted_cursor"] == proof["accepted_cursor"] == ready["core_accepted_cursor"]
        assert restore["last_decision_key"] == held["receipt"]["decision_key"]
        print("PASS interrupted before delivery", json.dumps(dict(
            receipt=held["receipt"]["accepted_cursor"], input=held["worker_input_cursor"],
            start=restore["checkpoint_input_cursor"], end=restore["replayed_input_cursor"],
            applied=restore["original_receipts_applied"])), flush=True)
    elif after_fill:
        assert 0 < control()["single_execution"]["receipt"]["accepted_cursor"] <= previous["accepted_cursor"]
    else:
        assert proof["accepted_cursor"] == 0
    assert len(bytes.fromhex(proof["file_digest"])) == len(bytes.fromhex(proof["state_digest"])) == 32
    print("PASS managed PAPER replacement", json.dumps(recovery), flush=True)


def check(root, *, desktop_arm=None, replacement_binary=None, cut=None, test_owner=None, db=None, restore_clean=False):
    prepare, native = cli["prepare"], cli["native"]
    lane = root / "prepared"
    args = dict(spec=ROOT / "release/templates/paper-spot.lane.json", pg_config=root / "test.json", strategy_request=None)
    if restore_clean:
        spec = read(args["spec"])
        spec["service"].setdefault("recovery", {})["ordinary_paper_restart"] = True
        args["spec"] = root / "ordinary.json"
        save(args["spec"], spec)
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
    if restore_clean:
        assert svc["recovery"]["ordinary_paper_restart"] is True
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

    def manage(kind, approval, *, command_id=None, generation=1, **fields):
        cmd = command_id or kind + "-one"
        manifest = req["manifest"]
        request = dict(schema="myrmeon-strategy-" + kind + "-request/1", control_protocol="myrmeon-strategy-control/1",
                       lifecycle_command_id=cmd, expected_auth_generation=generation, strategy_id=manifest["strategy_id"],
                       strategy_version=manifest["strategy_version"], manifest_digest=execution["manifest_digest"],
                       production_execution=False, no_inherited_positions=True, **fields)
        return control(kind + "-strategy", request, "--strategy", manifest["strategy_id"], "--command-id", cmd,
                       "--approval", approval, "--expected-generation", str(generation))

    execution = dict(output["single_contract"], expires_at_ns=time.time_ns() + 120_000_000_000)
    tape = lane / "venue-tape.jsonl"
    if cut:
        (lane / "fixture-cut").write_text("receipt" if cut == "owner" else cut, encoding="ascii")
    with peers(lane, ["venue", "journal", "service", "reader"], test_owner) as running:
        first = control()
        if restore_clean:
            writer = read(lane / "service-ready.json")["current_writer"]
            assert writer and first["restore_epoch"] == 1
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
        if cut == "expiry":
            # Shorten only this disposable PAPER delegation before normal approval.
            path = lane / "paper-delegation.json"
            deadline = time.time_ns() + 8_000_000_000
            assert deadline < read(path)["expires_at_ns"]
            save(path, dict(read(path), expires_at_ns=deadline))
        approval = cli["approve_paper"](approval_args)["approval_ref"]
        install = manage("install", approval, artifact=req, validation_digest=composed["validation"]["validation_digest"],
                         state_schema_version=req["manifest"]["state_schema_version"])
        assert install["status"] == "INSTALLED", install
        until(lambda: control("strategy-status")["strategies"][0]["worker_ready"], "worker registration")
        assert arm()["status"] == "REJECTED"
        active = manage("activate", approval)
        assert active["status"] == "ACTIVE", active
        if replacement_binary is not None:
            before_arm = cut if cut in ("revoke", "expiry") else None
            replace_paper_worker(lane, control, replacement_binary, cut=before_arm)
            if before_arm:
                assert arm()["status"] == "REJECTED"
                assert control()["gateway_sent"] == 0
                assert not tape.exists() or not tape.stat().st_size
                return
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
        if restore_clean:
            from clean_paper_restore import stop_after_receipt, restore_after_restarts, lose_restored_owner
            previous = stop_after_receipt(lane, control, decided["receipt"], until, db)
            committed_receipt(db, decided["receipt"])
        elif cut == "owner":
            interrupt_owner(lane, control, db, running["service"], decided["receipt"])
        elif replacement_binary is not None:
            replace_paper_worker(lane, control, replacement_binary, after_fill=True, cut=cut, db=db)
            assert arm()["receipt"] == decided["receipt"] and tape.read_bytes() == original
        print("PASS prepared Paper, managed activation, rejected mismatches, one IOC and same receipt", flush=True)

    writers = {first["writer_instance_id"]}
    prior_launch = None
    restarts = 3 if restore_clean else 2 if cut == "owner" else 1
    for restart in range(restarts):
        names = ["venue", "journal", "service"]
        if restart >= 1:
            names.append("reader")
        with peers(lane, names) as running:
            restored = control()
            if restart >= 1:
                previous_cut = restored["last_cut_sequence"]

                def more_cuts():
                    current = control()
                    return current if current["last_cut_sequence"] > previous_cut else None

                restored = until(more_cuts, "new market input after owner replacement")
                print("PASS restarted Reader advanced", previous_cut, restored["last_cut_sequence"], flush=True)
            assert restored["writer_instance_id"] not in writers
            writers.add(restored["writer_instance_id"])
            assert restored["single_execution"]["state"] == "DECIDED", restored["single_execution"]
            assert restored["send_control"] != "AUTHORIZED", restored["send_control"]
            assert restored["single_execution"]["ready_to_arm"] is False
            assert restored["single_execution"]["receipt"] == decided["receipt"], restored["single_execution"]
            assert arm()["receipt"] == decided["receipt"]
            assert tape.read_bytes() == original
            if restore_clean:
                ready = read(lane / "service-ready.json")
                assert restored["restore_epoch"] == restart + 2
                assert ready["previous_writer"] == writer and ready["current_writer"] != writer
                writer = ready["current_writer"]
                assert writer
                row, = control("strategy-status")["strategies"]
                assert row["stopped"] and not row["worker_ready"] and row["worker_pid"] is None
                if restart >= 1:
                    attached, prior_launch = restore_after_restarts(
                        lane, control, previous, until, restart + 2, prior_launch)
                    # The old install approval and a fresh command cannot turn
                    # inspection into execution, even with the current generation.
                    rejected = manage("activate", approval, command_id=f"activate-again-{restart}",
                                      generation=control()["auth_generation"])
                    assert rejected["status"] == "REJECTED" and rejected["reason"] == "LANE_STOPPED", rejected
                    print("PASS new activation with old deployment approval refused", flush=True)
                    previous_cut = control()["last_cut_sequence"]
                    until(more_cuts, "market input after clean restore")
                    row, = control("strategy-status")["strategies"]
                    assert row["worker_pid"] == attached["worker_pid"] and row["worker_ready"]
                    assert row["stopped"] and not row["active"]
                assert control()["gateway_sent"] == 0 and tape.read_bytes() == original
                if restart >= 1:
                    lose_restored_owner(running["service"], attached, previous, db, decided["receipt"])
                    assert tape.read_bytes() == original
            if cut in ("receipt", "owner") or restore_clean:
                committed_receipt(db, decided["receipt"])
            if cut == "owner":
                rows = control("strategy-status")["strategies"]
                assert len(rows) == 1 and not rows[0]["worker_ready"] and not rows[0]["active"], rows
                assert rows[0]["worker_pid"] is None
                assert control()["gateway_sent"] == 0 and tape.read_bytes() == original
            print("PASS writer restart, recovered receipt, no second placement", restart + 1, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--restore-clean", action="store_true",
                        help="Verify fresh restore approval after two ordinary PAPER Service restarts")
    parser.add_argument("--replace-worker", action="store_true",
                        help="Interrupt the disposable Windows PAPER Worker before arming and after the fill")
    parser.add_argument("--recovery-cut", choices=("receipt", "revoke", "expiry", "owner"))
    parser.add_argument("--test-owner", type=Path, help="Matching Runtime library test executable")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    if args.restore_clean and (args.replace_worker or args.recovery_cut):
        parser.error("--restore-clean requires the ordinary owner and a normal Worker exit")
    if bool(args.test_owner) != bool(args.recovery_cut):
        parser.error("--test-owner and --recovery-cut must be supplied together")
    with tempfile.TemporaryDirectory(prefix="paper-single-") as path:
        root = Path(path)
        with database(root, args.pg_bin.resolve()) as db, patch.dict(cli["prepare"].__globals__,
                binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
            owner = None
            if args.recovery_cut:
                # The Service resolves the Worker alongside its own executable.
                owner = root / ("fixture-service" + EXE)
                shutil.copyfile(args.test_owner, owner)
                shutil.copyfile(worker, root / worker.name)
                worker = root / worker.name
            check(root, replacement_binary=worker if args.replace_worker or owner else None,
                  cut=args.recovery_cut, test_owner=owner, db=db, restore_clean=args.restore_clean)
