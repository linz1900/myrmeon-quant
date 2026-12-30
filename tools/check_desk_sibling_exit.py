"""G4 / RC5. Return idle A while B has a resting strategy order on a disposable Spot desk."""
from decimal import Decimal
import subprocess
import time

from check_desk_extension import operator_runtime
from check_desk_order_overlap import entry_command
from check_desk_parallel import ParallelPeer, assert_post, signed_fields
from check_desk_receipts import live_prefix
from check_desk_settlement import closed_journal
from check_desk_task_addition import _proof
from check_supervised_execution import EXE, read, stop_test_supervisor, write_feed
from check_supervised_retirement import wait_for


def exercise_sibling_exit(out, peer, proc, control, bins, db, svc, call, status, check, plan,
                          lose_reply, native_activation):
    assert __debug__ and isinstance(peer, ParallelPeer) and peer.address.startswith("127.0.0.1:")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"] == peer.address
    assert svc["venue"]["adapter"] == "BINANCE_NATIVE_LOOPBACK" and svc["domain"]["product"] == "SPOT"
    assert svc["fee_bps"] == 10
    cli = operator_runtime(out, svc, control)
    import funding_bridge as bridge
    import funding_view

    stream = "domain:" + svc["domain"]["domain_id"]
    attempts = []

    def operator(binary, category, verb, *, request):
        assert (binary, category) == ("myrmeon-control", "capital")
        assert request["service_config"] == str(out / "service.json")
        assert request["control_config"] == str(out / "control.json")
        attempts.append(verb)
        if attempts == ["revoke"]:
            assert request["request"] == revoke
            return control(category, verb, data=request)
        assert attempts == ["revoke", "exit-principal"] and request["request"] == withdraw
        lose_reply(lambda data: control(category, verb, data=data), request)
        raise TimeoutError("discarded controlled exit reply")

    cli.native = operator

    def context(row):
        return dict(lane=out, cli=cli, svc=svc, environment="live", account_id=svc["domain"]["account"],
                    principal="private-operator", operator=True, call=call, status=row, now_ms=time.time_ns() // 1_000_000)

    def sample():
        return call(dict(action="STATUS", inventory_instrument="BTCUSDT"))

    def compact(row):
        cap = row["capital"]
        return dict(projection=cap["projection"], revoked=cap["grant"]["revoked"],
                    workers=[w["strategy_id"] for w in row["workers"]], source=cap["source_balance"],
                    books=[(b["strategy_id"], b["free_cash"], b.get("deployed_capital")) for b in cap["allocations"]])

    def await_cut(label, predicate):
        until = time.monotonic() + 20
        while True:
            current = sample()
            summary = compact(current)
            if summary["projection"] == "DURABLE" and predicate(summary):
                print(label, summary, flush=True)
                return current
            if time.monotonic() >= until:
                raise AssertionError((label, summary, funding_view.project(context(current))["blocked_reasons"]))
            time.sleep(.25)

    def order():
        page, = control("history-live", str(out), "orders", "0", "25", "entry-b")["data"]
        assert page["strategy"] == "B" and page["qty"] == "0.05" and page["price"] == "105"
        assert page["writer_started"] and page["handed_off"] and not page["omitted_events"]
        assert page["native_order"] == dict(order_type="LIMIT", time_in_force="GTC")
        return page

    def inspect(row, *, posted, settled=False):
        cap = row["capital"]
        assert cap["grant"] == dict(grant, revoked=True) and not cap["grant_expired"]
        assert not row["workers"] and not cap["pending"] and cap["pending_return_principal"] == "0"
        source = cap["source_balance"]
        assert not source["funding_evidence_ready"] and source["reserved"] == source["settlement_due"] == "0"
        assert source["free"] == ("9600" if posted else "8800")
        principal = "400" if posted else "1200"
        assert cap["allocated_principal"] == principal and cap["task_committed"] == {"trend": principal}
        a, b = sorted(cap["allocations"], key=lambda book: book["strategy_id"])
        assert a["strategy_id"] == "A" and b["strategy_id"] == "B"
        assert a["free_cash"] == a["managed_principal"] == ("0" if posted else "800")
        assert b["managed_principal"] == "400" and b["free_cash"] == ("397.89999999" if settled else "394.74475")
        assert b["deployed_capital"] == ("2.1" if settled else "5.25525")
        assert row["inventory"]["free_by_strategy"] == {"desk-tickets": "0", "A": "0", "B": "0.02" if settled else "0"}
        page = order()
        for key in ("id", "client_order_id", "venue_order_id", "attempt_id"):
            assert page[key] == initial[key]
        assert page["state"] == ("CANCELED" if settled else "ACKED")
        assert page["reserved_cash"] == ("0" if settled else "5.25525")
        assert page["filled_qty"] == ("0.02" if settled else "0")
        assert page["fees"] == ("0.00000001" if settled else "0")
        if settled:
            assert page["released"] == "3.15524999" and page["liability"] == "NONE"
        with peer.lock:
            cash, btc = peer.holdings()
            assert Decimal(cash["locked"]) == Decimal("0" if settled else "5.25")
            assert Decimal(btc["free"]) == Decimal(page["filled_qty"])
            assert Decimal(cash["free"]) + Decimal(cash["locked"]) == sum(
                Decimal(x) for x in (source["free"], a["free_cash"], b["free_cash"], page["reserved_cash"]))
            writes = [r for r in peer.tape if r["method"] != "GET"]
            assert len(writes) == len(peer.submitted) == len(peer.orders) == 1
            assert_post(writes[0], page["client_order_id"], "105", "0.05")
            assert writes[0]["tls"] and writes[0]["authenticated"]
            signed_fields(writes[0])

    draw = plan(action="ALLOCATE", command_id="draw-b", allocation_id="b", strategy_id="B",
                amount="400", allow_additional_principal=True, task_id="trend")
    assert call(draw)["status"] == "DURABLE"
    grant = check(1200)["grant"]
    activation = entry_command(cli, bins, grant, native_activation, "B", "0.05", resting=True)
    preview = call(dict(action="PREFLIGHT", command=activation))
    assert preview["status"] == "PREFLIGHTED", preview.get("reason")
    reply = call(dict(action="CONFIRM_CONTRACT", command=activation, review_sha256=preview["review_sha256"]))
    assert reply["status"] == "DURABLE", reply.get("reason")
    active = await_cut("ACTIVE", lambda s: s["workers"] == ["B"] and s["source"]["funding_evidence_ready"]
                       and len(peer.orders) == 1 and ("B", "394.74475", "5.25525") in s["books"])
    initial = wait_for(order, lambda p: p["state"] == "ACKED")
    stop = bridge._preview(context(active), dict(action="revoke"))
    revoke = bridge._review(context(active), stop["review_id"])["plan"]["request"]
    confirmed = bridge._confirm(context(active), stop["review_id"], stop["digest"])
    assert confirmed["stage"] == "DURABLE", confirmed["stage"]
    closed = await_cut("REVOKED", lambda s: s["revoked"] and not s["workers"] and s["source"]["exit_evidence_ready"])
    inspect(closed, posted=False)
    ctx = context(closed)
    books = {b["allocation_id"]: b["allowed_actions"] for b in funding_view.project(ctx)["books"]}
    assert "exit" in books["a"] and "exit" not in books["b"], books
    try:
        bridge._preview(ctx, dict(action="exit", allocation_id="b", amount="1"))
    except ValueError as err:
        assert str(err) == "FUNDING_ACTION_DENIED", err
    else:
        raise AssertionError("B must not offer a return")
    exit_plan = bridge._preview(ctx, dict(action="exit", allocation_id="a", amount="800"))
    key = exit_plan["review_id"]
    record = bridge._review(ctx, key)
    withdraw = record["plan"]["request"]
    assert withdraw["amount"] == "800" and withdraw["other_cash"] == "0"
    assert withdraw["financial_revision"] == closed["capital"]["source_balance"]["financial_revision"]
    lost = bridge._confirm(ctx, key, exit_plan["digest"])
    assert lost["stage"] == "UNKNOWN" and bridge._status(ctx, key, local_only=True) == lost
    posted = await_cut("LOST", lambda s: s["source"]["free"] == "9600")
    inspect(posted, posted=True)
    events = live_prefix(db, stream)
    ack, = [e for e in events if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert ack["payload"]["report"]["client_order_id"] == initial["client_order_id"]
    placements = [e for e in events if e["payload"].get("capital_order_owner") and
                  e["payload"].get("receipt", {}).get("order_refs")]
    placement, = placements
    assert placement["payload"]["capital_order_owner"]["contract_id"] == "entry-b"
    assert placement["payload"]["receipt"]["order_refs"][0]["logical_order_id"] == initial["id"]
    print("PASS B exit denied, one posted A credit with lost reply, held order", initial["id"], flush=True)
    ready = out / "service-ready.json"
    writers = {read(ready)["writer_instance_id"]}
    stop_test_supervisor(proc)
    prefix, marks = closed_journal(db, stream)
    assert prefix[:len(events)] == events and [x[0] for x in marks] == [1]
    for epoch in (2, 3):
        with peer.lock:
            start = len(peer.tape)
            if epoch == 3:
                native, fills = peer.orders[initial["client_order_id"]]
                assert native["status"] == "NEW" and not fills
                now = time.time_ns() // 1_000_000
                native.update(status="CANCELED", executedQty="0.02", transactTime=now)
                fills.append(dict(orderId=native["orderId"], id=33, time=now, symbol="BTCUSDT",
                                  qty="0.02", price="105", commission="0.00000001", commissionAsset="USDT",
                                  isBuyer=True, side="BUY", positionSide="BOTH"))
        write_feed(out, "SPOT", None, 250, lead=8, tail=240)
        with (out / "supervisor.log").open("ab") as log:
            child = subprocess.Popen([bins / ("myrmeon-supervisor" + EXE), "--config", out / "supervisor.json"],
                                     cwd=out, stdout=log, stderr=log)
        try:
            def current():
                assert child.poll() is None
                return read(ready) if ready.exists() else {}

            boot = wait_for(current, lambda r: r.get("restore_epoch") == epoch, seconds=35)
            assert boot["writer_instance_id"] not in writers and boot["stopped"]
            writers.add(boot["writer_instance_id"])
            diag = read(out / "service-status.recovery.json")
            proof = diag["liability_recovery"]
            print("RECOVER", epoch, boot["restore_reason"], proof["open_count"], proof["terminal_count"], flush=True)
            assert diag["current_epoch"] == epoch and diag["durable_prefix"] == len(prefix)
            assert diag["account_authority"] == "NATIVE_READ_ONLY" and proof["native_collector_ran"]
            assert proof["complete"] and diag["liability_recovered"]
            assert (proof["open_count"], proof["terminal_count"]) == ((1, 0) if epoch == 2 else (0, 1))
            wait_for(current, lambda r: r["economic_restore_complete"])
            after = await_cut("STOPPED", lambda s: s["revoked"] and not s["workers"])
            inspect(after, posted=True, settled=epoch == 3)
            host = control("--config", str(out / "control.json"), "--action", "status")
            assert host["stopped"] and host["gateway_stopped"] and host["gateway_sent"] == 0
            ctx = context(after)
            assert bridge._review(ctx, key) == record
            if epoch == 2:
                assert bridge._status(ctx, key, local_only=True) == lost
            resolved = bridge._confirm(ctx, key, exit_plan["digest"])
            assert resolved["stage"] == "DURABLE" and resolved["command_ids"] == [key], resolved["stage"]
            assert attempts == ["revoke", "exit-principal"]
            receipt = bridge._lookup(ctx, record)["receipt"]
            assert receipt["effect"]["desk_free_after_ack"] == "9600"
            with peer.lock:
                reads = peer.tape[start:]
                assert reads and all(r["method"] == "GET" and r["authenticated"] and r["tls"] for r in reads)
                paths = {r["raw_request_line"].split("?")[0].split()[1] for r in reads}
                assert {"/api/v3/account", "/api/v3/order", "/api/v3/myTrades", "/api/v3/openOrders"} <= paths, paths
        finally:
            stop_test_supervisor(child)
        closed_rows, updated = closed_journal(db, stream)
        assert closed_rows[:len(prefix)] == prefix and updated[:-1] == marks and updated[-1][0] == epoch
        exits = [e for e in closed_rows if e["payload"].get("command", {}).get("action") == "EXIT_PRINCIPAL"]
        exit_event, = exits
        assert ack["sequence"] < exit_event["sequence"]
        _proof(cli, exit_event, withdraw, receipt, [dict(book="desk-tickets", amount="800")])
        trades = [e for e in closed_rows if e["type"] == "FILL_APPLIED"]
        assert len(trades) == epoch - 2
        if trades:
            assert trades[0]["payload"]["report"]["client_order_id"] == initial["client_order_id"]
        prefix, marks = closed_rows, updated
        print("PASS epoch", epoch, "one exit", exit_event["event_id"], "head", len(prefix),
              prefix[-1]["event_id"], "fills", len(trades), "new writes 0", flush=True)
