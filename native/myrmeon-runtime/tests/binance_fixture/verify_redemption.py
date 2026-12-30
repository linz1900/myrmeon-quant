"""Qualify the isolated Polymarket Service against a synthetic Polygon peer."""
import argparse
from contextlib import ExitStack
from decimal import Decimal
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import sys
import tempfile
from pathlib import Path
import ssl
import subprocess
import threading
import time
import uuid
from urllib.parse import parse_qs, urlsplit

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

            def do_GET(self):
                # This wallet starts from allocated inventory. No order has ever
                # been submitted, and a redemption is not a CLOB fill.
                url = urlsplit(self.path)
                if tls and isinstance(chain, ObservedChain) and url.path == "/data/wallet-open-orders" and not url.query:
                    chain.open_reads += 1
                elif tls and isinstance(chain, ObservedChain) and url.path == "/data/trades" and parse_qs(url.query) == {
                        "maker_address": [WALLET], "market": ["0x" + CONDITION.hex()]}:
                    chain.trade_reads += 1
                else:
                    if isinstance(chain, ObservedChain):
                        chain.forbidden += 1
                    self.send_error(405)
                    return
                payload = json.dumps(dict(data=[], next_cursor="LTE=")).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def do_POST(self):
                if tls and isinstance(chain, ObservedChain):
                    chain.forbidden += 1
                    self.send_error(405)
                    return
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


class ObservedChain(Chain):
    """Expose only reads of a pre-existing synthetic transaction, never a sender."""

    def __init__(self, payout, reverted):
        super().__init__(payout)
        self.reverted = reverted
        self.tx = "0x" + uuid.uuid4().hex + uuid.uuid4().hex
        self.withhold_receipt = False
        self.unfinalized_checks = 0
        self.module_reads = 0
        self.forbidden = 0
        self.open_reads = self.trade_reads = self.log_reads = 0

    def receipt(self):
        row = super().receipt()
        if self.reverted:
            row.update(status="0x0", logs=[])
        return row

    def rpc(self, method, params):
        if method == "eth_chainId":
            return "0x89"
        if method == "eth_getLogs":
            query, = params
            assert query["fromBlock"] == "0x0" and query["toBlock"] == ("0x10" if self.final else "0xf")
            assert len(query["address"]) == 1 and query["topics"][1:] == [None, "0x" + addrtopic(WALLET)]
            self.log_reads += 1
            return []
        if method == "eth_getTransactionReceipt":
            assert params == [self.tx]
            self.receipts += 1
            return None if self.withhold_receipt else self.receipt()
        if method == "eth_getBlockByNumber":
            assert params in (["finalized", False], ["0x10", False])
            if params[0] == "finalized" and not self.final:
                self.unfinalized_checks += 1
                return dict(hash="0x" + "ab" * 32, number="0xf", timestamp="0x64860600")
            return dict(hash=BLOCK, number="0x10", timestamp="0x64860601")
        if method == "eth_call":
            self.module_reads += 1
            if self.reverted:
                raise AssertionError("Historical module unavailable on reverted transaction")
            assert params[1] == dict(blockHash=BLOCK, requireCanonical=True)
            assert params[0]["to"].lower() == LEDGER
            assert params[0]["data"] == "0x" + signature("moduleById(uint256)")[:8] + word(1)
            return "0x" + word(2)
        self.forbidden += 1
        if method == "eth_sendRawTransaction":
            self.broadcasts += 1
        raise AssertionError("Unexpected request on an observation-only peer")


def check_observation(args, root, service, chain, start, entries, env):
    """Check both the durable fact and the Service's own view after replacement."""
    cfg = write(root / "control.json", dict(control_addr=service["bind"], token=service["token"],
                control_token=service["control_token"], boot_file=service["boot_file"],
                mode="LIVE_CONTROLLED", scope="polymarket-" + service["domain"]["instrument"]))
    source = "prediction-reverted-fee/1"

    def facts():
        rows = entries()
        assert not any(r["payload"].get("disposition") == "PREDICTION_REDEMPTION_RESERVED" for r in rows)
        return [r for r in rows if r["payload"].get("source") == source or
                r["payload"].get("disposition") == "PREDICTION_REDEMPTION_SETTLED"]

    def status(proc, sequence=0, restored=False):
        def current():
            if proc.poll() is not None:
                raise RuntimeError("Observation Service exited during status verification")
            result = subprocess.run([args.bin / "myrmeon-control.exe", "--config", cfg,
                                     "--action", "status", "--performance", "historical"],
                                    env=env, capture_output=True, timeout=10)
            if result.returncode:
                return None
            row = json.loads(result.stdout)
            if row["pid"] != proc.pid or row["live_durable_prefix"] < sequence:
                return None
            if restored and row["restore_durable_prefix"] < sequence:
                return None
            assert row["risk_domain"] == service["domain"]["risk_domain"]
            assert row["mode"] == "LIVE_CONTROLLED"
            assert row["gateway_attempted"] == row["gateway_sent"] == row["open_orders"] == row["fills"] == 0
            return row
        return until(current, "Missing durable historical Service observation", seconds=30)

    def books(view):
        rows = {row["strategy"]: row for row in view["strategy_performance"]}
        assert set(rows) == {"alice", "bob"}
        return rows

    def check_final(view, receipt):
        finance = view["financial_reconciliation"]
        assert finance["unresolved"] is chain.reverted
        assert view["unresolved_settlement"] is chain.reverted
        assert finance.get("reverted_fee_count", 0) == int(chain.reverted)
        if chain.reverted:
            assert finance["reverted_fees"] == [receipt]
        if not view["economic_restore_complete"]:
            # This fixture supplies a receipt, never independent whole-account history.
            assert "strategy_performance" not in view
            assert view["restore_reason"] == "VENUE_RECONCILIATION_INCOMPLETE", view["restore_reason"]
            return
        for name, row in books(view).items():
            assert row["net_realized_pnl"] is None
            if chain.reverted:
                assert Decimal(row["gross_realized_pnl"]) == 0
                assert "REVERTED_REDEMPTION_FEE_UNATTRIBUTED" in row["unavailable_reasons"]
            else:
                assert "UNVALUED_REALIZED_FEE_ASSET" in row["unavailable_reasons"]
                assert Decimal(row["gross_realized_pnl"]) == Decimal({"alice": "-0.3", "bob": "-0.2"}[name])

    proc = start("myrmeon-trading-service", service)
    until(lambda: chain.unfinalized_checks >= 2, "Missing repeated pre-finality checks", seconds=30)
    before = status(proc)
    assert before["economic_restore_complete"] and not before["financial_reconciliation"]["unresolved"]
    assert all(Decimal(row["net_realized_pnl"]) == 0 for row in books(before).values())
    assert facts() == []
    chain.final = True
    event, = until(facts, "Missing finalized observation", seconds=30)
    payload = event["payload"]
    if chain.reverted:
        assert event["type"] == "RECONCILIATION_INSTALLED" and payload["source"] == source
        assert "fact" not in payload and "attribution" not in payload
        receipt = payload["receipt"]
        assert receipt["status"] == "TRANSACTION_REVERTED"
    else:
        assert payload["disposition"] == "PREDICTION_REDEMPTION_SETTLED"
        assert "reservation" not in payload["fact"]
        receipt = payload["fact"]["evidence"]
        assert receipt["status"] == "FINALIZED_REDEMPTION"
        assert receipt["burned_1e6"] == "5000000" and receipt["received_1e6"] == "1250000"
        rows = payload["attribution"]
        assert [row["strategy"] for row in rows] == ["alice", "bob"]
        for row, shares, payout, gas in zip(rows, ["3", "2"], ["0.75", "0.5"], ["0.0018", "0.0012"]):
            assert row["instrument"] == service["base"] and row["collateral_asset"] == "pUSD"
            assert row["burned_shares"] == shares and row["received"] == payout
            assert row["fee_asset"] == "POL" and row["fee"] == gas
    assert receipt["tx"] == chain.tx and receipt["block_hash"] == BLOCK
    assert receipt["wallet"] == receipt["fee_payer"] == WALLET
    assert receipt["fee_asset"] == "POL" and receipt["fee_wei"] == "3000000000000000"
    first = status(proc, event["sequence"])
    assert first["economic_restore_complete"]
    check_final(first, receipt)
    stop(proc)
    replacement = start("myrmeon-trading-service", service, "-restored")
    restored = status(replacement, event["sequence"], restored=True)
    assert restored["writer_instance_id"] != first["writer_instance_id"]
    diagnostics = read(root / "status.recovery.json")
    proof = {k: diagnostics[k] for k in ("reason", "durable_prefix", "durable_digest",
             "account_authority", "witness_differences", "recovery_proof")}
    write(args.evidence / (root.name + "-replay.json"), proof)
    assert proof["durable_prefix"] == event["sequence"] == 1
    assert proof["durable_digest"] == event["event_id"]
    assert proof["account_authority"] == "EXTERNAL"
    assert not proof["recovery_proof"]["account_history"]
    gap, = proof["witness_differences"]
    assert gap.startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED:")
    assert not restored["economic_restore_complete"]
    check_final(restored, receipt)
    # Give an active observer a further polling cycle on the same final receipt.
    time.sleep(2.2)
    after = status(replacement, event["sequence"], restored=True)
    assert not after["economic_restore_complete"]
    check_final(after, receipt)
    stop(replacement)
    assert facts() == [event] and chain.forbidden == chain.broadcasts == 0
    assert chain.module_reads == int(not chain.reverted)
    keys = ["economic_restore_complete", "restore_durable_prefix", "live_durable_prefix",
            "unresolved_settlement", "gateway_attempted", "gateway_sent", "open_orders", "fills", "restore_reason"]
    result = dict(status=receipt["status"], event_id=event["event_id"], event_type=event["type"],
                  sequence=event["sequence"], fee_wei=receipt["fee_wei"], fee_asset=receipt["fee_asset"],
                  receipt_queries=chain.receipts, pre_finality_checks=chain.unfinalized_checks,
                  module_reads=chain.module_reads,
                  broadcasts=chain.broadcasts, attribution=payload.get("attribution", []),
                  reverted_fee_count=after["financial_reconciliation"].get("reverted_fee_count", 0),
                  performance=first["strategy_performance"], restored_performance=after.get("strategy_performance"),
                  original={k: first[k] for k in keys}, restored={k: after[k] for k in keys})
    write(args.evidence / (root.name + ".json"), result)
    # Reopen the same Journal with account evidence from the isolated peer.
    # Compute the wallet from the initial inventory, the peer's token transfer
    # logs and the exact gas spent. Never consult a Service balance to build it.
    account = chain.receipt()
    assert account["transactionHash"] == chain.tx and account["from"] == WALLET
    gas = Decimal(int(account["gasUsed"], 16) * int(account["effectiveGasPrice"], 16)) / (10**18)
    cash, inventory = Decimal(20), Decimal(5)
    assert (account["status"] == "0x0") == chain.reverted
    if chain.reverted:
        assert account["logs"] == []
    else:
        burn, credit = account["logs"][:2]
        assert burn["address"] == LEDGER and burn["topics"][2] == "0x" + addrtopic(WALLET)
        assert credit["address"] == COLLATERAL and credit["topics"][2] == "0x" + addrtopic(WALLET)
        inventory -= Decimal(int(burn["data"][-64:], 16)) / 1_000_000
        cash += Decimal(int(credit["data"], 16)) / 1_000_000
    remaining = {service["base"]: inventory, "pUSD": cash, "POL": Decimal(2) - gas}
    domain = service["domain"]
    cut = time.time_ns()
    statement = dict(schema="myrmeon-account-witness/1", account=domain["account"],
        risk_domain=domain["risk_domain"], venue=domain["venue"], product=domain["product"],
        cutoff_ns=cut, coverage=dict(from_ns=0, through_ns=cut, complete=True),
        balances=[dict(asset=asset, free=format(value, "f"), locked="0") for asset, value in remaining.items()],
        positions=[], settlements=[])
    # Keep native wallet discovery active for both replacements. An existing
    # venue tape selects a different recovery path, even when it has no rows.
    service["recovery"]["account_witness"] = str(write(root / "peer-state.json", statement))
    prior_reads = chain.receipts
    verified = start("myrmeon-trading-service", service, "-witness")
    view = status(verified, event["sequence"], restored=True)
    assert view["writer_instance_id"] not in (first["writer_instance_id"], after["writer_instance_id"])
    details = read(root / "status.recovery.json")
    differences = details["witness_differences"]
    print("Witness", root.name, view["restore_reason"], differences, flush=True)
    assert view["stopped"] and details["account_authority"] == "EXTERNAL"
    assert details["account_witness_configured"] and details["current_epoch"] == 3
    if chain.reverted:
        assert not view["economic_restore_complete"] and not details["recovery_proof"]["account_history"]
        assert differences == ["POL external 1.997, accounted 2"], differences
        assert chain.receipts == prior_reads
    else:
        assert view["economic_restore_complete"] and details["recovery_proof"]["account_history"]
        assert differences == []
        until(lambda: chain.receipts > prior_reads and chain.module_reads == 2,
              "No fresh read of the settled transaction", seconds=20)
        assert books(view) == books(first)
    time.sleep(1.2)
    view = status(verified, event["sequence"], restored=True)
    check_final(view, receipt)
    stop(verified)
    assert facts() == [event] and chain.forbidden == chain.broadcasts == 0
    assert chain.module_reads == (0 if chain.reverted else 2)
    reads = (chain.open_reads, chain.trade_reads, chain.log_reads)
    assert reads[0] >= 2 and reads[1] >= 2 and reads[2] >= 4, reads
    write(args.evidence / (root.name + "-witness.json"),
          dict(peer_balances=statement["balances"], differences=differences, proof=details["recovery_proof"],
               open_reads=chain.open_reads, trade_reads=chain.trade_reads, log_reads=chain.log_reads,
               stopped=view["stopped"], restored=view["economic_restore_complete"],
               repeated_queries=chain.receipts - prior_reads, module_reads=chain.module_reads,
               facts=len(facts()), broadcasts=chain.broadcasts, reconciliation=view["financial_reconciliation"],
               strategy_performance=view.get("strategy_performance")))
    print("PASS", root.name, "one durable event, zero broadcasts, two replacements verified", flush=True)


def run(args, payout, *, reverted=None, observation=check_observation):
    observed = reverted is not None
    name = ("observed-reverted" if reverted else "observed-success") if observed else str(payout)
    root = args.output / name
    root.mkdir()
    env = None
    if observed:
        profile = root / "profile"
        profile.mkdir()
        env = dict(os.environ, LOCALAPPDATA=str(profile), APPDATA=str(profile), XDG_DATA_HOME=str(profile),
                   MYRMEON_DATA_ROOT=str(profile), TEMP=str(profile), TMP=str(profile))
    pg = read(args.pg_config)
    pg = pg.get("pg", pg)
    assert pg["host"] in ("127.0.0.1", "::1") and pg["database"] != "postgres"
    domain = "redeem-" + uuid.uuid4().hex[:12]
    market = dict(id="42", conditionId="0x" + CONDITION.hex(), version="v2",
                  outcomes='["Yes","No"]', positionIds=[str(TOKEN), str(TOKEN + 1)])
    claims = subprocess.check_output([args.bin / "myrmeon-reader.exe", "--polymarket-claims"], input=json.dumps([market]).encode(), env=env)
    instrument = json.loads(claims)[0]["outcomes"][0]["instrument"]
    chain = ObservedChain(payout, reverted) if observed else Chain(payout)
    with ExitStack() as clean:
        peers = [chain.serve(tls) for tls in (True, False)]
        for peer in peers:
            clean.callback(peer.server_close)
            clean.callback(peer.shutdown)
        tls, plain = [f"127.0.0.1:{peer.server_port}" for peer in peers]

        def start(name, cfg, suffix=""):
            config = write(root / f"{name}.json", cfg)
            with (root / f"{name}{suffix}.log").open("wb") as log:
                proc = subprocess.Popen([args.bin / f"{name}.exe", "--config", config], stdout=log, stderr=log, env=env)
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

        def entries():
            with pg8000.dbapi.connect(**pg) as db:
                cursor = db.cursor()
                cursor.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence",
                               ("domain:" + domain,))
                return [row[0] for row in cursor.fetchall()]

        if observed:
            # No controlled sender, signer authorization or identity directory.
            del service["venue"]["controlled_redemption"]
            service["venue"]["redemption_reconcile"] = dict(
                instrument=instrument, market=market, owners=options["owners"], tx=chain.tx)
            return observation(args, root, service, chain, start, entries, env)

        proc = start("myrmeon-trading-service", service)
        until(lambda: chain.tx, "Service did not send a redemption")
        stop(proc)
        chain.final = True
        ready.unlink(missing_ok=True)
        start("myrmeon-trading-service", service, "-restored")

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
    db = parser.add_mutually_exclusive_group(required=True)
    db.add_argument("--pg-config", type=Path, help="Original controlled sender fixture")
    db.add_argument("--pg-bin", type=Path, help="Observation-only fixture with fresh disposable PostgreSQL")
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    arguments.output.mkdir()
    if arguments.pg_bin is None:
        for numerator in [250000, 0]:
            run(arguments, numerator)
    else:
        if not __debug__:
            raise RuntimeError("Assertion checks are required for the controlled fixture")
        sys.path.insert(0, str(HERE.parents[3] / "tools"))
        from check_supervised_execution import database

        arguments.evidence = arguments.output.resolve()
        arguments.bin = arguments.bin.resolve()
        with tempfile.TemporaryDirectory(prefix="myrmeon-redemption-") as temp:
            arguments.output = Path(temp)
            arguments.pg_config = arguments.output / "test.json"
            with database(arguments.output, arguments.pg_bin.resolve()):
                for reverted in [False, True]:
                    run(arguments, 250000, reverted=reverted)
