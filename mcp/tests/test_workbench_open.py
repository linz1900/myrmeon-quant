"""Tests for the local open_workbench navigation request (no real window is opened)."""
import json
import os
from pathlib import Path
import tempfile
from unittest import TestCase
from unittest.mock import MagicMock, patch

import myrmeon_mcp_server as server
import myrmeon_mcp_workbench_open as wb
from myrmeon_mcp_policy import WORKBENCH_TOOLS
from myrmeon_mcp_rustbridge import BridgeError


class WorkbenchOpenTests(TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.prefix = self.root / "installation"
        self.program = self.prefix / "versions" / "2.3.0-test"
        self.config = self.root / "config"
        self.data = self.root / "data"
        self.state = self.config / "desktop"
        self.exe = self.program / "desktop" / ("Myrmeon.exe" if os.name == "nt" else "Myrmeon")
        self.state.mkdir(parents=True, exist_ok=True)
        self.config.mkdir(parents=True, exist_ok=True)
        self.data.mkdir(exist_ok=True)
        self.exe.parent.mkdir(parents=True, exist_ok=True)
        self.exe.write_bytes(b"synthetic desktop placeholder")
        self.pointer({"schema": "myrmeon-install-current/1", "dir": "versions/2.3.0-test"})

    def pointer(self, document):
        (self.prefix / "current.json").write_text(json.dumps(document), encoding="utf-8")

    def test_tool_is_registered_with_a_closed_page_set(self):
        names = [tool.name for tool in server.TOOL_OBJECTS]
        self.assertNotIn("submit_single_contract", names)
        self.assertIn("generate_contract", names)
        self.assertCountEqual(names, server.SCHEMAS.keys())
        self.assertEqual(names.count("read_backtest_diagnostics"), 1)
        self.assertEqual(names.count("open_workbench"), 1)
        self.assertEqual(server.TOOL_SCOPES["open_workbench"], ())
        self.assertNotIn("open_workbench", WORKBENCH_TOOLS)
        schema = server.SCHEMAS["open_workbench"]
        self.assertEqual(schema["type"], "object")
        self.assertFalse(schema["additionalProperties"])
        self.assertEqual(schema["properties"]["page"]["enum"], list(wb.PAGES))
        self.assertEqual(schema["properties"]["focus"]["type"], "boolean")
        self.assertIn("proposals", server.DESCRIPTIONS["open_workbench"])
        self.assertIn("no order", server.DESCRIPTIONS["open_workbench"])

    def test_pointer_target_is_used_not_a_hardcoded_version(self):
        newer = self.prefix / "versions" / "9.9.9-new"
        (newer / "desktop").mkdir(parents=True)
        (newer / "desktop" / self.exe.name).write_bytes(b"synthetic")
        self.pointer({"schema": "myrmeon-install-current/1", "dir": "versions/9.9.9-new"})
        # The running MCP server can be an older version; the active pointer decides.
        self.assertEqual(wb.resolve_program(root=self.program), newer.resolve())
        self.assertEqual(wb.desktop_executable(newer.resolve()), newer.resolve() / "desktop" / self.exe.name)

    def test_development_checkout_uses_explicit_installation_prefix(self):
        environment = {"MYRMEON_INSTALL_PREFIX": str(self.prefix)}
        self.assertEqual(wb.resolve_program(root=self.root / "work" / "r4-min", environ=environment), self.program.resolve())

    def test_pending_selection_blocks_dispatch_and_prefix_fallback(self):
        marker = self.prefix / "selection.pending.json"
        marker.write_bytes(b"interrupted")
        facade = MagicMock(local_workbench=False)
        environment = {"MYRMEON_DESKTOP_STATE": str(self.state)}
        with patch.dict(os.environ, environment, clear=True), \
                patch.multiple(server, ROOT=self.program, DATA_ROOT=self.data, FACADE=facade), \
                patch.object(wb.subprocess, "Popen") as popen:
            result = server.dispatch_tool("open_workbench", {})
        self.assertTrue(result.is_error)
        popen.assert_not_called()
        self.assertFalse((self.state / wb.REQUEST_FILE).exists())
        marker.unlink()
        first_install = self.root / "first-install"
        first_install.mkdir()
        (first_install / marker.name).touch()
        with self.assertRaisesRegex(BridgeError, "selection is pending"):
            wb.resolve_program(root=self.program, environ={"MYRMEON_INSTALL_PREFIX": str(first_install)})

    def test_selection_rechecked_before_request_and_spawn(self):
        def launch():
            wb.open_workbench(page="home", focus=True, state_dir=self.state, program=self.program,
                              config_root=self.config, data_root=self.data, principal="test", environ={})

        marker = self.prefix / "selection.pending.json"
        request = self.state / wb.REQUEST_FILE
        with patch.object(wb.subprocess, "Popen") as popen:
            marker.touch()
            with patch.object(wb, "atomic_write_text") as write, self.assertRaises(BridgeError):
                launch()
            write.assert_not_called()
            marker.unlink()

            def start_selection(**kwargs):
                self.assertTrue(request.is_file())
                marker.touch()
                return {}

            with patch.object(wb, "_desktop_environment", start_selection), self.assertRaises(BridgeError):
                launch()
            self.assertFalse(request.exists())
            marker.unlink()
            slot = self.program.name + "-g" + "a" * 32
            newer = self.prefix / "versions" / slot
            newer.mkdir()
            self.pointer({"schema": wb.POINTER_SCHEMA, "dir": "versions/" + slot})
            self.assertEqual(wb.resolve_program(root=self.program, environ={}), newer)
            with self.assertRaisesRegex(BridgeError, "installation changed"):
                launch()
            self.assertFalse(request.exists())
            popen.assert_not_called()

    def test_bad_or_missing_pointer_and_missing_desktop_are_named_errors(self):
        (self.prefix / "current.json").unlink()
        with self.assertRaises(BridgeError) as missing:
            wb.resolve_program(root=self.program, environ={})
        self.assertEqual(missing.exception.code, "WORKBENCH_UNAVAILABLE")
        self.pointer({"schema": "something-else", "dir": "versions/2.3.0-test"})
        with self.assertRaises(BridgeError):
            wb.resolve_program(root=self.program)
        self.pointer({"schema": "myrmeon-install-current/1", "dir": "versions/../outside"})
        with self.assertRaises(BridgeError):
            wb.resolve_program(root=self.program)
        self.pointer({"schema": "myrmeon-install-current/1", "dir": "versions/2.3.0-test"})
        self.exe.unlink()
        with self.assertRaises(BridgeError) as absent:
            wb.desktop_executable(self.program.resolve())
        self.assertEqual(absent.exception.code, "WORKBENCH_UNAVAILABLE")

    def test_state_directory_prefers_the_shared_desktop_state(self):
        self.assertEqual(wb.state_directory(self.config, {"MYRMEON_DESKTOP_STATE": str(self.state)}), self.state)
        self.assertEqual(wb.state_directory(self.config, {}), self.config / "desktop")

    def test_dispatch_writes_one_navigation_request_and_starts_the_desktop(self):
        class DummyFacade:
            local_workbench = False

            def __init__(self):
                self.authorized = []

            def _authorize(self, name):
                self.authorized.append(name)

            def ensure_recovered(self):
                raise AssertionError("open_workbench must not touch the economic ledger")

        facade = DummyFacade()
        process = MagicMock(pid=4242)
        environ = {
            "MYRMEON_DESKTOP_CONFIG_ROOT": str(self.config),
            "MYRMEON_DESKTOP_STATE": str(self.state),
            "MYRMEON_STORAGE_CONFIG": str(self.config / "storage.json"),
            "MYRMEON_MCP_CONTROL_CONFIG": str(self.config / "control.json"),
        }
        with patch.dict(os.environ, environ, clear=False), \
                patch.multiple(server, ROOT=self.program, DATA_ROOT=self.data, FACADE=facade), \
                patch.object(wb.subprocess, "Popen", return_value=process) as popen:
            result = server.dispatch_tool("open_workbench", {"page": "proposals", "focus": True})

        self.assertFalse(result.is_error)
        data = result.structured_content
        self.assertTrue(data["ok"])
        self.assertEqual(data["page"], "proposals")
        self.assertTrue(data["focus"])
        self.assertEqual(data["status"], "REQUESTED")
        self.assertEqual(data["desktop_pid"], 4242)
        self.assertEqual(facade.authorized, ["open_workbench"])
        request = json.loads((self.state / "open-request.json").read_text(encoding="utf-8"))
        self.assertEqual(request["schema"], wb.REQUEST_SCHEMA)
        self.assertEqual(request["request_id"], data["request_id"])
        self.assertEqual(request["page"], "proposals")
        self.assertTrue(request["focus"])
        self.assertEqual(popen.call_args.args[0], [str(self.exe)])
        self.assertEqual(Path(popen.call_args.kwargs["cwd"]), self.program.resolve())
        child = popen.call_args.kwargs["env"]
        self.assertEqual(child["MYRMEON_DESKTOP_ROOT"], str(self.program.resolve()))
        self.assertEqual(child["MYRMEON_DESKTOP_STATE"], str(self.state))
        self.assertEqual(child["MYRMEON_DESKTOP_CONFIG_ROOT"], str(self.config))
        self.assertEqual(child["MYRMEON_DATA_ROOT"], str(self.data))
        self.assertEqual(child["MYRMEON_DESKTOP_BRIDGE"], str(self.program.resolve() / "desktop" / "bridge" / "workbench_bridge.py"))
        self.assertTrue(child["MYRMEON_DESKTOP_PYTHON"].lower().endswith(("python.exe", "pythonw.exe", "python", "pythonw")))
        self.assertEqual(Path(popen.call_args.kwargs["env"]["MYRMEON_UI_BIN_DIR"]), self.program.resolve() / "bin")

    def test_missing_executable_or_spawn_failure_returns_no_false_success(self):
        with patch.dict(os.environ, {"MYRMEON_DESKTOP_CONFIG_ROOT": str(self.config), "MYRMEON_DESKTOP_STATE": str(self.state)}), \
                patch.object(wb.subprocess, "Popen", side_effect=OSError("synthetic spawn failure")):
            with self.assertRaises(BridgeError) as failed:
                wb.open_workbench(page="proposals", focus=True, state_dir=self.state, program=self.program.resolve(),
                                  config_root=self.config, data_root=self.data, principal="test", environ=os.environ)
        self.assertEqual(failed.exception.code, "WORKBENCH_UNAVAILABLE")
        self.assertFalse((self.state / "open-request.json").exists(), "a failed launch must not leave a stale route")

    def test_dispatch_defaults_to_home_and_focus(self):
        class DummyFacade:
            local_workbench = False

            def _authorize(self, name):
                return {}

            def ensure_recovered(self):
                raise AssertionError("open_workbench must not touch the economic ledger")

        with patch.dict(os.environ, {"MYRMEON_DESKTOP_CONFIG_ROOT": str(self.config),
                                     "MYRMEON_DESKTOP_STATE": str(self.state)}), \
                patch.multiple(server, ROOT=self.program, DATA_ROOT=self.data, FACADE=DummyFacade()), \
                patch.object(wb.subprocess, "Popen", return_value=MagicMock(pid=5151)):
            result = server.dispatch_tool("open_workbench", {})
        data = result.structured_content
        self.assertFalse(result.is_error)
        self.assertEqual((data["page"], data["focus"]), ("home", True))
        request = json.loads((self.state / "open-request.json").read_text(encoding="utf-8"))
        self.assertEqual((request["page"], request["focus"]), ("home", True))

    def test_argument_validation_is_strict(self):
        for arguments in ({"page": "settings/../../x"}, {"page": "proposals", "focus": "yes"}, {"unexpected": 1}):
            with self.assertRaises(Exception):
                from myrmeon_mcp_schema import validate
                validate(server.SCHEMAS["open_workbench"], arguments)
        with self.assertRaises(BridgeError) as failed:
            wb.open_workbench(page="not-a-page", focus=True, state_dir=self.state, program=self.program,
                              config_root=self.config, data_root=self.data, principal="test", environ={})
        self.assertEqual(failed.exception.code, "INVALID_ARGUMENTS")
