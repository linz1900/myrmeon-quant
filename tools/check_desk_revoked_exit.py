"""G4 flat cash only, with an idle sibling on the disposable controlled Spot desk."""
from contextlib import closing
import time

from check_desk_extension import operator_runtime
from check_desk_task_addition import _proof
from check_personal_resume import cold_recovery
from check_supervised_execution import write_feed
from check_supervised_retirement import wait_for


def exercise_revoked_exit(out, peer, proc, control, bins, db, svc, call, status, check, plan, lose_reply):
    if not __debug__:
        raise RuntimeError("The controlled exit fixture requires Python assertions")
    cli = operator_runtime(out, svc, control)
    import funding_bridge as bridge

    assert svc["venue"]["addr"] == peer.address and svc["domain"]["product"] == "SPOT"
    attempts = []

    def operator(binary, category, verb, *, request):
        # Count before validation because the bridge handles dispatch exceptions.
        attempts.append(verb)
        assert (binary, category) == ("myrmeon-control", "capital")
        assert request["service_config"] == str(out / "service.json")
        assert request["control_config"] == str(out / "control.json")
        if attempts == ["revoke"]:
            assert request["request"] == revoke
            return control(category, verb, data=request)
        assert attempts == ["revoke", "exit-principal"] and request["request"] == withdraw
        lose_reply(lambda data: control(category, verb, data=data), request)
        raise TimeoutError("synthetic lost exit reply")

    cli.native = operator

    def journal():
        with closing(db.cursor()) as cursor:
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
                ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
            return [event for (event,) in cursor.fetchall()]

    def orders():
        with peer.lock:
            return bool(peer.submitted or peer.orders or any(row["method"] == "POST" for row in peer.tape))

    def context(revoked=True):
        key = "exit_evidence_ready" if revoked else "funding_evidence_ready"
        row = wait_for(status, lambda s: s["capital"]["projection"] == "DURABLE"
                       and s["capital"]["source_balance"][key], seconds=20)
        cap = row["capital"]
        assert cap["grant"] == dict(grant, revoked=revoked) and not cap["grant_expired"]
        assert cap["source_balance"]["funding_evidence_ready"] is not revoked
        assert cap["pending"] is None and cap["pending_return_principal"] == "0"
        assert not cap["contracts"] and not row["workers"] and not orders()
        return dict(lane=out, cli=cli, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", operator=True, call=call, status=row, now_ms=time.time_ns() // 1_000_000)

    draw = plan(action="ALLOCATE", command_id="draw-b", allocation_id="b", strategy_id="B",
                amount="400", allow_additional_principal=True, task_id="trend")
    assert call(draw)["status"] == "DURABLE"
    funded = check(1200)
    grant = funded["grant"]
    a, b = sorted(funded["allocations"], key=lambda book: book["strategy_id"])
    assert (a["strategy_id"], a["free_cash"], b["strategy_id"], b["free_cash"]) == ("A", "800", "B", "400")
    active = context(False)
    old = bridge._preview(active, dict(action="return", allocation_id="a", amount="800"))
    stop = bridge._preview(active, dict(action="revoke"))
    review = bridge._review(active, stop["review_id"])
    revoke = review["plan"]["request"]
    assert revoke["action"] == "REVOKE" and not attempts
    approved = bridge._confirm(context(False), stop["review_id"], stop["digest"])
    assert approved["stage"] == "DURABLE" and attempts == ["revoke"], approved
    closed = context()
    cap = closed["status"]["capital"]
    revision = cap["source_balance"]["financial_revision"]
    assert cap["source_balance"]["free"] == "8800" and cap["allocated_principal"] == "1200"
    assert cap["allocations"] == [dict(book, financial_revision=revision) for book in funded["allocations"]]
    assert bridge._confirm(closed, old["review_id"], old["digest"])["stage"] == "STALE"
    revoked = bridge._lookup(closed, review)
    assert revoked["status"] == "DURABLE"
    prefix = journal()
    assert [row["payload"]["command"]["action"] for row in prefix] == ["AUTHORIZE", "ALLOCATE", "ALLOCATE", "REVOKE"]
    _proof(cli, prefix[-1], revoke, revoked["receipt"], [])
    assert prefix[-1]["financial_revision"] == revision
    print("PASS durable revocation, ordinary return stale, 8800 + 800 + 400 retained", flush=True)

    exit_review = bridge._preview(closed, dict(action="exit", allocation_id="a", amount="800"))
    key = exit_review["review_id"]
    record = bridge._review(closed, key)
    withdraw = record["plan"]["request"]
    assert key not in {old["review_id"], stop["review_id"]} and attempts == ["revoke"]
    assert withdraw == dict(action="EXIT_PRINCIPAL", command_id=key, grant_id=grant["grant_id"],
                            grant_generation=grant["grant_generation"], allocation_id="a", amount="800", other_cash="0",
                            financial_revision=revision, expires_at_ms=exit_review["expires_at_ms"])
    assert 0 < withdraw["expires_at_ms"] - closed["now_ms"] <= 60_000
    lost = bridge._confirm(context(), key, exit_review["digest"])
    assert lost["stage"] == "UNKNOWN" and attempts == ["revoke", "exit-principal"], lost
    assert bridge._status(closed, key, local_only=True) == lost
    print("PASS independent exit approval, 800 reply discarded, UNKNOWN before STOP", flush=True)

    def inspect(_):
        after = context()
        assert bridge._review(after, key) == record and bridge._status(after, key, local_only=True) == lost
        retry = bridge._confirm(after, key, exit_review["digest"])
        assert retry["stage"] == "DURABLE" and retry["command_ids"] == [key], retry
        assert bridge._status(after, key) == retry and bridge._lookup(after, review) == revoked
        result = bridge._lookup(after, record)
        assert result["status"] == "DURABLE"
        post = after["status"]["capital"]
        source = post["source_balance"]
        assert source["free"] == "9600" and source["reserved"] == source["settlement_due"] == "0"
        assert post["allocated_principal"] == "400" and post["task_committed"] == {"trend": "400"}
        first, second = sorted(post["allocations"], key=lambda book: book["strategy_id"])
        assert first["allocation_id"] == "a" and first["free_cash"] == first["managed_principal"] == "0"
        assert first["principal_sources"] == a["principal_sources"] and first["revolving"]["returned_principal"] == "800"
        assert second == dict(b, financial_revision=source["financial_revision"])
        remaining = bridge._preview(after, dict(action="exit", allocation_id="b", amount="400"))
        assert remaining["changes"]["maximum"] == "400" and attempts == ["revoke", "exit-principal"]
        events = journal()
        assert events[:-1] == prefix and events[-1]["financial_revision"] == revision + 1
        _proof(cli, events[-1], withdraw, result["receipt"], [dict(book="desk-tickets", amount="800")])
        effect = result["receipt"]["effect"]
        assert effect["returned_principal"] == "800" and effect["other_cash"] == "0"
        assert effect["desk_free_after_ack"] == "9600" and not orders()
        print("PASS original-ID retry, one PostgreSQL credit, revoked grant, desk 9600, A 0, B 400, zero orders",
              flush=True)

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                  orders, delayed=False, after_recovery=inspect)
