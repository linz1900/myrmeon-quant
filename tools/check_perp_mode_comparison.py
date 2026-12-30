"""Compare native Replay with a separate loopback PAPER owner on the same PERP events."""
from decimal import Decimal as D
from hashlib import sha256
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from verify_paper_perp_maintenance import Reader, endpoint, frame, port, read, save, wait, wire

SCOPE = dict(venue="binance-usdm", instrument="BTCUSDT", product="PERP")
POLICY = dict(initial_margin_bps=2000, maintenance_margin_bps=500)
BOOK = dict(schema="myrmeon-source-binding/1", alias="depth", **SCOPE, channel="BOOK_SNAPSHOT",
            schema_version="controlled/1", required_fields=["bids", "asks", "best_bid", "best_ask"],
            required_depth=1, freshness_ns=5_000_000_000, authorized_scope="data:controlled")
RATE = dict(BOOK, alias="rate", channel="PERP_FUNDING", required_depth=0, required_fields=["funding_rate"])
MARK = dict(BOOK, alias="risk-mark", channel="PERP_MARK", required_depth=0, required_fields=["mark_price"])
COMMON = dict(base="BTC", quote="USDT", balances=dict(BTC="0", USDT="500"), fee_bps=10,
              allocations=[dict(strategy="test", asset="USDT", amount="500")], perp=POLICY)
TIMELINE = "local-perp"
RISK = dict(capital=dict(policy="FIXED_CAPITAL", cap="500"), risk_contract_version="risk/1",
            order_deadline_ns=5_000_000_000, limits=dict(min_order_notional="0.01", max_order_notional="2000",
            max_in_flight_notional="10000", max_open_orders=8, price_band_bps=500))
CAPS = ["READ_MARKET", "PERP_IOC"]
PLAN = dict(schema="myrmeon-calculation-plan/1", plan_id="linear", max_depth=6, max_nodes=15,
            instances=[], edges=[], artifact_digest="0"*64)


def rule(name, bid, mark, rate, target):
    def equal(source, field, value):
        return dict(kind="COMPARE", left=dict(kind="RAW_FIELD", alias=source["alias"], field=field),
                    op="EQ", right=dict(kind="CONST", value=value))

    return dict(id=name, when=dict(kind="AND", items=[
        equal(BOOK, "best_bid", bid), equal(MARK, "mark_price", mark), equal(RATE, "funding_rate", rate)]),
        action=dict(kind="TARGET_POSITION_IOC", price_offset_bps=0, quantity=dict(kind="CONST", value=target)))


PROGRAM = dict(schema="myrmeon-strategy-ir/1", rules=[
    rule("open", "100", "101", "0.001", "2"), rule("reduce", "110", "107", "-0.002", "1"),
    rule("close", "98", "97", "-0.002", "0")])
STRATEGY = dict(component_plan=PLAN, decision_triggers=["BOOK_SNAPSHOT"],
                authorized_capabilities=CAPS, program=PROGRAM)


def canonical(row):
    return json.dumps(row, sort_keys=True, separators=(",", ":")).encode()


class Tape(Reader):
    def __init__(self, config, boot):
        self.timeline, self.seq = TIMELINE, 0
        self.books, self.mark_binding = [BOOK], MARK
        self.sock = socket.create_connection(endpoint(config["bind"]), timeout=3)
        self.sock.sendall(wire(dict(type="HELLO", role="READER", token=config["token"], pid=os.getpid(),
                                    logical_session="controlled-perp-reader", boot_namespace=boot)))
        assert frame(self.sock)[1]["type"] == "WELCOME"
        sources = [BOOK, RATE, MARK]
        capability = dict(venue=BOOK["venue"], product="PERP", channels=[b["channel"] for b in sources],
                          max_depth=1, supports_history=False, schema_version=BOOK["schema_version"])
        self.sock.sendall(wire(dict(type="READER_CAPABILITY", feed="controlled-loopback", capability=capability,
                                    bindings=sources, qualification={"controlled": True})))
        assert frame(self.sock)[1]["type"] == "READER_AUTHORIZED"
        self.events = []

    def event(self, binding, payload, at, status):
        row = super().event(binding, payload, at, status)
        row["digest"] = sha256(canonical({k: v for k, v in row.items() if k != "logical_time"})).hexdigest()
        self.events.append(row)
        return row

    def rate(self, rate):
        self.seq += 1
        at = time.time_ns()
        payload = dict(kind="PERP_FUNDING", rate=rate, next_funding_ns=at + 50_000_000)
        event = self.event(RATE, payload, at, "COMPLETE")
        self.sock.sendall(wire(dict(type="MARKET_EVENT", events=[event], published_utc_ns=time.time_ns())))


def replay(bins, out, events, domain):
    out.mkdir()
    feeds, pins = [], []
    for source in (BOOK, RATE, MARK):
        alias = source["alias"]
        path = out / (alias + ".jsonl")
        rows = [e for e in events if e["binding"] == source]
        data = b"".join(canonical(e) + b"\n" for e in rows)
        path.write_bytes(data)
        feeds.append(dict(source=alias, path=str(path), format="NORMALIZED_MARKET_EVENT_JSONL",
                          provenance=rows[0]["provenance"], rules_version=rows[0]["rules_version"]))
        pins.append(dict(alias=alias, sha256=sha256(data).hexdigest()))
    cfg = dict(**COMMON, logical_run=domain["domain_id"], timeline=TIMELINE, mode="BACKTEST", product="PERP",
               domain={k: v for k, v in domain.items() if k != "product"},
               strategy=dict(id="test", version="v1", **STRATEGY),
               source_bindings=[BOOK, RATE, MARK], historical_feeds=feeds, research_input=pins,
               risk=RISK, runs=2, max_events=500)
    # Exercise both accepted locations with a non-default rate. PAPER uses
    # the top level. A Replay fallback would halve the posted margin.
    cfg["domain"]["perp"] = cfg.pop("perp")
    save(out/"config.json", cfg)
    subprocess.run([bins/"myrmeon-replay.exe", "--config", out/"config.json", "--out", out/"report.json"],
                   check=True, timeout=25, stdout=subprocess.DEVNULL)
    result = read(out/"report.json")
    assert result["outcome"]["status"] == "COMPLETE" and result["deterministic"]
    assert result["mode"] == "BACKTEST" and result["driver_boundary"] == "BACKTEST_IN_PROCESS"
    return result


def restore(service, start, out, fills):
    # Recreate the peer statement using actual venue trades. Funding rate is a
    # price observation, never an income row. These three trades end flat.
    cash = D("500")
    qty = D(0)
    for fill in fills:
        change = D(fill["qty"]) * (1 if fill["side"] == "BUY" else -1)
        qty += change
        cash -= change * D(fill["price"]) + D(fill["fee"])
    assert qty == 0 and cash == D("507.57198")
    domain = service["domain"]
    at = time.time_ns()
    statement = dict(schema="myrmeon-account-witness/1", risk_domain=domain["risk_domain"],
        venue=SCOPE["venue"], account=domain["account"], product="PERP", cutoff_ns=at,
        coverage=dict(from_ns=0, through_ns=at, complete=True), settlements=[],
        balances=[dict(asset="USDT", free=str(cash), locked="0"), dict(asset="BTC", free="0", locked="0")],
        positions=[dict(instrument=SCOPE["instrument"], qty="0", margin="0")])
    save(out/"wallet.json", statement)
    service["recovery"]["account_witness"] = str(out/"wallet.json")
    service["strategy_management"]["managed_strategies"] = ["test"]
    _, ready = start("restored", "trading-service", service)
    assert ready["stopped"] and ready["restore_epoch"] == 2
    def recovered():
        row = read(Path(service["status_file"]))
        if row.get("restore_epoch") == 2 and row["economic_restore_complete"] and row["journal_durable"] == row["seq"]:
            return row
    status = wait(recovered, "durable PAPER recovery")
    assert status["stopped"] and status["gateway_stopped"] and status["fills"] == 3 and status["gateway_sent"] == 0
    save(out/"restored.json", status)
    views = {}
    with socket.create_connection(endpoint(service["bind"]), timeout=3) as control:
        control.sendall(wire(dict(type="HELLO", role="CONTROL", token=service["token"],
            boot_namespace=ready["boot_namespace"], logical_session="stopped-owner-view", pid=os.getpid())))
        assert frame(control)[1]["type"] == "WELCOME"
        for section in ("assets", "positions", "performance", "fees", "orders"):
            control.sendall(wire(dict(type="STRATEGY_CONTROL", action="strategy-view",
                protocol="myrmeon-strategy-control/1", control_token=service["control_token"], scope=ready["scope"],
                mode="PAPER", principal="controlled-local",
                request=dict(section=section, strategy_id="test", offset=0, limit=10))))
            result = frame(control)[1]
            assert result["status"] == "OK" and result["strategy_id"] == "test", result
            views[section] = result["data"]
    save(out/"restored-books.json", views)
    return views


def paper(bins, root, out, db):
    pg = read(root/"test.json")["pg"]
    assert pg["host"] == "127.0.0.1" and pg["database"] == "interval_test"
    uid = "linear" + secrets.token_hex(6)
    domain = dict(domain_id=uid, risk_domain=uid, account=uid, **SCOPE)
    common = dict(boot_file=str(root/"boot"), token=secrets.token_hex(16))
    journal = dict(**common, bind=port(), timeline=TIMELINE, pg=pg, max_received=32768, state_dir=str(root/"journal"))
    venue = dict(**common, bind=port(), timeline=TIMELINE, tape_path=str(root/"tape.jsonl"), **SCOPE, account=uid,
                 base="BTC", quote="USDT", base_liquidity="1000", quote_liquidity="1000000", fee_bps=COMMON["fee_bps"])
    service = dict(**common, **COMMON, bind=port(), timeline=TIMELINE, mode="PAPER", logical_run=uid,
        control_token=secrets.token_hex(16), client_namespace=uid, domain=domain,
        status_file=str(root/"status.json"), stop_file=str(root/"stop.json"),
        journal=dict(addr=journal["bind"], token=common["token"]), venue=dict(addr=venue["bind"], token=common["token"]),
        recovery=dict(pg=pg, venue_tape=venue["tape_path"], approval_file=str(root/"approvals.json")),
        inventory=[], **RISK,
        strategy_management=dict(principal="controlled-local", approvals_file=str(root/"approvals.json"), managed_strategies=[]),
        rate_capacity=1000, rate_refill_per_second=1000, allow_auto_recovery=True,
        market_sources=[dict(**SCOPE, authorized_scope=BOOK["authorized_scope"])])
    worker = dict(**common, **SCOPE, **STRATEGY, mode="PAPER", logical_run=uid, engine="component-plan",
                  strategy_id="test", service_addr=service["bind"], source_bindings=[BOOK, RATE, MARK],
                  state_path=str(root/"worker-state"), log_path=str(out/"worker.jsonl"), report_path=str(root/"report"))
    children = []

    def start(name, exe, config):
        cfg = root / (name+".json")
        ready = root / (name+"-ready")
        save(cfg, dict(config, ready_file=str(ready)))
        with (out/(name+".log")).open("wb") as log:
            child = subprocess.Popen([bins/("myrmeon-"+exe+".exe"), "--config", cfg], stdout=log, stderr=log)
        children.append(child)

        def started():
            assert child.poll() is None, name
            return read(ready)
        return child, wait(started, name)

    def stop(child):
        if child.poll() is None:
            child.terminate()
        child.wait(10)

    def status():
        return read(root/"status.json")

    def durable(count):
        row = status()
        assert not row["stopped"] and row["fills"] <= count, (count, row["fills"], row.get("stop_reason"))
        if row["fills"] == count and row["journal_durable"] == row["seq"] and not row["open_orders"]:
            return row

    def decisions():
        return [json.loads(row) for row in (out/"worker.jsonl").read_bytes().splitlines()]

    def quote(bid, orders):
        reader.cut(bid, snapshot=True)
        count = sum(e["binding"] == BOOK for e in reader.events)
        wait(lambda: len(decisions()) >= count, "worker decision")
        rows = decisions()
        assert len(rows) == count and rows[-1]["orders"] == orders, (bid, rows[-1])
        assert rows[-1]["disposition"]["disposition"] == "ACCEPTED"
        wait(lambda: status()["last_cut_sequence"] == reader.seq, "market progress")

    reader = None
    try:
        start("journal", "journal", journal)
        start("venue", "sim-venue", venue)
        server, ready = start("service", "trading-service", service)
        assert ready["economic_restore_complete"] and ready["perp_margin"] == POLICY
        reader = Tape(service, ready["boot_namespace"])
        work, _ = start("worker", "strategy-worker", worker)
        reader.rate("0")
        reader.mark("101")
        mark_digest = reader.events[-1]["digest"]
        quote("100", 0)  # The quote alone cannot open the position.
        reader.rate("0.001")
        for step, (bid, mark) in enumerate([("100", "101"), ("110", "107"), ("98", "97")], 1):
            if step > 1:
                reader.mark(mark)
                mark_digest = reader.events[-1]["digest"]
            quote(bid, 1)
            row = wait(lambda: durable(step), "durable fill "+bid, seconds=6)
            save(out/f"paper-{step}.json", row)
            assert row["mode"] == "PAPER" and row["gateway_sent"] == step
            risk = row["perp_maintenance"]
            assert risk["fresh_mark"] == mark_digest and risk["first_confirmed_breach"] is None
            assert risk["margin_params"] == POLICY and risk["liquidation_model"] == "UNMODELED"
            if step == 1:
                reader.mark("107")
                quote("110", 0)  # Correct depth and mark, but still the opening rate.
                reader.rate("-0.002")
                funding_at = reader.events[-1]["payload"]["next_funding_ns"]
                time.sleep(.07)
                reader.mark("108")
                quote("110", 0)  # Correct depth and new rate, but a different mark.
                assert reader.events[-1]["occurred_at_ns"] > funding_at
            else:
                quote("103", 0)
            account = read(root/"worker-state")["account"]
            save(out/f"account-{step}.json", account)
        stop(work)
        reader.sock.close()
        stop(server)
        tape = Path(venue["tape_path"])
        original = tape.read_bytes()
        fills = [json.loads(line)["payload"] for line in original.splitlines()]
        save(out/"venue-fills.json", fills)
        views = restore(service, start, out, fills)
        assert tape.read_bytes() == original
        cursor = db.cursor()
        cursor.execute("""SELECT payload FROM myrmeon_journal.journal_events
            WHERE stream_id=%s ORDER BY epoch,sequence""", ("domain:"+uid,))
        history = [row[0] for row in cursor.fetchall()]
        save(out/"journal.json", history)
        return reader.events, domain, views
    finally:
        if reader:
            reader.sock.close()
            save(out/"events.json", reader.events)
        if (root/"status.json").exists():
            save(out/"last.json", status())
        for child in reversed(children):
            stop(child)


def unique_ids(rows, *keys):
    for key in keys:
        values = [row[key] for row in rows]
        assert all(isinstance(v, str) and v for v in values) and len(set(values)) == len(rows), key


def check_orders(history, views, decisions, venue, result):
    """Each mode has its own identifiers. Join them before comparing economics."""
    replay = result["orders_log"]
    unique_ids(replay, "decision", "logical_order_id", "client_order_id", "venue_order_id")
    unique_ids(result["fills_log"], "native_trade_id")
    unique_ids(views["orders"], "id", "client_order_id", "venue_order_id", "attempt_id")
    unique_ids(venue, "native_trade_id", "client_order_id", "venue_order_id")
    restored = {o["client_order_id"]: o for o in views["orders"]}
    actions = [d for d in decisions if d["orders"]]
    lifecycle = [[e for e in history if e["type"] == kind] for kind in
                 ("ORDER_INSTALLED", "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL")]
    assert len(actions) == len(venue) == len(restored) == 3 and all(len(rows) == 3 for rows in lifecycle)
    unique_ids(lifecycle[2], "fill_ref")
    for i, (installed, ack, posted, terminal) in enumerate(zip(*lifecycle)):
        backtest, simulated = replay[i], result["fills_log"][i]
        assert all(backtest[k] == simulated[k] for k in ("logical_order_id", "client_order_id", "venue_order_id"))
        assert backtest["state"] == backtest["venue_disposition"] == "FILLED"
        assert backtest["limit_price"] == simulated["price"]
        assert backtest["report_visible_at_ns"] == simulated["visible_at_ns"]
        decision, trade = actions[i], venue[i]
        original, = decision["original_proposal"]["actions"]
        approved, = decision["receipt"]["order_refs"]
        placed = installed["payload"]
        order = restored[trade["client_order_id"]]
        assert original["kind"] == "PLACE_IOC" and approved["mode"] == "PAPER"
        assert placed["decision_key"] == decision["decision_key"] == decision["receipt"]["decision_key"]
        assert installed["sequence"] < ack["sequence"] < posted["sequence"] < terminal["sequence"]
        assert decision["orders"] == [approved["logical_order_id"]] == [placed["order_id"]] == [order["id"]]
        for event in (installed, ack, posted, terminal):
            assert event["strategy_instance"] == "test" and event["order_ref"] == order["id"]
        assert all(e["attempt_ref"] == order["attempt_id"] for e in (ack, posted, terminal))
        assert posted["fill_ref"] == posted["payload"]["fill_ref"]
        report = posted["payload"]["report"]
        assert terminal["payload"]["report"] == report and report["kind"] == "FILLED"
        assert report["account"] == approved["domain"] == result["logical_run"]
        assert all(row["client_order_id"] == trade["client_order_id"]
                   for row in (placed, approved, order, ack["payload"]["report"], report))
        assert all(row["venue_order_id"] == trade["venue_order_id"]
                   for row in (order, ack["payload"], ack["payload"]["report"], report))
        assert all(report[k] == trade[k] for k in ("native_trade_id", "instrument", "qty", "price", "fee", "fee_asset"))
        assert terminal["payload"]["state"] == order["state"] == "FILLED"
        assert placed["reduce_only"] == order["reduce_only"] == (trade["side"] == "SELL")
        assert not placed["close_only"] and not order["close_only"]
        assert all(row["filled_qty"] == trade["qty"] for row in (terminal["payload"], order, backtest))
        assert order["terminal_cumulative_qty"] == trade["qty"] and order["fees"] == trade["fee"]
        for row in (original, approved, placed, order, backtest):
            assert all(row[k] == v for k, v in SCOPE.items())
            assert all(row[k] == trade[k] for k in ("side", "qty", "price"))


def compare(out, events, views, result):
    """Independent linear-contract arithmetic against each durable settlement."""
    assert result["market_events"] == result["input"]["processed_events"] == len(events) == 16
    counts = {k: result[k] for k in ("decisions", "no_order", "rejected", "duplicates")}
    assert counts == dict(decisions=3, no_order=5, rejected=0, duplicates=0)
    assert result["semantic_projection"]["decisions"] == 8
    assert result["orders"] == result["fills"] == len(result["fills_log"]) == len(result["orders_log"]) == 3
    execution = result["execution_summary"]
    assert execution["economic_path_verified_through_cutoff"] and execution["open_order_obligations"] == 0
    checks = execution["perp_maintenance"]
    assert checks["checked_position_observations"] > 0 and checks["observations_without_fresh_mark"] == 0
    assert checks["first_breach"] is None
    assumptions = result["simulation_assumptions"]
    assert assumptions["capital_authorization"] == RISK["capital"]
    assert all(assumptions["risk_limits"][k] == v for k, v in RISK["limits"].items())
    assert all(assumptions["perp"][k] == v for k, v in POLICY.items())
    assert assumptions["perp"]["quantity_unit"] == "BASE_ASSET"
    assert assumptions["perp"]["contract_multiplier"] == "1"
    assert assumptions["perp"]["funding_settlement_model"] is None
    assert assumptions["perp"]["liquidation_execution_model"] is None

    history = read(out/"journal.json")
    assert history[0]["type"] == "PAPER_PERP_MARGIN_POLICY_INSTALLED" and history[0]["payload"] == POLICY
    corrections = [e["payload"] for e in history if e["type"] == "RECOVERY_OBSERVED"]
    correction, = corrections
    assert correction["disposition"] == "ACCOUNT_DIFFERENCES" and correction["differences"] == []
    assert correction["witness"] == read(out/"wallet.json")
    decisions = [e["payload"] for e in history if e["type"] == "DECISION_ACCEPTED"]
    books = [e for e in events if e["binding"] == BOOK]
    worker = [json.loads(line) for line in (out/"worker.jsonl").read_bytes().splitlines()]
    assert len(books) == len(decisions) == len(worker) == 8
    unique_ids(decisions, "decision_key")
    assert not any(e["type"] == "DECISION_REJECTED" for e in history)
    assert [w["orders"] for w in worker] == [0, 1, 0, 0, 1, 0, 1, 0]
    for decision, tick, receipt in zip(decisions, books, worker):
        cut = decision["original_proposal"]["cut_ref"]
        assert decision["decision_key"] == receipt["decision"]
        assert cut["source_identity"] == tick["occurrence"] and cut["available_at_ns"] == tick["available_at_ns"]
        assert len(decision["orders"]) == receipt["orders"]
        assert decision["receipt"]["disposition"] == receipt["disposition"] == dict(code=None, disposition="ACCEPTED")
        if not receipt["orders"]:
            assert not decision["receipt"]["order_refs"] and decision["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
    # A rate update during the open position crosses the announced time before
    # the next cut. Neither venue has supplied a cash settlement.
    rates = [e for e in events if e["binding"] == RATE]
    observed = [e["payload"]["rate"] for e in rates]
    assert observed == ["0", "0.001", "-0.002"]
    funding_at = rates[-1]["payload"]["next_funding_ns"]
    assert books[2]["available_at_ns"] < rates[-1]["available_at_ns"] < funding_at < books[3]["available_at_ns"]
    marks = [e for e in events if e["binding"] == MARK]
    assert [e["payload"]["price"] for e in marks] == ["101", "107", "108", "107", "97"]
    assert [b["payload"]["bids"][0]["price"] for b in books] == ["100", "100", "110", "110", "110", "103", "98", "103"]

    venue = read(out/"venue-fills.json")
    postings = [e["payload"] for e in history if e["type"] == "FILL_APPLIED"]
    check_orders(history, views, decisions, venue, result)
    assert venue[0]["at_ns"] < rates[-1]["available_at_ns"] < funding_at < venue[1]["at_ns"]
    # Replay emits both pre-fill and post-fill points at the same timestamp.
    curve = {point["at_ns"]: D(point["equity"]) for point in result["equity_curve"]}
    assert result["equity_summary"]["unvalued_observations"] == 0
    assert curve[books[0]["available_at_ns"]] == D("500")
    assert curve[books[2]["available_at_ns"]] == curve[rates[-1]["available_at_ns"]] == D("513.77998")
    assert curve[books[3]["available_at_ns"]] == D("515.77998")
    cash, margin, gross, fees = D("500"), D(0), D(0), D(0)
    entry = D("100.01")
    stages = []
    for i, (side, price, size, left, index, mark_index) in enumerate([
            ("BUY", entry, 2, 2, 1, 0), ("SELL", D("110"), 1, 1, 4, 3), ("SELL", D("98"), 1, 0, 6, 4)]):
        fee = size * price / 1000
        added = entry * size / 5 if i == 0 else D(0)
        released = entry * size / 5 if i else D(0)
        profit = (price - entry) * size
        margin += added - released
        cash += profit + released - added - fee
        gross += profit
        fees += fee
        mark = D(marks[mark_index]["payload"]["price"])
        equity = cash + margin + left * (mark - entry)
        at = books[index]["available_at_ns"]
        assert curve[at] == equity and result["fills_log"][i]["visible_at_ns"] == at
        assert result["orders_log"][i]["created_at_ns"] == at
        for fill in (result["fills_log"][i], venue[i]):
            assert (fill["side"], fill["instrument"], fill["fee_asset"]) == (side, "BTCUSDT", "USDT")
            assert (D(fill["price"]), D(fill["qty"]), D(fill["fee"])) == (price, size, fee)
        posted = postings[i]
        assert all(posted[k] == venue[i][k] for k in ("client_order_id", "native_trade_id", "price", "qty", "fee"))
        settled = posted["perp_settlement"]
        assert settled["flat"] == (left == 0)
        for key, value in dict(fee=fee, realized_pnl=profit, position_qty_after=left,
                               margin_added=added, margin_released=released).items():
            assert D(settled[key]) == value, (key, settled[key], value)
        account = read(out/f"account-{i+1}.json")
        assert D(account["position"]) == D(account["projected_position"]) == left
        assert D(account["cash_free"]) == cash and D(account["base_free"]) == 0
        state = read(out/f"paper-{i+1}.json")
        assert state["perp_maintenance"]["fresh_mark"] == marks[mark_index]["digest"]
        positions = state["responsibilities"]["positions"]
        assert not state["responsibilities"]["reserved"]
        if left:
            position, = positions
            assert position["strategy"] == "test" and position["instrument"] == "BTCUSDT"
            assert D(position["margin"]) == margin and D(position["quantity"]) == left
        else:
            assert not positions and margin == 0
        stages.append(dict(side=side, qty=size, price=str(price), fee=str(fee), position=left, mark=str(mark),
                           margin=str(margin), cash=str(cash), derived_paper_equity=str(equity), replay_equity=str(curve[at])))
    assert gross == D("7.98") and fees == D("0.40802") and cash == 500 + gross - fees == D("507.57198")
    assert D(result["equity_summary"]["closing_equity"]) == cash
    replay_book, = result["ledger"]["strategies"]
    assert replay_book["balances"] == views["assets"]["balances"] == [dict(asset="USDT", free=str(cash), reserved="0")]
    assert views["fees"] == dict(non_quote_fees=[], quote_asset="USDT", quote_fees=str(fees))
    flat, = views["positions"]
    assert flat["product"] == "PERPETUAL" and flat["fill_count"] == 3
    assert all(D(flat[k]) == 0 for k in ("qty", "entry_price", "margin", "open_entry_fees", "realized_remainder_raw"))
    assert D(flat["realized_pnl"]) == gross and D(flat["fees_paid"]) == fees
    for perf in [views["performance"], replay_book]:
        assert perf["realized_pnl_status"] == "VALUED" and not perf["unavailable_reasons"]
        assert perf["strategy"] == "test" and perf["quote_asset"] == "USDT"
        assert D(perf["gross_realized_pnl"]) == gross and D(perf["funding_cashflow"]) == 0
        assert D(perf["fees_paid"]) == D(perf["realized_fees"]) == fees
        assert D(perf["realized_buy_fees"]) == D("0.20002") and D(perf["realized_sell_fees"]) == D("0.208")
        assert D(perf["realized_pnl"]) == D(perf["net_realized_pnl"]) == gross - fees
    assert views["performance"]["execution_metrics"] == dict(fills=3, orders=3, unknown_orders=0, unresolved_orders=0)
    return dict(stages=stages, event_sha256=sha256(canonical(events)).hexdigest(),
                normalized_events=len(events), strategy_sha256=sha256(canonical(STRATEGY)).hexdigest(),
                replay_runs=result["runs"], replay_counts=counts, paper_restore_epoch=2,
                observed_rates=observed, funding_cashflow="0", verified_order_fill_pairs_per_mode=3,
                gross=str(gross), fees=str(fees), net=str(gross-fees), closing_cash=str(cash),
                scope="Synthetic one-way margin. No funding settlement or liquidation model.")


def main():
    if len(sys.argv) != 4 or not __debug__:
        raise SystemExit("check_perp_mode_comparison.py BIN_DIR PG_BIN NEW_OUTPUT")
    bins, pg_bin, out = [Path(p).resolve() for p in sys.argv[1:]]
    out.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir=out) as temp:
        root = Path(temp)
        for key in ("MYRMEON_DATA_ROOT", "APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME", "TEMP", "TMP"):
            os.environ[key] = temp
        from check_supervised_execution import database
        with database(root, pg_bin) as db:
            events, domain, views = paper(bins, root, out, db)
        result = replay(bins, out/"replay", events, domain)
        summary = compare(out, events, views, result)
        summary["binaries"] = {name: sha256((bins/f"myrmeon-{name}.exe").read_bytes()).hexdigest()
                               for name in ("replay", "trading-service", "strategy-worker", "journal", "sim-venue")}
        save(out/"summary.json", summary)
        print("PASS independent native Replay and PAPER through stopped recovery", summary, flush=True)


if __name__ == "__main__":
    main()
