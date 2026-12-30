"""Read the actual desktop command at the native boundary, never dispatch it."""
from hashlib import sha256
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release/runtime"))
import Myrmeon as cli


class Captured(Exception):
    pass


class HistoricalContractTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        cli.write(self.folder / "old.review.json", dict(book=dict(activation_sha256="a"*64)))
        cli.write(self.folder / "old.json", dict(kind="SINGLE_EXECUTION"))

    def test_unavailable_live_receipt_never_replaces_history_with_current_strategy(self):
        for failure in (OSError("offline"), ValueError("Original command receipts unavailable")):
            calls = []
            class Bridge:
                def manage(self, request):
                    calls.append(request)
                    if request["operation"] == "BOOK_STATUS":
                        raise failure
                    if request.get("section") == "decisions":
                        raise OSError("offline")
                    return dict(data=[dict(state="FILLED", filled_qty="0.02", internal="hidden")], next_offset=None)
            result = cli.read_contract_receipt(Bridge(), self.folder, "old")
            self.assertEqual([c["operation"] for c in calls], ["BOOK_STATUS", "HISTORY", "HISTORY"])
            self.assertTrue(all(c["id"] == "old" for c in calls))
            self.assertEqual(result["orders"], [dict(state="FILLED", filled_qty="0.02")])
            self.assertEqual(result["book_status"], dict(status="UNKNOWN"))
            self.assertEqual(result["orders_state"], "UNKNOWN")
            self.assertIsNone(result["restored"])
            self.assertEqual(result["decision"], "UNKNOWN")

    def test_live_status_preserves_missing_empty_and_truncated_counts(self):
        cli.write(self.folder / "current.review.json", {})
        class Bridge:
            def manage(self, request):
                if request["operation"] != "STATUS":
                    raise AssertionError(request)
                return dict(status, id="current", continuous=True, order_scope="ACTIVE_AND_SELECTED")
        for orders, total in ((None, None), ([], 0), ([dict(id="a", filled="0.5", internal="private",
                writer_started=True, handed_off=False, liability="PARTIAL_AND_RESERVED")], 65)):
            metrics = None if total is None else dict(orders=total, unknown_orders=int(total == 65))
            status = dict(orders=orders, restored=orders is not None, execution_metrics=metrics, truncated=total==65)
            result = cli.read_contract_receipt(Bridge(), self.folder, "current")
            self.assertEqual(result["execution_metrics"], metrics)
            self.assertEqual(result["order_scope"], "ACTIVE_AND_SELECTED")
            if total != 65:
                self.assertEqual(result["orders"], orders)
            else:
                self.assertTrue(result["truncated"])
                self.assertEqual(result["orders"], [dict(id="a", filled_qty="0.5", writer_started=True,
                    handed_off=False, liability="PARTIAL_AND_RESERVED")])

    def test_journal_fallback_preserves_totals_but_never_claims_a_current_read(self):
        evidence = dict(source="journal", contract_id="old", order_scope="LIVE_CONTRACT",
                        durable_prefix=109, durable_digest="a"*64, execution_metrics=dict(orders=26, unknown_orders=1))
        class Bridge:
            def manage(self, request):
                if request.get("section") != "orders":
                    raise OSError("offline")
                return dict(evidence, data=[dict(state="ACKED", filled_qty="0", reserved_cash="100.1",
                            cancel_state="CANCEL_HISTORY_UNVERIFIED", cancelable=True)], next_offset=25)
        result = cli.read_contract_receipt(Bridge(), self.folder, "old")
        self.assertEqual({key:result[key] for key in evidence}, evidence)
        self.assertEqual(result["orders_state"], "UNKNOWN")
        self.assertIsNone(result["restored"])
        self.assertTrue(result["truncated"])
        self.assertEqual(result["orders"], [dict(state="ACKED", filled_qty="0", reserved_cash="100.1",
                                                cancel_state="CANCEL_HISTORY_UNVERIFIED")])

    def test_unverifiable_history_is_not_a_fallback_identity(self):
        class Bridge:
            def manage(self, request):
                if request["operation"] == "BOOK_STATUS":
                    raise OSError("offline")
                raise ValueError("History binding mismatch")
        with self.assertRaisesRegex(ValueError, "History binding mismatch"):
            cli.read_contract_receipt(Bridge(), self.folder, "old")


class FundingReviewTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.lane = Path(tmp.name)
        cli.write(self.lane / "control.json", dict(mode="LIVE_CONTROLLED", principal="private-operator"))
        scope = dict(venue="binance", product="SPOT", instrument="ETHUSDT")
        self.svc = dict(domain=dict(scope, account="fixture"), timeline="fixture",
                        venue=dict(credential_revision=1), mode="LIVE_CONTROLLED", account_schema="myrmeon-account/2", base="ETH", quote="USDT",
                        execution_authorizations=[], limits={}, capital=dict(cap=cli.PERSONAL_UNBOUNDED))
        self.intent = dict(kind="CONTINUOUS", capital="3000", expires_at="2099-01-01T00:00:00Z")
        self.request = dict(execution_scope=scope, manifest=dict(strategy_id="A"), program={})
        self.expires = cli.authorization_expiry_ns(self.intent["expires_at"])
        self.state = None
        self.writes = []
        self.enterContext(patch.object(cli, "native", self.intercept))
        self.enterContext(patch.object(cli, "validated_live_request", return_value=(
            self.request, dict(digests=dict(values=[dict(name=k, sha256="0"*64)
                                                   for k in ("manifest", "program")])))))

    def intercept(self, name, *args, request=None, **kwargs):
        self.assertEqual(name, "myrmeon-control")
        if args == ("capital", "grant"):
            self.writes.append(request)
            raise Captured
        row = cli.document(Path(args[-1]))
        if row["action"] == "STATUS":
            return dict(status="UNBOUND") if self.state is None else dict(status="OK", capital=self.state)
        self.writes.append(row)
        raise Captured

    def book(self, preview=False):
        return cli.personal_book(self.lane, self.svc, self.intent, self.request,
                                 self.expires, "e"*64, submit=preview)

    def existing(self):
        grant = dict(grant_id="desk-"+sha256(b"fixture").hexdigest()[:24],
                     grant_generation=7, revoked=False, instruments=["ETHUSDT"],
                     principal_limit="3000", expires_at_ms=self.expires//1_000_000,
                     task_limits=dict(desktop=dict(max_principal="2000", allow_additional_principal=False)))
        self.state = dict(grant=grant, projection="DURABLE", remaining_principal="3000",
                          task_committed={}, contracts=[], allocations=[])
        self.intent["capital"] = "800"
        return grant

    def test_legacy_activation_cannot_consume_a_revolving_grant_even_under_the_same_id(self):
        grant = self.existing()
        grant["principal_source"] = dict(book="desk-tickets", rule="REVOLVING")
        for identity in (grant["grant_id"], "another"):
            grant["grant_id"] = identity
            with self.assertRaisesRegex(ValueError, "desk grant"):
                cli.desktop_funding_plan(self.svc, self.intent, "A", self.state)
            with self.assertRaisesRegex(ValueError, "desk grant"):
                self.book()
            self.assertFalse(self.writes)

    def test_personal_account_never_uses_static_grants_for_strategy_funding(self):
        self.svc.update(account_policy=dict(schema="personal-policy/1"), execution_risk=dict(manual_operator="private-operator", account_watch=True),
                        allocations=[dict(strategy="desk-tickets", asset="USDT", amount="10000")])
        account = dict(account_id="fixture", revision=1)
        static = dict(authorization_ref="operator-a", strategy_id="single-order",
                      single_execution=dict(id="original"))
        path = self.lane / "service.json"
        for grants in ([], [static], [None, static]):
            path.unlink(missing_ok=True)
            cli.write(path, dict(self.svc, execution_authorizations=grants))
            with self.subTest(grants=grants), patch.object(cli, "static_operator_grant") as lookup, \
                    patch.object(cli, "local_live_confirm") as approval, patch.object(cli, "write") as write, \
                    patch.object(cli, "native") as native:
                with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED" if grants else "Desktop continuous contract required"):
                    cli.additional_contract(None, self.lane, self.intent, account, self.expires)
                lookup.assert_not_called()
                approval.assert_not_called()
                write.assert_not_called()
                native.assert_not_called()

    def test_static_owner_must_be_unambiguous_before_additional_review(self):
        self.svc["domain"]["product"] = "PERP"
        grant = dict(authorization_ref="operator-a", strategy_id="A")
        self.svc["execution_risk"] = dict(manual_operator="operator-a", account_watch=True)
        self.svc["execution_authorizations"] = [grant]
        self.assertEqual(cli.static_operator_grant(self.svc), grant)
        for grants in (None, [], [None], [{}], [grant, grant], [dict(grant, authorization_ref="operator-b")]):
            self.svc["execution_authorizations"] = grants
            with self.assertRaises(ValueError):
                cli.static_operator_grant(self.svc)
            (self.lane / "service.json").unlink(missing_ok=True)
            cli.write(self.lane / "service.json", self.svc)
            with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED" if grants is None or grants == [None] else "original execution grant|operator binding"):
                cli.additional_contract(None, self.lane, self.intent, {}, self.expires)
        self.assertFalse(self.writes)

    def test_static_ticket_cannot_be_used_for_review_or_funding(self):
        grant = dict(authorization_ref="operator-a", strategy_id="single-order",
                     single_execution=dict(id="once", principal="private-operator"))
        self.svc.update(execution_risk=dict(manual_operator="operator-a", account_watch=True),
                        execution_authorizations=[grant])
        cli.write(self.lane / "service.json", self.svc)
        with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
            cli.static_operator_grant(self.svc)
        with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
            cli.additional_contract(None, self.lane, self.intent, {}, self.expires)
        self.assertEqual(self.writes, [])

    def test_static_cash_live_cannot_enroll_another_strategy(self):
        self.svc["mode"] = "LIVE"
        with self.assertRaisesRegex(ValueError, "Funding"):
            self.book()
        self.assertEqual(self.writes, [])

    def test_first_grant_is_finite_and_bound_to_review(self):
        preview = self.book()
        self.assertEqual(self.writes, [])
        with self.assertRaises(Captured):
            self.book(preview)
        batch, = self.writes
        self.assertEqual(batch["asset_limits"], {"USDT": "3000"})
        grant = batch["lanes"][0]["request"]
        self.assertEqual(grant["principal_limit"], "3000")
        self.assertEqual(grant["task_limits"]["desktop"], preview["funding"]["task"])
        self.assertEqual(grant["task_limits"]["desktop"], dict(max_principal="3000", allow_additional_principal=False))
        self.assertNotIn("max_reinvest_bps", grant)

    def test_existing_is_reused_with_no_new_approval(self):
        self.existing()
        preview = self.book()
        self.assertNotIn("reinvest_bps", preview["funding"])
        self.assertEqual(preview["funding"]["task"]["max_principal"], "2000")
        with self.assertRaises(Captured):
            self.book(preview)
        draw, = self.writes
        self.assertEqual((draw["action"], draw["amount"], draw["grant_generation"]), ("ALLOCATE", "800", 7))
        self.assertFalse(draw["allow_additional_principal"])

    def test_expiry_revocation_and_changed_terms_never_issue_writes(self):
        self.svc["capital"]["cap"] = "5000"
        grant = self.existing()
        preview = self.book()
        grant["principal_limit"] = "2500"
        with self.assertRaises(ValueError):
            self.book(preview)
        for changes in (dict(expires_at_ms=1), dict(revoked=True), dict(task_limits={})):
            self.existing().update(changes)
            with self.assertRaises(ValueError):
                self.book()
        self.assertFalse(self.writes)

    def test_bad_amounts_or_prior_task_use_are_denied(self):
        for amount in (cli.PERSONAL_UNBOUNDED, "0", "1.000000001", "-3", "1e3", None):
            self.intent["capital"] = amount
            with self.assertRaises(ValueError):
                self.book()
        self.existing()
        self.state["task_committed"]["desktop"] = "1"
        with self.assertRaises(ValueError):
            self.book()
        self.existing()
        self.intent["capital"] = "2000.00000001"
        with self.assertRaises(ValueError):
            self.book()
        self.assertFalse(self.writes)


    def test_first_grant_and_activation_keep_distinct_command_receipts(self):
        preview = self.book()
        def dispatch(name, *args, request=None, **kwargs):
            if request:
                self.assertEqual(args, ("capital","grant"))
                command = request["lanes"][0]["request"]
                return dict(status="OK",members=[dict(reply=dict(status="DURABLE",
                            receipt=dict(command_id=command["command_id"])))])
            row = cli.document(Path(args[-1]))
            if row["action"]=="STATUS":
                return dict(status="UNBOUND")
            if row["action"]=="PREFLIGHT":
                self.writes.append(row["command"])
                return dict(status="PREFLIGHTED",command_id=row["command"]["command_id"],
                            expires_at_ms=self.expires//1_000_000)
            self.writes.append(row)
            return dict(status="DURABLE",receipt=dict(command_id=row["command_id"]))
        with patch.object(cli,"native",dispatch):
            result = self.book(preview)
        ref = preview["contract"]
        self.assertEqual(result["status"],"CONTRACT_COMMITTED")
        self.assertEqual(self.writes[-2],self.writes[-1])
        folder = self.lane/("flow-"+ref)
        for stage,prefix in (("grant","grant-"),("allocate","alloc-"),("activate","")):
            reply = cli.document(folder/(stage+"-reply.json"))
            self.assertEqual(reply["receipt"]["command_id"],prefix+ref)

    def staged(self, fail):
        self.existing()
        preview = self.book()
        durable = []
        def dispatch(name, *args, **kwargs):
            row = cli.document(Path(args[-1]))
            action = row["action"]
            if action == "STATUS":
                if "desktop_commands" not in row:
                    return dict(status="OK", capital=self.state)
                self.assertEqual([r["command_id"] for r in row["desktop_commands"]],
                                 [r["receipt"]["command_id"] for r in durable])
                return dict(status="OK", receipts=durable, current_contracts=[preview["contract"]],
                            workers=[dict(strategy_id="A",worker_ready=False,error="FAILED")])
            self.writes.append(action)
            if action == "PREFLIGHT":
                if fail == action:
                    return dict(status="BLOCKED",reason="REFUSED")
                return dict(status="PREFLIGHTED",command_id=row["command"]["command_id"],
                            expires_at_ms=self.expires//1_000_000)
            durable.append(dict(status="DURABLE",receipt=dict(command_id=row["command_id"])))
            if fail == action:
                raise cli.subprocess.TimeoutExpired("synthetic",1)
            return durable[-1]
        self.enterContext(patch.object(cli,"native",dispatch))
        with self.assertRaisesRegex(ValueError,"Allocated|unconfirmed"):
            self.book(preview)
        with self.assertRaisesRegex(ValueError,"Already attempted"):
            self.book(preview)
        folder = self.lane/("flow-"+preview["contract"])
        digest = cli.document(folder/"review.json")["review"]
        with self.assertRaises(ValueError):
            cli.book_status(self.lane,self.svc,preview,"0"*64)
        result = cli.book_status(self.lane,self.svc,preview,digest)
        self.assertEqual(result, cli.book_status(self.lane,self.svc,preview,digest))
        self.assertEqual(result["stages"]["allocate"]["status"],"DURABLE")
        return result

    def test_declined_preflight_retains_allocation(self):
        result = self.staged("PREFLIGHT")
        self.assertEqual(result["stages"]["preflight"]["status"],"BLOCKED")
        self.assertEqual(result["stages"]["activate"]["status"],"NOT_SUBMITTED")
        self.assertEqual(self.writes,["ALLOCATE","PREFLIGHT"])

    def test_lost_activation_reply_never_restarts_worker(self):
        result = self.staged("ACTIVATE_CONTRACT")
        self.assertEqual(result["stages"]["activate"]["status"],"DURABLE")
        self.assertFalse(result["worker"]["worker_ready"])
        self.assertEqual(self.writes,["ALLOCATE","PREFLIGHT","ACTIVATE_CONTRACT"])

    def test_lost_allocation_reply_never_repeats_draw(self):
        result = self.staged("ALLOCATE")
        self.assertEqual(result["stages"]["preflight"]["status"],"NOT_SUBMITTED")
        self.assertEqual(self.writes,["ALLOCATE"])


if __name__ == "__main__":
    unittest.main()
