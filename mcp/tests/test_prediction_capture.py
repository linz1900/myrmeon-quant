"""Offline Reader capture and segmentation regressions."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import myrmeon_mcp_segments as jobs

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools/research/polymarket"))
import record_reader as reader
import replay_segments as replay


def book(sequence, identity, price=".4", channel="BOOK_SNAPSHOT"):
    return dict(channel=channel, source_generation=1, source_sequence=sequence, occurrence=identity,
                available_at_ns=sequence * 100, binding=dict(instrument="pm.fixture", channel=channel,
                product="PREDICTION_CLAIM", venue="polymarket"), rules_version="1", provenance="polymarket-market:fixture",
                continuity="COMPLETE", payload={"asks": [dict(price=".6", qty="2")],
                                                "bids": [dict(price=price, qty="2")]})


def lines(events):
    return [json.dumps(dict(raw_seq=i, raw_session="test", event=event, schema=replay.EVENT)).encode() + b"\n"
            for i, event in enumerate(events, 1)]


def report(data):
    return dict(file="archive.zst", first_seq=1 if data else None, last_seq=len(data) or None,
                written=len(data), session="test", complete=True,
                readback={"content_sha256": hashlib.sha256(b"".join(data)).hexdigest()})


class CaptureTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.quality = self.folder / "raw-quality.json"
        self.args = SimpleNamespace(output=self.folder, replay="fixture", market_id="123")

    def inspect(self, data, code=0):
        reader.write(self.quality, dict(raw=report(data), status="FAILED" if code else "READY",
                                        raw_integrity="COMPLETE", source_gaps=0, venue="polymarket", instrument="pm.fixture"))
        with patch.object(replay, "records", return_value=data):
            return self.read(code)

    def read(self, code):
        return reader.inspect_archive(self.args, dict(name="Up", index=0, market_id="123", asset_id="1234", instrument="pm.fixture", condition="fixture", rules="1"), self.quality, self.folder, code, 1)

    def test_empty_and_refused(self):
        self.assertEqual(self.inspect([])["reason"], "NO_DATA")
        (self.folder / "reader.stderr.log").write_text("wss://secret (os error 10061)")
        item = self.inspect([], 1)
        self.assertEqual((item["status"], item["reason"], item["reader_exit"]), ("FAILED", "CONNECTION_REFUSED", 1))
        self.assertEqual(item["excluded"], [{"reason": "NO_DATA"}])
        self.assertFalse(item["segments"] or item["datasets"])
        self.assertNotIn("secret", json.dumps(item))

    @unittest.skipUnless(importlib.util.find_spec("zstandard"), "Reader zstandard dependency unavailable")
    def test_truncated_zstd(self):
        import zstandard
        data = lines([book(1, "a")])
        compressed = zstandard.ZstdCompressor().compress(b"".join(data))
        (self.folder / "archive.zst").write_bytes(compressed[:-1])
        reader.write(self.quality, dict(raw={**report(data), "bytes_written": len(compressed)}, status="READY",
                                        raw_integrity="COMPLETE", source_gaps=0, venue="polymarket", instrument="pm.fixture"))
        self.assertEqual(self.read(0)["reason"], "RAW_ARCHIVE_CORRUPT")

    def test_invalid_json(self):
        self.assertEqual(self.inspect([b"{"])["reason"], "DECODE_FAILED")

    def test_verified_projection(self):
        first = book(1, "a")
        data = lines([first, book(2, "b")])

        def normalize(binary, flag, request):
            staged = Path(request["feed"]["path"]).read_bytes()
            self.assertEqual(staged, data[0] + data[1])
            Path(request["output"]).write_bytes(b"fixture")
            return dict(rows=2, format="NORMALIZED_MARKET_EVENT_PARQUET")

        with patch.object(reader, "native", side_effect=normalize):
            item = self.inspect(data)
        self.assertEqual(item["status"], "READY")
        self.assertEqual(item["usable_duration_ns"], 100)
        self.assertEqual(len(item["datasets"]), 1)

    def test_exact_retransmission_keeps_raw_boundary(self):
        first = book(1, "a")
        data = lines([first, first, book(2, "b", channel="BOOK_DELTA"), book(3, "c")])
        with patch.object(replay, "records", return_value=data):
            spans, excluded, _ = replay.scan(None, report(data), 1)
        self.assertEqual([s["first_raw_seq"] for s in spans], [1, 4])
        self.assertEqual(excluded[0]["reason"], "EXACT_EVENT_RETRANSMISSION")

    def test_conflict_and_recurrence_do_not_bridge(self):
        for price, reason in [(".4", "REPEATED_EVENT_IDENTITY"), (".3", "EVENT_IDENTITY_CONFLICT")]:
            data = lines([book(1, "a"), book(2, "a", price), book(3, "b", channel="BOOK_DELTA"), book(4, "c")])
            with patch.object(replay, "records", return_value=data):
                spans, excluded, _ = replay.scan(None, report(data), 1)
            self.assertEqual([s["first_raw_seq"] for s in spans], [1, 4])
            self.assertEqual([e["reason"] for e in excluded], [reason, "WAITING_FOR_COMPLETE_SNAPSHOT"])

    def test_final_status_keeps_other_outcomes(self):
        reader.write(self.folder / "request.json", dict(market="123", seconds=300, capture_id="test"))
        failed = reader.failed(dict(name="Up"), "CONNECTION_REFUSED", 1)
        failed["recording_duration_ns"] = 25
        failed["private"] = "secret"

        def run(command, **kwargs):
            target = Path(command[-1])
            target.mkdir()
            reader.write(target / "capture-result.json", dict(market_id="123", captures=[
                failed, dict(outcome="Down", status="READY", segments=[
                    dict(id="ok", status="REPLAYABLE", start_ns=5, end_ns=10, datasets=[],
                         trade_identity=dict(verified=1, unverified=2))])]))
            return SimpleNamespace(returncode=1)

        with patch.object(jobs.subprocess, "run", side_effect=run):
            jobs.record(self.folder, self.folder)
        result = jobs.status(self.folder)
        self.assertEqual(result["state"], "INCOMPLETE")
        self.assertEqual(result["windows"][0]["outcomes"][0]["recording_duration_ns"], 25)
        self.assertNotIn("secret", json.dumps(result))
        self.assertEqual(list(jobs.iterate(self.folder))[1][1]["trade_identity"]["unverified"], 2)

    def test_crash_releases_slot(self):
        reader.write(self.folder / "request.json", dict(market="123", seconds=300, capture_id="test"))
        with patch.object(jobs.subprocess, "run", side_effect=RuntimeError("secret")), self.assertRaises(RuntimeError):
            jobs.record(self.folder, self.folder)
        self.assertEqual(jobs.status(self.folder)["reason"], "WORKER_FAILED")
