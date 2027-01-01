"""Private continuous desk stages, with synthetic native replies and no venue."""
from argparse import Namespace
from pathlib import Path
from tempfile import TemporaryDirectory
import time
import unittest
from unittest.mock import patch

if __package__:
    from . import test_desk_live as live
else:
    import test_desk_live as live

cli = live.cli


class DeskContract(unittest.TestCase):
    def setUp(self):
        self.lane = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.fixture = live.LiveDeskPlans()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.svc = self.fixture.svc
        self.svc.update(fee_bps=10, limits=dict(max_order_notional=cli.PERSONAL_UNBOUNDED,
            max_in_flight_notional=cli.PERSONAL_UNBOUNDED, max_open_orders=cli.PERSONAL_OPEN_UNBOUNDED,
            min_order_notional="5", max_position_notional="1000"))
        self.status = self.fixture.fixture.status
        self.expiry = time.time_ns()+180_000_000_000
        self.fixture.grant["expires_at_ms"] = self.expiry//1_000_000+100000
        self.request = dict(execution_scope=dict(venue="binance", product="SPOT", instrument="BTCUSDT"),
            manifest=dict(strategy_id="A", strategy_version="v1"), program=dict(rules=[]))
        self.intent = dict(kind="CONTINUOUS", strategy=self.request, max_order="25",
            expires_at="reviewed expiry", fee_upper_bps=10)
        self.calls = []
        self.submissions = []
        self.outcome = "DURABLE"
        for name in ("reader","supervisor","journal"):
            cli.write(self.lane/(name+".json"), {})
        cli.write(self.lane/"control.json", dict(principal="private-operator"))
        cli.write(self.lane/"service.json", self.svc)
        self.enterContext(patch.object(cli, "connection_plan", return_value=(dict(service=self.svc), self.request)))
        validation = dict(digests=dict(values=[dict(name=key, sha256=key[0]*64) for key in ("manifest","program")]))
        self.enterContext(patch.object(cli, "validated_live_request", return_value=(self.request, validation)))
        self.enterContext(patch.object(cli, "_desk_control", side_effect=self.control))

    def control(self, lane, message):
        self.assertEqual(lane, self.lane)
        self.calls.append(message)
        if message["action"]=="STATUS":
            return self.status
        command = message["command"]
        if message["action"]=="PREFLIGHT":
            return dict(status="PREFLIGHTED", command_id=command["command_id"],
                        command_digest=cli._desk_digest(command), review_sha256=f"{len(self.calls):064x}",
                        financial_revision=self.status["capital"]["source_balance"]["financial_revision"],
                        expires_at_ms=self.expiry//1_000_000-120000)
        if self.outcome=="UNKNOWN":
            raise OSError("dropped")
        if self.outcome=="BLOCKED":
            return dict(status="BLOCKED", reason="stale")
        receipt = dict(command_id=command["command_id"])
        contract = command["contract"]
        if "add_strategy_v1" in contract["definition"]:
            receipt.update(command_digest=cli._desk_digest(command), effect=dict(
                add_strategy_v1=contract["definition"]["add_strategy_v1"],
                grant_generation=command["grant_generation"], contract_id=contract["contract_id"]))
        return dict(status="DURABLE", receipt=receipt)

    def review(self, original=None):
        args = Namespace(start=True, personal_desktop=True, language="en",
                         begin_submission=lambda: self.submissions.append(True),
                         confirm=original and original["review_sha256"], reviewed_book=original and original["book"])
        return cli.additional_contract(args,self.lane,self.intent,dict(account_id="acct-sim",revision=1),self.expiry)

    def test_new_account_book_and_stale_confirmation(self):
        first = self.review()
        command = self.calls[-1]["command"]
        contract = command["contract"]
        self.assertIn("without prefunding", first["summary"])
        self.assertEqual(contract["definition"]["account_task_v1"], "trend")
        self.assertEqual(contract["definition"]["shared_quote_v1"], "ACCOUNT_FREE")
        self.assertEqual(self.review()["book"]["funding"]["allocation_id"], contract["allocation_id"])
        balance = self.status["capital"]["source_balance"]
        for row, change in ((balance, dict(financial_revision=10)), (balance, dict(funding_evidence_ready=False)),
                            (self.fixture.grant, dict(revoked=True)), (self.fixture.grant, dict(grant_generation=4))):
            with patch.dict(row, change), self.assertRaises(ValueError):
                self.review(first)
        self.assertFalse(self.submissions)
        self.assertEqual(self.review(first)["status"], "CONTRACT_COMMITTED")
        self.assertEqual(self.calls[-1]["command"], command)
        self.assertFalse(any(c["action"] == "CONFIRM_PRINCIPAL" for c in self.calls))

    def test_idle_during_review_keeps_original_book_and_challenge(self):
        book = self.fixture.fixture.book()
        capital = self.status["capital"]
        balance = capital["source_balance"]
        self.status["workers"] = [dict(strategy_id="B")]

        def preflight(lane, message):
            result = self.control(lane, message)
            if message["action"] == "PREFLIGHT":
                result.update(financial_revision=7, idle_from_revision=4)
            return result

        with patch.object(cli, "_desk_control", side_effect=preflight):
            review = self.review()
        proposal = self.calls[-1]["command"]
        original = review["book"]
        self.assertEqual(original["funding"]["financial_revision"], 4)
        self.assertEqual(original["preflight"]["financial_revision"], 7)
        self.assertEqual(original["funding"]["book_sha256"], cli._desk_digest(book))
        for current in (5, 9):
            book["financial_revision"] = balance["financial_revision"] = current
            with self.assertRaises(ValueError):  # No proof, including after writer replacement.
                self.review(review)
            if current == 5:
                with patch.dict(capital, idle_from_revision=4), self.assertRaises(ValueError):
                    self.review(review)  # A STATUS older than the challenge cannot confirm it.
        for invalid in (None, True, -1, 4.0, 5, 9):
            with patch.dict(capital, idle_from_revision=invalid), self.assertRaises(ValueError):
                self.review(review)
        capital["idle_from_revision"] = 4
        for row, change in ((book, dict(free_cash="699")), (book, dict(financial_revision=9.0)),
                            (balance, dict(reserved="1")), (balance, dict(free="9199")),
                            (original["preflight"], dict(review_sha256="1" * 64)),
                            (original["preflight"], dict(expires_at_ms=1)),
                            (self.intent, dict(max_order="26"))):
            with patch.dict(row, change), self.assertRaises(ValueError):
                self.review(review)
        self.assertFalse(self.submissions)
        self.assertEqual(self.review(review)["status"], "CONTRACT_COMMITTED")
        self.assertEqual([m["action"] for m in self.calls if m["action"] != "STATUS"],
                         ["PREFLIGHT", "CONFIRM_CONTRACT"])
        self.assertEqual(self.calls[-1], dict(action="CONFIRM_CONTRACT", command=proposal,
                                              review_sha256=original["preflight"]["review_sha256"]))
        self.assertEqual((book["financial_revision"], balance["financial_revision"]), (9, 9))

    def test_preflight_needs_proof_of_every_intervening_revision(self):
        def changed(lane, message):
            result = self.control(lane, message)
            if message["action"] == "PREFLIGHT":
                result.update(changes)
            return result

        for changes in (dict(financial_revision=6), dict(financial_revision=6, idle_from_revision=5),
                        dict(financial_revision=6, idle_from_revision=False), dict(financial_revision=3),
                        dict(financial_revision=4.0)):
            with patch.object(cli, "_desk_control", side_effect=changed), self.assertRaises(ValueError):
                self.review()
        self.assertFalse(self.submissions)

    def test_lost_confirmation_cannot_change_identity_on_idle_ticks(self):
        capital = self.status["capital"]
        capital["idle_from_revision"] = 2
        review = self.review()
        self.outcome = "UNKNOWN"
        with self.assertRaises(cli.BookSubmissionError):
            self.review(review)
        capital["source_balance"]["financial_revision"] += 2
        with self.assertRaisesRegex(ValueError, "Already attempted"):
            self.review()
        self.assertEqual(len(self.submissions), 1)
        self.assertEqual(sum(m["action"] == "PREFLIGHT" for m in self.calls), 1)

    def test_addition_lost_reply_observes_only_exact_original_command(self):
        self.fixture.grant["principal_source"]["strategies_by_task"]["trend"] = ["B"]
        review = self.review()
        self.outcome = "UNKNOWN"
        with self.assertRaises(cli.BookSubmissionError):
            self.review(review)
        command = self.calls[-1]["command"]
        with self.assertRaisesRegex(ValueError, "Already attempted"):
            self.review()
        self.assertEqual(len(self.submissions), 1)
        receipt = dict(command_id=command["command_id"], command_digest=cli._desk_digest(command),
                       effect=dict(add_strategy_v1=command["contract"]["definition"]["add_strategy_v1"],
                                   grant_generation=3, contract_id=review["book"]["contract"]))
        self.status.update(current_contracts=[review["book"]["contract"]],
                           receipts=[dict(status="DURABLE", receipt=receipt)])
        def observe():
            return cli.book_status(self.lane, self.svc, review["book"], review["review_sha256"])
        for row, changes in ((receipt, dict(command_digest="0" * 64)), (receipt, dict(effect={})),
                             (receipt["effect"], dict(contract_id="other")),
                             (receipt["effect"], dict(grant_generation=4)),
                             (receipt["effect"], dict(add_strategy_v1={}))):
            with patch.dict(row, changes), self.assertRaisesRegex(ValueError, "receipt differs"):
                observe()
        self.assertEqual(observe()["stages"]["activate"]["status"], "DURABLE")
        self.assertEqual(self.calls[-1]["desktop_commands"], [command])
        self.assertEqual(sum(m["action"] == "CONFIRM_CONTRACT" for m in self.calls), 1)

    def test_renew_account_book_without_changing_mode(self):
        book = self.fixture.fixture.book()
        book.update(account_task_v1="trend", managed_principal="0", principal="0", free_cash="0",
                    trading_limit="0", order_cash_capacity="2000")
        book["revolving"].update(account_free_v1=True, principal_loss="0", closed_contract_generation=1)
        self.status["capital"]["contracts"] = [dict(strategy_id="A", allocation_id=book["allocation_id"],
            grant_id="reviewed", grant_generation=3, generation=1, expires_at_ms=self.expiry//1_000_000,
            definition=dict(account_task_v1="trend", shared_quote_v1="ACCOUNT_FREE"))]
        renewal = self.review()
        self.assertEqual(renewal["book"]["generation"], 2)
        self.assertEqual(renewal["book"]["funding"]["account_task_v1"], "trend")
        for change in (dict(account_task_v1="wrong"), dict(managed_principal="1")):
            with patch.dict(book, change), self.assertRaises(ValueError):
                self.review(renewal)
        self.status["capital"]["idle_from_revision"] = 4
        self.status["capital"]["source_balance"]["financial_revision"] = book["financial_revision"] = 6
        self.assertEqual(self.review(renewal)["status"], "CONTRACT_COMMITTED")
        self.assertEqual(self.calls[-1]["command"]["contract"]["allocation_id"], "book-A")

    def test_legacy_shared_permission_persists_only_when_already_present(self):
        book = self.fixture.fixture.book()
        book["revolving"].update(closed_contract_generation=1)
        prior = dict(strategy_id="A", allocation_id=book["allocation_id"], grant_id="reviewed",
                     grant_generation=3, generation=1, expires_at_ms=self.expiry//1_000_000,
                     definition=dict(shared_quote_v1="ACCOUNT_FREE"))
        self.status["capital"]["contracts"] = [prior]
        renewal = self.review()
        definition = self.calls[-1]["command"]["contract"]["definition"]
        self.assertEqual(definition["shared_quote_v1"], "ACCOUNT_FREE")
        self.assertNotIn("account_task_v1", definition)
        with patch.dict(prior, definition={}):
            self.review()
            self.assertNotIn("shared_quote_v1", self.calls[-1]["command"]["contract"]["definition"])
            with self.assertRaises(ValueError):
                self.review(renewal)
        self.assertFalse(self.submissions)
        self.assertEqual(self.review(renewal)["status"], "CONTRACT_COMMITTED")

    def test_existing_funded_book_and_exact_existing_loss(self):
        self.fixture.fixture.book()
        second = self.review()
        self.assertTrue(second["desk_activation"])
        self.assertIn("Confirm before", second["summary"])
        self.assertIn("Free cash 700", second["summary"])
        self.assertIn("future available surplus", second["summary"])
        self.assertEqual(second["book"]["funding"]["allocation_id"],"book-A")
        preflight = self.calls[-1]
        self.assertEqual(self.review(second)["status"],"CONTRACT_COMMITTED")
        confirmation = self.calls[-1]
        self.assertEqual(confirmation["action"],"CONFIRM_CONTRACT")
        self.assertEqual(confirmation["command"],preflight["command"])
        self.assertEqual(confirmation["review_sha256"],second["book"]["preflight"]["review_sha256"])
        self.assertEqual(confirmation["command"]["contract"]["definition"]["desk_limits_v2"], dict(max_order="25"))
        self.assertEqual(len(self.submissions),1)

    def test_profit_renewal_requires_reviewed_limit_and_closed_generation(self):
        book = self.fixture.fixture.book()
        book.update(managed_principal="800", free_cash="850", trading_limit="850",
                    cash_within_book_limit="850", surplus="50", net_realized_profit="50")
        book["revolving"]["principal_loss"] = "0"
        prior = dict(strategy_id="A", allocation_id=book["allocation_id"], grant_id="reviewed", grant_generation=3,
                     definition={},
                     generation=2, expires_at_ms=self.expiry // 1_000_000)
        self.status["capital"]["contracts"] = [prior]
        for generation in (1, True, 3):
            with patch.dict(book["revolving"], closed_contract_generation=generation), self.assertRaises(ValueError):
                self.review()
        # After clock rollback the signed predecessor has a future date but is durably closed.
        book["revolving"]["closed_contract_generation"] = 2
        for bad in (dict(grant_id="other"),dict(grant_generation=True),dict(grant_generation=4)):
            with patch.dict(prior, bad), self.assertRaises(ValueError):
                self.review()
        # Funding renewal retired the former authority, despite a later contract deadline.
        self.fixture.grant["grant_generation"] = 4
        default = self.review()
        self.assertEqual(default["book"]["grant"], 4)
        self.assertEqual(default["book"]["generation"], 3)
        self.assertIn("Surplus 50", default["summary"])
        self.intent["max_order"] = "820"
        revised = self.review()
        self.assertIn("Order cap 820", revised["summary"])
        self.assertNotEqual(default["book"]["activation_sha256"], revised["book"]["activation_sha256"])
        with self.assertRaises(ValueError):
            self.review(default)
        self.assertFalse(self.submissions)
        self.assertEqual(self.review(revised)["status"], "CONTRACT_COMMITTED")
        self.assertEqual(self.calls[-1]["command"]["contract"]["definition"]["desk_limits_v2"], dict(max_order="820"))
        self.assertFalse(any(c["action"] == "CONFIRM_PRINCIPAL" for c in self.calls))

    def test_no_obsolete_authority_or_profit_fields_and_surplus_only_book(self):
        book = self.fixture.fixture.book()
        for key in ("capital", "opening_budget", "reinvest_bps"):
            with patch.dict(self.intent, {key:"800"}), self.subTest(field=key), self.assertRaises(ValueError):
                self.review()
        self.assertFalse(self.calls)
        book.update(managed_principal="0", principal="0", free_cash="50", trading_limit="50",
                    cash_within_book_limit="50", surplus="50")
        book["revolving"]["principal_loss"] = "0"
        self.assertTrue(self.review()["desk_activation"])
        with patch.dict(self.status["capital"], grant_expired=True), self.assertRaises(ValueError):
            self.review()

    def test_definite_refusal_requires_fresh_review_unknown_never_retries(self):
        self.fixture.fixture.book()
        original = self.review()
        superseding = self.review()
        self.outcome = "BLOCKED"
        with self.assertRaises(cli.BookSubmissionError):
            self.review(original)
        with self.assertRaises(ValueError):
            self.review(superseding)
        repaired = self.review()
        self.assertEqual(repaired["book"]["attempt"], 1)
        self.assertEqual(repaired["book"]["contract"], original["book"]["contract"])
        self.outcome = "UNKNOWN"
        with self.assertRaises(cli.BookSubmissionError):
            self.review(repaired)
        with self.assertRaises(ValueError):
            self.review()
        self.assertEqual(len(self.submissions),2)

    def test_crossed_and_stale_review_never_dispatches(self):
        book = self.fixture.fixture.book()
        original = self.review()
        for row, key, value in [(self.intent, "max_order", "26"),(self.intent, "capital", "700"),
                (self.status, "workers",[dict(strategy_id="A")]), (book, "task_id","different"),
                (book,"deployed_capital","1"), (book,"instrument","ETHUSDT"),
                (self.fixture.grant,"revoked",True),(self.fixture.grant,"grant_generation",4)]:
            with patch.dict(row, {key:value}), self.assertRaises(ValueError):
                self.review(original)
        self.assertFalse(self.submissions)
        self.assertFalse(any(c["action"].startswith("CONFIRM") for c in self.calls))

    def test_missing_grant_does_not_bootstrap(self):
        self.status = self.fixture.unbound
        with self.assertRaisesRegex(ValueError,"Funding"):
            self.review()
        self.assertEqual(self.calls,[dict(action="STATUS")])
