"""Event-time bounds, complete cohort coverage and pinned Replay lineage."""

from decimal import Decimal as D
import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest

from myrmeon_event_study import aligned, trace, NS
from myrmeon_mcp_ledger import read_native_report
from myrmeon_mcp_product import Product, SCOPES
from myrmeon_mcp_policy import WORKBENCH_RESEARCH_READS
from myrmeon_mcp_rustbridge import BridgeError


class EventTime(unittest.TestCase):
    def test_reference_is_strict_and_each_event_gets_one_vote(self):
        rows = [
            ([(-2, D(8)), (-1, D(10)), (0, D(12)), (1, D(13)), (10, D(9))], [], 1),
            ([(-1, D(20)), (0, D(22))], [], -1),
            ([(0, D(50))], [], 1),
            ([(-11, D(100)), (0, D(100))], [], 1),
        ]
        graph = aligned(rows, 10)
        self.assertEqual((graph["total"], graph["usable"]), (4, 2))
        b = graph["bins"][6]
        self.assertEqual((b["n"], b["mean"], b["median"], b["lower"], b["upper"]), (2, 1000, 1000, 0, 2000))
        self.assertEqual(graph["bins"][7]["n"], 1)
        self.assertNotIn("mean", graph["bins"][8])

    def test_gap_blocks_crossing_and_thinning_does_not_imply_continuity(self):
        row = [(-3, D(2)), (0, D(1)), (25, D(5))]
        g = aligned([(row, [(10, 12)], 1)], 10, absolute=True)
        self.assertEqual(g["bins"][6]["mean"], -1)
        self.assertEqual(g["bins"][8]["n"], 0)
        t = trace("a", "PRICE", [(i, i) for i in range(500)], continuous=True)
        self.assertEqual(len(t["points"]), 240)
        self.assertFalse(t["continuous"])
        self.assertEqual(t["points"][-1][1], 499)


class Replay(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        product = Product(root / "catalog", root, None, "alice", None)
        self.t = 1797062822042623400
        self.binding = dict(
            alias="reference",
            instrument="I",
            venue="V",
            channel="QUOTE",
            product="SPOT",
            schema_version="1",
            authorized_scope="public",
        )
        order = dict(
            logical_order_id="o",
            created_at_ns=self.t,
            side="BUY",
            filled_qty="2",
            arrived_at_ns=self.t + 1,
            instrument="I",
            venue="V",
            product="SPOT",
            state="FILLED",
        )
        quality = dict(alias="reference", status="COMPLETE", channel="QUOTE", input_sha256="e" * 64)
        self.result = dict(
            orders_log=[order],
            outcome={"status": "COMPLETE"},
            fills_log=[
                dict(instrument="I", side="BUY", logical_order_id="o", at_ns=self.t + 1, price="11")
            ],
            logical_time=dict(rebase=[dict(source="reference", shift_ns=10)]),
            data_quality=dict(sources=[quality]),
            component_trace=[
                dict(
                    logical_ns=self.t,
                    values=[
                        dict(
                            instance_id="ema",
                            value=dict(numeric="5", state="READY", unit="price", available_at_ns=self.t),
                        ),
                        dict(
                            instance_id="ahead",
                            value=dict(
                                numeric="6", state="READY", unit="price", available_at_ns=self.t + 1
                            ),
                        ),
                    ],
                )
            ],
        )
        report = root / "report.json"
        report.write_text(json.dumps(self.result))
        self.config = root / "config.json"
        self.config.write_text(
            json.dumps(
                dict(
                    source_bindings=[self.binding],
                    research_input=[dict(alias="reference", dataset_id="source", sha256="e" * 64)],
                )
            )
        )
        self.task = dict(
            task_type="BACKTEST",
            task_id="task-" + "b" * 24,
            state="SUCCEEDED",
            principal="alice",
            result_path=str(report),
            config=str(self.config),
            config_sha256=hashlib.sha256(self.config.read_bytes()).hexdigest(),
            **read_native_report(report).proof(),
        )
        self.args = dict(
            task_id=self.task["task_id"],
            report_sha256=hashlib.sha256(report.read_bytes()).hexdigest(),
            event_id="o",
        )
        self.product = product
        self.ledger = SimpleNamespace(get_task=lambda key: self.task)
        self.bad = False

        def history(a):
            self.assertEqual(a["expected_sha256"], "e" * 64)
            self.assertEqual(a["start_ns"], self.t - 6 * NS - 10)
            return dict(
                rows=[
                    dict(
                        available_at_ns=self.t - 10 + i,
                        binding={
                            **self.binding,
                            "alias": "dataset-local",
                            "instrument": "other" if self.bad else "I",
                        },
                        channel="QUOTE",
                        continuity="COMPLETE",
                        payload=dict(kind="QUOTE", bid=str(10 + i), ask=str(12 + i)),
                    )
                    for i in [-1, 0]
                ],
                dataset_id="source",
                visibility_clock="available_at_ns",
                source_digest="abc",
                quality=dict(status="COMPLETE"),
                total_events=2,
                next_offset=None,
            )

        product._history = history

    def read(self, **change):
        return self.product.call("read_event_study", {**self.args, **change}, self.ledger)

    def test_product_route_rebased_time_and_actual_fills(self):
        self.assertIn("read_event_study", WORKBENCH_RESEARCH_READS)
        self.assertEqual(SCOPES["read_event_study"], ("research", "data"))
        d = self.read()
        self.assertEqual(d["sources"], ["reference", "ema · price"])
        self.assertEqual(d["layers"][0]["points"][0][0], -1e-9)
        self.assertEqual(d["aggregate"]["bins"][6]["mean"], 1000)
        self.assertEqual(d["marks"][-1], dict(name="FILL", seconds=1e-9, price=11))
        self.assertTrue(d["layers"][0]["execution"])
        self.assertEqual(self.read(group="skipped")["aggregate"]["total"], 0)

    def test_foreign_binding_or_report_never_contributes(self):
        self.bad = True
        d = self.read()
        self.assertEqual(d["status"], "EVENT_BINDING_MISMATCH")
        self.assertEqual(d["sources"], ["ema · price"])
        for args in (dict(event_id="absent"), dict(report_sha256="0" * 64)):
            with self.assertRaises(BridgeError):
                self.read(**args)
        self.config.write_bytes(b"{}")
        with self.assertRaises(BridgeError):
            self.read()
        self.task["principal"] = "bob"
        with self.assertRaisesRegex(BridgeError, "TASK_NOT_FOUND"):
            self.read()
