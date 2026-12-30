"""Fresh shared Spot PAPER purchase after two durable risk refusals."""
from contextlib import ExitStack, closing
from decimal import Decimal
from hashlib import sha256
import json

from check_managed_paper_pause import PEERS, observe_paused_owner, request_pause, verify_paused
from check_prepared_paper_once import peers, until
from check_shared_paper_resume import audit_use, scoped, verify_sibling
from check_strategy_paper import read, save
from clean_paper_restore import strategy
from paper_fee_sale_restart import FeeTradeFeed
from paper_inflight_journal import _purchase, _snapshot
from paper_pause_witness import _chain, prepare_witness
from paper_resume_probe import first_decision, market_images, resume_requests, stop_resumed
from paper_resume_trade import check_checkpoint, check_signal
from paper_spot_watch import balances

PRIMARY, OTHER = "example-paper", "second-paper"


def _journal(db, pause):
    stream = pause["book"]["stream_id"]
    with closing(db.cursor()) as cursor:
        cursor.execute("""SELECT sequence, payload FROM myrmeon_journal.journal_events
                          WHERE stream_id=%s AND epoch=1 ORDER BY sequence""", (stream,))
        rows = cursor.fetchall()
    assert len(rows) == rows[-1][0] == pause["durable_prefix"]
    assert rows[-1][1]["event_id"] == pause["durable_digest"]
    actions = [e["payload"]["receipt"] for _, e in rows
               if e["type"] == "DECISION_ACCEPTED" and e["strategy_instance"] == PRIMARY]
    *buys, idle = actions
    assert len(buys) in (1, 2) and all(len(b["order_refs"]) == 1 for b in buys)
    assert not idle["order_refs"]
    assert idle["accepted_cursor"] == pause["accepted_cursor"]
    return idle


def _single_after_release(lane, db, control, feed, frame, observe):
    # Same price, new market input, new decision. Both refused holds must be gone.
    (lane / "fixture-arm").rename(lane / "fixture-next")
    feed.last_update = frame["u"]
    signal = feed.update(1, "56", bid="100.5")
    ref = observe()
    until(lambda: control()["live_durable_prefix"] == 15, "single buy after both releases")
    _, _, events = _snapshot(db, 1)
    buy, install, *prefix, fill, terminal = events[8:]
    assert buy["type"] == "DECISION_ACCEPTED" and buy["payload"]["receipt"]["order_refs"] == [ref]
    check_signal(lane, buy["payload"]["original_proposal"], signal, 4, 0, until)
    assert len(prefix) == 3
    transports = [e for e in prefix if e["type"] == "TRANSPORT_INSTALLED"]
    ack, = [e for e in prefix if e["type"] == "ORDER_ACKNOWLEDGED"]
    trade, = [item for item, _ in _chain((lane / "venue-tape.jsonl").read_bytes())]
    _purchase(buy, [trade], [install, *transports, ack, fill, terminal], 1)
    assert trade["native_trade_id"] == "binance-spott1"
    print("PASS same outside hold, one new decision, one purchase", ref["logical_order_id"], flush=True)
    return signal


def pause_after_refusals(lane, db, control, installed, initial, feed, frame, reader, observe=None):
    target = scoped(control, PRIMARY)
    other = scoped(control, OTHER)
    reply = control("stop", None, "--strategy", OTHER, "--command-id", "sibling-stop",
                    "--reason", "fixture-sibling")
    assert reply["status"] == "STOPPED" and reply["durable_ack"] and reply["strategy_stopped"]
    until(lambda: strategy(other).get("clean_completion"), "sibling clean STOP")
    sibling = strategy(other)
    assert sibling["worker_pid"] is None and sibling["scoped_stop_command_id"] == "sibling-stop"
    files = {}
    for name, row in installed.items():
        config, = lane.rglob(row["validation_digest"] + "/worker.json")
        files[name] = config.with_name("private-state.json")
    buys = int(observe is not None)
    if observe:
        frame = _single_after_release(lane, db, control, feed, frame, observe)
    # Refresh the target against the actual book before sealing the pause.
    head = 9 + 7 * buys
    feed.last_update = frame["u"]
    feed.update(1, "57", bid="100.6")
    until(lambda: control()["live_durable_prefix"] == head, "one new idle decision")
    until(lambda: read(files[PRIMARY])["accepted_cursor"] == head, "released book reflected at Worker")
    account = read(files[PRIMARY])["account"]
    assert account["cash_free"] == str(300 - 101 * buys) and account["base_free"] == str(buys)
    assert reader.poll() is None
    reader.terminate()
    reader.wait(timeout=8)
    row = installed[PRIMARY]
    pause = request_pause(target, row, initial, lane, shared=True)
    assert pause["shared_lane"][OTHER]["stop_command_id"] == "sibling-stop"
    proof = files[PRIMARY].with_name("final-stop-proof.json")
    saved = dict(pause=pause, path=proof, proof_bytes=proof.read_bytes(),
                 tape=(lane / "venue-tape.jsonl").read_bytes(), buys=buys,
                 journal_check=_journal, owner_session=row["worker_session"], writer=initial["writer_instance_id"],
                 sibling=sibling, sibling_state=files[OTHER],
                 sibling_files={p: p.read_bytes() for p in (files[OTHER], files[OTHER].with_name(proof.name))})
    verify_paused(lane, db, target, saved, 1)
    verify_sibling(control, saved)
    print("PASS two risk refusals, sibling STOP and explicit pause", pause["durable_prefix"], flush=True)
    return saved


def _launch(lane, db, target, saved, status):
    request, _ = resume_requests(lane, saved, status)
    wrong = request("resume-wrong-gateway", mismatch=True)
    refused = target(*wrong)
    assert refused["status"] == "REJECTED" and refused["reason"] == "RESUME_GATEWAY_APPROVAL_MISMATCH", refused
    assert target()["gateway_stopped"] and strategy(target)["worker_pid"] is None
    args = request("resume-current")
    # Both independent synthetic reviews see the same paused target and
    # original writer transition. Only the first command may acquire it.
    contender = request("resume-contender")
    assert contender[1]["pause_seal"] == args[1]["pause_seal"]
    assert contender[1]["target_auth_generation"] == args[1]["target_auth_generation"]
    reply = target(*args)
    assert reply["status"] == "RESUME_LAUNCHED", reply
    audit_use(lane, args, reply)

    def active():
        row = strategy(target)
        if row["active"]:
            return row
        if not row["worker_pid"]:
            raise AssertionError((row["stage"], row.get("resume_reason")))
    row = until(active, "newly authorized Worker")
    proof = row["resume_verified"]
    assert row["worker_ready"] and row["install_id"] == saved["pause"]["install_id"]
    assert row["generation"] == status["auth_generation"] + 1 == args[1]["target_auth_generation"]
    assert proof["worker_session"] == row["worker_session"]
    assert all(proof[k] == saved["pause"][k] for k in ("input_cursor", "accepted_cursor"))
    assert proof["account"]["cash_free"] == str(300 - 101 * saved["buys"])
    assert proof["account"]["base_free"] == str(saved["buys"])
    path = lane / "service-status.paper-registry.json"
    image = path.read_bytes()
    registry = json.loads(image)
    assert "resume-contender" not in registry["receipts"]
    for ref in (contender[contender.index("--approval") + 1], contender[1]["gateway_approval_ref"]):
        assert sha256(ref.encode()).hexdigest() not in registry["used"]
    blocked = target(*contender)
    assert blocked["status"] == "REJECTED" and blocked["reason"] == "SHARED_PAPER_RESTART_SCOPE_LOCKED", blocked
    assert path.read_bytes() == image
    assert target(*args) == reply and strategy(target)["worker_pid"] == row["worker_pid"]
    assert path.read_bytes() == image
    print("PASS second resume rejected, both competing approvals unused, same registry and Worker", flush=True)
    assert first_decision(db, args[1]["stream_id"], 3) is None and not target()["gateway_sent"]
    print("PASS mismatched gateway denied, new grant consumed once, no replay", row["generation"], flush=True)
    return row, args, reply


def _buy(lane, db, target, saved, feed, active, events, decisions):
    signal = feed.update(2, "61", bid="100.7")
    index = len(feed.frames)
    count = saved["buys"] + 1
    qty, gross, base, cash = ("0.5", "50.5", "1.5", "148.5") if count == 2 else ("1", "101", "1", "199")
    until(lambda: target()["fills"] == count and not target()["open_orders"], "fresh buy settled")
    feed.update(3, "62", bid="100.8")
    head = len(events) + 8  # decision, installation, two transports, ACK, fill, terminal, idle decision
    until(lambda: target()["live_durable_prefix"] == head, "settled decision and refreshed account")
    state_path = saved["path"].parent / "resume-3" / "private-state.json"
    until(lambda: read(state_path)["accepted_cursor"] == head, "resumed Worker receipt")
    state = read(state_path)
    assert state["account"]["cash_free"] == cash and state["account"]["base_free"] == base
    status = target()
    assert status["gateway_sent"] == 1 and status["fills"] == count and not status["responsibilities"]["reserved"]
    assert status["fixture_books"][OTHER]["USDT"] == dict(free="200", reserved="0", due="0")
    assert status["fixture_books"][OTHER]["BTC"] == dict(free="0", reserved="0", due="0")
    assert status["fixture_books"][PRIMARY]["USDT"]["free"] == cash
    assert status["fixture_books"][PRIMARY]["BTC"]["free"] == base
    stream, heads, rows = _snapshot(db, 3)
    assert rows[:len(events)] == events
    buy, install, *prefix, fill, terminal, idle = rows[len(events):]
    assert buy["type"] == idle["type"] == "DECISION_ACCEPTED"
    assert buy["strategy_instance"] == idle["strategy_instance"] == PRIMARY
    assert not idle["payload"]["receipt"]["order_refs"]
    check_checkpoint(state, active, idle["payload"])
    proposal = buy["payload"]["original_proposal"]
    check_signal(lane, proposal, signal, index, saved["buys"], until, bid="100.7")
    ref, = buy["payload"]["receipt"]["order_refs"]
    assert ref["auth_generation"] == active["generation"] and ref["reserved_cash"] == gross
    assert ref["strategy_instance"] == PRIMARY and ref["side"] == "BUY" and ref["qty"] == qty
    for old in decisions:
        original, = old["payload"]["receipt"]["order_refs"]
        assert all(ref[k] != original[k] for k in ("client_order_id", "logical_order_id"))
        assert old["payload"]["decision_key"] != buy["payload"]["decision_key"]
    transports = [e for e in prefix if e["type"] == "TRANSPORT_INSTALLED"]
    ack, = [e for e in prefix if e["type"] == "ORDER_ACKNOWLEDGED"]
    assert len(prefix) == 3 and len(transports) == 2
    tape = (lane / "venue-tape.jsonl").read_bytes()
    trades = [item for item, _ in _chain(tape)]
    assert tape.startswith(saved["tape"]) and len(trades) == count
    trade = trades[-1]
    assert trade["native_trade_id"] == f"binance-spott{count}"
    _purchase(buy, [trade], [install, *transports, ack, fill, terminal], 3, placed=3)
    stop_resumed(target, saved, active, until)
    print("PASS new signal and order", ref["logical_order_id"], heads, "cash", cash, "/ 200", flush=True)
    return rows, tape


def execute(lane, db, control, owner, account, saved, frames, events, decisions, current):
    target = scoped(control, PRIMARY)
    # Stop the original two-report rendezvous in this disposable test owner.
    if not saved["buys"]:
        (lane / "fixture-arm").rename(lane / "pair-rendezvous-complete")
    writers = {saved["writer"]}
    cutoff = 0
    tape = saved["tape"]
    for epoch in (2, 3, 4):
        count = saved["buys"] + int(epoch == 4)
        cfg, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=count, half_buy=count == 2)
        cutoff = statement["cutoff_ns"]
        path = lane / f"service-{epoch}.json"
        save(path, cfg)
        (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
        reader = read(lane / "reader.json")
        reader["dataset"] = str((lane / "fixture-depth.jsonl").resolve())
        reader.pop("wire_loopback_addr")
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            feed = FeeTradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, owner, service_config=path))
            feed.connect(stack)
            status = control()
            report = read(lane / "service-status.recovery.json")
            observe_paused_owner(lane, statement, status)
            if saved["buys"]:
                totals = {b["asset"]: b["free"] for b in statement["balances"]}
                assert totals == ({"BTC": "1.5", "USDT": "348.5"} if epoch == 4
                                  else {"BTC": "1", "USDT": "399"})
                # The outside observation is separate from simulator assets.
                # Even charging it in full leaves a positive quote remainder.
                residual = Decimal(totals["USDT"]) - Decimal(current["locked"])
                assert residual == Decimal("50.49999999" if epoch == 4 else "100.99999999")
                print("PASS retained outside hold comparison", epoch, residual, flush=True)
            assert status["restore_epoch"] == epoch and status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            assert status["gateway_stopped"] and status["stopped"] and not status["gateway_sent"]
            assert status["economic_restore_complete"] and status["send_control"] == "AWAITING_SEND_GRANT"
            assert report["terminal_witnesses"] == count and not report["paper_terminal_coverage"]
            assert report["paper_unsent_coverage"] is (count == 0)
            assert report["paper_mixed_coverage"] is (count > 0), report["paper_mixed_coverage"]
            assert not report["installed_fills"] and not report["unknown_open_orders"]
            verify_sibling(control, saved)
            if epoch != 4:
                verify_paused(lane, db, target, saved, epoch)
            until(lambda: control()["live_durable_prefix"] == len(events) + 1, "account observation")
            stream, heads, rows = _snapshot(db, epoch)
            assert rows[:-1] == events and rows[-1]["type"] == "RECOVERY_OBSERVED"
            assert rows[-1]["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
            events = rows
            feed.send(b"\n".join(frames) + b"\n")
            feed.last_update = json.loads(frames[-1])["u"]
            frame = feed.update(1, str(56 + epoch), bid="100.7" if epoch != 4 else "100.9")
            until(lambda: control()["last_cut_sequence"] == len(frames)+1, "fresh stopped Reader")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames)+1, "fresh stopped venue")
            assert market_images(lane)[-1]["bids"][0]["price"] == frame["b"][0][0]
            assert not control()["gateway_sent"] and first_decision(db, stream, epoch) is None
            assert not strategy(target)["worker_pid"] and (lane / "venue-tape.jsonl").read_bytes() == tape
            print("PASS stopped replacement", heads, "unsent", report["paper_unsent_coverage"],
                  "mixed", report["paper_mixed_coverage"], "terminals", count, flush=True)
            if epoch == 3:
                active, args, reply = _launch(lane, db, target, saved, status)
                events, tape = _buy(lane, db, target, saved, feed, active, events, decisions)
            elif epoch == 4:
                assert target(*args) == reply
                audit_use(lane, args, reply)
                assert control()["gateway_stopped"] and not control()["gateway_sent"]
                assert status["fills"] == count and not status["open_orders"]
                expected = ("148.5", "1.5") if count == 2 else ("199", "1")
                assert status["fixture_books"][PRIMARY]["USDT"]["free"] == expected[0]
                assert status["fixture_books"][PRIMARY]["BTC"]["free"] == expected[1]
                assert status["fixture_books"][OTHER]["USDT"]["free"] == "200"
                assert not strategy(target)["worker_pid"]
            frames = feed.frames
            verify_sibling(control, saved)
        assert balances(db, account) == current
        assert _snapshot(db, epoch)[2] == events and (lane / "venue-tape.jsonl").read_bytes() == tape
    print("PASS one new buy, sibling unchanged, no duplicate after fourth owner", heads, flush=True)
