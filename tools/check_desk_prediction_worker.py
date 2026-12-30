"""Exercise a single Python GTC decision through the controlled Polymarket desk."""
import argparse
from hashlib import sha256
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
import uuid

from check_r1_acceptance import Fixture, peer_events, peer_posts
from check_supervised_execution import EXE, ROOT, cli, database, save
from check_supervised_retirement import wait_for


def on_event(frame):
    if frame.get("event") is not None:
        return {}
    if frame.get("state") == "sent":
        return {"shares": "0"}
    frame["state"] = "sent"
    return {"shares": "5"}


def stage(fixture, expiry):
    import inspect
    with patch.object(sys, "path", [str(ROOT / "desktop/bridge"), str(ROOT / "mcp"), *sys.path]):
        from operator_live import PersonalOperator
    source = inspect.getsource(on_event).encode()
    digest = sha256(source).hexdigest()
    callback = dict(kind="CUSTOM_STRATEGY", name="five_shares", version=1, language="PYTHON",
                    events=True, inputs={}, outputs=["shares"], source_sha256=digest)
    order = dict(kind="PLACE_NATIVE", side="BUY", native_order=dict(order_type="GTC"),
                 quantity=dict(kind="STRATEGY_OUTPUT", name="shares"), price=dict(kind="CONST", value="0.02"))
    spec = cli["compose"]("five", fixture.scope, fixture.binding,
                          [dict(id=name, when=dict(kind="ALWAYS"), action=action)
                           for name, action in (("decide", callback), ("enter", order))])
    with patch.dict(cli["native"].__globals__, binary=lambda name: fixture.bins / (name + EXE)):
        result = cli["native"]("myrmeon-replay", "--research", request=dict(spec, action="compose", python_worker=True))
        assert result["ok"], result.get("validation")
        payload = dict(strategy_request=result["request"], grant_id="one", grant_generation=1, command_id="activate",
                       allocation_id="a", contract_id="c", generation=1, expires_at_ms=expiry, kind="CONTINUOUS")
        command = cli["capital_contract"](payload, "LIVE_CONTROLLED", desk_limits=dict(max_order="1"))
    profile = SimpleNamespace(root=fixture.out / "local", program=ROOT)
    (profile.root / "strategies").mkdir(parents=True)
    (profile.root / "strategies" / (digest + ".py")).write_bytes(source)
    PersonalOperator.callback_profile(profile, callback, lane=fixture.out)
    return dict(command, action="ACTIVATE_CONTRACT")


def exercise(fixture):
    out, svc = fixture.out, fixture.svc
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "POLYMARKET_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"].startswith("127.0.0.1:")
    svc["limits"]["min_order_notional"] = "0"
    save(out / "service.json", svc)
    control = str(out / "control.json")

    def call(request):
        save(out / "testcmd.json", request)
        return fixture.control("--config", control, "--action", "capital", "--principal", "private-operator",
                               "--request", str(out / "testcmd.json"), "--command-id", uuid.uuid4().hex)

    now = time.time_ns() // 1_000_000
    expiry = now + 600_000
    command = stage(fixture, expiry - 60_000)
    fixture.start()
    fixture.await_watch()
    fixture.start_reader()
    task = dict(max_principal="1", allow_rotation=False, allow_additional_principal=False, strategies=["five"])
    terms = dict(grant_id="one", principal_limit="1", instruments=[fixture.instrument], tasks=dict(test=task))
    grant = cli["desk_authorization_plan"](svc, call(dict(action="STATUS")), command_id="start",
                                            expires_at_ms=expiry, now_ms=now, terms=terms)["request"]
    member = dict(service_config=str(out / "service.json"), control_config=control, principal="private-operator",
                  account_id=fixture.account, credential_revision=1, product="PREDICTION_CLAIM", venue="polymarket",
                  instrument=fixture.instrument, asset="pUSD", request=grant)
    bundle = dict(batch_id="one", asset_limits={"pUSD": "1"}, lanes=[member])
    assert fixture.control("capital", "grant", data=bundle)["status"] == "OK"
    plan = cli["desk_principal_plan"](svc, call(dict(action="STATUS")), action="ALLOCATE", command_id="draw",
                                     allocation_id="a", strategy_id="five", amount="1",
                                     allow_additional_principal=False, task_id="test")
    assert call(cli["desk_principal_confirmation"](plan, plan["review_sha256"]))["status"] == "DURABLE"
    review = call(dict(action="PREFLIGHT", command=command))
    assert review["status"] == "PREFLIGHTED" and not peer_posts(out)
    confirm = dict(action="CONFIRM_CONTRACT", command=command, review_sha256=review["review_sha256"])
    assert call(confirm)["status"] == "DURABLE"
    wait_for(lambda: fixture.activity()["orders"], lambda rows: rows and rows[0]["state"] == "ACKED", seconds=15)
    time.sleep(2)
    wire, = [event["wire"] for event in peer_events(out) if "post" in event]
    assert (wire["tokenId"], wire["makerAmount"], wire["takerAmount"]) == ("512", "100000", "5000000")
    order, = fixture.activity()["orders"]
    assert (order["_strategy_id"], order["quantity"], order["price"], order["state"]) == ("five", "5", "0.02", "ACKED")
    print("PASS Python cash contract, one signed GTC request and one acknowledged order")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    args = parser.parse_args()
    scenario = dict(wire_amounts=[["100000", "5000000"]], allocation_amount="20", bid_price="0.01", ask_price="0.03")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        with database(root, args.pg_bin):
            fixture = Fixture(root, args.bin_dir.resolve(), args.pg_bin, scenario, "custom").build()
            try:
                exercise(fixture)
            finally:
                fixture.close()
