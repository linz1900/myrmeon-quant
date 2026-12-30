"""Bounded public Reader jobs and scoped, checksum-pinned selection of recorded books."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from myrmeon_mcp_experiments import TEXT, obj
from myrmeon_mcp_ledger import atomic_write_text, canonical_json, file_lock, sha256_text
from myrmeon_mcp_rustbridge import BridgeError, sha256_file

JOB = {"type": "string", "pattern": "[A-Za-z0-9][A-Za-z0-9_-]{0,63}"}
MARKET = {"type": "string", "pattern": "[0-9]{1,24}|btc-15m|eth-15m"}
NS = {"type": "integer", "minimum": 0, "maximum": 2**63 - 1}
SCHEMAS = {
    "record_prediction_books": obj({"capture_id": JOB, "market": MARKET, "outcome": TEXT,
        "seconds": {"type": "integer", "minimum": 1, "maximum": 86400},
        "depth": {"type": "integer", "minimum": 1, "maximum": 20}},
        ["capture_id", "market", "seconds"]),
    "list_prediction_segments": obj({"capture_id": JOB, "market_id": JOB, "outcome": TEXT,
        "start_ns": {"type": "integer", "minimum": 0}, "end_ns": {"type": "integer", "minimum": 0},
        "offset": {"type": "integer", "minimum": 0}}, []),
    "select_prediction_segment": obj({"capture_id": JOB, "segment_key": JOB,
        "start_ns": NS, "end_ns": NS, "warmup_start_ns": NS, "signal_ns": NS,
        "send_delay_ns": NS, "freshness_ns": NS}, ["capture_id", "segment_key"]),
}
DESCRIPTIONS = {
    "record_prediction_books": "Start a bounded public Reader capture by Gamma ID or btc-15m / eth-15m. Retry the same capture_id to inspect it.",
    "list_prediction_segments": "Inspect recorded intervals and exclusions by capture, market, outcome and visible window. Omit capture_id to list jobs.",
    "select_prediction_segment": "Verify and register one segment. Probe required source ranges, warmup, signal_ns and arrival using send_delay_ns. freshness_ns sets continuous book bindings only (0 = exact cut). Coverage is diagnostic, never a completeness guarantee.",
}
ROOT = Path(__file__).resolve().parents[1]


def folder_for(product):
    return product.state / "prediction-captures"


def start(product, args):
    root = folder_for(product)
    root.mkdir(parents=True, exist_ok=True)
    folder = root / args["capture_id"]
    if not folder.resolve().is_relative_to(root.resolve()) or folder.is_symlink():
        raise BridgeError("INVALID_CAPTURE_ID", args["capture_id"])
    with file_lock(root / ".capture.lock"):
        if folder.exists():
            existing = folder / "request.json"
            if not existing.exists() or json.loads(existing.read_text(encoding="utf-8")) != args:
                raise BridgeError("CAPTURE_ID_CONFLICT", args["capture_id"])
        else:
            active = [path for path in root.iterdir() if path.is_dir() and (path / "request.json").is_file()
                      and status(path)["state"] in ("STARTING", "RUNNING")]
            if len(active) >= 4:
                raise BridgeError("CAPTURE_CAPACITY", "Four active public recordings for this principal")
            folder.mkdir()
            atomic_write_text(folder / "request.json", canonical_json(args))
            command = [sys.executable, str(Path(__file__).resolve()), str(folder),
                       str(product.bridge.replay_bin.parent)]
            try:
                with (folder / "worker.log").open("ab") as log:
                    subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                     creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            except OSError as error:
                atomic_write_text(folder / "status.json", canonical_json({"state": "START_FAILED"}))
                raise BridgeError("CAPTURE_START_FAILED", args["capture_id"]) from error
    return {"capture_id": args["capture_id"], **status(folder)}


def status(folder):
    marker = folder / "status.json"
    if marker.is_file():
        value = json.loads(marker.read_text(encoding="utf-8"))
        if value["state"] == "RUNNING" and time.time_ns() > value["deadline_ns"] + 240_000_000_000:
            value["state"] = "INTERRUPTED"
        return value
    if (folder / "capture-result.json").is_file():
        return {"state": "IMPORTED"}
    request = folder / "request.json"
    if not request.exists() or time.time() - request.stat().st_mtime > 60:
        return {"state": "INTERRUPTED"}
    return {"state": "STARTING"}


def record(folder, binary):
    marker = folder / "status.json"
    try:
        run_windows(folder, binary, marker)
    except Exception:
        # A worker crash should release the capture slot immediately. Keep
        # the traceback in the local worker log, never in a client response.
        progress = status(folder)
        progress.update(state="INCOMPLETE", reason="WORKER_FAILED", ended_ns=time.time_ns())
        atomic_write_text(marker, canonical_json(progress))
        raise


SECOND = 1_000_000_000
SLOT = 900 * SECOND


def expected_windows(start, end, series):
    windows = []
    while start < end:
        slot = start // SLOT * SLOT
        stop = min(end, slot + SLOT) if series else end
        windows.append({"slot": slot // SECOND, "planned_start_ns": start,
                        "planned_end_ns": stop, "state": "PENDING"})
        start = stop
    return windows


def _coverage(row, start, end):
    intervals = sorted((part["start_ns"], part["end_ns"]) for part in row.get("segments", [])
                       if part.get("status") == "REPLAYABLE")
    cursor = start
    missing = []
    for left, right in intervals:
        if right < cursor or left >= end:
            continue
        if left > cursor:
            missing.append([cursor, left])
        cursor = max(cursor, right)
        if cursor >= end:
            break
    if cursor < end:
        missing.append([cursor, end])
    return {"first_usable_ns": intervals[0][0] if intervals else None,
            "last_usable_ns": max((hi for _, hi in intervals), default=None),
            "missing_intervals": len(missing), "missing_ns": sum(b-a for a, b in missing),
            "first_missing": missing[0] if missing else None}


def _window_result(item, target, code):
    index = target / "capture-result.json"
    item.update(exit_code=code, state="FAILED")
    if not index.is_file():
        item["reason"] = "CAPTURE_INDEX_MISSING"
        return
    report = json.loads(index.read_text(encoding="utf-8"))
    if report.get("market_id") != item["market_id"]:
        item["reason"] = "MARKET_ID_MISMATCH"
        return
    fields = ("outcome", "status", "reason", "reader_status", "reader_reason", "reader_exit",
              "started_ns", "ended_ns", "recording_duration_ns", "usable_duration_ns",
              "exclusion_counts", "source_gaps", "reconnects", "missing_archive_evidence",
              "readable_prefix_records")
    outcomes = item["outcomes"] = [
        {**{k: row[k] for k in fields if k in row},
         **_coverage(row, item["planned_start_ns"], item["planned_end_ns"])}
        for row in report["captures"]]
    if (not code and not item.get("capture_exit") and outcomes
            and all(row["status"] == "READY" and not row["missing_intervals"] for row in outcomes)):
        item["state"] = "COMPLETE"
    else:
        if any(row["status"] in ("READY", "PARTIAL") for row in outcomes):
            item["state"] = "INCOMPLETE"
        item["reason"] = next((row["reason"] for row in outcomes if row.get("reason")),
                              report.get("reason", "WINDOW_NOT_COVERED" if outcomes else "RECORDING_FAILED"))


def run_windows(folder, binary, marker):
    from myrmeon_mcp_polymarket import GAMMA, read_public

    args = json.loads((folder / "request.json").read_text(encoding="utf-8"))
    start = time.time_ns()
    end = start + args["seconds"] * SECOND
    series = args["market"].endswith("-15m")
    progress = {"capture_id": args["capture_id"], "state": "RUNNING",
                "windows": expected_windows(start, end, series), "deadline_ns": end}

    def save():
        atomic_write_text(marker, canonical_json(progress))

    def project(command, raw, market, target):
        return subprocess.run([*command, "--from-capture", str(raw), market, str(target)],
                              stdout=subprocess.DEVNULL, timeout=180, check=False).returncode

    save()
    pending = []
    with ThreadPoolExecutor(max_workers=1) as projections:
        for item in progress["windows"]:
            wait = item["planned_start_ns"] - time.time_ns()
            if wait > 0:
                time.sleep(wait / SECOND)
            deadline = item["planned_end_ns"]
            if time.time_ns() >= deadline:
                item.update(state="MISSED", reason="WINDOW_ELAPSED")
                save()
                continue
            slot = item["slot"]
            item.update(started_ns=time.time_ns(), state="STARTING")
            try:
                market = args["market"]
                if series:
                    slug = f"{market[:3]}-updown-15m-{slot}"
                    metadata, _ = read_public(GAMMA, "/markets/slug/" + slug, {})
                    if metadata.get("slug") != slug:
                        raise ValueError("market binding")
                    market = str(metadata["id"])
                if not re.fullmatch("[0-9]+", market):
                    raise ValueError("market id")
                remaining = deadline - time.time_ns()
                if remaining <= 0:
                    item.update(state="MISSED", reason="WINDOW_ELAPSED")
                    save()
                    continue
                target = folder / f"window-{slot}"
                raw = folder / f"recording-{slot}" if series else target
                suffix = ".exe" if os.name == "nt" else ""
                command = [sys.executable, str(ROOT / "tools/research/polymarket/record_reader.py"),
                           "--program", str(ROOT), "--reader", str(binary / ("myrmeon-reader" + suffix)),
                           "--replay", str(binary / ("myrmeon-replay" + suffix)),
                           "--depth", str(args.get("depth", 1))]
                if args.get("outcome"):
                    command.append("--outcome=" + args["outcome"])
                item.update(market_id=market, state="CAPTURING", capture_started_ns=time.time_ns())
                save()
                duration = (remaining + SECOND - 1) // SECOND
                result = subprocess.run([*command, "--seconds", str(duration), "--deadline-ns", str(deadline),
                                         *(["--capture-only"] if series else []), market, str(raw)],
                                        stdout=subprocess.DEVNULL, timeout=duration + 180, check=False)
                item.update(capture_exit=result.returncode, capture_ended_ns=time.time_ns())
                if series and (raw / "market.json").is_file():
                    item["state"] = "PROJECTING"
                    pending.append((item, target, projections.submit(project, command, raw, market, target)))
                else:
                    _window_result(item, raw, result.returncode)
            except (OSError, KeyError, ValueError, BridgeError, subprocess.TimeoutExpired) as error:
                item.update(state="FAILED", reason=getattr(error, "code", type(error).__name__))
            if item["state"] != "PROJECTING":
                item["ended_ns"] = time.time_ns()
            save()
        for item, target, future in pending:
            try:
                _window_result(item, target, future.result())
            except (OSError, KeyError, ValueError, subprocess.TimeoutExpired) as error:
                item.update(state="FAILED", reason=type(error).__name__)
            item["ended_ns"] = time.time_ns()
            save()
    progress["ended_ns"] = time.time_ns()
    progress["state"] = "COMPLETE" if progress["windows"] and all(
        row["state"] == "COMPLETE" for row in progress["windows"]) else "INCOMPLETE"
    save()


def iterate(folder):
    for directory in [folder, *sorted(folder.glob("window-*"))]:
        path = directory / "capture-result.json"
        if not path.is_file() or not path.resolve().is_relative_to(folder.resolve()):
            continue
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as error:
            raise BridgeError("CAPTURE_INDEX_UNREADABLE", "Check the capture status and retry") from error
        for capture in report["captures"]:
            market = str(capture.get("market_id", report.get("market_id")))
            common = {"market_id": market, "outcome": capture["outcome"],
                      "clock": "ARCHIVE_COLLECTOR" if "raw_event_types" in capture else "LOCAL_READER",
                      "retrieved_at_ns": report.get("retrieved_at_ns")}
            for row in capture.get("segments", []):
                fields = {k: row[k] for k in ("id", "status", "start_ns", "end_ns", "channels", "reason") if k in row}
                key = sha256_text(canonical_json([directory.name, common, fields,
                                                [d["sha256"] for d in row["datasets"]]]))
                # Keep existing segment keys stable when adding diagnostics.
                details = {k: row[k] for k in ("trade_identity", "book_coverage", "duration_ns") if k in row}
                yield directory, {**common, **fields, **details, "segment_key": key}, row["datasets"]
            for exclusion in capture.get("excluded", []):
                if str(exclusion.get("reason", "")).startswith("POLYMARKET_WS_DISCONNECTED"):
                    exclusion = {**exclusion, "reason": "POLYMARKET_WS_DISCONNECTED"}
                yield directory, {**common, **exclusion, "status": "EXCLUDED"}, []
            if not capture.get("segments") and not capture.get("excluded"):
                yield directory, {**common, "status": "EXCLUDED", "reason": "NO_VERIFIED_BOOK"}, []


def select(product, directory, summary, datasets, request=None):
    if summary["status"] not in ("REPLAYABLE", "SNAPSHOT_ONLY") or not summary.get("channels", {}).get("BOOK_SNAPSHOT"):
        raise BridgeError("BOOK_EVIDENCE_REQUIRED", "No verified visible book. Prints and minute prices support estimates only.")
    request = request or {}
    start = request.get("start_ns", summary["start_ns"])
    end = request.get("end_ns", summary["end_ns"])
    warmup = request.get("warmup_start_ns", start)
    signal = request.get("signal_ns", start)
    arrival = signal + request.get("send_delay_ns", 0)
    if not warmup <= start <= signal <= end or arrival > 2**63 - 1:
        raise BridgeError("INVALID_WINDOW", "Require warmup <= start <= signal <= end and i64 arrival")
    probes = []
    from myrmeon_mcp_workbench import _register, BINDING
    from myrmeon_mcp_schema import validate
    if not datasets or len(datasets) > 16:
        raise BridgeError("BOOK_EVIDENCE_REQUIRED", "Missing or invalid segment datasets")
    selected, bindings, qualities, rows = [], [], [], []
    for item in datasets:
        binding = item["binding"]
        validate(BINDING, binding)
        path = (directory / item["path"]).resolve()
        if (not path.is_relative_to(directory.resolve()) or not path.is_file() or sha256_file(path) != item["sha256"]
                or binding["venue"] != "polymarket" or binding["product"] != "PREDICTION_CLAIM"
                or (bindings and binding["instrument"] != bindings[0]["instrument"])):
            raise BridgeError("DATASET_SEAL_MISMATCH", summary["id"])
        feed = {k: item["feed"][k] for k in ("format", "provenance", "rules_version")}
        if feed["format"] not in ("NORMALIZED_MARKET_EVENT_JSONL", "NORMALIZED_MARKET_EVENT_PARQUET"):
            raise BridgeError("INVALID_SEGMENT_FORMAT", summary["id"])
        # Earlier orders arrive before recorded observations at the same nanosecond.
        history = product._native("history", {"feed": {**feed, "binding": binding, "path": str(path)},
                                               "offset": 0, "limit": 0, "start_ns": warmup,
                                               "signal_ns": signal, "arrival_ns": arrival - int(arrival > signal),
                                               "execution_end_ns": end})
        probes.append(history.get("latest_visible_ns", {}))
        if history.get("ok") is False:
            raise BridgeError("INVALID_SEGMENT", summary["id"])
        qualities.append(history.get("quality"))
        identity = "pm-" + summary["segment_key"][:24] + "-" + item["sha256"][:24]
        rows.append({"id": identity, "label": summary["id"], "binding": binding,
                  "path": str(path), "feed": feed, "sha256": item["sha256"],
                  "segment_key": summary["segment_key"], "segment_status": summary["status"]})
        if binding["channel"] in ("BOOK_SNAPSHOT", "BOOK_DELTA"):
            age = 0 if summary["status"] == "SNAPSHOT_ONLY" else request.get("freshness_ns", binding["freshness_ns"])
            binding = {**binding, "freshness_ns": age}
        bindings.append(binding)
        selected.append({"alias": binding["alias"], "dataset_id": identity, "sha256": item["sha256"]})
    if not any(b["channel"] == "BOOK_SNAPSHOT" for b in bindings):
        raise BridgeError("BOOK_EVIDENCE_REQUIRED", summary["id"])
    if len({binding["alias"] for binding in bindings}) != len(bindings):
        raise BridgeError("SEGMENT_MISMATCH", "Non-unique source aliases")
    for row in rows:
        _register(product, "datasets", row)
    coverage = prediction_coverage(bindings, qualities, probes, warmup, start, end, signal, arrival)
    return {"datasets": selected, "source_bindings": bindings, "quality": qualities, "coverage": coverage,
            "window": {"start_ns": start, "end_ns": end, **({"warmup_start_ns": warmup} if warmup < start else {})},
            "segment": summary}


def prediction_coverage(bindings, qualities, probes, warmup, start, end, signal, arrival):
    sources, issues = [], []
    lower, upper = warmup, end
    trade = "ABSENT"
    for binding, quality, probe in zip(bindings, qualities, probes):
        quality = quality or {}
        alias, channel = binding["alias"], binding["channel"]
        if channel == "TRADE":
            partial = quality.get("continuity", {}).get("partial")
            trade = "PARTIAL" if partial else quality.get("status", "UNKNOWN")
        first = quality.get("first_available_at_ns")
        last = quality.get("last_available_at_ns")
        sources.append({"alias": alias, "channel": channel, "start_ns": first, "end_ns": last,
                        "status": quality.get("status", "UNKNOWN"), "latest_visible_ns": probe})
        if first is None or last is None:
            issues.append(f"{alias}: NO_OBSERVATIONS")
            upper = -1
            continue
        lower, upper = max(lower, first), min(upper, last)
        if probe.get("execution_end_ns") is None or probe["execution_end_ns"] < start:
            issues.append(f"{alias}: NO_EXECUTION_OBSERVATIONS")
        if first > warmup or last < end:
            issues.append(f"{alias}: WINDOW_NOT_COVERED")
        if quality.get("status") != "COMPLETE":
            issues.append(f"{alias}: {quality.get('status', 'UNKNOWN')}")
    if upper < max(lower, start):
        issues.append("NO_COMMON_EXECUTION_INTERVAL")
    if trade == "PARTIAL":
        issues.append("PARTIAL_TRADE_IDENTITY")
    points = {}
    for key, at in (("signal_ns", signal), ("arrival_ns", arrival)):
        books = [s["latest_visible_ns"].get(key) for s in sources if s["channel"] in ("BOOK_SNAPSHOT", "BOOK_DELTA")]
        latest = max((t for t in books if t is not None), default=None)
        snapshot = any(s["latest_visible_ns"].get(key) is not None for s in sources if s["channel"] == "BOOK_SNAPSHOT")
        freshness = min(b["freshness_ns"] for b in bindings if b["channel"] in ("BOOK_SNAPSHOT", "BOOK_DELTA"))
        reason = ("OUTSIDE_WINDOW" if at > end else "NO_VISIBLE_SNAPSHOT" if not snapshot
                  else "NO_FRESH_EXECUTION_BOOK" if at - latest > freshness else "BOOK_VISIBLE")
        if reason != "BOOK_VISIBLE":
            issues.append(f"{key}: {reason}")
        points[key] = {"at_ns": at, "last_book_ns": latest, "book": reason,
                       "inside_common_interval": lower <= at <= upper}
    return {"sources": sources, "trade_identity": trade, "warmup_start_ns": warmup,
            "common": {"start_ns": lower, "end_ns": upper} if lower <= upper else None,
            "points": points, "issues": issues}


def call(product, name, args, ledger):
    root = folder_for(product)
    if name == "record_prediction_books":
        return start(product, args)
    if args.get("start_ns", 0) > args.get("end_ns", 2**63):
        raise BridgeError("INVALID_WINDOW", "Choose an increasing visibility interval")
    if "capture_id" not in args:
        ids = [p.name for p in sorted(root.glob("*")) if p.is_dir() and re.fullmatch(JOB["pattern"], p.name)]
        offset = args.get("offset", 0)
        return {"captures": ids[offset:offset+50], "next_offset": offset+50 if len(ids) > offset+50 else None}
    folder = root / args["capture_id"]
    if not folder.is_dir() or not folder.resolve().is_relative_to(root.resolve()):
        raise BridgeError("CAPTURE_NOT_FOUND", args["capture_id"])
    rows = []
    offset = args.get("offset", 0)
    for directory, summary, datasets in iterate(folder):
        if name == "select_prediction_segment":
            if summary.get("segment_key") == args["segment_key"]:
                return select(product, directory, summary, datasets, args)
            continue
        if any(args[k] != summary[k] for k in ("market_id", "outcome") if k in args):
            continue
        if summary.get("end_ns", 2**63) < args.get("start_ns", 0) or summary.get("start_ns", 0) > args.get("end_ns", 2**63):
            continue
        if offset:
            offset -= 1
            continue
        rows.append(summary)
        if len(rows) > 50:
            break
    if name == "select_prediction_segment":
        raise BridgeError("SEGMENT_NOT_FOUND", "Refresh the pinned segment list")
    return {**status(folder), "segments": rows[:50],
            "next_offset": args.get("offset", 0) + 50 if len(rows) > 50 else None}


if __name__ == "__main__":
    record(Path(sys.argv[1]), Path(sys.argv[2]))

