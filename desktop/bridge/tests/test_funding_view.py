"""No service, account, network or dispatch. Reuse private STATUS fixtures."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tests"))
import test_desk_principal as fixtures
from funding_bridge import _OWNER_RISK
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

    def test_group_turnover_preserves_zero_and_exact_amounts(self):
        self.data.book()
        task = self.cap["grant"]["task_limits"]["trend"]
        task.pop("max_cumulative_notional", None)
        self.assertNotIn("max_cumulative_notional", project(self.ctx)["grant"]["groups"]["trend"])
        for amount in ("0", "999999999999999999.99999998"):
            task["max_cumulative_notional"] = amount
            group = project(self.ctx)["grant"]["groups"]["trend"]
            self.assertEqual(group["max_cumulative_notional"], amount)
            self.assertEqual(group["max_principal"], task["max_principal"])

    def test_inventory_draw_and_nonprincipal_refund_keep_task_history_absent(self):
        from funding_actions import build
        row = self.data.inventory()
        view = project(self.ctx)
        self.assertEqual(view["allocation_targets"], {"A": "trend"})
        self.assertIn("add", view["books"][0]["allowed_actions"])
        self.assertNotIn("return", view["books"][0]["allowed_actions"])
        self.assertEqual(view["books"][0]["top_up_limit"], "2000")
        row.update(free_cash="2", trading_limit="0.4", surplus="0.4", cash_within_book_limit="0.4",
                   deployed_capital="0", net_realized_profit="0.4", refundable_principal="0",
                   refundable_other_cash="2")
        self.assertEqual(project(self.ctx)["books"][0]["returnable"], "2")
        plan, changes = build(self.ctx, dict(action="return", allocation_id="book-B", amount="2"), "review", 60000)
        self.assertIsNone(plan["task_committed"])
        self.assertEqual((changes["other_cash"], changes["task_after"]), ("2", "2000"))
        self.cap["task_committed"] = {"trend": "0"}
        invalid = project(self.ctx)
        self.assertNotIn("allocate", invalid["allowed_actions"])
        self.assertNotIn("add", invalid["books"][0]["allowed_actions"])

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

    def test_realized_profit_and_initial_principal_come_from_owned_counters(self):
        row = self.data.book()
        row.update(principal_sources=dict(initial="800", split_in="600"), net_inflow="800",
                   unrealized_profit="7.5", net_realized_profit=None, deployed_capital="50")
        row["revolving"]["net"] = "40"
        for incomplete in ({}, {"book_realized_profit": None}):
            row.update(incomplete)
            book = project(self.ctx)["books"][0]
            self.assertIsNone(book["profit"])
            self.assertEqual(book["quote_realized_net"], "40")
        row["book_realized_profit"] = "-100"
        self.risk.update(policy=dict(valuation=dict(day_return_bps=-132)))
        view = project(self.ctx)
        book = view["books"][0]
        self.assertEqual((book["profit"], book["unrealized_profit"], book["initial_principal"]),
                         ("-100", "7.5", "800"))
        self.assertEqual(view["risk"]["day_return_bps"], -132)
        self.assertIsNone(book["returnable"])
        row["principal_sources"]["initial"] = "0"
        row["financial_view_unavailable_reason"] = "PENDING"
        book = project(self.ctx)["books"][0]
        self.assertIsNone(book["initial_principal"])
        self.assertIsNone(book["profit"])
        for key in ("reinvest_bps", "schedule", "next_due_ms", "settlement_sequence"):
            self.assertNotIn(key, book)

    def test_closed_contract_and_expired_grant_cannot_rebind_on_clock_rollback(self):
        row = self.data.book()
        row["revolving"]["closed_contract_generation"] = 1
        self.cap["contracts"] = [dict(strategy_id="A", allocation_id="book-A", contract_id="expired",
            generation=1, kind="CONTINUOUS", grant_id="reviewed", grant_generation=3, expires_at_ms=100000)]
        view = project(self.ctx)
        self.assertNotIn("contract", view["books"][0])
        self.assertIn("return", view["books"][0]["allowed_actions"])
        self.cap["grant_expired"] = True
        self.cap["source_balance"].update(funding_evidence_ready=False, exit_evidence_ready=True)
        view = project(self.ctx)
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertTrue(view["grant"]["expired"])
        self.assertEqual(set(view["books"][0]["allowed_actions"]), _OWNER_RISK | {"exit"})

    def test_book_transfer_is_independent_of_exhausted_manual_draw_limit(self):
        first = self.data.book()
        second = dict(deepcopy(first), allocation_id="book-B", strategy_id="B", principal="1200",
                      managed_principal="1100", trading_limit="1100", free_cash="1100",
                      cash_within_book_limit="1100")
        self.cap["allocations"].append(second)
        self.cap.update(allocated_principal="2000", remaining_principal="1000",
                        task_committed={"trend": "2000"}, task_remaining={"trend": "0"})
        self.cap["source_balance"]["free"] = "8000"
        view = project(self.ctx)
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertEqual(view["grant"]["groups"]["trend"]["targets"], ["A", "B"])
        for book in view["books"]:
            self.assertNotIn("add", book["allowed_actions"])
            self.assertIn("split", book["allowed_actions"])
        second["allow_additional_principal"] = False
        a, b = project(self.ctx)["books"]
        self.assertNotIn("split", a["allowed_actions"])  # B cannot receive
        self.assertIn("split", b["allowed_actions"])  # B can still transfer to A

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
        self.assertEqual(set(view["allowed_actions"]), _OWNER_RISK)
        self.assertEqual(set(view["books"][0]["allowed_actions"]), _OWNER_RISK | {"exit"})

    def test_first_authorization_and_paper_are_separate(self):
        self.ctx.update(status=dict(type="CAPITAL_RESULT", status="UNBOUND"))
        self.assertEqual(set(project(self.ctx)["allowed_actions"]), _OWNER_RISK | {"authorize"})
        self.ctx.update(environment="paper", operator=False, principal="paper", svc=dict(mode="PAPER"),
                        paper_actions=["paper_once", "authorize"], contracts=["id"])
        self.assertEqual(project(self.ctx)["allowed_actions"], ["paper_once"])
        self.ctx.update(status=dict(status="BLOCKED"))
        view = project(self.ctx)
        self.assertEqual(view["allowed_actions"], ["paper_once"])
        self.assertEqual(view["blocked_reasons"], ["CAPITAL_UNAVAILABLE"])


if __name__ == "__main__":
    unittest.main()
