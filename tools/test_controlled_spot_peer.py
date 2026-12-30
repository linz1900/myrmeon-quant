"""Smoke test for the synthetic HTTPS peer alone. No Service or credential profile."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
import hmac
import http.client
import json
from pathlib import Path
import socket
import ssl
import tempfile
import time
import unittest
from urllib.parse import urlencode

from controlled_spot_peer import DisputeSpotPeer, NativeSpotPeer, SpotPeer, TLS


class Local(http.client.HTTPSConnection):
    def connect(self):
        # Pin the socket independently of name resolution.
        connection = socket.create_connection(("127.0.0.1", self.port), 8)
        self.sock = self._context.wrap_socket(connection, server_hostname="localhost")


class ControlledHistoryTest(unittest.TestCase):
    def request(self, path, method="GET", *, expected=None, **params):
        body = urlencode(dict(params, recvWindow=5000, timestamp=time.time_ns() // 1_000_000))
        signature = hmac.new(self.keys["hmac_secret"].encode(), body.encode(), hashlib.sha256).hexdigest()
        with closing(Local("localhost", self.peer.server.server_port, context=self.context)) as client:
            client.request(method, f"/api/v3/{path}?{body}&signature={signature}",
                           headers={"X-MBX-APIKEY": self.keys["api_key"]})
            response = client.getresponse()
            result = json.loads(response.read())
            if expected is None:
                expected = 503 if method == "POST" and params["symbol"] == "BTCUSDT" else 200
            self.assertEqual(response.status, expected, result)
            return result

    def open_peer(self, native=False, dispute=False, **options):
        self.keys = dict(api_key="fixture-scan-peer", hmac_secret="fixture-scan-test-only")
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        self.context.load_verify_locations(cadata=(TLS / "ca.der").read_bytes())
        directory = tempfile.TemporaryDirectory(dir=Path(__file__).parent)
        self.addCleanup(directory.cleanup)
        if dispute:
            self.peer = DisputeSpotPeer(self.keys, Path(directory.name), **options)
        elif native:
            self.peer = NativeSpotPeer(self.keys, Path(directory.name), extended=True, **options)
        else:
            self.peer = SpotPeer(self.keys, Path(directory.name))
        self.addCleanup(self.peer.close)
        return self.peer

    def test_native_history_bracket(self):
        peer = self.open_peer(native=True)
        peer.chunk_get = True
        request = self.request

        def place(i, symbol="BTCUSDT", side="BUY"):
            return request("order", "POST", symbol=symbol, side=side, type="LIMIT",
                           timeInForce="GTC", quantity="0.04" if side == "SELL" else "0.1",
                           price="105" if side == "SELL" else "100",
                           newOrderRespType="FULL", newClientOrderId=f"order-{i}")

        self.assertEqual(request("openOrderList"), [])
        for symbol in peer.symbols:
            self.assertEqual(request("allOrders", symbol=symbol, orderId=0, limit=1000), [])
        self.assertEqual(len(place(1, "ETHUSDT")["fills"]), 2)
        with ThreadPoolExecutor(2) as workers:
            self.assertEqual(len(list(workers.map(place, (2, 3)))), 2)
        wallet = request("account")
        self.assertNotIn("tradeCounts", wallet)
        self.assertEqual(wallet["balances"][0]["free"], "9970.05006")
        self.assertEqual(request("openOrders"), request("allOrders", symbol="BTCUSDT", limit=1000))
        self.assertEqual(request("myTrades", symbol="ETHUSDT", fromId=801, limit=1), peer.trades("ETHUSDT")[1:])
        self.assertEqual(request("account/commission", symbol="ETHUSDT")["standardCommission"]["maker"], "0.001")
        peer.fault = "joint-omission"
        for path, cursor in (("allOrders", "orderId"), ("myTrades", "fromId")):
            self.assertEqual(request(path, symbol="ETHUSDT", limit=1000), [])
            self.assertEqual(request(path, symbol="ETHUSDT", limit=1000, **{cursor: 0}), [])
        self.assertEqual(request("account"), wallet)
        peer.fault = None
        self.assertEqual(place(4, "ETHUSDT", "SELL")["origQty"], "0.04")
        self.assertEqual(len(peer.writes), 4)
        self.assertTrue(all(event["authenticated"] and "controlledHistory" not in event["params"]
                            for event in peer.tape))

    def test_native_net_inventory_and_conflicting_fee_asset(self):
        peer = self.open_peer(native=True, ioc=True, base_fee=True)
        order = self.request("order", "POST", symbol="ETHUSDT", side="BUY", type="LIMIT",
                             timeInForce="IOC", quantity="0.1", price="100", newOrderRespType="FULL",
                             newClientOrderId="local-S010000001")
        self.assertEqual([(t["commission"], t["commissionAsset"]) for t in order["fills"]],
                         [("0.00006", "ETH"), ("0.00004", "ETH")])
        wallet = self.request("account")
        self.assertEqual({item["asset"]: item["free"] for item in wallet["balances"]},
                         {"USDT": "9990.06", "BTC": "0", "ETH": "0.0999", "LTC": "0"})
        peer.fault = "third"
        history = self.request("myTrades", symbol="ETHUSDT", fromId=0, limit=1000)
        self.assertEqual([t["commissionAsset"] for t in history], ["BNB", "BNB"])
        self.assertEqual(self.request("account"), wallet)
        self.assertEqual(len(peer.writes), 1)

    def test_signed_history_bracket(self):
        peer = self.open_peer()
        request = self.request
        def place(i, symbol="BTCUSDT", side="BUY"):
            return request("order", "POST", symbol=symbol, side=side, type="LIMIT",
                           timeInForce="GTC", quantity="0.1", price="100",
                           newOrderRespType="FULL", newClientOrderId=f"order-{i}")

        self.assertTrue(request("account")["canTrade"])
        self.assertEqual(request("openOrders"), [])
        self.assertEqual(place(1, "ETHUSDT")["fills"][0]["commission"], "0.01")
        with ThreadPoolExecutor(2) as workers:
            self.assertEqual(len(list(workers.map(place, (2, 3)))), 2)
        self.assertTrue(peer.bids.is_set())
        for fault in (None, "missing", "fees", "stale", "shared", "uid"):
            peer.fault = fault
            wallet = request("account", controlledHistory="begin")
            self.assertTrue(request("account")["canTrade"])
            opens = request("openOrders", controlledHistory="counted")
            self.assertEqual(len(opens["orders"]), 2)
            self.assertFalse(any("clientOrderId" in row for row in opens["orders"]))
            for symbol in ("BTCUSDT", "ETHUSDT"):
                trades = request("myTrades", symbol=symbol, fromId="0", limit="1000",
                                 controlledHistory="counted")["trades"]
                self.assertEqual(len(trades), int(symbol == "ETHUSDT" and fault != "missing"))
                fees = request("account/commission", symbol=symbol, controlledHistory="counted")
                self.assertEqual(fees["discount"]["enabledForSymbol"], fault == "fees")
            self.assertEqual(opens, request("openOrders", controlledHistory="counted"))
            self.assertEqual(wallet, request("account", controlledHistory="end"))
            self.assertEqual(wallet["uid"] != 7819, fault == "uid")
            self.assertEqual(time.time_ns() // 1_000_000 - wallet["updateTime"] > 1000, fault == "stale")
            self.assertEqual(wallet["balances"][0]["free"] != "9969.99", fault == "shared")
        peer.fault = None
        self.assertEqual(place(4, "ETHUSDT", "SELL")["status"], "NEW")
        self.assertEqual(len(peer.writes), 4)
        self.assertEqual(len(peer.tape), 60)
        self.assertTrue(all(entry["authenticated"] for entry in peer.tape))

    def place(self, client, side="BUY", qty="0.1", price="100", *, symbol="BTCUSDT", tif="GTC", expected=200):
        return self.request("order", "POST", expected=expected, symbol=symbol, side=side, type="LIMIT",
                            timeInForce=tif, quantity=qty, price=price, newOrderRespType="FULL",
                            newClientOrderId=client)

    def stage_dispute(self, **options):
        peer = self.open_peer(dispute=True, **options)
        purchase = self.place("C-origin", symbol=peer.inventory, tif="IOC" if peer.ioc else "GTC")
        self.assertEqual(purchase["status"], "FILLED")
        with ThreadPoolExecutor(2) as workers:
            bids = list(workers.map(lambda book: self.place(book, expected=503), ("A", "B")))
        self.assertEqual([bid["code"] for bid in bids], [-1007, -1007])
        self.assertEqual(peer.unknown, {"A", "B"})
        self.assertTrue(peer.bids.is_set())
        return peer

    def wallet(self):
        return {item["asset"]: (item["free"], item["locked"]) for item in self.request("account")["balances"]}

    def test_singleton_trade_replay_and_remaining_locks(self):
        peer = self.stage_dispute()
        self.assertEqual(self.wallet(), {"USDT": ("9969.99", "20"), "BTC": ("0.1", "0")})
        symbol = "BTCUSDT"
        history = self.request("allOrders", symbol=symbol, orderId=0, limit=1000)
        self.assertEqual([row["clientOrderId"] for row in history], ["C-origin", "external-701", "external-702"])
        self.assertEqual(self.request("openOrders"), history[1:])
        self.assertEqual(self.request("order", symbol=symbol, origClientOrderId="C-origin"), history[0])
        self.assertEqual(self.request("order", expected=503, symbol=symbol, origClientOrderId="A")["code"], -1007)

        sale = self.place("C-sale", "SELL", "0.04", "105")
        self.assertEqual(sale["status"], "NEW")
        self.assertEqual(self.wallet()["BTC"], ("0.06", "0.04"))
        for qty, price in (("0.05", "105"), ("0.01", "104")):
            with self.assertRaises(ValueError):
                peer.fill("C-sale", qty, price)
        first = peer.fill("C-sale", "0.01", "106")
        part = self.request("order", symbol=symbol, origClientOrderId="C-sale")
        self.assertEqual((part["status"], part["executedQty"]), ("PARTIALLY_FILLED", "0.01"))
        self.assertEqual(self.request("openOrders"), [*history[1:], part])
        self.assertEqual(self.wallet(), {"USDT": ("9971.04894", "20"), "BTC": ("0.06", "0.03")})
        for _ in range(2):
            self.assertEqual(self.request("myTrades", symbol=symbol, orderId=sale["orderId"], fromId=0,
                                          limit=1000), [first])
        final = peer.fill("C-sale", "0.03")
        self.assertEqual(self.request("myTrades", symbol=symbol, fromId=801, limit=1000), [first, final])
        self.assertEqual([t["commission"] for t in (first, final)], ["0.00106", "0.00315"])
        self.assertEqual(self.request("order", symbol=symbol, orderId=sale["orderId"])["status"], "FILLED")
        self.assertEqual(self.request("openOrders"), history[1:])
        self.assertEqual(self.wallet(), {"USDT": ("9974.19579", "20"), "BTC": ("0.06", "0")})
        self.assertEqual(len(peer.writes), 4)
        self.assertEqual([e["response"] for e in peer.tape if e["method"] == "POST"][-1], sale)
        self.assertIn(part, [e["response"] for e in peer.tape])
        self.assertTrue(all(e["authenticated"] for e in peer.tape))

    def test_cross_asset_partial_ioc_and_omitted_page(self):
        peer = self.stage_dispute(symbols=("BTCUSDT", "ETHUSDT"), inventory="ETHUSDT", ioc=True, base_fee=True)
        self.assertEqual(self.wallet()["ETH"], ("0.0999", "0"))
        purchase = self.place("C-buy", qty="0.04", tif="IOC")
        self.assertEqual((purchase["status"], purchase["executedQty"]), ("EXPIRED", "0.02"))
        self.assertEqual(purchase["fills"][0]["commissionAsset"], "BTC")
        with self.assertRaises(ValueError):
            peer.fill("C-buy", "0.02")
        peer.next_partial = "0.01"
        sale = self.place("C-sale", "SELL", "0.04", "105", symbol="ETHUSDT", tif="IOC")
        self.assertEqual((sale["status"], sale["executedQty"]), ("EXPIRED", "0.01"))
        self.assertEqual(self.wallet(), {"USDT": ("9969.05", "20"), "ETH": ("0.08989", "0"),
                                         "BTC": ("0.01998", "0")})
        self.assertEqual(len(self.request("openOrders")), 2)
        self.assertEqual(self.request("allOrders", symbol="ETHUSDT", limit=1)[0]["status"], "EXPIRED")
        peer.fault = "missing-page"
        self.assertEqual(self.request("allOrders", expected=503, symbol="ETHUSDT", limit=1)["code"], -1007)
        self.assertEqual(len(self.request("allOrders", symbol="BTCUSDT", limit=1000)), 3)
        self.assertEqual(len(peer.writes), 5)

    def test_resting_buy_manual_order_and_late_fill(self):
        peer = self.stage_dispute()
        before = self.wallet()
        peer.fault = "unknown-originals"
        self.assertEqual(self.request("openOrders"), [])
        self.assertEqual(self.wallet(), before)
        self.assertEqual(len(self.request("allOrders", symbol="BTCUSDT", limit=1000)), 1)
        peer.fault = None
        manual = peer.manual("BTCUSDT", "BUY", "0.01", "105")
        self.assertEqual(self.wallet()["USDT"], ("9968.94", "21.05"))
        self.assertEqual(self.request("openOrders")[-1]["clientOrderId"], manual)
        peer.next_partial = "0.01"
        buy = self.place("C-bid", qty="0.04")
        self.assertEqual((buy["status"], buy["executedQty"]), ("PARTIALLY_FILLED", "0.01"))
        self.assertEqual(self.wallet(), {"USDT": ("9964.939", "24.05"), "BTC": ("0.11", "0")})
        self.assertEqual(self.request("openOrders")[-1]["clientOrderId"], "C-bid")
        late = peer.fill("A", "0.01", "99")
        self.assertEqual(self.request("myTrades", symbol="BTCUSDT", fromId=0, limit=1000)[-1], late)
        self.assertEqual(self.wallet(), {"USDT": ("9964.94801", "23.05"), "BTC": ("0.12", "0")})
        self.assertEqual(len(peer.writes), 4)
        self.assertEqual(self.place("C-bid", qty="0.04", expected=400)["code"], -1100)
        self.assertEqual(len(peer.writes), 5)
        self.assertEqual(len(peer.orders), 5)


if __name__ == "__main__":
    unittest.main()
