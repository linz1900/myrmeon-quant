"""Read-only, test-only receipt projection over a pinned shared PAPER capture."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess

from paper_pending_replacement import inventory, pin_folder, save_new


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def controls(files):
    name = "postsync-held.json"
    held = json.loads(files[name])
    yield "identity", {name: encode(dict(held, owner_session=0))}, "worker identity"
    yield "digest", {name: encode(dict(held, digest="0" * 64))}, "held digest"
    yield "wrong-checkpoint", {"pending.json": files["accepted.json"]}, "unclean close"
    segment = "seg-00000000000000000005.mws"
    lines = files[segment].splitlines()
    last = json.loads(lines[-1])
    frame = bytes.fromhex(last["bytes"])
    changed = frame.replace(b'"accepted_cursor":30', b'"accepted_cursor":31')
    assert changed != frame
    # Re-pin the corrupt wire frame through both checksums, retaining the
    # independent original receipt so that the real Worker comparison runs.
    digest = sha256(changed).hexdigest()
    lines[-1] = encode(dict(last, bytes=changed.hex(), digest=digest))
    yield "conflict", {name: encode(dict(held, digest=digest)),
                       segment: b"\n".join(lines) + b"\n"}, "original receipt lacks matching private input"


def main():
    if not __debug__:
        raise RuntimeError("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("reviewer", "capture"):
        parser.add_argument("--" + key, type=Path, required=True)
        parser.add_argument("--" + key + "-pin", required=True)
    parser.add_argument("--evidence", type=Path, required=True, help="New isolated output directory")
    args = parser.parse_args()
    image = args.reviewer.resolve(strict=True)
    assert sha256(image.read_bytes()).hexdigest() == args.reviewer_pin.lower()
    before = inventory(args.capture)
    assert len(before) == 11 and pin_folder(args.capture) == args.capture_pin
    files = {key: (args.capture / key).read_bytes() for key in before}
    root = args.evidence.resolve()
    assert not root.is_relative_to(args.capture.resolve())
    root.mkdir(exist_ok=False)
    test = "worker::suffix_review::postsync_consume::paper_postsync_consume"

    def check(label, changes, error=None):
        folder = root / label
        folder.mkdir()
        for key, data in (files | changes).items():
            path = folder / key
            save_new(path, data)
            path.chmod(0o444)
        original = inventory(folder)
        pin = pin_folder(folder)
        if not changes:
            assert pin == args.capture_pin
        if label == "pin":
            pin = "0" * 64
        env = dict(SystemRoot=os.environ["SystemRoot"], TEMP=str(root), TMP=str(root),
                   MYRMEON_TEST_SUFFIX_SHA256=pin)
        run = subprocess.run([image, "--exact", test, "--ignored", "--nocapture", "--test-threads=1"],
                             cwd=folder, env=env, timeout=12, stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        save_new(root / (label + ".log"), run.stdout)
        output = run.stdout.decode()
        assert inventory(folder) == original and inventory(args.capture) == before
        assert "running 1 test" in output
        if error:
            assert run.returncode and "CONSUME_REFUSED" in output and "CONSUME_PROOF" not in output, output
            assert error in output, output
            print("PASS refused", label, error, flush=True)
            return
        assert run.returncode == 0 and output.count("CONSUME_PROOF ") == 1, output
        proof = json.loads(output.split("CONSUME_PROOF ")[1].splitlines()[0])
        pending = json.loads(files["pending.json"])
        assert pending["resume"]["input_cursor"] == 7 and len(pending["resume"]["pending_decisions"]) == 1
        assert pending["accepted_cursor"] == 28
        assert proof == dict(pin=pin, accepted_cursor=28, through=8, duplicate="BLOCKED",
                             account=pending["account"], send_authority=False)
        print("PASS in-memory only", proof, flush=True)

    check("original", {})
    check("pin", {}, "suffix pin")
    for case in controls(files):
        check(*case)
    print("PASS original and read-only copies unchanged")


if __name__ == "__main__":
    main()
