"""Bounded diagnostics must remain independent of report proof and task recovery."""

import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import Mock, patch

import myrmeon_mcp_diagnostics as diagnostics
import myrmeon_mcp_server as server
from myrmeon_mcp_ledger import DurableLedger
from myrmeon_mcp_product import Product
from myrmeon_mcp_rustbridge import BridgeError, RustBridge

TOOL = "read_backtest_diagnostics"


def hint(code="INVALID_JSON", exit_code=1):
    return json.dumps(
        dict(schema="myrmeon-replay-diagnostic/1", stage="FINISH", code=code, exit_code=exit_code)
    )


class BacktestDiagnostics(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.ledger = DurableLedger(root)
        self.ledger.recover()
        self.key = "task-" + "a" * 24
        self.args = {"task_id": self.key}
        self.result = root / "result.json"
        self.log = root / "private.log"
        self.fixture = Path(__file__)
        digest = server.sha256_file(self.fixture)
        self.ledger.create_task(
            dict(
                task_id=self.key,
                task_type="BACKTEST",
                principal=server.PRINCIPAL,
                state="QUEUED",
                command_id="submit001",
                backtest_service_owned=True,
                config=str(self.fixture),
                config_sha256=digest,
                replay_sha256=digest,
                result_path=str(self.result),
                log_path=str(self.log),
            )
        )
        self.facade = Mock(ledger=self.ledger, local_workbench=False)
        self.facade.product = Product(root / "catalog", root, None, server.PRINCIPAL, None)
        self.facade.bridge.replay_bin = self.fixture
        self.facade.bridge.spawn_backtest.return_value = SimpleNamespace(pid=5314, poll=lambda: 0)
        self.service = server.BacktestService(self.facade)
        self.enterContext(patch.object(server, "_audit"))
        self.enterContext(patch.object(server, "facade", return_value=self.facade))
        self.enterContext(patch.object(server.session_entry, "installation_alert", return_value=None))

    def read(self):
        return server._dispatch_selected(TOOL, self.args).structured_content["diagnostics"]

    def task(self):
        return self.ledger.get_task(self.key)

    def test_pure_authorized_reads_and_fixed_arguments(self):
        self.assertEqual(server.TOOL_CAPABILITIES[TOOL], ("research",))
        self.assertIn(TOOL, server.WORKBENCH_RESEARCH_READS)
        tool = next(t for t in server.TOOL_OBJECTS if t.name == TOOL)
        self.assertTrue(tool.annotations.read_only_hint)
        self.assertFalse(tool.annotations.open_world_hint)
        server.validate_schema(tool.input_schema, self.args)
        for args in (
            {},
            {"task_id": self.key + "a"},
            {"task_id": "../private"},
            {**self.args, "path": "x"},
        ):
            with self.assertRaises(server.SchemaViolation):
                server.validate_schema(tool.input_schema, args)
        path = self.ledger._task_path(self.key)
        before = path.read_bytes()
        with patch.object(server, "read_native_report", side_effect=AssertionError):
            first = self.read()
            self.assertEqual(first, self.read())
        self.assertEqual(first["events"][0]["at_ns"], self.task()["created_at_ns"])
        self.assertEqual(path.read_bytes(), before)
        self.facade.ensure_recovered.assert_not_called()
        self.facade.bridge.spawn_backtest.assert_not_called()
        self.facade._authorize.assert_called_with(TOOL)
        self.facade._authorize.side_effect = server.PolicyError("PERMISSION_DENIED", "missing research")
        with self.assertRaises(server.PolicyError):
            self.read()

    def test_task_ownership_and_type(self):
        for fields in ({"principal": "other"}, {"task_type": "PAPER"}, {"task_id": "task-" + "b" * 24}):
            with patch.object(self.ledger, "get_task", return_value={**self.task(), **fields}):
                with self.assertRaises(BridgeError) as error:
                    self.read()
                self.assertEqual(error.exception.code, "TASK_NOT_FOUND")

    def test_native_error_and_late_finish(self):
        self.service.step_queue()
        launched = self.task()
        self.log.write_text(hint() + "\nprivate detail", encoding="utf8")
        self.service.finish(launched, 1)
        trace = self.read()
        self.assertEqual(trace["history"], "RECORDED")
        self.assertEqual(
            [r["stage"] for r in trace["events"]], ["QUEUED", "CLAIMED", "STARTED", "FINISHED"]
        )
        final = trace["events"][-1]
        self.assertEqual(
            (final["code"], final["native_code"], final["exit_code"]), ("REPLAY_FAILED", "INVALID_JSON", 1)
        )
        self.assertNotIn("private", json.dumps(trace))
        self.assertNotIn("_native_code", self.task())
        self.service.finish(launched, None)
        self.assertEqual(trace, self.read())

    def test_hint_requires_matching_exit_and_recognized_code(self):
        for text in (
            hint("COMPLETE"),
            hint(exit_code=True),
            hint("private"),
            hint(exit_code=2),
            "x" * 1200 + hint(),
            "{bad",
            hint().replace("FINISH", "START"),
        ):
            self.assertIsNone(diagnostics.replay_hint(text, 1))
        self.assertIsNone(diagnostics.replay_hint(hint(), None))

    def test_before_launch_and_bounded_frames(self):
        self.ledger.update_task(self.key, config_sha256="0" * 64)
        self.service.step_queue()
        trace = self.read()
        self.assertEqual(trace["events"][-1]["code"], "BACKTEST_CONFIG_CHANGED")
        self.assertEqual(trace["frames"][0]["function"], "step_queue")
        self.assertEqual(trace["frames"][0]["file"], "myrmeon_mcp_server.py")
        self.assertNotIn("_diagnostic_frames", self.task())
        self.facade.bridge.spawn_backtest.assert_not_called()

    def test_cancel_before_spawn(self):
        server.ManagementFacade.tool_cancel_backtest(
            self.facade, {**self.args, "reason": "private", "command_id": "cancel001"}
        )
        trace = self.read()
        self.assertEqual([r["stage"] for r in trace["events"]], ["QUEUED", "CANCEL_REQUESTED", "FINISHED"])
        self.assertEqual(trace["state"], "CANCELLED")
        self.assertNotIn("private", json.dumps(trace))

    def test_cancel_request_cannot_override_verified_report(self):
        self.service.step_queue()
        server.ManagementFacade.tool_cancel_backtest(self.facade, {**self.args, "command_id": "cancel002"})
        self.log.write_text(hint(), encoding="utf8")
        self.result.write_text(
            json.dumps(
                dict(
                    outcome=dict(status="COMPLETE", reason="NONE"),
                    deterministic=True,
                    data_quality=dict(result_may_be_presented_as_complete=True),
                )
            )
        )
        self.service.finish(self.task(), 0)
        trace = self.read()
        self.assertEqual(trace["state"], "SUCCEEDED")
        self.assertEqual(len(trace["events"]), 5)
        self.assertNotIn("native_code", trace["events"][-1])
        self.assertTrue(self.task()["report_sha256"])

    def test_old_task_does_not_invent_a_start(self):
        task = self.task()
        del task["diagnostics"]
        path = self.ledger._task_path(self.key)
        path.write_text(json.dumps(task), encoding="utf8")
        self.assertEqual(self.read()["history"], "SNAPSHOT")
        self.assertNotIn("diagnostics", self.task())
        self.service.step_queue()
        self.service.finish(self.task(), None)
        trace = self.read()
        self.assertEqual(trace["history"], "PARTIAL")
        self.assertEqual(trace["events"][0]["stage"], "CLAIMED")
        self.assertEqual(trace["state"], "INTERRUPTED")
        self.assertIsNone(trace["events"][-1]["exit_code"])

    def test_reproject_untrusted_history_and_drop_invalid_events(self):
        task = self.task()
        stored = task["diagnostics"]
        stored["frames"] = [dict(file="private", function="step_queue", line=7)]
        stored["events"][0].update(code="private", native_code="private", detail="private")
        self.assertNotIn("private", json.dumps(diagnostics.view(task)))
        stored["events"] *= 2
        self.assertEqual(diagnostics.view(task)["history"], "SNAPSHOT")
        task["state"] = "RUNNING"
        stored["events"] = [
            {"stage": "STARTED", "state": "RUNNING"},
            {"stage": "CLAIMED", "state": "RUNNING"},
        ]
        self.assertEqual(diagnostics.view(task)["history"], "SNAPSHOT")

    def test_only_the_supervised_child_opts_in(self):
        bridge = SimpleNamespace(root=self.result.parent, replay_bin=self.fixture)
        with patch.dict(os.environ, MYRMEON_PAPER_CALLBACK_ROOT=""), patch("subprocess.Popen") as popen:
            RustBridge.spawn_backtest(bridge, self.fixture, self.result, self.log)
        self.assertEqual(popen.call_args.kwargs["env"]["MYRMEON_REPLAY_DIAGNOSTICS"], "1")
        self.assertFalse(popen.call_args.kwargs["shell"])
