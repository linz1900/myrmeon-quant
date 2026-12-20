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
                      components={name:dict(status="READY") for name in names}))
            def probe():
                return subprocess.check_output(
                    [sys.executable, "-B", __file__, "probe", str(lane.parent.parent/"demo.lock")],
                    text=True, timeout=10).strip()
            def status(*args, **kwargs):
                self.assertEqual(probe(), "busy")
                return dict(restore_epoch=3, stopped=True)
            replies = iter(["WAITING_FOR_ACCOUNT_AND_JOURNAL", "READY"])
            def resume(_lane, operation, key, **kwargs):
                self.assertEqual(operation, "RESUME_ACCOUNT")
                self.assertEqual(probe(), "busy")
                return dict(state=next(replies))
            def components(*args):
                self.assertEqual(probe(), "busy")
                return names
            with patch.object(cli, "native", side_effect=status) as query, patch.object(
                    cli, "personal_control", side_effect=resume) as control, patch.object(
                    cli, "inspect_components", side_effect=components):
                cli.resume_personal_account(lane)
                self.assertEqual(query.call_count, 2)
                self.assertEqual(control.call_count, 2)
            self.assertEqual(probe(), "free")

    def test_personal_service_blocked_before_readers_preserves_diagnosis(self):
        with tempfile.TemporaryDirectory() as tmp:
            lane = Path(tmp).resolve() / "live" / "owner-demo" / ("0" * 24)
            lane.mkdir(parents=True)
            names = {"journal","service","reader","reader_route1"}
            report = lane/"supervisor-report.json"
            cli.write(lane/"launch.json", {})
            cli.write(lane/"service.json",dict(domain=dict(risk_domain="demo",spot_instruments=[{}]),
                      execution_risk=dict(manual_operator="personal-order-v1")))
            cli.write(lane/"supervisor.json",dict(work_dir=str(lane),report_path=str(report),
                components={k:dict(config=str(lane/(k+".json")),program=str(cli.component_program(k))) for k in names}))
            cli.write(lane/"service-status.recovery.json",dict(current_epoch=2,writer_instance_id="fixture",
                      witness_differences=["VENUE_TAPE: missing"]))
            rows = dict(service=dict(status="BLOCKED",writer_instance_id="fixture"),journal=dict(status="READY"))
            def spawn(*args,**kwargs):
                report.write_text(json.dumps(dict(pid=42,launch_id="current",state="BLOCKED",components=rows)))
                return SimpleNamespace(pid=42,poll=lambda:None)
            def native(*args, **kwargs):
                if args[1:3]==("credentials","inspect-live"):
                    return dict(strategy_grants=[],manual_operator="personal-order-v1",funding_source="desk-tickets",
                                required_components=["journal","service","reader"])
                if cli.document(report)["launch_id"]=="previous":
                    raise ValueError("owner exited")
                return dict(stopped=True,restore_epoch=2,writer_instance_id="fixture")
            with patch.object(cli, "native", native), patch.object(cli.subprocess,"Popen",spawn), patch.object(
                    cli, "_recovery_database",return_value=dict(target={})), patch.object(
                    cli,"personal_control",return_value=dict(state="VENUE_RECONCILIATION_REQUIRED")) as control:
                for extra in (None,"reader","unknown"):
                    report.write_text(json.dumps(dict(launch_id="previous",components={})))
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
                report.write_text(json.dumps(dict(launch_id="previous",components={})))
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
            state = dict(stopped=True,restore_epoch=2,writer_instance_id="fixture")
            with patch.object(cli,"native",return_value=state), patch.object(
                    cli,"inspect_components",return_value=names), patch.object(
                    cli,"personal_control",return_value=dict(state="READY")) as resume, patch.object(
                    cli.subprocess,"Popen") as spawn:
                def progress(_):
                    resume.assert_called_once()
                    save("READY",names)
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
                with patch.object(cli.time,"monotonic",side_effect=[0,0,0,36]), self.assertRaises(cli.RecoveryFault):
                    cli.resume_personal_account(lane)
                resume.assert_called_once()
                spawn.assert_not_called()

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
            self.enterContext(patch.object(cli, "live_account", return_value={"account_id": "demo"}))
            connect = self.enterContext(patch.object(cli, "personal_connect"))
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
