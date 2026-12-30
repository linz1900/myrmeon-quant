"""Capture a public Gamma market using Myrmeon's native Reader and Raw Writer."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from uuid import uuid4

from replay_segments import BOOK_CHANNELS, OutcomeConflict, raw_archive, scan, stage


def native(binary, switch, request):
    result = subprocess.run([str(binary), switch], input=json.dumps(request, default=str),
                            encoding="utf-8", capture_output=True, check=False)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f"{binary.name} failed ({result.returncode})")
    return json.loads(result.stdout)


def write(path, document):
    path.write_text(json.dumps(document, ensure_ascii=False, indent=2, default=str) + "\n", encoding="utf-8")


def reader_failure(message):
    # Leave the original Reader stderr on disk. Never expose endpoints or
    # exception text via MCP.
    text = message.lower()
    for reason, markers in (
        ("CONNECTION_REFUSED", ("10061", "connection refused", "os error 111", "os error 61")),
        ("CONNECTION_TIMEOUT", ("timed out", "timeout", "10060")),
        ("CROSSED_BOOK_RESNAPSHOT", ("market cut is crossed",)),
        ("CONNECTION_FAILED", ("connect", "websocket", "dns", "tls", "ws_disconnected")),
        ("DECODE_FAILED", ("decode", "parse", "json", "invalid event", "missing event_type")),
    ):
        if any(marker in text for marker in markers):
            return reason
    return "READER_FAILED"


def failed(outcome, reason, reader_exit=None):
    return {"outcome": outcome["name"], "status": "FAILED", "reader_exit": reader_exit,
            "segments": [], "excluded": [{"reason": reason}], "datasets": [], "projection_errors": [],
            "reason": reason, "usable_duration_ns": 0, "exclusion_counts": {reason: 1}}


def bound_outcome(claim, outcome):
    # Native Reader derives the instrument from the ledger, condition and token.
    # It pins the full original Gamma claim (including labels) as rules_version.
    encoded = json.dumps(claim, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    return {**outcome, "condition": claim["conditionId"].lower(),
            "rules": hashlib.sha256(encoded).hexdigest(), "market_id": claim["id"]}


def inspect_archive(args, outcome, quality_path, folder, reader_exit, depth):
    result = failed(outcome, "QUALITY_REPORT_MISSING", reader_exit)
    try:
        if quality_path.is_file():
            result["excluded"] = []
            result.pop("reason")
            project_archive(args, outcome, quality_path, folder, result, depth)
    except raw_archive.ArchiveTailError as error:
        result = failed(outcome, "RAW_ARCHIVE_CORRUPT", reader_exit)
        result["readable_prefix_records"] = error.readable_prefix_records
    except OutcomeConflict:
        result = failed({"name": "UNVERIFIED"}, "OUTCOME_BINDING_CONFLICT", reader_exit)
    except (json.JSONDecodeError, UnicodeError, KeyError, AttributeError, TypeError, ArithmeticError):
        result = failed(outcome, "DECODE_FAILED", reader_exit)
    except (ValueError, OSError):
        result = failed(outcome, "RAW_ARCHIVE_CORRUPT", reader_exit)
    except ImportError:
        result = failed(outcome, "ARCHIVE_DECODER_UNAVAILABLE", reader_exit)

    if reader_exit or result.get("reader_status") == "FAILED":
        log = quality_path.parent / "reader.stderr.log"
        message = ""
        if log.is_file():
            with log.open("rb") as stream:
                message = stream.read(8192).decode("utf-8", errors="replace")
        result["reader_reason"] = reader_failure(message)
        if result["reader_reason"] != "READER_FAILED" or not result.get("reason"):
            result["reason"] = result["reader_reason"]
    exclusions = result["excluded"]
    result["exclusion_counts"] = dict(Counter(row["reason"] for row in exclusions))
    usable = [row for row in result["segments"] if row["status"] == "REPLAYABLE"]
    result["usable_duration_ns"] = sum(row["duration_ns"] for row in usable)
    if not usable:
        result["status"] = "FAILED"
        result.setdefault("reason", exclusions[0]["reason"] if exclusions else "NO_VERIFIED_BOOK")
    elif (reader_exit or result["reader_status"] != "READY" or exclusions or result["projection_errors"]
          or result["source_gaps"]):
        result["status"] = "PARTIAL"
        result.setdefault("reason", "PARTIAL_COVERAGE")
    else:
        result["status"] = "READY"
    return result


def project_archive(args, outcome, quality_path, folder, result, depth):
    quality = json.loads(quality_path.read_text(encoding="utf-8"))
    raw_report = quality["raw"]
    archive = quality_path.parent / raw_report["file"]
    if archive.resolve().parent != quality_path.parent.resolve():
        raise ValueError("Archive outside capture directory")
    result["missing_archive_evidence"] = raw_archive.missing_evidence(raw_report)
    result.update(reader_status=quality["status"], raw_archive=str(archive), quality_file=str(quality_path),
                  raw_integrity=quality["raw_integrity"], source_gaps=quality["source_gaps"],
                  required_book_depth=depth)
    if archive.name.startswith("raw-market-") and archive.name.endswith(".jsonl.zst"):
        session = archive.name.removeprefix("raw-market-").removesuffix(".jsonl.zst")
        marker = quality_path.parent / f"capture-{session}.json"
        if marker.is_file():
            try:
                capture = json.loads(marker.read_text(encoding="utf-8"))
                duration = capture["ended_at_ns"] - capture["started_at_ns"]
                if duration >= 0 and capture["archive_file"] == archive.name:
                    result.update(recording_duration_ns=duration, reconnects=capture.get("reconnects"),
                                  started_ns=capture["started_at_ns"], ended_ns=capture["ended_at_ns"])
            except (OSError, ValueError, KeyError, TypeError):
                pass  # An optional observation must not invalidate the sealed archive.
    if quality["raw_integrity"] != "COMPLETE" or not raw_report["complete"]:
        result["excluded"].append({"reason": "RAW_ARCHIVE_UNVERIFIED"})
        return
    segments, excluded, digest = scan(archive, raw_report, depth, expected=outcome)
    result["excluded"] = excluded
    if not segments:
        return
    if (not outcome.get("asset_id") or outcome.get("market_id") != args.market_id
            or quality.get("venue") != "polymarket" or quality.get("instrument") != outcome.get("instrument")):
        raise OutcomeConflict("Reader market differs from the selected outcome")
    result.update(instrument=outcome["instrument"], asset_id=outcome["asset_id"],
                  condition_id=outcome["condition"])
    for index, segment in enumerate(segments, 1):
        segment["id"] = f"o{outcome['index']}-s{index:03}"
    with tempfile.TemporaryDirectory(dir=folder) as temp:
        temporary = Path(temp)
        stage(archive, segments, temporary, digest)
        for segment in segments:
            segment["datasets"] = []
            segment["status"] = "REPLAYABLE"
            segment["trade_rows"] = segment["channels"].get("TRADE", 0)
            segment["trade_identity"] = {key: segment["trade_identity"][key] for key in ("verified", "unverified")}
            segment["book_coverage"] = {
                "two_sided_uncrossed_at_observations": True, "required_levels_per_side": depth,
                "snapshots": segment["channels"]["BOOK_SNAPSHOT"],
                "deltas": segment["channels"].get("BOOK_DELTA", 0),
            }
            target = folder / segment["id"]
            target.mkdir()
            for channel, feed in segment.pop("feeds").items():
                destination = target / f"{channel.lower()}.parquet"
                try:
                    normalized = native(args.replay, "--research", {
                        "action": "normalize_parquet", "reader_archive": True,
                        "feed": {**feed, "path": str(temporary / (segment["id"] + ".jsonl")),
                                 "format": "NORMALIZED_MARKET_EVENT_JSONL"},
                        "output": str(destination),
                    })
                    if normalized["rows"] != segment["channels"][channel]:
                        raise RuntimeError("Native row count differs from the selected Reader interval")
                except (RuntimeError, OSError, ValueError, KeyError, TypeError) as error:
                    segment["status"] = "NATIVE_PROJECTION_REJECTED"
                    segment["reason"] = "NATIVE_PROJECTION_REJECTED"
                    result["projection_errors"].append({"segment": segment["id"], "channel": channel, "error": str(error)})
                    break
                with destination.open("rb") as data:
                    file_digest = hashlib.file_digest(data, "sha256").hexdigest()
                segment["datasets"].append({
                    "id": f"pm-{args.market_id}-{segment['id']}-{channel.lower().replace('_', '-')}-{file_digest[:12]}",
                    "label": f"Polymarket {args.market_id} {outcome['name']} {segment['id']} {channel}",
                    "path": destination.relative_to(args.output).as_posix(), "sha256": file_digest,
                    "binding": feed["binding"],
                    "feed": {"format": normalized["format"], "provenance": feed["provenance"],
                             "rules_version": feed["rules_version"]},
                    "projection": normalized,
                })
            if segment["status"] == "REPLAYABLE":
                result["datasets"].extend(segment["datasets"])
            result["segments"].append(segment)


def record_outcome(args, market, outcome):
    folder = args.output / f"outcome-{outcome['index']}"
    folder.mkdir()
    config = {
        "capture_duration_ms": args.seconds * 1000, "interval_ms": 0,
        "raw_dir": str(folder), "ready_file": str(folder / "ready.json"),
        "venue": "polymarket", "instrument": outcome["instrument"],
        "timeline": args.timeline, "authorized_scope": "data:public:polymarket",
        "feed_mode": "wire", "wire_protocol": "polymarket", "wire_public_ws": args.ws,
        "polymarket_market": market, "publish_depth": args.depth, "active_refresh": False,
    }
    if args.deadline_ns is not None:
        remaining = (args.deadline_ns - time.time_ns()) // 1_000_000
        if remaining < 1:
            return failed(outcome, "WINDOW_ELAPSED")
        config["capture_duration_ms"] = min(config["capture_duration_ms"], remaining)
    write(folder / "reader.json", config)
    started = time.monotonic_ns()
    with (folder / "reader.stderr.log").open("w", encoding="utf-8") as stderr:
        run = subprocess.run([args.reader, "--config", folder / "reader.json"],
                             stdout=subprocess.DEVNULL, stderr=stderr, check=False)
    duration = time.monotonic_ns() - started
    if args.capture_only:
        write(folder / "recording.json", {"reader_exit": run.returncode, "recording_duration_ns": duration})
        return {"outcome": outcome["name"], "status": "CAPTURED" if not run.returncode else "FAILED",
                "reader_exit": run.returncode, "recording_duration_ns": duration}
    result = inspect_archive(args, outcome, folder / "raw-quality.json", folder, run.returncode, args.depth)
    result.setdefault("recording_duration_ns", duration)
    return result


def capture_one(args, claim, outcome):
    try:
        if not args.from_capture:
            return record_outcome(args, claim, outcome)
        name = f"outcome-{outcome['index']}"
        source = args.from_capture.resolve() / name
        target = args.output / name
        target.mkdir()
        if source.resolve().parent != args.from_capture.resolve():
            raise ValueError("Invalid capture directory")
        config_path = source / "reader.json"
        if not config_path.is_file():
            return failed(outcome, "OUTCOME_NOT_RECORDED")
        config = json.loads(config_path.read_text(encoding="utf-8"))
        if config.get("instrument") != outcome["instrument"] or config.get("polymarket_market") != claim:
            return failed({"name": "UNVERIFIED"}, "OUTCOME_BINDING_CONFLICT")
        recording = source / "recording.json"
        code = json.loads(recording.read_text(encoding="utf-8"))["reader_exit"] if recording.is_file() else None
        return inspect_archive(args, outcome, source / "raw-quality.json", target, code, config["publish_depth"])
    except (OSError, subprocess.SubprocessError):
        return failed(outcome, "READER_IO_FAILED")
    except (ValueError, KeyError, TypeError, RuntimeError):
        return failed(outcome, "DECODE_FAILED")


def run_segment(args):
    report = json.loads((args.output / "capture-result.json").read_text(encoding="utf-8"))
    selected = next((segment for item in report["captures"]
                     if item.get("market_id", report.get("market_id")) == args.market_id
                     for segment in item["segments"] if segment["id"] == args.run_segment
                     and segment["status"] in {"REPLAYABLE", "PARTIAL", "SNAPSHOT_ONLY"}), None)
    if selected is None:
        raise ValueError("No replayable segment with that ID")
    config = json.loads(args.config.read_text(encoding="utf-8-sig"))
    if config["mode"] != "BACKTEST" or config["product"] != "PREDICTION_CLAIM" or config["domain"]["venue"] != "polymarket":
        raise ValueError("Expected a native Polymarket backtest config")
    requested = {}
    for binding in config.get("source_bindings", []):
        channel = binding["channel"]
        if channel in requested:
            raise ValueError(f"Select a strategy with one binding per recorded channel: {channel}")
        requested[channel] = binding
    available = {row["binding"]["channel"]: row for row in selected["datasets"]}
    if missing := requested.keys() - available.keys():
        raise ValueError(f"Recording lacks strategy channels: {', '.join(sorted(missing))}")
    if missing := set(config["strategy"]["decision_triggers"]) - available.keys():
        raise ValueError(f"Recording lacks decision triggers: {', '.join(sorted(missing))}")
    instrument = next(iter(available.values()))["binding"]["instrument"]
    config["base"] = config["domain"]["instrument"] = instrument
    config["source_bindings"], config["historical_feeds"], config["research_input"] = [], [], []
    for channel, row in available.items():
        binding = dict(row["binding"])
        if channel in requested:
            contract = requested[channel]
            binding.update({key: contract[key] for key in ("alias", "freshness_ns", "required_depth", "required_fields")
                            if key in contract})
            if channel in BOOK_CHANNELS and binding["required_depth"] > row["binding"]["required_depth"]:
                raise ValueError(f"Recording depth is below the strategy's {channel} requirement")
        source = (args.output / row["path"]).resolve()
        with source.open("rb") as data:
            if hashlib.file_digest(data, "sha256").hexdigest() != row["sha256"]:
                raise ValueError(f"Recorded dataset checksum mismatch: {row['path']}")
        config["source_bindings"].append(binding)
        config["historical_feeds"].append({**row["feed"], "path": str(source), "source": binding["alias"]})
        config["research_input"].append({"alias": binding["alias"], "sha256": row["sha256"]})
    config["research_window"] = {key: selected[key] for key in ("start_ns", "end_ns")}
    if selected["status"] == "SNAPSHOT_ONLY":
        config["independent_prediction_snapshots"] = True
    else:
        config.pop("independent_prediction_snapshots", None)
    count = sum(selected["channels"].values())
    config["max_events"] = max(config.get("max_events", 0), count)
    run_dir = Path(tempfile.mkdtemp(prefix=f"{selected['id']}-replay-", dir=args.output))
    config_path, result_path = run_dir / "config.json", run_dir / "result.json"
    write(config_path, config)
    result = subprocess.run([args.replay, "--config", config_path, "--out", result_path],
                            stdout=subprocess.DEVNULL, check=False)
    print(json.dumps({"segment": selected["id"], "coverage_status": selected["status"], "config": str(config_path),
                      "result": str(result_path) if result_path.is_file() else None,
                      "replay_exit": result.returncode}))
    return result.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("market_id", help="numeric Gamma market ID")
    parser.add_argument("output", type=Path)
    parser.add_argument("--program", type=Path, required=True)
    parser.add_argument("--reader", type=Path)
    parser.add_argument("--replay", type=Path)
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument("--depth", type=int, default=5)
    parser.add_argument("--outcome", help="capture one named outcome; default is all outcomes")
    parser.add_argument("--market-json", type=Path, help="use saved Gamma metadata for a controlled fixture")
    parser.add_argument("--ws", default="OFFICIAL", help="official market channel or a loopback test fixture")
    parser.add_argument("--deadline-ns", type=int, help="stop recording at this Unix nanosecond boundary")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--capture-only", action="store_true", help="seal Raw inputs for deferred projection")
    mode.add_argument("--from-capture", type=Path, help="inspect a saved native capture without recording new data")
    mode.add_argument("--run-segment", help="run native Replay over a segment in the output directory")
    mode.add_argument("--list-segments", action="store_true", help="list segments from a Reader capture or historical import")
    parser.add_argument("--config", type=Path, help="existing native Polymarket backtest config for --run-segment")
    args = parser.parse_args()
    if not args.market_id.isascii() or not args.market_id.isdecimal() or not 1 <= args.seconds <= 86400 or not 1 <= args.depth <= 20:
        parser.error("use a numeric market ID, a duration of 1–86400 seconds and depth 1–20")
    args.program = args.program.resolve()
    args.output = args.output.resolve()
    args.reader = (args.reader or args.program / "bin/myrmeon-reader.exe").resolve()
    args.replay = (args.replay or args.program / "bin/myrmeon-replay.exe").resolve()
    if bool(args.config) != bool(args.run_segment):
        parser.error("--run-segment and --config must be supplied together")
    if args.run_segment:
        return run_segment(args)
    if args.list_segments:
        report = json.loads((args.output / "capture-result.json").read_text(encoding="utf-8"))
        captures = [item for item in report["captures"]
                    if item.get("market_id", report.get("market_id")) == args.market_id]
        if not captures:
            raise ValueError("Market ID does not match any indexed outcome")
        print(json.dumps({"market_id": args.market_id, "captures": captures}, ensure_ascii=False))
        return 0
    sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "mcp"))
    from myrmeon_mcp_polymarket import GAMMA, market_claim_fields, read_public
    from myrmeon_mcp_rustbridge import BridgeError
    from myrmeon_mcp_ledger import atomic_write_text

    market_file = args.from_capture / "market.json" if args.from_capture else args.market_json
    try:
        if market_file:
            market = json.loads(market_file.read_text(encoding="utf-8-sig"))
        else:
            market, _ = read_public(GAMMA, f"/markets/{args.market_id}", {})
        claim = market_claim_fields(market)
        described, = native(args.reader, "--polymarket-claims", [claim])
    except (BridgeError, OSError, RuntimeError, ValueError, TypeError, KeyError) as error:
        reason = getattr(error, "code", "MARKET_BINDING_FAILED")
        args.output.mkdir(parents=True)
        report = {"market_id": args.market_id, "reason": reason, "captures": []}
        atomic_write_text(args.output / "capture-result.json", json.dumps(report))
        print(json.dumps(report))
        print(f"record_reader: {error}", file=sys.stderr)
        return 1
    if described["id"] != args.market_id or described["mapping"] != "RESOLVED":
        parser.error("market ID or outcome binding could not be verified")
    outcomes = [bound_outcome(claim, item) for item in described["outcomes"]
                if args.outcome is None or item["name"] == args.outcome]
    if not outcomes:
        parser.error("the requested outcome does not belong to this market")
    args.output.mkdir(parents=True)
    args.timeline = f"capture-pm-{args.market_id}-{uuid4().hex}"
    write(args.output / "market.json", market)
    if args.from_capture and args.outcome is None and not (args.from_capture / "recording-request.json").exists():
        outcomes = [o for o in outcomes if (args.from_capture / f"outcome-{o['index']}").is_dir()]
        if not outcomes:
            parser.error("No saved Reader outcome directories found")
    if args.capture_only:
        write(args.output / "recording-request.json", {"outcomes": outcomes})
    with ThreadPoolExecutor(max_workers=min(2, len(outcomes))) as pool:
        captures = list(pool.map(lambda outcome: capture_one(args, claim, outcome), outcomes))
    report = {"market_id": args.market_id, "captures": captures}
    atomic_write_text(args.output / "capture-result.json", json.dumps(report, ensure_ascii=False))
    if args.capture_only:
        return int(any(row["status"] != "CAPTURED" for row in captures))
    datasets = [{key: value for key, value in row.items() if key != "projection"}
                for item in captures for row in item.get("datasets", [])]
    if datasets:
        write(args.output / "research-catalog.json", {
            "schema": "myrmeon-research-catalog/1", "datasets": datasets, "targets": [],
        })
    print(json.dumps(report, ensure_ascii=False))
    if any(item["status"] != "READY" for item in captures):
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError) as error:
        print(f"record_reader: {error}", file=sys.stderr)
        sys.exit(1)
