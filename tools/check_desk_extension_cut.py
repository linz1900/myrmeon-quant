"""Kill the fixture between extension writes or before the confirmed write is acknowledged."""
from concurrent.futures import ThreadPoolExecutor
import os
import subprocess
import time

from check_desk_extension import operator_runtime, verify_extension, verify_intent
from check_supervised_execution import EXE, read, stop_test_supervisor, write_feed
from check_supervised_retirement import wait_for


def exercise_cut(out, peer, proc, control, bins, db, svc, call, status, funded, boundary):
    if not __debug__:
        raise RuntimeError("This controlled boundary requires Python assertions")
    runtime = operator_runtime(out, svc, control)
    import funding_actions
    import funding_bridge

    def now():
        return time.time_ns() // 1_000_000

    def events():
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
        return [r for (r,) in cursor.fetchall()]

    def intact(row):
        assert row["status"] == "OK" and not peer.submitted and not row["workers"]
        book = row["capital"]
        assert book["source_balance"]["free"] == "9200" and book["source_balance"]["reserved"] == "0"
        assert book["allocated_principal"] == "800" and not book["contracts"]
        assert [(a["strategy_id"], a["free_cash"]) for a in book["allocations"]] == [("A", "800")]

    ready = out / "service-ready.json"
    epoch = read(ready)["restore_epoch"]
    prior = funded["grant"]
    old = prior["expires_at_ms"]
    baseline = events()
    if not boundary.hold_proof:
        assert 8_000 < old - now() < 60_000
        time.sleep(max(0, (old - now() - 5_500) / 1000))
    before = wait_for(status, lambda row: "grant_extension_review" in row, seconds=3)
    intact(before)
    assert before["capital"]["grant"] == prior
    ctx = dict(lane=out, cli=runtime, svc=svc, environment="live", account_id=svc["domain"]["account"],
               principal="private-operator", status=before, now_ms=now(), operator=True, call=call)
    plan, _ = funding_actions.build(ctx, dict(action="renew", expires_at_ms=str(old + 600_000)),
                                    "late-extension", old)
    assert plan["operation"] == "EXTEND_GRANT"
    with ThreadPoolExecutor(max_workers=1) as pool:
        submit = pool.submit(funding_actions.submit, ctx, plan)
        try:
            assert boundary.ack_held.wait(4) and now() < old
            pending = status()
            intact(pending)
            assert pending["capital"]["grant"] == prior and now() < old
            assert pending["capital"]["projection"] == "AWAITING_JOURNAL"
            assert "grant_extension_review" not in pending
            assert boundary.extension["payload"]["command"] == plan["request"]
            prefix = baseline + [boundary.extension]
            record = dict(plan=plan, input=dict(action="renew"))
            receipt = funding_bridge._lookup(ctx, record)
            assert receipt["status"] == "AWAITING_JOURNAL"
            assert verify_intent(boundary.extension, receipt["receipt"]) == plan["request"]
            if boundary.hold_proof:
                prefix.append(boundary.proof)
                verify_extension(boundary.extension, boundary.proof, receipt["receipt"])
                assert not submit.done()
            else:
                assert events() == prefix
                print("PASS PostgreSQL has the intent alone, old term pending before expiry", flush=True)
                time.sleep(max(0, (old + 100 - now()) / 1000))
                boundary.forward_ack()
                assert now() >= old and boundary.expiry_held.wait(5)
                expiry = boundary.expiry["payload"]
                assert expiry["extension_event_id"] == boundary.extension["event_id"]
                assert expiry["expires_at_ms"] == old <= expiry["authority_time_ms"]
                observed = status()
                intact(observed)
                assert observed["capital"]["grant_expired"] and observed["capital"]["grant"] == prior
                assert observed["capital"]["projection"] == "AWAITING_JOURNAL"
                assert not observed["capital"]["source_balance"]["funding_evidence_ready"]
                assert "grant_extension_review" not in observed and events() == baseline + [boundary.extension]
                print("PASS closure observed, linked expiry withheld, 9200 + 800, killing fixture without STOP", flush=True)
            assert events() == prefix
            stop_test_supervisor(proc)
        finally:
            boundary.recover()
        try:
            reply = submit.result(timeout=12)
            if boundary.hold_proof:
                assert reply["status"] in {"UNKNOWN", "AWAITING_JOURNAL"}, reply.get("status")
                if reply["status"] == "AWAITING_JOURNAL":
                    assert reply == receipt
            print("Observed client reply", reply.get("status"), flush=True)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            print("Observed interrupted client", flush=True)
    assert events() == prefix
    if boundary.hold_proof:
        print("PASS timely proof durable in PostgreSQL, no extended term or durable client reply before ACK",
              flush=True)
    write_feed(out, "SPOT", None, 250, lead=8, tail=240)
    with (out / "supervisor.log").open("ab") as log:
        child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                 cwd=out, env=os.environ.copy(), stdout=log, stderr=log)
    try:
        def restored():
            assert child.poll() is None, "supervisor terminated during restore"
            return read(ready) if ready.exists() else {}

        new = wait_for(restored, lambda r: r.get("restore_epoch") == epoch + 1
                       and r.get("economic_restore_complete"), seconds=50)
        row = status()
        intact(row)
        cap = row["capital"]
        print("Recovery epoch", new["restore_epoch"], "stopped", new["stopped"], "deadline delta ms",
              cap["grant"]["expires_at_ms"] - old, "expired", cap["grant_expired"],
              "new review offered", "grant_extension_review" in row, flush=True)
        assert new["stopped"] and "grant_extension_review" not in row
        assert not cap["source_balance"]["funding_evidence_ready"]
        observed = funding_bridge._lookup(ctx, record)
        assert observed["status"] == "DURABLE" and observed["receipt"] == receipt["receipt"]
        if boundary.hold_proof:
            assert not cap["grant_expired"] and cap["grant"] == dict(prior, expires_at_ms=old + 600_000)
            assert events() == prefix and not peer.submitted
            print("PASS durable timely proof restored the longer term and original receipt under STOP", flush=True)
            return
        assert cap["grant"] == prior, "A late grant ACK regained the longer term across the crash"
        row = wait_for(status, lambda r: r["capital"]["grant_expired"]
                       and r["capital"]["projection"] == "DURABLE", seconds=12)
        intact(row)
        assert row["capital"]["grant"] == prior and "grant_extension_review" not in row
        assert not row["capital"]["source_balance"]["funding_evidence_ready"]
        changes = events()[len(baseline):]
        assert len(changes) == 2 and changes[0] == boundary.extension
        closed = changes[1]["payload"]
        assert closed["schema"] == "myrmeon-grant-expired/1" and closed["expires_at_ms"] == old
        assert "unconfirmed_extension" not in closed and "extension_event_id" not in closed
        assert changes[1]["stream_epoch"] == epoch + 1 and closed["authority_time_ms"] >= old
        print("PASS cold recovery closed the original term once and retained all cash without orders", flush=True)
    finally:
        stop_test_supervisor(child)
