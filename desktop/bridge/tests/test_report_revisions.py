"""External Markdown catalog and revision checks. No native UI or user data."""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


class ReportRevisions(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        env = patch.dict(os.environ, MYRMEON_DATA_ROOT=temp.name)
        env.start()
        self.addCleanup(env.stop)
        self.root = Path(temp.name) / "research-reports"
        self.root.mkdir()

    def call(self, method, **params):
        request = {"id": 1, "method": "research." + method, "params": params}
        return json.loads(json.dumps(bridge.handle(json.dumps(request))))

    def test_catalog_preview_and_pinned_actions_use_original_bytes(self):
        report_id = "研究/复盘 (1).md"
        path = self.root / report_id
        path.parent.mkdir()
        task = "task-" + "a" * 24
        body = "# 复盘 🧪\r\n\r\n---\r\n"
        raw = ("\ufeff---\r\ntitle: A---B\r\ntask_ids:\r\n  - " + task + "\r\n---\r\n" + body).encode()
        path.write_bytes(raw)
        pin = hashlib.sha256(raw).hexdigest()
        row, = self.call("reports")["result"]["reports"]
        self.assertEqual((row["id"], row["title"], row["sha256"]), (report_id, "A---B", pin))
        for args in ({"id": report_id}, {"id": report_id, "sha256": pin}):
            preview = self.call("report_md", **args)["result"]
            self.assertEqual(preview, {"id": report_id, "sha256": pin, "markdown": body,
                                       "bytes": len(raw), "task_ids": [task]})
        displayed = {"id": preview["id"], "sha256": preview["sha256"]}
        self.assertEqual(self.call("report_md", **displayed)["result"]["markdown"], body)
        self.assertEqual(self.call("report_document", **displayed)["result"]["markdown"].encode(), raw)
        replacement = raw.replace(b"A---B", b"B---A")
        path.write_bytes(replacement)
        for method in ("report_md", "report_document"):
            self.assertEqual(self.call(method, **displayed)["error"]["code"], "REPORT_HASH_MISMATCH")
            for invalid in ("", False, [], "0" * 63):
                self.assertEqual(self.call(method, id=report_id, sha256=invalid)["error"]["code"], "REPORT_HASH_INVALID")
        self.assertEqual(path.read_bytes(), replacement)

    def test_strategy_or_linked_task_precedes_paging_and_reflects_external_edits(self):
        task_id = "task-" + "a" * 24
        for index in range(400):
            (self.root / f"ignored-{index:03}.md").write_text("unrelated", encoding="utf-8")
        linked = self.root / "linked.md"
        linked.write_text(f"---\n  task_ids : [{task_id}]\n---\nfirst", encoding="utf-8")
        os.utime(linked, (1_600_000_000, 1_600_000_000))
        self.assertNotIn("linked.md", [r["id"] for r in self.call("reports")["result"]["reports"]])
        args = dict(strategy_id="alpha", task_ids=[task_id], limit=1)
        first = self.call("reports", **args)["result"]
        self.assertEqual(first["total"], 1)
        self.assertEqual(first["reports"][0]["id"], "linked.md")
        original = first["reports"][0]["sha256"]
        direct = self.root / "direct.md"
        direct.write_text("---\nstrategy_id: alpha\n---\ndirect", encoding="utf-8")
        self.assertEqual(self.call("reports", **args)["result"]["total"], 2)
        self.assertEqual(self.call("reports", offset=1, **args)["result"]["reports"][0]["id"], "linked.md")
        linked.write_text(f"---\ntask_ids: [{task_id}]\n---\nfinished", encoding="utf-8")
        direct.unlink()
        updated = self.call("reports", **args)["result"]
        self.assertEqual(updated["total"], 1)
        self.assertNotEqual(updated["reports"][0]["sha256"], original)
        self.assertEqual(updated["reports"][0]["excerpt"], "finished")

    def test_healthy_page_boundaries_and_diagnostics(self):
        self.assertEqual(self.call("reports")["result"]["diagnostics"], {})
        bad = {"gbk.md": "复盘".encode("gbk"), "bad.md": b"\xff", "embedded-nul.md": b"A\x00B"}
        for name, data in bad.items():
            (self.root / name).write_bytes(data)
            self.assertEqual(self.call("report_md", id=name)["error"]["code"], "REPORT_UNREADABLE")
        (self.root / "big.md").write_bytes(b"x" * 262145)
        failures = {name: {"code": "REPORT_UNREADABLE"} for name in bad}
        failures["big.md"] = {"code": "REPORT_TOO_LARGE"}
        page = self.call("reports")["result"]
        self.assertEqual((page["reports"], page["diagnostics"]), ([], failures))
        names = [f"{i:03d}.md" for i in range(5)]
        for name in names:
            path = self.root / name
            path.write_text(name, encoding="utf-8")
            os.utime(path, (1_700_000_000, 1_700_000_000))
        for offset in (0, 2, 4, 6):
            page = self.call("reports", offset=offset, limit=2)["result"]
            self.assertEqual((page["total"], page["offset"], page["limit"]), (5, offset, 2))
            self.assertEqual(page["diagnostics"], failures)
            self.assertEqual([row["id"] for row in page["reports"]], names[offset:offset+2])
            for row in page["reports"]:
                self.assertEqual(self.call("report_md", id=row["id"], sha256=row["sha256"])["result"]["markdown"], row["id"])
        for params in (dict(offset=-1), dict(limit=True), dict(limit=401), dict(limit=0)):
            self.assertEqual(self.call("reports", **params)["error"]["code"], "REPORT_PAGE_INVALID")

    def test_file_open_failure_does_not_consume_page_slot(self):
        for name in ("first.md", "second.md"):
            (self.root / name).write_bytes(b"# Test")
        original = Path.open

        def open_file(path, *args, **kwargs):
            if path.name == "first.md":
                raise PermissionError("fixture")
            return original(path, *args, **kwargs)

        with patch.object(Path, "open", open_file):
            page = self.call("reports", limit=1)["result"]
            self.assertEqual(page["diagnostics"], {"first.md": {"code": "REPORT_UNREADABLE"}})
            self.assertEqual([row["id"] for row in page["reports"]], ["second.md"])

    def test_report_id_rules(self):
        boundary = "研" * 196 + "/" + "🧪" * 100 + ".md"
        for name in (boundary, "研究/复盘.md", "run (1).md", "e\u0301.md", "🧪" * 126 + ".md"):
            self.assertTrue(bridge._report_id_valid(name), name)
        for name in ("a" + boundary, "🧪" * 127 + ".md", "/a.md", "a/./b.md", "../a.md", "x//a.md",
                     "a\\b.md", "a:b.md", "NUL.md", "COM².md", "a. /x.md", "a\n.md", "a?.md", "a.md "):
            self.assertEqual(self.call("report_md", id=name)["error"]["code"], "REPORT_ID_INVALID", name)

    def test_link_to_outside_is_not_listed_or_opened(self):
        outside = self.root.parent / "outside"
        outside.mkdir()
        (outside / "private.md").write_bytes(b"outside")
        link = self.root / "linked"
        if os.name == "nt":
            import _winapi
            _winapi.CreateJunction(str(outside), str(link))
        else:
            link.symlink_to(outside, target_is_directory=True)
        page = self.call("reports")["result"]
        self.assertEqual(page["reports"], [])
        self.assertEqual(page["diagnostics"][link.name]["code"], "REPORT_PATH_INVALID")
        self.assertEqual(self.call("report_md", id="linked/private.md")["error"]["code"], "REPORT_PATH_INVALID")
