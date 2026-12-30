"""Exercise fresh scoped resume after two witnessed, paused PAPER restarts."""
import hashlib
import json
import time

from check_prepared_paper_once import marker
from check_strategy_paper import cli, read, save
from clean_paper_restore import strategy
from paper_pause_witness import _chain

FIRST_CUTS = ("first", "first-worker", "first-sibling", "first-expiry",
              "first-worker-change", "first-gateway-change", "first-account", "first-typed")


def market_images(lane):
    """Read only complete chained records while the simulator is appending."""
    data = (lane / "venue-tape.jsonl.market-journal").read_bytes()
    return [row for row, _ in _chain(data[:data.rfind(b"\n") + 1]) if row["kind"] == "MARKET"]


def decision_book(lane, proposal, until, *, trade_prefix=1):
    """Join the exact SQL proposal cut to the published SimVenue execution image."""
    cut = proposal["cut_ref"]
    digest = cli["_desk_digest"]({k: v for k, v in cut.items() if k != "digest"})
    assert digest == cut["digest"]
    reference = cli["_desk_digest"](["myrmeon-execution-price/1", "binance-spot", "SPOT", "BTCUSDT", digest])
    if any(action["kind"] == "PLACE_IOC" for action in proposal["actions"]):
        assert proposal["dependencies"] == [reference]
    matches = until(lambda: [m for m in market_images(lane) if m["execution_market_ref"] == reference],
                    f"simulated market publication for cut {digest}")
    image, = matches
    assert image["instrument"] == "BTCUSDT" and image["trade_prefix"] == trade_prefix
    assert image["seq"] == cut["apply_sequence"] and image["source_generation"] == cut["source_generation"]
    return {key: image[key] for key in ("instrument", "bids", "asks", "last_price")}


def economic_decision(payload, strategy_id, generation, revision, sequence):
    """Check occurrence-specific evidence locally. Compare the intent and outcome across cuts."""
    proposal, receipt = payload["original_proposal"], payload["receipt"]
    key, trigger = proposal["decision_key"], proposal["trigger_key"]
    assert proposal["strategy_instance"] == key["strategy_id"] == strategy_id
    assert proposal["auth_generation"] == generation
    assert proposal["predecessor_revision"] == key["predecessor_revision"] == revision
    assert trigger["mode"] == "PAPER" and trigger["logical_run"] == proposal["logical_run"]
    assert trigger["scope"] == proposal["cut_ref"]["scope"]
    assert key["trigger_digest"] == cli["_desk_digest"](trigger)
    assert cli["_desk_digest"](key) == payload["decision_key"] == receipt["decision_key"]
    assert payload["payload_digest"] == proposal["payload_digest"]
    assert proposal["actions"] == [{"kind": "NO_ORDER"}] and proposal["dependencies"] == []
    assert receipt["accepted_cursor"] == sequence and receipt["economic_revision"] == revision + 1
    assert receipt["disposition"]["disposition"] == "ACCEPTED" and receipt["order_refs"] == []
    assert payload["actions"] == 0 and payload["orders"] == [] and not payload.get("cancellations")
    return dict(strategy=strategy_id, version=key["strategy_version"], slot=key["decision_slot"],
                trigger={k: v for k, v in trigger.items() if k != "canonical_occurrence_key"},
                actions=proposal["actions"], guard=proposal.get("position_guard"),
                options=proposal.get("perp_options"), dependencies=proposal["dependencies"],
                disposition=receipt["disposition"], orders=payload["orders"], refs=receipt["order_refs"],
                next_client_ordinal=payload["next_client_ordinal"])


def funded_controls(lane, db, row, funded, until, *, trade_prefix=1):
    """The prepared Reader alternates two books. Capture both before requesting pause."""
    resume, account = funded["resume"], funded["account"]
    assert resume["owner_session"] == row["worker_session"] and resume["service_epoch"] == 1
    assert resume["program_digest"] == row["program_digest"] and funded["manifest_digest"] == row["manifest_digest"]
    assert funded["checkpoint_digest"] == cli["_desk_digest"](
        {k: v for k, v in funded.items() if k != "checkpoint_digest"})
    start = funded["accepted_cursor"]

    def consecutive():
        cursor = db.cursor()
        try:
            cursor.execute("""
                SELECT e.sequence, e.auth_generation, e.payload->>'strategy_instance', e.payload->'payload'
                  FROM myrmeon_journal.journal_events e
                  JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
                 WHERE e.stream_id = %s AND e.epoch = 1 AND e.sequence BETWEEN %s AND %s
                   AND e.sequence <= s.durable_prefix AND e.event_type = 'DECISION_ACCEPTED'
                 ORDER BY e.sequence
            """, (row["order_timeline"]["stream_id"], start, start + 1))
            rows = cursor.fetchall()
            return rows if len(rows) == 2 else None
        finally:
            cursor.close()

    rows = until(consecutive, "two consecutive durable decisions from the uninterrupted funded Worker")
    source, = funded["source_cuts"]
    assert rows[0][3]["decision_key"] == resume["last_decision_key"]
    assert source["product"] == "SPOT" and source["cut"]["venue"] == "binance-spot"
    assert source["cut"]["cut_ref"] == rows[0][3]["original_proposal"]["cut_ref"]
    # The second observation inherits the first balances only through a contiguous
    # NO_ORDER receipt, with no intervening event or skipped financial revision.
    revision = account["economic_revision"]
    controls = []
    for sequence, auth, owner, payload in rows:
        assert owner == row["strategy_id"] and auth == row["generation"]
        decision = economic_decision(payload, owner, auth, revision, sequence)
        book = decision_book(lane, payload["original_proposal"], until, trade_prefix=trade_prefix)
        if not controls:
            assert all(source["cut"][k] == v for k, v in book.items())
        controls.append((book, decision, sequence))
        revision = payload["receipt"]["economic_revision"]
    assert {book["bids"][0]["qty"] for book, _, _ in controls} == {"50", "51"}
    return account, controls


def compare_funded(lane, saved, account, payload, generation, sequence, until):
    original, controls = saved["controls"]
    balances = {k: v for k, v in account.items() if k != "economic_revision"}
    assert balances == {k: v for k, v in original.items() if k != "economic_revision"}
    current = economic_decision(payload, saved["pause"]["strategy_id"], generation,
                                account["economic_revision"], sequence)
    book = decision_book(lane, payload["original_proposal"], until, trade_prefix=saved.get("buys", 1))
    matches = [(decision, seq) for image, decision, seq in controls if image == book]
    assert len(matches) == 1, ("missing unique uninterrupted book", book)
    expected, prior = matches[0]
    assert prior <= saved["pause"]["accepted_cursor"] and current == expected, (current, expected)
    print("PASS matched uninterrupted and resumed NO_ORDER decisions", prior, sequence,
          "book", book, "account", balances, flush=True)


def resume_block(log, prior, strategy_id):
    data = log.read_bytes() if log.exists() else b""
    assert data.startswith(prior)
    # Only newly started, complete records count. Earlier negative
    # commands can legitimately mention the same approval failure.
    offset = len(prior)
    if prior and not prior.endswith(b"\n"):
        newline = data.find(b"\n", offset)
        if newline < 0:
            return None
        offset = newline + 1
    for line in data[offset:].split(b"\n")[:-1]:
        entry = json.loads(line)
        if entry.get("type") == "PAUSED_RESUME_BLOCKED" and entry.get("strategy") == strategy_id:
            return entry
    return None


def first_decision(db, stream, epoch):
    """Read from the independent fixture connection, never from the Worker."""
    cursor = db.cursor()
    try:
        cursor.execute("""
            SELECT e.sequence, e.auth_generation, e.payload->>'strategy_instance',
                   e.payload->'payload', s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.stream_id = %s AND e.epoch = %s AND e.sequence <= s.durable_prefix
               AND e.event_type IN ('DECISION_ACCEPTED', 'DECISION_REJECTED')
             ORDER BY e.sequence LIMIT 1
        """, (stream, epoch))
        return cursor.fetchone()
    finally:
        cursor.close()


def unchanged(lane, db, saved, epoch):
    """A failed handoff must preserve the sealed source and produce no fresh decisions."""
    stream = saved["pause"]["book"]["stream_id"]
    for current in range(3, epoch + 1):
        assert first_decision(db, stream, current) is None, ("decision during blocked resume", current)
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    proof = saved["path"]
    assert proof.read_bytes() == saved["proof_bytes"]
    state = proof.with_name("private-state.json")
    assert hashlib.sha256(state.read_bytes()).hexdigest() == read(proof)["checkpoint_file_digest"]


def fenced(control, generation):
    row = strategy(control)
    assert row["stopped"] and not row["active"] and not row["worker_ready"] and not row.get("resume_verified")
    current = control()
    assert current["stopped"] and current["gateway_stopped"]
    assert current["auth_generation"] == current["gateway_auth_generation"] == generation
    assert current["send_control"] == "AWAITING_SEND_GRANT" and current["gateway_sent"] == 0
    assert current["fills"] == 1 and not current["open_orders"]
    assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="1")]
    return row


def interrupt_resume(lane, db, control, saved, until, args, reply, cut, owner):
    """Interrupt only the isolated candidate whose checkpoint the verifier has read."""
    import _winapi

    held = marker(lane, "verified-held")
    pause = saved["pause"]
    assert held["strategy"] == pause["strategy_id"] and held["input_cursor"] == pause["input_cursor"]
    candidate = saved["path"].parent / "resume-3" / "private-state.json"
    assert hashlib.sha256(candidate.read_bytes()).hexdigest() == held["file_digest"]
    assert read(candidate)["accepted_cursor"] == pause["accepted_cursor"]
    generation = args[1]["expected_auth_generation"]
    row = fenced(control, generation)
    assert row["resume_attempt"]["request"] == args[1]
    assert row["worker_pid"] and row["scoped_stop_command_id"] == pause["stop_command_id"]
    approvals = lane / "approvals.json"
    doc = read(approvals)
    fresh, = [a for a in doc["approvals"] if a["approval_ref"] == args[args.index("--approval") + 1]]
    expiry = fresh["expires_at_ns"]
    held_at = (lane / "verified-held.json").stat().st_mtime_ns
    assert held_at < expiry == row["resume_attempt"]["expires_at_ns"], (
        held_at, expiry, row["resume_attempt"]["expires_at_ns"])
    assert not (lane / "fixture-release").exists() and not (lane / "verification-result.json").exists()
    worker = _winapi.OpenProcess(0x100000, False, row["worker_pid"])  # SYNCHRONIZE only
    try:
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT and owner.poll() is None
        if cut == "owner":
            owner.kill()
            assert owner.wait(timeout=5) != 0
            assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
            assert not (lane / "verification-result.json").exists()
            unchanged(lane, db, saved, 3)
            print("PASS owner lost before handoff and candidate exited", owner.pid, row["worker_pid"], flush=True)
            return
        if cut == "revoke":
            ack = control("stop", None, "--strategy", pause["strategy_id"], "--command-id", "resume-stop",
                          "--reason", "EXPLICIT_PAPER_PAUSE")
            assert ack["status"] == "STOPPED" and ack["durable_ack"] and ack["strategy_stopped"], ack["status"]
            assert fenced(control, generation)["scoped_stop_command_id"] == "resume-stop"
        elif cut == "approval":
            doc["approvals"].remove(fresh)
            save(approvals, doc)
            assert read(approvals) == doc
        elif cut == "expiry":
            until(lambda: time.time_ns() >= expiry, "fresh resume approval expiry during readback")
            assert time.time_ns() < pause["original_expires_at_ns"] and read(approvals) == doc
        else:
            raise AssertionError(cut)
        if cut != "revoke":
            assert fenced(control, generation)["worker_pid"] == row["worker_pid"]
        (lane / "fixture-release").touch()
        if cut != "revoke":
            result = marker(lane, "verification-result")
            assert result["owner_session"] == held["owner_session"]
            assert result["reply"]["checkpoint_generation"] == held["checkpoint_generation"]
        assert _winapi.WaitForSingleObject(worker, 13000) == _winapi.WAIT_OBJECT_0, ("candidate survived", cut)
    finally:
        _winapi.CloseHandle(worker)
    until(lambda: fenced(control, generation)["worker_pid"] is None, "candidate reaped without activation")
    assert control(*args) == reply
    previous = control()["last_cut_sequence"]
    until(lambda: control()["last_cut_sequence"] > previous, "fresh input after blocked resume")
    stopped = fenced(control, generation)
    assert stopped["worker_pid"] is None and stopped["stage"] != "PAUSED"
    assert stopped["scoped_stop_command_id"] == ("resume-stop" if cut == "revoke" else pause["stop_command_id"])
    unchanged(lane, db, saved, 3)
    if cut != "revoke":
        log = lane / "service-status.management.log"

        def blocked():
            entries = [json.loads(line) for line in log.read_bytes().splitlines() if line.endswith(b"}")]
            return next((e["reason"] for e in entries if e.get("type") == "PAUSED_RESUME_BLOCKED"), None)

        reason = until(blocked, "resume authority rejected after readback")
        assert ("APPROVAL_UNKNOWN" if cut == "approval" else "RESUME_SESSION_OR_AUTHORITY_CHANGED") in reason, reason
    print("PASS blocked resume", cut, "candidate exited, no new decision or send", flush=True)


def check_owner_restart(lane, db, control, saved, status, until, args, reply):
    """A stored launch receipt cannot recreate its dead owner's candidate."""
    assert status["restore_epoch"] == 4 and status["economic_restore_complete"]
    assert status["writer_instance_id"] != args[1]["writer_instance_id"]
    generation = status["auth_generation"]
    assert fenced(control, generation)["worker_pid"] is None
    assert control(*args) == reply
    previous = control()["last_cut_sequence"]
    until(lambda: control()["last_cut_sequence"] > previous, "fresh input after stale resume replay")
    assert fenced(control, generation)["worker_pid"] is None
    unchanged(lane, db, saved, 4)
    print("PASS stale launch replay after owner loss, epoch 4, no Worker, decision or send", flush=True)


def add_resume_approvals(doc, original, req, ref, expiry, *, gateway, mismatch=False):
    """Use the same PAPER approval format on both sides of a Service interruption."""
    grant = dict(original["deadline_authorization"], authorization_ref=ref,
                 auth_generation=req["target_auth_generation"])
    approval = dict(original, approval_ref=ref, approved_by="disposable-paper-owner",
                    scope="resume", action="resume_paused_strategy", digest=cli["_desk_digest"](req),
                    expires_at_ns=expiry, deadline_authorization=grant)
    doc["approvals"].append(approval)
    if gateway:
        second = dict(approval, approval_ref=req["gateway_approval_ref"], scope="gateway",
                      action="resume_shared_paper_strategy")
        if mismatch:
            second["digest"] = "f" * 64
        doc["approvals"].append(second)


def resume_requests(lane, saved, status, *, cut=None, prior_mismatch=False):
    pause = saved["pause"]
    epoch = status["restore_epoch"]
    generation = status["auth_generation"]
    target = generation + 1
    writer = status["writer_instance_id"]
    stream = pause["book"]["stream_id"]
    report = read(lane / "service-status.recovery.json")
    assert epoch == report["current_epoch"] == 3 and writer == report["writer_instance_id"]
    assert report["account_authority"] == "EXTERNAL" and report["account_witness_digest"]
    assert writer != saved["writer"] and status["send_control"] == "AWAITING_SEND_GRANT"
    approvals = lane / "approvals.json"
    doc = read(approvals)
    originals = [a for a in doc["approvals"] if a["action"] == "submit_strategy_plan"]
    batch = pause["schema"] == "myrmeon-paper-pause/4"
    inflight = batch or pause["schema"] == "myrmeon-paper-pause/3"
    shared = inflight or pause["schema"] == "myrmeon-paper-pause/2"
    if prior_mismatch:
        assert inflight and "paper_settlement_witness" not in report
    elif inflight:
        settlement = report["paper_settlement_witness"]
        version = 3 if saved.get("partial") else (2 if batch else 1)
        if saved.get("fee_confirmation"):
            assert saved["partial"] and batch
            version = 4
        if saved.get("interleaved"):
            assert version == 4 and not saved.get("split") and saved["settled_epoch"] == 1
            version = 6 if saved.get("first_fee") else 5
            if version == 6:
                keys = ("ledger_digest", "pending_ledger_digest", "settled_ledger_digest")
                assert len({settlement[k] for k in keys}) == 3
                assert all(len(bytes.fromhex(settlement[k])) == 32 for k in keys)
            sibling = pause["pending_order"]["sibling_order"]
            assert sibling["strategy"] == "second-paper"
            link = settlement["sibling_execution"]
            assert set(link) == {"order_ref", "fill_event", "terminal_event"}
            assert link["order_ref"] == sibling["order_ref"]
            assert len({item["order_ref"] for item in settlement["executions"]} | {link["order_ref"]}) == 3
            ids = [event for item in settlement["executions"]
                   for event in [*item["fill_events"], item["terminal_event"]]]
            ids.extend([link["fill_event"], link["terminal_event"], settlement["fee_event"]])
            assert len(ids) == len(set(ids)) == 8 and all(len(bytes.fromhex(i)) == 32 for i in ids)
        else:
            assert "sibling_execution" not in settlement and "sibling_order" not in settlement["pending_order"]
        assert settlement["schema"] == f"myrmeon-paper-settlement/{version}"
        for key in ("durable_prefix", "durable_digest", "economic_revision", "ledger_digest", "pending_order"):
            assert settlement[key] == pause[key], key
        assert settlement["settled_ledger_digest"] != pause["ledger_digest"]
    assert len(originals) == (2 if shared else 1)
    original, = [a for a in originals if cli["_desk_digest"](a) == pause["original_approval_digest"]]
    assert original["mode"] == "PAPER" and original["expires_at_ns"] == pause["original_expires_at_ns"]
    assert cli["_desk_digest"](original["deadline_authorization"]) == pause["original_grant_digest"]

    def request(command, *, gateway=True, mismatch=False, omit_settlement=False, **changes):
        req = dict(schema="myrmeon-paper-resume/1", control_protocol="myrmeon-strategy-control/1",
                   lifecycle_command_id=command, expected_auth_generation=generation,
                   target_auth_generation=target, service_epoch=epoch, writer_instance_id=writer,
                   stream_id=stream, account_witness_digest=report["account_witness_digest"],
                   pause_seal=pause["seal"], strategy_id=pause["strategy_id"], install_id=pause["install_id"],
                   manifest_digest=pause["manifest_digest"], program_digest=pause["program_digest"],
                   validation_digest=pause["validation_digest"])
        if shared:
            req.update(schema="myrmeon-paper-resume/2", gateway_approval_ref="gateway-" + command)
        if inflight:
            req.update(schema="myrmeon-paper-resume/4" if batch else "myrmeon-paper-resume/3")
            if not omit_settlement:
                req.update(settlement_digest="0" * 64 if prior_mismatch else cli["_desk_digest"](settlement))
        req.update(changes)
        ref = "fixture-" + command
        # Keep the expiry cut inside the verifier's five-second retry interval.
        seconds = {"expiry": 3, "first-expiry": 8}.get(cut, 90) if command == "resume-current" else 90
        expiry = min(pause["original_expires_at_ns"], time.time_ns() + seconds * 1_000_000_000)
        add_resume_approvals(doc, original, req, ref, expiry, gateway=shared and gateway, mismatch=mismatch)
        save(approvals, doc)
        return ("resume-paused-strategy", req, "--strategy", req["strategy_id"], "--command-id", command,
                "--approval", ref, "--expected-generation", str(generation))

    return request, doc


def two_pending(lane, feed, active, held, first, second_frame, until):
    """Join both real Worker frames to distinct input cuts before revocation."""
    from paper_resume_trade import check_signal

    second = marker(lane, "second-queued")
    assert first["owner_session"] == second["owner_session"] == held["owner_session"] == active["worker_session"]
    expected = {}
    for offset, (event, frame) in enumerate(((first, feed.sale), (second, second_frame)), 1):
        proposal = event["proposal"]
        key = proposal["decision_key"]
        assert proposal["strategy_instance"] == key["strategy_id"] == active["strategy_id"]
        assert proposal["auth_generation"] == active["generation"]
        revision = active["resume_verified"]["account"]["economic_revision"]
        assert proposal["predecessor_revision"] == key["predecessor_revision"] == revision
        assert key["trigger_digest"] == cli["_desk_digest"](proposal["trigger_key"])
        check_signal(lane, proposal, frame, feed.before + offset, 3, until)
        identity = cli["_desk_digest"](key)
        digest = proposal["payload_digest"]
        if offset == 1:
            assert (identity, digest) == (held["decision_key"], held["payload_digest"])
        assert identity not in expected and digest not in expected.values()
        expected[identity] = digest
    return expected, second


def approved_pair(lane, db, control, saved, until, active, feed, first, queued, doc, refs, args, reply,
                  *, hold_rejection=False):
    """Admit a real SELL while another SELL still assumes the original position."""
    from paper_resume_trade import check_checkpoint, check_execution, check_history, check_signal, trade_events

    verified = active["resume_verified"]
    stream = saved["pause"]["book"]["stream_id"]
    generation = active["generation"]
    strategy_id = active["strategy_id"]
    pair = [a for a in doc["approvals"] if a["approval_ref"] in refs]
    assert len(pair) == len(refs) == 2 and {a["approval_ref"] for a in pair} == refs

    def intact():
        assert read(lane / "approvals.json") == doc
        assert all(a["expires_at_ns"] > time.time_ns() for a in pair)

    def events():
        return trade_events(db, stream, include_acks=True)

    def decisions(count):
        if (lane / "queued-refused.json").is_file():
            raise AssertionError(("unexpected Service refusal", marker(lane, "queued-refused")))
        rows = [r for r in events() if r[0] == 3 and r[3].startswith("DECISION_")]
        assert len(rows) <= count, rows
        if len(rows) == count and all(r[1] <= r[-1] for r in rows):
            return rows

    for event in (first, queued):
        proposal = event["proposal"]
        assert proposal["actions"] == [dict(kind="PLACE_IOC", venue="binance-spot", product="SPOT",
                                            instrument="BTCUSDT", side="SELL", qty="1", price="100.5")]
        assert proposal["position_guard"] == dict(instrument="BTCUSDT", projected="1")
    # The order window and coalesced publication timer are both two seconds.
    # The two observed proposals prove overlap without delaying a live IOC.
    intact()
    assert first_decision(db, stream, 3) is None
    (lane / "fixture-release").touch()
    sale, stale = until(lambda: decisions(2), "first accepted SELL and stale queued SELL")
    intact()
    assert not (lane / "queued-refused.json").exists()
    for row, event in ((sale, first), (stale, queued)):
        payload = row[5]
        assert row[2] == generation and row[6] == strategy_id
        assert payload["original_proposal"] == event["proposal"]
        assert payload["decision_key"] == payload["receipt"]["decision_key"] == cli["_desk_digest"](
            event["proposal"]["decision_key"])
        assert payload["payload_digest"] == event["proposal"]["payload_digest"]
    assert sale[3] == "DECISION_ACCEPTED" and sale[1] == verified["prefix"] + 1
    receipt = sale[5]["receipt"]
    assert receipt["accepted_cursor"] == sale[1] + 1 and len(receipt["order_refs"]) == 1
    assert receipt["economic_revision"] == verified["account"]["economic_revision"] + 1
    assert stale[3] == "DECISION_REJECTED" and stale[1] > receipt["accepted_cursor"]
    rejected = stale[5]["receipt"]
    assert stale[5]["code"] == "TARGET_POSITION_CHANGED"
    assert rejected["disposition"] == dict(disposition="REJECTED", code="TARGET_POSITION_CHANGED")
    assert rejected["order_refs"] == [] and rejected["accepted_cursor"] == stale[1] - 1
    assert rejected["economic_revision"] >= receipt["economic_revision"]
    until(lambda: control()["fills"] == 4, "one resumed SALE filled")
    assert control(*args) == reply and strategy(control)["worker_session"] == active["worker_session"]

    if hold_rejection:
        held = marker(lane, "receipt-held")
        assert held["owner_session"] == active["worker_session"] and held["receipt"] == rejected
        assert held["worker_input_cursor"] == verified["input_cursor"] + 4
        path = saved["path"].parent / "resume-3" / "private-state.json"

        def published():
            state = json.loads(path.read_bytes())
            if state["resume"]["input_cursor"] == held["worker_input_cursor"] - 1:
                return state

        state = until(published, "Worker consumed the sale receipt while the rejection remained in its writer")
        assert state["checkpoint_digest"] == cli["_desk_digest"](
            {k: v for k, v in state.items() if k != "checkpoint_digest"})
        assert state["checkpoint_generation"] > verified["checkpoint_generation"]
        resume = state["resume"]
        assert resume["service_epoch"] == 3 and resume["owner_session"] == held["owner_session"]
        assert not resume["clean_close"] and resume["last_decision_key"] == receipt["decision_key"]
        assert resume["accepted_cursor"] == state["accepted_cursor"] == receipt["accepted_cursor"]
        assert resume["pending_decisions"] == {rejected["decision_key"]: stale[5]["payload_digest"]}
        assert resume["receipt_digest"] == cli["_desk_digest"](dict(
            schema="myrmeon-worker-receipt-identity/1", last_decision_key=receipt["decision_key"],
            accepted_cursor=receipt["accepted_cursor"], receipts=[]))
        assert resume["pending_digest"] == cli["_desk_digest"](dict(
            schema="myrmeon-worker-pending-identity/1", pending_decisions=resume["pending_decisions"]))

        def durable_sale():
            rows = events()
            terminals = [r for r in rows if r[0] == 3 and r[3] == "ORDER_TERMINAL"]
            if terminals and all(r[1] <= r[-1] for r in rows):
                return rows

        rows = until(durable_sale, "durable sale terminal and rejection before Service loss")
        refusal, = [r for r in rows if r[3] == "DECISION_REJECTED"]
        assert refusal[:-1] == stale[:-1]
        check_execution(lane, [r for r in rows if r[3] != "DECISION_REJECTED"], saved, sale[5], generation)
        intact()
        print("PASS undelivered rejection", held["worker_input_cursor"], "settled sale and rejection",
              receipt["decision_key"], rejected["decision_key"], flush=True)
        return

    # The two-frame capture is complete. A third ordinary cut must observe flat inventory.
    (lane / "fixture-two-inputs").unlink()
    followup = feed.update(3, "52")
    _, _, idle = until(lambda: decisions(3), "fresh decision after the stale SELL refusal")
    assert idle[3] == "DECISION_ACCEPTED" and idle[2] == generation and idle[6] == strategy_id
    assert idle[5]["next_client_ordinal"] == sale[5]["next_client_ordinal"]
    later = idle[5]["original_proposal"]
    check_signal(lane, later, followup, feed.before + 3, 4, until)
    economic_decision(idle[5], strategy_id, generation, later["predecessor_revision"], idle[1])
    status = control()
    assert status["gateway_sent"] == 1 and status["fills"] == 4 and not status["open_orders"]
    assert status["auth_generation"] == status["gateway_auth_generation"] == generation
    assert status["send_control"] == "SCOPED_RESTART_AUTHORIZED"
    assert status["responsibilities"]["positions"] == [dict(asset="BTC", quantity="1")]
    assert not status["responsibilities"]["reserved"] and not status["responsibilities"]["settlement_pending"]
    intact()
    stop_resumed(control, saved, active, until)
    rows = events()
    rejection, = [r for r in rows if r[3] == "DECISION_REJECTED"]
    assert rejection[:-1] == stale[:-1] and rejection[1] <= rejection[-1]
    check_execution(lane, [r for r in rows if r != rejection], saved, sale[5], generation)
    path = saved["path"].parent / "resume-3" / "private-state.json"
    assert hashlib.sha256(path.read_bytes()).hexdigest() == read(path.with_name(saved["path"].name))["checkpoint_file_digest"]
    state = read(path)
    check_checkpoint(state, active, idle[5])
    account = state["account"]
    assert state["resume"]["clean_close"] and account["cash_free"] == "299.5"
    assert all(account[k] == "0" for k in ("base_free", "position", "projected_position"))
    assert account["economic_revision"] == later["predecessor_revision"] > receipt["economic_revision"]
    check_history(lane, active, state)
    print("PASS intact approvals, first SELL accepted, second TARGET_POSITION_CHANGED, then flat NO_ORDER",
          sale[1], stale[1], idle[1], flush=True)


def published_first(candidate, anchor, active, held, until, expected):
    """Wait for the actual Worker commit while the Service cannot send a receipt."""
    verified = active["resume_verified"]

    def advanced():
        state = json.loads(candidate.read_bytes())
        if (state["checkpoint_generation"] > verified["checkpoint_generation"]
                and state["resume"]["input_cursor"] >= verified["input_cursor"] + len(expected)):
            return state

    state = until(advanced, "Worker published its pending first decision")
    assert state["checkpoint_digest"] == cli["_desk_digest"](
        {k: v for k, v in state.items() if k != "checkpoint_digest"})
    assert hashlib.sha256(bytes.fromhex(state["state_bytes"])).hexdigest() == state["state_digest"]
    resume = state["resume"]
    assert resume["owner_session"] == held["owner_session"] and resume["service_epoch"] == 3
    assert resume["input_cursor"] == verified["input_cursor"] + len(expected) and not resume["clean_close"]
    assert resume["accepted_cursor"] == state["accepted_cursor"] == verified["accepted_cursor"]
    assert resume["pending_decisions"] == expected
    assert resume["pending_digest"] == cli["_desk_digest"](dict(
        schema="myrmeon-worker-pending-identity/1", pending_decisions=resume["pending_decisions"]))
    assert all(resume[k] == anchor["resume"][k] for k in (
        "scope", "auth_generation", "program_digest", "last_decision_key", "receipt_digest"))
    print("PASS real pending publication", verified["checkpoint_generation"], state["checkpoint_generation"],
          expected, flush=True)
    return state


def without_first_terminal(published, anchor, verified, events):
    """Omit one order terminal from callback memory while preserving both fill records."""
    from paper_pause_witness import _canonical

    assert published["paused_observer"] == anchor["paused_observer"]
    assert cli["_desk_digest"](published["paused_observer"]) == verified["observer_digest"]
    raw = bytes.fromhex(published["state_bytes"])
    engine = json.loads(raw)
    assert _canonical(engine) == raw and hashlib.sha256(raw).hexdigest() == published["state_digest"]
    memory = engine["callback_memory"]
    assert memory == json.loads(bytes.fromhex(anchor["state_bytes"]))["callback_memory"]
    assert cli["_desk_digest"](memory) == verified["callback_memory_digest"]
    assert [event["type"] for event in events] == ["FILL_APPLIED", "ORDER_TERMINAL"] * 2
    expected = []
    for event in events:
        record = f"{event['type']}:{event['stream_epoch']}:{event['sequence']}"
        if event["type"] == "FILL_APPLIED":
            record += ":" + event["fill_ref"]
        expected.append(record)
    records = memory["state"].split(",")
    assert records == expected and len(records) == 4
    dropped = records.pop(1)
    assert len(records) == 3 and records == [expected[0], expected[2], expected[3]]
    assert [r for r in records if r.startswith("FILL_APPLIED:")] == [expected[0], expected[2]]
    changed = dict(memory, state=",".join(records))
    assert cli["_desk_digest"](changed) != verified["callback_memory_digest"]
    data = _canonical(dict(engine, callback_memory=changed))
    print("PASS omitted only", dropped, "from pending callback, both original fills intact", flush=True)
    return dict(published, state_bytes=data.hex(), state_digest=hashlib.sha256(data).hexdigest())


def resume(lane, db, control, saved, status, until, *, cut=None, owner=None, feed=None, hold_rejection=False,
           after_no_order=None, overlap_admission=False):
    assert not overlap_admission or (feed and not cut and not after_no_order and saved["overlap_digest"])
    if after_no_order:
        assert not cut and feed and saved["buys"] == 3
        assert saved["split"] or "observer" in saved or saved.get("builtin_snapshot")
    assert not hold_rejection or (cut == "first-two-inputs-approved" and feed)
    request, doc = resume_requests(lane, saved, status, cut="first-expiry" if after_no_order == "idle-expiry" else cut)
    pause = saved["pause"]
    epoch = status["restore_epoch"]
    generation = status["auth_generation"]
    target = generation + 1
    stream = pause["book"]["stream_id"]
    approvals = lane / "approvals.json"
    for command, mismatch in (
            ("resume-old-writer", dict(writer_instance_id=saved["writer"])),
            ("resume-other-pause", dict(pause_seal="0" * 64)),
            ("resume-other-target", dict(target_auth_generation=target + 1))):
        denied = control(*request(command, **mismatch))
        assert denied["status"] == "REJECTED", (command, denied["status"], denied.get("reason"))
        row = strategy(control)
        assert row["stage"] == "PAUSED" and row["stopped"] and not row["active"] and row["worker_pid"] is None
        assert row["pause"] == pause
        current = control()
        assert current["auth_generation"] == generation and current["send_control"] == "AWAITING_SEND_GRANT"
        assert current["gateway_sent"] == 0
    assert first_decision(db, stream, epoch) is None
    if feed and ("fill_policy" in saved or saved.get("builtin_snapshot")):
        feed.refresh_paused(control, until, saved["buy_fills"])
        assert first_decision(db, stream, epoch) is None
    elif feed:
        feed.baseline(control, until)
    elif not cut:
        # Restarted Readers replay the fixture. SimVenue suppresses market
        # publications through its prior cursor, so wait past the old book.
        previous = market_images(lane)[-1]["seq"]
        until(lambda: control()["last_cut_sequence"] > previous, "Reader beyond prior SimVenue market prefix")
    args = request("resume-current")
    reply = control(*args)
    assert reply["status"] == "RESUME_LAUNCHED", (reply["status"], reply.get("reason"))
    if "audit_use" in saved:
        saved["audit_use"](args, reply)
    def verified_activation():
        def activated():
            row = strategy(control)
            if row["active"] and row["stage"] == "ACTIVE":
                return row
            if row["worker_pid"] is None:
                raise AssertionError(("resume Worker unavailable", row["stage"], row.get("resume_reason"), row.get("resume_attempt"), row.get("stopped")))

        active = until(activated, "scoped PAPER resume activation")
        assert active["worker_ready"] and active["worker_pid"] and not active["stopped"]
        assert active["install_id"] == pause["install_id"] and active["generation"] == target
        verified = active["resume_verified"]
        if pause["schema"] in ("myrmeon-paper-pause/3", "myrmeon-paper-pause/4"):
            assert verified["settlement_digest"] == args[1]["settlement_digest"]
        assert verified["worker_session"] == active["worker_session"] and active["worker_session"]
        assert len(bytes.fromhex(verified["file_digest"])) == 32
        for field in ("input_cursor", "accepted_cursor"):
            assert verified[field] == pause[field], field
        account = verified["account"]
        count = saved.get("buys", 1)
        from paper_fee_confirmation import purchases
        cash = purchases(saved.get("fee_confirmation")).target if count in (2, 3) else "399"
        for field, expected in dict(cash_free=cash, base_free="1", position="1", projected_position="1").items():
            assert account[field] == expected, (field, account[field])
        assert type(account["economic_revision"]) is int
        return active, account, count

    approved = cut == "first-two-inputs-approved"
    paired = approved or cut == "first-two-inputs"
    observer_publication = cut in ("first-candidate-observer", "first-candidate-callback")
    publication = paired or observer_publication or cut in ("first-published-gateway", "first-candidate-pending",
                                                           "first-candidate-extra", "first-candidate-receipt")
    if cut in FIRST_CUTS or cut == "first-callback-state" or publication:
        if feed:
            assert pause["schema"] == "myrmeon-paper-pause/4" and args[1]["gateway_approval_ref"]
            active, _, _ = verified_activation()
            if publication:
                candidate = saved["path"].parent / "resume-3" / "private-state.json"
                before = candidate.read_bytes()
                verified = active["resume_verified"]
                assert hashlib.sha256(before).hexdigest() == verified["file_digest"]
                anchor = json.loads(before)
                assert anchor["checkpoint_generation"] == verified["checkpoint_generation"]
                assert anchor["resume"]["pending_decisions"] == {}
                if observer_publication:
                    from paper_pause_overlap import check_verified
                    check_verified(lane, saved, active, candidate=anchor)
            assert first_decision(db, stream, epoch) is None
            feed.sell_signal()
            if paired:
                # Hold the first proposal on its own socket, not the Service owner.
                first = marker(lane, "first-ingress")
                assert first["owner_session"] == active["worker_session"]
                second_frame = feed.update(2, "51")
                if hold_rejection:
                    feed.followup = second_frame
                until(lambda: market_images(lane)[-1]["seq"] == feed.before + 2,
                      "second Reader cut reached SimVenue before first admission")
                assert first_decision(db, stream, epoch) is None
                (lane / "fixture-release-ingress").touch()
        # The owner thread is held inside the admission guard. Use only the
        # fixture files and the independent database connection until release.
        held = marker(lane, "first-held")
        assert held["generation"] == target and held["strategy"] == pause["strategy_id"]
        assert held["owner_session"] > 0 and held["sequence"] > 0
        if feed:
            assert held["sequence"] == feed.before + 1 and held["owner_session"] == active["worker_session"]
        assert first_decision(db, stream, epoch) is None
        log = lane / "service-status.management.log"
        prior = log.read_bytes() if log.exists() else b""
        worker = args[args.index("--approval") + 1]
        gateway = args[1].get("gateway_approval_ref")
        if publication:
            assert feed and gateway and read(approvals) == doc
            expected = {held["decision_key"]: held["payload_digest"]}
            if paired:
                expected, queued = two_pending(lane, feed, active, held, first, second_frame, until)
            if approved:
                # Release on the two actual proposals within the live IOC
                # window. The revoked case waits for coalesced publication.
                approved_pair(lane, db, control, saved, until, active, feed, first, queued,
                              doc, {worker, gateway}, args, reply, hold_rejection=hold_rejection)
                return args, reply
            published = published_first(candidate, anchor, active, held, until, expected)
            assert first_decision(db, stream, epoch) is None
        if publication and not paired and cut != "first-published-gateway":
            # Keep the real generation and cursors. Re-seal a single change.
            pending = published["resume"]["pending_decisions"]
            digest = held["payload_digest"]
            reason = "SHARED_PAPER_CANDIDATE_CHECKPOINT_MISMATCH"
            if cut == "first-candidate-extra":
                pending[hashlib.sha256(b"extra").hexdigest()] = digest
                assert len(pending) == 2
            elif cut == "first-candidate-callback":
                assert saved["fill_policy"]["threshold"] == 2
                intact = candidate.read_bytes()
                assert json.loads(intact) == published
                published = without_first_terminal(published, anchor, verified, saved["observed_events"])
            elif cut == "first-candidate-observer":
                observer = published["paused_observer"]
                assert observer == anchor["paused_observer"] and cli["_desk_digest"](observer) == verified["observer_digest"]
                assert observer["observation"]["fills"] == 2
                observer["observation"]["fills"] = 1
                assert cli["_desk_digest"](observer) != verified["observer_digest"]
            elif cut == "first-candidate-receipt":
                replacement = hashlib.sha256(b"wrong-receipt").hexdigest()
                assert published["resume"]["last_decision_key"] != replacement
                published["resume"]["last_decision_key"] = replacement
            else:
                pending[held["decision_key"]] = ("0" if digest[0] != "0" else "1") + digest[1:]
                reason = "SHARED_PAPER_PENDING_PROPOSAL_MISMATCH"
            published["resume"]["pending_digest"] = cli["_desk_digest"](dict(
                schema="myrmeon-worker-pending-identity/1", pending_decisions=pending))
            del published["checkpoint_digest"]
            published["checkpoint_digest"] = cli["_desk_digest"](published)
            if observer_publication:
                from paper_pause_overlap import _publish
                from paper_pause_witness import _canonical
                assert not (lane / "fixture-release").exists()
                if cut == "first-candidate-callback":
                    original = json.loads(intact)
                    assert candidate.read_bytes() == intact
                    assert original.keys() == published.keys()
                    assert {k for k in original if original[k] != published[k]} == {
                        "checkpoint_digest", "state_bytes", "state_digest"}
                _publish(candidate, _canonical(published))
            else:
                save(candidate, published)
            assert read(candidate) == published and read(approvals) == doc
        elif cut == "first-expiry":
            pair = [row for row in doc["approvals"] if row["approval_ref"] in (worker, gateway)]
            assert gateway and len(pair) == 2 and {a["approval_ref"] for a in pair} == {worker, gateway}
            expiry, = {a["expires_at_ns"] for a in pair}
            before = time.time_ns()
            assert before < expiry < pause["original_expires_at_ns"], (before, expiry)
            assert read(approvals) == doc
            until(lambda: time.time_ns() >= expiry, "both approvals expire at first admission")
            assert read(approvals) == doc and first_decision(db, stream, epoch) is None
            print("PASS unchanged approvals across expiry", before, expiry, time.time_ns(), flush=True)
            # Manager.approved_from groups expiry with other invalid approvals.
            # The unchanged pair and clock interval above isolate this cause.
            reason = "APPROVAL_REJECTED"
        elif cut == "first-typed":
            diff = marker(lane, "trigger-changed")
            typed = hashlib.sha256(b"myrmeon-typed-source-schedule/1").hexdigest()
            assert len(diff["cut"]) == 64 and diff["original"]["schedule_digest"] != typed
            assert diff["changed"] == dict(diff["original"], schedule_digest=typed)
            assert gateway and read(approvals) == doc
            reason = "RESUME_FIRST_TRIGGER_CHANGED"
        elif cut == "first-account":
            diff = marker(lane, "account-changed")
            assert diff["original"]["cash_free"] == "199" and diff["original"]["base_free"] == "1"
            assert diff["sent"] == dict(diff["original"], cash_free="198")
            assert diff["sent"]["auth_generation"] == target and gateway and read(approvals) == doc
            reason = "RESUME_FIRST_DECISION_AUTHORITY_CHANGED"
        elif cut in ("first-worker-change", "first-gateway-change"):
            # A different, otherwise valid reviewer must not inherit a
            # consumed approval even with the original reference and request.
            assert gateway and read(approvals) == doc
            selected = worker if cut == "first-worker-change" else gateway
            pair = [a for a in doc["approvals"] if a["approval_ref"] in (worker, gateway)]
            assert len(pair) == 2 and {a["approval_ref"] for a in pair} == {worker, gateway}
            assert all(a["approved_by"] == "disposable-paper-owner" and
                       a["expires_at_ns"] > time.time_ns() for a in pair)
            previous_digests = {a["approval_ref"]: cli["_desk_digest"](a) for a in pair}
            changed, = [a for a in pair if a["approval_ref"] == selected]
            changed["approved_by"] = "replacement-paper-reviewer"
            save(approvals, doc)
            updated = read(approvals)
            assert updated == doc
            differences = {a["approval_ref"] for a in updated["approvals"]
                           if a["approval_ref"] in previous_digests
                           and cli["_desk_digest"](a) != previous_digests[a["approval_ref"]]}
            assert differences == {selected}, differences
            reason = "RESUME_SESSION_OR_AUTHORITY_CHANGED"
        elif cut == "first-callback-state":
            # Model a late, incompatible publisher on the sealed source only.
            # Recompute both internal digests but leave the STOP proof intact.
            assert feed and gateway and read(approvals) == doc
            source = saved["path"].with_name("private-state.json")
            original = saved["state_bytes"]
            assert source.read_bytes() == original and saved["path"].read_bytes() == saved["proof_bytes"]
            checkpoint = json.loads(original)
            snapshot = json.loads(bytes.fromhex(checkpoint["state_bytes"]))
            assert "callback_memory" not in snapshot
            snapshot["callback_memory"] = dict(schema="external/1", state="", epoch=0, sequence=0,
                                               program=pause["program_digest"])
            raw = json.dumps(snapshot, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()
            checkpoint.update(state_bytes=raw.hex(), state_digest=hashlib.sha256(raw).hexdigest())
            del checkpoint["checkpoint_digest"]
            checkpoint["checkpoint_digest"] = cli["_desk_digest"](checkpoint)
            reason = "SHARED_PAPER_SOURCE_CHECKPOINT_MISMATCH"
        elif cut == "first-sibling":
            # Change only the stopped sibling's checkpoint after handoff.
            # Keep its proof, both approvals and the candidate intact.
            sibling = saved["sibling_state"]
            original = saved["sibling_files"][sibling]
            assert original and sibling.read_bytes() == original
            assert gateway and read(approvals) == doc
            sibling.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
            reason = "SHARED_PAPER_SIBLING_CHECKPOINT_MISMATCH"
        else:
            withdraw = worker if cut == "first-worker" else gateway or worker
            fresh, = [a for a in doc["approvals"] if a["approval_ref"] == withdraw]
            if paired:
                assert withdraw == gateway and gateway != worker and fresh["expires_at_ns"] > time.time_ns()
                assert read(candidate) == published and read(approvals) == doc
            doc["approvals"].remove(fresh)
            if gateway:
                retained = worker if withdraw == gateway else gateway
                assert any(a["approval_ref"] == retained for a in doc["approvals"])
            save(approvals, doc)
            assert read(approvals) == doc
            reason = "APPROVAL_UNKNOWN"
        try:
            if cut == "first-callback-state":
                save(source, checkpoint)
                assert read(source) == checkpoint and first_decision(db, stream, epoch) is None
            (lane / "fixture-release").touch()
            until(lambda: strategy(control)["stage"] == "STOPPED", "first admission refused")
            if paired:
                refused = marker(lane, "queued-refused")
                assert refused == dict(queued, code="STRATEGY_NOT_ACTIVE"), refused
                print("PASS queued second proposal refused after first admission stopped the Worker", flush=True)
            if cut == "first-callback-state":
                assert read(source) == checkpoint and read(approvals) == doc
        finally:
            if cut == "first-sibling":
                sibling.write_bytes(original)
            elif cut == "first-callback-state":
                source.write_bytes(original)
        row = strategy(control)
        assert row["stopped"] and not row["active"] and not row["worker_ready"] and row["worker_pid"] is None
        assert row["resume_verified"]["worker_session"] == held["owner_session"]
        assert control(*args) == reply
        previous = control()["last_cut_sequence"]
        if paired:
            assert previous == feed.before + 2
            feed.update(3, "52")
        elif feed:
            feed.confirm_flat()
        until(lambda: control()["last_cut_sequence"] > previous, "input after first decision was blocked")
        assert control()["gateway_sent"] == 0 and control()["fills"] == saved.get("buys", 1)
        assert strategy(control)["worker_pid"] is None
        diagnosis = until(lambda: resume_block(log, prior, pause["strategy_id"]), "first admission diagnosis")
        assert diagnosis["reason"] == "invalid input: " + reason, diagnosis
        if publication:
            assert read(approvals) == doc
            assert all(a["expires_at_ns"] > time.time_ns() for a in doc["approvals"]
                       if a["approval_ref"] in (worker, gateway))
        if cut in ("first-worker-change", "first-gateway-change"):
            assert read(approvals) == doc and all(a["expires_at_ns"] > time.time_ns() for a in pair)
        unchanged(lane, db, saved, epoch)
        print("PASS", cut, diagnosis, "after handoff, no new decision or send", flush=True)
        return args, reply
    assert control(*args) == reply
    if cut == "receipt" and not feed:
        from paper_pause_receipt import lose_receipt
        lose_receipt(lane, db, control, saved, until, args, reply)
        return args, reply
    if cut and cut != "receipt":
        interrupt_resume(lane, db, control, saved, until, args, reply, cut, owner)
        return args, reply

    active, account, count = verified_activation()

    if feed:
        assert first_decision(db, stream, epoch) is None
        if overlap_admission:
            from paper_pause_overlap import reject_admission
            reject_admission(lane, db, control, saved, active, feed, args, reply, doc)
            return args, reply
        if after_no_order:
            from paper_resume_trade import after_idle
            after_idle(lane, db, control, saved, until, active, feed, args, reply, doc, after_no_order)
            return args, reply
        if "fill_policy" in saved or saved.get("builtin_snapshot"):
            from paper_pause_overlap import check_verified
            candidate = (saved["path"].parent / "resume-3" / "private-state.json").read_bytes()
            assert hashlib.sha256(candidate).hexdigest() == active["resume_verified"]["file_digest"]
            check_verified(lane, saved, active, candidate=json.loads(candidate))
        feed.sell_signal()
    sequence, auth, owner, payload, durable = until(
        lambda: first_decision(db, stream, epoch), "first durable decision after resume")
    assert "receipt" in payload, ("first decision rejected", payload.get("reason"), payload.get("code"))
    receipt = payload["receipt"]
    assert owner == pause["strategy_id"] and auth == target, (owner, auth)
    assert receipt["disposition"]["disposition"] == "ACCEPTED"
    assert pause["durable_prefix"] < sequence <= durable
    assert receipt["decision_key"] == payload["decision_key"]
    if feed:
        if saved.get("fill_policy", {}).get("threshold") == 3 and not saved.get("partial"):
            from paper_paused_fills import verify_no_sale
            verify_no_sale(lane, db, control, saved, until, active, sequence, payload, feed, args, reply)
            return args, reply
        from paper_resume_trade import verify_trade
        verify_trade(lane, db, control, saved, until, active, sequence, payload, feed, args, reply,
                     interrupt=cut == "receipt")
        return args, reply
    assert sequence == receipt["accepted_cursor"]
    assert receipt["order_refs"] == [] and payload["orders"] == [] and payload["actions"] == 0
    compare_funded(lane, saved, account, payload, target, sequence, until)
    assert control(*args) == reply
    assert strategy(control)["worker_session"] == active["worker_session"]
    current = control()
    assert current["send_control"] == "SCOPED_RESTART_AUTHORIZED" and current["auth_generation"] == target
    assert current["gateway_sent"] == 0 and current["fills"] == count and not current["open_orders"]
    assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity=str(count))]
    assert not current["responsibilities"]["reserved"]
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    proof = saved["path"]
    assert proof.read_bytes() == saved["proof_bytes"]
    state = proof.with_name("private-state.json")
    assert hashlib.sha256(state.read_bytes()).hexdigest() == read(proof)["checkpoint_file_digest"]
    print("PASS scoped resume, stale writer/seal/target rejected, original state preserved, first empty decision",
          epoch, target, sequence, flush=True)
    if not saved.get("stop_sibling"):
        stop_resumed(control, saved, active, until)
    return args, reply

def stop_resumed(control, saved, active, until, *, writer_closed=False):
    """The current run token must stop the resumed owner without moving the installation anchor."""
    original = saved["pause"]["book"]
    binding = {k: active[k] for k in ("strategy_version", "install_id", "manifest_digest",
                                      "order_timeline", "execution_scope")}
    timeline = binding["order_timeline"]
    assert timeline == dict(original, resume_epoch=3, resume_writer=control()["writer_instance_id"])
    assert not active["clean_completion"] and not active["cross_service_restore_allowed"]
    assert active["final_stop_proof_digest"] is None and active["final_stop_states"] is None

    def stop(cmd, run):
        return control("stop", run, "--command-id", cmd, "--strategy", active["strategy_id"],
                       "--reason", "EXPLICIT_PAPER_PAUSE")

    denied = stop("resume-stale-stop", dict(binding, order_timeline=original))
    assert denied["status"] == "BLOCKED" and denied["reason"] == "RUN_IDENTITY_MISMATCH", denied
    assert strategy(control)["active"] is (not writer_closed)
    cmd = "resume-current-stop"
    ack = stop(cmd, binding)
    assert ack["status"] == "STOPPED" and ack["durable_ack"] and ack["strategy_stopped"], ack

    def complete():
        row = strategy(control)
        if row.get("clean_completion") and row["worker_pid"] is None:
            return row

    stopped = until(complete, "resumed owner final stop and verified file")
    assert stopped["stage"] == "STOPPED" and not stopped["active"] and not stopped["worker_ready"]
    assert stopped["scoped_stop_command_id"] == cmd
    assert stopped["pause"] == saved["pause"] and stopped["final_stop_states"]["command_id"] == cmd
    proof = saved["path"]
    assert proof.read_bytes() == saved["proof_bytes"]
    new = read(proof.parent / "resume-3" / proof.name)
    assert new["states"]["command_id"] == cmd and new["seal"] == stopped["final_stop_proof_digest"]
    assert new["service_epoch"] == 3 and new["owner_session"] == active["worker_session"]
    assert new["auth_generation"] == active["generation"]
    assert new["accepted_cursor"] > saved["pause"]["accepted_cursor"]
    assert new["input_cursor"] > saved["pause"]["input_cursor"]
    print("PASS original binding stale, resumed binding stopped, separate final file and historical anchor", flush=True)
