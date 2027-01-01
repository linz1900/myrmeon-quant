"""Small, bounded Backtest lifecycle facts stored alongside the owning task.

A trace is diagnostic evidence. Only the ledger and a verified native report can
decide the outcome. This module does no IO and never follows a path in a task.
"""

from __future__ import annotations

import json
from pathlib import Path

SCHEMA = "myrmeon-backtest-diagnostics/1"
_TERMINAL = {"SUCCEEDED", "ABORTED", "REFUSED", "CANCELLED", "FAILED", "INTERRUPTED"}
_STATES = _TERMINAL | {"QUEUED", "RUNNING"}
_STAGES = {
    "QUEUED": {"QUEUED"},
    "CLAIMED": {"RUNNING"},
    "STARTED": {"RUNNING"},
    "CANCEL_REQUESTED": {"QUEUED", "RUNNING"},
    "FINISHED": _TERMINAL,
}
_FRAME = {
    ("myrmeon_mcp_server.py", "step_queue"),
    ("myrmeon_mcp_rustbridge.py", "spawn_backtest"),
    ("myrmeon_mcp_ledger.py", "finalize_backtest_task"),
}
_NATIVE = {
    0: {"COMPLETE"},
    1: {
        "INVALID_INPUT",
        "INVALID_JSON",
        "INVALID_DECIMAL",
        "UNSUPPORTED",
        "CALLBACK_FAILED",
        "DEADLINE_EXCEEDED",
        "LIMIT_EXCEEDED",
        "ARITHMETIC_ERROR",
        "INSUFFICIENT_FUNDS",
        "INSUFFICIENT_INVENTORY",
        "CONFLICT",
        "NOT_FOUND",
        "MODE_VIOLATION",
        "RUNTIME_ERROR",
        "INVALID_OUTCOME",
    },
    2: {"USAGE"},
    3: {
        "ABORTED",
        "EVENT_LIMIT",
        "DECISION_LIMIT",
        "FILL_LIMIT",
        "NON_DETERMINISTIC",
        "PERP_MAINTENANCE_MARGIN_BREACH",
    },
    4: {"DATA_QUALITY_REFUSED", "REFUSED"},
}
_CODES = set().union(*_NATIVE.values()) | {
    "NONE",
    "USER_CANCELLED",
    "BINARY_MISSING",
    "BACKTEST_CONFIG_CHANGED",
    "BACKTEST_RUNNER_CHANGED",
    "BACKTEST_START_FAILED",
    "BACKTEST_OWNER_STOPPED",
    "BACKTEST_REPORT_MISSING",
    "REPLAY_USAGE_ERROR",
    "REPLAY_FAILED",
    "INVALID_CONFIG",
    "INVALID_BACKTEST_CONFIG",
    "INVALID_RESEARCH_PROFILE",
    "FAILED",
    "UNKNOWN",
    "REPORT_INVALID",
    "DETERMINISM_FAILURE",
    "CANCELLED",
}


def _integer(value, low=0, high=2**63):
    return value if type(value) is int and low <= value < high else None


def _code(value, allowed):
    return value if isinstance(value, str) and value in allowed else "UNKNOWN"


def _frames(rows):
    if not isinstance(rows, list):
        return []
    result = []
    for item in rows[:3]:
        if not isinstance(item, dict):
            continue
        file, function = item.get("file"), item.get("function")
        line = _integer(item.get("line"), 1, 1_000_001)
        if line and isinstance(file, str) and isinstance(function, str) and (file, function) in _FRAME:
            result.append({"file": file, "function": function, "line": line})
    return result


def failure_frames(exc):
    """Never collect source text, absolute paths, arguments or exception text."""
    frames = []
    tb = exc.__traceback__
    while tb and len(frames) < 3:
        code = tb.tb_frame.f_code
        name = Path(code.co_filename).name
        if (name, code.co_name) in _FRAME:
            frames.append({"file": name, "function": code.co_name, "line": tb.tb_lineno})
        tb = tb.tb_next
    return frames


def replay_hint(stderr, exit_code):
    """Accept only a recognized FINISH event consistent with the observed process exit."""
    if type(exit_code) is not int or exit_code not in _NATIVE:
        return None
    for line in reversed(stderr[:1200].splitlines()):
        if not line.startswith("{"):
            continue
        try:
            event = json.loads(line)
        except (ValueError, RecursionError):
            continue
        if (
            isinstance(event, dict)
            and event.get("schema") == "myrmeon-replay-diagnostic/1"
            and event.get("stage") == "FINISH"
            and type(event.get("exit_code")) is int
            and event["exit_code"] == exit_code
            and _code(event.get("code"), _NATIVE[exit_code]) != "UNKNOWN"
        ):
            return event["code"]
    return None


def _event(stage, state, at_ns, code=None, exit_code=None, native_code=None):
    row = {
        "stage": stage,
        "state": state,
        "at_ns": _integer(at_ns),
        "code": None if code is None else _code(code, _CODES),
        "exit_code": _integer(exit_code, -(2**31), 2**32),
    }
    if (
        stage == "FINISHED"
        and isinstance(native_code, str)
        and native_code in _NATIVE.get(row["exit_code"], set())
    ):
        row["native_code"] = native_code
    return row


def view(task):
    """Project stored facts again at the API boundary, including on historical tasks."""
    state = _code(task.get("state"), _STATES)
    trace = task.get("diagnostics")
    snapshot = {
        "schema": SCHEMA,
        "task_id": task["task_id"],
        "state": state,
        "history": "SNAPSHOT",
        "events": [],
        "frames": [],
    }
    if not isinstance(trace, dict) or trace.get("schema") != SCHEMA:
        return snapshot
    rows = trace.get("events")
    if not isinstance(rows, list) or not 1 <= len(rows) <= len(_STAGES):
        return snapshot
    events = []
    remaining = tuple(_STAGES)
    for row in rows:
        if not isinstance(row, dict):
            return snapshot
        stage = _code(row.get("stage"), _STAGES)
        status = _code(row.get("state"), _STATES)
        if (
            stage not in remaining
            or status not in _STAGES[stage]
            or (events and events[-1]["state"] == "RUNNING" and status == "QUEUED")
        ):
            return snapshot
        remaining = remaining[remaining.index(stage) + 1 :]
        events.append(
            _event(
                stage,
                status,
                row.get("at_ns"),
                row.get("code"),
                row.get("exit_code"),
                row.get("native_code"),
            )
        )
    if events[-1]["state"] != state:
        return snapshot
    complete = trace.get("history") == "RECORDED" and events[0]["stage"] == "QUEUED"
    return {
        **snapshot,
        "history": "RECORDED" if complete else "PARTIAL",
        "events": events,
        "frames": _frames(trace.get("frames")),
    }


def record(task, previous):
    """Capture each observed transition once, in the same write as the task itself."""
    if task.get("task_type") != "BACKTEST":
        return
    state = task.get("state")
    if not isinstance(state, str) or state not in _STATES:
        return
    old = previous or {}
    prior = view(old) if previous else {}
    events = prior.get("events", [])
    frames = task.pop("_diagnostic_frames", None)
    hint = task.pop("_native_code", None)
    task.pop("diagnostics", None)
    recorded = prior.get("history") == "RECORDED"
    if previous is None and state == "QUEUED":
        events.append(_event("QUEUED", state, task.get("created_at_ns")))
        recorded = True
    if state == "RUNNING" and old.get("state") == "QUEUED":
        events.append(_event("CLAIMED", state, task.get("started_at_ns")))
    if state == "RUNNING" and task.get("runner_pid") and not old.get("runner_pid"):
        events.append(_event("STARTED", state, task.get("runner_started_at_ns")))
    request = task.get("cancel_request")
    if (
        isinstance(request, dict)
        and not old.get("cancel_request")
        and old.get("state") in ("QUEUED", "RUNNING")
    ):
        events.append(_event("CANCEL_REQUESTED", old["state"], request.get("requested_at_ns")))
    if state in _TERMINAL and old.get("state") not in _TERMINAL and previous:
        events.append(
            _event(
                "FINISHED",
                state,
                task.get("finished_at_ns"),
                task.get("outcome_reason"),
                task.get("exit_code"),
                hint,
            )
        )
    if events:
        task["diagnostics"] = {
            "schema": SCHEMA,
            "history": "RECORDED" if recorded else "PARTIAL",
            "events": events[: len(_STAGES)],
            "frames": _frames(frames) if frames else prior.get("frames", []),
        }
