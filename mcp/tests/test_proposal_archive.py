"""Archive and duplicate delivery use a temporary, data-only inbox."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import myrmeon_proposals as proposals


class ProposalArchive(unittest.TestCase):
    def test_cash_strategy_has_no_funding_authority_tickets_and_perp_require_budget(self):
        root = Path(__file__).resolve().parents[2] / "examples/manual-live"
        def example(name):
            return json.loads((root / (name + ".synthetic.json")).read_text(encoding="utf-8"))
        ticket = example("polymarket-single")
        perp = example("binance-perp-exit")
        for draft in (ticket, perp):
            proposals.encode("fixture", draft)
            missing = dict(draft["limits"])
            del missing["capital"]
            with self.assertRaises(ValueError):
                proposals.encode("fixture", dict(draft, limits=missing))
        for execution in (ticket["execution"], example("binance-spot-exit")["execution"]):
            limits = dict(ticket["limits"])
            del limits["fee_upper_bps"]
            if execution["venue"] == "binance":
                limits["max_position_notional"] = "100"
            plain, _ = proposals.normalize_contract(dict(ticket, execution=execution, limits=limits))
            self.assertNotIn("fee_upper_bps", plain)
        prediction = dict(ticket, strategy={})
        del prediction["single_execution"]
        prediction["limits"] = dict(ticket["limits"])
        del prediction["limits"]["capital"]
        for draft in (prediction, example("binance-spot-exit")):
            data, _ = proposals.encode("fixture", draft)
            self.assertEqual(json.loads(data)["contract"], draft)
            limits = dict(draft["limits"])
            del limits["fee_upper_bps"]
            plain, _ = proposals.normalize_contract(dict(draft, limits=limits))
            self.assertNotIn("fee_upper_bps", plain)
            for field in ("capital", "opening_budget", "reinvest_bps"):
                with self.subTest(field=field), self.assertRaises(ValueError):
                    proposals.encode("fixture", dict(draft, limits=dict(draft["limits"], **{field:"100"})))


    def test_first_allocation_is_only_in_the_original_draft(self):
        samples = Path(__file__).resolve().parents[2] / "examples/manual-live"
        sample = json.loads((samples / "binance-spot-first.synthetic.json").read_text())
        plain = json.loads((samples / "binance-spot-exit.synthetic.json").read_text())
        prediction = json.loads((samples / "polymarket-single.synthetic.json").read_text())
        del prediction["single_execution"], prediction["limits"]["capital"]
        prediction.update(strategy={}, initial_allocation="0.00000001")
        self.assertEqual(proposals.normalize_contract(sample), proposals.normalize_contract(plain))
        with tempfile.TemporaryDirectory() as root:
            for versioned in (sample, prediction):
                intent, _ = proposals.normalize_contract(versioned)
                raw = dict(intent, initial_allocation=versioned["initial_allocation"])
                self.assertEqual(proposals.normalize_contract(raw), (intent, None))
                self.assertIn("initial_allocation", raw)
                with self.assertRaisesRegex(ValueError, "Unsupported proposal version"):
                    proposals.encode("fixture", raw)
                receipt = proposals.push(root, "fixture", versioned)
                self.assertFalse(receipt["execution_authorized"])
                key = receipt["proposal_id"]
                stored = proposals.desktop(root, "read", key)["contract"]
                self.assertEqual(stored, versioned)
                self.assertEqual(proposals.normalize_contract(stored)[0], intent)
                self.assertNotIn("initial_allocation", intent)
                self.assertNotIn("initial_allocation", intent["strategy"])
                del stored["initial_allocation"]
                self.assertNotEqual(key, proposals.encode("fixture", stored)[1])

    def test_first_allocation_requires_cash_strategy_and_positive_decimal(self):
        samples = Path(__file__).resolve().parents[2] / "examples/manual-live"
        for name in ("polymarket-single", "binance-perp-exit", "binance-spot-exit"):
            sample = json.loads((samples / (name + ".synthetic.json")).read_text())
            intent, _ = proposals.normalize_contract(sample)
            for draft in (sample, intent):
                amounts = ("100",) if name != "binance-spot-exit" else (
                    None, True, 1, "0", "0.0", "-1", " 1", "1e2", "0.000000001", "01")
                for amount in amounts:
                    with self.subTest(name=name, amount=amount), self.assertRaises(ValueError):
                        proposals.normalize_contract(dict(draft, initial_allocation=amount))
            if name == "binance-spot-exit":
                for legacy in ("capital", "opening_budget", "reinvest_bps"):
                    with self.assertRaises(ValueError):
                        proposals.normalize_contract(dict(intent, initial_allocation="1", **{legacy: "1"}))
                with self.assertRaises(ValueError):
                    proposals.encode("fixture", dict(sample, limits=dict(sample["limits"], initial_allocation="1")))

    def test_archive_is_stable_across_reordered_duplicate_deliveries(self):
        draft = dict(schema="myrmeon-operation-proposal/1", operation="REDUCE_ONLY",
                     id="a"*32, revision="b"*64)
        with tempfile.TemporaryDirectory() as root:
            first = proposals.push(root, "fixture", draft)
            key = first["proposal_id"]
            self.assertFalse(first["execution_authorized"])
            self.assertEqual(proposals.desktop(root, "read", key)["contract"], draft)
            self.assertEqual(proposals.push(root, "fixture", draft), first)
            self.assertEqual(len(proposals.desktop(root, "list")), 1)
            proposals.desktop(root, "archive", key)
            archived = proposals.folder(root) / (key + ".archived")
            original = archived.read_bytes()
            duplicate = proposals.push(root, "fixture", dict(reversed(list(draft.items()))))
            self.assertEqual(duplicate, first)
            self.assertEqual(proposals.desktop(root, "list"), [])
            self.assertEqual(archived.read_bytes(), original)
            with self.assertRaisesRegex(ValueError, "Draft unavailable"):
                proposals.desktop(root, "read", key)
            second = proposals.push(root, "fixture", dict(draft, revision="c"*64))
            self.assertNotEqual(second["proposal_id"], key)
            self.assertEqual([r["id"] for r in proposals.desktop(root, "list")], [second["proposal_id"]])
