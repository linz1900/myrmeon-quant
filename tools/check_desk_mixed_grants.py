"""Controlled Spot only. One manual GTC cancellation or IOC fill alongside two independently funded Tasks."""
from contextlib import closing
from decimal import Decimal
import time
import uuid

from check_desk_extension import operator_runtime
from check_desk_task_addition import _proof
from check_owner_reuse import Peer
from check_supervised_execution import save
from check_supervised_retirement import wait_for


class MixedPeer(Peer):
    def holdings(self):
        # The venue locks only order principal. The owner also reserves a fee.
        rows = super().holdings()
        locked = sum((Decimal(row["price"]) * Decimal(row["origQty"])
                      for row, _ in self.orders.values() if row["status"] == "NEW"), Decimal(0))
        cash, = [item for item in rows if item["asset"] == "USDT"]
        cash.update(free=format(Decimal(cash["free"]) - locked, "f"), locked=format(locked, "f"))
        return rows


def check_fill(fill):
    assert (fill["qty"], fill["price"], fill["fee"], fill["fee_asset"]) == ("0.1", "101", "0.00000001", "USDT")


def place_manual(out, peer, control, cli, svc, available, *, manual_fill=False, interrupt=None, equal_bid=False):
    """Submit once. Subsequent checks and any cancellation use the original ticket."""
    if not __debug__:
        raise RuntimeError("Controlled order verification requires Python assertions")
    domain = svc["domain"]
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK"
    assert isinstance(peer, MixedPeer) and peer.address.startswith("127.0.0.1:") and svc["venue"]["addr"] == peer.address
    assert (domain["venue"], domain["product"], domain["instrument"]) == ("binance", "SPOT", "BTCUSDT")
    assert svc["execution_risk"]["manual_operator"] == "private-operator" and svc["fee_bps"] == 10

    def order(operation, **fields):
        path = out / "mixed-order.json"
        save(path, dict(operation=operation, request_id=key, **fields))
        return control("--config", str(out / "control.json"), "--action", "personal-order",
                       "--request", str(path), "--command-id", uuid.uuid4().hex)

    def owner():
        return control("--config", str(out / "control.json"), "--action", "status")

    tif = "IOC" if manual_fill else "GTC"
    terminal_state = "FILLED" if manual_fill else "CANCELED"
    assert not equal_bid or (not manual_fill and interrupt is None)
    quantity, price = ("0.05", "105") if equal_bid else ("0.1", "101")
    budget, fee, reserve = ("5.25", "0.00525", "5.25525") if equal_bid else ("10.1", "0.0101", "10.1101")

    def verify_order(current, held):
        assert current["status"] == "OK" and current["request_id"] == key
        assert current["state"] == ("ACKED" if held else terminal_state)
        assert current["funds_reserved"] is held and ("CANCEL" in current["actions"]) is held
        ticket, = current["orders"]
        assert ticket["reserved_qty"] == "0" and ticket["filled"] == ("0.1" if manual_fill else "0")
        assert ticket["cancelable"] is held and ticket["id"] == current["order_id"]
        assert Decimal(ticket["reserved_cash"]) + Decimal(ticket["reserved_fee"]) == Decimal(reserve if held else "0")
        assert owner()["responsibilities"]["reserved"] == ([dict(asset="USDT", amount=reserve)] if held else [])
        with peer.lock:
            writes = [event for event in peer.tape if event["method"] != "GET"]
            assert [event["method"] for event in writes] == (["POST"] if held or manual_fill else ["POST", "DELETE"])
            assert all(event["authenticated"] and event["response_status"] == 200 for event in writes)
            client = ticket["client_order_id"]
            assert peer.submitted == set(peer.orders) == {client}
            native, fills = peer.orders[client]
            assert native["status"] == ("NEW" if held else terminal_state)
            assert str(native["orderId"]) == ticket["venue_order_id"]
            assert (native["symbol"], native["type"], native["timeInForce"]) == ("BTCUSDT", "LIMIT", tif)
            assert (native["side"], native["origQty"], native["price"]) == ("BUY", quantity, price)
            assert peer.holdings()[0]["locked"] == (budget if held else "0")
            if manual_fill:
                trade, = fills
                fill, = ticket["fills"]
                check_fill(fill)
                assert str(trade["id"]) == fill["native_trade_id"] and trade["orderId"] == native["orderId"]
                assert native["executedQty"] == trade["qty"] == "0.1" and trade["price"] == "101"
                assert trade["commissionAsset"] == "USDT" and trade["commission"] == "0.00000001"
                assert not peer.cancelled.is_set()
            else:
                assert not fills and not ticket["fills"]
            if not held and not manual_fill:
                assert writes[-1]["params"]["origClientOrderId"] == client and peer.cancelled.is_set()
        return ticket

    key = "mixed-manual"
    intent = dict(execution_id=key, execution=dict(base="BTC", quote="USDT"), fee_upper_bps=10, max_order="12",
                  order=dict(side="BUY", order_type="LIMIT", time_in_force=tif, quantity=quantity, price=price))
    ticket = cli.personal_terms(intent, domain, time.time_ns() + 90_000_000_000, owner()["auth_generation"])
    preview = wait_for(lambda: order("PREVIEW", terms=ticket), lambda r: r.get("allowed") is True)
    assert preview["review_sha256"] == cli._desk_digest(ticket) and preview["available"] == available
    assert (preview["budget"], preview["fee"], preview["reserve"]) == (budget, fee, reserve)
    assert not peer.orders and not peer.submitted
    if interrupt is not None:
        assert manual_fill
        return interrupt(lambda: order("SUBMIT", terms=ticket, review_sha256=preview["review_sha256"]),
                         lambda: verify_order(order("STATUS"), False))
    order("SUBMIT", terms=ticket, review_sha256=preview["review_sha256"])
    live = wait_for(lambda: order("STATUS"), lambda r: (
        r.get("state") == "FILLED" if manual_fill else "CANCEL" in r.get("actions", ())))
    active = verify_order(live, not manual_fill)

    def verify_manual(held):
        assert verify_order(order("STATUS"), held)["id"] == active["id"]

    def cancel_manual():
        order("CANCEL", order=active["id"], order_revision=active["revision"])
        closed = wait_for(lambda: order("STATUS"), lambda r: r.get("state") == "CANCELED")
        assert verify_order(closed, False)["id"] == active["id"]

    return active, verify_manual, None if manual_fill else cancel_manual


def manual_events(events, active, *, manual_fill=False):
    placed, = [e for e in events if e["type"] == "ORDER_INSTALLED"]
    terminal, = [e for e in events if e["type"] == "ORDER_TERMINAL"]
    assert placed["order_ref"] == terminal["order_ref"] == active["id"]
    assert terminal["payload"]["state"] == ("FILLED" if manual_fill else "CANCELED")
    assert placed["payload"]["personal_book"] == "desk-tickets" and placed["payload"]["request_id"] == "mixed-manual"
    assert placed["payload"]["client_order_id"] == active["client_order_id"] and not placed.get("strategy_instance")
    fills = [e for e in events if e["type"] == "FILL_APPLIED"]
    if manual_fill:
        event, = fills
        assert placed["sequence"] < event["sequence"] < terminal["sequence"]
        assert event["order_ref"] == active["id"] and event["strategy_instance"] == "desk-tickets"
        report = event["payload"]["report"]
        check_fill(report)
        assert report["client_order_id"] == active["client_order_id"]
        assert report["native_trade_id"] == active["fills"][0]["native_trade_id"]
    else:
        assert not fills
    return placed, terminal


def exercise_mixed(out, peer, control, db, svc, call, status, approve, total_off, deadline_off, *, manual_fill=False, restarts=None, settlement=None):
    if not __debug__:
        raise RuntimeError("Controlled mixed Grant verification requires Python assertions")
    cli = operator_runtime(out, svc, control)
    domain = svc["domain"]
    assert isinstance(peer, MixedPeer) and svc["venue"]["addr"] == peer.address
    assert (domain["venue"], domain["product"], domain["instrument"]) == ("binance", "SPOT", "BTCUSDT")
    assert svc["execution_risk"]["manual_operator"] == "private-operator" and not svc["execution_authorizations"]
    assert svc["capital"]["cap"] == "10000" and svc["fee_bps"] == 10
    assert not peer.orders and not peer.submitted
    off = {"mode": "OFF"}
    total = off if total_off else "1200"
    now = time.time_ns() // 1_000_000
    deadline = off if deadline_off else now + 600_000
    modes = f"total={'OFF' if total_off else total}, deadline={'OFF' if deadline_off else 'finite'}"
    print("Checking mixed manual and strategy books", modes, flush=True)

    def snapshot(*, require_ready=True):
        row = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE" and (
            not require_ready or r["capital"]["source_balance"]["funding_evidence_ready"]), seconds=20)
        cap = row["capital"]
        assert row["status"] == "OK" and not row["workers"] and not cap["contracts"]
        assert cap["pending"] is None and cap["pending_return_principal"] == "0"
        assert cap["grant"] == grant and cap["grant_expired"] is False
        return row

    def balances(row, a, b, *, held=False, filled=False):
        cap = row["capital"]
        source = cap["source_balance"]
        assert source["book"] == "desk-tickets" and source["asset"] == "USDT"
        assert source["settlement_due"] == "0"
        assert source["reserved"] == ("10.1101" if held else "0")
        if filled:
            wallet = Decimal("9989.89999999")
            assert Decimal(source["free"]) + a + b == wallet
            assert peer.balances()[:2] == (Decimal("0.1"), wallet)
            inventory = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))
            assert inventory["status"] == "OK"
            assert inventory["inventory"] == dict(instrument="BTCUSDT", asset="BTC",
                free_by_strategy={"desk-tickets": "0.1", "A": "0", "B": "0"},
                financial_revision=source["financial_revision"])
        else:
            assert source["free"] == ("8789.8899" if held else str(10000 - a - b))
        assert cap["allocated_principal"] == str(a + b)
        assert cap["remaining_principal"] == (off if total_off else str(1200 - a - b))
        assert cap["task_remaining"] == dict(trend=str(800 - a), value=str(400 - b))
        books = {book["strategy_id"]: book for book in cap["allocations"]}
        assert len(books) == len(cap["allocations"]) and set(books) <= {"A", "B"}
        committed = {}
        for strategy, task, initial, amount in (("A", "trend", 800, a), ("B", "value", 400, b)):
            if strategy not in books:
                assert amount == 0
                continue
            book = books[strategy]
            assert book["task_id"] == task and book["allocation_id"] == strategy.lower()
            assert book["principal"] == book["managed_principal"] == book["free_cash"] == str(amount)
            assert book["principal_sources"]["initial"] == str(initial)
            assert book["revolving"]["returned_principal"] == str(initial - amount)
            assert book["deployed_capital"] == "0" and book["financial_revision"] == source["financial_revision"]
            committed[task] = str(amount)
        assert cap["task_committed"] == committed
        return books

    def post(row, action, strategy, amount, **fields):
        plan = cli.desk_principal_plan(svc, row, action=action, allocation_id=strategy.lower(),
            command_id=action.lower() + "-" + strategy.lower(), amount=str(amount), **fields)
        result = call(cli.desk_principal_confirmation(plan, plan["review_sha256"]))
        assert result["status"] == "DURABLE", (action, result.get("reason"))
        credit = strategy if action == "ALLOCATE" else "desk-tickets"
        postings.append((plan["request"], result["receipt"], [dict(book=credit, amount=str(amount))]))
        return snapshot()

    rule = dict(allow_rotation=False, allow_additional_principal=False)
    terms = dict(grant_id="desk-mixed", principal_limit=total, instruments=["BTCUSDT"], tasks=dict(
        trend=dict(rule, strategies=["A"], max_principal="800"),
        value=dict(rule, strategies=["B"], max_principal="400")))
    plan = cli.desk_authorization_plan(svc, status(), command_id="mixed-opening", now_ms=now,
                                       expires_at_ms=deadline, terms=terms)
    command = dict(plan["request"], principal="private-operator", credential_binding=cli._desk_digest(svc))
    grant = {k: v for k, v in command.items() if k not in ("action", "command_id")}
    grant["revoked"] = False
    assert grant["principal_limit"] == total and grant["expires_at_ms"] == deadline and grant["grant_generation"] == 1
    postings = [(command, approve(plan), [])]
    initial = snapshot()
    assert not balances(initial, 0, 0)
    first = post(initial, "ALLOCATE", "A", 800, task_id="trend", strategy_id="A", allow_additional_principal=False)
    assert set(balances(first, 800, 0)) == {"A"}
    funded = post(first, "ALLOCATE", "B", 400, task_id="value", strategy_id="B", allow_additional_principal=False)
    baseline = balances(funded, 800, 400)

    def unchanged(row, held):
        books = balances(row, 800, 400, held=held, filled=manual_fill)
        revision = row["capital"]["source_balance"]["financial_revision"]
        assert books == {name: dict(book, financial_revision=revision) for name, book in baseline.items()}

    if settlement:
        from check_desk_settlement import interrupt_fill
        assert manual_fill and not restarts

        def interrupt(submit, verify):
            def inspect():
                unchanged(snapshot(require_ready=False), False)
                return verify()

            def verify_capital(events):
                credits = [e for e in events if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
                for event, posting in zip(credits, postings, strict=True):
                    _proof(cli, event, *posting)

            return interrupt_fill(out, peer, db, svc, *settlement, control, submit, inspect, verify_capital)

        return place_manual(out, peer, control, cli, svc, "8800", manual_fill=True, interrupt=interrupt)
    active, verify_manual, cancel_manual = place_manual(out, peer, control, cli, svc, "8800", manual_fill=manual_fill)
    if not manual_fill:
        unchanged(snapshot(require_ready=False), True)
        print("PASS", modes, "one manual GTC, 8789.8899 free + 10.1101 held, A 800 and B 400 unchanged", flush=True)
        cancel_manual()
    released = snapshot()
    unchanged(released, False)
    if restarts:
        # Exercise two fresh owners after the original terminal fill. Leave both
        # allocations in place so an erroneous debit cannot hide behind a return.
        from check_personal_resume import cold_recovery
        from check_supervised_execution import read, write_feed
        proc, bins = restarts
        assert manual_fill

        def writer():
            report = read(out / "supervisor-report.json")
            service = report["components"]["service"]
            assert report["state"] == "READY" and service["writer_instance_id"]
            return report["launch_id"], service["writer_instance_id"]

        def traffic_changed():
            with peer.lock:
                writes = [event["method"] for event in peer.tape if event["method"] != "GET"]
                return writes != ["POST"] or peer.submitted != {active["client_order_id"]}

        def economic_history():
            with closing(db.cursor()) as cursor:
                cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
                    WHERE stream_id=%s AND event_type IN ('CAPITAL_MANAGEMENT_INSTALLED', 'ORDER_INSTALLED',
                    'ORDER_TERMINAL', 'FILL_APPLIED') ORDER BY epoch,sequence""", ("domain:" + domain["domain_id"],))
                return [row for (row,) in cursor.fetchall()]

        original = economic_history()
        placed, terminal = manual_events(original, active, manual_fill=True)
        credits = [e for e in original if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
        assert credits[-1]["sequence"] < placed["sequence"] < terminal["sequence"]
        for event, posting in zip(credits, postings, strict=True):
            _proof(cli, event, *posting)
        owners = [writer()]

        def restart(child):
            cold_recovery(out, bins, child, control, lambda: write_feed(out, "SPOT", None, 250, lead=8, tail=240),
                          traffic_changed, delayed=False, after_recovery=inspect)

        def inspect(child):
            owners.append(writer())
            assert all(len(set(values)) == len(owners) for values in zip(*owners))
            restored = snapshot()
            unchanged(restored, False)
            verify_manual(False)
            assert economic_history() == original and not traffic_changed()
            print("PASS", modes, "cold recovery", len(owners) - 1, "manual IOC retained, A 800 B 400,"
                  " manual BTC 0.1, free 8789.89999999, no further writes", flush=True)
            if len(owners) == 2:
                restart(child)

        restart(proc)
        assert len(owners) == 3 and economic_history() == original and not traffic_changed()
        return

    remaining = post(released, "RETURN_PRINCIPAL", "B", 400)
    assert set(balances(remaining, 800, 0, filled=manual_fill)) == {"A", "B"}
    final = post(remaining, "RETURN_PRINCIPAL", "A", 800)
    assert set(balances(final, 0, 0, filled=manual_fill)) == {"A", "B"}

    with closing(db.cursor()) as cursor:
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s ORDER BY epoch,sequence""", ("domain:" + domain["domain_id"],))
        events = [event for (event,) in cursor.fetchall()]
    capital = [e for e in events if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"]
    for event, posting in zip(capital, postings, strict=True):
        _proof(cli, event, *posting)
    placed, terminal = manual_events(events, active, manual_fill=manual_fill)
    assert capital[2]["sequence"] < placed["sequence"] < terminal["sequence"] < capital[3]["sequence"]
    verify_manual(False)
    if manual_fill:
        print("PASS", modes, "one IOC POST, manual 0.1 BTC and 8789.89999999 USDT after 0.00000001 fee,"
              " A 800 and B 400 unchanged, B and A returned once, desk 9989.89999999 USDT", flush=True)
    else:
        print("PASS", modes, "cancel released 10.1101, B and A returned once, desk 10000, one POST and one DELETE", flush=True)
