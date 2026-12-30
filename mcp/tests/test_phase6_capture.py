"""Isolated acceptance tests for the Reader and research capture boundaries."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / name) for name in ("ui", "tools/research/polymarket", "desktop/bridge")]

import capture as sampler
import market_capture
import myrmeon_mcp_segments as jobs
import myrmeon_storage
import record_reader as reader
import replay_segments as replay
from test_prediction_capture import book, lines


class CaptureAcceptance(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)

    @unittest.skipUnless(importlib.util.find_spec("mcp"), "MCP SDK required")
    def test_root_agreement_without_duplicate_inventory(self):
        base = self.folder / "data"
        legacy = base / "raw"
        lane = base / "paper-btc" / "raw"
        custom = self.folder / "custom"
        nested = custom / "nested"
        selected = self.folder / "external" / "perp-raw"
        for i, path in enumerate([legacy, lane, custom, nested, selected]):
            path.mkdir(parents=True)
            reader.write(path / f"capture-{i}.json", {"schema": "myrmeon-market-capture/1", "capture_id": str(i),
                        "archive_file": f"raw-market-{i}.jsonl.zst"})
            (path / f"raw-market-{i}.jsonl.zst").write_bytes(b"fixture")
        config = self.folder / "storage.json"
        reader.write(config, {"roots": {"raw": str(custom)}, "capture_roots": [str(nested), str(custom)]})
        env = dict(MYRMEON_DATA_ROOT=str(base), MYRMEON_STORAGE_CONFIG=str(config),
                   MYRMEON_CAPTURE_LANE=str(selected.parent), MYRMEON_UI_CAPTURE_ROOTS="",
                   MYRMEON_DESKTOP_ROOT=str(ROOT), MYRMEON_MCP_STATE_DIR=str(self.folder / "state"))
        with patch.dict(os.environ, env):
            import myrmeon_mcp_server as mcp
            import workbench_bridge as bridge

            with patch.object(mcp, "DATA_ROOT", base):
                from_mcp = mcp._market_capture_view("list_market_captures", {})
                from_bridge, warnings = bridge.capture_index()
                self.assertFalse(warnings)
                self.assertEqual({r["key"] for r in from_mcp["captures"]}, set(from_bridge))
                self.assertEqual(len(from_bridge), 5)
                row = myrmeon_storage.inventory(config, self.folder / "samples.db")["storage"]["raw"]
                self.assertEqual(set(row["roots"]), set(bridge.hello({})["capture_roots"]))
                self.assertEqual(row["files"], 10)
                self.assertEqual(row["bytes"], sum(path.stat().st_size for root in (legacy, lane, custom, selected)
                                                    for path in root.rglob("*") if path.is_file()))
                os.environ["MYRMEON_UI_CAPTURE_ROOTS"] = os.pathsep.join(map(str, [nested, custom, lane, custom]))
                self.assertEqual(set(market_capture.configured_roots()), {lane, custom})
                self.assertEqual(len(mcp._market_capture_view("list_market_captures", {})["captures"]), 3)
                self.assertEqual(myrmeon_storage.inventory(config, self.folder / "samples.db")["storage"]["raw"]["files"], 6)

    @unittest.skipUnless(importlib.util.find_spec("zstandard"), "zstandard required")
    def test_multiframe_valid_and_unfinished_tails(self):
        import zstandard
        from test_market_capture import fixture
        capture, _ = fixture(self.folder)
        archive = capture.data["archive"]
        capture.data.update(venue="polymarket", instrument="pm.fixture", channels={"BOOK_SNAPSHOT": 2})
        rows = [json.loads(row) for row in lines([book(1, "a"), book(2, "b")])]
        content = [json.dumps({**row, "raw_session": archive["session"]}).encode() + b"\n" for row in rows]
        digest = hashlib.sha256(b"".join(content)).hexdigest()
        archive.update(content_sha256=digest, written=2, enqueued=2, first_seq=1, last_seq=2)
        archive["readback"].update(content_sha256=digest, records=2, unique_records=2)
        compressor = zstandard.ZstdCompressor(write_checksum=True)
        path = capture.archive_path()
        complete = b"".join(compressor.compress(row) for row in content)
        path.write_bytes(complete)
        self.assertEqual(market_capture.read_history(capture)["quality"]["missing_archive_evidence"], ["bytes_written"])
        archive["bytes_written"] = len(complete)
        self.assertEqual(market_capture.read_history(capture)["records"], 2)
        self.assertEqual(replay.scan(path, archive, 1)[2], digest)
        for data, size in [(complete, len(complete) + 1), (complete[:-1], len(complete)),
                           (complete[:-1], len(complete)-1), (complete + b"bad", len(complete)+3),
                           (complete[:-1] + bytes([complete[-1] ^ 1]), len(complete))]:
            archive["bytes_written"] = size
            path.write_bytes(data)
            with self.assertRaises(market_capture.CaptureError) as desktop:
                market_capture.read_history(capture)
            with self.assertRaises(replay.raw_archive.ArchiveTailError) as research:
                replay.scan(path, archive, 1)
            self.assertEqual(desktop.exception.__cause__.readable_prefix_records,
                             research.exception.readable_prefix_records)
            self.assertEqual(research.exception.readable_prefix_records, 2 if data.startswith(complete) else 1)
        path.write_bytes(complete[:-1])
        del archive["bytes_written"]
        with self.assertRaises(ValueError):
            replay.scan(path, archive, 1)
        with self.assertRaises(market_capture.CaptureError):
            market_capture.read_history(capture)

    def test_folder_and_label_conflict_withhold_projection(self):
        claim = {"id": "1", "conditionId": "0xabc", "outcomes": ["Up", "Down"], "positionIds": ["1", "2"]}
        bound = reader.bound_outcome(claim, dict(name="Up", asset_id="1", instrument="pm.fixture", index=0))
        src = self.folder / "old" / "outcome-0"
        src.mkdir(parents=True)
        target = self.folder / "new"
        target.mkdir()
        reader.write(src / "reader.json", {"instrument": "pm.other", "polymarket_market": claim})
        args = SimpleNamespace(from_capture=src.parent, output=target, market_id="1")
        result = reader.capture_one(args, claim, bound)
        self.assertEqual((result["outcome"], result["reason"]), ("UNVERIFIED", "OUTCOME_BINDING_CONFLICT"))
        event = book(1, "a")
        event.update(provenance="polymarket-market:0xabc", rules_version=bound["rules"])
        for overrides in [dict(instrument="pm.other"), dict(condition="0xdef"),
                          dict(rules=reader.bound_outcome({**claim, "outcomes": ["Down", "Up"]}, {})["rules"])]:
            with patch.object(replay, "records", return_value=lines([event])), self.assertRaises(replay.OutcomeConflict):
                replay.scan(None, {"first_seq": 1, "session": "test"}, 1, expected={**bound, **overrides})

    def test_sampler_more_than_sixteen_markets_reports_tail_and_errors(self):
        def read(url):
            if "/markets/" in url:
                mid = url.split("/")[-1]
                if mid == "2":
                    raise ValueError("metadata")
                return 0, {"id": mid, "conditionId": mid, "clobTokenIds": json.dumps([mid, mid])}, "", None
            if url.endswith("=3"):
                raise ValueError("endpoint")
            return 1, [], "digest", None

        with patch.object(sampler, "read", side_effect=read) as calls:
            stats = sampler.capture([str(i) for i in range(1, 22)] + ["21", "1"], 1, self.folder)["markets"]
        self.assertEqual(calls.call_count, 21 + 20 * 2)
        self.assertTrue(stats["2"]["missing"])
        self.assertEqual(stats["3"]["sources"][0]["errors"], 1)
        self.assertFalse(stats["21"]["missing"])

    def test_short_late_and_disjoint_windows(self):
        self.assertEqual(len(jobs.expected_windows(1, 2, True)), 1)
        self.assertEqual(len(jobs.expected_windows(1, jobs.SLOT + 2, False)), 1)
        self.assertEqual(len(jobs.expected_windows(1, jobs.SLOT + 2, True)), 2)
        row = {"segments": [{"status": "REPLAYABLE", "start_ns": a, "end_ns": b}
                            for a, b in [(1, 3), (2, 5), (7, 9)]]}
        self.assertEqual(jobs._coverage(row, 0, 10)["missing_ns"], 4)
        self.assertEqual(jobs._coverage(row, 1, 5)["missing_ns"], 0)

    def test_projection_never_blocks_next_capture_and_missed_slot_is_retained(self):
        clock = SimpleNamespace(now=899 * jobs.SECOND)
        clock.time_ns = lambda: clock.now
        clock.sleep = lambda seconds: setattr(clock, "now", clock.now + int(seconds * jobs.SECOND))
        reader.write(self.folder / "request.json", {"market": "btc-15m", "capture_id": "w", "seconds": 1802})
        next_started = threading.Event()

        def run(command, **kwargs):
            target = Path(command[-1])
            target.mkdir()
            if "--capture-only" in command:
                reader.write(target / "market.json", {})
                if target.name == "recording-0":
                    clock.now = 1800 * jobs.SECOND
                else:
                    next_started.set()
                    clock.now = int(command[command.index("--deadline-ns") + 1])
            else:
                self.assertTrue(next_started.wait(3))
                reader.write(target / "capture-result.json", {"market_id": "1", "captures": [
                    {"outcome": "Up", "status": "READY", "segments": [
                        {"status": "REPLAYABLE", "start_ns": 0, "end_ns": 3000 * jobs.SECOND}]}]})
            return SimpleNamespace(returncode=0)

        def metadata(_, path, params):
            return {"id": "1", "slug": path.split("/")[-1]}, {}

        with (patch.object(jobs, "time", clock),
              patch.object(jobs.subprocess, "run", side_effect=run),
              patch("myrmeon_mcp_polymarket.read_public", side_effect=metadata)):
            jobs.record(self.folder, self.folder)
        result = jobs.status(self.folder)
        self.assertEqual(result["state"], "INCOMPLETE")
        self.assertEqual([r["state"] for r in result["windows"]], ["COMPLETE", "MISSED", "COMPLETE", "COMPLETE"])
