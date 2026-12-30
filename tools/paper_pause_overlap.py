"""Ordered shared PAPER settlement while a real Journal history cursor is open."""
from contextlib import ExitStack, closing
from hashlib import sha256
import time

from check_managed_paper_pause import PEERS, observe_paused_owner, verify_paused
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_resume import audit_use, scoped, verify_sibling
from check_strategy_paper import cli, read, save
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot
from paper_fee_confirmation import purchases, verify_confirmation
from paper_first_fee import restart_owner
from paper_pause_witness import _canonical, prepare_witness
from paper_resume_probe import resume_block, resume_requests, unchanged
from paper_resume_trade import TradeFeed


def _publish(path, data):
    temporary = path.with_suffix(".tmp")
    temporary.write_bytes(data)
    temporary.replace(path)


def _head(event):
    return dict(sequence=event["sequence"], event_id=event["event_id"])


def _target_rows(saved, events):
    """Validate the complete domain suffix before selecting the callback rows."""
    if not saved.get("interleaved"):
        return events
    pause = saved["pause"]
    target, sibling = pause["strategy_id"], saved["sibling"]["strategy_id"]
    assert target != sibling and saved["partial"] and saved["fee_confirmation"]
    assert [e["sequence"] - pause["durable_prefix"] for e in events] == list(range(1, 8))
    assert [e["strategy_instance"] for e in events] == [target, sibling, sibling] + [target] * 4
    assert [e["type"] for e in events] == ["FILL_APPLIED"] + ["FILL_APPLIED", "ORDER_TERMINAL"] * 3
    assert [events[i]["payload"]["report"]["native_trade_id"] for i in (0, 1, 3, 5)] == [
        "binance-spott2", "binance-spott1", "binance-spott3", "binance-spott4"]
    assert len({events[i]["fill_ref"] for i in (0, 1, 3, 5)}) == 4
    assert len({events[i]["order_ref"] for i in (0, 1, 5)}) == 3
    assert events[0]["order_ref"] == events[3]["order_ref"]
    for i in (1, 3, 5):
        assert events[i]["order_ref"] == events[i+1]["order_ref"]
        assert events[i]["payload"]["report"] == events[i+1]["payload"]["report"]
    return [e for e in events if e["strategy_instance"] == target]


def ordered_delivery(lane, db, control, anchor, saved, split_delivery, check_books):
    pause = saved["pause"]
    seal, prefix = pause["seal"], pause["durable_prefix"]
    after = dict(sequence=prefix, event_id=pause["durable_digest"])
    _publish(lane / "overlap-start.json", _canonical(dict(strategy_id=pause["strategy_id"], pause_seal=seal)))
    assert marker(lane, "overlap-armed") == dict(after, pause_seal=seal)
    first = split_delivery(lane, db, control, anchor, saved)
    selected = _head(first["events"][-1])
    partial = saved.get("partial", False)
    interleaved = saved.get("interleaved", False)
    span = 2 + int(partial) + 2 * int(interleaved)
    assert selected["sequence"] == prefix + span
    assert marker(lane, "overlap-selected") == dict(selected, pause_seal=seal)
    stream = anchor["stream"]
    target = scoped(control, pause["strategy_id"])
    through = prefix + span + 2
    # A server-side cursor keeps the first terminal unread when the second
    # settlement commits. The independent owner must continue to make progress.
    assert db.autocommit
    with closing(db.cursor()) as cursor:
        cursor.execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        try:
            cursor.execute("""
                DECLARE paused_history NO SCROLL CURSOR FOR
                SELECT payload FROM myrmeon_journal.journal_events
                 WHERE stream_id=%s AND epoch=1 AND sequence>%s ORDER BY sequence
            """, (stream, prefix))
            cursor.execute("FETCH 1 FROM paused_history")
            (fill,), = cursor.fetchall()
            assert fill == first["events"][prefix] and fill["type"] == "FILL_APPLIED"
            assert fill["order_ref"] == anchor["orders"][0]
            assert not (lane / "overlap-closed.json").exists()
            (lane / "fixture-release").touch(exist_ok=False)
            until(lambda: control()["live_durable_prefix"] >= through, "second paused IOC terminal committed")
            live = verify_paused(lane, db, target, saved, 1)
            assert live["live_durable_prefix"] == through and live["writer_instance_id"] == saved["writer"]
            check_books(live, held=False, batch=True, partial=partial, fee_confirmation=saved["fee_confirmation"],
                        interleaved=interleaved, first_fee=saved.get("first_fee", False))
            verify_sibling(control, saved)
            cursor.execute("FETCH ALL FROM paused_history")
            history = [fill, *(row for row, in cursor.fetchall())]
            assert history == first["events"][prefix:] and len(history) == span
            owned = history
            if interleaved:
                sibling = saved["sibling"]["strategy_id"]
                ack, = [row for row in anchor["events"]
                        if row["type"] == "ORDER_ACKNOWLEDGED" and row["strategy_instance"] == sibling]
                assert history[1]["order_ref"] == history[2]["order_ref"] == ack["order_ref"]
                report = history[1]["payload"]["report"]
                assert report == read(lane / "sibling-held.json") == read(lane / "sibling-waiting.json")
                assert all(report[k] == ack["payload"]["report"][k]
                           for k in ("client_order_id", "venue_order_id", "instrument", "account", "time"))
                owned = [fill, *history[3:]]
            assert all(row["order_ref"] == fill["order_ref"] for row in owned)
            assert owned[-1]["type"] == "ORDER_TERMINAL"
            if partial:
                assert owned[1]["type"] == "FILL_APPLIED" and owned[1]["fill_ref"] != fill["fill_ref"]
            if saved.get("first_fee"):
                from paper_first_fee import hold_from_events
                from paper_pause_witness import _chain

                t3 = list(_chain(saved["tape"]))[2][0]
                hold = hold_from_events(first["events"], t3)
                assert hold["fill_sequence"] == prefix + 4
                assert owned[1]["payload"]["report"] == dict(read(lane / "partial-held.json"), fee="0")
            assert _snapshot(db, 1) == (stream, [[1, prefix + span]], anchor["events"] + history)
            cursor.execute("COMMIT")
        except BaseException:
            cursor.execute("ROLLBACK")
            raise

    assert not (lane / "overlap-closed.json").exists()
    _publish(lane / "overlap-history.json", _canonical(dict(pause_seal=seal, events=history)))
    closed = marker(lane, "overlap-closed")
    current, heads, rows = _snapshot(db, 1)
    assert current == stream and heads == [[1, through]] and rows[:prefix] == anchor["events"]
    events = rows[prefix:]
    assert events[:span] == history
    a, b = anchor["orders"]
    projected = _target_rows(saved, events)
    assert [(e["type"], e["order_ref"]) for e in projected] == (
        [("FILL_APPLIED", a)] * (1 + int(partial)) + [("ORDER_TERMINAL", a), ("FILL_APPLIED", b), ("ORDER_TERMINAL", b)])
    assert all(e["strategy_instance"] == pause["strategy_id"] for e in projected)
    schema = "myrmeon-paper-overlap/2" if partial else "myrmeon-paper-overlap/1"
    if interleaved:
        schema = "myrmeon-paper-overlap/3"
        saved["observed_events"] = projected
    expected = dict(schema=schema, pause_seal=seal, stream_id=stream,
                    after=after, selected=selected, through=_head(events[-1]), events=events, overlap=span)
    assert _canonical(closed) == _canonical(expected)
    print("PASS paused Journal cursor, first terminal selected, second committed before FETCH ALL",
          prefix, selected["sequence"], through, "overlap", closed["overlap"], flush=True)
    return cli["_desk_digest"](expected)


def reject_corrupt(lane, db, control, target, saved, status, feed):
    """Use a fresh matching pair per changed file and retain both approvals."""
    closure = lane / "overlap-closed.json"
    proof = read(closure)
    assert cli["_desk_digest"](proof) == saved["overlap_digest"]
    events = proof["events"]
    assert len(_target_rows(saved, events)) == 4 + int(saved.get("partial", False))
    *before, second, end = events
    mutations = [
        ("missing-fill", events[1:]),
        ("reordered", [*before, end, second]),
        ("wrong-owner", [*before, dict(second, strategy_instance="second-paper"), end]),
    ]
    if saved.get("partial"):
        first, *middle, last, terminal = before
        mutations.extend([
            ("reversed-partials", [last, *middle, first, terminal, second, end]),
            ("duplicate-partial", [first, *middle, first, terminal, second, end]),
        ])
    if saved.get("interleaved"):
        target_id = saved["pause"]["strategy_id"]
        assert saved["observed_events"] == _target_rows(saved, events)
        mutations.extend([
            ("omitted-sibling", saved["observed_events"]),
            ("claimed-sibling", [events[0], dict(events[1], strategy_instance=target_id), *events[2:]]),
            ("missing-sibling-terminal", [*events[:2], *events[3:]]),
        ])
    cases = [(name, closure, dict(proof, events=events), "RESUME_OVERLAP_UNVERIFIED")
             for name, events in mutations]
    if "observer" in saved or saved.get("builtin_snapshot"):
        source = saved["path"].with_name("private-state.json")
        assert source.read_bytes() == saved["state_bytes"]
        changed = read(source)
        seal = changed.pop("checkpoint_digest")
        assert cli["_desk_digest"](changed) == seal
        changed["dedup"]["duplicate_events"] += 1
        changed["checkpoint_digest"] = cli["_desk_digest"](changed)
        assert changed["checkpoint_digest"] != seal
        if saved.get("builtin_snapshot"):
            assert "paused_observer" not in changed
        else:
            assert changed["paused_observer"] == saved["observer"]
        cases.append(("changed-dedup", source, changed, "RESUME_PAUSED_INPUT_HISTORY_UNVERIFIED"))
    if "fill_policy" in saved:
        pin = saved["fill_policy"]["source_sha256"]
        rust = saved["fill_policy"].get("rust_process", False)
        script = lane.parent / "profile" / "strategies" / (pin + (".exe" if rust else ".py"))
        assert script.resolve(strict=True).is_relative_to(lane.parent.resolve(strict=True))
        original = script.read_bytes()
        assert sha256(original).hexdigest() == pin
        # Only challenge admission while stopped. The equal-length Rust
        # replacement cannot be loaded as an executable, even on a bad verdict.
        replacement = bytes(len(original)) if rust else original + b"\n# Different source\n"
        assert sha256(replacement).hexdigest() != pin
        cases.append(("changed-callback", script, replacement, "RESUME_ARTIFACT_UNSUPPORTED"))
    registry = lane / "service-status.paper-registry.json"
    initial = read(registry)
    used = initial["used"]
    assert initial["entries"][saved["pause"]["strategy_id"]]["stage"] == "PAUSED"
    before = _snapshot(db, 3)
    request, approvals = resume_requests(lane, saved, status)
    for label, path, replacement, reason in cases:
        if label == "omitted-sibling":
            # Separate partial-fill probes from sibling and checkpoint probes.
            # A stale quote would reject the request before checking its evidence.
            feed.refresh_paused(control, until, saved["buy_fills"], qty="54")
        raw = path.read_bytes()
        args = request("overlap-" + label)
        refs = {args[args.index("--approval") + 1], args[1]["gateway_approval_ref"]}
        pair = [row for row in approvals["approvals"] if row["approval_ref"] in refs]
        assert len(refs) == len(pair) == 2 and {row["scope"] for row in pair} == {"resume", "gateway"}
        assert all(row["digest"] == cli["_desk_digest"](args[1]) for row in pair)
        assert all(sha256(ref.encode()).hexdigest() not in used for ref in refs)
        assert read(lane / "approvals.json") == approvals
        assert not (lane / "overlap-verified.json").exists()
        try:
            if isinstance(replacement, bytes):
                _publish(path, replacement)
                assert path.read_bytes() == replacement
            else:
                _publish(path, _canonical(replacement))
                assert read(path) == replacement
            assert saved["path"].read_bytes() == saved["proof_bytes"]
            denied = target(*args)
            assert denied["status"] == "REJECTED" and denied["reason"] == reason, denied
            assert read(registry)["entries"] == initial["entries"]
            assert not (saved["path"].parent / "resume-3").exists()
        finally:
            _publish(path, raw)
        assert path.read_bytes() == raw
        assert target(*args) == denied
        recorded = read(registry)
        assert recorded["entries"] == initial["entries"] and recorded["used"] == used
        assert read(lane / "approvals.json") == approvals and all(a["expires_at_ns"] > time.time_ns() for a in pair)
        assert not (lane / "overlap-verified.json").exists() and not (saved["path"].parent / "resume-3").exists()
        assert not strategy(target).get("resume_attempt")
        current = verify_paused(lane, db, target, saved, 3)
        assert current["auth_generation"] == status["auth_generation"] and current["gateway_stopped"]
        assert current["send_control"] == "AWAITING_SEND_GRANT"
        assert _snapshot(db, 3) == before
        verify_sibling(control, saved)
        print("PASS overlap", label, denied["reason"], "unused approvals, unchanged Journal", flush=True)


def check_verified(lane, saved, final, *, candidate=None):
    pause = saved["pause"]
    registry = read(lane / "service-status.paper-registry.json")
    verified = registry["entries"][pause["strategy_id"]]["resume_verified"]
    assert final["resume_verified"] == verified
    closure = read(lane / "overlap-closed.json")
    assert cli["_desk_digest"](closure) == saved["overlap_digest"]
    expected = dict(closure_digest=saved["overlap_digest"], pause_seal=pause["seal"],
                    verified=verified, snapshot_count=1)
    if saved.get("builtin_snapshot"):
        assert not ({"observer", "fill_policy"} & saved.keys())
        assert not ({"observer_digest", "callback_memory_digest"} & verified.keys())
        expected["snapshot_account_digest"] = cli["_desk_digest"](verified["account"])
        if candidate is not None:
            from paper_snapshot import check_refresh
            check_refresh(saved, verified, candidate)
    if "observer" in saved:
        from paper_paused_observer import verify_observer
        expected["paused_observer"] = verify_observer(saved, closure, verified, candidate)
    assert _canonical(marker(lane, "overlap-verified")) == _canonical(expected)
    if "observer" in saved:
        print("PASS Worker observer", expected["paused_observer"]["observation"]["fills"],
              "fills and two terminals, unchanged input and accepted cursors",
              "candidate and marker" if candidate is not None else "marker", verified["observer_digest"], flush=True)
    print("PASS overlap linked to the verified Worker snapshot and durable registry",
          saved["overlap_digest"], flush=True)


def _handoff_files(lane):
    names = ("worker.json", "private-state.json", "final-stop-proof.json", "first-fee-hold.json",
             "overlap-closed.json", "overlap-verified.json", "overlap-cut.json")
    return {p: p.read_bytes() for name in names for p in lane.rglob(name)}


def _check_gate(status, generation, saved):
    assert status["stopped"] and status["gateway_stopped"] and status["send_control"] == "AWAITING_SEND_GRANT"
    assert status["auth_generation"] == status["gateway_auth_generation"] == generation
    assert status["gateway_sent"] == status["gateway_attempted"] == status["gateway_in_flight"] == 0
    assert status["fills"] == saved["buy_fills"] and status["open_orders"] == 0


def _block_record(lane, saved, reason):
    log = lane / "service-status.management.log"
    prior = log.read_bytes() if log.exists() else b""

    def check():
        diagnosis = until(lambda: resume_block(log, prior, saved["pause"]["strategy_id"]), reason)
        assert diagnosis["reason"] == "invalid input: " + reason, diagnosis
        print("PASS overlap block", diagnosis, flush=True)

    return check


def _check_refused(lane, db, target, saved, args, reply, approvals, committed):
    registry = lane / "service-status.paper-registry.json"
    until(lambda: strategy(target)["worker_pid"] is None, "blocked Worker reaped")
    row = strategy(target)
    assert row["stage"] == "STOPPED" and row["stopped"] and not row["active"]
    assert not row["worker_ready"] and row["worker_session"] is None and row["worker_pid"] is None
    assert row["pause"] == saved["pause"]
    assert target(*args) == reply and read(registry) == committed
    audit_use(lane, args, reply)
    assert read(lane / "approvals.json") == approvals
    refs = {args[args.index("--approval") + 1], args[1]["gateway_approval_ref"]}
    pair = [a for a in approvals["approvals"] if a["approval_ref"] in refs]
    assert len(pair) == len(refs) == 2 and all(a["expires_at_ns"] > time.time_ns() for a in pair)
    check_verified(lane, saved, row)
    status = target()
    assert status["gateway_sent"] == status["gateway_attempted"] == status["gateway_in_flight"] == 0
    assert status["fills"] == saved["buy_fills"] and not status["open_orders"]
    unchanged(lane, db, saved, 3)
    return status


def reject_admission(lane, db, target, saved, active, feed, args, reply, approvals):
    """Change only a late fill's provenance after activation and before the first signal."""
    check_verified(lane, saved, active)
    proof = lane / "overlap-closed.json"
    raw = proof.read_bytes()
    changed = read(proof)
    fill = changed["events"][-2]
    assert fill["type"] == "FILL_APPLIED" and fill["payload"]["report"]["provenance"] == "sim-venue"
    fill["payload"]["report"]["provenance"] = "fixture-changed"
    committed = read(lane / "service-status.paper-registry.json")
    journal = _snapshot(db, 3)
    blocked = _block_record(lane, saved, "RESUME_OVERLAP_UNVERIFIED")
    try:
        _publish(proof, _canonical(changed))
        assert read(proof) == changed and cli["_desk_digest"](changed) != saved["overlap_digest"]
        feed.sell_signal()
        blocked()
        until(lambda: strategy(target)["stage"] == "STOPPED", "first proposal refused")
    finally:
        _publish(proof, raw)
    assert proof.read_bytes() == raw
    feed.confirm_flat()
    until(lambda: target()["last_cut_sequence"] == feed.before + 2, "fresh input after admission refusal")
    _check_refused(lane, db, target, saved, args, reply, approvals, committed)
    assert _snapshot(db, 3) == journal


def _check_interrupted_rows(lane, saved, prefix):
    closure = read(lane / "overlap-closed.json")
    assert cli["_desk_digest"](closure) == saved["overlap_digest"]
    start = saved["pause"]["durable_prefix"]
    span = 4 + int(saved["partial"]) + 2 * int(saved.get("interleaved", False))
    assert closure["events"] == prefix["events"][start:start + span]
    assert saved["observed_events"] == _target_rows(saved, closure["events"])


def interrupt_callback(lane, db, target, saved, status, prefix, digest, feed, service, processed):
    """Lose the test Service with an independently measured volatile callback prefix."""
    import _winapi
    from paper_paused_fills import _engine, _memory

    extra = int(saved["partial"])
    assert processed in range(5 + extra)
    profile = lane.parent / "profile"
    cut = profile / f"fixture-callback-stop-{processed}"
    abort = profile / "fixture-callback-abort"
    assert not abort.exists() and not (profile / "callback-interrupted.json").exists()
    feed.refresh_paused(target, until, saved["buy_fills"])
    request, approvals = resume_requests(lane, saved, status)
    args = request("resume-current")
    assert args[1]["schema"] == "myrmeon-paper-resume/4" and args[1]["settlement_digest"] == digest
    cut.touch(exist_ok=False)
    reply = target(*args)
    assert reply["status"] == "RESUME_LAUNCHED", reply
    evidence = marker(profile, "callback-interrupted")
    pause = saved["pause"]
    original = read(saved["path"].with_name("private-state.json"))
    source = _engine(original)["callback_memory"]
    rows = saved["observed_events"]
    assert [e["type"] for e in rows] == ["FILL_APPLIED"] * extra + ["FILL_APPLIED", "ORDER_TERMINAL"] * 2
    _check_interrupted_rows(lane, saved, prefix)
    memory = _memory(pause, rows[:processed]) if processed else source
    assert bool(memory["state"]) == bool(processed)
    current = target()
    _check_gate(current, args[1]["expected_auth_generation"], saved)
    row = strategy(target)
    assert row["stopped"] and not row["active"] and not row["worker_ready"]
    pid = row["worker_pid"]
    assert pid and pid != service.pid and row["scoped_stop_command_id"] == pause["stop_command_id"]
    assert evidence == dict(worker_pid=pid, processed=processed, memory=cli["_desk_digest"](memory),
                            sequence=memory["sequence"]), (evidence, processed)
    registry = lane / "service-status.paper-registry.json"
    committed = read(registry)
    entry = committed["entries"][pause["strategy_id"]]
    assert entry["stage"] == "RESUMING_PAUSE" and entry["pause"] == pause
    assert not entry.get("resume_verified") and not row.get("resume_verified")
    assert entry["resume_attempt"]["request"] == row["resume_attempt"]["request"] == args[1]
    assert read(lane / "approvals.json") == approvals
    audit_use(lane, args, reply)
    resumed = saved["path"].parent / "resume-3"
    candidate = resumed / "private-state.json"
    assert candidate.read_bytes() == saved["state_bytes"]
    assert read(resumed / saved["path"].name) == read(saved["path"])
    assert not (lane / "overlap-verified.json").exists() and not (lane / "overlap-cut.json").exists()
    frozen = _handoff_files(lane)
    journal = (prefix["stream"], prefix["marks"], prefix["events"])
    assert _snapshot(db, 3) == journal
    unchanged(lane, db, saved, 3)
    worker = _winapi.OpenProcess(0x100000, False, pid)  # SYNCHRONIZE only
    try:
        assert 0 <= time.time_ns() - (profile / "callback-interrupted.json").stat().st_mtime_ns < 8_000_000_000
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT and service.poll() is None
        service.kill()
        assert service.wait(timeout=5) != 0
        # A controlled abort only returns an error. There is no path from this cut to a save.
        abort.touch(exist_ok=False)
        assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
    finally:
        _winapi.CloseHandle(worker)
    assert read(registry) == committed and _snapshot(db, 3) == journal and _handoff_files(lane) == frozen
    assert candidate.read_bytes() == saved["state_bytes"]
    # Ordinary replacements run without the fault. Retain the original
    # observation and retire both fixture signals only after Worker exit.
    cut.rename(cut.with_suffix(".retired"))
    abort.rename(abort.with_suffix(".retired"))
    assert not cut.exists() and not abort.exists()
    assert read(profile / "callback-interrupted.json") == evidence
    print("PASS callback interrupted before checkpoint, Service and Worker exited", service.pid, evidence,
          "original", source["sequence"], "durable", prefix["marks"][-1], flush=True)
    return args, reply, committed, frozen


def interrupt_handoff(lane, db, target, saved, status, prefix, digest, feed, service, *, image=False):
    """Lose the test owner or replace the verified snapshot before its Worker ACK."""
    import _winapi

    if "fill_policy" in saved or saved.get("builtin_snapshot"):
        feed.refresh_paused(target, until, saved["buy_fills"])
    else:
        feed.baseline(target, until)
    request, approvals = resume_requests(lane, saved, status)
    args = request("resume-current")
    assert args[1]["schema"] == "myrmeon-paper-resume/4" and args[1]["settlement_digest"] == digest
    reply = target(*args)
    assert reply["status"] == "RESUME_LAUNCHED", reply
    # The Service owner thread is held. Observe only process handles, files and PostgreSQL.
    cut = marker(lane, "overlap-cut")
    if saved.get("interleaved"):
        _check_interrupted_rows(lane, saved, prefix)
    pause = saved["pause"]
    registry = lane / "service-status.paper-registry.json"
    committed = read(registry)
    row = committed["entries"][pause["strategy_id"]]
    assert row["stage"] == "RESUMING_PAUSE" and row["pause"] == pause
    assert row["resume_attempt"]["request"] == args[1]
    verified = row["resume_verified"]
    assert verified["settlement_digest"] == digest
    assert verified["prefix"] == prefix["marks"][-1][1] and verified["event_id"] == prefix["events"][-1]["event_id"]
    assert cut["worker_pid"] > 0 and cut["worker_pid"] != service.pid
    expected = dict(worker_pid=cut["worker_pid"], worker_session=verified["worker_session"],
                    checkpoint_generation=verified["checkpoint_generation"], ack_pending=True)
    assert _canonical(cut) == _canonical(expected)
    resumed = saved["path"].parent / "resume-3"
    candidate = resumed / "private-state.json"
    assert sha256(candidate.read_bytes()).hexdigest() == verified["file_digest"]
    state = read(candidate)
    check_verified(lane, saved, row, candidate=state)
    resume = state["resume"]
    assert state["checkpoint_generation"] == cut["checkpoint_generation"]
    assert resume["service_epoch"] == 3 and resume["owner_session"] == cut["worker_session"]
    assert not resume["pending_decisions"] and not resume["clean_close"]
    assert state["account"] == verified["account"]
    assert state["account"]["cash_free"] == purchases(saved["fee_confirmation"]).target
    assert state["account"]["base_free"] == "1"
    for field in ("input_cursor", "accepted_cursor"):
        assert resume[field] == verified[field] == pause[field]
    old = read(resumed / saved["path"].name)
    assert old == read(saved["path"]) and old["service_epoch"] == 1
    assert row["final_stop_proof_digest"] == old["seal"]
    audit_use(lane, args, reply)
    assert read(lane / "approvals.json") == approvals
    snapshot = read(lane / "service-status.json")
    assert snapshot["restore_epoch"] == 3 and snapshot["writer_instance_id"] == status["writer_instance_id"]
    _check_gate(snapshot, status["auth_generation"], saved)
    journal = (prefix["stream"], prefix["marks"], prefix["events"])
    assert _snapshot(db, 3) == journal
    unchanged(lane, db, saved, 3)
    frozen = _handoff_files(lane)
    worker = _winapi.OpenProcess(0x100000, False, cut["worker_pid"])  # SYNCHRONIZE only
    try:
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT and service.poll() is None
        assert not (lane / "fixture-overlap-continue").exists()
        assert 0 <= time.time_ns() - (lane / "overlap-cut.json").stat().st_mtime_ns < 12_000_000_000
        if image:
            blocked = _block_record(lane, saved, "RESUME_VERIFIED_FILE_CHANGED")
            # Preserve the length and a valid internal seal. Only an independent
            # comparison with the previously verified bytes can prove continuity.
            amount = "198.898" if saved["fee_confirmation"] else "198"
            changed = dict(state, account=dict(state["account"], cash_free=amount))
            old_digest = changed.pop("checkpoint_digest")
            changed["checkpoint_digest"] = cli["_desk_digest"](changed)
            assert old_digest != changed["checkpoint_digest"]
            data = _canonical(changed)
            assert len(data) == len(frozen[candidate]) and sha256(data).hexdigest() != verified["file_digest"]
            _publish(candidate, data)
            assert read(candidate) == changed and read(registry) == committed
            (lane / "fixture-overlap-continue").touch(exist_ok=False)
            blocked()
        else:
            service.kill()
            assert service.wait(timeout=5) != 0
        assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
    finally:
        _winapi.CloseHandle(worker)
    if image:
        assert service.poll() is None and candidate.read_bytes() == data
        feed.sell_signal()
        until(lambda: target()["last_cut_sequence"] == feed.before + 1, "fresh input after changed image")
        current = _check_refused(lane, db, target, saved, args, reply, approvals, committed)
        _check_gate(current, status["auth_generation"], saved)
        frozen[candidate] = data
        assert _handoff_files(lane) == frozen and _snapshot(db, 3) == journal
        print("PASS same-size candidate replaced before ACK, Worker exited, unchanged approvals and gate",
              len(data), flush=True)
        return
    assert read(registry) == committed and _snapshot(db, 3) == journal and _handoff_files(lane) == frozen
    print("PASS Service lost after storage before ACK and lease, Worker exited, no decision or send",
          service.pid, cut["worker_pid"], verified["prefix"], flush=True)
    return args, reply, committed, frozen


def verify_handoff_restarts(lane, db, control, saved, writers, cutoff, reader, prefix, interrupted, retry):
    """A launch receipt cannot restore trading rights with or without a verified snapshot."""
    args, reply, committed, frozen = interrupted
    registry = lane / "service-status.paper-registry.json"
    pause = saved["pause"]
    entry = committed["entries"][pause["strategy_id"]]
    stream, marks, rows = prefix["stream"], prefix["marks"], prefix["events"]
    assert _snapshot(db, 3) == (stream, marks, rows)
    volatile = "resume_verified" not in entry
    if volatile:
        root = lane.parent / "profile"
        marker_file = root / "callback-interrupted.json"
        original_cut = marker_file.read_bytes()
        assert not (root / "fixture-callback-abort").exists()
        assert all(not (root / f"fixture-callback-stop-{n}").exists() for n in range(5 + int(saved["partial"])))

    def stopped(epoch):
        current = control()
        if volatile:
            assert marker_file.read_bytes() == original_cut
        assert current["restore_epoch"] == epoch and current["economic_restore_complete"], current["restore_reason"]
        _check_gate(current, args[1]["expected_auth_generation"], saved)
        assert set(current["stopped_strategies"]) == {"example-paper", "second-paper"}
        book = current["responsibilities"]
        assert not book["reserved"] and not book["settlement_pending"]
        assert book["positions"] == [dict(asset="BTC", quantity="2")]
        row = strategy(scoped(control, pause["strategy_id"]))
        assert row["stage"] == "STOPPED" and row["stopped"] and not row["active"]
        assert not row["worker_ready"] and row["worker_session"] is None and row["worker_pid"] is None
        assert row["install_id"] == pause["install_id"]
        if "resume_verified" in entry:
            assert row["resume_verified"] == entry["resume_verified"]
        else:
            assert not row.get("resume_verified") and not (lane / "overlap-verified.json").exists()
            assert (saved["path"].parent / "resume-3" / "private-state.json").read_bytes() == saved["state_bytes"]
        assert row["scoped_stop_command_id"] == pause["stop_command_id"]
        verify_sibling(control, saved)
        assert read(registry) == committed and _handoff_files(lane) == frozen
        audit_use(lane, args, reply)
        return current

    costs = purchases(saved["fee_confirmation"])
    for epoch in (4, 5):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [dict(asset="BTC", free="2", locked="0"),
                                         dict(asset="USDT", free=costs.combined, locked="0")], statement["balances"]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            feed = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, restart_owner(lane, saved, epoch), service_config=path))
            feed.connect(stack)
            initial = stopped(epoch)
            writer = initial["writer_instance_id"]
            assert writer not in writers
            writers.add(writer)
            observe_paused_owner(lane, statement, initial)
            report = read(lane / "service-status.recovery.json")
            assert report["paper_terminal_coverage"] and report["terminal_witnesses"] == 3
            previous = registry.read_bytes()
            assert control(*args) == reply and registry.read_bytes() == previous
            for fresh in (False, True):
                retry(lane, control, saved, initial, report, args, committed, registry,
                      fresh=fresh, reason="handoff")
            feed.prime()
            feed.baseline(control, until)
            assert stopped(epoch)["writer_instance_id"] == writer
            for owner, cash in ((entry, costs.target), (saved["sibling"], costs.sibling)):
                history = cli["native"]("myrmeon-control", "history", lane.resolve(), owner["install_id"],
                                        "assets", "0", "10")
                assert history["source"] == "journal" and history["status"] == "HISTORICAL"
                assert history["mode"] == "PAPER" and history["strategy_id"] == owner["strategy_id"]
                assert history["data"]["balances"] == [
                    dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free=cash, reserved="0")]
        current, heads, events = _snapshot(db, epoch)
        assert current == stream and heads[:-1] == marks and events[:len(rows)] == rows
        if saved["fee_confirmation"]:
            verify_confirmation(saved, statement, events, epoch)
        observation, = events[len(rows):]
        assert observation["stream_epoch"] == epoch and observation["type"] == "RECOVERY_OBSERVED"
        assert observation["order_ref"] is None and observation["payload"]["differences"] == []
        assert read(registry) == committed and _handoff_files(lane) == frozen
        unchanged(lane, db, saved, epoch)
        print("PASS", "controlled" if saved.get("first_fee") else "ordinary",
              "restart after lost handoff, intact pair, no Worker, decision or send",
              epoch, heads, flush=True)
        marks, rows = heads, events
