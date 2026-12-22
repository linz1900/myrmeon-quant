"""Qualify the isolated Polymarket Service against a synthetic Polygon peer."""
import argparse
from contextlib import ExitStack
from decimal import Decimal
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import subprocess
import threading
import time
import uuid

from eth_account import Account
from eth_utils import keccak
import pg8000.dbapi
from verify import HERE, address, read, stop, until, write

CONDITION = bytes([1]) + bytes(31)
TOKEN = int.from_bytes(CONDITION)
MODULE = "0x" + "00" * 19 + "02"
ROUTER = "0x12121212006e4cd160d18e3f00711da5c3372600"
LEDGER = "0x006f54f7f9a22e0000cc2ab60031000000ae9fef"
COLLATERAL = "0xc011a7e12a19f7b1f670d46f03b03f3342e82dfb"
ZERO = "0x" + "00" * 20
WALLET = Account.from_key(hashlib.sha256(b"Myrmeon public Polymarket EOA vector 2026").digest()).address.lower()
BLOCK = "0x" + "ad" * 32


def word(value):
    return f"{value:064x}"


def addrtopic(value):
    return value[2:].rjust(64, "0")


def signature(value):
    return keccak(text=value).hex()


class Chain:
    def __init__(self, payout):
        self.payout = payout
        self.tx = None
        self.broadcasts = 0
        self.final = False
        self.receipts = 0

    def receipt(self):
        def log(index, emitter, event, indexed, data):
            return dict(address=emitter, transactionHash=self.tx, blockHash=BLOCK, blockNumber="0x10",
                        logIndex=hex(index), removed=False, topics=["0x" + signature(event)] +
                        ["0x" + item for item in indexed], data="0x" + "".join(data))

        shares, quote = word(5_000_000), word(self.payout * 5)
        token = word(TOKEN)
        transfer = "TransferSingle(address,address,address,uint256,uint256)"
        logs = [
            log(0, LEDGER, transfer, [addrtopic(ROUTER), addrtopic(WALLET), addrtopic(MODULE)], [token, shares]),
            log(1, COLLATERAL, "Transfer(address,address,uint256)", [addrtopic(ZERO), addrtopic(WALLET)], [quote]),
            log(2, LEDGER, transfer, [addrtopic(MODULE), addrtopic(MODULE), addrtopic(ZERO)], [token, shares]),
            log(3, MODULE, "PositionRedeemed(address,uint256,address,uint256,uint256)",
                [addrtopic(ROUTER), token, addrtopic(WALLET)], [shares, quote]),
            log(4, ROUTER, "RouterPositionRedeemed(address,uint256,uint256)", [addrtopic(WALLET), token], [shares]),
        ]
        return dict(transactionHash=self.tx, blockHash=BLOCK, blockNumber="0x10",
                    status="0x1", logs=logs, gasUsed=hex(60_000), effectiveGasPrice=hex(50_000_000_000), **{"from": WALLET})

    def rpc(self, method, params):
        if method == "eth_chainId":
            return "0x89"
        if method == "eth_getBlockByNumber":
            if params[0] == "finalized" and not self.final:
                return dict(hash="0x" + "ad" * 32, number="0xf", timestamp="0x64860600")
            return dict(hash=BLOCK, number="0x10", timestamp="0x64860601")
        if method == "eth_call":
            data = params[0]["data"][2:]
            selector = data[:8]
            if selector in (signature("moduleById(uint256)")[:8], signature("hasResult(bytes31)")[:8]):
                result = 2 if selector == signature("moduleById(uint256)")[:8] else 1
            elif selector == signature("getPayout(uint256,uint256)")[:8]:
                result = self.payout if int(data[8:72], 16) == TOKEN else 1_000_000 - self.payout
            else:
                assert selector == signature("balanceOf(address,uint256)")[:8], selector
                result = 5_000_000 if not self.final and int(data[72:136], 16) == TOKEN else 0
            return "0x" + word(result)
        if method == "eth_getTransactionCount":
            return "0x0"
        if method == "eth_getCode":
            return "0x"
        if method == "eth_estimateGas":
            return hex(60_000)
        if method == "eth_getBalance":
            return hex(10**17)
        if method == "eth_sendRawTransaction":
            assert self.broadcasts == 0
            self.broadcasts += 1
            self.tx = "0x" + keccak(hexstr=params[0]).hex()
            return None  # close without an acknowledgement
        if method == "eth_getTransactionReceipt":
            assert params == [self.tx]
            self.receipts += 1
            return self.receipt() if self.final else None
        raise AssertionError(method)

    def serve(self, tls):
        chain = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                result = chain.rpc(request["method"], request["params"])
                if request["method"] == "eth_sendRawTransaction":
                    self.close_connection = True
                    return
                payload = json.dumps(dict(jsonrpc="2.0", id=request["id"], result=result)).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *args):
                pass

            def handle(self):
                try:
                    super().handle()
                except ConnectionResetError:
                    pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        if tls:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(HERE / "localhost.pem", HERE / "localhost-test-key.pem")
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        return server


def run(args, payout):
    root = args.output / str(payout)
    root.mkdir()
    pg = read(args.pg_config)
    pg = pg.get("pg", pg)
    assert pg["host"] in ("127.0.0.1", "::1") and pg["database"] != "postgres"
    domain = "redeem-" + uuid.uuid4().hex[:12]
    market = dict(id="42", conditionId="0x" + CONDITION.hex(), version="v2",
                  outcomes='["Yes","No"]', positionIds=[str(TOKEN), str(TOKEN + 1)])
    claims = subprocess.check_output([args.bin / "myrmeon-reader.exe", "--polymarket-claims"], input=json.dumps([market]).encode())
    instrument = json.loads(claims)[0]["outcomes"][0]["instrument"]
    chain = Chain(payout)
    with ExitStack() as clean:
        peers = [chain.serve(tls) for tls in (True, False)]
        for peer in peers:
            clean.callback(peer.server_close)
            clean.callback(peer.shutdown)
        tls, plain = [f"127.0.0.1:{peer.server_port}" for peer in peers]

        def start(name, cfg, suffix=""):
            config = write(root / f"{name}.json", cfg)
            with (root / f"{name}{suffix}.log").open("wb") as log:
                proc = subprocess.Popen([args.bin / f"{name}.exe", "--config", config], stdout=log, stderr=log)
            clean.callback(stop, proc)
            return proc

        boot = str(root / "boot")
        journal = dict(bind=address(), token="local-journal", boot_file=boot, pg=pg,
                       state_dir=str(root / "journal"), ready_file=str(root / "journal-ready.json"))
        start("myrmeon-journal", journal)
        until(lambda: read(root / "journal-ready.json"), "Journal did not start")
        options = dict(instrument=instrument, market=market, owners=[dict(strategy="alice", shares="3"),
                       dict(strategy="bob", shares="2")], tls_addr=tls, ca_der=str(HERE / "ca.der"),
                       identity_root=str(root / "identities"), gas_limit=100000, max_fee_per_gas_wei="100000000000",
                       priority_fee_per_gas_wei="30000000000", max_total_fee_wei="10000000000000000")
        ready = root / "ready.json"
        service = dict(mode="LIVE_CONTROLLED", boot_file=boot, logical_run=domain, timeline="local-chain",
                       bind=address(), token="local-service", control_token="local-control",
                       domain=dict(domain_id=domain, risk_domain=domain, account="fixture-wallet",
                                   venue="polymarket", product="PREDICTION_CLAIM", instrument=instrument,
                                   settlement_assets=[instrument, "pUSD", "POL"]),
                       base=instrument, quote="pUSD", fee_bps=0,
                       limits=dict(max_order_notional="100", min_order_notional="0.01", max_in_flight_notional="100",
                                   max_open_orders=8, price_band_bps=10000),
                       capital=dict(policy="FIXED_CAPITAL", cap="20"),
                       client_namespace=domain, order_deadline_ns=5_000_000_000, risk_contract_version="risk/1",
                       balances={instrument:"5", "pUSD":"20", "POL":"2"},
                       allocations=[dict(strategy=who, asset=asset, amount=amount) for who in ["alice", "bob"]
                                    for asset, amount in [("pUSD", "10"), ("POL", "1")]],
                       inventory=[dict(strategy="alice", asset=instrument, qty="3", cost="1.05"),
                                  dict(strategy="bob", asset=instrument, qty="2", cost="0.70")],
                       venue=dict(adapter="POLYMARKET_NATIVE_LOOPBACK", addr=tls, polygon_rpc_addr=plain,
                                  ca_der=str(HERE/"ca.der"), controlled_redemption=options,
                                  claims=[dict(market=market, asset_id=str(TOKEN), tick_size="0.01", fee_upper_bps=0)]),
                       journal=dict(addr=journal["bind"], token=journal["token"]), recovery=dict(pg=pg),
                       ready_file=str(ready), status_file=str(root/"status.json"), stop_file=str(root/"stopped.json"),
                       market_sources=[dict(venue="polymarket", product="PREDICTION_CLAIM", instrument=instrument,
                                            authorized_scope="data:public:polymarket", channels=["BOOK_SNAPSHOT"])])
        proc = start("myrmeon-trading-service", service)
        until(lambda: chain.tx, "Service did not send a redemption")
        stop(proc)
        chain.final = True
        ready.unlink(missing_ok=True)
        start("myrmeon-trading-service", service, "-restored")

        def entries():
            with pg8000.dbapi.connect(**pg) as db:
                cursor = db.cursor()
                cursor.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence",
                               ("domain:" + domain,))
                return [row[0] for row in cursor.fetchall()]

        def settled():
            return [row for row in entries() if row["payload"].get("disposition") == "PREDICTION_REDEMPTION_SETTLED"]

        final = until(settled, "Restored Service did not settle the chain redemption", seconds=30)
        time.sleep(2)
        assert settled() == final and len(final) == chain.broadcasts == 1
        rows = final[0]["payload"]["attribution"]
        assert [row["strategy"] for row in rows] == ["alice", "bob"]
        assert [Decimal(row["received"]) for row in rows] == [Decimal(payout)*3/10**6, Decimal(payout)*2/10**6]
        assert sum(Decimal(row["fee"]) for row in rows) == Decimal("0.003")
        assert [Decimal(row["realized_pnl"]) for row in rows] == [Decimal(row["received"])-cost
               for row, cost in zip(rows, [Decimal("1.05"), Decimal("0.70")])]
        write(root/"result.json", dict(transaction=chain.tx, broadcasts=chain.broadcasts,
              receipt_queries=chain.receipts, prior_service_stopped=True, attribution=rows, durable_events=entries()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--pg-config", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    arguments.output.mkdir()
    for numerator in [250000, 0]:
        run(arguments, numerator)
