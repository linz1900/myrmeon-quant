"""Exercise tagged native IDs through ordinary Windows binaries and a private TLS peer."""
import argparse
import copy
import hashlib
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import time
from native_client_inventory import bind_inventory
from contextlib import ExitStack
from decimal import Decimal, ROUND_CEILING
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HERE = ROOT / "native/myrmeon-runtime/tests/binance_fixture"
sys.path.insert(0, str(HERE))
from verify import NativePeer, address, durable_rows, read as read_document, stop, until, write


def read(path):
    # Windows may briefly deny a concurrent open during atomic status replacement.
    for attempt in range(4):
        try:
            return read_document(path)
        except PermissionError:
            if path.name != "status.json" or attempt == 3:
                raise
            time.sleep(0.025)


def digest(row):
    return hashlib.sha256(json.dumps(row, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


class IsolatedPeer(NativePeer):
    complete = False
    omit = False
    handoff = False
    copied_history_row = None

    def reject_order(self, ordinal, params):
        return False if self.handoff else super().reject_order(ordinal, params)

    def inventory_page(self, params, trades):
        active = [pair for pair in self.orders.values() if pair[0]["symbol"] == params["symbol"]]
        if self.copied_history_row is not None and self.copied_history_row["symbol"] == params["symbol"]:
            active.append((self.copied_history_row, []))
        if self.omit and active:
            # Omit the same row across all pages and the latest-window read.
            active.pop(len(active) // 2)
        if trades:
            rows = [item for _, fills in active for item in fills]
            key, cursor = "id", "fromId"
        else:
            rows = [item for item, _ in active]
            key, cursor = "orderId", "orderId"
        limit = int(params["limit"])
        assert 1 <= limit <= 1000
        rows.sort(key=lambda item: item[key])
        if cursor not in params:
            return rows[-limit:]
        return [item for item in rows if item[key] >= int(params[cursor])][:limit]

    def route(self, method, path, params):
        if self.handoff:
            prefix = "/api/v3" if self.product == "SPOT" else "/fapi/v1"
            if path == "/myrmeon/local/client-bound":
                return 404, {"code": -1000, "msg": "no local history endpoint"}
            if method == "GET":
                if path in ("/api/v3/allOrderList", "/api/v3/openOrderList", "/fapi/v1/allAlgoOrders"):
                    return 200, []
                if path == prefix + "/allOrders":
                    return 200, self.inventory_page(params, False)
                if path == prefix + ("/myTrades" if self.product == "SPOT" else "/userTrades") and "orderId" not in params:
                    return 200, self.inventory_page(params, True)
            if method == "POST":
                result = super().route(method, path, params)
                row, trades = self.orders[params["newClientOrderId"]]
                stamp = row.get("transactTime", row.get("updateTime"))
                row.update(time=stamp, updateTime=stamp)
                if self.product == "SPOT":
                    row["orderListId"] = -1
                for trade in trades:
                    quote = Decimal(trade["qty"]) * Decimal(trade["price"])
                    trade["quoteQty"] = format(quote.quantize(Decimal("0.00000001"), rounding=ROUND_CEILING), "f")
                return result
        if method == "GET" and path == "/myrmeon/local/client-bound":
            assert params["account"] == self.account and params["namespace"] == self.namespace
            suffixes = [key.removeprefix(self.namespace+"-") for key in self.submitted]
            ordinals = [int(key) if key.isdecimal() else int(key[3:], 36) for key in suffixes]
            upper = max(ordinals, default=0)+1
            rows = [dict(order, trades=trades) for order, trades in self.orders.values()]
            if self.omit:
                rows.pop()
            inventory = dict(product=self.product, orders=rows, count=len(rows), next=None,
                             settlements=[], upper_exclusive=upper)
            return 200, dict(schema="myrmeon-local-client-bound/1", account=self.account,
                             namespace=self.namespace, venue="binance", challenge=params["challenge"],
                             exclusive=True, complete=self.complete, upper_exclusive=upper, inventory=inventory)
        if method == "GET" and path in ("/api/v3/openOrders","/fapi/v1/openOrders","/fapi/v1/openAlgoOrders"):
            return 200, []
        if method == "GET" and path in ("/api/v3/account","/fapi/v3/account","/fapi/v3/positionRisk"):
            # This independent simulator starts with exactly 10000 USDT and records only BUY fills.
            cash, base, margin = Decimal(10000), Decimal(0), Decimal(0)
            ceil = lambda n: n.quantize(Decimal("0.00000001"), rounding=ROUND_CEILING)
            for _, trades in self.orders.values():
                for fill in trades:
                    assert fill["side"] == "BUY"
                    qty = Decimal(fill["qty"])
                    amount = ceil(Decimal(fill["price"])*qty)
                    fee = Decimal(fill["commission"])
                    base += qty
                    if self.product == "SPOT":
                        cash -= amount
                        base -= fee
                    else:
                        cash -= fee
                        margin += ceil(amount/10)
            if path == "/api/v3/account":
                return 200, dict(uid=7819, accountType="SPOT", canTrade=True, openOrdersComplete=True,
                    openOrderCount=0, balances=[dict(asset="USDT", free=format(cash,"f"), locked="0"),
                    dict(asset="BTC", free=format(base,"f"), locked="0")])
            if path == "/fapi/v3/account":
                return 200, dict(assets=[dict(asset="USDT", walletBalance=format(cash,"f"),
                    openOrderInitialMargin="0", positionInitialMargin=format(margin,"f"))])
            return 200, [dict(symbol="BTCUSDT", positionSide="BOTH", positionAmt=format(base,"f"), markPrice="1")]
        return super().route(method, path, params)


def close_legacy(args, out, service, env):
    ready = read(out/"ready.json")
    control = dict(control_addr=service["bind"], mode=service["mode"], scope=ready["scope"],
        token=service["token"], control_token=service["control_token"], boot_file=service["boot_file"])
    cmd = [args.bin_dir/"myrmeon-control.exe", "--config", write(out/"control.json", control),
           "--action", "stop", "--reason", "maintenance-upgrade-native-tags"]
    subprocess.run(cmd, check=True, timeout=20, env=env, stdout=subprocess.DEVNULL)
    until(lambda: read(out/"status.json")["journal_stop_durable"], "legacy STOP")
    prior_stop = read(out/"stop.json")

    def request(kind, **kwargs):
        host, port = service["bind"].rsplit(":",1)
        assert host == "127.0.0.1"
        with socket.create_connection((host, int(port)), timeout=10) as stream:
            with stream.makefile("rb") as source:
                def exchange(doc):
                    body = json.dumps(doc).encode()
                    stream.sendall(len(body).to_bytes(4, "big") + body)
                    size = int.from_bytes(source.read(4), "big")
                    assert 0 < size <= 8_000_000
                    return json.loads(source.read(size))
                hello = exchange(dict(type="HELLO", role="CONTROL", token=service["token"],
                    boot_namespace=ready["boot_namespace"], logical_session="controlled-close", pid=os.getpid()))
                assert hello["type"] == "WELCOME"
                return exchange(dict(type=kind, command_id="native-tag-close", scope=ready["scope"],
                    mode=service["mode"], stop=prior_stop, control_token=service["control_token"], **kwargs))

    drain = request("SHUTDOWN_DRAIN")
    assert drain["status"] == "DRAINING", drain
    def sealed():
        status = read(out/"status.json")
        proof = status["shutdown"]
        return proof if proof and proof["phase"] == "SEALED" else None
    proof = until(sealed, "sealed legacy close")
    assert proof["proof"] == "JOURNAL_BOUNDARY"
    assert proof["writers_drained"] and proof["reports_drained"]
    assert request("SHUTDOWN_COMMIT", proof=proof)["status"] == "COMMITTED"
    return proof


def authorize_handoff(args, out, service, worker, reader, start, env, peer, rows, posts, reservation, close):
    """A scoped local controller may approve exactly this maintenance recovery."""
    ready = read(out/"ready.json")
    proof = read(out/"status.recovery.json")
    original_stop = read(out/"stop.json")
    grant, = service["execution_authorizations"]
    assert proof["durable_prefix"] == len(rows) and proof["durable_digest"] == close["digest"]
    assert ready["restore_epoch"] == 2 and ready["previous_writer"] and ready["current_writer"]
    assert ready["previous_writer"] != ready["current_writer"] and ready["economic_restore_complete"]
    assert ready["reconciled_in_memory"] and ready["stopped"] and ready["scope"] == original_stop["scope"]
    assert len(posts) == 3 and peer.submitted == set(posts)
    store = Path(service["recovery"]["approval_file"])
    config = read(out/"control.json")
    assert config["mode"] == service["mode"] == "LIVE_CONTROLLED"
    assert service["venue"]["addr"] == peer.address and peer.address.startswith("127.0.0.1:")
    assert config["scope"] == ready["scope"] and config["control_addr"] == service["bind"]
    assert config["control_addr"].startswith("127.0.0.1:")
    assert reservation["slots"][0]["generation"] == 1
    controller = secrets.token_hex(16)
    authority = "handoff-" + controller
    target = grant["strategy_id"]
    recovery = dict(previous_writer=ready["previous_writer"], current_writer=ready["current_writer"],
        previous_durable_prefix=proof["durable_prefix"], previous_durable_digest=proof["durable_digest"],
        correction_end=proof["correction_end"], account_witness_digest=proof["account_witness_digest"],
        started_utc_ns=ready["started_utc_ns"])
    policy = dict(account=peer.account, strategy=target, manifest=grant["manifest_digest"],
        program_digest=grant["program_digest"], previous_epoch=1, epoch=2, generation=2,
        maintenance_stop_sha256=digest(original_stop))
    replacement = dict(worker, reinitialize_approval="cold-ema-warmup-" + controller,
        ready_file=str(out/"resumed-worker-ready.json"), report_path=str(out/"resumed-worker-report.json"))
    wp = start("strategy-worker", replacement, "resumed-worker")

    def restored():
        if wp.poll() is not None:
            raise RuntimeError("Worker failed to restore its original strategy")
        doc = read(out/"resumed-worker-ready.json")
        assert doc["status"] != "BLOCKED", doc
        return doc

    resumed = until(restored, "replacement strategy")
    now = time.time_ns()
    assert now >= ready["started_utc_ns"]
    approval = dict(approval_ref=authority, scope=ready["scope"], mode=service["mode"],
        risk_domain=service["domain"]["risk_domain"], stream_id="domain:"+service["domain"]["domain_id"],
        purpose="CONTROLLED_SEND_REAUTHORIZATION", controller_instance=controller, issued_at_ns=now,
        expires_at_ns=now+60_000_000_000, max_uses=1, used=0, policy=policy,
        witness=dict(controller_instance=controller, recovery=recovery, previous_writer_exited=True,
                     observed_at_ns=now, parent_control="AUTHORIZED"))
    bad = dict(approval, approval_ref=authority+"-other", policy=dict(policy, maintenance_stop_sha256="0"*64))
    write(store, dict(schema="myrmeon-recovery-approval-store/1", approvals=[bad,approval]))
    dataset = out/"continuation.jsonl"
    original = Path(reader["dataset"]).read_bytes().splitlines(keepends=True)
    dataset.write_bytes(b"".join(original[7:20]))
    rp = start("reader", dict(reader, dataset=str(dataset), limit=10, interval_ms=430,
        raw_dir=str(out/"continuation-raw"), ready_file=str(out/"continuation-ready.json")), "continuation")

    def control(ref):
        command = [args.bin_dir/"myrmeon-control.exe", "--config", out/"control.json",
            "--action", "start-recovered-controlled", "--strategy", target, "--approval", ref]
        result = subprocess.run(command, capture_output=True, check=True, timeout=10, env=env)
        return json.loads(result.stdout)

    def verify_stop():
        status = read(out/"status.json")
        if not status["last_cut_sequence"]:
            return False
        result = control(bad["approval_ref"])
        write(out/"denied-handoff-reply.json", result)
        assert result["status"] == "BLOCKED", result
        return result if result["reason"] not in ("STRATEGY_STATE_REQUIRED", "FRESH_EXECUTION_SOURCE_REQUIRED") else False

    denial = until(verify_stop, "mismatched maintenance seal", 6)
    assert "DOMAIN" in denial["reason"], denial
    assert read(out/"stop.json") == original_stop and peer.submitted == set(posts)
    assert read(store)["approvals"] == [bad, approval]
    reply = control(authority)
    write(out/"handoff-reply.json", reply)
    assert reply["status"] == "PENDING" and reply["generation"] == 2, reply
    assert rp.wait(20) == 0

    def settled():
        s = read(out/"status.json")
        return s if s["gateway_sent"] > 0 and s["send_control"] == "SCOPED_RESTART_AUTHORIZED" and (
            s["native_client_ids"]["state"] == "CONFIRMED" and s["seq"] == s["journal_durable"]
            and not s["open_orders"] and s["fills"] == 3+s["gateway_sent"]) else None

    status = until(settled, "settled post-maintenance tagged write", 10)
    assert status["auth_generation"] == 2 and not status["gateway_stopped"]
    assert [a.get("used") for a in read(store)["approvals"]] == [0,1]
    assert not (out/"stop.json").exists()
    archived, = out.glob("stop.maintenance-*.json")
    assert read(archived) == original_stop
    again = control(authority)
    assert again["status"] == "BLOCKED", again
    current = durable_rows(service["recovery"]["pg"], service["logical_run"])
    assert current[:len(rows)] == rows
    history = [e for e in current if e["type"] == "CLIENT_RANGE_RESERVED"]
    active = next(e for e in history if e["payload"]["slots"][0]["generation"] == 2)
    slot = active["payload"]["slots"][0]
    assert slot["book"] == target and slot["contract_instance"] != reservation["slots"][0]["contract_instance"]
    assert active["payload"]["start"] >= reservation["end_exclusive"]
    wire = [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"]
    assert wire[:3] == posts and len(set(wire)) == len(wire) == status["fills"]
    suffixes = [cid.removeprefix(peer.namespace+"-") for cid in wire[3:]]
    assert suffixes and all(len(key) == 10 and key.startswith("S01") for key in suffixes)
    start_index = active["payload"]["start"]
    assert [int(key[3:], 36) for key in suffixes] == list(range(start_index, start_index+len(suffixes)))
    installed = [e for e in current[len(rows):] if e["type"] == "ORDER_INSTALLED"]
    assert [e["payload"]["client_order_id"] for e in installed] == wire[3:]
    assert all(e["sequence"] > active["sequence"] and e["strategy_instance"] == target for e in installed)
    assert all(e["authenticated"] and "/myrmeon/local/" not in e["raw_request_line"] for e in peer.tape)
    assert any("/allOrders?" in e["raw_request_line"] and e["params"].get("orderId") for e in peer.tape)
    stop(wp)
    return dict(wire=wire, restart_posts=0, before_grant_posts=0, granted_posts=len(suffixes),
        denial=denial["reason"], reauthorization=reply["reason"], repeated=again["reason"],
        consumed=[0,1], activation=active["payload"], worker=resumed.get("restore"),
        end_durable=len(current), end_fills=status["fills"], end_control=status["send_control"])


def copied_native_check(args, out, service, peer, start, pg, scope, result):
    """A reused tag on a different venue order must remain external and block the writer."""
    rows = durable_rows(pg, scope)
    marker = (out/"status.epoch").read_bytes()
    copied = result["wire"][-1]
    old, _ = peer.orders[copied]
    native = max(order["orderId"] for order, _ in peer.orders.values()) + 31
    # A distinct expired IOC has neither an execution nor an open hold. Only
    # the reverse index can reveal it. Do not modify the original lookup.
    duplicate = dict(old, orderId=native, executedQty="0", status="EXPIRED")
    begin = len(peer.tape)
    peer.copied_history_row = duplicate
    try:
        attempt = start("trading-service", service, "copied-native")
        assert attempt.wait(50) != 0
        cut = read(out/"status.recovery.json")
        write(args.output/(peer.product+"-copied-cut.json"), cut)
        assert cut["status"] == "BLOCKED" and not cut["recovery_proof"]["reverse_inventory"], cut
        assert "NATIVE_CLIENT_INVENTORY_UNVERIFIED" in (out/"copied-native.log").read_text()
        assert not cut["liability_recovered"] and not cut["reconciled_in_memory"]
        assert cut["reason"] == "NATIVE_CLIENT_INVENTORY_UNVERIFIED"
        details = cut["unmatched_client_candidates"]
        assert not details["details_truncated"]
        extra, = details["orders"]
        assert extra["attribution"] == "EXTERNAL" and extra["native_id_type"] == "orderId"
        assert extra["native_id"] == str(native) and extra["instrument"] == old["symbol"]
        alias, = extra["aliases"]
        assert alias["source"] == "clientOrderId" and alias["client_order_id"] == copied
        hint = alias["candidate"]
        slot = result["activation"]["slots"][0]
        assert hint["candidate_only"] is True and hint["ordinal"] == int(copied[-7:], 36)
        assert all(hint[key] == slot[key] for key in ("slot", "book", "generation",
            "strategy_version", "contract_instance", "activation")), hint
        assert (out/"status.epoch").read_bytes() == marker and durable_rows(pg, scope) == rows
        reads = peer.tape[begin:]
        assert reads and all(r["method"] == "GET" and r["authenticated"] for r in reads)
        assert sum(1 for r in reads if "/allOrders?" in r["raw_request_line"]
                   and duplicate in r["response"]) >= 2
        return dict(native_id=native, original_native_id=old["orderId"], candidate=hint,
            attribution="EXTERNAL", status=cut["status"], posts=0, durable=len(rows),
            authenticated_reads=len(reads))
    finally:
        peer.copied_history_row = None


def stale_snapshot(args, out, pg, env, scope, rows):
    """Copy only this script's disposable PG and metadata before the next reservation."""
    assert pg["host"] == "127.0.0.1" and pg["user"] == "rv2" and pg["database"] == "postgres"
    assert out.parent.parent == args.output.resolve() and (out.parent/"db"/"PG_VERSION").is_file()
    assert pg["password"] + "\n" == (out.parent/"pw").read_text()
    child = dict(env, PGPASSWORD=pg["password"], PGCONNECT_TIMEOUT="5", PGSSLMODE="disable")
    def run(tool, *options):
        subprocess.run([args.pg_bin/(tool+".exe"), "-w", "-h", pg["host"], "-p", str(pg["port"]),
                        "-U", pg["user"], *options], check=True, timeout=45, env=child)

    backup = out/"first-epoch.dump"
    run("pg_dump", "-Fc", "-d", "postgres", "-f", backup)
    old = dict(pg, database="stale_" + secrets.token_hex(6))
    empty = dict(pg, database="empty_" + secrets.token_hex(6))
    for dest in (old, empty):
        run("createdb", "--maintenance-db=postgres", "-T", "template0", dest["database"])
    run("pg_restore", "-e", "-d", old["database"], backup)
    assert durable_rows(old, scope) == rows
    names = ("status.epoch", "status.writer-lease", "status.paper-namespace.json")
    metadata = {name: (out/name).read_bytes() for name in names}
    return old, empty, metadata, read(out/"synthetic.native-range.json")


def reject_stale(snapshot, out, service, journal, start, peer, rows, newer):
    """Keep the account frontier current while replaying a coherent older backup."""
    old, empty, metadata, prior = snapshot
    scope = service["logical_run"]
    pin = out/"synthetic.native-range.json"
    current = read(pin)
    assert prior["epoch"] == 1 and current["epoch"] == 2
    assert prior["end_exclusive"] < current["end_exclusive"]
    assert prior["event_id"] == next(r["event_id"] for r in reversed(rows) if r["type"] == "CLIENT_RANGE_RESERVED")
    assert current["event_id"] == next(r["event_id"] for r in reversed(newer) if r["type"] == "CLIENT_RANGE_RESERVED")
    posts = [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"]

    def blocked(db, label, ranged):
        ready = out/(label+"-journal-ready.json")
        address_j = address()
        start("journal", dict(journal, pg=db, bind=address_j, state_dir=str(out/label),
                              ready_file=str(ready)), label+"-journal")
        until(lambda: read(ready), "isolated rollback Journal")
        config = dict(service, journal=dict(service["journal"], addr=address_j),
                      recovery=dict(service["recovery"], pg=db))
        if not ranged:
            config.update(recovery=dict(pg=db), status_file=str(out/"empty.json"),
                          ready_file=str(out/"empty-ready.json"), stop_file=str(out/"empty-stop.json"))
        proc = start("trading-service", config, label)
        assert proc.wait(30) != 0
        assert "NATIVE_CLIENT_FRONTIER_UNVERIFIED" in (out/(label+".log")).read_text()
        assert read(pin) == current
        assert [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"] == posts

    # The namespace registration pins the canonical status path. Use the
    # exact transient path for the restore, then put back every latest byte.
    latest = {name: (out/name).read_bytes() for name in metadata}
    try:
        for name, data in metadata.items():
            (out/name).write_bytes(data)
        blocked(old, "stale-backup", True)
        assert all((out/name).read_bytes() == data for name, data in metadata.items())
        assert durable_rows(old, scope) == rows
    finally:
        for name, data in latest.items():
            (out/name).write_bytes(data)
    blocked(empty, "policy-removed", False)
    assert not (out/"empty.epoch").exists() and not durable_rows(empty, scope)
    assert durable_rows(service["recovery"]["pg"], scope) == newer
    return dict(old_frontier=prior, independent_frontier=current, stale_prefix=len(rows),
                current_prefix=len(newer), stale_posts=0, policy_removed_posts=0,
                rejection="NATIVE_CLIENT_FRONTIER_UNVERIFIED")


def exercise(args, work, pg, product):
    out = work / product
    out.mkdir()
    run = secrets.token_hex(10)
    scope = "rv2-" + run
    strategy = "rv2-native"
    common = dict(boot_file=str(out/"boot"), logical_run=scope, timeline="native-range")
    synthetic = dict(api_key="fixture-" + secrets.token_hex(8), hmac_secret="fixture-" + secrets.token_hex(24))
    env = dict(os.environ, LOCALAPPDATA=str(out), XDG_DATA_HOME=str(out))
    with ExitStack() as resources:
        peer = IsolatedPeer(product, synthetic, out)
        resources.callback(peer.close)
        peer.handoff = args.handoff
        first_ms = time.time_ns() // 1_000_000 - 5000
        peer.account, peer.namespace = "local-" + run, "lane-" + run

        if args.long_prefix:
            peer.namespace += "0000000"  # 32 bytes leave no digit after the class and slot.

        def start(name, doc, label=None):
            label = label or name
            with (out / (label + ".log")).open("wb") as stream:
                process = subprocess.Popen([args.bin_dir/("myrmeon-" + name + ".exe"), "--config",
                    write(out/(label + ".json"), doc)], stdout=stream, stderr=stream, env=env)
            resources.callback(stop, process)
            return process

        journal = dict(bind=address(), token="local-journal", boot_file=common["boot_file"], pg=pg,
                       state_dir=str(out/"journal"), ready_file=str(out/"jr-ready.json"))
        start("journal", journal)
        until(lambda: read(out/"jr-ready.json"), "Journal startup")
        service = dict(common, mode="LIVE_CONTROLLED", bind=address(), token="local-ipc", control_token="local-control",
            domain=dict(domain_id=scope, risk_domain=scope, account=peer.account,
                        venue="binance", instrument="BTCUSDT", product=product),
            base="BTC", quote="USDT", fee_bps=10, limits=dict(max_order_notional="2000", min_order_notional="1",
            max_in_flight_notional="6000", max_open_orders=16, price_band_bps=500),
            capital=dict(policy="FIXED_CAPITAL", cap="5000"),
            client_namespace=peer.namespace, order_deadline_ns=5_000_000_000, risk_contract_version="risk/1",
            balances={"USDT":"10000"}, allocations=[dict(strategy=strategy, asset="USDT", amount="5000")], inventory=[],
            venue=dict(adapter="BINANCE_NATIVE_LOOPBACK", addr=peer.address,
                       fixture_credentials=str(write(out/"synthetic.json", synthetic)), ca_der=str(HERE/"ca.der")),
            journal=dict(addr=journal["bind"], token=journal["token"]), recovery=dict(pg=pg, native_client_range=True),
            ready_file=str(out/"ready.json"), status_file=str(out/"status.json"), stop_file=str(out/"stop.json"),
            rate_capacity=100, rate_refill_per_second=100,
            market_sources=[dict(venue="binance", product=product, instrument="BTCUSDT",
                                 authorized_scope="data:controlled:read", channels=["BOOK_SNAPSHOT","OBSERVATION"])])
        worker = read(HERE/"strategy.json")
        for source in worker["source_bindings"]:
            source.update(venue="binance", product=product)

        def configure(worker, strategy, label):
            compose = dict(action="compose", strategy_id=strategy, strategy_version="tag1",
                execution_scope=dict(venue="binance", instrument="BTCUSDT", product=product),
                source_bindings=worker["source_bindings"], decision_triggers=worker["decision_triggers"],
                component_plan=worker["component_plan"], program=worker["program"],
                order_deadline_ns=service["order_deadline_ns"])
            result = subprocess.run([args.bin_dir/"myrmeon-replay.exe", "--research"],
                input=json.dumps(compose), capture_output=True, text=True, check=True, env=env)
            response = json.loads(result.stdout)
            assert response["ok"], response.get("validation")
            manifest = response["request"]["manifest"]
            worker.update(manifest=manifest, component_plan=manifest["calculation_plan"],
                authorized_capabilities=manifest["authorized_capabilities"], service_addr=service["bind"],
                token=service["token"], boot_file=common["boot_file"], logical_run=scope,
                strategy_id=strategy, venue="binance", instrument="BTCUSDT", mode=service["mode"], product=product,
                state_path=str(out/f"{label}.bin"), log_path=str(out/f"{label}.jsonl"),
                ready_file=str(out/f"{label}-ready.json"), report_path=str(out/f"{label}-report.json"))
            grant = dict(schema="myrmeon-strategy-execution-authorization/1",
                authorization_ref="static-native-" + strategy if args.multi else "static-native", strategy_id=strategy, strategy_version=manifest["strategy_version"],
                manifest_digest=digest(manifest), program_digest=digest(worker["program"]),
                max_order_deadline_ns=service["order_deadline_ns"], auth_generation=1)
            return grant

        # Complementary rules split the same three post-warmup observations.
        # Both books use one account and one ordinal sequence.
        if args.multi:
            second = strategy + "-b"
            other = copy.deepcopy(worker)
            for spec, op in ((worker, "LE"), (other, "GT")):
                when = spec["program"]["rules"][0]["when"]
                when["op"] = op
                when["right"]["value"] = "0.99997"
            service["allocations"] = [dict(strategy=name, asset="USDT", amount="2500")
                                      for name in (strategy, second)]
        service["execution_authorizations"] = [configure(worker, strategy, "worker")]
        if args.multi:
            service["execution_authorizations"].append(configure(other, second, "worker-b"))
            # Use a complete account here so the later missing-bound control
            # cannot conceal a failure to validate a grant before adoption.
            peer.complete = True
            stale = copy.deepcopy(service)
            stale["execution_authorizations"][1]["auth_generation"] = 2
            unallocated = dict(service, allocations=service["allocations"][:1])
            for label, invalid in (("stale-generation", stale), ("missing-book", unallocated)):
                refused = start("trading-service", invalid, label)
                assert refused.wait(20) != 0
                assert "NATIVE_CLIENT_ID_BOUND_UNVERIFIED" in (out/(label + ".log")).read_text()
                assert not (out/"status.epoch").exists() and not durable_rows(pg, scope)
                assert not peer.submitted and not any(e["method"] == "POST" for e in peer.tape)
            peer.complete = False
        if args.long_prefix:
            peer.complete = True
            refused = start("trading-service", service, "long-prefix")
            assert refused.wait(20) != 0 and not peer.submitted
            assert "NATIVE_CLIENT_ID_BOUND_UNVERIFIED" in (out/"long-prefix.log").read_text()
            assert not durable_rows(pg, scope) and not (out/"status.epoch").exists()
            if not args.decimal:
                return dict(product=product, namespace=peer.namespace, wire=[], durable=0, reason="no tagged width")
            service["recovery"]["native_client_format"] = "DECIMAL"
            peer.complete = False
        if args.legacy:
            peer.complete = True
            legacy = dict(service, recovery=dict(pg=pg))
            process = start("trading-service", legacy)
            until(lambda: read(out/"ready.json"), "original legacy Service")
        else:
            denied = start("trading-service", service, "unknown-bound")
            assert denied.wait(20) != 0 and not peer.submitted
            assert "NATIVE_CLIENT_ID_BOUND_UNVERIFIED" in (out/"unknown-bound.log").read_text()
            assert not durable_rows(pg, scope)
            peer.complete = True
            process = start("trading-service", service)
            until(lambda: read(out/"status.json")["native_client_ids"]["state"] == "CONFIRMED", "durable registration")
            rows = durable_rows(pg, scope)
            reservation, = [e for e in rows if e["type"] == "CLIENT_RANGE_RESERVED"]
            r = reservation["payload"]
            grants = service["execution_authorizations"]
            assert len({slot["contract_instance"] for slot in r["slots"]}) == len(grants)
            for i, (slot, grant) in enumerate(zip(r["slots"], grants, strict=True), 1):
                assert slot["book"] == grant["strategy_id"] and slot["generation"] == 1 and slot["slot"] == i
                assert slot["activation"] == digest(grant)
            assert r["namespace"] == peer.namespace
            assert r["format"] == ("DECIMAL" if args.decimal else "TAGGED_V1")
            if args.decimal:
                assert r["schema"] == "myrmeon-client-range/4"
                assert 1 < r["end_exclusive"] < 1000
            assert r["start"] == r["verified_upper_bound"] == 1 and not peer.submitted
        if args.multi:
            wrong = copy.deepcopy(other)
            wrong["program"]["rules"][0]["action"]["cash_bps"] = 105
            rejected = start("strategy-worker", wrong, "wrong-program")
            assert rejected.wait(20) != 0
            assert "NATIVE_CLIENT_ACTIVATION_MISMATCH" in (out/"wrong-program.log").read_text()
            assert not peer.submitted and durable_rows(pg, scope) == rows
            second_process = start("strategy-worker", other, "strategy-worker-b")
            until(lambda: read(out/"worker-b-ready.json"), "second Worker startup")
        strategy_process = start("strategy-worker", worker)
        until(lambda: read(out/"worker-ready.json"), "Worker startup")
        reader = dict(common, service_addr=service["bind"], token=service["token"],
            dataset=str(ROOT/"datasets/synthetic-spot-600.jsonl"), ready_file=str(out/"reader-ready.json"),
            raw_dir=str(out/"raw"), venue="binance", instrument="BTCUSDT", interval_ms=150,
            loop=False, limit=7, feed_mode="legacy", publish_depth=5, raw_queue=1024,
            authorized_scope="data:controlled:read", product=product)
        assert start("reader", reader).wait(20) == 0

        def settled():
            s = read(out/"status.json")
            if args.legacy:
                return s if (s["fills"] == 3 and s["gateway_sent"] == 3 and not s["open_orders"]
                             and s["journal_durable"] == s["seq"]) else None
            ids = s["native_client_ids"]
            return s if (s["fills"] == 3 and s["gateway_sent"] == 3 and not s["open_orders"] and s["journal_durable"] == s["seq"]
                and ids["state"] == "CONFIRMED" and not ids["renewal_pending"]
                and ids["reserved_end_exclusive"] > r["end_exclusive"]) else None

        status = until(settled, "native fills")
        posts = [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"]
        assert posts and all(e["authenticated"] for e in peer.tape)
        if args.legacy:
            assert posts == [peer.namespace + "-" + str(i) for i in range(1,4)]
            proof = close_legacy(args, out, service, env)
            stop(strategy_process)
            stop(process)
            rows = durable_rows(pg, scope)
            assert rows[-1]["type"] == "SHUTDOWN_BOUNDARY_RECORDED"
            original = read(out/"status.epoch")
            if args.handoff:
                # Reconcile the sealed pre-upgrade tape with each independent ledger row.
                installed = [e["payload"]["client_order_id"] for e in rows if e["type"] == "ORDER_INSTALLED"]
                assert installed == posts and len(installed) == 3 and len(peer.orders) == 3
                assert proof["sequence"] == len(rows) and proof["obligation_count"] == 0
                original_inventory = [dict(symbol=o["symbol"], clientOrderId=o["clientOrderId"],
                    orderId=o["orderId"], tradeIds=[t["id"] for t in fills])
                    for o, fills in peer.orders.values()]
                assert [o["clientOrderId"] for o in original_inventory] == installed
                service["recovery"]["approval_file"] = str(out/"approval.json")
                bind_inventory(service, out/"original-inventory.json", uid="7819" if product=="SPOT" else "CtrlMargin",
                    first_ms=first_ms, upper_exclusive=4, orders=original_inventory)
                peer.omit = True
                missing = start("trading-service", service, "omitted-middle")
                assert missing.wait(30) != 0
                assert read(out/"status.epoch") == original and durable_rows(pg, scope) == rows
                assert peer.submitted == set(posts)
                assert any("/allOrders?" in e["raw_request_line"] for e in peer.tape)
                peer.omit = False
            restart = start("trading-service", service, "adoption")
            def adopted():
                if restart.poll() is not None:
                    raise RuntimeError("Legacy adoption refused")
                current = read(out/"status.json")
                if current["pid"] != restart.pid:
                    return None
                return current if current["native_client_ids"]["state"] == "CONFIRMED" else None
            after = until(adopted, "verified decimal history", 30)
            current = read(out/"status.epoch")
            assert after["gateway_stopped"] and after["stopped"] and after["gateway_sent"] == 0
            assert after["fills"] == 3 and after["economic_restore_complete"]
            assert after["send_control"] == "PARENT_STOP"
            assert original["origin"] == current["origin"]
            adopted_rows = durable_rows(pg, scope)
            assert adopted_rows[:len(rows)] == rows
            row, = [e["payload"] for e in adopted_rows if e["type"] == "CLIENT_RANGE_RESERVED"]
            assert row["namespace"] == peer.namespace and row["start"] == 4 and row["format"] == "TAGGED_V1"
            assert row["slots"][0]["activation"] == digest(service["execution_authorizations"][0])
            assert [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"] == posts
            if args.handoff:
                result = authorize_handoff(args, out, service, worker, reader, start, env, peer, rows, posts, row, proof)
                if args.mixed_reopen:
                    stop(restart)
                    result["copied_native"] = copied_native_check(args, out, service, peer, start, pg, scope, result)
                    mixed = []
                    for epoch in (3, 4):
                        prior = durable_rows(pg, scope)
                        before_range = [r for r in prior if r["type"] == "CLIENT_RANGE_RESERVED"][-1]
                        next_writer = start("trading-service", service, f"mixed-{epoch}")
                        def verified():
                            if next_writer.poll() is not None:
                                raise RuntimeError(f"mixed native inventory refused on epoch {epoch}")
                            try:
                                current_status = read(out/"status.json")
                            except PermissionError:
                                return None
                            if current_status["pid"] != next_writer.pid:
                                return None
                            return current_status if (current_status["economic_restore_complete"]
                                and current_status["native_client_ids"]["state"] == "CONFIRMED"
                                and current_status["journal_durable"] == current_status["seq"]) else None
                        recovered = until(verified, f"mixed history epoch {epoch}", 50)
                        assert recovered["restore_epoch"] == epoch
                        assert recovered["gateway_stopped"] and recovered["stopped"] and not recovered["gateway_sent"]
                        assert recovered["send_control"] == "AWAITING_SEND_GRANT"
                        assert recovered["fills"] == len(result["wire"])
                        assert read(out/"status.epoch")["origin"] == original["origin"]
                        proof_now = read(out/"status.recovery.json")["recovery_proof"]
                        assert all(proof_now[k] for k in ("reverse_inventory","account_history","local_order_coverage"))
                        history_now = durable_rows(pg, scope)
                        assert history_now[:len(prior)] == prior
                        new_range, = [r["payload"] for r in history_now[len(prior):]
                                       if r["type"] == "CLIENT_RANGE_RESERVED"]
                        assert new_range["predecessor"] == before_range["event_id"]
                        assert new_range["start"] == before_range["payload"]["end_exclusive"]
                        assert new_range["namespace"] == peer.namespace
                        assert [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"] == result["wire"]
                        assert not any("/myrmeon/local/" in e["raw_request_line"] for e in peer.tape)
                        mixed.append(dict(epoch=epoch, original_durable=len(prior), end_durable=len(history_now),
                            start=new_range["start"], fills=recovered["fills"], posts=0,
                            control=recovered["send_control"], proof=proof_now))
                        stop(next_writer)
                    result["mixed_reopens"] = mixed
                return dict(scope=scope, close=proof, origin=current["origin"], reservation=row,
                    durable=len(rows), recovered_durable=len(adopted_rows), missing_row_posts=0,
                    send_control=after["send_control"], fills=after["fills"], **result)
            return dict(scope=scope, wire=posts, close=proof, origin=current["origin"], reservation=row,
                        durable=len(rows), recovered_durable=len(adopted_rows), restart_posts=0,
                        send_control=after["send_control"], fills=after["fills"])
        slots = (2, 1, 2) if args.multi else (1, 1, 1)
        if args.decimal:
            assert posts == [f"{peer.namespace}-{i}" for i in range(1, 4)], posts
            assert status["native_client_ids"]["format"] == "DECIMAL"
        else:
            assert posts == [f"{peer.namespace}-S{slot:02d}{i:07d}" for i, slot in enumerate(slots, 1)], posts
        rows = durable_rows(pg, scope)
        first, extension = [e for e in rows if e["type"] == "CLIENT_RANGE_RESERVED"]
        successor = extension["payload"]
        assert first == reservation and successor["start"] == r["end_exclusive"]
        assert successor["predecessor"] == successor["recovery_anchor"] == first["event_id"]
        assert successor["end_exclusive"] == status["native_client_ids"]["reserved_end_exclusive"]
        assert all(successor[k] == r[k] for k in ("slots","writer_epoch","session_id","namespace","opening_digest"))
        fills = [e["payload"]["report"]["client_order_id"] for e in rows if e["type"] == "FILL_APPLIED"]
        assert len(fills) == status["fills"] and set(fills).issubset(set(posts))
        details = {}
        if args.multi:
            expected = {client: grants[slot-1]["strategy_id"] for client, slot in zip(posts, slots, strict=True)}
            observed = {e["payload"]["client_order_id"]: e["strategy_instance"]
                        for e in rows if e["type"] == "ORDER_INSTALLED"}
            assert expected == observed, observed
            details = dict(books=observed, refused_before_epoch=["stale-generation", "missing-book"],
                           wrong_program="NATIVE_CLIENT_ACTIVATION_MISMATCH", wrong_program_posts=0)
            control = dict(control_addr=service["bind"], mode=service["mode"], scope=read(out/"ready.json")["scope"],
                token=service["token"], control_token=service["control_token"], boot_file=service["boot_file"])
            control_path = write(out/"control.json", control)

            def observe(client, account=peer.account):
                cmd = [args.bin_dir/"myrmeon-control.exe", "--config", control_path,
                       "--action", "status", "--account", account, "--venue", "binance",
                       "--product", product, "--client-order-id", client]
                result = subprocess.run(cmd, capture_output=True, timeout=20, check=True, env=env)
                note = json.loads(result.stdout)["client_tag_observation"]
                assert note["source"] == "SUPPLIED_CLIENT_ID" and note["attribution"] == "EXTERNAL"
                assert note["management_authorized"] is False and note["ownership_proven"] is False
                return note

            checks = dict(copied=observe(posts[0]), unissued=observe(peer.namespace + "-S020000004"),
                          changed_slot=observe(peer.namespace + "-S010000001"),
                          wrong_account=observe(posts[0], "other-account"), wrong_prefix=observe("x" + posts[0]))
            for key, ordinal in (("copied", 1), ("unissued", 4)):
                hint = checks[key]["candidate"]
                assert hint["candidate_only"] is True and hint["ordinal"] == ordinal, checks
                assert all(hint[k] == v for k, v in r["slots"][1].items()), hint
                interval = first if ordinal < r["end_exclusive"] else extension
                assert hint["range_event_id"] == interval["event_id"], hint
            assert all(checks[k]["candidate"] is None for k in ("changed_slot", "wrong_account", "wrong_prefix"))
            assert rows == durable_rows(pg, scope)
            assert posts == [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"]
            details["candidate_checks"] = checks
            stop(second_process)
        stop(strategy_process)
        stop(process)
        before = (out/"status.epoch").read_bytes()
        changed = "x" + peer.namespace[1:] if args.decimal else "other-" + run
        renamed = start("trading-service", dict(service, client_namespace=changed), "namespace-change")
        assert renamed.wait(20) != 0
        assert "invalid prior Service epoch or opening identity" in (out/"namespace-change.log").read_text()
        peer.omit = True
        blocked = start("trading-service", service, "incomplete-inventory")
        assert blocked.wait(30) != 0
        assert "NATIVE_CLIENT_INVENTORY_UNVERIFIED" in (out/"incomplete-inventory.log").read_text()
        assert (out/"status.epoch").read_bytes() == before and rows == durable_rows(pg, scope)
        blocked_cut = read(out/"status.recovery.json")
        assert blocked_cut["status"] == "BLOCKED" and not blocked_cut["recovery_proof"]["reverse_inventory"]
        write(args.output/(product+"-incomplete-cut.json"), blocked_cut)
        peer.omit = False
        snapshot = stale_snapshot(args, out, pg, env, scope, rows) if args.stale_db else None
        restart = start("trading-service", service, "restart")

        def recovered():
            if restart.poll() is not None:
                raise RuntimeError("Recovery rejected the complete inventory")
            s = read(out/"status.json")
            return s if (s["pid"] == restart.pid and s["economic_restore_complete"]
                         and s["native_client_ids"]["state"] == "CONFIRMED") else None

        restored = until(recovered, "replayed account and new reservation", 30)
        assert restored["gateway_stopped"] and restored["stopped"] and restored["gateway_sent"] == 0
        assert restored["send_control"] == "AWAITING_SEND_GRANT"
        assert restored["fills"] == status["fills"]
        proof = read(out/"status.recovery.json")["recovery_proof"]
        assert all(proof[k] for k in ("reverse_inventory","local_order_coverage","account_history"))
        assert [e["params"]["newClientOrderId"] for e in peer.tape if e["method"] == "POST"] == posts
        recovered_rows = durable_rows(pg, scope)
        assert recovered_rows[:len(rows)] == rows
        next_session, = [e["payload"] for e in recovered_rows[len(rows):] if e["type"] == "CLIENT_RANGE_RESERVED"]
        assert next_session["start"] == successor["end_exclusive"]
        assert next_session["predecessor"] == extension["event_id"]
        assert next_session["writer_epoch"] == 2 and next_session["session_id"] != r["session_id"]
        assert next_session["slots"] == r["slots"]
        assert next_session["format"] == successor["format"] == r["format"]
        if args.decimal:
            assert next_session["end_exclusive"] <= 1000
            assert next_session["schema"] == successor["schema"] == r["schema"]
        if snapshot is not None:
            stop(restart)
            details["rollback"] = reject_stale(snapshot, out, service, journal, start, peer, rows, recovered_rows)
        return dict(product=product, scope=scope, unknown_bound_posts=0, reservation=r, wire=posts, **details,
                    restart_posts=0, missing_row_posts=0, namespace_change_posts=0, renewal=successor, replacement=next_session,
                    recovery_proof=proof,
                    send_control=restored["send_control"], recovered_durable=restored["journal_durable"],
                    fills=fills, durable=status["journal_durable"])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--pg-bin", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--multi", action="store_true", help="two static Spot books on a shared namespace")
    mode.add_argument("--legacy", action="store_true")
    mode.add_argument("--long-prefix", action="store_true")
    parser.add_argument("--decimal", action="store_true",
                        help="after refusing implicit fallback, explicitly preserve finite decimal IDs")
    mode.add_argument("--stale-db", action="store_true",
                      help="reopen an older PG copy after an idle writer confirmed its successor range")
    parser.add_argument("--mixed-reopen", action="store_true", help="reject a copied ID then restore decimal and tagged history twice without sends")
    parser.add_argument("--handoff", action="store_true", help="legacy maintenance rollover with a new scoped grant")
    parser.add_argument("--product", choices=["SPOT","PERP"])
    args = parser.parse_args()
    if args.decimal and not args.long_prefix:
        parser.error("--decimal requires --long-prefix")
    if args.mixed_reopen and not args.handoff:
        parser.error("--mixed-reopen requires --handoff")
    if args.handoff and not args.legacy:
        parser.error("--handoff requires --legacy")
    if args.multi:
        if args.product == "PERP":
            parser.error("--multi requires SPOT")
        args.product = "SPOT"
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=args.output) as folder:
        work = Path(folder).resolve()
        port = int(address().split(":")[1])
        pg = dict(host="127.0.0.1", port=port, user="rv2", password=secrets.token_hex(24), database="postgres")
        (work/"pw").write_text(pg["password"]+"\n")

        def cmd(name, *params):
            subprocess.run([args.pg_bin/(name+".exe"), *params], check=True, timeout=45, stdout=subprocess.DEVNULL)

        cmd("initdb","-U","rv2","--pwfile",work/"pw","-A","scram-sha-256","-D",work/"db","--no-sync","--locale=C","-E","UTF8")
        cmd("pg_ctl","-D",work/"db","-l",work/"pg.log","-o",f"-h 127.0.0.1 -p {port}","-w","start")
        try:
            for product in ([args.product] if args.product else ["SPOT","PERP"]):
                try:
                    receipt = exercise(args, work, pg, product)
                    write(args.output/(product+".json"), receipt)
                    print(product, receipt["wire"], receipt["durable"])
                finally:
                    for log in [*(work/product).glob("*.log"), *(work/product).glob("*.recovery.json"), *(work/product).glob("peer.jsonl"), *(work/product).glob("status.json"), *(work/product).glob("*-reply.json"), *(work/product).glob("*-worker-ready.json")]:
                        (args.output/(product+"-"+log.name)).write_bytes(log.read_bytes())
        finally:
            cmd("pg_ctl","-D",work/"db","-m","fast","-w","stop")


if __name__ == "__main__":
    main()
