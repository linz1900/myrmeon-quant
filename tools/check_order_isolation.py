"""Local native Service, Journal, Supervisor, Reader and an isolated TLS peer."""
import argparse
import json
import tempfile
from pathlib import Path

from check_r1_acceptance import Fixture, peer_events, peer_posts, peer_cancels
from check_supervised_execution import database, read
from check_supervised_retirement import wait_for


def state(f):
    return read(f.out / "service-status.json")


def describe(f):
    for filename in ("service-status.json", "service-status.recovery.json"):
        if not (f.out / filename).exists():
            continue
        s = read(f.out / filename)
        keys = ("restore_epoch", "reason", "restore_reason", "economic_restore_complete",
                "personal_review_ready", "recovery_basis", "order_isolation",
                "order_scoped_recheck", "send_control", "gateway_stopped", "status",
                "liability_recovered", "gateway_attempted", "gateway_sent")
        print(json.dumps({k: s[k] for k in keys if k in s}), flush=True)
        if s.get("liability_recovery"):
            report = s["liability_recovery"]
            print("coverage", report.get("order_coverage_complete"), report.get("unknown_count"),
                  [item.split(":")[0] for item in report.get("issues", [])], flush=True)


def exercise(f):
    f.start()
    f.await_watch()
    a = f.review("old", duration=120)
    f.op("SUBMIT", "old", **a)
    (f.out / "watch-release").touch()
    f.start_reader()
    old = f.until("old", "ACKED")
    assert old["funds_reserved"] and len(peer_posts(f.out)) == 1
    first = peer_posts(f.out)[0]
    print("original acknowledged and reserved", flush=True)
    (f.out / "unobservable-order").write_text(first["id"], encoding="ascii")
    ready, report = f.restart(2, accepted=False)
    assert not ready["economic_restore_complete"]
    assert report["liability_recovery"]["unknown_count"] == 1
    assert any(e.get("isolation_probe") for e in peer_events(f.out))
    matched = wait_for(lambda: state(f), lambda s: s.get("personal_review_ready"), seconds=22)
    assert matched["order_isolation"]["held_count"] == 1 and matched["stopped"]
    assert not matched["economic_restore_complete"] and len(peer_posts(f.out)) == 1
    print("restored reservations, stopped pending original resume", flush=True)
    resumed = wait_for(lambda: f.op("RESUME_ACCOUNT", "resume", epoch=2,
                                   risk_domain=f.svc["domain"]["risk_domain"]),
                       lambda r: r.get("state") != "WAITING_FOR_ACCOUNT_AND_JOURNAL", seconds=25)
    assert resumed.get("state") == "READY", resumed.get("state")
    f.refresh_reader()
    f.await_watch()
    prior = f.op("STATUS", "old")
    assert prior["funds_reserved"] and prior["state"] == "UNKNOWN", prior["state"]
    assert not prior["orders"][0]["cancelable"]
    print("old request not retried, reserve retained", flush=True)
    for key in ("new", "another"):
        pin = f.review(key, qty="1", duration=60)
        result = f.op("SUBMIT", key, **pin)
        print("new request", key, result.get("state"), flush=True)
        ack = f.until(key, "ACKED", "REJECTED", "PROVEN_NOT_SENT", "EXPIRED", seconds=18)
        assert ack["state"] == "ACKED", (ack["state"], ack.get("reason"))
        assert ack["orders"][0]["id"] != old["orders"][0]["id"]
        duplicate = f.op("SUBMIT", key, **pin)
        assert duplicate.get("order_id") == ack.get("order_id")
    posts = peer_posts(f.out)
    assert len(posts) == len({p["id"] for p in posts}) == 3 and not peer_cancels(f.out)
    assert f.op("STATUS", "old")["funds_reserved"]
    assert (f.out / "unobservable-order").exists()
    print("one historical request, two distinct authorized sibling writes, zero duplicate writes", flush=True)
    ready, report = f.restart(3, accepted=False)
    assert report["liability_recovery"]["expected_order_count"] == 3
    third = wait_for(lambda: state(f), lambda s: s.get("restore_epoch") == 3
                     and s.get("personal_review_ready"), seconds=25)
    assert third["stopped"] and third["gateway_stopped"] and not third["economic_restore_complete"]
    assert third["order_isolation"]["held_count"] == 1
    assert all(f.op("STATUS", key)["funds_reserved"] for key in ("old", "new", "another"))
    assert len(peer_posts(f.out)) == 3 and not peer_cancels(f.out)
    print("PASS next writer retained all three reservations with no new sends", flush=True)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--bin-dir", type=Path, required=True)
    p.add_argument("--pg-bin", type=Path, required=True)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="isolation-") as root:
        with database(Path(root), args.pg_bin.resolve()):
            f = Fixture(root, args.bin_dir.resolve(), args.pg_bin.resolve(),
                        dict(isolation_probe=True, wire_amounts=[["5000000", "10000000"],
                                                                ["500000", "1000000"]]), "isolation")
            try:
                f.build()
                exercise(f)
            except Exception:
                if f.out:
                    describe(f)
                raise
            finally:
                f.close()


if __name__ == "__main__":
    main()
