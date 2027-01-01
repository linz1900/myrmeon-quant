"""Manual order identity across fresh bridge instances, using only a synthetic control peer."""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import os
from threading import Barrier, Event
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "desktop/bridge"), str(ROOT / "release/runtime"), str(ROOT / "mcp")]
import Myrmeon as cli
from operator_live import PersonalOperator, handle


class ManualIdentity(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(sys, "path", sys.path.copy()))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch.object(PersonalOperator, "cli", return_value=cli))
        op = self.reopen()
        op.check()
        self.folder = op.root / "manual-contracts"
        self.lane = op.root / "live" / "owner-demo" / ("1"*24)
        self.lane.mkdir(parents=True)
        program = self.root / "program"
        (program / "config").mkdir(parents=True)
        name = "live-binance-spot.lane.json"
        template = cli.document(ROOT / "release/templates" / name)
        cli.write(program / "config" / name, template)
        self.enterContext(patch.object(cli, "PROGRAM", program))
        self.service = dict(
            mode="LIVE_CONTROLLED", account_schema="myrmeon-account/2", fee_bps=10,
            domain=dict(venue="binance", product="SPOT", instrument="BTCUSDT", account="demo", risk_domain="test"),
            execution_risk=dict(manual_operator="private-operator"), account_policy=dict(schema="personal-policy/1"),
            venue=dict(credential_revision=1), limits=dict(min_order_notional="1", max_order_notional="500",
                max_position_notional="1000", max_in_flight_notional="1000"))
        digest = cli._desk_digest(self.service)
        account = dict(account_id="demo", venue="binance", product="SPOT", revision=1, registered_revision=1,
                       live_enabled=True, service_config=str(self.lane / "service.json"), registered_risk_domain="test",
                       registered_lane_sha256=digest, approved_lane_sha256=digest)
        self.enterContext(patch.object(cli, "live_account", return_value=account))
        for name in ("service", "control", "reader", "journal", "supervisor"):
            cli.write(self.lane / f"{name}.json", self.service if name == "service" else {})
        self.deadline = (int(time.time()) + 600) * 1_000_000_000
        self.sent = []
        self.status = dict(auth_generation=5, economic_restore_complete=True, send_control="AUTHORIZED",
                           mode="LIVE_CONTROLLED", restore_epoch=2, writer_instance_id="synthetic-writer",
                           stopped=False, gateway_stopped=False)
        self.enterContext(patch.object(cli, "native", side_effect=self.native))

    def reopen(self):
        return PersonalOperator(self.root, self.root / "program")

    def native(self, name, *args, **kwargs):
        self.assertEqual(name, "myrmeon-control")
        action = args[args.index("--action") + 1]
        if action == "status":
            return self.status
        self.assertEqual(action, "personal-order")
        request = cli.document(Path(args[args.index("--request") + 1]))
        token, terms = request["request_id"], request["terms"]
        self.assertEqual(terms["request_id"], token)
        self.assertEqual(terms["authorization_generation"], 5)
        if request["operation"] == "PREVIEW":
            return dict(status="OK", request_id=token, review_sha256="f"*64, allowed=True, verdict="READY")
        self.assertEqual(request["operation"], "SUBMIT")
        self.assertEqual(request["review_sha256"], "f"*64)
        self.assertTrue((self.folder / (self.active + ".submitted.json")).is_file())
        self.sent.append(terms)
        if len(self.sent) == 1:
            raise ValueError("Synthetic reply lost")
        return dict(status="OK", request_id=token)

    def review(self, token):
        draft = dict(schema="myrmeon-manual-contract/1", limits=dict(inherit_account_limits=True, fee_upper_bps=10),
                     validity=dict(expires_at=datetime.fromtimestamp(self.deadline // 1_000_000_000,
                                                                    timezone.utc).isoformat()),
                     execution=dict(venue="binance", product="SPOT", base="BTC", quote="USDT", instrument="BTCUSDT"),
                     single_execution=dict(id=token, order=dict(side="BUY", order_type="LIMIT",
                                                                time_in_force="GTC", price="100", quantity="1")))
        result = self.reopen().review(draft, "demo", "en")
        self.assertIs(result["account_only"], False)
        self.active = result["id"]
        return result["id"], result["review_sha256"]

    def test_proposal_link_survives_lost_reply_without_a_retry_or_a_label_match(self):
        import myrmeon_proposals as inbox
        self.enterContext(patch.dict(os.environ, MYRMEON_DATA_ROOT=str(self.root)))
        draft = dict(schema="myrmeon-manual-contract/1", account="demo",
                     limits=dict(inherit_account_limits=True, fee_upper_bps=10),
                     validity=dict(expires_at=datetime.fromtimestamp(self.deadline // 1_000_000_000,
                                                                    timezone.utc).isoformat()),
                     execution=dict(venue="binance", product="SPOT", base="BTC", quote="USDT", instrument="BTCUSDT"),
                     single_execution=dict(id="ticket-A", order=dict(side="BUY", order_type="LIMIT",
                                                                time_in_force="GTC", price="100", quantity="1")))
        key = inbox.push(self.root, "research", draft)["proposal_id"]
        lookup = lambda: inbox.resolve_receipt(self.root, self.root, "research", "demo", key)
        for review in (self.reopen().review(draft, "demo"),
                       self.reopen().review(dict(draft, limits=dict(draft["limits"], fee_upper_bps=11)),
                                            "demo", proposal_id=key)):
            self.assertNotIn("proposal_link", cli.document(self.folder / (review["id"] + ".review.json")))
        row = self.reopen().review(draft, "demo", proposal_id=key)
        self.active = row["id"]
        self.assertIsNone(lookup())
        with self.assertRaisesRegex(ValueError, "Synthetic reply lost"):
            self.reopen().confirm(self.active, row["review_sha256"])
        self.assertEqual(lookup(), self.active)
        from types import SimpleNamespace
        import operator_live
        import myrmeon_mcp_live_read as live
        server = SimpleNamespace(DATA_ROOT=self.root, PRINCIPAL="research")
        op = self.reopen()
        ctx = SimpleNamespace(account="demo", config=self.root, lane=self.lane, operator=op,
                              desktop=operator_live)
        status = dict(request_id="ticket-A", review_sha256="f"*64, order_id="1"*64, state="ACKED",
                      orders=[dict(id="1"*64, state="ACKED", instrument="BTCUSDT")])
        with patch.object(op, "_current_lane", return_value=self.lane), patch.object(
                cli, "personal_control", return_value=status) as read:
            result = live._contract(server, ctx, dict(proposal_id=key))
            self.assertEqual(result["receipt_id"], self.active)
            self.assertEqual(result["request"]["order_id"], result["orders"][0]["id"])
            self.assertTrue(result["complete"])
            read.assert_called_once_with(self.lane, "STATUS", "ticket-A")
            status["order_id"] = "2"*64
            with self.assertRaisesRegex(ValueError, "LIVE_CONTRACT_UNVERIFIED"):
                live._contract(server, ctx, dict(proposal_id=key))
        with self.assertRaisesRegex(ValueError, "Already submitted"):
            self.reopen().confirm(self.active, row["review_sha256"])
        self.assertEqual(len(self.sent), 1)
        self.assertNotIn("proposal_link", self.sent[0])
        attempt = self.folder / (self.active + ".submitted.json")
        marker = cli.document(attempt)
        marker.pop("proposal_link")
        import json
        attempt.write_text(json.dumps(marker), encoding="utf8")
        self.assertIsNone(lookup())

    def test_admission_failure_is_read_only_and_bound_to_the_original_request(self):
        self.active, digest = self.review("ticket-A")
        with self.assertRaisesRegex(ValueError, "Synthetic reply lost"):
            self.reopen().confirm(self.active, digest)
        op = self.reopen()
        status = dict(request_id="ticket-A", review_sha256="f"*64, state="REJECTED",
                      request="REJECTED", reason="FEE_LIMIT", orders=[], order_id=None)
        failure = dict(source="local", stage="ADMISSION", category="FEE_LIMIT")
        query = dict(id=self.active, operation="STATUS")
        with patch.object(op, "_current_lane", return_value=self.lane), patch.object(
                cli, "personal_control", return_value=status):
            original = op.manage(query)
            status["failure"] = dict(failure, detail="private text")
            result = op.manage(query)
            self.assertEqual(result["personal"]["failure"], failure)
            self.assertEqual(result["revision"], original["revision"])
            status["state"] = "UNKNOWN"
            self.assertNotIn("failure", op.manage(query)["personal"])
            status.update(state="REJECTED", order_id="1"*64)
            self.assertNotIn("failure", op.manage(query)["personal"])
        self.assertEqual(len(self.sent), 1)

    def test_unanswered_request_does_not_lock_another_ticket(self):
        self.status.update(economic_restore_complete=False, recovery_basis="ORDER_RESERVES_RETAINED",
                           personal_review_ready=True, gateway_auth_generation=5)
        first = self.review("ticket-A")
        alias = self.review("ticket-A")
        entered, release = Event(), Event()
        submitted = []

        def native(name, *args, **kwargs):
            if args[-1] == "status":
                return self.status.copy()
            payload = cli.document(Path(args[-1]))
            if payload["operation"] != "SUBMIT":
                return self.native(name, *args, **kwargs)
            token = payload["request_id"]
            submitted.append(token)
            if token == "ticket-A":
                entered.set()
                if not release.wait(10):
                    raise AssertionError("Unrelated order did not complete independently")
                raise ValueError("Synthetic reply lost")
            return dict(status="OK", request_id=token)

        self.enterContext(patch.object(cli, "native", side_effect=native))
        self.enterContext(patch.dict(os.environ, MYRMEON_DESKTOP_CONFIG_ROOT=str(self.root)))
        os.environ.pop("MYRMEON_OPERATOR_ROOT", None)
        def confirm(ticket):
            return handle(cli.PROGRAM, "confirm", dict(id=ticket[0], review_sha256=ticket[1]))
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(confirm, first)
            try:
                self.assertTrue(entered.wait(4))
                self.assertTrue((self.folder / (first[0] + ".submitted.json")).is_file())
                with self.assertRaisesRegex(ValueError, "Already submitted"):
                    confirm(first)
                with self.assertRaisesRegex(ValueError, "REQUEST_BUSY"):
                    confirm(alias)
                second = self.review("ticket-B")
                self.assertEqual(confirm(second)["status"], "PERSONAL_ORDER_RECEIVED")
                self.assertFalse(pending.done())
            finally:
                release.set()
            with self.assertRaisesRegex(ValueError, "Synthetic reply lost"):
                pending.result()
        with self.assertRaisesRegex(ValueError, "Already submitted"):
            confirm(alias)
        self.assertEqual(submitted, ["ticket-A", "ticket-B"])

    def test_overlapping_previews_claim_only_their_own_request(self):
        first, second = self.review("ticket-A"), self.review("ticket-B")
        both = Barrier(2, timeout=5)
        submitted = []
        def native(name, *args, **kwargs):
            if args[-1] == "status":
                return self.status.copy()
            payload = cli.document(Path(args[-1]))
            if payload["operation"] == "PREVIEW":
                both.wait()
                return self.native(name, *args, **kwargs)
            self.assertEqual(payload["operation"], "SUBMIT")
            submitted.append(payload["request_id"])
            return dict(status="OK", request_id=payload["request_id"])
        with patch.object(cli, "native", side_effect=native), ThreadPoolExecutor(max_workers=2) as pool:
            confirmations = [pool.submit(self.reopen().confirm, *ticket) for ticket in (first, second)]
            for future in confirmations:
                self.assertEqual(future.result()["status"], "PERSONAL_ORDER_RECEIVED")
        self.assertCountEqual(submitted, ["ticket-A", "ticket-B"])
        self.assertEqual(len(list(self.lane.parent.glob("attempt-*.json"))), 2)

    def test_legacy_receipt_claim_survives_reopen_and_changed_terms(self):
        first = self.review("ticket-legacy")
        with self.assertRaisesRegex(ValueError, "Synthetic reply lost"):
            self.reopen().confirm(*first)
        marker, = self.lane.parent.glob("attempt-*.json")
        alias = self.review("ticket-legacy")
        original = cli.document(self.folder / (first[0] + ".json"))
        original["order"]["price"] = "101"
        changed = self.reopen().review(original, "demo", "en")
        for legacy in (False, True):
            if legacy:
                marker.unlink()  # This synthetic receipt predates per-ID claim files.
            with self.assertRaisesRegex(ValueError, "Already submitted"):
                self.reopen().confirm(*alias)
            with self.assertRaisesRegex(ValueError, "DuplicateConflict"):
                self.reopen().confirm(changed["id"], changed["review_sha256"])
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(len(list(self.folder.glob("*.submitted.json"))), 1)

    def test_owner_and_grant_rechecked_after_preview(self):
        for field, value in (("writer_instance_id", "another"), ("auth_generation", 6),
                             ("stopped", True), ("send_control", "REVOKED")):
            ticket = self.review("ticket-" + field)
            def change(name, *args, **kwargs):
                if args[-1] == "status":
                    return self.status.copy()
                result = self.native(name, *args, **kwargs)
                self.status[field] = value
                return result
            with self.subTest(field=field), patch.dict(self.status), patch.object(cli, "native", side_effect=change):
                with self.assertRaisesRegex(ValueError, "PREFLIGHT_NOT_SUBMITTED"):
                    self.reopen().confirm(*ticket)
        self.assertFalse(self.sent)
        self.assertFalse(self.reopen().submitted())

    def test_retained_order_review_is_rechecked_before_submission(self):
        self.status.update(economic_restore_complete=False, recovery_basis="ORDER_RESERVES_RETAINED",
                           personal_review_ready=True, gateway_auth_generation=5)
        for index, change in enumerate((dict(stopped=True), dict(gateway_stopped=True),
                                        dict(send_control="REVOKED"), dict(gateway_auth_generation=6),
                                        dict(personal_review_ready=False))):
            with self.subTest(change=change):
                ticket = self.review(f"ticket-{index}")
                with patch.dict(self.status, change), self.assertRaisesRegex(ValueError, "PREFLIGHT_NOT_SUBMITTED"):
                    self.reopen().confirm(*ticket)
        self.assertFalse(self.sent)
        self.assertFalse(self.reopen().submitted())

    def test_ambiguous_attempt_is_not_retried_and_new_identity_is_independent(self):
        first = self.review("ticket-A")
        with self.assertRaisesRegex(ValueError, "^Synthetic reply lost"):
            self.reopen().confirm(*first)
        with self.assertRaisesRegex(ValueError, "Already submitted"):
            self.reopen().confirm(*first)
        self.status.update(economic_restore_complete=False, recovery_basis="ORDER_RESERVES_RETAINED",
                           personal_review_ready=True, gateway_auth_generation=5)
        second = self.review("ticket-B")
        self.assertNotEqual(first[1], second[1])
        self.assertEqual(self.reopen().confirm(*second)["execution_id"], "ticket-B")
        for prior in (first, second):
            with self.assertRaisesRegex(ValueError, "Already submitted"):
                self.reopen().confirm(*prior)
        self.assertEqual([terms["request_id"] for terms in self.sent], ["ticket-A", "ticket-B"])
        self.assertEqual(self.sent[1], dict(self.sent[0], request_id="ticket-B"))
        self.assertEqual({r["id"]: r["receipt"] for r in self.reopen().submitted()},
                         {first[0]: "SUBMISSION_UNKNOWN", second[0]: "PERSONAL_ORDER_RECEIVED"})


if __name__ == "__main__":
    unittest.main()
