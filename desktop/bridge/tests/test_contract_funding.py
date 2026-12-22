from pathlib import Path
import sys
import time
import unittest
from unittest.mock import patch

root = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(root / path) for path in ("desktop/bridge", "tests", "mcp")]
import test_desk_contract as desk
import funding_bridge
import funding_actions
import operator_live

cli = desk.cli


class ContractFunding(unittest.TestCase):
    def setUp(self):
        d = self.d = desk.DeskContract()
        self.addCleanup(d.doCleanups)
        d.setUp()
        d.request['program']['rules'] = [dict(action=dict(kind='SET_STATE'))]
        self.bound = d.status
        d.status = d.fixture.unbound
        self.op = object.__new__(operator_live.PersonalOperator)
        self.op.root = d.lane
        self.op.bridge = object()
        self.op.check = lambda: None
        self.op.cli = lambda: cli
        self.op.config = d.lane
        self.sent = []
        self.lost = None
        self.enterContext(patch.object(cli, "connect_live", side_effect=self.connect))
        self.enterContext(patch.object(funding_bridge, "_resolve", side_effect=self.context))
        self.enterContext(patch.object(funding_actions, "submit", side_effect=self.submit))

    def connect(self, args):
        d = self.d
        return cli.additional_contract(args, d.lane, cli.document(args.input),
                                       dict(account_id="acct-sim", revision=1), d.expiry)

    def context(self, *args):
        d = self.d
        return dict(lane=d.lane, cli=cli, svc=d.svc, status=d.status, personal=getattr(self, "personal", {}),
                    owner=dict(binding=d.fixture.binding, writer="owner", epoch=1),
                    environment="live", account_id="acct-sim", operator=True, principal="private-operator",
                    verify_endpoint=lambda: None, now_ms=time.time_ns()//1000000,
                    watch_deadline=time.monotonic_ns()+10000000000, call=self.read)

    def read(self, message):
        if message["action"] == "STATUS":
            command, = message["desktop_commands"]
            self.assertIn(command, self.sent)
            return dict(self.d.status, receipts=[dict(status="DURABLE", receipt=dict(command_id=command["command_id"]))])
        return dict(type="CAPITAL_RESULT", status="OK", scope="account", revision=0,
                    account_loss_latched=False, account_restricted=False, account_valuation_fresh=None,
                    risk_increase="REQUIRES_ORDER_CHECKS", policy=None, observer={"loss_limits": {}})

    def submit(self, ctx, plan):
        cmd = plan["request"]
        self.sent.append(cmd)
        cap = self.bound["capital"]
        if cmd["action"] == "AUTHORIZE":
            self.d.status = self.bound
            grant = {k:v for k,v in cmd.items() if k not in ("action", "command_id")}
            grant.update(principal="private-operator", credential_binding=self.d.fixture.binding, revoked=False)
            task, = grant["task_limits"]
            if cap["grant_expired"] or cmd["grant_generation"] > 1:
                cap["grant_expired"] = False
                cap["source_balance"]["financial_revision"] += 1
            cap.update(grant=grant, remaining_principal="800", task_remaining={task:"800"})
        elif cmd["action"] == "TRANSFER_POSITION":
            if not cap["allocations"]:
                self.d.fixture.fixture.book()
            cap["allocations"][0].update(allocation_id=cmd["allocation_id"], task_id=cmd["task_id"],
                 financial_revision=cmd["financial_revision"], deployed_capital="0.15", trading_limit="0")
        else:
            self.assertEqual(cmd["action"], "ALLOCATE")
            self.assertEqual(cmd["amount"], "800")
            self.d.fixture.fixture.book()
            cap["allocations"][0].update(allocation_id=cmd["allocation_id"], task_id=cmd["task_id"])
        if self.lost == cmd["action"]:
            raise OSError("lost")
        return dict(status="DURABLE", receipt=dict(command_id=cmd["command_id"]))

    def preview(self):
        return self.op.review(dict(self.d.intent, initial_allocation="800"), "acct-sim")

    def confirm(self, review):
        return self.op.confirm(review["id"], review["review_sha256"])["status"]

    def test_registered_prediction_claim_funds_only_reviewed_outcome(self):
        from copy import deepcopy
        d = self.d
        instrument = "pm." + "7" * 64
        claim = dict(market=dict(id="42", version="v2", positionIds=["512", "513"]),
                     asset_id="512", tick_size="0.01", fee_upper_bps=10)
        svc = d.svc
        svc.update(base="PM.YES", quote="pUSD", capital=dict(policy="FIXED_CAPITAL", cap="10000"))
        svc["allocations"][0]["asset"] = "pUSD"
        svc["domain"].update(venue="polymarket", product="PREDICTION_CLAIM", instrument="PM.YES")
        svc["venue"].update(adapter="POLYMARKET_NATIVE_LIVE", polygon_rpc_url="https://rpc.invalid",
                            claims=[dict(claim, asset_id="1")])
        (d.lane/"service.json").write_text(cli.json.dumps(svc), encoding="utf8")
        self.personal = dict(account_snapshot=dict(available="1000", locked="0", total="1000"))
        d.status["source_balance"].update(asset="pUSD", funding_limit="1000")
        self.bound["capital"]["source_balance"].update(asset="pUSD", funding_limit="1000")
        d.request["execution_scope"].update(venue="polymarket", product="PREDICTION_CLAIM", instrument=instrument)
        d.intent.update(claim, outcome="Yes")
        proposed = deepcopy(svc)
        proposed["base"] = proposed["domain"]["instrument"] = instrument
        proposed["venue"]["claims"] = [claim]
        original = d.control
        def control(lane, msg):
            if msg.get("claim_instrument") == instrument:
                return dict(d.status, registered_claim=claim)
            return original(lane, msg)
        with patch.object(cli, "connection_plan", return_value=(dict(service=proposed), d.request)):
            with self.assertRaisesRegex(ValueError, "not registered"):
                self.preview()
            with patch.object(cli, "_desk_control", side_effect=control):
                review = self.preview()
                self.assertIn(instrument, review["summary"])
                self.assertFalse(self.sent)
                self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
                self.assertEqual(self.sent[0]["instruments"], [instrument])
                self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
                self.assertEqual(len(self.sent), 2)

    def test_first_and_duplicate(self):
        self.assertTrue(self.op.review(self.d.intent, "acct-sim")["funding_required"])
        review = self.preview()
        self.assertTrue(review["initial_funding"])
        self.assertFalse(self.sent)
        with self.assertRaises(ValueError):
            self.op.confirm(review["id"], "0"*64)
        self.assertFalse(self.sent)
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["AUTHORIZE","ALLOCATE"])
        self.assertEqual(sum(m["action"]=="CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def takeover(self, expired=False, existing=False, failure=None, extend=False):
        self.d.status = self.bound
        cap = self.bound["capital"]
        if existing:
            self.d.fixture.fixture.book()
        if extend:
            cap["grant"]["expires_at_ms"] = self.d.expiry // 1000000 - 60000
        if expired:
            cap["grant_expired"] = True
            cap["grant"]["expires_at_ms"] = 1
            cap["grant"]["principal_source"]["strategies_by_task"]["trend"] = ["B"]
        self.bound["inventory"] = dict(instrument="BTCUSDT", asset="BTC",
            financial_revision=cap["source_balance"]["financial_revision"], free_by_strategy={"desk-tickets":"15"})
        intent = dict(self.d.intent, position_transfer=dict(sources=[dict(source="desk-tickets", quantity="15")]))
        review = self.op.review(intent, "acct-sim")
        self.assertFalse(self.sent)
        self.assertIn("15 BTC", review["summary"])
        if failure:
            error, expected = failure
            with patch.object(funding_actions, "submit", side_effect=error) as submit:
                self.assertEqual(self.confirm(review), expected)
                self.assertEqual(self.confirm(review), expected)
                self.assertEqual(submit.call_count, 1)
            self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))
            self.assertFalse((self.d.lane/"manual-contracts"/(review["id"]+".transfer.json")).exists())
            return
        if self.lost:
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            review = self.op.review(intent, "acct-sim")
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], (["AUTHORIZE"] if expired or extend else [])+["TRANSFER_POSITION"])
        self.assertEqual(sum(m["action"]=="CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def test_replacement_needs_expired_matching_rejection(self):
        ctx = self.context()
        folder = funding_bridge._folder(ctx)
        folder.mkdir(exist_ok=True)
        identity = "desk-" + "4"*32
        request = dict(action="AUTHORIZE", command_id=identity, grant_id="grant", grant_generation=2,
                       expires_at_ms=ctx["now_ms"])
        plan = dict(request=request)
        old = dict(review_id=identity, scope=funding_bridge._scope(ctx), input=dict(action="renew"),
                   plan=plan, owner=ctx["owner"])
        funding_bridge._record(folder/(identity+".review.json"), old)
        rejected = dict(operation_id=identity, stage="REJECTED", digest=funding_bridge._digest(old), action="renew")
        self.assertIsNone(funding_bridge._expired_rejection(ctx, plan))
        funding_bridge._record(folder/(identity+".result.json"), rejected)
        new = dict(request=dict(request, command_id="other", expires_at_ms=ctx["now_ms"]+60000))
        self.assertEqual(funding_bridge._expired_rejection(ctx, new)["request"], request)
        self.assertIsNone(funding_bridge._expired_rejection(dict(ctx, now_ms=ctx["now_ms"]-1), new))
        self.assertIsNone(funding_bridge._expired_rejection(dict(ctx, owner=dict(binding="other")), new))
        self.assertIsNone(funding_bridge._expired_rejection(ctx, dict(request=dict(request, grant_generation=3))))

    def test_renewal_conflict_no_order(self):
        self.takeover(expired=True, failure=(ValueError("CAPITAL_OPERATOR_REVIEW_ID_CONFLICT"), "POSITION_RENEWAL_CONFLICT"))

    def test_renewal_timeout_no_order(self):
        self.takeover(expired=True, failure=(TimeoutError(), "POSITION_RENEWAL_TIMEOUT"))

    def test_renewal_unknown_no_order(self):
        self.takeover(expired=True, failure=(OSError(), "POSITION_RENEWAL_UNVERIFIED"))

    def test_takeover_extends_active_term(self):
        self.takeover(extend=True)

    def test_local_transfer_refusal_is_terminal(self):
        self.takeover(failure=(ValueError("FUNDING_ACTION_DENIED"), "POSITION_TRANSFER_NOT_SENT"))

    def test_takeover_renew(self):
        self.takeover(expired=True)

    def test_takeover_existing(self):
        self.takeover(existing=True)

    def test_takeover_reply_loss(self):
        self.lost = "TRANSFER_POSITION"
        self.takeover(expired=True)

    def test_existing_grant(self):
        self.d.status = self.bound
        self.assertEqual(self.confirm(self.preview()), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["ALLOCATE"])

    def test_existing_loss_no_transfer(self):
        self.d.status = self.bound
        self.d.fixture.fixture.book()
        preview = self.preview()
        self.assertIn("Transfer from Manual: 0", preview["summary"])
        self.assertEqual(self.confirm(preview), "CONTRACT_COMMITTED")
        self.assertFalse(self.sent)

    def recover(self, stage):
        self.lost = stage
        review = self.preview()
        self.assertEqual(self.confirm(review), "FUNDING_PENDING")
        original = self.preview()
        self.assertTrue(original["funding_pending"])
        self.assertEqual(original["id"], review["id"])
        self.assertEqual(self.confirm(original), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["AUTHORIZE","ALLOCATE"])

    def test_lost_activation(self):
        self.d.outcome = "UNKNOWN"
        review = self.preview()
        self.assertEqual(self.confirm(review), "FUNDING_PENDING")
        command, = [m["command"] for m in self.d.calls if m["action"] == "CONFIRM_CONTRACT"]
        self.bound.update(current_contracts=[], receipts=[dict(status="DURABLE", receipt=dict(command_id=command["command_id"]))])
        self.assertEqual(self.confirm(self.preview()), "CONTRACT_COMMITTED")
        self.assertEqual(len(self.sent), 2)
        self.assertEqual(sum(m["action"]=="CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def test_stale_transfer(self):
        self.d.status = self.bound
        review = self.preview()
        self.bound["capital"]["source_balance"]["free"] = "0"
        self.assertEqual(self.confirm(review), "FUNDING_REVIEW_REQUIRED")
        self.assertFalse(self.sent)

    def test_lost_grant(self):
        self.recover("AUTHORIZE")

    def test_lost_transfer(self):
        self.recover("ALLOCATE")
