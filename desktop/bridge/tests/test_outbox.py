"""Outbox state machine: refusal vs unknown, never a silent resubmission.

No MCP, native process, network or user state: the client is a stub.
"""
from __future__ import annotations

import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import random
import subprocess
import sys
import tempfile
import threading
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
        self.arguments = arguments
        if callable(self.outcome):
            return self.outcome(arguments)
        if isinstance(self.outcome, Exception):
            raise self.outcome
        return self.outcome

    def get_task(self, task_id):
        return next(task for task in self.activity["tasks"] if task["task_id"] == task_id)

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

    def reserve(self, submit=SUBMIT):
        return bridge.research_reserve({"submit": submit})["command_id"]

    def dispatch(self, submit=SUBMIT):
        return bridge.research_submit({"submit": submit, "command_id": self.reserve(submit)})

    @staticmethod
    def accepted(args):
        return {"ok": True, "command_id": args["command_id"],
                "task": {"task_type": "BACKTEST", "task_id": "task-" + "c" * 24,
                         "command_id": args["command_id"]}}

    def test_single_point_window_remains_a_single_point(self):
        client = FakeClient(self.accepted)
        with patch.object(bridge, "researcher", return_value=client):
            point = dict(start_ns="5", end_ns="5", warmup_start_ns="5")
            self.assertEqual(self.dispatch(dict(SUBMIT, window=point))["state"], "ACCEPTED")
            self.assertEqual(client.arguments["window"], {key: 5 for key in point})
        for window in (dict(point, warmup_start_ns="6"), {"start_ns": "9", "end_ns": "1"}):
            with self.subTest(window=window):
                with self.assertRaises(bridge.BridgeFault):
                    bridge.submission_shape({**SUBMIT, "window": window})

    def test_unknown_effect_is_kept_and_never_resubmitted(self):
        client = FakeClient(FakeClient.BacktestError("RESEARCH_TIMEOUT", "no reply"))
        with patch.object(bridge, "researcher", return_value=client):
            record = self.dispatch()
            self.assertEqual(record["state"], "UNKNOWN")
            self.assertEqual(record["error"], "RESEARCH_TIMEOUT")
            self.assertEqual(client.submits, 1)
            again = bridge.research_activity({"command_id": record["command_id"]})
        self.assertEqual(again["state"], "UNKNOWN")
        self.assertEqual(client.submits, 1, "activity polling must not submit again")

    def test_error_code_without_command_bound_receipt_cannot_prove_refusal(self):
        client = FakeClient(FakeClient.BacktestError("VALIDATION_FAILED", "bad rule"))
        with patch.object(bridge, "researcher", return_value=client):
            record = self.dispatch()
        self.assertEqual(record["state"], "UNKNOWN")
        self.assertEqual(record["error"], "VALIDATION_FAILED")
        self.assertEqual(client.submits, 1)

    def test_activity_resolves_an_accepted_task(self):
        client = FakeClient(self.accepted)
        with patch.object(bridge, "researcher", return_value=client):
            record = self.dispatch()
        self.assertEqual(record["state"], "ACCEPTED")
        self.assertEqual(record["task_id"], "task-" + "c" * 24)

    def test_late_task_is_recovered_without_another_submission(self):
        client = FakeClient(FakeClient.BacktestError("RESEARCH_UNAVAILABLE", "down"))
        with patch.object(bridge, "researcher", return_value=client):
            record = self.dispatch()
            self.assertEqual(record["state"], "UNKNOWN")
            client.activity = {"tasks": [{"task_id": "task-" + "d" * 24, "task_type": "BACKTEST",
                                          "command_id": record["command_id"]}]}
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
            record = self.dispatch()
            self.assertEqual(record["state"], "UNKNOWN")
            client.activity["backtest_receipt"]["command_id"] = record["command_id"]
            resolved = bridge.research_activity({"command_id": record["command_id"]})
        self.assertEqual(resolved["state"], "REJECTED")
        self.assertEqual(resolved["task_id"], None)
        self.assertIn("Supervisor", resolved["detail"])
        self.assertEqual(client.submits, 1)

    def test_reservation_binds_payload_and_lookup_closes_unused_handle(self):
        command = self.reserve()
        self.assertEqual(bridge.outbox_read(command)["state"], "RESERVED")
        with patch.object(bridge, "researcher") as client:
            with self.assertRaisesRegex(bridge.BridgeFault, "COMMAND_PAYLOAD_MISMATCH"):
                bridge.research_submit(dict(command_id=command, submit=dict(SUBMIT, initial_capital="600")))
            self.assertEqual(bridge.research_activity(dict(command_id=command))["state"], "UNSENT")
            self.assertEqual(bridge.research_submit(dict(command_id=command, submit=SUBMIT))["state"], "UNSENT")
            client.assert_not_called()

    def test_claim_precedes_dispatch_and_late_timeout_cannot_overwrite_acceptance(self):
        entered, release = threading.Event(), threading.Event()

        def late(args):
            entered.set()
            release.wait(5)
            raise TimeoutError("host did not receive reply")

        client = FakeClient(late)
        command = self.reserve()
        params = dict(submit=SUBMIT, command_id=command)
        with patch.object(bridge, "researcher", return_value=client), ThreadPoolExecutor(1) as pool:
            first = pool.submit(bridge.research_submit, params)
            self.assertTrue(entered.wait(3))
            try:
                self.assertEqual(bridge.research_submit(params)["state"], "PENDING")
                client.activity = {"backtest_receipt": dict(tool="submit_backtest", command_id=command,
                                                              ok=True, task_id="task-" + "a" * 24)}
                resolved = bridge.research_activity(dict(command_id=command))
                self.assertEqual(resolved["state"], "ACCEPTED")
            finally:
                release.set()
            self.assertEqual(first.result(), resolved)
            self.assertEqual(bridge.research_submit(params), resolved)
            self.assertEqual(client.submits, 1)

    def test_exit_after_task_creation_recovers_by_the_original_command(self):
        # Run a real separate bridge process with a synthetic durable task and
        # no reply. Its abrupt exit cannot flush an UNKNOWN or ACCEPTED update.
        command = self.reserve()
        args = dict(command_id=command, submit=SUBMIT)
        code = """
import json, os, sys
from pathlib import Path
import workbench_bridge as b
class Client:
    def submit(self, args):
        task = dict(task_id='task-' + 'b'*24, command_id=args['command_id'], task_type='BACKTEST')
        with Path('task.json').open('x') as f:
            json.dump(task, f)
        os._exit(73)
b.researcher = Client
b.research_submit(json.loads(sys.stdin.read()))
"""
        process = subprocess.run([sys.executable, "-B", "-c", code], text=True, cwd=self.root,
                                 input=json.dumps(args), env=dict(os.environ, MYRMEON_DESKTOP_STATE=str(self.root),
                                 PYTHONPATH=str(Path(bridge.__file__).parent)), timeout=15)
        self.assertEqual(process.returncode, 73)
        self.assertEqual(bridge.research_pending({})["pending"][0]["command_id"], command)
        task = json.loads((self.root / "task.json").read_text())
        client = FakeClient(None, {"tasks": [task]})
        with patch.object(bridge, "researcher", return_value=client):
            for _ in range(2):
                self.assertEqual(bridge.research_activity(dict(command_id=command))["task_id"], task["task_id"])
            self.assertEqual(bridge.research_submit(args)["task_id"], task["task_id"])
            self.assertEqual(client.submits, 0)

    def test_wrong_receipts_and_other_tasks_cannot_resolve(self):
        wrong = self.accepted({"command_id": "desk-" + "a"*32})
        client = FakeClient(wrong, {"tasks": [wrong["task"]], "backtest_receipt": {
            "tool": "submit_backtest", "ok": False, "rejected_before_task": True,
            "command_id": wrong["command_id"]}})
        with patch.object(bridge, "researcher", return_value=client):
            record = self.dispatch()
            self.assertEqual(record["state"], "UNKNOWN")
            self.assertEqual(bridge.research_activity(dict(command_id=record["command_id"]))["state"], "UNKNOWN")

    def test_pending_pages_after_restart_are_exact_without_local_hints(self):
        for count in (200, 201, 10_000):
            with self.subTest(completed=count):
                root = self.root / str(count)
                directory = root / "outbox"
                directory.mkdir(parents=True)
                rng = random.Random(count)
                expected = []
                for i in range(count + 43):
                    command = f"desk-{rng.getrandbits(128):032x}"
                    if i < count:
                        state = ("REJECTED", "ACCEPTED")[i % 2]
                    else:
                        expected.append(command)
                        state = ("PENDING", "UNKNOWN")[i % 2]
                    (directory / (command + ".json")).write_text(json.dumps(
                        dict(command_id=command, state=state, created_at_ns=i)), encoding="utf-8")
                # A new process has no renderer cache and reads only these fixtures.
                code = """
import json, workbench_bridge as bridge
after = None
while True:
    page = bridge.research_pending({"after": after})
    print(json.dumps(page))
    after = page["after"]
    if not after:
        break
"""
                output = subprocess.check_output([sys.executable, "-B", "-c", code], cwd=root, text=True,
                         env=dict(os.environ, MYRMEON_DESKTOP_STATE=str(root),
                                  PYTHONPATH=str(Path(bridge.__file__).parent)), timeout=60)
                pages = [json.loads(line) for line in output.splitlines()]
                self.assertEqual([len(page["pending"]) for page in pages], [20, 20, 3])
                self.assertEqual([row["command_id"] for page in pages for row in page["pending"]], sorted(expected))

    def test_corrupt_receipt_is_reported_without_hiding_other_commands(self):
        first = self.reserve()
        second = self.reserve()
        (bridge.outbox_root() / f"{first}.json").write_text("{", encoding="utf-8")
        with patch.object(bridge, "researcher", return_value=FakeClient(None)):
            bridge.research_submit(dict(command_id=second, submit=SUBMIT))
        page = bridge.research_pending({})
        self.assertEqual(page["invalid"], 1)
        self.assertEqual([row["command_id"] for row in page["pending"]], [second])
        with self.assertRaisesRegex(bridge.BridgeFault, "COMMAND_RECORD_INVALID"):
            bridge.research_activity(dict(command_id=first))
        with self.assertRaisesRegex(bridge.BridgeFault, "CURSOR_INVALID"):
            bridge.research_pending(dict(after="../"))

    def test_dataset_identity_must_match_registered_bytes(self):
        raw = b"synthetic"
        params = dict(dataset_id="B", label="B", format="SYNTHETIC_SPOT_BOOK_JSONL",
                      binding={"schema": "myrmeon-source-binding/1"}, provenance="fixture",
                      rules_version="1", content_base64=base64.b64encode(raw).decode())
        valid = dict(dataset_id="B", sha256=hashlib.sha256(raw).hexdigest())
        for reply in (dict(valid, dataset_id="A"), dict(valid, sha256="a"*64)):
            with patch.object(bridge, "researcher", return_value=FakeClient(None, reply)):
                with self.assertRaisesRegex(bridge.BridgeFault, "DATASET_IDENTITY_MISMATCH"):
                    bridge.research_dataset_register(params)
        with patch.object(bridge, "researcher", return_value=FakeClient(None, valid)):
            self.assertEqual(bridge.research_dataset_register(params), valid)

    def test_renderer_cannot_forge_a_command_or_extra_fields(self):
        with self.assertRaises(bridge.BridgeFault):
            bridge.research_activity({"command_id": "task-" + "e" * 24})
        with self.assertRaises(bridge.BridgeFault):
            bridge.research_submit({"submit": {**SUBMIT, "command_id": "desk-" + "f" * 32}})


if __name__ == "__main__":
    unittest.main(verbosity=2)
