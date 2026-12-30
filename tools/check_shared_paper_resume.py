"""Two managed PAPER installations, sibling STOP and separately authorized scoped restart."""
import argparse
from contextlib import closing, ExitStack
from hashlib import sha256
from pathlib import Path
import shutil

from check_managed_paper_pause import (
    PEERS, PROTOCOL, artifact, deploy, observe_paused_owner, request_pause, verify_paused,
)
from check_prepared_paper_once import peers, until
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, cli, read, save
from clean_paper_restore import strategy
from paper_pause_witness import _chain, prepare_witness
from paper_resume_probe import FIRST_CUTS, first_decision, funded_controls, resume, resume_requests, unchanged


def journal_check(db, pause, tape):
    stream = pause["book"]["stream_id"]
    with closing(db.cursor()) as cursor:
        cursor.execute("""
            SELECT e.sequence, e.payload, s.durable_prefix FROM myrmeon_journal.journal_events e
             JOIN myrmeon_journal.journal_streams s USING (stream_id,epoch)
             WHERE e.stream_id=%s AND e.epoch=1 ORDER BY e.sequence
        """, (stream,))
        rows = cursor.fetchall()
    assert all(seq == i <= durable for i, (seq, _, durable) in enumerate(rows, 1))
    assert rows[-1][2] == pause["durable_prefix"] == len(rows)
    trades = {trade["client_order_id"]: trade for trade, _ in _chain(tape)}
    assert len(trades) == 2
    assert rows[pause["durable_prefix"] - 1][1]["event_id"] == pause["durable_digest"]
    assert sum(e["type"] == "ORDER_INSTALLED" for _, e, _ in rows) == 2
    assert sum(e["type"] == "FILL_APPLIED" for _, e, _ in rows) == 2
    for name in ("example-paper", "second-paper"):
        events = [e for _, e, _ in rows if e["strategy_instance"] == name]
        installed, = [e for e in events if e["type"] == "ORDER_INSTALLED"]
        fill, = [e for e in events if e["type"] == "FILL_APPLIED"]
        terminal, = [e for e in events if e["type"] == "ORDER_TERMINAL"]
        assert installed["order_ref"] == fill["order_ref"] == terminal["order_ref"]
        assert installed["sequence"] < fill["sequence"] < terminal["sequence"]
        receipts = [e["payload"]["receipt"] for e in events if e["type"] == "DECISION_ACCEPTED"]
        ref, = receipts[0]["order_refs"]
        assert ref["logical_order_id"] == installed["order_ref"]
        assert ref["client_order_id"] == installed["payload"]["client_order_id"]
        trade = trades.pop(ref["client_order_id"])
        report = fill["payload"]["report"]
        assert trade["side"] == ref["side"] == installed["payload"]["side"] == "BUY"
        for field in ("client_order_id", "venue_order_id", "native_trade_id", "instrument",
                      "price", "qty", "fee_asset", "fee"):
            assert report[field] == trade[field], field
        assert receipts[0]["decision_key"] == installed["payload"]["decision_key"]
        assert all(not r["order_refs"] for r in receipts[1:])
        if name == pause["strategy_id"]:
            latest = receipts[-1]
            assert latest["accepted_cursor"] == pause["accepted_cursor"] <= pause["durable_prefix"]
    assert not trades
    return latest


def scoped(control, name):
    def call(action="status", *args):
        if action == "strategy-status":
            return control(action, None, "--strategy", name)
        return control(action, *args)
    return call


def install_pair(root, db, lane, control, source, reader):
    initial = control()
    generation = initial["auth_generation"]
    primary = source["strategy_id"]
    sibling = "second-paper"
    target, other = scoped(control, primary), scoped(control, sibling)
    rows = {}
    for name, bound in ((primary, target), (sibling, other)):
        with artifact(root, dict(source, strategy_id=name)) as composed:
            rows[name] = deploy(root, lane, bound, composed, generation, sibling=name == sibling)
    until(lambda: control()["fills"] == 2, "settled purchases for both Workers")
    row = rows[primary]
    req = dict(schema="myrmeon-paper-pause/2", control_protocol=PROTOCOL, lifecycle_command_id="active-sibling",
               expected_auth_generation=generation, service_epoch=1, strategy_id=primary,
               install_id=row["install_id"], manifest_digest=row["manifest_digest"],
               program_digest=row["program_digest"], validation_digest=row["validation_digest"])
    denied = control("pause-strategy", req, "--strategy", primary, "--command-id", "active-sibling",
                     "--expected-generation", str(generation))
    assert denied["status"] == "REJECTED" and denied["reason"] == "SHARED_PAPER_LANE_UNAVAILABLE", denied
    assert strategy(target)["active"] and strategy(other)["active"]
    stop = control("stop", None, "--strategy", sibling, "--command-id", "sibling-stop", "--reason", "fixture-sibling")
    assert stop["status"] == "STOPPED" and stop["durable_ack"] and stop["strategy_stopped"], stop
    def sibling_complete():
        current = strategy(other)
        if current.get("clean_completion") and current["worker_pid"] is None:
            return True
        if current["worker_pid"] is None and current.get("final_stop_states"):
            print("SIBLING STOP", current["stage"], current["final_stop_states"], flush=True)
            raise AssertionError("incomplete sibling STOP")
        return False

    until(sibling_complete, "completed sibling STOP")
    second = strategy(other)
    assert second["stage"] == "STOPPED" and second["worker_pid"] is None
    assert second["scoped_stop_command_id"] == "sibling-stop"
    sibling_config, = lane.rglob(rows[sibling]["validation_digest"] + "/worker.json")
    other_state = sibling_config.with_name("private-state.json")
    account = read(other_state)["account"]
    assert account["cash_free"] == "99" and account["base_free"] == "1"
    barrier = control()["responsibilities"]["economic_sequence"]
    config, = lane.rglob(row["validation_digest"] + "/worker.json")
    state = config.with_name("private-state.json")

    def settled():
        try:
            checkpoint = read(state)
        except (FileNotFoundError, PermissionError):
            return None
        if checkpoint["accepted_cursor"] > barrier and not checkpoint["resume"]["pending_decisions"]:
            return checkpoint

    funded = until(settled, "funded decision following sibling STOP")
    assert funded["account"]["cash_free"] == "199" and funded["account"]["base_free"] == "1"
    controls = funded_controls(lane, db, row, funded, until, trade_prefix=2)
    assert reader.poll() is None
    reader.terminate()
    reader.wait(timeout=8)
    until(settled, "quiet terminal checkpoint")
    pause = request_pause(target, row, initial, lane, shared=True)
    assert pause["schema"] == "myrmeon-paper-pause/2"
    binding = pause["shared_lane"]
    assert set(binding) == set(rows) and binding[primary] == dict(quote="300")
    assert binding[sibling]["stop_command_id"] == "sibling-stop" and binding[sibling]["quote"] == "200"
    assert len(bytes.fromhex(binding[sibling]["installation_digest"])) == 32
    path = config.with_name("final-stop-proof.json")
    tape = (lane / "venue-tape.jsonl").read_bytes()
    saved = dict(pause=pause, path=path, proof_bytes=path.read_bytes(), tape=tape,
                 controls=controls, buys=2, journal_check=lambda db, pause: journal_check(db, pause, tape),
                 owner_session=row["worker_session"], writer=initial["writer_instance_id"], sibling=second,
                 sibling_state=other_state,
                 sibling_files={p: p.read_bytes() for p in (other_state, other_state.with_name("final-stop-proof.json"))})
    verify_paused(lane, db, target, saved, 1)
    print("PASS active sibling refused, completed sibling STOP and sealed shared pause", pause["durable_prefix"], flush=True)
    return saved


def verify_sibling(control, saved):
    other = strategy(scoped(control, "second-paper"))
    assert other["stopped"] and not other["active"] and not other["worker_ready"] and other["worker_pid"] is None
    for field in ("install_id", "scoped_stop_command_id", "final_stop_proof_digest", "stage"):
        assert other[field] == saved["sibling"][field], field
    assert all(path.read_bytes() == contents for path, contents in saved["sibling_files"].items())


def audit_use(lane, args, reply):
    registry = read(lane / "service-status.paper-registry.json")
    req = args[1]
    command = req["lifecycle_command_id"]
    worker = args[args.index("--approval") + 1]
    gateway = req["gateway_approval_ref"]
    assert worker != gateway and registry["receipts"][command]["reply"] == reply
    assert {key for key, value in registry["used"].items() if value == command} == {
        sha256(ref.encode()).hexdigest() for ref in (worker, gateway)}


def reject_sibling_changes(lane, db, target, saved, request):
    state = saved["sibling_state"]
    proof = state.with_name("final-stop-proof.json")
    for command, path, replacement, reason in (
            ("missing-proof", proof, None, "SHARED_PAPER_SIBLING_PROOF_MISSING"),
            ("other-proof", proof, saved["proof_bytes"], "SHARED_PAPER_SIBLING_PROOF_MISMATCH"),
            ("other-state", state, saved["path"].with_name("private-state.json").read_bytes(),
             "SHARED_PAPER_SIBLING_CHECKPOINT_MISMATCH")):
        args = request(command)
        original = saved["sibling_files"][path]
        assert original != replacement and path.read_bytes() == original
        try:
            if replacement is None:
                path.unlink()
            else:
                path.write_bytes(replacement)
            reply = target(*args)
            assert reply["status"] == "REJECTED" and reply["reason"] == reason, reply
            assert not strategy(target).get("resume_attempt") and not (saved["path"].parent / "resume-3").exists()
            assert target()["gateway_stopped"] and target()["gateway_sent"] == 0
            unchanged(lane, db, saved, 3)
        finally:
            path.write_bytes(original)
        assert target(*args) == reply
        print("PASS sibling evidence rejection", reason, flush=True)


def exercise(root, db, mode, owner):
    lane, control, source = prepare(root, True)
    trade = mode in ("trade", "receipt", "receipt-restart")
    reader = read(lane / "reader.json") if mode == "receipt-restart" else None
    if trade:
        bid = dict(kind="BEST_BID")
        source["program"]["rules"] = [
            cli["rule"]("open", cli["compare"](bid, "EQ", "100"), "1"),
            cli["rule"]("close", cli["compare"](bid, "EQ", "100.5"), "0"),
        ]
    target = scoped(control, source["strategy_id"])
    with peers(lane, PEERS) as running:
        saved = install_pair(root, db, lane, control, source, running["reader"])
    writers, cutoff = {saved["writer"]}, 0
    saved["audit_use"] = lambda args, reply: audit_use(lane, args, reply)
    saved["stop_sibling"] = mode == "sibling-stop"
    stream = saved["pause"]["book"]["stream_id"]
    for epoch in ((2, 3, 4) if saved["stop_sibling"] else (2, 3)):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=2)
        cutoff = statement["cutoff_ns"]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        if epoch == 3 and mode == "terminal-gap":
            # Keep both venue trades and the genuine statement. Remove the second
            # terminal and its suffix at a valid independent market-journal boundary.
            history = lane / "venue-tape.jsonl.market-journal"
            data = history.read_bytes()
            terminals = [i for i, (row, _) in enumerate(_chain(data)) if row["kind"] == "TERMINAL"]
            assert len(terminals) == 2
            history.write_bytes(b"".join(data.splitlines(keepends=True)[:terminals[1]]))
            assert sum(row["kind"] == "TERMINAL" for row, _ in _chain(history.read_bytes())) == 1
        if epoch == 3 and owner:
            cut = "resume-first" if mode in FIRST_CUTS else "resume-trade-receipt"
            (lane / "fixture-cut").write_text(cut, encoding="ascii")
            if mode == "first-account":
                (lane / "fixture-account-change").touch()
            if mode == "first-typed":
                (lane / "fixture-typed-trigger").touch()
        with ExitStack() as stack:
            feed = None
            if trade and epoch == 3:
                from paper_resume_trade import TradeFeed
                feed = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, owner if epoch == 3 else None, service_config=path))
            if feed:
                feed.connect(stack)
            if epoch == 4:
                after = control()
                assert after["restore_epoch"] == 4 and after["writer_instance_id"] not in writers
                assert after["stopped"] and after["gateway_stopped"] and after["economic_restore_complete"]
                assert after["gateway_sent"] == 0 and after["fills"] == 2
                assert after["send_control"] == "AWAITING_SEND_GRANT", after["send_control"]
                assert set(after["stopped_strategies"]) == {"example-paper", "second-paper"}
                assert control(*launched) == receipt
                audit_use(lane, launched, receipt)
                until(lambda: control()["last_cut_sequence"] > after["last_cut_sequence"], "post-STOP input")
                assert all(not r["active"] and not r["worker_pid"] for r in control("strategy-status")["strategies"])
                assert first_decision(db, stream, 4) is None and (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
                print("PASS sibling STOP, interrupted owner, two durable fences, no launch on replay", flush=True)
                continue
            status = verify_paused(lane, db, target, saved, epoch)
            observe_paused_owner(lane, statement, status)
            assert status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            if feed:
                feed.prime()
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"], "new market input")
            verify_sibling(control, saved)
            assert first_decision(db, stream, epoch) is None
            if epoch == 2:
                continue
            request, _ = resume_requests(lane, saved, status)
            if mode == "terminal-gap":
                report = read(lane / "service-status.recovery.json")
                assert report["terminal_witnesses"] == 1 and not report["witness_differences"]
                args = request("terminal-gap")
                denied = target(*args)
                print("TERMINAL GAP", denied["status"], denied.get("reason"), flush=True)
                assert denied["status"] == "REJECTED" and denied["reason"] == "SHARED_PAPER_TERMINAL_HISTORY_UNPROVEN"
                assert report["paper_terminal_coverage"] is False and control()["gateway_stopped"]
                assert not strategy(target).get("resume_attempt") and not (saved["path"].parent / "resume-3").exists()
                unchanged(lane, db, saved, epoch)
                print("PASS two trades, matching balances, one missing terminal prevented resume", flush=True)
                return
            if mode == "decision":
                reject_sibling_changes(lane, db, target, saved, request)
            for command, changes in (("missing-gateway", dict(gateway=False)),
                                     ("mismatched-gateway", dict(mismatch=True))):
                args = request(command, **changes)
                denied = target(*args)
                print("REFUSAL", command, denied.get("reason"), flush=True)
                assert denied["status"] == "REJECTED" and target(*args) == denied
                assert denied["reason"] == ("APPROVAL_UNKNOWN" if command == "missing-gateway"
                                            else "RESUME_GATEWAY_APPROVAL_MISMATCH")
                assert not strategy(target).get("resume_attempt") and not (saved["path"].parent / "resume-3").exists()
                assert control()["gateway_stopped"] and control()["send_control"] == "AWAITING_SEND_GRANT"
                unchanged(lane, db, saved, epoch)
            launched, receipt = resume(lane, db, target, saved, status, until,
                                       cut=("receipt" if trade else mode) if owner else None, feed=feed)
            audit_use(lane, launched, receipt)
            verify_sibling(control, saved)
            if mode in FIRST_CUTS:
                # Leave the owner context before checking the final Journal.
                break
            if trade:
                print("PASS resumed target sold once, sibling stays stopped with original inventory", flush=True)
                if mode == "receipt-restart":
                    final = strategy(target)
                    break
                return
            if saved["stop_sibling"]:
                ack = control("stop", None, "--strategy", "second-paper", "--command-id", "later-sibling-stop",
                              "--reason", "subsequent-stop")
                assert ack["status"] == "STOPPED" and ack["durable_ack"], ack
    if mode == "receipt-restart":
        from paper_sale_restart import verify_after_sale
        return verify_after_sale(lane, db, control, saved, writers, cutoff, reader, feed,
                                 final, launched, receipt, verify_sibling, audit_use)
    with closing(db.cursor()) as cur:
        cur.execute("""SELECT epoch,event_type,payload->>'strategy_instance' FROM myrmeon_journal.journal_events
                       WHERE stream_id=%s AND epoch>1 AND event_type IN
                       ('DECISION_ACCEPTED','DECISION_REJECTED','ORDER_INSTALLED','FILL_APPLIED','TRANSPORT_INSTALLED')""",
                    (stream,))
        rows = cur.fetchall()
        if mode in FIRST_CUTS:
            assert len(rows) == 0, rows
            cur.execute("""SELECT epoch,durable_prefix FROM myrmeon_journal.journal_streams
                           WHERE stream_id=%s AND epoch>1 ORDER BY epoch""", (stream,))
            marks = cur.fetchall()
            assert [r[0] for r in marks] == [2, 3] and all(r[1] >= saved["pause"]["durable_prefix"] for r in marks)
            unchanged(lane, db, saved, 3)
            print("PASS", mode, "closed owners", marks, "no decisions, orders, fills or transport", flush=True)
            return
    assert rows and all(tuple(r) == (3, "DECISION_ACCEPTED", source["strategy_id"]) for r in rows)
    print("PASS two approvals, only target decided after two replacements, sibling files unchanged, no new trade", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--mode", choices=("decision", "trade", *FIRST_CUTS, "receipt", "receipt-restart",
                                            "sibling-stop", "terminal-gap"),
                        default="decision")
    parser.add_argument("--test-owner", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    if bool(args.test_owner) != (args.mode in (*FIRST_CUTS, "receipt", "receipt-restart")):
        parser.error("--test-owner is required only for first-admission and receipt interruption modes")
    with fixture(args) as (root, db):
        owner = None
        if args.test_owner:
            owner = root / ("fixture-service" + EXE)
            shutil.copyfile(args.test_owner, owner)
            worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
            shutil.copyfile(worker, root / worker.name)
        exercise(root, db, args.mode, owner)
