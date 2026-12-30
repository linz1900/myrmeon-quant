"""Finite, read-only allocation capacity over private native STATUS fixtures."""
from copy import deepcopy
from decimal import localcontext
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_funding_view as fixture
from funding_view import _desk_actions, project


class FundingCapacity(unittest.TestCase):
    def setUp(self):
        base = fixture.FundingView()
        base.setUp()
        self.ctx, self.data, self.cap = base.ctx, base.data, base.cap
        self.grant = self.cap["grant"]
        self.source = self.grant["principal_source"]
        self.balance = self.cap["source_balance"]

    def second(self, amount="500"):
        self.grant["task_limits"]["other"] = dict(max_principal=amount, allow_additional_principal=False)
        self.source["strategies_by_task"]["other"] = ["C", "D"]
        self.cap["task_remaining"]["other"] = amount

    def unknown(self):
        view = project(self.ctx)
        self.assertNotIn("aggregate_allocatable", view)
        self.assertNotIn("allocatable_by_task", view)
        return view

    def disable(self, principal=True, deadline=True):
        if principal:
            self.grant["principal_limit"] = {"mode": "OFF"}
            self.cap["remaining_principal"] = {"mode": "OFF"}
        if deadline:
            self.grant["expires_at_ms"] = {"mode": "OFF"}

    def test_independent_modes_preserve_commitments_task_caps_and_cash(self):
        self.data.book()
        self.second("1800")
        for principal, deadline in ((False, False), (True, False), (False, True), (True, True)):
            with (self.subTest(principal=principal, deadline=deadline), patch.dict(self.grant),
                  patch.dict(self.cap), patch.dict(self.balance)):
                self.disable(principal, deadline)
                before = deepcopy(self.cap)
                view = project(self.ctx)
                self.assertEqual(self.cap, before)
                self.assertEqual(view["aggregate_allocatable"], "3000" if principal else "2200")
                self.assertEqual(view["allocatable_by_task"], {"trend": "1200", "other": "1800"})
                self.assertEqual((view["loss"], view["managed_principal"]), ("100", "700"))
                grant = view["grant"]
                self.assertIs(grant["principal_limit_disabled"], principal)
                self.assertIs(grant["deadline_disabled"], deadline)
                self.assertIs(grant["expired"], False)
                self.assertEqual(grant["committed"], "800")
                self.assertEqual("expires_at_ms" in grant, not deadline)
                self.assertEqual("principal_limit" in grant, not principal)
                self.assertEqual("remaining" in grant, not principal)
                if not deadline:
                    self.assertEqual(grant["expires_at_ms"], self.grant["expires_at_ms"])
                if not principal:
                    self.assertEqual((grant["principal_limit"], grant["remaining"]), ("3000", "2200"))
                self.assertNotIn("grant_switches_available", view)
                self.assertIn("allocate", view["allowed_actions"])
                self.assertIn("revoke", view["allowed_actions"])
                self.assertEqual("renew" in view["allowed_actions"], not deadline and not principal)
                self.balance["free"] = "5.00000001"
                view = project(self.ctx)
                self.assertEqual(view["aggregate_allocatable"], self.balance["free"])
                self.assertEqual(view["allocatable_by_task"], dict.fromkeys(("trend", "other"), self.balance["free"]))

    def test_only_authorizable_controlled_spot_desk_offers_switches(self):
        self.ctx.update(status=dict(type="CAPITAL_RESULT", status="UNBOUND"))
        view = project(self.ctx)
        self.assertIn("authorize", view["allowed_actions"])
        self.assertIs(view["grant_switches_available"], True)
        for obj, changes in ((self.ctx, dict(operator=False)), (self.ctx, dict(principal="delegate")),
                             (self.ctx["call"].return_value, dict(account_restricted=True))):
            with patch.dict(obj, changes):
                self.assertNotIn("grant_switches_available", project(self.ctx))
        self.ctx.update(environment="paper", operator=False, svc=dict(mode="PAPER"))
        self.assertNotIn("grant_switches_available", project(self.ctx))

    def test_only_a_finite_active_deadline_can_offer_reviewed_extension(self):
        self.disable(deadline=False)
        self.ctx["status"]["grant_extension_review"] = dict(
            grant_id=self.grant["grant_id"], grant_generation=self.grant["grant_generation"],
            previous_expires_at_ms=self.grant["expires_at_ms"], auth_generation=1,
            reviewed_grant_digest="0" * 64, grant_sha256=self.ctx["cli"]._desk_digest(self.grant))
        self.assertIn("renew", project(self.ctx)["allowed_actions"])
        with patch.dict(self.cap, grant_expired=True):
            self.assertNotIn("renew", project(self.ctx)["allowed_actions"])
        self.disable()
        self.assertNotIn("renew", project(self.ctx)["allowed_actions"])

    def test_off_single_task_top_up_and_revocation(self):
        self.data.book()
        self.disable()
        self.ctx["now_ms"] = 2**62
        for free, amount in (("9200", "1200"), ("9.00000001", "9.00000001")):
            self.balance["free"] = free
            view = project(self.ctx)
            self.assertEqual(view["allocatable"], amount)
            self.assertEqual(view["books"][0]["top_up_limit"], amount)
            self.assertEqual(view["books"][0]["returnable"], "700")
        self.balance["free"] = "0"
        view = project(self.ctx)
        self.assertEqual(view["aggregate_allocatable"], "0")
        self.assertNotIn("add", view["books"][0]["allowed_actions"])
        self.grant["revoked"] = True
        self.balance.update(funding_evidence_ready=False, exit_evidence_ready=True)
        view = self.unknown()
        self.assertIn("GRANT_INACTIVE", view["blocked_reasons"])
        self.assertIn("exit", view["books"][0]["allowed_actions"])

    def test_off_account_ceiling_deducts_commitments_even_when_cash_has_grown(self):
        row = self.data.book()
        self.second("1000")
        self.grant["task_limits"]["trend"]["max_principal"] = "10000"
        self.cap["allocations"].append(dict(deepcopy(row), allocation_id="book-C", strategy_id="C", task_id="other"))
        self.cap.update(allocated_principal="1600", task_committed={"trend": "800", "other": "800"},
                        task_remaining={"trend": "9200", "other": "200"})
        self.balance["free"] = "12000"
        self.disable()
        view = project(self.ctx)
        self.assertEqual(view["account_limit"], "10000")
        self.assertEqual(view["aggregate_allocatable"], "8400")
        self.assertEqual(view["allocatable_by_task"], {"trend": "8400"})
        self.assertEqual(view["allocatable"], "8400")
        self.assertEqual(view["books"][0]["top_up_limit"], "8400")
        self.assertNotIn("remaining", view["grant"])
        del self.cap["allocated_principal"]
        view = self.unknown()
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertNotIn("add", view["books"][0]["allowed_actions"])

    def test_off_never_waives_account_evidence_or_expiry(self):
        self.data.book()
        self.disable(deadline=False)
        for target, changes in (
            (self.ctx, dict(now_ms=self.grant["expires_at_ms"])),
            (self.cap, dict(grant_expired=True)),
            (self.cap, dict(pending_return_principal="1")),
            (self.cap, dict(allocated_principal="799")),
            (self.cap, dict(task_remaining={"trend": "1201"})),
            (self.balance, dict(financial_revision=5)),
            (self.balance, dict(funding_evidence_ready=False)),
            (self.ctx["call"].return_value, dict(account_restricted=True)),
            (self.ctx["call"].return_value, dict(account_loss_latched=True)),
        ):
            with self.subTest(changes=changes), patch.dict(target, changes):
                self.unknown()

    def test_grant_requires_exact_modes_and_matching_remaining(self):
        off = {"mode": "OFF"}
        for target, key in ((self.grant, "principal_limit"), (self.grant, "expires_at_ms"),
                            (self.cap, "remaining_principal")):
            for bad in (None, 0, False, "OFF", {}, {"mode": "off"}, {"mode": "OFF", "value": "1"}):
                with self.subTest(key=key, bad=bad), patch.dict(target, {key: bad}):
                    self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
            with patch.dict(target):
                del target[key]
                self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        for target, changes in ((self.grant, dict(principal_limit=off)), (self.grant, dict(principal_limit="0")),
                                (self.cap, dict(remaining_principal=off))):
            with patch.dict(target, changes):
                self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        self.disable()
        for target, changes in ((self.cap, dict(grant_expired=True)), (self.cap, dict(remaining_principal="0")),
                                (self.grant["task_limits"]["trend"], dict(max_principal=off))):
            with patch.dict(target, changes):
                self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        self.ctx["call"].assert_not_called()

    def test_off_excludes_other_products_wallet_and_delegated_scope(self):
        self.disable()
        for target, changes in (
            (self.grant, dict(account_liability="FULL_USD_M_WALLET")),
            (self.grant, dict(credential_binding="a" * 64)),
            (self.source, dict(product="PREDICTION_CLAIM")),
            (self.source, dict(mode="LIVE")),
            (self.source, dict(account="another")),
            (self.grant, dict(principal_source=None)),
            (self.cap, dict(task_id="trend")),
        ):
            with self.subTest(changes=changes), patch.dict(target, changes):
                self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        with patch.dict(self.grant, principal="viewer"), patch.dict(self.ctx, principal="viewer"):
            self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        with patch.dict(self.grant):
            del self.grant["principal_source"]
            self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        self.ctx["call"].assert_not_called()

    def test_paper_finite_grant_preserves_book_actions_but_rejects_switches(self):
        self.data.book()
        self.ctx.update(environment="paper", account_id="paper-lane", operator=False,
                        paper_book_actions={"book-A": ["paper_activate"]})
        self.ctx["svc"]["mode"] = self.source["mode"] = "PAPER"
        self.grant["credential_binding"] = self.ctx["cli"]._desk_digest(self.ctx["svc"])
        self.assertEqual(project(self.ctx)["books"][0]["allowed_actions"], ["paper_activate"])
        self.disable()
        self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])

    def test_authenticated_personal_live_desk_refuses_switched_grants(self):
        svc = self.ctx["svc"]
        svc["mode"] = self.source["mode"] = "LIVE"
        svc["account_schema"] = "myrmeon-account/2"
        del svc["capital_fixture_authority_dir"], svc["venue"]["addr"]
        svc["venue"]["adapter"] = "BINANCE_NATIVE_LIVE"
        self.ctx["status"]["desk_binding"] = self.grant["credential_binding"] = "b" * 64
        self.ctx.update(owner=dict(binding="b" * 64), personal={}, watch_deadline=2**63)
        self.assertIn("allocate", project(self.ctx)["allowed_actions"])
        for principal, deadline in ((True, False), (False, True), (True, True)):
            with patch.dict(self.grant), patch.dict(self.cap):
                self.disable(principal, deadline)
                self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])
        self.ctx.update(status=dict(type="CAPITAL_RESULT", status="UNBOUND", desk_binding="b" * 64,
                                    source_balance=dict(self.balance, exit_evidence_ready=False)))
        view = project(self.ctx)
        self.assertIn("authorize", view["allowed_actions"])
        self.assertNotIn("grant_switches_available", view)

    def test_shared_cash_and_grant_bound_each_apply_once(self):
        self.second("1800")
        before = deepcopy(self.cap)
        view = project(self.ctx)
        self.assertEqual(before, self.cap)
        self.ctx["call"].assert_called_once_with(dict(action="RISK_STATUS", scope="account"))
        self.assertIsNone(view["allocatable"])
        self.assertEqual(view["aggregate_allocatable"], "3000")
        self.assertEqual(view["allocatable_by_task"], {"trend": "2000", "other": "1800"})
        self.assertNotIn("MISSING_LIMIT", view["missing_evidence"])
        self.balance["free"] = "123.00000001"
        view = project(self.ctx)
        self.assertEqual(view["aggregate_allocatable"], self.balance["free"])
        self.assertEqual(view["allocatable_by_task"], dict.fromkeys(("trend", "other"), self.balance["free"]))
        self.assertEqual(view["grant"]["committed"], "0")

    def test_multiple_recipients_count_each_task_once_with_exact_decimals(self):
        self.second("0.00000001")
        with localcontext() as context:
            context.prec = 6
            view = project(self.ctx)
        self.assertEqual(view["aggregate_allocatable"], "2000.00000001")
        self.assertEqual(len(view["allocation_targets"]), 4)
        self.source["strategies_by_task"]["other"] = ["A"]
        self.assertIn("UNVERIFIED_SCOPE", self.unknown()["blocked_reasons"])

    def test_prediction_draw_is_shared_after_scope_validation(self):
        self.second()
        self.source["product"] = "PREDICTION_CLAIM"
        self.balance.update(free="700", funding_limit="98.10845678")
        groups = {task: {} for task in self.grant["task_limits"]}
        view = dict(grant=dict(groups=groups), allowed_actions=[], books=[], blocked_reasons=[])
        _desk_actions(self.ctx, view, self.cap, self.balance, True)
        self.assertEqual(view["aggregate_allocatable"], "98.10845678")
        self.assertEqual(view["allocatable_by_task"], dict.fromkeys(groups, "98.10845678"))

    def test_single_task_preserves_amount_and_requires_totals_for_aggregate(self):
        self.data.book()
        view = project(self.ctx)
        self.assertEqual(view["loss"], "100")
        self.assertEqual(view["allocatable"], "1200")
        self.assertEqual(view["aggregate_allocatable"], "1200")
        self.assertEqual(view["allocatable_by_task"], {"trend": "1200"})
        with patch.dict(self.balance, financial_revision=5):
            self.unknown()
        del self.cap["allocated_principal"]
        self.assertEqual(self.unknown()["allocatable"], "1200")

    def test_rotation_only_or_add_only_does_not_supply_new_capacity(self):
        self.data.book()
        self.second()
        for rotation, additional in (([], True), (["trend"], False)):
            self.source["rotation_tasks"] = rotation
            self.grant["task_limits"]["trend"]["allow_additional_principal"] = additional
            view = project(self.ctx)
            self.assertEqual(view["aggregate_allocatable"], "500")
            self.assertEqual(view["allocatable_by_task"], {"other": "500"})
            self.assertEqual(view["allocatable"], "500")
            self.assertNotIn("B", view["allocation_targets"])

    def test_returned_zero_is_still_funding_history(self):
        row = self.data.book()
        row.update(principal="0", managed_principal="0", trading_limit="0", free_cash="0",
                   cash_within_book_limit="0", net_realized_profit="0",
                   principal_sources=dict(initial="800", added="0", split_in="0", split_out="0"))
        row["revolving"].update(returned_principal="800", principal_loss="0", net="0")
        self.cap.update(allocated_principal="0", remaining_principal="3000",
                        task_committed={"trend": "0"}, task_remaining={"trend": "2000"})
        self.grant["task_limits"]["trend"]["allow_additional_principal"] = False
        self.assertEqual(project(self.ctx)["aggregate_allocatable"], "0")
        self.cap["task_committed"].clear()
        self.unknown()

    def test_exhausted_cash_and_exhausted_task_are_known_zero(self):
        with patch.dict(self.balance, free="0"):
            view = project(self.ctx)
            self.assertEqual(view["aggregate_allocatable"], "0")
            self.assertEqual(view["allocatable_by_task"], {})
            self.assertNotIn("allocate", view["allowed_actions"])
        self.data.book()
        self.grant["task_limits"]["trend"]["max_principal"] = "800"
        self.cap["task_remaining"]["trend"] = "0"
        self.assertEqual(project(self.ctx)["aggregate_allocatable"], "0")

    def test_pending_malformed_or_incomplete_evidence_never_produces_partial_totals(self):
        self.second()
        for obj, changes in (
            (self.cap, dict(pending={"command_id": "pending"})),
            (self.cap, dict(pending_return_principal="1")),
            (self.cap, dict(remaining_principal="2999")),
            (self.cap, dict(task_committed={"other": "0"})),
            (self.cap, dict(task_remaining={"trend": "2000"})),
            (self.cap["task_remaining"], dict(other="500.00000001")),
            (self.cap["task_remaining"], dict(other="NaN")),
            (self.balance, dict(free="-1")),
            (self.balance, dict(funding_evidence_ready=False)),
            (self.ctx["call"].return_value, dict(account_restricted=True)),
            (self.ctx, dict(now_ms=self.grant["expires_at_ms"])),
        ):
            with self.subTest(changes=changes), patch.dict(obj, changes):
                self.unknown()
