"""Local-only MCP read projections. Synthetic account catalog and native IPC."""
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

MCP = Path(__file__).resolve().parents[1]
BRIDGE = MCP.parent / "desktop" / "bridge"
sys.path[:0] = [str(MCP), str(BRIDGE)]
import myrmeon_mcp_live_read as live
import myrmeon_proposals
import operator_live

ALPHA = "alpha"
BETA = "beta"
RECEIPT = "a" * 32
PROPOSAL = "f" * 64


class LocalReader(unittest.TestCase):
    def setUp(self):
        self.config = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.server = SimpleNamespace(ROOT=MCP.parent, DATA_ROOT=self.config / "data", PRINCIPAL="unit",
                                      GRANT_FILE=self.config / "grants.json", setting=lambda _: "")
        self.accounts, self.lanes, self.services, self.calls = [], {}, {}, []
        self.pages, self.status = {}, {}
        self.folder = self.config / "personal/manual-contracts"
        self.folder.mkdir(parents=True)
        for index, account in enumerate((ALPHA, BETA), 1):
            entry = dict(account_id=account, environment="LIVE", live_enabled=True,
                         revision=1, approved_lane_sha256="registered")
            self.accounts.append(entry)
            lane = self.lanes[account] = self.config / "personal/live" / ("owner-" + account) / (str(index)*24)
            lane.mkdir(parents=True)
            domain = dict(account=account, risk_domain="risk-" + account, venue="binance",
                          product="SPOT", instrument="BTCUSDT")
            endpoint = dict(mode="LIVE", token="private-token", control_token="private-control",
                            boot_file=str(lane / "boot"), timeline="clock")
            address = "127.0.0.1:9999"
            scope = "binance-BTCUSDT"
            self.services[account] = dict(endpoint, quote="USDT", domain=domain,
                                          execution_authorizations=[], bind=address)
            (lane / "service.json").write_text(json.dumps(self.services[account]))
            (lane / "control.json").write_text(json.dumps(dict(endpoint, scope=scope,
                principal="private-operator", control_addr=address)))
            cash = dict(asset="USDT", available=str(index), ledger_free="4", reserved="3",
                        desk_free="1", shared_free="3", venue_free=str(index), financial_revision=12)
            watch = dict(trusted=True, state="MATCHED", read_finished=1, read_matched=1, epoch=1,
                         account=account, cash=cash, last_match_ns=1800000000000000000, remaining_ns=5_000_000_000)
            risk = dict(account_runtime=dict(sync_ready=True), account_watch=watch)
            self.status[account] = dict(type="STATUS_REPORT", scope=scope, mode="LIVE", account_id=account,
                risk_domain=domain["risk_domain"], writer_instance_id="writer-" + account,
                boot_namespace="unit", writer_epoch=1, economic_revision=12, restore_epoch=1,
                economic_restore_complete=True, send_control="AUTHORIZED", stopped=False, gateway_stopped=False,
                responsibilities=dict(risk=risk, detail_limit=32, reserved=[dict(asset="USDT", amount="3", secret="private")]))
            order = dict(id=str(index)*64, _request_id="same-key", state="ACKED", filled="1",
                         reserved_cash="3", reserved_fee="0.1", token="private-token",
                         fills=[dict(native_trade_id=account, qty="1", price="3", fee="0.1", grant="private")])
            request = dict(request_id="same-key", order_id=order["id"], state="ACKED",
                           original_terms=dict(quantity="2", market_spec=dict(token="private-token")),
                           available_actions=["CANCEL"])
            self.pages[account] = dict(status="OK", complete=True, revision="c-b", pending_only=False,
                scope=dict(domain, mode="LIVE", writer_instance_id="writer-" + account),
                requests=[request], orders=[order], unverified=[], observed_at_ns="1900000000123456789")
        self.cli = SimpleNamespace(native=self.native, registered_lane=lambda root, r: self.lanes[r["account_id"]],
                                   document=lambda path: json.loads(path.read_bytes()),
                                   manual_authority=lambda svc: True, _desk_digest=lambda _: "registered",
                                   local_addr=lambda addr: self.assertEqual(addr, "127.0.0.1:9999"),
                                   personal_control=self.control, personal_fingerprint=lambda lane, pin: "binding")
        self.enterContext(patch.object(operator_live.Operator, "cli", return_value=self.cli))

    def native(self, name, *args, **kwargs):
        self.assertEqual(name, "myrmeon-control")
        if args == ("credentials", "status"):
            return dict(ok=True, accounts=self.accounts)
        if args == ("credentials", "observations", ALPHA):
            self.calls.append((ALPHA, "cache"))
            return dict(schema="myrmeon-account-observations/1", account=self.observation)
        self.assertEqual(args[::2], ("--config", "--action"))
        self.assertEqual(args[-1], "status")
        account, = [a for a, lane in self.lanes.items() if args[1] == str(lane / "control.json")]
        self.calls.append((account, "status"))
        return self.status[account]

    def control(self, lane, action, request, **kwargs):
        account, = [a for a, path in self.lanes.items() if lane == path]
        self.calls.append((account, action))
        if action == "STATUS":
            self.assertEqual(request, "same-key")
            return dict(self.pages[account]["requests"][0], review_sha256="terms",
                        orders=self.pages[account]["orders"])
        self.assertEqual(action, "ACCOUNT_ACTIVITY")
        self.assertEqual(account, kwargs["account_id"])
        return dict(self.pages[account], pending_only=kwargs["pending_only"])

    def read(self, name, account=ALPHA, **fields):
        def files():
            return {p: p.read_bytes() if p.is_file() else None for p in self.config.rglob("*")}
        before = files()
        try:
            result = live.call(self.server, name, dict(account=account, **fields))
            self.assertNotIn("private", json.dumps(result))
            self.assertEqual(result["account"], account)
            self.assertTrue(result.get("observed_at_ns"))
            return result
        finally:
            self.assertEqual(before, files())

    def test_position_cache_requires_matching_identity_revision_and_latest_segment(self):
        at = 1700000000000000000
        def part(data):
            return dict(status="OBSERVED", observed_at_ns=at, attempted_at_ns=at,
                        value=dict(status="OBSERVED", data=data))
        self.accounts[0].update(venue="binance", product="SPOT")
        balances = part([dict(asset="ETH", free="1.5", locked="0", note="private")])
        segments = dict(balances=balances, account_type=part("SPOT"))
        self.observation = dict(credential_revision=1, identity_comparison="MATCH",
            identity=dict(status="OBSERVED", data="private"), last_attempt_at_ns=at,
            last_matched_at_ns=at, segments=segments)
        def read():
            return self.read("get_live_account", include_positions=True)["position_snapshot"]
        self.assertNotIn("position_snapshot", self.read("get_live_account"))
        self.assertNotIn((ALPHA, "cache"), self.calls)
        self.assertEqual(read()["rows"][0]["free"], "1.5")
        self.assertEqual(self.calls[-1], (ALPHA, "cache"))
        for item, fields in [(self.observation, dict(credential_revision=2)),
                             (self.observation, dict(identity_comparison="MISMATCH")),
                             (balances, dict(status="STALE")), (balances, dict(observed_at_ns=at-1)),
                             (balances, dict(partial_value={})), (balances["value"], dict(status="PARTIAL")),
                             (balances["value"], dict(data=[{}]))]:
            with patch.dict(item, fields):
                self.assertEqual(read(), dict(historical_only=True, complete=False))
        domain = self.services[ALPHA]["domain"]
        def change(venue, product):
            domain.update(venue=venue, product=product)
            self.accounts[0].update(venue=venue, product=product)
            path = self.lanes[ALPHA] / "control.json"
            self.status[ALPHA]["scope"] = venue + "-BTCUSDT"
            path.write_text(json.dumps(dict(json.loads(path.read_bytes()), scope=self.status[ALPHA]["scope"])))
            (self.lanes[ALPHA] / "service.json").write_text(json.dumps(self.services[ALPHA]))
        change("binance", "PERP")
        segments.update(account_type=part("USD_M"), positions=part([dict(symbol="BTCUSDT",
            positionSide="SHORT", positionAmt="-0.7", entryPrice="1", markPrice="2", unRealizedProfit="-0.7")]))
        self.assertEqual(read()["rows"][0]["positionAmt"], "-0.7")
        change("polymarket", "PREDICTION_CLAIM")
        token_id = "1" + "2" * 77
        segments["positions"] = part([dict(token_id=token_id, current_size="2.5", proxy_wallet="private")])
        self.assertFalse(read()["complete"])
        segments["positions"]["value"]["coverage"] = "COMPLETE_OPEN_POSITIONS"
        self.assertEqual(read()["rows"], [dict(instrument=token_id, side="HOLDING", current_size="2.5")])

    def test_cash_current_stale_and_missing_are_distinct(self):
        current = self.read("get_live_account")
        self.assertTrue(current["complete"])
        self.assertEqual(current["cash"]["reserved"], "3")
        self.assertEqual(current["cash"]["available"], "1")
        self.assertEqual(current["recorded_reserves"], [dict(asset="USDT", amount="3")])
        self.assertEqual(self.read("get_live_account", BETA)["cash"]["available"], "2")
        risk = self.status[ALPHA]["responsibilities"]["risk"]
        risk["account_watch"]["remaining_ns"] = 0
        stale = self.read("get_live_account")
        self.assertFalse(stale["complete"])
        self.assertIsNone(stale["cash"])
        risk.pop("account_watch")
        self.assertIsNone(self.read("get_live_account")["cash"])
        self.assertEqual(self.calls, [(ALPHA, "status"), (BETA, "status"), (ALPHA, "status"), (ALPHA, "status")])

    def test_reserve_details_distinguish_exactly_32_from_33_and_legacy_caps(self):
        summary = self.status[ALPHA]["responsibilities"]
        all_rows = [dict(asset=f"TOKEN-{i}", amount="0.01") for i in range(33)]
        summary.update(reserved=all_rows[:32], reserve_count=len(all_rows), reserves_complete=False)
        clipped = self.read("get_live_account")
        self.assertEqual(clipped["recorded_reserves"], all_rows[:32])
        self.assertEqual(clipped["reserve_count"], 33)
        self.assertEqual(clipped["reserve_detail_limit"], 32)
        self.assertFalse(clipped["reserves_complete"])
        self.assertFalse(clipped["complete"])
        self.assertEqual(clipped["reason"], "RESERVE_DETAILS_INCOMPLETE")
        self.assertEqual(clipped["cash"]["available"], "1")
        summary.update(reserves_complete=True)
        self.assertFalse(self.read("get_live_account")["complete"])  # contradictory count
        summary.update(reserve_count=32)
        exact = self.read("get_live_account")
        self.assertTrue(exact["complete"] and exact["reserves_complete"])
        summary.pop("reserves_complete")
        self.assertFalse(self.read("get_live_account")["complete"])
        summary.pop("reserve_count")
        self.assertFalse(self.read("get_live_account")["complete"])
        summary.update(reserved=all_rows[:31])
        self.assertTrue(self.read("get_live_account")["complete"])
        summary.pop("detail_limit")
        self.assertFalse(self.read("get_live_account")["complete"])
        summary.pop("reserved")
        missing = self.read("get_live_account")
        self.assertFalse(missing["reserves_complete"])
        self.assertIsNone(missing["recorded_reserves"])

    def test_activity_and_pending_do_not_conflate_accounts_or_expose_actions(self):
        page = self.read("get_live_activity", BETA)
        self.assertEqual(page["orders"][0]["fills"][0]["native_trade_id"], BETA)
        self.assertNotIn("available_actions", page["requests"][0])
        self.assertEqual(page["requests"][0]["original_terms"], dict(quantity="2"))
        self.pages[ALPHA].update(unverified=["same-key"], complete=False)
        pending = self.read("get_live_pending_review")
        self.assertTrue(pending["pending_only"])
        self.assertFalse(pending["complete"])
        self.assertEqual(pending["orders"][0]["state"], "UNKNOWN")
        self.assertEqual(pending["orders"][0]["reserved_fee"], "0.1")
        self.assertEqual(self.calls, [(BETA, "ACCOUNT_ACTIVITY"), (ALPHA, "ACCOUNT_ACTIVITY")])

    def test_missing_mismatch_replacement_and_duplicate_registrations_refuse(self):
        with self.assertRaisesRegex(ValueError, "^LIVE_ACCOUNT_UNAVAILABLE$"):
            self.read("get_live_activity", "missing")
        self.accounts.append(dict(self.accounts[0]))
        with self.assertRaisesRegex(ValueError, "^LIVE_ACCOUNT_UNAVAILABLE$"):
            self.read("get_live_activity")
        self.accounts.pop()
        self.pages[ALPHA]["scope"]["account"] = BETA
        with self.assertRaisesRegex(ValueError, "^LIVE_EVIDENCE_UNVERIFIED$"):
            self.read("get_live_activity")
        self.pages[ALPHA]["scope"]["account"] = ALPHA
        def rotate(*args, **kwargs):
            self.accounts[0]["revision"] += 1
            return self.control(*args, **kwargs)
        self.cli.personal_control = rotate
        with self.assertRaisesRegex(ValueError, "^LIVE_REVISION_CHANGED$"):
            self.read("get_live_activity")

    def test_cursor_rejects_another_writer_scope_or_page_kind(self):
        self.pages[ALPHA].update(next_cursor="c-b:1:1", complete=False)
        cursor = self.read("get_live_activity")["next_cursor"]
        for query, account in (("get_live_activity", BETA), ("get_live_pending_review", ALPHA)):
            with self.assertRaisesRegex(ValueError, "^LIVE_REVISION_CHANGED$"):
                self.read(query, account, cursor=cursor)
        self.pages[ALPHA]["scope"]["writer_instance_id"] = "replacement"
        with self.assertRaisesRegex(ValueError, "^LIVE_REVISION_CHANGED$"):
            self.read("get_live_activity", cursor=cursor)

    def ticket(self):
        terms = dict(account_scope=ALPHA, request_id="same-key", order=dict(instrument="BTCUSDT",
                     venue="binance", product="SPOT"))
        reviewed = dict(account=ALPHA, lane="live/owner-alpha/" + self.lanes[ALPHA].name,
                        strategy="personal-order", review="binding", personal=dict(terms=terms, digest="terms"))
        intent = dict(kind="SINGLE_EXECUTION", execution_id="same-key", expires_at="2030-01-01T00:00:00Z")
        for suffix, row in ((".review", reviewed), ("", intent), (".submitted", dict(review_sha256="binding"))):
            (self.folder / (RECEIPT + suffix + ".json")).write_text(json.dumps(row))

    def test_receipt_reads_status_only_after_exact_account_and_submission(self):
        self.ticket()
        with self.assertRaisesRegex(ValueError, "^LIVE_CONTRACT_UNAVAILABLE$"):
            self.read("get_live_contract", BETA, receipt_id=RECEIPT)
        self.assertEqual(self.calls, [])
        result = self.read("get_live_contract", receipt_id=RECEIPT)
        self.assertTrue(result["complete"])
        self.assertEqual(result["request"]["request_id"], "same-key")
        self.assertEqual(result["orders"][0]["id"], "1"*64)
        self.assertEqual(self.calls, [(ALPHA, "STATUS")])

    def test_unbound_proposal_never_uses_a_similar_ticket(self):
        self.ticket()
        with patch.object(myrmeon_proposals, "resolve_receipt", return_value=None, create=True) as resolve:
            with self.assertRaisesRegex(ValueError, "^LIVE_PROPOSAL_UNBOUND$"):
                self.read("get_live_contract", proposal_id=PROPOSAL)
            resolve.assert_called_once_with(self.server.DATA_ROOT, self.config, "unit", ALPHA, PROPOSAL)
            resolve.return_value = RECEIPT
            result = self.read("get_live_contract", proposal_id=PROPOSAL)
            self.assertEqual(result["receipt_id"], RECEIPT)
        self.assertEqual(self.calls, [(ALPHA, "STATUS")])

    def test_status_does_not_join_another_order_or_changed_proposal(self):
        self.ticket()
        self.pages[ALPHA]["requests"][0]["order_id"] = "2"*64
        with self.assertRaisesRegex(ValueError, "^LIVE_CONTRACT_UNVERIFIED$"):
            self.read("get_live_contract", receipt_id=RECEIPT)
        self.pages[ALPHA]["requests"][0]["order_id"] = "1"*64
        with patch.object(myrmeon_proposals, "resolve_receipt", side_effect=[RECEIPT, None]):
            with self.assertRaisesRegex(ValueError, "^LIVE_PROPOSAL_UNBOUND$"):
                self.read("get_live_contract", proposal_id=PROPOSAL)

    def test_continuous_status_excludes_historical_orders_and_requires_original_generation(self):
        book = dict(contract="first", strategy="trend", generation=3, grant=1,
                    funding=dict(action="DESK_REUSE", grant_id="private-id", allocation_id="original"))
        review = dict(account=ALPHA, lane="live/owner-alpha/" + self.lanes[ALPHA].name,
                      review="binding", strategy="trend", book=book)
        for suffix, item in ((".review", review), ("", dict(kind="CONTINUOUS")),
                             (".submitted", dict(review_sha256="binding")),
                             (".result", dict(status="CONTRACT_COMMITTED", contract="first"))):
            (self.folder / (RECEIPT + suffix + ".json")).write_text(json.dumps(item))
        reply = dict(id=RECEIPT, account=ALPHA, continuous=True, revision="r1", strategy="trend",
                     restored=True, contract="first", capital_stop_generation=3, orders=[], truncated=False,
                     order_scope="ACTIVE_AND_SELECTED")
        with patch.object(operator_live.PersonalOperator, "manage", return_value=reply) as status:
            result = self.read("get_live_contract", receipt_id=RECEIPT)
            status.assert_called_once_with(dict(id=RECEIPT, operation="STATUS"))
            self.assertEqual(result["contract_id"], "first")
            self.assertEqual(result["generation"], 3)
            self.assertEqual(result["order_scope"], "ACTIVE_AND_SELECTED")
            self.assertEqual(result["orders"], [])
            self.assertFalse(result["complete"])
            self.assertTrue(result["status_complete"])
            self.assertFalse(result["order_history_complete"])
            self.assertEqual(result["reason"], "ORDER_HISTORY_NOT_QUERIED")
            reply.pop("order_scope")
            older = self.read("get_live_contract", receipt_id=RECEIPT)
            self.assertFalse(older["complete"])
            self.assertFalse(older["status_complete"])
            self.assertEqual(older["reason"], "ORDER_SCOPE_UNVERIFIED")
            reply["capital_stop_generation"] = 4
            with self.assertRaisesRegex(ValueError, "^LIVE_CONTRACT_UNVERIFIED$"):
                self.read("get_live_contract", receipt_id=RECEIPT)

    def test_controlled_account_uses_only_the_existing_owner_and_never_claims_cash(self):
        self.accounts[0]["environment"] = "LIVE_CONTROLLED"
        self.services[ALPHA]["mode"] = "LIVE_CONTROLLED"
        self.pages[ALPHA]["scope"]["mode"] = "LIVE_CONTROLLED"
        with patch.object(operator_live.PersonalOperator, "_controlled_owner",
                          return_value=(self.lanes[ALPHA], self.services[ALPHA], None)) as verified:
            result = self.read("get_live_account")
            self.assertEqual(verified.call_count, 2)
            self.assertIsNone(result["cash"])
            self.assertFalse(result["complete"])
            verified.side_effect = ValueError("private workspace")
            with self.assertRaisesRegex(ValueError, "^LIVE_READ_UNAVAILABLE$"):
                self.read("get_live_activity")
        self.assertEqual(self.calls, [(ALPHA, "ACCOUNT_ACTIVITY")])

    def test_public_dispatch_checks_an_independent_grant_again_after_the_read(self):
        import myrmeon_mcp_server as server
        from myrmeon_mcp_policy import GrantStore
        path = self.server.GRANT_FILE
        instance = object.__new__(server.ManagementFacade)
        instance.local_workbench = False
        instance.grants = GrantStore(path, "synthetic")
        self.enterContext(patch.multiple(server, FACADE=instance, GRANT_FILE=path,
                                        DATA_ROOT=self.server.DATA_ROOT, setting=self.server.setting))

        def grant(scopes):
            entry = dict(grant_id="ai-access", scopes=scopes, expires_at_ns=2**63-1, source="desktop-ai-access")
            path.write_text(json.dumps(dict(schema="myrmeon-mcp-grants/1", principal="synthetic", grants=[entry])))

        def read():
            return server.dispatch_tool("get_live_activity", dict(account=ALPHA)).structured_content

        grant(["live_proposal"])
        self.assertEqual(read()["error"], "PERMISSION_DENIED")
        self.assertEqual(self.calls, [])
        grant(["live_read"])
        self.assertEqual(read()["orders"][0]["id"], "1"*64)
        def revoke(*args, **kwargs):
            grant([])
            return self.control(*args, **kwargs)
        self.cli.personal_control = revoke
        failed = read()
        self.assertEqual(failed["error"], "PERMISSION_DENIED")
        self.assertNotIn("orders", failed)
        self.assertEqual(self.calls, [(ALPHA, "ACCOUNT_ACTIVITY")] * 2)

    def test_untrusted_arguments_and_private_errors_never_escape(self):
        for name, args in (("get_live_activity", {}), ("get_live_account", dict(account="../acct")),
                           ("get_live_contract", dict(account=ALPHA, receipt_id=RECEIPT, proposal_id=PROPOSAL)),
                           ("get_live_activity", dict(account=ALPHA, operation="WITHDRAW"))):
            with self.assertRaisesRegex(ValueError, "^LIVE_READ_INVALID_ARGUMENT$"):
                live.call(self.server, name, args)
        self.assertEqual(self.calls, [])
        with patch.object(self.cli, "personal_control", side_effect=RuntimeError("private-control")):
            with self.assertRaisesRegex(ValueError, "^LIVE_READ_UNAVAILABLE$"):
                self.read("get_live_activity")


if __name__ == "__main__":
    unittest.main()
