"""G6 initial Grant switches on an isolated controlled Spot owner."""
from contextlib import closing
import time

from check_desk_extension import operator_runtime
from check_desk_task_addition import _proof
from check_personal_resume import cold_recovery
from check_supervised_execution import write_feed
from check_supervised_retirement import wait_for


def exercise_switches(out, peer, proc, control, bins, db, svc, call, status, total_off, deadline_off):
    if not __debug__:
        raise RuntimeError("Controlled Grant verification requires Python assertions")
    cli = operator_runtime(out, svc, control)
    import funding_bridge as bridge
    from funding_view import project

    assert svc["venue"]["addr"] == peer.address and svc["domain"]["product"] == "SPOT"
    assert svc["capital"]["cap"] == "10000"
    off = {"mode": "OFF"}
    total = off if total_off else "1600"
    deadline = off if deadline_off else time.time_ns() // 1_000_000 + 600_000
    modes = f"total={'OFF' if total_off else total}, deadline={'OFF' if deadline_off else 'finite'}"
    print("Checking", modes, flush=True)

    def operator(binary, category, verb, *, request):
        assert (binary, category) == ("myrmeon-control", "capital")
        assert verb in {"grant", "revoke", "exit-principal"}
        if verb == "grant":
            member, = request["lanes"]
            assert request["asset_limits"] == {"USDT": total}
            assert member["request"]["principal_limit"] == total and member["request"]["expires_at_ms"] == deadline
        else:
            member = request
        assert member["service_config"] == str(out / "service.json")
        assert member["control_config"] == str(out / "control.json")
        return control(category, verb, data=request)

    cli.native = operator

    def context(*, unbound=False, revoked=False):
        if unbound:
            row = status()
            assert row["status"] == "UNBOUND"
        else:
            key = "exit_evidence_ready" if revoked else "funding_evidence_ready"
            row = wait_for(status, lambda s: s["capital"]["projection"] == "DURABLE"
                           and s["capital"]["source_balance"][key], seconds=20)
            cap = row["capital"]
            assert cap["grant"]["revoked"] is revoked and cap["grant_expired"] is False
            assert cap["pending"] is None and cap["pending_return_principal"] == "0"
            assert not cap["contracts"] and not row["workers"]
        assert not peer.submitted and not peer.orders
        return dict(lane=out, cli=cli, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", operator=True, call=call, status=row, now_ms=time.time_ns() // 1_000_000)

    def denied(ctx, data):
        try:
            bridge._preview(ctx, data)
        except ValueError as exc:
            assert str(exc) == "FUNDING_PLAN_BLOCKED", exc
        else:
            raise AssertionError("Excess principal accepted for review")

    def submit(ctx, data):
        bridge._validate(data)
        preview = bridge._preview(ctx, data)
        identity = preview["review_id"]
        review = bridge._review(ctx, identity)
        fresh = context(unbound=data["action"] == "authorize", revoked=data["action"] == "exit")
        result = bridge._confirm(fresh, identity, preview["digest"])
        assert result["stage"] == "DURABLE" and result["command_ids"] == [identity], (data["action"], result)
        return review

    initial = context(unbound=True)
    assert project(initial)["grant_switches_available"] is True
    terms = dict(action="authorize", grant_id="desk-switch", max_principal=total, task_id="trend",
                 task_limit="800", strategy_ids=["A"], allow_additional_principal=False,
                 expires_at_ms=off if deadline_off else str(deadline))
    if total_off:
        denied(initial, dict(terms, task_limit="10000.00000001"))
    opening = submit(initial, terms)
    command = opening["plan"]["request"]
    assert command["action"] == "AUTHORIZE" and command["grant_generation"] == 1
    assert command["task_limits"] == {"trend": dict(max_principal="800", allow_additional_principal=False)}
    binding = dict(principal="private-operator", credential_binding=cli._desk_digest(svc))
    expected = {k: v for k, v in command.items() if k not in ("action", "command_id")}
    expected.update(binding, revoked=False)

    def check(ctx, used, *, revoked=False):
        cap = ctx["status"]["capital"]
        source = cap["source_balance"]
        assert cap["grant"] == dict(expected, revoked=revoked)
        assert cap["remaining_principal"] == (off if total_off else str(1600 - used))
        assert cap["allocated_principal"] == cap["task_committed"].get("trend", "0") == str(used)
        assert cap["task_remaining"] == {"trend": str(800 - used)}
        assert source["reserved"] == source["settlement_due"] == "0" and source["free"] == str(10000 - used)
        assert source["funding_evidence_ready"] is not revoked and source["exit_evidence_ready"] is revoked
        if used or revoked:
            book, = cap["allocations"]
            assert book["strategy_id"] == "A" and book["allocation_id"] == "a" and book["task_id"] == "trend"
            assert book["managed_principal"] == book["free_cash"] == str(used)
            assert book["principal_sources"]["initial"] == "800"
            assert book["revolving"]["returned_principal"] == str(800 - used)
        else:
            assert not cap["allocations"]
        view = project(ctx)
        grant = view["grant"]
        assert grant["principal_limit_disabled"] is total_off and grant["deadline_disabled"] is deadline_off
        assert grant["revoked"] is revoked and grant["expired"] is False
        if revoked:
            assert "GRANT_INACTIVE" in view["blocked_reasons"] and "allocate" not in view["allowed_actions"]
        else:
            # A partial return restores Task headroom. The only strategy
            # already has a book, and the opening forbids additional draws.
            assert view["aggregate_allocatable"] == ("0" if used else "800")
            assert ("allocate" in view["allowed_actions"]) == (used == 0)
        return source["financial_revision"]

    empty = context()
    check(empty, 0)
    draw = dict(action="allocate", allocation_id="a", strategy_id="A", task_id="trend",
                amount="800", allow_additional_principal=False)
    denied(empty, dict(draw, amount="800.00000001"))
    allocation = submit(empty, draw)
    assert allocation["changes"]["maximum"] == "800"
    revision = check(context(), 800)
    print("PASS", modes, "Task 800 enforced, desk 9200, A 800", flush=True)

    def inspect(_):
        recovered = context()
        assert check(recovered, 800) > revision
        returned = submit(recovered, dict(action="return", allocation_id="a", amount="300"))
        active = context()
        check(active, 500)
        revoke = submit(active, dict(action="revoke"))
        closed = context(revoked=True)
        check(closed, 500, revoked=True)
        withdrawn = submit(closed, dict(action="exit", allocation_id="a", amount="500"))
        final = context(revoked=True)
        check(final, 0, revoked=True)
        # Read the original receipts from the restarted owner, independent of
        # the bridge's local success records. Verify each Journal credit once.
        with closing(db.cursor()) as cursor:
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
                ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
            events = [event for (event,) in cursor.fetchall()]
        reviews = [opening, allocation, returned, revoke, withdrawn]
        credits = [[], [dict(book="A", amount="800")], [dict(book="desk-tickets", amount="300")],
                   [], [dict(book="desk-tickets", amount="500")]]
        for review, event, credit in zip(reviews, events, credits, strict=True):
            reply = bridge._lookup(final, review)
            assert reply["status"] == "DURABLE"
            request = review["plan"]["request"]
            _proof(cli, event, dict(request, **binding) if review is opening else request, reply["receipt"], credit)
        assert not peer.submitted and not peer.orders
        print("PASS", modes, "cold recovery, return 300, revoke, exit 500, desk 10000, five receipts, zero orders",
              flush=True)

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                  lambda: peer.submitted, delayed=False, after_recovery=inspect)
