"""Parent-only bridge from a witnessed PAPER interruption to an unpublished receipt copy."""
import json
import os
import subprocess

from check_strategy_paper import read
from paper_inflight_journal import _snapshot
from paper_pending_replacement import inventory, pin_folder, save_new
from paper_postsync_checkpoint import digest, encode, sealed


class StoppedCopy:
    def __init__(self, root, reviewer, reviewer_pin):
        self.root, self.reviewer, self.reviewer_pin = root, reviewer, reviewer_pin
        self.capture = root / "capture"
        self.capture.mkdir()
        self.visits = []

    def bind(self, lane, db, saved):
        # Hold both identities outside the files and the Service before killing it.
        original = inventory(self.capture)
        assert len(original) == 10
        self.stream, self.heads, self.events = _snapshot(db, 3)
        self.witness = read(self.capture / "witness.json")
        assert self.events[-5:] == self.witness["events"] and self.heads[-1] == [3, 30]
        self.registry = lane / "service-status.paper-registry.json"
        self.registration = read(self.registry)
        self.check = saved["check_stopped_receipt"]

        def close(resumed):
            assert inventory(self.capture) == original
            self.live = resumed / "private-state.json"
            raw = self.live.read_bytes()
            pending = read(self.capture / "pending.json")
            assert pending["checkpoint_generation"] == 5
            assert raw == sealed(dict(pending, checkpoint_generation=6))
            save_new(self.capture / "closed.json", raw)
            self.pin = pin_folder(self.capture)
            self.inputs = inventory(self.capture)
            self.prior = digest(raw)
            self.prepare(raw)
            assert _snapshot(db, 3) == (self.stream, self.heads, self.events)

        def restored(row, sibling, state, epoch):
            assert epoch == (4, 4, 5, 5)[len(self.visits)]
            self.check(row, sibling, state, epoch)
            # The normal retry in each epoch records a refusal for the fresh
            # pair, but may not change any installation, used grant or old receipt.
            current = read(self.registry)
            if len(self.visits) % 2:
                command = f"fresh-after-zero-ack-{epoch}"
                assert command not in self.registration["receipts"]
                denied = current["receipts"][command]
                assert denied["reply"]["reason"] == "RESUME_PAUSED_OWNER_REQUIRED"
                self.registration["receipts"][command] = denied
            assert current == self.registration
            entry = self.registration["entries"][row["strategy_id"]]
            launch = entry["resume_attempt"]["request"]
            assert launch["stream_id"] == self.stream and launch["service_epoch"] == 3
            # The durable STOPPED row retains the old pause generation. The later
            # grant appears only in the launch request and the interrupted Worker.
            assert (launch["target_auth_generation"] == state["resume"]["auth_generation"]
                    == self.witness["owner"]["generation"])
            assert row["generation"] == entry["generation"]
            assert self.live.read_bytes() == (self.capture / "closed.json").read_bytes() == sealed(state)
            assert inventory(self.capture) == self.inputs and pin_folder(self.capture) == self.pin
            assert self.matches(row) and not self.matches(sibling)
            if not self.visits:
                blocked = row["receipt_recovery"]
                # Use the actual sibling with the target display ID and observation.
                impostor = dict(sibling, strategy_id=row["strategy_id"], receipt_recovery=blocked)
                assert not self.matches(impostor)
                for field, value in (("owner_session", 0), ("economic_event_id", self.events[-2]["event_id"]),
                                     ("observed_frame_digest", None), ("send_authority", True)):
                    assert not self.matches(dict(row, receipt_recovery=dict(blocked, **{field: value})))
                print("PASS rejected sibling, same name, stale owner, changed end, absent frame and authority", flush=True)
            elif len(self.visits) % 2:
                # The after-book checks have a complete new recovery row. Only the
                # original SQL prefix may supply the release for this old request.
                stream, heads, events = _snapshot(db, epoch)
                assert stream == self.stream and heads[:3] == self.heads
                assert events[:30] == self.events and len(events) == 30 + epoch - 3
            self.review(row["receipt_recovery"], state, epoch)

        saved.update(before_stopped_recovery=close, check_stopped_receipt=restored)

    def prepare(self, raw):
        folder = self.root / ("receipt-copy-" + self.pin)
        folder.mkdir()
        save_new(folder / "writer.lock", b"")
        self.copy = folder / "unpublished.bin"
        save_new(self.copy, raw)

    def matches(self, row):
        obs = row.get("receipt_recovery") or {}
        owner = self.witness["owner"]
        held = read(self.capture / "postsync-held.json")
        return (row["stage"] == "STOPPED" and not row["active"] and row["worker_session"] is None
                and row["worker_pid"] is None and not row["worker_ready"]
                and all(row.get(k) == v for k, v in owner.items() if k not in ("worker_session", "generation"))
                and obs.get("owner_session") == owner["worker_session"]
                and obs.get("reason") == "PENDING_REFUSAL_ORIGINAL_REQUIRED"
                and obs.get("observed_frame_digest") == held["digest"]
                and obs.get("economic_event_id") == self.events[-1]["event_id"]
                and obs.get("send_authority") is False)

    def review(self, observation, state, epoch):
        first = not self.visits
        prior_time = self.copy.stat().st_mtime_ns
        assert digest(self.reviewer.read_bytes()) == self.reviewer_pin
        assert digest(self.copy.read_bytes()) == self.prior
        test = "worker::suffix_review::postsync_consume::paper_postsync_checkpoint"
        env = dict(SystemRoot=os.environ["SystemRoot"], TMP=str(self.root), TEMP=str(self.root),
                   MYRMEON_TEST_SUFFIX_SHA256=self.pin, MYRMEON_TEST_CHECKPOINT_SHA256=self.prior)
        result = subprocess.run([self.reviewer, "--exact", test, "--ignored", "--nocapture", "--test-threads=1"],
                                cwd=self.capture, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, timeout=12, creationflags=subprocess.CREATE_NO_WINDOW)
        label = f"epoch-{epoch}-" + ("after" if len(self.visits) % 2 else "before")
        save_new(self.root / (label + ".log"), result.stdout)
        log = result.stdout.decode()
        assert not result.returncode and log.count("CHECKPOINT_PROOF ") == 1, log[-800:]
        proof = json.loads(log.split("CHECKPOINT_PROOF ")[1].splitlines()[0])
        empty = digest(encode(dict(schema="myrmeon-worker-pending-identity/1", pending_decisions={})))
        resume = dict(state["resume"], pending_decisions={}, pending_digest=empty, input_cursor=8)
        expected = sealed(dict(state, checkpoint_generation=7, resume=resume))
        assert self.copy.read_bytes() == expected and not resume["clean_close"]
        if not first:
            assert self.copy.stat().st_mtime_ns == prior_time
        outcome = "APPLIED" if first else "ALREADY_CONSUMED"
        assert proof == dict(pin=self.pin, through=8, generation=7, checkpoint=digest(expected),
                             accepted_cursor=28, duplicate="BLOCKED", outcome=outcome,
                             account=state["account"], send_authority=False)
        assert self.live.read_bytes() == sealed(state) and inventory(self.capture) == self.inputs
        save_new(self.root / (label + ".json"), encode(dict(observation=observation, proof=proof,
                 source=digest(sealed(state)), prior=self.prior, reviewer=self.reviewer_pin)))
        self.prior = digest(expected)
        self.visits.append(epoch)
        print("PASS stopped copy", label, outcome, self.prior, "live input 7 blocked, copy 8 unclean", flush=True)

    def finish(self, path):
        assert path == self.live and self.visits == [4, 4, 5, 5]
        assert pin_folder(self.capture) == self.pin and inventory(self.capture) == self.inputs
        assert path.read_bytes() == (self.capture / "closed.json").read_bytes()
        assert digest(self.copy.read_bytes()) == self.prior and read(self.registry) == self.registration
