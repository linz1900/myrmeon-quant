"""Private local import discovery. Originals never depend on the search index."""

from contextlib import contextmanager
from decimal import Decimal
from hashlib import sha256
import json
from pathlib import Path
import re
import sqlite3
import stat

if __package__:
    from .myrmeon_source_archive import archive_bytes, inspect_table, open_object, read_bytes, verify_object
else:
    from myrmeon_source_archive import archive_bytes, inspect_table, open_object, read_bytes, verify_object


class ImportChanged(ValueError):
    """A view is stale. Never retry the mutation with another revision."""


def _check(condition):
    if not condition:
        raise ValueError("Invalid local data request")


def _pin(key):
    _check(type(key) is str and re.fullmatch("[a-f0-9]{64}", key))
    return key


def _encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)


def _index(root):
    return root / "imports-v1.sqlite3"


@contextmanager
def _connect(root, *, write=False, create=False):
    path = _index(root)
    for item, kind in [(root, stat.S_ISDIR), (path, stat.S_ISREG)]:
        try:
            st = item.lstat()
        except FileNotFoundError:
            if item == path and create:
                continue
            if not write:
                yield None
                return
            raise
        _check(kind(st.st_mode) and not getattr(st, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
    mode = "rwc" if create else ("rw" if write else "ro")
    db = None
    try:
        db = sqlite3.connect(path.absolute().as_uri() + "?mode=" + mode, uri=True, timeout=3)
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA trusted_schema=OFF")
        with db:
            db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            if create:
                db.execute("""CREATE TABLE IF NOT EXISTS imports (
                    receipt TEXT PRIMARY KEY, revision INTEGER NOT NULL, trashed INTEGER NOT NULL,
                    summary TEXT NOT NULL, terms TEXT NOT NULL)""")
                db.execute("""CREATE TABLE IF NOT EXISTS columns_v1 (
                    receipt TEXT NOT NULL, ordinal INTEGER NOT NULL, path TEXT NOT NULL,
                    metadata TEXT NOT NULL, terms TEXT NOT NULL, PRIMARY KEY(receipt,ordinal))""")
                db.execute("""CREATE TABLE IF NOT EXISTS changes (
                    receipt TEXT NOT NULL, revision INTEGER NOT NULL, trashed INTEGER NOT NULL,
                    PRIMARY KEY(receipt,revision))""")
            yield db
    except sqlite3.Error as exc:
        raise ValueError("Import index unavailable") from exc
    finally:
        if db is not None:
            db.close()


def _words(*values):
    return "\n".join(str(v).replace("~1", "/").replace("~0", "~").casefold()
                     for v in values if v is not None)


def register_receipt(root: Path, receipt: dict, *, before_commit=None) -> str:
    """Publish a complete receipt once. Reimport never brings back a removed record."""
    key = archive_bytes(root, _encode(receipt).encode())
    byte_count = verify_object(root, _pin(receipt["raw_sha256"]))
    fields, targets = receipt.get("fields", []), receipt.get("targets", {})
    normalized = receipt["status"] == "NORMALIZED"
    route = receipt.get("route", {})
    summary = {k: receipt.get(k) for k in ("raw_sha256", "status", "provider", "symbol", "format",
                                          "first_ns", "last_ns")}
    summary.update({k: route.get(k) for k in ("source", "venue", "listing")})
    summary.update(receipt_sha256=key, bytes=byte_count, field_count=len(fields),
                   rows=receipt.get("count", 0), mapped_count=len(targets) if normalized else 0)
    native = receipt.get("native") or ""
    terms = _words(*summary.values(), native, native.replace("-", "/"), receipt.get("model"))
    with _connect(root, write=True, create=True) as db:
        if "parent" in receipt:
            parent = _find(db, receipt["parent"])
            if (parent["trashed"] or parent["revision"] != receipt["parent_revision"]
                    or parent["raw_sha256"] != receipt["raw_sha256"]):
                raise ImportChanged()
        if db.execute("SELECT 1 FROM imports WHERE receipt=?", (key,)).fetchone():
            return key
        db.execute("INSERT INTO imports VALUES (?,1,0,?,?)", (key, _encode(summary), terms))
        db.execute("INSERT INTO changes VALUES (?,1,0)", (key,))
        for n, field in enumerate(fields):
            target = targets.get(field)
            usage = ("UNVERIFIED" if receipt["status"] == "REJECTED" else
                     "MAPPED" if normalized and target else "RETAINED_ONLY")
            meta = dict(field=field, usage=usage, target=target, **receipt["counts"][field])
            db.execute("INSERT INTO columns_v1 VALUES (?,?,?,?,?)",
                       (key, n, field, _encode(meta), _words(field, target, usage)))
        if before_commit is not None and not before_commit():
            raise ImportChanged()
    return key


def retain_table(root: Path, raw: bytes, *, format: str, provider: str, source: str,
                 symbol: str, venue=None, listing=None):
    """Catalog arbitrary CSV or JSONL before a projection exists. No inferred trading rights."""
    raw_id = archive_bytes(root, raw)
    _check(all(type(x) is str and 0 < len(x.encode()) <= 128 for x in (format, provider, source, symbol)))
    _check(all(x is None or type(x) is str and 0 < len(x.encode()) <= 128 for x in (venue, listing)))
    receipt = dict(schema="local-table-import/1", raw_sha256=raw_id, format=format, provider=provider,
                   symbol=symbol, route=dict(source=source, venue=venue, listing=listing))
    try:
        table = inspect_table(raw, format=format)
        receipt.update(status="RAW_ONLY", count=len(table["rows"]), fields=table["fields"], counts=table["counts"])
    except (ValueError, RecursionError, OverflowError):
        receipt.update(status="REJECTED")
    key = register_receipt(root, receipt)
    return {"receipt": receipt, "receipt_sha256": key}


def _window(offset, limit, cap, max_offset=100000):
    _check(type(offset) is int and 0 <= offset <= max_offset and type(limit) is int and 1 <= limit <= cap)


def _row(r):
    return dict(json.loads(r["summary"]), revision=r["revision"], trashed=bool(r["trashed"]))


def _page(rows, offset, limit, convert):
    return dict(items=[convert(r) for r in rows[:limit]], next_offset=offset+limit if len(rows) > limit else None)


def _query(db, *, query, offset, limit, trashed, columns):
    _check(type(query) is str and len(query) <= 128 and type(trashed) is bool)
    if db is None:
        return dict(items=[], next_offset=None)
    sql = "SELECT i.*"
    if columns:
        sql += ", c.metadata FROM imports i LEFT JOIN columns_v1 c ON i.receipt=c.receipt"
    else:
        sql += " FROM imports i"
    sql += " WHERE i.trashed=?"
    values = [int(trashed)]
    for term in query.casefold().split():
        sql += " AND (instr(i.terms,?) OR "
        if columns:
            sql += "instr(c.terms,?))"
        else:
            sql += "EXISTS (SELECT 1 FROM columns_v1 c WHERE c.receipt=i.receipt AND instr(c.terms,?)))"
        values.extend([term, term])
    sql += " ORDER BY i.rowid DESC" + (", c.ordinal" if columns else "") + " LIMIT ? OFFSET ?"
    results = db.execute(sql, [*values, limit+1, offset]).fetchall()
    def convert(r):
        info = _row(r)
        if columns:
            info.update(json.loads(r["metadata"]) if r["metadata"] else dict(field=None, usage="UNVERIFIED"))
        return info
    return _page(results, offset, limit, convert)


def search_local_data(root: Path, *, query="", offset=0, limit=10):
    """One result per matching field. No raw values, account access or execution."""
    _window(offset, limit, 20)
    with _connect(root) as db:
        return _query(db, query=query, offset=offset, limit=limit, trashed=False, columns=True)


def _find(db, key):
    if db is None:
        raise ImportChanged()
    result = db.execute("SELECT * FROM imports WHERE receipt=?", (_pin(key),)).fetchone()
    if result is None:
        raise ImportChanged()
    return _row(result)


def verify_archived_inputs(root: Path, receipt: dict):
    """Verify current data availability without running the converter or Replay."""
    verify_object(root, receipt["raw_sha256"])
    for name in ("mapping_sha256", "rows_sha256"):
        if receipt["status"] == "NORMALIZED" or name in receipt:
            verify_object(root, receipt[name])


def manage_imports(root: Path, params: dict):
    """Desktop-only visibility changes use compare-and-set on the exact import."""
    _check(type(params) is dict)
    action = params.get("action")
    if action in ("list", "fields"):
        offset, limit = params.get("offset"), params.get("limit")
        _window(offset, limit, 50)
        with _connect(root) as db:
            if action == "list":
                _check(set(params) == {"action","query","trashed","offset","limit"})
                return _query(db, query=params["query"], trashed=params["trashed"],
                              offset=offset, limit=limit, columns=False)
            _check(set(params) == {"action","receipt_sha256","offset","limit"})
            key = params["receipt_sha256"]
            _find(db, key)
            rows = db.execute("SELECT metadata FROM columns_v1 WHERE receipt=? ORDER BY ordinal LIMIT ? OFFSET ?",
                              (key, limit+1, offset)).fetchall()
            return _page(rows, offset, limit, lambda item: json.loads(item[0]))
    _check(action in ("trash","restore") and set(params) == {"action","expected_revision","receipt_sha256"})
    key, revision = _pin(params["receipt_sha256"]), params["expected_revision"]
    _check(type(revision) is int and 0 < revision < 2**53 - 1)
    hidden = int(action == "trash")
    with _connect(root, write=True) as db:
        if not hidden:
            receipt = json.loads(read_bytes(root, key))
            verify_archived_inputs(root, receipt)
        changed = db.execute("UPDATE imports SET trashed=?,revision=revision+1 "
                             "WHERE receipt=? AND revision=? AND trashed<>?", (hidden, key, revision, hidden))
        if changed.rowcount != 1:
            raise ImportChanged()
        db.execute("INSERT INTO changes VALUES (?,?,?)", (key, revision+1, hidden))
        return _find(db, key)


def check_active_revisions(root: Path, revisions: dict[str, int]):
    """Check all members of a local selection against one SQLite read snapshot."""
    with _connect(root) as db:
        for key, revision in revisions.items():
            current = _find(db, key)
            if current["trashed"] or current["revision"] != revision:
                raise ImportChanged()


def active_receipt(root: Path, key: str):
    """Read only an active, verified registration. Hidden inputs cannot be reused implicitly."""
    with _connect(root) as db:
        info = _find(db, key)
        _check(not info["trashed"])
        receipt = json.loads(read_bytes(root, key))
        _check(receipt["status"] == info["status"] and receipt["raw_sha256"] == info["raw_sha256"])
        return info["revision"], receipt


def _cell(item, path):
    if path == "":
        return {"type": "object", "size": len(item)}
    for token in path[1:].split("/"):
        key = token.replace("~1", "/").replace("~0", "~")
        if type(item) is dict and key in item:
            item = item[key]
        elif type(item) is list and re.fullmatch(r"0|[1-9][0-9]{0,8}", key) and int(key) < len(item):
            item = item[int(key)]
        else:
            return {"type":"missing"}
    # A path can be a leaf on one row and a parent on another. Never expose
    # unselected descendants when the shape evolves.
    if type(item) in (dict, list):
        return dict(type="object" if type(item) is dict else "array", size=len(item))
    if item is None:
        return {"type":"null"}
    if type(item) in (Decimal, int):
        return dict(type="number", value=str(item))
    return dict(type="boolean" if type(item) is bool else "text", value=item)


def csv_pages(root, receipt, offset, limit):
    """Check each source slice and the exact header against the pinned registration."""
    index = receipt["csv_index"]
    end = min(offset + limit, receipt["count"])
    with open_object(root, receipt["raw_sha256"]) as stream:
        _check(stream.seek(0, 2) == index["bytes"])
        stream.seek(0)
        header = stream.read(index["header_bytes"])
        for page in index["pages"]:
            start = page["start"]
            if start >= end:
                break
            if start + page["count"] <= offset:
                continue
            stream.seek(page["position"])
            raw = header + stream.read(page["length"])
            _check(sha256(raw).hexdigest() == page["sha256"])
            yield page, raw


def _source_page(root, receipt, offset, limit):
    if "csv_index" not in receipt:
        table = inspect_table(read_bytes(root, receipt["raw_sha256"]), format=receipt["format"])
        _check(table["counts"] == receipt["counts"] and len(table["rows"]) == receipt["count"])
        return table["rows"][offset:offset+limit]
    end = min(offset + limit, receipt["count"])
    selected = []
    for page, raw in csv_pages(root, receipt, offset, limit):
        start = page["start"]
        table = inspect_table(raw, format="csv")
        _check(table["fields"] == receipt["fields"] and len(table["rows"]) == page["count"])
        selected.extend(table["rows"][max(0, offset-start):end-start])
    _check(len(selected) == max(0, end-offset))
    return selected


def read_local_fields(root: Path, *, receipt_sha256, fields, offset=0, limit=10):
    """Read selected fields from verified source bytes, preserving null and missing."""
    _window(offset, limit, 50, 2**53 - 1)
    _check(type(fields) is list and 1 <= len(fields) <= 12
           and all(type(p) is str and (not p or p.startswith("/")) and len(p.encode()) <= 512 for p in fields)
           and len(set(fields)) == len(fields))
    with _connect(root) as db:
        info = _find(db, receipt_sha256)
        _check(not info["trashed"] and info["status"] in ("RAW_ONLY", "NORMALIZED"))
        receipt = json.loads(read_bytes(root, receipt_sha256))
        _check(receipt["status"] == info["status"] and info["raw_sha256"] == receipt["raw_sha256"]
               and receipt["schema"] in ("local-table-import/1", "local-quote-import/1", "local-dataset/1",
                                         "local-bar-csv/1", "local-bar-dataset/1")
               and set(fields) <= set(receipt["fields"]))
        records = _source_page(root, receipt, offset, limit)
        rows = [{p:_cell(row,p) for p in fields} for row in records]
        out = dict(receipt_sha256=receipt_sha256, fields=fields, rows=rows,
                   next_offset=offset+limit if offset+limit < receipt["count"] else None)
        _check(len(_encode(out).encode()) <= 65536)
        return out
