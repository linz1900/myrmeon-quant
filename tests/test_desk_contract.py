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
        return dict(status="DURABLE", receipt=dict(command_id=command["command_id"]))

    def review(self, original=None):
        args = Namespace(start=True, personal_desktop=True, language="en",
                         begin_submission=lambda: self.submissions.append(True),
                         confirm=original and original["review_sha256"], reviewed_book=original and original["book"])
        return cli.additional_contract(args,self.lane,self.intent,dict(account_id="acct-sim",revision=1),self.expiry)

    def test_only_existing_funded_book_and_exact_existing_loss(self):
        with self.assertRaisesRegex(ValueError,"Funding"):
            self.review()
        self.assertEqual(self.calls, [dict(action="STATUS")])
        self.assertFalse(self.submissions)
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
