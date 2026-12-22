"""A09/T16: synthetic CLI -> PREVIEW -> explicit market-only confirmation."""
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

src = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(src/"release/runtime"), str(src/"mcp")]
import Myrmeon as cli


class MarketOnly(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        self.lane = root/"live"/"owner-mock"/("a"*24)
        self.lane.mkdir(parents=True)
        self.account = dict(account_id="mock", revision=1, live_enabled=True, venue="binance", product="SPOT",
                            service_config=str(self.lane/"service.json"))
        domain = dict(venue="binance", product="SPOT", instrument="ETHUSDT", account="mock", risk_domain="fixture")
        service = dict(account_schema="myrmeon-account/2",domain=domain, fee_bps=20, execution_authorizations=[], execution_risk=dict(manual_operator="private-operator"),
                       venue=dict(credential_revision=1), account_policy=dict(schema="personal-policy/1"), limits={}, capital={})
        cli.write(self.lane/"service.json", service)
        self.account.update(registered_revision=1, registered_risk_domain="fixture",
            registered_lane_sha256=cli._desk_digest(service), approved_lane_sha256=cli._desk_digest(service))
        for name in ("control", "reader", "journal", "supervisor"):
            cli.write(self.lane/(name+".json"), {})
        self.args = SimpleNamespace(config_root=root, input=root/"intent.json", start=True, language="zh",
            account="mock", manual_operator=True, personal_desktop=True, window=False, confirm=None,
            begin_submission=Mock(), begin_market_preparation=Mock())
        self.intent = dict(kind="SINGLE_EXECUTION", execution_id="fixture",
            execution=dict(venue="binance", product="SPOT", instrument="BTCUSDT", base="BTC", quote="USDT"),
            capital="100", max_order="50", max_position_notional="100", fee_upper_bps=20,
            expires_at="2031-01-01T01:00:00+08:00",
            order=dict(side="BUY", order_type="LIMIT", price="2000", quantity="0.02", time_in_force="IOC"))
        self.preview = dict(verdict="BLOCKED", allowed=False, reason="EXECUTION_BOOK_SOURCE_PENDING",
                            review_sha256="a"*64, market_review_sha256="b"*64)
        self.operations = []
        self.replies = []
        for context in (patch.object(cli, "live_account", return_value=self.account),
                        patch.object(cli, "native", side_effect=self.native),
                        patch.object(cli, "PROGRAM", root/"program")):
            context.start()
            self.addCleanup(context.stop)
        (cli.PROGRAM/"config").mkdir(parents=True)
        template = "live-binance-spot.lane.json"
        cli.write(cli.PROGRAM/"config"/template, cli.document(src/"release/templates"/template))

    def native(self, name, *args, **kw):
        if name == "myrmeon-reader" and args == ("--polymarket-claims",):
            assert kw["request"] == [self.intent["market"]]
            return [dict(mapping="RESOLVED", outcomes=[dict(asset_id="512", name="Yes", instrument="PM_NEW")])]
        assert name == "myrmeon-control", name
        if args[-1] == "status":
            return dict(auth_generation=1, economic_restore_complete=True, send_control="AUTHORIZED", stopped=False)
        assert args[3] == "personal-order"
        request = cli.document(Path(args[-1]))
        op = request["operation"]
        self.operations.append(op)
        assert request["request_id"] == "fixture"
        if op == "PREVIEW":
            assert "review_sha256" not in request
            return dict(status="OK", request_id="fixture", **self.preview)
        if op == "PREPARE_MARKET":
            assert set(request) == {"operation", "terms", "request_id", "review_sha256"}
            assert request["review_sha256"] == "b"*64 and request["terms"]["wait_policy"] == "NO_WAIT"
            assert 0 < kw["timeout"] <= 3
            reply = self.replies.pop(0)
            if reply == "timeout":
                raise subprocess.TimeoutExpired("control", 3)
            if reply == "native-timeout":
                raise ValueError("operation timed out")
            if reply == "mismatch":
                return dict(status="MARKET_SUBSCRIBED", request_id="other")
            return dict(status=reply, request_id="fixture")
        assert op == "SUBMIT" and request["review_sha256"] == "a"*64
        return dict(status="OK", request_id="fixture")

    def run_cli(self, digest=None):
        self.args.input.unlink(missing_ok=True)
        cli.write(self.args.input, self.intent)
        self.args.confirm = digest
        return cli.connect_live(self.args)

    def test_market_then_fresh_order(self):
        review = self.run_cli()
        self.assertEqual(self.operations, ["PREVIEW"])
        self.assertTrue(review["market_only"])
        self.assertEqual(review["strategy"], "personal-market")
        self.assertIn("BTCUSDT", review["summary"])
        self.assertIn("不提交", review["summary"])
        self.assertNotIn("personal", review)
        self.assertNotIn("execution_id", review)
        self.replies = ["MARKET_CHECKING", "MARKET_JOURNAL", "MARKET_SUBSCRIBED"]
        result = self.run_cli(review["review_sha256"])
        self.assertEqual(result["status"], "MARKET_SUBSCRIBED")
        self.assertTrue(result["market_only"])
        self.args.begin_market_preparation.assert_called_once()
        self.args.begin_submission.assert_not_called()
        self.preview = dict(verdict="READY", allowed=True, review_sha256="a"*64)
        with self.assertRaises(ValueError):
            self.run_cli(review["review_sha256"])
        self.assertNotIn("SUBMIT", self.operations)
        order = self.run_cli()
        self.assertNotEqual(review["review_sha256"], order["review_sha256"])
        self.assertEqual(self.run_cli(order["review_sha256"])["status"], "PERSONAL_ORDER_RECEIVED")
        self.assertEqual(self.operations.count("SUBMIT"), 1)

    def test_inventory_guard_allows_market_only_for_prediction_claim(self):
        self.preview["reason"] = "ACCOUNT_INVENTORY_DEPENDENCIES_UNKNOWN"
        with self.assertRaisesRegex(ValueError, "Invalid market preparation"):
            self.run_cli()
        self.account.update(venue="polymarket", product="PREDICTION_CLAIM")
        service = cli.document(self.lane/"service.json")
        service["domain"].update(venue="polymarket", product="PREDICTION_CLAIM", instrument="existing")
        (self.lane/"service.json").unlink()
        cli.write(self.lane/"service.json", service)
        self.account.update(registered_revision=1, registered_risk_domain="fixture",
            registered_lane_sha256=cli._desk_digest(service), approved_lane_sha256=cli._desk_digest(service))
        template = "live-polymarket.lane.json"
        cli.write(cli.PROGRAM/"config"/template, cli.document(src/"release/templates"/template))
        self.intent = dict(kind="SINGLE_EXECUTION", execution_id="fixture", capital="15", max_order="10",
            expires_at=self.intent["expires_at"], fee_upper_bps=1000, asset_id="512", outcome="Yes", tick_size="0.01",
            order=dict(side="BUY", order_type="FAK", total_pusd="5", price="0.5"),
            market=dict(version="v2", id="101", conditionId="0x"+format(512, "064x"),
                        positionIds=["512", "513"], negRisk=False, outcomes='["Yes","No"]'))
        review = self.run_cli()
        self.assertTrue(review["market_only"])
        self.replies = ["MARKET_SUBSCRIBED"]
        self.assertEqual(self.run_cli(review["review_sha256"])["status"], "MARKET_SUBSCRIBED")
        self.args.begin_submission.assert_not_called()
        self.assertNotIn("SUBMIT", self.operations)

    def test_slow_market_check_never_submits(self):
        digest = self.run_cli()["review_sha256"]
        self.replies = ["MARKET_CHECKING", "MARKET_JOURNAL", "MARKET_SUBSCRIBED"]
        now = [0]
        def advance(_):
            now[0] += 4
        with patch.object(cli.time, "monotonic", lambda: now[0]), patch.object(cli.time, "sleep", advance):
            self.assertEqual(self.run_cli(digest)["status"], "MARKET_SUBSCRIBED")
        self.assertNotIn("SUBMIT", self.operations)
        self.args.begin_submission.assert_not_called()

    def test_gtc_timeout(self):
        self.intent["order"]["time_in_force"] = "GTC"
        self.replies = ["timeout"]
        review = self.run_cli()
        self.assertEqual(self.run_cli(review["review_sha256"])["status"], "MARKET_PENDING")
        self.args.begin_submission.assert_not_called()
        self.assertEqual(self.operations, ["PREVIEW", "PREVIEW", "PREPARE_MARKET"])

    def test_native_timeout_and_mismatched_receipt(self):
        digest = self.run_cli()["review_sha256"]
        self.replies = ["native-timeout", "mismatch"]
        self.assertEqual(self.run_cli(digest)["status"], "MARKET_PENDING")
        with self.assertRaisesRegex(ValueError, "mismatched"):
            self.run_cli(digest)
        self.assertNotIn("SUBMIT", self.operations)

    def test_order_confirmation_cannot_prepare_market(self):
        with patch.object(self, "preview", dict(verdict="READY", allowed=True, review_sha256="a"*64)):
            digest = self.run_cli()["review_sha256"]
        self.args.window = True
        with patch.object(cli, "local_live_confirm", return_value=True) as confirm, self.assertRaises(ValueError):
            self.run_cli(digest)
        confirm.assert_not_called()
        self.assertEqual(self.operations, ["PREVIEW", "PREVIEW"])

    def test_waiting_gtc_keeps_order_flow(self):
        self.intent["order"]["time_in_force"] = "GTC"
        self.intent["wait_policy"] = "UNTIL_DEADLINE"
        self.preview = dict(verdict="WAITABLE", allowed=False, reason="EXECUTION_BOOK_SOURCE_PENDING", review_sha256="a"*64)
        review = self.run_cli()
        self.assertEqual(review["strategy"], "personal-order")
        self.assertEqual(self.run_cli(review["review_sha256"])["status"], "PERSONAL_ORDER_RECEIVED")
        self.assertNotIn("PREPARE_MARKET", self.operations)

    def test_denials_and_changed_market(self):
        market = self.run_cli()["review_sha256"]
        for changes in (dict(market_review_sha256="a"*64), dict(market_review_sha256="z"),
                        dict(reason="ACCOUNT_CONFLICT"), dict(market_review_sha256=None)):
            with patch.dict(self.preview, changes), self.assertRaises(ValueError):
                self.run_cli()
        self.preview["market_review_sha256"] = "c"*64
        with self.assertRaises(ValueError):
            self.run_cli(market)
        self.assertEqual(set(self.operations), {"PREVIEW"})


if __name__ == "__main__":
    unittest.main()
