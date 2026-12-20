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

    def test_grant_renew_and_revoke_use_native_operator_and_no_draw(self):
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"], max_reinvest_bps="3000",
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
        renewed, changes = self.review(args)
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

    def test_add_and_split_preserve_loss_and_watermark(self):
        book = self.fixture.book()
        book["profit_high_water"] = "12"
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
        for rows in (targets[:1], targets[:1]*2, [targets[0], dict(targets[1], task_id="other")]):
            self.denied(dict(args, allocations=rows))
        with patch.dict(self.cap, contracts=[dict(strategy_id="A", expires_at_ms=50000)]):
            self.denied(args)
        split, changes = self.review(args)
        self.assertEqual(split["request"]["allocations"], targets)
        self.assertEqual((changes["managed_after"], changes["loss"], changes["profit_high_water"]), ("0", "100", "12"))
        self.assertEqual(changes["manual_before"], changes["manual_after"])
        self.assertEqual(changes["task_before"], changes["task_after"])

    def test_return_and_one_time_exit_never_restore_inactive_authority(self):
        book = self.fixture.book()
        book["profit_high_water"] = "0"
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

    def test_operator_review_alone_is_not_a_durable_receipt(self):
        plan, _ = self.review(dict(action="revoke"))
        self.native.return_value = dict(status="INCOMPLETE", operator_review_recorded=True, members=[
            dict(account_id="acct-sim", principal="private-operator", grant_id="reviewed", grant_generation=3,
                 command_id="server-command", error="timeout")])
        self.assertEqual(funding.submit(self.ctx, plan), dict(status="UNKNOWN"))
        self.native.assert_called_once()
        self.ctx["call"].assert_not_called()

    def test_lost_exit_reply_reconciles_original_command_without_reissuing(self):
        self.fixture.inactive(revoked=True)["profit_high_water"] = "0"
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
