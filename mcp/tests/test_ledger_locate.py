#!/usr/bin/env python3
"""T13 (L05) targeted tests: MCP locator index, atomic commit order, lock scope.

Covers the v2.2 contract section 13 / TARGETED-ACCEPTANCE T13 / ISSUE5 decisions:

* locator indexes are durable pointers (never authority) with a sealed monotonic
  generation, exact locate and fail-closed behaviour when missing/corrupt;
* commit order intent(claim+approval fsync) -> effect (lock released) -> receipt fsync
  -> locator upsert -> intent removed last, with crash repair from the surviving intent;
* multiprocess duplicate command / duplicate approval execute exactly one side effect;
* pure reads (get_task / task page / report field page) do not wait for the writer lock;
* archive chunk numbering is monotonic, orphan chunks are ignored/never reused;
* prune under a concurrent reader never turns a retained receipt into a silent miss;
* explicit rebuild verifies authoritative records and repairs locators atomically.

Child-process entry points are plain `python test_ledger_locate.py <child> ...` calls so
the tests are real multi-process tests on Windows without spawn-pickling fragility.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

TEST_FILE = Path(__file__).resolve()
MCP_DIR = TEST_FILE.parent.parent
if str(MCP_DIR) not in sys.path:
    sys.path.insert(0, str(MCP_DIR))

from myrmeon_mcp_ledger import (  # noqa: E402
    APPROVAL_USE_SCHEMA,
    CHUNK_LOCATOR_SCHEMA,
    EFFECT_CONTROL,
    EFFECT_TASK,
    INTENT_SCHEMA,
    LOCATOR_SCHEMA,
    TASK_SUMMARY_SCHEMA,
    DurableLedger,
    LedgerIntegrityError,
    canonical_json,
    read_native_report,
    sha256_bytes,
    sha256_text,
)
from myrmeon_mcp_reports import page as report_page  # noqa: E402


# --------------------------------------------------------------------------------------
# Child process entry points
# --------------------------------------------------------------------------------------


def _write_status(path: str, payload) -> None:
    Path(path).write_text(json.dumps(payload), encoding="utf-8")


def _append_effect(path: str) -> None:
    with open(path, "a", encoding="utf-8", newline="\n") as handle:
        handle.write("effect\n")


def _sleep_until(when: str) -> None:
    target = float(when)
    while time.time() < target:
        time.sleep(0.005)


def _child_command(argv) -> int:
    root, tool, command_id, counter, status, start_at = argv
    _sleep_until(start_at)
    ledger = DurableLedger(Path(root), initiator="child")
    digest = sha256_text(canonical_json({"tool": tool, "command_id": command_id}))
    begin = ledger.begin(tool, command_id, digest, EFFECT_CONTROL)
    if begin.status == "PROCEED":
        _append_effect(counter)
        ledger.commit(
            tool,
            command_id,
            digest,
            effect_kind=EFFECT_CONTROL,
            effect_state="DISPATCHED",
            ok=True,
        )
    _write_status(status, {"status": begin.status})
    return 0


def _child_approval(argv) -> int:
    root, tool, command_id, approval, counter, status, start_at = argv
    _sleep_until(start_at)
    ledger = DurableLedger(Path(root), initiator="child")
    digest = sha256_text(
        canonical_json({"tool": tool, "command_id": command_id, "approval": approval})
    )
    begin = ledger.begin(
        tool, command_id, digest, EFFECT_TASK, None,
        approval_ref_sha256=approval,
    )
    if begin.status == "PROCEED":
        _append_effect(counter)
        ledger.commit(
            tool,
            command_id,
            digest,
            effect_kind=EFFECT_TASK,
            effect_state="ACCEPTED",
            ok=True,
            approval_ref_sha256=approval,
        )
    _write_status(status, {"status": begin.status})
    return 0


def _child_hold_lock(argv) -> int:
    from myrmeon_mcp_ledger import file_lock

    root, ready, hold_s = argv
    with file_lock(Path(root) / ".writer.lock"):
        Path(ready).write_text("held", encoding="utf-8")
        time.sleep(float(hold_s))
    return 0


def _child_prune(argv) -> int:
    root, cutoff, result = argv
    ledger = DurableLedger(Path(root), initiator="child")
    report = ledger.prune_archive(int(cutoff))
    _write_status(result, report)
    return 0


CHILD_COMMANDS = {
    "command": _child_command,
    "approval": _child_approval,
    "hold-lock": _child_hold_lock,
    "prune": _child_prune,
}


def _child_main(argv) -> int:
    command = argv[1]
    handler = CHILD_COMMANDS[command]
    try:
        return handler(argv[2:])
    except BaseException as error:  # pragma: no cover - child process only
        import traceback

        traceback.print_exc()
        print(f"CHILD_ERROR {type(error).__name__}: {error}", file=sys.stderr)
        return 1


# --------------------------------------------------------------------------------------
# Parent helpers
# --------------------------------------------------------------------------------------


class LedgerLocateTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="myrmeon-t13-")
        self.base = Path(self.temp.name)
        self.root = self.base / "state"
        self.clock = 100
        self.children: list[subprocess.Popen] = []

    def tearDown(self):
        for child in self.children:
            try:
                child.wait(timeout=30)
            except subprocess.TimeoutExpired:  # pragma: no cover
                child.kill()
        self.temp.cleanup()

    # -- helpers ---------------------------------------------------------

    def now(self) -> int:
        self.clock += 1
        return self.clock

    def ledger(self, **kwargs) -> DurableLedger:
        return DurableLedger(self.root, initiator="test", now_ns=self.now, **kwargs)

    def digest(self, tool: str, command_id: str, **extra) -> str:
        return sha256_text(canonical_json({"tool": tool, "command_id": command_id, **extra}))

    def control(self, ledger: DurableLedger, command_id: str, **kwargs) -> dict:
        digest = self.digest("control", command_id, **kwargs)
        begin = ledger.begin("control", command_id, digest, EFFECT_CONTROL)
        self.assertEqual(begin.status, "PROCEED", getattr(begin, "detail", ""))
        return ledger.commit(
            "control", command_id, digest,
            effect_kind=EFFECT_CONTROL, effect_state="DONE", ok=True,
        )

    def task_command(
        self, ledger: DurableLedger, command_id: str, task_id=None, approval=None
    ) -> dict:
        digest = self.digest("submit_strategy_plan", command_id, approval=approval)
        begin = ledger.begin(
            "submit_strategy_plan", command_id, digest, EFFECT_TASK, task_id,
            approval_ref_sha256=approval,
        )
        self.assertEqual(begin.status, "PROCEED")
        return ledger.commit(
            "submit_strategy_plan", command_id, digest,
            effect_kind=EFFECT_TASK, effect_state="ACCEPTED", ok=True,
            task_id=task_id, approval_ref_sha256=approval,
        )

    def populate(self, count: int, *, max_active: int = 8) -> DurableLedger:
        ledger = self.ledger(max_active=max_active)
        for index in range(count):
            self.control(ledger, f"cmd-{index:04d}")
        return ledger

    def spawn(self, *args) -> subprocess.Popen:
        child = subprocess.Popen(
            [sys.executable, str(TEST_FILE), *[str(item) for item in args]],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.children.append(child)
        return child

    def finish(self, child: subprocess.Popen) -> dict:
        stdout, stderr = child.communicate(timeout=120)
        if child.returncode != 0:
            self.fail(
                f"child failed rc={child.returncode}\nstdout={stdout.decode(errors='replace')}\n"
                f"stderr={stderr.decode(errors='replace')}"
            )
        return {}

    @staticmethod
    def read_status(path: Path) -> dict:
        return json.loads(Path(path).read_text(encoding="utf-8"))

    @staticmethod
    def wait_for(path: Path, timeout: float = 15.0) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if Path(path).exists():
                return
            time.sleep(0.01)
        raise AssertionError(f"child did not create {path}")

    @staticmethod
    def archive_index(root: Path) -> dict:
        return json.loads((root / "archive" / "index.json").read_text(encoding="utf-8"))

    @staticmethod
    def approval_files(root: Path) -> list:
        directory = root / "index" / "approvals"
        return sorted(directory.rglob("*.json")) if directory.is_dir() else []

    @staticmethod
    def effect_count(path: Path) -> int:
        if not Path(path).exists():
            return 0
        return len([line for line in Path(path).read_text(encoding="utf-8").splitlines() if line])

    # -- manifest / seal / monotonic numbering ---------------------------

    def test_manifest_generation_and_seal_monotonic(self):
        ledger = self.populate(20, max_active=8)
        approval = sha256_text("approval-manifest")
        self.task_command(ledger, "cmd-approval", approval=approval)
        first = ledger.locator_manifest()
        self.assertIsNotNone(first)
        self.assertEqual(first["schema"], LOCATOR_SCHEMA)
        self.assertTrue(first["index_required"])
        raw = json.loads((self.root / "index" / "manifest.json").read_text(encoding="utf-8"))
        body = {key: value for key, value in raw.items() if key != "index_digest"}
        self.assertEqual(raw["index_digest"], sha256_text(canonical_json(body)))
        index = self.archive_index(self.root)
        self.assertEqual(first["archive_chunks"], len(index["chunks"]))
        self.assertEqual(first["archive_next_sequence"], index["next_sequence"])
        maximum = max((int(row["file"][6:-6]) for row in index["chunks"]), default=0)
        self.assertGreaterEqual(index["next_sequence"], maximum + 1)
        self.assertEqual(first["approval_count"], 1)
        second = ledger.locator_manifest()
        self.control(ledger, "cmd-after")
        third = ledger.locator_manifest()
        self.assertGreater(third["generation"], first["generation"])
        self.assertGreaterEqual(third["generation"], second["generation"] + 1)
        # Every persisted pointer document is sealed and repairable metadata only.
        for path in list((self.root / "archive").glob("chunk-*.loc.json"))[:3]:
            document = json.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(document["schema"], CHUNK_LOCATOR_SCHEMA)
            body = {key: value for key, value in document.items() if key != "index_digest"}
            self.assertEqual(document["index_digest"], sha256_text(canonical_json(body)))
        approval_paths = self.approval_files(self.root)
        self.assertEqual(len(approval_paths), 1)
        document = json.loads(approval_paths[0].read_text(encoding="utf-8"))
        body = {key: value for key, value in document.items() if key != "record_digest"}
        self.assertEqual(document["record_digest"], sha256_text(canonical_json(body)))
        self.assertEqual(document["schema"], APPROVAL_USE_SCHEMA)

    def test_exact_locate_command_active_and_archived(self):
        ledger = self.populate(24, max_active=8)
        archived = ledger.locate_command("control", "cmd-0000")
        self.assertTrue(archived["found"])
        self.assertEqual(archived["state"], "ARCHIVED")
        pointer = archived["pointer"]
        chunk_path = self.root / "archive" / pointer["chunk"]
        raw = chunk_path.read_bytes()
        record_bytes = raw[pointer["offset"]: pointer["offset"] + pointer["length"]]
        self.assertEqual(sha256_bytes(record_bytes), pointer["record_sha256"])
        self.assertEqual(json.loads(record_bytes)["key"], archived["key"])
        active = ledger.locate_command("control", "cmd-0023")
        self.assertTrue(active["found"])
        self.assertEqual(active["state"], "ACTIVE")
        receipt = ledger.find_by_command("control", "cmd-0023")
        self.assertEqual(active["pointer"]["record_sha256"], sha256_text(canonical_json(receipt)))
        before = ledger.io_stats["chunk_verifications"]
        ledger.locate_command("control", "cmd-0000")
        self.assertEqual(ledger.io_stats["chunk_verifications"], before)

    def test_archive_lookup_reads_one_record_not_all_chunks(self):
        self.populate(40, max_active=8)
        reader = self.ledger(max_active=8)
        reader.io_stats["record_reads"] = 0
        reader.io_stats["chunk_verifications"] = 0
        found = reader.find_by_command("control", "cmd-0000")
        self.assertIsNotNone(found)
        self.assertTrue(found.get("archived"))
        self.assertEqual(reader.io_stats["record_reads"], 1)
        self.assertEqual(reader.io_stats["chunk_verifications"], 0)
        self.assertLessEqual(
            reader.io_stats["locator_reads"], len(self.archive_index(self.root)["chunks"])
        )

    def test_orphan_chunk_is_ignored_and_number_never_reused(self):
        ledger = self.populate(20, max_active=8)
        index = self.archive_index(self.root)
        sequence = int(index["next_sequence"])
        orphan = self.root / "archive" / f"chunk-{sequence:06d}.jsonl"
        orphan.write_text('{"junk": "unpublished orphan chunk"}\n', encoding="utf-8")
        for extra in range(8):
            self.control(ledger, f"cmd-extra-{extra}")
        after = self.archive_index(self.root)
        names = [row["file"] for row in after["chunks"]]
        self.assertNotIn(orphan.name, names)
        self.assertGreater(int(after["next_sequence"]), sequence + 1)
        self.assertTrue(orphan.exists())
        self.assertIsNotNone(self.ledger(max_active=8).find_by_command("control", "cmd-0000"))
        manifest = ledger.locator_manifest()
        self.assertEqual(manifest["archive_chunks"], len(after["chunks"]))

    # -- fail closed / rebuild -------------------------------------------

    def test_missing_or_corrupt_index_fails_closed_then_rebuild_repairs(self):
        ledger = self.ledger(max_active=8)
        approval = sha256_text("approval-rebuild")
        self.task_command(ledger, "cmd-approval", approval=approval)
        for index in range(24):
            self.control(ledger, f"cmd-{index:04d}")
        self.assertEqual(ledger.locate_command("control", "cmd-0000")["state"], "ARCHIVED")
        # 1. manifest deleted while the required marker/index remain -----------------
        (self.root / "index" / "manifest.json").unlink()
        broken = self.ledger(max_active=8)
        with self.assertRaises(LedgerIntegrityError):
            broken.find_by_command("control", "cmd-0000")
        with self.assertRaises(LedgerIntegrityError):
            broken.approval_already_used(approval)
        self.assertEqual(broken.io_stats["chunk_verifications"], 0)  # no full scan fallback
        report = broken.rebuild_locator_index()
        self.assertEqual(report["active_receipts"], len(list((self.root / "active").glob("*.json"))))
        self.assertEqual(report["approvals"], 1)
        self.assertIsNotNone(broken.find_by_command("control", "cmd-0000"))
        self.assertIsNotNone(broken.approval_already_used(approval))
        manifest = broken.locator_manifest()
        self.assertEqual(manifest["approval_count"], 1)
        self.assertEqual(manifest["archive_chunks"], len(self.archive_index(self.root)["chunks"]))
        self.assertEqual(manifest["task_counts"]["total"], 0)
        # 2. corrupt approval-use locator -------------------------------------------
        approval_path = self.approval_files(self.root)[0]
        approval_path.write_text("{", encoding="utf-8")
        corrupt = self.ledger(max_active=8)
        with self.assertRaises(LedgerIntegrityError):
            corrupt.approval_already_used(approval)
        corrupt.rebuild_locator_index()
        self.assertIsNotNone(corrupt.approval_already_used(approval))
        # 3. corrupt archive index seal: explicit rebuild from sealed chunk authority -
        archive_index_path = self.root / "archive" / "index.json"
        document = json.loads(archive_index_path.read_text(encoding="utf-8"))
        document["chunks"] = []
        archive_index_path.write_text(json.dumps(document), encoding="utf-8")
        corrupt2 = self.ledger(max_active=8)
        with self.assertRaises(LedgerIntegrityError):
            corrupt2.find_by_command("control", "cmd-0000")
        rebuilt = corrupt2.rebuild_locator_index()
        self.assertGreaterEqual(rebuilt["archive_chunks"], 1)
        self.assertIsNotNone(corrupt2.find_by_command("control", "cmd-0000"))
        # 4. missing chunk locator: fail closed, explicit rebuild rewrites it --------
        located = corrupt2.locate_command("control", "cmd-0000")
        chunk = located["pointer"]["chunk"]
        locator = self.root / "archive" / (chunk[: -len(".jsonl")] + ".loc.json")
        locator.unlink()
        missing = self.ledger(max_active=8)
        with self.assertRaises(LedgerIntegrityError):
            missing.find_by_command("control", "cmd-0000")
        missing.rebuild_locator_index()
        self.assertIsNotNone(missing.find_by_command("control", "cmd-0000"))

    def test_missing_authoritative_chunk_stays_fail_closed(self):
        ledger = self.populate(24, max_active=8)
        located = ledger.locate_command("control", "cmd-0000")
        chunk = located["pointer"]["chunk"]
        (self.root / "archive" / chunk).unlink()
        reader = self.ledger(max_active=8)
        with self.assertRaises(LedgerIntegrityError):
            reader.find_by_command("control", "cmd-0000")
        # Authority is gone: rebuild must refuse, never silently drop the record.
        with self.assertRaises(LedgerIntegrityError):
            reader.rebuild_locator_index()

    # -- commit order / crash recovery -----------------------------------

    def test_crash_window_after_receipt_before_locator_is_repaired_by_intent(self):
        ledger = self.ledger()
        approval = sha256_text("approval-crash")
        command_id = "cmd-crash"
        task_id = "task-" + "a" * 24
        digest = self.digest("submit_strategy_plan", command_id, approval=approval)
        begin = ledger.begin(
            "submit_strategy_plan", command_id, digest, EFFECT_TASK, task_id,
            approval_ref_sha256=approval,
        )
        self.assertEqual(begin.status, "PROCEED")
        ledger.create_task({"task_id": task_id, "task_type": "STRATEGY_PLAN", "state": "ACCEPTED"})
        # Injected crash after the receipt fsync but before the locator upsert.
        from unittest import mock

        with mock.patch.object(
            ledger, "_write_approval_use_locked", side_effect=OSError("injected crash")
        ):
            with self.assertRaises(OSError):
                ledger.commit(
                    "submit_strategy_plan", command_id, digest,
                    effect_kind=EFFECT_TASK, effect_state="ACCEPTED", ok=True,
                    task_id=task_id, approval_ref_sha256=approval,
                )
        key = ledger.command_key("submit_strategy_plan", command_id)
        self.assertTrue((self.root / "active" / f"{key}.json").is_file())
        self.assertTrue((self.root / "intents" / f"{key}.json").is_file())
        self.assertEqual(self.approval_files(self.root), [])
        restarted = self.ledger()
        startup = restarted.recover()
        self.assertGreaterEqual(startup["recovered_receipts"], 1)
        self.assertFalse((self.root / "intents" / f"{key}.json").exists())
        self.assertEqual(len(self.approval_files(self.root)), 1)
        found = restarted.approval_already_used(approval)
        self.assertIsNotNone(found)
        self.assertEqual(found["command_id"], command_id)
        self.assertTrue(found["receipt_retained"])
        # Recovery is idempotent: a second recover keeps exactly one locator record.
        restarted.recover()
        self.assertEqual(len(self.approval_files(self.root)), 1)

    def test_recovered_task_receipt_preserves_approval_semantics(self):
        ledger = self.ledger()
        approval = sha256_text("approval-recovered")
        command_id = "cmd-recovered"
        task_id = "task-" + "b" * 24
        digest = self.digest("submit_strategy_plan", command_id, approval=approval)
        begin = ledger.begin(
            "submit_strategy_plan", command_id, digest, EFFECT_TASK, task_id,
            approval_ref_sha256=approval,
        )
        self.assertEqual(begin.status, "PROCEED")
        ledger.create_task(
            {"task_id": task_id, "task_type": "STRATEGY_PLAN", "state": "PLAN_RECORDED"}
        )
        restarted = self.ledger()
        startup = restarted.recover()
        self.assertEqual(startup["task_effects_recovered"], 1)
        receipt = restarted.find_by_command("submit_strategy_plan", command_id)
        self.assertIsNotNone(receipt)
        self.assertEqual(receipt["approval_ref_sha256"], approval)
        self.assertFalse(receipt["ok"])
        self.assertEqual(restarted.approval_already_used(approval)["command_id"], command_id)
        # A different command reusing the recovered approval is refused.
        digest2 = self.digest("submit_strategy_plan", "cmd-other", approval=approval)
        second = restarted.begin(
            "submit_strategy_plan", "cmd-other", digest2, EFFECT_TASK, None,
            approval_ref_sha256=approval,
        )
        self.assertEqual(second.status, "APPROVAL_USED")

    def test_same_process_duplicate_command_is_in_flight(self):
        ledger = self.ledger()
        digest = self.digest("control", "cmd-same")
        first = ledger.begin("control", "cmd-same", digest, EFFECT_CONTROL)
        self.assertEqual(first.status, "PROCEED")
        duplicate = ledger.begin("control", "cmd-same", digest, EFFECT_CONTROL)
        self.assertEqual(duplicate.status, "IN_FLIGHT")
        ledger.commit(
            "control", "cmd-same", digest,
            effect_kind=EFFECT_CONTROL, effect_state="DONE", ok=True,
        )
        replay = ledger.begin("control", "cmd-same", digest, EFFECT_CONTROL)
        self.assertEqual(replay.status, "REPLAY")

    # -- task page / lock scope ------------------------------------------

    def test_task_page_cursor_is_deterministic_and_bounded(self):
        ledger = self.ledger()
        for index in range(40):
            ledger.create_task(
                {
                    "task_id": f"task-{index:024d}",
                    "task_type": "BACKTEST",
                    "state": "QUEUED" if index % 2 else "SUCCEEDED",
                    "principal": "test",
                    "created_at_ns": index + 1,
                    "updated_at_ns": index + 1,
                }
            )
        manifest = ledger.locator_manifest()
        self.assertEqual(manifest["task_counts"]["total"], 40)
        first = ledger.page_task_summaries(limit=10, principal="test", task_types=("BACKTEST",))
        again = ledger.page_task_summaries(limit=10, principal="test", task_types=("BACKTEST",))
        self.assertEqual(first["rows"], again["rows"])
        self.assertEqual(len(first["rows"]), 10)
        self.assertLessEqual(first["months_scanned"], 1)  # page size + one bucket bound
        self.assertIsNotNone(first["next_before"])
        collected = list(first["rows"])
        cursor = first["next_before"]
        while cursor is not None:
            following = ledger.page_task_summaries(
                limit=10, before=cursor, principal="test", task_types=("BACKTEST",)
            )
            collected.extend(following["rows"])
            cursor = following["next_before"]
        self.assertEqual(len(collected), 40)
        self.assertEqual(len({row["task_id"] for row in collected}), 40)
        positions = [(row["created_at_ns"], row["task_id"]) for row in collected]
        self.assertEqual(positions, sorted(positions, reverse=True))
        self.assertEqual(len(ledger.list_tasks(5)), 5)
        acquired = ledger.lock_stats["acquired"]
        ledger.page_task_summaries(limit=10, principal="test")
        ledger.list_tasks(10)
        ledger.get_task("task-" + "0" * 24)
        self.assertEqual(ledger.lock_stats["acquired"], acquired)  # pure reads: no writer lock

    def test_read_only_get_task_and_report_page_do_not_wait_for_writer_lock(self):
        ledger = self.ledger()
        task_id = "task-" + "c" * 24
        ledger.create_task(
            {
                "task_id": task_id,
                "task_type": "BACKTEST",
                "state": "RUNNING",
                "principal": "test",
                "created_at_ns": 1,
                "updated_at_ns": 1,
            }
        )
        result_path = self.base / "report.json"
        document = b'{"outcome": {"status": "COMPLETE"}, "deterministic":true, "trace": [1,2,3]}'
        result_path.write_bytes(document)
        ledger.finalize_backtest_task(task_id, read_native_report(result_path), 0)
        cache_path = self.base / "report-index.json"
        ready = self.base / "writer-held"
        holder = self.spawn("hold-lock", self.root, ready, "0.9")
        self.wait_for(ready)
        try:
            acquired = ledger.lock_stats["acquired"]
            started = time.monotonic()
            task = ledger.get_task(task_id)
            self.assertIsNotNone(task)
            self.assertEqual(len(ledger.list_tasks(5)), 1)
            ledger.locator_manifest()
            fields = report_page(result_path, cache_path, task, {})
            self.assertEqual(fields["sha256"], sha256_bytes(document))
            read_elapsed = time.monotonic() - started
            self.assertLess(read_elapsed, 0.6, f"pure read waited {read_elapsed:.3f}s")
            self.assertEqual(ledger.lock_stats["acquired"], acquired)
            # Control: a writer really does wait for the held cross-process lock.
            write_started = time.monotonic()
            digest = self.digest("control", "cmd-lock-scope")
            begin = ledger.begin("control", "cmd-lock-scope", digest, EFFECT_CONTROL)
            write_elapsed = time.monotonic() - write_started
            self.assertEqual(begin.status, "PROCEED")
            self.assertGreater(write_elapsed, 0.35, "writer lock was not actually held")
            ledger.commit(
                "control", "cmd-lock-scope", digest,
                effect_kind=EFFECT_CONTROL, effect_state="DONE", ok=True,
            )
        finally:
            self.finish(holder)

    # -- multiprocess idempotency ----------------------------------------

    def test_duplicate_command_multi_process_single_effect(self):
        ledger = self.ledger()  # create the durable layout first
        counter = self.base / "effects-command.txt"
        start_at = str(time.time() + 0.6)
        status_one, status_two = self.base / "s1.json", self.base / "s2.json"
        first = self.spawn(
            "command", self.root, "control", "cmd-dup", counter, status_one, start_at
        )
        second = self.spawn(
            "command", self.root, "control", "cmd-dup", counter, status_two, start_at
        )
        self.finish(first)
        self.finish(second)
        statuses = {self.read_status(status_one)["status"], self.read_status(status_two)["status"]}
        self.assertIn("PROCEED", statuses)
        self.assertTrue(statuses <= {"PROCEED", "IN_FLIGHT", "REPLAY"}, statuses)
        self.assertEqual(self.effect_count(counter), 1)
        digest = sha256_text(canonical_json({"tool": "control", "command_id": "cmd-dup"}))
        replay = self.ledger().begin("control", "cmd-dup", digest, EFFECT_CONTROL)
        self.assertEqual(replay.status, "REPLAY")
        self.assertEqual(self.effect_count(counter), 1)

    def test_duplicate_approval_multi_process_single_consume(self):
        self.ledger()  # create the durable layout first
        approval = sha256_text("approval-shared")
        counter = self.base / "effects-approval.txt"
        start_at = str(time.time() + 0.6)
        statuses = []
        children = []
        for command_id in ("cmd-appr-one", "cmd-appr-two"):
            status = self.base / f"{command_id}.json"
            statuses.append(status)
            children.append(
                self.spawn(
                    "approval", self.root, "submit_strategy_plan", command_id,
                    approval, counter, status, start_at,
                )
            )
        for child in children:
            self.finish(child)
        outcomes = [self.read_status(path)["status"] for path in statuses]
        self.assertEqual(outcomes.count("PROCEED"), 1, outcomes)
        self.assertEqual(self.effect_count(counter), 1)
        self.assertEqual(len(self.approval_files(self.root)), 1)
        winner = self.ledger().approval_already_used(approval)
        self.assertIsNotNone(winner)
        digest = self.digest("submit_strategy_plan", "cmd-third", approval=approval)
        refused = self.ledger().begin(
            "submit_strategy_plan", "cmd-third", digest, EFFECT_TASK, None,
            approval_ref_sha256=approval,
        )
        self.assertEqual(refused.status, "APPROVAL_USED")

    def test_two_processes_do_not_execute_duplicate_effect_despite_overlap(self):
        """Second process sees the durable claim and returns IN_FLIGHT (not PROCEED)."""
        self.ledger()
        digest = sha256_text(canonical_json({"tool": "control", "command_id": "cmd-overlap"}))
        holder = DurableLedger(self.root, initiator="test")  # real clock: live claim lease
        begin = holder.begin("control", "cmd-overlap", digest, EFFECT_CONTROL)
        self.assertEqual(begin.status, "PROCEED")
        # A child process must not proceed while the parent claim is live.
        status = self.base / "overlap.json"
        child = self.spawn(
            "command", self.root, "control", "cmd-overlap",
            self.base / "effects-overlap.txt", status, str(time.time()),
        )
        self.finish(child)
        self.assertEqual(self.read_status(status)["status"], "IN_FLIGHT")
        self.assertEqual(self.effect_count(self.base / "effects-overlap.txt"), 0)
        holder.commit(
            "control", "cmd-overlap", digest,
            effect_kind=EFFECT_CONTROL, effect_state="DONE", ok=True,
        )

    # -- prune -----------------------------------------------------------

    def test_approval_index_survives_prune_and_restart(self):
        ledger = self.ledger(max_active=8)
        approval = sha256_text("approval-purged")
        self.task_command(ledger, "cmd-approval", approval=approval)
        for index in range(24):
            self.control(ledger, f"cmd-{index:04d}")
        self.assertEqual(
            ledger.locate_command("submit_strategy_plan", "cmd-approval")["state"], "ARCHIVED"
        )
        report = ledger.prune_archive(older_than_ns=self.now() + 10 ** 18)
        self.assertGreater(len(report["purged_chunks"]), 0)
        self.assertEqual(len(self.approval_files(self.root)), 1)  # operator audit retained
        restarted = self.ledger(max_active=8)
        found = restarted.approval_already_used(approval)
        self.assertIsNotNone(found)
        self.assertFalse(found["receipt_retained"])
        self.assertEqual(found["command_id"], "cmd-approval")
        digest = self.digest("submit_strategy_plan", "cmd-reuse", approval=approval)
        refused = restarted.begin(
            "submit_strategy_plan", "cmd-reuse", digest, EFFECT_TASK, None,
            approval_ref_sha256=approval,
        )
        self.assertEqual(refused.status, "APPROVAL_USED")

    def test_prune_under_concurrent_lookup_never_returns_absent(self):
        ledger = self.ledger(max_active=8)
        task_id = "task-" + "d" * 24
        ledger.create_task({"task_id": task_id, "task_type": "BACKTEST", "state": "SUCCEEDED"})
        approval = sha256_text("approval-race")
        key = ledger.command_key("control", "cmd-retained")
        digest = self.digest("control", "cmd-retained")
        self.assertEqual(ledger.begin("control", "cmd-retained", digest, EFFECT_CONTROL).status, "PROCEED")
        ledger.commit(
            "control", "cmd-retained", digest,
            effect_kind=EFFECT_CONTROL, effect_state="DONE", ok=True, task_id=task_id,
        )
        for index in range(30):
            self.control(ledger, f"cmd-{index:04d}")
        self.assertEqual(ledger.locate_command("control", "cmd-retained")["state"], "ARCHIVED")
        reader = self.ledger(max_active=8)
        report_path = self.base / "prune-report.json"
        cutoff = self.now() + 10 ** 18
        child = self.spawn("prune", self.root, cutoff, report_path)
        outcomes = []
        deadline = time.time() + 60
        while child.poll() is None and time.time() < deadline:
            try:
                outcomes.append(reader.find_by_command("control", "cmd-retained"))
            except LedgerIntegrityError as error:
                outcomes.append(error)
        self.finish(child)
        report = self.read_status(report_path)
        self.assertGreater(len(report["purged_chunks"]), 0)
        self.assertNotIn(
            reader.locate_command("control", "cmd-retained")["state"], ("ABSENT",)
        )
        # Never a silent "unknown command": retained receipt or explicit integrity error.
        self.assertTrue(outcomes)
        for outcome in outcomes:
            self.assertTrue(
                isinstance(outcome, dict) and outcome.get("tool") == "control",
                f"concurrent prune produced a silent miss: {outcome!r}",
            )
        self.assertEqual(reader.lock_stats["acquired"], 0)

    def test_prune_is_idempotent(self):
        ledger = self.populate(24, max_active=8)
        cutoff = self.now() + 10 ** 18
        first = ledger.prune_archive(cutoff)
        self.assertGreater(len(first["purged_chunks"]), 0)
        second = ledger.prune_archive(cutoff)
        self.assertEqual(second["purged_chunks"], [])
        manifest = ledger.locator_manifest()
        self.assertEqual(manifest["archive_chunks"], len(self.archive_index(self.root)["chunks"]))
        self.assertEqual(self.ledger(max_active=8).status()["archive_chunks"], len(self.archive_index(self.root)["chunks"]))


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] in CHILD_COMMANDS:
        raise SystemExit(_child_main(sys.argv))
    unittest.main()
