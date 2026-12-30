"""Synthetic startup diagnostics; no personal profile, database or network."""
import json
import socket
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

here = Path(__file__).resolve().parent
sys.path[:0] = [str(here.parent / p) for p in ("mcp", "desktop/bridge", "release/runtime")]
import Myrmeon as cli


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


def fault(call):
    try:
        call()
    except cli.RecoveryFault as error:
        return error
    raise AssertionError("expected RecoveryFault")


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    lane = home / "config/personal/live/owner-fixture/0123456789abcdef01234567"
    lane.mkdir(parents=True)
    report = lane / "supervisor-report.json"
    base = dict(pid=222, launch_id="current-launch", state="FAILED", components={})
    save(report, {**base, "components": {"journal": {
        "status": "FAILED", "detail": 'pg connect: pg server 28P01: password authentication failed for user "fixture"'}}})
    error = cli._failed_start(lane, 222, database="fixture")
    assert error.code == "RECOVERY_DB_AUTH_REJECTED", error.code
    assert error.context["launch_id"] == "current-launch"
    assert error.context["component"] == "journal" and error.context["phase"] == "database"
    assert error.context["retryable"] is True and error.context["submitted"] is False
    assert error.context["reported_at_ns"] == report.stat().st_mtime_ns
    assert "fixture" not in error.detail and "password authentication" not in error.detail

    save(report, {**base, "state": "BLOCKED", "components": {"journal": {"status": "READY"},
        "service": {"status": "BLOCKED", "reason": "VENUE_RECONCILIATION_REQUIRED"}}})
    error = cli._failed_start(lane, 222)
    assert error.code == "RECOVERY_SERVICE_BLOCKED"
    assert error.context["reason"] == "VENUE_RECONCILIATION_REQUIRED"
    assert error.context["launch_id"] == "current-launch"

    # The previous launch's FAILED report cannot explain this launch's exit.
    save(report, {**base, "pid": 111, "launch_id": "stale-launch"})
    error = cli._failed_start(lane, 222)
    assert error.code == "RECOVERY_START_UNREPORTED" and error.context["launch_id"] is None
    assert cli.supervisor_phase(lane, 222) == "WAIT"

    save(report, dict(pid=222, launch_id="current-launch", state="READY",
        components={k: {"status": "READY"} for k in ("journal", "reader", "service")}))
    assert cli.supervisor_phase(lane, 222, expected={"journal","reader","service"}) == "READY"
    save(lane / "service-status.recovery.json", {"current_epoch": 2, "witness_differences": [
        "VENUE_TAPE: missing", "ACCOUNT_WITNESS: missing"], "writer_instance_id": "current-writer"})
    assert cli._missing_recovery_evidence(lane, 2, "current-writer") == ["VENUE_TAPE", "ACCOUNT_WITNESS"]
    assert cli._missing_recovery_evidence(lane, 3, "current-writer") == []
    assert cli._missing_recovery_evidence(lane, 2, "other-writer") == []
    save(lane / "service-status.recovery.json", {"current_epoch": 2, "writer_instance_id": "current-writer",
        "witness_differences": ["TERMINAL_WITNESS: missing", "NATIVE_RECOVERY_EVIDENCE: failed",
                                "EXTERNAL_ACCOUNT_WITNESS_REQUIRED: missing"]})
    assert cli._missing_recovery_evidence(lane, 2, "current-writer") == [
        "TERMINAL_WITNESS", "NATIVE_QUERY_FAILED", "EXTERNAL_ACCOUNT_WITNESS_REQUIRED"]
    assert cli._missing_recovery_evidence(lane, 2) == []

    save(report, {**base, "state": "WAITING", "components": {
        "journal": {"status": "READY"}, "service": {"status": "STARTING"}}})
    error = cli._start_timeout(lane, 222, True)
    assert error.code == "RECOVERY_START_TIMEOUT" and error.context["launch_id"] == "current-launch"
    assert error.context["reported_at_ns"] == report.stat().st_mtime_ns
    assert error.context["process_alive"] is True and error.context["retryable"] is False
    assert error.context["component"] == "service"
    report.unlink()
    error = cli._start_timeout(lane, 222, False)
    assert error.code == "RECOVERY_START_TIMEOUT" and error.context["launch_id"] is None
    assert error.context["reported_at_ns"] is None and error.context["retryable"] is True
    assert error.context["process_alive"] is False

    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    target = dict(host="127.0.0.1", port=port, user="fixture", password="not-a-real-secret", database="fixture")
    save(lane / "journal.json", {"pg": target})
    save(lane / "service.json", {"mode":"LIVE","account_schema":"myrmeon-account/2","domain":{"venue":"binance","product":"SPOT"}, "account_policy":{"schema":"personal-policy/1"}, "recovery": {"pg": target}, "execution_risk": {"manual_operator": "private-operator"}})
    save(home / "config/pg.json", target)
    assert cli._recovery_database(lane)["target"] == {k: v for k, v in target.items() if k != "password"}

    save(home / "config/pg.json", {**target, "port": port + 1 if port < 65535 else port - 1})
    error = fault(lambda: cli._recovery_database(lane))
    assert error.code == "RECOVERY_DB_CONFIG_MISMATCH"
    save(home / "config/pg.json", target)

    listener.close()
    error = fault(lambda: cli._recovery_database(lane))
    assert error.code == "RECOVERY_DB_UNREACHABLE" and error.context["automatic_start"] is False
    assert error.context["retryable"] is True and error.context["submitted"] is False
    assert target["password"] not in error.detail and str(port) in error.detail

    # A new supervisor that writes its own PID-stamped FAILED report yields the
    # precise Journal fault, never the old report or the generic recovery text.
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    target["port"] = listener.getsockname()[1]
    save(lane / "journal.json", {"pg": target})
    save(lane / "service.json", {"mode":"LIVE","account_schema":"myrmeon-account/2","domain":{"venue":"binance","product":"SPOT"}, "account_policy":{"schema":"personal-policy/1"}, "recovery": {"pg": target}, "execution_risk": {"manual_operator": "private-operator"}})
    save(home / "config/pg.json", target)
    save(lane / "launch.json", {"review": "fixture"})
    save(lane / "supervisor.json", {"product_lane": True, "work_dir": str(lane), "report_path": str(report),
        "components": {k: {"program": cli.NATIVE_BINS[k], "config": str(lane / (k + ".json"))} for k in ("journal", "service", "reader")}})
    save(lane / "supervisor-report.json", {**base, "pid": 99, "launch_id": "older", "state": "FAILED"})

    class FakeProcess:
        pid = 4242
        def poll(self): return None

    def spawn(*_args, **_kwargs):
        save(lane / "supervisor-report.json", dict(pid=self_pid, launch_id="new-launch", state="FAILED",
            components={"journal": {"status": "FAILED", "detail": "pg connect: pg server 28P01: password authentication failed"}}))
        return FakeProcess()

    self_pid = 4242
    def unavailable(*_args, **_kwargs):
        if _args[1:3] == ("credentials", "inspect-live"):
            return dict(strategy_grants=[], manual_operator="private-operator", funding_source="desk-tickets", required_components=["journal","reader","service"], lane_sha256="c"*64)
        raise ValueError("fixture owner not running")

    with patch.object(cli, "native", unavailable), patch.object(cli, "binary", lambda name: name), \
            patch.object(cli.subprocess, "Popen", spawn):
        error = fault(lambda: cli.resume_owner(lane))
    assert error.code == "RECOVERY_DB_AUTH_REJECTED", error.code
    assert error.context["launch_id"] == "new-launch" and error.context["component"] == "journal"
    assert error.context["submitted"] is False and error.context["phase"] == "database"
    listener.close()

    # Explicit account recovery reports missing venue evidence only from the
    # diagnostic epoch that belongs to the current recovery attempt.
    save(lane / "service.json", {"domain": {"risk_domain": "risk-fixture"}})
    save(lane / "control.json", {})
    save(lane / "service-status.recovery.json", {"current_epoch": 2, "witness_differences": [
        "VENUE_TAPE: missing", "ACCOUNT_WITNESS: missing"], "writer_instance_id": "current-writer"})
    stopped = {"economic_restore_complete": False, "send_control": "PARENT_STOP",
               "stopped": True, "gateway_stopped": True, "restore_epoch": 2,
               "writer_instance_id": "current-writer"}

    def refuse(*_args, **_kwargs):
        return {"status": "OK", "request_id": "restore-request", "state": "VENUE_RECONCILIATION_REQUIRED"}

    with patch.object(cli, "native", lambda *_args, **_kwargs: stopped), \
            patch.object(cli, "personal_control", refuse):
        error = fault(lambda: cli.resume_personal_account(lane))
    assert error.code == "RECOVERY_VENUE_EVIDENCE_REQUIRED"
    assert error.context["missing_evidence"] == ["VENUE_TAPE", "ACCOUNT_WITNESS"]
    assert "账户余额/持仓快照" in error.detail and "场所成交/终态导出" in error.detail

    narrow = dict(stopped, restore_reason="PERSONAL_LIABILITY_RECOVERED_CURRENT_RESOURCES_REQUIRED",
                  auth_generation=3, gateway_auth_generation=3,
                  recovery_proof=dict(local_order_coverage=True, account_history=False,
                                      reverse_inventory=1, another="private-fixture-id"))
    expected = dict(recovery_basis="PERSONAL_LIABILITY_ONLY", current_resources_required=True,
                    recovery_proof=dict(local_order_coverage=True, account_history=False))
    assert cli.personal_recovery_scope(narrow) == expected
    assert cli.personal_recovery_scope(dict(narrow, restore_reason=None, recovery_basis="PERSONAL_LIABILITY_ONLY",
                                            current_resources_required=False)) == expected
    with patch.object(cli, "native", return_value=narrow), patch.object(cli, "personal_control", refuse):
        error = fault(lambda: cli.resume_personal_account(lane))
    assert all(error.context[k] == v for k, v in expected.items())
    assert "private-fixture-id" not in str(error.context)
    with patch.object(cli, "native", return_value=narrow):
        error = fault(lambda: cli._confirm_personal_status(lane, narrow, None))
        assert error.code == "RECOVERY_STOP_REMAINS_ACTIVE" and error.context["current_resources_required"]
        error = fault(lambda: cli._confirm_personal_status(lane, dict(narrow, writer_instance_id="previous"), None))
        assert error.code == "RECOVERY_SCOPE_BLOCKED" and not (error.context.keys() & expected.keys())
    print("PASS narrow recovery scope on review and STOP without carrying proof across writers")

    issue = "LIABILITY_COLLECTION: EXTERNAL_WALLET_FILL_UNRESOLVED"
    save(lane / "service-status.recovery.json", {"current_epoch": 2, "writer_instance_id": "current-writer",
         "witness_differences": [issue, issue, "LIABILITY_COLLECTION: WALLET_FILL_INDEX_DISAGREEMENT",
                                 "LIABILITY_COLLECTION: private-fixture-id", "ACCOUNT_WITNESS: missing"]})
    with patch.object(cli, "native", lambda *_args, **_kwargs: stopped), patch.object(cli, "personal_control", refuse):
        error = fault(lambda: cli.resume_personal_account(lane))
    assert error.context["missing_evidence"] == ["ACCOUNT_WITNESS"]
    assert error.context["recovery_conflicts"] == ["EXTERNAL_WALLET_FILL_UNRESOLVED", "WALLET_FILL_INDEX_DISAGREEMENT"]
    assert "Unattributed wallet fill" in error.detail and "钱包成交记录不一致" in error.detail
    assert "private-fixture-id" not in str(error.context) + error.detail
    assert cli._recovery_evidence(lane, 2, "other") == ([], [])
    assert cli._recovery_evidence(lane, 1, "current-writer") == ([], [])
    print("PASS current writer recovery conflicts, separate missing evidence and redacted detail")

    save(lane / "service-status.recovery.json", {"current_epoch": 1, "witness_differences": [
        "VENUE_TAPE: stale"], "writer_instance_id": "current-writer"})
    with patch.object(cli, "native", lambda *_args, **_kwargs: stopped), \
            patch.object(cli, "personal_control", refuse):
        error = fault(lambda: cli.resume_personal_account(lane))
    assert error.code == "RECOVERY_VENUE_EVIDENCE_REQUIRED" and error.context["missing_evidence"] == []

print("PASS stale/current launch, database reasons, bounded no-auto-start, bridge fault context")
