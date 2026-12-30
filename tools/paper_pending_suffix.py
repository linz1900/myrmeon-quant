"""Retain real concurrent PAPER refusals in a Service suffix across two stopped starts."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import shutil
import time
from unittest.mock import patch

import check_shared_paper_settled as shared
from check_shared_pause_boundary import fixture
from check_strategy_paper import EXE, cli, read
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot
from paper_paused_fills import _engine
from paper_resume_trade import check_checkpoint


def observe(path, ready, deadline):
    while time.monotonic() < deadline:
        try:
            doc = read(path)
        except (FileNotFoundError, PermissionError):
            doc = None
        if doc and ready(doc):
            return doc
        time.sleep(.005)
    raise AssertionError(("missing observation", path.name))


def inspect_segment(root, proposals, original, release, *, previous=None):
    meta = read(root / "suffix-meta.json")
    assert meta["schema"] == "myrmeon-worker-input-suffix-meta/1"
    end = meta["flushed_cursor"]
    assert end == meta["last_cursor"] and end >= 8
    segment, = root.glob("seg-*.mws")
    body = segment.read_bytes()
    assert body.endswith(b"\n")
    if previous is None:
        assert len(body) >= 128 * 1024
    else:
        # The first receipt must already be present far below the normal
        # threshold. Every subsequent append must preserve the prior bytes.
        assert end == 4 + 2 * len(proposals)
        assert body.startswith(previous) and 0 < len(body) - len(previous) < 128 * 1024
    values = body.splitlines()
    assert len(values) == end - 4
    for cursor, line in enumerate(values, 5):
        record = json.loads(line)
        frame = bytes.fromhex(record["bytes"])
        assert record["schema"] == "myrmeon-worker-input-suffix-line/1"
        assert record["cursor"] == cursor and sha256(frame).hexdigest() == record["digest"]
        message = json.loads(frame)
        assert message["worker_input_cursor"] == cursor
        proposal = proposals[(cursor - 5) // 2]
        if cursor % 2:
            assert message["type"] == "MARKET_CUT" and message["cut"]["cut_ref"] == proposal["cut_ref"]
            continue
        assert message["type"] == "DECISION_RECEIPT"
        receipt = message["receipt"]
        if cursor == 6:
            assert receipt == original["receipt"]
        else:
            # Rejections report the Core head. They never replace the Worker's accepted cursor.
            assert receipt == dict(schema="myrmeon-decision-receipt/1",
                                   decision_key=cli["_desk_digest"](proposal["decision_key"]),
                                   disposition=dict(disposition="REJECTED", code="RESUME_UNSENT_COMMIT_PENDING"),
                                   accepted_cursor=release["sequence"], economic_revision=release["financial_revision"],
                                   order_refs=[]), receipt
    print("PASS saved suffix", 5, end, "bytes", len(body), "refusal receipts", (end - 6) // 2,
          "digest", sha256(body).hexdigest(), flush=True)
    return {segment: body, root / "suffix-meta.json": (root / "suffix-meta.json").read_bytes()}


def extend(lane, db, control, saved, feed, evidence, *, durable_refusals=False):
    active = strategy(control)
    original = saved["zero_events"][0]["payload"]
    release = saved["zero_events"][-1]
    state = saved["path"].parent / "resume-3" / "private-state.json"
    root = state.parent / "input-suffix"
    deadline = time.monotonic() + 8
    held = observe(lane / "pending-held.json", lambda item: True, deadline)
    assert held["owner_session"] == active["worker_session"] and held["input_cursor"] == 6
    assert not (lane / "fixture-release-pending").exists()
    assert not (lane / "fixture-release-zero-ack").exists()
    proposals = [original["original_proposal"]]
    before = _snapshot(db, 3)
    assert before[-1][-4:] == saved["zero_events"]
    previous = b""
    for offset in range(2, 80):
        # Keep a single new occurrence outstanding at a time so even the overwritten
        # diagnostic is observed for every actual Worker proposal.
        frame = json.loads(feed.frames[-1]) if offset == 2 else feed.update(offset, str(60 + offset))
        expected = feed.before + offset
        refusal = observe(lane / "zero-ack-refusal.json",
                          lambda item: item["proposal"]["cut_ref"]["apply_sequence"] >= expected, deadline)
        assert refusal["owner_session"] == active["worker_session"]
        assert refusal["code"] == "RESUME_UNSENT_COMMIT_PENDING"
        proposal = refusal["proposal"]
        assert proposal["actions"] == proposals[0]["actions"]
        assert proposal["predecessor_revision"] == release["financial_revision"]
        assert proposal["cut_ref"]["apply_sequence"] == expected
        assert proposal["cut_ref"]["source_identity"] == "depth:" + str(frame["u"])
        proposals.append(proposal)
        if durable_refusals:
            # Worker publications coalesce. Input 8 has already been consumed
            # by the original interrupted probe. Require its disk evidence
            # immediately, then each later committed pair before another book.
            assert frame["b"] == [["100.5", "49" if offset == 2 else str(60 + offset)]]
            assert frame["a"] == [["101", "50"]]
            cursor = 4 + 2 * offset
            if offset == 2:
                assert saved["ack_cut"]["resume"]["input_cursor"] == cursor
                check_checkpoint(saved["ack_cut"], active, original)
            else:
                observe(root / "suffix-meta.json", lambda doc: doc["flushed_cursor"] >= cursor, deadline)
            assert not (lane / "zero-ack-applied.json").exists()
            retained = inspect_segment(root, proposals, original, release, previous=previous)
            previous, = [data for path, data in retained.items() if path.suffix == ".mws"]
            if cursor == 48:
                break
        elif any(root.glob("seg-*.mws")):
            break
    else:
        raise AssertionError("No native segment batch")
    assert len({cli["_desk_digest"](p["decision_key"]) for p in proposals}) == len(proposals)
    end = 4 + 2 * len(proposals)
    checkpoint = observe(state, lambda item: item["resume"]["input_cursor"] == end, deadline)
    check_checkpoint(checkpoint, active, original)
    assert not checkpoint["resume"]["clean_close"]
    assert checkpoint["account"] == saved["ack_cut"]["account"]
    assert _engine(checkpoint)["updates"] == checkpoint["warmup_samples"] == end // 2
    saved["ack_cut"] = checkpoint
    assert _snapshot(db, 3) == before
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    assert not (lane / "zero-ack-applied.json").exists()
    print("PASS delivered", len(proposals) - 1, "distinct refusal receipts, input", end,
          "accepted", checkpoint["accepted_cursor"], "SQL", release["sequence"], flush=True)
    if durable_refusals:
        assert end == 48 and len(proposals) == 22
        assert all(path.read_bytes() == data for path, data in retained.items())
    else:
        retained = inspect_segment(root, proposals, original, release)
    flushed = read(root / "suffix-meta.json")["flushed_cursor"]

    def installed(doc):
        return next((row for row in doc["worker_durability"]["installations"]
                     if row["owner_session"] == active["worker_session"] and row["service_epoch"] == 3
                     and row["strategy"] == active["strategy_id"] and row["suffix"]["last_cursor"] == end
                     and (row["pending_verification"] or {}).get("input_cursor") == end), None)

    owner = installed(observe(lane / "service-status.json", installed, deadline))
    assert owner["verified"]["file_digest"] == active["resume_verified"]["file_digest"]
    assert owner["verified"]["input_cursor"] == 4 and owner["fence"] is None
    pending = owner["pending_verification"]
    assert pending["input_cursor"] == end and pending["checkpoint_generation"] == checkpoint["checkpoint_generation"]
    suffix = owner["suffix"]
    assert suffix["flushed_cursor"] == flushed and suffix["pending_frames"] == end - flushed
    assert suffix["fenced"] is None and not (lane / "fixture-release-pending").exists()
    if durable_refusals:
        assert flushed == end and suffix["pending_bytes"] == 0 and suffix["flushed"] == 44
        assert suffix["flushed_batches"] >= 21 and suffix["disk_bytes"] == len(previous)
        print("PASS 21 shallow refusals at inputs 8 through 48, native flush batches",
              suffix["flushed_batches"], "accepted cursor", checkpoint["accepted_cursor"], flush=True)
    print("PASS verified input", owner["verified"]["input_cursor"], "held readback", held["input_cursor"],
          "pending input", pending["input_cursor"], "flushed", flushed, "buffered", end - flushed, flush=True)
    for path, data in retained.items():
        with (evidence / path.name).open("xb") as target:
            target.write(data)
    with (evidence / "witness.json").open("x", encoding="utf-8") as target:
        json.dump(dict(verified=owner["verified"], held=held, pending=pending, suffix=suffix,
                       proposals=proposals, initial_receipt=original["receipt"], release=release,
                       checkpoint=checkpoint), target, sort_keys=True, separators=(",", ":"))
    return retained


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True, help="New directory for synthetic suffix evidence")
    parser.add_argument("--durable-refusals", action="store_true",
                        help="Check each shallow refusal on disk before the next book through input 48")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    args.evidence.mkdir(exist_ok=False)
    resume = shared.resume
    retained = {}

    def with_suffix(lane, db, control, saved, status, until, **options):
        # Wrap only the Python driver. All proposals, receipt bytes, SQL and
        # checkpoint commits must come from the actual native processes.
        assert saved["first_zero"] == "interrupted" and status["restore_epoch"] == 3 and not retained
        with (lane / "fixture-pending-hold").open("x", encoding="ascii") as output:
            output.write(str(saved["snapshot_head"]["sequence"] + 2))
        result = resume(lane, db, control, saved, status, until, **options)
        retained.update(extend(lane, db, control, saved, options["feed"], args.evidence,
                               durable_refusals=args.durable_refusals))
        return result

    with fixture(args) as (root, db), patch.object(shared, "resume", with_suffix):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        policy = dict(builtin_snapshot=True, partial=True, interleaved=True, repeat_reports=True,
                      fee_confirmation=True, fee_dispute=None, first_fee=True, first_zero="interrupted")
        shared.check(root, db, owner, loss=False, batch=True, overlap=True, fill_policy=policy)
        assert retained and all(path.read_bytes() == data for path, data in retained.items())
        print("PASS suffix and flush metadata unchanged after both stopped replacements", flush=True)


if __name__ == "__main__":
    main()
