"""Isolated Spot Desk transfer under the original grant, followed by terminal revocation."""
from contextlib import closing
from decimal import Decimal
import json
import time
from unittest.mock import patch

from check_desk_extension import operator_runtime
from check_desk_takeover import _buy_lot
from check_desk_task_addition import _proof
from check_owner_reuse import witness
from check_personal_resume import cold_recovery
from check_supervised_execution import EXE, cli, write_feed
from check_supervised_retirement import wait_for


def _reviewed_position_exit(runtime, out, svc, control, call, revision):
    """Exercise the funding adapter on the prepared synthetic private lane."""
    import funding_bridge
    import funding_view

    posts = []

    def operator(binary, group, verb, *, request):
        assert (binary, group, verb) == ("myrmeon-control", "capital", "exit-position")
        assert request["service_config"] == str(out / "service.json")
        assert request["control_config"] == str(out / "control.json")
        assert (request["account_id"], request["asset"], request["principal"]) == (
            svc["domain"]["account"], "USDT", "private-operator")
        assert not posts
        result = control(group, verb, data=request)
        assert result["status"] == "OK", result
        posts.append((request["request"], result["members"][0]["reply"]))
        return result

    def current():
        snapshot = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))
        return dict(lane=out, cli=runtime, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", operator=True, status=snapshot, call=call,
                    now_ms=time.time_ns() // 1_000_000)

    with patch.object(runtime, "native", operator):
        ctx = current()
        view = funding_view.project(ctx)
        assert view["stage"] == "READY" and view["revision"] == str(revision), view
        source, = [b for b in view["books"] if "exit_position" in b["allowed_actions"]]
        assert source["allocation_id"] == "book-b" and source["exit_position"] == dict(
            asset="BTC", instrument="BTCUSDT", available="0.06", financial_revision=str(revision))
        data = dict(action="exit_position", allocation_id="book-b", instrument="BTCUSDT", asset="BTC",
                    quantity="0.02", financial_revision=str(revision))
        funding_bridge._validate(data)
        preview = funding_bridge._preview(ctx, data)
        assert not posts and preview["changes"] == dict(
            strategy_id="B", allocation_id="book-b", asset="BTC", instrument="BTCUSDT", quantity="0.02",
            available_before="0.06", available_after="0.04", desk_before="0.04", desk_after="0.06",
            financial_revision=str(revision))
        ref = preview["review_id"], preview["digest"]
        confirmed = funding_bridge._confirm(current(), *ref)
        assert confirmed["stage"] == "DURABLE" and confirmed["command_ids"] == [ref[0]], confirmed
        assert funding_bridge._confirm(current(), *ref)["stage"] == "DURABLE"
        post, = posts
        assert post[0]["command_id"] == ref[0]
        print("PASS funding adapter reviewed the source and Manual, confirmed once", preview["changes"], flush=True)
        return post


def exercise_transfer_revoke(out, peer, proc, control, bins, db, svc, call, status, check,
                             funded, lose_reply, must_reject, *, revoke, transfer_depth, observer=None, exit_position=None):
    if not __debug__:
        raise RuntimeError("The controlled transfer fixture requires Python assertions")
    runtime = operator_runtime(out, svc, control)
    domain = svc["domain"]
    assert svc["venue"]["addr"] == peer.address and (domain["product"], domain["instrument"],
                                                     svc["base"], svc["quote"]) == ("SPOT", "BTCUSDT", "BTC", "USDT")
    assert not peer.orders and not peer.submitted and check(800) == funded
    grant = funded["grant"]
    assert not grant["revoked"] and grant["grant_generation"] == 1
    assert grant["principal_source"]["strategies_by_task"] == {"trend": ["A", "B"]}
    identity = dict(grant_id=grant["grant_id"], grant_generation=1)
    returned = False
    assert not (exit_position and observer)
    stream = "domain:" + domain["domain_id"]
    replacement = observer.replacement if observer else None
    if replacement:
        replacement.bind(out, peer, stream, svc, control)

    def journal():
        with closing(db.cursor()) as cursor:
            cursor.execute("""SELECT epoch, sequence, event_id, event_type, financial_revision, payload
                                FROM myrmeon_journal.journal_events
                               WHERE stream_id=%s ORDER BY epoch, sequence""", (stream,))
            rows = []
            for epoch, seq, event_id, kind, revision, event in cursor.fetchall():
                assert seq == len(rows) + 1 == event["sequence"]
                assert epoch == event["stream_epoch"] and kind == event["type"]
                assert revision == event["financial_revision"] and event_id == event["event_id"], type(event_id)
                rows.append(event)
            return rows

    def lookup(*commands):
        result = call(dict(action="STATUS", **identity, desktop_commands=list(commands)))
        assert result["status"] == "OK" and not result["workers"] and not result["current_contracts"]
        assert all(item["status"] == "DURABLE" for item in result["receipts"])
        return result["receipts"]

    opening = journal()
    auth, draw = opening
    assert auth["type"] == draw["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
    assert [e["payload"]["command"]["action"] for e in (auth, draw)] == ["AUTHORIZE", "ALLOCATE"]
    initial = lookup(auth["payload"]["command"], draw["payload"]["command"])
    authority, allocation = initial
    _proof(runtime, auth, auth["payload"]["command"], authority["receipt"], [])
    _proof(runtime, draw, draw["payload"]["command"], allocation["receipt"], [dict(book="A", amount="800")])
    assert {**grant, "action": "AUTHORIZE", "command_id": "first-grant"} == dict(
        auth["payload"]["command"], revoked=False)

    if observer:
        observer.opening(out, domain["account"])
    with patch.dict(cli["native"].__globals__, binary=lambda name: bins / (name + EXE)):
        _buy_lot(out, svc, control, runtime)
    client, = peer.submitted
    order, (trade,) = peer.orders[client]
    assert order["side"] == "BUY" and order["status"] == "FILLED" and trade["commissionAsset"] == "USDT"
    qty, cash, _ = peer.balances()
    fee = Decimal(trade["commission"])
    assert qty == Decimal("0.1") and cash == 10000 - qty * 101 - fee and fee == Decimal("0.00000001")

    def extra_writes():
        with peer.lock:
            methods = [row["method"] for row in peer.tape if row["method"] in ("POST", "PUT", "DELETE")]
            return methods != ["POST"] or peer.submitted != {client} or set(peer.orders) != {client}

    def snapshot(*, transferred=True, revoked=False):
        key = "exit_evidence_ready" if revoked else "funding_evidence_ready"
        row = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE"
                       and r["capital"]["source_balance"][key], seconds=20)
        cap = row["capital"]
        source = cap["source_balance"]
        assert cap["grant"] == dict(grant, revoked=revoked) and not cap["grant_expired"]
        assert source["funding_evidence_ready"] is not revoked
        assert not row["workers"] and not cap["contracts"] and cap["pending"] is None
        assert cap["allocated_principal"] == "800" and cap["remaining_principal"] == "2200"
        assert cap["task_committed"] == {"trend": "800"} and cap["task_remaining"] == {"trend": "1200"}
        assert Decimal(source["free"]) == cash - 800 and source["reserved"] == source["settlement_due"] == "0"
        books = {b["strategy_id"]: b for b in cap["allocations"]}
        assert len(books) == len(cap["allocations"]) == 1 + transferred
        assert books["A"]["free_cash"] == books["A"]["managed_principal"] == "800"
        expected = {"desk-tickets": "0.1", "A": "0"}
        if transferred:
            expected.update({"desk-tickets": "0.06", "B": "0.04"} if returned
                            else {"desk-tickets": "0.04", "B": "0.06"})
            b = books["B"]
            assert b["allocation_id"] == "book-b" and b["task_id"] == "trend"
            assert b["free_cash"] == b["managed_principal"] == b["book_realized_profit"] == "0"
            assert not b["allow_additional_principal"]
            assert b["deployed_capital"] == ("4.04" if returned else "6.06")
            assert b["cash_within_book_limit"] == b["trading_limit"] == "0"
        inventory = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))["inventory"]
        assert inventory == dict(instrument="BTCUSDT", asset="BTC", free_by_strategy=expected,
                                 financial_revision=source["financial_revision"])
        assert peer.balances()[:2] == (qty, cash) and not extra_writes()
        return row

    def review(row, command_id, amount):
        revision = row["capital"]["source_balance"]["financial_revision"]
        return runtime.desk_position_transfer_plan(
            svc, row, command_id=command_id, task_id="trend", allocation_id="book-b", strategy_id="B",
            instrument="BTCUSDT", asset="BTC", financial_revision=revision,
            sources=[dict(source_strategy="desk-tickets", quantity=amount)])

    before = snapshot(transferred=False)
    purchase = journal()
    assert purchase[:len(opening)] == opening
    fill, = [e for e in purchase if e["type"] == "FILL_APPLIED"]
    terminal, = [e for e in purchase if e["type"] == "ORDER_TERMINAL"]
    assert terminal["order_ref"] == fill["order_ref"] and fill["strategy_instance"] == "desk-tickets"
    report = fill["payload"]["report"]
    assert report["client_order_id"] == client and int(report["native_trade_id"]) == trade["id"]
    assert report["venue_order_id"] == str(order["orderId"]) and report["fee_asset"] == "USDT"
    assert Decimal(report["qty"]) == qty and Decimal(report["price"]) == 101 and Decimal(report["fee"]) == fee
    key = dict(schema="myrmeon-native-fill/1", **{k: report[k] for k in (
        "venue", "account", "instrument", "native_trade_id")})
    assert fill["fill_ref"] == runtime._desk_digest(key)
    settlement = fill["payload"]["settlement"]
    assert Decimal(settlement["cost_basis"]) == qty * 101 and Decimal(settlement["fee"]) == fee
    assert settlement["realized_pnl"] == settlement["realized_entry_fee"] == "0"
    requests = [e["payload"] for e in purchase if e["type"] == "PERSONAL_REQUEST_CHANGED"]
    pending, admitted = requests
    assert pending["request"] == "WAITING" and admitted["request"] == "ADMITTED"
    assert pending["terms"] == admitted["terms"] and admitted["terms"]["origin"] == "PERSONAL"
    approved = admitted["approved"]
    assert approved["logical_payload_digest"] == admitted["terms_sha256"] == runtime._desk_digest(admitted["terms"])
    assert approved["client_order_id"] == client and approved["logical_order_id"] == fill["order_ref"]
    assert approved["strategy_instance"] == "desk-tickets" and approved["native_order"]["time_in_force"] == "IOC"
    assert approved["side"] == "BUY" and approved["mode"] == "LIVE_CONTROLLED"
    timing, = [e for e in purchase if e["type"] == "RECOVERY_OBSERVED"]
    assert timing["fill_ref"] == fill["fill_ref"] and timing["order_ref"] == fill["order_ref"]
    corrected = dict(report, provenance="binance:myTrades:trade-time",
                     time=dict(report["time"], ticks_ns=trade["time"] * 1_000_000))
    assert timing["payload"] == dict(disposition="FILL_TIME_EVIDENCE", report=corrected)
    if observer:
        observer.purchase(purchase, order, trade)
    plan = review(before, "desk-to-b", "0.06")
    command = plan["request"]
    assert command["financial_revision"] == purchase[-1]["financial_revision"]
    posting = runtime.desk_principal_confirmation(plan, plan["review_sha256"])
    assert call(command)["status"] == "BLOCKED"
    assert call(dict(posting, review_sha256="0" * 64))["status"] == "BLOCKED"
    assert not lookup(command) and journal() == purchase
    lose_reply(call, posting)
    moved = snapshot()
    transfer_reply, = lookup(command)
    posted = journal()
    assert posted[:-1] == purchase
    transfer = posted[-1]
    assert transfer["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
    _proof(runtime, transfer, command, transfer_reply["receipt"], [])
    assert transfer["payload"]["effect"]["net_inflow_by_strategy"] == {"B": "0"}
    assert transfer["payload"]["effect"]["position_transfer"] == dict(
        instrument="BTCUSDT", asset="BTC", quantity="0.06", destination_strategy="B",
        destination_allocation_id="book-b", sources=command["sources"])
    assert command["financial_revision"] + 1 == transfer["financial_revision"] == (
        moved["capital"]["source_balance"]["financial_revision"])
    print("PASS original grant, lost transfer reply, one 0.06 BTC receipt", transfer["event_id"], flush=True)

    if observer:
        observer.transfer(posted, plan, transfer_reply)
    # This review is valid at creation. Never generate a new authority from the revoked grant.
    next_plan = review(moved, "remaining-to-b", "0.01")
    stale = runtime.desk_principal_confirmation(next_plan, next_plan["review_sha256"])
    stop = dict(action="REVOKE", command_id="stop-after-transfer", **identity)
    result = revoke(stop)
    assert result["status"] == "OK", result
    revoked_reply = result["members"][0]["reply"]
    closed = snapshot(revoked=True)
    prefix = journal()
    assert prefix[:-1] == posted
    last = prefix[-1]
    assert last["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
    _proof(runtime, last, stop, revoked_reply["receipt"], [])
    assert last["financial_revision"] == transfer["financial_revision"] + 1 == (
        closed["capital"]["source_balance"]["financial_revision"])
    assert next_plan["request"]["financial_revision"] == transfer["financial_revision"]
    assert all(e["stream_epoch"] == 1 and e["auth_generation"] == 1 for e in prefix)
    assert transfer["payload"]["authority_time_ms"] <= last["payload"]["authority_time_ms"] < grant["expires_at_ms"]

    def refused(row):
        try:
            review(row, "new-after-revoke", "0.01")
        except ValueError as exc:
            assert str(exc) == "Revoked desk grant", str(exc)
        else:
            raise AssertionError("Revoked grant allowed a new transfer review")
        prior = journal()
        denied = call(stale)
        assert denied["status"] == "BLOCKED" and "DESK_GRANT_REQUIRED" in denied["reason"], denied
        assert lookup(stale["command"]) == []
        assert lookup(command, stop) == [transfer_reply, revoked_reply]
        assert lookup(auth["payload"]["command"], draw["payload"]["command"]) == initial
        assert call(posting) == transfer_reply
        assert journal() == prior and not extra_writes()
        print("PASS grant revoked, new review refused, prior unposted transfer", denied["reason"],
              "original receipt unchanged", flush=True)

    refused(closed)
    # The Desk exposes deployed cost but not per-lot fee slices. With one fee unit,
    # floor(1 * 6 / 10) travels to B and the source keeps the entire remainder.
    evidence = dict(stream=stream, events=prefix, reviews=[plan, next_plan],
                    receipts=[*initial, transfer_reply, revoked_reply], source_fill=fill["fill_ref"],
                    expected_basis=dict(B="6.06", desk="4.04", B_fee="0", desk_fee="0.00000001"),
                    books=closed["capital"]["allocations"])
    if observer:
        observer.seal(evidence)
    else:
        print("TRANSFER_EVIDENCE", json.dumps(evidence, sort_keys=True, separators=(",", ":")), flush=True)

    if exit_position:
        give_back, exit_reply = _reviewed_position_exit(runtime, out, svc, control, call, last["financial_revision"])
        returned = True
        closed = snapshot(revoked=True)
        after = journal()
        assert after[:-1] == prefix
        prefix = after
        last = prefix[-1]
        _proof(runtime, last, give_back, exit_reply["receipt"], [])
        assert last["financial_revision"] == give_back["financial_revision"] + 1 == (
            closed["capital"]["source_balance"]["financial_revision"])
        effect = last["payload"]["effect"]
        assert effect["exit_position"] == give_back
        assert effect["position_transfer"] == dict(
            instrument="BTCUSDT", asset="BTC", quantity="0.02", destination_strategy="desk-tickets",
            destination_allocation_id="desk-tickets", sources=[dict(source_strategy="B", quantity="0.02")])
        assert lookup(give_back) == [exit_reply]
        assert exit_position(give_back)["members"][0]["reply"] == exit_reply
        assert journal() == prefix and not extra_writes()
        print("INVENTORY_EXIT", json.dumps(dict(event=last, reply=exit_reply, books=closed["capital"]["allocations"]),
                                           sort_keys=True, separators=(",", ":")), flush=True)

    def refresh():
        nonlocal db
        if replacement:
            assert proc.poll() is not None
            db = replacement.restore()
            assert journal() == replacement.rows
        witness(out, svc, peer)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        transfer_depth.depth(out)

    def inspect(child):
        restored = snapshot(revoked=True)
        rows = journal()
        assert rows[:len(prefix)] == prefix
        suffix = rows[len(prefix):]
        print("TRANSFER_REPLAY", json.dumps(dict(events=suffix, books=restored["capital"]["allocations"]),
                                            sort_keys=True, separators=(",", ":")), flush=True)
        assert [e["type"] for e in suffix] == ["STOP_EFFECTIVE", "RECOVERY_OBSERVED", "PERSONAL_MAINTENANCE_ENDED"]
        stopped, account, resumed = suffix
        assert stopped["stream_epoch"] == 1 and account["stream_epoch"] == resumed["stream_epoch"] == 2
        assert stopped["financial_revision"] == last["financial_revision"]
        assert account["financial_revision"] == resumed["financial_revision"] == last["financial_revision"] + 1
        assert resumed["payload"]["stop_sequence"] == stopped["sequence"]
        assert account["payload"]["disposition"] == "ACCOUNT_DIFFERENCES" and not account["payload"]["differences"]
        wallet = account["payload"]["witness"]
        assert wallet["account"] == domain["account"] and wallet["balances"] == peer.holdings()
        assert wallet["coverage"] == dict(complete=True, from_ns=0, through_ns=wallet["cutoff_ns"])
        assert wallet["settlements"] == [] and wallet["positions"] == []
        refused(restored)
        if exit_position:
            assert lookup(give_back) == [exit_reply]
            assert journal() == rows and not extra_writes()
            print("PASS revoked partial return, exact receipt before and after restart, no venue write", flush=True)
        print("PASS transfer then revoke, original revisions", command["financial_revision"],
              transfer["financial_revision"], last["financial_revision"],
              "one BUY, one inbound transfer, zero recovery venue writes, old grant remains revoked", flush=True)

        if replacement:
            replacement.sell_and_restart(child, bins, runtime, call, journal, grant, transfer_reply, revoked_reply)

    cold_recovery(out, bins, proc, control, refresh, extra_writes, delayed=False, after_recovery=inspect,
                  after_stop=(lambda: replacement.capture(db, journal())) if replacement else None,
                  before_resume=replacement.stopped if replacement else None)
