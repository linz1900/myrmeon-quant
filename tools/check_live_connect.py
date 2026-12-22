"""Isolated first-owner regression. Real native validators, no account or exchange I/O."""
import argparse
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

root = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("operator_cli", root / "release/runtime/Myrmeon.py")
cli = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cli)
operator_spec = importlib.util.spec_from_file_location("manual_operator", root / "desktop/bridge/operator_live.py")
operator_module = importlib.util.module_from_spec(operator_spec)
operator_spec.loader.exec_module(operator_module)
installed = Path(sys.argv.pop(1)).resolve()
cli.PROGRAM = installed
sys.path.insert(0, str(root / "mcp"))
# Load the candidate before any isolated CLI call prepends its fixture path.
import myrmeon_mcp_product as product
import myrmeon_mcp_server as server
import myrmeon_proposals
sys.path.insert(0, str(root / "tests"))
from live_strategy_fixture import prediction_strategy
real = cli.native
launch = cli.launch_reviewed
if len(sys.argv) > 1 and not sys.argv[1].startswith("-"):
    control = Path(sys.argv.pop(1)).resolve()
    default_bin = cli.binary
    def test_binary(name):
        if name == "myrmeon-control":
            return control
        candidate = control.parent / (name + control.suffix)
        return candidate if candidate.is_file() else default_bin(name)
    cli.binary = test_binary


class Connect(unittest.TestCase):
    def test_agent_live_order_changes_are_proposals_even_with_old_grants(self):
        from myrmeon_mcp_rustbridge import RustBridge, BridgeError
        bridge = RustBridge(self.root,*([self.root]*5))
        config = self.root / "synthetic-control.json"
        config.write_text(json.dumps(dict(mode="LIVE",principal="delegated")), encoding="utf8")
        for command in ("stop","recover","activate-strategy","arm-single-execution"):
            with self.assertRaisesRegex(BridgeError,"LIVE_PROPOSAL_REQUIRED"):
                bridge.control(config,command)
        cap = dict(mode="LIVE",principal=server.PRINCIPAL,timeline="demo",task_id="demo",
                   schema="myrmeon-capital-capability/1")
        instance = Mock(local_workbench=False)
        args = dict.fromkeys(product.CAPITAL_GRANT,"demo")
        with patch.object(server,"facade",return_value=instance):
            retired = server.dispatch_tool("submit_single_contract", args).structured_content
            self.assertFalse(retired["ok"])
            self.assertIn(retired["error"], {"CAPABILITY_RETIRED","TOOL_NOT_AVAILABLE"})
            instance.ensure_recovered.assert_not_called()
        with patch.object(server,"_env_opt_path",return_value=config), patch.object(server,"read_json",return_value=cap):
            with self.assertRaisesRegex(BridgeError,"LIVE_PROPOSAL_REQUIRED"):
                server._capital_tool(instance,"capital_activate_contract",args)
        instance.bridge.control.assert_not_called()

    def test_agent_draft_to_personal_desktop(self):
        import os
        from myrmeon_proposals import desktop, push
        from myrmeon_mcp_rustbridge import RustBridge, BridgeError
        from myrmeon_mcp_schema import validate
        i = self.intent
        data = self.root / "shared"
        data.mkdir()
        doc = dict(schema="myrmeon-manual-contract/1", account="mock",
            execution={**{k:i[k] for k in ("market","asset_id","outcome","tick_size")},
                       "venue":"polymarket","product":"PREDICTION_CLAIM"},
            limits={k:i[k] for k in ("capital","max_order","fee_upper_bps")},
            validity=dict(expires_at=i["expires_at"]), single_execution=dict(id=i["execution_id"],order=i["order"]))
        validate(server.SCHEMAS["propose_contract"], {"contract":doc})
        sender = Mock()
        with patch.object(server,"DATA_ROOT",data), patch.object(server,"PRINCIPAL","synthetic"):
            receipt = server._dispatch(sender, "propose_contract", {"contract":doc}).structured_content
        sender._authorize.assert_called_once_with("propose_contract")
        self.assertFalse(receipt["execution_authorized"])
        key = receipt["proposal_id"]
        self.assertEqual(push(data,"synthetic",doc)["proposal_id"],key)
        self.assertEqual(len(desktop(data,"list")),1)
        self.assertFalse(self.calls)
        with self.assertRaises(ValueError):
            push(data,"synthetic",dict(doc,command="STOP"))
        with self.assertRaises(ValueError):
            push(data,"synthetic",dict(doc,limits={**doc["limits"], "api_key":"forbidden"}))
        draft = desktop(data,"read",key)
        self.assertEqual(draft["contract"],doc)
        with patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(self.root)), patch.object(
                operator_module.PersonalOperator,"cli",return_value=cli):
            os.environ.pop("MYRMEON_OPERATOR_ROOT",None)
            def call(action,**params):
                return operator_module.handle(installed,action,params)
            preview = call("review",intent=draft["contract"],account=None)
            self.proc.assert_not_called()
            self.assertNotIn("approval", self.calls)
            # Remove the draft and disconnect the agent before personal approval.
            desktop(data,"archive",key)
            self.assertEqual(desktop(data,"list"),[])
            self.assertEqual(call("confirm",id=preview["id"],review_sha256=preview["review_sha256"])["status"],"SIMULATED")
            self.assertEqual(call("submitted")[0]["id"],preview["id"])
            with self.assertRaisesRegex(ValueError,"Already"):
                call("confirm",id=preview["id"],review_sha256=preview["review_sha256"])
            self.proc.assert_called_once()
        config, = (self.root / "personal/live").glob("owner-*/*/control.json")
        bridge = RustBridge(self.root,*([self.root]*5))
        for command in ("stop","recover","capital","operator-contract","activate-strategy","arm-single-execution"):
            with self.assertRaisesRegex(BridgeError,"PERSONAL_CONTRACT"):
                bridge.control(config,command)
        self.assertEqual(push(data,"synthetic",doc)["proposal_id"],key)
        self.assertEqual(desktop(data,"list"),[])
        self.assertFalse((data/"live").exists())

    def test_change_proposal_requires_exact_references_without_control(self):
        from myrmeon_proposals import push, desktop
        for operation in ("CANCEL","REDUCE_ONLY","CLOSE_AND_STOP","EMERGENCY_STOP"):
            draft = dict(schema="myrmeon-operation-proposal/1", id="e"*32, revision="a"*64, operation=operation)
            if operation == "CANCEL":
                with self.assertRaises(ValueError):
                    push(self.root,"writer",draft)
                draft.update(order="b"*64,order_revision="c"*64)
            key = push(self.root,"writer",draft)["proposal_id"]
            self.assertEqual(desktop(self.root,"read",key)["contract"],draft)
            for change in (dict(revision=""),dict(confirmed=True),dict(operation="MODIFY_GRANT")):
                with self.assertRaises(ValueError):
                    push(self.root,"writer",{**draft,**change})
        self.assertFalse(self.calls)
        self.proc.assert_not_called()

    def test_personal_profile_never_replaces_sealed_profile(self):
        op = operator_module.PersonalOperator(self.root,installed)
        cli.write(self.root/"operator-profile.json",{})
        with self.assertRaisesRegex(ValueError,"original operator"):
            op.check()
        self.assertFalse(op.root.exists())

    def test_inbox_rejects_modified_content(self):
        from myrmeon_proposals import desktop
        box = self.root/"contract-inbox"
        box.mkdir()
        key = "1"*64
        (box/(key+".json")).write_text('{"principal":"x","contract":{}}')
        with self.assertRaises(ValueError):
            desktop(self.root,"read",key)
        with self.assertRaises(ValueError):
            desktop(self.root,"archive","../pg")
        self.assertTrue(self.args.pg_config.exists())

    def test_strategy_picker_stages_exact_file_without_execution_or_replacement(self):
        from hashlib import sha256
        operator = operator_module.Operator(self.root,self.root / "program")
        with patch.object(operator, "check", return_value={}):
            for lang, name, data in [("PYTHON","source.py",b"raise AssertionError()"),
                                     ("RUST_PROCESS","source.exe",b"MZfixture")]:
                path=self.root/name
                path.write_bytes(data)
                digest=sha256(data).hexdigest()
                for _ in range(2):
                    imported=operator.stage_strategy(path,lang,digest)
                    self.assertEqual(imported["digest"],digest)
                    self.assertEqual(imported["filename"],name)
                path.write_bytes(b"different")
                with self.assertRaises(ValueError):
                    operator.stage_strategy(path,lang,digest)
                self.assertEqual((self.root/"strategies"/(digest+path.suffix)).read_bytes(),data)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        # The isolated operator uses the same direct order as the desktop.
        # Static Worker grants are exercised with independent, continuous strategies.
        self.args = argparse.Namespace(config_root=self.root, input=self.root / "intent.json", manual_operator=True,
                       start=True, window=False, confirm=None, language="zh", pg_config=self.root / "pg.json", account=None)
        cli.write(self.root / "pg.json", dict(host="127.0.0.1", port=1, database="mock", user="mock"))
        self.intent = dict(kind="SINGLE_EXECUTION", execution_id="sample", capital="15", max_order="10",
            order=dict(side="BUY", order_type="FAK", total_pusd="5", price="0.5"),
            expires_at="2031-01-01T01:00:00+08:00", tick_size="0.01", fee_upper_bps=1000,
            market=dict(version="v2", id="101", conditionId="0x"+format(512,"064x"),
                        positionIds=["512","513"], negRisk=False, outcomes='["Yes","No"]'),
            asset_id="512", outcome="Yes")
        cli.write(self.args.input, self.intent)
        self.account = dict(account_id="mock", revision=3, environment="LIVE", state="CONFIGURED",
                            venue="polymarket", product="PREDICTION_CLAIM", verification="LIVE_ACCOUNT_READ_VERIFIED",
                            live_enabled=False)
        self.calls = []
        self.lane = self.root / "live/owner-mock"
        for target, new in (("native", self.isolated), ("local_live_confirm", lambda *_: False)):
            p = patch.object(cli, target, new)
            p.start()
            self.addCleanup(p.stop)
        self.launch = patch.object(cli, "launch_reviewed", return_value=dict(status="SIMULATED"))
        self.proc = self.launch.start()
        self.addCleanup(self.launch.stop)

    def isolated(self, exe, *cmd, request=None, **kw):
        self.calls.append(cmd[0] if cmd else exe)
        if cmd == ("credentials", "status"):
            return dict(accounts=[self.account])
        if cmd == ("credentials", "read", "mock"):
            return dict(account_id="mock", credential_revision=3, binding_comparison="MATCH",
                        local_live_sending_approval=False, readings=dict(
                            private_authentication=dict(status="OBSERVED"),
                            balances=dict(status="OBSERVED",data=dict(decimals=6,collateral_base_units="20000000")),
                            open_orders=dict(status="OBSERVED", data=[],coverage="COMPLETE_OPEN_ORDERS")))
        if cmd == ("credentials", "authorize-live"):
            self.assertTrue(request["initial_or_same"])
            self.calls.append("approval")
            return dict(approved_lane_sha256=real(exe, "credentials", "inspect-live",
                         request=dict(service_config=request["service_config"]))["lane_sha256"])
        self.assertTrue((exe, cmd[:1]) in {("myrmeon-control", ("validate-lane",)), ("myrmeon-control", ("inspect-live-worker",)),
            ("myrmeon-replay", ("--research",)), ("myrmeon-reader", ("--polymarket-claims",)),
            ("examples/validate_strategy_manifest", ())} or (exe=="myrmeon-control" and cmd==("credentials","inspect-live")), cmd)
        return real(exe, *cmd, request=request, **kw)

    def test_manual_share_terms_and_fee_floor(self):
        for side,tif in (("BUY","GTC"),("SELL","GTC"),("SELL","FAK"),("SELL","FOK")):
            intent=dict(self.intent,order=dict(side=side,order_type=tif,quantity="5",price="0.5"))
            expiry=cli.authorization_expiry_ns(intent["expires_at"])
            spec,worker=cli.connection_plan(intent,self.account,expiry,reuse=True)
            self.assertIsNone(worker)
            action=cli.personal_terms(intent,spec["service"]["domain"],expiry,1)["order"]
            self.assertEqual((action["side"], action["order_type"], action["quantity_kind"]), (side,tif,"SHARES"))
            self.assertNotIn("total_pusd",action)
        self.assertNotIn("--research",self.calls)
        small=dict(self.intent,max_order="0.2",order=dict(side="BUY",order_type="GTC",quantity="2",price="0.05"))
        for reuse in (False,True):
            spec,_=cli.connection_plan(small,self.account,cli.authorization_expiry_ns(small["expires_at"]),reuse=reuse)
            self.assertEqual(spec["service"]["limits"]["min_order_notional"],"0")
        self.intent["ticket_settings"]={"min_order_notional":"1"}
        self.intent["fee_upper_bps"]=100
        self.intent["order"]["total_pusd"]="1"
        with self.assertRaisesRegex(ValueError,"Funded principal"):
            cli.connection_plan(self.intent,self.account,cli.authorization_expiry_ns(self.intent["expires_at"]))

    def test_fee_ceiling_is_carried_into_service(self):
        for fee in (100, 1000):
            self.intent["fee_upper_bps"] = fee
            spec, _ = cli.connection_plan(self.intent, self.account, cli.authorization_expiry_ns(self.intent["expires_at"]))
            self.assertEqual(spec["service"]["fee_bps"], fee)
            self.assertEqual(spec["service"]["venue"]["claims"][0]["fee_upper_bps"], fee)

    def continuous(self):
        draft = {k:v for k,v in self.intent.items() if k not in ("execution_id","order")}
        draft["opening_budget"] = draft.pop("capital")
        return dict(draft, kind="CONTINUOUS", strategy=prediction_strategy(cli,self.intent["market"]))

    def operator(self):
        obj = operator_module.Operator(self.root, installed)
        # Deliberately mocked only for the synthetic native-validator flow.
        # Identity and ACL policy cases below are exercised independently.
        obj.check = Mock(return_value={})
        obj.cli = lambda: cli
        return obj

    def test_personal_account_and_ticket_are_separate(self):
        intent=dict(self.intent,capital="20",max_order="6")
        def opening():
            spec,_ = cli.connection_plan(intent,self.account,cli.authorization_expiry_ns(intent["expires_at"]))
            svc = spec["service"]
            cli.personal_wallet(svc,intent=intent)
            return svc["limits"]
        self.assertEqual(opening()["max_order_notional"],cli.PERSONAL_UNBOUNDED)
        self.assertEqual(intent["max_order"],"6")
        intent["ticket_settings"]={"max_in_flight_notional":"8"}
        self.assertEqual(opening()["max_in_flight_notional"],"8")
        self.assertEqual(opening()["max_order_notional"],cli.PERSONAL_UNBOUNDED)

    def test_extra_outcomes_have_independent_readers(self):
        market=self.intent["market"]
        choices=cli.native("myrmeon-reader","--polymarket-claims",request=[market])[0]["outcomes"]
        other,=[r for r in choices if r["asset_id"]!=self.intent["asset_id"]]
        later=dict(market,id="404",conditionId="0x"+format(768,"064x"),positionIds=["768","769"])
        self.intent = self.continuous()
        self.intent["additional_markets"]=[
            dict(market=m,asset_id=a,outcome=other["name"],tick_size=self.intent["tick_size"])
            for m,a in [(market,other["asset_id"]),(later,"769")]]
        self.intent["additional_markets"][-1]["fee_upper_bps"]=500
        self.operator().review(self.intent,"mock")
        path,=self.lane.glob("*/service.json")
        svc=cli.document(path)
        self.assertEqual(len(cli.desk_routes(svc)),3)
        self.assertEqual([c["fee_upper_bps"] for c in svc["venue"]["claims"]],[1000,1000,500])
        self.assertEqual(len(list(path.parent.glob("reader_route*.json"))),2)
        self.proc.assert_not_called()

    def test_manual_paste_review_and_single_confirmation(self):
        op = self.operator()
        original = json.loads(json.dumps(self.intent))
        reply = op.review(self.intent, "mock")
        self.proc.assert_not_called()
        self.assertNotIn("approval", self.calls)
        self.intent["order"]["price"] = "0.4"  # Editing the pasted text cannot alter its frozen copy.
        with self.assertRaisesRegex(ValueError, "changed"):
            op.confirm(reply["id"], "0"*64)
        result = op.confirm(reply["id"], reply["review_sha256"])
        self.assertEqual(result["status"], "SIMULATED")
        self.assertEqual(json.loads((self.root/"manual-contracts"/(reply["id"]+".json")).read_text()), original)
        with self.assertRaisesRegex(ValueError, "Already"):
            op.confirm(reply["id"], reply["review_sha256"])
        self.proc.assert_called_once()
        self.assertEqual(self.calls.count("approval"), 1)

    def test_registered_tickets_cannot_start_a_worker_or_resubmit_after_response_loss(self):
        op = self.operator()
        first = op.review(self.intent, "mock")
        self.assertTrue(first["account_only"])
        op.confirm(first["id"], first["review_sha256"])
        path, = self.lane.glob("*/service.json")
        svc = cli.document(path)
        self.assertFalse(svc["execution_authorizations"])
        self.assertFalse((path.parent/"worker.json").exists())
        digest = cli._desk_digest(svc)
        self.account.update(live_enabled=True, service_config=str(path), registered_revision=3,
                            registered_risk_domain=svc["domain"]["risk_domain"],
                            registered_lane_sha256=digest, approved_lane_sha256=digest)
        submissions = []
        def control(exe,*cmd,**kw):
            if cmd[:1] != ("--config",):
                return self.isolated(exe,*cmd,**kw)
            self.assertEqual(cmd[1:3],(str(path.parent/"control.json"),"--action"))
            if cmd[3] == "status":
                return dict(auth_generation=2, economic_restore_complete=True, send_control="AUTHORIZED")
            self.assertEqual(cmd[3], "personal-order")
            row = cli.document(Path(cmd[-1]))
            self.assertEqual(row["terms"]["request_id"],row["request_id"])
            self.assertEqual(row["terms"]["authorization_generation"],2)
            if row["operation"] == "PREVIEW":
                return dict(status="OK",request_id=row["request_id"],allowed=True,verdict="READY",review_sha256="b"*64)
            self.assertEqual(row["operation"],"SUBMIT")
            self.assertEqual(row["review_sha256"],"b"*64)
            submissions.append(row["request_id"])
            if row["request_id"] == "lost":
                raise OSError("lost response")
            return dict(status="OK",request_id=row["request_id"],state="WORKING")

        with patch.object(cli,"native",control):
            for key in ("second","lost"):
                order=op.review(dict(self.intent,execution_id=key),"mock")
                with self.assertRaisesRegex(ValueError,"changed"):
                    op.confirm(order["id"],first["review_sha256"])
                if key=="lost":
                    with self.assertRaisesRegex(OSError,"lost response"):
                        op.confirm(order["id"],order["review_sha256"])
                else:
                    result=op.confirm(order["id"],order["review_sha256"])
                    self.assertEqual(result["status"],"PERSONAL_ORDER_RECEIVED")
                with self.assertRaisesRegex(ValueError,"Already"):
                    op.confirm(order["id"],order["review_sha256"])
        self.assertEqual(submissions,["second","lost"])
        self.assertNotIn("--research", self.calls)
        self.assertNotIn("inspect-live-worker", self.calls)
        self.assertFalse((path.parent/"worker.json").exists())
        self.proc.assert_called_once()
        self.assertEqual(self.calls.count("approval"),1)
        self.assertEqual(list(self.lane.glob("*/service.json")), [path])

    def test_operator_management_is_bound_to_one_confirmed_contract(self):
        op = self.operator()
        preview = op.review(self.continuous(), "mock")
        self.assertEqual(op.submitted(), [])
        with self.assertRaises(OSError):
            op.manage(dict(id=preview["id"], operation="STATUS"))
        op.confirm(preview["id"],preview["review_sha256"])
        record, = op.submitted()
        self.assertEqual(record["id"],preview["id"])
        observed = []
        def control(exe,*args,**kwargs):
            self.assertEqual(exe,"myrmeon-control")
            if args[0]=="history-live":
                self.assertEqual(args[2:],("orders","0","25"))
                return dict(mode="LIVE",section="orders",lane_id=Path(args[1]).name,
                            strategy_id=record["strategy"],account="mock",source="journal",data=[])
            self.assertEqual(args[args.index("--action")+1],"operator-contract")
            request = cli.document(Path(args[args.index("--request")+1]))
            config = cli.document(Path(args[args.index("--config")+1]))
            self.assertEqual(config["principal"], "private-operator")
            self.assertTrue(request["contract"].startswith("operator-"))
            observed.append(request)
            return dict(status="OK",contract=request["contract"],strategy=record["strategy"])
        with patch.object(cli, "native", control):
            base = dict(id=preview["id"])
            history=dict(base,operation="HISTORY",section="orders",offset="0")
            self.assertEqual(op.manage(history)["data"],[])
            for override in [dict(offset="-1"),dict(section="secrets"),dict(lane="other")]:
                with self.assertRaises(ValueError):
                    op.manage({**history,**override})
            self.assertFalse(observed)
            for action in ["STATUS","REDUCE_ONLY","CANCEL","CLOSE_AND_STOP","EMERGENCY_STOP"]:
                fields={} if action in ("STATUS","EMERGENCY_STOP") else dict(revision="a"*64)
                if action=="CANCEL":
                    fields.update(order="b"*64,order_revision="c"*64)
                reply = op.manage(dict(base, operation=action, **fields))
                self.assertEqual(reply["account"],"mock")
                self.assertEqual(observed[-1]["operation"],action)
            op.manage(dict(base, operation="CLOSE_AND_STOP", revision="a"*64, group_guard="durable_reduction"))
            self.assertEqual(observed[-1]["group_guard"], "durable_reduction")
            for fields in [dict(operation="PLACE"),dict(operation="CANCEL",revision="a"*64),
                           dict(operation="STATUS",group_guard="durable_reduction"),
                           dict(operation="REDUCE_ONLY",revision="a"*64,group_guard="durable_reduction"),
                           dict(operation="CLOSE_AND_STOP",revision="a"*64,group_guard="unknown"),
                           dict(operation="STATUS",contract="other"),dict(operation="REDUCE_ONLY",revision="x")]:
                with self.assertRaises(ValueError):
                    op.manage(dict(base,**fields))
            self.assertEqual(len(observed),6)
            self.assertEqual(len({r["contract"] for r in observed}),1)
            lane = self.root / cli.document(self.root/"manual-contracts"/(record["id"]+".review.json"))["lane"]
            with (lane/"worker.json").open("a") as f:
                f.write(" ")
            with self.assertRaisesRegex(ValueError, "changed"):
                op.manage(dict(base,operation="STATUS"))
        self.assertEqual(self.calls.count("approval"),1)

    def test_operator_exit_policy_and_rust_operand_use_native_validators(self):
        base = prediction_strategy(cli, self.intent["market"])
        scope = base["execution_scope"]
        book = base["manifest"]["source_bindings"][0]
        registry = real("myrmeon-replay", "--research", request={"action":"rust_functions"})
        entry = next(item for item in registry["functions"] if item["name"]=="relative_change")
        operand = dict(kind="RUST_CALL", name=entry["name"], version=entry["version"],
                       source_sha256=entry["source_sha256"], inputs=[dict(kind="BEST_BID"),dict(kind="CONST",value="1")])
        sell = dict(kind="PLACE_NATIVE",side="SELL",price=dict(kind="BEST_BID"),quantity=dict(kind="BASE_FREE"),
                    native_order=dict(order_type="FAK"))
        rules=[dict(id="change",when=cli.compare(operand,"GT","0"),action=dict(kind="NO_ORDER")),
               dict(id="exit",when=cli.compare(dict(kind="ECONOMIC",field="EXIT_REQUESTED"),"EQ","1"),action=sell)]
        payload = cli.compose("exit",scope,book,rules)
        result = real("myrmeon-replay", "--research", request=dict(payload,action="compose"))
        self.assertTrue(result["ok"],result["validation"])
        self.intent.pop("order")
        self.intent.pop("execution_id")
        self.intent["opening_budget"] = self.intent.pop("capital")
        self.intent.update(kind="CONTINUOUS",strategy=result["request"])
        policy=dict(max_attempts=3,interval_ms=100,timeout_ms=10000)
        for invalid in [dict(policy,max_attempts=True),dict(policy,timeout_ms=99),dict(policy,unlimited=True)]:
            with self.assertRaises(ValueError):
                cli.manual_settings(dict(live_grant={}, service={}),result["request"], invalid)
        with self.assertRaises(ValueError):
            cli.manual_settings(dict(live_grant={}, service={}),base,policy)
        preview=self.operator().review(dict(self.intent,wind_down=policy),"mock")
        row=cli.document(self.root/"manual-contracts"/(preview["id"]+".review.json"))
        risk=cli.document(self.root/row["lane"]/"service.json")["execution_risk"]
        self.assertTrue(risk["account_watch"])
        self.assertEqual(risk["manual_exit"],policy)
        self.proc.assert_not_called()

    def test_contract_credential_fields_rejected_before_persistence(self):
        op = self.operator()
        for name in ("privateKey", "api_key", "api-secret", "passphrase", "credentials", "signing_key"):
            with self.assertRaisesRegex(ValueError, "Credentials"):
                op.review(dict(self.intent, market=dict(self.intent["market"], extra=[{name:"synthetic"}])), "mock")
        self.assertFalse((self.root/"manual-contracts").exists())
        self.assertEqual(self.calls, [])
        self.proc.assert_not_called()

    def check_strategy_handoff(self, language, python_worker=False):
        example = root / "examples/custom-strategy/contract.py"
        module_spec = importlib.util.spec_from_file_location("strategy_contract", example)
        sample = importlib.util.module_from_spec(module_spec)
        module_spec.loader.exec_module(sample)
        base = prediction_strategy(cli, self.intent["market"])
        registry = real("myrmeon-replay", "--research", request={"action":"rust_functions"})
        from hashlib import sha256
        rust = language == "RUST_PROCESS"
        trusted = b"MZsynthetic-review-only" if rust else example.with_name("inventory_target.py").read_bytes()
        rules = sample.rules_for(language, registry, base["program"]["rules"][0]["action"], python_worker=python_worker,
                                 process_sha256=sha256(trusted).hexdigest() if rust else None)
        plan = cli.compose("synthetic-operator", base["execution_scope"], base["manifest"]["source_bindings"][0], rules)
        if rust:
            plan["rust_worker"] = True
        elif python_worker:
            plan["python_worker"] = True
        else:
            self.assertNotIn("PYTHON",json.dumps(plan))
        composed = real("myrmeon-replay","--research",request=dict(plan,action="compose"))
        self.assertTrue(composed["ok"],composed.get("validation"))
        with self.assertRaisesRegex(ValueError,"replay-only"):
            cli.validated_live_request(dict(program=dict(rules=[dict(action=dict(kind="CUSTOM_STRATEGY",language="PYTHON"))])))
        policy = dict(max_attempts=3, interval_ms=100, timeout_ms=10000,cancel_opening=True,handoff_protection=True)
        def draft():
            return dict(live_grant={},service={})
        with self.assertRaises(ValueError):
            cli.manual_settings(draft(), composed["request"], dict(policy,handoff_protection=1))
        invalid = json.loads(json.dumps(composed["request"]))
        invalid["program"]["rules"][-1]["when"] = cli.compare(dict(kind="ECONOMIC",field="EXIT_REQUESTED"),"EQ","0")
        with self.assertRaisesRegex(ValueError,"EXIT_REQUESTED"):
            cli.manual_settings(draft(), invalid, policy)
        contract = dict(schema="myrmeon-manual-contract/1", strategy=composed["request"],
                        execution=dict(venue="polymarket", product="PREDICTION_CLAIM",
                            **{k:self.intent[k] for k in ("market","asset_id","outcome","tick_size")}),
                        limits={k:self.intent[k] for k in ("max_order","fee_upper_bps")},
                        validity=dict(expires_at=self.intent["expires_at"]), wind_down=policy)
        contract, _ = operator_module.normalize_contract(contract)
        contract["opening_budget"] = "15"
        op = self.operator()
        if python_worker or rust:
            source = self.root/"strategies"/(rules[0]["action"]["source_sha256"]+(".exe" if rust else ".py"))
            with self.assertRaisesRegex(ValueError,"private strategies"):
                op.review(contract,"mock","zh")
            source.parent.mkdir()
            source.write_bytes(trusted+b"# altered")
            with self.assertRaisesRegex(ValueError,"digest mismatch"):
                op.review(contract,"mock","zh")
            source.write_bytes(trusted)
        preview = op.review(contract, "mock", "zh")
        self.assertIn("按合同退场", preview["summary"])
        self.assertIn("自动请求撤销", preview["summary"])
        self.assertIn("失去保护", preview["summary"])
        self.assertIn("独立 Rust · inventory_target v1" if rust else "Python · inventory_target v1" if python_worker else
                      "Rust · inventory_target v1" if language == "RUST" else "原生规则", preview["summary"])
        self.proc.assert_not_called()
        self.assertNotIn("approval",self.calls)
        if python_worker or rust:
            source.write_bytes(trusted+b"# edited after review")
            with self.assertRaisesRegex(ValueError,"digest mismatch"):
                op.confirm(preview["id"],preview["review_sha256"])
            self.assertFalse((self.root/"manual-contracts"/(preview["id"]+".submitted.json")).exists())
            self.assertNotIn("approval",self.calls)
            source.write_bytes(trusted)
        self.assertEqual(op.confirm(preview["id"],preview["review_sha256"])["status"], "SIMULATED")
        self.assertEqual(self.calls.count("approval"),1)
        self.proc.assert_called_once()

    def test_mcp_discovers_compiled_extensions_without_account_access(self):
        self.assertEqual(Path(product.__file__).resolve().parent, root/"mcp")
        bridge = Mock(replay_bin=cli.binary("myrmeon-replay"), components_bin=self.root/"components.exe")
        def run_json(binary, args, data, **kw):
            self.assertEqual(binary, bridge.replay_bin)
            self.assertEqual(args, ["--research"])
            self.assertEqual(json.loads(data), {"action":"rust_functions"})
            return {"json":real("myrmeon-replay","--research",request=json.loads(data))}
        bridge.run_json.side_effect = run_json
        api = product.Product(self.root/"no-catalog",self.root,bridge,"research",self.root/"no-control")
        language = api.call("get_strategy_language",{},None)
        self.assertIn("inventory_target", {x["name"] for x in language["rust_strategies"]})
        self.assertIn("relative_change", {x["name"] for x in language["rust_functions"]})
        self.assertIn("SELECT", language["operands"])
        self.assertIn("SETTLED_FUNDING", language["operand_shapes"]["ECONOMIC"]["field"])
        self.assertEqual(self.calls, [])
        bridge.run_json.assert_called_once()

    def test_compiled_rust_operator_handoff(self):
        self.check_strategy_handoff("RUST")

    def test_exported_python_operator_handoff(self):
        self.check_strategy_handoff("PYTHON")

    def test_pinned_python_operator_handoff(self):
        self.check_strategy_handoff("PYTHON", python_worker=True)

    def test_standalone_operator_handoff(self):
        self.check_strategy_handoff("RUST_PROCESS")

    def test_failed_dispatch_keeps_nonretryable_attempt(self):
        op = self.operator()
        reply = op.review(self.intent, "mock")
        self.proc.side_effect = ValueError("synthetic lost launch reply")
        with self.assertRaisesRegex(ValueError,"synthetic lost"):
            op.confirm(reply["id"],reply["review_sha256"])
        with self.assertRaisesRegex(ValueError,"Already"):
            op.confirm(reply["id"],reply["review_sha256"])
        self.proc.assert_called_once()

    def test_supervisor_readiness(self):
        path = self.root / "supervisor-report.json"
        rows = {key:dict(status="READY") for key in ("journal","service","reader","worker")}
        for phase in ("BLOCKED", "FAILED", "STARTING", "READY"):
            path.write_text(json.dumps(dict(pid=1,launch_id="current",state=phase,components=rows)))
            self.assertEqual(cli.supervisor_phase(self.root, 2), "WAIT")
            self.assertEqual(cli.supervisor_phase(self.root, 1), {"STARTING":"WAIT","READY":"READY"}.get(phase,"BLOCKED"))
        rows["worker"]["status"]="FAILED"
        path.write_text(json.dumps(dict(pid=1,launch_id="current",state="READY",components=rows)))
        self.assertEqual(cli.supervisor_phase(self.root, 1), "BLOCKED")

    def test_native_owner_is_not_tied_to_ui_bridge_lifetime(self):
        import subprocess, time
        marker=self.root/"independent-owner-finished"
        code = """
import runpy,subprocess,sys,json,time,pathlib
cli=runpy.run_path(sys.argv[1])
lane=pathlib.Path(sys.argv[2])
real_popen=subprocess.Popen
def spawn(*args,**kwargs):
    return real_popen([sys.executable,'-c',"import time,pathlib;time.sleep(0.5);pathlib.Path("+repr(sys.argv[3])+").write_text('done')"],
                      stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,close_fds=True,
                      creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
cli['launch_reviewed'].__globals__['subprocess'].Popen=spawn
cli['launch_reviewed'].__globals__['binary']=lambda n:n
cli['launch_reviewed'].__globals__['launch_components']=lambda lane:{"journal","service","reader","worker"}
cli['launch_reviewed'].__globals__['_report_for']=lambda lane,pid:({"launch_id":"fixture"},0)
cli['launch_reviewed'].__globals__['supervisor_phase']=lambda *a,**kw:'READY'
cli['launch_reviewed'].__globals__['native']=lambda *a,**kw:dict(stopped=False,gateway_stopped=False,economic_restore_complete=True,send_control='AUTHORIZED')
result=cli['launch_reviewed'](lane,dict(review_sha256='a'*64),dict(expires_at_ns=time.time_ns()+10000000000))
assert result['status']=='SERVICE_AUTHORIZED'
print('independent synthetic owner launched')
"""
        parent=subprocess.run([sys.executable,"-B","-c",code,str(root/"release/runtime/Myrmeon.py"),str(self.root),str(marker)],
                              capture_output=True,text=True,timeout=10)
        self.assertEqual(parent.returncode,0,parent.stderr)
        until=time.monotonic()+5
        while not marker.exists() and time.monotonic()<until:
            time.sleep(0.05)
        self.assertTrue(marker.is_file(),"Synthetic owner did not finish after the bridge exited")

    def test_private_identity_and_acl(self):
        a="S-1-5-21-100-200-300-1001"
        b="S-1-5-21-100-200-300-1002"
        policy=dict(schema="myrmeon-operator-profile/1",operator_sid=a,research_sid=b)
        evidence=dict(sid=a,paths=[dict(owner=a,rules=[dict(sid=a,allow=True,rights=2032127)])])
        operator_module.validate_security(policy,evidence)
        with self.assertRaisesRegex(ValueError,"Research identity"):
            operator_module.validate_security(policy,dict(evidence,sid=b))
        with self.assertRaises(ValueError):
            operator_module.validate_security(dict(policy,research_sid=a),evidence)
        bad=json.loads(json.dumps(evidence))
        bad["paths"][0]["rules"].append(dict(sid=b,allow=True,rights=1))
        with self.assertRaisesRegex(ValueError,"accessible"):
            operator_module.validate_security(policy,bad)
        bad["paths"][0]["rules"]=[]
        with self.assertRaises(ValueError):
            operator_module.validate_security(policy,bad)

    def test_manual_interface_is_not_an_agent_control_endpoint(self):
        with patch.dict(operator_module.os.environ,{"MYRMEON_OPERATOR_ROOT":str(self.root)}):
            with patch.object(operator_module.Operator,"check",side_effect=ValueError("Research identity cannot control Live")):
                for action in ("stop","cancel","modify","confirm"):
                    with self.assertRaises(ValueError):
                        operator_module.handle(installed,action,dict(id="a"*32,review_sha256="b"*64))
        self.proc.assert_not_called()

    def test_distributed_contract_sample_uses_native_validators(self):
        sample=json.loads((root/"examples/manual-live/polymarket-single.synthetic.json").read_text())
        result=self.operator().review(sample,"mock")
        self.assertEqual(result["status"],"REVIEW_REQUIRED")
        self.proc.assert_not_called()
        self.assertNotIn("approval",self.calls)

    def test_versioned_contract_and_adapter_boundary(self):
        i = self.intent
        envelope=dict(schema="myrmeon-manual-contract/1", account="mock",
            execution={**{k:i[k] for k in ("market","asset_id","outcome","tick_size")},
                       "venue":"polymarket","product":"PREDICTION_CLAIM"},
            limits={k:i[k] for k in ("capital","max_order","fee_upper_bps")},
            validity=dict(expires_at=i["expires_at"]), single_execution=dict(id=i["execution_id"],order=i["order"]))
        normalized, account = operator_module.normalize_contract(envelope)
        self.assertEqual(normalized,i)
        self.assertEqual(account,"mock")
        op=self.operator()
        with self.assertRaisesRegex(ValueError,"differs"):
            op.review(envelope,"another-account")
        self.assertEqual(op.review(envelope,None)["status"],"REVIEW_REQUIRED")
        envelope["execution"]["venue"]="unknown"
        with self.assertRaisesRegex(ValueError,"adapter unavailable"):
            operator_module.normalize_contract(envelope)
        with self.assertRaisesRegex(ValueError,"schema"):
            operator_module.normalize_contract(dict(envelope,schema="myrmeon-manual-contract/999"))
        self.proc.assert_not_called()

    def test_connect(self):
        result = cli.connect_live(self.args)
        self.assertEqual(result["status"],"REVIEW_REQUIRED")
        self.assertIn("不提交订单",result["summary"])
        self.assertEqual(result["strategy"],"personal-account")
        self.assertFalse((Path(result["lane"])/"worker.json").exists())
        self.assertNotIn("--research", self.calls)
        self.assertNotIn("password",json.dumps(result))
        self.assertNotIn("approval",self.calls)
        self.proc.assert_not_called()
        self.args.confirm=result["review_sha256"]
        self.assertEqual(cli.connect_live(self.args)["status"],"SIMULATED")
        self.assertEqual(self.calls.count("approval"),1)
        self.proc.assert_called_once()


    def test_window_cancel_and_mismatched_review(self):
        self.args.input.write_text(json.dumps(self.continuous()))
        review = cli.connect_live(self.args)["review_sha256"]
        self.args.confirm = "0"*64
        with self.assertRaises(ValueError):
            cli.connect_live(self.args)
        self.args.confirm = review
        self.args.start = False
        with self.assertRaises(ValueError):
            cli.connect_live(self.args)
        self.args.start = True
        self.args.confirm = None
        self.args.window = True
        self.assertEqual(cli.connect_live(self.args)["status"], "CANCELLED")
        self.args.window = False
        self.args.confirm = review
        with self.assertRaises(ValueError):
            cli.connect_live(self.args)
        self.assertNotIn("approval", self.calls)
        self.proc.assert_not_called()

    def test_owner_and_tampering(self):
        self.args.input.write_text(json.dumps(self.continuous()))
        self.account["live_enabled"] = True
        with self.assertRaisesRegex(ValueError, "REINITIALIZE_REQUIRED"):
            cli.connect_live(self.args)
        self.account["live_enabled"] = False
        self.args.confirm = cli.connect_live(self.args)["review_sha256"]
        self.account["revision"] += 1
        with self.assertRaisesRegex(ValueError, "revision"):
            cli.connect_live(self.args)
        self.account["revision"] -= 1
        with (next(self.lane.iterdir()) / "worker.json").open("a") as out:
            out.write(" ")
        with self.assertRaisesRegex(ValueError, "differs"):
            cli.connect_live(self.args)
        self.assertNotIn("approval", self.calls)
        self.proc.assert_not_called()

    def test_continuous_authorize_only(self):
        self.intent = self.continuous()
        self.args.input.write_text(json.dumps(self.intent))
        self.args.start = False
        result = cli.connect_live(self.args)
        self.assertIn("持续策略", result["summary"])
        self.args.confirm = result["review_sha256"]
        self.assertEqual(cli.connect_live(self.args)["status"], "AUTHORIZED_NOT_STARTED")
        self.proc.assert_not_called()
        with self.assertRaisesRegex(ValueError, "pending"):
            cli.connect_live(self.args)
        self.assertEqual(self.calls.count("approval"), 1)

    def test_adaptive_budget_composes_for_continuous_only(self):
        base = prediction_strategy(cli, self.intent["market"])
        scope = base["execution_scope"]
        book = base["manifest"]["source_bindings"][0]
        avg = {"kind": "ECONOMIC", "field": "POSITION_AVG_ENTRY_PRICE"}
        def scaled(x, factor):
            return {"kind": "CALC", "op": "MUL", "left": x, "right": {"kind": "CONST", "value": factor}}
        ema = {"kind": "ADAPTIVE_EMA", "register": "line", "max_period": 50,
               "period": {"kind": "CONST", "value": "10"}, "input": {"kind": "BEST_BID"}}
        def rule(name, action, when=None):
            return {"id": name, "action": action, "when": when or {"kind": "ALWAYS"}}
        rules = [rule("update", {"kind": "SET_STATE", "name": "line", "value": ema}),
                 rule("exit", {"kind": "PROTECT_POSITION_IOC", "stop": scaled(avg,"0.9"),
                               "take": scaled(avg,"1.1"), "price_offset_bps": 0}),
                 rule("enter", {"kind": "BUY_FAK_BUDGET", "total_pusd": scaled({"kind":"CASH_FREE"},"0.1"),
                                "price_offset_bps": 0}, cli.compare(ema, "GT", "0.4"))]
        payload = cli.compose("adaptive", scope, book, rules)
        result = real("myrmeon-replay", "--research", request=dict(payload, action="compose", native_ioc=True))
        self.assertTrue(result["ok"], result["validation"])
        request = result["request"]
        self.assertIn("PREDICTION_BUDGET_BUY", request["manifest"]["authorized_capabilities"])
        self.intent.pop("execution_id")
        self.intent.pop("order")
        self.intent["opening_budget"] = self.intent.pop("capital")
        self.intent.update(kind="CONTINUOUS", strategy=request)
        self.args.input.write_text(json.dumps(self.intent))
        self.args.start = False
        self.assertIn("review_sha256", cli.connect_live(self.args))
        self.proc.assert_not_called()

    def test_bound_native_stop_composes(self):
        market = {"venue": "binance", "product": "SPOT", "instrument": "AAAUSDT"}
        source = cli.binding(market, "book", "BOOK_SNAPSHOT", "synthetic-spot/1", ["best_bid", "best_ask"], "data:controlled:read")
        order = {"kind":"PLACE_NATIVE_BOUND", "side":"SELL", "quantity":{"kind":"CONST","value":"1"},
                 "native_order":{"order_type":"STOP_LOSS","trigger_price":"10"},
                 "dynamic_term":{"field":"trigger_price","value":{"kind":"BEST_BID"},"min":"5","max":"15"}}
        spec = cli.compose("bounded",market,source,[{"id":"exit","when":{"kind":"ALWAYS"},"action":order}])
        result = real("myrmeon-replay", "--research", request=dict(spec, action="compose"))
        self.assertTrue(result["ok"], result["validation"])
        self.assertEqual(result["request"]["program"]["rules"][0]["action"]["kind"], "PLACE_NATIVE_BOUND")

    def test_invalid_intents(self):
        for change in ({"outcome":"No"}, {"max_order":"1"}, {"capital":"0"},
                       {"expires_at":"2001-01-01T00:00:00Z"}, {"fee_upper_bps":0}, {"extra":"x"}):
            with self.subTest(change=change):
                self.args.input.write_text(json.dumps({**self.intent, **change}))
                with self.assertRaises(ValueError):
                    cli.connect_live(self.args)
        sealed = self.continuous()
        for forbidden in ({}, {"capital":"15"}, {"reinvest_bps":0}):
            self.args.input.write_text(json.dumps(dict({k:v for k,v in sealed.items() if k != "opening_budget"}, **forbidden)))
            with self.assertRaises(ValueError):
                cli.connect_live(self.args)
        self.args.input.write_text(json.dumps(dict(sealed, opening_budget="500")))
        with self.assertRaisesRegex(ValueError, "Capital exceeds observed collateral"):
            cli.connect_live(self.args)
        self.assertFalse(list(self.lane.glob("*/connection.json")))
        self.assertNotIn("approval", self.calls)

    def test_revised_after_cancellation(self):
        first = cli.connect_live(self.args)
        self.args.window = True
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            cli.connect_live(self.args)
        self.intent["order"]["order_type"] = "FOK"
        self.args.input.write_text(json.dumps(self.intent))
        self.args.window = False
        result = cli.connect_live(self.args)
        self.assertNotEqual(result["review_sha256"], first["review_sha256"])
        self.assertEqual(result["lane"],first["lane"])
        self.args.confirm = first["review_sha256"]
        with self.assertRaises(ValueError):
            cli.connect_live(self.args)
        self.assertNotIn("approval", self.calls)

    @patch.object(cli, "launch_components", lambda lane: {"journal","service","reader","worker"})
    def test_launch_stop_and_ready_do_not_arm_an_order(self):
        self.lane.mkdir(parents=True)
        grant = dict(expires_at_ns=2_000_000_000_000_000_000)
        result = dict(review_sha256="a")
        child = Mock(pid=1)
        child.poll.return_value = None
        with patch.object(cli.subprocess, "Popen", return_value=child) as spawn:
            with patch.object(cli, "native", return_value=dict(stopped=True)) as control:
                self.assertEqual(launch(self.lane, result, grant)["status"], "STOPPED")
                self.assertEqual(control.call_count, 1)
            with self.assertRaises(FileExistsError):
                launch(self.lane, result, grant)
            self.assertEqual(spawn.call_count, 1)
            other = self.root / "separate"
            other.mkdir()
            def start_fixture(*args, **kwargs):
                rows = {key: dict(status="READY") for key in ("journal", "service", "reader", "worker")}
                cli.write(other / "supervisor-report.json", dict(pid=1, launch_id="fixture", state="READY", components=rows))
                return child
            spawn.side_effect = start_fixture
            ok = dict(economic_restore_complete=True, send_control="AUTHORIZED", stopped=False, gateway_stopped=False)
            with patch.object(cli, "native", return_value=ok) as control:
                self.assertEqual(launch(other, result, grant)["status"], "SERVICE_AUTHORIZED")
                control.assert_called_once()
                self.assertIn("status",control.call_args.args)

if __name__ == "__main__":
    unittest.main()
