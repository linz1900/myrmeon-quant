import json
import os
from pathlib import Path
import runpy
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = ROOT/"examples/custom-strategy"
sys.path[:0] = [str(ROOT/"mcp"), str(EXAMPLES)]
import myrmeon_mcp_product as product
from myrmeon_mcp_schema import SchemaViolation, validate
from myrmeon_mcp_rustbridge import BridgeError, RustBridge

REPLAY = os.environ.get("MYRMEON_MCP_REPLAY_BIN")


def example(suffix=""):
    doc = ROOT/"docs"/f"custom-worker-template{suffix}.md"
    return json.loads(doc.read_text(encoding="utf8").split("```json")[1].split("```")[0])


class WorkerTemplate(unittest.TestCase):
    def setUp(self):
        self.args = example()
        self.spec = self.args["inventory_target"]
        self.state = Path(self.enterContext(TemporaryDirectory()))
        bridge = RustBridge(ROOT, None, None, Path(REPLAY).resolve(), None, None) if REPLAY else None
        self.api = product.Product(None, self.state, bridge, "fixture", None)

    def test_template_matches_example(self):
        self.assertEqual(self.args, example("_CN"))
        rules = runpy.run_path(str(EXAMPLES/"run.py"))["custom_rules"]
        for language in ("PYTHON", "RUST_PROCESS", "RUST"):
            self.spec["language"] = language
            validate(product.SCHEMAS["compose_strategy"], self.args)
            composition = product.inventory_composition(self.args)
            validate(product.SCHEMAS["compose_strategy"], composition)
            self.assertEqual(composition["program"]["rules"], rules(language, self.spec["source_sha256"]))

    def test_invalid_requests_never_reach_composition(self):
        for change in ({"entry":"105"}, {"size":"0"}, {"native_ioc":True}, {"command":"untrusted"}, {"language":"OTHER"},
                       {"source_sha256":"invalid"}, {"order_deadline_ns":False}, {"python_worker":True},
                       {"source_binding": dict(self.spec["source_binding"], product="PERP")},
                       {"source_binding": dict(self.spec["source_binding"], required_fields=["best_bid"])}):
            with self.subTest(change=change), self.assertRaises((BridgeError, SchemaViolation)):
                self.api.call("compose_strategy", {"inventory_target":dict(self.spec, **change)}, None)
        with self.assertRaises(SchemaViolation):
            self.api.call("compose_strategy", dict(self.args, interval={}), None)
        self.assertFalse(list(self.state.iterdir()))

    @unittest.skipUnless(REPLAY, "Set MYRMEON_MCP_REPLAY_BIN for native checks")
    def test_external_modes_and_saved_requests(self):
        for language in ("PYTHON", "RUST_PROCESS"):
            for paper in (False, True):
                spec = dict(self.spec, language=language)
                if paper:
                    spec["order_deadline_ns"] = 2000000000
                data = self.api.call("compose_strategy", {"inventory_target":spec}, None)
                self.assertTrue(data["ok"], data)
                request = data["request"]
                self.assertEqual(request["manifest"]["mode_compat"], ["BACKTEST", "PAPER"] if paper else ["BACKTEST"])
                self.assertTrue((self.state/"plans"/(data["plan_id"]+".json")).is_file())
                ref = product.sha256_text(product.canonical_json(request))
                saved = self.state/"backtest-versions"/(ref+".json")
                self.assertEqual(json.loads(saved.read_text(encoding="utf8"))["request"], request)

    @unittest.skipUnless(REPLAY, "Set MYRMEON_MCP_REPLAY_BIN for native checks")
    def test_native_ioc_requires_supported_venue_and_matching_worker(self):
        self.spec.update(native_ioc=True, order_deadline_ns=2000000000)
        with self.assertRaisesRegex(BridgeError, "native_ioc"):
            self.api.call("compose_strategy", self.args, None)
        self.spec["source_binding"]["venue"] = "binance-spot"
        for language, flag in (("PYTHON", "python_worker"), ("RUST_PROCESS", "rust_worker")):
            self.spec["language"] = language
            validate(product.SCHEMAS["compose_strategy"], self.args)
            spec = product.inventory_composition(self.args)
            self.assertIs(spec[flag], True)
            self.assertEqual(spec["execution_scope"]["venue"], "binance")
            self.assertEqual(spec["source_bindings"][0]["venue"], "binance-spot")
            data = self.api.call("compose_strategy", self.args, None)
            self.assertTrue(data["ok"], data)
            self.assertEqual(data["request"]["manifest"]["mode_compat"], ["LIVE_CONTROLLED", "LIVE"])

    @unittest.skipUnless(REPLAY, "Set MYRMEON_MCP_REPLAY_BIN for native checks")
    def test_linked_rust_requires_registry_digest(self):
        self.spec["language"] = "RUST"
        with self.assertRaisesRegex(BridgeError, "invalid custom strategy"):
            self.api.call("compose_strategy", self.args, None)
        self.assertFalse(list(self.state.iterdir()))
        registry = self.api._native("rust_functions", {})["strategies"]
        row, = [r for r in registry if (r["name"], r["version"]) == ("inventory_target", 1)]
        self.spec["source_sha256"] = row["source_sha256"]
        self.assertTrue(self.api.call("compose_strategy", self.args, None)["ok"])


if __name__ == "__main__":
    unittest.main()
