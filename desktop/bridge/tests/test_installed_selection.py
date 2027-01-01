"""Exercise desktop selection with synthetic metadata only."""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from installed_selection import assert_selected


class InstalledSelection(unittest.TestCase):
    def setUp(self):
        self.prefix = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.current = self.prefix / "current.json"
        self.root, self.bridge = self.install()

    def install(self, generation="a", tag="default"):
        directory = "versions/2.5.0" + ("" if tag == "default" else "-" + tag)
        fields = dict(version="2.5.0", tag=tag)
        if generation:
            fields["slot_id"] = generation * 32
            directory += "-g" + fields["slot_id"]
        root = self.prefix / directory
        bridge = root / "desktop/bridge/workbench_bridge.py"
        bridge.parent.mkdir(parents=True)
        bridge.touch()
        fields["dir"] = directory
        self.manifest = root / "install-manifest.json"
        self.manifest.write_text(json.dumps(dict(
            fields, schema="myrmeon-install-manifest/1", prefix=str(self.prefix)
        )), encoding="utf-8-sig")
        self.current.write_text(json.dumps(dict(
            fields, schema="myrmeon-install-current/1",
            install_manifest=directory + "/install-manifest.json"
        )), encoding="utf-8-sig")
        return root, bridge

    def refused(self, root=None, bridge=None):
        with self.assertRaisesRegex(RuntimeError, "reconnect"):
            assert_selected(root or self.root, bridge or self.bridge)

    def test_ai_connection_uses_current_binding_and_observed_slot(self):
        import workbench_bridge as rpc
        from myrmeon_mcp_connection import record_connection

        data = self.prefix / "synthetic-data"
        (data / "mcp").mkdir(parents=True)
        grant = self.prefix / "synthetic-grants.json"
        principal = "fixture-agent"
        grant.write_text(json.dumps(dict(schema="myrmeon-mcp-grants/1", principal=principal, grants=[])),
                         encoding="utf-8")
        self.enterContext(patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(self.prefix),
                                     MYRMEON_MCP_GRANT_FILE=str(grant), MYRMEON_DATA_ROOT=str(data),
                                     MYRMEON_MCP_PRINCIPAL=principal))
        current, script = self.install("b")
        self.enterContext(patch.object(rpc, "ROOT", current))
        self.enterContext(patch.object(rpc, "HERE", script))

        def request(**params):
            return rpc.handle(json.dumps(dict(id=5, method="settings.ai_connection", params=params)))

        before = grant.read_bytes()
        self.assertEqual(request()["result"]["status"], "ABSENT")
        self.assertFalse(request(principal="other")["ok"])
        for root, expected in ((self.root, "RECONNECT_AFTER_UPGRADE"), (current, "RECENT")):
            record_connection(root=root, data_root=data, grant_file=grant, principal=principal, version="2.5.0")
            result = request()["result"]
            self.assertEqual(result["status"], expected)
            self.assertEqual(result["installed_version"], result["connected_version"])
            self.assertIs(result["same_slot"], current == root)
            if root == current:
                self.assertNotIn("live_read", result["effective_scopes"])
            else:
                self.assertIsNone(result["effective_scopes"])
        self.assertEqual(grant.read_bytes(), before)
        (self.prefix / "selection.pending.json").touch()
        self.assertEqual(request()["error"]["code"], "INSTALL_IDENTITY_UNVERIFIED")

    def test_rpc_fence_and_emergency_dispatch(self):
        import workbench_bridge as rpc

        def request(method):
            return rpc.handle(json.dumps(dict(id=5, method=method, params={"value": 1})))

        calls = []
        ordinary = ("settings.update", "funding_confirm", "manual_live.confirm", "manual_live.manage")
        emergency = ("personal.accounts", "personal.account_stop")
        handlers = {name: lambda params, name=name: calls.append((name, params))
                    for name in ordinary + emergency}
        with patch.object(rpc, "ROOT", self.root), patch.object(rpc, "HERE", self.bridge), \
                patch.dict(rpc.METHODS, handlers):
            self.assertTrue(request("settings.update")["ok"])
            pending = self.prefix / "selection.pending.json"
            pending.touch()
            for state in ("pending", "changed"):
                if state == "changed":
                    pending.unlink()
                    self.install("b")
                for name in ordinary:
                    result = request(name)
                    self.assertFalse(result["ok"])
                    self.assertEqual(result["error"]["code"], "INSTALL_IDENTITY_UNVERIFIED")
                for name in emergency:
                    self.assertTrue(request(name)["ok"])
            self.assertEqual(calls, [(name, {"value": 1}) for name in
                                     ("settings.update",) + emergency * 2])

    @unittest.skipUnless(sys.platform == "win32", "Windows selector sharing")
    def test_current_pinned_only_for_dispatch(self):
        from installed_selection import selected_dispatch

        replacement = self.prefix / "replacement"
        replacement.write_bytes(self.current.read_bytes())
        with self.assertRaisesRegex(ValueError, "method failed"):
            with selected_dispatch(self.root, self.bridge):
                with self.assertRaises(PermissionError):
                    replacement.replace(self.current)
                with self.assertRaises(PermissionError):
                    self.current.unlink()
                raise ValueError("method failed")
        replacement.replace(self.current)
        assert_selected(self.root, self.bridge)

    def test_cli_approval_rechecks_the_physical_slot_after_the_dialog(self):
        import ctypes
        import importlib.util
        from types import SimpleNamespace

        source = Path(__file__).resolve().parents[3]
        script = self.root / "scripts/Myrmeon.py"
        script.parent.mkdir()
        script.write_bytes((source / "release/runtime/Myrmeon.py").read_bytes())
        (self.bridge.parent / "installed_selection.py").write_bytes(
            (source / "desktop/bridge/installed_selection.py").read_bytes())
        spec = importlib.util.spec_from_file_location("synthetic_cli", script)
        cli = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cli)
        lane = self.prefix / "synthetic"
        lane.mkdir()
        cli.write(lane / "service.json", dict(
            mode="LIVE", account_schema="myrmeon-account/2", domain=dict(account="synthetic"),
            venue=dict(credential_revision=1), capital={}, limits={}, balances=[], allocations=[], market_sources=[]))
        cli.write(lane / "supervisor.json", {})
        writes = []

        def control(program, group, action, *, request):
            self.assertEqual((program, group), ("myrmeon-control", "credentials"))
            if action == "inspect-live":
                return dict(strategy_grants=[], lane_sha256="1" * 64)
            self.assertEqual(action, "authorize-live")
            if sys.platform == "win32":
                with self.assertRaises(PermissionError):
                    replacement.replace(self.current)
            writes.append(action)
            return {"synthetic": True}

        cli.native = control
        cli.validate_supervisor = cli.review_components = cli.live_review_text = lambda *_: None
        fake = self.enterContext(patch.object(ctypes, "windll", create=True))
        fake.kernel32.GetUserDefaultUILanguage.return_value = 0
        args = SimpleNamespace(lane=lane, command="live-inspect", reviewed_sha256=None)
        review = cli.lane_command(args)
        args.command = "live-authorize"
        replacement = self.prefix / "replacement"
        replacement.write_bytes(self.current.read_bytes())
        cli.local_live_confirm = lambda *_: True
        self.assertEqual(cli.lane_command(args), {"synthetic": True})

        def switch_during_dialog(*_):
            replacement.replace(self.current)
            self.install("b")
            return True

        cli.local_live_confirm = switch_during_dialog
        with self.assertRaisesRegex(ValueError, "Installation selection"):
            cli.lane_command(args)
        cli.local_live_confirm = lambda *_: False
        self.assertEqual(cli.lane_command(args), {"status": "CANCELLED"})
        args.command = "live-inspect"
        self.assertEqual(cli.lane_command(args), review)
        self.assertEqual(writes, ["authorize-live"])

    def test_standalone_and_mixed_roots(self):
        dev = self.prefix / "source"
        script = dev / "desktop/bridge/workbench_bridge.py"
        script.parent.mkdir(parents=True)
        script.touch()
        assert_selected(dev, script)
        self.refused(root=dev)
        self.refused(bridge=script)

    def test_recheck_same_version_reinstall_and_legacy_tag(self):
        assert_selected(self.root, self.bridge)
        replacement, script = self.install("b")
        self.refused()
        self.refused(root=replacement)
        self.refused(bridge=script)
        assert_selected(replacement, script)
        assert_selected(*self.install(None, "demo"))
        self.refused(replacement, script)

    def test_pending_even_when_pointer_still_matches(self):
        (self.prefix / "selection.pending.json").touch()
        self.refused()

    def test_removed_bridge_and_unexpected_pointer_prefix(self):
        original = json.loads(self.current.read_text(encoding="utf-8-sig"))
        self.current.write_text(json.dumps(dict(original, prefix=str(self.prefix.parent))),
                                encoding="utf-8")
        self.refused()
        self.current.write_text(json.dumps(original), encoding="utf-8")
        self.bridge.unlink()
        self.refused()

    def test_missing_or_malformed(self):
        for path in (self.current, self.manifest):
            original = path.read_bytes()
            path.unlink()
            self.refused()
            for text in ("{", "[]", '{"dir":"a","dir":"b"}', "{}"):
                path.write_text(text, encoding="utf-8")
                self.refused()
            path.write_bytes(original)
        self.current.unlink()
        self.manifest.unlink()
        self.refused()

    def test_metadata_disagreement(self):
        for path in (self.current, self.manifest):
            original = json.loads(path.read_text(encoding="utf-8-sig"))
            for key, other in dict(schema="wrong", tag="Default", version="2.4.0",
                                   dir="versions/other", slot_id="b" * 32,
                                   prefix=str(self.prefix.parent),
                                   install_manifest="../install-manifest.json").items():
                if key in original:
                    with self.subTest(path=path.name, key=key):
                        path.write_text(json.dumps({**original, key: other}), encoding="utf-8")
                        self.refused()
            path.write_text(json.dumps(original), encoding="utf-8")


if __name__ == "__main__":
    unittest.main()
