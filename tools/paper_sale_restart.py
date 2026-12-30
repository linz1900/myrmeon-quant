"""Verify two stopped ordinary owners after a shared sale and lost Worker receipt."""
from contextlib import ExitStack
import json

from check_managed_paper_pause import PEERS, observe_paused_owner
from check_prepared_paper_once import peers, until
from check_strategy_paper import cli, read, save
from paper_inflight_journal import _snapshot
from paper_pause_witness import prepare_witness
from paper_resume_probe import market_images
from paper_resume_trade import TradeFeed, check_execution, check_history, settlement_epoch, trade_events


def verify_after_sale(lane, db, control, saved, writers, cutoff, reader, original_feed,
                      final, launched, receipt, verify_sibling, audit_use):
    stream, marks, events = _snapshot(db, 3)
    assert stream == saved["pause"]["book"]["stream_id"]
    buys = saved["buys"]
    assert buys in (2, 3)
    expected_epochs = [1] + [settlement_epoch(saved) or 1] * (buys - 1) + [3]
    if saved.get("split"):
        assert expected_epochs == [1, 2, 2, 3]
        expected_epochs[1] = 1
    assert [e["stream_epoch"] for e in events if e["type"] == "FILL_APPLIED"] == expected_epochs
    sale, = [e["payload"] for e in events if e["stream_epoch"] == 3
             and e["type"] == "DECISION_ACCEPTED" and e["payload"]["orders"]]
    check_execution(lane, trade_events(db, stream, include_acks=buys == 3), saved, sale, launched[1]["target_auth_generation"])
    registry = lane / "service-status.paper-registry.json"
    audit_use(lane, launched, receipt)
    committed = read(registry)
    assert final["scoped_stop_command_id"] == "resume-current-stop" and final["clean_completion"]
    tape = lane / "venue-tape.jsonl"
    original = tape.read_bytes()
    files = {p: p.read_bytes() for name in ("worker.json", "private-state.json", "final-stop-proof.json")
             for p in lane.rglob(name)}
    resumed = saved["path"].parent / "resume-3"
    assert resumed / saved["path"].name in files
    assert set(lane.rglob("resume-*")) == {resumed}
    frames = (lane / "fixture-depth.jsonl").read_bytes().splitlines()[:original_feed.before]
    for frame in (original_feed.sale, original_feed.followup):
        frames.append(json.dumps(frame).encode("ascii"))

    def stopped(epoch):
        status = control()
        assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
        assert status["auth_generation"] == status["gateway_auth_generation"] == launched[1]["target_auth_generation"]
        assert status["gateway_stopped"] and status["stopped"] and status["gateway_sent"] == 0
        assert status["send_control"] == "AWAITING_SEND_GRANT" and not status["open_orders"]
        assert status["fills"] == buys + 1 and set(status["stopped_strategies"]) == {"example-paper", "second-paper"}
        book = status["responsibilities"]
        assert not book["reserved"] and not book["settlement_pending"]
        assert book["positions"] == [dict(asset="BTC", quantity="1")]
        rows = control("strategy-status")["strategies"]
        assert len(rows) == 2
        for row in rows:
            assert row["stopped"] and row["stage"] == "STOPPED" and row["clean_completion"]
            assert not row["worker_pid"] and not row["worker_ready"] and not row["active"]
        target, = [r for r in rows if r["strategy_id"] == final["strategy_id"]]
        for key in ("install_id", "scoped_stop_command_id", "final_stop_proof_digest", "order_timeline"):
            assert target[key] == final[key], key
        verify_sibling(control, saved)
        return status

    for epoch in (4, 5):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=buys, resumed_sale=True)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [dict(asset="BTC", free="1", locked="0"),
                                         dict(asset="USDT", free="398.5", locked="0")]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            # Use an ordinary Service. Only the earlier receipt loss needs a test owner.
            feed = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, service_config=path))
            feed.connect(stack)
            initial = stopped(epoch)
            assert initial["writer_instance_id"] not in writers
            writers.add(initial["writer_instance_id"])
            observe_paused_owner(lane, statement, initial)
            report = read(lane / "service-status.recovery.json")
            assert report["paper_terminal_coverage"] is True and report["terminal_witnesses"] == buys + 1
            audit_use(lane, launched, receipt)
            prior = registry.read_bytes()
            for name in ("receipts", "used"):
                assert read(registry)[name] == committed[name]
            assert control(*launched) == receipt
            assert registry.read_bytes() == prior
            audit_use(lane, launched, receipt)
            # A distinct command must never inherit the successful reply or
            # launch another Worker using the original pair of references.
            retry = list(launched)
            command = f"reuse-after-sale-{epoch}"
            generation = initial["auth_generation"]
            retry[1] = dict(launched[1], lifecycle_command_id=command,
                            service_epoch=epoch, writer_instance_id=initial["writer_instance_id"],
                            expected_auth_generation=generation, target_auth_generation=generation + 1,
                            account_witness_digest=report["account_witness_digest"])
            retry[retry.index("--command-id") + 1] = command
            retry[retry.index("--expected-generation") + 1] = str(generation)
            denied = control(*retry)
            assert denied["status"] == "REJECTED" and denied["reason"] == "RESUME_PAUSED_OWNER_REQUIRED", denied
            # Lifecycle persists the rejection itself for idempotent retries.
            recorded = read(registry)
            rejection = recorded["receipts"][command]
            assert rejection["reply"] == denied and len(bytes.fromhex(rejection["digest"])) == 32
            expected = json.loads(prior)
            assert command not in expected["receipts"]
            expected["receipts"][command] = rejection
            assert recorded == expected
            committed["receipts"][command] = rejection
            prior = registry.read_bytes()
            assert control(*retry) == denied and registry.read_bytes() == prior
            audit_use(lane, launched, receipt)
            assert stopped(epoch)["writer_instance_id"] == initial["writer_instance_id"]
            print("PASS distinct command with old approvals rejected after STOP", epoch, flush=True)
            # Replay the same prefix including both original SELL signal and follow-up.
            # Add one new bid after the recovered simulator cursor on each restart.
            assert market_images(lane)[-1]["seq"] == len(frames)
            feed.send(b"\n".join(frames) + b"\n")
            feed.last_update = json.loads(frames[-1])["u"]
            extra = feed.update(1, str(48 + epoch))
            frames.append(json.dumps(extra).encode("ascii"))
            until(lambda: control()["last_cut_sequence"] == len(frames), "new input after sale")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames), "new simulator cursor after sale")
            latest = market_images(lane)[-1]
            assert latest["instrument"] == "BTCUSDT" and latest["trade_prefix"] == buys + 1
            assert latest["bids"][0] == dict(price="100.5", qty=extra["b"][0][1])
            assert stopped(epoch)["writer_instance_id"] == initial["writer_instance_id"]
            assert registry.read_bytes() == prior
            check_history(lane, final, read(resumed / "private-state.json"))
            sibling = saved["sibling"]
            history = cli["native"]("myrmeon-control", "history", lane.resolve(), sibling["install_id"],
                                    "assets", "0", "10")
            assert history["source"] == "journal" and history["mode"] == "PAPER" and history["status"] == "HISTORICAL"
            assert all(history[k] == sibling[k] for k in ("strategy_id", "strategy_version", "install_id"))
            assert history["durable_prefix"] >= marks[-1][1] and history["next_offset"] is None
            assert history["data"]["balances"] == [
                dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="99", reserved="0")]
            print("PASS sibling historical ledger", epoch, history["data"]["balances"], flush=True)
        current, heads, rows = _snapshot(db, epoch)
        assert current == stream and heads[:-1] == marks and rows[:len(events)] == events
        suffix = [e["type"] for e in rows[len(events):]]
        assert suffix == ["RECOVERY_OBSERVED"], suffix
        assert tape.read_bytes() == original
        assert set(lane.rglob("resume-*")) == {resumed}
        assert files == {p: p.read_bytes() for name in ("worker.json", "private-state.json", "final-stop-proof.json")
                         for p in lane.rglob(name)}
        print("PASS stopped after resumed sale", epoch, heads,
              "one rejection receipt, unchanged approval use, stopped Workers, no send or repost", flush=True)
        marks, events = heads, rows
