"""One outcome across native results, strategy runs, timeline, detail and summary."""
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge
from myrmeon_mcp_experiments import timeline
from myrmeon_mcp_product import Product


class ResultCoverage(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.product = Product.__new__(Product)
        self.product.state = Path(temporary.name)
        self.product.principal = "fixture"
        self.product._catalog = lambda: {"strategies": []}
        self.task = dict(task_id="task-" + "a" * 24, task_type="BACKTEST", state="SUCCEEDED",
                         outcome_status="COMPLETE", created_at_ns=1, principal="fixture",
                         report_sha256="a" * 64, strategy_id="alpha")
        self.ledger = SimpleNamespace(iter_tasks=lambda: iter([self.task]))
        self.report = dict(report_sha256=self.task["report_sha256"], orders=2, fills=1,
                           outcome={"status": "COMPLETE"})
        client = SimpleNamespace(request=lambda tool, args: self.product.call(tool, args, self.ledger),
                                 get_task=lambda key: self.task, result=lambda key: self.report)
        self.enterContext(patch.object(bridge, "researcher", return_value=client))

    def test_verdict_across_surfaces(self):
        for flag, expected in [(True, "COMPLETE"), (False, "INCOMPLETE_COVERAGE"),
                               (None, "COVERAGE_UNKNOWN"), (1, "COVERAGE_UNKNOWN"), ("false", "COVERAGE_UNKNOWN")]:
            with self.subTest(flag=flag):
                if flag is None:
                    self.task.pop("result_may_be_presented_as_complete", None)
                else:
                    self.task["result_may_be_presented_as_complete"] = flag
                args = dict(task_id=self.task["task_id"], sha256=self.task["report_sha256"], verdict=expected)
                run = bridge.research_runs({"strategy_id": "alpha"})["runs"][0]
                row = timeline(self.product, {"source": "NATIVE"}, self.ledger)["experiments"][0]
                detail = bridge.research_report(args)
                document = bridge.research_result_summary(args)
                exported = json.loads(document["markdown"].split("\n\n", 1)[1])
                self.assertEqual(row["result"], expected)
                self.assertEqual((row["status"], run["state"], exported["state"]), ("SUCCEEDED",) * 3)
                self.assertEqual(exported["report_sha256"], args["sha256"])
                for record in [row, run, detail["task"], exported]:
                    self.assertEqual(record["outcome_status"], "COMPLETE")
                    self.assertEqual(record["result_verdict"], expected)
                    self.assertIs(record["result_may_be_presented_as_complete"], flag if type(flag) is bool else None)
                self.assertEqual(detail["report"]["study_outcome"], "FILLED" if flag is True else expected)

    def test_summary_refuses_revision_and_coverage_changes(self):
        self.task["result_may_be_presented_as_complete"] = False
        args = dict(task_id=self.task["task_id"], sha256=self.task["report_sha256"], verdict="INCOMPLETE_COVERAGE")
        for different in ({"task_id": "task-" + "b" * 24}, {"sha256": "b" * 64}, {"verdict": "COMPLETE"}):
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_result_summary({**args, **different})
        self.report["report_sha256"] = "c" * 64
        with self.assertRaises(bridge.BridgeFault):
            bridge.research_result_summary(args)

    def test_noncompletion_is_preserved(self):
        self.task.update(state="ABORTED", outcome_status="ABORTED", result_may_be_presented_as_complete=False)
        self.assertEqual(bridge.research_runs({})["runs"][0]["result_verdict"], "ABORTED")
