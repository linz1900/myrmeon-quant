"""S06. Exercise the authenticated-view boundary with synthetic worker JSONL only."""
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[2]
with patch.object(sys, "path", [str(SOURCE / "mcp"), str(SOURCE / "ui"), *sys.path]):
    from myrmeon_mcp_product import Product
    from myrmeon_mcp_rustbridge import BridgeError
    from workspace_panel import Workspace, WorkspaceConfig


def digest(value):
    return sha256(value.encode()).hexdigest()


def line(row):
    return json.dumps(row, separators=(",", ":")).encode() + b"\n"


# Mirror worker.rs::paper_trace_writer_binds_callbacks_admission_gates_and_receipts.
ENV = dict(schema="myrmeon-worker-trace/1", strategy="alpha", run="run-a", pid=123)
CALLBACK = dict(kind="STRATEGY_EVENT", observed_wall_ns=4,
                event=dict(kind="ORDER_INSTALLED", epoch=1, sequence=2, time_ns=3,
                           order_id=digest("order"), report={}))
GATE = dict(kind="ADOPTION_GATED", outcome="NO_ORDER", input_cursor=5,
            adoption_ids=[digest("candidate")], suppressed_actions=1, state_after=digest("state"))
RECEIPT = dict(**ENV, kind="RECEIPT", decision="d1", orders=1, economic_revision=8,
               disposition=dict(disposition="ACCEPTED", code=None), accepted_cursor=1)
EVENT = dict(**ENV, kind="EVENT", ordinal=1, typed=False, logical_ns=7, values=[],
             component_diagnostics={"model": {"training": "online", "model_version": 12}})
ACTIONS = [dict(kind="PLACE_IOC", venue="exchange", instrument="pair", product="SPOT",
                side="BUY", price="10", qty="1")]


class TracePages(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.control = self.root / "control.json"
        self.registry = self.root / "registry.json"
        self.path = self.registry.with_suffix(".workers") / digest("validation") / "decisions" / "worker-trace.jsonl"
        self.path.parent.mkdir(parents=True)
        self.install_id = "paper-" + digest("installation")
        self.new_path = self.path.parent / self.install_id / self.path.name
        self.meta = dict(status="OK", strategy_id="alpha", strategy_version="v1", logical_run="run-a",
                         install_id=self.install_id, trace_layout="LEGACY",
                         scope="paper-a", validation_digest=digest("validation"), trace_file=str(self.path),
                         manifest_digest=digest("manifest"), program_digest=digest("program"))
        self.product = Product(self.root / "catalog", self.root, None, "test", self.control)

    def page(self, **options):
        args = dict(section="decisions", strategy_id="alpha", strategy_version="v1", **options)
        with patch.object(self.product, "_view", return_value=dict(self.meta)):
            return self.product.call("get_paper_strategy", args, None)

    def test_mixed_rows_and_byte_cursor(self):
        self.meta.update(trace_layout="INSTALLATION_V1", trace_file=str(self.new_path))
        self.new_path.parent.mkdir()
        rows = [EVENT, dict(EVENT, kind="TYPED_EVENT", typed=True),
                dict(**ENV, kind="INTENT", ordinal=2, typed=True, actions=ACTIONS),
                dict(**ENV, kind="DECISION_GATED", ordinal=3, typed=True, suppressed_actions=ACTIONS,
                     gate={"reason": "QUALITY_DEPENDENCY_NOT_READY"}),
                ENV | CALLBACK, ENV | GATE, RECEIPT]
        self.new_path.write_bytes(b"".join(map(line, rows)))
        self.assertEqual(self.page()["data"], rows)
        first = self.page(offset=0, limit=5)
        self.assertEqual(first["trace_status"], "OBSERVED")
        self.assertNotIn("trace_file", first)
        self.assertEqual(first["next_offset"], sum(map(len, map(line, rows[:5]))))
        last = self.page(offset=first["next_offset"])
        self.assertEqual(first["data"] + last["data"], rows)
        self.assertIsNone(last["next_offset"])

    def test_only_exact_legacy_shapes_are_installation_evidence(self):
        invalid = [dict(CALLBACK, strategy=None), dict(CALLBACK, run="foreign"),
                   dict(CALLBACK, event=dict(CALLBACK["event"], report={"strategy": "foreign"})),
                   dict(GATE, pid=123), dict(GATE, suppressed_actions=False),
                   dict(GATE, adoption_ids=["foreign"]), dict(GATE, state_after="foreign"),
                   dict(GATE, schema="myrmeon-worker-trace/2"), {"kind": "OTHER"}]
        self.path.write_bytes(b"".join(map(line, [CALLBACK, *invalid, GATE, RECEIPT])))
        result = self.page(offset=0)
        self.assertEqual(result["data"], [dict(CALLBACK, legacy="INSTALLATION_ONLY"),
                                          dict(GATE, legacy="INSTALLATION_ONLY"), RECEIPT])
        self.assertEqual(result["trace_status"], "PARTIAL")
        self.assertEqual(result["trace_coverage"]["skipped_rows"], len(invalid))
        self.assertEqual(result["trace_coverage"]["legacy_rows"], 2)
        self.assertNotIn("foreign", json.dumps(result))

    def test_bad_identity_and_malformed_rows_do_not_consume_limit(self):
        nested = []
        for _ in range(65):
            nested = [nested]
        bad = [dict(EVENT, values=nested), dict(EVENT, logical_ns=2**63), dict(EVENT, strategy="foreign"),
               dict(EVENT, run="foreign"), dict(EVENT, pid=True),
               dict(EVENT, schema=None), dict(EVENT, scope="foreign"), dict(EVENT, kind=[]),
               {k: v for k, v in EVENT.items() if k != "strategy"}, dict(RECEIPT, orders="bad"),
               dict(ENV, **GATE, legacy=True), None, 2, ["foreign"]]
        malformed = [b"\xff\n", b"{\n", b"[" * 2000 + b"]" * 2000 + b"\n",
                     b'{"strategy":"foreign",' + line(EVENT)[1:],
                     line(dict(EVENT, values=[float("nan")])), line(dict(EVENT, values=["\udcff"]))]
        self.path.write_bytes(line(EVENT) + b"".join(map(line, bad)) + b"".join(malformed)
                              + line(RECEIPT) + line(ENV | CALLBACK))
        result = self.page(offset=0, limit=2)
        self.assertEqual(result["data"], [EVENT, RECEIPT])
        self.assertEqual(result["trace_coverage"]["skipped_rows"], len(bad) + len(malformed))
        self.assertNotIn("foreign", json.dumps(result))
        self.assertEqual(self.page(offset=result["next_offset"])["data"], [ENV | CALLBACK])
        self.assertEqual(self.page(limit=2)["data"], [RECEIPT, ENV | CALLBACK])

    def test_pending_write_and_missing_file(self):
        waiting = self.page()
        self.assertNotIn("trace_file", waiting)
        self.assertEqual(waiting["trace_status"], "WAITING_FOR_WORKER_TRACE")
        self.path.write_bytes(line(EVENT) + line(RECEIPT)[:-1])
        result = self.page(offset=0)
        self.assertTrue(result["trace_coverage"]["pending_tail"])
        self.assertEqual(result["end_offset"], len(line(EVENT)))
        self.assertIsNone(result["next_offset"])
        with self.path.open("ab") as stream:
            stream.write(b"\n")
        self.assertEqual(self.page(offset=result["end_offset"])["data"], [RECEIPT])

    def test_offsets_and_oversized_rows_never_parse_a_suffix(self):
        self.path.write_bytes(b"X" + line(EVENT) + line(RECEIPT))
        self.assertEqual(self.page(offset=1)["data"], [RECEIPT])
        self.path.write_bytes(b"X" * 2_000_001 + line(EVENT) + line(RECEIPT))
        self.assertEqual(self.page(offset=0)["data"], [RECEIPT])
        self.path.write_bytes(b"X" * 4_000_000 + line(EVENT) + line(RECEIPT))
        first = self.page(offset=0)
        self.assertEqual(first["data"], [])
        self.assertEqual(first["next_offset"], 4_000_000)
        self.assertTrue(first["trace_coverage"]["ends_mid_row"])
        self.assertEqual(self.page(offset=first["next_offset"])["data"], [RECEIPT])

    def test_tail_keeps_first_complete_row_but_excludes_a_suffix(self):
        tail = (line(EVENT) + line(RECEIPT)).rjust(512_000, b" ")
        self.path.write_bytes(b"X\n" + tail)
        complete = self.page()
        self.assertEqual(complete["data"], [EVENT, RECEIPT])
        self.assertEqual(complete["trace_status"], "OBSERVED")
        self.path.write_bytes(b"XX" + tail)
        clipped = self.page()
        self.assertEqual(clipped["data"], [RECEIPT])
        self.assertTrue(clipped["trace_coverage"]["starts_mid_row"])
        self.assertEqual(clipped["trace_status"], "PARTIAL")

    def test_metadata_must_bind_file_before_reading_legacy_payloads(self):
        self.path.write_bytes(line(GATE))
        for key, value in (("strategy_id", "foreign"), ("strategy_version", "foreign"), ("logical_run", None),
                           ("scope", ""), ("validation_digest", digest("foreign")),
                           ("install_id", "paper-../foreign"), ("trace_layout", "UNKNOWN"),
                           ("trace_layout", "INSTALLATION_V1"), ("trace_file", str(self.new_path)),
                           ("trace_file", str(self.root / "foreign" / "worker-trace.jsonl"))):
            with self.subTest(key=key), patch.dict(self.meta, {key: value}), self.assertRaises(BridgeError) as exc:
                self.page()
            self.assertEqual(exc.exception.code, "WORKER_TRACE_UNAVAILABLE")
            self.assertNotIn("foreign", str(exc.exception))

    def test_new_trace_never_falls_back_to_old_path_or_accepts_unbound_rows(self):
        self.path.write_bytes(line(EVENT) + line(CALLBACK))
        self.meta.update(trace_layout="INSTALLATION_V1", trace_file=str(self.new_path))
        self.assertEqual(self.page()["trace_status"], "WAITING_FOR_WORKER_TRACE")
        self.new_path.parent.mkdir()
        self.new_path.write_bytes(line(CALLBACK) + line(GATE) + line(RECEIPT))
        result = self.page()
        self.assertEqual(result["data"], [RECEIPT])
        self.assertEqual(result["trace_coverage"]["skipped_rows"], 2)
        self.assertEqual(result["trace_coverage"]["legacy_rows"], 0)
        for field in ("trace_layout", "install_id"):
            with patch.dict(self.meta), self.assertRaises(BridgeError):
                self.meta.pop(field)
                self.page()
        with patch.dict(self.meta, install_id="paper-" + digest("other")), self.assertRaises(BridgeError):
            self.page()

    def test_repeated_validation_digest_never_reuses_metrics(self):
        self.control.write_bytes(line(dict(mode="PAPER", scope="paper-a", control_addr="127.0.0.1:1")))
        workspace = Workspace("PAPER", WorkspaceConfig(self.root, self.control, None))
        current = dict(strategy_id="alpha", strategy_version="v1", install_id=self.install_id,
                       manifest_digest=digest("manifest"), validation_digest=digest("validation"),
                       order_timeline=dict(scope="paper-a", logical_run="run-a"))
        old = dict(current, install_id="paper-" + digest("first"))
        interim = dict(current, install_id="paper-" + digest("second"), strategy_version="v2",
                       validation_digest=digest("other"))
        history = {old["install_id"]: old, interim["install_id"]: interim}

        def metrics(row, previous=history, selected=None):
            self.registry.write_bytes(line(dict(schema="myrmeon-paper-registry/1", scope="paper-a",
                                                entries={"alpha": row}, history=previous)))
            return workspace.learning_metrics(selected or row, registry=self.registry)

        self.path.write_bytes(line(EVENT))
        self.assertEqual(metrics(current), [])
        self.assertEqual(metrics(current, previous={self.install_id: current}), [])
        self.assertEqual(metrics(current, previous={self.install_id: interim}), [])
        self.assertEqual(metrics(current, previous={"bad-key": current}), [])
        isolated_old = dict(old, trace_layout="INSTALLATION_V1")
        self.assertEqual([r["model_version"] for r in metrics(current, {old["install_id"]: isolated_old})], [12])
        self.assertEqual(metrics(dict(current, trace_layout="LEGACY")), [])
        installed = dict(current, trace_layout="INSTALLATION_V1")
        self.assertEqual(metrics(installed), [])
        self.new_path.parent.mkdir()
        fresh = dict(EVENT, component_diagnostics={"model": {"training": "online", "model_version": 90}})
        self.new_path.write_bytes(line(fresh))
        self.assertEqual([r["model_version"] for r in metrics(installed)], [90])
        self.assertEqual(metrics(installed, selected=old), [])
        self.assertEqual(metrics(installed, selected=dict(installed, install_id=old["install_id"])), [])

    def test_learning_metrics_do_not_cross_run_or_registry_scope(self):
        self.control.write_bytes(line(dict(mode="PAPER", scope="paper-a", control_addr="127.0.0.1:1")))
        row = dict(strategy_id="alpha", strategy_version="v1", install_id=self.install_id,
                   manifest_digest=digest("manifest"), validation_digest=digest("validation"),
                   order_timeline=dict(scope="paper-a", logical_run="run-a"))
        registry = dict(schema="myrmeon-paper-registry/1", scope="paper-a", entries={"alpha": row})
        self.registry.write_bytes(line(registry))
        workspace = Workspace("PAPER", WorkspaceConfig(self.root, self.control, None))
        other = dict(EVENT, component_diagnostics={"foreign": {"training": "online", "model_version": 55}})
        self.path.write_bytes(line(EVENT) + line(dict(other, run="wrong")) + line(dict(other, strategy="other"))
                              + line(dict(other, pid=0)) + line(GATE) + b"\xff\n")
        self.assertEqual([r["model_version"] for r in workspace.learning_metrics(row, registry=self.registry)], [12])
        for timeline in ({}, dict(scope="paper-b", logical_run="run-a"), dict(scope="paper-a", logical_run="run-b")):
            with self.subTest(timeline=timeline):
                changed = dict(row, order_timeline=timeline)
                self.assertEqual(workspace.learning_metrics(changed, registry=self.registry), [])
                self.registry.write_bytes(line(dict(registry, entries={"alpha": changed})))
                self.assertEqual(workspace.learning_metrics(changed, registry=self.registry), [])
                self.registry.write_bytes(line(registry))


if __name__ == "__main__":
    main()
