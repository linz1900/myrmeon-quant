"""G3 on the disposable LIVE_CONTROLLED owner in check_desk_funding.py."""
import time
from contextlib import closing

from check_desk_extension import operator_runtime
from check_personal_resume import cold_recovery
from check_supervised_execution import write_feed
from check_supervised_retirement import wait_for


def _proof(cli, event, command, receipt, credits):
    payload = event["payload"]
    assert (event["stream_epoch"], event["sequence"], event["event_id"]) == (
        receipt["epoch"], receipt["sequence"], receipt["event_id"])
    assert payload["command"] == command and receipt["command_id"] == command["command_id"]
    assert receipt["command_digest"] == cli._desk_digest(command)
    assert payload["effect"] == receipt["effect"] and receipt["effect"]["credits"] == credits


def exercise_task_addition(out, peer, proc, control, bins, db, svc, call, status, approve, lose_reply):
    if not __debug__:
        raise RuntimeError("The controlled Task fixture requires Python assertions")
    cli = operator_runtime(out, svc, control)
    import funding_bridge as bridge
    from funding_view import project

    assert svc["venue"]["addr"] == peer.address and svc["domain"]["product"] == "SPOT"
    grants, postings, reviews = [], [], []

    def grant(binary, category, verb, *, request):
        grants.append(request)
        assert len(grants) == 1 and (binary, category, verb) == ("myrmeon-control", "capital", "grant")
        member, = request["lanes"]
        assert member["service_config"] == str(out / "service.json")
        assert member["control_config"] == str(out / "control.json")
        assert member["request"] == renewal
        reply = control(category, verb, data=request)
        member, = reply["members"]
        result = member.get("reply", {})
        if result.get("status") != "DURABLE":
            print("G3 owner response", {k: v for k, v in result.items()
                                        if k in ("status", "reason", "error", "code")}, flush=True)
        return reply

    cli.native = grant

    def transport(payload):
        if payload["action"] in {"STATUS", "RISK_STATUS"}:
            result = call(payload)
            if "review_command_id" in payload:
                reviews.append((result["available_command_id"], result["reviewed_replacement_digest"]))
            return result
        # Count before checking. The bridge can reduce exceptions to UNKNOWN.
        postings.append(payload)
        assert len(postings) == 1 and payload["action"] == "CONFIRM_PRINCIPAL" and payload["command"] == draw
        lose_reply(call, payload)
        raise TimeoutError("synthetic lost allocation reply")

    def snapshot(expired=False):
        key = "exit_evidence_ready" if expired else "funding_evidence_ready"
        row = wait_for(status, lambda s: s["capital"]["projection"] == "DURABLE"
                       and s["capital"]["grant_expired"] is expired and s["capital"]["source_balance"][key],
                       seconds=20)
        cap = row["capital"]
        assert cap["grant_expired"] is expired and cap["pending"] is None
        assert not cap["contracts"] and not row["workers"] and not peer.submitted and not peer.orders
        return dict(lane=out, cli=cli, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", operator=True, call=transport, status=row,
                    now_ms=time.time_ns() // 1_000_000)

    def journal():
        with closing(db.cursor()) as cursor:
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
                ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
            return [event for (event,) in cursor.fetchall()]

    def denied(ctx, data, reason):
        try:
            bridge._preview(ctx, data)
        except ValueError as exc:
            assert str(exc) == reason, exc
        else:
            raise AssertionError("unexpected funding preview")

    now = time.time_ns() // 1_000_000
    expiry = now + 40_000
    rule = dict(max_principal="800", allow_additional_principal=False)
    trend = dict(rule, max_cumulative_notional="190")
    initial = cli.desk_authorization_plan(svc, status(), command_id="first-grant", now_ms=now, expires_at_ms=expiry,
        terms=dict(grant_id="desk-test", principal_limit="1600", instruments=["BTCUSDT"],
                   tasks=dict(trend=dict(trend, strategies=["A"], allow_rotation=False))))
    opening = approve(initial)
    start = snapshot()
    first = cli.desk_principal_plan(svc, start["status"], command_id="draw-a", action="ALLOCATE",
        allocation_id="a", strategy_id="A", task_id="trend", amount="800", allow_additional_principal=False)
    paid = call(cli.desk_principal_confirmation(first, first["review_sha256"]))
    assert paid["status"] == "DURABLE"
    active = snapshot()
    funded = active["status"]["capital"]
    prior = funded["grant"]
    a, = funded["allocations"]
    assert prior["principal_limit"] == "1600" and prior["task_limits"] == {"trend": trend}
    assert prior["principal_source"]["strategies_by_task"] == {"trend": ["A"]}
    assert prior["principal_source"]["rotation_tasks"] == [] and prior["grant_generation"] == 1
    assert a["strategy_id"] == "A" and a["managed_principal"] == a["free_cash"] == "800"
    deadline = expiry + 600_000
    addition = dict(action="renew", task_id="second", strategy_id="B", task_limit="800", expires_at_ms=str(deadline))
    denied(active, addition, "FUNDING_ACTION_DENIED")
    print("PASS A funded 800 under 1600, active Task addition refused, awaiting durable expiry", flush=True)

    wait_for(lambda: time.time_ns() // 1_000_000, lambda t: t >= expiry, seconds=45)
    expired = snapshot(True)
    original, funding, closure = journal()
    binding = dict(principal="private-operator", credential_binding=cli._desk_digest(svc))
    _proof(cli, original, dict(initial["request"], **binding), opening, [])
    _proof(cli, funding, first["request"], paid["receipt"], [dict(book="A", amount="800")])
    end = closure["payload"]
    assert end["schema"] == "myrmeon-grant-expired/1" and end["grant_id"] == prior["grant_id"]
    assert end["generation"] == 1 and end["authority_time_ms"] >= end["expires_at_ms"] == expiry
    expected = dict(prior, grant_generation=2, expires_at_ms=deadline, task_limits=dict(trend=trend, second=rule),
        principal_source=dict(prior["principal_source"], strategies_by_task=dict(trend=["A"], second=["B"])))

    def balances(ctx, current, posted=False):
        cap = ctx["status"]["capital"]
        source = cap["source_balance"]
        assert cap["grant"] == current and source["reserved"] == source["settlement_due"] == "0"
        assert source["free"] == ("8400" if posted else "9200")
        assert cap["allocated_principal"] == ("1600" if posted else "800")
        assert cap["remaining_principal"] == ("0" if posted else "800")
        assert cap["task_committed"] == (dict(trend="800", second="800") if posted else dict(trend="800"))
        books = {b["strategy_id"]: b for b in cap["allocations"]}
        assert len(books) == len(cap["allocations"]) == (2 if posted else 1)
        assert books["A"] == dict(a, financial_revision=source["financial_revision"])
        if current == expected:
            assert cap["task_remaining"] == dict(trend="0", second="0" if posted else "800")
        if posted:
            b = books["B"]
            assert b["allocation_id"] == "b" and b["task_id"] == "second"
            assert b["managed_principal"] == b["free_cash"] == b["principal_sources"]["initial"] == "800"
            assert b["allow_additional_principal"] is False
        return source["financial_revision"]

    before = balances(expired, prior)
    assert before == closure["financial_revision"]
    preview = bridge._preview(expired, addition)
    identity = preview["review_id"]
    review = bridge._review(expired, identity)
    renewal = review["plan"]["request"]
    assert preview["changes"]["amount"] == "0" and preview["changes"]["affected_strategies"] == ""
    assert len(reviews) == 1 and not grants and not postings
    digest = cli._desk_digest(dict(schema="myrmeon-desk-task-addition/1",
        prior_review_sha256=reviews[0][1], next_grant_sha256=cli._desk_digest(expected)))
    assert renewal["reviewed_replacement_digest"] == digest and renewal["action"] == "AUTHORIZE"
    approved = bridge._confirm(snapshot(True), identity, preview["digest"])
    assert approved["stage"] == "DURABLE" and approved["command_ids"] == [identity], approved
    assert reviews == [(identity, reviews[0][1])] * 2 and len(grants) == 1 and not postings
    renewed = snapshot()
    revision = balances(renewed, expected)
    view = project(renewed)
    assert view.get("aggregate_allocatable") == "800", view
    assert view.get("allocatable_by_task") == {"second": "800"}
    assert view.get("allocation_targets") == {"B": "second"}
    assert "allocate" in view["allowed_actions"]
    authorization = bridge._lookup(renewed, review)
    assert authorization["status"] == "DURABLE"
    events = journal()
    assert events[:-1] == [original, funding, closure]
    _proof(cli, events[-1], dict(renewal, **binding), authorization["receipt"], [])
    effect = authorization["receipt"]["effect"]
    assert effect["financial_revision_before"] == before
    assert before + 1 == revision == events[-1]["financial_revision"] == effect["financial_revision_after"]
    print("PASS one reviewed generation 2 AUTHORIZE, total 1600, desk 9200, A 800 and no B allocation", flush=True)

    data = dict(action="allocate", allocation_id="b", task_id="second", strategy_id="B",
                amount="800", allow_additional_principal=False)
    denied(renewed, dict(data, amount="800.00000001"), "FUNDING_PLAN_BLOCKED")
    transfer = bridge._preview(renewed, data)
    key = transfer["review_id"]
    record = bridge._review(renewed, key)
    draw = record["plan"]["request"]
    assert draw == dict(data, action="ALLOCATE", command_id=key, grant_id=prior["grant_id"], grant_generation=2)
    assert key != identity and not postings and journal() == events
    lost = bridge._confirm(snapshot(), key, transfer["digest"])
    assert lost["stage"] == "UNKNOWN" and len(postings) == 1, lost
    assert bridge._status(renewed, key, local_only=True) == lost
    print("PASS 800.00000001 refused, separate 800 allocation reply discarded, UNKNOWN before STOP", flush=True)

    def inspect(_):
        after = snapshot()
        assert bridge._review(after, key) == record and bridge._status(after, key, local_only=True) == lost
        retry = bridge._confirm(after, key, transfer["digest"])
        assert retry["stage"] == "DURABLE" and retry["command_ids"] == [key], retry
        assert bridge._status(after, key) == retry and bridge._confirm(after, identity, preview["digest"]) == approved
        assert bridge._lookup(after, review) == authorization
        result = bridge._lookup(after, record)
        assert result["status"] == "DURABLE"
        final = journal()
        assert final[:-1] == events and len(grants) == len(postings) == 1
        _proof(cli, final[-1], draw, result["receipt"], [dict(book="B", amount="800")])
        allocation = result["receipt"]["effect"]
        assert allocation["desk_free_after_ack"] == "8400" and allocation["committed_principal"] == "1600"
        restored = snapshot()
        assert balances(restored, expected, posted=True) > final[-1]["financial_revision"] == revision + 1
        view = project(restored)
        assert view.get("aggregate_allocatable") == "0", view
        assert view.get("allocatable_by_task") == {} and "allocate" not in view["allowed_actions"]
        print("PASS capacity 800 only for B, exhausted after one durable draw and restart", flush=True)
        print("PASS cold retry by original ID, one B credit in PostgreSQL, 8400 + 800 + 800, zero orders", flush=True)

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                  lambda: peer.submitted, delayed=False, after_recovery=inspect)
