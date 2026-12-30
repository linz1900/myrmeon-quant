"""Historical desk projections from synthetic, journal-shaped native replies."""
from pathlib import Path
import tempfile
import unittest

from test_account_orders import fixture, native_page, original_status, submission

ORDER = "1" * 64
IDENTITY = "b" * 32
AT = 1797868531956999999


def history_reply(lane, section, offset=0):
    reply = dict(status="HISTORICAL", mode="LIVE_CONTROLLED", section=section, lane_id=lane.name,
                 account="demo", strategy_id="Momentum", strategy_version="1", contract_id="original-1",
                 source="journal", coverage="LANE_JOURNAL_STREAM", journal_stream="original-stream",
                 durable_prefix=142, durable_digest="a"*64, financial_revision=40, observed_at_ns=AT + 4000000000000,
                 order_scope="LIVE_CONTRACT", execution_metrics=dict(orders=1, fills=2), next_offset=None)
    if section == "decisions":
        reply.pop("order_scope")
        reply.pop("execution_metrics")
        reply.update(coverage="LANE_JOURNAL_ACCEPTED_REJECTED")
        rows = [dict(ordinal=i+1, decision="decision-" + str(i), event_id=f"{i+1:064x}",
                     logical_ns=AT - (26-i)*1000000000, orders=int(i == 0),
                     actions=[dict(kind="PLACE_IOC", instrument="BTCUSDT", side="BUY", qty="0.01", price="92000")],
                     disposition=dict(disposition="REJECTED", code="RISK_LIMIT") if i else dict(disposition="ACCEPTED"))
                for i in range(26)]
    elif section == "fills":
        rows = [dict(order_id=ORDER, instrument="BTCUSDT", fill_digest=f"{i+1:064x}",
                     at_ns=AT + delay, trade_occurrence_ns=AT + delay, qty=qty, price="92000",
                     fee=fee, fee_asset="USDT", native_trade_id=trade)
                for i, (trade, delay, qty, fee) in enumerate([
                    ("701", 0, "0.004", "0.368"), ("702", 3600000000000, "0.006", "0.552")])]
    else:
        rows = [dict(id=ORDER, strategy="Momentum", instrument="BTCUSDT", venue="binance", side="BUY",
                     price="92000", qty="0.01", filled_qty="0.01", state="FILLED", created_logical_ns=AT-1000000000,
                     timeline=[dict(stage="FILL_APPLIED", time_ns=str(f["at_ns"]), **{
                         k: f[k] for k in ("qty", "price", "fee", "fee_asset", "native_trade_id")})
                         for f in history_reply(lane, "fills")["data"]])]
    reply["data"] = rows[offset:offset+25]
    if offset + 25 < len(rows):
        reply["next_offset"] = offset + 25
    return reply


def history_page(operator, cli, lane, section, offset=0, **changes):
    result = history_reply(lane, section, offset)
    result.update(changes)
    cli.native.return_value = result
    return operator.manage(dict(id=IDENTITY, operation="HISTORY", section=section, offset=str(offset)))


class ContractLedger(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.operator, self.cli, self.lane, self.folder = fixture(root)
        submission(self.folder, self.lane, IDENTITY, initial=True)
        submission(self.folder, self.lane, "c"*32, generation=2)
        original_status(self.operator, self.cli, self.lane, IDENTITY, native_page()["orders"][0])
        self.cli.reset_mock()

    def read(self, section, offset=0, **changes):
        return history_page(self.operator, self.cli, self.lane, section, offset, **changes)

    def test_bound_original_sections_and_late_fill(self):
        first = next(r for r in self.operator.submitted() if r["id"] == IDENTITY)
        for section in ("orders", "fills", "decisions"):
            page = self.read(section)
            self.assertEqual(page["order_binding"], first["order_binding"])
            self.assertEqual((page["account"], page["strategy_id"], page["allocation_id"]),
                             ("demo", "Momentum", "book"))
            self.cli.native.assert_called_with("myrmeon-control", "history-live", str(self.lane), section,
                                               "0", "25", "original-1", timeout=90)
        self.assertNotIn("order_scope", page)
        self.assertIsNone(page["total"])
        self.assertEqual(page["next_offset"], 25)
        self.assertEqual(self.read("decisions", 25)["data"][0]["ordinal"], 26)
        fills = self.read("fills")
        self.assertEqual([row["native_trade_id"] for row in fills["data"]], ["701", "702"])
        self.assertEqual(fills["data"][0]["trade_occurrence_ns"], str(AT))
        self.assertEqual(fills["total"], 2)
        self.cli.write.assert_not_called()

    def test_native_settlement_requires_original_activation(self):
        owner = native_page()["orders"][0]["_capital_owner"]
        economics = dict(binding=owner, net_movements=[dict(asset="USDT", amount="-920.92")],
                         remaining_lots=[dict(asset="BTC", amount="0.01")],
                         fill_fees=[dict(asset="USDT", amount="0.92")], order_reserves=[],
                         book_settlement_due=False)
        self.assertEqual(self.read("orders", contract_economics=economics)["contract_economics"], economics)
        spot = dict(economics, product="SPOT")
        self.assertEqual(self.read("orders", contract_economics=spot)["contract_economics"], spot)
        for changed in (dict(product="PREDICTION_CLAIM"), dict(product="PERP", perpetual={}),
                        dict(perpetual={}), dict(product=None)):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                self.read("orders", contract_economics=dict(economics, **changed))
        for key, value in (("contract_id", "original-2"), ("generation", True), ("grant_generation", 1),
                           ("strategy_id", "Other"), ("allocation_id", "other"), ("execution_id", "ticket")):
            with self.subTest(field=key), self.assertRaises(ValueError):
                self.read("orders", contract_economics=dict(economics, binding={**owner, key: value}))
        with self.assertRaises(ValueError):
            self.read("fills", contract_economics=economics)
        with self.assertRaises(ValueError):
            self.read("orders", contract_economics=economics, durable_prefix=None)
        self.cli.write.assert_not_called()

    def test_unverifiable_history(self):
        for key, value in (("account", "second"), ("lane_id", "d"*24), ("mode", "LIVE"),
                           ("contract_id", "original-2"), ("contract_id", None), ("strategy_id", "other"),
                           ("status", "UNKNOWN"), ("order_scope", "LIVE_STRATEGY")):
            with self.subTest(field=key), self.assertRaises(ValueError):
                self.read("fills", **{key: value})
        with self.assertRaises(ValueError):
            self.read("decisions", contract_id=None)
        with self.assertRaises(ValueError):
            self.read("decisions", data=[{}], next_offset=1)
        with self.assertRaises(ValueError):
            self.read("decisions", data=[{}]*26, next_offset=None)
        self.cli.write.assert_not_called()


if __name__ == "__main__":
    unittest.main()
