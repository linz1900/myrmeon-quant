"""Exercise managed continuous PAPER pause and two cold restarts on disposable PostgreSQL."""
import argparse
from contextlib import ExitStack, contextmanager
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

from check_prepared_paper_once import committed_receipt, peers, until
from check_strategy_paper import EXE, ROOT, cli, read, save
from check_supervised_execution import database
from clean_paper_restore import last_accepted, strategy


PROTOCOL = "myrmeon-strategy-control/1"
PEERS = ["venue", "journal", "service", "reader"]


@contextmanager
def artifact(root, source):
    # This snapshot omits the standalone example. Replay compose invokes the same
    # manifest_validation::validate. Re-run it and require identical native output.
    native = cli["native"]
    composed = native("myrmeon-replay", "--research", request=source)
    assert composed["ok"] and composed["validation"]["ok"]
    save(root / "artifact.json", composed["request"])

    def validate(name, *args, **kwargs):
        if name != "examples/validate_strategy_manifest":
            return native(name, *args, **kwargs)
        assert not args and kwargs == dict(request=composed["request"])
        checked = native("myrmeon-replay", "--research", request=source)
        assert checked == composed
        return checked["validation"]

    with patch.dict(cli["approve_paper"].__globals__, native=validate):
        yield composed


def prepare_lane(root, *, trade=False):
    spec = read(ROOT / "release/templates/paper-spot.lane.json")
    strategy_id, = spec["managed_strategies"]
    spec["service"].setdefault("recovery", {})["ordinary_paper_restart"] = True
    save(root / "ordinary.json", spec)
    lane = root / "prepared"
    output = cli["prepare"](SimpleNamespace(
        lane=lane, spec=root / "ordinary.json", pg_config=root / "test.json",
        strategy_request=None, delegate_paper_hours=1))
    service = read(lane / "service.json")
    assert service["mode"] == "PAPER" and service["recovery"]["ordinary_paper_restart"]
    assert service["strategy_management"]["managed_strategies"] == [strategy_id]
    assert "single_contract" not in output and "single_contract_grant" not in output
    assert not any(r.get("single_execution") for r in service.get("execution_authorizations", []))
    request = dict(output["paper_compose"], action="compose")
    if trade:
        # Both rules are in the single approved artifact before the first install.
        bid = {"kind": "BEST_BID"}
        request["program"]["rules"] = [
            cli["rule"]("open", cli["compare"](bid, "EQ", "100"), "1"),
            cli["rule"]("close", cli["compare"](bid, "EQ", "100.5"), "0"),
        ]
    assert request["strategy_id"] == strategy_id
    return lane, request


def make_control(root, lane):
    def control(action="status", request=None, *extra):
        if request is not None:
            save(root / "request.json", request)
            extra = ("--request", root / "request.json", *extra)
        return cli["native"]("myrmeon-control", "--config", lane / "control.json", "--action", action, *extra)
    return control


def deploy(root, lane, control, composed, generation, *, sibling=False):
    approval = cli["approve_paper"](SimpleNamespace(
        lane=lane, input=str(root / "artifact.json"), principal="local-research",
        delegated_only=True, release_strategy_stop=False, delegate_paper_hours=None))["approval_ref"]
    artifact = composed["request"]
    manifest = artifact["manifest"]
    validation = composed["validation"]
    digests = {item["name"]: item["sha256"] for item in validation["digests"]["values"]}

    def manage(kind, **fields):
        cmd = kind + ("-two" if sibling else "-one")
        request = dict(schema="myrmeon-strategy-" + kind + "-request/1", control_protocol=PROTOCOL,
                       lifecycle_command_id=cmd, expected_auth_generation=generation,
                       strategy_id=manifest["strategy_id"], strategy_version=manifest["strategy_version"],
                       manifest_digest=digests["manifest"], production_execution=False,
                       no_inherited_positions=True, **fields)
        return control(kind + "-strategy", request, "--strategy", manifest["strategy_id"],
                       "--command-id", cmd, "--approval", approval, "--expected-generation", str(generation))

    installed = manage("install", artifact=artifact, validation_digest=validation["validation_digest"],
                       state_schema_version=manifest["state_schema_version"])
    assert installed["status"] == "INSTALLED", installed
    until(lambda: strategy(control)["worker_ready"], "managed Worker registration")
    active = manage("activate")
    assert active["status"] == "ACTIVE", active
    row = strategy(control)
    assert row["active"] and row["worker_ready"] and row["worker_pid"]
    assert row["manifest_digest"] == digests["manifest"] and row["program_digest"] == digests["program"]
    assert row["validation_digest"] == validation["validation_digest"]
    grants = read(lane / "approvals.json")["approvals"]
    assert len(grants) == (2 if sibling else 1)
    grant, = [item for item in grants if item["approval_ref"] == approval]
    assert grant["approval_ref"] == approval
    assert row["expires_at_ns"] == grant["expires_at_ns"] <= read(lane / "paper-delegation.json")["expires_at_ns"]
    return row


def request_pause(control, row, initial, lane, *, shared=False, inflight=False, batch=False):
    assert not batch or inflight
    assert not inflight or shared
    def pause(command="pause-1", **changes):
        request = dict(schema="myrmeon-paper-pause/2" if shared else "myrmeon-paper-pause/1", control_protocol=PROTOCOL,
                       lifecycle_command_id=command, expected_auth_generation=initial["auth_generation"],
                       service_epoch=initial["restore_epoch"], strategy_id=row["strategy_id"],
                       install_id=row["install_id"], manifest_digest=row["manifest_digest"],
                       program_digest=row["program_digest"], validation_digest=row["validation_digest"])
        if inflight:
            request["schema"] = "myrmeon-paper-pause/4" if batch else "myrmeon-paper-pause/3"
        request.update(changes)
        return control("pause-strategy", request, "--strategy", row["strategy_id"], "--command-id", command,
                       "--expected-generation", str(request["expected_auth_generation"]))

    stale = "paper-" + "0" * 64
    assert stale != row["install_id"]
    for denied in (pause("pause-stale-install", install_id=stale),
                   pause("pause-stale-generation", expected_auth_generation=initial["auth_generation"] + 1)):
        assert denied["status"] == "REJECTED" and denied["reason"] == "PAUSE_TARGET_MISMATCH", denied
    current = strategy(control)
    assert current["active"] and not current["stopped"] and current["worker_session"] == row["worker_session"]
    ack = pause()
    assert ack["status"] == "PAUSE_PENDING" and ack["durable_ack"] and ack["stop_command_id"], ack
    assert pause() == ack
    conflict = pause(program_digest="f" * 64)
    assert conflict["status"] == "REJECTED" and conflict["reason"] == "IDEMPOTENCY_CONFLICT", conflict

    def finished():
        current = strategy(control)
        if current["worker_pid"] is None and current["stage"] != "PAUSED":
            diagnostics = [json.loads(line) for line in (lane / "service-status.management.log").read_bytes().splitlines()]
            raise AssertionError(("pause did not complete", current["stage"],
                                  [d.get("reason") for d in diagnostics if d.get("type") == "FINAL_STOP_NOT_CLEAN"]))
        return current if current["stage"] == "PAUSED" and current["worker_pid"] is None else None

    paused = until(finished, "PAUSED with final Worker exit")
    assert pause() == ack
    assert paused["pause"]["stop_command_id"] == ack["stop_command_id"]
    return paused["pause"]


def journal_evidence(db, pause):
    """Check the original order, all later empty decisions and the recorded prefix independently."""
    cursor = db.cursor()
    try:
        cursor.execute("""
            SELECT stream_id, epoch, payload->'payload'->'receipt'
              FROM myrmeon_journal.journal_events
             WHERE event_type = 'DECISION_ACCEPTED'
             ORDER BY epoch, sequence LIMIT 1
        """)
        stream, epoch, first = cursor.fetchone()
        cursor.execute("""
            SELECT e.event_id, s.durable_prefix
              FROM myrmeon_journal.journal_events e
              JOIN myrmeon_journal.journal_streams s USING (stream_id, epoch)
             WHERE e.stream_id = %s AND e.epoch = %s AND e.sequence = %s
        """, (stream, epoch, pause["durable_prefix"]))
        digest, durable = cursor.fetchone()
    finally:
        cursor.close()
    committed_receipt(db, first)
    latest = last_accepted(db, first)
    assert first["accepted_cursor"] <= latest["accepted_cursor"] == pause["accepted_cursor"]
    assert pause["accepted_cursor"] <= pause["durable_prefix"] <= durable
    assert digest == pause["durable_digest"]
    return latest


def verify_paused(lane, db, control, saved, epoch):
    row = strategy(control)
    pending_fee = epoch == 1 and saved.get("first_fee", False)
    # The original seal survives. The live binding must fail until the fee is paid.
    expected_stage = "STOPPED" if pending_fee else "PAUSED"
    assert row["stage"] == expected_stage and row["stopped"] and row["clean_completion"], row["stage"]
    assert not row["active"] and not row["worker_ready"] and row["worker_pid"] is None
    assert row["worker_session"] is None
    pause = saved["pause"]
    assert row["pause"] == pause and row["install_id"] == pause["install_id"]
    assert cli["_desk_digest"]({k: v for k, v in pause.items() if k != "seal"}) == pause["seal"]
    assert pause["owner_session"] == saved["owner_session"] and pause["service_epoch"] == 1
    assert pause["original_grant_digest"] == cli["_desk_digest"](row["deadline_authorization"])
    assert pause["original_approval_digest"] == row["approval_content_digest"]
    for key in ("strategy_id", "manifest_digest", "program_digest", "validation_digest"):
        assert pause[key] == row[key], key
    assert row["scoped_stop_command_id"] == pause["stop_command_id"]
    assert row["expires_at_ns"] == pause["original_expires_at_ns"]
    latest = saved.get("journal_check", journal_evidence)(db, pause)
    path = saved["path"]
    assert path.read_bytes() == saved["proof_bytes"]
    proof = read(path)
    seal = proof.pop("seal")
    assert seal == cli["_desk_digest"](proof) == pause["proof_digest"] == row["final_stop_proof_digest"]
    assert proof["service_epoch"] == 1 and proof["owner_session"] == saved["owner_session"]
    assert proof["strategy"] == row["strategy_id"] and proof["states"]["command_id"] == pause["stop_command_id"]
    assert proof["manifest_digest"] == row["manifest_digest"] and proof["program_digest"] == row["program_digest"]
    assert proof["clean_close"] and proof["states"]["process_exit"] and proof["states"]["clean_completion"]
    for key in ("input_cursor", "accepted_cursor"):
        assert proof["checkpoint_" + key] == proof[key] == pause[key] > 0
    state = path.with_name("private-state.json")
    assert hashlib.sha256(state.read_bytes()).hexdigest() == proof["checkpoint_file_digest"]
    checkpoint = read(state)
    assert checkpoint["resume"]["last_decision_key"] == latest["decision_key"]
    assert checkpoint["accepted_cursor"] == pause["accepted_cursor"]
    assert checkpoint["resume"]["input_cursor"] == pause["input_cursor"]
    status = control()
    assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
    count = saved.get("buys", 1)
    assert status["gateway_sent"] == (count if epoch == 1 else 0)
    assert status["fills"] == saved.get("buy_fills", count) and not status["open_orders"]
    expected = "2" if pause["schema"] == "myrmeon-paper-pause/4" else str(count)
    assert status["responsibilities"]["positions"] == ([dict(asset="BTC", quantity=expected)] if count else [])
    assert status["responsibilities"]["reserved"] == ([dict(asset="USDT", amount="0.0202")] if pending_fee else [])
    if pending_fee:
        assert status["responsibilities"]["settlement_pending"]
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    return status


def install_and_pause(root, db, lane, control, composed, reader, *, compare=False):
    initial = control()
    assert initial["restore_epoch"] == 1 and initial["gateway_sent"] == 0
    row = deploy(root, lane, control, composed, initial["auth_generation"])
    until(lambda: control()["fills"] == 1, "one settled simulated BUY")
    tape = (lane / "venue-tape.jsonl").read_bytes()
    fill, = [json.loads(line)["payload"] for line in tape.splitlines()]
    assert (fill["side"], fill["qty"], fill["price"]) == ("BUY", "1", "101"), fill
    # Capture an uninterrupted, already-funded decision. Quiesce only this
    # disposable input producer so a later unadmitted proposal cannot race
    # the final boundary of the positive recovery experiment.
    state_dir = until(lambda: next((p.parent for p in lane.rglob("private-state.json")), None),
                      "managed Worker checkpoint directory")
    def settled():
        current = read(state_dir / "private-state.json")
        return current if (current["account"]["base_free"] == "1"
                           and current["accepted_cursor"] and not current["resume"]["pending_decisions"]) else None

    funded = until(settled, "uninterrupted funded decision with a delivered receipt")
    controls = None
    if compare:
        from paper_resume_probe import funded_controls
        controls = funded_controls(lane, db, row, funded, until)
    assert reader.poll() is None
    reader.terminate()
    reader.wait(timeout=8)
    until(settled, "settled Worker input at the pause request")
    pause = request_pause(control, row, initial, lane)
    assert pause["install_id"] == row["install_id"] and pause["original_expires_at_ns"] == row["expires_at_ns"]
    path, = lane.rglob("final-stop-proof.json")
    saved = dict(pause=pause, tape=tape, path=path, proof_bytes=path.read_bytes(), controls=controls,
                 owner_session=row["worker_session"], writer=initial["writer_instance_id"])
    verify_paused(lane, db, control, saved, 1)
    print("PASS managed PAPER pause, stale requests and conflict rejected, duplicate receipt, sealed cursors",
          pause["accepted_cursor"], pause["input_cursor"], "prefix", pause["durable_prefix"],
          "generation", pause["expected_auth_generation"], "pending",
          len(read(path.with_name("private-state.json"))["resume"]["pending_decisions"]), flush=True)
    return saved


def observe_paused_owner(lane, statement, status):
    report = read(lane / "service-status.recovery.json")
    assert report["writer_instance_id"] == status["writer_instance_id"]
    assert report["current_epoch"] == status["restore_epoch"]
    assert report["account_authority"] == "EXTERNAL" and report["recovery_proof"]["account_history"]
    assert report["account_witness_digest"] == cli["_desk_digest"](statement)
    assert report["account_coverage"] == statement["coverage"]
    assert not report["witness_differences"] and report["reconciled_in_memory"]
    assert report["prior_durable_logical_ns"] <= statement["cutoff_ns"]
    print("PASS independent venue witness", status["restore_epoch"], statement["balances"],
          "head", status["restore_durable_prefix"], status["live_durable_prefix"],
          "generation", status["auth_generation"], status["gateway_auth_generation"], flush=True)


def check(root, db, *, witness=False, resume=False, resume_cut=None, test_owner=None, resume_trade=False):
    lane, request = prepare_lane(root, trade=resume_trade)
    control = make_control(root, lane)
    with artifact(root, request) as composed, peers(lane, PEERS) as running:
        assert composed["request"]["manifest"]["strategy_id"] == request["strategy_id"]
        saved = install_and_pause(root, db, lane, control, composed, running["reader"],
                                  compare=resume and not resume_cut and not resume_trade)
    writers = {saved["writer"]}
    cutoff = 0
    for epoch in ((2, 3, 4) if resume_cut == "owner" else (2, 3)):
        service_config = None
        if witness:
            from paper_pause_witness import prepare_witness
            config, statement = prepare_witness(lane, previous_cutoff=cutoff)
            cutoff = statement["cutoff_ns"]
            service_config = lane / f"service-{epoch}.json"
            save(service_config, config)
        owner = None
        if epoch == 3 and resume_cut:
            cut = "resume-trade-receipt" if resume_trade else "resume-" + resume_cut
            (lane / "fixture-cut").write_text(cut, encoding="ascii")
            owner = test_owner
        with ExitStack() as stack:
            feed = None
            if resume_trade and epoch == 3:
                from paper_resume_trade import TradeFeed
                feed = TradeFeed(lane, stack)
            running = stack.enter_context(peers(lane, PEERS, owner, service_config=service_config))
            if feed:
                feed.connect(stack)
            status = control() if epoch == 4 else verify_paused(lane, db, control, saved, epoch)
            if witness:
                observe_paused_owner(lane, statement, status)
            assert status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            if epoch == 4:
                paper_resume_probe.check_owner_restart(lane, db, control, saved, status, until, *attempt)
                continue
            if feed:
                feed.prime()
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"],
                  "Reader advanced after Service restart")
            verify_paused(lane, db, control, saved, epoch)
            print("PASS PAUSED after restart, new input, no Worker or sends, one original fill", epoch, flush=True)
            if resume and epoch == 3:
                import paper_resume_probe
                try:
                    attempt = paper_resume_probe.resume(lane, db, control, saved, status, until,
                                                        cut=resume_cut, owner=running["service"], feed=feed)
                except Exception:
                    report = read(lane / "service-status.recovery.json")
                    print("recovery diagnostics", {k: report.get(k) for k in (
                        "terminal_witnesses", "recovery_proof", "unknown_open_orders", "verified_epoch_ends")})
                    print("liabilities", {k: report["liability_recovery"].get(k) for k in (
                        "expected_order_count", "native_collector_ran", "strict_restore_complete")})
                    if running["service"].poll() is None:
                        print("latest stage", strategy(control)["stage"], "gate", control()["send_control"])
                        if feed:
                            current = control()
                            print("sale diagnostics", {k: v for k, v in current.items() if k in (
                                "last_cut_sequence", "gateway_sent", "fills") or "refus" in k})
                            print("venue book", paper_resume_probe.market_images(lane)[-1])
                    log = lane / "service-status.management.log"
                    if log.exists():
                        records = [json.loads(line) for line in log.read_bytes().splitlines()]
                        print("resume diagnostics", [(r.get("type"), r.get("reason")) for r in records[-5:]])
                    for directory in lane.rglob("resume-3"):
                        print("candidate files", [f.name for f in directory.iterdir()])
                        if (directory / "ready.json").exists():
                            print("ready", read(directory / "ready.json").get("restore"))
                        if feed and (directory / "private-state.json").exists():
                            state = read(directory / "private-state.json")
                            print("latest Worker input", state["resume"]["input_cursor"], "gaps",
                                  [g["continuity_reason"] for g in state["quality"]["gaps"]])
                    raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--witness", action="store_true", help="Pin a fresh independent venue statement on each boot")
    parser.add_argument("--resume", action="store_true", help="Authorize one exclusive Worker after the second restart")
    parser.add_argument("--resume-trade", action="store_true",
                        help="Sell on the first resumed decision, optionally with --resume-cut receipt")
    parser.add_argument("--resume-cut", choices=("revoke", "expiry", "approval", "owner", "receipt", "first"),
                        help="Interrupt the third Service epoch of --resume (implies --resume)")
    parser.add_argument("--test-owner", type=Path, help="Matching Runtime library test executable for --resume-cut")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    if bool(args.resume_cut) != bool(args.test_owner):
        parser.error("--resume-cut and --test-owner must be supplied together")
    if args.resume_trade and (args.resume or args.resume_cut not in (None, "receipt")):
        parser.error("--resume-trade accepts only the optional --resume-cut receipt and matching --test-owner")
    with tempfile.TemporaryDirectory(prefix="paper-pause-") as directory:
        root = Path(directory)
        with database(root, args.pg_bin.resolve()) as db, patch.dict(
                cli["prepare"].__globals__, binary=lambda name: args.bin_dir.resolve() / (name + EXE)):
            owner = None
            if args.test_owner:
                owner = root / ("fixture-service" + EXE)
                shutil.copyfile(args.test_owner, owner)
                worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
                shutil.copyfile(worker, root / worker.name)
            resume = args.resume or args.resume_trade or bool(args.resume_cut)
            check(root, db, witness=args.witness or resume, resume=resume, resume_cut=args.resume_cut,
                  test_owner=owner, resume_trade=args.resume_trade)
