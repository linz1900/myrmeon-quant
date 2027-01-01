#!/usr/bin/env python3
"""Durable, side-effect-aware command ledger and task store.

This module is the correctness core of the management MCP facade (directive section 21,
V21-12). It solves the specific defects of the previous facade:

* the old idempotency cache was a 256-entry in-memory dict; once a key was evicted a
  replay **re-executed the side effect**. Here a small in-memory index is only a cache:
  a miss always falls through to the durable receipt on disk (active directory, then
  immutable archive chunks), so an evicted key can never re-execute a still-retained
  effect,
* nothing survived a server restart. Here every accepted write command is journaled:
  ``intents/`` is written (fsync + atomic rename) *before* any side effect and the
  ``active/`` receipt (fsync + atomic rename) *after* it, so a restart can always tell
  "no effect yet" from "effect may have happened" from "effect completed",
* retention is bounded without weakening replay: the active receipt directory is
  compacted into append-only archive chunks. Archived receipts still answer replays;
  only an explicit operator purge of an archive chunk (whose effects are no longer
  retained) could ever make an old command unknown again.

On-disk layout under ``<state_dir>/ledger``::

    active/<key>.json          committed receipts (bounded count, compacted)
    intents/<key>.json         pre-side-effect intent markers (fsynced)
    archive/chunk-NNNNNN.jsonl immutable receipt chunks
    archive/chunk-NNNNNN.loc.json sealed per-chunk key -> offset/length/record-digest
    archive/index.json         chunk list + sha256 + optional locator sub-record
    archive/index-required     archive history marker (seal requires the index)
    index/manifest.json        sealed locator coverage/generation document
    index/required             locator index required marker (fail-closed switch)
    index/approvals/<ab>/<sha>.json immutable approval-use locator records
    index/tasks/<YYYYMM>/<task_id>.json bounded task summary locator (list pages)
    tasks/<task_id>.json       durable management tasks (the side effect itself)

The locator indexes are **pointers, never authority**. Every locator record is either
repairable from an authoritative record (receipt / intent / task / sealed archive chunk)
or the ledger fails closed with :class:`LedgerIntegrityError`. A missing/corrupt index
is never treated as "no history" and there is no automatic full-history scan fallback on
a required index. ``rebuild_locator_index()`` is the only explicit repair path.

Commit ordering (the crash window that matters)::

    intent (claim + approval hash, fsynced) -> [writer lock released]
    external effect (validation / control dispatch / lifecycle install)
    -> re-acquire writer lock -> receipt fsync -> locator upsert(s) -> intent removed
    LAST.

A crash after the receipt is durable but before the locator upsert leaves the intent on
disk; startup recovery re-derives the locator from the surviving intent/task, so
"receipt written, locator missing" can never be served as a miss. An intent carries a
cross-process claim (``pid`` + lease) so a second process attempting the same command
returns ``IN_FLIGHT`` instead of executing a duplicate side effect.

A "side effect" is one of:

* ``TASK``   - create a durable management task (strategy plan request / backtest job).
               Safe to recover: the deterministic task id is derived from the command
               key, so the presence of the task proves the effect started.
* ``CONTROL``- send a control command to the trusted trading service (STOP / recovery).
               Never safely retryable: an intent without a receipt becomes
               ``UNCERTAIN_EFFECT`` and every replay is refused, never re-dispatched.
"""

from __future__ import annotations

import hashlib
import errno
import copy
import threading
from collections import OrderedDict
from contextlib import contextmanager
import json
import os
import secrets
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from myrmeon_mcp_proc import pid_alive as _pid_alive

RECEIPT_SCHEMA = "myrmeon-mcp-command-receipt/1"
TASK_SCHEMA = "myrmeon-mcp-task/1"
ARCHIVE_SCHEMA = "myrmeon-mcp-ledger-archive/1"
INTENT_SCHEMA = "myrmeon-mcp-command-intent/1"
BACKTEST_REFUSAL_SCHEMA = "myrmeon-backtest-refusal/1"

#: Locator index documents. They are pointers only; the authoritative records above stay
#: the sole source of truth.
LOCATOR_SCHEMA = "myrmeon-mcp-ledger-locator/1"
LOCATOR_VERSION = 1
APPROVAL_USE_SCHEMA = "myrmeon-mcp-approval-use/1"
TASK_SUMMARY_SCHEMA = "myrmeon-mcp-task-summary/1"
CHUNK_LOCATOR_SCHEMA = "myrmeon-mcp-archive-locator/1"
INDEX_REQUIRED_SCHEMA = "myrmeon-mcp-ledger-index-required/1"

EFFECT_TASK = "TASK"
EFFECT_CONTROL = "CONTROL"
EFFECT_BACKTEST_CANCEL = "BACKTEST_CANCEL"

#: Cross-process claim lease. An external effect must complete within this window; a
#: process crash is detected independently through the pid liveness check.
DEFAULT_CLAIM_LEASE_NS = 300_000_000_000

#: Terminal management task states. Completion is judged from the real
#: ``outcome.status`` of the produced report - never from ``deterministic`` or exit 0.
TASK_QUEUED = "QUEUED"
TASK_RUNNING = "RUNNING"
TASK_SUCCEEDED = "SUCCEEDED"
TASK_ABORTED = "ABORTED"
TASK_REFUSED = "REFUSED"
TASK_FAILED = "FAILED"
TASK_INTERRUPTED = "INTERRUPTED"
TASK_CANCELLED = "CANCELLED"

BACKTEST_TERMINAL_STATES = frozenset(
    (TASK_SUCCEEDED, TASK_ABORTED, TASK_REFUSED, TASK_FAILED, TASK_INTERRUPTED, TASK_CANCELLED)
)

#: Strategy-plan lifecycle stages that mean the trusted deploy side effect completed.
STRATEGY_DEPLOYED_TASK_STATES = frozenset(
    ("INSTALLED", "WORKER_READY", "ACTIVE")
)
STRATEGY_KNOWN_TASK_STATES = frozenset(
    (
        "PLAN_RECORDED",
        "VALIDATED",
        "APPROVED",
        "INSTALL_REQUESTED",
        "INSTALLED",
        "WORKER_READY",
        "ACTIVE",
        "REJECTED",
        "STOPPED",
    )
)

SESSION_ACTIVE_STATES = frozenset((TASK_RUNNING, TASK_QUEUED, "INSTALL_REQUESTED", "ACTIVE"))

#: Bounded in-memory receipt cache. It is ONLY a cache: misses fall through to disk.
CACHE_LIMIT = 256

#: Task summary fields bounded for list pages. The full task record stays authoritative.
TASK_SUMMARY_FIELDS = (
    "task_type",
    "state",
    "mode",
    "strategy_id",
    "strategy_version",
    "command_id",
    "manifest_digest",
    "outcome_status",
    "principal",
    "created_at_ns",
    "updated_at_ns",
)
TASK_SUMMARY_STRING_LIMIT = 256


class LedgerIntegrityError(RuntimeError):
    """History is unavailable or corrupt, not evidence of an unused command ID."""


class ApprovalAlreadyUsedError(LedgerIntegrityError):
    """The same external approval was already consumed by a different command."""

    def __init__(self, detail: str, record: dict[str, Any] | None = None):
        super().__init__(detail)
        self.record = record


@dataclass
class BeginResult:
    """Outcome of the pre-effect claim decision.

    ``status`` is one of ``PROCEED``, ``REPLAY``, ``RECOVERED``, ``CONFLICT``,
    ``UNCERTAIN``, ``IN_FLIGHT``, ``APPROVAL_USED`` or ``APPROVAL_IN_FLIGHT``.
    ``IN_FLIGHT`` / ``APPROVAL_IN_FLIGHT`` are retryable: another process owns the
    durable claim, so no second side effect may be started.
    """

    status: str
    receipt: dict[str, Any] | None = None
    intent: dict[str, Any] | None = None
    detail: str = ""


def _strict_object(path: Path) -> dict[str, Any] | None:
    """Only a genuinely absent file is a miss; malformed durable data is not."""
    try:
        text = _shared_file_io(lambda: path.read_text(encoding="utf-8-sig"))
    except FileNotFoundError:
        return None
    try:
        obj = json.loads(text)
    except (ValueError, UnicodeError) as exc:
        raise LedgerIntegrityError(f"invalid ledger document: {path.name}") from exc
    if not isinstance(obj, dict):
        raise LedgerIntegrityError(f"invalid ledger object: {path.name}")
    return obj


def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _is_sha256_hex(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _is_approval_ref(value: Any) -> bool:
    """Approval identities are sha256 hex in production; legacy tests use short hex.

    The comparison is exact bytes regardless of length; the locator sharding accepts
    any non-empty hex prefix.
    """
    return (
        isinstance(value, str)
        and 1 <= len(value) <= 128
        and all(character in "0123456789abcdefABCDEF" for character in value)
    )


def _seal_body(body: dict[str, Any], seal_key: str = "index_digest") -> dict[str, Any]:
    return {**body, seal_key: sha256_text(canonical_json(body))}


def _verify_seal(document: dict[str, Any], what: str, seal_key: str = "index_digest") -> dict[str, Any]:
    seal = document.get(seal_key)
    body = {key: value for key, value in document.items() if key != seal_key}
    if not isinstance(seal, str) or seal != sha256_text(canonical_json(body)):
        raise LedgerIntegrityError(f"{what} seal mismatch")
    return body


def _bounded_value(value: Any) -> Any:
    if isinstance(value, str):
        return value if len(value) <= TASK_SUMMARY_STRING_LIMIT else value[:TASK_SUMMARY_STRING_LIMIT]
    if type(value) is int:
        return value
    if isinstance(value, dict):
        return copy.deepcopy(value)
    return value


def _fsync_directory(path: Path) -> None:
    """Best-effort directory fsync (POSIX); Windows has no portable dir fsync."""
    try:
        fd = os.open(str(path), os.O_RDONLY)
    except OSError:
        return
    try:
        os.fsync(fd)
    except OSError:
        pass
    finally:
        os.close(fd)


def _shared_file_io(operation, *, crt_read=False):
    # Windows may briefly deny a read or ReplaceFile while another process releases
    # its existing handle. Re-attempt only transient sharing/replacement failures.
    until=time.monotonic()+1.0
    while True:
        try:
            return operation()
        except PermissionError as exc:
            # Windows CRT open() may return EACCES with no Win32 code while
            # a concurrent replacement retires the file. Retry only the read.
            code = getattr(exc, "winerror", None)
            shared = code in (5, 32, 33) or (crt_read and code is None and exc.errno == errno.EACCES)
            if os.name != "nt" or not shared or time.monotonic() >= until:
                raise
            time.sleep(.01)


def atomic_write_text(path: Path, text: str) -> None:
    """Durable write: temp in same dir -> flush+fsync -> atomic replace."""
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp")
    try:
        with temp.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        _shared_file_io(lambda:os.replace(temp,path))
        _fsync_directory(path.parent)
    finally:
        try:
            if temp.exists():
                temp.unlink()
        except OSError:
            pass


def read_json(path: Path) -> dict[str, Any] | None:
    try:
        text = _shared_file_io(lambda:path.read_text(encoding="utf-8-sig"), crt_read=True)
    except FileNotFoundError:
        return None
    try:
        value = json.loads(text)
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None


@dataclass(frozen=True)
class NativeReport:
    document: dict[str, Any]
    sha256: str
    size_bytes: int
    index_sha256: str

    def proof(self) -> dict[str, Any]:
        return {"report_sha256": self.sha256, "report_size_bytes": self.size_bytes,
                "report_index_sha256": self.index_sha256}


def read_native_report(path: Path) -> NativeReport | None:
    """Take one immutable snapshot for classification and both identity checks."""
    # The page reader in turn uses the ledger's atomic file utilities.
    from myrmeon_mcp_reports import report_index

    try:
        source = _shared_file_io(path.read_bytes, crt_read=True)
        document = json.loads(source.decode("utf-8-sig"))
        if not isinstance(document, dict):
            return None
        digest = sha256_bytes(source)
        index = report_index(source, digest)
    except (FileNotFoundError, IndexError, ValueError, RecursionError):
        return None
    return NativeReport(document, digest, len(source), sha256_text(canonical_json(index)))


def has_report_proof(task: dict[str, Any]) -> bool:
    return (_is_sha256_hex(task.get("report_sha256"))
            and _is_sha256_hex(task.get("report_index_sha256"))
            and type(task.get("report_size_bytes")) is int and task["report_size_bytes"] > 0)


@contextmanager
def file_lock(path: Path, *, wait: bool = True):
    """Cross-process advisory lock. The OS releases it when the owner exits."""
    with path.open("a+b") as handle:
        if os.name == "nt":
            import msvcrt

            handle.seek(0)
            while True:
                try:
                    msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError as exc:
                    if exc.errno not in (errno.EACCES, errno.EAGAIN, errno.EDEADLK):
                        raise
                    if not wait:
                        yield False
                        return
                    time.sleep(0.025)
        else:
            import fcntl

            try:
                fcntl.flock(handle, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
            except BlockingIOError:
                yield False
                return
        try:
            yield True
        finally:
            if os.name == "nt":
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(handle, fcntl.LOCK_UN)


class DurableLedger:
    """Durable command ledger + task store rooted at one operator state directory."""

    def __init__(
        self,
        root: Path,
        max_active: int = 2048,
        initiator: str = "unknown",
        now_ns=None,
        claim_lease_ns: int = DEFAULT_CLAIM_LEASE_NS,
    ):
        self.root = root
        self._local_writer = threading.Lock()
        self.max_active = max(16, int(max_active))
        self.active_dir = root / "active"
        self.intent_dir = root / "intents"
        self.archive_dir = root / "archive"
        self.task_dir = root / "tasks"
        self.index_dir = root / "index"
        self.approval_index_dir = self.index_dir / "approvals"
        self.task_index_dir = self.index_dir / "tasks"
        self.locator_manifest_path = self.index_dir / "manifest.json"
        self.locator_required_path = self.index_dir / "required"
        self.backtest_service_lock = root / ".backtest-service.lock"
        for directory in (
            self.active_dir,
            self.intent_dir,
            self.archive_dir,
            self.task_dir,
        ):
            directory.mkdir(parents=True, exist_ok=True)
        self.instance_id = f"{initiator}-{os.getpid()}-{secrets.token_hex(6)}"
        self._now = now_ns or (lambda: time.time_ns())
        self.claim_lease_ns = max(1, int(claim_lease_ns))
        self._cache: dict[str, dict[str, Any]] = {}
        self._archive_index: dict[str, Any] | None = None
        #: reader-side memo: (locator generation, parsed archive index)
        self._archive_index_reader: tuple[int | None, dict[str, Any]] | None = None
        #: stat-keyed read caches; writers atomically replace these sealed documents so
        #: (mtime_ns, size) is the cheap cross-process validity token.
        self._manifest_read_cache: tuple[tuple[int, int], dict[str, Any]] | None = None
        self._archive_index_read_cache: tuple[tuple[int, int], dict[str, Any]] | None = None
        #: reader-side bounded LRU of immutable per-chunk key locators
        self._chunk_locator_cache: "OrderedDict[str, dict[str, Any]]" = OrderedDict()
        self._chunk_locator_cache_limit = 128
        self._tx = threading.local()
        #: key -> instance_id of an effect this process is currently executing. This is
        #: what turns a same-process duplicate dispatch into IN_FLIGHT while a restarted
        #: ledger object (crash simulation) still follows the stale-claim rules.
        self._active_claims: dict[str, str] = {}
        self.lock_stats = {
            "acquired": 0,
            "wait_ns_total": 0,
            "wait_ns_max": 0,
            "last_wait_ns": 0,
        }
        self.io_stats = {
            "chunk_verifications": 0,
            "record_reads": 0,
            "locator_reads": 0,
            "manifest_reads": 0,
            "task_summary_reads": 0,
            "intent_scans": 0,
            "full_history_scans": 0,
        }
        self.startup = {
            "instance_id": self.instance_id,
            "recovered_receipts": 0,
            "uncertain_control_intents": 0,
            "task_effects_recovered": 0,
            "running_tasks": 0,
            "interrupted_tasks": 0,
            "abandoned_intents": 0,
            "in_flight_intents": 0,
            "repaired_locators": 0,
        }

    # -- writer lock / atomic sections ---------------------------------------

    @contextmanager
    def transaction(self):
        """Reentrant writer transaction.

        Long external effects (validation, control dispatch, lifecycle install,
        supervisor start) MUST run *outside* this section: an effect is claimed by the
        durable intent first, then the writer lock is released, then the effect runs,
        then :meth:`commit` re-acquires the lock. Claim/duplicate-command/approval
        conflict decisions, receipt commit, locator upsert and intent removal stay
        inside one trusted atomic section.
        """
        with self._writer_section(validate_index=True):
            yield True

    @contextmanager
    def _writer_section(self, *, validate_index: bool):
        depth = getattr(self._tx, "depth", 0)
        if depth:
            self._tx.depth = depth + 1
            try:
                yield True
            finally:
                self._tx.depth = depth
            return
        started = time.monotonic_ns()
        with self._local_writer:
            with file_lock(self.root / ".writer.lock"):
                waited = time.monotonic_ns() - started
                self.lock_stats["acquired"] += 1
                self.lock_stats["wait_ns_total"] += waited
                self.lock_stats["last_wait_ns"] = waited
                if waited > self.lock_stats["wait_ns_max"]:
                    self.lock_stats["wait_ns_max"] = waited
                self._tx.depth = 1
                try:
                    self._archive_index = None
                    self._cache.clear()
                    if validate_index:
                        self._ensure_locator_index_locked()
                    yield True
                finally:
                    self._tx.depth = 0

    def _atomic(self):
        """Alias used by internal mutators (self-locking when called at depth 0)."""
        return self.transaction()

    def backtest_service_online(self) -> bool:
        with file_lock(self.backtest_service_lock, wait=False) as available:
            return not available

    def refresh_backtest(self, task):
        if (task.get("task_type") != "BACKTEST" or task.get("state") != TASK_RUNNING
                or task.get("backtest_service_owned")):
            return task
        path=task.get("result_path")
        report = read_native_report(Path(path)) if path else None
        pid=task.get("runner_pid") or task.get("pid")
        owner=task.get("watcher_pid")
        if report is None and any(isinstance(process,int) and process>0 and _pid_alive(process) for process in (pid,owner)):
            return task
        with self.transaction():
            current = self.get_task(task["task_id"]) or task
            if (current.get("task_type") != "BACKTEST" or current.get("state") != TASK_RUNNING
                    or current.get("backtest_service_owned")):
                return current
            return self.finalize_backtest_task(current, report, None)

    # -- identity ------------------------------------------------------------

    @staticmethod
    def command_key(tool: str, command_id: str) -> str:
        return sha256_text(f"{tool}\x00{command_id}")

    @staticmethod
    def payload_digest(payload: Any) -> str:
        return sha256_text(canonical_json(payload))

    @staticmethod
    def deterministic_task_id(key: str, payload_digest: str) -> str:
        return "task-" + sha256_text(f"{key}:{payload_digest}")[:24]

    # -- locator index: required marker / manifest / generation ---------------

    def _archive_index_path(self) -> Path:
        return self.archive_dir / "index.json"

    def _archive_marker_path(self) -> Path:
        return self.archive_dir / "index-required"

    def _task_month(self, task: dict[str, Any]) -> str:
        created = task.get("created_at_ns")
        if type(created) is not int or created <= 0:
            return "000000"
        return time.strftime("%Y%m", time.gmtime(created / 1_000_000_000))

    def _index_required(self) -> bool:
        """A ledger that ever published a locator index requires one forever.

        A pre-upgrade (legacy) ledger has no ``index/`` directory and no archive
        required marker; it keeps the documented migration fallback until the first
        mutation publishes the index. Once published, losing it is corruption and every
        query fails closed until an explicit rebuild.
        """
        try:
            if self.index_dir.exists():
                return True
        except OSError:
            return True
        return self._archive_marker_path().exists()

    def _default_manifest(self) -> dict[str, Any]:
        now = self._now()
        return {
            "schema": LOCATOR_SCHEMA,
            "version": LOCATOR_VERSION,
            "generation": 0,
            "created_at_ns": now,
            "updated_at_ns": now,
            "archive_next_sequence": 1,
            "archive_chunks": 0,
            "active_receipts": 0,
            "approval_count": 0,
            "approval_highwater_ns": 0,
            "task_counts": {"total": 0, "states": {}, "months": {}},
            "index_required": True,
        }

    def _parse_manifest(self, document: dict[str, Any]) -> dict[str, Any]:
        self.io_stats["manifest_reads"] += 1
        body = _verify_seal(document, "locator manifest")
        if body.get("schema") != LOCATOR_SCHEMA or body.get("version") != LOCATOR_VERSION:
            raise LedgerIntegrityError("invalid locator manifest schema/version")
        if body.get("index_required") is not True:
            raise LedgerIntegrityError("locator manifest does not require the index")
        for key, minimum in (
            ("generation", 1),
            ("archive_next_sequence", 1),
            ("archive_chunks", 0),
            ("active_receipts", 0),
            ("approval_count", 0),
            ("approval_highwater_ns", 0),
        ):
            value = body.get(key)
            if type(value) is not int or value < minimum:
                raise LedgerIntegrityError(f"invalid locator manifest field {key}")
        counts = body.get("task_counts")
        if (not isinstance(counts, dict)
                or type(counts.get("total")) is not int or counts["total"] < 0
                or not isinstance(counts.get("states"), dict)
                or not isinstance(counts.get("months"), dict)):
            raise LedgerIntegrityError("invalid locator task counts")
        return body

    def _read_manifest_unlocked(self, *, require: bool) -> dict[str, Any] | None:
        path = self.locator_manifest_path
        try:
            stat = _shared_file_io(path.stat)
        except (FileNotFoundError, OSError):
            stat = None
        if stat is None:
            if require:
                raise LedgerIntegrityError(
                    "locator index missing while required; operator must run an explicit rebuild"
                )
            return None
        cache_key = (stat.st_mtime_ns, stat.st_size)
        cached = self._manifest_read_cache
        if cached is not None and cached[0] == cache_key:
            return cached[1]
        document = _strict_object(path)
        if document is None:
            if require:
                raise LedgerIntegrityError(
                    "locator index disappeared while required; operator must run an explicit rebuild"
                )
            return None
        parsed = self._parse_manifest(document)
        self._manifest_read_cache = (cache_key, parsed)
        return parsed

    def _cache_manifest_read_locked(self, body: dict[str, Any] | None = None) -> None:
        try:
            stat = self.locator_manifest_path.stat()
        except OSError:
            return
        if body is None:
            document = _strict_object(self.locator_manifest_path)
            if document is None:
                return
            body = self._parse_manifest(document)
        self._manifest_read_cache = ((stat.st_mtime_ns, stat.st_size), body)

    def _load_manifest_locked(self) -> dict[str, Any] | None:
        required = self._index_required()
        return self._read_manifest_unlocked(require=required)

    def locator_manifest(self) -> dict[str, Any] | None:
        """Read the sealed locator manifest (None for a never-mutated legacy ledger)."""
        return self._read_manifest_unlocked(require=self._index_required())

    def index_required(self) -> bool:
        return self._index_required()

    def _marker_generation(self) -> int:
        document = read_json(self.locator_required_path)
        value = document.get("generation") if isinstance(document, dict) else None
        return value if type(value) is int and value >= 0 else 0

    def _write_required_marker_locked(self, generation: int) -> None:
        # The manifest is the primary generation carrier; the marker only proves that a
        # locator index was required (so deleting the index fails closed). Updating the
        # marker on every publish would add a second fsync per mutation for no gain.
        if self.locator_required_path.exists():
            return
        atomic_write_text(
            self.locator_required_path,
            canonical_json(
                {
                    "schema": INDEX_REQUIRED_SCHEMA,
                    "generation": max(int(generation), 0),
                    "created_at_ns": self._now(),
                }
            ),
        )

    @staticmethod
    def _adjust_active(counts, row, sign):
        if row.get("state") not in SESSION_ACTIVE_STATES:
            return
        key = row.get("task_type") or "UNKNOWN"
        active = counts["active_by_type"]
        active[key] = active.get(key, 0) + sign
        if active[key] == 0:
            del active[key]

    def session_activity(self, kinds, control, alerts):
        """No writer lock, replay or history scans. Advisory only, never authority."""
        if control or kinds:
            for path in self.intent_dir.glob("*.json"):
                intent = _strict_object(path)
                if intent is None:
                    continue
                if intent.get("schema") != INTENT_SCHEMA or intent.get("key") != path.stem:
                    raise LedgerIntegrityError("invalid pending intent")
                if intent.get("effect_kind") == EFFECT_CONTROL and control:
                    if intent.get("state") == "UNCERTAIN_EFFECT" or not self._claim_is_live_locked(
                        path.stem, intent, intent.get("claim")
                    ):
                        alerts.add("UNCERTAIN_CONTROL")
                elif intent.get("effect_kind") != EFFECT_CONTROL:
                    kind = "STRATEGY_PLAN" if intent.get("tool") == "submit_strategy_plan" else "BACKTEST"
                    if kind in kinds:
                        alerts.add("TASK_RECEIPT_PENDING")
        if not kinds:
            return None
        manifest = self._read_manifest_unlocked(require=self._index_required())
        if manifest is None:
            if next(self.task_dir.glob("*.json"), None) is None:
                return 0
            alerts.add("TASK_INDEX_UNAVAILABLE")
            return None
        counts = manifest["task_counts"]
        total = sum(counts["states"].get(state, 0) for state in SESSION_ACTIVE_STATES)
        if "STRATEGY_PLAN" in kinds and counts["states"].get("INSTALL_REQUESTED"):
            alerts.add("INSTALL_RECEIPT_PENDING")
        if not total:
            return 0
        active = counts.get("active_by_type")
        if (not isinstance(active, dict) or any(type(v) is not int or v < 0 for v in active.values())
                or sum(active.values()) != total):
            alerts.add("TASK_INDEX_UNVERIFIED")
            return None
        return sum(active.get(kind, 0) for kind in kinds)

    def _read_task_counts_locked(self) -> dict[str, Any]:
        """Aggregate the sealed task summary index (locator only; no history scan)."""
        counts: dict[str, Any] = {"total": 0, "states": {}, "months": {}, "active_by_type": {}}
        if not self.task_index_dir.is_dir():
            return counts
        for month_dir in sorted(self.task_index_dir.iterdir()):
            if not month_dir.is_dir():
                continue
            files = sorted(month_dir.glob("*.json"))
            counts["months"][month_dir.name] = len(files)
            counts["total"] += len(files)
            for path in files:
                summary = self._read_task_summary_path(path)
                self._adjust_active(counts, summary, 1)
                state = summary.get("state") or "UNKNOWN"
                counts["states"][state] = counts["states"].get(state, 0) + 1
        return counts

    def _next_manifest_locked(
        self,
        overrides: dict[str, Any],
        *,
        repair: bool = False,
        generation: int | None = None,
        previous: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Publish the next sealed locator manifest (generation is monotonic)."""
        if previous is None:
            try:
                previous = self._load_manifest_locked()
            except LedgerIntegrityError:
                if not repair:
                    raise
                previous = None
        base = previous or self._default_manifest()
        body = {key: value for key, value in base.items() if key != "index_digest"}
        body.update(overrides)
        body["schema"] = LOCATOR_SCHEMA
        body["version"] = LOCATOR_VERSION
        body["index_required"] = True
        previous_generation = int(base.get("generation") or 0)
        next_generation = previous_generation + 1
        if generation is not None:
            next_generation = max(next_generation, int(generation))
        body["generation"] = next_generation
        body["updated_at_ns"] = self._now()
        body.setdefault("created_at_ns", body["updated_at_ns"])
        sealed = _seal_body(body)
        self.index_dir.mkdir(parents=True, exist_ok=True)
        atomic_write_text(self.locator_manifest_path, canonical_json(sealed))
        self._write_required_marker_locked(next_generation)
        self._cache_manifest_read_locked(body)
        return sealed

    def _archive_manifest_fields_locked(self) -> dict[str, Any]:
        index = self._load_archive_index_locked()
        chunks = index.get("chunks") or []
        return {
            "archive_chunks": len(chunks),
            "archive_next_sequence": int(index.get("next_sequence") or 1),
        }

    def _approval_count_locked(self) -> int:
        if not self.approval_index_dir.is_dir():
            return 0
        return sum(1 for path in self.approval_index_dir.rglob("*.json") if path.is_file())

    def _ensure_locator_index_locked(self) -> None:
        """Initialize/migrate the locator index once, under the writer lock."""
        if self._index_required():
            self._load_manifest_locked()
            return
        self._build_locator_index_locked(rebuilding=False)

    # -- archive index -------------------------------------------------------

    def _parse_archive_index(self, document: dict[str, Any]) -> dict[str, Any]:
        seal = document.get("index_digest")
        marker = self._archive_marker_path().exists()
        if seal is not None or marker:
            body = _verify_seal(document, "archive index")
        else:
            body = {key: value for key, value in document.items() if key != "index_digest"}
        if body.get("schema") != ARCHIVE_SCHEMA or not isinstance(body.get("chunks"), list):
            raise LedgerIntegrityError("invalid archive index schema")
        names: set[str] = set()
        for chunk in body["chunks"]:
            if not isinstance(chunk, dict):
                raise LedgerIntegrityError("invalid archive chunk entry")
            name = chunk.get("file")
            digest = chunk.get("sha256")
            if (not isinstance(name, str) or Path(name).name != name or
                    not name.startswith("chunk-") or not name.endswith(".jsonl") or
                    not name[6:-6].isdigit() or name in names or
                    type(chunk.get("records")) is not int or chunk["records"] <= 0 or
                    not _is_sha256_hex(digest)):
                raise LedgerIntegrityError("invalid or duplicate archive chunk identity")
            if "bytes" in chunk and (type(chunk["bytes"]) is not int or chunk["bytes"] <= 0):
                raise LedgerIntegrityError("invalid archive chunk byte length")
            locator = chunk.get("locator")
            if locator is not None:
                if (not isinstance(locator, dict)
                        or not isinstance(locator.get("file"), str)
                        or Path(locator["file"]).name != locator["file"]
                        or not locator["file"].startswith("chunk-")
                        or not locator["file"].endswith(".loc.json")
                        or not _is_sha256_hex(locator.get("sha256"))
                        or type(locator.get("records")) is not int):
                    raise LedgerIntegrityError("invalid archive chunk locator metadata")
            names.add(name)
        sequence = body.get("next_sequence", 1)
        if type(sequence) is not int or sequence < 1:
            raise LedgerIntegrityError("invalid next archive sequence")
        return body

    def _read_archive_index_unlocked(self) -> dict[str, Any]:
        path = self._archive_index_path()
        try:
            stat = _shared_file_io(path.stat)
        except (FileNotFoundError, OSError):
            stat = None
        if stat is None:
            # After compaction, loss of index is ambiguous even if all referenced
            # chunks have been lost. Refuse new effects rather than guess.
            if self._archive_marker_path().exists() or any(self.archive_dir.glob("chunk-*.jsonl")):
                raise LedgerIntegrityError("archive index missing despite archive history")
            return {"schema": ARCHIVE_SCHEMA, "chunks": [], "next_sequence": 1}
        cache_key = (stat.st_mtime_ns, stat.st_size)
        cached = self._archive_index_read_cache
        if cached is not None and cached[0] == cache_key:
            return cached[1]
        document = _strict_object(path)
        if document is None:
            raise LedgerIntegrityError("archive index disappeared despite archive history")
        parsed = self._parse_archive_index(document)
        self._archive_index_read_cache = (cache_key, parsed)
        return parsed

    def _load_archive_index_locked(self) -> dict[str, Any]:
        if self._archive_index is None:
            self._archive_index = self._read_archive_index_unlocked()
        return self._archive_index

    def _reader_archive_index_for(self, generation: int | None) -> dict[str, Any]:
        """Reader-side archive index access.

        Validity is the archive index file's own (mtime_ns, size) token, not the locator
        generation: receipt commits bump the generation without touching the archive
        index, so a generation-keyed memo would needlessly re-parse it.
        """
        return self._read_archive_index_unlocked()

    def _publish_archive_index_locked(self, document: dict[str, Any]) -> dict[str, Any]:
        body = {key: value for key, value in document.items() if key != "index_digest"}
        sealed = _seal_body(body)
        atomic_write_text(self._archive_index_path(), canonical_json(sealed))
        self._archive_index = sealed
        try:
            stat = self._archive_index_path().stat()
            self._archive_index_read_cache = ((stat.st_mtime_ns, stat.st_size), body)
        except OSError:
            self._archive_index_read_cache = None
        return sealed

    def _next_archive_sequence(self, index: dict[str, Any]) -> int:
        return max(
            int(index.get("next_sequence", 1) or 1),
            1 + max((int(chunk["file"][6:-6]) for chunk in index["chunks"]), default=0),
        )

    def _verified_chunk_raw(
        self, chunk: dict[str, Any]
    ) -> tuple[bytes, list[dict[str, Any]], list[tuple[int, int]]]:
        """Fully verify one sealed archive chunk (rebuild/prune/recovery path only)."""
        self.io_stats["chunk_verifications"] += 1
        path = self.archive_dir / chunk["file"]
        try:
            raw = _shared_file_io(path.read_bytes)
            if sha256_bytes(raw) != chunk["sha256"]:
                raise LedgerIntegrityError(f"archive chunk digest mismatch: {path.name}")
            if not raw.endswith(b"\n"):
                raise LedgerIntegrityError(f"archive chunk incomplete: {path.name}")
            if "bytes" in chunk and len(raw) != chunk["bytes"]:
                raise LedgerIntegrityError(f"archive chunk size mismatch: {path.name}")
            records: list[dict[str, Any]] = []
            offsets: list[tuple[int, int]] = []
            position = 0
            for line in raw.split(b"\n")[:-1]:
                if not line:
                    raise LedgerIntegrityError(f"archive chunk empty line: {path.name}")
                record = self._validate_receipt(json.loads(line))
                records.append(record)
                offsets.append((position, len(line)))
                position += len(line) + 1
        except (OSError, ValueError, UnicodeError) as exc:
            raise LedgerIntegrityError(f"archive chunk unreadable: {path.name}") from exc
        if len(records) != chunk["records"] or len({row["key"] for row in records}) != len(records):
            raise LedgerIntegrityError(f"archive chunk record mismatch: {path.name}")
        return raw, records, offsets

    def _verified_chunk(self, chunk: dict[str, Any]) -> list[dict[str, Any]]:
        return self._verified_chunk_raw(chunk)[1]

    def _chunk_locator_name(self, chunk_file: str) -> str:
        return chunk_file[: -len(".jsonl")] + ".loc.json"

    def _chunk_locator_body(
        self, chunk: dict[str, Any], raw: bytes, records: list[dict[str, Any]],
        offsets: list[tuple[int, int]],
    ) -> dict[str, Any]:
        keys: dict[str, Any] = {}
        for record, (offset, length) in zip(records, offsets):
            keys[record["key"]] = {
                "offset": offset,
                "length": length,
                "record_sha256": sha256_bytes(raw[offset: offset + length]),
            }
        return {
            "schema": CHUNK_LOCATOR_SCHEMA,
            "chunk": {
                "file": chunk["file"],
                "sha256": chunk["sha256"],
                "records": chunk["records"],
            },
            "keys": keys,
        }

    def _load_chunk_locator_unlocked(self, chunk: dict[str, Any]) -> dict[str, Any] | None:
        metadata = chunk.get("locator")
        if metadata is None:
            return None  # legacy (pre-locator) archive index: documented fallback
        expected_digest = metadata.get("sha256")
        cached = self._chunk_locator_cache.get(metadata["file"])
        if cached is not None and cached[0] == expected_digest:
            self._chunk_locator_cache.move_to_end(metadata["file"])
            return cached[1]
        self.io_stats["locator_reads"] += 1
        path = self.archive_dir / metadata["file"]
        document = _strict_object(path)
        if document is None:
            raise LedgerIntegrityError(
                f"archive chunk locator missing: {metadata['file']}; explicit rebuild required"
            )
        body = _verify_seal(document, "archive chunk locator")
        if body.get("schema") != CHUNK_LOCATOR_SCHEMA:
            raise LedgerIntegrityError("invalid archive chunk locator schema")
        chunk_body = body.get("chunk")
        if (not isinstance(chunk_body, dict)
                or chunk_body.get("file") != chunk["file"]
                or chunk_body.get("sha256") != chunk["sha256"]
                or chunk_body.get("records") != chunk["records"]):
            raise LedgerIntegrityError("archive chunk locator identity mismatch")
        if _is_sha256_hex(metadata.get("sha256")):
            if sha256_text(canonical_json(document)) != metadata["sha256"]:
                raise LedgerIntegrityError("archive chunk locator digest mismatch")
        keys = body.get("keys")
        if not isinstance(keys, dict):
            raise LedgerIntegrityError("invalid archive chunk locator keys")
        for key, entry in keys.items():
            if (not _is_sha256_hex(key) or not isinstance(entry, dict)
                    or type(entry.get("offset")) is not int or entry["offset"] < 0
                    or type(entry.get("length")) is not int or entry["length"] <= 0
                    or not _is_sha256_hex(entry.get("record_sha256"))):
                raise LedgerIntegrityError("invalid archive chunk locator entry")
        self._chunk_locator_cache[metadata["file"]] = (expected_digest, body)
        self._chunk_locator_cache.move_to_end(metadata["file"])
        while len(self._chunk_locator_cache) > self._chunk_locator_cache_limit:
            self._chunk_locator_cache.popitem(last=False)
        return body

    def _read_archive_record_unlocked(
        self, chunk: dict[str, Any], locator: dict[str, Any], key: str
    ) -> dict[str, Any] | None:
        entry = locator["keys"].get(key)
        if entry is None:
            return None
        path = self.archive_dir / chunk["file"]
        try:
            size = _shared_file_io(path.stat).st_size
            if "bytes" in chunk and size != chunk["bytes"]:
                raise LedgerIntegrityError(f"archive chunk size mismatch: {path.name}")
            if entry["offset"] + entry["length"] > size:
                raise LedgerIntegrityError(f"archive chunk locator out of range: {path.name}")
            with path.open("rb") as handle:
                handle.seek(entry["offset"])
                raw = _shared_file_io(lambda: handle.read(entry["length"]))
        except FileNotFoundError as exc:
            raise LedgerIntegrityError(f"archive chunk missing: {path.name}") from exc
        except OSError as exc:
            raise LedgerIntegrityError(f"archive chunk unreadable: {path.name}") from exc
        self.io_stats["record_reads"] += 1
        if sha256_bytes(raw) != entry["record_sha256"]:
            raise LedgerIntegrityError(f"archive record digest mismatch: {path.name}")
        try:
            record = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeError) as exc:
            raise LedgerIntegrityError(f"archive record unreadable: {path.name}") from exc
        return self._validate_receipt(record, key)

    # -- approval-use locator index ------------------------------------------

    def _approval_use_path(self, approval_sha256: str) -> Path:
        if not _is_approval_ref(approval_sha256):
            raise LedgerIntegrityError("invalid approval identity")
        return self.approval_index_dir / approval_sha256[:2] / f"{approval_sha256}.json"

    def _read_approval_use_unlocked(self, approval_sha256: str) -> dict[str, Any] | None:
        path = self._approval_use_path(approval_sha256)
        if not path.is_file():
            return None
        document = _strict_object(path)
        if document is None:
            return None
        body = _verify_seal(document, "approval-use locator", "record_digest")
        if (body.get("schema") != APPROVAL_USE_SCHEMA
                or body.get("identity") != approval_sha256
                or not isinstance(body.get("key"), str)
                or not isinstance(body.get("tool"), str)
                or not isinstance(body.get("command_id"), str)):
            raise LedgerIntegrityError("invalid approval-use locator identity")
        pointer = body.get("receipt")
        if (not isinstance(pointer, dict)
                or pointer.get("state") not in ("ACTIVE", "ARCHIVED", "PURGED")
                or type(pointer.get("record_retained")) is not bool):
            raise LedgerIntegrityError("invalid approval-use receipt pointer")
        return body

    def _write_approval_use_locked(
        self,
        approval_sha256: str,
        receipt: dict[str, Any],
        pointer: dict[str, Any],
        *,
        repair: bool = False,
    ) -> bool:
        """Write the immutable approval-use locator. Returns True when newly created.

        First-wins: an approval already recorded for a different command is a fatal
        integrity conflict (the claim decision under the same lock should have refused
        the second command before any effect). ``repair=True`` is only used by the
        explicit rebuild, which may overwrite a corrupt (non-authority) locator.
        """
        path = self._approval_use_path(approval_sha256)
        try:
            existing = self._read_approval_use_unlocked(approval_sha256)
        except LedgerIntegrityError:
            if not repair:
                raise
            existing = None
        if existing is not None and existing.get("key") != receipt.get("key"):
            raise ApprovalAlreadyUsedError(
                "approval-use locator already owned by a different command", existing
            )
        body = {
            "schema": APPROVAL_USE_SCHEMA,
            "identity": approval_sha256,
            "key": receipt.get("key"),
            "tool": receipt.get("tool"),
            "command_id": receipt.get("command_id"),
            "task_id": receipt.get("task_id"),
            "created_at_ns": int(receipt.get("created_at_ns") or self._now()),
            "receipt": pointer,
        }
        atomic_write_text(path, canonical_json(_seal_body(body, "record_digest")))
        return existing is None

    def _active_approval_pointer(self, receipt: dict[str, Any]) -> dict[str, Any]:
        return {
            "state": "ACTIVE",
            "file": f"active/{receipt['key']}.json",
            "chunk": None,
            "offset": None,
            "length": None,
            "record_sha256": sha256_text(canonical_json(receipt)),
            "record_retained": True,
        }

    def _archived_approval_pointer(
        self, receipt: dict[str, Any], chunk_file: str, offset: int, length: int,
        record_sha256: str,
    ) -> dict[str, Any]:
        return {
            "state": "ARCHIVED",
            "file": None,
            "chunk": chunk_file,
            "offset": offset,
            "length": length,
            "record_sha256": record_sha256,
            "record_retained": True,
        }

    def _purged_approval_pointer(self, previous: dict[str, Any]) -> dict[str, Any]:
        pointer = dict(previous) if isinstance(previous, dict) else {}
        pointer["state"] = "PURGED"
        pointer["record_retained"] = False
        pointer["file"] = None
        return pointer

    def _resolve_approval_pointer_unlocked(self, record: dict[str, Any]) -> dict[str, Any]:
        """Turn a locator pointer into the receipt-like dict callers expect.

        A hit whose authoritative record is unreadable or wrong-digest raises
        :class:`LedgerIntegrityError`; it is never reported as a miss.
        """
        pointer = record["receipt"]
        state = pointer["state"]
        if state == "PURGED":
            return {
                "command_id": record.get("command_id"),
                "tool": record.get("tool"),
                "task_id": record.get("task_id"),
                "approval_ref_sha256": record["identity"],
                "archived": False,
                "receipt_state": "PURGED",
                "receipt_retained": False,
            }
        if state == "ACTIVE":
            receipt = _strict_object(self._receipt_path(record["key"]))
            if receipt is None:
                raise LedgerIntegrityError(
                    "approval-use locator points at a missing active receipt; explicit rebuild required"
                )
            self._validate_receipt(receipt, record["key"])
            if sha256_text(canonical_json(receipt)) != pointer.get("record_sha256"):
                raise LedgerIntegrityError("approval-use active receipt digest mismatch")
            return {**receipt, "archived": False, "receipt_state": "ACTIVE", "receipt_retained": True}
        chunk_name = pointer.get("chunk")
        index = self._reader_archive_index_for(self._generation_unlocked())
        chunk = next((row for row in index["chunks"] if row["file"] == chunk_name), None)
        if chunk is None:
            raise LedgerIntegrityError("approval-use locator points at a missing archive chunk")
        locator = self._load_chunk_locator_unlocked(chunk)
        if locator is None:
            raise LedgerIntegrityError("archived approval-use locator needs an explicit rebuild")
        entry = locator["keys"].get(record["key"])
        if (entry is None
                or entry["offset"] != pointer.get("offset")
                or entry["length"] != pointer.get("length")
                or entry["record_sha256"] != pointer.get("record_sha256")):
            raise LedgerIntegrityError("approval-use archive pointer mismatch")
        receipt = self._read_archive_record_unlocked(chunk, locator, record["key"])
        if receipt is None:
            raise LedgerIntegrityError("approval-use archive record missing")
        return {**receipt, "archived": True, "receipt_state": "ARCHIVED", "receipt_retained": True}

    def approval_already_used(self, approval_sha256: str) -> dict[str, Any] | None:
        """Locate the receipt that already consumed this approval value (lock-free)."""
        if not approval_sha256:
            return None
        if not _is_approval_ref(approval_sha256):
            raise LedgerIntegrityError("invalid approval identity")
        if not self._index_required():
            return self._legacy_find_by_approval(approval_sha256)
        record = self._read_approval_use_unlocked(approval_sha256)
        if record is None:
            manifest = self._read_manifest_unlocked(require=True)
            if self._approval_count_locked() != manifest["approval_count"]:
                raise LedgerIntegrityError(
                    "approval-use locator coverage mismatch; explicit rebuild required"
                )
            return None
        return self._resolve_approval_pointer_unlocked(record)

    def _legacy_find_by_approval(self, approval_sha256: str) -> dict[str, Any] | None:
        for receipt in self._iter_all_receipts():
            if receipt.get("approval_ref_sha256") == approval_sha256:
                return receipt
        return None

    # -- receipt lookup (lock-free reads + locked claim decisions) -----------

    def _receipt_path(self, key: str) -> Path:
        return self.active_dir / f"{key}.json"

    def _cache_receipt(self, key: str, receipt: dict[str, Any]) -> None:
        self._cache[key] = receipt
        while len(self._cache) > CACHE_LIMIT:
            self._cache.pop(next(iter(self._cache)))

    @staticmethod
    def _validate_receipt(record: Any, key: str | None = None) -> dict[str, Any]:
        if not isinstance(record, dict) or record.get("schema") != RECEIPT_SCHEMA:
            raise LedgerIntegrityError("invalid receipt schema")
        tool, command_id = record.get("tool"), record.get("command_id")
        if not isinstance(tool, str) or not isinstance(command_id, str):
            raise LedgerIntegrityError("receipt identity missing")
        identity = DurableLedger.command_key(tool, command_id)
        if record.get("key") != identity or (key is not None and identity != key):
            raise LedgerIntegrityError("receipt identity differs from its key")
        return record

    def _read_active_receipt_unlocked(self, key: str) -> dict[str, Any] | None:
        path = self._receipt_path(key)
        if not path.is_file():
            return None
        receipt = _strict_object(path)
        if receipt is None:
            return None
        return self._validate_receipt(receipt, key)

    def _generation_unlocked(self) -> int | None:
        if not self._index_required():
            return None
        manifest = self._read_manifest_unlocked(require=True)
        return int(manifest["generation"]) if manifest is not None else None

    def _lookup_archived_receipt(self, key: str) -> dict[str, Any] | None:
        """Locate one archived receipt without scanning/verifying whole chunks.

        The locator read is one metadata file per chunk; a hit is one record range read
        with an exact offset/length/digest check. A generation re-check gives one retry
        when a concurrent prune/compaction changed the index mid-read.
        """
        if not self._index_required():
            for chunk in reversed(self._read_archive_index_unlocked()["chunks"]):
                for record in self._verified_chunk(chunk):
                    if record["key"] == key:
                        return {**record, "archived": True}
            return None
        last_error: Exception | None = None
        for attempt in range(2):
            generation = self._generation_unlocked()
            found: dict[str, Any] | None = None
            try:
                index = self._reader_archive_index_for(generation)
                for chunk in reversed(index["chunks"]):
                    locator = self._load_chunk_locator_unlocked(chunk)
                    if locator is None:
                        # Legacy chunk from before the locator migration: documented
                        # compatibility fallback, only until an explicit rebuild.
                        for record in self._verified_chunk(chunk):
                            if record["key"] == key:
                                found = {**record, "archived": True}
                                break
                    else:
                        record = self._read_archive_record_unlocked(chunk, locator, key)
                        if record is not None:
                            found = {**record, "archived": True}
                    if found is not None:
                        break
            except FileNotFoundError as exc:
                last_error = exc
                self._archive_index = None
                continue
            after = self._generation_unlocked()
            if after == generation:
                return found
            self._archive_index = None
            if attempt == 0:
                continue
            raise LedgerIntegrityError("archive changed during lookup; retry the command")
        if last_error is not None:
            raise LedgerIntegrityError("archive disappeared during lookup") from last_error
        return None

    def _lookup_receipt(self, key: str) -> dict[str, Any] | None:
        cached = self._cache.get(key)
        if cached is not None:
            if self._receipt_path(key).is_file():
                return cached
            archived = dict(cached)
            archived["archived"] = True
            self._cache_receipt(key, archived)
            return archived
        receipt = self._read_active_receipt_unlocked(key)
        if receipt is not None:
            return receipt
        receipt = self._lookup_archived_receipt(key)
        if receipt is not None:
            self._cache_receipt(key, receipt)
        return receipt

    def _lookup_receipt_locked(self, key: str) -> dict[str, Any] | None:
        receipt = self._read_active_receipt_unlocked(key)
        if receipt is not None:
            self._cache_receipt(key, receipt)
            return receipt
        receipt = self._lookup_archived_receipt(key)
        if receipt is not None:
            self._cache_receipt(key, receipt)
        return receipt

    def find_by_command(self, tool: str, command_id: str) -> dict[str, Any] | None:
        return self._lookup_receipt(self.command_key(tool, command_id))

    def _iter_all_receipts(self):
        """Legacy full-history scan; only used by the pre-index migration fallback."""
        self.io_stats["full_history_scans"] += 1
        for path in sorted(self.active_dir.glob("*.json")):
            receipt = _strict_object(path)
            if receipt is None:
                raise LedgerIntegrityError(f"active receipt disappeared: {path.name}")
            yield self._validate_receipt(receipt, path.stem)
        for chunk in self._read_archive_index_unlocked()["chunks"]:
            yield from self._verified_chunk(chunk)

    # -- exact locate --------------------------------------------------------

    def locate_command(self, tool: str, command_id: str) -> dict[str, Any]:
        """Return the exact durable pointer for one command (active or archived)."""
        key = self.command_key(tool, command_id)
        receipt = self._read_active_receipt_unlocked(key)
        if receipt is not None:
            return {
                "found": True,
                "state": "ACTIVE",
                "key": key,
                "official_pointer": True,
                "pointer": {
                    "file": f"active/{key}.json",
                    "record_sha256": sha256_text(canonical_json(receipt)),
                },
            }
        if not self._index_required():
            for chunk in reversed(self._read_archive_index_unlocked()["chunks"]):
                for record in self._verified_chunk(chunk):
                    if record["key"] == key:
                        return {
                            "found": True,
                            "state": "ARCHIVED",
                            "key": key,
                            "pointer": {"chunk": chunk["file"], "legacy_scan": True},
                        }
            return {"found": False, "state": "ABSENT", "key": key}
        generation = self._generation_unlocked()
        index = self._reader_archive_index_for(generation)
        for chunk in reversed(index["chunks"]):
            locator = self._load_chunk_locator_unlocked(chunk)
            if locator is None:
                continue
            entry = locator["keys"].get(key)
            if entry is None:
                continue
            record = self._read_archive_record_unlocked(chunk, locator, key)
            if record is None:
                continue
            return {
                "found": True,
                "state": "ARCHIVED",
                "key": key,
                "generation": generation,
                "pointer": {
                    "chunk": chunk["file"],
                    "offset": entry["offset"],
                    "length": entry["length"],
                    "record_sha256": entry["record_sha256"],
                },
            }
        return {"found": False, "state": "ABSENT", "key": key, "generation": generation}

    # -- claims --------------------------------------------------------------

    def _new_claim_locked(self, owner: str) -> dict[str, Any]:
        now = int(self._now())
        return {
            "instance_id": self.instance_id,
            "owner": owner,
            "pid": os.getpid(),
            "created_at_ns": now,
            "lease_expires_ns": now + self.claim_lease_ns,
        }

    def _claim_is_live_locked(
        self, key: str, intent: dict[str, Any], claim: Any
    ) -> bool:
        """A live claim protects the one-side-effect invariant across processes."""
        if not isinstance(claim, dict):
            return False
        if self._active_claims.get(key) == self.instance_id:
            return True
        pid = claim.get("pid")
        expiry = claim.get("lease_expires_ns")
        if type(pid) is not int:
            return False
        if pid == os.getpid():
            # Same pid but not owned by this ledger instance: a previous ledger object
            # in this process (crash simulation / startup recovery), not a live peer.
            return False
        if type(expiry) is not int or expiry <= int(self._now()):
            return False
        return bool(_pid_alive(pid))

    def _approval_conflict_locked(
        self, key: str, approval_sha256: str
    ) -> tuple[str, dict[str, Any] | None] | None:
        """Decide approval conflict under the writer lock (before any effect)."""
        if not approval_sha256:
            return None
        if not _is_approval_ref(approval_sha256):
            raise LedgerIntegrityError("invalid approval identity")
        if not self._index_required():
            existing = self._legacy_find_by_approval(approval_sha256)
            if existing is not None and existing.get("key") != key:
                return ("APPROVAL_USED", existing)
            return None
        record = self._read_approval_use_unlocked(approval_sha256)
        if record is not None and record.get("key") != key:
            return ("APPROVAL_USED", self._resolve_approval_pointer_unlocked(record))
        self.io_stats["intent_scans"] += 1
        for intent_path in sorted(self.intent_dir.glob("*.json")):
            other = _strict_object(intent_path)
            if other is None:
                continue
            other_key = intent_path.stem
            if other_key == key:
                continue
            if other.get("approval_ref_sha256") != approval_sha256:
                continue
            if self._claim_is_live_locked(other_key, other, other.get("claim")):
                return (
                    "APPROVAL_IN_FLIGHT",
                    {
                        "command_id": other.get("command_id"),
                        "tool": other.get("tool"),
                        "task_id": other.get("task_id"),
                    },
                )
        return None

    def claim_approval(
        self, tool: str, command_id: str, approval_sha256: str | None
    ) -> dict[str, Any]:
        """Atomically reserve an externally verified approval for this command.

        The intent is fsynced with the approval hash *before* the external effect, so a
        crash can never lose the approval binding; a competing command using the same
        approval is refused before it can execute a second side effect.
        """
        key = self.command_key(tool, command_id)
        with self.transaction():
            intent = _strict_object(self.intent_dir / f"{key}.json")
            if intent is None:
                raise LedgerIntegrityError("approval claim requires a durable intent")
            conflict = self._approval_conflict_locked(key, approval_sha256 or "")
            if conflict is not None:
                status, record = conflict
                return {"ok": False, "status": status, "record": record}
            intent = {
                **intent,
                "approval_ref_sha256": approval_sha256,
                "claim": self._new_claim_locked("claim_approval"),
            }
            atomic_write_text(self.intent_dir / f"{key}.json", canonical_json(intent))
            self._active_claims[key] = self.instance_id
            return {"ok": True, "status": "OK", "intent": intent}

    # -- commands ------------------------------------------------------------

    def _intent_document(
        self,
        key: str,
        tool: str,
        command_id: str,
        payload_digest: str,
        effect_kind: str,
        task_id: str | None,
        approval_sha256: str | None,
    ) -> dict[str, Any]:
        return {
            "schema": INTENT_SCHEMA,
            "key": key,
            "tool": tool,
            "command_id": command_id,
            "payload_digest": payload_digest,
            "effect_kind": effect_kind,
            "task_id": task_id,
            "approval_ref_sha256": approval_sha256,
            "state": "PENDING",
            "created_at_ns": self._now(),
            "server_instance_id": self.instance_id,
            "claim": self._new_claim_locked("begin"),
        }

    def begin(
        self,
        tool: str,
        command_id: str,
        payload_digest: str,
        effect_kind: str,
        task_id: str | None = None,
        approval_ref_sha256: str | None = None,
    ) -> BeginResult:
        """Atomically decide whether this command may start its side effect.

        Writes the fsynced intent (with cross-process claim and approval hash) before
        returning ``PROCEED``; a duplicate command sees ``REPLAY``/``IN_FLIGHT`` and is
        never executed a second time.
        """
        key = self.command_key(tool, command_id)
        with self.transaction():
            receipt = self._lookup_receipt_locked(key)
            if receipt is not None:
                if receipt.get("payload_digest") != payload_digest:
                    return BeginResult(
                        "CONFLICT",
                        receipt=receipt,
                        detail="same command_id with a different payload",
                    )
                return BeginResult("REPLAY", receipt=receipt)
            intent_path = self.intent_dir / f"{key}.json"
            intent = _strict_object(intent_path) if intent_path.is_file() else None
            if intent is not None:
                if intent.get("schema") != INTENT_SCHEMA or intent.get("key") != key:
                    raise LedgerIntegrityError("pending intent identity mismatch")
                if intent.get("payload_digest") != payload_digest:
                    return BeginResult(
                        "CONFLICT",
                        intent=intent,
                        detail="same command_id with a different payload (pending intent)",
                    )
                claim = intent.get("claim")
                if self._claim_is_live_locked(key, intent, claim):
                    return BeginResult(
                        "IN_FLIGHT",
                        intent=intent,
                        detail="another process holds the durable claim for this command",
                    )
                if intent.get("effect_kind") in (EFFECT_TASK, EFFECT_BACKTEST_CANCEL):
                    task = self._intent_task(intent)
                    if task is not None:
                        receipt = self._receipt_from_task(key, intent, task)
                        self._write_receipt_locked(receipt)
                        self._remove_intent_locked(key)
                        self._active_claims.pop(key, None)
                        return BeginResult("RECOVERED", receipt=receipt)
                    # Task record absent => the side effect never started. It is safe to
                    # (re)proceed; the previous intent (and its approval binding) is reused.
                    conflict = self._approval_conflict_locked(
                        key, approval_ref_sha256 or intent.get("approval_ref_sha256") or ""
                    )
                    if conflict is not None:
                        status, record = conflict
                        return BeginResult(status, receipt=record)
                    intent = {
                        **intent,
                        "approval_ref_sha256": (
                            approval_ref_sha256 or intent.get("approval_ref_sha256")
                        ),
                        "claim": self._new_claim_locked("begin"),
                    }
                    atomic_write_text(intent_path, canonical_json(intent))
                    self._active_claims[key] = self.instance_id
                    return BeginResult("PROCEED", intent=intent)
                intent["state"] = "UNCERTAIN_EFFECT"
                intent["detail"] = (
                    "server restarted with a pending control command and no receipt; "
                    "the external side effect state is unknown and will not be retried"
                )
                atomic_write_text(intent_path, canonical_json(intent))
                receipt = {
                    "schema": RECEIPT_SCHEMA,
                    "key": key,
                    "tool": tool,
                    "command_id": command_id,
                    "payload_digest": payload_digest,
                    "effect_kind": effect_kind,
                    "effect_state": "UNCERTAIN_EFFECT",
                    "ok": False,
                    "error": "UNSAFE_RETRY_REFUSED",
                    "detail": (
                        "a pre-restart control command has an unknown external effect; it "
                        "is never re-dispatched - verify with status/get_task"
                    ),
                    "approval_ref_sha256": None,
                    "created_at_ns": int(intent.get("created_at_ns") or self._now()),
                    "server_instance_id": self.instance_id,
                    "recovered_after_restart": True,
                    "key_evicted_cache_miss": True,
                }
                self._write_receipt_locked(receipt)
                return BeginResult("UNCERTAIN", receipt=receipt)
            conflict = self._approval_conflict_locked(key, approval_ref_sha256 or "")
            if conflict is not None:
                status, record = conflict
                return BeginResult(status, receipt=record)
            intent = self._intent_document(
                key, tool, command_id, payload_digest, effect_kind, task_id,
                approval_ref_sha256,
            )
            atomic_write_text(intent_path, canonical_json(intent))
            self._active_claims[key] = self.instance_id
            return BeginResult("PROCEED", intent=intent)

    def _validate_commit_claim_locked(self, key: str, intent: dict[str, Any] | None) -> None:
        if intent is None:
            return
        claim = intent.get("claim")
        if not isinstance(claim, dict):
            return
        owner = claim.get("instance_id")
        owner_pid = claim.get("pid")
        if owner == self.instance_id:
            return
        if type(owner_pid) is int and owner_pid == os.getpid():
            # A different ledger object in this process: allow the commit of a receipt
            # it may have produced (crash-simulation tests and startup recovery).
            return
        if self._claim_is_live_locked(key, intent, claim):
            raise LedgerIntegrityError(
                "refusing to commit a receipt for a command claimed by another process"
            )

    def commit(
        self,
        tool: str,
        command_id: str,
        payload_digest: str,
        *,
        effect_kind: str,
        effect_state: str,
        ok: bool,
        task_id: str | None = None,
        result_digest: str | None = None,
        error: str | None = None,
        detail: str = "",
        approval_ref_sha256: str | None = None,
        extra: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """Commit one receipt: receipt fsync -> locator upsert -> intent removal LAST."""
        key = self.command_key(tool, command_id)
        with self.transaction():
            intent_path = self.intent_dir / f"{key}.json"
            # Fast path: this process still owns the durable claim, so the intent was
            # fsynced by begin()/claim_approval() and needs no re-read on every commit.
            if self._active_claims.get(key) == self.instance_id:
                intent = None
            elif intent_path.is_file():
                intent = _strict_object(intent_path)
            else:
                intent = None
            if intent is not None:
                if intent.get("schema") != INTENT_SCHEMA or intent.get("key") != key:
                    raise LedgerIntegrityError("pending intent identity mismatch")
                self._validate_commit_claim_locked(key, intent)
            receipt = {
                "schema": RECEIPT_SCHEMA,
                "key": key,
                "tool": tool,
                "command_id": command_id,
                "payload_digest": payload_digest,
                "effect_kind": effect_kind,
                "effect_state": effect_state,
                "ok": ok,
                "task_id": task_id,
                "result_digest": result_digest,
                "error": error,
                "detail": detail,
                "approval_ref_sha256": approval_ref_sha256,
                "created_at_ns": self._now(),
                "server_instance_id": self.instance_id,
            }
            if extra:
                receipt.update(extra)
            # Approval first-wins check BEFORE the receipt becomes authority, so a
            # competing consumer can never leave two durable receipts for one approval.
            if approval_ref_sha256:
                self._assert_approval_available_locked(key, approval_ref_sha256)
            # 1. authoritative receipt (fsync + atomic replace)
            existed = self._receipt_path(key).is_file()
            atomic_write_text(self._receipt_path(key), canonical_json(receipt))
            self._cache_receipt(key, receipt)
            # 2. locator upserts (approval-use pointer, manifest coverage)
            approval_created = False
            if approval_ref_sha256:
                try:
                    approval_created = self._write_approval_use_locked(
                        approval_ref_sha256, receipt, self._active_approval_pointer(receipt)
                    )
                except ApprovalAlreadyUsedError as exc:
                    raise ApprovalAlreadyUsedError(
                        "approval was consumed by another command before this commit",
                        exc.record,
                    ) from exc
            manifest = self._load_manifest_locked() or self._default_manifest()
            overrides = {
                "archive_chunks": int(manifest.get("archive_chunks", 0)),
                "archive_next_sequence": int(manifest.get("archive_next_sequence", 1)),
            }
            overrides.update(
                {
                    "active_receipts": int(manifest.get("active_receipts", 0)) + (0 if existed else 1),
                    "approval_count": int(manifest.get("approval_count", 0)) + (1 if approval_created else 0),
                    "approval_highwater_ns": max(
                        int(manifest.get("approval_highwater_ns") or 0),
                        int(receipt.get("created_at_ns") or 0) if approval_ref_sha256 else 0,
                    ),
                    "task_counts": manifest.get("task_counts")
                    or {"total": 0, "states": {}, "months": {}},
                }
            )
            self._next_manifest_locked(overrides, previous=manifest)
            # 3. bounded compaction (locator maintenance) then intent removal LAST.
            self._maybe_compact_locked()
            self._remove_intent_locked(key)
            self._active_claims.pop(key, None)
            return receipt

    def _assert_approval_available_locked(self, key: str, approval_sha256: str) -> None:
        if not _is_approval_ref(approval_sha256):
            raise LedgerIntegrityError("invalid approval identity")
        if not self._index_required():
            existing = self._legacy_find_by_approval(approval_sha256)
        else:
            record = self._read_approval_use_unlocked(approval_sha256)
            existing = None
            if record is not None and record.get("key") != key:
                existing = record
        if existing is not None:
            raise ApprovalAlreadyUsedError(
                "approval was already consumed by a different command", existing
            )

    def _remove_intent_locked(self, key: str) -> None:
        try:
            (self.intent_dir / f"{key}.json").unlink()
        except FileNotFoundError:
            pass
        self._active_claims.pop(key, None)

    def _task_for_effect(self, task_id: str) -> dict[str, Any] | None:
        if not task_id:
            return None
        if Path(task_id).name != task_id or task_id in (".", "..") or "\\" in task_id or ":" in task_id:
            raise LedgerIntegrityError("invalid durable task identity")
        path = self._task_path(task_id)
        if not path.is_file():
            return None
        task = _strict_object(path)
        if task is not None and (task.get("schema") != TASK_SCHEMA or task.get("task_id") != task_id):
            raise LedgerIntegrityError("durable task identity mismatch")
        return task

    def _intent_task(self, intent: dict[str, Any]) -> dict[str, Any] | None:
        task = self._task_for_effect(intent.get("task_id") or "")
        if task is not None and intent.get("effect_kind") == EFFECT_BACKTEST_CANCEL:
            if (task.get("cancel_request") or {}).get("command_id") != intent.get("command_id"):
                return None
        return task

    def _receipt_from_task(
        self, key: str, intent: dict[str, Any], task: dict[str, Any]
    ) -> dict[str, Any]:
        state = task.get("state", "ACCEPTED")
        # A replayed command is "ok" only when its durable side effect really completed.
        # An ABORTED/REFUSED/INTERRUPTED backtest or a plan that was merely recorded /
        # validated / approved (not installed) is never replayed as a success.
        ok = state in ("ACCEPTED", "RUNNING", TASK_SUCCEEDED) or state in (
            STRATEGY_DEPLOYED_TASK_STATES
        )
        effect_kind = intent.get("effect_kind")
        if effect_kind == EFFECT_BACKTEST_CANCEL:
            state, ok = "CANCELLATION_REQUESTED", True
        elif task.get("backtest_service_owned"):
            # A service-owned submission is accepted once the queue record is durable.
            # Its eventual execution outcome is read separately from the receipt.
            state, ok = TASK_QUEUED, True
        approval_sha = intent.get("approval_ref_sha256")
        if not approval_sha:
            lifecycle = task.get("lifecycle")
            if isinstance(lifecycle, dict):
                approval_sha = lifecycle.get("approval_used_sha256")
        return {
            "schema": RECEIPT_SCHEMA,
            "key": key,
            "tool": intent.get("tool"),
            "command_id": intent.get("command_id"),
            "payload_digest": intent.get("payload_digest"),
            "effect_kind": effect_kind,
            "effect_state": state,
            "ok": ok,
            "task_id": task.get("task_id"),
            "result_digest": task.get("result_digest"),
            "approval_ref_sha256": approval_sha,
            "created_at_ns": int(intent.get("created_at_ns") or self._now()),
            "server_instance_id": self.instance_id,
            "recovered_after_restart": True,
        }

    # -- receipt write + compaction -----------------------------------------

    def _write_receipt_locked(self, receipt: dict[str, Any]) -> None:
        key = receipt["key"]
        existed = self._receipt_path(key).is_file()
        atomic_write_text(self._receipt_path(key), canonical_json(receipt))
        self._cache_receipt(key, receipt)
        approval_created = False
        approval_sha = receipt.get("approval_ref_sha256")
        if approval_sha:
            approval_created = self._write_approval_use_locked(
                approval_sha, receipt, self._active_approval_pointer(receipt)
            )
        manifest = self._load_manifest_locked() or self._default_manifest()
        overrides = {
            "archive_chunks": int(manifest.get("archive_chunks", 0)),
            "archive_next_sequence": int(manifest.get("archive_next_sequence", 1)),
        }
        overrides.update(
            {
                "active_receipts": int(manifest.get("active_receipts", 0)) + (0 if existed else 1),
                "approval_count": int(manifest.get("approval_count", 0)) + (1 if approval_created else 0),
                "approval_highwater_ns": max(
                    int(manifest.get("approval_highwater_ns") or 0),
                    int(receipt.get("created_at_ns") or 0) if approval_sha else 0,
                ),
                "task_counts": manifest.get("task_counts")
                or {"total": 0, "states": {}, "months": {}},
            }
        )
        self._next_manifest_locked(overrides, previous=manifest)
        self._maybe_compact_locked()

    def _maybe_compact_locked(self) -> None:
        manifest = self._load_manifest_locked()
        if manifest is None:
            return
        if int(manifest.get("active_receipts", 0)) <= self.max_active:
            return
        active = sorted(self.active_dir.glob("*.json"), key=lambda path: path.stat().st_mtime_ns)
        if len(active) <= self.max_active:
            # The counter drifted (crash window); correct it instead of compacting.
            self._next_manifest_locked({"active_receipts": len(active)})
            return
        target = max(1, self.max_active // 2)
        overflow = active[: len(active) - target]
        records: list[dict[str, Any]] = []
        for path in overflow:
            receipt = _strict_object(path)
            if receipt is None:
                raise LedgerIntegrityError(f"active receipt disappeared: {path.name}")
            records.append(self._validate_receipt(receipt, path.stem))
        if not records:
            return
        index = self._load_archive_index_locked()
        sequence = self._next_archive_sequence(index)
        while (self.archive_dir / f"chunk-{sequence:06d}.jsonl").exists():
            sequence += 1
        chunk_name = f"chunk-{sequence:06d}.jsonl"
        locator_name = self._chunk_locator_name(chunk_name)
        chunk_path = self.archive_dir / chunk_name
        body = "".join(canonical_json(record) + "\n" for record in records)
        raw = body.encode("utf-8")
        offsets: list[tuple[int, int]] = []
        position = 0
        for record in records:
            line = canonical_json(record).encode("utf-8")
            offsets.append((position, len(line)))
            position += len(line) + 1
        chunk = {
            "file": chunk_name,
            "records": len(records),
            "sha256": sha256_text(body),
            "bytes": len(raw),
            "created_at_ns": self._now(),
        }
        locator_body = self._chunk_locator_body(chunk, raw, records, offsets)
        locator_sealed = _seal_body(locator_body)
        locator_text = canonical_json(locator_sealed)
        chunk["locator"] = {
            "file": locator_name,
            "sha256": sha256_text(locator_text),
            "records": len(records),
        }
        # Chunk + sealed locator become durable BEFORE the index points at them.
        atomic_write_text(chunk_path, body)
        atomic_write_text(self.archive_dir / locator_name, locator_text)
        updated = {
            **index,
            "next_sequence": sequence + 1,
            "chunks": [*index["chunks"], chunk],
        }
        self._publish_archive_index_locked(updated)
        # Approval-use locators move to their exact archive offset before the active
        # receipt is unlinked (a crash after this leaves both copies readable).
        for record, (offset, length) in zip(records, offsets):
            approval_sha = record.get("approval_ref_sha256")
            if approval_sha:
                self._write_approval_use_locked(
                    approval_sha,
                    record,
                    self._archived_approval_pointer(
                        record, chunk_name, offset, length,
                        sha256_bytes(raw[offset: offset + length]),
                    ),
                )
        overrides = self._archive_manifest_fields_locked()
        overrides.update(
            {
                "active_receipts": int(manifest.get("active_receipts", 0)) - len(overflow),
                "approval_count": self._approval_count_locked(),
                "approval_highwater_ns": int(manifest.get("approval_highwater_ns") or 0),
                "task_counts": manifest.get("task_counts")
                or {"total": 0, "states": {}, "months": {}},
            }
        )
        self._next_manifest_locked(overrides)
        for path in overflow:
            try:
                path.unlink()
            except FileNotFoundError:
                pass
        _fsync_directory(self.active_dir)

    def prune_archive(self, older_than_ns: int) -> dict[str, Any]:
        """Explicit retention operation; never automatically reclassify corrupt history.

        Only chunks beyond the cutoff with no retained task effect are eligible.
        Publish the new index first; interruption can leave redundant files, never an
        index pointing at a file this operation already removed. Re-running the same
        prune is a no-op. Approval-use locators are never deleted with a chunk: they are
        reclassified as ``PURGED`` so a reused approval is still refused.
        """
        with self.transaction():
            index = self._load_archive_index_locked()
            kept: list[dict[str, Any]] = []
            purge: list[tuple[dict[str, Any], bytes, list[dict[str, Any]], list[tuple[int, int]]]] = []
            for chunk in index["chunks"]:
                if chunk.get("created_at_ns", 0) >= older_than_ns:
                    kept.append(chunk)
                    continue
                raw, records, offsets = self._verified_chunk_raw(chunk)
                if any(
                    row.get("task_id") and self._task_for_effect(row["task_id"]) is not None
                    for row in records
                ):
                    kept.append(chunk)
                    continue
                purge.append((chunk, raw, records, offsets))
            sequence = self._next_archive_sequence(index)
            updated = {**index, "chunks": kept, "next_sequence": sequence}
            if not self._archive_marker_path().exists():
                self._publish_archive_index_locked(
                    {"schema": ARCHIVE_SCHEMA, "chunks": [], "next_sequence": 1}
                )
                atomic_write_text(self._archive_marker_path(), ARCHIVE_SCHEMA + "\n")
            self._publish_archive_index_locked(updated)
            # Approval locators survive the purge; only their pointer is downgraded.
            for chunk, raw, records, offsets in purge:
                for record, (offset, length) in zip(records, offsets):
                    approval_sha = record.get("approval_ref_sha256")
                    if not approval_sha:
                        continue
                    existing = self._read_approval_use_unlocked(approval_sha)
                    if existing is not None and existing.get("key") != record.get("key"):
                        raise LedgerIntegrityError("approval-use locator conflict during prune")
                    pointer = self._archived_approval_pointer(
                        record, chunk["file"], offset, length,
                        sha256_bytes(raw[offset: offset + length]),
                    )
                    self._write_approval_use_locked(
                        approval_sha, record, self._purged_approval_pointer(pointer)
                    )
            overrides = self._archive_manifest_fields_locked()
            overrides.update(
                {
                    "active_receipts": self._count_active_receipts(),
                    "approval_count": self._approval_count_locked(),
                    "approval_highwater_ns": self._approval_highwater_locked(),
                    "task_counts": self._read_task_counts_locked(),
                }
            )
            self._next_manifest_locked(overrides)
            self._cache.clear()
            purged_names = [chunk["file"] for chunk, _, _, _ in purge]
            deleted_locators: list[str] = []
            for chunk, _, _, _ in purge:
                locator = chunk.get("locator")
                if isinstance(locator, dict):
                    deleted_locators.append(locator["file"])
                try:
                    (self.archive_dir / chunk["file"]).unlink()
                except FileNotFoundError:
                    pass
            for name in deleted_locators:
                try:
                    (self.archive_dir / name).unlink()
                except FileNotFoundError:
                    pass
            _fsync_directory(self.archive_dir)
            return {
                "purged_chunks": purged_names,
                "retained_chunks": len(kept),
                "purged_locators": deleted_locators,
            }

    def _count_active_receipts(self) -> int:
        return len(list(self.active_dir.glob("*.json")))

    def _approval_highwater_locked(self) -> int:
        if not self.approval_index_dir.is_dir():
            return 0
        highwater = 0
        for path in self.approval_index_dir.rglob("*.json"):
            document = read_json(path)
            if isinstance(document, dict) and type(document.get("created_at_ns")) is int:
                highwater = max(highwater, document["created_at_ns"])
        return highwater

    # -- startup recovery / index reconciliation ----------------------------

    def _repair_receipt_locators_locked(self, receipt: dict[str, Any]) -> None:
        key = receipt["key"]
        approval_sha = receipt.get("approval_ref_sha256")
        if approval_sha and _is_approval_ref(approval_sha):
            pointer = self._active_approval_pointer(receipt)
            if not self._receipt_path(key).is_file():
                located = self.locate_command(receipt["tool"], receipt["command_id"])
                if located.get("state") == "ARCHIVED":
                    raw = located["pointer"]
                    pointer = self._archived_approval_pointer(
                        receipt, raw["chunk"], raw["offset"], raw["length"],
                        raw["record_sha256"],
                    )
            try:
                self._write_approval_use_locked(approval_sha, receipt, pointer)
                self.startup["repaired_locators"] += 1
            except ApprovalAlreadyUsedError:
                raise
        task_id = receipt.get("task_id")
        if task_id:
            task = self._task_for_effect(task_id)
            if task is not None:
                self._upsert_task_summary_locked(task)

    def _upsert_task_summary_locked(self, task: dict[str, Any]) -> None:
        task_id = task.get("task_id")
        if not isinstance(task_id, str) or not task_id:
            raise LedgerIntegrityError("task identity missing")
        created = task.get("created_at_ns")
        month = self._task_month(task)
        directory = self.task_index_dir / month
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / f"{task_id}.json"
        body = {
            "schema": TASK_SUMMARY_SCHEMA,
            "task_id": task_id,
            "month": month,
            "created_at_ns": created if type(created) is int else 0,
            "updated_at_ns": task.get("updated_at_ns")
            if type(task.get("updated_at_ns")) is int
            else self._now(),
        }
        for name in TASK_SUMMARY_FIELDS:
            if name in task:
                body[name] = _bounded_value(task.get(name))
        atomic_write_text(path, canonical_json(_seal_body(body, "summary_digest")))

    def _read_task_summary_path(self, path: Path) -> dict[str, Any]:
        self.io_stats["task_summary_reads"] += 1
        document = _strict_object(path)
        if document is None:
            raise LedgerIntegrityError(f"task summary locator missing: {path.name}")
        body = _verify_seal(document, "task summary locator", "summary_digest")
        if (body.get("schema") != TASK_SUMMARY_SCHEMA
                or not isinstance(body.get("task_id"), str)
                or path.stem != body["task_id"]):
            raise LedgerIntegrityError(f"invalid task summary identity: {path.name}")
        return body

    def _reconcile_manifest_locked(self, task_counts: dict[str, Any] | None = None) -> dict[str, Any]:
        """Recompute locator coverage from the index documents (startup only)."""
        previous = self._load_manifest_locked() or self._default_manifest()
        archive = self._archive_manifest_fields_locked()
        self._repair_approval_locators_locked()
        if task_counts is None:
            task_counts = self._read_task_counts_locked()
        overrides = {
            "active_receipts": self._count_active_receipts(),
            "archive_chunks": archive["archive_chunks"],
            "archive_next_sequence": archive["archive_next_sequence"],
            "approval_count": self._approval_count_locked(),
            "approval_highwater_ns": self._approval_highwater_locked(),
            "task_counts": task_counts if task_counts is not None else previous["task_counts"],
        }
        if all(previous.get(key) == value for key, value in overrides.items()):
            return previous
        return self._next_manifest_locked(overrides)

    def _repair_approval_locators_locked(self) -> None:
        """Repair crash-window approval pointers from locator metadata only."""
        if not self.approval_index_dir.is_dir():
            return
        index = self._load_archive_index_locked()
        chunk_by_name = {chunk["file"]: chunk for chunk in index["chunks"]}
        chunk_lookup: dict[str, tuple[dict[str, Any], int, int, str]] | None = None
        for path in sorted(self.approval_index_dir.rglob("*.json")):
            approval_sha = path.stem
            record = self._read_approval_use_unlocked(approval_sha)
            if record is None:
                raise LedgerIntegrityError("approval-use locator disappeared during recovery")
            pointer = record["receipt"]
            expected_state = pointer["state"]
            key = record["key"]
            active_exists = self._receipt_path(key).is_file()
            if pointer["state"] == "PURGED":
                continue
            if pointer["state"] == "ACTIVE" and active_exists:
                continue
            if pointer["state"] == "ARCHIVED":
                chunk = chunk_by_name.get(pointer.get("chunk"))
                if chunk is not None and (self.archive_dir / chunk["file"]).is_file():
                    continue
            # Repair an inconsistent pointer from surviving authority.
            repaired: dict[str, Any] | None = None
            if active_exists:
                receipt = self._read_active_receipt_unlocked(key)
                if receipt is not None:
                    repaired = self._active_approval_pointer(receipt)
            if repaired is None:
                if chunk_lookup is None:
                    chunk_lookup = {}
                    for chunk in index["chunks"]:
                        locator = self._load_chunk_locator_unlocked(chunk)
                        if locator is None:
                            continue
                        entry = locator["keys"].get(key)
                        if entry is not None:
                            chunk_lookup[key] = (
                                chunk, entry["offset"], entry["length"],
                                entry["record_sha256"],
                            )
                located = chunk_lookup.get(key)
                if located is not None:
                    chunk, offset, length, record_sha = located
                    repaired = {
                        "state": "ARCHIVED",
                        "file": None,
                        "chunk": chunk["file"],
                        "offset": offset,
                        "length": length,
                        "record_sha256": record_sha,
                        "record_retained": True,
                    }
            if repaired is None:
                repaired = self._purged_approval_pointer(pointer)
            if repaired["state"] != expected_state or repaired != pointer:
                task_id = record.get("task_id")
                self._write_approval_use_locked(
                    approval_sha,
                    {
                        "key": key,
                        "tool": record.get("tool"),
                        "command_id": record.get("command_id"),
                        "task_id": task_id,
                        "created_at_ns": record.get("created_at_ns"),
                    },
                    repaired,
                )
                self.startup["repaired_locators"] += 1

    def recover(self) -> dict[str, Any]:
        """Resolve every pre-restart intent / running task. Never re-executes."""
        with self.transaction():
            self._active_claims.clear()
            for intent_path in sorted(self.intent_dir.glob("*.json")):
                intent = _strict_object(intent_path)
                if intent is None:
                    continue
                if intent.get("schema") != INTENT_SCHEMA or intent.get("key") != intent_path.stem:
                    raise LedgerIntegrityError("pending intent identity mismatch")
                key = intent_path.stem
                self._active_claims.pop(key, None)
                if self._claim_is_live_locked(key, intent, intent.get("claim")):
                    self.startup["in_flight_intents"] += 1
                    continue
                receipt = self._lookup_receipt_locked(key)
                if receipt is not None:
                    repaired_before = self.startup["repaired_locators"]
                    self._repair_receipt_locators_locked(receipt)
                    if self.startup["repaired_locators"] > repaired_before:
                        # The receipt was durable but its locator was not: this is the
                        # documented crash window repaired before the facade serves.
                        self.startup["recovered_receipts"] += 1
                    self._remove_intent_locked(key)
                    continue
                if intent.get("effect_kind") in (EFFECT_TASK, EFFECT_BACKTEST_CANCEL):
                    task = self._intent_task(intent)
                    if task is not None:
                        receipt = self._receipt_from_task(key, intent, task)
                        self._write_receipt_locked(receipt)
                        self._remove_intent_locked(key)
                        self.startup["task_effects_recovered"] += 1
                        self.startup["recovered_receipts"] += 1
                    else:
                        # No task record => no side effect happened yet; safe to proceed
                        # on replay. Clear the stale claim so begin() can re-claim it.
                        intent = {**intent, "claim": None}
                        atomic_write_text(intent_path, canonical_json(intent))
                        self.startup["abandoned_intents"] += 1
                else:
                    intent["state"] = "UNCERTAIN_EFFECT"
                    intent["detail"] = (
                        "server restarted with a pending control command and no receipt; "
                        "the external side effect state is unknown and will not be retried"
                    )
                    atomic_write_text(intent_path, canonical_json(intent))
                    self.startup["uncertain_control_intents"] += 1
            for task_path in sorted(self.task_dir.glob("*.json")):
                task = read_json(task_path)
                if task is None:
                    continue
                try:
                    self._upsert_task_summary_locked(task)
                except LedgerIntegrityError:
                    raise
                if task.get("state") == TASK_RUNNING and not task.get("backtest_service_owned"):
                    pid = task.get("runner_pid") or task.get("pid")
                    owner = task.get("watcher_pid")
                    if any(isinstance(process, int) and process > 0 and _pid_alive(process) for process in (pid, owner)):
                        self.startup["running_tasks"] += 1
                        continue
                    result_path = task.get("result_path")
                    result = read_native_report(Path(result_path)) if result_path else None
                    finalized = self.finalize_backtest_task(task, result, None)
                    if finalized.get("state") == TASK_SUCCEEDED:
                        self.startup["recovered_receipts"] += 1
                    elif finalized.get("state") == TASK_INTERRUPTED:
                        self.startup["interrupted_tasks"] += 1
                    else:
                        # ABORTED / REFUSED / FAILED were recovered as their real outcome;
                        # they are never re-executed and never promoted to success.
                        self.startup["task_effects_recovered"] += 1
            self._reconcile_manifest_locked()
            return dict(self.startup)

    # -- explicit locator rebuild -------------------------------------------

    def rebuild_locator_index(self) -> dict[str, Any]:
        """Explicit isolated rebuild: verify authority then atomically publish pointers."""
        # The rebuild path is exactly what repairs a missing/corrupt manifest, so it must
        # not fail the ordinary "required index missing -> fail closed" gate.
        with self._writer_section(validate_index=False):
            previous = None
            try:
                previous = self._read_manifest_unlocked(require=False)
            except LedgerIntegrityError:
                previous = None
            start_generation = self._marker_generation()
            if previous is not None:
                start_generation = max(start_generation, int(previous["generation"]))
            report = self._build_locator_index_locked(rebuilding=True)
            report["generation"] = self._marker_generation()
            return report

    def _build_locator_index_locked(self, *, rebuilding: bool) -> dict[str, Any]:
        """Verify authoritative records, write every locator, publish the manifest last."""
        if not rebuilding:
            self.io_stats["full_history_scans"] += 1
        archive_index = self._read_or_reconstruct_archive_index_locked(rebuilding=rebuilding)
        chunks: list[dict[str, Any]] = []
        key_locations: dict[str, tuple[dict[str, Any], int, int, str]] = {}
        archived_records: dict[str, dict[str, Any]] = {}
        active_records: dict[str, dict[str, Any]] = {}
        for chunk in archive_index["chunks"]:
            raw, records, offsets = self._verified_chunk_raw(chunk)
            locator_body = self._chunk_locator_body(chunk, raw, records, offsets)
            locator_name = self._chunk_locator_name(chunk["file"])
            locator_text = canonical_json(_seal_body(locator_body))
            atomic_write_text(self.archive_dir / locator_name, locator_text)
            rebuilt_chunk = {
                **chunk,
                "bytes": len(raw),
                "locator": {
                    "file": locator_name,
                    "sha256": sha256_text(locator_text),
                    "records": len(records),
                },
            }
            if "created_at_ns" not in rebuilt_chunk:
                try:
                    rebuilt_chunk["created_at_ns"] = (
                        self.archive_dir / chunk["file"]
                    ).stat().st_mtime_ns
                except OSError:
                    rebuilt_chunk["created_at_ns"] = self._now()
            chunks.append(rebuilt_chunk)
            for record, (offset, length) in zip(records, offsets):
                key = record["key"]
                if key in archived_records:
                    if archived_records[key] != record:
                        raise LedgerIntegrityError(
                            "archive holds conflicting duplicate receipt identities"
                        )
                    continue
                archived_records[key] = record
                key_locations[key] = (
                    rebuilt_chunk, offset, length, sha256_bytes(raw[offset: offset + length]),
                )
        if (not self._archive_marker_path().exists()
                or archive_index.get("index_digest") is None
                or [chunk["file"] for chunk in archive_index["chunks"]]
                != [chunk["file"] for chunk in chunks]
                or any("locator" not in chunk for chunk in archive_index["chunks"])):
            archive_index = {
                "schema": ARCHIVE_SCHEMA,
                "chunks": chunks,
                "next_sequence": self._next_archive_sequence(
                    {"chunks": archive_index["chunks"], "next_sequence": archive_index.get("next_sequence", 1)}
                ),
            }
            self._publish_archive_index_locked(archive_index)
            if not self._archive_marker_path().exists():
                atomic_write_text(
                    self._archive_marker_path(),
                    ARCHIVE_SCHEMA + "\n",
                )
        # Active receipts are authority: validate every one and build approval pointers.
        approval_pointers: dict[str, tuple[dict[str, Any], dict[str, Any]]] = {}
        task_counts: dict[str, Any] = {"total": 0, "states": {}, "months": {}, "active_by_type": {}}
        for path in sorted(self.active_dir.glob("*.json")):
            receipt = _strict_object(path)
            if receipt is None:
                raise LedgerIntegrityError(f"active receipt disappeared: {path.name}")
            receipt = self._validate_receipt(receipt, path.stem)
            active_records[receipt["key"]] = receipt
            approval_sha = receipt.get("approval_ref_sha256")
            if approval_sha:
                self._record_approval_pointer(
                    approval_pointers, active_records, archived_records, key_locations,
                    approval_sha, receipt,
                )
        for key, receipt in archived_records.items():
            if key in active_records:
                continue
            approval_sha = receipt.get("approval_ref_sha256")
            if approval_sha:
                self._record_approval_pointer(
                    approval_pointers, active_records, archived_records, key_locations,
                    approval_sha, receipt,
                )
        # Intents must be strict identity objects; they stay authoritative pending markers.
        intents = 0
        for intent_path in sorted(self.intent_dir.glob("*.json")):
            intent = _strict_object(intent_path)
            if intent is None:
                continue
            if intent.get("schema") != INTENT_SCHEMA or intent.get("key") != intent_path.stem:
                raise LedgerIntegrityError("pending intent identity mismatch")
            intents += 1
        # Tasks: authoritative effect records; write bounded summaries.
        for task_path in sorted(self.task_dir.glob("*.json")):
            task = _strict_object(task_path)
            if task is None:
                continue
            if task.get("schema") != TASK_SCHEMA or task.get("task_id") != task_path.stem:
                raise LedgerIntegrityError("durable task identity mismatch")
            self._upsert_task_summary_locked(task)
            month = self._task_month(task)
            self._adjust_active(task_counts, task, 1)
            task_counts["total"] += 1
            task_counts["months"][month] = task_counts["months"].get(month, 0) + 1
            state = task.get("state") or "UNKNOWN"
            task_counts["states"][state] = task_counts["states"].get(state, 0) + 1
        # Preserve PURGED approval-use locators (their receipts are gone by design) and
        # reject any duplicate approval consumption across surviving authority records.
        existing_approvals: dict[str, dict[str, Any]] = {}
        corrupt_approvals: dict[str, str] = {}
        if self.approval_index_dir.is_dir():
            for path in sorted(self.approval_index_dir.rglob("*.json")):
                try:
                    record = self._read_approval_use_unlocked(path.stem)
                except LedgerIntegrityError as error:
                    corrupt_approvals[path.stem] = str(error)
                    continue
                if record is None:
                    continue
                existing_approvals[path.stem] = record
        for approval_sha, (receipt, pointer) in approval_pointers.items():
            existing = existing_approvals.get(approval_sha)
            if existing is not None and existing.get("key") != receipt.get("key"):
                raise LedgerIntegrityError(
                    "authority records show the same approval consumed by different commands"
                )
            self._write_approval_use_locked(approval_sha, receipt, pointer, repair=True)
        for approval_sha, record in existing_approvals.items():
            if approval_sha in approval_pointers:
                continue
            if record["receipt"]["state"] != "PURGED":
                # A receipt-less approval pointer is only valid as an explicit PURGED
                # tombstone; anything else is a crash window that must be classified.
                self._write_approval_use_locked(
                    approval_sha,
                    {
                        "key": record["key"],
                        "tool": record.get("tool"),
                        "command_id": record.get("command_id"),
                        "task_id": record.get("task_id"),
                        "created_at_ns": record.get("created_at_ns"),
                    },
                    self._purged_approval_pointer(record["receipt"]),
                )
        # A corrupt approval-use locator is a repairable pointer: authority-derived ones
        # were just rewritten; the rest become explicit fail-closed PURGED tombstones.
        for approval_sha, error in corrupt_approvals.items():
            if approval_sha in approval_pointers:
                continue
            self._write_approval_tombstone_locked(approval_sha, error)
        orphan_chunks = sorted(
            {path.name for path in self.archive_dir.glob("chunk-*.jsonl")}
            - {chunk["file"] for chunk in archive_index["chunks"]}
        )
        generation = self._marker_generation() + 1
        overrides = {
            "generation": generation,
            "active_receipts": len(active_records),
            "archive_chunks": len(archive_index["chunks"]),
            "archive_next_sequence": int(archive_index.get("next_sequence") or 1),
            "approval_count": self._approval_count_locked(),
            "approval_highwater_ns": self._approval_highwater_locked(),
            "task_counts": task_counts,
        }
        self._next_manifest_locked(overrides, repair=True)
        return {
            "active_receipts": len(active_records),
            "archived_receipts": len(archived_records),
            "archive_chunks": len(archive_index["chunks"]),
            "approvals": len(approval_pointers),
            "tasks": task_counts["total"],
            "intents": intents,
            "orphan_chunks": orphan_chunks,
            "generation": self._marker_generation(),
        }

    def _read_or_reconstruct_archive_index_locked(self, *, rebuilding: bool) -> dict[str, Any]:
        try:
            return self._read_archive_index_unlocked()
        except LedgerIntegrityError:
            if not rebuilding:
                raise
        # Explicit rebuild may reconstruct the archive index from the sealed chunks that
        # are the authoritative archive records. Never guess: every reconstructed chunk
        # is fully digest/record verified below.
        files = sorted(self.archive_dir.glob("chunk-*.jsonl"))
        if not files:
            return {"schema": ARCHIVE_SCHEMA, "chunks": [], "next_sequence": 1}
        chunks: list[dict[str, Any]] = []
        sequence = 1
        for path in files:
            name = path.name
            if (not name.startswith("chunk-") or not name.endswith(".jsonl")
                    or not name[6:-6].isdigit()):
                raise LedgerIntegrityError(f"invalid chunk filename: {name}")
            locator_path = path.with_name(self._chunk_locator_name(name))
            records = 0
            for line in path.read_bytes().split(b"\n")[:-1]:
                if line:
                    records += 1
            chunks.append(
                {
                    "file": name,
                    "records": max(records, 1),
                    "sha256": sha256_bytes(path.read_bytes()),
                    "bytes": path.stat().st_size,
                    "created_at_ns": path.stat().st_mtime_ns,
                }
            )
            sequence = max(sequence, int(name[6:-6]) + 1)
            del locator_path
        return {
            "schema": ARCHIVE_SCHEMA,
            "chunks": chunks,
            "next_sequence": sequence,
        }

    def _write_approval_tombstone_locked(self, approval_sha256: str, error: str) -> None:
        """Explicit rebuild: keep a corrupted approval locator fail-closed and safe.

        The approval identity can still be recovered from the locator filename, so a
        tombstone guarantees a reused approval is refused even though the original
        consuming receipt metadata was lost.
        """
        if not _is_approval_ref(approval_sha256):
            raise LedgerIntegrityError("invalid approval identity")
        body = {
            "schema": APPROVAL_USE_SCHEMA,
            "identity": approval_sha256,
            "key": "",
            "tool": "",
            "command_id": "",
            "task_id": None,
            "created_at_ns": 0,
            "receipt": {
                "state": "PURGED",
                "file": None,
                "chunk": None,
                "offset": None,
                "length": None,
                "record_sha256": None,
                "record_retained": False,
            },
            "rebuilt_from_corrupt_locator": True,
            "corruption_detail": str(error)[:300],
        }
        atomic_write_text(
            self._approval_use_path(approval_sha256),
            canonical_json(_seal_body(body, "record_digest")),
        )

    def _record_approval_pointer(
        self,
        approval_pointers: dict[str, tuple[dict[str, Any], dict[str, Any]]],
        active_records: dict[str, dict[str, Any]],
        archived_records: dict[str, dict[str, Any]],
        key_locations: dict[str, tuple[dict[str, Any], int, int, str]],
        approval_sha: str,
        receipt: dict[str, Any],
    ) -> None:
        if not _is_approval_ref(approval_sha):
            raise LedgerIntegrityError("invalid approval identity in authorized receipt")
        previous = approval_pointers.get(approval_sha)
        if previous is not None and previous[0].get("key") != receipt.get("key"):
            raise LedgerIntegrityError(
                "authority records show the same approval consumed by different commands"
            )
        key = receipt["key"]
        if key in active_records:
            pointer = self._active_approval_pointer(receipt)
        else:
            located = key_locations.get(key)
            if located is None:
                raise LedgerIntegrityError("archived receipt has no exact chunk locator")
            chunk, offset, length, record_sha = located
            pointer = self._archived_approval_pointer(
                receipt, chunk["file"], offset, length, record_sha
            )
        approval_pointers[approval_sha] = (receipt, pointer)

    # -- tasks ---------------------------------------------------------------

    def _task_path(self, task_id: str) -> Path:
        return self.task_dir / f"{task_id}.json"

    def _task_counts_after(
        self, task: dict[str, Any], previous: dict[str, Any] | None
    ) -> dict[str, Any]:
        manifest = self._load_manifest_locked() or self._default_manifest()
        counts = copy.deepcopy(
            manifest.get("task_counts") or {"total": 0, "states": {}, "months": {}}
        )

        def add(target: dict[str, Any], row: dict[str, Any], sign: int) -> None:
            if "active_by_type" in target:
                self._adjust_active(target, row, sign)
            target["total"] += sign
            month = self._task_month(row)
            target["months"][month] = target["months"].get(month, 0) + sign
            if target["months"][month] <= 0:
                target["months"].pop(month, None)
            state = row.get("state") or "UNKNOWN"
            target["states"][state] = target["states"].get(state, 0) + sign
            if target["states"][state] <= 0:
                target["states"].pop(state, None)

        if previous is not None:
            add(counts, previous, -1)
        add(counts, task, 1)
        return counts

    def _write_task_locked(self, task: dict[str, Any], previous: dict[str, Any] | None) -> None:
        if task.get("task_type") == "BACKTEST":
            from myrmeon_mcp_diagnostics import record
            record(task, previous)
        atomic_write_text(self._task_path(task["task_id"]), canonical_json(task))
        self._upsert_task_summary_locked(task)
        counts = self._task_counts_after(task, previous)
        self._next_manifest_locked({"task_counts": counts})

    def create_task(self, task: dict[str, Any]) -> dict[str, Any]:
        with self.transaction():
            task_id = task["task_id"]
            path = self._task_path(task_id)
            existing = read_json(path)
            if existing is not None:
                return existing
            document = {
                "schema": TASK_SCHEMA,
                "created_at_ns": self._now(),
                **task,
            }
            self._write_task_locked(document, None)
            return document

    def update_task(self, task_id: str, **fields: Any) -> dict[str, Any]:
        with self.transaction():
            path = self._task_path(task_id)
            task = read_json(path)
            if task is None:
                raise KeyError(task_id)
            previous = dict(task)
            task.update(fields)
            self._write_task_locked(task, previous)
            return task

    def finalize_backtest_task(
        self,
        task: dict[str, Any] | str,
        report: NativeReport | dict[str, Any] | None,
        exit_code: int | None,
    ) -> dict[str, Any]:
        """Finalize a backtest task from the real outcome semantics of its report.

        This is the ONLY place that promotes a backtest task to a terminal state; the
        MCP watcher and the startup recovery both use it, so completion can never be
        judged differently in the two paths. ``deterministic`` alone is NOT completion.
        """
        if isinstance(task, str):
            loaded = self.get_task(task)
            if loaded is None:
                raise KeyError(task)
            task = loaded
        # A parsed dictionary alone carries no evidence of the original byte stream.
        native = report if isinstance(report, NativeReport) else None
        classification = classify_backtest_outcome(native.document if native else report, exit_code)
        fields: dict[str, Any] = {
            "state": classification["state"],
            "outcome_status": classification["outcome_status"],
            "outcome_reason": classification["outcome_reason"],
            "deterministic": classification["deterministic"],
            "complete": classification["complete"],
            "aborted": classification["aborted"],
            "result_may_be_presented_as_complete": classification[
                "result_may_be_presented_as_complete"
            ],
            "exit_code": exit_code if exit_code is not None else classification.get("exit_code"),
            "finished_at_ns": self._now(),
            "updated_at_ns": self._now(),
            "recovered_after_restart": classification["state"]
            in (TASK_SUCCEEDED, TASK_ABORTED, TASK_REFUSED)
            and exit_code is None,
            "detail": classification["detail"],
        }
        if native is not None:
            fields.update(native.proof())
        if classification["partial"] is not None:
            fields["result"] = classification["partial"]
            fields["result_digest"] = sha256_text(
                canonical_json(classification["partial"])
            )
        if classification.get("input") is not None:
            fields["input"] = classification["input"]
        if classification.get("logical_time") is not None:
            fields["logical_time"] = classification["logical_time"]
        if classification.get("data_quality") is not None:
            fields["data_quality"] = classification["data_quality"]
        if classification.get("refusal") is not None:
            fields["refusal"] = classification["refusal"]
        with self.transaction():
            current = self.get_task(task["task_id"]) or task
            # Late finalizers must neither replace a pin nor bless a legacy terminal task.
            if current.get("state") in BACKTEST_TERMINAL_STATES:
                return current
            merged = {**current, **fields}
            self._write_task_locked(merged, current)
            return merged

    def get_task(self, task_id: str) -> dict[str, Any] | None:
        """Pure read: the authoritative task file, never under the writer lock."""
        if not task_id:
            return None
        return read_json(self._task_path(task_id))

    def iter_tasks(self):
        for path in self.task_dir.glob("*.json"):
            task = read_json(path)
            if task is not None:
                yield task

    def page_task_summaries(
        self,
        *,
        limit: int = 100,
        before: dict[str, Any] | None = None,
        principal: str | None = None,
        task_types: tuple[str, ...] | list[str] | None = None,
        command_id: str | None = None,
    ) -> dict[str, Any]:
        """Bounded, deterministic management page over the task summary locator.

        Work is bounded by the page size plus at most one month bucket; the caller never
        scans the whole task history. A coverage mismatch (missing summary bucket or
        wrong bucket count) fails closed instead of silently returning fewer tasks.
        """
        if type(limit) is not int or limit < 1:
            raise ValueError("limit must be a positive integer")
        limit = min(limit, 1000)
        before_position = _page_position(before)
        types = tuple(task_types) if task_types is not None else None
        if not self._index_required():
            rows: list[dict[str, Any]] = []
            for summary in self._legacy_task_summaries():
                if principal is not None and summary.get("principal") != principal:
                    continue
                if types is not None and summary.get("task_type") not in types:
                    continue
                if command_id is not None and summary.get("command_id") != command_id:
                    continue
                position = _summary_position(summary)
                if before_position is not None and not position < before_position:
                    continue
                rows.append(summary)
            rows.sort(key=_summary_position, reverse=True)
            next_before = _position_dict(rows[limit - 1]) if len(rows) > limit else None
            return {
                "rows": rows[:limit],
                "next_before": next_before,
                "manifest_generation": None,
                "months_scanned": 0,
            }
        manifest = self._read_manifest_unlocked(require=True)
        counts = manifest["task_counts"]
        months = sorted(counts["months"], reverse=True)
        candidates: list[dict[str, Any]] = []
        months_scanned = 0
        for month in months:
            directory = self.task_index_dir / month
            if not directory.is_dir():
                raise LedgerIntegrityError(
                    f"task summary month bucket missing: {month}; explicit rebuild required"
                )
            files = sorted(directory.glob("*.json"))
            if len(files) != counts["months"][month]:
                raise LedgerIntegrityError(
                    f"task summary coverage mismatch in {month}; explicit rebuild required"
                )
            bucket: list[dict[str, Any]] = []
            for path in files:
                summary = self._read_task_summary_path(path)
                if principal is not None and summary.get("principal") != principal:
                    continue
                if types is not None and summary.get("task_type") not in types:
                    continue
                if command_id is not None and summary.get("command_id") != command_id:
                    continue
                position = _summary_position(summary)
                if before_position is not None and not position < before_position:
                    continue
                bucket.append(summary)
            months_scanned += 1
            if bucket:
                candidates.extend(
                    heapq_nlargest(limit + 1 - len(candidates), bucket)
                )
            candidates.sort(key=_summary_position, reverse=True)
            if len(candidates) >= limit + 1:
                break
        next_before = _position_dict(candidates[limit - 1]) if len(candidates) > limit else None
        return {
            "rows": candidates[:limit],
            "next_before": next_before,
            "manifest_generation": int(manifest["generation"]),
            "months_scanned": months_scanned,
        }

    def _legacy_task_summaries(self):
        for path in self.task_dir.glob("*.json"):
            task = read_json(path)
            if task is None:
                continue
            summary = {"schema": TASK_SUMMARY_SCHEMA, "task_id": task.get("task_id")}
            for name in TASK_SUMMARY_FIELDS:
                if name in task:
                    summary[name] = task.get(name)
            yield summary

    def list_tasks(self, limit: int = 100) -> list[dict[str, Any]]:
        """Bounded management list page. Never scans the whole history when indexed."""
        if not self._index_required():
            tasks = []
            for path in sorted(
                self.task_dir.glob("*.json"),
                key=lambda p: p.stat().st_mtime_ns,
                reverse=True,
            )[:limit]:
                task = read_json(path)
                if task is not None:
                    tasks.append(task)
            return tasks
        page = self.page_task_summaries(limit=limit)
        tasks = []
        for summary in page["rows"]:
            task = self.get_task(summary["task_id"])
            if task is None:
                raise LedgerIntegrityError(
                    "task summary locator points at a missing authoritative task"
                )
            tasks.append(task)
        return tasks

    def status(self) -> dict[str, Any]:
        """Read-only counters; no writer lock and no full task-history scan."""
        tasks_by_state: dict[str, int] = {}
        locator = None
        if self._index_required():
            manifest = self._read_manifest_unlocked(require=True)
            active = int(manifest["active_receipts"])
            intents = len(list(self.intent_dir.glob("*.json")))
            archive_chunks = int(manifest["archive_chunks"])
            try:
                archive_document = self._load_archive_index_locked()
                archived_receipts = sum(
                    int(row.get("records", 0)) for row in archive_document["chunks"]
                )
            except LedgerIntegrityError:
                archived_receipts = -1
            tasks_by_state = dict(manifest["task_counts"]["states"])
            locator = {
                "generation": int(manifest["generation"]),
                "index_required": True,
                "approval_count": int(manifest["approval_count"]),
                "task_summaries": int(manifest["task_counts"]["total"]),
                "archive_next_sequence": int(manifest["archive_next_sequence"]),
            }
        else:
            # Pre-index ledger (migration only): the documented legacy scan fallback.
            self.io_stats["full_history_scans"] += 1
            active = len(list(self.active_dir.glob("*.json")))
            intents = len(list(self.intent_dir.glob("*.json")))
            index = self._read_archive_index_unlocked()
            archive_chunks = len(index.get("chunks", []))
            archived_receipts = sum(int(chunk.get("records", 0)) for chunk in index.get("chunks", []))
            for task in self.iter_tasks():
                state = task.get("state", "UNKNOWN")
                tasks_by_state[state] = tasks_by_state.get(state, 0) + 1
        return {
            "root": str(self.root),
            "active_receipts": active,
            "max_active_receipts": self.max_active,
            "pending_intents": intents,
            "archive_chunks": archive_chunks,
            "archived_receipts": archived_receipts,
            "cache_entries": len(self._cache),
            "tasks_by_state": tasks_by_state,
            "locator": locator,
            "lock_stats": dict(self.lock_stats),
            "startup_recovery": self.startup,
        }


def _page_position(before: dict[str, Any] | None) -> tuple[int, str] | None:
    if before is None:
        return None
    if not isinstance(before, dict):
        raise ValueError("before cursor must be an object")
    created = before.get("created_at_ns")
    task_id = before.get("task_id")
    if type(created) is not int or not isinstance(task_id, str):
        raise ValueError("before cursor needs created_at_ns and task_id")
    return (created, task_id)


def _summary_position(summary: dict[str, Any]) -> tuple[int, str]:
    created = summary.get("created_at_ns")
    if type(created) is not int:
        created = 0
    return (created, str(summary.get("task_id") or ""))


def _position_dict(summary: dict[str, Any]) -> dict[str, Any]:
    created, task_id = _summary_position(summary)
    return {"created_at_ns": created, "task_id": task_id}


def heapq_nlargest(count: int, rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    import heapq

    if count <= 0:
        return []
    return heapq.nlargest(count, rows, key=_summary_position)


def _is_hex_approval(value: str) -> bool:
    return _is_approval_ref(value)


def _bounded(value: Any, depth: int = 0) -> Any:
    """Bound a JSON value so a malformed/huge report can never bloat a task record."""
    if depth > 4:
        return "..."
    if isinstance(value, str):
        return value if len(value) <= 2_000 else value[:2_000] + "...[truncated]"
    if isinstance(value, list):
        return [_bounded(item, depth + 1) for item in value[:32]]
    if isinstance(value, dict):
        return {
            str(key): _bounded(item, depth + 1) for key, item in list(value.items())[:96]
        }
    return value


def _bounded_report(report: dict[str, Any]) -> dict[str, Any]:
    """Bounded partial result kept on the durable task for every non-clean outcome.

    It preserves the real computed input/time ranges and the outcome block so an
    ABORTED/REFUSED task remains auditable; it never adds fields that would let a caller
    present it as a complete result.
    """
    keys = (
        "schema",
        "logical_run",
        "mode",
        "strategy_id",
        "strategy_version",
        "deterministic",
        "runs",
        "dataset_digest",
        "event_stream_digest",
        "ledger_digest",
        "manifest_digest",
        "plan_digest",
        "program_digest",
        "artifact_digest",
        "market_events",
        "orders",
        "fills",
        "rejected",
        "fees",
        "virtual_span_ns",
        "wall_ns",
        "no_order",
        "outcome",
        "input",
        "logical_time",
        "research_window",
        "effective_configuration",
        "data_quality",
        "resource_limits",
        "complete",
        "result_may_be_presented_as_complete",
    )
    bounded = {key: _bounded(report.get(key)) for key in keys if key in report}
    bounded.setdefault("complete", report.get("outcome", {}).get("status") == "COMPLETE")
    bounded["_bounded_partial_result"] = True
    return bounded


def backtest_presentation(task: dict[str, Any]) -> dict[str, Any]:
    """Keep task state and raw outcome separate from the publishable result."""
    status = task.get("outcome_status")
    coverage = task.get("result_may_be_presented_as_complete")
    if type(coverage) is not bool:
        coverage = None
    verdict = status
    if status == "COMPLETE":
        if coverage is False:
            verdict = "INCOMPLETE_COVERAGE"
        elif coverage is not True or task.get("state") != "SUCCEEDED":
            verdict = "COVERAGE_UNKNOWN"
    return {"outcome_status": status, "result_may_be_presented_as_complete": coverage,
            "result_verdict": verdict}


def classify_backtest_outcome(
    report: dict[str, Any] | None, exit_code: int | None
) -> dict[str, Any]:
    """Judge a real backtest outcome. Completion is `outcome.status == COMPLETE` only.

    * ``COMPLETE`` + deterministic -> ``SUCCEEDED`` (still flagged when the accepted
      input was incomplete so a caller cannot present it as a full result),
    * ``ABORTED`` -> ``ABORTED`` with the preserved partial result/input ranges,
    * ``REFUSED`` / data-quality refusal record -> ``REFUSED`` (no performance result),
    * anything without a real ``outcome.status`` -> ``FAILED``/``INTERRUPTED``; a legacy
      report that only carries ``deterministic`` can never be promoted to success.
    """
    base: dict[str, Any] = {
        "state": TASK_INTERRUPTED,
        "outcome_status": None,
        "outcome_reason": None,
        "deterministic": None,
        "complete": False,
        "aborted": False,
        "result_may_be_presented_as_complete": False,
        "partial": None,
        "input": None,
        "logical_time": None,
        "data_quality": None,
        "refusal": None,
        "detail": "",
    }
    if not isinstance(report, dict):
        if exit_code == 4:
            return {
                **base,
                "state": TASK_REFUSED,
                "outcome_status": "REFUSED",
                "outcome_reason": "DATA_QUALITY_REFUSED",
                "result_may_be_presented_as_complete": False,
                "detail": (
                    "the real runner refused the recorded input on data-quality grounds "
                    "and wrote no performance result; no completion is claimed"
                ),
            }
        return {
            **base,
            "state": TASK_FAILED if exit_code is not None else TASK_INTERRUPTED,
            "detail": (
                f"no complete report exists (exit {exit_code}); the command is never "
                "re-executed and no success is claimed"
            ),
        }
    if report.get("schema") == BACKTEST_REFUSAL_SCHEMA:
        outcome = report.get("outcome") if isinstance(report.get("outcome"), dict) else {}
        return {
            **base,
            "state": TASK_REFUSED,
            "outcome_status": str(outcome.get("status") or "REFUSED"),
            "outcome_reason": str(outcome.get("reason") or "DATA_QUALITY_REFUSED"),
            "refusal": _bounded(report),
            "detail": (
                "data-quality refusal: no performance result exists and nothing may be "
                "presented as a complete backtest"
            ),
        }
    outcome = report.get("outcome")
    outcome = outcome if isinstance(outcome, dict) else {}
    status = outcome.get("status") if isinstance(outcome.get("status"), str) else None
    reason = outcome.get("reason") if isinstance(outcome.get("reason"), str) else "UNKNOWN"
    deterministic = report.get("deterministic") is True
    data_quality = report.get("data_quality")
    quality = data_quality if isinstance(data_quality, dict) else {}
    quality_complete = quality.get("result_may_be_presented_as_complete")
    if type(quality_complete) is not bool:
        quality_complete = None
    partial = _bounded_report(report)
    common = {
        **base,
        "outcome_status": status,
        "outcome_reason": reason,
        "deterministic": deterministic,
        "partial": partial,
        "input": _bounded(report.get("input")),
        "logical_time": _bounded(report.get("logical_time")),
        "data_quality": _bounded(
            {
                "acceptance": quality.get("acceptance"),
                "result_may_be_presented_as_complete": quality_complete,
                "issues": quality.get("issues"),
            }
        ),
    }
    if status == "COMPLETE" and deterministic:
        return {
            **common,
            "state": TASK_SUCCEEDED,
            "complete": True,
            "result_may_be_presented_as_complete": quality_complete,
            "detail": (
                "complete deterministic run"
                if quality_complete is True
                else "run finished with incomplete coverage or recorded data-quality issues. Inspect the research window and input quality before using the result"
                if quality_complete is False
                else "run finished without verifiable coverage evidence"
            ),
        }
    if status == "ABORTED":
        return {
            **common,
            "state": TASK_ABORTED,
            "aborted": True,
            "complete": False,
            "result_may_be_presented_as_complete": False,
            "detail": (
                f"ABORTED ({reason}): early termination/resource cap/non-determinism. The "
                "partial result and its real input/time ranges are preserved; it is not a "
                "complete backtest result and no deploy success may be claimed"
            ),
        }
    if status == "REFUSED":
        return {
            **common,
            "state": TASK_REFUSED,
            "complete": False,
            "result_may_be_presented_as_complete": False,
            "detail": f"REFUSED ({reason}): no complete performance result exists",
        }
    return {
        **common,
        "state": TASK_FAILED,
        "complete": False,
        "result_may_be_presented_as_complete": False,
        "detail": (
            f"report outcome status {status!r} is not COMPLETE and deterministic={deterministic}; "
            "no success is claimed"
        ),
    }
