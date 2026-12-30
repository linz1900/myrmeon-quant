"""Two live-controlled native Workers on generation 3. No public endpoint or real account."""
from contextlib import closing
import time

from check_desk_extension import operator_runtime, verify_extension
from check_personal_resume import cold_recovery
from check_supervised_execution import cli, write_feed
from check_supervised_retirement import wait_for


def exercise_workers(out, peer, proc, control, bins, db, svc, call, status, check,
                     plan, approve, activation_command, lose_reply, *, concurrent_manual=False):
    runtime = operator_runtime(out, svc, control)
    import funding_actions
    import funding_bridge

    def ready():
        return wait_for(status, lambda row: "grant_extension_review" in row, seconds=20)

    def revision(row):
        return row["capital"]["source_balance"]["financial_revision"]

    def workers(row):
        return {r["strategy_id"]: r["worker_pid"] for r in row["workers"]
                if r["worker_pid"] and r["worker_ready"] and r["error"] is None}

    def launches():
        return {p: p.stat().st_mtime_ns for p in (out / "service-status.capital-workers").glob("*/worker.json")}

    def events():
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
        return [r for (r,) in cursor.fetchall()]

    manual = None

    def unexpected_writes(held=False):
        if manual is None:
            return bool(peer.submitted)
        with peer.lock:
            writes = [e["method"] for e in peer.tape if e["method"] != "GET"]
            expected = ["POST"] if held else ["POST", "DELETE"]
            return peer.submitted != {manual["client_order_id"]} or writes != expected

    def funds(row, *, held=False):
        capital = row["capital"]
        source = capital["source_balance"]
        assert source["free"] == ("8389.8899" if held else "8400")
        assert source["reserved"] == ("10.1101" if held else "0")
        if concurrent_manual:
            assert source["settlement_due"] == "0" and capital["task_committed"] == {"trend": "1600"}
            assert capital["remaining_principal"] == "1400" and len(capital["allocations"]) == 2
            assert all(book["managed_principal"] == book["principal"] == book["principal_sources"]["initial"] == "800"
                       and book["deployed_capital"] == "0" for book in capital["allocations"])
        assert capital["allocated_principal"] == "1600"
        assert capital["task_remaining"] == {"trend": "400"}
        assert {book["strategy_id"]: book["free_cash"] for book in capital["allocations"]} == {"A": "800", "B": "800"}
        assert not unexpected_writes(held)

    draw = plan(action="ALLOCATE", command_id="draw-b", allocation_id="b", strategy_id="B",
                amount="800", allow_additional_principal=True, task_id="trend")
    assert call(draw)["status"] == "DURABLE"
    opening = check(1600)["grant"]
    grant_id = opening["grant_id"]
    for generation, limit in [(2, "3100"), (3, "3000")]:
        replacement = cli["desk_authorization_plan"](
            svc, ready(), command_id=f"budget-{generation}", now_ms=time.time_ns() // 1_000_000,
            expires_at_ms=opening["expires_at_ms"], limit=limit, task_limits={"trend": "2000"})
        assert replacement["request"]["grant_generation"] == generation
        approve(replacement)
    assert check(1600)["grant"] == dict(opening, grant_generation=3)

    start = time.time_ns() // 1_000_000
    commands = {}
    for name, duration in [("A", 60_000), ("B", 240_000)]:
        request = activation_command(out, bins, grant_id, start + duration, strategy=name, grant_generation=3)
        commands[name] = request
        ready()
        for attempt in range(5):
            review = call(dict(action="PREFLIGHT", command=request))
            assert review["status"] == "PREFLIGHTED", review.get("reason")
            confirm = dict(action="CONFIRM_CONTRACT", command=request, review_sha256=review["review_sha256"])
            if name == "B" and attempt == 0:
                wait_for(status, lambda r: revision(r) > review["financial_revision"], seconds=6)
            response = call(confirm)
            if response["status"] == "DURABLE":
                assert name == "A" or attempt > 0
                break
            assert name == "B" and response["status"] == "BLOCKED" and response.get("reason") == (
                "invalid input: DESK_CONTRACT_REVIEW_CHANGED"), (name, response["status"], response.get("reason"))
            observed = call(dict(action="STATUS", grant_id=grant_id, grant_generation=3, desktop_commands=[request]))
            assert observed["status"] == "OK" and not observed["receipts"]
            observed = status()
            assert observed["capital"]["grant"] == dict(opening, grant_generation=3)
            assert [c["strategy_id"] for c in observed["capital"]["contracts"]] == ["A"]
            assert [w["strategy_id"] for w in observed["workers"]] == ["A"]
            assert revision(observed) > review["financial_revision"]
            funds(observed)
            print("PASS stale B activation refused without a receipt, reviewing again", flush=True)
        else:
            raise AssertionError("No stable activation review window")
        active = wait_for(status, lambda row: name in workers(row))
        print("PASS active", name, "PID", workers(active)[name], "activation revision",
              review["financial_revision"], flush=True)

    initial = ready()
    pids = workers(initial)
    paths = launches()
    assert len(paths) == len(set(pids.values())) == len(pids) == len(initial["workers"]) == 2
    contracts = {c["strategy_id"]: c for c in initial["capital"]["contracts"]}
    assert contracts == {k: dict(row["contract"], grant_id=grant_id, grant_generation=3)
                         for k, row in commands.items()}
    funds(initial)
    print("PASS generation 3 with two ready native Workers, 8400 + 800 + 800, zero orders", flush=True)

    def unchanged(row, *, held=False):
        assert workers(row) == pids and len(row["workers"]) == 2 and launches() == paths
        assert {c["strategy_id"]: c for c in row["capital"]["contracts"]} == contracts
        assert not row["capital"]["grant_expired"]
        funds(row, held=held)

    def context(row):
        return dict(lane=out, cli=runtime, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", status=row, now_ms=time.time_ns() // 1_000_000,
                    operator=True, call=call)

    history = []
    prior = initial["capital"]["grant"]
    baseline = events()
    for extra in (0, 1, 86_400_000):
        before = ready()
        unchanged(before)
        assert before["capital"]["grant"] == prior
        ctx = context(before)
        new_expiry = prior["expires_at_ms"] + extra
        action = dict(action="renew", expires_at_ms=str(new_expiry))
        extension, changes = funding_actions.build(ctx, action, f"worker-term-{extra}", prior["expires_at_ms"])
        if not extra:
            assert extension["operation"] == changes["operation"] == "UNCHANGED"
            assert "request" not in extension and events() == baseline
            continue
        assert extension["operation"] == changes["operation"] == "EXTEND_GRANT"
        held = concurrent_manual and extra == 1
        if held:
            # Retain this exact review through the manual reservation. Neither
            # the Grant digest nor the authority generation may change.
            from check_desk_mixed_grants import manual_events, place_manual
            manual, verify_manual, cancel_manual = place_manual(out, peer, control, runtime, svc, "8400")
            advanced = ready()
            assert advanced["capital"]["grant"] == prior
        else:
            advanced = wait_for(status, lambda r: revision(r) > revision(before), seconds=6)
        unchanged(advanced, held=held)
        assert advanced["grant_extension_review"] == before["grant_extension_review"]
        record = dict(plan=extension, input=action)
        lose_reply(lambda row: funding_actions.submit(ctx, row), extension)
        result = funding_bridge._lookup(ctx, record)
        assert result["status"] == "DURABLE", result.get("status")
        assert funding_actions.submit(ctx, extension) == result
        after = ready()
        unchanged(after, held=held)
        effect = result["receipt"]["effect"]
        assert effect["grant_extension"] == extension["request"]
        assert revision(before) < revision(advanced) <= effect["financial_revision_before"]
        assert effect["financial_revision_before"] < effect["financial_revision_after"] <= revision(after)
        prior = dict(prior, expires_at_ms=new_expiry)
        assert after["capital"]["grant"] == prior
        history.append((record, result))
        actual = events()
        assert actual[:len(baseline)] == baseline
        new = actual[len(baseline):]
        assert len(new) == 2 * len(history)
        for index, (_, reply) in enumerate(history):
            verify_extension(new[2 * index], new[2 * index + 1], reply["receipt"])
        if held:
            verify_manual(True)
            cancel_manual()
            released = ready()
            unchanged(released)
            assert released["capital"]["grant"] == prior and revision(released) > revision(after)
            with closing(db.cursor()) as cursor:
                cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                    WHERE stream_id=%s AND event_type IN
                    ('ORDER_INSTALLED','ORDER_ACKNOWLEDGED','ORDER_TERMINAL','FILL_APPLIED')
                    ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
                orders = [row for (row,) in cursor.fetchall()]
            placed, terminal = manual_events(orders, manual)
            acknowledged = next(e for e in orders if e["type"] == "ORDER_ACKNOWLEDGED"
                                and e["order_ref"] == manual["id"] and e["payload"]["state"] == "ACKED")
            intent, proof = new
            assert (placed["sequence"] < acknowledged["sequence"] < intent["sequence"]
                    < proof["sequence"] < terminal["sequence"])
            assert revision(before) < acknowledged["financial_revision"] <= revision(advanced)
            assert placed["payload"]["auth_generation"] == extension["request"]["auth_generation"]
            assert terminal["payload"]["released"] == "10.1101"
            print("PASS original review survived manual GTC, 8389.8899 free + 10.1101 held,",
                  "one POST and one DELETE, both Workers and 800 + 800 unchanged", flush=True)
        print("PASS extension", extra, "ms, original receipt, both PIDs and both contract deadlines unchanged", flush=True)

    # Observe A reach its own deadline while B and the longer grant stay active.
    deadline = contracts["A"]["expires_at_ms"]
    assert time.time_ns() // 1_000_000 < deadline
    def closed(row):
        return (row["capital"]["projection"] == "DURABLE"
                and {b["strategy_id"]: b["revolving"]["closed_contract_generation"]
                     for b in row["capital"]["allocations"]} == {"A": 1, "B": 0})

    def sample():
        row = status()
        assert workers(row).get("B") == pids["B"] and launches() == paths and not unexpected_writes()
        return row

    remaining = (deadline - time.time_ns() // 1_000_000) / 1000
    if remaining > 2:
        time.sleep(remaining - 2)
    expired = wait_for(sample, lambda row: closed(row) and len(row["workers"]) == 1)
    assert expired["capital"]["grant"] == prior and not expired["capital"]["grant_expired"]
    funds(expired)
    stream = events()
    elapsed, = [e["payload"] for e in stream if e["payload"]["schema"] == "myrmeon-desk-contract-expired/1"]
    assert elapsed["strategy_id"] == "A" and elapsed["contract_id"] == contracts["A"]["contract_id"]
    assert elapsed["expires_at_ms"] == deadline <= elapsed["authority_time_ms"]
    print("PASS A expired at its independent deadline, B retained its PID and both allocations remain", flush=True)

    def inspect(_):
        restored = ready()
        assert restored["capital"]["grant"] == prior and closed(restored)
        assert not restored["workers"] and launches() == paths
        assert {c["strategy_id"]: c for c in restored["capital"]["contracts"]} == contracts
        funds(restored)
        for record, receipt in history:
            assert funding_bridge._lookup(context(restored), record) == receipt
        assert events() == stream and not unexpected_writes()
        if concurrent_manual:
            verify_manual(False)
            print("PASS post-STOP recovery preserved cancellation, closure and both receipts without new writes",
                  flush=True)
        else:
            print("PASS post-STOP recovery preserved closure and both receipts without a Worker relaunch or order", flush=True)

    cold_recovery(out, bins, proc, control, lambda: write_feed(out, "SPOT", None, 1000, lead=8, tail=240),
                  unexpected_writes, delayed=False, after_recovery=inspect)
