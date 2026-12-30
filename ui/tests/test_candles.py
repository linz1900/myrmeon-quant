"""Pure Decimal/PIT/economic-identity tests; no Streamlit, I/O or network."""
from copy import deepcopy
from decimal import Decimal, localcontext
import unittest

from candles import RecordedBars, auto_interval

SECOND = 1_000_000_000
START = 1_700_000_040 * SECOND


def trade(identity=1, *, at=START, price="100", qty="0.1", channel="INDIVIDUAL_TRADE", available=None):
    schema = "binance-spot-wire/1"
    return {"schema": "myrmeon-normalized-market-event/1", "binding": {
        "venue": "binance-spot", "product": "SPOT", "instrument": "BTCUSDT", "alias": "ticks",
        "channel": channel, "schema_version": schema, "authorized_scope": "data:public:read"},
        "channel": channel, "schema_version": schema, "provenance": "binance-spot:wire/1",
        "occurrence": f"individual-trade:{identity}" if channel == "INDIVIDUAL_TRADE" else f"trade:{identity}",
        "source_sequence": identity, "source_generation": 1, "occurred_at_ns": at,
        "received_at_ns": at, "available_at_ns": at if available is None else available, "continuity": "COMPLETE",
        "payload": {"kind": channel, "price": price, "qty": qty, "side": "BUY"}}


class CandleTests(unittest.TestCase):
    def aggregate(self, rows, **options):
        bars = RecordedBars(options.pop("step", 60_000), channel=options.pop("channel", "INDIVIDUAL_TRADE"), **options)
        for row in rows:
            bars.add(row)
        return bars.result({"dataset_id": "test"})

    def test_exact_decimal_ohlc_and_quantity_even_under_small_global_context(self):
        rows = [trade(1, price="100.12345678901234567890", qty="0.00000000000000000001"),
                trade(2, at=START + SECOND, price="101.00000000000000000001", qty="0.99999999999999999999"),
                trade(3, at=START + 2 * SECOND, price="99.99999999999999999999", qty="2")]
        with localcontext() as context:
            context.prec = 4
            bar = self.aggregate(rows).series.candles[0]
        self.assertEqual((bar.open, bar.high, bar.low, bar.close),
                         (rows[0]["payload"]["price"], rows[1]["payload"]["price"], rows[2]["payload"]["price"], rows[2]["payload"]["price"]))
        self.assertEqual(Decimal(bar.volume), Decimal("3"))

    def test_channels_are_explicit_and_never_mixed(self):
        rows = [trade(1), trade(1, price="9999", qty="100", channel="TRADE")]
        individual = self.aggregate(rows)
        aggregate = self.aggregate(rows, channel="TRADE")
        self.assertEqual(individual.series.candles[0].close, "100")
        self.assertEqual(aggregate.series.candles[0].close, "9999")
        self.assertEqual(individual.counts["other_channel"], 1)
        with self.assertRaisesRegex(ValueError, "CHANNEL"):
            RecordedBars(60_000, channel="ALL")

    def test_legacy_trade_payload_and_aggregate_payload_remain_supported(self):
        row = trade(channel="TRADE")
        self.assertEqual(RecordedBars(60_000).channel, "TRADE")
        self.assertEqual(self.aggregate([row], channel="TRADE").series.candles[0].trades, 1)
        row["payload"]["kind"] = "AGG_TRADE"
        self.assertIsNotNone(self.aggregate([row], channel="TRADE").series)

    def test_wrong_payload_channel_cannot_be_spoofed_as_an_individual_trade(self):
        row = trade()
        row["payload"]["kind"] = "AGG_TRADE"
        with self.assertRaisesRegex(ValueError, "PAYLOAD_CHANNEL_MISMATCH"):
            self.aggregate([row])

    def test_economic_identity_dedup_across_generation_alias_and_receipt(self):
        row = trade()
        again = deepcopy(row)
        again.update(source_generation=99, source_sequence=345, received_at_ns=START + SECOND,
                     available_at_ns=START + 2 * SECOND)
        again["binding"]["alias"] = "redelivery"
        again["payload"]["price"] = "100.00"
        result = self.aggregate([row, again])
        self.assertEqual(result.counts["unique_identities"], 1)
        self.assertEqual(result.counts["duplicates"], 1)
        self.assertEqual(result.series.candles[0].trades, 1)
        self.assertEqual(Decimal(result.series.candles[0].volume), Decimal("0.1"))

    def test_identity_conflicting_price_qty_side_or_source_time_is_rejected(self):
        original = trade()
        variants = []
        for field, value in (("price", "101"), ("qty", "0.2"), ("side", "SELL")):
            row = deepcopy(original)
            row["payload"][field] = value
            variants.append(row)
        row = deepcopy(original)
        row.update(occurred_at_ns=START + SECOND, available_at_ns=START + SECOND)
        variants.append(row)
        for conflict in variants:
            with self.subTest(conflict=conflict), self.assertRaisesRegex(ValueError, "IDENTITY_CONFLICT"):
                self.aggregate([original, conflict])

    def test_conflict_is_not_hidden_by_window_or_future_visibility(self):
        a, b = trade(), trade(price="101", available=START + 999 * SECOND)
        with self.assertRaisesRegex(ValueError, "IDENTITY_CONFLICT"):
            self.aggregate([a, b], end_ns=START, as_of_ns=START)

    def test_different_markets_are_not_blended_without_a_binding(self):
        a, b = trade(), trade(2)
        b["binding"]["instrument"] = "ETHUSDT"
        with self.assertRaisesRegex(ValueError, "BINDING_MISMATCH"):
            self.aggregate([a, b])

    def test_expected_binding_enforces_alias_and_market(self):
        row = trade()
        binding = {**row["binding"], "alias": "different"}
        with self.assertRaisesRegex(ValueError, "BINDING_MISMATCH"):
            self.aggregate([row], binding=binding)

    def test_source_time_drives_utc_bucket_not_fifty_second_receipt_delay(self):
        row = trade(at=START + 59 * SECOND, available=START + 110 * SECOND)
        row["received_at_ns"] = START + 109 * SECOND
        result = self.aggregate([row], as_of_ns=START + 110 * SECOND)
        self.assertEqual(result.series.candles[0].opened_ms, START // 1_000_000)
        self.assertEqual(result.window["observed_start_ns"], row["occurred_at_ns"])

    def test_constructor_asof_excludes_late_delivery(self):
        result = self.aggregate([trade(available=START + 50 * SECOND)], as_of_ns=START + SECOND)
        self.assertIsNone(result.series)
        self.assertEqual(result.empty_reason, "NO_VISIBLE_TRADES")
        self.assertEqual(result.counts["not_visible"], 1)

    def test_finish_time_asof_also_filters_compatibility_call(self):
        bars = RecordedBars(60_000, channel="INDIVIDUAL_TRADE")
        bars.add(trade(available=START + 50 * SECOND))
        self.assertIsNone(bars.series("old-call", START + SECOND))
        self.assertIsNone(bars.result(as_of_ns=START + SECOND).series)
        self.assertIsNotNone(bars.series("old-call", START + 50 * SECOND))

    def test_finish_time_cannot_widen_constructor_visibility(self):
        bars = RecordedBars(60_000, channel="INDIVIDUAL_TRADE", as_of_ns=START)
        bars.add(trade(available=START + SECOND))
        self.assertIsNone(bars.result(as_of_ns=START + 2 * SECOND).series)

    def test_duplicate_visible_delivery_is_used_once_even_if_invisible_delivery_arrives_first(self):
        late = trade(available=START + 50 * SECOND)
        visible = trade(available=START + SECOND)
        visible["source_generation"] = 2
        result = self.aggregate([late, visible], as_of_ns=START + SECOND)
        self.assertEqual(result.series.candles[0].trades, 1)
        self.assertEqual(result.counts["not_visible"], 0)

    def test_visible_before_window_occurrence_is_not_mixed_in(self):
        result = self.aggregate([trade(at=START - SECOND, available=START + SECOND)],
                                start_ns=START, end_ns=START + 2 * SECOND, as_of_ns=START + 100 * SECOND)
        self.assertIsNone(result.series)
        self.assertEqual(result.empty_reason, "NO_TRADES_IN_WINDOW")

    def test_window_bounds_are_inclusive_and_nanosecond_precise(self):
        rows = [trade(1, at=START - 1), trade(2, at=START), trade(3, at=START + 1), trade(4, at=START + 2)]
        result = self.aggregate(rows, start_ns=START, end_ns=START + 1)
        self.assertEqual(result.series.candles[0].trades, 2)

    def test_missing_source_time_never_falls_back_to_receipt_or_availability(self):
        row = trade()
        row["occurred_at_ns"] = None
        result = self.aggregate([row])
        self.assertIsNone(result.series)
        self.assertEqual(result.empty_reason, "MISSING_SOURCE_TIME")
        self.assertEqual(result.quality["status"], "UNKNOWN")

    def test_missing_visibility_or_identity_does_not_claim_complete(self):
        for field, reason in (("available_at_ns", "MISSING_VISIBILITY_TIME"), ("occurrence", "MISSING_ECONOMIC_IDENTITY")):
            row = trade()
            row.pop(field)
            result = self.aggregate([row])
            self.assertIsNone(result.series)
            self.assertEqual(result.empty_reason, reason)
            self.assertNotEqual(result.quality["status"], "COMPLETE")

    def test_trusted_native_ids_order_same_timestamp_numerically_not_by_receipt(self):
        result = self.aggregate([trade(10, price="110"), trade(2, price="102")])
        bar = result.series.candles[0]
        self.assertEqual((bar.open, bar.close), ("102", "110"))
        self.assertTrue(bar.order_confirmed)

    def test_same_timestamp_unknown_order_is_explicit(self):
        a, b = trade(1, price="101"), trade(2, price="102")
        a["occurrence"], b["occurrence"] = "unknown:a", "unknown:b"
        result = self.aggregate([b, a])
        self.assertFalse(result.series.candles[0].order_confirmed)
        self.assertIn("SAME_TIMESTAMP_ORDER_UNCONFIRMED", result.quality["issues"])
        self.assertNotEqual(result.quality["status"], "COMPLETE")

    def test_venue_name_alone_cannot_make_native_id_order_trusted(self):
        for field, value in (("provenance", "USER_PROVIDED"), ("schema_version", "unknown/1")):
            a, b = trade(1), trade(2)
            a[field] = b[field] = value
            if field == "schema_version":
                a["binding"][field] = b["binding"][field] = value
            self.assertFalse(self.aggregate([a, b]).series.candles[0].order_confirmed)

    def test_native_id_gaps_are_quality_not_invented_time_shading(self):
        result = self.aggregate([trade(1), trade(3, at=START + SECOND)])
        self.assertEqual(result.quality["status"], "GAP")
        self.assertIn("NATIVE_TRADE_ID_GAP", result.quality["issues"])
        self.assertEqual(result.series.gaps, ())

    def test_interleaved_source_sequence_jumps_are_not_trade_id_gaps(self):
        a, b = trade(1), trade(2, at=START + SECOND)
        a["source_sequence"], b["source_sequence"] = 1, 9000
        result = self.aggregate([a, b])
        self.assertEqual(result.quality["status"], "COMPLETE")

    def test_wrong_provenance_does_not_establish_id_continuity(self):
        a, b = trade(1), trade(100, at=START + SECOND)
        a["provenance"] = b["provenance"] = "USER_PROVIDED"
        self.assertNotIn("NATIVE_TRADE_ID_GAP", self.aggregate([a, b]).quality["issues"])

    def test_gap_unknown_and_source_quality_are_not_laundered_as_complete(self):
        for source in ("UNKNOWN", "PARTIAL", "GAP", {"status": "UNKNOWN"}, {}, {"extra": "unknown"}):
            row = trade()
            row["source_quality"] = source
            self.assertNotEqual(self.aggregate([row]).quality["status"], "COMPLETE")
        row = trade()
        row["continuity"] = "GAP"
        self.assertEqual(self.aggregate([row]).quality["status"], "GAP")

    def test_only_real_explicit_source_time_intervals_create_shading(self):
        bars = RecordedBars(1000, channel="INDIVIDUAL_TRADE", start_ns=START, end_ns=START + 3 * SECOND)
        bars.add(trade())
        bars.add(trade(2, at=START + 3 * SECOND))
        bars.observe_quality({"gaps": [{"clock": "available_at_ns", "start_ns": START, "end_ns": START + SECOND}]})
        self.assertEqual(bars.result().series.gaps, ())
        bars.observe_quality({"gaps": [{"clock": "occurred_at_ns", "start_ns": START + SECOND, "end_ns": START + 2 * SECOND}]})
        self.assertEqual(bars.result().series.gaps, (((START + SECOND) // 1_000_000, (START + 2 * SECOND) // 1_000_000),))

    def test_overlapping_source_time_gaps_count_elapsed_time_once_at_ms_resolution(self):
        minute = 60 * SECOND
        bars = RecordedBars(60_000, channel="INDIVIDUAL_TRADE")
        for index, offset in enumerate((0, 1, 60), 1):
            bars.add(trade(index, at=START + offset * minute))
        bars.observe_quality({"gaps": [
            {"clock": "occurred_at_ns", "start_ns": START + left, "end_ns": START + right}
            for left, right in ((0, 999), (minute, 30 * minute), (20 * minute, 61 * minute))
        ]})
        series = bars.result().series
        self.assertEqual(len(series.candles), 3)
        self.assertEqual(series.gaps, (((START + minute) // 1_000_000, (START + 60 * minute) // 1_000_000),))

    def test_no_empty_price_or_volume_buckets_and_both_edges_partial(self):
        result = self.aggregate([trade(), trade(2, at=START + 3 * 60 * SECOND)], step=60_000)
        self.assertEqual(len(result.series.candles), 2)
        self.assertEqual(result.series.gaps, ())
        self.assertTrue(all(bar.partial for bar in result.series.candles))

    def test_middle_bar_is_not_automatically_called_partial(self):
        rows = [trade(i + 1, at=START + i * 60 * SECOND) for i in range(3)]
        result = self.aggregate(rows)
        self.assertEqual([bar.partial for bar in result.series.candles], [True, False, True])

    def test_quantity_unavailable_is_not_zero(self):
        row = trade()
        row["payload"].pop("qty")
        result = self.aggregate([row])
        self.assertIsNone(result.series.candles[0].volume)
        self.assertIn("TRADE_QUANTITY_UNAVAILABLE", result.quality["issues"])

    def test_invalid_or_non_decimal_prices_and_quantities_refused(self):
        for field, values in (("price", [0, 100.1, "0", "-1", "NaN", "Infinity", "1e2"]),
                              ("qty", [0.1, "-1", "NaN", "Infinity", "1e2"])):
            for value in values:
                row = trade()
                row["payload"][field] = value
                with self.subTest(field=field, value=value), self.assertRaisesRegex(ValueError, "INVALID_MARKET_TRADE"):
                    self.aggregate([row])

    def test_bar_limit_refuses_not_truncates(self):
        rows = [trade(i + 1, at=START + i * SECOND) for i in range(3)]
        with self.assertRaisesRegex(ValueError, "BAR_LIMIT_EXCEEDED"):
            self.aggregate(rows, step=1000, max_bars=2)

    def test_unique_identity_limit_deduplicates_before_rejecting(self):
        row = trade()
        self.assertEqual(self.aggregate([row, deepcopy(row)], max_identities=1).counts["visible_trades"], 1)
        with self.assertRaisesRegex(ValueError, "IDENTITY_LIMIT_EXCEEDED"):
            self.aggregate([row, trade(2)], max_identities=1)
        for limit in (True, 0, 3001):
            with self.assertRaisesRegex(ValueError, "INVALID_MARKET_SERIES_LIMIT"):
                RecordedBars(1000, max_bars=limit)
        with self.assertRaisesRegex(ValueError, "INVALID_MARKET_SERIES_LIMIT"):
            RecordedBars(1000, max_identities=200001)

    def test_auto_uses_observed_source_range_not_capture_lifetime(self):
        self.assertEqual(auto_interval(START, START + 12 * SECOND), 1000)
        result = self.aggregate([trade(), trade(2, at=START + 12 * SECOND, available=START + 600 * SECOND)], step=None,
                                as_of_ns=START + 1000 * SECOND)
        self.assertEqual(result.interval_ms, 1000)
        self.assertEqual(len(result.series.candles), 2)

    def test_result_v1_has_source_window_quality_counts_and_empty_reason(self):
        result = self.aggregate([])
        self.assertEqual(result.schema, "myrmeon-market-series/1")
        self.assertEqual(result.source_ref["dataset_id"], "test")
        self.assertEqual(result.source_ref["channel"], "INDIVIDUAL_TRADE")
        self.assertIn("as_of_ns", result.window)
        self.assertEqual(result.empty_reason, "NO_TRADE_CHANNEL")


if __name__ == "__main__":
    unittest.main()
