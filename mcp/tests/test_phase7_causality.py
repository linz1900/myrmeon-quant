"""Independent offline oracles for external studies and their frozen event views."""

from decimal import Decimal as D
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase

import myrmeon_event_study as events
import myrmeon_mcp_studies as api
from test_prediction_studies import h, market, run


def study_view(record, **rules):
    raw = api.encode([record]).encode()
    sha = hashlib.sha256(raw).hexdigest()
    lock = h.study_lock(rules, sha)
    data = json.loads(api.encode(h.evaluate_study(lock, json.loads(raw), sha)))
    rows = [r for r in data["rows"] if r["scenario"] == 0]
    view = events.prediction(data, lock, rows, (raw, "VERIFIED"), h, {})
    return data, view


def trade(price, size, **fields):
    return dict(visible=423, side=1, price=price, size=size, **fields)


class Eligibility(TestCase):
    def test_f6_expiry_and_observable_close_exclude_the_boundary(self):
        for field, reason in (("expiry", "EXPIRED"), ("close", "CLOSED")):
            for cutoff, eligible, paired in (
                (1423, [0, 0], 0), (1440, [1, 0], 0), (1451, [1, 0], 0), (1452, [1, 1], 1)
            ):
                with self.subTest(field=field, cutoff=cutoff):
                    data, view = study_view(market(**{field: cutoff}))
                    scenarios, rows = data["scenarios"], data["rows"]
                    self.assertEqual([s["raw_samples"] for s in scenarios], [1, 1])
                    self.assertEqual([s["available"] for s in scenarios], eligible)
                    self.assertEqual([s["estimated"] for s in scenarios], eligible)
                    self.assertEqual([s["paired"]["n"] for s in scenarios], [paired, paired])
                    self.assertEqual([r["sample"] for r in rows], ["1423", "1451"])
                    self.assertEqual([v["paired"] for v in view["variants"]], [paired, paired])
                    self.assertTrue(all(t + 1420 < cutoff for t, *_ in view["layers"][-1]["points"]))
                    for row, ok, variant in zip(rows, eligible, view["variants"]):
                        self.assertEqual("saving_vs_first" in row, bool(paired))
                        self.assertEqual(row["quote_checks"], [] if ok else [reason])
                        self.assertEqual(variant["quote_checks"], row["quote_checks"])
                        if not ok:
                            self.assertEqual(row["funding"][-1]["at"], str(cutoff))
                            self.assertEqual(row["reason"], reason)
                    if paired:
                        self.assertEqual(D(rows[1]["saving_vs_first"]), D(".0995"))
                        self.assertEqual(view["variants"][1]["delta"], .0995)
                    else:
                        self.assertTrue(all(v["delta"] is None for v in view["variants"]))

    def test_f6_paired_set_is_independent_of_wallet_and_shared_by_all_delays(self):
        a, b = market(), market(1001)
        data = run([a, b], delays=[2, 30, 31])
        for s in data["scenarios"]:
            self.assertEqual((s["available"], s["paired"]["n"], s["estimated"]), (2, 2, 1))
        self.assertTrue(all("saving_vs_first" in r for r in data["rows"]))
        b["expiry"] = 1452
        data = run([a, b], delays=[2, 30, 31])
        for s in data["scenarios"]:
            self.assertEqual((s["raw_samples"], s["paired"]["n"]), (2, 1))
        for row in data["rows"]:
            self.assertEqual("saving_vs_first" in row, row["market"] == "1000")


class TradeOrdering(TestCase):
    def proxy(self, trades):
        rows = [[419, 1, .5, 10], *trades, [424, 1, .6, 10]]
        return study_view(market(trades=rows, fee="0"), evidence="TRADE_PROXY", delays=[2], fraction=".1")

    def test_f7_price_and_size_ambiguity_never_fall_through_to_the_next_trade(self):
        for pair in (
            [[423, 1, .7, 10], [423, 1, .3, 10]],
            [[423, 1, .5, 10], [423, 1, .5, 2]],
            [trade(.7, 10, trusted_sequence=2), trade(.3, 10)],
            [trade(.7, 10, trusted_sequence=2), trade(.3, 10, trusted_sequence=2)],
        ):
            for order in (pair, pair[::-1]):
                with self.subTest(order=order):
                    data, view = self.proxy(order)
                    row, s = data["rows"][0], data["scenarios"][0]
                    self.assertEqual((row["sample"], row["reason"]), ("1423", "AMBIGUOUS_TRADE"))
                    self.assertNotIn("price", row)
                    self.assertEqual((s["raw_samples"], s["available"], s["paired"]["n"]), (1, 0, 0))
                    self.assertEqual((s["estimated"], s["status"], s["realized_subset"]), (0, "MISSING_DATA", None))
                    self.assertEqual(view["marks"][-1]["name"], row["reason"])
                    self.assertEqual(view["invalid"], 2)
                    self.assertEqual(view["layers"][-1]["points"], [[-1, .5], [4, .6]])
                    self.assertEqual(view["layers"][-1]["gaps"], [[3, 3]])
                    self.assertEqual(view["aggregate"]["bins"][6]["n"], 0)

    def test_n6_source_sequence_controls_both_views_but_cannot_override_visibility(self):
        pair = [trade(.7, 10, trusted_sequence=8), trade(.3, 2, trusted_sequence=9)]
        for order in (pair, pair[::-1]):
            data, view = self.proxy(order)
            row = data["rows"][0]
            self.assertEqual((row["price"], row["size"], row["trusted_sequence"]), ("0.7", "10", 8))
            self.assertEqual(D(row["net"]), 3)
            self.assertEqual(view["layers"][-1]["points"], [[-1, .5], [3, .7], [3, .3], [4, .6]])
            self.assertEqual(view["marks"][-1]["price"], .7)
            early = dict(trade(.6, 8, trusted_sequence=99), visible=422)
            data, view = self.proxy([*order, early])
            self.assertEqual(data["rows"][0]["trusted_sequence"], 99)
            self.assertEqual(view["layers"][-1]["points"][1], [2, .6])
            self.assertEqual(view["marks"][-1]["seconds"], 2)
        sizes = [trade(.5, 10, trusted_sequence=9), trade(.5, 2, trusted_sequence=8)]
        for order in (sizes, sizes[::-1]):
            data, view = self.proxy(order)
            row = data["rows"][0]
            self.assertEqual((row["reason"], row["size"], row["trusted_sequence"]), ("DEPTH", "2", 8))
            self.assertEqual(view["variants"][0]["quote_checks"], ["DEPTH"])
            self.assertEqual(view["layers"][-1]["points"][1:3], [[3, .5], [3, .5]])

    def test_f7_repeated_identity_and_independent_equivalents(self):
        a, b = trade(.7, 10, trade_id="a"), trade(.7, 10, trade_id="b")
        duplicate = dict(a, visible=425)
        for trades, count, repeats in (
            ([duplicate, a, a], 1, 2),
            ([a, b], 2, 0),
            ([[423, 1, .7, 10]] * 2, 2, 0),
        ):
            data, view = self.proxy(trades)
            row = data["rows"][0]
            self.assertEqual(data["audit"]["trades"], count + 2)
            self.assertEqual(data["audit"].get("repeated_trade", 0), repeats)
            self.assertEqual((row["trade_count"], D(row["qty"]), D(row["net"])), (count, 10, 3))
            self.assertEqual(view["layers"][-1]["count"], count + 2)
            self.assertEqual(view["layers"][-1]["points"][1:-1], [[3, .7]] * count)
        with self.assertRaisesRegex(ValueError, "conflicting trade identity"):
            self.proxy([a, dict(a, size=1)])


class Funding(TestCase):
    def test_r01_future_depth_changes_only_the_suffix(self):
        def scenario(depth):
            a = market(asset="A", close=1450)
            a["snap"] = a["snap"][:2] + [[448, .4, .5, depth, .4, .5, 10]]
            b = [market(t, asset="B") for t in (1001, 1004)]
            later = market(1028, asset="B", fee="0", close=1455, up=0)
            later["snap"][3][1:4] = [.3, .4, 5]
            return run([later, *b, a], delays=[2])

        def prefix(result):
            return [(r["market"], e) for r in result["rows"] for e in r["funding"] if e["at"] < 1448]

        full, thin = scenario(6), scenario(1)
        self.assertEqual(prefix(full), prefix(thin))
        self.assertEqual([e["at"] for _, e in prefix(full)], [1420, 1421, 1424])
        self.assertEqual(full["rows"][1:3], thin["rows"][1:3])
        self.assertEqual(full["rows"][1]["sample"], 1424)
        for b in full["rows"][1:3]:
            self.assertEqual((b["reason"], b["cash_before"], b["occupied"]), ("PENDING_QUOTE", 100, 0))
        a, _, _, b = full["rows"]
        self.assertEqual([e["at"] for e in a["funding"]], [1420, 1448, 1450])
        self.assertEqual(a["spent"], D("3.075"))
        self.assertEqual((b["reason"], b["cash_before"], b["occupied"]), ("PENDING_SETTLEMENT", D("96.925"), a["spent"]))
        self.assertEqual(full["scenarios"][0]["total_at_cost"], D("102.925"))
        a, _, _, b = thin["rows"]
        self.assertEqual(a["funding"][-1]["at"], 1448)
        self.assertEqual((a["reason"], b["reason"], b["cash_before"]), ("DEPTH", "ESTIMATED", 100))
        self.assertEqual((b["sample"], b["spent"], thin["scenarios"][0]["total_at_cost"]), (1451, 2, 98))

    def test_r01_wait_release_cutoffs_and_settlement_at_signal_time(self):
        for cutoff, release, reason in ((None, 1452, "NO_BOOK"), (1430, 1430, "EXPIRED")):
            a = market(expiry=cutoff)
            a["snap"] = a["snap"][:2]
            data = run([a, market(release - 421), market(release - 420)], delays=[2])
            x, y, z = data["rows"]
            self.assertEqual((x["reason"], x["funding"][-1]["at"]), (reason, release))
            self.assertEqual((y["reason"], z["reason"]), ("PENDING_QUOTE", "ESTIMATED"))
        data = run([market(close=1430), market(1010)], delays=[2])
        self.assertEqual(data["rows"][1]["cash_before"], D("102.19375"))
        self.assertEqual(data["rows"][1]["reason"], "ESTIMATED")
        data = run([market(close=1430)], split=[0, 900, 1000, 1430], delays=[2])
        self.assertEqual(data["rows"][0]["settlement"], "UNSETTLED")


class RegisteredStudy(TestCase):
    def test_f6_export_report_and_registered_event_view(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            product = SimpleNamespace(principal="owner", data_root=root, state=root / "owner")
            reports = root / "research-reports"
            source = reports / "study-inputs/demo.json"
            source.parent.mkdir(parents=True)
            source.write_text(api.encode([market(expiry=1451)]), encoding="utf-8")

            def call(name, **params):
                return api.call(product, name, params, None)

            frozen = call("freeze_prediction_study", **call("read_prediction_study")["inputs"][0])
            args = dict(run_id=frozen["run_id"])
            receipt = call("run_prediction_study", **args)
            report = (reports / receipt["report"]["id"]).read_text(encoding="utf-8")
            self.assertIn("|Raw samples|Eligible|Paired|Estimates|", report)
            self.assertIn("|1|[300, 420]|30|1|1|0|0|0|SKIPPED|", report)
            export = json.loads((reports / receipt["export"]["id"]).read_bytes())
            self.assertTrue(all("saving_vs_first" not in row for row in export["rows"]))
            view = call("read_event_study", scenario=1, **args)
            self.assertEqual(view["marks"][-1]["name"], "EXPIRED")
            self.assertTrue(all(v["paired"] == 0 for v in view["variants"]))
