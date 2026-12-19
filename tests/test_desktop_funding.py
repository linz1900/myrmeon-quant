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


class FundingReviewTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.lane = Path(tmp.name)
        cli.write(self.lane / "control.json", dict(mode="LIVE", principal="private-operator"))
        scope = dict(venue="binance", product="SPOT", instrument="ETHUSDT")
        self.svc = dict(domain=dict(scope, account="fixture"), timeline="fixture",
                        venue=dict(credential_revision=1), mode="LIVE", base="ETH", quote="USDT",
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
                     max_reinvest_bps=3000,
                     task_limits=dict(desktop=dict(max_principal="2000", allow_additional_principal=False)))
        self.state = dict(grant=grant, projection="DURABLE", remaining_principal="3000",
                          task_committed={}, contracts=[], allocations=[])
        self.intent["capital"] = "800"
        return grant

    def test_static_owner_must_be_unambiguous_before_additional_review(self):
        grant = dict(authorization_ref="operator-a", strategy_id="single-order",
                     single_execution=dict(id="original"))
        self.svc["execution_risk"] = dict(manual_operator="operator-a", account_watch=True)
        self.svc["execution_authorizations"] = [grant]
        self.assertTrue(cli.is_ticket_owner(self.svc))
        for grants in (None, [], [None], [{}], [grant, grant], [dict(grant, authorization_ref="operator-b")]):
            self.svc["execution_authorizations"] = grants
            self.assertFalse(cli.is_ticket_owner(self.svc))
            (self.lane / "service.json").unlink(missing_ok=True)
            cli.write(self.lane / "service.json", self.svc)
            with self.assertRaisesRegex(ValueError, "original execution grant|operator binding"):
                cli.additional_contract(None, self.lane, self.intent, {}, self.expires)
        self.assertFalse(self.writes)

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
        self.assertEqual(grant["max_reinvest_bps"], 0)

    def test_existing_is_reused_with_no_new_approval(self):
        self.existing()
        preview = self.book()
        self.assertEqual(preview["funding"]["max_reinvest_bps"], 3000)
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
        grant["max_reinvest_bps"] = 0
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


if __name__ == "__main__":
    unittest.main()
