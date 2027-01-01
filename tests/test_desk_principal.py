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
            account_policy=dict(schema="personal-policy/1"), execution_risk=dict(manual_operator="private-operator", account_watch=True),
            allocations=[dict(strategy="desk-tickets", asset="USDT", amount="10000")],
            execution_authorizations=[], capital=dict(cap="10000"))
        terms = dict(grant_id="reviewed", principal_limit="3000", instruments=["BTCUSDT"],
            tasks={"trend": dict(max_principal="2000", allow_rotation=True,
                                                      allow_additional_principal=True, strategies=["A","B"])})
        plan = cli.desk_authorization_plan(self.svc, dict(status="UNBOUND"), terms=terms, now_ms=1,
                                           command_id="review", expires_at_ms=2_000_000_000_000)
        grant = plan["request"]
        del grant["action"], grant["command_id"]
        grant.update(grant_generation=3, principal="private-operator", credential_binding=plan["service_sha256"],
                     revoked=False)
        self.cap = dict(projection="DURABLE", grant=grant, grant_expired=False, pending=None, pending_return_principal="0",
            allocated_principal="0", remaining_principal="3000", task_remaining={"trend":"2000"},
            task_committed={}, contracts=[], allocations=[], source_balance=dict(book="desk-tickets",
                asset="USDT", free="10000", reserved="0", settlement_due="0", funding_evidence_ready=True,
                financial_revision=4))
        self.status = dict(type="CAPITAL_RESULT", status="OK", capital=self.cap, workers=[])
        self.common = dict(command_id="post", grant_id="reviewed", grant_generation=3, allocation_id="book-A")

    def test_ordinary_controlled_owner_requires_current_private_proof(self):
        svc = deepcopy(self.svc)
        del svc["capital_fixture_authority_dir"]
        proof = dict(type="CAPITAL_RESULT", controlled_desk_binding="b" * 64,
                     controlled_service_sha256=cli._desk_digest(svc))
        self.assertEqual(cli._desk_source(svc)["product"], "SPOT")
        self.assertEqual(cli._desk_binding(svc, proof), "b" * 64)
        for change in ({}, {"desk_binding":"a" * 64}, {"controlled_desk_binding": "0" * 64},
                       {"controlled_desk_binding":cli._desk_digest(svc)}, {"controlled_service_sha256":"a" * 64}):
            with self.assertRaises(ValueError):
                cli._desk_binding(svc, dict(proof, **change) if change else {})
        for change in ({"credential_revision":2}, {"addr":"127.0.0.1:18444"}):
            with self.assertRaises(ValueError):
                cli._desk_binding(dict(svc, venue=dict(svc["venue"], **change)), proof)
        with self.assertRaises(ValueError):
            cli._desk_binding(dict(svc, mode="LIVE"), proof)
        with self.assertRaises(ValueError):
            cli._desk_binding(self.svc, proof)
        for change in ({"fixture_credentials":{}}, {"addr":"192.0.2.1:18443"}):
            with self.assertRaises(ValueError):
                cli._desk_source(dict(svc, venue=dict(svc["venue"], **change)))

    def plan(self, action="ALLOCATE", amount="800", allocation_id="book-A", **kwargs):
        if action == "ALLOCATE":
            kwargs = dict(dict(task_id="trend", strategy_id="A", allow_additional_principal=True), **kwargs)
        with patch.object(cli, "native", side_effect=AssertionError("no dispatch")):
            return cli.desk_principal_plan(self.svc, self.status, command_id="post", action=action,
                                           allocation_id=allocation_id, amount=amount, **kwargs)

    def test_local_review_deadline_does_not_wait_for_expired_projection(self):
        for total_off in (False, True):
            if total_off:
                self.cap["grant"]["principal_limit"] = self.cap["remaining_principal"] = {"mode": "OFF"}
            self.cap["grant"]["expires_at_ms"] = 20000
            self.plan(now_ms=19999)
            with self.assertRaises(ValueError):
                self.plan(now_ms=20000)
        self.cap["grant"]["expires_at_ms"] = {"mode": "OFF"}
        self.plan(now_ms=20000)
        self.cap["grant_expired"] = True
        with self.assertRaises(ValueError):
            self.plan(now_ms=20000)

    def book(self):
        self.cap.update(allocated_principal="800", remaining_principal="2200",
                        task_committed={"trend":"800"}, task_remaining={"trend":"1200"})
        self.cap["source_balance"]["free"] = "9200"
        row = dict(task_id="trend", strategy_id="A", allocation_id="book-A", allow_additional_principal=True,
                   principal="800", free_cash="700", managed_principal="700", trading_limit="700",
                   cash_within_book_limit="700", deployed_capital="0", net_realized_profit="-100",
                   net_inflow="800", surplus="0", financial_revision=4,
                   revolving=dict(net="-100", other_in="0", principal_loss="100", deficit="0", other_returned="0", closed_contract_generation=0))
        self.cap["allocations"] = [row]
        return row

    def inventory(self):
        row = dict(task_id="trend", strategy_id="B", allocation_id="book-B", allow_additional_principal=False,
                   principal="0", free_cash="0", managed_principal="0", trading_limit="0",
                   cash_within_book_limit="0", deployed_capital="1.6", net_realized_profit=None,
                   net_inflow="0", surplus="0", financial_revision=4, first_inventory_funding=True,
                   principal_sources=dict(initial="0", added="0", split_in="0", split_out="0"),
                   revolving=dict(net="0", other_in="0", other_out="0", principal_loss="0", deficit="0",
                                  returned_principal="0", other_returned="0", closed_contract_generation=0))
        self.cap["allocations"] = [row]
        self.cap["grant"]["task_limits"]["trend"]["allow_additional_principal"] = False
        self.cap["grant"]["principal_source"]["rotation_tasks"] = []
        return row

    def test_inventory_alone_allows_a_first_draw_without_granting_top_ups(self):
        book = self.inventory()
        initial_a = lambda: self.plan(allow_additional_principal=False)
        initial_b = lambda: self.plan("ADD_PRINCIPAL", "1", "book-B")
        for draw in [initial_a, initial_b]:
            self.assertIsNone(draw()["task_committed"])
            with patch.dict(self.cap, task_committed={"trend": "0"}), self.assertRaises(ValueError):
                draw()
            with patch.dict(self.cap, task_committed={"unknown": "0"}), self.assertRaises(ValueError):
                draw()
            with patch.dict(book["principal_sources"], initial="1"), self.assertRaises(ValueError):
                draw()
        with patch.dict(book, first_inventory_funding=False), self.assertRaises(ValueError):
            initial_b()
        with patch.dict(self.status, workers=[dict(strategy_id="B")]), self.assertRaises(ValueError):
            initial_b()
        with patch.dict(book["revolving"], deficit="0.01"), self.assertRaises(ValueError):
            initial_b()
        book["principal_sources"]["initial"] = "2"
        book["revolving"]["returned_principal"] = "2"
        for committed in ({}, {"trend": "0"}):
            with patch.dict(self.cap, task_committed=committed):
                for draw in [initial_a, initial_b]:
                    with self.assertRaises(ValueError):
                        draw()

    def test_transfer_settlement_binds_refundable_parts_separately_from_trading_limit(self):
        row = self.book()
        row.update(free_cash="699.99", cash_within_book_limit="699.99", refundable_principal="699.99",
                   refundable_other_cash="0")
        self.assertEqual(self.plan("RETURN_PRINCIPAL", "1")["request"]["amount"], "1")
        with self.assertRaises(ValueError):
            self.plan("RETURN_PRINCIPAL", "700")
        for invalid in [dict(refundable_principal="700"), dict(refundable_other_cash="0.01"),
                        dict(cash_within_book_limit="700"), dict(net_realized_profit=None)]:
            with patch.dict(row, invalid), self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "1")
        self.setUp()
        row = self.inventory()
        row.update(free_cash="2", trading_limit="0.4", surplus="0.4", cash_within_book_limit="0.4",
                   net_realized_profit="0.4", deployed_capital="0", refundable_principal="0",
                   refundable_other_cash="2")
        request = self.plan("RETURN_PRINCIPAL", "2", "book-B")["request"]
        self.assertEqual((request["amount"], request["other_cash"]), ("0", "2"))

    def inactive(self, revoked=False):
        book = self.book()
        self.cap["source_balance"].update(funding_evidence_ready=False, exit_evidence_ready=True)
        self.cap["grant_expired"] = not revoked
        self.cap["grant"].update(revoked=revoked, expires_at_ms=90000 if revoked else 10000)
        return book

    def exit_review(self, **changes):
        args = dict(allocation_id="book-A", amount="700.00000000", command_id="exit",
                    now_ms=10000, expires_at_ms=70000)
        with patch.object(cli, "native", side_effect=AssertionError("no dispatch")):
            return cli.desk_exit_plan(self.svc, self.status, **dict(args, **changes))

    def test_revoked_position_exit_uses_only_current_free_inventory(self):
        book = self.inventory()
        book.update(instrument="BTCUSDT", unrealized_profit="0.3")
        self.cap["grant"]["revoked"] = True
        self.cap["source_balance"].update(funding_evidence_ready=False, exit_evidence_ready=True, free="0")
        self.cap.update(remaining_principal="0", task_remaining={"trend": "0"})
        inventory = dict(asset="BTC", instrument="BTCUSDT", financial_revision=4,
                         free_by_strategy={"desk-tickets": "0.04", "A": "0.8", "B": "0.06"})
        self.status["inventory"] = inventory
        args = dict(command_id="give-back", allocation_id="book-B", asset="BTC", instrument="BTCUSDT",
                    quantity="0.02000000", financial_revision=4, now_ms=10000, expires_at_ms=70000)

        def review(**changes):
            with patch.object(cli, "native", side_effect=AssertionError("no dispatch")):
                return cli.desk_exit_position_plan(self.svc, self.status, **dict(args, **changes))

        original = deepcopy(self.status)
        self.assertEqual(cli.desk_exit_position_available(self.svc, self.status, "book-B"),
                         dict(asset="BTC", instrument="BTCUSDT", available="0.06", financial_revision="4"))
        plan = review()
        self.assertEqual(plan["request"], dict(self.common, action="EXIT_POSITION", command_id="give-back",
                                               allocation_id="book-B", instrument="BTCUSDT", asset="BTC",
                                               quantity="0.02", financial_revision=4, expires_at_ms=70000))
        self.assertEqual(plan["inventory"]["free_by_strategy"], {"desk-tickets": "0.04", "B": "0.06"})
        with self.assertRaises(ValueError):
            cli.desk_principal_confirmation(plan, plan["review_sha256"])
        with patch.dict(book, unrealized_profit="-1"):
            self.assertEqual(plan, review(quantity="0.02"))
        self.assertNotEqual(plan["review_sha256"], review(quantity="0.06")["review_sha256"])
        self.assertEqual(original, self.status)

        for changes in (dict(asset="USDT"), dict(instrument="ETHUSDT"), dict(quantity="0"),
                        dict(quantity="0.06000001"), dict(financial_revision=3), dict(expires_at_ms=70001)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                review(**changes)
        contract = dict(allocation_id="book-B", strategy_id="B", generation=1, expires_at_ms=20000)
        for target, changes in ((self.svc, dict(mode="LIVE")), (self.cap["grant"], dict(revoked=False)),
                                (self.cap, dict(contracts=[contract])), (inventory, dict(financial_revision=3)),
                                (book, dict(strategy_id="desk-tickets")), (book["revolving"], dict(deficit="0.01")),
                                (self.cap["source_balance"], dict(exit_evidence_ready=False))):
            with patch.dict(target, changes), self.subTest(changes=changes), self.assertRaises(ValueError):
                review()
        with patch.dict(self.cap["grant"], revoked=False, expires_at_ms=1), patch.dict(self.cap, grant_expired=True):
            with self.assertRaises(ValueError):
                cli.desk_exit_position_available(self.svc, self.status, "book-B")

    def test_expired_and_revoked_exit(self):
        for revoked in (True, False):
            self.inactive(revoked)
            original = deepcopy(self.status)
            plan = self.exit_review()
            self.assertEqual(plan["request"], dict(self.common, action="EXIT_PRINCIPAL", amount="700",
                                                  command_id="exit", financial_revision=4, expires_at_ms=70000, other_cash="0"))
            self.assertEqual((plan["operation"], plan["task_id"], plan["strategy_id"]),
                             ("EXIT_PRINCIPAL", "trend", "A"))
            self.assertEqual(original, self.status)
            self.assertNotEqual(plan["review_sha256"], self.exit_review(amount="699")["review_sha256"])
            with self.assertRaises(ValueError):
                cli.desk_principal_confirmation(plan, plan["review_sha256"])
            for action in ("EXIT_PRINCIPAL", "RETURN_PRINCIPAL", "ADD_PRINCIPAL"):
                with self.assertRaises(ValueError):
                    self.plan(action, "100")
            plan["allocation"]["managed_principal"] = "1"
            self.assertEqual(original, self.status)

    def test_exit_interval_and_amount(self):
        self.inactive()
        self.exit_review(expires_at_ms=10001, amount="0.00000001")
        # Confirmed expiry persists even when the wall clock rolls back.
        self.exit_review(now_ms=9999, expires_at_ms=10000)
        with patch.dict(self.cap, grant_expired=False), self.assertRaises(ValueError):
            self.exit_review(now_ms=9999, expires_at_ms=10000)
        for changes in (dict(now_ms=True), dict(now_ms=-1),
                        dict(expires_at_ms=70001), dict(expires_at_ms=10000), dict(expires_at_ms=True),
                        dict(expires_at_ms=2**63), dict(amount="700.00000001"), dict(amount="0"),
                        dict(amount="0.000000001"), dict(amount=1), dict(amount=cli.PERSONAL_UNBOUNDED)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.exit_review(**changes)

    def test_exit_requires_exclusive_cleared_evidence(self):
        book = self.inactive()
        balance = self.cap["source_balance"]
        for target, changes in ((balance, dict(exit_evidence_ready=False)), (balance, dict(exit_evidence_ready=1)),
                (balance, dict(funding_evidence_ready=True)), (balance, dict(financial_revision=5)),
                (book, dict(financial_revision=4.0)), (book, dict(net_realized_profit=None)),
                (book, dict(deployed_capital="1")), (book, dict(surplus="1")),
                (book, dict(task_id="other")), (book, dict(strategy_id="other")),
                (self.cap, dict(allocations=[book, book])), (self.cap, dict(pending={})),
                (self.cap, dict(pending_return_principal="1")), (self.cap, dict(projection="AWAITING_JOURNAL")),
                (self.cap["grant"], dict(revoked=1)), (self.cap["grant"], dict(credential_binding="0"*64)),
                (self.svc, dict(mode="LIVE"))):
            with patch.dict(target, changes), self.subTest(changes=changes), self.assertRaises(ValueError):
                self.exit_review()
        with patch.dict(balance, funding_evidence_ready=True), self.assertRaises(ValueError):
            self.plan("RETURN_PRINCIPAL", "100")
        del balance["exit_evidence_ready"]
        with self.assertRaises(ValueError):
            self.exit_review()

    def test_exit_itemizes_surplus_exactly_and_rejects_inconsistent_amounts(self):
        book = self.inactive()
        book.update(free_cash="850", surplus="50", net_realized_profit="50", managed_principal="800",
                    trading_limit="850", cash_within_book_limit="850")
        book["revolving"]["principal_loss"] = "0"
        for amount, principal in [("850", "800"), ("799.99999999", "749.99999999")]:
            request = self.exit_review(amount=amount)["request"]
            self.assertEqual((request["amount"],request["other_cash"]), (principal,"50"))
        with self.assertRaises(ValueError):
            self.exit_review(amount="850.00000001")
        for target, changes in ((book, dict(managed_principal="799")), (book, dict(free_cash="700")),
                (book["revolving"], dict(principal_loss="1")), (book["revolving"], dict(deficit="1")),
                (self.cap, dict(task_committed={"trend":"0"})), (self.cap, dict(allocated_principal="700")),
                (self.cap, dict(remaining_principal="2500")), (self.cap, dict(task_remaining={"trend":"2000"}))):
            with patch.dict(target, changes), self.subTest(changes=changes), self.assertRaises(ValueError):
                self.exit_review(amount="1")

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

    def test_original_return_requires_consistent_projection(self):
        row = self.book()
        for changes in (dict(managed_principal="800"), dict(free_cash="699"), dict(financial_revision=5),
                        dict(trading_limit="701"), dict(cash_within_book_limit="701")):
            with patch.dict(row, changes), self.subTest(changes=changes), self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "1")
        # Other task commitments and losses remain occupied, even after this return.
        self.cap.update(allocated_principal="2100", remaining_principal="900",
                        task_committed={"trend":"2100"}, task_remaining={"trend":"0"})
        self.plan("RETURN_PRINCIPAL", "100")

    def test_return_moves_surplus_before_principal(self):
        row = self.book()
        for changes in (dict(net_realized_profit=None), dict(deployed_capital="1"), dict(surplus="1"),
                        dict(free_cash="600"), dict(revolving=dict(deficit="1"))):
            with patch.dict(row, changes), self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "700")
        row.update(free_cash="820", managed_principal="800", net_realized_profit="20", surplus="20",
                   cash_within_book_limit="820", trading_limit="820")
        row["revolving"]["principal_loss"] = "0"
        with self.assertRaises(ValueError):
            self.plan("RETURN_PRINCIPAL", "820.00000001")
        for amount,principal,other in [("820","800","20"), ("1","0","1"), ("800","780","20")]:
            plan = self.plan("RETURN_PRINCIPAL", amount)
            self.assertEqual((plan["request"]["amount"], plan["request"]["other_cash"]), (principal,other))
        plan["request"]["other_cash"] = "0"
        with self.assertRaises(ValueError):
            cli.desk_principal_confirmation(plan, plan["review_sha256"])
        for kwargs in (dict(strategy_id="B"), dict(task_id="other"), dict(allow_additional_principal=True)):
            with self.assertRaises(ValueError):
                self.plan("RETURN_PRINCIPAL", "100", **kwargs)

    def test_all_principal_split_leaves_surplus_returnable(self):
        for inactive in (False, True):
            row = self.inactive() if inactive else self.book()
            row.update(principal="0", managed_principal="0", net_realized_profit="0.00000001",
                       free_cash="0.00000001", surplus="0.00000001", cash_within_book_limit="0.00000001", trading_limit="0.00000001")
            row["revolving"]["principal_loss"] = "0"
            plan = self.exit_review(amount="0.00000001") if inactive else self.plan("RETURN_PRINCIPAL", "0.00000001")
            self.assertEqual(plan["request"]["amount"], "0")
            self.assertEqual(plan["request"]["other_cash"], "0.00000001")


if __name__ == "__main__":
    unittest.main()
