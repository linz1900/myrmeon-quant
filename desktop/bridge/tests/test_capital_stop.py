"""Synthetic contract receipts and an in-process control stub. No installed owner."""
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from operator_live import Operator


class CapitalStop(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        (root / "manual-contracts").mkdir()
        self.lane = "live/owner-demo/" + "a" * 24
        (root / self.lane).mkdir(parents=True)
        self.identity = "1" * 32
        self.operator = Operator(root, root)
        self.operator.check = lambda: None
        self.operator.cli = lambda: SimpleNamespace(
            TemporaryDirectory=TemporaryDirectory, native=self.native,
            document=lambda path: self.docs[path.name],
            write=lambda path, data: path.write_text(json.dumps(data)),
            connection_id=lambda *args: "pin",
            static_operator_grant=lambda service: dict(authorization_ref="static", strategy_id="demo"))
        self.status_calls = 0
        self.contract_actions = []
        self.stops = []
        self.paths = []
        self.override = {}
        self.bind(book=True)

    def bind(self, book):
        review = dict(lane=self.lane, strategy="demo", review="pin")
        if book:
            review["book"] = dict(contract="capital", strategy="demo", generation=1)
            review["review"] = sha256(json.dumps(["pin", review["book"]], sort_keys=True).encode()).hexdigest()
        self.docs = {
            self.identity + ".review.json": review,
            self.identity + ".submitted.json": dict(review_sha256=review["review"]),
            self.identity + ".json": dict(kind="CONTINUOUS", expires_at=1),
            "service.json": dict(mode="LIVE", execution_risk=dict(manual_operator="static"),
                                 domain=dict(account="demo", venue="fixture", instrument="PAIR", product="PERP")),
        }
        self.status = dict(status="OK", strategy="demo", contract="capital" if book else "static",
                           revision="2" * 64, restored=True, capital_stop_generation=1)

    def native(self, name, *args, **kwargs):
        self.assertEqual(name, "myrmeon-control")
        options = dict(zip(args[::2], args[1::2], strict=True))
        if options["--action"] == "operator-contract":
            request = json.loads(Path(options["--request"]).read_text())
            if request["operation"] == "STATUS":
                self.status_calls += 1
            else:
                self.contract_actions.append(request)
            return self.status.copy()
        self.assertEqual(options["--action"], "stop")
        self.assertEqual(options["--strategy"], "demo")
        self.assertEqual(options["--reason"], "manual strategy stop")
        command = options["--command-id"]
        record = dict(schema="myrmeon-gateway-stop/1", target="STRATEGY", strategy_tag="demo",
                      command_id=command, reason="manual strategy stop")
        ack = dict(type="STOP_ACK", command_id=command, mode="LIVE", scope="fixture-PAIR",
                   reason="manual strategy stop", strategy="demo", status="STOPPED",
                   memory_gate_closed=True, strategy_stopped=True, durable_ack=True, stop_record=record)
        request = None
        if "--request" in options:
            path = Path(options["--request"])
            self.paths.append(path)
            request = json.loads(path.read_text())
            self.assertEqual(request, dict(schema="myrmeon-capital-stop/1",
                                           target_digest=self.status["capital_stop_target"]))
        self.stops.append((command, request))
        return {**ack, **self.override}

    def stop(self):
        return self.operator.manage(dict(operation="STOP_STRATEGY", id=self.identity,
                                         revision=self.status["revision"]))

    def test_retry_and_replacement(self):
        self.status["capital_stop_target"] = "a" * 64
        self.override = dict(durable_ack=False)
        with self.assertRaises(ValueError):
            self.stop()
        self.override.clear()
        self.status["revision"] = "3" * 64
        self.assertEqual(self.stop()["revision"], self.status["revision"])
        self.status["capital_stop_target"] = "b" * 64
        self.stop()
        first, retry, replacement = self.stops
        self.assertRegex(first[0], r"^[0-9a-f]{64}$")
        self.assertEqual(first, retry)
        self.assertNotEqual(retry[0], replacement[0])
        self.assertEqual(len(self.paths), 3)
        self.assertFalse(any(p.exists() for p in self.paths))

    def test_same_id_replacement_cannot_receive_the_original_stop(self):
        for generation in (None, True, "1", 2):
            self.status.update(capital_stop_target="a" * 64, capital_stop_generation=generation)
            with self.subTest(generation=generation), self.assertRaises(ValueError):
                self.stop()
        self.assertFalse(self.stops)

    def test_successor_revision_cannot_be_used_from_a_retired_book(self):
        for generation in (2, None, True, "1"):
            self.status.update(capital_stop_generation=generation, revision="3" * 64)
            for action in ("STATUS", "REDUCE_ONLY", "CLOSE_AND_STOP", "CANCEL"):
                request = dict(operation=action, id=self.identity)
                if action != "STATUS":
                    request["revision"] = self.status["revision"]
                if action == "CANCEL":
                    request.update(order="4" * 64, order_revision="5" * 64)
                with self.subTest(generation=generation, action=action), self.assertRaisesRegex(
                        ValueError, "LIVE_CONTRACT_UNVERIFIED"):
                    self.operator.manage(request)
        self.assertEqual(self.contract_actions, [])
        self.assertFalse(list((self.operator.root / "manual-contracts").glob("*.command.json")))

    def test_bound_mutation_checks_revision_and_preserves_selected_order(self):
        request = dict(id=self.identity, operation="REDUCE_ONLY", revision="6" * 64)
        with self.assertRaisesRegex(ValueError, "Refresh the original contract"):
            self.operator.manage(request)
        self.assertFalse(self.contract_actions)
        request.update(revision=self.status["revision"])
        self.operator.manage(request)
        self.operator.manage(dict(request, operation="CLOSE_AND_STOP", group_guard="durable_reduction"))
        selected = dict(order="4" * 64, order_revision="5" * 64)
        self.status.update(order_scope="SELECTED_ORDER", capital_stop_generation=None,
                           orders=[dict(id=selected["order"], revision=selected["order_revision"], cancelable=True)])
        self.operator.manage(dict(request, operation="CANCEL", **selected))
        with self.assertRaisesRegex(ValueError, "Selected order binding"):
            self.operator.manage(dict(request, operation="CANCEL", **{**selected, "order": "6" * 64}))
        with self.assertRaisesRegex(ValueError, "Selected order binding"):
            self.operator.manage(request)
        self.assertEqual([r["operation"] for r in self.contract_actions],
                         ["REDUCE_ONLY", "CLOSE_AND_STOP", "CANCEL"])
        self.assertEqual(self.contract_actions[1]["group_guard"], "durable_reduction")
        self.assertEqual(self.contract_actions[2], dict(contract="capital", operation="CANCEL",
                         revision=self.status["revision"], **selected))

    def test_emergency_account_stop_needs_no_contract_pre_read(self):
        self.operator.manage(dict(id=self.identity, operation="EMERGENCY_STOP"))
        self.assertEqual(self.status_calls, 0)
        self.assertEqual(self.contract_actions, [dict(contract="capital", operation="EMERGENCY_STOP")])

    def test_emergency_stop_after_successor_returns_only_the_account_result(self):
        request = dict(id=self.identity, operation="EMERGENCY_STOP")
        self.status.update(capital_stop_generation=2, stopped=True, send_control="PARENT_STOP",
                           orders=[dict(id="successor-order")], revision="3" * 64)
        for durable in (True, False):
            self.status["stop_durable"] = durable
            self.assertEqual(self.operator.manage(request), dict(schema="myrmeon-operator-account-stop/1",
                id=self.identity, account="demo", stopped=True, send_control="PARENT_STOP", stop_durable=durable))
        for field, invalid in (("stopped", 1), ("send_control", "AUTHORIZED"), ("account", "different"),
                               ("stop_durable", 1), ("stop_durable", None)):
            saved = self.status
            self.status = dict(saved, **{field: invalid})
            with self.subTest(field=field, invalid=invalid), self.assertRaisesRegex(ValueError, "stop not verified"):
                self.operator.manage(request)
            self.status = saved
        self.assertEqual(self.status_calls, 0)
        self.assertEqual(self.contract_actions, [dict(contract="capital", operation="EMERGENCY_STOP")] * 7)

    def test_invalid_status_never_dispatches(self):
        for fields in ({}, *[dict(capital_stop_target=value) for value in
                             (None, 123, "A" * 64, "a" * 63, "a" * 64 + "\n")],
                       dict(capital_stop_target="a" * 64, strategy="other"),
                       dict(capital_stop_target="a" * 64, restored=False)):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.bind(book=True)
                self.status.update(fields)
                self.stop()
        self.assertEqual(self.stops, [])

    def test_unconfirmed_reply_never_falls_back(self):
        self.status["capital_stop_target"] = "a" * 64
        for index, override in enumerate((dict(command_id="wrong"), dict(durable_ack=1),
                                          dict(strategy="other"), dict(status="PENDING"),
                                          dict(memory_gate_closed=False), dict(strategy_stopped=False)), 1):
            self.override = override
            with self.subTest(override=override), self.assertRaises(ValueError):
                self.stop()
            self.assertEqual(len(self.stops), index)
            self.assertEqual(len(self.paths), index)

    def test_return_durable_receipt_before_any_followup_status(self):
        self.status.update(capital_stop_target="c" * 64, orders=None, unknown_count=1, stopped=False)
        self.override.update(replayed=True, worker_stopped=False)
        receipt = self.stop()
        self.assertEqual(self.status_calls, 1)
        self.assertEqual(receipt, dict(schema="myrmeon-strategy-stop-receipt/1",
            id=self.identity, account="demo", strategy="demo", contract="capital",
            revision=self.status["revision"], command_id=self.stops[0][0],
            received_at_ns=receipt["received_at_ns"], target="CAPITAL_CONTRACT",
            generation=1, durable_ack=True, replayed=True))
        self.assertRegex(receipt["received_at_ns"], r"^[1-9][0-9]+$")

    def test_static_and_bound_stops_require_scoped_evidence(self):
        for book in (False, True):
            self.bind(book)
            self.status["capital_stop_target"] = "b" * 64
            for fields in (dict(type="OTHER"), dict(durable_ack=False), dict(scope="foreign"),
                           dict(mode="PAPER"), dict(command_id="other"), dict(reason="unrelated"),
                           dict(replayed=1), dict(stop_record=None), dict(stop_record={"target": "LANE"})):
                self.override = fields
                with self.subTest(book=book, fields=fields), self.assertRaises(ValueError):
                    self.stop()

    def test_static_without_capital_proof(self):
        self.bind(book=False)
        receipt = self.stop()
        self.assertEqual(receipt["contract"], "static")
        self.assertEqual(receipt["target"], "STRATEGY_TAG")
        self.assertIsNone(receipt["generation"])
        self.assertIs(receipt["replayed"], False)
        self.assertIs(receipt["durable_ack"], True)
        (command, request), = self.stops
        self.assertRegex(command, r"^[0-9a-f]{32}$")
        self.assertIsNone(request)


if __name__ == "__main__":
    unittest.main()
