"""T24/T27. Native Live inspection against disposable synthetic approvals only.

python -B tests/launcher_native.py <bin-dir> <control-exe>
No server connections, online credential commands, or component launches.
"""
import argparse
from copy import deepcopy
import os
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "release/runtime"))
import Myrmeon as cli
from live_strategy_fixture import prediction_strategy


def make_lane(home, personal):
    account = dict(account_id="mock", revision=1)
    intent = dict(kind="SINGLE_EXECUTION", execution_id="fixture", capital="15", max_order="10",
                  order=dict(side="BUY", order_type="FAK", total_pusd="5", price="0.5"),
                  tick_size="0.01", fee_upper_bps=1000, asset_id="512", outcome="Yes",
                  market=dict(version="v2", id="101", conditionId="0x"+format(512, "064x"),
                              positionIds=["512", "513"], negRisk=False, outcomes='["Yes","No"]'))
    lane = home / ("personal" if personal else "static")
    args = argparse.Namespace(lane=lane, account="mock", strategy_request=None, spec=lane.with_suffix(".json"),
                              pg_config=home/"pg.json", manual_operator=True)
    expiry = 2_000_000_000_000_000_000
    with patch.object(cli, "live_account", return_value=account), patch.object(cli, "initial_collateral", return_value="20"):
        if personal:
            args.confirm, args.window, args.start, args.language, args.config_root = None, False, False, "en", home
            preview = cli.open_account(args, lane, intent, account, expiry)
            assert preview["status"] == "REVIEW_REQUIRED"
            lane = Path(preview["lane"])
        else:
            intent.pop("order")
            intent.pop("execution_id")
            intent["opening_budget"] = intent.pop("capital")
            intent.update(kind="CONTINUOUS", strategy=prediction_strategy(cli, intent["market"]))
            spec, worker = cli.connection_plan(intent, account, expiry)
            cli.manual_settings(spec, worker, None)
            cli.write(args.spec, spec)
            cli.write(home/spec["worker_request"], worker)
            args.single_execution_id = None
            assert "capital_management" not in cli.prepare(args)
    service = cli.document(lane/"service.json")
    assert "capital_management" not in service
    return lane, service


def exercise(home):
    for product in ("SPOT", "PERP"):
        account = dict(account_id="bi", revision=2, venue="binance", product=product)
        intent = dict(execution=dict(venue="binance", product=product, base="BTC", quote="USDT", instrument="BTCUSDT"))
        row = dict(ok=True, account_id="bi", credential_revision=2, venue="binance", product=product,
                   symbol="BTCUSDT", fee_upper_bps=10)
        with patch.object(cli, "native", return_value=row) as read:
            assert cli.binance_fee_basis(account, intent)["fee_upper_bps"] == 10
            read.assert_called_once_with("myrmeon-control", "credentials", "fees", "bi", "2", "BTCUSDT")
            row["fee_upper_bps"] = 8
            assert cli.binance_fee_basis(account, dict(intent, fee_upper_bps=10))["fee_upper_bps"] == 8
            for override in ({}, dict(symbol="ETHUSDT"), dict(credential_revision=1), dict(fee_upper_bps=False)):
                read.return_value = dict(row, **override)
                try:
                    cli.binance_fee_basis(account, dict(intent, fee_upper_bps=10 if override else 7))
                except ValueError:
                    continue
                raise AssertionError(override)
    sys.path.insert(0, str(root/"mcp"))
    import myrmeon_mcp_polymarket as public
    market = dict(id="101", conditionId="sample")
    row = dict(market, feesEnabled=True, feeSchedule=dict(rate="0.05", exponent=1))
    for ceiling in (None, 200, 500):
        intent = dict(kind="CONTINUOUS", strategy={}, market=market)
        if ceiling is not None:
            intent["fee_upper_bps"] = ceiling
        with patch.object(public, "read_public", return_value=(row, {})), patch.object(
            cli, "validated_live_request", return_value=({}, None)
        ), patch.object(cli, "_manual_market", side_effect=StopIteration) as prepare:
            try:
                cli.open_account(None, None, intent, {}, 0)
            except ValueError as error:
                assert ceiling == 200 and "exceeds the contract limit" in str(error)
            except StopIteration:
                assert ceiling != 200 and prepare.call_args.args[0]["fee_upper_bps"] == 500
            assert prepare.call_count == int(ceiling != 200)
    rejection = dict(status="REJECTED", reason="MARKET_FEE_EXCEEDS_ACCOUNT_POLICY")
    with patch.object(cli, "native", return_value=rejection):
        for operation, reply, expected in [
            ("PREVIEW", rejection, "fee rate exceeds"),
            ("PREVIEW", dict(rejection, request_id="other"), "mismatched"),
            ("SUBMIT", rejection, "mismatched"),
        ]:
            cli.native.return_value = reply
            try:
                cli.personal_control(home, operation, "test")
            except ValueError as error:
                assert expected in str(error), error
            else:
                raise AssertionError(operation)
    cli.write(home/"pg.json", dict(host="127.0.0.1", port=1, user="fixture", database="offline"))
    personal, wallet = make_lane(home, True)
    static, contract = make_lane(home, False)
    assert wallet["execution_risk"]["manual_operator"] == "private-operator"
    legacy = deepcopy(wallet)
    legacy["execution_risk"]["manual_operator"] = "personal-order-v1"
    for lane, service in [(personal, wallet), (static, contract)]:
        view = cli.lane_command(argparse.Namespace(command="live-inspect", lane=lane))["lane"]
        assert ("worker" in view["required_components"]) == (lane == static)
        assert view["manual_operator"] == service["execution_risk"]["manual_operator"]
        assert view["funding_source"] == ("desk-tickets" if lane == personal else None)
        assert view["lane_sha256"] == cli._desk_digest(service)
        expected = cli.review_components(service, view)
        supervisor = cli.document(lane/"supervisor.json")
        cli.validate_supervisor(lane, supervisor, expected)
        if lane == personal:
            assert supervisor["auto_restart"]["components"] == ["reader"]
            args = argparse.Namespace(personal_desktop=True, start=True, language="en")
            scope = dict(instrument=service["domain"]["instrument"])
            for cap in (None, 999, 1000, 1100):
                proposed = deepcopy(service)
                plan = dict(service=proposed), dict(execution_scope=scope)
                intent = dict(kind="CONTINUOUS", max_order="10", asset_id="512")
                if cap is not None:
                    intent["fee_upper_bps"] = cap
                with patch.object(cli, "connection_plan", return_value=plan), patch.object(cli, "_desk_contract") as activate:
                    try:
                        cli.additional_contract(args, lane, intent, dict(account_id="mock", revision=1), 2_000_000_000_000_000_000)
                    except ValueError as error:
                        assert cap < 1000 and "exceeds the contract limit" in str(error), error
                    assert activate.call_count == int(cap is None or cap >= 1000)
        rows = {key: {"status": "READY"} for key in expected}
        report = dict(pid=789, launch_id="fixture", state="READY", components=rows)
        with patch.object(cli, "document", return_value=report):
            assert cli.supervisor_phase(lane, 789, expected=expected, launch_id="fixture") == "READY"
            for component in expected:
                report["components"] = {k: v for k, v in rows.items() if k != component}
                assert cli.supervisor_phase(lane, 789, expected=expected, launch_id="fixture") != "READY"
    print("PASS private-operator opening and static previews through native CLI")
    single = deepcopy(contract)
    grant, = single["execution_authorizations"]
    grant["single_execution"] = dict(id="expired-ticket", principal="private-operator")
    pool = dict(legacy, capital_management=True, allocations=[], execution_risk=dict(legacy["execution_risk"]))
    del pool["execution_risk"]["manual_operator"]
    pool.pop("account_policy", None)
    missing_policy = {key: value for key, value in wallet.items() if key != "account_policy"}
    for name, wrong in [
        ("type", dict(wallet, capital_management="false")),
        ("null", dict(wallet, capital_management=None)),
        ("unowned", dict(wallet, execution_risk=pool["execution_risk"])),
        ("mixed", dict(contract, capital_management=True)),
        ("static-false", dict(contract, capital_management=False)),
        ("manual", dict(wallet, capital_management=True)),
        ("private-legacy-field", dict(wallet, capital_management=False)),
        ("private-no-policy", missing_policy),
        ("retired", legacy),
        ("retired-static-ticket", single),
        ("retired-explicit", dict(legacy, capital_management=False)),
        ("retired-pool", pool),
    ]:
        path = home / (name + ".json")
        cli.write(path, wrong)
        before = path.read_bytes()
        reason = {"private-no-policy": "reviewed Manual opening", "unowned": "empty grants"}.get(
            name, "REINITIALIZE_REQUIRED")
        for action in ("inspect-live", "authorize-live"):
            request = dict(service_config=str(path))
            if action == "authorize-live":
                request.update(account_id="mock", expected_revision=1, initial_or_same=True)
            try:
                cli.native("myrmeon-control", "credentials", action, request=request)
            except ValueError as exc:
                assert reason in str(exc), (name, action, exc)
            else:
                raise AssertionError((name, action))
            assert path.read_bytes() == before
        print("REJECT", name, reason, "inspection and authorization")


def main():
    if not __debug__:
        raise SystemExit("Run without -O to enforce native approval checks")
    bindir, control = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
    with TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        cli.PROGRAM = home/"program"
        shutil.copytree(root/"release/templates", cli.PROGRAM/"config")
        profile = str(home/"empty")
        def executable(name):
            if name == "myrmeon-control":
                return control
            return bindir/(name + (".exe" if os.name == "nt" else ""))
        with patch.dict(os.environ, LOCALAPPDATA=profile, XDG_DATA_HOME=profile), \
                patch.object(cli, "binary", executable), \
                patch.object(cli, "ports", return_value=["127.0.0.1:41001", "127.0.0.1:41002", "127.0.0.1:41003"]):
            exercise(home)


if __name__ == "__main__":
    main()
