"""Local synthetic checks for original retention and complete field inspection."""
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
import gzip
from hashlib import sha256
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent / "research"))
from myrmeon_source_archive import archive_bytes, inspect_table, read_bytes


CSV = ('\ufeff"p/~x",extra,empty,"quoted""header"\r\n'
       '001.000,"line,one\r\nline ""two""",,α\r\n'
       '002.130, X ,"",\r\n').encode("utf-8")


class SourceArchive(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "private"

    def test_opaque_originals_and_idempotent_publish(self):
        originals = [b"", b"\xff\x00", CSV, CSV[3:], CSV.replace(b"\r\n", b"\n"), gzip.compress(CSV)]
        for raw in originals:
            digest = sha256(raw).hexdigest()
            self.assertEqual(archive_bytes(self.root, raw), digest)
            path = self.root / digest
            identity = path.stat().st_ino
            self.assertEqual(archive_bytes(self.root, raw), digest)
            self.assertEqual(identity, path.stat().st_ino)
            self.assertEqual(read_bytes(self.root, digest), raw)
        self.assertEqual(len(list(self.root.iterdir())), len(originals))
        self.assertEqual(gzip.decompress(read_bytes(self.root, digest)), CSV)

    def test_concurrent_publish_and_conflicts(self):
        raw = CSV * 1000
        digest = sha256(raw).hexdigest()
        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(lambda _: archive_bytes(self.root, raw), range(24)))
        self.assertEqual(results, [digest] * 24)
        self.assertEqual(read_bytes(self.root, digest), raw)
        self.assertEqual(list(self.root.iterdir()), [self.root / digest])
        # A same-length substitution must not be repaired in place by another writer.
        changed = raw[:-1] + b"!"
        path = self.root / digest
        path.write_bytes(changed)
        with self.assertRaises(ValueError):
            read_bytes(self.root, digest)
        with self.assertRaises(ValueError):
            archive_bytes(self.root, raw)
        self.assertEqual(path.read_bytes(), changed)
        for bad in ("", digest.upper(), "d" * 63, "../" + digest, digest + ":suffix", None):
            with self.assertRaises(ValueError):
                read_bytes(self.root, bad)

    def test_csv_complete_and_zero_rows(self):
        report = inspect_table(CSV, format="csv")
        self.assertEqual(report, inspect_table(CSV[3:], format="csv"))
        self.assertEqual(report["fields"], ["/p~1~0x", "/extra", "/empty", '/quoted"header'])
        self.assertEqual(report["rows"], [
            {"p/~x": "001.000", "extra": 'line,one\r\nline "two"', "empty": "", 'quoted"header': "α"},
            {"p/~x": "002.130", "extra": " X ", "empty": "", 'quoted"header': ""},
        ])
        self.assertEqual(report["counts"]["/empty"], dict(present=2, empty=2, null=0, missing=0))
        self.assertEqual(report["counts"]['/quoted"header'], dict(present=2, empty=1, null=0, missing=0))
        zero = inspect_table(CSV.split(b"\r\n")[0] + b"\r\n", format="csv")
        self.assertEqual(zero["fields"], report["fields"])
        self.assertEqual(zero["rows"], [])
        self.assertEqual(zero["counts"], dict.fromkeys(zero["fields"], dict(present=0, null=0, empty=0, missing=0)))

    def test_json_union_precision_and_empty_containers(self):
        raw = ('\ufeff{"x/y":null,"x":{"y":[{"~z":1.23456789012345678901234567890123456789},false]},'
               '"n":9876543210123456789,"":""}\r\n'
               '{"x/y":"","x":{"y":[]},"extra":{},"n":0}\r\n'
               '{"x":{"y":[{"~z":null}]},"late":1.20e-9,"extra":{"nested":true}}\r\n'
               '{}').encode("utf-8")
        report = inspect_table(raw, format="jsonl")
        self.assertEqual(report, inspect_table(raw[3:], format="jsonl"))
        self.assertEqual(report["fields"], [
            "/x~1y", "/x/y/0/~0z", "/x/y/1", "/n", "/", "/x/y", "/extra", "/late", "/extra/nested", "",
        ])
        self.assertEqual(report["rows"][0]["x"]["y"][0]["~z"], Decimal("1.23456789012345678901234567890123456789"))
        self.assertEqual(report["rows"][0]["n"], 9876543210123456789)
        self.assertIs(report["rows"][0]["x"]["y"][1], False)
        self.assertEqual(report["rows"][2]["late"].as_tuple(), Decimal("1.20e-9").as_tuple())
        self.assertEqual(report["rows"][3], {})
        self.assertIsNone(report["rows"][0]["x/y"])
        self.assertNotIn("x/y", report["rows"][2])
        counts = report["counts"]
        self.assertEqual(counts["/x~1y"], dict(present=2, empty=1, null=1, missing=2))
        self.assertEqual(counts["/x/y/0/~0z"], dict(present=2, empty=0, null=1, missing=2))
        self.assertEqual(counts["/x/y"], dict(present=3, empty=1, null=0, missing=1))
        self.assertEqual(counts["/extra"], dict(present=2, empty=1, null=0, missing=2))
        self.assertEqual(counts["/x/y/1"]["empty"], 0)
        self.assertEqual(counts["/n"]["empty"], 0)
        self.assertEqual(counts[""], dict(present=4, empty=1, null=0, missing=0))

    def test_invalid_tables_remain_archived(self):
        invalid = {
            "csv": [b"", b"a,a\n1,2", b',a\n,v', b'a,"a"\n1,2', b"a,b\n1", b"a,b\n1,2,3",
                    b'a\n"x', b'a\n"x"x', b'a\nx"x', b'a,b\n\n', b"\xff", gzip.compress(CSV)],
            "jsonl": [b"", b'{"a":1,"a":2}', b'{"x":[{"a":1,"\\u0061":2}]}', b'{"x":NaN}',
                      b'{"x":Infinity}', b'{"x":"\\ud800"}', b'{"\\udc00":1}', b"[]", b"{}\n\n{}",
                      b"{}\n{", b"{}{}", b'{"x":"\xff"}', b'{"x":' + b"[" * 65 + b"]" * 65 + b"}"],
            "json": [b"{}"],
        }
        for fmt, cases in invalid.items():
            for raw in cases:
                with self.subTest(fmt=fmt, raw=raw):
                    digest = archive_bytes(self.root, raw)
                    with self.assertRaises(ValueError):
                        inspect_table(raw, format=fmt)
                    self.assertEqual(read_bytes(self.root, digest), raw)

    def test_bounds_follow_retention(self):
        exact = b"v\n" + b"a" * ((4 << 20) - 2)
        self.assertEqual(len(inspect_table(exact, format="csv")["rows"][0]["v"]), len(exact) - 2)
        self.assertEqual(len(inspect_table(b"{}\n" * 4096, format="jsonl")["rows"]), 4096)
        for raw, fmt in [(exact + b"x", "csv"), (b"x\n" + b"a\n" * 4097, "csv"), (b"{}\n" * 4097, "jsonl")]:
            digest = archive_bytes(self.root, raw)
            with self.assertRaises(ValueError):
                inspect_table(raw, format=fmt)
            self.assertEqual(read_bytes(self.root, digest), raw)


if __name__ == "__main__":
    unittest.main()
