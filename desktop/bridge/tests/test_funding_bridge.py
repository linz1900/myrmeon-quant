"""Real workbench dispatch and runtime planning against a synthetic private lane."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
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

    def extension_review(self):
        grant = self.desk.cap["grant"]
        proof = dict(grant_id=grant["grant_id"], grant_generation=grant["grant_generation"], auth_generation=4,
                     previous_expires_at_ms=grant["expires_at_ms"], reviewed_grant_digest="a" * 64,
                     grant_sha256=fixture.cli._desk_digest(grant))
        self.desk.status["grant_extension_review"] = proof
        return proof

    def extension_reply(self, command):
        receipt = dict(command_id=command["command_id"], command_digest=fixture.cli._desk_digest(command),
                       epoch=2, sequence=7, event_id="c" * 64, effect=dict(grant_extension=command, credits=[]))
        return dict(status=self.reply, receipt=receipt)

    def transport(self, binary, *args, timeout=None, request=None):
        self.assertEqual(binary, "myrmeon-control")
        if args == ("credentials", "status"):
            return dict(ok=True, accounts=[self.account])
        if args[0] == "capital":
            self.assertIn(args[1], ("grant", "exit-principal", "exit-position", "revoke", "extend"))
            member = request["lanes"][0] if args[1] == "grant" else request
            if self.svc["mode"] == "LIVE_CONTROLLED":
                self.assertNotIn("reviewed_desk_binding", member)
            else:
                self.assertEqual(member["reviewed_desk_binding"], self.desk.status["desk_binding"])
            command = member["request"]
            self.assertNotIn("reviewed_desk_binding", command)
            self.posts.append(command)
            row = {k: command[k] for k in ("command_id", "grant_id", "grant_generation")}
            reply = dict(status="DURABLE", receipt={"command_id": row["command_id"]})
            if args[1] == "exit-position":
                self.assertEqual((command["action"], member["asset"], command["asset"]),
                                 ("EXIT_POSITION", "USDT", "BTC"))
                self.assertEqual(self.svc["mode"], "LIVE_CONTROLLED")
                if self.reply == "timeout":
                    raise subprocess.TimeoutExpired(["private-test"], 12)
            if args[1] == "extend":
                self.assertEqual(command["action"], "EXTEND_GRANT")
                if self.reply == "timeout":
                    raise subprocess.TimeoutExpired(["private-test"], 12)
                reply = self.extension_reply(command)
            return dict(members=[dict(row, account_id="acct-sim", principal="private-operator", reply=reply)])
        if args == ("--config", str(self.lane / "control.json"), "--action", "status"):
            if self.service_status is None:
                raise subprocess.TimeoutExpired(["private-test"], 3)
            return self.service_status
        self.assertEqual(args[:-1], ("--config", str(self.lane / "control.json"), "--action", "capital",
                                     "--principal", "private-operator", "--request"))
        request = fixture.cli.document(Path(args[-1]))
        if request == {"action": "STATUS"} or request == {"action": "STATUS", "inventory_instrument": "BTCUSDT"}:
            if "inventory_instrument" in request:
                self.assertEqual(self.svc["mode"], "LIVE_CONTROLLED")
            return self.desk.status
        if "review_command_id" in request:
            grant = self.desk.cap["grant"]
            identity = request["review_command_id"]
            self.assertEqual(request, dict(action="STATUS", grant_id=grant["grant_id"],
                                           grant_generation=grant["grant_generation"], review_command_id=identity))
            return self.owner_review(identity)
        if request == {"action": "RISK_STATUS", "scope": "account"}:
            return self.risk
        if request["action"] == "RISK_STATUS":
            if "reviewed_command" in request:
                self.lookups.append(request)
                return dict(type="CAPITAL_RESULT", status="DURABLE", receipt=dict(sequence=12),
                            command_id=request["reviewed_command"]["command_id"])
            return dict(self.risk, scope=request["scope"])
        if request["action"] in ("RISK_SET", "RISK_DISABLE", "RISK_RESUME"):
            self.posts.append(request)
            if self.reply == "timeout":
                raise subprocess.TimeoutExpired(["private-test"], 12)
            return dict(type="CAPITAL_RESULT", status=self.reply, receipt={"command_id": request["command_id"]})
        if request["action"] == "STATUS":
            self.lookups.append(request)
            result = dict(type="CAPITAL_RESULT", status="OK", receipts=[
                dict(status="DURABLE", receipt=dict(command_id=request["desktop_commands"][0]["command_id"]))])
            command = request["desktop_commands"][0]
            if command["action"] == "EXTEND_GRANT":
                result["receipts"] = [self.extension_reply(command)]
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

    def test_revoked_inventory_is_reviewed_in_base_units_and_retry_reads_receipt(self):
        source = self.desk.inventory()
        source["instrument"] = "BTCUSDT"
        grant = self.desk.cap["grant"]
        grant["revoked"] = True
        balance = self.desk.cap["source_balance"]
        balance.update(funding_evidence_ready=False, exit_evidence_ready=True)
        free = {"desk-tickets": "0.04", "B": "0.06"}
        self.desk.status["inventory"] = dict(asset="BTC", instrument="BTCUSDT", financial_revision=4,
                                             free_by_strategy=free)
        data = dict(action="exit_position", allocation_id="book-B", asset="BTC", instrument="BTCUSDT",
                    quantity="0.02", financial_revision="4")
        view = self.invoke("view")
        book, = [row for row in view["books"] if row["allocation_id"] == "book-B"]
        self.assertIn("GRANT_INACTIVE", view["blocked_reasons"])
        self.assertNotIn("MISSING_LIMIT", view["missing_evidence"])
        self.assertNotIn("allocate", view["allowed_actions"])
        self.assertIn("exit_position", book["allowed_actions"], view)
        self.assertNotIn("exit", book["allowed_actions"])
        self.assertEqual(book["exit_position"], dict(asset="BTC", instrument="BTCUSDT", available="0.06",
                                                    financial_revision=view["revision"]))
        self.assertEqual(view["revision"], "4")
        preview = self.invoke("preview", input=data)
        self.assertEqual(preview["expires_at_ms"], 110000)
        self.assertEqual(preview["changes"], dict(strategy_id="B", allocation_id="book-B",
                         instrument="BTCUSDT", asset="BTC", quantity="0.02", financial_revision="4",
                         available_before="0.06", available_after="0.04", desk_before="0.04", desk_after="0.06"))
        review = dict(review_id=preview["review_id"], digest=preview["digest"])
        with patch.dict(free, B="0.03"):
            self.assertEqual(self.invoke("confirm", **review)["stage"], "STALE")
        self.assertFalse(self.posts)
        self.reply = "timeout"
        self.assertEqual(self.invoke("confirm", **review)["stage"], "UNKNOWN")
        self.assertEqual(len(self.posts), 1)
        expected = dict(action="EXIT_POSITION", command_id=review["review_id"], grant_id=grant["grant_id"],
                        grant_generation=grant["grant_generation"], allocation_id="book-B", instrument="BTCUSDT",
                        asset="BTC", quantity="0.02", financial_revision=4, expires_at_ms=110000)
        self.assertEqual(self.posts[0], expected)
        self.assertEqual(self.invoke("confirm", **review)["stage"], "DURABLE")
        self.assertEqual(self.lookups[-1]["desktop_commands"], [expected])
        self.assertEqual(len(self.posts), 1)
        self.assertTrue(grant["revoked"])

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
            self.lane = root / "personal" / "live" / "owner-acct-sim" / ("1" * 24)
            self.lane.mkdir(parents=True)
            self.svc["venue"].update(adapter="BINANCE_NATIVE_LIVE")
            del self.svc["venue"]["addr"], self.svc["capital_fixture_authority_dir"]
            self.svc["account_policy"] = dict(schema="personal-policy/1")
            self.svc["domain"]["risk_domain"] = "account-sim"
            self.control["boot_file"] = self.svc["boot_file"] = str(self.lane / "boot")
            self.desk.status["desk_binding"] = "b" * 64
            grant = self.desk.cap["grant"]
            grant.update(credential_binding="b" * 64)
            grant["principal_source"]["mode"] = "LIVE"
        self.svc["account_schema"] = "myrmeon-account/2"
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
            self.enterContext(patch.object(fixture.cli, "registered_lane", return_value=self.lane))
        self.service_status = dict(mode="LIVE", scope="binance-BTCUSDT", writer_instance_id="private-test",
                                   stopped=False, gateway_stopped=False, send_control="AUTHORIZED",
                                   restore_epoch=2, economic_restore_complete=True,
                                   responsibilities=dict(
                                       risk=dict(conflict=False, account_runtime=dict(sync_ready=True),
                                                 account_watch=dict(last_match_ns=33_000_000, trusted=True,
                                                                    account="acct-sim", epoch=2,
                                                                    remaining_ns=10_000_000_000))))

    def bind_prediction(self):
        self.bind_personal(verified=True)
        self.account.update(venue="polymarket", product="PREDICTION_CLAIM")
        self.svc["domain"].update(venue="polymarket", product="PREDICTION_CLAIM", instrument="claim-YES")
        self.svc.update(base="claim-YES", quote="pUSD")
        self.svc["capital"]["policy"] = "FIXED_CAPITAL"
        self.svc["allocations"][0]["asset"] = "pUSD"
        self.svc["venue"]["adapter"] = "POLYMARKET_NATIVE_LIVE"
        self.control["scope"] = "polymarket-claim-YES"
        self.write_config()
        digest = fixture.cli._desk_digest(self.svc)
        self.account.update(approved_lane_sha256=digest, registered_lane_sha256=digest)
        grant = self.desk.cap["grant"]
        grant["principal_source"].update(fixture.cli._desk_source(self.svc))
        grant.update(instruments=["claim-YES"])
        self.desk.cap["source_balance"].update(asset="pUSD", funding_limit="1800")
        self.service_status.update(scope=self.control["scope"], auth_generation=4)
        responsibilities = self.service_status["responsibilities"]
        responsibilities["settlement_pending"] = False
        risk = responsibilities["risk"]
        risk["account_watch"]["coverage"] = dict(open_orders=3, balance_assets=["pUSD", "claim-YES"])
        risk["resource"] = dict(epoch=2, generation=4, observed_wall_ns=33_000_000, conflict=None,
                                assets={"pUSD": dict(available="101.12345678", locked="0", total="101.12345678"),
                                        "claim-YES": dict(available="2", locked="0", total="2")},
                                external_count=2, external_holds={"pUSD": "3", "claim-YES": "1.5"},
                                external_fee_bounds={"pUSD": "0.015"},
                                stale_assets=[], unavailable_assets=[], unreflected=[dict(order_id="private-test")])
        return risk

    def test_account_snapshot_selects_the_requested_quote(self):
        from funding_view import account_snapshot
        summary = dict(watch=dict(epoch=2), auth_generation=7, last_sync_at_ns=44_000_000,
                       coverage=dict(balance_assets=["BTC", "USDT"], open_orders=0),
                       resource=dict(epoch=2, generation=7, observed_wall_ns=44_000_000, conflict=None,
                                     stale_assets=[], unavailable_assets=[], external_holds={"USDT": "5"},
                                     assets={"BTC": dict(total="1"), "USDT": dict(total="200")}))
        snapshot = account_snapshot("USDT", summary)
        self.assertEqual(snapshot["asset"], "USDT")
        self.assertEqual(snapshot["total"], "200")
        self.assertEqual(snapshot["external_hold"], "5")
        self.assertEqual(snapshot["other_assets"][0]["asset"], "BTC")
        self.assertEqual(snapshot["other_assets"][0]["total"], "1")
        self.assertEqual(snapshot["open_orders"], 0)
        self.assertIsNone(snapshot["settlement_pending"])

    def test_prediction_preserves_one_owner_observation_without_native_desk_authority(self):
        self.bind_prediction()
        del self.desk.status["desk_binding"]
        view = self.invoke("view")
        self.assertEqual(self.native.call_count, 3)  # Catalogue, one owner status, one capital status.
        self.assertTrue(view["personal"]["connected"])
        self.assertTrue(view["personal"]["sync_ready"])
        self.assertEqual(view["personal"]["product"], "PREDICTION_CLAIM")
        self.assertEqual(view["personal"]["account_snapshot"], dict(
            source="ACCOUNT_WATCH", observed_at_ms=33, asset="pUSD", available="101.12345678", locked="0",
            total="101.12345678", external_hold="3", external_fee_bound="0.015", external_count=2,
            open_orders=3, settlement_pending=False, other_assets=[dict(asset="claim-YES", available="2",
                locked="0", total="2", external_hold="1.5", external_fee_bound=None)]))
        self.assertEqual(view["blocked_reasons"], ["LIVE_FUNDING_READ_ONLY"])
        self.assertFalse(view["allowed_actions"] or view["books"])
        self.assertIsNone(view["manual_free"])
        self.assertIsNone(view["allocatable"])
        for action in funding._RISK | funding._CAPITAL:
            self.invoke("preview", input=dict(action=action), error="FUNDING_ACTION_DENIED")
        self.invoke("confirm", review_id="desk-" + "a" * 32, digest="a" * 64, error="FUNDING_ACTION_DENIED")
        self.assertIsNone(self.invoke("status"))
        self.assertFalse(self.posts or self.lookups)
        self.assertFalse((self.lane / ".desktop-funding").exists())

    def test_live_position_transfer_reaches_control_once(self):
        self.bind_prediction()
        data = dict(action="transfer_position", task_id="trend", allocation_id="book-A", strategy_id="A",
                    instrument="claim-YES", asset="claim-YES",
                    sources=[dict(source_strategy="desk-tickets", quantity="10")],
                    financial_revision=str(self.desk.cap["source_balance"]["financial_revision"]))
        ctx = funding._resolve(bridge, "live", "acct-sim")
        review = funding._preview(ctx, data)
        for _ in range(2):
            reply = funding._confirm(ctx, review["review_id"], review["digest"])
            self.assertEqual(reply["stage"], "DURABLE")
        self.assertEqual([row["action"] for row in self.posts], ["TRANSFER_POSITION"])
        self.assertEqual(self.posts[0]["sources"], data["sources"])

    def test_prediction_draw_uses_native_limit_and_reviewed_owner_only(self):
        risk = self.bind_prediction()
        balance = self.desk.cap["source_balance"]
        balance.update(free="101.12345678", funding_limit="98.10845678")
        view = self.invoke("view")
        self.assertEqual(self.native.call_count, 4)  # Includes the one shared RISK_STATUS.
        self.assertTrue(view["risk"] and view["personal"]["account_snapshot"])
        self.assertEqual(view["allocatable"], "98.10845678")
        self.assertEqual(view["manual_free"], "101.12345678")
        self.invoke("preview", input=dict(self.data, amount="99"), error="FUNDING_PLAN_BLOCKED")
        data = dict(self.data, amount="90")
        def review():
            preview = self.invoke("preview", input=data)
            self.assertEqual(preview["changes"]["maximum"], balance["funding_limit"])
            self.assertEqual(preview["changes"]["limited_by"], "funding_limit")
            return dict(review_id=preview["review_id"], digest=preview["digest"])
        previous = review()
        balance["funding_limit"] = "93"
        self.assertEqual(self.invoke("confirm", **previous)["stage"], "STALE")
        with patch.dict(risk["resource"], generation=0):
            self.invoke("preview", input=data, error="FUNDING_ACTION_DENIED")
        with patch.dict(self.desk.cap["grant"]["principal_source"], product="SPOT"):
            self.invoke("preview", input=data, error="FUNDING_ACTION_DENIED")
        for action in funding._RISK | funding._PAPER:
            self.invoke("preview", input=dict(action=action), error="FUNDING_ACTION_DENIED")
        self.assertFalse(self.posts)
        confirmed = review()
        for _ in range(2):
            self.assertEqual(self.invoke("confirm", **confirmed)["stage"], "DURABLE")
        self.assertEqual([c["action"] for c in self.posts], ["ALLOCATE"])

    def test_prediction_wallet_gap_blocks_funding_but_keeps_owner_controls(self):
        self.bind_prediction()
        self.risk.update(revision=0)
        self.desk.cap["source_balance"].update(funding_evidence_ready=False, funding_limit=None)
        view = self.invoke("view")
        self.assertIn("RECONCILE_REQUIRED", view["blocked_reasons"])
        self.assertIsNone(view["allocatable"])
        self.assertEqual(set(view["allowed_actions"]), {"revoke"} | funding._OWNER_RISK)
        plan = self.invoke("preview", input=dict(action="risk_set", scope="account",
                           metric="daily_loss", value="5", reason="owner review"))
        self.assertEqual(plan["changes"]["scope"], "account")
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        review = self.invoke("preview", input=dict(action="revoke"))
        self.invoke("confirm", review_id=review["review_id"], digest=review["digest"])
        self.assertEqual([c["action"] for c in self.posts], ["REVOKE"])

    def test_prediction_rejects_foreign_stopped_expired_or_incoherent_observations(self):
        risk = self.bind_prediction()
        watch, resource = risk["account_watch"], risk["resource"]
        status = self.service_status
        for target, key, value in (
                (self.account, "registered_risk_domain", "foreign"), (self.account, "verification", "NOT_TESTED"),
                (self.account, "registered_lane_sha256", "f" * 64), (status, "risk_domain", "foreign"),
                (status, "scope", "polymarket-other"), (status, "stopped", True),
                (status, "writer_instance_id", None), (status, "auth_generation", 3),
                (risk, "conflict", True), (risk["account_runtime"], "sync_ready", False),
                (watch, "trusted", False), (watch, "account", "other"), (watch, "remaining_ns", 0),
                (watch, "epoch", 3), (resource, "epoch", 3), (resource, "conflict", "CONFLICT"),
                (resource, "observed_wall_ns", 32_000_000), (resource, "stale_assets", None),
                (resource, "unavailable_assets", [None]), (risk, "resource", None)):
            with self.subTest(key=key, value=value), patch.dict(target, {key: value}):
                snapshot = self.invoke("view")["personal"]["account_snapshot"]
                self.assertIsNone(snapshot["observed_at_ms"])
                self.assertIsNone(snapshot["available"])
                self.assertIsNone(snapshot["other_assets"])
        with patch.object(funding.time, "monotonic_ns", side_effect=[0, watch["remaining_ns"]]):
            self.assertIsNone(self.invoke("view")["personal"]["account_snapshot"]["total"])
        with patch.object(funding.time, "monotonic_ns", side_effect=[0, 1, 2, watch["remaining_ns"], watch["remaining_ns"]]):
            expired = self.invoke("view")
            self.assertIsNone(expired["personal"]["account_snapshot"]["total"])
            self.assertFalse(expired["allowed_actions"])
        self.service_status = None
        personal = self.invoke("view")["personal"]
        self.assertEqual(personal["service_status"], "control_unavailable")
        self.assertIsNone(personal["account_snapshot"]["observed_at_ms"])

    def test_registered_static_contract_has_no_manual_funding_permission(self):
        self.bind_personal(verified=True)
        self.svc["execution_authorizations"] = [dict(authorization_ref="operator-static", strategy_id="A")]
        for operator in ("operator-static", "private-operator"):
            with self.subTest(operator=operator):
                self.svc["execution_risk"]["manual_operator"] = operator
                self.write_config()
                digest = fixture.cli._desk_digest(self.svc)
                self.account.update(approved_lane_sha256=digest, registered_lane_sha256=digest)
                view = self.invoke("view")
                self.assertFalse(view["allowed_actions"])
                self.assertIsNone(view["manual_free"])
                self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
                self.assertFalse(self.posts)
                self.assertFalse(self.lookups)

    def test_prediction_keeps_missing_amounts_and_partial_coverage_unknown(self):
        risk = self.bind_prediction()
        resource = risk["resource"]
        resource.update(stale_assets=["claim-YES"], external_count=True, external_holds={},
                        external_fee_bounds={"pUSD": "-1", "claim-YES": "0.01"})
        resource["assets"]["pUSD"].update(locked=0, total="-1")
        snapshot = self.invoke("view")["personal"]["account_snapshot"]
        self.assertEqual(snapshot["available"], "101.12345678")
        for key in ("locked", "total", "external_hold", "external_fee_bound", "external_count"):
            self.assertIsNone(snapshot[key])
        self.assertIsNone(snapshot["other_assets"][0]["available"])
        self.assertIsNone(snapshot["other_assets"][0]["external_fee_bound"])
        resource.update(stale_assets=[], unavailable_assets=["pUSD"], external_fee_bounds={"pUSD": "0.01"})
        snapshot = self.invoke("view")["personal"]["account_snapshot"]
        self.assertIsNone(snapshot["available"])
        self.assertIsNone(snapshot["external_fee_bound"])
        self.assertEqual(snapshot["other_assets"][0]["total"], "2")
        risk["account_watch"]["coverage"] = dict(balance_assets=["pUSD"])
        snapshot = self.invoke("view")["personal"]["account_snapshot"]
        self.assertIsNone(snapshot["other_assets"])
        self.assertIsNone(snapshot["open_orders"])

    def test_unregistered_live_mode_is_read_only_after_binding(self):
        self.bind_personal()
        view = self.invoke("view")
        self.assertFalse(view["allowed_actions"])
        self.assertEqual(view["blocked_reasons"], ["LIVE_FUNDING_READ_ONLY"])
        self.assertEqual(view["personal"], dict(service_status="available", connected=True,
                        product="SPOT", sync_ready=True, last_sync_at_ms=33, stopped=False,
                        credential_state="CONFIGURED", next_step="CHECK_ACTIVITY"))
        self.assertFalse(view["books"])
        self.assertIsNone(view["manual_free"])
        self.assertIsNone(self.invoke("status"))
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.invoke("confirm", review_id="desk-" + "a"*32, digest="a"*64, error="FUNDING_ACTION_DENIED")
        self.assertEqual(self.native.call_count, 5)
        self.assertFalse(self.posts)

    def test_account_offline_requires_verified_exit_and_never_writes(self):
        self.bind_personal(verified=True)
        refused = ValueError("control connect: connection refused (os error 10061)")
        with (patch.object(fixture.cli, "verified_owner_exit") as exited,
              patch.object(fixture.cli, "local_database_issue", return_value="RECOVERY_DB_UNREACHABLE"),
              patch.object(fixture.cli, "resume_personal_account") as resume):
            self.native.side_effect = [{"ok": True, "accounts": [self.account]}, TimeoutError()]
            self.assertEqual(self.invoke("view")["personal"]["service_status"], "control_unavailable")
            exited.assert_not_called()
            for result, expected in [(ValueError("still running"), "control_unavailable"),
                                     ({"components": {"service": {}, "journal": {}}}, "offline")]:
                exited.side_effect = [result]
                self.native.side_effect = [{"ok": True, "accounts": [self.account]}, refused]
                view = self.invoke("view")
                info = view["personal"]
                self.assertEqual(info["service_status"], expected)
                self.assertIs(info["connected"], False if expected == "offline" else None)
                self.assertEqual(info["database_issue"], "RECOVERY_DB_UNREACHABLE")
                self.assertFalse(view["allowed_actions"])
            self.assertFalse(self.posts)
            resume.assert_not_called()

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

    def test_incompatible_configuration_requires_fresh_account_without_writing(self):
        self.bind_personal(verified=True)
        path = self.lane / "service.json"
        original = path.read_bytes()
        with (patch.object(fixture.cli, "registered_lane", side_effect=ValueError(fixture.cli.REINITIALIZE_REQUIRED)),
              patch.object(fixture.cli, "local_database_issue", return_value="RECOVERY_DB_UNREACHABLE") as check):
            view = self.invoke("view")
            self.assertEqual(view["personal"]["next_step"], "REINITIALIZE_REQUIRED")
            self.assertEqual(view["personal"]["database_issue"], "RECOVERY_DB_UNREACHABLE")
            check.assert_called_once()
            check.reset_mock()
            self.assertFalse(view["allowed_actions"])
            self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
            check.assert_not_called()
        self.assertFalse((self.lane / ".desktop-funding").exists())
        self.assertEqual(path.read_bytes(), original)
        self.assertFalse(self.posts)

    def test_external_reserves_follow_the_same_quote_cut_in_funded_and_read_only_views(self):
        risk = self.bind_prediction()
        watch, resource = risk["account_watch"], risk["resource"]
        resource.update(external_count=1, external_holds={"pUSD": "20"}, external_fee_bounds={"pUSD": "0.1"})
        resource["assets"]["pUSD"].update(available="20.33", total="20.33")
        cash = dict(asset="pUSD", available="0.01", venue_free="20.33", reserved="0.22",
                    desk_free="20.11", shared_free="0", ledger_free="20.11",
                    external_hold="20", external_fee_bound="0.1",
                    financial_revision=self.desk.cap["source_balance"]["financial_revision"])
        watch.update(state="MATCHED", cash=cash, read_finished=3, read_matched=3)
        view = self.invoke("view")
        self.assertEqual(view["account_cash"], cash)
        self.assertEqual(view["account_available"], "0.01")
        observed = view["personal"]["account_snapshot"]
        self.assertEqual((observed["external_hold"], observed["external_fee_bound"]), ("20", "0.1"))
        for target, change in ((cash, dict(external_hold="19")), (cash, dict(external_fee_bound="0.01")),
                               (cash, dict(external_fee_bound="-1")), (resource, dict(observed_wall_ns=22)),
                               (resource, dict(stale_assets=["pUSD"])), (watch, dict(remaining_ns=0))):
            with self.subTest(change=change), patch.dict(target, change):
                changed = self.invoke("view")
                self.assertNotIn("account_cash", changed)
                self.assertNotIn("account_available", changed)
        with patch.dict(resource, external_fee_bounds={}), patch.dict(cash, external_fee_bound=None):
            self.assertIsNone(self.invoke("view")["account_cash"]["external_fee_bound"])
        self.service_status.update(type="STATUS_REPORT", account_id="acct-sim", risk_domain="account-sim",
                                   boot_namespace="boot", writer_epoch=7, stopped=True, gateway_stopped=True,
                                   stop_reason="emergency")
        stopped = self.invoke("view")
        self.assertEqual(stopped["account_cash"], cash)
        self.assertEqual(stopped["account_available"], "0.01")
        self.assertEqual(stopped["allowed_actions"], [])
        self.assertFalse(self.posts)

    def test_account_available_uses_one_matching_fresh_owner_cut(self):
        self.bind_personal(verified=True)
        watch = self.service_status["responsibilities"]["risk"]["account_watch"]
        cash = dict(asset="USDT", available="51.023", ledger_free="55", venue_free="52",
                    desk_free="35", shared_free="20", reserved="4",
                    financial_revision=self.desk.cap["source_balance"]["financial_revision"])
        watch.update(state="MATCHED", cash=cash, read_finished=3, read_matched=3)
        view = self.invoke("view")
        self.assertEqual(view["personal"]["product"], "SPOT")
        self.assertEqual(view["account_available"], "51.023")
        self.assertGreater(view["account_available_until_ms"], view["observed_at_ms"])
        self.assertNotEqual(view["manual_free"], view["account_available"])
        for field, value in (("asset", "other"), ("financial_revision", 99999), ("available", "-1"),
                             ("available", "52.00000001"), ("ledger_free", "50"), ("reserved", "-1"),
                             ("shared_free", "20.00000001"), ("available", "NaN")):
            with patch.dict(cash, {field: value}):
                self.assertNotIn("account_available", self.invoke("view"))
        with patch.dict(cash, available="0"):
            self.assertEqual(self.invoke("view")["account_available"], "0")
        with patch.dict(watch, read_finished=4):
            self.assertNotIn("account_available", self.invoke("view"))
        with patch.dict(watch, remaining_ns=0):
            self.assertNotIn("account_available", self.invoke("view"))
        self.assertFalse(self.posts)

    def test_stopped_cash_is_one_verified_read_only_observation(self):
        self.bind_personal(verified=True)
        status = self.service_status
        status.update(type="STATUS_REPORT", account_id="acct-sim", risk_domain="account-sim",
                      boot_namespace="boot", writer_epoch=7, economic_revision=18, stopped=True, gateway_stopped=True,
                      stop_reason="emergency")
        risk = status["responsibilities"]["risk"]
        watch = risk["account_watch"]
        cash = dict(asset="USDT", available="0", ledger_free="55", venue_free="52",
                    desk_free="35", shared_free="20", reserved="4", financial_revision=18)
        watch.update(state="MATCHED", cash=cash, read_finished=3, read_matched=3)
        view = self.invoke("view")
        self.assertEqual(self.native.call_count, 2)  # Catalogue and STATUS only.
        self.assertEqual((view["account_available"], view["asset"], view["revision"]), ("0", "USDT", "1"))
        self.assertEqual(view["personal"]["service_status"], "emergency_stopped")
        self.assertEqual(view["blocked_reasons"], ["LIVE_FUNDING_READ_ONLY"])
        self.assertEqual(view["allowed_actions"], [])
        self.assertIsNone(view["manual_free"])
        self.assertIsNone(view["allocatable"])
        for target, key, value in (
                (self.account, "registered_revision", 2), (status, "account_id", "other"),
                (status, "risk_domain", "other"), (status, "boot_namespace", ""),
                (status, "type", "OTHER"), (status, "restore_epoch", 3),
                (status, "economic_revision", 19), (status, "economic_revision", None),
                (risk, "conflict", True), (watch, "account", "other"), (watch, "trusted", False),
                (watch, "state", "RETRY"), (watch, "read_matched", 2), (watch, "remaining_ns", 0),
                (cash, "shared_free", "21"), (cash, "asset", "other"), (cash, "available", "53")):
            with self.subTest(key=key, value=value), patch.dict(target, {key: value}):
                self.assertNotIn("account_available", self.invoke("view"))
        with patch.object(funding.time, "monotonic_ns", side_effect=[0, watch["remaining_ns"]]):
            self.assertNotIn("account_available", self.invoke("view"))
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.assertFalse(self.posts)

    def test_retained_orders_show_current_prediction_cash_without_funding_authority(self):
        risk = self.bind_prediction()
        status = self.service_status
        status.update(type="STATUS_REPORT", account_id="acct-sim", risk_domain="account-sim",
                      boot_namespace="boot", writer_epoch=7, economic_restore_complete=False,
                      recovery_basis="ORDER_RESERVES_RETAINED", personal_review_ready=True,
                      gateway_auth_generation=4)
        risk["account_runtime"]["sync_ready"] = False
        watch, resource = risk["account_watch"], risk["resource"]
        cash = dict(asset="pUSD", available="51.023", ledger_free="55", venue_free="101.12345678",
                    desk_free="35", shared_free="20", reserved="4", financial_revision=18)
        watch.update(state="MATCHED", cash=cash, read_finished=3, read_matched=3)
        view = self.invoke("view")
        self.assertEqual(self.native.call_count, 2)
        self.assertEqual((view["account_available"], view["asset"]), ("51.023", "pUSD"))
        self.assertEqual(view["account_cash"], cash)
        self.assertGreater(view["account_available_until_ms"], view["observed_at_ms"])
        self.assertEqual(view["personal"]["service_status"], "needs_review")
        self.assertIsNone(view["personal"]["account_snapshot"]["observed_at_ms"])
        self.assertEqual(view["allowed_actions"], [])
        self.assertEqual(view["books"], [])
        for target, key, value in (
                (status, "auth_generation", 3), (resource, "epoch", 3), (resource, "stale_assets", ["pUSD"]),
                (resource, "conflict", "CONFLICT"), (risk, "resource", None), (cash, "venue_free", "99"),
                (status, "order_isolation", {"history_status": "CONFLICT", "history_shared_conflict": True})):
            with self.subTest(key=key, value=value), patch.dict(target, {key: value}):
                self.assertNotIn("account_available", self.invoke("view"))
        self.invoke("preview", input=self.data, error="FUNDING_ACTION_DENIED")
        self.assertFalse(self.posts)

    def test_personal_registered_draw_and_original_lookup_after_disconnect(self):
        self.bind_personal(verified=True)
        view = self.invoke("view")
        self.assertEqual(set(view["allowed_actions"]), {"allocate", "renew", "revoke"} | funding._OWNER_RISK)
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

    def test_personal_active_contract_preserves_verified_books_without_granting_actions(self):
        self.bind_personal(verified=True)
        self.desk.book()
        contract = dict(contract_id="desk-first", strategy_id="A", allocation_id="book-A",
                        kind="CONTINUOUS", grant_id="reviewed", grant_generation=3, generation=1, expires_at_ms=75000)
        self.desk.cap["contracts"] = [contract]
        for workers in ([], [dict(strategy_id="A", worker_ready=True)]):
            self.desk.status["workers"] = workers
            view = self.invoke("view")
            self.assertEqual((view["manual_free"], view["managed_principal"]), ("9200", "700"))
            book, = view["books"]
            self.assertEqual(book["contract"], "desk-first")
            self.assertEqual(set(book["allowed_actions"]), funding._OWNER_RISK)
            self.assertIn("renew", view["allowed_actions"])
            renewal = self.invoke("preview", input=dict(action="renew", max_principal="3200",
                task_limits=dict(trend="2100"), expires_at_ms="1999999999999"))
            self.assertEqual(renewal["changes"]["affected_strategies"], "A")
            self.assertEqual(renewal["changes"]["committed"], "800")
            self.assertIn("revoke", view["allowed_actions"])
        with patch.dict(contract, expires_at_ms=49000):
            self.desk.status["workers"] = []
            view = self.invoke("view")
            self.assertIn("return", view["books"][0]["allowed_actions"])
            self.assertIn("renew", view["allowed_actions"])
        for bad in (dict(strategy_id="B"), dict(allocation_id="unknown"), dict(grant_id="other"),
                    dict(grant_generation=4), dict(contract_id=""), dict(kind="SINGLE_EXECUTION")):
            with patch.dict(contract, bad):
                self.assertFalse(self.invoke("view")["allowed_actions"])
        self.desk.status["workers"] = [dict(strategy_id="B", worker_ready=True)]
        self.assertFalse(self.invoke("view")["allowed_actions"])
        self.assertFalse(self.posts)

    def test_personal_risk_reviews_pin_scope_and_recover_each_original_command(self):
        self.bind_personal(verified=True)
        self.desk.book()
        self.desk.cap["grant_expired"] = True
        self.risk.update(account_loss_latched=True, account_restricted=True, account_valuation_fresh=True,
                         revision=3, policy=dict(durable=True, restricted=True, loss_latched=True,
                         valuation_fresh=True, state=dict(daily_loss="50"), valuation=dict(net_daily_loss="3")))
        self.reply = "timeout"
        for scope in ("account", "strategy:desk-tickets", "strategy:A"):
            target = dict(scope=scope)
            if scope == "strategy:A":
                target.update(strategy_id="A", allocation_id="book-A")
            for action in ("risk_set", "risk_disable", "risk_resume"):
                params = dict(action=action, reason="owner review", **target)
                if action != "risk_resume":
                    params["metric"] = "daily_loss"
                if action == "risk_set":
                    params["value"] = "100"
                preview = self.invoke("preview", input=params)
                review = {key: preview[key] for key in ("review_id", "digest")}
                count = len(self.posts)
                with patch.dict(self.risk, revision=4):
                    self.assertEqual(self.invoke("confirm", **review)["stage"], "STALE")
                self.assertEqual(self.invoke("confirm", **review)["stage"], "UNKNOWN")
                self.assertEqual(self.invoke("status", operation_id=review["review_id"])["stage"], "DURABLE")
                self.assertEqual(self.invoke("confirm", **review)["stage"], "DURABLE")
                self.assertEqual(len(self.posts), count + 1)
                original = self.posts[-1]
                self.assertEqual(self.lookups[-1]["reviewed_command"], original)
                self.assertEqual(original["scope"], scope)
                if scope == "strategy:A":
                    self.assertEqual(original["grant_generation"], self.desk.cap["grant"]["grant_generation"])
                    self.assertEqual(original["grant_id"], self.desk.cap["grant"]["grant_id"])
                    self.assertEqual(original["financial_revision"], self.desk.cap["source_balance"]["financial_revision"])

    def test_personal_owner_risk_actions_preserve_contract_and_execution_boundary(self):
        self.bind_personal(verified=True)
        self.desk.book()
        self.desk.cap["grant"]["principal_source"]["strategies_by_task"]["trend"].append("C")
        view = self.invoke("view")
        self.assertEqual(set(view["books"][0]["allowed_actions"]), {"add", "split", "return"} | funding._OWNER_RISK)
        for action in funding._PAPER | funding._RISK:
            self.invoke("preview", input=dict(action=action), error="FUNDING_ACTION_DENIED")
        ctx = funding._resolve(bridge, "live", "acct-sim")
        for action in ("PREFLIGHT", "RISK_SELECT", "ACTIVATE_CONTRACT", "DELEGATE", "AUTHORIZE"):
            with self.assertRaisesRegex(ValueError, "FUNDING_ACTION_DENIED"):
                ctx["call"](dict(action=action))
            with self.assertRaisesRegex(ValueError, "FUNDING_ACTION_DENIED"):
                ctx["call"](dict(action="CONFIRM_PRINCIPAL", command=dict(action=action)))
        self.assertFalse(self.posts)

    def test_personal_grants_and_exit_pin_native_binding_outside_request(self):
        self.bind_personal(verified=True)
        self.check_personal_grants_and_exit()

    def test_prediction_grants_and_exit_pin_native_binding_outside_request(self):
        self.bind_prediction()
        self.check_personal_grants_and_exit()

    def test_switched_initial_grant_keeps_short_review_and_explicit_task(self):
        off = {"mode": "OFF"}
        args = dict(action="authorize", grant_id="reviewed", max_principal=off, task_limit="800",
                    task_id="trend", strategy_ids=["A"], allow_additional_principal=False,
                    expires_at_ms=off)
        unbound = dict(type="CAPITAL_RESULT", status="UNBOUND")
        with patch.dict(self.desk.status, unbound, clear=True):
            self.assertTrue(self.invoke("view")["grant_switches_available"])
            for changed in (dict(max_principal={"mode": "OFF", "value": "1"}), dict(task_limit=off),
                            dict(expires_at_ms={}), dict(max_principal=None)):
                self.invoke("preview", input=dict(args, **changed), error="FUNDING_INPUT_INVALID")
            self.invoke("preview", input=dict(action="renew", expires_at_ms=off), error="FUNDING_INPUT_INVALID")
            review = self.invoke("preview", input=args)
            self.assertEqual(review["changes"]["max_principal"], "OFF")
            self.assertEqual(review["changes"]["expires_at_ms"], "OFF")
            self.assertEqual(review["expires_at_ms"], self.clock.return_value + funding._TTL_MS)
            self.clock.return_value = review["expires_at_ms"]
            self.assertEqual(self.invoke("confirm", review_id=review["review_id"],
                                         digest=review["digest"])["stage"], "STALE")
            self.assertFalse(self.posts)
            review = self.invoke("preview", input=args)
            proof = dict(review_id=review["review_id"], digest=review["digest"])
            self.assertEqual(self.invoke("confirm", **proof)["stage"], "DURABLE")
            command, = self.posts
            self.assertEqual(command["principal_limit"], off)
            self.assertEqual(command["expires_at_ms"], off)
            self.assertEqual(command["task_limits"]["trend"]["max_principal"], "800")

    def test_personal_owner_cannot_disable_a_grant_term(self):
        self.bind_personal(verified=True)
        source = dict(self.desk.cap["source_balance"], exit_evidence_ready=False)
        unbound = dict(type="CAPITAL_RESULT", status="UNBOUND", desk_binding="b" * 64, source_balance=source)
        args = dict(action="authorize", grant_id="reviewed", max_principal={"mode": "OFF"}, task_limit="800",
                    task_id="trend", strategy_ids=["A"], allow_additional_principal=False,
                    expires_at_ms="3000000000000")
        with patch.dict(self.desk.status, unbound, clear=True):
            self.assertFalse(self.invoke("view").get("grant_switches_available"))
            self.invoke("preview", input=args, error="FUNDING_ACTION_DENIED")
            self.assertFalse(self.posts)

    def check_personal_grants_and_exit(self):
        args = dict(action="authorize", grant_id="reviewed", max_principal="3000", task_limit="2000",
                    task_id="trend", strategy_ids=["A", "B"], allow_rotation=True,
                    allow_additional_principal=True, expires_at_ms="3000000000000")
        def post(data):
            review = self.invoke("preview", input=data)
            result = self.invoke("confirm", review_id=review["review_id"], digest=review["digest"])
            self.assertEqual(result["stage"], "DURABLE")
        source = dict(self.desk.cap["source_balance"], exit_evidence_ready=False)
        unbound = dict(type="CAPITAL_RESULT", status="UNBOUND", desk_binding="b" * 64, source_balance=source)
        with patch.dict(self.desk.status, unbound, clear=True):
            view = self.invoke("view")
            self.assertEqual(set(view["allowed_actions"]), {"authorize"} | funding._OWNER_RISK)
            self.assertEqual(view["manual_free"], "10000")
            with patch.dict(source, funding_evidence_ready=False):
                self.assertFalse(self.invoke("view")["allowed_actions"])
                self.invoke("preview", input=args, error="FUNDING_ACTION_DENIED")
            with patch.dict(source, book="other"):
                self.assertIsNone(self.invoke("view")["manual_free"])
            self.invoke("preview", input=dict(args, max_reinvest_bps="1"), error="FUNDING_INPUT_INVALID")
            post(args)
        self.extension_review()
        post(dict(action="renew", expires_at_ms="3000000000000"))
        post(dict(action="revoke"))
        self.desk.inactive(revoked=True)
        post(dict(action="exit", allocation_id="book-A", amount="700"))
        self.assertEqual([p["action"] for p in self.posts], ["AUTHORIZE", "EXTEND_GRANT", "REVOKE", "EXIT_PRINCIPAL"])
        with patch.object(self, "service_status", None):
            self.assertEqual(self.invoke("view")["operation"]["stage"], "DURABLE")

    def owner_review(self, identity):
        cap = self.desk.cap
        grant = cap["grant"]
        impact = dict(grant_sha256=funding._digest(grant), generation=grant["grant_generation"],
                      expired=cap["grant_expired"], contracts=[])
        prior = funding._digest(dict(schema="myrmeon-desk-replacement/1",
                                     financial_revision=cap["source_balance"]["financial_revision"], impact=impact))
        return dict(self.desk.status, available_command_id=identity, reviewed_replacement_digest=prior)

    def task_addition(self):
        book = self.desk.inactive()
        book["revolving"]["closed_contract_generation"] = 1
        cap = self.desk.cap
        cap["contracts"] = [dict(strategy_id="A", allocation_id="book-A", contract_id="first", kind="CONTINUOUS",
                                 grant_id="reviewed", grant_generation=3, generation=1, expires_at_ms=10000)]
        cap["grant"]["principal_source"]["strategies_by_task"]["trend"] = ["A"]
        cap["grant"]["task_limits"]["trend"]["max_cumulative_notional"] = "190"
        return dict(action="renew", task_id="second", strategy_id="B", task_limit="800.00", expires_at_ms="90000")

    def test_expired_task_addition_confirms_one_bound_authorization_without_cash(self):
        data = self.task_addition()
        before = deepcopy(self.desk.status)
        review = self.invoke("preview", input=data)
        changes = review["changes"]
        self.assertEqual((changes["task_id"], changes["strategy_id"], changes["amount"]), ("second", "B", "0"))
        self.assertEqual((changes["committed"], changes["affected_strategies"]), ("800", ""))
        self.assertEqual(json.loads(changes["group_budgets"])["second"],
                         dict(previous_max_principal="0", max_principal="800", committed="0"))
        self.assertEqual(review["expires_at_ms"], 90000)
        self.assertFalse(self.posts)
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "DURABLE")
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "DURABLE")
        command, = self.posts
        expected = deepcopy(before["capital"]["grant"])
        expected.update(grant_generation=4, expires_at_ms=90000)
        expected["task_limits"]["second"] = dict(max_principal="800", allow_additional_principal=False)
        expected["principal_source"]["strategies_by_task"]["second"] = ["B"]
        digest = funding._digest(dict(schema="myrmeon-desk-task-addition/1",
            prior_review_sha256=self.owner_review(review["review_id"])["reviewed_replacement_digest"],
            next_grant_sha256=funding._digest(expected)))
        terms = {k: v for k, v in expected.items() if k not in ("principal", "credential_binding", "revoked")}
        self.assertEqual(command, dict(terms, action="AUTHORIZE", command_id=review["review_id"],
                                       reviewed_replacement_digest=digest))
        self.assertEqual(before, self.desk.status)

        draw = dict(self.data, task_id="second", strategy_id="B", allocation_id="book-B")
        self.invoke("preview", input=draw, error="FUNDING_ACTION_DENIED")
        # Simulate the owner's next durable projection before a separate draw.
        cap = self.desk.cap
        cap.update(grant=expected, grant_expired=False)
        cap["source_balance"].update(financial_revision=5, funding_evidence_ready=True, exit_evidence_ready=False)
        cap["allocations"][0]["financial_revision"] = 5
        cap["task_remaining"]["second"] = "800"
        self.invoke("preview", input=dict(draw, amount="800.00000001"), error="FUNDING_PLAN_BLOCKED")
        second = self.invoke("preview", input=draw)
        self.assertEqual(second["changes"]["task_after"], "0")
        self.assertEqual(len(self.posts), 1)
        for _ in range(2):
            result = self.invoke("confirm", review_id=second["review_id"], digest=second["digest"])
            self.assertEqual(result["stage"], "DURABLE")
        self.assertEqual([post["action"] for post in self.posts], ["AUTHORIZE", "ALLOCATE"])
        self.assertEqual((self.posts[1]["strategy_id"], self.posts[1]["amount"]), ("B", "800"))

    def test_new_task_needs_current_owner_proof_and_durable_closure(self):
        data = self.task_addition()
        cap = self.desk.cap
        review = self.invoke("preview", input=data)
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        for row, changes in [(cap, dict(grant_expired=False)), (cap["grant"], dict(revoked=True)),
                             (cap, dict(projection="AWAITING_JOURNAL")), (cap, dict(pending={})),
                             (cap["source_balance"], dict(financial_revision=5)),
                             (cap["source_balance"], dict(exit_evidence_ready=False)),
                             (self.desk.status, dict(workers=[dict(strategy_id="A")])),
                             (cap["allocations"][0]["revolving"], dict(closed_contract_generation=0)),
                             (cap["task_committed"], dict(second="0")),
                             (cap["grant"]["task_limits"]["trend"], dict(max_cumulative_notional="191"))]:
            with self.subTest(changes=changes), patch.dict(row, changes):
                self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        owner = self.owner_review(review["review_id"])
        for change in [dict(available_command_id="other"), dict(reviewed_replacement_digest="0" * 64),
                       dict(reviewed_replacement_digest=None)]:
            with patch.object(self, "owner_review", return_value=dict(owner, **change)):
                self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        self.assertFalse(self.posts)
        self.assertFalse(list((self.lane / ".desktop-funding").glob("*.attempt.json")))

    def test_new_task_rejects_reused_ownership_expansion_and_live(self):
        data = self.task_addition()
        for changes in (dict(task_limit="0"), dict(task_limit="3000.00000001"), dict(task_id="trend"),
                        dict(strategy_id="A"), dict(strategy_id="desk-tickets"), dict(expires_at_ms="50000")):
            self.invoke("preview", input=dict(data, **changes), error="FUNDING_PLAN_BLOCKED")
        for changes in (dict(max_principal="3001"), dict(task_limits=dict(trend="2500")),
                        dict(allow_rotation=True), dict(allow_additional_principal=True), dict(amount="800")):
            self.invoke("preview", input=dict(data, **changes), error="FUNDING_INPUT_INVALID")
        with patch.dict(self.desk.cap, grant_expired=False):
            self.invoke("preview", input=data, error="FUNDING_ACTION_DENIED")
        with patch.dict(self.desk.cap["grant"], revoked=True):
            self.invoke("preview", input=data, error="FUNDING_ACTION_DENIED")
        self.bind_personal(verified=True)
        self.invoke("preview", input=data, error="FUNDING_ACTION_DENIED")
        self.assertFalse(self.posts)

    def test_unchanged_renewal_rechecks_terms_without_attempt_or_native_command(self):
        self.bind_personal(verified=True)
        grant = self.desk.cap["grant"]
        data = dict(action="renew", max_principal="3000", task_limits={"trend": "2000"},
                    expires_at_ms=str(grant["expires_at_ms"]))
        review = self.invoke("preview", input=data)
        self.assertEqual(review["changes"]["operation"], "UNCHANGED")
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        result = self.invoke("confirm", **confirm)
        self.assertEqual((result["stage"], result["command_ids"], result["steps"]), ("UNCHANGED", [], []))
        self.assertIsNone(self.invoke("status", operation_id=review["review_id"]))
        grant["task_limits"]["trend"]["allow_additional_principal"] = False
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        self.assertFalse(self.posts or self.lookups)

    def test_extension_choices_require_matching_private_review(self):
        self.assertFalse(self.invoke("view")["grant"].get("extension_available"))
        proof = self.extension_review()
        self.assertTrue(self.invoke("view")["grant"]["extension_available"])
        for changed in (dict(grant_generation=True), dict(reviewed_grant_digest=None),
                        dict(grant_sha256="c" * 64), dict(previous_expires_at_ms=1)):
            with patch.dict(proof, changed):
                self.assertFalse(self.invoke("view")["grant"].get("extension_available"))
        self.clock.return_value = proof["previous_expires_at_ms"]
        self.assertFalse(self.invoke("view")["grant"].get("extension_available"))

    def test_extension_rechecks_authority_and_prior_deadline_only(self):
        self.bind_personal(verified=True)
        proof = self.extension_review()
        deadline = proof["previous_expires_at_ms"]
        data = dict(action="renew", expires_at_ms=str(deadline + 86_400_000))
        review = self.invoke("preview", input=data)
        self.assertEqual(review["changes"]["operation"], "EXTEND_GRANT")
        self.assertEqual(review["changes"]["grant_generation"], "3")
        self.assertNotIn("financial_revision", review["changes"])
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        for change in (dict(auth_generation=5), dict(reviewed_grant_digest="d" * 64)):
            with patch.dict(proof, **change):
                self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        with patch.dict(self.desk.status, grant_extension_review=None):
            self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        with patch.dict(self.desk.cap, grant_expired=True):
            self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        self.assertFalse(self.posts)
        self.desk.cap["source_balance"].update(financial_revision=5, free="9800")
        self.reply = "AWAITING_JOURNAL"
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "PENDING")
        self.reply = "DURABLE"
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "DURABLE")
        self.assertEqual(len(self.posts), 1)
        self.assertEqual(self.lookups[0]["desktop_commands"], self.posts)

        self.clock.return_value = deadline - 1
        fresh = self.invoke("preview", input=data)
        self.assertEqual(fresh["expires_at_ms"], deadline)
        self.clock.return_value = deadline
        self.assertEqual(self.invoke("confirm", review_id=fresh["review_id"], digest=fresh["digest"])["stage"], "STALE")
        self.assertEqual(len(self.posts), 1)

    def test_extension_requires_matching_effect_and_original_lookup_after_lost_reply(self):
        self.bind_personal(verified=True)
        proof = self.extension_review()
        data = dict(action="renew", expires_at_ms=str(proof["previous_expires_at_ms"] + 1))
        review = self.invoke("preview", input=data)
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        self.reply = "timeout"
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "UNKNOWN")
        self.reply = "DURABLE"
        del self.desk.status["grant_extension_review"]
        original, = self.posts
        self.desk.cap["grant"]["expires_at_ms"] += 1
        receipt = self.extension_reply(original)["receipt"]
        for change in (dict(command_digest="0" * 64), dict(sequence=True), dict(event_id="invalid"),
                       dict(effect=dict(grant_extension=dict(original, expires_at_ms=123), credits=[])),
                       dict(effect=dict(grant_extension=original, credits=["unexpected"])),
                       dict(effect=dict(grant_extension=original, credits=[], financial_revision_before=5)),
                       dict(effect=dict(grant_extension=original, credits=[], financial_revision_before=True,
                                        financial_revision_after=6))):
            with self.subTest(change=change), patch.object(self, "extension_reply", return_value=dict(
                    status="DURABLE", receipt=dict(receipt, **change))):
                self.assertEqual(self.invoke("confirm", **confirm)["stage"], "UNKNOWN")
        self.assertEqual(self.invoke("status", operation_id=review["review_id"])["stage"], "DURABLE")
        self.assertTrue(all(q["desktop_commands"] == [original] for q in self.lookups))
        self.assertEqual(len(self.posts), 1)

    def test_personal_principal_moves_commit_only_the_reviewed_command(self):
        self.bind_personal(verified=True)
        self.check_personal_principal_moves()

    def test_prediction_principal_moves_commit_only_the_reviewed_command(self):
        self.bind_prediction()
        self.check_personal_principal_moves()

    def check_personal_principal_moves(self):
        self.desk.book()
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

    def test_owner_reviews_budget_and_expiry_together_once_with_current_commitment(self):
        self.bind_personal(verified=True)
        cap = self.desk.cap
        grant = cap["grant"]
        self.assertFalse(self.invoke("view")["grant"]["shared_budget"])
        self.desk.book()
        grant["task_limits"]["trend"]["max_principal"] = grant["principal_limit"]
        cap["task_remaining"]["trend"] = cap["remaining_principal"]
        view = self.invoke("view")
        self.assertIn("renew", view["allowed_actions"])
        self.assertTrue(view["grant"]["shared_budget"])
        self.assertEqual(view["grant"]["committed"], "800")
        args = dict(action="renew", max_principal="4000", expires_at_ms=str(grant["expires_at_ms"]))
        self.invoke("preview", input=dict(args, allow_rotation=True), error="FUNDING_INPUT_INVALID")
        self.invoke("preview", input=dict(args, task_limits={"trend": 2500}), error="FUNDING_INPUT_INVALID")
        self.invoke("preview", input=dict(args, task_limits={"unknown": "2500"}), error="FUNDING_PLAN_BLOCKED")
        self.invoke("preview", input=dict(args, max_principal="799"), error="FUNDING_PLAN_BLOCKED")
        review = self.invoke("preview", input=args)
        self.assertFalse(self.posts)
        self.assertEqual(review["changes"]["amount"], "0")
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        with patch.dict(cap, grant_expired=True):
            self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        with patch.dict(cap, allocated_principal="900"):
            self.assertEqual(self.invoke("confirm", **confirm)["stage"], "STALE")
        self.assertFalse(self.posts)
        review = self.invoke("preview", input=dict(args, max_principal="800", expires_at_ms="3000000000000"))
        self.assertEqual(review["changes"]["committed"], "800")
        confirm = dict(review_id=review["review_id"], digest=review["digest"])
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "DURABLE")
        self.assertEqual(self.invoke("confirm", **confirm)["stage"], "DURABLE")
        self.assertEqual(len(self.posts), 1)
        request = self.posts[0]
        self.assertEqual((request["action"], request["principal_limit"], request["expires_at_ms"]),
                         ("AUTHORIZE", "800", 3000000000000))

    def test_retired_profit_and_stale_funding_inputs_never_reach_the_owner(self):
        for action in ("profit_policy", "settle"):
            self.invoke("preview", input=dict(action=action), error="FUNDING_ACTION_DENIED")
        for name in ("other_cash", "reinvest_bps", "period_ms", "max_reinvest_bps"):
            self.invoke("preview", input=dict(self.data, **{name: "1"}), error="FUNDING_INPUT_INVALID")
        self.native.assert_not_called()
        self.assertFalse(self.posts)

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
