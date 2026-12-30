"""Bounded, point-in-time market-trade aggregation. No UI, network or file I/O.

A request selects ONE trade channel. Aggregate TRADE and INDIVIDUAL_TRADE can
cover the same economic activity and are deliberately never added together.
"""
from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal, localcontext
import re

INTERVALS = {"1m": 60_000, "5m": 300_000, "15m": 900_000, "1h": 3_600_000,
             "4h": 14_400_000, "1d": 86_400_000}
CHART_INTERVALS = {"1s": 1000, "5s": 5000, "15s": 15_000, **INTERVALS}
TRADE_CHANNELS = ("INDIVIDUAL_TRADE", "TRADE")
MAX_BARS = 3000
MAX_IDENTITIES = 200_000
_DECIMAL = re.compile(r"[0-9]{1,24}(?:\.[0-9]{1,20})?\Z")


@dataclass(frozen=True)
class Candle:
    opened_ms: int
    close_ms: int
    open: str
    high: str
    low: str
    close: str
    trades: int
    volume: str | None = None
    partial: bool = False
    order_confirmed: bool = True


@dataclass(frozen=True)
class CandleSeries:
    source: str
    as_of_ms: int
    interval_ms: int
    candles: tuple[Candle, ...]
    gaps: tuple[tuple[int, int], ...]


@dataclass(frozen=True)
class MarketSeriesResult:
    """Internal v1 projection, not a new public MCP/native/raw schema."""
    source_ref: dict
    window: dict
    interval_ms: int
    series: CandleSeries | None
    quality: dict
    counts: dict
    empty_reason: str | None = None
    schema: str = "myrmeon-market-series/1"


def auto_interval(start_ns, end_ns):
    """Use observed SOURCE time, never wall-clock capture duration."""
    width = max(1000, max(0, end_ns - start_ns) // 1_000_000 // 72)
    return next((step for step in CHART_INTERVALS.values() if step >= width), 86_400_000)


def _source_gaps_ms(intervals, start, end):
    """Clip and union reported source interruptions on the chart's ms clock.

    Multiple observations can cover the same time. Empty trade buckets by
    themselves carry no evidence of a source interruption.
    """
    if start is None or end is None:
        return ()
    spans = []
    for a, b in sorted(intervals):
        left, right = max(a, start) // 1_000_000, min(b, end) // 1_000_000
        if left >= right:
            continue
        if spans and left <= spans[-1][1]:
            spans[-1] = (spans[-1][0], max(right, spans[-1][1]))
        else:
            spans.append((left, right))
    return tuple(spans)


def _decimal(value, name, *, positive=False):
    if not isinstance(value, str) or not _DECIMAL.fullmatch(value):
        raise ValueError("INVALID_MARKET_TRADE_" + name)
    result = Decimal(value)
    if positive and result <= 0:
        raise ValueError("INVALID_MARKET_TRADE_" + name)
    return result


def _order(row):
    """Only native per-market trade identifiers establish a tie ordering.

    Delivery sequence and connection generation do NOT order economic trades.
    Unknown IDs receive a deterministic presentation order, explicitly unconfirmed.
    """
    occurrence = row.get("occurrence", "")
    binding = row.get("binding") or {}
    schema, provenance = row.get("schema_version"), row.get("provenance")
    native = (binding.get("venue"), binding.get("product"), schema, provenance) in (
        ("binance-spot", "SPOT", "binance-spot-wire/1", "binance-spot:wire/1"),
        ("binance-usdm", "PERP", "binance-usdm-perp-wire/1", "binance-usdm-perp:wire/1"),
    ) and binding.get("schema_version", schema) == schema
    controlled = (binding.get("venue") == "sim" and provenance == "CONTROLLED_SYNTHETIC"
                  and schema == "workbench-synthetic-trades/2" and binding.get("schema_version", schema) == schema)
    pattern = r"individual-trade:([0-9]+)" if row.get("channel") == "INDIVIDUAL_TRADE" else r"(?:trade|agg-trade|aggregate-trade):([0-9]+)"
    matched = re.fullmatch(pattern, occurrence)
    if (native or controlled) and matched:
        return (0, int(matched[1]), ""), True
    return (1, 0, occurrence), False


class RecordedBars:
    """Bounded economic-identity accumulator; finish only after caller verification.

    Same (venue, product, instrument, channel, occurrence) retransmitted in a new
    generation counts once. Changed source time or economic payload is an error,
    even when the conflicting delivery is outside the selected PIT window.
    """
    def __init__(self, interval_ms=None, *, channel="TRADE", binding=None,
                 start_ns=None, end_ns=None, as_of_ns=None,
                 max_bars=MAX_BARS, max_identities=MAX_IDENTITIES):
        if channel not in TRADE_CHANNELS:
            raise ValueError("MARKET_TRADE_CHANNEL_REQUIRED")
        if interval_ms is not None and (type(interval_ms) is not int or interval_ms <= 0):
            raise ValueError("INVALID_CANDLE_INTERVAL")
        if (type(max_bars) is not int or type(max_identities) is not int
                or not 1 <= max_bars <= MAX_BARS or not 1 <= max_identities <= MAX_IDENTITIES):
            raise ValueError("INVALID_MARKET_SERIES_LIMIT")
        if any(value is not None and (type(value) is not int or value < 0)
               for value in (start_ns, end_ns, as_of_ns)) or (start_ns is not None and end_ns is not None and start_ns > end_ns):
            raise ValueError("INVALID_MARKET_SERIES_WINDOW")
        self.interval_ms, self.channel = interval_ms, channel
        self.binding = dict(binding or {})
        self.start_ns, self.end_ns, self.as_of_ns = start_ns, end_ns, as_of_ns
        self.max_bars, self.max_identities = max_bars, max_identities
        self._seen, self._trades = {}, {}
        self._native_ids = {}
        self._market, self._observed_binding = None, {}
        self._statuses, self._issues, self._gaps = set(), set(), set()
        self._quality_counts = {}
        self.counts = dict(input_rows=0, channel_rows=0, unique_identities=0, duplicates=0,
                           visible_trades=0, no_source_time=0, missing_identity=0,
                           missing_availability=0, not_visible=0, outside_window=0, other_channel=0)

    def issue(self, code, status="UNKNOWN"):
        self._issues.add(str(code))
        self._statuses.add(status if status in ("COMPLETE", "PARTIAL", "GAP", "UNKNOWN") else "UNKNOWN")

    def observe_quality(self, quality):
        """Merge source/page/feed evidence without laundering UNKNOWN into COMPLETE.

        Only intervals explicitly expressed on the occurred_at_ns clock become
        shading. Missing buckets, reconnect counts and availability gaps alone do not.
        """
        if isinstance(quality, str):
            status = quality if quality in ("COMPLETE", "PARTIAL", "GAP") else "UNKNOWN"
            self._statuses.add(status)
            if status != "COMPLETE":
                self._issues.add("SOURCE_" + quality[:80])
            return
        if not isinstance(quality, dict):
            self.issue("SOURCE_QUALITY_UNAVAILABLE")
            return
        status = quality.get("status", quality.get("integrity"))
        if status is not None:
            self.observe_quality(status)
        for key in ("issue_codes", "warning_codes"):
            for code in quality.get(key, ()) if isinstance(quality.get(key, ()), (list, tuple)) else ():
                self.issue(str(code)[:120])
        for key in ("warnings", "issues"):
            for item in quality.get(key, ()) if isinstance(quality.get(key, ()), (list, tuple)) else ():
                code = item.get("code") if isinstance(item, dict) else item
                if code:
                    self.issue(str(code)[:120], "GAP" if str(code) in ("SOURCE_GAP", "FEED_ERROR", "NATIVE_TRADE_ID_GAP") else "UNKNOWN")
        for key in ("source_gaps", "reconnects", "feed_errors", "quality_partial", "quality_gap",
                    "native_trade_id_gaps_total", "native_trade_continuity_unconfirmed", "unknown_field_rows"):
            value = quality.get(key)
            if type(value) is int and value > 0:
                self._quality_counts[key] = max(value, self._quality_counts.get(key, 0))
                self.issue(key.upper(), "GAP" if key in ("source_gaps", "quality_gap", "native_trade_id_gaps_total", "feed_errors") else "UNKNOWN")
        for gap in quality.get("gaps", ()) if isinstance(quality.get("gaps", ()), (list, tuple)) else ():
            if not isinstance(gap, dict):
                continue
            a, b = gap.get("start_ns"), gap.get("end_ns")
            if gap.get("clock") == "occurred_at_ns" and type(a) is int and type(b) is int and 0 <= a < b:
                self._gaps.add((a, b))
                self.issue("SOURCE_TIME_GAP", "GAP")

    def add(self, row):
        self.counts["input_rows"] += 1
        if not isinstance(row, dict):
            raise ValueError("INVALID_MARKET_EVENT")
        if row.get("channel") != self.channel:
            self.counts["other_channel"] += 1
            return
        self.counts["channel_rows"] += 1
        binding = row.get("binding") or self.binding
        if not isinstance(binding, dict):
            raise ValueError("INVALID_MARKET_BINDING")
        if any(key in self.binding and binding.get(key) != self.binding[key]
               for key in ("venue", "product", "instrument", "channel", "alias", "schema_version", "authorized_scope")):
            raise ValueError("MARKET_SERIES_BINDING_MISMATCH")
        self.observe_quality(row.get("continuity", "UNKNOWN"))
        if "source_quality" in row:
            self.observe_quality(row["source_quality"])
            if isinstance(row["source_quality"], dict) and not any(key in row["source_quality"] for key in ("status", "integrity")):
                self.issue("SOURCE_QUALITY_UNAVAILABLE")
        occurrence = row.get("occurrence")
        if not isinstance(occurrence, str) or not occurrence or not all(
                isinstance(binding.get(key), str) and binding[key] for key in ("venue", "product", "instrument")):
            self.counts["missing_identity"] += 1
            self.issue("MISSING_ECONOMIC_IDENTITY")
            return
        market = tuple(binding[key] for key in ("venue", "product", "instrument"))
        if self._market is not None and self._market != market:
            raise ValueError("MARKET_SERIES_BINDING_MISMATCH")
        self._market, self._observed_binding = market, dict(binding)
        identity = market + (self.channel, occurrence)
        payload = row.get("payload")
        if not isinstance(payload, dict):
            raise ValueError("INVALID_MARKET_TRADE_PAYLOAD")
        if payload.get("kind") not in (("INDIVIDUAL_TRADE",) if self.channel == "INDIVIDUAL_TRADE" else ("TRADE", "AGG_TRADE")):
            raise ValueError("MARKET_TRADE_PAYLOAD_CHANNEL_MISMATCH")
        price = _decimal(payload.get("price"), "PRICE", positive=True)
        qty = _decimal(payload["qty"], "QTY") if payload.get("qty") is not None else None
        economic = {**payload, "price": price, "qty": qty}
        # Decimal equality ignores harmless textual trailing zero differences.
        signature = (row.get("occurred_at_ns"), economic)
        if identity in self._seen:
            if self._seen[identity] != signature:
                raise ValueError("MARKET_TRADE_IDENTITY_CONFLICT")
            self.counts["duplicates"] += 1
        else:
            if len(self._seen) >= self.max_identities:
                raise ValueError("MARKET_SERIES_IDENTITY_LIMIT_EXCEEDED")
            self._seen[identity] = signature
            self.counts["unique_identities"] += 1
        occurred, available = row.get("occurred_at_ns"), row.get("available_at_ns")
        if type(occurred) is not int or occurred < 0:
            self.counts["no_source_time"] += 1
            self.issue("MISSING_SOURCE_TIME")
            return  # receipt/available clocks are NOT substitutes for source time
        if type(available) is not int or available < 0:
            self.counts["missing_availability"] += 1
            self.issue("MISSING_VISIBILITY_TIME")
            return
        if available < occurred:
            raise ValueError("MARKET_VISIBILITY_PRECEDES_SOURCE_TIME")
        order, trusted = _order({**row, "binding": binding})
        if trusted and self.channel == "INDIVIDUAL_TRADE" and binding.get("venue") == "binance-spot":
            # Keep bounded FULL-flow evidence, before source-time filtering. A
            # late/out-of-order source timestamp is not a missing native ID.
            prior = self._native_ids.get(identity)
            self._native_ids[identity] = (order[1], min(available, prior[1]) if prior else available)
        if (self.start_ns is not None and occurred < self.start_ns) or (self.end_ns is not None and occurred > self.end_ns):
            self.counts["outside_window"] += 1
            return
        if identity not in self._trades or available < self._trades[identity][5]:
            self._trades[identity] = (occurred, order, trusted, price, qty, available)
            if qty is None:
                self.issue("TRADE_QUANTITY_UNAVAILABLE", "PARTIAL")

    def result(self, source_ref=None, as_of_ns=None):
        ref = dict(source_ref or {})
        ref.setdefault("channel", self.channel)
        ref.setdefault("binding", dict(self.binding or self._observed_binding))
        bounds = [value for value in (self.as_of_ns, as_of_ns) if value is not None]
        if any(type(value) is not int or value < 0 for value in bounds):
            raise ValueError("INVALID_MARKET_SERIES_WINDOW")
        # A finish-time as-of can tighten, never widen, a constructor PIT bound.
        asof = min(bounds) if bounds else max((row[5] for row in self._trades.values()), default=self.end_ns)
        values = sorted((value for value in self._trades.values() if asof is not None and value[5] <= asof),
                        key=lambda value: (value[0], value[1]))
        counts = {**self.counts, "visible_trades": len(values),
                  "not_visible": sum(value[5] > asof for value in self._trades.values()) if asof is not None else 0}
        first, last = (values[0][0], values[-1][0]) if values else (None, None)
        start = self.start_ns if self.start_ns is not None else first
        end = self.end_ns if self.end_ns is not None else last
        step = self.interval_ms or auto_interval(first or 0, last or 0)
        bins = {}
        with localcontext() as context:
            context.prec = 100
            for occurred, order, trusted, price, qty, available in values:
                bucket = occurred // (step * 1_000_000) * step
                if bucket not in bins:
                    if len(bins) >= self.max_bars:
                        raise ValueError("MARKET_SERIES_BAR_LIMIT_EXCEEDED")
                    bins[bucket] = [price, price, price, price, 0, Decimal(0), {}, True]
                bar = bins[bucket]
                bar[1], bar[2], bar[3] = max(bar[1], price), min(bar[2], price), price
                bar[4] += 1
                bar[5] = bar[5] + qty if bar[5] is not None and qty is not None else None
                count, prior_trusted = bar[6].get(occurred, (0, True))
                if count and not (prior_trusted and trusted):
                    bar[7] = False
                bar[6][occurred] = (count + 1, prior_trusted and trusted)
        candles = []
        keys = sorted(bins)
        for bucket in keys:
            op, hi, lo, cl, count, volume, _, ordered = bins[bucket]
            partial = bucket in (keys[0], keys[-1])  # observation edges never prove a complete bucket
            candles.append(Candle(bucket, bucket + step - 1, *(format(v, "f") for v in (op, hi, lo, cl)), count,
                                  format(volume, "f") if volume is not None else None, partial, ordered))
        issues = set(self._issues)
        if any(not bar.order_confirmed for bar in candles):
            issues.add("SAME_TIMESTAMP_ORDER_UNCONFIRMED")
        statuses = set(self._statuses)
        if any(not bar.order_confirmed for bar in candles):
            statuses.add("UNKNOWN")
        # Raw source_sequence interleaves book/quote/trade channels. Only the
        # qualified spot INDIVIDUAL_TRADE ID stream is continuity evidence.
        selected_ids = [self._native_ids[identity][0] for identity, value in self._trades.items()
                        if identity in self._native_ids and asof is not None and value[5] <= asof]
        id_bounds = (min(selected_ids), max(selected_ids)) if selected_ids else None
        native_ids = sorted({identity for identity, available in self._native_ids.values()
                             if id_bounds and asof is not None and available <= asof
                             and id_bounds[0] <= identity <= id_bounds[1]})
        native_id_gaps = sum(current - previous > 1 for previous, current in zip(native_ids, native_ids[1:]))
        if native_id_gaps:
            statuses.add("GAP")
            issues.add("NATIVE_TRADE_ID_GAP")
        status = "GAP" if "GAP" in statuses else "UNKNOWN" if not statuses or "UNKNOWN" in statuses else "PARTIAL" if "PARTIAL" in statuses else "COMPLETE"
        gaps = _source_gaps_ms(self._gaps, start, end)
        series = CandleSeries(str(ref.get("dataset_id") or ref.get("capture_id") or ref.get("id") or "market"),
                              (asof or 0) // 1_000_000, step, tuple(candles), gaps) if candles else None
        reason = None
        if not series:
            reason = ("MISSING_SOURCE_TIME" if self.counts["no_source_time"] else
                      "MISSING_ECONOMIC_IDENTITY" if self.counts["missing_identity"] else
                      "MISSING_VISIBILITY_TIME" if self.counts["missing_availability"] else
                      "NO_VISIBLE_TRADES" if counts["not_visible"] else
                      "NO_TRADES_IN_WINDOW" if self.counts["channel_rows"] else "NO_TRADE_CHANNEL")
        quality = {"status": status, "source_statuses": sorted(statuses), "issues": sorted(issues),
                   "evidence_counts": {**self._quality_counts, "native_trade_id_gap_intervals": native_id_gaps}, "clock": "occurred_at_ns",
                   "visibility_clock": "available_at_ns", "edge_bars_partial": bool(candles),
                   "order_confirmed": all(bar.order_confirmed for bar in candles)}
        return MarketSeriesResult(ref, {"start_ns": start, "end_ns": end, "as_of_ns": asof,
                                        "observed_start_ns": first, "observed_end_ns": last}, step,
                                  series, quality, counts, reason)

    def series(self, source, as_of_ns):
        """Compatibility projection for existing CandleSeries renderers."""
        return self.result({"id": source}, as_of_ns).series
