"""Exercise real desktop planning and on-disk account bindings with synthetic native replies."""
from argparse import Namespace
from copy import deepcopy
import json
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT/"release/runtime"), str(ROOT/"mcp")]
import Myrmeon as cli


class AccountEntry(unittest.TestCase):
    def setUp(self):
        home = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.balance = "1000"
        self.gateway_stopped = False
        program = home/"program"
        shutil.copytree(ROOT/"release/templates", program/"config")
        self.enterContext(patch.multiple(cli, PROGRAM=program, native=self.native, binary=lambda name:name,
            ports=lambda n:["127.0.0.1:12401"]*n, initial_collateral=lambda account:self.balance,
            binance_opening=lambda account,perp:{"USDT":self.balance}, launch_reviewed=self.launch,
            polymarket_fee_basis=lambda intent: cli.with_fee_basis(intent, 100),
            binance_fee_basis=lambda account, intent: cli.with_fee_basis(intent, 100)))
        self.enterContext(patch("socket.create_connection", side_effect=AssertionError("offline fixture")))
        self.home = home

    def market(self, venue, suffix):
        root = self.home/(venue+suffix)
        root.mkdir()
        cli.write(root/"pg.json", dict(host="127.0.0.1", port=5432, user="fixture", database="fixture"))
        self.args = Namespace(config_root=root, input=root/"intent.json", start=True, language="en",
            account="fixture", manual_operator=True, personal_desktop=True, window=False, pg_config=None)
        if venue == "binance":
            scope = dict(venue=venue, product="SPOT", instrument="BTCUSDT")
            market = dict(execution=dict(scope, base="BTC", quote="USDT"), max_position_notional="2000")
            order = dict(side="BUY", order_type="LIMIT", time_in_force="GTC", price="1000", quantity="0.01")
        else:
            scope = dict(venue=venue, product="PREDICTION_CLAIM", instrument="PM.YES")
            example = cli.document(ROOT/"examples/manual-live/polymarket-single.synthetic.json")
            market = {k:example["execution"][k] for k in ("market","asset_id","outcome","tick_size")}
            order = dict(side="BUY", order_type="GTC", price="0.5", quantity="20")
        self.account = dict(account_id="fixture", credential_ref="fixture", revision=1, venue=venue, product=scope["product"],
            live_enabled=False, environment="LIVE", state="CONFIGURED", verification="LIVE_ACCOUNT_READ_VERIFIED")
        self.single = dict(market, kind="SINGLE_EXECUTION", execution_id="ticket", order=order,
            fee_upper_bps=100, capital="15", max_order="10", expires_at="2090-01-01T00:00:00Z")
        self.continuous = dict(market, kind="CONTINUOUS", fee_upper_bps=100, max_order="30",
            expires_at="2091-01-01T00:00:00Z", strategy=dict(execution_scope=scope,
            manifest=dict(strategy_id="A", strategy_version="v1", mode_compat=["LIVE"], order_deadline_ns=1000),
            program=dict(rules=[dict(action=dict(kind="PLACE_NATIVE"))])))
        self.operations = []
        self.lane = None

    def native(self, name, *args, request=None, **kwargs):
        if name == "examples/validate_strategy_manifest":
            return dict(ok=True)
        if name == "myrmeon-reader":
            return [dict(mapping="RESOLVED", outcomes=[dict(asset_id="512", name="Yes", instrument="PM.YES")])]
        self.assertEqual(name, "myrmeon-control")
        if args[:2] == ("credentials", "status"):
            return dict(accounts=[self.account])
        if args[0] == "validate-lane":
            return dict(scope="fixture", reader_bindings=[], market_sources=[])
        if args[:2] == ("credentials", "inspect-live"):
            svc = cli.document(Path(request["service_config"]))
            operator = "private-operator"
            self.assertEqual(svc["execution_risk"]["manual_operator"], operator)
            return dict(strategy_grants=[], manual_operator=operator, funding_source="desk-tickets",
                        required_components=["journal","reader","service"], lane_sha256=cli._desk_digest(svc))
        if args[:2] == ("credentials", "authorize-live"):
            self.assertIsNone(self.lane)
            # Native authorize-live compares the transient review to the durable source.
            reviewed = cli.document(Path(request["service_config"]))
            path = Path(reviewed["ready_file"]).with_name("service.json")
            self.assertEqual(reviewed, cli.document(path))
            digest = cli._desk_digest(reviewed)
            self.account.update(live_enabled=True, service_config=str(path), registered_revision=1,
                approved_lane_sha256=digest, registered_lane_sha256=digest,
                registered_risk_domain=reviewed["domain"]["risk_domain"])
            return dict(approved_lane_sha256=digest)
        self.assertEqual(args[:3], ("--config", str(self.lane/"control.json"), "--action"))
        if args[3] == "status":
            return dict(auth_generation=1, economic_restore_complete=True, send_control="AUTHORIZED",
                        stopped=False, gateway_stopped=self.gateway_stopped)
        data = cli.document(Path(args[-1]))
        if args[3] == "capital":
            self.assertEqual(data, dict(action="STATUS"))
            self.operations.append("STATUS")
            return dict(type="CAPITAL_RESULT", status="UNBOUND", desk_binding="a"*64)
        self.assertEqual((args[3], data["operation"]), ("personal-order", "PREVIEW"))
        self.assertEqual(data["terms"]["request_id"], data["request_id"])
        if data["request_id"] == "inherited":
            self.assertNotIn("max_order", data["terms"]["order"])
            self.assertNotIn(cli.PERSONAL_UNBOUNDED, json.dumps(data["terms"]))
        else:
            self.assertEqual(data["terms"]["order"]["max_order"], self.single["max_order"])
        self.operations.append("PREVIEW")
        return dict(status="OK", verdict="READY", allowed=True, request_id=data["request_id"], review_sha256="f"*64)

    def launch(self, lane, result, grant):
        self.assertEqual(Path(self.account["service_config"]), lane/"service.json")
        self.lane = lane
        cli.write(lane/"launch.json", dict(review=result["review_sha256"]))
        return dict(result, status="SERVICE_AUTHORIZED")

    def review(self, intent, confirm=None):
        self.args.input.write_text(json.dumps(intent), encoding="utf-8")
        self.args.confirm = confirm
        return cli.connect_live(self.args)

    def test_account_permission_survives_restart_and_prepares_only_first_market(self):
        sys.path.insert(0,str(ROOT/"desktop/bridge"))
        from operator_live import PersonalOperator
        for venue in ("polymarket","binance"):
            for first in ("single","continuous"):
                self.market(venue, "authorize-"+first)
                def desktop():
                    op = PersonalOperator(self.args.config_root, cli.PROGRAM)
                    self.enterContext(patch.object(op,"cli",return_value=cli))
                    return op
                request = dict(operation="ACCOUNT_TRADING",id="fixture",revision="1",enabled="true")
                self.assertTrue(desktop().manage(request)["trading_authorized"])
                self.assertTrue(desktop().accounts()["accounts"][0]["trading_authorized"])
                self.assertFalse(desktop().manage(dict(request,enabled="false"))["trading_authorized"])
                self.assertFalse(desktop().accounts()["accounts"][0]["trading_authorized"])
                desktop().manage(request)
                self.assertIsNone(self.lane)
                self.assertEqual(self.operations,[])
                self.assertFalse(cli.trading_permission(desktop().root, dict(self.account,revision=2)))
                if first == "single":
                    result = desktop().review(self.single,"fixture")
                    self.assertFalse(result["account_only"])
                    self.assertEqual(self.operations,["PREVIEW"])
                else:
                    with self.assertRaisesRegex(ValueError,"Funding"):
                        desktop().review(self.continuous,"fixture")
                    self.assertEqual(self.operations,["STATUS"])
                self.assertTrue(self.account["live_enabled"])
                lane = self.lane
                desktop().review(dict(self.single, execution_id="another"),"fixture")
                self.assertEqual(lane,self.lane)
                self.assertEqual(self.operations[-1],"PREVIEW")

    def test_private_cash_contract_does_not_accept_opening_or_funding_terms(self):
        for venue in ("binance","polymarket"):
            self.market(venue, "negative")
            for field in ("capital","opening_budget","reinvest_bps"):
                with self.subTest(venue=venue, field=field), self.assertRaisesRegex(ValueError, "Funding"):
                    self.review(dict(self.continuous, **{field:"300"}))
            self.assertFalse(list(self.args.config_root.glob("live/owner-*/*/service.json")))
            self.assertFalse(self.operations)

    def test_both_first_actions_use_one_opening_and_one_registered_writer(self):
        for venue in ("binance", "polymarket"):
            for first in ("single", "continuous"):
                with self.subTest(venue=venue, first=first):
                    self.market(venue, first)
                    intent = getattr(self, first)
                    opening = self.review(intent)
                    other = self.review(self.continuous if first == "single" else self.single)
                    self.assertEqual(opening["lane"], other["lane"])
                    self.assertNotEqual(opening["review_sha256"], other["review_sha256"])
                    with patch.object(self, "balance", "999"), self.assertRaises(ValueError):
                        self.review(intent, opening["review_sha256"])
                    with self.assertRaises(ValueError):
                        self.review(intent, other["review_sha256"])
                    result = self.review(intent, opening["review_sha256"])
                    self.assertEqual(result["status"], "PERSONAL_ACCOUNT_ENABLED")
                    svc = cli.document(self.lane/"service.json")
                    self.assertEqual(svc["account_schema"],"myrmeon-account/2")
                    self.assertEqual(svc["execution_authorizations"], [])
                    self.assertEqual(svc["execution_risk"]["manual_operator"], "private-operator")
                    self.assertNotIn("personal-order-v1", json.dumps(svc))
                    self.assertEqual(svc["allocations"], [dict(strategy="desk-tickets", asset=svc["quote"], amount="1000")])
                    self.assertEqual(svc["limits"]["max_order_notional"], cli.PERSONAL_UNBOUNDED)
                    self.assertNotIn("capital_management", svc)
                    self.assertFalse((self.lane/"worker.json").exists())
                    components = cli.document(self.lane/"supervisor.json")["components"]
                    self.assertEqual(set(components), {"journal","reader","service"})
                    self.assertEqual(components["journal"]["config"], str(self.lane/"journal.json"))
                    self.assertEqual(self.operations, [])
                    with self.assertRaisesRegex(ValueError, "Funding"):
                        self.review(self.continuous)
                    with patch.object(self, "gateway_stopped", True), self.assertRaises(ValueError):
                        self.review(self.single)
                    preview = self.review(dict(self.single, execution_id="second"))
                    self.assertEqual(preview["lane"], str(self.lane))
                    self.assertEqual(preview["execution_id"], "second")
                    self.assertEqual(self.operations, ["STATUS", "PREVIEW"])
                    inherited = {key: value for key, value in self.single.items()
                                 if key not in ("max_order", "capital", "max_position_notional")}
                    inherited.update(inherit_account_limits=True, execution_id="inherited")
                    next_review = self.review(inherited)
                    self.assertIn("Account limits apply", next_review["summary"])
                    self.assertEqual(self.operations, ["STATUS", "PREVIEW", "PREVIEW"])
                    self.assertEqual(cli.document(self.lane/"service.json"), svc)
                    self.assertEqual(list(self.lane.parent.glob("*/service.json")), [self.lane/"service.json"])

    def test_single_execution_rejected_at_every_static_live_entry(self):
        self.market("polymarket","static")
        root = self.args.config_root
        lane = root/"static"
        spec = root/"legacy.json"
        payload = dict(schema="myrmeon-lane/1", mode="LIVE", service={"account_schema":"myrmeon-account/2"})
        cmd = Namespace(lane=lane, spec=spec, single_execution_id="ticket")
        pattern = "SINGLE_EXECUTION requires a registered Manual account"
        cli.write(spec, payload)
        with self.assertRaisesRegex(ValueError,pattern):
            cli.prepare(cmd)
        cmd.single_execution_id = None
        payload["live_grant"] = dict(single_execution=dict(id="ticket"))
        spec.write_text(json.dumps(payload))
        with self.assertRaisesRegex(ValueError,pattern):
            cli.prepare(cmd)
        with self.assertRaisesRegex(ValueError,pattern):
            cli.connect_locked(self.args,root,lane,self.single,self.account,1)
        self.assertFalse(lane.exists())
        lane.mkdir()
        cli.write(lane/"control.json",dict(mode="LIVE"))
        cli.write(lane/"service.json",dict(mode="LIVE"))
        with self.assertRaisesRegex(ValueError,pattern):
            cli.additional_contract(self.args,lane,self.single,self.account,1)
        with self.assertRaisesRegex(ValueError,pattern):
            cli.personal_book(lane,{},self.single,{},1,"unused")
        command = dict(kind="SINGLE_EXECUTION",execution_id="ticket",generation=1,
                       grant_id="g",grant_generation=1,allocation_id="a",command_id="command",
                       contract_id="c",expires_at_ms=1,strategy_request=self.continuous["strategy"])
        for action,request in (("submit-single-contract",dict(contract=command)),("preflight",command)):
            with self.subTest(action=action), self.assertRaisesRegex(ValueError,pattern):
                self.args.input.write_text(json.dumps(request))
                cli.capital_command(Namespace(lane=lane,capital_action=action,capability=None,
                                              input=self.args.input,principal="private-operator"))
        self.assertFalse((lane/"worker.json").exists())
        self.assertEqual(self.operations, [])

    def test_invalid_identity_cannot_provision_or_rebind(self):
        for venue in ("binance", "polymarket"):
            with self.subTest(venue=venue):
                self.market(venue, "invalid")
                forged = deepcopy(self.continuous)
                forged["strategy"]["manifest"]["strategy_id"] = "desk-tickets"
                crossed = deepcopy(self.continuous)
                crossed["strategy"]["execution_scope"]["instrument"] = "FOREIGN"
                for invalid in (forged, crossed):
                    with self.assertRaises(ValueError):
                        self.review(invalid)
                self.assertFalse(list(self.args.config_root.glob("live/owner-*/*/service.json")))
                opening = self.review(self.single)
                self.review(self.single, opening["review_sha256"])
                for invalid in (forged, crossed):
                    with self.assertRaises(ValueError):
                        self.review(invalid)
                for update in (dict(live_enabled=False), dict(service_config=None), dict(revision=2), dict(service_config="stale"),
                               dict(approved_lane_sha256="0"*64), dict(registered_lane_sha256="1"*64),
                               dict(registered_risk_domain="another"), dict(registered_lane_sha256=None)):
                    with self.subTest(changed=update), patch.dict(self.account, update):
                        for intent in (self.single, self.continuous):
                            with self.assertRaises(ValueError):
                                self.review(intent)
                # A matching catalogue cannot legitimize an edited service at the old path.
                path = self.lane/"service.json"
                changed = cli.document(path)
                for operator in ("personal-order-v1", None):
                    old = deepcopy(changed)
                    old["execution_risk"]["manual_operator"] = operator
                    if operator is None:
                        old["execution_authorizations"] = [dict(strategy_id="old")]
                    path.write_text(json.dumps(old), encoding="utf-8")
                    digest = cli._desk_digest(old)
                    with patch.dict(self.account, registered_lane_sha256=digest, approved_lane_sha256=digest):
                        for intent in (self.single, self.continuous):
                            with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
                                self.review(intent)
                changed["limits"]["max_open_orders"] = 2
                path.write_text(json.dumps(changed), encoding="utf-8")
                for intent in (self.single, self.continuous):
                    with self.assertRaises(ValueError):
                        self.review(intent)
                self.assertEqual(self.operations, [])


if __name__ == "__main__":
    unittest.main()
