"""In-process MCP timeline using only synthetic, principal-owned records."""
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "mcp"))
from myrmeon_mcp_experiments import identity, timeline


def check(root):
    product = SimpleNamespace(state=root, principal="fixture")
    folder = root / "experiments"
    folder.mkdir()
    stamp = 1700000000000000123

    def add(i, report, digest="a" * 64):
        payload = dict(hypothesis=str(i), report={"id": report, "sha256": digest},
                       market="fixture", status="COMPLETE", sample_size=1, result="fixture")
        key = identity(product.principal, payload)
        row = dict(payload, experiment_id=key, principal=product.principal, created_at_ns=stamp,
                   source="EXTERNAL", revision=1)
        (folder / (key + ".json")).write_text(json.dumps(row), encoding="utf-8")
        return key

    def read(report, depth, digest="a" * 64):
        args = {"report_id": report, "report_sha256": digest}
        for _ in range(depth + 1):
            response = timeline(product, args, None)
            if not response["before"]:
                break
            assert response["before"]["created_at_ns"] == stamp
            args["before"] = response["before"]
        return [row["experiment_id"] for row in response["experiments"]], bool(response["before"])

    ids = sorted((add(i, "A.md") for i in range(51)), reverse=True)
    other = add(0, "B.md")
    revised = add(0, "A.md", "b" * 64)
    assert read("A.md", 0, "b" * 64) == ([revised], False)
    assert len(timeline(product, {"report_id": "A.md", "limit": 100}, None)["experiments"]) == 52
    assert read("A.md", 0) == (ids[:25], True)
    assert read("A.md", 2) == (ids[50:], False)
    assert read("A.md", 1) == (ids[25:50], True)
    assert read("A.md", 2) == (ids[50:], False)
    assert read("B.md", 0) == ([other], False)
    ids = sorted([*ids, add(51, "A.md")], reverse=True)
    assert read("A.md", 2) == (ids[50:], False)
    for _ in range(2):
        (folder / (ids.pop(0) + ".json")).unlink()
    assert read("A.md", 2) == (ids[25:], False)


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        check(Path(tmp))
    print("MCP report link ordering passed")
