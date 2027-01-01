"""Isolated desktop connection projection. No service, credentials or real selection."""

import asyncio
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

import myrmeon_mcp_connection as connection


class ConnectionTests(TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.prefix = Path(tmp.name).resolve()
        self.data = self.prefix / "data"
        self.data.mkdir()
        self.grant = self.prefix / "fixture-grant.json"
        self.binding = dict(data_root=self.data, grant_file=self.grant, principal="private-fixture")
        self.root = self.install("a")

    def install(self, generation):
        slot = generation * 32
        directory = f"versions/2.5.1-g{slot}"
        root = self.prefix / directory
        root.mkdir(parents=True)
        fields = dict(dir=directory, tag="default", version="2.5.1", slot_id=slot)
        (root / "install-manifest.json").write_text(json.dumps(dict(
            schema="myrmeon-install-manifest/1", prefix=str(self.prefix), **fields)), encoding="utf-8")
        (self.prefix / "current.json").write_text(json.dumps(dict(
            schema="myrmeon-install-current/1", install_manifest=directory + "/install-manifest.json",
            **fields)), encoding="utf-8-sig")
        return root

    def publish(self):
        connection.record_connection(root=self.root, version="2.5.1", **self.binding)
        return next((self.data / "mcp").glob("connection-*.json"))

    def read(self, **extra):
        return connection.read_connection(root=self.root, **(self.binding | extra))

    def configure(self, **options):
        grant = dict(grant_id="ai-access", scopes=["research", "live_read"],
                     expires_at_ns=2**63 - 1) | options
        self.grant.write_text(json.dumps(dict(schema="myrmeon-mcp-grants/1",
            principal="private-fixture", grants=[grant])), encoding="utf-8")

    def test_absent_recent_and_current_capabilities_without_grant_writes(self):
        self.assertEqual(self.read()["status"], "ABSENT")
        self.assertFalse((self.data / "mcp").exists())
        path = self.publish()
        self.assertEqual(self.read()["status"], "RECENT")
        self.assertIsNone(self.read()["effective_scopes"])
        self.assertFalse(self.grant.exists())
        expires = time.time_ns() + 60_000_000_000
        self.configure(expires_at_ns=expires)
        before = self.grant.read_bytes()
        stamp = path.read_bytes()
        info = self.read()
        self.assertEqual(info["effective_scopes"], ["research", "live_read"])
        self.assertEqual(info["expires_at_ms"], expires // 1_000_000)
        self.assertEqual(self.grant.read_bytes(), before)
        self.configure(revoked=True)
        self.assertEqual(self.read()["effective_scopes"], [])
        self.configure(expires_at_ns=1)
        self.assertEqual(self.read()["effective_scopes"], [])
        self.assertEqual(stamp, path.read_bytes())
        self.assertEqual(self.read(principal="other")["status"], "ABSENT")
        self.assertEqual(self.read(grant_file=self.prefix / "other.json")["status"], "ABSENT")
        for hidden in ("private-fixture", "fixture-grant", str(self.prefix), "ai-access"):
            self.assertNotIn(hidden, path.name + stamp.decode() + str(info))
        self.assertNotIn("live_read", stamp.decode())
        self.assertNotIn("pid", info)
        self.assertNotIn("started", info)

    def test_same_version_upgrade_and_pending_selection(self):
        self.configure()
        self.publish()
        self.root = self.install("b")
        info = self.read()
        self.assertEqual(info["status"], "RECONNECT_AFTER_UPGRADE")
        self.assertEqual(info["installed_version"], info["connected_version"])
        self.assertFalse(info["same_slot"])
        self.assertIsNone(info["effective_scopes"])
        self.publish()
        self.assertTrue(self.read()["same_slot"])
        (self.prefix / "selection.pending.json").touch()
        self.assertEqual(self.read()["status"], "UNVERIFIED")
        self.assertIsNone(self.read()["effective_scopes"])

    def test_pid_reuse_exit_idle_and_bad_clock(self):
        self.configure()
        path = self.publish()
        stamp = json.loads(path.read_bytes())
        self.assertEqual(self.read()["expires_at_ms"], stamp["observed_at_ms"] + connection.RECENT_MS)
        for started in (None, stamp["started"] + 1):
            with patch.object(connection, "_process_start", return_value=started):
                self.assertEqual(self.read()["status"], "STALE")
                self.assertIsNone(self.read()["effective_scopes"])
        for delta, status in ((connection.RECENT_MS, "STALE"), (-1, "UNVERIFIED")):
            with patch.object(connection.time, "time_ns", return_value=(stamp["observed_at_ms"] + delta) * 1_000_000):
                self.assertEqual(self.read()["status"], status)
                self.assertIsNone(self.read()["effective_scopes"])

    def test_malformed_or_failed_diagnostics_cannot_supply_authority(self):
        self.configure()
        path = self.publish()
        stamp = json.loads(path.read_bytes())
        for mutation in (dict(pid=True), dict(version="private-fixture"), dict(effective_scopes=["live_proposal"])):
            path.write_text(json.dumps(stamp | mutation), encoding="utf-8")
            self.assertEqual(self.read()["status"], "UNVERIFIED")
            self.assertIsNone(self.read()["effective_scopes"])
        path.write_bytes(b"x" * 2049)
        self.assertEqual(self.read()["status"], "UNVERIFIED")
        with patch.object(connection, "atomic_write_text", side_effect=OSError("disk full")):
            self.publish()
        self.assertEqual(self.read()["status"], "UNVERIFIED")
        self.assertEqual(self.read(grant_file=None)["installed_version"], "2.5.1")
        self.assertEqual(connection.read_connection(root=self.prefix, **self.binding)["status"], "UNVERIFIED")

    def test_public_handlers_observe_traffic_without_dispatching_a_stale_write(self):
        import myrmeon_mcp_server as server

        self.configure()
        old = self.root
        facade = SimpleNamespace(local_workbench=True)
        with (patch.multiple(server, ROOT=old, DATA_ROOT=self.data, GRANT_FILE=self.grant,
                             PRINCIPAL=self.binding["principal"], FACADE=facade),
              patch.object(server.session_entry.rsi, "PROGRAM_ROOT", old),
              patch.object(server, "_dispatch_selected", side_effect=AssertionError) as dispatch):
            asyncio.run(server.on_list_tools(None, None))
            self.assertEqual(self.read()["status"], "ABSENT")
            facade.local_workbench = False
            asyncio.run(server.on_list_tools(None, None))
            self.assertEqual(self.read()["status"], "RECENT")
            self.root = self.install("b")
            next((self.data / "mcp").glob("connection-*.json")).unlink()
            request = server.CallToolRequestParams(name="update_research_objective", arguments=dict(
                action="activate", objective_id="test", expected_revision=0, title="Synthetic request"))
            reply = asyncio.run(server.on_call_tool(None, request))
            self.assertEqual(reply.structured_content["error"], "RECONNECT_AFTER_UPGRADE")
            self.assertEqual(self.read()["status"], "RECONNECT_AFTER_UPGRADE")
            with patch.object(server, "ROOT", self.root):
                asyncio.run(server.on_list_tools(None, None))
            self.assertEqual(self.read()["status"], "RECENT")
            dispatch.assert_not_called()
