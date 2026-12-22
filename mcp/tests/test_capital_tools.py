"""Focused checks for the capital MCP tool and its exact preflight round trip."""
import json
from pathlib import Path
import runpy
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import myrmeon_mcp_server as server
from myrmeon_mcp_schema import SchemaViolation, validate


class CapitalToolTests(unittest.TestCase):
    def test_risk_selection_requires_separate_authority_and_never_targets_the_account(self):
        request = dict(grant_id="pool", grant_generation=3, strategy_id="book", command_id="loss-one",
                       reason="initial limit", expected_revision=0, delegation_revision=9,
                       metric="daily_loss", value="300")
        validate(server.SCHEMAS["risk_select"], request)
        for extra in [{"scope":"account"}, {"action":"RISK_RESUME"}, {"value":"-1"}]:
            with self.assertRaises(SchemaViolation):
                validate(server.SCHEMAS["risk_select"], {**request, **extra})
        token = dict(schema="myrmeon-capital-capability/1", principal=server.PRINCIPAL,
                     timeline="lane", task_id="test", manage=True, use_contracts=True)
        with TemporaryDirectory() as tmp, patch.object(server,"read_json",return_value=token), \
                patch.object(server,"_env_opt_path",return_value=Path("capability.json")),patch.object(server,"_audit"):
            instance = Mock(principal_state=Path(tmp))
            with self.assertRaises(server.BridgeError):
                server._capital_tool(instance,"risk_select",request)
            instance.bridge.control.assert_not_called()
            token["risk_select"]=True
            def control(*args, request_path, **kwargs):
                raw=json.loads(request_path.read_text(encoding="utf8"))
                self.assertEqual((raw["action"],raw["scope"]),("RISK_SELECT","strategy:book"))
                return {"reply":{"status":"DURABLE"}}
            instance.bridge.control.side_effect=control
            server._capital_tool(instance,"risk_select",request)
            instance.grants.authorize.assert_called_once_with(("risk_select",),capital_grant={
                "lane":"lane","task_id":"test","grant_id":"pool","grant_generation":3})

    def test_operator_grant_cli_requires_explicit_timezone(self):
        cli = runpy.run_path(str(Path(__file__).resolve().parents[2] / "release/runtime/Myrmeon.py"))
        capital = cli["capital_command"]
        with TemporaryDirectory() as folder, patch.dict(capital.__globals__, {"native": Mock(return_value={"status": "OK"})}):
            root = Path(folder)
            expiry = "2026-12-27T12:00:00-05:00"
            request = {"command_id": "grant-one", "grant_generation": 1, "principal_limit": "300", "expires_at": expiry}
            document = {"batch_id": "budget", "asset_limits": {"USDT": "500"}, "lanes": [{"lane": str(root), "request": request}]}
            file = root / "review.json"
            file.write_text(json.dumps(document), encoding="utf-8")
            args = SimpleNamespace(capital_action="grant", input=str(file))
            self.assertEqual(capital(args)["status"], "OK")
            native = capital.__globals__["native"]
            self.assertEqual(native.call_args.args, ("myrmeon-control", "capital", "grant"))
            native_request = native.call_args.kwargs["request"]["lanes"][0]
            self.assertEqual(Path(native_request["service_config"]), root.resolve() / "service.json")
            self.assertEqual(native_request["request"]["expires_at_ms"], 1798390800000)
            self.assertEqual(native_request["request"]["grant_id"], "budget")
            request["expires_at"] = "2026-12-27T12:00:00"
            file.write_text(json.dumps(document), encoding="utf-8")
            with self.assertRaises(ValueError):
                capital(args)
            self.assertEqual(native.call_count, 1)

    def test_continuous_preflight_preserves_exact_body(self):
        scope = {"venue": "binance", "product": "SPOT", "instrument": "BTCUSDT"}
        context = {"grant_id": "budget", "grant_generation": 1}
        arguments = {**context, "command_id": "submit-one", "contract_id": "contract-one", "generation": 1,
                     "allocation_id": "alloc-one", "expires_at_ms": 1_800_000_000_000, "kind": "CONTINUOUS",
                     "strategy_request": {"schema": "myrmeon-manifest-validation-request/1",
                       "execution_scope": scope, "manifest": {"strategy_id": "strategy-one", "token": "inline field"},
                       "program": {"rules": []}}}
        validate(server.SCHEMAS["capital_preflight_contract"], arguments)
        with self.assertRaises(SchemaViolation):
            validate(server.SCHEMAS["capital_preflight_contract"],
                     dict(arguments, kind="SINGLE_EXECUTION", execution_id="once"))
        capability = {"schema": "myrmeon-capital-capability/1", "principal": server.PRINCIPAL,
                      "timeline": "lane-one", "task_id": "task-one"}
        with TemporaryDirectory() as folder, patch.object(server, "read_json", return_value=capability), \
                patch.object(server, "_env_opt_path", return_value=Path("capability.json")), \
                patch.object(server, "_audit"):
            instance = Mock(principal_state=Path(folder))
            instance._run_validation.return_value = {"ok": True, "digests": {"values": [
                {"name": "manifest", "sha256": "a" * 64}, {"name": "program", "sha256": "b" * 64}]}}
            frames = []

            def control(config, action, request_path, capability_path):
                self.assertEqual(action, "capital")
                self.assertEqual(config, capability_path)
                frames.append(json.loads(request_path.read_text(encoding="utf-8")))
                return {"reply": {"status": "PREFLIGHTED" if len(frames) == 1 else "DURABLE"}}

            instance.bridge.control.side_effect = control
            reviewed = server._dispatch(instance, "capital_preflight_contract", arguments).structured_content
            exact = reviewed["activation_arguments"]
            validate(server.SCHEMAS["capital_activate_contract"], exact)
            submitted = server._dispatch(instance, "capital_activate_contract", exact).structured_content
            self.assertEqual(submitted["status"], "DURABLE")
            self.assertEqual(frames[0]["command"], frames[1])
            self.assertEqual(instance.grants.authorize.call_count, 2)
            instance.grants.authorize.assert_called_with(("capital_use",), capital_grant={"lane": "lane-one", "task_id": "task-one", **context})

    def test_prepared_and_managed_single_dispatch_retired_even_with_old_grants(self):
        instance = Mock(local_workbench=False)
        self.assertNotIn("submit_single_contract", server.SCHEMAS)
        with patch.object(server, "FACADE", instance):
            for request in (dict(execution_id="one", manifest_digest="0" * 64, program_digest="1" * 64),
                            dict(grant_id="old", contract=dict(kind="SINGLE_EXECUTION"))):
                result = server.dispatch_tool("submit_single_contract", request)
                self.assertTrue(result.is_error)
                self.assertEqual(result.structured_content["error"], "CAPABILITY_RETIRED")
        instance.ensure_recovered.assert_not_called()
        instance.bridge.control.assert_not_called()
