"""Cancellation must respect supervisor transitions after the initial lookup."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import Mock, patch

import myrmeon_mcp_server as server
from myrmeon_mcp_ledger import DurableLedger


class CancelTests(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.ledger = DurableLedger(root)
        self.ledger.recover()
        self.key = "task-" + "a" * 24
        self.result = root / "result.json"
        fixture = Path(__file__)
        digest = server.sha256_file(fixture)
        self.ledger.create_task(dict(
            task_id=self.key, task_type="BACKTEST", principal=server.PRINCIPAL,
            state="QUEUED", command_id="submit001", backtest_service_owned=True,
            config=str(fixture), config_sha256=digest, replay_sha256=digest,
            result_path=str(self.result), log_path=str(root / "log")))
        self.facade = Mock(ledger=self.ledger)
        self.facade._ledger_task_result.side_effect = lambda tool, receipt, **kw: receipt
        self.facade.bridge.replay_bin = fixture
        self.facade.bridge.spawn_backtest.return_value = SimpleNamespace(pid=5314, poll=lambda: 0)
        self.service = server.BacktestService(self.facade)
        self.enterContext(patch.object(server, "_audit"))

    def cancel(self, command="cancel001"):
        return server.ManagementFacade.tool_cancel_backtest(
            self.facade, dict(task_id=self.key, command_id=command))

    def task(self):
        return self.ledger.get_task(self.key)

    def race(self, complete):
        begin = self.ledger.begin

        def schedule(*args, **kwargs):
            self.service.step_queue()
            if complete:
                self.result.write_text(json.dumps(dict(
                    outcome=dict(status="COMPLETE", reason="NONE"), deterministic=True,
                    data_quality=dict(result_may_be_presented_as_complete=True))))
                self.service.step_runner()
            return begin(*args, **kwargs)

        with patch.object(self.ledger, "begin", schedule):
            return self.cancel()

    def test_completed_result_survives_late_cancel(self):
        receipt = self.race(True)
        self.assertEqual(self.task()["state"], "SUCCEEDED")
        self.assertEqual(self.task()["result"]["outcome"]["status"], "COMPLETE")
        self.assertNotIn("cancel_request", self.task())
        self.assertEqual(receipt["error"], "BACKTEST_ALREADY_FINISHED")
        self.assertEqual(self.cancel(), receipt)

    def test_claimed_only_requests_once(self):
        receipt = self.race(False)
        self.assertTrue(receipt["ok"])
        before = self.task()
        self.assertEqual(before["state"], "RUNNING")
        self.assertEqual(before["cancel_request"]["command_id"], "cancel001")
        self.assertEqual(self.cancel(), receipt)
        self.assertEqual(self.cancel("cancel002")["error"], "CANCELLATION_ALREADY_REQUESTED")
        self.assertEqual(self.task(), before)

    def test_queued_never_launches(self):
        self.assertTrue(self.cancel()["ok"])
        self.service.step_queue()
        self.facade.bridge.spawn_backtest.assert_not_called()
        self.assertEqual(self.task()["state"], "CANCELLED")

    def test_local_cancellation_requires_research_and_same_principal(self):
        instance = object.__new__(server.ManagementFacade)
        instance.ledger, instance.local_workbench = self.ledger, True
        instance.grants = Mock()
        instance.ensure_recovered = Mock()
        args = {"task_id": self.key, "command_id": "cancel001"}
        with patch.object(server, "facade", return_value=instance):
            instance.grants.require_capabilities.side_effect = server.PolicyError("PERMISSION_DENIED", "fixture")
            with self.assertRaises(server.PolicyError):
                server.dispatch_tool("cancel_backtest", args)
            instance.grants.require_capabilities.assert_called_once_with(("research",))
            instance.grants.require_capabilities.side_effect = None
            self.ledger.update_task(self.key, principal="different-principal")
            denied = server.dispatch_tool("cancel_backtest", args).structured_content
            self.assertEqual(denied["error"], "TASK_NOT_FOUND")
            self.assertNotIn("cancel_request", self.task())
            self.ledger.update_task(self.key, principal=server.PRINCIPAL)
            receipt = server.dispatch_tool("cancel_backtest", args).structured_content
            self.assertEqual(receipt["effect_state"], "CANCELLATION_REQUESTED")
            self.assertEqual(receipt["task"]["state"], "CANCELLED")
            self.assertTrue(server.dispatch_tool("cancel_backtest", args).structured_content["idempotent_replay"])

    def test_local_task_reports_service_ownership_only_to_the_same_principal(self):
        instance = object.__new__(server.ManagementFacade)
        instance.ledger, instance.local_workbench = self.ledger, True
        args = {"task_id": self.key}
        for owned in (True, False, None):
            self.ledger.update_task(self.key, backtest_service_owned=owned)
            task = instance.tool_get_task(args).structured_content["task"]
            self.assertIs(task["backtest_service_owned"], owned is True)
        self.ledger.update_task(self.key, principal="another")
        self.assertEqual(instance.tool_get_task(args).structured_content["error"], "TASK_NOT_FOUND")

    def test_ownership_rechecked(self):
        begin = self.ledger.begin

        def schedule(*args, **kwargs):
            self.ledger.update_task(self.key, backtest_service_owned=False)
            return begin(*args, **kwargs)

        with patch.object(self.ledger, "begin", schedule):
            self.assertEqual(self.cancel()["error"], "BACKTEST_CANCELLATION_UNAVAILABLE")
        self.assertEqual(self.task()["state"], "QUEUED")
