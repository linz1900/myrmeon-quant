"""Interrupt the Trading Service's own strategy writer at a signed loopback receipt."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from functools import partial
import os
from pathlib import Path
import subprocess
import tempfile
import uuid
from unittest.mock import patch

from check_owner_cancel_recovery import MODES, wait
from check_personal_contract import FixtureProcess
from check_supervised_execution import (
    EXE, cli, database, demo, read, save, stop_test_supervisor, supervised, write_feed,
)
from owner_cancel_peer import OwnerCancelPeer


STRATEGY_CANCEL = {f"strategy-{mode}": mode for mode in ("canceled", "open", "missing", "trade-gap")}
MIXED = ("mixed-open", "mixed-gone", "mixed-alias")
CONFLICTS = {
    "post-conflict": "post-canceled",
    "post-duplicate": "post-canceled",
    "post-malformed": "post-canceled",
    "post-transient": "post-canceled",
    "post-count": "post-canceled",
    "post-side": "post-open",
    "post-cumulative": "post-open",
    "post-uid": "post-open",
}


class CrashPeer(OwnerCancelPeer):
    def __init__(self, *args, scenario, **kwargs):
        self.scenario = scenario
        self.transient = True
        self.account_reads = 0
        self.extra_open = scenario in MIXED
        super().__init__(*args, **kwargs)

    def disappear(self):
        with self.lock:
            assert self.scenario in {"post-gap-gone", "post-empty-gone"} and self.outcome == "open"
            self.outcome = "canceled"
            self.orders[self.original][0]["status"] = "CANCELED"
            self.updated_ms += 1

    def route(self, method, path, params):
        status, result = super().route(method, path, params)
        if not self.original or not self._dropped.is_set():
            return status, result
        if self.extra_open:
            # The second identical order is outside the local Journal. Its
            # client alias is deliberately unreliable in the alias control.
            if path == "/api/v3/account":
                cash, btc = result["balances"]
                return 200, dict(result, openOrderCount=2, balances=[
                    dict(cash, free="9800", locked="200"), btc])
            if path == "/api/v3/openOrders":
                alias = self.original if self.scenario == "mixed-alias" else "outside"
                extra = dict(self._order(), orderId=9002, clientOrderId=alias)
                return 200, [extra, *result]
        if self.scenario in {"post-uid", "post-wallet-timeout"} and path == "/api/v3/account":
            self.account_reads += 1
            # Keep the initial connection in scope. Change the witness only.
            if self.account_reads == 2:
                if self.scenario == "post-wallet-timeout":
                    return 503, dict(code=-1007, msg="account temporarily unavailable")
                return 200, dict(result, uid=7820)
        if self.scenario in CONFLICTS and path == "/api/v3/account":
            # Keep the count consistent except in the isolated count test.
            count = 2 if self.scenario in {"post-duplicate", "post-malformed"} else 1
            return 200, dict(result, openOrderCount=count)
        if self.scenario == "post-transient" and path == "/api/v3/myTrades" and self.transient:
            self.transient = False
            return 503, dict(code=-1007, msg="first signed trade page unavailable")
        if self.scenario in CONFLICTS and path == "/api/v3/openOrders":
            row = dict(self._order(), status="NEW")
            if self.scenario == "post-count":
                return 200, []
            if self.scenario == "post-duplicate":
                return 200, [row, row]
            if self.scenario == "post-malformed":
                return 200, [dict(symbol="BTCUSDT", orderId=0), row]
            if self.scenario == "post-side":
                return 200, [dict(row, side="SELL")]
            if self.scenario == "post-cumulative":
                return 200, [dict(row, executedQty="0.5", status="PARTIALLY_FILLED")]
            return 200, [row]
        return status, result


class OneBid:
    scenario = "flat"

    def __init__(self, mode):
        route = "open" if mode in MIXED else CONFLICTS.get(mode, STRATEGY_CANCEL.get(mode, mode))
        if mode.startswith(("post-gap", "post-empty")) or mode == "post-wallet-timeout":
            route = "post-open"
        self.peer = partial(CrashPeer, mode=route, scenario=mode)

    def rules(self, product):
        # Exactly one book update matches. A fresh reader sees it again on restart.
        assert product == "SPOT" and demo.BIDS.count(100) == 1
        return [dict(id="one-bid", when=cli["compare"](dict(kind="BEST_BID"), "EQ", "100"),
                     action=dict(kind="PLACE_NATIVE", side="BUY", quantity=demo.constant(1),
                                 price=demo.constant(100), reduce_only=False,
                                 native_order=dict(order_type="LIMIT", time_in_force="GTC")))]


def run(args, root, db):
    def projection(lane, service, **kwargs):
        # As in check_owner_reuse, inspect the actual synthetic fixture. The
        # installed live inspector is not used for controlled loopback lanes.
        assert lane == root / "SPOT-graph" and service == read(lane / "service.json")
        assert service["mode"] == "LIVE_CONTROLLED"
        assert service["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
        assert service["venue"]["addr"].startswith("127.0.0.1:")
        grant, = service["execution_authorizations"]
        assert grant["strategy_id"] == "s" and "single_execution" not in grant
        return cli["review_components"](service, dict(funding_source=None, strategy_grants=[grant],
            manual_operator=grant["authorization_ref"], required_components=["journal", "service", "reader", "worker"]))

    probe_worker = args.scenario in STRATEGY_CANCEL or args.scenario.startswith("post-empty")

    def fixture_save(path, value):
        if probe_worker and path == root / "SPOT-graph" / "supervisor.json":
            assert value["mode"] == "LIVE_CONTROLLED"
            worker = value["components"]["worker"]
            assert Path(worker["program"]) == args.bin_dir / ("myrmeon-strategy-worker" + EXE)
            worker["program"] = str((args.bin_dir / "examples" / ("rc5_strategy_cancel" + EXE)).resolve(strict=True))
        save(path, value)

    # Keep the reviewed component check active. Select the same test-only
    # Worker in the isolated launch manifest and its expected component map.
    fixture_bins = {"worker": "examples/rc5_strategy_cancel"} if probe_worker else {}
    with patch.dict(cli["NATIVE_BINS"], fixture_bins), \
            patch.dict(cli["native"].__globals__, inspect_components=projection), \
            patch.dict(supervised.__wrapped__.__globals__, save=fixture_save), supervised(
            args, root, "SPOT", "graph", retirement=OneBid(args.scenario)) as (out, peer, proc, result, _, control, env):
        assert proc.poll() is None and result["status"] == "SERVICE_AUTHORIZED", result["status"]
        with patch.dict(os.environ, env):
            exercise(args.bin_dir, db, out, peer, proc, control, args.scenario)


def check_reads(peer, start, scenario, epoch, already_closed):
    outcome = peer.outcome
    gap = scenario.startswith(("post-gap", "post-empty"))
    conflict = scenario in CONFLICTS
    wallet_timeout = scenario == "post-wallet-timeout"
    rows = peer.tape[start:]
    assert rows and all(r["authenticated"] and r["method"] == "GET" for r in rows)

    def endpoint(path):
        return [e for e in rows if e["raw_request_line"].startswith("GET /api/v3/" + path + "?")]

    points, trades = endpoint("order"), endpoint("myTrades")
    assert endpoint("account") and (wallet_timeout or endpoint("openOrders"))
    if gap or already_closed:
        assert not points and not trades
    else:
        first_read = points[0]
        if peer.held_method == "POST" and (epoch == 2 or conflict):
            assert first_read["params"]["origClientOrderId"] == peer.original
        else:
            assert first_read["params"]["orderId"] == "9001"
        if outcome == "missing":
            assert first_read["response"]["code"] == -2013 and not trades
        else:
            assert first_read["response"]["orderId"] == 9001
            assert first_read["response"]["status"] == ("NEW" if outcome == "open" else "CANCELED")
            assert trades[0]["params"]["orderId"] == "9001"
            unavailable = peer.mode == "trade-gap" or (scenario == "post-transient" and epoch == 2)
            assert trades[0]["response_status"] == (503 if unavailable else 200)
            if conflict:
                assert len(points) == len(trades) == 1
            if scenario == "post-uid":
                assert [r["response"]["uid"] for r in endpoint("account")[:2]] == [7819, 7820]
            if wallet_timeout:
                assert endpoint("account")[1]["response_status"] == 503 and len(points) >= 2
    print("READS", epoch, "status", len(points), "trades", len(trades), "writes", 0, flush=True)


def check_unassigned(closed, peer, scenario, epoch):
    observations = [e for e in closed if e["payload"].get("disposition") == "SPOT_INVENTORY_OBSERVED"]
    assert len(observations) == (2 if epoch == 3 and scenario in {"post-gap-gone", "post-empty-gone"} else 1)
    first_cut = observations[0]
    assert first_cut["stream_epoch"] == 2 and first_cut["strategy_instance"] is None
    doc = first_cut["payload"]
    assert doc["range_event_id"] is None
    if scenario.startswith("post-empty"):
        assert first_cut["sequence"] == 1 and first_cut["order_ref"] is None
        assert doc["schema"] == "myrmeon-spot-unranged-inventory/3"
        assert doc["previous_inventory_event"] == doc["previous_local_event"] == "0" * 64
        assert doc["previous_writer_epoch"] == 1 and doc["empty_prefix_sequence"] == 0
        assert doc["empty_prefix_digest"] == "0" * 64 and int(doc["opening_basis_digest"], 16) != 0
        assert all(e["payload"][key] == doc[key] for e in observations for key in
                   ("schema", "previous_writer_epoch", "empty_prefix_sequence", "empty_prefix_digest", "opening_basis_digest"))
    else:
        assert doc["schema"] == "myrmeon-spot-unranged-inventory/1"
    raw, = doc["scan"]["pages"][0]["orders"]
    assert raw["clientOrderId"] == peer.original and raw["orderId"] == 9001
    assert raw["origQty"] == "1" and raw["price"] == "100" and raw["executedQty"] == "0"
    if len(observations) == 2:
        newer = observations[1]["payload"]
        assert newer["previous_inventory_event"] == first_cut["event_id"]
        assert newer["scan"]["pages"][0]["orders"] == []
    assert not any(e["type"] in {"ORDER_TERMINAL", "ORDER_ACKNOWLEDGED"} for e in closed)


def check_mixed(closed, peer, scenario, epoch):
    cuts = [e for e in closed if e["payload"].get("disposition") == "SPOT_INVENTORY_OBSERVED"]
    gone = scenario == "mixed-gone" and epoch == 3
    assert len(cuts) == (2 if gone else 1)
    assert cuts[0]["stream_epoch"] == 2
    for event in cuts:
        assert event["strategy_instance"] is None and event["order_ref"] is None
        data = event["payload"]
        assert data["schema"] == "myrmeon-spot-unranged-inventory/2"
        assert data["range_event_id"] is None
        rows = data["scan"]["pages"][0]["orders"]
        if event["stream_epoch"] == 2:
            assert [row["orderId"] for row in rows] == [9002, 9001]
            assert rows[0]["clientOrderId"] == (peer.original if scenario == "mixed-alias" else "outside")
            assert rows[1]["clientOrderId"] == peer.original
        else:
            assert [row["orderId"] for row in rows] == [9001]
            assert data["previous_inventory_event"] == cuts[0]["event_id"]


def exercise(bins, db, out, peer, proc, control, scenario):
    svc = read(out / "service.json")
    assert svc["venue"]["addr"] == peer.address and svc["mode"] == "LIVE_CONTROLLED"
    assert Path(os.environ["LOCALAPPDATA"]) == Path(os.environ["XDG_DATA_HOME"]) == out / "isolated"
    grant, = svc["execution_authorizations"]
    assert grant["strategy_id"] == read(out / "worker.json")["strategy_id"] == "s"
    ref = grant["authorization_ref"]
    config = str(out / "control.json")
    report, ready = out / "supervisor-report.json", out / "service-ready.json"
    first = read(report)
    assert read(ready)["restore_epoch"] == 1 and first["state"] == "READY"
    print("LIVE_CONTROLLED", scenario, "authorized", {k: v["pid"] for k, v in first["components"].items()}, flush=True)

    def history():
        cur = db.cursor()
        cur.execute("""SELECT epoch, sequence, payload FROM myrmeon_journal.journal_events
                       WHERE stream_id=%s ORDER BY epoch, sequence""", ("domain:" + svc["domain"]["domain_id"],))
        rows = cur.fetchall()
        assert all((epoch, seq) == (e["stream_epoch"], e["sequence"]) and seq == i
                   for i, (epoch, seq, e) in enumerate(rows, 1))
        return [e for _, _, e in rows]

    def closed_history():
        # A backend can complete an in-flight append after its client dies.
        # Take the cut only after all other clients in this private DB exit.
        def clients():
            cur = db.cursor()
            cur.execute("""SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                           AND pid <> pg_backend_pid() AND backend_type='client backend'""")
            return cur.fetchone()[0]

        wait(clients, lambda n: n == 0, "closed journal writers")
        return history()

    def op(operation, **fields):
        path = out / "strategy-query.json"
        save(path, dict(operation=operation, contract=ref, **fields))
        return control("--config", config, "--action", "operator-contract",
                       "--command-id", uuid.uuid4().hex, "--request", str(path))

    def writes():
        f = peer.facts()
        assert f["all_authenticated"] and f["post_attempts"] == 1 and f["order_id"] == 9001, f
        assert f["delete_attempts"] == int(peer.held_method == "DELETE"), f

    gap = scenario.startswith(("post-gap", "post-empty"))
    conflict = scenario in CONFLICTS
    wallet_timeout = scenario == "post-wallet-timeout"
    mixed = scenario in MIXED
    empty = scenario.startswith("post-empty")
    strategy = scenario in STRATEGY_CANCEL
    tx = None

    def stall():
        tx = db.cursor()
        tx.execute("BEGIN")
        tx.execute("SET LOCAL lock_timeout = '3s'")
        tx.execute("LOCK TABLE myrmeon_journal.journal_events IN SHARE MODE")
        return tx

    if gap:
        # Keep the verified earlier prefix. Stall the database writer without
        # forging a Journal row, editing the prefix, or touching the Service.
        if empty:
            assert not history()
        else:
            wait(history, lambda rows: any(e["type"] == "DECISION_ACCEPTED" for e in rows), "prior durable decision")
        tx = stall()
        assert not peer.facts()["post_attempts"]
    with ThreadPoolExecutor(max_workers=1) as pool:
        job = None
        try:
            if peer.held_method == "DELETE":
                state = wait(lambda: op("STATUS"), lambda r: any(o["cancelable"] for o in r["orders"] or []),
                             "acknowledged strategy order", 12)
                row, = state["orders"]
                assert row["state"] == "ACKED" and row["reserved_cash"] == "100.1"
                if strategy:
                    wait(history, lambda rows: any(e["type"] == "ORDER_ACKNOWLEDGED"
                                                   and e["payload"]["state"] == "ACKED" for e in rows),
                         "durable placement ACK")
                    tx = stall()
                    assert not peer.facts()["delete_attempts"]
                    (out / "rc5-cancel-go").touch(exist_ok=False)
                else:
                    job = pool.submit(op, "CANCEL", revision=state["revision"], order=row["id"],
                                      order_revision=row["revision"])
            if not peer.held.wait(12):
                if job and job.done():
                    print("Cancel response", job.result().get("status"), flush=True)
                raise AssertionError(("missing peer receipt", peer.facts()))
            assert proc.poll() is None and not peer.facts()["dropped"]
            writes()
            if not gap and not strategy:
                kind = "CANCEL_WRITER_STARTED" if job else "WRITER_STARTED"
                wait(history, lambda rows: any(e["type"] == "TRANSPORT_INSTALLED" and e["payload"]["kind"] == kind
                                               for e in rows), "durable writer start", 6)
            stop_test_supervisor(proc)
        finally:
            peer.abort_reply()
            if tx is not None:
                # The disconnected Journal's blocked INSERT can otherwise
                # complete on the server after the client has been killed.
                # Only this disposable database and this session's lock qualify.
                if (strategy or empty) and proc.poll() is not None:
                    tx.execute("""SELECT pg_cancel_backend(pid) FROM pg_stat_activity
                                  WHERE datname = current_database() AND backend_type = 'client backend'
                                  AND pg_backend_pid() = ANY(pg_blocking_pids(pid))""")
                    assert all(row[0] for row in tx.fetchall())
                tx.execute("ROLLBACK")
        if job:
            try:
                print("Cancel client", job.result(timeout=12).get("status"), flush=True)
            except (subprocess.TimeoutExpired, subprocess.CalledProcessError):
                print("Cancel client interrupted", flush=True)
    prefix = closed_history()
    print("CUT", peer.held_method, "durable", len(prefix), [e["payload"]["kind"] for e in prefix
          if e["type"] == "TRANSPORT_INSTALLED"], flush=True)
    writes()
    installs = [e for e in prefix if e["type"] == "ORDER_INSTALLED"]
    assert len(installs) == int(not gap)
    target = None if gap else installs[0]["order_ref"]
    assert not any(e["type"] in {"ORDER_TERMINAL", "FILL_APPLIED"} for e in prefix)
    assert not (out / "stop.json").exists()
    if not gap:
        assert target and installs[0]["strategy_instance"] == "s"
        assert any(e["type"] == "DECISION_ACCEPTED" and e["sequence"] + 1 == installs[0]["sequence"]
                   and e["strategy_instance"] == "s" for e in prefix)

    def cancels(rows):
        return [e for e in rows if e["type"] == "RISK_PROTECTION_CHANGED"
                and e["payload"]["scope"].startswith("operator-cancel/")]

    assert len(cancels(prefix)) == int(peer.held_method == "DELETE" and not strategy)
    if strategy:
        # Verify an actual strategy cancellation reached the peer while the
        # last durable order state is still the original placement ACK.
        assert peer.alias and peer.facts()["dropped"]
        assert not any(e["payload"].get("cancellations") or
                       str(e["payload"].get("kind", "")).startswith("CANCEL_") for e in prefix)
        assert any(e["type"] == "ORDER_ACKNOWLEDGED" and e["order_ref"] == target
                   and e["payload"]["state"] == "ACKED" for e in prefix)
    if empty:
        assert not prefix and peer.original and peer.outcome == "open"
        cur = db.cursor()
        cur.execute("""SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams
                       WHERE stream_id=%s""", ("domain:" + svc["domain"]["domain_id"],))
        marks = cur.fetchall()
        print("WATERMARK", marks, flush=True)
        assert [tuple(row) for row in marks] == [(1, 0, "0" * 64)]
    if strategy or empty:
        supervisor = read(out / "supervisor.json")
        worker = supervisor["components"]["worker"]
        assert Path(worker["program"]).name == "rc5_strategy_cancel" + EXE
        worker["program"] = str(bins / ("myrmeon-strategy-worker" + EXE))
        save(out / "supervisor.json", supervisor)
        if strategy:
            (out / "rc5-cancel-go").unlink()
    if peer.held_method == "POST":
        assert not any(e["type"] == "ORDER_ACKNOWLEDGED" for e in prefix)

    for epoch in (2, 3):
        for key in ("account_witness", "venue_tape"):
            assert not Path(svc["recovery"][key]).exists()
        if scenario in {"post-gap-gone", "post-empty-gone"} and epoch == 3:
            peer.disappear()
        if scenario == "mixed-gone" and epoch == 3:
            with peer.lock:
                assert peer.extra_open and peer.outcome == "open"
                peer.extra_open = False
                peer.updated_ms += 1
        peer.account_reads = 0
        start = len(peer.tape)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, env=os.environ.copy(), stdout=log, stderr=log)
        try:
            def current():
                assert child.poll() is None
                return read(ready) if ready.exists() else {}

            boot = wait(current, lambda r: r.get("restore_epoch") == epoch, "fresh Service epoch", 35)
            new = wait(lambda: read(report) if report.exists() else {}, lambda r: r.get("launch_id")
                       and r["launch_id"] != first["launch_id"] and "service" in r.get("components", {}), "new supervisor")
            assert first["components"]["service"]["pid"] != new["components"]["service"]["pid"]
            first = new
            diag = read(out / "service-status.recovery.json")
            if empty and epoch == 2:
                settled = already_closed = False
                print("EMPTY", epoch, boot["status"], boot["restore_reason"], boot["stopped"],
                      boot["durable_prefix"], diag.get("reason"), diag.get("external_order_count"),
                      [r["raw_request_line"].split("?")[0] for r in peer.tape[start:]], flush=True)
                assert boot["stopped"] and not boot["economic_restore_complete"]
                assert boot["restore_reason"] == "EMPTY_SPOT_PREFIX_QUARANTINED"
                assert boot["durable_prefix"] == diag["durable_prefix"] == 0
                assert diag["current_epoch"] == 2 and diag["verified_empty_watermark_epoch"] == 1
                assert diag["correction_end"] == 1 and diag["external_order_count"] == 1
                assert diag["account_authority"] == "NATIVE_READ_ONLY"
                assert not diag["liability_recovered"] and not diag["can_recheck_personal"]
                assert not any(diag["recovery_proof"].values())
                status = control("--config", config, "--action", "status")
                assert status["stopped"] and status["send_control"] == "AWAITING_SEND_GRANT"
                assert not status["economic_restore_complete"] and status["responsibilities"]["reserved"] == []
                print("CURRENT", epoch, status["stopped"], status["send_control"], status["economic_restore_complete"],
                      status["responsibilities"]["reserved"], flush=True)
                print("ISSUES", boot["restore_reason"], "external", diag["external_order_count"], flush=True)
                wait(history, lambda rows: len(rows) == 1, "empty-prefix quarantine recorded")
            else:
                proof = diag["liability_recovery"]
                assert diag["current_epoch"] == epoch and boot["stopped"]
                assert boot["durable_prefix"] == diag["durable_prefix"] == len(prefix), (
                    boot["durable_prefix"], diag["durable_prefix"], len(prefix))
                print("RESTORE", epoch, new["components"]["service"]["pid"], boot["status"], boot["restore_reason"],
                      diag["account_authority"], "prefix", len(prefix), "targets", proof["expected_order_ids"],
                      "differences", len(diag["witness_differences"]), flush=True)
                no_witness = wallet_timeout or scenario in {"post-uid", "post-malformed", "post-duplicate"}
                assert proof["native_collector_ran"]
                assert diag["account_authority"] == ("EXTERNAL" if no_witness else "NATIVE_READ_ONLY")
                if no_witness:
                    assert not diag["recovery_proof"]["account_history"]
                outcome = peer.outcome
                settled = outcome == "canceled" and peer.mode != "trade-gap" and not gap and not conflict
                disputed = peer.mode in {"missing", "trade-gap"}
                already_closed = epoch == 3 and settled
                assert proof["expected_order_ids"] == ([] if already_closed or gap else [peer.original])
                complete = not (gap or conflict or disputed or wallet_timeout or mixed)
                if complete:
                    boot = wait(current, lambda r: r["economic_restore_complete"], "completed durable reconciliation", 16)
                    assert boot["stopped"] and boot["reconciled_in_memory"]
                status = control("--config", config, "--action", "status")
                print("CURRENT", epoch, status["stopped"], status["send_control"], status["economic_restore_complete"],
                      status["responsibilities"]["reserved"], flush=True)
                assert status["stopped"] and status["send_control"] == "AWAITING_SEND_GRANT"
                assert boot["economic_restore_complete"] == status["economic_restore_complete"] == complete
                assert proof["complete"] == diag["liability_recovered"] == complete
                assert diag["external_order_count"] == int(gap or mixed)
                assert not proof["narrow_personal_recovery_eligible"] and not diag["recovery_proof"]["reverse_inventory"]
                reserved = [] if gap or settled else [dict(asset="USDT", amount="100.1")]
                assert status["responsibilities"]["reserved"] == reserved
                if gap or conflict or wallet_timeout or mixed:
                    print("ISSUES", proof["issues"], "external", diag.get("external_order_count"), flush=True)
                    assert not diag["can_recheck_personal"]
                    if gap or mixed:
                        if mixed:
                            assert proof["open_count"] == 1 and not diag["monitor_quarantine"]
                            assert diag["recovery_proof"]["local_order_coverage"]
                            assert not any("REFUSED" in issue for issue in proof["issues"])
                            expected = "ACKED"
                        assert any("SPOT_OPEN_SET_MISMATCH" in issue or "EXTERNAL_SPOT_OBLIGATION_UNRESOLVED" in issue
                                   for issue in proof["issues"])
                    else:
                        if wallet_timeout:
                            assert proof["open_count"] == 1 and not diag["monitor_quarantine"]
                            reason = "SPOT_ACCOUNT_WITNESS_UNAVAILABLE"
                        else:
                            assert proof["conflict_count"] == 1 and diag["monitor_quarantine"] == [peer.original]
                            if no_witness:
                                reason = "SPOT_OPEN_PAGE_UNVERIFIED"
                            elif scenario == "post-count":
                                reason = "SPOT_OPEN_PAGE_INCOMPLETE"
                            elif scenario == "post-transient" and epoch == 2:
                                reason = "SPOT_OPEN_IDENTITY_UNVERIFIED"
                            elif scenario in {"post-side", "post-cumulative"}:
                                reason = "SPOT_OPEN_EVIDENCE_CONFLICT"
                            else:
                                reason = "SPOT_TERMINAL_STILL_OPEN"
                        assert any(reason in issue for issue in proof["issues"])
                        expected = "ACKED"
                    wait(history, lambda rows: rows and rows[-1]["sequence"] >= diag["correction_end"], "correction recorded")
                else:
                    state = op("STATUS", order=target)
                    assert state["restored"] == complete
                    expected = "CANCELED" if settled else "UNKNOWN" if disputed else "ACKED"
                    metrics = dict(orders=1, fills=0, unresolved_orders=int(not settled),
                                   unknown_orders=int(disputed), failed_orders=0, partially_filled_orders=0)
                    cancel = ("CANCEL_WRITER_STARTED" if job else None) if settled else "CANCEL_HISTORY_UNVERIFIED"
                    if disputed:
                        assert proof["unknown_count"] == 1
                        assert state["orders"] is None and state["execution_metrics"] is None
                    else:
                        current_order, = state["orders"]
                        assert current_order["id"] == target and current_order["state"] == expected
                        assert not current_order["cancelable"] and current_order["cancel_state"] == cancel
                        assert state["execution_metrics"] == metrics

                    def observed(rows):
                        return rows and rows[-1]["sequence"] >= diag["correction_end"] and any(
                            e["order_ref"] == target and e["type"] in {"ORDER_ACKNOWLEDGED", "ORDER_TERMINAL"}
                            and e["payload"]["state"] == expected for e in rows)
                    wait(history, observed, "durable outcome", 14)
        finally:
            stop_test_supervisor(child)
        closed = closed_history()
        assert closed[:len(prefix)] == prefix
        suffix = closed[len(prefix):]
        print("CLOSED", epoch, [(e["type"], e["payload"].get("state")) for e in suffix], flush=True)
        assert all(e["stream_epoch"] == epoch for e in suffix)
        assert not any(e["type"] in {"ORDER_INSTALLED", "TRANSPORT_INSTALLED", "FILL_APPLIED"} for e in suffix)
        terminals = [e for e in closed if e["type"] == "ORDER_TERMINAL"]
        assert len(terminals) == int(settled)
        if settled:
            terminal, = terminals
            assert terminal["stream_epoch"] == 2 and terminal["order_ref"] == target
            assert terminal["payload"]["filled_qty"] == "0"
            assert Decimal(terminal["payload"]["released"]) == Decimal("100.1")
        assert cancels(closed) == cancels(prefix)
        if strategy:
            assert not any(str(e["payload"].get("kind", "")).startswith("CANCEL_") for e in closed)
        check_reads(peer, start, scenario, epoch, already_closed)
        if gap:
            check_unassigned(closed, peer, scenario, epoch)
            page = control("history-live", str(out), "orders", "0", "25")
            assert page["data"] == [] and page["execution_metrics"]["orders"] == 0
            assert page["durable_prefix"] == len(closed) and page["order_scope"] == "LIVE_STRATEGY"
        elif conflict:
            assert not any(e["type"] == "ORDER_TERMINAL" for e in closed)
        else:
            page = control("history-live", str(out), "orders", "0", "25")
            assert page["order_scope"] == "LIVE_STRATEGY" and page["durable_prefix"] == len(closed)
            order, = page["data"]
            print("PAGE", epoch, order["state"], order.get("cancel_state"),
                  order["liability"], order["reserved_cash"], flush=True)
            assert order["id"] == target and order["client_order_id"] == peer.original and order["state"] == expected
            if wallet_timeout or mixed:
                if mixed:
                    check_mixed(closed, peer, scenario, epoch)
                    assert page["execution_metrics"]["orders"] == 1 and page["execution_metrics"]["fills"] == 0
                assert page["execution_metrics"]["unresolved_orders"] == 1
                assert order["cancel_state"] == "CANCEL_HISTORY_UNVERIFIED"
            else:
                assert page["execution_metrics"] == metrics and order["cancel_state"] == cancel
            assert order["reserved_cash"] == ("0" if settled else "100.1")
            assert order["liability"] == ("NONE" if settled else "RESERVED")
        assert history() == closed
        prefix = closed
        writes()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Controlled recovery requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    cases = (*MODES, "post-empty", "post-empty-gone", *MIXED, *STRATEGY_CANCEL, "post-gap", "post-gap-gone", "post-wallet-timeout", *CONFLICTS)
    parser.add_argument("--scenario", choices=cases, required=True)
    parser.set_defaults(pool_fixture=True, second_spot=False)
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve(strict=True)
    with tempfile.TemporaryDirectory() as folder, patch.object(subprocess, "Popen", FixtureProcess):
        path = Path(folder)
        with database(path, args.pg_bin.resolve(strict=True)) as db:
            with patch.object(demo, "BIDS", (103,) * 8 + demo.BIDS):
                run(args, path, db)
    print("CLEANUP", args.scenario, "cluster stopped and removed", flush=True)
