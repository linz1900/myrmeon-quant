"""Read-only checks after the clean fee-bearing shared PAPER sale.

Two ordinary loopback owners receive the recorded market frames and one new
bid each. The only expected Journal append per owner is its account statement.
No new lifecycle command, approval or recovery grant is issued here.
"""
from contextlib import ExitStack
import json

from check_managed_paper_pause import PEERS, observe_paused_owner
from check_prepared_paper_once import peers, until
from check_shared_paper_resume import audit_use, verify_sibling
from check_strategy_paper import cli, read, save
from paper_first_fee import fact_from_trade, hold_from_events, restart_owner, verify_history
from paper_inflight_journal import _snapshot
from paper_pause_overlap import _handoff_files
from paper_pause_witness import _chain, _fee_confirmation, prepare_witness
from paper_paused_fills import check_closed
from paper_resume_probe import market_images
from paper_resume_trade import (TradeFeed, check_closed_history, check_execution,
                                check_fee_sibling_history, trade_events)


class FeeTradeFeed(TradeFeed):
    """Retain the actual refresh and optional NO_ORDER frames, including their times."""

    def __init__(self, lane, stack):
        super().__init__(lane, stack)
        self.frames = []

    def send(self, data):
        super().send(data)
        self.frames.extend(line for line in data.splitlines() if line.strip())


def _frozen(lane, saved, launched, receipt):
    pause = saved["pause"]
    proof = saved["path"]
    resumed = proof.parent / "resume-3"
    assert set(lane.rglob("resume-*")) == {resumed}
    files = _handoff_files(lane)
    assert files[proof] == saved["proof_bytes"]
    assert files[proof.with_name("private-state.json")] == saved["state_bytes"]
    assert all(files[path] == data for path, data in saved["sibling_files"].items())
    assert resumed / proof.name in files and resumed / "private-state.json" in files
    names = ["approvals.json", "service-status.paper-registry.json", "venue-tape.jsonl"]
    if saved.get("first_fee"):
        names.extend(["fixture-first-fee", "first-fee-hold.json"])
    for name in names:
        path = lane / name
        files[path] = path.read_bytes()
    req = launched[1]
    assert req["service_epoch"] == 3 and req["pause_seal"] == pause["seal"]
    assert receipt["status"] == "RESUME_LAUNCHED"
    audit_use(lane, launched, receipt)
    approvals = json.loads(files[lane / "approvals.json"])["approvals"]
    refs = {launched[launched.index("--approval") + 1]: ("resume", "resume_paused_strategy"),
            req["gateway_approval_ref"]: ("gateway", "resume_shared_paper_strategy")}
    for ref, pair in refs.items():
        row, = [a for a in approvals if a["approval_ref"] == ref]
        assert row["mode"] == "PAPER" and (row["scope"], row["action"]) == pair
        assert row["digest"] == cli["_desk_digest"](req)
        assert row["deadline_authorization"]["auth_generation"] == req["target_auth_generation"]
    return files


def _stopped(control, saved, final, epoch, generation):
    status = control()
    assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
    assert status["stopped"] and status["gateway_stopped"] and status["send_control"] == "AWAITING_SEND_GRANT"
    assert status["auth_generation"] == status["gateway_auth_generation"] == generation
    assert status["gateway_sent"] == status["gateway_attempted"] == status["gateway_in_flight"] == 0
    assert status["fills"] == 5 and status["open_orders"] == 0
    book = status["responsibilities"]
    assert not book["reserved"] and not book["settlement_pending"]
    assert book["positions"] == [dict(asset="BTC", quantity="1")]
    rows = control("strategy-status")["strategies"]
    assert len(rows) == 2 and {row["strategy_id"] for row in rows} == set(status["stopped_strategies"]) == {
        "example-paper", "second-paper"}
    for row in rows:
        assert row["stage"] == "STOPPED" and row["stopped"] and row["clean_completion"]
        assert row["worker_pid"] is None and row["worker_session"] is None
        assert not row["active"] and not row["worker_ready"]
    target, = [r for r in rows if r["strategy_id"] == "example-paper"]
    for key in ("install_id", "scoped_stop_command_id", "final_stop_proof_digest", "order_timeline"):
        assert target[key] == final[key], key
    verify_sibling(control, saved)
    return status


def _history(lane, saved, final, prefix):
    check_closed_history(lane, final, prefix, "0", "299.2985")
    check_fee_sibling_history(lane, saved, prefix)


def _account_only(db, stream, epoch, marks, events, statement):
    current, heads, rows = _snapshot(db, epoch)
    assert current == stream and heads == marks + [[epoch, len(events) + 1]]
    assert rows[:len(events)] == events
    observation, = rows[len(events):]
    assert observation["stream_epoch"] == epoch and observation["type"] == "RECOVERY_OBSERVED"
    assert all(observation[k] is None for k in ("order_ref", "attempt_ref", "fill_ref"))
    assert observation["financial_revision"] == events[-1]["financial_revision"] + 1
    assert observation["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
    return heads, rows


def verify_fee_sale_restarts(lane, db, control, saved, writers, cutoff, reader, feed, final,
                             launched, receipt, stream, marks, events):
    assert saved["fee_confirmation"] and saved["partial"] and saved["buys"] == 3 and saved["buy_fills"] == 4
    assert stream == saved["pause"]["book"]["stream_id"] and _snapshot(db, 3) == (stream, marks, events)
    assert final["scoped_stop_command_id"] == "resume-current-stop" and final["clean_completion"]
    generation = launched[1]["target_auth_generation"]
    sale, = [e["payload"] for e in events if e["stream_epoch"] == 3
             and e["type"] == "DECISION_ACCEPTED" and e["payload"]["orders"]]
    check_execution(lane, trade_events(db, stream, include_acks=True), saved, sale, generation)
    frozen = _frozen(lane, saved, launched, receipt)
    trades = list(_chain(frozen[lane / "venue-tape.jsonl"]))
    assert len(trades) == 5 and trades[-1][0]["side"] == "SELL"
    first_fee = saved.get("first_fee", False)
    recovered = [e for e in events if e["type"] == "RECOVERY_OBSERVED"]
    assert [e["stream_epoch"] for e in recovered] == [2, 2, 3]
    charge, *accounts = [e["payload"] for e in recovered]
    assert accounts[-1]["witness"]["cutoff_ns"] == cutoff
    if first_fee:
        t3 = trades[2][0]
        fee = fact_from_trade(hold_from_events(events, t3), t3)
        verify_history(events, fee, accounts[-1]["witness"], 3)
    else:
        fee = _fee_confirmation(trades[2][0])
        assert charge["disposition"] == "ACCOUNT_SETTLEMENT" and charge["settlement"] == fee
        assert all(a["disposition"] == "ACCOUNT_DIFFERENCES" and not a["differences"]
                   and a["witness"]["settlements"] == [fee, fee] for a in accounts)
    frames = feed.frames.copy()
    assert [json.loads(line) for line in frames[-2:]] == [feed.sale, feed.followup]
    history = lane / "venue-tape.jsonl.market-journal"

    for epoch in (4, 5):
        prior = history.read_bytes()
        assert market_images(lane)[-1]["seq"] == len(frames)
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3, resumed_sale=True)
        cutoff = statement["cutoff_ns"]
        assert statement["settlements"] == ([] if first_fee else [fee, fee]) and statement["positions"] == []
        if first_fee:
            assert statement["paper_first_fees"] == [fee, fee]
        assert statement["balances"] == [dict(asset="BTC", free="1", locked="0"),
                                         dict(asset="USDT", free="398.1975", locked="0")]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            next_feed = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, restart_owner(lane, saved, epoch), service_config=path))
            next_feed.connect(stack)
            initial = _stopped(control, saved, final, epoch, generation)
            writer = initial["writer_instance_id"]
            assert writer and writer not in writers
            writers.add(writer)
            observe_paused_owner(lane, statement, initial)
            report = read(lane / "service-status.recovery.json")
            assert report["paper_terminal_coverage"] is True and report["terminal_witnesses"] == 4
            assert report["verified_epoch_ends"] == [
                dict(epoch=e, sequence=n, event_id=events[n - 1]["event_id"]) for e, n in reversed(marks[-2:])]
            until(lambda: control()["live_durable_prefix"] >= len(events) + 1, "post-sale account observation")
            expected = _account_only(db, stream, epoch, marks, events, statement)
            assert _frozen(lane, saved, launched, receipt) == frozen
            next_feed.send(b"\n".join(frames) + b"\n")
            next_feed.last_update = json.loads(frames[-1])["u"]
            extra = next_feed.update(1, str(50 + epoch))
            frames.append(json.dumps(extra).encode("ascii"))
            until(lambda: control()["last_cut_sequence"] == len(frames), "new post-sale Reader input")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames), "new post-sale venue input")
            latest = market_images(lane)[-1]
            assert latest["instrument"] == "BTCUSDT" and latest["bids"][0] == dict(price="100.5", qty=extra["b"][0][1])
            assert latest["trade_prefix"] == 5 and latest["trade_digest"] == trades[-1][1]
            _history(lane, saved, final, len(events) + 1)
            assert _stopped(control, saved, final, epoch, generation)["writer_instance_id"] == writer
        observed = history.read_bytes()
        assert observed.startswith(prior) and observed.endswith(b"\n")
        appended = list(_chain(observed))[len(prior.splitlines()):]
        assert appended and appended[-1][0] == latest
        assert all(m["kind"] == "MARKET" and m["trade_prefix"] == 5 and m["trade_digest"] == trades[-1][1]
                   for m, _ in appended)
        assert _frozen(lane, saved, launched, receipt) == frozen
        assert _account_only(db, stream, epoch, marks, events, statement) == expected
        marks, events = expected
        if first_fee:
            verify_history(events, fee, statement, epoch)
        if saved.get("builtin_snapshot"):
            from paper_snapshot import check_flat
            check_flat(saved)
        else:
            check_closed(saved, events, sold=True)
        print("PASS controlled first-fee sale restart" if first_fee else "PASS ordinary fee sale restart",
              epoch, marks, "5 fills, 4 terminals,", "1 t3 debit," if first_fee else "1 t3 fee confirmation,",
              "1 fresh statement, 299.2985 USDT target, sibling 1 BTC + 98.899 USDT,",
              "unchanged approvals and files, stopped Workers, zero new decisions or sends", flush=True)
