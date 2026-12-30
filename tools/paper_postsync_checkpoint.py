"""Interrupt the Runtime receipt matcher before and after an isolated checkpoint commit.

This test needs existing pins from the controlled PAPER parent. It never starts a
Service, connects to a venue or writes a managed state directory.
"""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import time

from paper_pending_replacement import inventory, pin_folder, save_new
from paper_postsync_consume import encode


def digest(raw):
    return sha256(raw).hexdigest()


def sealed(data):
    body = dict(data)
    body.pop("checkpoint_digest", None)
    return encode(dict(body, checkpoint_digest=digest(encode(body))))


def run(args):
    exe = args.reviewer.resolve(strict=True)
    capture = args.capture.resolve(strict=True)
    assert digest(exe.read_bytes()) == args.reviewer_pin.lower()
    before = inventory(capture)
    pin = args.capture_pin
    assert len(before) == 11 and pin_folder(capture) == pin
    root = args.evidence.resolve()
    assert not root.is_relative_to(capture)
    root.mkdir(exist_ok=False)
    original = (capture / "closed.json").read_bytes()
    start = json.loads(original)
    assert sealed(start) == original and start["checkpoint_generation"] == 6
    r = start["resume"]
    assert r["input_cursor"] == 7 and r["accepted_cursor"] == start["accepted_cursor"] == 28
    assert r["clean_close"] is False and len(r["pending_decisions"]) == 1
    cleared = digest(encode(dict(schema="myrmeon-worker-pending-identity/1", pending_decisions={})))
    expected = sealed(dict(start, checkpoint_generation=7,
                           resume=dict(r, input_cursor=8, pending_decisions={}, pending_digest=cleared)))
    end = json.loads(expected)
    # Include every original byte of engine state, account evidence, source cuts
    # and dedup state in the independent expected copy.
    assert start["state_bytes"] == end["state_bytes"] and start["account"] == end["account"]
    assert start["account"]["economic_revision"] == 25
    assert start["account"]["base_free"] == "1" and start["account"]["cash_free"] == "198.899"
    print("Expected", digest(original), "->", digest(expected), "capture", pin, flush=True)
    test = "worker::suffix_review::postsync_consume::paper_postsync_checkpoint"
    cmd = [exe, "--exact", test, "--ignored", "--nocapture", "--test-threads=1"]
    flags = dict(stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)

    def case(label, initial):
        target = root / label
        folder = target / "capture"
        folder.mkdir(parents=True)
        for name in before:
            path = folder / name
            save_new(path, (capture / name).read_bytes())
            path.chmod(0o444)
        assert pin_folder(folder) == pin
        slot = target / ("receipt-copy-" + pin)
        slot.mkdir()
        save_new(slot / "writer.lock", b"")
        save_new(slot / "unpublished.bin", initial)
        return folder, slot / "unpublished.bin", inventory(folder)

    def env(cut=None, prior=None):
        e = dict(SystemRoot=os.environ["SystemRoot"], TMP=str(root), TEMP=str(root),
                 MYRMEON_TEST_SUFFIX_SHA256=pin)
        if cut:
            e["MYRMEON_TEST_RECEIPT_CUT"] = cut
        if prior:
            e["MYRMEON_TEST_CHECKPOINT_SHA256"] = prior
        return e

    def check(context, label, *, refusal=None, prior=None, outcome="ALREADY_CONSUMED"):
        folder, path, inputs = context
        old = (path.read_bytes(), path.stat().st_mtime_ns)
        child = subprocess.run(cmd, cwd=folder, env=env(prior=prior), stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, timeout=12, **flags)
        save_new(root / (label + ".log"), child.stdout)
        log = child.stdout.decode()
        assert "running 1 test" in log and inventory(folder) == inputs
        if refusal or outcome == "ALREADY_CONSUMED":
            assert (path.read_bytes(), path.stat().st_mtime_ns) == old
        if refusal:
            assert child.returncode and "CHECKPOINT_REFUSED" in log and refusal in log, log[-800:]
            assert "CHECKPOINT_PROOF" not in log
            print("PASS refused", label, refusal, flush=True)
            return
        assert not child.returncode and log.count("CHECKPOINT_PROOF ") == 1, log[-800:]
        proof = json.loads(log.split("CHECKPOINT_PROOF ")[1].splitlines()[0])
        assert path.read_bytes() == expected
        assert proof == dict(pin=pin, accepted_cursor=28, through=8, generation=7, checkpoint=digest(expected),
                             duplicate="BLOCKED", outcome=outcome, account=start["account"], send_authority=False)
        print("PASS", label, outcome, "input 8 accepted 28, unclean, no authority", flush=True)

    def cut(context, phase):
        folder, path, inputs = context
        log = root / (phase + ".log")
        with log.open("xb") as output:
            child = subprocess.Popen(cmd, cwd=folder, env=env(cut=phase), stdin=subprocess.PIPE,
                                     stdout=output, **flags)
            try:
                deadline = time.monotonic() + 15
                while ("RECEIPT_CUT " + phase).encode() not in log.read_bytes():
                    assert child.poll() is None and time.monotonic() < deadline, log.read_bytes()[-640:]
                    time.sleep(0.025)
                assert child.poll() is None
                assert path.read_bytes() == (original if phase == "PRE_COMMIT" else expected)
                check(context, phase + "-contender", refusal="copy busy")
                assert child.poll() is None
                child.kill()
                assert child.wait(timeout=8) != 0
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=8)
                child.stdin.close()
        assert b"CHECKPOINT_PROOF" not in log.read_bytes()
        assert path.read_bytes() == (original if phase == "PRE_COMMIT" else expected)
        assert inventory(folder) == inputs
        print("PASS terminated before reply", phase, "generation", json.loads(path.read_bytes())["checkpoint_generation"], flush=True)

    interrupted = case("interrupted", original)
    cut(interrupted, "PRE_COMMIT")
    cut(interrupted, "POST_COMMIT")
    check(interrupted, "cold-readback")
    check(interrupted, "cold-again", prior=digest(expected))
    direct = case("direct", original)
    check(direct, "direct-commit", outcome="APPLIED")
    check(direct, "direct-again", prior=digest(expected))
    assert direct[1].read_bytes() == interrupted[1].read_bytes()
    check(case("stale", original), "stale", refusal="checkpoint changed after observation", prior=digest(expected))
    for name, bad in [
            ("still-pending", dict(end, resume=dict(r, input_cursor=8))),
            ("changed-cash", dict(end, account=dict(start["account"], cash_free="199"))),
            ("new-acceptance", dict(end, accepted_cursor=30, resume=dict(end["resume"], accepted_cursor=30))),
            ("clean-close", dict(end, resume=dict(end["resume"], clean_close=True)))]:
        check(case(name, sealed(bad)), name, refusal="unexpected checkpoint copy")
    assert inventory(capture) == before and pin_folder(capture) == pin
    print("PASS unchanged capture, matched direct and interrupted checkpoints", digest(expected), flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("reviewer", "capture"):
        parser.add_argument("--" + name, type=Path, required=True)
        parser.add_argument("--" + name + "-pin", required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    run(parser.parse_args())
