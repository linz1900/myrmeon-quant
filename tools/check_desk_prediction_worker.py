"""Exercise the ordinary controlled prediction desk with registered synthetic credentials."""
import argparse
import json
import subprocess
from hashlib import sha256
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
import uuid

from check_r1_acceptance import Fixture, peer_events, peer_posts, read
from check_supervised_execution import EXE, ROOT, cli, database, save
from check_supervised_retirement import wait_for


def on_event(frame):
    if frame.get("event") is not None:
        return {}
    if frame.get("state") == "sent":
        return {"shares": "0"}
    frame["state"] = "sent"
    return {"shares": "5"}


def stage(fixture, expiry, owner="five", *, account=False, addition=None):
    import inspect
    with patch.object(sys, "path", [str(ROOT / "desktop/bridge"), str(ROOT / "mcp"), *sys.path]):
        from operator_live import PersonalOperator
    source = inspect.getsource(on_event).encode()
    digest = sha256(source).hexdigest()
    callback = dict(kind="CUSTOM_STRATEGY", name="five_shares", version=1, language="PYTHON",
                    events=True, inputs={}, outputs=["shares"], source_sha256=digest)
    order = dict(kind="PLACE_NATIVE", side="BUY", native_order=dict(order_type="GTC"),
                 quantity=dict(kind="STRATEGY_OUTPUT", name="shares"), price=dict(kind="CONST", value="0.02"))
    spec = cli["compose"](owner, fixture.scope, fixture.binding,
                          [dict(id=name, when=dict(kind="ALWAYS"), action=action)
                           for name, action in (("decide", callback), ("enter", order))])
    with patch.dict(cli["native"].__globals__, binary=lambda name: fixture.bins / (name + EXE)):
        result = cli["native"]("myrmeon-replay", "--research", request=dict(spec, action="compose", python_worker=True))
        assert result["ok"], result.get("validation")
        payload = dict(strategy_request=result["request"], grant_id="one", grant_generation=1, command_id="activate-" + owner if account else "activate",
                       allocation_id="a-" + owner if account else "a", contract_id="c-" + owner if account else "c",
                       generation=1, expires_at_ms=expiry, kind="CONTINUOUS")
        command = cli["capital_contract"](payload, "LIVE_CONTROLLED", desk_limits=dict(max_order="1"),
                                          account_task="test" if account else None,
                                          add_strategy_grant_sha256=addition)
    profile = SimpleNamespace(root=fixture.out / "local", program=ROOT)
    (profile.root / "strategies").mkdir(parents=True, exist_ok=True)
    (profile.root / "strategies" / (digest + ".py")).write_bytes(source)
    if not getattr(fixture, "desktop_python", None):
        PersonalOperator.callback_profile(profile, callback, lane=fixture.out)
    else:
        # The controller uses the test environment. Only the packaged callback
        # profile writer needs the supported Windows desktop interpreter.
        writer = """
import json, sys
from pathlib import Path
from types import SimpleNamespace
assert sys.flags.isolated and sys.version_info[:2] == (3, 12)
program, lane = map(Path, sys.argv[1:])
sys.path[:0] = [str(program / "desktop/bridge"), str(program / "mcp")]
from operator_live import PersonalOperator
action = json.load(sys.stdin)
folder = PersonalOperator.callback_profile(SimpleNamespace(root=lane / "local", program=program), action, lane=lane)
assert Path(json.loads((folder / "operator-profile.json").read_bytes())["python"]) == Path(sys.base_prefix) / "python.exe"
print("Desktop profile", sys.version.split()[0], flush=True)
"""
        subprocess.run([fixture.desktop_python, "-I", "-X", "utf8", "-B", "-c", writer, ROOT, fixture.out],
                       input=json.dumps(callback).encode(), check=True, timeout=15)
        folder = fixture.out / "callbacks" / digest
        assert (folder / "strategies" / (digest + ".py")).read_bytes() == source
        for name in ("myrmeon_callback_host.py", "myrmeon_strategy.py"):
            assert (folder / "program/tools/research" / name).read_bytes() == (ROOT / "tools/research" / name).read_bytes()
    return dict(command, action="ACTIVATE_CONTRACT")


def exercise(fixture, *, join=False):
    out, svc = fixture.out, fixture.svc
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "POLYMARKET_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"].startswith("127.0.0.1:")
    svc.pop("capital_fixture_authority_dir", None)
    svc["allow_auto_recovery"] = False
    assert "fixture_credentials" not in svc["venue"]
    assert svc["venue"]["polygon_rpc_addr"].startswith("127.0.0.1:")
    svc["limits"]["min_order_notional"] = "0"
    svc["account_policy"]["sources"]["min_order_notional"] = "EXPLICIT"
    save(out / "service.json", svc)
    control = str(out / "control.json")

    def call(request):
        save(out / "testcmd.json", request)
        return fixture.control("--config", control, "--action", "capital", "--principal", "private-operator",
                               "--request", str(out / "testcmd.json"), "--command-id", uuid.uuid4().hex)

    now = time.time_ns() // 1_000_000
    expiry = now + 600_000
    command = stage(fixture, expiry - 60_000, account=join)
    fixture.start()
    try:
        wait_for(lambda: (fixture.proc.poll(), fixture.account_watch()),
                 lambda step: step[0] is not None or step[1].get("trusted"), seconds=25)
        assert fixture.account_watch().get("trusted")
    except Exception:
        for name in ("supervisor", "service", "journal"):
            path = out / (name + ".log")
            if path.is_file():
                print(name, path.read_text(errors="replace")[-480:], flush=True)
        raise
    print("Fresh controlled wallet observation", flush=True)
    fixture.start_reader()
    task = dict(max_principal="1", allow_rotation=False, allow_additional_principal=False, strategies=["five"])
    terms = dict(grant_id="one", principal_limit="1", instruments=[fixture.instrument], tasks=dict(test=task))
    initial = call(dict(action="STATUS"))
    print("Owner status", initial.get("status"), sorted(initial), flush=True)
    assert initial["controlled_service_sha256"] == cli["_desk_digest"](svc)
    assert "desk_binding" not in initial and initial["controlled_desk_binding"] != cli["_desk_digest"](svc)
    grant = cli["desk_authorization_plan"](svc, initial, command_id="start",
                                            expires_at_ms=expiry, now_ms=now, terms=terms)["request"]
    member = dict(service_config=str(out / "service.json"), control_config=control, principal="private-operator",
                  account_id=fixture.account, credential_revision=1, product="PREDICTION_CLAIM", venue="polymarket",
                  instrument=fixture.instrument, asset="pUSD", request=grant)
    bundle = dict(batch_id="one", asset_limits={"pUSD": "1"}, lanes=[member])
    authority = fixture.control("capital", "grant", data=bundle)
    assert authority["status"] == "OK", authority.get("reason")
    active = call(dict(action="STATUS"))
    old = cli["_confirmed_desk_grant"](active, cli["_desk_binding"](svc, active))
    assert old["credential_binding"] == initial["controlled_desk_binding"] and not peer_posts(out)
    print("Verified private grant and local owner", flush=True)
    if not join:
        plan = cli["desk_principal_plan"](svc, active, action="ALLOCATE", command_id="draw",
                                         allocation_id="a", strategy_id="five", amount="1",
                                         allow_additional_principal=False, task_id="test")
        confirmation = cli["desk_principal_confirmation"](plan, plan["review_sha256"])
        wrong = call(dict(confirmation, review_sha256=old["credential_binding"]))
        assert wrong["status"] == "BLOCKED" and "DESK_PRINCIPAL_REVIEW_CHANGED" in wrong["reason"]
        assert call(dict(action="STATUS"))["capital"]["allocations"] == [] and not peer_posts(out)
        print("PASS mismatched principal confirmation rejected before allocation", flush=True)
        posted = call(confirmation)
        assert posted["status"] == "DURABLE", (posted.get("status"), posted.get("reason"), sorted(posted))
    review = call(dict(action="PREFLIGHT", command=command))
    assert review["status"] == "PREFLIGHTED" and not peer_posts(out), (review.get("status"), review.get("reason"))
    confirm = dict(action="CONFIRM_CONTRACT", command=command, review_sha256=review["review_sha256"])
    assert call(confirm)["status"] == "DURABLE"
    def wait_orders(count):
        try:
            def observe():
                workers = call(dict(action="STATUS"))["workers"]
                assert not any(w["error"] for w in workers), workers
                orders = fixture.activity()["orders"]
                if any(row["state"] == "PROVEN_NOT_SENT" for row in orders):
                    reasons = read(out / "service-status.json").get("gateway_not_sent", [])
                    raise AssertionError(("PROVEN_NOT_SENT", [(row["_strategy_id"], row["state"])
                                                              for row in orders], reasons))
                return orders
            wait_for(observe, lambda rows: len(rows) == count and all(r["state"] == "ACKED" for r in rows), seconds=18)
        except Exception:
            status = call(dict(action="STATUS"))
            print("Worker errors", [w.get("error") for w in status.get("workers", [])], flush=True)
            raise
    wait_orders(1)
    time.sleep(2)
    wire, = [event["wire"] for event in peer_events(out) if "post" in event]
    assert (wire["tokenId"], wire["makerAmount"], wire["takerAmount"]) == ("512", "100000", "5000000")
    order, = fixture.activity()["orders"]
    assert (order["_strategy_id"], order["quantity"], order["price"], order["state"]) == ("five", "5", "0.02", "ACKED")
    print("PASS Python cash contract, one signed GTC request and one acknowledged order", flush=True)
    if not join:
        return
    next_command = stage(fixture, expiry - 60_000, "second", account=True,
                         addition=cli["_desk_digest"](old))
    pre = call(dict(action="PREFLIGHT", command=next_command))
    assert pre["status"] == "PREFLIGHTED", (pre.get("status"), pre.get("reason"))
    # Require real intervening idle decisions. A fast confirmation in a
    # quiet gap would not exercise the original failure.
    observed = wait_for(lambda: call(dict(action="STATUS")),
                        lambda row: row["capital"]["source_balance"]["financial_revision"] > pre["financial_revision"],
                        seconds=8)
    assert observed["capital"]["grant"] == old and len(peer_posts(out)) == 1
    print("Review across idle decisions", pre["financial_revision"],
          observed["capital"]["source_balance"]["financial_revision"], flush=True)
    confirm = dict(action="CONFIRM_CONTRACT", command=next_command, review_sha256=pre["review_sha256"])
    for _ in range(2):
        reply = call(confirm)
        assert reply["status"] == "DURABLE", (reply.get("status"), reply.get("reason"))
    wait_orders(2)
    time.sleep(1)
    now = call(dict(action="STATUS"))
    assert len(now["workers"]) == 2 and all(w["worker_ready"] for w in now["workers"])
    expected = dict(old, principal_source=dict(old["principal_source"], strategies_by_task={"test":["five","second"]}))
    assert now["capital"]["grant"] == expected
    assert sorted((r["strategy_id"], r["principal"]) for r in now["capital"]["allocations"]) == [("five","0"),("second","0")]
    orders = fixture.activity()["orders"]
    assert sorted(r["_strategy_id"] for r in orders) == ["five", "second"]
    assert len(peer_posts(out)) == 2 and len({o["id"] for o in peer_posts(out)}) == 2
    assert all((r["state"],r["quantity"],r["price"]) == ("ACKED","5","0.02") for r in orders)
    print("PASS prediction desk, two zero-principal Workers, one grant addition after repeat confirmation, two peer orders")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.add_argument("--join", action="store_true")
    parser.add_argument("--desktop-python", type=Path)
    args = parser.parse_args()
    scenario = dict(wire_amounts=[["100000", "5000000"]], allocation_amount="20", bid_price="0.01", ask_price="0.03")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        with database(root, args.pg_bin):
            fixture = Fixture(root, args.bin_dir.resolve(), args.pg_bin, scenario, "custom").build()
            try:
                fixture.desktop_python = args.desktop_python
                exercise(fixture, join=args.join)
            finally:
                fixture.close()
