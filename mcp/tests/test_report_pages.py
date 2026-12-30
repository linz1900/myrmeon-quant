"""Native report bytes stay stable across bounded top-level field reads."""
import base64
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from myrmeon_mcp_ledger import read_native_report
from myrmeon_mcp_reports import page
from myrmeon_mcp_rustbridge import BridgeError


class ReportPages(unittest.TestCase):
    def test_nested_utf8_ranges_and_index_reuse(self):
        value = [{"price": "12.69", "text": '"{],\\' + chr(0x4EA4)}] * 1000
        detail = json.dumps(value, ensure_ascii=False, indent=1).encode()
        outcome = {"status": "COMPLETE"}
        document = b'{"outcome": {"status": "COMPLETE"}, "trace":' + detail + b', "last":true}'
        task = {"task_id": "example"}
        with tempfile.TemporaryDirectory() as tmp:
            source, cached = Path(tmp) / "native.json", Path(tmp) / "index.json"
            source.write_bytes(document)
            task.update(read_native_report(source).proof())
            full = page(source, cached, task, {"limit": 1})
            self.assertEqual(full["sha256"], hashlib.sha256(document).hexdigest())
            self.assertEqual(full["fields"], ["outcome", "trace", "last"])
            index_time = cached.stat().st_mtime_ns
            result = bytearray()
            offset = 0
            while offset is not None:
                result_page = page(source, cached, task, {"field": "trace", "offset": offset, "limit": 1357})
                result.extend(base64.b64decode(result_page["base64"]))
                self.assertEqual(result_page["sha256"], hashlib.sha256(detail).hexdigest())
                self.assertEqual(result_page["fields"], full["fields"])
                offset = result_page["next_offset"]
            self.assertEqual(result, detail)
            self.assertEqual(cached.stat().st_mtime_ns, index_time)
            self.assertEqual(page(source, cached, task, {"offset": len(document) + 100})["base64"], "")
            self.assertIs(page(source, cached, task, {"field": "last"})["result"], True)
            source.write_bytes(b'{"outcome":{"status":"ABORTED"}}')
            with self.assertRaisesRegex(BridgeError, "NATIVE_REPORT_CHANGED"):
                page(source, cached, task, {})

    def test_large_outcome_metadata_remains_bounded_and_all_detail_is_readable(self):
        task = {"task_id": "refusal", "outcome_status": "REFUSED", "outcome_reason": "DATA_QUALITY_REFUSED"}
        outcome = {"status": "REFUSED", "detail": "x" * 50000}
        with tempfile.TemporaryDirectory() as tmp:
            source, cached = Path(tmp) / "native.json", Path(tmp) / "index.json"
            source.write_text(json.dumps({"outcome": outcome}), encoding="utf-8")
            task.update(read_native_report(source).proof())
            info = page(source, cached, task, {"limit": 100})
            self.assertEqual(info["outcome"]["full_detail_field"], "outcome")
            self.assertEqual(page(source, cached, task, {"field": "outcome", "limit": 98000})["result"], outcome)
