"""Isolated funding checks with real grant files and a recording native transport."""
import json
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path[:0] = [str(Path(__file__).resolve().parents[1]), str(Path(__file__).resolve().parents[3] / "mcp")]
import funding_paper as paper
import funding_bridge


class PaperFunding(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.lane = Path(folder.name).resolve()
        self.ns = time.time_ns()
        self.deadline = self.ns // 1_000_000 + 30_000
        self.domain = dict(risk_domain="risk", venue="spot", product="SPOT", instrument="BTC")
        self.service = dict(domain=self.domain, timeline="run", token="test", mode="PAPER", bind="127.0.0.1:4422",
                            boot_file=str(self.lane / "boot"), control_token="synthetic", quote="USDT", fee_bps=5,
                            allow_auto_recovery=True, recovery=dict(approval_file=str(self.lane / "recovery.json")),
                            status_file=str(self.lane / "service-status.json"))
        self.control = dict(mode="PAPER", principal="viewer", scope="spot-BTC", timeline="run", token="test",
                            boot_file=self.service["boot_file"], control_token="synthetic", control_addr=self.service["bind"])
        self.save("control.json", self.control)
        self.save("service.json", self.service)
        self.bridge = SimpleNamespace(_control=Mock(), _ai_permission_binding=lambda: (self.lane / "grants.json", "viewer"))
        self.evidence = dict(mode="PAPER", scope="spot-BTC", writer_instance_id="writer",
                             stopped=False, gateway_stopped=False, send_control="AUTHORIZED", economic_restore_complete=True)
        self.ctx = dict(lane=self.lane, bridge=self.bridge, account_id=self.lane.name, environment="paper",
                        principal="viewer", svc=self.service, now_ms=self.ns // 1_000_000,
                        status=dict(status="UNBOUND"), call=Mock(), paper_status=self.evidence)
        self.approval = dict(mode="PAPER", risk_domain="risk", stream_id="domain:risk", scope="spot-BTC",
                             approval_ref="economic", expires_at_ns=self.ns + 60_000_000_000)
        self.input = dict(action="paper_recovery", approval_id="economic", reason="verify state")

    def save(self, name, value):
        path = self.lane / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value), encoding="utf8")

    def approvals(self, *rows):
        self.save("recovery.json", dict(schema="myrmeon-recovery-approval-store/1", approvals=rows))

    def build(self, fields):
        return paper.build(self.ctx, fields, "cmd", self.deadline)

    def program(self):
        return dict(schema="myrmeon-strategy-ir/1", rules=[dict(id="one", when=dict(kind="ALWAYS"),
                    action=dict(kind="TARGET_POSITION_IOC", quantity=dict(kind="CONST", value="0.1"), price_offset_bps=0))])

    def test_approval_filter_selection_and_consumption(self):
        self.approvals(self.approval, dict(self.approval, approval_ref="second"))
        with self.assertRaises(ValueError):
            self.build(dict(self.input, approval_id=""))
        old, _ = self.build(self.input)
        self.evidence.update(stopped=True, gateway_stopped=True, send_control="PARENT_STOP")
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, old)
        plan, changes = self.build(self.input)
        self.assertEqual(changes["approval_id"], "economic")
        self.assertNotIn("synthetic", json.dumps(plan))
        self.bridge._control.return_value = dict(status="RECOVERED", command_id="cmd", approval_ref="economic",
              economic_restore_complete=True, gateway_resumed=False, stop_file_removed=False, send_control="PARENT_STOP")
        result = paper.submit(self.ctx, plan)
        self.assertEqual(result["status"], "DURABLE")
        self.assertIn("PARENT_STOP", result["message"])
        self.approvals(dict(self.approval, used=1, consumed_by_command="cmd"))
        self.assertEqual(paper.status(self.ctx, plan)["status"], "DURABLE")
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)
        self.assertEqual(self.bridge._control.call_count, 1)
        self.assertIn("recover", self.bridge._control.call_args.args)

    def test_approval_binding_and_environment(self):
        for override in (dict(mode="LIVE"), dict(expires_at_ns=self.ns), dict(stream_id="other"), dict(used=1),
                         dict(used=True), dict(scope="other"), dict(purpose="PAPER_ORDINARY_RESTART")):
            self.approvals(dict(self.approval, **override))
            with self.assertRaises(ValueError):
                self.build(self.input)
        self.approvals(self.approval, self.approval)
        with self.assertRaises(ValueError):
            self.build(self.input)
        self.approvals(self.approval)
        plan, _ = self.build(self.input)
        for mode in ("LIVE", "LIVE_CONTROLLED"):
            self.ctx["svc"]["mode"] = mode
            with self.assertRaises(ValueError):
                paper.submit(self.ctx, plan)
        self.bridge._control.assert_not_called()

    def test_prepared_exact_binding_and_no_status_resubmission(self):
        execution = dict(execution_id="once", manifest_digest="a"*64, program_digest=funding_bridge._digest(self.program()))
        self.service["execution_authorizations"] = [dict(strategy_id="A", single_execution=dict(
             id="once", principal="viewer", paper_program=self.program()),
             manifest_digest="a"*64, program_digest=execution["program_digest"])]
        self.save("service.json", self.service)
        fields = dict(action="paper_once", execution_id="once")
        with self.assertRaises(ValueError):
            self.build(fields)
        self.save("grants.json", dict(schema="myrmeon-mcp-grants/1", principal="viewer", grants=[
            dict(grant_id="only", scopes=["execute_once"], single_contract=dict(execution, lane="run"),
                 expires_at_ns=self.ns+90_000_000_000)]))
        with self.assertRaises(ValueError):
            self.build(dict(fields, allocation_id="mixed"))
        with self.assertRaises(ValueError):
            self.build(fields)
        self.evidence["single_execution"] = dict(execution, strategy_id="A", state="PREPARED", ready_to_arm=True)
        identity = self.service["execution_authorizations"][0]["single_execution"]
        identity["paper_program"]["rules"][0]["action"]["quantity"]["value"] = "2"
        self.save("service.json", self.service)
        with self.assertRaises(ValueError):
            self.build(fields)
        identity["paper_program"] = self.program()
        self.save("service.json", self.service)
        plan, changes = self.build(fields)
        self.assertEqual(changes["target_quantity"], "0.1")
        self.bridge._control.return_value = dict(status="OK", state="ARMED", strategy_id="A", **execution)
        self.assertEqual(paper.submit(self.ctx, plan)["status"], "PENDING")
        self.assertEqual(paper.status(self.ctx, plan)["status"], "UNKNOWN")
        self.evidence["single_execution"].update(state="DECIDED", ready_to_arm=False,
            receipt=dict(disposition=dict(disposition="NO_ORDER")))
        self.assertEqual(paper.status(self.ctx, plan)["status"], "DURABLE")
        self.assertEqual(paper.status(self.ctx, plan)["message"], "NO_ORDER")
        state = self.evidence["single_execution"]
        state["armed_until_ns"] = plan["prepared"]["expires_at_ns"]
        self.save("grants.json", dict(schema="myrmeon-mcp-grants/1", principal="viewer", grants=[]))
        self.assertEqual(paper.status(self.ctx, plan)["message"], "NO_ORDER")
        with self.assertRaises(ValueError):
            self.build(fields)
        state["armed_until_ns"] += 1
        self.assertEqual(paper.status(self.ctx, plan)["status"], "UNKNOWN")
        state["armed_until_ns"] -= 1
        self.evidence["single_execution"].update(execution_id="other")
        self.assertEqual(paper.status(self.ctx, plan)["status"], "UNKNOWN")
        self.assertEqual(self.bridge._control.call_count, 1)
        self.assertIn("arm-single-execution", self.bridge._control.call_args.args)
        self.service["execution_authorizations"][0]["program_digest"] = "d"*64
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)

    def test_empty_paper_history_requires_current_local_evidence(self):
        import workbench_bridge as bridge
        row = dict(schema="myrmeon-responsibilities/1", as_of_ns=time.time_ns(),
                   economic_sequence=0, journal_durable=0, position_count=0, order_count=0,
                   unknown_count=0, pending_fills=0, pending_installations=0,
                   orders_state="CLEAR", economic_state="CLEAR")
        status = dict(mode="PAPER", responsibilities=row, economic_restore_complete=True,
                      unresolved_settlement=False, journal_backpressure=False,
                      journal_received=0, journal_durable=0, pending_events=0, open_orders=0, fills=0)
        svc = dict(status_file=str(self.lane / "status.json"), mode="PAPER")
        with patch.object(bridge, "_require_lane_reader", return_value="viewer"):
            def observe(**changes):
                self.save("status.json", dict(status, **changes))
                return bridge._responsibility_snapshot(self.lane, svc, "viewer")
            self.assertTrue(observe()["empty_paper_history"])
            for key in ("fills", "journal_received", "journal_durable", "pending_events", "open_orders"):
                for value in (None, 1):
                    self.assertFalse(observe(**{key:value})["empty_paper_history"])
            self.assertFalse(observe(economic_restore_complete=False)["empty_paper_history"])
            self.assertFalse(observe(responsibilities=dict(row, position_count=1))["empty_paper_history"])
            self.assertFalse(observe(responsibilities=dict(row, as_of_ns=0))["fresh"])
            self.assertIsNone(bridge._responsibility_snapshot(self.lane, svc, "other"))

    def test_paper_stop_nullable_desktop_reason(self):
        import workbench_bridge as bridge
        with patch.object(bridge, "_paper_lane", return_value=(self.lane, self.lane / "control.json", {}, {})), \
                patch.object(bridge, "_paper_mcp", return_value={}) as mcp, \
                patch.object(bridge, "_control", return_value={}) as control:
            for reason in (None, "operator request"):
                params = dict(strategy_id="example-paper", command_id=None, reason=reason)
                self.assertTrue(bridge.paper_strategy_stop(params)["available"])
                self.assertEqual(mcp.call_args.args[1]["reason"], reason or "desktop operator strategy stop")
                self.assertTrue(bridge.paper_stop(params)["available"])
                self.assertEqual(control.call_args.args[-1], reason or "desktop operator stop")
            for bad in ("", "  ", 7, "x"*241):
                for method in (bridge.paper_stop, bridge.paper_strategy_stop):
                    self.assertEqual(method(dict(params, reason=bad))["error"], "PAPER_REASON_INVALID")
            self.assertEqual((mcp.call_count, control.call_count), (2, 2))

    def test_recovery_bridge_original_id_after_timeout(self):
        self.approvals(self.approval)
        self.bridge._env = lambda key: None
        self.bridge.BridgeFault = ValueError
        self.bridge._paper_lane = lambda args: (self.lane, self.lane / "control.json",
                                               dict(principal="viewer"), self.service)
        writes = []
        def run(*args, timeout):
            if "status" in args:
                return self.evidence
            self.assertIn("recover", args)
            command = args[args.index("--command-id") + 1]
            writes.append(command)
            self.approvals(dict(self.approval, used=1, consumed_by_command=command))
            raise TimeoutError()
        self.bridge._control.side_effect = run
        cli = Mock()
        cli.native.return_value = dict(type="CAPITAL_RESULT", status="BLOCKED")
        def dispatch(method, **args):
            return funding_bridge.dispatch(self.bridge, method, dict(args, environment="paper", account_id=self.lane.name))
        with patch.object(paper, "runtime_cli", return_value=cli):
            self.assertEqual(dispatch("funding_view")["approvals"], ["economic"])
            review = dispatch("funding_preview", input=self.input)
            self.assertFalse(writes)
            confirm = dict(review_id=review["review_id"], digest=review["digest"])
            self.assertEqual(dispatch("funding_confirm", **confirm)["stage"], "UNKNOWN")
            saved = dispatch("funding_confirm", **confirm)
            self.assertEqual(saved["stage"], "DURABLE")
            self.assertIn("AUTHORIZED", saved["message"])
            self.assertEqual(dispatch("funding_status", operation_id=review["review_id"]), saved)
            self.assertEqual(writes, [review["review_id"]])
            cli.native.reset_mock()
            self.bridge._control.reset_mock()
            combined = dispatch("funding_view", operation_id=review["review_id"])
            self.assertFalse(combined["approvals"])
            self.assertEqual(combined["operation"], saved)
            self.assertEqual(cli.native.call_count, 1)
            self.assertEqual(self.bridge._control.call_count, 1)
            with self.assertRaises(ValueError):
                dispatch("funding_view", operation_id="desk-" + "0"*32)
            with patch.object(funding_bridge, "_review", side_effect=ValueError("FUNDING_REVIEW_MISMATCH")):
                unavailable = dispatch("funding_view")
                self.assertEqual(unavailable["stage"], "STALE")
                self.assertEqual(unavailable["allowed_actions"], [])
                self.assertEqual(unavailable["account_id"], combined["account_id"])
                self.assertNotIn("operation", unavailable)
            self.assertEqual(writes, [review["review_id"]])

    def test_managed_preflight_binds_command_artifact_kind_and_writer(self):
        self.service["recovery"]["ordinary_paper_restart"] = True
        self.service.update(logical_run="run", allocations=[], execution_authorizations=[],
                            strategy_management=dict(principal="viewer", managed_strategies=[],
                                                     approvals_file=str(self.lane / "approvals.json")))
        self.save("service.json", self.service)
        row = dict(principal="viewer", strategy_id="A", mode="PAPER", scope="capital_use", used=False,
                   grant_id="grant", grant_generation=1, service_sha256=funding_bridge._digest(self.service),
                   allocation_id="book", approval_ref="approve", approved_by="operator",
                   action="capital_activate_contract", manifest_digest="a"*64, program_digest="b"*64,
                   manifest=dict(strategy_id="A", strategy_version="v1", mode_compat=["PAPER"]),
                   program=self.program(), expires_at_ns=self.ns + 90_000_000_000)
        def save(*rows):
            self.save("approvals.json", dict(schema="myrmeon-mcp-approvals/1", approvals=rows))
        self.ctx["cli"] = Mock()
        self.ctx["cli"].native.return_value = dict(ok=True, digests=dict(values=[
            dict(name=k, sha256=row[k+"_digest"]) for k in ("manifest", "program")]))
        grant = dict(principal="viewer", revoked=False, grant_generation=1, grant_id="grant",
                     expires_at_ms=self.deadline+1000)
        cap = dict(projection="DURABLE", allocations=[dict(allocation_id="book", strategy_id="A")],
                   grant=grant, contracts=[])
        self.ctx["status"] = dict(status="OK", capital=cap)
        fields = dict(strategy_id="A", allocation_id="book", expires_at_ms=str(self.deadline))
        call = self.ctx["call"]
        with self.assertRaises(ValueError):
            self.build(dict(action="contract_check", strategy_id="A", contract_kind="CONTINUOUS",
                            expires_at_ms=str(self.deadline)))
        for override in (dict(approved_by="viewer"),dict(used=True),dict(mode="LIVE"),dict(grant_generation=2),
                         dict(approval_ref=""),dict(service_sha256="e"*64),dict(scope="control"),
                         dict(action="submit_single_contract"),dict(expires_at_ns=self.ns+1_000_000_000)):
            save(dict(row, **override))
            with self.assertRaises(ValueError):
                self.build(dict(fields, action="paper_activate"))
        save(row, dict(row, approval_ref="another"))
        with self.assertRaises(ValueError):
            self.build(dict(fields, action="paper_activate"))
        call.assert_not_called()
        save(row, dict(row, approval_ref="one", action="submit_single_contract"))
        def preflight():
            call.reset_mock()
            call.side_effect = lambda req: dict(status="PREFLIGHTED", command_id="cmd",
                command_digest=funding_bridge._digest(req["command"]), expires_at_ms=self.deadline)
        for action, kind, execution in (("paper_activate","CONTINUOUS",None),("paper_once","SINGLE_EXECUTION","cmd")):
            preflight()
            plan, changes = self.build(dict(fields, action=action))
            reviewed = call.call_args.args[0]["command"]
            self.assertEqual((reviewed["contract"]["kind"],reviewed["contract"]["execution_id"]), (kind, execution))
            self.assertEqual(changes["preflight_expires_at_ms"], str(self.deadline))
            call.side_effect = None
            call.return_value = dict(status="DURABLE", receipt=dict(command_id="cmd", command_digest=plan["command_digest"]))
            self.assertEqual(paper.submit(self.ctx, plan)["status"], "DURABLE")
            self.assertEqual(call.call_count, 2)
            self.assertEqual(call.call_args.args[0], reviewed)
            self.assertEqual(paper.status(self.ctx, plan)["status"], "UNKNOWN")
            self.assertEqual(call.call_count, 2)
            cap["contracts"] = [reviewed["contract"]]
            self.ctx["status"]["workers"] = [dict(strategy_id="A", worker_ready=True)]
            if execution:
                self.assertEqual(changes["target_quantity"], "0.1")
                call.return_value = dict(status="OK", execution_id=execution, state="DECIDED",
                                          receipt=dict(disposition=dict(disposition="NO_ORDER")))
                self.assertEqual(paper.status(self.ctx, plan)["message"], "NO_ORDER")
                self.assertEqual(call.call_args.args[0]["action"], "STATUS")
            else:
                self.assertEqual(paper.status(self.ctx, plan)["message"], "CONTRACT_WORKER_READY")
            cap["contracts"] = []
        preflight()
        plan, _ = self.build(dict(fields, action="contract_check", contract_kind="CONTINUOUS"))
        self.assertEqual(paper.submit(self.ctx, plan)["message"], "CONTRACT_CHECKED")
        self.assertEqual(call.call_count, 1)
        with self.assertRaises(ValueError):
            self.build(dict(fields, action="paper_activate", execution_id="mixed"))
        self.ctx["now_ms"] = self.deadline
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)
        self.ctx["now_ms"] -= 30_000
        self.evidence["writer_instance_id"] = "new"
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)
        self.evidence["writer_instance_id"] = "writer"
        save(dict(row, program=dict(rules=["changed"])))
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)
        self.assertEqual(call.call_count, 1)

    def test_live_controlled_only_unallocated_scope_check(self):
        self.ctx.update(environment="live", operator=True)
        self.service["mode"] = "LIVE_CONTROLLED"
        grant = dict(principal="viewer", revoked=False, grant_generation=1, grant_id="grant",
                     expires_at_ms=self.deadline+1000, instruments=["BTC"],
                     principal_source=dict(strategies_by_task={"task":["A"]}))
        self.ctx["status"] = dict(status="OK", capital=dict(projection="DURABLE", grant=grant, allocations=[]))
        params = dict(action="contract_check", strategy_id="A", expires_at_ms=str(self.deadline), contract_kind="CONTINUOUS")
        plan, changes = self.build(params)
        self.assertEqual(changes["check"], "PLAN_ONLY")
        self.assertEqual(paper.submit(self.ctx, plan)["message"], "PLAN_ONLY")
        for fields in (dict(params, allocation_id="other"), dict(params, strategy_id="B"), self.input,
                       dict(action="paper_activate"), dict(action="paper_once", execution_id="once")):
            with self.assertRaises(ValueError):
                self.build(fields)
        grant["grant_generation"] += 1
        with self.assertRaises(ValueError):
            paper.revalidate(self.ctx, plan)
        self.ctx["call"].assert_not_called()
        self.bridge._control.assert_not_called()
