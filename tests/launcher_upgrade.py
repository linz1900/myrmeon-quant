"""Recovery uses the current binaries and never needs to read or execute an old copy."""
from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"release/runtime"))
import Myrmeon as cli


class Upgrade(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.prefix = Path(temp.name).resolve()
        self.lane = self.prefix/"lane"
        self.expected = {"reader", "journal", "service", "worker"}
        self.old = self.prefix/"versions"/"2.3.0"
        with patch.object(cli, "PROGRAM", self.old):
            self.cfg = dict(work_dir=str(self.lane), report_path=str(self.lane/"supervisor-report.json"),
                            components={name: dict(program=str(cli.binary(cli.NATIVE_BINS[name])),
                                        config=str(self.lane/(name+".json"))) for name in self.expected})
        active = patch.object(cli, "PROGRAM", self.prefix/"versions"/"2.4.0")
        active.start()
        self.addCleanup(active.stop)

    def recover(self):
        return cli.recovery_supervisor(self.lane, self.cfg, self.expected)

    def test_only_rebind_copy(self):
        self.assertFalse(self.old.exists())
        before = deepcopy(self.cfg)
        with self.assertRaises(ValueError):
            cli.validate_supervisor(self.lane, self.cfg, self.expected)
        restored = self.recover()
        self.assertEqual(self.cfg, before)
        cli.validate_supervisor(self.lane, restored, self.expected)
        self.assertEqual(self.recover(), restored)

    def test_reject_escape_mix_or_missing_worker(self):
        original = self.cfg["components"]
        reader = Path(original["reader"]["program"])
        for path in (cli.binary("myrmeon-reader"), self.prefix/"bin"/reader.name,
                     self.old/"bin"/".."/"bin"/reader.name, reader.with_name("other.exe")):
            with patch.dict(original["reader"], program=str(path)), self.assertRaises(ValueError):
                self.recover()
        del original["worker"]
        with self.assertRaises(ValueError):
            self.recover()

    def test_invalid_root_or_configuration(self):
        for path in (Path("relative/bin"), self.prefix/"unexpected", self.old/".."/"bin"):
            cfg = deepcopy(self.cfg)
            for row in cfg["components"].values():
                row["program"] = str(path/Path(row["program"]).name)
            with self.assertRaises(ValueError):
                cli.recovery_supervisor(self.lane, cfg, self.expected)
        self.cfg["components"]["service"]["config"] = str(self.prefix/"other"/"service.json")
        with self.assertRaises(ValueError):
            self.recover()


if __name__ == "__main__":
    unittest.main()
