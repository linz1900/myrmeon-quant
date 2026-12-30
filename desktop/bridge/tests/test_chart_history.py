"""Offline desktop bridge requests against verified synthetic Raw archives."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / path) for path in ("ui", "ui/tests", "desktop/bridge")]
import workbench_bridge as bridge
from test_candles import START, SECOND, trade
from test_capture_candles import archive


class ChartHistory(unittest.TestCase):
    def history(self, events, **params):
        with tempfile.TemporaryDirectory() as directory:
            capture, _ = archive(Path(directory), events)
            capture.data["ended_at_ns"] = START + 3700 * SECOND
            with patch.object(bridge, "capture_index", return_value=({capture.key: capture}, [])):
                return bridge.METHODS["captures.history"]({"key": capture.key, "step_ms": 60_000, **params})

    def test_discovery_and_explicit_choices_keep_overlapping_feeds_separate(self):
        individual = trade(price="12", qty="1")
        aggregate = trade(price="55", qty="9", channel="TRADE")
        for events, params, source, price, volume in (
            ([individual], {}, "INDIVIDUAL_TRADE", "12", "1"),
            ([aggregate], {}, "TRADE", "55", "9"),
            ([aggregate, individual], {"channel": None}, "INDIVIDUAL_TRADE", "12", "1"),
            ([aggregate, individual], {"channel": "TRADE"}, "TRADE", "55", "9"),
            ([aggregate, individual], {"channel": "INDIVIDUAL_TRADE"}, "INDIVIDUAL_TRADE", "12", "1"),
        ):
            with self.subTest(params=params, source=source):
                result = self.history(events, **params)
                self.assertEqual(result["chart_channel"], source)
                self.assertEqual(result["preview_rows"], len(events))
                series = result["market_series"]
                self.assertEqual(series["source_ref"]["channel"], source)
                bar, = series["series"]["candles"]
                self.assertEqual((bar["close"], bar["volume"], bar["trades"]), (price, volume, 1))

    def test_empty_and_missing_channels_return_no_candles(self):
        for events, params in (([], {}), ([trade()], {"channel": "TRADE"}),
                               ([trade(channel="TRADE")], {"channel": "INDIVIDUAL_TRADE"})):
            result = self.history(events, **params)
            self.assertEqual(result["chart_channel"], params.get("channel"))
            self.assertEqual(result["empty_reason"], "NO_TRADE_CHANNEL")
            self.assertIsNone((result["market_series"] or {}).get("series"))
        with self.assertRaisesRegex(bridge.BridgeFault, "TRADE_CHANNEL_REQUIRED"):
            self.history([trade()], channel="QUOTE")

    def test_edges_and_distinct_source_gap_use_venue_clock(self):
        minute = 60 * SECOND
        for channel in ("TRADE", "INDIVIDUAL_TRADE"):
            rows = [trade(i, at=START + offset, price=str(i), channel=channel)
                    for i, offset in enumerate((minute - 1, minute, 60 * minute), 1)]
            rows[2]["source_quality"] = {"status": "GAP", "gaps": [
                {"clock": "occurred_at_ns", "start_ns": START + 2 * minute, "end_ns": START + 3 * minute}
            ]}
            series = self.history(rows)["market_series"]["series"]
            origin = START // 1_000_000
            bars = series["candles"]
            self.assertEqual([(bar["opened_ms"] - origin, bar["close"]) for bar in bars],
                             [(0, "1"), (60_000, "2"), (3_600_000, "3")])
            self.assertEqual(series["gaps"], [[origin + 120_000, origin + 180_000]])


if __name__ == "__main__":
    unittest.main()
