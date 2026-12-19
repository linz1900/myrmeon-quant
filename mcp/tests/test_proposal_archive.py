"""Archive and duplicate delivery use a temporary, data-only inbox."""
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import myrmeon_proposals as proposals


class ProposalArchive(unittest.TestCase):
    def test_archive_is_stable_across_reordered_duplicate_deliveries(self):
        draft = dict(schema="myrmeon-operation-proposal/1", operation="REDUCE_ONLY",
                     id="a"*32, revision="b"*64)
        with tempfile.TemporaryDirectory() as root:
            first = proposals.push(root, "fixture", draft)
            key = first["proposal_id"]
            self.assertFalse(first["execution_authorized"])
            self.assertEqual(proposals.desktop(root, "read", key)["contract"], draft)
            self.assertEqual(proposals.push(root, "fixture", draft), first)
            self.assertEqual(len(proposals.desktop(root, "list")), 1)
            proposals.desktop(root, "archive", key)
            archived = proposals.folder(root) / (key + ".archived")
            original = archived.read_bytes()
            duplicate = proposals.push(root, "fixture", dict(reversed(list(draft.items()))))
            self.assertEqual(duplicate, first)
            self.assertEqual(proposals.desktop(root, "list"), [])
            self.assertEqual(archived.read_bytes(), original)
            with self.assertRaisesRegex(ValueError, "Draft unavailable"):
                proposals.desktop(root, "read", key)
            second = proposals.push(root, "fixture", dict(draft, revision="c"*64))
            self.assertNotEqual(second["proposal_id"], key)
            self.assertEqual([r["id"] for r in proposals.desktop(root, "list")], [second["proposal_id"]])
