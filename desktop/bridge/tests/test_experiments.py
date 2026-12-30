"""Desktop contract checks using a temporary report root."""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


class ResearchBridge(unittest.TestCase):
    def test_series_is_read_only(self):
        with patch.object(bridge, "researcher") as client:
            client.return_value.request.return_value = {"status":"COMPLETED"}
            args = {"run_id":"a"*64}
            self.assertEqual(bridge.research_experiments({"action":"series","input":args})["status"], "COMPLETED")
            client.return_value.request.assert_called_once_with("read_interval_series", args, timeout=120)
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_experiments({"action":"run_interval_series"})

    def test_report_exact_ids_and_pinned_body(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, MYRMEON_DATA_ROOT=temp):
            root = Path(temp) / "research-reports"
            root.mkdir()
            path = root / "study.md"
            ids = ["task-" + "a"*24, "task-" + "b"*24]
            for raw in ("[" + ", ".join(ids) + "]", "\n  - " + "\n  - ".join(ids)):
                path.write_text("---\ntask_ids: " + raw + "\n---\n# study", encoding="utf8")
                self.assertEqual(bridge.research_reports({})["reports"][0]["task_ids"], ids)
            pin = hashlib.sha256(path.read_bytes()).hexdigest()
            self.assertIn("study", bridge.research_report_md({"id": path.name, "sha256": pin})["markdown"])
            path.write_text("different", encoding="utf8")
            with self.assertRaisesRegex(bridge.BridgeFault, "REPORT_HASH_MISMATCH"):
                bridge.research_report_md({"id": path.name, "sha256": pin})
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_report_md({"id": "../study.md"})

    def test_save_as_preserves_utf8_bytes_through_json_bridge(self):
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, MYRMEON_DATA_ROOT=temp):
            root = Path(temp) / "research-reports"
            root.mkdir()
            path = root / "study.md"
            for ending in ("\n", "\r\n"):
                body = "# 研究结果 🧪" + ending + "price = 1.23" + ending
                source = (ending.join(["---", "title: 研究", "---", body])).encode("utf-8")
                path.write_bytes(source)
                digest = hashlib.sha256(source).hexdigest()
                request = dict(id=1, method="research.report_document", params=dict(id=path.name))
                reply = json.loads(json.dumps(bridge.handle(json.dumps(request)), ensure_ascii=False))
                self.assertTrue(reply["ok"], reply)
                copy = reply["result"]["markdown"].encode("utf-8")
                self.assertEqual(reply["result"]["bytes"], len(source))
                self.assertEqual(copy, source)
                self.assertEqual(hashlib.sha256(copy).hexdigest(), digest)
                self.assertEqual(bridge.research_report_md(dict(id=path.name, sha256=digest))["markdown"], body)
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), digest)
            path.write_bytes(b"\xff")
            with self.assertRaisesRegex(bridge.BridgeFault, "REPORT_UNREADABLE"):
                bridge.research_report_document(dict(id=path.name))

    def test_order_context_preserves_identity_and_limits(self):
        ns = 1780000000000000123
        def row(k):
            return dict(logical_order_id=str(k), side="BUY", instrument="X", created_at_ns=ns)
        data = dict(orders_log=[row(i) for i in range(110)],
                    fills_log=[dict(row(0), side="SELL"), dict(row(0), instrument="Y"), row(101)]
                              + [dict(row(1), price="0.20", fee="0.005", at_ns=ns)]*10)
        items = bridge.safe(bridge.entry_preview(data))
        self.assertEqual(len(items), 100)
        self.assertEqual(items[0]["fill_count"], 0)
        self.assertEqual(items[1]["fill_count"], 10)
        self.assertEqual(len(items[1]["fills"]), 8)
        self.assertEqual(items[1]["fills"][0]["at_ns"], str(ns))
        self.assertEqual(items[1]["fills"][0]["fee"], "0.005")
        self.assertEqual(bridge.entry_preview({}), [])

    def test_prediction_assets_and_js_timestamps(self):
        instrument = "pm." + "c"*64
        target = dict(target_id="sim", execution_scope=dict(venue="polymarket", product="PREDICTION_CLAIM",
                      instrument=instrument), base=instrument, quote="pUSD", capital="100", fee_bps=500,
                      prediction_settlement=dict(available_at_ns="1790000000020000001",
                                                 payout_per_share="1", evidence="test payout"))
        with patch.object(bridge, "researcher") as client:
            bridge.research_target_register(target)
            sent = client.return_value.request.call_args.args[1]
            self.assertEqual(sent["prediction_settlement"]["available_at_ns"], 1790000000020000001)
            self.assertEqual(sent["execution_scope"], target["execution_scope"])
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_target_register({**target, "quote": "USD"})
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_experiments({"action": "arbitrary", "input": {}})
            client.return_value.request.assert_called_once()

