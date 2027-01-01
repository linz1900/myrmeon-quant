import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import myrmeon_mcp_server as server
import myrmeon_proposals as proposals
from myrmeon_mcp_schema import validate, SchemaViolation


class DraftTests(unittest.TestCase):
    def setUp(self):
        self.instance = Mock(local_workbench=False)
        self.args = dict(account="mock", expires_at="2032-01-01T00:00:00Z",
            market=dict(market_id="101", outcome="Yes"),
            limits=dict(max_order="1", capital="1"), execution_id="fixture-1",
            order=dict(order_type="GTC", side="BUY", price="0.02", quantity="5"))
        self.row = dict(id="101", active=True, closed=False, acceptingOrders=True,
                        feesEnabled=True, feeSchedule=dict(rate="0.05", exponent=1))
        self.book = dict(book=dict(tick_size="0.001"),claim=dict(asset_id="512",instrument="pm.test"))

    def run_tool(self, **changes):
        args = dict(self.args, **changes)
        validate(server.SCHEMAS["generate_contract"], args)
        with patch("myrmeon_mcp_polymarket.resolved_book", return_value=(self.book,self.row)):
            return server._dispatch(self.instance,"generate_contract",args)

    def test_preview_then_explicit_delivery(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(server,"DATA_ROOT",Path(tmp)):
            generated = self.run_tool()
            self.instance._authorize.assert_called_once_with("generate_contract")
            self.assertFalse(generated.is_error)
            self.assertEqual(list(Path(tmp).iterdir()), [])
            payload = generated.structured_content
            self.assertFalse(payload["execution_authorized"])
            draft = payload["contract"]
            self.assertEqual(draft["limits"]["fee_upper_bps"],500)
            self.assertEqual(draft["single_execution"]["order"], self.args["order"])
            self.assertEqual(self.run_tool().structured_content["contract"], draft)
            for _ in range(2):
                result=server._dispatch(self.instance,"propose_contract",dict(contract=draft))
                self.assertFalse(result.structured_content["execution_authorized"])
            self.assertEqual(len(proposals.desktop(tmp,"list")),1)
            self.instance.bridge.control.assert_not_called()

    def test_invalid(self):
        for change in (dict(strategy={}),dict(execution_id="a:b"),dict(expires_at="2000-01-01T00:00:00Z"),
                       dict(order=dict(self.args["order"],price="0.0001")),
                       dict(limits=dict(self.args["limits"],fee_upper_bps=20)),
                       dict(order=dict(self.args["order"],quantity="500"))):
            self.assertTrue(self.run_tool(**change).is_error)
        with self.assertRaises(SchemaViolation):
            self.run_tool(credentials={})

    def test_binance(self):
        market = dict(product="SPOT",base="ETH",quote="USDT")
        limits = dict(max_order="10", max_position_notional="20", capital="20")
        order = dict(order_type="LIMIT",price="3",quantity="2",side="SELL",time_in_force="GTC")
        result = self.run_tool(market=market,limits=limits,order=order)
        draft=result.structured_content["contract"]
        self.assertEqual(draft["execution"]["instrument"],"ETHUSDT")
        self.assertNotIn("fee_upper_bps", draft["limits"])
        market.update(product="PERP",initial_margin_bps=1000,maintenance_margin_bps=500)
        self.assertFalse(self.run_tool(market=market,limits=limits,order=dict(order,reduce_only=True)).is_error)

    def test_inherited_limit_is_not_a_ticket_amount(self):
        market = dict(product="SPOT", base="ETH", quote="USDT")
        limits = dict(inherit_account_limits=True)
        for side in ("SELL", "BUY"):
            order = dict(order_type="LIMIT", price="10", quantity="1", side=side, time_in_force="GTC")
            draft = self.run_tool(market=market, limits=limits, order=order).structured_content["contract"]
            self.assertEqual(draft["limits"], limits)
            intent, _ = proposals.normalize_contract(draft)
            self.assertNotIn("max_order", intent)
            self.assertIn("inherit_account_limits", intent)
            self.assertNotIn("999999999999999999.99999999", proposals.encode("generator", draft)[0])
            order = dict(order_type="MARKET", quantity="1", side=side)
            self.assertTrue(self.run_tool(market=market, limits=limits, order=order).is_error)
            explicit = dict(limits, max_order="12.50000001")
            self.assertEqual(self.run_tool(market=market, limits=explicit, order=order)
                             .structured_content["contract"]["limits"], explicit)

    def test_inheritance_does_not_replace_the_all_in_budget(self):
        for kind in ("FAK", "FOK"):
            order = dict(order_type=kind, side="BUY", price="0.02")
            limits = dict(inherit_account_limits=True)
            self.assertTrue(self.run_tool(limits=limits, order=dict(order, quantity="5")).is_error)
            result = self.run_tool(limits=limits, order=dict(order, total_pusd="1.000001"))
            draft = result.structured_content["contract"]
            self.assertNotIn("max_order", draft["limits"])
            self.assertEqual(draft["single_execution"]["order"]["total_pusd"], "1.000001")

    def test_continuous(self):
        fixture=Path(__file__).resolve().parents[2]/"examples/manual-live/binance-spot-first.synthetic.json"
        original=json.loads(fixture.read_text())
        self.args={k:original[k] for k in ("account","strategy","initial_allocation","limits")}
        self.args.update(market=dict(product="SPOT",base="ETH",quote="USDT"),expires_at="2032-01-01T00:00:00Z")
        self.instance.bridge.validate_manifest.return_value={"ok":True}
        draft=self.run_tool().structured_content["contract"]
        self.assertEqual(draft["strategy"],original["strategy"])
        self.assertNotIn("capital",draft["limits"])
        self.assertEqual(draft["initial_allocation"],"100.00")
        del self.args["initial_allocation"]
        with tempfile.TemporaryDirectory() as tmp, patch.object(server, "DATA_ROOT", Path(tmp)):
            ordinary = self.run_tool().structured_content["contract"]
            self.assertNotIn("initial_allocation", ordinary)
            result = server._dispatch(self.instance, "propose_contract", dict(contract=ordinary))
            self.assertFalse(result.structured_content["execution_authorized"])
            row, = proposals.desktop(tmp, "list")
            self.assertEqual(proposals.desktop(tmp, "read", row["id"])["contract"], ordinary)
            self.instance.bridge.control.assert_not_called()
        self.assertTrue(self.run_tool(market=dict(self.args["market"],base="BTC")).is_error)
        self.instance.bridge.validate_manifest.return_value={"ok":False}
        self.assertTrue(self.run_tool().is_error)

    def test_takeover_roundtrip(self):
        fixture = Path(__file__).resolve().parents[2] / "examples/manual-live/binance-spot-first.synthetic.json"
        original = json.loads(fixture.read_text())
        self.args = {k:original[k] for k in ("account", "strategy", "limits")}
        transfer = {"sources":[{"source":"desk-tickets","quantity":"10"},{"source":"old","quantity":"5"}]}
        self.args.update(market=dict(product="SPOT",base="ETH",quote="USDT"),
                         expires_at="2032-01-01T00:00:00Z",position_transfer=transfer)
        self.instance.bridge.validate_manifest.return_value = {"ok":True}
        with tempfile.TemporaryDirectory() as tmp, patch.object(server,"DATA_ROOT",Path(tmp)):
            draft = self.run_tool().structured_content["contract"]
            self.assertNotIn("initial_allocation",draft)
            result = server._dispatch(self.instance,"propose_contract",dict(contract=draft))
            self.assertFalse(result.structured_content["execution_authorized"])
            row, = proposals.desktop(tmp, "list")
            stored = proposals.desktop(tmp, "read", row["id"])["contract"]
            self.assertEqual(stored, draft)
            self.assertEqual(proposals.normalize_contract(stored)[0]["position_transfer"], transfer)
            self.instance.bridge.control.assert_not_called()
            for extra in (dict(initial_allocation="1"),dict(position_transfer={"sources":transfer["sources"]*2})):
                self.assertTrue(self.run_tool(**extra).is_error)
                with self.assertRaises(ValueError):
                    proposals.encode("fixture",dict(draft,**extra))
