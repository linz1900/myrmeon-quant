"""Loopback-only Spot peer for the PostgreSQL tail-loss test. No account access."""

from decimal import Decimal
import hashlib
import json
from pathlib import Path
import secrets
import sys
import threading
import time

from peer import NativePeer


class RestingPeer(NativePeer):
    expected_tif = "GTC"

    def inventory(self, path, params, accepted):
        """One real accepted B plus independently seeded historical controls."""
        stage = (self.directory / "scan-mode").read_text(encoding="ascii")
        lost = dict(accepted, orderListId=-1)
        lost["updateTime"] = lost.pop("transactTime")
        steps = ["gap", "complete", "timeout", "recovered", "unknown", "later", "partial"]
        stamp = lost["updateTime"] + steps.index(stage)
        rows = [
            lost,
            dict(lost, orderId=9101, clientOrderId="acct.run-2"),
            dict(lost, orderId=9102, clientOrderId="acct.run-3"),
            dict(lost, orderId=9201, clientOrderId="acct.run-3"),
            dict(lost, orderId=9202, clientOrderId="acct.run-2", side="SELL", origQty="2"),
        ]
        if stage == "unknown":
            rows.append(dict(lost, orderId=None, clientOrderId="acct.run-2"))
        balances = [dict(asset="USDT", free="9499.9", locked="400"),
                    dict(asset="BTC", free="4", locked="2")]
        if stage == "partial":
            # No trade ID is supplied. A status update alone cannot post a fill.
            rows[3].update(executedQty="0.2", status="PARTIALLY_FILLED", updateTime=stamp)
            balances = [dict(asset="USDT", free="9499.88", locked="380"),
                        dict(asset="BTC", free="4.2", locked="2")]
        if path.endswith("/account"):
            return 200, dict(uid=7819, accountType="SPOT", canTrade=True,
                             makerCommission=10, takerCommission=10,
                             openOrderCount=len(rows), openOrdersComplete=True,
                             updateTime=stamp, nextCursor=None,
                             balances=balances)
        cursor = params.get("cursor")
        assert cursor in {None, "two"}
        if cursor and stage == "gap":
            return 503, {"code": -1007, "msg": "fixture page unavailable"}
        return 200, dict(orders=rows[3:] if cursor else rows[:3], cursor=cursor,
                         nextCursor=None if cursor else "two", updateTime=stamp)

    def route(self, method, path, params):
        if method == "GET" and path in {"/api/v3/openOrders", "/api/v3/account"}:
            assert not ({"symbol", "orderId", "origClientOrderId"} & params.keys())
            rows = [row for row, _ in self.orders.values()]
            if (self.directory / "scan-mode").exists():
                assert len(rows) == 1
                return self.inventory(path, params, rows[0])
            if path.endswith("/openOrders"):
                result = []
                for row in rows:
                    order = dict(row, orderListId=-1)
                    order["updateTime"] = order.pop("transactTime")
                    result.append(order)
                return 200, result
            assert len(rows) == 1
            # Closed synthetic account. The historical A buy cost 200 plus
            # 0.2 commission. Only B's 100 principal is locked at this cut.
            return 200, dict(uid=7819, accountType="SPOT", canTrade=True,
                             makerCommission=10, takerCommission=10,
                             openOrderCount=len(rows), openOrdersComplete=True,
                             updateTime=rows[0]["transactTime"], nextCursor=None,
                             balances=[dict(asset="USDT", free="9699.8", locked="100"),
                                       dict(asset="BTC", free="7", locked="0")])
        status, body = super().route(method, path, params)
        if method == "POST" and status == 200:
            # A resting order has no native trades and no terminal status.
            row = dict(body, status="NEW", executedQty="0")
            del row["fills"]
            self.orders[row["clientOrderId"]] = (row, [])
            return 200, dict(row, fills=[])
        return status, body

    def handle(self, handler):
        if handler.command == "POST" and self.hold_reply:
            # NativePeer has validated TLS request fields, stored the order, and
            # closed its tape file by the time it calls send_response.
            def withhold(*_):
                (self.directory / "reply-held").touch()
                self.finished.wait(45)
                raise ConnectionAbortedError("writer died before the first response byte")

            handler.send_response = withhold
        try:
            super().handle(handler)
        except ConnectionAbortedError:
            if not self.hold_reply:
                raise


class CancelPeer(RestingPeer):
    """Single resting Spot order. The receipt on tape never reaches the writer."""

    def __init__(self, keys, root, mode):
        if mode not in {"canceled", "missing", "open", "alias", "trade-gap"}:
            raise ValueError("invalid cancel-mode")
        self.mode = mode
        self.outcome = "canceled" if mode in {"alias", "trade-gap"} else mode
        self.delete_seen = False
        self.cancel_time = None
        super().__init__("SPOT", keys, root)

    def handle(self, handler):
        if handler.command == "DELETE":
            # Count attempts even if authentication or parameter parsing fails.
            with self.lock:
                if self.delete_seen:
                    (self.directory / "duplicate-delete").touch()
                self.delete_seen = True
            send = handler.send_response

            def withhold(status, *args):
                if status != 200:
                    return send(status, *args)
                # NativePeer has closed peer.jsonl and released the route lock.
                (self.directory / "cancel-held").touch()
                self.finished.wait()
                raise ConnectionAbortedError("cancel reply withheld")

            handler.send_response = withhold
        try:
            super().handle(handler)
        except ConnectionAbortedError:
            if handler.command != "DELETE":
                raise

    def route(self, method, path, params):
        if method == "POST":
            assert not self.orders
            assert params["side"] == "BUY"
            assert Decimal(params["quantity"]) == 1 and Decimal(params["price"]) == 100
            return super().route(method, path, params)
        assert len(self.orders) == 1
        row, _ = next(iter(self.orders.values()))
        original = row["clientOrderId"]
        if method == "DELETE":
            assert path == "/api/v3/order" and self.cancel_time is None
            assert params["symbol"] == row["symbol"] and row["orderId"] == 9001
            assert params["origClientOrderId"] == original
            assert params.get("orderId", "9001") == "9001"
            digest = hashlib.sha256(f"myrmeon:binance:cancel:{original}".encode()).hexdigest()
            alias = params["newClientOrderId"]
            assert alias == "cx" + digest[:30] and alias != original
            self.cancel_time = max(row["transactTime"] + 1, time.time_ns() // 1_000_000)
            if self.outcome == "canceled":
                self.renamed[original] = alias
            return 200, dict(receipt=True, orderId=9001, origClientOrderId=original,
                             clientOrderId=alias, mode=self.mode)

        assert method == "GET"
        outcome = self.outcome if self.cancel_time is not None else "open"
        order = dict(row, orderListId=-1)
        order["updateTime"] = order.pop("transactTime")
        if outcome == "canceled":
            order.update(status="CANCELED", clientOrderId=self.renamed[original],
                         updateTime=self.cancel_time)
        if path == "/api/v3/order":
            assert params["symbol"] == row["symbol"]
            assert "orderId" in params or "origClientOrderId" in params
            if (outcome == "missing" or params.get("orderId", "9001") != "9001"
                    or params.get("origClientOrderId", order["clientOrderId"]) != order["clientOrderId"]):
                return 400, {"code": -2013, "msg": "Order does not exist"}
            return 200, order
        if path == "/api/v3/myTrades":
            assert params["orderId"] == "9001"
            if self.cancel_time is not None and self.mode == "trade-gap":
                return 503, {"code": -1007, "msg": "fixture trade history unavailable"}
            return super().route(method, path, params)
        assert not ({"symbol", "orderId", "origClientOrderId"} & params.keys())
        active = [order] if outcome == "open" else []
        if path == "/api/v3/openOrders":
            return 200, active
        assert path == "/api/v3/account"
        # Historical buy cost 200 plus 0.2 commission. Missing status leaves
        # the principal locked even though the open-order scan omits the row.
        free, locked = ("9799.8", "0") if outcome == "canceled" else ("9699.8", "100")
        return 200, dict(uid=7819, accountType="SPOT", canTrade=True,
                         makerCommission=10, takerCommission=10,
                         openOrderCount=len(active), openOrdersComplete=True,
                         updateTime=self.cancel_time or order["updateTime"], nextCursor=None,
                         balances=[dict(asset="USDT", free=free, locked=locked),
                                   dict(asset="BTC", free="7", locked="0")])


def main(root, domain, hold):
    keys = dict(account_scope="acct-sim", account_uid=7819, api_key="fixture-" + secrets.token_hex(8),
                hmac_secret="fixture-" + secrets.token_hex(24))
    (root / "fixture.json").write_text(json.dumps(keys), encoding="utf-8")
    mode = root / "cancel-mode"
    if mode.exists():
        peer = CancelPeer(keys, root, mode.read_text(encoding="ascii").strip())
        peer.hold_reply = False
    else:
        peer = RestingPeer("SPOT", keys, root)
        peer.hold_reply = hold
    peer.finished = threading.Event()
    try:
        service = dict(
            mode="LIVE_CONTROLLED", bind="127.0.0.1:0", token="fixture", control_token="fixture-control",
            boot_file=str(root / "boot"), timeline="tl-core-recovery", logical_run="run-1",
            domain=dict(domain_id="dom-sim", risk_domain=domain, account="acct-sim",
                        venue="binance", product="SPOT", instrument="BTCUSDT"),
            base="BTC", quote="USDT", fee_bps=10, risk_contract_version="risk/1",
            limits=dict(max_order_notional="10000", min_order_notional="1",
                        max_in_flight_notional="20000", max_open_orders=8, price_band_bps=10000),
            capital=dict(policy="FIXED_CAPITAL", cap="10000"),
            client_namespace="acct.run", order_deadline_ns=5_000_000_000,
            balances={"USDT": "10000", "BTC": "5"},
            allocations=[dict(strategy="s1", asset="USDT", amount="6000")],
            inventory=[dict(strategy="s1", asset="BTC", qty="1", cost="100")],
            venue=dict(adapter="BINANCE_NATIVE_LOOPBACK", addr=peer.address, timeout_ms=60000,
                       fixture_credentials=str(root / "fixture.json"),
                       ca_der=str(Path(__file__).resolve().with_name("ca.der"))),
            journal=dict(addr="127.0.0.1:0", token="unused"),
            ready_file=str(root / "ready"), status_file=str(root / "status"),
            stop_file=str(root / "stop"),
            market_sources=[dict(venue="binance", product="SPOT", instrument="BTCUSDT",
                                 authorized_scope="data:controlled:read",
                                 channels=["BOOK_SNAPSHOT", "OBSERVATION"])],
        )
        if (root / "scan-mode").exists():
            service["allocations"].append(dict(strategy="desk-tickets", asset="USDT", amount="1000"))
        (root / "service.json").write_text(json.dumps(service), encoding="utf-8")
        (root / "ready").touch()
        sys.stdin.readline()  # Parent closes its pipe after both restores.
    finally:
        peer.finished.set()
        peer.close()
        (root / "fixture.json").unlink()


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2], sys.argv[3] == "hold")
