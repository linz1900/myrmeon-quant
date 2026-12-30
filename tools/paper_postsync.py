"""Interrupt a disposable PAPER Service after refusal sync but before socket delivery."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import shutil
from unittest.mock import patch

import check_shared_paper_settled as shared
from check_prepared_paper_once import marker, until
from check_shared_pause_boundary import fixture
from check_strategy_paper import EXE, cli, read
from clean_paper_restore import strategy
from paper_paused_fills import _engine
from paper_pause_witness import _canonical
from paper_pending_replacement import pin_folder, save_new
from paper_pending_suffix import inspect_segment


def held_refusal(lane, saved, active, committed, refused, evidence, retained):
    held = marker(lane, "postsync-held")
    readback = marker(lane, "pending-held")
    assert held["owner_session"] == readback["owner_session"] == active["worker_session"]
    assert readback["input_cursor"] == committed["resume"]["input_cursor"] == 6
    assert readback["payload_seal"] == committed["checkpoint_digest"]
    assert readback["file_digest"] == sha256(_canonical(committed)).hexdigest()
    target = saved["path"].parent / "resume-3"
    original = saved["zero_events"][0]["payload"]
    release = saved["zero_events"][-1]
    proposal = refused["proposal"]
    key = cli["_desk_digest"](proposal["decision_key"])
    assert key != original["decision_key"]
    assert held["frame"]["worker_input_cursor"] == 8 and held["frame"]["receipt"]["decision_key"] == key
    assert not (lane / "fixture-release-postsync").exists()
    retained.update(inspect_segment(target / "input-suffix", [original["original_proposal"], proposal],
                                    original, release, previous=b""))
    segment, = [body for path, body in retained.items() if path.suffix == ".mws"]
    record = json.loads(segment.splitlines()[-1])
    assert record["digest"] == held["digest"] and json.loads(bytes.fromhex(record["bytes"])) == held["frame"]
    print("PASS pre-socket frame matches durable input 8", held["digest"], "owner", held["owner_session"], flush=True)

    def waiting():
        try:
            raw = (target / "private-state.json").read_bytes()
        except (FileNotFoundError, PermissionError):
            # Windows can briefly deny reads during atomic publication.
            return None
        state = json.loads(raw)
        if state["resume"]["input_cursor"] >= 7:
            return raw, state

    raw, state = until(waiting, "Worker publication without the withheld refusal")
    resume = state["resume"]
    pending = {key: proposal["payload_digest"]}
    assert resume["input_cursor"] == 7 and not resume["clean_close"]
    assert resume["pending_decisions"] == pending
    assert resume["pending_digest"] == cli["_desk_digest"](dict(
        schema="myrmeon-worker-pending-identity/1", pending_decisions=pending))
    assert all(resume[k] == committed["resume"][k] for k in (
        "scope", "owner_session", "service_epoch", "auth_generation", "program_digest", "last_decision_key",
        "accepted_cursor", "receipt_digest"))
    assert state["checkpoint_generation"] > committed["checkpoint_generation"]
    assert state["manifest_digest"] == active["manifest_digest"]
    assert state["accepted_cursor"] == resume["accepted_cursor"] == original["receipt"]["accepted_cursor"]
    assert state["account"] == dict(active["resume_verified"]["account"], economic_revision=release["financial_revision"])
    engine = _engine(state)
    assert engine["updates"] == state["warmup_samples"] == 4
    node, = engine["plan"]["instances"]
    assert node["state"] == dict(schema="ema-standard/1", period=2, samples=4, value="100.44444444")

    def supervisor():
        rows = read(lane / "service-status.json")["worker_durability"]["installations"]
        return next((row for row in rows if row["strategy"] == active["strategy_id"]
                     and row["service_epoch"] == 3 and row["owner_session"] == held["owner_session"]
                     and (row["pending_verification"] or {}).get("input_cursor") == 7), None)

    owner = until(supervisor, "Service observation of Worker input 7")
    assert owner["verified"]["input_cursor"] == 4 and owner["fence"] is None
    assert owner["verified"]["file_digest"] == active["resume_verified"]["file_digest"]
    assert owner["pending_verification"]["checkpoint_generation"] == state["checkpoint_generation"]
    suffix = owner["suffix"]
    assert suffix["first_cursor"] == 5 and suffix["flushed_cursor"] == suffix["last_cursor"] == 8
    assert suffix["flushed_batches"] == 1 and suffix["pending_frames"] == suffix["pending_bytes"] == 0
    assert suffix["disk_bytes"] == len(segment) and suffix["fenced"] is None
    for name in ("fixture-release-postsync", "fixture-release-zero-ack", "fixture-release-pending",
                 "zero-ack-applied.json", "deferred-observed.json"):
        assert not (lane / name).exists(), name
    for name in ("postsync-held.json", "pending-held.json", "zero-ack-held.json", "zero-ack-refusal.json"):
        path = lane / name
        retained[path] = path.read_bytes()
    for path, data in retained.items():
        save_new(evidence / path.name, data)
    identity = {k: active[k] for k in ("strategy_id", "strategy_version", "install_id", "manifest_digest",
                                       "program_digest", "validation_digest", "worker_session", "generation",
                                       "resume_verified")}
    save_new(evidence / "accepted.json", _canonical(committed))
    save_new(evidence / "pending.json", raw)
    save_new(evidence / "witness.json", _canonical(dict(owner=identity, verified=owner["verified"],
             pending=owner["pending_verification"], suffix=suffix, events=[saved["snapshot_head"]] + saved["zero_events"])))
    print("PASS verified 4, held readback 6, Worker input 7 pending", key,
          "accepted", state["accepted_cursor"], "suffix 8, no delivery", flush=True)
    return state


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("bin-dir", "pg-bin", "test-owner", "evidence"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--replace-workers", action="store_true",
                        help="replace two managed Workers before interrupting the original Service")
    parser.add_argument("--check-stopped", action="store_true",
                        help="verify the stopped Service's observation against the retained input")
    parser.add_argument("--torn-tail", action="store_true",
                        help="withhold the last byte on the stopped fixture's private copy")
    parser.add_argument("--prior-checkpoints", action="store_true",
                        help="test the original sealed inputs 4 and 6 against the durable input 8")
    parser.add_argument("--stopped-copy-pin", help="SHA256 of the controlled test owner. Match and commit only "
                        "an isolated copy during the two stopped restores.")
    parser.add_argument("--detached-owner-pin", help="Match and consume one refusal on the stopped disposable "
                        "PAPER installation between exited Service 4 and stopped Service 5")
    args = parser.parse_args()
    if args.stopped_copy_pin and args.detached_owner_pin:
        parser.error("Select one receipt destination")
    pin = args.stopped_copy_pin or args.detached_owner_pin
    if args.prior_checkpoints:
        if pin or args.replace_workers or args.torn_tail:
            parser.error("Prior checkpoints require the original stopped owner and intact suffix")
        args.check_stopped = True
    if pin:
        if args.replace_workers or args.torn_tail:
            parser.error("A pinned owner needs an intact pending receipt")
        args.check_stopped = True
        args.test_owner = args.test_owner.resolve(strict=True)
        if sha256(args.test_owner.read_bytes()).hexdigest() != pin:
            parser.error("test owner digest mismatch")
    if args.torn_tail and (args.replace_workers or not args.check_stopped):
        parser.error("--torn-tail requires --check-stopped without --replace-workers")
    if not __debug__:
        parser.error("This probe requires Python assertions")
    evidence = args.evidence
    evidence.mkdir(exist_ok=False)
    isolated = None
    if pin:
        if args.detached_owner_pin:
            from paper_detached_receipt import DetachedReceipt as Coordinator
        else:
            from paper_stopped_copy import StoppedCopy as Coordinator
        isolated = Coordinator(evidence.resolve(), args.test_owner, pin)
        evidence = isolated.capture
    retained = {}
    saved_visits = set()
    resume = shared.resume

    def arm(lane, db, control, saved, status, wait, **options):
        assert saved["first_zero"] == "interrupted" and status["restore_epoch"] == 3
        (lane / "fixture-postsync").touch(exist_ok=False)
        save_new(lane / "fixture-pending-hold", str(saved["snapshot_head"]["sequence"] + 2).encode("ascii"))
        if args.check_stopped:
            from paper_postsync_handoff import stopped_check
            saved["check_stopped_receipt"] = stopped_check(evidence, args.replace_workers, args.torn_tail)
            if args.prior_checkpoints:
                from paper_postsync_handoff import earlier_images
                earlier_images(lane, saved, evidence, saved_visits)
            if args.torn_tail:
                def withhold(resumed):
                    assert lane == resumed.parents[2] and lane.parent.name.startswith("shared-paper-")
                    segment, = (resumed / "input-suffix").glob("*.mws")
                    original = retained[segment]
                    assert original.endswith(b"\n") and (evidence / segment.name).read_bytes() == original
                    assert segment.read_bytes() == original
                    segment.rename(resumed / "captured-before-cut.mws")
                    save_new(segment, original[:-1])
                    retained[segment] = original[:-1]
                    save_new(evidence / "torn-segment.bin", original[:-1])
                saved["before_stopped_recovery"] = withhold

        def observe(active, committed, refused):
            state = held_refusal(lane, saved, active, committed, refused, evidence, retained)
            if isolated:
                isolated.bind(lane, db, saved)
            if args.replace_workers:
                from paper_postsync_handoff import replace_twice
                return replace_twice(lane, db, control, saved, active, state, evidence)
            return state

        saved["before_refusal_delivery"] = observe
        feed = options["feed"]
        sell = feed.sell_signal

        def first_book():
            image = (saved["path"].parent / "resume-3" / "private-state.json").read_bytes()
            assert sha256(image).hexdigest() == strategy(control)["resume_verified"]["file_digest"]
            save_new(evidence / "opening.json", image)
            sell()

        with patch.object(feed, "sell_signal", first_book):
            return resume(lane, db, control, saved, status, wait, **options)

    with fixture(args) as (root, db), patch.object(shared, "resume", arm):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        policy = dict(builtin_snapshot=True, partial=True, interleaved=True, repeat_reports=True,
                      fee_confirmation=True, fee_dispute=None, first_fee=True, first_zero="interrupted")
        shared.check(root, db, owner, loss=False, batch=True, overlap=True, fill_policy=policy)
        lane = root / "prepared"
        if args.replace_workers:
            from paper_postsync_handoff import verify_retirement
            path, = lane.rglob("resume-3/private-state.json")
            verify_retirement(lane, evidence, retained, path)
            save_new(evidence / "closed.json", path.read_bytes())
            print("PASS two Worker replacements then two stopped Services, capture pin", pin_folder(evidence), flush=True)
            return
        assert retained and all(path.read_bytes() == data for path, data in retained.items())
        assert not (lane / "fixture-release-postsync").exists()
        path, = lane.rglob("resume-3/private-state.json")
        if args.detached_owner_pin:
            isolated.finish(path)
            return
        if args.prior_checkpoints:
            assert path.read_bytes() == (evidence / "accepted.json").read_bytes()
            assert saved_visits == {4, 5}
            print("PASS both sealed prior checkpoints exposed the durable gap", pin_folder(evidence), flush=True)
            return
        closed = read(path)
        assert closed["resume"] == read(evidence / "pending.json")["resume"]
        if isolated:
            isolated.finish(path)
        else:
            save_new(evidence / "closed.json", path.read_bytes())
        print("PASS two stopped replacements without delivering input 8 or granting a send, capture pin",
              pin_folder(evidence), flush=True)


if __name__ == "__main__":
    main()
