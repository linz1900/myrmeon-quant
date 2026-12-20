"""T24/T27. Native Live inspection against disposable synthetic approvals only.

python -B tests/launcher_native.py <bin-dir> <control-exe> <runtime-test-exe>
No server connections, online credential commands, or component launches.
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "release/runtime"))
import Myrmeon as cli


def make_lane(home, personal):
    account = dict(account_id="mock", revision=1)
    intent = dict(kind="SINGLE_EXECUTION", execution_id="fixture", capital="15", max_order="10",
                  order=dict(side="BUY", order_type="FAK", total_pusd="5", price="0.5"),
                  tick_size="0.01", fee_upper_bps=1000, asset_id="512", outcome="Yes",
                  market=dict(version="v2", id="101", conditionId="0x"+format(512, "064x"),
                              positionIds=["512", "513"], negRisk=False, outcomes='["Yes","No"]'))
    lane = home / ("personal" if personal else "static")
    args = argparse.Namespace(lane=lane, account="mock", strategy_request=None, spec=lane.with_suffix(".json"),
                              pg_config=home/"pg.json", manual_operator=True, personal_account=personal)
    expiry = 2_000_000_000_000_000_000
    with patch.object(cli, "live_account", return_value=account), patch.object(cli, "initial_collateral", return_value="20"):
        if personal:
            args.confirm, args.window, args.start, args.language, args.config_root = None, False, False, "en", home
            preview = cli.personal_account(args, lane, intent, account, expiry)
            assert preview["status"] == "REVIEW_REQUIRED"
            lane = Path(preview["lane"])
        else:
            spec, worker = cli.connection_plan(intent, account, expiry)
            cli.manual_settings(spec, worker, None)
            cli.write(args.spec, spec)
            cli.write(home/spec["worker_request"], worker)
            args.single_execution_id = intent["execution_id"]
            assert "capital_management" not in cli.prepare(args)
    service = cli.document(lane/"service.json")
    assert "capital_management" not in service
    return lane, service


def inspect(path):
    return cli.native("myrmeon-control", "credentials", "inspect-live", request={"service_config": str(path)})


def exercise(home, tester):
    cli.write(home/"pg.json", dict(host="127.0.0.1", port=1, user="fixture", database="offline"))
    personal, wallet = make_lane(home, True)
    static, contract = make_lane(home, False)
    for lane, service in [(personal, wallet), (static, contract)]:
        view = cli.lane_command(argparse.Namespace(command="live-inspect", lane=lane))["lane"]
        assert ("worker" in view["required_components"]) == (lane == static)
        assert view["manual_operator"] == service["execution_risk"]["manual_operator"]
        assert view["funding_source"] == ("desk-tickets" if lane == personal else None)
    print("PASS new personal and static previews through native CLI")
    pool = dict(wallet, capital_management=True, allocations=[], execution_risk=dict(wallet["execution_risk"]))
    del pool["execution_risk"]["manual_operator"]
    pool.pop("account_policy", None)
    for name, wrong in [
        ("type", dict(wallet, capital_management="false")),
        ("null", dict(wallet, capital_management=None)),
        ("unowned", dict(wallet, execution_risk=pool["execution_risk"])),
        ("mixed", dict(contract, capital_management=True)),
        ("manual", dict(wallet, capital_management=True)),
        ("unapproved", dict(wallet, capital_management=False)),
        ("unapproved-pool", pool),
    ]:
        path = home / (name + ".json")
        cli.write(path, wrong)
        try:
            inspect(path)
        except ValueError as exc:
            reason = {"type": "must be a boolean", "null": "must be a boolean",
                      "unowned": "empty grants", "mixed": "exclusive native account owner",
                      "manual": "exclusive native account owner"}.get(name, "CREDENTIAL_ACCOUNT_UNAVAILABLE")
            assert reason in str(exc), exc
            print("REJECT", name, reason)
        else:
            raise AssertionError(name)
    for name, service, lane, source in [
        ("explicit", dict(wallet, capital_management=False), personal, "desk-tickets"),
        ("historical", pool, personal, "UNALLOCATED"),
        ("strategy", dict(contract, capital_management=False), static, None),
    ]:
        case = home/name
        case.mkdir()
        path = case/"expired.json"
        cli.write(path, service)
        before = path.read_bytes()
        profile = str(case/"isolated-operator")
        with patch.dict(os.environ, LOCALAPPDATA=profile, XDG_DATA_HOME=profile,
                        MYRMEON_UNUSED_TEST_ROOT=str(case), MYRMEON_TEST_APPROVED_ORIGINAL="1"):
            subprocess.run([tester, "--ignored", "--exact", "credentials::tests::seed_unused_owner_fixture"],
                           check=True, timeout=30, cwd=case)
            assert (Path(profile)/"Myrmeon-credentials/catalogue.sec").is_file()
            view = inspect(path)
            assert view["funding_source"] == source
            expected = cli.review_components(service, view)
            cli.validate_supervisor(lane, cli.document(lane/"supervisor.json"), expected)
            rows = {key: {"status": "READY"} for key in expected}
            report = dict(pid=789, launch_id="fixture", state="READY", components=rows)
            with patch.object(cli, "document", return_value=report):
                assert cli.supervisor_phase(lane, 789, expected=expected, launch_id="fixture") == "READY"
                for component in expected:
                    report["components"] = {k: v for k, v in rows.items() if k != component}
                    assert cli.supervisor_phase(lane, 789, expected=expected, launch_id="fixture") != "READY"
            if name != "historical":
                assert inspect(lane/"service.json")["lane_sha256"] != view["lane_sha256"]
            changed = case/"changed.json"
            cli.write(changed, dict(service, timeline="changed"))
            try:
                inspect(changed)
            except ValueError as exc:
                assert "LIVE_LANE_NOT_AUTHORIZED" in str(exc), exc
            else:
                raise AssertionError("approval accepted altered identity")
            try:
                cli.native("myrmeon-control", "credentials", "authorize-live",
                           request=dict(service_config=str(path), account_id="mock", expected_revision=1,
                                        initial_or_same=True))
            except ValueError as exc:
                assert ("LEGACY_SERVICE_REVIEW_REQUIRED" in str(exc)
                        or "LIVE_CONFIG_ACCOUNT_AND_EXECUTION_GRANTS_REQUIRED" in str(exc)), exc
            else:
                raise AssertionError("legacy service accepted for new approval")
            assert path.read_bytes() == before
            print("PASS approved", name, sorted(expected), source, "changed identity rejected")


def main():
    bindir, control, tester = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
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
            exercise(home, tester)


if __name__ == "__main__":
    main()
