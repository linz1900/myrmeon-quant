"""Synthetic journal responses only. No operator profile or native process."""
from hashlib import sha256
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from operator_live import Operator


class OperatorHistory(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.operator = Operator(root, root / "program")
        self.operator.check = Mock()
        self.cli = Mock()
        self.operator.cli = Mock(return_value=self.cli)
        self.identity = "b" * 32
        self.lane = root / "live/owner-demo" / ("a" * 24)
        self.lane.mkdir(parents=True)
        self.reply = dict(mode="LIVE", lane_id=self.lane.name, account="demo",
                          strategy_id="alpha", source="journal", data=[], next_offset=None)
        self.cli.native.return_value = self.reply
        self.cli.connection_id.return_value = "pin"
        self.cli.static_operator_grant.return_value = dict(authorization_ref="owner", strategy_id="alpha")

    def read(self, section="orders", book=True):
        selected = dict(contract="selected", strategy="alpha") if book else None
        pin = sha256(json.dumps(["pin", selected], sort_keys=True).encode()).hexdigest() if book else "pin"
        self.cli.document.side_effect = [
            dict(lane=self.lane.relative_to(self.operator.root).as_posix(), strategy="alpha", review=pin, book=selected),
            dict(review_sha256=pin), dict(kind="CONTINUOUS"),
            dict(domain=dict(account="demo"), execution_risk=dict(manual_operator="owner"))]
        self.reply["section"] = section
        return self.operator.manage(dict(operation="HISTORY", id=self.identity, section=section, offset="25"))

    def test_contract_pages_preserve_full_totals_and_source(self):
        metrics = dict(orders=26, fills=58, unresolved_orders=2, unknown_orders=1,
                       failed_orders=0, partially_filled_orders=1)
        evidence = dict(order_scope="LIVE_CONTRACT", contract_id="selected", journal_stream="stream",
                        strategy_version="v2", durable_prefix=431, durable_digest="a" * 64,
                        financial_revision=19, observed_at_ns=1781234567890123456,
                        coverage="LANE_JOURNAL_STREAM", execution_metrics=metrics)
        self.reply.update(evidence, data=[{"id": "last"}], private_config="omit")
        page = self.read()
        self.assertEqual(page, dict(evidence, id=self.identity, section="orders", source="journal",
                                    data=self.reply["data"], offset=25, next_offset=None, total=26))
        self.reply.update(next_offset=50, data=[{} for _ in range(25)])
        fills = self.read("fills")
        self.assertEqual((fills["total"], fills["next_offset"]), (58, 50))
        self.cli.native.assert_called_with("myrmeon-control", "history-live", str(self.lane),
                                           "fills", "25", "25", "selected", timeout=90)

    def test_missing_null_and_zero_are_distinct(self):
        legacy = self.read()
        self.assertIsNone(legacy["total"])
        self.assertIsNone(legacy["execution_metrics"])
        self.assertNotIn("contract_id", legacy)
        self.reply.update(coverage="LANE_JOURNAL_STREAM", journal_stream="stream",
                          durable_prefix=431, durable_digest="a"*64)
        for scope in ("LIVE_MANUAL_BOOK", "LIVE_STRATEGY"):
            self.reply.update(order_scope=scope, execution_metrics=dict(orders=None, fills=0))
            self.assertIsNone(self.read(book=False)["total"])
            self.assertEqual(self.read("fills", book=False)["total"], 0)
            self.reply["execution_metrics"] = None
            self.assertIsNone(self.read(book=False)["execution_metrics"])
        self.reply.pop("order_scope")
        self.assertIsNone(self.read("decisions")["total"])

    def test_incomplete_journal_cannot_claim_empty_or_total(self):
        evidence = dict(order_scope="LIVE_CONTRACT", contract_id="selected",
                        coverage="LANE_JOURNAL_STREAM", journal_stream="stream",
                        durable_prefix=2, durable_digest="a"*64, execution_metrics=dict(orders=0))
        for key in ("durable_prefix", "durable_digest", "journal_stream", "coverage"):
            with self.subTest(key=key):
                self.reply.update(evidence)
                self.reply.pop(key)
                page = self.read()
                self.assertIsNone(page["execution_metrics"])
                self.assertIsNone(page["total"])
        self.reply.update(evidence, data=[{"id":"a"}])
        with self.assertRaisesRegex(ValueError, "Inconsistent history total"):
            self.read()
        self.reply.update(next_offset=True)
        with self.assertRaisesRegex(ValueError, "Invalid history continuation"):
            self.read()

    def test_single_request_snapshot_does_not_claim_journal_coverage(self):
        terms = dict(request_id="single", account_scope="demo",
                     order=dict(instrument="pair", venue="demo", product="SPOT"))
        self.cli.document.side_effect = [
            dict(lane=self.lane.relative_to(self.operator.root).as_posix(), strategy="personal-order",
                 review="review", personal=dict(terms=terms, digest="digest")),
            dict(review_sha256="review"), dict(kind="SINGLE_EXECUTION", execution_id="single", expires_at="later"),
            dict(domain=dict(account="demo"))] * 8
        self.operator._current_lane = Mock(return_value=self.lane)
        self.cli.personal_fingerprint.return_value = "review"
        self.cli.personal_control.return_value = dict(review_sha256="digest", orders=[dict(id="o", filled=1)])
        params = dict(operation="HISTORY", id=self.identity, section="orders", offset="0")
        page = self.operator.manage(params)
        self.assertEqual(page["data"][0]["filled_qty"], 1)
        for field in ("total", "execution_metrics", "order_scope", "contract_id", "durable_prefix"):
            self.assertIsNone(page.get(field))
        with self.assertRaisesRegex(ValueError, "fills page"):
            self.operator.manage(dict(params, section="fills"))
        self.cli.personal_control.assert_called_once_with(self.lane, "STATUS", "single")
        self.cli.native.assert_not_called()
        self.cli.personal_control.return_value = dict(review_sha256="digest", orders=None)
        self.assertIsNone(self.operator.manage(dict(operation="STATUS", id=self.identity))["orders"])
        with self.assertRaisesRegex(ValueError, "history is unavailable"):
            self.operator.manage(params)
        self.cli.personal_control.return_value = dict(review_sha256="digest", orders=[])
        empty = self.operator.manage(params)
        self.assertEqual(empty["data"], [])
        self.assertIsNone(empty["total"])

    def test_reject_misbound_scope_and_invalid_counts(self):
        for scope, selected, count in (("LIVE_CONTRACT", "other", 1), ("LIVE_CONTRACT", None, 1),
                                       ("LIVE_STRATEGY", "selected", 1), ("LIVE_CONTRACT", "selected", False),
                                       ("LIVE_CONTRACT", "selected", -1)):
            with self.subTest(scope=scope, selected=selected, count=count):
                self.reply.update(order_scope=scope, contract_id=selected, execution_metrics=dict(orders=count))
                with self.assertRaisesRegex(ValueError, "scope mismatch|Invalid execution count"):
                    self.read()


if __name__ == "__main__":
    unittest.main()
