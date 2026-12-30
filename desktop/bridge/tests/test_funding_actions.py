"""Synthetic private STATUS and captured dispatch only. Never resolve an installed account."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

BRIDGE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BRIDGE))
sys.path.insert(0, str(BRIDGE.parents[1] / "tests"))
import funding_actions as funding
import funding_bridge
import test_desk_principal as desk


class FundingActions(unittest.TestCase):
    def setUp(self):
        self.fixture = desk.DeskPosting()
        self.fixture.setUp()
        self.cap = self.fixture.cap
        self.ctx = dict(cli=desk.cli, lane=BRIDGE, svc=self.fixture.svc, status=self.fixture.status,
                        environment="live", account_id="acct-sim", now_ms=10000, call=Mock(),
                        operator=True, principal="private-operator")
        self.allocate = dict(action="allocate", allocation_id="book-A", strategy_id="A",
                             task_id="trend", amount="800", allow_additional_principal=True)
        self.native = self.enterContext(patch.object(desk.cli, "native"))

    def review(self, params):
        with self.subTest(action=params["action"]):
            status = deepcopy(self.ctx["status"])
            before = self.native.call_count, self.ctx["call"].call_count
            plan, changes = funding.build(self.ctx, params, "server-command", 60000)
            self.assertEqual(before, (self.native.call_count, self.ctx["call"].call_count))
            self.assertEqual(status, self.ctx["status"])
            self.assertTrue(all(isinstance(value, str) for value in changes.values()))
            self.assertNotIn("credential", json.dumps(changes))
            self.assertEqual(plan["request"]["command_id"], "server-command")
            return json.loads(json.dumps(plan)), changes

    def denied(self, params):
        with self.subTest(params=params), self.assertRaisesRegex(ValueError, "^FUNDING_"):
            funding.build(self.ctx, params, "server-command", 60000)

    def operator(self, plan, command):
        request = plan["request"]
        receipt = dict(status="DURABLE", receipt=dict(command_id=request["command_id"]))
        row = dict(account_id="acct-sim", principal="private-operator", grant_id=request["grant_id"],
                   grant_generation=request["grant_generation"], command_id=request["command_id"], reply=receipt)
        self.native.return_value = dict(status="OK", members=[row])
        self.assertEqual(funding.submit(self.ctx, plan), receipt)
        self.assertEqual(self.native.call_args.args, ("myrmeon-control", "capital", command))
        payload = self.native.call_args.kwargs["request"]
        member = payload["lanes"][0] if command == "grant" else payload
        self.assertEqual(member["request"], request)
        self.assertEqual(member["principal"], "private-operator")
        self.assertEqual(member["control_config"], str(BRIDGE / "control.json"))
        self.ctx["call"].assert_not_called()
        return payload

    def test_task_turnover_uses_an_independent_exact_domain(self):
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"],
                    allow_rotation=True, allow_additional_principal=True, expires_at_ms="3000000000000")
        cases = json.loads((BRIDGE.parents[1]/"tests/limit_boundaries.json").read_text())["turnover"]
        with patch.dict(self.ctx, status=dict(type="CAPITAL_RESULT", status="UNBOUND")):
            plan, _ = self.review(args)
            self.assertNotIn("max_cumulative_notional", plan["request"]["task_limits"]["trend"])
            for value in cases["valid"]:
                exact = dict(args, max_cumulative_notional=value)
                funding_bridge._validate(exact)
                plan, changes = self.review(exact)
                self.assertEqual(json.loads(changes["task_limits"])["trend"]["max_cumulative_notional"], value)
                self.assertEqual(self.operator(plan, "grant")["lanes"][0]["request"]["task_limits"]["trend"]
                                 ["max_cumulative_notional"], value)
            for value in cases["invalid"] + [True, 0, None, ""]:
                invalid = dict(args, max_cumulative_notional=value)
                with self.assertRaises(ValueError):
                    funding_bridge._validate(invalid)
                self.denied(invalid)
        for value in cases["valid"]:
            with patch.dict(self.cap["grant"]["task_limits"]["trend"], max_cumulative_notional=value):
                renewed, _ = self.review(dict(action="renew", max_principal="3100", expires_at_ms="3000000000000"))
                self.assertEqual(renewed["request"]["task_limits"]["trend"]["max_cumulative_notional"], value)
        self.denied(dict(action="renew", expires_at_ms="3000000000000", max_cumulative_notional="0"))

    def test_grant_renew_and_revoke_use_native_operator_and_no_draw(self):
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"],
                    allow_rotation=True, allow_additional_principal=True, expires_at_ms="3000000000000")
        self.denied(args)
        with patch.dict(self.ctx, status=dict(type="CAPITAL_RESULT", status="UNBOUND")):
            for changes in (dict(strategy_ids=[]), dict(strategy_ids=["desk-tickets"]), dict(task_limit="3001"),
                            dict(max_reinvest_bps="10001"), dict(expires_at_ms="10000"),
                            dict(allow_rotation="false"), dict(allow_additional_principal=1)):
                self.denied(dict(args, **changes))
            plan, changes = self.review(args)
            self.assertEqual((changes["amount"], changes["rotations"]), ("0", "trend"))
            self.assertEqual(self.operator(plan, "grant")["asset_limits"], {"USDT": "3000"})
        args = dict(action="renew", expires_at_ms="3000000000000")
        self.denied(dict(args, strategy_ids=["C"]))
        renewed, changes = self.review(dict(args, max_principal="3200"))
        self.assertEqual(changes["previous_expires_at_ms"], "2000000000000")
        self.assertEqual(renewed["request"]["grant_generation"], 4)
        self.assertEqual(renewed["request"]["principal_source"], self.cap["grant"]["principal_source"])
        self.operator(renewed, "grant")
        revoke, changes = self.review(dict(action="revoke"))
        self.assertEqual(changes["revoked"], "true")
        self.assertEqual(revoke["request"]["grant_generation"], 3)
        self.operator(revoke, "revoke")
        self.cap["grant"]["revoked"] = True
        self.denied(args)
        self.denied(dict(action="revoke"))

    def test_independent_grant_switches_bind_review_and_batch(self):
        off = {"mode": "OFF"}
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"], allow_rotation=True,
                    allow_additional_principal=True, expires_at_ms="3000000000000")
        digests = set()
        with patch.dict(self.ctx, status=dict(type="CAPITAL_RESULT", status="UNBOUND")):
            for total in ("3000", off):
                for expiry in (args["expires_at_ms"], off):
                    with self.subTest(total=total, expiry=expiry):
                        params = dict(args, max_principal=total, expires_at_ms=expiry)
                        plan, changes = self.review(params)
                        digests.add(plan["review_sha256"])
                        self.assertEqual(changes["max_principal"], "OFF" if total == off else total)
                        self.assertEqual(changes["expires_at_ms"], "OFF" if expiry == off else expiry)
                        request = plan["request"]
                        self.assertEqual(request["principal_limit"], total)
                        self.assertEqual(request["expires_at_ms"], off if expiry == off else int(expiry))
                        self.assertEqual(request["task_limits"]["trend"]["max_principal"], "2000")
                        self.assertEqual(self.operator(plan, "grant")["asset_limits"], {"USDT": total})
                        altered = deepcopy(plan)
                        altered["request"]["expires_at_ms"] = int(args["expires_at_ms"]) if expiry == off else off
                        with self.assertRaises(ValueError):
                            funding.submit(self.ctx, altered)
            self.assertEqual(len(digests), 4)
            self.assertEqual(self.native.call_count, 4)
            for value in (None, False, 0, "OFF", {}, {"mode": "off"}, {"mode": "OFF", "value": "1"}):
                self.denied(dict(args, max_principal=value))
                self.denied(dict(args, expires_at_ms=value))
            for bad in ("0", off, None, "10001"):
                self.denied(dict(args, max_principal=off, task_limit=bad))
            missing = dict(args, max_principal=off)
            del missing["task_limit"]
            self.denied(missing)

    def test_switched_posting_limits_and_reviewed_exit(self):
        off = {"mode": "OFF"}
        grant = self.cap["grant"]
        grant.update(principal_limit=off, expires_at_ms=off)
        self.denied(self.allocate)  # A numeric remainder contradicts a disabled total.
        self.cap["remaining_principal"] = off
        plan, changes = self.review(self.allocate)
        self.assertEqual(plan["allocated_principal"], "0")
        self.assertEqual([changes[key] for key in ("grant_before", "grant_after", "max_principal", "expires_at_ms")],
                         ["OFF"] * 4)
        self.assertEqual((changes["maximum"], changes["limited_by"], changes["task_after"]), ("2000", "task", "1200"))
        for change in (dict(amount="2000.00000001"), dict(strategy_id="C")):
            self.denied(dict(self.allocate, **change))
        for change in (dict(free="799"), dict(funding_evidence_ready=False), dict(financial_revision=True)):
            with patch.dict(self.cap["source_balance"], **change):
                self.denied(self.allocate)
        with patch.dict(self.cap["source_balance"], free="900"):
            _, reduced = self.review(self.allocate)
            self.assertEqual((reduced["maximum"], reduced["limited_by"]), ("900", "manual"))
        with patch.dict(grant, expires_at_ms=2000000000000):
            self.assertNotEqual(plan["review_sha256"], self.review(self.allocate)[0]["review_sha256"])
        with patch.dict(grant, principal_limit="3000"):
            self.denied(self.allocate)
            with patch.dict(self.cap, remaining_principal="3000"):
                _, finite = self.review(self.allocate)
                self.assertEqual((finite["grant_after"], finite["expires_at_ms"]), ("2200", "OFF"))
        self.fixture.book()
        self.cap["remaining_principal"] = off
        add = dict(action="add", allocation_id="book-A", amount="1200")
        _, changes = self.review(add)
        self.assertEqual((changes["loss"], changes["task_after"]), ("100", "0"))
        self.denied(dict(add, amount="1200.00000001"))
        target = dict(strategy_id="B", allocation_id="book-B", amount="700", allow_additional_principal=False)
        _, split = self.review(dict(action="split", allocation_id="book-A", allocations=[target]))
        self.assertEqual((split["task_after"], split["grant_after"]), ("1200", "OFF"))
        args = dict(action="return", allocation_id="book-A", amount="700")
        _, returned = self.review(args)
        self.assertEqual((returned["grant_after"], returned["task_after"], returned["loss"]), ("OFF", "1900", "100"))
        self.denied(dict(args, action="exit"))
        revoke, changes = self.review(dict(action="revoke"))
        self.assertEqual(changes["previous_expires_at_ms"], "OFF")
        self.assertEqual(revoke["grant_sha256"], desk.cli._desk_digest(grant))
        self.operator(revoke, "revoke")
        grant["revoked"] = True
        self.cap["source_balance"].update(funding_evidence_ready=False, exit_evidence_ready=True)
        self.denied(args)
        exit_plan, exited = self.review(dict(args, action="exit"))
        self.assertEqual((exited["grant_after"], exited["task_after"], exited["expires_at_ms"]), ("OFF", "0", "OFF"))
        self.assertEqual(exit_plan["request"]["expires_at_ms"], 60000)
        self.operator(exit_plan, "exit-principal")

    def test_disabled_grant_total_still_shares_service_headroom_across_tasks(self):
        self.fixture.book()  # 800 committed including 100 loss.
        grant = self.cap["grant"]
        grant["principal_limit"] = self.cap["remaining_principal"] = {"mode": "OFF"}
        grant["task_limits"]["second"] = dict(max_principal="10000", allow_additional_principal=False)
        grant["principal_source"]["strategies_by_task"]["second"] = ["C"]
        self.cap["task_remaining"]["second"] = "10000"
        self.cap["source_balance"]["free"] = "9500"
        params = dict(self.allocate, allocation_id="book-C", task_id="second", strategy_id="C",
                      amount="9200", allow_additional_principal=False)
        plan, changes = self.review(params)
        self.assertEqual((changes["maximum"], changes["limited_by"], changes["manual_after"]),
                         ("9200", "service", "300"))
        self.denied(dict(params, amount="9200.00000001"))
        with patch.dict(self.cap, allocated_principal="700"):
            self.denied(params)
        with self.assertRaises(ValueError):
            funding.submit(self.ctx, dict(plan, allocated_principal="700"))
        self.ctx["call"].assert_not_called()
        funding.submit(self.ctx, plan)
        self.ctx["call"].assert_called_once_with(dict(action="CONFIRM_PRINCIPAL", command=plan["request"],
                                                      review_sha256=plan["review_sha256"]))

    def test_switches_cannot_be_replaced_by_renewal(self):
        off = {"mode": "OFF"}
        grant = self.cap["grant"]
        args = dict(action="renew", expires_at_ms="3000000000000")
        self.denied(dict(args, max_principal=off))
        self.denied(dict(args, expires_at_ms=off))
        with patch.dict(grant, expires_at_ms=off):
            self.denied(args)
        grant["principal_limit"] = self.cap["remaining_principal"] = off
        self.denied(args)
        proof = dict(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"],
                     auth_generation=4, previous_expires_at_ms=grant["expires_at_ms"],
                     reviewed_grant_digest="a" * 64, grant_sha256=desk.cli._desk_digest(grant))
        with patch.dict(self.ctx["status"], grant_extension_review=proof):
            plan, changes = self.review(args)
            self.assertEqual(plan["operation"], "EXTEND_GRANT")
            self.assertEqual(plan["grant_sha256"], proof["grant_sha256"])
            self.assertEqual(changes["max_principal"], "OFF")
            for change in (dict(max_principal="3000"), dict(expires_at_ms="1999999999999"),
                           dict(task_limits={"trend": "3000"}), dict(task_id="new", strategy_id="C", task_limit="100")):
                self.denied(dict(args, **change))
            with patch.dict(self.cap, grant_expired=True):
                self.denied(args)
            with patch.dict(grant, expires_at_ms=off):
                self.denied(args)
        self.native.assert_not_called()
        self.ctx["call"].assert_not_called()

    def test_exact_draw_preview_recheck_and_dispatch(self):
        plan, changes = self.review(self.allocate)
        self.assertEqual((changes["manual_after"], changes["grant_after"], changes["task_after"]),
                         ("9200", "2200", "1200"))
        changed = deepcopy(plan)
        changed["request"]["amount"] = "1"
        with self.assertRaises(ValueError):
            funding.submit(self.ctx, changed)
        self.ctx["call"].assert_not_called()
        funding.submit(self.ctx, plan)
        self.ctx["call"].assert_called_once_with(dict(action="CONFIRM_PRINCIPAL", command=plan["request"],
                                                      review_sha256=plan["review_sha256"]))
        self.cap["source_balance"]["financial_revision"] += 1
        self.assertNotEqual(self.review(self.allocate)[0]["review_sha256"], plan["review_sha256"])
        self.cap["source_balance"]["free"] = "799.99999999"
        self.denied(self.allocate)

    def test_invalid_scope_inputs_and_evidence_cannot_post(self):
        for changes in (dict(task_id="other"), dict(strategy_id="C"), dict(amount="0.000000001"),
                        dict(amount=1), dict(amount="2000.00000001"), dict(principal="delegate"),
                        dict(command_id="other"), dict(action="CONFIRM_PRINCIPAL"), dict(control_config="path")):
            self.denied(dict(self.allocate, **changes))
        for changes in (dict(operator=False), dict(principal="task-only"), dict(environment="paper"),
                        dict(account_id="elsewhere"), dict(now_ms=60000),
                        dict(svc=dict(self.fixture.svc, mode="LIVE"))):
            with patch.dict(self.ctx, **changes):
                self.denied(self.allocate)
        for changes in (dict(pending={}), dict(pending_return_principal="1"), dict(projection="AWAITING_JOURNAL")):
            with patch.dict(self.cap, **changes):
                self.denied(self.allocate)
        self.cap["grant"]["expires_at_ms"] = self.ctx["now_ms"]
        self.denied(self.allocate)
        self.native.assert_not_called()
        self.ctx["call"].assert_not_called()

    def test_add_and_split_preserve_loss(self):
        book = self.fixture.book()
        self.denied(self.allocate)
        args = dict(action="add", allocation_id="book-A", amount="1200")
        self.denied(dict(args, amount="1200.00000001"))
        with patch.dict(book, allow_additional_principal=False):
            self.denied(args)
        add, changes = self.review(args)
        self.assertEqual((changes["maximum"], changes["limited_by"], changes["loss"]), ("1200", "task", "100"))
        self.assertEqual(add["request"]["action"], "ADD_PRINCIPAL")
        self.cap["grant"]["principal_source"]["strategies_by_task"]["trend"].append("C")
        targets = [dict(strategy_id=name, allocation_id="book-" + name, amount="350",
                        allow_additional_principal=False) for name in ("B", "C")]
        args = dict(action="split", allocation_id="book-A", allocations=targets)
        for rows in ([], targets*2, targets[:1]*2, [targets[0], dict(targets[1], task_id="other")]):
            self.denied(dict(args, allocations=rows))
        with patch.dict(self.cap, contracts=[dict(strategy_id="A", expires_at_ms=50000)]):
            self.denied(args)
        split, changes = self.review(args)
        self.assertEqual(split["request"]["allocations"], targets)
        self.assertEqual((changes["managed_after"], changes["loss"]), ("0", "100"))
        self.assertEqual(changes["manual_before"], changes["manual_after"])
        self.assertEqual(changes["task_before"], changes["task_after"])

    def test_return_and_one_time_exit_never_restore_inactive_authority(self):
        self.fixture.book()
        args = dict(action="return", allocation_id="book-A", amount="700")
        self.denied(dict(args, amount="700.00000001"))
        self.denied(dict(args, other_cash="1"))
        plan, changes = self.review(args)
        self.assertEqual(plan["request"]["other_cash"], "0")
        self.assertEqual((changes["manual_after"], changes["grant_after"], changes["task_after"]),
                         ("9900", "2900", "1900"))
        self.denied(dict(args, action="exit"))
        self.cap["grant"]["revoked"] = True
        self.cap["source_balance"].update(funding_evidence_ready=False, exit_evidence_ready=True)
        self.denied(args)
        exit_plan, changes = self.review(dict(args, action="exit"))
        self.assertEqual(changes["grant_after"], "0")
        self.assertEqual(exit_plan["request"]["expires_at_ms"], 60000)
        self.operator(exit_plan, "exit-principal")

    def test_partial_surplus_return_and_transfer_preserve_approval(self):
        book = self.fixture.book()
        book.update(surplus="50", free_cash="750", cash_within_book_limit="750", trading_limit="750",
                    net_realized_profit="-50")
        book["revolving"]["net"] = "-50"
        for amount, principal, surplus, left in [("35", "0", "35", "2200"),
                                                 ("55", "5", "50", "2205"),
                                                 ("750", "700", "50", "2900")]:
            plan, changes = self.review(dict(action="return", allocation_id="book-A", amount=amount))
            self.assertEqual((plan["request"]["amount"], plan["request"]["other_cash"]), (principal, surplus))
            self.assertEqual((changes["amount"], changes["principal_amount"], changes["other_cash"],
                              changes["grant_after"], changes["maximum"]), (amount, principal, surplus, left, "750"))
        self.denied(dict(action="return", allocation_id="book-A", amount="750.00000001"))
        target = dict(allocation_id="book-B", strategy_id="B", amount="15", allow_additional_principal=True)
        args = dict(action="split", allocation_id="book-A", allocations=[target])
        plan, changes = self.review(args)
        self.assertEqual((changes["amount"], changes["principal_amount"], changes["other_cash"],
                          changes["grant_after"], changes["managed_after"]), ("15", "0", "15", "2200", "700"))
        self.assertEqual(plan["destinations"], [None])
        with patch.dict(self.ctx["status"], workers=[dict(strategy_id="B")]):
            self.denied(args)
        with patch.dict(self.cap, contracts=[dict(strategy_id="B", allocation_id="book-B",
                                                  generation=1, expires_at_ms=99999)]):
            self.denied(args)
        current = dict(deepcopy(book), allocation_id="book-B", strategy_id="B")
        self.cap["allocations"].append(current)
        updated, _ = self.review(args)
        self.assertEqual(updated["destinations"], [current])
        self.assertNotEqual(updated["review_sha256"], plan["review_sha256"])
        self.denied(dict(args, allocations=[dict(target, allocation_id="not-B")]))
        with patch.dict(self.ctx["status"], workers=[dict(strategy_id="B")]):
            self.denied(args)
        with patch.dict(self.cap, contracts=[dict(strategy_id="B", allocation_id="book-B",
                                                  generation=1, expires_at_ms=99999)]):
            self.denied(args)
            current["revolving"]["closed_contract_generation"] = 1
            self.review(args)

    def test_change_budget_or_extend_same_grant_once_without_releasing_losses(self):
        grant = self.cap["grant"]
        args = dict(action="renew", max_principal="3500", expires_at_ms=str(grant["expires_at_ms"]))
        original, _ = self.review(args)
        self.assertEqual(original["request"]["task_limits"]["trend"]["max_principal"], "2000")
        self.assertEqual(original["request"]["principal_limit"], "3500")
        self.fixture.book()  # 800 committed including 100 of loss
        grant["task_limits"]["trend"]["max_principal"] = grant["principal_limit"]
        self.cap["task_remaining"]["trend"] = self.cap["remaining_principal"]
        for override in [dict(max_principal="0"), dict(expires_at_ms="10000"),
                         dict(strategy_ids=["C"]), dict(allow_rotation=True), dict(max_principal="799.99999999")]:
            self.denied(dict(args, **override))
        for amount, end in [("3000", "1999999999999"), ("800", "1999999999999"),
                            ("3500", args["expires_at_ms"]), ("800", args["expires_at_ms"]),
                            ("3500", "3000000000000"), ("800", "3000000000000")]:
            plan, changes = self.review(dict(args, max_principal=amount, expires_at_ms=end))
            self.assertEqual((changes["previous_max_principal"], changes["max_principal"], changes["amount"],
                              changes["committed"]), ("3000", amount, "0", "800"))
            request = plan["request"]
            self.assertEqual(request["action"], "AUTHORIZE")
            self.assertEqual(request["grant_generation"], grant["grant_generation"] + 1)
            self.assertEqual(request["principal_source"], grant["principal_source"])
            self.assertEqual(request["task_limits"]["trend"]["max_principal"], amount)
            self.assertEqual(str(request["expires_at_ms"]), end)
            self.operator(plan, "grant")
        self.cap["grant_expired"] = True
        self.denied(args)
        self.review(dict(args, max_principal="800", expires_at_ms="3000000000000"))

    def test_deadline_only_requires_an_exact_native_review_or_blocks_without_replacement(self):
        grant = self.cap["grant"]
        args = dict(action="renew", expires_at_ms=str(grant["expires_at_ms"] + 1),
                    max_principal="3000.00", task_limits={"trend": "2000.0"})
        proof = dict(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"],
                     auth_generation=4, previous_expires_at_ms=grant["expires_at_ms"],
                     reviewed_grant_digest="a" * 64, grant_sha256=desk.cli._desk_digest(grant))
        self.denied(args)
        for change in (dict(grant_id="other"), dict(grant_generation=4), dict(grant_generation=3.0),
                       dict(auth_generation=True), dict(auth_generation=-1), dict(auth_generation=2**63),
                       dict(previous_expires_at_ms=grant["expires_at_ms"] - 1), dict(unreviewed=True),
                       dict(reviewed_grant_digest="z" * 64), dict(grant_sha256="f" * 64)):
            with self.subTest(change=change), patch.dict(self.ctx["status"], grant_extension_review=dict(proof, **change)):
                self.denied(args)
        with patch.dict(self.ctx["status"], grant_extension_review=proof):
            plan, changes = self.review(args)
            expected = dict(proof, command_id="server-command", action="EXTEND_GRANT",
                            expires_at_ms=grant["expires_at_ms"] + 1)
            del expected["grant_sha256"]
            self.assertEqual(plan["request"], expected)
            self.assertEqual(changes["affected_strategies"], "")
            with patch.dict(grant["task_limits"]["trend"], max_cumulative_notional="0"):
                self.denied(args)
            with patch.dict(self.cap, grant_expired=True):
                self.assertEqual(self.review(args)[0]["operation"], "RENEW")
        self.native.assert_not_called()
        self.ctx["call"].assert_not_called()

    def test_renew_independent_group_budgets_with_one_complete_review(self):
        grant = self.cap["grant"]
        self.fixture.book()
        grant["task_limits"]["second"] = dict(max_principal="500", allow_additional_principal=False)
        grant["principal_source"]["strategies_by_task"]["second"] = ["C"]
        self.cap["task_remaining"]["second"] = "500"
        args = dict(action="renew", max_principal="1100", expires_at_ms="1999999999999",
                    task_limits=dict(trend="800", second="300"))
        plan, changes = self.review(args)
        self.assertEqual(plan["request"]["principal_limit"], "1100")
        self.assertEqual(plan["request"]["task_limits"]["second"], dict(
            max_principal="300", allow_additional_principal=False))
        self.assertEqual(json.loads(changes["group_budgets"])["trend"]["committed"], "800")
        for invalid in [dict(trend="800"), dict(trend="799", second="300"), dict(trend="800", second="1101"),
                        dict(trend="800", other="300"), dict(trend="800", second={"max_principal":"300"})]:
            self.denied(dict(args, task_limits=invalid))

    def test_operator_review_alone_is_not_a_durable_receipt(self):
        plan, _ = self.review(dict(action="revoke"))
        self.native.return_value = dict(status="INCOMPLETE", operator_review_recorded=True, members=[
            dict(account_id="acct-sim", principal="private-operator", grant_id="reviewed", grant_generation=3,
                 command_id="server-command", error="timeout")])
        self.assertEqual(funding.submit(self.ctx, plan), dict(status="UNKNOWN"))
        self.native.assert_called_once()
        self.ctx["call"].assert_not_called()

    def test_lost_exit_reply_reconciles_original_command_without_reissuing(self):
        self.fixture.inactive(revoked=True)
        root = self.enterContext(TemporaryDirectory())
        self.ctx.update(lane=Path(root).resolve(), now_ms=funding_bridge._now())
        self.enterContext(patch.object(funding_bridge, "_resolve", return_value=self.ctx))
        self.native.side_effect = TimeoutError("operator reply lost")
        scope = dict(environment="live", account_id="acct-sim")

        def read(request):
            if request["action"] == "RISK_STATUS":
                return dict(type="CAPITAL_RESULT", status="OK", scope="account",
                            account_restricted=False, account_loss_latched=False,
                            account_valuation_fresh=True, risk_increase="REQUIRES_ORDER_CHECKS")
            self.assertEqual(request["action"], "STATUS")
            original = self.native.call_args.kwargs["request"]["request"]
            self.assertEqual(request["desktop_commands"], [original])
            return dict(type="CAPITAL_RESULT", status="OK", receipts=[
                dict(status="DURABLE", receipt=dict(command_id=original["command_id"]))])

        self.ctx["call"].side_effect = read
        args = dict(action="exit", allocation_id="book-A", amount="700")
        review = funding_bridge.dispatch(None, "funding_preview", dict(scope, input=args))
        self.assertLessEqual(review["expires_at_ms"] - self.ctx["now_ms"], 60000)
        self.native.assert_not_called()
        confirm = dict(scope, review_id=review["review_id"], digest=review["digest"])
        result = funding_bridge.dispatch(None, "funding_confirm", confirm)
        self.assertEqual(result["stage"], "UNKNOWN")
        resolved = funding_bridge.dispatch(None, "funding_confirm", confirm)
        self.assertEqual(resolved["stage"], "DURABLE")
        self.assertEqual(resolved["command_ids"], [review["review_id"]])
        self.native.assert_called_once()
        self.assertEqual(self.native.call_args.args[-1], "exit-principal")


if __name__ == "__main__":
    unittest.main()
