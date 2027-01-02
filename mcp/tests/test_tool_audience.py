"""Discovery hints must not confer authority or change the published tool set."""

import asyncio
import hashlib
import json
from contextlib import nullcontext
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

from mcp.types import ListToolsResult

import myrmeon_mcp_policy as policy
import myrmeon_mcp_server as server


def catalog(local):
    with patch.object(server, "FACADE", SimpleNamespace(local_workbench=local)), \
            patch.object(server, "_observe_connection"):
        result = asyncio.run(server.on_list_tools(None, None))
    wire = result.model_dump_json(by_alias=True, exclude_none=True)
    tools = json.loads(wire)["tools"]
    observed = {item["name"]: item for item in tools}
    assert len(observed) == len(tools)
    decoded = ListToolsResult.model_validate_json(wire)
    for tool in decoded.tools:
        assert tool.meta == observed[tool.name]["_meta"]
    return observed


class ToolAudienceTests(TestCase):
    def test_wire_preserves_both_catalogs_and_input_schemas(self):
        for local, expected in ((False, policy.PUBLIC_TOOLS), (True, policy.WORKBENCH_TOOLS)):
            items = catalog(local)
            self.assertEqual(set(items), expected)
            for name, item in items.items():
                role = item["_meta"]["myrmeon/audience"]
                self.assertIn(role, {"parent", "research", "human"})
                self.assertEqual(role, policy.tool_audience(name))
                self.assertEqual(item["inputSchema"], server.SCHEMAS[name])

    def test_special_actions_and_research_writes(self):
        tools = catalog(False)
        for name in ("open_workbench", "propose_contract", "request_stop", "start_paper_service",
                     "shutdown_paper_service", "update_research_objective", *policy.LIVE_READ_TOOLS):
            self.assertEqual(tools[name]["_meta"]["myrmeon/audience"], "parent")
        self.assertEqual(policy.tool_audience("set_storage_retention"), "human")
        for name in ("submit_backtest", "compose_strategy", "generate_contract", "get_task"):
            self.assertEqual(policy.tool_audience(name), "research")
        for name in (*policy.WRITE_TOOLS, "compose_strategy", "register_dataset", "propose_contract"):
            if name in tools:
                self.assertFalse(tools[name].get("annotations", {}).get("readOnlyHint"))
        self.assertEqual(policy.TOOL_CAPABILITIES["propose_contract"], ("live_proposal",))

    def test_stop_scope_only_applies_to_one_strategy(self):
        items = catalog(False)
        self.assertEqual([name for name, item in items.items()
                          if "myrmeon/strategyAudience" in item["_meta"]], ["request_stop"])
        self.assertEqual(items["request_stop"]["_meta"], {
            "myrmeon/audience": "parent", "myrmeon/strategyAudience": "research"})
        self.assertIn("strategy", items["request_stop"]["inputSchema"]["properties"])

    def test_local_read_effect_hints_are_separate(self):
        tools = catalog(False)
        self.assertIn("read_research_report", policy.LOCAL_RESEARCH_READS)
        self.assertEqual(tools["read_research_report"]["_meta"]["myrmeon/result"], "research-report/1")
        self.assertEqual(policy.TOOL_CAPABILITIES["read_research_report"], ("research",))
        self.assertLessEqual(policy.LOCAL_RESEARCH_READS, policy.RESEARCH_TOOLS)
        for name in policy.LOCAL_RESEARCH_READS | {"get_market_data_schema"}:
            self.assertEqual(tools[name]["_meta"]["myrmeon/audience"], "research")
            self.assertTrue(tools[name]["annotations"]["readOnlyHint"])
            self.assertFalse(tools[name]["annotations"]["openWorldHint"])

    def test_a_new_research_member_inherits_and_an_unknown_name_does_not(self):
        name = "analyze_factor_exposure"
        self.assertEqual(policy.tool_audience(name), "human")
        with patch.object(policy, "RESEARCH_TOOLS", policy.RESEARCH_TOOLS | {name}):
            self.assertEqual(policy.tool_audience(name), "research")
        self.assertNotIn(name, policy.PUBLIC_TOOLS)
        self.assertNotIn(name, policy.TOOL_CAPABILITIES)

    def test_sync_group_excludes_async_and_control(self):
        items = catalog(False)
        sync = {name for name, item in items.items() if "myrmeon/execution" in item["_meta"]}
        self.assertEqual(sync, policy.SYNC_RESEARCH_TOOLS)
        self.assertFalse(sync & (policy.LOCAL_RESEARCH_READS | set(policy.WRITE_TOOLS)))
        self.assertFalse(sync & {"run_interval_series", "record_prediction_books", "propose_contract"})
        for name in sync:
            item = items[name]
            self.assertEqual(item["_meta"]["myrmeon/execution"], "research-sync-v1")
            self.assertEqual(item["_meta"]["myrmeon/audience"], "research")
            self.assertFalse(item["annotations"]["readOnlyHint"])
            self.assertFalse(item["annotations"]["destructiveHint"])
            self.assertEqual(item["annotations"]["openWorldHint"], name == "prepare_backtest_data")

    def test_sync_receipt_binds_original_request_and_native_response(self):
        def digest(value):
            raw = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
            return hashlib.sha256(raw.encode("utf-8")).hexdigest()

        for name, payload in (
            ("register_dataset", {"data": {"receipt_sha256": "a" * 64}}),
            ("run_interval_portfolio", {"schema": "interval-portfolio-result/1", "simulation_only": True}),
        ):
            args = {"label": "β", "count": 3}
            original = digest(args)

            def dispatch(tool, request):
                request.clear()
                return server._result(tool, {"ok": True, **payload}, is_error=False)

            with patch.object(server.session_entry, "pinned_installation", return_value=nullcontext()), \
                    patch.object(server, "_dispatch_selected", side_effect=dispatch):
                result = server.dispatch_tool(name, args)
            body = result.structured_content
            self.assertEqual(body, json.loads(result.content[0].text))
            self.assertEqual(body["research_receipt"], {
                "request_sha256": original, "result_sha256": digest(payload),
            })
            self.assertEqual(body["schema"], payload.get("schema", server.TOOL_RESULT_SCHEMA))
            self.assertEqual(body["tool"], name)

    def test_new_sync_member_inherits_discovery_hints_and_receipt(self):
        name = "analyze_factor_exposure"
        request = {"factor": "beta"}
        original = server._result(name, {"ok": True, "beta": 0.5}, is_error=False)
        with patch.object(policy, "RESEARCH_TOOLS", policy.RESEARCH_TOOLS | {name}), \
                patch.object(server, "SYNC_RESEARCH_TOOLS", policy.SYNC_RESEARCH_TOOLS | {name}), \
                patch.dict(server.DESCRIPTIONS, {name: "Analyze factor exposure."}), \
                patch.dict(server.SCHEMAS, {name: {"type": "object"}}), \
                patch.object(server.session_entry, "pinned_installation", return_value=nullcontext()), \
                patch.object(server, "_dispatch_selected", return_value=original):
            definition = server._tool_definition(name)
            self.assertEqual(definition.meta, {"myrmeon/audience": "research",
                                               "myrmeon/execution": "research-sync-v1"})
            self.assertFalse(definition.annotations.open_world_hint)
            doc = server.dispatch_tool(name, request).structured_content
            self.assertEqual(doc["beta"], 0.5)
            self.assertEqual(set(doc["research_receipt"]), {"request_sha256", "result_sha256"})

    def test_errors_and_other_tools_keep_their_original_response(self):
        for name, result in (
            ("freeze_prediction_study", server._tool_error("freeze_prediction_study", "PERMISSION_DENIED")),
            ("submit_backtest", server._result("submit_backtest", {"ok": True}, is_error=False)),
        ):
            with patch.object(server.session_entry, "pinned_installation", return_value=nullcontext()), \
                    patch.object(server, "_dispatch_selected", return_value=result):
                self.assertIs(server.dispatch_tool(name, {}), result)
            self.assertNotIn("research_receipt", result.structured_content)
