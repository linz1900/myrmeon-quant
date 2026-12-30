"""Read-only portfolio projections through the actual research registration and read path."""
import hashlib
import json
from pathlib import Path
from types import SimpleNamespace
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import myrmeon_mcp_experiments as experiments
from myrmeon_mcp_rustbridge import BridgeError
from myrmeon_mcp_schema import validate


START, END = 1772809200000000000, 1773237600000000000
MID = (START + END) // 2
WINDOW = dict(start_utc="2026-03-06T15:00:00Z", end_utc="2026-03-11T14:00:00Z")


def rate(at, price, inverse=False):
    return dict(base="USD" if inverse else "EUR", quote="EUR" if inverse else "USD",
                observed_ns=str(at), available_ns=str(at), max_age_ns="0", rate=price, source="local-cut")


def statement(venue, currency, start, end, flow):
    return dict(schema="myrmeon-posted-books/1", venue=venue, account="wallet",
                start_ns=str(START), end_ns=str(END), books=[dict(
                    strategy="shared", opening=[dict(asset=currency, amount=start)],
                    closing=[dict(asset=currency, amount=end)], fees=[], flows=[dict(
                        id=venue + "-leg", transfer_id="move", kind="INTERNAL",
                        at_ns=str(MID), asset="USD", amount=flow)])])


class PortfolioReturns(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name)
        self.product = SimpleNamespace(state=root / "researcher", data_root=root, principal="researcher")
        self.root = root / "research-reports"
        self.root.mkdir()
        self.manifest = dict(schema="myrmeon-portfolio-sources/1", currency="USD",
                             statements=[1, 2], marks=[rate(START, "2"), rate(MID, "3"), rate(END, "0.2", True)])
        self.a = statement("east", "USD", "100", "90", "-20")
        self.b = statement("west", "EUR", "25", "17", "20")
        self.a["books"][0]["flows"].extend([
            dict(id="deposit", kind="EXTERNAL", asset="USD", amount="20", at_ns=MID),
            dict(id="withdraw", kind="EXTERNAL", asset="USD", amount="-10", at_ns=MID)])
        self.b["books"][0]["fees"] = [dict(id="fee", asset="EUR", amount="1", at_ns=MID)]

    def write(self, name, data):
        if not isinstance(data, bytes):
            data = json.dumps(data).encode("utf-8")
        (self.root / name).write_bytes(data)
        return dict(id=name, sha256=hashlib.sha256(data).hexdigest())

    def register(self, sources=None, window=WINDOW):
        refs = [self.write("scope.portfolio.json", self.manifest)]
        refs += [self.write(f"input-{i}.json", value)
                 for i, value in enumerate(sources or [self.a, self.b], 1)]
        request = dict(hypothesis="Local balances agree", market="local", contract="basket", direction="both",
                       status="COMPLETE", parameter_version="v1", parameters={}, sources=refs[1:], window=window,
                       execution="posted", fees="included", slippage="posted", latency="historical",
                       initial_capital="see native statements", metrics={}, report=self.write("report.md", b"review"),
                       evidence=refs, task_ids=[], sample_size=2, result="simulation")
        validate(experiments.SCHEMAS["register_research_experiment"], request)
        saved = experiments.call(self.product, "register_research_experiment", request, None)["experiment"]
        return dict(experiment_id=saved["experiment_id"], portfolio={"evidence": 0})

    def read(self, query=None):
        query = query or self.register()
        validate(experiments.SCHEMAS["read_research_experiment"], query)
        return experiments.call(self.product, "read_research_experiment", query, None)

    def test_dietz_uses_posted_balances_and_historical_rates_only_once(self):
        self.b["books"][0]["fees"] *= 2
        self.b["books"][0]["flows"] *= 2
        result = self.read()
        total = result["portfolio"]
        self.assertEqual((total["opening"], total["closing"], total["net_flow"]), ("150", "175", "10"))
        self.assertEqual((total["net_gain"], total["return_pct"], total["fees"]), ("15", "9.67741935", "3"))
        self.assertEqual(total["internal_pairs"], 1)
        self.assertEqual(total["issues"], [])
        self.assertEqual(result["strategies"][0]["return_pct"], total["return_pct"])
        self.assertEqual([row["net_flow"] for row in result["accounts"]], ["-10", "20"])
        self.assertEqual([row["net_gain"] for row in result["venues"]], ["0", "15"])
        self.assertEqual([m["direction"] for m in result["marks"]], ["DIRECT", "DIRECT", "INVERSE"])

    def test_missing_wrong_or_cross_clock_transfer_never_becomes_income(self):
        flows = self.b["books"][0]["flows"]
        valid = flows.pop()
        for change in (None, {"amount":"19"}, {"at_ns":MID + 1}, {"asset":"EUR"}):
            flows[:] = [] if change is None else [{**valid, **change}]
            result = self.read()["portfolio"]
            self.assertIsNone(result["net_flow"])
            self.assertIsNone(result["net_gain"])
            self.assertIsNone(result["return_pct"])
            self.assertIn("UNMATCHED_TRANSFER" if change is None else "TRANSFER_CONFLICT", result["issues"])

    def test_partial_coverage_is_not_zero_or_a_future_price(self):
        self.manifest["marks"] = [rate(START + 1, "3"), rate(MID, "2"), rate(END + 1, "999")]
        self.a["books"][0]["fees"] = None
        result = self.read()
        total = result["portfolio"]
        self.assertEqual(total["issues"], ["MISSING_FEES", "NOT_VISIBLE:EUR", "STALE_PRICE:EUR"])
        self.assertEqual((total["covered_opening"], total["covered_closing"]), ("100", "90"))
        self.assertTrue(all(total[k] is None for k in ("net_gain", "return_pct", "fees", "opening", "closing")))
        self.assertEqual([m["rate"] for m in result["marks"]], ["2"])
        del self.b["books"][0]["opening"]
        partial = self.read()
        self.assertIn("MISSING_OPENING", partial["portfolio"]["issues"])
        self.assertIsNone(partial["accounts"][1]["covered_opening"])

    def test_evidence_identity_scope_and_duplicates(self):
        request = self.register()
        (self.root / "input-1.json").write_bytes(b"{}")
        with self.assertRaises(BridgeError):
            self.read(request)
        self.product.principal = "other"
        with self.assertRaises(BridgeError):
            self.read(request)
        self.product.principal = "researcher"
        self.b["books"][0]["fees"][0]["id"] = "deposit"
        with self.assertRaises(BridgeError):
            self.read()
        self.manifest["statements"] = [1, 1]
        with self.assertRaises(BridgeError):
            self.read()

    def test_corrected_charge_uses_each_receipt_clock_and_ignores_redelivery(self):
        from myrmeon_mcp_portfolio import Projection, UNIT, reported_fees
        fill = dict(order="order", strategy="s", delivery="lot", fee="0", side="BUY",
                    expected_fee="12", traded_ns=START)
        state = dict(delivery="lot", expected="12", latest="revised", confirmed="8", open_entry_fee="4")
        report = dict(fills=[fill], orders=[dict(id="order", strategy="s", executions=["lot"], fee_state=[state])])
        original = dict(type="FEE", id="original", at_ns=START, strategy="s", order="order",
                        delivery="lot", asset="EUR", amount="10", prior=None)
        revision = dict(original, id="revised", at_ns=MID, amount="8", prior="original")
        charges, bases = reported_fees(report, [original, revision, dict(original, at_ns=END)], "EUR")
        self.assertEqual(charges["lot"], [(START, 10 * UNIT), (MID, -2 * UNIT)])
        self.assertEqual(bases["lot"], ("s", 4 * UNIT))
        same_clock, _ = reported_fees(report, [original, dict(revision, at_ns=START)], "EUR")
        self.assertEqual(same_clock["lot"], [(START, 8 * UNIT)])
        for missing in (True, False):
            scope = Projection("USD", START, END)
            owner = scope.book(scope.account("sim", "account"), "s", {"USD":100 * UNIT}, {"USD":86 * UNIT})
            if not missing:
                scope.pricing.add(rate(START, "2"))
            scope.pricing.add(rate(MID, "3"))
            for when, amount in charges["lot"]:
                scope.post(owner, "FEE", "EUR", amount, when)
            total = scope.result()["portfolio"]
            self.assertEqual(total["fees"], None if missing else "14")
            self.assertEqual(total["net_gain"], None if missing else "-14")
        with self.assertRaises(ValueError):
            reported_fees(report, [original, dict(revision, prior="unknown")], "EUR")
        state.update(latest=None, confirmed=None, open_entry_fee="0")
        charges, bases = reported_fees(report, [], "EUR")
        self.assertIsNone(charges["lot"])
        self.assertEqual(bases["lot"], ("s", None))
        report["orders"][0]["fee_state"] = []
        with self.assertRaises(ValueError):
            reported_fees(report, [], "EUR")

    def archived(self, relative, window):
        # Only these retained synthetic runs are eligible. Never search for
        # installed owners or read a registry, reviews or credentials.
        lane = Path(__file__).resolve().parents[3] / "plans/2.5.0/work" / relative
        if not lane.exists():
            self.skipTest("retained synthetic covered-paper evidence not included")
        self.manifest = dict(schema="myrmeon-portfolio-sources/1", currency="USD", covered=[dict(header=1, head=2)])
        files = [(lane / name).read_bytes() for name in ("header.json", "head.json")]
        return self.read(self.register(files, window))

    def test_retained_covered_sale_is_net_of_both_entry_and_exit_fees(self):
        result = self.archived("registered-pools-03/sql-01/complete/covered-pools/owner/lanes/"
                               "611bb10522144352bb0616ad399d45c3", WINDOW)
        total = result["portfolio"]
        self.assertEqual((total["opening"], total["closing"], total["fees"]), ("400", "404.915", "0.085"))
        self.assertEqual((total["net_gain"], total["return_pct"]), ("4.915", "1.22875"))
        self.assertEqual(result["books"][0]["details"]["posted_realized"], "4.955")

    def test_retained_unpriced_holdings_do_not_produce_a_return(self):
        result = self.archived("registered-delivery-01/trial/covered-pools/a/lanes/"
                               "bfe8ee2541054e9c859b2bcc42599d2e",
                               dict(WINDOW, end_utc="2026-03-11T13:00:00Z"))
        total = result["portfolio"]
        self.assertEqual(total["fees"], "0.0814")
        self.assertEqual(total["covered_closing"], "343.3186")
        self.assertEqual(total["issues"], ["MISSING_PRICE:AAPL", "MISSING_PRICE:EUR", "MISSING_PRICE:SPY"])
        self.assertIsNone(total["return_pct"])
        self.assertIsNone(result["books"][0]["details"]["unrealized_before_fees"])
