"""Synthetic desktop market approvals. No client, service, account or network."""
import json
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import operator_live as bridge


class MarketApprovalTests(TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.op = bridge.Operator(root, root)
        self.op.check = lambda: None
        self.enterContext(patch.object(bridge, "normalize_contract", lambda obj: (obj, None)))
        self.mode = "MARKET_SUBSCRIBED"
        self.market = True

        def write(path, obj):
            with path.open("x", encoding="utf8") as stream:
                json.dump(obj, stream)

        def connect(args):
            result = dict(lane=str(root), review_sha256="a"*64, summary="fixture",
                          strategy="personal-market" if self.market else "personal-order")
            if self.market:
                result["market_only"] = True
            else:
                result["personal"] = {"terms": {"request_id": "order-1"}, "digest": "a"*64}
            if not args.confirm:
                return dict(result, status="REVIEW_REQUIRED")
            if self.mode == "ORDER":
                args.begin_submission()
                return dict(result, status="PERSONAL_ORDER_RECEIVED")
            args.begin_market_preparation()
            if self.mode == "timeout":
                raise TimeoutError
            return dict(result, status=self.mode, request_id="market-1")

        self.op.cli = lambda: SimpleNamespace(write=write, connect_live=connect,
                                              document=lambda path: json.loads(path.read_text()))

    def review(self):
        obj = self.op.review({"kind": "SINGLE_EXECUTION"}, "fixture")
        self.assertEqual(obj.get("market_only", False), self.market)
        return obj["id"], obj["review_sha256"]

    def test_preparation_is_single_use_and_never_submitted(self):
        for self.mode in ("MARKET_CHECKING", "MARKET_PENDING", "MARKET_JOURNAL", "MARKET_SUBSCRIBED"):
            args = self.review()
            result = self.op.confirm(*args)
            self.assertEqual(result["status"], self.mode)
            self.assertNotIn("execution_id", result)
            with self.assertRaises(ValueError):
                self.op.confirm(*args)
        self.assertEqual(self.op.submitted(), [])

    def test_timeout_and_domain_changes(self):
        self.mode = "timeout"
        args = self.review()
        with self.assertRaises(TimeoutError):
            self.op.confirm(*args)
        with self.assertRaises(ValueError):
            self.op.confirm(*args)
        self.mode = "ORDER"
        with self.assertRaises(ValueError):
            self.op.confirm(*self.review())
        self.market = False
        self.mode = "MARKET_SUBSCRIBED"
        with self.assertRaises(ValueError):
            self.op.confirm(*self.review())
        self.assertEqual(self.op.submitted(), [])
        self.mode = "ORDER"
        ident, digest = self.review()
        self.op.confirm(ident, digest)
        self.assertEqual([row["id"] for row in self.op.submitted()], [ident])
