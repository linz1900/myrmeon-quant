"""Independent Binance HTTPS peer. Only loopback, Python stdlib crypto and synthetic accounts."""
import hashlib
import hmac
import json
import ssl
import threading
import time
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit


class NativePeer:
    def __init__(self, product, credentials, directory, hold_for_cancel=False, quote_commission=False, full_third=False):
        self.full_third = full_third
        self.quote_commission = quote_commission
        self.product = product
        self.credentials = credentials
        self.directory = directory
        self.orders = {}
        self.submitted = set()
        self.tape = []
        self.lock = threading.Lock()
        self.hold_for_cancel = hold_for_cancel
        self.cancelled = threading.Event()
        self.release_status = threading.Event()
        self.release_trades = threading.Event()
        self.held_trade_read = threading.Event()
        self.renamed = {}
        peer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                peer.handle(self)

            def do_POST(self):
                peer.handle(self)

            def do_DELETE(self):
                peer.handle(self)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        root = Path(__file__).resolve().parent
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(root / "localhost.pem", root / "localhost-test-key.pem")
        self.server.socket = context.wrap_socket(self.server.socket, server_side=True)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def address(self):
        return "127.0.0.1:" + str(self.server.server_port)

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def handle(self, handler):
        raw = handler.raw_requestline.decode("ascii").rstrip("\r\n").split("&signature=", 1)[0]
        parsed = urlsplit(handler.path)
        payload, sep, signature = parsed.query.rpartition("&signature=")
        expected = hmac.new(self.credentials["hmac_secret"].encode(), payload.encode(), hashlib.sha256).hexdigest()
        params = dict(parse_qsl(payload, strict_parsing=True))
        valid = bool(sep) and hmac.compare_digest(signature, expected) and handler.headers["X-MBX-APIKEY"] == self.credentials["api_key"]
        valid = valid and -1000 < time.time_ns() // 1_000_000 - int(params["timestamp"]) <= int(params["recvWindow"])
        with self.lock:
            event = dict(method=handler.command, raw_request_line=raw, tls=handler.connection.version(), authenticated=valid, params=params)
            if valid:
                try:
                    status, body = self.route(handler.command, parsed.path, params)
                except (KeyError, ValueError, AssertionError) as error:
                    status, body = 400, {"code": -1100, "msg": type(error).__name__}
            else:
                status, body = 401, {"code": -1022, "msg": "invalid fixture signature"}
            event.update(response_status=status, response=body)
            self.tape.append(event)
            with (self.directory / "peer.jsonl").open("a", encoding="utf-8") as output:
                output.write(json.dumps(event, separators=(",", ":")) + "\n")
        encoded = json.dumps(body, separators=(",", ":")).encode()
        handler.send_response(status)
        handler.send_header("Content-Type", "application/json")
        # Exercise the mature client's chunk decoder as well as its length framing.
        chunked = handler.command == "GET" and getattr(self, "chunk_get", True)
        if chunked:
            handler.send_header("Transfer-Encoding", "chunked")
        else:
            handler.send_header("Content-Length", str(len(encoded)))
        handler.send_header("Connection", "close")
        handler.end_headers()
        if chunked:
            encoded = b"%x\r\n" % len(encoded) + encoded + b"\r\n0\r\n\r\n"
        handler.wfile.write(encoded)

    def reject_order(self, ordinal, params):
        return ordinal in (4, 5)

    def executed_quantity(self, ordinal, qty):
        if self.hold_for_cancel or (ordinal == 3 and not self.full_third):
            return (qty / 2).quantize(Decimal("0.00000001"))
        return qty

    def route(self, method, path, params):
        if method == "GET":
            if self.product == "SPOT" and path == "/api/v3/account":
                return 200, {"uid": 7819, "accountType": "SPOT", "canTrade": True,
                             "balances": [{"asset":"USDT","free":"10000.00000000","locked":"0.00000000"}]}
            if self.product == "PERP":
                if path == "/fapi/v3/balance":
                    return 200, [{"asset":"USDT","accountAlias":"CtrlMargin", "balance":"10000",
                                  "availableBalance":"10000","crossWalletBalance":"10000","crossUnPnl":"0"}]
                if path == "/fapi/v1/positionSide/dual":
                    return 200, {"dualSidePosition": False}
                if path == "/fapi/v1/multiAssetsMargin":
                    return 200, {"multiAssetsMargin": False}
        prefix = "/api/v3" if self.product == "SPOT" else "/fapi/v1"
        assert params["symbol"] in getattr(self, "symbols", ("BTCUSDT",))
        if method == "GET" and path == prefix + "/order":
            if "orderId" in params:
                row = next(r for r, _ in self.orders.values() if r["orderId"] == int(params["orderId"]))
            else:
                key = params["origClientOrderId"]
                if key in self.renamed and self.release_status.is_set():
                    return 400, {"code": -2013, "msg": "Order does not exist"}
                original = next((k for k, renamed in self.renamed.items() if renamed == key), key)
                row = self.orders[original][0]
            if self.hold_for_cancel and not self.release_status.is_set():
                return 200, dict(row, status="NEW", executedQty="0")
            return 200, dict(row, clientOrderId=self.renamed.get(row["clientOrderId"],row["clientOrderId"]))
        if method == "GET" and path == prefix + ("/myTrades" if self.product == "SPOT" else "/userTrades"):
            order_id = int(params["orderId"])
            trades = next(trades for row, trades in self.orders.values() if row["orderId"] == order_id)
            if self.hold_for_cancel and not self.release_trades.is_set():
                self.held_trade_read.set()
                return 200, []
            return 200, [t for t in trades if t["id"] >= int(params.get("fromId", 0))]
        if method == "DELETE":
            assert self.hold_for_cancel and path == prefix + "/order" and not self.cancelled.is_set()
            key = params["origClientOrderId"]
            row, _ = self.orders[key]
            assert row["status"] == "CANCELED"
            self.cancelled.set()
            if self.product == "SPOT":
                assert params["newClientOrderId"] != key
                self.renamed[key] = params["newClientOrderId"]
                return 200, dict(row, origClientOrderId=key,clientOrderId=params["newClientOrderId"])
            assert "newClientOrderId" not in params
            return 503, {"code": -1007, "msg": "Timeout: execution status unknown"}
        assert method == "POST" and path == prefix + "/order"
        assert params["type"] == "LIMIT" and params["timeInForce"] == getattr(self,"expected_tif","IOC")
        assert params["side"] in ("BUY", "SELL")
        assert Decimal(params["quantity"]) > 0 and Decimal(params["price"]) > 0
        client = params["newClientOrderId"]
        assert client not in self.submitted
        self.submitted.add(client)
        if self.product == "SPOT":
            assert params["newOrderRespType"] == "FULL"
            assert not {"reduceOnly", "closePosition", "positionSide"}.intersection(params)
        else:
            assert params["newOrderRespType"] == "RESULT" and params["positionSide"] == "BOTH"
            assert params["reduceOnly"] in ("true", "false") and "closePosition" not in params
        ordinal = len(self.submitted)
        if self.reject_order(ordinal, params):
            # Input rejected before engine acceptance: no native orderId exists.
            return 400, {"code": -1013, "msg": "Filter failure: LOT_SIZE"}
        order_id = 9000 + ordinal
        ns = int(time.time() * 1000)
        qty = Decimal(params["quantity"])
        # Native failures (including lost acknowledgements) are selected by order ordinal.
        executed = self.executed_quantity(ordinal, qty)
        row = dict(symbol=params["symbol"], clientOrderId=client, orderId=order_id, origQty=params["quantity"],
                   executedQty=format(executed, "f"), price=params["price"], side=params["side"], type="LIMIT",
                   timeInForce=params["timeInForce"], status="FILLED" if executed == qty else "EXPIRED")
        fee_asset = "BTC" if self.product == "SPOT" and not self.quote_commission else "USDT"
        fee = "0.00000001"
        trade = dict(orderId=order_id, id=ordinal * 11, time=ns, symbol=params["symbol"], qty=row["executedQty"],
                     price=row["price"], commission=fee, commissionAsset=fee_asset, isBuyer=row["side"] == "BUY",
                     side=row["side"], positionSide="BOTH")
        if self.product == "SPOT":
            row["transactTime"] = ns
        else:
            row.update(updateTime=ns, positionSide="BOTH", reduceOnly=params["reduceOnly"] == "true")
        # The optional parent observer sees execution before either publication
        # to query history or the simulated loss of the second response.
        observer = getattr(self, "execution_observer", None)
        if observer is not None:
            observer(row, trade)
        self.orders[client] = (row, [trade])
        if self.hold_for_cancel:
            row["status"] = "CANCELED"
            return 200, dict(row, status="NEW", executedQty="0")
        if ordinal == 2:
            return 503, {"code": -1007, "msg": "Execution status unknown"}
        if self.product == "SPOT":
            return 200, dict(row, fills=[dict(price=trade["price"], qty=trade["qty"], tradeId=trade["id"],
                                             commission=fee, commissionAsset=fee_asset)])
        return 200, row
