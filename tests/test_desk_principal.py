"""Offline desk posting plans built from the private native STATUS shape."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"release/runtime"))
import Myrmeon as cli


class DeskPosting(unittest.TestCase):
    def setUp(self):
        self.svc = dict(mode="LIVE_CONTROLLED", base="BTC", quote="USDT",
            domain=dict(venue="binance", product="SPOT", account="acct-sim", instrument="BTCUSDT"),
            venue=dict(credential_ref="acct-sim", credential_revision=1,
                       adapter="BINANCE_NATIVE_LOOPBACK", addr="127.0.0.1:18443"),
            capital_fixture_authority_dir=str(Path(__file__).resolve().parent), recovery={"pg":{}},
            execution_risk=dict(manual_operator="personal-order-v1", account_watch=True),
            allocations=[dict(strategy="desk-tickets", asset="USDT", amount="10000")],
            execution_authorizations=[], capital=dict(cap="10000"))
        terms = dict(grant_id="reviewed", principal_limit="3000", instruments=["BTCUSDT"],
            max_reinvest_bps=3000, tasks={"trend": dict(max_principal="2000", allow_rotation=True,
                                                      allow_additional_principal=True, strategies=["A","B"])})
        plan = cli.desk_authorization_plan(self.svc, dict(status="UNBOUND"), terms=terms, now_ms=1,
                                           command_id="review", expires_at_ms=2_000_000_000_000)
        grant = plan["request"]
        del grant["action"], grant["command_id"]
        grant.update(grant_generation=3, principal="private-operator", credential_binding=plan["service_sha256"],
                     revoked=False)
        self.cap = dict(projection="DURABLE", grant=grant, pending=None, pending_return_principal="0",
            allocated_principal="0", remaining_principal="3000", task_remaining={"trend":"2000"},
            task_committed={}, contracts=[], allocations=[], source_balance=dict(book="desk-tickets",
                asset="USDT", free="10000", reserved="0", settlement_due="0", funding_evidence_ready=True,
                financial_revision=4))
        self.status = dict(type="CAPITAL_RESULT", status="OK", capital=self.cap, workers=[])
        self.common = dict(command_id="post", grant_id="reviewed", grant_generation=3, allocation_id="book-A")

    def plan(self, action="ALLOCATE", amount="800", allocation_id="book-A", **kwargs):
        if action == "ALLOCATE":
            kwargs = dict(dict(task_id="trend", strategy_id="A", allow_additional_principal=True), **kwargs)
        with patch.object(cli, "native", side_effect=AssertionError("no dispatch")):
            return cli.desk_principal_plan(self.svc, self.status, command_id="post", action=action,
                                           allocation_id=allocation_id, amount=amount, **kwargs)

    def book(self):
        self.cap.update(allocated_principal="800", remaining_principal="2200",
                        task_committed={"trend":"800"}, task_remaining={"trend":"1200"})
        self.cap["source_balance"]["free"] = "9200"
        row = dict(task_id="trend", strategy_id="A", allocation_id="book-A", allow_additional_principal=True,
                   principal="800", free_cash="700", managed_principal="700", trading_limit="700",
                   cash_within_book_limit="700", deployed_capital="0", net_realized_profit="-100",
                   available_reinvestment="0", unsettled_profit="0", financial_revision=4,
                   revolving=dict(principal_loss="100", deficit="0", protected_recovery="0", closed_contract_generation=0))
        self.cap["allocations"] = [row]
        return row

    def test_exact_requests_and_review_binding(self):
        snapshot = deepcopy(self.status)
        first = self.plan()
        self.assertEqual(first["request"], dict(self.common, action="ALLOCATE", task_id="trend", strategy_id="A",
                                              allow_additional_principal=True, amount="800"))
        self.assertEqual(self.status, snapshot)
        self.cap["source_balance"]["free"] = "9000"
        self.assertNotEqual(first["review_sha256"], self.plan()["review_sha256"])
        self.book()
        self.assertEqual(self.plan("ADD_PRINCIPAL", "100")["request"],
                         dict(self.common, action="ADD_PRINCIPAL", amount="100"))
        self.assertEqual(self.plan("RETURN_PRINCIPAL", "700")["request"],
                         dict(self.common, action="RETURN_PRINCIPAL", amount="700", other_cash="0"))
        with self.assertRaises(ValueError):
            self.plan("RETURN_PRINCIPAL", "701")

    def test_confirmation_is_bound_to_original_terms_and_financial_revision(self):
        plan = self.plan(amount="800.0000")
        digest = plan["review_sha256"]
        self.assertEqual(plan["request"]["amount"], "800")
        confirmed = cli.desk_principal_confirmation(plan, digest)
        self.assertEqual(confirmed, dict(action="CONFIRM_PRINCIPAL", command=plan["request"], review_sha256=digest))
        self.cap["source_balance"]["financial_revision"] += 1
        self.assertNotEqual(self.plan()["review_sha256"], digest)
        with self.assertRaises(ValueError):
            cli.desk_principal_confirmation(self.plan(), digest)
        plan["request"]["amount"] = "799"
        self.assertEqual(confirmed["command"]["amount"], "800")
        with self.assertRaises(ValueError):
            cli.desk_principal_confirmation(plan, digest)
        del self.cap["source_balance"]["financial_revision"]
        with self.assertRaises(ValueError):
            self.plan()

    def test_no_pending_or_wrong_binding(self):
        for target, changes in [(self.cap, dict(projection="AWAITING_JOURNAL")), (self.cap, dict(pending={})),
            (self.cap, dict(pending_return_principal="1")), (self.cap["grant"], dict(revoked=True)),
            (self.cap["grant"], dict(grant_generation=True)), (self.cap["grant"], dict(credential_binding="f"*64)),
            (self.cap["source_balance"], dict(funding_evidence_ready=False)), (self.cap["source_balance"], dict(asset="BTC")),
            (self.cap["source_balance"], dict(book="other")), (self.status, dict(status="BLOCKED")),
            (self.svc, dict(mode="LIVE"))]:
            with patch.dict(target, changes), self.subTest(changes=changes), self.assertRaises(ValueError):
                self.plan()

    def test_limits_and_precision(self):
        for value in ("0", "-1", "1e3", "0.000000001", 1, True, cli.PERSONAL_UNBOUNDED, "2000.00000001"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.plan(amount=value)
        self.cap["source_balance"].update(free="800", reserved="600")
        self.plan()
        for target, key in ((self.cap["source_balance"], "free"), (self.cap, "remaining_principal"),
                            (self.cap["task_remaining"], "trend")):
            with patch.dict(target, {key:"799"}), self.assertRaises(ValueError):
                self.plan()

    def test_changed_review_or_missing_evidence(self):
        grant = self.cap["grant"]
        before = self.plan()["review_sha256"]
        grant["grant_generation"] += 1
        self.assertNotEqual(self.plan()["review_sha256"], before)
        self.book()
        snapshot = deepcopy(self.status)
        plan = self.plan("ADD_PRINCIPAL", "1")
        plan["allocation"]["allow_additional_principal"] = False
        plan["grant"]["principal_source"]["rotation_tasks"].clear()
        self.assertEqual(snapshot, self.status)
        for field in ("task_committed", "task_remaining", "source_balance", "pending_return_principal", "pending"):
            with patch.dict(self.cap), self.subTest(field=field), self.assertRaises(ValueError):
                del self.cap[field]
                self.plan("ADD_PRINCIPAL", "1")
        self.cap["task_committed"].clear()
        with self.assertRaises(ValueError):
            self.plan(strategy_id="B", allocation_id="book-B")

    def test_return_does_not_depend_on_unused_grant_or_desk_cash(self):
        self.book()
        self.cap["source_balance"]["free"] = "0"
        self.assertEqual(self.plan("RETURN_PRINCIPAL", "100")["request"]["amount"], "100")
        with self.assertRaises(ValueError):
            self.plan("ADD_PRINCIPAL", "1")
        with self.assertRaises(ValueError):
            self.plan("SPLIT", "1")

    def test_task_history_and_book_permission(self):
        book = self.book()
        for changes in (dict(strategy_id="other"), dict(task_id="other"), dict(allocation_id="alias"),
                        dict(strategy_id="B"), dict(allow_additional_principal=1)):
            with self.assertRaises(ValueError):
                self.plan(**changes)
        self.plan(strategy_id="B", allocation_id="book-B")
        with patch.dict(book, allow_additional_principal=False), self.assertRaises(ValueError):
            self.plan("ADD_PRINCIPAL")
        with patch.dict(self.cap["grant"]["principal_source"], rotation_tasks=[]), self.assertRaises(ValueError):
            self.plan(strategy_id="B", allocation_id="book-B")
        book.update(principal="0", managed_principal="0", free_cash="0")
        book["revolving"].update(principal_loss="0", returned_principal="800")
        self.cap.update(allocated_principal="0", remaining_principal="3000",
                        task_committed={"trend":"0"}, task_remaining={"trend":"2000"})
        self.cap["grant"]["task_limits"]["trend"]["allow_additional_principal"] = False
        with self.assertRaises(ValueError):
            self.plan(strategy_id="B", allocation_id="book-B", allow_additional_principal=False)
        with self.assertRaises(ValueError):
            self.plan("ADD_PRINCIPAL")

    def test_return_never_sweeps_profit_or_unverified_cash(self):
        row = self.book()
        for changes in (dict(net_realized_profit=None), dict(deployed_capital="1"), dict(unsettled_profit="1"),
                        dict(free_cash="600"), dict(revolving=dict(deficit="1"))):
            with patch.dict(row, changes), self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "700")
        row.update(free_cash="720", available_reinvestment="20", cash_within_book_limit="720", trading_limit="720")
        with self.assertRaises(ValueError):
            self.plan("RETURN_PRINCIPAL", "720")
        self.assertEqual(self.plan("RETURN_PRINCIPAL", "700")["request"]["other_cash"], "0")
        for kwargs in (dict(strategy_id="B"), dict(task_id="other"), dict(allow_additional_principal=True)):
            with self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "100", **kwargs)


if __name__ == "__main__":
    unittest.main()
