"""The AI permission model and the single grants.json writer."""
import json
from itertools import product
import os
import asyncio
from pathlib import Path
import tempfile
from unittest import TestCase
from unittest.mock import patch
import hashlib
import sys

import myrmeon_mcp_policy as policy
import myrmeon_mcp_server as server
from myrmeon_mcp_policy import (
    CAPABILITIES, CAPABILITY_GRANT_ID, DEFAULT_CAPABILITIES, GrantStore, PolicyError,
    CAPABILITY_TOOLS, PUBLIC_TOOLS, RETIRED_TOOLS, TOOL_CAPABILITIES,
    read_capability_state, set_capability_state,
)


MAX = 9223372036854775807


def document(scopes, grant_id="legacy-grant", extra=None):
    grant = {"grant_id": grant_id, "scopes": list(scopes), "expires_at_ns": MAX}
    if extra:
        grant.update(extra)
    return {"schema": "myrmeon-mcp-grants/1", "principal": "local-research", "grants": [grant]}


class CapabilityTests(TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="myrmeon-ai-cap-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.path = self.root / "grants.json"

    def write(self, value):
        self.path.write_text(json.dumps(value), encoding="utf-8")
        return self.path

    def state(self):
        return read_capability_state(self.path, "local-research")

    def test_fresh_install_defaults_enable_research_and_paper_only(self):
        self.write({"schema": "myrmeon-mcp-grants/1", "principal": "local-research", "grants": []})
        state = self.state()
        self.assertEqual({key: state[key] for key in CAPABILITIES}, DEFAULT_CAPABILITIES)
        self.assertEqual(DEFAULT_CAPABILITIES, {"research": True, "paper": True, "live_proposal": False,
                                                "live_read": False})
        self.assertFalse(state["migration_required"])
        self.assertEqual(GrantStore(self.path, "local-research").require_capabilities(("research",))["granted_scopes"],
                         ["research", "paper"])
        with self.assertRaises(PolicyError):
            GrantStore(self.path, "local-research").require_capabilities(("live_proposal",))

    def test_managed_capability_combinations(self):
        # A managed grant may contain any subset, including live_read alone.
        for bits in product((False, True), repeat=len(CAPABILITIES)):
            value = dict(zip(CAPABILITIES, bits))
            scopes = [cap for cap in CAPABILITIES if value[cap]]
            self.write(document(scopes, CAPABILITY_GRANT_ID, {"source": "desktop-ai-access"}))
            state = self.state()
            self.assertEqual({cap: state[cap] for cap in CAPABILITIES}, value)
        self.write(document([], CAPABILITY_GRANT_ID, {"source": "desktop-ai-access"}))
        with self.assertRaises(PolicyError) as denied:
            GrantStore(self.path, "local-research").require_capabilities(("research",))
        self.assertEqual(denied.exception.code, "PERMISSION_DENIED")
        # Base tools remain available while every AI capability is off.
        self.assertEqual(GrantStore(self.path, "local-research").require_capabilities(())["granted_scopes"], [])

    def test_legacy_research_data_profile_migrates_to_defaults_without_live(self):
        self.write(document(["research", "data"]))
        state = self.state()
        self.assertEqual((state["research"], state["paper"], state["live_proposal"], state["migration_required"]),
                         (True, True, False, True))
        for old in (["deploy"], ["control"], ["execute_once"]):
            self.write(document(old))
            state = self.state()
            self.assertFalse(any(state[cap] for cap in CAPABILITIES), old)
            self.assertTrue(state["migration_required"])
            with self.assertRaises(PolicyError):
                GrantStore(self.path, "local-research").require_capabilities(("paper",))

    def test_missing_corrupt_expired_are_fail_closed(self):
        with self.assertRaises(PolicyError):
            self.state()
        self.path.write_text("{not json", encoding="utf-8")
        with self.assertRaises(PolicyError):
            self.state()
        self.write({"schema": "wrong", "principal": "local-research", "grants": []})
        with self.assertRaises(PolicyError):
            self.state()
        self.write({"schema": "myrmeon-mcp-grants/1", "principal": "local-research",
                    "grants": [{"grant_id": "x", "scopes": ["research"], "expires_at_ns": 1}]})
        state = self.state()
        self.assertFalse(any(state[cap] for cap in CAPABILITIES))

    def test_switch_off_takes_effect_without_restart(self):
        self.write({"schema": "myrmeon-mcp-grants/1", "principal": "local-research", "grants": []})
        store = GrantStore(self.path, "local-research")
        self.assertTrue(store.require_capabilities(("research",)))
        set_capability_state(self.path, "local-research",
                             {"research": False, "paper": False, "live_proposal": True})
        # Same GrantStore object, fresh read: no cached authorization.
        self.assertTrue(store.require_capabilities(("live_proposal",)))
        with self.assertRaises(PolicyError):
            store.require_capabilities(("research",))
        set_capability_state(self.path, "local-research",
                             {"research": False, "paper": False, "live_proposal": False})
        with self.assertRaises(PolicyError):
            store.require_capabilities(("live_proposal",))

    def test_writer_normalizes_dependency_and_audits_atomically(self):
        self.write({"schema": "myrmeon-mcp-grants/1", "principal": "local-research", "grants": [],
                    "operator_note": "keep me"})
        result = set_capability_state(self.path, "local-research",
                                      {"research": False, "paper": True, "live_proposal": False},
                                      now_ns=1_800_000_000_000_000_000)
        self.assertTrue(result["research"] and result["paper"] and not result["live_proposal"])
        self.assertTrue(result["changed"])
        saved = json.loads(self.path.read_text(encoding="utf-8"))
        self.assertEqual(saved["operator_note"], "keep me")
        self.assertEqual(saved["principal"], "local-research")
        managed = [g for g in saved["grants"] if g["grant_id"] == CAPABILITY_GRANT_ID][0]
        self.assertEqual(managed["scopes"], ["research", "paper"])
        self.assertEqual(managed["expires_at_ns"], MAX)
        self.assertEqual(Path(result["audit_path"]).read_text(encoding="utf-8").count("\n"), 1)
        audit = json.loads(Path(result["audit_path"]).read_text(encoding="utf-8").splitlines()[0])
        self.assertEqual(audit["new"], DEFAULT_CAPABILITIES)
        self.assertTrue((self.root / result["backup"]).is_file())
        # An explicit all-off state is preserved (not mistaken for a fresh default).
        off = set_capability_state(self.path, "local-research",
                                   {"research": False, "paper": False, "live_proposal": False},
                                   expected_revision=result["revision"],
                                   now_ns=1_800_000_000_000_000_001)
        self.assertFalse(any(off[cap] for cap in CAPABILITIES))
        self.assertFalse(read_capability_state(self.path, "local-research")["migration_required"])
        # Turning everything off then on again must not accumulate empty managed
        # grants as if they were unrelated operator grants.
        saved_off = json.loads(self.path.read_text(encoding="utf-8"))
        self.assertEqual(len(saved_off["grants"]), 1)
        again = set_capability_state(self.path, "local-research",
                                     {"research": True, "paper": True, "live_proposal": False},
                                     expected_revision=off["revision"],
                                     now_ns=1_800_000_000_000_000_002)
        saved_again = json.loads(self.path.read_text(encoding="utf-8"))
        self.assertEqual(len(saved_again["grants"]), 1)
        self.assertEqual(saved_again["grants"][0]["grant_id"], CAPABILITY_GRANT_ID)
        self.assertEqual(saved_again["grants"][0]["scopes"], ["research", "paper"])
        off_again = set_capability_state(self.path, "local-research",
                                         {"research": False, "paper": False, "live_proposal": False},
                                         expected_revision=again["revision"],
                                         now_ns=1_800_000_000_000_000_003)
        self.assertFalse(any(off_again[cap] for cap in CAPABILITIES))
        self.assertEqual(len(json.loads(self.path.read_text(encoding="utf-8"))["grants"]), 1)

    def test_writer_preserves_unrelated_grant_and_unknown_fields(self):
        data = document(["deploy", "control"], "old")
        data["grants"].append({"grant_id": "unrelated", "scopes": [], "expires_at_ns": MAX,
                               "vendor_field": {"keep": True}})
        self.write(data)
        result = set_capability_state(self.path, "local-research",
                                      {"research": True, "paper": False, "live_proposal": False})
        saved = json.loads(self.path.read_text(encoding="utf-8"))
        self.assertTrue(any(g["grant_id"] == "unrelated" and g["vendor_field"] == {"keep": True} for g in saved["grants"]))
        self.assertFalse(any(g["grant_id"] == "old" for g in saved["grants"]))
        self.assertTrue((self.root / result["backup"]).read_text(encoding="utf-8").startswith("{"))

    def test_revision_conflict_does_not_overwrite(self):
        self.write({"schema": "myrmeon-mcp-grants/1", "principal": "local-research", "grants": []})
        first = set_capability_state(self.path, "local-research",
                                     {"research": True, "paper": False, "live_proposal": False})
        before = self.path.read_bytes()
        with self.assertRaises(PolicyError) as conflict:
            set_capability_state(self.path, "local-research",
                                 {"research": True, "paper": False, "live_proposal": True},
                                 expected_revision="0" * 64)
        self.assertEqual(conflict.exception.code, "GRANT_CONFLICT")
        self.assertEqual(self.path.read_bytes(), before)
        # Later expiry on an existing managed grant is never extended.
        data = json.loads(self.path.read_text(encoding="utf-8"))
        data["grants"][0]["expires_at_ns"] = 1_800_000_000_000_000_999
        self.path.write_text(json.dumps(data), encoding="utf-8")
        limited = set_capability_state(self.path, "local-research",
                                       {"research": True, "paper": True, "live_proposal": False},
                                       now_ns=1_800_000_000_000_000_000)
        saved = json.loads(self.path.read_text(encoding="utf-8"))
        self.assertEqual(saved["grants"][0]["expires_at_ns"], 1_800_000_000_000_000_999)
        self.assertTrue(limited["paper"])

    def test_live_read_requires_explicit_managed_grant_and_legacy_writes_turn_it_off(self):
        legacy = dict(research=True, paper=True, live_proposal=True)
        self.write(document(legacy, CAPABILITY_GRANT_ID))
        before = self.state()
        self.assertFalse(before["live_read"])
        store = GrantStore(self.path, "local-research")
        result = set_capability_state(self.path, "local-research", dict(legacy, live_read=True),
                                      expected_revision=before["revision"])
        self.assertTrue(store.require_capabilities(("live_read",)))
        for invalid in (dict(legacy, live_read=1), dict(legacy, unexpected=False), dict(research=True, paper=True)):
            with self.assertRaises(PolicyError) as fault:
                set_capability_state(self.path, "local-research", invalid)
            self.assertEqual(fault.exception.code, "INVALID_CAPABILITIES")
        current = set_capability_state(self.path, "local-research", legacy, expected_revision=result["revision"])
        self.assertFalse(current["live_read"])
        self.assertEqual(store.require_capabilities(())["granted_scopes"], list(legacy))
        audit = json.loads(Path(current["audit_path"]).read_text(encoding="utf-8").splitlines()[-1])
        self.assertTrue(audit["old"]["live_read"])
        self.assertFalse(audit["new"]["live_read"])
        for grant in (document(["live_read"]), document(["live_read"], CAPABILITY_GRANT_ID, {"revoked": True}),
                      document(["live_read"], CAPABILITY_GRANT_ID, {"expires_at_ns": 1})):
            self.write(grant)
            with self.assertRaises(PolicyError) as fault:
                store.require_capabilities(("live_read",))
            self.assertEqual(fault.exception.code, "PERMISSION_DENIED")

    def test_public_catalog_includes_independent_capabilities_and_hides_retired(self):
        public = {tool.name for tool in server.PUBLIC_TOOL_OBJECTS}
        self.assertEqual(public, set(PUBLIC_TOOLS))
        self.assertFalse(public & set(RETIRED_TOOLS))
        self.assertEqual({name for name, caps in TOOL_CAPABILITIES.items() if "live_proposal" in caps},
                         {"propose_contract"})
        for retired in ("capital_allocate", "capital_status", "risk_select", "request_recovery",
                        "submit_single_contract", "capital_activate_contract",
                        "capital_set_profit_policy", "capital_settle_profit"):
            self.assertNotIn(retired, public)
        self.assertIn("submit_strategy_plan", CAPABILITY_TOOLS["paper"])
        self.assertIn("request_paper_activation", CAPABILITY_TOOLS["paper"])
        self.assertIn("compose_strategy", CAPABILITY_TOOLS["research"])
        self.assertIn("research", TOOL_CAPABILITIES["get_task"])
        self.assertIn("paper", TOOL_CAPABILITIES["get_task"])


class ServerCapabilityAuthorizationTests(TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="myrmeon-ai-server-test-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.path = self.root / "grants.json"
        self.facade = object.__new__(server.ManagementFacade)
        self.facade.local_workbench = False
        self.facade.grants = GrantStore(self.path, "local-research")

    def write(self, scopes, managed=True):
        grant = {"grant_id": CAPABILITY_GRANT_ID if managed else "old", "scopes": scopes,
                 "expires_at_ns": MAX}
        if managed:
            grant["source"] = "desktop-ai-access"
        self.path.write_text(json.dumps({"schema": "myrmeon-mcp-grants/1",
                                         "principal": "local-research", "grants": [grant]}), encoding="utf-8")

    def test_authorize_uses_capabilities_not_old_scope_names(self):
        self.write(["research", "paper"])
        self.assertTrue(self.facade._authorize("compose_strategy"))
        self.assertTrue(self.facade._authorize("submit_strategy_plan"))
        with self.assertRaises(PolicyError):
            self.facade._authorize("propose_contract")
        with self.assertRaises(PolicyError):
            self.facade._authorize("request_recovery")
        self.write(["live_proposal"])
        self.assertTrue(self.facade._authorize("propose_contract"))
        with self.assertRaises(PolicyError):
            self.facade._authorize("compose_strategy")
        with self.assertRaises(PolicyError):
            self.facade._authorize("submit_strategy_plan")
        self.write([])
        self.assertTrue(self.facade._authorize("get_session_context"))
        self.assertTrue(self.facade._authorize("get_local_activity"))
        self.assertTrue(self.facade._authorize("open_workbench"))
        for tool in ("compose_strategy", "submit_strategy_plan", "propose_contract"):
            with self.assertRaises(PolicyError):
                self.facade._authorize(tool)

    def test_new_tool_capabilities_are_independent(self):
        groups = {
            "research": ("start_market_recording", "stop_market_recording", "check_market_feed"),
            "paper": ("start_paper_service", "shutdown_paper_service", "pause_paper_strategy", "resume_paper_strategy"),
            "live_read": ("get_live_account", "get_live_activity", "get_live_contract", "get_live_pending_review"),
            "live_proposal": ("propose_contract",),
        }
        self.assertEqual(CAPABILITY_TOOLS["live_read"], set(groups["live_read"]))
        self.assertTrue(CAPABILITY_TOOLS["live_read"].isdisjoint(policy.WRITE_TOOLS))
        for allowed in CAPABILITIES:
            self.write([allowed])
            for required, tools in groups.items():
                for tool in tools:
                    with self.subTest(grant=allowed, tool=tool):
                        self.assertEqual(TOOL_CAPABILITIES[tool], (required,))
                        if allowed == required:
                            self.assertEqual(self.facade._authorize(tool)["granted_scopes"], [allowed])
                        else:
                            with self.assertRaises(PolicyError) as denied:
                                self.facade._authorize(tool)
                            self.assertEqual(denied.exception.code, "PERMISSION_DENIED")

    def test_one_snapshot_even_if_file_is_replaced_during_decision(self):
        rows = [dict(grant_id=key, source="desktop-ai-access", expires_at_ns=expiry, scopes=[scope])
                for key, expiry, scope in (("test-r", 99, "research"), ("test-p", 125, "paper"))]
        store = self.facade.grants
        for ordered in (rows, rows[::-1]):
            self.path.write_text(json.dumps(dict(schema=policy.GRANT_SCHEMA, principal="local-research",
                                                 grants=ordered)), encoding="utf-8")
            load = store._load

            def replace():
                document = load()
                self.write(["live_proposal"])
                return document

            with patch.object(store, "_load", side_effect=replace) as reader, patch.object(
                    policy.time, "time_ns", side_effect=[100]) as clock:
                result = store.require_capabilities(("paper",))
            reader.assert_called_once_with()
            clock.assert_called_once_with()
            self.assertEqual((result["grant_id"], result["expires_at_ns"]), ("test-p", 125))
            self.assertEqual(result["granted_scopes"], ["paper"])
            with self.assertRaises(PolicyError):
                store.require_capabilities(("paper",))

    def test_split_grants_overlap_revocation_and_activity_visibility(self):
        rows = [dict(grant_id=key, source="desktop-ai-access", expires_at_ns=expiry, scopes=[scope])
                for key, expiry, scope in (("r", 120, "research"), ("p1", 110, "paper"), ("p2", 125, "paper"),
                                           ("expired", 100, "live_proposal"), ("revoked", 140, "paper"))]
        rows[-1]["revoked"] = True
        self.path.write_text(json.dumps(dict(schema=policy.GRANT_SCHEMA, principal="local-research",
                                             grants=rows)), encoding="utf-8")
        store = self.facade.grants = GrantStore(self.path, "local-research", now_ns=100)
        with self.assertRaises(PolicyError):
            store.require_capabilities(("live_proposal",))
        decision = store.require_capabilities(("paper", "research"))
        self.assertIsNone(decision["grant_id"])
        self.assertEqual(decision["expires_at_ns"], 120)
        self.assertEqual([g["grant_id"] for g in decision["capability_grants"]["paper"]], ["p2", "p1"])
        self.facade.ledger = type("Fixture", (), {
            "iter_tasks": lambda self: [dict(task_id="proof", principal=server.PRINCIPAL, task_type="STRATEGY_PLAN")],
            "backtest_service_online": lambda self: False,
        })()
        with patch.object(store, "_load", wraps=store._load) as reader:
            activity = server._dispatch(self.facade, "get_local_activity", {}).structured_content
        reader.assert_called_once_with()
        self.assertEqual(activity["authorization_expires_at_ns"], 120)
        self.assertEqual(activity["capability_grants"], decision["capability_grants"])
        self.assertEqual([row["task_id"] for row in activity["tasks"]], ["proof"])
        self.assertTrue(activity["backtest_permitted"])
        self.write([])
        empty = server._dispatch(self.facade, "get_local_activity", {}).structured_content
        self.assertFalse(empty["backtest_permitted"])
        self.assertEqual((empty["tasks"], empty["capability_grants"]), ([], {}))
        self.assertIsNone(empty["authorization_expires_at_ns"])

    def test_revision_and_permissions_use_same_bytes(self):
        self.write(["paper"])
        saved = self.path.read_bytes()
        self.write(["live_proposal"])
        with patch.object(Path, "read_bytes", return_value=saved) as reader:
            result = read_capability_state(self.path, "local-research")
        reader.assert_called_once_with()
        self.assertEqual(result["revision"], hashlib.sha256(saved).hexdigest())
        self.assertTrue(result["paper"])
        self.assertFalse(result["live_proposal"])

    def test_legacy_old_scopes_do_not_authorize_any_capability_tool(self):
        self.write(["deploy", "control", "capital_use", "capital_manage", "risk_select", "execute_once"], managed=False)
        for tool in ("compose_strategy", "submit_strategy_plan", "propose_contract"):
            with self.assertRaises(PolicyError):
                self.facade._authorize(tool)

    def test_dispatch_rejects_retired_tool_before_any_effect(self):
        with patch.object(server, "FACADE", self.facade):
            result = server.dispatch_tool("request_recovery", {})
        self.assertTrue(result.is_error)
        self.assertEqual(result.structured_content["error"], "CAPABILITY_RETIRED")
        for name in RETIRED_TOOLS:
            self.assertNotIn(name, {tool.name for tool in server.PUBLIC_TOOL_OBJECTS})

    def test_on_list_tools_only_advertises_capability_surface(self):
        with patch.object(server, "FACADE", self.facade):
            listed = asyncio.run(server.on_list_tools(None, None))
        names = {tool.name for tool in listed.tools}
        self.assertEqual(names, set(PUBLIC_TOOLS))
        self.assertNotIn("capital_allocate", names)
        self.assertNotIn("request_recovery", names)


class PaperCapabilityDelegationTests(TestCase):
    def test_paper_capability_derives_and_restores_short_lived_native_delegation(self):
        temp = tempfile.TemporaryDirectory(prefix="myrmeon-ai-paper-")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        lane = root / "paper-lane"
        lane.mkdir()
        for name, body in {
            "control.json": {"mode": "PAPER"},
            "service.json": {"mode": "PAPER", "venue": {"kind": "sim"}},
            "venue.json": {"fixture": True},
        }.items():
            (lane / name).write_text(json.dumps(body), encoding="utf-8")
        (root / "scripts").mkdir()
        (root / "scripts" / "Myrmeon.py").write_text("# synthetic operator entry\n", encoding="utf-8")
        facade = object.__new__(server.ManagementFacade)
        facade._trusted_status = lambda timeout_s=None: ({"auth_generation": 3}, "")
        seen = {}

        class Reply:
            returncode = 0
            stderr = b""
            stdout = json.dumps({"status": "APPROVED", "approval_ref": "paper-0123456789abcdef"}).encode()

        def fake_run(arguments, **kwargs):
            seen["arguments"] = arguments
            delegation_path = lane / "paper-delegation.json"
            seen["delegation"] = json.loads(delegation_path.read_text(encoding="utf-8"))
            return Reply()

        with patch.object(server, "CONTROL_CONFIG", lane / "control.json"), \
                patch.object(server, "ROOT", root), \
                patch.object(server, "PRINCIPAL", "local-research"), \
                patch.object(server.subprocess, "run", side_effect=fake_run):
            approval_ref, store = facade._delegated_paper_approval({"manifest": {"strategy_id": "s"}})
        self.assertEqual(approval_ref, "paper-0123456789abcdef")
        self.assertIn("--delegated-only", seen["arguments"])
        self.assertIn("--principal", seen["arguments"])
        self.assertIn("local-research", seen["arguments"])
        delegation = seen["delegation"]
        self.assertEqual(delegation["schema"], "myrmeon-paper-install-delegation/1")
        self.assertEqual(delegation["auth_generation"], 3)
        self.assertEqual(delegation["configuration"], {
            name: hashlib.sha256((lane / name).read_bytes()).hexdigest()
            for name in ("service.json", "control.json", "venue.json")
        })
        self.assertGreater(delegation["expires_at_ns"], 0)
        # The temporary derivation is not left behind as a second authority.
        self.assertFalse((lane / "paper-delegation.json").exists())

    def test_paper_capability_refuses_live_lane(self):
        temp = tempfile.TemporaryDirectory(prefix="myrmeon-ai-paper-live-")
        self.addCleanup(temp.cleanup)
        lane = Path(temp.name) / "live-lane"
        lane.mkdir()
        (lane / "control.json").write_text(json.dumps({"mode": "LIVE"}), encoding="utf-8")
        (lane / "service.json").write_text(json.dumps({"mode": "LIVE"}), encoding="utf-8")
        (Path(temp.name) / "scripts").mkdir()
        (Path(temp.name) / "scripts" / "Myrmeon.py").write_text("# synthetic\n", encoding="utf-8")
        facade = object.__new__(server.ManagementFacade)
        with patch.object(server, "CONTROL_CONFIG", lane / "control.json"), patch.object(server, "ROOT", Path(temp.name)):
            with self.assertRaises(PolicyError) as denied:
                facade._delegated_paper_approval({"manifest": {"strategy_id": "s"}})
        self.assertEqual(denied.exception.code, "PAPER_ONLY")


class BridgeAiPermissionsPayloadTests(TestCase):
    def test_tauri_nested_payload_and_flat_bridge_payload_both_save(self):
        temp = tempfile.TemporaryDirectory(prefix="myrmeon-ai-bridge-shape-")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        grant_path = root / "grants.json"
        grant_path.write_text(json.dumps({"schema": "myrmeon-mcp-grants/1",
                                           "principal": "local-research", "grants": []}), encoding="utf-8")
        bridge_dir = str(Path(__file__).resolve().parents[2] / "desktop" / "bridge")
        if bridge_dir not in sys.path:
            sys.path.insert(0, bridge_dir)
        environment = {
            "MYRMEON_DESKTOP_CONFIG_ROOT": str(root),
            "MYRMEON_MCP_GRANT_FILE": str(grant_path),
            "MYRMEON_MCP_PRINCIPAL": "local-research",
        }
        with patch.dict(os.environ, environment):
            import workbench_bridge
            before = workbench_bridge.ai_permissions_get({})
            # This is exactly what the Tauri command sends to the bridge.
            nested = workbench_bridge.ai_permissions_set({
                "values": {"research": True, "paper": True, "live_proposal": False},
                "expected_revision": before["revision"],
            })
            self.assertTrue(nested["research"] and nested["paper"])
            self.assertFalse(nested["live_proposal"])
            self.assertFalse(nested["live_read"])
            read_only = workbench_bridge.ai_permissions_set({
                "values": {"research": False, "paper": False, "live_proposal": False, "live_read": True},
                "expected_revision": nested["revision"],
            })
            self.assertEqual([cap for cap in CAPABILITIES if read_only[cap]], ["live_read"])
            self.assertTrue(workbench_bridge.ai_permissions_get({})["live_read"])
            # Existing flat callers remain supported. Omission must disable Live reads.
            off = workbench_bridge.ai_permissions_set({
                "research": False, "paper": False, "live_proposal": False,
                "expected_revision": read_only["revision"],
            })
            self.assertFalse(any(off[name] for name in CAPABILITIES))
