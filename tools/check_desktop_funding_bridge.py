"""Exercise the desktop stdio bridge against a disposable controlled spot owner, Journal and loopback peer."""
import argparse
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

from check_desk_funding import EXE, Peer, Retirement, database, read, supervised, wait_for
from check_personal_contract import FixtureProcess
from check_strategy_paper import ROOT


def bridge_environment(out, env, bins):
    # The desktop loads its runtime from scripts/ and resolves the control binary
    # next to it. Keep the checkout and any installed desktop entirely separate.
    program = out / "desktop-program"
    state = out / "desktop-state"
    state.mkdir()
    (program / "scripts").mkdir(parents=True)
    (program / "bin").mkdir()
    (program / "mcp").mkdir()
    for module in ("myrmeon_mcp_ledger.py", "myrmeon_mcp_proc.py"):
        shutil.copyfile(ROOT / "mcp" / module, program / "mcp" / module)
    shutil.copyfile(ROOT / "release/runtime/Myrmeon.py", program / "scripts/Myrmeon.py")
    shutil.copy2(bins / ("myrmeon-control" + EXE), program / "bin")
    profile = out / "isolated"
    assert all(Path(env[k]) == profile for k in ("LOCALAPPDATA", "XDG_DATA_HOME"))
    return dict({k: v for k, v in env.items() if not k.startswith("MYRMEON_")},
                MYRMEON_DESKTOP_ROOT=str(program), MYRMEON_DESKTOP_CONFIG_ROOT=str(state),
                MYRMEON_DESKTOP_STATE=str(state), MYRMEON_MCP_CONTROL_CONFIG=str(out / "control.json"),
                MYRMEON_DATA_ROOT=str(state / "data"), APPDATA=str(state), USERPROFILE=str(state), HOME=str(state))


def request(env, method, params, *, denied=None):
    # One fresh bridge per call also checks that confirmation and status survive
    # a renderer disconnect. Never print the private configuration or raw reply.
    line = json.dumps(dict(id=1, method=method, params=params)) + "\n"
    proc = subprocess.run([sys.executable, "-I", "-B", "-u", ROOT / "desktop/bridge/workbench_bridge.py"],
                          input=line, capture_output=True, text=True, encoding="utf-8", timeout=45,
                          env=env, check=True, cwd=env["MYRMEON_DESKTOP_ROOT"])
    ready, reply = map(json.loads, proc.stdout.splitlines())
    assert ready["event"] == "ready" and ready["schema"] == "workbench-api/1" and reply["id"] == 1
    code = reply.get("error", {}).get("code")
    if denied is not None:
        assert reply["ok"] is False and code == denied and "result" not in reply, (method, code, denied)
        return
    assert reply["ok"] is True, (method, code)
    return reply["result"]


def exercise(out, env, db, peer, control, policies):
    svc = read(out / "service.json")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"] == peer.address and peer.address.startswith("127.0.0.1:")
    assert not svc["execution_authorizations"] and not peer.submitted
    account = svc["domain"]["account"]
    assert account.startswith("fixture-")
    scope = dict(account_id=account, environment="live")
    first, = request(env, "personal.accounts", {})["accounts"]
    assert first["account_id"] == account and first["environment"] == "LIVE_CONTROLLED"

    # A second configured fixture is a valid catalogue identity, but does not
    # own this lane. Neither a foreign account nor a delegated context may act.
    other = "fixture-other"
    put = dict(action="put", expected_revision=0, command_id="other", account_id=other, venue="binance",
               product="SPOT", environment="LIVE_CONTROLLED", signature_type="HMAC_SHA256", account_scope="7820",
               credentials=dict(api_key="fixture-" + secrets.token_hex(8), hmac_secret="fixture-" + secrets.token_hex(24)))
    assert control("credentials", "apply", data=put)["account"]["verification"] == "NOT_TESTED"

    def rpc(method, **params):
        return request(env, "funding_" + method, dict(scope, **params))

    def journal():
        cursor = db.cursor()
        cursor.execute("""SELECT COALESCE(payload->'payload'->'command'->>'command_id',
                                          payload->'payload'->>'command_id')
                          FROM myrmeon_journal.journal_events
                          WHERE stream_id=%s AND (event_type='CAPITAL_MANAGEMENT_INSTALLED'
                            OR (event_type='RISK_PROTECTION_CHANGED'
                                AND payload->'payload'->>'command_id' IS NOT NULL))""",
                       ("domain:" + svc["domain"]["domain_id"],))
        return sorted(row[0] for row in cursor.fetchall())

    ceiling = 2000

    def balances(expected):
        view = wait_for(lambda: rpc("view"), lambda v: v["stage"] == "READY"
                        and "RECONCILE_REQUIRED" not in v["blocked_reasons"])
        total = sum(expected.values())
        assert view["manual_free"] == str(10000 - total) and view["managed_principal"] == str(total)
        assert view["grant"]["remaining"] == str(ceiling - total) and view["in_transit"] == "0"
        assert {b["strategy_id"]: b["free"] for b in view["books"]} == {k: str(v) for k, v in expected.items()}
        assert not peer.submitted
        return view

    commands = []

    def apply(action, expected, **terms):
        nonlocal ceiling
        info = rpc("preview", input=dict(action=action, **terms))
        identity = info["review_id"]
        assert info["action"] == action and identity not in commands and journal() == sorted(commands)
        ref = dict(review_id=identity, digest=info["digest"])
        if action == "authorize":
            request(env, "funding_confirm", dict(scope, **ref, account_id=other), denied="FUNDING_BINDING_INVALID")
            for key in ("MYRMEON_MCP_CAPITAL_CAPABILITY_FILE", "MYRMEON_OPERATOR_ROOT"):
                request(dict(env, **{key: str(out / "isolated")}), "funding_confirm", dict(scope, **ref),
                        denied="FUNDING_OPERATOR_REQUIRED")
            request(env, "funding_confirm", dict(scope, **ref, amount="1"), denied="FUNDING_INPUT_INVALID")
            request(env, "funding_confirm", dict(scope, review_id=identity, digest="0"*64),
                    denied="FUNDING_REVIEW_MISMATCH")
            assert "grant" not in rpc("view") and journal() == []
            print("PASS wrong account, delegated context, sealed profile, extra amount and wrong digest refused")
        if action == "renew":
            changes = info["changes"]
            assert changes["previous_max_principal"] == str(ceiling)
            assert changes["max_principal"] == terms["max_principal"] and changes["committed"] == "800"
            assert balances(expected)["grant"]["remaining"] == str(ceiling - 800)
            ceiling = int(terms["max_principal"])
        result = rpc("confirm", **ref)
        assert result["stage"] in ("DURABLE", "PENDING"), (action, result["stage"], result.get("message"))
        # Simulate loss of the local result, retaining the attempt and the original
        # review. Both status and a second confirm must now consult native receipts.
        cache = out / ".desktop-funding" / (identity + ".result.json")
        cache.rename(cache.with_suffix(".held"))
        receipt = wait_for(lambda: rpc("status", operation_id=identity), lambda row: row["stage"] == "DURABLE")
        again = rpc("confirm", **ref)
        for row in (result, receipt, again):
            assert row["operation_id"] == identity and row["command_ids"] == [identity] and row["action"] == action
        assert again["stage"] == "DURABLE"
        commands.append(identity)
        assert journal() == sorted(commands)
        view = balances(expected)
        print("PASS", action, "DURABLE, native receipt and repeat confirmation match, manual", view["manual_free"], flush=True)
        return view

    initial = rpc("view")
    assert "authorize" in initial["allowed_actions"] and not initial["books"] and "grant" not in initial
    assert journal() == []
    apply("authorize", {}, grant_id="desk-test", max_principal="2000", task_id="trend", task_limit="2000",
          strategy_ids=["A", "B", "C"], allow_additional_principal=True,
          allow_rotation=True, expires_at_ms=str(time.time_ns() // 1_000_000 + 1_800_000))
    allocate = dict(allocation_id="a", strategy_id="A", task_id="trend", amount="800", allow_additional_principal=True)
    for bad in (dict(amount="2000.00000001"), dict(strategy_id="D"), dict(task_id="other")):
        request(env, "funding_preview", dict(scope, input=dict(allocate, action="allocate", **bad)),
                denied="FUNDING_PLAN_BLOCKED")
    assert journal() == commands
    balances({})
    print("PASS over-limit, unapproved strategy and foreign task refused without a posting")
    prior = apply("allocate", {"A": 800}, **allocate)
    assert "renew" in prior["allowed_actions"]
    expiry = int(prior["grant"]["expires_at_ms"])
    after = apply("renew", {"A": 800}, max_principal="3000", expires_at_ms=str(expiry))
    assert after["grant"]["expires_at_ms"] == prior["grant"]["expires_at_ms"]
    after = apply("renew", {"A": 800}, max_principal="2000", expires_at_ms=str(expiry+1000))
    assert int(after["grant"]["expires_at_ms"]) == expiry + 1000
    after = apply("renew", {"A": 800}, max_principal="2000", expires_at_ms=str(expiry-1000),
                  task_limits={"trend":"1500"})
    assert int(after["grant"]["expires_at_ms"]) == expiry - 1000
    print("PASS budget increase, decrease, shorter term and explicit task ceiling changed no balances")
    apply("add", {"A": 1000}, allocation_id="a", amount="200")
    apply("return", {"A": 800}, allocation_id="a", amount="200")
    split = [dict(strategy_id=s, allocation_id=s.lower(), amount=n, allow_additional_principal=(s == "C"))
             for s, n in (("B", "300"), ("C", "500"))]
    books = {"A": 0, "B": 300, "C": 500}
    apply("split", books, allocation_id="a", allocations=split)
    books = {"A": 0, "B": 250, "C": 550}
    apply("split", books, allocation_id="b", allocations=[dict(split[1], amount="50")])
    print("PASS transfer to an existing book under the same task without a new draw")
    if policies:
        risk = dict(allocation_id="c", strategy_id="C", metric="daily_loss", reason="controlled spot review")
        for limit in ("100", "90", "110"):
            view = apply("risk_set", books, value=limit, **risk)
            assert next(b for b in view["books"] if b["strategy_id"] == "C")["risk"]["daily_loss"] == limit
        view = apply("risk_disable", books, **risk)
        assert "daily_loss" not in next(b for b in view["books"] if b["strategy_id"] == "C")["risk"]
        print("PASS owner tightened, raised and disabled the selected threshold")
    apply("return", {"A": 0, "B": 0, "C": 550}, allocation_id="b", amount="250")
    apply("return", {"A": 0, "B": 0, "C": 0}, allocation_id="c", amount="550")
    assert not peer.submitted
    print("PASS original 10000 restored, zero orders")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path, help="Controlled debug binaries")
    parser.add_argument("pg_bin", type=Path, help="PostgreSQL bin directory containing initdb and pg_ctl")
    parser.add_argument("--policies", action="store_true", help="Include strategy loss limits")
    parser.set_defaults(personal=True, pool_fixture=True,
                        second_spot=False, supervised_reader=True, full_desk=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Run with assertions enabled")
    args.bin_dir = args.bin_dir.resolve(strict=True)
    retirement = Retirement("flat")
    retirement.peer = Peer
    clean = {k: v for k, v in os.environ.items() if not k.startswith("MYRMEON_")}
    with patch.dict(os.environ, clean, clear=True), tempfile.TemporaryDirectory() as folder, patch.object(subprocess, "Popen", FixtureProcess):
        root = Path(folder).resolve()
        with database(root, args.pg_bin.resolve(strict=True)) as db:
            with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, _, _, _, control, env):
                exercise(out, bridge_environment(out, env, args.bin_dir), db, peer, control, args.policies)


if __name__ == "__main__":
    main()
