"""Two managed Spot IOCs inside a manual GTC lifetime. Disposable native loopback only."""
from contextlib import closing
from decimal import Decimal
import subprocess
import time
import uuid

from check_desk_extension import operator_runtime
from check_desk_mixed_grants import MixedPeer, manual_events, place_manual
from check_desk_settlement import OverlapPeer, closed_journal
from check_strategy_paper import demo, fixture, save
from check_supervised_execution import EXE, read, stop_test_supervisor, write_feed
from check_supervised_retirement import Retirement, wait_for


def entry_command(cli, bins, grant, native_activation, name, qty, *, resting=False):
    scope, binding, *_ = fixture(None, "SPOT", None)
    scope["venue"] = "binance"
    entry, _ = Retirement("flat").rules("SPOT")
    # Only the stable tail of the synthetic feed has 106 bid / 107 ask.
    entry["when"]["items"][0] = cli.compare(dict(kind="BEST_BID"), "EQ", "106")
    # A native BUY can still be in flight when the next identical bid arrives.
    entry["when"]["items"].append(cli.compare(dict(kind="ECONOMIC", field="CASH_RESERVED"), "EQ", "0"))
    entry["action"]["quantity"] = demo.constant(qty)
    if resting:
        entry["action"]["native_order"]["time_in_force"] = "GTC"
        entry["action"]["price"] = demo.constant("105")
    # The underlying synthetic contracts stay time-limited even with the Grant deadline off.
    deadline = grant["expires_at_ms"]
    expiry = time.time_ns() // 1_000_000 + 540_000 if deadline == {"mode": "OFF"} else deadline - 60_000
    return native_activation(bins, grant["grant_id"], expiry, name,
                             grant["grant_generation"], scope, binding, [entry], "entry-" + name.lower())


def verify_books(snapshot, funded, peer, quantities, held, *, stopped=False):
    cap = snapshot["capital"]
    source = cap["source_balance"]
    assert snapshot["status"] == "OK" and cap["projection"] == "DURABLE"
    for key in ("grant", "allocated_principal", "remaining_principal", "task_remaining", "task_committed"):
        assert cap[key] == funded[key], key
    assert source["book"] == "desk-tickets" and source["asset"] == "USDT" and source["settlement_due"] == "0"
    assert (source["free"], source["reserved"]) == (("8789.8899", "10.1101") if held else ("8800", "0"))
    inventory = snapshot["inventory"]
    assert inventory["asset"] == "BTC" and inventory["instrument"] == "BTCUSDT"
    assert inventory["financial_revision"] == source["financial_revision"]
    assert inventory["free_by_strategy"] == {"desk-tickets": "0", "A": "0", "B": "0", **quantities}
    books = {b["strategy_id"]: b for b in cap["allocations"]}
    assert len(cap["allocations"]) == 2 and set(books) == {"A", "B"}
    wallet = Decimal(source["free"]) + Decimal(source["reserved"])
    for name, principal in (("A", "800"), ("B", "400")):
        book = books[name]
        assert book["task_id"] == "trend" and book["allocation_id"] == name.lower()
        assert book["principal"] == book["managed_principal"] == book["principal_sources"]["initial"] == principal
        assert book["financial_revision"] == source["financial_revision"]
        cost = Decimal(quantities.get(name, "0")) * 107
        fee = Decimal("0.00000001") if cost else Decimal(0)
        assert Decimal(book["deployed_capital"]) == cost
        assert Decimal(book["free_cash"]) == Decimal(principal) - cost - fee
        wallet += Decimal(book["free_cash"])
    workers = snapshot["workers"]
    pids = {w["strategy_id"]: w["worker_pid"] for w in workers if w["worker_ready"] and w["error"] is None}
    if stopped:
        assert not workers and not source["funding_evidence_ready"]
    else:
        assert set(pids) == set(quantities) and len(set(pids.values())) == len(workers) and all(pids.values())
    with peer.lock:
        cash, btc = peer.holdings()
        assert Decimal(cash["locked"]) == Decimal("10.1" if held else "0")
        assert Decimal(cash["free"]) + Decimal(cash["locked"]) == wallet
        assert Decimal(btc["free"]) == sum(map(Decimal, quantities.values()))
    return pids


def verify_history(events, ticket, peer, pages):
    cut = isinstance(peer, OverlapPeer)
    manual = [e for e in events if e["order_ref"] == ticket["id"]]
    if cut:
        placed, = [e for e in manual if e["type"] == "ORDER_INSTALLED"]
        assert placed["payload"]["personal_book"] == "desk-tickets"
        assert placed["payload"]["client_order_id"] == ticket["client_order_id"]
        assert all(e["payload"]["state"] == "ACKED" for e in manual if e["type"] == "ORDER_ACKNOWLEDGED")
    else:
        placed, canceled = manual_events(manual, ticket)
        assert canceled["payload"]["released"] == "10.1101"
    ack = next(e for e in manual if e["type"] == "ORDER_ACKNOWLEDGED" and e["payload"]["state"] == "ACKED")
    assert placed["sequence"] < ack["sequence"]
    assert [sum(e["type"] == kind for e in events) for kind in
            ("ORDER_INSTALLED", "FILL_APPLIED", "ORDER_TERMINAL")] == [3, 2, 2 if cut else 3]
    with peer.lock:
        tape = list(peer.tape)
        assert all(e["authenticated"] and e["tls"] for e in tape)
        writes = [e for e in tape if e["method"] != "GET"]
        expected = [("POST", 200), ("POST", 503), ("POST", 200)]
        if not cut:
            expected.append(("DELETE", 200))
        assert [(e["method"], e["response_status"]) for e in writes] == expected
        clients = [e["params"]["newClientOrderId"] for e in writes[:3]]
        assert len(set(clients)) == 3 and set(clients) == peer.submitted == set(peer.orders)
        assert clients[0] == ticket["client_order_id"]
        gtc, trades = peer.orders[clients[0]]
        assert not trades and gtc["status"] == ("NEW" if cut else "CANCELED")
        assert peer.cancelled.is_set() is not cut
        if not cut:
            assert clients[0] == writes[-1]["params"]["origClientOrderId"]
        previous = ack["sequence"]
        for name, client, qty, trade_id in (("A", clients[1], "0.05", 22), ("B", clients[2], "0.06", 33)):
            native, (trade,) = peer.orders[client]
            assert native["status"] == "FILLED" and native["timeInForce"] == "IOC"
            assert native["symbol"] == "BTCUSDT" and native["side"] == "BUY"
            assert native["origQty"] == native["executedQty"] == trade["qty"] == qty
            assert trade["id"] == trade_id and trade["orderId"] == native["orderId"]
            assert trade["price"] == native["price"] == "107"
            assert trade["commission"] == "0.00000001" and trade["commissionAsset"] == "USDT"
            page, = pages[name]["data"]
            assert page["strategy"] == name and page["client_order_id"] == client
            assert page["state"] == "FILLED" and page["liability"] == "NONE" and page["filled_qty"] == qty
            assert page["fees"] == trade["commission"] and page["venue_order_id"] == str(trade["orderId"])
            rows = [e for e in events if e["order_ref"] == page["id"]]
            assert all(e["strategy_instance"] == name for e in rows)
            installed, fill, terminal = [e for e in rows if e["type"] != "ORDER_ACKNOWLEDGED"]
            assert [installed["type"], fill["type"], terminal["type"]] == [
                "ORDER_INSTALLED", "FILL_APPLIED", "ORDER_TERMINAL"]
            assert previous < installed["sequence"] < fill["sequence"] < terminal["sequence"]
            if not cut:
                assert terminal["sequence"] < canceled["sequence"]
            assert fill["stream_epoch"] == terminal["stream_epoch"] == (2 if cut and name == "B" else 1)
            previous = terminal["sequence"]
            assert installed["payload"]["decision_key"] and installed["payload"]["client_order_id"] == client
            assert terminal["payload"]["state"] == "FILLED"
            report = fill["payload"]["report"]
            assert report["client_order_id"] == client and report["venue_order_id"] == page["venue_order_id"]
            assert (report["native_trade_id"], report["qty"], report["price"]) == (str(trade_id), qty, "107")
            assert report["fee_asset"] == "USDT" and report["fee"] == trade["commission"]
            settlement = fill["payload"]["settlement"]
            assert settlement["fee"] == report["fee"] and Decimal(settlement["cost_basis"]) == Decimal(qty) * 107
            if name == "A":
                states = [e["payload"]["state"] for e in rows if e["type"] == "ORDER_ACKNOWLEDGED"]
                assert states == ["UNKNOWN", "ACKED"]
                assert any(e["raw_request_line"].startswith("GET /api/v3/myTrades?")
                           and e["params"].get("orderId") == page["venue_order_id"]
                           and e["response_status"] == 200 and e["response"] == [trade]
                           for e in tape[tape.index(writes[1]) + 1:tape.index(writes[2])])
            elif cut:
                assert report["provenance"] == "recovery-observed"
                assert report["time"]["ticks_ns"] == trade["time"] * 1_000_000
    print("PASS signed writes", expected, "trades 22 and 33, GTC", gtc["status"],
          [(e["sequence"], e["type"], e["strategy_instance"]) for e in events], flush=True)


def exercise_overlap(out, peer, proc, control, bins, db, svc, call, status, check, plan, native_activation):
    if not __debug__:
        raise RuntimeError("Controlled order verification requires Python assertions")
    cli = operator_runtime(out, svc, control)
    assert isinstance(peer, MixedPeer) and svc["venue"]["addr"] == peer.address
    from check_desk_parallel import ParallelPeer, ReceiptPeer, exercise_parallel
    assert not svc["execution_authorizations"]
    if isinstance(peer, ReceiptPeer):
        from pathlib import Path
        assert svc["domain"]["account"] == svc["venue"]["credential_ref"] == "synthetic"
        assert svc["recovery"]["controlled_spot_receipts"] is True and not svc["allow_auto_recovery"]
        assert not list(Path(svc["status_file"]).with_suffix(".placements").glob("*.json"))
    else:
        assert svc["domain"]["account"].startswith("fixture-")
    draw = plan(action="ALLOCATE", command_id="draw-b", allocation_id="b", strategy_id="B",
                amount="400", allow_additional_principal=True, task_id="trend")
    assert call(draw)["status"] == "DURABLE"
    funded = check(1200)
    grant = funded["grant"]
    peer.full_third = True
    sizes = {"A": "0.05", "B": "0.06"}
    parallel = isinstance(peer, ParallelPeer)
    if parallel:
        sizes["B"] = sizes["A"]
    commands = {name: entry_command(cli, bins, grant, native_activation, name, qty, resting=parallel)
                for name, qty in sizes.items()}
    equal = parallel and peer.equal_bid
    ticket, _, _ = place_manual(out, peer, control, cli, svc, "8800", equal_bid=equal)
    held = wait_for(lambda: status()["capital"], lambda cap: cap["source_balance"]["funding_evidence_ready"])
    free, reserve = ("8794.74475", "5.25525") if equal else ("8789.8899", "10.1101")
    assert held["source_balance"]["free"] == free and held["source_balance"]["reserved"] == reserve
    print("PASS manual GTC acknowledged,", free, "free +", reserve, "held", flush=True)

    def activate(command):
        for _ in range(5):
            review = call(dict(action="PREFLIGHT", command=command))
            assert review["status"] == "PREFLIGHTED", review.get("reason")
            result = call(dict(action="CONFIRM_CONTRACT", command=command, review_sha256=review["review_sha256"]))
            if result["status"] == "DURABLE":
                return
            # The first Worker may advance the financial revision during B's review.
            assert command == commands["B"] and result["status"] == "BLOCKED"
            assert result.get("reason") == "invalid input: DESK_CONTRACT_REVIEW_CHANGED", result.get("reason")
            lookup = call(dict(action="STATUS", grant_id=grant["grant_id"],
                               grant_generation=grant["grant_generation"], desktop_commands=[command]))
            assert lookup["status"] == "OK" and not lookup["receipts"]
            # A command lookup returns only its receipts. Re-read the book independently.
            lookup = wait_for(status, lambda r: r["capital"]["projection"] == "DURABLE")
            assert [c["strategy_id"] for c in lookup["capital"]["contracts"]] == ["A"]
            assert [w["strategy_id"] for w in lookup["workers"]] == ["A"]
            assert lookup["capital"]["source_balance"]["financial_revision"] > review["financial_revision"]
            print("PASS stale review rejected, no B receipt, contract or Worker", flush=True)
            if not parallel:
                inspect(True)
        raise AssertionError("No stable B review interval")

    def order(operation, **fields):
        path = out / "overlap-order.json"
        save(path, dict(operation=operation, request_id="mixed-manual", **fields))
        return control("--config", str(out / "control.json"), "--action", "personal-order",
                       "--request", str(path), "--command-id", uuid.uuid4().hex)

    def journal():
        with closing(db.cursor()) as cursor:
            cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s
                AND event_type IN ('ORDER_INSTALLED','ORDER_ACKNOWLEDGED','ORDER_TERMINAL','FILL_APPLIED')
                ORDER BY epoch,sequence""", ("domain:" + svc["domain"]["domain_id"],))
            return [e for (e,) in cursor.fetchall()]

    def contracts(snapshot):
        expected = {name: dict(commands[name]["contract"], grant_id=grant["grant_id"],
                               grant_generation=grant["grant_generation"]) for name in quantities}
        actual = snapshot["capital"]["contracts"]
        assert len(actual) == len(expected) and {c["strategy_id"]: c for c in actual} == expected

    def inspect(held):
        snapshot = wait_for(lambda: call(dict(action="STATUS", inventory_instrument="BTCUSDT")),
                            lambda row: row["capital"]["projection"] == "DURABLE")
        current = verify_books(snapshot, funded, peer, quantities, held)
        contracts(snapshot)
        assert pids.items() <= current.items()
        pids.update(current)

    cut = isinstance(peer, OverlapPeer)
    quantities, pids = {}, {}
    if parallel:
        return exercise_parallel(out, peer, proc, control, bins, db, svc, call, status, funded, ticket,
                                 commands, sizes, activate, journal, order)
    for name, command in commands.items():
        wait_for(status, lambda r: r["capital"]["source_balance"]["funding_evidence_ready"])
        activate(command)
        if cut and name == "B":
            try:
                assert peer.filled.wait(16), "B never reached the controlled exchange"
                wait_for(journal, lambda rows: any(e["type"] == "ORDER_INSTALLED" and e["strategy_instance"] == "B"
                                                  for e in rows))
                stop_test_supervisor(proc)
            finally:
                peer.release_post.set()
                peer.release_history.set()
            events = journal()
            print("B prefix", [(e["type"], e["payload"].get("state")) for e in events
                               if e["strategy_instance"] == "B"], flush=True)
            original, = [e for e in events if e["strategy_instance"] == "B"]
            assert original["type"] == "ORDER_INSTALLED"
            with peer.lock:
                client = original["payload"]["client_order_id"]
                native, (trade,) = peer.orders[client]
                assert native["status"] == "FILLED" and trade["id"] == 33
                assert peer.orders[ticket["client_order_id"]][0]["status"] == "NEW"
            quantities[name] = sizes[name]
            print("CUT B filled, no durable B settlement", [(e["type"], e["strategy_instance"]) for e in events], flush=True)
            break
        wait_for(journal, lambda rows: any(e["type"] == "ORDER_TERMINAL" and e["strategy_instance"] == name
                                          for e in rows))
        quantities[name] = sizes[name]
        inspect(True)
        active = order("STATUS")
        assert active["state"] == "ACKED" and active["funds_reserved"] and active["orders"] == [ticket]
        print("PASS GTC held through", name, quantities[name], "BTC, Worker PIDs", pids, flush=True)

    if not cut:
        order("CANCEL", order=ticket["id"], order_revision=ticket["revision"])
        closed = wait_for(lambda: order("STATUS"), lambda r: r.get("state") == "CANCELED")
        canceled, = closed["orders"]
        assert canceled["id"] == ticket["id"] and not closed["funds_reserved"] and not canceled["fills"]
        assert canceled["released"] == "10.1101" and canceled["fees"] == "0" and canceled["liability"] == "NONE"
        inspect(False)
        events = wait_for(journal, lambda rows: any(e["type"] == "ORDER_TERMINAL" and e["order_ref"] == ticket["id"]
                                                   for e in rows))

    def history():
        return {name: control("history-live", str(out), "orders", "0", "25", command["contract"]["contract_id"])
                for name, command in commands.items()}

    pages = None
    if not cut:
        pages = history()
        assert journal() == events
        verify_history(events, ticket, peer, pages)
        stop_test_supervisor(proc)

    # No authorization request or cancellation during either recovery.
    stream = "domain:" + svc["domain"]["domain_id"]
    prefix, marks = closed_journal(db, stream)
    assert marks[-1][0] == 1
    activated = [e["payload"]["command"] for e in prefix if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
                 and e["payload"]["command"]["action"] == "ACTIVATE_CONTRACT"]
    assert activated == list(commands.values())
    for event in (e for e in prefix if e["type"] == "ORDER_INSTALLED" and e["strategy_instance"]):
        decision = prefix[event["sequence"] - 2]
        assert decision["type"] == "DECISION_ACCEPTED" and decision["strategy_instance"] == event["strategy_instance"]
        assert decision["payload"]["decision_key"] == event["payload"]["decision_key"]
    if cut:
        assert any(e["type"] == "TRANSPORT_INSTALLED" and e["payload"]["kind"] == "WRITER_STARTED"
                   and e["order_ref"] == original["order_ref"] for e in prefix)
        assert not any(e["type"] == "FILL_APPLIED" and e["order_ref"] == original["order_ref"] for e in prefix)
    assert journal() == events
    ready = out / "service-ready.json"
    writers = {read(ready)["writer_instance_id"]}
    for epoch in (2, 3):
        start = len(peer.tape)
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, stdout=log, stderr=log)
        try:
            def current():
                assert child.poll() is None
                return read(ready) if ready.exists() else {}

            boot = wait_for(current, lambda r: r.get("restore_epoch") == epoch, seconds=35)
            assert boot["writer_instance_id"] and boot["writer_instance_id"] not in writers
            writers.add(boot["writer_instance_id"])
            print("RESTORE", epoch, boot["restore_reason"], boot["stopped"], flush=True)
            diag = read(out / "service-status.recovery.json")
            proof = diag["liability_recovery"]
            assert diag["current_epoch"] == epoch and diag["durable_prefix"] == len(prefix)
            assert diag["account_authority"] == "NATIVE_READ_ONLY" and diag["liability_recovered"]
            assert proof["complete"] and proof["native_collector_ran"] and not proof["issues"]
            expected = {ticket["client_order_id"]} if cut else set()
            if cut and epoch == 2:
                expected.add(client)
            assert set(proof["expected_order_ids"]) == set(proof["observed_order_ids"]) == expected
            assert proof["open_count"] == int(cut) and proof["terminal_count"] == int(cut and epoch == 2)
            assert boot["stopped"]
            wait_for(current, lambda r: r["economic_restore_complete"])
            report = control("--config", str(out / "control.json"), "--action", "status")
            assert report["stopped"] and report["send_control"] == "AWAITING_SEND_GRANT"
            state = call(dict(action="STATUS", inventory_instrument="BTCUSDT"))
            verify_books(state, funded, peer, quantities, cut, stopped=True)
            contracts(state)
            manual = order("STATUS")
            if cut:
                current_ticket, = manual["orders"]
                assert manual["state"] == "ACKED" and manual["funds_reserved"] and current_ticket["id"] == ticket["id"]
                assert not current_ticket["fills"]
            else:
                assert manual["orders"] == [canceled]
            restored = history()
            if pages is not None:
                assert all(restored[name]["data"] == pages[name]["data"] for name in commands)
            pages = restored
        finally:
            stop_test_supervisor(child)
        closed, updated_marks = closed_journal(db, stream)
        assert updated_marks[:-1] == marks and updated_marks[-1][0] == epoch
        assert closed[:len(prefix)] == prefix
        assert not any(e["type"] in {"ORDER_INSTALLED", "TRANSPORT_INSTALLED", "DECISION_ACCEPTED",
                                     "CAPITAL_MANAGEMENT_INSTALLED"} for e in closed[len(prefix):])
        prefix, marks = closed, updated_marks
        if cut:
            updated = journal()
            assert updated[:len(events)] == events
            additions = updated[len(events):]
            assert [e["type"] for e in additions] == (["FILL_APPLIED", "ORDER_TERMINAL"] if epoch == 2 else [])
            assert all(e["order_ref"] == original["order_ref"] for e in additions)
            events = updated
        assert journal() == events
        verify_history(events, ticket, peer, pages)
        with peer.lock:
            reads = peer.tape[start:]
            assert reads and all(e["method"] == "GET" and e["authenticated"] and e["response_status"] == 200
                                 for e in reads)
            def endpoint(path):
                return [e for e in reads if e["raw_request_line"].startswith("GET /api/v3/" + path + "?")]

            assert endpoint("account") and endpoint("openOrders")
            assert {e["response"]["clientOrderId"] for e in endpoint("order")} == expected
            trades = {str(peer.orders[key][0]["orderId"]): peer.orders[key][1] for key in expected}
            assert {e["params"]["orderId"] for e in endpoint("myTrades")} == set(trades)
            assert all(e["response"] == trades[e["params"]["orderId"]] for e in endpoint("myTrades"))
            assert all([o["clientOrderId"] for o in e["response"]] == ([ticket["client_order_id"]] if cut else [])
                       for e in endpoint("openOrders"))
            if cut:
                assert peer.writes == ["POST"] * 3
            print("PASS stopped owner", epoch, "books and contracts unchanged, reads",
                  sorted({e["raw_request_line"].split("?")[0] for e in reads}), flush=True)
