"""One disposable Spot desk. Restore a witnessed transfer only after the old PG exits."""
from contextlib import closing, contextmanager, ExitStack
from decimal import Decimal
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import time
import uuid

from check_owner_reuse import witness
from check_supervised_execution import EXE, cli, database, fixture_endpoint, read, stop_test_supervisor, write_feed
from check_supervised_retirement import wait_for
from spot_archive_custody import canonical, digest, IDENTITY


def put(path, data):
    with path.open("xb") as f:
        f.write(canonical(data).encode())


def verify_sale(rows, executions):
    """Tie the independent admission and the ambiguous response to one economic fill."""
    assert len(rows) == 27
    assert [e["stream_epoch"] for e in rows] == [1] * 14 + [2] * 12 + [3]
    assert [e["type"] for e in rows[16:]] == [
        "PERSONAL_REQUEST_CHANGED", "PERSONAL_REQUEST_CHANGED", "ORDER_INSTALLED",
        "TRANSPORT_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED",
        "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL", "STOP_EFFECTIVE", "RECOVERY_OBSERVED"]
    queued, accepted, order, writer, sent, lost, ack, fill, end, _, observed = [e["payload"] for e in rows[16:]]
    assert queued["request"] == "WAITING" and accepted["request"] == "ADMITTED"
    assert queued["terms"] == accepted["terms"] and queued["terms_sha256"] == accepted["terms_sha256"]
    assert order["request_id"] == "new-desk-reduction" and accepted["approved"]["strategy_instance"] == "desk-tickets"
    assert writer["kind"] == "WRITER_STARTED" and sent["kind"] == "HANDED_OFF"
    assert lost["state"] == "UNKNOWN" and ack["state"] == "ACKED"
    (_, buy), (sale, trade) = executions
    assert accepted["approved"]["client_order_id"] == order["client_order_id"] == sale["clientOrderId"] == fill["client_order_id"]
    assert sale["side"] == order["side"] == "SELL" and end["state"] == "FILLED"
    assert end["filled_qty"] == fill["qty"] == order["qty"] == trade["qty"] == "0.04"
    assert fill["price"] == order["price"] == trade["price"] == "99"
    assert fill["native_trade_id"] == str(trade["id"])
    assert observed["witness"]["account"] == fill["report"]["account"] and not observed["differences"]
    cash = Decimal(10000) - Decimal(buy["qty"]) * Decimal(buy["price"]) - Decimal(buy["commission"])
    cash += Decimal(trade["qty"]) * Decimal(trade["price"]) - Decimal(trade["commission"])
    balances = observed["witness"]["balances"]
    assert len(balances) == 2 and all(b["locked"] == "0" for b in balances)
    assert {b["asset"]: Decimal(b["free"]) for b in balances} == {"BTC": Decimal("0.06"), "USDT": cash}


class JournalReplacement:
    def __init__(self, observer):
        self.observer = observer
        self.output = observer.output
        self.executions = []
        self.starts = []

    @contextmanager
    def original(self, root, pg_bin):
        self.root = root
        self.pg_bin = pg_bin
        self.endpoint = fixture_endpoint()
        with ExitStack() as original:
            self.end_original = original.close
            yield original.enter_context(database(root, pg_bin, endpoint=self.endpoint))

    def bind(self, out, peer, stream, svc, control):
        assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
        assert peer.address.startswith("127.0.0.1:") and not peer.orders and not peer.submitted
        self.out, self.peer, self.stream, self.svc, self.control = out, peer, stream, svc, control
        self.writers = {read(out / "service-status.json")["writer_instance_id"]}
        self.pg = read(self.root / "test.json")["pg"]
        assert self.pg == svc["recovery"]["pg"] == read(out / "journal.json")["pg"]
        assert self.pg["host"] == "127.0.0.1" and self.pg["database"] == "interval_test"
        assert not getattr(peer, "execution_observer", None)

        def record(order, trade):
            # The synthetic venue calls this before updating either query index.
            self.executions.append(json.loads(canonical([order, trade])))
        peer.execution_observer = record

    def verify_peer(self, count):
        with self.peer.lock:
            assert len(self.executions) == len(self.peer.orders) == len(self.peer.submitted) == count
            for order, trade in self.executions:
                assert self.peer.orders[order["clientOrderId"]] == (order, [trade])
            writes = [r["method"] for r in self.peer.tape if r["method"] in {"POST", "PUT", "DELETE"}]
            assert writes == ["POST"] * count
        original, trade = self.executions[0]
        evidence = self.observer.capture["peer"]
        assert original["orderId"] == evidence["order_id"] and original["status"] == evidence["status"]
        assert {k: trade[k] for k in evidence["trade"]} == evidence["trade"]

    def capture(self, db, rows):
        self.verify_peer(1)
        assert rows[:-1] == self.observer.capture["events"] and len(rows) == 14
        stop = rows[-1]
        assert stop["type"] == "STOP_EFFECTIVE" and stop["financial_revision"] == 11
        with closing(db.cursor()) as cursor:
            cursor.execute("SELECT stream_id,epoch,durable_prefix,durable_digest "
                           "FROM myrmeon_journal.journal_streams WHERE stream_id=%s", (self.stream,))
            head, = cursor.fetchall()
            cursor.execute("SELECT system_identifier FROM pg_control_system()")
            self.original_id, = cursor.fetchone()
        assert list(head) == [self.stream, 1, 14, stop["event_id"]]
        self.anchor = dict(head=list(head), stop=stop, original=self.observer.seal_pin,
                           venue=digest(self.executions), account=self.svc["domain"]["account"])
        self.anchor_pin = digest(self.anchor)
        put(self.output / "stop.json", self.anchor)
        print("TRANSFER_STOP", self.anchor_pin, "durable 14, one execution before index publication", flush=True)

    def load(self, raw, anchor):
        if sha256(raw).hexdigest() != self.observer.seal_pin or digest(anchor) != self.anchor_pin:
            raise ValueError("TRANSFER_ORIGINAL_REQUIRED")
        doc = json.loads(raw)
        assert doc["account"] == anchor["account"] and anchor["original"] == self.observer.seal_pin
        assert anchor["venue"] == digest(self.executions)
        rows = doc["events"] + [anchor["stop"]]
        assert [self.stream, 1, len(rows), rows[-1]["event_id"]] == anchor["head"]
        for n, event in enumerate(rows, 1):
            assert event["sequence"] == n and event["stream_epoch"] == 1
            assert event["domain_id"] == self.svc["domain"]["risk_domain"]
            assert event["logical_run"] == self.svc["logical_run"]
            assert event["payload_digest"] == digest(event["payload"])
            assert event["event_id"] == digest({key: event[key] for key in IDENTITY})
        return rows

    def restore(self):
        self.end_original()
        assert not (self.root / "cluster/postmaster.pid").exists()
        self.verify_peer(1)
        raw = (self.output / "economic.json").read_bytes()
        anchor = read(self.output / "stop.json")
        self.rows = self.load(raw, anchor)
        for altered, boundary in ((canonical(dict(json.loads(raw), events=self.rows[:12])).encode(), anchor),
                                  (raw, dict(anchor, stop=self.rows[11]))):
            try:
                self.load(altered, boundary)
            except ValueError as e:
                assert str(e) == "TRANSFER_ORIGINAL_REQUIRED"
            else:
                raise AssertionError("unwitnessed replacement accepted")
        self.observer.check_owner()
        checked = self.observer.run(raw, MYRMEON_TEST_TRANSFER_DIGEST=self.observer.seal_pin)
        assert checked.startswith("TRANSFER_VERIFIED "), checked
        self.checked = checked
        print("PASS old PostgreSQL stopped, earlier grant prefix and wrong STOP refused", checked, flush=True)
        root = self.root.parent / "empty-transfer-target"
        root.mkdir()
        db = self.observer.feeds.enter_context(database(root, self.pg_bin, endpoint=self.endpoint))
        target = read(root / "test.json")["pg"]
        assert target["host"] == "127.0.0.1" and target["database"] == "interval_test" and target == self.pg
        ddl = Path(__file__).resolve().parents[1] / "release/sql/001-journal.sql"
        with closing(db.cursor()) as c:
            c.execute("SELECT system_identifier FROM pg_control_system()")
            self.restored_id, = c.fetchone()
            assert self.original_id != self.restored_id
            c.execute("SELECT to_regnamespace('myrmeon_journal') IS NULL")
            assert c.fetchone()[0] is True
            c.execute(ddl.read_text(encoding="utf-8-sig"))
            db.autocommit = False
            try:
                for row in self.rows:
                    c.execute("INSERT INTO myrmeon_journal.journal_events "
                              "(stream_id,epoch,sequence,event_id,event_type,payload,logical_run,"
                              "auth_generation,financial_revision) VALUES (%s,%s,%s,%s,%s,%s::jsonb,%s,%s,%s)",
                              (self.stream, row["stream_epoch"], row["sequence"], row["event_id"], row["type"],
                               canonical(row), row["logical_run"], row["auth_generation"], row["financial_revision"]))
                c.execute("INSERT INTO myrmeon_journal.journal_streams "
                          "(stream_id,epoch,durable_prefix,durable_digest) VALUES (%s,%s,%s,%s)", tuple(anchor["head"]))
                c.execute("SELECT payload FROM myrmeon_journal.journal_events ORDER BY sequence")
                assert [r[0] for r in c.fetchall()] == self.rows
                db.commit()
            except Exception:
                db.rollback()
                raise
            finally:
                db.autocommit = True
        assert read(self.out / "service.json") == self.svc
        assert read(self.out / "journal.json")["pg"] == target
        print("PASS empty cluster admitted 13 witnessed events plus durable STOP atomically", flush=True)
        return db

    def state(self):
        return self.control("--config", str(self.out / "control.json"), "--action", "status")

    def stopped(self, report):
        view = self.state()
        epoch = 2 + len(self.starts)
        assert view["restore_epoch"] == epoch and view["mode"] == "LIVE_CONTROLLED"
        assert report["components"]["service"]["pid"] == view["pid"]
        assert "worker" not in report["components"]
        assert view["stopped"] and view["gateway_stopped"] and view["economic_restore_complete"]
        assert view["gateway_attempted"] == view["gateway_sent"] == 0
        assert view["fills"] == epoch - 1
        assert view["restore_durable_prefix"] == (14 if epoch == 2 else len(self.final))
        assert view["writer_instance_id"] not in self.writers
        self.writers.add(view["writer_instance_id"])
        self.verify_peer(epoch - 1)
        record = {k: view[k] for k in ("restore_epoch", "restore_durable_prefix", "writer_instance_id",
                                       "stopped", "gateway_stopped", "gateway_attempted", "gateway_sent", "fills")}
        self.starts.append(record)
        put(self.output / f"stopped-{epoch}.json", record)
        print("PASS stopped replacement", record, flush=True)

    def sell_and_restart(self, child, bins, runtime, call, journal, grant, transfer, revoked):
        before = journal()
        assert before[:14] == self.rows and len(before) == 16
        state = self.state()
        assert state["gateway_attempted"] == state["gateway_sent"] == 0
        assert not state["stopped"] and not state["gateway_stopped"]
        assert len(self.starts) == 1
        self.verify_peer(1)

        def review(key, qty):
            intent = dict(kind="SINGLE_EXECUTION", execution_id=key, fee_upper_bps=self.svc["fee_bps"],
                          execution=dict(base="BTC", quote="USDT"), max_order="12",
                          order=dict(side="SELL", order_type="LIMIT", time_in_force="IOC", quantity=qty, price="99"))
            terms = runtime.personal_terms(intent, self.svc["domain"], time.time_ns() + 45_000_000_000,
                                           state["auth_generation"])
            result = wait_for(lambda: runtime.personal_control(self.out, "PREVIEW", key, terms=terms),
                              lambda r: r["allowed"] or r["reason"] == "INSUFFICIENT_INVENTORY")
            print("REVIEW", key, qty, result["allowed"], result.get("reason"), flush=True)
            return terms, result

        with patch_binary(bins):
            _, denied = review("cannot-use-b", "0.05")
            assert not denied["allowed"] and denied["reason"] == "INSUFFICIENT_INVENTORY"
            assert journal() == before
            self.verify_peer(1)
            key = "new-desk-reduction"
            terms, approved = review(key, "0.04")
            assert approved["allowed"] and approved["review_sha256"] == runtime._desk_digest(terms)
            runtime.personal_control(self.out, "SUBMIT", key, terms=terms, review_sha256=approved["review_sha256"])
            result = wait_for(lambda: runtime.personal_control(self.out, "STATUS", key),
                              lambda v: v["state"] in {"FILLED", "REJECTED", "PROVEN_NOT_SENT"})
            assert result["state"] == "FILLED" and not result["funds_reserved"], result["state"]
            order, = result["orders"]
            assert order["filled"] == "0.04"
        self.verify_peer(2)
        sale, trade = self.executions[1]
        assert sale["side"] == "SELL" and sale["orderId"] == 9002 and trade["id"] == 22
        assert Decimal(trade["qty"]) == Decimal("0.04") and trade["commission"] == "0.00000001"
        assert self.peer.balances()[:2] == (Decimal("0.06"), Decimal("9993.85999998"))
        done = wait_for(journal, lambda rows: sum(r["type"] == "ORDER_TERMINAL" for r in rows) == 2)
        assert done[:16] == before
        fill, = [r for r in done[16:] if r["type"] == "FILL_APPLIED"]
        assert fill["strategy_instance"] == "desk-tickets"
        report = fill["payload"]["report"]
        assert report["venue_order_id"] == str(sale["orderId"]) and report["native_trade_id"] == str(trade["id"])
        assert report["account"] == self.anchor["account"] and report["instrument"] == sale["symbol"]
        settlement = fill["payload"]["settlement"]
        assert settlement["cost_basis"] == "4.04" and settlement["realized_entry_fee"] == "0.00000001"
        assert settlement["fee"] == "0.00000001" and settlement["realized_pnl"] == "-0.08000001"
        print("PASS fresh desk sale confirmed once after reply loss", settlement, flush=True)
        ack = self.control("--config", str(self.out / "control.json"), "--action", "stop",
                           "--command-id", uuid.uuid4().hex, "--reason", "transfer-restart-check")
        assert ack["durable_ack"]
        stop_test_supervisor(child)
        self.final = journal()
        assert self.final[:len(done)] == done and self.final[-1]["type"] == "STOP_EFFECTIVE"
        self.restart_stopped(bins, call, journal, grant, transfer, revoked, settlement)

    def restart_stopped(self, bins, call, journal, grant, transfer, revoked, settlement):
        folder = self.out / "pre-sale"
        folder.mkdir()
        for name in ("peer-account.json", "peer-trades.jsonl"):
            (self.out / name).rename(folder / name)
        witness(self.out, self.svc, self.peer)
        assert read(self.out / "service.json") == self.svc
        write_feed(self.out, "SPOT", None, 250, lead=8, tail=240)
        self.observer.depth(self.out)
        with (self.out / "supervisor.log").open("ab") as log:
            proc = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", self.out / "supervisor.json"],
                                    cwd=self.out, stdout=log, stderr=log)
        try:
            report = wait_for(lambda: read(self.out / "supervisor-report.json"),
                              lambda r: r["pid"] == proc.pid and r["state"] == "READY", seconds=35)
            self.stopped(report)
            view = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))
            assert view["inventory"]["free_by_strategy"] == {"A": "0", "B": "0.06", "desk-tickets": "0"}
            assert view["capital"]["grant"] == dict(grant, revoked=True) and not view["workers"]
            assert not view["capital"]["contracts"]
            commands = [self.rows[n]["payload"]["command"] for n in (11, 12)]
            replies = call(dict(action="STATUS", grant_id=grant["grant_id"], grant_generation=1,
                                desktop_commands=commands))
            rows = journal()
            put(self.output / "post-sale.json", dict(events=rows, executions=self.executions,
                inventory=view["inventory"], receipts=replies["receipts"], original=[transfer, revoked]))
            assert replies["status"] == "OK" and not replies["workers"] and not replies["current_contracts"]
            assert replies["receipts"] == [transfer, revoked]
            verify_sale(rows, self.executions)
            assert rows[:len(self.final)] == self.final
            assert all(r["type"] == "RECOVERY_OBSERVED" for r in rows[len(self.final):])
            assert sum(e["type"] == "FILL_APPLIED" for e in rows) == 2
            self.verify_peer(2)
            put(self.output / "replacement.json", dict(initial=self.observer.seal_pin, stopped=self.anchor_pin,
                clusters=[self.original_id, self.restored_id],
                observer=self.checked, starts=self.starts, inventory=view["inventory"], settlement=settlement,
                writes=2, recovery_writes=0, original_order=9001, new_order=9002, events=len(rows),
                head=rows[-1]["event_id"], grant_revoked=True, history=digest(rows)))
            print("PASS two restores, one independent new sale, B retained 0.06, old grant revoked", flush=True)
        finally:
            stop_test_supervisor(proc)


def patch_binary(bins):
    from unittest.mock import patch
    return patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE))
