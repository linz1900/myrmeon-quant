"""RV1 cold Service recovery using a fixture libtest, HTTPS loopback and disposable PG."""
import argparse
from contextlib import closing, contextmanager
from decimal import Decimal
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

from check_supervised_execution import EXE, TLS, NativePeer, address, database, read, save
from spot_archive_custody import LAUNCH, retain_gateway

MODE = "LIVE_CONTROLLED"
TIMELINE = "tl-i05-service-test"
STREAM = "domain:operator"
ZERO = "0" * 64
SYMBOLS = ("BTCUSDT", "ETHUSDT")
FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def require(ok, message):
    if not ok:
        raise AssertionError(message)


class ArchivePeer(NativePeer):
    """Only serve the current cut. NativePeer checks the signature, key and timestamp."""

    def __init__(self, keys, lane, cuts):
        # The strict archive reader requires one exact Content-Length.
        self.chunk_get = False
        self.cuts = cuts
        self.prefix = 0
        self.fault = None
        self.changes = 0
        self.writes = []
        super().__init__("SPOT", keys, lane, quote_commission=True)
        # Also intercept verbs for which the stock handler would return an unlogged 501.
        class ReadOnlyHandler(self.server.RequestHandlerClass):
            def __getattr__(handler, name):
                if name.startswith("do_"):
                    return lambda: self.handle(handler)
                raise AttributeError(name)

        self.server.RequestHandlerClass = ReadOnlyHandler

    def handle(self, handler):
        if handler.command != "GET":
            with self.lock:
                self.writes.append((self.prefix, handler.command, handler.path.split("?")[0]))
                print("RV1 forbidden request", self.writes[-1], flush=True)
            handler.send_error(405)
            return
        super().handle(handler)

    def route(self, method, path, params):
        if method != "GET":
            raise AssertionError("read-only peer")
        # Cold start can verify identity and fee scope, but has no historical cut.
        cut = self.cuts[self.prefix - 1] if self.prefix else None
        if path == "/api/v3/account":
            if cut is not None:
                return 200, cut["wallet"]
            return 200, dict(uid=7819, accountType="SPOT", canTrade=False,
                             balances=[dict(asset=a, free=v, locked="0")
                                       for a, v in (("USDT", "10000"), ("BTC", "0"), ("ETH", "0"))])
        if path == "/api/v3/openOrders" and cut is not None and "symbol" not in params:
            return 200, cut["opens"]
        symbol = params.get("symbol")
        if symbol in SYMBOLS:
            if path == "/api/v3/account/commission":
                return 200, dict(symbol=symbol, discount=dict(enabledForAccount=False, enabledForSymbol=False))
            if cut and cut["statement"] is not None and path in ("/api/v3/allOrders", "/api/v3/myTrades"):
                key = path.rsplit("/", 1)[1]
                cursor = "orderId" if key == "allOrders" else "fromId"
                if params.get(cursor, "0") == "0" and params.get("limit") == "1000":
                    records = cut["statement"]["symbols"][symbol][key]
                    if self.fault and symbol == "BTCUSDT":
                        altered = self.fault_rows(key, records)
                        self.changes += int(altered != records)
                        records = altered
                    return 200, records
        return 400, dict(code=-1100, msg="unexpected RV1 read")

    def fault_rows(self, key, rows):
        if self.fault == "order" and key == "allOrders":
            return [r for r in rows if r["orderId"] != 702]
        if self.fault == "fee" and key == "myTrades":
            return [dict(r, commission="0.00399") if r["id"] == 9005 else r for r in rows]
        if self.fault == "fill":
            # Both indexes agree on this shortened partial cancellation.
            if key == "myTrades":
                return [r for r in rows if r["id"] != 9007]
            return [dict(r, executedQty="0.04", cummulativeQuoteQty="3.98")
                    if r["orderId"] == 706 else r for r in rows]
        return rows

    def select(self, prefix):
        with self.lock:
            self.prefix = prefix
            return len(self.tape)

    def check(self, start, *, exhausted=False):
        with self.lock:
            require(not self.writes and not self.submitted and not self.orders, "unexpected venue write")
            events = self.tape[start:]
        reads = set()
        for event in events:
            path = urlsplit(event["raw_request_line"].split()[1]).path
            params = event["params"]
            query = urlsplit(event["raw_request_line"].split()[1]).query
            require(len(query.split("&")) == len(params), "duplicate query key")
            require(event["method"] == "GET" and event["authenticated"] and event["tls"]
                    and event["response_status"] == 200, f"invalid signed GET {path}")
            reads.add((path, params.get("symbol"), params.get("fromId", params.get("orderId"))))
        if exhausted:
            require(reads == {("/api/v3/account", None, None)}, "exhausted archive was read again")
        elif self.prefix:
            for path in ("/api/v3/account", "/api/v3/openOrders"):
                require((path, None, None) in reads, f"missing {path}")
            if self.cuts[self.prefix - 1]["statement"] is not None:
                for symbol in SYMBOLS:
                    for path in ("/api/v3/allOrders", "/api/v3/myTrades"):
                        for cursor in ("0", None):
                            require((path, symbol, cursor) in reads, f"missing {symbol} {path} cursor={cursor}")
        return len(events)


def synthetic_lease(bins, lane, env):
    # Public test constants shared only with the Rust loopback placement peer.
    keys = dict(api_key="fixture-rv1-writer", hmac_secret="fixture-rv1-test-only")

    def credentials(action, data=None):
        result = subprocess.check_output(
            [bins / ("myrmeon-control" + EXE), "credentials", action], cwd=lane, env=env,
            input=json.dumps(data).encode() if data else b"", timeout=15, creationflags=FLAGS)
        return json.loads(result)

    require(credentials("status")["accounts"] == [], "credential profile is not empty")
    put = dict(action="put", expected_revision=0, command_id="rv1-" + secrets.token_hex(8),
               account_id="synthetic", venue="binance", product="SPOT", environment=MODE,
               signature_type="HMAC_SHA256", account_scope="7819", credentials=keys)
    require(credentials("apply", put)["account"]["verification"] == "NOT_TESTED", "fixture credential")
    return keys


def configure(lane, profile, pg, peer, funding, pin):
    require(pg["host"] == "127.0.0.1" and pg["database"] == "interval_test", "unexpected PG")
    require(peer.address.startswith("127.0.0.1:"), "nonlocal peer")
    require(funding["quote"] == "USDT" and Decimal(funding["total"]) == 10000, "opening total")
    allocations = [dict(strategy=name, asset="USDT", amount=row["cash"])
                   for name, row in sorted(funding["books"].items())]
    require("A" in funding["books"] and sum(Decimal(r["amount"]) for r in allocations) <= 10000,
            "invalid fixture allocation")
    boot = lane / "boot.txt"
    boot.write_text("rv1-" + secrets.token_hex(12), encoding="ascii")
    common = dict(token=secrets.token_hex(24), timeline=TIMELINE, boot_file=str(boot))
    journal = dict(common, bind=address(), pg=pg, max_received=200000, state_dir=str(lane / "journal"),
                   ready_file=str(lane / "journal-ready.json"))
    save(lane / "journal.json", journal)
    # The original allocations confer no manual or strategy permissions.
    domain = dict(account="synthetic", venue="binance", product="SPOT", domain_id="dom-operator",
                  risk_domain="operator", instrument="BTCUSDT",
                  spot_instruments=[dict(instrument="ETHUSDT", base="ETH", quote="USDT", strategies=[])])
    service = dict(
        common, bind=address(), control_token=secrets.token_hex(24), mode=MODE, domain=domain,
        logical_run="paper-i05", client_namespace="operator.run", base="BTC", quote="USDT", fee_bps=10,
        balances={"USDT": "10000"}, allocations=allocations, inventory=[],
        rate_capacity=1000, rate_refill_per_second=1000, order_deadline_ns=5_000_000_000,
        risk_contract_version="risk/1", capital=dict(cap="10000", policy="FIXED_CAPITAL"),
        limits=dict(max_order_notional="2000", min_order_notional="0.01",
                    max_in_flight_notional="50.05", max_open_orders=5, price_band_bps=10000),
        execution_authorizations=[],
        capital_fixture_authority_dir=str(profile),
        market_sources=[dict(venue="binance-spot", product="SPOT", instrument=symbol,
                             authorized_scope="data:controlled:read") for symbol in SYMBOLS],
        journal=dict(addr=journal["bind"], token=common["token"]),
        venue=dict(adapter="BINANCE_NATIVE_LOOPBACK", addr=peer.address, ca_der=str(TLS / "ca.der"),
                   credential_ref="synthetic", credential_revision=1),
        recovery=dict(pg=pg, controlled_spot_archive_sha256=pin),
        ready_file=str(lane / "service-ready.json"), status_file=str(lane / "service-status.json"),
        stop_file=str(lane / "stop.json"))
    save(lane / "service.json", service)


def owner_command(exe, test):
    return [exe, "--ignored", "--nocapture", test, "--test-threads=1"]


@contextmanager
def child(command, lane, env, name):
    log = lane / (name + ".log")
    with log.open("wb") as output:
        proc = subprocess.Popen(command, cwd=lane, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=subprocess.STDOUT, creationflags=FLAGS)
    try:
        yield proc
        require(proc.poll() is None, f"{name} exited before the requested interruption")
        proc.kill()
        require(proc.wait(timeout=10) == (1 if os.name == "nt" else -9),
                f"{name} did not terminate by the parent kill")
    except BaseException:
        if name.startswith("service-") and (lane / "peer.jsonl").exists():
            recent = [json.loads(line) for line in (lane / "peer.jsonl").read_text().splitlines()[-16:]]
            print("last requests", [(urlsplit(item["raw_request_line"].split()[1]).path, item["response_status"])
                                    for item in recent], flush=True)
        print(name, log.read_text(encoding="utf-8", errors="replace")[-1800:], flush=True)
        raise
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=10)


def wait_for(path, processes, accept, label):
    end = time.monotonic() + 35
    value = {}
    while time.monotonic() < end:
        for proc in processes:
            require(proc.poll() is None, f"{label}: child {proc.pid} exited {proc.returncode}")
        try:
            value = read(path)
        except (FileNotFoundError, PermissionError):
            pass
        else:
            if accept(value):
                return value
        time.sleep(0.04)
    fields = ("restore_epoch", "status", "restore_reason", "live_durable_prefix", "send_control")
    raise TimeoutError(f"{label}: {[(k, value.get(k)) for k in fields]}")


def query(db, sql):
    cur = db.cursor()
    try:
        cur.execute(sql)
        return [tuple(row) for row in cur.fetchall()]
    finally:
        cur.close()


def verify_journal(db, prefix, previous, cut, *, stream_id=STREAM):
    rows = query(db, """SELECT stream_id,epoch,sequence,event_id,payload
                        FROM myrmeon_journal.journal_events ORDER BY epoch,sequence""")
    marks_sql = """SELECT stream_id,epoch,durable_prefix,durable_digest
                   FROM myrmeon_journal.journal_streams ORDER BY epoch"""
    marks = query(db, marks_sql)
    require(len(rows) == prefix and rows[:len(previous)] == previous, f"unexpected Journal at {prefix}")
    # The first stopped Service must create epoch one through Journal IPC.
    # This connection only observes the resulting database state.
    expected = [(stream_id, 1, 0, ZERO)]
    for i, (stream, epoch, seq, digest, event) in enumerate(rows, 1):
        require((stream, epoch, seq) == (stream_id, i + 1, i), f"unexpected Journal identity {i}")
        expected.append((stream_id, epoch, i, digest))
    require(marks == expected, f"watermark mismatch at {prefix}: {marks}")
    if prefix:
        event = rows[-1][-1]
        doc = event["payload"]
        require(event["sequence"] == prefix and event["stream_epoch"] == prefix + 1
                and event["type"] == "RECOVERY_OBSERVED" and event["order_ref"] is None
                and event["strategy_instance"] is None and event["fill_ref"] is None
                and doc["disposition"] == "SPOT_INVENTORY_OBSERVED", f"unexpected event {prefix}")
        require(doc["previous_writer_epoch"] == 1 and doc["empty_prefix_sequence"] == 0
                and doc["empty_prefix_digest"] == ZERO
                and doc["previous_inventory_event"] == (rows[-2][3] if len(rows) > 1 else ZERO),
                f"broken predecessor {prefix}")
        scan = doc["scan"]
        require(scan["wallet"] == scan["after"] == cut["wallet"]
                and [o for page in scan["pages"] for o in page["orders"]] == cut["opens"],
                f"wrong wallet or orders at {prefix}")
        history = doc.get("historical_spot_evidence", {}).get("history", {}).get("body")
        require(history == cut["statement"], f"wrong history at {prefix}")
    return rows


def refusal(args, lane, env, db, peer, prefix, previous, fault):
    paths = [lane / ("service-status." + suffix) for suffix in ("epoch", "writer-lease")]
    before = [file.read_bytes() for file in paths]
    archive = lane / ("service.json" if fault == "resume" else "recovery-input.json")
    original = archive.read_bytes()
    local = fault in ("archive", "resume")
    start = peer.select(0 if local else prefix)
    peer.changes = 0
    try:
        if local:
            changed = read(archive)
            if fault == "resume":
                changed["allow_auto_recovery"] = True
            else:
                changed["cuts"][-1]["orders"].pop()
            save(archive, changed)
        else:
            peer.fault = fault
        result = subprocess.run(owner_command(args.test_owner, "rv1_run_service"), cwd=lane,
                                env=dict(env, MYRMEON_RV1_SERVICE="1"), timeout=20,
                                capture_output=True, creationflags=FLAGS)
        output = (result.stdout + result.stderr).decode(errors="replace")
        require(result.returncode == 101 and "on an `Err` value" in output, "expected startup refusal")
        if local:
            require("archive does not match" in output and peer.check(start, exhausted=False) == 0,
                    f"{fault} did not fail before native access: {output[-500:]}")
        else:
            require("controlled Spot statement commitment mismatch" in output,
                    f"{fault} did not reach the statement check: {output[-500:]}")
            require(peer.changes == (4 if fault == "fill" else 2) and peer.check(start) == 13,
                    f"expected both history windows to show the {fault} change")
        require(before == [file.read_bytes() for file in paths], "failed boot rotated writer")
        verify_journal(db, prefix - 1, previous, peer.cuts[prefix - 2])
    finally:
        peer.fault = None
        if local:
            archive.write_bytes(original)
    print(f"RV1 rejected cut={prefix} fault={fault} pages={peer.changes} unchanged lease and Journal", flush=True)


def original_receipts(bundle):
    expected = {"701": "A", "702": "B", "703": "desk-tickets", "705": "A", "706": "B", "707": "A"}
    receipts = {}
    for body in bundle["origins"]:
        ack = body["ack"]
        key = ack["venue_order_id"]
        require(body["schema"] == "myrmeon-spot-origin/1" and body["scope"] == bundle["funding"]["scope"]
                and body["scope"]["native_account_uid"] == 7819 and body["scope"]["writer_epoch"] == 1
                and ack["account"] == "synthetic" and ack["instrument"] == "BTCUSDT"
                and ack["provenance"] == "binance:controlled-spot-placement/1" and ack["kind"] == "ACCEPTED"
                and key not in receipts and body["owner"]["book"] == expected[key],
                f"unverified original order {key}")
        receipts[key] = body
    require(receipts.keys() == expected.keys() and len({r["logical_order"] for r in receipts.values()}) == 6,
            "incomplete original placement set")
    return receipts


def export_after_loss(args, root, lane, env):
    # Keep the synthetic credential profile. Discard the writer process and its
    # private scratch space before constructing any recovery scenario.
    original = root / "original"
    original.mkdir()
    command = owner_command(args.test_owner, "rv1_export_archive")
    writer_env = dict(env, MYRMEON_RV1_EXPORT="1", MYRMEON_RV1_STAGE="writer",
                      TMP=str(original), TEMP=str(original), TMPDIR=str(original))
    generated = ["archive.json", "recovery-input.json", "archive.sha256"]
    with child(command, original, writer_env, "writer") as writer:
        marker = wait_for(original / "original-ready.json", [writer], lambda m: m["pid"] == writer.pid,
                          "six durable placement receipts")
        require(marker["placements"] == 6 and marker["uid"] == 7819
                and re.fullmatch("[a-f0-9]{64}", marker["pin"]) and marker["pin"] != ZERO
                and not any((original / f).exists() for f in generated), "premature recovery input")
        witness = retain_gateway(root / "custody.json", (original / "retained.json").read_bytes(), marker["pin"])
        require(writer.poll() is None, "writer stopped before retention")
    retained = lane / "retained.json"
    witness.read()
    original_bytes = witness.path.read_bytes()
    retained.write_bytes(original_bytes)
    require(original.resolve() == root / "original" and root.name.startswith("rv1-spot-"),
            "unexpected writer scratch directory")
    # Windows can retain the terminated child's console log handle briefly
    # after wait(). Never let the compiler run until the directory is gone.
    deadline = time.monotonic() + 5
    while True:
        try:
            shutil.rmtree(original)
            break
        except PermissionError as exc:
            if getattr(exc, "winerror", None) != 32 or time.monotonic() >= deadline:
                raise
            time.sleep(0.05)
    require(not original.exists() and list(lane.iterdir()) == [retained], "unexpected survivor in recovery lane")
    bundle = read(retained)
    receipts = original_receipts(bundle)
    print("RV1 original killed after leased placements=6 uid=7819 writer_directory_removed=true", flush=True)

    def compile_inputs():
        result = subprocess.run(command, cwd=lane, capture_output=True, timeout=90, creationflags=FLAGS,
                                env=dict(env, MYRMEON_RV1_EXPORT="1", MYRMEON_RV1_STAGE="compiler",
                                         MYRMEON_RV1_ORIGINAL_PIN=marker["pin"]))
        return result.returncode, (result.stdout + result.stderr).decode(errors="replace")

    if args.faults:
        changed = read(retained)
        original_receipts(changed)["701"]["owner"]["book"] = "B"
        save(retained, changed)
        code, log = compile_inputs()
        require(code == 101 and "RV1 original commitment mismatch" in log
                and not any((lane / f).exists() for f in generated), "modified original was not rejected")
        retained.write_bytes(original_bytes)
        print("RV1 rejected altered owner of 701 before compiling recovery inputs", flush=True)
    code, log = compile_inputs()
    require(code == 0 and "RV1 compiled retained placements=6 account=synthetic uid=7819" in log
            and "1 passed" in log and retained.read_bytes() == original_bytes, log[-1400:])
    inputs = read(lane / "recovery-input.json")
    require(inputs["funding"]["body"] == bundle["funding"], "changed original funding")
    verify_claims(inputs["cuts"][-1], receipts, complete=True)
    return receipts, witness


def verify_claims(evidence, receipts, complete):
    claims = [entry["body"] for entry in evidence.get("origins", [])]
    ids = [body["ack"]["venue_order_id"] for body in claims]
    require(len(ids) == len(set(ids)) and all(receipts.get(k) == body for k, body in zip(ids, claims))
            and (not complete or set(ids) == receipts.keys()), "ownership differs from retained receipts")


def run(args, root):
    lane = root / "lane"
    lane.mkdir()
    profile = root / "isolated"
    profile.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("MYRMEON_")}
    env.update(LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile), MYRMEON_OPERATOR_ROOT=str(profile))
    keys = synthetic_lease(args.bin_dir, profile, env)
    receipts, witness = export_after_loss(args, root, lane, env)
    archive = read(lane / "archive.json")
    pin = (lane / "archive.sha256").read_text(encoding="ascii").strip()
    cuts = archive["cuts"]
    env[LAUNCH] = witness.launch(read(lane / "recovery-input.json"), cuts)
    require(re.fullmatch("[a-f0-9]{64}", pin) and len(cuts) == 18
            and all(c["wallet"]["uid"] == 7819 for c in cuts), "invalid RV1 export")
    with database(root, args.pg_bin) as db, closing(ArchivePeer(keys, lane, cuts)) as peer:
        db.cursor().execute("SET default_transaction_read_only = on")
        configure(lane, profile, read(root / "test.json")["pg"], peer, archive["funding"], pin)
        command = [args.bin_dir / ("myrmeon-journal" + EXE), "--config", lane / "journal.json"]
        previous = []
        until = args.through + (2 if args.through == 18 else 0)
        for step in range(until + 1):
            ready = lane / "journal-ready.json"
            ready.unlink(missing_ok=True)
            with child(command, lane, env, f"journal-{step}") as journal:
                wait_for(ready, [journal], lambda r: r.get("pid") == journal.pid, "Journal startup")
                prefix = min(step, 18)
                exhausted = step > 18
                epoch = step + 1
                if args.faults:
                    for fault in {1: ("resume",), 2: ("archive",), 7: ("order",),
                                  17: ("fee",), 18: ("fill", "order")}.get(step, ()):
                        refusal(args, lane, env, db, peer, step, previous, fault)
                start = peer.select(prefix)
                label = f"service-{epoch}"
                interrupt = args.interrupt and 1 <= step <= 18
                service_env = dict(env, MYRMEON_RV1_SERVICE="1")
                marker = lane / "before-reply.json"
                if interrupt:
                    marker.unlink(missing_ok=True)
                    service_env["MYRMEON_RV1_HOLD"] = str(prefix)
                with child(owner_command(args.test_owner, "rv1_run_service"), lane,
                           service_env, label) as proc:
                    procs = (proc, journal)
                    boot = wait_for(lane / "service-ready.json", procs,
                                    lambda r: r.get("restore_epoch") == epoch, label)
                    print("RV1 boot", epoch, boot["status"], boot["restore_reason"],
                          "prior", boot["durable_prefix"], flush=True)
                    require(boot["mode"] == MODE and boot["status"] == "BLOCKED" and boot["stopped"]
                            and not boot["economic_restore_complete"]
                            and boot["durable_prefix"] == min(18, max(0, step - 1))
                            and boot["recovery_correction_end"] == prefix, f"unsafe boot {epoch}")
                    if interrupt:
                        ack = wait_for(marker, procs, lambda a: a["pid"] == proc.pid, "unapplied Journal reply")
                        seen = verify_journal(db, prefix, previous, cuts[prefix - 1])
                        require(ack["epoch"] == epoch and ack["prior"] == prefix - 1
                                and ack["received_prefix"] == ack["durable_prefix"] == prefix
                                and ack["stream_id"] == STREAM and ack["verified_digest"] == seen[-1][3],
                                "wrong in-flight Journal acknowledgement")
                        print(f"RV1 committed before ACK application epoch={epoch} prefix={prefix}", flush=True)
                    status = wait_for(lane / "service-status.json", procs,
                                      lambda r: r.get("restore_epoch") == epoch and r.get("pid") == proc.pid
                                      and r.get("live_durable_prefix", -1) >= prefix - int(interrupt), label)
                    require(status["live_durable_prefix"] == prefix - int(interrupt) and status["gateway_stopped"]
                            and status["gateway_claimed"] == 0 and not status["economic_restore_complete"]
                            and status["send_control"] == "CREDENTIAL_RECONCILIATION_ONLY",
                            f"unexpected write state at {epoch}: {status.get('send_control')}")
                    if prefix >= 2:
                        proof = read(lane / "service-status.recovery.json")
                        expected = read(lane / "recovery-input.json")["cuts"][prefix - 1]
                        require(proof["current_epoch"] == epoch and proof["stream_id"] == STREAM
                                and proof["durable_prefix"] == len(previous)
                                and proof["durable_digest"] == previous[-1][3]
                                and proof["correction_end"] == prefix and proof["ledger_digest"] == expected["ledger"]
                                and proof["archive_exhausted"] is exhausted
                                and not proof["liability_recovered"] and not proof["can_recheck_personal"],
                                f"recovery digest or authority at {epoch}")
                        if prefix >= 13:
                            resources = proof["resources"]
                            cash, btc = (("20.02", "0.04") if prefix == 13 else
                                         ("16.016", "0.02") if prefix < 18 else ("10.01", "0"))
                            require(resources["USDT"]["effective_hold"] == cash and
                                    resources["BTC"]["effective_hold"] == btc, "incorrect cross-book hold")
                observed = verify_journal(db, prefix, previous, cuts[prefix - 1] if prefix else None)
                if interrupt:
                    require(observed == seen, "Journal changed during Service termination")
            previous = verify_journal(db, prefix, observed, cuts[prefix - 1] if prefix else None)
            if prefix:
                evidence = previous[-1][-1]["payload"].get("historical_spot_evidence", {})
                verify_claims(evidence, receipts, complete=prefix == 18)
            gets = peer.check(start, exhausted=exhausted)
            print(f"RV1 epoch={epoch} prefix={prefix} signed_gets={gets} writes=0 journal={journal.pid}", flush=True)
        print(f"RV1 verified prefix={len(previous)} writes=0", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bin-dir", "pg-bin", "test-owner"):
        parser.add_argument("--" + name, type=lambda p: Path(p).resolve(strict=True), required=True)
    parser.add_argument("--through", type=int, choices=range(19), default=18)
    parser.add_argument("--faults", action="store_true", help="reject a forged owner, altered archive and common omissions")
    parser.add_argument("--interrupt", action="store_true", help="kill the Service before applying each new durable reply")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="rv1-spot-") as tmp:
        run(args, Path(tmp).resolve())


if __name__ == "__main__":
    main()
