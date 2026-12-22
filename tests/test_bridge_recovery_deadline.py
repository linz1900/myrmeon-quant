"""Synthetic bridge-to-CLI recovery with real file locks and no native processes."""
import subprocess
import sys
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / p) for p in ("desktop/bridge", "mcp", "release/runtime")]
import Myrmeon as cli
from operator_live import PersonalOperator


class RecoveryDeadline(unittest.TestCase):
    def setUp(self):
        tmp = self.enterContext(tempfile.TemporaryDirectory())
        root = Path(tmp).resolve()
        self.op = PersonalOperator(root, root/"program")
        self.enterContext(patch.object(self.op, "cli", return_value=cli))
        self.clock = self.enterContext(patch.object(cli.time, "monotonic", return_value=0))
        self.enterContext(patch.object(cli, "native", side_effect=self.native))
        self.launch = self.enterContext(patch.object(cli.subprocess, "Popen", side_effect=AssertionError))
        self.lane = self.op.root/"live"/"owner-demo"/("a"*24)
        self.lane.mkdir(parents=True)
        self.service = dict(mode="LIVE",account_schema="myrmeon-account/2",execution_authorizations=[],domain=dict(account="demo",venue="binance",product="SPOT",instrument="ETHUSDT",risk_domain="demo"),
                            venue=dict(credential_revision=1),account_policy=dict(schema="personal-policy/1"),execution_risk=dict(manual_operator="private-operator"))
        cli.write(self.lane/"service.json",self.service)
        for name in ("reader","control","supervisor","journal","launch"):
            cli.write(self.lane/(name+".json"),{})
        self.names = ["journal","service","reader"]
        cli.write(self.lane/"supervisor-report.json",dict(pid=42,launch_id="current",state="READY",
                  components={k:dict(status="READY",writer_instance_id="fixture") for k in self.names}))
        digest = cli._desk_digest(self.service)
        self.account = dict(account_id="demo",revision=1,live_enabled=True,venue="binance",product="SPOT",
                            registered_revision=1,registered_risk_domain="demo",service_config=str(self.lane/"service.json"),
                            approved_lane_sha256=digest,registered_lane_sha256=digest)
        self.resumes = []
        self.status_calls = []
        self.lookups = []
        # Model a slow supervisor reconnect without scanning historical directories.
        resume = cli._resume_owner_locked
        def reconnect(*args, **kwargs):
            result = resume(*args, **kwargs)
            self.clock.return_value += 88
            return result
        self.enterContext(patch.object(cli,"_resume_owner_locked",side_effect=reconnect))

    def native(self,name,*args,timeout,request=None):
        self.assertLessEqual(self.clock.return_value+timeout,112.0001)
        if args == ("credentials","status"):
            self.assertEqual(timeout,10)
            self.clock.return_value += 9.9
            return dict(accounts=[self.account])
        if args == ("credentials","inspect-binding"):
            self.lookups.append(timeout)
            self.fail("must not inspect legacy bindings")
        if args == ("credentials","inspect-live"):
            return dict(manual_operator="private-operator",strategy_grants=[],funding_source="desk-tickets",
                        required_components=self.names)
        if args[-1]=="status":
            self.status_calls.append(timeout)
            return dict(stopped=not self.resumes,auth_generation=1,gateway_auth_generation=1,restore_epoch=3,
                        gateway_stopped=False,economic_restore_complete=True,writer_instance_id="fixture",
                        send_control="AUTHORIZED")
        self.assertEqual(args[3],"personal-order")
        row = cli.document(Path(args[-1]))
        self.assertEqual(row["operation"],"RESUME_ACCOUNT")
        self.resumes.append(timeout)
        return dict(status="OK",request_id=row["request_id"],state="READY")

    def test_old_bindings_never_override_missing_registration(self):
        for i in range(3):
            folder = self.lane.parent/(str(i)*24)
            folder.mkdir()
            cli.write(folder/"service.json",{})
        with patch.dict(self.account, service_config=None), self.assertRaises(ValueError):
            self.op.manage(dict(id="demo",operation="RESUME_ACCOUNT"))
        self.assertFalse(self.lookups)
        self.assertFalse(self.resumes)
        self.launch.assert_not_called()

    def test_slow_catalogue_returns_safe_read_only_timeout(self):
        def slow(name, *args, **kwargs):
            self.assertEqual(args, ("credentials","status"))
            self.clock.return_value += kwargs["timeout"]
            raise subprocess.TimeoutExpired(["private-path", "status"], kwargs["timeout"])

        with patch.object(cli, "native", side_effect=slow), self.assertRaises(cli.RecoveryFault) as raised:
            self.op.manage(dict(id="demo", operation="RESUME_ACCOUNT"))
        self.assertEqual(raised.exception.code, "CONTROL_QUERY_TIMEOUT")
        self.assertNotIn("private-path", raised.exception.detail)
        self.assertFalse(raised.exception.context["submitted"])
        self.assertTrue(raised.exception.context["retryable"])
        self.assertFalse(self.resumes)
        self.launch.assert_not_called()

    def test_account_recovery_reserves_time_for_final_status(self):
        folder = self.lane.parent/("1"*24)
        folder.mkdir()
        cli.write(folder/"service.json",{})
        result = self.op.manage(dict(id="demo",operation="RESUME_ACCOUNT"))
        self.assertEqual(result["status"],"OK")
        self.assertEqual(len(self.resumes),1)
        self.assertAlmostEqual(self.resumes[0],11.1)
        self.assertEqual(self.status_calls,[3,3,3])

    def test_lost_resume_reply_uses_read_only_reserve_once(self):
        folder = self.lane.parent/("1"*24)
        folder.mkdir()
        cli.write(folder/"service.json",{})
        def lost_reply(name,*args,**kwargs):
            result = self.native(name,*args,**kwargs)
            if "personal-order" in args:
                self.clock.return_value += kwargs["timeout"]
                raise subprocess.TimeoutExpired("fixture",kwargs["timeout"])
            return result
        with patch.object(cli,"native",side_effect=lost_reply), self.assertRaises(cli.RecoveryFault):
            self.op.manage(dict(id="demo",operation="RESUME_ACCOUNT"))
        self.assertEqual(len(self.resumes),1)
        self.assertEqual(self.clock.return_value,109)
        self.assertEqual(self.status_calls,[3,3,3])
        self.launch.assert_not_called()

    def test_activation_receipt_cannot_reactivate_account(self):
        folder = self.op.root/"manual-contracts"
        folder.mkdir()
        identity = "f"*32
        intent = dict(kind="activation")
        cli.write(self.lane/"live-review.json",dict(lane=dict(lane_sha256="fixture")))
        digest = cli.personal_fingerprint(self.lane,["personal-account/1","fixture",True,intent])
        cli.write(folder/(identity+".json"),intent)
        cli.write(folder/(identity+".review.json"),dict(strategy="personal-account",review=digest,
                  lane=self.lane.relative_to(self.op.root).as_posix()))
        cli.write(folder/(identity+".submitted.json"),dict(review_sha256=digest))
        # Even an exact account-id collision must not turn a receipt into an account command.
        with patch.dict(self.account, account_id=identity), self.assertRaisesRegex(ValueError,"registered account"):
            self.op.manage(dict(id=identity,operation="RESUME_OWNER"))
        self.assertEqual(self.clock.return_value, 0)
        self.assertFalse(self.resumes)
        self.launch.assert_not_called()


if __name__=="__main__":
    unittest.main()
