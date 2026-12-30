#!/usr/bin/env python3
"""I08 result-outcome semantics tests (no LLM, no network, no trusted service).

The old defect: ``myrmeon-replay`` printed a deterministic report and exited 0 even when the
real ``outcome.status`` was ABORTED, and the MCP facade judged a backtest by
``deterministic`` only. These tests pin the corrected contract end-to-end at the
management layer:

* completion is judged from ``outcome.status == "COMPLETE"`` plus determinism;
* ABORTED preserves the real partial result/input/time ranges and is never promoted;
* data-quality refusal is a distinct REFUSED state, never a success;
* a legacy report carrying only ``deterministic`` can never claim completion.
"""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from myrmeon_mcp_ledger import (
    TASK_ABORTED,
    TASK_FAILED,
    TASK_INTERRUPTED,
    TASK_REFUSED,
    TASK_SUCCEEDED,
    DurableLedger,
    classify_backtest_outcome,
)


def complete_report(**overrides):
    report = {
        "schema": "myrmeon-mc-replay-report/1",
        "deterministic": True,
        "runs": 3,
        "outcome": {"status": "COMPLETE", "reason": "NONE", "aborted": False},
        "data_quality": {"result_may_be_presented_as_complete": True},
        "input": {"consumed_events": 600, "input_rows_total": 600},
        "logical_time": {
            "first_available_at_ns": 1_700_000_000_000_000_000,
            "last_available_at_ns": 1_700_000_005_990_000_000,
        },
        "event_stream_digest": "a" * 64,
        "ledger_digest": "b" * 64,
    }
    report.update(overrides)
    return report


class OutcomeClassificationTest(unittest.TestCase):
    def test_complete_is_the_only_success(self):
        outcome = classify_backtest_outcome(complete_report(), 0)
        self.assertEqual(outcome["state"], TASK_SUCCEEDED)
        self.assertTrue(outcome["complete"])
        self.assertTrue(outcome["result_may_be_presented_as_complete"])
        self.assertIsNotNone(outcome["partial"])

    def test_accepted_incomplete_data_is_success_but_not_presentable_as_complete(self):
        report = complete_report(
            data_quality={
                "acceptance": {"policy": "ACCEPT_DECLARED_ISSUES"},
                "result_may_be_presented_as_complete": False,
            }
        )
        outcome = classify_backtest_outcome(report, 0)
        self.assertEqual(outcome["state"], TASK_SUCCEEDED)
        self.assertFalse(outcome["result_may_be_presented_as_complete"])
        self.assertIn("incomplete", outcome["detail"])

    def test_deterministic_aborted_is_never_success(self):
        """Counterexample for the old `deterministic`-only judgement."""
        report = complete_report(
            outcome={
                "status": "ABORTED",
                "reason": "EVENT_LIMIT",
                "aborted": True,
                "detail": {"aborted_runs": [{"run": 0, "reason": "EVENT_LIMIT"}]},
            }
        )
        outcome = classify_backtest_outcome(report, 3)
        self.assertEqual(outcome["state"], TASK_ABORTED)
        self.assertTrue(outcome["aborted"])
        self.assertFalse(outcome["complete"])
        self.assertFalse(outcome["result_may_be_presented_as_complete"])
        self.assertEqual(outcome["partial"]["outcome"]["status"], "ABORTED")
        # The real input/time ranges of the partial run are preserved.
        self.assertEqual(outcome["partial"]["input"]["consumed_events"], 600)
        self.assertIsNotNone(outcome["logical_time"])
        self.assertEqual(outcome["partial"]["outcome"]["detail"]["aborted_runs"][0]["run"], 0)

    def test_unknown_coverage_survives_classification(self):
        for quality in (None, {}, {"result_may_be_presented_as_complete": 1},
                        {"result_may_be_presented_as_complete": "false"}):
            with self.subTest(quality=quality):
                outcome = classify_backtest_outcome(complete_report(data_quality=quality), 0)
                self.assertEqual(outcome["state"], TASK_SUCCEEDED)
                self.assertIsNone(outcome["result_may_be_presented_as_complete"])
                self.assertIsNone(outcome["data_quality"]["result_may_be_presented_as_complete"])
                self.assertIn("without verifiable coverage", outcome["detail"])

    def test_non_deterministic_complete_is_not_success(self):
        report = complete_report(deterministic=False)
        outcome = classify_backtest_outcome(report, 3)
        self.assertEqual(outcome["state"], TASK_FAILED)
        self.assertFalse(outcome["complete"])

    def test_data_quality_refusal_record_is_refused(self):
        refusal = {
            "schema": "myrmeon-backtest-refusal/1",
            "outcome": {
                "status": "REFUSED",
                "reason": "DATA_QUALITY_REFUSED",
                "aborted": False,
                "complete": False,
                "detail": {"error": "DATA_QUALITY_NOT_ACCEPTED: GAP"},
            },
            "input": {"config": "x.json", "config_sha256": "c" * 64},
            "complete": False,
            "result_may_be_presented_as_complete": False,
        }
        outcome = classify_backtest_outcome(refusal, 4)
        self.assertEqual(outcome["state"], TASK_REFUSED)
        self.assertFalse(outcome["complete"])
        self.assertFalse(outcome["result_may_be_presented_as_complete"])
        self.assertIn("DATA_QUALITY_REFUSED", outcome["outcome_reason"])
        self.assertIsNotNone(outcome["refusal"])

    def test_refusal_without_report_is_refused(self):
        outcome = classify_backtest_outcome(None, 4)
        self.assertEqual(outcome["state"], TASK_REFUSED)
        self.assertFalse(outcome["complete"])

    def test_legacy_deterministic_only_report_cannot_claim_completion(self):
        report = complete_report()
        report.pop("outcome")
        outcome = classify_backtest_outcome(report, 0)
        self.assertEqual(outcome["state"], TASK_FAILED)
        self.assertFalse(outcome["complete"])

    def test_missing_report_with_exit_zero_is_failed(self):
        outcome = classify_backtest_outcome(None, 0)
        self.assertEqual(outcome["state"], TASK_FAILED)
        self.assertFalse(outcome["complete"])


class DurableFinalizationTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.ledger = DurableLedger(Path(self.tmp.name) / "state")

    def tearDown(self):
        self.tmp.cleanup()

    def _task(self, task_id):
        return self.ledger.create_task(
            {
                "task_id": task_id,
                "task_type": "BACKTEST",
                "state": "RUNNING",
                "principal": "test",
                "command_id": "cmd",
            }
        )

    def test_aborted_task_keeps_partial_result_and_digest(self):
        task = self._task("task-" + "1" * 24)
        report = complete_report(outcome={"status": "ABORTED", "reason": "FILL_LIMIT", "aborted": True})
        finalized = self.ledger.finalize_backtest_task(task, report, 3)
        self.assertEqual(finalized["state"], TASK_ABORTED)
        self.assertFalse(finalized["complete"])
        self.assertEqual(finalized["outcome_status"], "ABORTED")
        self.assertEqual(finalized["exit_code"], 3)
        self.assertEqual(finalized["result"]["outcome"]["status"], "ABORTED")
        self.assertEqual(len(finalized["result_digest"]), 64)
        self.assertTrue(finalized["result"]["_bounded_partial_result"])

    def test_refused_task_keeps_refusal_record(self):
        task = self._task("task-" + "2" * 24)
        refusal = {
            "schema": "myrmeon-backtest-refusal/1",
            "outcome": {"status": "REFUSED", "reason": "DATA_QUALITY_REFUSED"},
            "input": {"config": "c.json"},
        }
        finalized = self.ledger.finalize_backtest_task(task, refusal, 4)
        self.assertEqual(finalized["state"], TASK_REFUSED)
        self.assertIsNotNone(finalized["refusal"])
        self.assertEqual(finalized["exit_code"], 4)

    def test_complete_task_is_success(self):
        task = self._task("task-" + "3" * 24)
        finalized = self.ledger.finalize_backtest_task(task, complete_report(), 0)
        self.assertEqual(finalized["state"], TASK_SUCCEEDED)
        self.assertTrue(finalized["complete"])

    def test_unfinished_interrupted_task_is_not_success(self):
        task = self._task("task-" + "4" * 24)
        finalized = self.ledger.finalize_backtest_task(task, None, None)
        self.assertEqual(finalized["state"], TASK_INTERRUPTED)
        self.assertFalse(finalized["complete"])


if __name__ == "__main__":
    unittest.main()
