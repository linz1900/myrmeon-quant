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
        service = dict(execution_authorizations=[], execution_risk=dict(manual_operator="personal-order-v1"))
        view = dict(required_components=BASE, manual_operator="personal-order-v1",
                    funding_source="desk-tickets", strategy_grants=[])
        for original in (service, dict(service, capital_management=False)):
            self.assertEqual(cli.review_components(original, view), set(BASE))
        historical = dict(execution_authorizations=[], capital_management=True)
        unallocated = dict(view, funding_source="UNALLOCATED", manual_operator=None)
        self.assertEqual(cli.review_components(historical, unallocated), set(BASE))
        for invalid in (dict(strategy_grants=[], capital_management=False), dict(view, funding_source=None),
                        dict(view, required_components=BASE+["worker"]), dict(view, manual_operator=None)):
            with self.assertRaises(ValueError):
                cli.review_components(service, invalid)
        for invalid in (service, dict(service, capital_management=True), dict(execution_authorizations=[])):
            with self.assertRaises(ValueError):
                cli.review_components(invalid, unallocated)
        static = dict(execution_authorizations=[dict(strategy_id="A")])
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
