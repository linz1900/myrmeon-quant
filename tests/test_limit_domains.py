"""Synthetic personal-order policy, serialized requests and review binding."""
import json
from pathlib import Path
from types import SimpleNamespace
from unittest import TestCase, main
from unittest.mock import patch
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / name) for name in ("mcp", "desktop/bridge", "release/runtime")]
import Myrmeon as cli
from operator_live import normalize_contract

CASES = json.loads((ROOT / "tests/limit_boundaries.json").read_text())
MAX = cli.PERSONAL_UNBOUNDED
COUNT = cli.PERSONAL_OPEN_UNBOUNDED


class LimitDomains(TestCase):
    def setUp(self):
        self.market = dict(venue="binance", product="SPOT", base="ETH", quote="USDT", instrument="ETHUSDT")
        self.domain = dict(self.market, account="demo")
        self.order = dict(side="BUY", order_type="LIMIT", price="10", quantity="1", time_in_force="GTC")
        self.ticket = dict(schema="myrmeon-manual-contract/1", execution=self.market,
                           limits=dict(inherit_account_limits=True, fee_upper_bps=10),
                           validity=dict(expires_at="2030-01-01T00:00:00Z"),
                           single_execution=dict(id="test", order=self.order))
        self.policy = dict(schema="personal-policy/1", sources={})
        self.service = dict(account_policy=self.policy, domain=self.domain,
                            capital=dict(cap=MAX), limits=dict(max_order_notional=MAX, max_position_notional=MAX,
                            min_order_notional="0", max_open_orders=2, max_in_flight_notional=MAX))
        self.account = dict(venue="binance", product="SPOT", account_id="demo", revision=1)

    def test_account_count_and_position_preserve_field_and_source(self):
        for source in ("DEFAULT", "EXPLICIT", "UNKNOWN", None):
            for count in (0, 2, COUNT, COUNT+2, 2**63 - 1):
                self.policy["sources"] = dict(max_open_orders=source, max_position_notional=source,
                                              max_order_notional=source)
                self.service["limits"]["max_open_orders"] = count
                evidence = cli.account_limit_evidence(self.service)
                row = evidence["max_open_orders"]
                self.assertEqual(row["value"], str(count) if count > COUNT else count)
                self.assertEqual(row["source"], source or "UNKNOWN")
                self.assertEqual(row["state"], "DISABLED" if source=="DEFAULT" and count==COUNT else "FINITE")
                self.assertEqual(evidence["max_position_notional"]["state"], "FINITE")
                self.assertEqual(evidence["max_order_notional"]["state"], "DISABLED" if source=="DEFAULT" else "FINITE")
                wallet = json.loads(cli.wallet_summary(self.service, ["limits"], False))
                summary = cli.ticket_risk_summary(self.service, False)
                self.assertIn(MAX, wallet["limits"]["max_position_notional"])
                self.assertIn("Position cap " + MAX, summary)
                if row["state"] == "FINITE":
                    self.assertIn("Open orders " + str(count) + " [", summary)
        for count in (-1, None, 2**63, True, 1.5):
            self.service["limits"]["max_open_orders"] = count
            self.assertEqual(cli.account_limit_evidence(self.service)["max_open_orders"]["state"], "UNKNOWN")
        self.service["limits"].update(max_position_notional="0", price_band_bps=None, max_account_position_notional=MAX)
        self.assertIn("Account position cap " + MAX, cli.ticket_risk_summary(self.service, False))
        self.policy["sources"].update(max_position_notional="EXPLICIT", price_band_bps="DEFAULT")
        for key in ("max_position_notional", "price_band_bps"):
            self.assertEqual(cli.account_limit_evidence(self.service)[key]["state"], "DISABLED")
            del self.policy["sources"][key]
            self.assertEqual(cli.account_limit_evidence(self.service)[key]["state"], "UNKNOWN")

    def test_wallet_scope_is_explicit_and_does_not_replace_balance_text(self):
        svc = dict(self.service, allocations=[dict(strategy="desk-tickets", asset="USDT")], balances={"USDT":MAX})
        cli.personal_wallet(svc, intent=dict(max_position_notional=MAX))
        self.assertEqual(svc["account_policy"]["wallet_scope"], "PERSONAL")
        self.assertEqual(svc["account_policy"]["sources"]["max_position_notional"], "EXPLICIT")
        self.assertIn(MAX, cli.wallet_summary(svc, ["allocations"], False))

    def test_ticket_count_and_band_on_bridge_and_serialization(self):
        for key, cases in (("max_open_orders", CASES["counts"]), ("price_band_bps", CASES["bands"])):
            for value in cases["valid"] + cases["invalid"] + [None, "1"]:
                options = {key: value}
                ticket = dict(self.ticket, limits=dict(capital="20", max_order="10", max_position_notional="20",
                                                      fee_upper_bps=10, ticket_settings=options))
                if value in cases["valid"] and type(value) is int:
                    intent, _ = normalize_contract(ticket)
                    cli.personal_terms(intent, self.domain, 30, 1)
                    self.assertEqual(intent["ticket_settings"], options)
                else:
                    with self.assertRaises(ValueError):
                        normalize_contract(ticket)
                    with self.assertRaises(ValueError):
                        cli.personal_terms(dict(ticket_settings=options), self.domain, 30, 1)

    def test_inherited_limit_order_review_and_explicit_budget(self):
        for side in ("BUY", "SELL"):
            self.order["side"] = side
            intent, _ = normalize_contract(self.ticket)
            preview = dict(review_sha256="a"*64, allowed=True, verdict="READY", budget="10", fee="0.01", reserve="10.01")
            args = SimpleNamespace(language="en", confirm=None, window=False)
            state = dict(economic_restore_complete=True, send_control="AUTHORIZED", auth_generation=1)
            template = json.loads((ROOT/"release/templates/live-binance-spot.lane.json").read_text())
            with patch.object(cli,"document",return_value=template), patch.object(cli,"native",return_value=state), \
                    patch.object(cli,"personal_control",return_value=preview) as control, \
                    patch.object(cli,"personal_fingerprint",return_value="b"*64) as fingerprint:
                review = cli.single_execution(args, ROOT, self.service, intent, self.account, 30)
            terms = control.call_args.kwargs["terms"]
            self.assertEqual(fingerprint.call_args.args[1][1], terms)
            self.assertNotIn("max_order", terms["order"])
            self.assertNotIn(MAX, json.dumps(terms))
            self.assertIn("Account limits apply", review["summary"])
            self.assertIn("Order value 10", review["summary"])
            self.assertNotIn("Payment cap", review["summary"])
            self.assertEqual(terms["order"]["price"], "10")
            explicit = dict(intent, max_order="11.00000001")
            self.assertEqual(cli.personal_terms(explicit, self.domain, 30, 1)["order"]["max_order"], "11.00000001")
            self.service["limits"]["max_order_notional"] = "9"
            with patch.object(cli,"document",return_value=template), self.assertRaises(ValueError):
                cli._validated_ticket_market(intent, self.account, self.service, 30)
            self.service["limits"]["max_order_notional"] = MAX

    def test_market_caps_are_explicit_and_inheritance_never_opens_an_account(self):
        for product in ("SPOT", "PERP"):
            for side in ("BUY", "SELL"):
                self.market.update(product=product)
                if product == "PERP":
                    self.market.update(initial_margin_bps=1000, maintenance_margin_bps=500)
                self.ticket["single_execution"]["order"] = dict(side=side, order_type="MARKET", quantity="1")
                for cap in (None, MAX, "0", "0.000000001"):
                    raw = dict(self.ticket, limits=dict(self.ticket["limits"]))
                    if cap is not None:
                        raw["limits"]["max_order"] = cap
                    with self.assertRaises(ValueError):
                        normalize_contract(raw)
                intent, _ = normalize_contract(dict(self.ticket, limits=dict(self.ticket["limits"], max_order="11")))
                self.assertEqual(cli.personal_terms(intent, dict(self.domain, product=product), 30, 1)["order"]["max_order"], "11")
                with self.assertRaisesRegex(ValueError, "registered account"):
                    cli.desktop_contract(None, None, None, intent, dict(live_enabled=False), 30)


if __name__ == "__main__":
    main()
