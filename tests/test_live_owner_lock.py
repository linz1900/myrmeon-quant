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
                    for method, arg in ((cli.connect_live, args), (cli.resume_owner, lane)):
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
    if len(sys.argv) == 2 and sys.argv[1].endswith("demo.lock"):
        with file_lock(Path(sys.argv[1]), wait=False) as acquired:
            assert acquired
            print("locked", flush=True)
            sys.stdin.readline()
    else:
        unittest.main()
