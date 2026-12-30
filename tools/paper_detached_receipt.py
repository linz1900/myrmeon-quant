"""Test parent for one stopped, witnessed PAPER refusal. No executable recovery."""
import json
import os
import subprocess
import time

from check_strategy_paper import read
from paper_inflight_journal import _snapshot
from paper_pending_replacement import inventory, pin_folder, save_new
from paper_postsync_checkpoint import digest, encode, sealed
from paper_postsync_handoff import stopped_check
from paper_stopped_copy import StoppedCopy


class DetachedReceipt(StoppedCopy):
    def prepare(self, raw):
        # Keep the original checkpoint as the only target. No unpublished copy.
        self.original = raw
        state = json.loads(raw)
        empty = digest(encode(dict(schema="myrmeon-worker-pending-identity/1", pending_decisions={})))
        progress = dict(state["resume"], pending_decisions={}, pending_digest=empty, input_cursor=8)
        self.expected = sealed(dict(state, checkpoint_generation=7, resume=progress))
        assert not progress["clean_close"] and progress["accepted_cursor"] == state["accepted_cursor"] == 28
        assert state["account"]["economic_revision"] == 25
        assert state["account"]["cash_free"] == "198.899" and state["account"]["base_free"] == "1"

    def bind(self, lane, db, saved):
        super().bind(lane, db, saved)
        self.lane = lane
        self.db = db
        self.exe = saved["first_fee_owner"]
        assert self.exe == lane.parent / "fixture-service.exe" and lane.name == "prepared"
        assert lane.parent.name.startswith("shared-paper-") and digest(self.exe.read_bytes()) == self.reviewer_pin
        original = saved["check_stopped_receipt"]
        consumed = stopped_check(self.capture, True)

        def observe(row, sibling, state, epoch):
            if epoch == 4:
                return original(row, sibling, state, epoch)
            assert epoch == 5 and self.visits in ([4, 4], [4, 4, 5])
            consumed(row, sibling, state, epoch)
            assert self.live.read_bytes() == self.expected == sealed(state)
            assert self.live.stat().st_mtime_ns == self.committed_at
            assert row["resume_verified"] == self.witness["owner"]["resume_verified"]
            assert not row["active"] and not row["worker_ready"] and row["worker_session"] is None
            assert inventory(self.capture) == self.inputs
            self.visits.append(epoch)

        saved.update(receive_while_detached=self.receive, check_stopped_receipt=observe)

    def review(self, observation, state, epoch):
        assert epoch == 4 and len(self.visits) < 2
        if self.visits:
            assert self.observation == observation
        self.observation = observation
        self.visits.append(epoch)
        assert self.original == sealed(state)
        save_new(self.root / f"blocked-{len(self.visits)}.json", encode(observation))

    def launch(self, label, *, cut=None, mismatch=None, refusal=None):
        before = self.live.read_bytes(), self.live.stat().st_mtime_ns
        assert digest(self.exe.read_bytes()) == self.reviewer_pin
        assert inventory(self.capture) == self.inputs and pin_folder(self.capture) == self.pin
        env = dict(SystemRoot=os.environ["SystemRoot"], TEMP=str(self.root), TMP=str(self.root),
                   MYRMEON_TEST_SUFFIX_SHA256=self.pin, MYRMEON_TEST_CHECKPOINT_SHA256=digest(before[0]),
                   MYRMEON_TEST_DETACHED_SHA256=self.permit)
        if mismatch:
            env[mismatch] = "0" * 64
        if cut:
            env["MYRMEON_TEST_RECEIPT_CUT"] = cut
        command = [self.exe, "--exact", "worker::suffix_review::postsync_consume::paper_postsync_detached",
                   "--ignored", "--nocapture", "--test-threads=1"]
        log = self.root / (label + ".log")
        with log.open("xb") as output:
            child = subprocess.Popen(command, cwd=self.capture, env=env, stdin=subprocess.PIPE, stdout=output,
                                     stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
            try:
                if cut:
                    limit = time.monotonic() + 15
                    while ("RECEIPT_CUT " + cut).encode() not in log.read_bytes():
                        assert child.poll() is None and time.monotonic() < limit, log.read_bytes()[-620:]
                        time.sleep(.04)
                    assert self.live.read_bytes() == (self.original if cut == "PRE_COMMIT" else self.expected)
                    self.launch(label + "-contender", refusal="detached owner busy")
                    assert child.poll() is None
                    child.kill()
                    assert child.wait(8) != 0
                else:
                    child.wait(15)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(8)
                child.stdin.close()
        result = log.read_text(encoding="utf8")
        assert "running 1 test" in result
        if cut or refusal:
            assert "DETACHED_PROOF" not in result and child.returncode != 0
            if refusal:
                assert "DETACHED_REFUSED" in result and refusal in result, result[-700:]
        else:
            assert child.returncode == 0 and result.count("DETACHED_PROOF ") == 1, result[-700:]
            proof = json.loads(result.split("DETACHED_PROOF ")[1].splitlines()[0])
            assert proof == dict(pin=self.pin, account=json.loads(self.original)["account"], through=8,
                                 accepted_cursor=28, checkpoint=digest(self.expected), generation=7,
                                 send_authority=False, duplicate="BLOCKED", outcome="ALREADY_CONSUMED")
        if cut != "POST_COMMIT":
            assert before == (self.live.read_bytes(), self.live.stat().st_mtime_ns)
        print("PASS detached", label, refusal or cut or "ALREADY_CONSUMED", flush=True)

    def receive(self, path, sql):
        assert self.visits == [4, 4] and self.live == path and path.read_bytes() == self.original
        assert read(self.registry) == self.registration and _snapshot(self.db, 4) == (self.stream, *sql)
        assert sql[1][:30] == self.events and len(sql[1]) == 31
        assert (self.lane / "fixture-cut").read_text() == "shared-restored-4"
        assert self.live.parent == self.registry.with_suffix(".workers") / self.witness["owner"]["validation_digest"] / "resume-3"
        assert not (self.lane / "service-5.json").exists()
        original = {n: digest((self.lane / n).read_bytes()) for n in (
            "service-4.json", "approvals.json", "venue-tape.jsonl", self.registry.name)}
        evidence = encode(dict(owner=self.witness["owner"], observation=self.observation,
                               config=original["service-4.json"], approvals=original["approvals.json"],
                               registry=original[self.registry.name], capture=self.pin, stream=self.stream,
                               epoch=4, head=sql[1][-1]["event_id"]))
        self.permit = digest(evidence)
        save_new(self.root / "witness-4.json", evidence)
        save_new(self.lane.parent / "detached-witness.json", evidence)
        save_new(self.lane.parent / "detached-owner.lock", b"")
        for field, reason in (("SUFFIX", "suffix pin"), ("DETACHED", "detached parent pin"),
                              ("CHECKPOINT", "checkpoint changed after observation")):
            self.launch("wrong-" + field, mismatch="MYRMEON_TEST_" + field + "_SHA256", refusal=reason)
        self.launch("interrupted-before", cut="PRE_COMMIT")
        assert path.read_bytes() == self.original
        self.launch("interrupted-after", cut="POST_COMMIT")
        assert path.read_bytes() == self.expected
        self.committed_at = path.stat().st_mtime_ns
        self.launch("retry-1")
        self.launch("retry-2")
        assert all(digest((self.lane / n).read_bytes()) == pin for n, pin in original.items())
        assert _snapshot(self.db, 4) == (self.stream, *sql)
        save_new(self.root / "received.json", path.read_bytes())
        return self.expected

    def finish(self, path):
        assert self.visits == [4, 4, 5, 5] and path == self.live
        assert self.live.read_bytes() == self.expected and self.live.stat().st_mtime_ns == self.committed_at
        assert inventory(self.capture) == self.inputs and pin_folder(self.capture) == self.pin
        final = read(self.registry)
        cmd = "fresh-after-zero-ack-5"
        assert final["receipts"].pop(cmd)["reply"]["reason"] == "RESUME_PAUSED_OWNER_REQUIRED"
        assert final == self.registration
        stream, marks, rows = _snapshot(self.db, 5)
        assert stream == self.stream and marks[-2:] == [[4, 31], [5, 32]]
        assert rows[:30] == self.events and [e["type"] for e in rows[30:]] == ["RECOVERY_OBSERVED"] * 2
        proof = dict(heads=marks, capture=self.pin, stopped=self.permit, prior=digest(self.original),
                     checkpoint=digest(self.expected), visits=self.visits, owner=self.reviewer_pin,
                     input_cursor=8, accepted_cursor=28, economic_revision=25, clean_close=False,
                     send_authority=False, final=rows[-1]["event_id"])
        save_new(self.root / "verified.json", encode(proof))
        print("PASS managed receipt consumed once, epoch 5 stayed stopped through a fresh bid", proof, flush=True)
