"""Exercise private renewal rules against a disposable controlled Spot owner and Journal."""
from contextlib import closing
import re
import subprocess
import time
from unittest.mock import patch
import uuid

from check_desk_extension import operator_runtime, verify_extension
from check_supervised_retirement import wait_for


def now_ms():
    return time.time_ns() // 1_000_000


def _occurrence_command(cli, rule, proof, result, *, expected_status="EXTENDED"):
    prior = proof["previous_expires_at_ms"]
    deadline = prior + rule["duration_ms"]
    assert result["status"] == expected_status and result["prior_expiry_ms"] == deadline
    assert result["rule"] == rule
    command = result["last_command"]
    identity = "ar-" + cli._desk_digest(dict(rule=rule, prior_expiry=prior))
    expected = {k: v for k, v in proof.items() if k != "grant_sha256"}
    assert command == dict(expected, action="EXTEND_GRANT", command_id=identity, expires_at_ms=deadline)
    return command


def _verify_receipts(db, svc, call, rule, commands):
    with closing(db.cursor()) as cursor:
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            AND payload->'payload'->>'schema' LIKE 'myrmeon-grant-extension%%'
            ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
        events = [event for (event,) in cursor.fetchall()]
    assert len(events) == 2 * len(commands)
    for command, intent, confirmation in zip(commands, events[::2], events[1::2], strict=True):
        lookup = call(dict(action="STATUS", grant_id=rule["grant_id"], grant_generation=1,
                           desktop_commands=[command]))
        receipt, = lookup["receipts"]
        assert lookup["status"] == "OK" and receipt["status"] == "DURABLE"
        assert receipt["receipt"]["effect"]["grant_extension"] == command
        assert receipt["receipt"]["effect"]["credits"] == []
        verify_extension(intent, confirmation, receipt["receipt"])
        prior = command["previous_expires_at_ms"]
        assert prior - rule["lead_ms"] <= intent["payload"]["authority_time_ms"] < prior


def exercise_renewal(out, peer, control, db, svc, member, call, status, approve, must_reject, boundary=None):
    if not __debug__:
        raise RuntimeError("Controlled renewal verification requires Python assertions")
    cli = operator_runtime(out, svc, control)
    from funding_actions import extension_proof

    assert svc["venue"]["addr"] == peer.address and svc["domain"]["product"] == "SPOT"
    assert svc["capital"]["cap"] == "10000" and member["principal"] == "private-operator"

    def snapshot():
        row = wait_for(status, lambda s: s["capital"]["projection"] == "DURABLE"
                       and s["capital"]["source_balance"]["funding_evidence_ready"]
                       and "grant_extension_review" in s, seconds=20)
        cap = row["capital"]
        assert row["status"] == "OK" and not cap["grant_expired"] and not cap["grant"]["revoked"]
        assert cap["pending"] is None and not cap["contracts"] and not row["workers"]
        assert not peer.submitted and not peer.orders
        return row

    def renewal(request, *, pending=False):
        # Every call runs a new CLI process against the same isolated operator store.
        result = control("capital", "renewal", data=dict(member, request=request))
        assert re.fullmatch(r"[0-9a-f]{64}", result["revision"])
        assert result["pending"] is pending, result["status"]
        return result

    def rule_status(*, pending=False):
        return renewal(dict(action="RENEWAL_STATUS"), pending=pending)

    twice = boundary == "two-occurrences"
    initial = status()
    now = now_ms()
    expiry = now + (17_000 if twice else 60_000)
    terms = dict(grant_id="desk-renew", principal_limit="1600", instruments=["BTCUSDT"],
                 tasks=dict(trend=dict(max_principal="800", allow_additional_principal=False,
                                       strategies=["A"], allow_rotation=False)))
    plan = cli.desk_authorization_plan(svc, initial, command_id="first-grant", now_ms=now,
                                       expires_at_ms=expiry, terms=terms)
    approve(plan)
    draw = cli.desk_principal_plan(svc, snapshot(), action="ALLOCATE", command_id="draw-a",
                                   allocation_id="a", task_id="trend", strategy_id="A",
                                   amount="800", allow_additional_principal=False)
    paid = call(cli.desk_principal_confirmation(draw, draw["review_sha256"]))
    assert paid["status"] == "DURABLE"
    funded = snapshot()
    original = funded["capital"]["grant"]
    assert original["grant_generation"] == 1 and original["principal_limit"] == "1600"
    assert original["principal_source"]["strategies_by_task"] == {"trend": ["A"]}
    revision = funded["capital"]["source_balance"]["financial_revision"]

    def check(row, deadline, expected_revision):
        cap = row["capital"]
        assert cap["grant"] == dict(original, expires_at_ms=deadline)
        assert cap["allocated_principal"] == cap["remaining_principal"] == "800"
        assert cap["task_remaining"] == {"trend": "0"}
        book, = cap["allocations"]
        assert book["strategy_id"] == "A" and book["allocation_id"] == "a" and book["task_id"] == "trend"
        assert book["managed_principal"] == book["free_cash"] == "800"
        source = cap["source_balance"]
        assert source["free"] == "9200" and source["reserved"] == source["settlement_due"] == "0"
        assert source["financial_revision"] == expected_revision

    check(funded, expiry, revision)
    disabled = rule_status()
    assert disabled["status"] == "DISABLED" and disabled["rule"] is None
    # Short terms leave room for the five-second account observation between
    # occurrences. Other cases reserve eight seconds for the explicit early tick.
    due = expiry - 6_000 if twice else now_ms() + 8_000
    duration = 6_750 if twice else 60_000
    assert 0 < expiry - due < duration, "Fixture ran out of time before renewal review"
    proof = extension_proof(cli, funded)
    assert proof is not None
    rule = dict(proof, rule_id=uuid.uuid4().hex, lead_ms=expiry - due,
                duration_ms=duration, end_ms=expiry + 2 * duration)
    opt_in = dict(action="RENEWAL_SET", revision=disabled["revision"], rule=rule)
    active = renewal(opt_in)
    assert active["status"] == "ACTIVE" and active["revision"] != disabled["revision"]
    assert active["rule"] == rule and active["prior_expiry_ms"] == expiry
    watch = dict(action="RENEWAL_WATCH", rule_id=rule["rule_id"], max_occurrences=1)
    if twice:
        # A slow opening may already be in the first window. A fast opening
        # must leave enough of the CLI's 12-second timeout for IPC and commit.
        wait_for(now_ms, lambda t: t >= due - 5_000, seconds=10)
        commands = []
        row = funded
        for number in (1, 2):
            review = extension_proof(cli, row)
            assert review is not None and review["previous_expires_at_ms"] == expiry + (number - 1) * duration
            extended = renewal(watch)
            commands.append(_occurrence_command(cli, rule, review, extended))
            # A fresh control process must read the committed cursor and the
            # original opt-in, even though the owner review changes each time.
            assert rule_status() == dict(extended, status="ACTIVE")
            row = snapshot()
            check(row, expiry + number * duration, revision + number)
        first, second = commands
        assert first["command_id"] != second["command_id"]
        assert first["reviewed_grant_digest"] != second["reviewed_grant_digest"]
        assert second["expires_at_ms"] == rule["end_ms"]
        # Let another watcher reach the third window. The end cap must stop it
        # while the Grant is still eligible, with no new pending command.
        inactive = renewal(watch)
        assert now_ms() >= rule["end_ms"] - rule["lead_ms"]
        assert inactive == dict(extended, status="INACTIVE")
        check(snapshot(), rule["end_ms"], revision + 2)
        _verify_receipts(db, svc, call, rule, commands)
        assert not peer.submitted and not peer.orders
        print("PASS two watcher processes, one rule, two confirmed PostgreSQL extensions, "
              "third watcher inactive at the end cap, generation 1, desk 9200, A 800, zero orders", flush=True)
        return

    tick = dict(action="RENEWAL_TICK", rule_id=rule["rule_id"])
    early = renewal(tick)
    assert early["status"] == "EARLY" and early["prior_expiry_ms"] == expiry
    check(snapshot(), expiry, revision)
    print("PASS default disabled, separate opt-in and early tick, deadline and funds unchanged", flush=True)

    if boundary:
        cut = "after-receipt" if boundary in {"after-receipt", "cancel-after-receipt"} else "before-ipc"
        output = subprocess.check_output

        def interrupt(args, **kwargs):
            assert list(args[1:]) == ["capital", "renewal"]
            kwargs["env"] = dict(kwargs["env"], MYRMEON_TEST_RENEWAL_CUT=cut)
            return output(args, **kwargs)

        with patch.object(subprocess, "check_output", interrupt):
            try:
                renewal(watch)
            except subprocess.CalledProcessError as error:
                assert error.returncode == (87 if cut == "after-receipt" else 86)
            else:
                raise AssertionError("Watcher survived its requested interruption")
        pending = rule_status(pending=True)
        assert pending["status"] == "PENDING" and pending["prior_expiry_ms"] == expiry
        if boundary in {"cancel-pending", "stop-pending", "cancel-after-receipt"}:
            if boundary == "stop-pending":
                ack = control("--config", member["control_config"], "--action", "stop",
                              "--command-id", uuid.uuid4().hex, "--reason", "renewal stop test")
                assert ack["durable_ack"] and ack["memory_gate_closed"]
                must_reject(renewal, tick)
            cancelled = renewal(dict(action="RENEWAL_CANCEL", rule_id=rule["rule_id"],
                                     revision=pending["revision"]), pending=True)
            assert cancelled["status"] == "CANCELLED" and cancelled["revision"] != pending["revision"]
            assert rule_status(pending=True) == cancelled
            assert renewal(tick, pending=True) == cancelled
            if boundary == "cancel-after-receipt":
                # Withdrawal must survive discovery of a pre-existing receipt.
                # Only explicit reconciliation may consume the pending record.
                reconcile = dict(action="RENEWAL_RECONCILE", rule_id=rule["rule_id"],
                                 revision=cancelled["revision"])
                must_reject(renewal, dict(reconcile, revision=pending["revision"]))
                assert rule_status(pending=True) == cancelled
                resolved = renewal(reconcile)
                assert resolved["revision"] != cancelled["revision"]
                command = _occurrence_command(cli, rule, proof, resolved, expected_status="CANCELLED")
                assert rule_status() == resolved
                for _ in range(2):
                    assert renewal(tick) == resolved
                check(snapshot(), expiry + duration, revision + 1)
                _verify_receipts(db, svc, call, rule, [command])
                assert not peer.submitted and not peer.orders
                print("PASS stale reconciliation refused, original receipt reconciled under cancellation, "
                      "one confirmed PostgreSQL extension, desk 9200, A 800, zero orders", flush=True)
                return
            if boundary == "cancel-pending":
                # Missing receipts cannot prove that nothing was sent.
                query = dict(action="RENEWAL_RECONCILE", rule_id=rule["rule_id"],
                             revision=cancelled["revision"])
                for _ in range(2):
                    assert renewal(query, pending=True) == cancelled
                # A fresh review and the current cancellation revision cannot
                # authorize overwriting an unresolved occurrence.
                fresh = extension_proof(cli, snapshot())
                assert fresh is not None and fresh["previous_expires_at_ms"] == expiry
                replacement = dict(rule, **fresh, rule_id=uuid.uuid4().hex)
                must_reject(renewal, dict(opt_in, rule=replacement, revision=cancelled["revision"]))
                assert rule_status(pending=True) == cancelled
                print("PASS unresolved cancelled occurrence blocked a fresh replacement rule", flush=True)
            check(status(), expiry, revision)
            with closing(db.cursor()) as cursor:
                cursor.execute("""SELECT count(*) FROM myrmeon_journal.journal_events
                    WHERE stream_id=%s AND payload->'payload'->>'schema' LIKE 'myrmeon-grant-extension%%'""",
                    ("domain:" + svc["domain"]["domain_id"],))
                assert cursor.fetchone()[0] == 0
            assert not peer.submitted and not peer.orders
            print("PASS", boundary, "no extension after interruption, unchanged money and zero orders", flush=True)
            return
        print("PASS persisted pending occurrence after watcher interruption", cut, flush=True)
        extended = renewal(tick)
    else:
        extended = renewal(watch)
    deadline = expiry + duration
    command = _occurrence_command(cli, rule, proof, extended)
    # The confirmation changes the financial revision. The next review
    # requires a fresh owner observation even before the next window opens.
    check(snapshot(), deadline, revision + 1)
    retry = renewal(tick)
    assert retry["status"] == "EARLY" and retry["prior_expiry_ms"] == deadline
    current = rule_status()
    assert current["status"] == "ACTIVE" and current["rule"] == rule and current["prior_expiry_ms"] == deadline
    cancelled = renewal(dict(action="RENEWAL_CANCEL", rule_id=rule["rule_id"], revision=current["revision"]))
    assert cancelled["status"] == "CANCELLED" and cancelled["revision"] != current["revision"]
    assert renewal(tick)["status"] == "CANCELLED"
    must_reject(renewal, opt_in)
    final = snapshot()
    check(final, deadline, revision + 1)
    # Also retry with otherwise current evidence, isolating the stale revision
    # from the old deadline and the already-used rule identifier.
    fresh = extension_proof(cli, final)
    assert fresh is not None
    replacement = dict(rule, **fresh, rule_id=uuid.uuid4().hex)
    must_reject(renewal, dict(opt_in, rule=replacement, revision=current["revision"]))
    assert rule_status()["status"] == "CANCELLED"

    _verify_receipts(db, svc, call, rule, [command])
    assert not peer.submitted and not peer.orders
    print("PASS one confirmed PostgreSQL extension, retry, cancellation, stale review refused, "
          "generation 1, desk 9200, A 800, zero orders", flush=True)
