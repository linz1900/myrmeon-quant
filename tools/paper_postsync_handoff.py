"""Same-Service PAPER Worker handoff at the synced, undelivered refusal."""
from hashlib import sha256
import json

from check_prepared_paper_once import terminate_owned_worker, until
from check_strategy_paper import EXE, cli, read
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot
from paper_pause_witness import _canonical
from paper_pending_replacement import save_new


def replace_twice(lane, db, control, saved, active, previous, evidence):
    binary = lane.parent / ("myrmeon-strategy-worker" + EXE)
    assert lane.name == "prepared" and lane.parent.name.startswith("shared-paper-")
    assert binary.is_file() and read(lane / "service.json")["mode"] == "PAPER"
    path = saved["path"].parent / "resume-3" / "private-state.json"
    assert previous == read(path) and previous["resume"]["input_cursor"] == 7
    approvals = (lane / "approvals.json").read_bytes()
    journal = _snapshot(db, 3)
    assert journal[-1][-4:] == saved["zero_events"]
    assert journal[-1][-1]["sequence"] == 30
    seen = {active["worker_session"]}
    empty = cli["_desk_digest"](dict(schema="myrmeon-worker-pending-identity/1", pending_decisions={}))

    for attempt, count in ((1, 1), (2, 0)):
        terminate_owned_worker(lane, binary, lambda: strategy(control), active, previous, None)
        if attempt == 1:
            # Release the terminated session's writer and verifier only. The SQL
            # ACK stays withheld through both Worker exits and the Service cut.
            for gate in ("fixture-release-postsync", "fixture-release-pending"):
                (lane / gate).touch(exist_ok=False)

        def recovered():
            row = strategy(control)
            event = row.get("worker_recovery") or {}
            assert event.get("phase") != "BLOCKED", event
            if (event.get("phase") == "PROGRESS_CONFIRMED" and row["active"] and row["worker_ready"]
                    and event["old_pid"] == active["worker_pid"] and row["worker_session"] not in seen):
                return row

        row = until(recovered, "replacement progress after refusal")
        event = row["worker_recovery"]
        session = row["worker_session"]
        assert session and row["worker_pid"] == event["new_pid"] != event["old_pid"]
        assert event["old_session"] == active["worker_session"] and row["stage"] == "ACTIVE"
        assert all(row[k] == active[k] for k in ("strategy_id", "manifest_digest", "generation", "install_id"))
        seen.add(session)
        proof = event["proof"]
        ready = read(path.with_name("ready.json"))
        restore = ready["restore"]
        assert ready["pid"] == event["new_pid"] and restore["outcome"] == "EQUIVALENT_RESTORE"
        assert restore["checkpoint_input_cursor"] == 8 - count
        assert restore["replayed_input_cursor"] == proof["input_cursor"] == 8
        assert restore["replayed_inputs"] == restore["original_receipts_applied"] == count
        assert restore["last_decision_key"] == previous["resume"]["last_decision_key"]
        assert proof["worker_session"] == session and proof["accepted_cursor"] == ready["core_accepted_cursor"] == 28
        raw = path.read_bytes()
        state = json.loads(raw)
        assert sha256(raw).hexdigest() == proof["file_digest"]
        assert proof["checkpoint_generation"] == state["checkpoint_generation"] > previous["checkpoint_generation"]
        assert proof["state_digest"] == state["state_digest"]
        resume = dict(previous["resume"], input_cursor=8, owner_session=session,
                      pending_decisions={}, pending_digest=empty)
        expected = dict(previous, resume=resume, checkpoint_generation=proof["checkpoint_generation"])
        del expected["checkpoint_digest"]
        assert state == dict(expected, checkpoint_digest=cli["_desk_digest"](expected))
        assert not state["resume"]["clean_close"] and state["account"]["economic_revision"] == 25
        assert _snapshot(db, 3) == journal and (lane / "approvals.json").read_bytes() == approvals
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        assert not (lane / "fixture-release-zero-ack").exists() and not (lane / "zero-ack-applied.json").exists()
        save_new(evidence / f"replacement-{attempt}.json", raw)
        save_new(evidence / f"progress-{attempt}.json", _canonical(dict(
            recovery=event, original_receipts=restore["original_receipts_applied"],
            start=restore["checkpoint_input_cursor"], end=restore["replayed_input_cursor"],
            replayed=restore["replayed_inputs"], outcome=restore["outcome"])))
        print("PASS Worker", attempt, "input", 8 - count, "to 8, originals", count,
              "session", event["old_session"], session, "generation", proof["checkpoint_generation"],
              "accepted 28, economic 25, SQL 30, ACK withheld, unchanged tape and approvals", flush=True)
        active, previous = row, state
    return previous


def earlier_images(lane, saved, evidence, visits):
    """Exercise a sealed rollback only on this disposable installation with the owners gone."""
    def before(resumed):
        assert lane == resumed.parents[2] and lane.parent.name.startswith("shared-paper-")
        path = resumed / "private-state.json"
        closed = path.read_bytes()
        assert json.loads(closed)["resume"] == read(evidence / "pending.json")["resume"]
        save_new(evidence / "closed.json", closed)
        path.rename(resumed / "prior-closed.json")
        save_new(path, (evidence / "opening.json").read_bytes())

    def between(path, journal):
        assert visits == {4} and path.read_bytes() == (evidence / "opening.json").read_bytes()
        assert journal[-1][-1]["sequence"] == 31
        path.rename(path.with_name("prior-opening.json"))
        accepted = (evidence / "accepted.json").read_bytes()
        save_new(path, accepted)
        return accepted

    def check(row, sibling, _, epoch):
        assert "receipt_recovery" not in sibling and row["stage"] == "STOPPED"
        image = read(evidence / ("opening.json" if epoch == 4 else "accepted.json"))
        assert image["resume"]["pending_decisions"] == {}
        held = read(evidence / "postsync-held.json")
        end = read(evidence / "witness.json")["events"][-1]
        expected = dict(schema="myrmeon-paper-receipt-recovery/1", status="BLOCKED", delivery="UNKNOWN",
                        reason="DURABLE_INPUT_AHEAD_OF_CHECKPOINT", service_epoch=3,
                        input_cursor=image["resume"]["input_cursor"], accepted_cursor=image["accepted_cursor"],
                        journal_accepted_cursor=28, economic_cursor=30, economic_event_id=end["event_id"],
                        pending_decisions=0, delivered_receipt_cursor=None, send_authority=False,
                        observed_input_cursor=8, observed_frame_digest=held["digest"],
                        observed_receipt_key=held["frame"]["receipt"]["decision_key"])
        assert (expected["input_cursor"], expected["accepted_cursor"]) == ((4, 16) if epoch == 4 else (6, 28))
        assert row.get("receipt_recovery") == expected, (row.get("receipt_recovery"), expected)
        if epoch not in visits:
            print("PASS stopped Service", epoch, expected, flush=True)
        visits.add(epoch)

    saved["before_stopped_recovery"] = before
    saved["receive_while_detached"] = between
    saved["check_stopped_receipt"] = check


def stopped_check(evidence, consumed, torn=False):
    """Compare native read-only status with the independent pre-socket capture."""
    seen = set()

    def check(row, sibling, state, epoch):
        assert epoch in (4, 5) and "receipt_recovery" not in sibling
        assert row["stage"] == "STOPPED" and row["worker_pid"] is None
        resume = state["resume"]
        if consumed:
            assert "receipt_recovery" not in row and not resume["pending_decisions"]
            result = "no outstanding receipt"
        else:
            held = read(evidence / "postsync-held.json")
            refusal = read(evidence / "zero-ack-refusal.json")
            end = read(evidence / "witness.json")["events"][-1]
            key = cli["_desk_digest"](refusal["proposal"]["decision_key"])
            payload = refusal["proposal"]["payload_digest"]
            assert resume["pending_decisions"] == {key: payload}
            assert held["frame"]["receipt"]["decision_key"] == key
            assert held["owner_session"] == resume["owner_session"]
            assert held["frame"]["worker_input_cursor"] == resume["input_cursor"] + 1 == 8
            expected = dict(schema="myrmeon-paper-receipt-recovery/1",
                            status="BLOCKED", reason="PENDING_REFUSAL_ORIGINAL_REQUIRED",
                            delivery="UNKNOWN", service_epoch=3, owner_session=held["owner_session"],
                            decision_key=key, checkpoint_payload_digest=payload,
                            observed_code="RESUME_UNSENT_COMMIT_PENDING", observed_frame_digest=held["digest"],
                            observed_input_cursor=8, accepted_cursor=28, input_cursor=7, pending_decisions=1,
                            last_decision_key=resume["last_decision_key"], economic_cursor=30,
                            economic_event_id=end["event_id"], worker_economic_cursor=None,
                            delivered_receipt_cursor=None, send_authority=False)
            if torn:
                expected["reason"] = "PENDING_RECEIPT_SUFFIX_UNVERIFIED"
                for name in ("decision_key", "checkpoint_payload_digest", "observed_code",
                             "observed_input_cursor", "observed_frame_digest"):
                    del expected[name]
            assert row.get("receipt_recovery") == expected, (row.get("receipt_recovery"), expected)
            result = expected["reason"]
        if epoch not in seen:
            print("PASS stopped observation", epoch, result, "no sibling receipt", flush=True)
            seen.add(epoch)
    return check


def verify_retirement(lane, evidence, retained, path):
    # The original suffix must remain available in the independent capture.
    # The acknowledged live file is eligible for eviction only after catch-up.
    for file, data in retained.items():
        assert (evidence / file.name).read_bytes() == data
        if file.suffix == ".mws":
            assert not file.exists() and file.parent == path.parent / "input-suffix"
        else:
            assert file.read_bytes() == data
    assert not list((path.parent / "input-suffix").glob("*.mws"))
    assert read(path.parent / "input-suffix/suffix-meta.json")["flushed_cursor"] == 8
    assert (lane / "fixture-release-postsync").is_file() and not (lane / "fixture-release-zero-ack").exists()
    assert read(path)["resume"] == read(evidence / "replacement-2.json")["resume"]
