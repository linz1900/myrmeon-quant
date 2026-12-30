"""Exchange-side protective orders used only by the signed loopback fixture."""
import json
import time
from decimal import Decimal

from peer import NativePeer


class MarketOpeningPeer(NativePeer):
    execution_observer = None

    def _observe(self, **record):
        # Publish immutable bytes before adding the accepted rows to the query store.
        if self.execution_observer is not None:
            self.execution_observer(json.dumps(record, sort_keys=True, separators=(",", ":")).encode())

    def __init__(self, credentials, directory):
        super().__init__("PERP", credentials, directory)

    def route(self, method, path, params):
        if method != "POST":
            return super().route(method, path, params)
        assert path == "/fapi/v1/order" and params["symbol"] == "BTCUSDT"
        assert params["type"] == "MARKET" and params["side"] == "BUY"
        assert params["positionSide"] == "BOTH" and params["reduceOnly"] == "false"
        assert "price" not in params and "timeInForce" not in params
        assert Decimal(params["quantity"]) == 2 and not self.orders
        client = params["newClientOrderId"]
        now = time.time_ns() // 1_000_000
        row = dict(symbol="BTCUSDT", clientOrderId=client, orderId=9240, origQty="2", executedQty="2",
                   price="0", side="BUY", type="MARKET", timeInForce="GTC", positionSide="BOTH",
                   reduceOnly=False, status="FILLED", updateTime=now)
        trade = dict(id=12346, time=now, orderId=row["orderId"], symbol="BTCUSDT", qty="2", price="1.2",
                     side="BUY", positionSide="BOTH", commission="0.0002", commissionAsset="USDT")
        self._observe(order=row, trade=trade)
        self.orders[client] = (row, [trade])
        return 200, row


class PriceMatchPeer(MarketOpeningPeer):
    def route(self, method, path, params):
        if method != "POST":
            return super().route(method, path, params)
        assert path == "/fapi/v1/order" and params["symbol"] == "BTCUSDT"
        assert params["type"] == "LIMIT" and params["side"] == "BUY"
        assert params["timeInForce"] == "GTC" and params["priceMatch"] == "OPPONENT_5" and "price" not in params
        assert Decimal(params["quantity"]) == 2 and not self.orders
        client = params["newClientOrderId"]
        now = time.time_ns() // 1_000_000
        row = dict(symbol="BTCUSDT", clientOrderId=client, orderId=9242, origQty="2", executedQty="0.5",
                   price="1.03", priceMatch="OPPONENT_5", side="BUY", type="LIMIT", timeInForce="GTC",
                   positionSide="BOTH", reduceOnly=False, status="PARTIALLY_FILLED", updateTime=now)
        trade = dict(id=12348, time=now, orderId=row["orderId"], symbol="BTCUSDT", qty="0.5", price="1.02",
                     side="BUY", positionSide="BOTH", commission="0.0001", commissionAsset="USDT")
        self.orders[client] = (row, [trade])
        return 200, dict(row)

    def fill_remainder(self):
        with self.lock:
            row, trades = next(iter(self.orders.values()))
            now = time.time_ns() // 1_000_000
            row.update(executedQty="2", status="FILLED", updateTime=now)
            trades.append(dict(trades[0], id=12349, time=now, qty="1.5", price="1.03", commission="0.0002"))


class ClosePositionPeer(MarketOpeningPeer):
    def __init__(self, credentials, directory):
        self.algo = None
        self.child = None
        super().__init__(credentials, directory)

    def route(self, method, path, params):
        if method == "GET" and path == "/fapi/v3/positionRisk":
            assert params["symbol"] == "BTCUSDT"
            return 200, [dict(symbol="BTCUSDT", positionSide="BOTH", positionAmt="2" if self.child is None else "0")]
        if method == "POST" and path == "/fapi/v1/algoOrder":
            assert params["type"] == "STOP_MARKET" and params["side"] == "SELL"
            assert params["positionSide"] == "BOTH" and params["closePosition"] == "true"
            assert "price" not in params and "quantity" not in params and "reduceOnly" not in params
            assert self.algo is None, "duplicate close position placement"
            parent = dict(algoId=88, clientAlgoId=params["clientAlgoId"], algoType="CONDITIONAL",
                             orderType="STOP_MARKET", symbol="BTCUSDT", side="SELL", positionSide="BOTH",
                             timeInForce="GTC", quantity="0", algoStatus="NEW", actualOrderId="",
                             triggerPrice=params["triggerPrice"], price="0", closePosition=True, reduceOnly=False,
                             updateTime=time.time_ns() // 1_000_000)
            self._observe(parent=parent)
            self.algo = parent
            return 200, dict(self.algo)
        if method == "GET" and path == "/fapi/v1/algoOrder":
            assert self.algo and params.get("clientAlgoId") == self.algo["clientAlgoId"]
            return 200, dict(self.algo)
        return super().route(method, path, params)

    def trigger(self):
        with self.lock:
            now = time.time_ns() // 1_000_000
            parent = dict(self.algo, algoStatus="TRIGGERED", actualOrderId="9241", updateTime=now)
            child = dict(symbol="BTCUSDT", clientOrderId="venue-close-child", orderId=9241,
                              price="0", origQty="2", executedQty="2", side="SELL", type="MARKET",
                              timeInForce="GTC", positionSide="BOTH", reduceOnly=True, status="FILLED",
                              updateTime=now)
            trade = dict(id=12347, time=now, orderId=9241, symbol="BTCUSDT", qty="2", price="0.97", side="SELL",
                         positionSide="BOTH", commission="0.0002", commissionAsset="USDT")
            self._observe(parent=parent, order=child, trade=trade)
            self.algo.update(parent)
            self.child = child
            self.orders[child["clientOrderId"]] = (child, [trade])


class ProtectivePeer(NativePeer):
    def __init__(self, credentials, directory, order_type):
        self.order_type = order_type
        self.triggered = False
        super().__init__("SPOT", credentials, directory)

    def route(self, method, path, params):
        if method == "GET" and path == "/api/v3/account":
            status, row = super().route(method, path, params)
            row["balances"].append(dict(asset="BTC", free="2", locked="0"))
            return status, row
        if method != "POST":
            return super().route(method, path, params)
        assert path == "/api/v3/order" and params["symbol"] == "BTCUSDT"
        assert params["type"] == self.order_type and params["side"] == "SELL"
        assert Decimal(params["quantity"]) == 2 and Decimal(params["stopPrice"]) == Decimal("0.98")
        if self.order_type == "STOP_LOSS":
            assert "price" not in params and "timeInForce" not in params
        else:
            assert Decimal(params["price"]) == Decimal("0.97") and params["timeInForce"] == "GTC"
        client = params["newClientOrderId"]
        assert not self.orders, "second placement while the first is still open"
        row = dict(symbol=params["symbol"], clientOrderId=client, orderId=9230, origQty=params["quantity"],
                   executedQty="0", price=params.get("price", "0"), side="SELL", type=self.order_type,
                   stopPrice=params["stopPrice"], timeInForce=params.get("timeInForce", "GTC"),
                   status="NEW", transactTime=time.time_ns() // 1_000_000)
        self.orders[client] = (row, [])
        return 200, dict(row, fills=[])

    def trade_at(self, price):
        with self.lock:
            row, trades = next(iter(self.orders.values()))
            if row["status"] != "NEW":
                return
            if price <= Decimal(row["stopPrice"]):
                self.triggered = True
            if not self.triggered:
                return
            if self.order_type == "STOP_LOSS_LIMIT" and price < Decimal(row["price"]):
                return
            row["executedQty"] = row["origQty"]
            row["status"] = "FILLED"
            trades.append(dict(id=12345, time=time.time_ns() // 1_000_000, orderId=row["orderId"],
                               symbol=row["symbol"], qty=row["origQty"], price=str(price), side="SELL",
                               isBuyer=False, commission="0.0001", commissionAsset="USDT",
                               quoteQty=str(price * Decimal(row["origQty"]))))
