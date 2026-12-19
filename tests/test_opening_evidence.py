"""Only synthetic credentials-read responses. Never start or prepare a service."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release/runtime"))
import Myrmeon as cli


class OpeningEvidence(unittest.TestCase):
    def opening(self, rows, perp=False, comparison="MATCH", errors=None):
        values = dict(private_authentication=True, identity="sim", venue_can_trade=True,
                      account_type="USD_M" if perp else "SPOT", margin_mode="SINGLE_ASSET",
                      position_mode="ONE_WAY", positions=[], balances=rows)
        readings = {key: dict(status="OBSERVED", data=value) for key, value in values.items()}
        if errors:
            readings["balances"].update(status="PARTIAL", errors=errors)
        receipt = dict(account_id="fixture", credential_revision=7, binding_comparison=comparison,
                       local_live_sending_approval=False, readings=readings)
        original = deepcopy(receipt)
        with patch.object(cli, "native", return_value=receipt) as read:
            try:
                return cli.binance_opening(dict(account_id="fixture", revision=7), perp)
            finally:
                read.assert_called_once_with("myrmeon-control", "credentials", "read", "fixture")
                self.assertEqual(receipt, original)

    def test_unknown_or_unsupported_precision_does_not_drop_a_row(self):
        cash = dict(asset="USDT", free="12", locked="0")
        with self.assertRaisesRegex(ValueError, "DUST free=.*0.000000000123.*Maximum 8"):
            self.opening([cash, dict(asset="DUST", free="0.000000000123", locked="0")])
        with self.assertRaisesRegex(ValueError, "测试币"):
            self.opening([cash, dict(asset="测试币", free="1", locked="0")])
        with self.assertRaisesRegex(ValueError, "Duplicate Binance asset USDT"):
            self.opening([cash, cash])
        with self.assertRaisesRegex(ValueError, "row 2 locked MISSING"):
            self.opening([cash], errors=[dict(row_index=2, field="locked", reason="MISSING")])
        self.assertEqual(self.opening([cash, dict(asset="DUST", free="0.000000010000", locked="0")]),
                         {"DUST": "0.00000001", "USDT": "12"})

    def test_external_locks_or_unconfirmed_open_orders_require_reconciliation(self):
        with self.assertRaisesRegex(ValueError, "Existing Spot locks"):
            self.opening([dict(asset="USDT", free="12", locked="0.00000001")])
        data = dict(private_authentication=dict(status="OBSERVED"),
                    balances=dict(status="OBSERVED", data=dict(decimals=6, collateral_base_units="12340000")))
        with patch.object(cli, "initial_readings", return_value=data):
            for coverage, orders in [("PARTIAL", []), ("COMPLETE_OPEN_ORDERS", [{"id": "external"}])]:
                data["open_orders"] = dict(status="OBSERVED", coverage=coverage, data=orders)
                with self.assertRaisesRegex(ValueError, "Reconcile open orders"):
                    cli.initial_collateral({})
            data["open_orders"]["data"] = []
            self.assertEqual(cli.initial_collateral({}), "12.340000")

    def test_inconsistent_binding_never_reaches_balance_parsing(self):
        with self.assertRaisesRegex(ValueError, "account identity"):
            self.opening([{}], comparison="MISMATCH")

    def test_perpetual_fields_use_the_same_precision_guard(self):
        row = dict(asset="USDT", balance="3000", availableBalance="3000.000000001",
                   crossWalletBalance="3000", crossUnPnl="0")
        with self.assertRaisesRegex(ValueError, "USDT availableBalance=.*3000.000000001"):
            self.opening([row], perp=True)
        row["availableBalance"] = "2400"
        with self.assertRaisesRegex(ValueError, "margin exposure"):
            self.opening([row], perp=True)


if __name__ == "__main__":
    unittest.main()
