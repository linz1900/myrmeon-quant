"""Exercise Paper approvals through fresh stdio bridges, a local simulator and disposable PostgreSQL."""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tools"))
from check_prepared_paper_once import EXE, check, cli, database, peers, read, save, until
from check_desktop_funding_bridge import bridge_environment, request


def environment(lane):
    svc = read(lane / "service.json")
    assert svc["mode"] == "PAPER"
    principal = svc["strategy_management"]["principal"]
    bins = cli["native"].__globals__["binary"]("myrmeon-control").parent
    profile = lane / "isolated"
    profile.mkdir()
    env = bridge_environment(lane, dict(os.environ, LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile)), bins)
    program = Path(env["MYRMEON_DESKTOP_ROOT"])
    shutil.copyfile(ROOT / "mcp/myrmeon_mcp_policy.py", program / "mcp/myrmeon_mcp_policy.py")
    grants = profile / "grants.json"
    env.update(MYRMEON_MCP_PRINCIPAL=principal, MYRMEON_MCP_GRANT_FILE=str(grants),
               MYRMEON_DESKTOP_CONTROL=str(program / "bin" / ("myrmeon-control" + EXE)))
    scope = dict(account_id=lane.name, environment="paper")
    values = dict(schema="myrmeon-mcp-grants/1", principal=principal, grants=[])
    save(grants, values)
    return env, scope


def recovery(root):
    lane, path = root / "recovery", root / "economic-approvals.json"
    store = dict(schema="myrmeon-recovery-approval-store/1", approvals=[])
    save(path, store)
    spec = read(ROOT / "release/templates/paper-spot.lane.json")
    spec["service"].update(allow_auto_recovery=True, recovery=dict(approval_file=str(path)))
    save(root / "lane.json", spec)
    prepared = cli["prepare"](SimpleNamespace(lane=lane, spec=root / "lane.json", pg_config=root / "test.json",
                                              strategy_request=None))
    env, scope = environment(lane)
    with peers(lane, ["venue", "journal", "service"]):
        def control(action="status"):
            return cli["native"]("myrmeon-control", "--config", lane / "control.json", "--action", action)
        assert control("stop")["gateway_stopped"]
        before = control()
        assert not request(env, "funding_view", scope)["approvals"]
        approval = dict(approval_ref="match", mode="PAPER", scope=prepared["scope"],
                        risk_domain=prepared["risk_domain"], stream_id="domain:" + prepared["risk_domain"],
                        expires_at_ns=time.time_ns() + 120_000_000_000, purpose="ECONOMIC_RECOVERY")
        save(path, dict(store, approvals=[approval, dict(approval, approval_ref="wrong", mode="LIVE")]))
        assert request(env, "funding_view", scope)["approvals"] == ["match"]
        save(path, dict(store, approvals=[approval, dict(approval, approval_ref="second")]))
        assert request(env, "funding_view", scope)["approvals"] == ["match", "second"]
        form = dict(action="paper_recovery", approval_id="second", reason="local recovery check")
        review = request(env, "funding_preview", dict(scope, input=form))
        args = dict(scope, review_id=review["review_id"], digest=review["digest"])
        result = request(env, "funding_confirm", args)
        assert result["stage"] == "DURABLE" and "STOP=TRUE" in result["message"], result
        assert request(env, "funding_confirm", args) == result
        assert request(env, "funding_view", scope)["approvals"] == ["match"]
        after = control()
        for field in ("stopped", "gateway_stopped", "gateway_auth_generation", "send_control", "gateway_sent"):
            assert before[field] == after[field], field
        assert read(path)["approvals"][1]["consumed_by_command"] == review["review_id"]
        print("PASS desktop economic recovery, zero/one/two approvals, one debit, STOP and send state unchanged")


def arm(lane, execution):
    svc = read(lane / "service.json")
    env, scope = environment(lane)
    grants = Path(env["MYRMEON_MCP_GRANT_FILE"])
    binding = {k: execution[k] for k in ("execution_id", "manifest_digest", "program_digest")}
    grant = dict(grant_id="prepared", scopes=["execute_once"], expires_at_ns=execution["expires_at_ns"],
                 single_contract=dict(binding, lane=svc["timeline"]))
    values = dict(read(grants), grants=[grant])
    form = dict(action="paper_once", execution_id=execution["execution_id"])
    request(env, "funding_preview", dict(scope, input=form), denied="FUNDING_ACTION_DENIED")
    save(grants, values)
    view = request(env, "funding_view", scope)
    assert view["contracts"] == [execution["execution_id"]], view["blocked_reasons"]
    assert view["paper_fixed_cap"] == svc["capital"]["cap"]
    assert view["manual_free"] is None and not view["missing_evidence"]
    assert "CAPITAL_UNAVAILABLE" not in view["blocked_reasons"]
    review = request(env, "funding_preview", dict(scope, input=form))
    assert review["changes"]["target_quantity"] == "1"
    assert "program_digest" not in json.dumps(review)
    args = dict(scope, review_id=review["review_id"], digest=review["digest"])
    result = request(env, "funding_confirm", args)
    assert result["stage"] in ("PENDING", "DURABLE"), result
    query = dict(scope, operation_id=review["review_id"])
    def decided():
        status = request(env, "funding_view", query)["operation"]
        return status if status["stage"] == "DURABLE" else None
    receipt = until(decided, "durable desktop decision")
    assert receipt["message"] == "DECIDED" and request(env, "funding_confirm", args) == receipt
    save(grants, dict(values, grants=[]))
    assert request(env, "funding_status", query) == receipt
    request(env, "funding_preview", dict(scope, input=form), denied="FUNDING_ACTION_DENIED")
    assert not request(env, "funding_view", scope)["contracts"]
    print("PASS desktop denied ungranted execution, armed once, queried decision and replayed original ID", flush=True)
    return cli["native"]("myrmeon-control", "--config", lane / "control.json", "--action", "status")["single_execution"]


def managed(lane, params):
    env, scope = environment(lane)
    examples = Path(env["MYRMEON_DESKTOP_ROOT"]) / "bin" / "examples"
    examples.mkdir()
    shutil.copy2(cli["native"].__globals__["binary"]("examples/validate_strategy_manifest"), examples)
    view = request(env, "funding_view", scope)
    book, = view["books"]
    action = params["action"]
    assert set(book["allowed_actions"]) == {"contract_check", action}, book["allowed_actions"]
    once = action == "paper_once"
    kind = "SINGLE_EXECUTION" if once else "CONTINUOUS"
    wrong = dict(params, action="paper_activate" if once else "paper_once")
    request(env, "funding_preview", dict(scope, input=wrong), denied="FUNDING_ACTION_DENIED")
    for form in (dict(params, action="contract_check", contract_kind=kind), params):
        review = request(env, "funding_preview", dict(scope, input=form))
        assert review["changes"]["check"] == "PREFLIGHTED"
        assert review["changes"]["target_quantity"] == "1"
        assert "program_digest" not in json.dumps(review)
        confirm = dict(scope, review_id=review["review_id"], digest=review["digest"])
        result = request(env, "funding_confirm", confirm)
        assert result["stage"] in ("PENDING", "DURABLE"), result
        if form["action"] == "contract_check":
            assert result["message"] == "CONTRACT_CHECKED"
            assert not request(env, "funding_view", scope)["books"][0].get("contract")
    query = dict(scope, operation_id=review["review_id"])
    def ready():
        status = request(env, "funding_status", query)
        expected = "DECIDED" if once else "CONTRACT_WORKER_READY"
        return status if status["stage"] == "DURABLE" and status.get("message") == expected else None
    status = until(ready, "desktop contract and worker status")
    assert request(env, "funding_confirm", confirm) == status
    assert not request(env, "funding_view", scope)["books"][0]["allowed_actions"]
    print("PASS desktop", kind, "refusal, check, confirm, status and original-ID replay", flush=True)
    return read(lane / ".desktop-funding" / (review["review_id"] + ".review.json"))["plan"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--suite", choices=["all", "prepared", "managed", "recovery"], default="all")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="desktop-paper-") as path:
        root = Path(path)
        with database(root, args.pg_bin.resolve()), patch.dict(cli["prepare"].__globals__,
                binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            if args.suite in ("all", "prepared"):
                check(root, desktop_arm=arm)
            if args.suite in ("all", "recovery"):
                recovery(root)
            if args.suite in ("all", "managed"):
                from check_paper_capital import check as capital_check
                folder = root / "managed"
                folder.mkdir()
                save(folder / "test.json", read(root / "test.json"))
                for once in (True, False):
                    capital_check(folder, once, desktop_submit=managed)
