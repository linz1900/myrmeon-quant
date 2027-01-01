"""Registration chronology across the MCP catalog and desktop bridge, without user state."""
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import json
import random
import sys
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "mcp"), str(ROOT / "desktop/bridge")]
from myrmeon_mcp_ledger import canonical_json, sha256_text
from myrmeon_mcp_product import Product
from myrmeon_mcp_rustbridge import BridgeError
import workbench_bridge as bridge


def check(root):
    service = Product.__new__(Product)
    service.principal = "fixture"
    service.state = root
    service._catalog = lambda: {"strategies": []}
    records = []
    ledger = SimpleNamespace(iter_tasks=lambda: iter(records))
    stamp = 1_800_000_000_000_000_000

    def register(strategy, version, offset, artifact=None):
        request = artifact or {"manifest": {"strategy_id": strategy, "strategy_version": version,
                                            "source_bindings": [], "mode_compat": ["BACKTEST"]},
                               "execution_scope": {}, "nonce": len(records)}
        records.append({"principal": "fixture", "task_type": "STRATEGY_PLAN", "request": request,
                        "manifest_digest": sha256_text(canonical_json(request["manifest"])),
                        "created_at_ns": None if offset is None else stamp + offset})
        return request

    first = register("rollback", "v1", 0)
    for i in range(1, 205):
        register("rollback", ["v2", "v10", "trial label"][i % 3], i)
    register("rollback", "v1", 205, first)
    register("unknown", "a", None)
    register("unknown", "z", 9)
    register("tied", "v10", 5)
    register("tied", "v1", 5)
    register("mixed", "v1", 20)
    artifact = register("mixed", "v2", 19)
    records.pop()
    folder = root / "backtest-versions"
    folder.mkdir()
    ref = sha256_text(canonical_json(artifact))
    (folder / (ref + ".json")).write_text(json.dumps({
        "request": artifact, "manifest_digest": "a" * 64, "registered_at_ns": stamp + 21
    }), encoding="utf-8")
    register("foreign", "x", 210)
    records[-1]["principal"] = "other"

    client = SimpleNamespace(request=lambda tool, args: service.call(tool, args, ledger))
    with patch.object(bridge, "researcher", return_value=client):
        rows = bridge.research_strategies({})["strategies"]
        random.Random(7).shuffle(records)
        assert rows == bridge.research_strategies({})["strategies"]
        assert all(row["source_alias"] is None for row in rows)
        path = root / "book.jsonl"
        path.write_bytes(b"changed")
        item = dict(id="pinned", path=str(path), sha256=sha256_text("original"),
                    binding={"alias": "book", "product": "SPOT"},
                    feed={"format": "SYNTHETIC_SPOT_BOOK_JSONL", "provenance": "TEST"})
        unpinned = {key: value for key, value in item.items() if key != "sha256"}
        catalog = [item, dict(unpinned, id="unsealed"), dict(item, id="bad", sha256="x"),
                   dict(item, id="missing", path=str(root / "missing"))]
        service._catalog = lambda: {"datasets": catalog, "targets": [], "strategies": []}
        with patch("myrmeon_mcp_product.sha256_file", side_effect=AssertionError("unexpected read")):
            listing = bridge.research_datasets({})["datasets"]
        assert [r["sha256"] for r in listing] == [item["sha256"], None, None, item["sha256"]]
        assert [r["availability"] for r in listing] == ["LOCAL_AVAILABLE"] * 3 + ["MISSING"]
        assert all(r["alias"] == "book" and "path" not in r for r in listing)
        catalog.extend(dict(item, id=f"item-{i}") for i in range(5, 202))
        tail = bridge.research_datasets(dict(offset=200, limit=50))
        assert tail["total"] == 201 and [row["dataset_id"] for row in tail["datasets"]] == ["item-201"]
        match = bridge.research_datasets(dict(query="ITEM-201 book"))
        assert match["total"] == 1 and match["datasets"] == tail["datasets"]
        print("PASS Product catalog -> desktop bridge, item 201 by page and search")
        try:
            service._available_source(item)
        except BridgeError as exc:
            assert exc.code == "DATASET_SEAL_MISMATCH"
        else:
            raise AssertionError("changed input accepted")
    assert len(rows) == len({row["strategy_ref"] for row in rows}) == 211
    assert not any(row["strategy_id"] == "foreign" for row in rows)
    latest = {row["strategy_id"]: row for row in rows if row["latest_registration"]}
    assert set(latest) == {"rollback", "mixed"}
    assert latest["rollback"]["strategy_ref"] == sha256_text(canonical_json(first))
    assert latest["rollback"]["registered_at_ns"] == str(stamp + 205)
    assert latest["mixed"]["strategy_ref"] == ref
    assert all(row["latest_registration"] is None for row in rows if row["strategy_id"] in {"unknown", "tied"})
    filtered = service.call("list_backtest_versions", {"strategy_id": "rollback", "strategy_version": "v10"}, ledger)
    assert filtered["versions"] and all(row["latest_registration"] is False for row in filtered["versions"])


if __name__ == "__main__":
    with TemporaryDirectory() as work:
        check(Path(work))
    print("PASS 211 references, rollback, ties, unknown, shuffled tasks and mixed origins; metadata-only discovery and changed input refusal")
