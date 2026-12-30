"""Synthetic stopped SimVenue logs for the PAPER purchase and resumed sale witnesses."""
from hashlib import sha256
import json
from pathlib import Path
import tempfile
import unittest

from paper_inflight_journal import _check_fee_observations
from paper_pause_witness import prepare_witness


ZERO = "0" * 64
MODEL = "myrmeon-sim-continuous-depth/1"
SCOPE = dict(venue="binance-spot", account="paper", product="SPOT", instrument="BTCUSDT")


def encode(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()


def chain(rows):
    digests = [ZERO]
    lines = []
    for index, row in enumerate(rows, 1):
        record = dict(sequence=index, prev=digests[-1], payload=row)
        digests.append(sha256(encode(record)).hexdigest())
        lines.append(encode(dict(record, digest=digests[-1])) + b"\n")
    return b"".join(lines), digests


def buy(index):
    return dict(liquidity_model=MODEL, instrument="BTCUSDT", at_ns=100 + index,
                side="BUY", qty="1", price="101", gross_quote="101", fee="0", fee_asset="USDT",
                client_order_id=f"c{index}", venue_order_id=f"v{index}", native_trade_id=f"t{index}")


def sale():
    return dict(buy(3), side="SELL", price="100.5", gross_quote="100.5")


class PaperWitnessTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.lane = Path(tmp.name).resolve()
        self.tape = self.lane / "venue-tape.jsonl"
        self.history = self.lane / "venue-tape.jsonl.market-journal"
        venue = dict(SCOPE, base="BTC", quote="USDT", fee_bps=0, timeline="paper",
                     bind="127.0.0.1:10001", tape_path=str(self.tape))
        service = dict(mode="PAPER", timeline="paper", bind="127.0.0.1:10002",
                       domain=dict(SCOPE, risk_domain="test"), venue=dict(addr=venue["bind"]),
                       balances=dict(BTC="0", USDT="500"), base="BTC", quote="USDT", fee_bps=0,
                       recovery=dict(ordinary_paper_restart=True, venue_tape=str(self.tape)))
        control = dict(mode="PAPER", timeline="paper", control_addr=service["bind"])
        for name, config in (("service", service), ("control", control), ("venue", venue)):
            (self.lane / (name + ".json")).write_bytes(encode(config))

    def logs(self, trades):
        tape, digests = chain(trades)
        self.tape.write_bytes(tape)
        rows = [dict(SCOPE, kind="BASELINE", model=MODEL, trade_prefix=0, trade_digest=ZERO),
                dict(kind="MARKET", instrument="BTCUSDT", trade_prefix=0, trade_digest=ZERO)]
        for n, trade in enumerate(trades, 1):
            fields = {k: v for k, v in trade.items() if k not in ("liquidity_model", "at_ns", "side")}
            report = dict(fields, schema="myrmeon-venue-report/1", kind="FILLED", provenance="sim-venue",
                          venue="binance-spot", account="paper", time=dict(timeline="paper", ticks_ns=trade["at_ns"]))
            anchor = dict(trade_prefix=n, trade_digest=digests[n])
            rows.append(dict(anchor, kind="TERMINAL", product="SPOT", cumulative_qty=trade["qty"], report=report))
            rows.append(dict(anchor, kind="MARKET", instrument="BTCUSDT"))
        self.history.write_bytes(chain(rows)[0])
        return rows

    def reject(self, **kwargs):
        with self.assertRaises(ValueError):
            prepare_witness(self.lane, **kwargs)
        self.assertFalse(list(self.lane.glob("pause-account-*.json")))

    def test_empty_tape_needs_paired_fixture_and_complete_market_history(self):
        rows = self.logs([])
        self.reject(expected_buys=0)
        (self.lane / "fixture-pair-watch").touch()
        self.history.write_bytes(chain(rows[:1])[0])
        self.reject(expected_buys=0)
        self.logs([buy(1)])
        self.reject(expected_buys=0)
        self.tape.write_bytes(b"")
        self.reject(expected_buys=0)
        self.logs([])
        self.tape.unlink()
        with self.assertRaises(FileNotFoundError):
            prepare_witness(self.lane, expected_buys=0)
        self.logs([])
        _, statement = prepare_witness(self.lane, expected_buys=0)
        self.assertEqual(statement["balances"], [dict(asset="BTC", free="0", locked="0"),
                                                dict(asset="USDT", free="500", locked="0")])

    def test_one_order_default(self):
        self.logs([buy(1)])
        self.reject(expected_buys=2)
        _, statement = prepare_witness(self.lane)
        self.assertEqual(statement["balances"], [dict(asset="BTC", free="1", locked="0"),
                                                 dict(asset="USDT", free="399", locked="0")])

    def test_two_order_opt_in_and_pin(self):
        self.logs([buy(1), buy(2)])
        self.reject()
        for invalid in (True, 2.0, "2", 0, 3):
            self.reject(expected_buys=invalid)
        config, statement = prepare_witness(self.lane, expected_buys=2)
        self.assertEqual(statement["balances"], [dict(asset="BTC", free="2", locked="0"),
                                                 dict(asset="USDT", free="298", locked="0")])
        recovery = config["recovery"]
        raw = Path(recovery["account_witness"]).read_bytes()
        self.assertEqual(raw, encode(statement) + b"\n")
        self.assertEqual(sha256(raw).hexdigest(), recovery["account_witness_sha256"])

    def test_two_target_orders_require_both_exact_executions_before_sale(self):
        first = dict(buy(2), qty="0.4", gross_quote="40.4")
        second = dict(buy(3), qty="0.6", gross_quote="60.6")
        close = dict(buy(4), side="SELL", price="100.5", gross_quote="100.5")
        for pair in ([second, first], [first], [first, dict(second, client_order_id="c2")],
                     [first, dict(second, native_trade_id="t2")],
                     [dict(first, qty="0.5", gross_quote="50.5"), dict(second, qty="0.5", gross_quote="50.5")]):
            self.logs([buy(1), *pair, close])
            self.reject(expected_buys=3, resumed_sale=True)
        rows = self.logs([buy(1), first, second, close])
        for idx in (4, 6):
            self.history.write_bytes(chain(rows[:idx] + rows[idx+1:])[0])
            self.reject(expected_buys=3, resumed_sale=True)
        self.logs([buy(1), first, second])
        _, before = prepare_witness(self.lane, expected_buys=3)
        self.assertEqual(before["balances"], [dict(asset="BTC", free="2", locked="0"),
                                              dict(asset="USDT", free="298", locked="0")])
        self.logs([buy(1), first, second, close])
        _, after = prepare_witness(self.lane, expected_buys=3, resumed_sale=True)
        self.assertEqual(after["balances"], [dict(asset="BTC", free="1", locked="0"),
                                             dict(asset="USDT", free="398.5", locked="0")])

    def test_two_native_fills_require_one_terminal_and_exact_order_identity(self):
        first = dict(buy(2), qty="0.2", gross_quote="20.2")
        last = dict(first, native_trade_id="t3", at_ns=103)
        second = dict(buy(4), qty="0.6", gross_quote="60.6")
        close = dict(buy(5), side="SELL", price="100.5", gross_quote="100.5")

        def logs(final=last, sale=False):
            rows = self.logs([buy(1), first, final, second] + ([close] if sale else []))
            # A single FILLED terminal follows both trades of the 0.4 order.
            rows = rows[:4] + rows[6:]
            rows[4]["cumulative_qty"] = "0.4"
            self.history.write_bytes(chain(rows)[0])
            return rows

        logs()
        self.reject(expected_buys=3)
        (self.lane / "fixture-partial").touch()
        for changed in (dict(last, native_trade_id="t2"), dict(last, client_order_id="c4"),
                        dict(last, venue_order_id="v4"), dict(last, fee="0.1")):
            logs(changed)
            self.reject(expected_buys=3)
        self.logs([buy(1), first, last, second])
        self.reject(expected_buys=3)
        rows = logs()
        terminal = rows[4]
        for changed in (dict(terminal, cumulative_qty="0.2"), dict(terminal, trade_prefix=2),
                        dict(terminal, report=dict(terminal["report"], native_trade_id="t2"))):
            self.history.write_bytes(chain(rows[:4] + [changed] + rows[5:])[0])
            self.reject(expected_buys=3)
        logs()
        _, before = prepare_witness(self.lane, expected_buys=3)
        self.assertEqual(before["balances"], [dict(asset="BTC", free="2", locked="0"),
                                              dict(asset="USDT", free="298", locked="0")])
        logs(sale=True)
        _, after = prepare_witness(self.lane, expected_buys=3, resumed_sale=True)
        self.assertEqual(after["balances"], [dict(asset="BTC", free="1", locked="0"),
                                             dict(asset="USDT", free="398.5", locked="0")])

    def test_stopped_sibling_requires_a_separate_exact_single_trade_profile(self):
        sibling = dict(buy(1), native_trade_id="binance-spott1", fee="0.101")
        self.logs([sibling])
        self.reject(stopped_sibling=True)
        for name in ("service", "venue"):
            path = self.lane / (name + ".json")
            path.write_bytes(encode(dict(json.loads(path.read_bytes()), fee_bps=10)))
        (self.lane / "fixture-partial").touch()
        (self.lane / "fixture-fee-confirmation").touch()
        self.reject(stopped_sibling=True)
        marker = self.lane / "fixture-sibling-pending"
        marker.write_bytes(b"between")
        self.reject(stopped_sibling=True)
        marker.write_bytes(b"solo")
        self.reject()
        self.reject(stopped_sibling=True, expected_buys=3)
        for bad in (dict(sibling, fee="0.1"), dict(sibling, native_trade_id="binance-spott2")):
            self.logs([bad])
            self.reject(stopped_sibling=True)
        self.logs([sibling])
        _, statement = prepare_witness(self.lane, stopped_sibling=True)
        self.assertEqual(statement["settlements"], [])
        self.assertEqual(statement["balances"], [dict(asset="BTC", free="1", locked="0"),
                                                 dict(asset="USDT", free="398.899", locked="0")])

    def test_late_quote_fee_confirms_one_charge_across_restarts(self):
        sibling = dict(buy(1), native_trade_id="binance-spott1", fee="0.101")
        first = dict(buy(2), qty="0.2", gross_quote="20.2", native_trade_id="binance-spott2", fee="0.0202")
        last = dict(first, native_trade_id="binance-spott3")
        second = dict(buy(4), qty="0.6", gross_quote="60.6", native_trade_id="binance-spott4", fee="0.0606")
        close = dict(buy(5), side="SELL", price="100.5", gross_quote="100.5",
                     native_trade_id="binance-spott5", fee="0.1005")
        buys = [sibling, first, last, second]

        def logs(trades):
            rows = self.logs(trades)
            rows = rows[:4] + rows[6:]
            rows[4]["cumulative_qty"] = "0.4"
            self.history.write_bytes(chain(rows)[0])
            return rows

        (self.lane / "fixture-partial").touch()
        (self.lane / "fixture-fee-confirmation").touch()
        logs(buys)
        self.reject(expected_buys=3)
        for name in ("service", "venue"):
            path = self.lane / (name + ".json")
            path.write_bytes(encode(dict(json.loads(path.read_bytes()), fee_bps=10)))
        for index in range(5):
            trades = buys + [close]
            trades[index] = dict(trades[index], fee="0")
            logs(trades)
            self.reject(expected_buys=3, resumed_sale=True)
        logs([sibling, last, first, second])
        self.reject(expected_buys=3)
        rows = logs(buys)
        rows[4]["report"]["fee"] = "0.0404"
        self.history.write_bytes(chain(rows)[0])
        self.reject(expected_buys=3)
        logs(buys)
        _, before = prepare_witness(self.lane, expected_buys=3)
        _, retry = prepare_witness(self.lane, previous_cutoff=before["cutoff_ns"], expected_buys=3)
        logs(buys + [close])
        _, after = prepare_witness(self.lane, expected_buys=3, resumed_sale=True, previous_cutoff=retry["cutoff_ns"])
        fee = dict(kind="TRADE_FEE", id="late-fee-t3", at_ns=102, amount="-0.0202", asset="USDT",
                   instrument="BTCUSDT", strategy="example-paper", client_order_id="c2", venue_order_id="v2",
                   native_trade_id="binance-spott3")
        for statement, base, cash in ((before, "2", "297.798"), (retry, "2", "297.798"), (after, "1", "398.1975")):
            self.assertEqual(statement["settlements"], [fee, fee])
            self.assertEqual(statement["balances"], [dict(asset="BTC", free=base, locked="0"),
                                                     dict(asset="USDT", free=cash, locked="0")])

        def observed(epoch, **payload):
            return dict(type="RECOVERY_OBSERVED", order_ref=None, fill_ref=None, stream_epoch=epoch, payload=payload)

        confirmation = observed(2, disposition="ACCOUNT_SETTLEMENT", settlement=fee, account="paper",
                                cutoff_ns=before["cutoff_ns"])
        account = observed(2, disposition="ACCOUNT_DIFFERENCES", witness=before, differences=[])
        restored = observed(3, disposition="ACCOUNT_DIFFERENCES", witness=retry, differences=[])
        groups = [[sibling], [first, last], [second]]
        _check_fee_observations([confirmation, account, restored], groups, "paper", 3)
        for events in ([account, restored], [confirmation, account, confirmation, restored],
                       [confirmation, account, dict(account, stream_epoch=3)],
                       [confirmation, account, dict(restored, payload=dict(restored["payload"], differences=["fee"]))]):
            with self.assertRaises(AssertionError):
                _check_fee_observations(events, groups, "paper", 3)

    def test_shared_resumed_sale_opt_in_and_pin(self):
        self.logs([buy(1), buy(2), sale()])
        self.reject()
        self.reject(expected_buys=2)
        self.reject(resumed_sale=True)
        for invalid in (1, 0, None, "true"):
            self.reject(expected_buys=2, resumed_sale=invalid)
        config, statement = prepare_witness(self.lane, expected_buys=2, resumed_sale=True)
        self.assertEqual(statement["balances"], [dict(asset="BTC", free="1", locked="0"),
                                                 dict(asset="USDT", free="398.5", locked="0")])
        recovery = config["recovery"]
        raw = Path(recovery["account_witness"]).read_bytes()
        self.assertEqual(raw, encode(statement) + b"\n")
        self.assertEqual(sha256(raw).hexdigest(), recovery["account_witness_sha256"])

    def test_resumed_sale_requires_exact_sequence(self):
        for trades in ([buy(1), buy(2)], [buy(1), sale(), buy(2)], [buy(1), buy(2), buy(3)],
                       [buy(1), buy(2), sale(), buy(4)]):
            self.logs(trades)
            self.reject(expected_buys=2, resumed_sale=True)
        for change in (dict(price="100", gross_quote="100"), dict(gross_quote="101"), dict(qty="0.5"),
                       dict(fee="0.01"), dict(fee_asset="BTC"), dict(at_ns=10**25),
                       dict(client_order_id="c2"), dict(venue_order_id="v1"), dict(native_trade_id="t2")):
            with self.subTest(change=change):
                self.logs([buy(1), buy(2), dict(sale(), **change)])
                self.reject(expected_buys=2, resumed_sale=True)

    def test_resumed_sale_requires_all_three_matching_terminals(self):
        rows = self.logs([buy(1), buy(2), sale()])
        for index in (2, 4, 6):
            with self.subTest(missing=index):
                self.history.write_bytes(chain(rows[:index] + rows[index + 1:])[0])
                self.reject(expected_buys=2, resumed_sale=True)
        for change in (dict(side="BUY"), dict(native_trade_id="t2"), dict(price="101"),
                       dict(fee="1"), dict(kind="PARTIALLY_FILLED")):
            with self.subTest(change=change):
                rows = self.logs([buy(1), buy(2), sale()])
                rows[6]["report"].update(change)
                self.history.write_bytes(chain(rows)[0])
                self.reject(expected_buys=2, resumed_sale=True)
        rows = self.logs([buy(1), buy(2), sale()])
        for history in (rows[:6], rows + [rows[6]], rows[:6] + [dict(rows[6], trade_digest=ZERO)]):
            self.history.write_bytes(chain(history)[0])
            self.reject(expected_buys=2, resumed_sale=True)

    def test_extra_fill(self):
        self.logs([buy(1), buy(2), buy(3)])
        self.reject(expected_buys=2)

    def test_rehashed_trades_with_matching_reports(self):
        for key in ("client_order_id", "venue_order_id", "native_trade_id"):
            with self.subTest(reused=key):
                self.logs([buy(1), dict(buy(2), **{key: buy(1)[key]})])
                self.reject(expected_buys=2)
        for change in (dict(side="SELL"), dict(price="102", gross_quote="102"), dict(qty="0.5"),
                       dict(gross_quote="100"), dict(fee="1"), dict(at_ns=0), dict(at_ns=10**25)):
            with self.subTest(change=change):
                self.logs([dict(buy(1), **change), buy(2)])
                self.reject(expected_buys=2)

    def test_rehashed_history_conflicts(self):
        for index, change in ((0, dict(account="other")), (1, dict(trade_prefix=1)),
                              (2, dict(trade_digest=ZERO)), (3, dict(trade_prefix=0)),
                              (4, dict(cumulative_qty="2")), (5, dict(trade_digest=ZERO))):
            with self.subTest(index=index):
                rows = self.logs([buy(1), buy(2)])
                rows[index].update(change)
                self.history.write_bytes(chain(rows)[0])
                self.reject(expected_buys=2)
        for change in (dict(side="SELL"), dict(provenance="external"),
                       dict(kind="CANCELLED"), dict(account="other"), dict(native_trade_id="t1"),
                       dict(time=dict(timeline="paper", ticks_ns=101)), dict(fee="1"), dict(price="102")):
            with self.subTest(change=change):
                rows = self.logs([buy(1), buy(2)])
                rows[4]["report"].update(change)
                self.history.write_bytes(chain(rows)[0])
                self.reject(expected_buys=2)
        rows = self.logs([buy(1), buy(2)])
        for history in (rows[:4], rows + [rows[4]]):
            self.history.write_bytes(chain(history)[0])
            self.reject(expected_buys=2)

    def test_rehashed_rollback_and_swapped_terminals(self):
        rows = self.logs([buy(1), buy(2)])
        rows[5] = rows[3]
        self.history.write_bytes(chain(rows)[0])
        self.reject(expected_buys=2)
        rows = self.logs([buy(1), buy(2)])
        rows[2]["report"], rows[4]["report"] = rows[4]["report"], rows[2]["report"]
        self.history.write_bytes(chain(rows)[0])
        self.reject(expected_buys=2)

    def test_broken_chains_and_torn_tails(self):
        for path in (self.tape, self.history):
            self.logs([buy(1), buy(2)])
            raw = path.read_bytes()
            for index in (0, -1):
                lines = raw.splitlines(keepends=True)
                row = json.loads(lines[index])
                row["digest"] = ZERO
                lines[index] = encode(row) + b"\n"
                path.write_bytes(b"".join(lines))
                self.reject(expected_buys=2)
            path.write_bytes(raw[:-1])
            self.reject(expected_buys=2)


if __name__ == "__main__":
    unittest.main()
