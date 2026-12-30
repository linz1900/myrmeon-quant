"""Read-only Trading Records pages. All files and native replies are synthetic."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import workbench_bridge as bridge
from test_contract_ledger import AT, ORDER, history_reply


class LaneHistory(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.lane = root / "preview"
        self.lane.mkdir()
        control = dict(mode="LIVE_CONTROLLED", control_addr="synthetic", principal="viewer")
        (self.lane / "control.json").write_text(json.dumps(control), encoding="utf8")
        self.service = dict(mode=control["mode"], logical_run="original-run",
                            domain=dict(account="demo", risk_domain="original-risk", venue="binance",
                                        product="SPOT", instrument="BTCUSDT"),
                            execution_authorizations=[dict(strategy_id="Momentum", strategy_version="1")])
        self.write_service()
        self.enterContext(patch.object(bridge, "_lanes_root", return_value=root))
        self.enterContext(patch.object(bridge, "_env", return_value=None))
        self.enterContext(patch.object(bridge, "_require_lane_reader", return_value="viewer"))
        self.enterContext(patch.object(bridge, "_control_bin", return_value="synthetic-control"))
        self.run_control = self.enterContext(patch.object(subprocess, "run"))

    def write_service(self):
        (self.lane / "service.json").write_text(json.dumps(self.service), encoding="utf8")

    def reply(self, section, offset=0, **changes):
        reply = history_reply(self.lane, section, offset)
        del reply["contract_id"]
        if section in ("orders", "fills"):
            reply["order_scope"] = "LIVE_STRATEGY"
        elif section != "decisions":
            reply.pop("order_scope")
            reply.pop("execution_metrics")
            reply["data"] = [] if section == "positions" else {}
        reply.update(logical_run="original-run", risk_domain="original-risk", journal_stream="domain:original-risk")
        reply.update(changes)
        return reply

    def page(self, section="orders", **changes):
        reply = self.reply(section, **changes)
        self.run_control.return_value = subprocess.CompletedProcess([], 0, json.dumps(reply), "")
        return bridge.METHODS["lanes.live_history"](dict(lane_id=self.lane.name, section=section, offset=0))

    def bundle(self, section="orders", offset=0, limit=25):
        pages = [dict(offset=0, limit=limit, record=self.reply(name)) for name in ("performance", "assets", "fills")]
        if offset or section not in ("performance", "assets", "fills"):
            pages.append(dict(offset=offset, limit=limit, record=self.reply(section, offset)))
        return dict(schema="myrmeon-live-history-view/1", pages=pages)

    def records(self, bundle, section="orders", offset=0, limit=25):
        self.run_control.return_value = subprocess.CompletedProcess([], 0, json.dumps(bundle), "")
        return bridge.METHODS["lanes.live_records"](dict(lane_id=self.lane.name, section=section, offset=offset, limit=limit))

    def test_one_query_for_screen_and_repeated_page(self):
        records = self.records(self.bundle("decisions", 25, 10), "decisions", 25, 10)
        self.run_control.assert_called_once()
        self.assertEqual(self.run_control.call_args.args[0],
                         ["synthetic-control", "history-live-view", str(self.lane), "decisions", "25", "10"])
        self.assertTrue(records["available"])
        self.assertEqual(records["selected"]["data"][0]["ordinal"], 26)
        self.assertEqual(records["fills"]["view"]["execution_metrics"]["fills"], 2)
        for name in ("performance", "assets", "fills"):
            self.assertEqual(records[name]["section"], name)
            self.assertEqual(records[name]["view"]["durable_prefix"], 142)
        self.service.update(execution_authorizations=[], allocations=[dict(strategy="desk-tickets")])
        self.write_service()
        bundle = self.bundle("fills")
        for page in bundle["pages"]:
            page["record"].update(strategy_id="desk-tickets", strategy_version=None)
        bundle["pages"][2]["record"]["order_scope"] = "LIVE_MANUAL_BOOK"
        manual = self.records(bundle, "fills")
        self.assertEqual(self.run_control.call_count, 2)
        self.assertEqual(manual["selected"], manual["fills"])
        self.assertEqual(manual["selected"]["data"][1]["native_trade_id"], "702")

    def test_screen_rejects_mixed_snapshots_and_contract_substitution(self):
        for field, value in (("strategy_id", "other"), ("strategy_version", "2"), ("account", "other"),
                             ("logical_run", "another"), ("risk_domain", "other"), ("lane_id", "wrong"),
                             ("mode", "LIVE"), ("journal_stream", "domain:other"), ("durable_prefix", 141),
                             ("durable_digest", "b"*64), ("financial_revision", 39), ("contract_id", "original-1"),
                             ("order_scope", "LIVE_CONTRACT"), ("contract_economics", {}), ("section", "fills")):
            with self.subTest(field=field):
                bundle = self.bundle()
                bundle["pages"][-1]["record"][field] = value
                self.assertEqual(self.records(bundle),
                                 dict(available=False, error="HISTORY_REPLY_IDENTITY_MISMATCH", detail=""))
        bundle = self.bundle()
        for page in bundle["pages"]:
            page["record"]["strategy_version"] = "wrong"
        self.assertEqual(self.records(bundle), dict(available=False, error="HISTORY_REPLY_IDENTITY_MISMATCH", detail=""))

    def test_screen_requires_every_requested_page_and_original_reader(self):
        for change in (lambda reply: reply.update(schema="bad"), lambda reply: reply["pages"].pop(),
                       lambda reply: reply["pages"][0].update(offset=1), lambda reply: reply["pages"][-1].update(limit=50),
                       lambda reply: reply["pages"][0]["record"].pop("durable_digest")):
            bundle = self.bundle()
            change(bundle)
            self.assertEqual(self.records(bundle), dict(available=False, error="HISTORY_REPLY_INVALID", detail=""))
        self.run_control.reset_mock()
        with patch.object(bridge, "_require_lane_reader", return_value="other"):
            self.assertEqual(self.records(self.bundle()), dict(available=False, error="LANE_ACCESS_DENIED", detail=""))
        self.run_control.assert_not_called()

    def test_original_strategy_and_manual_history_preserve_runtime_fields(self):
        orders = self.page()
        self.assertTrue(orders["available"])
        self.assertEqual(self.run_control.call_args.args[0],
                         ["synthetic-control", "history-live", str(self.lane), "orders", "0", "25"])
        self.assertEqual(orders["mode"], "LIVE_CONTROLLED")
        self.assertEqual(orders["data"][0]["id"], ORDER)
        self.assertEqual(orders["view"]["data"][0]["created_logical_ns"], str(AT - 1_000_000_000))
        self.assertEqual(orders["view"]["journal_stream"], "domain:original-risk")
        self.assertEqual(orders["view"]["durable_prefix"], 142)
        decisions = self.page("decisions")
        self.assertTrue(decisions["available"])
        self.assertEqual(decisions["next_offset"], 25)
        self.assertNotIn("order_scope", decisions["view"])
        self.service.update(execution_authorizations=[], allocations=[dict(strategy="desk-tickets")])
        self.write_service()
        manual = self.page("fills", strategy_id="desk-tickets", strategy_version=None, order_scope="LIVE_MANUAL_BOOK")
        self.assertTrue(manual["available"])
        self.assertEqual([fill["native_trade_id"] for fill in manual["data"]], ["701", "702"])

    def test_mismatched_service_or_contract_is_never_displayed(self):
        for field, value in (("lane_id", "another"), ("account", "other"), ("mode", "LIVE"),
                             ("logical_run", "replacement"), ("risk_domain", "other"),
                             ("journal_stream", "domain:other"), ("logical_run", None),
                             ("status", "OK"), ("order_scope", "LIVE_CONTRACT"),
                             ("contract_id", "original-1"), ("contract_economics", {})):
            with self.subTest(field=field, value=value):
                self.assertEqual(self.page(**{field: value}),
                                 dict(available=False, error="HISTORY_REPLY_IDENTITY_MISMATCH", detail=""))

    def test_account_replaced_after_selection_does_not_route_to_new_owner(self):
        select = bridge._authorized_lane

        def replace_service(lane_id):
            selected = select(lane_id)
            self.service["domain"]["account"] = "other"
            self.write_service()
            return selected

        with patch.object(bridge, "_authorized_lane", side_effect=replace_service):
            self.assertEqual(self.page(account="other"),
                             dict(available=False, error="HISTORY_REPLY_IDENTITY_MISMATCH", detail=""))
        self.run_control.assert_not_called()

    def test_missing_service_identity_stops_before_native_read(self):
        del self.service["domain"]["risk_domain"]
        self.write_service()
        self.assertEqual(self.page(), dict(available=False, error="LIVE_LANE_CONFIG_INVALID", detail=""))
        self.run_control.assert_not_called()


if __name__ == "__main__":
    unittest.main()
