"""Read-only native Reader capture catalog and hash-pinned Raw history.

No strategy, service polling, synthetic counters or dataset registration. The caller
refreshes the catalog. Native session manifests are authoritative; stale observations
are not proof of process termination. Archive integrity is distinct from source quality.
"""
from __future__ import annotations

from dataclasses import dataclass
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import time
from typing import Any

import raw_archive
from capture_roots import configured_roots, _linked
from candles import RecordedBars, TRADE_CHANNELS, MAX_BARS, MAX_IDENTITIES

SCHEMA = "myrmeon-market-capture/1"
ID = re.compile(r"[a-zA-Z0-9_-]{1,96}\Z")
MAX_MANIFEST = 2_000_000
STALE_NS = 15_000_000_000
RECENT_COMPRESSED_LIMIT = 8 * 1024 * 1024
RECENT_DECODED_LIMIT = 32 * 1024 * 1024


class CaptureError(ValueError):
    pass


def _object(value: Any) -> dict:
    return value if isinstance(value, dict) else {}


def _count(value: Any) -> int | None:
    return value if type(value) is int and value >= 0 else None


def _load(path: Path) -> dict:
    with path.open("rb") as stream:
        text = stream.read(MAX_MANIFEST + 1)
    if len(text) > MAX_MANIFEST:
        raise CaptureError("采集清单超过读取上限。")
    value = json.loads(text.decode("utf-8-sig"))
    if not isinstance(value, dict):
        raise CaptureError("采集清单格式无效。")
    return value


def read_recent(capture: Capture, *, start_ns: int, end_ns: int, channel: str | None,
                after_raw_seq: int, limit: int, max_bytes: int) -> dict:
    """Decode only complete indexed Zstandard frames published by the Raw monitor."""
    boundary = capture.data.get("recent_raw")
    if not isinstance(boundary, dict) or not isinstance(boundary.get("session"), str):
        raise CaptureError("This Reader has no live Raw window; use an updated Reader or a finalized archive.")
    written = boundary.get("written_bytes")
    observed = boundary.get("observed_at_ns")
    points = boundary.get("offsets")
    if (type(written) is not int or written < 0 or type(observed) is not int
            or not isinstance(points, list) or len(points) > 128):
        raise CaptureError("Invalid live Raw boundary.")
    previous_at, previous_offset = 0, 0
    older_offset = None
    bytes_floor = max(0, written - max_bytes)
    first_admissible = None
    for point in points:
        if not isinstance(point, list) or len(point) != 2 or any(type(value) is not int for value in point):
            raise CaptureError("Invalid live Raw index.")
        at, offset = point
        if not previous_at < at <= observed or not previous_offset <= offset <= written:
            raise CaptureError("Out-of-order live Raw index.")
        previous_at, previous_offset = at, offset
        if at < start_ns:
            older_offset = offset
        if first_admissible is None and offset >= bytes_floor:
            first_admissible = offset
    start = older_offset if older_offset is not None else 0
    reasons = []
    capture_start = capture.data.get("started_at_ns")
    if type(capture_start) is int and start_ns < capture_start:
        reasons.append("REQUEST_PRECEDES_CAPTURE")
    if start < bytes_floor:
        reasons.append("COMPRESSED_BYTE_LIMIT")
        if older_offset is None and points and points[0][1] > 0:
            reasons.append("EARLIER_WINDOW_NOT_INDEXED")
        start = first_admissible if first_admissible is not None else written

    rows, gaps, feed_notices = [], [], []
    records, decoded = 0, 0
    latest, earliest, selected_latest, selected_earliest = None, None, None, None
    previous_raw = first_raw = None
    session = boundary["session"]
    try:
        import zstandard
    except ImportError as error:
        raise CaptureError("Reading compressed Raw capture requires zstandard.") from error
    try:
        if written > start:
            with capture.archive_path().open("rb") as source:
                source.seek(start)
                compressed = source.read(written - start)
            if len(compressed) != written - start:
                raise CaptureError("The live Raw file is shorter than its published boundary.")
            with zstandard.ZstdDecompressor().stream_reader(io.BytesIO(compressed)) as raw:
                with io.BufferedReader(raw) as stream:
                    for line in iter(lambda: stream.readline(4 * 1024 * 1024 + 1), b""):
                        decoded += len(line)
                        if decoded > RECENT_DECODED_LIMIT:
                            reasons.append("DECODED_BYTE_LIMIT")
                            break
                        if len(line) > 4 * 1024 * 1024 or not line.endswith(b"\n"):
                            raise CaptureError("The live Raw range contains an incomplete or oversized record.")
                        row = json.loads(line)
                        seq = row.get("raw_seq") if isinstance(row, dict) else None
                        if (type(seq) is not int or seq < 1 or row.get("raw_session") != session
                                or (previous_raw is not None and seq <= previous_raw)):
                            raise CaptureError("Live Raw session or sequence mismatch.")
                        if previous_raw is not None and seq > previous_raw + 1 and len(gaps) < 20:
                            gaps.append({"first_raw_seq": previous_raw + 1, "last_raw_seq": seq - 1})
                        first_raw = seq if first_raw is None else first_raw
                        previous_raw = seq
                        records += 1
                        schema = row.get("schema")
                        if schema in ("myrmeon-raw-feed-error/1", "myrmeon-raw-feed-reconnect/1") and len(feed_notices) < 20:
                            feed_notices.append({"raw_seq": seq, "kind": schema})
                        if schema != "myrmeon-raw-market-event/1":
                            continue
                        event = _object(row.get("event"))
                        binding = _object(event.get("binding"))
                        if any(binding.get(key) != capture.data.get(key) for key in ("venue", "instrument")):
                            raise CaptureError("Live Raw market identity mismatch.")
                        at = event.get("available_at_ns")
                        if type(at) is not int:
                            raise CaptureError("Missing event availability time in live Raw input.")
                        earliest = at if earliest is None else min(earliest, at)
                        latest = at if latest is None else max(latest, at)
                        if not start_ns <= at <= end_ns or (channel is not None and channel != event.get("channel")):
                            continue
                        selected_earliest = at if selected_earliest is None else min(selected_earliest, at)
                        selected_latest = at if selected_latest is None else max(selected_latest, at)
                        if seq > after_raw_seq and len(rows) <= limit:
                            rows.append({**event, "raw_seq": seq})
    except CaptureError:
        raise
    except (OSError, ValueError, zstandard.ZstdError) as error:
        raise CaptureError(f"Unable to read the live Raw range: {error}") from error

    next_raw = None
    if len(rows) > limit:
        rows.pop()
        next_raw = rows[-1]["raw_seq"]
        reasons.append("ROW_LIMIT")
    now = time.time_ns()
    return {"capture_id": capture.id, "raw_session": session, "instrument": capture.data.get("instrument"),
        "venue": capture.data.get("venue"), "channel": channel, "verified": False,
        "integrity": "LIVE_WRITTEN_FRAMES", "time_basis": "available_at_ns",
        "window": {"start_ns": start_ns, "end_ns": end_ns},
        "scanned_available_at_ns": [earliest, latest], "matching_available_at_ns": [selected_earliest, selected_latest],
        "indexed_at_ns": observed, "index_age_ns": max(0, now - observed),
        "requested_end_after_index": end_ns > observed,
        "latest_scanned_age_ns": max(0, now - latest) if latest is not None else None,
        "capture_status": capture.status(now), "source_gaps": capture.data.get("source_gaps"),
        "reconnects": capture.data.get("reconnects"), "raw_sequence_gaps": gaps, "feed_notices": feed_notices,
        "first_raw_seq": first_raw, "last_raw_seq": previous_raw, "scanned_records": records,
        "compressed_bytes": written - start, "truncation": reasons, "next_after_raw_seq": next_raw,
        "rows": rows}


@dataclass(frozen=True)
class Capture:
    path: Path
    data: dict

    @property
    def id(self) -> str:
        return self.data["capture_id"]

    @property
    def key(self) -> str:
        return sha256(str(self.path.resolve()).encode()).hexdigest()[:24]

    @property
    def channels(self) -> dict:
        return _object(self.data.get("channels"))

    @property
    def individual_trades(self) -> int | None:
        return _count(self.channels.get("INDIVIDUAL_TRADE", 0))

    @property
    def aggregate_trades(self) -> int | None:
        return _count(self.channels.get("TRADE", 0))

    @property
    def book_records(self) -> int | None:
        counts = [_count(self.channels.get(key, 0)) for key in ("BOOK_SNAPSHOT", "BOOK_DELTA")]
        return sum(counts) if all(v is not None for v in counts) else None

    def status(self, now_ns=None) -> str:
        phase = self.data.get("phase")
        if phase in {"ENDED", "FAILED"}:
            return phase
        latest = self.data.get("last_received_at_ns", self.data.get("started_at_ns"))
        now = time.time_ns() if now_ns is None else now_ns
        if type(latest) is not int or now < latest:
            return "UNKNOWN"
        if now - latest > STALE_NS:
            return "STALE"  # no received market progress; never infer clean termination
        return phase if phase in {"STARTING", "COLLECTING", "INTERRUPTED", "FINALIZING"} else "UNKNOWN"

    def archive_path(self) -> Path:
        name = self.data.get("archive_file")
        if name != f"raw-market-{self.id}.jsonl.zst":
            raise CaptureError("归档名称与本次采集身份不匹配。")
        path = self.path.parent / name
        if path.resolve().parent != self.path.parent.resolve():
            raise CaptureError("归档路径越出采集目录。")
        return path

    @property
    def verified(self) -> bool:
        """Native verified terminal receipt, not file-existence or enqueue-count inference."""
        archive = _object(self.data.get("archive"))
        readback = _object(archive.get("readback"))
        digest = archive.get("content_sha256")
        count = _count(archive.get("enqueued"))
        return (
            self.data.get("phase") == "ENDED" and type(self.data.get("ended_at_ns")) is int
            and self.data.get("error") is None
            and archive.get("schema") == "myrmeon-raw-archive-report/1"
            and archive.get("complete") is True and archive.get("integrity") == "COMPLETE"
            and isinstance(archive.get("session"), str) and bool(archive["session"])
            and isinstance(digest, str) and re.fullmatch(r"[0-9a-f]{64}", digest) is not None
            and readback.get("schema") == "myrmeon-raw-readback/1"
            and readback.get("content_sha256") == digest and readback.get("read_error") is None
            and archive.get("close_error") is None and count is not None
            and archive.get("written") == count and readback.get("unique_records") == count
            and readback.get("records") == count
            and all(archive.get(k) == 0 for k in ("failed", "residual"))
            and all(readback.get(k) == 0 for k in ("duplicates", "malformed", "out_of_order", "other_session_records"))
            and readback.get("missing_newline_tail") is False and readback.get("gap_ranges") == []
        )


def discover(roots=None, *, max_directories=256, max_files=5000, max_depth=5) -> tuple[list[Capture], list[str]]:
    """Bounded traversal under operator roots only, no symlink traversal or drive scan."""
    roots = configured_roots() if roots is None else list(roots)
    captures, warnings, seen = [], [], set()
    directories = files = 0
    pending = [(Path(root), 0) for root in roots]
    while pending:
        root, depth = pending.pop()
        if directories >= max_directories or files >= max_files:
            warnings.append("采集目录扫描达到上限；请缩小 MYRMEON_UI_CAPTURE_ROOTS 或 storage.json 中 raw 目录的范围。")
            break
        resolved = root.resolve()
        if resolved in seen or _linked(root):
            continue
        seen.add(resolved)
        directories += 1
        if not root.exists():
            continue
        try:
            with os.scandir(root) as entries:
                for entry in entries:
                    files += 1
                    if files > max_files:
                        break
                    if entry.is_dir(follow_symlinks=False) and depth < max_depth:
                        pending.append((Path(entry.path), depth + 1))
                    elif entry.is_file(follow_symlinks=False) and entry.name.startswith("capture-") and entry.name.endswith(".json"):
                        path = Path(entry.path)
                        try:
                            data = _load(path)
                            if entry.name == "capture-result.json" and isinstance(data.get("captures"), list):
                                continue  # Research index, not a Reader session.
                            identity = data.get("capture_id")
                            if data.get("schema") != SCHEMA or not isinstance(identity, str) or not ID.fullmatch(identity) or path.name != f"capture-{identity}.json":
                                raise CaptureError("不支持的采集清单身份或版本。")
                            capture = Capture(path, data)
                            capture.archive_path()
                            captures.append(capture)
                        except (OSError, UnicodeError, ValueError) as error:
                            warnings.append(f"无法读取采集清单 {entry.name}：{error}")
        except OSError as error:
            warnings.append(f"采集目录不可读：{error}")
    captures.sort(key=lambda c: _count(c.data.get("started_at_ns")) or 0, reverse=True)
    return captures, warnings


def history_cache_key(capture: Capture, *, channel=None, chart_channel=None, window=None,
                      step=None, as_of_ns=None, binding=None, limit=200):
    """Exact archive + request identity. Never share capture A's chart with B."""
    path = capture.archive_path().resolve()
    stat = path.stat()
    archive = capture.data.get("archive", {})
    return (str(capture.path.resolve()), str(path), capture.id, archive.get("session"),
            archive.get("content_sha256"), archive.get("bytes_written"), stat.st_size, stat.st_mtime_ns,
            sha256(json.dumps(archive, sort_keys=True).encode()).hexdigest(),
            json.dumps(binding or {}, sort_keys=True), channel, chart_channel,
            json.dumps(window or {}, sort_keys=True), step, as_of_ns, limit,
            # A manifest quality correction must invalidate the observation, too.
            json.dumps({key: capture.data.get(key) for key in ("source_gaps", "reconnects", "error", "phase", "ended_at_ns", "channels")}, sort_keys=True))


def read_history(capture: Capture, *, limit=200, channel=None, max_bytes=512 * 1024 * 1024,
                 chart_channel=None, window=None, step=None, as_of_ns=None, binding=None,
                 max_bars=MAX_BARS, max_identities=MAX_IDENTITIES, include_series=True,
                 preview_window=None) -> dict:
    """Verify ALL decompressed bytes, preview bounded records and aggregate the full flow.

    `channel` filters only the preview. `chart_channel` explicitly selects one trade
    feed (default INDIVIDUAL_TRADE when present, otherwise TRADE, never both).
    `window` is an inclusive occurred_at_ns window; `as_of_ns` bounds visibility.
    Auto interval uses the selected source-time observations, not wall time.
    Chart errors do not discard verified record/quality views. Archive errors return
    nothing: no prefix can be mislabeled as an independently verified archive.
    """
    if not capture.verified:
        raise CaptureError("该次采集尚未结束或没有真实归档回读校验证据。")
    if type(limit) is not int or not 1 <= limit <= 1000:
        raise CaptureError("历史预览条数必须介于 1 和 1000。")
    if type(max_bytes) is not int or not 1 <= max_bytes <= 512 * 1024 * 1024:
        raise CaptureError("归档读取上限必须介于 1 字节和 512 MiB。")
    window = dict(window or {})
    if set(window) - {"start_ns", "end_ns"}:
        raise CaptureError("历史窗口只接受源时间 start_ns / end_ns。")
    preview_window = dict(preview_window or {})
    selected = chart_channel or next((kind for kind in TRADE_CHANNELS if _count(capture.channels.get(kind, 0))), None)
    if selected is not None and selected not in TRADE_CHANNELS:
        raise CaptureError("K 线必须显式选择 INDIVIDUAL_TRADE 或 TRADE，不能混合频道。")
    try:
        import zstandard
    except ImportError as error:
        raise CaptureError("查看压缩历史需要已安装的 zstandard 依赖。") from error
    archive = capture.data["archive"]
    visibility = as_of_ns if as_of_ns is not None else capture.data.get("ended_at_ns")
    market = {key: capture.data[key] for key in ("venue", "product", "instrument") if key in capture.data}
    if binding is not None:
        if not isinstance(binding, dict) or any(binding.get(key) != value for key, value in market.items()):
            raise CaptureError("选定源绑定与本次采集不匹配。")
        market = dict(binding)
    bars, chart_error = None, None
    if include_series and selected:
        try:
            bars = RecordedBars(step, channel=selected, binding={**market, "channel": selected},
                start_ns=window.get("start_ns"), end_ns=window.get("end_ns"), as_of_ns=visibility,
                max_bars=max_bars, max_identities=max_identities)
            bars.observe_quality({key: capture.data.get(key) for key in ("source_gaps", "reconnects")})
        except (ValueError, TypeError) as error:
            chart_error = str(error)
    rows, channels, bindings = [], {}, {}
    quality = {"source_gaps": capture.data.get("source_gaps"), "reconnects": capture.data.get("reconnects"),
               "feed_errors": 0, "feed_reconnect_records": 0, "unknown_raw_records": 0,
               "continuity": {}, "archive_integrity": "COMPLETE"}
    digest, records, total = sha256(), 0, 0
    product = capture.data.get("product")
    path = capture.archive_path()
    try:
        quality["missing_archive_evidence"] = raw_archive.missing_evidence(archive)
        for line in raw_archive.lines(path, archive):
            total += len(line)
            if total > max_bytes or len(line) > 4 * 1024 * 1024:
                raise CaptureError("归档超过安全读取上限（512 MiB / 每行 4 MiB）；未宣称本次页面校验成功。")
            if not line.endswith(b"\n"):
                raise CaptureError("归档最后一条缺少换行，拒绝展示为完整历史。")
            digest.update(line)
            row = json.loads(line)
            if not isinstance(row, dict):
                raise CaptureError("归档记录不是合法对象。")
            records += 1
            if row.get("raw_session") != archive["session"] or type(row.get("raw_seq")) is not int or row["raw_seq"] != records:
                raise CaptureError("归档会话或原始序号与本次采集不匹配。")
            schema = row.get("schema")
            event = _object(row.get("event"))
            preview = None
            if schema == "myrmeon-raw-market-event/1":
                source_binding = _object(event.get("binding"))
                if any(source_binding.get(key) != capture.data.get(key) for key in ("venue", "instrument")):
                    raise CaptureError("归档行情来源与采集身份不匹配。")
                row_product = source_binding.get("product")
                if product is None:
                    product = row_product
                elif row_product != product:
                    raise CaptureError("归档行情产品与采集身份不匹配。")
                kind = event.get("channel", "UNKNOWN")
                if not isinstance(kind, str):
                    raise CaptureError("归档频道身份无效。")
                if "channel" in source_binding and source_binding["channel"] != kind:
                    raise CaptureError("归档频道与源绑定不匹配。")
                channels[kind] = channels.get(kind, 0) + 1
                bindings[json.dumps(source_binding, sort_keys=True)] = source_binding
                continuity = event.get("continuity", "UNKNOWN")
                status = continuity if isinstance(continuity, str) else "UNKNOWN"
                quality["continuity"][status] = quality["continuity"].get(status, 0) + 1
                if bars:
                    # All feed channels retain quality evidence; never look only
                    # at the trade rows when a book/gap event reports interruption.
                    bars.observe_quality(continuity)
                    if "source_quality" in event:
                        bars.observe_quality(event["source_quality"])
                    if not chart_error:
                        try:
                            bars.add(event)
                        except (ValueError, TypeError, KeyError) as error:
                            chart_error = str(error)
                preview = {"raw_seq": row["raw_seq"], **event}
            elif schema == "myrmeon-raw-market-row/1":
                preview = {"raw_seq": row["raw_seq"], "channel": "CUT", "cut": row.get("cut")}
            elif schema in ("myrmeon-raw-feed-error/1", "myrmeon-raw-feed-reconnect/1"):
                error_record = schema == "myrmeon-raw-feed-error/1"
                quality["feed_errors" if error_record else "feed_reconnect_records"] += 1
                if bars:
                    bars.issue("RAW_FEED_ERROR" if error_record else "RAW_FEED_RECONNECT", "GAP" if error_record else "UNKNOWN")
                preview = {**row, "channel": "FEED_ERROR" if error_record else "RECONNECT"}
            elif schema != "myrmeon-raw-wire/1":
                quality["unknown_raw_records"] += 1
                if bars:
                    bars.issue("UNKNOWN_RAW_RECORD")
            if preview is not None and len(rows) < limit and (channel is None or channel == preview["channel"]):
                occurred = preview.get("occurred_at_ns")
                if not preview_window or (type(occurred) is int
                    and occurred >= preview_window.get("start_ns", occurred)
                    and occurred <= preview_window.get("end_ns", occurred)):
                    rows.append(preview)
        try:
            raw_archive.verify_receipt(archive, records, digest.hexdigest())
        except ValueError as error:
            raise CaptureError("归档内容散列或记录数已改变。") from error
        if channels != {key: value for key, value in capture.channels.items() if value and key != "CUT"} and capture.data.get("mode") != "legacy":
            raise CaptureError("归档频道计数与本次采集清单不匹配。")
    except CaptureError:
        raise
    except (OSError, UnicodeError, ValueError, zstandard.ZstdError) as error:
        raise CaptureError(f"真实归档无法读取：{error}") from error
    projection = None
    if bars and not chart_error:
        try:
            chart_bindings = [value for value in bindings.values() if value.get("channel") == selected]
            projection = bars.result({"kind": "CAPTURE", "capture_directory": str(capture.path.parent.resolve()),
                "capture_id": capture.id, "raw_session": archive["session"], "content_sha256": digest.hexdigest(),
                "binding": chart_bindings[0] if len(chart_bindings) == 1 else {**market, "channel": selected},
                "channel": selected})
        except (ValueError, TypeError, KeyError) as error:
            chart_error = str(error)
    return {"capture_id": capture.id, "raw_session": archive["session"], "content_sha256": digest.hexdigest(),
            "records": records, "channels": channels, "rows": rows, "preview_limit": limit, "verified": True,
            "bindings": list(bindings.values()), "quality": quality, "chart_channel": selected,
            "market_series": projection, "chart_error": chart_error,
            "empty_reason": projection.empty_reason if projection else "CHART_AGGREGATION_FAILED" if chart_error else "NO_TRADE_CHANNEL"}
