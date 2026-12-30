"""Synthetic stdio only. No native processes or affinity changes."""
from io import BytesIO
import json
from pathlib import Path
from threading import Event
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import verify_cpu_affinity as witness


READY = {"ok": True, "event": "ready", "schema": "workbench-api/1"}
RESULT = {"schema": "workbench-api/1", "pid": 1234}
HELLO = {"id": "cpu-fixture", "ok": True, "result": RESULT}


def pipes(*messages):
    payload = "".join(json.dumps(item) + "\n" for item in messages).encode()
    return SimpleNamespace(stdin=BytesIO(), stdout=BytesIO(payload))


class TestAffinityBridge(unittest.TestCase):
    def test_interpreter_pid(self):
        process = pipes(READY, HELLO)
        self.assertEqual(witness.bridge_pid(process), 1234)
        self.assertEqual(json.loads(process.stdin.getvalue()),
                         {"id": "cpu-fixture", "method": "hello", "params": {}})

    def test_invalid_ready_never_sends_hello(self):
        for event in ([], [dict(READY, event="other")], [dict(READY, schema="wrong")]):
            process = pipes(*event)
            with self.assertRaises(RuntimeError):
                witness.bridge_pid(process)
            self.assertEqual(process.stdin.getvalue(), b"")

    def test_rejects_uncorrelated_or_failed_hello(self):
        for reply in (dict(HELLO, id="other"), dict(HELLO, ok=False),
                      dict(HELLO, result=dict(RESULT, schema="wrong"))):
            with self.assertRaises(RuntimeError):
                witness.bridge_pid(pipes(READY, reply))

    def test_invalid_pid(self):
        for pid in (None, True, 0, -1, 2**32, "1234"):
            with self.assertRaises(RuntimeError):
                witness.bridge_pid(pipes(READY, dict(HELLO, result=dict(RESULT, pid=pid))))

    def test_stalled_read(self):
        release = Event()
        process = pipes()
        process.stdout = SimpleNamespace(readline=lambda size: release.wait(1) and b"")
        try:
            with self.assertRaises(TimeoutError):
                witness.bridge_pid(process, seconds=0.02)
        finally:
            release.set()

    def test_fixture_env(self):
        with patch.dict("os.environ", {"MYRMEON_MCP_PRINCIPAL": "operator", "MYRMEON_DESKTOP_ROOT": "installed"}):
            env = witness.bridge_env(Path("fixture"))
        self.assertNotIn("MYRMEON_MCP_PRINCIPAL", env)
        self.assertNotIn("MYRMEON_DESKTOP_ROOT", env)
        self.assertEqual(env["MYRMEON_DESKTOP_STATE"], str(Path("fixture/desktop-state")))

    def test_cli_paths(self):
        base = ["--bin", "bin", "--output", "new", "--python", "python"]
        expected = Path(witness.__file__).resolve().parents[1] / "desktop/bridge/workbench_bridge.py"
        self.assertEqual(witness.parse_args(base).bridge, expected)
        self.assertEqual(witness.parse_args(base + ["--ui", "app/ui"]).bridge,
                         Path("app/desktop/bridge/workbench_bridge.py").resolve())
        self.assertEqual(witness.parse_args(base + ["--bridge", "custom/workbench_bridge.py"]).bridge,
                         Path("custom/workbench_bridge.py").resolve())


if __name__ == "__main__":
    unittest.main()
