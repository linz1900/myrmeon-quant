"""Kill one controlled Spot owner after the peer receives a signed write. No public venue."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
from functools import partial
import os
from pathlib import Path
import subprocess
import tempfile
import time
from unittest.mock import patch
import uuid

from check_personal_contract import FixtureProcess
from check_supervised_execution import EXE, cli, database, read, save, stop_test_supervisor, supervised, write_feed
from check_supervised_retirement import Retirement
from owner_cancel_peer import OwnerCancelPeer


MODES = ("canceled", "open", "missing", "trade-gap", "post-open", "post-canceled")


def wait(sample, predicate, label, timeout=25):
    start = time.monotonic()
    while time.monotonic() - start < timeout:
        value = sample()
        if predicate(value):
            return value
        time.sleep(.2)
    raise TimeoutError(label)


def run_case(args, root, db, mode):
    retirement = Retirement("flat")
    retirement.peer = partial(OwnerCancelPeer, mode=mode)
    with supervised(args, root, "SPOT", "graph", retirement=retirement) as (out, peer, proc, _, _, control, env):
        with patch.dict(os.environ, env):
            exercise(args.bin_dir, db, out, peer, proc, control, mode)


def exercise(bins, db, out, peer, proc, control, mode):
    svc = read(out / "service.json")
    domain = svc["domain"]
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"] == peer.address and peer.address.startswith("127.0.0.1:")
    assert Path(os.environ["LOCALAPPDATA"]) == Path(os.environ["XDG_DATA_HOME"]) == out / "isolated"
    assert domain["product"] == "SPOT" and svc["fee_bps"] == 10 and not svc["execution_authorizations"]
    assert svc["allocations"] == [dict(strategy="desk-tickets", asset="USDT", amount="10000")]
    assert svc["execution_risk"]["manual_operator"] == "private-operator"
    key = "owner-cut-" + mode
    held_post = mode.startswith("post-")
    report = out / "supervisor-report.json"
    ready = out / "service-ready.json"
    recovery = out / "service-status.recovery.json"
    first = wait(lambda: read(report), lambda r: r["state"] == "READY", "first owner")
    assert read(ready)["restore_epoch"] == 1

    def events():
        cur = db.cursor()
        cur.execute("""SELECT epoch,sequence,payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s ORDER BY epoch,sequence""", ("domain:" + domain["domain_id"],))
        rows = cur.fetchall()
        assert all((epoch, seq) == (e["stream_epoch"], e["sequence"]) for epoch, seq, e in rows)
        return [e for _, _, e in rows]

    def op(action, **fields):
        path = out / "order-query.json"
        save(path, dict(operation=action, request_id=key, **fields))
        return control("--config", str(out / "control.json"), "--action", "personal-order",
                       "--command-id", uuid.uuid4().hex, "--request", str(path))

    def reservations():
        state = control("--config", str(out / "control.json"), "--action", "status")
        return state["responsibilities"]["reserved"]

    def writes():
        facts = peer.facts()
        assert facts["all_authenticated"] and facts["held"] and facts["dropped"]
        assert facts["post_attempts"] == 1 and facts["delete_attempts"] == int(not held_post)
        assert facts["order_id"] == 9001 and len(peer.orders) == len(peer.submitted) == 1
        assert facts["original"] and (facts["alias"] is None) == held_post

    def verify_cash(row, held):
        cash = Decimal("100.1" if held else "0")
        assert row["funds_reserved"] == held
        order, = row["orders"]
        assert order["client_order_id"] == peer.original and order["filled"] == "0" and not order["fills"]
        assert Decimal(order["reserved_cash"]) + Decimal(order["reserved_fee"]) == cash, (
            order["reserved_cash"], order["reserved_fee"])
        assert order["reserved_qty"] == "0"
        assert reservations() == ([{"asset": "USDT", "amount": str(cash)}] if held else [])
        return order

    intent = dict(execution_id=key, execution=dict(base="BTC", quote="USDT"), fee_upper_bps=10, max_order="110",
                  order=dict(side="BUY", order_type="LIMIT", time_in_force="GTC", quantity="1", price="100"))
    terms = cli["personal_terms"](intent, domain, time.time_ns() + 120_000_000_000, 1)
    preview = op("PREVIEW", terms=terms)
    assert preview["allowed"] and preview["review_sha256"] == cli["_desk_digest"](terms), preview.get("reason")
    submit = dict(terms=terms, review_sha256=preview["review_sha256"])
    if not held_post:
        op("SUBMIT", **submit)
        active = wait(lambda: op("STATUS"), lambda r: "CANCEL" in r.get("actions", ()), "cancellable GTC")
        order = verify_cash(active, True)
        assert active["state"] == "ACKED" and order["cancelable"] and order["venue_order_id"] == "9001"
        cancel = dict(order=order["id"], order_revision=order["revision"])

    with ThreadPoolExecutor(max_workers=1) as pool:
        job = pool.submit(op, "SUBMIT", **submit) if held_post else pool.submit(op, "CANCEL", **cancel)
        try:
            if not peer.held.wait(9):
                if job.done():
                    reply = job.result()
                    print("Client", reply.get("status"), reply.get("state"), reply.get("reason"), flush=True)
                raise AssertionError(("missing held write", peer.facts()))
            assert proc.poll() is None and not peer.facts()["dropped"]
            stop_test_supervisor(proc)
        finally:
            peer.abort_reply()
        try:
            result = job.result(timeout=12)
            assert result["status"] in {"OK", "AWAITING_JOURNAL"}
        except (subprocess.TimeoutExpired, subprocess.CalledProcessError):
            print("Control reply interrupted", flush=True)

    writes()
    prefix = events()
    placed, = [e for e in prefix if e["type"] == "ORDER_INSTALLED"]
    target = placed["order_ref"]
    assert target and placed["stream_epoch"] == 1
    assert not any(e["type"] in {"FILL_APPLIED", "ORDER_TERMINAL", "SHUTDOWN_BOUNDARY_RECORDED"} for e in prefix)
    actions = [e for e in prefix if e["type"] == "RISK_PROTECTION_CHANGED"
               and e["payload"]["scope"].startswith("operator-cancel/")]
    if held_post:
        assert not actions and not any(e["type"] == "ORDER_ACKNOWLEDGED" for e in prefix)
    else:
        assert target == order["id"] and any(e["type"] == "ORDER_ACKNOWLEDGED" for e in prefix)
        request = dict(operation="CANCEL", request_id=key, **cancel)
        action, = actions
        assert action["payload"]["scope"] == "operator-cancel/" + target
        assert action["payload"]["command_id"] == "personal-cancel-" + cli["_desk_digest"](request)
    print("PASS", mode, "held", peer.held_method, "killed owner without STOP, prefix", len(prefix),
          "operator cancellation records", len(actions), flush=True)

    def restart(epoch, previous, outcome, prior):
        for name in ("venue_tape", "account_witness"):
            assert not Path(svc["recovery"][name]).exists(), "native reads require absent local exports"
        start = len(peer.tape)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, env=os.environ.copy(), stdout=log, stderr=log)
        try:
            def current():
                assert child.poll() is None, "supervisor exited during restore"
                return read(ready) if ready.exists() else {}

            boot = wait(current, lambda r: r.get("restore_epoch") == epoch, "new Service epoch", 40)
            new = wait(lambda: read(report) if report.exists() else {},
                       lambda r: r.get("launch_id") and r["launch_id"] != previous["launch_id"]
                       and "service" in r.get("components", {}), "new Service process")
            assert new["components"]["service"]["pid"] != previous["components"]["service"]["pid"]
            diag = read(recovery)
            proof = diag["liability_recovery"]
            assert diag["current_epoch"] == epoch and boot["stopped"]
            print("Recovered", epoch, boot["status"], boot["restore_reason"], diag["account_authority"],
                  "terminal/open/unknown", proof["terminal_count"], proof["open_count"], proof["unknown_count"],
                  "differences", len(diag["witness_differences"]), flush=True)
            assert proof["native_collector_ran"] and diag["account_authority"] == "NATIVE_READ_ONLY"
            assert not diag["recovery_proof"]["reverse_inventory"]
            assert proof["expected_order_ids"] == [peer.original] and proof["order_count"] == 1
            resolved = outcome in {"canceled", "open"}
            assert (proof["terminal_count"], proof["open_count"], proof["unknown_count"]) == (
                int(outcome == "canceled"), int(outcome == "open"), int(not resolved))
            if resolved:
                boot = wait(current, lambda r: r["economic_restore_complete"], "durable correction", 20)
                assert boot["stopped"] and boot["reconciled_in_memory"]
            else:
                assert not boot["economic_restore_complete"]
            activity = op("ACCOUNT_ACTIVITY", account_id=domain["account"])
            assert activity["status"] == "OK" and activity["scope"]["account"] == domain["account"]
            row, = activity["requests"]
            displayed, = activity["orders"]
            assert displayed["_request_id"] == key and displayed["id"] == target
            assert activity["complete"] == resolved and activity["next_cursor"] is None
            if resolved:
                direct = op("STATUS")
                assert direct["status"] == "OK" and direct["orders"] == row["orders"]
            else:
                assert activity["reason"] == "ACCOUNT_RECONCILIATION_INCOMPLETE"
            assert row["status"] == "OK" and row["review_sha256"] == preview["review_sha256"]
            assert row["order_id"] == target and row["request_id"] == key
            observed, = row["orders"]
            print("Order", row["state"], "cancel", observed.get("cancel_state"), "actions", row.get("actions"),
                  "hold", observed["reserved_cash"], observed["reserved_fee"], flush=True)
            order = verify_cash(row, outcome != "canceled")
            assert not order["cancelable"] and "CANCEL" not in row["actions"]
            if held_post:
                assert order["cancel_state"] is None
            else:
                assert order["cancel_state"] in {"CANCEL_WRITER_STARTED", "PENDING"}
            expected_state = {"canceled": "CANCELED", "open": "ACKED"}.get(outcome, "UNKNOWN")
            assert row["state"] == expected_state
            if not resolved:
                assert row["phase"] == "RECONCILIATION" and row["reason"] == "RECONCILIATION_PENDING"
                assert activity["unverified"] == [key]
            assert order["venue_order_id"] == "9001"
            assert row["journal_sequence"] >= diag["correction_end"]
            # The monitor can append an UNKNOWN after the recovery watermark.
            # For an already acknowledged OPEN, the original ACK remains sufficient.
            def persisted(rows):
                if not rows or rows[-1]["sequence"] < diag["correction_end"]:
                    return False
                return any(e["order_ref"] == target and e["type"] in {"ORDER_ACKNOWLEDGED", "ORDER_TERMINAL"}
                           and e["payload"]["state"] == expected_state for e in rows)

            stream = wait(events, persisted, "durable order state")
            assert stream[:len(prior)] == prior
            suffix = stream[len(prior):]
            assert all(e["stream_epoch"] == epoch and e["sequence"] == prior[-1]["sequence"] + offset
                       for offset, e in enumerate(suffix, 1))
            boundary, = [e for e in suffix if e["sequence"] == diag["correction_end"]]
            assert boundary["type"] == "RECOVERY_OBSERVED"
            states = [e for e in stream if e["order_ref"] == target
                      and e["type"] in {"ORDER_ACKNOWLEDGED", "ORDER_TERMINAL"}]
            assert states[-1]["payload"]["state"] == expected_state
            terminals = [e for e in stream if e["type"] == "ORDER_TERMINAL"]
            if outcome == "canceled":
                terminal, = terminals
                assert terminal == states[-1] and terminal in suffix
                assert terminal["sequence"] < boundary["sequence"]
                assert terminal["payload"]["filled_qty"] == "0"
                assert Decimal(terminal["payload"]["released"]) == Decimal("100.1")
            else:
                assert not terminals
                if held_post:
                    assert states[-1] in suffix and states[-1]["sequence"] < boundary["sequence"]
            print("Verified journal", epoch, "through", boundary["sequence"],
                  "order", expected_state, "at", states[-1]["sequence"], flush=True)
            assert [e for e in stream if e["type"] == "ORDER_INSTALLED"] == [placed]
            assert [e for e in stream if e["type"] == "RISK_PROTECTION_CHANGED"
                    and e["payload"]["scope"].startswith("operator-cancel/")] == actions
            assert not any(e["type"] == "FILL_APPLIED" for e in stream)
            reads = peer.tape[start:]
            assert reads and all(e["method"] == "GET" and e["authenticated"] for e in reads)
            def endpoint(path):
                return [e for e in reads if e["raw_request_line"].startswith("GET /api/v3/" + path + "?")]
            status = endpoint("order")
            trades = endpoint("myTrades")
            assert status and endpoint("account") and endpoint("openOrders")
            if held_post:
                assert status[0]["params"]["origClientOrderId"] == peer.original
            else:
                assert status[0]["params"]["orderId"] == "9001"
            if outcome == "missing":
                assert status[0]["response"]["code"] == -2013 and not trades
            else:
                exchange = status[0]["response"]
                assert exchange["orderId"] == 9001 and exchange["updateTime"] == peer.updated_ms
                assert exchange["status"] == ("NEW" if outcome == "open" else "CANCELED")
                expected_id = peer.original if held_post or outcome == "open" else peer.alias
                assert exchange["clientOrderId"] == expected_id
                assert trades and trades[0]["params"]["orderId"] == "9001"
                assert trades[0]["response_status"] == (503 if outcome == "trade-gap" else 200)
            writes()
            print("PASS", mode, "epoch", epoch, "signed order/trade reads", len(status), len(trades),
                  "post/delete", peer.post_attempts, peer.delete_attempts, flush=True)
        finally:
            stop_test_supervisor(child)

        # An in-flight monitor observation may have committed during teardown.
        closed = events()
        assert closed[:len(stream)] == stream
        for offset, event in enumerate(closed[len(stream):], 1):
            assert event["stream_epoch"] == epoch and event["sequence"] == stream[-1]["sequence"] + offset
            assert event["type"] not in {"ORDER_INSTALLED", "ORDER_TERMINAL", "FILL_APPLIED"}
            if event["type"] == "ORDER_ACKNOWLEDGED":
                assert event["order_ref"] == target and event["payload"]["state"] == expected_state
            if event["type"] == "RISK_PROTECTION_CHANGED":
                assert not event["payload"]["scope"].startswith("operator-cancel/")
        return new, closed

    second, restored = restart(2, first, mode.removeprefix("post-"), prefix)
    if mode in {"missing", "trade-gap"}:
        peer.reveal_canceled()
        restart(3, second, "canceled", restored)
    writes()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Controlled recovery requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.add_argument("--scenario", choices=MODES, required=True)
    parser.set_defaults(personal=True, pool_fixture=True, full_desk=True, supervised_reader=True,
                        private_desk_operator=True, second_spot=False, resting=True)
    args = parser.parse_args()
    args.bin_dir = args.bin_dir.resolve()
    with tempfile.TemporaryDirectory() as folder, patch.object(subprocess, "Popen", FixtureProcess):
        root = Path(folder)
        with database(root, args.pg_bin) as db:
            run_case(args, root, db, args.scenario)
