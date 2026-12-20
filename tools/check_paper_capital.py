"""Paper-only bridge and real service/Worker/simulator probe using a disposable Journal."""
import argparse
import json
import os
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch

from check_prepared_paper_once import ROOT, EXE, cli, database, peers, read, save, until

sys.path.insert(0, str(ROOT / "desktop/bridge"))
import funding_paper
from funding_bridge import _digest


def check(root, once, *, desktop_submit=None, fixture_seconds=90):
    native = cli["native"]
    strategy = "example-paper"
    lane = root / ("once" if once else "continuous")
    spec = read(ROOT / "release/templates/paper-spot.lane.json")
    spec["service"].update(allocations=[], recovery=dict(ordinary_paper_restart=True))
    spec["managed_strategies"] = []
    save(root / "spec.json", spec)
    prepared = cli["prepare"](SimpleNamespace(lane=lane, spec=root / "spec.json", pg_config=root / "test.json",
                                             strategy_request=None))
    assert "paper_compose" not in prepared
    svc = read(lane / "service.json")
    principal = spec["principal"]
    scope = {k: svc["domain"][k] for k in ("venue", "product", "instrument")}
    binding = next(b for b in prepared["reader_bindings"] if b["channel"] == "BOOK_DELTA")
    rule = cli["rule"]("target", {"kind": "ALWAYS"}, "1")
    compose = cli["compose"](strategy, scope, binding, [rule])
    composed = native("myrmeon-replay", "--research", request=dict(compose, action="compose"))
    assert composed["ok"], composed["validation"].get("errors")
    artifact = composed["request"]
    hashes = {v["name"]: v["sha256"] for v in composed["validation"]["digests"]["values"]}
    grant = dict(grant_id=lane.name, grant_generation=1)
    current = time.time_ns()
    expiry = current // 1_000_000 + fixture_seconds * 1000
    binding = _digest(svc)
    authority = dict(**grant, action="AUTHORIZE", command_id="authorize",
                     principal_limit="500", instruments=[scope["instrument"]], expires_at_ms=expiry,
                     max_reinvest_bps=0,
                     task_limits={key: dict(max_principal="250", allow_additional_principal=False)
                                  for key in ("task", "other-task")})
    allocation = dict(**grant, action="ALLOCATE", command_id="allocate", strategy_id=strategy,
                      task_id="task", allocation_id="book", amount="250", allow_additional_principal=False)
    approval = dict(mode="PAPER", principal=principal, used=False, service_sha256=binding,
                    approved_by="isolated-test-operator", expires_at_ns=current + (fixture_seconds + 30) * 1_000_000_000)
    member = dict(service_config=str(lane / "service.json"), control_config=str(lane / "control.json"),
                  account_id=svc["domain"]["account"], asset=svc["quote"], paper_service_sha256=binding,
                  principal=principal, **scope)
    allocate = dict(**approval, scope="capital_manage", action="capital_allocate",
                    approval_ref="posting-review", command=allocation)
    activate = dict(**approval, **grant, scope="capital_use", strategy_id=strategy, allocation_id="book",
                    action="submit_single_contract" if once else "capital_activate_contract",
                    approval_ref="contract-review", manifest=artifact["manifest"], program=artifact["program"],
                    manifest_digest=hashes["manifest"], program_digest=hashes["program"])
    params = dict(action="paper_once" if once else "paper_activate", allocation_id="book",
                  strategy_id=strategy, expires_at_ms=str(expiry - 1000))
    tape = lane / "venue-tape.jsonl"

    def approvals(*rows):
        save(lane / "approvals.json", dict(schema="myrmeon-mcp-approvals/1", approvals=rows))

    def control(*args, **kwargs):
        return native("myrmeon-control", *args, **kwargs)

    def capital(command):
        save(root / "request.json", command)
        return control("--config", lane / "control.json", "--action", "capital", "--principal", principal,
                       "--request", root / "request.json")

    bridge = SimpleNamespace(_paper_lane=lambda _: (lane, lane / "control.json", dict(principal=principal), svc),
                             _control=control, BridgeFault=RuntimeError)

    def context():
        with patch.object(funding_paper, "runtime_cli", return_value=SimpleNamespace(**cli)):
            return funding_paper.resolve(bridge, lane.name)

    with patch.dict(os.environ, LOCALAPPDATA=str(root), XDG_DATA_HOME=str(root)), peers(lane, ["venue", "journal", "service", "reader"]):
        assert capital(dict(action="STATUS"))["status"] == "UNBOUND"
        approvals(activate)
        def issue(**change):
            return control("capital", "grant", request=dict(batch_id=grant["grant_id"], asset_limits={"USDT":"500"},
                lanes=[dict(member, request=authority, **change)]))

        with patch.dict(os.environ, MYRMEON_AGENT_CONTROL="1"):
            try:
                issue()
            except ValueError as error:
                assert "PAPER_CAPITAL_OPERATOR_REQUIRED" in str(error), error
            else:
                raise AssertionError("agent granted Paper funds")
        for bad in (dict(principal="other"), dict(paper_service_sha256="0"*64), dict(credential_revision=1)):
            try:
                issue(**bad)
            except ValueError:
                continue
            raise AssertionError("invalid grant binding accepted")
        for change in (dict(allocations=[dict(asset="USDT", strategy=strategy, amount="5")]),
                       dict(strategy_management=dict(svc["strategy_management"], managed_strategies=[strategy])),
                       dict(recovery=dict(svc["recovery"], ordinary_paper_restart=False)),
                       dict(recovery=dict(svc["recovery"], pg=dict(svc["recovery"]["pg"], host="192.0.2.1"))),
                       dict(venue=dict(svc["venue"], addr="192.0.2.1:1"))):
            bad = dict(svc, **change)
            save(root / "bad.json", bad)
            try:
                issue(service_config=str(root / "bad.json"), paper_service_sha256=_digest(bad))
            except ValueError as error:
                assert "PAPER_CAPITAL_OWNER_REQUIRED" in str(error), error
            else:
                raise AssertionError("ineligible service accepted")
        assert capital(dict(action="STATUS"))["status"] == "UNBOUND"
        result = issue()
        assert result["status"] == "OK" and result["members"][0]["reply"]["status"] == "DURABLE", result
        assert capital(allocation)["status"] == "BLOCKED"
        assert not capital(dict(action="STATUS"))["capital"]["allocations"]
        approvals(allocate, activate)
        with patch.dict(os.environ, MYRMEON_AGENT_CONTROL="1"):
            try:
                capital(allocation)
            except ValueError as error:
                assert "local operator" in str(error), error
            else:
                raise AssertionError("agent allocated Paper funds")
        assert capital(dict(allocation, amount="200"))["status"] == "BLOCKED"
        assert capital(allocation)["status"] == "DURABLE"
        ctx = context()
        assert ctx["paper_book_actions"] == {"book": ["contract_check", params["action"]]}
        kind = "SINGLE_EXECUTION" if once else "CONTINUOUS"
        reviewed, _ = funding_paper.build(ctx, dict(params, action="contract_check", contract_kind=kind),
                                          "check", expiry)
        assert funding_paper.submit(ctx, reviewed)["message"] == "CONTRACT_CHECKED"
        assert not capital(dict(action="STATUS"))["capital"]["contracts"]
        if not desktop_submit:
            other = dict(allocation, command_id="second", strategy_id="second", allocation_id="other")
            approvals(allocate, activate, dict(allocate, approval_ref="other-review", command=other))
            assert capital(other)["status"] == "BLOCKED"
            other = dict(other, command_id="other-task", task_id="other-task")
            approvals(allocate, activate, dict(allocate, approval_ref="other-task-review", command=other))
            posted = capital(other)
            assert posted["status"] == "DURABLE", posted
            assert capital(reviewed["command"])["status"] == "BLOCKED"
            ctx = context()
        plan, _ = funding_paper.build(ctx, params, "launch", expiry)
        command = plan["command"]
        contract = command["contract"]
        wrong = dict(contract, kind="CONTINUOUS" if once else "SINGLE_EXECUTION",
                     execution_id=None if once else "launch")
        for bad in [wrong, dict(contract, expires_at_ms=expiry - 2000),
                    dict(contract, expires_at_ms=current // 1_000_000)]:
            assert capital(dict(command, contract=bad))["status"] == "BLOCKED"
        approvals(allocate, activate, activate)
        assert capital(command)["status"] == "BLOCKED"
        for bad in [dict(activate, used=True), dict(activate, mode="LIVE"),
                    dict(activate, approval_ref="changed"), dict(activate, principal="another"),
                    dict(activate, expires_at_ns=1), dict(activate, service_sha256="0"*64)]:
            approvals(allocate, bad)
            assert capital(command)["status"] == "BLOCKED"
        approvals(allocate, activate)
        assert not tape.exists() or not tape.stat().st_size
        if desktop_submit:
            plan = desktop_submit(lane, params)
            command = plan["command"]
            contract = command["contract"]
            answer = capital(command)
        else:
            answer = funding_paper.submit(context(), plan)
        assert answer["status"] == "DURABLE", answer
        assert capital(command)["receipt"] == answer["receipt"]
        until(lambda: any(w["worker_ready"] for w in capital(dict(action="STATUS"))["workers"]), "worker ready")
        until(lambda: tape.exists() and tape.stat().st_size, "simulated fill")
        time.sleep(.5)
        fills = [json.loads(line)["payload"] for line in tape.read_bytes().splitlines()]
        assert [(f["side"], f["qty"], f["price"]) for f in fills] == [("BUY", "1", "101")], fills
        assert funding_paper.status(context(), plan)["status"] == "DURABLE"
        original = tape.read_bytes()
        print("PASS", kind, "separate approvals, preflight, activation, Worker, simulated fill and redelivery")

    with patch.dict(os.environ, LOCALAPPDATA=str(root), XDG_DATA_HOME=str(root)), peers(lane, ["venue", "journal", "service"]):
        restored = capital(dict(action="STATUS"))
        assert not restored["workers"] and restored["capital"]["contracts"] == [dict(contract, **grant)]
        assert capital(command)["receipt"] == answer["receipt"]
        revoke = dict(**grant, action="REVOKE", command_id="revoke")
        result = control("capital", "revoke", request=dict(member, request=revoke))
        assert result["status"] == "OK", result
        assert capital(dict(action="STATUS"))["capital"]["grant"]["revoked"] is True
        assert tape.read_bytes() == original
        print("PASS", kind, "writer restart without Worker relaunch")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="paper-capital-") as path:
        root = Path(path)
        with database(root, args.pg_bin.resolve()), patch.dict(cli["prepare"].__globals__,
                binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            check(root, True)
            check(root, False)
