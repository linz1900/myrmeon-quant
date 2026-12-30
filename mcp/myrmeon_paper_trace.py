"""Bounded, installation-scoped reads of managed PAPER worker diagnostics."""
from __future__ import annotations

from collections import deque
import json
from pathlib import Path
import re

SCHEMA = "myrmeon-worker-trace/1"
ENVELOPE = {"schema", "strategy", "run", "pid"}
MAX_ROW = 2_000_000
TAIL_BYTES = 512_000
EVENT_FIELDS = {"kind", "ordinal", "typed", "logical_ns", "cut_source_identity", "cut_apply_sequence",
                "cut_digest", "decision_logical_ns", "execution_observed_ns", "execution_price_ref",
                "execution_available_at_ns", "execution_original_deadline_ns", "cut_published_utc_ns",
                "cut_handled_wall_ns", "reader_to_worker_ns", "events_applied", "event_occurrences",
                "values", "economic_cursor", "economic_revision", "accepted_cursor", "depth_shortfall",
                "engine_error", "adaptive_state", "component_diagnostics"}
CALLBACKS = ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_SENT", "ORDER_ACKNOWLEDGED",
             "FILL_APPLIED", "ORDER_TERMINAL", "RESERVATION_RELEASED")
REPORT_KEYS = {"venue", "instrument", "product", "side", "price", "qty", "fee", "fee_asset",
               "gross_quote", "kind", "state", "filled_qty", "released", "reduce_only",
               "close_only", "native_trade_id"}


def _digest(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value) is not None


def _count(value):
    return type(value) is int and 0 <= value < 2**63


def _install_id(value):
    return isinstance(value, str) and re.fullmatch("paper-[a-f0-9]{64}", value) is not None


def _trace_path(workers: Path, digest: str, install: str, layout: str) -> Path:
    if not _digest(digest) or not _install_id(install) or layout not in ("LEGACY", "INSTALLATION_V1"):
        raise ValueError("missing installation identity")
    directory = workers.parent.resolve() / workers.name / digest / "decisions"
    if layout == "INSTALLATION_V1":
        directory /= install
    expected = directory / "worker-trace.jsonl"
    if workers.suffix != ".workers" or expected.resolve() != expected:
        raise ValueError("unexpected trace location")
    return expected


def service_path(path: Path, digest: str, install: str, layout: str) -> Path:
    """The authenticated Service resolves the version and rules out ambiguous legacy paths."""
    depth = 3 if layout == "INSTALLATION_V1" else 2
    if len(path.parents) <= depth:
        raise ValueError("missing trace root")
    expected = _trace_path(path.parents[depth], digest, install, layout)
    if path.resolve() != expected:
        raise ValueError("unexpected trace location")
    return expected


def registry_path(registry: Path, envelope: dict, installed: dict) -> Path | None:
    """A legacy trace has a single owner only if its digest was never reused in that layout."""
    entries, history = envelope["entries"], envelope.get("history", {})
    if not isinstance(entries, dict) or not isinstance(history, dict):
        return None
    install, digest = installed["install_id"], installed["validation_digest"]
    if not _install_id(install) or not _digest(digest) or install in history:
        return None
    isolated = "trace_layout" in installed
    if isolated and installed["trace_layout"] != "INSTALLATION_V1":
        return None
    for records in (entries, history):
        for other in records.values():
            if other is installed or not isinstance(other, dict):
                continue
            if other.get("install_id") == install:
                return None
            if (not isolated and other.get("validation_digest") == digest
                    and other.get("trace_layout") != "INSTALLATION_V1"):
                return None
    return _trace_path(registry.with_suffix(".workers"), digest, install,
                       installed.get("trace_layout", "LEGACY"))


def _callback(event):
    # python_worker::observation deliberately exposes only selected report scalars.
    if not isinstance(event, dict) or event.keys() - {
            "kind", "epoch", "sequence", "time_ns", "order_id", "fill_ref", "report"}:
        return False
    report = event.get("report")
    return (event.get("kind") in CALLBACKS and _digest(event.get("order_id"))
            and ("fill_ref" not in event or _digest(event["fill_ref"]))
            and _count(event.get("epoch")) and _count(event.get("sequence")) and event["sequence"] > 0
            and type(event.get("time_ns")) is int and isinstance(report, dict)
            and all(type(v) is int if k == "time_ns" else k in REPORT_KEYS and type(v) in (str, bool)
                    for k, v in report.items()))


def _payload(row, fields):
    kind = row.get("kind")
    if kind == "STRATEGY_EVENT":
        return (fields == {"kind", "observed_wall_ns", "event"}
                and _count(row["observed_wall_ns"]) and _callback(row["event"]))
    if kind == "ADOPTION_GATED":
        return (fields == {"kind", "outcome", "input_cursor", "adoption_ids", "suppressed_actions", "state_after"}
                and row["outcome"] == "NO_ORDER" and _count(row["input_cursor"])
                and _count(row["suppressed_actions"]) and _digest(row["state_after"])
                and isinstance(row["adoption_ids"], list) and all(map(_digest, row["adoption_ids"])))
    if kind == "RECEIPT":
        return (fields == {"kind", "decision", "disposition", "orders", "economic_revision", "accepted_cursor"}
                and isinstance(row["decision"], str) and bool(row["decision"])
                and isinstance(row["disposition"], dict)
                and row["disposition"].get("disposition") in ("ACCEPTED", "NO_ORDER", "DUPLICATE", "REJECTED", "CONFLICT")
                and all(_count(row[key]) for key in ("orders", "economic_revision", "accepted_cursor")))
    if not _count(row.get("ordinal")) or type(row.get("typed")) is not bool:
        return False
    if kind in ("EVENT", "TYPED_EVENT"):
        return (fields <= EVENT_FIELDS and row["typed"] == (kind == "TYPED_EVENT")
                and type(row.get("logical_ns")) is int
                and isinstance(row.get("values"), list)
                and isinstance(row.get("component_diagnostics", {}), dict))
    if kind == "INTENT":
        return fields == {"kind", "ordinal", "typed", "actions"} and isinstance(row["actions"], list)
    if kind == "DECISION_GATED":
        return (fields == {"kind", "ordinal", "typed", "gate", "suppressed_actions"}
                and isinstance(row["gate"], dict) and isinstance(row["suppressed_actions"], list))
    return False


def unique_fields(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("ambiguous worker record")
    return obj


def _worker_json(value, depth=0):
    # Match native Json (signed integers, UTF-8, depth <= 64). A record that the
    # transport cannot serialize must never invalidate the rest of the page.
    if depth > 64:
        return False
    if isinstance(value, dict):
        return all(_worker_json(k, depth + 1) and _worker_json(v, depth + 1) for k, v in value.items())
    if isinstance(value, list):
        return all(_worker_json(v, depth + 1) for v in value)
    if isinstance(value, str):
        value.encode("utf-8")
        return True
    return value is None or type(value) is bool or (type(value) is int and -(2**63) <= value < 2**63)


def _decode(line, strategy, run, allow_legacy):
    try:
        if not line.lstrip().startswith(b"{"):
            return None
        row = json.loads(line.decode("utf-8"), object_pairs_hook=unique_fields)
        if not ENVELOPE.intersection(row):
            # Pre-envelope callbacks and adoption gates have installation evidence only.
            if not allow_legacy or row.get("kind") not in ("STRATEGY_EVENT", "ADOPTION_GATED"):
                return None
        elif (row.get("schema") != SCHEMA or row.get("strategy") != strategy or row.get("run") != run
              or not _count(row.get("pid")) or row["pid"] == 0):
            return None
        if not _payload(row, row.keys() - ENVELOPE) or not _worker_json(row):
            return None
        if "schema" not in row:
            row["legacy"] = "INSTALLATION_ONLY"
        return row
    except (ValueError, RecursionError):
        return None


def read_page(path: Path, strategy: str, run: str, *, offset=None, limit=25, tail_bytes=TAIL_BYTES,
              allow_legacy=False):
    """Read complete rows from a fixed byte window. Counts cover the scanned window only."""
    if not all(isinstance(field, str) and field.strip() for field in (strategy, run)):
        raise ValueError("missing trace identity")
    tail = offset is None
    with path.open("rb") as trace:
        size = trace.seek(0, 2)
        start = max(0, size - tail_bytes) if tail else min(offset, size)
        trace.seek(max(0, start - 1))
        starts_mid_row = fragment = start > 0 and trace.read(1) != b"\n"
        length = min(size - start, tail_bytes if tail else 2 * MAX_ROW)
        data = trace.read(length)
        if len(data) != length:
            raise OSError("trace shortened while reading")
    rows = deque(maxlen=limit)
    skipped = legacy = pos = 0
    pending = oversized = False
    while pos < len(data):
        end = data.find(b"\n", pos)
        if end < 0:
            if start + len(data) == size:
                pending = True
            elif fragment or len(data) - pos > MAX_ROW:
                # Advance through a corrupt oversized row without ever parsing its suffix.
                oversized = True
                pos = len(data)
            break
        row = None if fragment or end - pos > MAX_ROW else _decode(data[pos:end], strategy, run, allow_legacy)
        pos = end + 1
        if row is None:
            skipped += int(not (tail and fragment))
        else:
            rows.append(row)
            legacy += int("legacy" in row)
            if not tail and len(rows) == limit:
                break
        fragment = False
    cursor = start + pos
    coverage = {"start_offset": start, "size_bytes": size, "skipped_rows": skipped,
                "legacy_rows": legacy, "pending_tail": pending, "starts_mid_row": starts_mid_row,
                "ends_mid_row": pending or oversized}
    partial = skipped or legacy or pending or starts_mid_row or oversized
    return {"data": list(rows), "trace_status": "PARTIAL" if partial else "OBSERVED",
            "trace_coverage": coverage, "end_offset": cursor,
            "next_offset": cursor if cursor < size and not pending else None}
