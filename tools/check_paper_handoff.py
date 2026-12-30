"""Lose one of two concurrent PAPER buys after handoff, or settle it after Service exit."""
import argparse
from contextlib import closing, ExitStack
from hashlib import sha256
import json
from pathlib import Path
import shutil
import socket
import threading
import time

import check_paper_concurrent as pair
from check_prepared_paper_once import peers, until
from check_strategy_paper import EXE, cli, read, save
from paper_inflight_journal import _decisions, _posting, _purchase, _snapshot, _transport
from paper_pause_witness import _chain, prepare_witness
from paper_resume_probe import market_images
from paper_spot_watch import balances, digest
from verify_paper_perp_maintenance import endpoint, frame, port


class PausedHandoff:
    """Local fixture. Buffer the second original frame before SimVenue sees it."""

    def __init__(self, lane):
        self.path = lane / "venue.json"
        self.saved = self.path.read_bytes()
        venue = json.loads(self.saved)
        service = read(lane / "service.json")
        assert service["mode"] == "PAPER" and "adapter" not in service["venue"]
        assert service["venue"]["addr"] == venue["bind"] and venue["fee_bps"] == 0
        self.addr = endpoint(venue["bind"])
        self.venue = dict(venue, bind=port())
        self.target = endpoint(self.venue["bind"])
        self.pause = threading.Event()
        self.resume = threading.Event()
        self.done = threading.Event()
        self.orders, self.sent, self.errors = [], [], []
        self.deliver = False

    def __enter__(self):
        self.server = socket.socket()
        self.server.bind(self.addr)
        self.server.listen(1)
        self.server.settimeout(25)
        # The prepared endpoint is the test peer. Only its private simulator
        # backend listens on the auxiliary port. Keep all approved inputs intact.
        self.backend = self.path.with_name("simulator-backend.json")
        assert not self.backend.exists()
        save(self.backend, self.venue)
        assert dict(read(self.backend), bind=json.loads(self.saved)["bind"]) == json.loads(self.saved)
        self.thread = threading.Thread(target=self.session, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, kind, value, trace):
        self.resume.set()
        self.server.close()
        self.thread.join(timeout=4)
        assert self.path.read_bytes() == self.saved
        if kind is None:
            assert not self.thread.is_alive() and not self.errors, self.errors

    @staticmethod
    def reports(venue, service):
        try:
            while chunk := venue.recv(65536):
                service.sendall(chunk)
        except OSError:
            # The original Service is deliberately terminated before order two arrives.
            pass

    def session(self):
        try:
            incoming, address = self.server.accept()
            assert address[0] == "127.0.0.1"
            with incoming, socket.create_connection(self.target, timeout=10) as venue:
                incoming.settimeout(45)
                venue.settimeout(45)
                reader = threading.Thread(target=self.reports, args=(venue, incoming), daemon=True)
                reader.start()
                while True:
                    wire, msg = frame(incoming)
                    if msg["type"] != "VENUE_ORDER":
                        venue.sendall(wire)
                        continue
                    assert msg["instrument"] == "BTCUSDT" and msg["side"] == "BUY"
                    key = (msg["client_order_id"], msg["logical_order_id"], msg["attempt_id"])
                    self.orders.append(key)
                    if len(self.orders) == 2:
                        self.pause.set()
                        if not self.resume.wait(20):
                            raise TimeoutError("Missing owner exit")
                        if self.deliver:
                            venue.sendall(wire)
                            self.sent.append(key)
                        self.done.set()
                        # Keep the connection alive until the venue publishes its result.
                        reader.join(timeout=12)
                        return
                    venue.sendall(wire)
                    self.sent.append(key)
        except Exception as exc:
            self.errors.append(repr(exc))
            self.done.set()

    def after_exit(self, process, late):
        assert process.poll() not in (0, None) and self.pause.is_set()
        self.deliver = late
        self.resume.set()
        assert self.done.wait(5) and not self.errors, self.errors
        assert len(self.orders) == 2 and self.sent == self.orders[:1 + late]


class LaggedPublication:
    """Expose the simulator's original export in two cuts without resending an order."""

    def __init__(self, lane, output):
        self.lane = lane
        self.output = output
        self.paths = (lane / "venue-tape.jsonl", lane / "venue-tape.jsonl.market-journal")

    def capture(self):
        # The first cutoff is real. The original peer still holds the second frame.
        self.first = tuple(path.read_bytes() for path in self.paths)
        self.witness = prepare_witness(self.lane, expected_buys=1)
        assert self.first == tuple(path.read_bytes() for path in self.paths)

    def publish_first(self):
        # The original simulator has exited. Preserve both complete logs separately
        # and serve their earlier bytes on the disposable lane's approved paths.
        self.full = tuple(path.read_bytes() for path in self.paths)
        for path, prefix, complete in zip(self.paths, self.first, self.full):
            assert complete.startswith(prefix) and len(complete) > len(prefix)
            for data in (prefix, complete):
                assert list(_chain(data))
            with (self.output / path.name).open("xb") as stream:
                stream.write(complete)
            path.rename(path.with_name("simulator-" + path.name))
            with path.open("xb") as stream:
                stream.write(prefix)
        return self.first[0]

    def advance(self):
        # Require exact prefix continuity on both files before exposing either tail.
        assert self.first == tuple(path.read_bytes() for path in self.paths)
        for path, prefix, complete in zip(self.paths, self.first, self.full):
            assert path.with_name("simulator-" + path.name).read_bytes() == complete
            with path.open("ab") as stream:
                stream.write(complete[len(prefix):])
        assert self.full == tuple(path.read_bytes() for path in self.paths)
        return self.full[0]


def original(root, db, owner, lane, control, spec, account, late, publication=None):
    tape = lane / "venue-tape.jsonl"
    with PausedHandoff(lane) as gate, ExitStack() as stack:
        feed, running, status, generation, installed = pair.active_pair(
            stack, root, owner, lane, control, spec, venue_config=gate.backend)
        trigger = feed.update(1, "55", bid="100.5")
        balance, refs = pair.respond(db, lane, account, generation, "exact")
        assert gate.pause.wait(8) and not gate.errors, gate.errors
        assert [order[0] for order in gate.orders] == [r["client_order_id"] for r in refs]
        assert gate.sent == gate.orders[:1]

        def durable():
            with closing(db.cursor()) as cur:
                cur.execute("""SELECT count(*), count(*) FILTER (WHERE event_type='ORDER_ACKNOWLEDGED'),
                               count(*) FILTER (WHERE event_type='TRANSPORT_INSTALLED'
                                                  AND payload->'payload'->>'kind'='HANDED_OFF')
                               FROM myrmeon_journal.journal_events e
                               JOIN myrmeon_journal.journal_streams s USING(stream_id, epoch)
                               WHERE e.sequence <= s.durable_prefix""")
                return tuple(cur.fetchone()) == (9, 1, 2)

        until(durable, "two handoffs and one original ACK")
        before = control()
        assert before["gateway_sent"] == 2 and not before["stopped"] and before["live_durable_prefix"] == 9
        pair.books(before, False, held=True)
        assert all(r["active"] for r in pair.status_rows(control).values())
        prefix = tape.read_bytes()
        (first, _), = _chain(prefix)
        assert first["client_order_id"] == refs[0]["client_order_id"]
        service = running["service"]
        assert service.poll() is None and running["venue"].poll() is None
        service.terminate()
        assert service.wait(timeout=8) != 0
        if publication:
            publication.capture()
        gate.after_exit(service, late)
        if late:
            history = tape.with_name(tape.name + ".market-journal")
            until(lambda: history.read_bytes().count(b'"kind":"TERMINAL"') == 2, "late native terminal")
        assert running["venue"].poll() is None
        print("PASS two original handoffs, one ACK and one committed venue trade before exit",
              "orders reaching venue", len(gate.sent), flush=True)
    recorded = tape.read_bytes()
    trades = [trade for trade, _ in _chain(recorded)]
    assert recorded.startswith(prefix) and len(trades) == 1 + late
    assert [t["client_order_id"] for t in trades] == [k[0] for k in gate.sent]
    chain = _snapshot(db, 1)
    stream, marks, events = chain
    pair.record_epoch(1, marks, events)
    assert marks == [[1, 9]]
    decisions = _decisions(events, concurrent=True)
    assert [d["payload"]["receipt"]["order_refs"][0] for d in decisions] == refs
    for decision in decisions:
        pair.check_signal(lane, decision["payload"]["original_proposal"], trigger, 3, 0, until)
    assert [r["type"] for r in events[:4]] == ["DECISION_ACCEPTED", "ORDER_INSTALLED"] * 2
    return (status["writer_instance_id"], installed, feed.frames, balance, chain, decisions,
            gate.orders, recorded, trades)


def check_postings(events, decisions, orders, trades, account, second_epoch=2):
    for i, decision in enumerate(decisions):
        data = decision["payload"]
        ref, = data["receipt"]["order_refs"]
        client, logical, attempt = orders[i]
        assert (client, logical) == (ref["client_order_id"], ref["logical_order_id"])
        rows = [e for e in events if e["order_ref"] == logical and e["type"] != "RECOVERY_OBSERVED"]
        assert all(e["strategy_instance"] == ref["strategy_instance"] for e in rows)
        transports = [e for e in rows if e["type"] == "TRANSPORT_INSTALLED"]
        assert [e["attempt_ref"] for e in transports] == [attempt, attempt]
        _transport(client, data["original_proposal"], ref, *transports)
        install = rows[0]
        assert install["type"] == "ORDER_INSTALLED" and install["payload"]["reserved_cash"] == "101"
        if i == 0:
            ack, = (e for e in rows if e["type"] == "ORDER_ACKNOWLEDGED")
            _purchase(decision, [trades[0]], [install, *transports, ack, *rows[4:]], 2)
            continue
        assert rows[:3] == [install, *transports]
        if len(trades) == 1:
            assert len(rows) == 3, rows
            continue
        fill, terminal = rows[3:]
        assert fill["stream_epoch"] == terminal["stream_epoch"] == second_epoch
        assert fill["type"] == "FILL_APPLIED" and terminal["type"] == "ORDER_TERMINAL"
        trade = trades[1]
        assert trade["client_order_id"] == client and trade["native_trade_id"] != trades[0]["native_trade_id"]
        scope = dict(venue=ref["venue"], account=account, instrument=ref["instrument"],
                     client_order_id=client, venue_order_id=trade["venue_order_id"])
        _posting(client, scope, fill, trade, "PARTIALLY_FILLED", "recovery-observed")
        assert terminal["payload"]["state"] == "FILLED" and terminal["payload"]["filled_qty"] == "1"
        assert terminal["payload"]["report"] == fill["payload"]["report"]


def verify_stopped(control, installed, epoch, decisions, filled):
    state = control()
    assert state["gateway_stopped"] and state["stopped"] and state["restore_epoch"] == epoch
    assert state["send_control"] == "AWAITING_SEND_GRANT" and state["gateway_sent"] == 0
    assert state["economic_restore_complete"] is (filled == 2)
    assert (state["fills"], state["open_orders"]) == (filled, 2-filled)
    assert state["responsibilities"]["reserved"] == ([dict(asset="USDT", amount="101")] if filled == 1 else [])
    expected = {}
    for i, decision in enumerate(decisions):
        name = decision["strategy_instance"]
        expected[name] = dict(BTC=dict(free=str(int(i < filled)), reserved="0", due="0"),
                              USDT=dict(free=str(pair.ALLOCATED[name]-101),
                                        reserved="0" if i < filled else "101", due="0"))
    assert state["fixture_books"] == expected, state["fixture_books"]
    for name, row in pair.status_rows(control).items():
        assert not row["active"] and not row["worker_ready"] and not row.get("resume_attempt")
        assert row["worker_pid"] is None and row["worker_session"] is None
        assert row["install_id"] == installed[name]["install_id"] and not row.get("clean_completion")
    return state


def check_book_recovery(control, decisions, epoch, filled, head):
    # The filtered view is book-scoped. Superseded installations and a
    # settled sibling must never inherit the unresolved reservation.
    assert "book_recovery" not in control("strategy-status")
    observed = {}
    for index, decision in enumerate(decisions):
        name = decision["strategy_instance"]
        reply = control("strategy-status", None, "--strategy", name)
        current, = reply["strategies"]
        assert current["strategy_id"] == name and not current["active"]
        assert all("book_recovery" not in row for row in [current, *reply["superseded"]])
        if filled == 2:
            assert "book_recovery" not in reply
            continue
        held = index >= filled
        book = reply["book_recovery"]
        assert book == dict(schema="myrmeon-paper-book-recovery/1", strategy_id=name, restore_epoch=epoch,
                            economic_restore_complete=False, sending_stopped=True, order_count=int(held),
                            reserved=[dict(asset="USDT", amount="101")] if held else [],
                            economic_sequence=head, journal_durable=head), book
        observed[name] = book
    return observed


def check(root, db, owner, late, output, *, delayed=False):
    lane, control, spec = pair.prepare(root, True)
    spec["program"]["rules"] = [cli["rule"]("open", cli["compare"]({"kind": "BEST_BID"}, "EQ", "100.5"), "1")]
    (lane / "fixture-cut").write_text("shared-inflight", encoding="ascii")
    for item in ("fixture-pair-watch", "fixture-pair", "fixture-arm"):
        (lane / item).touch(exist_ok=False)
    account = read(lane / "venue.json")["account"]
    pair.outside_hold(db, account)
    publication = LaggedPublication(lane, output) if delayed else None
    writer, installed, frames, balance, chain, decisions, orders, tape, trades = original(
        root, db, owner, lane, control, spec, account, late, publication)
    writers = {writer}
    stream, marks, rows = chain
    approvals = (lane / "approvals.json").read_bytes()
    filled = len(trades)
    cutoff = 0
    result = dict(handoff=orders, delivered_after_exit=late, trades=trades, original_heads=marks,
                  tape_sha256=sha256(tape).hexdigest(), capacity_at_handoff=balance, replacements=[])
    save(output / "original.json", result)
    if publication:
        tape = publication.publish_first()
        result["first_tape_sha256"] = sha256(tape).hexdigest()
    previous = 0
    for epoch in ((2, 3, 4) if publication else (2, 3)):
        if publication and epoch == 3:
            tape = publication.advance()
        visible = [trade for trade, _ in _chain(tape)]
        filled = len(visible)
        assert visible == trades[:filled]
        assert filled == (1 if publication and epoch == 2 else len(trades))
        if publication and epoch == 2:
            cfg, statement = publication.witness
        else:
            cfg, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=filled)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [dict(asset="BTC", free=str(filled), locked="0"),
                                         dict(asset="USDT", free=str(500-101*filled), locked="0")]
        path = lane / f"service-{epoch}.json"
        save(path, cfg)
        (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
        with ExitStack() as stack:
            reader = read(lane / "reader.json")
            reader["dataset"] = str((lane / "fixture-depth.jsonl").resolve())
            reader.pop("wire_loopback_addr")
            save(lane / "reader.json", reader)
            feed = pair.FeeTradeFeed(lane, stack)
            stack.enter_context(peers(lane, pair.PEERS, owner, service_config=path))
            feed.connect(stack)
            report = read(lane / "service-status.recovery.json")
            state = control()
            summary = {k: report.get(k) for k in ("status", "reason", "installed_fills", "terminal_witnesses",
                       "paper_terminal_coverage", "paper_unsent_coverage", "paper_mixed_coverage", "witness_differences",
                       "unknown_open_orders", "reconciled_in_memory", "pending_installations", "account_witness_digest")}
            summary.update({k: state[k] for k in ("restore_epoch", "gateway_sent", "stopped", "fills",
                                                   "open_orders", "fixture_books")})
            save(output / f"owner-{epoch}.json", summary)
            print("Recovery", epoch, summary, flush=True)
            verified = verify_stopped(control, installed, epoch, decisions, filled)
            assert verified["writer_instance_id"] == report["writer_instance_id"] not in writers
            writers.add(verified["writer_instance_id"])
            assert report["terminal_witnesses"] == filled and not report["witness_differences"]
            assert report["unknown_open_orders"] == 2-filled
            assert report["installed_fills"] == filled - previous
            assert report["paper_terminal_coverage"] is (previous == 2)
            assert not report["paper_unsent_coverage"] and not report["paper_mixed_coverage"]
            assert report["account_witness_digest"] == digest(statement) and report["pending_installations"] == 0
            assert report["verified_epoch_ends"] == [
                dict(epoch=e, sequence=n, event_id=rows[n-1]["event_id"]) for e, n in reversed(marks[-2:])]
            if filled == 2:
                pair.observe_paused_owner(lane, statement, verified)
            else:
                assert report["status"] == "BLOCKED" and not report["reconciled_in_memory"]
                assert not report["liability_recovered"]
            expected = len(rows) + 1 + 3*(filled - previous)
            until(lambda: control()["live_durable_prefix"] >= expected, "account reconciliation")
            summary["book_recovery"] = check_book_recovery(control, decisions, epoch, filled, expected)
            before = _snapshot(db, epoch)
            if not publication or epoch != 2:
                feed.send(b"\n".join(frames)+b"\n")
                feed.last_update = json.loads(frames[-1])["u"]
                update = feed.update(1, str(55 + epoch), bid="100.5")
                until(lambda: control()["last_cut_sequence"] == len(frames)+1, "fresh input")
                until(lambda: market_images(lane)[-1]["seq"] == len(frames)+1, "recovered peer update")
                image = market_images(lane)[-1]
                assert image["bids"][0] == dict(price="100.5", qty=update["b"][0][1]) and image["trade_prefix"] == filled
                assert verify_stopped(control, installed, epoch, decisions, filled)["writer_instance_id"] == report["writer_instance_id"]
                frames = feed.frames
        actual, heads, events = _snapshot(db, epoch)
        pair.record_epoch(epoch, heads, events)
        assert before == (actual, heads, events)
        assert actual == stream and heads == marks + [[epoch, expected]] and events[:len(rows)] == rows
        postings = events[len(rows):]
        account_event = postings[-1]
        assert account_event["type"] == "RECOVERY_OBSERVED" and account_event["order_ref"] is None
        assert account_event["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
        for index in range(filled):
            group = [e for e in postings[:-1] if e["order_ref"] == orders[index][1]]
            if index >= previous:
                assert sorted(e["type"] for e in group) == ["FILL_APPLIED", "ORDER_TERMINAL", "RECOVERY_OBSERVED"]
                observed, = [e for e in group if e["type"] == "RECOVERY_OBSERVED"]
                assert observed["payload"]["source"] == "venue-account-trade-tape"
            else:
                assert not group
        check_postings(events, decisions, orders, visible, account, second_epoch=3 if publication else 2)
        assert (lane / "venue-tape.jsonl").read_bytes() == tape and balances(db, account) == balance
        assert (lane / "approvals.json").read_bytes() == approvals and not list(lane.rglob("resume-*"))
        result["replacements"].append(dict(summary=summary, heads=heads, event_id=events[-1]["event_id"]))
        print("PASS stopped after handoff", heads, "no resubmission", flush=True)
        rows, marks, previous = events, heads, filled
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bin-dir", "pg-bin", "test-owner", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--case", choices=["missing", "late", "both", "delayed-publication"], default="both")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    args.out.mkdir()
    started = time.monotonic()
    for case in ("missing", "late") if args.case == "both" else (args.case,):
        out = args.out / case
        out.mkdir()
        with pair.fixture(args) as (root, db):
            owner = root / ("fixture-service" + EXE)
            shutil.copyfile(args.test_owner, owner)
            worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
            shutil.copyfile(worker, root / worker.name)
            proof = check(root, db, owner, case != "missing", out, delayed=case == "delayed-publication")
            proof["owner"] = sha256(owner.read_bytes()).hexdigest()
            proof["worker"] = sha256(worker.read_bytes()).hexdigest()
        save(out / "result.json", proof)
        print("PASS paired PAPER handoff", case, "isolated database closed", round(time.monotonic()-started, 2), flush=True)


if __name__ == "__main__":
    main()
