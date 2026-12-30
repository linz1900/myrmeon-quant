"""Interrupt an isolated Spot fill before delivery and again during signed recovery."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import os
from pathlib import Path
import subprocess
from threading import Event
from urllib.parse import parse_qs, urlsplit

from check_desk_mixed_grants import MixedPeer, manual_events
from check_owner_cancel_recovery import wait
from check_supervised_execution import EXE, read, stop_test_supervisor, write_feed


class _Dropped(Exception):
    """The test owner has exited. Never deliver this HTTP response."""


class SettlementPeer(MixedPeer):
    cut_ordinal = 1

    def __init__(self, product, credentials, directory, **kwargs):
        if product != "SPOT" or not all(credentials[k].startswith("fixture-") for k in ("api_key", "hmac_secret")):
            raise ValueError("Synthetic Spot only")
        self.writes = []
        self.filled = Event()
        self.history_read = Event()
        self.history_target = None
        self.release_post = Event()
        self.release_history = Event()
        super().__init__(product, credentials, directory, **kwargs)

    def handle(self, handler):
        method = handler.command
        if method != "GET":
            with self.lock:
                self.writes.append(method)
        send = handler.send_response

        def intercept(status, *args):
            # NativePeer has already authenticated, executed and logged the request
            # under its lock. No HTTP bytes have been queued yet.
            with self.lock:
                if len(self.orders) >= self.cut_ordinal and not self.release_post.is_set():
                    gate = self.release_post
                    if method == "POST" and status == 200:
                        self.filled.set()
                elif (self.release_post.is_set() and method == "GET" and handler.path.startswith("/api/v3/myTrades?")
                      and self.history_target is not None and not self.release_history.is_set()):
                    gate = self.release_history
                    client, trade = self.history_target
                    target = parse_qs(urlsplit(handler.path).query).get("orderId")
                    if (status == 200 and target == [str(trade["orderId"])]
                            and self.orders[client][1] == [trade]):
                        self.history_read.set()
                else:
                    gate = None
            if gate is None:
                return send(status, *args)
            # Also hide the fill from concurrent monitors until the first cut.
            gate.wait()
            handler.close_connection = True
            raise _Dropped

        handler.send_response = intercept
        try:
            super().handle(handler)
        except _Dropped:
            pass

    def close(self):
        self.release_post.set()
        self.release_history.set()
        super().close()

    def receipt(self):
        with self.lock:
            assert self.writes == ["POST"]
            assert all(e["authenticated"] and e["tls"] and e["response_status"] == 200 for e in self.tape)
            post, = [e for e in self.tape if e["method"] != "GET"]
            client = post["params"]["newClientOrderId"]
            assert self.submitted == set(self.orders) == {client}
            native, (trade,) = self.orders[client]
            assert native["status"] == "FILLED" and native["timeInForce"] == "IOC"
            assert native["clientOrderId"] == client and native["orderId"] == trade["orderId"]
            assert native["executedQty"] == trade["qty"] == "0.1" and trade["price"] == "101"
            assert trade["commission"] == "0.00000001" and trade["commissionAsset"] == "USDT"
            assert trade["isBuyer"] and trade["symbol"] == "BTCUSDT"
            assert self.balances()[:2] == (Decimal("0.1"), Decimal("9989.89999999"))
            return dict(native), dict(trade)


class OverlapPeer(SettlementPeer):
    """Hold the second Worker response after the manual order and first IOC."""
    cut_ordinal = 3

    def route(self, method, path, params):
        status, response = super().route(method, path, params)
        if method == "GET" and path in {"/api/v3/order", "/api/v3/openOrders"}:
            # Query responses identify standalone orders and their last update.
            for row in response if isinstance(response, list) else [response]:
                if row.get("status") == "NEW":
                    row.update(orderListId=-1, updateTime=row.pop("transactTime"))
        return status, response


def check_recovered(events, active, domain, native, trade):
    _, terminal = manual_events(events, active, manual_fill=True)
    fill, = [e for e in events if e["type"] == "FILL_APPLIED"]
    assert fill["stream_epoch"] == terminal["stream_epoch"] == 2
    assert terminal["payload"]["filled_qty"] == trade["qty"]
    report = fill["payload"]["report"]
    assert report["venue_order_id"] == str(native["orderId"])
    assert report["account"] == domain["account"] and report["venue"] == domain["venue"]
    assert report["instrument"] == trade["symbol"] and report["provenance"] == "recovery-observed"
    observed, = [e for e in events if e["type"] == "RECOVERY_OBSERVED" and "native_trade_id" in e["payload"]]
    assert observed["order_ref"] == active["id"] and observed["stream_epoch"] == 2
    fact = observed["payload"]
    assert fact["native_trade_id"] == str(trade["id"])
    assert fact["qty"] == trade["qty"] and fact["price"] == trade["price"]
    assert fact["occurrence_ns"] == report["time"]["ticks_ns"] == trade["time"] * 1_000_000


def check_reads(rows, native, trade, stage):
    assert rows and all(e["method"] == "GET" for e in rows)

    def reads(name):
        return [e for e in rows if e["raw_request_line"].startswith("GET /api/v3/" + name + "?")]

    points, pages = reads("order"), reads("myTrades")
    if stage != "replay":
        assert points and pages
        assert all(e["params"]["origClientOrderId"] == native["clientOrderId"] and e["response"] == native
                   for e in points)
        assert all(e["params"]["orderId"] == str(native["orderId"]) and e["response"] == [trade]
                   for e in pages)
    else:
        assert not points and not pages
    if stage != "interrupted":
        assert reads("account") and reads("openOrders")
    print("READS", stage, "order", len(points), "myTrades", len(pages), "writes 0", flush=True)


def closed_journal(db, stream):
    """After process exit, bind the committed domain rows to the per-epoch watermarks."""
    def query(sql, args=()):
        with closing(db.cursor()) as cursor:
            cursor.execute(sql, args)
            return cursor.fetchall()

    wait(lambda: query("""SELECT pid FROM pg_stat_activity WHERE datname=current_database()
                          AND pid <> pg_backend_pid() AND backend_type='client backend'"""),
         lambda rows: not rows, "closed private Journal connections")
    # The ordinary schema lacks the optional prefix chain columns.
    rows = query("""SELECT epoch, sequence, event_id, event_type, payload, to_jsonb(e)->>'prefix_digest'
                    FROM myrmeon_journal.journal_events e WHERE stream_id=%s ORDER BY epoch, sequence""", (stream,))
    marks = query("""SELECT epoch, durable_prefix, durable_digest, to_jsonb(s)->>'prefix_digest'
                     FROM myrmeon_journal.journal_streams s WHERE stream_id=%s ORDER BY epoch""", (stream,))
    for i, (epoch, seq, key, kind, event, _) in enumerate(rows, 1):
        assert seq == i and (epoch, seq, key, kind) == (
            event["stream_epoch"], event["sequence"], event["event_id"], event["type"])
    for epoch, end, digest, chain in marks:
        assert end == sum(row[0] <= epoch for row in rows) and end > 0
        assert digest == rows[end - 1][2] and chain == rows[end - 1][5]
    assert marks[-1][1] == len(rows)
    print("WATERMARKS", [(m[0], m[1]) for m in marks], flush=True)
    return [row[4] for row in rows], marks


def interrupt_fill(out, peer, db, svc, proc, bins, control, submit, inspect, verify_capital):
    if not __debug__:
        raise RuntimeError("Settlement verification requires assertions")
    assert isinstance(peer, SettlementPeer) and svc["mode"] == "LIVE_CONTROLLED"
    assert svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK" and svc["venue"]["addr"] == peer.address
    assert Path(os.environ["LOCALAPPDATA"]) == Path(os.environ["XDG_DATA_HOME"]) == out / "isolated"
    pg = svc["recovery"]["pg"]
    assert (pg["host"], pg["user"], pg["database"]) == ("127.0.0.1", "fixture", "interval_test")
    stream = "domain:" + svc["domain"]["domain_id"]
    ready = out / "service-ready.json"
    first = read(ready)
    assert first["restore_epoch"] == 1
    writers = {first["writer_instance_id"]}

    def query(sql, args=()):
        with closing(db.cursor()) as cursor:
            cursor.execute(sql, args)
            return cursor.fetchall()

    def history():
        rows = query("""SELECT epoch, sequence, event_type, payload FROM myrmeon_journal.journal_events
                        WHERE stream_id=%s ORDER BY epoch, sequence""", (stream,))
        for index, (epoch, seq, kind, event) in enumerate(rows, 1):
            assert seq == index and (epoch, seq, kind) == (event["stream_epoch"], event["sequence"], event["type"])
        return [row[-1] for row in rows]

    def closed_history():
        rows, marks = closed_journal(db, stream)
        verify_capital(rows)
        assert peer.receipt() == (native, trade)
        print("PG", len(rows), [e["payload"]["kind"] if e["type"] == "TRANSPORT_INSTALLED"
                               else e["type"] for e in rows], flush=True)
        return rows, marks

    def writer_started(rows):
        return any(e["type"] == "TRANSPORT_INSTALLED" and e["payload"]["kind"] == "WRITER_STARTED" for e in rows)

    with ThreadPoolExecutor(max_workers=1) as pool:
        job = pool.submit(submit)
        try:
            if not peer.filled.wait(12):
                raise AssertionError(("missing signed IOC receipt", job.result().get("status")))
            native, trade = peer.receipt()
            peer.history_target = (native["clientOrderId"], trade)
            wait(history, writer_started, "durable writer start", 6)
            assert proc.poll() is None
            stop_test_supervisor(proc)
        finally:
            peer.release_post.set()
        try:
            job.result(timeout=12)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            print("Submit client interrupted", flush=True)

    prefix, marks = closed_history()
    assert marks[-1][0] == 1
    installed, = [e for e in prefix if e["type"] == "ORDER_INSTALLED"]
    assert installed["payload"]["client_order_id"] == native["clientOrderId"]
    starts = [e for e in prefix if e["type"] == "TRANSPORT_INSTALLED" and e["payload"]["kind"] == "WRITER_STARTED"]
    start_event, = starts
    assert start_event["order_ref"] == installed["order_ref"] and all(e["stream_epoch"] == 1 for e in prefix)
    assert all(e["sequence"] < installed["sequence"] for e in prefix if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED")
    assert not any(e["type"] in {"ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL"} for e in prefix)
    print("CUT signed POST filled before response, no durable fill", flush=True)

    # The interrupted collector has not installed a new durable epoch.
    for stage in ("interrupted", "settle", "replay"):
        epoch = 3 if stage == "replay" else 2
        assert all(not Path(svc["recovery"][key]).exists() for key in ("venue_tape", "account_witness"))
        start = len(peer.tape)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, stdout=log, stderr=log)
        try:
            if stage == "interrupted":
                assert peer.history_read.wait(25), [e["raw_request_line"].split("?")[0] for e in peer.tape[start:]]
                assert child.poll() is None
            else:
                def current():
                    assert child.poll() is None
                    return read(ready) if ready.exists() else {}

                boot = wait(current, lambda r: r.get("restore_epoch") == epoch, "fresh Service epoch", 35)
                assert boot["writer_instance_id"] and boot["writer_instance_id"] not in writers
                writers.add(boot["writer_instance_id"])
                diag = read(out / "service-status.recovery.json")
                proof = diag["liability_recovery"]
                print("RESTORE", epoch, boot["restore_reason"], diag["account_authority"], proof["issues"], flush=True)
                assert diag["current_epoch"] == epoch and boot["stopped"] and not proof["issues"]
                assert proof["terminal_count"] == int(stage == "settle")
                assert proof["open_count"] == proof["unknown_count"] == 0
                assert diag["durable_prefix"] == boot["durable_prefix"] == len(prefix)
                assert proof["native_collector_ran"] and proof["complete"] and diag["liability_recovered"]
                assert diag["account_authority"] == "NATIVE_READ_ONLY" and diag["external_order_count"] == 0
                assert proof["expected_order_ids"] == ([native["clientOrderId"]] if stage == "settle" else [])
                boot = wait(current, lambda r: r["economic_restore_complete"], "durable restore", 16)
                assert boot["reconciled_in_memory"] and boot["stopped"]
                status = control("--config", str(out / "control.json"), "--action", "status")
                assert status["stopped"] and status["send_control"] == "AWAITING_SEND_GRANT"
                assert status["economic_restore_complete"] and not status["responsibilities"]["reserved"]
                assert status["writer_instance_id"] == boot["writer_instance_id"] and not status["unresolved_settlement"]
                assert status["responsibilities"]["economic_sequence"] == status["responsibilities"]["journal_durable"]
                active = inspect()
        finally:
            stop_test_supervisor(child)
            peer.release_history.set()

        closed, current_marks = closed_history()
        if stage == "interrupted":
            assert current_marks == marks
        else:
            assert current_marks[:-1] == marks and current_marks[-1][0] == epoch
        marks = current_marks
        assert closed[:len(prefix)] == prefix and all(e["stream_epoch"] == epoch for e in closed[len(prefix):])
        check_reads(peer.tape[start:], native, trade, stage)
        if stage == "interrupted":
            assert closed == prefix
            print("CUT signed history read held before delivery, prefix unchanged", flush=True)
        else:
            additions = [e["type"] for e in closed[len(prefix):]]
            if stage == "settle":
                assert additions == ["FILL_APPLIED", "ORDER_TERMINAL", "RECOVERY_OBSERVED", "RECOVERY_OBSERVED"]
            else:
                assert additions == ["RECOVERY_OBSERVED"]
            check_recovered(closed, active, svc["domain"], native, trade)
            print("PASS epoch", epoch, "stopped, AWAITING_SEND_GRANT, IOC trade", trade["id"],
                  "manual 0.1 BTC / 8789.89999999 USDT, fee 0.00000001,"
                  " A 800 B 400 unchanged, no further writes", flush=True)
        prefix = closed
