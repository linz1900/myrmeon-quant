"""Isolated R1 acceptance driver for the managed personal Polymarket GTC path.

Only loopback fixtures: a fresh temporary user directory, a fresh isolated
PostgreSQL cluster and the numeric-loopback Polymarket peer.  No real network,
profile, credentials or exchange data are read.  `observed` values are extracted
from the durable journal, the peer's immutable receipt log and live control
readbacks; the case `expect` block is never used to fill an observation.
"""
import argparse
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import threading
import time
import uuid
from decimal import Decimal
from hashlib import sha256
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "mcp"))
sys.path.insert(0, str(ROOT / "release/runtime"))
from check_supervised_execution import (EXE, MODE, cli, database, setup, read, save, bind_manual_operator,
                                        TLS, stop_test_supervisor)
from check_supervised_retirement import wait_for
from eth_account import Account
import pg8000.dbapi as pg

HERE = Path(__file__).resolve().parent
PRODUCT = "PREDICTION_CLAIM"
ACCOUNT_CASES = ("C1", "C2", "C3")


def sha256_file(path):
    h = sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def canonical(value):
    """Decimal string with at most 8 fractional digits (R1 observation format)."""
    value = Decimal(str(value)).normalize()
    text = format(value, "f")
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return text or "0"


def peer_events(out):
    path = Path(out) / "peer.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def peer_posts(out):
    return [row["post"] for row in peer_events(out) if "post" in row]


def peer_cancels(out):
    return [row["cancel"] for row in peer_events(out) if "cancel" in row]


def open_order_read_cycles(events):
    """Completed open-order reads: legacy /data/orders or wallet pages up to LTE=."""
    cycles, current = [], None
    for event in events:
        path = event.get("get")
        result = event.get("result")
        if not isinstance(path, str) or not isinstance(result, dict):
            continue
        data = result.get("data")
        if not isinstance(data, list):
            continue
        if path == "/data/orders":
            if result.get("next_cursor") in ("LTE=", ""):
                cycles.append(data)
            continue
        if not path.startswith("/data/wallet-open-orders"):
            continue
        if "cursor=" not in path:
            current = []
        if current is None:
            continue
        current.extend(data)
        if result.get("next_cursor") in ("LTE=", ""):
            cycles.append(current)
            current = None
    return cycles


def wallet_order_cycles(events):
    """Raw wallet-open-orders page sequences: paths, row ids and terminal cursors."""
    cycles, current = [], None
    for event in events:
        path = event.get("get")
        result = event.get("result")
        if (not isinstance(path, str) or not path.startswith("/data/wallet-open-orders")
                or not isinstance(result, dict) or not isinstance(result.get("data"), list)):
            continue
        if "cursor=" not in path:
            current = dict(pages=[], rows=[])
        if current is None:
            continue
        current["pages"].append(dict(path=path, ids=[row.get("id") for row in result["data"]],
                                     next_cursor=result.get("next_cursor")))
        current["rows"].extend(result["data"])
        if result.get("next_cursor") in ("LTE=", ""):
            cycles.append(current)
            current = None
    return cycles


def windows_process_count(name, needle):
    """Count only processes whose command line names this isolated fixture path."""
    script = ("$n=0; Get-CimInstance Win32_Process -Filter \"Name='%s'\" | ForEach-Object { "
              "if ($_.CommandLine -and $_.CommandLine.Contains('%s')) { $n++ } }; $n"
              % (name, str(needle).replace("'", "''")))
    output = subprocess.check_output(
        ["powershell", "-NoProfile", "-Command", script], timeout=30,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    return int(output.decode(errors="replace").strip() or 0)


def live_process_identity(fixture):
    """E01: record PID, creation time, image path and SHA-256 for this fixture's
    live services/reader/peer and match them to the ``--bins`` hashes.

    The shared Win32_Process reader lives in check_p1_loopback; it is imported
    lazily so this R1 tool keeps working when the P1 loopback harness is absent.
    """
    try:
        sys.path.insert(0, str(HERE))
        import check_p1_loopback
        launch = {}
        if getattr(fixture, "proc", None) is not None:
            launch["supervisor"] = fixture.proc.pid
        if getattr(fixture, "peer", None) is not None:
            launch["peer"] = fixture.peer.pid
        for reader in (getattr(fixture, "readers", None) or []):
            launch.setdefault("reader", reader.pid)
        return check_p1_loopback.capture_process_identity(
            fixture.out, launch, check_p1_loopback.available_bins(fixture.bins))
    except Exception as error:
        return {"ok": False, "observed": False, "error": repr(error)}


def bridge_control_timeout(fixture, bins):
    """Exercise the real desktop bridge account projection over one control-query timeout.

    The control query goes to a local black-hole socket for three seconds (the
    real `operator_live.accounts()` timeout path; no real network).  The account
    catalogue is an isolated synthetic LIVE record so the bridge projects it;
    the fixture supplies only the read-only registration fields for its copy
    of the service. The control endpoint is local and never accepts an order.
    """
    sys.path.insert(0, str(ROOT / "desktop/bridge"))
    import operator_live
    out = fixture.out
    profile = out / "bridge-profile"
    profile.mkdir(exist_ok=True)
    program = out / "bridge-program"
    (program / "scripts").mkdir(parents=True, exist_ok=True)
    (program / "bin").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ROOT / "release/runtime/Myrmeon.py", program / "scripts/Myrmeon.py")
    control_exe = Path(bins) / ("myrmeon-control" + EXE)
    shutil.copy2(control_exe, program / "bin" / ("myrmeon-control" + EXE))
    config = out / "bridge-config"
    lane = config / "personal" / "live" / ("owner-" + fixture.account) / ("1"*24)
    lane.mkdir(parents=True, exist_ok=True)
    service = dict(read(out / "service.json"), mode="LIVE")
    save(lane / "service.json", service)
    control = read(out / "control.json")
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(8)
    address = "127.0.0.1:%d" % server.getsockname()[1]
    accepted = []

    def serve():
        while True:
            try:
                conn, _ = server.accept()
                accepted.append(conn)  # accept and never answer: a real query timeout
            except OSError:
                break

    threading.Thread(target=serve, daemon=True).start()
    control["control_addr"] = address
    save(lane / "control.json", control)
    private_key = "0x" + secrets.token_hex(32)
    signer = Account.from_key(private_key).address
    keys = dict(api_key=str(uuid.uuid4()), api_secret="fixture-" + uuid.uuid4().hex,
                passphrase="fixture-" + uuid.uuid4().hex, private_key=private_key)
    env = dict(os.environ, LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile),
               MYRMEON_OPERATOR_ROOT=str(profile))
    payload = dict(action="put", command_id=uuid.uuid4().hex, account_id=fixture.account,
                   expected_revision=0, venue="polymarket", product=PRODUCT, environment="LIVE",
                   account_scope=signer, signature_type="EOA", credentials=keys)
    applied = subprocess.run([str(program / "bin" / ("myrmeon-control" + EXE)), "credentials", "apply"],
                             input=json.dumps(payload).encode(), env=env, capture_output=True, timeout=20)
    assert applied.returncode == 0, applied.stderr.decode(errors="replace")
    operator = operator_live.PersonalOperator(config, program)
    runtime = operator.cli()
    native = runtime.native
    def with_registration(name, *cmd, **kwargs):
        result = native(name, *cmd, **kwargs)
        if cmd == ("credentials", "status"):
            account, = result["accounts"]
            assert account["account_id"] == fixture.account
            digest = runtime._desk_digest(service)
            account.update(live_enabled=True, service_config=str(lane / "service.json"),
                           approved_lane_sha256=digest, registered_lane_sha256=digest,
                           registered_revision=account["revision"],
                           registered_risk_domain=service["domain"]["risk_domain"])
        return result
    runtime.native = with_registration
    operator.cli = lambda: runtime
    before = dict(supervisors=windows_process_count("myrmeon-supervisor.exe", out / "supervisor.json"),
                  services=windows_process_count("myrmeon-trading-service.exe", out / "service.json"))
    saved = {key: os.environ.get(key) for key in ("LOCALAPPDATA", "XDG_DATA_HOME", "MYRMEON_OPERATOR_ROOT")}
    try:
        os.environ.update(LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile),
                          MYRMEON_OPERATOR_ROOT=str(profile))
        started = time.monotonic()
        rows = operator.accounts()
        elapsed = time.monotonic() - started
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        server.close()
        for conn in accepted:
            try:
                conn.close()
            except Exception:
                pass
    after = dict(supervisors=windows_process_count("myrmeon-supervisor.exe", out / "supervisor.json"),
                 services=windows_process_count("myrmeon-trading-service.exe", out / "service.json"))
    row = next((row for row in rows.get("accounts", []) if row.get("account_id") == fixture.account), None)
    unknown = bool(row and row.get("service_status") == "control_unavailable"
                   and row.get("detail") == "CONTROL_QUERY_TIMEOUT"
                   and row.get("allowed_actions") == ["retry"]
                   and row.get("recovery_receipt") is None)
    second_writer = bool(after["supervisors"] > before["supervisors"]
                         or after["services"] > before["services"])
    return dict(row=row, unknown=unknown, elapsed_s=round(elapsed, 3),
                blackhole_connections=len(accepted), processes_before=before,
                processes_after=after, second_writer=second_writer)


class Journal:
    """Read-only view of the durable isolated Journal (never the live Core)."""

    def __init__(self, db, out):
        self.db = db
        self.out = Path(out)
        self.stream = None
        ready = self.out / "service-ready.json"
        if ready.exists():
            self.stream = "domain:" + read(ready).get("run_id", "")
        if not self.stream or self.stream == "domain:":
            # Stream id is derived from the risk domain; derive from the service
            # config only when the ready file is not written yet.
            svc = read(self.out / "service.json")
            self.stream = "domain:" + svc["domain"]["risk_domain"]

    def query(self, sql, params=()):
        cursor = self.db.cursor()
        cursor.execute(sql, tuple(params))
        return cursor.fetchall()

    def durable(self):
        rows = self.query(
            "SELECT coalesce(max(durable_prefix),0) FROM myrmeon_journal.journal_streams WHERE stream_id=%s",
            (self.stream,))
        return int(rows[0][0])

    def events(self):
        rows = self.query(
            "SELECT sequence, epoch, event_type, payload::text "
            "FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY sequence",
            (self.stream,))
        events = []
        for sequence, epoch, event_type, text in rows:
            event = json.loads(text)
            events.append(dict(sequence=int(sequence), epoch=int(epoch), event_type=event_type,
                               order_ref=event.get("order_ref"), payload=event.get("payload") or {},
                               event=event))
        return events

    def order_facts(self, order_id=None, request_id=None):
        """Count durable facts for one logical order (identified from its ORDER_INSTALLED row)."""
        events = self.events()
        if order_id is None:
            for row in events:
                if row["event_type"] == "ORDER_INSTALLED" and row["payload"].get("request_id") == request_id:
                    order_id = row["payload"].get("order_id") or row["order_ref"]
                    break
        fills = [row for row in events if row["event_type"] == "FILL_APPLIED" and row["order_ref"] == order_id]
        terminals = [row for row in events if row["event_type"] == "ORDER_TERMINAL" and row["order_ref"] == order_id]
        installed = [row for row in events if row["event_type"] == "ORDER_INSTALLED" and row["order_ref"] == order_id]
        return dict(order_id=order_id, fills=fills, terminals=terminals, installed=installed)


class Fixture:
    """One fresh controlled personal lane: isolated PG, temp profile, loopback peer."""

    # The redemption observer needs a V2 condition with a registered module byte.
    outcome_zero = 512

    def __init__(self, root, bins, pg_bin, scenario, label):
        self.root = Path(root)
        self.bins = Path(bins)
        self.pg_bin = Path(pg_bin)
        self.scenario = scenario
        self.label = label
        self.processes = []
        self.peer = None
        self.readers = []
        self.out = None

    def binary(self, name):
        return self.bins / ("myrmeon-" + name + EXE)

    def control(self, *cmd, data=None):
        return json.loads(subprocess.check_output(
            [str(self.binary("control")), *cmd],
            input=json.dumps(data).encode(),
            env=self.env, timeout=15))

    def build(self):
        out, uid, _ = setup(argparse.Namespace(out=self.root / "test", pg_config=self.root / "test.json"))
        self.out = out
        profile = out / "profile"
        profile.mkdir()
        self.env = dict(os.environ, LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile),
                        MYRMEON_OPERATOR_ROOT=str(profile))
        self.account = "fixture-" + uuid.uuid4().hex
        self.keys = {k: str(uuid.uuid4()) if k == "api_key" else "fixture-" + uuid.uuid4().hex
                     for k in ("api_key", "api_secret", "passphrase", "wallet_seed")}
        self.signer = Account.from_key(sha256(self.keys["wallet_seed"].encode()).digest()).address
        assert self.control("credentials", "status")["accounts"] == []
        self.control("credentials", "apply", data=dict(
            action="put", command_id=uuid.uuid4().hex, account_id=self.account, expected_revision=0,
            venue="polymarket", product=PRODUCT, environment=MODE, account_scope=self.signer,
            signature_type="EOA", credentials=self.keys))
        token = str(self.outcome_zero)
        markets = [dict(id="512", conditionId="0x" + format(self.outcome_zero, "064x"), version="v2", negRisk=False,
                        outcomes='["Yes","No"]', positionIds=[token, str(self.outcome_zero + 1)])]
        assets = {token: markets[0]["conditionId"]}
        peer_cfg = dict(version="v2", negative_risk=False, asset_id=token, fixture_claims=assets,
                        condition=assets[token], managed_credentials=True, case="full",
                        tif="GTC", **self.scenario)
        save(out / "peer.json", peer_cfg)
        (out / "allow-finality").touch()
        self.peer = subprocess.Popen(
            [sys.executable, str(HERE / "polymarket_native_peer.py"), str(out)],
            stdin=subprocess.PIPE, env=self.env)
        self.peer.stdin.write(json.dumps(self.keys).encode())
        self.peer.stdin.close()
        wait_for(lambda: (out / "peer-ready.json").exists(), bool, seconds=8)
        endpoints = read(out / "peer-ready.json")
        assert all(v.startswith("127.0.0.1:") for v in endpoints.values()), endpoints
        venue = dict(adapter="POLYMARKET_NATIVE_LOOPBACK", addr=endpoints["clob"],
                     polygon_rpc_addr=endpoints["polygon"], credential_ref=self.account,
                     credential_revision=1, ca_der=str(TLS / "ca.der"), timeout_ms=5000,
                     reconciliation_poll_ms=100, claims=[])
        svc = read(out / "service.json")
        svc.pop("strategy_management")
        allocation_amount = str(self.scenario.get("allocation_amount", "18"))
        max_order = str(self.scenario.get("max_order_notional", "18"))
        max_in_flight = str(self.scenario.get("max_in_flight_notional", max_order))
        svc.update(mode=MODE, quote="pUSD", fee_bps=int(self.scenario.get("service_fee_bps", 1000)),
                   market_sources=[], venue=venue,
                   balances={"pUSD": str(Decimal(self.scenario.get("collateral_units", 20_000_000)) / 1_000_000)},
                   capital_fixture_authority_dir=str(profile),
                   allocations=[dict(strategy="desk-tickets", amount=allocation_amount, asset="pUSD")],
                   recovery=dict(pg=read(self.root / "test.json")["pg"]),
                   execution_authorizations=[])
        svc["capital"]["cap"] = str(self.scenario.get("capital_cap", allocation_amount))
        svc["limits"].update(price_band_bps=10000, max_order_notional=max_order,
                             max_in_flight_notional=max_in_flight)
        market = markets[0]
        mapped = json.loads(subprocess.check_output(
            [str(self.binary("reader")), "--polymarket-claims"],
            input=json.dumps([market]).encode()))[0]
        claim = next(c for c in mapped["outcomes"] if c["asset_id"] == token)
        self.instrument = claim["instrument"]
        binding = next(b for b in claim["source_bindings"] if b["channel"] == "BOOK_DELTA")
        scope = dict(venue="polymarket", product=PRODUCT, instrument=self.instrument)
        self.market, self.scope, self.binding = market, scope, binding
        svc["balances"][self.instrument] = "0"
        svc["market_sources"] = [dict(scope, authorized_scope=binding["authorized_scope"])]
        venue["claims"].append(dict(market=market, asset_id=token, tick_size="0.01",
                                    fee_upper_bps=int(self.scenario.get("fee_upper_bps", 1000))))
        svc["base"] = self.instrument
        svc["domain"].update(scope, account=self.account, spot_instruments=[])
        svc["execution_risk"] = dict(account_watch=True, refresh_ms=5000, valid_ms=20000)
        bind_manual_operator(svc)
        assert svc["recovery"].keys() == {"pg"}
        assert not (out / "peer-state").exists() and not (out / "peer-tape").exists()
        save(out / "service.json", svc)
        self.svc = svc
        self.venue = venue
        domain = "polymarket-" + svc["base"]
        save(out / "control.json", dict(read(out / "control.json"), scope=domain, mode=MODE,
                                        principal="private-operator"))
        components = {k: dict(program=str(self.binary(n)), config=str(out / (k + ".json")),
                              log=str(out / (k + ".log")))
                      for k, n in dict(journal="journal", service="trading-service").items()}
        save(out / "supervisor.json", dict(
            product_lane=True, components=components, scenario=[], work_dir=str(out),
            boot_file=svc["boot_file"], report_path=str(out / "supervisor-report.json"),
            control_addr=svc["bind"], token=svc["token"], control_token=svc["control_token"],
            mode=MODE, scope=domain, shutdown=False))
        return self

    def start(self):
        log = (self.out / "supervisor.log").open("ab")
        proc = subprocess.Popen([str(self.binary("supervisor")), "--config", str(self.out / "supervisor.json")],
                                env=self.env, cwd=self.out, stdout=log, stderr=log)
        self.processes.append(proc)
        self.proc = proc
        return proc

    def account_watch(self):
        path = self.out / "service-status.json"
        if not path.exists():
            return {}
        try:
            status = read(path)
        except Exception:
            return {}
        return status.get("responsibilities", {}).get("risk", {}).get("account_watch", {})

    def await_watch(self, seconds=25):
        watched = wait_for(self.account_watch, lambda w: w and w.get("trusted"), seconds=seconds)
        return watched

    def write_feed(self):
        """Controlled local book feed; the reader is the only book source for these fixtures."""
        start = time.time_ns()
        condition = self.market["conditionId"]
        bid_price = str(self.scenario.get("bid_price", "0.25"))
        ask_price = str(self.scenario.get("ask_price", "0.50"))
        with (self.out / "reader.jsonl").open("w", encoding="utf-8") as feed:
            for i in range(600):
                at = start + i * 200_000_000
                doc = dict(market=condition, timestamp=str(at // 1_000_000))
                if not i:
                    doc.update(event_type="book", asset_id=str(self.outcome_zero),
                               bids=[dict(price=bid_price, size="100")],
                               asks=[dict(price=ask_price, size="100")])
                else:
                    doc.update(event_type="price_change",
                               price_changes=[dict(asset_id=str(self.outcome_zero), side="BUY", price=bid_price, size=str(100 + i))])
                print(json.dumps(dict(text=json.dumps(doc), received_at_ns=at, available_at_ns=at)),
                      file=feed)
        reader = dict(read(self.out / "reader.json"), **self.scope, polymarket_market=self.market,
                      authorized_scope=self.binding["authorized_scope"],
                      dataset=str(self.out / "reader.jsonl"), wire_protocol="polymarket",
                      publish_depth=1, interval_ms=200, raw_dir=str(self.out / "reader-raw"),
                      report_path=str(self.out / "reader-report.json"),
                      ready_file=str(self.out / "reader-ready.json"))
        save(self.out / "reader.json", reader)
        return reader

    def start_reader(self):
        self.write_feed()
        reader = subprocess.Popen([str(self.binary("reader")), "--config", str(self.out / "reader.json")],
                                  env=self.env)
        self.readers.append(reader)
        return reader

    def refresh_reader(self):
        for reader in self.readers:
            if reader.poll() is None:
                reader.terminate()
                try:
                    reader.wait(5)
                except Exception:
                    pass
        self.readers = [reader for reader in self.readers if reader.poll() is None]
        return self.start_reader()

    def restart(self, epoch, *, accepted=True, seconds=50):
        stop_test_supervisor(self.proc)
        time.sleep(0.25)
        self.start()
        ready = wait_for(lambda: read(self.out / "service-ready.json") if (self.out / "service-ready.json").exists() else {},
                         lambda r: r.get("restore_epoch") == epoch, seconds=seconds)
        wait_for(lambda: read(self.out / "service-status.recovery.json") if (self.out / "service-status.recovery.json").exists() else {},
                 lambda r: r.get("current_epoch") == epoch, seconds=seconds)
        recovery = read(self.out / "service-status.recovery.json")
        if accepted:
            ready = wait_for(lambda: read(self.out / "service-ready.json"),
                             lambda r: r.get("restore_epoch") == epoch and r.get("economic_restore_complete"), seconds=seconds)
        recovery = read(self.out / "service-status.recovery.json")
        return ready, recovery

    def op(self, kind, key, **kw):
        save(self.out / "query.json", dict(operation=kind, request_id=key, **kw))
        return self.control("--config", str(self.out / "control.json"), "--action", "personal-order",
                            "--command-id", uuid.uuid4().hex, "--request", str(self.out / "query.json"))

    def until(self, key, *states, seconds=15):
        return wait_for(lambda: self.op("STATUS", key), lambda v: v.get("state") in states, seconds=seconds)

    def review(self, key, qty="10", price="0.5", duration=30, fee_bps=1000, max_order="18"):
        terms = dict(schema="myrmeon-order-request/2", request_id=key, account_scope=self.account,
                     book="personal", origin="PERSONAL", policy_version=1, authorization_generation=1,
                     deadline_ns=str(time.time_ns() + int(duration * 10**9)), wait_policy="UNTIL_DEADLINE",
                     order=dict(venue="polymarket", product=PRODUCT, instrument=self.instrument, side="BUY",
                                order_type="GTC", quantity_kind="SHARES", quantity=qty, price=price,
                                fee_upper_bps=fee_bps, max_order=max_order,
                                market_spec=self.venue["claims"][0]))
        review = self.op("PREVIEW", key, terms=terms)
        assert review.get("review_sha256"), review
        return dict(terms=terms, review_sha256=review["review_sha256"])

    def activity(self, limit=25):
        return self.op("ACCOUNT_ACTIVITY", "activity", account_id=self.account, limit=limit)

    def try_activity(self):
        """Optional read-only activity projection; must not gate the control-plane facts."""
        try:
            return self.activity()
        except Exception as error:
            return {"error": str(error)}

    def close(self):
        for reader in self.readers:
            if reader.poll() is None:
                reader.terminate()
                try:
                    reader.wait(5)
                except Exception:
                    pass
        for proc in reversed(self.processes):
            try:
                stop_test_supervisor(proc)
            except Exception:
                pass
        if self.peer is not None and self.peer.poll() is None:
            self.peer.terminate()
            try:
                self.peer.wait(8)
            except Exception:
                self.peer.kill()


class Evidence:
    """Persist only allow-listed isolated artifacts and hash-bound proof records."""

    SAFE_FILES = ("peer.jsonl", "service-status.recovery.json", "service-ready.json",
                  "service-status.json", "supervisor-report.json", "supervisor.log", "service.log",
                  "service-status.writer-lifecycle.jsonl", "peer-evidence.json",
                  "external-deposit.json", "fail-order-queries", "ack-release")

    def __init__(self, directory):
        self.dir = Path(directory)
        self.dir.mkdir(parents=True, exist_ok=True)
        (self.dir / "proof").mkdir(exist_ok=True)
        (self.dir / "raw").mkdir(exist_ok=True)
        self.results = {}

    def snapshot(self, case, fixture, journal_events=None, extra=None):
        dest = self.dir / "raw" / case
        dest.mkdir(parents=True, exist_ok=True)
        copied = []
        for name in self.SAFE_FILES:
            source = fixture.out / name
            if source.exists() and source.is_file():
                target = dest / name
                shutil.copyfile(source, target)
                copied.append(dict(path=str(target.relative_to(self.dir)).replace("\\", "/"),
                                   sha256=sha256_file(target), bytes=target.stat().st_size))
        for name, value in (extra or {}).items():
            target = dest / name
            if isinstance(value, (dict, list)):
                target.write_text(json.dumps(value, indent=1, sort_keys=True), encoding="utf-8")
            else:
                target.write_text(str(value), encoding="utf-8")
            copied.append(dict(path=str(target.relative_to(self.dir)).replace("\\", "/"),
                               sha256=sha256_file(target), bytes=target.stat().st_size))
        if journal_events is not None:
            target = dest / "journal-events.json"
            target.write_text(json.dumps(journal_events, indent=1, sort_keys=True), encoding="utf-8")
            copied.append(dict(path=str(target.relative_to(self.dir)).replace("\\", "/"),
                               sha256=sha256_file(target), bytes=target.stat().st_size))
        return copied

    def write_case(self, case, fixture, observed, extraction, raw, unverified=(), notes=None):
        identity = live_process_identity(fixture)
        payload = dict(
            schema="myrmeon-r1-proof/1", id=case, environment="isolated",
            candidate_bins=str(fixture.bins),
            bins={p.name: sha256_file(p) for p in sorted(fixture.bins.glob("myrmeon-*.exe"))},
            process_identity=identity,
            scenario=fixture.label, flags=["--no-whole-account"],
            observed=observed, extraction=extraction,
            headless_unverified_fields=list(unverified), notes=notes or [],
            raw_artifacts=raw, recorded_utc_ns=time.time_ns())
        proof = self.dir / "proof" / (case + ".json")
        proof.write_text(json.dumps(payload, indent=1, sort_keys=True), encoding="utf-8")
        self.results[case] = dict(id=case, environment="isolated", observed=observed,
                                  proof="proof/" + case + ".json", proof_sha256=sha256_file(proof),
                                  unverified=list(unverified), bins=payload["bins"],
                                  process_identity_ok=identity.get("ok"))
        partial = self.dir / "observations.partial.json"
        partial.write_text(json.dumps(list(self.results.values()), indent=1, sort_keys=True), encoding="utf-8")
        return payload


# --------------------------------------------------------------------------- C1/C2

def check_clean_events(events):
    for row in events:
        if row["event_type"] == "RECOVERY_OBSERVED":
            payload = row["payload"]
            assert not payload.get("disposition") and not payload.get("reason"), row


def fresh_cycles(fixture, journal, sequence, count):
    """Capture distinct post-terminal resource observations, not repeated UI polls."""
    samples = []
    previous = (fixture.account_watch() or {}).get("last_match_ns") or 0
    for _ in range(count):
        def current():
            status = read(fixture.out / "service-status.json")
            resp = status["responsibilities"]
            risk = resp["risk"]
            resource = risk.get("resource") or {}
            if (resp["journal_durable"] < sequence or resp["economic_sequence"] < sequence
                    or (resource.get("end_sequence") or 0) < sequence
                    or (resource.get("observed_wall_ns") or 0) <= previous):
                return None
            return status

        status = wait_for(current, bool, seconds=25)
        resp = status["responsibilities"]
        risk = resp["risk"]
        watch = risk["account_watch"]
        resource = risk["resource"]
        assert watch["state"] == "MATCHED" and watch["trusted"] is True, risk
        assert watch["last_match_ns"] > previous and watch["cut"] >= sequence, risk
        assert risk["account_runtime"]["sync_ready"] is True and risk["conflict"] is False, risk
        assert resource["shortages"] == {} and not resource.get("conflict"), risk
        assert not status["financial_reconciliation"]["unresolved"], status
        assert resp["pending_fills"] == resp["unknown_count"] == resp["order_count"] == 0, resp
        assert resp["reserved"] == [], resp
        assert journal.durable() >= sequence
        previous = max(watch["last_match_ns"], resource["observed_wall_ns"])
        samples.append(status)
    return samples


def followup_cancel(fixture, journal, key, original_id):
    """A second independent GTC must remain unfilled through a targeted cancellation."""
    before = peer_posts(fixture.out)
    prior_cancels = peer_cancels(fixture.out)
    assert len(before) == 1 and before[0]["id"] == original_id, before
    fixture.op("SUBMIT", key, **fixture.review(key, qty="1"))
    ack = wait_for(lambda: fixture.op("STATUS", key),
                   lambda v: v.get("state") == "ACKED" and v["orders"][0]["cancelable"], seconds=20)
    row = ack["orders"][0]
    venue_id = row["venue_order_id"]
    assert venue_id and venue_id != original_id and canonical(row["quantity"]) == "1", row
    assert canonical(row["filled"]) == "0" and not row["fills"], row
    fixture.op("CANCEL", key, order=row["id"], order_revision=row["revision"])
    final = fixture.until(key, "CANCELED", "CANCELLED", seconds=20)
    final_row = final["orders"][0]
    assert final_row["id"] == row["id"] and final_row["venue_order_id"] == venue_id, final
    assert canonical(final_row["filled"]) == "0" and not final_row["fills"], final
    assert final["funds_reserved"] is False, final
    facts = wait_for(lambda: journal.order_facts(order_id=row["id"]),
                     lambda f: bool(f["terminals"]), seconds=15)
    assert all(t["payload"]["state"] in ("CANCELED", "CANCELLED") for t in facts["terminals"]), facts
    target = max(int(final["journal_sequence"]), facts["terminals"][-1]["sequence"])
    cycles = fresh_cycles(fixture, journal, target, 1)
    events = journal.events()
    check_clean_events(events)
    assert cycles[-1]["responsibilities"]["journal_durable"] >= events[-1]["sequence"]
    facts = journal.order_facts(order_id=row["id"])
    assert len(facts["installed"]) == 1 and not facts["fills"], facts
    posts = peer_posts(fixture.out)
    assert len(posts) == 2 and posts[1]["id"] == venue_id, posts
    assert posts[1]["metadata"] != before[0]["metadata"] and posts[1]["full_shares"] == 1, posts
    assert peer_cancels(fixture.out) == prior_cancels + [venue_id]
    return dict(ack=ack, final=final, cycles=cycles)


def c1_c2(root, bins, pg_bin, evidence, *, list_unavailable=False):
    """C1 kill-before-answer then C2 late terminal evidence, duplicate report, restart, resume, new order."""
    out_holder = {}
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(block_ack=True, duplicate_fill_rows=True, missing_from_open_list=not list_unavailable,
                        wire_amounts=[["5000000", "10000000"], ["500000", "1000000"]])
        fixture = Fixture(root, bins, pg_bin, scenario, "C1-C2").build()
        try:
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            assert journal.stream == "domain:" + fixture.svc["domain"]["risk_domain"], journal.stream
            assert journal.durable() == 0
            # C1: the peer records the original GTC but withholds its ACK. Kill the
            # isolated process only after the durable Journal actually contains the
            # installed order and the writer handoff, and before any fill/terminal.
            pin = fixture.review("normal")
            fixture.op("SUBMIT", "normal", **pin)
            (fixture.out / "watch-release").touch()
            fixture.await_watch()
            fixture.start_reader()
            installed_seq = None

            def durable_before_kill():
                nonlocal installed_seq
                facts = journal.order_facts(request_id="normal")
                if not facts["installed"] or not peer_posts(fixture.out):
                    return None
                sent = [e for e in journal.events() if e["order_ref"] == facts["order_id"]
                        and e["event_type"] == "TRANSPORT_INSTALLED" and e["payload"].get("kind") == "HANDED_OFF"]
                if not sent or journal.durable() < sent[-1]["sequence"]:
                    return None
                installed_seq = facts["installed"][0]["sequence"]
                if journal.durable() < installed_seq:
                    return None
                return facts

            facts = wait_for(durable_before_kill, bool, seconds=10)
            pre_kill_events = journal.events()
            stop_test_supervisor(fixture.proc)
            time.sleep(0.35)
            at_kill_events = journal.events()
            facts = journal.order_facts(request_id="normal")
            order_id = facts["order_id"]
            assert order_id, "ORDER_INSTALLED must be durable before the kill"
            durable_fills_at_kill = len(facts["fills"])
            durable_terminals_at_kill = len(facts["terminals"])
            posts_at_kill = peer_posts(fixture.out)
            peer_order_id = posts_at_kill[0]["id"]
            assert len(posts_at_kill) == 1, posts_at_kill
            assert durable_fills_at_kill == 0, facts["fills"]
            assert durable_terminals_at_kill == 0, facts["terminals"]
            kill_facts = dict(
                order_id=order_id, durable_prefix=journal.durable(),
                installed_sequence=installed_seq,
                journal_events_at_kill=[dict(sequence=e["sequence"], epoch=e["epoch"],
                                             event_type=e["event_type"], order_ref=e["order_ref"])
                                        for e in at_kill_events],
                durable_fill_count_at_kill=durable_fills_at_kill,
                durable_terminal_at_kill=bool(durable_terminals_at_kill),
                venue_original_posts=len(posts_at_kill),
                venue_order_id=peer_order_id,
                writer_events=[dict(sequence=e["sequence"], event_type=e["event_type"],
                                    kind=e["payload"].get("kind"), order_ref=e["order_ref"])
                               for e in at_kill_events if e["event_type"] == "TRANSPORT_INSTALLED"])
            # C1 restart: targeted queries fail; the local order must stay unknown
            # and its liability retained. No automatic resend or inferred cancel.
            (fixture.out / "fail-order-queries").touch()
            ready, recovery = fixture.restart(2, accepted=False)
            liab = recovery.get("liability_recovery") or {}
            assert recovery.get("account_witness_configured") is False, recovery
            assert recovery.get("account_witness_digest") is None, recovery
            assert any(str(row).startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED")
                       for row in recovery.get("witness_differences") or []), recovery
            assert recovery.get("liability_recovered") is False, recovery
            assert liab.get("complete") is False, liab
            assert liab.get("expected_order_count") == 1, liab
            assert liab.get("order_count") == 1, liab
            assert liab.get("unknown_count") == 1, liab
            assert [o.get("status") for o in liab.get("orders", [])] == ["UNKNOWN"], liab
            assert ready.get("economic_restore_complete") is False, ready
            assert ready.get("stopped") is True, ready
            def observed_failure():
                rows = peer_events(fixture.out)
                targeted = any(r.get("queries_failed") == "/data/order/" + peer_order_id for r in rows)
                if list_unavailable:
                    return targeted and any(r.get("queries_failed") in ("/data/orders", "/data/wallet-open-orders")
                                            for r in rows)
                return targeted and any(r.get("c1_missing") and r.get("result") ==
                                        {"data": [], "next_cursor": "LTE="} for r in rows)

            wait_for(observed_failure, bool, seconds=25)
            after_c1 = read(fixture.out / "service-status.json")
            responsibilities = after_c1.get("responsibilities", {})
            activity = fixture.try_activity()
            activity_requests = activity.get("requests", []) if isinstance(activity, dict) else []
            request = next((r for r in activity_requests if r.get("request_id") == "normal"), None)
            order_rows = [o for o in (request or {}).get("orders", []) if o.get("id") == order_id]
            status_orders = [o for o in responsibilities.get("orders", []) if o.get("order_id") == order_id]
            reserved_rows = responsibilities.get("reserved", []) or []
            reserved_cash = sum((Decimal(str(o.get("reserved_cash", "0"))) for o in status_orders), Decimal(0))
            liability_retained = bool(
                (request is not None and request.get("funds_reserved") is True
                 and request.get("liability") in ("RESERVED", "PARTIAL_AND_RESERVED", "SETTLEMENT_PENDING"))
                or (status_orders and reserved_cash > 0 and len(reserved_rows) > 0
                    and (after_c1.get("fills") or 0) == 0))
            state_unresolved = bool(
                (request is not None and (request.get("state") in ("UNKNOWN", "REQUEST", "WAITING")
                                          or "normal" in (activity.get("unverified") or [])))
                or (status_orders and status_orders[0].get("state") in ("SENT", "UNKNOWN", "INSTALLED")
                    and responsibilities.get("orders_state") != "CLEAR"))
            assert liability_retained, (request, status_orders, reserved_rows, after_c1.get("fills"))
            assert state_unresolved, (request, status_orders, responsibilities.get("orders_state"))
            assert not (fixture.out / "receipts").exists(), "C1 must not depend on local receipt files"
            posts_after_c1 = peer_posts(fixture.out)
            automatic_reposts = max(0, len(posts_after_c1) - len(posts_at_kill))
            c1_events = journal.events()
            inferred_cancellations = sum(
                1 for e in c1_events if e["event_type"] == "ORDER_TERMINAL"
                and e["order_ref"] == order_id) + len(peer_cancels(fixture.out))
            assert len(posts_after_c1) == 1, posts_after_c1
            assert automatic_reposts == 0 and inferred_cancellations == 0
            c1_observed = {
                "venue_original_posts": len(posts_at_kill),
                "durable_fill_count_at_kill": durable_fills_at_kill,
                "durable_terminal_at_kill": bool(durable_terminals_at_kill),
                "automatic_reposts": automatic_reposts,
                "inferred_cancellations": inferred_cancellations,
                "liability_retained": liability_retained,
                "state_unresolved": state_unresolved,
                "full_history_supplied": False,
            }
            c1_extraction = {
                "venue_original_posts": {"source": "peer.jsonl post rows", "value": len(posts_at_kill)},
                "durable_fill_count_at_kill": {"source": "journal_events FILL_APPLIED for order_ref before kill",
                                               "value": durable_fills_at_kill},
                "durable_terminal_at_kill": {"source": "journal_events ORDER_TERMINAL for order_ref before kill",
                                             "value": bool(durable_terminals_at_kill)},
                "automatic_reposts": {"source": "peer.jsonl posts after blocked restart minus posts at kill",
                                      "value": automatic_reposts},
                "inferred_cancellations": {"source": "journal ORDER_TERMINAL + peer cancel rows",
                                           "value": inferred_cancellations},
                "liability_retained": {"source": "service-status responsibilities.reserved + orders[].reserved_cash "
                                                 "(plus ACCOUNT_ACTIVITY when available)",
                                       "request": request, "order_rows": order_rows,
                                       "status_orders": status_orders, "reserved": reserved_rows,
                                       "activity": activity},
                "state_unresolved": {"source": "service-status responsibilities orders_state/order state + recovery "
                                               "liability_recovery UNKNOWN (plus ACCOUNT_ACTIVITY when available)",
                                     "request_state": (request or {}).get("state"),
                                     "unverified": activity.get("unverified"),
                                     "orders_state": responsibilities.get("orders_state"),
                                     "status_orders": status_orders},
                "full_history_supplied": {"source": "service.json recovery keys + recovery.json account witness fields",
                                          "recovery_keys": sorted(fixture.svc["recovery"].keys()),
                                          "account_witness_configured": recovery.get("account_witness_configured"),
                                          "peer_state_present": (fixture.out / "peer-state").exists(),
                                          "peer_tape_present": (fixture.out / "peer-tape").exists()},
            }
            raw = evidence.snapshot("C1", fixture, journal_events=c1_events, extra={
                "journal-facts-at-kill.json": kill_facts,
                "open-list-mode.json": dict(list_unavailable=list_unavailable),
                "activity-C1.json": activity,
                "responsibilities-C1.json": responsibilities,
                "recovery-C1.json": recovery,
                "ready-C1.json": ready,
                "commands.json": dict(case="C1", command="check_r1_acceptance.py --cases C1C2"
                                      + (" --c1-list-unavailable" if list_unavailable else ""),
                                      recovery_config_keys=sorted(fixture.svc["recovery"].keys()),
                                      flags=["--no-whole-account"])})
            evidence.write_case("C1", fixture, c1_observed, c1_extraction, raw,
                                unverified=("ui_shows_unknown",),
                                notes=["ui_shows_unknown requires the actual isolated desktop UI; "
                                       "headless responsibilities/ACCOUNT_ACTIVITY only prove the service-side "
                                       "unknown projection."])

            # C2: late evidence arrives from the peer (fill 4, fee 0.08, remainder 6
            # canceled). The peer emits the same fill twice; a restart must keep one
            # unique fill and the original order must not be reposted.
            stop_test_supervisor(fixture.proc)
            time.sleep(0.25)
            (fixture.out / "fail-order-queries").unlink()
            save(fixture.out / "peer-evidence.json", dict(
                venue_order_id=peer_order_id, fills=[dict(shares=4, principal=2_000_000, fee=80_000)], canceled=True))
            ready2, recovery2 = fixture.restart(3, accepted=True)
            liab2 = recovery2.get("liability_recovery") or {}
            assert liab2.get("complete") is True, liab2
            assert liab2.get("strict_restore_complete") is False, liab2
            assert liab2.get("expected_order_count") == 1, liab2
            assert liab2.get("order_count") == 1, liab2
            assert liab2.get("terminal_count") == 1, liab2
            assert [o.get("status") for o in liab2.get("orders", [])] == ["TERMINAL"], liab2
            assert recovery2.get("account_witness_configured") is False, recovery2
            assert recovery2.get("account_witness_digest") is None, recovery2
            assert recovery2.get("recovery_basis") == "PERSONAL_LIABILITY_ONLY", recovery2
            assert recovery2.get("liability_recovered") is True, recovery2
            assert any(str(row).startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED")
                       for row in recovery2.get("witness_differences") or []), recovery2
            facts2 = journal.order_facts(order_id=order_id)
            fills2 = facts2["fills"]
            terminals2 = facts2["terminals"]
            assert len(fills2) == 1, fills2
            assert len(terminals2) == 1, terminals2
            assert canonical(fills2[0]["payload"].get("qty")) == "4", fills2[0]["payload"]
            assert canonical(fills2[0]["payload"].get("fee")) == "0.08", fills2[0]["payload"]
            assert terminals2[0]["payload"].get("state") in ("CANCELED", "CANCELLED"), terminals2[0]["payload"]
            request2 = fixture.op("STATUS", "normal")
            order2 = next(o for o in request2.get("orders", []) if o.get("id") == order_id)
            activity2 = fixture.try_activity()
            fills_view = order2.get("fills") or []
            native_ids = [f.get("native_trade_id") for f in fills_view if f.get("native_trade_id")]
            fee_booked = sum((Decimal(str(f.get("fee", "0"))) for f in fills_view), Decimal(0))
            old_state = request2.get("state") or order2.get("state")
            assert old_state in ("CANCELED", "CANCELLED"), old_state
            assert canonical(order2.get("filled")) == "4", order2
            assert canonical(fee_booked) == "0.08", fills_view
            assert len(set(native_ids)) == 1 and len(fills_view) == 1, fills_view
            funds_reserved2 = request2.get("funds_reserved")
            responsibilities2 = read(fixture.out / "service-status.json").get("responsibilities", {})
            assert funds_reserved2 is False, request2
            assert responsibilities2.get("reserved") == [], responsibilities2.get("reserved")
            old_hold = "0"

            # Same terminal evidence again after another restart: still one unique
            # fill, still CANCELED 4, no repost, no duplicate fee.
            ready3, recovery3 = fixture.restart(4, accepted=True)
            liab3 = recovery3.get("liability_recovery") or {}
            assert liab3.get("complete") is True and liab3.get("expected_order_count") == 0, liab3
            facts3 = journal.order_facts(order_id=order_id)
            assert len(facts3["fills"]) == 1 and len(facts3["terminals"]) == 1, facts3
            request3 = fixture.op("STATUS", "normal")
            order3 = next(o for o in request3.get("orders", []) if o.get("id") == order_id)
            activity3 = fixture.try_activity()
            assert len(order3.get("fills") or []) == 1, order3
            assert canonical(order3.get("filled")) == "4", order3

            # Explicit resume, then a distinct new request on the same candidate.
            resumed = wait_for(
                lambda: fixture.op("RESUME_ACCOUNT", "resume", epoch=4,
                                   risk_domain=fixture.svc["domain"]["risk_domain"]),
                lambda r: r.get("state") != "WAITING_FOR_ACCOUNT_AND_JOURNAL", seconds=20)
            assert resumed.get("state") == "READY", resumed
            fixture.refresh_reader()
            wait_for(fixture.account_watch, lambda w: w and w.get("trusted"), seconds=20)
            followup = followup_cancel(fixture, journal, "after-c2", peer_order_id)
            new_state = followup["ack"]
            new_post = peer_posts(fixture.out)[1]
            applied = [e["order"] for e in peer_events(fixture.out) if "applied_peer_evidence" in e]
            assert applied == [peer_order_id], applied
            assert len(journal.order_facts(order_id=order_id)["fills"]) == 1
            posts_after = peer_posts(fixture.out)
            old_reposts = sum(1 for p in posts_after
                              if p.get("metadata") == posts_at_kill[0].get("metadata")) - 1
            assert old_reposts == 0, posts_after
            new_posts = sum(1 for p in posts_after
                            if p.get("metadata") != posts_at_kill[0].get("metadata"))
            assert new_posts == 1 and new_post["id"] != peer_order_id, posts_after
            c2_observed = {
                "old_order_state": "CANCELED",
                "old_filled": canonical(order3.get("filled")),
                "fee_booked": canonical(fee_booked),
                "unique_fill_count": len(set(native_ids)),
                "old_hold": old_hold,
                "old_order_reposts": old_reposts,
                "new_posts": new_posts,
                "full_history_supplied": False,
            }
            c2_extraction = {
                "old_order_state": {"source": "STATUS request state after evidence + restart",
                                    "request": request3},
                "old_filled": {"source": "STATUS old order filled", "value": order3.get("filled")},
                "fee_booked": {"source": "sum of STATUS old order fills fee",
                               "fills": fills_view, "value": canonical(fee_booked)},
                "unique_fill_count": {"source": "distinct native_trade_id among old order fills",
                                      "native_trade_ids": sorted(set(native_ids)),
                                      "durable_FILL_APPLIED_count": len(facts3["fills"])},
                "old_hold": {"source": "STATUS funds_reserved=false + responsibilities.reserved=[]",
                             "funds_reserved": funds_reserved2, "reserved": responsibilities2.get("reserved")},
                "old_order_reposts": {"source": "peer.jsonl posts with original metadata minus original",
                                      "value": old_reposts},
                "new_posts": {"source": "peer.jsonl posts with new metadata", "value": new_posts},
                "full_history_supplied": {"source": "recovery config/diagnostics", "recovery_keys": ["pg"],
                                          "account_witness_configured": recovery2.get("account_witness_configured"),
                                          "peer_evidence": True},
            }
            raw2 = evidence.snapshot("C2", fixture, journal_events=journal.events(), extra={
                "activity-C2.json": activity2, "activity-C2-after-restart.json": activity3,
                "status-C2.json": request2, "status-C2-after-restart.json": request3,
                "recovery-C2.json": recovery2, "recovery-C2-restart.json": recovery3,
                "ready-C2.json": ready2, "ready-C2-restart.json": ready3,
                "followup-C2.json": followup,
                "resumed-C2.json": resumed, "new-order-status-C2.json": new_state,
                "commands.json": dict(case="C2", command="check_r1_acceptance.py --cases C1C2"
                                      + (" --c1-list-unavailable" if list_unavailable else ""),
                                      recovery_config_keys=["pg"],
                                      peer_evidence=read(fixture.out / "peer-evidence.json"))})
            evidence.write_case("C2", fixture, c2_observed, c2_extraction, raw2,
                                notes=["The local previous order is re-packed into the fresh peer receipt log "
                                       "and the durable Journal; the peer emits the same fill twice and the "
                                       "dedupe is taken from the live STATUS fills view and durable Journal."])
            return {"C1": c1_observed, "C2": c2_observed}
        finally:
            fixture.close()


# --------------------------------------------------------------------------- C3

def c3(root, bins, pg_bin, evidence):
    """Restart with an observed OPEN GTC (4 filled / 6 remaining); cancel while peer fills 6 more."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(initial_fill_shares=4, cancel_fill=True, first_order_fills_only=True,
                        wire_amounts=[["5000000", "10000000"], ["500000", "1000000"]])
        fixture = Fixture(root, bins, pg_bin, scenario, "C3").build()
        try:
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            pin = fixture.review("normal")
            fixture.op("SUBMIT", "normal", **pin)
            (fixture.out / "watch-release").touch()
            fixture.await_watch()
            fixture.start_reader()
            # Wait until the first fill (4 @ 0.5, fee 0.08) is both observed and durable.
            before = wait_for(lambda: fixture.op("STATUS", "normal"),
                              lambda v: v.get("orders") and v["orders"][0].get("filled") == "4",
                              seconds=20)
            order_row = before["orders"][0]
            order_id = order_row["id"]
            venue_order_id = order_row.get("venue_order_id")
            assert venue_order_id, order_row
            facts = wait_for(lambda: (journal.order_facts(order_id=order_id)
                                      if journal.order_facts(order_id=order_id)["fills"] else None),
                             bool, seconds=10)
            assert len(facts["fills"]) == 1, facts["fills"]
            # Restart: recovery must observe the order as OPEN and keep the 6-share liability.
            ready, recovery = fixture.restart(2, accepted=True)
            liab = recovery.get("liability_recovery") or {}
            assert liab.get("complete") is True, liab
            assert liab.get("strict_restore_complete") is False, liab
            assert liab.get("expected_order_count") == 1, liab
            assert liab.get("order_count") == 1, liab
            assert liab.get("open_count") == 1 and liab.get("terminal_count") == 0, liab
            assert [o.get("status") for o in liab.get("orders", [])] == ["OPEN"], liab
            assert recovery.get("account_witness_configured") is False, recovery
            assert recovery.get("account_witness_digest") is None, recovery
            assert recovery.get("recovery_basis") == "PERSONAL_LIABILITY_ONLY", recovery
            assert any(str(row).startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED")
                       for row in recovery.get("witness_differences") or []), recovery
            # Explicit authorization required before cancelling, then confirm the
            # original order is still tracked and cancelable.
            resumed = wait_for(
                lambda: fixture.op("RESUME_ACCOUNT", "resume", epoch=2,
                                   risk_domain=fixture.svc["domain"]["risk_domain"]),
                lambda r: r.get("state") != "WAITING_FOR_ACCOUNT_AND_JOURNAL", seconds=20)
            assert resumed.get("state") == "READY", resumed
            fixture.refresh_reader()
            wait_for(fixture.account_watch, lambda w: w and w.get("trusted"), seconds=20)
            current = wait_for(lambda: fixture.op("STATUS", "normal"),
                               lambda v: v.get("orders") and v["orders"][0].get("cancelable")
                               and "CANCEL" in v.get("actions", []), seconds=20)
            row = current["orders"][0]
            assert row["id"] == order_id, (row, order_id)
            assert row.get("venue_order_id") == venue_order_id, row
            assert row.get("filled") == "4", row
            remaining = Decimal(str(row.get("quantity"))) - Decimal(str(row.get("filled")))
            assert remaining == Decimal(6), (row.get("quantity"), row.get("filled"))
            still_tracked = bool(row.get("id") == order_id and row.get("cancelable")
                                 and "CANCEL" in current.get("actions", []))
            fixture.op("CANCEL", "normal", order=row["id"], order_revision=row["revision"])
            final = wait_for(lambda: fixture.op("STATUS", "normal"),
                             lambda v: v.get("state") in ("FILLED", "CANCELED", "CANCELLED")
                             and v.get("orders") and v["orders"][0].get("filled") == "10",
                             seconds=25)
            final_row = final["orders"][0]
            cancels = peer_cancels(fixture.out)
            assert cancels == [venue_order_id], (cancels, venue_order_id)
            assert final.get("state") == "FILLED", final
            fills_view = final_row.get("fills") or []
            native_ids = [f.get("native_trade_id") for f in fills_view if f.get("native_trade_id")]
            assert len(fills_view) == 2 and len(set(native_ids)) == 2, fills_view
            assert sorted(Decimal(str(f.get("qty"))) for f in fills_view) == [Decimal(4), Decimal(6)], fills_view
            facts_after = journal.order_facts(order_id=order_id)
            assert len(facts_after["fills"]) == 2, facts_after["fills"]
            # The live fill that completes the order can record an ORDER_TERMINAL
            # (state FILLED, incremental fill report) before the terminal witness
            # (FILLED_CUMULATIVE, qty 10) is reconciled. Require a FILLED terminal
            # and no non-FILLED terminal; record the exact event count in proof.
            terminal_states = [t["payload"].get("state") for t in facts_after["terminals"]]
            assert "FILLED" in terminal_states and all(s == "FILLED" for s in terminal_states), facts_after["terminals"]
            assert any(t["payload"].get("report", {}).get("kind") == "FILLED_CUMULATIVE"
                       and canonical(t["payload"].get("report", {}).get("qty")) == "10"
                       for t in facts_after["terminals"]), facts_after["terminals"]
            posts = peer_posts(fixture.out)
            old_posts = [p for p in posts if p.get("id") == venue_order_id]
            old_reposts = max(0, len(old_posts) - 1)
            assert old_reposts == 0 and len(posts) == 1, posts
            # The reservation release follows the terminal transition on the next
            # service status tick; wait for the released durable projection.
            responsibilities = wait_for(
                lambda: read(fixture.out / "service-status.json").get("responsibilities", {}),
                lambda r: r.get("reserved") == [], seconds=15)
            assert final.get("funds_reserved") is False, final
            assert responsibilities.get("reserved") == [], responsibilities.get("reserved")
            target = max(int(final["journal_sequence"]), facts_after["terminals"][-1]["sequence"])
            cycles = fresh_cycles(fixture, journal, target, 2)
            followup = followup_cancel(fixture, journal, "after-c3", venue_order_id)
            assert len(journal.order_facts(order_id=order_id)["fills"]) == 2
            observed = {
                "remaining_before_cancel": canonical(remaining),
                "still_tracked_before_cancel": still_tracked,
                "cancel_targets_original": cancels == [venue_order_id],
                "old_order_state": final.get("state"),
                "old_filled": canonical(final_row.get("filled")),
                "old_order_reposts": old_reposts,
                "unique_fill_count": len(set(native_ids)),
                "old_hold": "0",
            }
            extraction = {
                "remaining_before_cancel": {"source": "STATUS quantity - filled before cancel",
                                            "quantity": row.get("quantity"), "filled": row.get("filled"),
                                            "value": canonical(remaining)},
                "still_tracked_before_cancel": {"source": "STATUS order id/cancelable/actions before cancel",
                                                "order_id": row.get("id"), "cancelable": row.get("cancelable"),
                                                "actions": current.get("actions")},
                "cancel_targets_original": {"source": "peer.jsonl cancel row vs original venue_order_id",
                                            "cancel": cancels, "original_venue_order_id": venue_order_id},
                "old_order_state": {"source": "final STATUS state", "value": final.get("state")},
                "old_filled": {"source": "final STATUS old order filled", "value": final_row.get("filled")},
                "old_order_reposts": {"source": "peer posts with original venue order id minus one",
                                      "value": old_reposts},
                "unique_fill_count": {"source": "distinct native_trade_id in final fills view + durable FILL_APPLIED",
                                      "native_trade_ids": sorted(set(native_ids)),
                                      "durable_fill_count": len(facts_after["fills"]),
                                      "durable_terminal_states": terminal_states},
                "old_hold": {"source": "final STATUS funds_reserved=false + responsibilities.reserved=[] after terminal tick",
                             "funds_reserved": final.get("funds_reserved"),
                             "reserved": responsibilities.get("reserved")},
            }
            raw = evidence.snapshot("C3", fixture, journal_events=journal.events(), extra={
                "post-terminal-cycles-C3.json": cycles, "followup-C3.json": followup,
                "recovery-C3.json": recovery, "ready-C3.json": ready,
                "status-before-restart-C3.json": before, "status-before-cancel-C3.json": current,
                "status-final-C3.json": final, "resumed-C3.json": resumed,
                "commands.json": dict(case="C3", command="check_r1_acceptance.py --cases C3",
                                      recovery_config_keys=["pg"],
                                      initial_fill_shares=4, cancel_fill=True)})
            evidence.write_case("C3", fixture, observed, extraction, raw,
                                notes=["Headless control API performed the cancel on the original order id; "
                                       "no actual desktop workbench click is claimed."])
            return {"C3": observed}
        finally:
            fixture.close()


# --------------------------------------------------------------------------- C4

def c4(root, bins, pg_bin, evidence):
    """User emergency STOP + restart + ordinary recovery; control query times out once."""
    with database(Path(root), Path(pg_bin)) as db:
        fixture = Fixture(root, bins, pg_bin, {}, "C4").build()
        try:
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            pin = fixture.review("normal")
            fixture.op("SUBMIT", "normal", **pin)
            (fixture.out / "watch-release").touch()
            fixture.await_watch()
            fixture.start_reader()
            current = wait_for(lambda: fixture.op("STATUS", "normal"),
                               lambda v: v.get("orders") and v.get("state") in ("ACKED", "PARTIALLY_FILLED"),
                               seconds=20)
            row = current["orders"][0]
            order_id, venue_order_id = row["id"], row.get("venue_order_id")
            assert venue_order_id, row
            posts_before_stop = peer_posts(fixture.out)
            assert len(posts_before_stop) == 1, posts_before_stop
            wait_for(lambda: journal.order_facts(order_id=order_id)["installed"]
                     and journal.durable() >= journal.order_facts(order_id=order_id)["installed"][0]["sequence"],
                     bool, seconds=10)
            # Emergency STOP through the existing control action; durable ack required.
            ack = fixture.control("--config", str(fixture.out / "control.json"), "--action", "stop",
                                  "--command-id", uuid.uuid4().hex, "--reason", "user-emergency")
            assert ack.get("durable_ack") is True, ack
            stop_events = wait_for(
                lambda: [e for e in journal.events() if e["event_type"] == "STOP_EFFECTIVE"],
                lambda rows: bool(rows), seconds=10)
            stop_path = Path(fixture.svc["stop_file"])
            # Ordinary restart must restore the GLI liability but never release STOP.
            ready, recovery = fixture.restart(2, accepted=True)
            liability = recovery.get("liability_recovery") or {}
            assert liability.get("complete") is True, liability
            assert liability.get("strict_restore_complete") is False, liability
            assert liability.get("expected_order_count") == 1, liability
            assert liability.get("open_count") == 1, liability
            assert recovery.get("recovery_basis") == "PERSONAL_LIABILITY_ONLY", recovery
            assert recovery.get("account_witness_configured") is False, recovery
            assert recovery.get("account_witness_digest") is None, recovery
            assert any(str(x).startswith("EXTERNAL_ACCOUNT_WITNESS_REQUIRED")
                       for x in recovery.get("witness_differences") or []), recovery
            assert ready.get("stopped") is True, ready
            status_after_restart = read(fixture.out / "service-status.json")
            assert status_after_restart.get("stopped") is True, status_after_restart.get("stopped")
            stop_reason = str(status_after_restart.get("stop_reason") or "")
            assert "emergency" in stop_reason.lower(), stop_reason
            # An ordinary explicit resume must be refused: STOP remains active.
            resumed = wait_for(
                lambda: fixture.op("RESUME_ACCOUNT", "resume", epoch=2,
                                   risk_domain=fixture.svc["domain"]["risk_domain"]),
                lambda r: r.get("state") != "WAITING_FOR_ACCOUNT_AND_JOURNAL", seconds=20)
            assert resumed.get("state") == "STOP_REMAINS_ACTIVE", resumed
            status_after_resume = read(fixture.out / "service-status.json")
            stop_still = stop_path.exists() and status_after_resume.get("stopped") is True
            assert stop_still and "emergency" in str(status_after_resume.get("stop_reason") or "").lower()
            # Disconnect the control query once: real operator_live projection over a
            # local 3s black-hole socket; it must report unknown status + retry only,
            # never a resume action and never a second writer.
            bridge = bridge_control_timeout(fixture, bins)
            assert bridge["unknown"] is True, bridge
            posts_after = peer_posts(fixture.out)
            new_posts = max(0, len(posts_after) - len(posts_before_stop))
            old_reposts = sum(1 for p in posts_after
                              if p.get("metadata") == posts_before_stop[0].get("metadata")) - 1
            assert new_posts == 0 and old_reposts == 0, posts_after
            running = [p for p in fixture.processes if p.poll() is None]
            second_writer = bool(bridge["second_writer"]
                                 or bridge["processes_after"]["supervisors"] != 1
                                 or bridge["processes_after"]["services"] != 1
                                 or len(running) != 1)
            assert second_writer is False, (bridge, len(running))
            emergency_stop_retained = bool(
                resumed.get("state") == "STOP_REMAINS_ACTIVE"
                and status_after_resume.get("stopped") is True
                and "emergency" in str(status_after_resume.get("stop_reason") or "").lower()
                and stop_still and stop_events)
            observed = {
                "emergency_stop_retained": emergency_stop_retained,
                "new_posts": new_posts,
                "old_order_reposts": old_reposts,
                "timeout_status_unknown": bridge["unknown"],
                "second_writer_started": second_writer,
            }
            extraction = {
                "emergency_stop_retained": {
                    "source": "durable stop ack + STOP_EFFECTIVE journal event + post-restart STATUS stopped/stop_reason + RESUME_ACCOUNT result",
                    "ack": ack, "stop_events": [dict(sequence=e["sequence"], payload=e["payload"]) for e in stop_events],
                    "resume": resumed, "stopped": status_after_resume.get("stopped"),
                    "stop_reason": status_after_resume.get("stop_reason"),
                    "stop_file_exists": stop_path.exists(), "recovery_basis": recovery.get("recovery_basis"),
                },
                "new_posts": {"source": "peer.jsonl posts after emergency stop (none allowed)", "value": new_posts},
                "old_order_reposts": {"source": "peer.jsonl posts with original metadata minus original",
                                      "value": old_reposts},
                "timeout_status_unknown": {
                    "source": "real operator_live.PersonalOperator.accounts() after a real 3s control timeout to a local black-hole socket",
                    "bridge": bridge},
                "second_writer_started": {
                    "source": "CIM supervisor/service process counts before/after timeout + driver running process count",
                    "bridge_before": bridge["processes_before"], "bridge_after": bridge["processes_after"],
                    "driver_running": len(running)},
            }
            raw = evidence.snapshot("C4", fixture, journal_events=journal.events(), extra={
                "recovery-C4.json": recovery, "ready-C4.json": ready,
                "status-before-stop-C4.json": current, "stop-ack-C4.json": ack,
                "status-after-restart-C4.json": status_after_restart,
                "status-after-resume-C4.json": status_after_resume,
                "bridge-timeout-C4.json": bridge,
                "commands.json": dict(case="C4", command="check_r1_acceptance.py --cases C4",
                                      recovery_config_keys=["pg"],
                                      control_timeout_socket="127.0.0.1 ephemeral black-hole (no reply)",
                                      note="bridge binding supplied for fixture; synthetic isolated LIVE catalogue")})
            evidence.write_case("C4", fixture, observed, extraction, raw,
                                notes=["timeout_status_unknown was verified through the actual operator_live.accounts() "
                                       "bridge projection with a real 3-second control-query timeout against a local "
                                       "black-hole socket; no desktop click is claimed.",
                                       "The bridge account catalogue is a synthetic isolated LIVE record; "
                                       "Synthetic read-only LIVE registration fields were supplied for the isolated service copy."])
            return {"C4": observed}
        finally:
            fixture.close()


# --------------------------------------------------------------------------- A1

def a1(root, bins, pg_bin, evidence):
    """Headless first personal GTC order: place at exact worst cost, query, cancel by original id.

    `visible_without_receipt` is a desktop-only field and is left unverified: the
    headless ACCOUNT_ACTIVITY projection proves only that the service-side order
    is visible without any receipt.  A2 is documented as not passed (the fixed
    30 pUSD allocation cannot fund the 80 worst-cost order; see notes).
    """
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(collateral_units=100_000_000, fee_upper_bps=2500,
                        service_fee_bps=2500,
                        bid_price="0.70", ask_price="0.80",
                        wire_amounts=[["8000000", "10000000"], ["64000000", "80000000"],
                                      ["80800000", "101000000"]],
                        allocation_amount="30", capital_cap="30",
                        max_order_notional="100", max_in_flight_notional="100")
        fixture = Fixture(root, bins, pg_bin, scenario, "A1").build()
        try:
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            activation_posts = len(peer_posts(fixture.out))
            assert activation_posts == 0, activation_posts

            def observed_resource():
                status = read(fixture.out / "service-status.json")
                risk = status.get("responsibilities", {}).get("risk", {})
                resource = risk.get("resource") or {}
                return risk if resource.get("ceilings") else None

            risk0 = wait_for(observed_resource, bool, seconds=25)
            resource0 = risk0["resource"]
            policy0 = risk0["account_runtime"]["policy"]
            pUSD0 = resource0.get("assets", {}).get("pUSD", {})
            order_limit = str(policy0.get("max_order_notional"))
            assert order_limit == "100", policy0
            assert pUSD0.get("total") == "100" and pUSD0.get("available") == "100", pUSD0
            # Exact synthetic worst-cost arithmetic: 10 shares * 0.8 + 25% fee = 10.
            pin = fixture.review("normal", qty="10", price="0.8", fee_bps=2500, max_order="100")
            fixture.op("SUBMIT", "normal", **pin)
            (fixture.out / "watch-release").touch()
            fixture.await_watch()
            fixture.start_reader()
            current = wait_for(
                lambda: fixture.op("STATUS", "normal"),
                lambda v: v.get("orders") and v.get("state") in ("ACKED", "PARTIALLY_FILLED")
                and v["orders"][0].get("cancelable"), seconds=25)
            row = current["orders"][0]
            order_id, venue_order_id = row["id"], row.get("venue_order_id")
            assert venue_order_id, row
            wait_for(lambda: [p for p in peer_posts(fixture.out)
                              if p.get("id") == venue_order_id],
                     lambda rows: len(rows) == 1, seconds=10)
            # Headless replacement for "open the order page": ACCOUNT_ACTIVITY
            # returns the order; no receipt file is read or created.
            activity = fixture.try_activity()
            activity_requests = activity.get("requests", []) if isinstance(activity, dict) else []
            activity_order = next((o for o in activity.get("orders", [])
                                   if o.get("id") == order_id), None) if isinstance(activity, dict) else None
            headless_visible = bool(
                activity_order is not None
                and any(r.get("request_id") == "normal" for r in activity_requests))
            receipt_dir = fixture.out / "receipts"
            assert headless_visible, activity
            assert not receipt_dir.exists(), "headless fixture must not rely on a desktop receipt"
            # Cancel the original order by its original id / revision.
            fixture.op("CANCEL", "normal", order=row["id"], order_revision=row["revision"])
            final = wait_for(lambda: fixture.op("STATUS", "normal"),
                             lambda v: v.get("state") in ("CANCELED", "CANCELLED"), seconds=20)
            final_row = final["orders"][0]
            cancels = peer_cancels(fixture.out)
            assert cancels == [venue_order_id], (cancels, venue_order_id)
            assert final_row["id"] == order_id, (final_row["id"], order_id)
            assert final.get("funds_reserved") is False, final
            responsibilities = wait_for(
                lambda: read(fixture.out / "service-status.json").get("responsibilities", {}),
                lambda r: not r.get("reserved") and r.get("order_count") == 0, seconds=15)
            reserved = responsibilities.get("reserved") or []
            outstanding_hold = canonical(sum((Decimal(str(row.get("amount", "0"))) for row in reserved), Decimal(0)))
            remaining_open = int(responsibilities.get("order_count", 0))
            assert remaining_open == 0, responsibilities
            assert outstanding_hold == "0", reserved
            posts = peer_posts(fixture.out)
            new_posts = len(posts)
            assert new_posts == 1, posts
            recovery_keys = sorted(fixture.svc["recovery"].keys())
            assert recovery_keys == ["pg"], recovery_keys
            assert not (fixture.out / "peer-state").exists() and not (fixture.out / "peer-tape").exists()
            original_canceled = bool(
                final.get("state") in ("CANCELED", "CANCELLED")
                and final_row["id"] == order_id and cancels == [venue_order_id])
            observed = {
                "full_history_supplied": False,
                "activation_posts": activation_posts,
                "new_posts": new_posts,
                "remaining_open": remaining_open,
                "outstanding_hold": outstanding_hold,
                "order_limit": order_limit,
                "original_order_canceled": original_canceled,
            }
            extraction = {
                "full_history_supplied": {
                    "source": "service.json recovery keys + absence of witness files; peer only exposes current/live orders",
                    "recovery_keys": recovery_keys,
                    "peer_state_present": (fixture.out / "peer-state").exists(),
                    "peer_tape_present": (fixture.out / "peer-tape").exists(),
                    "peer_orders_endpoint": "fixture returns only currently open orders (no account history)"},
                "activation_posts": {"source": "peer.jsonl posts before first SUBMIT (credentials apply + supervisor start only)",
                                     "value": activation_posts},
                "new_posts": {"source": "peer.jsonl posts after the single GTC submit", "value": new_posts},
                "remaining_open": {"source": "service-status responsibilities.order_count after cancel",
                                   "order_count": remaining_open, "open_orders": read(fixture.out / "service-status.json").get("open_orders")},
                "outstanding_hold": {"source": "sum of service-status responsibilities.reserved after cancel",
                                     "reserved": reserved, "funds_reserved": final.get("funds_reserved"),
                                     "value": outstanding_hold},
                "order_limit": {"source": "responsibilities.risk.account_runtime.policy.max_order_notional",
                                "policy": policy0},
                "original_order_canceled": {
                    "source": "final STATUS CANCELED by original order id + peer cancel row == original venue order id",
                    "order_id": order_id, "venue_order_id": venue_order_id,
                    "final_state": final.get("state"), "peer_cancel": cancels},
                "visible_without_receipt": {
                    "source": "NOT DESKTOP EVIDENCE: headless ACCOUNT_ACTIVITY only",
                    "headless_activity_visible": headless_visible,
                    "receipt_dir_exists": receipt_dir.exists()},
            }
            # Record the observed ownership/resource facts that make A2 blocked.
            risk_after = read(fixture.out / "service-status.json").get("responsibilities", {}).get("risk", {})
            resource_after = risk_after.get("resource") or {}
            a2_block = {
                "expected_without_blocker": {
                    "venue_free_after_external_50_and_resting_80": "70",
                    "after_resting_personal_ceiling": "40",
                    "new_gtc_worst_80_posts": 1,
                    "preview30_allowed": True},
                "observed_candidate_limit": {
                    "allocation_amount": scenario["allocation_amount"],
                    "owner_free": resource0.get("owner_free"),
                    "ceilings_before_order": resource0.get("ceilings"),
                    "ceilings_after_cancel": resource_after.get("ceilings"),
                    "reason": "the fixed 30 pUSD strategy allocation caps the personal ceiling at 30; "
                              "an 80 worst-cost GTC cannot be funded after the 150 free / 70 post-resting state, "
                              "so the expected 40 ceiling semantics required by A2 are not available on this candidate"},
                "verdict": "A2 NOT PASSED - documented blocker, not claimed as observed success"}
            raw = evidence.snapshot("A1", fixture, journal_events=journal.events(), extra={
                "resource-before-order-A1.json": resource0,
                "resource-after-cancel-A1.json": resource_after,
                "activity-headless-A1.json": activity,
                "status-current-A1.json": current, "status-final-A1.json": final,
                "responsibilities-final-A1.json": responsibilities,
                "a2-blocked-A1.json": a2_block,
                "commands.json": dict(case="A1", command="check_r1_acceptance.py --cases A1",
                                      recovery_config_keys=recovery_keys,
                                      fee_upper_bps=2500, price="0.8", qty="10",
                                      worst_cost="10", note="headless personal GTC cancel; no desktop click")})
            evidence.write_case("A1", fixture, observed, extraction, raw,
                                unverified=("visible_without_receipt",),
                                notes=["visible_without_receipt is UI-only and remains unverified; the headless "
                                       "ACCOUNT_ACTIVITY read is recorded only as a service-side proxy.",
                                       "A1 is partial headless: first activation is credentials apply + supervisor start; "
                                       "no isolated desktop activation/receipt-click was run.",
                                       "A2 is documented NOT PASSED: the fixed 30 pUSD allocation caps the personal "
                                       "ceiling at 30 (owner_free/ceilings); the expected 40 ceiling and worst-80 order "
                                       "cannot be funded on this candidate. See a2-blocked-A1.json."])
            return {"A1": observed}
        finally:
            fixture.close()


# Standalone control experiment. Not A2: no strategy allocation or free-pool
# accounting is simulated, and the deposit happens while the same service runs.
def fixed_account(status, account, venue):
    resp = status["responsibilities"]
    risk = resp["risk"]
    runtime = risk["account_runtime"]
    resource = risk["resource"]
    cash = resource["assets"]["pUSD"]
    assert runtime["account"] == account and runtime["personal_order_owner"] is True, runtime
    assert runtime["sync_ready"] is True and risk["conflict"] is False, risk
    assert risk["account_watch"]["trusted"] is True and risk["account_watch"]["state"] == "MATCHED", risk
    assert not resource["shortages"] and not resource.get("conflict"), resource
    assert canonical(cash["total"]) == canonical(cash["available"]) == venue, cash
    for field in ("ceilings", "owner_free"):
        assert canonical(resource[field]["desk-tickets"]["pUSD"]) == "30", resource
    assert canonical(runtime["policy"]["max_order_notional"]) == "100", runtime
    assert resp["order_count"] == resp["pending_fills"] == 0 and resp["reserved"] == [], resp
    return dict(account=runtime["account"], auth_generation=runtime["auth_generation"],
                epoch=runtime["epoch"], policy=runtime["policy"], risk_domain=runtime["risk_domain"],
                writer=status["writer_instance_id"], resource_generation=resource["generation"])


def a2_fixed(root, bins, pg_bin, evidence):
    """A separate, hot-deposit test for the existing desk-tickets allocation."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(collateral_units=100_000_000, fee_upper_bps=2500, service_fee_bps=2500,
                        bid_price="0.70", ask_price="0.80", allocation_amount="30", capital_cap="30",
                        max_order_notional="100", max_in_flight_notional="100",
                        wire_amounts=[["8000000", "10000000"], ["64000000", "80000000"],
                                      ["80800000", "101000000"]])
        fixture = Fixture(root, bins, pg_bin, scenario, "A2_FIXED").build()
        output = evidence.dir / "A2_FIXED.json"
        report = dict(case="A2_FIXED", standalone=True, outcome="INCOMPLETE",
                      scope="Online external deposit, fixed personal allocation, headless loopback",
                      unverified=["A2", "separate strategy budget", "strategy PnL", "restart", "desktop"])
        try:
            save(output, report)
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            status_path = fixture.out / "service-status.json"
            before = read(status_path)
            identity = fixed_account(before, fixture.account, "100")
            assert identity["auth_generation"] == 1 and identity["epoch"] == 1, identity
            assert not peer_posts(fixture.out) and not journal.events()
            # Publish the file atomically so the peer cannot see partial JSON.
            temp = fixture.out / "external-deposit.tmp"
            save(temp, dict(deposit_units=50_000_000))
            temp.replace(fixture.out / "external-deposit.json")

            def deposited(status):
                risk = status["responsibilities"]["risk"]
                resource = risk.get("resource") or {}
                return (resource.get("assets", {}).get("pUSD", {}).get("available") == "150"
                        and risk["account_watch"]["last_match_ns"] >
                        before["responsibilities"]["risk"]["account_watch"]["last_match_ns"])

            after = wait_for(lambda: read(status_path), deposited, seconds=25)
            assert fixed_account(after, fixture.account, "150") == identity
            assert not peer_posts(fixture.out) and not journal.events() and journal.durable() == 0
            assert after["fills"] == before["fills"] == 0
            observed = after["responsibilities"]["risk"]["resource"]
            report.update(identity=identity,
                          venue_before=before["responsibilities"]["risk"]["resource"]["assets"]["pUSD"]["available"],
                          venue_after=observed["assets"]["pUSD"]["available"],
                          fixed_personal_ceiling=observed["ceilings"]["desk-tickets"]["pUSD"],
                          deposit_journal_delta=journal.durable(),
                          raw_artifacts=evidence.snapshot("A2_FIXED", fixture, journal_events=journal.events(),
                                                          extra={"before.json": before, "after-deposit.json": after}))
            save(output, report)
            (fixture.out / "watch-release").touch()
            fixture.start_reader()
            rejects = {}
            # Worst cost is exactly qty at 0.80 plus 25%. 80 probes only the
            # personal cap. 101 also exceeds policy; the earlier cap may win.
            for qty in ("80", "101"):
                key = "fixed-over-" + qty
                pin = fixture.review(key, qty=qty, price="0.8", fee_bps=2500, max_order="100")
                submitted = fixture.op("SUBMIT", key, **pin)
                rejected = wait_for(lambda: fixture.op("STATUS", key),
                                    lambda r: "REJECTED" in (r.get("state"), r.get("request"),
                                                             r.get("admission")), seconds=20)
                assert rejected["request_id"] == key and not rejected.get("orders"), rejected
                assert rejected["funds_reserved"] is False and not peer_posts(fixture.out), rejected
                # An opaque rejection proves zero dispatch only. Preserve the
                # raw reason and keep classification partial for an unknown code.
                budget_codes = {"RESOURCE_BUDGET_INSUFFICIENT", "INSUFFICIENT_FUNDS", "CAPITAL_AUTHORIZATION"}
                allowed = budget_codes | ({"RISK_LIMIT"} if qty == "101" else set())
                rejects[key] = dict(submitted=submitted, status=rejected,
                                    budget_or_limit_confirmed=str(rejected.get("reason")) in allowed)
                report["rejections"] = rejects
                save(output, report)
            assert not any(e["event_type"] in ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "FILL_APPLIED")
                           for e in journal.events())
            key = "fixed-small"
            pin = fixture.review(key, qty="10", price="0.8", fee_bps=2500, max_order="100")
            fixture.op("SUBMIT", key, **pin)
            ack = wait_for(lambda: fixture.op("STATUS", key),
                           lambda v: v.get("state") == "ACKED" and v["orders"][0]["cancelable"], seconds=25)
            row = ack["orders"][0]
            assert ack["funds_reserved"] is True and canonical(row["quantity"]) == "10", ack
            fixture.op("CANCEL", key, order=row["id"], order_revision=row["revision"])
            final = fixture.until(key, "CANCELED", "CANCELLED", seconds=20)
            assert final["funds_reserved"] is False and final["orders"][0]["id"] == row["id"], final
            cycles = fresh_cycles(fixture, journal, int(final["journal_sequence"]), 1)
            assert fixed_account(cycles[-1], fixture.account, "150") == identity
            posts = peer_posts(fixture.out)
            assert len(posts) == 1 and posts[0]["id"] == row["venue_order_id"], posts
            assert posts[0]["full_shares"] == 10 and peer_cancels(fixture.out) == [posts[0]["id"]]
            events = journal.events()
            check_clean_events(events)
            assert not any(e["event_type"] == "FILL_APPLIED" for e in events)
            assert [e["order_ref"] for e in events if e["event_type"] == "ORDER_INSTALLED"] == [row["id"]]
            assert cycles[-1]["responsibilities"]["journal_durable"] >= events[-1]["sequence"]
            facts = journal.order_facts(order_id=row["id"])
            assert facts["terminals"] and all(t["payload"]["state"] in ("CANCELED", "CANCELLED")
                                               for t in facts["terminals"]), facts
            raw = evidence.snapshot("A2_FIXED", fixture, journal_events=events, extra={
                "before.json": before, "after-deposit.json": after, "rejections.json": rejects,
                "small-open.json": ack, "small-final.json": final, "post-cancel.json": cycles[-1]})
            confirmed = all(v["budget_or_limit_confirmed"] for v in rejects.values())
            if not confirmed:
                report["unverified"].append("specific refusal reason; inspect rejection records")
            report.update(outcome="OBSERVED" if confirmed else "PARTIAL", over_limit_posts=0,
                          small_posts=len(posts), small_state=final["state"], raw_artifacts=raw)
            save(output, report)
            return {"A2_FIXED": dict(outcome=report["outcome"], report=str(output))}
        finally:
            fixture.close()


def race_submit(fixture, pins):
    """Two independent control calls. Fixture.op uses a shared query.json; never race that file."""
    from concurrent.futures import ThreadPoolExecutor
    barrier = threading.Barrier(2, timeout=10)

    def submit(key):
        path = fixture.out / ("submit-" + uuid.uuid4().hex + ".json")
        save(path, dict(operation="SUBMIT", request_id=key, **pins[key]))
        barrier.wait()
        return fixture.control("--config", str(fixture.out / "control.json"),
                               "--action", "personal-order", "--command-id", uuid.uuid4().hex,
                               "--request", str(path))

    assert len(pins) == 2
    with ThreadPoolExecutor(max_workers=2) as workers:
        return dict(zip(pins, workers.map(submit, pins)))


def b3_fixed(root, bins, pg_bin, evidence):
    """Exercise two real local submissions competing for a fixed allocation. Not original B3."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(collateral_units=100_000_000, fee_upper_bps=2500, service_fee_bps=2500,
                        bid_price="0.70", ask_price="0.80", allocation_amount="70", capital_cap="70",
                        max_order_notional="100", max_in_flight_notional="100",
                        wire_amounts=[["32000000", "40000000"]])
        fixture = Fixture(root, bins, pg_bin, scenario, "B3_FIXED").build()
        output = evidence.dir / "B3_FIXED.json"
        report = dict(case="B3_FIXED", standalone=True, outcome="INCOMPLETE",
                      scope="Fixed 70 allocation, concurrent control calls, no preexisting orders",
                      unverified=["B3", "20 reflected plus 10 unreflected", "stale cut injection"])
        try:
            save(output, report)
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            path = fixture.out / "service-status.json"
            before = read(path)
            risk = before["responsibilities"]["risk"]
            assert risk["account_runtime"]["sync_ready"] is True
            assert canonical(risk["resource"]["ceilings"]["desk-tickets"]["pUSD"]) == "70"
            assert not peer_posts(fixture.out) and not journal.events()
            keys = ("race-left", "race-right")
            pins = {key: fixture.review(key, qty="40", price="0.8", fee_bps=2500, max_order="100")
                    for key in keys}
            (fixture.out / "watch-release").touch()
            fixture.start_reader()
            submissions = race_submit(fixture, pins)

            def decided(states):
                return all(s.get("state") == "ACKED" or "REJECTED" in
                           (s.get("state"), s.get("request"), s.get("admission")) for s in states.values())

            states = wait_for(lambda: {key: fixture.op("STATUS", key) for key in keys},
                              decided, seconds=25)
            winner, = [key for key, value in states.items() if value["state"] == "ACKED"]
            loser, = [key for key in keys if key != winner]
            rejected, ack = states[loser], states[winner]
            assert rejected["request_id"] == loser and not rejected.get("orders")
            assert rejected["funds_reserved"] is False and ack["funds_reserved"] is True
            row, = ack["orders"]
            assert row["cancelable"] is True and not row["fills"]
            posted, = peer_posts(fixture.out)
            assert posted["id"] == row["venue_order_id"] and posted["full_shares"] == 40
            assert not peer_cancels(fixture.out)
            floor = max(int(v["journal_sequence"]) for v in states.values())

            def held(s):
                r = s["responsibilities"]
                return (r["journal_durable"] >= floor and r["economic_sequence"] >= floor
                        and r["reserved"] == [{"asset": "pUSD", "amount": "40"}])

            holding = wait_for(lambda: read(path), held, seconds=20)
            assert canonical(holding["responsibilities"]["risk"]["resource"]["ceilings"]
                             ["desk-tickets"]["pUSD"]) == "30"
            installed, = [e for e in journal.events() if e["event_type"] == "ORDER_INSTALLED"]
            assert installed["payload"]["request_id"] == winner and installed["order_ref"] == row["id"]
            assert canonical(installed["payload"]["reserved_cash"]) == "40"
            assert not journal.order_facts(order_id=row["id"])["terminals"]
            fixture.op("CANCEL", winner, order=row["id"], order_revision=row["revision"])
            final = fixture.until(winner, "CANCELED", "CANCELLED", seconds=20)
            assert final["funds_reserved"] is False and final["orders"][0]["id"] == row["id"]
            cycles = fresh_cycles(fixture, journal, int(final["journal_sequence"]), 1)
            assert canonical(cycles[-1]["responsibilities"]["risk"]["resource"]["ceilings"]
                             ["desk-tickets"]["pUSD"]) == "70"
            assert peer_cancels(fixture.out) == [posted["id"]] and len(peer_posts(fixture.out)) == 1
            events = journal.events()
            check_clean_events(events)
            assert len([e for e in events if e["event_type"] == "ORDER_INSTALLED"]) == 1
            assert not any(e["event_type"] == "FILL_APPLIED" for e in events)
            assert journal.order_facts(order_id=row["id"])["terminals"]
            reason = rejected.get("reason")
            confirmed = reason in ("RESOURCE_BUDGET_INSUFFICIENT", "INSUFFICIENT_FUNDS",
                                   "CAPITAL_AUTHORIZATION")
            raw = evidence.snapshot("B3_FIXED", fixture, journal_events=events, extra={
                "before.json": before, "submissions.json": submissions, "decisions.json": states,
                "held.json": holding, "final.json": final, "after.json": cycles[-1]})
            report.update(outcome="OBSERVED" if confirmed else "PARTIAL", reason=reason,
                          winner=winner, loser=loser, raw_artifacts=raw)
            save(output, report)
            return {"B3_FIXED": dict(outcome=report["outcome"], report=str(output))}
        finally:
            fixture.close()


def check_external_view(status, asset, holds, missing, quote, shares, count, active=False):
    """Only this test's two controlled orders may affect inventory or realized cash."""
    resp = status["responsibilities"]
    risk = resp["risk"]
    resource = risk["resource"]
    assert risk["account_runtime"]["sync_ready"] is True and risk["conflict"] is False
    assert risk["account_watch"]["trusted"] is True and risk["account_watch"]["state"] == "MATCHED"
    assert resource["external_count"] == count and not resource["shortages"] and not resource.get("conflict")
    assert {k: canonical(v) for k, v in resource["external_holds"].items()} == holds
    assert set(resource["unavailable_assets"]) == set(missing)
    fees = {k: canonical(v) for k, v in resource["external_fee_bounds"].items() if Decimal(v) != 0}
    assert fees == ({"pUSD": "0.07"} if "pUSD" in holds else {})
    assert canonical(resource["assets"]["pUSD"]["total"]) == "16.88"
    assert canonical(resource["assets"][asset]["total"]) == "6"
    free = resource["owner_free"]["desk-tickets"]
    assert canonical(free[asset]) == "6" and canonical(free["pUSD"]) == ("14.33" if active else "14.88")
    cap = resource["ceilings"]["desk-tickets"]
    assert canonical(cap["pUSD"]) == quote
    if shares is None:
        assert cap.get(asset) is None and asset in missing
    else:
        assert canonical(cap[asset]) == shares
    assert resp["pending_fills"] == resp["unknown_count"] == 0 and resp["order_count"] == int(active)
    assert resp["reserved"] == ([{"amount": "0.55", "asset": "pUSD"}] if active else [])
    assert not status["financial_reconciliation"]["unresolved"]


def external_orders(root, bins, pg_bin, evidence):
    """Observe foreign locks without claiming, cancelling or booking them as fills."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(initial_fill_shares=6, first_order_fills_only=True, external_order_fixture=True,
                        wire_amounts=[["5000000", "10000000"], ["500000", "1000000"]])
        fixture = Fixture(root, bins, pg_bin, scenario, "EXTERNAL").build()
        report = dict(case="EXTERNAL", standalone=True, outcome="INCOMPLETE",
                      scope="Isolated GTC, complete gross account snapshot, one controlled outcome")
        output = evidence.dir / "EXTERNAL.json"
        proof = {}
        try:
            save(output, report)
            fixture.start()
            fixture.await_watch()
            journal = Journal(db, fixture.out)
            asset = fixture.instrument
            first = "external-setup"
            fixture.op("SUBMIT", first, **fixture.review(first))
            (fixture.out / "watch-release").touch()
            fixture.start_reader()
            partial = wait_for(lambda: fixture.op("STATUS", first),
                               lambda v: v.get("orders") and v["orders"][0].get("filled") == "6"
                               and v["orders"][0].get("cancelable"), seconds=25)
            row = partial["orders"][0]
            fixture.op("CANCEL", first, order=row["id"], order_revision=row["revision"])
            final = fixture.until(first, "CANCELED", "CANCELLED", seconds=25)
            assert final["orders"][0]["filled"] == "6" and final["funds_reserved"] is False
            proof["setup-final.json"] = final
            baseline = fresh_cycles(fixture, journal, int(final["journal_sequence"]), 1)[0]
            check_external_view(baseline, asset, {}, [], "14.88", "6", 0)
            proof["baseline.json"] = baseline
            # These are external resting rows only. Matched history, if present,
            # predates the observation. No foreign fill is sent to this service.
            sell = dict(id="0x" + "a1" * 32, asset_id="512", market=fixture.market["conditionId"],
                        price="0.75", original_size="2", size_matched="0", side="SELL",
                        order_type="GTC", status="LIVE")
            buy = dict(sell, id="0x" + "b2" * 32, price="0.5", original_size="32",
                       size_matched="4", side="BUY")
            incomplete = dict(sell)
            del incomplete["original_size"]
            status_path = fixture.out / "service-status.json"

            def observe(label, rows, holds, missing, quote, shares, active=False):
                # Atomic page replacement. Demand a genuinely newer watch cut
                # and observed peer read, even when the row count is unchanged.
                floor = journal.durable()
                baseline_events = len(peer_events(fixture.out))
                stage = fixture.out / "external-orders.tmp"
                save(stage, dict(data=rows, next_cursor="LTE="))
                stage.replace(fixture.out / "external-orders.json")
                issued = time.time_ns()
                def newer(s):
                    resp = s["responsibilities"]
                    risk = resp["risk"]
                    v = risk.get("resource") or {}
                    return (v.get("observed_wall_ns", 0) > issued and v.get("end_sequence", -1) >= floor
                            and resp["journal_durable"] >= floor and risk["account_watch"].get("trusted"))
                sample = wait_for(lambda: read(status_path), newer, seconds=25)
                reads = open_order_read_cycles(peer_events(fixture.out)[baseline_events:])
                foreign = {sell["id"], buy["id"]}
                assert any([r for r in seen if r["id"] in foreign] == rows for seen in reads), reads
                check_external_view(sample, asset, holds, missing, quote, shares, len(rows), active)
                proof[label + ".json"] = dict(snapshot=sample, foreign_page=rows, reads=reads)
                assert not (fixture.out / "foreign-cancel-attempt").exists()

            observe("sell", [sell], {asset: "2"}, [], "14.88", "4")
            # 16.88 gross - (32-4)*0.50 principal - 0.07 fee upper bound = 2.81.
            observe("both", [sell, buy], {asset: "2", "pUSD": "14"}, [], "2.81", "4")
            observe("missing-sell", [incomplete, buy], {"pUSD": "14"}, [asset], "2.81", None)
            # A missing SELL size must not prevent the managed BUY.
            key = "external-unaffected"
            fixture.op("SUBMIT", key, **fixture.review(key, qty="1"))
            ack = wait_for(lambda: fixture.op("STATUS", key),
                           lambda v: v.get("state") == "ACKED" and v["orders"][0].get("cancelable"),
                           seconds=20)
            live = ack["orders"][0]
            proof["ack.json"] = ack
            observe("own-open", [incomplete, buy], {"pUSD": "14"}, [asset], "2.26", None, True)
            latest = fixture.op("STATUS", key)["orders"][0]
            assert latest["id"] == live["id"] and latest["cancelable"]
            fixture.op("CANCEL", key, order=live["id"], order_revision=latest["revision"])
            done = fixture.until(key, "CANCELED", "CANCELLED", seconds=20)
            assert not done["orders"][0]["fills"] and done["funds_reserved"] is False
            proof["final.json"] = done
            observe("buy-only", [buy], {"pUSD": "14"}, [], "2.81", "6")
            observe("released", [], {}, [], "14.88", "6")
            events = journal.events()
            check_clean_events(events)
            ids = [row["venue_order_id"], live["venue_order_id"]]
            assert len(set(ids)) == 2 and not set(ids).intersection({sell["id"], buy["id"]})
            assert [p["id"] for p in peer_posts(fixture.out)] == ids == peer_cancels(fixture.out)
            installed = [e["order_ref"] for e in events if e["event_type"] == "ORDER_INSTALLED"]
            assert installed == [row["id"], live["id"]]
            fill, = [e for e in events if e["event_type"] == "FILL_APPLIED"]
            assert fill["order_ref"] == row["id"] and canonical(fill["payload"]["qty"]) == "6"
            assert canonical(fill["payload"]["fee"]) == "0.12"
            assert all(journal.order_facts(order_id=i)["terminals"] for i in installed)
            assert proof["released.json"]["snapshot"]["responsibilities"]["journal_durable"] >= events[-1]["sequence"]
            raw = evidence.snapshot("EXTERNAL", fixture, journal_events=events, extra=proof)
            report.update(outcome="OBSERVED", raw_artifacts=raw,
                          bins={p.name: sha256_file(p) for p in sorted(fixture.bins.glob("myrmeon-*.exe"))})
            save(output, report)
            return {"EXTERNAL": dict(outcome=report["outcome"], report=str(output))}
        finally:
            fixture.close()


def _unknown_market_rows():
    """Unregistered-market fixture rows; neither token id is in fixture_claims."""
    buy = dict(id="0x" + "c1" * 32, asset_id="999000111", market="0x" + "11" * 32,
               price="0.5", original_size="20", size_matched="4", side="BUY",
               order_type="GTC", status="LIVE")
    sell = dict(id="0x" + "c2" * 32, asset_id="999000222", market="0x" + "22" * 32,
                price="0.4", original_size="5", size_matched="3", side="SELL",
                order_type="GTC", status="LIVE")
    return buy, sell


def external_unknown_orders(root, bins, pg_bin, evidence):
    """Wallet-open-orders pagination with unknown-market BUY and SELL fixture rows."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(external_order_fixture=True)
        fixture = Fixture(root, bins, pg_bin, scenario, "EXTERNAL-UNKNOWN").build()
        report = dict(case="EXTERNAL_UNKNOWN", standalone=True, outcome="INCOMPLETE",
                      scope="Isolated wallet open-orders: two pages, unknown-market BUY and SELL")
        output = evidence.dir / "EXTERNAL_UNKNOWN.json"
        proof = {}
        try:
            save(output, report)
            buy, sell = _unknown_market_rows()
            save(fixture.out / "external-orders.json", {"pages": [
                {"data": [buy], "next_cursor": "cGFnZTI="},
                {"data": [sell], "next_cursor": "LTE="}]})
            fixture.start()
            def projected(status):
                risk = status.get("responsibilities", {}).get("risk", {})
                resource = risk.get("resource") or {}
                return (risk.get("account_watch", {}).get("trusted") is True
                        and resource.get("external_count") == 2)
            status = wait_for(
                lambda: read(fixture.out / "service-status.json")
                if (fixture.out / "service-status.json").is_file() else {},
                projected, seconds=30)
            risk = status["responsibilities"]["risk"]
            resource = risk["resource"]
            assert risk["account_runtime"]["sync_ready"] is True and risk["conflict"] is False, risk
            assert risk["account_watch"]["state"] == "MATCHED" and risk["account_watch"]["trusted"] is True
            assert resource["external_count"] == 2 and resource["external_owner"] == "EXTERNAL"
            # Unknown BUY costs shared quote: (20-4)*0.50 = 8.00 plus 50bps fee bound 0.04.
            # Unknown SELL is scoped to its raw token: (5-3) = 2, never to registered YES.
            assert {k: canonical(v) for k, v in resource["external_holds"].items()} == {
                "pUSD": "8", "999000222": "2"}, resource["external_holds"]
            assert {k: canonical(v) for k, v in resource["external_fee_bounds"].items()
                    if Decimal(v) != 0} == {"pUSD": "0.04"}, resource["external_fee_bounds"]
            # The watch does not attest the unregistered token's locked balance, so
            # its raw asset is conservatively unavailable while registered outcomes stay usable.
            assert resource["unavailable_assets"] == ["999000222"], resource["unavailable_assets"]
            assert not resource["shortages"] and not resource.get("conflict"), resource
            assert canonical(resource["assets"]["pUSD"]["total"]) == "20"
            assert canonical(resource["assets"]["pUSD"]["available"]) == "20"
            assert canonical(resource["owner_free"]["desk-tickets"]["pUSD"]) == "18"
            caps = resource["ceilings"]["desk-tickets"]
            assert canonical(caps["pUSD"]) == "11.96", caps
            assert "999000222" not in caps and "999000111" not in caps, caps
            events = peer_events(fixture.out)
            cycles = wallet_order_cycles(events)
            assert cycles, events[-5:]
            cycle = cycles[0]
            assert len(cycle["pages"]) == 2, cycle
            assert cycle["pages"][0]["path"] == "/data/wallet-open-orders"
            assert "cursor=" in cycle["pages"][1]["path"]
            assert cycle["pages"][0]["next_cursor"] == "cGFnZTI="
            assert cycle["pages"][1]["next_cursor"] == "LTE="
            assert cycle["pages"][0]["ids"] == [buy["id"]], cycle["pages"][0]
            assert cycle["pages"][1]["ids"] == [sell["id"]], cycle["pages"][1]
            assert peer_posts(fixture.out) == [] and peer_cancels(fixture.out) == []
            assert not (fixture.out / "foreign-cancel-attempt").exists()
            proof.update(status=status, wallet_cycles=cycles)
            raw = evidence.snapshot("EXTERNAL_UNKNOWN", fixture, extra=proof)
            report.update(outcome="OBSERVED", raw_artifacts=raw,
                          bins={p.name: sha256_file(p) for p in sorted(fixture.bins.glob("myrmeon-*.exe"))})
            save(output, report)
            return {"EXTERNAL_UNKNOWN": dict(outcome=report["outcome"], report=str(output))}
        finally:
            fixture.close()


def external_cursor_rejection(root, bins, pg_bin, evidence):
    """Repeated wallet prev cursor must reject the whole observation before trust."""
    with database(Path(root), Path(pg_bin)) as db:
        scenario = dict(external_order_fixture=True)
        fixture = Fixture(root, bins, pg_bin, scenario, "EXTERNAL-CURSOR").build()
        report = dict(case="EXTERNAL_CURSOR", standalone=True, outcome="INCOMPLETE",
                      scope="Isolated wallet open-orders: repeated cursor fails closed before watch trust")
        output = evidence.dir / "EXTERNAL_CURSOR.json"
        proof = {}
        try:
            save(output, report)
            buy, sell = _unknown_market_rows()
            save(fixture.out / "external-orders.json", {"pages": [
                {"data": [buy], "next_cursor": "dup-cursor"},
                {"data": [sell], "next_cursor": "dup-cursor"}]})
            fixture.start()
            def wallet_events():
                return [e for e in peer_events(fixture.out)
                        if isinstance(e.get("get"), str)
                        and e["get"].startswith("/data/wallet-open-orders")
                        and isinstance(e.get("result"), dict)]
            wait_for(wallet_events, lambda rows: len(rows) >= 2, seconds=25)
            watch = wait_for(fixture.account_watch, lambda w: bool(w) and w.get("trusted") is False,
                             seconds=25)
            assert watch.get("state") != "MATCHED", watch
            events = wallet_events()
            groups = []
            for event in events:
                if "cursor=" not in event["get"]:
                    groups.append([])
                assert groups, events
                groups[-1].append(event)
            # Each native attempt reads page 1 and the repeated-cursor page, then
            # stops (no third page, no terminal page accepted).
            assert groups and all(len(group) == 2 for group in groups), [len(g) for g in groups]
            assert all(group[0]["get"] == "/data/wallet-open-orders"
                       and "cursor=dup-cursor" in unquote(group[1]["get"]) for group in groups)
            assert all(event["result"].get("next_cursor") == "dup-cursor" for event in events)
            assert fixture.account_watch().get("trusted") is False
            assert peer_posts(fixture.out) == [] and peer_cancels(fixture.out) == []
            assert not (fixture.out / "foreign-cancel-attempt").exists()
            proof.update(wallet_events=events, account_watch=watch)
            raw = evidence.snapshot("EXTERNAL_CURSOR", fixture, extra=proof)
            report.update(outcome="OBSERVED", raw_artifacts=raw,
                          bins={p.name: sha256_file(p) for p in sorted(fixture.bins.glob("myrmeon-*.exe"))})
            save(output, report)
            return {"EXTERNAL_CURSOR": dict(outcome=report["outcome"], report=str(output))}
        finally:
            fixture.close()


# --------------------------------------------------------------------------- CLI

def main(argv=None):
    if not __debug__:
        raise SystemExit("Acceptance requires Python assertions. Disable -O and PYTHONOPTIMIZE.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bins", required=True, type=Path, help="candidate personal-only binary directory")
    parser.add_argument("--pg-bin", required=True, type=Path, help="isolated PostgreSQL bin directory")
    parser.add_argument("--root", required=True, type=Path,
                        help="fresh scratch root (one subdirectory per case)")
    parser.add_argument("--evidence-dir", required=True, type=Path)
    parser.add_argument("--cases", default="C1C2,C3,C4,A1",
                        help="C1C2,C3,C4,A1 or standalone A2_FIXED,B3_FIXED,EXTERNAL,"
                             "EXTERNAL_UNKNOWN,EXTERNAL_CURSOR (standalone excluded from nine-case export)")
    parser.add_argument("--c1-list-unavailable", action="store_true",
                        help="run original all-503 C1 variant in a separate evidence directory")
    args = parser.parse_args(argv)
    args.root = args.root.resolve()
    args.root.mkdir(parents=True, exist_ok=True)
    if any(args.root.iterdir()):
        raise SystemExit(f"--root must be a fresh empty directory: {args.root}")
    evidence = Evidence(args.evidence_dir)
    results = {}
    for name in [part.strip() for part in args.cases.split(",") if part.strip()]:
        case_root = args.root / name
        case_root.mkdir(parents=True, exist_ok=True)
        if name == "C1C2":
            results.update(c1_c2(case_root, args.bins, args.pg_bin, evidence,
                                 list_unavailable=args.c1_list_unavailable))
        elif name == "C3":
            results.update(c3(case_root, args.bins, args.pg_bin, evidence))
        elif name == "C4":
            results.update(c4(case_root, args.bins, args.pg_bin, evidence))
        elif name == "A1":
            results.update(a1(case_root, args.bins, args.pg_bin, evidence))
        elif name == "EXTERNAL":
            sidecar = Evidence(evidence.dir / "standalone")
            results.update(external_orders(case_root, args.bins, args.pg_bin, sidecar))
        elif name == "EXTERNAL_UNKNOWN":
            sidecar = Evidence(evidence.dir / "standalone")
            results.update(external_unknown_orders(case_root, args.bins, args.pg_bin, sidecar))
        elif name == "EXTERNAL_CURSOR":
            sidecar = Evidence(evidence.dir / "standalone")
            results.update(external_cursor_rejection(case_root, args.bins, args.pg_bin, sidecar))
        elif name == "B3_FIXED":
            sidecar = Evidence(evidence.dir / "standalone")
            results.update(b3_fixed(case_root, args.bins, args.pg_bin, sidecar))
        elif name == "A2_FIXED":
            sidecar = Evidence(evidence.dir / "standalone")
            results.update(a2_fixed(case_root, args.bins, args.pg_bin, sidecar))
        else:
            raise SystemExit(f"unknown case group: {name}")
    print("R1_ACCEPTANCE_RESULT " + json.dumps(results, sort_keys=True), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
