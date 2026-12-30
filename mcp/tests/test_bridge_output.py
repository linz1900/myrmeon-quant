"""Rust tool output must be one complete UTF-8 JSON document."""
import hashlib
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from myrmeon_mcp_rustbridge import BridgeError, RustBridge


class BridgeOutput(unittest.TestCase):
    def setUp(self):
        self.exe = Path(sys.executable)
        self.bridge = RustBridge(self.exe.parent, self.exe, self.exe, self.exe,
                                 self.exe, self.exe.parent)

    def test_large_multiline_document_and_full_digest(self):
        size = 8_000_100
        start, end = b'{\n"value":"', b'"\n}'
        script = (f"import sys;sys.stdout.buffer.write({start!r}+b'x'*{size}+{end!r});"
                  "sys.stderr.write('d'*1000)")
        result = self.bridge.run_json(self.exe, ["-c", script])
        expected = start + b"x" * size + end
        self.assertEqual(result["json"]["value"], "x" * size)
        self.assertEqual(result["stdout_sha256"], hashlib.sha256(expected).hexdigest())
        self.assertEqual(result["stdout_bytes"], len(expected))
        self.assertEqual(result["stderr"], "d" * 1000)

    def test_trailing_document_or_invalid_utf8_is_an_error(self):
        for suffix in (b"{}", b"\xff"):
            with self.subTest(suffix=suffix), self.assertRaises(BridgeError) as err:
                self.bridge.run_json(self.exe, ["-c", "import sys;sys.stdout.buffer.write("
                                                + repr(b"{}\n" + suffix) + ")"])
            self.assertEqual(err.exception.code, "BINARY_BAD_OUTPUT")
