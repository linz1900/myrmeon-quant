"""Read Worker JSONL through the same bounded reader as PAPER clients."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "mcp"))
from myrmeon_paper_trace import read_page


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Trace verification requires assertions")
    path = Path(sys.argv[1])
    page = read_page(path, "alpha", "run-a", offset=0)
    assert page["trace_status"] == "OBSERVED", page["trace_coverage"]
    assert [row["kind"] for row in page["data"]] == ["STRATEGY_EVENT", "ADOPTION_GATED", "RECEIPT"]
    assert page["data"][-1]["orders"] == 1
    for strategy, run in (("beta", "run-a"), ("alpha", "run-b")):
        other = read_page(path, strategy, run, offset=0)
        assert not other["data"] and other["trace_status"] == "PARTIAL"
        assert other["trace_coverage"]["skipped_rows"] == 3
