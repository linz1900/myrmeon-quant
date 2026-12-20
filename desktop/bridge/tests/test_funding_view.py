"""No service, account, network or dispatch. Reuse private STATUS fixtures."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tests"))
import test_desk_principal as fixtures
from funding_view import project


class FundingView(unittest.TestCase):
    def setUp(self):
        self.data = fixtures.DeskPosting()
        self.data.setUp()
        self.cap = self.data.cap
        self.risk = dict(type="CAPITAL_RESULT", status="OK", scope="account", revision=0,
                         account_loss_latched=False, account_restricted=False, account_valuation_fresh=None,
                         risk_increase="REQUIRES_ORDER_CHECKS", policy=None, observer={"loss_limits": {}})
        self.ctx = dict(status=self.data.status, cli=fixtures.cli, svc=self.data.svc, now_ms=10000,
                        operator=True, principal="private-operator", environment="live", account_id="acct-sim",
                        call=Mock(return_value=self.risk))

    def test_desktop_uses_native_cash_and_one_risk_read(self):
        self.data.book()
        before = deepcopy(self.data.status)
        view = project(self.ctx)
        self.assertEqual(self.data.status, before)
        self.ctx["call"].assert_called_once_with(dict(action="RISK_STATUS", scope="account"))
        self.assertEqual((view["managed_principal"], view["loss"]), ("700", "100"))
        self.assertEqual(view["allocatable"], self.cap["task_remaining"]["trend"])
        self.assertEqual(view["books"][0]["returnable"], "700")
        self.assertIn("allocate", view["allowed_actions"])
        self.assertIn("risk_set", view["books"][0]["allowed_actions"])
        self.assertNotIn("credential_binding", str(view))

    def test_unset_protection_requires_explicit_policy_and_observer_evidence(self):
        self.data.book()
        view = project(self.ctx)
        self.assertIs(view["risk"]["configured"], False)
        self.assertIs(view["books"][0]["risk"]["configured"], False)
        del self.risk["policy"], self.risk["observer"]
        view = project(self.ctx)
        self.assertNotIn("configured", view["risk"])
        self.assertNotIn("risk", view["books"][0])

    def test_add_limit_is_separate_from_new_allocation(self):
        row = self.data.book()
        source = self.cap["grant"]["principal_source"]
        source.update(rotation_tasks=[], strategies_by_task={"trend": ["A"]})
        self.cap["source_balance"]["free"] = "102.00000001"
        view = project(self.ctx)
        self.assertIsNone(view["allocatable"])
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertIn("add", view["books"][0]["allowed_actions"])
        self.assertEqual(view["books"][0]["top_up_limit"], "102.00000001")
        row["allow_additional_principal"] = False
        self.assertNotIn("top_up_limit", project(self.ctx)["books"][0])

    def test_native_settlement_schedule_and_sequence(self):
        row = self.data.book()
        book = project(self.ctx)["books"][0]
        self.assertEqual(book["schedule"], "UNSET")
        self.assertNotIn("settlement_sequence", book)
        row.update(profit_policy=dict(reinvest_bps=0), settlement_sequence=0)
        book = project(self.ctx)["books"][0]
        self.assertEqual((book["schedule"], book["reinvest_bps"], book["settlement_sequence"]), ("MANUAL", 0, "0"))
        self.assertNotIn("next_due_ms", book)
        row.update(profit_policy=dict(reinvest_bps=3000, period_ms=60000, next_due_ms=1234567890000),
                   settlement_sequence=9007199254740993)
        book = project(self.ctx)["books"][0]
        self.assertEqual((book["schedule"], book["reinvest_bps"], book["period_ms"], book["next_due_ms"]),
                         ("PERIODIC", 3000, 60000, 1234567890000))
        self.assertEqual(book["settlement_sequence"], "9007199254740993")
        del row["profit_policy"]["next_due_ms"]
        row["settlement_sequence"] = False
        book = project(self.ctx)["books"][0]
        for key in ("schedule", "next_due_ms", "settlement_sequence"):
            self.assertNotIn(key, book)

    def test_first_grant_has_explicit_zero_and_only_verified_bounds(self):
        view = project(self.ctx)
        self.assertEqual((view["managed_principal"], view["allocatable"]), ("0", "2000"))
        del self.cap["allocated_principal"]
        self.cap["source_balance"]["free"] = "7.00000001"
        view = project(self.ctx)
        self.assertIsNone(view["managed_principal"])
        self.assertEqual(view["allocatable"], "7.00000001")
        self.cap["source_balance"]["funding_evidence_ready"] = False
        self.assertIsNone(project(self.ctx)["allocatable"])

    def test_live_plan_is_not_a_preflight_or_execution(self):
        sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "mcp"))
        import funding_paper
        view = project(self.ctx)
        self.assertIn("contract_check", view["allowed_actions"])
        args = dict(action="contract_check", strategy_id="A", contract_kind="CONTINUOUS", expires_at_ms="50000")
        plan, changes = funding_paper.build(self.ctx, args, "check", 30000)
        self.assertEqual(changes["check"], "PLAN_ONLY")
        self.assertEqual(funding_paper.submit(self.ctx, plan)["message"], "PLAN_ONLY")
        self.assertEqual(self.ctx["call"].call_count, 1)

    def test_no_owner_read_for_foreign_or_task_status(self):
        self.data.book()
        for patch in (dict(operator=1), dict(principal="other"), dict(account_id="other"),
                      dict(status=dict(self.data.status, capital=dict(self.cap, task_id="trend"))),
                      dict(status=dict(self.data.status, capital=dict(self.cap, truncated=True)))):
            view = project(dict(self.ctx, **patch))
            self.assertEqual((view["books"], view["allowed_actions"], view["manual_free"]), ([], [], None))
        self.ctx["call"].assert_not_called()

    def test_no_fill_for_missing_values_or_undurable_cash(self):
        del self.data.book()["managed_principal"]
        self.assertIsNone(project(self.ctx)["managed_principal"])
        self.cap.update(projection="AWAITING_JOURNAL", pending_return_principal="100")
        view = project(self.ctx)
        self.assertEqual((view["stage"], view["in_transit"], view["allowed_actions"]), ("PENDING", "100", []))

    def test_stale_loss_readings_do_not_grant_access(self):
        self.data.book()
        self.risk.update(account_valuation_fresh=False, account_restricted=True,
                         policy=dict(state=dict(daily_loss="50", drawdown_bps=1000),
                                     valuation=dict(drawdown_bps=4, at_ns=1777777777777777777)))
        self.risk["observer"]["loss_limits"]["strategy:A"] = dict(restricted=True, loss_latched=True)
        view = project(self.ctx)
        self.assertEqual(view["risk"]["valuation_at_ns"], "1777777777777777777")
        self.assertEqual(view["risk"]["current_drawdown_bps"], 4)
        self.assertTrue(view["risk"]["configured"])
        self.assertTrue(view["books"][0]["risk"]["configured"])
        self.assertTrue(view["books"][0]["risk"]["latched"])
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertNotIn("risk_set", view["books"][0]["allowed_actions"])

    def test_bad_binding_and_missing_risk_fail_closed(self):
        self.cap["grant"]["credential_binding"] = "private-evidence"
        self.assertFalse(project(self.ctx)["allowed_actions"])
        self.ctx["call"].assert_not_called()
        self.ctx["call"].side_effect = ValueError("private-evidence")
        self.ctx.update(status=dict(type="CAPITAL_RESULT", status="UNBOUND"))
        view = project(self.ctx)
        self.assertEqual(view["allowed_actions"], [])
        self.assertIn("RISK_UNAVAILABLE", view["missing_evidence"])
        self.assertNotIn("private-evidence", str(view))

    def test_multiple_books_exact_display_only_and_no_unknown_targets(self):
        first = self.data.book()
        first["managed_principal"] = "700.00000001"
        second = dict(deepcopy(first), strategy_id="B", allocation_id="book-B", managed_principal="1.00000009")
        self.cap["allocations"].append(second)
        view = project(self.ctx)
        self.assertEqual(view["managed_principal"], "701.00000010")
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertFalse(any("return" in book["allowed_actions"] for book in view["books"]))

    def test_revocation_leaves_only_evidenced_exit(self):
        self.data.inactive(revoked=True)
        view = project(self.ctx)
        self.assertEqual(view["allowed_actions"], [])
        self.assertEqual(view["books"][0]["allowed_actions"], ["exit"])

    def test_first_authorization_and_paper_are_separate(self):
        self.ctx.update(status=dict(type="CAPITAL_RESULT", status="UNBOUND"))
        self.assertEqual(project(self.ctx)["allowed_actions"], ["authorize"])
        self.ctx.update(environment="paper", operator=False, principal="paper", svc=dict(mode="PAPER"),
                        paper_actions=["paper_once", "authorize"], contracts=["id"])
        self.assertEqual(project(self.ctx)["allowed_actions"], ["paper_once"])
        self.ctx.update(status=dict(status="BLOCKED"))
        view = project(self.ctx)
        self.assertEqual(view["allowed_actions"], ["paper_once"])
        self.assertEqual(view["blocked_reasons"], ["CAPITAL_UNAVAILABLE"])


if __name__ == "__main__":
    unittest.main()
