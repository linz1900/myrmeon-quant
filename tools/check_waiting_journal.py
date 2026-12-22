"""Verify a pending GTC request across a disposable PostgreSQL outage."""
import argparse
import subprocess
import tempfile
import time
import uuid
from pathlib import Path

from check_owner_reuse import Peer
from check_supervised_execution import EXE, cli, database, read, save, supervised
from check_supervised_retirement import Retirement, wait_for


def run(args, root):
    case = Retirement("flat")
    case.peer = Peer
    with database(root, args.pg_bin):
        cluster = root / "cluster"
        port = read(root / "test.json")["pg"]["port"]
        assert cluster.resolve().parent == root.resolve() and (cluster / "PG_VERSION").exists()

        def pg(*cmd):
            with (root / "pg.log").open("ab") as log:
                subprocess.run([args.pg_bin / ("pg_ctl" + EXE), "-D", cluster, "-w", *cmd],
                               stdout=log, stderr=subprocess.STDOUT, timeout=45, check=True)

        with supervised(args, root, "SPOT", "graph", retirement=case) as (out, peer, proc, _, _, control, env):
            svc = read(out / "service.json")
            assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"].startswith("127.0.0.1:")
            config = str(out / "control.json")

            def status():
                return control("--config", config, "--action", "status")

            def request(operation="STATUS", key="waiting-gtc", **fields):
                save(out / "query.json", dict(operation=operation, request_id=key, **fields))
                return control("--config", config, "--action", "personal-order",
                               "--command-id", uuid.uuid4().hex, "--request", str(out / "query.json"))

            intent = dict(execution_id="waiting-gtc", execution=dict(base=svc["base"], quote=svc["quote"]),
                          fee_upper_bps=svc["fee_bps"], max_order="50", wait_policy="UNTIL_DEADLINE",
                          order=dict(side="BUY", order_type="LIMIT", time_in_force="GTC", quantity="0.1", price="101"))
            terms = cli["personal_terms"](intent, svc["domain"], time.time_ns() + 150_000_000_000, 1)
            review = request("PREVIEW", terms=terms)
            assert review["verdict"] == "WAITABLE", review
            request("SUBMIT", terms=terms, review_sha256=review["review_sha256"])
            before = wait_for(request, lambda r: r["state"] == "WAITING" and r.get("reason") == "EXECUTION_BOOK_SOURCE_PENDING")
            other = "withdraw-while-offline"
            second = dict(terms, request_id=other)
            review = request("PREVIEW", other, terms=second)
            request("SUBMIT", other, terms=second, review_sha256=review["review_sha256"])
            wait_for(lambda: request(key=other), lambda r: r["state"] == "WAITING")
            writer = status()["writer_instance_id"]
            pg("stop", "-m", "fast")
            try:
                wait_for(status, lambda s: s["journal_backpressure"], 38)
                suspended = wait_for(request, lambda r: r.get("reason") == "AWAITING_JOURNAL")
                assert suspended["state"] == "WAITING" and not suspended["funds_reserved"]
                fresh = request("PREVIEW", "new-request", terms=dict(terms, request_id="new-request"))
                assert fresh["verdict"] == "BLOCKED" and fresh["reason"] == "JOURNAL_UNAVAILABLE", fresh
                assert request("WITHDRAW", other)["state"] == "AWAITING_JOURNAL"
                assert not peer.submitted and proc.poll() is None
            finally:
                pg("start", "-o", f"-h 127.0.0.1 -p {port}")
            current = wait_for(status, lambda s: not s["journal_backpressure"], 38)
            assert current["writer_instance_id"] == writer
            withdrawn = wait_for(lambda: request(key=other), lambda r: r["state"] == "WITHDRAWN")
            assert not withdrawn["funds_reserved"] and withdrawn["liability"] == "NONE"
            after = wait_for(request, lambda r: r.get("reason") == before.get("reason"))
            assert after["state"] == "WAITING" and after["review_sha256"] == before["review_sha256"]
            request("WITHDRAW")
            result = wait_for(request, lambda r: r["state"] == "WITHDRAWN")
            assert not peer.submitted and not result["funds_reserved"] and not status()["gateway_sent"]
            print("PASS waiting GTC survived PostgreSQL outage, retained identity, withdrew without sending")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    parser.set_defaults(personal=True, pool_fixture=True, second_spot=False, defer_reader=True)
    with tempfile.TemporaryDirectory() as folder:
        run(parser.parse_args(), Path(folder).resolve())
