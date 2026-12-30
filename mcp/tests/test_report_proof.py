"""R02. The terminal task is the sole authority for native report bytes."""
import base64
import hashlib
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

import myrmeon_mcp_server as server
from myrmeon_mcp_ledger import DurableLedger, read_native_report
from myrmeon_mcp_product import Product
from myrmeon_mcp_rustbridge import BridgeError


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


# A and B have identical bounded summaries and lengths. Only the omitted trace differs.
A = (b'\xef\xbb\xbf{\r\n "outcome":{"status":"COMPLETE","reason":"NONE"},'
     b'"deterministic":true,"orders":1,"fills":0,"trace":["A","A","A"]}\r\n')
B = A.replace(b'"A"', b'"B"')


class ReportProof(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / "native.json"
        self.source.write_bytes(A)
        self.ledger = DurableLedger(self.root)
        self.ledger.recover()
        self.key = "task-" + "a" * 24
        self.cache = self.root / "report-index" / (self.key + ".json")
        self.product = Product(self.root / "catalog", self.root, None, server.PRINCIPAL, None)
        self.service = server.BacktestService(SimpleNamespace(ledger=self.ledger, bridge=None))
        self.enterContext(patch.object(server, "_audit"))

    def create(self, **options):
        task = dict(task_id=self.key, task_type="BACKTEST", state="RUNNING",
                    result_path=str(self.source), log_path=str(self.root / "log"),
                    command_id="report-proof", backtest_service_owned=True, principal=server.PRINCIPAL)
        return self.ledger.create_task({**task, **options})

    def public(self):
        facade = object.__new__(server.ManagementFacade)
        facade.local_workbench, facade.ledger = True, self.ledger
        return facade.tool_get_task({"task_id": self.key}).structured_content["task"]

    def read(self, **args):
        return self.product.call("read_backtest_result", {"task_id": self.key, **args}, self.ledger)

    def assert_refused(self, code, **args):
        with self.assertRaises(BridgeError) as error:
            self.read(**args)
        self.assertEqual(error.exception.code, code)
        self.assertEqual(error.exception.detail, self.key)

    def check_original(self):
        task = self.public()
        self.assertEqual(task["state"], "SUCCEEDED")
        self.assertEqual(task["report_identity"], "PINNED")
        self.assertEqual(task["report_sha256"], sha(A))
        self.assertEqual(task["report_size_bytes"], len(A))
        self.assertNotEqual(task["report_sha256"], task["result_digest"])
        self.assertNotIn("trace", task["result"])
        page = self.read(field="trace")
        self.assertEqual(page["result"], ["A"] * 3)
        self.assertEqual(page["state"], "SUCCEEDED")
        self.assertEqual(page["outcome_status"], "COMPLETE")
        self.assertIsNone(page["result_may_be_presented_as_complete"])
        self.assertEqual(page["result_verdict"], "COVERAGE_UNKNOWN")
        self.assertEqual(self.read()["result"], json.loads(A))

    def test_normal_completion_uses_one_snapshot_even_when_path_changes_before_classification(self):
        task = self.create()
        self.assertRaisesRegex(BridgeError, "RESULT_NOT_READY", self.read)
        read = Path.read_bytes
        reads = []

        def swap(path):
            raw = read(path)
            if path == self.source:
                reads.append(raw)
                self.source.write_bytes(A.replace(b"COMPLETE", b"ABORTED"))
            return raw

        with patch.object(Path, "read_bytes", swap):
            self.service.finish(task, 0)
        self.assertEqual(reads, [A])
        self.assertEqual(self.public()["state"], "SUCCEEDED")
        self.assertEqual(self.public()["report_sha256"], sha(A))
        self.assert_refused("NATIVE_REPORT_CHANGED")
        self.assertFalse(self.cache.exists())
        self.source.write_bytes(A)
        self.check_original()

    def test_supervisor_recovery_and_duplicate_finish_keep_the_original(self):
        task = self.create()
        self.service.step_queue()
        self.assertTrue(self.public()["recovered_after_restart"])
        self.check_original()
        self.source.write_bytes(B)
        self.service.finish(task, 0)
        self.assert_refused("NATIVE_REPORT_CHANGED", field="orders")
        self.source.write_bytes(A)
        self.check_original()

    def test_startup_recovery_and_locator_rebuild_never_repin_terminal_bytes(self):
        self.create(backtest_service_owned=False)
        self.ledger = DurableLedger(self.root)
        self.ledger.recover()
        self.assertTrue(self.public()["recovered_after_restart"])
        self.check_original()
        self.source.write_bytes(B)
        self.ledger.rebuild_locator_index()
        self.ledger.recover()
        self.assert_refused("NATIVE_REPORT_CHANGED")
        self.source.write_bytes(A)
        self.check_original()

    def test_on_demand_recovery(self):
        self.create(backtest_service_owned=False)
        self.assertTrue(self.public()["recovered_after_restart"])
        self.check_original()

    def test_same_size_replacement_between_pages_and_unrelated_fields(self):
        self.service.finish(self.create(), 0)
        first = self.read(limit=17)
        field = self.read(field="trace", limit=3)
        self.assertEqual(base64.b64decode(first["base64"]), A[:17])
        self.assertEqual(field["sha256"], sha(b'["A","A","A"]'))
        self.assertEqual(field["report_sha256"], sha(A))
        self.assertEqual(field["report_size_bytes"], len(A))
        stamp = self.source.stat()
        cached = self.cache.read_bytes()
        self.source.write_bytes(B)
        os.utime(self.source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        self.assertEqual(self.source.stat().st_size, len(A))
        for args in (dict(offset=first["next_offset"]), dict(field="trace", offset=field["next_offset"]),
                     dict(field="orders"), dict(field="outcome"), {}):
            self.assert_refused("NATIVE_REPORT_CHANGED", **args)
        self.assertEqual(self.cache.read_bytes(), cached)
        self.cache.unlink()
        self.assert_refused("NATIVE_REPORT_CHANGED")
        self.assertFalse(self.cache.exists())
        self.source.write_bytes(A)
        self.check_original()
        self.assertEqual(self.cache.read_bytes(), cached)
        tail = self.read(offset=first["next_offset"])
        self.assertEqual(base64.b64decode(first["base64"]) + base64.b64decode(tail["base64"]), A)

    def test_corrupt_index_cannot_redirect_fields_or_change_outcome_even_with_matching_digest(self):
        self.service.finish(self.create(), 0)
        self.check_original()
        original = self.cache.read_bytes()
        stale = json.loads(original)
        stale["fields"]["orders"] = stale["fields"]["fills"]
        stale["outcome"]["status"] = "ABORTED"
        for raw in (json.dumps(stale).encode(), b'\xff', b'{}', b'{"stamp":'):
            self.cache.write_bytes(raw)
            page = self.read(field="orders")
            self.assertEqual(page["result"], 1)
            self.assertEqual(page["outcome"]["status"], "COMPLETE")
            self.assertEqual(self.cache.read_bytes(), original)
        self.ledger.update_task(self.key, report_index_sha256="0" * 64)
        self.assert_refused("NATIVE_REPORT_INDEX_MISMATCH")
        self.assertEqual(self.cache.read_bytes(), original)

    def test_missing_truncated_and_reformatted_report_do_not_change_proof(self):
        self.service.finish(self.create(), 0)
        self.check_original()
        for raw in (b"", A[:-2], A + b" ", json.dumps(json.loads(A)).encode()):
            self.source.write_bytes(raw)
            self.assert_refused("NATIVE_REPORT_CHANGED", field="outcome")
        self.source.unlink()
        self.assert_refused("NATIVE_REPORT_UNAVAILABLE")
        self.service.finish(self.ledger.get_task(self.key), 0)
        self.source.write_bytes(A)
        self.check_original()

    def test_unwritable_cache_is_optional_and_wrong_task_id_is_refused(self):
        self.service.finish(self.create(), 0)
        with patch("myrmeon_mcp_reports.atomic_write_text", side_effect=PermissionError):
            self.check_original()
            self.assertFalse(self.cache.exists())
        wrong = {**self.ledger.get_task(self.key), "task_id": "task-" + "b" * 24}
        with patch.object(self.ledger, "get_task", return_value=wrong):
            self.assert_refused("TASK_NOT_FOUND")

    def test_legacy_completion_cannot_gain_proof_from_matching_file_or_cache(self):
        self.create(state="SUCCEEDED", result_digest=sha(A))
        self.ledger.recover()
        self.ledger.finalize_backtest_task(self.key, read_native_report(self.source), 0)
        self.assertEqual(self.public()["report_identity"], "UNKNOWN")
        self.assertIsNone(self.public()["report_sha256"])
        self.assert_refused("NATIVE_REPORT_UNVERIFIED")
        self.assertFalse(self.cache.exists())
        self.cache.parent.mkdir(exist_ok=True)
        self.cache.write_text(json.dumps({"sha256": sha(A)}))
        self.assert_refused("NATIVE_REPORT_UNVERIFIED", field="orders")
        self.assertNotIn("report_sha256", self.ledger.get_task(self.key))

    def test_verified_slice_crosses_stream_block_and_checks_the_unrequested_tail(self):
        raw = A.replace(b'"A","A","A"', b'"' + b"x" * (1 << 20) + b'"')
        self.source.write_bytes(raw)
        self.service.finish(self.create(), 0)
        self.read(limit=1)
        offset = (1 << 20) - 10
        page = self.read(offset=offset, limit=20)
        self.assertEqual(base64.b64decode(page["base64"]), raw[offset:offset + 20])
        self.source.write_bytes(raw[:-2] + b"  ")
        self.assert_refused("NATIVE_REPORT_CHANGED", field="orders")

    def test_aborted_and_refusal_reports_carry_exact_byte_identity(self):
        for index, status in enumerate(("ABORTED", "REFUSED")):
            self.key = "task-" + str(index) * 24
            raw = A.replace(b"COMPLETE", status.encode())
            if status == "REFUSED":
                raw = raw.replace(b'"outcome"', b'"schema":"myrmeon-backtest-refusal/1","outcome"')
            self.source.write_bytes(raw)
            self.service.finish(self.create(), 3 + index)
            self.assertEqual(self.public()["state"], status)
            self.assertEqual(self.read(field="outcome")["report_sha256"], sha(raw))
            self.source.write_bytes(A)
            self.assert_refused("NATIVE_REPORT_CHANGED")
