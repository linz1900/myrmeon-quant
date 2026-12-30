"""Read a single Reader run for local research and verification tools."""
from contextlib import contextmanager
import io


@contextmanager
def raw_text(directory):
    compressed = list(directory.glob("raw-market-*.jsonl.zst"))
    legacy = directory / "raw-market.jsonl"
    if not compressed:
        with legacy.open(encoding="utf-8-sig") as stream:
            yield stream
        return
    if len(compressed) != 1 or legacy.exists():
        raise ValueError("expected an isolated Reader session directory")
    try:
        from compression import zstd
    except ImportError:
        import zstandard as zstd
    with zstd.open(compressed[0], mode="rb") as reader, io.TextIOWrapper(reader, encoding="utf8") as stream:
        yield stream
