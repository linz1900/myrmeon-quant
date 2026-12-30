"""Single synthetic Spot GTC buy on the supervised loopback HTTPS peer."""

from hashlib import sha256
from threading import Event
from time import time_ns

from check_owner_reuse import Peer


class _DropReply(Exception):
    """Close the fixture socket without emitting an HTTP status line."""


class OwnerCancelPeer(Peer):
    """Wait for held, kill the supervisor tree, then call abort_reply before restart."""

    def __init__(self, product, credentials, directory, *, mode, **kwargs):
        if product != "SPOT" or not all(credentials[k].startswith("fixture-")
                                        for k in ("api_key", "hmac_secret")):
            raise ValueError("only synthetic supervised Spot credentials are supported")
        if mode not in {"canceled", "open", "missing", "trade-gap", "post-open", "post-canceled"}:
            raise ValueError("unknown peer mode")
        self.mode = mode
        self.held_method = "POST" if mode.startswith("post-") else "DELETE"
        self.held = Event()
        self._abort = Event()
        self._dropped = Event()
        self.post_attempts = self.delete_attempts = 0
        self.original = self.alias = None
        self.outcome = "empty"
        self.revealed = False
        self.updated_ms = time_ns() // 1_000_000
        super().__init__(product, credentials, directory, **kwargs)

    def handle(self, handler):
        method = handler.command
        # Include rejected and unauthenticated attempts in duplicate detection.
        with self.lock:
            if method == "POST":
                self.post_attempts += 1
            elif method == "DELETE":
                self.delete_attempts += 1
        send = handler.send_response

        def intercept(status, *args):
            # NativePeer has authenticated, routed, closed peer.jsonl and released
            # its lock. No response bytes have been queued at this point.
            selected = method == self.held_method and status == 200
            if selected:
                self.held.set()
            elif method != "GET" or not self._write_received() or self._abort.is_set():
                return send(status, *args)
            # A concurrent monitor must not learn the result before the crash.
            self._abort.wait()
            handler.close_connection = True
            raise _DropReply

        handler.send_response = intercept
        try:
            super().handle(handler)
        except _DropReply:
            if method == self.held_method:
                self._dropped.set()

    def _write_received(self):
        return self.original is not None if self.held_method == "POST" else self.alias is not None

    def abort_reply(self):
        self._abort.set()
        if self.held.is_set() and not self._dropped.wait(5):
            raise TimeoutError("held fixture writer did not exit")

    def close(self):
        self._abort.set()
        super().close()

    def reveal_canceled(self):
        """Restore signed visibility after the second owner exits, without another send."""
        with self.lock:
            if (self.mode not in {"missing", "trade-gap"} or self.revealed
                    or not self._dropped.is_set() or self.alias is None):
                raise ValueError("no withheld cancellation evidence")
            self.revealed = True
            self._set_canceled()

    def _set_canceled(self):
        self.outcome = "canceled"
        self.renamed[self.original] = self.alias
        self.orders[self.original][0]["status"] = "CANCELED"
        self.cancelled.set()

    def holdings(self):
        # A missing status does not establish release of the principal.
        free, locked = ("9900", "100") if self.outcome in {"open", "missing"} else ("10000", "0")
        return [dict(asset="USDT", free=free, locked=locked), dict(asset="BTC", free="0", locked="0")]

    def facts(self):
        with self.lock:
            cash = self.holdings()[0]
            return dict(mode=self.mode, held_method=self.held_method, held=self.held.is_set(),
                        dropped=self._dropped.is_set(), post_attempts=self.post_attempts,
                        delete_attempts=self.delete_attempts, original=self.original, alias=self.alias,
                        order_id=self.orders[self.original][0]["orderId"] if self.original else None,
                        outcome=self.outcome, revealed=self.revealed, updated_ms=self.updated_ms,
                        free=cash["free"], locked=cash["locked"],
                        all_authenticated=all(event["authenticated"] for event in self.tape))

    def _order(self):
        row, _ = self.orders[self.original]
        order = dict(row, orderListId=-1, updateTime=self.updated_ms)
        del order["transactTime"]
        order["clientOrderId"] = self.renamed.get(self.original, self.original)
        return order

    def route(self, method, path, params):
        if method == "GET" and path in {"/api/v3/account", "/api/v3/openOrders"}:
            assert not {"symbol", "orderId", "origClientOrderId"} & params.keys()
            active = [self._order()] if self.outcome == "open" else []
            if path == "/api/v3/openOrders":
                return 200, active
            return 200, dict(uid=7819, accountType="SPOT", canTrade=True, balances=self.holdings(),
                             makerCommission=10, takerCommission=10, updateTime=self.updated_ms,
                             openOrderCount=len(active), openOrdersComplete=True, nextCursor=None)

        assert params["symbol"] == "BTCUSDT"
        if method == "GET" and path == "/api/v3/account/commission":
            return super().route(method, path, params)
        if method == "POST":
            assert path == "/api/v3/order" and not self.orders and params["newClientOrderId"]
            assert params["side"] == "BUY" and params["type"] == "LIMIT" and params["timeInForce"] == "GTC"
            assert params["quantity"] == "1" and params["price"] == "100" and params["newOrderRespType"] == "FULL"
            assert not {"reduceOnly", "closePosition", "positionSide"} & params.keys()
            status, ack = super().route(method, path, params)
            self.original = ack["clientOrderId"]
            self.updated_ms = ack["transactTime"]
            self.outcome = "open"
            if self.mode == "post-canceled":
                # Venue-side cancellation after acceptance. No client DELETE.
                self.outcome = "canceled"
                self.orders[self.original][0]["status"] = "CANCELED"
                self.updated_ms += 1
            return status, ack

        assert self.original is not None
        if method == "DELETE":
            assert path == "/api/v3/order" and self.held_method == "DELETE" and self.alias is None
            assert params["origClientOrderId"] == self.original and params.get("orderId", "9001") == "9001"
            digest = sha256(f"myrmeon:binance:cancel:{self.original}".encode()).hexdigest()
            assert params["newClientOrderId"] == "cx" + digest[:30] != self.original
            self.alias = params["newClientOrderId"]
            self.updated_ms = max(self.updated_ms + 1, time_ns() // 1_000_000)
            self.outcome = "canceled" if self.mode == "trade-gap" else self.mode
            if self.outcome == "canceled":
                self._set_canceled()
            # This receipt is only recorded on the peer tape, never delivered.
            return 200, dict(receipt=True, orderId=9001, origClientOrderId=self.original,
                             clientOrderId=self.alias, mode=self.mode)

        assert method == "GET"
        if path == "/api/v3/order":
            order = self._order()
            assert "orderId" in params or "origClientOrderId" in params
            if (self.outcome == "missing" or params.get("orderId", "9001") != "9001"
                    or params.get("origClientOrderId", order["clientOrderId"]) != order["clientOrderId"]):
                return 400, dict(code=-2013, msg="Order does not exist")
            return 200, order
        assert path == "/api/v3/myTrades"
        assert params["orderId"] == "9001" and params["fromId"] == "0" and params["limit"] == "1000"
        if self.mode == "trade-gap" and self.alias is not None and not self.revealed:
            return 503, dict(code=-1007, msg="fixture trade history unavailable")
        return 200, []
