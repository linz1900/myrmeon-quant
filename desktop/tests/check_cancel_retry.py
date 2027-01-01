"""Round trip a synthetic native account row and the exact renderer command through the bridge."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

DESKTOP = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DESKTOP / "bridge" / "tests"))
from test_account_orders import fixture


def check():
    with tempfile.TemporaryDirectory() as tmp:
        bridge, cli, lane, _ = fixture(Path(tmp).resolve())
        order = dict(id="a" * 64, _request_id="ticket", instrument="outcome-A", side="BUY",
                     quantity="10", filled="3", price="0.5", state="PARTIALLY_FILLED",
                     revision="b" * 64, cancelable=True, cancel_state="CANCEL_REFUSED_OPEN",
                     liability="PARTIAL_AND_RESERVED", reserved_cash="3.5", reserved_fee="0.14", released="0")
        request = dict(request_id="ticket", order_id=order["id"], state=order["state"], available_actions=["CANCEL"])
        cli.personal_control.return_value = dict(status="OK", complete=True, revision="test",
            scope=dict(account="demo", writer_instance_id="private"), orders=[order], requests=[request], unverified=[])
        page = bridge.activity("demo")
        cli.personal_control.reset_mock()
        result = subprocess.run(["node", "tests/check_cancel_retry.mjs"], cwd=DESKTOP,
                                input=json.dumps(page).encode(), stdout=subprocess.PIPE, check=True)
        command = json.loads(result.stdout)
        assert command == dict(account="demo", request_id="ticket", operation="CANCEL",
                               order=order["id"], order_revision=order["revision"])
        cli.personal_control.return_value = dict(status="OK", actions=[], order="PARTIALLY_FILLED")
        bridge.manage(command)
        cli.personal_control.assert_called_once_with(lane, "CANCEL", "ticket",
                                                    order=order["id"], order_revision=order["revision"])
        print("PASS verified remainder, fresh review, one confirmation, original request and revised order binding")


if __name__ == "__main__":
    check()
