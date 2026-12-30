"""Isolated local capability discovery. No operator files, trading services or network."""
import asyncio
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

import myrmeon_mcp_server as server
from myrmeon_mcp_policy import CAPABILITY_GRANT_ID, CAPABILITY_SOURCE, GRANT_SCHEMA, GrantStore

TOOL = "local_market_capabilities"
PIN = "a" * 64
PAPER_PIN = "b" * 64

# This stand-in belongs only to the disposable program root. Validate the
# actual loader and transport arguments without requiring native test artifacts.
SDK = '''
from pathlib import Path

class MarketError(ValueError):
    def __init__(self, code):
        super().__init__("private diagnostic")
        self.code = code

def local_market_capabilities(*, program_root, data_root, paper, expected_sha256=None):
    assert program_root == Path(__file__).resolve().parents[2]
    assert data_root == program_root.parent / "data"
    pin = ("b" if paper else "a") * 64
    if expected_sha256 is not None and expected_sha256 != pin:
        raise MarketError("LOCAL_MARKETS_STALE")
    operations = {}
    for name in ("OBSERVE", "BACKTEST", "PAPER", "LIVE"):
        supported = name != "LIVE"
        allowed = supported and (name != "PAPER" or paper)
        operations[name] = dict(supported=supported, configured=supported, authorized=allowed,
                                ready=allowed, reason="READY" if allowed else "DISABLED")
    market = dict(id="spot", venue="fixture", listing="spot-1", native=None, base="BTC", quote="USD",
                  model="spot", revision="1", as_of_ns="1700000000000000000", status="OPEN",
                  terms_sha256="c" * 64, operations=operations)
    return dict(schema="local-market-capabilities/1", scope="PAPER" if paper else "RESEARCH",
                capabilities_sha256=pin, catalog_sha256="d" * 64, markets=[market])
'''


class LocalMarketsTests(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory(prefix="mcp-markets-"))).resolve()
        self.grants = self.root / "grants.json"
        self.program = self.root / "program"
        self.sdk = self.program / "tools/research/myrmeon_markets.py"
        self.sdk.parent.mkdir(parents=True)
        self.sdk.write_text(SDK, encoding="utf-8")
        self.api = object.__new__(server.ManagementFacade)
        self.api.local_workbench = False
        self.api.grants = GrantStore(self.grants, "fixture")
        self.enterContext(patch.multiple(server, ROOT=self.program, DATA_ROOT=self.root / "data",
                                         FACADE=self.api, AUDIT_LOG=self.root / "audit.log"))
        self.enterContext(patch.object(self.api, "ensure_recovered", side_effect=AssertionError))
        self.enterContext(patch.object(self.api, "_paper_lane", side_effect=AssertionError))

    def write(self, *scopes, expires=2**63-1, revoked=False, defaults=False):
        # An empty valid store has documented initial capabilities. An explicit
        # managed row with no scopes switches them all off.
        row = dict(grant_id=CAPABILITY_GRANT_ID, source=CAPABILITY_SOURCE,
                   scopes=scopes, expires_at_ns=expires, revoked=revoked)
        self.grants.write_text(json.dumps(dict(schema=GRANT_SCHEMA, principal="fixture",
                                               grants=[] if defaults else [row])), encoding="utf-8")

    def invoke(self, **args):
        params = server.CallToolRequestParams(name=TOOL, arguments=args)
        return asyncio.run(server.on_call_tool(None, params))

    def refused(self, code, **args):
        result = self.invoke(**args)
        self.assertTrue(result.is_error)
        self.assertEqual(result.structured_content["error"], code)
        self.assertNotIn("data", result.structured_content)
        self.assertNotIn(str(self.root.name), str(result))
        self.assertNotIn("private diagnostic", str(result))

    def test_public_research_only_and_closed_arguments(self):
        listing = asyncio.run(server.on_list_tools(None, None))
        item, = [tool for tool in listing.tools if tool.name == TOOL]
        self.assertTrue(item.annotations.read_only_hint)
        self.assertFalse(item.annotations.open_world_hint)
        self.assertEqual(server.TOOL_CAPABILITIES[TOOL], ("research",))
        self.assertEqual(server.TOOL_SCOPES[TOOL], ("research",))
        self.assertNotIn(TOOL, server.WRITE_TOOLS | server.WORKBENCH_TOOLS)
        self.write("research")
        with patch.object(server, "_market_sdk", side_effect=AssertionError):
            for args in ({"paper": True}, {"program_root": "other"}, {"data_root": "other"},
                         {"expected_sha256": None}, {"expected_sha256": "A"*64}, {"expected_sha256": PIN + "0"}):
                self.refused("INVALID_ARGUMENTS", **args)

    def test_missing_expired_revoked_and_switched_off_never_load_sdk(self):
        with patch.object(server, "_market_sdk", side_effect=AssertionError):
            self.refused("GRANTS_STORE_MISSING")
            for scopes in ((), ("paper",), ("live_proposal",)):
                self.write(*scopes)
                self.refused("PERMISSION_DENIED")
            self.write("research", expires=1)
            self.refused("PERMISSION_DENIED")
            self.write("research", revoked=True)
            self.refused("PERMISSION_DENIED")

    def test_current_access_controls_scope_and_digest(self):
        self.write("research", "live_proposal")
        with patch.dict("sys.modules", myrmeon_markets=object()):
            result = self.invoke(expected_sha256=PIN)
        self.assertFalse(result.is_error)
        payload = result.structured_content
        self.assertEqual(payload["schema"], server.TOOL_RESULT_SCHEMA)
        self.assertEqual(payload["data"]["scope"], "RESEARCH")
        ops = payload["data"]["markets"][0]["operations"]
        self.assertFalse(ops["PAPER"]["authorized"] or ops["LIVE"]["authorized"])
        self.assertTrue(ops["BACKTEST"]["ready"])
        self.assertEqual(json.loads(result.content[0].text), payload)
        self.write("research", "paper")
        self.refused("LOCAL_MARKETS_STALE", expected_sha256=PIN)
        data = self.invoke(expected_sha256=PAPER_PIN).structured_content["data"]
        self.assertEqual(data["scope"], "PAPER")
        self.assertTrue(data["markets"][0]["operations"]["PAPER"]["authorized"])
        self.write(defaults=True)
        self.assertEqual(self.invoke().structured_content["data"], data)

    def test_change_during_read_withholds_previous_scope(self):
        sdk = server._market_sdk()
        read = sdk.local_market_capabilities
        for scopes, code in (((), "PERMISSION_DENIED"), (("research",), "LOCAL_MARKETS_STALE")):
            self.write("research", "paper")
            def revoke(**kwargs):
                value = read(**kwargs)
                self.write(*scopes)
                return value
            with patch.object(sdk, "local_market_capabilities", side_effect=revoke), \
                    patch.object(server, "_market_sdk", return_value=sdk):
                self.refused(code)

    def test_real_sdk_without_a_configured_catalog(self):
        self.write("research")
        with patch.object(server, "ROOT", Path(server.__file__).resolve().parents[1]), \
                patch.object(server.subprocess, "run", side_effect=AssertionError):
            self.refused("LOCAL_MARKETS_NOT_CONFIGURED")

    def test_only_fixed_sdk_errors_are_disclosed(self):
        self.write("research")
        sdk = server._market_sdk()
        for code in ("LOCAL_MARKETS_NOT_CONFIGURED", "LOCAL_MARKETS_INVALID",
                     "LOCAL_MARKETS_UNAVAILABLE", "LOCAL_MARKETS_STALE", "private diagnostic"):
            with patch.object(server, "_market_sdk", return_value=sdk), \
                    patch.object(sdk, "local_market_capabilities", side_effect=sdk.MarketError(code)):
                self.refused(code if code.startswith("LOCAL_MARKETS_") else "LOCAL_MARKETS_UNAVAILABLE")
        with patch.object(server, "_market_sdk", return_value=sdk), \
                patch.object(sdk, "local_market_capabilities", return_value=dict(scope="PAPER")):
            self.refused("LOCAL_MARKETS_INVALID")
        self.sdk.unlink()
        self.refused("LOCAL_MARKETS_UNAVAILABLE")
