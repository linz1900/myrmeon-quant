"""Private stdio bridge for the Myrmeon desktop UI (workbench-api/1).

One JSON object per line on stdout; diagnostics go to stderr. The renderer never
supplies filesystem paths, programs, SQL, tokens or MCP tool names: every method is
a fixed command whose inputs are identities returned by earlier bridge calls.
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import time
import traceback
from uuid import uuid4

HERE = Path(__file__).resolve()
# Packaged layout sets MYRMEON_DESKTOP_ROOT to the bundled app directory; the
# development layout resolves the repository two levels above this file.
ROOT = Path(os.environ.get("MYRMEON_DESKTOP_ROOT") or HERE.parents[2]).resolve()
os.environ["MYRMEON_DESKTOP_ROOT"] = str(ROOT)
UI = ROOT / "ui"
MCP = ROOT / "mcp"
for entry in (str(UI), str(MCP), str(HERE.parent)):
    if entry not in sys.path:
        sys.path.insert(0, entry)

from installed_selection import SelectionError, selected_dispatch

SCHEMA = "workbench-api/1"

# Windows pipes default to the ANSI code page, which cannot encode every character
# in an authored research report. The host always reads UTF-8 JSON lines.
for _stream in (sys.stdin, sys.stdout, sys.stderr):
    try:
        _stream.reconfigure(encoding="utf-8")
    except (AttributeError, ValueError):
        pass
MAX_INPUT = 1 << 20


def _no_window() -> int:
    """Platform-specific creation flag for headless helper processes.

    On Windows a console-subsystem child of a GUI parent gets its own console window;
    CREATE_NO_WINDOW suppresses it. Every other platform gets 0 so the call sites stay
    portable.
    """
    if os.name != "nt":
        return 0
    import subprocess

    return getattr(subprocess, "CREATE_NO_WINDOW", 0)


class _DiagnosticLog:
    """Append diagnostics to the host log while still echoing to a real console."""

    def __init__(self, stream, console):
        self._stream = stream
        self._console = console

    def write(self, text):
        for stream in (self._stream, self._console):
            if stream is None:
                continue
            try:
                stream.write(text)
                stream.flush()
            except (OSError, ValueError):
                continue
        return len(text)

    def flush(self):
        for stream in (self._stream, self._console):
            if stream is None:
                continue
            try:
                stream.flush()
            except (OSError, ValueError):
                pass

    # The MCP stdio client hands this object to subprocess as the child's stderr, so it
    # must behave like a real stream handle.
    def fileno(self):
        return self._stream.fileno()

    def isatty(self):
        return False

    def writable(self):
        return True

    def __getattr__(self, name):
        return getattr(object.__getattribute__(self, "_stream"), name)


def _install_diagnostics() -> None:
    """Route stderr into the existing desktop log directory.

    The desktop launches this bridge with the windowless interpreter, where stderr is
    absent. Writing to the host's own log directory keeps the traceback and the MCP
    server output available without opening a console window.
    """
    console = sys.stderr
    targets = []
    override = os.environ.get("MYRMEON_DESKTOP_LOG_DIR")
    if override:
        targets.append(Path(override))
    if os.environ.get("LOCALAPPDATA"):
        targets.append(Path(os.environ["LOCALAPPDATA"]) / "com.myrmeon.desktop" / "logs")
    if os.environ.get("MYRMEON_DESKTOP_STATE"):
        targets.append(Path(os.environ["MYRMEON_DESKTOP_STATE"]) / "logs")
    targets.append(Path.home() / ".myrmeon" / "logs")
    for directory in targets:
        try:
            directory.mkdir(parents=True, exist_ok=True)
            stream = open(directory / "bridge.log", "a", encoding="utf-8",
                          errors="replace", buffering=1)
        except OSError:
            continue
        sys.stderr = _DiagnosticLog(stream, console)
        return


_install_diagnostics()

from myrmeon_mcp_ledger import atomic_write_text, backtest_presentation, canonical_json, file_lock, sha256_text  # noqa: E402  (needs sys.path)


def safe(value):
    """Keep JS numbers exact: only |n| > 2^53 becomes a decimal string."""
    if isinstance(value, bool):
        return value
    if isinstance(value, int):
        return str(value) if abs(value) > 9_007_199_254_740_991 else value
    if isinstance(value, float):
        return value
    if isinstance(value, dict):
        return {str(key): safe(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [safe(item) for item in value]
    return value


def dataclass_tree(value):
    from dataclasses import asdict, is_dataclass
    return asdict(value) if is_dataclass(value) else value


def capture_roots():
    from market_capture import configured_roots
    return configured_roots()


def capture_index():
    from market_capture import discover
    captures, warnings = discover()
    return {capture.key: capture for capture in captures}, warnings


def capture_summary(capture):
    data = capture.data
    return {
        "key": capture.key,
        "capture_id": capture.id,
        "venue": data.get("venue"),
        "instrument": data.get("instrument"),
        "feed": data.get("feed"),
        "phase": data.get("phase"),
        "status": capture.status(),
        "verified": bool(capture.verified),
        "data_ready": data.get("data_ready"),
        "counter_source": data.get("counter_source"),
        "execution_ok": data.get("execution_ok"),
        "dataset_quality": data.get("dataset_quality"),
        "started_at_ns": data.get("started_at_ns"),
        "ended_at_ns": data.get("ended_at_ns"),
        "last_market_at_ns": data.get("last_market_at_ns"),
        "individual_trades": capture.individual_trades,
        "aggregate_trades": capture.aggregate_trades,
        "book_records": capture.book_records,
        "quotes": capture.channels.get("QUOTE"),
        "source_gaps": data.get("source_gaps"),
        "reconnects": data.get("reconnects"),
        "error": data.get("error"),
    }


def captures_list(params):
    """Page over stable capture keys and reject mixed catalog revisions."""
    offset = params.get("offset", 0)
    if type(offset) is not int or offset < 0 or set(params) - {"offset", "revision"}:
        raise BridgeFault("PARAMS_INVALID")
    captures, warnings = capture_index()
    keys = sorted(captures)
    revision = hashlib.sha256(json.dumps(keys, separators=(",", ":")).encode()).hexdigest()
    if offset and (params.get("revision") != revision or offset >= len(keys)):
        raise BridgeFault("CAPTURE_LIST_CHANGED")
    end = offset + 100
    return {"captures": [capture_summary(captures[key]) for key in keys[offset:end]],
            "warnings": warnings[:20], "revision": revision,
            "next_offset": end if end < len(keys) else None}


def captures_history(params):
    key = params.get("key")
    if not isinstance(key, str):
        raise BridgeFault("CAPTURE_KEY_REQUIRED")
    captures, _ = capture_index()
    capture = captures.get(key)
    if capture is None:
        raise BridgeFault("CAPTURE_NOT_FOUND")
    if not capture.verified:
        raise BridgeFault("CAPTURE_NOT_VERIFIED")
    channel = params.get("channel")
    if channel not in (None, "INDIVIDUAL_TRADE", "TRADE"):
        raise BridgeFault("TRADE_CHANNEL_REQUIRED")
    step = params.get("step_ms")
    if step is not None and (type(step) is not int or not 1000 <= step <= 86_400_000):
        raise BridgeFault("INVALID_INTERVAL")
    from market_capture import read_history
    history = read_history(capture, limit=200, chart_channel=channel, step=step)
    series = history.get("market_series")
    return {
        "capture_id": history["capture_id"],
        "raw_session": history["raw_session"],
        "content_sha256": history["content_sha256"],
        "records": history["records"],
        "channels": history["channels"],
        "chart_channel": history["chart_channel"],
        "preview_rows": len(history["rows"]),
        "rows": history["rows"][:200],
        "chart_error": history.get("chart_error"),
        "empty_reason": history.get("empty_reason"),
        "market_series": safe(dataclass_tree(series)) if series else None,
        "quality": safe(history.get("quality")),
    }


def researcher():
    import backtest_client
    return backtest_client


# --- D2: explicit backtest submission with a durable outbox -----------------
# The bridge owns command ids. A renderer cannot mint, reuse or retry one, and
# an uncertain effect is never resubmitted automatically.

UNRESOLVED = ("PENDING", "UNKNOWN")
TASK_ID = re.compile(r"task-[0-9a-f]{24}\Z")
COMMAND_ID = re.compile(r"desk-[0-9a-f]{32}\Z")


class BridgeFault(Exception):
    def __init__(self, code, detail=""):
        super().__init__(code)
        self.code, self.detail = code, str(detail)[:300]


def outbox_root():
    configured = os.environ.get("MYRMEON_DESKTOP_STATE")
    base = Path(configured) if configured else Path(
        os.environ.get("LOCALAPPDATA") or (Path.home() / "AppData/Local")) / "Myrmeon" / "desktop"
    return base / "outbox"


def outbox_lock():
    root = outbox_root()
    root.mkdir(parents=True, exist_ok=True)
    return file_lock(root / ".receipts.lock")


def outbox_write(record):
    path = outbox_root() / f"{record['command_id']}.json"
    atomic_write_text(path, canonical_json(record))
    return record


def outbox_read(command):
    if not isinstance(command, str) or not COMMAND_ID.fullmatch(command):
        raise BridgeFault("COMMAND_ID_INVALID")
    path = outbox_root() / f"{command}.json"
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError as error:
        raise BridgeFault("COMMAND_NOT_FOUND") from error
    except ValueError as error:
        raise BridgeFault("COMMAND_RECORD_INVALID") from error
    if not isinstance(record, dict) or record.get("command_id") != command:
        raise BridgeFault("COMMAND_RECORD_INVALID")
    return record


def outbox_finish(command, state, *, task_id=None, error=None, detail=None):
    # A parallel lookup can already have proved the outcome while submit waited.
    with outbox_lock():
        record = outbox_read(command)
        if record.get("state") in UNRESOLVED:
            record.update(state=state, task_id=task_id, error=error, detail=detail)
            outbox_write(record)
        return record


def submission_shape(value):
    """Strict projection of prepare_example output; nothing renderer-invented."""
    if not isinstance(value, dict):
        raise BridgeFault("SUBMIT_INVALID", "submit object required")
    allowed = {"strategy_ref", "target_id", "datasets", "initial_capital", "window", "send_delay_ns"}
    extra = sorted(set(value) - allowed)
    if extra or value.get("strategy_ref") is None:
        raise BridgeFault("SUBMIT_INVALID", "extra keys: " + ",".join(extra))
    reference = value.get("strategy_ref")
    if not isinstance(reference, str) or not re.fullmatch(r"[0-9a-f]{64}", reference):
        raise BridgeFault("SUBMIT_INVALID", f"strategy_ref {type(reference).__name__}")
    target = value.get("target_id")
    if not isinstance(target, str) or not re.fullmatch(r"[A-Za-z0-9._:-]{1,64}", target):
        raise BridgeFault("SUBMIT_INVALID", f"target_id {type(target).__name__}")
    capital = value.get("initial_capital")
    if not isinstance(capital, str) or not re.fullmatch(r"[0-9]{1,12}(?:\.[0-9]{1,12})?", capital):
        raise BridgeFault("SUBMIT_INVALID", f"capital {type(capital).__name__}")
    window = value.get("window")
    if not isinstance(window, dict) or set(window) - {"warmup_start_ns"} != {"start_ns", "end_ns"}:
        raise BridgeFault("SUBMIT_INVALID", f"window {type(window).__name__}")

    def nanoseconds(raw, field):
        """Across the JS boundary ns are decimal strings; internally they are ints."""
        if type(raw) is int and raw >= 0:
            return raw
        if isinstance(raw, str) and re.fullmatch(r"[0-9]{1,20}", raw):
            return int(raw)
        raise BridgeFault("SUBMIT_INVALID", f"{field} must be an integer or decimal string")

    start_ns = nanoseconds(window.get("start_ns"), "start_ns")
    end_ns = nanoseconds(window.get("end_ns"), "end_ns")
    if start_ns > end_ns:
        raise BridgeFault("SUBMIT_INVALID", "window start must precede or equal end")
    datasets = value.get("datasets")
    if not isinstance(datasets, list) or not 1 <= len(datasets) <= 16:
        raise BridgeFault("SUBMIT_INVALID", f"datasets {type(datasets).__name__}")
    for row in datasets:
        if not isinstance(row, dict) or set(row) != {"dataset_id", "alias", "sha256"}:
            raise BridgeFault("SUBMIT_INVALID", "dataset row keys")
        if not all(isinstance(row[key], str) and row[key] for key in row):
            raise BridgeFault("SUBMIT_INVALID", "dataset row values")
        if not re.fullmatch(r"[0-9a-f]{64}", row["sha256"]):
            raise BridgeFault("SUBMIT_INVALID", "dataset sha256")
    result = {key: value[key] for key in allowed if key in value}
    result["window"] = {"start_ns": start_ns, "end_ns": end_ns}
    if "warmup_start_ns" in window:
        warmup = nanoseconds(window["warmup_start_ns"], "warmup_start_ns")
        if warmup > start_ns:
            raise BridgeFault("SUBMIT_INVALID", "warmup must precede or equal start")
        result["window"]["warmup_start_ns"] = warmup
    if "send_delay_ns" in value:
        result["send_delay_ns"] = nanoseconds(value["send_delay_ns"], "send_delay_ns")
    return result


def research_prepare_example(_params):
    client = researcher()
    prepared = client.request("prepare_backtest_example", timeout=120)
    return {"provenance": prepared.get("provenance"),
            "submit": submission_shape(prepared.get("submit"))}


def research_reserve(params):
    if set(params) != {"submit"}:
        raise BridgeFault("SUBMIT_INVALID")
    submit = submission_shape(params.get("submit"))
    command = "desk-" + uuid4().hex
    record = {"schema": "myrmeon-desktop-outbox/1", "command_id": command,
              "created_at_ns": time.time_ns(), "payload_sha256": sha256_text(canonical_json(submit)),
              "state": "RESERVED", "task_id": None, "error": None, "detail": None}
    with outbox_lock():
        if (outbox_root() / f"{command}.json").exists():
            raise BridgeFault("COMMAND_ID_CONFLICT")
        return outbox_write(record)


def _matching_task(task, command):
    return (isinstance(task, dict) and task.get("task_type") == "BACKTEST"
            and task.get("command_id") == command
            and isinstance(task.get("task_id"), str) and TASK_ID.fullmatch(task["task_id"]))


def research_submit(params):
    if set(params) != {"submit", "command_id"}:
        raise BridgeFault("SUBMIT_INVALID")
    submit = submission_shape(params["submit"])
    command = params["command_id"]
    with outbox_lock():
        record = outbox_read(command)
        if record.get("payload_sha256") != sha256_text(canonical_json(submit)):
            raise BridgeFault("COMMAND_PAYLOAD_MISMATCH")
        if record.get("state") != "RESERVED":
            return record
        record["state"] = "PENDING"
        outbox_write(record)
    # Never hold a receipt lock over MCP. Once claimed, only lookup is safe.
    try:
        reply = researcher().submit({**submit, "command_id": command})
    except Exception as error:
        # The client strips receipt identity from errors, including validation errors.
        return outbox_finish(command, "UNKNOWN", error=str(getattr(error, "code", type(error).__name__))[:64],
                             detail=str(getattr(error, "detail", error))[:300])
    if (isinstance(reply, dict) and reply.get("ok") is True and reply.get("command_id") == command
            and _matching_task(reply.get("task"), command)):
        return outbox_finish(command, "ACCEPTED", task_id=reply["task"]["task_id"])
    return outbox_finish(command, "UNKNOWN", error="MCP_REPLY_INVALID")


def research_cancel(params):
    task_id = params.get("task_id")
    if set(params) != {"task_id"} or not isinstance(task_id, str) or not TASK_ID.fullmatch(task_id):
        raise BridgeFault("TASK_ID_REQUIRED")
    # One immutable cancellation per task. A lost reply or a reopened window
    # uses the original command, never a new attempt to stop a process.
    command = "desk-" + hashlib.sha256(("cancel_backtest/" + task_id).encode()).hexdigest()[:32]
    client = researcher()
    try:
        result = client.request("cancel_backtest", {"task_id": task_id, "command_id": command}, timeout=12)
    except client.BacktestError as error:
        raise BridgeFault(error.code) from error
    task = result.get("task") if isinstance(result, dict) else None
    if (not isinstance(task, dict) or task.get("task_type") != "BACKTEST" or task.get("task_id") != task_id
            or result.get("command_id") != command or result.get("ok") is not True
            or result.get("effect_kind") != "BACKTEST_CANCEL"
            or result.get("effect_state") != "CANCELLATION_REQUESTED"):
        raise BridgeFault("MCP_REPLY_INVALID")
    # The receipt confirms only the request. Poll get_task for the outcome.
    return {"task_id": task_id, "requested": True}


def research_activity(params):
    command = params.get("command_id")
    with outbox_lock():
        record = outbox_read(command)
        if record.get("state") == "RESERVED":
            # Lookup after a lost dispatch closes the unused handle atomically.
            # A delayed IPC call can no longer send after we report UNSENT.
            record["state"] = "UNSENT"
            return outbox_write(record)
        if record.get("state") not in UNRESOLVED:
            return record
    client = researcher()
    try:
        result = client.request("get_local_activity", {"command_id": command}, timeout=12)
        receipt = result.get("backtest_receipt") or {}
        if receipt.get("tool") == "submit_backtest" and receipt.get("command_id") == command:
            task_id = receipt.get("task_id")
            if receipt.get("ok") is True and isinstance(task_id, str) and TASK_ID.fullmatch(task_id):
                return outbox_finish(command, "ACCEPTED", task_id=task_id)
            if receipt.get("ok") is False and not task_id and receipt.get("rejected_before_task") is True:
                return outbox_finish(command, "REJECTED",
                                     error=str(receipt.get("error") or receipt.get("effect_state") or "REJECTED"),
                                     detail=str(receipt.get("detail") or "")[:300])
        # A task can survive an interrupted receipt commit. Activity summaries
        # omit command_id, so verify the full task before accepting a candidate.
        for row in result.get("tasks", []):
            task_id = row.get("task_id")
            if (row.get("task_type") == "BACKTEST" and isinstance(task_id, str)
                    and TASK_ID.fullmatch(task_id)):
                task = client.get_task(task_id)
                if _matching_task(task, command) and task["task_id"] == task_id:
                    return outbox_finish(command, "ACCEPTED", task_id=task_id)
    except client.BacktestError as error:
        record.update(error=error.code, detail=(error.detail or "")[:300])
    return record


def research_datasets(params):
    offset, limit, query = params.get("offset", 0), params.get("limit", 50), params.get("query", "")
    if (set(params) - {"offset", "limit", "query"} or type(offset) is not int or not 0 <= offset <= 0xffffffff
            or type(limit) is not int or not 1 <= limit <= 200 or not isinstance(query, str) or len(query) > 160):
        raise BridgeFault("PARAMS_INVALID")
    catalog = researcher().request("list_datasets", {})
    if not isinstance(catalog, dict) or not isinstance(catalog.get("datasets"), list):
        raise BridgeFault("DATASET_CATALOG_INVALID")
    terms = query.casefold().split()
    rows, total = [], 0
    # Keep the source catalog order. Search before paging and return only desktop metadata.
    for row in catalog["datasets"]:
        if not isinstance(row, dict) or not isinstance(row.get("dataset_id"), str) or not row["dataset_id"]:
            raise BridgeFault("DATASET_CATALOG_INVALID")
        binding = row.get("binding", {})
        if not isinstance(binding, dict):
            raise BridgeFault("DATASET_CATALOG_INVALID")
        entry = {key: row.get(key) for key in ("dataset_id", "label", "format", "provenance", "availability", "sha256")}
        entry.update({key: binding.get(key) for key in ("channel", "venue", "product", "instrument", "alias")})
        if any(value is not None and not isinstance(value, str) for value in entry.values()):
            raise BridgeFault("DATASET_CATALOG_INVALID")
        if terms:
            text = " ".join(value for value in entry.values() if value).casefold()
            if not all(term in text for term in terms):
                continue
        if offset <= total < offset + limit:
            rows.append(entry)
        total += 1
    return {"datasets": rows, "total": total, "offset": offset, "limit": limit}


DATASET_FORMATS = ("SYNTHETIC_SPOT_BOOK_JSONL", "SYNTHETIC_SPOT_OBSERVATION_JSONL",
                   "NORMALIZED_MARKET_EVENT_JSONL", "NORMALIZED_MARKET_EVENT_PARQUET",
                   "BINANCE_TRADES_ZIP", "BINANCE_AGG_TRADES_ZIP")
MAX_UPLOAD = 512 * 1024
IDENTIFIER = re.compile(r"[A-Za-z0-9._:-]{1,64}\Z")


def research_dataset_register(params):
    dataset_id = params.get("dataset_id")
    if not isinstance(dataset_id, str) or not IDENTIFIER.fullmatch(dataset_id):
        raise BridgeFault("DATASET_ID_INVALID")
    label = params.get("label")
    if not isinstance(label, str) or not 1 <= len(label) <= 160:
        raise BridgeFault("DATASET_LABEL_INVALID")
    format_name = params.get("format")
    if format_name not in DATASET_FORMATS:
        raise BridgeFault("DATASET_FORMAT_INVALID")
    provenance = params.get("provenance")
    rules = params.get("rules_version")
    if not isinstance(provenance, str) or not 1 <= len(provenance) <= 120:
        raise BridgeFault("PROVENANCE_INVALID")
    if not isinstance(rules, str) or not 1 <= len(rules) <= 120:
        raise BridgeFault("RULES_VERSION_INVALID")
    binding = params.get("binding")
    if not isinstance(binding, dict) or binding.get("schema") != "myrmeon-source-binding/1":
        raise BridgeFault("BINDING_INVALID")
    content = params.get("content_base64")
    if not isinstance(content, str) or not content:
        raise BridgeFault("CONTENT_REQUIRED")
    try:
        raw = base64.b64decode(content, validate=True)
    except Exception as error:
        raise BridgeFault("CONTENT_INVALID", str(error)) from error
    if not 0 < len(raw) <= MAX_UPLOAD:
        raise BridgeFault("CONTENT_SIZE_INVALID", "1..524288 bytes")
    client = researcher()
    registered = client.request("register_backtest_dataset", {
        "dataset_id": dataset_id, "label": label, "binding": binding, "format": format_name,
        "provenance": provenance, "rules_version": rules, "content_base64": content}, timeout=120)
    if registered.get("dataset_id") != dataset_id or registered.get("sha256") != hashlib.sha256(raw).hexdigest():
        raise BridgeFault("DATASET_IDENTITY_MISMATCH")
    return {"dataset_id": dataset_id, "sha256": registered["sha256"]}


def research_strategies(_params):
    client = researcher()
    catalog = client.request("list_backtest_versions", {})
    rows = []
    # Preserve exact references and complete groups. Desktop pages strategies after grouping.
    for row in catalog.get("versions", []):
        bindings = row.get("source_bindings") or []
        entry = {key: row.get(key) for key in
                 ("strategy_id", "strategy_version", "strategy_ref", "manifest_digest",
                  "validation_digest", "creator", "created_at_ns", "origin",
                  "registered_at_ns", "latest_registration")}
        entry["product"] = (row.get("execution_scope") or {}).get("product")
        entry["source_alias"] = bindings[0].get("alias") if len(bindings) == 1 else None
        rows.append(entry)
    return {"strategies": rows}


def research_strategy_compose(params):
    definition = params.get("definition")
    if not isinstance(definition, dict):
        raise BridgeFault("STRATEGY_DEFINITION_INVALID")
    encoded = json.dumps(definition, ensure_ascii=False)
    if len(encoded.encode("utf-8")) > 262_144:
        raise BridgeFault("STRATEGY_DEFINITION_TOO_LARGE")
    client = researcher()
    result = client.request("compose_strategy", definition, timeout=120)
    if result.get("ok") is not True:
        raise BridgeFault("STRATEGY_VALIDATION_FAILED",
                          json.dumps(result.get("errors", result), ensure_ascii=False)[:400])
    return {"strategy_id": definition.get("strategy_id"),
            "strategy_version": definition.get("strategy_version"),
            "strategy_ref": sha256_text(canonical_json(result.get("request")))}


def research_targets(_params):
    client = researcher()
    catalog = client.request("list_datasets", {})
    rows = []
    for row in (catalog.get("targets") or [])[:100]:
        scope = row.get("execution_scope") or {}
        rows.append({"target_id": row.get("target_id"), "venue": scope.get("venue"),
                     "product": scope.get("product"), "instrument": scope.get("instrument"),
                     "base": row.get("base"), "quote": row.get("quote")})
    return {"targets": rows}


def research_target_register(params):
    target_id = params.get("target_id")
    if not isinstance(target_id, str) or not IDENTIFIER.fullmatch(target_id):
        raise BridgeFault("TARGET_ID_INVALID")
    scope = params.get("execution_scope")
    if not isinstance(scope, dict) or scope.get("product") not in ("SPOT", "PREDICTION_CLAIM"):
        raise BridgeFault("TARGET_SCOPE_INVALID")
    venue, instrument = scope.get("venue"), scope.get("instrument")
    if not isinstance(venue, str) or not IDENTIFIER.fullmatch(venue):
        raise BridgeFault("TARGET_SCOPE_INVALID")
    if not isinstance(instrument, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", instrument):
        raise BridgeFault("TARGET_SCOPE_INVALID")
    base, quote = params.get("base"), params.get("quote")
    if scope["product"] == "PREDICTION_CLAIM" and (venue, base, quote) != ("polymarket", instrument, "pUSD"):
        raise BridgeFault("TARGET_ASSETS_INVALID")
    if not all(isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", value) for value in (base, quote)):
        raise BridgeFault("TARGET_ASSETS_INVALID")
    capital = params.get("capital")
    if not isinstance(capital, str) or not re.fullmatch(r"[0-9]{1,12}(?:\.[0-9]{1,12})?", capital) or float(capital) <= 0:
        raise BridgeFault("TARGET_CAPITAL_INVALID")
    fee = params.get("fee_bps")
    if type(fee) is not int or not 0 <= fee <= 10_000:
        raise BridgeFault("TARGET_FEE_INVALID")
    client = researcher()
    options = {}
    settlement = params.get("prediction_settlement")
    if settlement is not None:
        if not isinstance(settlement, dict) or not re.fullmatch("[0-9]{1,19}", str(settlement.get("available_at_ns"))):
            raise BridgeFault("PREDICTION_SETTLEMENT_INVALID")
        options["prediction_settlement"] = {**settlement, "available_at_ns": int(settlement["available_at_ns"])}
    registered = client.request("register_backtest_target", {
        "target_id": target_id,
        "execution_scope": {"venue": venue, "product": scope["product"], "instrument": instrument},
        "base": base, "quote": quote, "capital": capital, "fee_bps": fee, **options}, timeout=120)
    return {"target_id": registered.get("target_id")}


def research_pending(params):
    after = params.get("after")
    if after is not None and (not isinstance(after, str) or not COMMAND_ID.fullmatch(after)):
        raise BridgeFault("CURSOR_INVALID")
    from concurrent.futures import ThreadPoolExecutor

    def read(command):
        try:
            return outbox_read(command)
        except (BridgeFault, OSError):
            return None

    rows = []
    invalid = 0
    commands = sorted(path.stem for path in outbox_root().glob("desk-*.json")
                      if not after or path.stem > after)
    # Legacy receipts have random names. Bound outstanding file reads and
    # preserve key order, even on Windows hosts with slow per-file opens.
    with ThreadPoolExecutor(max_workers=8) as pool:
        for start in range(0, len(commands), 128):
            for record in pool.map(read, commands[start:start + 128]):
                if record is None:
                    invalid += 1
                elif record.get("state") in UNRESOLVED:
                    if len(rows) == 20:
                        return {"pending": rows, "after": rows[-1]["command_id"], "invalid": invalid}
                    rows.append(record)
    return {"pending": rows, "after": None, "invalid": invalid}


def research_experiments(params):
    tools = {"list": "list_research_experiments", "read": "read_research_experiment",
             "record": "record_prediction_books", "segments": "list_prediction_segments",
             "select": "select_prediction_segment",
             "series": "read_interval_series", "study": "read_prediction_study", "events": "read_event_study", "freeze": "freeze_prediction_study", "evaluate": "run_prediction_study"}
    tool = tools.get(params.get("action"))
    args = params.get("input", {})
    if not tool or not isinstance(args, dict):
        raise BridgeFault("INVALID_RESEARCH_ACTION")
    if "before" in args:
        args["before"]["created_at_ns"] = int(args["before"]["created_at_ns"])
    for key in ("start_ns", "end_ns", "signal_ns", "warmup_start_ns", "send_delay_ns", "freshness_ns"):
        if key in args:
            if not re.fullmatch("[0-9]{1,19}", str(args[key])):
                raise BridgeFault("INVALID_WINDOW", key)
            args[key] = int(args[key])
    return safe(researcher().request(tool, args, timeout=120))


def _research_spec(name, package=""):
    import importlib.util

    # Do not search the working directory, user packages or the data root.
    path = ROOT / "tools" / "research" / (name + ".py")
    if path.resolve(strict=True) != path:
        raise ImportError
    spec = importlib.util.spec_from_file_location(f"{package}.{name}" if package else name, path)
    if spec is None or spec.loader is None:
        raise ImportError
    return spec


def _local_market_sdk():
    import importlib.util

    # The MCP state directory belongs to the config tree, not market data.
    data = Path(os.environ.get("MYRMEON_DATA_ROOT", ""))
    if not data.is_absolute():
        raise BridgeFault("LOCAL_MARKETS_NOT_CONFIGURED")

    try:
        spec = _research_spec("myrmeon_markets")
        markets = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(markets)
    except (OSError, RuntimeError, ImportError, SyntaxError):
        raise BridgeFault("LOCAL_MARKETS_UNAVAILABLE") from None
    return markets, data


def _imports_valid(params):
    action = params.get("action")
    receipt = params.get("receipt_sha256")
    if action in ("fields", "trash", "restore") and (
        type(receipt) is not str or not re.fullmatch("[0-9a-f]{64}", receipt)
    ):
        return False
    if action in ("trash", "restore"):
        revision = params.get("expected_revision")
        return (set(params) == {"action", "receipt_sha256", "expected_revision"}
                and type(revision) is int and 1 <= revision <= 9_007_199_254_740_991)
    offset, limit = params.get("offset"), params.get("limit")
    if not (type(offset) is int and 0 <= offset <= 100_000 and type(limit) is int and 1 <= limit <= 50):
        return False
    if action == "fields":
        return set(params) == {"action", "receipt_sha256", "offset", "limit"}
    query = params.get("query")
    return (action == "list" and set(params) == {"action", "query", "trashed", "offset", "limit"}
            and type(params["trashed"]) is bool and type(query) is str and len(query) <= 128)


def market_imports(params):
    """Use only the selected program's import register and its archive dependency."""
    import importlib.util
    from types import ModuleType

    if not _imports_valid(params):
        raise BridgeFault("PARAMS_INVALID")
    # A private package with no search path allows just the pinned sibling import.
    package = ModuleType("_market_imports_" + uuid4().hex)
    package.__path__ = []
    loaded = [package.__name__]
    sys.modules[package.__name__] = package
    changed = ()
    try:
        root = Path(os.environ.get("MYRMEON_DATA_ROOT", "")) / "markets" / "imports"
        if not root.is_absolute() or root.resolve() != root:
            raise ValueError
        for name in ("myrmeon_source_archive", "myrmeon_data_catalog"):
            spec = _research_spec(name, package.__name__)
            module = importlib.util.module_from_spec(spec)
            loaded.append(spec.name)
            sys.modules[spec.name] = module
            setattr(package, name, module)
            spec.loader.exec_module(module)
        sdk = package.myrmeon_data_catalog
        changed = sdk.ImportChanged
        result = sdk.manage_imports(root, params)
        if params["action"] == "list" and not params["trashed"]:
            markets, data = _local_market_sdk()
            markets.enrich_imports(sdk, data, result["items"], program=ROOT)
        return result
    except changed:
        raise BridgeFault("IMPORT_CHANGED") from None
    except Exception:
        raise BridgeFault("IMPORTS_UNAVAILABLE") from None
    finally:
        for name in reversed(loaded):
            sys.modules.pop(name, None)


def market_overview(params):
    """Market discovery never refreshes credentials, drives a recovery or writes a grant."""
    markets, data = _local_market_sdk()
    try:
        markets.market_selection(params)
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None
    rows = None
    try:
        result = personal_accounts({})
        if result.get("schema") == "myrmeon-personal-accounts/1" and isinstance(result.get("accounts"), list):
            rows = result["accounts"]
    except Exception:
        # Private account diagnostics are not public market metadata.
        pass
    try:
        return markets.market_overview(program_root=ROOT, data_root=data, paper=True, account_rows=rows, selection=params,
                                       accounts_error="ACCOUNTS_UNAVAILABLE" if rows is None else None)
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None


def capture_trash(params):
    if params != {}:
        raise BridgeFault("PARAMS_INVALID")
    markets, data = _local_market_sdk()
    try:
        return markets.desktop_capture_archive(data)
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None


def capture_manage(params):
    if not isinstance(params, dict) or set(params) != {"action", "key", "capture_id", "revision"}:
        raise BridgeFault("PARAMS_INVALID")
    markets, data = _local_market_sdk()
    try:
        return markets.desktop_capture_archive(data, params)
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None


def market_subscription(params):
    """Public operator action only. No account lookup, trading Service or grant."""
    markets, data = _local_market_sdk()
    try:
        return markets.market_subscription(program_root=ROOT, data_root=data, request=params)
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None


def research_local_markets(params):
    """Read the selected program's synthetic catalog without any account client."""
    expected = params.get("expected_sha256")
    if set(params) - {"expected_sha256"} or (
        "expected_sha256" in params and (not isinstance(expected, str) or not re.fullmatch("[0-9a-f]{64}", expected))
    ):
        raise BridgeFault("PARAMS_INVALID")
    markets, data = _local_market_sdk()
    try:
        return markets.local_market_capabilities(
            program_root=ROOT, data_root=data, paper=True, expected_sha256=expected,
        )
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None


def _local_study_summary(market, operation, report, opening_quote=None):
    """Project only validated scalar values. Native reports contain private strategy state."""
    from decimal import Decimal, localcontext

    def require(valid):
        if not valid:
            raise BridgeFault("LOCAL_MARKETS_UNAVAILABLE")

    def number(value):
        # Native fixed-point values have eight decimal places and a signed 128-bit bound.
        require(isinstance(value, str) and re.fullmatch(r"-?(?:0|[1-9][0-9]{0,30})(?:\.[0-9]{1,8})?", value))
        return value

    def timestamp(value):
        require(type(value) is int and 0 <= value <= 2**63 - 1)
        return value

    cash = market["model"] == "cash-spot/1"
    require(cash or market["model"] in ("cash-security/1", "cash-fx/1"))
    require(cash == (market["native"] is not None))
    base, quote = market["base"], market["quote"]
    require(base != quote and re.fullmatch(r"[a-zA-Z0-9._:/-]{1,128}", quote))
    at = timestamp(int(market["as_of_ns"]))
    require(str(at) == market["as_of_ns"] and re.fullmatch("[0-9a-f]{64}", market["terms_sha256"]))
    observe = operation == "OBSERVE"
    digest = report["input_sha256" if observe or cash else "input"]
    require(isinstance(digest, str) and re.fullmatch("[0-9a-f]{64}", digest))
    if observe or not cash:
        require(timestamp(report["as_of_ns"]) == at)
    if observe or cash:
        require(report["rules_digest" if cash and observe else "terms_sha256"] == market["terms_sha256"])
    summary = dict(market_id=market["id"], operation=operation, status="FRESH", quote=quote,
                   samples=None, spread=None, ema_fast=None, ema_slow=None, trades=None,
                   fees=None, equity=None, pnl=None, pending=None)
    if observe:
        require(report["effective_operations"] == ["OBSERVE"])
        rows = report["observations"]
        require(isinstance(rows, list) and rows)
        last = rows[-1]
        summary["samples"] = len(rows)
        if cash:
            require(report["schema"] == "local-depth-observation/1")
            terms = report["terms"]
            require(all(terms[k] == market[k] for k in ("venue", "listing", "native", "model", "base", "quote")))
            require(report["binding"]["instrument"] == market["listing"]
                    and report["binding"]["venue"] == market["venue"])
            require(timestamp(last["available_at_ns"]) <= at)
            summary["spread"] = number(last["spread"])
        else:
            require(report["schema"] == "local-session-observation/1" and report["status"] == "FRESH")
            require(timestamp(last["visible_ns"]) <= at and last["samples"] == len(rows))
            summary.update(ema_fast=number(last["ema_fast"]), ema_slow=number(last["ema_slow"]))
        return summary

    book = report["portfolio"]
    summary["status"] = report["status"]
    if cash:
        require(report["schema"] == "local-cash-result/3" and report["mode"] == "BACKTEST"
                and report["model"] == "local-spot-quote-ioc/1" and report["status"] == "COMPLETE")
        descriptor = report["checkpoint"]["state"]["config"]["descriptor"]
        require(descriptor["mode"] == "BACKTEST" and descriptor["instrument"] == market["listing"]
                and descriptor["venue"] == market["venue"])
        require((book["base_asset"], book["quote_asset"]) == (base, quote))
        require(type(report["trades"]) is int and 0 <= report["trades"] < 2**53)
        if report["journal"]:
            require(timestamp(report["journal"][-1]["logical_time"]["ticks_ns"]) <= at)
        summary.update(trades=report["trades"], fees=number(book["fees"]),
                       equity=number(book["equity"]), pnl=number(book["pnl"]))
    else:
        require(report["schema"] == "local-covered-program-result/2" and report["status"] in ("COMPLETE", "PENDING"))
        require(book["currency"] == quote and type(book["omitted"]) is int and book["omitted"] >= 0)
        require(isinstance(book["lines"], list))
        missing = sum(line["value"] is None for line in book["lines"])
        require(missing == book["omitted"] and (book["total"] is None) == bool(missing))
        require(report["workers"] and all(w["listing"] == market["listing"] for w in report["workers"]))
        require(all(line["asset"] in (base, quote) for line in book["lines"]))
        fills, pending = report["fills"], report["pending"]
        require(isinstance(fills, list) and isinstance(pending, list))
        orders = report["orders"]
        require(isinstance(orders, list))
        queued = 0
        seen = set()
        for order in orders:
            require(isinstance(order["id"], str) and order["id"] and order["id"] not in seen)
            seen.add(order["id"])
            require(order["listing"] == market["listing"] and timestamp(order["submitted_ns"]) <= at)
            require(order["status"] in ("QUEUED", "INSUFFICIENT", "FROZEN", "INELIGIBLE",
                                         "CANCELLED", "ZERO", "PARTIAL", "FILLED"))
            if order["status"] == "QUEUED":
                require(timestamp(order["arrival_ns"]) > at)
                queued += 1
        require(bool(pending or queued) == (report["status"] == "PENDING"))
        if queued:
            summary["queued"] = queued
        if missing:
            summary["omitted"] = missing
        require(all({entry["pay"], entry["receive"]} == {base, quote} for entry in pending))
        with localcontext() as context:
            context.prec = 64
            fees = Decimal(0)
            for fill in fills:
                require(fill["venue"] == market["venue"] and fill["listing"] == market["listing"]
                        and timestamp(fill["traded_ns"]) <= at)
                fees += Decimal(number(fill["fee"]))
            summary.update(trades=len(fills), pending=len(pending),
                           fees=format(fees.normalize(), "f") if fees else "0")
            if not missing:
                equity = Decimal(number(book["total"]))
                require(sum((Decimal(number(line["value"])) for line in book["lines"]), Decimal(0)) == equity)
                summary["equity"] = book["total"]
                if opening_quote is not None:
                    opening = Decimal(number(opening_quote))
                    require(opening > 0)
                    # The closed portfolio already includes both pending legs
                    # and all paid charges. Do not subtract fees a second time.
                    pnl = equity - opening
                    summary["pnl"] = number(format(pnl.normalize(), "f")) if pnl else "0"
    return summary


def research_local_study(params):
    """Recheck a pinned selection before a single, nonpersistent Replay invocation."""
    if set(params) != {"market_id", "operation", "expected_sha256"}:
        raise BridgeFault("PARAMS_INVALID")
    mid, operation, pin = params["market_id"], params["operation"], params["expected_sha256"]
    if (not isinstance(mid, str) or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,127}", mid)
            or ":/" in mid or any(part in ("", ".", "..") for part in mid.split("/"))
            or operation not in ("OBSERVE", "BACKTEST")
            or not isinstance(pin, str) or not re.fullmatch("[0-9a-f]{64}", pin)):
        raise BridgeFault("PARAMS_INVALID")
    markets, data = _local_market_sdk()
    options = dict(program_root=ROOT, data_root=data, paper=True, expected_sha256=pin)
    try:
        catalog = markets.local_market_capabilities(**options)
        if catalog["capabilities_sha256"] != pin:
            raise BridgeFault("LOCAL_MARKETS_STALE")
        matches = [m for m in catalog["markets"] if m["id"] == mid]
        if (len(matches) != 1 or matches[0]["status"] != "FRESH"
                or matches[0]["operations"][operation]["ready"] is not True):
            raise BridgeFault("LOCAL_MARKETS_INVALID")
        result = markets.run_local_market(**options, market_id=mid, operation=operation)
        opening = None
        if operation == "BACKTEST" and matches[0]["model"] in ("cash-security/1", "cash-fx/1"):
            opening = markets.local_opening_quote(data_root=data, catalog_sha256=catalog["catalog_sha256"],
                                                  market_id=mid, quote=matches[0]["quote"])
        summary = _local_study_summary(matches[0], operation, result, opening)
        if operation == "BACKTEST" and matches[0]["model"] in ("cash-security/1", "cash-fx/1"):
            security = matches[0]["model"] == "cash-security/1"
            reconcile = markets.local_security_performance if security else markets.local_fx_performance
            totals = reconcile(
                data_root=data, catalog_sha256=catalog["catalog_sha256"], market_id=mid,
                operation=operation, report=result)["total"]
            if any(totals[k] != summary[k] for k in ("equity", "pnl", "fees")):
                raise BridgeFault("LOCAL_MARKETS_UNAVAILABLE")
            if security:
                for key in ("realized", "pending_sale_pnl", "unrealized", "open_cost", "posted_fees"):
                    summary[key] = totals[key]
        return summary
    except markets.MarketError as exc:
        raise BridgeFault(exc.code) from None
    except (KeyError, TypeError, ValueError, IndexError, ArithmeticError):
        raise BridgeFault("LOCAL_MARKETS_UNAVAILABLE") from None


def research_runs(_params):
    client = researcher()
    query = {"limit": 100}
    if _params.get("strategy_id"):
        query["strategy_id"] = _params["strategy_id"]
    catalog = client.request("list_backtest_runs", query)
    while query.get("strategy_id") and catalog.get("before"):
        if catalog["before"] == query.get("before"):
            raise BridgeFault("INVALID_PAGE_CURSOR")
        query["before"] = catalog["before"]
        page = client.request("list_backtest_runs", query)
        catalog["runs"].extend(page["runs"])
        catalog["before"] = page.get("before")
    return {
        "runs": [{
            "task_id": row.get("task_id"),
            "state": row.get("state"),
            "strategy_id": row.get("strategy_id"),
            "strategy_version": row.get("strategy_version"),
            "created_at_ns": row.get("created_at_ns"),
            **backtest_presentation(row),
        } for row in catalog.get("runs", [])],
    }


def study_outcome(task, report):
    execution = report.get("execution_summary") or {}
    dispositions = {row.get("venue_disposition") for row in report.get("orders_log") or [] if isinstance(row, dict)}
    if dispositions & {"NO_FRESH_EXECUTION_BOOK", "NO_SNAPSHOT_AT_ARRIVAL"}:
        return "MISSING_DATA"
    if (execution.get("orders_with_unknown_venue_outcome") or execution.get("reports_awaiting_visibility")
            or execution.get("orders_awaiting_arrival") or "OUTCOME_UNKNOWN_AFTER_EXECUTION_COVERAGE" in dispositions):
        return "UNKNOWN"
    if (report.get("rejected") or any(r.get("state") == "REJECTED" for r in report.get("orders_log") or []
                                       if isinstance(r, dict))) and report.get("fills") == 0:
        return "REJECTED"
    if task.get("state") != "SUCCEEDED":
        return "UNKNOWN"
    if type(task.get("result_may_be_presented_as_complete")) is not bool:
        return "COVERAGE_UNKNOWN"
    if task.get("result_may_be_presented_as_complete") is not True:
        return "MISSING_DATA" if report.get("fills") == 0 else "INCOMPLETE_COVERAGE"
    if report.get("orders") == 0 and report.get("no_order") and report["no_order"] == report.get("decisions"):
        return "NO_SIGNAL"
    if report.get("fills"):
        return "FILLED"
    return "UNFILLED" if report.get("orders") else "UNKNOWN"


def entry_preview(report):
    """Bound renderer payloads. Match fills by immutable order identity, never by time."""
    items, by_id = [], {}
    for order in report.get("orders_log") or []:
        if not isinstance(order, dict) or not order.get("logical_order_id"):
            continue
        oid = order["logical_order_id"]
        item = {key: order.get(key) for key in (
            "logical_order_id", "instrument", "side", "limit_price", "qty", "buy_budget",
            "filled_qty", "state", "created_at_ns", "arrived_at_ns", "venue_disposition", "report_visible_at_ns"
        )}
        item.update(fills=[], fill_count=0)
        items.append(item)
        by_id[oid] = item
        if len(items) == 100:
            break
    for fill in report.get("fills_log") or []:
        if not isinstance(fill, dict):
            continue
        item = by_id.get(fill.get("logical_order_id"))
        if item is None or (item["instrument"], item["side"]) != (fill.get("instrument"), fill.get("side")):
            continue
        item["fill_count"] += 1
        if len(item["fills"]) < 8:
            item["fills"].append({k: fill.get(k) for k in (
                "at_ns", "visible_at_ns", "qty", "price", "fee", "fee_asset", "native_trade_id"
            )})
    return items


def research_report(params):
    task_id = params.get("task_id")
    if not isinstance(task_id, str) or not task_id.startswith("task-"):
        raise BridgeFault("TASK_ID_REQUIRED")
    step = params.get("step_ms")
    if step is not None and (type(step) is not int or not 1000 <= step <= 86_400_000):
        raise BridgeFault("INVALID_INTERVAL")
    client = researcher()
    task = client.get_task(task_id)
    if task.get("task_type") != "BACKTEST":
        raise BridgeFault("BACKTEST_TASK_REQUIRED")
    task = {**task, **backtest_presentation(task)}
    if task.get("cancel_request") and task.get("state") == "RUNNING":
        try:
            activity = client.request("get_local_activity", {"command_id": task["command_id"]}, timeout=8)
            service = activity.get("backtest_service")
        except (client.BacktestError, KeyError):
            service = None
        task = {**task, "backtest_service": service if service in ("ONLINE", "OFFLINE") else "UNKNOWN"}
    if task.get("state") not in ("SUCCEEDED", "ABORTED", "REFUSED"):
        return {"task": safe(task), "report": None, "series": None}
    report = client.result(task_id)
    window = task.get("research_window") or {}
    series = None
    if isinstance(window.get("start_ns"), int) and isinstance(window.get("end_ns"), int):
        try:
            series = client.replay_candles(report, window, step, detailed=True)
        except client.BacktestError as error:
            report = {**report, "chart_error": error.code}
    return {
        "task": safe(task),
        "report": safe({
            "study_outcome": study_outcome(task, report),
            "entries": entry_preview(report),
            "venue_dispositions": sorted({r["venue_disposition"] for r in report.get("orders_log") or []
                                          if isinstance(r, dict) and r.get("venue_disposition")}),
            "report_sha256": report.get("report_sha256"),
            "execution_scope": report.get("execution_scope"),
            "equity_summary": report.get("equity_summary"),
            "outcome": report.get("outcome"),
            "data_quality": report.get("data_quality"),
            "fees": report.get("fees"),
            "prediction_settlement": report.get("prediction_settlement"),
            "fills": report.get("fills"),
            "orders": report.get("orders"),
            "chart_error": report.get("chart_error"),
        }),
        "series": safe(dataclass_tree(series)) if series else None,
    }




def research_result_summary(params):
    """Generate a native summary only for the exact report and verdict on screen."""
    task_id, digest = params.get("task_id"), params.get("sha256")
    if not isinstance(task_id, str) or not TASK_ID.fullmatch(task_id):
        raise BridgeFault("TASK_ID_REQUIRED")
    if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
        raise BridgeFault("REPORT_HASH_INVALID")
    client = researcher()
    task = client.get_task(task_id)
    if task.get("task_type") != "BACKTEST" or task.get("task_id") != task_id:
        raise BridgeFault("BACKTEST_TASK_REQUIRED")
    presentation = backtest_presentation(task)
    if (task.get("report_sha256") != digest or not presentation["result_verdict"]
            or presentation["result_verdict"] != params.get("verdict")):
        raise BridgeFault("REPORT_REVISION_CHANGED")
    report = client.result(task_id)
    if report.get("report_sha256") != digest:
        raise BridgeFault("REPORT_HASH_MISMATCH")
    summary = {"task_id": task_id, "report_sha256": digest, "state": task.get("state"),
               **presentation, "study_outcome": study_outcome(task, report),
               "orders": report.get("orders"), "fills": report.get("fills")}
    body = json.dumps(summary, indent=2, ensure_ascii=False, allow_nan=False)
    markdown = "# Native backtest summary\n\n" + "\n".join("    " + line for line in body.split("\n")) + "\n"
    return {"id": task_id, "sha256": digest, "markdown": markdown}


# --- Research analysis reports (authored by the Agent, read-only here) --------

REPORTS_DIR_NAME = "research-reports"


def _data_root():
    explicit = os.environ.get("MYRMEON_DATA_ROOT")
    if explicit:
        return Path(explicit).expanduser()
    local = os.environ.get("LOCALAPPDATA")
    if local:
        return Path(local) / "Myrmeon" / "data"
    return Path.home() / ".local" / "share" / "myrmeon"


REPORT_MAX_BYTES = 262_144
_REPORT_DEVICE = re.compile(r"(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³])", re.ASCII | re.I)
_FRONT_MATTER = re.compile(r"\A\ufeff?---[ \t]*\r?\n(.*?)^---[ \t]*(?:\r?\n|\Z)", re.M | re.S)


def _reports_root():
    return _data_root().resolve() / REPORTS_DIR_NAME


def _report_id_valid(name):
    # Match the desktop host: 300 Unicode scalars total, 255 UTF-16 units per Windows component.
    if not isinstance(name, str) or len(name) > 300 or not name.lower().endswith(".md"):
        return False
    for part in name.split("/"):
        if (not part or part.endswith((".", " "))
                or re.search(r'[\x00-\x1f\x7f-\x9f\ud800-\udfff<>:"\\|?*]', part)
                or len(part.encode("utf-16-le")) > 510
                or _REPORT_DEVICE.fullmatch(part.partition(".")[0].rstrip(" "))):
            return False
    return name.rsplit("/", 1)[-1].lower() != ".md"


def _check_report_entry(path):
    info = path.lstat()
    if (stat.S_ISLNK(info.st_mode)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise BridgeFault("REPORT_PATH_INVALID")
    return info


def _read_report(root, report_id, expected=None):
    """Resolve one regular file and bind its metadata, body and digest to one bounded read."""
    if not _report_id_valid(report_id):
        raise BridgeFault("REPORT_ID_INVALID")
    if expected is not None and (not isinstance(expected, str) or not re.fullmatch("[0-9a-f]{64}", expected)):
        raise BridgeFault("REPORT_HASH_INVALID")
    try:
        target = root
        _check_report_entry(root)
        for part in report_id.split("/"):
            target = target / part
            info = _check_report_entry(target)
        if not stat.S_ISREG(info.st_mode) or not target.resolve(strict=True).is_relative_to(root):
            raise BridgeFault("REPORT_PATH_INVALID")
        with target.open("rb") as stream:
            opened = os.fstat(stream.fileno())
            if not os.path.samestat(info, opened):
                raise BridgeFault("REPORT_PATH_INVALID")
            raw = stream.read(REPORT_MAX_BYTES + 1)
        if len(raw) > REPORT_MAX_BYTES:
            raise BridgeFault("REPORT_TOO_LARGE")
        digest = hashlib.sha256(raw).hexdigest()
        if expected is not None and digest != expected:
            raise BridgeFault("REPORT_HASH_MISMATCH")
        document = raw.decode("utf-8")
        if "\0" in document:  # Windows text clipboard terminates at NUL.
            raise BridgeFault("REPORT_UNREADABLE")
    except (FileNotFoundError, NotADirectoryError) as error:
        raise BridgeFault("REPORT_NOT_FOUND") from error
    except (OSError, UnicodeError) as error:
        raise BridgeFault("REPORT_UNREADABLE") from error
    return {"id": report_id, "sha256": digest, "markdown": document, "bytes": len(raw)}, opened.st_mtime_ns


def _report_meta(text):
    header = _FRONT_MATTER.match(text)
    body = text[header.end():].lstrip("\r\n") if header else text
    fields = header.group(1).replace("\r\n", "\n") if header else ""
    meta = {}
    for line in fields.splitlines():
        key, _, value = line.partition(":")
        key = key.strip().lower()
        value = value.strip().strip('"').strip("'")
        if key in {"title", "strategy_id", "strategy_version", "market", "created_at"} and value:
            meta[key] = value[:400]
    match = re.search(r"(?mi)^[ \t]*task_ids[ \t]*:[ \t]*(.*(?:\n[ \t]*-[ \t]+[^\n]+)*)", fields)
    raw_ids = match.group(1) if match else ""
    meta["task_ids"] = list(dict.fromkeys(
        item for value in re.split(r"[,\n]", raw_ids.strip().strip("[]"))
        if TASK_ID.fullmatch(item := value.strip().removeprefix("- ").strip().strip("\"'"))
    ))
    return meta, body


def _report_ids(root, diagnostics):
    pending = [root]
    while pending:
        directory = pending.pop()
        try:
            _check_report_entry(directory)
            entries = sorted(directory.iterdir())
        except FileNotFoundError:
            if directory == root:
                continue
            diagnostics[directory.relative_to(root).as_posix()] = {"code": "REPORT_NOT_FOUND"}
            continue
        except (OSError, BridgeFault) as error:
            if directory == root:
                raise BridgeFault("REPORT_ROOT_UNREADABLE") from error
            diagnostics[directory.relative_to(root).as_posix()] = {"code": getattr(error, "code", "REPORT_UNREADABLE")}
            continue
        for path in entries:
            relative = path.relative_to(root).as_posix()
            try:
                if stat.S_ISDIR(_check_report_entry(path).st_mode):
                    pending.append(path)
                elif path.name.lower().endswith(".md"):
                    yield relative
            except (OSError, BridgeFault) as error:
                diagnostics[relative] = {"code": getattr(error, "code", "REPORT_UNREADABLE")}


def research_reports(params):
    offset, limit = params.get("offset", 0), params.get("limit", 400)
    if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= 400:
        raise BridgeFault("REPORT_PAGE_INVALID")
    strategy, tasks = params.get("strategy_id"), params.get("task_ids", [])
    if ((strategy is not None and (not isinstance(strategy, str) or not strategy))
            or not isinstance(tasks, list) or not all(isinstance(task, str) and TASK_ID.fullmatch(task) for task in tasks)):
        raise BridgeFault("REPORT_FILTER_INVALID")
    task_ids = set(tasks)
    root = _reports_root()
    diagnostics, rows = {}, []
    for relative in _report_ids(root, diagnostics):
        try:
            report, modified = _read_report(root, relative)
        except BridgeFault as error:
            diagnostics[relative] = {"code": error.code}
            continue
        meta, body = _report_meta(report.pop("markdown"))
        if strategy is not None or task_ids:
            if not (strategy and meta.get("strategy_id") == strategy) and task_ids.isdisjoint(meta["task_ids"]):
                continue
        excerpt = ""
        for line in body.splitlines():
            stripped = line.strip().lstrip("#").strip()
            if stripped and not stripped.startswith(("```", "|")):
                excerpt = stripped
                break
        rows.append({
            **report, "title": meta.get("title") or Path(relative).stem,
            "strategy_id": meta.get("strategy_id"), "strategy_version": meta.get("strategy_version"),
            "market": meta.get("market"), "task_ids": meta["task_ids"], "created_at": meta.get("created_at"),
            "modified_at_ns": modified, "excerpt": excerpt[:240],
        })
    rows.sort(key=lambda row: (-row["modified_at_ns"], row["id"]))
    return {"root": root.as_posix(), "reports": rows[offset:offset + limit], "diagnostics": diagnostics,
            "total": len(rows), "offset": offset, "limit": limit}


def research_report_document(params):
    """Read the full UTF-8 source without text-mode newline translation."""
    return _read_report(_reports_root(), params.get("id"), params.get("sha256"))[0]


def research_report_md(params):
    result = research_report_document(params)
    meta, result["markdown"] = _report_meta(result["markdown"])
    result["task_ids"] = meta["task_ids"]
    return result


# --- Read-only lane / run records (Paper and Live) --------------------------
LANE_MODES = {"PAPER", "LIVE"}
LANE_SECTIONS = ("assets", "positions", "orders", "fills", "fees", "risk",
                 "performance", "exceptions", "decisions")
LANE_STATUS_FILES = ("control.json", "status.json", "worker.json", "state.json",
                     "orders.json", "fills.json", "stop.json")


def _lanes_root():
    data_root = _install_data_root()
    return (data_root / "lane").resolve() if data_root else None


def _lane_directory(lane_id):
    root = _lanes_root()
    if root is None or not isinstance(lane_id, str) or not lane_id:
        return None
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", lane_id):
        return None
    candidate = (root / lane_id).resolve()
    if root not in candidate.parents or not candidate.is_dir():
        return None
    return candidate


def _responsibility_snapshot(directory, service, principal):
    """Local read projection only. Stale snapshots cannot assert a clear account."""
    try:
        if not principal or _require_lane_reader() != principal:
            return None
        source = Path(service["status_file"])
        if (not source.is_absolute() or source.is_symlink() or source.resolve().parent != directory.resolve()
                or source.stat().st_size > 2_000_000):
            return None
        status = json.loads(source.read_text(encoding="utf-8-sig"))
        row = status["responsibilities"]
        if row.get("schema") != "myrmeon-responsibilities/1":
            return None
        at = row["as_of_ns"]
        if not isinstance(at, int) or not 0 <= time.time_ns() - at <= 3_000_000_000:
            return {"as_of_ms": at // 1_000_000, "fresh": False}
        allowed = ("sending_stopped", "stop_durable", "orders_state", "economic_state", "unknown_count",
                   "order_count", "position_count", "terminal_missing", "pending_fills", "pending_installations",
                   "reserved", "orders", "positions", "strategy_position_limit", "account_position_limit",
                   "journal_durable", "economic_sequence", "risk", "settlement_pending", "recovery")
        empty = (status.get("mode") == service.get("mode") == "PAPER"
                 and status.get("economic_restore_complete") is True
                 and status.get("unresolved_settlement") is False
                 and status.get("journal_backpressure") is False
                 and all(type(status.get(k)) is int and status[k] == 0 for k in (
                     "journal_received", "journal_durable", "pending_events", "open_orders", "fills"))
                 and all(type(row.get(k)) is int and row[k] == 0 for k in (
                     "economic_sequence", "journal_durable", "position_count", "order_count",
                     "unknown_count", "pending_fills", "pending_installations"))
                 and row.get("orders_state") == row.get("economic_state") == "CLEAR")
        return {**{k: row.get(k) for k in allowed}, "fresh": True, "as_of_ms": at // 1_000_000,
                "empty_paper_history": empty}
    except (OSError, KeyError, AttributeError, ValueError, TypeError, BridgeFault, ImportError):
        return None


def _lane_summary(directory):
    control_path = directory / "control.json"
    if not control_path.is_file():
        return None
    try:
        control = json.loads(control_path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        return None
    if not isinstance(control, dict):
        return None
    if control.get("schema") == "myrmeon-lane/1":
        service = control.get("service") or {}
        domain = service.get("domain") or {}
        allocations = [row.get("strategy") for row in (service.get("allocations") or [])
                       if isinstance(row, dict) and row.get("strategy")]
        managed = [row for row in (control.get("managed_strategies") or []) if isinstance(row, str)]
        mode = control.get("mode")
        principal = control.get("principal")
        generation = control.get("generation")
    elif {"control_addr", "mode", "principal"} <= set(control):
        # Real prepared lane: the runtime control document lives beside the
        # service/reader configs; the lane spec is not stored here.
        service = {}
        domain = {}
        service_path = directory / "service.json"
        if service_path.is_file() and not service_path.is_symlink():
            try:
                service_doc = json.loads(service_path.read_text(encoding="utf-8-sig"))
                domain = (service_doc.get("domain") or {}) if isinstance(service_doc, dict) else {}
                service = service_doc if isinstance(service_doc, dict) else {}
            except (OSError, ValueError):
                service = {}
        allocations = []
        managed = []
        registry_path = directory / "service-status.paper-registry.json"
        if registry_path.is_file() and not registry_path.is_symlink():
            try:
                registry = json.loads(registry_path.read_text(encoding="utf-8-sig"))
                strategies = registry.get("strategies") if isinstance(registry, dict) else None
                if isinstance(strategies, list):
                    for row in strategies:
                        name = row.get("strategy_id") if isinstance(row, dict) else row
                        if isinstance(name, str) and name:
                            managed.append(name)
                elif isinstance(strategies, dict):
                    managed.extend(str(key) for key in strategies)
            except (OSError, ValueError):
                pass
        if not managed:
            management = service.get("strategy_management") if isinstance(service, dict) else None
            if isinstance(management, dict):
                managed = [row for row in (management.get("managed_strategies") or []) if isinstance(row, str)]
        # Live has no Paper strategy_management/registry. Its existing identities are
        # the prepared Worker config and the Service execution authorizations.
        worker_path = directory / "worker.json"
        if worker_path.is_file() and not worker_path.is_symlink():
            try:
                worker = json.loads(worker_path.read_text(encoding="utf-8-sig"))
                if isinstance(worker, dict) and isinstance(worker.get("strategy_id"), str) and worker["strategy_id"]:
                    managed.append(worker["strategy_id"])
            except (OSError, ValueError):
                pass
        authorizations = service.get("execution_authorizations") if isinstance(service, dict) else None
        if isinstance(authorizations, list):
            for row in authorizations:
                if isinstance(row, dict) and isinstance(row.get("strategy_id"), str) and row["strategy_id"]:
                    managed.append(row["strategy_id"])
        mode = control.get("mode")
        if mode == "LIVE_CONTROLLED":
            mode = "LIVE"
        principal = control.get("principal")
        generation = control.get("generation")
    else:
        return None
    files = []
    for name in LANE_STATUS_FILES:
        path = directory / name
        if path.is_file() and not path.is_symlink():
            files.append({"name": name, "bytes": path.stat().st_size,
                          "modified_at_ns": path.stat().st_mtime_ns})
    return {
        "lane_id": directory.name,
        "responsibilities": _responsibility_snapshot(directory, service, principal),
        "mode": mode if mode in LANE_MODES else None,
        "principal": principal,
        "generation": generation,
        "source": "runtime-control" if control.get("schema") != "myrmeon-lane/1" else "lane-spec",
        "venue": domain.get("venue"),
        "product": domain.get("product"),
        "instrument": domain.get("instrument"),
        "account": domain.get("account") or None,
        "strategies": sorted(set(allocations) | set(managed)),
        "files": files,
        "modified_at_ns": control_path.stat().st_mtime_ns,
        "read_only": True,
    }


def _lane_directories():
    root = _lanes_root()
    directories = set()
    if root is not None and root.is_dir():
        for directory in root.iterdir():
            if directory.is_dir() and not directory.is_symlink() and directory.resolve().parent == root:
                directories.add(directory.resolve())
    if (configured := _env("MYRMEON_MCP_CONTROL_CONFIG")):
        path = Path(configured).resolve()
        if path.name == "control.json":
            directories.add(path.parent)
    return sorted(directories)


def lanes_list(_params):
    """List locally prepared lanes without reading credentials or touching a service."""
    root = _lanes_root()
    return {"lanes": [summary for directory in _lane_directories() if (summary := _lane_summary(directory))],
            "root": root.as_posix() if root else None, "read_only": True}


def _lane_read(tool, arguments, control_path, timeout=30):
    """Call one fixed read-only lane tool through the same viewer MCP environment.

    The shared workbench research session intentionally exposes only research reads,
    so lane records use this narrow allowlisted reader instead of a generic call.
    """
    import asyncio
    if tool not in {"get_paper_strategy", "get_strategy_versions"}:
        raise BridgeFault("LANE_TOOL_NOT_ALLOWED")
    from mcp import Client, StdioServerParameters
    from workspace_panel import MCP_DIR, ROOT, viewer_mcp_env

    # The local-workbench facade intentionally exposes only research reads; lane
    # records need the ordinary authenticated facade with the installation grants.
    parameters = StdioServerParameters(command=sys.executable,
                                       args=[str(MCP_DIR / "myrmeon_mcp_server.py")],
                                       cwd=str(ROOT), env={**viewer_mcp_env(),
                                                           "MYRMEON_MCP_CONTROL_CONFIG": str(control_path)})

    async def run():
        async with asyncio.timeout(timeout), Client(parameters, mode="legacy",
                                                    read_timeout_seconds=timeout) as client:
            result = await client.call_tool(tool, arguments)
            document = result.structured_content
            if result.is_error or not isinstance(document, dict) or document.get("ok") is not True:
                failure = document if isinstance(document, dict) else {}
                code = str(failure.get("error") or "MCP_TOOL_REFUSED")
                detail = json.dumps(failure.get("detail"), ensure_ascii=False)[:240] if failure.get("detail") else ""
                raise BridgeFault(code, detail)
            return document

    try:
        return asyncio.run(run())
    except BridgeFault:
        raise
    except TimeoutError as error:
        raise BridgeFault("LANE_READ_TIMEOUT", "") from error
    except Exception as error:  # noqa: BLE001 - surface the existing refusal code
        stack = [error]
        while stack:
            item = stack.pop()
            if isinstance(item, BridgeFault):
                raise item
            if isinstance(item, BaseExceptionGroup):
                stack.extend(item.exceptions)
        raise BridgeFault("LANE_READ_UNAVAILABLE", type(error).__name__) from error


def _authorized_lane(lane_id):
    if not isinstance(lane_id, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", lane_id):
        raise BridgeFault("LANE_ID_INVALID")
    directory = _lane_directory(lane_id)
    control = Path(value).resolve() if (value := _env("MYRMEON_MCP_CONTROL_CONFIG")) else None
    configured = control.parent if control and control.name == "control.json" and control.parent.name == lane_id else None
    if directory and configured and directory != configured:
        raise BridgeFault("LANE_ID_AMBIGUOUS")
    directory = directory or configured
    if directory is None:
        raise BridgeFault("LANE_UNAVAILABLE")
    path = directory / "control.json"
    summary = _lane_summary(directory)
    principal = _require_lane_reader()
    if (not summary or summary.get("principal") != principal
            or not path.is_file() or path.resolve().parent != directory):
        raise BridgeFault("LANE_ACCESS_DENIED")
    return directory, path, summary


def _require_lane_reader():
    from myrmeon_mcp_policy import GrantStore, PolicyError

    principal = _env("MYRMEON_MCP_PRINCIPAL")
    grant_path = _env("MYRMEON_MCP_GRANT_FILE")
    config_root = _install_config_root()
    if not principal or not (grant_path or config_root):
        raise BridgeFault("LANE_ACCESS_DENIED")
    try:
        # The desktop's own local lane projections belong to the operator, not to
        # the three AI capability switches. Only validate the shared grant document;
        # turning AI Paper off must not hide the operator's lane views.
        GrantStore(Path(grant_path) if grant_path else config_root / "grants.json", principal).capability_state()
    except PolicyError as error:
        raise BridgeFault(error.code) from error
    return principal


def _installation_registry(directory):
    """Read the registry written by the service, retaining the existing installation IDs."""
    try:
        service = json.loads((directory / "service.json").read_text(encoding="utf-8-sig"))
        status = Path(service["status_file"])
        if not status.is_absolute():
            raise BridgeFault("HISTORY_REGISTRY_UNAVAILABLE")
        registry = status.resolve().with_suffix(".paper-registry.json")
        if registry.parent != directory or registry.resolve().parent != directory:
            raise BridgeFault("HISTORY_REGISTRY_UNAVAILABLE")
        doc = json.loads(registry.read_text(encoding="utf-8-sig"))
        if (doc["schema"] != "myrmeon-paper-registry/1"
                or not isinstance(doc["entries"], dict)
                or not isinstance(doc.get("history", {}), dict)):
            raise BridgeFault("HISTORY_REGISTRY_INVALID")
    except FileNotFoundError:
        return {"entries": {}}
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise BridgeFault("HISTORY_REGISTRY_UNAVAILABLE") from error
    recovery = service.get("recovery")
    return dict(entries=doc["entries"], history=doc.get("history", {}),
                ordinary_restart=isinstance(recovery, dict) and recovery.get("ordinary_paper_restart") is True)


def _paper_run(row):
    run = {key: row.get(key) for key in (
        "strategy_version", "install_id", "manifest_digest", "order_timeline", "execution_scope")}
    if (all(isinstance(run[k], str) and run[k] for k in ("strategy_version", "install_id", "manifest_digest"))
            and all(isinstance(run[k], dict) and run[k] for k in ("order_timeline", "execution_scope"))):
        return run
    return None


def _paper_current_row(control, row):
    # The persisted candidate stays fenced on restart. Only the current
    # authenticated Service can confirm its release and new run identity.
    if (not isinstance(row, dict) or row.get("stage") != "RESUMING_PAUSE"
            or not isinstance(row.get("resume_verified"), dict)):
        return row
    strategy = row["strategy_id"]
    try:
        live = _control("--config", str(control), "--action", "strategy-status", "--strategy", strategy)
        current, = live["strategies"]
        request = row["resume_attempt"]["request"]
        expected = _paper_run(row)
        expected["order_timeline"] = dict(expected["order_timeline"], resume_epoch=request["service_epoch"],
                                          resume_writer=request["writer_instance_id"])
        if (live.get("status") == "OK" and current.get("strategy_id") == strategy
                and current.get("stage") == "ACTIVE" and current.get("active") is True
                and current.get("generation") == request["target_auth_generation"]
                and current.get("resume_verified") == row["resume_verified"] and _paper_run(current) == expected):
            return current
    except (BridgeFault, KeyError, ValueError, TypeError, AttributeError):
        pass
    return row


def _saved_installations(directory, control=None):
    doc = _installation_registry(directory)
    rows = []
    for group in ("entries", "history"):
        for key, row in doc.get(group, {}).items():
            if not isinstance(row, dict) or not isinstance(row.get("install_id"), str):
                raise BridgeFault("HISTORY_REGISTRY_INVALID")
            if control and group == "entries" and key == row.get("strategy_id"):
                row = _paper_current_row(control, row)
            item = {k: row.get(k) for k in ("install_id", "strategy_id", "strategy_version", "stage")}
            item["current"] = group == "entries" and key == row.get("strategy_id")
            run = _paper_run(row) if item["current"] else None
            if run:
                item["run_digest"] = sha256_text(canonical_json(run))
                if not doc["ordinary_restart"] or run["execution_scope"].get("product") not in (None, "SPOT"):
                    item["transition_blocked"] = "PAUSE_LANE_UNAVAILABLE"
            rows.append(item)
    return rows


def lanes_installations(params):
    try:
        directory, control, summary = _authorized_lane(params.get("lane_id"))
        return {"available": True, "installations": _saved_installations(directory, control) if summary["mode"] == "PAPER" else []}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def _saved_lane_history(directory, install, section, offset, limit):
    import subprocess

    try:
        reply = subprocess.run([_control_bin(), "history", str(directory), install, section,
                                str(offset), str(limit)], capture_output=True, text=True,
                               encoding="utf-8", timeout=100, creationflags=_no_window())
    except subprocess.TimeoutExpired as error:
        raise BridgeFault("HISTORY_QUERY_TIMEOUT") from error
    except OSError as error:
        raise BridgeFault("HISTORY_COMMAND_UNAVAILABLE") from error
    if reply.returncode:
        code = reply.stderr.strip().removeprefix("invalid input: ")
        if re.fullmatch(r"[A-Z_]+", code):
            raise BridgeFault(code)
        raise BridgeFault("HISTORY_VERIFICATION_FAILED")
    try:
        data = json.loads(reply.stdout)
    except ValueError as error:
        raise BridgeFault("HISTORY_REPLY_INVALID") from error
    if (not isinstance(data, dict) or data.get("mode") != "PAPER"
            or data.get("section") != section or data.get("source") not in ("journal", "worker_trace")
            or data.get("install_id") != install):
        raise BridgeFault("HISTORY_REPLY_IDENTITY_MISMATCH")
    return data


def _record_page(params):
    section = params.get("section")
    if section not in LANE_SECTIONS:
        raise BridgeFault("LANE_SECTION_INVALID")
    offset, limit = params.get("offset", 0), params.get("limit", 25)
    if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= 100:
        raise BridgeFault("LANE_PAGE_INVALID")
    return section, offset, limit


def _record_view(result, section):
    return safe({
        "available": True, "section": section, "status": result.get("status"),
        "mode": result.get("mode"), "source": result.get("source", "service"),
        "next_offset": result.get("next_offset"),
        "retrieved_at_ns": result.get("retrieved_at_ns", result.get("observed_at_ns", time.time_ns())),
        "data": result.get("data"), "view": result,
    })


def lanes_history(params):
    """Resolve an exact saved installation ID; the directory routes to its configured Journal."""
    install = params.get("install_id")
    if not isinstance(install, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", install):
        raise BridgeFault("HISTORY_INSTALLATION_ID_INVALID")
    section, offset, limit = _record_page(params)
    try:
        principal = _require_lane_reader()
        matches = []
        for directory in _lane_directories():
            summary = _lane_summary(directory)
            if not summary or summary["mode"] != "PAPER" or summary["principal"] != principal:
                continue
            if (directory / "control.json").resolve().parent != directory:
                continue
            matches.extend(directory for row in _saved_installations(directory) if row["install_id"] == install)
        if len(matches) != 1:
            raise BridgeFault("HISTORY_INSTALLATION_AMBIGUOUS" if matches else "HISTORY_INSTALLATION_NOT_FOUND")
        return _record_view(_saved_lane_history(matches[0], install, section, offset, limit), section)
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


PAPER_ACTION_TOOLS = {"submit_strategy_plan", "request_paper_activation", "request_stop"}
APPROVAL_REF_PATTERN = r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}"


def _paper_lane(params):
    """Resolve an authorized lane and prove it is PAPER before any local action."""
    directory, control, summary = _authorized_lane(params.get("lane_id"))
    if summary.get("mode") != "PAPER":
        raise BridgeFault("LANE_MODE_NOT_PAPER")
    service_path = directory / "service.json"
    try:
        service = json.loads(service_path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        raise BridgeFault("PAPER_LANE_CONFIG_INVALID") from error
    if not isinstance(service, dict) or service.get("mode") != "PAPER":
        raise BridgeFault("LANE_MODE_NOT_PAPER")
    return directory, control, summary, service


def _paper_mcp(tool, arguments, directory, service, timeout=60):
    """Call one fixed Paper write tool through the ordinary authenticated MCP facade.

    The tool set and approval store are chosen by the backend, not by the renderer.
    Existing MCP policy, approval store and durable ledger perform all authorization.
    """
    import asyncio
    if tool not in PAPER_ACTION_TOOLS:
        raise BridgeFault("PAPER_TOOL_NOT_ALLOWED")
    management = service.get("strategy_management") if isinstance(service, dict) else None
    approvals = management.get("approvals_file") if isinstance(management, dict) else None
    if not isinstance(approvals, str) or not approvals:
        raise BridgeFault("PAPER_APPROVAL_STORE_MISSING")
    approval_path = Path(approvals)
    if not approval_path.is_absolute():
        approval_path = directory / approval_path
    if not approval_path.is_file() or approval_path.is_symlink():
        raise BridgeFault("PAPER_APPROVAL_STORE_MISSING")
    from mcp import Client, StdioServerParameters
    from workspace_panel import MCP_DIR, ROOT as PANEL_ROOT, viewer_mcp_env

    parameters = StdioServerParameters(
        command=sys.executable,
        args=[str(MCP_DIR / "myrmeon_mcp_server.py")],
        cwd=str(PANEL_ROOT),
        env={**viewer_mcp_env(), "MYRMEON_MCP_CONTROL_CONFIG": str(directory / "control.json"),
             "MYRMEON_MCP_APPROVAL_FILE": str(approval_path)},
    )

    async def run():
        async with asyncio.timeout(timeout), Client(parameters, mode="legacy",
                                                    read_timeout_seconds=timeout) as client:
            result = await client.call_tool(tool, arguments)
            document = result.structured_content
            if result.is_error or not isinstance(document, dict) or document.get("ok") is not True:
                failure = document if isinstance(document, dict) else {}
                code = str(failure.get("error") or "PAPER_TOOL_REFUSED")
                detail = json.dumps(failure.get("detail"), ensure_ascii=False)[:240] if failure.get("detail") else ""
                raise BridgeFault(code, detail)
            return document

    try:
        return asyncio.run(run())
    except BridgeFault:
        raise
    except TimeoutError as error:
        raise BridgeFault("PAPER_TOOL_TIMEOUT") from error
    except Exception as error:  # noqa: BLE001 - surface the existing refusal code
        stack = [error]
        while stack:
            item = stack.pop()
            if isinstance(item, BridgeFault):
                raise item
            if isinstance(item, BaseExceptionGroup):
                stack.extend(item.exceptions)
        raise BridgeFault("PAPER_TOOL_UNAVAILABLE", type(error).__name__) from error


def _supervisor_bin():
    explicit = os.environ.get("MYRMEON_MCP_SUPERVISOR_BIN")
    if explicit:
        return explicit
    control = _control_bin()
    suffix = ".exe" if os.name == "nt" else ""
    return str(Path(control).with_name("myrmeon-supervisor" + suffix))


def paper_approvals(params):
    """List unused, unexpired operator approvals already written by approve-paper."""
    try:
        directory, _, _, service = _paper_lane(params)
        management = service.get("strategy_management") or {}
        approvals = management.get("approvals_file")
        if not isinstance(approvals, str) or not approvals:
            raise BridgeFault("PAPER_APPROVAL_STORE_MISSING")
        path = Path(approvals)
        if not path.is_absolute():
            path = directory / path
        document = json.loads(path.read_text(encoding="utf-8-sig"))
        if document.get("schema") != "myrmeon-mcp-approvals/1" or not isinstance(document.get("approvals"), list):
            raise BridgeFault("PAPER_APPROVAL_STORE_INVALID")
        now = time.time_ns()
        rows = []
        for row in document["approvals"]:
            if not isinstance(row, dict) or row.get("used") is True:
                continue
            expires = row.get("expires_at_ns")
            if not isinstance(expires, int) or expires <= now:
                continue
            deadline = row.get("deadline_authorization") if isinstance(row.get("deadline_authorization"), dict) else {}
            rows.append({
                "approval_ref": row.get("approval_ref"), "action": row.get("action"),
                "scope": row.get("scope"), "mode": row.get("mode"),
                "approved_by": row.get("approved_by"), "expires_at_ns": expires,
                "digest": row.get("digest"), "strategy_id": deadline.get("strategy_id"),
                "strategy_version": deadline.get("strategy_version"),
                "manifest_digest": deadline.get("manifest_digest"),
            })
        return {"available": True, "approvals": safe(rows)}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def paper_start(params, *, before_dispatch=None):
    """Start the existing Supervisor for an authorized PAPER lane. No new service."""
    import subprocess
    try:
        directory, _, _, _ = _paper_lane(params)
        config = directory / "supervisor.json"
        if not config.is_file() or config.is_symlink():
            raise BridgeFault("PAPER_SUPERVISOR_CONFIG_MISSING")
        binary = _supervisor_bin()
        if not Path(binary).is_file():
            raise BridgeFault("PAPER_SUPERVISOR_UNAVAILABLE")
        if before_dispatch:
            before_dispatch()
        with (directory / "supervisor.console.log").open("ab") as log:
            process = subprocess.Popen([binary, "--config", str(config)], cwd=str(directory),
                                       stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                       start_new_session=True, creationflags=_no_window())
        return {"available": True, "started": True, "pid": process.pid, "lane_id": directory.name}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def paper_stop(params):
    """Lane-level STOP through the existing native control client."""
    try:
        directory, control, _, _ = _paper_lane(params)
        command_id = params.get("command_id")
        if command_id is None:
            command_id = "desktop-stop-" + uuid4().hex
        if not isinstance(command_id, str) or not re.fullmatch(APPROVAL_REF_PATTERN, command_id):
            raise BridgeFault("PAPER_COMMAND_ID_INVALID")
        reason = params.get("reason")
        if reason is None:
            reason = "desktop operator stop"
        if not isinstance(reason, str) or not reason.strip() or len(reason) > 240:
            raise BridgeFault("PAPER_REASON_INVALID")
        reply = _control("--config", str(control), "--action", "stop",
                         "--command-id", command_id, "--reason", reason, timeout=20)
        return {"available": True, "reply": safe(reply)}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def paper_shutdown(params, *, before_dispatch=None, expected_launch=None, command_id=None):
    """Stop the existing Supervisor using its existing shutdown-request protocol."""
    try:
        directory, _, _, _ = _paper_lane(params)
        report_path = directory / "supervisor-report.json"
        if not report_path.is_file():
            raise BridgeFault("PAPER_SUPERVISOR_NOT_RUNNING")
        report = json.loads(report_path.read_text(encoding="utf-8-sig"))
        if (not isinstance(report, dict) or report.get("schema") != "myrmeon-lane-status/1"
                or report.get("mode") != "PAPER" or not report.get("scope")):
            raise BridgeFault("PAPER_SUPERVISOR_REPORT_INVALID")
        scope = report["scope"]
        if report.get("state") == "EXITED":
            return {"available": True, "state": "EXITED"}
        launch_id = report.get("launch_id")
        if not isinstance(launch_id, str) or not launch_id:
            raise BridgeFault("PAPER_SUPERVISOR_REPORT_INVALID")
        if expected_launch is not None and launch_id != expected_launch:
            raise BridgeFault("PAPER_INSTANCE_CHANGED")
        if before_dispatch:
            before_dispatch()
        request = {"launch_id": launch_id, "command_id": command_id or uuid4().hex}
        temporary = directory / (".shutdown-" + request["command_id"])
        temporary.write_text(json.dumps(request), encoding="utf-8")
        os.replace(temporary, directory / "supervisor-shutdown.json")
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            try:
                report = json.loads(report_path.read_text(encoding="utf-8-sig"))
            except (OSError, ValueError):
                raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED") from None
            if (not isinstance(report, dict) or report.get("schema") != "myrmeon-lane-status/1"
                    or report.get("mode") != "PAPER" or report.get("scope") != scope
                    or report.get("launch_id") != launch_id):
                raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
            if report.get("shutdown_command_id") == request["command_id"]:
                if report.get("state") == "EXITED":
                    return {"available": True, "state": "EXITED"}
                # Supervisor leaves shutdown_active false only for a refused drain.
                reason = report.get("shutdown_reason")
                if (report.get("shutdown_active") is False and report.get("state") in ("READY", "BLOCKED")
                        and isinstance(reason, str) and reason):
                    return dict(available=False, state="REJECTED", command_id=request["command_id"],
                                error=reason if reason in {"DURABLE_LANE_STOP_AND_SETTLEMENT_REQUIRED",
                                                          "CURRENT_DURABLE_STOP_REQUIRED"} else "PAPER_SHUTDOWN_REFUSED")
                raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
            time.sleep(0.2)
        if command_id is not None:
            raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
        return {"available": True, "state": "SHUTDOWN_REQUESTED"}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def _paper_command(control, action, strategy, command, request, approval, generation=None):
    """Only native review and the two PAPER operations use this private request."""
    from tempfile import TemporaryDirectory

    with TemporaryDirectory(prefix="myrmeon-paper-") as folder:
        path = Path(folder) / "request.json"
        path.write_text(canonical_json(request), encoding="utf-8")
        args = ["--config", str(control), "--action", action, "--strategy", strategy,
                "--command-id", command, "--request", str(path)]
        if generation is not None:
            args.extend(("--expected-generation", str(generation)))
        if approval:
            args.extend(("--approval", approval))
        return _control(*args, timeout=60)


def _review_transition(control, operation, run, strategy, command, approval, gateway):
    intent = dict(operation=operation, run=run)
    if gateway:
        intent["gateway_approval_ref"] = gateway
    review = _paper_command(control, "strategy-review", strategy, command, intent, approval)
    if not isinstance(review, dict) or review.get("command_id") != command:
        raise BridgeFault("PAPER_REVIEW_MISMATCH")
    if review.get("status") == "REJECTED":
        raise BridgeFault(str(review.get("reason") or "PAPER_REVIEW_REJECTED"))
    request = review.get("request")
    if (review.get("status") != "REVIEWED" or type(review.get("approved")) is not bool
            or not isinstance(request, dict) or review.get("digest") != sha256_text(canonical_json(request))
            or request.get("lifecycle_command_id") != command or request.get("strategy_id") != strategy
            or request.get("install_id") != run["install_id"] or request.get("manifest_digest") != run["manifest_digest"]
            or type(request.get("expected_auth_generation")) is not int or type(request.get("service_epoch")) is not int
            or request.get("gateway_approval_ref") != gateway):
        raise BridgeFault("PAPER_REVIEW_MISMATCH")
    return review


def _resume_approval_command(directory, strategy, command, digest, gateway):
    """Display an operator command, without executing it or writing an approval."""
    cli = ROOT / "scripts/Myrmeon.py"
    if not cli.is_file():
        cli = ROOT / "release/runtime/Myrmeon.py"
    if not cli.is_file():
        return None
    parts = [sys.executable, "-X", "utf8", "-B", str(cli), "approve-paper", "--lane", str(directory),
             "--resume-paused-strategy", "--strategy", strategy, "--command-id", command, "--digest", digest]
    if gateway:
        parts.extend(("--gateway-approval-ref", gateway))
    if any(re.search(r"[\r\n\u2018-\u201b]", item) for item in parts):
        return None
    return "& " + " ".join("'" + part.replace("'", "''") + "'" for part in parts)


def paper_transition(params, *, before_dispatch=None):
    """Resolve the exact current installation and repeat native review on explicit confirmation."""
    command = params.get("command_id")
    dispatched = False
    try:
        directory, control, _, _ = _paper_lane(params)
        operation = params.get("operation")
        strategy = params.get("strategy_id")
        approval = params.get("approval_ref")
        gateway = params.get("gateway_approval_ref")
        confirmation = params.get("confirmed_digest")
        resume = operation == "resume-paused-strategy"
        if (operation not in ("pause-strategy", "resume-paused-strategy")
                or not isinstance(strategy, str) or not re.fullmatch(APPROVAL_REF_PATTERN, strategy)
                or not isinstance(command, str) or not re.fullmatch(APPROVAL_REF_PATTERN, command)
                or any(ref is not None and (not resume or not isinstance(ref, str)
                    or not re.fullmatch(APPROVAL_REF_PATTERN, ref)) for ref in (approval, gateway))):
            raise BridgeFault("PAPER_REQUEST_INVALID")
        row = _paper_current_row(control, _installation_registry(directory)["entries"].get(strategy))
        run = _paper_run(row) if isinstance(row, dict) and row.get("strategy_id") == strategy else None
        if (not run or params.get("run_digest") != sha256_text(canonical_json(run))
                or row.get("stage") != ("PAUSED" if resume else "ACTIVE")):
            raise BridgeFault("PAPER_INSTANCE_CHANGED")
        review = _review_transition(control, operation, run, strategy, command, approval, gateway)
        if (confirmation is None and resume and not approval and not gateway and review.get("gateway_required") is True
                and review["approved"] is False):
            # Reserve a name for a later human approval. No approval is written here.
            gateway = "gateway-" + uuid4().hex
            review = _review_transition(control, operation, run, strategy, command, approval, gateway)
        request = review["request"]
        approved = (review["approved"] and review.get("reason") == "READY"
                    and (not resume or bool(approval) and (not review.get("gateway_required") or bool(gateway))))
        if confirmation is None:
            instruction = (_resume_approval_command(directory, strategy, command, review["digest"], gateway)
                           if resume and review.get("reason") == "RESUME_APPROVAL_REQUIRED" else None)
            return safe(dict(available=True, state="REVIEWED", command_id=command, approved=approved,
                             approval_command=instruction,
                             reason=review.get("reason"), digest=review["digest"], gateway_approval_ref=gateway,
                             generation=request["expected_auth_generation"], service_epoch=request["service_epoch"]))
        if confirmation != review["digest"]:
            raise BridgeFault("PAPER_REVIEW_CHANGED")
        if not approved:
            raise BridgeFault(str(review.get("reason") or "PAPER_APPROVAL_REQUIRED"))
        if before_dispatch:
            before_dispatch()
        dispatched = True
        result = _paper_command(control, operation, strategy, command, request, approval,
                                request["expected_auth_generation"])
        if not isinstance(result, dict) or result.get("command_id") != command:
            raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
        if result.get("status") == "REJECTED":
            # Native failures include the command ID, but normally omit the strategy and epoch.
            reason = result.get("reason")
            if (result.get("type") != "CONTROL_RESULT" or not isinstance(reason, str) or not reason
                    or reason == "IDEMPOTENCY_CONFLICT" or result.get("strategy", strategy) != strategy
                    or result.get("service_epoch", request["service_epoch"]) != request["service_epoch"]):
                raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
            return dict(available=False, state="REJECTED", error=reason, command_id=command)
        if (result.get("strategy") != strategy
                or result.get("status") != ("RESUME_LAUNCHED" if resume else "PAUSE_PENDING")
                or (resume and result.get("service_epoch") != request["service_epoch"])
                or (not resume and result.get("durable_ack") is not True)):
            raise BridgeFault("PAPER_OUTCOME_UNCONFIRMED")
        return dict(available=True, state=result["status"], command_id=command, reason=result.get("reason"))
    except (BridgeFault, OSError) as exc:
        code = exc.code if isinstance(exc, BridgeFault) else "PAPER_REQUEST_UNAVAILABLE"
        return dict(available=False, error="PAPER_OUTCOME_UNCONFIRMED" if dispatched else code, command_id=command)


def paper_strategy_stop(params):
    """Stop one installed strategy through the existing MCP control-scope tool."""
    try:
        directory, _, _, service = _paper_lane(params)
        strategy = params.get("strategy_id")
        if not isinstance(strategy, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", strategy):
            raise BridgeFault("STRATEGY_ID_INVALID")
        command_id = params.get("command_id") or ("desktop-strategy-stop-" + uuid4().hex)
        if not isinstance(command_id, str) or not re.fullmatch(APPROVAL_REF_PATTERN, command_id):
            raise BridgeFault("PAPER_COMMAND_ID_INVALID")
        reason = params.get("reason")
        if reason is None:
            reason = "desktop operator strategy stop"
        if not isinstance(reason, str) or not reason.strip() or len(reason) > 240:
            raise BridgeFault("PAPER_REASON_INVALID")
        document = _paper_mcp("request_stop", {
            "command_id": command_id, "strategy": strategy, "reason": reason,
        }, directory, service)
        return {"available": True, "reply": safe(document)}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def paper_install(params):
    """Submit a composed request using the existing MCP approval and ledger path."""
    try:
        directory, _, _, service = _paper_lane(params)
        request = params.get("request")
        if not isinstance(request, dict):
            raise BridgeFault("PAPER_REQUEST_INVALID")
        if len(canonical_json(request).encode("utf-8")) > 2_000_000:
            raise BridgeFault("PAPER_REQUEST_TOO_LARGE")
        approval_ref = params.get("approval_ref")
        if not isinstance(approval_ref, str) or not re.fullmatch(APPROVAL_REF_PATTERN, approval_ref):
            raise BridgeFault("PAPER_APPROVAL_REF_INVALID")
        command_id = params.get("command_id") or ("desktop-install-" + uuid4().hex)
        if not isinstance(command_id, str) or not re.fullmatch(APPROVAL_REF_PATTERN, command_id):
            raise BridgeFault("PAPER_COMMAND_ID_INVALID")
        document = _paper_mcp("submit_strategy_plan", {
            "command_id": command_id, "request": request, "approval_ref": approval_ref,
        }, directory, service)
        return {"available": True, "reply": safe(document)}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def paper_activate(params):
    """Activate a previously installed Paper task through the existing MCP path."""
    try:
        directory, _, _, service = _paper_lane(params)
        task_id = params.get("task_id")
        if not isinstance(task_id, str) or not re.fullmatch(r"task-[0-9a-f]{24}", task_id):
            raise BridgeFault("PAPER_TASK_ID_INVALID")
        approval_ref = params.get("approval_ref")
        if not isinstance(approval_ref, str) or not re.fullmatch(APPROVAL_REF_PATTERN, approval_ref):
            raise BridgeFault("PAPER_APPROVAL_REF_INVALID")
        command_id = params.get("command_id") or ("desktop-activate-" + uuid4().hex)
        if not isinstance(command_id, str) or not re.fullmatch(APPROVAL_REF_PATTERN, command_id):
            raise BridgeFault("PAPER_COMMAND_ID_INVALID")
        document = _paper_mcp("request_paper_activation", {
            "command_id": command_id, "task_id": task_id, "approval_ref": approval_ref,
        }, directory, service)
        return {"available": True, "reply": safe(document)}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def _read_live_history(directory, section, offset, limit, *, grouped):
    import subprocess

    command = "history-live-view" if grouped else "history-live"
    try:
        reply = subprocess.run([_control_bin(), command, str(directory), section,
                                str(offset), str(limit)], capture_output=True, text=True,
                               encoding="utf-8", timeout=100, creationflags=_no_window())
    except subprocess.TimeoutExpired as error:
        raise BridgeFault("HISTORY_QUERY_TIMEOUT") from error
    except OSError as error:
        raise BridgeFault("HISTORY_COMMAND_UNAVAILABLE") from error
    if reply.returncode:
        code = reply.stderr.strip().removeprefix("invalid input: ")
        if re.fullmatch(r"[A-Z_]+", code):
            raise BridgeFault(code)
        raise BridgeFault("HISTORY_VERIFICATION_FAILED")
    try:
        return json.loads(reply.stdout)
    except ValueError as error:
        raise BridgeFault("HISTORY_REPLY_INVALID") from error


def _check_live_history(data, section, identity):
    # This query has no contract selector. A narrower contract page cannot
    # stand in for the original strategy or manual book, even on the same lane.
    if (not isinstance(data, dict) or data.get("section") != section
            or data.get("source") != "journal" or data.get("status") != "HISTORICAL"
            or any(data.get(key) != value for key, value in identity.items())
            or data.get("contract_id") is not None or "contract_economics" in data
            or data.get("order_scope") not in (None, "LIVE_STRATEGY", "LIVE_MANUAL_BOOK")):
        raise BridgeFault("HISTORY_REPLY_IDENTITY_MISMATCH")


def _live_records_view(reply, section, offset, limit, identity, service):
    # Each request owns its snapshot. A repeated first page shares the same view.
    expected = list(dict.fromkeys([("performance", 0), ("assets", 0), ("fills", 0), (section, offset)]))
    if (not isinstance(reply, dict) or reply.get("schema") != "myrmeon-live-history-view/1"
            or not isinstance(reply.get("pages"), list) or len(reply["pages"]) != len(expected)):
        raise BridgeFault("HISTORY_REPLY_INVALID")
    grants = service.get("execution_authorizations") or []
    allocations = service.get("allocations") or []
    if not isinstance(grants, list) or not isinstance(allocations, list):
        raise BridgeFault("LIVE_LANE_CONFIG_INVALID")
    manual = (not grants and len(allocations) == 1 and isinstance(allocations[0], dict)
              and allocations[0].get("strategy") == "desk-tickets")
    scope = "LIVE_MANUAL_BOOK" if manual else "LIVE_STRATEGY"
    views = {}
    for (name, start), page in zip(expected, reply["pages"]):
        if (not isinstance(page, dict) or type(page.get("offset")) is not int or page["offset"] != start
                or type(page.get("limit")) is not int or page["limit"] != limit):
            raise BridgeFault("HISTORY_REPLY_INVALID")
        record = page.get("record")
        _check_live_history(record, name, identity)
        owner, version = record.get("strategy_id"), record.get("strategy_version")
        if (not isinstance(owner, str) or not owner or "strategy_version" not in record
                or (manual and (owner != "desk-tickets" or version is not None))
                or (not manual and (not isinstance(version, str) or not version))
                or (grants and not any(isinstance(row, dict) and row.get("strategy_id") == owner
                                       and row.get("strategy_version") == version for row in grants))
                or (not grants and allocations and not any(isinstance(row, dict) and row.get("strategy") == owner
                                                          for row in allocations))
                or record.get("order_scope") != (scope if name in ("orders", "fills") else None)):
            raise BridgeFault("HISTORY_REPLY_IDENTITY_MISMATCH")
        rows = name in ("positions", "orders", "fills", "decisions")
        next_offset = record.get("next_offset")
        if (type(record.get("durable_prefix")) is not int or record["durable_prefix"] <= 0
                or type(record.get("financial_revision")) is not int or record["financial_revision"] < 0
                or not isinstance(record.get("durable_digest"), str)
                or not re.fullmatch(r"[0-9a-f]{64}", record["durable_digest"])
                or not isinstance(record.get("data"), list if rows else dict)
                or (rows and len(record["data"]) > limit)
                or (next_offset is not None and (type(next_offset) is not int or next_offset != start + limit))):
            raise BridgeFault("HISTORY_REPLY_INVALID")
        if not views:
            identity = dict(identity, strategy_id=owner, strategy_version=version,
                            durable_prefix=record["durable_prefix"], durable_digest=record["durable_digest"],
                            financial_revision=record["financial_revision"])
        views[name, start] = _record_view(record, name)
    return dict(available=True, performance=views["performance", 0], assets=views["assets", 0],
                fills=views["fills", 0], selected=views[section, offset])


def lanes_live_history(params):
    """Read a verified Live lane's own Journal stream; no Paper registry/install ID."""
    return _live_history(params, grouped=False)


def lanes_live_records(params):
    """Read the Trading Records screen from one verified Journal snapshot."""
    return _live_history(params, grouped=True)


def _live_history(params, *, grouped):
    section, offset, limit = _record_page(params)
    try:
        directory, _, summary = _authorized_lane(params.get("lane_id"))
        if summary.get("mode") != "LIVE":
            raise BridgeFault("LANE_MODE_NOT_LIVE")
        try:
            service = json.loads((directory / "service.json").read_text(encoding="utf-8-sig"))
        except (OSError, ValueError) as error:
            raise BridgeFault("LIVE_LANE_CONFIG_INVALID") from error
        if not isinstance(service, dict) or service.get("mode") not in ("LIVE", "LIVE_CONTROLLED"):
            raise BridgeFault("LANE_MODE_NOT_LIVE")
        # The UI groups LIVE_CONTROLLED and LIVE together. Bind the reply to
        # the exact Service selected before the native read, including its run.
        domain = service.get("domain")
        if not isinstance(domain, dict):
            raise BridgeFault("LIVE_LANE_CONFIG_INVALID")
        identity = dict(lane_id=directory.name, mode=service["mode"], logical_run=service.get("logical_run"),
                        account=domain.get("account"), risk_domain=domain.get("risk_domain"))
        if not all(isinstance(value, str) and value for value in identity.values()):
            raise BridgeFault("LIVE_LANE_CONFIG_INVALID")
        if summary.get("account") != identity["account"] or params["lane_id"] != identity["lane_id"]:
            raise BridgeFault("HISTORY_REPLY_IDENTITY_MISMATCH")
        identity["journal_stream"] = "domain:" + identity["risk_domain"]
        if grouped and section not in ("performance", "assets", "positions", "fees", "orders", "fills", "decisions"):
            raise BridgeFault("HISTORY_SECTION_UNAVAILABLE")
        reply = _read_live_history(directory, section, offset, limit, grouped=grouped)
        if grouped:
            return _live_records_view(reply, section, offset, limit, identity, service)
        _check_live_history(reply, section, identity)
        return _record_view(reply, section)
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def lanes_versions(params):
    """Read the current service's strategy versions through the fixed read facade."""
    strategy = params.get("strategy_id")
    if not isinstance(strategy, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", strategy):
        raise BridgeFault("STRATEGY_ID_INVALID")
    try:
        _, control, _ = _authorized_lane(params.get("lane_id"))
        return {"available": True, "data": safe(_lane_read("get_strategy_versions",
                                                           {"strategy_id": strategy}, control, timeout=20))}
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def lanes_faults(params):
    """Read diagnostic tails only for the authorized, currently prepared lane."""
    from fault_observations import read_observations

    if set(params) != {"lane_id"}:
        raise BridgeFault("LANE_REQUEST_INVALID")
    directory, _, summary = _authorized_lane(params["lane_id"])
    if summary["source"] != "runtime-control" or summary["mode"] not in LANE_MODES:
        raise BridgeFault("LANE_DIAGNOSTICS_UNAVAILABLE")
    try:
        config = directory / "service.json"
        if config.resolve() != config or config.stat().st_size > 2_000_000:
            raise ValueError
        before = config.read_bytes()
        service = json.loads(before.decode("utf-8-sig"))
        status = Path(service["status_file"])
        domain = service["domain"]
        venue, instrument = domain["venue"], domain["instrument"]
        if (not all(isinstance(x, str) and x for x in (venue, instrument))
                or service["mode"] != summary["mode"] or venue != summary["venue"]
                or instrument != summary["instrument"] or status.parent != directory
                or status.resolve() != status or status.name != "service-status.json"):
            raise ValueError
        selected = {"mode": service["mode"], "scope": f"{venue}-{instrument}",
                    "logical_run": service["logical_run"]}
        paths = [directory / (base + ".faults.jsonl") for base in
                 ("service-status", "reader-ready", "journal-ready", "supervisor")]
        if any(path.resolve() != path for path in paths):
            raise ValueError
        data = read_observations(paths, **selected)
        # Do not return records from a replaced lane or a changed principal.
        if config.read_bytes() != before or _authorized_lane(params["lane_id"])[0] != directory:
            raise ValueError
        return {**selected, **data}
    except (ValueError, OSError, TypeError, KeyError, RuntimeError) as error:
        raise BridgeFault("LANE_DIAGNOSTICS_UNAVAILABLE") from error


def lanes_strategy(params):
    """Read current service state, independent of the saved-installation view."""
    strategy = params.get("strategy_id")
    if not isinstance(strategy, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", strategy):
        raise BridgeFault("STRATEGY_ID_INVALID")
    section, offset, limit = _record_page(params)
    try:
        _, control, _ = _authorized_lane(params.get("lane_id"))
        request = {"strategy_id": strategy, "section": section, "limit": limit}
        if section != "decisions" or offset:
            request["offset"] = offset
        return _record_view(_lane_read("get_paper_strategy", request, control, timeout=6), section)
    except BridgeFault as error:
        return {"available": False, "error": error.code, "detail": error.detail}


def research_configured():
    """True only when a principal and its grant store are actually present."""
    if not os.environ.get("MYRMEON_MCP_PRINCIPAL"):
        return False
    grant = os.environ.get("MYRMEON_MCP_GRANT_FILE")
    if grant:
        return Path(grant).is_file()
    base = Path(os.environ.get("LOCALAPPDATA") or (Path.home() / "AppData/Local")) / "Myrmeon" / "mcp"
    return (base / "grants.json").is_file()


# --- Settings: real product facts, no second configuration store -------------

def _env(name, default=None):
    value = os.environ.get(name)
    return value if value else default


def _user_env_path():
    return Path(os.environ.get("MYRMEON_DESKTOP_STATE") or
                Path(os.environ.get("LOCALAPPDATA") or Path.home() / "AppData/Local") / "Myrmeon" / "desktop") / "settings.json"


def read_user_settings():
    path = _user_env_path()
    if path.is_file():
        try:
            value = json.loads(path.read_text(encoding="utf-8"))
            return value if isinstance(value, dict) else {}
        except (OSError, ValueError):
            return {}
    return {}


def write_user_settings(values):
    path = _user_env_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".json.tmp")
    temporary.write_text(json.dumps(values, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(temporary, path)


def effective_proxy():
    saved = read_user_settings().get("exchange_proxy")
    if isinstance(saved, str) and saved:
        return saved, "desktop"
    return _env("MYRMEON_EXCHANGE_PROXY", "direct"), "process"


def proxy_valid(value):
    if value == "direct":
        return True
    return (bool(re.fullmatch(r"http://[A-Za-z0-9.-]{1,253}:[0-9]{1,5}", value))
            and 1 <= int(value.rsplit(":", 1)[1]) <= 65535)


def settings_proxy_set(params):
    value = params.get("value")
    if not isinstance(value, str) or not proxy_valid(value):
        raise BridgeFault("PROXY_INVALID", "direct or http://host:port without credentials")
    values = read_user_settings()
    values["exchange_proxy"] = value
    write_user_settings(values)
    os.environ["MYRMEON_EXCHANGE_PROXY"] = value
    propagated = False
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment", 0, winreg.KEY_SET_VALUE) as key:
            winreg.SetValueEx(key, "MYRMEON_EXCHANGE_PROXY", 0, winreg.REG_SZ, value)
        propagated = True
    except OSError:
        propagated = False
    return {"value": value, "applies": "new-processes", "user_environment": propagated}


def settings_snapshot(_params):
    proxy, source = effective_proxy()
    grants = {}
    grant_file = _env("MYRMEON_MCP_GRANT_FILE")
    if grant_file and Path(grant_file).is_file():
        try:
            document = json.loads(Path(grant_file).read_text(encoding="utf-8"))
            grants = {"principal": document.get("principal"),
                      "scopes": sorted({scope for grant in document.get("grants", [])
                                        for scope in grant.get("scopes", [])})}
        except (OSError, ValueError):
            grants = {"error": "GRANT_FILE_UNREADABLE"}
    return {
        "proxy": {"value": proxy, "source": source},
        "data_root": str(_install_data_root()) if _install_data_root() else None,
        "config_root": str(_install_config_root()) if _install_config_root() else None,
        "capture_roots": list(map(str, capture_roots())),
        "principal": _env("MYRMEON_MCP_PRINCIPAL"),
        "grants": grants,
        "control_configured": bool(_env("MYRMEON_MCP_CONTROL_CONFIG") and Path(_env("MYRMEON_MCP_CONTROL_CONFIG")).is_file()),
        "version": {"api": SCHEMA},
    }


def settings_resources(_params):
    import shutil
    cpu = None
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
            cpu = winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
    except OSError:
        cpu = None
    total = available = None
    try:
        import ctypes

        class Memory(ctypes.Structure):
            _fields_ = [("length", ctypes.c_ulong), ("load", ctypes.c_ulong),
                        ("total", ctypes.c_ulonglong), ("available", ctypes.c_ulonglong),
                        ("page", ctypes.c_ulonglong), ("virtual", ctypes.c_ulonglong),
                        ("virtual_available", ctypes.c_ulonglong), ("extended", ctypes.c_ulonglong),
                        ("extended_available", ctypes.c_ulonglong)]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.GlobalMemoryStatusEx.argtypes = [ctypes.POINTER(Memory)]
        kernel32.GlobalMemoryStatusEx.restype = ctypes.c_int
        status = Memory()
        status.length = ctypes.sizeof(Memory)
        if kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            total, available = int(status.total), int(status.available)
    except Exception:
        pass
    data_root = _install_data_root()
    probe = data_root if data_root else Path(os.getcwd())
    while not probe.exists() and probe.parent != probe:
        probe = probe.parent
    disk = shutil.disk_usage(probe)
    capture_probe = None
    roots = capture_roots()
    if roots:
        capture_probe = roots[0]
        while not capture_probe.exists() and capture_probe.parent != capture_probe:
            capture_probe = capture_probe.parent
    capture_disk = shutil.disk_usage(capture_probe) if capture_probe else None
    return {"cpu": cpu, "cores": os.cpu_count(),
            "memory_total": total, "memory_available": available,
            "disk_total": disk.total, "disk_free": disk.free,
            "disk_path": str(probe) if data_root else None,
            "capture_disk_path": str(capture_probe) if capture_probe else None,
            "capture_disk_total": capture_disk.total if capture_disk else None,
            "capture_disk_free": capture_disk.free if capture_disk else None,
            "gpu": {"detected": False, "supported": False, "in_use": False,
                    "note": "This build reports CPU execution only; no GPU device is declared."}}


def settings_activity(_params):
    client = researcher()
    try:
        result = client.request("get_local_activity", {}, timeout=15)
    except client.BacktestError as error:
        return {"available": False, "error": error.code, "running": 0, "total": 0}
    tasks = result.get("tasks") or []
    running = [row for row in tasks if row.get("state") in ("QUEUED", "RUNNING")]
    return {"available": True, "total": len(tasks), "running": len(running),
            "by_state": {state: sum(1 for row in tasks if row.get("state") == state)
                         for state in sorted({row.get("state") for row in tasks}) if state}}


def _install_config_root():
    """The configuration root actually used by this installation.

    Explicit desktop binding wins, then the same environment the MCP/CLI entry
    points receive from Use-Myrmeon.ps1. There is deliberately no per-product
    LOCALAPPDATA fallback: a desktop process started without the installation
    environment must report that instead of silently reading another profile.
    """
    explicit = os.environ.get("MYRMEON_DESKTOP_CONFIG_ROOT")
    if explicit:
        return Path(explicit)
    for name in ("MYRMEON_MCP_CONTROL_CONFIG", "MYRMEON_MCP_GRANT_FILE",
                 "MYRMEON_MCP_RESEARCH_CATALOG", "MYRMEON_MCP_BACKTEST_PRESETS"):
        value = os.environ.get(name)
        if value:
            return Path(value).parent
    return None


def _install_data_root():
    explicit = os.environ.get("MYRMEON_DATA_ROOT")
    if explicit:
        return Path(explicit)
    state = os.environ.get("MYRMEON_MCP_STATE_DIR")
    if state:
        return Path(state).parent
    return None


def _storage_config_path():
    configured = os.environ.get("MYRMEON_STORAGE_CONFIG")
    if configured:
        return Path(configured)
    root = _install_config_root()
    return (root / "storage.json") if root else None


def settings_storage(_params):
    """Resolve the same config file the product uses, then read the real inventory."""
    path = _storage_config_path()
    if path is None:
        return {"available": False, "error": "INSTALL_CONFIG_MISSING", "config_path": None,
                "config_present": False, "config": None, "categories": [],
                "detail": "Launch Myrmeon through its launcher (Use-Myrmeon.ps1) so the "
                          "installation configuration reaches the desktop bridge."}
    document = None
    if path.is_file():
        try:
            document = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            document = None
    client = researcher()
    try:
        result = client.request("get_storage_usage", {}, timeout=30)
    except client.BacktestError as error:
        return {"available": False, "error": error.code, "detail": (error.detail or "")[:240],
                "config_path": str(path), "config_present": path.is_file(),
                "config": document, "categories": _storage_categories(document)}
    usage = result.get("usage") if isinstance(result, dict) else None
    payload = safe(usage if usage is not None else result)
    return {"available": True, "usage": payload,
            "categories": _storage_categories(document, payload),
            "config_path": str(path), "config_present": path.is_file(), "config": document}


def _storage_categories(document, usage=None):
    """Per-class rows from the existing inventory; retention is shown, never required."""
    configured = {}
    if isinstance(document, dict) and isinstance(document.get("roots"), dict):
        configured = {key: value for key, value in document["roots"].items() if value}
    rows = {}
    if isinstance(usage, dict) and isinstance(usage.get("storage"), dict):
        rows = usage["storage"]
    categories = []
    for kind in sorted(set(configured) | set(rows)):
        row = rows.get(kind) or {}
        categories.append({
            "kind": kind,
            "root": configured.get(kind),
            "roots": row.get("roots"),
            "bytes": row.get("bytes"),
            "files": row.get("files"),
            "free_bytes": row.get("free_bytes"),
            "retention_days": row.get("retention_days"),
            "net_growth_bytes_per_s": row.get("net_growth_bytes_per_s"),
            "measured": kind in rows,
        })
    return categories


def settings_update(params):
    """Only display preferences live here; financial facts never do."""
    values = read_user_settings()
    preferences = params.get("preferences")
    if not isinstance(preferences, dict):
        raise BridgeFault("PREFERENCES_INVALID")
    allowed = {"theme", "layout"}
    if set(preferences) - allowed:
        raise BridgeFault("PREFERENCES_INVALID", "unknown preference")
    values["preferences"] = {**values.get("preferences", {}), **preferences}
    write_user_settings(values)
    return {"preferences": values["preferences"]}


def settings_preferences(_params):
    return {"preferences": read_user_settings().get("preferences", {})}


def settings_probe(_params):
    """Timestamp the outcome of this one public read, including route failures."""
    return dict(_spot_ticker_probe(), source="api.binance.com", product="SPOT", symbol="BTCUSDT",
                checked_at_ms=time.time_ns() // 1_000_000)


def _spot_ticker_probe():
    """Public market reachability only. Never change process-wide proxy settings."""
    from http.client import HTTPSConnection
    from urllib.parse import urlsplit

    host = "api.binance.com"
    proxy, _ = effective_proxy()
    if not proxy_valid(proxy):
        return {"reachable": False, "route": "none", "error": "PROXY_INVALID"}
    route = proxy
    result = {"route": route, "bypassed": False}
    connection = None
    try:
        if route == "direct":
            connection = HTTPSConnection(host, timeout=8)
        else:
            # Explicit first hop. HTTPS_PROXY cannot silently replace the saved route.
            endpoint = urlsplit(route)
            connection = HTTPSConnection(endpoint.hostname, endpoint.port, timeout=8)
            connection.set_tunnel(host, 443)
        connection.request("GET", "/api/v3/ticker/bookTicker?symbol=BTCUSDT",
                           headers={"User-Agent": "myrmeon-desktop"})
        with connection.getresponse() as reply:
            if reply.status != 200:
                return dict(result, reachable=False, error=f"HTTP_{reply.status}")
            payload = json.loads(reply.read(4096).decode("utf-8"))
        if (not isinstance(payload, dict) or payload.get("symbol") != "BTCUSDT"
                or any(not isinstance(price, str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", price)
                       or not price.strip("0.") for price in (payload.get("bidPrice"), payload.get("askPrice")))):
            return dict(result, reachable=False, error="INVALID_BOOK_TICKER")
        return dict(result, reachable=True, symbol=payload["symbol"],
                    bid=payload["bidPrice"], ask=payload["askPrice"])
    except Exception as error:
        return dict(result, reachable=False, error=type(error).__name__, detail=str(error)[:200])
    finally:
        if connection is not None:
            connection.close()


# --- Accounts: native observation, no second ledger -------------------------

def _control_bin():
    explicit = os.environ.get("MYRMEON_DESKTOP_CONTROL") or os.environ.get("MYRMEON_MCP_CONTROL_BIN")
    if explicit:
        return explicit
    raise BridgeFault("CONTROL_BIN_UNAVAILABLE")


def _control(*arguments, timeout=20):
    import subprocess
    binary = _control_bin()
    if not Path(binary).is_file():
        raise BridgeFault("CONTROL_BIN_UNAVAILABLE", binary)
    try:
        process = subprocess.run([binary, *arguments], capture_output=True, text=True, timeout=timeout,
                                 creationflags=_no_window(),
                                 env={key: value for key, value in os.environ.items()
                                      if not key.startswith("MYRMEON_DESKTOP_")})
    except subprocess.TimeoutExpired as error:
        raise BridgeFault("ACCOUNT_COMMAND_TIMEOUT", " ".join(arguments[:2])) from error
    if process.returncode != 0:
        detail = (process.stderr or process.stdout or "").strip()[:240]
        raise BridgeFault("ACCOUNT_COMMAND_FAILED", detail or f"exit {process.returncode}")
    try:
        return json.loads(process.stdout)
    except ValueError as error:
        raise BridgeFault("ACCOUNT_REPLY_INVALID", str(error)) from error


def _ai_permission_binding():
    principal = _env("MYRMEON_MCP_PRINCIPAL")
    config_root = _install_config_root()
    if not principal or config_root is None:
        raise BridgeFault("AI_PERMISSIONS_UNAVAILABLE", "Launch Myrmeon through its installed launcher so ConfigRoot and the principal are available.")
    grant_path = _env("MYRMEON_MCP_GRANT_FILE")
    return Path(grant_path) if grant_path else Path(config_root) / "grants.json", principal


def ai_connection_get(params):
    """Inspect only the launcher's installation and principal. Never start an MCP client."""
    from myrmeon_mcp_connection import read_connection

    if params:
        raise BridgeFault("PARAMS_INVALID", "Connection diagnostics take no arguments")
    try:
        path, principal = _ai_permission_binding()
        data_root = _install_data_root()
    except BridgeFault as error:
        if error.code != "AI_PERMISSIONS_UNAVAILABLE":
            raise
        path = principal = data_root = None
    return read_connection(root=ROOT, data_root=data_root, grant_file=path, principal=principal)


def ai_permissions_get(_params):
    """Read configured capabilities independently from MCP connection health."""
    from myrmeon_mcp_policy import PolicyError, read_capability_state

    path, principal = _ai_permission_binding()
    try:
        return read_capability_state(path, principal)
    except PolicyError as error:
        raise BridgeFault(error.code, error.detail) from error


def ai_permissions_set(params):
    """Atomically write the desktop capability set to the shared grants.json."""
    from myrmeon_mcp_policy import PolicyError, set_capability_state

    if not isinstance(params, dict):
        raise BridgeFault("AI_PERMISSIONS_INVALID", "Expected capability values")
    capability_names = {"research", "paper", "live_proposal", "live_read"}
    # The Tauri command transports the JS argument object as
    # {"values": {...}, "expected_revision": "..."}; direct bridge callers may use
    # the flat shape.  Both are the same validated capability payload.
    if "values" in params:
        if set(params) - {"values", "expected_revision"}:
            raise BridgeFault("AI_PERMISSIONS_INVALID", "Only AI capability booleans are accepted")
        supplied = params.get("values")
        expected = params.get("expected_revision")
    else:
        if set(params) - capability_names - {"expected_revision"}:
            raise BridgeFault("AI_PERMISSIONS_INVALID", "Only AI capability booleans are accepted")
        supplied = {name: params[name] for name in capability_names if name in params}
        expected = params.get("expected_revision")
    if not isinstance(supplied, dict) or set(supplied) - capability_names:
        raise BridgeFault("AI_PERMISSIONS_INVALID", "Only AI capability booleans are accepted")
    # A full write from an older desktop never enables Live reads.
    values = {"live_read": False, **supplied}
    if set(values) != capability_names or any(type(value) is not bool for value in values.values()):
        raise BridgeFault("AI_PERMISSIONS_INVALID", "research, paper, live_proposal and live_read must be booleans")
    if expected is not None and not isinstance(expected, str):
        raise BridgeFault("AI_PERMISSIONS_INVALID", "expected_revision must be a string")
    path, principal = _ai_permission_binding()
    try:
        return set_capability_state(path, principal, values, expected_revision=expected)
    except PolicyError as error:
        raise BridgeFault(error.code, error.detail) from error


def accounts_status(_params):
    document = _control("credentials", "status")
    rows = [{
        "account_id": row.get("account_id"),
        "venue": row.get("venue"),
        "product": row.get("product"),
        "environment": row.get("environment"),
        "state": row.get("state"),
        "revision": row.get("revision"),
        "live_enabled": row.get("live_enabled"),
        "verification": row.get("verification"),
        "account_scope": row.get("account_scope"),
        "last_verified_at_ns": row.get("last_verified_at_ns"),
    } for row in document.get("accounts", [])]
    return {"accounts": rows, "at_rest": document.get("at_rest"), "ok": document.get("ok")}


def _units(raw, decimals):
    try:
        value = int(str(raw))
        decimals = int(decimals)
    except (TypeError, ValueError):
        return None
    sign = "-" if value < 0 else ""
    scale = 10 ** max(decimals, 0)
    whole, fraction = divmod(abs(value), scale)
    if decimals <= 0:
        return f"{sign}{whole}"
    return f"{sign}{whole}.{str(fraction).rjust(decimals, '0').rstrip('0') or '0'}"


def _decimal(value):
    from decimal import Decimal, InvalidOperation
    try:
        number = Decimal(str(value))
        return number if number.is_finite() else None
    except (InvalidOperation, TypeError, ValueError):
        return None


def _summary(collateral, positions, open_orders, balances):
    """Compute only figures supported by complete, contemporaneous observations."""
    from decimal import Decimal
    if collateral is not None:
        cash = _decimal(collateral.get("amount"))
        if cash is None or not collateral["current"]:
            return None
        positions_value = None
        if positions and positions["complete"]:
            values = [_decimal(row.get("current_value")) for row in positions["rows"]]
            if None not in values:
                positions_value = sum(values, Decimal("0"))
        locked = None
        orders = None
        if open_orders and open_orders["complete"]:
            locked, orders = Decimal("0"), 0
            for row in open_orders["rows"]:
                side = str(row.get("side", "")).upper()
                if side == "SELL":
                    continue
                price, original, matched = (_decimal(row.get(k)) for k in ("price", "original_size", "size_matched"))
                if (side != "BUY" or None in (price, original, matched)
                        or price < 0 or not 0 <= matched <= original):
                    locked, orders = None, None
                    break
                if original > matched:
                    locked += price * (original - matched)
                    orders += 1
        return {
            "asset": "pUSD", "cash": format(cash, "f"),
            "locked": format(locked, "f") if locked is not None else None,
            "available": format(max(cash - locked, Decimal("0")), "f") if locked is not None else None,
            "portfolio": format(cash + positions_value, "f") if positions_value is not None else None,
            "positions_value": format(positions_value, "f") if positions_value is not None else None,
            "locked_orders": orders,
        }
    if balances and balances["current"]:
        quote = [row for row in balances["assets"] if row["asset"] == "USDT"]
        if len(quote) != 1:
            return None
        row = quote[0]
        if balances["account_type"] == "USD_M":
            cash, available, locked = row["wallet"], row["available"], None
        else:
            available, locked = row["free"], row["locked"]
            cash = format(_decimal(available) + _decimal(locked), "f")
        return dict(asset="USDT", cash=cash, available=available, locked=locked,
                    portfolio=None, positions_value=None, locked_orders=None)
    return None


def _project_observation(record):
    if not isinstance(record, dict):
        return None
    verified = record.get("identity_comparison") == "MATCH"
    # Older stores may include the other wallet's rows after an identity mismatch.
    segments = (record.get("segments") or {}) if verified else {}
    attempted = record.get("last_attempt_at_ns")

    def current(name):
        part = segments.get(name) or {}
        return (part.get("status") == "OBSERVED" and attempted is not None
                and part.get("observed_at_ns") == attempted)

    raw_balances = (segments.get("balances") or {}).get("value") or {}
    account_type = ((segments.get("account_type") or {}).get("value") or {}).get("data")
    assets = []
    rows_valid = isinstance(raw_balances, dict) and isinstance(raw_balances.get("data"), list)
    if rows_valid:
        for row in raw_balances["data"]:
            if not isinstance(row, dict) or not row.get("asset"):
                rows_valid = False
                continue
            fields = ({"wallet": "balance", "available": "availableBalance",
                       "cross_wallet": "crossWalletBalance", "cross_pnl": "crossUnPnl"}
                      if account_type == "USD_M" else {"free": "free", "locked": "locked"})
            if any(_decimal(row.get(key)) is None for key in fields.values()):
                rows_valid = False
                continue
            amounts = {key: str(row[field]) for key, field in fields.items()}
            if row["asset"] == "USDT" or any(_decimal(value) for value in amounts.values()):
                assets.append(dict(asset=row["asset"], **amounts))
    balances = {"observed_at_ns": (segments.get("balances") or {}).get("observed_at_ns"),
                "status": (segments.get("balances") or {}).get("status"),
                "account_type": account_type, "assets": assets,
                "current": rows_valid and current("balances") and current("account_type"),
                "count": len(raw_balances.get("data") or []) if isinstance(raw_balances, dict) else 0}

    collateral = None
    raw_collateral = (segments.get("polygon_collateral") or {}).get("value")
    if isinstance(raw_collateral, dict) and isinstance(raw_collateral.get("data"), dict):
        data = raw_collateral["data"]
        decimals = data.get("decimals", 6)
        collateral = {
            "asset": "pUSD", "current": current("polygon_collateral"),
            "amount": _units(data.get("collateral_base_units"), decimals),
            "raw": data.get("collateral_base_units"),
            "decimals": decimals,
            "observed_at_ns": segments["polygon_collateral"].get("observed_at_ns"),
            "status": segments["polygon_collateral"].get("status"),
            "error": segments["polygon_collateral"].get("error"),
        }

    positions = None
    position_part = segments.get("positions") or {}
    partial = position_part.get("partial_value")
    saved = position_part.get("value")
    last_complete = (position_part.get("observed_at_ns") if isinstance(saved, dict)
                     and isinstance(saved.get("data"), list)
                     and saved.get("coverage") == "COMPLETE_OPEN_POSITIONS" else None)
    raw_positions = partial or saved
    if isinstance(raw_positions, dict) and isinstance(raw_positions.get("data"), list):
        rows = []
        for row in raw_positions["data"]:
            if account_type == "USD_M":
                rows.append({"symbol": row.get("symbol"), "side": row.get("positionSide"),
                             "size": row.get("positionAmt"), "entry_price": row.get("entryPrice"),
                             "mark_price": row.get("markPrice"), "unrealized_pnl": row.get("unRealizedProfit")})
                continue
            rows.append({
                "title": row.get("title") or row.get("event_title") or row.get("slug"),
                "event_slug": row.get("event_slug"),
                "outcome": row.get("outcome"),
                "size": row.get("current_size"),
                "current_value": row.get("current_value"),
                "entry_cost": row.get("entry_cost_usdc"),
                "avg_price": row.get("avg_price"),
                "current_price": row.get("current_price"),
                "realized_pnl": row.get("realized_pnl"),
                "unrealized_pnl": row.get("unrealized_pnl"),
                "total_pnl": row.get("total_pnl"),
                "percent_pnl": row.get("percent_pnl"),
                "redeemable": row.get("redeemable"),
                "archived": row.get("archived"),
            })
        positions = {"count": len(rows), "open": sum(1 for row in rows if not row.get("archived")),
                     "rows": rows, "observed_at_ns": position_part.get("partial_at_ns" if partial else "observed_at_ns"),
                     "last_complete_at_ns": last_complete,
                     "complete": current("positions") and not partial
                                 and (account_type == "USD_M" or raw_positions.get("coverage") == "COMPLETE_OPEN_POSITIONS"),
                     "status": "PARTIAL" if partial else position_part.get("status"), "error": position_part.get("error")}

    open_orders = None
    raw_orders = (segments.get("open_orders") or {}).get("value")
    if isinstance(raw_orders, dict) and isinstance(raw_orders.get("data"), list):
        rows = []
        for row in raw_orders["data"]:
            rows.append({
                "id": row.get("id"),
                "status": row.get("status"),
                "side": row.get("side"),
                "price": row.get("price"),
                "original_size": row.get("original_size"),
                "size_matched": row.get("size_matched"),
                "outcome": row.get("outcome"),
                "market": row.get("market"),
                "order_type": row.get("order_type"),
            })
        open_orders = {"count": len(rows), "rows": rows,
                       "complete": current("open_orders") and raw_orders.get("coverage") == "COMPLETE_OPEN_ORDERS",
                       "status": segments["open_orders"].get("status"),
                       "error": segments["open_orders"].get("error"),
                       "observed_at_ns": segments["open_orders"].get("observed_at_ns")}

    return {
        "summary": _summary(collateral, positions, open_orders, balances),
        "last_matched_at_ns": record.get("last_matched_at_ns") or (attempted if verified else None),
        "open_orders": open_orders,
        "identity": (record.get("identity") or {}).get("data"),
        "identity_comparison": record.get("identity_comparison"),
        "credential_revision": record.get("credential_revision"),
        "last_attempt_at_ns": record.get("last_attempt_at_ns"),
        "last_error": record.get("last_error"),
        "balances": balances,
        "collateral": collateral,
        "positions": positions,
        "segments": {name: {"status": part.get("status"), "observed_at_ns": part.get("observed_at_ns"),
                            "error": part.get("error")}
                     for name, part in segments.items() if isinstance(part, dict)},
    }


def accounts_observations(_params):
    document = _control("credentials", "observations")
    rows = {key: _project_observation(value) for key, value in (document.get("accounts") or {}).items()}
    return {"schema": document.get("schema"), "accounts": rows}


def accounts_refresh(params):
    account = params.get("account")
    if not isinstance(account, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,63}", account):
        raise BridgeFault("ACCOUNT_ID_INVALID")
    if not (os.environ.get("MYRMEON_DESKTOP_CONFIG_ROOT") or os.environ.get("MYRMEON_OPERATOR_ROOT")):
        return _observe_exchange(account)
    import subprocess
    from concurrent.futures import ThreadPoolExecutor
    from operator_live import handle
    with ThreadPoolExecutor(max_workers=1) as observer:
        queued = observer.submit(handle, ROOT, "account_refresh", {"account": account})
        result = _observe_exchange(account)
        try:
            result["local"] = queued.result()
        except (OSError, ValueError, TypeError, KeyError, RuntimeError, subprocess.SubprocessError):
            result["local"] = {"state": "unavailable"}
        return result


def _observe_exchange(account):
    try:
        receipt = _control("credentials", "observe", account, timeout=90)
    except BridgeFault as fault:
        # The native side already stored the failure beside the last success.
        return {"ok": False, "account": account, "error": fault.code, "detail": fault.detail}
    if receipt.get("account_id") != account:
        return {"ok": False, "account": account, "error": "ACCOUNT_IDENTITY_UNVERIFIED"}
    if receipt.get("identity_comparison") != "MATCH":
        code = receipt.get("last_error")
        if code not in ("BINANCE_ACCESS_DENIED_2015", "ACCOUNT_NETWORK_UNAVAILABLE", "ACCOUNT_IDENTITY_MISMATCH",
                        "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED", "CLOB_AUTH_REJECTED",
                        "CLOB_AUTH_ACCESS_DENIED", "CLOB_AUTH_RATE_LIMITED", "CLOB_SIGNER_KEY_NOT_LISTED",
                        "CLOB_AUTH_RESPONSE_UNAVAILABLE", "POLYMARKET_SIGNER_KEY_MISMATCH",
                        "POLYMARKET_WALLET_AUTHORITY_UNVERIFIED"):
            code = "ACCOUNT_IDENTITY_UNVERIFIED"
        return {"ok": False, "account": account, "error": code}
    return {"ok": True, "account": account, "receipt": safe(receipt)}




def accounts_setup_start(params):
    """Open the existing trusted credential window; this adapter never sees a secret."""
    import subprocess
    venue = params.get("venue")
    product = params.get("product")
    allowed = {"binance": {"SPOT", "PERP"}, "polymarket": {"PREDICTION"}}
    if venue not in allowed or product not in allowed[venue]:
        raise BridgeFault("ACCOUNT_SETUP_INVALID", "unsupported venue/product")
    account = params.get("account")
    if account is not None and (not isinstance(account, str)
                                or not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,63}", account)):
        raise BridgeFault("ACCOUNT_ID_INVALID", "lowercase letters, digits, - and _")
    binary = _control_bin()
    if not Path(binary).is_file():
        raise BridgeFault("CONTROL_BIN_UNAVAILABLE", binary)
    # "setup" is the launcher that creates a fresh trusted console; "setup-window"
    # is the process that console runs and must not be spawned without one.
    command = "setup"
    native_product = "PREDICTION_CLAIM" if product == "PREDICTION" else product
    arguments = [binary, "credentials", command, "--venue", venue, "--product", native_product]
    if account:
        arguments += ["--account", account]
    subprocess.Popen(arguments,
                     env={key: value for key, value in os.environ.items() if not key.startswith("MYRMEON_DESKTOP_")},
                     close_fds=True)
    return {"started": True, "venue": venue, "product": product,
            "note": "The trusted credential window asks for the venue, product, account id and secrets."}


def contract_inbox(params):
    from myrmeon_proposals import desktop
    if os.environ.get("MYRMEON_OPERATOR_ROOT") is not None:
        raise ValueError("Sealed operator profiles accept manual imports only")
    return desktop(os.environ["MYRMEON_DATA_ROOT"], **params)


def manual_live_submitted(params):
    from operator_live import handle
    return handle(ROOT, "submitted", params)


def manual_live_manage(params):
    from operator_live import handle
    return handle(ROOT, "manage", params, bridge=sys.modules[__name__])


def manual_strategy_import(params):
    from operator_live import handle
    return handle(ROOT, "import", params)


def manual_live_review(params):
    from operator_live import handle
    return handle(ROOT, "review", params, bridge=sys.modules[__name__])


def manual_live_confirm(params):
    from operator_live import handle
    return handle(ROOT, "confirm", params, bridge=sys.modules[__name__])


def personal_accounts(_params):
    from operator_live import handle
    return handle(ROOT, "accounts", {}, bridge=sys.modules[__name__])


def personal_account_stop(params):
    from operator_live import handle
    return handle(ROOT, "account_stop", params)


def personal_activity(params):
    from operator_live import handle
    return handle(ROOT, "activity", params, bridge=sys.modules[__name__])


def _funding(method, params):
    from funding_bridge import dispatch
    return dispatch(sys.modules[__name__], method, params)


METHODS = {
    "funding_view": lambda params: _funding("funding_view", params),
    "funding_preview": lambda params: _funding("funding_preview", params),
    "funding_confirm": lambda params: _funding("funding_confirm", params),
    "funding_status": lambda params: _funding("funding_status", params),
    "personal.accounts": personal_accounts,
    "personal.account_stop": personal_account_stop,
    "personal.activity": personal_activity,
    "manual_live.import": manual_strategy_import,
    "manual_live.inbox": contract_inbox,
    "manual_live.submitted": manual_live_submitted,
    "manual_live.manage": manual_live_manage,
    "manual_live.review": manual_live_review,
    "manual_live.confirm": manual_live_confirm,
    "captures.list": captures_list,
    "captures.history": captures_history,
    "market.overview": market_overview,
    "market.subscription": market_subscription,
    "capture.trash": capture_trash,
    "capture.manage": capture_manage,
    "research.local_markets": research_local_markets,
    "research.local_study": research_local_study,
    "market.imports": market_imports,
    "research.runs": research_runs,
    "research.experiments": research_experiments,
    "research.report": research_report,
    "research.result_summary": research_result_summary,
    "research.reports": research_reports,
    "research.report_md": research_report_md,
    "research.report_document": research_report_document,
    "lanes.list": lanes_list,
    "lanes.faults": lanes_faults,
    "lanes.strategy": lanes_strategy,
    "lanes.live_history": lanes_live_history,
    "lanes.live_records": lanes_live_records,
    "lanes.versions": lanes_versions,
    "paper.approvals": paper_approvals,
    "paper.start": paper_start,
    "paper.stop": paper_stop,
    "paper.shutdown": paper_shutdown,
    "paper.strategy_stop": paper_strategy_stop,
    "paper.transition": paper_transition,
    "paper.install": paper_install,
    "paper.activate": paper_activate,
    "lanes.installations": lanes_installations,
    "lanes.history": lanes_history,
    "research.prepare_example": research_prepare_example,
    "research.reserve": research_reserve,
    "research.submit": research_submit,
    "research.cancel": research_cancel,
    "research.activity": research_activity,
    "research.pending": research_pending,
    "research.datasets": research_datasets,
    "research.dataset_register": research_dataset_register,
    "research.strategies": research_strategies,
    "research.strategy_compose": research_strategy_compose,
    "research.targets": research_targets,
    "research.target_register": research_target_register,
    "settings.snapshot": settings_snapshot,
    "settings.proxy_set": settings_proxy_set,
    "settings.resources": settings_resources,
    "settings.activity": settings_activity,
    "settings.storage": settings_storage,
    "settings.update": settings_update,
    "settings.preferences": settings_preferences,
    "settings.probe": settings_probe,
    "settings.ai_permissions": ai_permissions_get,
    "settings.ai_connection": ai_connection_get,
    "settings.ai_permissions_set": ai_permissions_set,
    "accounts.status": accounts_status,
    "accounts.observations": accounts_observations,
    "accounts.refresh": accounts_refresh,
    "accounts.setup_start": accounts_setup_start,
}


def hello(_params):
    return {
        "schema": SCHEMA,
        "stage": "D3-custom-setup",
        "pid": os.getpid(),
        "methods": sorted(METHODS),
        "capture_roots": list(map(str, capture_roots())),
        "research_configured": research_configured(),
    }


def handle(line):
    request_id = None
    try:
        request = json.loads(line)
        if not isinstance(request, dict):
            raise BridgeFault("REQUEST_INVALID")
        request_id = request.get("id")
        method = request.get("method")
        params = request.get("params") or {}
        if not isinstance(params, dict):
            raise BridgeFault("PARAMS_INVALID")
        if method == "hello":
            payload = hello(params)
        elif method in ("personal.accounts", "personal.account_stop"):
            # An interrupted upgrade must not strand the operator. These
            # handlers preserve account discovery and exact-target STOP only.
            payload = METHODS[method](params)
        elif method in METHODS:
            with selected_dispatch(ROOT, HERE):
                payload = METHODS[method](params)
        else:
            raise BridgeFault("METHOD_NOT_FOUND", str(method)[:80])
        return {"id": request_id, "ok": True, "result": safe(payload)}
    except SelectionError as fault:
        return {"id": request_id, "ok": False,
                "error": {"code": "INSTALL_IDENTITY_UNVERIFIED", "detail": str(fault)}}
    except BridgeFault as fault:
        return {"id": request_id if isinstance(request, dict) else None, "ok": False,
                "error": {"code": fault.code, "detail": fault.detail}}
    except Exception as error:  # Never leak a traceback to the renderer.
        code = getattr(error, "code", None) or type(error).__name__.upper()[:64]
        detail = getattr(error, "detail", "") or str(error)
        print(traceback.format_exc(), file=sys.stderr, flush=True)
        failure = {"code": str(code)[:64], "detail": str(detail)[:300]}
        context = getattr(error, "context", None)
        if isinstance(context, dict):
            failure["context"] = safe(context)
        return {"id": request_id if isinstance(request, dict) else None, "ok": False,
                "error": failure}


def main():
    proxy, source = effective_proxy()
    if source == "desktop":
        os.environ["MYRMEON_EXCHANGE_PROXY"] = proxy
    try:
        print(json.dumps({"ok": True, "event": "ready", "schema": SCHEMA}), flush=True)
        for line in sys.stdin:
            if len(line) > MAX_INPUT:
                print(json.dumps({"id": None, "ok": False, "error": {"code": "REQUEST_TOO_LARGE", "detail": ""}}), flush=True)
                continue
            line = line.strip()
            if not line:
                continue
            print(json.dumps(handle(line), ensure_ascii=False), flush=True)
    except (BrokenPipeError, OSError):
        # Never retry after a disconnect. Submitted actions have their own receipts.
        return


if __name__ == "__main__":
    main()
