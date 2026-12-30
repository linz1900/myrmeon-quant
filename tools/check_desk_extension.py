"""Private extension through a real controlled owner, Journal, operator and cold restart after STOP."""
import os
from pathlib import Path
import sys
import time
from types import SimpleNamespace

from check_personal_resume import cold_recovery
from check_supervised_execution import cli, write_feed
from check_supervised_retirement import wait_for


def verify_intent(intent, receipt):
    effect = receipt["effect"]
    command = effect["grant_extension"]
    assert (intent["stream_epoch"], intent["sequence"], intent["event_id"]) == (
        receipt["epoch"], receipt["sequence"], receipt["event_id"])
    assert intent["payload"]["schema"] == "myrmeon-grant-extension/3"
    assert intent["payload"]["command"] == command and intent["payload"]["effect"] == effect
    assert effect["financial_revision_before"] + 1 == effect["financial_revision_after"] == intent["financial_revision"]
    assert receipt["command_digest"] == cli["_desk_digest"](command)
    return command


def verify_extension(intent, proof, receipt):
    command = verify_intent(intent, receipt)
    assert intent["stream_epoch"] == proof["stream_epoch"] and intent["sequence"] < proof["sequence"]
    data = proof["payload"]
    assert intent["payload"]["confirmation_schema"] == data["schema"] == "myrmeon-grant-extension-confirmed/1"
    assert data["command_id"] == command["command_id"]
    assert data["extension_event_id"] == intent["event_id"] and data["extension_epoch"] == intent["stream_epoch"]
    assert data["extension_sequence"] == intent["sequence"]
    assert data["expires_at_ms"] == command["expires_at_ms"]
    assert data["previous_expires_at_ms"] == command["previous_expires_at_ms"]
    assert intent["payload"]["authority_time_ms"] <= data["authority_time_ms"] < command["previous_expires_at_ms"]


def operator_runtime(out, svc, control):
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert svc["venue"]["addr"].startswith("127.0.0.1:")
    assert Path(os.environ["LOCALAPPDATA"]) == Path(os.environ["XDG_DATA_HOME"]) == out / "isolated"
    assert Path(svc["capital_fixture_authority_dir"]) == out / "isolated"
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "desktop" / "bridge"))
    def native(binary, category, verb, *, request):
        assert (binary, category, verb) == ("myrmeon-control", "capital", "extend")
        assert request["service_config"] == str(out / "service.json")
        assert request["control_config"] == str(out / "control.json")
        return control(category, verb, data=request)

    return SimpleNamespace(**dict(cli, native=native))


def exercise_extension(out, peer, proc, control, bins, db, svc, call, status, check,
                       funded, lose_reply, must_reject):
    runtime = operator_runtime(out, svc, control)
    import funding_actions
    import funding_bridge

    before = wait_for(status, lambda row: "grant_extension_review" in row, seconds=16)
    assert before["capital"]["grant"] == funded["grant"]
    prior = funded["grant"]
    old = prior["expires_at_ms"]
    ctx = dict(lane=out, cli=runtime, svc=svc, environment="live", account_id=svc["domain"]["account"],
               principal="private-operator", status=before, now_ms=time.time_ns() // 1_000_000,
               operator=True, call=call)

    def review(extra, identity):
        plan, changes = funding_actions.build(ctx, dict(action="renew", expires_at_ms=str(old + extra)), identity, old)
        assert plan["operation"] == changes["operation"]
        return plan

    unchanged = review(0, "same-term")
    assert unchanged["operation"] == "UNCHANGED" and "request" not in unchanged
    plan = review(60_000, "extend-active")
    competing = review(1, "stale-extension")
    assert plan["operation"] == competing["operation"] == "EXTEND_GRANT"
    request = plan["request"]
    assert request["grant_generation"] == prior["grant_generation"] == 1
    must_reject(call, request)
    lose_reply(lambda row: funding_actions.submit(ctx, row), plan)
    record = dict(plan=plan, input=dict(action="renew"))
    original = funding_bridge._lookup(ctx, record)
    assert original["status"] == "DURABLE", original.get("status")
    receipt = original["receipt"]
    assert receipt["effect"]["grant_extension"] == request
    assert receipt["effect"]["financial_revision_before"] == funded["source_balance"]["financial_revision"]
    installed = check(800)
    assert receipt["effect"]["financial_revision_after"] == installed["source_balance"]["financial_revision"]
    assert installed["grant"] == dict(prior, expires_at_ms=old + 60_000)
    print("PASS original receipt after suppressed CLI reply, actual revision pair, same generation", flush=True)

    def verify():
        assert funding_bridge._lookup(ctx, record) == original
        assert funding_actions.submit(ctx, plan) == original
        after = check(800)
        assert after["grant"] == installed["grant"] and not peer.submitted
        assert after["source_balance"]["free"] == "9200" and len(after["allocations"]) == 1
        assert after["allocations"][0]["strategy_id"] == "A"
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            AND payload->'payload'->>'schema' LIKE 'myrmeon-grant-extension%%'
            ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
        intent, proof = [row[0] for row in cursor.fetchall()]
        verify_extension(intent, proof, receipt)

    verify()
    must_reject(lambda row: funding_actions.submit(ctx, row), competing)
    assert "grant_extension_review" in status()
    print("PASS stale competing review refused, one extension in PostgreSQL, cash 9200 + 800", flush=True)

    def inspect(_):
        verify()
        print("PASS cold recovery returned the original receipt, one extension and zero orders", flush=True)

    def stopped():
        assert "grant_extension_review" not in status()
        assert funding_bridge._lookup(ctx, record) == original

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                  lambda: peer.submitted, delayed=False, after_stop=stopped, after_recovery=inspect)
