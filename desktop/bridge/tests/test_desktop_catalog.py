"""Isolated receipt files and research metadata. No service, venue or real account."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from test_account_orders import fixture, submission
import workbench_bridge as bridge


class ReceiptIsolation(unittest.TestCase):
    healthy = "a" * 32
    damaged = "b" * 32

    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.op, self.cli, self.lane, self.folder = fixture(root)
        submission(self.folder, self.lane, self.healthy)
        self.cli.document.side_effect = lambda path: json.loads(path.read_text(encoding="utf8"))

    def check_isolated(self):
        rows = {row["id"]: row for row in self.op.submitted()}
        self.assertEqual(rows[self.healthy]["order_binding"]["contract_id"], "original-1")
        self.assertEqual(rows[self.damaged], dict(id=self.damaged, strategy="?",
                                                 receipt="RECEIPT_UNAVAILABLE", submitted=0))
        self.assertEqual(len(rows), 2)

    def test_damaged_local_record_does_not_hide_a_healthy_contract_or_allow_actions(self):
        for suffix, value in (
            (".review", []), (".review", {"strategy": {}}), (".review", {"book": "broken"}),
            (".review", {"book": {"funding": []}}),
            (".review", {"book": {"funding": {"allocation": "broken", "account_task_v1": "task"}}}),
            (".submitted", []), (".submitted", {"review_sha256": "foreign"}),
            ("", None), ("", {"strategy": []}), (".result", []), (".result", {"status": {}}),
            (".result", {"status": "RECEIPT_UNAVAILABLE"}), (".result", "truncated"),
        ):
            with self.subTest(part=suffix, value=value):
                submission(self.folder, self.lane, self.damaged, generation=2)
                path = self.folder / (self.damaged + suffix + ".json")
                if isinstance(value, dict):
                    obj = self.cli.document(path)
                    if isinstance(value.get("book"), dict):
                        book = obj["book"]
                        funding = value["book"]["funding"]
                        if isinstance(funding, dict):
                            funding = dict(book["funding"], **funding)
                        value = dict(book=dict(book, funding=funding))
                    value = dict(obj, **value)
                path.write_text("{" if value == "truncated" else json.dumps(value), encoding="utf8")
                self.check_isolated()
                with self.assertRaises(ValueError):
                    self.op.manage(dict(id=self.damaged, operation="STOP_STRATEGY", revision="1"*64))
        self.cli.native.assert_not_called()
        self.cli.write.assert_not_called()

    def test_missing_result_is_unknown_but_unreadable_metadata_is_isolated(self):
        submission(self.folder, self.lane, self.damaged, generation=2)
        (self.folder / (self.damaged + ".result.json")).unlink()
        row = next(row for row in self.op.submitted() if row["id"] == self.damaged)
        self.assertEqual(row["receipt"], "SUBMISSION_UNKNOWN")
        self.assertEqual(row["account"], "demo")
        stat = Path.stat

        def fail_one(path, *args, **kwargs):
            if path.name == self.damaged + ".submitted.json" and kwargs.get("follow_symlinks", True):
                raise PermissionError
            return stat(path, *args, **kwargs)

        with patch.object(Path, "stat", fail_one):
            self.check_isolated()


class DatasetCatalog(unittest.TestCase):
    def setUp(self):
        self.client = Mock()
        self.enterContext(patch.object(bridge, "researcher", return_value=self.client))
        self.rows = [dict(dataset_id=f"book-{i:03}", label="研究 Last" if i == 201 else "Other",
                          binding=dict(alias="book", instrument="BTCUSDT", product="SPOT"),
                          availability="LOCAL_AVAILABLE", sha256=f"{i:064x}", path="private")
                     for i in range(1, 202)]
        self.client.request.return_value = {"datasets": self.rows}

    def test_whole_catalog_and_search_before_paging(self):
        pages = [bridge.research_datasets(dict(offset=n, limit=50)) for n in range(0, 201, 50)]
        self.assertEqual([page["total"] for page in pages], [201]*5)
        self.assertEqual([row["dataset_id"] for page in pages for row in page["datasets"]],
                         [row["dataset_id"] for row in self.rows])
        last, = pages[-1]["datasets"]
        self.assertNotIn("path", last)
        self.assertEqual(last["sha256"], self.rows[-1]["sha256"])
        for query in ("BOOK-201", "last btcusdt 研究"):
            self.assertEqual(bridge.research_datasets(dict(query=query, limit=1)),
                             dict(datasets=[last], offset=0, total=1, limit=1))
        self.assertEqual(bridge.research_datasets(dict(query="absent"))["total"], 0)
        self.client.request.assert_called_with("list_datasets", {})

    def test_failed_read_is_not_an_empty_catalog(self):
        self.client.request.side_effect = [TimeoutError(), {}, {"datasets": [None]}, {"datasets": []}]
        for error in (TimeoutError, bridge.BridgeFault, bridge.BridgeFault):
            with self.assertRaises(error):
                bridge.research_datasets({})
        self.assertEqual(bridge.research_datasets({}), dict(datasets=[], offset=0, total=0, limit=50))

    def test_invalid_paging_never_reads_the_catalog(self):
        for params in (dict(offset=-1), dict(query=1), dict(limit=0), dict(limit=201), dict(offset=True)):
            with self.assertRaises(bridge.BridgeFault):
                bridge.research_datasets(params)
        self.client.request.assert_not_called()
