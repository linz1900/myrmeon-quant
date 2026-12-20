"""Real workbench dispatch and runtime planning against a synthetic private lane."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Barrier
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "desktop/bridge"), str(ROOT / "tests")]
import workbench_bridge as bridge
import funding_bridge as funding
import test_desk_principal as fixture


class ReviewBoundary(unittest.TestCase):
    def setUp(self):
        self.lane = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.desk = fixture.DeskPosting()
        self.desk.setUp()
        self.svc = self.desk.svc
        common = dict(timeline="fixture", token="test-secret", control_token="private-test",
                      boot_file=str(self.lane / "boot"), mode="LIVE_CONTROLLED")
        self.svc.update(common, bind="127.0.0.1:10000")
        self.desk.cap["grant"]["credential_binding"] = fixture.cli._desk_digest(self.svc)
        self.control = dict(common, principal="private-operator", control_addr=self.svc["bind"], scope="binance-BTCUSDT")
        self.account = dict(account_id="acct-sim", state="CONFIGURED", environment="LIVE_CONTROLLED",
                            venue="binance", product="SPOT", revision=1)
        self.scope = dict(account_id="acct-sim", environment="live")
        self.data = dict(action="allocate", allocation_id="book-A", task_id="trend", strategy_id="A",
                         amount="800", allow_additional_principal=False)
        self.risk = dict(type="CAPITAL_RESULT", status="OK", scope="account",
                         account_restricted=False, account_loss_latched=False, account_valuation_fresh=None,
                         risk_increase="REQUIRES_ORDER_CHECKS", policy=None, observer={"loss_limits": {}})
        self.posts = []
        self.lookups = []
        self.reply = "DURABLE"
        self.write_config()
        self.enterContext(patch.dict(os.environ, MYRMEON_MCP_CONTROL_CONFIG=str(self.lane / "control.json")))
        for name in ("MYRMEON_AGENT_CONTROL", "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE", "MYRMEON_OPERATOR_ROOT"):
            os.environ.pop(name, None)
        self.enterContext(patch.object(funding, "runtime_cli", return_value=fixture.cli))
        self.native = self.enterContext(patch.object(fixture.cli, "native", side_effect=self.transport))
        self.clock = self.enterContext(patch.object(funding, "_now", return_value=50000))

    def write_config(self):
        for name, row in (("service", self.svc), ("control", self.control)):
            (self.lane / (name + ".json")).write_text(json.dumps(row), encoding="utf8")

    def transport(self, binary, *args, timeout=None, request=None):
        self.assertEqual(binary, "myrmeon-control")
        if args == ("credentials", "status"):
            return dict(ok=True, accounts=[self.account])
        if args[0] == "capital":
            self.assertIn(args[1], ("grant", "exit-principal", "revoke"))
            member = request["lanes"][0] if args[1] == "grant" else request
            self.assertEqual(member["reviewed_desk_binding"], self.desk.status["desk_binding"])
            command = member["request"]
            self.assertNotIn("reviewed_desk_binding", command)
            self.posts.append(command)
            row = {k: command[k] for k in ("command_id", "grant_id", "grant_generation")}
            return dict(members=[dict(row, account_id="acct-sim", principal="private-operator",
                                      reply=dict(status="DURABLE", receipt={"command_id": row["command_id"]}))])
        if args == ("--config", str(self.lane / "control.json"), "--action", "status"):
            if self.service_status is None:
                raise subprocess.TimeoutExpired(["private-test"], 3)
            return self.service_status
        self.assertEqual(args[:-1], ("--config", str(self.lane / "control.json"), "--action", "capital",
                                     "--principal", "private-operator", "--request"))
        request = fixture.cli.document(Path(args[-1]))
        if request == {"action": "STATUS"}:
            return self.desk.status
        if request == {"action": "RISK_STATUS", "scope": "account"}:
            return self.risk
        if request["action"] == "STATUS":
            self.lookups.append(request)
            result = dict(type="CAPITAL_RESULT", status="OK", receipts=[
                dict(status="DURABLE", receipt=dict(command_id=request["desktop_commands"][0]["command_id"]))])
            if "desk_binding" in self.desk.status:
                result["desk_binding"] = self.desk.status["desk_binding"]
            return result
        self.assertEqual(request["action"], "CONFIRM_PRINCIPAL")
        self.posts.append(request["command"])
        if self.reply == "timeout":
            raise subprocess.TimeoutExpired(["private-test"], 12)
        return dict(type="CAPITAL_RESULT", status=self.reply, receipt={"command_id": self.posts[-1]["command_id"]})

    def invoke(self, method, *, error=None, **params):
        result = bridge.handle(json.dumps(dict(id=1, method="funding_" + method, params={**self.scope, **params})))
        for secret in ("test-secret", "private-test", "credential_binding", "control.json", "service_sha256",
                       "desk_binding", "b" * 64):
            self.assertNotIn(secret, json.dumps(result))
        if error:
            self.assertEqual(result["error"]["code"], error, result)
        else:
            self.assertTrue(result["ok"], result)
            return result["result"]

    def preview(self):
        result = self.invoke("preview", input=self.data)
        self.assertEqual(result["changes"]["manual_after"], "9200")
        return dict(review_id=result["review_id"], digest=result["digest"])

    def test_dispatch_and_lost_reply_recheck_original_only(self):
        self.assertIsNone(self.invoke("status"))
        self.assertEqual(self.native.call_count, 1)  # Catalogue only, no second account snapshot.
        self.assertIn("allocate", self.invoke("view")["allowed_actions"])
        self.assertFalse((self.lane / ".desktop-funding").exists())
        review = self.preview()
        self.assertFalse(self.posts)
        self.invoke("confirm", **review, amount="1", error="FUNDING_INPUT_INVALID")
        self.invoke("confirm", **dict(review, digest="a" * 64), error="FUNDING_REVIEW_MISMATCH")
        self.reply = "timeout"
        result = self.invoke("confirm", **review)
        self.assertEqual(result["stage"], "UNKNOWN")
        self.assertEqual(self.posts[0]["amount"], "800")
        self.assertEqual(result["operation_id"], review["review_id"])
        self.clock.return_value = 999999
        for status in [self.invoke("status"), self.invoke("status", operation_id=review["review_id"]),
                       self.invoke("confirm", **review)]:
            self.assertEqual(status["stage"], "DURABLE")
            self.assertEqual(status["command_ids"], [review["review_id"]])
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.lookups, [dict(action="STATUS", grant_id="reviewed", grant_generation=3,
                                            desktop_commands=self.posts)] * 3)

    def test_bound_service_and_revision_changes_block(self):
        review = self.preview()
        self.account["revision"] += 1
        self.invoke("confirm", **review, error="FUNDING_BINDING_INVALID")
        self.account["revision"] -= 1
        self.control["principal"] = "another"
        self.write_config()
        self.invoke("confirm", **review, error="FUNDING_BINDING_INVALID")
        self.control["principal"] = "private-operator"
        self.svc["capital"]["cap"] = "11000"
        self.write_config()
        self.invoke("confirm", **review, error="FUNDING_REVIEW_MISMATCH")
        self.assertFalse(self.posts)

    def test_relevant_changes_and_expiry(self):
        review = self.preview()
        self.desk.cap["source_balance"]["financial_revision"] += 1
        self.assertEqual(self.invoke("confirm", **review)["stage"], "STALE")
        self.risk["account_restricted"] = True
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.risk["account_restricted"] = False
        review = self.preview()
        self.clock.return_value += funding._TTL_MS
        self.assertEqual(self.invoke("confirm", **review)["stage"], "STALE")
        self.assertFalse(self.posts)

    def test_unrelated_refresh_then_pending_does_not_count_as_fill(self):
        review = self.preview()
        self.desk.status["quote_generation"] = 42
        self.reply = "AWAITING_JOURNAL"
        self.assertEqual(self.invoke("confirm", **review)["stage"], "PENDING")
        self.assertEqual(self.invoke("status")["stage"], "DURABLE")
        self.assertEqual(len(self.posts), 1)

    def test_torn_attempt_forbids_dispatch(self):
        review = self.preview()
        folder = self.lane / ".desktop-funding"
        (folder / (review["review_id"] + ".attempt.json")).write_text("{", encoding="utf8")
        self.invoke("confirm", **review)
        self.assertFalse(self.posts)

    def test_controlled_plan_only_and_no_paper_fallback(self):
        data = dict(action="contract_check", strategy_id="A", contract_kind="CONTINUOUS", expires_at_ms="70000")
        review = self.invoke("preview", input=data)
        self.assertEqual(review["changes"]["check"], "PLAN_ONLY")
        self.assertEqual(review["expires_at_ms"], 70000)
        self.invoke("preview", input=dict(data, allocation_id="book-A"), error="FUNDING_ACTION_DENIED")
        self.invoke("preview", input=dict(action="paper_recovery"), error="FUNDING_ACTION_DENIED")
        self.assertEqual(self.invoke("confirm", review_id=review["review_id"], digest=review["digest"])["message"],
                         "PLAN_ONLY")
        self.assertFalse(self.posts)

    def test_competing_confirmations_claim_only_one_attempt(self):
        review = self.preview()
        record = funding._record
        ready = Barrier(2)

        def simultaneous(path, row):
            if path.name.endswith(".attempt.json"):
                ready.wait(timeout=5)
            record(path, row)

        with patch.object(funding, "_record", side_effect=simultaneous), ThreadPoolExecutor(2) as pool:
            results = [pool.submit(self.invoke, "confirm", **review) for _ in range(2)]
            for result in results:
                self.assertIn(result.result()["stage"], {"DURABLE", "UNKNOWN"})
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.invoke("status")["stage"], "DURABLE")

    def test_unverified_confirmation_cannot_claim_durable(self):
        review = self.preview()
        for reply in ({"status": "DURABLE"}, {"status": "DURABLE", "receipt": {"command_id": "other"}}):
            with self.subTest(reply=reply):
                row = dict(review_id=review["review_id"], input=self.data)
                self.assertEqual(funding._result(row, reply)["stage"], "UNKNOWN")

    def bind_personal(self, *, verified=False):
        root = self.lane
        if verified:
            self.lane = root / "personal" / "live" / "registered"
            self.lane.mkdir(parents=True)
            self.svc["venue"].update(adapter="BINANCE_NATIVE_LIVE")
            del self.svc["venue"]["addr"], self.svc["capital_fixture_authority_dir"]
            self.svc["account_policy"] = dict(schema="personal-policy/1")
            self.svc["domain"]["risk_domain"] = "account-sim"
            self.control["boot_file"] = self.svc["boot_file"] = str(self.lane / "boot")
            self.desk.status["desk_binding"] = "b" * 64
            grant = self.desk.cap["grant"]
            grant.update(credential_binding="b" * 64, max_reinvest_bps=0)
            grant["principal_source"]["mode"] = "LIVE"
        self.svc["mode"] = self.control["mode"] = "LIVE"
        self.write_config()
        self.account.update(environment="LIVE", live_enabled=True,
                            approved_lane_sha256=fixture.cli._desk_digest(self.svc))
        self.enterContext(patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(root)))
        if verified:
            self.account.update(credential_ref="acct-sim", registered_revision=1, last_verified_at_ns=10_000_000,
                                service_config=str(self.lane / "service.json"), registered_risk_domain="account-sim",
                                registered_lane_sha256=self.account["approved_lane_sha256"],
                                verification="LIVE_ACCOUNT_READ_VERIFIED")
        else:
            self.enterContext(patch.object(funding.PersonalOperator, "_binding_for", return_value=(self.lane, None)))
        self.service_status = dict(mode="LIVE", scope="binance-BTCUSDT", writer_instance_id="private-test",
                                   stopped=False, gateway_stopped=False, send_control="AUTHORIZED",
                                   restore_epoch=2, economic_restore_complete=True,
                                   responsibilities=dict(
                                       risk=dict(conflict=False, account_runtime=dict(sync_ready=True),
                                                 account_watch=dict(last_match_ns=33_000_000, trusted=True,
                                                                    account="acct-sim", epoch=2,
                                                                    remaining_ns=10_000_000_000))))

    def test_unregistered_live_mode_is_read_only_after_binding(self):
        self.bind_personal()
        view = self.invoke("view")
        self.assertFalse(view["allowed_actions"])
        self.assertEqual(view["blocked_reasons"], ["LIVE_FUNDING_READ_ONLY"])
        self.assertEqual(view["personal"], dict(service_status="available", connected=True,
                        sync_ready=True, last_sync_at_ms=33, stopped=False,
                        credential_state="CONFIGURED", next_step="CHECK_ACTIVITY"))
        self.assertFalse(view["books"])
        self.assertIsNone(view["manual_free"])
        self.assertIsNone(self.invoke("status"))
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.invoke("confirm", review_id="desk-" + "a"*32, digest="a"*64, error="FUNDING_ACTION_DENIED")
        self.assertEqual(self.native.call_count, 5)
        self.assertFalse(self.posts)

    def test_personal_stop_sync_timeout_and_owner_mismatch_are_distinct(self):
        self.bind_personal()
        self.service_status["responsibilities"]["risk"]["account_watch"]["trusted"] = False
        summary = self.invoke("view")["personal"]
        self.assertEqual((summary["sync_ready"], summary["last_sync_at_ms"], summary["next_step"]),
                         (False, 33, "CHECK_SYNC"))
        self.service_status.update(stopped=True, stop_reason="emergency")
        summary = self.invoke("view")["personal"]
        self.assertEqual((summary["connected"], summary["stopped"], summary["service_status"]),
                         (True, True, "emergency_stopped"))
        self.service_status["scope"] = "foreign"
        self.assertIsNone(self.invoke("view")["personal"]["last_sync_at_ms"])
        self.service_status = None
        summary = self.invoke("view")["personal"]
        self.assertEqual((summary["connected"], summary["service_status"]), (None, "control_unavailable"))
        self.account["approved_lane_sha256"] = "0"*64
        self.native.reset_mock()
        self.assertEqual(self.invoke("view")["personal"]["next_step"], "CHECK_BINDING")
        self.account["state"] = "REVOKED"
        self.assertEqual(self.invoke("view")["personal"]["next_step"], "CHECK_SETTINGS")
        self.assertEqual(self.native.call_count, 2)

    def test_personal_registered_draw_and_original_lookup_after_disconnect(self):
        self.bind_personal(verified=True)
        view = self.invoke("view")
        self.assertEqual(set(view["allowed_actions"]), {"allocate", "renew", "revoke"})
        self.assertTrue(view["personal"]["sync_ready"])
        self.assertEqual(view["manual_free"], "10000")
        review = self.preview()
        self.reply = "timeout"
        result = self.invoke("confirm", **review)
        self.assertEqual(result["stage"], "UNKNOWN")
        with patch.dict(self.service_status, scope="foreign"):
            self.assertNotIn("operation", self.invoke("view"))
        with patch.dict(self.account, registered_risk_domain="foreign"):
            self.assertNotIn("operation", self.invoke("view"))
            self.assertIsNone(self.invoke("status"))
        with patch.object(self, "service_status", None):
            before = self.native.call_count
            view = self.invoke("view")
            self.assertEqual(self.native.call_count, before + 2)  # catalogue and health only
            self.assertEqual(view["operation"], result)
            self.assertEqual(view["blocked_reasons"], ["LIVE_FUNDING_READ_ONLY"])
            self.assertFalse(view["allowed_actions"])
            self.assertIsNone(view["manual_free"])
        with patch.dict(self.desk.status, desk_binding="d" * 64):
            self.assertEqual(self.invoke("status"), result)
        self.assertEqual(self.invoke("status", operation_id=review["review_id"])["stage"], "DURABLE")
        self.assertEqual(self.invoke("confirm", **review)["stage"], "DURABLE")
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.lookups[-1]["desktop_commands"], self.posts)

    def test_personal_missing_evidence_and_writer_change_never_dispatch(self):
        self.bind_personal(verified=True)
        review = self.preview()
        watch = self.service_status["responsibilities"]["risk"]["account_watch"]
        for row, field, value in (
                (self.account, "verification", "PENDING"), (self.account, "registered_revision", 2),
                (self.account, "registered_risk_domain", "other"), (self.account, "registered_lane_sha256", "f" * 64),
                (self.service_status, "stopped", True), (self.service_status, "send_control", "BLOCKED"),
                (self.service_status, "risk_domain", "other"),
                (watch, "account", "other"), (watch, "trusted", False),
                (watch, "epoch", 3), (watch, "remaining_ns", 0), (watch, "last_match_ns", None),
                (self.desk.status, "desk_binding", None), (self.desk.status, "desk_binding", "f" * 64),
                (self.desk.status, "workers", [dict(strategy_id="A")]),
                (self.desk.cap["grant"], "max_reinvest_bps", 1), (self.risk, "observer", None)):
            with self.subTest(field=field), patch.dict(row, {field: value}):
                view = self.invoke("view")
                self.assertIn("LIVE_FUNDING_READ_ONLY", view["blocked_reasons"])
                self.assertFalse(view["allowed_actions"])
                self.assertIsNone(view["manual_free"])
                self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.service_status["writer_instance_id"] = "another-writer"
        self.assertEqual(self.invoke("confirm", **review)["stage"], "STALE")
        self.assertFalse(self.posts)

    def test_personal_actions_never_authorize_risk_contracts_or_execution(self):
        self.bind_personal(verified=True)
        self.desk.book()
        self.desk.cap["grant"]["principal_source"]["strategies_by_task"]["trend"].append("C")
        view = self.invoke("view")
        self.assertEqual(set(view["books"][0]["allowed_actions"]), {"add", "split", "return"})
        for action in funding._PAPER | funding._RISK:
            self.invoke("preview", input=dict(action=action), error="FUNDING_ACTION_DENIED")
        ctx = funding._resolve(bridge, "live", "acct-sim")
        for action in ("PREFLIGHT", "RISK_SET", "ACTIVATE_CONTRACT", "DELEGATE", "AUTHORIZE"):
            with self.assertRaisesRegex(ValueError, "FUNDING_ACTION_DENIED"):
                ctx["call"](dict(action=action))
            with self.assertRaisesRegex(ValueError, "FUNDING_ACTION_DENIED"):
                ctx["call"](dict(action="CONFIRM_PRINCIPAL", command=dict(action=action)))
        self.assertFalse(self.posts)

    def test_personal_grants_and_exit_pin_native_binding_outside_request(self):
        self.bind_personal(verified=True)
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"], max_reinvest_bps="0", allow_rotation=True,
                    allow_additional_principal=True, expires_at_ms="3000000000000")
        def post(data):
            review = self.invoke("preview", input=data)
            result = self.invoke("confirm", review_id=review["review_id"], digest=review["digest"])
            self.assertEqual(result["stage"], "DURABLE")
        source = dict(self.desk.cap["source_balance"], exit_evidence_ready=False)
        unbound = dict(type="CAPITAL_RESULT", status="UNBOUND", desk_binding="b" * 64, source_balance=source)
        with patch.dict(self.desk.status, unbound, clear=True):
            view = self.invoke("view")
            self.assertEqual(view["allowed_actions"], ["authorize"])
            self.assertEqual(view["manual_free"], "10000")
            with patch.dict(source, funding_evidence_ready=False):
                self.assertFalse(self.invoke("view")["allowed_actions"])
                self.invoke("preview", input=args, error="FUNDING_ACTION_DENIED")
            with patch.dict(source, book="other"):
                self.assertIsNone(self.invoke("view")["manual_free"])
            self.invoke("preview", input=dict(args, max_reinvest_bps="1"), error="FUNDING_PLAN_BLOCKED")
            post(args)
        post(dict(action="renew", expires_at_ms="3000000000000"))
        post(dict(action="revoke"))
        self.desk.inactive(revoked=True)["profit_high_water"] = "0"
        post(dict(action="exit", allocation_id="book-A", amount="700"))
        self.assertEqual([p["action"] for p in self.posts], ["AUTHORIZE", "AUTHORIZE", "REVOKE", "EXIT_PRINCIPAL"])
        with patch.object(self, "service_status", None):
            self.assertEqual(self.invoke("view")["operation"]["stage"], "DURABLE")

    def test_personal_principal_moves_commit_only_the_reviewed_command(self):
        self.bind_personal(verified=True)
        self.desk.book()["profit_high_water"] = "0"
        self.desk.cap["grant"]["principal_source"]["strategies_by_task"]["trend"].append("C")
        targets = [dict(strategy_id=name, allocation_id="book-" + name, amount="350",
                        allow_additional_principal=False) for name in ("B", "C")]
        for action, fields in (("add", dict(amount="1200")), ("split", dict(allocations=targets)),
                               ("return", dict(amount="700"))):
            review = self.invoke("preview", input=dict(action=action, allocation_id="book-A", **fields))
            result = self.invoke("confirm", review_id=review["review_id"], digest=review["digest"])
            self.assertEqual(result["stage"], "DURABLE")
            self.assertEqual(self.posts[-1]["command_id"], review["review_id"])
        self.assertEqual([p["action"] for p in self.posts], ["ADD_PRINCIPAL", "SPLIT", "RETURN_PRINCIPAL"])
        self.assertEqual(self.posts[-2]["allocations"], targets)
        self.assertEqual(self.posts[-1]["other_cash"], "0")

    def test_no_user_control_paths_or_task_escalation(self):
        for extra in (dict(amount=1), dict(control="test-secret"), dict(tool="run"), dict(action="STATUS")):
            self.invoke("preview", input=dict(self.data, **extra),
                        error="FUNDING_ACTION_DENIED" if "action" in extra else "FUNDING_INPUT_INVALID")
        self.invoke("status", operation_id="../attempt", error="FUNDING_INPUT_INVALID")
        for name in ("MYRMEON_AGENT_CONTROL", "MYRMEON_MCP_CAPITAL_CAPABILITY_FILE", "MYRMEON_OPERATOR_ROOT"):
            with patch.dict(os.environ, {name: "test-secret"}):
                self.invoke("view", error="FUNDING_OPERATOR_REQUIRED")
        self.native.assert_not_called()
        self.account.update(environment="LIVE", live_enabled=False)
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.assertFalse(self.posts)
