"""Bounded Zstandard frame and session checks shared by Raw history and replay."""
from __future__ import annotations


class ArchiveTailError(ValueError):
    """Count only complete JSONL records in completed frames before the failed frame."""

    def __init__(self, reason, prefix):
        super().__init__(f"{reason} (readable prefix records: {prefix})")
        self.readable_prefix_records = prefix


def lines(path, report=None, *, max_bytes=None):
    """Yield the readable JSONL prefix. Only successful exhaustion verifies the tail."""
    import zstandard

    before = path.stat()
    frame = None
    partial = bytearray()
    size = records = prefix = 0
    line_limit = 4 * 1024 * 1024
    try:
        with path.open("rb") as source:
            while block := source.read(4096):
                while block:
                    if frame is None:
                        frame = zstandard.ZstdDecompressor().decompressobj()
                    decoded = frame.decompress(block)
                    block = frame.unused_data
                    if frame.eof:
                        frame = None
                    size += len(decoded)
                    if max_bytes is not None and size > max_bytes:
                        raise ValueError("Decoded archive exceeds maximum size")
                    start = 0
                    while start < len(decoded):
                        end = decoded.find(b"\n", start) + 1
                        partial.extend(decoded[start:end or None])
                        if len(partial) > line_limit:
                            raise ValueError("Oversized archive record")
                        if not end:
                            break
                        records += 1
                        yield bytes(partial)
                        partial.clear()
                        start = end
                    if frame is None:
                        prefix = records
    except zstandard.ZstdError as error:
        raise ArchiveTailError("Corrupt Reader archive", prefix) from error
    if frame is not None or partial or not before.st_size:
        raise ArchiveTailError("Incomplete Raw archive frame or record", prefix)
    after = path.stat()
    if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
        raise ValueError("Raw archive changed during inspection")
    if report is not None and "bytes_written" in report:
        if type(report["bytes_written"]) is not int or report["bytes_written"] != after.st_size:
            raise ArchiveTailError("Raw archive size differs from Reader report", prefix)


def verify_receipt(report, count, digest):
    """Validate available native evidence. Surface legacy omissions separately."""
    readback = report["readback"]
    if digest != readback["content_sha256"] or digest != report.get("content_sha256", digest):
        raise ValueError("Raw archive digest differs from Reader report")
    for doc, key in ((report, "written"), (report, "enqueued"), (readback, "records"),
                     (readback, "unique_records")):
        if key in doc and (type(doc[key]) is not int or doc[key] != count):
            raise ValueError("Raw archive record count differs from Reader report")
    for key, expected in (("first_seq", 1 if count else None), ("last_seq", count or None)):
        if key in report and (type(report[key]) is not type(expected) or report[key] != expected):
            raise ValueError("Raw archive range differs from Reader report")


def missing_evidence(report):
    return [key for key in ("bytes_written", "content_sha256", "written") if key not in report]
