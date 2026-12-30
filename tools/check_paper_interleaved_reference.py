"""Uninterrupted Worker reference for the interleaved shared PAPER probe.

Run only on the disposable local fixture. The sibling completes a scoped STOP
with an outstanding ACK. The target keeps its original session until the
final flat NO_ORDER receipt. Only --first-fee uses a wallet statement.
Neither profile pauses, restarts or resumes.
"""
import argparse
from contextlib import ExitStack
from hashlib import sha256
import json
from pathlib import Path
import shutil

from check_managed_paper_pause import PEERS, artifact, deploy
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_resume import scoped, verify_sibling
from check_shared_paper_settled import check_books
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, cli, read
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot, _transport, inspect_prefix
from paper_interleaved import first_terminal, stop_before_posting
from paper_pause_witness import _canonical, _settled_trades
from paper_paused_fills import _engine, _memory, rust_fills_path, stage, with_callback
from paper_resume_probe import economic_decision, market_images
from paper_resume_trade import TradeFeed, check_fee_sibling_history, check_history, check_signal


TARGET, SIBLING = "example-paper", "second-paper"
OPTIONS = dict(batch=True, partial=True, fee_confirmation=True, interleaved=True)


def _live(control, active, initial):
    status = control()
    assert status["writer_instance_id"] == initial["writer_instance_id"] and status["restore_epoch"] == 1
    assert status["auth_generation"] == status["gateway_auth_generation"] == initial["auth_generation"]
    assert not status["stopped"] and not status["gateway_stopped"]
    assert set(status["stopped_strategies"]) == {SIBLING}
    current = strategy(scoped(control, TARGET))
    for key in ("install_id", "generation", "worker_pid", "worker_session", "manifest_digest", "program_digest"):
        assert current[key] == active[key], key
    assert current["active"] and current["worker_ready"] and not current["stopped"]
    assert not any(current.get(k) for k in ("pause", "resume_attempt", "resume_verified", "worker_recovery"))
    return status


def _checkpoint(path, active, events, decision, *, phase=None):
    """Observe a published live checkpoint without advancing the market."""
    memory = _memory(active, events) if phase is None else None
    payload = decision["payload"]
    cursor = payload["receipt"]["accepted_cursor"]

    def published():
        try:
            state = read(path)
        except (PermissionError, FileNotFoundError):
            return None
        if state["accepted_cursor"] != cursor or state["resume"]["pending_decisions"]:
            return None
        if phase is None:
            observed = _engine(state)["callback_memory"]
            if observed["sequence"] < memory["sequence"]:
                return None
            assert observed == memory, (observed, memory)
        else:
            from paper_snapshot import inspect_builtin
            inspect_builtin(state, phase)
        binding = state["resume"]
        assert binding["accepted_cursor"] == cursor and binding["last_decision_key"] == payload["decision_key"]
        assert payload["receipt"]["decision_key"] == binding["last_decision_key"]
        assert binding["receipt_digest"] == cli["_desk_digest"](dict(
            schema="myrmeon-worker-receipt-identity/1", last_decision_key=binding["last_decision_key"],
            accepted_cursor=cursor, receipts=[]))
        assert state["manifest_digest"] == active["manifest_digest"]
        assert binding["program_digest"] == active["program_digest"]
        assert binding["owner_session"] == active["worker_session"] and binding["service_epoch"] == 1
        assert not binding["clean_close"]
        return state

    detail = f"callback through {memory['sequence']}" if phase is None else f"builtin {phase}"
    return until(published, f"live Worker receipt {cursor} and {detail}")


def _durable(control, db, sequence):
    until(lambda: control()["live_durable_prefix"] >= sequence, f"durable through {sequence}")
    _, marks, rows = _snapshot(db, 1)
    assert marks == [[1, sequence]], marks
    return rows


def _post_first_fee(lane, db, control, purchases):
    """Supply the original owner a separate fee page without advancing market time."""
    from paper_first_fee import save_hold, verify_history
    from paper_pause_witness import prepare_witness

    hold = save_hold(lane, purchases)
    _, statement = prepare_witness(lane, expected_buys=3)
    fact, duplicate = statement["paper_first_fees"]
    assert statement["settlements"] == [] and fact == duplicate and fact["hold"] == hold
    assert fact["fee"] == hold["reserved"] == "0.0202"
    path = lane / "fixture-first-statement.json"
    temporary = path.with_suffix(".tmp")
    with temporary.open("xb") as out:
        out.write(_canonical(statement))
    temporary.rename(path)
    (lane / "fixture-post-first-fee").touch(exist_ok=False)
    rows = _durable(control, db, len(purchases) + 2)
    assert rows[:-2] == purchases
    verify_history(rows, fact, statement, 1)
    check_books(control(), held=False, **OPTIONS)
    print("PASS uninterrupted duplicate fee page, one 0.0202 USDT debit from reserve",
          "at", rows[-2]["sequence"], "wallet", rows[-1]["sequence"], flush=True)
    return rows


def _deliver(lane, db, control, anchor, tape, sibling, *, first_fee):
    """Release only the simulator reports captured by the owner, in the reviewed order."""
    t2, t3, t4 = read(lane / "fill-pair.json")
    prefix = len(anchor["events"])
    (lane / "fixture-release-one").touch(exist_ok=False)
    t1 = marker(lane, "sibling-waiting")
    assert t1 == read(lane / "sibling-held.json")
    assert [r["native_trade_id"] for r in (t1, t2, t3, t4)] == [f"binance-spott{i}" for i in range(1, 5)]
    first, repeated = marker(lane, "reports-received")
    assert first == repeated and len(bytes.fromhex(first["ledger"])) == 32
    rows = _durable(control, db, prefix + 1)
    assert rows[:-1] == anchor["events"]
    fill = rows[-1]
    assert first == dict(report=cli["_desk_digest"](t2), event_id=fill["event_id"], sequence=prefix + 1,
                         revision=fill["financial_revision"], ledger=first["ledger"])
    assert fill["type"] == "FILL_APPLIED" and fill["payload"]["report"] == t2

    def books(n, btc, reserved):
        status = control()
        assert status["gateway_sent"] == 3 and status["fills"] == n and status["open_orders"] == 4 - n
        balances = status["fixture_books"]
        for name, base, cash, held in ((TARGET, btc, "198.899", reserved),
                                      (SIBLING, "0" if n == 1 else "1", "98.899", "101.101" if n == 1 else "0")):
            assert balances[name]["BTC"] == dict(free=base, reserved="0", due="0")
            assert balances[name]["USDT"] == dict(free=cash, reserved=held, due="0")
        pending = first_fee and n == 3
        assert status["responsibilities"]["settlement_pending"] is pending
        if pending:
            assert status["responsibilities"]["reserved"] == [dict(asset="USDT", amount=reserved)]
        assert (lane / "venue-tape.jsonl").read_bytes() == tape
        verify_sibling(control, sibling)

    books(1, "0.2", "80.8808")
    (lane / "fixture-release-sibling").touch(exist_ok=False)
    assert marker(lane, "partial-held") == t3
    after = _durable(control, db, prefix + 3)
    assert after[:-2] == rows
    assert all(e["order_ref"] == anchor["sibling_order"] and e["payload"]["report"] == t1 for e in after[-2:])
    books(2, "0.2", "80.8808")
    (lane / "fixture-release-rest").touch(exist_ok=False)
    held = marker(lane, "second-fill-held")
    assert all(t4[k] == v for k, v in held.items())
    _durable(control, db, prefix + 5)
    partial = first_terminal(db, anchor, after, prefix + 5)
    if first_fee:
        assert t3["fee"] == "0.0202" and t3["fee_asset"] == "USDT"
        t3 = dict(t3, fee="0")
        assert partial["events"][-2]["payload"]["report"] == partial["events"][-1]["payload"]["report"] == t3
    books(3, "0.4", "60.6808" if first_fee else "60.6606")
    (lane / "fixture-release").touch(exist_ok=False)
    rows = _durable(control, db, prefix + 7)
    assert rows[:-2] == partial["events"]
    settled = inspect_prefix(db, tape, settled_epoch=1, through_epoch=1, first_fee=first_fee, **OPTIONS)
    assert settled["events"] == rows and settled["stream"] == anchor["stream"]
    assert [r["payload"]["report"] for r in rows[prefix:]] == [t2, t1, t1, t3, t3, t4, t4]
    check_books(control(), held=False, first_fee=first_fee, **OPTIONS)
    print("PASS uninterrupted t2 retry, t1 first posting, t3 and t4", settled["marks"], flush=True)
    return rows


def _first_idle(lane, db, control, feed, active, path, purchases, delivered, *, builtin):
    frame = feed.update(1, "49", bid="100")
    rows = _durable(control, db, len(purchases) + 1)
    assert rows[:-1] == purchases
    idle = rows[-1]
    assert idle["type"] == "DECISION_ACCEPTED" and idle["strategy_instance"] == TARGET
    assert idle["order_ref"] is None
    revision = purchases[-1]["financial_revision"]
    economic_decision(idle["payload"], TARGET, active["generation"], revision, idle["sequence"])
    check_signal(lane, idle["payload"]["original_proposal"], frame, feed.before + 1, 4, until, bid="100")
    state = _checkpoint(path, active, rows, idle, phase="idle" if builtin else None)
    assert state["resume"]["input_cursor"] == delivered["resume"]["input_cursor"] + 2
    assert state["account"] == dict(cash_free="198.899", base_free="1", position="1", projected_position="1",
                                    economic_revision=revision)
    feed.before += 1
    feed.last_update = frame["u"]
    print("PASS uninterrupted first durable NO_ORDER at bid 100", idle["sequence"],
          "input", state["resume"]["input_cursor"], flush=True)
    return rows


def _sale(lane, db, control, feed, active, path, purchases, *, builtin_cursor=None, idle_first=False):
    (lane / "fixture-interleaved-reference").touch(exist_ok=False)
    feed.sell_signal()
    rows = _durable(control, db, len(purchases) + 7)
    assert rows[:len(purchases)] == purchases
    tail = rows[len(purchases):]
    assert [e["type"] for e in tail] == ["DECISION_ACCEPTED", "ORDER_INSTALLED", "TRANSPORT_INSTALLED",
                                         "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL"]
    decision, installed, started, sent, ack, fill, terminal = tail
    assert all(e["strategy_instance"] == TARGET and e["auth_generation"] == active["generation"] for e in tail)
    payload = decision["payload"]
    proposal = payload["original_proposal"]
    check_signal(lane, proposal, feed.sale, feed.before + 1, 4, until)
    terms = dict(venue="binance-spot", product="SPOT", instrument="BTCUSDT", side="SELL", price="100.5", qty="1")
    assert proposal["actions"] == [dict(terms, kind="PLACE_IOC")]
    assert proposal["position_guard"] == dict(instrument="BTCUSDT", projected="1")
    ref, = payload["receipt"]["order_refs"]
    assert all(ref[k] == v for k, v in terms.items()) and ref["reserved_qty"] == "1" and ref["reserved_cash"] == "0"
    assert payload["receipt"]["accepted_cursor"] == installed["sequence"]
    assert all(e["order_ref"] == ref["logical_order_id"] for e in tail[1:])
    _transport("uninterrupted SELL", proposal, ref, started, sent)
    assert ack["payload"]["report"]["kind"] == "ACCEPTED"
    assert ack["payload"]["venue_order_id"] == fill["payload"]["report"]["venue_order_id"] == "binance-spoto4"
    assert fill["payload"]["client_order_id"] == ref["client_order_id"]
    assert fill["payload"]["native_trade_id"] == "binance-spott5"
    assert fill["payload"]["settlement"] == dict(cost_basis="101", realized_entry_fee="0.101", fee="0.1005",
                                                 realized_pnl="-0.6005", released_reservation="0")
    assert terminal["payload"]["report"] == fill["payload"]["report"] and terminal["payload"]["state"] == "FILLED"
    phase = "idle-" if idle_first else ""
    builtin = builtin_cursor is not None
    sale = _checkpoint(path, active, rows, decision, phase=phase + "sale" if builtin else None)
    if builtin:
        # Only the new market and its receipt may advance this Worker.
        assert sale["resume"]["input_cursor"] == builtin_cursor + 2
    account = sale["account"]
    assert account == dict(cash_free="198.899", base_free="1", position="1", projected_position="1",
                           economic_revision=purchases[-1]["financial_revision"]), account
    print("PASS sale input account", account, flush=True)
    feed.confirm_flat()
    final = _durable(control, db, len(rows) + 1)
    assert final[:-1] == rows
    follow = final[-1]
    assert follow["type"] == "DECISION_ACCEPTED" and follow["strategy_instance"] == TARGET
    later = follow["payload"]["original_proposal"]
    check_signal(lane, later, feed.followup, feed.before + 2, 5, until)
    economic_decision(follow["payload"], TARGET, active["generation"], later["predecessor_revision"], follow["sequence"])
    flat = _checkpoint(path, active, final, follow, phase=phase + "flat" if builtin else None)
    if builtin:
        assert flat["resume"]["input_cursor"] == builtin_cursor + 4
        assert flat["account"] == dict(cash_free="299.2985", base_free="0", position="0", projected_position="0",
                                       economic_revision=terminal["financial_revision"])
    return final


def _stop(lane, control, active, path, rows, *, builtin=False, idle_first=False):
    command = "stop-uninterrupted"
    ack = control("stop", None, "--strategy", TARGET, "--command-id", command, "--reason", "reference-complete")
    assert ack["status"] == "STOPPED" and ack["durable_ack"] and ack["strategy_stopped"]

    def exited():
        row = strategy(scoped(control, TARGET))
        if row["worker_pid"] is None and row.get("clean_completion"):
            return row

    stopped = until(exited, "uninterrupted target clean STOP")
    assert stopped["stage"] == "STOPPED" and not stopped["active"] and not stopped["worker_ready"]
    assert not stopped.get("pause") and not stopped.get("resume_attempt") and not list(lane.rglob("resume-*"))
    assert stopped["scoped_stop_command_id"] == command and stopped["install_id"] == active["install_id"]
    proof = read(path.with_name("final-stop-proof.json"))
    assert proof["seal"] == stopped["final_stop_proof_digest"] and proof["states"]["command_id"] == command
    assert proof["owner_session"] == active["worker_session"] and proof["service_epoch"] == 1
    assert proof["auth_generation"] == active["generation"] and proof["clean_close"]
    raw = path.read_bytes()
    assert sha256(raw).hexdigest() == proof["checkpoint_file_digest"]
    checkpoint = json.loads(raw)
    resume = checkpoint["resume"]
    assert resume["clean_close"] and not resume["pending_decisions"]
    assert resume["owner_session"] == active["worker_session"] and resume["service_epoch"] == 1
    assert resume["accepted_cursor"] == checkpoint["accepted_cursor"] == rows[-1]["sequence"]
    assert resume["last_decision_key"] == rows[-1]["payload"]["decision_key"]
    if builtin:
        from paper_snapshot import inspect_builtin
        inspect_builtin(checkpoint, "idle-flat" if idle_first else "flat")
    else:
        assert _engine(checkpoint)["callback_memory"] == _memory(active, rows)
    assert checkpoint["account"]["cash_free"] == "299.2985"
    assert all(checkpoint["account"][k] == "0" for k in ("base_free", "position", "projected_position"))
    check_history(lane, active, checkpoint)
    return checkpoint


def check(root, db, owner, policy, *, builtin=False, idle_first=False, first_fee=False):
    from paper_interleaved_reference import verify_reference

    lane, control, source = prepare(root, True, callback_fixture=True, fee_confirmation=True)
    assert read(lane / "service.json")["fee_bps"] == read(lane / "venue.json")["fee_bps"] == 10
    assert source["strategy_id"] == TARGET
    bid = dict(kind="BEST_BID")
    opening = dict(kind="AND", items=[cli["compare"](bid, "EQ", "100"),
                                     cli["compare"](dict(kind="CASH_FREE"), "GT", "250")])
    source["program"]["rules"] = [
        cli["rule"]("starter", opening, "0.4"),
        cli["rule"]("open", cli["compare"](bid, "EQ", "100"), "1"),
        cli["rule"]("close", cli["compare"](bid, "EQ", "100.5"), "0")]
    markers = ("builtin-snapshot",) if builtin else ("fill-policy", "observe")
    for name in (*markers, "partial", "fee-confirmation", "repeat-reports", "overlap"):
        (lane / ("fixture-" + name)).touch(exist_ok=False)
    if first_fee:
        (lane / "fixture-first-fee").touch(exist_ok=False)
    (lane / "fixture-sibling-pending").write_bytes(b"between")
    (lane / "fixture-cut").write_bytes(b"shared-inflight")
    tape = lane / "venue-tape.jsonl"
    with ExitStack() as stack:
        feed = TradeFeed(lane, stack)
        stack.enter_context(peers(lane, PEERS, owner))
        feed.connect(stack)
        initial = control()
        assert initial["restore_epoch"] == 1 and initial["gateway_sent"] == 0
        frames = (lane / "fixture-depth.jsonl").read_bytes().splitlines()[:2]
        feed.before = len(frames)
        feed.last_update = json.loads(frames[-1])["u"]
        feed.send(b"\n".join(frames) + b"\n")
        until(lambda: control()["last_cut_sequence"] == feed.before, "initial Reader book")
        until(lambda: (market_images(lane) or [{}])[-1].get("seq") == feed.before, "initial SimVenue book")

        def input_at_bid(qty):
            frame = feed.update(1, qty, bid="100")
            feed.last_update = frame["u"]
            feed.before += 1
            until(lambda: control()["last_cut_sequence"] == feed.before, "new controlled bid")
            return frame

        with artifact(root, dict(source, strategy_id=SIBLING)) as composed:
            other = deploy(root, lane, scoped(control, SIBLING), composed, initial["auth_generation"])
        input_at_bid("52")
        marker(lane, "sibling-held")
        until(lambda: control()["open_orders"] == 1 and control()["gateway_sent"] == 1, "sibling order")
        # The next input publishes the reserved account view before scoped STOP.
        input_at_bid("53")
        files, stopped = stop_before_posting(lane, db, control, other)
        sibling = dict(sibling=strategy(scoped(control, SIBLING)), sibling_files=files,
                       sibling_state=next(p for p in files if p.name == "private-state.json"), fee_confirmation=True,
                       interleaved=True)
        for name in ("fixture-pair", "fixture-arm"):
            (lane / name).touch(exist_ok=False)
        if builtin:
            from paper_snapshot import with_snapshot

            assert policy is None
            plan = with_snapshot(source)
        else:
            plan = with_callback(source, policy)
        with artifact(root, plan) as composed:
            assert composed["request"]["program"]["rules"][0] == plan["program"]["rules"][0]
            active = deploy(root, lane, scoped(control, TARGET), composed, initial["auth_generation"], sibling=True)
        config, = lane.rglob(active["validation_digest"] + "/worker.json")
        path = config.with_name("private-state.json")
        input_at_bid("54")
        held = marker(lane, "fill-held")
        assert held["native_trade_id"] == "binance-spott2"

        def acked():
            _, _, events = _snapshot(db, 1)
            return events if sum(e["type"] == "ORDER_ACKNOWLEDGED" for e in events) == 3 else None

        before = until(acked, "three durable ACKs")
        assert before[:len(stopped)] == stopped
        input_at_bid("52")
        rows = _durable(control, db, len(before) + 1)
        idle = rows[-1]
        assert rows[:-1] == before and idle["type"] == "DECISION_ACCEPTED"
        assert idle["payload"]["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
        phase = "held" if builtin else None
        checkpoint = _checkpoint(path, active, rows, idle, phase=phase)
        assert checkpoint["account"]["cash_free"] == "198.899" and checkpoint["account"]["base_free"] == "0"
        assert checkpoint["account"]["projected_position"] == "1"
        check_books(_live(control, active, initial), held=True, **OPTIONS)
        original = tape.read_bytes()
        anchor = inspect_prefix(db, original, settled_epoch=None, through_epoch=1, **OPTIONS)
        assert anchor["events"] == rows and anchor["targets"][0] == held["client_order_id"]
        print("PASS single active target session", active["worker_session"], "three ACKs", anchor["marks"], flush=True)
        purchases = _deliver(lane, db, control, anchor, original, sibling, first_fee=first_fee)
        delivered = _checkpoint(path, active, purchases, idle, phase=phase)
        cursor = checkpoint["resume"]["input_cursor"]
        if builtin:
            assert delivered == checkpoint
            detail = "builtin checkpoint unchanged with no numbered inputs"
        else:
            # Neither the repeated t2 nor either sibling event is a target input.
            assert delivered["resume"]["input_cursor"] == cursor + 5
            detail = "live callback consumed five owned inputs"
        assert delivered["account"] == checkpoint["account"]
        if first_fee:
            assert _live(control, active, initial)["last_cut_sequence"] == feed.before
            purchases = _post_first_fee(lane, db, control, purchases)
            assert _checkpoint(path, active, purchases, idle, phase=phase) == delivered
            verify_sibling(control, sibling)
        check_books(_live(control, active, initial), held=False, **OPTIONS)
        print("PASS", detail, "with no new market or decision", cursor, delivered["resume"]["input_cursor"], flush=True)
        assert _live(control, active, initial)["last_cut_sequence"] == feed.before
        assert tape.read_bytes() == original
        if idle_first:
            purchases = _first_idle(lane, db, control, feed, active, path, purchases, delivered, builtin=builtin)
            cursor += 2
            check_books(_live(control, active, initial), held=False, **OPTIONS)
            assert tape.read_bytes() == original
        rows = _sale(lane, db, control, feed, active, path, purchases,
                     builtin_cursor=cursor if builtin else None, idle_first=idle_first)
        current = _live(control, active, initial)
        assert current["fills"] == 5 and current["gateway_sent"] == 4 and not current["open_orders"]
        assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="1")]
        assert not current["responsibilities"]["reserved"] and not current["responsibilities"]["settlement_pending"]
        assert current["fixture_books"][TARGET] == dict(BTC=dict(free="0", reserved="0", due="0"),
                                                        USDT=dict(free="299.2985", reserved="0", due="0"))
        checkpoint = _stop(lane, control, active, path, rows, builtin=builtin, idle_first=idle_first)
        verify_sibling(control, sibling)
        check_fee_sibling_history(lane, sibling, len(rows))
        assert all(row["action"] == "submit_strategy_plan" for row in read(lane / "approvals.json")["approvals"])
    stream, marks, events = _snapshot(db, 1)
    assert stream == anchor["stream"] and events[:len(rows)] == rows
    assert not any(e["type"].startswith(("DECISION_", "ORDER_", "FILL_", "TRANSPORT_")) for e in events[len(rows):])
    venue = read(lane / "venue.json")
    scope = {k: venue[k] for k in ("venue", "account", "instrument", "product")}
    raw = tape.read_bytes()
    assert raw.startswith(original)
    fills = _settled_trades(raw, (lane / "venue-tape.jsonl.market-journal").read_bytes(), scope, venue["timeline"],
                            3, True, partial=True, fee_confirmation=True)
    assert fills[-1]["client_order_id"] == rows[-2]["payload"]["report"]["client_order_id"]
    assert read(path) == checkpoint and not (lane / "overlap-start.json").exists()
    rust_process = not builtin and bool(policy.get("rust_process"))
    result = verify_reference(lane, events, checkpoint, rust_process=rust_process, builtin=builtin,
                              idle_first=idle_first, first_fee=first_fee)
    language = "builtin snapshot" if builtin else "Rust process" if rust_process else "Python"
    print(f"PASS uninterrupted epoch 1 {language} Worker, one SELL at 100.5, NO_ORDER, clean STOP", marks, flush=True)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--builtin-snapshot", action="store_true", help="Use ema.standard@1 without external events")
    mode.add_argument("--rust-fills", type=rust_fills_path, metavar="PATH",
                      help="Use the reviewed Rust callback for this uninterrupted interleaved reference")
    parser.add_argument("--idle-first", action="store_true", help="Accept a separate NO_ORDER before the first sale")
    parser.add_argument("--first-fee", action="store_true", help="Post the first t3 charge after both target buys")
    parser.add_argument("--save-reference", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    with fixture(args) as (root, db), ExitStack() as resources:
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        policy = None
        if not args.builtin_snapshot:
            policy = stage(root, resources, "three", partial=True, interleaved=True, rust_fills=args.rust_fills)
        result = check(root, db, owner, policy, builtin=args.builtin_snapshot, idle_first=args.idle_first,
                       first_fee=args.first_fee)
    if args.save_reference is not None:
        with args.save_reference.open("xb") as output:
            output.write(_canonical(result) + b"\n")
