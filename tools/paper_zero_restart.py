"""Crash a private PAPER Service between SQL commit and delivery of the zero-byte ACK."""
import _winapi
from contextlib import ExitStack, closing
import json

from check_managed_paper_pause import PEERS, observe_paused_owner
from check_prepared_paper_once import peers, until
from check_shared_paper_resume import audit_use, scoped, verify_sibling
from check_strategy_paper import cli, read, save
from clean_paper_restore import strategy
from paper_fee_confirmation import verify_confirmation
from paper_fee_sale_restart import _account_only
from paper_first_fee import restart_owner
from paper_inflight_journal import _snapshot
from paper_pause_overlap import _check_gate, _handoff_files
from paper_pause_witness import _chain, prepare_witness
from paper_resume_probe import market_images
from paper_resume_trade import TradeFeed, check_fee_sibling_history


def _withheld(lane, saved):
    assert not (lane / "fixture-release-zero-ack").exists()
    assert not (lane / "zero-ack-applied.json").exists()
    assert read(lane / "zero-ack-held.json") == saved["zero_events"][-1]
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]


def interrupt_owner(lane, db, service, active, status, saved):
    """Only the fixture's existing Popen handle may be terminated here."""
    assert saved["first_zero"] == "interrupted" and status["restore_epoch"] == 3
    assert service.args[0] == saved["first_fee_owner"] and service.poll() is None
    assert active["active"] and active["worker_session"] == saved["ack_cut"]["resume"]["owner_session"]
    assert status["writer_instance_id"] == read(lane / "service-status.recovery.json")["writer_instance_id"]
    assert status["gateway_sent"] == 0 and status["fills"] == 4 and not status["open_orders"]
    assert (saved["ack_cut"]["accepted_cursor"] <= status["live_durable_prefix"]
            < saved["zero_events"][-1]["sequence"])
    worker = _winapi.OpenProcess(_winapi.SYNCHRONIZE, False, active["worker_pid"])
    try:
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT
        before = _snapshot(db, 3)
        assert before[-1][-4:] == saved["zero_events"]
        _withheld(lane, saved)
        service.kill()
        assert service.wait(timeout=5) != 0
        assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
    finally:
        _winapi.CloseHandle(worker)
    _withheld(lane, saved)
    assert _snapshot(db, 3) == before
    print("PASS Service interrupted before terminal ACK, Worker exited", service.pid, active["worker_pid"],
          "local", status["live_durable_prefix"], "SQL", before[1][-1][1], flush=True)


def verify_replacement(lane, db, control, saved, writers, cutoff, reader, feed, active,
                       launched, receipt, stream, marks, events, retry, check_books):
    registry = lane / "service-status.paper-registry.json"
    committed = read(registry)
    sid = active["strategy_id"]
    entry = committed["entries"][sid]
    assert entry["stage"] == "RESUMING_PAUSE" and entry["resume_verified"] == active["resume_verified"]
    assert entry["resume_attempt"]["request"] == launched[1]
    resumed = saved["path"].parent / "resume-3"
    proof = read(resumed / saved["path"].name)
    assert proof == read(saved["path"]) and proof["service_epoch"] == 1
    assert entry["final_stop_proof_digest"] == proof["seal"]
    checkpoint = read(resumed / "private-state.json")
    before = saved["ack_cut"]
    print("Worker shutdown publication", "changed fields", sorted(k for k in checkpoint if checkpoint[k] != before.get(k)),
          "generation", before["checkpoint_generation"], checkpoint["checkpoint_generation"],
          "clean_close", checkpoint["resume"]["clean_close"], flush=True)
    assert not checkpoint["resume"]["clean_close"]
    assert checkpoint["checkpoint_generation"] >= before["checkpoint_generation"]
    # A final background publication may assign a new generation on disconnect.
    # It must not advance any input, decision, receipt or economic state.
    expected = dict(before, checkpoint_generation=checkpoint["checkpoint_generation"])
    del expected["checkpoint_digest"]
    assert checkpoint == dict(expected, checkpoint_digest=cli["_desk_digest"](expected))
    if "before_stopped_recovery" in saved:
        saved["before_stopped_recovery"](resumed)
    frozen = _handoff_files(lane)
    frames = feed.frames.copy()
    history = lane / "venue-tape.jsonl.market-journal"
    assert _snapshot(db, 3) == (stream, marks, events)

    def stopped(epoch):
        status = control()
        assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
        _check_gate(status, active["generation"], saved)
        check_books(status, held=False, batch=True, partial=True, fee_confirmation=True)
        current = strategy(scoped(control, sid))
        assert current["stage"] == "STOPPED" and current["stopped"] and not current["active"]
        assert current["worker_pid"] is None and current["worker_session"] is None and not current["worker_ready"]
        assert current["install_id"] == active["install_id"] and current["resume_verified"] == entry["resume_verified"]
        assert current["scoped_stop_command_id"] == saved["pause"]["stop_command_id"]
        if "check_stopped_receipt" in saved:
            other = strategy(scoped(control, saved["sibling"]["strategy_id"]))
            saved["check_stopped_receipt"](current, other, checkpoint, epoch)
        verify_sibling(control, saved)
        audit_use(lane, launched, receipt)
        _withheld(lane, saved)
        assert read(registry) == committed and _handoff_files(lane) == frozen
        return status

    for epoch in (4, 5):
        prior = history.read_bytes()
        assert market_images(lane)[-1]["seq"] == len(frames)
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3)
        cutoff = statement["cutoff_ns"]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            next_feed = TradeFeed(lane, stack)
            children = stack.enter_context(peers(lane, PEERS, restart_owner(lane, saved, epoch), service_config=path))
            next_feed.connect(stack)
            snapshot = control()
            diagnostic = read(lane / "service-status.recovery.json")
            print("Replacement status", {k: snapshot.get(k) for k in (
                "restore_epoch", "restore_durable_prefix", "live_durable_prefix", "economic_restore_complete",
                "gateway_stopped", "stopped", "send_control", "fills", "open_orders", "fixture_books",
                "gateway_attempted", "gateway_sent", "gateway_in_flight")}, flush=True)
            print("Replacement reconciliation", {k: diagnostic.get(k) for k in (
                "status", "reason", "error", "paper_terminal_coverage", "terminal_witnesses", "paper_zero_prefix_order",
                "witness_differences",
                "reconciled_in_memory", "recovery_proof", "verified_epoch_ends", "account_authority")}, flush=True)
            if not snapshot["economic_restore_complete"]:
                with closing(db.cursor()) as diagnostic_cursor:
                    diagnostic_cursor.execute("""
                        SELECT s.epoch, s.durable_prefix, COUNT(e.sequence)
                          FROM myrmeon_journal.journal_streams s
                          LEFT JOIN myrmeon_journal.journal_events e USING (stream_id, epoch)
                         WHERE s.stream_id = %s GROUP BY s.epoch, s.durable_prefix ORDER BY s.epoch
                    """, (stream,))
                    print("Replacement SQL", diagnostic_cursor.fetchall(), flush=True)
            initial = stopped(epoch)
            writer = initial["writer_instance_id"]
            assert writer and writer not in writers
            writers.add(writer)
            observe_paused_owner(lane, statement, initial)
            report = read(lane / "service-status.recovery.json")
            # Three real simulator terminals cannot cover the fourth local-only
            # order. A release in the Journal is not a native execution report.
            assert report["terminal_witnesses"] == 3 and report["paper_terminal_coverage"] is False
            assert report["paper_zero_prefix_order"] == saved["zero_events"][1]["order_ref"]
            assert report["verified_epoch_ends"] == [
                dict(epoch=e, sequence=n, event_id=events[n - 1]["event_id"]) for e, n in reversed(marks[-2:])]
            until(lambda: control()["live_durable_prefix"] == len(events) + 1, "one recovery statement")
            expected = _account_only(db, stream, epoch, marks, events, statement)
            verify_confirmation(saved, statement, expected[1], epoch)
            assert control(*launched) == receipt and read(registry) == committed
            retry(lane, control, saved, initial, report, launched, committed, registry,
                  fresh=True, reason="zero-ack")
            next_feed.send(b"\n".join(frames) + b"\n")
            next_feed.last_update = json.loads(frames[-1])["u"]
            quote = next_feed.update(1, str(50 + epoch))
            frames.append(json.dumps(quote).encode("ascii"))
            until(lambda: control()["last_cut_sequence"] == len(frames), "post-crash Reader book")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames), "post-crash execution book")
            latest = market_images(lane)[-1]
            assert latest["trade_prefix"] == 4 and latest["bids"][0] == dict(price="100.5", qty=quote["b"][0][1])
            assets = cli["native"]("myrmeon-control", "history", lane.resolve(), active["install_id"],
                                   "assets", "0", "10")
            assert assets["mode"] == "PAPER" and assets["source"] == "journal"
            assert assets["status"] == "HISTORICAL" and assets["durable_prefix"] == len(events) + 1
            assert assets["data"]["balances"] == [
                dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="198.899", reserved="0")]
            check_fee_sibling_history(lane, saved, len(events) + 1)
            assert stopped(epoch)["writer_instance_id"] == writer
        journal = history.read_bytes()
        assert journal.startswith(prior) and journal.endswith(b"\n")
        added = list(_chain(journal))[len(prior.splitlines()):]
        assert added and added[-1][0] == latest
        assert all(row["kind"] == "MARKET" and row["trade_prefix"] == 4 for row, _ in added)
        assert _account_only(db, stream, epoch, marks, events, statement) == expected
        assert _handoff_files(lane) == frozen and read(registry) == committed
        _withheld(lane, saved)
        marks, events = expected
        if epoch == 4 and "receive_while_detached" in saved:
            assert children and all(child.poll() is not None for child in children.values())
            private = resumed / "private-state.json"
            assert frozen[private] == private.read_bytes()
            result = saved["receive_while_detached"](private, expected)
            assert result == private.read_bytes()
            frozen[private] = result
            checkpoint = read(private)
            assert _handoff_files(lane) == frozen and read(registry) == committed
            assert _snapshot(db, epoch) == (stream, marks, events)
            _withheld(lane, saved)
        print("PASS interrupted ACK replacement", epoch, marks, "three venue terminals, one unsent order,",
              "four fills, one delayed debit, target 1 BTC + 198.899 USDT, sibling 1 BTC + 98.899 USDT,",
              "no new decision, send or grant after a fresh 100.5 bid", flush=True)
