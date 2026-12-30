"""R02. Desktop report projection must use one proved report across fields and pages."""
import asyncio
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

import backtest_client as client
from myrmeon_mcp_ledger import read_native_report
from myrmeon_mcp_reports import page


class ClientReportProof(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.source = Path(tmp.name) / "report.json"
        self.index = Path(tmp.name) / "index.json"
        self.document = {
            "outcome": {"status": "COMPLETE"},
            "equity_summary": {"value": "1"},
            "equity_curve": ["x" * 205000],
        }
        self.source.write_bytes(json.dumps(self.document).encode())
        self.key = "task-" + "9" * 24
        self.task = dict(task_id=self.key, task_type="BACKTEST", report_identity="PINNED",
                         result_may_be_presented_as_complete=True, **read_native_report(self.source).proof())
        self.mutate = lambda args, reply: None
        self.enterContext(patch.object(client, "run", lambda callback, timeout: asyncio.run(callback(self))))

    async def call(self, tool, args):
        self.assertEqual(args["task_id"], self.key)
        if tool == "get_task":
            return {"task": self.task}
        self.assertEqual(tool, "read_backtest_result")
        reply = page(self.source, self.index, self.task, args)
        self.mutate(args, reply)
        return reply

    def test_comparison_requires_explicit_coverage(self):
        for value in (False, None, 1, "false"):
            with self.subTest(value=value):
                self.task["result_may_be_presented_as_complete"] = value
                with self.assertRaises(client.BacktestError) as error:
                    client.comparison(self.key)
                self.assertEqual(error.exception.code, "BACKTEST_RESULT_UNAVAILABLE")

    def test_projection_and_comparison_accept_all_pages_of_the_same_report(self):
        report = client.result(self.key)
        self.assertEqual(report["report_sha256"], self.task["report_sha256"])
        self.assertEqual(report["equity_curve"], self.document["equity_curve"])
        _, compared = client.comparison(self.key)
        self.assertEqual(compared["equity_summary"], self.document["equity_summary"])
        self.assertEqual(compared["equity_curve"], self.document["equity_curve"])

    def test_reject_identity_changes_even_with_an_unchanged_field_checksum(self):
        for read in (client.result, client.comparison):
            for field, offset, key, replacement in (
                (None, 0, "sha256", "0" * 64),
                (None, 0, "report_size_bytes", 1),
                ("equity_summary", 0, "report_sha256", None),
                ("equity_summary", 0, "field", "other"),
                ("equity_curve", 0, "task_id", "task-" + "a" * 24),
                ("equity_curve", 98304, "report_sha256", "0" * 64),
                ("equity_curve", 196608, "report_size_bytes", 42),
            ):
                with self.subTest(client=read.__name__, field=field, offset=offset, changed=key):
                    def mutate(args, reply):
                        if args.get("field") == field and args.get("offset", 0) == offset:
                            reply[key] = replacement

                    self.mutate = mutate
                    with self.assertRaisesRegex(client.BacktestError, "REPORT_PAGE_IDENTITY_CHANGED"):
                        read(self.key)

    def test_old_host_cannot_supply_proof_using_first_page_only(self):
        self.task.pop("report_identity")
        for read in (client.result, client.comparison):
            with self.assertRaises(client.BacktestError) as error:
                read(self.key)
            self.assertEqual(error.exception.code, "NATIVE_REPORT_UNVERIFIED")
        self.assertFalse(self.index.exists())
