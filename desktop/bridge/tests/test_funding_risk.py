"""Offline reviewed operations over a synthetic controlled desk."""
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "desktop/bridge"), str(ROOT / "tests")]
import funding_risk as risk
import test_desk_principal as fixture


class Review(unittest.TestCase):
    def setUp(self):
        desk = fixture.DeskPosting()
        desk.setUp()
        self.book = desk.book()
        self.book.update(profit_high_water="1", net_realized_profit="2.00000009",
                         profit_policy={"reinvest_bps": 3000})
        self.ctx = dict(environment="live", principal="private-operator", operator=True,
                        account_id="acct-sim", cli=fixture.cli, svc=desk.svc,
                        status=desk.status, now_ms=10, call=Mock())
        self.params = dict(action="risk_set", strategy_id="A", metric="daily_loss",
                           value="12", reason="tighten")
        self.row = dict(status="OK", scope="strategy:A", account_restricted=False,
                        account_loss_latched=False, revision=0, policy=None)
        self.ctx["call"].return_value = self.row

    def build(self, **params):
        return risk.build(self.ctx, dict(allocation_id="book-A", **params), "cmd", 60_000)

    def test_policy_manual_zero_and_scheduled(self):
        del self.book["profit_policy"]
        plan, changes = self.build(action="profit_policy", reinvest_bps="0")
        self.assertEqual(changes["before_reinvest_bps"], "UNSET")
        self.assertNotIn("period_ms", plan["request"])
        self.assertEqual(plan["request"]["reinvest_bps"], 0)
        plan, _ = self.build(action="profit_policy", reinvest_bps="3000", period_ms="60000")
        self.assertEqual(plan["request"]["period_ms"], 60_000)
        self.ctx["call"].assert_not_called()
        risk.submit(self.ctx, plan)
        self.ctx["call"].assert_called_once_with(dict(action="CONFIRM_PRINCIPAL",
            command=plan["request"], review_sha256=plan["review_sha256"]))

    def test_policy_limits(self):
        for amount in ["3001", "3.1", "-1", False]:
            with self.assertRaises(ValueError):
                self.build(action="profit_policy", reinvest_bps=amount)
        self.ctx["status"]["capital"]["grant"]["max_reinvest_bps"] = None
        with self.assertRaises(ValueError):
            self.build(action="profit_policy", reinvest_bps="0")

    def test_cash_rounding_and_concurrent_settlement(self):
        plan, change = self.build(action="settle")
        self.assertEqual(change["reinvested"], "0.30000002")
        self.assertEqual(change["retained"], "0.70000007")
        self.assertEqual(plan["request"], dict(action="SETTLE_PROFIT", allocation_id="book-A",
            command_id="cmd", grant_id="reviewed", grant_generation=3))
        for key in ("amount", "due_at_ms", "reinvest_bps"):
            with self.assertRaises(ValueError):
                self.build(action="settle", **{key: "1"})
        self.book["profit_high_water"] = self.book["net_realized_profit"]
        with self.assertRaisesRegex(ValueError, "NO_INCREMENT"):
            self.build(action="settle")
        del self.book["net_realized_profit"]
        with self.assertRaisesRegex(ValueError, "EVIDENCE"):
            self.build(action="settle")
        self.ctx["call"].assert_not_called()

    def test_first_limit_uses_only_native_boolean_preview(self):
        for metric in ("daily_loss", "drawdown_bps"):
            for evidence, expected in ((False, "NO"), (True, "YES"), (None, "UNKNOWN"),
                                       (0, "UNKNOWN"), ("false", "UNKNOWN")):
                self.row["initial_trigger"] = evidence
                plan, changes = self.build(**dict(self.params, metric=metric))
                self.ctx["call"].assert_called_with(dict(action="RISK_STATUS", scope="strategy:A",
                    initial_limit=dict(metric=metric, value="12")))
                self.assertEqual(changes["immediate_trigger"], expected)
                self.assertNotIn("initial_limit", plan["request"])
                self.assertEqual(plan["request"]["expected_revision"], 0)

    def test_first_and_tighter_thresholds(self):
        plan, changes = self.build(**self.params)
        self.assertEqual(changes["immediate_trigger"], "UNKNOWN")
        self.assertEqual(plan["request"]["expected_revision"], 0)
        self.row.update(revision=4, policy=dict(state=dict(daily_loss="15"), durable=True,
            restricted=False, valuation_fresh=True, loss_latched=False, valuation=dict(net_daily_loss="12")))
        plan, changes = self.build(**self.params)
        self.assertEqual(changes["immediate_trigger"], "YES")
        self.assertEqual(plan["request"]["expected_revision"], 4)
        for value in ["15", "16", "0", "0.000000001"]:
            with self.assertRaises(ValueError):
                self.build(**dict(self.params, value=value))
        self.row["policy"]["loss_latched"] = True
        with self.assertRaises(ValueError):
            self.build(**self.params)

    def test_no_operator_fallback_or_scope_override(self):
        for patch in [dict(action="risk_select"), dict(scope="account"), dict(strategy_id="B"),
                      dict(metric="drawdown_bps", value="10001"), dict(reason=" ")]:
            with self.assertRaises(ValueError):
                self.build(**dict(self.params, **patch))
        self.ctx["operator"] = False
        with self.assertRaises(ValueError):
            self.build(**self.params)
        self.ctx["call"].assert_not_called()

    def test_status_is_read_only_and_requires_original_acknowledgment(self):
        plan, _ = self.build(**self.params)
        call = self.ctx["call"]
        call.reset_mock()
        self.assertEqual(risk.status(self.ctx, plan)["status"], "UNKNOWN")
        call.assert_called_once_with(dict(action="RISK_STATUS", scope="strategy:A",
                                          reviewed_command=plan["request"]))
        call.return_value = dict(status="DURABLE", command_id="other", receipt=dict(sequence=8))
        self.assertEqual(risk.status(self.ctx, plan)["status"], "UNKNOWN")
        call.return_value["command_id"] = "cmd"
        for stage in ("DURABLE", "AWAITING_JOURNAL"):
            call.return_value["status"] = stage
            self.assertEqual(risk.status(self.ctx, plan)["status"], stage)
        self.assertTrue(all(args.args[0]["action"] == "RISK_STATUS" for args in call.call_args_list))
