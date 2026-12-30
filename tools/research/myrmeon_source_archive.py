"""Byte-exact private local archive and an independent, bounded table inspector.

The caller owns a trusted private root and archives each original before any
decoding or decompression. Digests detect corruption, not source authenticity.
Only inspection has table limits. No field is projected out of accepted rows.
"""
from decimal import Decimal, InvalidOperation
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import stat
import tempfile


_MAX_BYTES = 4 << 20
_MAX_ROWS = 4096
_MAX_PATHS = 65536
_MAX_PATH_BYTES = 16 << 20
_MAX_DEPTH = 64
_PLAIN_CELL = re.compile(r'[^",\r\n]*')


def _check_node(path, expected):
    info = path.lstat()
    if not expected(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError("Unexpected archive node")


def open_object(root: Path, digest: str):
    """Open a regular archive object. Callers must check the whole or selected page digest."""
    if type(digest) is not str or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("Invalid archive digest")
    _check_node(root, stat.S_ISDIR)
    path = root / digest
    _check_node(path, stat.S_ISREG)
    return path.open("rb")


def verify_object(root: Path, digest: str) -> int:
    """Check a complete object in bounded memory and return its byte count."""
    with open_object(root, digest) as stream:
        actual = sha256()
        while part := stream.read(1 << 20):
            actual.update(part)
        if actual.hexdigest() != digest:
            raise ValueError("Archive digest mismatch")
        return stream.tell()


def read_bytes(root: Path, digest: str) -> bytes:
    """Read a regular object by its exact lowercase SHA-256 and verify the bytes."""
    with open_object(root, digest) as stream:
        raw = stream.read()
    if sha256(raw).hexdigest() != digest:
        raise ValueError("Archive digest mismatch")
    return raw


def archive_bytes(root: Path, raw: bytes) -> str:
    """Publish complete originals atomically, with no replacement on collisions."""
    if type(raw) is not bytes:
        raise ValueError("Expected original bytes")
    return archive_stream(root, io.BytesIO(raw), sha256(raw).hexdigest())


def archive_stream(root: Path, source, digest: str) -> str:
    """Publish only after the complete binary stream agrees with the expected digest."""
    if type(digest) is not str or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("Invalid archive digest")
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    _check_node(root, stat.S_ISDIR)
    target = root / digest
    with tempfile.TemporaryDirectory(dir=root) as staging:
        path = Path(staging) / "original"
        with path.open("xb") as out:
            actual = sha256()
            while part := source.read(1 << 20):
                actual.update(part)
                out.write(part)
            if actual.hexdigest() != digest:
                raise ValueError("Source digest mismatch")
            out.flush()
            os.fsync(out.fileno())
        try:
            if os.name == "nt":
                os.rename(path, target)  # Windows rename fails if the target exists.
            else:
                os.link(path, target)  # POSIX rename would overwrite an existing file.
        except FileExistsError:
            pass
        verify_object(root, digest)
    return digest


def _csv_records(text):
    # Strict quoting, without changing the process-wide csv.field_size_limit.
    pos = 0
    while pos < len(text):
        cells = []
        while True:
            if text.startswith('"', pos):
                start = pos = pos + 1
                while True:
                    pos = text.find('"', pos)
                    if pos == -1:
                        raise ValueError("Unterminated CSV field")
                    if not text.startswith('""', pos):
                        break
                    pos += 2
                cells.append(text[start:pos].replace('""', '"'))
                pos += 1
            else:
                value = _PLAIN_CELL.match(text, pos)
                cells.append(value.group())
                pos = value.end()
            if len(cells) > _MAX_PATHS:
                raise ValueError("Too many CSV columns")
            if pos == len(text):
                break
            sep = text[pos]
            pos += 1
            if sep in "\r\n":
                if sep == "\r" and text.startswith("\n", pos):
                    pos += 1
                break
            if sep != ",":
                raise ValueError("Invalid CSV quoting")
        yield cells


def _csv_rows(header, records):
    for record in records:
        if len(record) != len(header):
            raise ValueError("CSV row width differs from header")
        yield dict(zip(header, record))


def _object(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ValueError("Duplicate JSON key")
        result[name] = value
    return result


def _invalid_constant(_):
    raise ValueError("Nonfinite JSON number")


def _json_rows(text):
    for line in io.StringIO(text):
        try:
            row = json.loads(line, object_pairs_hook=_object, parse_float=Decimal,
                             parse_constant=_invalid_constant)
        except (InvalidOperation, RecursionError) as exc:
            raise ValueError("Invalid JSON number or nesting depth") from exc
        if type(row) is not dict:
            raise ValueError("Expected a JSON object on every line")
        yield row


def _token(key):
    return str(key).replace("~", "~0").replace("/", "~1")


def _paths(value, path="", depth=0):
    if depth > _MAX_DEPTH:
        raise ValueError("Table nesting too deep")
    if type(value) is str:
        value.encode("utf-8")  # Reject unpaired JSON surrogate escapes.
    branch = type(value) in (dict, list) and bool(value)
    yield path, value, branch
    if branch:
        items = value.items() if type(value) is dict else enumerate(value)
        for key, child in items:
            yield from _paths(child, path + "/" + _token(key), depth + 1)


def inspect_table(raw: bytes, *, format: str) -> dict:
    """Inspect UTF-8 CSV or JSON Lines. Return all rows and leaf JSON Pointers.

    Order follows first leaf appearance. Present counts every row containing a
    path, even when the value changes from a scalar to a nonempty container.
    Empty means an empty string, array or object. Null is counted separately.
    """
    if type(raw) is not bytes or len(raw) > _MAX_BYTES:
        raise ValueError("Expected at most 4 MiB of table bytes")
    text = raw.decode("utf-8-sig")
    fields = {}
    if format == "csv":
        csv = _csv_records(text)
        header = next(csv, [])
        if not header or not all(header) or len(set(header)) != len(header):
            raise ValueError("Missing or duplicate CSV header")
        fields = dict.fromkeys("/" + _token(name) for name in header)
        records = _csv_rows(header, csv)
    elif format == "jsonl":
        records = _json_rows(text)
    else:
        raise ValueError("Unsupported table format")
    rows = []
    counts = {path: dict(present=0, null=0, empty=0) for path in fields}
    path_bytes = 0
    for row in records:
        if len(rows) >= _MAX_ROWS:
            raise ValueError("Too many table rows")
        rows.append(row)
        for path, value, branch in _paths(row):
            path_bytes += len(path.encode("utf-8"))
            if path_bytes > _MAX_PATH_BYTES:
                raise ValueError("Table paths expand beyond limit")
            if path not in counts:
                if path and len(counts) >= _MAX_PATHS + 1:
                    raise ValueError("Too many distinct table paths")
                counts[path] = dict(present=0, null=0, empty=0)
            count = counts[path]
            count["present"] += 1
            if not branch:
                fields[path] = None
                if value is None:
                    count["null"] += 1
                elif type(value) in (str, list, dict) and not value:
                    count["empty"] += 1
    if not rows and not fields:
        raise ValueError("Table has no data rows")
    return dict(rows=rows, fields=list(fields), counts={
        path: dict(counts[path], missing=len(rows) - counts[path]["present"]) for path in fields
    })
