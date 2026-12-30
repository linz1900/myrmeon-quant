"""Positive and negative managed restoration cases for the disposable PAPER lane."""
import hashlib
import time

from check_strategy_paper import cli, read, save


STOP = "paper-final-before-restart"


def strategy(control):
    row, = control("strategy-status")["strategies"]
    return row


def last_accepted(db, first):
    cursor = db.cursor()
    try:
        cursor.execute("""
            SELECT e.sequence, e.payload->'payload'->'receipt', s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.event_type = 'DECISION_ACCEPTED'
             ORDER BY e.epoch, e.sequence
        """)
        rows = cursor.fetchall()
    finally:
        cursor.close()
    assert rows and rows[0][1] == first
    prior = 0
    for seq, receipt, durable in rows:
        assert prior < seq <= receipt["accepted_cursor"] <= durable
        if prior:
            assert not receipt["order_refs"]
        prior = receipt["accepted_cursor"]
    return rows[-1][1]


def stop_after_receipt(lane, control, receipt, until, db):
    row = strategy(control)
    assert row["active"] and row["worker_ready"] and row["worker_pid"]
    reply = control("stop", None, "--strategy", row["strategy_id"],
                    "--command-id", STOP, "--reason", "fixture-clean-restore")
    assert reply["status"] == "STOPPED" and reply["durable_ack"] and reply["strategy_stopped"], reply
    assert reply["final_stop"] and not reply["gateway_stopped"], reply

    def complete():
        current = strategy(control)
        return current if current.get("clean_completion") and current["worker_pid"] is None else None

    stopped = until(complete, "final checkpoint and successful Worker exit")
    assert stopped["stopped"] and not stopped["active"] and not stopped["worker_ready"]
    assert stopped["scoped_stop_command_id"] == STOP and stopped["cross_service_restore_allowed"]
    path, = lane.rglob("final-stop-proof.json")
    proof = read(path)
    seal = proof.pop("seal")
    assert cli["_desk_digest"](proof) == seal == stopped["final_stop_proof_digest"]
    assert proof["service_epoch"] == 1 and proof["owner_session"] == row["worker_session"]
    latest = last_accepted(db, receipt)
    assert proof["accepted_cursor"] == latest["accepted_cursor"] >= receipt["accepted_cursor"] > 0
    assert proof["checkpoint_input_cursor"] == proof["input_cursor"] > 0
    assert proof["checkpoint_accepted_cursor"] == proof["accepted_cursor"]
    assert proof["clean_close"] and proof["states"]["command_id"] == STOP
    assert all(proof["states"][k] for k in ("stop_effective", "durable_stop_ack", "worker_final_completion",
                                          "process_exit", "clean_completion", "cross_service_restore_allowed"))
    state = path.with_name("private-state.json")
    assert hashlib.sha256(state.read_bytes()).hexdigest() == proof["checkpoint_file_digest"]
    assert read(state)["resume"]["last_decision_key"] == latest["decision_key"]
    print("PASS sealed final Worker exit", row["worker_pid"], proof["input_cursor"], proof["accepted_cursor"], flush=True)
    return dict(proof, seal=seal), path, state


def restore_after_restarts(lane, control, previous, until, expected_epoch, prior_launch):
    proof, path, state = previous
    current = control()
    generation = current["auth_generation"]
    epoch = current["restore_epoch"]
    assert epoch == expected_epoch and current["economic_restore_complete"] and current["send_control"] == "AWAITING_SEND_GRANT"
    row = strategy(control)
    assert row["stopped"] and row["worker_pid"] is None and row["scoped_stop_command_id"] == STOP
    assert row["final_stop_proof_digest"] == proof["seal"]
    if prior_launch:
        previous_args, previous_reply = prior_launch
        assert previous_reply["service_epoch"] == epoch - 1
        assert control(*previous_args) == previous_reply
        assert strategy(control)["worker_pid"] is None
    approvals = lane / "approvals.json"
    doc = read(approvals)
    original, = [a for a in doc["approvals"] if a["action"] == "submit_strategy_plan"]
    assert original["mode"] == "PAPER" and original["action"] == "submit_strategy_plan"

    def request(cmd, **changes):
        cmd = f"{cmd}-{epoch}"
        spec = dict(schema="myrmeon-clean-strategy-restore-request/1", control_protocol="myrmeon-strategy-control/1",
                    lifecycle_command_id=cmd, expected_auth_generation=generation, service_epoch=epoch,
                    strategy_id=proof["strategy"], manifest_digest=proof["manifest_digest"],
                    program_digest=proof["program_digest"], final_stop_proof_digest=proof["seal"],
                    stop_command_id=STOP)
        spec.update(changes)
        ref = "fixture-" + cmd
        grant = dict(original["deadline_authorization"], authorization_ref=ref, auth_generation=generation)
        approval = dict(original, approval_ref=ref, approved_by="disposable-paper-owner", scope="restore",
                        action="restore_clean_strategy", digest=cli["_desk_digest"](spec),
                        expires_at_ns=time.time_ns() + 90_000_000_000, deadline_authorization=grant)
        doc["approvals"].append(approval)
        save(approvals, doc)
        return ("restore-clean-strategy", spec, "--strategy", proof["strategy"], "--command-id", cmd,
                "--approval", ref, "--expected-generation", str(generation))

    for args, reason in [
            (request("restore-stale-epoch", service_epoch=epoch-1), "CLEAN_RESTORE_APPROVAL_REJECTED"),
            (request("restore-other-proof", final_stop_proof_digest="0"*64), "CLEAN_RESTORE_PROOF_IDENTITY_MISMATCH"),
            (request("restore-other-stop", stop_command_id="stale-stop"), "CLEAN_RESTORE_PROOF_IDENTITY_MISMATCH")]:
        denied = control(*args)
        assert denied["status"] == "REJECTED" and denied["reason"] == reason, denied
        assert strategy(control)["worker_pid"] is None
    args = request("restore-current")
    launched = control(*args)
    assert launched["status"] == "RESTORE_LAUNCHED" and launched["service_epoch"] == epoch, launched
    assert control(*args) == launched

    def attached():
        live = strategy(control)
        if live["worker_ready"]:
            return live
        if live["worker_pid"] is None:
            raise AssertionError(("restore worker disappeared", live["stage"], read(path.with_name("ready.json")).get("restore")))
    restored = until(attached, "authenticated clean restore")
    verified = restored["clean_restore_verified"]
    assert restored["stage"] == "RESTORED_CLEAN" and restored["stopped"] and not restored["active"]
    assert restored["clean_restore_epoch"] == epoch and restored["worker_session"] and restored["worker_pid"]
    for key in ("input_cursor", "accepted_cursor", "pending_digest", "receipt_digest"):
        assert verified[key] == proof[key], key
    def confirmed():
        ready = read(path.with_name("ready.json"))
        return ready if ready.get("pid") == restored["worker_pid"] else None

    ready = until(confirmed, "restored Worker readiness file")
    assert ready["pid"] == restored["worker_pid"] and ready["restore"]["outcome"] == "EQUIVALENT_RESTORE"
    assert ready["core_accepted_cursor"] == proof["accepted_cursor"]
    # Use the actual inspection approval against the separate restart command.
    # This fixture has no independent account witness.
    start = control("start-recovered-paper", None, "--strategy", proof["strategy"],
                    "--command-id", f"start-inspection-{epoch}", "--approval", args[args.index("--approval") + 1])
    assert start["status"] == "BLOCKED" and start["reason"] == "INDEPENDENT_ACCOUNT_WITNESS_REQUIRED", start
    after = control()
    assert after["send_control"] == "AWAITING_SEND_GRANT" and after["auth_generation"] == generation
    print("PASS start-recovered-paper blocked", epoch, start["reason"], flush=True)
    assert read(path) == proof and hashlib.sha256(state.read_bytes()).hexdigest() == proof["checkpoint_file_digest"]
    print("PASS authenticated restore", epoch, restored["worker_pid"], verified["input_cursor"],
          verified["accepted_cursor"], "active=false", flush=True)
    return restored, (args, launched)


def lose_restored_owner(owner, attached, previous, db, receipt):
    """The read-only Worker must leave the original STOP image intact even on EOF."""
    import _winapi

    worker = _winapi.OpenProcess(0x100000, False, attached["worker_pid"])
    try:
        assert _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT
        assert owner.poll() is None
        owner.kill()
        assert owner.wait(timeout=5) != 0
        assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
    finally:
        _winapi.CloseHandle(worker)
    proof, path, state = previous
    assert read(path) == proof and hashlib.sha256(state.read_bytes()).hexdigest() == proof["checkpoint_file_digest"]
    assert last_accepted(db, receipt)["accepted_cursor"] == proof["accepted_cursor"]
    print("PASS restored Worker exited on owner loss with original seal and accepted cursor", flush=True)
