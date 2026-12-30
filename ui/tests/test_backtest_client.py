"""Desktop research client and viewer launch parameters without a running service."""
import asyncio
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import AsyncMock, patch

import backtest_client as client
from capture_roots import configured_roots
import workspace_panel as panel


class BacktestClientTests(TestCase):
    def test_submit_returns_supervisor_receipt_without_holding_stdio(self):
        task = "task-" + "a" * 24
        with patch.object(client, "request", return_value={"task": {"task_id": task}}) as call:
            self.assertEqual(client.submit({"command_id": "cmd"})["task"]["task_id"], task)
        call.assert_called_once_with("submit_backtest", {"command_id": "cmd"}, timeout=120)

    def test_native_failure_detail_survives_mcp_client(self):
        reply = SimpleNamespace(is_error=True, structured_content={
            "ok": False, "error": "VALIDATION_FAILED", "errors": ["unknown action"]})
        remote = SimpleNamespace(call_tool=AsyncMock(return_value=reply))
        with self.assertRaises(client.BacktestError) as caught:
            asyncio.run(client.BacktestSession(remote).call("compose_strategy", {}))
        self.assertEqual(caught.exception.code, "VALIDATION_FAILED")
        self.assertIn("unknown action", caught.exception.detail)


class ViewerTests(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.grant = self.root / "grants.json"
        self.enterContext(patch.dict(os.environ, {"MYRMEON_MCP_GRANT_FILE": str(self.grant)}, clear=True))

    def test_desktop_selects_local_mode_without_grant(self):
        os.environ["MYRMEON_DESKTOP_ROOT"] = str(self.root)
        self.assertTrue(panel.research_enabled())
        self.assertIn("--local-workbench", panel.viewer_mcp_parameters().args)

    def test_other_callers_require_grant_and_do_not_select_local_mode(self):
        self.assertFalse(panel.research_enabled())
        with patch.object(client, "_run") as run, self.assertRaises(client.BacktestError) as caught:
            client.submit({"command_id": "cmd"})
        run.assert_not_called()
        self.assertEqual(caught.exception.code, "RESEARCH_NOT_CONFIGURED")
        self.grant.write_text("{}", encoding="utf-8")
        self.assertTrue(panel.research_enabled())
        parameters = panel.viewer_mcp_parameters()
        self.assertNotIn("--local-workbench", parameters.args)
        self.assertEqual(parameters.env["MYRMEON_MCP_GRANT_FILE"], str(self.grant))

    def test_viewer_environment_is_filtered_and_reader_keeps_explicit_roots(self):
        raw = self.root / "raw"
        raw.mkdir()
        os.environ.update(MYRMEON_MCP_APPROVAL_FILE="excluded", UNRELATED="excluded",
                          MYRMEON_DATA_ROOT=str(self.root), MYRMEON_UI_CAPTURE_ROOTS=str(raw))
        os.environ.update(PYTHONDONTWRITEBYTECODE="", PYTHONPATH="excluded")
        env = panel.viewer_mcp_env()
        self.assertEqual(env["PYTHONDONTWRITEBYTECODE"], "1")
        self.assertNotIn("PYTHONPATH", env)
        self.assertNotIn("MYRMEON_MCP_APPROVAL_FILE", env)
        self.assertNotIn("UNRELATED", env)
        self.assertEqual(env["MYRMEON_DATA_ROOT"], str(self.root))
        self.assertEqual(configured_roots(), [raw.resolve()])
