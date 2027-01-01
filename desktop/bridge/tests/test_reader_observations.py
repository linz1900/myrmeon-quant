"""Isolated Service status -> account -> market directory. No native or remote reads."""
from pathlib import Path
from types import SimpleNamespace
import sys
import tempfile
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(SOURCE / "desktop/bridge"), str(SOURCE / "tools/research")]
import myrmeon_markets as markets
from operator_live import read_account_status
import workbench_bridge as bridge

NOW = 1_800_000_000_000_000_000


def binding(symbol, age=None, channel="QUOTE", quality="COMPLETE", **kwargs):
    fact = None if age is None else dict(received_at_ns=str(NOW - age), quality=quality)
    return dict(venue="binance-spot", product="SPOT", instrument=symbol, alias="shared",
                channel=channel, observation=fact, book_gap=False, **kwargs)


class ReaderObservations(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.rows = []
        self.enterContext(patch.object(markets.time, "time_ns", return_value=NOW))
        self.enterContext(patch.object(markets, "_product_sources", return_value=[
            ("binance-spot", "Binance", "SPOT", "adapter", ["QUOTE", "TRADE", "DEPTH"], 20)]))
        self.enterContext(patch.object(markets, "_directory_feeds", return_value=({}, [], [], None, [])))
        self.enterContext(patch.object(bridge, "_local_market_sdk", return_value=(markets, self.root)))
        self.enterContext(patch.object(bridge, "ROOT", self.root))
        self.enterContext(patch.object(bridge, "personal_accounts", return_value={
            "schema": "myrmeon-personal-accounts/1", "accounts": self.rows}))

    def account(self, name, *bindings):
        reader = dict(last_input_ns=str(NOW), session=7, delivery_ms=12, gaps=3, open_book_gaps=1,
                      bindings=list(bindings))
        status = dict(market=dict(readers=[reader]), stopped=False, gateway_stopped=False,
                      economic_restore_complete=True, send_control="AUTHORIZED",
                      sessions=[dict(strategy="legacy", subscribed_aliases=["shared"])],
                      responsibilities=dict(risk=dict(account_runtime=dict(sync_ready=True))))
        row = dict(venue="binance", environment="LIVE", product="SPOT", account_id=name,
                   credential_state="CONFIGURED")
        read_account_status(SimpleNamespace(native=lambda *args, **kwargs: status), self.root, False, row)
        self.rows.append(row)

    def overview(self, symbol=None):
        selection = dict(source_id="adapter:binance-spot", instrument=symbol) if symbol else {}
        result = bridge.market_overview(selection)
        return result["sources"][0]["readers"], result["markets"][0]["operations"]["LIVE"]["ready"]

    def test_same_alias_silent_symbol_and_stale_account(self):
        self.account("a", binding("BTCUSDT", 12, subscribers=["btc"]), binding("ETHUSDT", subscribers=[]))
        self.account("b", binding("BTCUSDT", 5_000_000_000))
        rows, _ = self.overview()
        self.assertEqual([(r["account"], r["symbol"], r["state"]) for r in rows],
                         [("a", "BTCUSDT", "RECENT"), ("a", "ETHUSDT", "UNKNOWN"), ("b", "BTCUSDT", "STALE")])
        self.assertEqual([r["strategies"] for r in rows[:2]], [["btc"], []])
        self.assertEqual(rows[1]["reader_input_ns"], str(NOW))
        self.assertIsNone(rows[1]["received_at_ns"])
        self.assertFalse(self.overview("BTCUSDT")[1])
        self.rows.pop()
        self.assertTrue(self.overview("BTCUSDT")[1])
        self.assertFalse(self.overview("ETHUSDT")[1])

    def test_price_coverage_is_per_account_and_independent_of_grants(self):
        self.account("a", binding("BTCUSDT", 4_999_999_999, "BOOK_SNAPSHOT"),
                     binding("BTCUSDT", 10, "BOOK_DELTA"))
        self.account("b", binding("ETHUSDT", 20), binding("BTCUSDT", 10, "TRADE"),
                     binding("BTCUSDT", 5_000_000_000))

        def projection():
            selected = bridge.market_overview(dict(source_id="adapter:binance-spot", instrument="BTCUSDT"))
            market = selected["markets"][0]
            return [(a["name"], a["recent_price"], a["ready"], a["trading_authorized"])
                    for a in market["accounts"]], market["operations"]["LIVE"]

        accounts, live = projection()
        self.assertEqual(accounts, [("a", True, True, True), ("b", False, False, True)])
        self.assertEqual(live["reason"], "MIXED")
        self.assertIsNone(live["ready"])
        self.assertTrue(live["authorized"])
        with patch.object(markets.time, "time_ns", return_value=NOW + 5_000_000_000):
            accounts, live = projection()
            self.assertEqual(accounts, [("a", False, False, True), ("b", False, False, True)])
            self.assertIs(live["ready"], False)
            self.assertEqual(live["reason"], "NO_RECENT_PRICE")

        self.rows[1]["market_reader_rows"][-1]["received_at_ns"] = str(NOW)
        accounts, live = projection()
        self.assertEqual(accounts, [("a", True, True, True), ("b", True, True, True)])
        self.assertIs(live["ready"], True)
        self.rows[1]["trading_authorized"] = False
        accounts, live = projection()
        self.assertEqual(accounts, [("a", True, True, True), ("b", True, False, False)])
        self.assertIsNone(live["authorized"])
        self.assertIsNone(live["ready"])
        self.rows[0]["market_reader_rows"] = []
        accounts, live = projection()
        self.assertEqual(accounts, [("a", False, False, True), ("b", True, False, False)])
        self.assertIs(live["ready"], False)
        self.assertIsNone(live["authorized"])

    def test_trade_or_legacy_input_never_supplies_quote(self):
        legacy = dict(venue="binance", product="SPOT", alias="shared", instrument="BTCUSDT")
        self.account("a", legacy, binding("BTCUSDT", 1, "TRADE"), binding("BTCUSDT", -1),
                     binding("BTCUSDT", 1, quality="PARTIAL"), binding("BTCUSDT", 1, quality="GAP"),
                     dict(binding("BTCUSDT", 1, "BOOK_DELTA"), book_gap=True))
        rows, ready = self.overview("BTCUSDT")
        self.assertFalse(ready)
        self.assertEqual([r["state"] for r in rows], ["UNKNOWN", "RECENT", "UNKNOWN", "PARTIAL", "GAP", "GAP"])
        self.assertTrue(all(not r["strategies"] for r in rows))
        self.assertIsNone(rows[0]["received_at_ns"])


class PublicDepth(unittest.TestCase):
    def test_catalogue_limits_and_dispatch(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(bridge, "ROOT", root))
        self.enterContext(patch.object(bridge, "_local_market_sdk", return_value=(markets, root)))
        self.enterContext(patch.object(bridge, "personal_accounts", return_value={
            "schema": "myrmeon-personal-accounts/1", "accounts": []}))
        channels = ["QUOTE", "BOOK_SNAPSHOT"]
        wire = [dict(wire_protocol="binance-spot", channels=channels, max_depth=7),
                dict(wire_protocol="binance-usdm-perp", channels=channels, max_depth=30),
                dict(wire_protocol="polymarket", channels=channels, max_depth=True)]
        interval = dict(send=False, public_series=dict(execution_authority=False,
                                                      bindings=["okx-spot/SPOT/{symbol}/QUOTE"]))
        def discover(_, __, command, ___):
            return {"wire": wire} if command == "--market-catalog" else interval

        self.enterContext(patch.object(markets, "_discovery", side_effect=discover))
        desktop = bridge.market_overview({})
        research = markets.market_overview(program_root=root, data_root=root, paper=False)
        self.assertEqual(research["accounts_error"], "PRIVATE_ACCOUNTS_HIDDEN")
        for view in (desktop, research):
            spot, perp, pm, ref = view["sources"]
            self.assertEqual((spot["max_depth"], spot["depths"]), (7, [1, 5]))
            self.assertEqual((perp["max_depth"], perp["depths"]), (20, [1, 5, 10, 20]))
            for item in (pm, ref):
                self.assertNotIn("max_depth", item)
                self.assertNotIn("DEPTH", item["fields"])
                self.assertEqual(item["depths"], [1])

        request = dict(source_id="adapter:binance-spot", instrument="BTCUSDT",
                       channels=["DEPTH"], action="CHECK", consumer="desktop", depth=7)
        # Exercise the bridge and SDK down to the command boundary. No Reader or socket.
        import myrmeon_subscriptions as feeds
        from contextlib import nullcontext
        modules = SimpleNamespace(myrmeon_subscriptions=feeds)
        self.enterContext(patch.object(markets, "_siblings", side_effect=lambda *_: nullcontext(modules)))
        command = self.enterContext(patch.object(feeds, "_command", side_effect=lambda p, r, route, *_: route))
        self.assertEqual(bridge.market_subscription(request)["depth"], 7)
        for args in (dict(depth=8), dict(depth=0), dict(depth=1.1), dict(depth=True), dict(depth="7"),
                     dict(source_id="reference:okx-spot", instrument="BTC-USDT", depth=1)):
            with self.subTest(args=args), self.assertRaises(bridge.BridgeFault) as denied:
                bridge.market_subscription(dict(request, **args))
            self.assertEqual(denied.exception.code, "PARAMS_INVALID")
        command.assert_called_once()


if __name__ == "__main__":
    unittest.main()
