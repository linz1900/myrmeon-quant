"""Service process replacement with a real controlled native account and durable Journal."""
from decimal import Decimal
import hashlib
import json
import secrets
import subprocess
import time

from controlled_spot_peer import NativeSpotPeer, now_ms, require


RESTART_CASES = ("restart-open", "restart-unknown", "restart-lost", "restart-stop", "restart-revoked",
                 "restart-stop-pending", "restart-strategy-stop", "restart-expired")


class RestartPeer(NativeSpotPeer):
    unknown = False
    unavailable = False

    def hold_bid_response(self, params):
        return False

    def disputed(self, order):
        return False

    def place(self, params):
        client = params["newClientOrderId"]
        index = len(self.submitted)
        require(client and client not in self.submitted and index < 2)
        require(params["symbol"] == ("BTCUSDT", "ETHUSDT")[index]
                and params["side"] == "BUY" and params["type"] == "LIMIT" and params["timeInForce"] == "GTC"
                and params["newOrderRespType"] == "FULL" and Decimal(params["quantity"]) == Decimal("0.1")
                and Decimal(params["price"]) == 100)
        self.submitted.add(client)
        self.updated = now_ms()
        if not index and self.unknown:
            return 503, dict(code=-1007, msg="Execution status unknown")
        row = dict(symbol=params["symbol"], side=params["side"], orderId=700 + index,
                   orderListId=-1, clientOrderId=client, origQty="0.1", price="100",
                   executedQty="0", cummulativeQuoteQty="0",
                   type="LIMIT", timeInForce="GTC", status="NEW",
                   updateTime=self.updated, transactTime=self.updated)
        self.orders[client] = row, []
        return 200, dict(row, fills=[])

    def route(self, method, path, params):
        if method == "GET" and path == "/api/v3/order":
            if self.unavailable and params.get("symbol") == "BTCUSDT":
                return 503, dict(code=-1007, msg="Status unavailable")
            for row, _ in self.orders.values():
                if params["symbol"] == row["symbol"] and (params.get("origClientOrderId") == row["clientOrderId"]
                                                         or params.get("orderId") == str(row["orderId"])):
                    return 200, row
        return super().route(method, path, params)


def verify_restart(case, peer, folder, service, replace, out, send, wait, status, events, op, check, save, db, bins):
    checkpoints = []

    def orders():
        return {o["strategy"]: o for o in status()["responsibilities"]["orders"]}

    def checkpoint(epoch, expected):
        wait(lambda: status()["seq"] == status()["journal_durable"] == len(events()), "durable prefix")
        state = status()
        check(len(peer.writes) == expected and state["restore_epoch"] == epoch, "unexpected write or epoch")
        snapshot = {k: state.get(k) for k in ("restore_epoch", "pid", "writer_instance_id", "journal_durable",
                    "stopped", "send_control", "gateway_stopped", "economic_restore_complete", "personal_review_ready",
                    "scoped_worker_ready", "capital_workers", "recovery_basis", "gateway_sent", "gateway_not_sent",
                    "gateway_attempted", "auth_generation", "gateway_auth_generation", "native_client_ids",
                    "order_isolation", "recovery_proof")}
        snapshot.update(orders=orders(), writes=expected)
        if epoch > 1:
            record = json.loads((folder / "service-status.recovery.json").read_text())
            snapshot.update(recovered=record["liability_recovery"]["orders"])
        checkpoints.append(snapshot)
        save(out / (case + "-cuts.json"), checkpoints)

    def cold(epoch, count, expect_b=True):
        nonlocal service
        peer.unavailable = case == "restart-unknown"
        service = replace(service, epoch)
        wait(lambda: status().get("pid") == service.pid and status().get("restore_epoch") == epoch,
             "cold Service start", 20)
        if expect_b:
            wait(lambda: status().get("scoped_worker_ready"), "scoped restart lease", 15)
            workers = status()["capital_workers"]
            check(len(workers) == 1 and workers[0]["strategy_id"] == "B" and workers[0]["restart_authorized"],
                  "unexpected restart authority")
        time.sleep(.3)
        checkpoint(epoch, count)
        last = checkpoints[-1]
        check(last["stopped"] and last["gateway_stopped"] and last["writer_instance_id"]
              and last["writer_instance_id"] != checkpoints[-2]["writer_instance_id"], "global authority leaked")
        check(not last["gateway_sent"], "replayed send")
        if not expect_b:
            check(not last["scoped_worker_ready"] and not last["capital_workers"], "revived an inactive contract")
        check(last["orders"]["A"]["reserved_cash"] == held
              and last["orders"]["A"]["order_id"] == checkpoints[0]["orders"]["A"]["order_id"],
              "old reservation or order identity lost")
        first = peer.writes[0]["newClientOrderId"]
        original = next(o for o in last["recovered"] if o["client_order_id"] == first)
        if case == "restart-unknown":
            check(original["status"] == "UNKNOWN" and original["venue_order_id"] == "700"
                  and last["orders"]["A"]["state"] == "UNKNOWN"
                  and last["personal_review_ready"] and not last["economic_restore_complete"],
                  "unavailable point read did not retain the original binding")
        elif case == "restart-open":
            check(original["status"] == "OPEN" and last["native_client_ids"]["state"] == "CONFIRMED",
                  "range or acknowledged order lost")

    def stop_writer(strategy=None):
        scoped = ["--strategy", strategy] if strategy else []
        reply = json.loads(subprocess.check_output(
            [op.exe, "--config", op.profile / "control.json", "--action", "stop", *scoped,
             "--command-id", secrets.token_hex(12), "--reason", "maintenance-upgrade-reader"],
            env=op.env, cwd=folder, timeout=12, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)))
        check(reply.get("durable_ack"), "STOP was not durable")
        if strategy:
            check(reply.get("strategy_stopped") and not reply["gateway_stopped"], "account stopped instead of B")

    send("BTCUSDT", "old-order")
    wait(lambda: orders().get("A", {}).get("state") == ("UNKNOWN" if peer.unknown else "ACKED"), "A state")
    checkpoint(1, 1)
    held = orders()["A"]["reserved_cash"]
    check(Decimal(held) >= Decimal("10.01"), "fee hold missing")
    if case == "restart-lost":
        cold(2, 1)
        send("ETHUSDT", "fresh-book")
        wait(lambda: status()["domains"]["decision_refusals"].get("INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE"),
             "missing original history withheld")
        checkpoint(2, 1)
    elif case == "restart-stop":
        stop_writer()
        cold(2, 1, False)
    elif case == "restart-strategy-stop":
        stop_writer("B")
        cold(2, 1, False)
        check("B" in status()["stopped_strategies"], "strategy stop lost")
    elif case == "restart-expired":
        wait(lambda: all(w["strategy_id"] != "B" for w in status()["capital_workers"]), "B expiry", 16)
        cold(2, 1, False)
    elif case == "restart-stop-pending":
        cold(2, 1)
        # Hold the real Journal insert on this dedicated temporary cluster.
        # STOP must still become effective before the Worker can write.
        lock = db.cursor()
        lock.execute("BEGIN")
        try:
            lock.execute("SET LOCAL lock_timeout = '3s'")
            lock.execute("LOCK TABLE myrmeon_journal.journal_events IN SHARE MODE")
            send("ETHUSDT", "fresh-book")
            wait(lambda: status()["seq"] > status()["journal_durable"]
                 and orders().get("B", {}).get("reserved_cash") == "10.01", "unconfirmed B hold", 3)
            check(len(peer.writes) == 1, "write before durable ACK")
            stop_writer()
        finally:
            lock.execute("COMMIT")
        wait(lambda: any(e["type"] == "RESERVATION_RELEASED" for e in events()), "sealed placement")
        checkpoint(2, 1)
        check(not status()["scoped_worker_ready"], "lease survived STOP")
    elif case == "restart-revoked":
        reply = op.revoke(folder / "service.json", "private-operator",
                          dict(grant_id="independent", grant_generation=1, action="REVOKE", command_id="withdraw"))
        check(reply.get("status") == "DURABLE", "withdrawal was not durable")
        cold(2, 1, False)
    else:
        cold(2, 1)
        send("ETHUSDT", "fresh-book")
        wait(lambda: orders().get("B", {}).get("state") == "ACKED", "B new ack")
        checkpoint(2, 2)
        check(peer.writes[0]["newClientOrderId"] != peer.writes[1]["newClientOrderId"], "client ID reuse")
        cold(3, 2)
    binaries = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in bins.glob("myrmeon-*.exe")}
    save(out / (case + ".json"), dict(case=case, checkpoints=checkpoints, writes=peer.writes, binaries=binaries,
                                      events=[e["type"] for e in events()]))
    print(case, "verified", len(peer.writes), "placements", flush=True)
