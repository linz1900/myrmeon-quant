"""Check the ADR 0061 exclusive boundary on disposable shared PAPER lanes."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

from check_managed_paper_pause import (
    PEERS, PROTOCOL, artifact, deploy, install_and_pause, make_control, observe_paused_owner, verify_paused,
)
from check_prepared_paper_once import peers, until
from check_strategy_paper import EXE, ROOT, cli, read, save
from check_supervised_execution import database
from paper_pause_witness import prepare_witness
from paper_resume_probe import fenced, resume, resume_requests, unchanged


@contextmanager
def fixture(args):
    with tempfile.TemporaryDirectory(prefix="shared-paper-") as directory:
        root = Path(directory)
        with database(root, args.pg_bin.resolve()) as db, patch.dict(
                cli["prepare"].__globals__, binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            yield root, db


def prepare(root, shared, *, callback_fixture=False, fee_confirmation=False, late_fee=False):
    spec = read(ROOT / "release/templates/paper-spot.lane.json")
    spec["service"]["recovery"] = dict(ordinary_paper_restart=True)
    if fee_confirmation:
        assert callback_fixture and shared and spec["service"]["fee_bps"] == 0
        spec["service"]["fee_bps"] = 10
    if late_fee:
        assert fee_confirmation
        # Include the policy in the original delegated lane identity.
        spec["service"]["paper_fee_policy"] = "SPLIT_BUY_TERMINAL_V1"
    if callback_fixture:
        # Keep cold Python startup separate from the deliberate stale-position test.
        # Preserve the refusal on any repeated proposal from an old account.
        assert shared and spec["reader"]["fixture"] == "spot-depth"
        spec["reader"]["interval_ms"] = 750
    if shared:
        spec["managed_strategies"].append("second-paper")
        spec["service"]["allocations"][0]["amount"] = "300"
        spec["service"]["allocations"].append(dict(strategy="second-paper", asset="USDT", amount="200"))
    save(root / "ordinary.json", spec)
    lane = root / "prepared"
    output = cli["prepare"](SimpleNamespace(
        lane=lane, spec=root / "ordinary.json", pg_config=root / "test.json",
        strategy_request=None, delegate_paper_hours=1))
    service = read(lane / "service.json")
    assert service["mode"] == "PAPER" and service["recovery"]["ordinary_paper_restart"]
    assert service["strategy_management"]["managed_strategies"] == spec["managed_strategies"]
    assert service["allocations"] == spec["service"]["allocations"]
    assert not service.get("execution_authorizations") and not service.get("single_contract")
    return lane, make_control(root, lane), dict(output["paper_compose"], action="compose")


def shared_pause(root, db):
    lane, control, source = prepare(root, True)
    with peers(lane, PEERS):
        initial = control()
        generation = initial["auth_generation"]
        rows = {}
        for sid in (source["strategy_id"], "second-paper"):
            def scoped(action, *args):
                if action == "strategy-status":
                    return control(action, None, "--strategy", sid)
                return control(action, *args)

            with artifact(root, dict(source, strategy_id=sid)) as composed:
                rows[sid] = deploy(root, lane, scoped, composed, generation, sibling=bool(rows))
        until(lambda: control()["fills"] == 2, "both Workers settled")
        tape = (lane / "venue-tape.jsonl").read_bytes()
        for sid, row in rows.items():
            command = "pause-" + sid
            req = dict(schema="myrmeon-paper-pause/1", control_protocol=PROTOCOL,
                       lifecycle_command_id=command, expected_auth_generation=generation,
                       service_epoch=initial["restore_epoch"], strategy_id=sid, install_id=row["install_id"],
                       manifest_digest=row["manifest_digest"], program_digest=row["program_digest"],
                       validation_digest=row["validation_digest"])
            reply = control("pause-strategy", req, "--strategy", sid, "--command-id", command,
                            "--expected-generation", str(generation))
            assert reply["status"] == "REJECTED" and reply["reason"] == "PAUSE_LANE_UNAVAILABLE", reply
        after_refusal = control()
        boundary = after_refusal["responsibilities"]["economic_sequence"]
        assert boundary >= after_refusal["live_durable_prefix"]
        accounts = {}
        for sid, row in rows.items():
            config, = lane.rglob(row["validation_digest"] + "/worker.json")
            path = config.with_name("private-state.json")

            def funded():
                try:
                    state = read(path)
                except (FileNotFoundError, PermissionError):
                    return None
                if state["accepted_cursor"] > boundary and state["account"]["base_free"] == "1":
                    return state

            state = until(funded, "post-refusal funded Worker checkpoint for " + sid)
            assert state["resume"]["owner_session"] == row["worker_session"]
            account = state["account"]
            assert account["position"] == account["projected_position"] == "1"
            accounts[sid] = account["cash_free"]
        assert accounts == {"example-paper": "199", "second-paper": "99"}, accounts
        current = control()
        assert current["gateway_sent"] == current["fills"] == 2 and not current["open_orders"]
        assert current["auth_generation"] == current["gateway_auth_generation"] == generation
        assert not current["stopped"] and not current["gateway_stopped"]
        assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="2")]
        assert not current["responsibilities"]["reserved"]
        assert (lane / "venue-tape.jsonl").read_bytes() == tape and len(tape.splitlines()) == 2
        active = {r["strategy_id"]: r for r in control("strategy-status")["strategies"]}
        assert active.keys() == rows.keys()
        for sid, row in active.items():
            assert row["active"] and row["worker_ready"] and not row["stopped"] and not row.get("pause")
            assert row["worker_session"] == rows[sid]["worker_session"]
            assert row["worker_pid"] == rows[sid]["worker_pid"]
        cur = db.cursor()
        try:
            cur.execute("""
                SELECT e.payload->>'strategy_instance', event_type, count(*)
                  FROM myrmeon_journal.journal_events e
                  JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
                 WHERE e.sequence <= s.durable_prefix AND event_type IN
                       ('ORDER_INSTALLED','ORDER_ACKNOWLEDGED','FILL_APPLIED','ORDER_TERMINAL')
                 GROUP BY 1,2
            """)
            events = {(owner, event): count for owner, event, count in cur.fetchall()}
            assert events == {(sid, event): 1 for sid in rows for event in (
                "ORDER_INSTALLED", "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL")}, events
            cur.execute("""
                SELECT DISTINCT e.payload->>'strategy_instance'
                  FROM myrmeon_journal.journal_events e
                  JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
                 WHERE e.sequence > %s AND e.sequence <= s.durable_prefix AND e.event_type='DECISION_ACCEPTED'
            """, (boundary,))
            assert {sid for (sid,) in cur.fetchall()} == set(rows)
        finally:
            cur.close()
        print("PASS PAUSE_LANE_UNAVAILABLE for both active sessions, one durable fill and 1 BTC each",
              accounts, "post-refusal cursors above", boundary, flush=True)


def resume_boundary(root, db, *, add_sibling):
    lane, control, source = prepare(root, False)
    with artifact(root, source) as composed, peers(lane, PEERS) as running:
        saved = install_and_pause(root, db, lane, control, composed, running["reader"], compare=True)
    cutoff = 0
    writers = {saved["writer"]}
    for epoch in (2, 3):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff)
        cutoff = statement["cutoff_ns"]
        if epoch == 3 and add_sibling:
            # Change only management cardinality, keeping the sealed ledger intact.
            config["strategy_management"]["managed_strategies"].append("second-paper")
        path = lane / f"service-{epoch}.json"
        save(path, config)
        with peers(lane, PEERS, service_config=path):
            status = verify_paused(lane, db, control, saved, epoch)
            observe_paused_owner(lane, statement, status)
            assert status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"], "new market input")
            verify_paused(lane, db, control, saved, epoch)
            if epoch == 3 and not add_sibling:
                resume(lane, db, control, saved, status, until)
                return
            if epoch == 3:
                request, _ = resume_requests(lane, saved, status)
                args = request("resume-current")
                reply = control(*args)
                assert reply["status"] == "REJECTED" and reply["reason"] == "RESUME_RECONCILED_EXCLUSIVE_LANE_REQUIRED", reply
                assert control(*args) == reply
                previous = control()["last_cut_sequence"]
                until(lambda: control()["last_cut_sequence"] > previous, "input after refused resume")
                row = fenced(control, status["auth_generation"])
                assert row["worker_pid"] is None and not row.get("resume_attempt")
                assert not (saved["path"].parent / "resume-3").exists()
                unchanged(lane, db, saved, epoch)
            verify_paused(lane, db, control, saved, epoch)
    print("PASS shared management refused fresh resume twice, no candidate, decision or send", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    with fixture(args) as context:
        shared_pause(*context)
    with fixture(args) as context:
        resume_boundary(*context, add_sibling=True)
    with fixture(args) as context:
        resume_boundary(*context, add_sibling=False)
