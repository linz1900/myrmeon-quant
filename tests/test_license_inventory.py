"""Offline collector controls using only temporary synthetic dependencies."""
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import collect_third_party_licenses as collector


class LicenseInventory(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.lock = self.root / "one.lock"
        self.lock.write_bytes(b'\xef\xbb\xbfExample_Pkg==1.2 ; python_version < "3.14"\r\n')
        (self.root / "two.lock").write_bytes(b"# comment\n-r one.lock\n\nother==2\n")
        self.manifest = {
            "generated_from": {"python_locks": ["one.lock", "two.lock"]},
            "counts": {"python_user_installed": 2},
            "python_entries": [
                {"requirements": "one.lock", "name": "example.pkg", "version": "1.2"},
                {"requirements": "two.lock", "name": "other", "version": "2"},
            ],
        }
        self.path = self.root / collector.MANIFEST_REL
        self.path.parent.mkdir()
        self.out = self.root / "out"

    def problems(self):
        return collector.verify_python_inventory(self.root, self.manifest)

    def test_bom_marker_include_and_normalized_name(self):
        self.assertEqual(self.problems(), [])

    def test_wrong_origin_version_or_name(self):
        row = self.manifest["python_entries"][0]
        for key, value in (("requirements", "two.lock"), ("version", "1.3"), ("name", "other")):
            with self.subTest(key=key), patch.dict(row, {key: value}):
                missing, extra = self.problems()
                self.assertIn("missing Python inventory row: one.lock example-pkg==1.2", missing)
                self.assertIn("extra Python inventory row", extra)

    def test_matching_duplicates_still_fail(self):
        self.manifest["python_entries"].append(self.manifest["python_entries"][0])
        self.manifest["counts"]["python_user_installed"] = 3
        self.lock.write_bytes(self.lock.read_bytes() + b"EXAMPLE-PKG==1.2\n")
        self.assertEqual(len(self.problems()), 2)
        for issue in self.problems():
            self.assertIn("duplicate Python", issue)

    def test_missing_invalid_and_untracked_inputs(self):
        for data in (b"bad>=1\n", b"-r ignored.lock\n", b"\xff"):
            self.lock.write_bytes(data)
            self.assertTrue(any("lock" in issue and "missing Python" not in issue for issue in self.problems()))
        self.lock.unlink()
        self.assertIn("cannot read Python lock", self.problems()[0])

    def test_missing_row_stops_build_before_cleanup(self):
        self.manifest["python_entries"].pop(0)
        self.manifest["counts"]["python_user_installed"] = 1
        self.path.write_bytes(json.dumps(self.manifest).encode())
        self.out.mkdir()
        sentinel = self.out / "keep"
        sentinel.write_bytes(b"original")
        with self.assertRaisesRegex(SystemExit, "missing Python inventory row"):
            collector.build(self.root, self.out, None, [])
        self.assertEqual(sentinel.read_bytes(), b"original")

    def test_direct_desktop_licences_use_windows_lock_edges(self):
        cargo = {"package": {"name": "app"}, "dependencies": {"concurrent-queue": "2.5"},
                 "build-dependencies": {"builder": "1"},
                 "target": {"cfg(windows)": {"dependencies": {"win": {"package": "bindings"}}}}}
        locked = [{"name": "app", "dependencies": ["builder", "concurrent-queue", "bindings 2.0"]},
                  {"name": "concurrent-queue", "version": "2.5.0"},
                  {"name": "bindings", "version": "1.0"}, {"name": "bindings", "version": "2.0"}]
        queue = dict(name="concurrent-queue", version="2.5.0", ecosystem="cargo-tauri-desktop")
        bindings = dict(name="bindings", version="2.0", ecosystem="cargo-tauri-desktop")
        check = collector.verify_desktop_dependencies
        self.assertEqual(check(cargo, locked, [queue, bindings]), [])
        self.assertEqual(check(cargo, locked, [dict(queue, ecosystem="cargo-native"), bindings]),
                         ["missing direct desktop licence: concurrent-queue 2.5.0"])
        self.assertEqual(check(cargo, locked, [queue, dict(bindings, version="1.0")]),
                         ["missing direct desktop licence: bindings 2.0"])

    def test_same_version_in_distinct_products_requires_both_attributions(self):
        components, indexed = [], []
        for product in ("cargo-native", "cargo-tauri-desktop"):
            folder = f"{product}/example-1"
            row = dict(name="example", version="1", ecosystem=product,
                       package_path="third-party/" + folder, license_ids=["MIT"])
            components.append(dict(row, license_files=[dict(file="LICENSE", sha256="reviewed")]))
            indexed.append(dict(row, files=[dict(path=folder + "/ATTRIBUTION.txt"),
                                            dict(path=folder + "/LICENSE", sha256="reviewed")]))
        check = collector.verify_index_entries
        self.assertEqual(check(components, list(reversed(indexed))), [])
        self.assertTrue(any("missing components" in issue for issue in check(components, indexed[:1])))
        self.assertTrue(any("duplicate" in issue for issue in check(components, indexed + indexed[:1])))
        with patch.dict(indexed[1], files=indexed[0]["files"]):
            self.assertTrue(any("missing files" in issue for issue in check(components, indexed)))
        with patch.dict(indexed[1]["files"][1], sha256="changed"):
            self.assertTrue(any("reviewed file hash" in issue for issue in check(components, indexed)))

    def test_generated_crlf_and_raw_upstream_hash(self):
        upstream = self.root / "modules" / "example"
        upstream.mkdir(parents=True)
        raw = b"\xef\xbb\xbfupstream\nmixed\r\n"
        (upstream / "LICENSE").write_bytes(raw)
        self.manifest["entries"] = [{
            "name": "example", "version": "1", "ecosystem": "npm-frontend-bundle",
            "authors": ["Ren\u00e9"], "package_path": "third-party/example",
            "license_files": [{"file": "LICENSE", "sha256": hashlib.sha256(raw).hexdigest()}],
        }]
        self.path.write_bytes(json.dumps(self.manifest).encode())
        # This single fixture cannot satisfy the full linked-component baseline.
        with patch.object(collector, "verify_manifest_coverage", return_value=[]):
            collector.build(self.root, self.out, upstream.parent, [])
            self.assertEqual((self.out / "example/LICENSE").read_bytes(), raw)
            for name in ("example/ATTRIBUTION.txt", "python/PYTHON-DEPENDENCIES.md",
                         collector.INDEX_NAME, "README.md"):
                data = (self.out / name).read_bytes()
                self.assertTrue(data.endswith(b"\r\n"))
                self.assertFalse(data.startswith(b"\xef\xbb\xbf"))
                self.assertNotRegex(data.decode("utf-8").replace("\r\n", ""), r"[\r\n]")
            self.assertIn(b"Ren\xc3\xa9", (self.out / "example/ATTRIBUTION.txt").read_bytes())
            self.path.write_bytes(self.path.read_bytes() + b"\r\n")
            (self.out / "example/LICENSE").write_bytes(raw.replace(b"\r\n", b"\n"))
            issues = collector.check(self.root, self.out)
            self.assertIn("LICENSES-INDEX.json does not match the reviewed manifest", issues)
            self.assertIn("license file hash mismatch: example/LICENSE", issues)


if __name__ == "__main__":
    unittest.main()
