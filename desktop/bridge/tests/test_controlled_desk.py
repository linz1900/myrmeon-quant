"""Offline desktop handoff. Native replies are synthetic and no account store is opened."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / folder) for folder in ("desktop/bridge", "tests", "mcp")]
import operator_live
import test_desk_contract as desk
import workbench_bridge as bridge

cli = desk.cli


class ControlledDesk(unittest.TestCase):
    def setUp(self):
        self.d = d = desk.DeskContract()
        self.addCleanup(d.doCleanups)
        d.setUp()
        self.config = d.lane / "config"
        d.lane = self.config / "personal/live/owner-acct-sim" / ("a" * 24)
        d.lane.mkdir(parents=True)
        (d.lane / "boot").write_bytes(b"local")
        self.enterContext(patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(self.config),
                                     MYRMEON_MCP_CONTROL_CONFIG=str(self.config / "control.json")))
        for key in ("MYRMEON_AGENT_CONTROL", "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE", "MYRMEON_OPERATOR_ROOT"):
            os.environ.pop(key, None)
        self.enterContext(patch.object(operator_live.Operator, "cli", return_value=cli))
        self.enterContext(patch.object(cli, "native", side_effect=self.native))
        self.enterContext(patch.object(cli, "live_account", side_effect=AssertionError("unexpected LIVE route")))
        common = dict(mode="LIVE_CONTROLLED", timeline="test", token="local", control_token="private",
                      boot_file=str(d.lane / "boot"))
        d.svc.update(common, bind="127.0.0.1:3000")
        d.svc["domain"].update(risk_domain="local")
        d.svc["venue"].update(adapter="BINANCE_NATIVE_LOOPBACK", addr="127.0.0.1:3001")
        self.control = dict(common, principal="private-operator", control_addr=d.svc["bind"], scope="binance-BTCUSDT")
        self.account = dict(environment="LIVE_CONTROLLED", state="CONFIGURED", live_enabled=False,
                            venue="binance", product="SPOT", revision=1, account_id="acct-sim", credential_ref="acct-sim")
        d.status.pop("desk_binding")
        d.status.update(controlled_desk_binding=d.fixture.binding, controlled_service_sha256=cli._desk_digest(d.svc))
        d.fixture.grant["principal_source"].update(mode="LIVE_CONTROLLED", strategies_by_task={"trend": ["A"]})
        d.request["manifest"]["strategy_id"] = "B"
        d.request["program"]["rules"] = [dict(action=dict(kind="SET_STATE"))]
        d.intent.update(execution=dict(d.request["execution_scope"], base="BTC", quote="USDT"),
                        max_position_notional="1000",
                        expires_at=datetime.fromtimestamp(d.expiry / 1e9, timezone.utc).isoformat(timespec="seconds"))
        for name in ("supervisor", "journal", "reader"):
            cli.write(d.lane / (name + ".json"), {})
        self.save()

    def save(self):
        for folder in (self.config, self.d.lane):
            (folder / "service.json").write_text(json.dumps(self.d.svc), encoding="utf8")
            (folder / "control.json").write_text(json.dumps(self.control), encoding="utf8")

    def native(self, name, *args, **kwargs):
        self.assertEqual(name, "myrmeon-control")
        if args == ("credentials", "status"):
            return dict(ok=True, accounts=[self.account])
        if args == ("--config", str(self.d.lane / "control.json"), "--action", "status"):
            return dict(type="STATUS_REPORT", account_id="acct-sim", risk_domain="local", scope="binance-BTCUSDT",
                        mode="LIVE_CONTROLLED", writer_instance_id="owner", boot_namespace="local", writer_epoch=1,
                        economic_restore_complete=True, send_control="AUTHORIZED",
                        responsibilities=dict(risk=dict(account_watch=dict(trusted=True),
                                                        account_runtime=dict(sync_ready=True))))
        self.assertEqual(args[:-1], ("--config", str(self.config / "control.json"), "--action", "capital",
                                     "--principal", "private-operator", "--request"))
        self.assertEqual(cli.document(Path(args[-1])), {"action": "STATUS"})
        return self.d.status

    def review(self):
        return bridge.manual_live_review(dict(account="acct-sim", intent=self.d.intent))

    def test_explicit_controlled_desk_can_add_strategy_once_without_live_registration(self):
        row, = bridge.personal_accounts({})["accounts"]
        self.assertEqual(row["service_status"], "available")
        self.assertNotIn("stop_registration", row)
        review = self.review()
        self.assertTrue(review["adds_strategy"])
        params = {k: review[k] for k in ("id", "review_sha256")}
        self.assertEqual(bridge.manual_live_confirm(params)["status"], "CONTRACT_COMMITTED")
        with self.assertRaisesRegex(ValueError, "Already submitted"):
            bridge.manual_live_confirm(params)
        self.assertEqual([call["action"] for call in self.d.calls if call["action"] != "STATUS"],
                         ["PREFLIGHT", "CONFIRM_CONTRACT"])

    def test_proposal_requires_one_exact_submitted_book_even_after_archive(self):
        import myrmeon_proposals as inbox
        data = self.config / "proposal-test"
        data.mkdir()
        self.enterContext(patch.dict(os.environ, MYRMEON_DATA_ROOT=str(data)))
        d = self.d
        draft = dict(schema="myrmeon-manual-contract/1", account="acct-sim", strategy=d.request,
                     execution=d.intent["execution"], validity=dict(expires_at=d.intent["expires_at"]),
                     limits=dict(max_order="25", max_position_notional="1000", fee_upper_bps=10))
        key = inbox.push(data, "research", draft)["proposal_id"]
        lookup = lambda: inbox.resolve_receipt(data, self.config, "research", "acct-sim", key)
        review = bridge.manual_live_review(dict(account="acct-sim", intent=draft, proposal_id=key))
        self.assertIsNone(lookup())
        params = {k: review[k] for k in ("id", "review_sha256")}
        self.assertEqual(bridge.manual_live_confirm(params)["status"], "CONTRACT_COMMITTED")
        identity = review["id"]
        self.assertEqual(lookup(), identity)
        self.assertIsNone(inbox.resolve_receipt(data, self.config, "another", "acct-sim", key))
        self.assertIsNone(inbox.resolve_receipt(data, self.config, "research", "other", key))
        inbox.desktop(data, "archive", key)
        before = list(d.calls)
        with patch.object(inbox, "file_lock", side_effect=AssertionError("query opened lock")):
            self.assertEqual(lookup(), identity)
        self.assertEqual(before, d.calls)
        folder = self.config / "personal/manual-contracts"
        from types import SimpleNamespace
        import myrmeon_mcp_live_read as live
        op = operator_live.PersonalOperator(self.config, bridge.ROOT)
        op.bridge = bridge
        ctx = SimpleNamespace(account="acct-sim", config=self.config, lane=d.lane, operator=op,
                              desktop=operator_live)
        server = SimpleNamespace(DATA_ROOT=data, PRINCIPAL="research")
        book = cli.document(folder / (identity + ".review.json"))["book"]
        snapshot = dict(status="OK", strategy=book["strategy"], contract=book["contract"], restored=True,
                        capital_stop_generation=book["generation"], revision="1"*64,
                        orders=[dict(id="2"*64, state="ACKED")])
        def read_status(name, *args, **kwargs):
            if "operator-contract" not in args:
                return self.native(name, *args, **kwargs)
            self.assertEqual(name, "myrmeon-control")
            self.assertEqual(cli.document(Path(args[args.index("--request")+1])),
                             dict(operation="STATUS", contract=book["contract"]))
            return snapshot
        with patch.object(cli, "native", side_effect=read_status):
            result = live._contract(server, ctx, dict(proposal_id=key))
            self.assertEqual(result["receipt_id"], identity)
            self.assertEqual(result["contract_id"], book["contract"])
            self.assertEqual(result["generation"], book["generation"])
            self.assertEqual(result["orders"][0]["id"], "2"*64)
            snapshot["capital_stop_generation"] += 1
            with self.assertRaisesRegex(ValueError, "LIVE_CONTRACT_UNVERIFIED"):
                live._contract(server, ctx, dict(proposal_id=key))
        for suffix, change in (
            (".json", lambda doc: doc.update(max_order="26")),
            (".review.json", lambda doc: doc["book"].update(generation=77)),
            (".review.json", lambda doc: doc.update(account="another")),
            (".submitted.json", lambda doc: doc.update(review_sha256="f"*64)),
        ):
            path = folder / (identity + suffix)
            original = path.read_bytes()
            edited = json.loads(original)
            change(edited)
            path.write_text(json.dumps(edited), encoding="utf8")
            with self.assertRaises(ValueError):
                lookup()
            path.write_bytes(original)
        second = "b" * 32
        intent = cli.document(folder / (identity + ".json"))
        recorded = cli.document(folder / (identity + ".review.json"))
        recorded.pop("proposal_link")
        attempt = cli.document(folder / (identity + ".submitted.json"))
        link = inbox.reviewed_origin(data, key, draft, second, recorded, intent)
        self.assertIsNone(link)  # An archived source cannot produce a new link.
        # A distinct valid binding for the same origin cannot be chosen by recency.
        linked = inbox._receipt_pin(key, second, recorded, intent)
        cli.write(folder / (second + ".json"), intent)
        cli.write(folder / (second + ".review.json"), dict(recorded, proposal_link=linked))
        cli.write(folder / (second + ".submitted.json"), dict(attempt, proposal_link=linked))
        self.assertIsNone(lookup())
        self.assertEqual([m["action"] for m in d.calls if m["action"] != "STATUS"],
                         ["PREFLIGHT", "CONFIRM_CONTRACT"])

    def test_controlled_order_index_uses_the_same_private_writer(self):
        reply = dict(status="OK", scope=dict(account="acct-sim"), revision=45, complete=True,
                     orders=[dict(_strategy_id="second", quantity="6", state="ACKED")], requests=[], unverified=[])
        with patch.object(cli, "personal_control", return_value=reply) as read:
            page = bridge.personal_activity(dict(account="acct-sim"))
            self.assertEqual(read.call_args.args[:2], (self.d.lane, "ACCOUNT_ACTIVITY"))
            self.assertEqual(page["orders"][0]["qty"], "6")
            with patch.dict(self.d.status, controlled_service_sha256="b" * 64):
                denied = bridge.personal_activity(dict(account="acct-sim"))
            self.assertEqual(denied["reason"], "ACCOUNT_BINDING_UNVERIFIED")
            self.assertEqual(denied["orders"], [])
            read.assert_called_once()

    def test_lost_activation_reply_only_queries_the_original_command(self):
        review = self.review()
        params = {k: review[k] for k in ("id", "review_sha256")}
        self.d.outcome = "UNKNOWN"
        with self.assertRaises(ValueError):
            bridge.manual_live_confirm(params)
        command = self.d.calls[-1]["command"]
        for change in (dict(mode="LIVE"), dict(quote="OTHER")):
            with self.subTest(change=change), patch.dict(self.d.svc, change):
                self.save()
                with self.assertRaisesRegex(ValueError, "original service"):
                    bridge.manual_live_manage(dict(operation="BOOK_STATUS", id=review["id"]))
        self.save()
        self.d.status.update(receipts=[], current_contracts=[])
        with patch.dict(self.d.fixture.grant, revoked=True):
            result = bridge.manual_live_manage(dict(operation="BOOK_STATUS", id=review["id"]))
        self.assertEqual(result["stages"]["activate"]["status"], "UNKNOWN")
        self.assertEqual(self.d.calls[-1]["action"], "STATUS")
        self.assertEqual(self.d.calls[-1]["desktop_commands"], [command])
        with self.assertRaisesRegex(ValueError, "Already submitted"):
            bridge.manual_live_confirm(params)
        self.assertEqual(sum(call["action"] == "CONFIRM_CONTRACT" for call in self.d.calls), 1)

    def test_recheck_original_grant_endpoint_and_native_identity_before_confirm(self):
        review = self.review()
        for row, changes in ((self.account, dict(environment="LIVE", live_enabled=True)),
                             (self.account, dict(revision=2)), (self.account, dict(live_enabled=True)),
                             (self.d.status, dict(controlled_service_sha256="b" * 64)),
                             (self.d.status, dict(controlled_desk_binding="b" * 64)),
                             (self.d.fixture.grant, dict(revoked=True)),
                             (self.d.status["capital"], dict(grant_expired=True)),
                             (self.control, dict(principal="other")),
                             (self.d.svc, dict(capital_fixture_authority_dir="other")),
                             (self.d.svc["venue"], dict(fixture_credentials={})),
                             (self.d.svc["venue"], dict(addr="192.0.2.1:3001"))):
            with self.subTest(change=changes), patch.dict(row, changes), self.assertRaises(ValueError):
                self.save()
                bridge.manual_live_confirm({k: review[k] for k in ("id", "review_sha256")})
        self.assertFalse(any(call["action"] == "CONFIRM_CONTRACT" for call in self.d.calls))
        self.assertFalse(list((self.config / "personal/manual-contracts").glob("*.submitted.json")))

    def test_wrong_workspace_and_delegated_profiles_cannot_activate(self):
        for key in ("MYRMEON_AGENT_CONTROL", "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE"):
            with patch.dict(os.environ, {key: "private"}), self.assertRaises(ValueError):
                self.review()
        (self.d.lane / "control.json").write_text(json.dumps(dict(self.control, token="other")), encoding="utf8")
        with self.assertRaisesRegex(ValueError, "workspace"):
            self.review()
        self.assertEqual(self.d.calls, [])
