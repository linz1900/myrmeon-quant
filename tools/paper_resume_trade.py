"""A controlled depth stream for one fresh managed PAPER sale after two restarts."""
import hashlib
import json
from pathlib import Path
import socket
from threading import Event, Lock, Thread
import time

from check_strategy_paper import cli, read, save
from clean_paper_restore import strategy
from paper_first_fee import HOLD, enabled as first_fee_enabled, read_fact
from paper_pause_witness import _buy_hold, _chain, _order_fills, _quote_fee, _settled_trades
from paper_resume_probe import decision_book, economic_decision, market_images, stop_resumed


class TradeFeed:
    """Use the Reader's controlled TCP adapter only on the second restart."""

    def __init__(self, lane, stack):
        self.lane = lane
        self.listener = stack.enter_context(socket.socket())
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(1)
        self.listener.settimeout(8)
        config = read(lane / "reader.json")
        dataset = Path(config.pop("dataset"))
        assert dataset == (lane / "fixture-depth.jsonl").resolve()
        assert config["feed_mode"] == "wire" and config["wire_protocol"] == "binance-spot"
        assert not config.get("wire_public_ws") and not config.get("wire_public_addr")
        config.update(wire_loopback_addr="127.0.0.1:%d" % self.listener.getsockname()[1],
                      interval_ms=10, max_reconnects=0)
        save(lane / "reader.json", config)
        self.lock = Lock()

    def connect(self, stack):
        self.client = stack.enter_context(self.listener.accept()[0])
        self.client.settimeout(2)
        done = Event()

        def heartbeat():
            # The Reader skips blank lines. Keep the 500 ms TCP read alive
            # without advancing the book during checkpoint verification.
            while not done.wait(.1):
                try:
                    self.send(b"\n")
                except OSError:
                    return

        thread = Thread(target=heartbeat, daemon=True)
        thread.start()
        stack.callback(thread.join)
        stack.callback(done.set)

    def send(self, data):
        with self.lock:
            self.client.sendall(data)

    def prime(self):
        # Replay the original snapshot and deltas through one update beyond
        # the highest SimVenue cursor. The Worker is still PAUSED.
        self.before = market_images(self.lane)[-1]["seq"] + 1
        frames = (self.lane / "fixture-depth.jsonl").read_bytes().splitlines()[:self.before]
        assert len(frames) == self.before and self.before >= 2
        self.last_update = json.loads(frames[-1])["u"]
        self.send(b"\n".join(frames) + b"\n")

    def baseline(self, control, until):
        until(lambda: control()["last_cut_sequence"] == self.before, "all paused Reader frames consumed")
        until(lambda: market_images(self.lane)[-1]["seq"] == self.before, "paused baseline at SimVenue")
        assert all(m["bids"][0]["price"] == "100" and m["asks"][0]["price"] == "101"
                   for m in market_images(self.lane))

    def refresh_paused(self, control, until, buy_fills, *, qty="52"):
        # Veto probes can outlive the original book. Publish a new non-sale
        # depth change while paused, with the original freshness rules intact.
        self.baseline(control, until)
        frame = self.update(1, qty, bid="100")
        self.last_update = frame["u"]
        self.before += 1
        self.baseline(control, until)
        book = market_images(self.lane)[-1]
        assert book["trade_prefix"] == buy_fills and book["bids"][0] == dict(price="100", qty=qty)
        status = control()
        assert status["gateway_stopped"] and status["gateway_sent"] == 0 and status["fills"] == buy_fills
        print("PASS new paused book before launch", self.before, frame["u"], "trades", buy_fills, flush=True)

    def update(self, offset, qty, *, bid="100.5"):
        # Stay inside the snapshot spread. A replacement ask outside the
        # seeded depth would make this a partial book at required_depth=2.
        update = self.last_update + offset
        frame = dict(e="depthUpdate", s="BTCUSDT", E=time.time_ns() // 1_000_000, U=update, u=update,
                     b=[[bid, qty]], a=[["101", "50"]])
        self.send(json.dumps(frame).encode("ascii") + b"\n")
        return frame

    def sell_signal(self):
        self.sale = self.update(1, "50")

    def confirm_flat(self, *, offset=2):
        self.followup = self.update(offset, "51")


def check_signal(lane, proposal, frame, sequence, prefix, until, *, bid="100.5"):
    cut = proposal["cut_ref"]
    occurrence = f"depth:{frame['u']}"
    assert cut["apply_sequence"] == sequence and cut["source_identity"] == occurrence
    assert cut["occurred_at_ns"] == frame["E"] * 1_000_000
    trigger = proposal["trigger_key"]
    assert trigger["channel"] == "BOOK_DELTA" and trigger["mode"] == "PAPER"
    assert json.loads(trigger["canonical_occurrence_key"]) == [
        "binance-spot", "SPOT", "BTCUSDT", "BOOK_DELTA", occurrence]
    book = decision_book(lane, proposal, until, trade_prefix=prefix)
    assert len(book["bids"]) == len(book["asks"]) == 2
    assert frame["b"][0][0] == bid and book["bids"][0] == dict(price=bid, qty=frame["b"][0][1])
    assert book["asks"][0]["price"] == "101"


def trade_events(db, stream, *, include_acks=False):
    cursor = db.cursor()
    try:
        cursor.execute("""
            SELECT e.epoch, e.sequence, e.auth_generation, e.event_type,
                   e.payload->>'order_ref', e.payload->'payload',
                   e.payload->>'strategy_instance', s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.stream_id = %s AND (
                   e.event_type IN ('DECISION_ACCEPTED', 'DECISION_REJECTED', 'ORDER_INSTALLED', 'FILL_APPLIED',
                                    'ORDER_TERMINAL')
                   OR (%s AND e.event_type = 'ORDER_ACKNOWLEDGED')
                   OR (e.event_type = 'TRANSPORT_INSTALLED'
                       AND e.payload->'payload'->>'kind' IN ('WRITER_STARTED', 'HANDED_OFF')))
             ORDER BY e.epoch, e.sequence
        """, (stream, include_acks))
        return cursor.fetchall()
    finally:
        cursor.close()


def settlement_epoch(saved):
    schema = saved["pause"]["schema"]
    if saved.get("interleaved"):
        assert saved["fee_confirmation"] and saved["partial"]
    if saved.get("partial"):
        assert schema == "myrmeon-paper-pause/4" and saved["settled_epoch"] == 1
        assert not saved.get("split") and saved["buy_fills"] == 4
    if saved.get("split"):
        assert schema == "myrmeon-paper-pause/4" and saved["settled_epoch"] == 2
    if schema == "myrmeon-paper-pause/4":
        pending = saved["pause"]["pending_order"]
        assert pending["schema"] == "myrmeon-paper-pending-batch/1" and len(pending["orders"]) == 2
        assert ("sibling_order" in pending) == saved.get("interleaved", False)
        assert saved["buys"] == 3 and saved["settled_epoch"] in (1, 2)
        return saved["settled_epoch"]
    if schema != "myrmeon-paper-pause/3":
        assert saved.get("buys", 1) in (1, 2)
        assert "settled_epoch" not in saved
        return None
    assert saved["buys"] == 2 and saved["settled_epoch"] in (1, 2)
    return saved["settled_epoch"]


def _interleaved_execution(writes, order_ids, prefix):
    """Bind the first sibling posting to the gap between the two target fills."""
    sibling, first, second = order_ids[:3]
    fill, terminal = "FILL_APPLIED", "ORDER_TERMINAL"
    sequence = [(first, fill), (sibling, fill), (sibling, terminal),
                (first, fill), (first, terminal), (second, fill), (second, terminal)]
    if len(order_ids) == 4:
        sequence.extend([(order_ids[3], fill), (order_ids[3], terminal)])
    rows = [row for row in writes if row[3] in (fill, terminal)]
    assert [(row[4], row[3]) for row in rows] == sequence
    assert [(row[0], row[1]) for row in rows[:7]] == [(1, prefix + n) for n in range(1, 8)]
    assert [row[5]["native_trade_id"] for row in rows[:7] if row[3] == fill] == [
        f"binance-spott{i}" for i in (2, 1, 3, 4)]


def check_execution(lane, events, saved, sale=None, generation=None):
    """Join each ordered receipt to its own durable SQL events and chained venue fill."""
    buys = saved.get("buys", 1)
    primary = saved["pause"]["strategy_id"]
    settled = settlement_epoch(saved)
    batch = buys == 3
    partial = saved.get("partial", False)
    assert partial == (lane / "fixture-partial").is_file()
    fee_confirmation = saved.get("fee_confirmation", False)
    assert fee_confirmation == (lane / "fixture-fee-confirmation").is_file()
    assert not fee_confirmation or partial
    interleaved = saved.get("interleaved", False)
    first_fee = saved.get("first_fee", False)
    assert first_fee == first_fee_enabled(lane) and (not first_fee or interleaved)
    marker = lane / "fixture-sibling-pending"
    assert interleaved == marker.is_file()
    if interleaved:
        assert marker.read_bytes() == b"between"
    pending = []
    if settled:
        held = saved["pause"]["pending_order"]
        pending = held["orders"] if batch else [held]
    expected = [(1, primary, "BUY", ("0.4", "0.6") if batch else ("1",))]
    if buys > 1:
        assert primary == "example-paper"
        expected.append((1, "second-paper", "BUY", ("1",)))
    if settled:
        expected.reverse()  # The sibling must already be stopped before the held purchase.
    if sale is not None:
        expected.append((3, primary, "SELL", ("1",)))
    count = buys + int(sale is not None)
    tape = (lane / "venue-tape.jsonl").read_bytes()
    assert tape.startswith(saved["tape"]) and tape.endswith(b"\n")
    assert len(list(_chain(saved["tape"]))) == buys + int(partial)
    trades = list(_chain(tape))
    journal = (lane / "venue-tape.jsonl.market-journal").read_bytes()
    # The no-order receipt probe keeps publishing market frames during recovery.
    if sale is None:
        journal = journal[:journal.rfind(b"\n") + 1]
    history = _chain(journal)
    terminals = [row for row, _ in history if row["kind"] == "TERMINAL"]
    assert len(terminals) == count
    executions = _order_fills(trades, count, partial)
    if partial:
        venue = read(lane / "venue.json")
        scope = {key: venue[key] for key in ("venue", "account", "instrument", "product")}
        _settled_trades(tape, journal, scope, venue["timeline"], buys, sale is not None, partial=True,
                        fee_confirmation=fee_confirmation)

    orders, writes = [], []
    keys, triggers = set(), set()
    for row in events:
        epoch, sequence, auth, kind, _, payload, owner, durable = row
        assert sequence <= durable and kind != "DECISION_REJECTED"
        if epoch == 2:
            assert settled == 2 and kind in ("FILL_APPLIED", "ORDER_TERMINAL")
            assert row[4] in {item["order_ref"] for item in pending}
        else:
            assert epoch in (1, 3)
        assert owner in ([primary, "second-paper"] if buys > 1 and epoch == 1 else [primary])
        if kind != "DECISION_ACCEPTED":
            writes.append(row)
            continue
        proposal, receipt = payload["original_proposal"], payload["receipt"]
        assert proposal["strategy_instance"] == proposal["decision_key"]["strategy_id"] == owner
        assert proposal["auth_generation"] == auth
        key = cli["_desk_digest"](proposal["decision_key"])
        assert key == payload["decision_key"] == receipt["decision_key"] and key not in keys
        keys.add(key)
        # Both Workers can consume the same market occurrence.
        trigger = (owner, proposal["trigger_key"]["canonical_occurrence_key"])
        assert trigger not in triggers
        triggers.add(trigger)
        assert receipt["disposition"]["disposition"] == "ACCEPTED"
        if receipt["order_refs"]:
            orders.append(row)
        else:
            assert payload["orders"] == [] and payload["actions"] == 0
            assert receipt["accepted_cursor"] == sequence

    assert len(orders) == len(expected) and len(writes) == (6 if batch else 5) * count + int(partial)
    # Each decision shares one receipt cursor across all its ordered installations.
    placements = []
    previous = None
    for accepted, (epoch, owner, side, quantities) in zip(orders, expected):
        decision = accepted[5]
        assert accepted[0] == epoch and accepted[6] == owner
        refs = decision["receipt"]["order_refs"]
        assert len(refs) == decision["actions"] == len(quantities) and not decision.get("cancellations")
        assert decision["orders"] == [ref["logical_order_id"] for ref in refs]
        assert decision["receipt"]["accepted_cursor"] == accepted[1] + len(refs)
        if previous is not None:
            if side == "SELL" and saved.get("first_zero"):
                # Only venue-bound orders are joined here. The SQL-only
                # predecessor still consumed one distinct client ordinal.
                previous += 1
                assert previous == saved["zero_events"][0]["payload"]["next_client_ordinal"]
            assert decision["next_client_ordinal"] == previous + len(refs)
        previous = decision["next_client_ordinal"]
        if side == "SELL":
            assert decision == sale and accepted[2] == generation
        if batch and owner == primary and side == "BUY":
            assert decision["orders"] == [item["order_ref"] for item in pending]
            assert decision["original_proposal"]["actions"] == [
                dict(kind="PLACE_IOC", venue="binance-spot", product="SPOT", instrument="BTCUSDT",
                     side="BUY", price="101", qty=qty) for qty in quantities]
        for offset, (ref, qty) in enumerate(zip(refs, quantities)):
            placements.append((accepted, side, offset, ref, qty))

    order_ids = [ref["logical_order_id"] for _, _, _, ref, _ in placements]
    assert len(set(order_ids)) == count
    if interleaved:
        _interleaved_execution(writes, order_ids, saved["pause"]["durable_prefix"])
    else:
        expected_fills = [order for order, execution in zip(order_ids, executions, strict=True) for _ in execution]
        assert [row[4] for row in writes if row[3] == "FILL_APPLIED"] == expected_fills
        if partial:
            assert [(row[4], row[3]) for row in writes if row[3] in ("FILL_APPLIED", "ORDER_TERMINAL")] == [
                (order, kind) for order, execution in zip(order_ids, executions, strict=True)
                for kind in ["FILL_APPLIED"] * len(execution) + ["ORDER_TERMINAL"]]
    trade_prefix = 0
    for i, (accepted, side, offset, ref, qty) in enumerate(placements):
        execution = executions[i]
        trade_prefix += len(execution)
        trade, digest = execution[-1]
        split_fill = len(execution) == 2
        epoch, decision, owner = accepted[0], accepted[5], accepted[6]
        assert ref["strategy_instance"] == owner and ref["mode"] == "PAPER"
        assert ref["auth_generation"] == accepted[2]
        assert ref["instrument"] == trade["instrument"] == "BTCUSDT"
        assert ref["venue"] == "binance-spot" and ref["product"] == "SPOT"
        assert ref["qty"] == qty
        assert trade["qty"] == ("0.2" if split_fill else qty)
        assert ref["logical_payload_digest"] == decision["payload_digest"]
        assert decision["payload_digest"] == decision["original_proposal"]["payload_digest"]
        order_id = ref["logical_order_id"]
        assert ref["client_order_id"] == trade["client_order_id"]
        assert ref["side"] == trade["side"] == side
        assert trade["price"] == ("101" if side == "BUY" else "100.5")
        gross = {"0.4": "40.4", "0.6": "60.6", "1": trade["price"]}[qty]
        assert trade["gross_quote"] == ("20.2" if split_fill else gross)
        assert trade["fee"] == _quote_fee(trade["gross_quote"], fee_confirmation) and trade["fee_asset"] == "USDT"
        if fee_confirmation:
            assert ref["reserved_cash"] == (_buy_hold(gross, True) if side == "BUY" else "0")
            assert ref["reserved_qty"] == ("0" if side == "BUY" else "1")
        terminal = terminals[i]
        assert terminal["trade_prefix"] == trade_prefix and terminal["trade_digest"] == digest
        report = terminal["report"]
        assert report["kind"] == "FILLED" and terminal["cumulative_qty"] == qty
        assert report["venue"] == ref["venue"] and terminal["product"] == ref["product"]
        assert all(report[k] == trade[k] for k in ("client_order_id", "venue_order_id", "native_trade_id",
                                                   "instrument", "qty", "price", "gross_quote", "fee", "fee_asset"))
        assert report.get("side", side) == side and report["time"]["ticks_ns"] == trade["at_ns"]
        group = [row for row in writes if row[4] == order_id]
        recovered = settled == 2 and side == "BUY" and owner == primary
        if recovered and saved.get("split"):
            # Only the second approved order remains unsettled at the epoch boundary.
            recovered = offset == 1
        if batch:
            installed, started, sent, ack, *fills, closed = group
            assert len(fills) == len(execution)
            assert ack[0] == epoch and ack[3] == "ORDER_ACKNOWLEDGED"
            assert ack[2] == ref["auth_generation"] and ack[6] == owner
            ack_report = ack[5]["report"]
            assert ack_report["kind"] == "ACCEPTED" and ack[5]["state"] == "ACKED"
            assert ack_report["client_order_id"] == trade["client_order_id"]
            assert ack_report["venue_order_id"] == ack[5]["venue_order_id"] == trade["venue_order_id"]
            if (owner == primary or interleaved) and side == "BUY":
                prefix = saved["pause"]["durable_prefix"]
                assert ack[1] <= prefix and (fills[0][0], fills[0][1]) > (1, prefix)
                item = pending[offset] if owner == primary else held["sibling_order"]
                assert item["order_ref"] == order_id
                assert item["strategy"] == owner and item["approved_digest"] == cli["_desk_digest"](ref)
                assert all(item[k] == trade[k] for k in ("client_order_id", "venue_order_id"))
                assert ref["price"] == "101" and ref["reserved_cash"] == _buy_hold(gross, fee_confirmation)
            group = [installed, started, sent, *fills, closed]
        assert [row[0] for row in group] == [epoch] * 3 + [2 if recovered else epoch] * (len(execution) + 1)
        assert all(row[6] == owner for row in group)
        assert all(row[2] == ref["auth_generation"] for row in group)
        assert [row[3] for row in group] == [
            "ORDER_INSTALLED", "TRANSPORT_INSTALLED", "TRANSPORT_INSTALLED"] + [
            "FILL_APPLIED"] * len(execution) + ["ORDER_TERMINAL"]
        installed, started, sent, *fills, closed = group
        assert installed[1] == accepted[1] + 1 + offset
        if recovered:
            report = dict(report, kind="PARTIALLY_FILLED", provenance="recovery-observed")
        if first_fee and split_fill:
            fact = read_fact(lane, trade)
            report = dict(report, fee="0")
            hold = fact["hold"]
            assert hold == fills[-1][5][HOLD] and hold["fill_sequence"] == fills[-1][1]
            assert hold["logical_order_id"] == order_id and hold["report_digest"] == cli["_desk_digest"](report)
        assert closed[5]["report"] == report and closed[5]["filled_qty"] == qty
        assert closed[5]["state"] == "FILLED"
        assert installed[5]["decision_key"] == decision["decision_key"]
        assert installed[5]["order_id"] == order_id
        assert all(installed[5][k] == ref[k] for k in ("client_order_id", "side", "price", "qty",
                                                       "auth_generation", "reserved_qty", "reserved_cash"))
        assert (started[5]["kind"], sent[5]["kind"]) == ("WRITER_STARTED", "HANDED_OFF")
        assert fills[-1][5]["report"] == report
        if fee_confirmation:
            assert closed[5]["released"] == "0"
            for row, (native, _) in zip(fills, execution, strict=True):
                deferred = first_fee and native["native_trade_id"] == "binance-spott3"
                assert (HOLD in row[5]) == deferred
                booked = "0" if deferred else native["fee"]
                assert row[5]["fee"] == booked
                assert row[5]["native_trade_id"] == native["native_trade_id"]
                detail = dict(
                    cost_basis=native["gross_quote"] if side == "BUY" else "101",
                    realized_pnl="0" if side == "BUY" else "-0.6005",
                    realized_entry_fee="0" if side == "BUY" else "0.101",
                    fee=booked, released_reservation="0")
                if deferred:
                    detail["fee_status"] = "PENDING_QUOTE_V1"
                assert row[5]["settlement"] == detail
        if partial and side == "BUY":
            for index, (row, (native, _)) in enumerate(zip(fills, execution, strict=True)):
                kind = "FILLED" if index == len(execution) - 1 else "PARTIALLY_FILLED"
                booked = "0" if first_fee and native["native_trade_id"] == "binance-spott3" else native["fee"]
                expected_report = dict(report, kind=kind, fee=booked, native_trade_id=native["native_trade_id"],
                                       time=dict(timeline=venue["timeline"], ticks_ns=native["at_ns"]))
                assert row[5]["report"] == expected_report and row[5]["kind"] == kind
                assert row[5]["settlement"]["cost_basis"] == native["gross_quote"]
                assert row[5]["settlement"]["fee"] == booked
                assert row[5]["settlement"]["realized_pnl"] == "0"
        if side == "SELL":
            assert ref["auth_generation"] == generation
            assert fills[-1][5]["settlement"]["realized_pnl"] == ("-0.6005" if fee_confirmation else "-0.5")


def check_checkpoint(state, active, payload):
    resume = state["resume"]
    receipt = payload["receipt"]
    assert state["checkpoint_digest"] == cli["_desk_digest"](
        {k: v for k, v in state.items() if k != "checkpoint_digest"})
    assert state["manifest_digest"] == active["manifest_digest"]
    assert resume["program_digest"] == active["program_digest"]
    assert resume["auth_generation"] == active["generation"] and resume["service_epoch"] == 3
    assert resume["owner_session"] == active["worker_session"]
    assert state["accepted_cursor"] == resume["accepted_cursor"] == receipt["accepted_cursor"]
    assert resume["last_decision_key"] == receipt["decision_key"]
    assert resume["pending_decisions"] == {}
    assert resume["receipt_digest"] == cli["_desk_digest"](dict(
        schema="myrmeon-worker-receipt-identity/1", last_decision_key=receipt["decision_key"],
        accepted_cursor=receipt["accepted_cursor"], receipts=[]))


def check_history(lane, active, state):
    """Reconcile the final private account with the original installation's Journal replay."""
    check_closed_history(lane, active, state["accepted_cursor"], state["account"]["base_free"],
                         state["account"]["cash_free"])


def check_fee_sibling_history(lane, saved, prefix):
    """A stopped Worker's sealed projection can predate the actual t1 posting."""
    sibling = saved["sibling"]
    assert sibling["strategy_id"] == "second-paper" and saved["fee_confirmation"]
    assert all(p.read_bytes() == data for p, data in saved["sibling_files"].items())
    frozen = read(saved["sibling_state"])["account"]
    assert frozen["cash_free"] == "98.899"
    if saved.get("interleaved"):
        assert frozen["base_free"] == frozen["position"] == "0" and frozen["projected_position"] == "1"
    else:
        assert frozen["base_free"] == "1"
    history = cli["native"]("myrmeon-control", "history", lane.resolve(), sibling["install_id"], "assets", "0", "10")
    assert history["mode"] == "PAPER" and history["status"] == "HISTORICAL" and history["source"] == "journal"
    assert all(history[k] == sibling[k] for k in ("strategy_id", "strategy_version", "install_id"))
    assert history["durable_prefix"] >= prefix and history["next_offset"] is None
    assert history["data"]["balances"] == [
        dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="98.899", reserved="0")]
    print("PASS second-paper frozen BTC", frozen["base_free"], "Journal 1 BTC + 98.899 USDT", flush=True)


def check_closed_history(lane, active, prefix, base, cash):
    """Check historical balances independently of a possibly interrupted Worker snapshot."""
    def history(section):
        result = cli["native"]("myrmeon-control", "history", lane.resolve(), active["install_id"], section, "0", "10")
        assert result["mode"] == "PAPER" and result["status"] == "HISTORICAL" and result["source"] == "journal"
        assert all(result[k] == active[k] for k in ("strategy_id", "strategy_version", "install_id"))
        assert result["durable_prefix"] >= prefix and result["next_offset"] is None
        return result["data"]

    pnl = history("performance")
    assert pnl["quote_asset"] == "USDT" and pnl["realized_pnl_status"] == "VALUED"
    assert pnl["closed_entry_cost"] == pnl["lifetime_bought"] == "101" and pnl["lifetime_sold"] == "100.5"
    assert pnl["gross_realized_pnl"] == "-0.5"
    if (lane / "fixture-fee-confirmation").is_file():
        assert base == "0" and cash == "299.2985"
        assert pnl["realized_buy_fees"] == "0.101" and pnl["realized_sell_fees"] == "0.1005"
        assert pnl["fees_paid"] == pnl["realized_fees"] == "0.2015"
        assert pnl["net_realized_pnl"] == "-0.7015"
    else:
        assert pnl["net_realized_pnl"] == "-0.5" and pnl["realized_fees"] == "0"
    assert history("positions") == []
    assert history("assets")["balances"] == [
        dict(asset="BTC", free=base, reserved="0"),
        dict(asset="USDT", free=cash, reserved="0")]
    print("PASS PAPER Journal history matches closed FIFO cost 101, net realized USDT",
          pnl["net_realized_pnl"], "and flat position", flush=True)


def _idle_receipt(path, active, payload, until):
    """Fence the next input on a Worker checkpoint, independent of the durable Journal row."""
    verified = active["resume_verified"]

    def committed():
        try:
            state = read(path)
        except (FileNotFoundError, PermissionError):
            return None
        binding = state["resume"]
        if state["accepted_cursor"] != payload["receipt"]["accepted_cursor"] or binding["pending_decisions"]:
            return None
        check_checkpoint(state, active, payload)
        assert not binding["clean_close"] and binding["input_cursor"] == verified["input_cursor"] + 2
        assert state["account"] == verified["account"]
        return state

    state = until(committed, "first NO_ORDER receipt in the resumed Worker")
    print("PASS first Worker NO_ORDER receipt", state["accepted_cursor"], "input",
          verified["input_cursor"], "to", state["resume"]["input_cursor"], flush=True)
    return state


def _deferred_publication(lane, path, active, idle_state, restored_image, case, until):
    """Change only a local candidate after the real placement reached the paused Service."""
    from check_prepared_paper_once import marker
    from paper_pause_overlap import _publish
    from paper_pause_witness import _canonical
    from paper_resume_probe import published_first

    held = marker(lane, "first-held")
    assert held["strategy"] == active["strategy_id"] and held["generation"] == active["generation"]
    assert held["owner_session"] == active["worker_session"]
    # The new anchor is the actual committed hold. The original grant and
    # handoff evidence remain unchanged on disk and in the Service.
    verified = dict(active["resume_verified"], checkpoint_generation=idle_state["checkpoint_generation"],
                    input_cursor=idle_state["resume"]["input_cursor"], accepted_cursor=idle_state["accepted_cursor"])
    expected = {held["decision_key"]: held["payload_digest"]}
    candidate = published_first(path, idle_state, dict(active, resume_verified=verified), held, until, expected)
    assert not (lane / "fixture-release").exists()
    resume = candidate["resume"]
    if case in ("idle-announced", "idle-resealed", "idle-matching"):
        from paper_pending_proof import substitute
        replacement = substitute(lane, active, restored_image, idle_state, case)
    elif case == "idle-rollback":
        assert json.loads(restored_image)["accepted_cursor"] < candidate["accepted_cursor"]
        replacement = restored_image
    else:
        if case == "idle-receipt":
            # Preserve both cursors and recompute the complete receipt identity.
            resume["last_decision_key"] = held["decision_key"]
            assert resume["last_decision_key"] != idle_state["resume"]["last_decision_key"]
            resume["receipt_digest"] = cli["_desk_digest"](dict(
                schema="myrmeon-worker-receipt-identity/1", last_decision_key=held["decision_key"],
                accepted_cursor=resume["accepted_cursor"], receipts=[]))
        else:
            assert case in ("idle-pending", "zero-pending")
            changed = hashlib.sha256(b"unrelated placement").hexdigest()
            assert changed != held["payload_digest"]
            resume["pending_decisions"] = {held["decision_key"]: changed}
            resume["pending_digest"] = cli["_desk_digest"](dict(
                schema="myrmeon-worker-pending-identity/1", pending_decisions=resume["pending_decisions"]))
        del candidate["checkpoint_digest"]
        candidate["checkpoint_digest"] = cli["_desk_digest"](candidate)
        replacement = _canonical(candidate)
    assert replacement != path.read_bytes()
    _publish(path, replacement)
    assert path.read_bytes() == replacement
    (lane / "fixture-release").touch(exist_ok=False)
    print("PASS changed pending Worker after", "PROVEN_NOT_SENT" if case == "zero-pending" else "NO_ORDER",
          case, held["sequence"], flush=True)


def after_idle(lane, db, control, saved, until, active, feed, args, reply, doc, case):
    """Reach the first order boundary after an independently committed non-trading decision."""
    verified = active["resume_verified"]
    stream = saved["pause"]["book"]["stream_id"]
    strategy_id = active["strategy_id"]
    generation = active["generation"]
    builtin = saved.get("builtin_snapshot")
    assert args[1]["schema"] == "myrmeon-paper-resume/4" and (saved["split"] or "observer" in saved or builtin)
    if "observer" in saved or builtin:
        from paper_pause_overlap import check_verified
        path = saved["path"].parent / "resume-3" / "private-state.json"
        data = path.read_bytes()
        assert hashlib.sha256(data).hexdigest() == verified["file_digest"]
        check_verified(lane, saved, active, candidate=json.loads(data))

    def restored():
        rows = [r for r in trade_events(db, stream, include_acks=True) if r[0] == 3]
        if rows and all(r[1] <= r[-1] for r in rows):
            return rows

    buy_fills = saved.get("buy_fills", 3)
    matching = case == "approved" and builtin and (lane.parent / "pending-match").is_file()
    announced = matching or case in ("idle-announced", "idle-resealed")
    if announced:
        from paper_pending_proof import arm, pending_floor
        assert builtin and saved["first_fee"]
        arm(lane, verified)
    frame = feed.update(1, "49", bid="100")
    idle, = until(restored, "durable first NO_ORDER")
    assert idle[1] == verified["prefix"] + 1 and idle[2] == generation
    assert idle[3] == "DECISION_ACCEPTED" and idle[4] is None and idle[6] == strategy_id
    economic_decision(idle[5], strategy_id, generation, verified["account"]["economic_revision"], idle[1])
    check_signal(lane, idle[5]["original_proposal"], frame, feed.before + 1, buy_fills, until, bid="100")
    current = control()
    assert current["gateway_sent"] == 0 and current["fills"] == buy_fills and not current["open_orders"]
    assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="2")]
    assert current["send_control"] == "SCOPED_RESTART_AUTHORIZED"
    assert current["auth_generation"] == current["gateway_auth_generation"] == generation
    assert strategy(control)["worker_session"] == active["worker_session"]
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    saved["audit_use"](args, reply)
    if case != "rapid" and ("observer" in saved or builtin):
        committed = _idle_receipt(path, active, idle[5], until)
        if "observer" in saved:
            assert cli["_desk_digest"](committed["paused_observer"]) == verified["observer_digest"]
    if builtin:
        from paper_snapshot import wait_decision
        wait_decision(saved, idle[5], "idle")
        saved["snapshot_idle"] = True
    print("PASS first durable NO_ORDER at bid 100", idle[1], "revision", idle[5]["receipt"]["economic_revision"],
          "before", case, flush=True)

    approvals = lane / "approvals.json"
    refs = dict(worker=args[args.index("--approval") + 1], gateway=args[1]["gateway_approval_ref"])
    pair = [a for a in doc["approvals"] if a["approval_ref"] in refs.values()]
    assert len(pair) == 2 and len(set(refs.values())) == 2 and read(approvals) == doc
    assert {a["approval_ref"] for a in pair} == set(refs.values())
    assert all(a["mode"] == "PAPER" and a["expires_at_ns"] > time.time_ns() for a in pair)
    log = lane / "service-status.management.log"
    prior = log.read_bytes() if log.exists() else b""
    publication = announced or case in ("idle-receipt", "idle-pending", "idle-rollback")
    if publication:
        assert saved["first_fee"] and (builtin or "observer" in saved)
        if announced:
            pending_floor(lane, path, active, committed)
        if case == "idle-rollback":
            def verified_hold():
                # Per-Worker watermarks are published in the diagnostic snapshot.
                status = read(lane / "service-status.json")
                installations = status["worker_durability"]["installations"]
                matches = [row for row in installations if row["owner_session"] == active["worker_session"]
                           and row["strategy"] == strategy_id and row["service_epoch"] == 3]
                if not matches:
                    return None
                owner, = matches
                head = owner["verified"]
                if head["generation"] == committed["checkpoint_generation"]:
                    assert head["accepted_cursor"] == idle[1]
                    assert head["file_digest"] == hashlib.sha256(path.read_bytes()).hexdigest()
                    return head
            floor = until(verified_hold, "Service verification of the hold before rollback")
            print("PASS verified hold before rollback", floor, flush=True)
        release = lane / "fixture-release"
        if release.exists():
            release.rename(lane / "earlier-release")
        assert not (lane / "first-held.json").exists()
        (lane / "fixture-observer-pending").touch(exist_ok=False)
    elif case == "rapid":
        assert saved["first_fee"] and path.read_bytes() == data
        (lane / "fixture-deferred-observation").touch(exist_ok=False)
    elif case == "idle-expiry":
        # Keep both reviews byte-for-byte intact as their shared deadline passes.
        expiry, = {a["expires_at_ns"] for a in pair}
        intact = approvals.read_bytes()
        before = time.time_ns()
        assert before < expiry < saved["pause"]["original_expires_at_ns"]
        until(lambda: time.time_ns() >= expiry, "unchanged approvals expire after hold")
        assert approvals.read_bytes() == intact and read(approvals) == doc
        assert restored() == [idle] and not control()["gateway_sent"]
        print("PASS unchanged pair across expiry after hold", before, expiry, time.time_ns(), flush=True)
    elif case != "approved":
        revoked, = [a for a in pair if a["approval_ref"] == refs[case]]
        doc["approvals"].remove(revoked)
        save(approvals, doc)
        assert read(approvals) == doc

    if saved.get("first_capacity") in ("lease", "gateway", "reader", "watch-worker"):
        saved["review_log_prefix"] = prior
        saved["review_hold"] = committed
        saved["review_pair"] = {key: cli["_desk_digest"](next(a for a in pair if a["approval_ref"] == ref))
                                for key, ref in refs.items()}
    watch = saved.get("first_capacity", "").startswith("watch-")
    if watch:
        import paper_spot_watch
        paper_spot_watch.prepare(db, lane, saved)
    if saved.get("first_capacity") == "watch-worker":
        with paper_spot_watch.owned_worker_loss(lane, saved, active, control) as interrupt:
            feed.sale = feed.update(2, "50")
            paper_spot_watch.reserve(db, lane, saved, generation, until, interrupt=interrupt)
    else:
        feed.sale = feed.update(2, "50")
        if watch:
            interrupt = None
            if saved["first_capacity"] == "watch-gap":
                interrupt = lambda: paper_spot_watch.interrupt_book(feed, control, active, until)
            paper_spot_watch.reserve(db, lane, saved, generation, until, interrupt=interrupt)
    if publication:
        _deferred_publication(lane, path, active, committed, data, "idle-matching" if matching else case, until)
    if case in ("approved", "rapid"):
        def second():
            rows = restored()
            if rows and len(rows) >= 2:
                assert rows[0][:-1] == idle[:-1]
                return rows[1]

        sale = until(second, "first durable sale following NO_ORDER")
        if matching:
            assert sale[3] == "DECISION_ACCEPTED" and sale[1] == idle[1] + 1
            assert sale[5]["receipt"]["order_refs"][0]["side"] == "SELL"
            (lane / "fixture-release-pending").touch(exist_ok=False)
            print("PASS durable sale before returning verifier result", sale[1], flush=True)
        if case == "rapid":
            observed = read(lane / "deferred-observed.json")
            assert observed["head"] == idle[1] > observed["accepted"], observed
            assert observed["accepted"] == verified["accepted_cursor"]
            assert observed["generation"] >= observed["verified"] >= verified["checkpoint_generation"]
            print("PASS rapid sale admitted ahead of saved receipt", observed, "sale", sale[1], flush=True)
        assert sale[3] == "DECISION_ACCEPTED" and sale[2] == generation and sale[6] == strategy_id
        verify_trade(lane, db, control, saved, until, active, sale[1], sale[5], feed, args, reply, idle=idle)
    else:
        from paper_resume_probe import resume_block
        until(lambda: strategy(control)["stage"] == "STOPPED", "blocked before first order admission")
        diagnosis = until(lambda: resume_block(log, prior, strategy_id), "new first order diagnosis")
        reason = "SHARED_PAPER_DEFERRED_CHECKPOINT_MISMATCH" if publication else "APPROVAL_UNKNOWN"
        if case == "idle-expiry":
            reason = "APPROVAL_REJECTED"
        assert diagnosis["reason"] == "invalid input: " + reason, diagnosis
        if announced:
            assert not (lane / "fixture-release-pending").exists()
            (lane / "fixture-release-pending").touch(exist_ok=False)
        row = strategy(control)
        assert row["stopped"] and not row["active"] and not row["worker_ready"] and row["worker_pid"] is None
        assert row["resume_verified"] == verified and control(*args) == reply
        until(lambda: market_images(lane)[-1]["seq"] == feed.before + 2, "sale signal at local venue")
        book = market_images(lane)[-1]
        assert book["trade_prefix"] == buy_fills and book["bids"][0] == dict(price="100.5", qty="50")
        feed.confirm_flat(offset=3)
        until(lambda: control()["last_cut_sequence"] == feed.before + 3, "additional input while stopped")
        current = control()
        assert current["gateway_sent"] == 0 and current["fills"] == buy_fills and not current["open_orders"]
        assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="2")]
        assert not current["responsibilities"]["reserved"] and not current["responsibilities"]["settlement_pending"]
        assert strategy(control)["stage"] == "STOPPED" and strategy(control)["worker_pid"] is None
        remaining, = restored()
        assert remaining[:-1] == idle[:-1] and (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        check_execution(lane, trade_events(db, stream, include_acks=True), saved)
        print("PASS newly blocked after NO_ORDER", case, diagnosis, "zero further fills or sends", flush=True)
    if saved.get("first_capacity") == "gateway":
        revoked, = [a for a in pair if a["approval_ref"] == refs["gateway"]]
        doc["approvals"].remove(revoked)
    assert read(approvals) == doc
    if case == "idle-expiry":
        assert approvals.read_bytes() == intact and expiry <= time.time_ns() < saved["pause"]["original_expires_at_ns"]
    else:
        assert all(a["expires_at_ns"] > time.time_ns() for a in pair)
    saved["audit_use"](args, reply)


def _closed_first_authority(lane, control, saved, until, active, payload, idle, feed):
    """A closed authority can stop the Worker before a receipt is guaranteed."""
    from paper_resume_probe import resume_block
    log = lane / "service-status.management.log"
    reader_lost = saved["first_capacity"] == "reader"

    def diagnosis():
        return resume_block(log, saved["review_log_prefix"], active["strategy_id"])

    def stopped():
        row = strategy(control)
        return row["stage"] == "STOPPED" and row["stopped"] and not row["active"] and not row["worker_ready"] and row["worker_pid"] is None

    until(stopped, "closed Worker after loss of first-write authority")
    worker_lost = saved["first_capacity"] == "watch-worker"
    failure = diagnosis() if reader_lost or worker_lost else until(diagnosis, "gateway review diagnosis after hold")
    if failure or not (reader_lost or worker_lost):
        assert failure["reason"] == "invalid input: RESUME_FIRST_WRITE_AUTHORITY_CHANGED", failure
    path = saved["path"].parent / "resume-3" / "private-state.json"
    data = path.read_bytes()
    state = json.loads(data)
    resume = state["resume"]
    print("Stopped review input", resume["input_cursor"], "accepted", state["accepted_cursor"],
          "pending", resume["pending_decisions"], flush=True)
    anchor = saved["review_hold"]
    if resume["input_cursor"] == anchor["resume"]["input_cursor"]:
        # Automatic STOP can win before the pending sale is published.
        assert state == anchor and not resume["pending_decisions"]
        check_checkpoint(state, active, idle[5])
        assert state["accepted_cursor"] < payload["receipt"]["accepted_cursor"]
    elif resume["pending_decisions"]:
        from paper_resume_probe import published_first
        verified = dict(active["resume_verified"], checkpoint_generation=anchor["checkpoint_generation"],
                        input_cursor=anchor["resume"]["input_cursor"], accepted_cursor=anchor["accepted_cursor"])
        assert verified["accepted_cursor"] == idle[5]["receipt"]["accepted_cursor"]
        expected = {payload["decision_key"]: payload["payload_digest"]}
        held = dict(owner_session=active["worker_session"])
        assert published_first(path, anchor, dict(active, resume_verified=verified), held, until, expected) == state
        assert state["manifest_digest"] == active["manifest_digest"]
    else:
        assert resume["input_cursor"] == saved["pause"]["input_cursor"] + 4
        check_checkpoint(state, active, payload)
    print("PASS first authority stopped Worker", failure["reason"] if failure else saved["first_capacity"] + " EOF",
          "accepted", state["accepted_cursor"], "pending", resume["pending_decisions"], flush=True)
    if reader_lost:
        assert saved["first_reader"].poll() is not None
        assert control()["last_cut_sequence"] == feed.before + 2
    else:
        if worker_lost:
            assert all(proc.poll() is None for proc in saved["watch_children"])
        feed.confirm_flat(offset=3)
        until(lambda: control()["last_cut_sequence"] == feed.before + 3, "new book after failed review")
    assert stopped() and path.read_bytes() == data
    print("PASS stopped, checkpoint unchanged", state["checkpoint_digest"], flush=True)


def verify_trade(lane, db, control, saved, until, active, sequence, payload, feed, args, reply, *,
                 interrupt=False, idle=None, zero=None):
    verified = active["resume_verified"]
    generation = active["generation"]
    assert all(active[k] == saved["pause"][k] for k in ("manifest_digest", "program_digest", "validation_digest"))
    strategy_id = active["strategy_id"]
    buys = saved.get("buys", 1)
    settlement_epoch(saved)
    buy_fills = saved.get("buy_fills", buys)
    fee_confirmation = saved.get("fee_confirmation", False)
    assert strategy_id == saved["pause"]["strategy_id"]
    if buys > 1:
        assert strategy_id == "example-paper"
        assert verified["account"]["cash_free"] == ("198.899" if fee_confirmation else "199")
        assert verified["account"]["base_free"] == "1"
    stream = saved["pause"]["book"]["stream_id"]

    def events():
        rows = trade_events(db, stream, include_acks=buys == 3)
        if zero is not None:
            # The complete zero-byte prefix is checked separately from the
            # SimVenue join, including the transport and reservation release.
            rows = [r for r in rows if r[0] != 3 or r[1] > zero["sequence"]]
        return rows

    proposal, receipt = payload["original_proposal"], payload["receipt"]
    key = proposal["decision_key"]
    offset = int(idle is not None)
    predecessor = verified["account"] if idle is None else idle[5]["receipt"]
    if zero is not None:
        assert not interrupt and idle is None and saved["first_zero"] in ("approved", "waiting")
        assert sequence == zero["sequence"] + 1
        predecessor = dict(economic_revision=zero["financial_revision"])
    else:
        assert sequence == verified["prefix"] + 1 + offset
    assert receipt["accepted_cursor"] == sequence + 1
    if idle is not None:
        assert not interrupt and idle[1] + 1 == sequence and idle[5]["decision_key"] != payload["decision_key"]
        assert idle[5]["next_client_ordinal"] + 1 == payload["next_client_ordinal"]
    assert proposal["strategy_instance"] == key["strategy_id"] == strategy_id
    assert proposal["auth_generation"] == generation
    assert key["predecessor_revision"] == proposal["predecessor_revision"] == predecessor["economic_revision"]
    assert key["trigger_digest"] == cli["_desk_digest"](proposal["trigger_key"])
    assert cli["_desk_digest"](key) == payload["decision_key"]
    assert proposal["cut_ref"]["source_generation"] == verified["source_generation"]
    book_offset = offset + (1 + int(saved["first_zero"] == "waiting") if zero is not None else 0)
    check_signal(lane, proposal, feed.sale, feed.before + 1 + book_offset, buy_fills, until)
    terms = dict(venue="binance-spot", product="SPOT", instrument="BTCUSDT", side="SELL", price="100.5", qty="1")
    assert proposal["actions"] == [dict(terms, kind="PLACE_IOC")] and payload["actions"] == 1
    assert proposal["position_guard"] == dict(instrument="BTCUSDT", projected="1")
    ref, = receipt["order_refs"]
    assert all(ref[k] == v for k, v in terms.items())
    assert ref["mode"] == "PAPER" and ref["strategy_instance"] == strategy_id
    assert ref["reserved_qty"] == "1" and ref["reserved_cash"] == "0"
    assert ref["logical_payload_digest"] == proposal["payload_digest"] == payload["payload_digest"]
    assert ref["economic_revision"] == receipt["economic_revision"] == proposal["predecessor_revision"] + 1
    if case := saved.get("first_capacity"):
        assert idle is not None and zero is None and not interrupt and buy_fills == 4
        observed = lane / "capacity-observed.json"

        def observation():
            try:
                return read(observed)
            except (FileNotFoundError, PermissionError, json.JSONDecodeError):
                return None

        if case == "reader":
            # Only terminate the disposable Reader returned by peers() in epoch 3.
            ready = lane / "first-reader-ready.json"
            until(ready.is_file, "first-write callback reached before Reader disconnect")
            assert read(ready) == dict(order=ref["logical_order_id"])
            reader = saved["first_reader"]
            assert reader.poll() is None and not observed.exists()
            reader.terminate()
            reader.wait(timeout=8)
            print("PASS disconnected epoch 3 Reader at first write", reader.pid, flush=True)
        row = until(observation, "matching writer capacity observation")
        authority = case in ("lease", "gateway", "reader")
        if case.startswith("watch-"):
            from paper_spot_watch import verify
            verify(saved, ref, row)
        elif authority:
            assert 0 <= row["observed"] < row["original_deadline"]
            expected = dict(case=case, order=ref["logical_order_id"], **saved["review_pair"],
                            review_current=case != "gateway", observed=row["observed"],
                            original_deadline=row["original_deadline"])
            if case == "reader":
                assert isinstance(row["worker_eof"], bool) and row["reader_eof"] is True
                expected.update(reader_eof=True, worker_eof=row["worker_eof"])
            assert row == expected, row
        else:
            assert row == dict(case=case, order=ref["logical_order_id"],
                               other=hashlib.sha256(b"disposable-unreflected-sibling").hexdigest(),
                               available="1.99999999" if case == "short" else "2",
                               covers=case != "short", conflict=case == "conflict"), row
        print("PASS observed before first SELL write", row, flush=True)
        if case not in ("exact", "watch-exact"):
            from paper_first_zero import _zero_prefix
            from paper_snapshot import wait_decision
            from check_shared_paper_settled import check_books
            reason = {"lease": b"stop-closed", "reader": b"stop-closed", "watch-worker": b"stop-closed", "gateway": b"strategy-authorization-expired"}.get(
                case, b"risk-restricted")
            restricted = _zero_prefix(db, active, payload, until, idle=idle, veto=reason)
            if case in ("gateway", "reader", "watch-worker"):
                _closed_first_authority(lane, control, saved, until, active, payload, idle, feed)
            else:
                if case == "watch-gap":
                    from paper_spot_watch import wait_gap_checkpoint
                    wait_gap_checkpoint(saved, payload, until)
                elif not saved.get("builtin_snapshot"):
                    from paper_paused_fills import wait_released_callback
                    assert case == "watch-short"
                    wait_released_callback(saved, active, payload, restricted[-1], until)
                else:
                    wait_decision(saved, payload, "idle-sale")
                check_checkpoint(read(saved["path"].parent / "resume-3" / "private-state.json"), active, payload)
                assert strategy(control)["worker_session"] == active["worker_session"]
            assert control(*args) == reply
            check_books(control(), held=False, batch=True, partial=True, fee_confirmation=True)
            assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
            print("PASS", reason.decode(), "PROVEN_NOT_SENT, reservation released", restricted[-1]["sequence"],
                  "both books intact, zero sends", restricted[-2]["payload"]["wire_digest"], flush=True)
            if case not in ("gateway", "reader", "watch-worker"):
                stop_resumed(control, saved, active, until, writer_closed=authority)
            saved["restricted_suffix"] = restricted
            return
    if saved.get("first_zero") and zero is None:
        from paper_first_zero import after_zero
        return after_zero(lane, db, control, saved, until, active, payload, feed, args, reply)
    until(lambda: control()["fills"] == buy_fills + 1, "resumed simulated SELL settled")
    assert control(*args) == reply and strategy(control)["worker_session"] == active["worker_session"]
    if interrupt:
        from paper_pause_receipt import recover_receipt

        def committed():
            rows = events()
            if rows[-1][0] == 3 and rows[-1][3] == "ORDER_TERMINAL" and all(row[1] <= row[-1] for row in rows):
                return rows

        before = until(committed, "durable SELL fill before interrupting the first resumed receipt")
        first, = [row for row in before if row[0] == 3 and row[3].startswith("DECISION_")]
        assert first[3] == "DECISION_ACCEPTED" and first[1] == sequence and first[5] == payload
        check_execution(lane, before, saved, payload, generation)
        print("PASS durable SELL before Worker interruption, decision, installation, fill, prefix",
              sequence, receipt["accepted_cursor"], before[-2][1], before[-1][-1], flush=True)
        replaced = active
        active, _ = recover_receipt(lane, db, control, saved, until, sale=payload)
        assert active["worker_recovery"]["old_session"] == replaced["worker_session"]
        assert active["install_id"] == replaced["install_id"] and active["generation"] == generation
        check_checkpoint(read(saved["path"].parent / "resume-3" / "private-state.json"), active, payload)
        assert control(*args) == reply and strategy(control)["worker_session"] == active["worker_session"]
        assert [row[:-1] for row in before] == [row[:-1] for row in events()]
    if zero is not None:
        from paper_first_zero import wait_sale
        wait_sale(saved, active, payload, until)
    elif saved.get("builtin_snapshot"):
        from paper_snapshot import wait_decision
        wait_decision(saved, payload, "idle-sale" if idle is not None else "sale")
    feed.confirm_flat(offset=2 + book_offset)

    def settled():
        rows = events()
        if rows[-1][1] <= rows[-1][-1] and rows[-1][3].startswith("DECISION_") and rows[-1][1] > sequence:
            return rows

    rows = until(settled, "durable post-sale decision")
    allowed = (1, 2, 3) if settlement_epoch(saved) == 2 else (1, 3)
    assert all(row[1] <= row[-1] and row[0] in allowed and row[3] != "DECISION_REJECTED" for row in rows)
    decisions = [row for row in rows if row[3] == "DECISION_ACCEPTED"]
    resumed = [row for row in decisions if row[0] == 3]
    if idle is not None:
        assert resumed[0][:-1] == idle[:-1]
    first, second = resumed[offset:]
    assert first[1] == sequence and first[5] == payload and second[2] == generation
    later = second[5]["original_proposal"]
    assert second[5]["next_client_ordinal"] == payload["next_client_ordinal"]
    check_signal(lane, later, feed.followup, feed.before + 2 + book_offset, buy_fills + 1, until)
    economic_decision(second[5], strategy_id, generation, later["predecessor_revision"], second[1])
    current = control()
    assert current["send_control"] == "SCOPED_RESTART_AUTHORIZED"
    assert current["auth_generation"] == current["gateway_auth_generation"] == generation
    assert current["gateway_sent"] == 1 and current["fills"] == buy_fills + 1 and not current["open_orders"]
    remaining = [dict(asset="BTC", quantity="1")] if buys > 1 else []
    assert current["responsibilities"]["positions"] == remaining
    assert not current["responsibilities"]["reserved"]
    assert not current["responsibilities"]["settlement_pending"]
    stop_resumed(control, saved, active, until)
    # STOP may advance the durable watermark, but no additional trading
    # event may appear while the resumed Worker drains and exits.
    assert [row[:-1] for row in rows] == [row[:-1] for row in events()]
    check_execution(lane, rows, saved, payload, generation)
    proof = saved["path"]
    original = proof.with_name("private-state.json")
    assert hashlib.sha256(original.read_bytes()).hexdigest() == read(proof)["checkpoint_file_digest"]
    path = proof.parent / "resume-3" / "private-state.json"
    assert hashlib.sha256(path.read_bytes()).hexdigest() == read(path.with_name(proof.name))["checkpoint_file_digest"]
    state = read(path)
    check_checkpoint(state, active, second[5])
    assert state["resume"]["clean_close"]
    account = state["account"]
    assert account["economic_revision"] == later["predecessor_revision"] > receipt["economic_revision"]
    cash = ("299.2985" if fee_confirmation else "299.5") if buys > 1 else "499.5"
    assert account["cash_free"] == cash and all(account[k] == "0" for k in (
        "base_free", "position", "projected_position")), account
    check_history(lane, active, state)
    if buys > 1:
        sibling = saved["sibling"]
        assert sibling["strategy_id"] == "second-paper" and sibling["install_id"] != active["install_id"]
        if fee_confirmation:
            check_fee_sibling_history(lane, saved, state["accepted_cursor"])
        else:
            assert all(p.read_bytes() == data for p, data in saved["sibling_files"].items())
            other = read(saved["sibling_state"])["account"]
            assert other["cash_free"] == "99" and other["base_free"] == "1"
            print("PASS second-paper unchanged, 1 BTC and", other["cash_free"], "USDT", flush=True)
    label = "fresh SELL after zero bytes" if zero is not None else "first resumed SELL"
    print(f"PASS {label} 1 BTC @ 100.5, one new send and fill, then NO_ORDER, {cash} USDT, 0 BTC",
          "generation", generation, "decision", sequence, "client", ref["client_order_id"], flush=True)
