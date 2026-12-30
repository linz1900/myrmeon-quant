"""Parent-held evidence and process checks for the disposable PAPER refusal cut.

Only the live fixture writer can supply the pre-socket frame. Never reconstruct
that evidence from a stopped Service or publish the receipt into its lane.
"""

from concurrent.futures import ThreadPoolExecutor
import ctypes
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory

from check_strategy_paper import EXE, cli, read
from paper_inflight_journal import _IDENTITY
from paper_pause_witness import _canonical


_PINS = ("strategy_id", "strategy_version", "install_id", "manifest_digest", "program_digest", "validation_digest")
_digest = cli["_desk_digest"]


def _same(label, actual, expected):
    """Report only the first divergent field, never a document or its values."""
    if type(actual) is not type(expected):
        raise AssertionError(f"{label} type mismatch")
    if isinstance(expected, dict):
        if actual.keys() != expected.keys():
            raise AssertionError(f"{label} field mismatch {sorted(actual.keys() ^ expected.keys())}")
        for key in expected:
            _same(f"{label}.{key}", actual[key], expected[key])
    elif actual != expected:
        raise AssertionError(f"{label} mismatch")


def _diagnostic(stderr):
    # Only surface a short native error line. Refuse documents and paths.
    lines = stderr.decode("utf-8", errors="replace").splitlines()
    return next((s for s in lines if re.fullmatch(r"[A-Za-z0-9 ._():,=-]{1,220}", s)), "no safe diagnostic")


def _temporary(root):
    return TemporaryDirectory(prefix="myrmeon-receipt-", dir=root)


def _snapshot(path):
    return path.read_bytes(), path.stat().st_mtime_ns


class HeldRejection:
    def __init__(self, root, resources):
        self.root = root.resolve()
        self.directory = Path(resources.enter_context(_temporary(self.root)))
        self.worker = self.root / ("myrmeon-strategy-worker" + EXE)
        self.binary_digest = sha256(self.worker.read_bytes()).digest()
        self.env = dict(SystemRoot=os.environ["SystemRoot"], TEMP=str(self.root), TMP=str(self.root),
                        MYRMEON_R1_TEST_ROOT=str(self.root))

    def capture(self, lane, active, status, held, worker_handle):
        # Confirm that the live PID is running the very image we will restart.
        size = ctypes.c_uint32(32768)
        name = ctypes.create_unicode_buffer(size.value)
        query = ctypes.windll.kernel32.QueryFullProcessImageNameW
        if not query(ctypes.c_void_p(worker_handle), 0, name, ctypes.byref(size)):
            raise ctypes.WinError()
        assert Path(name.value).samefile(self.worker)
        assert sha256(self.worker.read_bytes()).digest() == self.binary_digest
        assert active["stage"] == "ACTIVE" and active["worker_ready"] and not active["stopped"]
        assert (lane / "fixture-hold-rejection").is_file() and not (lane / "fixture-release-rejection").exists()
        assert status["restore_epoch"] == 3
        assert status["auth_generation"] == status["gateway_auth_generation"] == active["generation"]
        self.frame = (lane / "receipt-held.json").read_bytes()
        self.held = json.loads(self.frame)
        _same("pre-socket frame", self.held, held)
        self.entry = read(lane / "service-status.paper-registry.json")["entries"][active["strategy_id"]]
        assert self.entry["stage"] == "RESUMING_PAUSE"
        attempt = self.entry["resume_attempt"]
        launch = attempt["request"]
        ready = read(lane / "service-ready.json")
        assert ready["restore_epoch"] == 3 and ready["mode"] == "PAPER"
        assert attempt["writer"] == ready["current_writer"]
        assert ready["writer_instance_id"] == launch["writer_instance_id"] == status["writer_instance_id"]
        assert self.entry["worker_resume_epoch"] == attempt["epoch"] == launch["service_epoch"] == 3
        assert launch["target_auth_generation"] == active["generation"]
        _same("active verified", active["resume_verified"], self.entry["resume_verified"])
        assert active["worker_session"] == held["owner_session"] == active["resume_verified"]["worker_session"]
        for key in _PINS:
            assert active[key] and active[key] == self.entry[key], key
            if key != "strategy_version":
                assert launch[key] == active[key], key
        self.owner = dict({k: active[k] for k in _PINS}, worker_session=active["worker_session"],
                          auth_generation=active["generation"], service_epoch=status["restore_epoch"],
                          stream_id=launch["stream_id"])
        self.path, = lane.rglob("resume-3/private-state.json")
        self.raw = self.path.read_bytes()
        self.owner["checkpoint_digest"] = self._checkpoint_digest(self.raw)

    def seal(self, lane):
        assert (lane / "receipt-held.json").read_bytes() == self.frame
        assert not (lane / "fixture-release-rejection").exists()
        # The normal Worker saves one more non-clean image at EOF. Derive
        # the only permitted successor from the pinned live bytes. Never
        # accept a new input, state change or pause under a fresh seal.
        previous = json.loads(self.raw)
        old = previous.pop("checkpoint_digest")
        assert old == self.owner["checkpoint_digest"] == _digest(previous)
        generation = previous["checkpoint_generation"]
        previous["checkpoint_generation"] = generation + 1
        previous["checkpoint_digest"] = _digest(previous)
        expected = _canonical(previous)
        closed = self.path.read_bytes()
        _same("non-clean EOF checkpoint", json.loads(closed), previous)
        assert closed == expected
        self.raw = closed
        self.owner["checkpoint_digest"] = self._checkpoint_digest(closed)
        print("PASS live checkpoint to non-clean EOF, only generation and seal changed",
              generation, previous["checkpoint_generation"], old, self.owner["checkpoint_digest"], flush=True)
        assert sha256(self.worker.read_bytes()).digest() == self.binary_digest

    def _checkpoint_digest(self, raw):
        state = json.loads(raw)
        seal = state.pop("checkpoint_digest")
        assert seal == _digest(state)
        resume = state["resume"]
        assert not resume["clean_close"] and resume["owner_session"] == self.owner["worker_session"]
        assert resume["input_cursor"] + 1 == self.held["worker_input_cursor"]
        assert resume["service_epoch"] == self.owner["service_epoch"]
        assert resume["auth_generation"] == self.owner["auth_generation"]
        assert state["strategy_instance"] == self.owner["strategy_id"]
        assert state["manifest_digest"] == self.owner["manifest_digest"]
        assert resume["program_digest"] == self.owner["program_digest"]
        return seal

    def _request(self, lane, row, launch, stream, events):
        assert row["stage"] == "STOPPED" and not row["active"] and row["worker_pid"] is None
        entry = read(lane / "service-status.paper-registry.json")["entries"][row["strategy_id"]]
        assert entry == self.entry and row["resume_verified"] == entry["resume_verified"]
        assert entry["resume_attempt"]["request"] == launch and launch["stream_id"] == stream
        blocked = row["receipt_recovery"]
        assert blocked["owner_session"] == entry["resume_verified"]["worker_session"]
        assert blocked["service_epoch"] == launch["service_epoch"]
        raw = self.path.read_bytes()
        assert raw == self.raw and (lane / "receipt-held.json").read_bytes() == self.frame
        confirmed = dict({k: row[k] for k in _PINS}, worker_session=blocked["owner_session"],
                         auth_generation=launch["target_auth_generation"], service_epoch=blocked["service_epoch"],
                         stream_id=stream, checkpoint_digest=self._checkpoint_digest(raw))
        _same("stopped owner", confirmed, self.owner)
        return dict(schema="myrmeon-held-rejection/1", owner=self.owner, confirmed=confirmed,
                    verified=entry["resume_verified"], blocked=blocked, held=self.held,
                    events=[e for e in events if e["stream_epoch"] == 3],
                    checkpoint_sha256=sha256(raw).hexdigest())

    def _expected(self, request):
        blocked = request["blocked"]
        fields = ("last_decision_key", "decision_key", "payload_digest", "code", "input_cursor",
                  "accepted_cursor", "economic_cursor", "economic_event_id")
        pending = _digest(dict(schema="myrmeon-worker-pending-identity/1", pending_decisions={}))
        return dict({k: blocked[k] for k in fields}, schema="myrmeon-read-only-rejection/1",
                    status="RECONCILED_READ_ONLY", request_digest=self.pin, owner=self.owner,
                    receipt=self.held["receipt"], worker_economic_cursor=None, original_delivery="UNKNOWN",
                    delivered_receipt_cursor=self.held["worker_input_cursor"],
                    pending_decisions={}, pending_digest=pending, resolution_count=1, send_authority=False)

    def _prepare(self, folder):
        (folder / "checkpoint.json").write_bytes(self.raw)
        (folder / "request.json").write_bytes(self.request_bytes)
        (folder / "resolution.json").touch(exist_ok=False)
        (folder / "owner.lock").touch(exist_ok=False)

    def _command(self, folder, pin, *options):
        return dict(args=[self.worker, "--recover-paper-rejection", folder, pin, *options],
                    env=self.env, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                    creationflags=subprocess.CREATE_NO_WINDOW)

    def _deny(self, label, folder, pin, *options):
        record = folder / "resolution.json"
        before = _snapshot(record) if record.exists() else None
        result = subprocess.run(**self._command(folder, pin, *options), stdin=subprocess.DEVNULL, timeout=10)
        assert result.returncode == 1 and not result.stdout, (label, result.returncode)
        assert result.stderr.startswith(b"read-only receipt failed: "), (label, _diagnostic(result.stderr))
        if label.startswith("simultaneous "):
            assert b"another receipt owner is active" in result.stderr, (label, _diagnostic(result.stderr))
        assert (_snapshot(record) if record.exists() else None) == before, label

    def _refusals(self):
        folder = self.directory
        path = folder / "request.json"
        self._deny("wrong external pin", folder, "0" * 64, "--hold-after-sync")
        for section, key, replacement in (
                ("owner", "worker_session", self.owner["worker_session"] + 1),
                ("confirmed", "auth_generation", self.owner["auth_generation"] + 1),
                ("confirmed", "strategy_version", self.owner["strategy_version"] + "-other"),
                ("blocked", "payload_digest", "0" * 64),
                ("blocked", "delivered_receipt_cursor", self.held["worker_input_cursor"]),
                ("held.receipt", "accepted_cursor", self.held["receipt"]["accepted_cursor"] + 1),
                ("held.receipt.disposition", "code", "OTHER_REJECTION"),
                ("confirmed", "install_id", "paper-" + "0" * 64),
                ("confirmed", "program_digest", "0" * 64),
                ("blocked", "decision_key", "0" * 64),
                ("blocked", "input_cursor", self.held["worker_input_cursor"]),
                ("held", "worker_input_cursor", self.held["worker_input_cursor"] + 1),
                ("held", "owner_session", self.owner["worker_session"] + 1),
                ("held.receipt", "decision_key", "0" * 64),
                ("proposal", "DECISION_ACCEPTED", "0.9"),
                ("proposal", "DECISION_REJECTED", "0.9"),
                ("events", "ORDER_ACKNOWLEDGED", None),
                ("events", "DECISION_REJECTED", None)):
            changed = json.loads(self.request_bytes)
            if section in ("proposal", "events"):
                events = changed["events"]
                index, = [i for i, event in enumerate(events) if event["type"] == key]
                if section == "events":
                    events.pop(index)
                else:
                    # Keep the outer DomainEvent self-consistent. It must still
                    # agree with the original decision and checkpoint anchors.
                    event = events[index]
                    event["payload"]["original_proposal"]["actions"][0]["qty"] = replacement
                    event["payload_digest"] = _digest(event["payload"])
                    event["event_id"] = _digest({k: event[k] for k in _IDENTITY})
            else:
                target = changed
                for part in section.split("."):
                    target = target[part]
                target[key] = replacement
            assert _digest(changed) != self.pin
            path.write_bytes(_canonical(changed))
            self._deny(f"{section}.{key}", folder, _digest(changed), "--hold-after-sync")
            path.write_bytes(self.request_bytes)
        checkpoint = folder / "checkpoint.json"
        checkpoint.write_bytes(self.raw + b" ")
        self._deny("changed raw checkpoint", folder, self.pin, "--hold-after-sync")
        checkpoint.write_bytes(self.raw)
        assert (folder / "resolution.json").read_bytes() == b""
        print("PASS refused altered identity, decision, held frame, journal, checkpoint and request pin", flush=True)

    def _interrupt(self, expected, gate, *, before_save):
        command = self._command(self.directory, self.pin, "--hold-before-save" if before_save else "--hold-after-sync")
        marker = b"STAGED\n" if before_save else b"SYNCED\n"
        empty = _snapshot(self.record)
        assert not empty[0]
        with ThreadPoolExecutor(max_workers=1) as pool, subprocess.Popen(**command, stdin=subprocess.PIPE) as child:
            try:
                signal = pool.submit(child.stdout.readline).result(timeout=15)
                if signal != marker:
                    if not signal:
                        code = child.wait(timeout=5)
                        raise AssertionError(("before sync", code, _diagnostic(child.stderr.read())))
                    raise AssertionError("unexpected output before sync")
                assert child.poll() is None
                if before_save:
                    assert _snapshot(self.record) == empty
                else:
                    self.ack = self.record.read_bytes()
                    _same("synced resolution", json.loads(self.ack), expected)
                    assert self.ack == _canonical(expected)
                    self.ack_pin = sha256(self.ack).hexdigest()
                self._deny("simultaneous reader", self.directory, self.pin)
                self._deny("simultaneous owner", self.directory, self.pin, "--hold-after-sync")
                gate()
                assert child.poll() is None
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=8)
            assert child.returncode != 0 and not child.stdout.read()
        if before_save:
            assert _snapshot(self.record) == empty
            self._deny("unsaved receipt", self.directory, self.pin)
            print("PASS killed after matching the pending decision, before save, no receipt available", flush=True)
            return
        assert self.record.read_bytes() == self.ack
        self.modified = self.record.stat().st_mtime_ns
        self._deny("second admission", self.directory, self.pin, "--hold-after-sync")
        print("PASS interrupted after synced refusal, concurrent owner denied before any normal response",
              "request", self.pin, "resolution", self.ack_pin, flush=True)

    def _bad_records(self):
        # Damage only disposable copies. The actual synced receipt remains intact.
        with _temporary(self.root) as temp:
            folder = Path(temp)
            self._prepare(folder)
            path = folder / "resolution.json"
            require = ("--expect-resolution", self.ack_pin)
            path.unlink()
            self._deny("missing receipt", folder, self.pin, *require)
            path.touch(exist_ok=False)
            self._deny("empty receipt", folder, self.pin, *require)
            self._deny("empty readback", folder, self.pin)
            for data in (self.ack[:-1], _canonical(dict(json.loads(self.ack), decision_key="0" * 64))):
                path.write_bytes(data)
                self._deny("conflicting receipt", folder, self.pin)
                self._deny("overwrite conflicting receipt", folder, self.pin, "--hold-after-sync")
                self._deny("lost pinned receipt", folder, self.pin, *require)
            path.write_bytes(self.ack)
            self._deny("wrong receipt pin", folder, self.pin, "--expect-resolution", "0" * 64)
        print("PASS missing, empty, truncated, conflicting and incorrectly pinned receipts refused", flush=True)

    def verify(self, lane, epoch, row, launch, stream, events, gate):
        assert epoch in (4, 5) and lane.resolve().parent == self.root
        assert not self.directory.is_relative_to(lane.resolve())
        assert sha256(self.worker.read_bytes()).digest() == self.binary_digest
        request = self._request(lane, row, launch, stream, events)
        if epoch == 4:
            self.pin = _digest(request)
            self.request_bytes = _canonical(request)
            self.record = self.directory / "resolution.json"
            self._prepare(self.directory)
            self._refusals()
            expected = self._expected(request)
            self._interrupt(expected, gate, before_save=True)
            self._interrupt(expected, gate, before_save=False)
            self._bad_records()
        else:
            assert _digest(request) == self.pin and _canonical(request) == self.request_bytes
        options = ("--expect-resolution", self.ack_pin) if epoch == 5 else ()
        for _ in range(2):
            assert _snapshot(self.record) == (self.ack, self.modified)
            result = subprocess.run(**self._command(self.directory, self.pin, *options),
                                    stdin=subprocess.DEVNULL, timeout=10)
            assert result.returncode == 0, ("receipt readback", epoch, result.returncode, _diagnostic(result.stderr))
            assert result.stdout in (self.ack, self.ack + b"\n"), "noncanonical receipt output"
            assert _snapshot(self.record) == (self.ack, self.modified)
            assert (self.directory / "request.json").read_bytes() == self.request_bytes
            assert (self.directory / "checkpoint.json").read_bytes() == self.raw
        assert sha256(self.worker.read_bytes()).digest() == self.binary_digest
        print("PASS same-owner read-only receipt, unchanged across two retries", epoch,
              "input", row["receipt_recovery"]["input_cursor"], "receipt", self.held["worker_input_cursor"],
              "original delivery unknown, no send authority", flush=True)
