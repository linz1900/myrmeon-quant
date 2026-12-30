"""Two active local Workers compete for quote cash and lose their PAPER Service."""
import argparse
from contextlib import closing, ExitStack
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import time

from check_managed_paper_pause import PEERS, artifact, deploy, observe_paused_owner
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_resume import scoped
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, cli, read, save
from paper_fee_sale_restart import FeeTradeFeed
from paper_inflight_journal import _decisions, _purchase, _snapshot
from paper_pause_witness import _canonical, _chain, prepare_witness
from paper_resume_probe import market_images
from paper_resume_trade import check_signal
from paper_spot_watch import balances, digest

ALLOCATED = {"example-paper": 300, "second-paper": 200}


def record_epoch(epoch, marks, rows):
    print("Journal", marks, [(r["sequence"], r["strategy_instance"], r["type"], r["payload"].get("kind"))
                             for r in rows if r["stream_epoch"] == epoch], flush=True)


def outside_hold(db, account):
    assert db.autocommit
    with closing(db.cursor()) as cur:
        cur.execute("SELECT current_database(), host(inet_server_addr())")
        assert tuple(cur.fetchone()) == ("interval_test", "127.0.0.1")
        cur.execute("""CREATE TEMP TABLE paper_spot_watch (
            account text PRIMARY KEY, total numeric(30,8) NOT NULL,
            locked numeric(30,8) NOT NULL CHECK (locked BETWEEN 0 AND total),
            sequence bigint NOT NULL)""")
        cur.execute("INSERT INTO pg_temp.paper_spot_watch VALUES (%s, 500, 0, 1)", (account,))


def respond(db, lane, account, generation, case, *, single=False):
    suffix = "-next" if single else ""
    request = marker(lane, "watch-request" + suffix)
    assert request["schema"] == "paper-pair-watch/1" and request["account"] == account
    refs = request["orders"]
    owners = {"example-paper"} if single else set(ALLOCATED)
    assert len(refs) == len(owners) and {x["strategy_instance"] for x in refs} == owners
    for field in ("logical_order_id", "client_order_id"):
        assert len({x[field] for x in refs}) == len(owners)
    for ref in refs:
        assert ref["mode"] == "PAPER" and ref["auth_generation"] == generation
        assert (ref["instrument"], ref["side"], ref["reserved_cash"]) == ("BTCUSDT", "BUY", "101")
    assert (lane / "venue-tape.jsonl").read_bytes() == b""
    if case == "interrupted":
        # Deliberately withhold the reply. Knowing where this fixture paused
        # is not durable evidence that the writer never sent either request.
        return balances(db, account), refs
    locked, free = ("298.00000001", "201.99999999") if case == "short" else ("298", "202")
    sequence = 3 if single else 2
    with closing(db.cursor()) as cur:
        if single:
            # Observe the same outside hold again with only the new reservation.
            cur.execute("""UPDATE pg_temp.paper_spot_watch SET sequence=sequence+1
                           WHERE account=%s AND locked=%s AND sequence=2 RETURNING sequence""",
                        (account, locked))
        else:
            cur.execute("""UPDATE pg_temp.paper_spot_watch SET locked=%s, sequence=sequence+1
                           WHERE account=%s AND locked=0 AND sequence=1 RETURNING sequence""", (locked, account))
        assert [row[0] for row in cur.fetchall()] == [sequence]
    current = balances(db, account)
    assert current == dict(total="500", locked=locked, free=free, sequence=sequence)
    reply = dict(current, request=digest(request))
    pending = lane / f"watch-response{suffix}.tmp"
    with pending.open("xb") as out:
        out.write(_canonical(reply))
    pending.rename(lane / f"watch-response{suffix}.json")
    observed = marker(lane, "capacity-observed" + suffix)
    assert observed["response"] == digest(reply)
    view = observed["resources"]
    assert view["epoch"] == 1 and view["generation"] == generation
    assert view["start_sequence"] == view["end_sequence"] == sequence
    assert not view["conflict"] and not view["stale_assets"]
    assert view["assets"] == {"USDT": dict(total="500", locked=locked, available=free)}
    expected = []
    for ref in refs:
        owner = ref["strategy_instance"]
        assert view["owner_free"][owner]["USDT"] == str(ALLOCATED[owner] - 101)
        expected.append(dict(owner=owner, asset="USDT", worst="101", reflected=False, order_id=ref["logical_order_id"]))
    assert view["unreflected"] == sorted(expected, key=lambda row: row["order_id"])
    print("PASS single writer" if single else "PASS paired writer", observed, flush=True)
    return current, refs


def books(status, short, held=False):
    def cell(free, reserved=0):
        return dict(free=str(free), reserved=str(reserved), due="0")

    assert status["fixture_books"] == {
        owner: dict(BTC=cell(0 if short or held else 1), USDT=cell(start if short else start-101, 101 if held else 0))
        for owner, start in ALLOCATED.items()
    }, status["fixture_books"]
    assert status["open_orders"] == (2 if held else 0)
    assert status["fills"] == (0 if short or held else 2)
    assert status["responsibilities"]["reserved"] == ([dict(asset="USDT", amount="202")] if held else [])


def check_released(ref, rows):
    installed, fact, release = rows
    assert [e["type"] for e in rows] == ["ORDER_INSTALLED", "TRANSPORT_INSTALLED", "RESERVATION_RELEASED"]
    assert all(e["strategy_instance"] == ref["strategy_instance"] and e["fill_ref"] is None for e in rows)
    assert all(installed["payload"][k] == ref[k] for k in ("client_order_id", "side", "price", "qty", "reserved_cash"))
    transport = fact["payload"]
    assert transport["kind"] == "PROVEN_NOT_SENT" and transport["logical_order_id"] == ref["logical_order_id"]
    attempt = digest(dict(schema="myrmeon-send-attempt/1", order=ref["logical_order_id"],
                          auth_generation=ref["auth_generation"], writer_attempt=0))
    assert fact["attempt_ref"] == transport["attempt_id"] == release["attempt_ref"] == attempt
    assert transport["wire_digest"] == sha256(b"risk-restricted").hexdigest()
    assert release["payload"] == dict(reason="PROVEN_NOT_SENT", writer_id=transport["writer_id"],
                                      writer_sequence=transport["writer_sequence"])


def verify_pair(events, decisions, tape, short, recovered):
    trades = {t["client_order_id"]: t for t, _ in _chain(tape)}
    assert len(trades) == (0 if short else 2)
    for decision in decisions:
        ref, = decision["payload"]["receipt"]["order_refs"]
        rows = [e for e in events if e["order_ref"] == ref["logical_order_id"] and e["type"] != "RECOVERY_OBSERVED"]
        assert rows[0]["sequence"] == decision["sequence"] + 1
        if short:
            check_released(ref, rows)
        else:
            # An ACK can reach the owner before its separate handoff fact.
            # Keep SQL order intact and validate each producer's own order.
            install, *prefix = rows[:4]
            transports = [row for row in prefix if row["type"] == "TRANSPORT_INSTALLED"]
            ack, = [row for row in prefix if row["type"] == "ORDER_ACKNOWLEDGED"]
            assert len(transports) == 2 and install["sequence"] < ack["sequence"]
            _purchase(decision, [trades.pop(ref["client_order_id"])],
                      [install, *transports, ack, *rows[4:]], 2 if recovered else None)
    assert not trades


def status_rows(control):
    rows = control("strategy-status")["strategies"]
    assert len(rows) == 2 and {r["strategy_id"] for r in rows} == ALLOCATED.keys()
    return {r["strategy_id"]: r for r in rows}


def duplicate_owner(lane, control, original):
    # Same prepared lane and wallet, new Service process. A port conflict
    # or an arbitrary failed start is not proof of the writer lease.
    program = read(lane / "supervisor.json")["components"]["service"]["program"]
    attempt = subprocess.run([program, "--config", lane / "service.json"],
                             capture_output=True, stdin=subprocess.DEVNULL, timeout=12,
                             creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    assert attempt.returncode and b"Paper writer lease held" in attempt.stderr, (attempt.returncode, attempt.stderr[:240])
    status = control()
    assert status["writer_instance_id"] == original["writer_instance_id"] and status["restore_epoch"] == 1
    assert not status["gateway_sent"] and not status["stopped"]
    print("PASS same-lane second Service refused by the writer lease", flush=True)


def active_pair(stack, root, owner, lane, control, source, *, venue_config=None):
    feed = FeeTradeFeed(lane, stack)
    running = stack.enter_context(peers(lane, PEERS, owner, venue_config=venue_config))
    feed.connect(stack)
    frames = (lane / "fixture-depth.jsonl").read_bytes().splitlines()
    feed.send(b"\n".join(frames[:2]) + b"\n")
    feed.before, feed.last_update = 2, json.loads(frames[1])["u"]
    feed.baseline(control, until)
    status = control()
    generation = status["auth_generation"]
    installed = {}
    for name in ALLOCATED:
        with artifact(root, dict(source, strategy_id=name)) as composed:
            installed[name] = deploy(root, lane, scoped(control, name), composed, generation,
                                     sibling=bool(installed))
    rows = status_rows(control)
    assert len({row["worker_pid"] for row in rows.values()}) == 2
    for name, row in rows.items():
        assert row["worker_session"] == installed[name]["worker_session"] and row["worker_ready"] and row["active"]
    assert control()["gateway_attempted"] == 0
    print("PASS two active managed Workers", {k: r["worker_pid"] for k, r in rows.items()}, flush=True)
    return feed, running, status, generation, installed


def held_pair(root, db, owner, lane, control, source, account, case, *, pause=False, mixed=False):
    short, interrupted = case == "short", case == "interrupted"
    with ExitStack() as stack:
        feed, running, status, generation, installed = active_pair(stack, root, owner, lane, control, source)
        if interrupted:
            duplicate_owner(lane, control, status)
        frame = feed.update(1, "55", bid="100.5")
        current, refs = respond(db, lane, account, generation, case)
        if case == "exact":
            pair = marker(lane, "fill-pair")
            assert {p["client_order_id"] for p in pair} == {r["client_order_id"] for r in refs}
            assert marker(lane, "fill-held")["client_order_id"] == pair[0]["client_order_id"]

        def committed():
            event = {"interrupted": "ORDER_INSTALLED", "short": "RESERVATION_RELEASED",
                     "exact": "ORDER_ACKNOWLEDGED"}[case]
            with closing(db.cursor()) as cur:
                cur.execute("""SELECT count(*) FROM myrmeon_journal.journal_events e
                               JOIN myrmeon_journal.journal_streams s USING(stream_id, epoch)
                               WHERE e.sequence <= s.durable_prefix AND e.event_type=%s""", (event,))
                if cur.fetchone()[0] != 2:
                    return False
                if case == "exact":
                    cur.execute("""SELECT count(*) FROM myrmeon_journal.journal_events e
                                   JOIN myrmeon_journal.journal_streams s USING(stream_id, epoch)
                                   WHERE e.sequence <= s.durable_prefix AND e.event_type='TRANSPORT_INSTALLED'
                                     AND e.payload->'payload'->>'kind'='HANDED_OFF'""")
                    return cur.fetchone()[0] == 2
                return True

        until(committed, "both orders at the requested interruption boundary")
        before = control()
        assert before["gateway_sent"] == (2 if case == "exact" else 0) and not before["stopped"]
        books(before, short, held=not short)
        for name, row in status_rows(control).items():
            assert row["active"] and row["worker_session"] == installed[name]["worker_session"]
        assert not (lane / "fixture-release").exists()
        service = running["service"]
        assert service.poll() is None and running["reader"].poll() is None
        if pause:
            from paper_pair_resume import pause_after_refusals
            assert short
            refused_tape = (lane / "venue-tape.jsonl").read_bytes()
            assert not refused_tape
            def next_observation():
                nonlocal current
                current, (fresh,) = respond(db, lane, account, generation, case, single=True)
                for field in ("logical_order_id", "client_order_id"):
                    assert fresh[field] not in {r[field] for r in refs}
                return fresh
            saved = pause_after_refusals(lane, db, control, installed, status, feed, frame, running["reader"],
                                         next_observation if mixed else None)
        else:
            service.terminate()
            assert service.wait(timeout=8) != 0
            print("PASS interrupted original Service", service.pid, before["fixture_books"], flush=True)
    stream, marks, events = _snapshot(db, 1)
    record_epoch(1, marks, events)
    assert len(events) == (saved["pause"]["durable_prefix"] if pause else before["live_durable_prefix"])
    pair_rows = events[:8] if mixed else events
    decisions = _decisions([e for e in pair_rows if e["type"] != "RESERVATION_RELEASED"], concurrent=True)
    assert [d["payload"]["receipt"]["order_refs"][0] for d in decisions] == refs
    if interrupted:
        assert [e["type"] for e in events] == ["DECISION_ACCEPTED", "ORDER_INSTALLED"] * 2
        assert not (lane / "watch-response.json").exists()
        for event, ref in zip(events[1::2], refs, strict=True):
            assert event["order_ref"] == ref["logical_order_id"]
            assert event["payload"]["reserved_cash"] == "101"
    else:
        assert max(d["sequence"]+1 for d in decisions) < min(
            e["sequence"] for e in events if e["type"] == "TRANSPORT_INSTALLED")
    for decision in decisions:
        check_signal(lane, decision["payload"]["original_proposal"], frame, 3, 0, until)
    tape = (lane / "venue-tape.jsonl").read_bytes()
    if interrupted:
        assert tape == b""
    else:
        verify_pair(pair_rows, decisions, refused_tape if pause else tape, short, False)
        if mixed:
            assert len(events) == 16 and tape == saved["tape"]
            decisions.append(events[8])
    print("PASS same input, both installations before transport", marks, [e["type"] for e in events], flush=True)
    if pause:
        return saved, feed.frames, events, decisions, current
    return current, installed, {status["writer_instance_id"]}, feed.frames, stream, marks, events, decisions, tape


def check_unresolved(holds, decisions):
    # Each replacement observes both existing obligations again. These
    # observations neither create new reservations nor release old ones.
    outstanding = {d["payload"]["orders"][0]: d["payload"]["receipt"]["order_refs"][0] for d in decisions}
    assert len(holds) == len(outstanding) == 2
    for event in holds:
        order = event["order_ref"]
        ref = outstanding.pop(order)
        assert event["type"] == "RECOVERY_OBSERVED" and event["strategy_instance"] == ref["strategy_instance"]
        assert event["attempt_ref"] is None and event["fill_ref"] is None
        evidence = dict(schema="myrmeon-restart-ambiguous/1", order_id=order,
                        reason="no actual-writer claim after replay")
        body = event["payload"]
        assert body["schema"] == "myrmeon-unknown-obligation/1" and body["disposition"] == "UNKNOWN_HELD"
        assert body["order_id"] == order and body["client_order_id"] == ref["client_order_id"]
        assert body["strategy"] == ref["strategy_instance"] and body["evidence_digest"] == digest(evidence)
        assert body["delivery_outcome"] == "UNKNOWN" and body["reason"] == "OUTCOME_FACT_MISSING"
        assert body["reservation_held"] and not body["writer_started"] and not body["handed_off"]
    assert not outstanding


def stopped(control, installed, case, epoch):
    status = control()
    print("Replacement", epoch, {k: status.get(k) for k in (
        "restore_epoch", "stopped", "gateway_stopped", "gateway_sent", "send_control",
        "economic_restore_complete", "fills", "open_orders", "fixture_books")}, flush=True)
    assert status["gateway_stopped"] and status["stopped"] and status["restore_epoch"] == epoch
    assert status["gateway_sent"] == 0 and status["send_control"] == "AWAITING_SEND_GRANT"
    assert status["economic_restore_complete"] is (case != "interrupted")
    books(status, case == "short", held=case == "interrupted")
    for name, row in status_rows(control).items():
        assert not row["active"] and not row["worker_ready"]
        assert row["worker_pid"] is None and row["worker_session"] is None
        assert row["install_id"] == installed[name]["install_id"] and not row.get("resume_attempt")
        assert not row.get("clean_completion") and not row.get("final_stop_proof_digest")
    return status


def check(root, db, owner, case):
    filled = case == "exact"
    interrupted = case == "interrupted"
    lane, control, spec = prepare(root, True)
    spec["program"]["rules"] = [cli["rule"]("open", cli["compare"]({"kind": "BEST_BID"}, "EQ", "100.5"), "1")]
    (lane / "fixture-cut").write_text("shared-inflight", encoding="ascii")
    for marker_name in ("fixture-pair-watch", "fixture-pair", "fixture-arm"):
        (lane / marker_name).touch(exist_ok=False)
    venue = read(lane / "venue.json")
    assert venue["bind"].startswith("127.0.0.1:") and venue["fee_bps"] == 0
    account = venue["account"]
    outside_hold(db, account)
    if case in ("resume", "mixed"):
        from paper_pair_resume import execute
        mixed = case == "mixed"
        spec["program"]["rules"].append(cli["rule"]("fresh", cli["compare"]({"kind": "BEST_BID"}, "EQ", "100.7"),
                                                     "1.5" if mixed else "1"))
        prior = held_pair(root, db, owner, lane, control, spec, account, "short", pause=True, mixed=mixed)
        return execute(lane, db, control, owner, account, *prior)
    current, installed, writers, frames, stream, marks, events, decisions, tape = held_pair(
        root, db, owner, lane, control, spec, account, case)
    approvals = (lane / "approvals.json").read_bytes()
    cutoff = 0
    for epoch in (2, 3):
        cfg, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=2 if filled else 0)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [
            dict(asset="BTC", free="2" if filled else "0", locked="0"),
            dict(asset="USDT", free="298" if filled else "500", locked="0")]
        path = lane / f"service-{epoch}.json"
        save(path, cfg)
        (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
        with ExitStack() as stack:
            reader = read(lane / "reader.json")
            reader["dataset"] = str((lane / "fixture-depth.jsonl").resolve())
            reader.pop("wire_loopback_addr")
            save(lane / "reader.json", reader)
            feed = FeeTradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, owner, service_config=path))
            feed.connect(stack)
            report = read(lane / "service-status.recovery.json")
            print("Recovery", epoch, {k: report.get(k) for k in (
                "status", "reason", "terminal_witnesses", "paper_terminal_coverage", "installed_fills",
                "witness_differences", "unknown_open_orders")}, flush=True)
            status = stopped(control, installed, case, epoch)
            assert status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            if interrupted:
                assert report["status"] == "BLOCKED" and report["unknown_open_orders"] == 2
                assert not report["liability_recovered"] and not report["reconciled_in_memory"]
                assert report["account_witness_digest"] == digest(statement)
                assert report["pending_installations"] == 0
            else:
                observe_paused_owner(lane, statement, status)
            assert report["terminal_witnesses"] == (2 if filled else 0)
            if "paper_unsent_coverage" in report:
                assert report["paper_unsent_coverage"] is (case == "short")
            assert report["installed_fills"] == (2 if epoch == 2 and filled else 0)
            assert report["paper_terminal_coverage"] is (filled and epoch == 3)
            assert report["verified_epoch_ends"] == [
                dict(epoch=e, sequence=n, event_id=events[n-1]["event_id"]) for e, n in reversed(marks[-2:])]
            extra = 2 if interrupted else (6 if epoch == 2 and filled else 0)
            expected_head = len(events) + 1 + extra
            until(lambda: control()["live_durable_prefix"] == expected_head, "settled durable owner")
            before = _snapshot(db, epoch)
            feed.send(b"\n".join(frames) + b"\n")
            feed.last_update = json.loads(frames[-1])["u"]
            update = feed.update(1, str(55 + epoch), bid="100.5")
            until(lambda: control()["last_cut_sequence"] == len(frames)+1, "new input while stopped")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames)+1, "new quote at SimVenue")
            image = market_images(lane)[-1]
            assert image["bids"][0] == dict(price="100.5", qty=update["b"][0][1])
            assert image["trade_prefix"] == (2 if filled else 0)
            assert stopped(control, installed, case, epoch)["writer_instance_id"] == status["writer_instance_id"]
            frames = feed.frames
        observed, heads, rows = _snapshot(db, epoch)
        record_epoch(epoch, heads, rows)
        assert before == (observed, heads, rows)
        assert observed == stream and heads == marks + [[epoch, expected_head]] and rows[:len(events)] == events
        additions = rows[len(events):]
        assert len(additions) == 1 + extra
        if interrupted:
            check_unresolved(additions[1:], decisions)
        account_event = additions[0] if interrupted else additions[-1]
        assert account_event["type"] == "RECOVERY_OBSERVED" and account_event["order_ref"] is None
        assert account_event["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
        if len(additions) == 7:
            for ref in (d["payload"]["orders"][0] for d in decisions):
                order_events = [e for e in additions if e["order_ref"] == ref]
                assert sorted(e["type"] for e in order_events) == ["FILL_APPLIED", "ORDER_TERMINAL", "RECOVERY_OBSERVED"]
                recovered, = [e for e in order_events if e["type"] == "RECOVERY_OBSERVED"]
                assert recovered["payload"]["source"] == "venue-account-trade-tape"
        if not interrupted:
            verify_pair(rows, decisions, tape, case == "short", True)
        assert (lane / "venue-tape.jsonl").read_bytes() == tape
        assert (lane / "approvals.json").read_bytes() == approvals and not list(lane.rglob("resume-*"))
        assert balances(db, account) == current
        result = "two unresolved holds" if interrupted else "restored once"
        print("PASS replacement", heads, rows[-1]["event_id"], result, "no new submission", flush=True)
        marks, events = heads, rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    parser.add_argument("--case", choices=("exact", "short", "interrupted", "resume", "mixed"), required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions are required")
    start = time.monotonic()
    with fixture(args) as (root, db):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        print("PAPER", args.case, sha256(owner.read_bytes()).hexdigest(), flush=True)
        check(root, db, owner, args.case)
    print("PASS paired PAPER", args.case, "isolated database closed", round(time.monotonic()-start, 2))
