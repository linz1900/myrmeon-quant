"""Interrupt the first recovered PAPER decision before delivery and verify its replay."""
import hashlib

from check_prepared_paper_once import committed_receipt, marker, terminate_owned_worker
from check_strategy_paper import EXE, read
from clean_paper_restore import strategy
from paper_resume_probe import first_decision


def recover_receipt(lane, db, control, saved, until, *, sale=None):
    """Interrupt the authenticated Worker with the exact numbered receipt held by its writer."""
    held = marker(lane, "receipt-held")
    receipt = held["receipt"]
    status = lambda: strategy(control)
    before = status()
    pause = saved["pause"]
    assert before["strategy_id"] == pause["strategy_id"] and before["install_id"] == pause["install_id"]
    if saved.get("buys", 1) in (2, 3):
        assert before["strategy_id"] == "example-paper" and before["install_id"] != saved["sibling"]["install_id"]
    path = saved["path"].parent / "resume-3" / "private-state.json"
    previous = read(path)
    assert before["active"] and before["worker_session"] == held["owner_session"]
    assert previous["resume"]["input_cursor"] < held["worker_input_cursor"]
    assert previous["accepted_cursor"] == pause["accepted_cursor"] < receipt["accepted_cursor"]
    assert not (lane / "fixture-release").exists() and not (lane / "writer-retired.json").exists()
    if sale is None:
        assert not receipt["order_refs"]
    else:
        assert receipt == sale["receipt"] and len(receipt["order_refs"]) == 1
    stream = pause["book"]["stream_id"]
    seq, generation, owner, payload, durable = until(
        lambda: first_decision(db, stream, 3), "durable first resumed decision")
    assert payload["receipt"] == receipt and payload["decision_key"] == receipt["decision_key"]
    assert payload["original_proposal"]["strategy_instance"] == pause["strategy_id"]
    if sale is not None:
        assert payload == sale
    assert receipt["accepted_cursor"] == seq + len(receipt["order_refs"]) <= durable
    assert generation == before["generation"] and owner == pause["strategy_id"]
    worker = lane.parent / ("myrmeon-strategy-worker" + EXE)
    terminate_owned_worker(lane, worker, status, before, previous, held)

    def recovered():
        row = status()
        recovery = row.get("worker_recovery") or {}
        if recovery.get("phase") == "BLOCKED":
            raise AssertionError(recovery)
        if row["active"] and row["worker_session"] != held["owner_session"]:
            return row

    row = until(recovered, "managed recovery of the interrupted resume receipt")
    recovery = row["worker_recovery"]
    assert row["install_id"] == pause["install_id"] and row["strategy_id"] == pause["strategy_id"]
    assert row["generation"] == generation and recovery["old_session"] == held["owner_session"]
    proof = recovery["proof"]
    assert recovery["phase"] == "PROGRESS_CONFIRMED"
    assert recovery["old_pid"] == before["worker_pid"] != recovery["new_pid"] == row["worker_pid"]
    assert proof["worker_session"] == row["worker_session"]
    assert proof["checkpoint_generation"] > previous["checkpoint_generation"]
    assert proof["input_cursor"] >= held["worker_input_cursor"]
    assert proof["accepted_cursor"] == receipt["accepted_cursor"]
    ready = read(path.with_name("ready.json"))
    assert ready["pid"] == row["worker_pid"] and ready["core_accepted_cursor"] == receipt["accepted_cursor"]
    restore = ready["restore"]
    assert restore["outcome"] == "EQUIVALENT_RESTORE" and restore["original_receipts_applied"] >= 1
    assert restore["checkpoint_input_cursor"] < held["worker_input_cursor"] <= restore["replayed_input_cursor"]
    assert restore["last_decision_key"] == receipt["decision_key"]
    if sale is not None:
        # The controlled Reader has sent only the sale input since handoff.
        assert restore["original_receipts_applied"] == 1
        assert row["worker_ready"]
        assert hashlib.sha256(path.read_bytes()).hexdigest() == proof["file_digest"]
        state = read(path)
        assert state["checkpoint_generation"] == proof["checkpoint_generation"]
        assert state["state_digest"] == proof["state_digest"]
        assert state["resume"]["input_cursor"] == proof["input_cursor"]
        print("PASS withheld SELL receipt replayed once, Worker sessions", held["owner_session"],
              row["worker_session"], "accepted", proof["accepted_cursor"], flush=True)
    return row, receipt


def lose_receipt(lane, db, control, saved, until, args, reply):
    row, receipt = recover_receipt(lane, db, control, saved, until)
    seq = receipt["accepted_cursor"]
    from paper_resume_trade import check_execution, trade_events

    stream = saved["pause"]["book"]["stream_id"]
    # The first two receipts with orders can be separated by empty decisions.
    # Wait for a new acceptance in this epoch, then check both original buys.
    def subsequent():
        rows = [r for r in trade_events(db, stream) if r[1] <= r[-1]]
        if any(r[0] == 3 and r[1] > seq and r[3] == "DECISION_ACCEPTED" for r in rows):
            return rows

    events = until(subsequent, "another fresh acceptance after the replacement")
    accepted = [r[5]["receipt"] for r in events if r[3] == "DECISION_ACCEPTED"]
    assert [item for item in accepted if item["decision_key"] == receipt["decision_key"]] == [receipt]
    if saved.get("buys", 1) == 2:
        check_execution(lane, events, saved)
        assert all(p.read_bytes() == data for p, data in saved["sibling_files"].items())
    else:
        assert all(not r["order_refs"] for r in accepted[1:])
        committed_receipt(db, accepted[0])
    assert control(*args) == reply
    assert strategy(control)["worker_session"] == row["worker_session"]
    assert control()["gateway_sent"] == 0
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    assert saved["path"].read_bytes() == saved["proof_bytes"]
    original = saved["path"].with_name("private-state.json")
    assert hashlib.sha256(original.read_bytes()).hexdigest() == read(saved["path"])["checkpoint_file_digest"]
    print("PASS first resumed receipt lost before delivery, original restored exactly once, next accepted",
          seq, accepted[-1]["accepted_cursor"], flush=True)
