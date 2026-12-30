"""Exercise Paper Trading Service, Strategy Worker, SimVenue and PostgreSQL Journal on loopback."""
import argparse
import hashlib
import json
import os
import shutil
import socket
import struct
import subprocess
import threading
import time
import uuid
from decimal import Decimal
from pathlib import Path


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def save(path, value):
    path.write_text(json.dumps(value, indent=2), encoding="utf-8")


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{sock.getsockname()[1]}"


def endpoint(addr):
    host, number = addr.split(":")
    assert host == "127.0.0.1"
    return host, int(number)


def wait(check, label, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            pass
        time.sleep(.03)
    raise AssertionError("timed out waiting for " + label)


def wire(value):
    body = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    return struct.pack(">I", len(body)) + body


def frame(sock):
    def exact(length):
        data = bytearray()
        while len(data) < length:
            more = sock.recv(length - len(data))
            if not more:
                raise EOFError
            data.extend(more)
        return bytes(data)
    header = exact(4)
    body = exact(struct.unpack(">I", header)[0])
    return header + body, json.loads(body)


class ReportGate:
    """Forward the actual SimVenue response. A test can hold one fill before Service receipt."""
    def __init__(self, target):
        self.target = endpoint(target)
        self.sock = socket.socket()
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen()
        self.addr = f"127.0.0.1:{self.sock.getsockname()[1]}"
        self.hold = False
        self.drop_next_fill = False
        self.dropped = threading.Event()
        self.resume_permitted = threading.Event()
        self.resume_permitted.set()
        self.orders = []
        self.sessions = []
        self.held = threading.Event()
        self.release = threading.Event()
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                client, _ = self.sock.accept()
            except OSError:
                return
            threading.Thread(target=self.relay, args=(client,), daemon=True).start()

    def relay(self, client):
        try:
            with client, socket.create_connection(self.target) as venue:
                def forward(source, dest, inbound):
                    try:
                        while True:
                            raw, message = frame(source)
                            if not inbound and message["type"] == "VENUE_ORDER":
                                self.orders.append(message["client_order_id"])
                            if not inbound and message["type"] == "HELLO":
                                self.sessions.append(message["logical_session"])
                                if self.dropped.is_set():
                                    self.resume_permitted.wait(15)
                            if inbound and self.drop_next_fill and message["type"] == "VENUE_REPORTS" and any(
                                    r.get("native_trade_id") for r in message["reports"]):
                                self.drop_next_fill = False
                                self.dropped.set()
                                source.shutdown(socket.SHUT_RDWR)
                                dest.shutdown(socket.SHUT_RDWR)
                                return
                            if inbound and self.hold and message["type"] == "VENUE_REPORTS" and any(
                                    r.get("native_trade_id") for r in message["reports"]):
                                self.hold = False
                                self.held.set()
                                self.release.wait(30)
                            dest.sendall(raw)
                    except (OSError, EOFError):
                        try:
                            dest.shutdown(socket.SHUT_RDWR)
                        except OSError:
                            pass
                threading.Thread(target=forward, args=(venue, client, True), daemon=True).start()
                forward(client, venue, False)
        except OSError:
            pass


class Reader:
    def __init__(self, config, boot, bindings):
        self.timeline = config["timeline"]
        self.seq = 0
        self.books = bindings
        self.mark_binding = dict(bindings[0], alias="risk-mark", channel="PERP_MARK",
                                 required_depth=0, required_fields=["price"])
        self.sock = socket.create_connection(endpoint(config["bind"]), timeout=3)
        self.sock.sendall(wire(dict(type="HELLO", role="READER", token=config["token"], pid=os.getpid(),
                                    logical_session="controlled-mark-reader", boot_namespace=boot)))
        assert frame(self.sock)[1]["type"] == "WELCOME"
        source = bindings[0]
        channels = [b["channel"] for b in [*bindings, self.mark_binding]]
        capability = dict(venue=source["venue"], product="PERP", channels=channels, max_depth=1,
                          supports_history=False, schema_version=source["schema_version"])
        self.sock.sendall(wire(dict(type="READER_CAPABILITY", feed="controlled-loopback", capability=capability,
                                    bindings=[*bindings, self.mark_binding], qualification={"controlled": True})))
        response = frame(self.sock)[1]
        assert response["type"] == "READER_AUTHORIZED", response

    def event(self, binding, payload, at, status):
        return dict(schema="myrmeon-normalized-market-event/1", binding=binding, channel=binding["channel"],
                    schema_version=binding["schema_version"], occurrence=f"local-{self.seq}", source_sequence=self.seq,
                    source_generation=1, occurred_at_ns=at, received_at_ns=at, available_at_ns=at,
                    logical_time=dict(timeline=self.timeline, ticks_ns=at), provenance="controlled-local-reader",
                    rules_version="controlled/1", continuity=status, continuity_reason="", payload=payload)

    def mark(self, price, *, age=0, status="COMPLETE", scope=None, in_cut=False):
        self.seq += 1
        at = time.time_ns() - age
        binding = self.mark_binding if scope is None else dict(self.mark_binding, authorized_scope=scope)
        event = self.event(binding, dict(kind="PERP_MARK", price=str(price)), at, status)
        if in_cut:
            self.cut("100", extra=[event])
        else:
            self.sock.sendall(wire(dict(type="MARKET_EVENT", events=[event], published_utc_ns=time.time_ns())))

    def cut(self, bid, extra=(), snapshot=False):
        self.seq += 1
        at = time.time_ns()
        binding = self.books[0 if snapshot else 1]
        asks = [dict(price=str(Decimal(bid) + Decimal(".01")), qty="20")]
        bids = [dict(price=bid, qty="20")]
        event = self.event(binding, dict(kind="BOOK", bids=bids, asks=asks, is_snapshot=snapshot, update_id=self.seq), at, "COMPLETE")
        ref = dict(schema="myrmeon-exact-cut/1", scope=f"{binding['venue']}-{binding['instrument']}",
                   source_generation=1, apply_sequence=self.seq, source_identity=event["occurrence"],
                   schedule_digest="0"*64, rules_version="controlled/1", occurred_at_ns=at, received_at_ns=at,
                   available_at_ns=at, logical_time=dict(timeline=self.timeline, ticks_ns=at),
                   original_deadline_ns=at+5_000_000_000)
        cut = dict(schema="myrmeon-market-cut/1", venue=binding["venue"], instrument=binding["instrument"],
                   cut_ref=ref, bids=bids, asks=asks, last_price=bid)
        self.sock.sendall(wire(dict(type="MARKET_CUT", cut=cut, events=[event, *extra], published_utc_ns=time.time_ns())))


def scenario(args, name, initial, maintenance):
    root = args.output / name
    root.mkdir(parents=True)
    uid = "pm" + uuid.uuid4().hex[:12]
    timeline = "controlled-margin"
    boot = str(root/"boot")
    token = uuid.uuid4().hex
    children = []
    handles = []

    def start(exe, config, filename):
        path = root/(filename+".json")
        save(path, config)
        log = (root/(filename+".log")).open("wb")
        handles.append(log)
        child = subprocess.Popen([args.bins/(exe+(".exe" if os.name == "nt" else "")), "--config", path],
                                 stdout=log, stderr=subprocess.STDOUT)
        children.append(child)
        return child

    def stop(child):
        if child.poll() is None:
            child.kill()
        child.wait(10)

    pg = read(args.pg_config)["pg"]
    assert pg["host"] in ("127.0.0.1", "::1") and pg["database"] != "postgres"
    journal = dict(bind=port(), boot_file=boot, timeline=timeline, pg=pg, ready_file=str(root/"j-ready"),
                   max_received=32768, state_dir=str(root/"journal"), token=token)
    venue = dict(bind=port(), boot_file=boot, timeline=timeline, ready_file=str(root/"v-ready"), token=token,
                 tape_path=str(root/"tape.jsonl"), venue="paper-venue", product="PERP", instrument="BTCUSD",
                 account=uid, base="BTC", quote="USD", base_liquidity="1000", quote_liquidity="1000000", fee_bps=0)
    gate = ReportGate(venue["bind"])
    service = dict(mode="PAPER", bind=port(), boot_file=boot, token=token, control_token=uuid.uuid4().hex,
        logical_run=uid, timeline=timeline, client_namespace=uid, status_file=str(root/"status.json"),
        ready_file=str(root/"s-ready"), stop_file=str(root/"stop.json"), base="BTC", quote="USD",
        domain=dict(domain_id=uid, risk_domain=uid, venue=venue["venue"], account=uid, instrument="BTCUSD", product="PERP"),
        venue=dict(addr=gate.addr, token=token), journal=dict(addr=journal["bind"], token=token),
        recovery=dict(pg=pg, venue_tape=venue["tape_path"], approval_file=str(root/"approvals.json")),
        balances=dict(USD="10000", BTC="0"), allocations=[dict(strategy="margin-check", asset="USD", amount="2500")],
        inventory=[], fee_bps=0, capital=dict(policy="FIXED_CAPITAL", cap="5000"), risk_contract_version="risk/1",
        strategy_management=dict(principal="controlled-local", approvals_file=str(root/"approvals.json"), managed_strategies=[]),
        rate_capacity=1000, rate_refill_per_second=1000, order_deadline_ns=5_000_000_000, allow_auto_recovery=True,
        limits=dict(min_order_notional="0.01", max_order_notional="2000", max_in_flight_notional="10000",
                    max_open_orders=8, price_band_bps=500),
        perp=dict(initial_margin_bps=initial, maintenance_margin_bps=maintenance),
        market_sources=[dict(venue=venue["venue"], product="PERP", instrument="BTCUSD", authorized_scope="data:controlled")])
    bindings = [dict(schema="myrmeon-source-binding/1", alias="book-"+channel.lower(), venue=venue["venue"], product="PERP",
                     instrument="BTCUSD", channel=channel, schema_version="controlled/1", required_fields=["bids","asks","best_bid","best_ask"],
                     required_depth=1, freshness_ns=0, authorized_scope="data:controlled") for channel in ("BOOK_SNAPSHOT","BOOK_DELTA")]
    plan = dict(schema="myrmeon-calculation-plan/1", plan_id="margin-check", max_depth=4,max_nodes=8, instances=[], edges=[], artifact_digest="0"*64)
    def rule(label, cmp, threshold, target):
        return dict(id=label, when=dict(kind="COMPARE", left=dict(kind="RAW_FIELD", alias=bindings[1]["alias"], field="best_bid"),
                    op=cmp, right=dict(kind="CONST", value=threshold)), action=dict(kind="TARGET_POSITION_IOC", price_offset_bps=5,
                    quantity=dict(kind="CONST", value=target)))
    worker = dict(mode="PAPER", engine="component-plan", service_addr=service["bind"], boot_file=boot, token=token, logical_run=uid,
                  strategy_id="margin-check", venue=venue["venue"], product="PERP", instrument="BTCUSD", component_plan=plan,
                  source_bindings=bindings, decision_triggers=["BOOK_DELTA"], authorized_capabilities=["READ_MARKET","PERP_IOC"],
                  program=dict(schema="myrmeon-strategy-ir/1", rules=[rule("initial", "EQ","100","1"), rule("add","GE","101","2")]),
                  state_path=str(root/"w-state"), log_path=str(root/"w-events"), ready_file=str(root/"w-ready"),
                  report_path=str(root/"w-report"))
    status = lambda: read(root/"status.json")
    def state(label, predicate):
        def check():
            row = status()
            return row if predicate(row) else None
        row = wait(check, label)
        save(root/(label+".json"), row)
        return row
    def breached(r):
        return r["perp_maintenance"]["first_confirmed_breach"]
    def service_start(config, filename):
        config["ready_file"] = str(root/(filename+"-ready"))
        child = start("myrmeon-trading-service", config, filename)
        ready = wait(lambda: read(Path(config["ready_file"])), filename+" ready")
        return child, ready
    reader = None
    try:
        start("myrmeon-journal", journal, "j")
        wait(lambda: read(root/"j-ready"), "Journal ready")
        start("myrmeon-sim-venue", venue, "v")
        wait(lambda: read(root/"v-ready"), "SimVenue ready")
        server, ready = service_start(service, "s")
        assert ready["economic_restore_complete"] and ready["perp_margin"] == service["perp"]
        reader = Reader(service, ready["boot_namespace"], bindings)
        work = start("myrmeon-strategy-worker", worker, "w")
        wait(lambda: read(root/"w-ready"), "Worker ready")
        reader.cut("90", snapshot=True)
        for _ in range(23):
            reader.cut("90")
            time.sleep(.005)
        if name == "report-trigger":
            gate.hold = True
        if name == "disconnect-and-crash":
            gate.resume_permitted.clear()
            gate.drop_next_fill = True
        reader.cut("100")
        if name == "disconnect-and-crash":
            assert gate.dropped.wait(10)
            state("link-down", lambda r: r["gateway_transport"] == "RECONCILING" and not r["journal_backpressure"])
            for bid in ("80","81","82"):
                reader.cut(bid)
            wait(lambda: status()["last_cut_sequence"] == reader.seq, "Reader progress during venue outage")
            gate.resume_permitted.set()
        if name == "report-trigger":
            assert gate.held.wait(10), "No actual venue fill reached the return gate"
            reader.mark("94")
            row = state("at-mark-before-report", lambda r: r["perp_maintenance"]["fresh_mark"])
            assert row["fills"] == 0 and not breached(row)
            gate.release.set()
            first = state("first-breach", breached)["perp_maintenance"]["first_confirmed_breach"]
            assert first["trigger"] == "INSTALLED_VENUE_FILL" and first["report_digest"]
        else:
            first_fill = state("first-fill", lambda r: r["fills"] == 1 and
                               (name != "disconnect-and-crash" or r["gateway_transport"] == "CONNECTED"))
            if name == "disconnect-and-crash":
                assert gate.dropped.is_set() and len(gate.orders) == 1 and len(gate.sessions) >= 2
                assert first_fill["gateway_transport"] == "CONNECTED" and not first_fill["stopped"]
            reader.mark("10", scope="data:unapproved")
            reader.mark("10", age=12_000_000_000)
            reader.mark("10", status="GAP")
            reader.mark("100")
            row = state("valid-mark", lambda r: r["perp_maintenance"]["fresh_mark"])
            assert not breached(row)
            if name in ("existing-report", "disconnect-and-crash"):
                gate.hold = True
                reader.cut("102")
                assert gate.held.wait(10), "Second order did not reach controlled venue"
                reader.mark("94")
            else:
                reader.mark("94", in_cut=True)
                row = state("control-at-94", lambda r: r["perp_maintenance"]["fresh_mark"] != row["perp_maintenance"]["fresh_mark"])
                assert not breached(row) and not row["stopped"]
                reader.mark("85")
            first = state("first-breach", breached)["perp_maintenance"]["first_confirmed_breach"]
            assert first["trigger"] == "AUTHORIZED_PERP_MARK" and first["report_digest"] is None
            if name in ("existing-report", "disconnect-and-crash"):
                if name == "existing-report":
                    gate.release.set()
                    state("late-fill-after-stop", lambda r: r["fills"] == 2 and breached(r) == first)
                else:
                    assert len(set(gate.orders)) == len(gate.orders) == 2
        assert first["margin_params"] == service["perp"]
        assert Decimal(first["position_equity"]) < Decimal(first["maintenance_requirement"])
        assert first["mark"]["binding"]["authorized_scope"] == "data:controlled"
        reader.mark("125")
        before = state("durable-before-restart", lambda r: r["stopped"] and r["journal_durable"] == r["seq"] and breached(r) == first)
        assert before["perp_maintenance"]["performance_classification"] == "POST_BREACH_ACCOUNT_FACTS_ONLY_NON_EXECUTABLE"
        stop(work)
        reader.sock.close()
        stop(server)
        gate.release.set()
        # The controlled producer has static opening balances, no external settlements
        # and zero fees. Reconstruct its statement independently from its own native trades.
        trades = [json.loads(line)["payload"] for line in Path(venue["tape_path"]).read_text().splitlines()]
        trades = [trade for trade in trades if trade.get("native_trade_id")]
        assert trades and all(t["side"] == "BUY" and Decimal(t["fee"]) == 0 for t in trades)
        qty = sum(Decimal(t["qty"]) for t in trades)
        margin = sum(Decimal(t["price"])*Decimal(t["qty"])*initial/10000 for t in trades)
        cutoff = time.time_ns()
        statement = dict(schema="myrmeon-account-witness/1", risk_domain=uid, venue=venue["venue"], account=uid,
            product="PERP", cutoff_ns=cutoff, coverage=dict(from_ns=0, through_ns=cutoff, complete=True),
            balances=[dict(asset="USD", free=str(10000-margin), locked=str(margin)), dict(asset="BTC", free="0", locked="0")],
            settlements=[], positions=[dict(instrument="BTCUSD", qty=str(qty), margin=str(margin))])
        save(root/"venue-account.json", statement)
        service["recovery"]["account_witness"] = str(root/"venue-account.json")
        service["strategy_management"]["managed_strategies"] = ["margin-check"]
        server, ready = service_start(service, "restart")
        assert ready["stopped"] and ready["restore_epoch"] == 2, ready
        after = state("restored", lambda r: r.get("restore_epoch", 0) == 2 and r["economic_restore_complete"] and breached(r) == first)
        assert after["fills"] == before["fills"] + (name == "disconnect-and-crash")
        if name == "disconnect-and-crash":
            assert after["stopped"] and after["gateway_stopped"] and after["fills"] == len(trades) == 2
            assert after["journal_durable"] >= after["recovery_correction_end"] > before["journal_durable"]
            market_rows = [json.loads(line)["payload"] for line in Path(venue["tape_path"]+".market-journal").read_text().splitlines()]
            catchup = [r["bids"][0]["price"] for r in market_rows if r.get("kind") == "MARKET"
                       and r["bids"][0]["price"] in ("80","81","82")]
            assert catchup == ["80","81","82"], catchup
            save(root/"disconnect-and-restart.json", dict(order_frames=gate.orders, venue_trades=len(trades),
                connections=len(gate.sessions), market_prices_during_outage=catchup, precrash_installed=before["fills"], restored_fills=after["fills"],
                durable=after["journal_durable"], correction_end=after["recovery_correction_end"],
                stopped=after["stopped"], gateway_stopped=after["gateway_stopped"]))
        with socket.create_connection(endpoint(service["bind"]), timeout=3) as control:
            control.sendall(wire(dict(type="HELLO", role="CONTROL", token=token, boot_namespace=ready["boot_namespace"],
                                      logical_session="controlled-query", pid=os.getpid())))
            assert frame(control)[1]["type"] == "WELCOME"
            for section in ("performance", "risk"):
                control.sendall(wire(dict(type="STRATEGY_CONTROL", action="strategy-view", protocol="myrmeon-strategy-control/1",
                    control_token=service["control_token"], scope=ready["scope"], mode="PAPER", principal="controlled-local",
                    request=dict(section=section, strategy_id="margin-check", offset=0, limit=10))))
                reply = frame(control)[1]
                save(root/("paper-"+section+".json"), reply)
                assert reply["data"]["perp_maintenance"]["first_confirmed_breach"] == first, reply
        stop(server)
        changed = dict(service, perp=dict(initial_margin_bps=initial + (name != "higher-initial"),
                                          maintenance_margin_bps=maintenance + (name == "higher-initial")))
        mismatch_proc, mismatch = service_start(changed, "mismatch")
        assert not mismatch["economic_restore_complete"] and mismatch["restore_reason"] == "RESTORED_MARGIN_POLICY_MISMATCH", mismatch
        if name == "disconnect-and-crash" and args.empty_recovery_db:
            stop(mismatch_proc)
            wrong = dict(service, recovery=dict(service["recovery"], pg=dict(pg, database=args.empty_recovery_db)))
            _, rejected = service_start(wrong, "wrong-recovery-source")
            assert rejected["stopped"] and not rejected["economic_restore_complete"]
            assert rejected["restore_reason"] == "JOURNAL_RECOVERY_HEAD_MISMATCH", rejected
        psql = [shutil.which("psql")] if shutil.which("psql") else ["wsl", "-e", "psql"]
        env = dict(os.environ, PGPASSWORD=pg.get("password", ""), WSLENV="PGPASSWORD/u")
        sql = f"SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id='domain:{uid}' ORDER BY epoch,sequence"
        data = subprocess.check_output(psql + ["-XAtq", "-v", "ON_ERROR_STOP=1", "-h", pg["host"], "-p", str(pg["port"]),
            "-U", pg["user"], "-d", pg["database"], "-c", sql], env=env, text=True)
        history = [json.loads(row) for row in data.splitlines()]
        policy = [e for e in history if e["type"] == "PAPER_PERP_MARGIN_POLICY_INSTALLED"]
        stops = [e for e in history if e["type"] == "STOP_EFFECTIVE"]
        fills = [e for e in history if e["type"] == "FILL_APPLIED"]
        assert len(policy) == 1 and policy[0]["sequence"] == 1 and policy[0]["payload"] == before["perp_maintenance"]["margin_params"]
        assert len(stops) == 1 and stops[0]["payload"]["paper_perp_maintenance_breach"] == first
        assert len(fills) == after["fills"]
        if name in ("existing-report", "disconnect-and-crash"):
            assert fills[0]["sequence"] < stops[0]["sequence"] < fills[1]["sequence"]
        save(root/"durable-economic-events.json", [*policy, *sorted([*stops,*fills], key=lambda event:event["sequence"])])
        return dict(params=service["perp"], first=first, restored_fills=after["fills"],
                    classification=after["perp_maintenance"]["performance_classification"],
                    changed_policy=changed["perp"], changed_policy_restore=mismatch["restore_reason"],
                    policy_sequence=policy[0]["sequence"], stop_sequence=stops[0]["sequence"],
                    fill_sequences=[event["sequence"] for event in fills])
    finally:
        gate.release.set()
        gate.resume_permitted.set()
        gate.sock.close()
        if reader:
            reader.sock.close()
        for child in reversed(children):
            stop(child)
        for handle in handles:
            handle.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("bins", "pg-config", "output"):
        parser.add_argument("--"+flag, required=True, type=Path)
    parser.add_argument("--empty-recovery-db", help="optional isolated empty database on the fixture cluster")
    parser.add_argument("--case", choices=["existing-report","higher-initial","report-trigger","disconnect-and-crash"])
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    result = {name: scenario(args, name, initial, maintenance) for name, initial, maintenance in (
        ("existing-report", 1000, 500), ("higher-initial", 2000, 1000), ("report-trigger", 1000, 500),
        ("disconnect-and-crash", 1000, 500)) if (args.case == name if args.case else name != "disconnect-and-crash")}
    result["service_sha256"] = hashlib.sha256((args.bins/("myrmeon-trading-service"+(".exe" if os.name == "nt" else ""))).read_bytes()).hexdigest()
    save(args.output/"results.json", result)
    print(json.dumps({key: value["restored_fills"] for key, value in result.items() if isinstance(value, dict)}))
