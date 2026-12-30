"""Synthetic native observation shapes. No catalogue, network or service access."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge


AT = 1_782_000_000_000_000_123


def observed(data, **meta):
    return dict(status="OBSERVED", observed_at_ns=AT, attempted_at_ns=AT,
                value=dict(status="OBSERVED", data=data, **meta))


def fixture(**segments):
    return dict(identity_comparison="MATCH", credential_revision=3, last_attempt_at_ns=AT,
                last_matched_at_ns=AT, segments=segments)


def prediction():
    return fixture(
        polygon_collateral=observed(dict(collateral_base_units="12000000", decimals=6)),
        positions=observed([dict(current_value="3.50")], coverage="COMPLETE_OPEN_POSITIONS"),
        open_orders=observed([dict(side="BUY", price="0.5", original_size="5", size_matched="1")],
                             coverage="COMPLETE_OPEN_ORDERS"))


class ObservationTests(unittest.TestCase):
    def test_refresh_forwards_only_known_private_read_reasons(self):
        for code in ("BINANCE_ACCESS_DENIED_2015", "CLOB_AUTH_REJECTED", "CLOB_AUTH_ACCESS_DENIED", "CLOB_AUTH_RATE_LIMITED",
                     "CLOB_AUTH_RESPONSE_UNAVAILABLE", "CLOB_SIGNER_KEY_NOT_LISTED",
                     "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED", "POLYMARKET_SIGNER_KEY_MISMATCH",
                     "POLYMARKET_WALLET_AUTHORITY_UNVERIFIED", "unexpected private text"):
            receipt = dict(account_id="demo", identity_comparison="UNOBSERVED", last_error=code,
                           readings={"private":"suppressed"})
            with patch.object(bridge, "_control", return_value=receipt):
                reply = bridge.accounts_refresh({"account":"demo"})
            expected = "ACCOUNT_IDENTITY_UNVERIFIED" if code.startswith("unexpected") else code
            self.assertEqual(reply, dict(ok=False, account="demo", error=expected))


    def test_missing_page_keeps_evidence_without_adding_it_to_cash(self):
        record = prediction()
        valid = bridge._project_observation(record)
        self.assertEqual(valid["summary"]["portfolio"], "15.50")
        self.assertEqual(valid["summary"]["available"], "10.0")
        position = record["segments"]["positions"]
        position.update(status="STALE", observed_at_ns=AT-1, error="MISSING_PAGE",
                        partial_at_ns=AT, partial_value=dict(status="PARTIAL", data=[dict(current_value="9")]))
        result = bridge._project_observation(record)
        self.assertEqual(result["positions"]["rows"][0]["current_value"], "9")
        self.assertEqual(result["positions"]["observed_at_ns"], AT)
        self.assertEqual(result["positions"]["last_complete_at_ns"], AT-1)
        position.pop("value")
        first = bridge._project_observation(record)
        self.assertIsNone(first["positions"]["last_complete_at_ns"])
        self.assertIsNone(first["summary"]["portfolio"])
        self.assertFalse(result["positions"]["complete"])
        self.assertIsNone(result["summary"]["portfolio"])
        self.assertIsNone(result["summary"]["positions_value"])
        record["segments"]["positions"] = observed([], coverage="COMPLETE_OPEN_POSITIONS")
        recovered = bridge._project_observation(record)
        self.assertTrue(recovered["positions"]["complete"])
        self.assertEqual(recovered["summary"]["positions_value"], "0")
        self.assertEqual(recovered["summary"]["portfolio"], "12.0")

    def test_old_missing_or_invalid_positions_are_not_zero(self):
        for part in (None, observed([]), dict(observed([],coverage="COMPLETE_OPEN_POSITIONS"),observed_at_ns=AT-1),
                     observed([{}], coverage="COMPLETE_OPEN_POSITIONS")):
            record = prediction()
            record["segments"]["positions"] = part or {}
            record["segments"].pop("open_orders")
            result = bridge._project_observation(record)["summary"]
            self.assertIsNone(result["portfolio"])
            self.assertIsNone(result["available"])
            self.assertIsNone(result["locked"])

    def test_usdm_uses_wallet_and_available_without_deriving_locked(self):
        for wallet, available in (("88.123456789", "96"), ("0", "0"), ("100", "45")):
            row = dict(asset="USDT", balance=wallet, availableBalance=available,
                       crossWalletBalance="22", crossUnPnl="-1.20")
            record = fixture(account_type=observed("USD_M"), balances=observed([row]))
            result = bridge._project_observation(record)
            self.assertEqual(result["summary"]["cash"], wallet)
            self.assertEqual(result["summary"]["available"], available)
            self.assertIsNone(result["summary"]["locked"])
            self.assertEqual(result["balances"]["assets"][0]["cross_pnl"], "-1.20")
            del row["availableBalance"]
            self.assertIsNone(bridge._project_observation(record)["summary"])

    def test_usdm_signed_quantity_and_wallet_are_independent_of_margin(self):
        record = fixture(account_type=observed("USD_M"),
                         balances=observed([dict(asset="USDT", balance="3000", availableBalance="2400",
                                                 crossWalletBalance="3000", crossUnPnl="-1.25")]),
                         positions=observed([dict(symbol="BTCUSDT", positionSide="BOTH", positionAmt="-0.01",
                                                  entryPrice="50000", markPrice="50125", unRealizedProfit="-1.25")]))
        result = bridge._project_observation(record)
        self.assertEqual(result["summary"]["cash"], "3000")
        self.assertEqual(result["summary"]["available"], "2400")
        self.assertIsNone(result["summary"]["locked"])
        self.assertTrue(result["positions"]["complete"])
        self.assertEqual(result["positions"]["rows"][0]["size"], "-0.01")
        self.assertEqual(result["positions"]["rows"][0]["unrealized_pnl"], "-1.25")

    def test_observed_quote_zero_differs_from_missing_and_stale(self):
        record = fixture(account_type=observed("SPOT"), balances=observed([dict(asset="USDT",free="0",locked="0")]))
        self.assertEqual(bridge._project_observation(record)["summary"]["cash"], "0")
        record["segments"]["balances"]["status"]="STALE"
        self.assertIsNone(bridge._project_observation(record)["summary"])
        record["segments"]["balances"]=observed([dict(asset="ETH", free="0.00000000012", locked="0")])
        result = bridge._project_observation(record)
        self.assertIsNone(result["summary"])
        self.assertEqual(result["balances"]["assets"][0]["free"], "0.00000000012")

    def test_mismatch_hides_foreign_readings_and_preserves_match_time(self):
        for comparison in ("MISMATCH", "UNOBSERVED"):
            record = dict(prediction(), identity_comparison=comparison, last_matched_at_ns=AT-1)
            view = bridge._project_observation(record)
            self.assertIsNone(view["summary"])
            self.assertIsNone(view["positions"])
            self.assertIsNone(view["collateral"])
            self.assertEqual(view["last_matched_at_ns"], AT-1)
            with patch.object(bridge, "_control", return_value=dict(account_id="a", identity_comparison=comparison)):
                self.assertFalse(bridge.accounts_refresh(dict(account="a"))["ok"])
