"""Real Spot takeover on the disposable check_desk_funding.py --scenario takeover lane."""
from decimal import Decimal
import time
from unittest.mock import patch

from check_desk_extension import operator_runtime, verify_extension
from check_owner_reuse import witness
from check_personal_resume import cold_recovery
from check_supervised_execution import EXE, cli, write_feed
from check_supervised_retirement import wait_for


def _buy_lot(out, svc, control, runtime):
    # Static opening inventory has no fill reference. Establish exactly one
    # transferable FIFO lot with the isolated native peer before the takeover.
    state = control("--config", str(out / "control.json"), "--action", "status")
    key = "takeover-setup"
    intent = dict(kind="SINGLE_EXECUTION", execution_id=key, fee_upper_bps=svc["fee_bps"],
                  execution=dict(base="BTC", quote="USDT"), max_order="12",
                  order=dict(side="BUY", order_type="LIMIT", time_in_force="IOC", quantity="0.1", price="101"))
    terms = runtime.personal_terms(intent, svc["domain"], time.time_ns() + 45_000_000_000, state["auth_generation"])
    review = wait_for(lambda: runtime.personal_control(out, "PREVIEW", key, terms=terms), lambda r: r["allowed"])
    assert review["review_sha256"] == runtime._desk_digest(terms) and review["available"] == "9200"
    runtime.personal_control(out, "SUBMIT", key, terms=terms, review_sha256=review["review_sha256"])
    result = wait_for(lambda: runtime.personal_control(out, "STATUS", key),
                      lambda r: r["state"] in {"FILLED", "REJECTED", "PROVEN_NOT_SENT"})
    assert result["state"] == "FILLED" and not result["funds_reserved"], result["state"]
    order, = result["orders"]
    assert order["filled"] == "0.1"


def exercise_takeover(out, peer, proc, control, bins, db, svc, call, status, check,
                      funded, lose_reply, must_reject, *, stale_transfer=False):
    if not __debug__:
        raise RuntimeError("The controlled takeover fixture requires Python assertions")
    runtime = operator_runtime(out, svc, control)
    import contract_funding
    import funding_bridge as bridge

    assert svc["venue"]["addr"] == peer.address
    assert (svc["domain"]["product"], svc["domain"]["instrument"], svc["base"], svc["quote"]) == (
        "SPOT", "BTCUSDT", "BTC", "USDT")
    assert not peer.submitted and not peer.orders and check(800) == funded
    prior = funded["grant"]
    assert prior["grant_generation"] == 1 and prior["principal_source"]["strategies_by_task"]["trend"] == ["A", "B"]
    with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
        _buy_lot(out, svc, control, runtime)
    client, = peer.submitted
    order, (trade,) = peer.orders[client]
    assert order["side"] == "BUY" and order["status"] == "FILLED" and trade["commissionAsset"] == "USDT"
    quantity, wallet, _ = peer.balances()
    assert quantity == Decimal("0.1") and wallet == Decimal("10000") - quantity * 101 - Decimal(trade["commission"])

    def extra_orders():
        with peer.lock:
            return (peer.submitted != {client} or set(peer.orders) != {client}
                    or sum(t["method"] == "POST" for t in peer.tape) != 1)

    def snapshot(principal=800):
        row = wait_for(status, lambda s: "grant_extension_review" in s
                       and s["capital"]["source_balance"]["funding_evidence_ready"], seconds=20)
        cap = row["capital"]
        assert cap["projection"] == "DURABLE" and not cap["grant_expired"] and not cap["pending"]
        assert not row["workers"] and not cap["contracts"] and not extra_orders()
        source = cap["source_balance"]
        assert source["reserved"] == source["settlement_due"] == "0"
        assert cap["allocated_principal"] == str(principal) and cap["remaining_principal"] == str(3000 - principal)
        assert cap["task_remaining"] == {"trend": str(2000 - principal)}
        assert Decimal(source["free"]) + sum(Decimal(b["free_cash"]) for b in cap["allocations"]) == wallet
        assert peer.balances()[:2] == (quantity, wallet)
        return dict(lane=out, cli=runtime, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", status=row, now_ms=time.time_ns() // 1_000_000,
                    operator=True, call=call)

    def inventory(ctx, expected):
        cap = ctx["status"]["capital"]
        row = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))
        assert row["status"] == "OK"
        assert row["inventory"] == dict(instrument="BTCUSDT", asset="BTC", free_by_strategy=expected,
                                        financial_revision=cap["source_balance"]["financial_revision"])
        assert sum(map(Decimal, expected.values())) == quantity

    before = snapshot()
    original = before["status"]["capital"]
    assert original["grant"] == prior
    inventory(before, {"desk-tickets": "0.1", "A": "0"})
    print("PASS one loopback setup buy, verified Manual 0.1 BTC and A 800 USDT", flush=True)
    deadline = prior["expires_at_ms"] + 60_000
    intent = dict(position_transfer=dict(sources=[dict(source="desk-tickets", quantity="0.06")]))
    with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
        grant, allocation, first = contract_funding._positions(
            runtime, before, out, intent, before["status"], "B", "BTCUSDT", "b", prior["credential_binding"], deadline)
    assert grant == dict(prior, expires_at_ms=deadline)
    assert first["extension"]["contracts"] == [] and "replacement" not in first
    extension = bridge._review(before, first["review_id"])
    request = extension["plan"]["request"]
    assert request["action"] == "EXTEND_GRANT" and request["grant_generation"] == 1
    assert request["previous_expires_at_ms"] == prior["expires_at_ms"] and request["expires_at_ms"] == deadline
    must_reject(call, request)
    if stale_transfer:
        # Discard only the native extension reply. The saved bridge attempt must
        # survive and identify the original receipt before any transfer review.
        native = runtime.native
        dispatched = []

        def lose_extension(binary, category, verb, *, request):
            # Count before validation. The bridge converts dispatch errors to
            # UNKNOWN, so the outer assertion must also see a second attempt.
            dispatched.append(request)
            assert len(dispatched) == 1 and verb == "extend" and request["request"] == extension["plan"]["request"]
            lose_reply(lambda data: native(binary, category, verb, request=data), request)
            raise TimeoutError("synthetic lost extension reply")

        with patch.object(runtime, "native", lose_extension):
            lost = bridge._confirm(snapshot(), first["review_id"], first["digest"])
        assert lost["stage"] == "UNKNOWN" and len(dispatched) == 1, lost
        confirmed = bridge._status(snapshot(), first["review_id"])
    else:
        confirmed = bridge._confirm(snapshot(), first["review_id"], first["digest"])
    assert confirmed["stage"] == "DURABLE", confirmed
    extended = snapshot()
    installed = extended["status"]["capital"]
    assert installed["grant"] == grant
    inventory(extended, {"desk-tickets": "0.1", "A": "0"})
    receipt = bridge._lookup(extended, extension)
    assert receipt["status"] == "DURABLE"
    effect = receipt["receipt"]["effect"]
    revision = contract_funding._renewal_revision(extended, first, allocation)
    assert effect["grant_extension"] == request
    assert effect["financial_revision_before"] == original["source_balance"]["financial_revision"]
    assert revision == effect["financial_revision_after"] == installed["source_balance"]["financial_revision"]
    assert revision > effect["financial_revision_before"]
    print("PASS 60-second extension, verified original receipt revisions", effect["financial_revision_before"],
          revision, flush=True)

    transfer = bridge._preview(extended, dict(allocation, financial_revision=str(revision)))
    review = bridge._review(extended, transfer["review_id"])
    command = review["plan"]["request"]
    sources = [dict(source_strategy="desk-tickets", quantity="0.06")]
    assert command == dict(action="TRANSFER_POSITION", command_id=transfer["review_id"], grant_id=grant["grant_id"],
                           grant_generation=1, task_id="trend", allocation_id="book-b", strategy_id="B",
                           instrument="BTCUSDT", asset="BTC", sources=sources, financial_revision=revision)
    attempts = []

    if stale_transfer:
        def change_after_review(payload):
            if payload["action"] != "CONFIRM_PRINCIPAL":
                return call(payload)
            attempts.append(payload)
            assert len(attempts) == 1 and payload["command"] == command
            topup = cli["desk_principal_plan"](svc, status(), command_id="independent-a", action="ADD_PRINCIPAL",
                                               allocation_id="a", amount="50")
            posted = call(cli["desk_principal_confirmation"](topup, topup["review_sha256"]))
            assert posted["status"] == "DURABLE"
            updated = snapshot(850)
            assert updated["status"]["capital"]["source_balance"]["financial_revision"] > revision
            assert contract_funding._renewal_revision(updated, first, allocation) is None
            reply = call(payload)
            assert reply["status"] == "BLOCKED" and reply.get("reason") == (
                "invalid input: DESK_PRINCIPAL_REVIEW_CHANGED"), (reply["status"], reply.get("reason"))
            return reply

        result = bridge._confirm(dict(snapshot(), call=change_after_review), transfer["review_id"], transfer["digest"])
        assert result["stage"] == "REJECTED" and len(attempts) == 1, result
        latest = snapshot(850)
        assert latest["status"]["capital"]["grant"] == grant
        book, = latest["status"]["capital"]["allocations"]
        assert book["strategy_id"] == "A" and book["managed_principal"] == book["free_cash"] == "850"
        assert bridge._lookup(latest, extension) == receipt
        inventory(latest, {"desk-tickets": "0.1", "A": "0"})
        lookup = call(dict(action="STATUS", grant_id=grant["grant_id"], grant_generation=1, desktop_commands=[command]))
        assert lookup["status"] == "OK" and not lookup["receipts"]
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s AND event_type='CAPITAL_MANAGEMENT_INSTALLED'
            ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
        changes = [e for (e,) in cursor.fetchall()]
        assert len(changes) == 5 and changes[-1]["payload"]["command"]["command_id"] == "independent-a"
        assert [e["payload"]["command"]["action"] for e in changes[:3] + changes[4:]] == [
            "AUTHORIZE", "ALLOCATE", "EXTEND_GRANT", "ADD_PRINCIPAL"]
        verify_extension(changes[2], changes[3], receipt["receipt"])
        assert len(dispatched) == len(attempts) == 1 and not extra_orders()
        print("PASS lost renewal resolved, independent A top-up retained, stale transfer refused, no BTC moved",
              flush=True)
        return

    def interrupted(payload):
        if payload["action"] != "CONFIRM_PRINCIPAL":
            return call(payload)
        attempts.append(payload)
        assert len(attempts) == 1 and payload["command"] == command
        lose_reply(call, payload)
        raise TimeoutError("synthetic lost transfer reply")

    lost = bridge._confirm(dict(snapshot(), call=interrupted), transfer["review_id"], transfer["digest"])
    assert lost["stage"] == "UNKNOWN" and lost["message"] == "TRANSFER_UNVERIFIED" and len(attempts) == 1, lost
    # Keep UNKNOWN through the entire restart. Resolve the original attempt only
    # against the next owner, with a fresh read of the persisted review.
    print("PASS transfer response suppressed, no receipt lookup before STOP", flush=True)
    def inspect(_):
        after = snapshot()
        assert bridge._review(after, transfer["review_id"]) == review
        observed = contract_funding._attempted_transfer(after, first, allocation, transfer)
        assert observed["stage"] == "DURABLE" and observed["command_ids"] == [command["command_id"]], observed
        recovered = bridge._lookup(after, review)
        assert recovered["status"] == "DURABLE"
        assert recovered["receipt"]["effect"]["position_transfer"] == dict(
            instrument="BTCUSDT", asset="BTC", quantity="0.06", destination_strategy="B",
            destination_allocation_id="book-b", sources=sources)

        def receipts(ctx):
            assert bridge._lookup(ctx, extension) == receipt
            assert bridge._lookup(ctx, review) == recovered
            assert contract_funding._attempted_transfer(ctx, first, allocation, transfer) == observed

        def verify(ctx):
            receipts(ctx)
            cap = ctx["status"]["capital"]
            assert cap["grant"] == grant and cap["source_balance"]["financial_revision"] > revision
            inventory(ctx, {"desk-tickets": "0.04", "A": "0", "B": "0.06"})
            books = {b["strategy_id"]: b for b in cap["allocations"]}
            assert len(cap["allocations"]) == 2
            assert books["A"]["free_cash"] == books["A"]["managed_principal"] == "800"
            assert books["B"]["free_cash"] == books["B"]["managed_principal"] == "0"
            cursor = db.cursor()
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                WHERE stream_id=%s AND event_type IN ('FILL_APPLIED','CAPITAL_MANAGEMENT_INSTALLED')
                ORDER BY epoch, sequence""", ("domain:" + svc["domain"]["domain_id"],))
            events = [event for (event,) in cursor.fetchall()]
            fill, = [e["payload"]["report"] for e in events if e["type"] == "FILL_APPLIED"]
            assert fill["client_order_id"] == client and int(fill["native_trade_id"]) == trade["id"]
            assert Decimal(fill["qty"]) == quantity and fill["fee_asset"] == "USDT"
            assert Decimal(fill["price"]) * quantity + Decimal(fill["fee"]) + wallet == Decimal("10000")
            changes = [e for e in events if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
            assert len(changes) == 5
            assert [e["payload"]["command"]["action"] for e in changes[:3] + changes[4:]] == [
                "AUTHORIZE", "ALLOCATE", "EXTEND_GRANT", "TRANSFER_POSITION"]
            verify_extension(changes[2], changes[3], receipt["receipt"])
            for event, expected, reply in ((changes[2], request, receipt), (changes[4], command, recovered)):
                proof = reply["receipt"]
                assert event["event_id"] == proof["event_id"] and event["payload"]["command"] == expected
                assert proof["command_digest"] == runtime._desk_digest(expected)
                assert event["payload"]["effect"] == proof["effect"]
            assert len(attempts) == 1 and not extra_orders()

        verify(after)
        print("PASS lost transfer reply, original receipt, one PostgreSQL transfer, 0.04 + 0.06 BTC, zero new orders",
              flush=True)

    def stopped():
        assert "grant_extension_review" not in status()
        assert bridge._lookup(extended, extension) == receipt

    def refresh():
        witness(out, svc, peer)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)

    cold_recovery(out, bins, proc, control, refresh, extra_orders, delayed=False, after_stop=stopped,
                  after_recovery=inspect)
    print("PASS durable STOP and cold recovery, unchanged receipts, cash and BTC, one setup order only", flush=True)
