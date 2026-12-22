"""Synthetic service and native replies only. No catalogue or venue calls."""
import unittest
from unittest.mock import patch

if __package__:
    from . import test_desk_principal as principal
else:
    import test_desk_principal as principal

cli = principal.cli


class LiveDeskPlans(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(cli, "native", side_effect=AssertionError("no dispatch")))
        self.fixture = principal.DeskPosting()
        self.fixture.setUp()
        self.svc = self.fixture.svc
        self.svc.update(mode="LIVE", account_schema="myrmeon-account/2", venue=dict(adapter="BINANCE_NATIVE_LIVE",
                        credential_ref="acct-sim", credential_revision=1))
        del self.svc["capital_fixture_authority_dir"]
        self.binding = "a" * 64
        self.unbound = dict(status="UNBOUND", type="CAPITAL_RESULT", desk_binding=self.binding,
                            source_balance=dict(self.fixture.cap["source_balance"], exit_evidence_ready=False))
        self.terms = dict(grant_id="reviewed", principal_limit="3000",
                          instruments=["BTCUSDT"], tasks={"trend": dict(max_principal="2000",
                          allow_rotation=True, allow_additional_principal=True, strategies=["A", "B"])})
        self.fixture.status["desk_binding"] = self.binding
        self.grant = self.fixture.cap["grant"]
        self.grant.update(credential_binding=self.binding)
        self.grant["principal_source"]["mode"] = "LIVE"

    def authorize(self, **changes):
        return cli.desk_authorization_plan(self.svc, self.unbound, command_id="first", now_ms=1,
                                           expires_at_ms=300000, terms=dict(self.terms, **changes))

    def test_original_identity_and_unchanged_renewal(self):
        plan = self.authorize()
        self.assertEqual(plan["service_sha256"], cli._desk_digest(self.svc))
        self.assertEqual(plan["desk_binding"], self.binding)
        self.assertNotIn("credential_binding", plan["request"])
        self.assertEqual(plan["request"]["principal_source"], self.grant["principal_source"])
        with patch.dict(self.unbound, desk_binding="b"*64):
            self.assertNotEqual(self.authorize()["review_sha256"], plan["review_sha256"])
        renewed = cli.desk_authorization_plan(self.svc, self.fixture.status, command_id="renew",
                    now_ms=1000, expires_at_ms=self.grant["expires_at_ms"] + 1)
        self.assertEqual(renewed["request"], dict(plan["request"], command_id="renew", grant_generation=4,
                         expires_at_ms=self.grant["expires_at_ms"] + 1))
        self.assertEqual(renewed["desk_binding"], self.binding)

    def test_prediction_scope_and_hold_adjusted_draw_limit_are_bound(self):
        self.svc.update(base="PM.YES", quote="pUSD", capital=dict(policy="FIXED_CAPITAL", cap="10000"))
        self.svc["allocations"][0]["asset"] = "pUSD"
        self.svc["domain"].update(venue="polymarket", product="PREDICTION_CLAIM", instrument="PM.YES")
        self.svc["venue"].update(adapter="POLYMARKET_NATIVE_LIVE", polygon_rpc_url="https://rpc.invalid",
                                 claims=[dict(asset_id="1", tick_size="0.01", fee_upper_bps=1000)])
        self.terms["instruments"] = ["PM.YES"]
        self.unbound["source_balance"].update(asset="pUSD", funding_limit="750")
        plan = self.authorize()
        source = plan["request"]["principal_source"]
        self.assertEqual((source["venue"], source["product"], source["settlement_asset"]),
                         ("polymarket", "PREDICTION_CLAIM", "pUSD"))
        self.grant.update(principal_source=source, instruments=["PM.YES"])
        balance = self.fixture.cap["source_balance"]
        balance.update(asset="pUSD", funding_limit="750")
        original = self.fixture.plan(amount="750")
        self.assertEqual(original["source_balance"]["free"], "10000")
        for value in (None, "749.99999999", -1, "NaN"):
            with patch.dict(balance, funding_limit=value), self.assertRaises(ValueError):
                self.fixture.plan(amount="750")
        with patch.dict(balance, funding_limit="751"):
            self.assertNotEqual(original["review_sha256"], self.fixture.plan(amount="750")["review_sha256"])
        for row, field, value in (
                (self.svc["venue"], "adapter", "BINANCE_NATIVE_LIVE"),
                (self.svc["venue"], "recv_window_ms", 50),
                (self.svc["domain"], "product", "SPOT"), (self.svc["domain"], "venue", "binance"),
                (self.svc, "quote", "USDT"), (self.svc["capital"], "policy", "REINVEST_REALIZED"),
                (self.svc["execution_risk"], "account_watch", False),
                (self.svc["venue"], "credential_revision", False)):
            with self.subTest(field=field), patch.dict(row, {field: value}), self.assertRaises(ValueError):
                self.authorize()

    def test_no_grant_from_controlled_digest_unknown_owner_or_added_profit_authority(self):
        for changes in (dict(asset="BTC"), dict(book="other"), dict(funding_evidence_ready=False),
                        dict(exit_evidence_ready=True), dict(financial_revision=False)):
            with patch.dict(self.unbound["source_balance"], **changes), self.assertRaises(ValueError):
                self.authorize()
        for value in (None, "0"*64, "short", cli._desk_digest(self.svc)):
            with patch.dict(self.unbound, desk_binding=value), self.assertRaises(ValueError):
                self.authorize()
        with self.assertRaises(ValueError):
            self.authorize(reinvest_bps=1)
        with patch.dict(self.svc, capital_fixture_authority_dir="unexpected"), self.assertRaises(ValueError):
            self.authorize()
        for changes in (dict(adapter="BINANCE_NATIVE_LOOPBACK"), dict(addr="127.0.0.1:1234"),
                        dict(credential_ref="other"), dict(fixture_credentials="test")):
            with patch.dict(self.svc["venue"], **changes), self.assertRaises(ValueError):
                self.authorize()

    def test_posting_and_exit_bind_both_evidence_sources(self):
        plan = self.fixture.plan()
        self.assertEqual(plan["service_sha256"], cli._desk_digest(self.svc))
        self.assertEqual(plan["grant"]["credential_binding"], self.binding)
        with patch.dict(self.fixture.status, desk_binding="b"*64), self.assertRaises(ValueError):
            self.fixture.plan()
        with patch.dict(self.grant, reinvest_bps=1), self.assertRaises(ValueError):
            self.fixture.plan()
        self.fixture.inactive(revoked=True)
        exit_plan = self.fixture.exit_review()
        self.assertEqual(exit_plan["grant"]["credential_binding"], self.binding)
        self.assertEqual(exit_plan["request"]["action"], "EXIT_PRINCIPAL")
        del self.fixture.status["desk_binding"]
        with self.assertRaises(ValueError):
            self.fixture.exit_review()


if __name__ == "__main__":
    unittest.main()
