"""Byte ranges over a terminal, canonical Rust replay report."""
import base64
import hashlib
import json
import re

from myrmeon_mcp_ledger import (
    atomic_write_text, backtest_presentation, canonical_json, has_report_proof, read_json, sha256_bytes, sha256_text,
)
from myrmeon_mcp_rustbridge import BridgeError

SPACE = re.compile(rb"\s*")
STRUCTURE = re.compile(rb'["\[\]{}]')
SCALAR_END = re.compile(rb"[,}\s]")


def _after_string(source, start):
    mark = source.find(b'"', start + 1)
    while mark != -1:
        slash = mark - 1
        while slash > start and source[slash] == 92:
            slash -= 1
        if (mark - 1 - slash) % 2 == 0:
            return mark + 1
        mark = source.find(b'"', mark + 1)
    raise ValueError("unterminated report string")


def _after_value(source, start):
    first = source[start]
    if first == 34:
        return _after_string(source, start)
    if first not in (91, 123):
        end = SCALAR_END.search(source, start)
        if end is None or end.start() == start:
            raise ValueError("invalid report value")
        return end.start()
    stack = [93 if first == 91 else 125]
    cursor = start + 1
    while stack:
        token = STRUCTURE.search(source, cursor)
        if token is None:
            raise ValueError("incomplete nested report field")
        at = token.start()
        value = source[at]
        cursor = at + 1
        if value == 34:
            cursor = _after_string(source, at)
        elif value in (91, 123):
            stack.append(93 if value == 91 else 125)
        elif stack.pop() != value:
            raise ValueError("mismatched report delimiters")
    return cursor


def report_index(source, digest):
    """Reproducible byte ranges. Only a digest anchored in the terminal task authorizes reuse."""
    fields = {}
    cursor = SPACE.match(source, 3 if source.startswith(b"\xef\xbb\xbf") else 0).end()
    if source[cursor:cursor + 1] != b"{":
        raise ValueError("report root must be an object")
    cursor = SPACE.match(source, cursor + 1).end()
    while source[cursor:cursor + 1] != b"}":
        if source[cursor:cursor + 1] != b'"':
            raise ValueError("invalid report field name")
        end = _after_string(source, cursor)
        key = json.loads(source[cursor:end])
        cursor = SPACE.match(source, end).end()
        if source[cursor:cursor + 1] != b":" or key in fields:
            raise ValueError("invalid or duplicate report field")
        start = SPACE.match(source, cursor + 1).end()
        end = _after_value(source, start)
        fields[key] = {"start": start, "size": end - start, "sha256": hashlib.sha256(memoryview(source)[start:end]).hexdigest()}
        cursor = SPACE.match(source, end).end()
        if source[cursor:cursor + 1] == b"}":
            break
        if source[cursor:cursor + 1] != b",":
            raise ValueError("invalid report field separator")
        cursor = SPACE.match(source, cursor + 1).end()
    if SPACE.match(source, cursor + 1).end() != len(source):
        raise ValueError("incomplete native report")
    outcome = fields.get("outcome")
    summary = None
    if outcome and outcome["size"] <= 32768:
        summary = json.loads(source[outcome["start"]:outcome["start"] + outcome["size"]])
    return {"schema": "myrmeon-native-report-index/1", "size_bytes": len(source),
            "sha256": digest, "fields": fields,
            "field_names": list(fields), "outcome": summary}


def _cached_index(index_path, task):
    try:
        index = read_json(index_path)
        if (index and index.get("sha256") == task["report_sha256"]
                and index.get("size_bytes") == task["report_size_bytes"]
                and sha256_text(canonical_json(index)) == task["report_index_sha256"]):
            return index
    except (OSError, ValueError, RecursionError):
        pass  # A missing or damaged sidecar can be recreated from verified original bytes.
    return None


def _verify(task, size, digest):
    if size != task["report_size_bytes"] or digest != task["report_sha256"]:
        raise BridgeError("NATIVE_REPORT_CHANGED", task["task_id"])


def _verified_slice(report, task, start, stop):
    # Do not seek back after hashing. Only release bytes from the stream just verified.
    digest = hashlib.sha256()
    offset = 0
    data = bytearray()
    while chunk := report.read(1 << 20):
        end = offset + len(chunk)
        if end > task["report_size_bytes"]:
            raise BridgeError("NATIVE_REPORT_CHANGED", task["task_id"])
        digest.update(chunk)
        if start < end and stop > offset:
            data.extend(chunk[max(0, start - offset):stop - offset])
        offset = end
    _verify(task, offset, digest.hexdigest())
    return data


def page(report_path, index_path, task, args):
    if not has_report_proof(task):
        raise BridgeError("NATIVE_REPORT_UNVERIFIED", task["task_id"])
    if report_path is None:
        raise BridgeError("NATIVE_REPORT_UNAVAILABLE", task["task_id"])
    index = _cached_index(index_path, task)
    start = args.get("offset", 0)
    try:
        with report_path.open("rb") as report:
            source = None
            if index is None:
                source = report.read(task["report_size_bytes"] + 1)
                _verify(task, len(source), sha256_bytes(source))
                index = report_index(source, task["report_sha256"])
                serialized = canonical_json(index)
                if sha256_text(serialized) != task["report_index_sha256"]:
                    raise BridgeError("NATIVE_REPORT_INDEX_MISMATCH", task["task_id"])
                try:
                    atomic_write_text(index_path, serialized)
                except OSError:
                    pass  # An unwritable cache cannot invalidate a verified report.
            selected = index
            if "field" in args:
                selected = index["fields"].get(args["field"])
                if selected is None:
                    raise BridgeError("FIELD_NOT_FOUND", args["field"])
            size = selected["size"] if "field" in args else index["size_bytes"]
            begin = selected.get("start", 0) + min(start, size)
            end = begin + min(args.get("limit", 32768), max(0, size - start))
            data = (source[begin:end] if source is not None
                    else _verified_slice(report, task, begin, end))
    except OSError as error:
        raise BridgeError("NATIVE_REPORT_UNAVAILABLE", task["task_id"]) from error
    next_offset = start + len(data) if start + len(data) < size else None
    outcome = index["outcome"]
    if outcome is None:
        outcome = {"status": task.get("outcome_status"), "reason": task.get("outcome_reason")}
        if "outcome" in index["fields"]:
            outcome["full_detail_field"] = "outcome"
    reply = {"task_id": task["task_id"], "state": task.get("state"), **backtest_presentation(task),
             "outcome": outcome, "fields": index["field_names"],
             "report_sha256": task["report_sha256"], "report_size_bytes": task["report_size_bytes"],
             "size_bytes": size, "sha256": selected["sha256"], "offset": start, "next_offset": next_offset}
    if "field" in args:
        reply["field"] = args["field"]
    if start == 0 and len(data) == size:
        reply["result"] = json.loads(data)
    else:
        reply["base64"] = base64.b64encode(data).decode("ascii")
    return reply
