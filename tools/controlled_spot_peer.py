"""Loopback-only Spot peers for independent order acceptance.

Use with contextlib.closing. NativePeer validates the signed query and TLS,
then logs each authenticated request and its actual response to peer.jsonl.
The peer derives its balances, anonymous open orders and execution history
from received orders. It has no access to Service state, grants or receipts.
"""
from decimal import Decimal
from pathlib import Path
import sys
from threading import Event
import time
from urllib.parse import parse_qs, urlsplit

TLS = Path(__file__).resolve().parents[1] / "native/myrmeon-runtime/tests/binance_fixture"
sys.path.insert(0, str(TLS))
from peer import NativePeer

SYMBOLS = ("BTCUSDT", "ETHUSDT")
UID = 7819


def require(condition):
    if not condition:
        raise ValueError("invalid controlled request")


def now_ms():
    return time.time_ns() // 1_000_000


def decimal(value):
    return format(Decimal(value).normalize(), "f")


class SpotPeer(NativePeer):
    chunk_get = False

    def __init__(self, keys, lane, opening="10000"):
        require(keys["api_key"].startswith("fixture-") and keys["hmac_secret"].startswith("fixture-"))
        require(lane.is_dir() and not (lane / "peer.jsonl").exists())
        self.opening = Decimal(opening)
        self.writes = []
        self.fault = None
        self.cut = None
        self.bids = Event()
        self.counted = Event()
        super().__init__("SPOT", keys, lane, quote_commission=True)

    def hold_bid_response(self, params):
        return params.get("symbol") == ["BTCUSDT"]

    def handle(self, handler):
        if handler.command != "GET":
            with self.lock:
                # Count even an invalid attempt. Never retain the signature.
                params = parse_qs(urlsplit(handler.path).query)
                self.writes.append({k: v[0] for k, v in params.items() if k != "signature"})
                wait_for_bids = self.hold_bid_response(params)
            if wait_for_bids:
                # Delay responses outside the tape lock until both writes have
                # arrived. The first UNKNOWN would otherwise fence the second.
                respond = handler.send_response

                def after_bids(*args, **kwargs):
                    self.bids.wait(4)
                    return respond(*args, **kwargs)

                handler.send_response = after_bids
        super().handle(handler)

    def place(self, params):
        client = params["newClientOrderId"]
        require(client and client not in self.submitted)
        index = len(self.orders)
        sequence = (("ETHUSDT", "BUY"), ("BTCUSDT", "BUY"),
                    ("BTCUSDT", "BUY"), ("ETHUSDT", "SELL"))
        require(index < len(sequence) and sequence[index] == (params["symbol"], params["side"]))
        tif = "IOC" if index == 0 and getattr(self, "ioc", False) else "GTC"
        require(params["type"] == "LIMIT" and params["timeInForce"] == tif
                and params["newOrderRespType"] == "FULL"
                and Decimal(params["quantity"]) == Decimal("0.1") and Decimal(params["price"]) == 100)
        self.submitted.add(client)
        at = now_ms()
        order = dict(symbol=params["symbol"], side=params["side"], orderId=700 + index,
                     orderListId=-1, clientOrderId=client, origQty="0.1", price="100",
                     executedQty="0" if index else "0.1", cummulativeQuoteQty="0" if index else "10",
                     type="LIMIT", timeInForce=tif, status="NEW" if index else "FILLED",
                     updateTime=at, transactTime=at)
        trades, fills = [], []
        if not index:
            trades.append(dict(symbol=order["symbol"], orderId=order["orderId"], id=800, price="100",
                               qty="0.1", quoteQty="10", commission="0.01", commissionAsset="USDT",
                               isBuyer=True, time=at))
            fills.append(dict(price="100", qty="0.1", tradeId=800, commission="0.01", commissionAsset="USDT"))
        self.orders[client] = order, trades
        if index in (1, 2):
            if index == 2:
                self.bids.set()
            return 503, dict(code=-1007, msg="Execution status unknown")
        return 200, dict(order, fills=fills)

    def balances(self, fault):
        cash, locked, eth, held = self.opening, Decimal(0), Decimal(0), Decimal(0)
        for row, trades in self.orders.values():
            for trade in trades:
                cash -= Decimal(trade["quoteQty"])
                eth += Decimal(trade["qty"])
                if trade["commissionAsset"] == "ETH":
                    eth -= Decimal(trade["commission"])
                else:
                    require(trade["commissionAsset"] == "USDT")
                    cash -= Decimal(trade["commission"])
            if row["status"] == "NEW":
                if row["side"] == "BUY":
                    locked += Decimal(row["price"]) * Decimal(row["origQty"])
                else:
                    held += Decimal(row["origQty"])
        if fault == "shared":
            cash -= Decimal("0.01")
        return [dict(asset="USDT", free=decimal(cash - locked), locked=decimal(locked)),
                dict(asset="BTC", free="0", locked="0"),
                dict(asset="ETH", free=decimal(eth - held), locked=decimal(held))]

    def opens(self):
        return [{key: value for key, value in row.items()
                 if key not in {"clientOrderId", "transactTime", "cummulativeQuoteQty"}}
                for row, _ in self.orders.values() if row["status"] == "NEW"]

    def trades(self, symbol):
        return [t for row, trades in self.orders.values() if row["symbol"] == symbol for t in trades]

    def route(self, method, path, params):
        if method == "POST" and path == "/api/v3/order":
            return self.place(params)
        require(method == "GET")
        phase = params.get("controlledHistory")
        require(phase in (None, "begin", "counted", "end"))
        fault = self.fault if phase else None
        if phase == "begin":
            require(path == "/api/v3/account")
            self.cut = now_ms() - (2000 if fault == "stale" else 0)
        if phase:
            require(self.cut is not None)
        envelope = dict(uid=UID + int(fault == "uid"), updateTime=self.cut, nextCursor=None)
        if path == "/api/v3/account":
            wallet = dict(uid=UID, accountType="SPOT", balances=self.balances(fault))
            if phase:
                require(phase in ("begin", "end"))
                wallet.update(envelope)
                wallet.update(makerCommission=10, takerCommission=10, openOrdersComplete=True,
                              openOrderCount=len(self.opens()), historyFromId=0,
                              tradeCounts={symbol: len(self.trades(symbol)) for symbol in SYMBOLS})
                if phase == "end":
                    self.cut = None
                    self.counted.set()
            else:
                wallet.update(canTrade=True, updateTime=now_ms())
            return 200, wallet
        if path == "/api/v3/openOrders":
            opens = self.opens()
            return 200, dict(envelope, cursor=None, orders=opens) if phase else opens
        symbol = params["symbol"]
        require(symbol in SYMBOLS)
        if path == "/api/v3/account/commission":
            return 200, dict(symbol=symbol, discount=dict(enabledForAccount=fault == "fees",
                                                         enabledForSymbol=fault == "fees"))
        if path == "/api/v3/order":
            if symbol == "BTCUSDT":
                return 503, dict(code=-1007, msg="No attributable binding")
            for row, _ in self.orders.values():
                if row["symbol"] == symbol and (params.get("origClientOrderId") == row["clientOrderId"]
                                                or params.get("orderId") == str(row["orderId"])):
                    return 200, row
        if path == "/api/v3/myTrades":
            rows = self.trades(symbol)
            if phase:
                require(params["fromId"] == "0" and params["limit"] == "1000")
                return 200, dict(envelope, symbol=symbol, fromId=0, limit=1000,
                                 trades=[] if fault == "missing" else rows)
            return 200, [t for t in rows if t["id"] >= int(params.get("fromId", 0))
                         and params.get("orderId", str(t["orderId"])) == str(t["orderId"])]
        return 400, dict(code=-1100, msg="Unsupported local read")


class NativeSpotPeer(SpotPeer):
    """Ordinary account, order and trade arrays. No counted-history extension."""

    def __init__(self, keys, lane, *, extended=False, ioc=False, base_fee=False, opening="10000"):
        self.base_fee = base_fee
        self.extended = extended
        self.ioc = ioc
        self.symbols = (*SYMBOLS, "LTCUSDT") if extended else SYMBOLS
        self.updated = now_ms()
        super().__init__(keys, lane, opening)

    def place(self, params):
        if len(self.orders) == 3 and self.extended:
            require(params["symbol"] == "ETHUSDT" and params["side"] == "SELL"
                    and params["type"] == "LIMIT" and params["timeInForce"] == "GTC"
                    and params["newOrderRespType"] == "FULL"
                    and Decimal(params["quantity"]) == Decimal("0.04") and Decimal(params["price"]) == 105)
            client = params["newClientOrderId"]
            require(client and client not in self.submitted)
            self.submitted.add(client)
            self.updated = now_ms()
            row = dict(symbol="ETHUSDT", side="SELL", orderId=703, orderListId=-1, clientOrderId=client,
                       origQty="0.04", price="105", executedQty="0", cummulativeQuoteQty="0",
                       type="LIMIT", timeInForce="GTC", status="NEW",
                       updateTime=self.updated, transactTime=self.updated)
            self.orders[client] = row, []
            return 200, dict(row, fills=[])
        response = super().place(params)
        row, trades = self.orders[params["newClientOrderId"]]
        self.updated = row["updateTime"]
        if len(self.orders) == 1 and self.extended:
            initial, = trades
            trades[:] = [dict(initial, price="99", qty="0.06", quoteQty="5.94", commission="0.00594"),
                         dict(initial, id=801, qty="0.04", quoteQty="4", commission="0.004")]
            if self.base_fee:
                for trade in trades:
                    trade.update(commission=decimal(Decimal(trade["qty"]) / 1000), commissionAsset="ETH")
            row["cummulativeQuoteQty"] = "9.94"
            return 200, dict(row, fills=[dict(tradeId=t["id"], price=t["price"], qty=t["qty"],
                                              commission=t["commission"], commissionAsset=t["commissionAsset"])
                                         for t in trades])
        return response

    def balances(self, fault):
        result = super().balances(fault)
        if self.extended:
            result.append(dict(asset="LTC", free="0", locked="0"))
        return result

    def disputed(self, order):
        return order["symbol"] == "BTCUSDT"

    def history(self):
        for row, _ in self.orders.values():
            if self.fault == "joint-omission" and row["status"] == "FILLED":
                continue
            order = dict(row)
            order["time"] = order.pop("transactTime")
            if self.disputed(order):
                if self.fault == "unknown-originals":
                    continue
                # The peer can prove open terms. It cannot supply the original
                # client binding after the simulated loss.
                order["clientOrderId"] = "external-" + str(order["orderId"])
            yield order

    @staticmethod
    def page(items, cursor, key, params):
        limit = int(params["limit"])
        require(0 < limit <= 1000)
        if cursor not in params:
            return items[-limit:]
        start = int(params[cursor])
        return [row for row in items if row[key] >= start][:limit]

    def route(self, method, path, params):
        require("controlledHistory" not in params)
        if method != "GET":
            return super().route(method, path, params)
        if path == "/api/v3/account":
            updated = self.updated if self.fault != "stale" else self.updated - 2000
            return 200, dict(uid=UID + int(self.fault == "uid"), updateTime=updated,
                             accountType="SPOT", canTrade=True, makerCommission=10, takerCommission=10,
                             balances=self.balances(self.fault))
        if path in ("/api/v3/openOrderList", "/api/v3/allOrderList"):
            return 200, []
        if path == "/api/v3/openOrders":
            return 200, [row for row in self.history() if row["status"] in ("NEW", "PARTIALLY_FILLED")
                         and row["symbol"] == params.get("symbol", row["symbol"])]
        symbol = params["symbol"]
        require(symbol in self.symbols)
        if path == "/api/v3/account/commission":
            zero = dict(maker="0", taker="0", buyer="0", seller="0")
            return 200, dict(symbol=symbol, standardCommission=dict(zero, maker="0.001", taker="0.001"),
                             specialCommission=zero, taxCommission=zero,
                             discount=dict(enabledForAccount=self.fault == "fees",
                                           enabledForSymbol=self.fault == "fees"))
        if path == "/api/v3/allOrders":
            orders = [row for row in self.history() if row["symbol"] == symbol]
            return 200, self.page(orders, "orderId", "orderId", params)
        if path == "/api/v3/myTrades" and "orderId" not in params:
            trades = self.trades(symbol)
            if self.fault in ("missing", "joint-omission"):
                trades = []
            if self.fault == "third":
                trades = [dict(t, commissionAsset="BNB") for t in trades]
            return 200, self.page(trades, "fromId", "id", params)
        return super().route(method, path, params)


class DisputeSpotPeer(NativeSpotPeer):
    """One verified purchase, two anonymous bids, then observable native limits.

    The driver supplies fills by original client ID. Only signed order/trade
    reads expose them. Repeated reads return the same trade IDs and amounts.
    """

    def __init__(self, keys, lane, *, inventory="BTCUSDT", symbols=("BTCUSDT",),
                 opening="10000", ioc=False, base_fee=False):
        symbols = tuple(symbols)
        require(len(set(symbols)) == len(symbols) and set(symbols) <= set(SYMBOLS)
                and {"BTCUSDT", inventory} <= set(symbols))
        self.inventory = inventory
        self.unknown = set()
        self.next_partial = None
        self.next_trade = 800
        super().__init__(keys, lane, opening=opening, ioc=ioc, base_fee=base_fee)
        self.symbols = symbols

    def hold_bid_response(self, params):
        # Do not stall the first reconciled BTC purchase on a singleton.
        return len(self.writes) in (2, 3)

    def disputed(self, order):
        return order["clientOrderId"] in self.unknown

    def _order(self, client, symbol, side, qty, price, tif):
        require(client and client not in self.orders and symbol in self.symbols
                and side in ("BUY", "SELL") and tif in ("GTC", "IOC")
                and qty.is_finite() and qty > 0 and price.is_finite() and price > 0)
        at = now_ms()
        return dict(symbol=symbol, side=side, orderId=700 + len(self.orders), orderListId=-1,
                    clientOrderId=client, origQty=decimal(qty), price=decimal(price),
                    executedQty="0", cummulativeQuoteQty="0", type="LIMIT", timeInForce=tif,
                    status="NEW", updateTime=at, transactTime=at)

    def _execute(self, row, qty, price, at):
        buy = row["side"] == "BUY"
        limit = Decimal(row["price"])
        filled = Decimal(row["executedQty"]) + qty
        require(row["status"] in ("NEW", "PARTIALLY_FILLED") and 0 < qty
                and filled <= Decimal(row["origQty"]) and price > 0
                and (price <= limit if buy else price >= limit))
        quote = price * qty
        fee = (qty if self.base_fee else quote) / 1000
        asset = row["symbol"].removesuffix("USDT") if self.base_fee else "USDT"
        trade = dict(symbol=row["symbol"], orderId=row["orderId"], id=self.next_trade,
                     price=decimal(price), qty=decimal(qty), quoteQty=decimal(quote),
                     commission=decimal(fee), commissionAsset=asset, isBuyer=buy, time=at)
        self.next_trade += 1
        # Replace the row so a later execution cannot change a prior receipt.
        updated = dict(row, updateTime=at, executedQty=decimal(filled),
                       cummulativeQuoteQty=decimal(Decimal(row["cummulativeQuoteQty"]) + quote),
                       status="FILLED" if filled == Decimal(row["origQty"]) else "PARTIALLY_FILLED")
        return updated, trade

    def place(self, params):
        index = len(self.orders)
        client, symbol, side = params["newClientOrderId"], params["symbol"], params["side"]
        qty, price, tif = Decimal(params["quantity"]), Decimal(params["price"]), params["timeInForce"]
        require(params["type"] == "LIMIT" and params["newOrderRespType"] == "FULL"
                and not {"reduceOnly", "closePosition", "positionSide", "quoteOrderQty"}.intersection(params))
        row = self._order(client, symbol, side, qty, price, tif)
        if index < 3:
            require(symbol == (self.inventory if index == 0 else "BTCUSDT")
                    and side == "BUY" and qty == Decimal("0.1") and price == 100
                    and tif == ("IOC" if index == 0 and self.ioc else "GTC"))
            execute = qty if index == 0 else Decimal(0)
        elif self.next_partial is not None:
            execute = Decimal(self.next_partial)
            require(0 <= execute <= qty)
            self.next_partial = None
        else:
            execute = qty / 2 if tif == "IOC" else Decimal(0)
        trades = []
        if execute:
            row, trade = self._execute(row, execute, price, row["transactTime"])
            trades.append(trade)
        if tif == "IOC" and execute < qty:
            row["status"] = "EXPIRED"
        self.submitted.add(client)
        self.orders[client] = row, trades
        self.updated = row["updateTime"]
        if index in (1, 2):
            self.unknown.add(client)
            if index == 2:
                self.bids.set()
            return 503, dict(code=-1007, msg="Execution status unknown")
        return 200, dict(row, fills=[dict(tradeId=t["id"], price=t["price"], qty=t["qty"],
                                         commission=t["commission"], commissionAsset=t["commissionAsset"])
                                     for t in trades])

    def fill(self, client, qty, price=None):
        """Execute another piece once. A repeated lookup is a duplicate observation."""
        with self.lock:
            row, trades = self.orders[client]
            row, trade = self._execute(row, Decimal(qty), Decimal(row["price"] if price is None else price),
                                       now_ms())
            self.orders[client] = row, [*trades, trade]
            self.updated = row["updateTime"]
            return dict(trade)

    def manual(self, symbol, side, qty, price):
        """Model an existing external order without fabricating a peer request."""
        with self.lock:
            require(self.bids.is_set())
            client = "manual-" + str(700 + len(self.orders))
            row = self._order(client, symbol, side, Decimal(qty), Decimal(price), "GTC")
            self.orders[client] = row, []
            self.updated = row["updateTime"]
            return client

    def balances(self, fault):
        total = {"USDT": self.opening, **{s.removesuffix("USDT"): Decimal(0) for s in self.symbols}}
        locked = dict.fromkeys(total, Decimal(0))
        for row, trades in self.orders.values():
            base = row["symbol"].removesuffix("USDT")
            for trade in trades:
                sign = 1 if trade["isBuyer"] else -1
                total[base] += sign * Decimal(trade["qty"])
                total["USDT"] -= sign * Decimal(trade["quoteQty"])
                total[trade["commissionAsset"]] -= Decimal(trade["commission"])
            if row["status"] in ("NEW", "PARTIALLY_FILLED"):
                remaining = Decimal(row["origQty"]) - Decimal(row["executedQty"])
                if row["side"] == "BUY":
                    locked["USDT"] += remaining * Decimal(row["price"])
                else:
                    locked[base] += remaining
        if fault == "shared":
            total["USDT"] -= Decimal("0.01")
        return [dict(asset=asset, free=decimal(balance - locked[asset]), locked=decimal(locked[asset]))
                for asset, balance in total.items()]

    def trades(self, symbol):
        # Fills from older orders may arrive after a younger order has traded.
        return sorted(super().trades(symbol), key=lambda trade: trade["id"])

    def route(self, method, path, params):
        require("controlledHistory" not in params)
        if method == "GET" and path == "/api/v3/order":
            symbol = params["symbol"]
            require(symbol in self.symbols and ("origClientOrderId" in params or "orderId" in params))
            for row in self.history():
                if (symbol == row["symbol"]
                        and params.get("origClientOrderId", row["clientOrderId"]) == row["clientOrderId"]
                        and params.get("orderId", str(row["orderId"])) == str(row["orderId"])):
                    return 200, row
            return 503, dict(code=-1007, msg="No attributable binding")
        if (method == "GET" and path == "/api/v3/allOrders"
                and self.fault == "missing-page" and params.get("symbol") == "ETHUSDT"):
            return 503, dict(code=-1007, msg="History page unavailable")
        return super().route(method, path, params)
