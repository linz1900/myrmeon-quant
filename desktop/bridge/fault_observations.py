"""Read bounded native diagnostics for a bridge-resolved lane. No account authority."""
from collections.abc import Iterable
import json
from pathlib import Path
import re

MAX_FILES = 8
TAIL_BYTES = 128 * 1024
MAX_ROWS = 30  # Independently for the run and for shared observations.
IDENTITY = re.compile(r"[A-Za-z0-9_:.-]{1,160}")  # faults.rs::identity
FIELDS = ("event_id", "source", "kind", "phase", "reason")
BINDING = ("mode", "scope", "logical_run")


def _identity(value):
    return isinstance(value, str) and IDENTITY.fullmatch(value) is not None


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate key")
    return result


def _observation(line):
    row = json.loads(line.decode("utf-8"), object_pairs_hook=_unique)
    if (not isinstance(row, dict) or row.get("schema") != "myrmeon-fault-observation/1"
            or not all(_identity(row.get(key)) for key in FIELDS)
            or not all(key in row and (row[key] is None or _identity(row[key])) for key in BINDING)
            or type(row.get("observed_at_ns")) is not int
            or not 0 <= row["observed_at_ns"] < 2**63):
        raise ValueError("invalid fault observation")
    # Keep native codes and identities only. Never forward arbitrary evidence or paths.
    return {key: row[key] for key in (*FIELDS, *BINDING, "observed_at_ns")}


def read_observations(paths: Iterable[Path], *, mode: str, scope: str, logical_run: str) -> dict:
    """Inputs come from trusted local configuration, never renderer-supplied paths.

    A native null run is unassigned, even when mode and scope match. Shared
    records must match every non-null selector they carry. Run records need all three.
    """
    if not all(map(_identity, (mode, scope, logical_run))):
        raise ValueError("invalid fault selection")
    events = {}
    files_read = 0
    partial = False
    for index, path in enumerate(paths):
        if index >= MAX_FILES:
            partial = True
            break
        if not isinstance(path, Path) or not path.name.endswith(".faults.jsonl"):
            raise ValueError("invalid fault path")
        try:
            with path.open("rb") as handle:
                size = handle.seek(0, 2)
                start = max(0, size - TAIL_BYTES)
                handle.seek(max(0, start - 1))
                fragment = start > 0 and handle.read(1) != b"\n"
                data = handle.read(size - start)
        except OSError:
            partial = True
            continue
        files_read += 1
        lines = data.split(b"\n")
        partial |= bool(start or lines[-1] or len(data) != size - start)
        for line in lines[int(fragment):-1]:
            if not line.strip():
                continue
            try:
                row = _observation(line)
            except (ValueError, RecursionError):
                partial = True
                continue
            event_id = row["event_id"]
            # A conflicting identity must never win by file order.
            if events.setdefault(event_id, row) != row:
                events[event_id] = None
                partial = True

    run, shared = [], []
    for row in events.values():
        if row is None:
            continue
        if row["logical_run"] is None:
            if row["mode"] in (None, mode) and row["scope"] in (None, scope):
                shared.append(dict(row, attribution="SHARED"))
        elif (row["mode"], row["scope"], row["logical_run"]) == (mode, scope, logical_run):
            run.append(dict(row, attribution="RUN"))
    for rows in (run, shared):
        rows.sort(key=lambda row: (row["observed_at_ns"], row["event_id"]), reverse=True)
        partial |= len(rows) > MAX_ROWS
        del rows[MAX_ROWS:]
        for row in rows:
            row["observed_at_ns"] = str(row["observed_at_ns"])  # Lossless in JavaScript.
    return {"run": run, "shared": shared, "partial": partial or not files_read, "files_read": files_read}
