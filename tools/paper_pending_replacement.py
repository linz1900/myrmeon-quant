"""Capture and independently inspect a stopped synthetic PAPER Worker's suffix."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import os
import subprocess
import sys
import time
from unittest.mock import patch

from check_strategy_paper import read
from clean_paper_restore import strategy
from paper_pause_witness import _canonical
import paper_pending_suffix as pending


def save_new(path, data):
    with path.open("xb") as stream:
        stream.write(data)


def capture(full):
    resume = pending.shared.resume
    extend = pending.extend
    captured = {}

    def opening(lane, db, control, saved, status, until, **options):
        feed = options["feed"]
        send = feed.sell_signal

        def first_book():
            active = strategy(control)
            image = (saved["path"].parent / "resume-3" / "private-state.json").read_bytes()
            assert sha256(image).hexdigest() == active["resume_verified"]["file_digest"]
            captured["opening"] = image
            send()

        with patch.object(feed, "sell_signal", first_book):
            return resume(lane, db, control, saved, status, until, **options)

    def preserve(lane, db, control, saved, feed, evidence, *, durable_refusals=False):
        def deeper(offset, qty):
            # Move the real 128 KiB flush threshold onto a receipt using extra
            # sub-top updates only. The best bid, visible depth and policy stay fixed.
            u = feed.last_update + offset
            extra = [[str(level), str(1000 + offset)] for level in (99, 98, 97, 96)]
            frame = dict(e="depthUpdate", s="BTCUSDT", E=time.time_ns() // 1_000_000,
                         U=u, u=u, b=[["100.5", qty]] + extra, a=[["101", "50"]])
            feed.send(json.dumps(frame).encode("ascii") + b"\n")
            return frame

        with patch.object(feed, "update", deeper if full else feed.update):
            retained = extend(lane, db, control, saved, feed, evidence, durable_refusals=durable_refusals)
        live = (saved["path"].parent / "resume-3" / "private-state.json").read_bytes()
        assert json.loads(live) == saved["ack_cut"]
        active = strategy(control)
        owner = {k: active[k] for k in ("strategy_id", "strategy_version", "install_id", "manifest_digest",
                                        "program_digest", "validation_digest", "worker_session", "generation",
                                        "resume_verified")}
        events = [saved["snapshot_head"]] + saved["zero_events"]
        save_new(evidence / "opening.json", captured["opening"])
        save_new(evidence / "live.json", live)
        save_new(evidence / "owner.json", _canonical(dict(owner=owner, events=events)))
        witness = read(evidence / "witness.json")
        suffix = witness["suffix"]
        end = witness["pending"]["input_cursor"]
        complete = full or durable_refusals
        print("CAPTURE", suffix["flushed_cursor"], end, "complete", complete, flush=True)
        assert suffix["flushed_cursor"] == end - int(not complete)
        if not full:
            assert end == 48
        captured["folder"] = evidence
        return retained

    with patch.object(pending.shared, "resume", opening), patch.object(pending, "extend", preserve):
        pending.main()
    folder = captured["folder"]
    pin = pin_folder(folder)
    print("PASS parent evidence pin", pin, flush=True)


def pin_folder(folder):
    return sha256(b"".join(sha256(f.read_bytes()).digest() for f in sorted(folder.iterdir()))).hexdigest()


def inventory(folder):
    return {f.name: (sha256(f.read_bytes()).hexdigest(), f.stat().st_mtime_ns) for f in folder.iterdir()}


def review(argv):
    parser = argparse.ArgumentParser(description="Check pinned captures in fresh, isolated Runtime test processes")
    for key in ("reviewer", "complete", "gap"):
        parser.add_argument("--" + key, type=Path, required=True)
        parser.add_argument("--" + key + "-pin", required=True)
    parser.add_argument("--evidence", type=Path, required=True, help="New private directory for negative controls")
    parser.add_argument("--durable-refusals", action="store_true",
                        help="Require 21 shallow refusals through input 48 for the complete sample")
    args = parser.parse_args(argv)
    image = args.reviewer.resolve(strict=True)
    assert sha256(image.read_bytes()).hexdigest() == args.reviewer_pin.lower()
    assert pin_folder(args.complete) == args.complete_pin and pin_folder(args.gap) == args.gap_pin
    args.evidence.mkdir(exist_ok=False)

    def check(label, folder, pin, refusal=None):
        before = inventory(folder)
        env = dict(SystemRoot=os.environ["SystemRoot"], TEMP=os.environ["TEMP"], TMP=os.environ["TMP"],
                   MYRMEON_TEST_SUFFIX_SHA256=pin)
        command = [image, "--exact", "worker::suffix_review::paper_pending_suffix", "--ignored",
                   "--nocapture", "--test-threads=1"]
        run = subprocess.run(command, cwd=folder, env=env, timeout=10, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        save_new(args.evidence / (label + ".log"), run.stdout)
        assert before == inventory(folder), label
        output = run.stdout.decode("utf-8")
        assert "running 1 test" in output, label
        if refusal:
            assert run.returncode != 0 and "SUFFIX_PROOF" not in output, (label, output[-500:])
            assert "SUFFIX_REFUSED" in output and refusal in output, (label, output[-500:])
            print("PASS refused", label, refusal, "unchanged files", flush=True)
            return
        assert run.returncode == 0 and output.count("SUFFIX_PROOF ") == 1, (label, output[-500:])
        proof = json.loads(output.split("SUFFIX_PROOF ")[1].splitlines()[0])
        expected = 21 if args.durable_refusals else 20
        assert proof == dict(status="VERIFIED_READ_ONLY", pin=pin, input_cursor=6 + 2 * expected,
                             accepted_cursor=28, rejected=expected, send_authority=False)
        print("PASS", label, proof, "fixture agreement, read-only reviewer, unchanged files", flush=True)
        return proof

    check("gap", args.gap, args.gap_pin, "SUFFIX_NOT_FULLY_DURABLE")
    baseline = check("complete", args.complete, args.complete_pin)
    check("wrong-pin", args.complete, args.gap_pin, "suffix pin")
    originals = {f.name: f.read_bytes() for f in args.complete.iterdir()}
    segment, = [name for name in originals if name.endswith(".mws")]

    def altered(label, name, payload, reason):
        # These are isolated evidence copies. No live lane or Worker state is modified.
        folder = args.evidence / label
        folder.mkdir()
        assert payload != originals[name]
        for key, data in originals.items():
            save_new(folder / key, payload if key == name else data)
        check(label, folder, pin_folder(folder), reason)

    owner = json.loads(originals["owner.json"])
    owner["owner"]["worker_session"] += 1
    altered("other-session", "owner.json", _canonical(owner), "owner identity")
    data = originals[segment].splitlines(keepends=True)
    data[-2], data[-1] = data[-1], data[-2]
    altered("reordered", segment, b"".join(data), "frame order")
    data = originals[segment].splitlines(keepends=True)
    row = json.loads(data[-1])
    frame = bytes.fromhex(row["bytes"])
    changed = frame.replace(b"RESUME_UNSENT_COMMIT_PENDING", b"RESUME_UNSENT_COMMIT_CHANGED")
    assert changed != frame and len(changed) == len(frame)
    row["bytes"] = changed.hex()
    altered("wrong-digest", segment, b"".join(data[:-1]) + _canonical(row) + b"\n", "frame digest mismatch")
    row["digest"] = sha256(changed).hexdigest()
    # A valid digest cannot make a changed code match the fixture's expected
    # rejection. This is a consistency check, not a second receipt archive.
    altered("rehashed-refusal", segment, b"".join(data[:-1]) + _canonical(row) + b"\n",
            "original receipt lacks matching private input")
    assert baseline == check("complete-again", args.complete, args.complete_pin)
    check("gap-again", args.gap, args.gap_pin, "SUFFIX_NOT_FULLY_DURABLE")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Python assertions required")
    if sys.argv[1:2] == ["review"]:
        review(sys.argv[2:])
    else:
        parser = argparse.ArgumentParser(description=__doc__, epilog="Use review --help for read-only checks.")
        mode = parser.add_mutually_exclusive_group()
        mode.add_argument("--full", action="store_true", help="Flush at a real receipt using deeper synthetic bids")
        mode.add_argument("--durable-refusals", action="store_true",
                          help="Require each shallow refusal on disk through input 48")
        for name in ("bin-dir", "pg-bin", "test-owner", "evidence"):
            parser.add_argument("--" + name, type=Path, required=True)
        options = vars(parser.parse_args())
        full = options.pop("full")
        forwarded = [sys.argv[0]]
        if options.pop("durable_refusals"):
            forwarded.append("--durable-refusals")
        for name, path in options.items():
            forwarded.extend(("--" + name.replace("_", "-"), str(path)))
        with patch.object(sys, "argv", forwarded):
            capture(full)
