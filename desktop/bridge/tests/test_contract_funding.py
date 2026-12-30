from copy import deepcopy
from pathlib import Path
import sys
import time
import unittest
from unittest.mock import patch

root = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(root / path) for path in ("desktop/bridge", "tests", "mcp")]
import test_desk_contract as desk
import contract_funding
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
        self.lookups = []
        self.lost = None
        self.renewal_delta = 1
        self.receipts = {}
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
            self.lookups.append(command)
            return dict(self.d.status, receipts=[self.receipts[command["command_id"]]])
        return dict(type="CAPITAL_RESULT", status="OK", scope="account", revision=0,
                    account_loss_latched=False, account_restricted=False, account_valuation_fresh=None,
                    risk_increase="REQUIRES_ORDER_CHECKS", policy=None, observer={"loss_limits": {}})

    def submit(self, ctx, plan):
        cmd = plan["request"]
        self.sent.append(cmd)
        cap = self.bound["capital"]
        receipt = dict(command_id=cmd["command_id"])
        if cmd["action"] == "AUTHORIZE":
            self.d.status = self.bound
            grant = {k:v for k,v in cmd.items() if k not in ("action", "command_id", "reviewed_replacement_digest")}
            grant.update(principal="private-operator", credential_binding=self.d.fixture.binding, revoked=False)
            task, = grant["task_limits"]
            if cap["grant_expired"] or cmd["grant_generation"] > 1:
                for row in cap["contracts"]:
                    if row["grant_generation"] == cap["grant"]["grant_generation"]:
                        book = next(b for b in cap["allocations"] if b["allocation_id"] == row["allocation_id"])
                        book["revolving"]["closed_contract_generation"] = row["generation"]
                cap["grant_expired"] = False
                before = cap["source_balance"]["financial_revision"]
                after = before + self.renewal_delta
                receipt["effect"] = dict(financial_revision_before=before, financial_revision_after=after)
                cap["source_balance"]["financial_revision"] = after
            cap.update(grant=grant, remaining_principal="800", task_remaining={task:"800"})
        elif cmd["action"] == "EXTEND_GRANT":
            before = cap["source_balance"]["financial_revision"]
            after = before + self.renewal_delta
            receipt.update(command_digest=cli._desk_digest(cmd), epoch=2, sequence=7, event_id="c" * 64,
                           effect=dict(grant_extension=cmd, credits=[], financial_revision_before=before,
                                       financial_revision_after=after))
            cap["grant"]["expires_at_ms"] = cmd["expires_at_ms"]
            cap["source_balance"]["financial_revision"] = after
            self.bound.pop("grant_extension_review")
        elif cmd["action"] == "TRANSFER_POSITION":
            dest = next((b for b in cap["allocations"] if b["strategy_id"] == cmd["strategy_id"]), None)
            if dest is None:
                dest = dict(strategy_id=cmd["strategy_id"], task_id=cmd["task_id"], allocation_id=cmd["allocation_id"],
                            managed_principal="0", free_cash="0", surplus="0",
                            revolving=dict(principal_loss="0", deficit="0", closed_contract_generation=0))
                cap["allocations"].append(dest)
            cap["source_balance"]["financial_revision"] += 1
            dest.update(financial_revision=cap["source_balance"]["financial_revision"],
                        deployed_capital="0.15", trading_limit="0")
        else:
            self.assertEqual(cmd["action"], "ALLOCATE")
            self.assertEqual(cmd["amount"], "800")
            self.d.fixture.fixture.book()
            cap["allocations"][0].update(allocation_id=cmd["allocation_id"], task_id=cmd["task_id"])
        self.receipts[cmd["command_id"]] = dict(status="DURABLE", receipt=receipt)
        if self.lost == cmd["action"]:
            raise OSError("lost")
        return self.receipts[cmd["command_id"]]

    def preview(self):
        return self.op.review(dict(self.d.intent, initial_allocation="800"), "acct-sim")

    def confirm(self, review):
        return self.op.confirm(review["id"], review["review_sha256"])["status"]

    def test_registered_prediction_claim_funds_only_reviewed_outcome(self):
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

    def position_review(self, expired=False, existing=False, extend=False, language="en",
                        source="desk-tickets", proof=None):
        self.d.status = self.bound
        cap = self.bound["capital"]
        if existing:
            self.d.fixture.fixture.book()
        if extend:
            grant = cap["grant"]
            grant["expires_at_ms"] = self.d.expiry // 1000000 - 60000
            if proof is not False:
                self.bound["grant_extension_review"] = dict(
                    grant_id=grant["grant_id"], grant_generation=grant["grant_generation"], auth_generation=4,
                    previous_expires_at_ms=grant["expires_at_ms"], reviewed_grant_digest="a" * 64,
                    grant_sha256=cli._desk_digest(grant))
                self.bound["grant_extension_review"].update(proof or {})
        if expired:
            cap["grant_expired"] = True
            cap["grant"]["expires_at_ms"] = 1
            cap["grant"]["principal_source"]["strategies_by_task"]["trend"] = ["B"]
        self.bound["inventory"] = dict(instrument="BTCUSDT", asset="BTC",
            financial_revision=cap["source_balance"]["financial_revision"], free_by_strategy={source:"15"})
        intent = dict(self.d.intent, position_transfer=dict(sources=[dict(source=source, quantity="15")]))
        review = self.op.review(intent, "acct-sim", language)
        self.assertFalse(self.sent)
        self.assertIn("15 BTC", review["summary"])
        return review, intent

    def takeover(self, expired=False, existing=False, failure=None, extend=False, blocked=False):
        review, intent = self.position_review(expired, existing, extend)
        renewal = ["AUTHORIZE"] if expired else ["EXTEND_GRANT"] if extend else []
        if blocked:
            self.assertEqual(self.confirm(review), "POSITION_TRANSFER_NOT_SENT")
            self.assertEqual(self.confirm(review), "POSITION_TRANSFER_NOT_SENT")
            self.assertEqual([c["action"] for c in self.sent], renewal)
            self.assertFalse((self.d.lane/"manual-contracts"/(review["id"]+".transfer.json")).exists())
            self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))
            return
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
        self.assertEqual([c["action"] for c in self.sent], renewal + ["TRANSFER_POSITION"])
        self.assertEqual(sum(m["action"]=="CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def current_contract(self):
        self.d.fixture.fixture.book()
        contract = dict(strategy_id="A", allocation_id="book-A", kind="CONTINUOUS", grant_id="reviewed", grant_generation=3,
                        contract_id="contract-A", generation=2, expires_at_ms=self.d.expiry // 1000000 - 90000)
        self.bound["capital"]["contracts"] = [contract]
        return contract

    def legacy_replacement(self, language="en"):
        # Recreate a saved active replacement. Confirmation always uses today's dispatcher.
        with patch.object(contract_funding, "_position_renewal", new=contract_funding._replacement_renewal):
            return self.position_review(extend=True, language=language, proof=False)

    def test_takeover_replacement_names_retired_contract_and_recovers_transfer_once(self):
        self.current_contract()
        review, intent = self.legacy_replacement()
        self.assertIn("Replace grant reviewed · 3 → 4", review["summary"])
        self.assertIn("A · contract-A · generation 2", review["summary"])
        self.assertIn("The replacement will retire 1 contract before transfer.", review["summary"])
        self.lost = "TRANSFER_POSITION"
        self.assertEqual(self.confirm(review), "FUNDING_PENDING")
        self.assertEqual(self.confirm(self.op.review(intent, "acct-sim")), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["AUTHORIZE", "TRANSFER_POSITION"])

    def test_takeover_binds_contract_set_and_wallet_revision_to_native_request(self):
        contract = self.current_contract()
        review, _ = self.legacy_replacement()
        cap = self.bound["capital"]
        previous = cap["grant"]
        old_revision = cap["source_balance"]["financial_revision"]
        affected = {k: contract[k] for k in ("allocation_id", "contract_id", "strategy_id",
                                             "generation", "expires_at_ms")}
        impact = dict(grant_sha256=cli._desk_digest(previous), generation=3,
                      expired=False, contracts=[affected])
        expected = cli._desk_digest(dict(schema="myrmeon-desk-replacement/1",
                                         financial_revision=old_revision, impact=impact))
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.sent[0]["reviewed_replacement_digest"], expected)
        self.assertNotIn("reviewed_replacement_digest", cap["grant"])
        self.assertNotIn("reviewed_replacement_digest", self.sent[1])

    def test_takeover_revision_changes_before_submission_require_a_new_review(self):
        self.current_contract()
        review, _ = self.legacy_replacement()
        self.bound["capital"]["source_balance"]["financial_revision"] += 1
        self.assertEqual(self.confirm(review), "POSITION_RENEWAL_STALE")
        self.assertFalse(self.sent)

    def test_takeover_sufficient_grant_omits_replacement(self):
        self.current_contract()
        self.d.request["manifest"]["strategy_id"] = "B"
        review, _ = self.position_review()
        self.assertNotIn("Extend grant", review["summary"])
        self.assertNotIn("Replace grant", review["summary"])
        self.assertNotIn("contract-A", review["summary"])
        self.assertNotIn("replacement will retire", review["summary"])
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["TRANSFER_POSITION"])

    def test_takeover_expired_grant_shows_task_addition(self):
        review, _ = self.position_review(expired=True)
        self.assertIn("Add strategy A to task trend.", review["summary"])
        self.assertIn("The replacement will retire 0 contracts before transfer.", review["summary"])

    def test_takeover_closed_contract_is_not_retired_again(self):
        self.current_contract()
        self.bound["capital"]["allocations"][0]["revolving"]["closed_contract_generation"] = 2
        review, _ = self.legacy_replacement(language="zh")
        self.assertIn("替换授权 reviewed · 3 → 4", review["summary"])
        self.assertIn("划拨前将关闭的合同数为 0", review["summary"])
        self.assertNotIn("contract-A", review["summary"])

    def test_takeover_same_strategy_different_contract_blocks_first_authorization(self):
        contract = self.current_contract()
        review, _ = self.legacy_replacement()
        contract["contract_id"] = "replacement-A"
        self.assertEqual(self.confirm(review), "POSITION_RENEWAL_STALE")
        self.assertFalse(self.sent)
        self.assertFalse(list(funding_bridge._folder(self.context()).glob("*.attempt.json")))

    def test_takeover_unavailable_contract_evidence_blocks_authorization(self):
        contract = self.current_contract()
        cap = self.bound["capital"]
        for changes in (dict(pending={}), dict(truncated=True), dict(contracts=None), dict(contracts=[contract, contract]),
                        dict(contracts=[dict(contract, grant_generation=4)]),
                        dict(contracts=[dict(contract, allocation_id="missing")])):
            with self.subTest(changes=changes), patch.dict(cap, changes), self.assertRaises(ValueError):
                self.legacy_replacement()
        review, _ = self.legacy_replacement()
        cap["projection"] = "AWAITING_JOURNAL"
        self.assertEqual(self.confirm(review), "POSITION_RENEWAL_STALE")
        self.assertFalse(self.sent)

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

    def test_stale_replacement_at_native_review_never_attempts_transfer(self):
        self.takeover(expired=True, failure=(ValueError("CAPITAL_REPLACEMENT_REVIEW_STALE"),
                                            "POSITION_RENEWAL_STALE"))

    def test_renewal_conflict_no_order(self):
        self.takeover(expired=True, failure=(ValueError("CAPITAL_OPERATOR_REVIEW_ID_CONFLICT"), "POSITION_RENEWAL_CONFLICT"))

    def test_renewal_timeout_no_order(self):
        self.takeover(expired=True, failure=(TimeoutError(), "POSITION_RENEWAL_TIMEOUT"))

    def test_renewal_unknown_no_order(self):
        self.takeover(expired=True, failure=(OSError(), "POSITION_RENEWAL_UNVERIFIED"))

    def test_takeover_extends_active_term(self):
        cap = self.bound["capital"]
        existing = deepcopy(self.current_contract())
        original_book = deepcopy(cap["allocations"][0])
        self.d.request["manifest"]["strategy_id"] = "B"
        self.renewal_delta = 3
        review, _ = self.position_review(extend=True)
        self.assertIn("Extend grant reviewed · 3", review["summary"])
        self.assertIn("Existing contracts keep their own deadlines.", review["summary"])
        self.assertNotIn("Replace grant", review["summary"])
        self.assertNotIn("retire", review["summary"])
        self.assertNotIn("contract-A", review["summary"])
        before = cap["source_balance"]["financial_revision"]
        deadline = self.d.expiry // 1000000
        expected = dict(deepcopy(cap["grant"]), expires_at_ms=deadline)
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        extend, transfer = self.sent
        self.assertEqual([extend["action"], transfer["action"]], ["EXTEND_GRANT", "TRANSFER_POSITION"])
        self.assertEqual(extend["previous_expires_at_ms"], deadline - 60000)
        self.assertEqual(extend["expires_at_ms"], deadline)
        self.assertEqual(extend["reviewed_grant_digest"], "a" * 64)
        self.assertEqual(extend["auth_generation"], 4)
        self.assertEqual(transfer["financial_revision"], before + 3)
        self.assertEqual(transfer["sources"], [dict(source_strategy="desk-tickets", quantity="15")])
        self.assertEqual(transfer["strategy_id"], "B")
        activation, = [m["command"] for m in self.d.calls if m["action"] == "CONFIRM_CONTRACT"]
        self.assertEqual(activation["contract"]["strategy_id"], "B")
        self.assertEqual(activation["contract"]["expires_at_ms"], deadline)
        for command in (extend, transfer, activation):
            self.assertEqual((command["grant_id"], command["grant_generation"]), ("reviewed", 3))
            self.assertNotIn("reviewed_replacement_digest", command)
        self.assertEqual(cap["grant"], expected)
        self.assertEqual(cap["contracts"], [existing])
        self.assertEqual(cap["allocations"][0], original_book)

    def test_takeover_extension_chinese_summary(self):
        self.current_contract()
        self.d.request["manifest"]["strategy_id"] = "B"
        review, _ = self.position_review(extend=True, language="zh")
        self.assertIn("延长授权 reviewed · 3", review["summary"])
        self.assertIn("原合同各自的截止时间不变。", review["summary"])
        self.assertNotIn("替换授权", review["summary"])
        self.assertNotIn("划拨前将关闭", review["summary"])

    def test_takeover_extension_requires_current_grant_proof(self):
        for proof in (False, dict(grant_id="other"), dict(grant_generation=4),
                      dict(previous_expires_at_ms=1), dict(grant_sha256="0" * 64)):
            with self.subTest(proof=proof), self.assertRaises(ValueError):
                self.position_review(extend=True, proof=proof)
        self.assertFalse(self.sent)

    def test_takeover_extension_refuses_busy_destination_or_source(self):
        self.current_contract()
        with self.assertRaises(ValueError):
            self.position_review(extend=True)
        self.d.request["manifest"]["strategy_id"] = "B"
        with self.assertRaises(ValueError):
            self.position_review(extend=True, source="A")
        self.assertFalse(self.sent)
        self.assertFalse(list(funding_bridge._folder(self.context()).glob("*.attempt.json")))

    def stale_extension(self, review):
        self.assertEqual(self.confirm(review), "POSITION_RENEWAL_STALE")
        self.assertFalse(self.sent)
        self.assertFalse(list(funding_bridge._folder(self.context()).glob("*.attempt.json")))
        self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))

    def test_takeover_extension_rechecks_contract_identity(self):
        contract = self.current_contract()
        self.d.request["manifest"]["strategy_id"] = "B"
        review, _ = self.position_review(extend=True)
        contract["contract_id"] = "replacement-A"
        self.stale_extension(review)

    def test_takeover_extension_rechecks_wallet_revision(self):
        review, _ = self.position_review(extend=True)
        self.bound["capital"]["source_balance"]["financial_revision"] += 1
        self.stale_extension(review)

    def test_takeover_extension_rechecks_authority(self):
        review, _ = self.position_review(extend=True)
        self.bound["grant_extension_review"]["auth_generation"] += 1
        self.stale_extension(review)

    def test_takeover_extension_expiring_before_confirm_never_replaces(self):
        review, _ = self.position_review(extend=True)
        self.bound["capital"]["grant_expired"] = True
        self.stale_extension(review)

    def test_takeover_extension_native_stale_never_transfers(self):
        self.takeover(extend=True, failure=(ValueError("CAPITAL_EXTENSION_REVIEW_STALE"),
                                           "POSITION_RENEWAL_STALE"))

    def test_takeover_lost_extension_reply_recovers_original_id(self):
        review, intent = self.position_review(extend=True)
        self.lost = "EXTEND_GRANT"
        self.assertEqual(self.confirm(review), "POSITION_RENEWAL_UNVERIFIED")
        self.assertEqual([c["action"] for c in self.sent], ["EXTEND_GRANT"])
        self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))
        self.assertFalse((self.d.lane/"manual-contracts"/(review["id"]+".transfer.json")).exists())
        pending = self.op.review(intent, "acct-sim")
        self.assertEqual(pending["id"], review["id"])
        self.assertEqual(self.confirm(pending), "CONTRACT_COMMITTED")
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual([c["action"] for c in self.sent], ["EXTEND_GRANT", "TRANSFER_POSITION"])
        self.assertIn(self.sent[0], self.lookups)
        self.assertEqual(sum(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def test_takeover_lost_transfer_after_extension_recovers_only_transfer(self):
        self.lost = "TRANSFER_POSITION"
        self.takeover(extend=True)
        self.assertEqual(self.lookups[-1], self.sent[1])
        self.assertEqual(self.lookups.count(self.sent[0]), 1)

    def test_takeover_extension_missing_receipt_revision(self):
        def missing(ctx, plan):
            reply = self.submit(ctx, plan)
            del reply["receipt"]["effect"]["financial_revision_after"]
            return reply
        with patch.object(funding_actions, "submit", side_effect=missing):
            self.takeover(extend=True, blocked=True)

    def test_takeover_extension_stale_receipt_revision(self):
        def stale(ctx, plan):
            reply = self.submit(ctx, plan)
            reply["receipt"]["effect"]["financial_revision_before"] -= 1
            return reply
        with patch.object(funding_actions, "submit", side_effect=stale):
            self.takeover(extend=True, blocked=True)

    def test_takeover_extension_requires_revision_advance(self):
        self.renewal_delta = 0
        self.takeover(extend=True, blocked=True)

    def test_takeover_independent_change_after_extension(self):
        def changed(ctx, plan):
            result = self.submit(ctx, plan)
            self.bound["capital"]["source_balance"]["financial_revision"] += 1
            return result
        with patch.object(funding_actions, "submit", side_effect=changed):
            self.takeover(extend=True, blocked=True)

    def test_takeover_failed_transfer_keeps_extension_and_contract(self):
        original = deepcopy(self.current_contract())
        self.d.request["manifest"]["strategy_id"] = "B"
        review, _ = self.position_review(extend=True)
        def reject_transfer(ctx, plan):
            if plan["operation"] == "TRANSFER_POSITION":
                raise ValueError("FUNDING_ACTION_DENIED")
            return self.submit(ctx, plan)
        with patch.object(funding_actions, "submit", side_effect=reject_transfer) as submit:
            self.assertEqual(self.confirm(review), "POSITION_TRANSFER_NOT_SENT")
            self.assertEqual(self.confirm(review), "POSITION_TRANSFER_NOT_SENT")
            self.assertEqual(submit.call_count, 2)
        self.assertEqual([c["action"] for c in self.sent], ["EXTEND_GRANT"])
        self.assertEqual(self.bound["capital"]["contracts"], [original])
        self.assertEqual(self.bound["capital"]["allocations"][0]["revolving"]["closed_contract_generation"], 0)
        self.assertEqual(self.bound["capital"]["grant"]["expires_at_ms"], self.d.expiry // 1000000)
        self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))

    def test_takeover_waits_for_owner_after_extension_and_after_transfer(self):
        review, intent = self.position_review(extend=True)
        balance = self.bound["capital"]["source_balance"]

        def advance_without_watch(ctx, plan):
            reply = self.submit(ctx, plan)
            balance["funding_evidence_ready"] = False
            return reply

        with patch.object(funding_actions, "submit", side_effect=advance_without_watch):
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT"])
            balance["funding_evidence_ready"] = True
            self.assertEqual(self.confirm(self.op.review(intent, "acct-sim")), "FUNDING_PENDING")
            self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT", "TRANSFER_POSITION"])
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))
            balance["funding_evidence_ready"] = True
            self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(len(self.sent), 2)
        self.assertEqual(sum(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def test_takeover_watch_fallback_keeps_original_pointer(self):
        review, intent = self.position_review(extend=True)
        resolve = funding_bridge._resolve
        with patch.object(funding_bridge, "_resolve", side_effect=lambda *args:
                          {"personal_view": {}} if self.sent else resolve(*args)):
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            self.assertEqual(self.confirm(review), "FUNDING_PENDING")
            self.assertEqual(len(self.sent), 1)
        original = self.op.review(intent, "acct-sim")
        self.assertEqual(original["id"], review["id"])
        self.assertEqual(self.confirm(original), "CONTRACT_COMMITTED")
        self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT", "TRANSFER_POSITION"])

    def test_takeover_exclusive_retirement_of_stale_saved_preview(self):
        review, _ = self.position_review(extend=True)
        confirm = funding_bridge._confirm

        def cut(ctx, identity, digest):
            if funding_bridge._review(ctx, identity)["input"]["action"] == "transfer_position":
                raise OSError("interruption after transfer review, before attempt")
            return confirm(ctx, identity, digest)

        with patch.object(funding_bridge, "_confirm", side_effect=cut), self.assertRaisesRegex(OSError, "interruption"):
            self.confirm(review)
        transfer = cli.document(self.d.lane / "manual-contracts" / (review["id"] + ".transfer.json"))
        ctx = self.context()
        gate = funding_bridge._folder(ctx) / (transfer["review_id"] + ".attempt.json")
        self.assertFalse(gate.exists())
        self.bound["capital"]["source_balance"]["financial_revision"] += 1
        self.assertEqual(self.confirm(review), "POSITION_TRANSFER_NOT_SENT")
        self.assertEqual(funding_bridge._document(gate), dict(digest=transfer["digest"], not_sent=True))
        self.assertFalse(contract_funding._retire_transfer_preview(ctx, transfer))
        old = confirm(ctx, transfer["review_id"], transfer["digest"])
        self.assertEqual((old["stage"], old["message"]), ("REJECTED", "TRANSFER_NOT_SENT"))
        self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT"])
        self.assertFalse(any(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls))

    def test_takeover_torn_attempt_recovers_only_the_original_transfer(self):
        review, _ = self.position_review(extend=True)
        self.lost = "TRANSFER_POSITION"
        self.assertEqual(self.confirm(review), "FUNDING_PENDING")
        transfer = cli.document(self.d.lane / "manual-contracts" / (review["id"] + ".transfer.json"))
        gate = funding_bridge._folder(self.context()) / (transfer["review_id"] + ".attempt.json")
        gate.write_bytes(b'{"digest":')
        self.lookups.clear()
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.lookups, [self.sent[1]])
        self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT", "TRANSFER_POSITION"])
        self.assertEqual(sum(m["action"] == "CONFIRM_CONTRACT" for m in self.d.calls), 1)

    def test_takeover_existing_attempt_wins_preview_retirement_race(self):
        review, _ = self.position_review(extend=True)
        self.lost = "TRANSFER_POSITION"
        self.assertEqual(self.confirm(review), "FUNDING_PENDING")
        transfer = cli.document(self.d.lane / "manual-contracts" / (review["id"] + ".transfer.json"))
        self.assertFalse(contract_funding._retire_transfer_preview(self.context(), transfer))
        self.assertEqual(self.confirm(review), "CONTRACT_COMMITTED")
        self.assertEqual(self.lookups[-1], self.sent[1])
        self.assertEqual([row["action"] for row in self.sent], ["EXTEND_GRANT", "TRANSFER_POSITION"])

    def test_takeover_unchanged_receipt_revision(self):
        before = self.bound["capital"]["source_balance"]["financial_revision"]
        self.renewal_delta = 0
        self.takeover(expired=True)
        self.assertEqual(self.sent[-1]["financial_revision"], before)

    def test_takeover_uses_exact_advanced_receipt_revision(self):
        before = self.bound["capital"]["source_balance"]["financial_revision"]
        self.renewal_delta = 3
        self.takeover(expired=True)
        self.assertEqual(self.sent[-1]["financial_revision"], before + 3)

    def test_takeover_independent_change_after_authorization(self):
        # The balance is exactly one revision ahead, but AUTHORIZE did not move it.
        self.renewal_delta = 0
        def changed(ctx, plan):
            result = self.submit(ctx, plan)
            self.bound["capital"]["source_balance"]["financial_revision"] += 1
            return result
        with patch.object(funding_actions, "submit", side_effect=changed):
            self.takeover(expired=True, blocked=True)

    def test_takeover_rejects_unverified_authorization_effect(self):
        self.d.status = self.bound
        ctx = self.context()
        grant = self.bound["capital"]["grant"]
        impact = contract_funding._replacement_impact(cli, self.bound, ctx["owner"]["binding"], ctx["now_ms"])
        first = funding_bridge._preview(dict(ctx, takeover_impact=impact),
                                        dict(action="renew", expires_at_ms=str(grant["expires_at_ms"] + 1)))
        balance = self.bound["capital"]["source_balance"]
        before = balance["financial_revision"]
        allocation = dict(financial_revision=str(before))
        for old, new in ((before + 1, before + 1), (before, before - 1), (before, None),
                         (float(before), before), (before, float(before)), (before, True), (before, 2**63)):
            with self.subTest(old=old, new=new):
                effect = dict(financial_revision_before=old, financial_revision_after=new)
                reply = dict(status="DURABLE", receipt=dict(command_id=first["review_id"], effect=effect))
                with patch.object(funding_bridge, "_lookup", return_value=reply):
                    self.assertIsNone(contract_funding._renewal_revision(ctx, first, allocation))
        with patch.object(funding_bridge, "_lookup") as lookup:
            stale = dict(first, digest="0" * 64)
            self.assertIsNone(contract_funding._renewal_revision(ctx, stale, allocation))
            lookup.assert_not_called()

    def test_takeover_legacy_authorization_receipt(self):
        def legacy(ctx, review):
            effect = dict(remaining_principal="800", affected_allocations=[])
            return dict(status="DURABLE", receipt=dict(command_id=review["review_id"], effect=effect))
        with patch.object(funding_bridge, "_lookup", side_effect=legacy):
            self.takeover(expired=True, blocked=True)

    def test_takeover_unavailable_authorization_receipt(self):
        with patch.object(funding_bridge, "_lookup", side_effect=TimeoutError()):
            self.takeover(expired=True, blocked=True)

    def test_takeover_mismatched_authorization_receipt(self):
        before = self.bound["capital"]["source_balance"]["financial_revision"]
        with patch.object(funding_bridge, "_lookup", return_value=dict(
                status="DURABLE", receipt=dict(command_id="other", effect=dict(
                    financial_revision_before=before, financial_revision_after=before + 1)))):
            self.takeover(expired=True, blocked=True)

    def test_local_transfer_refusal_is_terminal(self):
        self.takeover(failure=(ValueError("FUNDING_ACTION_DENIED"), "POSITION_TRANSFER_NOT_SENT"))

    def test_takeover_renew(self):
        self.takeover(expired=True)

    def test_takeover_existing(self):
        self.takeover(existing=True)

    def test_takeover_reply_loss_after_legacy_renewal(self):
        self.lost = "TRANSFER_POSITION"
        lookup = funding_bridge._lookup
        observed = []

        def legacy_after_loss(ctx, review):
            request = review["plan"]["request"]
            if len(self.sent) == 2:
                observed.append(request["action"])
                if request["action"] == "AUTHORIZE":
                    return dict(status="DURABLE", receipt=dict(command_id=request["command_id"], effect={}))
            return lookup(ctx, review)

        with patch.object(funding_bridge, "_lookup", side_effect=legacy_after_loss):
            self.takeover(expired=True)
        self.assertEqual(observed, ["TRANSFER_POSITION"])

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
