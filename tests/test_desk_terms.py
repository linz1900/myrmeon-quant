"""Pure controlled-spot authorization and renewal. No account I/O or dispatch."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"release/runtime"))
import Myrmeon as cli


class DeskTerms(unittest.TestCase):
    def setUp(self):
        self.svc = dict(mode="LIVE_CONTROLLED", base="BTC", quote="USDT",
            domain=dict(venue="binance", product="SPOT", account="acct-sim", instrument="BTCUSDT"),
            venue=dict(credential_ref="acct-sim", credential_revision=2,
                       adapter="BINANCE_NATIVE_LOOPBACK", addr="127.0.0.1:18443"),
            capital_fixture_authority_dir=str(Path(__file__).resolve().parent), recovery={"pg":{}},
            account_policy=dict(schema="personal-policy/1"), execution_risk=dict(manual_operator="private-operator",account_watch=True),
            allocations=[dict(strategy="desk-tickets", asset="USDT", amount="10000")],
            execution_authorizations=[], capital=dict(cap=cli.PERSONAL_UNBOUNDED))
        self.terms = dict(grant_id="reviewed", principal_limit="3000", instruments=["BTCUSDT"],
            tasks={
                "trend": dict(max_principal="2000", allow_rotation=True, allow_additional_principal=False,
                              strategies=["B", "A"]),
                "hedge": dict(max_principal="500", allow_rotation=False, allow_additional_principal=True,
                              max_cumulative_notional="700", strategies=["C"])})
        self.empty = dict(type="CAPITAL_RESULT", status="UNBOUND")

    def first(self, **terms):
        return cli.desk_authorization_plan(self.svc, self.empty, command_id="approve", now_ms=1000,
                                           expires_at_ms=2000, terms=dict(self.terms, **terms))

    def status(self):
        plan = self.first()
        grant = plan["request"]
        del grant["action"], grant["command_id"]
        grant.update(principal="private-operator", credential_binding=plan["service_sha256"], revoked=False)
        return dict(type="CAPITAL_RESULT", status="OK", capital=dict(projection="DURABLE", grant=grant, grant_expired=False,
            allocated_principal="800", task_committed={"trend": "800"}, remaining_principal="2200",
            task_remaining={"trend": "1200", "hedge": "500"}, allocations=[dict(principal_loss="100")]))

    def renew(self, status, expiry=5000, **kwargs):
        return cli.desk_authorization_plan(self.svc, status, command_id="renew", now_ms=2500,
                                           expires_at_ms=expiry, **kwargs)

    def test_exact_command(self):
        result = self.first()
        self.assertEqual(result["operation"], "AUTHORIZE")
        self.assertEqual(result["principal"], "private-operator")
        self.assertEqual(result["credential_revision"], 2)
        self.assertEqual(result["request"], dict(action="AUTHORIZE", grant_id="reviewed", grant_generation=1,
            command_id="approve", principal_limit="3000", expires_at_ms=2000,
            instruments=["BTCUSDT"], task_limits={
                "trend": dict(max_principal="2000", allow_additional_principal=False),
                "hedge": dict(max_principal="500", allow_additional_principal=True, max_cumulative_notional="700")},
            principal_source=dict(schema="myrmeon-desk-principal/1", book="desk-tickets", rule="REVOLVING",
                account="acct-sim", venue="binance", product="SPOT", mode="LIVE_CONTROLLED",
                settlement_asset="USDT", strategies_by_task={"trend": ["A","B"], "hedge": ["C"]},
                rotation_tasks=["trend"])))
        self.assertEqual(self.terms["tasks"]["trend"]["strategies"], ["B", "A"])

    def test_expired_grant_extends_without_funding_or_reset(self):
        status = self.status()
        original = deepcopy(status)
        plan = self.renew(status)
        self.assertEqual(plan["operation"], "RENEW")
        self.assertEqual(plan["request"], dict(self.first()["request"], command_id="renew",
                                               grant_generation=2, expires_at_ms=5000))
        self.assertEqual(status, original)
        plan["request"]["task_limits"]["trend"]["max_principal"] = "4000"
        self.assertEqual(status, original)
        with self.assertRaises(ValueError):
            self.renew(status, terms=self.terms)
        self.svc["capital"]["cap"] = "5000"
        with self.assertRaises(ValueError):
            self.renew(status)

    def test_review_is_bound_to_scope(self):
        original = self.first()["review_sha256"]
        self.assertNotEqual(original, self.first(principal_limit="2999")["review_sha256"])
        self.terms["tasks"]["trend"]["strategies"].reverse()
        self.assertEqual(original, self.first()["review_sha256"])
        self.terms["tasks"]["trend"]["allow_rotation"] = False
        self.assertNotEqual(original, self.first()["review_sha256"])
        self.terms["tasks"]["trend"]["allow_rotation"] = True
        self.svc["venue"]["credential_revision"] += 1
        self.assertNotEqual(original, self.first()["review_sha256"])

    def test_review_matches_native_service_and_canonical_plan(self):
        self.svc["recovery"]["account_witness"] = "path/\u8d26\u6237.json"
        plan = self.first()
        def digest(obj):
            raw = json.dumps(obj, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
            return sha256(raw.encode("utf8")).hexdigest()
        self.assertEqual(plan["service_sha256"], digest(self.svc))
        self.assertEqual(plan.pop("review_sha256"), digest(plan))
        status = self.status()
        self.svc["recovery"]["account_witness"] = "other.json"
        self.assertNotEqual(self.first()["service_sha256"], plan["service_sha256"])
        with self.assertRaises(ValueError):
            self.renew(status)

    def test_active_renewal_preserves_limits_and_accepts_any_future_term(self):
        status = self.status()
        grant = status["capital"]["grant"]
        grant.update(grant_generation=5, expires_at_ms=4000)
        grant["task_limits"]["hedge"]["max_cumulative_notional"] = "0"
        for expiry in (2500, True, 2**63):
            with self.assertRaises(ValueError):
                self.renew(status, expiry)
        for end in (3000,4000):
            self.assertEqual(self.renew(status, end)["request"]["grant_generation"], 6)
        plan = self.renew(status)
        self.assertEqual(plan["request"]["grant_generation"], 6)
        self.assertEqual(plan["request"]["task_limits"], grant["task_limits"])

    def test_renewal_can_adjust_one_shared_budget_without_moving_cash(self):
        task = dict(self.terms["tasks"]["trend"])
        del task["max_principal"]
        self.terms["tasks"] = {"trend": task}
        status = self.status()
        cap = status["capital"]
        cap["grant_expired"] = False
        before = deepcopy(cap["grant"])
        self.assertEqual(before["task_limits"]["trend"]["max_principal"], "3000")

        def review(limit="4500.0000", expiry=2000):
            return cli.desk_authorization_plan(self.svc, status, command_id="review-budget", now_ms=1500,
                                               expires_at_ms=expiry, limit=limit)

        plan = review()
        self.assertEqual(plan["operation"], "RENEW")
        self.assertEqual(cap["grant"], before)
        after = dict(self.first()["request"], grant_generation=2, command_id="review-budget", principal_limit="4500")
        after["task_limits"]["trend"]["max_principal"] = "4500"
        self.assertEqual(plan["request"], after)
        self.assertNotEqual(review(limit="4501")["review_sha256"], plan["review_sha256"])
        for amount,expiry in [("800",2000), ("1000",3000), ("3000",3000), ("4500",3000)]:
            next_grant = review(amount,expiry)["request"]
            self.assertEqual(next_grant["principal_limit"], amount)
            self.assertEqual(next_grant["task_limits"]["trend"]["max_principal"], amount)
            self.assertEqual(next_grant["expires_at_ms"], expiry)
            self.assertEqual(next_grant["principal_source"], before["principal_source"])
        for amount in ("0", "799.99999999", cli.PERSONAL_UNBOUNDED, True):
            with self.assertRaises(ValueError):
                review(amount)
        self.assertEqual(review(expiry=1999)["request"]["expires_at_ms"],1999)
        cap["grant_expired"] = True
        with self.assertRaises(ValueError):
            review(expiry=1999)
        with self.assertRaises(ValueError):
            review()
        self.assertEqual(review("900",2001)["request"]["principal_limit"],"900")
        cap["grant_expired"] = False
        cap["grant"]["task_limits"]["trend"]["max_principal"] = "2999"
        held = review("4000")["request"]
        self.assertEqual(held["task_limits"]["trend"]["max_principal"], "2999")
        with self.assertRaises(ValueError):
            review("2900")  # Original independent task limit exceeds the new total.

    def test_adjust_each_task_only_by_an_explicit_review(self):
        status = self.status()
        before = deepcopy(status)
        rules = status["capital"]["grant"]["task_limits"]
        self.assertEqual(self.renew(status, limit="4000")["request"]["task_limits"], rules)
        approved = dict(trend="800", hedge="900")
        request = self.renew(status, limit="1500", task_limits=approved)["request"]
        self.assertEqual(status, before)
        for task, rule in rules.items():
            self.assertEqual(request["task_limits"][task], dict(rule, max_principal=approved[task]))
        for changes in (dict(trend="799",hedge="500"),dict(trend="900"),dict(approved,new="300"),
                        dict(approved,hedge="0"),dict(approved,hedge="1501"),dict(approved,hedge={"max_principal":"900"})):
            with self.assertRaises(ValueError):
                self.renew(status,limit="1500", task_limits=changes)

    def test_bad_amounts_and_scope(self):
        for value in ("0", "1.000000001", "-1", "1e4", None, 1, True, cli.PERSONAL_UNBOUNDED, "9"*19):
            with self.subTest(amount=value), self.assertRaises(ValueError):
                self.first(principal_limit=value)
        for changes in (dict(reinvest_bps=0), dict(max_reinvest_bps=0),
                        dict(instruments=[]), dict(instruments=["BTCUSDT"]*2), dict(instruments=["ETHUSDT"]),
                        dict(tasks={}), dict(grant_generation=2), dict(amount="800"), dict(principal="agent")):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.first(**changes)
        for changes in (dict(max_principal="3001"), dict(allow_rotation=1), dict(allow_additional_principal=None),
                        dict(strategies=[]), dict(strategies=["C"]), dict(strategies=["desk-tickets"]),
                        dict(strategies=["A","A"]), dict(max_cumulative_notional=cli.PERSONAL_UNBOUNDED)):
            tasks = deepcopy(self.terms["tasks"])
            tasks["trend"].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.first(tasks=tasks)
        self.svc["capital"]["cap"] = "2999"
        with self.assertRaises(ValueError):
            self.first()

    def test_missing_foreign_or_revoked_status(self):
        for status in ({}, dict(status="BLOCKED"), dict(status="OK", capital=dict(projection="DURABLE")),
                       dict(status="OK", capital=dict(projection="AWAITING_JOURNAL", grant=self.status()["capital"]["grant"]))):
            with self.assertRaises(ValueError):
                self.renew(status)
        for changes in (dict(revoked=True), dict(grant_generation=2**63-1), dict(credential_binding="0"*64),
                        dict(principal="agent"), dict(principal_source=None), dict(account_liability="FULL_USD_M_WALLET")):
            status = self.status()
            status["capital"]["grant"].update(changes)
            with self.assertRaises(ValueError):
                self.renew(status)
        for key, value in (("account","other"), ("settlement_asset","BTC"), ("mode","LIVE"),
                           ("product","PERP"), ("book","UNALLOCATED"), ("rotation_tasks",["unknown"])):
            status = self.status()
            status["capital"]["grant"]["principal_source"][key] = value
            with self.assertRaises(ValueError):
                self.renew(status)
        with self.assertRaises(ValueError):
            self.renew(self.status(), expiry=2000)

    def test_one_original_renewal_is_evidence_only(self):
        from argparse import Namespace
        from unittest.mock import patch
        raw = dict(command_id="new", grant_generation=2, expires_at="2032-01-01T00:00:00Z",
                   principal_limit="50", task_limits={"trend": {"max_principal":"50"}})
        older = dict(raw, command_id="old", expires_at="2020-02-01T12:00:00Z",
                     task_limits={"trend":{"max_principal":"39"}})
        lane = dict(lane=str(Path(__file__).parent), request=raw, instrument="BTCUSDT")
        data = dict(batch_id="owner", lanes=[lane], asset_limits={"USDT":"50"}, replace_expired=older)
        args = Namespace(capital_action="grant", input="approval.json")
        with patch.object(cli, "document", return_value=data), patch.object(cli, "native") as send:
            cli.capital_command(args)
            sent = send.call_args.kwargs["request"]
            replacement = sent["replace_expired"]
            self.assertEqual(replacement["command_id"], "old")
            self.assertEqual(replacement["request"]["instruments"], ["BTCUSDT"])
            self.assertEqual(replacement["request"]["task_limits"], older["task_limits"])
            self.assertEqual(sent["lanes"][0]["request"]["task_limits"], raw["task_limits"])
            self.assertEqual(sent["lanes"][0]["request"]["command_id"], "new")
            data["lanes"].append(lane)
            with self.assertRaises(ValueError):
                cli.capital_command(args)
            send.assert_called_once()

    def test_no_live_or_mixed_owner(self):
        for changes in (dict(mode="LIVE"),dict(mode="PAPER"),dict(allocations=[]),
                        dict(execution_authorizations=[{}]),dict(spot_fees=dict(basis="BASE"))):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                cli.desk_authorization_plan(dict(self.svc, **changes), self.empty, command_id="review",
                                             now_ms=1000, expires_at_ms=2000, terms=self.terms)


if __name__ == "__main__":
    unittest.main()
