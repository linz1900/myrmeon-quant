"""Exercise the React list with real bridge projections of synthetic local records."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

DESKTOP = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DESKTOP / "bridge" / "tests"))
from test_account_orders import fixture, native_page, original_status, submission
from test_contract_ledger import history_page


def project():
    with tempfile.TemporaryDirectory() as tmp:
        bridge, cli, lane, folder = fixture(Path(tmp).resolve())
        submission(folder, lane, "b"*32, initial=True)
        submission(folder, lane, "c"*32, generation=2)
        cli.personal_control.return_value = native_page()
        projected = bridge.activity("demo")
        strategy = projected["orders"][0]
        for i, name in enumerate(("Momentum", "manual"), 2):
            owner = dict(strategy["_capital_owner"], strategy_id=name, generation=i, contract_id=f"original-{i}")
            projected["orders"].append(dict(strategy, id=str(i+1)*64, _strategy_id=name,
                                            created_logical_ns=str(1797868400000000000-i*10000000000),
                                            _capital_owner=owner, _activity_rank=i))
        for i, symbol in enumerate(("SOLUSDT", "BNBUSDT", "XRPUSDT")):
            projected["orders"].append(dict(id=f"other-{i}", instrument=symbol,
                                            created_logical_ns=str(1797868100000000000-i*10000000000),
                                            price=("120", "600", "2")[i], side="BUY", filled_qty="0", qty="10"))
        projected["orders"][-3].update(attribution="EXTERNAL", _strategy_id="Momentum")
        status = original_status(bridge, cli, lane, "b"*32, strategy)
        history = {section + str(offset): history_page(bridge, cli, lane, section, offset)
                   for section, offset in (("orders", 0), ("fills", 0), ("decisions", 0), ("decisions", 25))}
        return dict(activity=projected, receipts=bridge.submitted(), reply=status, journal=history)


if __name__ == "__main__":
    subprocess.run(["node", "tests/check_account_orders.mjs"], cwd=DESKTOP,
                   input=json.dumps(project()).encode(), check=True)
