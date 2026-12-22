"""T24/T27. Offline launcher boundaries, no credentials, sockets or processes."""
import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release/runtime"))
import Myrmeon as cli

BASE = ["journal", "reader", "service"]


class Launcher(unittest.TestCase):
    def test_shutdown_report_retry_preserves_original_request(self):
        args = SimpleNamespace(command="shutdown", lane=self.lane)
        initial = {"launch_id":"fixture", "state":"RUNNING"}
        def reply(path):
            request = cli.json.loads((self.lane / "supervisor-shutdown.json").read_text(encoding="utf-8-sig"))
            return dict(initial, state="EXITED", shutdown_command_id=request["command_id"])
        sequence = iter([initial, PermissionError(), None])
        def read(path):
            item = next(sequence)
            if isinstance(item, Exception):
                raise item
            return item or reply(path)
        with patch.object(cli, "document", side_effect=read), patch.object(cli.time,"sleep"), \
                patch.object(cli, "write", wraps=cli.write) as write:
            self.assertEqual(cli.lane_command(args)["state"], "EXITED")
            self.assertEqual(write.call_count, 1)
        with patch.object(cli, "document", side_effect=[initial, dict(initial,launch_id="other")]):
            with self.assertRaisesRegex(ValueError, "Supervisor changed"):
                cli.lane_command(args)

    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.lane = Path(home.name).resolve()

    def test_retired_option(self):
        for option in ("--capital-management", "--capital-management=false"):
            err = io.StringIO()
            with patch.object(sys, "argv", ["Myrmeon", "prepare", option]), contextlib.redirect_stderr(err):
                with self.assertRaises(SystemExit) as exit:
                    cli.main()
                self.assertEqual(exit.exception.code, 2)
                self.assertIn("regenerate", err.getvalue())

    def test_old_drafts_before_private_input(self):
        args = SimpleNamespace(lane=self.lane/"unused", spec=self.lane/"spec", pg_config=None)
        for value in (True, False, "false", None, 0, {}):
            spec = dict(schema="myrmeon-lane/1", mode="LIVE", service=dict(capital_management=value))
            with patch.object(cli, "document", return_value=spec), patch.object(cli, "private_pg") as pg:
                with self.assertRaisesRegex(ValueError, "regenerate"):
                    cli.prepare(args)
                pg.assert_not_called()
        self.assertFalse(list(self.lane.iterdir()))

    def test_projections(self):
        service = dict(account_schema="myrmeon-account/2",domain=dict(venue="binance",product="SPOT"),execution_authorizations=[], account_policy=dict(schema="personal-policy/1"), execution_risk=dict(manual_operator="private-operator"))
        view = dict(required_components=BASE, manual_operator="private-operator",
                    funding_source="desk-tickets", strategy_grants=[])
        self.assertEqual(cli.review_components(service, view), set(BASE))
        for original in ({k:v for k,v in service.items() if k != "account_schema"},
                         dict(service, account_schema="myrmeon-account/1"), dict(service, capital_management=False),
                         dict(service, execution_risk=dict(manual_operator="personal-order-v1"))):
            with self.assertRaisesRegex(ValueError,"REINITIALIZE_REQUIRED"):
                cli.review_components(original, view)
        historical = dict(execution_authorizations=[], capital_management=True)
        unallocated = dict(view, funding_source="UNALLOCATED", manual_operator=None)
        with self.assertRaisesRegex(ValueError,"REINITIALIZE_REQUIRED"):
            cli.review_components(historical, unallocated)
        for invalid in (dict(strategy_grants=[], capital_management=False), dict(view, funding_source=None),
                        dict(view, required_components=BASE+["worker"]), dict(view, manual_operator=None)):
            with self.assertRaises(ValueError):
                cli.review_components(service, invalid)
        for invalid in (service, dict(service, capital_management=True), dict(execution_authorizations=[])):
            with self.assertRaises(ValueError):
                cli.review_components(invalid, unallocated)
        static = dict(account_schema="myrmeon-account/2",execution_authorizations=[dict(strategy_id="A")])
        projection = dict(view, strategy_grants=[dict(strategy_id="A")], required_components=BASE+["worker"],
                          funding_source=None, manual_operator=None)
        self.assertEqual(cli.review_components(static, projection), set(BASE+["worker"]))

        projection["strategy_grants"][0]["auth_generation"] = 2
        with self.assertRaises(ValueError):
            cli.review_components(static, projection)

    def test_supervisor_bindings(self):
        names = set(BASE + ["reader_route1", "worker"])
        entries = {name: dict(config=str(self.lane / (name + ".json")),
                              program=str(cli.binary(cli.NATIVE_BINS["reader" if name.startswith("reader") else name])))
                   for name in names}
        cfg = dict(work_dir=str(self.lane), report_path=str(self.lane / "supervisor-report.json"), components=entries)
        cli.validate_supervisor(self.lane, cfg, names)
        for name in names:
            with self.assertRaises(ValueError):
                cli.validate_supervisor(self.lane, cfg, names - {name})
            for key in ("config", "program"):
                with patch.dict(entries[name], {key: "other"}), self.assertRaises(ValueError):
                    cli.validate_supervisor(self.lane, cfg, names)
        del entries["worker"]
        cli.validate_supervisor(self.lane, cfg, names - {"worker"})
        with self.assertRaises(ValueError):
            cli.validate_supervisor(self.lane, cfg, names)
        for batch in ("previous", "replaced", None):
            with self.assertRaises(ValueError):
                cli.pin_launch(dict(launch_id=batch), "previous", "current")

    def test_report_matches_launch(self):
        rows = {name: dict(status="READY") for name in BASE}
        def phase(names, launch="active"):
            report = dict(pid=7, state="READY", launch_id=launch, components=rows)
            with patch.object(cli, "document", return_value=report):
                return cli.supervisor_phase(self.lane, 7, expected=set(names), launch_id="active")
        self.assertEqual(phase(BASE), "READY")
        self.assertNotEqual(phase(BASE, "stale"), "READY")
        self.assertNotEqual(phase(BASE+["worker"]), "READY")
        self.assertNotEqual(phase(BASE+["reader_route1"]), "READY")
        rows["worker"] = dict(status="READY")
        self.assertNotEqual(phase(BASE), "READY")
        self.assertEqual(phase(BASE+["worker"]), "READY")


if __name__ == "__main__":
    unittest.main()
