"""Synthetic account activity through the real desktop bridge and React renderer."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

DESKTOP = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DESKTOP / "bridge" / "tests"))
from test_account_orders import fixture, native_page


def project():
    with tempfile.TemporaryDirectory() as tmp:
        bridge, cli, _, _ = fixture(Path(tmp).resolve())
        page = native_page()
        for order, tif, state, filled, hold in zip(
            page["orders"], ("FAK", "FOK"), ("PARTIALLY_FILLED", "PROVEN_NOT_SENT"),
            ("3", "0"), ("8", "0"), strict=True,
        ):
            order.update(instrument="outcome", side="BUY", price="0.5", quantity=None,
                         filled=filled, reserved_cash=hold, budget_asset="pUSD", state=state,
                         time_in_force=tif, cancelable=False,
                         buy_budget=dict(total_pusd="10.123456", max_principal_pusd="10"))
        page["requests"][0].update(state="PROVEN_NOT_SENT", available_actions=[])
        cli.personal_control.return_value = page
        return bridge.activity("demo")


if __name__ == "__main__":
    subprocess.run(["node", "tests/check_order_budget.mjs"], cwd=DESKTOP,
                   input=json.dumps(project()).encode(), check=True)
