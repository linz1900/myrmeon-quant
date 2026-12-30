"""The CLI distinguishes a committed Service drain from a confirmed shutdown."""
import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "shutdown_cli", Path(__file__).resolve().parents[3] / "release/runtime/Myrmeon.py")
cli = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cli)


class ShutdownReport(unittest.TestCase):
    def shutdown(self, state, reason, launch="run"):
        with TemporaryDirectory() as directory:
            lane = Path(directory)
            initial = {"state": "RUNNING", "launch_id": "run"}
            final = dict(state=state, launch_id=launch, shutdown_command_id="request", shutdown_reason=reason)
            with patch.object(cli, "uuid4", return_value=SimpleNamespace(hex="request")), \
                    patch.object(cli, "document", side_effect=[initial, final]):
                return cli.lane_command(SimpleNamespace(lane=lane, command="shutdown"))

    def test_service_commit_alone_cannot_report_success(self):
        with self.assertRaisesRegex(ValueError, "^SHUTDOWN_UNCONFIRMED.*RECONCILED_SHUTDOWN"):
            self.shutdown("SHUTDOWN_UNCONFIRMED", "RECONCILED_SHUTDOWN")

    def test_preserve_refusal_and_launch_binding(self):
        with self.assertRaisesRegex(ValueError, "^STILL_SENDING$"):
            self.shutdown("BLOCKED", "STILL_SENDING")
        with self.assertRaisesRegex(ValueError, "Supervisor changed"):
            self.shutdown("EXITED", "RECONCILED_SHUTDOWN", "other")
        self.assertEqual(self.shutdown("EXITED", "RECONCILED_SHUTDOWN")["state"], "EXITED")
