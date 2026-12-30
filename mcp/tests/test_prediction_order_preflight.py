"""Replay rejects incompatible orders before opening or materializing any input."""
import unittest
from unittest.mock import Mock

from myrmeon_mcp_product import Product, BridgeError


class PredictionOrderPreflight(unittest.TestCase):
    def test_rejected_before_dataset_io(self):
        scope = {"product": "PREDICTION_CLAIM"}
        for action, filters, expected in (
            ("PLACE_NATIVE", {}, "REPLAY_ORDER_UNSUPPORTED"),
            ("BUY_FAK_BUDGET", {"qty_step": "0.01"}, "REPLAY_BUDGET_FILTER_UNSUPPORTED"),
            ("BUY_FAK_BUDGET", {"max_qty": "12"}, "REPLAY_BUDGET_FILTER_UNSUPPORTED"),
        ):
            with self.subTest(action=action, filters=filters):
                product = Mock()
                product.bridge.validate_manifest.return_value = {"ok": True}
                product._find.return_value = {"execution_scope": scope, **filters}
                request = {"manifest": {"mode_compat": ["BACKTEST"]}, "execution_scope": scope,
                           "program": {"rules": [{"action": {"kind": action}}]}}
                with self.assertRaises(BridgeError) as caught:
                    Product.experiment(product, {"target_id": "sim", "request": request})
                self.assertEqual(caught.exception.code, expected)
                product._catalog.assert_not_called()
                product._materialize.assert_not_called()
