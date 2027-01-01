"""Read-only account activity and receipt projections, with synthetic local files only."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from contract_funding import _digest
from operator_live import PersonalOperator, handle


def fixture(root):
    operator = PersonalOperator(root, root / "program")
    lane = operator.root / "live/owner-demo" / ("a" * 24)
    lane.mkdir(parents=True)
    folder = operator.root / "manual-contracts"
    folder.mkdir()
    operator.check = Mock()
    operator._service = Mock()
    cli = Mock()
    cli.native.return_value = dict(accounts=[dict(account_id="demo")])
    cli.registered_lane.return_value = lane
    operator.cli = Mock(return_value=cli)
    return operator, cli, lane, folder


def submission(folder, lane, identity, generation=1, *, initial=False):
    funding = dict(action="DESK_REUSE", allocation_id="book", grant_id="pool", grant_sha256="g")
    book = dict(contract=f"original-{generation}", strategy="Momentum", grant=2, generation=generation,
                funding=funding)
    review = dict(lane="live/owner-demo/" + lane.name, account="demo", strategy="Momentum", book=book)
    if initial:
        review["book"] = dict(contract="desk-" + identity, strategy="Momentum",
                              funding=dict(action="DESK_INITIAL", allocation_id="book", grant_sha256="g"))
        activation = dict(book=book, review_sha256=_digest("binding", book))
        (folder / (identity + ".activation.json")).write_text(json.dumps(activation), encoding="utf8")
    review["review"] = _digest("binding", review["book"])
    for suffix, data in (
        (".submitted", dict(review_sha256=review["review"])),
        ("", dict(kind="CONTINUOUS", expires_at="2030-01-02T03:04:05Z")),
        (".review", review), (".result", dict(status="CONTRACT_COMMITTED", contract=book["contract"])),
    ):
        (folder / (identity + suffix + ".json")).write_text(json.dumps(data), encoding="utf8")


def native_page():
    strategy = dict(id="1"*64, instrument="BTCUSDT", state="FILLED", quantity="0.01", filled="0.01",
                    created_ns="1797868531956459000", side="BUY", price="92000",
                    _activity_rank=0, _strategy_id="Momentum",
                    _capital_owner=dict(strategy_id="Momentum", allocation_id="book", grant_id="pool",
                                        grant_generation=2, contract_id="original-1", generation=1, execution_id=None))
    manual = dict(id="2"*64, _request_id="ticket", instrument="ETHUSDT", quantity="1", filled="0",
                  created_ns="1797868465956459000", side="SELL", price="2800",
                  state="ACKED", revision="v1", cancelable=True)
    return dict(status="OK", complete=True, revision="f0-ef", scope=dict(account="demo", writer_instance_id="w1"),
                unverified=[], orders=[strategy, manual],
                requests=[dict(request_id="ticket", order_id=manual["id"], state="ACKED", available_actions=["CANCEL"])])


def original_status(operator, cli, lane, identity, order):
    operator._current_lane = Mock(return_value=lane)
    cli.TemporaryDirectory = tempfile.TemporaryDirectory
    cli.desk_contract_binding.return_value = "binding"
    service = dict(mode="LIVE_CONTROLLED", domain=dict(account="demo", product="SPOT", instrument="BTCUSDT"),
                   execution_risk=dict(manual_operator="manual"))
    cli.document.side_effect = lambda path: service if path == lane / "service.json" else json.loads(
        path.read_text(encoding="utf8"))
    cli.native.return_value = dict(status="OK", strategy="Momentum", contract="original-1", restored=True,
                                   order_scope="SELECTED_ORDER", capital_stop_generation=None, orders=[order])
    return operator.manage(dict(id=identity, operation="STATUS", order=order["id"]))


class AccountOrders(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.operator, self.cli, self.lane, self.folder = fixture(root)
        self.identity = "b"*32

    def test_registered_lane_scopes_pages(self):
        self.cli.personal_control.return_value = native_page()
        page = self.operator.activity("demo", "f0-ef:after")
        self.assertEqual(page["scope"]["lane_id"], self.lane.name)
        self.assertEqual(page["orders"][0]["_capital_owner"]["contract_id"], "original-1")
        self.assertEqual(page["orders"][1]["_request_id"], page["requests"][0]["request_id"])
        self.assertEqual(page["orders"][1]["id"], page["requests"][0]["order_id"])
        self.assertEqual(self.cli.personal_control.call_args.args[:2], (self.lane, "ACCOUNT_ACTIVITY"))
        self.assertEqual(self.cli.personal_control.call_args.kwargs["cursor"], "f0-ef:after")
        self.cli.personal_control.return_value["scope"]["account"] = "other"
        result = self.operator.activity("demo")
        self.assertEqual(result["orders"], [])
        self.assertFalse(result["complete"])

    def test_activity_preserves_each_refusal_with_its_own_order(self):
        raw = native_page()
        strategy, manual = raw["orders"]
        strategy.update(state="PROVEN_NOT_SENT", failure=dict(
            source="local", stage="GATEWAY_BEFORE_WRITE", category="RATE_LIMITED"))
        manual.update(state="PROVEN_NOT_SENT", cancelable=False, failure=dict(
            source="local", stage="SERVICE_BEFORE_HANDOFF", category="DEADLINE_EXPIRED"))
        raw["requests"][0].update(state="PROVEN_NOT_SENT", available_actions=[])
        raw["requests"].append(dict(request_id="other", state="REJECTED",
                                    failure=dict(source="local", stage="ADMISSION", category="FEE_LIMIT")))
        self.cli.personal_control.return_value = raw
        page = self.operator.activity("demo")
        self.assertEqual([(row["id"], row["failure"]) for row in page["orders"]],
                         [(row["id"], row["failure"]) for row in raw["orders"]])
        self.assertEqual(page["requests"][1]["failure"], raw["requests"][1]["failure"])
        self.cli.write.assert_not_called()

    def test_pending_filter_requires_bound_native_reply(self):
        raw = native_page()
        self.cli.personal_control.return_value = raw
        # A previous Service may ignore the filter. Never treat its first page as the inbox.
        self.assertEqual(self.operator.activity("demo", pending_only=True)["reason"], "ACTIVITY_REPLY_INVALID")
        raw.update(pending_only=True, requests=[], orders=[dict(raw["orders"][0], state="UNKNOWN")])
        with patch.dict("os.environ", MYRMEON_OPERATOR_ROOT=str(self.operator.root)), \
                patch("operator_live.Operator", return_value=self.operator):
            page = handle(self.operator.root, "activity", dict(
                account="demo", cursor="p0:after", pending_only=True))
        self.assertTrue(page["pending_only"])
        self.assertEqual(page["orders"][0]["_capital_owner"]["contract_id"], "original-1")
        self.assertEqual(self.cli.personal_control.call_args.kwargs, dict(
            cursor="p0:after", limit=25, account_id="demo", pending_only=True))
        raw["scope"]["account"] = "other"
        self.assertEqual(self.operator.activity("demo", pending_only=True)["reason"], "ACTIVITY_REPLY_INVALID")
        with self.assertRaises(ValueError):
            self.operator.activity("demo", pending_only=1)
        self.cli.write.assert_not_called()

    def test_waiting_terms_and_withdrawal_use_the_original_request(self):
        waiting = dict(state="WAITING", available_actions=["WITHDRAW"], write="NOT_STARTED")
        first = dict(waiting, request_id="first", original_terms=dict(
            instrument="BTCUSDT", side="BUY", price="100", quantity="0.12345678",
            quantity_kind="BASE", order_type="LIMIT", time_in_force="GTC", deadline_ns="1900000000123456789"))
        second = dict(waiting, request_id="second", original_terms=dict(
            first["original_terms"], side="SELL", quantity="0.22", price="101"))
        old = dict(waiting, request_id="old")
        page = dict(native_page(), orders=[], requests=[second, first, old])
        self.cli.personal_control.return_value = page
        projected = self.operator.activity("demo")
        self.assertEqual(projected["requests"], [second, first, old])
        self.assertNotIn("original_terms", projected["requests"][2])
        self.cli.personal_control.reset_mock()
        self.operator.manage(dict(account="demo", operation="WITHDRAW", request_id="first"))
        self.cli.personal_control.assert_called_once_with(self.lane, "WITHDRAW", "first")

    def test_unavailable_manual_index_is_not_empty_history(self):
        self.cli.personal_control.side_effect = ValueError("denied")
        page = self.operator.activity("demo")
        self.assertEqual(page["reason"], "ACTIVITY_QUERY_UNAVAILABLE")
        self.assertFalse(page["complete"])
        self.cli.personal_control.assert_called_once()
        self.cli.write.assert_not_called()

    def test_distinct_generations_and_initial_activation(self):
        submission(self.folder, self.lane, self.identity, initial=True)
        submission(self.folder, self.lane, "c"*32, generation=2)
        rows = {r["id"]: r for r in self.operator.submitted()}
        first = rows[self.identity]
        self.assertEqual(first["contract_id"], "desk-" + self.identity)
        self.assertEqual(first["order_binding"], dict(contract_id="original-1", generation=1,
                         grant_id="pool", grant_generation=2, lane_id=self.lane.name))
        self.assertEqual(rows["c"*32]["order_binding"]["generation"], 2)
        self.cli.native.assert_not_called()

    def test_status_uses_only_original_activation_and_selected_order(self):
        submission(self.folder, self.lane, self.identity, initial=True)
        submission(self.folder, self.lane, "c"*32, generation=2)
        order = native_page()["orders"][0]
        before = set(self.folder.iterdir())
        reply = original_status(self.operator, self.cli, self.lane, self.identity, order)
        self.assertEqual(set(self.folder.iterdir()), before)
        self.assertEqual(reply["order_scope"], "SELECTED_ORDER")
        self.assertEqual(reply["id"], self.identity)
        self.cli.write.assert_called_once()
        self.assertEqual(self.cli.write.call_args.args[1],
                         dict(operation="STATUS", contract="original-1", order=order["id"]))

    def test_conflicting_or_missing_activation_is_never_replaced_by_current(self):
        for key, wrong in (("strategy", "Other"), ("contract", "replacement"), ("generation", True),
                           ("grant", 0), ("grant_sha256", "other"), ("allocation_id", "foreign")):
            with self.subTest(key=key):
                submission(self.folder, self.lane, self.identity, initial=True)
                path = self.folder / (self.identity + ".activation.json")
                data = json.loads(path.read_text(encoding="utf8"))
                book = data["book"]
                (book if key in book else book["funding"])[key] = wrong
                path.write_text(json.dumps(data), encoding="utf8")
                self.assertNotIn("order_binding", self.operator.submitted()[0])
        path.unlink()
        self.assertNotIn("order_binding", self.operator.submitted()[0])


if __name__ == "__main__":
    unittest.main()
