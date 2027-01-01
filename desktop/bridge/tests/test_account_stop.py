"""Synthetic registered owner. No installed profiles, native account or venue."""
from pathlib import Path
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "desktop/bridge"), str(ROOT / "release/runtime")]
import Myrmeon as cli
from operator_live import ACCOUNT_STOP, LOCK, Operator, PersonalOperator
from workbench_bridge import METHODS


class AccountStop(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(root)))
        os.environ.pop("MYRMEON_OPERATOR_ROOT", None)
        os.environ.pop("MYRMEON_AGENT_CONTROL", None)
        self.enterContext(patch.object(Operator, "cli", return_value=cli))
        self.enterContext(patch.object(cli, "native", side_effect=self.native))
        self.enterContext(patch.object(cli, "local_database_issue", return_value="RECOVERY_DB_UNREACHABLE"))
        self.lane = root / "personal/live/owner-demo" / ("a" * 24)
        self.lane.mkdir(parents=True)
        common = dict(token="private-handshake", control_token="private-control", mode="LIVE",
                      boot_file=str(self.lane / "boot"), timeline="private-timeline")
        self.svc = dict(common, quote="USDT", account_schema="myrmeon-account/2", bind="127.0.0.1:1234",
                        domain=dict(account="demo", venue="binance", product="SPOT",
                                    instrument="PAIR", risk_domain="original"),
                        venue=dict(credential_revision=3), execution_risk=dict(manual_operator="private-operator"),
                        account_policy=dict(schema="personal-policy/1"), execution_authorizations=[])
        self.control = dict(common, principal="private-operator", control_addr=self.svc["bind"], scope="binance-PAIR")
        cli.write(self.lane / "control.json", self.control)
        cli.write(self.lane / "service.json", self.svc)
        digest = cli._desk_digest(self.svc)
        self.row = dict(account_id="demo", revision=3, live_enabled=True, state="CONFIGURED",
                        environment="LIVE", venue="binance", product="SPOT",
                        service_config=str(self.lane / "service.json"), registered_revision=3,
                        registered_risk_domain="original", registered_lane_sha256=digest, approved_lane_sha256=digest)
        self.command = "f" * 32
        identity = dict(mode="LIVE", scope="binance-PAIR", risk_domain="original", account_id="demo",
                        writer_instance_id="writer", boot_namespace="boot", writer_epoch=4)
        self.status = dict(identity, type="STATUS_REPORT", economic_restore_complete=True,
                           stopped=True, gateway_stopped=True, stop_reason="maintenance-upgrade-one",
                           effective_stop_command_id="maintenance", stop_durability=True,
                           journal_stop_durable=True, economic_stop_sequence=41)
        self.ack = dict(identity, type="STOP_ACK", command_id=self.command, status="STOPPED", reason=ACCOUNT_STOP,
                        memory_gate_closed=True, gateway_stopped=True, durable_ack=True,
                        economic_stop_sequence=42, journal_stop_durable=False)
        self.dispatched = []
        self.reads = 0

    def native(self, name, *args, timeout):
        self.assertEqual(name, "myrmeon-control")
        if args == ("credentials", "status"):
            return {"accounts": [self.row]}
        self.assertEqual(args[:3], ("--config", str(self.lane / "control.json"), "--action"))
        if args[3] == "account-refresh":
            self.assertEqual(args[4:], ("--command-id", "writer"))
            return self.refresh_reply
        if args[3] == "status":
            self.reads += 1
            reply = self.status
        else:
            self.assertEqual(args[3:-1], ("stop", "--reason", ACCOUNT_STOP, "--command-id",
                                           self.command, "--account-stop-binding"))
            self.dispatched.append(json.loads(args[-1]))
            reply = self.ack
        if isinstance(reply, Exception):
            raise reply
        return reply

    def listing(self):
        row, = METHODS["personal.accounts"]({})["accounts"]
        self.assertNotIn("private-", json.dumps(row))
        self.assertNotIn(str(self.lane), json.dumps(row))
        return row

    def params(self):
        return dict(account="demo", target=self.listing()["stop_target"], command_id=self.command)

    def stop(self, params):
        return METHODS["personal.account_stop"](params)

    def test_shared_cash_shortfall_only_uses_exact_known_balances(self):
        row = dict(reason="INSUFFICIENT_FUNDS", reserve="15", available="5", quote="USDT")
        self.assertIn("还差 10 USDT", cli.personal_shortfall(row, True))
        self.assertIn("short by 10.00000001 USDT", cli.personal_shortfall(dict(row, reserve="15.00000001"), False))
        for change in (dict(reason="RISK_LIMIT"), dict(available=None), dict(available="15"), dict(quote="")):
            self.assertIsNone(cli.personal_shortfall(dict(row, **change), True))

    def test_refresh_pins_read_to_original_writer_and_does_not_resume(self):
        self.status.update(restore_epoch=4, resumed_strategies=["B"])
        self.refresh_reply = dict(self.status, refresh_ticket=7)
        with patch("workbench_bridge._control", return_value=dict(account_id="demo", identity_comparison="MATCH")):
            response = METHODS["accounts.refresh"]({"account":"demo"})
            self.assertTrue(response["ok"])
            self.assertEqual(response["local"], dict(state="queued",writer="writer",ticket=7,epoch=4,revision=3))
            self.status["responsibilities"] = {"risk":{"account_watch":{
                "account":"demo","epoch":4,"state":"MATCHED","read_finished":7,
                "read_matched":7,"trusted":True,"remaining_ns":10_000_000_000,"cash":{"reserved":"15","available":"5","asset":"USDT","financial_revision":4,
                "desk_free":"4","shared_free":"1","ledger_free":"5","venue_free":"6"}}}}
            current = self.listing()
            self.assertEqual(current["local_read"]["cash"]["available"], "5")
            self.assertIsInstance(current["local_read"]["expires_at_ms"], int)
            watch = self.status["responsibilities"]["risk"]["account_watch"]
            with patch.dict(self.status, economic_revision=4):
                self.assertEqual(self.listing()["local_read"]["cash"]["available"], "5")
            for revision in (5, None, True):
                with patch.dict(self.status, economic_revision=revision):
                    changed = self.listing()
                    self.assertIsNone(changed["local_read"]["cash"])
                    self.assertEqual(changed["service_status"], current["service_status"])
                    self.assertEqual(changed["allowed_actions"], current["allowed_actions"])
            for change in (dict(read_matched=6), dict(read_finished=None, read_matched=None),
                           dict(read_finished=1, read_matched=True)):
                with patch.dict(watch, change):
                    read = self.listing()["local_read"]
                    self.assertFalse(read["trusted"])
                    self.assertIsNone(read["cash"])
            for change in (dict(asset="EUR"), dict(available="5.00000001"), dict(available="1e-6"),
                           dict(venue_free="4.99999999"), dict(shared_free="0.99999999")):
                with patch.dict(watch["cash"], change):
                    self.assertIsNone(self.listing()["local_read"]["cash"])
            with patch.dict(self.status["responsibilities"]["risk"]["account_watch"], remaining_ns=0):
                self.assertIsNone(self.listing()["local_read"]["cash"])
            self.assertEqual(current["resumed_strategies"], ["B"])
            self.assertTrue(current["service_control"]["stopped"])
            self.refresh_reply.update(writer_instance_id="successor")
            self.assertEqual(METHODS["accounts.refresh"]({"account":"demo"})["local"]["state"], "unavailable")
            self.refresh_reply = dict(self.status, refresh_ticket=8)
            self.status["responsibilities"]["risk"]["account_watch"]["epoch"] = 3
            self.assertNotIn("local_read", self.listing())
            self.assertEqual(self.dispatched, [])

    def test_refresh_reports_local_and_exchange_failures_independently(self):
        self.status.update(restore_epoch=4)
        self.refresh_reply = dict(self.status, refresh_ticket=9)
        with patch("workbench_bridge._control", return_value=dict(account_id="demo",identity_comparison="UNOBSERVED")):
            result = METHODS["accounts.refresh"]({"account":"demo"})
            self.assertFalse(result["ok"])
            self.assertEqual(result["local"]["ticket"],9)
        self.status = ValueError("offline")
        with patch("workbench_bridge._control", return_value=dict(account_id="demo", identity_comparison="MATCH")):
            result = METHODS["accounts.refresh"]({"account":"demo"})
            self.assertTrue(result["ok"])
            self.assertEqual(result["local"]["state"],"unavailable")
        self.assertEqual(self.dispatched, [])

    def test_escalate_maintenance_without_receipt_grant_or_contract(self):
        row = self.listing()
        self.assertEqual(row["service_status"], "maintenance_stopped")
        self.assertFalse(row["stop_observation"]["emergency"])
        params = self.params()
        with LOCK:  # even while a different operator action is pending
            reply = self.stop(params)
            self.assertEqual(self.stop(params)["command_id"], self.command)
        self.assertEqual(len(self.dispatched), 2)
        self.assertEqual(self.dispatched[0], dict(scope="binance-PAIR", mode="LIVE", account_id="demo",
                         risk_domain="original", writer_instance_id="writer", boot_namespace="boot",
                         writer_epoch=4, control_sha256=cli._desk_digest(self.control)))
        self.assertEqual(reply["registration"], self.row["registered_lane_sha256"])
        evidence = reply["evidence"]
        self.assertTrue(evidence["emergency"] and evidence["service_closed"] and evidence["gateway_closed"])
        self.assertTrue(evidence["local_revoked"])
        self.assertFalse(evidence["journal_persisted"])
        self.assertEqual(evidence["sequence"], "42")
        self.assertFalse((self.lane / "stop-commands").exists())
        self.assertFalse((self.lane.parents[2] / "manual-contracts").exists())

    def test_disconnected_status_does_not_prevent_dispatch_or_invent_evidence(self):
        self.status = subprocess.TimeoutExpired("status", 3)
        params = self.params()
        self.ack = subprocess.TimeoutExpired("stop", 12)
        reply = self.stop(params)
        self.assertIsNone(reply["evidence"])
        self.assertEqual(self.reads, 1)
        self.assertEqual(len(self.dispatched), 1)
        self.assertNotIn("writer_epoch", self.dispatched[0])
        self.assertEqual(self.dispatched[0]["risk_domain"], "original")

    def test_degraded_ack_and_current_status_during_blocked_recovery(self):
        self.ack.update(status="DEGRADED", durable_ack=False, journal_stop_durable=False)
        self.status.update(economic_restore_complete=False, restore_reason="MISSING_VENUE_TAPE")
        with patch.object(cli, "_recovery_evidence", return_value=(["VENUE_TAPE"], ["SPOT_OPEN_SET_MISMATCH"])):
            evidence = self.stop(self.params())["evidence"]
            self.assertFalse(evidence["local_revoked"])
            self.assertFalse(evidence["journal_persisted"])
            self.status.update(effective_stop_command_id=self.command, stop_reason=ACCOUNT_STOP,
                               stop_durability=False, economic_stop_sequence=42)
            row = self.listing()
        self.assertEqual(row["service_status"], "needs_review")
        self.assertEqual(row["missing_evidence"], ["VENUE_TAPE"])
        self.assertEqual(row["recovery_conflicts"], ["SPOT_OPEN_SET_MISMATCH"])
        now = row["stop_observation"]
        self.assertTrue(now["emergency"] and now["journal_persisted"])
        self.assertFalse(now["local_revoked"])
        self.assertEqual(now["command_id"], self.command)
        self.assertEqual(len(self.dispatched), 1)

    def test_reader_binds_subscribers_by_alias(self):
        from operator_live import _market_reader_rows
        status = dict(market=dict(readers=[dict(last_input_ns="1800000000000000000", delivery_ms=17,
            gaps=3, open_book_gaps=1, bindings=[dict(venue="binance", product="SPOT", instrument="BTCUSDT", alias="btc")])]),
            sessions=[dict(strategy="bound", subscribed_aliases=["btc"]), dict(strategy="other", subscribed_aliases=["eth"])])
        row, = _market_reader_rows(status)
        self.assertEqual((row["strategies"], row["delivery_ms"], row["open_gaps"]), (["bound"],17,1))

    def test_diagnostic_and_refresh_baseline_are_safe_and_do_not_resume(self):
        review = dict(attempts=5, held_count=1, last_result="AWAITING_EVIDENCE",
                      last_failure="HISTORY_FEE_DENOMINATION", stage="LOCAL_HISTORY",
                      field="fee_asset", scope="HISTORY", local_ref="order-3/fill-1", retryable=False,
                      legacy_missing_position=2, legacy_missing_gross=0)
        self.status.update(economic_restore_complete=False, restore_epoch=4,
                           order_isolation=dict(review, raw="private-detail"))
        self.refresh_reply = dict(self.status, refresh_ticket=8)
        current = self.listing()
        self.assertEqual(current["service_control"]["active_stop"], "MAINTENANCE")
        self.assertEqual(current["service_control"]["order_isolation"], review)
        self.assertEqual(current["allowed_actions"], [])
        with patch("workbench_bridge._control", return_value=dict(account_id="demo", identity_comparison="MATCH")):
            reply = METHODS["accounts.refresh"]({"account":"demo"})
        self.assertEqual(reply["local"]["review_before"], review)
        notice = cli._review_notice(cli.personal_recovery_scope(self.status))
        for label in ("MAINTENANCE", "order-3/fill-1", "fee_asset", "Verify original evidence"):
            self.assertIn(label, notice)
        self.assertNotIn("private-detail", notice)
        self.status.update(stop_reason="user-emergency", order_isolation=dict(
            stage="private-detail", scope=["ORDER"], field="private-id", local_ref="fill-1 private",
            retryable=1, legacy_missing_position=-1, legacy_missing_gross=True))
        current = self.listing()
        self.assertEqual(current["service_control"]["active_stop"], "EMERGENCY")
        self.assertIsNone(current["service_control"]["order_isolation"])
        self.assertEqual(current["allowed_actions"], [])
        self.assertFalse(self.dispatched)

    def test_background_history_is_separate_until_a_shared_conflict(self):
        review = dict(held_count=1, history_attempts=3, history_status="RETRY_PENDING",
                      history_retry_after_ms=32000, history_shared_conflict=False,
                      last_result="RESERVES_RETAINED", last_failure="WALLET_LOGS_UNVERIFIED")
        self.status.update(restore_epoch=4, order_isolation=review, stopped=False, gateway_stopped=False,
                           send_control="AUTHORIZED", recovery_basis="ORDER_RESERVES_RETAINED",
                           economic_restore_complete=False, personal_review_ready=True, stop_reason=None,
                           auth_generation=1, gateway_auth_generation=1)
        current = self.listing()
        self.assertTrue(current["service_control"]["personal_review_ready"])
        self.assertEqual(current["service_control"]["order_isolation"], review)
        self.assertIn("Automatic retry pending", cli._review_notice(cli.personal_recovery_scope(self.status)))
        self.status["responsibilities"] = dict(risk=dict(account_runtime=dict(sync_ready=True),
                                                         account_watch=dict(trusted=True)))
        review.update(history_status="CONFLICT", last_failure="HISTORY_POSITION_CONFLICT",
                      scope="POSITION", shared_dependency="private-provider-text")
        current = self.listing()
        self.assertEqual(current["service_status"], "available")
        self.assertTrue(current["service_control"]["personal_review_ready"])
        self.assertNotIn("shared_dependency", current["service_control"]["order_isolation"])
        self.assertIn("Affected position restricted", cli._review_notice(cli.personal_recovery_scope(self.status)))
        self.status.update(stopped=True, gateway_stopped=True, send_control="PARENT_STOP",
                           stop_reason="maintenance-upgrade-one")
        stopped = self.listing()
        self.assertEqual(stopped["service_status"], "maintenance_stopped")
        self.assertEqual(stopped["allowed_actions"], ["resume"])
        self.assertFalse(stopped["service_control"]["personal_review_ready"])
        self.status.update(stopped=False, gateway_stopped=False, send_control="AUTHORIZED", stop_reason=None)
        review.update(history_shared_conflict=True, history_status="CONFLICT", scope="ACCOUNT",
                      last_failure="EXTERNAL_WALLET_FILL_UNRESOLVED", shared_dependency="RECOVERY_SHARED_CONFLICT")
        self.assertEqual(self.listing()["service_control"]["order_isolation"], review)
        current = self.listing()
        self.assertFalse(current["service_control"]["personal_review_ready"])
        self.assertEqual(current["service_status"], "needs_review")
        self.assertEqual(current["allowed_actions"], [])
        self.assertFalse(self.dispatched)

    def test_pending_orders_bound_to_writer_and_epoch(self):
        self.status.update(economic_restore_complete=False, restore_epoch=4, restore_reason="VENUE_RECONCILIATION_INCOMPLETE",
                           order_isolation=dict(held_count=0, attempts=2, retrying=True, retry_after_ms=1200,
                                                last_result="RETRY_PENDING", last_failure="WALLET_LOGS_UNVERIFIED"))
        path = self.lane / "service-status.recovery.json"
        diagnostic = dict(writer_instance_id="writer", current_epoch=4,
                          witness_differences=["EXTERNAL_ACCOUNT_WITNESS_REQUIRED: private-detail",
                                               "LIABILITY_COLLECTION: WALLET_FILL_HISTORY_UNVERIFIED"],
                          liability_recovery=dict(unknown_count=1, conflict_count=1, orders=[
                              dict(status="UNKNOWN", issue="invalid canonical JSON: missing string field id",
                                   client_order_id="private-id"),
                              dict(status="CONFLICT", issue="private-message")]))
        cli.write(path, diagnostic)
        row = self.listing()
        self.assertEqual(row["service_status"], "needs_review")
        self.assertEqual(row["allowed_actions"], [])
        self.assertEqual(row["service_control"]["order_isolation"], self.status["order_isolation"])
        self.assertEqual(row["service_control"]["order_review"], dict(
            unknown_count=1, conflict_count=1, reasons=["ORDER_LOOKUP_NO_ID"]))
        self.assertEqual(row["missing_evidence"], ["EXTERNAL_ACCOUNT_WITNESS_REQUIRED", "WALLET_FILL_HISTORY_UNVERIFIED"])
        self.status["order_isolation"].update(held_count=True, last_result="private-id", last_failure="private-detail")
        for stale in (dict(current_epoch=5), dict(writer_instance_id="other")):
            path.write_text(json.dumps(dict(diagnostic, **stale)), encoding="utf-8")
            row = self.listing()
            self.assertNotIn("order_review", row["service_control"])
            self.assertNotIn("held_count", row["service_control"]["order_isolation"])
            self.assertNotIn("last_failure", row["service_control"]["order_isolation"])
            self.assertEqual(row["missing_evidence"], [])
        self.assertFalse(self.dispatched)

    def test_native_personal_review_is_not_full_recovery_or_funding_permission(self):
        import time
        self.status.update(economic_restore_complete=False, restore_epoch=4, personal_review_ready=True,
                           recovery_basis="ORDER_RESERVES_RETAINED", stopped=False, gateway_stopped=False,
                           auth_generation=2, gateway_auth_generation=2, send_control="AUTHORIZED", stop_reason=None,
                           responsibilities=dict(risk=dict(account_runtime=dict(sync_ready=True))))
        deadline = time.monotonic() + 60
        for held in (0, 2):
            self.status["order_isolation"] = dict(held_count=held, last_result="RESERVES_RETAINED")
            row = self.listing()
            self.assertEqual(row["service_status"], "available")
            self.assertTrue(row["service_control"]["personal_review_ready"])
            self.assertFalse(row["service_control"]["economic_restore_complete"])
            self.assertEqual(row["service_control"]["order_isolation"]["held_count"], held)
            self.assertEqual(cli._resume_personal_locked(self.lane, deadline), self.status)
            self.assertEqual(cli._confirm_personal_status(self.lane, self.status, deadline), self.status)
            funding = {}
            PersonalOperator._service_summary(cli, self.lane, False, funding, expected_scope="binance-PAIR")
            self.assertEqual(funding["service_status"], "needs_review")
            self.assertFalse(funding["service_control"]["personal_review_ready"])
        for wrong in (dict(personal_review_ready=False), dict(personal_review_ready=1),
                      dict(economic_restore_complete=True), dict(recovery_basis="PERSONAL_LIABILITY_ONLY"),
                      dict(send_control="STOP"), dict(stopped=True), dict(gateway_stopped=True),
                      dict(gateway_auth_generation=3), dict(auth_generation=None)):
            with self.subTest(wrong=wrong), patch.dict(self.status, wrong):
                self.assertEqual(self.listing()["service_status"], "needs_review")
                with self.assertRaises(cli.RecoveryFault):
                    cli._confirm_personal_status(self.lane, self.status, deadline)
        self.assertFalse(self.dispatched)

    def test_recheck_offers_explicit_resume_only_for_eligible_writer(self):
        self.status.update(economic_restore_complete=False, restore_epoch=4, personal_review_ready=True,
                           recovery_basis="ORDER_RESERVES_RETAINED", order_isolation=dict(held_count=1),
                           send_control="AWAITING_SEND_GRANT", stop_reason=None)
        for changes, expected, actions in (
                ({}, "stopped", ["resume"]),
                (dict(send_control="PARENT_STOP", stop_reason="maintenance-upgrade-old"), "maintenance_stopped", ["resume"]),
                (dict(send_control="PARENT_STOP", stop_reason=ACCOUNT_STOP), "emergency_stopped", []),
                (dict(personal_review_ready=False), "needs_review", []),
                (dict(restore_epoch=1), "needs_review", []),
                (dict(send_control="UNKNOWN_CONTROL"), "needs_review", [])):
            with self.subTest(changes=changes), patch.dict(self.status, changes):
                row = self.listing()
                self.assertEqual(row["service_status"], expected)
                self.assertEqual(row["allowed_actions"], actions)
                self.assertFalse(row["service_control"]["personal_review_ready"])
        self.assertFalse(self.dispatched)

    def test_personal_preview_keeps_native_review_and_owner_confirmation(self):
        from types import SimpleNamespace
        self.status.update(economic_restore_complete=False, restore_epoch=4, personal_review_ready=True,
                           recovery_basis="ORDER_RESERVES_RETAINED", order_isolation=dict(held_count=1),
                           stopped=False, gateway_stopped=False, stop_reason=None,
                           send_control="AUTHORIZED", auth_generation=3, gateway_auth_generation=3)
        args = SimpleNamespace(confirm=None, window=False, language="en")
        terms = dict(request_id="demo-preview", wait_policy="NO_WAIT", order=dict(product="SPOT"))
        call = (args, self.lane, self.svc, dict(expires_at="2030-01-01T00:00:00Z"), self.row, 30)
        self.enterContext(patch.object(cli, "_validated_ticket_market", return_value=dict(service=self.svc)))
        self.enterContext(patch.object(cli, "personal_terms", return_value=terms))
        self.enterContext(patch.object(cli, "personal_fingerprint", return_value="b"*64))
        self.enterContext(patch.object(cli, "wallet_summary", return_value="synthetic"))
        self.enterContext(patch.object(cli, "native", return_value=self.status))
        preview = self.enterContext(patch.object(cli, "personal_control",
            return_value=dict(review_sha256="a"*64, verdict="READY", allowed=True)))
        self.assertEqual(cli.single_execution(*call)["status"], "REVIEW_REQUIRED")
        preview.assert_called_once_with(self.lane, "PREVIEW", "demo-preview", language="en", terms=terms)
        preview.reset_mock()
        for changes in (dict(stopped=True), dict(gateway_stopped=True), dict(send_control="PARENT_STOP"),
                        dict(gateway_auth_generation=4), dict(restore_epoch=1), dict(personal_review_ready=False)):
            with self.subTest(changes=changes), patch.dict(self.status, changes), self.assertRaisesRegex(ValueError, "Account not ready"):
                cli.single_execution(*call)
        preview.assert_not_called()
        preview.return_value.update(verdict="BLOCKED", allowed=False, reason="RISK_UNVERIFIED")
        with self.assertRaisesRegex(ValueError, "RISK_UNVERIFIED"):
            cli.single_execution(*call)
        preview.assert_called_once_with(self.lane, "PREVIEW", "demo-preview", language="en", terms=terms)

    def test_unverified_ack_never_claims_current_closure(self):
        params = self.params()
        for wrong in (dict(type="CONTROL_RESULT"), dict(command_id="other"), dict(reason="maintenance-upgrade-old"),
                      dict(account_id="other"), dict(mode="PAPER"), dict(scope="other"), dict(risk_domain="other"),
                      dict(writer_instance_id="new"), dict(writer_epoch=5), dict(boot_namespace="new"),
                      dict(memory_gate_closed=False), dict(gateway_stopped=False), dict(status="BLOCKED"),
                      dict(durable_ack=False), dict(idempotent_replay=True), dict(strategy="substituted")):
            with self.subTest(wrong=wrong), patch.dict(self.ack, wrong):
                self.assertIsNone(self.stop(params)["evidence"])
        self.ack = None
        self.assertIsNone(self.stop(params)["evidence"])

    def test_fresh_registration_and_owner_required_without_dispatch(self):
        params = self.params()
        for wrong in (dict(environment="PAPER"), dict(live_enabled=False), dict(revision=4),
                      dict(registered_risk_domain="other"), dict(approved_lane_sha256="1" * 64)):
            with self.subTest(wrong=wrong), patch.dict(self.row, wrong), self.assertRaises(ValueError):
                self.stop(params)
        for wrong in (dict(account="other"), dict(target="[]"), dict(command_id="../id"),
                      dict(operation="RESUME_ACCOUNT"), dict(strategy="another"), dict(scope="another")):
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                self.stop({**params, **wrong})
        with patch.dict(os.environ, MYRMEON_AGENT_CONTROL="1"), self.assertRaises(ValueError):
            self.stop(params)
        for cls in (Operator, PersonalOperator):
            overrides = {"MYRMEON_OPERATOR_ROOT": str(self.lane.parents[2])} if cls is Operator else {}
            with patch.dict(os.environ, overrides), patch.object(cls, "check", side_effect=ValueError("owner required")), self.assertRaises(ValueError):
                self.stop(params)
        self.assertEqual(self.dispatched, [])

    def test_substituted_control_and_new_registration_cannot_reuse_target(self):
        params = self.params()
        control = self.lane / "control.json"
        for key in ("mode", "scope", "principal", "control_addr", "control_token", "token", "timeline", "boot_file"):
            control.write_text(json.dumps({**self.control, key: "other"}))
            row = self.listing()
            self.assertNotIn("stop_target", row)
            self.assertEqual(row["service_status"], "needs_repair")
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.stop(params)
        control.write_text(json.dumps(self.control))
        self.svc["logical_run"] = "replacement"
        (self.lane / "service.json").write_text(json.dumps(self.svc))
        digest = cli._desk_digest(self.svc)
        self.row.update(approved_lane_sha256=digest, registered_lane_sha256=digest)
        with self.assertRaisesRegex(ValueError, "target changed"):
            self.stop(params)
        self.assertEqual(self.dispatched, [])

    def test_wrong_status_identity_never_confirms_emergency(self):
        self.status.update(stop_reason=ACCOUNT_STOP)
        for wrong in (dict(scope="other"), dict(mode="PAPER"), dict(account_id="other"), dict(writer_epoch=None)):
            with self.subTest(wrong=wrong), patch.dict(self.status, wrong):
                row = self.listing()
                self.assertNotIn("stop_observation", row)
                self.assertEqual(row["service_status"], "control_unavailable")


if __name__ == "__main__":
    unittest.main()
