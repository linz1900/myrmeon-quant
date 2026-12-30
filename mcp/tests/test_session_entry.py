"""Regression tests for intentional Parent entry. No network, trading or real workspace."""
import asyncio
import json
import os
from pathlib import Path
import tempfile
from unittest import TestCase, skipUnless
from unittest.mock import patch

import myrmeon_mcp_server as server
import myrmeon_rsi as rsi
from myrmeon_mcp_ledger import TASK_FAILED, TASK_RUNNING, EFFECT_CONTROL
from myrmeon_mcp_policy import PolicyError
from myrmeon_mcp_schema import validate, SchemaViolation


class SessionEntryTests(TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = root = Path(temp.name).resolve()
        self.data = root / "data"
        rsi.initialize(self.data)
        settings = patch.multiple(
            server, STATE_DIR=root/"state", PRINCIPAL="test", GRANT_FILE=root/"grants.json",
            DATA_ROOT=self.data, AUDIT_LOG=root/"audit", FACADE=None, CONTROL_CONFIG=root/"control.json",
            LIFECYCLE_STATE_DIR=root/"strategies", RESEARCH_CATALOG=root/"catalog.json",
            BACKTEST_PRESETS=root/"presets.json")
        settings.start()
        self.addCleanup(settings.stop)
        self.grant("research", "data")
        self.api = server.facade()

    def grant(self, *scopes):
        selected = [capability for capability in ("research", "paper", "live_proposal") if capability in scopes]
        if "paper" in selected and "research" not in selected:
            selected.insert(0, "research")
        server.GRANT_FILE.write_text(json.dumps(dict(schema="myrmeon-mcp-grants/1",
            principal="test", grants=[dict(grant_id="ai-access", source="desktop-ai-access",
                                            scopes=selected, expires_at_ns=2**63-1)])))

    def session(self, **args):
        validate(server.SCHEMAS["get_session_context"], args)
        return server.dispatch_tool("get_session_context", args).structured_content

    def test_optional_reviewer_and_navigation(self):
        rsi.prepare_resources(self.data)
        info = self.session()
        method = "myrmeon-reviewer"
        self.assertEqual(info["effective_methods"][method], rsi.INITIAL)
        self.assertEqual(set(info["documents"]), {"agents", "charter", "parent"})
        def read(**args):
            validate(server.SCHEMAS["read_research_method"], args)
            return server.dispatch_tool("read_research_method", args).structured_content
        bundled = read(source="program", method=method)["markdown"]
        self.assertEqual(read(method=method, revision=rsi.INITIAL)["markdown"], bundled)
        self.assertIn("research-tools", read(method="workspace-map")["markdown"])
        self.assertIn("notes/", read(method="meta-index")["markdown"])
        note = self.data/"research-memory/meta/notes/local.md"
        note.write_text("private observation")
        rsi.prepare_resources(self.data)
        self.assertEqual(note.read_text(), "private observation")
        self.assertNotIn("private observation", read(method="meta-index")["markdown"])
        self.assertIn("B005", read(method="tool-index")["markdown"])
        self.assertFalse(read(method="tool-index", revision="wrong")["ok"])
        self.grant("data")
        with self.assertRaises(PolicyError):
            read(method="workspace-map")

    def test_meta_reply_is_available_on_demand_and_distinct_from_user_decisions(self):
        root = self.data / "skills"
        before = (root / "INDEX.md").read_bytes()
        rsi.stage_candidates(self.data)
        self.assertEqual(before, (root / "INDEX.md").read_bytes())
        template = Path("templates/reviewer-response.json")
        for folder in ("revisions", "candidates"):
            parent = root / "myrmeon-parent" / folder / rsi.INITIAL
            self.assertIn(template.as_posix(), (parent / "SKILL.md").read_text(encoding="utf-8"))
            reply = json.loads((parent / template).read_bytes())
            self.assertEqual(reply["event"], "parent_response")
            self.assertEqual(reply["protocol"], "myrmeon-meta/2")
            self.assertEqual(set(reply), {"protocol", "event", "objective_id", "local_run_id",
                                          "issue", "decision", "basis", "next"})
        self.assertNotIn("<parent_decision>", json.dumps(self.session()))
        files = (rsi.PROGRAM_ROOT / "release/runtime-files.txt").read_text(encoding="utf-8").splitlines()
        self.assertIn("mcp/skills/myrmeon-parent/" + template.as_posix(), files)

    def test_meta_criticism_and_veto_ship_as_a_pair(self):
        rsi.stage_candidates(self.data)
        for folder in ("revisions", "candidates"):
            def method(name):
                path = self.data / "skills" / name / folder / rsi.INITIAL / "SKILL.md"
                return path.read_text(encoding="utf-8")
            parent = method("myrmeon-parent")
            meta = method("myrmeon-reviewer")
            for text in (parent, meta):
                self.assertIn("Charter §§1.3–1.4", text)
                self.assertIn("entire current research objective", text)
                self.assertNotIn("one explicit VETO", text)
            self.assertIn("Use VETO only when necessary", meta)
            self.assertIn("directly from the bound Meta", parent)
            self.assertIn("reviewer.md", meta)
            self.assertIn("sidestepped", meta)
        charter = self.session()["documents"]["charter"]
        self.assertIn("No quota applies", charter)
        self.assertIn("Parent must immediately pause all research on the current objective", charter)
        self.assertIn("instruct delegates to pause", charter)
        self.assertIn("Reviewer withdraws the veto or the user explicitly directs resumption", charter)
        self.assertIn("no authority over trading, reconciliation or safety operations", charter)

    def test_existing_workspace_and_reviewer_rollback(self):
        catalogue = self.data/"skills/INDEX.md"
        original = catalogue.read_bytes()
        legacy = b"".join(x for x in original.splitlines(True) if b"myrmeon-reviewer" not in x)
        catalogue.write_bytes(legacy)
        rsi.stage_candidates(self.data)
        local = catalogue.parent/"myrmeon-reviewer/candidates"/rsi.INITIAL/"SKILL.md"
        self.assertTrue(local.is_file())
        local.write_text("edited")
        with self.assertRaises(FileExistsError):
            rsi.stage_candidates(self.data)
        self.assertEqual(local.read_text(), "edited")
        rsi.prepare_resources(self.data)
        index = self.data/"research-tools/INDEX.md"
        index.write_bytes(b"local tools")
        rsi.prepare_resources(self.data)
        self.assertEqual(index.read_bytes(), b"local tools")
        self.assertFalse(rsi.initialize(self.data))
        self.assertEqual(catalogue.read_bytes(), legacy)
        self.assertNotIn("myrmeon-reviewer", self.session()["effective_methods"])
        catalogue.write_bytes(original)
        self.assertIn("myrmeon-reviewer", self.session()["effective_methods"])
        catalogue.write_bytes(legacy)
        self.assertTrue(self.session()["parent_ready"])

    def test_first_entry_and_offline_no_control(self):
        with patch.object(self.api, "_trusted_status", side_effect=AssertionError):
            info = self.session(known_context=None)
        self.assertTrue(info["parent_ready"])
        self.assertEqual(info["documents"]["charter"], (rsi.PROGRAM_ROOT/"RSI-CHARTER.md").read_bytes().decode())
        self.assertIn("myrmeon-parent", info["documents"]["parent"])
        self.assertEqual(info["backtest_service"], "OFFLINE")
        self.assertEqual(info["control"]["state"], "UNAUTHORIZED")
        self.assertEqual(info["critical_alerts"], [])
        self.assertIsNone(info["active_objective"])
        self.assertEqual(info["active_tasks_count"], 0)
        self.assertIsNone(self.api.startup)

    def test_installed_session_tracks_pending_selection_and_same_version_reinstall(self):
        prefix = self.root / "installation"
        program = prefix / "versions" / "2.5.0-test"
        program.mkdir(parents=True)
        for name in ("AGENTS.md", "RSI-CHARTER.md"):
            (program / name).write_bytes((rsi.PROGRAM_ROOT / name).read_bytes())
        pointer = prefix / "current.json"
        marker = prefix / "selection.pending.json"
        document = {"schema": "myrmeon-install-current/1", "dir": "versions/" + program.name}
        pointer.write_text(json.dumps(document))
        with patch.object(rsi, "PROGRAM_ROOT", program):
            self.assertTrue(self.session()["parent_ready"])
            marker.touch()
            pending = self.session()
            self.assertFalse(pending["parent_ready"])
            self.assertIn("INSTALL_IDENTITY_UNVERIFIED", pending["critical_alerts"])
            document["dir"] += "-g" + "b" * 32
            (prefix / document["dir"]).mkdir()
            pointer.write_text(json.dumps(document))
            marker.unlink()
            stale = self.session()
            self.assertFalse(stale["parent_ready"])
            self.assertEqual(stale["critical_alerts"], ["RECONNECT_AFTER_UPGRADE"])
            self.assertEqual(stale["program_root"], str(program))

    def installed(self):
        prefix = self.root / "installation"
        root = prefix / "versions" / "2.5.0-test"
        root.mkdir(parents=True)
        pointer = prefix / "current.json"
        document = {"schema": "myrmeon-install-current/1", "dir": "versions/" + root.name}
        pointer.write_text(json.dumps(document), encoding="utf-8-sig")
        self.enterContext(patch.object(rsi, "PROGRAM_ROOT", root))
        return pointer, prefix / "selection.pending.json", document

    def test_selection_fences_public_and_workbench_calls_before_recovery(self):
        pointer, marker, document = self.installed()
        activate = dict(action="activate", objective_id="synthetic", title="Synthetic", expected_revision=0)
        self.assertTrue(server.dispatch_tool("update_research_objective", activate).structured_content["ok"])
        marker.touch()
        with patch.object(self.api, "ensure_recovered", side_effect=AssertionError), \
                patch.object(server, "_dispatch", side_effect=AssertionError):
            for local, names in ((False, server.PUBLIC_TOOLS), (True, server.WORKBENCH_TOOLS)):
                with patch.object(self.api, "local_workbench", local):
                    for name in names - {"get_session_context"}:
                        with self.subTest(local=local, tool=name):
                            blocked = server.dispatch_tool(name, {})
                            self.assertTrue(blocked.is_error)
                            self.assertEqual(blocked.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")
                            self.assertIn("reconnect", blocked.content[0].text)
                            if name == "request_stop":
                                self.assertIn("STOP", blocked.content[0].text)
            document["dir"] += "-g" + "a" * 32
            (pointer.parent / document["dir"]).mkdir()
            pointer.write_text(json.dumps(document))
            marker.unlink()
            blocked = server.dispatch_tool("update_research_objective", dict(activate, expected_revision=1))
            self.assertEqual(blocked.structured_content["error"], "RECONNECT_AFTER_UPGRADE")
        self.assertIsNone(self.api.startup)

    def test_stale_context_skips_documents_locks_and_control(self):
        _, marker, _ = self.installed()
        marker.touch()
        self.grant("paper")
        server.CONTROL_CONFIG.touch()
        with patch.object(self.api, "_trusted_status", side_effect=AssertionError), \
                patch.object(self.api.ledger, "backtest_service_online", side_effect=AssertionError), \
                patch.object(self.api.ledger, "session_activity", side_effect=AssertionError), \
                patch.object(server.session_entry, "core_documents", side_effect=AssertionError):
            response = server.dispatch_tool("get_session_context", {"text_only": True})
            data = json.loads(response.content[0].text)
            self.assertFalse(data["parent_ready"])
            self.assertNotIn("documents", data)
            self.assertIn("reconnect", data["detail"])
            self.assertEqual(data["critical_alerts"], ["INSTALL_IDENTITY_UNVERIFIED"])

    def test_unverified_selector_fences_cold_start_and_stdio_calls(self):
        pointer, _, document = self.installed()
        before = server.AUDIT_LOG.read_bytes()
        request = server.CallToolRequestParams(name="submit_backtest", arguments={})
        with patch.object(server, "FACADE", None), patch.object(server, "ManagementFacade", side_effect=AssertionError):
            pointer.unlink()
            with self.assertLogs(server.LOG, level="ERROR") as messages:
                self.assertEqual(server.main(), 2)
            self.assertIn("reconnect", messages.output[0])
            asyncio.run(server.on_list_tools(None, None))
            blocked = asyncio.run(server.on_call_tool(None, request))
            self.assertEqual(blocked.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")
            for invalid in ("{", "null", json.dumps(dict(document, schema="unknown")),
                            '{"dir":"versions/old",' + json.dumps(document)[1:],
                            json.dumps(dict(document, Dir="versions/other")),
                            json.dumps(dict(document, dir="versions/../" + document["dir"])),
                            json.dumps(dict(document, dir="versions/missing"))):
                with self.subTest(pointer=invalid):
                    pointer.write_text(invalid)
                    result = server.dispatch_tool("get_task", {})
                    self.assertEqual(result.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")
            pointer.write_text(json.dumps(document))
            with patch.object(Path, "open", side_effect=PermissionError):
                result = server.dispatch_tool("get_task", {})
                self.assertEqual(result.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")
            with patch.object(Path, "lstat", side_effect=PermissionError):
                result = server.dispatch_tool("get_task", {})
                self.assertEqual(result.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")
        self.assertEqual(server.AUDIT_LOG.read_bytes(), before)

    @skipUnless(os.name == "nt", "Windows installer uses atomic replacement or deletion")
    def test_selector_pinned_through_recovery_and_dispatch_only(self):
        pointer, _, _ = self.installed()
        candidate = pointer.with_name("candidate.json")

        def assert_pinned(*_):
            with self.assertRaises(PermissionError):
                candidate.replace(pointer)
            with self.assertRaises(PermissionError):
                pointer.unlink()

        def check_dispatch(*_):
            assert_pinned()
            raise RuntimeError("synthetic tool failure")

        candidate.write_bytes(pointer.read_bytes())
        with patch.object(self.api, "ensure_recovered", side_effect=assert_pinned), \
                patch.object(self.api, "tool_submit_backtest", side_effect=check_dispatch):
            with self.assertRaisesRegex(RuntimeError, "synthetic tool failure"):
                server.dispatch_tool("submit_backtest", {})
        candidate.replace(pointer)
        server.dispatch_tool("get_session_context", {})
        pointer.unlink()

    def test_selection_rechecked_after_recovery_and_for_internal_dispatch(self):
        _, marker, _ = self.installed()
        with patch.object(self.api, "ensure_recovered", side_effect=marker.touch), \
                patch.object(self.api, "tool_submit_backtest", side_effect=AssertionError):
            for result in (server.dispatch_tool("submit_backtest", {}),
                           server._dispatch(self.api, "submit_backtest", {})):
                self.assertEqual(result.structured_content["error"], "INSTALL_IDENTITY_UNVERIFIED")

    def test_repeat_refresh_grants_and_text_clients(self):
        first = self.session()
        key = first["known_context"]
        with patch.object(rsi, "read_document", side_effect=AssertionError):
            self.assertEqual(self.session(known_context=key)["documents"], {})
        raw = server.dispatch_tool("get_session_context", {"text_only":True})
        self.assertEqual(json.loads(raw.content[0].text)["documents"], first["documents"])
        self.grant("data")
        info = self.session(known_context=key)
        self.assertFalse(info["parent_ready"])
        self.assertNotIn("documents", info)
        self.assertEqual(info["backtest_service"], "UNAUTHORIZED")
        self.grant()
        self.assertEqual(self.session()["scopes"], [])

    def test_invalid_grants_still_fail(self):
        server.GRANT_FILE.write_text("{}")
        with self.assertRaises(PolicyError):
            self.session()

    def test_changed_revision_and_missing_selection(self):
        before = self.session()
        catalog = self.data/"skills/INDEX.md"
        revision = catalog.parent/"myrmeon-parent/revisions/custom"
        revision.mkdir()
        (revision/"SKILL.md").write_text("adopted")
        catalog.write_text(catalog.read_text().replace(rsi.INITIAL, "custom", 1))
        self.assertFalse(rsi.initialize(self.data))
        new = self.session(known_context=before["known_context"])
        self.assertEqual(new["documents"]["parent"], "adopted")
        (revision/"SKILL.md").write_text("revised")
        self.assertEqual(self.session(known_context=new["known_context"])["documents"]["parent"], "revised")
        catalog.write_text("# incomplete")
        self.assertIn("CORE_DOCUMENT_UNAVAILABLE",self.session()["critical_alerts"])

    def test_workspace_switch_and_legacy_adoption(self):
        old = self.session()
        other = self.root/"second"
        with patch.object(rsi,"INITIAL","2.1.0-agent-ops-v3"):
            rsi.initialize(other)
        with patch.object(server, "DATA_ROOT", other):
            new = self.session(known_context=old["known_context"])
        self.assertIn("parent",new["documents"])
        self.assertNotEqual(old["workspace_id"],new["workspace_id"])
        self.assertEqual(new["effective_methods"]["myrmeon-parent"], "2.1.0-agent-ops-v3")

    def test_no_inventory_even_with_large_histories(self):
        memory = self.data/"research-memory"
        memory.mkdir()
        for i in range(500):
            (memory/f"{i}.md").write_text("unrelated historical conclusion")
        server.RESEARCH_CATALOG.write_text(json.dumps({"datasets":[{"id":str(i)} for i in range(10000)]}))
        server.BACKTEST_PRESETS.write_text("not needed")
        orig = Path.open
        def checked(path, *args, **kwargs):
            self.assertNotIn(memory, path.parents)
            self.assertNotIn(path, (server.RESEARCH_CATALOG,server.BACKTEST_PRESETS))
            return orig(path,*args,**kwargs)
        with patch.object(Path, "open", checked), patch.object(self.api.ledger,"recover",side_effect=AssertionError), \
             patch.object(self.api.product,"call",side_effect=AssertionError), \
             patch.object(server.subprocess,"Popen",side_effect=AssertionError), \
             patch.object(self.api,"_ensure_backtest_service",side_effect=AssertionError):
            self.assertNotIn("unrelated historical",str(self.session()))
        self.assertFalse((self.api.principal_state/"index").exists())

    def test_activity_never_pages_ended_tasks(self):
        ledger = self.api.ledger
        ledger.recover()
        for i,kind in enumerate(("BACKTEST","STRATEGY_PLAN","BACKTEST")):
            ledger.create_task(dict(task_id=f"t{i}",task_type=kind, principal="test",
                                    created_at_ns=1,state=TASK_FAILED if i==2 else TASK_RUNNING))
        with patch.object(ledger,"page_task_summaries",side_effect=AssertionError), \
             patch.object(ledger,"iter_tasks",side_effect=AssertionError):
            self.assertEqual(self.session()["active_tasks_count"],1)
            self.grant("paper")
            self.assertEqual(self.session()["active_tasks_count"],2)
            ledger.update_task("t1", state="INSTALL_REQUESTED")
            self.assertIn("INSTALL_RECEIPT_PENDING",self.session()["critical_alerts"])
            ledger.update_task("t0", state=TASK_FAILED)
            self.assertEqual(self.session()["active_tasks_count"],1)
            self.assertNotIn("tasks",self.session())

    def test_objective_explicit_only(self):
        def update(action, revision, **extra):
            args = dict(action=action,expected_revision=revision,objective_id="q1",**extra)
            validate(server.SCHEMAS["update_research_objective"],args)
            return server.dispatch_tool("update_research_objective",args).structured_content
        self.assertTrue(update("activate",0,title="Check execution",task_ids=["abc"])["ok"])
        self.assertEqual(self.session()["active_objective"]["task_ids"],["abc"])
        self.assertFalse(update("complete",0)["ok"])
        self.assertTrue(update("complete",1)["ok"])
        self.assertIsNone(self.session()["active_objective"])
        with self.assertRaises(SchemaViolation):
            update("activate",2,title="bad",path="../file")
        self.grant("data")
        with self.assertRaises(PolicyError):
            update("activate",2,title="ignored")

    def test_risk_rechecked_no_lifecycle(self):
        self.grant("paper")
        server.CONTROL_CONFIG.touch()
        facts = dict(stopped=True,open_orders=2,unknown_orders=1,unresolved_liabilities=1)
        with patch.object(self.api,"_trusted_status",side_effect=[(facts,""),(None,"offline")]), \
             patch.object(self.api.lifecycle,"query",side_effect=AssertionError):
            first=self.session()
            self.assertTrue({"STOP","OPEN_ORDERS","UNKNOWN_ORDERS","UNRESOLVED_LIABILITIES"}
                            <=set(first["critical_alerts"]))
            self.assertIn("CONTROL_STATUS_UNAVAILABLE",self.session(
                known_context=first["known_context"])["critical_alerts"])

    @staticmethod
    def account_status(**changes):
        row = dict(schema="myrmeon-responsibilities/1", scope="account", as_of_ns=123,
                   sending_stopped=False, stop_durable=None, orders_state="CLEAR", economic_state="CLEAR",
                   order_count=0, unknown_count=0, terminal_missing=0, position_count=0,
                   pending_fills=0, pending_installations=0, settlement_pending=False,
                   journal_durable=9, economic_sequence=9, orders=[], positions=[], reserved=[],
                   risk={"private": "hidden"})
        row.update(changes)
        return dict(stopped=False, open_orders=0, send_control="AUTHORIZED",
                    unresolved_settlement=False, responsibilities=row)

    def test_account_liabilities_with_no_open_orders_and_rechecked_zero(self):
        self.grant("paper")
        server.CONTROL_CONFIG.touch()
        settlement = self.account_status(orders_state="UNKNOWN", economic_state="PENDING",
                                         settlement_pending=True, pending_installations=0)
        settlement["unresolved_settlement"] = True
        unknown = self.account_status(orders_state="PENDING", economic_state="PENDING",
                                      unknown_count=1, order_count=1, sending_stopped=True,
                                      orders=[{"order_id": "private-order"}])
        unknown["send_control"] = "UNKNOWN_CONTROL"
        pending = self.account_status(orders_state="PENDING", economic_state="PENDING",
                                      pending_installations=1, settlement_pending=True)
        uncertain = self.account_status(orders_state="UNKNOWN", economic_state="UNKNOWN")
        replies = [settlement, unknown, pending, uncertain, self.account_status(), None]
        with patch.object(self.api, "_trusted_status", side_effect=[(row, "") for row in replies]), \
             patch.object(self.api.lifecycle, "query", side_effect=AssertionError):
            first = self.session()
            known = dict(known_context=first["known_context"])
            self.assertEqual(first["control"]["open_orders"], 0)
            self.assertEqual(first["control"]["liability_state"], "PENDING")
            self.assertTrue({"SETTLEMENT_PENDING", "UNRESOLVED_LIABILITIES"} <= set(first["critical_alerts"]))
            self.assertIsNone(first["control"]["unresolved_liabilities"])
            second = self.session(**known)
            self.assertTrue({"STOP", "UNKNOWN_CONTROL", "UNKNOWN_ORDERS", "UNRESOLVED_LIABILITIES"}
                            <= set(second["critical_alerts"]))
            self.assertEqual(second["control"]["unknown_orders"], 1)
            self.assertNotIn("private-order", json.dumps(second["control"]))
            self.assertNotIn("risk", second["control"]["responsibilities"])
            third = self.session(**known)
            self.assertIn("SETTLEMENT_PENDING", third["critical_alerts"])
            self.assertEqual(third["control"]["responsibilities"]["pending_installations"], 1)
            fourth = self.session(**known)
            self.assertEqual(fourth["control"]["liability_state"], "UNKNOWN")
            self.assertIn("LIABILITIES_UNKNOWN", fourth["critical_alerts"])
            clear = self.session(**known)
            control = clear["control"]
            self.assertEqual((control["state"], control["liability_state"]), ("ONLINE", "CLEAR"))
            self.assertEqual(control["unknown_orders"], 0)
            self.assertIs(control["responsibilities"]["settlement_pending"], False)
            self.assertEqual(control["responsibilities"]["as_of_ns"], 123)
            self.assertFalse(clear["critical_alerts"])
            offline = self.session(**known)
            self.assertEqual(offline["control"]["liability_state"], "UNAVAILABLE")
            self.assertIn("CONTROL_STATUS_UNAVAILABLE", offline["critical_alerts"])

    def test_legacy_counts_and_malformed_responsibilities_never_imply_clear(self):
        self.grant("paper")
        server.CONTROL_CONFIG.touch()
        legacy = dict(stopped=False, open_orders=0, unknown_orders=2, unresolved_unknown_orders=1,
                      unresolved_liabilities=3, unresolved_settlement=True, send_control="UNKNOWN")
        with patch.object(self.api, "_trusted_status", return_value=(legacy, "")):
            info = self.session()
            self.assertEqual(info["control"]["unknown_orders"], 2)
            self.assertEqual(info["control"]["liability_state"], "UNAVAILABLE")
            self.assertTrue({"UNKNOWN", "UNKNOWN_ORDERS", "UNRESOLVED_UNKNOWN_ORDERS", "SETTLEMENT_PENDING",
                             "UNRESOLVED_LIABILITIES", "LIABILITIES_UNAVAILABLE"} <= set(info["critical_alerts"]))
        missing = self.account_status()
        del missing["responsibilities"]["unknown_count"]
        incomplete = self.account_status()
        del incomplete["responsibilities"]["settlement_pending"]
        for reply in (
            dict(stopped=False, open_orders=0), dict(stopped=False, responsibilities=[]),
            self.account_status(scope="one-strategy"), self.account_status(schema="future-schema"),
            missing, incomplete, self.account_status(unknown_count=False), self.account_status(unknown_count=-1),
            self.account_status(orders_state=[]), self.account_status(settlement_pending=0),
            self.account_status(pending_fills="0"), self.account_status(order_count=1),
        ):
            with self.subTest(reply=reply), patch.object(self.api, "_trusted_status", return_value=(reply, "")):
                info = self.session(known_context=info["known_context"])
                self.assertEqual(info["control"]["state"], "ONLINE")
                self.assertEqual(info["control"]["liability_state"], "UNAVAILABLE")
                self.assertIn("LIABILITIES_UNAVAILABLE", info["critical_alerts"])
                view = info["control"]["responsibilities"]
                if view is None or view["unknown_count"] is None:
                    self.assertIsNone(info["control"]["unknown_orders"])
        conflict = dict(self.account_status(), unknown_orders=2)
        with patch.object(self.api, "_trusted_status", return_value=(conflict, "")):
            info = self.session(known_context=info["known_context"])
            self.assertIsNone(info["control"]["unknown_orders"])
            self.assertIn("UNKNOWN_ORDERS", info["critical_alerts"])
            self.assertEqual(info["control"]["liability_state"], "UNAVAILABLE")

    def test_liability_only_requires_fresh_resources_even_after_durable_progress(self):
        self.grant("paper")
        server.CONTROL_CONFIG.touch()
        narrow = dict(stopped=False, economic_restore_complete=True, recovery_basis="PERSONAL_LIABILITY_ONLY",
                      recovery_proof=dict(local_order_coverage=True, account_history=False,
                                          reverse_inventory=False, private="omit"))
        legacy = dict(stopped=False, economic_restore_complete=True,
                      restore_reason="PERSONAL_LIABILITY_RECOVERED_CURRENT_RESOURCES_REQUIRED")
        strict = dict(stopped=False, economic_restore_complete=True)
        states = [dict(narrow, economic_restore_complete=False), narrow, legacy, strict]
        with patch.object(self.api, "_trusted_status", side_effect=[(row, "") for row in states]):
            first = self.session()
            self.assertTrue({"RECOVERY_INCOMPLETE", "CURRENT_RESOURCES_REQUIRED"} <= set(first["critical_alerts"]))
            for i in range(2):
                result = self.session(known_context=first["known_context"])
                self.assertNotIn("RECOVERY_INCOMPLETE", result["critical_alerts"])
                self.assertIn("CURRENT_RESOURCES_REQUIRED", result["critical_alerts"])
                self.assertTrue(result["control"]["current_resources_required"])
                self.assertEqual(result["control"]["recovery_basis"], "PERSONAL_LIABILITY_ONLY")
                if i == 0:
                    self.assertEqual(result["control"]["recovery_proof"],
                                     dict(local_order_coverage=True, account_history=False, reverse_inventory=False))
            last = self.session(known_context=first["known_context"])
            self.assertNotIn("CURRENT_RESOURCES_REQUIRED", last["critical_alerts"])
            self.assertNotIn("recovery_basis", last["control"])

    def test_unresolved_control_and_recovery_barrier(self):
        self.grant("paper")
        ledger = self.api.ledger
        ledger.begin("request_stop","cmd","b"*64,EFFECT_CONTROL)
        with patch.object(server,"FACADE",None):
            current=server.facade()
            self.assertIn("UNCERTAIN_CONTROL",self.session()["critical_alerts"])
            self.assertIsNone(current.startup)
            with patch.object(current.ledger,"recover",side_effect=RuntimeError("blocked")), \
                 patch.object(current,"tool_request_stop",side_effect=AssertionError):
                with self.assertRaises(RuntimeError):
                    server.dispatch_tool("request_stop",{})
            server.dispatch_tool("get_local_activity",{})
            self.assertEqual(current.startup["uncertain_control_intents"],1)

    def test_corrupt_summary_not_empty(self):
        self.api.ledger.recover()
        self.api.ledger.locator_manifest_path.write_text("{}")
        info=self.session()
        self.assertIn("LEDGER_UNVERIFIED",info["critical_alerts"])
        self.assertIsNone(info["active_tasks_count"])

    def test_intent_routing(self):
        entry=(rsi.PROGRAM_ROOT/"AGENTS.md").read_text(encoding="utf8")
        for phrase in ("Myrmeon 启动","启动 Myrmeon","进入 Myrmeon","开始 Myrmeon"):
            self.assertIn(phrase,entry)
        host = (rsi.PROGRAM_ROOT/"mcp/skills/myrmeon-parent-entry/SKILL.md").read_text(encoding="utf8")
        for guide in (entry, host):
            self.assertIn("offer to open the desktop workbench once", guide)
            self.assertIn("language of the conversation", guide)
            self.assertIn("Default to English only if unclear", guide)
            self.assertIn("Wait for an explicit yes", guide)
        self.assertIn("only on request",entry)
        self.assertIn("Frame fresh questions",entry)
        self.assertIn("named receipts",entry)
        with patch.object(self.api.product,"call",return_value={"datasets":[]}) as call:
            server.dispatch_tool("list_datasets",{})
            call.assert_called_once()
