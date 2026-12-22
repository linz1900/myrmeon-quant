"""Offline split reviews use the same durable status fixture as principal postings."""
from copy import deepcopy
from unittest.mock import patch
import unittest

if __package__:
    from . import test_desk_principal as principal
else:
    import test_desk_principal as principal

cli = principal.cli


class DeskSplit(unittest.TestCase):
    def setUp(self):
        fixture = principal.DeskPosting()
        fixture.setUp()
        self.book = fixture.book()
        self.cap, self.svc, self.status = fixture.cap, fixture.svc, fixture.status
        self.scope = self.cap["grant"]["principal_source"]
        self.scope["strategies_by_task"]["trend"].append("C")
        self.targets = [
            dict(allocation_id="book-B", strategy_id="B", amount="300.00000000", allow_additional_principal=True),
            dict(allocation_id="book-C", strategy_id="C", amount="400", allow_additional_principal=False),
        ]

    def plan(self, **changes):
        args = dict(command_id="split", source_allocation_id="book-A", allocations=self.targets)
        with patch.object(cli, "native", side_effect=AssertionError("preview must not dispatch")):
            return cli.desk_split_plan(self.svc, self.status, **dict(args, **changes))

    def test_full_split_is_one_review_with_no_desk_draw_or_loss_release(self):
        self.cap["source_balance"]["free"] = "0"
        before = deepcopy(self.status)
        plan = self.plan()
        expected = dict(command_id="split", action="SPLIT", grant_id="reviewed", grant_generation=3,
                        source_allocation_id="book-A", allocations=[dict(self.targets[0], amount="300"), self.targets[1]])
        self.assertEqual(plan["request"], expected)
        self.assertEqual((plan["operation"], plan["strategy_id"], plan["task_id"]), ("SPLIT", "A", "trend"))
        self.assertEqual(plan["allocation"], self.book)
        self.assertEqual(self.status, before)
        digest = plan["review_sha256"]
        self.assertEqual(cli.desk_principal_confirmation(plan, digest),
                         dict(action="CONFIRM_PRINCIPAL", command=expected, review_sha256=digest))
        self.targets[1]["amount"] = "400.00000001"
        with self.assertRaises(ValueError):
            self.plan()
        self.assertEqual(plan["request"]["allocations"][1]["amount"], "400")
        self.assertEqual(self.status, before)

    def test_split_after_profit_moves_surplus_first(self):
        self.book.update(free_cash="850", managed_principal="800", trading_limit="850",
                         surplus="50",
                         cash_within_book_limit="850", net_realized_profit="50")
        self.book["revolving"]["principal_loss"] = "0"
        for amount,principal,other in [("25","0","25"), ("850","800","50")]:
            plan = self.plan(allocations=[dict(self.targets[0], amount=amount)])
            self.assertEqual((plan["principal_amount"], plan["other_cash"]), (principal,other))
            self.assertEqual(plan["destinations"], [None])
        self.targets[1]["amount"] = "550.00000001"
        with self.assertRaises(ValueError):
            self.plan()

    def test_existing_destination_identity_privilege_and_digest(self):
        target = dict(self.book, allocation_id="book-B", strategy_id="B")
        self.cap["allocations"].append(target)
        self.cap.update(allocated_principal="1600", remaining_principal="1400",
                        task_committed={"trend":"1600"}, task_remaining={"trend":"400"})
        self.book["allow_additional_principal"] = False
        plan = self.plan()
        self.assertEqual(plan["destinations"], [target,None])
        with patch.dict(target, net_realized_profit="10"):
            self.assertNotEqual(plan["review_sha256"], self.plan()["review_sha256"])
        for changes in (dict(allocation_id="other"),dict(strategy_id="other"),dict(task_id="other"),
                        dict(financial_revision=5),dict(allow_additional_principal=False),dict(deployed_capital="1")):
            with patch.dict(target, changes), self.assertRaises(ValueError):
                self.plan()
        with patch.dict(self.status, workers=[dict(strategy_id="B")]), self.assertRaises(ValueError):
            self.plan()
        with patch.dict(self.targets[0],allow_additional_principal=False), patch.dict(target,allow_additional_principal=False), self.assertRaises(ValueError):
            self.plan()

    def test_new_target_cannot_inherit_an_unmapped_worker_or_contract(self):
        with patch.dict(self.status, workers=[dict(strategy_id="C")]), self.assertRaises(ValueError):
            self.plan()
        with patch.dict(self.cap, contracts=[dict(strategy_id="C")]), self.assertRaises(ValueError):
            self.plan()

    def test_partial_split_binds_each_leg_and_source_evidence(self):
        self.targets[0]["amount"] = "0.00000001"
        plan = self.plan()
        self.assertEqual(plan["request"]["allocations"][0]["amount"], "0.00000001")
        digest = plan["review_sha256"]
        self.assertNotEqual(self.plan(allocations=self.targets[::-1])["review_sha256"], digest)
        self.targets[0]["allow_additional_principal"] = False
        self.assertNotEqual(self.plan()["review_sha256"], digest)
        for part in (plan["request"]["allocations"][0], plan["allocation"]):
            with patch.dict(part, amount="1"), self.assertRaises(ValueError):
                cli.desk_principal_confirmation(plan, digest)

    def test_one_or_two_distinct_targets_in_same_task(self):
        for rows in (None, [], self.targets + [self.targets[0]], [None, None]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                self.plan(allocations=rows)
        for key, value in (("strategy_id", "A"), ("strategy_id", "B"), ("strategy_id", "desk-tickets"),
                           ("allocation_id", "book-A"), ("allocation_id", "book-B"), ("task_id", "trend"),
                           ("amount", "0"), ("amount", "0.000000001"), ("amount", 1),
                           ("pending_symbol", "BTCUSDT"), ("allow_additional_principal", 1)):
            with self.subTest(key=key, value=value), patch.dict(self.targets[1], {key:value}), self.assertRaises(ValueError):
                self.plan()
        self.cap["grant"]["task_limits"]["other"] = dict(self.cap["grant"]["task_limits"]["trend"])
        self.scope["strategies_by_task"].update(trend=["A", "B"], other=["C"])
        with self.assertRaises(ValueError):
            self.plan()

    def test_inflight_scope_and_stale_evidence_fail_closed(self):
        for obj, changes in (
            (self.cap, dict(pending={"command_id":"pending"})), (self.cap, dict(pending_return_principal="1")),
            (self.cap["grant"], dict(revoked=True)), (self.scope, dict(rotation_tasks=[])),
            (self.book, dict(financial_revision=3)), (self.book, dict(deployed_capital="1")),
            (self.book, dict(surplus="1")),
            (self.cap["grant"]["task_limits"]["trend"], dict(allow_additional_principal=False)),
            (self.cap["source_balance"], dict(funding_evidence_ready=False)),
        ):
            with self.subTest(changes=changes), patch.dict(obj, changes), self.assertRaises(ValueError):
                self.plan()
        self.book["allow_additional_principal"] = False
        self.plan()  # Incoming permission of A has no effect on transfers to B or C.
        self.targets[0]["allow_additional_principal"] = False
        self.plan()
        with self.assertRaises(ValueError):
            self.plan(source_allocation_id="desk-tickets")


if __name__ == "__main__":
    unittest.main()
