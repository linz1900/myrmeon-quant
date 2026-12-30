"""Candidate staging uses only packaged methods and a temporary workspace."""
import os
from pathlib import Path
import tempfile
from unittest import TestCase
from unittest.mock import patch

import myrmeon_rsi as rsi


class CandidateStagingTests(TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name).resolve()
        rsi.initialize(self.root)
        skills = self.root / "skills"
        self.index = skills / "INDEX.md"
        self.adopted = b"# Local catalogue\r\n"
        self.index.write_bytes(self.adopted)
        self.targets = [skills / name / "candidates" / rsi.INITIAL for name in
                        ("myrmeon-parent", "myrmeon-context-management", "myrmeon-reviewer")]

    def tearDown(self):
        self.assertEqual(self.index.read_bytes(), self.adopted)
        self.assertFalse((self.index.parent / "myrmeon-strategy-operations/candidates").exists())

    def assert_complete(self):
        def files(folder):
            return {p.relative_to(folder): p.read_bytes() for p in folder.rglob("*") if p.is_file()}

        for target in self.targets:
            self.assertEqual(list(target.parent.iterdir()), [target])
            package = Path(rsi.__file__).parent / "skills" / target.parents[1].name
            self.assertEqual(files(target), files(package))

    def test_missing_packaged_method_prevents_first_publish(self):
        package = self.root / "package"
        parent = package / "skills/myrmeon-parent"
        parent.mkdir(parents=True)
        (parent / "SKILL.md").write_bytes(b"parent")
        with patch.object(rsi, "__file__", str(package / "myrmeon_rsi.py")), self.assertRaises(FileNotFoundError):
            rsi.stage_candidates(self.root)
        self.assertFalse(self.targets[0].parent.exists())

    def test_second_conflict_blocks_entire_batch_until_preserved_elsewhere(self):
        first, second, last = self.targets
        second.mkdir(parents=True)
        (second / "SKILL.md").write_bytes(b"local edit")
        with self.assertRaises(FileExistsError):
            rsi.stage_candidates(self.root)
        self.assertFalse(first.parent.exists())
        self.assertFalse(last.parent.exists())
        saved = second.rename(self.root / "saved")
        rsi.stage_candidates(self.root)
        self.assert_complete()
        self.assertEqual((saved / "SKILL.md").read_bytes(), b"local edit")

    def test_interrupted_publish_reports_progress_and_retry_skips_verified_copies(self):
        _, second, last = self.targets
        publish = rsi._publish_candidate

        def interrupt(staged, target):
            if target == second:
                raise KeyboardInterrupt()
            publish(staged, target)

        with patch.object(rsi, "_publish_candidate", interrupt), self.assertRaises(KeyboardInterrupt) as caught:
            rsi.stage_candidates(self.root)
        self.assertIn("Published myrmeon-parent", caught.exception.__notes__[0])
        self.assertFalse(second.exists())
        self.assertFalse(last.exists())
        self.assertEqual(self.index.read_bytes(), self.adopted)
        with patch.object(rsi, "_publish_candidate", wraps=publish) as calls:
            rsi.stage_candidates(self.root)
            rsi.stage_candidates(self.root)
            self.assertEqual([call.args[1] for call in calls.call_args_list], [second, last])
        self.assert_complete()

    def test_same_length_edit_and_extra_directory_are_conflicts(self):
        rsi.stage_candidates(self.root)
        nested = self.targets[0] / "templates/reviewer-response.json"
        original = nested.read_bytes()
        edited = bytes([original[0] ^ 1]) + original[1:]
        nested.write_bytes(edited)
        with self.assertRaises(FileExistsError):
            rsi.stage_candidates(self.root)
        self.assertEqual(nested.read_bytes(), edited)
        nested.write_bytes(original)
        extra = self.targets[1] / "local"
        extra.mkdir()
        with self.assertRaises(FileExistsError):
            rsi.stage_candidates(self.root)
        self.assertTrue(extra.is_dir())

    def test_redirected_parent_and_nested_directory_are_rejected(self):
        def redirect(link, real):
            if os.name == "nt":
                import _winapi
                _winapi.CreateJunction(str(real), str(link))
            else:
                link.symlink_to(real, target_is_directory=True)

        first, second, _ = self.targets
        other = self.root / "other"
        other.mkdir()
        redirect(second.parent, other)
        with self.assertRaises(ValueError):
            rsi.stage_candidates(self.root)
        self.assertFalse(first.exists())
        self.assertEqual(list(other.iterdir()), [])
        if os.name == "nt":
            second.parent.rmdir()
        else:
            second.parent.unlink()
        rsi.stage_candidates(self.root)
        nested = first / "templates"
        redirect(nested, nested.rename(other / "templates"))
        with self.assertRaises(ValueError):
            rsi.stage_candidates(self.root)

    def test_late_empty_directory_is_never_replaced(self):
        first = self.targets[0]
        publish = rsi._publish_candidate

        def collide(staged, target):
            target.mkdir()
            publish(staged, target)

        with patch.object(rsi, "_publish_candidate", collide), self.assertRaises(FileExistsError):
            rsi.stage_candidates(self.root)
        self.assertEqual(list(first.iterdir()), [])
        self.assertFalse(self.targets[1].exists())
