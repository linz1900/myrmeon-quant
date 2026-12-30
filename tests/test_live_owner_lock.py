"""Exercise the real OS lock without starting a trading process."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / folder) for folder in ("mcp", "release/runtime")]
import Myrmeon as cli
from myrmeon_mcp_ledger import file_lock


class OwnerLockTests(unittest.TestCase):
    def test_unconfirmed_control_reply_cannot_enter_restart_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp) / "live" / "owner-demo" / ("1" * 24)
            lane.mkdir(parents=True)
            for error in (subprocess.TimeoutExpired("status", 3), TimeoutError(),
                          ValueError("socket timed out"), ValueError("os error 10060"),
                          json.JSONDecodeError("bad reply", "", 0)):
                with patch.object(cli, "native", side_effect=error) as query, \
                        patch.object(cli, "document") as read, patch.object(cli.subprocess, "Popen") as launch:
                    with self.assertRaises(cli.RecoveryFault) as raised:
                        cli.resume_owner(lane)
                    self.assertEqual(raised.exception.code, "CONTROL_QUERY_UNVERIFIED" if
                                     isinstance(error, json.JSONDecodeError) else "CONTROL_QUERY_TIMEOUT")
                    self.assertFalse(raised.exception.context["submitted"])
                    query.assert_called_once()
                    read.assert_not_called()
                    launch.assert_not_called()
                    self.assertEqual(list(lane.iterdir()), [])

    def test_personal_recovery_holds_lock_through_status_and_every_poll(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve() / "live" / "owner-demo" / ("0" * 24)
            lane.mkdir(parents=True)
            cli.write(lane/"service.json", dict(domain=dict(risk_domain="demo")))
            names = {"journal","service","reader"}
            cli.write(lane/"supervisor-report.json",dict(pid=42,launch_id="current",state="READY",
                      components={name:dict(status="READY",writer_instance_id="fixture") for name in names}))
            def probe():
                return subprocess.check_output(
                    [sys.executable, "-B", __file__, "probe", str(lane.parent.parent/"demo.lock")],
                    text=True, timeout=10).strip()
            def status(*args, **kwargs):
                self.assertEqual(probe(), "busy")
                return dict(restore_epoch=3, stopped=control.call_count<2,writer_instance_id="fixture",
                            gateway_stopped=False,send_control="AUTHORIZED",auth_generation=1,gateway_auth_generation=1,economic_restore_complete=True)
            replies = iter(["WAITING_FOR_ACCOUNT_AND_JOURNAL", "READY"])
            def resume(_lane, operation, key, **kwargs):
                self.assertEqual(operation, "RESUME_ACCOUNT")
                self.assertEqual(probe(), "busy")
                return dict(state=next(replies))
            def components(*args, **kwargs):
                self.assertEqual(probe(), "busy")
                return names
            with patch.object(cli, "native", side_effect=status) as query, patch.object(
                    cli, "personal_control", side_effect=resume) as control, patch.object(
                    cli, "inspect_components", side_effect=components):
                cli.resume_personal_account(lane)
                self.assertEqual(query.call_count, 3)
                self.assertEqual(control.call_count, 2)
            self.assertEqual(probe(), "free")

    def test_personal_service_blocked_before_readers_preserves_diagnosis(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve() / "live" / "owner-demo" / ("0" * 24)
            lane.mkdir(parents=True)
            names = {"journal","service","reader","reader_route1"}
            report = lane/"supervisor-report.json"
            cli.write(lane/"launch.json", {})
            cli.write(lane/"service.json",dict(mode="LIVE", account_schema="myrmeon-account/2",domain=dict(venue="binance",product="SPOT",risk_domain="demo",spot_instruments=[{}]), account_policy=dict(schema="personal-policy/1"),
                      execution_risk=dict(manual_operator="private-operator")))
            cli.write(lane/"supervisor.json",dict(work_dir=str(lane),report_path=str(report),
                components={k:dict(config=str(lane/(k+".json")),program=str(cli.component_program(k))) for k in names}))
            cli.write(lane/"service-status.recovery.json",dict(current_epoch=2,writer_instance_id="fixture",
                      witness_differences=["VENUE_TAPE: missing"]))
            prior = subprocess.Popen([sys.executable, "-B", "-c", "pass"])
            prior.wait(timeout=10)
            previous = json.dumps(dict(pid=prior.pid, launch_id="previous", components={}))
            rows = dict(service=dict(status="BLOCKED",writer_instance_id="fixture"),journal=dict(status="READY"))
            def spawn(*args,**kwargs):
                report.write_text(json.dumps(dict(pid=42,launch_id="current",state="BLOCKED",components=rows)))
                return SimpleNamespace(pid=42,poll=lambda:None)
            def native(*args, **kwargs):
                if args[1:3]==("credentials","inspect-live"):
                    return dict(strategy_grants=[],manual_operator="private-operator",funding_source="desk-tickets",
                                required_components=["journal","service","reader"])
                if cli.document(report)["launch_id"]=="previous":
                    raise ValueError("owner exited")
                return dict(stopped=cli.document(report)["state"]!="READY",restore_epoch=2,writer_instance_id="fixture",
                            gateway_stopped=False,send_control="AUTHORIZED",auth_generation=1,gateway_auth_generation=1,economic_restore_complete=True)
            with patch.object(cli, "native", native), patch.object(cli.subprocess,"Popen",spawn), patch.object(
                    cli, "_recovery_database",return_value=dict(target={})), patch.object(
                    cli,"personal_control",return_value=dict(state="VENUE_RECONCILIATION_REQUIRED")) as control:
                for extra in (None,"reader","unknown"):
                    report.write_text(previous)
                    if extra:
                        rows[extra] = dict(status="READY")
                    with self.assertRaises(cli.RecoveryFault) as error:
                        cli.resume_personal_account(lane)
                    if extra:
                        self.assertEqual(error.exception.code, "RECOVERY_SERVICE_BLOCKED")
                        del rows[extra]
                    else:
                        self.assertEqual(error.exception.code, "RECOVERY_VENUE_EVIDENCE_REQUIRED")
                        self.assertEqual(error.exception.context["missing_evidence"], ["VENUE_TAPE"])
                    self.assertEqual(cli.supervisor_phase(lane,42,expected=names,launch_id="current"),"BLOCKED")
                control.assert_called_once()
                control.reset_mock()
                control.return_value = dict(state="READY")
                report.write_text(previous)
                def readers_ready(_):
                    control.assert_called_once()
                    ready = {name:dict(status="READY") for name in names}
                    ready["service"]["writer_instance_id"] = "fixture"
                    report.write_text(json.dumps(dict(pid=42,launch_id="current",state="READY",components=ready)))
                with patch.object(cli.time,"sleep",side_effect=readers_ready) as wait:
                    cli.resume_personal_account(lane)
                    wait.assert_called_once()

    def test_service_ready_waits_for_same_launch_readers_without_resubmission(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve() / "live" / "owner-demo" / ("0" * 24)
            lane.mkdir(parents=True)
            cli.write(lane/"service.json", dict(domain=dict(risk_domain="demo")))
            path = lane/"supervisor-report.json"
            names = {"journal","service","reader","reader_route1"}
            def save(state, rows, launch="current", pid=42, writer="fixture"):
                components = {name:dict(status="READY") for name in rows}
                components["service"].update(writer_instance_id=writer,
                                             status="BLOCKED" if state=="BLOCKED" else "READY")
                path.write_text(json.dumps(dict(pid=pid,launch_id=launch,state=state,components=components)))
            save("BLOCKED",{"journal","service"})
            state = dict(stopped=True,restore_epoch=2,writer_instance_id="fixture",auth_generation=1,gateway_auth_generation=1,gateway_stopped=False)
            with patch.object(cli,"native",return_value=state), patch.object(
                    cli,"inspect_components",return_value=names), patch.object(
                    cli,"personal_control",return_value=dict(state="READY")) as resume, patch.object(
                    cli.subprocess,"Popen") as spawn:
                def progress(_):
                    resume.assert_called_once()
                    save("READY",names)
                    state.update(stopped=False,send_control="AUTHORIZED",economic_restore_complete=True)
                with patch.object(cli.time,"sleep",side_effect=progress) as wait:
                    cli.resume_personal_account(lane)
                    wait.assert_called_once()
                state.update(stopped=False,send_control="AUTHORIZED",economic_restore_complete=True)
                for args in [("READY",names-{"reader"}),("READY",names-{"reader_route1"}),
                             ("READY",names,"current",42,"stale")]:
                    save(*args)
                    with self.assertRaises(cli.RecoveryFault) as fault:
                        cli.resume_personal_account(lane)
                    self.assertEqual(fault.exception.code,"RECOVERY_READERS_NOT_READY")
                for launch,pid in [("new",42),("current",43)]:
                    save("BLOCKED",{"journal","service"})
                    with patch.object(cli.time,"sleep",side_effect=lambda _: save("READY",names,launch,pid)), self.assertRaises(cli.RecoveryFault):
                        cli.resume_personal_account(lane)
                save("BLOCKED",{"journal","service"})
                with patch.object(cli.time,"monotonic",return_value=0) as clock, patch.object(
                        cli.time,"sleep",side_effect=lambda _: setattr(clock,"return_value",36)), self.assertRaises(cli.RecoveryFault):
                    cli.resume_personal_account(lane)
                resume.assert_called_once()
                spawn.assert_not_called()

    def test_stop_or_changed_status_after_reader_start_cannot_report_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve()/"live"/"owner-demo"/("0"*24)
            lane.mkdir(parents=True)
            cli.write(lane/"service.json",dict(domain=dict(risk_domain="demo")))
            path = lane/"supervisor-report.json"
            names = {"journal","service","reader"}
            def report(state, **kwargs):
                rows = {name:dict(status="READY",writer_instance_id="fixture") for name in names}
                path.write_text(json.dumps(dict(pid=42,launch_id="current",state=state,components=rows,**kwargs)))
            ready = dict(stopped=False,restore_epoch=3,writer_instance_id="fixture",auth_generation=2,
                         send_control="AUTHORIZED",gateway_stopped=False,gateway_auth_generation=2,economic_restore_complete=True)
            with patch.object(cli,"inspect_components",return_value=names), patch.object(
                    cli,"personal_control",return_value=dict(state="READY")) as resume:
                for key,value in dict(stopped=True,gateway_stopped=True,restore_epoch=4,auth_generation=3,
                                      gateway_auth_generation=3,writer_instance_id="other",economic_restore_complete=False,send_control="STOP").items():
                    report("STARTING")
                    before = dict(ready,stopped=True)
                    with patch.object(cli,"native",side_effect=[before,before,{**ready,key:value}]), patch.object(
                            cli.time,"sleep",side_effect=lambda _: report("READY")), self.assertRaises(cli.RecoveryFault):
                        cli.resume_personal_account(lane)
                    resume.assert_called_once()
                    resume.reset_mock()
                for reason,code in [("RECOVERY_STOPPED_DURING_READER_START","RECOVERY_STOP_REMAINS_ACTIVE"),
                                    ("RECOVERY_STOP_EVIDENCE_UNAVAILABLE","RECOVERY_STOP_EVIDENCE_UNAVAILABLE"),
                                    ("REVIEWED_READER_CONFIGURATION_CHANGED","RECOVERY_READER_CONFIGURATION_CHANGED")]:
                    report("BLOCKED",reader_error=reason)
                    with patch.object(cli,"native",return_value=ready), patch.object(cli.time,"sleep") as wait, self.assertRaises(cli.RecoveryFault) as error:
                        cli.resume_personal_account(lane)
                    self.assertEqual(error.exception.code,code)
                    wait.assert_not_called()
                resume.assert_not_called()

    def test_legacy_status_needs_matching_service_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve()
            rows = {name:dict(status="READY") for name in ("journal","service","reader")}
            rows["service"].update(pid=98,writer_instance_id="original")
            cli.write(lane/"supervisor-report.json",dict(pid=42,launch_id="current",state="READY",components=rows))
            launch = (42,"current",set(rows))
            with self.assertRaises(cli.RecoveryFault):
                cli._await_personal_readers(lane,launch,None,0)
            cli.write(lane/"service-ready.json",rows["service"])
            cli._await_personal_readers(lane,launch,None,0)

    def test_resume_timeout_uses_remaining_budget_and_only_rechecks_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve()/"live"/"owner-demo"/("0"*24)
            lane.mkdir(parents=True)
            cli.write(lane/"service.json",dict(domain=dict(risk_domain="demo")))
            before = dict(stopped=True,restore_epoch=3,writer_instance_id="fixture",auth_generation=2)
            with patch.object(cli.time,"monotonic",return_value=105) as clock:
                def timeout(*args, **kwargs):
                    self.assertEqual(kwargs["timeout"],4)
                    clock.return_value=110
                    raise subprocess.TimeoutExpired("synthetic",4)
                with patch.object(cli,"native",side_effect=[before,before]) as status, patch.object(
                        cli,"personal_control",side_effect=timeout) as resume, self.assertRaises(cli.RecoveryFault):
                    cli._resume_personal_locked(lane,112)
                self.assertEqual(status.call_count,2)
                self.assertEqual(status.call_args.kwargs["timeout"],2)
                resume.assert_called_once()

    def test_connect_and_resume_reject_busy_owner_then_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            lane = root / "live" / "owner-demo" / ("0" * 24)
            lane.mkdir(parents=True)
            ticket = dict(kind="SINGLE_EXECUTION", execution_id="offline-1",
                          execution=dict(venue="binance", product="SPOT", base="ETH",
                                         quote="USDT", instrument="ETHUSDT"),
                          capital="100", max_order="100", max_position_notional="100",
                          fee_upper_bps=10, expires_at="2099-01-01T00:00:00Z",
                          order=dict(side="BUY", order_type="LIMIT", price="1000",
                                     quantity="0.01", time_in_force="GTC"))
            path = root / "ticket.json"
            path.write_text(json.dumps(ticket))
            args = SimpleNamespace(config_root=root, input=path, manual_operator=True,
                                   personal_desktop=True, account="demo")
            self.enterContext(patch.object(cli, "live_account", return_value={"account_id": "demo", "live_enabled": True}))
            connect = self.enterContext(patch.object(cli, "desktop_contract"))
            native = self.enterContext(patch.object(cli, "native"))
            with subprocess.Popen([sys.executable, "-B", __file__, str(root / "live/demo.lock")],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as owner:
                try:
                    self.assertEqual(owner.stdout.readline().strip(), "locked")
                    for method, arg in ((cli.connect_live, args), (cli.resume_owner, lane), (cli.resume_personal_account, lane)):
                        with self.assertRaisesRegex(ValueError, "ACCOUNT_BUSY"):
                            method(arg)
                    connect.assert_not_called()
                    native.assert_not_called()
                    self.assertEqual(list(lane.iterdir()), [])
                finally:
                    owner.communicate("release\n", timeout=10)
            cli.connect_live(args)
            cli.resume_owner(lane)
            connect.assert_called_once()
            native.assert_called_once()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "probe":
        with file_lock(Path(sys.argv[2]), wait=False) as acquired:
            print("free" if acquired else "busy")
    elif len(sys.argv) == 2 and sys.argv[1].endswith("demo.lock"):
        with file_lock(Path(sys.argv[1]), wait=False) as acquired:
            assert acquired
            print("locked", flush=True)
            sys.stdin.readline()
    else:
        unittest.main()
