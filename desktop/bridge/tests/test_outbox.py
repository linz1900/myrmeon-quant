"""Outbox state machine: refusal vs unknown, never a silent resubmission.

No MCP, native process, network or user state: the client is a stub.
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import workbench_bridge as bridge  # noqa: E402

SUBMIT = {
    "strategy_ref": "a" * 64,
    "target_id": "example-target",
    "datasets": [{"dataset_id": "book", "alias": "book", "sha256": "b" * 64}],
    "initial_capital": "500",
    "window": {"start_ns": "1700000040000000000", "end_ns": "1700000755000000000"},
}


class FakeClient:
    class BacktestError(Exception):
        def __init__(self, code, detail=""):
            super().__init__(code)
            self.code = code
            self.detail = detail

    def __init__(self, outcome, activity=None):
        self.outcome = outcome
        self.activity = activity or {"tasks": []}
        self.submits = 0
        self.activities = 0

    def submit(self, arguments):
        self.submits += 1
        if isinstance(self.outcome, Exception):
            raise self.outcome
        return self.outcome

    def request(self, tool, arguments=None, timeout=45):
        self.activities += 1
        return self.activity


class CancellationTests(unittest.TestCase):
    task = {"task_id": "task-" + "a" * 24, "task_type": "BACKTEST", "command_id": "submit001"}

    def test_fixed_command_and_receipt_identity(self):
        calls = []

        class Client(FakeClient):
            def request(inner, tool, args, timeout):
                calls.append((tool, args))
                return dict(ok=True, effect_kind="BACKTEST_CANCEL", effect_state="CANCELLATION_REQUESTED",
                            command_id=args["command_id"], task=inner.outcome)

        client = Client(self.task)
        with patch.object(bridge, "researcher", return_value=client):
            cancel = bridge.METHODS["research.cancel"]
            args = {"task_id": self.task["task_id"]}
            for bad in ({"task_id": "task-../"}, dict(args, command_id="chosen"), dict(args, tool="other")):
                with self.assertRaises(bridge.BridgeFault):
                    cancel(bad)
            self.assertFalse(calls)
            self.assertEqual(cancel(args), dict(args, requested=True))
            cancel(args)
            self.assertEqual(calls[0], calls[1])
            self.assertEqual(calls[0][0], "cancel_backtest")
            self.assertRegex(calls[0][1]["command_id"], bridge.COMMAND_ID)
            client.outcome = dict(self.task, task_id="task-" + "b" * 24)
            with self.assertRaisesRegex(bridge.BridgeFault, "MCP_REPLY_INVALID"):
                cancel(args)

    def test_offline_supervisor_does_not_confirm_cancellation(self):
        client = FakeClient(None, {"backtest_service":"OFFLINE"})
        client.get_task = lambda _: dict(self.task, state="RUNNING", cancel_request={"command_id":"cancel001"})
        args = {"task_id": self.task["task_id"]}
        with patch.object(bridge, "researcher", return_value=client):
            task = bridge.research_report(args)["task"]
            self.assertEqual((task["state"], task["backtest_service"]), ("RUNNING", "OFFLINE"))
            def unavailable(*args, **kwargs):
                raise client.BacktestError("RESEARCH_TIMEOUT")
            client.request = unavailable
            self.assertEqual(bridge.research_report(args)["task"]["backtest_service"], "UNKNOWN")
            with self.assertRaisesRegex(bridge.BridgeFault, "RESEARCH_TIMEOUT"):
                bridge.research_cancel(args)


class OutboxTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="outbox-")
        self.root = Path(self.temp.name)
        patcher = patch.object(bridge, "outbox_root", return_value=self.root / "outbox")
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.temp.cleanup)

    def test_nanoseconds_accept_strings_from_the_window_and_submit_integers(self):
        shape = bridge.submission_shape(json.loads(json.dumps(SUBMIT)))
        self.assertEqual(shape["window"], {"start_ns": 1700000040000000000, "end_ns": 1700000755000000000})

    def test_reordering_or_inverting_the_window_is_refused(self):
        for window in ({"start_ns": "5", "end_ns": "5"}, {"start_ns": "9", "end_ns": "1"}):
            with self.subTest(window=window):
                with self.assertRaises(bridge.BridgeFault):
                    bridge.submission_shape({**SUBMIT, "window": window})

    def test_unknown_effect_is_kept_and_never_resubmitted(self):
        client = FakeClient(FakeClient.BacktestError("RESEARCH_TIMEOUT", "no reply"))
        with patch.object(bridge, "researcher", return_value=client):
            record = bridge.research_submit({"submit": json.loads(json.dumps(SUBMIT))})
            self.assertEqual(record["state"], "UNKNOWN")
            self.assertEqual(record["error"], "RESEARCH_TIMEOUT")
            self.assertEqual(client.submits, 1)
            again = bridge.research_activity({"command_id": record["command_id"]})
        self.assertEqual(again["state"], "UNKNOWN")
        self.assertEqual(client.submits, 1, "activity polling must not submit again")

    def test_explicit_refusal_is_rejected_and_not_retried(self):
        client = FakeClient(FakeClient.BacktestError("VALIDATION_FAILED", "bad rule"))
        with patch.object(bridge, "researcher", return_value=client):
            record = bridge.research_submit({"submit": json.loads(json.dumps(SUBMIT))})
        self.assertEqual(record["state"], "REJECTED")
        self.assertEqual(record["error"], "VALIDATION_FAILED")
        self.assertEqual(client.submits, 1)

    def test_activity_resolves_an_accepted_task(self):
        accepted = {"task": {"task_id": "task-" + "c" * 24}}
        client = FakeClient(accepted)
        with patch.object(bridge, "researcher", return_value=client):
            record = bridge.research_submit({"submit": json.loads(json.dumps(SUBMIT))})
        self.assertEqual(record["state"], "ACCEPTED")
        self.assertEqual(record["task_id"], "task-" + "c" * 24)

    def test_late_task_is_recovered_without_another_submission(self):
        client = FakeClient(FakeClient.BacktestError("RESEARCH_UNAVAILABLE", "down"))
        with patch.object(bridge, "researcher", return_value=client):
            record = bridge.research_submit({"submit": json.loads(json.dumps(SUBMIT))})
            self.assertEqual(record["state"], "UNKNOWN")
            client.activity = {"tasks": [{"task_id": "task-" + "d" * 24, "task_type": "BACKTEST"}]}
            recovered = bridge.research_activity({"command_id": record["command_id"]})
        self.assertEqual(recovered["state"], "ACCEPTED")
        self.assertEqual(client.submits, 1)

    def test_receipt_rejection_resolves_unknown_without_a_task(self):
        client = FakeClient(FakeClient.BacktestError("BACKTEST_SERVICE_UNAVAILABLE", "supervisor 9"))
        client.activity = {"tasks": [], "backtest_receipt": {
            "tool": "submit_backtest", "ok": False, "rejected_before_task": True,
            "error": "BACKTEST_SERVICE_UNAVAILABLE", "detail": "Windows Supervisor launch returned 9",
            "effect_state": "SERVICE_UNAVAILABLE", "task_id": None}}
        with patch.object(bridge, "researcher", return_value=client):
            record = bridge.research_submit({"submit": json.loads(json.dumps(SUBMIT))})
            self.assertEqual(record["state"], "UNKNOWN")
            client.activity["backtest_receipt"]["command_id"] = record["command_id"]
            resolved = bridge.research_activity({"command_id": record["command_id"]})
        self.assertEqual(resolved["state"], "REJECTED")
        self.assertEqual(resolved["task_id"], None)
        self.assertIn("Supervisor", resolved["detail"])
        self.assertEqual(client.submits, 1)

    def test_renderer_cannot_forge_a_command_or_extra_fields(self):
        with self.assertRaises(bridge.BridgeFault):
            bridge.research_activity({"command_id": "task-" + "e" * 24})
        with self.assertRaises(bridge.BridgeFault):
            bridge.research_submit({"submit": {**SUBMIT, "command_id": "desk-" + "f" * 32}})


if __name__ == "__main__":
    unittest.main(verbosity=2)
