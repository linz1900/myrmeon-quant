"""Shared PAPER only: an accepted SELL with no bytes must not retire the first-write review."""
from contextlib import closing
from hashlib import sha256
import time

from check_prepared_paper_once import marker
from check_strategy_paper import cli, read, save
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot, _transport
from paper_paused_fills import _engine
from paper_resume_probe import market_images, resume_block
from paper_resume_trade import (_deferred_publication, check_checkpoint, check_execution, check_signal, trade_events,
                                verify_trade)
from paper_snapshot import wait_decision


def _zero_prefix(db, active, payload, until, *, idle=None, veto=b"risk-restricted"):
    verified = active["resume_verified"]
    order, = payload["receipt"]["order_refs"]
    logical = order["logical_order_id"]
    stream = active["order_timeline"]["stream_id"]

    def released():
        with closing(db.cursor()) as cur:
            cur.execute("""
                SELECT e.sequence FROM myrmeon_journal.journal_events e
                JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
                WHERE e.stream_id = %s AND e.epoch = 3 AND e.sequence <= s.durable_prefix
                  AND e.payload->>'order_ref' = %s AND e.event_type = 'RESERVATION_RELEASED'
            """, (stream, logical))
            return cur.fetchone()

    end, = until(released, "durable reservation release after a zero-byte SELL")
    domain, _, events = _snapshot(db, 3)
    assert domain == stream and end == len(events)
    suffix = events[verified["prefix"]:]
    placement = suffix
    if idle is not None:
        hold, *placement = suffix
        assert hold["type"] == "DECISION_ACCEPTED" and hold["sequence"] == idle[1] and hold["payload"] == idle[5]
        assert hold["order_ref"] is None and hold["payload"]["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
    assert [e["type"] for e in placement] == [
        "DECISION_ACCEPTED", "ORDER_INSTALLED", "TRANSPORT_INSTALLED", "RESERVATION_RELEASED"]
    decision, installed, fact, release = placement
    assert decision["payload"] == payload and installed["sequence"] == payload["receipt"]["accepted_cursor"]
    assert all(e["stream_epoch"] == 3 and e["strategy_instance"] == active["strategy_id"]
               and e["auth_generation"] == active["generation"] for e in suffix)
    assert all(e["order_ref"] == logical and e["fill_ref"] is None for e in placement[1:])
    assert installed["payload"]["decision_key"] == payload["decision_key"]
    assert installed["payload"]["order_id"] == logical
    for key in ("client_order_id", "side", "price", "qty", "reserved_qty", "reserved_cash"):
        assert installed["payload"][key] == order[key]
    attempt = cli["_desk_digest"](dict(schema="myrmeon-send-attempt/1", order=logical,
                                      auth_generation=active["generation"], writer_attempt=0))
    transport = fact["payload"]
    assert transport["kind"] == "PROVEN_NOT_SENT" and transport["logical_order_id"] == logical
    reason = veto if idle is not None else b"transport-zero-prefix"
    assert transport["wire_digest"] == sha256(reason).hexdigest()
    assert transport["attempt_id"] == fact["attempt_ref"] == release["attempt_ref"] == attempt
    assert release["payload"] == dict(reason="PROVEN_NOT_SENT", writer_id=transport["writer_id"],
                                      writer_sequence=transport["writer_sequence"])
    assert release["financial_revision"] == fact["financial_revision"] == payload["receipt"]["economic_revision"] + 1
    return suffix


def _snapshot_state(state, count, value):
    body = _engine(state)
    node, = body["plan"]["instances"]
    assert node["state"] == dict(schema="ema-standard/1", period=2, value=value, samples=count)
    assert body["updates"] == state["warmup_samples"] == count
    assert state["resume"]["input_cursor"] == count * 2 and not state["resume"]["pending_decisions"]


def wait_sale(saved, active, payload, until):
    path = saved["path"].parent / "resume-3" / "private-state.json"

    def committed():
        try:
            state = read(path)
        except (FileNotFoundError, PermissionError):
            return None
        if state["accepted_cursor"] != payload["receipt"]["accepted_cursor"] or state["resume"]["pending_decisions"]:
            return None
        check_checkpoint(state, active, payload)
        assert state["account"] == dict(active["resume_verified"]["account"],
                                        economic_revision=saved["zero_events"][-1]["financial_revision"])
        if saved["first_zero"] == "waiting":
            _snapshot_state(state, 5, "100.48148148")
        else:
            _snapshot_state(state, 4, "100.44444444")
        return state

    until(committed, "second SELL receipt on a different book")


def after_zero(lane, db, control, saved, until, active, payload, feed, args, reply):
    assert saved["builtin_snapshot"] and saved["first_fee"] and saved["buy_fills"] == 4
    original = payload["receipt"]["order_refs"][0]
    saved["zero_events"] = _zero_prefix(db, active, payload, until)
    release = saved["zero_events"][-1]
    wait_decision(saved, payload, "sale")
    path = saved["path"].parent / "resume-3" / "private-state.json"
    committed = read(path)
    check_checkpoint(committed, active, payload)
    approvals = (lane / "approvals.json").read_bytes()
    refs = (args[args.index("--approval")+1], args[1]["gateway_approval_ref"])
    pair = [a for a in read(lane / "approvals.json")["approvals"] if a["approval_ref"] in refs]
    assert len(pair) == len(set(refs)) == 2

    def still_funded():
        status = control()
        assert status["gateway_sent"] == 0 and status["fills"] == 4 and not status["open_orders"]
        assert not status["responsibilities"]["reserved"] and not status["responsibilities"]["settlement_pending"]
        assert status["responsibilities"]["positions"] == [dict(asset="BTC", quantity="2")]
        for name, cash in (("example-paper", "198.899"), ("second-paper", "98.899")):
            assert status["fixture_books"][name] == dict(
                BTC=dict(free="1", reserved="0", due="0"), USDT=dict(free=cash, reserved="0", due="0"))
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]

    still_funded()
    assert strategy(control)["worker_session"] == active["worker_session"]
    stream = saved["pause"]["book"]["stream_id"]
    history = [row for row in trade_events(db, stream, include_acks=True) if row[0] < 3]
    check_execution(lane, history, saved)
    print("PASS zero bytes, durable PROVEN_NOT_SENT and release", release["sequence"],
          "accepted", committed["accepted_cursor"], "input", committed["resume"]["input_cursor"],
          "client", original["client_order_id"], "no send or fill", flush=True)

    log = lane / "service-status.management.log"
    prior = log.read_bytes() if log.exists() else b""
    assert not (lane / "deferred-observed.json").exists()
    (lane / "fixture-deferred-observation").touch(exist_ok=False)
    if saved["first_zero"] == "changed":
        # Arm the ingress hold only after the original placement and its receipt.
        gate = lane / "fixture-release"
        if gate.exists():
            gate.rename(lane / "earlier-release")
        assert not (lane / "first-held.json").exists()
        (lane / "fixture-observer-pending").touch(exist_ok=False)

    if saved["first_zero"] in ("waiting", "withdrawn", "interrupted"):
        assert marker(lane, "zero-ack-held") == release
        if saved["first_zero"] == "withdrawn":
            sequence = read(lane / "approvals.json")
            gateway, = [a for a in pair if a["approval_ref"] == refs[1]]
            sequence["approvals"].remove(gateway)
            save(lane / "approvals.json", sequence)
            assert read(lane / "approvals.json") == sequence
            approvals = (lane / "approvals.json").read_bytes()
        denied_frame = feed.update(2, "49")
        refused = marker(lane, "zero-ack-refusal")
        assert refused["owner_session"] == active["worker_session"]
        assert refused["code"] == "RESUME_UNSENT_COMMIT_PENDING"
        proposal = refused["proposal"]
        assert proposal["actions"] == payload["original_proposal"]["actions"]
        assert proposal["predecessor_revision"] == release["financial_revision"]
        check_signal(lane, proposal, denied_frame, feed.before + 2, 4, until)

        def rejected_receipt():
            try:
                new = read(path)
            except (FileNotFoundError, PermissionError):
                return None
            if new["resume"]["input_cursor"] < committed["resume"]["input_cursor"] + 2:
                return None
            assert new["accepted_cursor"] == committed["accepted_cursor"]
            assert new["resume"]["last_decision_key"] == payload["decision_key"]
            _snapshot_state(new, 4, "100.44444444")
            return new

        if "before_refusal_delivery" in saved:
            assert saved["first_zero"] == "interrupted"
            committed = saved["before_refusal_delivery"](active, committed, refused)
        else:
            committed = until(rejected_receipt, "a refused placement without advancing the accepted cursor")
        assert not (lane / "zero-ack-applied.json").exists()
        assert _snapshot(db, 3)[-1][-1] == release
        still_funded()
        print("PASS pending terminal ACK, refused SELL with accepted cursor", committed["accepted_cursor"],
              "input", committed["resume"]["input_cursor"], "SQL", release["sequence"], flush=True)
        if saved["first_zero"] == "interrupted":
            assert (lane / "approvals.json").read_bytes() == approvals
            assert all(a["expires_at_ns"] > time.time_ns() for a in pair)
            saved["ack_cut"] = committed
            return  # Leave the real ACK withheld until the owning process exits.
        (lane / "fixture-release-zero-ack").touch(exist_ok=False)
        assert marker(lane, "zero-ack-applied") == dict(through=release["sequence"])
        feed.sale = feed.update(3, "48")
    else:
        feed.sale = feed.update(2, "49")
    if saved["first_zero"] == "withdrawn":
        until(lambda: strategy(control)["stage"] == "STOPPED", "withdrawn approval after zero bytes")
        diagnosis = until(lambda: resume_block(log, prior, active["strategy_id"]), "withdrawal diagnosis")
        assert diagnosis["reason"] == "invalid input: APPROVAL_UNKNOWN", diagnosis
        assert not (lane / "deferred-observed.json").exists()
        until(lambda: market_images(lane)[-1]["seq"] == feed.before + 3, "fresh quote after ACK")
        assert control(*args) == reply
        still_funded()
        print("PASS gateway approval withdrawn during ACK hold, STOP before next sale", flush=True)
    elif saved["first_zero"] == "changed":
        _deferred_publication(lane, path, active, committed, b"", "zero-pending", until)
        held = read(lane / "first-held.json")
        assert held["sequence"] == feed.before + 2 and held["decision_key"] != payload["decision_key"]
        until(lambda: strategy(control)["stage"] == "STOPPED", "changed second placement stopped")
        diagnosis = until(lambda: resume_block(log, prior, active["strategy_id"]), "deferred checkpoint diagnosis")
        assert diagnosis["reason"] == "invalid input: SHARED_PAPER_DEFERRED_CHECKPOINT_MISMATCH", diagnosis
        assert not (lane / "deferred-observed.json").exists()
        until(lambda: market_images(lane)[-1]["seq"] == feed.before + 2, "second quote reached simulator")
        book = market_images(lane)[-1]
        assert book["trade_prefix"] == 4 and book["bids"][0] == dict(price="100.5", qty="49")
        still_funded()
        assert control(*args) == reply
        print("PASS blocked changed pending checkpoint with both reviews intact", diagnosis, flush=True)
    else:
        def accepted():
            rows = trade_events(db, stream, include_acks=True)
            return next((r for r in rows if r[0] == 3 and r[1] > release["sequence"] and r[1] <= r[-1]), None)

        row = until(accepted, "durable second placement on a fresh market update")
        assert row[3] == "DECISION_ACCEPTED" and row[2] == active["generation"] and row[6] == active["strategy_id"]
        second = row[5]
        assert second["decision_key"] != payload["decision_key"]
        assert second["next_client_ordinal"] == payload["next_client_ordinal"] + 1
        ref, = second["receipt"]["order_refs"]
        assert all(ref[k] != original[k] for k in ("logical_order_id", "client_order_id"))
        observed = read(lane / "deferred-observed.json")
        assert observed["head"] == observed["accepted"] == committed["accepted_cursor"]
        assert observed["input"] in (committed["resume"]["input_cursor"], committed["resume"]["input_cursor"]+1)
        assert observed["generation"] >= observed["verified"] >= active["resume_verified"]["checkpoint_generation"]
        print("PASS deferred recheck after zero bytes", observed, "new client", ref["client_order_id"], flush=True)
        verify_trade(lane, db, control, saved, until, active, row[1], second, feed, args, reply, zero=release)
    assert (lane / "approvals.json").read_bytes() == approvals
    assert all(a["expires_at_ns"] > time.time_ns() for a in pair)
    saved["audit_use"](args, reply)


def verify_boundary(lane, saved, suffix, final):
    """After Service exit, recheck the complete economic suffix, including SQL-only transport facts."""
    prefix = saved["zero_events"]
    assert suffix[:len(prefix)] == prefix and final["stage"] == "STOPPED" and final["worker_pid"] is None
    later = [e for e in suffix[len(prefix):] if e["order_ref"] is not None or
             e["type"].startswith(("DECISION_", "ORDER_", "TRANSPORT_", "FILL_", "RESERVATION_"))]
    if saved["first_zero"] in ("changed", "withdrawn"):
        assert not later and (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        return
    assert [e["type"] for e in later] == [
        "DECISION_ACCEPTED", "ORDER_INSTALLED", "TRANSPORT_INSTALLED", "TRANSPORT_INSTALLED",
        "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL", "DECISION_ACCEPTED"]
    decision = later[0]["payload"]
    ref, = decision["receipt"]["order_refs"]
    _transport("fresh SELL", decision["original_proposal"], ref, later[2], later[3])
    assert all(e["order_ref"] == ref["logical_order_id"] for e in later[1:-1])
    assert final["clean_completion"] and not later[-1]["payload"]["receipt"]["order_refs"]
    checkpoint = read(saved["path"].parent / "resume-3" / "private-state.json")
    if saved["first_zero"] == "waiting":
        _snapshot_state(checkpoint, 6, "100.49382716")
    else:
        _snapshot_state(checkpoint, 5, "100.48148148")
    print("PASS exactly one later simulated SELL, ACK, fill and terminal, no repeated order", flush=True)
